//! 共有DBへの書き込みの守り(土6。元: `packaging_tool/outbox_sync.py`・`sync_writeback.py`・`shared_link.py`)。
//!
//! **別の PC で現場と資材が同時に動いても、共有DBに二重に入らない・消えない**ための決まり。Python と同じ:
//!
//! - **送る前に予約する**(手元の「Access同期記録」に「送信中」と送信IDを、1つのまとまり `BEGIN IMMEDIATE` で書く)。
//!   同時に走っても同じ行を2度は拾わない
//! - 送れたら「済」。**届いたか分からない行は「送信中」のまま残し**、10分たったら**同じ送信ID**で送り直す
//! - 送り先には送信ID列と一意索引、行の一生変わらない番号(発注キー・コメントID など)の一意索引を作る。
//!   送り直して重なったら「もう届いていた」として済にする(失敗にしない)
//! - 番号の列は送り先で `MAX+1`(送り先の書き込みの鍵を取ってから。2台が同時でも同じ番号にならない)
//! - 取り込んだ行(作成元=取込)は送らない。手元の列(印未反映・取込元管理番号 など)は送らない
//! - 印(確認済み・取り消し済)は**付いているものだけ**送る。相手の印が先なら送らない。外した印は日時が同じときだけ外す
//! - 入出庫履歴を送るときは、同じまとまりで共有の PalletMaster の在庫数を**増減**で動かす(値で上書きしない)
//! - 手元の中身と違う共有マスタへは、送っていない行があるあいだ送らない(取り違えの防止)
//!
//! 送信IDの作り方(uuid4)と、いまの日時は呼ぶ側が渡せる(試験で決めるため)。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use rusqlite::Connection;

use crate::log;
use crate::pynum::Value;
use crate::source_db::{self as sdb, quote_identifier as q, SourceConnection, SourceTransaction};
use crate::sqlite_toolkit::{error_text, select, utf8, Row};

const NAME: &str = "packaging_tool.outbox_sync";
pub const SYNC_LOG_TABLE: &str = "Access同期記録";
pub const SYNC_SENDING: &str = "送信中";
pub const SYNC_DONE: &str = "済";
pub const STALE_CLAIM_MINUTES: i64 = 10;
pub const DEFAULT_OP_ID_COLUMN: &str = "送信ID";
pub const ORIGIN_LOCAL: &str = "手元";
pub const ORIGIN_IMPORTED: &str = "取込";
pub const UNMARK_PREFIX: &str = "外す:";
pub const ORIGIN_COLUMN: &str = "作成元";

/// 1行を足すのと同じまとまりで送り先に施す処理
pub type OnInsert = fn(&SourceTransaction<'_>, &[(String, Value)], &str) -> sdb::Source<()>;

#[derive(Clone)]
pub struct Spec {
    pub sqlite_table: &'static str,
    pub access_table: &'static str,
    pub key_column: &'static str,
    pub op_id_column: &'static str,
    pub use_op_id_guard: bool,
    pub mark_columns: &'static [&'static str],
    pub mark_pending: &'static str,
    pub source_key: &'static str,
    pub mark_blockers: &'static [(&'static str, &'static str)],
    pub unique_column: &'static str,
    pub match_columns: &'static [&'static str],
    pub on_insert: Option<OnInsert>,
    pub optional_columns: &'static [&'static str],
    pub number_column: &'static str,
    pub identity_columns: &'static [&'static str],
    pub local_columns: &'static [&'static str],
    pub origin_column: &'static str,
    pub unmark: &'static [&'static str],
}

impl Spec {
    const fn base(table: &'static str, key: &'static str) -> Self {
        Spec { sqlite_table: table, access_table: table, key_column: key, op_id_column: DEFAULT_OP_ID_COLUMN, use_op_id_guard: true,
               mark_columns: &[], mark_pending: "", source_key: "", mark_blockers: &[], unique_column: "", match_columns: &[],
               on_insert: None, optional_columns: &[], number_column: "管理番号", identity_columns: &[], local_columns: &[],
               origin_column: ORIGIN_COLUMN, unmark: &[] }
    }
    pub fn marks_enabled(&self) -> bool {
        !self.mark_columns.is_empty() && !self.mark_pending.is_empty()
    }
}

pub const TBL_WAREHOUSE_ORDER: &str = "資材パレット注文管理";
pub const TBL_STOCK_HISTORY: &str = "パレット入出庫履歴";
pub const TBL_PALLET_MASTER: &str = "PalletMaster";

/// 書き戻す表(`sync_writeback.WRITEBACK_SPECS` と同じ。試験が Python の定義と突き合わせる)
pub fn specs() -> Vec<Spec> {
    vec![
        Spec { mark_columns: &["確認済み", "確認日時", "取り消し済", "取り消し日時"], mark_pending: "印未反映", source_key: "取込元管理番号",
               mark_blockers: &[("確認済み", "取り消し済"), ("取り消し済", "確認済み")], unmark: &["確認済み", "確認日時"],
               match_columns: &["登録日時", "LotNo", "品名"], unique_column: "発注キー",
               optional_columns: &["送信端末", "発注キー", "受注番号", "ロットの受注"], identity_columns: &["発注キー"],
               ..Spec::base(TBL_WAREHOUSE_ORDER, "管理番号") },
        Spec { on_insert: Some(apply_stock), ..Spec::base(TBL_STOCK_HISTORY, "id") },
        Spec::base("ボード使用実績", "管理番号"),
        Spec { identity_columns: &["コメントID"], ..Spec::base("発注コメント", "管理番号") },
        Spec { identity_columns: &["コメントID", "見た端末", "見た側"], ..Spec::base("発注コメント閲覧", "管理番号") },
        Spec { identity_columns: &["依頼ID"], ..Spec::base("切断依頼", "管理番号") },
        Spec { identity_columns: &["依頼ID", "状態", "端末", "側", "日時"], ..Spec::base("切断依頼状態", "管理番号") },
        Spec { identity_columns: &["引当ID"], ..Spec::base("パレット在庫引当", "管理番号") },
        Spec { local_columns: &["共有番号"], identity_columns: &["予定ID"], ..Spec::base("予定ロット", "管理番号") },
    ]
}

// ------------------------------------------------------------------ 手元の同期記録
fn e(err: rusqlite::Error) -> String {
    error_text(&err)
}

pub fn ensure_sync_table(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS [{SYNC_LOG_TABLE}] ( テーブル名 TEXT NOT NULL, 行ID       INTEGER NOT NULL, 送信ID     TEXT, \
         同期日時   TEXT NOT NULL DEFAULT (datetime('now','localtime')), 状態       TEXT NOT NULL DEFAULT '{SYNC_DONE}', \
         PRIMARY KEY (テーブル名, 行ID))")).map_err(e)?;
    let cols: Vec<String> = select(conn, &format!("PRAGMA table_info([{SYNC_LOG_TABLE}])"), &[], &utf8).map_err(e)?.iter().map(|r| r.get("name").py_str()).collect();
    if !cols.iter().any(|c| c == "状態") {
        conn.execute_batch(&format!("ALTER TABLE [{SYNC_LOG_TABLE}] ADD COLUMN 状態 TEXT NOT NULL DEFAULT '{SYNC_DONE}'")).map_err(e)?;
    }
    if !cols.iter().any(|c| c == "送信ID") {
        conn.execute_batch(&format!("ALTER TABLE [{SYNC_LOG_TABLE}] ADD COLUMN 送信ID TEXT")).map_err(e)?;
    }
    Ok(())
}

fn local_only(spec: &Spec) -> String {
    if spec.origin_column.is_empty() { String::new() } else { format!(" AND COALESCE([{}], '') <> '{ORIGIN_IMPORTED}'", spec.origin_column) }
}

fn rows(conn: &Connection, sql: &str, params: &[Value]) -> Result<Vec<Row>, String> {
    select(conn, sql, params, &utf8).map_err(e)
}

fn t(s: &str) -> Value {
    Value::Text(s.into())
}

