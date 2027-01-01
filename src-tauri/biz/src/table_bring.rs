//! 業1 表を持ってくる(元: `packaging_tool/table_bring.py`)。Access か sqlite3 の表を梱包資材マスタへ写す。
//!
//! - **書く前に必ず控えを取る**(`<手元>/backup`)。取れなければ何も変えない
//! - 1つの表は1つのまとまりで書き、**書いた中身を元と照らし合わせてから**確定する。合わなければ戻す
//! - 無い表は「足す」、もうある表は「入れ替える」(列が消えていれば「作り直す」。前の表は別の名前で残す)
//! - このツールが書き込む表は入れ替えない。発注だけは「Access にしか無い行」を足せる
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value as J};

use crate::floor_plan::round;
use crate::import_values::{to_datetime_text, to_real};
use crate::imports::{self, comma, Diag};
use crate::pynum::{repr, strip, Value};
use crate::source_db::{self as sdb, file_name, quote_identifier as q, SourceConnection, SourceTransaction};
use crate::sqlite_toolkit::{now_db_string, Row};
use crate::{access_ace, dedupe, log, master_admin, patterns, writeback as wb};

const NAME: &str = "packaging_tool.table_bring";
const PALLETS: &str = "PalletMaster";
const ORDERS: &str = "資材パレット注文管理";

pub const NO_FILE: &str = "no_file";
pub const NO_DEST: &str = "no_dest";
pub const SAME_FILE: &str = "same_file";
pub const NOTHING: &str = "nothing";
pub const EXISTS: &str = "exists";
pub const WRITE_FAILED: &str = "write_failed";
pub const CONVERT: &str = "convert_failed";
pub const NEED_CONFIRM: &str = "need_confirm";

const REFRESH: &str = "refresh";
const REBUILD: &str = "rebuild";
const APPEND: &str = "append";
/// 同じ発注か見分ける列(管理番号は Access と共有で別々に振られている)
const APPEND_KEYS: [&str; 6] = ["登録日時", "LotNo", "発注コード", "厚", "幅", "丈"];
const APPEND_SKIP: [&str; 2] = ["管理番号", "送信ID"];
const APPEND_DATES: [&str; 3] = ["登録日時", "取り消し日時", "確認日時"];
const STOCK_KEYS: [&str; 3] = ["幅", "丈", "位置"];
const KEEPS: &str = "このツールの受入・払出で入った在庫の行(位置のある行)は残します(Access には届いていないため)";

const ACCESS_SUFFIXES: [&str; 2] = ["accdb", "mdb"];
const CONVERTER_FILES: [&str; 2] = ["engine.py", "writers.py"];
const CONVERT_TIMEOUT: Duration = Duration::from_secs(600);
const UPLOAD_LIMIT: u64 = 1024 * 1024 * 1024;
const SQLITE_INSIDE: &str = "中身は sqlite3";

fn text(t: impl Into<String>) -> Value {
    Value::Text(t.into())
}
fn fold(name: &str) -> String {
    name.to_ascii_lowercase()
}
fn by_fold(names: Vec<String>) -> HashMap<String, String> {
    names.into_iter().map(|n| (fold(&n), n)).collect()
}
fn suffix(path: &Path) -> String {
    sdb::py_suffix(&file_name(path)).trim_start_matches('.').to_lowercase()
}
pub fn is_access(path: &Path) -> bool {
    ACCESS_SUFFIXES.contains(&suffix(path).as_str())
}
/// Access の内部の表(`MSys…`・`f_<32桁>_…`)
fn is_internal(name: &str) -> bool {
    let hex = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
    name.starts_with("MSys") || name.strip_prefix("f_").is_some_and(|r| r.get(..32).is_some_and(hex) && r[32..].starts_with('_'))
}
fn has(list: &[String], name: &str) -> bool {
    list.iter().any(|x| x == name)
}
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}
fn stamp_now() -> String {
    chrono::Local::now().format("%Y%m%d_%H%M%S").to_string()
}
fn int_of(v: &Value) -> i64 {
    match v {
        Value::Int(n) => *n,
        Value::Float(f) => *f as i64,
        Value::Text(t) => t.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

// ------------------------------------------------------------------ 進み具合
#[derive(Default)]
struct Progress {
    active: bool,
    told: bool,
    label: String,
    stage: String,
    pct: i64,
    steps: Vec<String>,
    started: Option<Instant>,
    stage_at: Option<Instant>,
}
type Cached = ((u64, Option<std::time::SystemTime>), PathBuf, String);

/// 持ってくる道具(プロセスに1つ)。同時には1つしか走らせない
#[derive(Default)]
pub struct Tool {
    op: Mutex<()>,
    progress: Mutex<Progress>,
    cache: Mutex<HashMap<String, Cached>>,
    children: Mutex<Vec<Arc<Mutex<Child>>>>,
    how: Converter,
}
/// Access の読み方
#[derive(Default, Clone)]
pub struct Converter {
    /// 同梱の変換ツールのフォルダ
    pub bundled: PathBuf,
    /// 使う Python(試す順)。空なら Python を使わず、cscript → ADODB → ACE で読む
    pub pythons: Vec<Vec<String>>,
}
/// 呼ぶ側が決めるもの
pub struct Env<'a> {
    pub dest: Option<PathBuf>,
    pub dest_why: String,
    pub dest_note: String,
    /// 手元の置き場所
    pub local: &'a Path,
    pub diag: &'a Diag,
    /// 設定で選んだ変換ツールのフォルダ
    pub converter: String,
}
struct Busy<'a>(&'a Tool, #[allow(dead_code)] MutexGuard<'a, ()>);
impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut p = lock(&self.0.progress);
        (p.active, p.pct) = (false, 100);
    }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default, Clone)]
struct Candidate {
    name: String,
    rows: i64,
    columns: Vec<String>,
    exists: bool,
    suspect: i64,
    current: i64,
    refresh_why: String,
    keeps: &'static str,
    added: Vec<String>,
    removed: Vec<String>,
    import_loses: Vec<String>,
    tool: Vec<String>,
    emptied: Vec<(String, i64)>,
    append_rows: usize,
    append_same: usize,
    append_why: String,
    appendable: bool,
}
impl Candidate {
    fn action(&self) -> &'static str {
        match (self.exists, self.removed.is_empty()) {
            (false, _) => "",
            (true, true) => REFRESH,
            (true, false) => REBUILD,
        }
    }
    fn can_refresh(&self) -> bool {
        self.exists && self.refresh_why.is_empty()
    }
    fn can_append(&self) -> bool {
        self.exists && self.appendable && self.append_why.is_empty()
    }
    fn to_json(&self) -> J {
        json!({
            "name": self.name, "rows": self.rows, "columns": self.columns, "exists": self.exists, "suspect": self.suspect, "current_rows": self.current, "refresh_why": self.refresh_why, "can_refresh": self.can_refresh(),
            "keeps": self.keeps, "action": self.action(), "added_columns": self.added, "removed_columns": self.removed, "import_loses": self.import_loses, "tool_columns": self.tool, "can_append": self.can_append(),
            "append_why": self.append_why, "appendable": self.appendable, "append_rows": self.append_rows, "append_same": self.append_same,
            "emptied": self.emptied.iter().map(|(n, r)| json!({"name": n, "rows": r})).collect::<Vec<_>>(),
        })
    }
    fn emptied_text(&self) -> String {
        format!("{}({})", self.name, self.emptied.iter().map(|(c, n)| format!("{c} {n}行")).collect::<Vec<_>>().join("・"))
    }
}
#[derive(Default)]
struct Plan {
    source: String,
    dest: String,
    ok: bool,
    message: String,
    list: Vec<Candidate>,
    dest_note: String,
    converted: String,
    converter: String,
}
impl Plan {
    fn to_json(&self) -> J {
        json!({
            "source": self.source, "dest": self.dest, "dest_note": self.dest_note, "ok": self.ok, "message": self.message, "converted": self.converted, "converter": self.converter,
            "warn": self.list.iter().any(|c| !c.exists && c.suspect > 0), "access": !self.source.is_empty() && is_access(Path::new(&self.source)), "tables": self.list.iter().map(Candidate::to_json).collect::<Vec<_>>(),
        })
    }
}
/// 見られないときの答え(変換ツールのフォルダが違う、など)
pub fn plan_refused(source: &str, message: &str) -> J {
    Plan { source: source.into(), message: message.into(), ..Plan::default() }.to_json()
}

