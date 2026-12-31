//! 業8 の部品: 発注コメントが Python と同じか(書く・開く・まとめて既読・まとめ・手元DB)
mod common;
use common::*;
use pt_biz::order_comments as oc;
use rusqlite::types::ValueRef;
use serde_json::{json, Map, Value as J};

fn dump(conn: &rusqlite::Connection, t: &str) -> J {
    let mut st = conn.prepare(&format!("SELECT * FROM \"{t}\" ORDER BY rowid")).unwrap();
    let n = st.column_count();
    let rows: Vec<J> = st
        .query_map([], |r| Ok(J::Array((0..n).map(|i| match r.get_ref(i).unwrap() {
            ValueRef::Null => J::Null,
            ValueRef::Integer(v) => json!(v),
            ValueRef::Real(v) => json!(v),
            ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
            ValueRef::Blob(_) => json!("<blob>"),
        }).collect())))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    J::Array(rows)
}

fn sql_value(v: &J) -> rusqlite::types::Value {
    match v {
        J::Null => rusqlite::types::Value::Null,
        J::Number(n) if n.is_i64() => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
        J::Number(n) => rusqlite::types::Value::Real(n.as_f64().unwrap()),
        J::String(s) => rusqlite::types::Value::Text(s.clone()),
        other => rusqlite::types::Value::Text(other.to_string()),
    }
}

#[test]
fn 発注コメントはpythonと全件同じ() {
    let g = golden("業8_コメント.json");
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    for o in list(&g["orders"]) {
        let vals: Vec<rusqlite::types::Value> = o.as_array().unwrap().iter().map(sql_value).collect();
        conn.execute("INSERT INTO \"資材パレット注文管理\" (管理番号, 登録日時, LotNo, 品名, 発注コード, 単位, 厚, 幅, 丈, 発注キー, 取込元管理番号, 確認済み, 取り消し済) \
                      VALUES (?, 'x', 'L', '品', 'C', '枚', 1, 1, 1, ?, ?, ?, ?)", rusqlite::params_from_iter(vals)).unwrap();
    }
    let mut n = 0u32;
    let mut new_id = || { let s = format!("c{n:031x}"); n += 1; s };
    let mut d = Diff::new();
    let steps = list(&g["steps"]);
    for s in steps {
        let (what, mgr, text, term, side, now) = (s["what"].as_str().unwrap(), s["mgr"].as_i64().unwrap(), s["text"].as_str().unwrap(),
                                                  s["terminal"].as_str().unwrap(), s["side"].as_str().unwrap(), s["now"].as_str().unwrap());
        let got = match what {
            "add" => {
                let r = oc::add(&conn, mgr, text, term, side, now, &mut new_id).unwrap();
                json!({"ok": r.ok, "message": r.message, "comments": r.comments.iter().map(oc::to_dict).collect::<Vec<_>>()})
            }
            "list" => J::Array(oc::comments_for(&conn, mgr, term, side).unwrap().iter().map(oc::to_dict).collect()),
            "read" => json!(oc::mark_read(&conn, mgr, term, side, now).unwrap()),
            "all" => json!(oc::mark_all_read(&conn, term, side).unwrap()),
            _ => {
                let mut m = Map::new();
                for (k, v) in oc::summaries(&conn, term, side) {
                    m.insert(k, json!({"count": v.count, "unread": v.unread, "latest": v.latest, "unseen_mine": v.unseen_mine, "seen_mine": v.seen_mine}));
                }
                J::Object(m)
            }
        };
        let label = json!([what, mgr, term, side]);
        d.eq("答え", &label, got, &s["got"]);
        let db = json!({"発注コメント": dump(&conn, "発注コメント"), "発注コメント既読": dump(&conn, "発注コメント既読"), "発注コメント閲覧": dump(&conn, "発注コメント閲覧")});
        d.eq("手元DB", &label, db, &s["db"]);
    }
    d.done(steps.len());
}
