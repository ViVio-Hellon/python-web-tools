//! 業8 の部品: 発注へのコメント(元: `packaging_tool/order_comments.py`)。
//!
//! コメントは発注キーで結ぶ。書いたものは自分では既読。相手のコメントを初めて開いたら「見た」を残す(共有へ送る)。
//! 端末名(PC名)・側(現場/倉庫)・いまの日時・コメントIDの作り方は呼ぶ側が渡す。
use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value as J};

use crate::log;
use crate::pynum::Value;
use crate::sqlite_toolkit::{select, utf8, Row};

const NAME: &str = "packaging_tool.order_comments";
pub const TABLE: &str = "発注コメント";
pub const READ_TABLE: &str = "発注コメント既読";
pub const SEEN_TABLE: &str = "発注コメント閲覧";
pub const ORDER_TABLE: &str = "資材パレット注文管理";
pub const MAX_LENGTH: usize = 300;
pub const SIDE_FIELD: &str = "現場";
pub const SIDE_MATERIAL: &str = "倉庫";

#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub comment_id: String,
    pub terminal: String,
    pub side: String,
    pub text: String,
    pub written_at: String,
    pub mine: bool,
    pub unread: bool,
    pub seen_by: Vec<(String, String, String)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    pub count: i64,
    pub unread: i64,
    pub latest: String,
    pub unseen_mine: i64,
    pub seen_mine: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommentResult {
    pub ok: bool,
    pub message: String,
    pub comments: Vec<Comment>,
}

fn e(err: rusqlite::Error) -> String {
    crate::sqlite_toolkit::error_text(&err)
}

/// 列が無い行でも落ちない読み方
pub(crate) fn get<'a>(row: &'a Row, name: &str) -> &'a Value {
    static NONE: Value = Value::Null;
    row.0.iter().find(|(k, _)| k == name).map(|(_, v)| v).unwrap_or(&NONE)
}

/// `str(値 or "")`
pub(crate) fn text(v: &Value) -> String {
    if v.truthy() { v.py_str() } else { String::new() }
}

/// `(値 or "") == "1"`(数の 1 は違う)
pub(crate) fn is_one(v: &Value) -> bool {
    matches!(v, Value::Text(s) if s == "1")
}

/// その発注のコメントを結ぶ鍵。無ければ空
pub fn order_key(row: &Row) -> String {
    let key = crate::pynum::strip(&text(get(row, "発注キー"))).to_string();
    if !key.is_empty() {
        return key;
    }
    let source = get(row, "取込元管理番号");
    let empty = match source {
        Value::Null => true,
        Value::Text(s) => s.is_empty() || s == "0",
        Value::Int(0) => true,
        Value::Float(f) => *f == 0.0,
        Value::Bool(false) => true,
        _ => false,
    };
    if empty {
        return String::new();
    }
    let n = match source {
        Value::Int(i) => *i,
        Value::Float(f) => f.trunc() as i64,
        Value::Bool(b) => *b as i64,
        Value::Text(s) => crate::pynum::strip(s).parse().unwrap_or(0),
        _ => 0,
    };
    format!("#{n}")
}

pub fn order(conn: &Connection, mgr_no: i64) -> Result<Option<Row>, String> {
    Ok(select(conn, &format!("SELECT * FROM {ORDER_TABLE} WHERE 管理番号 = ?"), &[Value::Int(mgr_no)], &utf8).map_err(e)?.into_iter().next())
}

/// その発注にもう書けない理由。書けるなら空
pub fn closed_why(row: &Row) -> String {
    if is_one(get(row, "取り消し済")) {
        return "取り消し済みの発注には書けません(記録として残しています)。".into();
    }
    if is_one(get(row, "確認済み")) {
        return "倉庫が確認済みの発注には書けません(記録として残しています)。".into();
    }
    if order_key(row).is_empty() {
        return "この発注は、取り込み元へ届いてからコメントを付けられます。".into();
    }
    String::new()
}

