//! 業8 の部品: 倉庫への発注(元: `packaging_tool/warehouse_service.py`)。
//! 登録は「全部入るか、1行も入らないか」。取り消しは送った端末だけ。付けた印は「まだ送っていない」と覚える。
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value as J};

use crate::import_values::{to_number, Int, Number};
use crate::log;
use crate::memo_store::{py_int, truthy};
use crate::order_comments::{self as oc, is_one};
use crate::pyjson::py_str_plain;
use crate::pynum::{py_float, strip, Value};
use crate::sqlite_toolkit::{error_text, fetch_all, sanitize_for_db, select, update_record, utf8, Retry, Row, Target};
use crate::writeback as wb;

const NAME: &str = "packaging_tool.warehouse_service";
pub const TABLE: &str = "資材パレット注文管理";
pub const STATUS_CANCELLED: &str = "取消済";
pub const STATUS_CONFIRMED: &str = "確認済み";
pub const STATUS_PENDING: &str = "未確認";
pub const NO_CODE: &str = "---";
pub const MAX_SEND_RETRY: u32 = 3;

/// この端末から取り消してよい発注か(送った端末が分からなければ、どこからでも)
pub fn can_cancel_from(sender: &str, terminal: &str) -> bool {
    strip(sender).is_empty() || oc::same(sender, terminal)
}

/// テストロット(`TST` と数字4桁)か
pub fn is_test_lot(lot_no: &str) -> bool {
    let up = strip(lot_no).to_uppercase();
    let c: Vec<char> = up.chars().collect();
    c.len() == 7 && up.starts_with("TST") && c[3..].iter().all(|x| crate::pynum::digit(*x).is_some())
}

pub fn refuse_test_lot(lot: &str, what: &str) -> String {
    format!("テストロット({lot})は確かめ用なので、{what}はできません(本物の発注・依頼・実績に混ざらないように)。")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub ok: bool,
    pub message: String,
}

fn act(ok: bool, message: impl Into<String>) -> Action {
    Action { ok, message: message.into() }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Orders {
    pub ok: bool,
    pub message: String,
    pub mgr_nos: Vec<i64>,
}

pub type Values = Vec<(&'static str, Value)>;
/// 登録と同じまとまりで書き足す処理(登録した中身・管理番号を受け取る)
pub type After<'a> = Option<&'a mut dyn FnMut(&Connection, &[Values], &[i64]) -> rusqlite::Result<()>>;

/// JSON の値を DB の値に
pub fn from_json(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Float(n.as_f64().unwrap_or(f64::NAN))),
        J::String(s) => Value::Text(s.clone()),
        other => Value::Text(py_str_plain(other)),
    }
}

fn number(v: Option<&J>) -> Option<Value> {
    Some(match to_number(&from_json(v?))? {
        Number::Int(Int::Small(i)) => Value::Int(i),
        Number::Int(Int::Big(_)) => return None, // SQLite に入らない大きさ
        Number::Real(f) => Value::Float(f),
    })
}

fn order_values(o: &Map<String, J>, now: &str, sender: &str, new_id: &mut dyn FnMut() -> String) -> Result<Values, String> {
    let text = |k: &str| o.get(k).filter(|v| truthy(v)).map(|v| sanitize_for_db(&py_str_plain(v))).unwrap_or_default();
    let is_ex = o.get("is_ex_order").is_some_and(truthy);
    let (lot_no, hinmei, code) = (text("lot_no"), text("hinmei"), text("hatchu_code"));
    if lot_no.is_empty() || hinmei.is_empty() {
        return Err("LotNo・品名は必須です。".into());
    }
    if is_test_lot(&lot_no) {
        return Err(refuse_test_lot(&lot_no, "発注"));
    }
    if !is_ex && (code.is_empty() || code == NO_CODE) {
        return Err("LotNo・品名・発注コードは必須です。".into());
    }
    let atu = match o.get("atu") {
        Some(J::Number(n)) => n.as_f64(),
        Some(J::String(s)) => py_float(s),
        Some(J::Bool(b)) => Some(*b as i64 as f64),
        _ => None,
    };
    let (Some(atu), Some(haba), Some(take)) = (atu, number(o.get("haba")), number(o.get("take"))) else {
        return Err("厚・幅・丈は数値で入力してください。".into());
    };
    let qty = if is_ex {
        Value::Null
    } else {
        let q = py_int(o.get("hatchu_suu").unwrap_or(&J::Null)).map_err(|_| "発注数を入力してください。".to_string())?;
        if q < 0 || (q == 0 && !o.get("stock_used").is_some_and(truthy)) {
            return Err("発注数は1以上を入力してください。".into());
        }
        Value::Int(q)
    };
    let t = |k: &str| Value::Text(text(k));
    Ok(vec![("登録日時", Value::Text(now.into())), ("LotNo", Value::Text(lot_no)), ("品名", Value::Text(hinmei)), ("発注コード", Value::Text(code)),
            ("単位", t("tani")), ("材質", t("zaisitu")), ("調質", t("choshitu")), ("厚", Value::Float(atu)), ("幅", haba), ("丈", take),
            ("用途コード", t("yoto_code")), ("納入先", t("nounyusaki")), ("発注数", qty), ("送信端末", Value::Text(sender.into())),
            ("発注キー", Value::Text(new_id())), ("受注番号", t("juchu_no")), ("ロットの受注", t("lot_orders"))])
}

