//! 包装仕様書(元: `app/routes/spec_sheet.py`)
use pt_biz::spec_sheet::{self as spec, Reply as Got};

use super::Answer;
use crate::frame::Ctx;
use crate::web::Reply;

pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let ["api", "spec-sheet", no, rest @ ..] = parts else { return Ok(None) };
    let (Some(fetcher), tail) = (c.app.hub.world.fetcher, match rest { [] => "", [one] if !one.is_empty() => one, _ => return Ok(None) }) else { return Ok(None) };
    if no.is_empty() {
        return Ok(None);
    }
    Ok(match spec::answer(fetcher, method, no, tail) {
        Got::Json(status, v) => Some(Reply::json(status, &v)),
        Got::Image(body, kind, no) => Some(Reply::new(200, &kind, body).with("Content-Security-Policy", "default-src 'none'; sandbox").with("Content-Disposition", &format!("inline; filename=\"{no}\""))),
        Got::Python => None,
    })
}
