//! 業10 メモ(元: `packaging_tool/memo_store.py` と `app/routes/memo.py` の API)。
//!
//! 保存先はこの PC の手元 DB の「メモシート」「メモセル」(表の形は Python と同じ。作るのも同じ文)。
//! 答えの本文は Flask の `jsonify` と1文字ずつ同じ(`flask_json`)。いまの日時は呼ぶ側が渡す(試験で決めるため)。
//!
//! Python と同じにできない入力(本文が JSON の物でも空でもない値・`<int:…>` に合わない番号)は
//! `Reply::Python`(Python にそのまま渡す)を返す。画面はそういう要求を送らない。

use chrono::{Duration, NaiveDateTime};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value as J};

use crate::log;
use crate::pyjson;
use crate::pynum;

const NAME: &str = "packaging_tool.memo_store";
pub const SHEETS: &str = "メモシート";
pub const CELLS: &str = "メモセル";
pub const DEFAULT_ROWS: i64 = 100;
pub const DEFAULT_COLS: i64 = 26;
pub const MAX_ROWS: i64 = 20000;
pub const MAX_COLS: i64 = 200;
pub const MAX_TEXT: usize = 32767;
pub const TRASH_DAYS: i64 = 30;
pub const NAME_MAX: usize = 31;
pub const FORMAT_KEYS: [&str; 11] = ["b", "i", "color", "bg", "align", "valign", "wrap", "bt", "br", "bb", "bl"];
const STRUCT_OPS: [&str; 4] = ["insert_rows", "delete_rows", "insert_cols", "delete_cols"];

/// 断り(画面に出す文言)
#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    Memo { message: String, code: &'static str },
    Conflict { message: String, cells: Vec<J>, rev: i64 },
    /// DB が答えない(Python では思わぬエラー = 500)
    Db(String),
}

fn memo(message: impl Into<String>) -> Fail {
    Fail::Memo { message: message.into(), code: "invalid" }
}
fn memo_code(message: impl Into<String>, code: &'static str) -> Fail {
    Fail::Memo { message: message.into(), code }
}
impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        Fail::Db(crate::sqlite_toolkit::error_text(&e))
    }
}
type R<T> = Result<T, Fail>;

/// Python の ValueError・TypeError・AttributeError(メッセージは Python と同じ)
#[derive(Debug)]
pub(crate) struct PyErr(pub(crate) String);

pub fn ensure_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS \"{SHEETS}\" ( シートID INTEGER PRIMARY KEY AUTOINCREMENT, 名前 TEXT NOT NULL DEFAULT '', \
         並び INTEGER NOT NULL DEFAULT 0, 行数 INTEGER NOT NULL DEFAULT {DEFAULT_ROWS}, 列数 INTEGER NOT NULL DEFAULT {DEFAULT_COLS}, \
         列幅 TEXT NOT NULL DEFAULT '{{}}', 行高 TEXT NOT NULL DEFAULT '{{}}', 版 INTEGER NOT NULL DEFAULT 1, 作った日時 TEXT NOT NULL DEFAULT '', \
         更新日時 TEXT NOT NULL DEFAULT '', 消した日時 TEXT);\
         CREATE TABLE IF NOT EXISTS \"{CELLS}\" ( シートID INTEGER NOT NULL, 行 INTEGER NOT NULL, 列 INTEGER NOT NULL, 値 TEXT NOT NULL DEFAULT '', \
         数式 TEXT NOT NULL DEFAULT '', 書式 TEXT NOT NULL DEFAULT '', 版 INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (シートID, 行, 列))"))
}

// ------------------------------------------------------------------ Python の小さな決まり
pub(crate) fn type_name(v: &J) -> &'static str {
    match v {
        J::Null => "NoneType",
        J::Bool(_) => "bool",
        J::Number(n) if n.is_f64() => "float",
        J::Number(_) => "int",
        J::String(_) => "str",
        J::Array(_) => "list",
        J::Object(_) => "dict",
    }
}

