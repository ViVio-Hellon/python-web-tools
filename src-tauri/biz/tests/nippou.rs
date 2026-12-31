//! 業11 の部品: 日報の明細の読み方と「終わった」の判定が Python と同じか
mod common;
use common::*;
use pt_biz::nippou as n;
use serde_json::{json, Value as J};

#[test]
fn 日報の読み方と終わった判定はpythonと全件同じ() {
    let g = golden("業11_日報.json");
    let dir = std::env::temp_dir().join(format!("pt-nippou-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, sqls) in g["sql"].as_object().unwrap() {
        let conn = rusqlite::Connection::open(dir.join(format!("{name}.sqlite3"))).unwrap();
        for s in sqls.as_array().unwrap() {
            conn.execute_batch(s.as_str().unwrap()).unwrap();
        }
    }
    let mut d = Diff::new();
    let asks = list(&g["asks"]);
    for a in asks {
        let path = dir.join(format!("{}.sqlite3", a["file"].as_str().unwrap()));
        let label = json!([a["line"], a["since"]]);
        match n::read_rows(&path, a["line"].as_str().unwrap(), a["since"].as_str().unwrap()) {
            Err(e) => d.eq("読めない", &label, json!(e), &a["error"]),
            Ok(rows) => {
                let got: Vec<J> = rows.iter().map(|r| json!([[r.key.0, r.key.1, r.key.2, r.key.3], r.lot, r.worked, r.where_])).collect();
                d.eq("明細", &label, json!(got), &a["rows"]);
                for (lot, want) in a["after"].as_object().unwrap() {
                    let got = n::finished_after(&rows, lot).map(|(m, x)| json!([m.where_, x.lot, x.where_])).unwrap_or(J::Null);
                    d.eq("終わった判定", &json!([a["line"], a["since"], lot]), got, want);
                }
            }
        }
    }
    d.done(asks.len());
}
