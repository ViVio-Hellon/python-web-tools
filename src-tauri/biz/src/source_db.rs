//! 取り込み元(共有の sqlite3)の読み書き(土2。元: `packaging_tool/source_db.py`)。
//!
//! 決まり(Python と同じ):
//! - 読むときは**まず手元へ写して**読み取り専用で開く。写せなければ URI(読み取り専用)→ 素のパス
//! - **仕掛台帳**(第1・第2パス・LS4LOT)は写せなければ読まない(共有の上で直接開かない。VER4.8.79)
//! - 本体が WAL でないのに隣に `-wal` が残っていれば、写しだけで読む。書く用には開かない
//! - WAL のファイルは共有の上で読み取り専用では開かない(付き添いを残すため)
//! - 文字の入れ方(UTF-8 / CP932)は**ファイル単位**で1つに決める。Access の内部の表と、文字として
//!   入っていない値(BLOB)は数えない
//! - 開けたかどうかは、1文引けたかで決める
//!
//! Python にあって、ここに無いもの: 共有が読めないときに**別のプロセス**で確かめて写す手(`_rescue_copy`)。
//! プロセスごとの不具合の切り分けなので、画面につなぐときに外枠の側で持つ(docs/Rust移行台帳.md)。

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use crate::log;
use crate::pynum::{strip, Value};
use crate::sqlite_util::{error_text, run, select, utf8, Row};

const NAME: &str = "packaging_tool.source_db";
/// 取り込み元の拡張子。この2つだけを探す
pub const SUFFIXES: [&str; 2] = [".sqlite3", ".db"];
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
/// 共有が応答しなかったとき、聞き直すまで待つ秒
pub const NET_RETRY: [Duration; 1] = [Duration::from_millis(500)];

pub type Source<T> = Result<T, String>;

// ------------------------------------------------------------------ エラーの種別
pub fn is_lock_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("locked") || m.contains("busy")
}

/// もう入っている(二重送信の防止が効いた)
pub fn is_duplicate_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("unique constraint") || m.contains("constraint failed")
}

pub fn is_already_exists_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("duplicate column") || m.contains("already exists")
}

pub fn is_missing_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("no such table") || m.contains("no such column")
}

pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Python の `urllib.parse.quote(text, safe="/")`
fn quote(text: &str, safe: &str) -> String {
    let mut out = String::new();
    for b in text.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || "_.-~".contains(c) || safe.contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// sqlite3 の URI。**共有フォルダ(UNC)は authority を空にしてパスとして書く**
pub fn to_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.starts_with("\\\\") || text.starts_with("//") {
        let rest = text.replace('\\', "/");
        return format!("file:////{}", quote(rest.trim_start_matches('/'), "/"));
    }
    if cfg!(windows) {
        // `Path.as_uri()`: C:\a b\x → file:///C:/a%20b/x
        let text = text.replace('\\', "/");
        if let Some((drive, rest)) = text.split_once(':') {
            return format!("file:///{drive}:{}", quote(rest, "/"));
        }
    }
    format!("file://{}", quote(&text, "/"))
}

// ------------------------------------------------------------------ 文字の入れ方
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Cp932,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf-8",
            Encoding::Cp932 => "cp932",
        }
    }
}

const SNIFF_TABLES: usize = 12;
const SNIFF_ROWS: i64 = 200;
const SNIFF_CP932_RATIO: f64 = 0.5;

/// Access が自分のために持っている表(`^(MSys|f_[0-9A-Fa-f]{32}_)`)
fn access_internal(name: &str) -> bool {
    if name.starts_with("MSys") {
        return true;
    }
    let b = name.as_bytes();
    b.len() >= 35 && b.starts_with(b"f_") && b[2..34].iter().all(u8::is_ascii_hexdigit) && b[34] == b'_'
}

fn names(conn: &Connection, sql: &str, column: &str) -> rusqlite::Result<Vec<String>> {
    Ok(select(conn, sql, &[], &utf8)?.iter().map(|r| r.get(column).py_str()).collect())
}

const TABLES_SQL: &str = "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name";

