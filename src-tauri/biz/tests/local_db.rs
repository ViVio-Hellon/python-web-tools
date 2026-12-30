//! 土3 手元DB: Python(`packaging_tool/db.py`)と全件同じか(表の形・中身・壊れたときの戻し方)
mod common;

use common::*;
use pt_biz::local_db as db;
use pt_biz::sqlite_util::{select, utf8};
use serde_json::{json, Value as J};

fn dump(conn: &rusqlite::Connection) -> J {
    let master = select(conn, "SELECT name, type, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name", &[], &utf8).unwrap();
    let mut out = Vec::new();
    for m in master {
        let (name, kind) = (m.get("name").py_str(), m.get("type").py_str());
        let mut item = json!({"name": name, "type": kind, "sql": enc(m.get("sql"))});
        if kind == "table" {
            let rows = select(conn, &format!("SELECT * FROM \"{name}\" ORDER BY rowid"), &[], &utf8).unwrap();
            item["rows"] = J::Array(rows.iter().map(|r| J::Array(r.0.iter().map(|(_, v)| enc(v)).collect())).collect());
        }
        out.push(item);
    }
    J::Array(out)
}

#[test]
fn 表の形と中身はpythonと全件同じ() {
    let g = golden("土3_手元DB.json");
    let mut d = Diff::new();
    for c in list(&g["cases"]) {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        for sql in list(&c["sql"]) {
            conn.execute_batch(sql.as_str().unwrap()).unwrap();
        }
        let error = db::apply_schema(&conn).err();
        d.eq("apply_schema のエラー", &c["name"], json!(error), &c["error"]);
        let first = dump(&conn);
        // 1つずつ比べる(違いを読みやすく)
        let want = list(&c["dump"]);
        let got = first.as_array().unwrap();
        let names = |v: &Vec<J>| v.iter().map(|x| x["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        d.eq("表と索引の名前", &c["name"], json!(names(got)), &json!(names(want)));
        for w in want {
            if let Some(g) = got.iter().find(|x| x["name"] == w["name"] && x["type"] == w["type"]) {
                d.eq("中身", &json!(format!("{} / {}", c["name"], w["name"])), g.clone(), w);
            }
        }
        if error.is_none() {
            db::apply_schema(&conn).unwrap();
            d.eq("2回流しても同じ", &c["name"], json!(dump(&conn) == first), &c["same_twice"]);
        }
    }
    d.done(list(&g["cases"]).len());
}

#[test]
fn 壊れた手元dbは退けて作り直す() {
    let g = golden("土3_手元DB.json");
    let base = std::env::temp_dir().join(format!("pt-local-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let mut d = Diff::new();
    for b in list(&g["broken"]) {
        let label = b["label"].as_str().unwrap();
        let path = base.join(format!("{label}.db"));
        if let Some(raw) = b["raw"].as_str() {
            std::fs::write(&path, unhex(raw)).unwrap();
            std::fs::write(base.join(format!("{label}.db-wal")), b"x").unwrap();
        }
        let said = match db::prepare(&path, "20261230_090807") {
            Ok(s) => json!(s),
            Err(e) => json!({"err": e}),
        };
        d.eq("prepare", &b["label"], said, &b["said"]);
        let mut files: Vec<String> = std::fs::read_dir(&base).unwrap().flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(label)).collect();
        files.sort();
        d.eq("残ったファイル", &b["label"], json!(files), &b["files"]);
    }
    for c in list(&g["corrupt"]) {
        d.eq("is_corrupt", &c[0], json!(db::is_corrupt(c[0].as_str().unwrap())), &c[1]);
    }
    let _ = std::fs::remove_dir_all(&base);
    d.done(list(&g["broken"]).len());
}
