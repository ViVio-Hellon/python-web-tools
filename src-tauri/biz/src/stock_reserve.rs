//! 業8 の部品: 在庫の引当(元: `packaging_tool/stock_reserve.py`)。
//! 引当と持出の行を足すだけで、残り(持ち出し待ち)は毎回数え直す。書くのは呼ぶ側のまとまりの中。
use std::collections::HashSet;

use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};

use crate::log;
use crate::pynum::{py_float, strip, Value};
use crate::sqlite_toolkit::{fetch_all, Retry};

const NAME: &str = "packaging_tool.stock_reserve";
pub const TABLE: &str = "パレット在庫引当";
pub const ORDER_TABLE: &str = "資材パレット注文管理";
pub const KIND_RESERVE: &str = "引当";
pub const KIND_TAKEN: &str = "持出";
pub const IN_STOCK: &str = "IFNULL(在庫数, 0) > 0";

/// 置き場の突き合わせ用(前後の空白と大小文字を無視)
pub fn place_key(name: &str) -> String {
    strip(name).to_uppercase()
}

/// 寸法を数として比べる形(1100.0 は 1100、2.5 はそのまま、数でなければそのまま)
pub fn size(v: &Value) -> Value {
    let n = match v {
        Value::Int(i) => return Value::Int(*i),
        Value::Bool(b) => return Value::Int(*b as i64),
        Value::Float(f) => *f,
        Value::Text(s) => match py_float(s) {
            Some(f) => f,
            None => return v.clone(),
        },
        _ => return v.clone(),
    };
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9e18 { Value::Int(n as i64) } else { Value::Float(n) }
}

fn t(v: &Value) -> String {
    strip(&v.text_or_empty()).to_string()
}

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        Value::Bool(b) => *b as i64,
        Value::Float(f) => f.trunc() as i64,
        Value::Text(s) => crate::memo_store::int_text(s).unwrap_or(0),
        _ => 0,
    }
}

/// DB の値を JSON に
pub fn j(v: &Value) -> J {
    match v {
        Value::Int(i) => json!(i),
        Value::Float(f) => json!(f),
        Value::Bool(b) => json!(b),
        Value::Text(s) => json!(s),
        _ => J::Null,
    }
}

fn cancelled_keys(conn: &Connection) -> HashSet<String> {
    fetch_all(conn, &format!("SELECT 発注キー FROM [{ORDER_TABLE}] WHERE TRIM(CAST(COALESCE(取り消し済, '') AS TEXT)) = '1'   AND TRIM(COALESCE(発注キー, '')) <> ''"),
              &[], "stock_reserve.cancelled", Retry::default())
        .unwrap_or_default()
        .iter()
        .map(|r| strip(&r.get("発注キー").py_str()).to_string())
        .collect()
}

/// 1つの発注が1つの置き場で、まだ持ち出していない台数
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub order_key: String,
    pub lot_no: String,
    pub width: Value,
    pub length: Value,
    pub position: String,
    pub count: i64,
    pub since: String,
}

/// まだ持ち出していない引当(発注ごと・置き場ごと・古い順)
pub fn waiting(conn: &Connection) -> Vec<Waiting> {
    let rows = fetch_all(conn, &format!("SELECT 発注キー, LotNo, 幅, 丈, 位置, 区分, 台数, 日時 FROM [{TABLE}] ORDER BY 日時, 管理番号"), &[],
                         "stock_reserve.waiting", Retry::default()).unwrap_or_default();
    let cancelled = cancelled_keys(conn);
    let mut found: Vec<Waiting> = Vec::new();
    for r in &rows {
        let key = t(r.get("発注キー"));
        if key.is_empty() || cancelled.contains(&key) {
            continue;
        }
        let (w, l, pos) = (size(r.get("幅")), size(r.get("丈")), t(r.get("位置")));
        let at = found.iter().position(|x| x.order_key == key && x.width == w && x.length == l && place_key(&x.position) == place_key(&pos));
        let at = at.unwrap_or_else(|| {
            found.push(Waiting { order_key: key, lot_no: t(r.get("LotNo")), width: w, length: l, position: pos, count: 0, since: String::new() });
            found.len() - 1
        });
        let item = &mut found[at];
        let n = int(r.get("台数"));
        match r.get("区分").py_str().as_str() {
            KIND_RESERVE => {
                item.count += n;
                if item.since.is_empty() {
                    item.since = r.get("日時").text_or_empty();
                }
            }
            KIND_TAKEN => item.count -= n,
            _ => {}
        }
    }
    found.retain(|w| w.count > 0);
    found.sort_by_key(|w| (w.since.clone(), w.order_key.clone(), place_key(&w.position)));
    found
}

