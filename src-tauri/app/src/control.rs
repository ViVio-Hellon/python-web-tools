//! 外枠の「止めてよいか」に答える(元: `packaging_tool/control_state.py`)
use pt_biz::log;

use crate::frame::App;
use crate::{remote_stop, stop_keep};

const NAME: &str = "packaging_tool.control_state";
const STOP: i64 = 0;
const REFUSE: i64 = 3;
const FAIL: i64 = 1;

/// 残っている物(保存していない変更・走っている仕事)
pub fn left(app: &App) -> Vec<String> {
    app.unsaved_all().iter().map(|x| format!("保存していない変更({})", x.1)).chain(app.busy_labels()).collect()
}
fn decide(app: &App, force: bool) -> (i64, String) {
    let refusal = remote_stop::stop_refusal(&app.hub.world.sync.sites.master());
    let stopping = refusal.is_some() || app.remote.asked();
    let unsaved = app.unsaved_all();
    if force {
        if stopping {
            let saved = stop_keep::save(app);
            if saved.len() < unsaved.len() {
                return (FAIL, format!("管理者以外停止モード中で、保存していない変更の控えを残せないので止めませんでした(控えの場所: {})", stop_keep::dir(app).display()));
            }
            if !saved.is_empty() {
                return (STOP, format!("控えに残して終了します: {}", saved.join("、")));
            }
        }
        return (STOP, "終了します".into());
    }
    if let Some(why) = refusal {
        return (REFUSE, why.lines().next().unwrap_or("").into());
    }
    if stopping {
        return (REFUSE, "管理者以外停止モード中のため、ふつうの停止はしません(強制で止めるときは --force)".into());
    }
    if !unsaved.is_empty() {
        return (REFUSE, format!("保存していない変更があります: {}", unsaved.iter().map(|x| x.1.as_str()).collect::<Vec<_>>().join("、")));
    }
    let running = app.busy_labels();
    if !running.is_empty() {
        return (REFUSE, format!("処理中です: {}", running.join("、")));
    }
    (STOP, "終了します".into())
}
/// (終わり方の番号, 一言)
pub fn answer(app: &App, force: bool) -> (i64, String) {
    let (code, message) = decide(app, force);
    log::info(NAME, &format!("外からの停止の頼み(force={}): {code} {message}", if force { "True" } else { "False" }));
    (code, message)
}