/// Python の `int(文字)`
pub(crate) fn int_text(s: &str) -> Option<i64> {
    let t = pynum::strip(s);
    let (neg, body) = match t.chars().next() {
        Some('-') => (true, &t[1..]),
        Some('+') => (false, &t[1..]),
        _ => (false, t),
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let mut n: i64 = 0;
    for c in body.chars() {
        if c == '_' {
            continue;
        }
        let d = pynum::digit(c)? as i64;
        n = n.checked_mul(10)?.checked_add(d)?;
    }
    Some(if neg { -n } else { n })
}

/// Python の `int(値)`(JSON から読んだ値)
pub(crate) fn py_int(v: &J) -> Result<i64, PyErr> {
    match v {
        J::Bool(b) => Ok(*b as i64),
        J::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if f.is_nan() {
                    Err(PyErr("cannot convert float NaN to integer".into()))
                } else {
                    Ok(f.trunc() as i64)
                }
            }
        },
        J::String(s) => int_text(s).ok_or_else(|| PyErr(format!("invalid literal for int() with base 10: {}", pyjson::py_repr_str(s)))),
        other => Err(PyErr(format!("int() argument must be a string, a bytes-like object or a real number, not '{}'", type_name(other)))),
    }
}

/// Python の `値.get(鍵, 既定)`(値が dict でなければ AttributeError)
fn py_get<'a>(v: &'a J, key: &str) -> Result<Option<&'a J>, PyErr> {
    match v {
        J::Object(m) => Ok(m.get(key)),
        other => Err(PyErr(format!("'{}' object has no attribute 'get'", type_name(other)))),
    }
}

/// Python の `for x in 値`(list はその中身・str は1文字ずつ・dict は鍵。ほかは TypeError)
fn py_iter(v: &J) -> Result<Vec<J>, PyErr> {
    match v {
        J::Array(a) => Ok(a.clone()),
        J::String(s) => Ok(s.chars().map(|c| J::String(c.to_string())).collect()),
        J::Object(m) => Ok(m.keys().map(|k| J::String(k.clone())).collect()),
        other => Err(PyErr(format!("'{}' object is not iterable", type_name(other)))),
    }
}

/// Python の真偽(`値 or 既定`)
pub(crate) fn truthy(v: &J) -> bool {
    match v {
        J::Null => false,
        J::Bool(b) => *b,
        J::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        J::String(s) => !s.is_empty(),
        J::Array(a) => !a.is_empty(),
        J::Object(m) => !m.is_empty(),
    }
}

/// `値.get(鍵) or []` を回す(None・空は回さない)
fn items_of(op: &J, key: &str) -> Result<Vec<J>, PyErr> {
    match py_get(op, key)? {
        Some(v) if truthy(v) => py_iter(v),
        _ => Ok(Vec::new()),
    }
}

fn chars(s: &str) -> usize {
    s.chars().count()
}
fn take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn json_dict(text: &str) -> Map<String, J> {
    let t = if text.is_empty() { "{}" } else { text };
    match pyjson::loads(t) {
        Ok(J::Object(m)) => m,
        _ => Map::new(),
    }
}

// ------------------------------------------------------------------ 読む
#[derive(Debug, Clone)]
pub struct Sheet {
    pub id: i64,
    pub name: String,
    pub order: i64,
    pub rows: i64,
    pub cols: i64,
    pub col_widths: Map<String, J>,
    pub row_heights: Map<String, J>,
    pub rev: i64,
    pub updated_at: String,
    pub cells: Vec<J>,
}

impl Sheet {
    pub fn to_dict(&self, with_cells: bool) -> J {
        let mut out = json!({"id": self.id, "name": self.name, "order": self.order, "rows": self.rows, "cols": self.cols,
                             "col_widths": self.col_widths, "row_heights": self.row_heights, "rev": self.rev,
                             "updated_at": self.updated_at});
        if with_cells {
            out["cells"] = J::Array(self.cells.clone());
        }
        out
    }
}

const SHEET_COLS: &str = "シートID, 名前, 並び, 行数, 列数, 列幅, 行高, 版, 更新日時";

fn sheet_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<Sheet> {
    Ok(Sheet {
        id: r.get(0)?,
        name: r.get(1)?,
        order: r.get(2)?,
        rows: r.get(3)?,
        cols: r.get(4)?,
        col_widths: json_dict(&r.get::<_, Option<String>>(5)?.unwrap_or_default()),
        row_heights: json_dict(&r.get::<_, Option<String>>(6)?.unwrap_or_default()),
        rev: r.get(7)?,
        updated_at: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
        cells: Vec::new(),
    })
}

