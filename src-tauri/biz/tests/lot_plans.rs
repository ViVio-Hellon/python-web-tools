//! 業3 予定ロット・業11 日報との突き合わせが Python と同じか(答え・手元DB・送り箱)
mod common;
use common::*;
use chrono::NaiveDateTime;
use pt_biz::lot_plans as lp;
use pt_biz::pynum::Value;
use pt_biz::writeback as wb;
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Value as J};

fn dump(conn: &Connection, sql: &str) -> J {
    let mut st = conn.prepare(sql).unwrap();
    let n = st.column_count();
    let rows = st.query_map([], |r| Ok(J::Array((0..n).map(|i| enc(&match r.get_ref(i).unwrap() {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(v) => Value::Int(v),
        ValueRef::Real(v) => Value::Float(v),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into()),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    })).collect()))).unwrap().map(Result::unwrap).collect();
    rows
}

#[test]
fn 予定ロットはpythonと同じ() {
    let g = golden("業3_予定ロット.json");
    let dir = std::env::temp_dir().join(format!("pt-plan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = Connection::open(dir.join("手元.db")).unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    wb::ensure_sync_table(&conn).unwrap();
    let specs = wb::specs();
    let spec = specs.iter().find(|s| s.sqlite_table == lp::TABLE).unwrap();
    let cols = list(&g["shared_cols"]).iter().map(|c| c.as_str().unwrap()).collect::<Vec<_>>().join(", ");
    let mut n = 0u64;
    let mut new_id = || { n += 1; format!("p{:031x}", n - 1) };
    let mut last = J::Null;
    let mut d = Diff::new();
    for (i, st) in list(&g["steps"]).iter().enumerate() {
        let a = &st["args"];
        let what = st["what"].as_str().unwrap();
        let mut body = a.clone();
        body["now"] = st["now"].clone();
        let fill = |path: &std::path::Path, tables: &[String]| {
            let c = Connection::open(path).unwrap();
            for (t, cols, rows) in tables.iter().map(|t| (t, if what == "merge" { cols.as_str() } else { "報告日, 直, 頁, 行番号, LOT, KZ, KH, SZ, SH, MAI" }, if t == "ほか" { vec![] } else { list(&a["rows"]).to_vec() })) {
                c.execute_batch(&format!("CREATE TABLE \"{t}\" ({cols})")).unwrap();
                for r in rows {
                    let v: Vec<Value> = list(&r).iter().map(value).collect();
                    c.execute(&format!("INSERT INTO \"{t}\" VALUES ({})", vec!["?"; v.len()].join(", ")), rusqlite::params_from_iter(v)).unwrap();
                }
            }
        };
        let mut ask = |k: &str, b: &J| lp::ask(&conn, k, b, &mut new_id).unwrap().unwrap_or_else(|e| json!({"error": e}));
        let got = match what {
            "send" | "cancel" | "finish" | "seen" => ask(&format!("plan_{what}"), &body),
            "auto" => ask("plan_finish_auto", &body),
            "list" => {
                let lines: Vec<String> = list(&a["lines"]).iter().map(|x| x.as_str().unwrap().into()).collect();
                let now = NaiveDateTime::parse_from_str(st["now"].as_str().unwrap(), "%Y-%m-%d %H:%M:%S").unwrap();
                let lot = a["lot"].as_str().unwrap();
                json!({"list": lp::list_json(&lp::for_lines(&conn, &lines, now, lp::LIST_DAYS, lp::LIST_LIMIT).unwrap()),
                       "current": lp::current(&conn, lot).unwrap().map(|p| p.to_json()), "done": lp::last_done(&conn, lot).unwrap().map(|p| p.to_json())})
            }
            "odd" => { conn.execute_batch(a["sql"].as_str().unwrap()).unwrap(); J::Null }
            "sent" => {
                let ids: Vec<i64> = list(&a["ids"]).iter().map(|x| x.as_i64().unwrap()).collect();
                wb::pending_rows(&conn, spec, true).unwrap();
                wb::mark_synced(&conn, spec, &ids).unwrap();
                J::Null
            }
            _ => {
                let path = dir.join(a["file"].as_str().unwrap());
                body["path"] = json!(path.to_str().unwrap());
                if what == "merge" {
                    if a["kind"] == "broken" {
                        let mut b = b"SQLite format 3\0".to_vec();
                        b.extend([b'x'; 99]);
                        std::fs::write(&path, b).unwrap();
                    } else {
                        fill(&path, &[if a["kind"] == "rows" { lp::TABLE.into() } else { "ほか".into() }]);
                    }
                    conn.execute_batch("DROP TABLE IF EXISTS つながっている共有").unwrap();
                    let o = ask("plan_merge", &body)["outcome"].clone();
                    json!({"done": o == "done", "stamped": o == "done" || o == "missing"})
                } else {
                    fill(&path, &["T_日報明細_HVC".into(), "T_日報明細_LVC".into()]);
                    let mut o = ask("nippou_check", &body);
                    if o["path"].is_string() {
                        o["path"] = a["file"].clone();
                    }
                    o
                }
            }
        };
        let label = json!([i, what, st["now"]]);
        d.eq("答え", &label, got, &st["got"]);
        let db = json!({lp::TABLE: dump(&conn, "SELECT * FROM 予定ロット ORDER BY rowid"), lp::SEEN_TABLE: dump(&conn, "SELECT * FROM 予定ロット確認 ORDER BY rowid"),
                        "送り": dump(&conn, "SELECT テーブル名, 行ID, 状態 FROM Access同期記録 ORDER BY CAST(行ID AS INTEGER)")});
        d.eq("手元DB", &label, if db == last { J::Null } else { db.clone() }, &st["db"]);
        last = db;
    }
    assert!(list(&g["steps"]).len() > 100, "見本が空に近い");
    d.done(list(&g["steps"]).len());
}
