//! 業2 取り込みの、表を書き換える所(元: `packaging_tool/sync_import.py`・`pattern_sync._import_from`)。
//!
//! - 表ごとに総入れ替え。送る表は **`BEGIN IMMEDIATE` の中で未送信を確かめてから**入れ替える(残っていれば見送る)
//! - 1表の失敗でほかを止めない。元が0行なら手元はそのまま。鍵の列が無ければ取り込まない
//! - 仕掛台帳: 1つ目を読めなければ手元を入れ替えない。3回続いたときだけ、2つ目から手元に無い分を足す
//! - 実績: 変わった実績だけ書く
//!
//! 列と変換の決まりは Python の定義から作ったデータ(`data/import_specs.json`)。診断の記録は `Diag` が同じ形で書く。
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};

use crate::import_values as iv;
use crate::log;
use crate::lot_first_failures as fails;
use crate::patterns as pt;
use crate::pynum::{py_float, strip, Value};
use crate::source_db::{self as sdb, quote_identifier as q};
use crate::sqlite_toolkit::{error_text, select, utf8, Row};
use crate::writeback as wb;

const NAME: &str = "packaging_tool.data_sync.import";

static DATA: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../data/import_specs.json")).expect("import_specs.json"));

pub fn data() -> &'static J {
    &DATA
}

fn strings(v: &J) -> Vec<&str> {
    v.as_array().into_iter().flatten().filter_map(J::as_str).collect()
}

fn e(err: rusqlite::Error) -> String {
    error_text(&err)
}

