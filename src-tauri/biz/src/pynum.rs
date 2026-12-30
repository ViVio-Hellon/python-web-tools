//! 値の形と、Python の数の読み方・書き方。
//!
//! 丸めは「Python がこう読んで、こう書いた」ものの上に乗っているので、`float()`・`repr()`・`%.15g` を
//! 同じ答えになるように移す(Rust の `parse`・`to_string` とは、指数の書き方・全角数字・`_` の扱いが違う)。

use crate::nd_table::ND_ZEROS;

/// 数にできない(Python なら例外になる所)。無限大・桁あふれ・CDbl に数でない文字を渡した など
#[derive(Debug, Clone, PartialEq)]
pub struct NumError(pub &'static str);

impl std::fmt::Display for NumError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for NumError {}

pub type Num<T> = Result<T, NumError>;

/// DB・画面から来る値(Python の None / bool / int / float / str / bytes)
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Text(s.to_string())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Text(s)
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Float(v)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}

impl Value {
    /// Python の `str(value)`
    pub fn py_str(&self) -> String {
        match self {
            Value::Null => "None".into(),
            Value::Bool(b) => if *b { "True" } else { "False" }.into(),
            Value::Int(i) => i.to_string(),
            Value::Float(v) => repr(*v),
            Value::Text(s) => s.clone(),
            Value::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        }
    }

    /// Python の真偽(0・空文字・None は偽)
    pub fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Float(v) => *v != 0.0,
            Value::Text(s) => !s.is_empty(),
            Value::Blob(b) => !b.is_empty(),
        }
    }

    /// `str(value or "")`
    pub fn text_or_empty(&self) -> String {
        if self.truthy() { self.py_str() } else { String::new() }
    }
}

/// Python の `str.isspace` にあたる空白(Rust の `is_whitespace` に U+001C〜1F を足したもの)
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python の `str.strip()`
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// 10進の数字なら 0〜9(全角なども。Python の `\d` と同じ範囲)
pub fn digit(c: char) -> Option<u8> {
    if c.is_ascii_digit() {
        return Some(c as u8 - b'0');
    }
    let code = c as u32;
    if code < 0x80 {
        return None;
    }
    let i = ND_ZEROS.partition_point(|z| *z <= code);
    let zero = ND_ZEROS[i.checked_sub(1)?];
    (code - zero < 10).then(|| (code - zero) as u8)
}

/// 先頭から数として読める部分 `^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?`。無ければ None
pub fn leading_number(s: &str, ascii_only: bool) -> Option<f64> {
    let chars: Vec<char> = s.chars().collect();
    let at = |i: usize| -> Option<u8> {
        let c = *chars.get(i)?;
        if ascii_only && !c.is_ascii() { None } else { digit(c) }
    };
    let mut out = String::new();
    let mut i = 0;
    if let Some(c @ ('+' | '-')) = chars.first() {
        out.push(*c);
        i = 1;
    }
    let run = |i: &mut usize, out: &mut String| {
        let from = *i;
        while let Some(d) = at(*i) {
            out.push((b'0' + d) as char);
            *i += 1;
        }
        *i - from
    };
    let whole = run(&mut i, &mut out);
    if chars.get(i) == Some(&'.') {
        let (mark, len) = (i, out.len());
        out.push('.');
        i += 1;
        let frac = run(&mut i, &mut out);
        if whole == 0 && frac == 0 {
            return None;
        }
        if frac == 0 {
            // "12." は 12 と同じ
            out.truncate(len);
            i = mark + 1;
        }
    } else if whole == 0 {
        return None;
    }
    if matches!(chars.get(i), Some('e' | 'E')) {
        let mut j = i + 1;
        let mut exp = String::from("e");
        if let Some(c @ ('+' | '-')) = chars.get(j) {
            exp.push(*c);
            j += 1;
        }
        if run(&mut j, &mut exp) > 0 {
            out.push_str(&exp);
        }
    }
    out.parse().ok()
}

/// Python の `float(text)`。読めなければ None
pub fn py_float(text: &str) -> Option<f64> {
    let s: String = strip(text).chars().map(|c| digit(c).map_or(c, |d| (b'0' + d) as char)).collect();
    if !s.is_ascii() {
        return None;
    }
    let (sign, body) = match s.as_bytes().first()? {
        b'-' => (-1.0, &s[1..]),
        b'+' => (1.0, &s[1..]),
        _ => (1.0, &s[..]),
    };
    match body.to_ascii_lowercase().as_str() {
        "inf" | "infinity" => return Some(sign * f64::INFINITY),
        "nan" => return Some(f64::NAN),
        _ => {}
    }
    // `_` は数字と数字の間だけ
    let b = body.as_bytes();
    for (i, c) in b.iter().enumerate() {
        match c {
            b'_' => {
                let side = |k: Option<usize>| k.and_then(|k| b.get(k)).is_some_and(u8::is_ascii_digit);
                if !side(i.checked_sub(1)) || !side(Some(i + 1)) {
                    return None;
                }
            }
            b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-' => {}
            _ => return None,
        }
    }
    let plain = body.replace('_', "");
    if !plain.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;                                  // "+-1"・"e5"
    }
    plain.parse::<f64>().ok().map(|v| sign * v)
}

/// 有効数字の列と10の指数(`d.ddd × 10^exp`)。0 は ("0", 0)
fn sci(v: f64, precision: Option<usize>) -> (String, i32) {
    let text = match precision {
        Some(p) => format!("{:.*e}", p.max(1) - 1, v.abs()),
        None => format!("{:e}", v.abs()),
    };
    let (mant, exp) = text.split_once('e').expect("指数の形");
    (mant.replace('.', ""), exp.parse().expect("指数"))
}