/// まだ送れていない行(予約はしない)
pub fn pending_rows(conn: &Connection, spec: &Spec, ensure: bool) -> Result<Vec<Row>, String> {
    if ensure {
        ensure_sync_table(conn)?;
    }
    rows(conn, &format!("SELECT * FROM [{}] WHERE [{}] NOT IN (SELECT 行ID FROM [{SYNC_LOG_TABLE}]  WHERE テーブル名 = ? AND 状態 = ?){} ORDER BY [{}]",
                        spec.sqlite_table, spec.key_column, local_only(spec), spec.key_column), &[t(spec.sqlite_table), t(SYNC_DONE)])
}

/// 取り込んだ行を、送り済みとして記録し直す(確定しない。取り込みと同じまとまりで呼ぶ)
pub fn record_all_sent(conn: &Connection, spec: &Spec) -> Result<usize, String> {
    conn.execute(&format!("DELETE FROM [{SYNC_LOG_TABLE}] WHERE テーブル名 = ?"), [spec.sqlite_table]).map_err(e)?;
    conn.execute(&format!("INSERT INTO [{SYNC_LOG_TABLE}] (テーブル名, 行ID, 状態) SELECT ?, [{}], ? FROM [{}]", spec.key_column, spec.sqlite_table),
                 [spec.sqlite_table, SYNC_DONE]).map_err(e)
}

pub fn unpushed_mark_rows(conn: &Connection, spec: &Spec) -> Result<Vec<Row>, String> {
    if !spec.marks_enabled() {
        return Ok(Vec::new());
    }
    rows(conn, &format!("SELECT * FROM [{}] WHERE [{}] IS NOT NULL   AND [{}] <> '' ORDER BY [{}]", spec.sqlite_table, spec.mark_pending, spec.mark_pending, spec.key_column), &[])
}

fn not_unknown(spec: &Spec, msg: &str) -> bool {
    if msg.to_lowercase().contains("no such table") {
        return true;
    }
    log::warn(NAME, &format!("{}: 送れていない行を数えられませんでした(取り込みは見送ります): {msg}", spec.sqlite_table));
    false
}

/// 送れていない行が残っている表(取り込みの前に見る。数えられなければ「ある」)
pub fn unsent_tables(conn: &Connection, specs: &[Spec], ensure: bool) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for spec in specs {
        match pending_rows(conn, spec, ensure) {
            Ok(r) if !r.is_empty() => out.push((spec.sqlite_table.to_string(), r.len())),
            Ok(_) => {}
            Err(m) => {
                if !not_unknown(spec, &m) {
                    out.push((spec.sqlite_table.to_string(), 1));
                }
            }
        }
    }
    out
}

pub fn unpushed_mark_tables(conn: &Connection, specs: &[Spec]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for spec in specs {
        match unpushed_mark_rows(conn, spec) {
            Ok(r) if !r.is_empty() => out.push((spec.sqlite_table.to_string(), r.len())),
            Ok(_) => {}
            Err(m) => {
                if !not_unknown(spec, &m) {
                    out.push((spec.sqlite_table.to_string(), 1));
                }
            }
        }
    }
    out
}

/// まだ共有へ渡せていない数(行と印。入出庫は PalletMaster も)。`extra` は実績など(呼ぶ側)
pub fn unsent_writeback_tables(conn: &Connection, specs: &[Spec], extra: &[(String, usize)]) -> Vec<(String, usize)> {
    let mut out = unsent_tables(conn, specs, true);
    for (k, n) in unpushed_mark_tables(conn, specs) {
        match out.iter_mut().find(|(t, _)| *t == k) {
            Some(slot) => slot.1 += n,
            None => out.push((k, n)),
        }
    }
    if let Some(n) = out.iter().find(|(t, _)| t == TBL_STOCK_HISTORY).map(|x| x.1) {
        out.push((TBL_PALLET_MASTER.into(), n));
    }
    out.extend(extra.iter().cloned());
    out
}

pub fn mark_pending(conn: &Connection, spec: &Spec, row_id: i64) -> Result<(), String> {
    if !spec.marks_enabled() {
        return Ok(());
    }
    let p = spec.mark_pending;
    conn.execute(&format!("UPDATE [{}] SET [{p}] = CASE WHEN [{p}] LIKE ? THEN [{p}] ELSE '1' END WHERE [{}] = ?", spec.sqlite_table, spec.key_column),
                 rusqlite::params![format!("{UNMARK_PREFIX}%"), row_id]).map_err(e).map(|_| ())
}

pub fn mark_unset_pending(conn: &Connection, spec: &Spec, row_id: i64, stamp: &str) -> Result<(), String> {
    if !(spec.marks_enabled() && !spec.unmark.is_empty()) {
        return Ok(());
    }
    conn.execute(&format!("UPDATE [{}] SET [{}] = ? WHERE [{}] = ?", spec.sqlite_table, spec.mark_pending, spec.key_column),
                 rusqlite::params![format!("{UNMARK_PREFIX}{stamp}"), row_id]).map_err(e).map(|_| ())
}

fn clear_mark_pending(conn: &Connection, spec: &Spec, row_id: i64) -> Result<(), String> {
    if !spec.marks_enabled() {
        return Ok(());
    }
    conn.execute(&format!("UPDATE [{}] SET [{}] = '' WHERE [{}] = ?", spec.sqlite_table, spec.mark_pending, spec.key_column), [row_id]).map_err(e).map(|_| ())
}

/// `int(value)`(SQLite の値)
fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        Value::Bool(b) => Some(*b as i64),
        Value::Float(f) if f.is_finite() => Some(f.trunc() as i64),
        Value::Text(s) => crate::pynum::strip(s).parse().ok(),
        _ => None,
    }
}

fn empty(v: &Value) -> bool {
    matches!(v, Value::Null) || matches!(v, Value::Text(s) if s.is_empty())
}

fn has(row: &Row, col: &str) -> bool {
    !col.is_empty() && row.0.iter().any(|(k, _)| k == col)
}

/// 送る行を予約してから返す(行IDごとの送信IDも)
pub fn claim_rows(conn: &Connection, spec: &Spec, new_id: &mut dyn FnMut() -> String) -> Result<(Vec<Row>, Vec<(i64, String)>), String> {
    ensure_sync_table(conn)?;
    conn.execute_batch("BEGIN IMMEDIATE").map_err(e)?;
    let work = (|| -> Result<(Vec<Row>, Vec<(i64, String)>), String> {
        let mut op_ids: Vec<(i64, String)> = Vec::new();
        let stale = rows(conn, &format!("SELECT 行ID, 送信ID FROM [{SYNC_LOG_TABLE}] WHERE テーブル名 = ? AND 状態 = ? AND 同期日時 < datetime('now','localtime',?)"),
                         &[t(spec.sqlite_table), t(SYNC_SENDING), t(&format!("-{STALE_CLAIM_MINUTES} minutes"))])?;
        for r in &stale {
            let row_id = int_of(r.get("行ID")).unwrap_or(0);
            let op = match r.get("送信ID") { Value::Text(s) if !s.is_empty() => s.clone(), _ => new_id() };
            conn.execute(&format!("UPDATE [{SYNC_LOG_TABLE}] SET 送信ID = ?, 同期日時 = datetime('now','localtime') WHERE テーブル名 = ? AND 行ID = ?"),
                         rusqlite::params![op, spec.sqlite_table, row_id]).map_err(e)?;
            op_ids.push((row_id, op));
        }
        if !stale.is_empty() {
            log::warn(NAME, &format!("{}: 送信中のまま残っていた予約を{}件拾い直します(同じ送信IDで再送するのでAccess側が重複を弾きます)", spec.sqlite_table, stale.len()));
        }
        let fresh = rows(conn, &format!("SELECT [{}] AS 行ID FROM [{}] WHERE [{}] NOT IN (SELECT 行ID FROM [{SYNC_LOG_TABLE}] WHERE テーブル名 = ?){}",
                                        spec.key_column, spec.sqlite_table, spec.key_column, local_only(spec)), &[t(spec.sqlite_table)])?;
        for r in &fresh {
            let row_id = int_of(r.get("行ID")).unwrap_or(0);
            let op = new_id();
            conn.execute(&format!("INSERT INTO [{SYNC_LOG_TABLE}] (テーブル名, 行ID, 送信ID, 状態) VALUES (?, ?, ?, ?)"),
                         rusqlite::params![spec.sqlite_table, row_id, op, SYNC_SENDING]).map_err(e)?;
            // Python の dict と同じく、同じ行IDなら後の値
            match op_ids.iter_mut().find(|(i, _)| *i == row_id) {
                Some(slot) => slot.1 = op,
                None => op_ids.push((row_id, op)),
            }
        }
        let mut got = Vec::new();
        if !op_ids.is_empty() {
            let ids: Vec<Value> = op_ids.iter().map(|(i, _)| Value::Int(*i)).collect();
            got = rows(conn, &format!("SELECT * FROM [{}] WHERE [{}] IN ({}) ORDER BY [{}]", spec.sqlite_table, spec.key_column,
                                      vec!["?"; ids.len()].join(", "), spec.key_column), &ids)?;
        }
        Ok((got, op_ids))
    })();
    match work {
        Ok(v) => {
            conn.execute_batch("COMMIT").map_err(e)?;
            Ok(v)
        }
        Err(m) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(m)
        }
    }
}