/// 3桁ごとのカンマ
pub fn comma(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

// ------------------------------------------------------------------ 変換
struct Column {
    col: String,
    src: String,
    conv: String,
    fallback: Value,
}

fn columns_of(group: &str, table: &str) -> Vec<Column> {
    DATA[group][table].as_array().into_iter().flatten().map(|c| Column {
        col: c[0].as_str().unwrap_or("").into(),
        src: c[1].as_str().unwrap_or("").into(),
        conv: c[2].as_str().unwrap_or("").into(),
        fallback: match &c[3] {
            J::String(s) => Value::Text(s.clone()),
            J::Number(n) => Value::Int(n.as_i64().unwrap_or(0)),
            J::Object(_) => Value::Float(0.0),
            _ => Value::Null,
        },
    }).collect()
}

fn int(v: Option<iv::Int>) -> Value {
    match v {
        None => Value::Null,
        Some(iv::Int::Small(i)) => Value::Int(i),
        Some(iv::Int::Big(s)) => Value::Float(s.parse().unwrap_or(0.0)),
    }
}

fn convert(how: &str, v: &Value, now: &str) -> Value {
    let or = |v: Value, d: Value| if v.truthy() { v } else { d };
    let number = |v: &Value| match iv::to_number(v) {
        None => Value::Null,
        Some(iv::Number::Int(i)) => int(Some(i)),
        Some(iv::Number::Real(f)) => Value::Float(f),
    };
    let when = |v: &Value| iv::to_datetime_text(v).map(Value::Text).unwrap_or(Value::Null);
    match how {
        "int" => int(iv::to_int(v)),
        "int0" => or(int(iv::to_int(v)), Value::Int(0)),
        "real" => iv::to_real(v).map(Value::Float).unwrap_or(Value::Null),
        "real0" => or(iv::to_real(v).map(Value::Float).unwrap_or(Value::Null), Value::Float(0.0)),
        "number" => number(v),
        "number0" => or(number(v), Value::Int(0)),
        "general" => or(Value::Text(iv::to_text(v)), Value::Text("一般".into())),
        "flag" => Value::Int(iv::to_flag(v)),
        "datetime" => when(v),
        "datetime_blank" => or(when(v), Value::Text(String::new())),
        "datetime_now" => or(when(v), Value::Text(now.into())),
        _ => Value::Text(iv::to_text(v)),
    }
}

/// 取り込み元の1行を、手元の列の名前と値に(`keep_null` の列は空のまま)
pub fn converted(table: &str, row: &Row, now: &str, keep_null: &str) -> (Vec<String>, Vec<Value>) {
    columns_of("tables", table).into_iter().map(|c| {
        let v = convert(&c.conv, row.0.iter().find(|x| x.0 == c.src).map(|x| &x.1).unwrap_or(&Value::Null), now);
        let v = if matches!(v, Value::Null) && c.col != keep_null { c.fallback } else { v };
        (c.col, v)
    }).unzip()
}

// ------------------------------------------------------------------ 結果・診断の記録
#[derive(Default, Debug, Clone)]
pub struct Outcome {
    pub imported: Vec<(String, i64)>,
    pub skipped: Vec<(String, i64)>,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    pub missing_optional: Vec<String>,
    pub unreadable: Vec<String>,
    /// 表ごとの秒数(長くかかったときに言う)
    pub parts: Vec<(String, f64)>,
}

fn put(list: &mut Vec<(String, i64)>, k: &str, n: i64) {
    match list.iter_mut().find(|x| x.0 == k) {
        Some(x) => x.1 = n,
        None => list.push((k.into(), n)),
    }
}

impl Outcome {
    pub fn to_json(&self) -> J {
        json!({"imported": self.imported, "skipped": self.skipped, "errors": self.errors, "notes": self.notes, "warnings": self.warnings,
               "missing_optional": self.missing_optional, "unreadable": self.unreadable, "parts": self.parts})
    }
    fn count(&self, table: &str) -> i64 {
        self.imported.iter().find(|x| x.0 == table).map_or(0, |x| x.1)
    }
    pub fn has(&self, table: &str) -> bool {
        self.imported.iter().any(|x| x.0 == table)
    }
    /// その表の件数を抜き取る
    pub fn take(&mut self, table: &str) -> Option<i64> {
        let at = self.imported.iter().position(|x| x.0 == table)?;
        Some(self.imported.remove(at).1)
    }
    pub fn set(&mut self, table: &str, n: i64) {
        put(&mut self.imported, table, n);
    }
    pub fn total(&self) -> i64 {
        self.imported.iter().map(|x| x.1).sum()
    }
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
    pub fn merge(&mut self, o: Outcome) {
        o.imported.iter().for_each(|(k, n)| put(&mut self.imported, k, *n));
        o.skipped.iter().for_each(|(k, n)| put(&mut self.skipped, k, *n));
        self.errors.extend(o.errors);
        self.notes.extend(o.notes);
        self.warnings.extend(o.warnings);
        self.missing_optional.extend(o.missing_optional);
        self.unreadable.extend(o.unreadable);
        self.parts.extend(o.parts);
    }
    /// 画面に出す文
    pub fn summary(&self) -> String {
        if self.imported.is_empty() && !self.errors.is_empty() {
            return format!("取り込めませんでした:\n{}", self.errors.join("\n"));
        }
        let mut l = vec![format!("{}テーブル / 合計{}件を取り込みました。", self.imported.len(), self.total())];
        for (t, n) in &self.imported {
            let skip = self.skipped.iter().find(|x| x.0 == *t && x.1 != 0).map(|x| format!("({}件スキップ)", x.1)).unwrap_or_default();
            l.push(format!("  {t}: {n}件{skip}"));
        }
        let mut block = |head: &str, list: &[String]| {
            if !list.is_empty() {
                l.push(String::new());
                if !head.is_empty() {
                    l.push(head.into());
                }
                l.extend(list.iter().map(|x| format!("  {x}")));
            }
        };
        block("次のテーブルは取り込めませんでした:", &self.errors);
        block("取り込みましたが、元のファイルに無い列は空のままです(取り込み元の変換で列が変わったのかもしれません):", &self.warnings);
        if !self.missing_optional.is_empty() {
            block("", &[format!("取り込み元に無かった表({}件、無くても動きます): {}", self.missing_optional.len(), self.missing_optional.join(", "))]);
        }
        block("", &self.notes);
        l.join("\n")
    }
}

/// 取り込む表の名前。`kind` は `tables`(ぜんぶ)・`kanban`・`threshold`・`lots`
pub fn table_list(kind: &str) -> Vec<String> {
    match &DATA[kind] {
        J::Object(m) => m.keys().cloned().collect(),
        v => strings(v).iter().map(|s| s.to_string()).collect(),
    }
}
/// 化けた字(置き換えの字)が入った行の数。表の名前の順
pub fn mojibake_rows(conn: &Connection) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for table in table_list("tables").into_iter().chain(table_list("lots")) {
        let names: Vec<String> = select(conn, &format!("PRAGMA table_info([{table}])"), &[], &utf8).unwrap_or_default().iter().map(|r| r.get("name").py_str()).collect();
        if names.is_empty() {
            continue;
        }
        let cond = names.iter().map(|c| format!("[{c}] LIKE ?1")).collect::<Vec<_>>().join(" OR ");
        let n = conn.query_row(&format!("SELECT COUNT(*) FROM [{table}] WHERE {cond}"), ["%\u{fffd}%"], |r| r.get::<_, i64>(0)).unwrap_or(0);
        if n > 0 {
            out.push((table, n));
        }
    }
    out.sort();
    out
}
/// 無いと選べないマスタのうち、手元で空のもの
pub fn missing_master_tables(conn: &Connection) -> Vec<&'static str> {
    ["PalletMaster", "BoardMaster", "CornerboardMaster"].into_iter().filter(|t| conn.query_row(&format!("SELECT COUNT(*) FROM [{t}]"), [], |r| r.get::<_, i64>(0)).unwrap_or(0) == 0).collect()
}
/// 仕掛台帳の表とファイル名
pub fn lot_files() -> Vec<(String, String)> {
    DATA["lot_files"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()
}
/// 重複を見分ける中身(列の名前・取り込むときと同じ直し方をした値)。`shared` は共有の列名で読む
pub fn contents(table: &str, row: &Row, shared: bool, skip: &[&str], now: &str) -> Vec<(String, Value)> {
    let cols = columns_of("tables", table);
    if cols.is_empty() {
        return row.as_dict().into_iter().filter(|(n, _)| !skip.contains(&n.as_str()) && n != crate::dedupe::ROW).collect();
    }
    cols.into_iter().filter(|c| !skip.contains(&c.col.as_str())).map(|c| {
        let v = convert(&c.conv, row.get(if shared { &c.src } else { &c.col }), now);
        (c.col, if matches!(v, Value::Null) { c.fallback } else { v })
    }).collect()
}

/// 診断の記録(`取り込み診断`。1行ずつ「時刻 中身」)。置き場所が無ければ書かない
#[derive(Default)]
pub struct Diag {
    pub path: Option<PathBuf>,
    /// 試験で集める
    pub lines: RefCell<Vec<String>>,
}

impl Diag {
    pub fn write(&self, text: &str) {
        let Some(path) = &self.path else {
            self.lines.borrow_mut().push(text.into());
            return;
        };
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let at = chrono::Local::now().format("%H:%M:%S");
        let out: String = crate::logs::py_splitlines(text).iter().map(|l| format!("{at} {l}\n")).collect();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(if out.is_empty() { format!("{at} \n") } else { out }.as_bytes());
        }
    }
}

fn local_count(conn: &Connection, table: &str) -> Option<i64> {
    conn.query_row(&format!("SELECT COUNT(*) FROM [{table}]"), [], |r| r.get(0)).ok()
}

fn lot_numbers(conn: &Connection, table: &str) -> Option<HashSet<String>> {
    select(conn, &format!("SELECT DISTINCT ロット番号 FROM [{table}] WHERE ロット番号 NOT GLOB 'TST[0-9][0-9][0-9][0-9]'"), &[], &utf8)
        .ok().map(|r| r.iter().map(|x| x.get("ロット番号").py_str()).collect())
}

#[derive(Default)]
struct Report<'a> {
    source_rows: i64,
    missing: &'a [String],
    lacking_ok: &'a [String],
    extra: &'a [String],
    imported: Option<i64>,
    skipped: [i64; 2],
    samples: &'a [String],
    before: Option<i64>,
    after: Option<i64>,
    lots: Option<(&'a HashSet<String>, HashSet<String>)>,
    error: String,
}

