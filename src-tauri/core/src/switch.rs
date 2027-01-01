//! 区切りごとに「Rust で答えるか、Python に戻すか」(docs/Rust移行台帳.md の決まり 7)。
//!
//! Python に戻すには、次のどちらかに区切りの番号(`業10` など)を書く:
//! - この端末: `<ローカル領域>\data\rust_off.txt`(1行に1つ。`全部` と書けば全部を Python に戻す。`#` から後は覚え書き)
//! - 配る一式: `config/app.json` の `"rust_off": ["業10"]`
//!
//! `rust_off.txt` の書き換えは次の要求から効く(開き直さなくてよい)。`config/app.json` は起動のときに読む。
//! 読めなければ Rust で答える。
use std::path::PathBuf;

use crate::config;

pub fn off_file() -> PathBuf {
    config::local_root().join("data").join("rust_off.txt")
}

fn listed(text: &str, part: &str) -> bool {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .any(|l| l == part || l == "全部")
}

/// この区切りを Rust で答えるか
pub fn rust_on(part: &str) -> bool {
    if let Ok(text) = std::fs::read_to_string(off_file()) {
        if listed(text.trim_start_matches('\u{feff}'), part) {
            return false;
        }
    }
    let conf = config::conf();
    if let Some(list) = conf["rust_off"].as_array() {
        if list.iter().any(|v| v.as_str() == Some(part) || v.as_str() == Some("全部")) {
            return false;
        }
    }
    true
}

/// Python を起こさずに、この exe の中だけで動くか(起動のときに1度だけ決める)。
///
/// **どれか1つでも Python に戻してあれば、Python を起こす**(画面の状態は分けて持てないので、画面ごと Python に戻る)
pub fn native() -> bool {
    static ONE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ONE.get_or_init(|| {
        let file = std::fs::read_to_string(off_file()).unwrap_or_default();
        let conf = config::conf()["rust_off"].as_array().is_some_and(|a| !a.is_empty());
        !conf && !any(file.trim_start_matches('\u{feff}'))
    })
}
fn any(text: &str) -> bool {
    text.lines().any(|l| !l.split('#').next().unwrap_or("").trim().is_empty())
}

/// 手元の作業用 DB(Python の `config.DB_PATH` と同じ決め方)
pub fn local_db_path() -> PathBuf {
    match std::env::var_os("PACKAGING_TOOL_DB_PATH").filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => config::local_root().join("data").join("packaging_tool.db"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書いた区切りだけpythonに戻す() {
        assert!(listed("業10\n", "業10"));
        assert!(listed("  業10  # 試しに戻す\r\n業9", "業9"));
        assert!(!listed("# 業10\n", "業10"));
        assert!(listed("全部", "業3"));
        assert!(!listed("業1", "業10"));
        assert!(any("# 覚え書き\n画面\n") && !any("# 業10\n \n"));
    }
}
