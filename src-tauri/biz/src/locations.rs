//! 棚(置き場)を引く(元: `packaging_tool/location_service.py`)
//!
//! マスタのデータラベルは「,」区切り。「拠点〜」は棚ではなく拠点の名前
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde_json::{json, Value as J};
use unicode_normalization::UnicodeNormalization;

use crate::angles::AngleMap;
use crate::boards::fat_dist_score;
use crate::floor_plan::{Plan, DEFAULT_BASE_POINTS};
use crate::pallet_fit::size;
use crate::pynum::{strip, Value};
use crate::settings::base_key;
use crate::sqlite_toolkit::{error_text, fetch_all, select, utf8, Retry, Row};
use crate::{log, say};

const NAME: &str = "packaging_tool.location_service";
pub const BASE_PREFIX: &str = "拠点";

/// 距離を測る原点
#[derive(Debug, Clone, PartialEq)]
pub struct BasePoint {
    pub name: String,
    pub chosen: bool,
    pub known: bool,
}
impl BasePoint {
    pub fn new(name: String, chosen: bool, plan: &Plan) -> BasePoint {
        let known = plan.base_points.iter().any(|b| b.name == name);
        BasePoint { name, chosen, known }
    }
    pub fn note(&self) -> String {
        if !self.known {
            return format!("拠点「{}」が配置図にありません。棚検索の「配置編集」で図に置くか、設定画面で選び直してください(距離を測る原点です)。", self.name);
        }
        if !self.chosen {
            return format!("拠点が未登録なので {} から測っています。設定画面で選ぶと、自分の持ち場からの距離になります。", self.name);
        }
        String::new()
    }
}

pub fn tokens(label: &Value) -> Vec<String> {
    label.text_or_empty().split(',').map(strip).filter(|t| !t.is_empty()).map(str::to_string).collect()
}
pub fn base_name(token: &str) -> Option<String> {
    let t: String = token.nfkc().collect();
    let name = strip(strip(&t).strip_prefix(BASE_PREFIX)?).to_string();
    (!name.is_empty()).then_some(name)
}
/// データラベル → 棚の名前(拠点の名前は除く)
pub fn split_labels(label: &Value) -> Vec<String> {
    tokens(label).into_iter().filter(|t| base_name(t).is_none()).collect()
}

fn fetch(conn: &Connection, sql: &str, args: &[Value], caller: &str) -> Vec<Row> {
    fetch_all(conn, sql, args, caller, Retry::default()).unwrap_or_default()
}

/// BoardMaster に書いてある拠点
pub fn master_base_points(conn: &Connection) -> Vec<String> {
    let rows = match select(conn, "SELECT データラベル FROM BoardMaster ORDER BY 管理番号", &[], &utf8) {
        Ok(rows) => rows,
        Err(x) => {
            log::warn(NAME, &format!("BoardMaster から拠点を読めません: {}", error_text(&x)));
            return vec![];
        }
    };
    let mut names: Vec<String> = vec![];
    for name in rows.iter().flat_map(|r| tokens(&r.0[0].1)).filter_map(|t| base_name(&t)) {
        if !names.iter().any(|n| base_key(n) == base_key(&name)) {
            names.push(name);
        }
    }
    names
}

/// マスタの拠点。マスタが空・読めないときは分からない(None)
fn known_bases(conn: &Connection) -> Option<Vec<String>> {
    conn.query_row("SELECT COUNT(*) FROM BoardMaster", [], |r| r.get::<_, i64>(0)).ok().filter(|n| *n > 0).map(|_| master_base_points(conn))
}

/// 図にはあるが、もうマスタにも既定にも無い拠点
pub fn stale_bases(conn: &Connection, plan_names: &[String]) -> Vec<String> {
    let Some(master) = known_bases(conn) else { return vec![] };
    let keys: BTreeSet<String> = master.iter().map(|n| base_key(n)).chain(DEFAULT_BASE_POINTS.iter().map(|d| base_key(d))).collect();
    plan_names.iter().filter(|n| !keys.contains(&base_key(n))).cloned().collect()
}

