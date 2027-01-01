//! 実績(配置の控え)を共有へ渡す(元: `packaging_tool/pattern_sync.py` の `push`・`pattern_copies.py`)。
//!
//! 1件 = ヘッダ + 明細3表。まとめて1つの取引で足す。送信ID で送り直しを、中身(ヘッダと明細)で写しを止める。
//! 読んだ回数は増減で足し、消したものは消す。送る物が無ければ共有に触らない。
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use rusqlite::Connection;

use crate::log;
use crate::pynum::{py_float, repr, strip, Value};
use crate::source_db::{self as sdb, quote_identifier as q, SourceConnection, SourceTransaction};
use crate::sqlite_toolkit::{error_text, select, utf8, Row};
use crate::writeback::{file_stamp, FileStamp};

const NAME: &str = "packaging_tool.pattern_sync";
pub const HEADER: &str = "パレット実績ヘッダ";
pub const DELETED: &str = "実績削除待ち";
pub type Columns = &'static [(&'static str, &'static str)];
const I: &str = "INTEGER";
const T: &str = "TEXT";

pub const HEADER_COLUMNS: Columns = &[("保存形式", I), ("パレット幅", I), ("パレット丈", I), ("製品幅", I), ("製品丈", I), ("製品回転", I), ("ボード種別", T), ("配置方式", T),
    ("狭幅下", I), ("狭幅上", I), ("保護材", T), ("アングル", T), ("プロテック確定値", T), ("LotNo", T), ("拠点", T), ("登録日時", T), ("更新日時", T), ("使用回数", I), ("送信ID", T)];
const SELECT_COLUMNS: Columns = &[("区分", T), ("行順", I), ("幅", I), ("丈", I), ("枚数", I), ("タグ", T)];
const PLACE_COLUMNS: Columns = &[("区分", T), ("順番", I), ("板ID", I), ("インスタンスID", T), ("座標X", I), ("座標Y", I), ("幅", I), ("丈", I), ("元幅", I), ("元丈", I), ("補填", I)];
const CUT_COLUMNS: Columns = &[("種別", T), ("キー", T), ("値", I)];
pub const DETAIL_TABLES: [(&str, Columns, &str); 3] = [("パレット実績選定", SELECT_COLUMNS, "行順"), ("パレット実績配置", PLACE_COLUMNS, "順番"), ("パレット実績カット", CUT_COLUMNS, "rowid")];

fn e(err: rusqlite::Error) -> String {
    error_text(&err)
}

/// 表と索引を作る文(手元と共有で同じ)
pub fn create_sql(table: &str, columns: Columns, header: bool) -> Vec<String> {
    let mut body = if header { vec!["実績ID INTEGER PRIMARY KEY AUTOINCREMENT".to_string()] } else { vec!["明細ID INTEGER PRIMARY KEY AUTOINCREMENT".into(), "実績ID INTEGER NOT NULL".into()] };
    body.extend(columns.iter().map(|(n, k)| format!("{} {k}", q(n))));
    let mut out = vec![format!("CREATE TABLE IF NOT EXISTS {} ({})", q(table), body.join(", "))];
    if header {
        out.push(format!("CREATE INDEX IF NOT EXISTS {} ON {} (パレット幅, パレット丈)", q(&format!("idx_{table}_pallet")), q(table)));
        out.push(format!("CREATE UNIQUE INDEX IF NOT EXISTS {} ON {} (送信ID)", q(&format!("idx_{table}_sendid")), q(table)));
    } else {
        out.push(format!("CREATE INDEX IF NOT EXISTS {} ON {} (実績ID)", q(&format!("idx_{table}_id")), q(table)));
    }
    out
}

/// NULL・空・数でないものは 0(VBA `PtLong`)
pub fn pt_long(v: &Value) -> i64 {
    match v {
        Value::Null | Value::Blob(_) => 0,
        Value::Bool(b) => *b as i64,
        Value::Int(i) => *i,
        other => py_float(strip(&other.py_str())).filter(|f| f.is_finite()).map(|f| f.trunc() as i64).unwrap_or(0),
    }
}

