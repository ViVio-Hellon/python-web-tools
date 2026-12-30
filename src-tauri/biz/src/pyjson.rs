//! JSON を Python の `json.dumps(…, ensure_ascii=False)` と同じ文字にする。
//! 設定・記録のファイルを Python と Rust の両方が書く間、書き方で差が出ないようにするため

use serde_json::{Number, Value as J};

use crate::pynum::repr;

fn number(n: &Number) -> String {
    match (n.as_i64(), n.as_u64(), n.as_f64()) {
        (Some(i), _, _) => i.to_string(),
        (_, Some(u), _) => u.to_string(),
        (_, _, Some(f)) => repr(f),
        _ => n.to_string(),
    }
}

fn string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Style {
    indent: Option<usize>,
    sort: bool,
}

fn write(v: &J, st: &Style, depth: usize, out: &mut String) {
    let line = |d: usize, out: &mut String| {
        if let Some(n) = st.indent {
            out.push('\n');
            out.push_str(&" ".repeat(n * d));
        }
    };
    let comma = if st.indent.is_some() { "," } else { ", " };
    match v {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Number(n) => out.push_str(&number(n)),
        J::String(s) => string(s, out),
        J::Array(a) if a.is_empty() => out.push_str("[]"),
        J::Object(o) if o.is_empty() => out.push_str("{}"),
        J::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(comma);
                }
                line(depth + 1, out);
                write(x, st, depth + 1, out);
            }
            line(depth, out);
            out.push(']');
        }
        J::Object(o) => {
            let mut items: Vec<_> = o.iter().collect();
            if st.sort {
                items.sort_by_key(|(k, _)| k.as_str());
            }
            out.push('{');
            for (i, (k, x)) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(comma);
                }
                line(depth + 1, out);
                string(k, out);
                out.push_str(": ");
                write(x, st, depth + 1, out);
            }
            line(depth, out);
            out.push('}');
        }
    }
}

fn dump(v: &J, st: Style) -> String {
    let mut out = String::new();
    write(v, &st, 0, &mut out);
    out
}

pub fn dumps(v: &J) -> String {
    dump(v, Style { indent: None, sort: false })
}
pub fn dumps_sorted(v: &J) -> String {
    dump(v, Style { indent: None, sort: true })
}
pub fn dumps_indent(v: &J, indent: usize) -> String {
    dump(v, Style { indent: Some(indent), sort: false })
}

/// Python の `str(値)`(JSON から読んだ値)
pub fn py_str(v: &J) -> String {
    match v {
        J::Null => "None".into(),
        J::Bool(b) => if *b { "True" } else { "False" }.into(),
        J::Number(n) => number(n),
        J::String(s) => s.clone(),
        other => dumps(other),
    }
}

/// JSON を読む。読めないときの理由は Python(3.13)の json.loads と同じ文・同じ位置
/// (「Expecting value: line 1 column 1 (char 0)」など。設定画面にそのまま出るため)
pub fn loads(text: &str) -> Result<J, String> {
    if let Err((msg, pos)) = check(text) {
        let chars: Vec<char> = text.chars().collect();
        let before = &chars[..pos.min(chars.len())];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let col = match before.iter().rposition(|c| *c == '\n') {
            Some(i) => pos - i,
            None => pos + 1,
        };
        return Err(format!("{msg}: line {line} column {col} (char {pos})"));
    }
    serde_json::from_str(text).or_else(|_| {
        // NaN・Infinity(Python は読める。JSON の値には入らないので null にする)
        let mut out = String::new();
        let (mut in_str, mut esc) = (false, false);
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            if in_str {
                out.push(c);
                if esc { esc = false } else if c == '\\' { esc = true } else if c == '"' { in_str = false }
                rest = &rest[c.len_utf8()..];
                continue;
            }
            if c == '"' {
                in_str = true;
            }
            let word = ["-Infinity", "Infinity", "NaN"].into_iter().find(|w| rest.starts_with(w));
            match word {
                Some(w) => {
                    out.push_str("null");
                    rest = &rest[w.len()..];
                }
                None => {
                    out.push(c);
                    rest = &rest[c.len_utf8()..];
                }
            }
        }
        serde_json::from_str(&out).map_err(|e| e.to_string())
    })
}