/// このファイルの文字の入れ方。日本語を含む文字の値の過半が UTF-8 として読めなければ CP932
pub fn sniff_encoding(conn: &Connection) -> Encoding {
    let Ok(all) = names(conn, "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", "name") else {
        return Encoding::Utf8;
    };
    let tables: Vec<String> = all.into_iter().filter(|n| !access_internal(n)).take(SNIFF_TABLES).collect();
    let mut plan = Vec::new();
    for table in tables {
        if let Ok(columns) = names(conn, &format!("PRAGMA table_info({})", quote_identifier(&table)), "name") {
            if !columns.is_empty() {
                plan.push((table, columns));
            }
        }
    }
    if plan.is_empty() {
        return Encoding::Utf8;
    }
    let (mut japanese, mut failed) = (0u64, 0u64);
    for (table, columns) in plan {
        let picked: Vec<String> =
            columns.iter().map(|c| format!("{0}, typeof({0})", quote_identifier(c))).collect();
        let sql = format!("SELECT {} FROM {} LIMIT ?", picked.join(", "), quote_identifier(&table));
        // Python は fetchall で全部引いてから数える(途中で落ちた表は1つも数えない)
        let got = (|| -> rusqlite::Result<(u64, u64)> {
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([SNIFF_ROWS])?;
            let mut seen = (0u64, 0u64);
            while let Some(row) = rows.next()? {
                for i in 0..columns.len() {
                    let kind = match row.get_ref(2 * i + 1)? {
                        ValueRef::Text(k) => k.to_vec(),
                        _ => Vec::new(),
                    };
                    if kind != b"text" {
                        continue;
                    }
                    if let ValueRef::Text(b) | ValueRef::Blob(b) = row.get_ref(2 * i)? {
                        if !b.is_ascii() {
                            seen.0 += 1;
                            seen.1 += std::str::from_utf8(b).is_err() as u64;
                        }
                    }
                }
            }
            Ok(seen)
        })();
        if let Ok((j, f)) = got {
            japanese += j;
            failed += f;
        }
    }
    if japanese > 0 && failed as f64 / japanese as f64 > SNIFF_CP932_RATIO {
        log::info(NAME, &format!("取り込み元は CP932 と判断しました(日本語を含む {japanese}件のうち {failed}件がUTF-8として読めません)"));
        Encoding::Cp932
    } else {
        Encoding::Utf8
    }
}

/// どちらでも読めなかったバイト列(黙って潰さないための控え。先頭 64 バイト)
pub static DECODE_FAILURES: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// 決めた入れ方で読む。読めない値だけもう一方を試す。どちらも駄目なら控えに残して置き換える
pub fn decode_text(raw: &[u8], encoding: Encoding) -> String {
    let as_utf8 = || std::str::from_utf8(raw).ok().map(str::to_string);
    let as_cp932 = || crate::cp932::decode(raw, false);
    let read = match encoding {
        Encoding::Utf8 => as_utf8().or_else(as_cp932),
        Encoding::Cp932 => as_cp932().or_else(as_utf8),
    };
    read.unwrap_or_else(|| {
        DECODE_FAILURES.lock().unwrap_or_else(|e| e.into_inner()).push(raw[..raw.len().min(64)].to_vec());
        let hex: String = raw.iter().take(32).map(|b| format!("{b:02x}")).collect();
        log::warn(NAME, &format!("どちらの入れ方でも読めないバイト列があります: {hex}"));
        match encoding {
            Encoding::Utf8 => String::from_utf8_lossy(raw).into_owned(),
            Encoding::Cp932 => crate::cp932::decode(raw, true).unwrap_or_default(),
        }
    })
}

// ------------------------------------------------------------------ ファイルの印
pub const MAGIC: &[u8; 16] = b"SQLite format 3\0";
pub const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

pub fn with_suffix(path: &Path, extra: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(extra);
    s.into()
}

pub fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

fn head(path: &Path, n: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    std::fs::File::open(path)?.take(n as u64).read_to_end(&mut out)?;
    Ok(out)
}

pub fn looks_like_sqlite(path: &Path) -> bool {
    head(path, 16).map(|h| h == MAGIC).unwrap_or(false)
}

/// 書き込みの形(ヘッダの 18 バイト目): 1 = ふつう(rollback)・2 = WAL。sqlite3 でなければ None
pub fn write_version(path: &Path) -> Option<u8> {
    let h = head(path, 20).ok()?;
    (h.len() >= 20 && &h[..16] == MAGIC).then(|| h[18])
}

pub fn is_wal_file(path: &Path) -> bool {
    write_version(path) == Some(2)
}

