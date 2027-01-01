//! 試験用の共有のファイルを作る・全部の行を見る(業1・業6)
use std::path::Path;

use super::{enc, float, list, value};
use pt_biz::sqlite_toolkit::{select, utf8};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value as J};

pub struct Tmp(pub std::path::PathBuf);
impl Tmp {
    pub fn new() -> Tmp {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("pt_share_{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 表の名前 → {ddl, rows: {rowid: 行(JSON の文字)}}
pub type Tables = Map<String, J>;

pub fn base(g: &J, s: &J, key: &str) -> Tables {
    let mut t = g["base"][s["first"]["base"].as_str().unwrap()][key].as_object().unwrap().clone();
    patch(&mut t, &s["first"][key]);
    t
}

pub fn fill(conn: &Connection, name: &str, rows: &J) {
    for id in rows.as_object().unwrap().keys() {
        conn.execute(&format!("DELETE FROM \"{name}\" WHERE rowid = ?"), [id]).unwrap();
    }
    for (id, r) in rows.as_object().unwrap() {
        let Some(r) = r.as_str() else { continue };
        let r: J = serde_json::from_str(r).unwrap();
        let cols: Vec<String> = select(conn, &format!("PRAGMA table_info(\"{name}\")"), &[], &utf8).unwrap().iter().map(|c| format!("\"{}\"", c.get("name").py_str())).collect();
        let args = std::iter::once(pt_biz::pynum::Value::Int(id.parse().unwrap())).chain(list(&r).iter().map(value));
        conn.execute(&format!("INSERT INTO \"{name}\" (rowid, {}) VALUES (?{})", cols.join(", "), ", ?".repeat(cols.len())), params_from_iter(args)).unwrap();
    }
}

pub fn build(path: &Path, tables: &Tables) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    for (name, t) in tables {
        conn.execute_batch(t["ddl"].as_str().unwrap()).unwrap();
        fill(&conn, name, &t["rows"]);
    }
    conn.execute_batch("COMMIT").unwrap();
}

pub fn dump(path: &Path) -> Tables {
    let conn = Connection::open(path).unwrap();
    select(&conn, "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name", &[], &utf8).unwrap().iter().map(|t| {
        let name = t.get("name").py_str();
        let rows: Tables = select(&conn, &format!("SELECT rowid AS 行, * FROM \"{name}\""), &[], &utf8).unwrap().iter()
            .map(|r| (r.0[0].1.py_str(), json!(pt_biz::pyjson::dumps(&J::Array(r.0[1..].iter().map(|x| enc(&x.1)).collect()))))).collect();
        (name, json!({"ddl": t.get("sql").py_str(), "rows": rows}))
    }).collect()
}

pub fn same_words(ddl: &str) -> String {
    ddl.split_whitespace().collect::<Vec<_>>().join(" ").replace("( ", "(")
}

/// 変わった行を見本の姿に当てる
pub fn patch(now: &mut Tables, more: &J) {
    for (k, v) in more.as_object().into_iter().flatten() {
        if v.is_null() {
            now.remove(k);
            continue;
        }
        let table = now.entry(k.clone()).or_insert_with(|| json!({"ddl": v["ddl"], "rows": {}}));
        if !v["ddl"].is_null() {
            table["ddl"] = v["ddl"].clone();
        }
        let rows = table["rows"].as_object_mut().unwrap();
        for (id, r) in v["rows"].as_object().unwrap() {
            if r.is_null() { rows.remove(id); } else { rows.insert(id.clone(), r.clone()); }
        }
    }
}

pub fn root(text: &J, root: &Path) -> J {
    let dir = serde_json::to_string(&root.to_string_lossy()).unwrap();
    serde_json::from_str(&text.to_string().replace(dir.trim_matches('"'), "{root}")).unwrap()
}

pub fn plainly(v: &J) -> J {
    match v {
        J::Object(o) if o.len() == 1 && o.contains_key("f") => json!(float(v)),
        J::Object(o) => J::Object(o.iter().map(|(k, v)| (k.clone(), plainly(v))).collect()),
        J::Array(a) => J::Array(a.iter().map(plainly).collect()),
        _ => v.clone(),
    }
}