fn report(diag: &Diag, table: &str, source: &Path, r: Report<'_>) {
    let w = |s: String| diag.write(&s);
    w(format!("  [{table}] ← {}  元の行数 {}", sdb::file_name(source), comma(r.source_rows)));
    if !r.missing.is_empty() {
        w(format!("    元に無い列: {}", r.missing.join(", ")));
    }
    if !r.lacking_ok.is_empty() {
        w(format!("    元に無い列(無くてよい): {}", r.lacking_ok.join(", ")));
    }
    if !r.extra.is_empty() {
        let more = if r.extra.len() > 15 { format!(" ほか{}列", r.extra.len() - 15) } else { String::new() };
        w(format!("    取り込まない列: {}列 ({}{more})", r.extra.len(), r.extra.iter().take(15).cloned().collect::<Vec<_>>().join(", ")));
    }
    if !r.error.is_empty() {
        w(format!("    ✕ 取り込めませんでした: {}", r.error));
    }
    if let Some(n) = r.imported {
        let why: Vec<String> = ["鍵が無い", "鍵が空欄"].iter().zip(r.skipped).filter(|x| x.1 > 0).map(|(k, n)| format!("{k} {}件", comma(n))).collect();
        w(format!("    取り込み {}件{}", comma(n), if why.is_empty() { String::new() } else { format!("  飛ばした {}", why.join(" / ")) }));
        if !r.samples.is_empty() {
            w(format!("    飛ばした行の例: {}", r.samples.join(", ")));
        }
    }
    let n = |v: Option<i64>| v.map(comma).unwrap_or_else(|| "?".into());
    w(format!("    手元の件数 {} → {}", n(r.before), n(r.after)));
    if let Some((a, b)) = r.lots {
        let sorted = |x: &HashSet<String>, y: &HashSet<String>| { let mut v: Vec<String> = x.difference(y).cloned().collect(); v.sort(); v };
        let (added, gone) = (sorted(&b, a), sorted(a, &b));
        w(format!("    ロット数 {} → {}  (増えた {} / 消えた {})", comma(a.len() as i64), comma(b.len() as i64), comma(added.len() as i64), comma(gone.len() as i64)));
        for (label, list) in [("増えた", &added), ("消えた", &gone)] {
            if !list.is_empty() {
                w(format!("    {label}例: {}", list.iter().take(10).cloned().collect::<Vec<_>>().join(", ")));
            }
        }
    }
}

/// 進み具合 (百分率, 文, うまくいっているか) と、画面の帯に出す段 (文, 何番目, いくつ)
pub trait Progress {
    fn notify(&self, _pct: i64, _message: &str, _ok: bool) {}
    fn step(&self, _text: &str, _done: i64, _total: i64) {}
}

pub struct Quiet;
impl Progress for Quiet {}

pub struct Env<'a> {
    pub conn: &'a Connection,
    pub diag: &'a Diag,
    pub progress: &'a dyn Progress,
    pub now: &'a str,
}

// ------------------------------------------------------------------ 表の総入れ替え
fn still_unsent(conn: &Connection, spec: &wb::Spec) -> usize {
    let one = std::slice::from_ref(spec);
    wb::unsent_tables(conn, one, false).iter().chain(wb::unpushed_mark_tables(conn, one).iter()).map(|x| x.1).sum()
}

