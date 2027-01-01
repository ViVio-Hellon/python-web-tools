//! 共有と手元の重複(中身が全部同じ行)を数えて消す(元: `packaging_tool/dedupe.py`)。
//! 消す前に必ず控えを取り、1つの取引で消す。取れなければ何も消さない
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::imports::contents;
use crate::log;
use crate::patterns as pt;
use crate::pynum::Value;
use crate::source_db::{self as sdb, quote_identifier as q, py_suffix, stem_of, SourceConnection};
use crate::sqlite_toolkit::{error_text, run, Row};
use crate::writeback as wb;

const NAME: &str = "packaging_tool.dedupe";
/// 行の番号に付ける名前
pub const ROW: &str = "__行";
/// 中身が同じかを見るときに外す列
const IGNORED: [&str; 6] = ["管理番号", "id", "送信ID", "取込元管理番号", "印未反映", "作成元"];
const CUT: [&str; 2] = ["幅", "丈"];
const COMPACT_MIN_BYTES: i64 = 1024 * 1024;
const KIND: &str = "重複を消した";

pub struct Count {
    pub table: String,
    pub total: usize,
    /// 余分な行(それぞれ最初の1行は残す)
    pub drop: Vec<i64>,
    /// 小数を切り捨てた写し(小数のある元の行を残す)
    pub truncated: Vec<i64>,
    pub groups: Vec<Vec<Row>>,
    pub names: Vec<String>,
    pub error: String,
    pub missing: bool,
}
impl Count {
    fn new(table: &str) -> Count {
        Count { table: table.into(), total: 0, drop: vec![], truncated: vec![], groups: vec![], names: vec![], error: String::new(), missing: false }
    }
    pub fn remove(&self) -> Vec<i64> {
        let mut v = [self.drop.clone(), self.truncated.clone()].concat();
        v.sort();
        v.dedup();
        v
    }
    /// 組の見出し(列の最初の6つ)
    pub fn describe(&self, group: &[Row], width: usize) -> String {
        self.names.iter().take(width).map(|n| format!("{n}={}", show(&group[0], n))).collect::<Vec<_>>().join(" / ")
    }
    pub fn ids(&self, group: &[Row]) -> Vec<String> {
        group.iter().map(|r| {
            let ids: Vec<String> = IGNORED.iter().filter(|n| r.0.iter().any(|x| x.0 == **n)).map(|n| format!("{n}={}", show(r, n))).collect();
            if ids.is_empty() { format!("rowid={}", row_id(r)) } else { ids.join(" ") }
        }).collect()
    }
}
fn show(r: &Row, name: &str) -> String {
    match r.get(name) {
        Value::Null => "None".into(),
        v => v.py_str(),
    }
}
fn row_id(r: &Row) -> i64 {
    match r.get(ROW) {
        Value::Int(i) => *i,
        _ => 0,
    }
}
/// Python の `==` で同じになる印(1 と 1.0 は同じ、文字の "1" は別)
fn mark(v: &Value) -> String {
    match v {
        Value::Null => "n".into(),
        Value::Bool(b) => format!("i{}", *b as i64),
        Value::Int(i) => format!("i{i}"),
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 9e18 => format!("i{}", *f as i64),
        Value::Float(f) => format!("f{}", f.to_bits()),
        v => format!("t{}", v.py_str()),
    }
}

/// 中身が同じ行を組にする。`first` が小さい行を残す
fn group(rows: Vec<Row>, table: &str, shared: bool, first: &dyn Fn(&Row) -> i64) -> Count {
    let mut out = Count::new(table);
    let (mut rows, now) = (rows, crate::sqlite_toolkit::now_db_string());
    rows.sort_by_key(row_id);
    out.total = rows.len();
    let (mut at, mut groups): (HashMap<Vec<String>, usize>, Vec<Vec<Row>>) = Default::default();
    let mut keys: Vec<(i64, Vec<(String, Value)>)> = vec![];
    for r in rows {
        let c = contents(table, &r, shared, &IGNORED, &now);
        if out.names.is_empty() {
            out.names = c.iter().map(|x| x.0.clone()).collect();
        }
        let n = *at.entry(c.iter().map(|x| mark(&x.1)).collect()).or_insert_with(|| {
            groups.push(vec![]);
            groups.len() - 1
        });
        keys.push((row_id(&r), c));
        groups[n].push(r);
    }
    for mut g in groups.into_iter().filter(|g| g.len() > 1) {
        g.sort_by_key(|r| (first(r), row_id(r)));
        out.drop.extend(g[1..].iter().map(row_id));
        out.groups.push(g);
    }
    out.drop.sort();
    if shared {
        out.truncated = truncated(&keys).into_iter().filter(|r| !out.drop.contains(r)).collect();
    }
    out
}

