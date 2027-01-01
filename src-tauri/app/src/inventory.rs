//! 簡易在庫の見え方(元: `presenters/inventory.py`)
use std::collections::{BTreeMap, BTreeSet, HashMap};

use pt_biz::pallet_fit;
use pt_biz::pynum::{format_g, strip, Value};
use pt_biz::sqlite_toolkit::{fetch_all, Retry, Row};
use pt_biz::stock::{self, TOLERANCE};
use pt_biz::stock_reserve::{j, place_key, size, waiting, waiting_by_position, Waiting, IN_STOCK};
use rusqlite::Connection;
use serde_json::{json, Value as J};

use crate::drawing::Drawing;
use crate::web::parse_int;

const WAITING: &str = "持出待ち";
const COLUMNS: [(&str, bool); 8] = [("幅", true), ("丈", true), ("業界", false), ("記号", false), ("位置", false), ("在庫数", true), ("更新日時", false), (WAITING, true)];
const SYMBOLS: [&str; 30] = ["C1", "C1 脚高", "C2", "C3", "C4", "C5", "C6", "C7", "C8", "EX2方向", "EXﾀｲﾄ", "P1", "P2", "P3", "P4", "P5", "P6", "P7", "Z1", "Z2", "Z3", "Z4", "Z5", "Z6", "Z7", "Z8", "Z9", "脚高", "強度UP", "東芝"];
const INDUSTRIES: [&str; 9] = ["1×2", "3×6", "4×10", "4×8", "5×10", "5×8", "スカシ", "タイト", "全面"];
pub const UNITS: [&str; 3] = ["組", "台", "枚"];

/// 決まった物に、マスタで足した物を続ける
fn choices(conn: &Connection, preset: &[&str], table: &str, column: &str) -> Vec<String> {
    let mut out: Vec<String> = preset.iter().map(|p| p.to_string()).collect();
    for r in pallet_fit::rows(conn, table).unwrap_or_default() {
        let v = strip(&r.get(column).py_str()).to_string();
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    }
    out
}
pub fn symbols(conn: &Connection) -> Vec<String> {
    choices(conn, &SYMBOLS, "PalletSymbolMaster", "記号")
}
pub fn industries(conn: &Connection) -> Vec<String> {
    choices(conn, &INDUSTRIES, "PalletIndustryMaster", "業界")
}
pub fn modes() -> J {
    json!([["exact", "完全一致", "幅・丈がぴたりと同じものだけ"], ["range", format!("±{TOLERANCE}mm"), format!("幅・丈が±{TOLERANCE}mmに収まるもの")]])
}
pub fn columns() -> J {
    json!(COLUMNS.iter().map(|(n, num)| json!([n, if *n == WAITING { "" } else { n }, num])).collect::<Vec<_>>())
}

/// 置き場と寸法で突き合わせる鍵
fn place(w: &Value, l: &Value, position: &str) -> (String, String, String) {
    let n = |v: &Value| match size(v) { Value::Text(t) => format!("字{t}"), v => v.py_str() };
    (n(w), n(l), place_key(position))
}
type Held = HashMap<(String, String, String), i64>;
fn held(all: &[Waiting]) -> Held {
    let mut out = Held::new();
    all.iter().for_each(|w| *out.entry(place(&w.width, &w.length, &w.position)).or_default() += w.count);
    out
}

