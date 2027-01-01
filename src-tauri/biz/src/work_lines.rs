//! 条件表(実績ダッシュボードが書く)で、ロットの作業ラインを決める(元: `packaging_tool/work_lines.py`)
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use rusqlite::Connection;
use serde_json::{json, Map, Value as J};
use unicode_normalization::UnicodeNormalization;

use crate::access::official;
use crate::floor_plan::round;
use crate::log;
use crate::lot_plans::normalize_lot;
use crate::pynum::{py_float, strip, Value};
use crate::source_db as sdb;
use crate::sqlite_toolkit::{error_text, select, utf8, Row};
use crate::stock_reserve::j;
use crate::sync_sources::{source_stamp, Stamp};

pub const FILE_NAME: &str = "actualsdashboard_条件表.sqlite3";
pub const TABLE: &str = "条件表";
const INFO_TABLE: &str = "情報";
const ORDER: &str = "ｵｰﾀﾞｰ";
const MAKING: &str = "製造";
const LOT_COLUMNS: [&str; 12] = ["ロット番号", "オーダー材質", "製造材質", "オーダー板厚", "オーダー板幅", "オーダー板丈", "製造板厚", "製造板幅", "製造板丈", "比重", "形状", "VC"];

pub struct Group {
    pub rank: i64,
    pub number: i64,
    pub name: String,
    pub vc_first: bool,
    pub use_not: bool,
    pub line: String,
    row: Row,
}
pub struct Table {
    pub path: PathBuf,
    pub groups: Vec<Group>,
    pub info: Vec<(String, String)>,
}
impl Table {
    pub fn info(&self, key: &str) -> &str {
        self.info.iter().rev().find(|x| x.0 == key).map_or("", |x| &x.1)
    }
    pub fn basis(&self) -> &'static str {
        basis(self.info("寸法の基準"))
    }
    pub fn basis_not(&self) -> &'static str {
        basis(self.info("除外の寸法の基準"))
    }
}
impl Group {
    /// 中身のある条件。`head` は「除外_」か空
    pub fn conds(&self, head: &str) -> Map<String, J> {
        const NOT_COND: [&str; 5] = ["見る順番", "番号", "グループ名", "VC優先", "除外を使う"];
        self.row.0.iter().filter(|(k, v)| !matches!(v, Value::Null) && *v != Value::from("") && k.starts_with("除外_") != head.is_empty() && !NOT_COND.contains(&k.as_str()))
            .map(|(k, v)| (k[head.len()..].to_string(), j(v))).collect()
    }
}
#[derive(Default)]
pub struct Decision {
    pub lot_no: String,
    pub line: String,
    pub group: String,
    pub why: String,
    pub known: bool,
    pub values: Map<String, J>,
    pub steps: Vec<J>,
}
impl Decision {
    pub fn to_json(&self) -> J {
        json!({"lot_no": self.lot_no, "line": self.line, "group": self.group, "why": self.why, "known": self.known, "values": self.values, "steps": self.steps})
    }
}

fn narrow(text: &str) -> String {
    strip(&text.nfkc().collect::<String>()).to_string()
}
fn basis(text: &str) -> &'static str {
    if narrow(text) == MAKING { MAKING } else { ORDER }
}
/// グループ名が指す作業ライン(末尾の「(…)」と「ライン」は見ない)
fn group_line(name: &str) -> String {
    let all = narrow(name);
    let mut text = all.as_str();
    if let Some(inner) = text.strip_suffix(')') {
        // 末尾の1組だけを外す(中に「)」があれば外さない)
        let open = inner.rfind(')').map_or(0, |at| at + 1);
        if let Some(at) = inner[open..].find('(') {
            text = strip(&inner[..open + at]);
        }
    }
    [text, strip(text.strip_suffix("ライン").unwrap_or(text))].iter().map(|t| official(t)).find(|h| !h.is_empty()).unwrap_or_default()
}
fn whole(v: &Value, other: i64) -> i64 {
    match v {
        Value::Null => None,
        v => py_float(&v.py_str()),
    }
    .filter(|f| f.is_finite())
    .map_or(other, |f| f as i64)
}
fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Null => None,
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        v => py_float(&narrow(&v.py_str()).replace(',', "")),
    }
}
fn blank(v: &Value) -> bool {
    matches!(v, Value::Null) || matches!(v, Value::Text(t) if strip(t).is_empty())
}
fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Float(f) if f.fract() == 0.0 => format!("{f:.0}"),
        v => narrow(&v.py_str()),
    }
}