/// 幅・丈の小数を切り捨てた写し(小数のある元の行がほかにあるもの)
fn truncated(keys: &[(i64, Vec<(String, Value)>)]) -> Vec<i64> {
    let sized = |k: &[(String, Value)]| k.iter().filter(|c| CUT.contains(&c.0.as_str())).map(|c| c.1.clone()).collect::<Vec<_>>();
    let cut = |k: &[(String, Value)]| k.iter().map(|(n, v)| match v {
        Value::Float(f) if CUT.contains(&n.as_str()) => mark(&Value::Float(f.trunc())),
        v => mark(v),
    }).collect::<Vec<_>>();
    let part = |v: &Value| matches!(v, Value::Float(f) if f.fract() != 0.0);
    let whole = |v: &Value| matches!(v, Value::Int(_) | Value::Bool(_)) || matches!(v, Value::Float(f) if f.fract() == 0.0);
    if keys.first().is_none_or(|k| sized(&k.1).is_empty()) {
        return vec![];
    }
    let originals: std::collections::HashSet<Vec<String>> = keys.iter().filter(|k| sized(&k.1).iter().any(part)).map(|k| cut(&k.1)).collect();
    let mut v: Vec<i64> = keys.iter().filter(|k| sized(&k.1).iter().all(whole) && originals.contains(&cut(&k.1))).map(|k| k.0).collect();
    v.sort();
    v
}

fn all_rows(table: &str) -> String {
    format!("SELECT rowid AS {ROW}, * FROM {}", q(table))
}
fn tables() -> Vec<&'static str> {
    wb::specs().iter().map(|s| s.sqlite_table).collect()
}
/// 手元の表の重複
pub fn count_local(conn: &Connection, table: &str) -> Result<Count, String> {
    Ok(group(pt::local_query(conn)(&all_rows(table), &[])?, table, false, &row_id))
}
/// 共有の表ごとの重複(読むだけ)
pub fn count_path(path: &Path) -> Vec<Count> {
    tables().into_iter().map(|t| match sdb::read_query(path, &all_rows(t), &[]) {
        Ok(rows) => group(rows, t, true, &row_id),
        Err(m) => {
            let missing = m.to_lowercase().contains("no such table");
            Count { missing, error: if missing { String::new() } else { m }, ..Count::new(t) }
        }
    }).collect()
}
pub fn count_patterns(path: &Path) -> Result<pt::Copies, String> {
    let said = |m: String| format!("実績を読めません: {m}");
    let db = sdb::open_read_only(path).map_err(said)?;
    pt::find_copies(&|sql, args| db.query(sql, args)).map_err(said)
}

/// 隣に控えを取る(`名前.bak-日時.sqlite3`)
pub fn backup(path: &Path) -> Result<PathBuf, String> {
    let name = sdb::file_name(path);
    let copy = path.with_file_name(format!("{}.bak-{}{}", stem_of(&name), chrono::Local::now().format("%Y%m%d%H%M%S"), py_suffix(&name)));
    let e = |x: rusqlite::Error| error_text(&x);
    let src = Connection::open_with_flags(format!("{}?mode=ro", sdb::to_uri(path)), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI).map_err(e)?;
    let mut dst = Connection::open(&copy).map_err(e)?;
    rusqlite::backup::Backup::new(&src, &mut dst).map_err(e)?.run_to_completion(1000, std::time::Duration::from_millis(0), None).map_err(e)?;
    Ok(copy)
}

