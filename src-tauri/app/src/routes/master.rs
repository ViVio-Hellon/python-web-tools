//! マスタ管理(元: `app/routes/master.py`・`packaging_tool/presenters/master.py`)
use pt_biz::master_admin::{self as admin, Look, Refused};
use serde_json::{json, Map, Value as J};

use super::selection::{barred, bound};
use super::Answer;
use crate::frame::Ctx;
use crate::master::places;
use crate::web::{Body, Reply};

/// 表の中身の、画面へ出す形(`Page.to_dict`)。無い欄は空で埋める
fn page(v: &J) -> J {
    let of = |k: &str, other: J| v.get(k).cloned().unwrap_or(other);
    let editable = v["editable"] == true;
    let mut out = json!({"shown": v["rows"].as_array().map_or(0, Vec::len), "row_key": "__行", "can_add_row": of("can_add_row", json!(true)) == true && editable,
        "dupes": {"available": of("dupes_available", json!(false)), "on": of("dupes_on", json!(false)), "text": of("dupes_text", json!("")), "groups": of("dupes_groups", json!(0))}});
    for (keys, other) in [(&["table", "label", "why", "note", "error", "sort", "drop_note", "add_column_note"][..], json!("")), (&["columns", "rows"], json!([])), (&["total"], json!(0)),
                          (&["editable", "missing", "rebuildable", "droppable", "can_add_column"], json!(false)), (&["sort_dir"], json!("asc"))] {
        for k in keys {
            out[*k] = of(k, other.clone());
        }
    }
    out
}
fn view(c: &Ctx, table: &str, look: &Look, message: &str) -> J {
    let sites = &c.app.hub.world.sync.sites;
    let dir = sites.master();
    let mut v = admin::browse(&c.conn, table, look, sites.find_material().as_deref(), sites.find_threshold().as_deref(), &dir, sites.names());
    let why = barred(c, v["table"].as_str().unwrap_or(""));
    v["page"] = page(&v["page"]);
    for f in v["columns"].as_array_mut().into_iter().flatten() {
        f["kind_label"] = json!(admin::kind_label(f["kind"].as_str().unwrap_or("")));
    }
    for (k, x) in [("can_edit", json!(why.is_none())), ("edit_why", json!(why.unwrap_or_default())), ("source_dir", json!(dir.display().to_string())), ("loaded", json!(true)), ("query", json!(look.query)), ("row_key", json!("__行")), ("message", json!(message))] {
        v[k] = x;
    }
    v
}
/// 書いたあとの、面のまるごと。断ったときも同じ形で返す
fn wrote(c: &Ctx, b: &Body, table: &str, done: Result<String, Refused>) -> Answer {
    let (q, sort, dir) = (b.text("q"), b.text("sort"), b.get("sort_dir").map_or("asc".into(), |_| b.text("sort_dir")));
    let look = Look { query: &q, sort: &sort, sort_dir: &dir, dupes: false };
    let mut v = view(c, table, &look, done.as_deref().unwrap_or(""));
    let Err(Refused(message, code)) = done else { return Ok(Some(Reply::json(200, &v))) };
    v["error"] = json!({"code": code, "message": message});
    Ok(Some(Reply::json(match code { admin::BAD_VALUE => 400, admin::NOT_ALLOWED => 403, admin::NO_ROW | admin::ALREADY => 409, _ => 422 }, &v)))
}
pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let ["api", "master", what @ ..] = parts else { return Ok(None) };
    if method == "GET" {
        return match what {
            ["browse"] => {
                let a = |k: &str| c.req.arg_or(k, "");
                let (q, sort, dir) = (a("q"), a("sort"), c.req.arg_or("sort_dir", "asc"));
                Ok(Some(Reply::json(200, &view(c, &a("table"), &Look { query: &q, sort: &sort, sort_dir: &dir, dupes: a("dup") == "1" }, ""))))
            }
            ["access"] => {
                let why = barred(c, &c.req.arg_or("table", ""));
                Ok(Some(Reply::json(200, &json!({"can_edit": why.is_none(), "edit_why": why.unwrap_or_default()}))))
            }
            _ => Ok(None),
        };
    }
    if method != "POST" || !matches!(what, ["row", "save" | "add" | "delete"] | ["table", "create" | "rebuild" | "drop"] | ["column", "add"]) {
        return Ok(None);
    }
    let b = c.req.json();
    let table = b.text("table");
    drop(bound(c));
    let at = places(c.env(), &table, None);
    let raw = |k: &str, other: &str| b.get(k).cloned().unwrap_or_else(|| json!(other));
    let (key, none) = (b.get("key").cloned().unwrap_or(J::Null), Map::new());
    let (values, seen) = (b.get("values").and_then(J::as_object).unwrap_or(&none), b.get("was").and_then(J::as_object));
    let done = match what {
        ["row", "save"] => admin::save_row(&c.conn, &table, &key, values, seen, &at),
        ["row", "add"] => admin::add_row(&c.conn, &table, values, &at),
        ["row", _] => admin::delete_row(&table, &key, seen, &at),
        ["table", "create"] => admin::create_table(&c.conn, &table, &at),
        ["table", "rebuild"] => admin::rebuild_table(&c.conn, &table, &at),
        ["table", _] => {
            let done = admin::drop_table(&table, &b.text("confirm"), &at);
            let shown = if done.is_ok() { "" } else { table.as_str() };
            return wrote(c, &b, shown, done);
        }
        _ => admin::add_column(&table, &raw("name", ""), &raw("kind", "text"), &raw("initial", ""), &at),
    };
    let done = done.map(|m| m + &c.app.hub.world.sync.follow(&c.conn, at.path.as_deref(), &table));
    wrote(c, &b, &table, done)
}