/// 図。`hit` は見つかった位置、`active` は押した位置
pub fn map(conn: &Connection, m: &Drawing, hit: &BTreeSet<String>, active: &str) -> J {
    let rows = |sql: &str, who: &str| fetch_all(conn, sql, &[], who, Retry::default()).unwrap_or_default();
    let all = waiting(conn);
    let counts: HashMap<String, Value> = rows(&format!("SELECT TRIM(位置) AS 位置, COUNT(*) AS c FROM PalletMaster WHERE TRIM(位置) <> '' AND {IN_STOCK} GROUP BY TRIM(位置)"), "presenters.inventory.position_counts")
        .iter().map(|r| (place_key(&r.get("位置").text_or_empty()), r.get("c").clone())).collect();
    // 持ち出し待ちが在庫より多い置き場
    let mut stock = Held::new();
    for r in rows("SELECT 幅, 丈, 位置, 在庫数 FROM PalletMaster WHERE TRIM(位置) <> ''", "presenters.inventory.short_positions") {
        let n = match r.get("在庫数") { Value::Int(n) => *n, Value::Float(f) => *f as i64, v => parse_int(&v.text_or_empty()).unwrap_or(0) };
        *stock.entry(place(r.get("幅"), r.get("丈"), &r.get("位置").text_or_empty())).or_default() += n;
    }
    let short: BTreeSet<String> = held(&all).into_iter().filter(|(k, n)| *n > stock.get(k).copied().unwrap_or(0)).map(|(k, _)| k.2).collect();
    let by: HashMap<String, i64> = waiting_by_position(conn).into_iter().collect();
    let places: Vec<J> = m.plan.items.iter().map(|i| {
        let (key, count) = (place_key(&i.name), counts.get(&place_key(&i.name)).map_or(json!(0), j));
        let state = if i.name == active { "active" } else if hit.contains(&i.name) { "hit" } else if count != 0 { "idle" } else { "empty" };
        json!({"name": i.name, "x": i.x, "y": i.y, "w": i.w, "h": i.h, "state": state, "count": count, "waiting": by.get(&key).copied().unwrap_or(0), "short": short.contains(&key)})
    }).collect();
    let mut missing: Vec<String> = stock::positions(conn).into_iter().filter(|n| m.plan.items.iter().all(|i| i.name != *n)).collect();
    missing.sort();
    missing.dedup();
    let mut totals: BTreeMap<String, (String, i64)> = BTreeMap::new();
    all.iter().for_each(|w| totals.entry(place_key(&w.position)).or_insert((w.position.clone(), 0)).1 += w.count);
    let note = totals.values().map(|(n, c)| format!("{n} {c}台")).collect::<Vec<_>>().join("・");
    let (p, b) = (&m.plan, &m.plan.background);
    json!({
        "view_box": format!("0 0 {} {}", format_g(p.width, 6), format_g(p.height, 6)), "width": p.width, "height": p.height, "background": if b.image.is_empty() { "" } else { "/api/inventory/map/background" },
        "background_x": b.x, "background_y": b.y, "background_scale": b.scale, "editing": m.editing, "dirty": m.dirty, "missing": missing,
        "waiting_note": if note.is_empty() { note } else { format!("持ち出し待ち: {note}") }, "positions": places,
    })
}
fn row(r: &Row, held: &Held) -> J {
    let mut out: J = COLUMNS.iter().filter(|c| c.0 != WAITING).map(|c| (c.0.to_string(), if *r.get(c.0) == Value::Null { json!("") } else { j(r.get(c.0)) })).collect::<serde_json::Map<_, _>>().into();
    let wait = held.get(&place(r.get("幅"), r.get("丈"), &r.get("位置").text_or_empty())).copied().unwrap_or(0);
    out[WAITING] = if wait != 0 { json!(wait) } else { json!("") };
    out["key"] = json!({"width": j(r.get("幅")), "length": j(r.get("丈")), "position": j(r.get("位置"))});
    out["list_managed"] = json!(strip(&r.get("リスト管理").text_or_empty()) == "要");
    out
}
fn view(rows: Vec<J>, map: J, caption: String, message: String) -> J {
    json!({"found": rows.len(), "rows": rows, "columns": COLUMNS.iter().map(|(n, num)| json!({"label": n, "numeric": num})).collect::<Vec<_>>(), "map": map, "caption": caption, "message": message,
           "selected": null, "width_text": "", "length_text": "", "from_selection": false, "waiting_detail": []})
}
pub fn search(conn: &Connection, m: &Drawing, width: i64, length: i64, mode: &str) -> J {
    let near = mode == "range";
    let found = stock::search(conn, width, length, near);
    let hit = found.iter().map(|r| r.get("位置").py_str()).collect();
    let held = held(&waiting(conn));
    let message = if found.is_empty() { format!("{width}×{length} に当てはまる在庫はありません。「±{TOLERANCE}mm」でも試してみてください。") } else { String::new() };
    let label = if near { format!("±{TOLERANCE}mm") } else { "完全一致".into() };
    view(found.iter().map(|r| row(r, &held)).collect(), map(conn, m, &hit, ""), format!("{width}×{length} の検索結果({label})"), message)
}
pub fn at_position(conn: &Connection, m: &Drawing, position: &str) -> J {
    let all = waiting(conn);
    let held = held(&all);
    let rows: Vec<J> = stock::at_position(conn, position).iter().map(|r| row(r, &held)).collect();
    let message = if rows.is_empty() { format!("位置 {position} には在庫がありません。") } else { String::new() };
    let mut v = view(rows, map(conn, m, &BTreeSet::new(), position), format!("位置 {position} の在庫"), message);
    v["waiting_detail"] = all.iter().filter(|w| place_key(&w.position) == place_key(position))
        .map(|w| json!(format!("{}×{} {}台 ── Lot {}({} に引当)", w.width.py_str(), w.length.py_str(), w.count, if w.lot_no.is_empty() { "---" } else { &w.lot_no }, short_time(&w.since)))).collect();
    v
}
fn short_time(text: &str) -> String {
    let t = strip(text).replace('/', "-");
    let mut parts = t.split(' ');
    let read = || -> Option<String> {
        let (day, clock) = (parts.next()?, parts.next()?);
        let d: Vec<&str> = day.split('-').collect();
        let [_, month, date] = d[..] else { return None };
        Some(format!("{}/{} {}", parse_int(month)?, parse_int(date)?, clock.chars().take(5).collect::<String>()))
    };
    { let mut read = read; read() }.unwrap_or_else(|| text.to_string())
}
/// 開いたとき。資材選択から寸法が渡っていれば、それで探す
pub fn initial(conn: &Connection, m: &Drawing, handed: Option<(i64, i64)>) -> J {
    let Some((w, l)) = handed else {
        return view(vec![], map(conn, m, &BTreeSet::new(), ""), String::new(), "幅と丈を入れて検索するか、図の位置を押してください。".into());
    };
    let mut v = search(conn, m, w, l, "exact");
    (v["width_text"], v["length_text"], v["from_selection"]) = (json!(w.to_string()), json!(l.to_string()), json!(true));
    v
}