/// 本体は WAL でないのに、隣に中身のある `-wal` が残っている
pub fn has_stale_wal(path: &Path) -> bool {
    write_version(path) == Some(1) && std::fs::metadata(with_suffix(path, "-wal")).map(|m| m.len() > 0).unwrap_or(false)
}

/// Python の `os.path.abspath`(`..` は文字の上でたたむ)
pub fn abspath(path: &Path) -> PathBuf {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in full.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// `os.path.normcase`
fn normcase(path: &Path) -> String {
    let t = path.to_string_lossy().into_owned();
    if cfg!(windows) { t.replace('/', "\\").to_lowercase() } else { t }
}

// ------------------------------------------------------------------ 仕掛台帳か
/// 仕掛台帳の置き場所と名前(Python は `config` から読む。ここは呼ぶ側が渡す)
#[derive(Debug, Clone, Default)]
pub struct LedgerPlaces {
    pub folders: Vec<PathBuf>,
    /// 拡張子を除いた名前(小文字)
    pub stems: HashSet<String>,
}

static LEDGER: RwLock<Option<LedgerPlaces>> = RwLock::new(None);

pub fn set_ledger_places(places: Option<LedgerPlaces>) {
    *LEDGER.write().unwrap_or_else(|e| e.into_inner()) = places;
}

fn last_part(name: &str) -> &str {
    let name = name.trim_end_matches(['/', std::path::MAIN_SEPARATOR]);
    name.rsplit(['/', std::path::MAIN_SEPARATOR]).next().unwrap_or("")
}

/// Python の `Path.suffix`(先頭の点・終わりの点は拡張子にしない)
pub fn py_suffix(name: &str) -> &str {
    let part = last_part(name);
    match part.rfind('.') {
        Some(i) if i > 0 && i + 1 < part.len() => &part[i..],
        _ => "",
    }
}

/// Python の `Path.stem`
pub fn stem_of(name: &str) -> String {
    let part = last_part(name);
    let suffix = py_suffix(part);
    part[..part.len() - suffix.len()].to_string()
}

/// 仕掛台帳のファイルか。**置き場所と名前の両方**で見る
pub fn is_lot_ledger(resolved: &Path) -> bool {
    let guard = LEDGER.read().unwrap_or_else(|e| e.into_inner());
    let Some(places) = guard.as_ref() else { return false };
    let Some(parent) = resolved.parent() else { return false };
    let here = normcase(&abspath(parent));
    if !places.folders.iter().any(|d| normcase(&abspath(d)) == here) {
        return false;
    }
    places.stems.contains(&stem_of(&file_name(resolved)).to_lowercase())
}

// ------------------------------------------------------------------ 写す
pub const WAY_URI: &str = "URI(読み取り専用)";
pub const WAY_PLAIN: &str = "素のパス";
pub const WAY_COPY: &str = "手元への写し";
pub const COPY_PREFIX: &str = "pkgsrc_";

type Stamp = (u64, i128);

struct Copies {
    dir: Option<PathBuf>,
    known: HashMap<String, (Stamp, PathBuf)>,
}

static COPIES: std::sync::LazyLock<Mutex<Copies>> =
    std::sync::LazyLock::new(|| Mutex::new(Copies { dir: None, known: HashMap::new() }));

fn stamp_of(path: &Path) -> io::Result<Stamp> {
    let m = std::fs::metadata(path)?;
    let ns = m.modified()?.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as i128).unwrap_or(0);
    Ok((m.len(), ns))
}

/// 写しの置き場(このプロセスで1つ)
pub fn copy_dir() -> Option<PathBuf> {
    COPIES.lock().unwrap_or_else(|e| e.into_inner()).dir.clone()
}

