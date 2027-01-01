//! 業8 の部品: 切断依頼(元: `packaging_tool/cut_requests.py`)。
//! 依頼は固めた紙面ごと1行、状態は足すだけの行。いまの状態は、状態の行を古い順に読んで決める。
use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection};
use serde_json::{json, Value as J};

use crate::log;
use crate::memo_store::truthy;
use crate::order_comments::same;
use crate::pyjson;
use crate::pynum::{py_float, Value};
use crate::sqlite_toolkit::{error_text, select, utf8};
use crate::warehouse::{is_test_lot, refuse_test_lot};
use crate::writeback as wb;

const NAME: &str = "packaging_tool.cut_requests";
pub const TABLE: &str = "切断依頼";
pub const EVENT_TABLE: &str = "切断依頼状態";
pub const SIDE_FIELD: &str = "現場";
pub const SIDE_MATERIAL: &str = "倉庫";
pub const SENT: &str = "未読";
pub const RECEIVED: &str = "受け取った";
pub const CUT: &str = "切った";
pub const CANCELLED: &str = "取り消し";
pub const MAX_REPORT_CHARS: usize = 2_000_000;
pub const LIST_LIMIT: i64 = 100;

fn e(err: rusqlite::Error) -> String {
    error_text(&err)
}

/// 帳票1つ(紙面ごと)
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub title: String,
    pub sheets: Vec<String>,
    pub paper: String,
    pub orientation: String,
    /// 数(整数か小数かも Python と同じまま運ぶ)
    pub margin_mm: J,
    pub extra_css: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Done {
    pub ok: bool,
    pub message: String,
    pub reason: &'static str,
    pub request_id: String,
}

fn no(message: impl Into<String>, reason: &'static str, id: &str) -> Done {
    Done { ok: false, message: message.into(), reason, request_id: id.into() }
}

type Event = (String, String, String);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Request {
    pub request_id: String,
    pub lot_no: String,
    pub summary: String,
    pub terminal: String,
    pub sent_at: String,
    pub title: String,
    pub replaces: String,
    pub state: String,
    pub history: Vec<Event>,
    pub late: Vec<Event>,
    pub replaced_by: String,
}

impl Request {
    /// その状態にした (端末, 日時)
    pub fn by(&self, state: &str) -> Option<(&str, &str)> {
        self.history.iter().find(|h| h.0 == state).map(|h| (h.1.as_str(), h.2.as_str()))
    }
}

fn fold(req: &mut Request, events: &[Event]) {
    let rank = |s: &str| match s { RECEIVED => 1, CUT => 2, CANCELLED => 3, _ => 9 };
    let mut ev = events.to_vec();
    ev.sort_by(|a, b| (&a.2, rank(&a.0), &a.1).cmp(&(&b.2, rank(&b.0), &b.1)));
    let mut state = SENT;
    for (got, who, at) in ev {
        if got == RECEIVED && state == SENT {
            state = RECEIVED;
        } else if got == CUT && (state == SENT || state == RECEIVED) {
            if state == SENT {
                req.history.push((RECEIVED.into(), who.clone(), at.clone()));
            }
            state = CUT;
        } else if got == CANCELLED && state == SENT {
            state = CANCELLED;
        } else {
            req.late.push((got, who, at));
            continue;
        }
        req.history.push((got, who, at));
    }
    req.state = state.into();
}