fn cell_out(r: &rusqlite::Row<'_>) -> rusqlite::Result<J> {
    let mut out = Map::new();
    out.insert("r".into(), json!(r.get::<_, i64>(0)?));
    out.insert("c".into(), json!(r.get::<_, i64>(1)?));
    out.insert("v".into(), json!(r.get::<_, String>(2)?));
    let fmt = json_dict(&r.get::<_, String>(3)?);
    if !fmt.is_empty() {
        out.insert("f".into(), J::Object(fmt));
    }
    Ok(J::Object(out))
}

/// 消していないシート(並びの順)。1枚も無ければ「Sheet1」を作る
pub fn list_sheets(conn: &Connection, now: &str) -> R<Vec<Sheet>> {
    let found: Vec<Sheet> = conn
        .prepare(&format!("SELECT {SHEET_COLS} FROM \"{SHEETS}\" WHERE 消した日時 IS NULL ORDER BY 並び, シートID"))?
        .query_map([], sheet_of)?
        .collect::<rusqlite::Result<_>>()?;
    if found.is_empty() {
        create_sheet(conn, "Sheet1", now)?;
        return list_sheets(conn, now);
    }
    Ok(found)
}

pub fn get_sheet(conn: &Connection, sheet_id: i64) -> R<Sheet> {
    let row = conn
        .query_row(&format!("SELECT {SHEET_COLS} FROM \"{SHEETS}\" WHERE シートID = ? AND 消した日時 IS NULL"), [sheet_id], sheet_of)
        .optional()?;
    let Some(mut sheet) = row else {
        return Err(memo_code("そのシートはありません(消されたか、別の窓で消しました)。", "not_found"));
    };
    sheet.cells = conn
        .prepare(&format!("SELECT 行, 列, 値, 書式 FROM \"{CELLS}\" WHERE シートID = ? AND NOT (値 = '' AND 書式 = '') ORDER BY 行, 列"))?
        .query_map([sheet_id], cell_out)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(sheet)
}

// ------------------------------------------------------------------ シートの管理
fn clean_name(name: &str) -> R<String> {
    let mut text = name.split(pynum::is_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    for ch in ['\\', '/', '?', '*', '[', ']', ':'] {
        text = text.replace(ch, "");
    }
    if text.is_empty() {
        return Err(memo("シート名を入れてください。"));
    }
    if chars(&text) > NAME_MAX {
        return Err(memo(format!("シート名は{NAME_MAX}文字までです。")));
    }
    Ok(text)
}

fn name_taken(conn: &Connection, name: &str, but: Option<i64>) -> R<bool> {
    let but = match but {
        Some(0) | None => -1,
        Some(b) => b,
    };
    Ok(conn
        .query_row(&format!("SELECT 1 FROM \"{SHEETS}\" WHERE 消した日時 IS NULL AND 名前 = ? AND シートID <> ?"), params![name, but], |_| Ok(()))
        .optional()?
        .is_some())
}

fn unique(conn: &Connection, base: &str) -> R<String> {
    let (mut name, mut n) = (base.to_string(), 2);
    while name_taken(conn, &name, None)? {
        let suffix = format!(" ({n})");
        name = format!("{}{suffix}", take(base, NAME_MAX.saturating_sub(chars(&suffix))));
        n += 1;
    }
    Ok(name)
}

fn next_order(conn: &Connection) -> R<i64> {
    let top: Option<i64> = conn.query_row(&format!("SELECT MAX(並び) FROM \"{SHEETS}\" WHERE 消した日時 IS NULL"), [], |r| r.get(0))?;
    Ok(top.filter(|v| *v != 0).unwrap_or(0) + 1)
}

pub fn create_sheet(conn: &Connection, name: &str, now: &str) -> R<Sheet> {
    let mut name = name.to_string();
    if pynum::strip(&name).is_empty() {
        let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM \"{SHEETS}\""), [], |r| r.get(0))?;
        name = format!("Sheet{}", n + 1);
    }
    let name = unique(conn, &clean_name(&name)?)?;
    let order = next_order(conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(&format!("INSERT INTO \"{SHEETS}\" (名前, 並び, 作った日時, 更新日時) VALUES (?, ?, ?, ?)"), params![name, order, now, now])?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    log::info(NAME, &format!("メモ: シートを作りました {name}"));
    get_sheet(conn, id)
}