/// 置き場ごとの持ち出し待ちの台数(サイズをまたいだ合計)
pub fn waiting_by_position(conn: &Connection) -> Vec<(String, i64)> {
    let mut out: Vec<(String, i64)> = Vec::new();
    for w in waiting(conn) {
        let k = place_key(&w.position);
        match out.iter_mut().find(|x| x.0 == k) {
            Some(x) => x.1 += w.count,
            None => out.push((k, w.count)),
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub position: String,
    pub stock: i64,
    pub waiting: i64,
    pub free: i64,
}

/// そのサイズで使える在庫(少ない置き場から)
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub width: Value,
    pub length: Value,
    pub places: Vec<Place>,
}

impl Offer {
    pub fn total(&self) -> i64 {
        self.places.iter().map(|p| p.free).sum()
    }
    pub fn to_dict(&self) -> J {
        json!({"width": j(&self.width), "length": j(&self.length), "total": self.total(),
               "places": self.places.iter().map(|p| json!({"position": p.position, "stock": p.stock, "waiting": p.waiting, "free": p.free})).collect::<Vec<_>>()})
    }
}

pub fn offer(conn: &Connection, width: &Value, length: &Value) -> Offer {
    let (width, length) = (size(width), size(length));
    let rows = fetch_all(conn, &format!("SELECT 位置, 在庫数 FROM PalletMaster WHERE TRIM(位置) <> '' AND 幅 = ? AND 丈 = ? AND {IN_STOCK}"),
                         &[width.clone(), length.clone()], "stock_reserve.offer", Retry::default()).unwrap_or_default();
    let mut stock: Vec<(String, String, i64)> = Vec::new();
    for r in &rows {
        let name = t(r.get("位置"));
        let key = place_key(&name);
        let n = int(r.get("在庫数"));
        match stock.iter_mut().find(|x| x.0 == key) {
            Some(x) => x.2 += n,
            None => stock.push((key, name, n)),
        }
    }
    let held = waiting(conn);
    let mut places = Vec::new();
    for (key, name, count) in stock {
        let busy: i64 = held.iter().filter(|w| w.width == width && w.length == length && place_key(&w.position) == key).map(|w| w.count).sum();
        let free = (count - busy).max(0);
        if free > 0 {
            places.push(Place { position: name, stock: count, waiting: busy, free });
        }
    }
    places.sort_by_key(|p| (p.free, place_key(&p.position)));
    Offer { width, length, places }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Take {
    pub position: String,
    pub count: i64,
}

/// `need` 台を、少ない置き場から使い切る順に割り当てる
pub fn plan(found: &Offer, need: i64) -> Vec<Take> {
    let mut left = need.max(0);
    let mut out = Vec::new();
    for p in &found.places {
        if left <= 0 {
            break;
        }
        let count = p.free.min(left);
        out.push(Take { position: p.position.clone(), count });
        left -= count;
    }
    out
}

/// 「A1 2台・S1 1台」
pub fn describe(takes: &[Take]) -> String {
    takes.iter().map(|x| format!("{} {}台", x.position, x.count)).collect::<Vec<_>>().join("・")
}

pub fn comment_text(width: &Value, length: &Value, takes: &[Take], before: i64, after: i64) -> String {
    let used: i64 = takes.iter().map(|x| x.count).sum();
    format!("在庫から {used}台 使います({}×{}: {})。発注数 {before} → {after}", size(width).py_str(), size(length).py_str(), describe(takes))
}

#[allow(clippy::too_many_arguments)]
fn write(conn: &Connection, id: String, order_key: &str, lot_no: &str, width: &Value, length: &Value, position: &str, kind: &str, count: i64, terminal: &str, now: &str) -> rusqlite::Result<()> {
    let s = |x: &str| Value::Text(x.to_string());
    conn.execute(&format!("INSERT INTO [{TABLE}] (引当ID, 発注キー, LotNo, 幅, 丈, 位置, 区分, 台数, 端末, 日時) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
                 params_from_iter([Value::Text(id), s(order_key), s(lot_no), width.clone(), length.clone(), s(position), s(kind), Value::Int(count), s(terminal), s(now)]))?;
    Ok(())
}

/// 引当を置き場ごとに1行足す(発注と同じまとまりの中で呼ぶ。確定しない)
#[allow(clippy::too_many_arguments)]
pub fn write_reserve(conn: &Connection, order_key: &str, lot_no: &str, width: &Value, length: &Value, takes: &[Take], terminal: &str, now: &str,
                     new_id: &mut dyn FnMut() -> String) -> rusqlite::Result<()> {
    for x in takes.iter().filter(|x| x.count > 0) {
        write(conn, new_id(), order_key, lot_no, &size(width), &size(length), &x.position, KIND_RESERVE, x.count, terminal, now)?;
    }
    log::info(NAME, &format!("在庫を引き当てました: Lot {lot_no} {}×{} {}", width.py_str(), length.py_str(), describe(takes)));
    Ok(())
}

/// 払い出した分を、古い引当から順に持ち出したことにする。(ロット, 台数)
#[allow(clippy::too_many_arguments)]
pub fn consume(conn: &Connection, width: &Value, length: &Value, position: &str, qty: i64, terminal: &str, now: &str,
               new_id: &mut dyn FnMut() -> String) -> rusqlite::Result<Vec<(String, i64)>> {
    let (width, length, key) = (size(width), size(length), place_key(position));
    let mut left = qty.max(0);
    let mut done = Vec::new();
    for item in waiting(conn) {
        if left <= 0 {
            break;
        }
        if item.width != width || item.length != length || place_key(&item.position) != key {
            continue;
        }
        let count = item.count.min(left);
        write(conn, new_id(), &item.order_key, &item.lot_no, &width, &length, &item.position, KIND_TAKEN, count, terminal, now)?;
        done.push((item.lot_no, count));
        left -= count;
    }
    Ok(done)
}

pub fn consumed_note(done: &[(String, i64)]) -> String {
    if done.is_empty() {
        return String::new();
    }
    let each = done.iter().map(|(lot, n)| format!("Lot {} {n}台", if lot.is_empty() { "---" } else { lot })).collect::<Vec<_>>().join("・");
    format!("持ち出し待ちを済みにしました({each})。")
}
