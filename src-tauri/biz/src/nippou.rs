//! 業11 の部品: 日報の明細の読み方と「終わった」の判定(元: `packaging_tool/nippou_done.py` の
//! `read_rows`・`_test_pages`・`finished_after`)。
//!
//! 予定ロットを作業済みにする書き込み(`lot_plans.finish_auto`)は予定ロットの表(業3 の持ち物)に書くので、
//! 画面につなぐのは業3 と同じ版にする(docs/Rust移行台帳.md)。ここは読むだけ。
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::pynum::{self, Value};
use crate::source_db::{self, quote_identifier as q};

pub const FILE_NAMES: [&str; 2] = ["日報データ.sqlite3", "日報管理.sqlite3"];
pub const PAGE_COLUMNS: [&str; 2] = ["頁", "ページ"];
pub const TEST_COLUMN: &str = "テスト";
pub const SENDER: &str = "日報(自動)";
pub const INTERVAL_SEC: u64 = 300;
pub const LOOKBACK_DAYS: i64 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: (String, i64, i64, i64),
    pub lot: String,
    pub worked: bool,
    pub where_: String,
}

fn nfkc(s: &str) -> String {
    s.nfkc().collect()
}

/// Python の `str(値)`
fn py_str(v: &Value) -> String {
    v.py_str()
}

/// `str(値 or "")`
fn text_or_empty(v: &Value) -> String {
    if v.truthy() { v.py_str() } else { String::new() }
}

pub fn norm_lot(v: &Value) -> String {
    let s = if matches!(v, Value::Null) { String::new() } else { py_str(v) };
    pynum::strip(&nfkc(&s)).to_uppercase()
}

fn num(v: &Value) -> i64 {
    let text = nfkc(&text_or_empty(v));
    let mut n: i64 = 0;
    let mut any = false;
    for c in text.chars() {
        if let Some(d) = pynum::digit(c) {
            any = true;
            n = n.saturating_mul(10).saturating_add(d as i64);
        }
    }
    if any { n } else { 0 }
}

fn date(v: &Value) -> String {
    let raw = pynum::strip(&nfkc(&text_or_empty(v))).replace('/', "-");
    let chars: Vec<char> = raw.chars().collect();
    let digits = |from: usize, min: usize, max: usize| -> Option<(String, usize)> {
        let mut i = from;
        while i < chars.len() && i - from < max && pynum::digit(chars[i]).is_some() {
            i += 1;
        }
        (i - from >= min).then(|| (chars[from..i].iter().collect(), i))
    };
    let as_int = |s: &str| s.chars().fold(0i64, |n, c| n * 10 + pynum::digit(c).unwrap_or(0) as i64);
    let parsed = (|| {
        let (y, i) = digits(0, 4, 4)?;
        if chars.get(i) != Some(&'-') {
            return None;
        }
        // `\d{1,2}` は貪欲。3桁目が数字でも2桁で切る(Python の re と同じ)
        let (m, j) = digits(i + 1, 1, 2)?;
        if chars.get(j) != Some(&'-') {
            return None;
        }
        let (d, _) = digits(j + 1, 1, 2)?;
        Some(format!("{y}-{:02}-{:02}", as_int(&m), as_int(&d)))
    })();
    parsed.unwrap_or_else(|| chars.iter().take(10).collect())
}

fn filled(values: &[&Value]) -> bool {
    values.iter().any(|v| !pynum::strip(&text_or_empty(v)).is_empty())
}

/// 日報データのファイル(置き場所がファイルならそのまま)
pub fn find_file(folder: Option<&Path>) -> Option<PathBuf> {
    let folder = folder?;
    if folder.is_file() {
        return Some(folder.to_path_buf());
    }
    FILE_NAMES.iter().map(|n| folder.join(n)).find(|p| p.is_file())
}

fn test_pages(path: &Path, line: &str) -> HashSet<(String, String, i64)> {
    let header = format!("T_日報ヘッダー_{line}");
    let read = || -> source_db::Source<HashSet<(String, String, i64)>> {
        let cols = source_db::columns(path, &header, false)?;
        let Some(page) = PAGE_COLUMNS.iter().find(|c| cols.iter().any(|x| x == *c)) else { return Ok(HashSet::new()) };
        if !cols.iter().any(|x| x == TEST_COLUMN) {
            return Ok(HashSet::new());
        }
        let rows = source_db::read_query(path, &format!("SELECT 報告日, 直, {} AS p FROM {} WHERE COALESCE({}, '') <> ''", q(page), q(&header), q(TEST_COLUMN)), &[])?;
        Ok(rows.iter().map(|r| (date(r.get("報告日")), py_str(r.get("直")), num(r.get("p")))).collect())
    };
    read().unwrap_or_default()
}

/// そのラインの明細(入力の順)。表が無ければ空。読めなければ Err(Python の `SourceError`)
pub fn read_rows(path: &Path, line: &str, since: &str) -> source_db::Source<Vec<Row>> {
    let detail = format!("T_日報明細_{line}");
    let cols = source_db::columns(path, &detail, true)?;
    if cols.is_empty() {
        return Ok(Vec::new());
    }
    let Some(page) = PAGE_COLUMNS.iter().find(|c| cols.iter().any(|x| x == *c)).copied() else { return Ok(Vec::new()) };
    if !cols.iter().any(|x| x == "LOT") {
        return Ok(Vec::new());
    }
    let wanted = ["報告日", "直", page, "行番号", "LOT", "KZ", "KH", "SZ", "SH", "MAI"];
    let select = wanted.iter().map(|c| if cols.iter().any(|x| x == c) { q(c) } else { format!("'' AS {}", q(c)) }).collect::<Vec<_>>().join(", ");
    let rows = source_db::read_query(path, &format!("SELECT {select} FROM {}", q(&detail)), &[])?;
    let tests = test_pages(path, line);
    let mut out = Vec::new();
    for r in &rows {
        let day = date(r.get("報告日"));
        if day.as_str() < since {
            continue;
        }
        let key = (day.clone(), num(r.get("直")), num(r.get(page)), num(r.get("行番号")));
        if tests.contains(&(day.clone(), py_str(r.get("直")), num(r.get(page)))) {
            continue;
        }
        let lot = norm_lot(r.get("LOT"));
        if lot.is_empty() {
            continue;
        }
        let worked = filled(&[r.get("KZ"), r.get("SZ"), r.get("MAI")]);
        let where_ = format!("{day} {} {}頁 {}行", py_str(r.get("直")), num(r.get(page)), num(r.get("行番号")));
        out.push(Row { key, lot, worked, where_ });
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

/// `lot` の作業した行より後に別のロットの行があれば (その lot の最後の行, 後の行)
pub fn finished_after<'a>(rows: &'a [Row], lot: &str) -> Option<(&'a Row, &'a Row)> {
    let target = norm_lot(&Value::Text(lot.to_string()));
    let mine: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| r.lot == target).map(|(i, _)| i).collect();
    if mine.is_empty() || !mine.iter().any(|i| rows[*i].worked) {
        return None;
    }
    let last = *mine.last()?;
    let after = rows[last + 1..].iter().find(|r| r.lot != target)?;
    Some((&rows[last], after))
}