fn key_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// 写す(Python の `shutil.copyfile`)。**共有のファイルに `std::fs::copy` を使わない**。Windows では写すあいだ
/// ほかの台の書き込みを締め出し、SQLite がその間に開くと黙って読み取り専用になる(「attempt to write a readonly database」)
pub fn copy_file(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<u64> {
    let mut from = std::fs::File::open(from)?;
    io::copy(&mut from, &mut std::fs::File::create(to)?)
}

/// 手元への写し。同じ目印なら前の写しを使う
fn copy_of(resolved: &Path) -> io::Result<PathBuf> {
    let stamp = stamp_of(resolved)?;
    let key = resolved.to_string_lossy().into_owned();
    let mut copies = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, p)) = copies.known.get(&key) {
        if *s == stamp && p.exists() {
            return Ok(p.clone());
        }
    }
    if copies.dir.is_none() {
        let dir = std::env::temp_dir().join(format!("{COPY_PREFIX}{}_{:x}", std::process::id(), key_hash(&key)));
        std::fs::create_dir_all(&dir)?;
        copies.dir = Some(dir);
    }
    let ext = resolved.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let copy = copies.dir.as_ref().unwrap().join(format!("{:x}{ext}", key_hash(&key)));
    for extra in SIDECARS {
        let _ = std::fs::remove_file(with_suffix(&copy, extra));
    }
    let stamp = if snapshot(resolved, &copy) { stamp } else { raw_copy(resolved, &copy, stamp)? };
    copies.known.insert(key, (stamp, copy.clone()));
    log::info(NAME, &format!("読むために手元へ写しました: {} → {}", resolved.display(), copy.display()));
    Ok(copy)
}

/// 読む鍵を取ってから写す(書いている最中の半端な中身を写さない)。WAL・隣に -wal があれば使わない
fn snapshot(resolved: &Path, copy: &Path) -> bool {
    if is_wal_file(resolved) || with_suffix(resolved, "-wal").exists() {
        return false;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    let Ok(src) = Connection::open_with_flags(format!("{}?mode=ro", to_uri(resolved)), flags) else { return false };
    let done = (|| -> Result<(), String> {
        src.busy_timeout(BUSY_TIMEOUT).map_err(|e| error_text(&e))?;
        src.execute_batch("BEGIN").map_err(|e| error_text(&e))?;
        src.query_row("SELECT COUNT(*) FROM sqlite_master", [], |_| Ok(())).map_err(|e| error_text(&e))?;
        copy_file(resolved, copy).map_err(|e| e.to_string())?;
        src.execute_batch("COMMIT").map_err(|e| error_text(&e))
    })();
    if let Err(e) = done {
        log::debug(NAME, &format!("鍵を取って写せませんでした(ファイルのまま写します): {e}"));
        let _ = std::fs::remove_file(copy);
        return false;
    }
    true
}

/// ファイルのまま写す。写しているあいだに書き換わったら、5回まで写し直す
fn raw_copy(resolved: &Path, copy: &Path, mut stamp: Stamp) -> io::Result<Stamp> {
    let wal = is_wal_file(resolved);
    let extras: &[&str] = if wal { &["-wal"] } else { &["-journal"] };
    if !wal && has_stale_wal(resolved) {
        log::warn(NAME, &format!("{} の隣の古い -wal は写しません(本体は WAL ではありません)", file_name(resolved)));
    }
    let wal_path = with_suffix(resolved, "-wal");
    let wal_stamp = || stamp_of(&wal_path).ok();
    for attempt in 0..5 {
        let before = if wal { wal_stamp() } else { None };
        for extra in extras {
            let side = with_suffix(resolved, extra);
            match std::fs::metadata(&side) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                _ => {}
            }
            copy_file(&side, with_suffix(copy, extra))?;
        }
        copy_file(resolved, copy)?;
        let now = stamp_of(resolved)?;
        if now == stamp && (!wal || wal_stamp() == before) {
            return Ok(stamp);
        }
        stamp = now;
        for extra in SIDECARS {
            let _ = std::fs::remove_file(with_suffix(copy, extra));
        }
        std::thread::sleep(Duration::from_millis(200 * (attempt + 1)));
    }
    log::warn(NAME, &format!("{} は写しているあいだも書き換わり続けました", file_name(resolved)));
    Ok(stamp)
}

/// 前の起動が残した写しを片づける(今の起動の写しは残す)。片づけた数
pub fn sweep_old_copies(keep_hours: f64) -> usize {
    let mine = copy_dir();
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return 0 };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let folder = entry.path();
        if !file_name(&folder).starts_with(COPY_PREFIX) || Some(&folder) == mine.as_ref() || !folder.is_dir() {
            continue;
        }
        let Ok(age) = entry.metadata().and_then(|m| m.modified()).map(|t| now.duration_since(t).unwrap_or_default()) else { continue };
        if age.as_secs_f64() < keep_hours * 3600.0 {
            continue;
        }
        let _ = std::fs::remove_dir_all(&folder);
        if !folder.exists() {
            removed += 1;
        }
    }
    if removed > 0 {
        log::info(NAME, &format!("前の起動が残した取り込み元の写しを {removed} 件片づけました"));
    }
    removed
}