pub fn mark_synced(conn: &Connection, spec: &Spec, row_ids: &[i64]) -> Result<(), String> {
    ensure_sync_table(conn)?;
    let tx = conn.unchecked_transaction().map_err(e)?;
    for id in row_ids {
        tx.execute(&format!("INSERT INTO [{SYNC_LOG_TABLE}] (テーブル名, 行ID, 状態) VALUES (?, ?, ?) ON CONFLICT(テーブル名, 行ID) DO UPDATE SET \
                             状態 = excluded.状態, 同期日時 = datetime('now','localtime')"), rusqlite::params![spec.sqlite_table, id, SYNC_DONE]).map_err(e)?;
    }
    tx.commit().map_err(e)
}

/// 届いていないと分かっている行の予約を外す(次は新しい送信IDで送る)
pub fn release_claim(conn: &Connection, spec: &Spec, row_ids: &[i64]) -> Result<(), String> {
    if row_ids.is_empty() {
        return Ok(());
    }
    ensure_sync_table(conn)?;
    let tx = conn.unchecked_transaction().map_err(e)?;
    for id in row_ids {
        tx.execute(&format!("DELETE FROM [{SYNC_LOG_TABLE}] WHERE テーブル名 = ? AND 行ID = ? AND 状態 = ?"), rusqlite::params![spec.sqlite_table, id, SYNC_SENDING]).map_err(e)?;
    }
    tx.commit().map_err(e)
}

// ------------------------------------------------------------------ 送り先の守り(送信ID・番号の索引)
pub fn index_name_for(spec: &Spec) -> String {
    format!("IX_{}_{}", spec.access_table, spec.op_id_column)
}
pub fn identity_index_name(spec: &Spec) -> String {
    format!("UX_{}_固定番号", spec.access_table)
}
fn identity_filled(spec: &Spec) -> String {
    spec.identity_columns.iter().map(|c| format!("{0} IS NOT NULL AND {0} <> ''", q(c))).collect::<Vec<_>>().join(" AND ")
}

pub(crate) type FileStamp = Option<(u64, i128)>;

pub(crate) fn file_stamp(path: &Path) -> FileStamp {
    let m = std::fs::metadata(path).ok()?;
    let ns = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i128;
    Some((m.len(), ns))
}

/// 送り先ごとに覚えておく「守りが使えるか」(ファイルの印が変わったら確かめ直す)
#[derive(Default)]
pub struct Guards {
    op_id: Mutex<HashMap<(String, String, String), (FileStamp, bool)>>,
    identity: Mutex<HashMap<(String, String), (FileStamp, bool)>>,
}

fn try_ddl(source: &SourceConnection, sql: &str, label: &str) -> Option<bool> {
    match source.execute(sql, &[]) {
        Ok(_) => {
            log::info(NAME, &format!("{label}: 完了しました"));
            Some(true)
        }
        Err(m) if sdb::is_lock_error(&m) => None,
        Err(m) if sdb::is_already_exists_error(&m) => Some(true),
        Err(m) => {
            log::warn(NAME, &format!("{label}: できませんでした(送信IDによる重複防止なしで送信を続けます): {m}"));
            Some(false)
        }
    }
}

fn create_op_id_index(source: &SourceConnection, spec: &Spec) -> Option<bool> {
    let sql = format!("CREATE UNIQUE INDEX IF NOT EXISTS {} ON {} ({})", q(&index_name_for(spec)), q(spec.access_table), q(spec.op_id_column));
    let label = format!("{} への一意インデックスの作成", spec.access_table);
    match source.execute(&sql, &[]) {
        Ok(_) => return Some(true),
        Err(m) if sdb::is_lock_error(&m) => return None,
        Err(m) if sdb::is_already_exists_error(&m) => return Some(true),
        Err(m) if !sdb::is_duplicate_error(&m) => {
            log::warn(NAME, &format!("{label}: できませんでした(送信IDによる重複防止なしで送信を続けます): {m}"));
            return Some(false);
        }
        Err(_) => {}
    }
    // 空文字の送信ID(2行以上あると作れない)を、未採番(NULL)に寄せてから1度だけ作り直す
    let col = q(spec.op_id_column);
    let blanks = source.execute(&format!("UPDATE {} SET {col} = NULL WHERE {col} = ''", q(spec.access_table)), &[]).unwrap_or(0);
    if blanks <= 0 {
        log::warn(NAME, &format!("{label}: 送信IDに重複した値があるため作れません(送信IDによる重複防止なしで送信を続けます)"));
        return Some(false);
    }
    try_ddl(source, &sql, &format!("{label}(空欄を直したあと)"))
}

impl Guards {
    pub fn ensure_op_id_column(&self, source: &SourceConnection, spec: &Spec) -> bool {
        let key = (source.path.to_string_lossy().into_owned(), spec.access_table.to_string(), spec.op_id_column.to_string());
        if let Some((st, ready)) = self.op_id.lock().unwrap_or_else(|x| x.into_inner()).get(&key) {
            if *st == file_stamp(&source.path) {
                return *ready;
            }
        }
        let Some(column_ok) = try_ddl(source, &format!("ALTER TABLE {} ADD COLUMN {} TEXT", q(spec.access_table), q(spec.op_id_column)),
                                      &format!("{} への {} 列の追加", spec.access_table, spec.op_id_column)) else { return false };
        let Some(index_ok) = create_op_id_index(source, spec) else { return false };
        let ready = column_ok && index_ok;
        self.op_id.lock().unwrap_or_else(|x| x.into_inner()).insert(key, (file_stamp(&source.path), ready));
        ready
    }

    pub fn ensure_identity_index(&self, source: &SourceConnection, spec: &Spec) -> bool {
        if spec.identity_columns.is_empty() {
            return true;
        }
        let key = (source.path.to_string_lossy().into_owned(), spec.access_table.to_string());
        if let Some((st, ready)) = self.identity.lock().unwrap_or_else(|x| x.into_inner()).get(&key) {
            if *st == file_stamp(&source.path) {
                return *ready;
            }
        }
        let Ok(have) = source.query(&format!("PRAGMA table_info({})", q(spec.access_table)), &[]) else { return false };
        let have: HashSet<String> = have.iter().map(|r| r.get("name").py_str()).collect();
        if !spec.identity_columns.iter().all(|c| have.contains(*c)) {
            return false;
        }
        let cols = spec.identity_columns.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ");
        let sql = format!("CREATE UNIQUE INDEX IF NOT EXISTS {} ON {} ({cols}) WHERE {}", q(&identity_index_name(spec)), q(spec.access_table), identity_filled(spec));
        let ready = match source.execute(&sql, &[]) {
            Ok(_) => true,
            Err(m) if sdb::is_lock_error(&m) => return false,
            Err(m) => {
                log::warn(NAME, &format!("{} への「同じ番号は1つだけ」の索引: 作れませんでした: {m}", spec.access_table));
                false
            }
        };
        self.identity.lock().unwrap_or_else(|x| x.into_inner()).insert(key, (file_stamp(&source.path), ready));
        ready
    }
}