/// 取り込み元の表を手元へ総入れ替えで取り込む。`group` は `tables`(マスタ)か `lots`(仕掛台帳)
pub fn import_tables(env: &Env<'_>, source: &Path, group: &str, tables: &[String], range: (i64, i64), out: &mut Outcome) -> Result<(), String> {
    let (conn, diag) = (env.conn, env.diag);
    let lots = group == "lots";
    let specs = wb::specs();
    let outbox_of = |t: &str| specs.iter().find(|s| s.sqlite_table == t);
    let blocked = if tables.iter().any(|t| outbox_of(t).is_some()) {
        let n: usize = pt::pending(conn).iter().map(|x| x.1).sum();
        let extra = if n > 0 { vec![(pt::HEADER.to_string(), n)] } else { vec![] };
        wb::bind(conn, source, &specs, &extra)?.why()
    } else {
        String::new()
    };
    let span = (range.1 - range.0).max(0);
    let optional = strings(&DATA["optional"]);
    let began = Instant::now();
    for (index, table) in tables.iter().enumerate() {
        let started = Instant::now();
        one_table(env, source, group, lots, table, index, tables.len(), range.0 + span * index as i64 / tables.len() as i64, &blocked, outbox_of(table), !lots && optional.contains(&table.as_str()), out)?;
        out.parts.push((table.clone(), started.elapsed().as_secs_f64()));
    }
    env.progress.notify(range.1, "", true);
    log::info(NAME, &format!("取り込みにかかった時間: {:.1}秒({})", began.elapsed().as_secs_f64(), sdb::file_name(source)));
    let _ = diag;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn one_table(env: &Env<'_>, source: &Path, group: &str, lots: bool, table: &str, index: usize, total: usize, pct: i64, blocked: &str,
             outbox: Option<&wb::Spec>, optional: bool, out: &mut Outcome) -> Result<(), String> {
    let (conn, diag) = (env.conn, env.diag);
    env.progress.step(&format!("{table} を取り込んでいます"), index as i64 + 1, total as i64);
    if !blocked.is_empty() && outbox.is_some() {
        out.errors.push(format!("{table}: 取り込みを見送りました ── {blocked}"));
        return Ok(());
    }
    let message = format!("{table} を読み込み中...");
    env.progress.notify(pct, &message, true);
    let before = local_count(conn, table);
    let lots_before = if lots { lot_numbers(conn, table) } else { None };
    let rows = match sdb::read_table(source, if lots { DATA["lot_source"].as_str().unwrap_or("") } else { table }) {
        Ok(r) => r,
        Err(m) => {
            let missing = sdb::is_missing_error(&m);
            if !missing {
                out.unreadable.push(table.into());
            }
            if optional && missing {
                log::info(NAME, &format!("{table}: 取り込み元にありません(任意)"));
                out.missing_optional.push(table.into());
                diag.write(&format!("  [{table}] 取り込み元にありません(任意)"));
                return Ok(());
            }
            log::warn(NAME, &format!("{table}: 読み取り失敗 {m}"));
            out.errors.push(format!("{table}: {m}"));
            report(diag, table, source, Report { before, after: before, error: format!("読めません: {m}"), ..Default::default() });
            env.progress.notify(pct, &message, false);
            return Ok(());
        }
    };
    if rows.is_empty() {
        put(&mut out.imported, table, 0);
        diag.write(&format!("  [{table}] ← {}  元が0行(手元の {}件はそのまま)", sdb::file_name(source), before.map(|n| n.to_string()).unwrap_or_else(|| "None".into())));
        return Ok(());
    }
    let columns = columns_of(group, table);
    let present: Vec<&str> = rows[0].0.iter().map(|c| c.0.as_str()).collect();
    let may_lack = strings(&DATA["optional_columns"][table]);
    let missing: Vec<String> = columns.iter().filter(|c| !present.contains(&c.src.as_str()) && !may_lack.contains(&c.src.as_str())).map(|c| c.src.clone()).collect();
    let mut lacking_ok: Vec<String> = columns.iter().filter(|c| !present.contains(&c.src.as_str()) && may_lack.contains(&c.src.as_str())).map(|c| c.src.clone()).collect();
    lacking_ok.sort();
    let mut extra: Vec<String> = present.iter().filter(|p| !columns.iter().any(|c| c.src == **p)).map(|p| p.to_string()).collect::<HashSet<_>>().into_iter().collect();
    extra.sort();
    let say = |r: Report<'_>| report(diag, table, source, Report { source_rows: rows.len() as i64, missing: &missing, lacking_ok: &lacking_ok, extra: &extra, before, ..r });
    let keys = strings(&DATA["required"][table]);
    let blanks = strings(&DATA["blank"][table]);
    if !missing.is_empty() {
        let lost: Vec<&String> = missing.iter().filter(|m| columns.iter().any(|c| c.src == **m && keys.contains(&c.col.as_str()))).collect();
        let note = format!("{table}: 元のファイルに無い列があります: {}", missing.join(", "));
        if !lost.is_empty() {
            let lost = lost.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
            out.errors.push(format!("{note} ── {lost} が無いので取り込みません"));
            env.progress.notify(pct, &message, false);
            say(Report { after: before, error: format!("鍵の列 {lost} が無い(手元はそのまま)"), ..Default::default() });
            return Ok(());
        }
        out.warnings.push(note);
    }
    let origin = outbox.is_some_and(|s| !s.origin_column.is_empty());
    let mut names: Vec<String> = columns.iter().map(|c| format!("[{}]", c.col)).collect();
    if let (true, Some(o)) = (origin, outbox) {
        names.push(format!("[{}]", o.origin_column));
    }
    let sql = format!("INSERT INTO [{table}] ({}) VALUES ({})", names.join(", "), vec!["?"; names.len()].join(", "));
    if outbox.is_some() {
        wb::ensure_sync_table(conn)?;
    }
    enum Stop { Unsent(usize), Db(String) }
    let (mut imported, mut skipped, mut why, mut samples) = (0i64, 0i64, [0i64; 2], Vec::<String>::new());
    let work = (|| -> Result<(), Stop> {
        let db = |x: rusqlite::Error| Stop::Db(error_text(&x));
        conn.execute_batch(if outbox.is_some() { "BEGIN IMMEDIATE" } else { "BEGIN" }).map_err(db)?;
        if let Some(spec) = outbox {
            let n = still_unsent(conn, spec);
            if n > 0 {
                return Err(Stop::Unsent(n));
            }
        }
        conn.execute(&format!("DELETE FROM [{table}]"), []).map_err(db)?;
        let mut insert = conn.prepare(&sql).map_err(db)?;
        for (i, row) in rows.iter().enumerate() {
            let values: Vec<Value> = columns.iter().map(|c| convert(&c.conv, row.0.iter().find(|x| x.0 == c.src).map(|x| &x.1).unwrap_or(&Value::Null), env.now)).collect();
            let at = |k: &str| columns.iter().position(|c| c.col == k).map(|p| &values[p]);
            let lacking: Vec<&str> = keys.iter().filter(|k| matches!(at(k), Some(Value::Null) | None)).copied().collect();
            let blank: Vec<&str> = blanks.iter().filter(|k| at(k).is_some_and(|v| strip(&v.py_str()).is_empty())).copied().collect();
            if !lacking.is_empty() || !blank.is_empty() {
                skipped += 1;
                why[lacking.is_empty() as usize] += 1;
                if samples.len() < 10 {
                    samples.push(format!("{}行目({})", i + 1, if lacking.is_empty() { &blank } else { &lacking }.join(",")));
                }
                continue;
            }
            let mut bind: Vec<Value> = values.into_iter().zip(&columns).map(|(v, c)| if matches!(v, Value::Null) { c.fallback.clone() } else { v }).collect();
            if origin {
                bind.push(Value::Text(wb::ORIGIN_IMPORTED.into()));
            }
            insert.execute(params_from_iter(bind)).map_err(db)?;
            imported += 1;
        }
        drop(insert);
        if let Some(spec) = outbox {
            wb::record_all_sent(conn, spec).map_err(Stop::Db)?;
        }
        conn.execute_batch("COMMIT").map_err(db)
    })();
    if let Err(stop) = work {
        if !conn.is_autocommit() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        match stop {
            Stop::Unsent(n) => {
                log::warn(NAME, &format!("{table}: 未送信 {n}件のため総入れ替えを見送り"));
                out.errors.push(format!("{table}: 未送信の行が残っているため取り込みを見送りました(送れたあとの取り込みで入れ替えます)"));
                say(Report { after: before, error: format!("未送信 {n}件(手元はそのまま)"), ..Default::default() });
            }
            Stop::Db(m) => {
                log::error(NAME, &format!("{table}: 取り込み中にエラー {m}"));
                out.errors.push(format!("{table}: {m}"));
                out.unreadable.push(table.into());
                env.progress.notify(pct, &message, false);
                say(Report { after: local_count(conn, table), error: format!("書き込み中のエラー: {m}(手元は元のまま)"), ..Default::default() });
            }
        }
        return Ok(());
    }
    put(&mut out.imported, table, imported);
    if skipped > 0 {
        put(&mut out.skipped, table, skipped);
    }
    let lots_after = lots_before.as_ref().and_then(|_| lot_numbers(conn, table));
    say(Report { imported: Some(imported), skipped: why, samples: &samples, after: local_count(conn, table), lots: lots_before.as_ref().zip(lots_after), ..Default::default() });
    log::info(NAME, &format!("{table}: {imported}件取り込み({skipped}件スキップ)"));
    Ok(())
}

// ------------------------------------------------------------------ 仕掛台帳
const BOX_CHOICE: &str = "仕掛ロット_2つ目";
const COURSE_UNKNOWN: &str = "仕掛ロット_コース不明";

fn course_source() -> String {
    columns_of("lots", "仕掛ロット").into_iter().find(|c| c.col == "設計_設備コース").map(|c| c.src).unwrap_or_default()
}

fn mark_course_unknown(conn: &Connection, lots: Option<&HashSet<String>>) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(e)?;
    match lots {
        None => {
            tx.execute(&format!("INSERT OR IGNORE INTO [{COURSE_UNKNOWN}] (ロット番号) SELECT DISTINCT ロット番号 FROM [仕掛ロット]"), []).map_err(e)?;
        }
        Some(l) => {
            let mut l: Vec<&String> = l.iter().collect();
            l.sort();
            for x in l {
                tx.execute(&format!("INSERT OR IGNORE INTO [{COURSE_UNKNOWN}] (ロット番号) VALUES (?)"), [x]).map_err(e)?;
            }
        }
    }
    tx.commit().map_err(e)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// 仕掛台帳の1表を取り込む(`path` は1つ目、`second` は2つ目のファイル)
pub fn import_lot_table(env: &Env<'_>, table: &str, path: &Path, second: Option<&Path>, range: (i64, i64), out: &mut Outcome) -> Result<(), String> {
    let conn = env.conn;
    log::info(NAME, &format!("仕掛台帳 取り込み: {} → {table}", sdb::file_name(path)));
    let second = second.filter(|s| !same_file(s, path));
    import_tables(env, path, "lots", &[table.to_string()], range, out)?;
    if out.count(table) == 0 {
        let why = if out.unreadable.iter().any(|t| t == table) { "ファイルを開けません" } else { "ファイルが0行です" };
        return first_unavailable(env, table, second, why, out);
    }
    fails::succeeded(conn, table).map_err(e)?;
    if table == "仕掛ロット" {
        conn.execute_batch(&format!("BEGIN; DELETE FROM [{BOX_CHOICE}]; DELETE FROM [{COURSE_UNKNOWN}]; COMMIT")).map_err(e)?;
        let have = sdb::columns(path, DATA["lot_source"].as_str().unwrap_or(""), false).unwrap_or_default();
        if !have.is_empty() && !have.contains(&course_source()) {
            mark_course_unknown(conn, None)?;
        }
    }
    if let Some(s) = second {
        merge_second_lot(env, table, s, out)?;
    }
    Ok(())
}

/// 1つ目を読めなかった。手元は入れ替えず、3回続いたときだけ2つ目から手元に無い分を足す
pub fn first_unavailable(env: &Env<'_>, table: &str, second: Option<&Path>, why: &str, out: &mut Outcome) -> Result<(), String> {
    const THRESHOLD: i64 = 3;
    let (count, counted) = fails::failed(env.conn, table, why, env.now).map_err(e)?;
    if let (Some(s), true) = (second, count >= THRESHOLD) {
        if !counted {
            return Ok(()); // 1分以内に続いた同じ失敗。2つ目はさっき見たばかり
        }
        out.warnings.push(format!("{table}: 第1パスが {count}回続けて読めていません({why})。手元は入れ替えず、手元に無い分だけ第2パス({})から足しました", s.display()));
        return merge_second_lot(env, table, s, out);
    }
    let rest = (THRESHOLD - count).max(0);
    out.warnings.push(format!("{table}: 第1パスを読めません({why}。{count}回目)。手元はそのまま{}",
        if second.is_some() { format!("、第2パスはまだ使いません(あと{rest}回続いたら、手元に無い分だけ第2パスから足します)") } else { "(第2パスは設定されていません)".into() }));
    Ok(())
}

/// 2つ目のファイルから、1つ目に無いものだけを手元に足す
fn merge_second_lot(env: &Env<'_>, table: &str, path: &Path, out: &mut Outcome) -> Result<(), String> {
    let (conn, diag) = (env.conn, env.diag);
    let key = DATA["merge_keys"][table].as_str().unwrap_or("").to_string();
    let rows = match sdb::read_table(path, DATA["lot_source"].as_str().unwrap_or("")) {
        Ok(r) => r,
        Err(m) => {
            out.unreadable.push(format!("{table}(2つ目)"));
            out.warnings.push(format!("{table}: 2つ目の置き場所のファイルを読めませんでした({m})"));
            diag.write(&format!("  [{table}] 2つ目 {} を読めません: {m}", path.display()));
            return Ok(());
        }
    };
    let columns = columns_of("lots", table);
    let have: HashSet<String> = select(conn, &format!("SELECT DISTINCT [{key}] AS k FROM [{table}]"), &[], &utf8).map_err(e)?.iter().map(|r| r.get("k").py_str()).collect();
    let sql = format!("INSERT OR IGNORE INTO [{table}] ({}) VALUES ({})", columns.iter().map(|c| format!("[{}]", c.col)).collect::<Vec<_>>().join(", "), vec!["?"; columns.len()].join(", "));
    let (mut added, mut keys) = (0i64, HashSet::new());
    let work = (|| -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        {
            let mut insert = tx.prepare(&sql)?;
            for row in &rows {
                let values: Vec<Value> = columns.iter().map(|c| convert(&c.conv, row.0.iter().find(|x| x.0 == c.src).map(|x| &x.1).unwrap_or(&Value::Null), env.now)).collect();
                let Some(k) = columns.iter().position(|c| c.col == key).map(|i| &values[i]).filter(|v| !matches!(v, Value::Null)).map(Value::py_str) else { continue };
                if strip(&k).is_empty() || have.contains(&k) {
                    continue;
                }
                let bind: Vec<Value> = values.into_iter().zip(&columns).map(|(v, c)| if matches!(v, Value::Null) { c.fallback.clone() } else { v }).collect();
                if insert.execute(params_from_iter(bind))? > 0 {
                    added += 1;
                    keys.insert(k);
                }
            }
        }
        tx.commit()
    })();
    if let Err(err) = work {
        let m = error_text(&err);
        log::error(NAME, &format!("{table}: 2つ目から足す途中でエラー {m}"));
        out.warnings.push(format!("{table}: 2つ目の置き場所から足せませんでした({m})"));
        return Ok(());
    }
    if table == "仕掛ロット" {
        let src = course_source();
        if !keys.is_empty() && rows.first().is_some_and(|r| !r.0.iter().any(|c| c.0 == src)) {
            mark_course_unknown(conn, Some(&keys))?; // 圧縮版から足したロットは BOX か決められない
        }
        collect_box_choices(env, &rows, out)?;
    }
    if added > 0 {
        let n = out.count(table) + added;
        put(&mut out.imported, table, n);
        out.notes.push(format!("{table}: 1つ目に無い{} {}件({}行)を2つ目の置き場所から足しました", if key == "受注番号" { "受注" } else { "ロット" }, comma(keys.len() as i64), comma(added)));
    }
    diag.write(&format!("  [{table}] ← 2つ目 {}({}) 1つ目に無い分 {added}行 を足した", sdb::file_name(path), path.parent().unwrap_or(Path::new("")).display()));
    log::info(NAME, &format!("{table}: 2つ目({})から {added}行 足しました", path.display()));
    Ok(())
}

