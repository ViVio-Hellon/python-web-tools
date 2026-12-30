//! 土1 取り込みの値の読み替え: Python(`packaging_tool/import_specs.py`)の答えと全件同じか
mod common;

use common::*;
use pt_biz::import_values::{self as iv, Int, Number};
use serde_json::{json, Value as J};

fn int(v: &Int) -> J {
    match v {
        Int::Small(i) => json!(i),
        Int::Big(s) => json!({"i": s}),
    }
}

#[test]
fn 読み替えはpythonと全件同じ() {
    let g = golden("土1_読み替え.json");
    let rows = list(&g["rows"]);
    let mut d = Diff::new();
    for r in rows {
        let input = &r["in"];
        let v = value(input);
        d.eq("_text", input, json!(iv::_text(&v)), &r["_text"]);
        d.eq("to_int", input, iv::to_int(&v).map_or(J::Null, |i| int(&i)), &r["to_int"]);
        d.eq("to_real", input, iv::to_real(&v).map_or(J::Null, f), &r["to_real"]);
        let number = match iv::to_number(&v) {
            None => J::Null,
            Some(Number::Int(i)) => int(&i),
            Some(Number::Real(x)) => f(x),
        };
        d.eq("to_number", input, number, &r["to_number"]);
        d.eq("clng", input, int(&iv::clng(&v)), &r["clng"]);
        d.eq("to_flag", input, json!(iv::to_flag(&v)), &r["to_flag"]);
        d.eq("to_datetime_text", input, iv::to_datetime_text(&v).map_or(J::Null, |s| json!(s)), &r["to_datetime_text"]);
    }
    d.done(rows.len());
}

#[test]
fn cp932の2バイトの字は全部pythonと同じ() {
    let g = golden("土1_読み替え.json");
    let codes = list(&g["cp932"]);
    let mut d = Diff::new();
    for c in codes {
        let raw = unhex(c[0].as_str().unwrap());
        d.eq("_text", &c[0], json!(iv::_text(&pt_biz::pynum::Value::Blob(raw))), &c[1]);
    }
    d.done(codes.len());
}
