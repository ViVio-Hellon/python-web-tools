//! 試験用の入口(配らない)。手元DB から試験用の共有DB へ、Rust 版の書き戻しで送る
//!
//!   pt-writeback --local <手元DB> --shared <共有DB> [--ids <送信IDの並び(1行1つ)>] [--crash-after <N>] [--now <日時>] [--loops <回数>]
//!
//! 結果は1行の JSON(sent・marked・errors・skipped・crashed)。`--crash-after N` は、N 行目を送ったあと、
//! 手元に「済」と書く前に落ちたことにする(通信が切れた・電源が切れたのと同じ形)。
use std::path::PathBuf;

use pt_biz::writeback as wb;
use serde_json::json;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let local = PathBuf::from(after("--local").expect("--local"));
    let shared = PathBuf::from(after("--shared").expect("--shared"));
    if args.iter().any(|a| a == "--guards") {
        println!("{}", pt_biz::pyjson::dumps(&json!(wb::ensure_guards(&shared, &wb::Guards::default()))));
        return;
    }
    let crash_after: Option<usize> = after("--crash-after").and_then(|v| v.parse().ok());
    let loops: usize = after("--loops").and_then(|v| v.parse().ok()).unwrap_or(1);
    let now = after("--now").unwrap_or_else(|| "2026-12-30 10:00:00".into());
    let mut ids: Vec<String> = after("--ids").map(|p| std::fs::read_to_string(p).unwrap().lines().map(String::from).collect()).unwrap_or_default();
    ids.reverse();
    let mut new_id = move || ids.pop().unwrap_or_else(wb::new_op_id);
    let conn = pt_biz::local_db::get_connection(&local).expect("手元DB");
    let guards = wb::Guards::default();
    let mut total = json!({"sent": 0, "marked": 0, "errors": [], "skipped": "", "crashed": false});
    for _ in 0..loops {
        let mut count = 0usize;
        let mut hook = |_s: &wb::Spec, _row: i64| -> Result<(), String> {
            count += 1;
            if crash_after == Some(count) { Err("ここで落ちた(試験)".into()) } else { Ok(()) }
        };
        let after_send: wb::AfterSend<'_> = if crash_after.is_some() { Some(&mut hook) } else { None };
        match wb::write_back_to(&conn, Some(&shared), &guards, &mut new_id, &now, "共有が見つかりません", &[], after_send) {
            Ok(r) => {
                total["sent"] = json!(total["sent"].as_u64().unwrap() + r.total() as u64);
                total["marked"] = json!(total["marked"].as_u64().unwrap() + r.marked.iter().map(|x| x.1 as u64).sum::<u64>());
                total["errors"].as_array_mut().unwrap().extend(r.errors.into_iter().map(|x| json!(x)));
                if !r.skipped_reason.is_empty() {
                    total["skipped"] = json!(r.skipped_reason);
                }
            }
            Err(m) => {
                total["crashed"] = json!(true);
                total["errors"].as_array_mut().unwrap().push(json!(m));
                break;
            }
        }
    }
    println!("{}", pt_biz::pyjson::dumps(&total));
}
