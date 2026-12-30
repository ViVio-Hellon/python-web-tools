//! 土3 手元DB の読み書きの手助け: Python(`packaging_tool/sqlite_toolkit.py`)と全件同じか
mod common;

use common::*;
use pt_biz::sqlite_toolkit::{self as kit, Retry, Row, Target};
use pt_biz::pynum::Value;
use rusqlite::Connection;
use serde_json::{json, Value as J};

fn s(v: &J) -> &str {
    v.as_str().unwrap()
}
fn pairs(v: &J) -> Vec<(&str, Value)> {
    v.as_object().unwrap().iter().map(|(k, v)| (k.as_str(), value(v))).collect()
}
fn row_json(r: &Row) -> J {
    json!(r.as_dict().iter().map(|(k, v)| json!([k, enc(v)])).collect::<Vec<_>>())
}

#[test]
fn 手元dbの読み書きが全件同じ() {
    let g = golden("土3_読み書き.json");
    let conn = Connection::open_in_memory().unwrap();
    for sql in list(&g["first"]) {
        conn.execute(s(sql), []).unwrap();
    }
    let no = Retry { max: 0, wait_sec: 0.0 };
    let mut d = Diff::new();
    for op in list(&g["ops"]) {
        let a = &op[0];
        let values = |v: &J| list(v).iter().map(value).collect::<Vec<_>>();
        let up = |r: kit::UpdateResult| json!([r.ok, r.rowcount, r.reason, r.error]);
        let ex = |r: kit::ExecResult| json!([r.ok, r.rowcount, r.error]);
        let got = match s(&a[0]) {
            "insert" => ex(kit::insert_record(&conn, "t", &pairs(&a[1]), no)),
            "key" => up(kit::update_record(&conn, "t", Target::Key(s(&a[1]), value(&a[2])), &pairs(&a[3]), no)),
            "where" => up(kit::update_record(&conn, "t", Target::Where(s(&a[1]), values(&a[2])), &pairs(&a[3]), no)),
            "exec" => ex(kit::execute_with_retry(&conn, s(&a[1]), &values(&a[2]), "SQL", no)),
            "all" => json!(kit::fetch_all(&conn, s(&a[1]), &values(&a[2]), "SELECT", no).map(|r| r.iter().map(row_json).collect::<Vec<_>>())),
            _ => json!(kit::fetch_one(&conn, s(&a[1]), &values(&a[2]), "SELECT", no).as_ref().map(row_json)),
        };
        d.eq("読み書き", a, got, &op[1]);
    }
    for m in list(&g["locks"]) {
        d.eq("is_lock_error", &m[0], json!(kit::is_lock_error(s(&m[0]))), &m[1]);
    }
    for m in list(&g["sanitize"]) {
        d.eq("sanitize_for_db", &m[0], json!(kit::sanitize_for_db(s(&m[0]))), &m[1]);
    }
    d.done(list(&g["ops"]).len());
}

#[test]
fn 他が使っているときだけ待ってやり直す() {
    let dir = std::env::temp_dir().join(format!("pt-lock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.db");
    let (a, b) = (Connection::open(&path).unwrap(), Connection::open(&path).unwrap());
    b.busy_timeout(std::time::Duration::ZERO).unwrap();
    a.execute_batch("CREATE TABLE t (x); BEGIN IMMEDIATE; INSERT INTO t VALUES (1)").unwrap();
    let r = kit::execute_with_retry(&b, "INSERT INTO t VALUES (2)", &[], "試験", Retry { max: 1, wait_sec: 0.0 });
    assert_eq!((r.ok, r.error.as_deref()), (false, Some("database is locked")));
    let free = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        a.execute_batch("COMMIT").unwrap();
    });
    let r = kit::execute_with_retry(&b, "INSERT INTO t VALUES (2)", &[], "試験", Retry { max: 5, wait_sec: 0.1 });
    free.join().unwrap();
    assert!(r.ok && r.rowcount == 1, "{r:?}");
    assert_eq!((Retry::default().max, Retry::default().wait_sec), (3, 1.0));
    let _ = std::fs::remove_dir_all(dir);
}
