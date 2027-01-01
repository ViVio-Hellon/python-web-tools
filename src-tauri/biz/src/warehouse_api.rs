//! 業8 倉庫連携の道(元: `app/routes/warehouse.py`・`presenters/warehouse.py`)。
//!
//! まだ Python に残っている持ち物(いまのモード・端末・下書き・共有からの取り込み)は、`Ctx` と `Hooks` で受け取る。
//! 資材選択の作業状態を使う「送信」「切断依頼を送る」は、確かめまで Python が行い、書くところだけ `ask` で頼まれる。
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use chrono::NaiveDateTime;
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use crate::cut_requests as cr;
use crate::memo_store::{py_int, truthy};
use crate::order_comments as oc;
use crate::order_export as oe;
use crate::pyjson::py_str_plain;
use crate::pynum::{strip, Value};
use crate::sqlite_toolkit::Row;
use crate::stock_reserve::{self as sr, j};
use crate::warehouse as ws;
use crate::writeback as wb;

static VIEW: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../data/warehouse_view.json")).expect("warehouse_view.json"));

/// 一覧の見せ方(Python の定数から作ったデータ)
pub fn view_data() -> &'static J {
    &VIEW
}

/// Python が持っているもの(`X-Rust-Context`)
#[derive(Debug, Clone, Default)]
pub struct Ctx {
    pub material: bool,
    pub terminal: String,
    pub raw: Map<String, J>,
}

impl Ctx {
    pub fn parse(text: &str) -> Option<Ctx> {
        let J::Object(raw) = serde_json::from_str(text).ok()? else { return None };
        Some(Ctx { material: raw.get("material")?.as_bool()?, terminal: raw.get("terminal")?.as_str()?.to_string(), raw })
    }
    pub fn side(&self) -> &'static str {
        if self.material { oc::SIDE_MATERIAL } else { oc::SIDE_FIELD }
    }
}

/// まだ Python に残っている仕事
pub trait Hooks {
    /// 共有から取り込み直す。(`refresh`・`order_why`・`drafts_sig`)。しくじっても止めない
    fn catch_up(&self, wait: &str, force: bool) -> J;
    /// 書いたあと。送り始め、共有が見えなければ添える一言
    fn after_write(&self, note: bool) -> String;
}

pub enum Reply {
    Json(u16, J),
    /// Python にそのまま渡す(紙面の組み立てなど)
    Python,
}

fn err(status: u16, code: &str, message: impl Into<String>) -> Reply {
    Reply::Json(status, json!({"error": {"code": code, "message": message.into()}}))
}

// ------------------------------------------------------------------ 一覧
fn cell(v: &Value) -> J {
    if matches!(v, Value::Null) { json!("") } else { j(v) }
}

fn text(r: &Row, k: &str) -> String {
    r.get(k).text_or_empty()
}

fn order_summary(r: &Row, short: bool) -> String {
    const JOIN: &str = "・";
    let split = |k: &str| -> Vec<String> { text(r, k).split(JOIN).filter(|x| !strip(x).is_empty()).map(String::from).collect() };
    let (included, every) = (split("受注番号"), split("ロットの受注"));
    if included.is_empty() {
        return String::new();
    }
    let all = included.join(JOIN);
    let others: Vec<&str> = every.iter().filter(|o| !included.contains(o)).map(String::as_str).collect();
    if short {
        return if every.len() > 1 { format!("{all}({}件中{}件)", every.len(), included.len()) } else { included[0].clone() };
    }
    if !others.is_empty() {
        return format!("{all}(このロットのほかのオーダー {} はこの発注に含まない)", others.join(JOIN));
    }
    if every.len() > 1 { format!("{all}(このロットの全オーダー)") } else { included[0].clone() }
}