#[derive(Default)]
pub struct Fixed {
    pub backup: String,
    pub removed: Vec<(String, i64)>,
    pub truncated: Vec<(String, usize)>,
    pub patterns: Vec<String>,
    pub compacted: String,
    pub error: String,
}
impl Fixed {
    pub fn ok(&self) -> bool {
        self.error.is_empty()
    }
    fn put(&mut self, t: &str, n: i64) {
        match self.removed.iter_mut().find(|x| x.0 == t) {
            Some(x) => x.1 = n,
            None => self.removed.push((t.into(), n)),
        }
    }
    pub fn summary(&self) -> String {
        if !self.error.is_empty() {
            return format!("共有の重複を消せませんでした: {}", self.error);
        }
        let total: i64 = self.removed.iter().map(|x| x.1).sum();
        let mut l = if total == 0 { vec!["共有の梱包資材マスタに、重複はありませんでした。".to_string()] } else { vec![format!("共有の梱包資材マスタから、重複を {total}件 消しました(控え: {})。", self.backup)] };
        if total > 0 {
            for (t, n) in self.removed.iter().filter(|x| x.1 != 0) {
                let cut = self.truncated.iter().find(|x| x.0 == *t).map(|x| format!("(うち切り捨ての写し {}件。小数のある元の行を残しました)", x.1)).unwrap_or_default();
                l.push(format!("  {t}: {n}件{cut}"));
            }
            if !self.patterns.is_empty() {
                l.push("  実績の写し(いちばん小さい実績ID を残しました。明細の行数は上の表ごとの数):".into());
                l.extend(self.patterns.iter().map(|x| format!("    {x}")));
            }
        }
        if !self.compacted.is_empty() {
            l.push(self.compacted.clone());
        }
        l.join("\n")
    }
}

/// 消した行の空きが1MB 以上なら詰め直す
fn compact(path: &Path) -> String {
    let size = || std::fs::metadata(path).map(|m| m.len()).map_err(|e| e.to_string());
    let work = || -> Result<Option<(u64, u64)>, String> {
        let before = size()?;
        {
            let src = SourceConnection::open(path)?;
            let one = |sql: &str| -> Result<i64, String> { Ok(src.query(sql, &[])?.first().and_then(|r| r.0.first()).map(|x| pt::pt_long(&x.1)).unwrap_or(0)) };
            if one("PRAGMA freelist_count")? * one("PRAGMA page_size")? < COMPACT_MIN_BYTES {
                return Ok(None);
            }
            src.execute("VACUUM", &[])?;
        }
        Ok(Some((before, size()?)))
    };
    match work() {
        Ok(None) => String::new(),
        Ok(Some((a, b))) => {
            log::once(NAME, &format!("詰め直し|{}", path.display()), KIND, &format!("共有の梱包資材マスタを詰め直しました: {}KB → {}KB({})", a / 1024, b / 1024, path.display()), 0.0);
            format!("共有のファイルを詰め直しました: {:.1}MB → {:.1}MB(消した行の空きを除いた。中身は変わりません)。", a as f64 / 1048576.0, b as f64 / 1048576.0)
        }
        Err(m) => {
            log::warn(NAME, &format!("共有の梱包資材マスタを詰め直せませんでした(次の --fix でもう一度試します): {m}"));
            format!("共有のファイルの詰め直しは見送りました({m})。次に「--fix を実行」を押したときにもう一度試します。")
        }
    }
}

