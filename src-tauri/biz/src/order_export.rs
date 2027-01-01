//! 業8 の部品: 発注データの CSV(元: `packaging_tool/order_export.py`)。1文字ずつ Python と同じ(BOM 付き UTF-8・CRLF)
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use rusqlite::Connection;

use crate::import_values::{to_datetime_text, to_number, Int, Number};
use crate::pynum::{digit, is_space, repr, strip, Value};
use crate::sqlite_toolkit::{error_text, select, utf8, Row};

pub const TABLE: &str = "資材パレット注文管理";
pub const ROW_COLUMNS: [&str; 21] = ["登録日時", "LotNo", "品名", "発注コード", "単位", "材質", "調質", "厚", "幅", "丈", "用途コード", "納入先", "発注数",
    "取り消し済", "取り消し日時", "確認済み", "確認日時", "送信端末", "発注キー", "受注番号", "ロットの受注"];
pub const EXCEL_TEXT_COLUMNS: [&str; 8] = ["LotNo", "発注コード", "材質", "調質", "用途コード", "発注キー", "受注番号", "ロットの受注"];
pub const SUMMARY_COLUMNS: [&str; 8] = ["サイズ", "パレット幅", "パレット丈", "発注コード", "単位", "発注数の合計", "件数", "品名(例)"];

fn num_text(n: &Number) -> String {
    match n {
        Number::Int(Int::Small(i)) => i.to_string(),
        Number::Int(Int::Big(s)) => s.clone(),
        Number::Real(f) => repr(*f),
    }
}

fn num_f(n: &Number) -> f64 {
    num_text(n).parse().unwrap_or(0.0)
}

/// 品名の末尾のパレット寸法 (幅, 丈)
pub fn pallet_size(hinmei: &str) -> Option<(Number, Number)> {
    let c: Vec<char> = strip(hinmei).chars().collect();
    let at = c.iter().rposition(|x| matches!(x, 'x' | 'X' | 'ｘ' | 'Ｘ' | '×'))?;
    let mut b = at + 1;
    while b < c.len() && is_space(c[b]) {
        b += 1;
    }
    let second = &c[b..];
    let mut dots = second.split(|x| *x == '.');
    let digits = |p: Option<&[char]>| p.is_some_and(|p| !p.is_empty() && p.iter().all(|x| digit(*x).is_some()));
    if !digits(dots.next()) || (second.contains(&'.') && !digits(dots.next())) || dots.next().is_some() {
        return None;
    }
    let mut end = at;
    while end > 0 && is_space(c[end - 1]) {
        end -= 1;
    }
    let back = |mut i: usize| { while i > 0 && digit(c[i - 1]).is_some() { i -= 1; } i };
    let mut start = back(end);
    if start == end {
        return None;
    }
    if start > 1 && c[start - 1] == '.' && back(start - 1) < start - 1 {
        start = back(start - 1);
    }
    let num = |s: &[char]| to_number(&Value::Text(s.iter().collect()));
    Some((num(&c[start..end])?, num(second)?))
}

/// 画面の日付(YYYY-MM-DD)
pub fn parse_day(text: &str) -> Option<NaiveDate> {
    let p: Vec<&str> = strip(text).split('-').collect();
    let n = |s: &str, lo: usize, hi: usize| -> Option<u32> {
        let c = s.chars().count();
        if c < lo || c > hi { return None; }
        s.chars().try_fold(0u32, |a, x| digit(x).map(|d| a * 10 + d as u32))
    };
    if p.len() != 3 {
        return None;
    }
    NaiveDate::from_ymd_opt(n(p[0], 4, 4)? as i32, n(p[1], 1, 2)?, n(p[2], 1, 2)?)
}

fn cell(v: &Value) -> String {
    if matches!(v, Value::Null) { String::new() } else { v.py_str() }
}

/// Excel が文字のまま出すセル(`="058901"`)
pub fn excel_text(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!("=\"{}\"", text.replace('"', "\"\"")) }
}

fn t(r: &Row, k: &str) -> String {
    strip(&r.get(k).text_or_empty()).to_string()
}