/// まだ共有へ渡せていないもの(数えられなければ「1件ある」)
pub fn pending(conn: &Connection) -> Vec<(&'static str, usize)> {
    let h = q(HEADER);
    let count = |sql: String| conn.query_row(&sql, [], |r| r.get::<_, i64>(0)).map(|n| n as usize);
    let all = (|| -> rusqlite::Result<[usize; 3]> {
        Ok([count(format!("SELECT COUNT(*) FROM {h} WHERE 取込元実績ID IS NULL"))?,
            count(format!("SELECT COUNT(*) FROM {h} WHERE 取込元実績ID IS NOT NULL AND COALESCE(使用回数未反映, 0) > 0"))?,
            count(format!("SELECT COUNT(*) FROM {}", q(DELETED)))?])
    })();
    match all {
        Ok(n) => ["未送信の実績", "未反映の使用回数", "未反映の削除"].into_iter().zip(n).filter(|x| x.1 > 0).collect(),
        Err(err) => {
            let m = error_text(&err);
            if m.to_lowercase().contains("no such table") {
                return vec![];
            }
            log::warn(NAME, &format!("送れていない実績を数えられませんでした(取り込みは見送ります): {m}"));
            vec![("数えられなかった実績", 1)]
        }
    }
}

// ------------------------------------------------------------------ 同じ実績か(`pattern_copies`)
/// 比べる形(型の無い列に数が文字で入っていても同じになるように)
fn norm(v: &Value, kind: &str) -> String {
    let num = |f: f64| if f.is_finite() && f.fract() == 0.0 { format!("n{}", f as i128) } else { format!("n{}", repr(f)) };
    match v {
        Value::Null => "-".into(),
        Value::Int(i) => format!("n{i}"),
        Value::Bool(b) => format!("n{}", *b as i64),
        Value::Float(f) => num(*f),
        Value::Text(_) | Value::Blob(_) => {
            let s = v.py_str();
            let s = strip(&s);
            if s.is_empty() {
                return "-".into();
            }
            if kind == I {
                if let Some(f) = py_float(s) {
                    return num(f);
                }
            }
            format!("t{s}")
        }
    }
}

fn key_columns() -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    HEADER_COLUMNS.iter().filter(|c| !["送信ID", "使用回数", "更新日時"].contains(&c.0))
}

pub(crate) fn header_key(row: &Row) -> Vec<String> {
    static NONE: Value = Value::Null;
    key_columns().map(|(n, k)| norm(row.0.iter().find(|x| x.0 == *n).map(|x| &x.1).unwrap_or(&NONE), k)).collect()
}

/// 明細の中身の印(行の並びは見ない)。`query` は手元か共有
fn details_sign(query: &dyn Fn(&str, &[Value]) -> Result<Vec<Row>, String>, pid: i64) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (table, columns, _) in DETAIL_TABLES {
        let rows = match query(&format!("SELECT * FROM {} WHERE 実績ID IN (?, ?)", q(table)), &[Value::Int(pid), Value::Text(pid.to_string())]) {
            Ok(r) => r,
            Err(m) if m.to_lowercase().contains("no such table") => continue,
            Err(m) => return Err(m),
        };
        for r in rows.iter().filter(|r| pt_long(r.get("実績ID")) == pid) {
            let cells: Vec<String> = columns.iter().filter_map(|(n, k)| r.0.iter().find(|x| x.0 == *n).map(|x| norm(&x.1, k))).collect();
            out.push(format!("{table}\u{1}{}", cells.join("\u{1}")));
        }
    }
    out.sort();
    Ok(out)
}

fn label(r: &Row) -> String {
    let s = |k: &str| match r.get(k) { Value::Null => String::new(), v => v.py_str() };
    let n = |k: &str| pt_long(r.get(k));
    format!("{} パレット{}×{} 製品{}×{} ロット{} {}", s("登録日時"), n("パレット幅"), n("パレット丈"), n("製品幅"), n("製品丈"), s("LotNo"), s("配置方式"))
}

