//! 手元DB(この PC の作業用DB)の開き方・壊れたときの戻し方・表の形(土3。元: `packaging_tool/db.py`)。
//!
//! - 開くたびに: 外部キー ON・待ち 10 秒・WAL(使えなければそのまま)
//! - **壊れていたら退けて作り直す**(名前は「<名前>.壊れていた_<日時><拡張子>」。付き添いのファイルも一緒に)。
//!   中身は取り込み元から取り込み直せるので、壊れたまま起動ごと止めない
//! - 表の形: 古い形の表は作り直す・足りない列は足す → schema.sql(Python と同じファイル)→ あとから足した列・
//!   実績とメモの表 → 空の基準表に初期値
//!
//! 初期値・あとから足す列などのデータは `data/local_schema.json`(Python の定数から作り、試験が食い違いを見る)。

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use rusqlite::Connection;
use serde_json::Value as J;
use unicode_normalization::UnicodeNormalization;

use crate::log;
use crate::pynum::Value;
use crate::sqlite_util::{error_text, select, utf8, Row};

const NAME: &str = "packaging_tool.db";
const SCHEMA_SQL: &str = include_str!("../../../packaging_tool/schema.sql");
pub(crate) static DATA: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../data/local_schema.json")).expect("local_schema.json"));

pub const CORRUPT_MARKERS: [&str; 4] =
    ["file is not a database", "database disk image is malformed", "malformed database schema", "file is encrypted"];
pub const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

fn text(v: &J) -> &str {
    v.as_str().unwrap_or("")
}

/// 見本の値の書き方 → 値(`{"f": "..."}` は小数)
pub(crate) fn value_of(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Float(n.as_f64().unwrap_or(0.0))),
        J::String(s) => Value::Text(s.clone()),
        J::Object(o) if o.contains_key("f") => Value::Float(text(&o["f"]).parse().unwrap_or(0.0)),
        _ => Value::Null,
    }
}

/// 開く。外部キー ON・待ち 10 秒・WAL
pub fn get_connection(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.execute_batch("PRAGMA foreign_keys = ON")?;
    enable_wal(&conn);
    Ok(conn)
}

pub fn enable_wal(conn: &Connection) {
    match conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {}
        Ok(mode) => log::info(NAME, &format!("WALは使えませんでした(journal_mode={mode})。既定のまま続行します")),
        Err(e) => log::warn(NAME, &format!("WALを有効にできませんでした(既定のまま続行): {}", error_text(&e))),
    }
}

/// 壊れている印のエラーか
pub fn is_corrupt(message: &str) -> bool {
    let m = message.to_lowercase();
    CORRUPT_MARKERS.iter().any(|k| m.contains(k))
}

fn with_suffix(path: &Path, extra: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(extra);
    s.into()
}

/// 壊れたファイルを退ける。`stamp` は "YYYYMMDD_HHMMSS"
pub fn quarantine(path: &Path, stamp: &str) -> std::io::Result<PathBuf> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    let moved = path.with_file_name(format!("{stem}.壊れていた_{stamp}{ext}"));
    std::fs::rename(path, &moved)?;
    for extra in SIDECARS {
        let side = with_suffix(path, extra);
        if side.exists() {
            std::fs::rename(&side, with_suffix(&moved, extra))?;
        }
    }
    Ok(moved)
}

/// 開いて表の形を整える。壊れていたら退けて作り直し、利用者への一言を返す(作り直さなければ空)
pub fn prepare(path: &Path, stamp: &str) -> Result<String, String> {
    let first = get_connection(path).map_err(|e| error_text(&e)).and_then(|c| apply_schema(&c));
    let reason = match first {
        Ok(()) => return Ok(String::new()),
        Err(e) if is_corrupt(&e) => e,
        Err(e) => return Err(e),
    };
    log::warn(NAME, &format!("作業用DBが壊れています({reason}): {}", path.display()));
    let moved = quarantine(path, stamp).map_err(|e| {
        format!("作業用DBが壊れていて({reason})、退けることもできませんでした({e})。このツールを全部閉じてから開き直してください。\
                 直らなければ {} を別の名前に変えてから開いてください。", path.display())
    })?;
    let conn = get_connection(path).map_err(|e| error_text(&e))?;
    apply_schema(&conn)?;
    log::warn(NAME, &format!("壊れた作業用DBを {} へ退けて、新しく作り直しました", moved.display()));
    let name = moved.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(format!("作業用DBが壊れていたため({reason})、新しく作り直しました。中身は取り込み元から取り込み直します。\
                壊れていたファイルは {name} として残しています(まだ送れていなかった発注などがあれば、そこに入っています)。"))
}

