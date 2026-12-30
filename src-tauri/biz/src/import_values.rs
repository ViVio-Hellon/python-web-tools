//! 取り込みの値の読み替え(土1。元: `packaging_tool/import_specs.py` の `_text`〜`to_datetime_text`)。
//!
//! VBA・Access の読み方に合わせた決まり: 整数は切り捨てて読む(`to_int`)・`CLng` は銀行丸め・
//! 空欄の有効は 1・読めない日時はそのまま持つ。Python の `float()`・`str()`・`round()` の答えに1つずつ合わせる。

use crate::pynum::{digit, py_float, strip, Value};

/// 整数の答え。Python の int は桁に上限が無いので、i64 に入らないものは10進の文字で持つ
#[derive(Debug, Clone, PartialEq)]
pub enum Int {
    Small(i64),
    Big(String),
}

fn int_of(v: f64) -> Int {
    // v は整数の値(切り捨て・丸めのあと)。i64 に入るならそのまま
    // i64 に入る範囲(-2^63 ≦ v < 2^63)
    if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&v) {
        Int::Small(v as i64)
    } else {
        // Rust の {:.0} は f64 の値を正確に10進で書く(Python の int(float) と同じ桁)
        Int::Big(format!("{:.0}", v))
    }
}

/// `_text`: どんな値でも文字列にそろえる。bytes は CP932 で読めればそちら、だめなら UTF-8(読めない字は置き換え)
pub fn _text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Blob(b) => match cp932(b) {
            Some(text) => strip(&text).to_string(),
            None => strip(&String::from_utf8_lossy(b)).to_string(),
        },
        other => strip(&other.py_str()).to_string(),
    }
}

/// Python の `bytes.decode("cp932")`。読めなければ None。
/// 2バイトの字は encoding_rs の Shift_JIS(CP932 と同じ表)で読み、1バイトの 0x80・0xA0・0xFD〜0xFF は
/// Python の表と同じ字にする(encoding_rs はそこを読めない字にする)
fn cp932(b: &[u8]) -> Option<String> {
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let single = match c {
            0x80 => Some('\u{0080}'),
            0xA0 => Some('\u{F8F0}'),
            0xFD => Some('\u{F8F1}'),
            0xFE => Some('\u{F8F2}'),
            0xFF => Some('\u{F8F3}'),
            _ => None,
        };
        if let Some(ch) = single {
            out.push(ch);
            i += 1;
            continue;
        }
        let len = if c < 0x80 || (0xA1..=0xDF).contains(&c) { 1 } else { 2 };
        let part = b.get(i..i + len)?;
        let (text, bad) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(part);
        if bad || text.chars().count() != 1 {
            return None;
        }
        out.push_str(&text);
        i += len;
    }
    Some(out)
}

pub fn to_int(value: &Value) -> Option<Int> {
    let text = _text(value);
    if text.is_empty() {
        return None;
    }
    let v = py_float(&text)?;
    if !v.is_finite() {
        return None; // OverflowError(無限大)・ValueError(非数)
    }
    Some(int_of(v.trunc()))
}

pub fn to_real(value: &Value) -> Option<f64> {
    let text = _text(value);
    if text.is_empty() {
        return None;
    }
    py_float(&text).filter(|v| v.is_finite())
}

/// 整数はそのまま整数、小数は小数のまま
#[derive(Debug, Clone, PartialEq)]
pub enum Number {
    Int(Int),
    Real(f64),
}

pub fn to_number(value: &Value) -> Option<Number> {
    let v = to_real(value)?;
    Some(if v.fract() == 0.0 { Number::Int(int_of(v)) } else { Number::Real(v) })
}

/// VBA の `CLng(Val(x))`: いちばん近い整数。ちょうど .5 は偶数の側。読めなければ 0
pub fn clng(value: &Value) -> Int {
    to_real(value).map(|v| int_of(v.round_ties_even())).unwrap_or(Int::Small(0))
}

pub fn to_text(value: &Value) -> String {
    _text(value)
}

/// Python の `str.casefold()` のうち、ここで比べる語に効くもの
fn casefold(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            'ſ' => vec!['s'],
            'ß' | 'ẞ' => vec!['s', 's'],
            other => other.to_lowercase().collect(),
        })
        .collect()
}

/// Yes/No を 0/1 にそろえる。**空欄は 1(有効)**
pub fn to_flag(value: &Value) -> i64 {
    let text = casefold(&_text(value));
    if text.is_empty() {
        return 1;
    }
    match text.as_str() {
        "0" | "false" | "no" | "n" | "×" | "x" | "無効" | "off" => 0,
        _ => 1,
    }
}

/// `strptime` の数字の欄(1〜max 桁の ASCII 数字)
fn field(s: &[char], i: &mut usize, max: usize) -> Option<u32> {
    let from = *i;
    let mut n = 0u32;
    while *i < s.len() && *i - from < max {
        match digit(s[*i]) {
            Some(d) => n = n * 10 + d as u32,
            None => break,
        }
        *i += 1;
    }
    (*i > from).then_some(n)
}

fn days_in(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

/// `datetime.strptime(text, fmt)`。fmt は日付の区切り(`-`・`/`)・日付と時刻の区切り(None で日付だけ)
fn parse(text: &str, date_sep: u8, time_sep: Option<u8>) -> Option<String> {
    // `\d` は全角などの数字も読む(Python の str の正規表現)
    let s: Vec<char> = text.chars().collect();
    let s = &s[..];
    let mut i = 0;
    // %Y はちょうど4桁(Python の正規表現 `\d\d\d\d`)
    let from = i;
    let year = field(s, &mut i, 4)?;
    if i - from != 4 {
        return None;
    }
    let expect = |i: &mut usize, c: u8| -> Option<()> {
        (s.get(*i) == Some(&(c as char))).then(|| *i += 1)
    };
    expect(&mut i, date_sep)?;
    let month = field(s, &mut i, 2)?;
    expect(&mut i, date_sep)?;
    // %d は「空白+1桁」も受ける(` [1-9]`)
    let day = if s.get(i) == Some(&' ') && s.get(i + 1).and_then(|c| digit(*c)).is_some_and(|d| d > 0)
        && !s.get(i + 2).is_some_and(|c| digit(*c).is_some())
    {
        i += 2;
        digit(s[i - 1]).unwrap() as u32
    } else {
        field(s, &mut i, 2)?
    };
    let (mut hh, mut mm, mut ss) = (0, 0, 0);
    if let Some(sep) = time_sep {
        expect(&mut i, sep)?;
        hh = field(s, &mut i, 2)?;
        expect(&mut i, b':')?;
        mm = field(s, &mut i, 2)?;
        expect(&mut i, b':')?;
        ss = field(s, &mut i, 2)?;
    }
    if i != s.len() || year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in(year, month) {
        return None;
    }
    if hh > 23 || mm > 59 || ss > 61 {
        return None;
    }
    if ss > 59 {
        return None; // strptime は 60・61 を受けるが、datetime が断る
    }
    Some(format!("{year:04}-{month:02}-{day:02} {hh:02}:{mm:02}:{ss:02}"))
}

/// 日時を ISO8601 へそろえる。読めない形はそのまま持つ
pub fn to_datetime_text(value: &Value) -> Option<String> {
    let text = _text(value);
    if text.is_empty() {
        return None;
    }
    let tries: [(u8, Option<u8>); 5] = [(b'-', Some(b' ')), (b'/', Some(b' ')), (b'/', None), (b'-', None), (b'-', Some(b'T'))];
    for (d, t) in tries {
        if let Some(out) = parse(&text, d, t) {
            return Some(out);
        }
    }
    Some(text)
}