fn read(path: &Path) -> Result<Table, String> {
    let name = sdb::file_name(path);
    let rows = sdb::read_table(path, TABLE).map_err(|m| format!("{name} の {TABLE} を読めません: {m}"))?;
    let info = match sdb::read_table(path, INFO_TABLE) {
        Ok(rows) => rows.iter().map(|r| (r.get("項目").text_or_empty(), r.get("値").text_or_empty())).collect(),
        Err(m) => {
            log::warn("packaging_tool.work_lines", &format!("{name} の {INFO_TABLE} を読めません(寸法の基準は ｵｰﾀﾞｰ として続けます): {m}"));
            vec![]
        }
    };
    let mut groups: Vec<Group> = rows.into_iter().zip(1..).filter_map(|(row, at)| {
        let name = strip(&row.get("グループ名").text_or_empty()).to_string();
        (!name.is_empty()).then(|| Group {
            rank: whole(row.get("見る順番"), at), number: whole(row.get("番号"), at), vc_first: whole(row.get("VC優先"), 0) == 1, use_not: whole(row.get("除外を使う"), 0) == 1, line: group_line(&name), name, row,
        })
    }).collect();
    groups.sort_by_key(|g| g.rank);
    Ok(Table { path: path.into(), groups, info })
}
/// 条件表。変わっていなければ前に読んだ物。Err は読めない理由
pub fn load(dir: &Path) -> Result<Arc<Table>, String> {
    static HELD: LazyLock<Mutex<HashMap<PathBuf, (Stamp, Arc<Table>)>>> = LazyLock::new(Mutex::default);
    let path = sdb::find(dir, &[FILE_NAME]).ok_or_else(|| {
        format!("{FILE_NAME} が梱包資材マスタのフォルダ({})にありません。実績ダッシュボードの「条件表の出力先」をこのフォルダにして、条件表を保存してください。", dir.display())
    })?;
    let stamp = source_stamp(&path);
    let held = || HELD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = held().get(&path).filter(|h| Some(&h.0) == stamp.as_ref()) {
        return Ok(t.1.clone());
    }
    let table = Arc::new(read(&path)?);
    if let Some(s) = stamp {
        held().insert(path, (s, table.clone()));
    }
    Ok(table)
}