/// Python の `urllib.parse.quote(文字)`
pub fn quote(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn unsent_orders(conn: &Connection) -> HashSet<i64> {
    wb::pending_rows(conn, &wb::specs()[0], true).unwrap_or_default().iter().map(|r| crate::patterns::pt_long(r.get("管理番号"))).collect()
}

/// 一覧(`presenter.to_dict(build(…))` と同じ中身)
pub fn view(conn: &Connection, keyword: &str, date_filter: &str, include_cancelled: bool, terminal: &str, material: bool) -> Map<String, J> {
    let date_filter = if ["today", "week", "month"].contains(&date_filter) { date_filter } else { "" };
    let raw = ws::list_orders(conn, strip(keyword), date_filter, include_cancelled || !material);
    let unsent = unsent_orders(conn);
    let notes = oc::summaries(conn, terminal, if material { oc::SIDE_MATERIAL } else { oc::SIDE_FIELD });
    let (mut pending, mut unread) = (0, 0);
    let mut rows = Vec::new();
    for r in &raw {
        let status = ws::status_of(r);
        let sender = strip(&text(r, "送信端末")).to_string();
        let mine = ws::can_cancel_from(&sender, terminal);
        let key = oc::order_key(r);
        let note = notes.iter().find(|n| !key.is_empty() && n.0 == key).map(|n| n.1.clone()).unwrap_or_default();
        pending += (status == ws::STATUS_PENDING) as i64;
        unread += note.unread;
        let mut values = Map::new();
        for c in VIEW["order_columns"].as_array().into_iter().flatten().filter_map(J::as_str) {
            values.insert(c.into(), cell(r.get(c)));
        }
        values.insert("オーダー".into(), json!(order_summary(r, true)));
        values.insert("オーダーの内訳".into(), json!(order_summary(r, false)));
        let at = strip(&text(r, "取り消し日時")).to_string();
        let why = match status {
            ws::STATUS_CONFIRMED => if material { "確認済みです" } else { "倉庫が確認済みのため取り消せません" }.to_string(),
            ws::STATUS_CANCELLED => format!("{}{}", if material { "現場で取り消されています" } else { "取り消し済みです" }, if at.is_empty() { String::new() } else { format!("(取消日時: {at})") }),
            _ if !material && !mine => format!("{sender} が送った発注です(取り消しは送った端末から)"),
            _ => "この画面からできる操作はありません".into(),
        };
        let lot = strip(&text(r, "LotNo")).to_string();
        rows.push(json!({
            "mgr_no": j(r.get("管理番号")), "values": values, "status": status,
            "status_kind": match status { ws::STATUS_PENDING => "warn", ws::STATUS_CONFIRMED => "ok", _ => "off" },
            "can_confirm": material && status == ws::STATUS_PENDING, "can_cancel": !material && status == ws::STATUS_PENDING && mine,
            "can_unconfirm": material && status == ws::STATUS_CONFIRMED, "why": why,
            "unsent": unsent.contains(&crate::patterns::pt_long(r.get("管理番号"))),
            "comments": note.count, "unread": note.unread, "unseen_mine": note.unseen_mine, "seen_mine": note.seen_mine,
            "partner": if material { oc::SIDE_FIELD } else { oc::SIDE_MATERIAL }, "latest_comment": note.latest, "comment_why": oc::closed_why(r),
            "lot_url": if lot.is_empty() { String::new() } else { format!("/lot?lot={}", quote(&lot)) }, "lot_no": lot}));
    }
    let mut out = VIEW["static"].as_object().cloned().unwrap_or_default();
    for (k, v) in [("found", json!(rows.len())), ("message", json!(if rows.is_empty() { "該当する発注はありません。" } else { "" })), ("rows", J::Array(rows)), ("keyword", json!(keyword)),
                   ("date_filter", json!(date_filter)), ("include_cancelled", json!(include_cancelled)), ("pending", json!(pending)), ("unread_comments", json!(unread))] {
        out.insert(k.into(), v);
    }
    out
}

pub fn same_lot_text(lot_no: &str, sent: &[J]) -> String {
    format!("このロット({lot_no})は、すでに {}件 発注しています。", sent.len())
}

/// 送る前に欄の下へ出す一言(送信済みが無ければ空)
pub fn same_lot_note(lot_no: &str, sent: &[J]) -> String {
    let Some(last) = sent.first() else { return String::new() };
    let s = |k: &str| last[k].as_str().unwrap_or("").to_string();
    let qty = if s("qty").is_empty() { "---".into() } else { s("qty") };
    format!("{}(最新: {}　{}　発注数:{qty}{})。同じものなら二重発注です。追加の注文なら、そのまま送れます。",
            same_lot_text(lot_no, sent).trim_end_matches('。'), s("registered"), s("hinmei"), if last["confirmed"] == true { "・倉庫確認済" } else { "" })
}

// ------------------------------------------------------------------ 道
fn body_text(b: &Map<String, J>, k: &str) -> String {
    b.get(k).filter(|v| truthy(v)).map(py_str_plain).unwrap_or_default()
}

fn query<'a>(q: &'a [(String, String)], k: &str) -> &'a str {
    q.iter().find(|x| x.0 == k).map(|x| x.1.as_str()).unwrap_or("")
}

