//! 簡易在庫(元: `app/routes/inventory.py`)
use pt_biz::access::FIELD;
use pt_biz::pynum::strip;
use pt_biz::stock::{self, Coming, Outcome};
use pt_biz::stock_reserve::j;
use pt_biz::{log, writeback};
use serde_json::{json, Value as J};

use super::{layout, Answer};
use crate::drawing::{Drawing, PALLETS};
use crate::frame::{Ctx, Maps};
use crate::inventory as inv;
use crate::sel::FAILED;
use crate::web::{as_int, parse_int, Reply};
use crate::world::{ACTION, PAGE};

fn map<'m>(c: &Ctx, maps: &'m mut Maps) -> &'m mut Drawing {
    maps.pallets.get_or_insert_with(|| Drawing::open(&PALLETS, c.app.conf.db.with_file_name(pt_biz::floor_plan::PALLET_FILE)))
}
/// 見る・動かす前に、ほかの端末の分を取り込む(待つのは上限まで)
fn fresh(c: &Ctx) {
    c.app.hub.world.catch_up_or_go_on(if c.req.method == "GET" { PAGE } else { ACTION }, false, "在庫を見る前");
}
fn initial(c: &Ctx, m: &Drawing) -> J {
    let handed = c.desk().work.stock_size;
    inv::initial(&c.conn, m, handed)
}
fn yes(v: J) -> Answer {
    Ok(Some(Reply::json(200, &v)))
}

pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    match (method, parts) {
        ("GET", ["inventory"]) => {
            fresh(c);
            let state = initial(c, map(c, &mut c.maps()));
            c.page("inventory.html", "inventory", json!({"state": state, "modes": inv::modes(), "symbol_presets": inv::symbols(&c.conn), "industry_presets": inv::industries(&c.conn), "unit_presets": inv::UNITS, "columns": inv::columns()})).map(Some)
        }
        ("GET", ["api", "inventory", "search"]) => {
            let (Some(w), Some(l)) = (parse_int(&c.req.arg_or("w", "")), parse_int(&c.req.arg_or("l", ""))) else { return Ok(Some(Reply::error(400, "bad_size", "幅と丈は数字で入れてください"))) };
            if w <= 0 || l <= 0 {
                return Ok(Some(Reply::error(400, "bad_size", "幅と丈は1以上で入れてください")));
            }
            fresh(c);
            yes(inv::search(&c.conn, map(c, &mut c.maps()), w, l, &c.req.arg_or("mode", "exact")))
        }
        ("GET", ["api", "inventory", "position", name]) if !name.is_empty() => {
            fresh(c);
            yes(inv::at_position(&c.conn, map(c, &mut c.maps()), name))
        }
        ("GET", ["api", "inventory", "choices"]) => {
            fresh(c);
            yes(json!({"symbols": inv::symbols(&c.conn), "industries": inv::industries(&c.conn), "map": inv::map(&c.conn, map(c, &mut c.maps()), &Default::default(), "")}))
        }
        ("GET", ["api", "inventory", "map", "background"]) => Ok(Some(layout::background(map(c, &mut c.maps())))),
        ("POST", ["api", "inventory", "map", what @ ..]) => edit(c, what),
        ("POST", ["api", "inventory", "receive"]) => receive(c),
        ("POST", ["api", "inventory", "issue"]) => issue(c),
        _ => Ok(None),
    }
}
/// 現場モードだけの操作。ほかのモードなら断り
fn field_only(c: &Ctx, what: &str) -> Option<Reply> {
    (c.app.mode() != FIELD).then(|| {
        log::info("app.routes.inventory", &format!("現場モードではないため{what}を断りました: {}", c.req.path));
        Reply::error(403, "wrong_mode", &format!("{what}は現場モードでのみ行えます。右上でモードを切り替えてください。"))
    })
}
fn edit(c: &Ctx, what: &[&str]) -> Answer {
    if !matches!(what, ["edit" | "move" | "arrange" | "resize" | "add" | "remove" | "background" | "save" | "reset"] | ["background", "place"]) {
        return Ok(None);
    }
    if let Some(r) = field_only(c, "配置編集") {
        return Ok(Some(r));
    }
    let (b, mut maps) = (c.req.json(), c.maps());
    let m = map(c, &mut maps);
    let said = match what {
        ["edit"] => m.set_editing(b.on("on")),
        ["add"] => m.add(&b.text("name")).unwrap_or_else(|r| r),
        ["remove"] => m.remove(&b.text("name")).unwrap_or_else(|r| r),
        ["reset"] => m.reset(),
        other => match layout::edit(c, m, other) {
            Some(Ok(op)) => op,
            Some(Err(reply)) => return Ok(Some(reply)),
            None => return Ok(None),
        },
    };
    if !said.ok && said.reason != FAILED {
        return Ok(Some(Reply::error(400, said.reason, &said.message)));
    }
    c.app.note_unsaved(&maps);
    drop(maps);
    fresh(c);
    let mut v = initial(c, map(c, &mut c.maps()));
    v["message"] = json!(said.message);
    if said.ok {
        return yes(v);
    }
    v["error"] = json!({"code": said.reason, "message": said.message});
    Ok(Some(Reply::json(500, &v)))
}

/// 幅・丈・台数
fn numbers(c: &Ctx) -> Result<[i64; 3], Reply> {
    let b = c.req.json();
    let one = |k: &str| as_int(b.get(k)).ok_or_else(|| Reply::error_at(400, "bad_number", "数字で入れてください", k));
    Ok([one("width")?, one("length")?, one("qty")?])
}
fn receive(c: &Ctx) -> Answer {
    let [width, length, qty] = match numbers(c) {
        Ok(n) => n,
        Err(r) => return Ok(Some(r)),
    };
    let b = c.req.json();
    let t = |k: &str| strip(&b.text(k)).to_string();
    let (position, symbol, industry, unit, note) = (t("position"), t("symbol"), t("industry"), t("unit"), t("note"));
    fresh(c);
    let got = stock::receive(&c.conn, &Coming { width, length, qty, position: &position, symbol: &symbol, industry: &industry, unit: &unit, note: &note })?;
    if got.ok {
        let _ = c.app.hub.world.sync.recompute(&c.conn);
    }
    told(c, got, "受入")
}
fn issue(c: &Ctx) -> Answer {
    if let Some(r) = field_only(c, "払い出し") {
        return Ok(Some(r));
    }
    let [width, length, qty] = match numbers(c) {
        Ok(n) => n,
        Err(r) => return Ok(Some(r)),
    };
    let position = strip(&c.req.json().text("position")).to_string();
    fresh(c);
    let got = stock::issue(&c.conn, width, length, &position, qty, &c.app.hub.who.pc_name, &mut writeback::new_op_id)?;
    told(c, got, "払出")
}
fn told(c: &Ctx, got: Outcome, label: &str) -> Answer {
    let world = &c.app.hub.world;
    let mut v = json!({"ok": got.ok, "message": got.message, "new_stock": got.stock.as_ref().map(j), "conflict": got.conflict});
    if got.ok {
        log::info("app.routes.inventory", &format!("{label}: {}", got.message));
        world.push();
        v["message"] = json!(format!("{}{}", got.message, world.queued_note()));
        return yes(v);
    }
    if got.conflict {
        log::info("app.routes.inventory", &format!("{label}: 競合 {}", got.message));
    }
    let (status, code) = if got.conflict { (409, "conflict") } else { (422, "rejected") };
    v["error"] = json!({"code": code, "message": got.message});
    Ok(Some(Reply::json(status, &v)))
}
