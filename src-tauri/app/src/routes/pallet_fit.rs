//! パレット適合設定(元: `app/routes/pallet_fit.py`)
use std::sync::atomic::Ordering;

use pt_biz::fit_setting::{self as fit, Applied, FitError, Now, Places};
use pt_biz::pyjson::py_str_plain;
use pt_biz::writeback::new_op_id;
use serde_json::{json, Value as J};

use super::selection::barred;
use super::settings::no;
use super::Answer;
use crate::frame::Ctx;
use crate::web::Reply;
use crate::fit::places;

fn status(reason: &str) -> u16 {
    match reason {
        fit::BAD_INPUT => 400,
        fit::NOT_FOUND => 404,
        fit::NOT_ALLOWED => 403,
        fit::CHANGED | fit::EXPIRED => 409,
        _ => 422,
    }
}
fn said(got: Result<J, FitError>) -> Answer {
    match got {
        Ok(v) => Ok(Some(Reply::json(200, &v))),
        Err(FitError(m, "internal")) => Err(m),
        Err(FitError(m, reason)) => no(status(reason), reason, &m),
    }
}
fn wrote(c: &Ctx, p: &Places, got: Applied, with_no: bool) -> Answer {
    let got = c.app.fit.follow(&c.app.hub.world, &c.conn, got);
    let mut v = json!({"ok": got.ok, "message": got.message, "history": fit::history(p, 30)});
    if with_no {
        v["log_no"] = json!(got.log_no);
    }
    if got.ok {
        return Ok(Some(Reply::json(200, &v)));
    }
    v["error"] = json!({"code": if got.reason.is_empty() { "failed" } else { &got.reason }, "message": got.message});
    Ok(Some(Reply::json(status(&got.reason), &v)))
}
pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let (hub, b, now) = (&c.app.hub, c.req.json(), Now(chrono::Local::now().naive_local()));
    let world = &hub.world;
    let raw = |k: &str| b.get(k).cloned().unwrap_or(J::Null);
    let allowed = || Places { refused: barred(c, "PalletMaster"), ..places(world) };
    match (method, parts) {
        ("GET", ["pallet-fit"]) => c.page("pallet_fit.html", "", json!({
            "display_name": c.app.conf.display_name, "version_label": format!("VER{}", c.app.conf.version), "theme": hub.settings.get_theme(), "token": c.app.conf.token, "alive_poll_ms": 20000,
            "data_epoch": hub.revs.data.load(Ordering::SeqCst), "start_width": c.req.arg_or("w", ""), "start_length": c.req.arg_or("l", "")})).map(Some),
        ("GET", ["api", "pallet-fit", "state"]) => {
            let why = barred(c, "PalletMaster");
            if c.app.live().ready {
                c.app.fit.look(world);
            }
            let place = c.app.fit.place(world);
            said(Ok(json!({"can_edit": why.is_none(), "why": why.unwrap_or_default(), "admin": hub.revs.admin.load(Ordering::SeqCst), "epoch": hub.revs.data.load(Ordering::SeqCst), "checking": place.is_null(), "where": place})))
        }
        ("GET", ["api", "pallet-fit", "history"]) => said(Ok(json!({"history": fit::history(&places(world), 30)}))),
        ("POST", ["api", "pallet-fit", "find"]) => said(fit::find(&c.conn, &raw("width"), &raw("length"))),
        ("POST", ["api", "pallet-fit", "plan"]) => {
            let (p, req) = (places(world), J::Object(b.0.clone()));
            let made = if req["kind"] == "size" { fit::plan_size(&c.conn, &req, &p, &now, new_op_id()) } else { fit::plan_fit(&c.conn, &req, &p, &now, new_op_id()) };
            said(made.map(|plan| json!({"ok": true, "plan": plan})))
        }
        ("POST", ["api", "pallet-fit", "check"]) => said(fit::check_product(&py_str_plain(&raw("plan_id")), &raw("width"), &raw("length"))),
        ("POST", ["api", "pallet-fit", "apply"]) => {
            let p = allowed();
            wrote(c, &p, fit::apply(&b.text_or("plan_id"), &p, &now), true)
        }
        ("POST", ["api", "pallet-fit", "undo"]) => {
            let p = allowed();
            wrote(c, &p, fit::undo(&raw("log_no"), &p, &now), false)
        }
        _ => Ok(None),
    }
}
