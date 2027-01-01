//! 業6 パレット適合設定(探す・見本・反映・元に戻す)が Python と同じか。2台同時も
mod common;
use std::path::Path;

use common::*;
use pt_biz::fit_setting as fs;
use pt_biz::sqlite_toolkit::{select, utf8};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value as J};

struct Tmp(std::path::PathBuf);
impl Tmp {
    fn new() -> Tmp {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("pt_fit_{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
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
type Tables = Map<String, J>;

fn base(g: &J, s: &J, key: &str) -> Tables {
    let mut t = g["base"][s["first"]["base"].as_str().unwrap()][key].as_object().unwrap().clone();
    patch(&mut t, &s["first"][key]);
    t
}

fn fill(conn: &Connection, name: &str, rows: &J) {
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

fn build(path: &Path, tables: &Tables) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    for (name, t) in tables {
        conn.execute_batch(t["ddl"].as_str().unwrap()).unwrap();
        fill(&conn, name, &t["rows"]);
    }
    conn.execute_batch("COMMIT").unwrap();
}

fn local_db(tables: &Tables) -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    pt_biz::local_db::apply_schema(&conn).unwrap();
    for (name, t) in tables {
        conn.execute_batch(&format!("DELETE FROM [{name}]")).unwrap();
        fill(&conn, name, &t["rows"]);
    }
    conn
}

fn dump(path: &Path) -> Tables {
    let conn = Connection::open(path).unwrap();
    select(&conn, "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name", &[], &utf8).unwrap().iter().map(|t| {
        let name = t.get("name").py_str();
        let rows: Tables = select(&conn, &format!("SELECT rowid AS 行, * FROM \"{name}\""), &[], &utf8).unwrap().iter()
            .map(|r| (r.0[0].1.py_str(), json!(pt_biz::pyjson::dumps(&J::Array(r.0[1..].iter().map(|x| enc(&x.1)).collect()))))).collect();
        (name, json!({"ddl": t.get("sql").py_str(), "rows": rows}))
    }).collect()
}

fn same_words(ddl: &str) -> String {
    ddl.split_whitespace().collect::<Vec<_>>().join(" ").replace("( ", "(")
}

/// 変わった行を見本の姿に当てる
fn patch(now: &mut Tables, more: &J) {
    for (k, v) in more.as_object().into_iter().flatten() {
        if v.is_null() {
            now.remove(k);
            continue;
        }
        let table = now.entry(k.clone()).or_insert_with(|| json!({"ddl": v["ddl"], "rows": {}}));
        let rows = table["rows"].as_object_mut().unwrap();
        for (id, r) in v["rows"].as_object().unwrap() {
            if r.is_null() { rows.remove(id); } else { rows.insert(id.clone(), r.clone()); }
        }
    }
}

fn root(text: &J, root: &Path) -> J {
    let dir = serde_json::to_string(&root.to_string_lossy()).unwrap();
    serde_json::from_str(&text.to_string().replace(dir.trim_matches('"'), "{root}")).unwrap()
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

fn plainly(v: &J) -> J {
    match v {
        J::Object(o) if o.len() == 1 && o.contains_key("f") => json!(float(v)),
        J::Object(o) => J::Object(o.iter().map(|(k, v)| (k.clone(), plainly(v))).collect()),
        J::Array(a) => J::Array(a.iter().map(plainly).collect()),
        _ => v.clone(),
    }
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
