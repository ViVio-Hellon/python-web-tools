//! 業6 パレット適合設定(探す・見本・反映・元に戻す)が Python と同じか。2台同時も
mod common;
use std::path::Path;

use common::share::*;
use common::*;
use pt_biz::fit_setting as fs;
use rusqlite::Connection;
use serde_json::{json, Value as J};

fn local_db(tables: &Tables) -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    for (name, t) in tables {
        conn.execute_batch(&format!("DELETE FROM [{name}]")).unwrap();
        fill(&conn, name, &t["rows"]);
    }
    conn
}

#[test]
fn パレット適合設定はpythonと同じ() {
    let g = golden("業6_適合設定.json");
    let mut d = Diff::new();
    let (mut total, mut applied, mut undone, mut plans, mut halfway) = (0, 0, 0, 0, 0);
    for (i, s) in list(&g["sets"]).iter().enumerate() {
        let tmp = Tmp::new();
        let (t, m) = (tmp.0.join("t.sqlite3"), tmp.0.join("m.sqlite3"));
        build(&t, &base(&g, s, "t"));
        build(&m, &base(&g, s, "m"));
        let local = local_db(&base(&g, s, "l"));
        let (mut want_t, mut want_m) = (base(&g, s, "t"), base(&g, s, "m"));
        for (n, step) in list(&s["steps"]).iter().enumerate() {
            let step: J = serde_json::from_str(step.as_str().unwrap()).unwrap();
            let what = step["what"].as_str().unwrap();
            if what == "sql" {
                let path = if step["file"] == "master" { &m } else { &t };
                Connection::open(path).unwrap().execute_batch(step["sql"].as_str().unwrap()).unwrap();
                (want_t, want_m) = (dump(&t), dump(&m));
                continue;
            }
            total += 1;
            let here = |k: &str, p: &Path| if list(&step["gone"]).iter().any(|x| x == k) { json!("") } else { json!(p) };
            let mut body = json!({"threshold": here("threshold", &t), "threshold_why": step["why"][0], "master": here("master", &m), "master_why": step["why"][1], "backup": tmp.0.join("backup"),
                                  "refused": step["refused"], "pc": "PC-1", "login": "user1", "now": step["now"], "req": plainly(&step["body"])});
            for k in ["plan_id", "log_no"] {
                body[k] = step["body"][k].clone();
            }
            let got = fs::ask(&local, what, &body, &mut || format!("g{i}-{n}")).unwrap().unwrap();
            let mut want = match &step["refused_by"] {
                J::Null => json!({"got": step["got"]}),
                r => json!({"refused": r[0], "reason": r[1]}),
            };
            let mut got = root(&got, &tmp.0);
            if let (true, Some(o)) = (what == "fit_apply" || what == "fit_undo", got.get_mut("got").and_then(J::as_object_mut)) {
                let follow = o.remove("follow").unwrap() == true;
                let master = o.remove("master").unwrap() == true;
                assert!(follow || !master);
                applied += (follow && what == "fit_apply") as i32;
                undone += (follow && what == "fit_undo") as i32;
                halfway += (follow && o["ok"] == false) as i32;
            }
            plans += (what == "fit_plan" && step["refused_by"].is_null()) as i32;
            if what == "fit_history" {
                want["got"] = plainly(&want["got"]);
            }
            let at = json!([i, n, what, step["body"]]);
            d.eq("答え", &at, got, &want);
            patch(&mut want_t, &step["t"]);
            patch(&mut want_m, &step["m"]);
            for (name, path, want) in [("閾値", &t, &want_t), ("梱包資材", &m, &want_m)] {
                let now = dump(path);
                d.eq("表の数", &at, json!(now.keys().collect::<Vec<_>>()), &json!(want.keys().collect::<Vec<_>>()));
                for (k, v) in &now {
                    d.eq(&format!("{name} {k}"), &at, v["rows"].clone(), &want[k]["rows"]);
                    d.eq("作り", &at, json!(same_words(v["ddl"].as_str().unwrap())), &json!(same_words(want[k]["ddl"].as_str().unwrap())));
                }
            }
            for (name, t) in step["l"].as_object().into_iter().flatten() {
                fill(&local, name, &t["rows"]);
            }
        }
    }
    eprintln!("全 {total} / 見本 {plans} / 反映 {applied} / 途中 {halfway} / 戻す {undone}");
    assert!(plans > 150 && applied > 100 && undone > 20 && halfway > 2, "見本が足りない");
    d.done(total);
}

