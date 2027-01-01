//! 見本(`tools/rust_golden.py` が Python で作る)を読む・比べる(Coil-tools の tests/common とそろえてある)
#![allow(dead_code)]

pub mod share;

use std::path::{Path, PathBuf};

use pt_biz::pynum::{repr, Value};
use serde_json::{json, Value as J};

/// 見本。`PT_GOLDEN_DIR` があればそちら(乱数をたくさん足したもの)
pub fn golden(name: &str) -> J {
    let dir = std::env::var_os("PT_GOLDEN_DIR").map_or(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden"), PathBuf::from);
    let path = dir.join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

pub fn list(v: &J) -> &Vec<J> {
    v.as_array().unwrap_or_else(|| panic!("一覧ではありません: {v}"))
}

pub fn float(v: &J) -> f64 {
    match v["f"].as_str().unwrap() {
        "nan" => f64::NAN,
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        t => t.parse().unwrap(),
    }
}

/// 見本の値 → 入力
pub fn value(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => Value::Int(n.as_i64().unwrap()),
        J::String(t) => Value::Text(t.clone()),
        J::Object(o) if o.contains_key("f") => Value::Float(float(v)),
        J::Object(o) if o.contains_key("b") => Value::Blob(unhex(o["b"].as_str().unwrap())),
        _ => panic!("値ではありません: {v}"),
    }
}

pub fn unhex(t: &str) -> Vec<u8> {
    (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).unwrap()).collect()
}

/// 答え → 見本の書き方
pub fn f(v: f64) -> J {
    json!({"f": repr(v)})
}

/// 食い違いを全部集めてから落とす(1件目で止めない)
pub struct Diff(Vec<String>);

impl Diff {
    pub fn new() -> Self {
        Diff(Vec::new())
    }
    pub fn eq(&mut self, what: &str, input: &J, got: J, want: &J) {
        // 見本は Linux で作る。Windows では置き場所の区切り(\ と /)だけ違うので、そろえてから比べる
        let same = &got == want
            || (cfg!(windows) && got.to_string().replace("\\\\", "/") == want.to_string().replace("\\\\", "/"));
        if !same {
            self.0.push(format!("{what}({input}): Rust {got} / Python {want}"));
        }
    }
    pub fn done(self, total: usize) {
        assert!(self.0.is_empty(), "{} 件の食い違い(全 {total} 件):\n{}", self.0.len(), self.0.join("\n"));
    }
}

/// 値 → 見本の書き方(Python の enc と同じ)
pub fn enc(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Float(x) => f(*x),
        Value::Text(s) => json!(s),
        Value::Blob(b) => json!({"b": b.iter().map(|x| format!("{x:02x}")).collect::<String>()}),
    }
}