#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    pub lines: Vec<Vec<String>>,
    pub counted: usize,
    pub cancelled: usize,
    pub unconfirmed: usize,
    pub no_qty: usize,
}

const SCALE: u32 = 12;

/// 10進の文字をそのまま足すための整数(小数12桁)
fn decimal(text: &str) -> i128 {
    let text = match text.split_once('e') {
        Some(_) => format!("{:.12}", text.parse::<f64>().unwrap_or(0.0)),
        None => text.to_string(),
    };
    let neg = text.starts_with('-');
    let (a, b) = text.trim_start_matches('-').split_once('.').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((text.trim_start_matches('-').to_string(), String::new()));
    let frac: String = b.chars().chain(std::iter::repeat('0')).take(SCALE as usize).collect();
    let n = a.parse::<i128>().unwrap_or(0) * 10i128.pow(SCALE) + frac.parse::<i128>().unwrap_or(0);
    if neg { -n } else { n }
}

fn decimal_text(n: i128) -> String {
    let one = 10i128.pow(SCALE);
    let (a, b) = (n.abs() / one, n.abs() % one);
    let sign = if n < 0 { "-" } else { "" };
    if b == 0 { format!("{sign}{a}") } else { format!("{sign}{a}.{}", format!("{b:012}").trim_end_matches('0')) }
}

/// サイズ × 発注コード × 単位 ごとの発注数の合計(倉庫が確認したものだけ)
pub fn summarize(rows: &[Row]) -> Summary {
    struct G { label: String, code: String, unit: String, size: Option<(Number, Number)>, total: i128, count: usize, example: String }
    let mut got = Summary::default();
    let mut groups: Vec<G> = Vec::new();
    for r in rows {
        if t(r, "取り消し済") == "1" {
            got.cancelled += 1;
            continue;
        }
        if t(r, "確認済み") != "1" {
            got.unconfirmed += 1;
            continue;
        }
        let qty = match to_number(r.get("発注数")) {
            Some(q) if num_f(&q) != 0.0 => q,
            _ => {
                got.no_qty += 1;
                continue;
            }
        };
        let hinmei = t(r, "品名");
        let size = pallet_size(&hinmei);
        let label = size.as_ref().map(|(a, b)| format!("{}x{}", num_text(a), num_text(b))).unwrap_or_else(|| hinmei.clone());
        let (code, unit) = (t(r, "発注コード"), t(r, "単位"));
        let at = groups.iter().position(|g| g.label == label && g.code == code && g.unit == unit).unwrap_or_else(|| {
            groups.push(G { label, code, unit, size, total: 0, count: 0, example: hinmei });
            groups.len() - 1
        });
        groups[at].total += decimal(&num_text(&qty));
        groups[at].count += 1;
        got.counted += 1;
    }
    let key = |g: &G| g.size.as_ref().map(|(a, b)| (num_f(a), num_f(b))).unwrap_or((0.0, 0.0));
    groups.sort_by(|a, b| {
        a.size.is_none().cmp(&b.size.is_none())
            .then(key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| (&a.label, &a.code, &a.unit).cmp(&(&b.label, &b.code, &b.unit)))
    });
    for g in groups {
        let (w, l) = g.size.as_ref().map(|(a, b)| (num_text(a), num_text(b))).unwrap_or_default();
        got.lines.push(vec![g.label, w, l, g.code, g.unit, decimal_text(g.total), g.count.to_string(), g.example]);
    }
    got
}

fn csv_line(fields: &[String]) -> String {
    let each: Vec<String> = fields.iter().map(|f| if f.contains([',', '"', '\r', '\n']) { format!("\"{}\"", f.replace('"', "\"\"")) } else { f.clone() }).collect();
    each.join(",") + "\r\n"
}