fn load(conn: &Connection, cond: &str, p: &[Value], limit: Option<i64>) -> Result<Vec<Request>, String> {
    let sql = format!("SELECT 依頼ID, LotNo, 要約, 送った端末, 送った日時, 題名, 差し替え元 FROM {TABLE} WHERE 依頼ID <> ''{cond} ORDER BY 送った日時 DESC, 管理番号 DESC{}",
                      limit.map(|n| format!(" LIMIT {n}")).unwrap_or_default());
    let rows = match select(conn, &sql, p, &utf8) {
        Ok(r) => r,
        Err(err) => {
            let m = error_text(&err);
            return if m.to_lowercase().contains("no such table") { Ok(vec![]) } else { Err(m) };
        }
    };
    let s = |v: &Value| v.py_str();
    let mut out: Vec<Request> = rows
        .iter()
        .map(|r| Request { request_id: s(r.get("依頼ID")), lot_no: s(r.get("LotNo")), summary: s(r.get("要約")), terminal: s(r.get("送った端末")),
                           sent_at: s(r.get("送った日時")), title: s(r.get("題名")), replaces: r.get("差し替え元").text_or_empty(), state: SENT.into(), ..Default::default() })
        .collect();
    if out.is_empty() {
        return Ok(out);
    }
    let mut ids: Vec<String> = Vec::new();
    let mut last: HashMap<String, usize> = HashMap::new();
    for (i, r) in out.iter().enumerate() {
        if last.insert(r.request_id.clone(), i).is_none() {
            ids.push(r.request_id.clone());
        }
    }
    let marks = vec!["?"; ids.len()].join(",");
    let p: Vec<Value> = ids.iter().map(|x| Value::Text(x.clone())).collect();
    let mut events: HashMap<String, Vec<Event>> = HashMap::new();
    for r in select(conn, &format!("SELECT 依頼ID, 状態, 端末, 日時 FROM {EVENT_TABLE} WHERE 依頼ID IN ({marks})"), &p, &utf8).map_err(e)? {
        events.entry(s(r.get("依頼ID"))).or_default().push((s(r.get("状態")), s(r.get("端末")), s(r.get("日時"))));
    }
    for r in &mut out {
        fold(r, events.get(&r.request_id).map(Vec::as_slice).unwrap_or(&[]));
    }
    for r in select(conn, &format!("SELECT 依頼ID, 差し替え元 FROM {TABLE} WHERE 差し替え元 IN ({marks})"), &p, &utf8).map_err(e)? {
        if let Some(i) = last.get(&s(r.get("差し替え元"))) {
            out[*i].replaced_by = s(r.get("依頼ID"));
        }
    }
    Ok(out)
}

pub fn get(conn: &Connection, id: &str) -> Result<Option<Request>, String> {
    Ok(load(conn, " AND 依頼ID = ?", &[Value::Text(id.into())], None)?.into_iter().next())
}

/// 一覧に出すもの(まだ終わっていないものを先に、そのあと新しい順)
pub fn recent(conn: &Connection, limit: i64) -> Result<Vec<Request>, String> {
    let mut found = load(conn, "", &[], Some(limit))?;
    found.sort_by_key(|r| !(r.state == SENT || r.state == RECEIVED));
    Ok(found)
}

/// そのロットで、まだ終わっていない依頼(新しい順)
pub fn open_for_lot(conn: &Connection, lot_no: &str) -> Result<Vec<Request>, String> {
    let mut found = load(conn, " AND LotNo = ?", &[Value::Text(lot_no.into())], None)?;
    found.retain(|r| (r.state == SENT || r.state == RECEIVED) && r.replaced_by.is_empty());
    Ok(found)
}

pub fn unread_count(conn: &Connection) -> Result<usize, String> {
    Ok(load(conn, "", &[], None)?.iter().filter(|r| r.state == SENT).count())
}

fn freeze(r: &Report) -> String {
    let sheets: Vec<String> = r.sheets.iter().map(|s| s.replace(" contenteditable=\"true\"", "")).collect();
    pyjson::dumps(&json!({"title": r.title, "sheets": sheets,
                          "setup": {"paper": r.paper, "orientation": r.orientation, "margin_mm": r.margin_mm, "extra_css": r.extra_css}}))
}

/// 送った紙面を開き直す
pub fn report_of(conn: &Connection, id: &str) -> Option<Report> {
    let rows = select(conn, &format!("SELECT 紙面 FROM {TABLE} WHERE 依頼ID = ?"), &[Value::Text(id.into())], &utf8).ok()?;
    let text = rows.first()?.get("紙面").text_or_empty();
    let data = pyjson::loads(if text.is_empty() { "{}" } else { &text }).ok()?;
    let data = data.as_object()?;
    let none = serde_json::Map::new();
    let setup = match data.get("setup") {
        Some(J::Object(m)) => m,
        Some(v) if truthy(v) => return None,
        _ => &none,
    };
    let text = |m: &serde_json::Map<String, J>, k: &str, d: &str| m.get(k).filter(|v| truthy(v)).map(pyjson::py_str_plain).unwrap_or_else(|| d.into());
    let margin = match setup.get("margin_mm").filter(|v| truthy(v)) {
        None => 6.0,
        Some(J::Number(n)) => n.as_f64()?,
        Some(J::String(s)) => py_float(s)?,
        Some(J::Bool(_)) => 1.0,
        _ => return None,
    };
    let sheets = match data.get("sheets") {
        Some(J::Array(a)) => a.iter().map(pyjson::py_str_plain).collect(),
        Some(v) if truthy(v) => return None,
        _ => vec![],
    };
    Some(Report { title: text(data, "title", "切断依頼書"), sheets, paper: text(setup, "paper", "A4"), orientation: text(setup, "orientation", "landscape"),
                  margin_mm: json!(margin), extra_css: text(setup, "extra_css", "") })
}

