//! ログ・エラーの記録(土4。元: `packaging_tool/log_names.py`・`logging_utils.py`・`trace_log.py`・`user_log.py`)。
//!
//! 決まり(Python と同じ):
//! - 置き場所 `<出力パス>\packagingtool\`、名前は `packagingtool_<PC>_YYYYMMDD.log`・
//!   `packagingtool_エラー記録_<PC>_YYYYMM.jsonl`・`packagingtool_取り込み診断_<PC>_YYYYMMDD.log`(PC名は必ず入れる)
//! - 1行の形 `YYYY/MM/DD HH:MM:SS | <どこ> | <重さ> | [操作番号] <エラー番号> 文`
//! - エラーの番号 `EYYMMDD-HHMMSS-<16進>`(同じ秒に256を超えたら4桁)
//! - エラー記録は1件1行の JSON(Python の json.dumps と同じ書き方)
//! - 古いログは自分の端末のものだけ消す(動作ログ 90日・エラー記録 24か月)
//!
//! どこへ書くかを決める部分(出力先の設定・書けないときに既定へ戻す)は呼ぶ側が `Places` で渡す。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{Datelike, NaiveDate, NaiveDateTime};
use serde_json::{json, Map, Value as J};

use crate::pyjson;

pub const TOOL_ID: &str = "packagingtool";
pub const KIND_ERROR: &str = "エラー記録";
pub const KIND_DIAG: &str = "取り込み診断";
pub const LEGACY_TOOL: &str = "packaging_tool";
pub const DATE_FORMAT: &str = "%Y/%m/%d %H:%M:%S";
pub const RECENT_LINES: usize = 40;
pub const KEEP_DAYS: i64 = 90;
pub const KEEP_ERROR_MONTHS: i64 = 24;
pub const LIST_LIMIT: usize = 200;
pub const OP_LINES_LIMIT: usize = 400;

// ------------------------------------------------------------------ 名前
/// ファイル名・フォルダ名に使えない字を置き換える。空なら「この端末」
pub fn safe(name: &str) -> String {
    let t: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let t = crate::pynum::strip(&t);
    if t.is_empty() { "この端末".into() } else { t.to_string() }
}

pub fn day_log(day: NaiveDate, pc: &str) -> String {
    format!("{TOOL_ID}_{pc}_{}.log", day.format("%Y%m%d"))
}
pub fn error_log(when: NaiveDateTime, pc: &str) -> String {
    format!("{TOOL_ID}_{KIND_ERROR}_{pc}_{}.jsonl", when.format("%Y%m"))
}
pub fn diag_log(day: NaiveDate, pc: &str) -> String {
    format!("{TOOL_ID}_{KIND_DIAG}_{pc}_{}.log", day.format("%Y%m%d"))
}
pub fn old_day_log(day: NaiveDate) -> String {
    format!("{LEGACY_TOOL}_{}.log", day.format("%Y%m%d"))
}

/// 数字だけ n 文字(Python の `\d` は全角などの数字も読む)
fn digits(s: &str, n: usize) -> bool {
    s.chars().count() == n && s.chars().all(|c| crate::pynum::digit(c).is_some())
}

/// 名前の種類。(PC名, 日付または年月)
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pattern {
    Day,
    Diag,
    Error,
}

/// 新しい名前の決まりに合えば (PC, 日付・年月)
pub fn match_new(kind: Pattern, name: &str) -> Option<(String, String)> {
    let (head, tail, n) = match kind {
        Pattern::Day => (format!("{TOOL_ID}_"), ".log", 8),
        Pattern::Diag => (format!("{TOOL_ID}_{KIND_DIAG}_"), ".log", 8),
        Pattern::Error => (format!("{TOOL_ID}_{KIND_ERROR}_"), ".jsonl", 6),
    };
    let body = name.strip_prefix(&head)?.strip_suffix(tail)?;
    if kind == Pattern::Day && (body.starts_with(&format!("{KIND_DIAG}_")) || body.starts_with(&format!("{KIND_ERROR}_"))) {
        return None;
    }
    let (pc, d) = body.rsplit_once('_')?;
    (!pc.is_empty() && digits(d, n)).then(|| (pc.to_string(), d.to_string()))
}

