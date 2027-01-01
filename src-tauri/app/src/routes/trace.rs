//! ログの面と、画面の中で起きたエラーの受け口(元: `app/routes/trace.py`)
use std::time::Duration;

use pt_biz::pyjson::py_str_plain;
use pt_biz::{log, logs};
use serde_json::{json, Value as J};

use super::settings::no;
use super::Answer;
use crate::frame::Ctx;
use crate::web::Reply;
use crate::{log_file, log_home, screens};

const NAME: &str = "app.routes.trace";
const CLIENT_TEXT_LIMIT: usize = 4000;
/// 一覧に出す数・同じ操作の行の上限・遅いと見るミリ秒
const LIST_LIMIT: usize = 200;
const OP_LINES_LIMIT: usize = 400;
const SLOW_MS: i64 = 1000;

fn yes(v: J) -> Answer {
    Ok(Some(Reply::json(200, &v)))
}
pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let sites = &c.app.hub.world.sync.sites;
    // 並んでいる分を書き終えてから読む(待つのは上限まで)
    let settled = || {
        if let Some(f) = c.app.log_file.get() {
            f.flush(Duration::from_secs(1));
        }
        log_home::places(sites)
    };
    match (method, parts) {
        ("GET", ["api", "trace", "state"]) => yes(json!({"log_dir": log_home::state(sites)})),
        ("GET", ["api", "trace", "errors"]) => {
            let everyone = c.req.arg("everyone").as_deref() == Some("1");
            yes(json!({"items": logs::list_errors(&settled(), everyone, &c.req.arg_or("q", ""), LIST_LIMIT), "everyone": everyone, "log_dir": log_home::state(sites)}))
        }
        ("GET", ["api", "trace", "errors", id]) => {
            let p = settled();
            let Some(mut row) = logs::read_records(&p, true).into_iter().find(|r| r["ref"] == *id) else {
                return no(404, "not_found", &format!("エラー番号 {id} の記録が見つかりません(ほかの端末か、もう消えた古い記録です)。"));
            };
            let (lines, screen) = (logs::operation_lines(&p, &row, OP_LINES_LIMIT), logs::screen_of(&row));
            (row["operation_lines"], row["screen"]) = (json!(lines), json!(screen));
            if let Some(o) = row.as_object_mut() {
                o.remove("_folder");
            }
            row["why_why"] = json!(logs::why_why_text(&row));
            yes(row)
        }
        ("GET", ["api", "trace", "slow"]) => {
            let (p, day) = (settled(), chrono::Local::now().date_naive());
            let mut path = p.current.join(logs::day_log(day, &p.pc));
            if !path.exists() {
                // 前の版が書いた日(前の場所・前の名前)
                path = logs::sources(&p, false).into_iter().filter(|s| !s.new).map(|s| s.folder.join(logs::old_day_log(day))).find(|f| f.exists()).unwrap_or(path);
            }
            let text = std::fs::read(&path).map_or(String::new(), |b| String::from_utf8_lossy(&b).into_owned());
            yes(logs::slow_operations(&logs::py_splitlines(&text), day, SLOW_MS, LIST_LIMIT))
        }
        ("POST", ["api", "trace", "log-dir"]) => {
            let b = c.req.json();
            match log_home::set(sites, &c.app.hub.admin_password(), &b.text("path"), &b.text("password")) {
                Ok(m) => yes(json!({"message": m, "log_dir": log_home::state(sites)})),
                Err((why, m)) => no(if why == "need_password" { 403 } else { 400 }, why, &m),
            }
        }
        ("POST", ["api", "client-error"]) => {
            let b = c.req.json();
            let text = |k: &str| b.text_or(k).chars().take(CLIENT_TEXT_LIMIT).collect::<String>();
            let id = c.app.refs.make(chrono::Local::now().naive_local(), &mut screens::hex);
            let mut place = text("source");
            if b.on("line") {
                let of = |k: &str| b.get(k).map_or(String::new(), py_str_plain);
                place += &format!(":{}:{}", of("line"), of("column"));
            }
            let message = format!("画面のエラー: {} (画面 {} / {place})", text("message"), text("page"));
            log::operation(log_file::client_operation(&text("page")), || log::with_detail(&text("stack"), || log::error_with_ref(NAME, &id, &message)));
            yes(json!({"ref": id}))
        }
        _ => Ok(None),
    }
}
