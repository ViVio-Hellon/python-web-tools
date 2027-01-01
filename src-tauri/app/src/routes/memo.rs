//! メモ(元: `app/routes/memo.py`)
use pt_biz::pyjson;
use pt_biz::{client_store, memo_backup, memo_store as store};
use serde_json::{json, Value as J};

use super::settings::no;
use super::Answer;
use crate::frame::Ctx;
use crate::web::{parse_int, truthy, Reply};

/// メモの印刷の設定(画面の覚え `memo.print`)
fn print_saved(c: &Ctx) -> J {
    client_store::all_values(&c.conn).get("memo.print").and_then(J::as_str).filter(|t| !t.is_empty()).and_then(|t| pyjson::loads(t).ok()).unwrap_or_else(|| json!({}))
}
fn sheets(c: &Ctx, full: bool) -> Result<Vec<J>, store::Fail> {
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    store::list_sheets(&c.conn, &now)?.iter().map(|s| if full { store::get_sheet(&c.conn, s.id).map(|s| s.to_dict(true)) } else { Ok(s.to_dict(false)) }).collect()
}
fn print(c: &Ctx) -> Answer {
    let which = c.req.arg_or("sheet", "");
    let data = if which == "all" { sheets(c, true).ok() } else { parse_int(&which).and_then(|id| store::get_sheet(&c.conn, id).ok()).map(|s| vec![s.to_dict(true)]) };
    let (why, rng) = match &data {
        None => ("印刷するシートが見つかりません。メモの画面から開き直してください。", J::Null),
        Some(_) => ("", c.req.arg("range").and_then(|t| t.split(',').map(parse_int).collect::<Option<Vec<i64>>>()).filter(|n| n.len() == 4)
            .map_or(J::Null, |n| json!([n[0].min(n[2]), n[1].min(n[3]), n[0].max(n[2]), n[1].max(n[3])]))),
    };
    c.page("memo_print.html", "", json!({"data": data.unwrap_or_default(), "rng": rng, "saved": print_saved(c), "token": c.app.conf.token, "why": why})).map(Some)
}
pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let folder = c.app.conf.local.join("data").join("memo_backup");
    let yes = |v: J| Ok(Some(Reply::json(200, &v)));
    match (method, parts) {
        ("GET", ["memo"] | ["memo", "print"]) => {
            store::ensure_tables(&c.conn).map_err(|e| e.to_string())?;
            if parts.len() == 2 {
                return print(c);
            }
            let limits = json!({"rows": store::MAX_ROWS, "cols": store::MAX_COLS, "text": store::MAX_TEXT, "name": store::NAME_MAX, "trash_days": store::TRASH_DAYS});
            let list = sheets(c, false).map_err(|f| format!("{f:?}"))?;
            c.page("memo.html", "memo", json!({"sheets": list, "limits": limits})).map(Some)
        }
        ("GET", ["api", "memo", "sheets", id, "backup"]) if store::sheet_id(id).is_some() => yes(json!({"backup": memo_backup::read(&folder, id)})),
        ("POST", ["api", "memo", "sheets", id, "backup"]) if store::sheet_id(id).is_some() => {
            // 閉じる瞬間は sendBeacon で来る(JSON と名乗れない)
            let body = std::str::from_utf8(&c.req.body).ok().and_then(|t| pyjson::loads(t).ok()).filter(truthy).unwrap_or_else(|| json!({}));
            match memo_backup::write(&folder, id, &body) {
                Ok(()) => yes(json!({"ok": true})),
                Err(m) => no(400, "invalid", &format!("控えを書けません({m})。")),
            }
        }
        ("POST", ["api", "memo", "backup", "import"]) => yes(json!({"moved": memo_backup::import_missing(&folder, c.req.json().get("items").unwrap_or(&json!({})))})),
        (_, ["api", "memo", rest @ ..]) => {
            match store::answer(&c.conn, method, rest, &c.req.json().0, &chrono::Local::now().naive_local(), &|id| memo_backup::read(&folder, &id.to_string())) {
                store::Reply::Json(status, v) => Ok(Some(Reply::json(status, &v))),
                store::Reply::Python => Ok(None),
            }
        }
        _ => Ok(None),
    }
}