/// 選べる拠点(図の並び → マスタにだけあるもの)
pub fn base_point_names(conn: &Connection, plan: &Plan) -> Vec<String> {
    let mut names = plan.base_names();
    let stale: BTreeSet<String> = stale_bases(conn, &names).iter().map(|n| base_key(n)).collect();
    names.retain(|n| !stale.contains(&base_key(n)));
    let keys: BTreeSet<String> = names.iter().map(|n| base_key(n)).collect();
    names.extend(master_base_points(conn).into_iter().filter(|n| !keys.contains(&base_key(n))));
    names
}

/// マスタにはあるが、図に置いていない拠点
pub fn unplaced_bases(conn: &Connection, plan: &Plan) -> Vec<String> {
    let keys: BTreeSet<String> = plan.base_points.iter().map(|b| base_key(&b.name)).collect();
    master_base_points(conn).into_iter().filter(|n| !keys.contains(&base_key(n))).collect()
}

/// マスタにあるのに図に無い棚
pub fn unplaced_labels(conn: &Connection, plan: &Plan) -> Vec<String> {
    let mut labels = BTreeSet::new();
    for table in ["BoardMaster", "CornerboardMaster"] {
        for r in fetch(conn, &format!("SELECT [データラベル] AS v FROM [{table}]"), &[], "list_all_data_labels") {
            labels.extend(split_labels(r.get("v")));
        }
    }
    labels.retain(|l| plan.item(l).is_none());
    labels.into_iter().collect()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Nearest {
    pub shelf: Option<String>,
    pub distance: f64,
    pub count: usize,
    /// 看板が出ていて外した棚
    pub skipped: Vec<String>,
}
impl Nearest {
    pub fn to_json(&self) -> J {
        json!([self.shelf, self.distance, self.count, self.skipped])
    }
}

fn among(plan: &Plan, labels: &[String], base: &str) -> Nearest {
    let (shelf, distance, count) = plan.nearest(labels.iter().collect::<BTreeSet<_>>(), base);
    Nearest { shelf, distance: distance.unwrap_or(0.0), count, skipped: vec![] }
}

const SAME_SIZE: &str = "((ボード幅 = ? AND ボード丈 = ?) OR (ボード幅 = ? AND ボード丈 = ?))";

/// その寸法のボードのいちばん近い棚。`skip`(看板が出ている棚)は、ほかに棚が残るときだけ外す
pub fn nearest_for_board(conn: &Connection, plan: &Plan, width: i64, length: i64, base: &str, board_type: &str, skip: &BTreeSet<String>) -> Nearest {
    let (mut sql, mut args) = (format!("SELECT データラベル FROM BoardMaster WHERE {SAME_SIZE}"), [width, length, length, width].map(Value::Int).to_vec());
    if !board_type.is_empty() {
        sql += " AND ボードタイプ = ?";
        args.push(board_type.into());
    }
    let labels: Vec<String> = fetch(conn, &sql, &args, "find_nearest_shelf_for_board").iter().flat_map(|r| split_labels(r.get("データラベル"))).collect();
    let left: Vec<String> = labels.iter().filter(|l| !skip.contains(*l)).cloned().collect();
    if !left.is_empty() && left.len() < labels.len() {
        let all: BTreeSet<String> = labels.into_iter().collect();
        return Nearest { skipped: all.intersection(skip).cloned().collect(), ..among(plan, &left, base) };
    }
    among(plan, &labels, base)
}

pub fn nearest_for_angle(conn: &Connection, plan: &Plan, length: i64, base: &str) -> Nearest {
    let rows = fetch(conn, "SELECT データラベル FROM CornerboardMaster WHERE アングル丈 = ?", &[Value::Int(length)], "find_nearest_shelf_for_angle");
    among(plan, &rows.iter().flat_map(|r| split_labels(r.get("データラベル"))).collect::<Vec<_>>(), base)
}

/// 寸法で探した結果(`kind` は board / angle)
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub kind: &'static str,
    pub nearest: Nearest,
    pub sizes: Vec<String>,
}

