//! 業2 取り込み: 表の総入れ替え・仕掛台帳・実績が Python と同じか(答え・診断の記録・進み具合・手元DB)
mod common;
use std::cell::RefCell;
use std::collections::HashMap;

use common::*;
use pt_biz::imports as im;
use pt_biz::pynum::Value;
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Map, Value as J};

struct P(RefCell<Vec<J>>);
impl im::Progress for P {
    fn notify(&self, pct: i64, m: &str, ok: bool) {
        self.0.borrow_mut().push(json!([pct, m, ok]));
    }
}

fn rows(conn: &Connection, t: &str) -> Vec<J> {
    let q = pt_biz::source_db::quote_identifier(t);
    let cols: Vec<String> = conn.prepare(&format!("PRAGMA table_info({q})")).unwrap().query_map([], |r| r.get::<_, String>(1)).unwrap().map(Result::unwrap)
        .filter(|c| c != "明細ID" && c != "覚えた日時").collect();
    if cols.is_empty() {
        return vec![];
    }
    let sel: Vec<String> = cols.iter().map(|c| pt_biz::source_db::quote_identifier(c)).collect();
    let mut st = conn.prepare(&format!("SELECT {} FROM {q} ORDER BY rowid", sel.join(", "))).unwrap();
    let out = st.query_map([], |r| Ok(J::Array((0..cols.len()).map(|i| enc(&match r.get_ref(i).unwrap() {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(v) => Value::Int(v),
        ValueRef::Real(v) => Value::Float(v),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into()),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    })).collect()))).unwrap().map(Result::unwrap).collect();
    out
}

#[test]
fn 取り込みはpythonと全件同じ() {
    let g = golden("業2_取り込み.json");
    let dir = std::env::temp_dir().join(format!("pt-imp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = pt_biz::source_db::abspath(&dir);
    for (name, tables) in g["files"].as_object().unwrap() {
        let path = dir.join(format!("{name}.sqlite3"));
        let Some(tables) = tables.as_object() else {
            let mut b = b"SQLite format 3\0".to_vec();
            b.extend([b'x'; 200]);
            std::fs::write(&path, b).unwrap();
            continue;
        };
        let c = Connection::open(&path).unwrap();
        for (t, d) in tables {
            let q = pt_biz::source_db::quote_identifier(t);
            let cols: Vec<String> = list(&d["cols"]).iter().map(|x| pt_biz::source_db::quote_identifier(x.as_str().unwrap())).collect();
            c.execute_batch(&format!("CREATE TABLE {q} ({})", cols.join(", "))).unwrap();
            for r in list(&d["rows"]) {
                c.execute(&format!("INSERT INTO {q} VALUES ({})", vec!["?"; cols.len()].join(", ")), rusqlite::params_from_iter(list(r).iter().map(value))).unwrap();
            }
        }
    }
    let conn = Connection::open(dir.join("手元.db")).unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    let mut names: Vec<String> = ["tables", "lots"].iter().flat_map(|k| im::data()[k].as_object().unwrap().keys().cloned()).collect();
    names.extend(["仕掛ロット_2つ目", "仕掛ロット_コース不明", "パレット実績ヘッダ", "パレット実績選定", "パレット実績配置", "パレット実績カット", "つながっている共有"].map(String::from));
    let mask = |v: &J| -> J { serde_json::from_str(&v.to_string().replace(&json!(dir.to_str().unwrap()).to_string().trim_matches('"').to_string(), "<D>")).unwrap() };
    let mut last: HashMap<String, Vec<J>> = HashMap::new();
    let mut d = Diff::new();
    let steps = list(&g["steps"]);
    for st in steps {
        let s = list(&st["step"]);
        let t = |i: usize| s[i].as_str().unwrap();
        let file = |i: usize| dir.join(format!("{}.sqlite3", t(i)));
        let diag = im::Diag::default();
        let p = P(RefCell::default());
        let env = im::Env { conn: &conn, diag: &diag, progress: &p, now: st["now"].as_str().unwrap() };
        let mut out = im::Outcome::default();
        let got = match t(0) {
            "sql" => {
                conn.execute_batch(t(1)).unwrap();
                J::Null
            }
            "patterns" => im::import_patterns(&env, &file(1)).unwrap().to_json(),
            kind => {
                if kind == "tables" {
                    conn.execute_batch("DROP TABLE IF EXISTS つながっている共有").unwrap();
                    let want: Vec<String> = list(&s[2]).iter().map(|x| x.as_str().unwrap().into()).collect();
                    im::import_tables(&env, &file(1), "tables", &want, (5, 50), &mut out).unwrap();
                } else {
                    let second = s[3].as_str().map(|_| file(3));
                    im::import_lot_table(&env, t(1), &file(2), second.as_deref(), (50, 100), &mut out).unwrap();
                }
                let mut j = out.to_json();
                j.as_object_mut().unwrap().remove("parts");
                j
            }
        };
        let label = json!([st["now"], s[0], s[1]]);
        d.eq("答え", &label, mask(&got), &st["got"]);
        d.eq("診断の記録", &label, mask(&json!(*diag.lines.borrow())), &st["diag"]);
        d.eq("進み具合", &label, json!(*p.0.borrow()), &st["progress"]);
        let mut change = Map::new();
        for n in &names {
            let mut now = rows(&conn, n);
            if n == "仕掛ロット_コース不明" {
                now.sort_by_key(|r| r.to_string());
            }
            let was = last.entry(n.clone()).or_default();
            if now != *was {
                change.insert(n.clone(), mask(&json!(now)));
                *was = now;
            }
        }
        for n in change.keys().chain(st["change"].as_object().unwrap().keys()).cloned().collect::<std::collections::BTreeSet<_>>() {
            d.eq("手元DB", &json!([label, n]), change.get(&n).cloned().unwrap_or(J::Null), st["change"].get(&n).unwrap_or(&J::Null));
        }
    }
    d.done(steps.len());
}