// ------------------------------------------------------------------ 開く
/// 開いた取り込み元と、決めた文字の入れ方
pub struct Reader {
    conn: Connection,
    pub encoding: Encoding,
}

impl Reader {
    fn prepare(conn: Connection) -> rusqlite::Result<Self> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let encoding = sniff_encoding(&conn);
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(Self { conn, encoding })
    }

    pub fn query(&self, sql: &str, params: &[Value]) -> Source<Vec<Row>> {
        select(&self.conn, sql, params, &|b| Some(decode_text(b, self.encoding))).map_err(|e| error_text(&e))
    }

    pub fn table_names(&self) -> Source<Vec<String>> {
        names(&self.conn, TABLES_SQL, "name").map_err(|e| error_text(&e))
    }

    pub fn columns(&self, table: &str) -> Source<Vec<String>> {
        names(&self.conn, &format!("PRAGMA table_info({})", quote_identifier(table)), "name").map_err(|e| error_text(&e))
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

fn try_copy(resolved: &Path) -> Result<Reader, String> {
    if !looks_like_sqlite(resolved) {
        return Err("sqlite3 のファイルではありません".into());
    }
    let copy = copy_of(resolved).map_err(|e| e.to_string())?;
    let conn = Connection::open(&copy).map_err(|e| error_text(&e))?;
    conn.pragma_update(None, "query_only", 1).map_err(|e| error_text(&e))?;
    Reader::prepare(conn).map_err(|e| error_text(&e))
}

fn try_uri(resolved: &Path, read_only: bool) -> Result<Reader, String> {
    if read_only && is_wal_file(resolved) {
        return Err("WAL のファイルは共有の上で読み取り専用では開きません".into());
    }
    let uri = format!("{}{}", to_uri(resolved), if read_only { "?mode=ro" } else { "?mode=rw" });
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_URI;
    let conn = Connection::open_with_flags(uri, flags).map_err(|e| error_text(&e))?;
    Reader::prepare(conn).map_err(|e| error_text(&e))
}

fn try_plain(resolved: &Path, read_only: bool) -> Result<Reader, String> {
    if !read_only {
        match std::fs::metadata(resolved) {
            Ok(m) if m.len() == 0 => return Err("中身の無いファイルには書きません".into()),
            Err(e) => return Err(format!("ファイルがありません: {e}")),
            _ => {}
        }
    }
    let conn = Connection::open(resolved).map_err(|e| error_text(&e))?;
    if !read_only && std::fs::metadata(resolved).map(|m| m.len() == 0).unwrap_or(true) {
        drop(conn);
        if std::fs::metadata(resolved).map(|m| m.len() == 0).unwrap_or(false) {
            let _ = std::fs::remove_file(resolved);
        }
        return Err("開くあいだにファイルが消えました(空のファイルは作りません)".into());
    }
    if read_only {
        conn.pragma_update(None, "query_only", 1).map_err(|e| error_text(&e))?;
    }
    Reader::prepare(conn).map_err(|e| error_text(&e))
}

/// あるか。共有が応答しないときは1度だけ聞き直す。それでも駄目なら理由
fn exists_retrying(path: &Path) -> Result<bool, String> {
    let mut last = String::new();
    for (i, wait) in std::iter::once(Duration::ZERO).chain(NET_RETRY).enumerate() {
        if i > 0 {
            log::info(NAME, &format!("共有が応答しませんでした({last})。{:.0}秒待って聞き直します: {}", wait.as_secs_f64(), path.display()));
            std::thread::sleep(wait);
        }
        match std::fs::metadata(path) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

/// 開く。**開けるまで手を変える**(読むときは写し → URI → 素のパス)。どれで開けたかと試した手を返す
pub fn open(path: &Path, read_only: bool, attempts: &mut Vec<(String, String)>) -> Source<(Reader, &'static str)> {
    if !exists_retrying(path)? {
        return Err(format!("ファイルが見つかりません: {}", path.display()));
    }
    let resolved = abspath(path);
    let ledger = read_only && is_lot_ledger(&resolved);
    let mut copy_only = ledger;
    if has_stale_wal(&resolved) {
        log::warn(NAME, &format!("{} の隣に古い -wal が残っています(本体は WAL ではありません)", path.display()));
        if !read_only {
            let n = file_name(path);
            return Err(format!(
                "{n} の隣に古い {n}-wal が残っています(本体は WAL 形式ではありません)。このまま開くと古い中身が本体に\
                 書き込まれるので開きません。誰も開いていないことを確かめて、{n}-wal と {n}-shm を消してください"));
        }
        copy_only = true;
    }
    let mut ways: Vec<&'static str> = Vec::new();
    if read_only {
        ways.push(WAY_COPY);
    }
    if !copy_only {
        ways.extend([WAY_URI, WAY_PLAIN]);
    }
    for way in ways {
        let tried = match way {
            WAY_COPY => try_copy(&resolved),
            WAY_URI => try_uri(&resolved, read_only),
            _ => try_plain(&resolved, read_only),
        };
        match tried {
            Ok(reader) => {
                attempts.push((way.into(), String::new()));
                let failed: Vec<String> = attempts.iter().filter(|(_, w)| !w.is_empty()).map(|(n, w)| format!("{n}: {w}")).collect();
                if !failed.is_empty() {
                    log::warn(NAME, &format!("{} は {way} で開きました({})", file_name(path), failed.join(" / ")));
                }
                return Ok((reader, way));
            }
            Err(why) => attempts.push((way.into(), why)),
        }
    }
    let reasons: Vec<String> = attempts.iter().filter(|(_, w)| !w.is_empty()).map(|(n, w)| format!("{n}: {w}")).collect();
    let reasons = reasons.join(" / ");
    if copy_only {
        let why = if ledger { "仕掛台帳は" } else { "古い -wal が隣にあるので" };
        return Err(format!("{} を手元へ写せなかったので読みません({why}共有の上で直接読みません): {reasons}", file_name(path)));
    }
    Err(format!("{} を開けませんでした: {reasons}", file_name(path)))
}

pub fn open_read_only(path: &Path) -> Source<Reader> {
    open(path, true, &mut Vec::new()).map(|(r, _)| r)
}

pub fn is_readable(path: &Path) -> bool {
    open_read_only(path).and_then(|r| r.query("SELECT name FROM sqlite_master LIMIT 1", &[])).is_ok()
}

// ------------------------------------------------------------------ 読む
/// 表の一覧。`strict` でなければ、読めないとき空
pub fn list_tables(path: &Path, strict: bool) -> Source<Vec<String>> {
    let got = open_read_only(path).and_then(|r| r.table_names().map_err(|e| format!("{} の表の一覧を読めません: {e}", file_name(path))));
    match got {
        Ok(v) => Ok(v),
        Err(e) if strict => Err(e),
        Err(e) => {
            log::warn(NAME, &format!("テーブル一覧を引けません ({}): {e}", path.display()));
            Ok(Vec::new())
        }
    }
}

pub fn columns(path: &Path, table: &str, strict: bool) -> Source<Vec<String>> {
    let reader = match open_read_only(path) {
        Ok(r) => r,
        Err(e) if strict => return Err(e),
        Err(_) => return Ok(Vec::new()),
    };
    match reader.columns(table) {
        Ok(v) => Ok(v),
        Err(e) if strict => Err(format!("{} の {table} の列を読めません: {e}", file_name(path))),
        Err(_) => Ok(Vec::new()),
    }
}

pub fn read_query(path: &Path, sql: &str, params: &[Value]) -> Source<Vec<Row>> {
    let reader = open_read_only(path)?;
    reader.query(sql, params).map_err(|e| format!("{} を読めませんでした: {e}", file_name(path)))
}

/// 表ごとの行数。数えられない表は -1。開けなければ空
pub fn table_counts(path: &Path) -> Vec<(String, i64)> {
    let Ok(reader) = open_read_only(path) else { return Vec::new() };
    let Ok(tables) = reader.table_names() else { return Vec::new() };
    tables
        .into_iter()
        .map(|t| {
            let n = match reader.query(&format!("SELECT COUNT(*) AS n FROM {}", quote_identifier(&t)), &[]).as_deref() {
                Ok([row]) => match row.get("n") {
                    Value::Int(n) => *n,
                    _ => -1,
                },
                _ => -1,
            };
            (t, n)
        })
        .collect()
}

pub fn read_table(path: &Path, table: &str) -> Source<Vec<Row>> {
    let reader = open_read_only(path)?;
    reader
        .query(&format!("SELECT * FROM {}", quote_identifier(table)), &[])
        .map_err(|e| format!("{} の {table} を読めませんでした: {e}", file_name(path)))
}

/// 開いてみて分かったこと(設定画面に「なぜ開けないか」を出す)
#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub path: String,
    pub exists: bool,
    pub size: u64,
    pub is_sqlite: bool,
    pub opened_by: String,
    pub journal: String,
    pub sidecars: Vec<String>,
    pub tables: Vec<String>,
    pub attempts: Vec<(String, String)>,
    pub encoding: String,
    pub error: String,
}
impl Probe {
    pub fn ok(&self) -> bool {
        !self.opened_by.is_empty()
    }
    /// 通らなかった開き方と理由
    pub fn failures(&self) -> Vec<&(String, String)> {
        self.attempts.iter().filter(|a| !a.1.is_empty()).collect()
    }
    /// いちばん初めの開き方で開けたか
    pub fn normal(&self) -> bool {
        self.ok() && self.failures().is_empty()
    }
}

pub fn probe(path: &Path) -> Probe {
    let mut out = Probe { path: path.to_string_lossy().into_owned(), ..Probe::default() };
    match path.try_exists() {
        Ok(true) => out.exists = true,
        Ok(false) => {
            out.error = "ファイルがありません".into();
            return out;
        }
        Err(e) => {
            out.error = e.to_string();
            return out;
        }
    }
    match std::fs::metadata(path).and_then(|m| Ok((m.len(), head(path, 16)?))) {
        Ok((size, h)) => {
            out.size = size;
            out.is_sqlite = h == MAGIC;
        }
        Err(e) => {
            out.error = e.to_string();
            return out;
        }
    }
    out.sidecars = SIDECARS.iter().filter(|e| with_suffix(path, e).exists()).map(|e| e.trim_start_matches('-').to_string()).collect();
    let mut attempts = Vec::new();
    let opened = open(path, true, &mut attempts);
    out.attempts = attempts;
    match opened {
        Ok((reader, way)) => {
            out.opened_by = way.into();
            match reader.conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0)) {
                Ok(j) => out.journal = j,
                Err(e) => out.error = error_text(&e),
            }
            if let Ok(t) = reader.table_names() {
                out.tables = t;
            }
            out.encoding = sniff_encoding(&reader.conn).name().into();
        }
        Err(e) => out.error = e,
    }
    out
}

