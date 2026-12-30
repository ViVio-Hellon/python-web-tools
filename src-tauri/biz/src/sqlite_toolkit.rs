//! 手元DB(SQLite)の読み書き(土3。元: `packaging_tool/sqlite_toolkit.py`。Coil-tools の Rust 版と同じ)。
//!
//! 他の人が書いている瞬間に当たったときだけ、少し待ってやり直す。待ち時間・回数は Python と同じ。

use std::time::Duration;

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, ToSql};

use crate::log;
use crate::pynum::Value;

const NAME: &str = "packaging_tool.sqlite_toolkit";

pub const DEFAULT_MAX_RETRY: u32 = 3;
pub const DEFAULT_RETRY_WAIT_SEC: f64 = 1.0;

/// 「他が使っている」ときの SQLite の言い方
pub const LOCK_ERROR_SNIPPETS: [&str; 3] = ["database is locked", "database table is locked", "busy"];

/// やり直しの決まり
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    pub max: u32,
    pub wait_sec: f64,
}

impl Default for Retry {
    fn default() -> Self {
        Self { max: DEFAULT_MAX_RETRY, wait_sec: DEFAULT_RETRY_WAIT_SEC }
    }
}

impl ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Value::Null => ValueRef::Null,
            Value::Bool(b) => ValueRef::Integer(*b as i64),
            Value::Int(i) => ValueRef::Integer(*i),
            Value::Float(v) => ValueRef::Real(*v),
            Value::Text(s) => ValueRef::Text(s.as_bytes()),
            Value::Blob(b) => ValueRef::Blob(b),
        }))
    }
}

/// 1行。列の並びは SELECT のまま
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row(pub Vec<(String, Value)>);

impl Row {
    /// 列の値。無ければ Null(Python の `dict(row).get(name)`)
    pub fn get(&self, name: &str) -> &Value {
        self.0.iter().rev().find(|(n, _)| n == name).map_or(&Value::Null, |(_, v)| v)
    }

    /// Python の `dict(zip(names, row))`: 同じ名前は1つにまとめ(最初の位置・最後の値)
    pub fn as_dict(&self) -> Vec<(String, Value)> {
        let mut out: Vec<(String, Value)> = Vec::new();
        for (k, v) in &self.0 {
            match out.iter_mut().find(|(n, _)| n == k) {
                Some(slot) => slot.1 = v.clone(),
                None => out.push((k.clone(), v.clone())),
            }
        }
        out
    }
}

/// SQLite の言い方だけを取り出す(Python の `str(exc)` と同じ文)
pub fn error_text(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.clone(),
        rusqlite::Error::SqliteFailure(err, None) => err.to_string(),
        rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
        other => other.to_string(),
    }
}

/// 他が使っているだけか(待てば通る見込みがある)
pub fn is_lock_error(message: &str) -> bool {
    let m = message.to_lowercase();
    LOCK_ERROR_SNIPPETS.iter().any(|s| m.contains(s))
}

/// 読んでいる人を待たせない形(WAL)にする。できなければ既定のまま
pub fn enable_wal(conn: &Connection) {
    match conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {}
        Ok(mode) => log::info(NAME, &format!("WALは使えませんでした(journal_mode={mode})。既定のまま続行します")),
        Err(e) => log::warn(NAME, &format!("WALを有効にできませんでした(既定のまま続行): {}", error_text(&e))),
    }
}

/// 値を取り出す。文字が UTF-8 でなければ `text` が決める
pub fn read_value(v: ValueRef<'_>, text: &dyn Fn(&[u8]) -> Option<String>) -> Option<Value> {
    Some(match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Float(f),
        ValueRef::Text(b) => Value::Text(text(b)?),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    })
}

/// 1文を引く(やり直しなし)。文字は `text` で読む
pub fn select(
    conn: &Connection, sql: &str, params: &[Value], text: &dyn Fn(&[u8]) -> Option<String>,
) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = conn.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut cells = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let value = read_value(row.get_ref(i)?, text)
                .ok_or_else(|| rusqlite::Error::InvalidColumnType(i, name.clone(), rusqlite::types::Type::Text))?;
            cells.push((name.clone(), value));
        }
        out.push(Row(cells));
    }
    Ok(out)
}

pub fn utf8(b: &[u8]) -> Option<String> {
    std::str::from_utf8(b).ok().map(str::to_string)
}

/// ロックに当たったときだけやり直す。`Err` は最後の理由
fn retrying<T>(caller: &str, sql: &str, retry: Retry, mut run: impl FnMut() -> rusqlite::Result<T>) -> Result<T, String> {
    let mut count = 0;
    loop {
        match run() {
            Ok(v) => return Ok(v),
            Err(e) => {
                let msg = error_text(&e);
                log::warn(NAME, &format!("{caller}: エラー {msg} SQL={sql}"));
                if !is_lock_error(&msg) || count >= retry.max {
                    return Err(msg);
                }
                count += 1;
                let wait = retry.wait_sec * count as f64;
                log::info(NAME, &format!("{caller}: ロック競合 リトライ {count}回目 ({wait:.1}s待機)"));
                std::thread::sleep(Duration::from_secs_f64(wait));
            }
        }
    }
}

