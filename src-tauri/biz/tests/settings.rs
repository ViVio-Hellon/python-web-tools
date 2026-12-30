//! 土5 設定・配布設定・権限・管理パスワード: Python と全件同じか
mod common;

use std::path::{Path, PathBuf};

use common::*;
use pt_biz::access::{self as ac, Identity, Resolver};
use pt_biz::distribution::{self as dist, Env};
use pt_biz::settings::{self as st, AdminPassword, UserSettings};
use serde_json::{json, Value as J};

fn s(v: &J) -> &str {
    v.as_str().unwrap_or("")
}

/// 既定の管理パスワード(見本にもコードにも書かない。Python の設定から読む)
fn default_password() -> String {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging_tool/config.py")).unwrap();
    let line = text.lines().find(|l| l.contains("os.environ.get(\"PACKAGING_TOOL_ADMIN_PASSWORD\"")).unwrap();
    line.rsplit('"').nth(1).unwrap().to_string()
}

fn temp(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("pt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    pt_biz::source_db::abspath(&base)
}

fn settings_at(path: &Path) -> UserSettings {
    let mut u = UserSettings::new(path);
    u.retry = vec![];
    u
}

#[test]
fn 設定ファイルと管理パスワード() {
    let g = golden("土5_設定.json");
    let base = temp("set");
    let rel = |t: &str| t.replace(&base.to_string_lossy().into_owned(), "<D>");
    let mut d = Diff::new();
    for x in list(&g["states"]) {
        let path = base.join(format!("{}.json", s(&x["label"])));
        if let Some(raw) = x["raw"].as_str() {
            std::fs::write(&path, raw).unwrap();
        }
        let u = settings_at(&path);
        let (state, why) = u.state();
        d.eq("state", &x["label"], json!(state), &x["state"]);
        d.eq("理由の頭", &x["label"], json!(rel(why.split(": ").next().unwrap_or(""))), &x["head"]);
        d.eq("load_all", &x["label"], J::Object(u.load_all()), &x["load_all"]);
        d.eq("position", &x["label"], json!(u.get_position(st::DEFAULT_POSITION)), &x["position"]);
        d.eq("position_label", &x["label"], json!(u.get_position_label()), &x["label_pos"]);
        d.eq("theme", &x["label"], json!(u.get_theme()), &x["theme"]);
        d.eq("position_set", &x["label"], json!(u.is_position_set()), &x["position_set"]);
        if state != "ok" {
            d.eq("読めないときは保存しない", &x["label"], json!(u.save("x", json!("y"))), &x["save"]);
        }
    }
    let path = base.join("save.json");
    let u = settings_at(&path);
    for x in list(&g["saves"]) {
        let ok = u.save(s(&x["key"]), x["value"].clone());
        d.eq("save", &x["key"], json!(ok), &x["ok"]);
        d.eq("保存した形(バイト)", &x["key"], json!(std::fs::read_to_string(&path).unwrap()), &x["bytes"]);
        d.eq("position", &x["key"], json!(u.get_position(st::DEFAULT_POSITION)), &x["position"]);
        d.eq("theme", &x["key"], json!(u.get_theme()), &x["theme"]);
    }
    let a = json!([u.set_theme("blue"), u.get_theme(), u.set_theme("dark"), u.get_theme()]);
    d.eq("set_theme", &json!("theme"), a, &g["set_theme"]);
    for c in list(&g["canonical"]) {
        d.eq("canonical_position", &c[0], json!(st::canonical_position(s(&c[0]))), &c[1]);
    }
    // 管理パスワード
    let salt: Vec<u8> = (0..16).collect();
    let p = &g["password"];
    d.eq("encode(20万回)", &json!("abcd"), json!(st::encode("abcd", &salt, st::ITERATIONS)), &p["encoded"]);
    d.eq("encode(1000回)", &json!("abcd"), json!(st::encode("abcd", &salt, 1000)), &p["fast"]);
    for m in list(&p["matches"]) {
        d.eq("matches", &m[0], json!(st::matches("abcd", s(&m[0]))), &m[1]);
    }
    let pw_settings = settings_at(&base.join("pw.json"));
    let admin = AdminPassword { settings: &pw_settings, default: default_password() };
    let mut got = Vec::new();
    for step in list(&p["steps"]["steps"]) {
        let arg = |i: usize| if s(&step[i]) == "<既定>" { default_password() } else { s(&step[i]).to_string() };
        if s(&step[0]) == "verify" {
            got.push(json!(admin.verify(&arg(1))));
        } else {
            let r = admin.change(&arg(1), &arg(2), &arg(3), &salt);
            got.push(json!([r.ok, r.message, r.reason]));
        }
    }
    d.eq("change の流れ", &json!("steps"), json!(got), &p["steps"]["results"]);
    let _ = std::fs::remove_dir_all(&base);
    d.done(list(&g["states"]).len());
}

#[test]
fn 権限はpythonと全件同じ() {
    let g = golden("土5_設定.json");
    let a = &g["access"];
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(&format!("CREATE TABLE {} (管理番号 INTEGER PRIMARY KEY, ログインID, PC名, 権限, 有効, 備考)", ac::TABLE)).unwrap();
    for r in list(&a["rows"]) {
        let v: Vec<pt_biz::pynum::Value> = list(r).iter().map(value).collect();
        conn.execute(&format!("INSERT INTO {} (ログインID, PC名, 権限, 有効, 備考) VALUES (?,?,?,?,?)", ac::TABLE), rusqlite::params_from_iter(&v)).unwrap();
    }
    let rules = ac::load_rules(&conn, false, &[]).unwrap();
    let mut d = Diff::new();
    d.eq("rules", &json!("rules"), json!(rules.iter().map(ac::Rule::to_json).collect::<Vec<_>>()), &a["rules"]);
    let resolver = Resolver::default();
    for p in list(&a["per"]) {
        let id = Identity { login_id: s(&p["id"][0]).into(), pc_name: s(&p["id"][1]).into() };
        let grant = resolver.resolve(&conn, &id);
        let l = &p["id"];
        d.eq("grant", l, grant.to_json(), &p["grant"]);
        d.eq("startup_mode", l, json!(grant.startup_mode()), &p["startup"]);
        d.eq("lines", l, json!(ac::lines(&rules, &id)), &p["lines"]);
        d.eq("leader", l, json!(ac::is_leader(&rules, &id)), &p["leader"]);
        d.eq("admin", l, json!(ac::is_admin(&rules, &id)), &p["admin"]);
        d.eq("can_order", l, json!(ac::can_order(&rules, &id)), &p["can_order"]);
        let ls = ac::line_state(&rules, &id);
        d.eq("line_state", l, ls, &p["line_state"]);
        d.eq("explain", l, json!(ac::explain(&grant, Some(&rules))), &p["explain"]);
        d.eq("explain_grant", l, json!(ac::explain_grant(&grant)), &p["explain_grant"]);
    }
    let reg: serde_json::Map<String, J> = ac::registered_lines(&rules).into_iter().map(|(k, v)| (k, json!(v))).collect();
    d.eq("registered_lines", &json!("reg"), J::Object(reg), &a["registered"]);
    let me = Identity { login_id: "me".into(), pc_name: "MYPC".into() };
    d.eq("problems", &json!("problems"), json!(ac::problems(&rules, &me)), &a["problems"]);
    let typos: serde_json::Map<String, J> = ac::typo_codes(&rules).into_iter().map(|(k, v)| (k, json!(v))).collect();
    d.eq("typo_codes", &json!("typos"), J::Object(typos), &a["typos"]);
    d.eq("foreign_codes", &json!("foreign"), json!(ac::foreign_codes(&rules)), &a["foreign"]);
    d.eq("summarize", &json!("summarize"), json!(ac::summarize(&["mode:material".into(), "x".into(), "mode:field".into()])), &a["summarize"]);
    let empty = rusqlite::Connection::open_in_memory().unwrap();
    d.eq("表が無い", &json!("no_table"), Resolver::default().resolve(&empty, &Identity { login_id: "a".into(), pc_name: "b".into() }).to_json(), &a["no_table"]);
    let other = rusqlite::Connection::open_in_memory().unwrap();
    other.execute_batch(&format!("CREATE TABLE {0} (管理番号 INTEGER PRIMARY KEY, ログインID, PC名, 権限, 有効, 備考); \
                                  INSERT INTO {0} (ログインID, PC名, 権限, 有効) VALUES ('a', 'b', 'other:x', 1)", ac::TABLE)).unwrap();
    d.eq("ほかのツールの行だけ", &json!("only_other"), Resolver::default().resolve(&other, &Identity { login_id: "a".into(), pc_name: "b".into() }).to_json(), &a["only_other"]);
    // difflib と同じ近さ
    let mut known: Vec<String> = ac::permissions().into_iter().map(|(c, _, _)| c).collect();
    known.sort();
    for w in list(&g["difflib"]) {
        let word: Vec<char> = s(&w[0]).chars().collect();
        let r: Vec<J> = known.iter().map(|k| {
            let x = ac::ratio(&k.chars().collect::<Vec<_>>(), &word);
            json!({"f": pt_biz::pynum::repr((x * 1e12).round() / 1e12)})
        }).collect();
        // 丸め方の差を避けるため、近さは小数で比べる
        let want: Vec<J> = list(&w[1]).iter().map(|x| json!({"f": pt_biz::pynum::repr((x.as_f64().unwrap() * 1e12).round() / 1e12)})).collect();
        d.eq("ratio", &w[0], json!(r), &json!(want));
        d.eq("close_match", &w[0], json!(ac::close_match(s(&w[0]), &known, ac::TYPO_CUTOFF)), &w[2]);
    }
    d.done(list(&a["per"]).len());
}

#[test]
fn 配布設定はpythonと全件同じ() {
    let g = golden("土5_設定.json");
    let base = temp("dist");
    let rel = |t: &str| t.replace(&base.to_string_lossy().into_owned(), "<D>");
    let term = |k: &str| base.join("端末").join(format!("{k}.json"));
    let shipped = |k: &str| base.join("出荷").join(format!("{k}.json"));
    for k in ["floor_plan", "pallet_map"] {
        std::fs::create_dir_all(shipped(k).parent().unwrap()).unwrap();
        std::fs::write(shipped(k), "{\"出荷\": 1}").unwrap();
    }
    let keys = ["floor_plan", "pallet_map"];
    let mut d = Diff::new();
    let salt: Vec<u8> = (0..16).collect();
    let flow = list(&g["dist"]["flow"]);
    let mut i = 0;
    let mut check = |label: &str, user: &Path, res: Option<dist::Outcome>, d: &mut Diff| {
        let want = &flow[i];
        i += 1;
        let u = settings_at(user);
        let env = Env { dir: base.join("配布設定"), settings: &u, admin: AdminPassword { settings: &u, default: default_password() },
                        terminal_maps: keys.iter().map(|k| (k.to_string(), term(k))).collect(),
                        default_maps: keys.iter().map(|k| (k.to_string(), shipped(k))).collect(),
                        now: "2026-12-30 09:08:07".into(), node: "配る端末".into() };
        let result = res.map(|r| json!({"ok": r.ok, "message": rel(&r.message), "reason": r.reason, "applied": r.applied, "kept": r.kept}));
        d.eq("result", &json!(label), result.unwrap_or(J::Null), &want["result"]);
        let bundle = dist::read(&env, &keys).map(|b| {
            let mut maps: Vec<&str> = b.maps.iter().map(|(k, _)| k.as_str()).collect();
            maps.sort();
            json!({"settings": b.settings, "maps": maps, "created_at": b.created_at, "created_on": b.created_on,
                   "fingerprint": b.fingerprint(), "contents": dist::summary_contents(&b)})
        });
        d.eq("bundle", &json!(label), bundle.unwrap_or(J::Null), &want["bundle"]);
        let user_text = std::fs::read_to_string(user).ok();
        d.eq("この端末の設定(バイト)", &json!(label), json!(user_text), &want["user"]);
        let mut files = serde_json::Map::new();
        let mut all: Vec<PathBuf> = Vec::new();
        fn walk(p: &Path, out: &mut Vec<PathBuf>) {
            if let Ok(r) = std::fs::read_dir(p) {
                for e in r.flatten() {
                    let x = e.path();
                    if x.is_dir() { walk(&x, out) } else { out.push(x) }
                }
            }
        }
        walk(&base, &mut all);
        all.sort();
        for f in all {
            let r = f.strip_prefix(&base).unwrap().to_string_lossy().into_owned();
            if r.contains("配布設定") || r.contains("端末") {
                let t = std::fs::read_to_string(&f).unwrap_or_default();
                files.insert(r, json!(t.trim_start_matches('\u{feff}')));
            }
        }
        d.eq("ファイル", &json!(label), J::Object(files), &want["files"]);
    };
    fn env_for<'a>(u: &'a UserSettings, base: &Path) -> Env<'a> {
        let keys = ["floor_plan", "pallet_map"];
        Env { dir: base.join("配布設定"), settings: u, admin: AdminPassword { settings: u, default: default_password() },
              terminal_maps: keys.iter().map(|k| (k.to_string(), base.join("端末").join(format!("{k}.json")))).collect(),
              default_maps: keys.iter().map(|k| (k.to_string(), base.join("出荷").join(format!("{k}.json")))).collect(),
              now: "2026-12-30 09:08:07".into(), node: "配る端末".into() }
    }
    let user = base.join("dist_user.json");
    let newer = base.join("dist_new.json");
    {
        let u = settings_at(&user);
        u.save("master_db_dir", json!("\\\\srv\\マスタ"));
        u.save("auto_import_on_start", json!(false));
        u.save("lot_db2_files", json!({"仕掛ロット": "SIKALOT2.sqlite3", "LS4": ""}));
        u.save("admin_password", json!(st::encode("efgh", &salt, 1000)));
    }
    check("はじめ", &user, None, &mut d);
    let u = settings_at(&user);
    let e = env_for(&u, &base);
    let r = dist::export(&e, "違う", &["master_db_dir"], &[], &keys);
    check("違うパスワード", &user, Some(r), &mut d);
    let r = dist::export(&e, "efgh", &["x"], &[], &keys);
    check("知らない項目", &user, Some(r), &mut d);
    let r = dist::export(&e, "efgh", &[], &[], &keys);
    check("何も選ばない", &user, Some(r), &mut d);
    let r = dist::export(&e, "efgh", &["lot_db_dir"], &[], &keys);
    check("既定のままだけ", &user, Some(r), &mut d);
    let r = dist::export(&e, "efgh", &["master_db_dir", "auto_import_on_start", "lot_db2_files", "admin_password", "lot_db_dir"], &["floor_plan"], &keys);
    check("書き出す", &user, Some(r), &mut d);
    let un = settings_at(&newer);
    let en = env_for(&un, &base);
    let r = dist::apply_on_start(&en, &keys);
    check("配った先で読む", &newer, Some(r), &mut d);
    un.save("master_db_dir", json!("\\\\srv\\この端末で変えた"));
    std::fs::write(term("floor_plan"), "{\"端末で直した\": 1}").unwrap();
    let r = dist::apply_on_start(&en, &keys);
    check("2回目は読まない", &newer, Some(r), &mut d);
    u.save("auto_import_on_start", json!(true));
    let r = dist::export(&e, "efgh", &["master_db_dir", "auto_import_on_start"], &["pallet_map"], &keys);
    check("書き出し直す", &user, Some(r), &mut d);
    let r = dist::apply_on_start(&en, &keys);
    check("書き出し直したものを読む", &newer, Some(r), &mut d);
    let r = dist::reapply(&en, "efgh", &keys);
    check("読み込み直す", &newer, Some(r), &mut d);
    let broken = base.join("dist_broken.json");
    std::fs::write(&broken, "{壊れ").unwrap();
    let ub = settings_at(&broken);
    let eb = env_for(&ub, &base);
    let bundle = dist::read(&eb, &keys).unwrap();
    let r = dist::apply(&eb, &bundle, false);
    check("壊れた設定の端末", &broken, Some(r), &mut d);
    let r = dist::remove(&eb, "違う");
    check("消す(違う)", &broken, Some(r), &mut d);
    let r = dist::remove(&e, "efgh");
    check("消す", &user, Some(r), &mut d);
    for x in list(&g["dist"]["show"]) {
        let v = match &x[0] { J::Object(o) if o.len() == 1 && o.contains_key("f") => json!(float(&x[0])), o => o.clone() };
        d.eq("show", &x[0], json!(dist::show(&v)), &x[1]);
    }
    let _ = std::fs::remove_dir_all(&base);
    d.done(flow.len());
}

#[test]
fn jsonの読めない理由はpythonと同じ文() {
    let g = golden("土5_設定.json");
    let mut d = Diff::new();
    for x in list(&g["json_errors"]) {
        let got = pt_biz::pyjson::loads(s(&x[0])).err();
        d.eq("loads", &x[0], json!(got), &x[1]);
    }
    d.done(list(&g["json_errors"]).len());
}