/// 守りの様子(読むだけ。列も索引も作らない)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GuardState {
    pub table: String,
    pub has_column: bool,
    pub has_index: bool,
    pub blanks: i64,
    pub error: String,
    pub has_identity_index: bool,
    pub identity_dupes: i64,
    pub identity_missing: Vec<String>,
    pub identity_columns: Vec<String>,
}

impl GuardState {
    pub fn ok(&self) -> bool {
        let identity_ok = self.has_identity_index || !self.identity_missing.is_empty();
        self.has_column && self.has_index && identity_ok && self.error.is_empty()
    }
    pub fn why(&self) -> String {
        if !self.error.is_empty() {
            return format!("確かめられませんでした({})", self.error);
        }
        if !self.has_column {
            return format!("{} に送信ID列がありません。次の「取り込み元へ反映」で足します。", self.table);
        }
        if !self.has_index {
            if self.blanks > 1 {
                return format!("{} の送信IDが空の行が{}件あり、一意インデックスを作れません。次の取り込みか「取り込み元へ反映」で空欄を未採番に直して作ります。", self.table, self.blanks);
            }
            return format!("{} に送信IDの一意インデックスがありません。次の取り込み(起動時の自動取り込みを含む)か「取り込み元へ反映」で作ります。", self.table);
        }
        if !self.has_identity_index && self.identity_missing.is_empty() {
            let cols = self.identity_columns.join("・");
            if self.identity_dupes > 0 {
                return format!("{} に、同じ{cols}の行が{}組あるため、「同じ番号は1つだけ」の決まりを付けられません。重複を消すと付けられます。", self.table, self.identity_dupes);
            }
            return format!("{} に「同じ{cols}は1つだけ」の決まりがまだありません。次の取り込みか「取り込み元へ反映」で付けます。", self.table);
        }
        String::new()
    }
}

pub fn identity_duplicates(source: &SourceConnection, spec: &Spec) -> i64 {
    let cols = spec.identity_columns.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ");
    let got = source.query(&format!("SELECT COUNT(*) AS 組 FROM (SELECT 1 FROM {} WHERE {} GROUP BY {cols} HAVING COUNT(*) > 1)", q(spec.access_table), identity_filled(spec)), &[]);
    got.ok().and_then(|r| r.first().and_then(|x| int_of(x.get("組")))).unwrap_or(0)
}

pub fn guard_state(source: &SourceConnection, spec: &Spec) -> GuardState {
    let mut st = GuardState { table: spec.access_table.into(), has_identity_index: true,
                              identity_columns: spec.identity_columns.iter().map(|s| s.to_string()).collect(), ..Default::default() };
    let table = q(spec.access_table);
    if !spec.identity_columns.is_empty() {
        let read = (|| -> sdb::Source<()> {
            let have: HashSet<String> = source.query(&format!("PRAGMA table_info({table})"), &[])?.iter().map(|r| r.get("name").py_str()).collect();
            st.identity_missing = spec.identity_columns.iter().filter(|c| !have.contains(**c)).map(|c| c.to_string()).collect();
            let want = identity_index_name(spec);
            st.has_identity_index = source.query(&format!("PRAGMA index_list({table})"), &[])?.iter().any(|r| r.get("name").py_str() == want);
            if !st.has_identity_index && st.identity_missing.is_empty() {
                st.identity_dupes = identity_duplicates(source, spec);
            }
            Ok(())
        })();
        if let Err(m) = read {
            st.error = m;
            return st;
        }
    }
    if !spec.use_op_id_guard {
        st.has_column = true;
        st.has_index = true;
        return st;
    }
    let read = (|| -> sdb::Source<()> {
        st.has_column = source.query(&format!("PRAGMA table_info({table})"), &[])?.iter().any(|r| r.get("name").py_str() == spec.op_id_column);
        if st.has_column {
            let want = index_name_for(spec);
            st.has_index = source.query(&format!("PRAGMA index_list({table})"), &[])?.iter().any(|r| r.get("name").py_str() == want);
            let found = source.query(&format!("SELECT COUNT(*) AS 件数 FROM {table} WHERE {} = ''", q(spec.op_id_column)), &[])?;
            st.blanks = found.first().and_then(|r| int_of(r.get("件数"))).unwrap_or(0);
        }
        Ok(())
    })();
    if let Err(m) = read {
        st.error = m;
    }
    st
}

// ------------------------------------------------------------------ 印を送る
fn is_set(v: &Value) -> bool {
    if empty(v) {
        return false;
    }
    let s = v.py_str();
    !matches!(crate::pynum::strip(&s), "0" | "False" | "false")
}

fn mark_target(conn: &Connection, spec: &Spec, row: &Row) -> Result<Option<Vec<(String, Value)>>, String> {
    if has(row, spec.source_key) {
        let v = row.get(spec.source_key);
        if !empty(v) {
            return Ok(Some(vec![(spec.key_column.into(), Value::Int(int_of(v).unwrap_or(0)))]));
        }
    }
    let found = rows(conn, &format!("SELECT 送信ID FROM [{SYNC_LOG_TABLE}] WHERE テーブル名 = ? AND 行ID = ? AND 状態 = ?"),
                     &[t(spec.sqlite_table), Value::Int(int_of(row.get(spec.key_column)).unwrap_or(0)), t(SYNC_DONE)])?;
    match found.first().map(|r| r.get("送信ID").clone()) {
        Some(Value::Text(op)) if !op.is_empty() => Ok(Some(vec![(spec.op_id_column.into(), Value::Text(op))])),
        _ => Ok(None),
    }
}

/// 印を書く送り先の行。決まらなければ理由
fn target_rows(tx: &SourceTransaction<'_>, spec: &Spec, where_: Option<&[(String, Value)]>, row: &Row) -> sdb::Source<Result<(Vec<Row>, String, Vec<Value>), String>> {
    let table = q(spec.access_table);
    let by = |cond: &[(String, Value)]| -> sdb::Source<(Vec<Row>, String, Vec<Value>)> {
        let sql = cond.iter().map(|(k, _)| format!("{} = ?", q(k))).collect::<Vec<_>>().join(" AND ");
        let params: Vec<Value> = cond.iter().map(|(_, v)| v.clone()).collect();
        Ok((tx.query(&format!("SELECT * FROM {table} WHERE {sql}"), &params)?, sql, params))
    };
    let mut found: (Vec<Row>, String, Vec<Value>) = (Vec::new(), String::new(), Vec::new());
    if let Some(w) = where_ {
        if !w.is_empty() {
            found = by(w)?;
        }
    }
    if found.0.is_empty() && has(row, spec.unique_column) && !empty(row.get(spec.unique_column)) {
        match by(&[(spec.unique_column.into(), row.get(spec.unique_column).clone())]) {
            Ok(f) => found = f,
            Err(m) if sdb::is_missing_error(&m) => found.0 = Vec::new(),
            Err(m) => return Err(m),
        }
    }
    if found.0.is_empty() && !spec.match_columns.is_empty() && spec.match_columns.iter().all(|c| has(row, c) && !empty(row.get(c))) {
        let cond: Vec<(String, Value)> = spec.match_columns.iter().map(|c| (c.to_string(), row.get(c).clone())).collect();
        found = by(&cond)?;
        if found.0.len() > 1 {
            return Ok(Err(format!("送り先に同じ中身の行が{}行あり、どれに付けるか決められません。印は送らず、次の取り込みで共有に合わせます", found.0.len())));
        }
    }
    if found.0.is_empty() {
        return Ok(Err("送り先に行がありません(共有側で消えています)。印は送らず、次の取り込みで共有に合わせます".into()));
    }
    Ok(Ok(found))
}

fn put_marks(tx: &SourceTransaction<'_>, spec: &Spec, where_: Option<&[(String, Value)]>, row: &Row, values: &[(String, Value)]) -> sdb::Source<Option<String>> {
    let (found, cond, params) = match target_rows(tx, spec, where_, row)? {
        Ok(f) => f,
        Err(why) => return Ok(Some(why)),
    };
    for (flag, blocker) in spec.mark_blockers {
        if values.iter().any(|(k, _)| k == flag) && found.iter().any(|r| is_set(r.get(blocker))) {
            return Ok(Some(format!("送り先では先に「{blocker}」が付いていたため、「{flag}」は送りませんでした。次の取り込みで共有に合わせます")));
        }
    }
    let sets = values.iter().map(|(k, _)| format!("{} = ?", q(k))).collect::<Vec<_>>().join(", ");
    let mut all: Vec<Value> = values.iter().map(|(_, v)| v.clone()).collect();
    all.extend(params);
    tx.execute(&format!("UPDATE {} SET {sets} WHERE {cond}", q(spec.access_table)), &all)?;
    Ok(None)
}