/// 2台が同じ見本から同時に反映しても、通るのは1台だけ。もう1台は何も書かない
/// (表に**足す**直し方だけは、2台が同時だと同じ行が2つ入る。Python も同じ。台帳 4-3)
#[test]
fn 二台が同時に反映しても書けるのは一台だけ() {
    let g = golden("業6_適合設定.json");
    for round in 0..8 {
        let s = &g["sets"][round];
        let tmp = Tmp::new();
        let (t, m) = (tmp.0.join("t.sqlite3"), tmp.0.join("m.sqlite3"));
        build(&t, &base(&g, s, "t"));
        build(&m, &base(&g, s, "m"));
        let local = local_db(&base(&g, s, "l"));
        let places = json!({"threshold": t, "master": m, "backup": tmp.0.join("backup"), "refused": null, "pc": "PC-1", "login": ""});
        let (w, l): (i64, i64) = local.query_row("SELECT 幅, 丈 FROM PalletMaster WHERE 業界 IN ('', '一般') LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let found = fs::find(&local, &json!(w), &json!(l)).unwrap();
        let fit = &found["groups"][0]["fit"];
        let option = if found["groups"][0]["rule"] == pt_biz::pallet_fit::RULE_BAND { "band" } else { "edit" };
        let n = |k: &str| fit[k].as_i64().unwrap();
        for who in ["a", "b"] {
            let mut body = places.clone();
            body["req"] = json!({"width": w, "length": l, "group": found["groups"][0]["key"], "w_min": n("巾適合min") + 1, "w_max": n("巾適合max"), "l_min": n("丈適合min"), "l_max": n("丈適合max"), "option": option});
            let got = fs::ask(&local, "fit_plan", &body, &mut || format!("two{round}{who}")).unwrap().unwrap();
            assert_eq!(got["got"]["can_apply"], true, "{got}");
        }
        let run = |who: &'static str| {
            let mut body = places.clone();
            body["plan_id"] = json!(format!("two{round}{who}"));
            std::thread::spawn(move || {
                let c = Connection::open_in_memory().unwrap();
                fs::ask(&c, "fit_apply", &body, &mut String::new).unwrap().unwrap()["got"].clone()
            })
        };
        let (a, b) = (run("a"), run("b"));
        let both = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(both.iter().filter(|r| r["ok"] == true).count(), 1, "{both:?}");
        assert_eq!(both.iter().filter(|r| r["reason"] == "changed").count(), 1, "{both:?}");
        assert_eq!(dump(&t)[fs::LOG_TABLE]["rows"].as_object().unwrap().len(), 1);
    }
}

/// 控えを写しているあいだも、ほかの台は書き込みで開ける(Windows の CopyFileEx は締め出す)
#[test]
fn 写しているあいだもほかの台は書ける() {
    let tmp = Tmp::new();
    let (from, to) = (tmp.0.join("大きい.sqlite3"), tmp.0.join("控え.sqlite3"));
    let c = Connection::open(&from).unwrap();
    c.execute_batch("CREATE TABLE 記録 (中身 BLOB); INSERT INTO 記録 VALUES (zeroblob(60000000)); CREATE TABLE 札 (数 INTEGER);").unwrap();
    drop(c);
    let over = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..6 {
                pt_biz::source_db::copy_file(&from, &to).unwrap();
            }
            over.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let mut times = 0;
        while !over.load(std::sync::atomic::Ordering::SeqCst) || times == 0 {
            let c = Connection::open(&from).unwrap();
            c.execute("INSERT INTO 札 VALUES (1)", []).unwrap_or_else(|e| panic!("{times} 回目: {e}"));
            times += 1;
        }
        eprintln!("写しているあいだに {times} 回書けた");
    });
}
