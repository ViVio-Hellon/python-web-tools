//! 業8 の部品: 発注・在庫の引当・切断依頼・発注の CSV が、同じ操作の列で Python と同じか(答えと手元DB)
mod common;
use std::collections::HashMap;

use common::*;
use pt_biz::pynum::Value;
use pt_biz::{cut_requests as cr, order_export as oe, stock_reserve as sr, warehouse as ws};
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Map, Value as J};

fn dump(conn: &Connection, t: &str) -> Vec<J> {
    let mut st = conn.prepare(&format!("SELECT * FROM \"{t}\" ORDER BY rowid")).unwrap();
    let n = st.column_count();
    let rows = st.query_map([], |r| Ok(J::Array((0..n).map(|i| match r.get_ref(i).unwrap() {
        ValueRef::Null => J::Null,
        ValueRef::Integer(v) => json!(v),
        ValueRef::Real(v) => json!(v),
        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        ValueRef::Blob(_) => json!("<blob>"),
    }).collect()))).unwrap().map(Result::unwrap).collect();
    rows
}

fn num(v: &Value) -> J {
    match v {
        Value::Int(i) => json!(i),
        Value::Float(f) => json!(f),
        Value::Text(s) => json!(s),
        _ => J::Null,
    }
}

fn waits(conn: &Connection) -> J {
    json!(sr::waiting(conn).iter().map(|w| json!([w.order_key, w.lot_no, num(&w.width), num(&w.length), w.position, w.count, w.since])).collect::<Vec<_>>())
}

