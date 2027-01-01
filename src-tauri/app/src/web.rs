//! 要求と答え(通り道によらない形。外枠の Axum でも、試験でも同じものを使う)
use pt_biz::memo_store::{body_of, flask_json};
use pt_biz::pyjson::py_str_plain;
use pt_biz::pynum::{digit, py_float, strip};
use serde_json::{json, Map, Value as J};

#[derive(Debug, Clone, Default)]
pub struct Req {
    pub method: String,
    /// `%` を戻した道
    pub path: String,
    /// `?` のあと(そのまま)
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
impl Req {
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v)
    }
    pub fn args(&self) -> Vec<(String, String)> {
        self.query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (unquote(k, true), unquote(v, true))).collect()
    }
    /// `request.args.get(名前)`(同じ名前が続けば最初の物)
    pub fn arg(&self, name: &str) -> Option<String> {
        self.args().into_iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }
    pub fn arg_or(&self, name: &str, other: &str) -> String {
        self.arg(name).unwrap_or_else(|| other.into())
    }
    /// `request.get_json(silent=True) or {}`
    pub fn json(&self) -> Body {
        Body(body_of(self.header("content-type"), &self.body).unwrap_or_default())
    }
}

/// 送られた JSON の中身
pub struct Body(pub Map<String, J>);
impl Body {
    pub fn get(&self, k: &str) -> Option<&J> {
        self.0.get(k)
    }
    /// `str(body.get(k, ""))`
    pub fn text(&self, k: &str) -> String {
        self.0.get(k).map_or(String::new(), py_str_plain)
    }
    /// `str(body.get(k) or "")`
    pub fn text_or(&self, k: &str) -> String {
        if self.on(k) { self.text(k) } else { String::new() }
    }
    pub fn int(&self, k: &str) -> Option<i64> {
        parse_int(&self.text(k))
    }
    pub fn on(&self, k: &str) -> bool {
        self.0.get(k).is_some_and(truthy)
    }
    /// `body.get(k) is True`
    pub fn yes(&self, k: &str) -> bool {
        self.0.get(k) == Some(&J::Bool(true))
    }
}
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
/// `float(値)`。数・真偽・数の字だけ
pub fn to_float(v: Option<&J>) -> Option<f64> {
    match v? {
        J::Number(n) => n.as_f64(),
        J::Bool(b) => Some(*b as i64 as f64),
        J::String(s) => py_float(s),
        _ => None,
    }
}
/// `int(値)`。小数は切り捨て、小数の字は読まない
pub fn as_int(v: Option<&J>) -> Option<i64> {
    match v? {
        J::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        J::Bool(b) => Some(*b as i64),
        J::String(s) => parse_int(s),
        _ => None,
    }
}
/// `int(文字)`。読めなければ None
pub fn parse_int(text: &str) -> Option<i64> {
    let t = strip(text);
    let (sign, t) = match t.strip_prefix('-') {
        Some(t) => (-1, t),
        None => (1, t.strip_prefix('+').unwrap_or(t)),
    };
    if t.is_empty() || t.starts_with('_') || t.ends_with('_') || t.contains("__") {
        return None;
    }
    t.chars().filter(|c| *c != '_').try_fold(0i64, |n, c| n.checked_mul(10)?.checked_add(digit(c)? as i64)).map(|n| sign * n)
}
/// `int(float(文字))`。読めなければ 0
pub fn to_int(text: &str) -> i64 {
    py_float(text).filter(|v| v.is_finite()).map_or(0, |v| v as i64)
}

pub fn unquote(text: &str, plus: bool) -> String {
    let b = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
        match b[i] {
            b'%' => match (hex(i + 1), hex(i + 2)) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b'+' if plus => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
pub const HTML: &str = "text/html; charset=utf-8";
impl Reply {
    pub fn new(status: u16, kind: &str, body: impl Into<Vec<u8>>) -> Reply {
        Reply { status, headers: vec![("Content-Type".into(), kind.into())], body: body.into() }
    }
    pub fn json(status: u16, v: &J) -> Reply {
        Reply::new(status, "application/json", flask_json(v))
    }
    pub fn html(status: u16, body: impl Into<Vec<u8>>) -> Reply {
        Reply::new(status, HTML, body)
    }
    pub fn error(status: u16, code: &str, message: &str) -> Reply {
        Reply::json(status, &json!({"error": {"code": code, "message": message}}))
    }
    pub fn error_at(status: u16, code: &str, message: &str, field: &str) -> Reply {
        Reply::json(status, &json!({"error": {"code": code, "message": message, "field": field}}))
    }
    pub fn redirect(to: &str) -> Reply {
        let body = format!("<!doctype html>\n<html lang=en>\n<title>Redirecting...</title>\n<h1>Redirecting...</h1>\n<p>You should be redirected automatically to the target URL: <a href=\"{to}\">{to}</a>. If not, click the link.\n");
        Reply::html(302, body).with("Location", to)
    }
    pub fn with(mut self, k: &str, v: &str) -> Reply {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v)
    }
}