/// 紙面を固めて送る(手元に足す。共有へは書き戻しで)。同じロットに終わっていない依頼があれば訊く
#[allow(clippy::too_many_arguments)]
pub fn send(conn: &Connection, report: &Report, lot_no: &str, summary: &str, terminal: &str, replace: bool, again: bool, now: &str,
            new_id: &mut dyn FnMut() -> String) -> Result<Done, String> {
    send_paper(conn, &report.title, &freeze(report), lot_no, summary, terminal, replace, again, now, new_id)
}

/// 固めた紙面(`freeze`)を送る
#[allow(clippy::too_many_arguments)]
pub fn send_paper(conn: &Connection, title: &str, paper: &str, lot_no: &str, summary: &str, terminal: &str, replace: bool, again: bool, now: &str,
                  new_id: &mut dyn FnMut() -> String) -> Result<Done, String> {
    if is_test_lot(lot_no) {
        return Ok(no(refuse_test_lot(lot_no, "切断依頼"), "state", ""));
    }
    if paper.chars().count() > MAX_REPORT_CHARS {
        return Ok(no("紙面が大きすぎて送れません。", "too_big", ""));
    }
    let mut replaces = String::new();
    if let Some(last) = open_for_lot(conn, lot_no)?.first() {
        let mine = same(&last.terminal, terminal);
        let sent = last.state == SENT;
        if sent && replace {
            if !mine {
                return Ok(no(format!("前の依頼は {} が送ったものなので、ここから差し替えられません。", last.terminal), "not_mine", ""));
            }
            replaces = last.request_id.clone();
        } else if again && (!sent || !mine) {
            // もう1枚(前のものはそのまま)
        } else if sent && !mine {
            return Ok(no(format!("このロット({lot_no})の切断依頼は {} が {} に送ってあり、倉庫はまだ開いていません(差し替えは送った端末からだけです)。これを別にもう1枚送りますか？(前のものはそのまま残ります)",
                                 last.terminal, last.sent_at), "need_confirm", &last.request_id));
        } else if sent {
            return Ok(no(format!("このロット({lot_no})の切断依頼は {} にもう送ってあり、倉庫はまだ開いていません。前のものを取り消して、これに差し替えますか？", last.sent_at),
                         "need_confirm", &last.request_id));
        } else {
            let (who, at) = last.by(RECEIVED).unwrap_or(("", ""));
            return Ok(no(format!("このロット({lot_no})の切断依頼は、倉庫 {who} が {at} にもう受け取っています。これを別にもう1枚送りますか？(前のものはそのまま残ります)"),
                         "need_confirm", &last.request_id));
        }
    }
    let rid = new_id();
    let tx = conn.unchecked_transaction().map_err(e)?;
    if !replaces.is_empty() {
        tx.execute(&format!("INSERT INTO {EVENT_TABLE} (依頼ID, 状態, 端末, 側, 日時) VALUES (?, ?, ?, ?, ?)"), params![replaces, CANCELLED, terminal, SIDE_FIELD, now]).map_err(e)?;
    }
    tx.execute(&format!("INSERT INTO {TABLE} (依頼ID, LotNo, 要約, 送った端末, 送った日時, 題名, 紙面, 差し替え元) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"),
               params![rid, lot_no, summary, terminal, now, title, paper, replaces]).map_err(e)?;
    tx.commit().map_err(e)?;
    log::info(NAME, &format!("切断依頼を送りました: Lot={lot_no} 依頼ID={rid} 端末={terminal}"));
    let mut message = format!("切断依頼(Lot {lot_no})を倉庫へ送りました。");
    if !replaces.is_empty() {
        message.push_str("前に送ったものは取り消しました。");
    }
    Ok(Done { ok: true, message, reason: "", request_id: rid })
}