fn casefold(s: &str) -> String {
    // Python の casefold(よく出る ß・ς などは小文字にそろえた上でたたむ)
    s.to_lowercase().replace('ß', "ss").replace('ς', "σ")
}

pub(crate) fn same(a: &str, b: &str) -> bool {
    casefold(crate::pynum::strip(a)) == casefold(crate::pynum::strip(b))
}

/// 自分が書いたコメントか(同じ端末で、同じ側のときだけ)
fn mine(who: &str, writer_side: &str, terminal: &str, side: &str) -> bool {
    if !same(who, terminal) {
        return false;
    }
    side.is_empty() || writer_side.is_empty() || writer_side == side
}

fn read_ids(conn: &Connection, side: &str) -> HashSet<String> {
    let got = if side.is_empty() {
        select(conn, &format!("SELECT コメントID FROM {READ_TABLE}"), &[], &utf8)
    } else {
        select(conn, &format!("SELECT コメントID FROM {READ_TABLE} WHERE 側 = ?"), &[Value::Text(side.into())], &utf8)
    };
    got.map(|rows| rows.iter().map(|r| r.get("コメントID").py_str()).collect()).unwrap_or_default()
}

fn seen_by(conn: &Connection) -> HashMap<String, Vec<(String, String, String)>> {
    let mut out: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    let Ok(rows) = select(conn, &format!("SELECT コメントID, 見た端末, 見た側, 見た日時 FROM {SEEN_TABLE} ORDER BY 見た日時, 管理番号"), &[], &utf8) else {
        return out;
    };
    for r in rows {
        out.entry(r.get("コメントID").py_str()).or_default().push((r.get("見た端末").py_str(), r.get("見た側").py_str(), r.get("見た日時").py_str()));
    }
    out
}

/// 書いた側と違う側が見たものだけ。同じ端末が2回見ても1つ
fn other_side(seen: &[(String, String, String)], writer_side: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut terminals = HashSet::new();
    for (who, side, at) in seen {
        let key = casefold(crate::pynum::strip(who));
        if side == writer_side || terminals.contains(&key) {
            continue;
        }
        terminals.insert(key);
        out.push((who.clone(), side.clone(), at.clone()));
    }
    out
}

fn comments(conn: &Connection, key: &str, terminal: &str, my_side: &str) -> Result<Vec<Comment>, String> {
    if key.is_empty() {
        return Ok(Vec::new());
    }
    let read = read_ids(conn, my_side);
    let seen = seen_by(conn);
    let rows = select(conn, &format!("SELECT コメントID, 書いた端末, 書いた側, 本文, 書いた日時 FROM {TABLE} WHERE 発注キー = ? ORDER BY 書いた日時, 管理番号"),
                      &[Value::Text(key.into())], &utf8).map_err(e)?;
    Ok(rows
        .iter()
        .map(|r| {
            let (cid, who, side, body, at) = (r.get("コメントID").py_str(), r.get("書いた端末").py_str(), r.get("書いた側").py_str(),
                                              r.get("本文").py_str(), r.get("書いた日時").py_str());
            let is_mine = mine(&who, &side, terminal, my_side);
            Comment { unread: !is_mine && !read.contains(&cid), seen_by: if is_mine { other_side(seen.get(&cid).map(Vec::as_slice).unwrap_or(&[]), &side) } else { vec![] },
                      comment_id: cid, terminal: who, side, text: body, written_at: at, mine: is_mine }
        })
        .collect())
}

/// その発注のコメント(古い順)。読んだことにはしない
pub fn comments_for(conn: &Connection, mgr_no: i64, terminal: &str, side: &str) -> Result<Vec<Comment>, String> {
    match order(conn, mgr_no)? {
        None => Ok(Vec::new()),
        Some(row) => comments(conn, &order_key(&row), terminal, side),
    }
}