/// 全行を1回で登録する。途中で失敗したら1行も残さない(ロックのときだけ全行をやり直す)
pub fn create_orders(conn: &Connection, orders: &[Map<String, J>], terminal: &str, now: &str, new_id: &mut dyn FnMut() -> String, mut after: After<'_>) -> Orders {
    let no = |message: String| Orders { ok: false, message, mgr_nos: vec![] };
    if orders.is_empty() {
        return no("送る発注がありません。".into());
    }
    let mut rows = Vec::new();
    for (i, o) in orders.iter().enumerate() {
        match order_values(o, now, terminal, new_id) {
            Ok(v) => rows.push(v),
            Err(why) => return no(if orders.len() > 1 { format!("{}行目: {why}", i + 1) } else { why }),
        }
    }
    let cols: Vec<&str> = rows[0].iter().map(|x| x.0).collect();
    let sql = format!("INSERT INTO {TABLE} ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", "));
    let mut last = String::new();
    for attempt in 1..=MAX_SEND_RETRY + 1 {
        let work = (|| -> rusqlite::Result<Vec<i64>> {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let mut made = Vec::new();
            for v in &rows {
                conn.execute(&sql, params_from_iter(v.iter().map(|x| &x.1)))?;
                made.push(conn.last_insert_rowid());
            }
            if let Some(f) = after.as_mut() {
                f(conn, &rows, &made)?;
            }
            conn.execute_batch("COMMIT")?;
            Ok(made)
        })();
        match work {
            Ok(mgr_nos) => {
                let message = if rows.len() == 1 { "倉庫へ発注を送信しました。".into() } else { format!("倉庫へ発注を{}行まとめて送信しました。", rows.len()) };
                return Orders { ok: true, message, mgr_nos };
            }
            Err(err) => {
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
                last = error_text(&err);
                log::warn(NAME, &format!("発注の登録に失敗しました(全行取り消し {attempt}/{}回目): {last}", MAX_SEND_RETRY + 1));
                let low = last.to_lowercase();
                if !low.contains("locked") && !low.contains("busy") {
                    break;
                }
            }
        }
    }
    no(format!("発注登録に失敗しました({last})。1行も登録していません。時間をおいてもう一度送信してください。"))
}

/// 同じ LotNo で出して、まだ取り消していない発注(新しい順)。Err は「読めない」(strict のときだけ)
pub fn already_sent(conn: &Connection, lot_no: &str, strict: bool) -> Result<Vec<J>, String> {
    let lot = strip(lot_no);
    if lot.is_empty() {
        return Ok(vec![]);
    }
    let sql = format!("SELECT 登録日時, 品名, 発注数, 確認済み FROM {TABLE} WHERE LotNo = ? AND (取り消し済 IS NULL OR 取り消し済 <> '1') ORDER BY 登録日時 DESC, 管理番号 DESC");
    match select(conn, &sql, &[Value::Text(lot.into())], &utf8) {
        Ok(rows) => Ok(rows
            .iter()
            .map(|r| {
                let q = r.get("発注数");
                json!({"registered": r.get("登録日時").text_or_empty(), "hinmei": r.get("品名").text_or_empty(),
                       "qty": if matches!(q, Value::Null) { String::new() } else { q.py_str() }, "confirmed": is_one(r.get("確認済み"))})
            })
            .collect()),
        Err(err) => {
            let m = error_text(&err);
            log::warn(NAME, &format!("送信済みの発注を読めません: {m}"));
            if strict && !crate::source_db::is_missing_error(&m) { Err(m) } else { Ok(vec![]) }
        }
    }
}

pub fn status_of(row: &Row) -> &'static str {
    if is_one(row.get("取り消し済")) {
        STATUS_CANCELLED
    } else if is_one(row.get("確認済み")) {
        STATUS_CONFIRMED
    } else {
        STATUS_PENDING
    }
}