/// BOX最終実績が空か HOT のロットについて、2つ目の BOX設計寸法を候補に控える
fn collect_box_choices(env: &Env<'_>, rows: &[Row], out: &mut Outcome) -> Result<(), String> {
    let conn = env.conn;
    const DIMS: [&str; 3] = ["板厚", "板幅", "板丈"];
    let missing = |d: &[&str]| d.iter().map(|x| format!("COALESCE([BOX最終実績_{x}], 0) <= 0")).collect::<Vec<_>>().join(" OR ");
    let coil = "(COALESCE([製造板丈], -1) = 0)";
    let need: HashSet<String> = select(conn, &format!("SELECT DISTINCT [ロット番号] AS k FROM [仕掛ロット] WHERE ({coil} AND ({})) OR (NOT {coil} AND ({})) \
         OR UPPER(TRIM(COALESCE([BOX最終実績_設備名], ''))) IN ('HOT')", missing(&DIMS[..2]), missing(&DIMS)), &[], &utf8).map_err(e)?.iter().map(|r| r.get("k").py_str()).collect();
    if need.is_empty() {
        return Ok(());
    }
    let lot_src = columns_of("lots", "仕掛ロット").into_iter().find(|c| c.col == "ロット番号").map(|c| c.src).unwrap_or_default();
    let get = |r: &Row, k: &str| r.0.iter().find(|c| c.0 == k).map(|c| c.1.clone()).unwrap_or(Value::Null);
    let mut seen: HashSet<String> = HashSet::new();
    let mut values: Vec<(String, String, String, [f64; 3])> = Vec::new();
    for r in rows {
        let lot = iv::to_text(&get(r, &lot_src));
        if lot.is_empty() || !need.contains(&lot) {
            continue;
        }
        let dims = DIMS.map(|d| iv::to_real(&get(r, &format!("BOX設計_{d}"))).unwrap_or(0.0));
        if !dims.iter().any(|v| *v > 0.0) {
            continue;
        }
        let (equipment, no) = (iv::to_text(&get(r, "BOX設計_設備名")), iv::to_text(&get(r, "BOX番号")));
        if seen.insert(format!("{lot}\u{1}{equipment}\u{1}{dims:?}")) {
            values.push((lot, no, equipment, dims));
        }
    }
    if values.is_empty() {
        return Ok(());
    }
    let work = (|| -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        for (lot, no, eq, d) in &values {
            tx.execute(&format!("INSERT INTO [{BOX_CHOICE}] (ロット番号, BOX番号, BOX設計_設備名, 板厚, 板幅, 板丈, 出どころ) VALUES (?, ?, ?, ?, ?, ?, 'BOX設計')"),
                       rusqlite::params![lot, no, eq, d[0], d[1], d[2]])?;
        }
        tx.commit()
    })();
    if let Err(err) = work {
        out.warnings.push(format!("仕掛ロット: 2つ目の BOX設計寸法の候補を控えられませんでした({})", error_text(&err)));
        return Ok(());
    }
    let lots = values.iter().map(|v| &v.0).collect::<HashSet<_>>().len() as i64;
    let n = values.len() as i64;
    out.notes.push(format!("仕掛ロット: BOX最終実績(板厚・板幅・板丈)が空か HOT のロット {}件に、2つ目の置き場所の BOX設計寸法 {}件を候補として控えました(ロット情報の画面で選べます)", comma(lots), comma(n)));
    env.diag.write(&format!("  [仕掛ロット] ← 2つ目 BOX最終実績が空か HOT のロット {lots}件 の候補 {n}件"));
    Ok(())
}