/// その発注のコメントを、この端末で読んだことにする。相手のコメントを初めて開いた分だけ「見た」を残す(件数)
pub fn mark_read(conn: &Connection, mgr_no: i64, terminal: &str, side: &str, now: &str) -> Result<usize, String> {
    let Some(row) = order(conn, mgr_no)? else { return Ok(0) };
    let key = order_key(&row);
    if key.is_empty() {
        return Ok(0);
    }
    let mut added = 0;
    conn.execute_batch(if !terminal.is_empty() && !side.is_empty() { "BEGIN IMMEDIATE" } else { "BEGIN" }).map_err(e)?;
    let work = (|| -> Result<(), String> {
        if !terminal.is_empty() && !side.is_empty() {
            let read = read_ids(conn, side);
            let fresh = select(conn, &format!("SELECT コメントID, 書いた端末, 書いた側 FROM {TABLE} WHERE 発注キー = ? AND コメントID <> ''"),
                               &[Value::Text(key.clone())], &utf8).map_err(e)?;
            for r in fresh {
                let (cid, writer_side) = (r.get("コメントID").py_str(), r.get("書いた側").py_str());
                if read.contains(&cid) || writer_side == side {
                    continue;
                }
                conn.execute(&format!("INSERT INTO {SEEN_TABLE} (コメントID, 見た端末, 見た側, 見た日時) VALUES (?, ?, ?, ?)"), params![cid, terminal, side, now]).map_err(e)?;
                added += 1;
            }
        }
        conn.execute(&format!("INSERT OR IGNORE INTO {READ_TABLE} (コメントID, 側) SELECT コメントID, ? FROM {TABLE} WHERE 発注キー = ? AND コメントID <> ''"),
                     params![side, key]).map_err(e)?;
        Ok(())
    })();
    match work {
        Ok(()) => conn.execute_batch("COMMIT").map_err(e)?,
        Err(m) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(m);
        }
    }
    if added > 0 {
        log::info(NAME, &format!("相手のコメントを見ました: 発注キー={key} {added}件({side} {terminal})"));
    }
    Ok(added)
}

/// この端末・この側で、まだ開いていないコメントを全部「読んだ」ことにする(相手には伝えない)
pub fn mark_all_read(conn: &Connection, terminal: &str, side: &str) -> Result<usize, String> {
    let read = read_ids(conn, side);
    let Ok(rows) = select(conn, &format!("SELECT コメントID, 書いた端末, 書いた側 FROM {TABLE} WHERE コメントID <> ''"), &[], &utf8) else { return Ok(0) };
    let unread: Vec<String> = rows
        .iter()
        .filter(|r| { let cid = r.get("コメントID").py_str(); !read.contains(&cid) && !mine(&r.get("書いた端末").py_str(), &r.get("書いた側").py_str(), terminal, side) })
        .map(|r| r.get("コメントID").py_str())
        .collect();
    if unread.is_empty() {
        return Ok(0);
    }
    let tx = conn.unchecked_transaction().map_err(e)?;
    for cid in &unread {
        tx.execute(&format!("INSERT OR IGNORE INTO {READ_TABLE} (コメントID, 側) VALUES (?, ?)"), params![cid, side]).map_err(e)?;
    }
    tx.commit().map_err(e)?;
    log::info(NAME, &format!("コメントをまとめて既読にしました: {}件({side} {terminal}。相手には伝えない)", unread.len()));
    Ok(unread.len())
}