/// 前の名前の決まりに合えば日付・年月
pub fn match_old(kind: Pattern, name: &str) -> Option<String> {
    let strip_legacy = |s: &str| -> String { s.strip_prefix(&format!("{LEGACY_TOOL}_")).unwrap_or(s).to_string() };
    let (body, n) = match kind {
        Pattern::Day => (name.strip_prefix(&format!("{LEGACY_TOOL}_"))?.strip_suffix(".log")?.to_string(), 8),
        Pattern::Diag => (strip_legacy(name).strip_prefix(&format!("{KIND_DIAG}_"))?.strip_suffix(".log")?.to_string(), 8),
        Pattern::Error => (strip_legacy(name).strip_prefix(&format!("{KIND_ERROR}_"))?.strip_suffix(".jsonl")?.to_string(), 6),
    };
    digits(&body, n).then_some(body)
}

// ------------------------------------------------------------------ 1行の形
/// 1行。`op_id` は操作の番号(無ければ空)、`ref_` はエラーの番号(無ければ空)
pub fn format_line(at: NaiveDateTime, name: &str, level: &str, op_id: &str, ref_: &str, message: &str) -> String {
    let mut head = if op_id.is_empty() { String::new() } else { format!("[{op_id}] ") };
    if !ref_.is_empty() {
        head += &format!("<{ref_}> ");
    }
    format!("{} | {name} | {level} | {head}{message}", at.format(DATE_FORMAT))
}

/// エラーの番号を配る(同じ秒の中で重ならない)。`pick(幅)` は 16進の字を `幅`バイトぶん返す
pub struct RefMaker {
    used: Mutex<VecDeque<(String, HashSet<String>)>>,
}

impl Default for RefMaker {
    fn default() -> Self {
        Self { used: Mutex::new(VecDeque::new()) }
    }
}

const REFS_KEEP: usize = 8;

impl RefMaker {
    pub fn make(&self, now: NaiveDateTime, pick: &mut dyn FnMut(usize) -> String) -> String {
        let stamp = format!("E{}", now.format("%y%m%d-%H%M%S"));
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        let pos = used.iter().position(|(s, _)| *s == stamp);
        let mut slot = match pos {
            Some(i) => used.remove(i).unwrap(),
            None => (stamp.clone(), HashSet::new()),
        };
        let width = if slot.1.len() < 256 { 1 } else { 2 };
        let mut suffix = pick(width);
        while slot.1.contains(&suffix) {
            suffix = pick(width);
        }
        slot.1.insert(suffix.clone());
        used.push_back(slot);
        while used.len() > REFS_KEEP {
            used.pop_front();
        }
        format!("{stamp}-{suffix}")
    }
}

/// 直前の行(エラー記録に添える)
pub struct Recent {
    lines: Mutex<VecDeque<String>>,
}

impl Default for Recent {
    fn default() -> Self {
        Self { lines: Mutex::new(VecDeque::new()) }
    }
}