// ------------------------------------------------------------------ 写し(同じ実績)を探して消す
pub struct CopyGroup {
    pub keep: i64,
    pub copies: Vec<i64>,
    pub label: String,
    pub usage: i64,
}
#[derive(Default)]
pub struct Copies {
    pub total: usize,
    pub groups: Vec<CopyGroup>,
}
impl Copies {
    pub fn drop(&self) -> Vec<i64> {
        let mut v: Vec<i64> = self.groups.iter().flat_map(|g| g.copies.iter().copied()).collect();
        v.sort();
        v
    }
    pub fn describe(&self) -> Vec<String> {
        self.groups.iter().map(|g| format!("{}: 写し {}件(実績ID {} を残す)", g.label, g.copies.len(), g.keep)).collect()
    }
}
type Query<'a> = &'a dyn Fn(&str, &[Value]) -> Result<Vec<Row>, String>;
fn no_table(m: &str) -> bool {
    m.to_lowercase().contains("no such table")
}

/// ヘッダと明細の中身が同じ実績。いちばん小さい番号を残す
pub fn find_copies(query: Query<'_>) -> Result<Copies, String> {
    let rows = match query(&format!("SELECT * FROM {}", q(HEADER)), &[]) {
        Ok(r) => r,
        Err(m) if no_table(&m) => return Ok(Copies::default()),
        Err(m) => return Err(m),
    };
    let mut out = Copies::default();
    let mut groups: Vec<Vec<(i64, i64, &Row)>> = vec![];
    let mut at: HashMap<Vec<String>, usize> = HashMap::new();
    for r in &rows {
        let pid = pt_long(r.get("実績ID"));
        if pid <= 0 {
            continue;
        }
        out.total += 1;
        let n = *at.entry(header_key(r)).or_insert_with(|| {
            groups.push(vec![]);
            groups.len() - 1
        });
        groups[n].push((pid, pt_long(r.get("使用回数")), r));
    }
    for members in groups.iter().filter(|g| g.len() > 1) {
        let mut signs: Vec<(Vec<String>, Vec<&(i64, i64, &Row)>)> = vec![];
        for m in members {
            let sign = details_sign(query, m.0)?;
            match signs.iter_mut().find(|x| x.0 == sign) {
                Some(x) => x.1.push(m),
                None => signs.push((sign, vec![m])),
            }
        }
        for (_, mut same) in signs.into_iter().filter(|x| x.1.len() > 1) {
            same.sort_by_key(|m| m.0);
            out.groups.push(CopyGroup { keep: same[0].0, copies: same[1..].iter().map(|m| m.0).collect(), label: label(same[0].2), usage: same.iter().map(|m| m.1).max().unwrap_or(0) });
        }
    }
    out.groups.sort_by_key(|g| g.keep);
    Ok(out)
}

/// 写しを消す(書き込みの取引の中で)。(表, 消した行数)
pub fn remove_copies(tx: &SourceTransaction<'_>, copies: &Copies) -> Result<Vec<(String, i64)>, String> {
    let (drop, mut removed) = (copies.drop(), vec![]);
    if drop.is_empty() {
        return Ok(removed);
    }
    tx.execute("CREATE TEMP TABLE IF NOT EXISTS __pt_drop (id INTEGER PRIMARY KEY)", &[])?;
    tx.execute("DELETE FROM temp.__pt_drop", &[])?;
    for pid in &drop {
        tx.execute("INSERT OR IGNORE INTO temp.__pt_drop (id) VALUES (?)", &[Value::Int(*pid)])?;
    }
    const WHICH: &str = "WHERE CAST(実績ID AS INTEGER) IN (SELECT id FROM temp.__pt_drop)";
    for (table, _, _) in DETAIL_TABLES {
        match tx.execute(&format!("DELETE FROM {} {WHICH}", q(table)), &[]) {
            Ok(0) => {}
            Ok(n) => removed.push((table.to_string(), n)),
            Err(m) if no_table(&m) => {}
            Err(m) => return Err(m),
        }
    }
    removed.push((HEADER.into(), tx.execute(&format!("DELETE FROM {} {WHICH}", q(HEADER)), &[])?));
    for g in &copies.groups {
        let usage = Value::Int(g.usage);
        tx.execute(&format!("UPDATE {} SET 使用回数 = ? WHERE 実績ID IN (?, ?) AND COALESCE(CAST(使用回数 AS INTEGER), 0) < ?", q(HEADER)), &[usage.clone(), Value::Int(g.keep), Value::Text(g.keep.to_string()), usage])?;
    }
    tx.execute("DROP TABLE IF EXISTS temp.__pt_drop", &[])?;
    Ok(removed)
}
pub fn local_query(conn: &Connection) -> impl Fn(&str, &[Value]) -> Result<Vec<Row>, String> + '_ {
    move |sql, args| select(conn, sql, args, &utf8).map_err(e)
}
/// 手元にある写しの数
pub fn local_copies(conn: &Connection) -> usize {
    find_copies(&local_query(conn)).map_or(0, |c| c.drop().len())
}
/// 「守りが付いているか」の覚えを捨てる(片付けたあとに付け直すため)
pub fn forget_guard() {
    GUARD_CACHE.lock().unwrap_or_else(|x| x.into_inner()).clear();
}