#[derive(Default, Debug)]
pub struct Brought {
    pub ok: bool,
    pub message: String,
    pub reason: &'static str,
    pub brought: Vec<(String, usize)>,
    pub backup: String,
    pub refreshed: Vec<(String, i64, i64)>,
    pub kept_old: Vec<(String, String)>,
    pub appended: Vec<(String, usize, usize)>,
    pub deduped: Vec<(String, i64)>,
}
fn no(message: impl Into<String>, reason: &'static str) -> Brought {
    Brought { message: message.into(), reason, ..Brought::default() }
}

/// 書いたあとの照らし合わせに使う、元の中身
struct Expect {
    table: String,
    columns: Vec<String>,
    rows: Vec<Row>,
    /// 残した在庫の行(照らし合わせから外す)
    kept: HashSet<Vec<String>>,
}

// ------------------------------------------------------------------ 中身の見分け
enum Kind {
    Access,
    Sqlite,
    Other(String),
}
fn sniff(path: &Path) -> Kind {
    let name = file_name(path);
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| {
        let size = f.metadata()?.len();
        f.take(32).read_to_end(&mut head).map(|_| size)
    });
    let size = match read {
        Ok(n) => n,
        Err(e) => return Kind::Other(format!("{name} を開けませんでした({e})。")),
    };
    let magic = head.get(4..19).unwrap_or(b"");
    if head.starts_with(&[0, 1, 0, 0]) && (magic == b"Standard Jet DB" || magic == b"Standard ACE DB") {
        return Kind::Access;
    }
    if head.starts_with(b"SQLite format 3\0") {
        return Kind::Sqlite;
    }
    let at = format!("{name}({} バイト)", comma(size as i64));
    Kind::Other(if size == 0 {
        format!("{at} は空です。書きかけか、コピー・同期に失敗したファイルです。元の Access のファイルを選び直してください。")
    } else if head.iter().all(|b| *b == 0) {
        format!("{at} は頭が 0 ばかりで、Access のファイルとして読めません。壊れているか、コピー・同期の途中です。元の Access のファイルを選び直してください。")
    } else if head.starts_with(b"PK\x03\x04") {
        format!("{at} の中身は Access ではなく zip の形(Excel の .xlsx など)です。")
    } else if head.starts_with(b"\xd0\xcf\x11\xe0") {
        format!("{at} の中身は Access ではなく、Office の別の形(Excel の .xls など)です。")
    } else {
        let hex = head.iter().take(16).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
        format!("{at} の中身は Access のファイルではないようです(頭の16バイト: {hex})。名前だけ .accdb / .mdb に変えたファイルかもしれません。")
    })
}
/// 文字化けの疑い(U+FFFD)がある行の数
fn suspect_rows(path: &Path, table: &str, columns: &[String]) -> i64 {
    if columns.is_empty() {
        return 0;
    }
    let cond = columns.iter().map(|c| format!("instr(CAST({} AS TEXT), char(65533)) > 0", q(c))).collect::<Vec<_>>().join(" OR ");
    sdb::read_query(path, &format!("SELECT COUNT(*) AS n FROM {} WHERE {cond}", q(table)), &[]).ok().and_then(|r| r.first().map(|x| int_of(x.get("n")))).unwrap_or(0)
}

// ------------------------------------------------------------------ もうある表との見比べ
/// このツールが書き込む表と、その理由
fn tool_owned(table: &str) -> Option<&'static str> {
    if master_admin::registries().iter().any(|t| *t == table) {
        Some("このツールの控えの表です")
    } else if master_admin::auto_created().iter().any(|t| *t == table) {
        Some("マスタ管理で直す条件の表です(このツールが作った表)")
    } else if table == crate::access::TABLE {
        Some("マスタ管理で直す表です(書き間違えると誰も入れなくなるため)")
    } else if [patterns::HEADER, "パレット実績選定", "パレット実績配置", "パレット実績カット"].contains(&table) {
        Some("このツールが書き込む表です(パレット実績)")
    } else if wb::specs().iter().any(|s| s.access_table == table) {
        Some("このツールが書き込む表です(発注・受払・使用実績・コメント)")
    } else {
        None
    }
}
fn stock_columns(have: &[String]) -> bool {
    STOCK_KEYS.iter().all(|k| has(have, k))
}
fn compare_columns(found: &mut Candidate, have: &[String], table: &str, dest: &Path) -> Result<(), String> {
    let mine: HashSet<String> = master_admin::added_columns_strict(dest, table)?.into_iter().map(|c| c.0.to_lowercase()).collect();
    let access: HashSet<String> = found.columns.iter().map(|c| c.to_lowercase()).collect();
    found.added = found.columns.iter().filter(|c| !has(have, c)).cloned().collect();
    found.tool = have.iter().filter(|c| mine.contains(&c.to_lowercase()) && !access.contains(&c.to_lowercase())).cloned().collect();
    found.removed = have.iter().filter(|c| !has(&found.columns, c) && !has(&found.tool, c)).cloned().collect();
    let kept = if table == PALLETS && stock_columns(have) { " AND TRIM(COALESCE(位置, '')) = ''" } else { "" };
    for c in &found.tool {
        let sql = format!("SELECT COUNT(*) AS n FROM {} WHERE {c} IS NOT NULL AND TRIM(CAST({c} AS TEXT)) <> ''{kept}", q(table), c = q(c));
        let Ok(rows) = sdb::read_query(dest, &sql, &[]) else { continue };
        let n = rows.first().map_or(0, |r| int_of(r.get("n")));
        if n > 0 {
            found.emptied.push((c.clone(), n));
        }
    }
    let reads: Vec<&str> = imports::data()["tables"][table].as_array().into_iter().flatten().filter_map(|c| c[1].as_str()).collect();
    found.import_loses = found.removed.iter().filter(|c| reads.contains(&c.as_str())).cloned().collect();
    found.refresh_why = if let Some(why) = tool_owned(table) {
        format!("{why}。Access の中身では入れ替えません")
    } else if found.suspect > 0 {
        format!("文字化けの疑いがある行が {}行 あります。Access のドライバ(pyodbc)が使えるPCで読み直してください", found.suspect)
    } else if found.columns.is_empty() {
        "Access の表に列がありません".into()
    } else {
        String::new()
    };
    Ok(())
}

// ------------------------------------------------------------------ 無い行だけ足す
fn key_value(column: &str, v: &Value) -> String {
    if matches!(v, Value::Null) {
        return String::new();
    }
    match column {
        "登録日時" => to_datetime_text(v).unwrap_or_default().replace('T', " ").chars().take(19).collect(),
        "厚" | "幅" | "丈" => to_real(v).map_or(String::new(), |n| format!("{n:.3}")),
        _ => strip(&v.py_str()).to_string(),
    }
}
fn append_key(row: &Row) -> Vec<String> {
    APPEND_KEYS.iter().map(|k| key_value(k, row.get(k))).collect()
}
/// 元にあって先に無い行(同じ行が2つあれば2つまで数える)と、もうあった行の数
fn missing_rows<'a>(src: &'a [Row], dest: &[Row]) -> (Vec<&'a Row>, usize) {
    let mut have: HashMap<Vec<String>, usize> = HashMap::new();
    for r in dest {
        *have.entry(append_key(r)).or_default() += 1;
    }
    let mut missing = Vec::new();
    for r in src {
        match have.get_mut(&append_key(r)) {
            Some(n) if *n > 0 => *n -= 1,
            _ => missing.push(r),
        }
    }
    let same = src.len() - missing.len();
    (missing, same)
}
fn look_append(found: &mut Candidate, src: &Path, dest: &Path, table: &str) -> Result<(), String> {
    found.appendable = true;
    let there = sdb::columns(dest, table, false)?;
    let lacking = |have: &[String]| APPEND_KEYS.iter().filter(|k| !has(have, k)).copied().collect::<Vec<_>>().join(", ");
    let (a, b) = (lacking(&found.columns), lacking(&there));
    found.append_why = if !a.is_empty() {
        format!("同じ行か見分ける列が Access の表にありません: {a}")
    } else if !b.is_empty() {
        format!("同じ行か見分ける列が梱包資材マスタの表にありません: {b}")
    } else if found.suspect > 0 {
        format!("文字化けの疑いがある行が {}行 あります。Access のドライバ(pyodbc)が使えるPCで読み直してください", found.suspect)
    } else {
        let sql = format!("SELECT * FROM {}", q(table));
        let (from, to) = (sdb::read_query(src, &sql, &[])?, sdb::read_query(dest, &sql, &[])?);
        let (missing, same) = missing_rows(&from, &to);
        (found.append_rows, found.append_same) = (missing.len(), same);
        return Ok(());
    };
    Ok(())
}

