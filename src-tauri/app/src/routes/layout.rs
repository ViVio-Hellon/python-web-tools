//! 棚検索(元: `app/routes/layout.py`)。図の手直しの受け口は簡易在庫(`inventory.rs`)と共通
use base64::Engine;
use pt_biz::log;
use serde_json::{json, Value as J};

use super::Answer;
use crate::drawing::Drawing;
use crate::frame::{Ctx, Maps};
use crate::sel::{Op, BAD_INPUT, FAILED, NOT_LISTED};
use crate::shelf::{Shelf, NOT_ALLOWED};
use crate::web::{to_float, Reply};

const IMAGE_KINDS: [&str; 4] = ["png", "jpeg", "gif", "webp"];
const IMAGE_MAX: usize = 4 * 1024 * 1024;

/// 図の手直しの頼みを行う。受け持たない頼みなら None
pub fn edit(c: &Ctx, map: &mut Drawing, what: &[&str]) -> Option<Result<Op, Reply>> {
    let b = c.req.json();
    let bad = |code: &str, why: &str| Some(Err(Reply::error(400, code, why)));
    let num = |k: &str| to_float(b.get(k));
    let got = match what {
        ["move"] => match (num("x"), num("y")) {
            (Some(x), Some(y)) => map.shift(&b.text("name"), x, y),
            _ => return bad("bad_point", "移動先を指定してください。"),
        },
        ["resize"] => match (num("w"), num("h")) {
            (Some(w), Some(h)) => map.resize(&b.text("name"), w, h),
            _ => return bad("bad_size", "大きさを指定してください。"),
        },
        ["arrange"] => {
            let names: Option<Vec<String>> = b.get("names").and_then(J::as_array).and_then(|a| a.iter().map(|n| n.as_str().map(String::from)).collect());
            let Some(names) = names else { return bad("bad_names", &format!("並べる{}を選んでください。", map.kind.thing)) };
            map.arrange(&names, &b.text("op"))
        }
        ["background", "place"] => match (num("x"), num("y"), num("scale")) {
            (Some(x), Some(y), Some(s)) => map.place_background(x, y, s),
            _ => return bad("bad_point", "背景の位置と倍率を指定してください。"),
        },
        ["background"] => {
            let image = b.text("image");
            if !image.is_empty() && !IMAGE_KINDS.iter().any(|k| image.starts_with(&format!("data:image/{k};base64,"))) {
                return bad("bad_image", "画像は PNG / JPEG / GIF / WebP を選んでください。");
            }
            if image.chars().count() > IMAGE_MAX {
                return bad("too_large", "画像が大きすぎます(4MBまで)。縮小してから選んでください。");
            }
            map.set_background(image)
        }
        ["save"] => Ok(map.save()),
        _ => return None,
    };
    Some(Ok(got.unwrap_or_else(|refused| refused)))
}
/// 図の背景画像
pub fn background(map: &Drawing) -> Reply {
    let image = &map.plan.background.image;
    let Some(data) = image.strip_prefix("data:") else { return Reply::error(404, "no_background", "背景画像は設定されていません") };
    let read = data.split_once(',').and_then(|(head, body)| Some((head.split(';').next()?.to_string(), base64::engine::general_purpose::STANDARD.decode(body).ok()?)));
    match read {
        Some((kind, raw)) => Reply::new(200, if kind.is_empty() { "application/octet-stream" } else { &kind }, raw),
        None => {
            log::warn("app.routes.layout", "背景画像を読めません(壊れた data: URL)");
            Reply::error(404, "no_background", "背景画像を読めませんでした")
        }
    }
}

fn shelf<'m>(c: &Ctx, maps: &'m mut Maps) -> &'m mut Shelf {
    let s = maps.shelf.get_or_insert_with(|| Shelf::open(c.env()));
    s.follow_master(c.env());
    s
}
fn state(c: &Ctx, s: &mut Shelf) -> J {
    let handoff = c.desk().work.map_items.len();
    let mut v = s.view(c.env(), handoff);
    v["master_note"] = json!(std::mem::take(&mut s.note));
    v
}
pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let what = match (method, parts) {
        ("GET", ["layout"]) => return page(c),
        ("GET", ["api", "layout", "state"]) => return Ok(Some(Reply::json(200, &state(c, shelf(c, &mut c.maps()))))),
        ("GET", ["api", "layout", "map", "background"]) => return Ok(Some(background(&shelf(c, &mut c.maps()).map))),
        ("POST", ["api", "layout", what @ ..]) => what,
        _ => return Ok(None),
    };
    let known = ["search", "from-selection", "select", "base-point", "edit", "move", "arrange", "resize", "background", "add", "base", "remove", "save", "reset"];
    if !what.first().is_some_and(|w| known.contains(w)) {
        return Ok(None);
    }
    let (b, e, mut maps) = (c.req.json(), c.env(), c.maps());
    let s = shelf(c, &mut maps);
    let name = b.text("name");
    let said = match what {
        ["search"] => s.search(e, &b.text("width"), &b.text("length")),
        ["from-selection"] => {
            let items = c.desk().work.map_items.clone();
            s.show_selection(e, &items)
        }
        ["select"] => s.select(&name),
        ["base-point"] => s.set_base_point(e, &name),
        ["edit"] => s.set_editing(e, b.on("on")),
        ["add"] => s.add(&name).unwrap_or_else(|r| r),
        ["base", "add"] => s.add_base(e, &name).unwrap_or_else(|r| r),
        ["remove"] => s.remove(e, &name).unwrap_or_else(|r| r),
        ["reset"] => s.reset(),
        other => match edit(c, &mut s.map, other) {
            Some(Ok(op)) => op,
            Some(Err(reply)) => return Ok(Some(reply)),
            None => return Ok(None),
        },
    };
    let status = match said.reason {
        _ if said.ok => 200,
        BAD_INPUT | NOT_LISTED => return Ok(Some(Reply::error(400, said.reason, &said.message))),
        FAILED => 500,
        NOT_ALLOWED => 403,
        _ => 422,
    };
    let mut v = state(c, s);
    v["message"] = json!(said.message);
    c.app.note_unsaved(&maps);
    Ok(Some(Reply::json(status, &v)))
}
fn page(c: &Ctx) -> Answer {
    let mut maps = c.maps();
    let s = shelf(c, &mut maps);
    let handed = {
        let w = &mut c.desk().work;
        (w.map_arrived && !w.map_items.is_empty()).then(|| {
            w.map_arrived = false;
            w.map_items.clone()
        })
    };
    if let Some(items) = handed {
        s.show_selection(c.env(), &items);
    }
    let handoff = c.desk().work.map_items.len();
    let v = s.view(c.env(), handoff);
    c.app.note_unsaved(&maps);
    c.page("layout.html", "layout", json!({"view": v, "state": v})).map(Some)
}