fn put_unmark(tx: &SourceTransaction<'_>, spec: &Spec, where_: Option<&[(String, Value)]>, row: &Row, stamp: &str) -> sdb::Source<Option<String>> {
    let (flag, stamp_col) = (spec.unmark[0], spec.unmark[1]);
    let (found, cond, params) = match target_rows(tx, spec, where_, row)? {
        Ok(f) => f,
        Err(why) => return Ok(Some(why)),
    };
    let marked: Vec<&Row> = found.iter().filter(|r| is_set(r.get(flag))).collect();
    if marked.is_empty() {
        return Ok(None);
    }
    let norm = |v: &Value| -> String {
        crate::import_values::to_datetime_text(v).unwrap_or_default().replace('T', " ").chars().take(19).collect()
    };
    let want = norm(&Value::Text(stamp.into()));
    if !marked.iter().all(|r| { let a = norm(r.get(stamp_col)); !a.is_empty() && a == want }) {
        return Ok(Some(format!("送り先では外した「{flag}」のあとに付け直されていたため、外しませんでした。次の取り込みで共有に合わせます")));
    }
    tx.execute(&format!("UPDATE {} SET {} = NULL, {} = NULL WHERE {cond}", q(spec.access_table), q(flag), q(stamp_col)), &params)?;
    Ok(None)
}

/// 手元で付けた印を送り先の同じ行へ書き戻す。(送った数, 理由の一覧)
pub fn push_marks(conn: &Connection, source: &SourceConnection, spec: &Spec) -> Result<(usize, Vec<String>), String> {
    if !spec.marks_enabled() {
        return Ok((0, vec![]));
    }
    let rs = unpushed_mark_rows(conn, spec)?;
    let (mut pushed, mut errors) = (0, Vec::new());
    for row in &rs {
        let row_id = int_of(row.get(spec.key_column)).unwrap_or(0);
        let pending = match row.get(spec.mark_pending) { Value::Null => String::new(), v => v.py_str() };
        if !spec.unmark.is_empty() && pending.starts_with(UNMARK_PREFIX) {
            let target = mark_target(conn, spec, row)?;
            match source.transaction(|tx| put_unmark(tx, spec, target.as_deref(), row, &pending[UNMARK_PREFIX.len()..])) {
                Err(m) => {
                    errors.push(format!("{}(行{row_id}): {m}", spec.access_table));
                    continue;
                }
                Ok(None) => pushed += 1,
                Ok(Some(why)) => errors.push(format!("{}(行{row_id}): {why}", spec.access_table)),
            }
        }
        let values: Vec<(String, Value)> = spec.mark_columns.iter().filter(|c| has(row, c) && !empty(row.get(c))).map(|c| (c.to_string(), row.get(c).clone())).collect();
        if values.is_empty() {
            clear_mark_pending(conn, spec, row_id)?;
            continue;
        }
        let target = mark_target(conn, spec, row)?;
        let outcome = match source.transaction(|tx| put_marks(tx, spec, target.as_deref(), row, &values)) {
            Err(m) => {
                errors.push(format!("{}(行{row_id}): {m}", spec.access_table));
                continue;
            }
            Ok(o) => o,
        };
        clear_mark_pending(conn, spec, row_id)?;
        match outcome {
            None => pushed += 1,
            Some(why) => errors.push(format!("{}(行{row_id}): {why}", spec.access_table)),
        }
    }
    Ok((pushed, errors))
}

// ------------------------------------------------------------------ 送る
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WriteBackResult {
    pub sent: Vec<(String, usize)>,
    pub marked: Vec<(String, usize)>,
    pub errors: Vec<String>,
    pub skipped_reason: String,
}

impl WriteBackResult {
    pub fn total(&self) -> usize {
        self.sent.iter().map(|x| x.1).sum()
    }
    pub fn ok(&self) -> bool {
        self.errors.is_empty() && self.skipped_reason.is_empty()
    }
    /// 「取り込み元へ反映」の結果の文
    pub fn summary(&self) -> String {
        if !self.skipped_reason.is_empty() {
            return self.skipped_reason.clone();
        }
        let marked: usize = self.marked.iter().map(|x| x.1).sum();
        if self.total() == 0 && marked == 0 && self.errors.is_empty() {
            return "送る新しいデータはありませんでした。".into();
        }
        let mut l = vec![format!("取り込み元へ{}件を反映しました。", self.total())];
        l.extend(self.sent.iter().map(|(t, n)| format!("  {t}: {n}件")));
        if marked > 0 {
            l.push(format!("確認・取消の印を{marked}件送りました。"));
        }
        if !self.errors.is_empty() {
            l.extend([String::new(), "送れなかったもの:".into()]);
            l.extend(self.errors.iter().map(|e| format!("  {e}")));
        }
        l.join("\n")
    }
}

/// 試験で「送ったあと、手元に済と書く前に落ちた」を作るための口(ふだんは None)
pub type AfterSend<'a> = Option<&'a mut dyn FnMut(&Spec, i64) -> Result<(), String>>;

fn number_row(tx: &SourceTransaction<'_>, spec: &Spec, values: &mut Vec<(String, Value)>) -> sdb::Source<()> {
    if spec.number_column.is_empty() {
        return Ok(());
    }
    let table = q(spec.access_table);
    let info = tx.query(&format!("PRAGMA table_info({table})"), &[])?;
    let Some(col) = info.iter().find(|r| r.get("name").py_str() == spec.number_column) else { return Ok(()) };
    let pk = int_of(col.get("pk")).unwrap_or(0) != 0;
    if pk && col.get("type").py_str().to_uppercase() == "INTEGER" {
        return Ok(());
    }
    let top = tx.query(&format!("SELECT MAX(CAST({} AS INTEGER)) AS n FROM {table}", q(spec.number_column)), &[])?;
    let n = top.first().and_then(|r| int_of(r.get("n"))).unwrap_or(0) + 1;
    match values.iter_mut().find(|(k, _)| k == spec.number_column) {
        Some(slot) => slot.1 = Value::Int(n),
        None => values.push((spec.number_column.into(), Value::Int(n))),
    }
    Ok(())
}