/// Python の C の読み手と同じ順で確かめる。読めなければ (理由, 文字の位置)
fn check(text: &str) -> Result<(), (&'static str, usize)> {
    let s: Vec<char> = text.chars().collect();
    if s.first() == Some(&'\u{feff}') {
        return Err(("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    let ws = |mut i: usize| {
        while i < s.len() && matches!(s[i], ' ' | '\t' | '\n' | '\r') {
            i += 1;
        }
        i
    };
    // Ok(終わりの位置) / Err(Some(理由)) / Err(None) = 値が無い(StopIteration)
    fn value(s: &[char], i: usize) -> Result<usize, Option<(&'static str, usize)>> {
        let ws = |mut i: usize| {
            while i < s.len() && matches!(s[i], ' ' | '\t' | '\n' | '\r') {
                i += 1;
            }
            i
        };
        let lit = |w: &str| {
            let w: Vec<char> = w.chars().collect();
            (s.len() >= i + w.len() && s[i..i + w.len()] == w[..]).then_some(i + w.len())
        };
        let Some(&c) = s.get(i) else { return Err(None) };
        match c {
            '"' => string(s, i + 1).map_err(Some),
            '{' => {
                let mut j = ws(i + 1);
                if s.get(j) == Some(&'}') {
                    return Ok(j + 1);
                }
                loop {
                    if s.get(j) != Some(&'"') {
                        return Err(Some(("Expecting property name enclosed in double quotes", j)));
                    }
                    j = string(s, j + 1).map_err(Some)?;
                    j = ws(j);
                    if s.get(j) != Some(&':') {
                        return Err(Some(("Expecting ':' delimiter", j)));
                    }
                    j = ws(j + 1);
                    j = value(s, j).map_err(|e| e.or(Some(("Expecting value", j))))?;
                    j = ws(j);
                    if s.get(j) == Some(&'}') {
                        return Ok(j + 1);
                    }
                    if s.get(j) != Some(&',') {
                        return Err(Some(("Expecting ',' delimiter", j)));
                    }
                    let comma = j;
                    j = ws(j + 1);
                    if s.get(j) == Some(&'}') {
                        return Err(Some(("Illegal trailing comma before end of object", comma)));
                    }
                }
            }
            '[' => {
                let mut j = ws(i + 1);
                if s.get(j) == Some(&']') {
                    return Ok(j + 1);
                }
                loop {
                    j = value(s, j).map_err(|e| e.or(Some(("Expecting value", j))))?;
                    j = ws(j);
                    if s.get(j) == Some(&']') {
                        return Ok(j + 1);
                    }
                    if s.get(j) != Some(&',') {
                        return Err(Some(("Expecting ',' delimiter", j)));
                    }
                    let comma = j;
                    j = ws(j + 1);
                    if s.get(j) == Some(&']') {
                        return Err(Some(("Illegal trailing comma before end of array", comma)));
                    }
                }
            }
            'n' => lit("null").ok_or(None),
            't' => lit("true").ok_or(None),
            'f' => lit("false").ok_or(None),
            'N' => lit("NaN").ok_or(None),
            'I' => lit("Infinity").ok_or(None),
            '-' if lit("-Infinity").is_some() => Ok(i + 9),
            _ => number(s, i).ok_or(None),
        }
    }
    fn number(s: &[char], i: usize) -> Option<usize> {
        let mut j = i;
        if s.get(j) == Some(&'-') {
            j += 1;
        }
        match s.get(j) {
            Some('0') => j += 1,
            Some(c) if c.is_ascii_digit() => {
                while s.get(j).is_some_and(char::is_ascii_digit) {
                    j += 1;
                }
            }
            _ => return None,
        }
        if s.get(j) == Some(&'.') && s.get(j + 1).is_some_and(char::is_ascii_digit) {
            j += 1;
            while s.get(j).is_some_and(char::is_ascii_digit) {
                j += 1;
            }
        }
        if matches!(s.get(j), Some('e' | 'E')) {
            let mut k = j + 1;
            if matches!(s.get(k), Some('+' | '-')) {
                k += 1;
            }
            if s.get(k).is_some_and(char::is_ascii_digit) {
                while s.get(k).is_some_and(char::is_ascii_digit) {
                    k += 1;
                }
                j = k;
            }
        }
        Some(j)
    }
    fn string(s: &[char], begin: usize) -> Result<usize, (&'static str, usize)> {
        let mut j = begin;
        loop {
            let Some(&c) = s.get(j) else { return Err(("Unterminated string starting at", begin - 1)) };
            match c {
                '"' => return Ok(j + 1),
                '\\' => {
                    let Some(&e) = s.get(j + 1) else { return Err(("Unterminated string starting at", begin - 1)) };
                    if e == 'u' {
                        let hex = s.get(j + 2..j + 6);
                        if hex.is_none_or(|h| !h.iter().all(char::is_ascii_hexdigit)) {
                            return Err(("Invalid \\uXXXX escape", j + 1));
                        }
                        j += 6;
                    } else if "\"\\/bfnrt".contains(e) {
                        j += 2;
                    } else {
                        return Err(("Invalid \\escape", j));
                    }
                }
                c if (c as u32) < 0x20 => return Err(("Invalid control character at", j)),
                _ => j += 1,
            }
        }
    }
    let i = ws(0);
    let end = value(&s, i).map_err(|e| e.unwrap_or(("Expecting value", i)))?;
    let end = ws(end);
    if end != s.len() {
        return Err(("Extra data", end));
    }
    Ok(())
}

/// Python の `repr(文字)`
pub fn py_repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if (0x80..0xa0).contains(&(c as u32)) => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python の `repr(値)`(JSON から読んだ値)
pub fn py_repr(v: &J) -> String {
    match v {
        J::String(s) => py_repr_str(s),
        J::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        J::Object(m) => format!("{{{}}}", m.iter().map(|(k, x)| format!("{}: {}", py_repr_str(k), py_repr(x))).collect::<Vec<_>>().join(", ")),
        other => py_str(other),
    }
}

/// Python の `str(値)`(入れ子は Python の書き方)
pub fn py_str_plain(v: &J) -> String {
    match v {
        J::Array(_) | J::Object(_) => py_repr(v),
        other => py_str(other),
    }
}
