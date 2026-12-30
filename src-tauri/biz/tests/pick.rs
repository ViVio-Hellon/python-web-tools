//! 土2 取り込み元のファイルの選び方・第1パスの失敗の数え方: Python と全件同じか
mod common;

use common::*;
use pt_biz::lot_first_failures as lf;
use pt_biz::sync_sources::{self as ss, Names};
use serde_json::{json, Value as J};

fn strs(v: &J) -> Vec<String> {
    list(v).iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[test]
fn 選び方はpythonと全件同じ() {
    let g = golden("土2_選び方.json");
    let base = std::env::temp_dir().join(format!("pt-pick-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let folders: [(&str, Vec<String>); 5] = [
        ("one", ["別名マスタ.sqlite3", "SIKALOT.sqlite3", "看板マスタ.sqlite3", "x.sqlite3.pending_1", "メモ.txt"].map(String::from).to_vec()),
        ("named", ["梱包資材マスタ.db", "ほか.sqlite3"].map(String::from).to_vec()),
        ("many", ["a.sqlite3", "b.db", "c.bak-1.sqlite3", "d.bak_2.db", "e.sqlite3.tmp", "PalletThresholdMaster.sqlite3", "sikahiki.db", "f.pending_x.sqlite3"].map(String::from).to_vec()),
        ("empty", vec![]),
        ("lots", ["SIKALOT.sqlite3", "SIKAHIKI.DB", "LS4LOT.sqlite3"].map(String::from).into_iter().chain((0..10).map(|i| format!("z{i}.sqlite3"))).collect()),
    ];
    for (name, files) in &folders {
        std::fs::create_dir_all(base.join(name)).unwrap();
        for f in files {
            std::fs::write(base.join(name).join(f), b"x").unwrap();
        }
    }
    let base = pt_biz::source_db::abspath(&base);
    let rel = |t: String| t.replace(&base.to_string_lossy().into_owned(), "<D>");
    let names = Names::default();
    let mut d = Diff::new();
    for p in list(&g["pick"]) {
        let dir = base.join(p["dir"].as_str().unwrap());
        let label = &p["dir"];
        let cands: Vec<String> = ss::material_candidates(&dir, &names).iter().map(|x| rel(x.to_string_lossy().into_owned())).collect();
        d.eq("material_candidates", label, json!(cands), &p["candidates"]);
        let found = ss::find_material_db(&dir, &names);
        d.eq("find_material_db", label, found.as_ref().map_or(J::Null, |x| json!(rel(x.to_string_lossy().into_owned()))), &p["find"]);
        d.eq("material_db_missing_why", label, json!(rel(ss::material_db_missing_why(&dir, &names))), &p["why"]);
        d.eq("where_written", label, json!(rel(ss::where_written(found.as_deref(), &names))), &p["written"]);
        d.eq("describe_dir", label, json!(rel(ss::describe_dir(&dir, &["SIKALOT.sqlite3", "SIKAHIKI.sqlite3"]))), &p["describe"]);
    }
    for s in list(&g["second"]) {
        let got = ss::second_missing_columns(&strs(&s["have"]), &strs(&s["wanted"]), &strs(&s["may_lack"]));
        d.eq("second_missing_columns", &s["table"], json!(got), &s["missing"]);
    }
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    for step in list(&g["lot_first"]) {
        let (table, why, now) = (step["table"].as_str().unwrap(), step["why"].as_str().unwrap(), step["now"].as_str().unwrap());
        let result = match step["op"].as_str().unwrap() {
            "failed" => {
                let (n, counted) = lf::failed(&conn, table, why, now).unwrap();
                json!([n, counted])
            }
            "succeeded" => {
                lf::succeeded(&conn, table).unwrap();
                J::Null
            }
            _ => {
                lf::ensure(&conn).unwrap();
                conn.execute(&format!("INSERT OR REPLACE INTO \"{}\" VALUES (?, 1, ?, ?, ?)", lf::TABLE),
                             rusqlite::params![table, now, "壊れた時刻", "x"]).unwrap();
                J::Null
            }
        };
        let label = json!(format!("{} {table} {now}", step["op"]));
        d.eq("lot_first_failures", &label, result, &step["result"]);
        let items = lf::current(&conn);
        let cur: Vec<J> = items.iter().map(|i| json!({"table": i.table, "count": i.count, "since": i.since, "last": i.last,
                                                      "why": i.why, "second_used": i.second_used})).collect();
        d.eq("current", &label, json!(cur), &step["current"]);
        let notes: Vec<String> = items.iter().map(lf::note).collect();
        d.eq("note", &label, json!(notes), &step["notes"]);
    }
    let _ = std::fs::remove_dir_all(&base);
    d.done(list(&g["pick"]).len());
}