/// 手元 → 送り先。`now` は在庫の更新日時が空のとき使う日時
pub fn write_back(conn: &Connection, source: &SourceConnection, specs: &[Spec], guards: &Guards, new_id: &mut dyn FnMut() -> String,
                  now: &str, mut after_send: AfterSend<'_>) -> Result<WriteBackResult, String> {
    let mut result = WriteBackResult::default();
    // 「印未反映を空に戻す」は、Python では次に確定するときに一緒に確定する(途中で落ちると、その1行ぶんは戻る)。
    // 同じになるように、次の確定の手前で書く
    let mut deferred: Option<(Spec, i64)> = None;
    let flush = |d: &mut Option<(Spec, i64)>| -> Result<(), String> {
        if let Some((s, id)) = d.take() {
            clear_mark_pending(conn, &s, id)?;
        }
        Ok(())
    };
    for spec in specs {
        flush(&mut deferred)?;
        let op_id_ready = spec.use_op_id_guard && guards.ensure_op_id_column(source, spec);
        let identity_ready = !spec.identity_columns.is_empty() && guards.ensure_identity_index(source, spec);
        let mut skip: HashSet<String> = [spec.mark_pending, spec.source_key, spec.origin_column].iter().filter(|c| !c.is_empty()).map(|c| c.to_string()).collect();
        skip.extend(spec.local_columns.iter().map(|c| c.to_string()));
        if !spec.optional_columns.is_empty() {
            match source.query(&format!("PRAGMA table_info({})", q(spec.access_table)), &[]) {
                Ok(have) => {
                    let have: HashSet<String> = have.iter().map(|r| r.get("name").py_str()).collect();
                    skip.extend(spec.optional_columns.iter().filter(|c| !have.contains(**c)).map(|c| c.to_string()));
                }
                Err(m) => {
                    result.errors.push(format!("{}: 送り先の列を確かめられないので送りません({m})", spec.sqlite_table));
                    continue;
                }
            }
        }
        let (rs, op_ids) = match claim_rows(conn, spec, new_id) {
            Ok(x) => x,
            Err(m) => {
                result.errors.push(format!("{}: {m}", spec.sqlite_table));
                continue;
            }
        };
        if rs.is_empty() {
            if !unpushed_mark_rows(conn, spec).unwrap_or_default().is_empty() {
                flush(&mut deferred)?;
            }
            push_marks_into(&mut result, conn, source, spec)?;
            continue;
        }
        let (mut sent, mut failed) = (0usize, Vec::new());
        for row in &rs {
            let row_id = int_of(row.get(spec.key_column)).unwrap_or(0);
            let mut values: Vec<(String, Value)> = row.as_dict().into_iter().filter(|(k, _)| k != spec.key_column && !skip.contains(k)).collect();
            if op_id_ready {
                let op = op_ids.iter().find(|(i, _)| *i == row_id).map(|(_, o)| o.clone()).unwrap_or_default();
                match values.iter_mut().find(|(k, _)| k == spec.op_id_column) {
                    Some(slot) => slot.1 = Value::Text(op),
                    None => values.push((spec.op_id_column.into(), Value::Text(op))),
                }
            }
            let refs: Vec<(&str, Value)> = values.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
            let done = if spec.on_insert.is_none() && spec.number_column.is_empty() {
                source.insert(spec.access_table, &refs).map(|_| ())
            } else {
                source.transaction(|tx| {
                    let mut vals = values.clone();
                    number_row(tx, spec, &mut vals)?;
                    let refs: Vec<(&str, Value)> = vals.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                    tx.insert(spec.access_table, &refs)?;
                    if let Some(f) = spec.on_insert {
                        f(tx, &vals, now)?;
                    }
                    Ok(())
                })
            };
            if let Err(m) = done {
                if (op_id_ready || identity_ready) && sdb::is_duplicate_error(&m) {
                    log::info(NAME, &format!("{} 行{row_id} は既に届いていました({m})", spec.access_table));
                } else {
                    log::warn(NAME, &format!("{} の1行を送れませんでした: {m}", spec.access_table));
                    result.errors.push(format!("{}(行{row_id}): {m}", spec.access_table));
                    failed.push(row_id);
                    continue;
                }
            }
            if let Some(hook) = after_send.as_mut() {
                if let Err(m) = hook(spec, row_id) {
                    // 届いたか分からないまま抜ける: 「送信中」のまま残す(送れなかったと分かっている行だけ予約を外す)
                    if !failed.is_empty() {
                        flush(&mut deferred)?;
                    }
                    release_claim(conn, spec, &failed)?;
                    return Err(m);
                }
            }
            flush(&mut deferred)?;
            mark_synced(conn, spec, &[row_id])?;
            if spec.marks_enabled() {
                deferred = Some((spec.clone(), row_id));
            }
            sent += 1;
        }
        if !failed.is_empty() {
            flush(&mut deferred)?;
        }
        release_claim(conn, spec, &failed)?;
        if !unpushed_mark_rows(conn, spec).unwrap_or_default().is_empty() {
            flush(&mut deferred)?;
        }
        if sent > 0 {
            result.sent.push((spec.sqlite_table.into(), sent));
        }
        push_marks_into(&mut result, conn, source, spec)?;
    }
    Ok(result)
}

fn push_marks_into(result: &mut WriteBackResult, conn: &Connection, source: &SourceConnection, spec: &Spec) -> Result<(), String> {
    if !spec.marks_enabled() {
        return Ok(());
    }
    let (pushed, errors) = push_marks(conn, source, spec)?;
    if pushed > 0 {
        result.marked.push((spec.sqlite_table.into(), pushed));
    }
    result.errors.extend(errors);
    Ok(())
}

// ------------------------------------------------------------------ 在庫を動かす(入出庫履歴を送るとき)
fn val<'a>(values: &'a [(String, Value)], k: &str) -> &'a Value {
    values.iter().rev().find(|(n, _)| n == k).map_or(&Value::Null, |(_, v)| v)
}

/// Python の `int(x)`(文字・小数・真偽)。読めなければ None
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        Value::Bool(b) => Some(*b as i64),
        Value::Float(f) if f.is_finite() => Some(f.trunc() as i64),
        Value::Text(s) => {
            let t = crate::pynum::strip(s).replace('_', "");
            t.parse::<i64>().ok()
        }
        _ => None,
    }
}

/// 入出庫履歴を1行送るとき、共有の PalletMaster の在庫数も同じだけ**増減**で動かす(`sync_writeback.apply_stock`)
pub fn apply_stock(tx: &SourceTransaction<'_>, values: &[(String, Value)], now_default: &str) -> sdb::Source<()> {
    let kind = match val(values, "区分") { Value::Null => String::new(), v => if v.truthy() { v.py_str() } else { String::new() } };
    let (Some(width), Some(length)) = (py_int(val(values, "幅")), py_int(val(values, "丈"))) else { return Ok(()) };
    if !values.iter().any(|(k, _)| k == "幅") || !values.iter().any(|(k, _)| k == "丈") {
        return Ok(());
    }
    let qty_v = val(values, "数量");
    let qty = if qty_v.truthy() { match py_int(qty_v) { Some(n) => n, None => return Ok(()) } } else { 0 };
    if !(kind == "受入" || kind == "払出") || qty <= 0 {
        return Ok(());
    }
    let position = if val(values, "位置").truthy() { val(values, "位置").py_str() } else { String::new() };
    let now = if val(values, "更新日時").truthy() { val(values, "更新日時").clone() } else { Value::Text(now_default.into()) };
    let table = q(TBL_PALLET_MASTER);
    let found = tx.query(&format!("SELECT rowid AS _rid, 在庫数, リスト管理 FROM {table} WHERE CAST(幅 AS INTEGER) = ? AND CAST(丈 AS INTEGER) = ?   \
                                   AND TRIM(COALESCE(位置, '')) = TRIM(?) ORDER BY rowid LIMIT 1"),
                         &[Value::Int(width), Value::Int(length), Value::Text(position.clone())])?;
    let row = found.first();
    let stock = match row {
        Some(r) => {
            let s = r.get("在庫数");
            let text = if s.truthy() { s.py_str() } else { String::new() };
            if crate::pynum::strip(&text).is_empty() { 0 } else { crate::pynum::py_float(&text).map(|f| f.trunc() as i64).ok_or("在庫数を数にできません")? }
        }
        None => 0,
    };
    if kind == "受入" {
        if let Some(r) = row {
            tx.execute(&format!("UPDATE {table} SET 在庫数 = ?, 更新日時 = ? WHERE rowid = ?"), &[Value::Int(stock + qty), now, r.get("_rid").clone()])?;
            return Ok(());
        }
        let columns: HashSet<String> = tx.query(&format!("PRAGMA table_info({table})"), &[])?.iter().map(|r| r.get("name").py_str()).collect();
        let or = |k: &str, d: &str| { let v = val(values, k); if v.truthy() { v.clone() } else { Value::Text(d.into()) } };
        let mut new: Vec<(&str, Value)> = vec![("幅", Value::Int(width)), ("丈", Value::Int(length)), ("巾適合min", Value::Int(0)), ("巾適合max", Value::Int(0)),
            ("丈適合min", Value::Int(0)), ("丈適合max", Value::Int(0)), ("業界", or("業界", "一般")), ("記号", or("記号", "")),
            ("位置", Value::Text(position)), ("在庫数", Value::Int(qty)), ("リスト管理", Value::Text(String::new())), ("桁数", Value::Int(0)),
            ("脚数", Value::Int(0)), ("コード", Value::Text(String::new())), ("単位", Value::Text(String::new())), ("備考", or("備考", "")), ("更新日時", now)];
        if columns.contains("管理番号") {
            let top = tx.query(&format!("SELECT MAX(CAST(管理番号 AS INTEGER)) AS n FROM {table}"), &[])?;
            new.push(("管理番号", Value::Int(top.first().and_then(|r| int_of(r.get("n"))).unwrap_or(0) + 1)));
        }
        let new: Vec<(&str, Value)> = new.into_iter().filter(|(k, _)| columns.contains(*k)).collect();
        tx.insert(TBL_PALLET_MASTER, &new)?;
        return Ok(());
    }
    if row.is_none() || stock < qty {
        let note = format!("[共有の在庫が足りませんでした: 在庫{stock}・払出{qty}]");
        log::warn("packaging_tool.data_sync.writeback", &format!("払出が共有の在庫を超えました: {width}×{length} 在庫{stock} 払出{qty}"));
        let op = val(values, "送信ID");
        if op.truthy() {
            tx.execute(&format!("UPDATE {} SET 備考 = TRIM(COALESCE(備考, '') || ' ' || ?) WHERE 送信ID = ?", q(TBL_STOCK_HISTORY)), &[Value::Text(note), op.clone()])?;
        }
    }
    let Some(r) = row else { return Ok(()) };
    let left = (stock - qty).max(0);
    let managed = crate::pynum::strip(&match r.get("リスト管理") { v if v.truthy() => v.py_str(), _ => String::new() }) == "要";
    if left == 0 && !managed {
        tx.execute(&format!("DELETE FROM {table} WHERE rowid = ?"), &[r.get("_rid").clone()])?;
    } else {
        tx.execute(&format!("UPDATE {table} SET 在庫数 = ?, 更新日時 = ? WHERE rowid = ?"), &[Value::Int(left), now, r.get("_rid").clone()])?;
    }
    Ok(())
}