/// 発注の一覧(登録日時の新しい順)。「状態」を足して返す
pub fn list_orders(conn: &Connection, keyword: &str, date_filter: &str, include_cancelled: bool) -> Vec<Row> {
    let mut cond = vec!["1=1".to_string()];
    let mut params = Vec::new();
    if !include_cancelled {
        cond.push("(取り消し済 IS NULL OR 取り消し済 <> '1')".into());
    }
    if !keyword.is_empty() {
        cond.push("(LotNo LIKE ? OR 品名 LIKE ? OR 発注コード LIKE ? OR 用途コード LIKE ? OR 納入先 LIKE ?)".into());
        params = vec![Value::Text(format!("%{keyword}%")); 5];
    }
    match date_filter {
        "today" => cond.push("date(登録日時) = date('now', 'localtime')".into()),
        "week" => cond.push("date(登録日時) >= date('now', 'localtime', '-6 days')".into()),
        "month" => cond.push("date(登録日時) >= date('now', 'localtime', '-29 days')".into()),
        _ => {}
    }
    let sql = format!("SELECT * FROM {TABLE} WHERE {} ORDER BY 登録日時 DESC", cond.join(" AND "));
    let mut rows = fetch_all(conn, &sql, &params, "list_orders", Retry::default()).unwrap_or_default();
    for r in &mut rows {
        let s = status_of(r);
        r.0.push(("状態".into(), Value::Text(s.into())));
    }
    rows
}

fn one(conn: &Connection, sql: &str, params: &[Value]) -> Result<Option<Row>, String> {
    Ok(select(conn, sql, params, &utf8).map_err(|e| error_text(&e))?.into_iter().next())
}

/// 断った理由を、いまの状態から言う
fn refusal(conn: &Connection, mgr_no: i64, cannot: &str) -> Result<String, String> {
    let Some(row) = oc::order(conn, mgr_no)? else {
        return Ok("この発注は一覧にありません(共有で消えたか、入れ替わりました)。画面を更新してください。".into());
    };
    Ok(match status_of(&row) {
        STATUS_CANCELLED => format!("この発注は取り消し済みのため、{cannot}。"),
        STATUS_CONFIRMED if cannot.starts_with("確認") => "この発注はもう確認済みです(ほかの端末で確認されています)。".into(),
        STATUS_CONFIRMED => format!("この発注は倉庫が確認済みのため、{cannot}。"),
        _ if cannot.starts_with("確認を外") => "この発注はもう未確認です(ほかの端末で確認が外されています)。".into(),
        _ => format!("{cannot}でした。画面を更新してください。"),
    })
}

fn order_spec() -> wb::Spec {
    wb::specs().into_iter().find(|s| s.sqlite_table == TABLE).expect("倉庫発注の書き戻しの決まり")
}

fn change(conn: &Connection, mgr_no: i64, cond: &str, values: &[(&str, Value)], cannot: &str) -> Result<Option<Action>, String> {
    let r = update_record(conn, TABLE, Target::Where(cond, vec![Value::Int(mgr_no)]), values, Retry::default());
    if r.reason == "not_found" {
        return Ok(Some(act(false, refusal(conn, mgr_no, cannot)?)));
    }
    if !r.ok {
        return Ok(Some(act(false, format!("更新に失敗しました。({})", r.error.unwrap_or_else(|| "None".into())))));
    }
    Ok(None)
}

pub fn confirm_order(conn: &Connection, mgr_no: i64, now: &str) -> Result<Action, String> {
    let cond = "管理番号 = ? AND (取り消し済 IS NULL OR 取り消し済 <> '1') AND (確認済み IS NULL OR 確認済み <> '1')";
    if let Some(no) = change(conn, mgr_no, cond, &[("確認済み", Value::Text("1".into())), ("確認日時", Value::Text(now.into()))], "確認済みにできません")? {
        return Ok(no);
    }
    wb::mark_pending(conn, &order_spec(), mgr_no)?;
    Ok(act(true, "確認済みにしました。"))
}