// ------------------------------------------------------------------ 書く(書き戻し)
/// 書き戻し用に開いた取り込み元(読み取り専用ではない。写しは使わない)
pub struct SourceConnection {
    pub path: PathBuf,
    db: Reader,
}

fn pairs(values: &[(&str, Value)], sep: &str) -> String {
    values.iter().map(|(k, _)| format!("{} = ?", quote_identifier(k))).collect::<Vec<_>>().join(sep)
}

fn just_values(pairs: &[(&str, Value)]) -> Vec<Value> {
    pairs.iter().map(|(_, v)| v.clone()).collect()
}

fn insert_sql(table: &str, values: &[(&str, Value)]) -> Source<String> {
    if values.is_empty() {
        return Err("入れる値がありません。".into());
    }
    let cols: Vec<String> = values.iter().map(|(k, _)| quote_identifier(k)).collect();
    Ok(format!("INSERT INTO {} ({}) VALUES ({})", quote_identifier(table), cols.join(", "), vec!["?"; values.len()].join(", ")))
}

impl SourceConnection {
    pub fn open(path: &Path) -> Source<Self> {
        let (db, _) = open(path, false, &mut Vec::new())?;
        Ok(Self { path: path.to_path_buf(), db })
    }

    pub fn connection(&self) -> &Connection {
        self.db.connection()
    }