/// 共有(書き込みの鍵の中)で、ヘッダの中身が同じ実績の番号(小さい順)
fn twins(tx: &SourceTransaction<'_>, header: &Row) -> Result<Vec<i64>, String> {
    let when = header.get("登録日時");
    if matches!(when, Value::Null) || strip(&when.py_str()).is_empty() {
        return Ok(vec![]);
    }
    let key = header_key(header);
    let rows = tx.query(&format!("SELECT * FROM {} WHERE 登録日時 = ?", q(HEADER)), &[when.clone()])?;
    let mut ids: Vec<i64> = rows.iter().filter(|r| header_key(r) == key).map(|r| pt_long(r.get("実績ID"))).filter(|i| *i > 0).collect();
    ids.sort();
    Ok(ids)
}

// ------------------------------------------------------------------ 守り(同じ実績は1件だけ)
const GUARD_INDEX: &str = "UX_パレット実績ヘッダ_同じ実績";
const GUARD_WHERE: &str = "登録日時 IS NOT NULL AND 登録日時 <> ''";

fn guard_exprs() -> String {
    key_columns().map(|(n, _)| format!("COALESCE({}, '')", q(n))).collect::<Vec<_>>().join(", ")
}

fn guard_duplicates(source: &SourceConnection) -> sdb::Source<i64> {
    let found = source.query(&format!("SELECT COUNT(*) AS 組 FROM (SELECT 1 FROM {} WHERE {GUARD_WHERE} GROUP BY {} HAVING COUNT(*) > 1)", q(HEADER), guard_exprs()), &[])?;
    Ok(found.first().map(|r| pt_long(r.get("組"))).unwrap_or(0))
}

/// (表がある, 索引がある, 足りない列)
fn look(source: &SourceConnection) -> sdb::Source<(bool, bool, Vec<&'static str>)> {
    if !source.table_names()?.iter().any(|n| n == HEADER) {
        return Ok((false, false, vec![]));
    }
    if source.query(&format!("PRAGMA index_list({})", q(HEADER)), &[])?.iter().any(|r| r.get("name").py_str() == GUARD_INDEX) {
        return Ok((true, true, vec![]));
    }
    let have: Vec<String> = source.query(&format!("PRAGMA table_info({})", q(HEADER)), &[])?.iter().map(|r| r.get("name").py_str()).collect();
    Ok((true, false, key_columns().map(|c| c.0).filter(|n| !have.iter().any(|h| h == n)).collect()))
}

/// 守りが効いているか(読むだけ)。効いていれば Some("")、いなければ理由、実績の表が無ければ None
pub fn guard_state(source: &SourceConnection) -> Option<String> {
    let n = match look(source) {
        Err(m) => return Some(format!("確かめられません({m})")),
        Ok((false, ..)) => return None,
        Ok((_, true, _)) => return Some(String::new()),
        Ok((_, _, lacking)) if !lacking.is_empty() => return Some(format!("{HEADER} に列がありません({})", lacking.join(", "))),
        Ok(_) => match guard_duplicates(source) {
            Ok(n) => n,
            Err(m) => return Some(format!("確かめられません({m})")),
        },
    };
    Some(if n > 0 {
        format!("{HEADER} に同じ実績が {n}組 あるので「同じ実績は1件だけ」を付けられません。「取り込み」の面の「--fix を実行(重複を消す)」で消すと付きます")
    } else {
        format!("{HEADER} に「同じ実績は1件だけ」がまだ付いていません(次に取り込むか送るときに付けます)")
    })
}