fn comments_body(conn: &Connection, ctx: &Ctx, mgr_no: i64, extra: &[(&str, J)]) -> Result<J, String> {
    let row = oc::order(conn, mgr_no)?;
    let list = oc::comments_for(conn, mgr_no, &ctx.terminal, ctx.side())?;
    let mut out = json!({"mgr_no": mgr_no, "comments": list.iter().map(oc::to_dict).collect::<Vec<_>>(), "max_length": oc::MAX_LENGTH,
                         "write_why": row.as_ref().map(oc::closed_why).unwrap_or_else(|| "この発注は一覧にありません。画面を更新してください。".into())});
    for (k, v) in extra {
        out[*k] = v.clone();
    }
    Ok(out)
}

pub fn cut_list(conn: &Connection, ctx: &Ctx) -> Result<J, String> {
    let unsent = cr::unsent_ids(conn);
    let items: Vec<J> = cr::recent(conn, cr::LIST_LIMIT)?.iter().map(|r| cr::to_dict(r, &ctx.terminal, ctx.material, &unsent)).collect();
    let unread = items.iter().filter(|i| i["state"] == cr::SENT && i["replaced"] == false).count();
    Ok(json!({"items": items, "material": ctx.material, "unread": unread}))
}

/// 1件の要求に答える。`parts` は道を `/` で分けたもの(%xx は戻してある)
#[allow(clippy::too_many_arguments)]
pub fn answer(conn: &Connection, method: &str, parts: &[&str], q: &[(String, String)], body: &Map<String, J>, ctx: &Ctx, hooks: &dyn Hooks,
              now: &NaiveDateTime, new_id: &mut dyn FnMut() -> String) -> Reply {
    route(conn, method, parts, q, body, ctx, hooks, now, new_id).unwrap_or_else(|m| {
        crate::log::error("app.routes.warehouse", &format!("思わぬエラー: {method} /{}: {m}", parts.join("/")));
        err(500, "internal", format!("思わぬエラーが起きました({m})。もう一度試しても同じなら、担当に伝えてください(設定 →「ログ」で中身を見られます)。"))
    })
}