impl Recent {
    pub fn push(&self, line: &str) {
        let mut l = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        l.push_back(line.split('\n').next().unwrap_or("").to_string());
        while l.len() > RECENT_LINES * 2 {
            l.pop_front();
        }
    }
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

/// エラー記録の1件(`_ErrorRecordHandler.emit` の entry)。`who` は pc・login・version
#[allow(clippy::too_many_arguments)]
pub fn error_entry(ref_: &str, at: NaiveDateTime, level: &str, kind: &str, error: bool, where_: &str, message: &str, detail: &str,
                   operation: &J, recent: &[String], who: &[(String, String)]) -> String {
    let kind = if !kind.is_empty() { kind } else if error { "エラー" } else { "注意" };
    let mut kept: Vec<&String> = recent.iter().filter(|l| !l.contains(ref_)).collect();
    if kept.len() > RECENT_LINES {
        kept = kept.split_off(kept.len() - RECENT_LINES);
    }
    let mut m = Map::new();
    m.insert("ref".into(), json!(ref_));
    m.insert("at".into(), json!(at.format(DATE_FORMAT).to_string()));
    m.insert("level".into(), json!(level));
    m.insert("kind".into(), json!(kind));
    m.insert("where".into(), json!(where_));
    m.insert("message".into(), json!(message));
    m.insert("detail".into(), json!(detail));
    m.insert("operation".into(), operation.clone());
    m.insert("recent".into(), json!(kept));
    for (k, v) in who {
        m.insert(k.clone(), json!(v));
    }
    pyjson::dumps(&J::Object(m))
}

// ------------------------------------------------------------------ どこを見るか(trace_log.sources)
/// ログの置き場所(Python は config から読む)
#[derive(Debug, Clone)]
pub struct Places {
    /// いま書いているフォルダ(`config.log_dir()`)
    pub current: PathBuf,
    /// 既定(`config.LOG_DIR`。手元の logs\packagingtool)
    pub default: PathBuf,
    /// 出力先を設定して、そこへ書いているか(`config._active_log_dir` がある)
    pub shared: bool,
    /// 設定した出力パス(`_configured_base`)
    pub configured_base: Option<PathBuf>,
    pub pc: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub folder: PathBuf,
    pub new: bool,
    pub pc: String,
}

pub fn sources(p: &Places, everyone: bool) -> Vec<Source> {
    let me = p.pc.clone();
    let mut found = vec![Source { folder: p.current.clone(), new: true, pc: if everyone && p.shared { String::new() } else { me.clone() } }];
    if p.current != p.default {
        found.push(Source { folder: p.default.clone(), new: true, pc: me.clone() });
    }
    found.push(Source { folder: p.default.parent().map(Path::to_path_buf).unwrap_or_default(), new: false, pc: me.clone() });
    if let Some(base) = &p.configured_base {
        found.push(Source { folder: base.join(&me), new: false, pc: me.clone() });
        let legacy = base.join(LEGACY_TOOL);
        found.push(Source { folder: legacy.join(&me), new: false, pc: me.clone() });
        if everyone {
            let mut others: Vec<PathBuf> = std::fs::read_dir(&legacy)
                .map(|r| r.flatten().map(|e| e.path()).filter(|x| x.is_dir() && file_name(x) != me).collect())
                .unwrap_or_default();
            others.sort();
            found.extend(others.into_iter().map(|x| Source { pc: file_name(&x), folder: x, new: false }));
        }
    }
    let mut seen = HashSet::new();
    found.into_iter().filter(|s| seen.insert((s.folder.clone(), s.new, s.pc.clone()))).collect()
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// そのフォルダにある、決まりに合うファイル (道, PC, 日付・年月)
pub fn files(src: &Source, kind: Pattern) -> Vec<(PathBuf, String, String)> {
    let Ok(entries) = std::fs::read_dir(&src.folder) else { return Vec::new() };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        let name = file_name(&path);
        if src.new {
            if let Some((pc, d)) = match_new(kind, &name) {
                if src.pc.is_empty() || pc == src.pc {
                    out.push((path, pc, d));
                }
            }
        } else if let Some(d) = match_old(kind, &name) {
            out.push((path, src.pc.clone(), d));
        }
    }
    out
}

/// 古いログを消す(自分の端末のものだけ)。消した名前
pub fn prune(p: &Places, today: NaiveDate) -> Vec<String> {
    let day_limit = (today - chrono::Duration::days(KEEP_DAYS)).format("%Y%m%d").to_string();
    let month_limit = (today.year() as i64) * 12 + today.month() as i64 - 1 - KEEP_ERROR_MONTHS;
    let mut removed = Vec::new();
    for src in sources(p, false) {
        let mut old: Vec<PathBuf> = Vec::new();
        for kind in [Pattern::Day, Pattern::Diag] {
            old.extend(files(&src, kind).into_iter().filter(|(_, _, d)| *d < day_limit).map(|(x, _, _)| x));
        }
        for (x, _, ym) in files(&src, Pattern::Error) {
            let n = |s: &str| s.chars().filter_map(crate::pynum::digit).fold(0i64, |a, d| a * 10 + d as i64);
            let (y, m) = (n(&ym.chars().take(4).collect::<String>()), n(&ym.chars().skip(4).collect::<String>()));
            if y * 12 + m - 1 < month_limit {
                old.push(x);
            }
        }
        for path in old {
            if std::fs::remove_file(&path).is_ok() {
                removed.push(file_name(&path));
            }
        }
    }
    removed
}

// ------------------------------------------------------------------ エラー記録を読む
/// Python の真偽(JSON の値)
pub fn truthy(v: &J) -> bool {
    match v {
        J::Null => false,
        J::Bool(b) => *b,
        J::Number(n) => n.as_f64() != Some(0.0),
        J::String(s) => !s.is_empty(),
        J::Array(a) => !a.is_empty(),
        J::Object(o) => !o.is_empty(),
    }
}

fn obj_str(v: &J, k: &str) -> String {
    match &v[k] {
        J::Null => String::new(),
        J::String(s) => s.clone(),
        other => pyjson::py_str(other),
    }
}

/// 読んだエラー記録(新しい順)。各行に `_folder`・`_log_pc`・`_log_new` を足す
pub fn read_records(p: &Places, everyone: bool) -> Vec<J> {
    let mut rows: Vec<(String, usize, J)> = Vec::new();
    let mut seq = 0;
    for src in sources(p, everyone) {
        let mut by_pc: BTreeMap<String, Vec<(PathBuf, String, String)>> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for item in files(&src, Pattern::Error) {
            if !by_pc.contains_key(&item.1) {
                order.push(item.1.clone());
            }
            by_pc.entry(item.1.clone()).or_default().push(item);
        }
        for pc in order {
            let mut group = by_pc.remove(&pc).unwrap_or_default();
            group.sort_by(|a, b| b.2.cmp(&a.2));
            for (path, pc, _) in group.into_iter().take(3) {
                let Ok(bytes) = std::fs::read(&path) else { continue };
                let text = String::from_utf8_lossy(&bytes);
                for line in py_splitlines(&text) {
                    let Ok(J::Object(mut row)) = serde_json::from_str::<J>(line) else { continue };
                    if !truthy(row.get("ref").unwrap_or(&J::Null)) {
                        continue;
                    }
                    row.entry("pc").or_insert(json!(pc));
                    row.insert("_folder".into(), json!(src.folder.to_string_lossy()));
                    row.insert("_log_pc".into(), json!(pc));
                    row.insert("_log_new".into(), json!(src.new));
                    seq += 1;
                    let at = obj_str(&J::Object(row.clone()), "at");
                    rows.push((at, seq, J::Object(row)));
                }
            }
        }
    }
    rows.sort_by(|a, b| (&b.0, b.1).cmp(&(&a.0, a.1)));
    rows.into_iter().map(|(_, _, r)| r).collect()
}

/// Python の `str.splitlines()`(改行の種類をいくつも数える)
pub fn py_splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let b: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < b.len() {
        let (pos, c) = b[i];
        let brk = matches!(c, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
        if brk {
            out.push(&text[start..pos]);
            let mut next = pos + c.len_utf8();
            if c == '\r' && i + 1 < b.len() && b[i + 1].1 == '\n' {
                next += 1;
                i += 1;
            }
            start = next;
        }
        i += 1;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

pub fn screen_of(row: &J) -> String {
    let op = &row["operation"];
    if truthy(&op["client"]) {
        return format!("画面: {}", obj_str(op, "page"));
    }
    if truthy(&op["job"]) {
        return format!("処理: {}", obj_str(op, "job"));
    }
    if truthy(&op["path"]) {
        return crate::pynum::strip(&format!("{} {}", obj_str(op, "method"), obj_str(op, "path"))).to_string();
    }
    String::new()
}

pub fn kind_of(row: &J) -> String {
    let kind = obj_str(row, "kind");
    if !kind.is_empty() {
        return kind;
    }
    if obj_str(row, "level").to_uppercase() == "WARNING" { "注意".into() } else { "エラー".into() }
}

/// 一覧の1件
pub fn error_item(row: &J) -> J {
    let message = if truthy(&row["message"]) {
        let m = obj_str(row, "message");
        py_splitlines(&m).first().map(|s| s.chars().take(200).collect::<String>()).unwrap_or_default()
    } else {
        String::new()
    };
    json!({"ref": obj_str(row, "ref"), "at": obj_str(row, "at"), "pc": obj_str(row, "pc"), "where": obj_str(row, "where"),
           "message": message, "screen": screen_of(row), "kind": kind_of(row)})
}

/// Python の `str.casefold()`(ここで使う範囲)
fn casefold(s: &str) -> String {
    s.chars().flat_map(|c| match c {
        'ß' | 'ẞ' => vec!['s', 's'],
        'ſ' => vec!['s'],
        other => other.to_lowercase().collect(),
    }).collect()
}

pub fn list_errors(p: &Places, everyone: bool, query: &str, limit: usize) -> Vec<J> {
    let text = casefold(crate::pynum::strip(query));
    let mut items = Vec::new();
    for row in read_records(p, everyone) {
        let item = error_item(&row);
        if !text.is_empty() {
            let hay = [obj_str(&item, "ref"), obj_str(&item, "message"), obj_str(&item, "pc"), obj_str(&item, "screen"),
                       obj_str(&item, "kind"), obj_str(&row, "detail")].join(" ");
            if !casefold(&hay).contains(&text) {
                continue;
            }
        }
        items.push(item);
        if items.len() >= limit {
            break;
        }
    }
    items
}

/// 同じ操作の動作ログの行
pub fn operation_lines(p: &Places, row: &J, limit: usize) -> Vec<String> {
    let op_id = obj_str(&row["operation"], "id");
    let at = obj_str(row, "at");
    if op_id.is_empty() || at.chars().count() < 10 {
        return Vec::new();
    }
    let Ok(day) = NaiveDate::parse_from_str(&at.chars().take(10).collect::<String>(), "%Y/%m/%d") else { return Vec::new() };
    let mark = format!("[{op_id}]");
    let candidates: Vec<PathBuf> = if truthy(&row["_folder"]) {
        let pc = { let a = obj_str(row, "_log_pc"); if a.is_empty() { obj_str(row, "pc") } else { a } };
        let new = row.get("_log_new").and_then(J::as_bool).unwrap_or(true);
        let name = if new { day_log(day, &pc) } else { old_day_log(day) };
        vec![PathBuf::from(obj_str(row, "_folder")).join(name)]
    } else {
        sources(p, true).into_iter()
            .map(|s| s.folder.join(if s.new && !s.pc.is_empty() { day_log(day, &s.pc) } else { old_day_log(day) }))
            .collect()
    };
    let mut lines: Vec<String> = Vec::new();
    for path in candidates {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        // Python の文字の読み方(\r\n・\r も \n として読む。Windows の記録は \r\n)で1行ずつ
        let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n").replace('\r', "\n");
        for line in text.split_inclusive('\n') {
            if line.contains(&mark) {
                lines.push(line.strip_suffix('\n').unwrap_or(line).to_string());
            }
        }
        if !lines.is_empty() {
            break;
        }
    }
    if lines.len() > limit {
        let half = limit / 2;
        let cut = lines.len() - limit;
        let mut out: Vec<String> = lines[..half].to_vec();
        out.push(format!("…(途中 {cut}行 略)…"));
        // Python の `lines[-half:]` は half が 0 のとき全部になる(その癖のまま)
        let from = if half == 0 { 0 } else { lines.len() - half };
        out.extend(lines[from..].iter().cloned());
        lines = out;
    }
    lines
}

pub fn why_why_text(row: &J) -> String {
    let op = &row["operation"];
    let screen = screen_of(row);
    let mut lines = vec![
        format!("■ エラー番号: {}", obj_str(row, "ref")),
        format!("■ いつ: {}", obj_str(row, "at")),
        format!("■ どの端末で: {}(利用者 {}・版 {})", obj_str(row, "pc"), obj_str(row, "login"), obj_str(row, "version")),
        format!("■ どの操作で: {}", if screen.is_empty() { "(画面の操作の外)".to_string() } else { screen }),
    ];
    if truthy(&op["input"]) {
        lines.push(format!("■ そのときの入力: {}", obj_str(op, "input")));
    }
    if truthy(&op["page"]) {
        lines.push(format!("■ 開いていた画面: {}", obj_str(op, "page")));
    }
    lines.push(format!("■ 起きたこと: {}", obj_str(row, "message")));
    lines.push(format!("■ 出どころ: {}", obj_str(row, "where")));
    lines.push(String::new());
    lines.push("■ 直前の動き(新しいものが下):".into());
    let recent: Vec<String> = row["recent"].as_array().map(|a| a.iter().map(|x| match x { J::String(s) => s.clone(), o => pyjson::py_str(o) }).collect()).unwrap_or_default();
    let from = recent.len().saturating_sub(15);
    lines.extend(recent[from..].iter().map(|l| format!("  {l}")));
    lines.push(String::new());
    lines.push("■ なぜなぜ(書き込んでください):".into());
    for s in ["  なぜ1: ", "  なぜ2: ", "  なぜ3: ", "  なぜ4: ", "  なぜ5: ", "  対策: "] {
        lines.push(s.into());
    }
    lines.push(String::new());
    lines.push("■ エラーの中身(開発担当向け):".into());
    let detail = if truthy(&row["detail"]) { obj_str(row, "detail") } else { "(なし)".into() };
    lines.push(detail);
    lines.join("\n")
}

// ------------------------------------------------------------------ 入力を記録に残す形
pub const LONG_TEXT: usize = 120;
pub const INPUT_LIMIT: usize = 600;

fn secret_key(k: &str) -> bool {
    let l = k.to_lowercase();
    ["pass", "pw", "token", "secret", "暗証"].iter().any(|s| l.contains(s))
}

/// 伏せる・縮める(パスワードらしい鍵・長い文字・長い並び)
pub fn mask_input(v: &J, depth: usize) -> J {
    if depth > 4 {
        return json!("…");
    }
    match v {
        J::Object(m) => J::Object(m.iter().map(|(k, x)| (k.clone(), if secret_key(k) { json!("(伏せます)") } else { mask_input(x, depth + 1) })).collect()),
        J::Array(a) => {
            let mut shown: Vec<J> = a.iter().take(20).map(|x| mask_input(x, depth + 1)).collect();
            if a.len() > 20 {
                shown.push(json!(format!("…ほか {}件", a.len() - 20)));
            }
            J::Array(shown)
        }
        J::String(s) if s.chars().count() > LONG_TEXT => json!(format!("{}…({}文字)", s.chars().take(40).collect::<String>(), s.chars().count())),
        other => other.clone(),
    }
}

pub fn describe_input(v: &J) -> String {
    // `value in (None, "", {}, [])` は == で比べる(False・0 はどれとも等しくない)
    let empty = match v {
        J::Null => true,
        J::String(s) => s.is_empty(),
        J::Object(m) => m.is_empty(),
        J::Array(a) => a.is_empty(),
        _ => false,
    };
    if empty {
        return String::new();
    }
    let text = pyjson::dumps(&mask_input(v, 0));
    let n = text.chars().count();
    if n > INPUT_LIMIT {
        return format!("{}…({n}文字)", text.chars().take(INPUT_LIMIT).collect::<String>());
    }
    text
}

// ------------------------------------------------------------------ 遅かった操作
pub const SLOW_MS: i64 = 1000;
const LABELS: [(&str, &str); 16] = [
    ("/api/warehouse/refresh", "倉庫連携: 取り込み元を見る(読み直す・見張り)"),
    ("/api/warehouse/comments", "倉庫連携: コメントを開く"),
    ("/api/warehouse", "倉庫連携の操作"),
    ("/warehouse", "倉庫連携の画面"),
    ("/api/selection", "資材選択の操作"),
    ("/selection", "資材選択の画面"),
    ("/api/inventory", "簡易在庫の操作"),
    ("/inventory", "簡易在庫の画面"),
    ("/api/layout", "棚検索の操作"),
    ("/layout", "棚検索の画面"),
    ("/api/lot", "ロット検索の操作"),
    ("/lot", "ロット検索の画面"),
    ("/api/master", "マスタ管理"),
    ("/api/settings", "設定の操作"),
    ("/settings", "設定の画面"),
    ("/report", "帳票"),
];

pub fn label_of(path: &str) -> String {
    for (prefix, label) in LABELS {
        if path == prefix || path.starts_with(&format!("{prefix}/")) || path.starts_with(&format!("{prefix}?")) {
            return label.into();
        }
    }
    path.into()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `^(日時) \| \S+ \| \w+ \| (?:\[\w+\] )?(?:操作|断り) (GET|POST) (\S+) → (\d+)[^(]*\((\d+)ms\)`
fn op_line(line: &str) -> Option<(String, String, String, String, i64)> {
    let at: String = line.chars().take(19).collect();
    if NaiveDateTime::parse_from_str(&at, DATE_FORMAT).is_err() || !at.chars().all(|c| c.is_ascii_digit() || "/ :".contains(c)) {
        return None;
    }
    let rest = line.get(at.len()..)?.strip_prefix(" | ")?;
    let (name, rest) = rest.split_once(" | ")?;
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return None;
    }
    let (level, rest) = rest.split_once(" | ")?;
    if level.is_empty() || !level.chars().all(is_word) {
        return None;
    }
    let mut rest = rest;
    if let Some(r) = rest.strip_prefix('[') {
        if let Some((id, after)) = r.split_once("] ") {
            if !id.is_empty() && id.chars().all(is_word) {
                rest = after;
            }
        }
    }
    let rest = rest.strip_prefix("操作 ").or_else(|| rest.strip_prefix("断り "))?;
    let (method, rest) = rest.split_once(' ')?;
    if method != "GET" && method != "POST" {
        return None;
    }
    let target: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
    if target.is_empty() {
        return None;
    }
    let rest = rest[target.len()..].strip_prefix(" → ")?;
    let status: String = rest.chars().take_while(|c| crate::pynum::digit(*c).is_some()).collect();
    if status.is_empty() {
        return None;
    }
    let rest = &rest[status.len()..];
    let paren = rest.find('(')?;
    let inner = &rest[paren + 1..];
    let ms: String = inner.chars().take_while(|c| crate::pynum::digit(*c).is_some()).collect();
    if ms.is_empty() || !inner[ms.len()..].starts_with("ms)") {
        return None;
    }
    let num = |s: &str| s.chars().filter_map(crate::pynum::digit).fold(0i64, |a, d| a * 10 + d as i64);
    Some((at, method.into(), target, status.clone(), num(&ms))).map(|(a, m, t, s, n)| (a, m, t, num(&s).to_string(), n))
}

fn start_line(line: &str) -> Option<NaiveDateTime> {
    let at: String = line.chars().take(19).collect();
    let when = NaiveDateTime::parse_from_str(&at, DATE_FORMAT).ok()?;
    let rest = line.get(at.len()..)?;
    (rest.starts_with(" | ") && rest.contains(" | 起動: 版 ")).then_some(when)
}

/// その日の動作ログから、遅かった操作をまとめる(`trace_log.slow_operations`)
pub fn slow_operations(lines: &[&str], day: NaiveDate, threshold_ms: i64, limit: usize) -> J {
    let mut items: Vec<J> = Vec::new();
    let mut order: Vec<String> = Vec::new();
    let mut totals: HashMap<String, (String, i64, i64, Vec<i64>, i64)> = HashMap::new();
    let mut started: Option<NaiveDateTime> = None;
    let mut nth: HashMap<String, i64> = HashMap::new();
    for line in lines {
        if let Some(t) = start_line(line) {
            started = Some(t);
            nth.clear();
            continue;
        }
        let Some((at_text, method, target, status, took)) = op_line(line) else { continue };
        let route = target.split('?').next().unwrap_or("").to_string();
        let key = format!("{method} {route}");
        let n = { let e = nth.entry(key.clone()).or_insert(0); *e += 1; *e };
        let at = NaiveDateTime::parse_from_str(&at_text, DATE_FORMAT).unwrap();
        if !totals.contains_key(&key) {
            order.push(key.clone());
        }
        let total = totals.entry(key.clone()).or_insert((label_of(&route), 0, 0, Vec::new(), 0));
        total.1 += 1;
        total.4 = total.4.max(took);
        if took < threshold_ms {
            continue;
        }
        total.2 += 1;
        total.3.push(n);
        let what: String = target.chars().take(120).collect();
        items.push(json!({"at": at_text.chars().skip(11).collect::<String>(), "label": label_of(&route), "what": format!("{method} {what}"),
                          "ms": took, "status": status.parse::<i64>().unwrap_or(0), "nth": n,
                          "since_start": started.map(|s| (at - s).num_seconds())}));
    }
    let mut summary: Vec<J> = Vec::new();
    for key in &order {
        let (label, count, slow, nths, max_ms) = &totals[key];
        if *slow == 0 {
            continue;
        }
        let first_only = nths.iter().all(|n| *n == 1);
        let text = format!("{label}: 今日 {count}回のうち {slow}回が{}秒以上(いちばん長くて {}秒)── {}", threshold_ms / 1000,
                           format!("{:.1}", *max_ms as f64 / 1000.0),
                           if first_only { "起動して最初の1回だけです" } else { "2回目以降にもあります(初回だけではありません)" });
        summary.push(json!({"label": label, "what": key, "count": count, "slow": slow, "max_ms": max_ms, "first_only": first_only, "text": text}));
    }
    summary.sort_by(|a, b| b["max_ms"].as_i64().cmp(&a["max_ms"].as_i64()));
    items.reverse();
    items.truncate(limit);
    json!({"day": day.format("%Y/%m/%d").to_string(), "threshold_ms": threshold_ms, "items": items, "summary": summary,
           "found_log": !lines.is_empty()})
}

// ------------------------------------------------------------------ 利用者向けの記録(user_log)
#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    pub text: String,
    pub emphasis: bool,
    pub seq: i64,
    pub at: String,
    pub login_id: String,
    pub pc_name: String,
    pub area: String,
}

impl LogEntry {
    pub fn who(&self) -> String {
        if !self.login_id.is_empty() && !self.pc_name.is_empty() {
            return format!("{} @ {}", self.login_id, self.pc_name);
        }
        if self.login_id.is_empty() { self.pc_name.clone() } else { self.login_id.clone() }
    }
}

pub const DEFAULT_MAX_ENTRIES: usize = 5000;
pub const DEFAULT_REJECT_LIMIT: usize = 10;

/// 画面に出す選定の記録(数の上限を超えたら古いものから捨てる)
pub struct UserLog {
    pub max_entries: usize,
    entries: Vec<LogEntry>,
    last_seq: i64,
}

impl UserLog {
    pub fn new(max_entries: usize) -> Self {
        Self { max_entries, entries: Vec::new(), last_seq: 0 }
    }
    /// 足す。上限を超えて捨てたら true(画面は全部を読み直す)
    pub fn log(&mut self, text: &str, emphasis: bool, at: &str, login: &str, pc: &str, area: &str) -> bool {
        self.last_seq += 1;
        self.entries.push(LogEntry { text: text.into(), emphasis, seq: self.last_seq, at: at.into(), login_id: login.into(),
                                     pc_name: pc.into(), area: area.into() });
        if self.entries.len() > self.max_entries {
            let cut = self.entries.len() - self.max_entries;
            self.entries.drain(..cut);
            return true;
        }
        false
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn entries(&self) -> &[LogEntry] {
        &self.entries
    }
    pub fn text(&self) -> String {
        self.entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>().join("\n")
    }
    pub fn last_seq(&self) -> i64 {
        self.last_seq
    }
    pub fn entries_since(&self, seq: i64) -> Vec<LogEntry> {
        self.entries.iter().filter(|e| e.seq > seq).cloned().collect()
    }
}

/// 却下の行は先頭 `limit` 件だけ出し、残りは「…ほか N件」にまとめる
pub struct RejectLog {
    pub limit: usize,
    shown: usize,
    suppressed: usize,
}

impl RejectLog {
    pub fn new(limit: usize) -> Self {
        Self { limit, shown: 0, suppressed: 0 }
    }
    /// 出すなら Some(行)
    pub fn log(&mut self, text: &str) -> Option<String> {
        if self.shown < self.limit {
            self.shown += 1;
            Some(text.into())
        } else {
            self.suppressed += 1;
            None
        }
    }
    pub fn flush(&mut self, label: &str) -> Option<String> {
        if self.suppressed == 0 {
            return None;
        }
        let out = format!("  …ほか{}件を{label}(表示は先頭{}件まで)", self.suppressed, self.limit);
        self.suppressed = 0;
        Some(out)
    }
}
