//! 業10 メモ: Python(Flask の試験用の口)と同じ要求を流し、答えの本文(1文字ずつ)と手元DB が同じか
mod common;
use common::*;
use pt_biz::memo_store as m;
use rusqlite::types::ValueRef;
use serde_json::{json, Value as J};

fn dump(conn: &rusqlite::Connection) -> J {
    let rows = |sql: &str| -> J {
        let mut st = conn.prepare(sql).unwrap();
        let n = st.column_count();
        let out: Vec<J> = st
            .query_map([], |r| {
                Ok(J::Array((0..n).map(|i| match r.get_ref(i).unwrap() {
                    ValueRef::Null => J::Null,
                    ValueRef::Integer(v) => json!(v),
                    ValueRef::Real(v) => json!(v),
                    ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    ValueRef::Blob(_) => json!("<blob>"),
                }).collect()))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        J::Array(out)
    };
    json!({"sheets": rows("SELECT * FROM \"メモシート\" ORDER BY シートID"), "cells": rows("SELECT * FROM \"メモセル\" ORDER BY シートID, 行, 列")})
}

#[test]
fn メモのapiはpythonと全件同じ() {
    let g = golden("業10_メモ.json");
    let dir = std::env::temp_dir().join(format!("pt-memo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("手元.db");
    let conn = pt_biz::local_db::get_connection(&path).unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    conn.execute_batch("DELETE FROM \"メモシート\"; DELETE FROM \"メモセル\"; DELETE FROM sqlite_sequence WHERE name = 'メモシート';").unwrap();
    let mut d = Diff::new();
    let steps = list(&g["steps"]);
    for s in steps {
        let label = json!(format!("{} {} {}", s["method"].as_str().unwrap(), s["path"].as_str().unwrap(), s["now"].as_str().unwrap()));
        let now = chrono::NaiveDateTime::parse_from_str(s["now"].as_str().unwrap(), "%Y-%m-%d %H:%M:%S").unwrap();
        let body_text = s["body"].as_str().unwrap_or("");
        let parts: Vec<&str> = s["path"].as_str().unwrap().trim_start_matches("/api/memo/").split('/').collect();
        let got = match m::body_of(s["content_type"].as_str().unwrap(), body_text.as_bytes()) {
            None => m::Reply::Python,
            Some(body) => m::answer(&conn, s["method"].as_str().unwrap(), &parts, &body, &now, &|_| J::Null),
        };
        match got {
            m::Reply::Python => d.eq("Python に渡す", &label, json!(500), &s["status"]),
            m::Reply::Json(status, body) => {
                d.eq("状態番号", &label, json!(status), &s["status"]);
                d.eq("本文", &label, json!(m::flask_json(&body)), &s["reply"]);
            }
        }
        d.eq("手元DB", &label, dump(&conn), &s["db"]);
    }
    d.done(steps.len());
}