#[allow(clippy::too_many_arguments)]
fn route(conn: &Connection, method: &str, parts: &[&str], q: &[(String, String)], body: &Map<String, J>, ctx: &Ctx, hooks: &dyn Hooks,
         now: &NaiveDateTime, new_id: &mut dyn FnMut() -> String) -> Result<Reply, String> {
    let stamp = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let no_target = || err(400, "bad_mgr_no", "対象が指定されていません");
    let list = |extra: &J| -> Reply {
        let mut out = view(conn, query(q, "q"), query(q, "period"), query(q, "cancelled") == "1", &ctx.terminal, ctx.material);
        for k in ["order_why", "drafts_sig", "refresh"] {
            if let Some(v) = extra.get(k) {
                out.insert(k.into(), v.clone());
            }
        }
        Reply::Json(200, J::Object(out))
    };
    Ok(match (method, parts) {
        ("GET", ["api", "warehouse", "orders"]) => list(&J::Object(ctx.raw.clone())),
        ("POST", ["api", "warehouse", "refresh"]) => {
            let watch = query(q, "only_if_changed") == "1";
            let got = hooks.catch_up(if watch { "page" } else { "button" }, !watch);
            if got.get("refresh").is_none() {
                return Err(got["error"].as_str().unwrap_or("取り込み直せませんでした").into());
            }
            list(&got)
        }
        ("GET", ["api", "warehouse", "same-lot"]) => {
            let lot = strip(query(q, "lot_no")).to_string();
            if lot.is_empty() {
                return Ok(Reply::Json(200, json!({"lot_no": "", "count": 0, "message": ""})));
            }
            hooks.catch_up("action", false);
            let sent = ws::already_sent(conn, &lot, false)?;
            Reply::Json(200, json!({"lot_no": lot, "count": sent.len(), "message": same_lot_note(&lot, &sent)}))
        }
        ("POST", ["api", "warehouse", "export"]) => {
            let (Some(a), Some(b)) = (oe::parse_day(&body_text(body, "start")), oe::parse_day(&body_text(body, "end"))) else {
                let field = if oe::parse_day(&body_text(body, "start")).is_none() { "start" } else { "end" };
                return Ok(Reply::Json(400, json!({"error": {"code": "invalid", "field": field, "message": "開始日と終了日を入れてください。"}})));
            };
            hooks.catch_up("action", false);
            let folder = ctx.raw.get("export_dir").and_then(J::as_str).unwrap_or("");
            let r = oe::export(conn, &body_text(body, "kind"), a, b, Path::new(folder), now)?;
            match r.path {
                Some(p) if r.ok => Reply::Json(200, json!({"ok": true, "message": r.message, "path": p.to_string_lossy()})),
                _ => err(422, "export_failed", r.message),
            }
        }
        ("GET", ["api", "warehouse", "comments"]) => {
            let Ok(n) = py_int(&json!(query(q, "mgr_no"))) else { return Ok(no_target()) };
            let got = comments_body(conn, ctx, n, &[])?;
            if oc::mark_read(conn, n, &ctx.terminal, ctx.side(), &stamp)? > 0 {
                hooks.after_write(false);
            }
            Reply::Json(200, got)
        }
        ("POST", ["api", "warehouse", "comments", "read-all"]) => {
            let n = oc::mark_all_read(conn, &ctx.terminal, ctx.side())?;
            let message = if n > 0 { format!("新しいコメント {n}件を既読にしました(相手には「見た」と伝えていません)。") } else { "新しいコメントはありません。".into() };
            Reply::Json(200, json!({"ok": true, "count": n, "message": message}))
        }
        ("POST", ["api", "warehouse", what @ ("comment" | "cancel" | "confirm" | "unconfirm")]) => {
            let Ok(n) = py_int(body.get("mgr_no").unwrap_or(&J::Null)) else { return Ok(no_target()) };
            // 押す前に共有の変化を取り込む(相手が先に動かしていたら断れるように)。番号は取り込みで変わるので引き直す
            let before = ws::identity(conn, n)?;
            hooks.catch_up("action", false);
            let n = ws::find_again(conn, n, before.as_ref())?;
            if *what == "comment" {
                let r = oc::add(conn, n, &body_text(body, "text"), &ctx.terminal, ctx.side(), &stamp, new_id)?;
                if !r.ok {
                    return Ok(Reply::Json(422, comments_body(conn, ctx, n, &[("error", json!({"code": "rejected", "message": r.message}))])?));
                }
                oc::mark_read(conn, n, &ctx.terminal, ctx.side(), &stamp)?;
                let note = hooks.after_write(true);
                return Ok(Reply::Json(200, comments_body(conn, ctx, n, &[("message", json!(r.message + &note))])?));
            }
            let r = match *what {
                "cancel" => ws::cancel_order(conn, n, &ctx.terminal, &stamp)?,
                "confirm" => ws::confirm_order(conn, n, &stamp)?,
                _ => ws::unconfirm_order(conn, n, &ctx.terminal, &stamp, new_id)?,
            };
            if !r.ok {
                return Ok(Reply::Json(409, json!({"ok": false, "message": r.message, "error": {"code": "conflict", "message": r.message}})));
            }
            let note = hooks.after_write(true);
            Reply::Json(200, json!({"ok": true, "message": r.message + &note}))
        }
        ("GET", ["api", "cut-requests"]) => Reply::Json(200, cut_list(conn, ctx)?),
        ("POST", ["api", "cut-requests", what @ ("cancel" | "cut")]) => {
            hooks.catch_up("action", false);
            let state = if *what == "cut" { cr::CUT } else { cr::CANCELLED };
            let r = cr::mark(conn, &body_text(body, "id"), state, &ctx.terminal, ctx.side(), &stamp)?;
            let mut got = cut_list(conn, ctx)?;
            if !r.ok {
                got["error"] = json!({"code": r.reason, "message": r.message});
                return Ok(Reply::Json(if r.reason == "not_found" { 404 } else { 409 }, got));
            }
            got["message"] = json!(r.message + &hooks.after_write(true));
            Reply::Json(200, got)
        }
        // 紙面は Python が組み立てる。倉庫が開いたら「受け取った」を先に付けておく
        ("GET", ["report", "cut-sent", id]) => {
            if ctx.material && cr::report_of(conn, id).is_some() && cr::get(conn, id)?.is_some_and(|r| r.state == cr::SENT)
                && cr::mark(conn, id, cr::RECEIVED, &ctx.terminal, cr::SIDE_MATERIAL, &stamp)?.ok {
                hooks.after_write(false);
            }
            Reply::Python
        }
        _ => Reply::Python,
    })
}