fn plain(digits: &str, exp: i32) -> String {
    if exp < 0 {
        return format!("0.{}{}", "0".repeat((-exp - 1) as usize), digits);
    }
    let whole = exp as usize + 1;
    if digits.len() <= whole {
        format!("{digits}{}", "0".repeat(whole - digits.len()))
    } else {
        format!("{}.{}", &digits[..whole], &digits[whole..])
    }
}

fn with_exponent(digits: &str, exp: i32) -> String {
    let dot = if digits.len() > 1 { "." } else { "" };
    let sign = if exp < 0 { '-' } else { '+' };
    format!("{}{dot}{}e{sign}{:02}", &digits[..1], &digits[1..], exp.abs())
}

fn special(v: f64) -> Option<String> {
    if v.is_nan() {
        return Some("nan".into());
    }
    v.is_infinite().then(|| if v > 0.0 { "inf" } else { "-inf" }.into())
}

/// Python の `repr(float)`(= `str(float)`)。いちばん短い、読み戻せる形
pub fn repr(v: f64) -> String {
    if let Some(s) = special(v) {
        return s;
    }
    let (mut digits, mut exp) = sci(v, None);
    // 同じ桁数で2つの書き方が同じ近さのとき、Rust は上の側・Python は偶数の側を選ぶ。Python に合わせる
    let even = sci(v, Some(digits.len()));
    if format!("{}e{}", even.0, even.1 + 1 - even.0.len() as i32).parse() == Ok(v.abs()) {
        (digits, exp) = even;
    }
    let mut s = if (-4..16).contains(&exp) { plain(&digits, exp) } else { with_exponent(&digits, exp) };
    if !s.contains(['.', 'e']) {
        s.push_str(".0");
    }
    if v.is_sign_negative() { format!("-{s}") } else { s }
}

/// `%.{p}g`(末尾の 0 は落とす)
pub fn format_g(v: f64, p: usize) -> String {
    if let Some(s) = special(v) {
        return s;
    }
    let p = p.max(1);
    let (digits, exp) = sci(v, Some(p));
    let cut = digits.trim_end_matches('0');
    let digits = if cut.is_empty() { "0" } else { cut };
    let s = if exp < -4 || exp >= p as i32 { with_exponent(digits, exp) } else { plain(digits, exp) };
    if v.is_sign_negative() { format!("-{s}") } else { s }
}

/// 整数になっている f64 を、整数の文字に(`str(int(v))`)。小数は 0 の側へ落とす。無限大・非数は断る
pub fn int_str(v: f64) -> Num<String> {
    Ok(format!("{:.0}", trunc(v)?))
}

/// Python の `int(float)`。0 の側へ落とす。無限大・非数は断る(-0 は 0)
pub fn trunc(v: f64) -> Num<f64> {
    if !v.is_finite() {
        return Err(NumError("無限大・非数は整数にできません"));
    }
    Ok(v.trunc() + 0.0)
}

// ------------------------------------------------------------------ 10進(有効数字 15 桁)
/// 丸め方
#[derive(Clone, Copy, PartialEq)]
pub enum Rounding {
    /// 0 の側へ(切り捨て)
    Down,
    /// 0 から遠い側へ(切り上げ)
    Up,
    /// 半分は 0 から遠い側へ(四捨五入)
    HalfUp,
}

/// `Decimal(f"{v:.15g}")` にあたるもの。`digits × 10^exp`
pub struct Dec15 {
    pub negative: bool,
    digits: u64,
    exp: i32,
}

/// Python の Decimal の既定の桁数。これを超える桁に丸めようとすると例外になる
const DECIMAL_DIGITS: usize = 28;

impl Dec15 {
    pub fn new(v: f64) -> Num<Self> {
        if !v.is_finite() {
            return Err(NumError("無限大・非数は丸められません"));
        }
        let (digits, exp) = sci(v, Some(15));
        let digits: u64 = digits.parse().expect("15桁");
        Ok(Self { negative: v.is_sign_negative() && digits != 0, digits, exp: if digits == 0 { 0 } else { exp - 14 } })
    }

    /// 小数 `places` 桁に丸めた、`10^-places` を1とする整数の文字(符号なし)
    pub fn scaled(&self, places: i32, how: Rounding) -> String {
        let shift = self.exp + places;
        if self.digits == 0 {
            return "0".into();
        }
        if shift >= 0 {
            return format!("{}{}", self.digits, "0".repeat(shift as usize));
        }
        let down = (-shift) as u32;
        let (q, up) = if down > 17 {
            (0, how == Rounding::Up)
        } else {
            let unit = 10u64.pow(down);
            let (q, r) = (self.digits / unit, self.digits % unit);
            (q, match how {
                Rounding::Down => false,
                Rounding::Up => r > 0,
                Rounding::HalfUp => r >= unit / 2,
            })
        };
        (q + up as u64).to_string()
    }

    /// 桁数を確かめてから丸める(Python の `quantize` は 28 桁を超えると例外)
    pub fn quantize(&self, places: i32, how: Rounding) -> Num<String> {
        let s = self.scaled(places, how);
        if s.len() > DECIMAL_DIGITS {
            return Err(NumError("桁が多すぎて丸められません"));
        }
        Ok(s)
    }
}