static GUARD_CACHE: LazyLock<Mutex<HashMap<String, (FileStamp, bool)>>> = LazyLock::new(Default::default);

/// 共有に「同じ実績は1件だけ」の一意索引を付ける。付いていれば true(付けられなくても送ることは止めない)
pub fn ensure_guard(source: &SourceConnection) -> bool {
    let key = source.path.to_string_lossy().into_owned();
    let stamp = file_stamp(&source.path);
    let keep = |stamp: FileStamp, ok: bool| {
        GUARD_CACHE.lock().unwrap_or_else(|x| x.into_inner()).insert(key.clone(), (stamp, ok));
        ok
    };
    if let Some((s, ok)) = GUARD_CACHE.lock().unwrap_or_else(|x| x.into_inner()).get(&key) {
        if *s == stamp {
            return *ok;
        }
    }
    let kind = "二重登録の防止が効いていない";
    let once_key = format!("実績の守り|{key}");
    match look(source) {
        Err(_) | Ok((false, ..)) => return false,
        Ok((_, true, _)) => return keep(stamp, true),
        Ok((_, _, lacking)) if !lacking.is_empty() => {
            log::once("packaging_tool.pattern_copies", &once_key, kind, &format!("共有の実績に「同じ実績は1件だけ」を付けられません(列がありません: {})", lacking.join(", ")), 86400.0);
            return keep(stamp, false);
        }
        Ok(_) => {}
    }
    if let Err(m) = source.execute(&format!("CREATE UNIQUE INDEX IF NOT EXISTS {} ON {} ({}) WHERE {GUARD_WHERE}", q(GUARD_INDEX), q(HEADER), guard_exprs()), &[]) {
        if sdb::is_lock_error(&m) {
            return false;
        }
        let n = guard_duplicates(source).unwrap_or(0);
        log::once("packaging_tool.pattern_copies", &once_key, kind, &format!("共有の実績に「同じ実績は1件だけ」を付けられません(同じ実績が {n}組 あります。設定の「--fix を実行(重複を消す)」で消すと付きます): {m}"), 86400.0);
        return keep(stamp, false);
    }
    log::info("packaging_tool.pattern_copies", &format!("共有の実績に「同じ実績は1件だけ」を付けました({key})"));
    keep(file_stamp(&source.path), true)
}

// ------------------------------------------------------------------ 送る
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Pushed {
    pub sent: usize,
    pub usage: usize,
    pub deleted: usize,
    pub errors: Vec<String>,
}

fn ensure_source_tables(source: &SourceConnection) -> sdb::Source<()> {
    source.transaction(|tx| {
        let there = tx.query("SELECT name FROM sqlite_master WHERE type='table'", &[])?.iter().any(|r| r.get("name").py_str() == HEADER);
        if there && !tx.query(&format!("PRAGMA table_info({})", q(HEADER)), &[])?.iter().any(|r| r.get("name").py_str() == "送信ID") {
            tx.execute(&format!("ALTER TABLE {} ADD COLUMN 送信ID TEXT", q(HEADER)), &[])?;
        }
        let mut sqls = create_sql(HEADER, HEADER_COLUMNS, true);
        for (t, c, _) in DETAIL_TABLES {
            sqls.extend(create_sql(t, c, false));
        }
        for s in sqls {
            tx.execute(&s, &[])?;
        }
        Ok(())
    })
}

fn rows(conn: &Connection, sql: &str, p: &[Value]) -> Result<Vec<Row>, String> {
    select(conn, sql, p, &utf8).map_err(e)
}