// ------------------------------------------------------------------ Python からの頼み(`shell_events.ask`)
/// 頼まれた仕事をして答える。知らない仕事は Err
pub fn ask(conn: &Connection, what: &str, b: &J, guards: &wb::Guards, new_id: &mut dyn FnMut() -> String) -> Result<J, String> {
    let s = |k: &str| b[k].as_str().unwrap_or("");
    match what {
        "write_back" => {
            let r = wb::write_back_to(conn, Some(Path::new(s("path"))), guards, new_id, s("now"), "", &[], None)?;
            let m = |v: &[(String, usize)]| J::Object(v.iter().map(|(k, n)| (k.clone(), json!(n))).collect());
            Ok(json!({"sent": m(&r.sent), "marked": m(&r.marked), "errors": r.errors, "skipped": r.skipped_reason}))
        }
        "guards" => Ok(json!({"lines": wb::ensure_guards(Path::new(s("path")), guards)})),
        "orders" => {
            let orders: Vec<Map<String, J>> = b["orders"].as_array().into_iter().flatten().filter_map(|o| o.as_object().cloned()).collect();
            let (terminal, now) = (s("terminal"), s("now"));
            let takes: Vec<sr::Take> = b["reserve"]["takes"].as_array().into_iter().flatten()
                .map(|x| sr::Take { position: x[0].as_str().unwrap_or("").into(), count: x[1].as_i64().unwrap_or(0) }).collect();
            let size = (ws::from_json(&b["reserve"]["size"][0]), ws::from_json(&b["reserve"]["size"][1]));
            let mut more_id = || wb::new_op_id();
            let mut reserve = |c: &Connection, rows: &[ws::Values], _: &[i64]| {
                let f = |k: &str| rows[0].iter().find(|x| x.0 == k).map(|x| x.1.py_str()).unwrap_or_default();
                sr::write_reserve(c, &f("発注キー"), &f("LotNo"), &size.0, &size.1, &takes, terminal, now, &mut more_id)
            };
            let after: ws::After<'_> = if b["reserve"].is_object() { Some(&mut reserve) } else { None };
            let r = ws::create_orders(conn, &orders, terminal, now, new_id, after);
            if let Some(first) = r.mgr_nos.first().filter(|_| r.ok) {
                for c in b["comments"].as_array().into_iter().flatten().filter_map(J::as_str) {
                    oc::add(conn, *first, c, terminal, s("side"), now, new_id)?;
                }
            }
            Ok(json!({"ok": r.ok, "message": r.message, "mgr_nos": r.mgr_nos}))
        }
        "cut_send" => {
            let r = cr::send_paper(conn, s("title"), s("paper"), s("lot_no"), s("summary"), s("terminal"), b["replace"] == true, b["again"] == true, s("now"), new_id)?;
            Ok(json!({"ok": r.ok, "message": r.message, "reason": r.reason, "request_id": r.request_id}))
        }
        _ => Err(format!("知らない頼みです: {what}")),
    }
}
