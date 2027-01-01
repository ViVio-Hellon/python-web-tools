//! 選定ログ(元: `app/routes/log.py`)
use pt_biz::log;
use pt_biz::pyjson::py_str_plain;
use pt_biz::pynum::{digit, strip};
use pt_biz::user_log::Line;
use serde_json::{json, Value as J};

use super::Answer;
use crate::frame::Ctx;
use crate::selection_log as store;
use crate::web::{parse_int, truthy, Reply};

/// 一度に返す行の上限
const MAX_ROWS: usize = 500;
/// 種別(表示の絞り込み)。上から順に当てる
fn kind_of(text: &str) -> &'static str {
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    let head = strip_start(text);
    let head = strip_start(head.strip_prefix(['×', '✕']).unwrap_or(head));
    if head.starts_with("除外") || has(&["範囲外", "桁数偶数", "属性不一致"]) {
        "exclude"
    } else if has(&["未取り込み", "取得できません", "引けません", "失敗"]) {
        "warn"
    } else if has(&["採用", "決定", "選定しました"]) || text.match_indices("PASS").any(|(i, _)| text[i + 4..].chars().next().and_then(digit).is_some()) {
        "decide"
    } else {
        "info"
    }
}
fn strip_start(text: &str) -> &str {
    text.trim_start_matches(|c: char| strip(c.encode_utf8(&mut [0; 4])).is_empty())
}

fn row(l: &Line) -> J {
    let who = if !l.login_id.is_empty() && !l.pc_name.is_empty() { format!("{} @ {}", l.login_id, l.pc_name) } else { format!("{}{}", l.login_id, l.pc_name) };
    json!({"seq": l.seq, "text": l.text, "emphasis": l.emphasis, "kind": kind_of(&l.text), "area": l.area, "at": l.at, "who": who})
}
fn stored(v: &J) -> J {
    let s = |k: &str| v.get(k).map_or(String::new(), py_str_plain);
    row(&Line { text: s("text"), emphasis: v.get("emphasis").is_some_and(truthy), seq: 0, at: s("at"), login_id: s("login_id"), pc_name: s("pc_name"), area: s("area") })
}
fn yes(v: J) -> Answer {
    Ok(Some(Reply::json(200, &v)))
}
pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let folder = store::folder(&c.app.conf.local);
    match (method, parts) {
        ("GET", ["log"]) => {
            let (rows, last, n) = {
                let d = c.desk();
                let all = &d.ulog.entries;
                (all.iter().skip(all.len().saturating_sub(MAX_ROWS)).map(row).collect::<Vec<_>>(), d.ulog.last_seq, all.len())
            };
            let n_text = n.to_string();
            let badges = [("log", [n_text.as_str(), "todo", ""])];
            let own = json!({"initial": rows, "kind_label": {"decide": "決定", "exclude": "除外", "warn": "警告", "info": "情報"}, "last_seq": last});
            c.page_with("log.html", "log", own, if n > 0 { &badges } else { &[] }).map(Some)
        }
        ("GET", ["api", "log"]) => {
            let since = parse_int(&c.req.arg_or("since", "0")).unwrap_or(0);
            let d = c.desk();
            let later: Vec<&Line> = d.ulog.entries.iter().filter(|l| l.seq as i64 > since).collect();
            let reset = later.len() > MAX_ROWS || later.first().is_some_and(|l| l.seq as i64 > since + 1);
            let rows: Vec<J> = later[later.len().saturating_sub(MAX_ROWS)..].iter().map(|l| row(l)).collect();
            yes(json!({"rows": rows, "last_seq": d.ulog.last_seq, "total": d.ulog.entries.len(), "reset": reset}))
        }
        ("GET", ["api", "log", "days"]) => yes(json!({"today": store::today(), "days": store::summaries(&folder)})),
        ("GET", ["api", "log", "day", date]) => {
            let rows: Vec<J> = store::read_day(&folder, date).iter().map(stored).collect();
            yes(json!({"date": date, "shown": rows.len(), "rows": rows}))
        }
        ("POST", ["api", "log", "clear"]) => {
            let mut d = c.desk();
            d.ulog.clear();
            log::info("app", "選定ログを消去しました");
            yes(json!({"ok": true, "last_seq": d.ulog.last_seq, "message": "選定ログを消去しました"}))
        }
        _ => Ok(None),
    }
}
