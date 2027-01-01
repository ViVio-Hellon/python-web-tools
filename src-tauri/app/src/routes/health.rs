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
        ("GET", [""]) if !c.app.live().ready => Ok(Some(Reply::html(200, crate::boot_screen::render(c.app)))),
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
        ("GET", ["api", "jobs"]) => yes(c.app.jobs.to_json()),
        ("GET", ["api", "busy"]) => {
            let works = &c.app.hub.world.sync.works;
            yes(json!({"busy": works.snapshot(), "lines": works.lines()}))
        }
        ("POST", ["api", "control", "stop"]) => {
            let (code, message) = crate::control::answer(c.app, c.req.json().on("force"));
            yes(json!({"ok": true, "code": code, "message": message, "pages": 0}))
        }
        ("POST", ["api", "shutdown"]) => shutdown(c),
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

/// 走っている仕事・保存していない図があれば、止めずに理由を返す(`force` なら止める)
fn shutdown(c: &Ctx) -> Answer {
    let (app, force) = (c.app, c.req.json().on("force"));
    let (unsaved, mut running) = (app.unsaved(), app.busy_labels());
    let names: Vec<String> = unsaved.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str().map(String::from)).collect();
    let wait = |v: J| Ok(Some(Reply::json(409, &v)));
    if !force && !names.is_empty() {
        let busy = !running.is_empty();
        let message = format!("保存していない変更があります({})。{}{}", names.join("・"), if busy { "実行中の処理もあります。" } else { "" }, if busy { "保存せず、処理も中断して終了しますか?" } else { "保存せずに終了しますか?" });
        running.extend(names.iter().map(|n| format!("保存していない変更({n})")));
        return wait(json!({"stopped": false, "reason": "unsaved", "unsaved": unsaved, "running": running, "message": message}));
    }
    if !force && !running.is_empty() {
        return wait(json!({"stopped": false, "reason": "busy", "running": running, "message": "実行中の処理があります。中断して終了しますか?"}));
    }
    if app.stopper.get().is_none() {
        return Ok(Some(Reply::json(501, &json!({"stopped": false, "reason": "no_hook", "message": "このプロセスは停止操作に対応していません"}))));
    }
    pt_biz::log::info("app.routes.health", &format!("停止要求を受け付けました (force={})", if force { "True" } else { "False" }));
    app.stop_soon();
    yes(json!({"stopped": true, "message": "終了します"}))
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
        "lot_plans_unseen": only(known && beat && live.ready, &|| {
            // 共有の予定ロットとパレット適合の変更に、心拍のついでに気づく(待たない)
            app.hub.world.watch_plans();
            app.fit.look(&app.hub.world);
            json!(c.unseen_plans())
        }), "lot_plans_rev": only(known, &|| json!(revs.table("予定ロット"))), "stop_request": only(known, &|| app.remote.screen()),
        "notes": if known && beat { app.remote.take_notes() } else { vec![] }, "job": app.jobs.note(),
    })
}
