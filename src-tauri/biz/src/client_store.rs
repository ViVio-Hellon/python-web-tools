//! 画面の覚え(送信前の入力・折りたたみなど)。手元の DB に置く(元: `packaging_tool/client_store.py`)
use rusqlite::{params, Connection};
use serde_json::{Map, Value as J};

use crate::log;
use crate::sqlite_toolkit::{error_text, now_db_string};

const PREFIXES: [&str; 5] = ["pt.draft.", "warehouse:cutSeen", "memo.lastSheet", "memo.print", "lotPlans.folded"];
const MAX_VALUE: usize = 256 * 1024;
const MAX_KEYS: i64 = 2000;

fn allowed(key: &str) -> bool {
    key.chars().count() <= 300 && PREFIXES.iter().any(|p| key.starts_with(p))
}
fn ensure(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute("CREATE TABLE IF NOT EXISTS \"画面の覚え\" (キー TEXT PRIMARY KEY, 値 TEXT NOT NULL, 更新日時 TEXT NOT NULL DEFAULT '')", []).map(|_| ())
}
pub fn all_values(conn: &Connection) -> J {
    let read = || -> rusqlite::Result<Map<String, J>> {
        ensure(conn)?;
        let mut st = conn.prepare("SELECT キー, 値 FROM \"画面の覚え\"")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, J::String(r.get(1)?))))?;
        rows.collect()
    };
    J::Object(read().unwrap_or_else(|e| {
        log::warn("client_store", &format!("画面の覚えを読めません: {}", error_text(&e)));
        Map::new()
    }))
}
/// 足す・消す。`only_missing` は、まだ無い物だけ足す。返すのは変えた数
pub fn apply(conn: &Connection, set: &Map<String, J>, delete: &[String], only_missing: bool) -> rusqlite::Result<usize> {
    ensure(conn)?;
    let (now, mut done) = (now_db_string(), 0);
    let tx = conn.unchecked_transaction()?;
    for key in delete.iter().filter(|k| allowed(k)) {
        tx.execute("DELETE FROM \"画面の覚え\" WHERE キー = ?", [key])?;
        done += 1;
    }
    for (key, value) in set {
        let Some(value) = value.as_str().filter(|v| allowed(key) && v.chars().count() <= MAX_VALUE) else { continue };
        let how = if only_missing { "IGNORE" } else { "REPLACE" };
        done += tx.execute(&format!("INSERT OR {how} INTO \"画面の覚え\" (キー, 値, 更新日時) VALUES (?,?,?)"), params![key, value, now])?;
    }
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM \"画面の覚え\"", [], |r| r.get(0))?;
    if count > MAX_KEYS {
        tx.execute("DELETE FROM \"画面の覚え\" WHERE キー IN (SELECT キー FROM \"画面の覚え\" WHERE キー LIKE 'pt.draft.%' ORDER BY 更新日時 LIMIT ?)", [count - MAX_KEYS])?;
    }
    tx.commit()?;
    Ok(done)
}
