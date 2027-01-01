//! 選定ログを日ごとのファイルに残し、あとから読む(元: `packaging_tool/selection_log_store.py`)
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pt_biz::pyjson::{self, py_str_plain};
use pt_biz::pynum::strip;
use pt_biz::user_log::Line;
use pt_biz::log;
use serde_json::{json, Map, Value as J};

const NAME: &str = "packaging_tool.selection_log_store";
/// 残す日数
const KEEP_DAYS: usize = 60;
/// 一度に読む上限
const READ_LIMIT: usize = 5000;
static WRITING: Mutex<()> = Mutex::new(());

pub fn folder(local: &Path) -> PathBuf {
    local.join("logs").join("selection")
}
pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}
fn is_date(text: &str) -> bool {
    text.len() == 10 && text.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })
}
/// 1行足す。書けなくても選定は続ける
pub fn append(folder: &Path, l: &Line) {
    let mut m = Map::new();
    for (k, v) in [("at", json!(l.at)), ("login_id", json!(l.login_id)), ("pc_name", json!(l.pc_name)), ("text", json!(l.text)), ("emphasis", json!(l.emphasis)), ("area", json!(l.area))] {
        m.insert(k.into(), v);
    }
    let day = l.at.get(..10).map_or_else(today, String::from);
    let text = format!("{}\n", pyjson::dumps(&J::Object(m))).replace('\n', if cfg!(windows) { "\r\n" } else { "\n" });
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let wrote = std::fs::create_dir_all(folder).and_then(|_| std::fs::OpenOptions::new().create(true).append(true).open(folder.join(format!("{day}.jsonl")))).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = wrote {
        log::warn(NAME, &format!("選定ログを残せませんでした: {e}"));
    }
}
/// 残っている日。新しい順
pub fn days(folder: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(folder).into_iter().flatten().flatten()
        .filter_map(|f| f.file_name().to_str()?.strip_suffix(".jsonl").filter(|d| is_date(d)).map(String::from)).collect();
    found.sort_by(|a, b| b.cmp(a));
    found
}
/// その日の行。壊れた行はその行だけ飛ばす
pub fn read_day(folder: &Path, date: &str) -> Vec<J> {
    read(folder, date, READ_LIMIT)
}
fn read(folder: &Path, date: &str, limit: usize) -> Vec<J> {
    if !is_date(date) {
        return vec![];
    }
    let Ok(text) = std::fs::read_to_string(folder.join(format!("{date}.jsonl"))) else { return vec![] };
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(limit)..].iter().filter_map(|l| pyjson::loads(l).ok()).collect()
}
fn field(row: &J, key: &str) -> String {
    row.get(key).map_or(String::new(), py_str_plain)
}
/// 日ごとのまとめ
pub fn summaries(folder: &Path) -> Vec<J> {
    days(folder).iter().map(|d| {
        let rows = read(folder, d, usize::MAX);
        let mut people: Vec<String> = vec![];
        for r in &rows {
            let (login, pc) = (field(r, "login_id"), field(r, "pc_name"));
            let (login, pc) = (strip(&login), strip(&pc));
            let who = if !login.is_empty() && !pc.is_empty() { format!("{login} @ {pc}") } else { format!("{login}{pc}") };
            if !who.is_empty() && !people.contains(&who) {
                people.push(who);
            }
        }
        json!({"date": d, "lines": rows.len(), "people": people, "first_at": rows.first().map_or(String::new(), |r| field(r, "at")), "last_at": rows.last().map_or(String::new(), |r| field(r, "at"))})
    }).collect()
}
/// 古い日を消す
pub fn prune(folder: &Path) {
    let gone: Vec<String> = days(folder).into_iter().skip(KEEP_DAYS).filter(|d| std::fs::remove_file(folder.join(format!("{d}.jsonl"))).is_ok()).collect();
    if !gone.is_empty() {
        log::info(NAME, &format!("選定ログの古い日を消しました({KEEP_DAYS}日ぶん残します): {}", gone.join(", ")));
    }
}