    pub fn query(&self, sql: &str, params: &[Value]) -> Source<Vec<Row>> {
        self.db.query(sql, params)
    }

    pub fn table_names(&self) -> Source<Vec<String>> {
        self.db.query(TABLES_SQL, &[]).map(|rows| rows.iter().map(|r| r.get("name").py_str()).collect())
    }

    /// 1文を実行し、影響のあった行数を返す(行を書く文でなければ -1)
    pub fn execute(&self, sql: &str, params: &[Value]) -> Source<i64> {
        run(&self.db.conn, sql, params).map_err(|e| error_text(&e))
    }

    pub fn insert(&self, table: &str, values: &[(&str, Value)]) -> Source<i64> {
        self.execute(&insert_sql(table, values)?, &just_values(values))
    }

    /// 条件に合う行を書き換える。**条件が空なら断る**(全行の書き換えになる)
    pub fn update(&self, table: &str, values: &[(&str, Value)], cond: &[(&str, Value)]) -> Source<i64> {
        if values.is_empty() {
            return Err("書き換える値がありません。".into());
        }
        if cond.is_empty() {
            return Err("どの行かが決まっていません。".into());
        }
        let sql = format!("UPDATE {} SET {} WHERE {}", quote_identifier(table), pairs(values, ", "), pairs(cond, " AND "));
        self.execute(&sql, &[just_values(values), just_values(cond)].concat())
    }