pub fn cancel_order(conn: &Connection, mgr_no: i64, terminal: &str, now: &str) -> Result<Action, String> {
    if let Some(r) = one(conn, &format!("SELECT 送信端末 FROM {TABLE} WHERE 管理番号 = ?"), &[Value::Int(mgr_no)])? {
        let sender = r.get("送信端末").text_or_empty();
        if !can_cancel_from(&sender, terminal) {
            return Ok(act(false, format!("この発注は {sender} から送られたものです。取り消しは送った端末からしかできません。")));
        }
    }
    let cond = "管理番号 = ? AND (確認済み IS NULL OR 確認済み <> '1') AND (取り消し済 IS NULL OR 取り消し済 <> '1')";
    if let Some(no) = change(conn, mgr_no, cond, &[("取り消し済", Value::Text("1".into())), ("取り消し日時", Value::Text(now.into()))], "取り消せません")? {
        return Ok(no);
    }
    wb::mark_pending(conn, &order_spec(), mgr_no)?;
    Ok(act(true, "発注を取り消しました。"))
}

/// 倉庫の「確認を外す」(未確認に戻し、現場が気づけるようコメントを残す)
pub fn unconfirm_order(conn: &Connection, mgr_no: i64, terminal: &str, now: &str, new_id: &mut dyn FnMut() -> String) -> Result<Action, String> {
    let stamp = one(conn, &format!("SELECT 確認日時 FROM {TABLE} WHERE 管理番号 = ?"), &[Value::Int(mgr_no)])?
        .map(|r| strip(&r.get("確認日時").text_or_empty()).to_string())
        .unwrap_or_default();
    let cond = "管理番号 = ? AND 確認済み = '1' AND (取り消し済 IS NULL OR 取り消し済 <> '1')";
    if let Some(no) = change(conn, mgr_no, cond, &[("確認済み", Value::Null), ("確認日時", Value::Null)], "確認を外せません")? {
        return Ok(no);
    }
    wb::mark_unset_pending(conn, &order_spec(), mgr_no, &stamp)?;
    let when: String = stamp.replace('T', " ").chars().take(16).collect();
    let when = if when.is_empty() { "不明".to_string() } else { when };
    let note = oc::add(conn, mgr_no, &format!("倉庫が確認を外しました(元の確認日時: {when})。未確認に戻りました。"), terminal, oc::SIDE_MATERIAL, now, new_id)?;
    let mut message = "確認を外しました。未確認に戻りました。".to_string();
    if note.ok {
        message.push_str("現場が気づけるよう、この発注にコメントを残しました。");
    } else {
        message.push_str(&format!("(コメントは残せませんでした: {})", note.message));
    }
    Ok(act(true, message))
}

const IDENTITY: [&str; 5] = ["取込元管理番号", "発注キー", "登録日時", "LotNo", "品名"];

/// 取り込み直しても変わらない、その発注の見分け方
pub fn identity(conn: &Connection, mgr_no: i64) -> Result<Option<Row>, String> {
    one(conn, &format!("SELECT {} FROM {TABLE} WHERE 管理番号 = ?", IDENTITY.join(", ")), &[Value::Int(mgr_no)])
}

/// 取り込み直したあとの、同じ発注の管理番号(見つからなければ元の番号)
pub fn find_again(conn: &Connection, mgr_no: i64, before: Option<&Row>) -> Result<i64, String> {
    let Some(b) = before else { return Ok(mgr_no) };
    if identity(conn, mgr_no)?.is_some_and(|now| now.0 == b.0) {
        return Ok(mgr_no);
    }
    let find = |cond: &str, params: &[Value]| -> Result<Option<i64>, String> {
        Ok(one(conn, &format!("SELECT 管理番号 FROM {TABLE} WHERE {cond}"), params)?.and_then(|r| match r.get("管理番号") { Value::Int(i) => Some(*i), _ => None }))
    };
    let src = b.get("取込元管理番号");
    if !matches!(src, Value::Null) && !matches!(src, Value::Text(s) if s.is_empty()) {
        if let Some(n) = find("取込元管理番号 = ?", &[src.clone()])? {
            return Ok(n);
        }
    }
    if b.get("発注キー").truthy() {
        if let Some(n) = find("発注キー = ?", &[b.get("発注キー").clone()])? {
            return Ok(n);
        }
    }
    let params = [b.get("登録日時").clone(), b.get("LotNo").clone(), b.get("品名").clone()];
    Ok(find("登録日時 = ? AND LotNo = ? AND 品名 = ? ORDER BY 管理番号 LIMIT 1", &params)?.unwrap_or(mgr_no))
}