// ------------------------------------------------------------------ 書いた中身の照らし合わせ
fn stock_key(row: &Row) -> Vec<String> {
    STOCK_KEYS.iter().map(|k| strip(&row.get(k).text_or_empty()).to_string()).collect()
}
fn check_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => (*b as i64).to_string(),
        Value::Int(n) if n.unsigned_abs() <= 1 << 53 => n.to_string(),
        Value::Int(n) => check_value(&Value::Float(*n as f64)),
        Value::Float(f) if f.fract() == 0.0 => format!("{f:.0}").replace("-0", if *f == 0.0 { "0" } else { "-0" }),
        Value::Float(f) => repr(*f),
        Value::Blob(b) => b.iter().map(|x| format!("{x:02x}")).collect(),
        Value::Text(t) => t.clone(),
    }
}
fn row_text(columns: &[&str], values: &[String]) -> String {
    columns.iter().zip(values).take(6).map(|(c, v)| format!("{c}={}", if v.is_empty() { "(空)" } else { v })).collect::<Vec<_>>().join(" ")
}
/// 合わなければその中身。合えば空
fn compare(e: &Expect, actual: &[Row]) -> String {
    let columns: Vec<&str> = e.columns.iter().map(String::as_str).collect();
    // 出た順を保った数え上げ(例に出すのは、いちばん前のもの)
    let count = |rows: &mut dyn Iterator<Item = &Row>| {
        let (mut order, mut n) = (Vec::new(), HashMap::<Vec<String>, usize>::new());
        for r in rows {
            let key: Vec<String> = columns.iter().map(|c| check_value(r.get(c))).collect();
            let slot = n.entry(key.clone()).or_default();
            if *slot == 0 {
                order.push(key);
            }
            *slot += 1;
        }
        (order, n)
    };
    let (want_order, want) = count(&mut e.rows.iter());
    let (got_order, got) = count(&mut actual.iter().filter(|r| e.kept.is_empty() || !e.kept.contains(&stock_key(r))));
    if want == got {
        return String::new();
    }
    let sum = |n: &HashMap<Vec<String>, usize>| comma(n.values().sum::<usize>() as i64);
    let less = |order: &[Vec<String>], a: &HashMap<Vec<String>, usize>, b: &HashMap<Vec<String>, usize>| {
        let over = |k: &Vec<String>| a[k].saturating_sub(b.get(k).copied().unwrap_or(0));
        let total: usize = order.iter().map(over).sum();
        order.iter().find(|k| over(k) > 0).map(|k| (comma(total as i64), row_text(&columns, k)))
    };
    let mut parts = vec![format!("Access {}行 / 書いた表 {}行", sum(&want), sum(&got))];
    if let Some((n, eg)) = less(&want_order, &want, &got) {
        parts.push(format!("Access にあるのに書いた表に無い行 {n}行(例: {eg})"));
    }
    if let Some((n, eg)) = less(&got_order, &got, &want) {
        parts.push(format!("Access に無いのに書いた表にある行 {n}行(例: {eg})"));
    }
    parts.join("、")
}

// ------------------------------------------------------------------ 表の定義・控え
fn create_sql(src: &Path, table: &str) -> Result<(String, Vec<(String, String)>), String> {
    let rows = sdb::read_query(src, "SELECT type, name, sql FROM sqlite_master WHERE tbl_name = ? COLLATE NOCASE AND sql IS NOT NULL", &[text(table)])?;
    let of = |kind: &'static str| rows.iter().filter(move |r| r.get("type").py_str() == kind);
    let create = of("table").next().map(|r| r.get("sql").text_or_empty()).filter(|s| !s.is_empty()).ok_or_else(|| format!("{table} の定義を読めません"))?;
    Ok((create, of("index").map(|r| (r.get("name").py_str(), r.get("sql").py_str())).collect()))
}
fn column_types(path: &Path, table: &str) -> HashMap<String, String> {
    sdb::read_query(path, &format!("PRAGMA table_info({})", q(table)), &[]).unwrap_or_default().iter().map(|r| (r.get("name").py_str(), r.get("type").text_or_empty())).collect()
}
fn count_rows(tx: &SourceTransaction<'_>, table: &str) -> Result<i64, String> {
    Ok(tx.query(&format!("SELECT COUNT(*) AS n FROM {}", q(table)), &[])?.first().map_or(0, |r| int_of(r.get("n"))))
}
fn picked<'a>(row: &Row, columns: &'a [String]) -> Vec<(&'a str, Value)> {
    columns.iter().map(|c| (c.as_str(), row.get(c).clone())).collect()
}
fn backup(dest: &Path, local: &Path, why: &str) -> Result<PathBuf, String> {
    let folder = local.join("backup");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let name = file_name(dest);
    let to = folder.join(format!("{}_{why}_{}{}", sdb::stem_of(&name), stamp_now(), sdb::py_suffix(&name)));
    sdb::copy_file(dest, &to).map_err(|e| e.to_string())?;
    Ok(to)
}

impl Tool {
    pub fn new(how: Converter) -> Tool {
        Tool { how, ..Tool::default() }
    }