// ------------------------------------------------------------------ 実績(変わったものだけ)
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Patterns {
    pub imported: i64,
    pub updated: i64,
    pub removed: i64,
    pub unchanged: i64,
    pub skipped_reason: String,
    pub missing: bool,
    pub error: String,
}

impl Patterns {
    pub fn to_json(&self) -> J {
        json!({"imported": self.imported, "updated": self.updated, "removed": self.removed, "unchanged": self.unchanged,
               "skipped_reason": self.skipped_reason, "missing": self.missing, "error": self.error})
    }
}

/// 取り込み元と手元の値が同じか(共有の列は型が無く数が文字のことがある)
fn same_value(now: &Value, was: &Value) -> bool {
    let blank = |v: &Value| matches!(v, Value::Null) || matches!(v, Value::Text(s) if s.is_empty());
    if matches!(now, Value::Null) || matches!(was, Value::Null) {
        return blank(now) && blank(was);
    }
    let num = |v: &Value| match v { Value::Int(i) => Some(*i as f64), Value::Float(f) => Some(*f), Value::Bool(b) => Some(*b as i64 as f64), Value::Text(s) => py_float(s), _ => None };
    if now == was {
        return true;
    }
    match (num(now), num(was)) {
        (Some(a), Some(b)) => a == b,
        _ => now.py_str() == was.py_str(),
    }
}