/// 共有の重複を消す。控え → 1つの取引で、数え直しながら消す
pub fn fix_shared(path: &Path) -> Fixed {
    let fail = |m: String| Fixed { error: m, ..Default::default() };
    let counted = count_path(path);
    let copies = match count_patterns(path) {
        Ok(c) => c,
        Err(m) => return fail(m),
    };
    let broken: Vec<String> = counted.iter().filter(|c| !c.error.is_empty()).map(|c| format!("{}: {}", c.table, c.error)).collect();
    if !broken.is_empty() {
        return fail(format!("共有を読めませんでした({})", broken.join(" / ")));
    }
    let mut out = Fixed::default();
    if counted.iter().all(|c| c.remove().is_empty()) && copies.drop().is_empty() {
        out.compacted = compact(path);
        return out;
    }
    match backup(path) {
        Ok(p) => out.backup = p.display().to_string(),
        Err(m) => return fail(format!("控えを取れませんでした({m})。何も消していません")),
    }
    let done = SourceConnection::open(path).and_then(|src| src.transaction(|tx| {
        for t in tables() {
            let Ok(rows) = tx.query(&all_rows(t), &[]) else { continue };
            let c = group(rows, t, true, &row_id);
            let gone = c.remove();
            if gone.is_empty() {
                continue;
            }
            for r in &gone {
                tx.execute(&format!("DELETE FROM {} WHERE rowid = ?", q(t)), &[Value::Int(*r)])?;
            }
            out.put(t, gone.len() as i64);
            if !c.truncated.is_empty() {
                out.truncated.push((t.into(), c.truncated.len()));
            }
        }
        let said = |m: String| format!("実績の写しを消せません: {m}");
        let copies = pt::find_copies(&|sql, args| tx.query(sql, args)).map_err(said)?;
        let gone = pt::remove_copies(tx, &copies).map_err(said)?;
        if !gone.is_empty() {
            out.patterns = copies.describe();
            gone.iter().for_each(|(t, n)| out.put(t, *n));
        }
        Ok(())
    }));
    if let Err(m) = done {
        log::warn(NAME, &format!("共有の重複を消せませんでした: {m}"));
        return Fixed { error: format!("{m}(何も消していません。控え: {})", out.backup), backup: out.backup, ..Default::default() };
    }
    log::once(NAME, &format!("重複を消した|{}", path.display()), KIND, &format!("共有の重複を消しました: {:?}(控え {})", out.removed, out.backup), 0.0);
    out.compacted = compact(path);
    if !out.patterns.is_empty() {
        pt::forget_guard();
        match SourceConnection::open(path) {
            Ok(src) => drop(pt::ensure_guard(&src)),
            Err(m) => log::warn(NAME, &format!("片付けのあと、実績の守りを付けられませんでした(次の取り込みで付けます): {m}")),
        }
    }
    out
}

/// 手元に残っている重複(表, 件数)
pub fn local_duplicates(conn: &Connection) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = tables().into_iter().filter_map(|t| count_local(conn, t).ok()).filter(|c| !c.drop.is_empty()).map(|c| (c.table.clone(), c.drop.len())).collect();
    let copies = pt::local_copies(conn);
    if copies > 0 {
        out.push((pt::HEADER.into(), copies));
    }
    out
}

/// 手元の重複を消す。共有から来た行・送り終わった行を残し、まだの行から消す
pub fn fix_local(conn: &Connection) -> Result<Vec<(String, usize)>, String> {
    let e = |x: rusqlite::Error| error_text(&x);
    wb::ensure_sync_table(conn)?;
    let (query, mut out) = (pt::local_query(conn), vec![]);
    for spec in wb::specs() {
        let t = spec.sqlite_table;
        let Ok(rows) = query(&all_rows(t), &[]) else { continue };
        let done: Vec<i64> = query(&format!("SELECT 行ID FROM [{}] WHERE テーブル名 = ? AND 状態 = ?", wb::SYNC_LOG_TABLE), &[t.into(), wb::SYNC_DONE.into()])?.iter().map(|r| pt::pt_long(r.get("行ID"))).collect();
        let settled = |r: &Row| matches!(r.get(wb::ORIGIN_COLUMN), Value::Text(s) if s == wb::ORIGIN_IMPORTED) || done.contains(&pt::pt_long(r.get(spec.key_column)));
        let c = group(rows, t, false, &|r| !settled(r) as i64);
        if c.drop.is_empty() {
            continue;
        }
        conn.execute_batch("BEGIN").map_err(e)?;
        for r in &c.drop {
            if let Err(x) = run(conn, &format!("DELETE FROM [{t}] WHERE rowid = ?"), &[Value::Int(*r)]) {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e(x));
            }
        }
        conn.execute_batch("COMMIT").map_err(e)?;
        log::info(NAME, &format!("手元の重複を消しました: {t} {}件", c.drop.len()));
        out.push((t.into(), c.drop.len()));
    }
    Ok(out)
}