// ------------------------------------------------------------------ 共有に表・列が無いとき(送る物があるときだけ作る)
pub fn shared_table_ddl(table: &str) -> Option<String> {
    let body = match table {
        "ボード使用実績" => " 管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, ボード幅 INTEGER NOT NULL DEFAULT 0, ボード丈 INTEGER NOT NULL DEFAULT 0, \
                       ボードタイプ TEXT NOT NULL DEFAULT '', 枚数 INTEGER NOT NULL DEFAULT 0, 切断後幅 INTEGER NOT NULL DEFAULT 0, 切断後丈 INTEGER NOT NULL DEFAULT 0, \
                       製品幅 INTEGER NOT NULL DEFAULT 0, 製品丈 INTEGER NOT NULL DEFAULT 0, パレット幅 INTEGER NOT NULL DEFAULT 0, パレット丈 INTEGER NOT NULL DEFAULT 0, \
                       ロット番号 TEXT NOT NULL DEFAULT '', 使用日時 TEXT NOT NULL DEFAULT ''",
        "発注コメント" => " 管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, 発注キー TEXT NOT NULL DEFAULT '', コメントID TEXT NOT NULL DEFAULT '', \
                       書いた端末 TEXT NOT NULL DEFAULT '', 書いた側 TEXT NOT NULL DEFAULT '', 本文 TEXT NOT NULL DEFAULT '', 書いた日時 TEXT NOT NULL DEFAULT ''",
        "発注コメント閲覧" => " 管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, コメントID TEXT NOT NULL DEFAULT '', 見た端末 TEXT NOT NULL DEFAULT '', \
                         見た側 TEXT NOT NULL DEFAULT '', 見た日時 TEXT NOT NULL DEFAULT ''",
        "切断依頼" => " 管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, 依頼ID TEXT NOT NULL DEFAULT '', LotNo TEXT NOT NULL DEFAULT '', \
                     要約 TEXT NOT NULL DEFAULT '', 送った端末 TEXT NOT NULL DEFAULT '', 送った日時 TEXT NOT NULL DEFAULT '', 題名 TEXT NOT NULL DEFAULT '', \
                     紙面 TEXT NOT NULL DEFAULT '', 差し替え元 TEXT NOT NULL DEFAULT ''",
        "切断依頼状態" => " 管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, 依頼ID TEXT NOT NULL DEFAULT '', 状態 TEXT NOT NULL DEFAULT '', \
                       端末 TEXT NOT NULL DEFAULT '', 側 TEXT NOT NULL DEFAULT '', 日時 TEXT NOT NULL DEFAULT ''",
        "パレット在庫引当" => " 管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, 引当ID TEXT NOT NULL DEFAULT '', 発注キー TEXT NOT NULL DEFAULT '', \
                         LotNo TEXT NOT NULL DEFAULT '', 幅 INTEGER NOT NULL DEFAULT 0, 丈 INTEGER NOT NULL DEFAULT 0, 位置 TEXT NOT NULL DEFAULT '', \
                         区分 TEXT NOT NULL DEFAULT '', 台数 INTEGER NOT NULL DEFAULT 0, 端末 TEXT NOT NULL DEFAULT '', 日時 TEXT NOT NULL DEFAULT ''",
        "予定ロット" => " 管理番号 INTEGER PRIMARY KEY AUTOINCREMENT, 予定ID TEXT NOT NULL DEFAULT '', LotNo TEXT NOT NULL DEFAULT '', \
                      ライン TEXT NOT NULL DEFAULT '', 状態 TEXT NOT NULL DEFAULT '', 送った端末 TEXT NOT NULL DEFAULT '', 送った人 TEXT NOT NULL DEFAULT '', \
                      送った日時 TEXT NOT NULL DEFAULT '', 要約 TEXT NOT NULL DEFAULT ''",
        _ => return None,
    };
    Some(format!("CREATE TABLE IF NOT EXISTS \"{table}\" ({body})"))
}

pub const SHARED_ADDED_COLUMNS: [(&str, &[(&str, &str)]); 1] =
    [(TBL_WAREHOUSE_ORDER, &[("送信端末", "TEXT"), ("発注キー", "TEXT"), ("受注番号", "TEXT"), ("ロットの受注", "TEXT")])];

pub fn ensure_shared_tables(conn: &Connection, source: &SourceConnection, specs: &[Spec]) -> Vec<String> {
    let mut made = Vec::new();
    let Ok(names) = source.table_names() else { return made };
    let names: HashSet<String> = names.into_iter().collect();
    for spec in specs {
        let Some(ddl) = shared_table_ddl(spec.access_table) else { continue };
        if names.contains(spec.access_table) {
            continue;
        }
        match pending_rows(conn, spec, true) {
            Ok(r) if r.is_empty() => continue,
            Ok(_) => {}
            Err(_) => continue,
        }
        if source.execute(&ddl, &[]).is_ok() {
            made.push(spec.access_table.to_string());
        }
    }
    for spec in specs {
        let Some((_, added)) = SHARED_ADDED_COLUMNS.iter().find(|(t, _)| *t == spec.access_table) else { continue };
        if !names.contains(spec.access_table) {
            continue;
        }
        let Ok(have) = source.query(&format!("PRAGMA table_info({})", q(spec.access_table)), &[]) else { continue };
        let have: HashSet<String> = have.iter().map(|r| r.get("name").py_str()).collect();
        let missing: Vec<&(&str, &str)> = added.iter().filter(|(c, _)| !have.contains(*c)).collect();
        if missing.is_empty() || pending_rows(conn, spec, true).map(|r| r.is_empty()).unwrap_or(true) {
            continue;
        }
        for (c, kind) in missing {
            if source.execute(&format!("ALTER TABLE {} ADD COLUMN {} {kind}", q(spec.access_table), q(c)), &[]).is_err() {
                break;
            }
            made.push(format!("{}.{c}", spec.access_table));
        }
    }
    made
}

// ------------------------------------------------------------------ 取り違えの防止(shared_link)
pub const LINK_TABLE: &str = "つながっている共有";

/// 同じ共有マスタか(区切り・大文字小文字の揺れはそろえる。`os.path.normcase(os.path.normpath(p))` → `/`・小文字)
pub fn same_place(a: &str, b: &str) -> bool {
    norm_place(a) == norm_place(b)
}

