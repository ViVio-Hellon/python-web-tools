//! 説明書・部品の見本・包装仕様書の図面(元: `app/routes/manual.py`・`catalog.py`・`spec_sheet.py`)
use pt_biz::spec_sheet as spec;
use serde_json::{json, Value as J};

use super::Answer;
use crate::frame::Ctx;
use crate::web::Reply;

pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    match (method, parts) {
        ("GET", ["manual"]) => c.page("manual.html", "", json!({"display_name": c.app.conf.display_name, "version_label": format!("VER{}", c.app.conf.version), "theme": c.app.hub.settings.get_theme()})).map(Some),
        ("GET", ["__catalog"]) => {
            let data: J = serde_json::from_str(include_str!("../../../biz/data/catalog.json")).map_err(|e| e.to_string())?;
            c.page("catalog.html", "", data).map(Some)
        }
        (_, ["api", "spec-sheet", no, tail @ ..]) if tail.len() < 2 => {
            let Some(fetcher) = c.app.hub.world.fetcher else { return Err("図面を取りに行く係がありません".into()) };
            Ok(match spec::answer(fetcher, method, no, tail.first().unwrap_or(&"")) {
                spec::Reply::Python => None,
                spec::Reply::Json(status, v) => Some(Reply::json(status, &v)),
                spec::Reply::Image(bytes, kind, no) => Some(Reply::new(200, &kind, bytes).with("Content-Security-Policy", "default-src 'none'; sandbox").with("Content-Disposition", &format!("inline; filename=\"{no}\""))),
            })
        }
        _ => Ok(None),
    }
}