fn run(conn: &Connection, sql: &str, p: &[Value]) -> Result<i64, String> {
    crate::sqlite_toolkit::run(conn, sql, p).map_err(e)
}

fn push_new(conn: &Connection, source: &SourceConnection, new_id: &mut dyn FnMut() -> String, out: &mut Pushed) -> Result<(), String> {
    let h = q(HEADER);
    let path = source.path.to_string_lossy().into_owned();
    for mut header in rows(conn, &format!("SELECT * FROM {h} WHERE 取込元実績ID IS NULL ORDER BY 実績ID"), &[])? {
        let local_id = pt_long(header.get("実績ID"));
        if !header.get("送信ID").truthy() {
            let id = Value::Text(new_id());
            run(conn, &format!("UPDATE {h} SET 送信ID = ? WHERE 実績ID = ?"), &[id.clone(), Value::Int(local_id)])?;
            if let Some(c) = header.0.iter_mut().find(|c| c.0 == "送信ID") {
                c.1 = id;
            }
        }
        let mut details = Vec::new();
        for (t, _, order) in DETAIL_TABLES {
            details.push(rows(conn, &format!("SELECT * FROM {} WHERE 実績ID = ? ORDER BY {order}", q(t)), &[Value::Int(local_id)])?);
        }
        let sign = details_sign(&|s, p| rows(conn, s, p), local_id)?;
        let stopped = |why: &str, to: i64| {
            log::once(NAME, &format!("実績の二重|{path}"), "二重を止めた", &format!("{why}: 手元{local_id} → 取り込み元{to}({})", label(&header)), 3600.0);
        };
        let done = source.transaction(|tx| {
            if let Some(r) = tx.query(&format!("SELECT 実績ID FROM {h} WHERE 送信ID = ?"), &[header.get("送信ID").clone()])?.first() {
                return Ok(pt_long(r.get("実績ID")));
            }
            for pid in twins(tx, &header)? {
                if details_sign(&|s, p| tx.query(s, p), pid)? == sign {
                    stopped("同じ実績が共有にあるので足しませんでした(送り直しを止めた)", pid);
                    return Ok(pid);
                }
            }
            let n = pt_long(tx.query(&format!("SELECT COALESCE(MAX(実績ID), 0) + 1 AS n FROM {h}"), &[])?[0].get("n"));
            let mut values: Vec<(&str, Value)> = vec![("実績ID", Value::Int(n))];
            values.extend(HEADER_COLUMNS.iter().map(|(c, _)| (*c, header.get(c).clone())));
            if let Err(m) = tx.insert(HEADER, &values) {
                if !m.to_lowercase().contains("constraint failed") {
                    return Err(m);
                }
                let twin = *twins(tx, &header)?.first().ok_or(m)?;
                stopped("同じ登録日時・中身の実績が共有にあるので足しませんでした(明細だけ違う)", twin);
                return Ok(twin);
            }
            for ((t, columns, _), list) in DETAIL_TABLES.iter().zip(&details) {
                for r in list {
                    let mut values: Vec<(&str, Value)> = vec![("実績ID", Value::Int(n))];
                    values.extend(columns.iter().map(|(c, _)| (*c, r.get(c).clone())));
                    tx.insert(t, &values)?;
                }
            }
            Ok(n)
        });
        match done {
            Err(m) => {
                log::warn(NAME, &format!("実績を送れませんでした: 実績ID={local_id} {m}"));
                out.errors.push(format!("実績ID {local_id}: {m}"));
            }
            Ok(n) => {
                run(conn, &format!("UPDATE {h} SET 取込元実績ID = ? WHERE 実績ID = ?"), &[Value::Int(n), Value::Int(local_id)])?;
                out.sent += 1;
                log::info(NAME, &format!("実績を取り込み元へ送りました: 手元{local_id} → 取り込み元{n}"));
            }
        }
    }
    Ok(())
}

