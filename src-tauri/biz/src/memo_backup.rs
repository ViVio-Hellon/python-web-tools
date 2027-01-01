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

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// 1シートの控えの上限(壊れた要求で大きなファイルを書かない。Python と同じ)
pub const MAX_BYTES: usize = 8 * 1024 * 1024;

/// シートID(数字だけ。1〜12桁)
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 12 && id.bytes().all(|b| b.is_ascii_digit())
}

fn path(folder: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| folder.join(format!("{id}.json")))
}

/// 控え。無い・読めない・中身が空なら `Null`(読めないファイルは消さない ── 人が見られるように残す)
pub fn read(folder: &Path, id: &str) -> Value {
    let Some(path) = path(folder, id) else { return Value::Null };
    let Ok(bytes) = std::fs::read(&path) else { return Value::Null };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) if v["ops"].as_array().map(|a| !a.is_empty()).unwrap_or(false) => v,
        _ => Value::Null,
    }
}

/// 控えを書く。`ops` が空なら消す
pub fn write(folder: &Path, id: &str, body: &Value) -> Result<(), String> {
    let path = path(folder, id).ok_or_else(|| format!("シートIDが不正です: {id}"))?;
    let ops = body["ops"].as_array().cloned().unwrap_or_default();
    if ops.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let at = body["at"].as_u64().unwrap_or_else(now_ms);
    let rev = body["rev"].as_i64().unwrap_or(0);
    let text = json!({"rev": rev, "ops": ops, "at": at}).to_string();
    if text.len() > MAX_BYTES {
        return Err("控えが大きすぎます".into());
    }
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let tmp = folder.join(format!("{id}.{}.tmp", std::process::id()));
    let done = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

/// ブラウザに残っていた控え(`memo.backup.<ID>`)を移す。**手元にもうある控えは上書きしない。** 移した数
pub fn import_missing(folder: &Path, items: &Value) -> usize {
    let Some(items) = items.as_object() else { return 0 };
    let mut moved = 0;
    for (id, value) in items {
        if !valid_id(id) || !read(folder, id).is_null() {
            continue;
        }
        let data = match value {
            Value::String(text) => serde_json::from_str::<Value>(text).unwrap_or(Value::Null),
            other => other.clone(),
        };
        if data["ops"].as_array().map(|a| !a.is_empty()).unwrap_or(false) && write(folder, id, &data).is_ok() {
            moved += 1;
        }
    }
    moved
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
