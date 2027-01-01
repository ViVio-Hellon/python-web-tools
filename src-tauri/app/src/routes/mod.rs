//! 画面と API の受け口(元: `app/routes/`)。どれも当てはまらなければ None(404)
mod health;
mod inventory;
mod layout;
mod log;
mod lot;
mod master;
mod memo;
mod pallet_fit;
mod papers;
mod selection;
mod settings;
mod spec;
mod trace;
mod warehouse;

use crate::frame::Ctx;
use crate::web::Reply;

pub type Answer = Result<Option<Reply>, String>;

pub fn answer(c: &Ctx) -> Answer {
    let path = c.req.path.clone();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let m = c.req.method.as_str();
    for part in [health::answer, settings::answer, lot::answer, selection::answer, inventory::answer, layout::answer, warehouse::answer, log::answer, trace::answer, master::answer, pallet_fit::answer, memo::answer, papers::answer, spec::answer] {
        if let Some(r) = part(c, m, &parts)? {
            return Ok(Some(r));
        }
    }
    Ok(None)
}