/// 書く。未確認の発注にだけ。書いたものは自分では既読
pub fn add(conn: &Connection, mgr_no: i64, body: &str, terminal: &str, side: &str, now: &str, new_id: &mut dyn FnMut() -> String) -> Result<CommentResult, String> {
    let body = crate::pynum::strip(&crate::sqlite_toolkit::sanitize_for_db(body)).to_string();
    let fail = |m: String, c: Vec<Comment>| Ok(CommentResult { ok: false, message: m, comments: c });
    if body.is_empty() {
        return fail("コメントを入れてください。".into(), vec![]);
    }
    let n = body.chars().count();
    if n > MAX_LENGTH {
        return fail(format!("コメントは{MAX_LENGTH}文字までです(いま{n}文字)。"), vec![]);
    }
    let Some(row) = order(conn, mgr_no)? else { return fail("この発注は一覧にありません。画面を更新してください。".into(), vec![]) };
    let why = closed_why(&row);
    let key = order_key(&row);
    if !why.is_empty() {
        let c = comments(conn, &key, terminal, side)?;
        return fail(why, c);
    }
    let cid = new_id();
    let tx = conn.unchecked_transaction().map_err(e)?;
    tx.execute(&format!("INSERT INTO {TABLE} (発注キー, コメントID, 書いた端末, 書いた側, 本文, 書いた日時) VALUES (?, ?, ?, ?, ?, ?)"),
               params![key, cid, terminal, side, body, now]).map_err(e)?;
    tx.execute(&format!("INSERT OR IGNORE INTO {READ_TABLE} (コメントID, 側) VALUES (?, ?)"), params![cid, side]).map_err(e)?;
    tx.commit().map_err(e)?;
    log::info(NAME, &format!("コメントを書きました: 発注キー={key} 端末={terminal}({side})"));
    Ok(CommentResult { ok: true, message: "コメントを書きました。".into(), comments: comments(conn, &key, terminal, side)? })
}

/// 発注キーごとのまとめ(件数・未読・いちばん新しい1件)
pub fn summaries(conn: &Connection, terminal: &str, side: &str) -> Vec<(String, Summary)> {
    let read = read_ids(conn, side);
    let seen = seen_by(conn);
    let mut out: Vec<(String, Summary)> = Vec::new();
    let Ok(rows) = select(conn, &format!("SELECT 発注キー, コメントID, 書いた端末, 書いた側, 本文 FROM {TABLE} ORDER BY 書いた日時, 管理番号"), &[], &utf8) else {
        return out;
    };
    for r in rows {
        let key = r.get("発注キー").py_str();
        let at = match out.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                out.push((key, Summary::default()));
                out.len() - 1
            }
        };
        let got = &mut out[at].1;
        let (cid, who, writer_side) = (r.get("コメントID").py_str(), r.get("書いた端末").py_str(), r.get("書いた側").py_str());
        got.count += 1;
        got.latest = r.get("本文").py_str();
        if !mine(&who, &writer_side, terminal, side) {
            if !read.contains(&cid) {
                got.unread += 1;
            }
        } else if !other_side(seen.get(&cid).map(Vec::as_slice).unwrap_or(&[]), &writer_side).is_empty() {
            got.seen_mine += 1;
        } else {
            got.unseen_mine += 1;
        }
    }
    out
}

fn short_time(t: &str) -> String {
    let t = crate::pynum::strip(t);
    let c: Vec<char> = t.chars().collect();
    if c.len() >= 16 && (c[4] == '/' || c[4] == '-') {
        return c[5..16].iter().collect::<String>().replace('-', "/");
    }
    t.to_string()
}

/// 「倉庫 SOUKO-1 が 10/03 14:22 に見ました」/「相手はまだ見ていません」
pub fn seen_text(c: &Comment) -> String {
    if c.seen_by.is_empty() {
        return "相手はまだ見ていません".into();
    }
    c.seen_by.iter().map(|(who, side, at)| format!("{side} {who} が {} に見ました", short_time(at))).collect::<Vec<_>>().join("・")
}

pub fn to_dict(c: &Comment) -> J {
    json!({"id": c.comment_id, "terminal": c.terminal, "side": c.side,
           "side_key": if c.side == SIDE_MATERIAL { "material" } else { "field" },
           "text": c.text, "written_at": c.written_at, "mine": c.mine, "unread": c.unread,
           "seen": if c.mine { seen_text(c) } else { String::new() },
           "seen_by": c.seen_by.iter().map(|(t, s, a)| json!({"terminal": t, "side": s, "at": a})).collect::<Vec<_>>()})
}

pub fn exists(conn: &Connection, mgr_no: i64) -> bool {
    conn.query_row(&format!("SELECT 1 FROM {ORDER_TABLE} WHERE 管理番号 = ?"), [mgr_no], |_| Ok(())).optional().ok().flatten().is_some()
}