    // -------------------------------------------------------------- 進み具合
    pub fn progress(&self) -> J {
        let p = lock(&self.progress);
        if !p.told {
            return json!({"active": false, "steps": []});
        }
        let mut out = json!({"active": p.active, "label": p.label, "stage": p.stage, "pct": p.pct, "steps": p.steps});
        if let (true, Some(a), Some(b)) = (p.active, p.started, p.stage_at) {
            out["elapsed"] = json!(round(a.elapsed().as_secs_f64(), 1));
            out["stage_elapsed"] = json!(round(b.elapsed().as_secs_f64(), 1));
        }
        out
    }
    fn begin(&self, label: &str) -> Busy<'_> {
        let held = lock(&self.op);
        let now = Some(Instant::now());
        *lock(&self.progress) = Progress { active: true, told: true, label: label.into(), stage: "準備しています".into(), pct: 0, steps: vec![], started: now, stage_at: now };
        Busy(self, held)
    }
    fn stage(&self, words: &str, pct: Option<i64>) {
        {
            let mut p = lock(&self.progress);
            if !p.active {
                return;
            }
            if let Some(n) = pct {
                p.pct = n.clamp(0, 99);
            }
            (p.stage, p.stage_at) = (words.into(), Some(Instant::now()));
            p.steps.push(words.into());
        }
        log::info(NAME, &format!("表を持ってくる: {words}"));
    }

    // -------------------------------------------------------------- Access を読む
    fn looks_right(folder: &Path) -> bool {
        CONVERTER_FILES.iter().all(|f| folder.join(f).is_file())
    }
    fn converter(&self, env: &Env) -> Option<PathBuf> {
        let saved = strip(&env.converter).to_string();
        let saved = (!saved.is_empty()).then(|| PathBuf::from(saved));
        saved.into_iter().chain([self.how.bundled.clone()]).find(|f| Self::looks_right(f))
    }
    /// 変換ツールのフォルダとして覚えてよいか(よくなければ理由)
    pub fn converter_problem(folder: &str) -> Option<String> {
        let folder = strip(folder);
        (!folder.is_empty() && !Self::looks_right(Path::new(folder))).then(|| format!("{} は変換ツールのフォルダではないようです({} が見つかりません)。", Path::new(folder).display(), CONVERTER_FILES.join("・")))
    }
    /// 変換の最中か(終わってよいかの判断に使う)
    pub fn converting(&self) -> bool {
        lock(&self.children).iter().any(|c| matches!(lock(c).try_wait(), Ok(None)))
    }
    /// 終わるときに、走っている変換を止める
    pub fn kill_children(&self) -> usize {
        let n = lock(&self.children).iter().filter(|c| matches!(lock(c).try_wait(), Ok(None)) && lock(c).kill().is_ok()).count();
        if n > 0 {
            log::warn(NAME, &format!("終わるので、Access の変換を {n}件 止めました"));
        }
        n
    }
    /// 子を走らせて、(終了コード, 出力, 言い分)
    fn run_child(&self, cmd: &[String], cwd: &Path, tail: &[&str]) -> Result<(Option<i32>, String, String), String> {
        let mut c = Command::new(&cmd[0]);
        c.args(&cmd[1..]).args(tail).current_dir(cwd).env("PYTHONIOENCODING", "utf-8").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        let mut child = c.spawn().map_err(|e| e.to_string())?;
        let read = |from: Option<Box<dyn Read + Send>>| std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut f) = from {
                let _ = f.read_to_end(&mut b);
            }
            strip(&String::from_utf8_lossy(&b)).to_string()
        });
        let out = read(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
        let err = read(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
        let child = Arc::new(Mutex::new(child));
        lock(&self.children).push(child.clone());
        let from = Instant::now();
        let ended = loop {
            match lock(&child).try_wait() {
                Ok(Some(s)) => break Ok(s.code()),
                Ok(None) if from.elapsed() > CONVERT_TIMEOUT => {
                    let _ = lock(&child).kill();
                    let _ = lock(&child).wait();
                    break Err(format!("{}秒たっても終わりませんでした", CONVERT_TIMEOUT.as_secs()));
                }
                Ok(None) => {}
                Err(e) => break Err(e.to_string()),
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        lock(&self.children).retain(|c| !Arc::ptr_eq(c, &child));
        Ok((ended?, out.join().unwrap_or_default(), err.join().unwrap_or_default()))
    }
    fn convert(&self, env: &Env, src: &Path) -> Result<(PathBuf, String), String> {
        let meta = std::fs::metadata(src).map_err(|e| e.to_string())?;
        let (stamp, key) = ((meta.len(), meta.modified().ok()), src.to_string_lossy().into_owned());
        let cached = lock(&self.cache).get(&key).cloned();
        if let Some((_, out, engine)) = cached.as_ref().filter(|c| c.0 == stamp && c.1.is_file()) {
            return Ok((out.clone(), engine.clone()));
        }
        let name = file_name(src);
        self.stage(&format!("Access({name})を sqlite3 に変換しています。大きいファイルは1分ほどかかります"), Some(10));
        if self.how.pythons.is_empty() {
            let out = env.local.join("work").join(format!("表を持ってくる_{}_{}.sqlite3", sdb::stem_of(&name), stamp_now()));
            let engine = self.read_ace(&env.local.join("work"), src, &out).inspect_err(|_| {
                let _ = std::fs::remove_file(&out);
            })?;
            if let Some((_, old, _)) = &cached {
                let _ = std::fs::remove_file(old);
            }
            lock(&self.cache).insert(key, (stamp, out.clone(), engine.clone()));
            log::info(NAME, &format!("Access を変換しました: {} → {} ({engine})", src.display(), out.display()));
            return Ok((out, engine));
        }
        let folder = self.converter(env).ok_or("Access を読む部品(vendor\\accdb_converter)が見つかりません。ツールのフォルダが欠けていないか確かめてください。")?;
        let work = env.local.join("work");
        std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        let out = work.join(format!("表を持ってくる_{}_{}.sqlite3", sdb::stem_of(&name), stamp_now()));
        let libs = self.how.bundled.join("_libs");
        let (mut tried, mut no_engine) = (Vec::new(), false);
        for python in &self.how.pythons {
            let shown = python.join(" ");
            let tail = ["-c", SCRIPT, &folder.to_string_lossy(), &key, &out.to_string_lossy(), &libs.to_string_lossy()];
            let (code, stdout, stderr) = match self.run_child(python, &folder, &tail) {
                Ok(x) => x,
                Err(e) => {
                    tried.push(format!("{shown}: {e}"));
                    continue;
                }
            };
            if code == Some(0) && out.is_file() {
                let engine = stdout.lines().last().and_then(|l| serde_json::from_str::<J>(l).ok()).and_then(|v| v["engine"].as_str().map(String::from)).unwrap_or_default();
                if let Some((_, old, _)) = &cached {
                    let _ = std::fs::remove_file(old);
                }
                lock(&self.cache).insert(key, (stamp, out.clone(), engine.clone()));
                log::info(NAME, &format!("Access を変換しました: {} → {} ({engine})", src.display(), out.display()));
                return Ok((out, engine));
            }
            let lines: Vec<&str> = stderr.lines().map(strip).collect();
            let said: Vec<&str> = lines.iter().copied().filter(|l| l.starts_with("pyodbc:") || l.starts_with("access_parser:")).collect();
            let last = lines.last().map_or_else(|| format!("終了コード {}", code.unwrap_or(-1)), |l| l.to_string());
            tried.push(format!("{shown}: {}", if said.is_empty() { last } else { said.join(" / ") }));
            no_engine = (stderr.contains("ModuleNotFoundError") && said.is_empty()) || lines.iter().any(|l| l.starts_with("access_parser: No module named"));
            if !no_engine && said.is_empty() {
                break;
            }
            if !no_engine {
                let _ = std::fs::remove_file(&out);
                return Err(format!("Access のファイル({name})を読めませんでした。ツールに入っている予備の読み方(access_parser)では読めない作りのファイルです。Access で開けるなら、Access で「データベースの最適化/修復」をしてから選び直すか、Access のドライバ(pyodbc + Microsoft Access Driver)が入ったPCで持ってきてください。詳しく: {}", said.join(" / ")));
            }
        }
        let _ = std::fs::remove_file(&out);
        if no_engine {
            return Err(format!("Access を読む部品が見つかりません。ツールに同梱している予備の部品(vendor\\accdb_converter\\_libs)が欠けていないか確かめてください(PC の Python に pyodbc + Access のドライバ、または access_parser が入っていればそちらでも読めます)。詳しく: {}", tried.join(" / ")));
        }
        Err(format!("Access を変換できませんでした。{}", tried[tried.len().saturating_sub(2)..].join(" / ")))
    }
    /// Access を ACE で読む。返すのは読んだ道具の名前
    pub fn read_ace(&self, work: &Path, src: &Path, out: &Path) -> Result<String, String> {
        std::fs::create_dir_all(work).map_err(|e| e.to_string())?;
        let text = out.with_extension("txt");
        let (mut why, mut missing) = (Vec::new(), true);
        for cmd in access_ace::commands(work, src, &text)? {
            let (code, _, stderr) = match self.run_child(&cmd, work, &[]) {
                Ok(x) => x,
                Err(e) => (None, String::new(), e),
            };
            let got = if code == Some(0) { std::fs::read(&text).map_err(|e| e.to_string()).and_then(|b| access_ace::store(&b, out)) } else { Err(access_ace::said(&stderr)) };
            let _ = std::fs::remove_file(&text);
            match got {
                Ok(engine) => return Ok(format!("Access ({engine})")),
                Err(e) if e.contains(access_ace::NO_ENGINE) => {}
                Err(e) => {
                    missing = false;
                    why.push(e);
                }
            }
        }
        if missing {
            return Err("Access を読む部品(Microsoft ACE OLE DB)が、この PC にありません。Access か「Microsoft Access データベース エンジン」が入った PC で持ってきてください。".into());
        }
        Err(format!("Access のファイル({})を読めませんでした。Access で開けるなら、Access で「データベースの最適化/修復」をしてから選び直してください。詳しく: {}", file_name(src), why.join(" / ")))
    }
    /// 読めるファイル(sqlite3)と、読んだ道具
    fn readable(&self, env: &Env, src: &Path) -> Result<(PathBuf, String), String> {
        match sniff(src) {
            Kind::Access => self.convert(env, src),
            Kind::Sqlite => Ok((src.into(), if is_access(src) { SQLITE_INSIDE.into() } else { String::new() })),
            Kind::Other(why) if is_access(src) => Err(why),
            Kind::Other(_) => Ok((src.into(), String::new())),
        }
    }

    // -------------------------------------------------------------- 落としたファイルを受け取る
    pub fn save_upload(&self, local: &Path, name: &str, body: &[u8], expected: Option<u64>) -> Result<PathBuf, String> {
        let name = name.replace('\\', "/");
        let name = name.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
        let ext = format!(".{}", suffix(Path::new(&name)));
        if !is_access(Path::new(&name)) && !sdb::SUFFIXES.contains(&ext.as_str()) {
            return Err("Access(.accdb / .mdb)か sqlite3(.sqlite3 / .db)のファイルを落としてください。".into());
        }
        let folder = local.join("work").join("表を持ってくる");
        let to = folder.join(&name);
        let put = || -> Result<(), String> {
            std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            if body.len() as u64 > UPLOAD_LIMIT {
                return Err("大きすぎます".into());
            }
            std::fs::File::create(&to).and_then(|mut f| f.write_all(body)).map_err(|e| e.to_string())
        };
        if let Err(e) = put() {
            let _ = std::fs::remove_file(&to);
            return Err(format!("ファイルを受け取れませんでした({e})"));
        }
        let n = body.len() as u64;
        if let Some(want) = expected.filter(|w| *w != n) {
            let _ = std::fs::remove_file(&to);
            log::warn(NAME, &format!("持ってくるファイルが欠けて届きました: {name} ({n} / {want} バイト)"));
            return Err(format!("{name} が欠けて届きました({} / {} バイト)。もう一度落とすか、「参照」でファイルの場所を選んでください。", comma(n as i64), comma(want as i64)));
        }
        lock(&self.cache).remove(&to.to_string_lossy().into_owned());
        log::info(NAME, &format!("持ってくるファイルを受け取りました: {} ({n} バイト)", to.display()));
        Ok(to)
    }

    // -------------------------------------------------------------- 何ができるか
    pub fn plan(&self, env: &Env, source: &str) -> Result<J, String> {
        let _busy = self.begin("Access の中を見る");
        self.look(env, source).map(|p| p.to_json())
    }
    /// 書いたあとの見直し(進み具合は出さない)
    pub fn plan_after(&self, env: &Env, source: &str) -> Result<J, String> {
        let _held = lock(&self.op);
        self.look(env, source).map(|p| p.to_json())
    }
    fn look(&self, env: &Env, source: &str) -> Result<Plan, String> {
        let mut out = Plan { source: strip(source).into(), converter: self.converter(env).map_or(String::new(), |f| f.display().to_string()), ..Plan::default() };
        let said = |mut out: Plan, why: String| {
            out.message = why;
            Ok(out)
        };
        if out.source.is_empty() {
            return said(out, "持ってくるファイルを選んでください。".into());
        }
        let src = PathBuf::from(&out.source);
        if !src.is_file() {
            return said(out, format!("ファイルが見つかりません: {}", src.display()));
        }
        let Some(dest) = env.dest.clone() else { return said(out, env.dest_why.clone()) };
        (out.dest, out.dest_note) = (dest.display().to_string(), env.dest_note.clone());
        if same_file(&src, &dest) {
            return said(out, "選んだのは、いま使っている梱包資材マスタそのものです。Access から変換した別のファイルを選んでください。".into());
        }
        let (from, engine) = match self.readable(env, &src) {
            Ok(x) => x,
            Err(e) => return said(out, e),
        };
        if engine == SQLITE_INSIDE {
            out.converted = "名前は Access ですが中身は sqlite3 だったので、そのまま読みました".into();
        } else if is_access(&src) {
            out.converted = format!("Access を変換して読みました{}", if engine.is_empty() { String::new() } else { format!("(読み取り: {engine})") });
        }
        let names = match sdb::list_tables(&from, false) {
            Ok(n) => n,
            Err(e) => return said(out, format!("ファイルを読めません: {e}")),
        };
        let existing = by_fold(sdb::list_tables(&dest, false)?);
        let (counts, there): (HashMap<String, i64>, HashMap<String, i64>) = (sdb::table_counts(&from).into_iter().collect(), sdb::table_counts(&dest).into_iter().collect());
        let internal = names.iter().filter(|n| is_internal(n)).count();
        for name in names.into_iter().filter(|n| !is_internal(n) && !master_admin::registries().contains(&n.as_str())) {
            let columns = sdb::columns(&from, &name, false)?;
            let here = existing.get(&fold(&name));
            let mut found = Candidate { rows: counts.get(&name).copied().unwrap_or(0).max(0), exists: here.is_some(), suspect: suspect_rows(&from, &name, &columns), columns, name, ..Candidate::default() };
            if let Some(here) = here {
                found.current = there.get(here).copied().unwrap_or(0).max(0);
                compare_columns(&mut found, &sdb::columns(&dest, here, false)?, here, &dest)?;
                found.keeps = if here == PALLETS { KEEPS } else { "" };
                if here == ORDERS {
                    look_append(&mut found, &from, &dest, here)?;
                }
            }
            out.list.push(found);
        }
        out.ok = true;
        let n = |f: &dyn Fn(&&Candidate) -> bool| out.list.iter().filter(f).count();
        let rebuild = n(&|c| c.can_refresh() && c.action() == REBUILD);
        let mut m = format!("{}表のうち、梱包資材マスタに無い表が {} 個、中身を Access の最新に入れ替えられる表が {} 個", out.list.len(), n(&|c| !c.exists), n(&|c| c.can_refresh() && c.action() == REFRESH));
        if rebuild > 0 {
            m += &format!("、列が変わったので作り直す表が {rebuild} 個");
        }
        m += "あります。";
        for c in out.list.iter().filter(|c| c.can_append() && c.append_rows > 0) {
            m += &format!(" {} は、Access にしか無い行 {} 件を足せます(今ある行には触りません)。", c.name, comma(c.append_rows as i64));
        }
        if internal > 0 {
            m += &format!("(Access の内部の表 {internal} 個は出していません)");
        }
        let bad: Vec<String> = out.list.iter().filter(|c| c.suspect > 0).map(|c| format!("{} {}行", c.name, c.suspect)).collect();
        if !bad.is_empty() {
            m += &format!(" ⚠ 文字化けの疑いがある行があります: {}。持ってくる前に Access の中身と見比べてください。", bad.join("、"));
        }
        out.message = m;
        if engine.contains("access_parser") {
            out.converted += " ※ 予備の読み方(access_parser)で読みました。まれに行を読み違えます。Access のドライバ(pyodbc)が使えるPCなら正確です";
        }
        Ok(out)
    }

    /// 元のファイルと書き先を確かめ、(元, 読めるファイル, 書き先, 頼まれた表)
    #[allow(clippy::type_complexity)]
    fn start(&self, env: &Env, source: &str, tables: &[String], ask: &str) -> Result<(PathBuf, PathBuf, PathBuf, Vec<String>), Brought> {
        let original = PathBuf::from(strip(source));
        if !original.is_file() {
            return Err(no(format!("ファイルが見つかりません: {}", if original.as_os_str().is_empty() { ".".into() } else { original.display().to_string() }), NO_FILE));
        }
        let dest = env.dest.clone().ok_or_else(|| no(env.dest_why.clone(), NO_DEST))?;
        if same_file(&original, &dest) {
            return Err(no("選んだのは、いま使っている梱包資材マスタそのものです。", SAME_FILE));
        }
        let mut wanted: Vec<String> = Vec::new();
        for t in tables.iter().filter(|t| !t.is_empty()) {
            if !wanted.contains(t) {
                wanted.push(t.clone());
            }
        }
        if wanted.is_empty() {
            return Err(no(format!("{ask}表を選んでください。"), NOTHING));
        }
        let src = self.readable(env, &original).map_err(|e| no(e, CONVERT))?.0;
        Ok((original, src, dest, wanted))
    }

    // -------------------------------------------------------------- 無い表を足す
    pub fn bring(&self, env: &Env, source: &str, tables: &[String]) -> Result<Brought, String> {
        let _busy = self.begin("表を持ってくる");
        let (original, src, dest, wanted) = match self.start(env, source, tables, "持ってくる") {
            Ok(x) => x,
            Err(b) => return Ok(b),
        };
        let join = |v: Vec<&String>| v.into_iter().cloned().collect::<Vec<_>>().join(", ");
        let internal: Vec<&String> = wanted.iter().filter(|t| is_internal(t)).collect();
        if !internal.is_empty() {
            return Ok(no(format!("Access の内部の表は持ってきません: {}", join(internal)), NOTHING));
        }
        self.stage("表を見比べています", Some(30));
        let available = sdb::list_tables(&src, false)?;
        let missing: Vec<&String> = wanted.iter().filter(|t| !has(&available, t)).collect();
        if !missing.is_empty() {
            return Ok(no(format!("選んだファイルに無い表です: {}", join(missing)), NOTHING));
        }
        let existing = by_fold(sdb::list_tables(&dest, false)?);
        let already: Vec<&String> = wanted.iter().filter(|t| existing.contains_key(&fold(t))).collect();
        if !already.is_empty() {
            return Ok(no(format!("梱包資材マスタにもうある表は持ってきません: {}", join(already)), EXISTS));
        }
        self.stage("書く前の控えを取っています", Some(40));
        let kept = match backup(&dest, env.local, "表を持ってくる前") {
            Ok(p) => p,
            Err(e) => return Ok(no(format!("書く前の控えを取れませんでした({e})。何も変えていません。"), WRITE_FAILED)),
        };
        let d = env.diag;
        d.write(&"=".repeat(70));
        d.write(&format!("■ 表を持ってくる  {} → {}", original.display(), dest.display()));
        if original != src {
            d.write(&format!("  Access を変換して読みました: {}", src.display()));
        }
        d.write(&format!("  書く前の控え: {}", kept.display()));
        let (mut brought, mut failed) = (Vec::new(), Vec::new());
        let dst = SourceConnection::open(&dest)?;
        for (i, table) in wanted.iter().enumerate() {
            self.stage(&format!("{table} を持ってきています({}/{})", i + 1, wanted.len()), Some(50 + (45 * i / wanted.len()) as i64));
            match bring_one(&dst, &src, table, &original) {
                Ok((n, indexes, skipped)) => {
                    let made = indexes - skipped.len();
                    d.write(&format!("  持ってきた: {table} ({}行{})", comma(n as i64), if made > 0 { format!("・索引{made}") } else { String::new() }));
                    if !skipped.is_empty() {
                        d.write(&format!("    同じ名前があるので作らなかった索引: {}", skipped.join(", ")));
                    }
                    log::info(NAME, &format!("表を持ってきました: {table} {n}行 ({} → {})", src.display(), dest.display()));
                    brought.push((table.clone(), n));
                }
                Err(e) => {
                    d.write(&format!("  ✕ 持ってこられませんでした: {table} ── {e}"));
                    log::warn(NAME, &format!("表を持ってこられませんでした: {table}: {e}"));
                    failed.push(format!("{table}({e})"));
                }
            }
        }
        let kept = kept.display().to_string();
        if brought.is_empty() {
            return Ok(Brought { backup: kept, ..no(format!("持ってこられませんでした: {}。梱包資材マスタは変えていません。", failed.join("、")), WRITE_FAILED) });
        }
        let done = brought.iter().map(|(t, n)| format!("{t}({}行)", comma(*n as i64))).collect::<Vec<_>>().join("、");
        let mut message = format!("梱包資材マスタに {done} を足しました。今ある表には触っていません。マスタ管理の一覧に「足」の印で出ていて、そのまま直せます。(書いたファイル: {})", dest.display());
        if !failed.is_empty() {
            message += &format!(" ただし次は持ってこられませんでした: {}", failed.join("、"));
        }
        Ok(Brought { ok: failed.is_empty(), message, reason: if failed.is_empty() { "" } else { WRITE_FAILED }, brought, backup: kept, ..Brought::default() })
    }

    // -------------------------------------------------------------- ある表を Access の最新にする
    /// `follow` は、書いた表を手元へ取り込み直して言葉の続きを返す
    pub fn refresh(&self, env: &Env, source: &str, tables: &[String], empty_ok: bool, guards: &wb::Guards, follow: &dyn Fn(&str) -> String) -> Result<Brought, String> {
        let _busy = self.begin("Access の最新に入れ替える");
        let (original, src, dest, wanted) = match self.start(env, source, tables, "入れ替える") {
            Ok(x) => x,
            Err(b) => return Ok(b),
        };
        self.stage("表を見比べています", Some(20));
        let (available, existing) = (by_fold(sdb::list_tables(&src, false)?), by_fold(sdb::list_tables(&dest, false)?));
        let mut refusals = Vec::new();
        let mut todo: Vec<(&'static str, Candidate)> = Vec::new();
        for table in &wanted {
            if !available.contains_key(&fold(table)) {
                refusals.push(format!("{table}(選んだファイルに無い)"));
                continue;
            }
            let Some(table) = existing.get(&fold(table)) else {
                refusals.push(format!("{table}(梱包資材マスタに無い。「持ってくる」を使ってください)"));
                continue;
            };
            let columns = sdb::columns(&src, table, false)?;
            let mut f = Candidate { name: table.clone(), exists: true, suspect: suspect_rows(&src, table, &columns), columns, ..Candidate::default() };
            compare_columns(&mut f, &sdb::columns(&dest, table, true)?, table, &dest)?;
            let mut action = f.action();
            if table == ORDERS {
                look_append(&mut f, &src, &dest, table)?;
                if !f.append_why.is_empty() {
                    refusals.push(format!("{table}({}。無い行だけ足すこともできません: {})", f.refresh_why, f.append_why));
                }
                action = APPEND;
            } else if !f.refresh_why.is_empty() {
                refusals.push(format!("{table}({})", f.refresh_why));
            }
            if !todo.iter().any(|t| t.1.name == f.name) {
                todo.push((action, f));
            }
        }
        if !refusals.is_empty() {
            return Ok(no(format!("入れ替えられない表があります: {}。何も変えていません。", refusals.join("、")), NOTHING));
        }
        let emptied: Vec<String> = todo.iter().filter(|(a, f)| *a != APPEND && !f.emptied.is_empty()).map(|(_, f)| f.emptied_text()).collect();
        if !emptied.is_empty() && !empty_ok {
            return Ok(no(format!("マスタ管理で足した列の値が空になります: {}。Access に無い列なので、入れ替えると値は残りません(列は残ります)。よければ確かめてからもう一度押してください。何も変えていません。", emptied.join("、")), NEED_CONFIRM));
        }
        self.stage("書く前の控えを取っています", Some(30));
        let kept = match backup(&dest, env.local, if todo.iter().all(|t| t.0 == APPEND) { "無い行を足す前" } else { "中身を入れ替える前" }) {
            Ok(p) => p.display().to_string(),
            Err(e) => return Ok(no(format!("書く前の控えを取れませんでした({e})。何も変えていません。"), WRITE_FAILED)),
        };
        let d = env.diag;
        d.write(&"=".repeat(70));
        d.write(&format!("■ 表を Access の最新にする  {} → {}", original.display(), dest.display()));
        d.write(&format!("  書く前の控え: {kept}"));
        let stamp = stamp_now();
        let mut r = Brought { backup: kept.clone(), ..Brought::default() };
        let (mut failed, mut notes, mut expected) = (Vec::new(), Vec::new(), Vec::new());
        {
            let dst = SourceConnection::open(&dest)?;
            for (i, (action, f)) in todo.iter().enumerate() {
                let table = &f.name;
                let doing = match *action {
                    APPEND => "に無い行を足しています",
                    REBUILD => "を作り直しています",
                    _ => "を入れ替えています",
                };
                self.stage(&format!("{table} {doing}({}/{})", i + 1, todo.len()), Some(35 + (40 * i / todo.len()) as i64));
                if *action == APPEND {
                    match self.append_one(&dst, &src, table) {
                        Ok((added, same)) => {
                            d.write(&format!("  無い行だけ足した: {table} {}行(もうあった {}行には触っていない)", comma(added as i64), comma(same as i64)));
                            log::info(NAME, &format!("Access にしか無い行を足した: {table} {added}行 (もうあった {same}行) ({})", src.display()));
                            r.appended.push((table.clone(), added, same));
                        }
                        Err(e) => {
                            d.write(&format!("  ✕ 足せませんでした: {table} ── {e}"));
                            log::warn(NAME, &format!("Access にしか無い行を足せませんでした: {table}: {e}"));
                            failed.push(format!("{table}({e})"));
                        }
                    }
                    continue;
                }
                let rebuild = *action == REBUILD;
                let verb = if rebuild { "作り直した" } else { "入れ替えた" };
                let got = if rebuild { self.rebuild_one(&dst, &src, table, &stamp, &f.tool) } else { self.refresh_one(&dst, &src, table) };
                match got {
                    Ok(Changed { before, after, notes: mut said, old, expect }) => {
                        if let Some(old) = old {
                            r.kept_old.push((table.clone(), old));
                        }
                        if !f.emptied.is_empty() {
                            said.push(format!("足した列 {} の値は空にしました", f.emptied.iter().map(|e| e.0.as_str()).collect::<Vec<_>>().join("・")));
                        }
                        let note = said.join("、");
                        d.write(&format!("  {verb}: {table} {}行 → {}行{}", comma(before), comma(after), if note.is_empty() { String::new() } else { format!("({note})") }));
                        log::info(NAME, &format!("表を{verb}: {table} {before}→{after}行 ({})", src.display()));
                        if !note.is_empty() {
                            notes.push(format!("{table}: {note}"));
                        }
                        r.refreshed.push((table.clone(), before, after));
                        expected.push(expect);
                    }
                    Err(e) => {
                        d.write(&format!("  ✕ {}ませんでした: {table} ── {e}", if rebuild { "作り直せ" } else { "入れ替えられ" }));
                        log::warn(NAME, &format!("表を Access の最新にできませんでした: {table}: {e}"));
                        failed.push(format!("{table}({e})"));
                    }
                }
            }
        }
        // 読み直して、もう一度照らし合わせる(ほかの端末が同時に書いたことに気付くため)
        let (mut unmatched, mut checked) = (Vec::new(), Vec::new());
        for e in &expected {
            let table = &e.table;
            self.stage(&format!("{table} を読み直して Access と照らし合わせています"), Some(76));
            let why = sdb::read_table(&dest, table).map_or_else(|x| format!("読み直せませんでした: {x}"), |rows| compare(e, &rows));
            if why.is_empty() {
                let n = comma(e.rows.len() as i64);
                d.write(&format!("  ○ 読み直して Access と照らし合わせた: {table} {n}行 すべて同じ"));
                checked.push(format!("{table}({n}行 すべて同じ)"));
            } else {
                d.write(&format!("  ✕ 読み直すと Access と合わない: {table} ── {why}"));
                log::warn(NAME, &format!("表を Access の最新にしたあと、読み直すと合わない: {table}: {why}"));
                unmatched.push(format!("{table}({why})"));
            }
        }
        let mut cleaned = None;
        let mut guard_notes = Vec::new();
        if !r.appended.is_empty() {
            self.stage("共有の重複を確かめています", Some(78));
            let fixed = dedupe::fix_shared(&dest);
            d.write(&format!("  足したあとの重複の片付け: {}", if fixed.ok() { one_line(&fixed.summary()) } else { format!("✕ {}", fixed.error) }));
            guard_notes = make_guards(&dest, guards);
            r.deduped = fixed.removed.clone();
            cleaned = Some(fixed);
        }
        let mut again: Vec<String> = Vec::new();
        for t in r.refreshed.iter().map(|x| &x.0).chain(r.appended.iter().filter(|x| x.1 > 0).map(|x| &x.0)).chain(r.deduped.iter().map(|x| &x.0)) {
            if !again.contains(t) {
                again.push(t.clone());
            }
        }
        let mut followed = Vec::new();
        for (i, t) in again.iter().enumerate() {
            self.stage(&format!("この端末へ取り込み直しています: {t}({}/{}){}", i + 1, again.len(), if t == PALLETS { "。パレットは適合範囲も計算し直します" } else { "" }), Some(82 + (16 * i / again.len()) as i64));
            let said = follow(t);
            let said = said.trim_start_matches('。');
            if !said.is_empty() {
                followed.push(format!("{t}: {said}"));
            }
        }
        if !failed.is_empty() && r.refreshed.is_empty() && r.appended.is_empty() {
            return Ok(Brought { backup: kept, ..no(format!("Access の最新にできませんでした: {}。梱包資材マスタは変えていません。", failed.join("、")), WRITE_FAILED) });
        }
        let mut m = String::new();
        if !r.refreshed.is_empty() {
            let parts: Vec<String> = r.refreshed.iter().map(|(t, b, a)| format!("{t}({}行 → {}行{})", comma(*b), comma(*a), if r.kept_old.iter().any(|k| k.0 == *t) { "・作り直し" } else { "" })).collect();
            m += &format!("Access の最新にしました: {}。", parts.join("、"));
        }
        if !r.appended.is_empty() {
            let parts: Vec<String> = r.appended.iter().map(|(t, n, s)| format!("{t}({}件。もうあった {}件には触っていません)", comma(*n as i64), comma(*s as i64))).collect();
            m += &format!("Access にしか無い行を足しました: {}。", parts.join("、"));
        }
        if let Some(f) = &cleaned {
            m += &if f.ok() { format!(" 続けて共有の重複を確かめました: {}", one_line(&f.summary())) } else { format!(" ただし共有の重複を片付けられませんでした: {}。", f.error) };
        }
        if !guard_notes.is_empty() {
            m += &format!(" 二重登録の防止: {}。", guard_notes.join("、"));
        }
        m += &format!("(書いたファイル: {})", dest.display());
        if !r.kept_old.is_empty() {
            m += &format!(" 作り直す前の表は {} という名前で残しています(要らなければ消してください)。", r.kept_old.iter().map(|k| k.1.as_str()).collect::<Vec<_>>().join("、"));
        }
        if !notes.is_empty() {
            m += &format!(" {}。", notes.join("。"));
        }
        if r.refreshed.iter().any(|x| x.0 == PALLETS) {
            let dupes = master_admin::shared_dupes(&dest);
            if !dupes.is_empty() {
                m += &format!(" PalletMaster に発注コードの重複があります: {}(設定の「マスタ管理」で PalletMaster を開き「発注コードの重複だけ」で全部見られます)。", master_admin::dup_summary(&dupes));
            }
        }
        if !checked.is_empty() {
            m += &format!(" 書いたあと読み直して Access と照らし合わせました: {}。", checked.join("、"));
        }
        if !unmatched.is_empty() {
            m += &format!(" ✕ 書いたあと読み直すと Access と合いません: {}。ほかの端末が同時に書いた可能性があります。もう一度「Access の最新にする」を押してください(書く前の控え: {kept})。", unmatched.join("、"));
        }
        if !followed.is_empty() {
            m += &format!(" {}", followed.join(" / "));
        }
        if !failed.is_empty() {
            m += &format!(" ただし次はできませんでした: {}", failed.join("、"));
        }
        r.ok = failed.is_empty() && unmatched.is_empty();
        (r.reason, r.message) = (if r.ok { "" } else { WRITE_FAILED }, m);
        Ok(r)
    }

    fn append_one(&self, dst: &SourceConnection, src: &Path, table: &str) -> Result<(usize, usize), String> {
        let all = format!("SELECT * FROM {}", q(table));
        let rows = sdb::read_query(src, &all, &[])?;
        dst.transaction(|tx| {
            let info = tx.query(&format!("PRAGMA table_info({})", q(table)), &[])?;
            let have: Vec<String> = info.iter().map(|r| r.get("name").py_str()).collect();
            let there = tx.query(&all, &[])?;
            let (missing, same) = missing_rows(&rows, &there);
            let numbered = info.iter().find(|r| r.get("name").py_str() == "管理番号").is_some_and(|r| !(r.get("pk").truthy() && r.get("type").text_or_empty().to_uppercase() == "INTEGER"));
            let mut top = 0;
            if numbered {
                top = tx.query(&format!("SELECT MAX(CAST(\"管理番号\" AS INTEGER)) AS n FROM {}", q(table)), &[])?.first().map_or(0, |r| int_of(r.get("n")));
            }
            for row in &missing {
                let mut values: Vec<(&str, Value)> = Vec::new();
                for (c, v) in row.0.iter().filter(|(c, _)| has(&have, c) && !APPEND_SKIP.contains(&c.as_str())) {
                    values.push((c, if APPEND_DATES.contains(&c.as_str()) { to_datetime_text(v).map_or(Value::Null, Value::Text) } else { v.clone() }));
                }
                if numbered {
                    top += 1;
                    values.push(("管理番号", Value::Int(top)));
                }
                tx.insert(table, &values)?;
            }
            self.stage(&format!("{table} の書いた中身を Access と照らし合わせています"), None);
            let now = tx.query(&all, &[])?;
            let (left, _) = missing_rows(&rows, &now);
            if let Some(first) = left.first() {
                return Err(format!("足したあとも Access の行が {}行 見つからないので書く前に戻しました(例: {})", comma(left.len() as i64), row_text(&APPEND_KEYS, &append_key(first))));
            }
            Ok((missing.len(), same))
        })
    }
    fn verify(&self, tx: &SourceTransaction<'_>, e: &Expect) -> Result<(), String> {
        self.stage(&format!("{} の書いた中身を Access と照らし合わせています", e.table), None);
        let why = compare(e, &tx.query(&format!("SELECT * FROM {}", q(&e.table)), &[])?);
        if why.is_empty() { Ok(()) } else { Err(format!("書いた中身が Access と合わないので書く前に戻しました({why})")) }
    }
    fn refresh_one(&self, dst: &SourceConnection, src: &Path, table: &str) -> Result<Changed, String> {
        let t = q(table);
        let mut have = sdb::columns(&dst.path, table, true)?;
        let columns = sdb::columns(src, table, true)?;
        let added: Vec<String> = columns.iter().filter(|c| !has(&have, c)).cloned().collect();
        let kinds = column_types(src, table);
        let mut rows = sdb::read_table(src, table)?;
        let mut notes = Vec::new();
        dst.transaction(|tx| {
            let before = count_rows(tx, table)?;
            for c in &added {
                let kind = kinds.get(c).map_or("", String::as_str);
                tx.execute(&format!("ALTER TABLE {t} ADD COLUMN {}{}", q(c), if kind.is_empty() { String::new() } else { format!(" {kind}") }), &[])?;
            }
            if !added.is_empty() {
                notes.push(format!("列 {} を足しました", added.join("・")));
            }
            have.extend(added.iter().cloned());
            let mut kept = HashSet::new();
            if table == PALLETS && stock_columns(&have) {
                kept = stock_rows(tx, table)?.iter().map(stock_key).collect();
                tx.execute(&format!("DELETE FROM {t} WHERE TRIM(COALESCE(位置, '')) = ''"), &[])?;
                rows.retain(|r| !kept.contains(&stock_key(r)));
                if !kept.is_empty() {
                    notes.push(format!("在庫の行 {}行 は残しました", kept.len()));
                }
            } else {
                tx.execute(&format!("DELETE FROM {t}"), &[])?;
            }
            for r in &rows {
                tx.insert(table, &picked(r, &columns))?;
            }
            if table == PALLETS && has(&have, "管理番号") {
                // 残した在庫の行と番号がぶつかったら、在庫のほうを振り直す
                let dup = tx.query(&format!("SELECT rowid AS r FROM {t} WHERE 管理番号 IN ( SELECT 管理番号 FROM {t} GROUP BY 管理番号 HAVING COUNT(*) > 1) AND TRIM(COALESCE(位置, '')) <> ''"), &[])?;
                let top = tx.query(&format!("SELECT COALESCE(MAX(CAST(管理番号 AS INTEGER)), 0) AS n FROM {t}"), &[])?.first().map_or(0, |r| int_of(r.get("n")));
                for (i, r) in dup.iter().enumerate() {
                    tx.execute(&format!("UPDATE {t} SET 管理番号 = ? WHERE rowid = ?"), &[Value::Int(top + i as i64 + 1), r.get("r").clone()])?;
                }
            }
            let expect = Expect { table: table.into(), columns, rows, kept };
            let after = count_rows(tx, table)?;
            self.verify(tx, &expect)?;
            Ok(Changed { before, after, notes, old: None, expect })
        })
    }
    fn rebuild_one(&self, dst: &SourceConnection, src: &Path, table: &str, stamp: &str, keep: &[String]) -> Result<Changed, String> {
        let t = q(table);
        let (create, indexes) = create_sql(src, table)?;
        let (columns, old_columns) = (sdb::columns(src, table, true)?, sdb::columns(&dst.path, table, true)?);
        let mut rows = sdb::read_table(src, table)?;
        let old = format!("{table}_作り直す前_{stamp}");
        let kinds: HashMap<String, String> = if keep.is_empty() { HashMap::new() } else { master_admin::added_columns_strict(&dst.path, table)?.into_iter().collect() };
        let mut notes = Vec::new();
        dst.transaction(|tx| {
            let named = |n: &str| tx.query("SELECT 1 FROM sqlite_master WHERE name = ?", &[text(n)]).map(|r| !r.is_empty());
            if named(&old)? {
                return Err(format!("{old} という表がもうあります"));
            }
            let before = count_rows(tx, table)?;
            let old_indexes: Vec<String> = tx.query("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = ? AND sql IS NOT NULL", &[text(table)])?.iter().map(|r| r.get("name").py_str()).collect();
            tx.execute(&format!("ALTER TABLE {t} RENAME TO {}", q(&old)), &[])?;
            for n in &old_indexes {
                tx.execute(&format!("DROP INDEX {}", q(n)), &[])?;
            }
            tx.execute(&create, &[])?;
            // 元の表の名前が大文字小文字だけ違うときは、今の名前へそろえる
            let made = tx.query("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ? COLLATE NOCASE", &[text(table)])?.first().map_or(String::new(), |r| r.get("name").py_str());
            if made != table {
                let half = q(&format!("{old}_作りかけ"));
                tx.execute(&format!("ALTER TABLE {} RENAME TO {half}", q(&made)), &[])?;
                tx.execute(&format!("ALTER TABLE {half} RENAME TO {t}"), &[])?;
            }
            for c in keep {
                let kind = match kinds.get(c).map_or("text", String::as_str) {
                    "int" => "INTEGER",
                    "real" => "REAL",
                    _ => "TEXT",
                };
                tx.execute(&format!("ALTER TABLE {t} ADD COLUMN {} {kind}", q(c)), &[])?;
            }
            if !keep.is_empty() {
                notes.push(format!("足した列 {} は作り直した表にも足しました", keep.join("・")));
            }
            let (mut stock, mut kept) = (Vec::new(), HashSet::new());
            if table == PALLETS && stock_columns(&old_columns) && stock_columns(&columns) {
                stock = stock_rows(tx, &old)?;
                kept = stock.iter().map(stock_key).collect();
                rows.retain(|r| !kept.contains(&stock_key(r)));
            }
            for r in &rows {
                tx.insert(table, &picked(r, &columns))?;
            }
            if !stock.is_empty() {
                let common: Vec<String> = old_columns.iter().filter(|c| has(&columns, c) || has(keep, c)).cloned().collect();
                let numbered = has(&common, "管理番号");
                let mut used: HashSet<String> = if numbered { tx.query(&format!("SELECT 管理番号 AS n FROM {t}"), &[])?.iter().map(|r| r.get("n").py_str()).collect() } else { HashSet::new() };
                let mut top = used.iter().filter(|n| !n.trim_start_matches('-').is_empty() && n.trim_start_matches('-').bytes().all(|b| b.is_ascii_digit())).filter_map(|n| n.parse::<i64>().ok()).max().unwrap_or(0);
                for r in &stock {
                    let mut values = picked(r, &common);
                    if let Some(v) = values.iter_mut().find(|v| v.0 == "管理番号") {
                        if used.contains(&v.1.py_str()) {
                            top += 1;
                            v.1 = Value::Int(top);
                        }
                        used.insert(v.1.py_str());
                    }
                    tx.insert(table, &values)?;
                }
                notes.push(format!("在庫の行 {}行 は作り直した表へ移しました", stock.len()));
            }
            let mut skipped = Vec::new();
            for (n, sql) in &indexes {
                if named(n)? {
                    skipped.push(n.as_str());
                } else {
                    tx.execute(sql, &[])?;
                }
            }
            if !skipped.is_empty() {
                notes.push(format!("同じ名前があるので作らなかった索引: {}", skipped.join("・")));
            }
            let gone: Vec<&str> = old_indexes.iter().filter(|n| !indexes.iter().any(|i| i.0 == **n)).map(String::as_str).collect();
            if !gone.is_empty() {
                notes.push(format!("Access に無い索引 {} は付けていません", gone.join("・")));
            }
            let expect = Expect { table: table.into(), columns, rows, kept };
            let after = count_rows(tx, table)?;
            self.verify(tx, &expect)?;
            Ok(Changed { before, after, notes, old: Some(old.clone()), expect })
        })
    }
}
struct Changed {
    before: i64,
    after: i64,
    notes: Vec<String>,
    old: Option<String>,
    expect: Expect,
}
fn stock_rows(tx: &SourceTransaction<'_>, table: &str) -> Result<Vec<Row>, String> {
    tx.query(&format!("SELECT * FROM {} WHERE TRIM(COALESCE(位置, '')) <> ''", q(table)), &[])
}
fn one_line(t: &str) -> String {
    t.lines().map(strip).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}
/// 1つの表を足す。(行数, 索引の数, 作らなかった索引)
fn bring_one(dst: &SourceConnection, src: &Path, table: &str, original: &Path) -> Result<(usize, usize, Vec<String>), String> {
    let (create, indexes) = create_sql(src, table)?;
    let rows = sdb::read_table(src, table)?;
    let registry = q(master_admin::registries()[0]);
    dst.transaction(|tx| {
        if !tx.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", &[text(table)])?.is_empty() {
            return Err("ほかの端末が先に作りました".into());
        }
        tx.execute(&create, &[])?;
        for r in &rows {
            tx.insert(table, &r.0.iter().map(|(c, v)| (c.as_str(), v.clone())).collect::<Vec<_>>())?;
        }
        tx.execute(&format!("CREATE TABLE IF NOT EXISTS {registry} (表 TEXT PRIMARY KEY, 足した日時 TEXT, 元のファイル TEXT)"), &[])?;
        tx.execute(&format!("INSERT OR REPLACE INTO {registry} (表, 足した日時, 元のファイル) VALUES (?, ?, ?)"), &[text(table), text(now_db_string()), text(original.display().to_string())])?;
        let mut skipped = Vec::new();
        for (n, sql) in &indexes {
            if tx.query("SELECT 1 FROM sqlite_master WHERE name = ?", &[text(n)])?.is_empty() {
                tx.execute(sql, &[])?;
            } else {
                skipped.push(n.clone());
            }
        }
        Ok((rows.len(), indexes.len(), skipped))
    })
}
fn make_guards(dest: &Path, guards: &wb::Guards) -> Vec<String> {
    let source = match SourceConnection::open(dest) {
        Ok(s) => s,
        Err(e) => return vec![format!("確かめられませんでした({e})")],
    };
    let mut notes = Vec::new();
    for spec in wb::specs().iter().filter(|s| !s.identity_columns.is_empty()) {
        if guards.ensure_identity_index(&source, spec) {
            continue;
        }
        let st = wb::guard_state(&source, spec);
        if st.identity_missing.is_empty() {
            notes.push(format!("{} は用意できませんでした{}", spec.access_table, if st.identity_dupes > 0 { format!("(同じ番号の行が {}組 あります)", st.identity_dupes) } else { "(ほかの端末が書いている最中でした。次に送るときに作り直します)".into() }));
        }
    }
    notes
}
/// 変換ツールを動かす小さなスクリプト(自分の中では動かさない。落ちても巻き込まれないように)
const SCRIPT: &str = "import sys, json\nfolder, src, out, libs = sys.argv[1:5]\nsys.path.insert(0, folder)\nsys.path.append(libs)\nimport engine, writers\ntables, desc = engine.read_source(src)\nwriters.write_sqlite(tables, out)\nprint(json.dumps({'engine': desc, 'tables': len(tables)}, ensure_ascii=False))\n";