/// Python の `str(OSError)`
pub fn py_os_error(err: &std::io::Error, path: &Path, opening: bool) -> String {
    let text = err.to_string();
    let msg = text.rsplit_once(" (os error").map(|x| x.0).unwrap_or(&text).to_string();
    let shown = crate::pyjson::py_repr_str(&path.to_string_lossy());
    let code = err.raw_os_error().unwrap_or(0);
    if cfg!(windows) && opening {
        // 開くときの失敗は、Python は C の番号(errno)で言う
        let (n, m) = match code { 2 | 3 => (2, "No such file or directory"), _ => (13, "Permission denied") };
        return format!("[Errno {n}] {m}: {shown}");
    }
    if cfg!(windows) { format!("[WinError {code}] {}: {shown}", msg.trim_end_matches(['.', ' ', '\r', '\n'])) } else { format!("[Errno {code}] {msg}: {shown}") }
}

pub struct Exported {
    pub ok: bool,
    pub message: String,
    pub path: Option<PathBuf>,
}

/// CSV を書く。`path` は書いた場所
pub fn export(conn: &Connection, kind: &str, start: NaiveDate, end: NaiveDate, folder: &Path, now: &NaiveDateTime) -> Result<Exported, String> {
    let no = |m: String| Ok(Exported { ok: false, message: m, path: None });
    let head = match kind { "summary" => "発注集計", "rows" => "発注データ", _ => return no("出すものを選んでください。".into()) };
    if start > end {
        return no("開始日が終了日より後になっています。".into());
    }
    let (mut rows, mut unreadable) = (Vec::new(), 0);
    for r in select(conn, &format!("SELECT * FROM [{TABLE}] ORDER BY 登録日時, 管理番号"), &[], &utf8).map_err(|e| error_text(&e))? {
        let day = to_datetime_text(r.get("登録日時")).and_then(|x| parse_day(&x.chars().take(10).collect::<String>()));
        match day {
            None => unreadable += 1,
            Some(d) if start <= d && d <= end => rows.push(r),
            _ => {}
        }
    }
    let period = format!("{}〜{}", start.format("%Y/%m/%d"), end.format("%Y/%m/%d"));
    let mut text = String::from("\u{feff}");
    let titles = |c: &[&str]| csv_line(&c.iter().map(|x| x.to_string()).collect::<Vec<_>>());
    let mut notes = Vec::new();
    if kind == "summary" {
        let s = summarize(&rows);
        text.push_str(&titles(&SUMMARY_COLUMNS));
        for line in &s.lines {
            text.push_str(&csv_line(&line.iter().enumerate().map(|(i, v)| if i == 3 { excel_text(v) } else { v.clone() }).collect::<Vec<_>>()));
        }
        notes.push(format!("{period} の倉庫が確認した発注 {}件を、{}行にまとめました", s.counted, s.lines.len()));
        if s.unconfirmed > 0 {
            notes.push(format!("倉庫がまだ確認していない {}件は数えていません", s.unconfirmed));
        }
        if s.cancelled > 0 {
            notes.push(format!("取り消した {}件は数えていません", s.cancelled));
        }
        if s.no_qty > 0 {
            notes.push(format!("発注数が 0 か空(EX など)の {}件は数えていません", s.no_qty));
        }
    } else {
        text.push_str(&titles(&ROW_COLUMNS));
        for r in &rows {
            text.push_str(&csv_line(&ROW_COLUMNS.iter().map(|c| { let v = cell(r.get(c)); if EXCEL_TEXT_COLUMNS.contains(c) { excel_text(&v) } else { v } }).collect::<Vec<_>>()));
        }
        notes.push(format!("{period} の発注 {}件を出しました(取り消したものも含みます)", rows.len()));
    }
    if unreadable > 0 {
        notes.push(format!("登録日時が読めない {unreadable}件は入っていません"));
    }
    let path = folder.join(format!("{head}_{}-{}_{}.csv", start.format("%Y%m%d"), end.format("%Y%m%d"), now.format("%Y%m%d_%H%M%S")));
    let wrote = std::fs::create_dir_all(folder).map_err(|e| py_os_error(&e, folder, false)).and_then(|_| std::fs::write(&path, text).map_err(|e| py_os_error(&e, &path, true)));
    if let Err(m) = wrote {
        return no(format!("{} に書き出せませんでした({m})。設定タブの「発注CSVの出力先」を確かめてください。", folder.display()));
    }
    Ok(Exported { ok: true, message: format!("{}。\n出力先: {}", notes.join("。"), path.display()), path: Some(path) })
}
