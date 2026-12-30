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