/// 状態を1つ進める(順番に合わなければ断る)
pub fn mark(conn: &Connection, id: &str, state: &str, terminal: &str, side: &str, now: &str) -> Result<Done, String> {
    let Some(req) = get(conn, id)? else { return Ok(no("その切断依頼は見つかりません。画面を更新してください。", "not_found", "")) };
    let word = match state {
        CANCELLED => {
            if !same(&req.terminal, terminal) {
                return Ok(no(format!("取り消せるのは送った端末({})だけです。", req.terminal), "not_mine", ""));
            }
            if req.state != SENT {
                return Ok(no(state_why(&req, "取り消せません"), "state", ""));
            }
            "取り消しました"
        }
        RECEIVED => {
            if req.state != SENT {
                return Ok(Done { ok: true, ..Default::default() });
            }
            "受け取りました"
        }
        CUT => {
            if req.state != SENT && req.state != RECEIVED {
                return Ok(no(state_why(&req, "切ったにできません"), "state", ""));
            }
            "切ったにしました"
        }
        _ => return Ok(no(format!("知らない状態です: {state}"), "state", "")),
    };
    conn.execute(&format!("INSERT INTO {EVENT_TABLE} (依頼ID, 状態, 端末, 側, 日時) VALUES (?, ?, ?, ?, ?)"), params![req.request_id, state, terminal, side, now]).map_err(e)?;
    log::info(NAME, &format!("切断依頼を「{state}」にしました: Lot={} 依頼ID={} 端末={terminal}({side})", req.lot_no, req.request_id));
    Ok(Done { ok: true, message: format!("切断依頼(Lot {})を{word}。", req.lot_no), reason: "", request_id: req.request_id })
}

fn state_why(req: &Request, verb: &str) -> String {
    let (who, at) = req.by(&req.state).unwrap_or(("", ""));
    match req.state.as_str() {
        RECEIVED => format!("倉庫 {who} が {at} にもう受け取っているので{verb}。"),
        CUT => format!("倉庫 {who} が {at} にもう切っているので{verb}。"),
        CANCELLED => format!("もう取り消されているので{verb}。"),
        _ => format!("{verb}。"),
    }
}

/// '2026-10-05 14:22:31' → '10/05 14:22'
fn short(at: &str) -> String {
    let c: Vec<char> = at.chars().collect();
    let s = |a: usize, b: usize| c[a.min(c.len())..b.min(c.len())].iter().collect::<String>();
    format!("{}/{} {}", s(5, 7), s(8, 10), s(11, 16))
}

pub fn state_text(req: &Request) -> String {
    if req.state == SENT {
        return "倉庫はまだ開いていません".into();
    }
    match req.by(&req.state) {
        Some((who, at)) => format!("{}({}{who} {})", req.state, if req.state == CANCELLED { "" } else { "倉庫 " }, short(at)),
        None => req.state.clone(),
    }
}

/// この端末で送った・押したが、まだ共有へ届いていない切断依頼
pub fn unsent_ids(conn: &Connection) -> HashSet<String> {
    let mut out = HashSet::new();
    for spec in wb::specs().iter().filter(|s| s.sqlite_table == TABLE || s.sqlite_table == EVENT_TABLE) {
        if let Ok(rows) = wb::pending_rows(conn, spec, true) {
            out.extend(rows.iter().map(|r| r.get("依頼ID").py_str()));
        }
    }
    out
}

pub fn to_dict(req: &Request, terminal: &str, material: bool, unsent: &HashSet<String>) -> J {
    let mine = same(&req.terminal, terminal);
    let late = req.late.iter().rev().find(|l| l.0 == CANCELLED && same(&l.1, terminal))
        .map(|l| format!("{} に取り消しを押しましたが、先に倉庫が受け取っていたため取り消せませんでした。", short(&l.2)))
        .unwrap_or_default();
    let kind = match req.state.as_str() { RECEIVED => "warn", CUT => "ok", CANCELLED => "off", _ => "todo" };
    json!({"id": req.request_id, "lot_no": req.lot_no, "summary": req.summary, "terminal": req.terminal, "sent_at": req.sent_at,
           "sent_short": short(&req.sent_at), "title": req.title, "state": req.state, "state_kind": kind, "state_text": state_text(req),
           "mine": mine, "replaced": !req.replaced_by.is_empty(), "replaces": req.replaces, "late": late,
           "unsent": unsent.contains(&req.request_id), "can_cut": material && (req.state == SENT || req.state == RECEIVED),
           "can_cancel": !material && req.state == SENT && mine})
}
