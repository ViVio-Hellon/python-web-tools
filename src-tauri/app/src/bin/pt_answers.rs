//! 画面の受け口に、標準入力の要求を1行ずつ流して答えを1行ずつ返す(Python と答えを並べる試験用。`tools/screen_compare.py`)
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use pt_app::frame::{App, Conf};
use pt_app::hub::{Hub, Revs};
use pt_app::sites::{Defaults, Sites};
use pt_app::sync::Sync;
use pt_app::world::World;
use pt_app::web::Req;
use pt_biz::access::Identity;
use pt_biz::settings::UserSettings;
use serde_json::{json, Value as J};

fn main() {
    let c: J = serde_json::from_str(&std::env::args().nth(1).expect("設定の JSON を渡してください")).expect("設定の JSON が読めません");
    let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
    let n = |k: &str| c[k].as_i64().unwrap_or(0);
    let conf = Conf { root: s("root").into(), db: s("db").into(), shared: s("shared").into(), local: s("local").into(), app_id: s("app_id"), version: s("version"), display_name: s("display_name"), token: s("token"),
                      port: n("port") as u16, health_poll_sec: n("health_poll_sec"), job_poll_ms: n("job_poll_ms"), bridge: false };
    let (settings, revs) = (Arc::new(UserSettings::new(s("settings").as_ref())), Arc::new(Revs::default()));
    let who = Identity { login_id: s("login_id"), pc_name: s("pc_name") };
    let shared = PathBuf::from(s("shared"));
    let defaults = Defaults { master: shared.clone(), kanban: shared.clone(), threshold: shared, lot: s("lot_dir").into(), export: s("export").into(), names: Default::default(), logs: s("log_dir").into(), logs_locked: c["log_locked"] == json!(true) };
    let sites = Arc::new(Sites { settings: settings.clone(), base: s("root").into(), local: s("local").into(), defaults, log_to: RwLock::default(), pc: who.pc_name.clone(), version: s("version") });
    let world = Arc::new(World::new(Arc::new(Sync::new(sites, revs.clone())), s("db").into(), who.clone(), None, true));
    let hub = Hub { settings, floor_plan: s("floor_plan").into(), who, revs, admin_default: s("admin_default"), world };
    if c["log"] == json!(true) {
        pt_biz::log::set_sink(Some(Box::new(|name, level, text| eprintln!("{} {name} {text}", level.name()))));
    }
    let app = App::new(conf, hub, &s("mode")).expect("始められません");
    app.live.write().unwrap().ready = true;
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let q: J = serde_json::from_str(&line.expect("要求が読めません")).expect("要求の JSON が読めません");
        let t = |k: &str| q[k].as_str().unwrap_or("").to_string();
        let headers = q["headers"].as_object().into_iter().flatten().map(|(k, v)| (k.to_lowercase(), v.as_str().unwrap_or("").to_string())).collect();
        let r = app.handle(&Req { method: t("method"), path: t("path"), query: t("query"), headers, body: t("body").into_bytes() });
        let body = String::from_utf8_lossy(&r.body).into_owned();
        writeln!(out, "{}", json!({"status": r.status, "headers": r.headers, "body": body})).unwrap();
        out.flush().unwrap();
    }
}