fn norm_place(p: &str) -> String {
    let (sep, text) = if cfg!(windows) { ('\\', p.replace('/', "\\").to_lowercase()) } else { ('/', p.to_string()) };
    // 頭: Windows は UNC(\\server\share)かドライブ、posix は「/」1つ(ちょうど2つなら2つ)
    let (head, rest): (String, &str) = if cfg!(windows) {
        if let Some(r) = text.strip_prefix("\\\\") {
            let mut it = r.splitn(3, '\\');
            let (server, share) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
            let tail = it.next().unwrap_or("");
            (format!("\\\\{server}\\{share}\\"), tail)
        } else if text.len() >= 2 && text.as_bytes()[1] == b':' {
            let (d, r) = text.split_at(2);
            if r.starts_with('\\') { (format!("{d}\\"), r) } else { (d.to_string(), r) }
        } else if text.starts_with('\\') {
            ("\\".into(), text.as_str())
        } else {
            (String::new(), text.as_str())
        }
    } else {
        let n = text.chars().take_while(|c| *c == '/').count();
        (match n { 0 => "", 2 => "//", _ => "/" }.into(), text.as_str())
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(sep) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|x| *x != "..") {
                    parts.pop();
                } else if head.is_empty() {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let mut out = format!("{head}{}", parts.join(&sep.to_string()));
    if out.is_empty() {
        out = ".".into();
    }
    out.replace('\\', "/").to_lowercase()
}

fn ensure_link(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(&format!("CREATE TABLE IF NOT EXISTS [{LINK_TABLE}] ( 番号 INTEGER PRIMARY KEY CHECK (番号 = 1), 場所 TEXT NOT NULL, \
                                 覚えた日時 TEXT NOT NULL DEFAULT (datetime('now','localtime')))")).map_err(e)
}

pub fn remembered(conn: &Connection) -> Result<Option<String>, String> {
    ensure_link(conn)?;
    Ok(rows(conn, &format!("SELECT 場所 FROM [{LINK_TABLE}] WHERE 番号 = 1"), &[])?.first().map(|r| r.get("場所").py_str()))
}

pub fn remember(conn: &Connection, path: &Path) -> Result<(), String> {
    ensure_link(conn)?;
    conn.execute(&format!("INSERT OR REPLACE INTO [{LINK_TABLE}] (番号, 場所) VALUES (1, ?)"), [path.to_string_lossy()]).map_err(e).map(|_| ())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub current: String,
    pub previous: Option<String>,
    pub pending: usize,
    pub switched: bool,
}

impl Link {
    pub fn blocked(&self) -> bool {
        self.previous.as_ref().is_some_and(|p| !p.is_empty() && !same_place(p, &self.current)) && self.pending > 0
    }
    pub fn why(&self) -> String {
        if !self.blocked() {
            return String::new();
        }
        format!("共有マスタの置き場所が変わりました(前: {} → いま: {})。前の共有マスタ向けに作って、まだ送っていないものが {}件 あるので、\
                 新しい共有マスタへは送りません(2つの共有の中身が混ざるため)。設定の置き場所を前に戻すと送れます。送り終われば、新しい置き場所に切り替えられます。",
                self.previous.clone().unwrap_or_default(), self.current, self.pending)
    }
}

/// 送る前・取り込む前に呼ぶ。`extra` は実績など、ここで数えない送れていない分
pub fn bind(conn: &Connection, path: &Path, specs: &[Spec], extra: &[(String, usize)]) -> Result<Link, String> {
    let previous = remembered(conn)?;
    let mut link = Link { current: path.to_string_lossy().into_owned(), previous: previous.clone(), pending: 0, switched: false };
    let Some(prev) = previous else {
        remember(conn, path)?;
        return Ok(link);
    };
    if same_place(&prev, &link.current) {
        return Ok(link);
    }
    link.pending = unsent_writeback_tables(conn, specs, extra).iter().map(|x| x.1).sum();
    if link.pending > 0 {
        log::warn("packaging_tool.shared_link", &link.why());
        return Ok(link);
    }
    remember(conn, path)?;
    link.switched = true;
    Ok(link)
}

/// 手元で増えた行を共有へ送る(`sync_writeback._write_back` の、実績を除いた部分)
pub fn write_back_to(conn: &Connection, path: Option<&Path>, guards: &Guards, new_id: &mut dyn FnMut() -> String, now: &str,
                     missing_why: &str, extra: &[(String, usize)], after_send: AfterSend<'_>) -> Result<WriteBackResult, String> {
    let mut result = WriteBackResult::default();
    let Some(path) = path else {
        result.skipped_reason = missing_why.into();
        return Ok(result);
    };
    let specs = specs();
    let mut extra = extra.to_vec();
    let waiting = crate::patterns::pending(conn).iter().map(|x| x.1).sum::<usize>();
    if waiting > 0 {
        extra.push((crate::patterns::HEADER.into(), waiting));
    }
    let link = bind(conn, path, &specs, &extra)?;
    if link.blocked() {
        result.skipped_reason = link.why();
        return Ok(result);
    }
    let source = match SourceConnection::open(path) {
        Ok(s) => s,
        Err(m) => {
            result.skipped_reason = format!("取り込み元を開けませんでした: {m}");
            return Ok(result);
        }
    };
    ensure_shared_tables(conn, &source, &specs);
    let mut result = write_back(conn, &source, &specs, guards, new_id, now, after_send)?;
    // 実績も同じ取り込み元へ。発注の書き戻しとは別に失敗させる
    let head = crate::patterns::HEADER;
    match crate::patterns::push(conn, &source, new_id, now) {
        Ok(p) => {
            if p.sent > 0 {
                result.sent.push((head.into(), p.sent));
            }
            if p.usage + p.deleted > 0 {
                result.sent.push((format!("{head}(使用回数・削除)"), p.usage + p.deleted));
            }
            result.errors.extend(p.errors.iter().map(|x| format!("{head}: {x}")));
        }
        Err(m) => {
            log::error("packaging_tool.data_sync.writeback", &format!("実績の書き戻しで例外: {m}"));
            result.errors.push(format!("{head}: {m}"));
        }
    }
    Ok(result)
}

/// まだ共有へ渡せていない数(実績も)
pub fn unsent_all(conn: &Connection) -> Vec<(String, usize)> {
    let n = crate::patterns::pending(conn).iter().map(|x| x.1).sum::<usize>();
    let extra = if n > 0 { vec![(crate::patterns::HEADER.to_string(), n)] } else { vec![] };
    unsent_writeback_tables(conn, &specs(), &extra)
}

/// 共有に二重登録の防止を用意する(取り込みのときに見る)。表ごとの結果の1行
pub fn ensure_guards(path: &Path, guards: &Guards) -> Vec<String> {
    let source = match SourceConnection::open(path) {
        Ok(s) => s,
        Err(m) => return vec![format!("二重登録の防止: 取り込み元を開けないので確かめられません({m})")],
    };
    let names: HashSet<String> = source.table_names().unwrap_or_default().into_iter().collect();
    let mut lines = Vec::new();
    for spec in specs() {
        if !names.contains(spec.access_table) || guard_state(&source, &spec).ok() {
            continue;
        }
        guards.ensure_op_id_column(&source, &spec);
        guards.ensure_identity_index(&source, &spec);
        let after = guard_state(&source, &spec);
        lines.push(if after.ok() {
            format!("二重登録の防止: {} に一意インデックスを作りました", spec.access_table)
        } else {
            format!("二重登録の防止: {} は用意できませんでした ── {}", spec.access_table, after.why())
        });
    }
    let head = crate::patterns::HEADER;
    if names.contains(head) && crate::patterns::guard_state(&source).is_some_and(|w| !w.is_empty()) {
        lines.push(if crate::patterns::ensure_guard(&source) {
            format!("二重登録の防止: {head} に「同じ実績は1件だけ」を付けました")
        } else {
            format!("二重登録の防止: {head} は用意できませんでした ── {}", crate::patterns::guard_state(&source).unwrap_or_else(|| "None".into()))
        });
    }
    for l in &lines {
        log::info("packaging_tool.data_sync.writeback", l);
    }
    lines
}

/// uuid4 の16進(32文字)
pub fn new_op_id() -> String {
    let mut b = [0u8; 16];
    getrandom(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn getrandom(buf: &mut [u8]) {
    use std::hash::{BuildHasher, Hasher};
    for chunk in buf.chunks_mut(8) {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        let v = h.finish().to_le_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
}