fn unsent_why(conn: &Connection) -> String {
    let left = pt::pending(conn);
    if left.is_empty() {
        return String::new();
    }
    format!("まだ取り込み元へ送れていない実績があります({})", left.iter().map(|(k, n)| format!("{k}{n}件")).collect::<Vec<_>>().join("・"))
}

/// 取り込み元の実績を手元へ(足された・変わった・消えた実績だけ書く)
pub fn import_patterns(env: &Env<'_>, path: &Path) -> Result<Patterns, String> {
    let conn = env.conn;
    let mut out = Patterns { skipped_reason: unsent_why(conn), ..Default::default() };
    if !out.skipped_reason.is_empty() {
        return Ok(out);
    }
    let fail = |mut out: Patterns, m: String| { out.error = m; Ok(out) };
    let tables = match sdb::list_tables(path, true) {
        Ok(t) => t,
        Err(m) => {
            log::warn("packaging_tool.pattern_sync", &format!("実績を取り込めませんでした(共有を読めない。手元の実績は送り直しません): {m}"));
            return fail(out, m);
        }
    };
    if tables.is_empty() {
        return fail(out, format!("{} に表が1つもありません(作っている途中か、別のファイル)", sdb::file_name(path)));
    }
    let h = q(pt::HEADER);
    if !tables.iter().any(|t| t == pt::HEADER) {
        out.missing = true;
        let n = conn.execute(&format!("UPDATE {h} SET 取込元実績ID = NULL WHERE 取込元実績ID IS NOT NULL"), []).map_err(e)?;
        if n > 0 {
            log::once("packaging_tool.pattern_sync", &format!("実績の送り直し|{}", path.display()), "実績の送り直し",
                      &format!("取り込み元に実績の表がありません。手元の{n}件を送り直します({})", path.display()), 3600.0);
        }
        return Ok(out);
    }
    env.progress.step("共有の実績を読んでいます", 0, 0);
    let headers = match sdb::read_table(path, pt::HEADER) {
        Ok(r) => r,
        Err(m) => return fail(out, m),
    };
    env.progress.step(&format!("共有の実績 {}件と手元を比べています", headers.len()), 0, 0);
    let names: Vec<&str> = pt::HEADER_COLUMNS.iter().map(|c| c.0).collect();
    let get = |r: &Row, k: &str| r.0.iter().find(|c| c.0 == k).map(|c| c.1.clone()).unwrap_or(Value::Null);
    let mut order: Vec<i64> = Vec::new();
    let mut source: HashMap<i64, &Row> = HashMap::new();
    for r in &headers {
        let id = pt::pt_long(&get(r, "実績ID"));
        if id > 0 && source.insert(id, r).is_none() {
            order.push(id);
        }
    }
    let col = names.iter().map(|n| q(n)).collect::<Vec<_>>().join(", ");
    let mut local_order: Vec<i64> = Vec::new();
    let mut local: HashMap<i64, Row> = HashMap::new();
    for r in select(conn, &format!("SELECT 実績ID, 取込元実績ID, {col} FROM {h} WHERE 取込元実績ID IS NOT NULL"), &[], &utf8).map_err(e)? {
        let id = pt::pt_long(r.get("取込元実績ID"));
        if local.insert(id, r).is_none() {
            local_order.push(id);
        }
    }
    let added: Vec<i64> = order.iter().filter(|i| !local.contains_key(i)).copied().collect();
    let gone: Vec<i64> = local_order.iter().filter(|i| !source.contains_key(i)).copied().collect();
    let (mut renew, mut header_only) = (Vec::new(), Vec::new());
    for id in order.iter().filter(|i| local.contains_key(i)) {
        let diff: Vec<&str> = names.iter().filter(|n| !same_value(&get(source[id], n), local[id].get(n))).copied().collect();
        if diff.is_empty() {
            out.unchanged += 1;
        } else if diff == ["使用回数"] {
            header_only.push(*id);
        } else {
            renew.push(*id);
        }
    }
    if added.is_empty() && gone.is_empty() && renew.is_empty() && header_only.is_empty() {
        return Ok(out);
    }
    let mut need: Vec<i64> = added.iter().chain(&renew).copied().collect();
    need.sort();
    env.progress.step(&format!("変わった実績を書いています(足す・入れ直す {}件・消す {}件)", need.len(), gone.len()), 0, 0);
    let details = match read_details(path, &tables, &need, need.len() * 2 > source.len()) {
        Ok(d) => d,
        Err(m) => return fail(out, m),
    };
    let before = out.clone();
    let work = (|| -> rusqlite::Result<bool> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        out.skipped_reason = unsent_why(conn);
        if !out.skipped_reason.is_empty() {
            return Ok(false);
        }
        for id in gone.iter().chain(&renew) {
            let lid = local[id].get("実績ID");
            for (t, ..) in pt::DETAIL_TABLES {
                conn.execute(&format!("DELETE FROM {} WHERE 実績ID = ?", q(t)), [lid])?;
            }
            conn.execute(&format!("DELETE FROM {h} WHERE 実績ID = ?"), [lid])?;
        }
        out.removed = gone.len() as i64;
        for id in &header_only {
            conn.execute(&format!("UPDATE {h} SET 使用回数 = ? WHERE 実績ID = ?"), [&get(source[id], "使用回数"), local[id].get("実績ID")])?;
        }
        out.updated = header_only.len() as i64;
        let mut taken: HashSet<i64> = conn.prepare(&format!("SELECT 実績ID FROM {h}"))?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for id in &need {
            let free = !taken.contains(id);
            let mut cols: Vec<String> = Vec::new();
            let mut vals: Vec<Value> = Vec::new();
            if free {
                cols.push(q("実績ID"));
                vals.push(Value::Int(*id));
            }
            cols.extend(names.iter().map(|n| q(n)).chain([q("取込元実績ID"), q("使用回数未反映")]));
            vals.extend(names.iter().map(|n| get(source[id], n)).chain([Value::Int(*id), Value::Int(0)]));
            conn.execute(&format!("INSERT INTO {h} ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", ")), params_from_iter(vals))?;
            let lid = if free { *id } else { conn.last_insert_rowid() };
            taken.insert(lid);
            for (t, columns, _) in pt::DETAIL_TABLES {
                let sql = format!("INSERT INTO {} (\"実績ID\", {}) VALUES (?, {})", q(t), columns.iter().map(|c| q(c.0)).collect::<Vec<_>>().join(", "), vec!["?"; columns.len()].join(", "));
                let mut insert = conn.prepare_cached(&sql)?;
                for r in details.get(t).and_then(|d| d.get(id)).into_iter().flatten() {
                    insert.execute(params_from_iter([Value::Int(lid)].into_iter().chain(columns.iter().map(|c| get(r, c.0)))))?;
                }
            }
            out.imported += 1;
        }
        conn.execute_batch("COMMIT")?;
        Ok(true)
    })();
    if !conn.is_autocommit() {
        let _ = conn.execute_batch("ROLLBACK");
    }
    if let Err(err) = work {
        let m = error_text(&err);
        log::error("packaging_tool.pattern_sync", &format!("実績の取り込みに失敗しました(手元は元のまま): {m}"));
        return fail(Patterns { unchanged: before.unchanged, ..Default::default() }, m);
    }
    if out.skipped_reason.is_empty() {
        log::info("packaging_tool.pattern_sync", &format!("実績を取り込み直しました: 足した・入れ直した {}件 / 回数だけ直した {}件 / 消した {}件(変わらない {}件)", out.imported, out.updated, out.removed, out.unchanged));
    }
    Ok(out)
}

type Details = HashMap<&'static str, HashMap<i64, Vec<Row>>>;

fn read_details(path: &Path, tables: &[String], ids: &[i64], whole: bool) -> sdb::Source<Details> {
    let mut out = Details::new();
    let wanted: HashSet<i64> = ids.iter().copied().collect();
    if ids.is_empty() {
        return Ok(out);
    }
    for (t, ..) in pt::DETAIL_TABLES {
        if !tables.iter().any(|x| x == t) {
            continue;
        }
        let rows = if whole {
            sdb::read_table(path, t)?
        } else {
            let mut all = Vec::new();
            for chunk in ids.chunks(400) {
                all.extend(sdb::read_query(path, &format!("SELECT * FROM {} WHERE CAST(実績ID AS INTEGER) IN ({}) ORDER BY rowid", q(t), vec!["?"; chunk.len()].join(", ")),
                                           &chunk.iter().map(|i| Value::Int(*i)).collect::<Vec<_>>())?);
            }
            all
        };
        let found = out.entry(t).or_default();
        for r in rows {
            let id = r.0.iter().find(|c| c.0 == "実績ID").map(|c| pt::pt_long(&c.1)).unwrap_or(0);
            if wanted.contains(&id) {
                found.entry(id).or_default().push(r);
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ Python からの頼み
struct Tell<'a>(&'a dyn Fn(J));
impl Progress for Tell<'_> {
    fn notify(&self, pct: i64, message: &str, ok: bool) {
        (self.0)(json!({"pct": pct, "message": message, "ok": ok}));
    }
    fn step(&self, text: &str, done: i64, total: i64) {
        (self.0)(json!({"step": text, "done": done, "total": total}));
    }
}

/// 取り込みの頼みなら、して答える(ほかの頼みは None)
pub fn ask(conn: &Connection, what: &str, b: &J, tell: &dyn Fn(J)) -> Option<Result<J, String>> {
    let s = |k: &str| b[k].as_str().unwrap_or("");
    if !["import_tables", "import_lot", "lot_unavailable", "import_patterns"].contains(&what) {
        return None;
    }
    if what != "import_patterns" {
        // **仕掛台帳は手元へ写してから読む**(共有の上で直接開かない)。置き場所が分からなければ取り込まない
        let Some(folders) = b["ledger"]["folders"].as_array() else { return Some(Err("仕掛台帳の置き場所が分かりません".into())) };
        sdb::set_ledger_places(Some(sdb::LedgerPlaces {
            folders: folders.iter().filter_map(J::as_str).map(PathBuf::from).collect(),
            stems: strings(&b["ledger"]["stems"]).iter().map(|x| x.to_string()).collect(),
        }));
    }
    let diag = Diag { path: Some(PathBuf::from(s("diag"))).filter(|p| !p.as_os_str().is_empty()), ..Default::default() };
    let progress = Tell(tell);
    let env = Env { conn, diag: &diag, progress: &progress, now: s("now") };
    let path = Path::new(s("path"));
    let second = Some(PathBuf::from(s("second"))).filter(|p| !p.as_os_str().is_empty());
    let range = (b["range"][0].as_i64().unwrap_or(0), b["range"][1].as_i64().unwrap_or(100));
    let mut out = Outcome::default();
    let done = match what {
        "import_patterns" => return Some(import_patterns(&env, path).map(|p| p.to_json())),
        "import_tables" => {
            let tables: Vec<String> = strings(&b["tables"]).iter().map(|t| t.to_string()).collect();
            import_tables(&env, path, s("group"), &tables, range, &mut out)
        }
        "import_lot" => import_lot_table(&env, s("table"), path, second.as_deref(), range, &mut out),
        _ => first_unavailable(&env, s("table"), second.as_deref(), s("why"), &mut out),
    };
    Some(done.map(|_| out.to_json()))
}
