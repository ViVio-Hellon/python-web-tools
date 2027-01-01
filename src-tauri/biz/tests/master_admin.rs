//! 業1 マスタ管理(見る・直す・表と列・条件の表の用意)が Python と同じか。2台同時も
mod common;
use std::collections::{BTreeSet, HashMap};

use common::share::*;
use common::*;
use pt_biz::master_admin as ma;
use rusqlite::Connection;
use serde_json::{json, Value as J};

fn local_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    conn
}

/// 取引先の名前は見本に書いていない(手元の初期値から引いて、読み替えて比べる)
fn customer() -> String {
    let data: J = serde_json::from_str(include_str!("../data/local_schema.json")).unwrap();
    let seed = list(&data["seeds"]).iter().find(|s| s["table"] == "パレット限定条件").unwrap();
    list(&seed["rows"][0]).iter().find(|c| c[0] == "取引先名称").unwrap()[1].as_str().unwrap().to_string()
}

fn hide(v: J, name: &str) -> J {
    serde_json::from_str(&v.to_string().replace(name, "取引先A")).unwrap()
}

#[test]
fn マスタ管理はpythonと同じ() {
    let g = golden("業1_マスタ管理.json");
    let name = customer();
    let shared: Vec<J> = list(&g["shared"]).iter().map(|d| serde_json::from_str(d.as_str().unwrap()).unwrap()).collect();
    let threshold = [
        "PalletDakeThreshold", "PalletHabaThreshold", "PalletAshiThreshold", "PalletKetaThreshold", "PalletSymbolMaster", "PalletIndustryMaster", "PalletComboMaster",
    ];
    let mut d = Diff::new();
    let (mut total, mut done): (usize, HashMap<String, i32>) = (0, HashMap::new());
    for (i, s) in list(&g["sets"]).iter().enumerate() {
        let tmp = Tmp::new();
        let (m, t) = (tmp.0.join("梱包資材マスタ.sqlite3"), tmp.0.join("PalletThresholdMaster.sqlite3"));
        let (mut want_m, mut want_t) = (base(&g, s, "m"), base(&g, s, "t"));
        build(&m, &want_m);
        build(&t, &want_t);
        let local = local_db();
        for (n, step) in list(&s["steps"]).iter().enumerate() {
            let step: J = serde_json::from_str(step.as_str().unwrap()).unwrap();
            let what = step["what"].as_str().unwrap();
            if what == "sql" {
                Connection::open(if step["file"] == "m" { &m } else { &t }).unwrap().execute_batch(step["sql"].as_str().unwrap()).unwrap();
                (want_m, want_t) = (dump(&m), dump(&t));
                continue;
            }
            total += 1;
            let gone = |k: &str| list(&step["gone"]).iter().any(|x| x == k);
            let material = if gone("material") { json!("") } else { json!(m) };
            let threshold_at = if gone("threshold") { json!("") } else { json!(t) };
            let mut body: J = serde_json::from_str(&plainly(&step["body"]).to_string().replace("取引先A", &name)).unwrap();
            let before = [std::fs::read(&m).unwrap(), std::fs::read(&t).unwrap()];
            let table = body["table"].as_str().unwrap_or("").to_string();
            let path = if threshold.contains(&table.as_str()) { &threshold_at } else { &material };
            for (k, v) in [("material", &material), ("threshold", &threshold_at), ("path", path), ("dir", &json!(tmp.0)), ("label", &step["label"]), ("refused", &step["refused"]),
                           ("admin", &step["admin"]), ("now", &step["now"]), ("pc", &json!("PC-1")), ("backup", &json!(tmp.0.join("backup"))), ("diag", &json!(tmp.0.join("diag.log"))),
                           ("material_name", &json!("梱包資材マスタ.sqlite3")), ("kanban_name", &json!("看板マスタ.sqlite3")), ("threshold_name", &json!("PalletThresholdMaster.sqlite3"))] {
                body[k] = v.clone();
            }
            let at = json!([i, n, what, step["body"]]);
            let got = ma::ask(&local, &format!("master_{what}"), &body).unwrap();
            let want = plainly(&step["got"]);
            match (got, &step["raised"]) {
                (Err(why), raised) => d.eq("しくじり", &at, json!(why), raised),
                (Ok(mut got), _) => {
                    if what == "browse" {
                        let mut want = want;
                        want["tables"] = list(&want["tables"]).iter().map(|x| {
                            let mut info = shared[x[0].as_u64().unwrap() as usize].clone();
                            info["rows"] = x[1].clone();
                            info
                        }).collect();
                        want["columns"] = list(&want["columns"]).iter().map(|x| shared[x.as_u64().unwrap() as usize].clone()).collect();
                        let page = got["page"].as_object_mut().unwrap();
                        page.retain(|_, v| !matches!(v, J::Null) && *v != json!("") && *v != json!(0) && *v != json!(false) && *v != json!([]) && *v != json!("asc"));
                        for k in ["tables", "table", "source", "source_note", "source_why", "columns", "page"] {
                            d.eq(k, &at, hide(root(&got[k], &tmp.0), &name), &want[k]);
                        }
                    } else {
                        if got["ok"] == true || got["notes"].as_array().is_some_and(|n| !n.is_empty()) || got["reason"] == "write_failed" {
                            *done.entry(format!("{what}{}", if got["ok"] == false { "途中" } else { "" })).or_default() += 1;
                        }
                        d.eq("答え", &at, root(&got, &tmp.0), &want);
                    }
                }
            }
            if what == "browse" {                       // 見るだけなら1バイトも変えない
                assert!(step["m"].is_null() && step["t"].is_null());
                assert!(before == [std::fs::read(&m).unwrap(), std::fs::read(&t).unwrap()], "{at}");
                continue;
            }
            patch(&mut want_m, &step["m"]);
            patch(&mut want_t, &step["t"]);
            for (file, path, want) in [("梱包資材", &m, &want_m), ("閾値", &t, &want_t)] {
                let now = dump(path);
                d.eq("表の数", &at, json!(now.keys().collect::<BTreeSet<_>>()), &json!(want.keys().collect::<BTreeSet<_>>()));
                for (k, v) in &now {
                    d.eq(&format!("{file} {k}"), &at, hide(v["rows"].clone(), &name), &hide(want[k]["rows"].clone(), &name));
                    d.eq("作り", &at, json!(same_words(v["ddl"].as_str().unwrap())), &json!(same_words(want[k]["ddl"].as_str().unwrap())));
                }
            }
        }
    }
    eprintln!("全 {total} / {done:?}");
    for (what, least) in [("save", 60), ("add", 60), ("delete", 40), ("create", 15), ("rebuild", 8), ("column", 50), ("drop", 20), ("rules", 25), ("save途中", 5), ("add途中", 5), ("column途中", 2)] {
        assert!(done.get(what).is_some_and(|n| *n >= least), "見本が足りない: {what} {done:?}");
    }
    d.done(total);
}

