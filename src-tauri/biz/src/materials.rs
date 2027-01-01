//! 保護材の判定と、看板の在庫の地図(元: `packaging_tool/material_service.py` `kanban_shelves.py`)
use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::Connection;
use unicode_normalization::UnicodeNormalization;

use crate::local_db::rule_rows;
use crate::locations::split_labels;
use crate::pallet_fit::size;
use crate::pynum::{py_float, strip, Value};
use crate::sqlite_toolkit::{fetch_all, Retry, Row};
use crate::{log, say};

const NAME: &str = "packaging_tool.material_service";
pub const ANGLE: &str = "アングル";
pub const NO_HIT: &str = "一致なし";
const TARGET_PACKS: [&str; 8] = ["1P0001", "1P0104", "1P0110", "1P0115", "1P0116", "1P0118", "1P0119", "1P0120"];
const KANBAN: [&str; 6] = ["看板_大板小板", "看板_AIM", "看板_HVC", "看板_LVC", "看板_L1", "看板_コイル"];

fn hankaku(s: &str) -> String {
    s.chars().map(|c| match c {
        '！'..='～' => char::from_u32(c as u32 - 65248).unwrap(),
        '\u{3000}' => ' ',
        c => c,
    }).collect()
}

/// 「,」区切りの条件。`*` は前・後ろ・中ほど、`≠` は「でない」。空の条件は何でもよい
pub fn find_in_list(list: &str, value: &str) -> bool {
    if list.is_empty() {
        return true;
    }
    let like = |p: &str| match (p.strip_prefix('*'), p.strip_suffix('*')) {
        (Some(rest), Some(_)) if p.len() >= 2 => value.contains(&rest[..rest.len() - 1]),
        (Some(rest), _) => value.ends_with(rest),
        (_, Some(head)) => value.starts_with(head),
        _ => value == p,
    };
    let mut hit = false;
    for item in list.split(',').map(strip).filter(|i| !i.is_empty()) {
        if let Some(not) = item.strip_prefix('≠') {
            if like(not) || not == value {
                return false;
            }
            hit = true;
        } else if like(item) {
            hit = true;
        }
    }
    hit
}

fn condition(cell: &Value, value: &str) -> bool {
    find_in_list(&hankaku(&cell.text_or_empty()).replace('ｰ', "-"), value)
}

/// 範囲。空・0 は決めていない側(両方なら何でもよい)
fn within(low: &Value, high: &Value, v: f64) -> bool {
    let bound = |x: &Value, open: f64| match x {
        Value::Null => Some(open),
        x => {
            let t = x.py_str();
            if strip(&t).is_empty() { Some(open) } else { py_float(&t).map(|f| if f == 0.0 { open } else { f }) }
        }
    };
    let (lo, hi) = (bound(low, f64::NEG_INFINITY), bound(high, f64::INFINITY));
    match (lo, hi) {
        (Some(f64::NEG_INFINITY), Some(f64::INFINITY)) => true,
        (Some(lo), Some(hi)) => (if lo == f64::NEG_INFINITY { 0.0 } else { lo }) <= v && v <= hi,
        _ => false,
    }
}

/// 上部の保護材(梱包保護材マスタの上から順に、最初に合った行)
pub fn upper_part_material(conn: &Connection, pack: &str, zai: &str, tyo: &str, you: &str, dims: [f64; 3]) -> String {
    let pack = strip(pack);
    let all = std::env::var("PACKAGING_TOOL_HOSOZAI_ALL_PACKS").map_or(true, |v| v != "0");
    if !all && !TARGET_PACKS.contains(&pack) {
        say!(NAME, "get_upper_part_material: 対象外 pack={pack}");
        return String::new();
    }
    for r in fetch_all(conn, "SELECT * FROM 梱包保護材 ORDER BY 管理番号", &[], "get_upper_part_material", Retry::default()).unwrap_or_default() {
        let side = |k: &str, v: f64| within(r.get(&format!("{k}下")), r.get(&format!("{k}上")), v);
        if condition(r.get("材質"), zai) && condition(r.get("調質"), tyo) && condition(r.get("用途コード"), you)
            && side("板厚", dims[0]) && side("板幅", dims[1]) && side("板丈", dims[2]) {
            let hit = r.get("使用保護材").text_or_empty();
            say!(NAME, "get_upper_part_material ヒット 管理番号={} 使用保護材={hit}", r.get("管理番号").py_str());
            return hit;
        }
    }
    say!(NAME, "get_upper_part_material: 一致なし pack={pack}");
    NO_HIT.into()
}