/// 引く。失敗は None、0件は空(「引けなかった」と「無い」を分ける)
pub fn fetch_all(conn: &Connection, sql: &str, params: &[Value], caller: &str, retry: Retry) -> Option<Vec<Row>> {
    retrying(caller, sql, retry, || select(conn, sql, params, &utf8)).ok()
}

pub fn fetch_one(conn: &Connection, sql: &str, params: &[Value], caller: &str, retry: Retry) -> Option<Row> {
    fetch_all(conn, sql, params, caller, retry)?.into_iter().next()
}

/// 1文を動かして、書いた行数を返す。行を書く文でなければ -1(Python の `cursor.rowcount`)
pub fn run(conn: &Connection, sql: &str, params: &[Value]) -> rusqlite::Result<i64> {
    let n = conn.execute(sql, rusqlite::params_from_iter(params))?;
    let word = sql.split_whitespace().next().unwrap_or("").to_uppercase();
    Ok(if ["INSERT", "UPDATE", "DELETE", "REPLACE"].contains(&word.as_str()) { n as i64 } else { -1 })
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecResult {
    pub ok: bool,
    pub rowcount: i64,
    pub error: Option<String>,
    pub lastrowid: Option<i64>,
}

/// 1文を書く(UPDATE / INSERT / DELETE)
pub fn execute_with_retry(conn: &Connection, sql: &str, params: &[Value], caller: &str, retry: Retry) -> ExecResult {
    match retrying(caller, sql, retry, || run(conn, sql, params)) {
        Ok(n) => {
            log::debug(NAME, &format!("{caller}: 実行成功 影響行数={n}"));
            ExecResult { ok: true, rowcount: n, error: None, lastrowid: Some(conn.last_insert_rowid()) }
        }
        Err(e) => ExecResult { ok: false, error: Some(e), ..Default::default() },
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateResult {
    pub ok: bool,
    pub rowcount: usize,
    /// "success" / "not_found" / "error"
    pub reason: &'static str,
    pub error: Option<String>,
}

/// 書き換える相手
pub enum Target<'a> {
    Key(&'a str, Value),
    Where(&'a str, Vec<Value>),
}

/// 相手がいることを確かめてから書き換える(いなければ `not_found`)
pub fn update_record(
    conn: &Connection, table: &str, target: Target<'_>, values: &[(&str, Value)], retry: Retry,
) -> UpdateResult {
    let (cond, keys) = match target {
        Target::Key(field, v) => (format!("[{field}] = ?"), vec![v]),
        Target::Where(clause, v) => (clause.to_string(), v),
    };
    let sets: Vec<String> = values.iter().map(|(c, _)| format!("[{c}] = ?")).collect();
    let sql = format!("UPDATE [{table}] SET {} WHERE {cond}", sets.join(", "));
    let count = format!("SELECT COUNT(*) AS cnt FROM [{table}] WHERE {cond}");
    let params: Vec<&Value> = values.iter().map(|(_, v)| v).chain(keys.iter()).collect();
    let done = retrying("update_record", &sql, retry, || {
        let n: i64 = conn.query_row(&count, rusqlite::params_from_iter(&keys), |r| r.get(0))?;
        if n == 0 {
            log::warn(NAME, &format!("update_record: 対象レコードなし table={table} where={cond}"));
            return Ok(0);
        }
        conn.execute(&sql, rusqlite::params_from_iter(&params))
    });
    match done {
        Ok(0) => UpdateResult { ok: false, rowcount: 0, reason: "not_found", error: None },
        Ok(n) => UpdateResult { ok: true, rowcount: n, reason: "success", error: None },
        Err(e) => UpdateResult { ok: false, rowcount: 0, reason: "error", error: Some(e) },
    }
}

pub fn insert_record(conn: &Connection, table: &str, values: &[(&str, Value)], retry: Retry) -> ExecResult {
    let cols: Vec<String> = values.iter().map(|(c, _)| format!("[{c}]")).collect();
    let sql = format!("INSERT INTO [{table}] ({}) VALUES ({})", cols.join(", "), vec!["?"; values.len()].join(", "));
    let params: Vec<Value> = values.iter().map(|(_, v)| v.clone()).collect();
    execute_with_retry(conn, &sql, &params, &format!("INSERT {table}"), retry)
}

/// DB に入れる日時の形
pub fn now_db_string() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// タブ・改行を空白にして前後を落とす
pub fn sanitize_for_db(s: &str) -> String {
    crate::pynum::strip(&s.replace('\t', " ").replace("\r\n", " ").replace(['\r', '\n'], " ")).to_string()
}