#[test]
fn 発注と引当と切断依頼はpythonと全件同じ() {
    let g = golden("業8_発注.json");
    let conn = Connection::open_in_memory().unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    let dir = std::env::temp_dir().join(format!("pt-wh-{}", std::process::id()));
    let end = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap().and_hms_opt(23, 59, 1).unwrap();
    let mut n = 0u64;
    let mut id = || { let s = format!("{n:032x}"); n += 1; s };
    let mut last: HashMap<&str, Vec<J>> = HashMap::new();
    let mut cuts: Vec<String> = Vec::new();
    let mut d = Diff::new();
    let steps = list(&g["steps"]);
    for st in steps {
        let s = list(&st["step"]);
        let now = st["now"].as_str().unwrap();
        let t = |i: usize| s[i].as_str().unwrap();
        let i = |k: usize| s[k].as_i64().unwrap();
        let v = |k: usize| ws::from_json(&s[k]);
        let b = |k: usize| s[k].as_bool().unwrap();
        let act = |r: Result<ws::Action, String>| { let r = r.unwrap(); json!([r.ok, r.message]) };
        let done = |r: &cr::Done| json!([r.ok, r.message, r.reason, r.request_id]);
        let orders = |x: &J| -> Vec<Map<String, J>> { x.as_array().unwrap().iter().map(|o| o.as_object().unwrap().clone()).collect() };
        let sql = |q: &str, p: Vec<Value>| conn.execute(q, rusqlite::params_from_iter(p)).unwrap();
        let got = match t(0) {
            "create" => { let r = ws::create_orders(&conn, &orders(&s[1]), t(2), now, &mut id, None); json!([r.ok, r.message, r.mgr_nos]) }
            "synced" => {
                let spec = &pt_biz::writeback::specs()[0];
                pt_biz::writeback::ensure_sync_table(&conn).unwrap();
                pt_biz::writeback::record_all_sent(&conn, spec).unwrap();
                J::Null
            }
            "view" => {
                let mut d = pt_biz::warehouse_api::view(&conn, t(1), t(2), b(3), t(4), b(5));
                for k in pt_biz::warehouse_api::view_data()["static"].as_object().unwrap().keys() {
                    d.remove(k);
                }
                json!([d, pt_biz::warehouse_api::same_lot_note("L1", &ws::already_sent(&conn, "L1", false).unwrap())])
            }
            "stock" => { sql("INSERT INTO PalletMaster (位置, 幅, 丈, 在庫数, 更新日時) VALUES (?, ?, ?, ?, 'x')", (1..5).map(v).collect()); J::Null }
            "offer" => {
                let o = sr::offer(&conn, &v(1), &v(2));
                let takes = sr::plan(&o, i(3));
                json!([o.to_dict(), sr::describe(&takes), sr::comment_text(&v(1), &v(2), &takes, i(3), 0)])
            }
            "reserve_order" => {
                let takes = sr::plan(&sr::offer(&conn, &ws::from_json(&s[1]["haba"]), &ws::from_json(&s[1]["take"])), i(2));
                // 引当ID は、発注キーのあとに続けて振る
                let first = id();
                let mut keys = vec![first];
                let mut reserve = |c: &Connection, rows: &[ws::Values], _: &[i64]| {
                    let f = |k: &str| rows[0].iter().find(|x| x.0 == k).unwrap().1.clone();
                    sr::write_reserve(c, &f("発注キー").py_str(), &f("LotNo").py_str(), &f("幅"), &f("丈"), &takes, "PC1", now, &mut id)
                };
                let r = ws::create_orders(&conn, &[s[1].as_object().unwrap().clone()], "PC1", now, &mut || keys.pop().unwrap(), Some(&mut reserve));
                json!([r.ok, r.message, r.mgr_nos, waits(&conn)])
            }
            "consume" => json!([sr::consumed_note(&sr::consume(&conn, &v(1), &v(2), t(3), i(4), "PC1", now, &mut id).unwrap()), waits(&conn)]),
            "waiting" => json!([waits(&conn), J::Object(sr::waiting_by_position(&conn).into_iter().map(|(k, n)| (k, json!(n))).collect())]),
            "confirm" => act(ws::confirm_order(&conn, i(1), now)),
            "cancel" => act(ws::cancel_order(&conn, i(1), t(2), now)),
            "unconfirm" => act(ws::unconfirm_order(&conn, i(1), t(2), now, &mut id)),
            "already" => J::Array(ws::already_sent(&conn, t(1), false).unwrap()),
            "list" => J::Array(ws::list_orders(&conn, t(1), "", b(3)).iter().map(|r| J::Object(r.0.iter().map(|(k, v)| (k.clone(), num(v))).collect())).collect()),
            "again" => {
                let before = ws::identity(&conn, i(1)).unwrap();
                sql(&format!("UPDATE {} SET 管理番号 = 管理番号 + 1000 WHERE 管理番号 = ?", ws::TABLE), vec![v(1)]);
                let got = ws::find_again(&conn, i(1), before.as_ref()).unwrap();
                sql(&format!("UPDATE {} SET 管理番号 = 管理番号 - 1000 WHERE 管理番号 = ?", ws::TABLE), vec![Value::Int(i(1) + 1000)]);
                json!(got)
            }
            "cut_send" => {
                let r = &s[1];
                let rep = cr::Report { title: r["title"].as_str().unwrap().into(), sheets: list(&r["sheets"]).iter().map(|x| x.as_str().unwrap().into()).collect(),
                                       paper: "A4".into(), orientation: "landscape".into(), margin_mm: r["margin_mm"].clone(), extra_css: r["extra_css"].as_str().unwrap().into() };
                let r = cr::send(&conn, &rep, t(2), t(3), t(4), b(5), b(6), now, &mut id).unwrap();
                if r.ok {
                    cuts.push(r.request_id.clone());
                }
                done(&r)
            }
            "cut_mark" => done(&cr::mark(&conn, cuts.get(i(1) as usize).map_or("無い", |x| x), t(2), t(3), t(4), now).unwrap()),
            "sync" => {
                if let Some(c) = cuts.get(i(1) as usize) {
                    sql(&format!("INSERT INTO {} (依頼ID, 状態, 端末, 側, 日時) VALUES (?, ?, ?, '現場', ?)", cr::EVENT_TABLE), vec![Value::Text(c.clone()), v(2), v(3), Value::Text(now.into())]);
                }
                J::Null
            }
            "cut_list" => {
                let un = cr::unsent_ids(&conn);
                let conv = |rs: Vec<cr::Request>| J::Array(rs.iter().map(|r| cr::to_dict(r, t(2), b(3), &un)).collect());
                json!([conv(cr::recent(&conn, 10).unwrap()), conv(cr::open_for_lot(&conn, t(1)).unwrap()), cr::unread_count(&conn).unwrap()])
            }
            "cut_report" => {
                let rid = if i(1) >= 0 { cuts.first().cloned().unwrap_or_default() } else { "無い".into() };
                cr::report_of(&conn, &rid).map(|r| json!([r.title, r.sheets, r.paper, r.orientation, r.margin_mm, r.extra_css])).unwrap_or(J::Null)
            }
            "raw" => {
                sql("INSERT INTO \"資材パレット注文管理\" (登録日時, LotNo, 品名, 発注コード, 単位, 厚, 幅, 丈, 発注数, 確認済み) VALUES (?, 'R', ?, 'C', '台', 1, 1, 1, ?, ?)", (1..5).map(v).collect());
                J::Null
            }
            _ => match (oe::parse_day(t(2)), oe::parse_day(t(3))) {
                (Some(a), Some(z)) => {
                    let r = oe::export(&conn, t(1), a, z, &dir, &end).unwrap();
                    json!([r.ok, r.message.replace(dir.to_str().unwrap(), "<D>"), r.path.map(|p| String::from_utf8(std::fs::read(p).unwrap()).unwrap())])
                }
                _ => J::Null,
            },
        };
        let label = json!([now, s]);
        d.eq("答え", &label, got, &st["got"]);
        let mut change = Map::new();
        for t in ["資材パレット注文管理", "パレット在庫引当", "切断依頼", "切断依頼状態", "発注コメント"] {
            let rows = dump(&conn, t);
            let before = last.entry(t).or_default();
            if rows != *before {
                let moved: Vec<J> = rows.iter().enumerate().filter(|(n, r)| before.get(*n) != Some(*r)).map(|(n, r)| json!([n, r])).collect();
                change.insert(t.into(), json!([rows.len(), moved]));
                *before = rows;
            }
        }
        d.eq("手元DB", &label, J::Object(change), &st["change"]);
    }
    d.done(steps.len());
}