    pub fn delete(&self, table: &str, cond: &[(&str, Value)]) -> Source<i64> {
        if cond.is_empty() {
            return Err("どの行かが決まっていません。".into());
        }
        let sql = format!("DELETE FROM {} WHERE {}", quote_identifier(table), pairs(cond, " AND "));
        self.execute(&sql, &just_values(cond))
    }

    /// まとめて書く(`BEGIN IMMEDIATE`)。`work` が Err を返したら全部戻す
    pub fn transaction<T>(&self, work: impl FnOnce(&SourceTransaction<'_>) -> Source<T>) -> Source<T> {
        self.db.conn.execute_batch("BEGIN IMMEDIATE").map_err(|e| error_text(&e))?;
        let tx = SourceTransaction { conn: &self.db.conn };
        match work(&tx) {
            Ok(v) => match self.db.conn.execute_batch("COMMIT") {
                Ok(()) => Ok(v),
                Err(e) => {
                    let _ = self.db.conn.execute_batch("ROLLBACK");
                    Err(error_text(&e))
                }
            },
            Err(e) => {
                let _ = self.db.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

pub struct SourceTransaction<'a> {
    conn: &'a Connection,
}

impl SourceTransaction<'_> {
    pub fn query(&self, sql: &str, params: &[Value]) -> Source<Vec<Row>> {
        select(self.conn, sql, params, &|b| Some(decode_text(b, Encoding::Utf8))).map_err(|e| error_text(&e))
    }

    pub fn execute(&self, sql: &str, params: &[Value]) -> Source<i64> {
        run(self.conn, sql, params).map_err(|e| error_text(&e))
    }

    /// 入れて、入った行の番号を返す
    pub fn insert(&self, table: &str, values: &[(&str, Value)]) -> Source<i64> {
        self.execute(&insert_sql(table, values)?, &just_values(values))?;
        Ok(self.conn.last_insert_rowid())
    }
}

// ------------------------------------------------------------------ 探す
/// フォルダの中の名前(小文字 → 本当の名前)。届かなければ None
pub fn listing_of(dir: &Path) -> Option<HashMap<String, String>> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut out = HashMap::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        out.insert(name.to_lowercase(), name);
    }
    Some(out)
}

/// 名前で探す(`.sqlite3` → `.db`。大文字小文字は問わない)
pub fn find(dir: &Path, names_: &[&str]) -> Option<PathBuf> {
    let listing = listing_of(dir)?;
    for name in names_ {
        let stem = stem_of(name);
        for suffix in SUFFIXES {
            if let Some(real) = listing.get(&format!("{stem}{suffix}").to_lowercase()) {
                return Some(dir.join(real));
            }
        }
    }
    None
}

/// 打たれた名前で探す。拡張子まで打たれていれば、まずその名前そのもの
pub fn find_named(dir: &Path, name: &str) -> Option<PathBuf> {
    let name = strip(name);
    if name.is_empty() {
        return None;
    }
    if !py_suffix(name).is_empty() {
        let candidate = dir.join(name);
        match std::fs::metadata(&candidate) {
            Ok(m) if m.is_file() => return Some(candidate),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound || e.kind() == io::ErrorKind::NotADirectory => {}
            Err(_) => return None,
        }
    }
    find(dir, &[name])
}

/// フォルダにある取り込み元らしいファイル(設定画面に出す)。名前の順
pub fn list_source_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = file_name(p);
            // pathlib の glob は点で始まる名前も拾う
            SUFFIXES.iter().any(|s| if cfg!(windows) { name.to_lowercase().ends_with(s) } else { name.ends_with(s) })
        })
        .collect();
    found.sort();
    found.dedup();
    found
}