// ------------------------------------------------------------------ 当てはめる
/// 材質の条件(「5*,1100」のように並べる。空なら見ない)
fn material(cond: &Value, value: &Value) -> bool {
    if blank(cond) {
        return true;
    }
    let text_ = text(value);
    text(cond).replace('、', ",").split(',').map(strip).filter(|p| !p.is_empty()).any(|p| match p.strip_suffix('*') {
        Some(head) => text_.starts_with(head),
        None => p == text_ || matches!((num(&p.into()), num(&text_.as_str().into())), (Some(a), Some(b)) if a == b),
    })
}
/// 条件の1そろい。`head` は「除外_」か空
fn checks(g: &Group, head: &str, lot: &Row, basis: &str) -> Vec<(&'static str, bool)> {
    let cond = |k: &str| g.row.get(&format!("{head}{k}"));
    let who = if basis == MAKING { "製造" } else { "オーダー" };
    let range = |k: &str, v: f64| {
        let held = |tail: &str, fits: fn(f64, f64) -> bool| num(cond(&format!("{k}{tail}"))).is_none_or(|c| fits(c, v));
        held("MIN", |c, v| c <= v) && held("MAX", |c, v| v <= c) && held("MINより大", |c, v| c < v) && held("MAX未満", |c, v| v < c)
    };
    let mut out = vec![("材質", material(cond("材質"), lot.get(&format!("{who}材質"))))];
    if !blank(cond("製造材質")) {
        out.push(("製造材質", material(cond("製造材質"), lot.get("製造材質"))));
    }
    out.extend(["板厚", "板幅", "板丈"].map(|k| (k, range(k, num(lot.get(&format!("{who}{k}"))).unwrap_or(0.0)))));
    out.push(("単重", range("単重", unit_weight(lot))));
    out
}
fn unit_weight(lot: &Row) -> f64 {
    let product: f64 = ["製造板厚", "製造板幅", "製造板丈", "比重"].iter().map(|k| num(lot.get(k)).unwrap_or(0.0)).product();
    round(product / 1e6 + 0.0, 2)
}
fn classify<'t>(table: &'t Table, lot: &Row) -> (Option<&'t Group>, Vec<J>) {
    let (mut steps, mut chosen) = (Vec::new(), None);
    let vc = num(lot.get("VC")) == Some(1.0);
    let plate = num(lot.get("形状")) != Some(30.0) || num(lot.get("製造板丈")).unwrap_or(0.0) > 0.0;
    for g in &table.groups {
        let mut step = |ok: bool, failed: Vec<&str>, result: &str| steps.push(json!({"rank": g.rank, "name": g.name, "line": g.line, "vc_first": g.vc_first, "ok": ok, "failed": failed, "result": result}));
        if g.use_not && checks(g, "除外_", lot, table.basis_not()).iter().all(|c| c.1) {
            step(false, vec![], "除外に当たったので外す");
            continue;
        }
        if !plate {
            step(false, vec![], "板ではないので対象外");
            continue;
        }
        let failed: Vec<&str> = checks(g, "", lot, table.basis()).iter().filter(|c| !c.1).map(|c| c.0).collect();
        if !failed.is_empty() {
            step(false, failed, "外れ");
            continue;
        }
        if g.vc_first && vc {
            step(true, vec![], "VC 付きのロットが VC優先のグループに当たったので、ここで決まり");
            return (Some(g), steps);
        }
        step(true, vec![], if chosen.is_none() { "最初に当たった" } else { "当たり(先の行で決まり済み)" });
        chosen = chosen.or(Some(g));
    }
    (chosen, steps)
}
/// ロットの作業ラインを決める。決まらない理由は `why`
pub fn decide(conn: &Connection, lot_no: &str, dir: &Path) -> Decision {
    let mut d = Decision { lot_no: normalize_lot(lot_no), ..Default::default() };
    if d.lot_no.is_empty() {
        d.why = "ロットNOがありません。".into();
        return d;
    }
    let table = match load(dir) {
        Ok(t) => t,
        Err(why) => return Decision { why, ..d },
    };
    let cols: Vec<String> = LOT_COLUMNS.iter().map(|c| format!("\"{c}\"")).collect();
    let sql = format!("SELECT {} FROM \"仕掛ロット\" WHERE UPPER(TRIM(ロット番号)) = ? ORDER BY 管理番号 LIMIT 1", cols.join(", "));
    let lot = match select(conn, &sql, &[d.lot_no.as_str().into()], &utf8) {
        Err(e) => return Decision { why: format!("仕掛を読めません: {}", error_text(&e)), ..d },
        Ok(rows) => match rows.into_iter().next() {
            Some(r) => r,
            None => return Decision { why: format!("Lot {} は仕掛にありません(仕掛台帳を取り込み直すと出ることがあります)。", d.lot_no), ..d },
        },
    };
    d.values = LOT_COLUMNS[1..].iter().map(|c| (c.to_string(), j(lot.get(c)))).collect();
    d.values.insert("計算単重".into(), json!(unit_weight(&lot)));
    d.values.insert("寸法の基準".into(), json!(table.basis()));
    let (group, steps) = classify(&table, &lot);
    (d.steps, d.known) = (steps, true);
    match group {
        None => d.why = "条件表のどのグループにも当たりません。".into(),
        Some(g) => {
            d.group = g.name.clone();
            d.line = g.line.clone();
            if g.line.is_empty() {
                d.why = format!("グループ「{}」は作業ラインではないので、作業予定ラインには入れません。", g.name);
            }
        }
    }
    d
}
