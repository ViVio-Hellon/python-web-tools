//! 生きているか・モード・終了(元: `app/routes/health.py`)
use std::sync::atomic::Ordering;

use pt_biz::access::{mode_label, normalize_mode, MODES};
use pt_biz::pynum::py_float;
use serde_json::{json, Value as J};

use super::Answer;
use crate::frame::{home_url, Ctx};
use crate::screens::HEADER;
use crate::web::Reply;

fn yes(v: J) -> Answer {
    Ok(Some(Reply::json(200, &v)))
}

pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    match (method, parts) {
        ("GET", [""]) => Ok(Some(Reply::redirect(home_url(&c.app.mode())))),
        ("GET", ["favicon.ico"]) => Ok(Some(Reply::html(204, ""))),
        ("GET", ["api", "health"]) => yes(health(c)),
        ("POST", ["api", "theme"]) => {
            let s = &c.app.hub.settings;
            s.set_theme(&c.req.json().text_or("theme"));
            yes(json!({"theme": s.get_theme()}))
        }
        ("POST", ["api", "mode"]) => {
            let want = normalize_mode(&c.req.json().text("mode"));
            if !MODES.iter().any(|m| m.key == want) {
                return Ok(Some(Reply::error(400, "bad_mode", "そのモードはありません。")));
            }
            if want == c.app.mode() {
                return yes(json!({"ok": true, "mode": want, "next": "", "message": ""}));
            }
            let label = mode_label(&want);
            if !c.set_mode(&want) {
                return Ok(Some(Reply::error(403, "not_allowed", &format!("{label}モードの権限がありません。設定画面で登録状況を確認してください。"))));
            }
            yes(json!({"ok": true, "mode": want, "next": home_url(&want), "message": format!("{label}モードに切り替えました")}))
        }
        ("POST", ["api", "alive"]) => {
            let b = c.req.json();
            let (screen, idle) = (b.text_or("screen_id"), &c.app.idle);
            if b.on("leaving") {
                c.app.screens.release(&screen);
            }
            if !idle.watching() {
                return yes(json!({"ok": true, "watching": false}));
            }
            let hidden = b.get("visible") == Some(&J::Bool(false));
            if b.on("leaving") {
                idle.leaving(&screen);
            } else if b.on("resumed") {
                idle.resumed(&screen, py_float(&b.text("gap_ms")).unwrap_or(0.0).max(0.0) / 1000.0, !hidden);
            } else if hidden {
                idle.hidden(&screen);
            } else {
                idle.beat(&screen, b.on("visible").then_some(true));
            }
            yes(json!({"ok": true, "watching": true}))
        }
        _ => Ok(None),
    }
}

fn health(c: &Ctx) -> J {
    let (app, conf, live) = (c.app, &c.app.conf, c.app.live());
    let screen = c.req.header(HEADER);
    let (known, beat) = (!screen.is_empty(), c.req.arg("beat").as_deref() == Some("1"));
    let revs = &app.hub.revs;
    if live.ready && beat {
        // 心拍のついでに、送れていない発注・受払・印を送り直す
        app.hub.world.retry_unsent();
    }
    let only = |on: bool, v: &dyn Fn() -> J| if on { v() } else { J::Null };
    json!({
        "app_id": conf.app_id, "display_name": conf.display_name, "version": conf.version, "app_root": conf.root.display().to_string(), "mode": live.mode, "port": conf.port, "pid": std::process::id(),
        "ready": live.ready, "stage": live.stage, "stage_key": live.stage_key, "startup_error": live.startup_error, "uptime_sec": (app.started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "screen_ok": app.screens.is_active(screen), "modes": only(known && live.ready, &|| json!(c.grant().allowed_modes())), "unsaved": only(known, &|| app.unsaved()), "busy": app.hub.world.sync.works.snapshot(),
        "auth": only(known, &|| json!({"admin": revs.admin.load(Ordering::SeqCst), "epoch": revs.auth.load(Ordering::SeqCst)})), "data_epoch": only(known, &|| json!(revs.data.load(Ordering::SeqCst))),
        "lot_plans_unseen": only(known && beat && live.ready, &|| json!(c.unseen_plans())), "lot_plans_rev": only(known, &|| json!(revs.table("予定ロット"))), "stop_request": J::Null, "notes": [], "job": J::Null,
    })
}