fn push_usage(conn: &Connection, source: &SourceConnection, now: &str, out: &mut Pushed) -> Result<(), String> {
    let h = q(HEADER);
    for r in rows(conn, &format!("SELECT 実績ID, 取込元実績ID, 使用回数未反映 FROM {h} WHERE 取込元実績ID IS NOT NULL AND COALESCE(使用回数未反映, 0) > 0"), &[])? {
        let (id, add) = (r.get("実績ID").clone(), r.get("使用回数未反映").clone());
        // 先に引く(ほかの書き戻しが同じ分を足さないように)。送れなければ戻す
        if run(conn, &format!("UPDATE {h} SET 使用回数未反映 = 使用回数未反映 - ? WHERE 実績ID = ? AND 使用回数未反映 >= ?"), &[add.clone(), id.clone(), add.clone()])? == 0 {
            continue;
        }
        if let Err(m) = source.execute(&format!("UPDATE {h} SET 使用回数 = COALESCE(使用回数, 0) + ?, 更新日時 = ? WHERE 実績ID = ?"), &[add.clone(), Value::Text(now.into()), r.get("取込元実績ID").clone()]) {
            run(conn, &format!("UPDATE {h} SET 使用回数未反映 = 使用回数未反映 + ? WHERE 実績ID = ?"), &[add, id.clone()])?;
            out.errors.push(format!("実績ID {} の使用回数: {m}", id.py_str()));
            continue;
        }
        out.usage += 1;
    }
    Ok(())
}

fn push_deletes(conn: &Connection, source: &SourceConnection, out: &mut Pushed) -> Result<(), String> {
    let h = q(HEADER);
    for r in rows(conn, &format!("SELECT rowid AS _rid, 取込元実績ID, 送信ID FROM {}", q(DELETED)), &[])? {
        let done = source.transaction(|tx| {
            let mut ids: Vec<Value> = Vec::new();
            if !matches!(r.get("取込元実績ID"), Value::Null) {
                ids.push(r.get("取込元実績ID").clone());
            }
            if r.get("送信ID").truthy() {
                ids.extend(tx.query(&format!("SELECT 実績ID FROM {h} WHERE 送信ID = ?"), &[r.get("送信ID").clone()])?.iter().map(|x| x.get("実績ID").clone()));
            }
            for id in ids {
                for (t, ..) in DETAIL_TABLES {
                    tx.execute(&format!("DELETE FROM {} WHERE 実績ID = ?", q(t)), &[id.clone()])?;
                }
                tx.execute(&format!("DELETE FROM {h} WHERE 実績ID = ?"), &[id])?;
            }
            Ok(())
        });
        match done {
            Err(m) => out.errors.push(format!("実績の削除: {m}")),
            Ok(()) => {
                run(conn, &format!("DELETE FROM {} WHERE rowid = ?", q(DELETED)), &[r.get("_rid").clone()])?;
                out.deleted += 1;
            }
        }
    }
    Ok(())
}

/// 手元の実績(保存・読んだ回数・削除)を共有へ渡す。1件の失敗で全体を止めない
pub fn push(conn: &Connection, source: &SourceConnection, new_id: &mut dyn FnMut() -> String, now: &str) -> Result<Pushed, String> {
    let mut out = Pushed::default();
    if pending(conn).is_empty() {
        return Ok(out);
    }
    let key = format!("実績の送信|{}", source.path.to_string_lossy());
    let what = format!("共有({})への実績の送信", sdb::file_name(&source.path));
    if let Err(m) = ensure_source_tables(source) {
        out.errors.push(format!("実績の表を用意できませんでした: {m}"));
        log::failed(NAME, &key, "送れない", &what, &m);
        return Ok(out);
    }
    ensure_guard(source);
    push_deletes(conn, source, &mut out)?; // 先に消す(消したものに回数を足さない)
    push_new(conn, source, new_id, &mut out)?;
    push_usage(conn, source, now, &mut out)?;
    if out.sent + out.usage + out.deleted > 0 {
        log::info(NAME, &format!("実績を取り込み元へ反映: 追加{} 使用回数{} 削除{}", out.sent, out.usage, out.deleted));
    }
    if out.errors.is_empty() {
        log::ok(NAME, &key);
    } else {
        log::failed(NAME, &key, "送れない", &what, &out.errors.iter().take(3).cloned().collect::<Vec<_>>().join(" / "));
    }
    Ok(out)
}