/// 2台が同じ行を同時に直す・同時に同じ列を足す・同時に消すとき、通るのは1台だけ
#[test]
fn 二台が同時に書いても通るのは一台だけ() {
    for round in 0..20 {
        let tmp = Tmp::new();
        let m = tmp.0.join("m.sqlite3");
        Connection::open(&m).unwrap().execute_batch("CREATE TABLE BoardMaster (管理番号 INTEGER PRIMARY KEY, ボード幅 INTEGER, ボード丈 INTEGER, ボードタイプ TEXT, データラベル TEXT);
            INSERT INTO BoardMaster VALUES (1, 900, 1800, 'IK', ''), (2, 900, 1900, 'IK', '');").unwrap();
        let seen = json!({"管理番号": 1, "ボード幅": 900, "ボード丈": 1800, "ボードタイプ": "IK", "データラベル": ""});
        let asks = [
            ("master_save", json!({"key": 1, "values": {"ボード幅": "@"}, "seen": seen}), "no_row"),
            ("master_column", json!({"name": "予備", "kind": "int", "initial": "5"}), "already"),
            ("master_delete", json!({"key": 2, "seen": {"ボード丈": 1900}}), "no_row"),
        ];
        for (what, body, lost) in asks {
            let run = |who: i64| {
                let mut body = body.clone();
                for (k, v) in [("table", json!("BoardMaster")), ("path", json!(m)), ("material", json!(m)), ("refused", J::Null), ("pc", json!("PC")), ("now", json!("2026-11-01 08:00:00"))] {
                    body[k] = v;
                }
                if what == "master_save" {
                    body["values"]["ボード幅"] = json!(1000 + who);
                }
                std::thread::spawn(move || ma::ask(&local_db(), what, &body).unwrap().unwrap())
            };
            let (a, b) = (run(1), run(2));
            let both = [a.join().unwrap(), b.join().unwrap()];
            assert_eq!(both.iter().filter(|r| r["ok"] == true).count(), 1, "{round} {both:?}");
            // 列は、確かめる前にもう足されていれば「名前が使えない」、後なら「先を越された」
            assert!(both.iter().any(|r| r["reason"] == lost || (what == "master_column" && r["reason"] == "bad_value")), "{round} {both:?}");
        }
        assert_eq!(dump(&m)["BoardMaster"]["rows"].as_object().unwrap().len(), 1);
    }
}