pub fn rename_sheet(conn: &Connection, sheet_id: i64, name: &str, now: &str) -> R<Sheet> {
    get_sheet(conn, sheet_id)?;
    let name = clean_name(name)?;
    if name_taken(conn, &name, Some(sheet_id))? {
        return Err(memo(format!("「{name}」という名前のシートがもうあります。")));
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(&format!("UPDATE \"{SHEETS}\" SET 名前 = ?, 更新日時 = ? WHERE シートID = ?"), params![name, now, sheet_id])?;
    tx.commit()?;
    get_sheet(conn, sheet_id)
}

/// Python の `json.dumps(辞書)`(既定の書き方)
fn dumps_default(m: &Map<String, J>) -> String {
    ascii(&pyjson::dumps(&J::Object(m.clone())))
}

pub fn duplicate_sheet(conn: &Connection, sheet_id: i64, now: &str) -> R<Sheet> {
    let src = get_sheet(conn, sheet_id)?;
    let base = take(&format!("{} のコピー", take(&src.name, NAME_MAX - 4)), NAME_MAX);
    let name = unique(conn, &base)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(&format!("UPDATE \"{SHEETS}\" SET 並び = 並び + 1 WHERE 消した日時 IS NULL AND 並び > ?"), [src.order])?;
    tx.execute(&format!("INSERT INTO \"{SHEETS}\" (名前, 並び, 行数, 列数, 列幅, 行高, 作った日時, 更新日時) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"),
               params![name, src.order + 1, src.rows, src.cols, dumps_default(&src.col_widths), dumps_default(&src.row_heights), now, now])?;
    let id = tx.last_insert_rowid();
    tx.execute(&format!("INSERT INTO \"{CELLS}\" (シートID, 行, 列, 値, 数式, 書式, 版) SELECT ?, 行, 列, 値, 数式, 書式, 1 FROM \"{CELLS}\" WHERE シートID = ?"),
               params![id, sheet_id])?;
    tx.commit()?;
    get_sheet(conn, id)
}

pub fn delete_sheet(conn: &Connection, sheet_id: i64, now: &NaiveDateTime) -> R<()> {
    let stamp = fmt(now);
    let sheet = get_sheet(conn, sheet_id)?;
    if list_sheets(conn, &stamp)?.len() <= 1 {
        return Err(memo_code("最後の1枚は消せません。中身を消すか、先にシートを足してください。", "last_sheet"));
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(&format!("UPDATE \"{SHEETS}\" SET 消した日時 = ? WHERE シートID = ?"), params![stamp, sheet_id])?;
    tx.commit()?;
    log::info(NAME, &format!("メモ: シートを消しました {}({TRASH_DAYS}日は戻せます)", sheet.name));
    purge_old(conn, now)?;
    Ok(())
}

pub fn trashed(conn: &Connection) -> R<Vec<J>> {
    Ok(conn
        .prepare(&format!("SELECT シートID, 名前, 消した日時 FROM \"{SHEETS}\" WHERE 消した日時 IS NOT NULL ORDER BY 消した日時 DESC"))?
        .query_map([], |r| Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "deleted_at": r.get::<_, Option<String>>(2)?})))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn restore_sheet(conn: &Connection, sheet_id: i64) -> R<Sheet> {
    let row: Option<String> = conn
        .query_row(&format!("SELECT 名前 FROM \"{SHEETS}\" WHERE シートID = ? AND 消した日時 IS NOT NULL"), [sheet_id], |r| r.get(0))
        .optional()?;
    let Some(old) = row else { return Err(memo_code("戻せるシートがありません。", "not_found")) };
    let name = unique(conn, &old)?;
    let order = next_order(conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(&format!("UPDATE \"{SHEETS}\" SET 消した日時 = NULL, 名前 = ?, 並び = ? WHERE シートID = ?"), params![name, order, sheet_id])?;
    tx.commit()?;
    get_sheet(conn, sheet_id)
}

fn fmt(t: &NaiveDateTime) -> String {
    t.format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn purge_old(conn: &Connection, now: &NaiveDateTime) -> R<usize> {
    let limit = fmt(&(*now - Duration::days(TRASH_DAYS)));
    let ids: Vec<i64> = conn
        .prepare(&format!("SELECT シートID FROM \"{SHEETS}\" WHERE 消した日時 IS NOT NULL AND 消した日時 < ?"))?
        .query_map([limit], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !ids.is_empty() {
        let marks = vec!["?"; ids.len()].join(",");
        let tx = conn.unchecked_transaction()?;
        tx.execute(&format!("DELETE FROM \"{CELLS}\" WHERE シートID IN ({marks})"), rusqlite::params_from_iter(ids.iter()))?;
        tx.execute(&format!("DELETE FROM \"{SHEETS}\" WHERE シートID IN ({marks})"), rusqlite::params_from_iter(ids.iter()))?;
        tx.commit()?;
    }
    Ok(ids.len())
}

pub fn move_sheet(conn: &Connection, sheet_id: i64, to_index: i64, now: &str) -> R<()> {
    let mut ids: Vec<i64> = list_sheets(conn, now)?.iter().map(|s| s.id).collect();
    let Some(at) = ids.iter().position(|i| *i == sheet_id) else {
        return Err(memo_code("そのシートはありません。", "not_found"));
    };
    ids.remove(at);
    let to = to_index.clamp(0, ids.len() as i64) as usize;
    ids.insert(to, sheet_id);
    let tx = conn.unchecked_transaction()?;
    for (i, sid) in ids.iter().enumerate() {
        tx.execute(&format!("UPDATE \"{SHEETS}\" SET 並び = ? WHERE シートID = ?"), params![i as i64 + 1, sid])?;
    }
    tx.commit()?;
    Ok(())
}

// ------------------------------------------------------------------ 保存
fn is_false_like(v: &J) -> bool {
    // Python の `v in (None, "", False)`(0 と 0.0 も False と等しい)
    match v {
        J::Null => true,
        J::Bool(b) => !b,
        J::String(s) => s.is_empty(),
        J::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

fn format_text(v: Option<&J>) -> String {
    let Some(J::Object(m)) = v else { return String::new() };
    let mut clean = Map::new();
    for k in FORMAT_KEYS {
        if let Some(x) = m.get(k) {
            if !is_false_like(x) {
                if let J::String(s) = x {
                    if chars(s) > 40 {
                        continue;
                    }
                }
                clean.insert(k.to_string(), x.clone());
            }
        }
    }
    if clean.is_empty() { String::new() } else { pyjson::dumps_sorted(&J::Object(clean)) }
}

fn index(v: Option<&J>, limit: i64, what: &str) -> R<i64> {
    let n = py_int(v.unwrap_or(&J::Null)).map_err(|_| memo(format!("{what}の番号が読めません。")))?;
    if !(0..limit).contains(&n) {
        return Err(memo(format!("{what}の番号が範囲の外です({n})。")));
    }
    Ok(n)
}

fn sizes(v: &J) -> R<Map<String, J>> {
    let J::Object(m) = v else { return Err(memo("列幅・行高の形が違います。")) };
    let mut clean = Map::new();
    for (k, x) in m {
        let (Some(k), Ok(x)) = (int_text(k), py_int(x)) else { continue };
        clean.insert(k.to_string(), json!(x.clamp(4, 2000)));
    }
    Ok(clean)
}

fn shift_sizes(sizes: &Map<String, J>, at: i64, delta: i64) -> Map<String, J> {
    let mut out = Map::new();
    for (k, v) in sizes {
        let Some(i) = int_text(k) else { continue };
        if delta < 0 && at <= i && i < at - delta {
            continue;
        }
        let edge = if delta > 0 { at } else { at - delta };
        out.insert((if i >= edge { i + delta } else { i }).to_string(), v.clone());
    }
    out
}

fn shift(conn: &Connection, sheet_id: i64, axis: &str, start: i64, delta: i64) -> rusqlite::Result<()> {
    let order = if delta > 0 { "DESC" } else { "ASC" };
    let ids: Vec<i64> = conn
        .prepare(&format!("SELECT rowid FROM \"{CELLS}\" WHERE シートID = ? AND {axis} >= ? ORDER BY {axis} {order}"))?
        .query_map(params![sheet_id, start], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        conn.execute(&format!("UPDATE \"{CELLS}\" SET {axis} = {axis} + ? WHERE rowid = ?"), params![delta, id])?;
    }
    Ok(())
}

fn bad(e: PyErr) -> Fail {
    memo(format!("送られた内容が読めません({})。", e.0))
}

/// 変わったものをまとめて書く(1つの取引)。新しい版を返す
pub fn save(conn: &Connection, sheet_id: i64, base_rev: i64, ops: &[J], now: &str) -> R<J> {
    let mut sheet = get_sheet(conn, sheet_id)?;
    let mut touched = Vec::new();
    for op in ops {
        if py_get(op, "op").map_err(bad)? == Some(&json!("cells")) {
            for c in items_of(op, "cells").map_err(bad)? {
                let r = py_int(py_get(&c, "r").map_err(bad)?.unwrap_or(&json!(-1))).map_err(bad)?;
                let k = py_int(py_get(&c, "c").map_err(bad)?.unwrap_or(&json!(-1))).map_err(bad)?;
                touched.push((r, k));
            }
        }
    }
    let kind_of = |op: &J| op.get("op").cloned().unwrap_or(J::Null);
    let structural = ops.iter().any(|op| matches!(kind_of(op), J::String(s) if STRUCT_OPS.contains(&s.as_str())));
    if base_rev != sheet.rev {
        if structural {
            return Err(Fail::Conflict { message: "別の窓でこのシートが変わっています。読み直してから、もう一度行・列を足し引きしてください。".into(),
                                        cells: vec![], rev: sheet.rev });
        }
        if !touched.is_empty() {
            let later: Vec<(i64, i64, J)> = conn
                .prepare(&format!("SELECT 行, 列, 値, 書式 FROM \"{CELLS}\" WHERE シートID = ? AND 版 > ?"))?
                .query_map(params![sheet_id, base_rev], |r| Ok((r.get(0)?, r.get(1)?, cell_out(r)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let clash: Vec<J> = later.into_iter().filter(|(r, c, _)| touched.contains(&(*r, *c))).map(|x| x.2).collect();
            if !clash.is_empty() {
                return Err(Fail::Conflict { message: format!("別の窓で同じセルが変わっています({}か所)。", clash.len()), cells: clash, rev: sheet.rev });
            }
        }
    }
    let new_rev = sheet.rev + 1;
    let (mut rows, mut cols) = (sheet.rows, sheet.cols);
    let tx = conn.unchecked_transaction()?;
    for op in ops {
        let kind = kind_of(op);
        let kind_s = kind.as_str().unwrap_or("");
        if kind_s == "cells" {
            for c in items_of(op, "cells").map_err(bad)? {
                let r = index(c.get("r"), MAX_ROWS, "行")?;
                let k = index(c.get("c"), MAX_COLS, "列")?;
                let value = match c.get("v") {
                    None | Some(J::Null) => String::new(),
                    Some(v) => pyjson::py_str_plain(v),
                };
                if chars(&value) > MAX_TEXT {
                    return Err(memo(format!("1つのセルに入るのは{MAX_TEXT}文字までです。")));
                }
                let f = format_text(c.get("f"));
                rows = rows.max(r + 1);
                cols = cols.max(k + 1);
                if value.is_empty() && f.is_empty() {
                    tx.execute(&format!("DELETE FROM \"{CELLS}\" WHERE シートID = ? AND 行 = ? AND 列 = ?"), params![sheet_id, r, k])?;
                    tx.execute(&format!("INSERT INTO \"{CELLS}\" (シートID, 行, 列, 値, 書式, 版) VALUES (?, ?, ?, ?, ?, ?)"),
                               params![sheet_id, r, k, "", "", new_rev])?;
                } else {
                    tx.execute(&format!("INSERT INTO \"{CELLS}\" (シートID, 行, 列, 値, 書式, 版) VALUES (?, ?, ?, ?, ?, ?) \
                                         ON CONFLICT(シートID, 行, 列) DO UPDATE SET 値 = excluded.値, 書式 = excluded.書式, 版 = excluded.版"),
                               params![sheet_id, r, k, value, f, new_rev])?;
                }
            }
        } else if STRUCT_OPS.contains(&kind_s) {
            let at = py_int(op.get("at").unwrap_or(&json!(0))).map_err(bad)?;
            let n = py_int(op.get("n").unwrap_or(&json!(1))).map_err(bad)?.clamp(i64::MIN, 5000).max(1);
            let is_row = kind_s.ends_with("rows");
            let axis = if is_row { "行" } else { "列" };
            let limit = if is_row { MAX_ROWS } else { MAX_COLS };
            let insert = kind_s.starts_with("insert");
            if insert {
                if (if is_row { rows } else { cols }) + n > limit {
                    return Err(memo(format!("{axis}は{limit}までです。")));
                }
                shift(&tx, sheet_id, axis, at, n)?;
                if is_row { rows += n } else { cols += n }
            } else {
                tx.execute(&format!("DELETE FROM \"{CELLS}\" WHERE シートID = ? AND {axis} >= ? AND {axis} < ?"), params![sheet_id, at, at + n])?;
                shift(&tx, sheet_id, axis, at + n, -n)?;
                if is_row { rows = (rows - n).max(1) } else { cols = (cols - n).max(1) }
            }
            let delta = if insert { n } else { -n };
            if is_row {
                sheet.row_heights = shift_sizes(&sheet.row_heights, at, delta);
            } else {
                sheet.col_widths = shift_sizes(&sheet.col_widths, at, delta);
            }
            tx.execute(&format!("UPDATE \"{CELLS}\" SET 版 = ? WHERE シートID = ?"), params![new_rev, sheet_id])?;
        } else if kind_s == "size" && kind.is_string() {
            if let Some(v) = op.get("rows") {
                rows = py_int(v).map_err(bad)?.clamp(1, MAX_ROWS);
            }
            if let Some(v) = op.get("cols") {
                cols = py_int(v).map_err(bad)?.clamp(1, MAX_COLS);
            }
            if let Some(v) = op.get("col_widths") {
                sheet.col_widths = sizes(v)?;
            }
            if let Some(v) = op.get("row_heights") {
                sheet.row_heights = sizes(v)?;
            }
        } else {
            return Err(memo(format!("知らない操作です({})。", pyjson::py_str_plain(&kind))));
        }
    }
    tx.execute(&format!("DELETE FROM \"{CELLS}\" WHERE シートID = ? AND 値 = '' AND 書式 = '' AND 版 < ?"), params![sheet_id, new_rev])?;
    tx.execute(&format!("UPDATE \"{SHEETS}\" SET 行数 = ?, 列数 = ?, 列幅 = ?, 行高 = ?, 版 = ?, 更新日時 = ? WHERE シートID = ?"),
               params![rows, cols, dumps_default(&sheet.col_widths), dumps_default(&sheet.row_heights), new_rev, now, sheet_id])?;
    tx.commit()?;
    Ok(json!({"rev": new_rev, "rows": rows, "cols": cols, "saved_at": now}))
}

// ------------------------------------------------------------------ API(`app/routes/memo.py`)
/// 答え
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Json(u16, J),
    /// Python と同じにできない入力。Python にそのまま渡す
    Python,
}

fn refuse(f: Fail) -> Reply {
    match f {
        Fail::Memo { message, code } => {
            let status = match code { "not_found" => 404, "conflict" => 409, _ => 400 };
            Reply::Json(status, json!({"error": {"code": code, "message": message}}))
        }
        Fail::Conflict { message, cells, rev } => Reply::Json(409, json!({"error": {"code": "conflict", "message": message}, "cells": cells, "rev": rev})),
        Fail::Db(m) => Reply::Json(500, json!({"error": {"code": "internal", "message": format!("思わぬエラーが起きました({m})。もう一度試しても同じなら、担当に伝えてください(設定 →「ログ」で中身を見られます)。")}})),
    }
}

fn sheets_json(conn: &Connection, now: &str) -> R<J> {
    Ok(J::Array(list_sheets(conn, now)?.iter().map(|s| s.to_dict(false)).collect()))
}

/// `<int:…>` に合う番号か(半角の数字だけ。ほかは Python に渡す)
pub fn sheet_id(text: &str) -> Option<i64> {
    if text.is_empty() || text.len() > 18 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `request.get_json(silent=True) or {}`。JSON の物でも空でもない値なら None(Python に渡す)
pub fn body_of(content_type: &str, body: &[u8]) -> Option<Map<String, J>> {
    let mime = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let is_json = mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"));
    if !is_json {
        return Some(Map::new());
    }
    let Ok(text) = std::str::from_utf8(body) else { return Some(Map::new()) };
    match pyjson::loads(text) {
        Ok(J::Object(m)) => Some(m),
        Ok(v) if !truthy(&v) => Some(Map::new()),
        Ok(_) => None,
        Err(_) => Some(Map::new()),
    }
}

/// 1件の要求に答える。`parts` は `/api/memo/` のあとの区切り。`backup` はシートの控えを読む
pub fn answer(conn: &Connection, method: &str, parts: &[&str], body: &Map<String, J>, now: &NaiveDateTime,
              backup: &dyn Fn(i64) -> J) -> Reply {
    if let Err(e) = ensure_tables(conn) {
        return refuse(e.into());
    }
    let stamp = fmt(now);
    let field = |k: &str| body.get(k).cloned().unwrap_or(J::Null);
    let text_or_empty = |k: &str| { let v = field(k); if truthy(&v) { pyjson::py_str_plain(&v) } else { String::new() } };
    let run = || -> Result<Reply, Fail> {
        match (method, parts) {
            ("GET", ["sheets"]) => Ok(Reply::Json(200, json!({"sheets": sheets_json(conn, &stamp)?, "trash": trashed(conn)?}))),
            ("POST", ["sheets"]) => {
                let made = create_sheet(conn, &text_or_empty("name"), &stamp)?;
                Ok(Reply::Json(200, json!({"sheet": made.to_dict(true), "sheets": sheets_json(conn, &stamp)?})))
            }
            ("GET", ["sheets", id]) => {
                let Some(id) = sheet_id(id) else { return Ok(Reply::Python) };
                let mut data = get_sheet(conn, id)?.to_dict(true);
                data["backup"] = backup(id);
                Ok(Reply::Json(200, data))
            }
            ("POST", ["sheets", id, action]) => {
                let Some(id) = sheet_id(id) else { return Ok(Reply::Python) };
                act(conn, id, action, body, now, &stamp)
            }
            _ => Ok(Reply::Python),
        }
    };
    run().unwrap_or_else(refuse)
}

fn act(conn: &Connection, id: i64, action: &str, body: &Map<String, J>, now: &NaiveDateTime, stamp: &str) -> Result<Reply, Fail> {
    let field = |k: &str| body.get(k).cloned().unwrap_or(J::Null);
    let int_or_zero = |k: &str| -> R<i64> {
        let v = field(k);
        if !truthy(&v) {
            return Ok(0);
        }
        py_int(&v).map_err(bad)
    };
    let name = || { let v = field("name"); if truthy(&v) { pyjson::py_str_plain(&v) } else { String::new() } };
    match action {
        "save" => {
            let J::Array(ops) = field("ops") else { return Err(memo("保存する内容がありません。")) };
            let rev = int_or_zero("rev")?;
            Ok(Reply::Json(200, save(conn, id, rev, &ops, stamp)?))
        }
        "rename" => {
            let done = rename_sheet(conn, id, &name(), stamp)?;
            Ok(Reply::Json(200, json!({"sheet": done.to_dict(false), "sheets": sheets_json(conn, stamp)?})))
        }
        "duplicate" => {
            let done = duplicate_sheet(conn, id, stamp)?;
            Ok(Reply::Json(200, json!({"sheet": done.to_dict(true), "sheets": sheets_json(conn, stamp)?})))
        }
        "delete" => {
            delete_sheet(conn, id, now)?;
            Ok(Reply::Json(200, json!({"sheets": sheets_json(conn, stamp)?, "trash": trashed(conn)?})))
        }
        "restore" => {
            let done = restore_sheet(conn, id)?;
            Ok(Reply::Json(200, json!({"sheet": done.to_dict(true), "sheets": sheets_json(conn, stamp)?, "trash": trashed(conn)?})))
        }
        "move" => {
            let to = int_or_zero("to")?;
            move_sheet(conn, id, to, stamp)?;
            Ok(Reply::Json(200, json!({"sheets": sheets_json(conn, stamp)?})))
        }
        _ => Err(memo_code("知らない操作です。", "not_found")),
    }
}

// ------------------------------------------------------------------ Flask と同じ JSON の書き方
/// ASCII の外の文字を `\uXXXX` に(Python の ensure_ascii=True と同じ)
pub fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if (c as u32) < 0x80 {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", u));
            }
        }
    }
    out
}

/// Flask の `jsonify` の本文(鍵を並べ替え・ASCII だけ・区切りに空白なし・最後に改行)
pub fn flask_json(v: &J) -> String {
    let mut out = String::new();
    write_compact(v, &mut out);
    out.push('\n');
    ascii(&out)
}

fn write_compact(v: &J, out: &mut String) {
    match v {
        J::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(x, out);
            }
            out.push(']');
        }
        J::Object(m) => {
            let mut items: Vec<_> = m.iter().collect();
            items.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (k, x)) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&pyjson::dumps(&J::String(k.clone())));
                out.push(':');
                write_compact(x, out);
            }
            out.push('}');
        }
        other => out.push_str(&pyjson::dumps(other)),
    }
}