/// 幅・丈(片方でもよい)で棚を探す
pub fn find_by_size(conn: &Connection, plan: &Plan, width: Option<i64>, length: Option<i64>, base: &str, board_type: &str) -> Vec<Hit> {
    let mut hits = vec![];
    let (mut sql, mut args) = match (width, length) {
        (None, None) => return hits,
        (Some(w), Some(l)) => (SAME_SIZE.to_string(), vec![w, l, l, w]),
        (w, l) => ("(ボード幅 = ? OR ボード丈 = ?)".to_string(), vec![w.or(l).unwrap(); 2]),
    };
    let mut add = |kind: &'static str, rows: Vec<Row>, name: &dyn Fn(&Row) -> String| {
        if !rows.is_empty() {
            let labels: Vec<String> = rows.iter().flat_map(|r| split_labels(r.get("データラベル"))).collect();
            hits.push(Hit { kind, nearest: among(plan, &labels, base), sizes: rows.iter().map(name).collect::<BTreeSet<_>>().into_iter().collect() });
        }
    };
    let mut params: Vec<Value> = args.drain(..).map(Value::Int).collect();
    if !board_type.is_empty() {
        sql += " AND ボードタイプ = ?";
        params.push(board_type.into());
    }
    add("board", fetch(conn, &format!("SELECT ボード幅, ボード丈, データラベル FROM BoardMaster WHERE {sql}"), &params, "find_shelves_by_size"),
        &|r| format!("{}×{}", r.get("ボード幅").py_str(), r.get("ボード丈").py_str()));
    let values: Vec<Value> = [width, length].into_iter().flatten().collect::<BTreeSet<_>>().into_iter().map(Value::Int).collect();
    add("angle", fetch(conn, &format!("SELECT アングル丈, データラベル FROM CornerboardMaster WHERE アングル丈 IN ({})", vec!["?"; values.len()].join(", ")), &values, "find_shelves_by_size"),
        &|r| r.get("アングル丈").py_str());
    hits
}

/// ボードタイプ → 図の絞り込みの分類
pub fn category_of(board_type: &str) -> Option<&'static str> {
    Some(match board_type {
        "ハードボード" => "ボード",
        "IKボード" => "IK",
        "プロテックボード" => "プロテック",
        _ => return None,
    })
}

/// 棚 → 置いてある物の分類
pub fn label_categories(conn: &Connection) -> BTreeMap<String, BTreeSet<String>> {
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in fetch(conn, "SELECT データラベル, ボードタイプ FROM BoardMaster", &[], "label_categories") {
        if let Some(c) = category_of(&r.get("ボードタイプ").text_or_empty()) {
            split_labels(r.get("データラベル")).into_iter().for_each(|l| { map.entry(l).or_default().insert(c.into()); });
        }
    }
    for r in fetch(conn, "SELECT データラベル FROM CornerboardMaster", &[], "label_categories") {
        split_labels(r.get("データラベル")).into_iter().for_each(|l| { map.entry(l).or_default().insert("アングル".into()); });
    }
    map
}

/// その棚に置いてある物
#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub category: String,
    pub width: Option<i64>,
    pub length: i64,
}
pub fn materials_at(conn: &Connection, label: &str) -> Vec<Material> {
    let here = |r: &Row| split_labels(r.get("データラベル")).iter().any(|l| l == label);
    let boards = fetch(conn, "SELECT ボード幅, ボード丈, ボードタイプ, データラベル FROM BoardMaster", &[], "materials_at_label");
    let angles = fetch(conn, "SELECT アングル丈, データラベル FROM CornerboardMaster", &[], "materials_at_label");
    let mut out: Vec<Material> = boards.iter().filter(|r| here(r)).map(|r| {
        let t = r.get("ボードタイプ").text_or_empty();
        Material { category: category_of(&t).map_or(t.clone(), str::to_string), width: Some(size(r.get("ボード幅"))), length: size(r.get("ボード丈")) }
    }).collect();
    out.extend(angles.iter().filter(|r| here(r)).map(|r| Material { category: "アングル".into(), width: None, length: size(r.get("アングル丈")) }));
    out
}

/// アングル丈 → 取りに行く疲れの点
pub fn angle_map(conn: &Connection, plan: &Plan, lengths: &[i64], base: &str) -> AngleMap {
    let mut map = AngleMap::new();
    for &len in lengths.iter().filter(|l| **l > 0) {
        if map.contains_key(&len) {
            continue;
        }
        let near = nearest_for_angle(conn, plan, len, base);
        if near.shelf.is_some() {
            map.insert(len, fat_dist_score(near.distance));
        }
    }
    say!(NAME, "build_angle_fatigue_map: {}件", map.len());
    map
}