// ------------------------------------------------------------------ 看板の置き場の条件
fn same(v: &Value) -> String {
    let t: String = v.text_or_empty().nfkc().collect();
    strip(&t).to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShelfRule {
    pub kanban: String,
    pub note: String,
    pub shelves: BTreeSet<String>,
    pub size: Option<(i64, i64)>,
}
pub fn shelf_rules(conn: &Connection) -> Vec<ShelfRule> {
    rule_rows(conn, "看板置き場", "packaging_tool.kanban_shelves").iter().map(|r| {
        let (w, l) = (size(r.get("幅")), size(r.get("丈")));
        ShelfRule { kanban: same(r.get("看板")), note: same(r.get("資材の注記")), shelves: split_labels(r.get("置き場")).into_iter().collect(), size: (w > 0 && l > 0).then(|| (w.min(l), w.max(l))) }
    }).filter(|r| !r.kanban.is_empty() && !r.shelves.is_empty()).collect()
}

/// 資材名 → (名前, 末尾のかっこの注記)
pub fn split_material(name: &Value) -> (String, String) {
    let text = name.text_or_empty();
    let text = strip(&text);
    let plain = (text.to_string(), String::new());
    let Some(body) = text.strip_suffix([')', '）']) else { return plain };
    let Some((at, open)) = body.char_indices().rev().find(|(_, c)| "()（）".contains(*c)) else { return plain };
    let head = strip(&body[..at]);
    if !matches!(open, '(' | '（') || head.is_empty() || head.contains('\n') {
        return plain;
    }
    (head.to_string(), same(&Value::from(&body[at + open.len_utf8()..])))
}

/// その看板の行がどの棚のことか。条件が無ければ None
fn shelves_of(rules: &[ShelfRule], kanban: &str, note: &str, w: i64, l: i64) -> Option<BTreeSet<String>> {
    let found: Vec<&ShelfRule> = rules.iter().filter(|r| r.kanban == kanban && r.note == note && r.size.is_none_or(|s| w != 0 && l != 0 && s == (w.min(l), w.max(l)))).collect();
    (!found.is_empty()).then(|| found.iter().flat_map(|r| r.shelves.iter().cloned()).collect())
}

// ------------------------------------------------------------------ 在庫の地図
/// 看板のサイズの字 → (幅, 丈)
pub fn parse_kanban_size(s: &Value) -> Option<(i64, i64)> {
    let t = s.text_or_empty();
    let t = hankaku(strip(&t).split(':').next().unwrap_or(""));
    let mut nums = t.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse().unwrap_or(i64::MAX));
    Some((nums.next()?, nums.next()?))
}

fn key(board_type: &str, w: i64, l: i64) -> String {
    format!("{}|{w}|{l}", strip(board_type))
}

/// 在庫考慮の地図(ボードの鍵 → 在庫が薄いか)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StockMap {
    pub low: HashMap<String, bool>,
    /// 看板が出ている(取りに行かない)棚
    pub out: HashMap<String, BTreeSet<String>>,
}
impl StockMap {
    pub fn out_for(&self, board_type: &str, w: i64, l: i64) -> BTreeSet<String> {
        self.out.get(&key(board_type, w, l)).or_else(|| self.out.get(&key(board_type, l, w))).cloned().unwrap_or_default()
    }
    pub fn is_low(&self, board_type: &str, w: i64, l: i64) -> bool {
        self.low.get(&key(board_type, w, l)) == Some(&true)
    }
}

type Size = (String, i64, i64);

pub fn stock_map(conn: &Connection) -> StockMap {
    let rules = shelf_rules(conn);
    let fetch = |sql: &str, caller: &str| -> Vec<Row> { fetch_all(conn, sql, &[], caller, Retry::default()).unwrap_or_default() };
    let mut placed: HashMap<Size, (String, BTreeSet<String>)> = HashMap::new();
    for r in fetch("SELECT ボードタイプ, ボード幅, ボード丈, データラベル FROM BoardMaster", "build_board_stock_map:BoardMaster") {
        let (w, l, t) = (size(r.get("ボード幅")), size(r.get("ボード丈")), r.get("ボードタイプ").text_or_empty());
        if w > 0 && l > 0 {
            placed.entry((strip(&t).into(), w.min(l), w.max(l))).or_insert_with(|| (key(&t, w, l), BTreeSet::new())).1.extend(split_labels(r.get("データラベル")));
        }
    }
    let types: BTreeSet<&String> = placed.keys().map(|k| &k.0).collect();
    let (mut map, mut state, mut nowhere) = (StockMap::default(), BTreeMap::<Size, BTreeMap<String, bool>>::new(), vec![]);
    for table in KANBAN {
        for r in fetch(&format!("SELECT 資材, サイズ, 欲, 不 FROM [{table}]"), &format!("build_board_stock_map:{table}")) {
            let Some((w, l)) = parse_kanban_size(r.get("サイズ")) else { continue };
            let (material, note) = split_material(r.get("資材"));
            let mark = |k: &str| strip(&r.get(k).text_or_empty()) == "〇";
            let is_out = mark("欲");
            if mark("不") {
                map.low.insert(key(&material, w, l), false);
            } else if is_out {
                map.low.entry(key(&material, w, l)).or_insert(true);
            }
            let Some(shelves) = shelves_of(&rules, table, &note, w, l) else { continue };
            let at = (material.clone(), w.min(l), w.max(l));
            let land: Vec<String> = placed.get(&at).map_or(vec![], |p| p.1.intersection(&shelves).cloned().collect());
            if land.is_empty() {
                if types.contains(&material) {
                    nowhere.push(format!("{table} {} {w}×{l}", r.get("資材").py_str()));
                }
                continue;
            }
            let shelf = state.entry(at).or_default();
            for s in land {
                *shelf.entry(s).or_default() |= is_out;
            }
        }
    }
    for ((t, short, long), shelf) in state {
        let (name, shelves) = &placed[&(t.clone(), short, long)];
        let out: BTreeSet<String> = shelf.into_iter().filter(|s| s.1).map(|s| s.0).collect();
        let low = !shelves.is_empty() && shelves.is_subset(&out);
        for k in [name.clone(), key(&t, short, long), key(&t, long, short)] {
            map.low.insert(k, low);
        }
        if !out.is_empty() {
            map.out.insert(name.clone(), out);
        }
    }
    if !nowhere.is_empty() {
        log::info(NAME, &format!("看板置き場の対応はあるのに、その置き場に無い看板の行: {}", nowhere.join(" / ")));
    }
    map
}
