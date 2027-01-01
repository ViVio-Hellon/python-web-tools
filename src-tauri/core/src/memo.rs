//! メモの未送信の変更の控え(VER4.10.0)── **Rust が直接ファイルに書く**
//!
//! 現場の決め:「メモの未送信の変更は、打っている途中で --stop --force・Python が落ちたとき・PC の電源が
//! 切れたとき(最後の約1秒は除く)・ポートが変わったときにも失わない」。
//!
//! 画面は打つたびに控えを送る(`app/static/js/views/memo.js`)。外枠はそれを Python へ渡さずに、ここで
//! 受けてファイルに書く。Python が落ちていても、止められている途中でも書ける。置き場所と形は Python の
//! `packaging_tool/memo_backup.py` と同じ(Python だけで動かす試験・開発ではそちらが書く)。
//!
//! ```text
//! %LOCALAPPDATA%\PackagingTool\data\memo_backup\<シートID>.json   {"rev": 12, "ops": [...], "at": 1767000000000}
//! ```
//!
//! 書き方: 一時ファイルに書き、ディスクへ確かに書いてから(`sync_all`)名前を替える。電源が切れても、
//! 前の控えか新しい控えのどちらかが残る。

use std::path::PathBuf;

use serde_json::Value;

use crate::config;
pub use pt_biz::memo_backup::valid_id;

pub fn folder() -> PathBuf {
    config::local_root().join("data").join("memo_backup")
}
/// 控え。無い・読めない・中身が空なら `Null`
pub fn read(id: &str) -> Value {
    pt_biz::memo_backup::read(&folder(), id)
}
/// 控えを書く。`ops` が空なら消す
pub fn write(id: &str, body: &Value) -> Result<(), String> {
    pt_biz::memo_backup::write(&folder(), id, body)
}
/// ブラウザに残っていた控えを移す。移した数
pub fn import_missing(items: &Value) -> usize {
    pt_biz::memo_backup::import_missing(&folder(), items)
}

/// 経路 `/api/memo/sheets/<ID>/backup` のシートID
pub fn sheet_of(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/api/memo/sheets/")?.strip_suffix("/backup")?;
    valid_id(id).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 書いて読めて_空なら消え_移しは上書きしない() {
        // 置き場所は環境変数で決まるので、この1つの試験で使う
        let dir = std::env::temp_dir().join(format!("pt_memo_{}", std::process::id()));
        std::env::set_var("PACKAGING_TOOL_LOCAL_DIR", &dir);
        let ops = json!([{"op": "cells", "cells": [{"r": 0, "c": 0, "v": "あ"}]}]);
        write("3", &json!({"rev": 5, "ops": ops, "at": 100})).unwrap();
        assert_eq!(read("3"), json!({"rev": 5, "ops": ops, "at": 100}));
        let names: Vec<_> = std::fs::read_dir(folder()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("3.json")], "一時ファイルは残らない");
        write("3", &json!({"rev": 5, "ops": []})).unwrap();
        assert!(read("3").is_null());

        write("1", &json!({"rev": 9, "ops": [{"op": "size"}], "at": 5})).unwrap();
        let moved = import_missing(&json!({
            "1": json!({"rev": 1, "ops": [{"op": "size", "rows": 99}]}).to_string(),
            "2": json!({"rev": 2, "ops": [{"op": "size", "rows": 50}]}).to_string(),
            "../x": "{}",
        }));
        assert_eq!(moved, 1);
        assert_eq!(read("1")["rev"], 9);
        assert_eq!(read("2")["ops"][0]["rows"], 50);
        assert!(write("../x", &json!({"ops": [1]})).is_err());
        std::env::remove_var("PACKAGING_TOOL_LOCAL_DIR");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn 経路からシートidを取る() {
        assert_eq!(sheet_of("/api/memo/sheets/12/backup"), Some("12"));
        assert_eq!(sheet_of("/api/memo/sheets/x/backup"), None);
        assert_eq!(sheet_of("/api/memo/sheets/12/save"), None);
    }
}