fn e(err: rusqlite::Error) -> String {
    error_text(&err)
}

fn table_sql(conn: &Connection, table: &str) -> Result<Option<String>, String> {
    let rows = select(conn, "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?", &[Value::Text(table.into())], &utf8).map_err(e)?;
    Ok(rows.first().map(|r| match r.get("sql") {
        Value::Text(s) => s.clone(),
        _ => String::new(),
    }))
}

fn columns(conn: &Connection, quoted: &str) -> Result<Vec<String>, String> {
    let rows = select(conn, &format!("PRAGMA table_info({quoted})"), &[], &utf8).map_err(e)?;
    Ok(rows.iter().map(|r| r.get("name").py_str()).collect())
}

fn exists(conn: &Connection, table: &str) -> Result<bool, String> {
    Ok(!select(conn, "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", &[Value::Text(table.into())], &utf8).map_err(e)?.is_empty())
}

fn run(conn: &Connection, sql: &str, params: &[Value]) -> Result<usize, String> {
    conn.execute(sql, rusqlite::params_from_iter(params)).map_err(e)
}

fn q(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// 表の形を整える(起動のたびに通る。何度流しても同じ)
pub fn apply_schema(conn: &Connection) -> Result<(), String> {
    migrate_before_schema(conn)?;
    // Python は文字として読む(改行は \n にそろう)。Windows の取り出しで \r\n になっていても同じ形で作る
    conn.execute_batch(&SCHEMA_SQL.replace("\r\n", "\n")).map_err(e)?;
    migrate_after_schema(conn)?;
    seed_thresholds(conn)
}

fn drop_if_old_shape(conn: &Connection, table: &str, markers: &[&str], why: &str) -> Result<(), String> {
    let Some(ddl) = table_sql(conn, table)? else { return Ok(()) };
    if markers.iter().any(|m| ddl.contains(m)) {
        log::info(NAME, &format!("{table}を{why}作り直します。再取り込みが必要です"));
        run(conn, &format!("DROP TABLE [{table}]"), &[])?;
    }
    Ok(())
}

fn drop_if_missing_columns(conn: &Connection, table: &str, cols: &[&str], why: &str) -> Result<(), String> {
    let Some(ddl) = table_sql(conn, table)? else { return Ok(()) };
    if cols.iter().any(|c| !ddl.contains(c)) {
        log::info(NAME, &format!("{table}に列を足すため作り直します({why})。再取り込みが必要です"));
        run(conn, &format!("DROP TABLE [{table}]"), &[])?;
    }
    Ok(())
}

const BOARD_USAGE_PARKED: &str = "ボード使用実績_移行中";
const COMMENT_READ_PARKED: &str = "発注コメント既読_移行中";

fn migrate_before_schema(conn: &Connection) -> Result<(), String> {
    drop_if_old_shape(conn, "仕掛ロット", &["ロット番号        TEXT PRIMARY KEY", "ロット番号 TEXT PRIMARY KEY", "試験NO"],
                      "新しい形(代理キー・品質グレード_表面処理)")?;
    drop_if_old_shape(conn, "仕掛引当", &["引当番号     REAL", "引当番号 REAL"], "引当番号を文字列に")?;
    drop_if_missing_columns(conn, "仕掛ロット",
        &["前々工程実績_枚本数", "前工程実績_枚本数", "BOX最終実績_設備名", "BOX最終実績_板厚", "BOX最終実績_板幅",
          "BOX最終実績_板丈", "BOX最終実績_枚本数", "検査番号", "オーダー材質", "VC", "比重", "形状"],
        "前工程まわりと BOX最終実績・検査番号・作業ラインの判定の列")?;
    drop_if_missing_columns(conn, "仕掛引当", &["検査番号"], "検査番号")?;
    // 古いボード使用実績(最終使用日時の形)は脇へ置き、表を作り直してから引き継ぐ
    if let Some(ddl) = table_sql(conn, "ボード使用実績")? {
        if ddl.contains("最終使用日時") {
            run(conn, &format!("DROP TABLE IF EXISTS [{BOARD_USAGE_PARKED}]"), &[])?;
            run(conn, &format!("ALTER TABLE [ボード使用実績] RENAME TO [{BOARD_USAGE_PARKED}]"), &[])?;
            log::info(NAME, "ボード使用実績を新しい形に作り変えます(古い集計は引き継ぎます)");
        }
    }
    let cols = columns(conn, "[発注コメント既読]")?;
    if !cols.is_empty() && !cols.iter().any(|c| c == "側") {
        run(conn, &format!("DROP TABLE IF EXISTS [{COMMENT_READ_PARKED}]"), &[])?;
        run(conn, &format!("ALTER TABLE [発注コメント既読] RENAME TO [{COMMENT_READ_PARKED}]"), &[])?;
    }
    Ok(())
}

fn migrate_after_schema(conn: &Connection) -> Result<(), String> {
    if exists(conn, BOARD_USAGE_PARKED)? {
        let moved = run(conn, &format!(
            "INSERT INTO [ボード使用実績] (ボード幅, ボード丈, ボードタイプ, 枚数, 使用日時) \
             SELECT ボード幅, ボード丈, ボードタイプ, 使用回数, 最終使用日時 FROM [{BOARD_USAGE_PARKED}] WHERE 使用回数 > 0"), &[])?;
        run(conn, &format!("DROP TABLE [{BOARD_USAGE_PARKED}]"), &[])?;
        log::info(NAME, &format!("古いボード使用実績を{moved}件引き継ぎました"));
    }
    if exists(conn, COMMENT_READ_PARKED)? {
        for side in ["現場", "倉庫"] {
            run(conn, &format!("INSERT OR IGNORE INTO [発注コメント既読] (コメントID, 側) SELECT コメントID, ? FROM [{COMMENT_READ_PARKED}]"),
                &[Value::Text(side.into())])?;
        }
        run(conn, &format!("DROP TABLE [{COMMENT_READ_PARKED}]"), &[])?;
        log::info(NAME, "コメントの既読を側(現場/倉庫)ごとの形に移しました");
    }
    // 資材パレット注文管理 にあとから足した列
    let have = columns(conn, "[資材パレット注文管理]")?;
    if !have.is_empty() {
        for c in DATA["order_added_columns"].as_array().unwrap() {
            let (name, kind) = (text(&c[0]), text(&c[1]));
            if !have.iter().any(|h| h == name) {
                run(conn, &format!("ALTER TABLE [資材パレット注文管理] ADD COLUMN [{name}] {kind}"), &[])?;
                log::info(NAME, &format!("資材パレット注文管理 に {name} 列を足しました"));
            }
        }
    }
    add_origin_columns(conn)?;
    add_rule_columns(conn)?;
    // 実績の表(pattern_store.ensure_tables)とメモの表(memo_store.ensure_tables)
    for sql in DATA["pattern_ddl"].as_array().unwrap() {
        run(conn, text(sql), &[])?;
    }
    move_provisional(conn)?;
    for sql in DATA["memo_ddl"].as_array().unwrap() {
        run(conn, text(sql), &[])?;
    }
    Ok(())
}

fn add_origin_columns(conn: &Connection) -> Result<(), String> {
    let log_table = text(&DATA["sync_log_table"]);
    let log_ready = exists(conn, log_table)?;
    for spec in DATA["writeback"].as_array().unwrap() {
        let (table, origin, key) = (text(&spec[0]), text(&spec[1]), text(&spec[2]));
        let have = columns(conn, &format!("[{table}]"))?;
        if have.is_empty() || have.iter().any(|h| h == origin) {
            continue;
        }
        run(conn, &format!("ALTER TABLE [{table}] ADD COLUMN [{origin}] TEXT NOT NULL DEFAULT '{}'", text(&DATA["origin_local"])), &[])?;
        let moved = if log_ready {
            run(conn, &format!("UPDATE [{table}] SET [{origin}] = ? WHERE [{key}] IN (SELECT 行ID FROM [{log_table}]  WHERE テーブル名 = ? AND 状態 = ?)"),
                &[Value::Text(text(&DATA["origin_imported"]).into()), Value::Text(table.into()), Value::Text(text(&DATA["sync_done"]).into())])?
        } else {
            0
        };
        log::info(NAME, &format!("{table} に {origin} 列を足しました(済みの {moved}行 を取込に)"));
    }
    Ok(())
}

fn query(conn: &Connection, sql: &str) -> Result<Vec<Row>, String> {
    select(conn, sql, &[], &utf8).map_err(e)
}

fn add_rule_columns(conn: &Connection) -> Result<(), String> {
    let pl = &DATA["pallet_limit"];
    let ks = &DATA["kanban"];
    let targets = [
        (text(&pl["table"]).to_string(), pl["added"].as_array().unwrap().clone()),
        (text(&ks["table"]).to_string(), ks["added"].as_array().unwrap().clone()),
        (text(&DATA["lot_plan_table"]).to_string(), vec![serde_json::json!(["共有番号", "INTEGER"])]),
    ];
    for (table, added) in targets {
        let mut have = columns(conn, &q(&table))?;
        if have.is_empty() {
            continue;
        }
        if table == text(&pl["table"]) && have.iter().any(|h| h == text(&pl["old"])) {
            merge_delivery_columns(conn, &have)?;
            have = columns(conn, &q(&table))?;
        }
        let missing: Vec<(String, String)> = added
            .iter()
            .map(|c| (text(&c[0]).to_string(), text(&c[1]).to_string()))
            .filter(|(c, _)| !have.contains(c))
            .collect();
        for (column, kind) in &missing {
            run(conn, &format!("ALTER TABLE {} ADD COLUMN {} {kind}", q(&table), q(column)), &[])?;
            log::info(NAME, &format!("{table} に {column} 列を足しました"));
        }
        if !missing.is_empty() && table == text(&ks["table"]) {
            upgrade_kanban_rows(conn)?;
        }
    }
    Ok(())
}

/// 納入先の列を「納入先名称」1つにまとめる(`pallet_limit_rules.merge_delivery_columns`)。言うこと
pub fn merge_delivery_columns(conn: &Connection, have: &[String]) -> Result<String, String> {
    let pl = &DATA["pallet_limit"];
    let (new_name, old_name) = (text(&pl["new"]), text(&pl["old"]));
    let (new, old, table) = (q(new_name), q(old_name), q(text(&pl["table"])));
    if !have.iter().any(|h| h == old_name) {
        return Ok(String::new());
    }
    if !have.iter().any(|h| h == new_name) {
        run(conn, &format!("ALTER TABLE {table} RENAME COLUMN {old} TO {new}"), &[])?;
        return Ok("列「納入先」を「納入先名称」に名前を変えました".into());
    }
    let counted = query(conn, &format!("SELECT COUNT(*) AS n FROM {table} WHERE COALESCE({new}, '') <> '' AND COALESCE({old}, '') <> '' AND {new} <> {old}"))?;
    let conflicts = match counted.first().map(|r| r.get("n")) {
        Some(Value::Int(n)) => *n,
        _ => 0,
    };
    let moved = run(conn, &format!("UPDATE {table} SET {new} = {old} WHERE COALESCE({new}, '') = '' AND COALESCE({old}, '') <> ''"), &[])?;
    run(conn, &format!("ALTER TABLE {table} DROP COLUMN {old}"), &[])?;
    let mut said = format!("列「納入先」と「納入先名称」を「納入先名称」1つにまとめました(写した行 {moved}");
    if conflicts > 0 {
        said += &format!("。両方に違う値があった {conflicts}行 は 納入先名称 のほうを残しました");
    }
    Ok(said + ")")
}

/// 全角半角と前後の空白だけそろえる(`kanban_shelves._same`)
fn same(v: &Value) -> String {
    let t = if matches!(v, Value::Null) { String::new() } else { v.py_str() };
    crate::pynum::strip(&t.nfkc().collect::<String>()).to_string()
}

/// `kanban_shelves._int`: int(float(value or 0))。読めなければ 0
fn int_of(v: &Value) -> i64 {
    if !v.truthy() {
        return 0;
    }
    match v {
        Value::Int(i) => *i,
        Value::Bool(b) => *b as i64,
        Value::Float(x) if x.is_finite() => x.trunc() as i64,
        other => crate::pynum::py_float(&other.py_str()).filter(|x| x.is_finite()).map_or(0, |x| x.trunc() as i64),
    }
}

/// 置き場の欄 → 名前の集まり(拠点の印は数えない。`location_service._split_labels`)
fn split_shelves(v: &Value) -> std::collections::BTreeSet<String> {
    if !v.truthy() {
        return Default::default();
    }
    v.py_str()
        .split(',')
        .map(|t| crate::pynum::strip(t).to_string())
        .filter(|t| !t.is_empty())
        .filter(|t| {
            let n: String = t.nfkc().collect();
            let n = crate::pynum::strip(&n);
            !(n.starts_with("拠点") && !crate::pynum::strip(&n["拠点".len()..]).is_empty())
        })
        .collect()
}

/// VER4.8.68 で作った看板置き場に VER4.8.69 の対応を足す(`kanban_shelves.upgrade_rows`)
pub(crate) fn upgrade_kanban_rows(conn: &Connection) -> Result<i64, String> {
    let ks = &DATA["kanban"];
    let table = q(text(&ks["table"]));
    let rows = query(conn, &format!("SELECT * FROM {table}"))?;
    let old = split_shelves(&Value::Text(text(&ks["l1_4_8_68"]).into()));
    let mut changed = 0;
    for row in &rows {
        if same(row.get("看板")) == "看板_L1" && same(row.get("資材の注記")).is_empty() && split_shelves(row.get("置き場")) == old {
            run(conn, &format!("UPDATE {table} SET \"置き場\" = ?, \"備考\" = ? WHERE \"ID\" = ?"),
                &[Value::Text(text(&ks["l1"]).into()), Value::Text(text(&ks["l1_remark"]).into()), row.get("ID").clone()])?;
            changed += 1;
        }
    }
    let have: Vec<(String, String, i64, i64)> =
        rows.iter().map(|r| (same(r.get("看板")), same(r.get("資材の注記")), int_of(r.get("幅")), int_of(r.get("丈")))).collect();
    for add in ks["added_rows"].as_array().unwrap() {
        let cells: Vec<(String, Value)> = add.as_array().unwrap().iter().map(|kv| (text(&kv[0]).to_string(), value_of(&kv[1]))).collect();
        let get = |k: &str| cells.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
        let key = (get("看板").py_str(), get("資材の注記").py_str(), int_of(&get("幅")), int_of(&get("丈")));
        if have.contains(&key) {
            continue;
        }
        let cols: Vec<String> = cells.iter().map(|(k, _)| q(k)).collect();
        let vals: Vec<Value> = cells.iter().map(|(_, v)| v.clone()).collect();
        run(conn, &format!("INSERT INTO {table} ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(",")), &vals)?;
        changed += 1;
    }
    if changed > 0 {
        log::info(NAME, &format!("{} に VER4.8.69 の対応を足しました({changed}行)", text(&ks["table"])));
    }
    Ok(changed)
}

/// 仮の名前の実績の表があれば中身を移して消す(`pattern_store._move_provisional`)
fn move_provisional(conn: &Connection) -> Result<(), String> {
    let existing: Vec<String> = query(conn, "SELECT name FROM sqlite_master WHERE type='table'")?.iter().map(|r| r.get("name").py_str()).collect();
    for p in DATA["provisional"].as_array().unwrap() {
        let (old, new, header) = (text(&p[0]), text(&p[1]), p[2].as_bool() == Some(true));
        if !existing.iter().any(|n| n == old) || old == new {
            continue;
        }
        let n = match query(conn, &format!("SELECT COUNT(*) AS n FROM {}", q(new)))?.first().map(|r| r.get("n").clone()) {
            Some(Value::Int(n)) => n,
            _ => 0,
        };
        if n == 0 {
            run(conn, &format!("INSERT INTO {} SELECT * FROM {}", q(new), q(old)), &[])?;
        }
        run(conn, &format!("DROP TABLE {}", q(old)), &[])?;
        if header {
            run(conn, &format!("UPDATE {} SET 取込元実績ID = NULL, 保存形式 = ?", q(new)), &[Value::Int(DATA["pt_format_ver"].as_i64().unwrap_or(0))])?;
        }
        log::info(NAME, &format!("仮の名前の表 {old} を {new} へ移しました"));
    }
    Ok(())
}

/// 表の初期値(表を読めないときの判定に使う)
pub fn seed_rows(table: &str) -> Vec<Row> {
    DATA["seeds"].as_array().unwrap().iter().filter(|s| text(&s["table"]) == table).flat_map(|s| s["rows"].as_array().unwrap())
        .map(|r| Row(r.as_array().unwrap().iter().map(|kv| (text(&kv[0]).to_string(), value_of(&kv[1]))).collect())).collect()
}

/// 判定の条件の表を読む(有効な行だけ・並び順)。読めなければ初期値
pub fn rule_rows(conn: &Connection, table: &str, name: &str) -> Vec<Row> {
    select(conn, &format!("SELECT * FROM {} WHERE COALESCE(有効, 1) <> 0 ORDER BY 並び順, rowid", q(table)), &[], &utf8).unwrap_or_else(|x| {
        log::warn(name, &format!("{table} を読めません(初期値で判定します): {}", error_text(&x)));
        seed_rows(table)
    })
}

/// 空の基準表に初期値を入れる。**入っている表には触らない**(直した値を書き戻さない)
fn seed_thresholds(conn: &Connection) -> Result<(), String> {
    for seed in DATA["seeds"].as_array().unwrap() {
        let table = text(&seed["table"]);
        let quote = |n: &str| if text(&seed["quote"]) == "[]" { format!("[{n}]") } else { q(n) };
        let counted = conn.query_row(&format!("SELECT COUNT(*) FROM {}", quote(table)), [], |r| r.get::<_, i64>(0));
        match counted {
            Ok(0) => {}
            Ok(_) => continue,
            Err(err) => {
                log::warn(NAME, &format!("{table} を数えられません: {}", error_text(&err)));
                continue;
            }
        }
        let rows = seed["rows"].as_array().unwrap();
        let Some(first) = rows.first() else { continue };
        let cols: Vec<String> = first.as_array().unwrap().iter().map(|kv| text(&kv[0]).to_string()).collect();
        let sql = format!("INSERT INTO {} ({}) VALUES ({})", quote(table), cols.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", "),
                          vec!["?"; cols.len()].join(", "));
        let tx = conn.unchecked_transaction().map_err(e)?;
        for row in rows {
            let vals: Vec<Value> = cols
                .iter()
                .map(|c| row.as_array().unwrap().iter().find(|kv| text(&kv[0]) == c).map_or(Value::Null, |kv| value_of(&kv[1])))
                .collect();
            tx.execute(&sql, rusqlite::params_from_iter(&vals)).map_err(e)?;
        }
        tx.commit().map_err(e)?;
        log::info(NAME, &format!("{table} に初期値を{}件入れました", rows.len()));
    }
    Ok(())
}
