//! 止まる前に残す控え(元: `packaging_tool/stop_keep.py`)。保存していない図と、送っていない発注の下書き。次の起動で戻す
use std::path::{Path, PathBuf};

use pt_biz::floor_plan as fp;
use pt_biz::local_db::get_connection;
use pt_biz::{log, pyjson};
use serde_json::{json, Map, Value as J};

use crate::drawing::{Drawing, PALLETS, SHELVES};
use crate::frame::{ok, App};
use crate::remote_stop::{short_time, write_json};
use crate::sel::Env;
use crate::shelf::Shelf;
use crate::work::Work;

const NAME: &str = "packaging_tool.stop_keep";
const KIND: &str = "管理者以外停止";
const SHELF: &str = "floor_plan";
const MAP: &str = "pallet_map";
const ORDERS: &str = "orders";
const ORDERS_LABEL: &str = "倉庫連携の送っていない発注の下書き";

pub fn dir(app: &App) -> PathBuf {
    app.conf.db.parent().unwrap_or(Path::new("")).join("停止控え")
}
/// 送っていない下書きの呼び名(無ければ None)
pub fn orders_left(w: &Work) -> Option<String> {
    let first = w.orders.first()?;
    let lot = first.get("lot_no").map_or(String::new(), |v| pyjson::py_str_plain(v)).trim().to_string();
    Some(format!("{ORDERS_LABEL}({}行{})", w.orders.len(), if lot.is_empty() { String::new() } else { format!("・Lot {lot}") }))
}
fn put(path: &Path, data: &J) -> bool {
    write_json(path, data, &|why| log::error(NAME, &format!("保存していない図の控えを書けませんでした{why}")))
}
fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}
fn now() -> f64 {
    chrono::Local::now().timestamp_micros() as f64 / 1e6
}
/// 残せた物の呼び名
pub fn save(app: &App) -> Vec<String> {
    let (stamp, mut saved) = (stamp(), Vec::new());
    {
        let maps = ok(app.maps.lock());
        for (key, d) in [(SHELF, maps.shelf.as_ref().map(|s| &s.map)), (MAP, maps.pallets.as_ref())] {
            let Some(d) = d.filter(|d| d.dirty) else { continue };
            let label = d.kind.unsaved;
            if put(&dir(app).join(format!("{key}-{stamp}.json")), &json!({"kind": key, "label": label, "saved_at": now(), "plan": d.plan_json()})) {
                log::keep(NAME, KIND, &format!("保存していない図を控えに残しました(管理者以外停止で強制で止める前): {label}"));
                saved.push(label.to_string());
            }
        }
    }
    saved.extend(save_orders(app));
    saved
}
pub fn save_orders(app: &App) -> Vec<String> {
    let d = ok(app.desk.lock());
    let Some(label) = orders_left(&d.work) else { return vec![] };
    if !put(&dir(app).join(format!("{ORDERS}-{}.json", stamp())), &json!({"kind": ORDERS, "label": label, "saved_at": now(), "orders": d.work.orders})) {
        return vec![];
    }
    log::keep(NAME, KIND, &format!("送っていない発注の下書きを控えに残しました(管理者以外停止): {label}"));
    vec![label]
}

fn kept(dir: &Path, key: &str) -> Vec<PathBuf> {
    let head = format!("{key}-");
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&head) && n.to_string_lossy().ends_with(".json"))).collect();
    v.sort();
    v
}
/// 戻した控えは「戻した」へ移す
fn done(dir: &Path, key: &str) {
    let to = dir.join("戻した");
    let go = || {
        std::fs::create_dir_all(&to)?;
        kept(dir, key).iter().try_for_each(|p| std::fs::rename(p, to.join(p.file_name().unwrap_or_default())))
    };
    if let Err(e) = go() {
        log::warn(NAME, &format!("戻した控えを移せませんでした(次の起動でもう一度戻ります): {e}"));
    }
}
fn read(path: &Path) -> Result<J, String> {
    pyjson::loads(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
}
/// 控えがあれば戻す。画面に出す一言を返す
pub fn restore(app: &App) -> Vec<String> {
    let (dir, mut notes) = (dir(app), Vec::new());
    for (key, screen) in [(SHELF, "棚検索"), (MAP, "簡易在庫")] {
        let Some(path) = kept(&dir, key).pop() else { continue };
        let v = match read(&path).and_then(|v| if v["plan"].is_object() { Ok(v) } else { Err("'plan'".into()) }) {
            Ok(v) => v,
            Err(e) => {
                log::keep(NAME, KIND, &format!("保存していない図の控えを読めないので戻しませんでした(控えは残しています: {}): {e}", path.display()));
                continue;
            }
        };
        let Ok(conn) = get_connection(&app.conf.db) else { continue };
        let fallback = {
            let mut maps = ok(app.maps.lock());
            let d: &mut Drawing = if key == SHELF {
                &mut maps.shelf.get_or_insert_with(|| Shelf::open(Env { conn: &conn, hub: &app.hub })).map
            } else {
                maps.pallets.get_or_insert_with(|| Drawing::open(&PALLETS, app.conf.db.with_file_name(fp::PALLET_FILE)))
            };
            d.plan = if key == SHELF { fp::Plan::from_json(&v["plan"]) } else { fp::pallets_from(&v["plan"]) };
            (d.editing, d.dirty) = (true, true);
            app.note_unsaved(&maps);
            if key == SHELF { SHELVES.unsaved } else { PALLETS.unsaved }
        };
        let label = v["label"].as_str().filter(|s| !s.is_empty()).unwrap_or(fallback);
        let note = format!("{} に管理者の停止で保存できなかった{label}を戻しました(まだ保存していません)。{screen}の画面で確かめて「配置を保存」を押してください。要らなければ保存せずに閉じてください", short_time(v["saved_at"].as_f64().unwrap_or(0.0)));
        log::keep(NAME, KIND, &note);
        notes.push(note);
        done(&dir, key);
    }
    notes.extend(restore_orders(app, &dir));
    notes
}
fn restore_orders(app: &App, dir: &Path) -> Option<String> {
    let path = kept(dir, ORDERS).pop()?;
    let got = read(&path).and_then(|v| {
        let orders: Vec<Map<String, J>> = v["orders"].as_array().into_iter().flatten().filter_map(|o| o.as_object().cloned()).collect();
        if orders.is_empty() { Err("下書きが空です".into()) } else { Ok((v, orders)) }
    });
    let (v, orders) = match got {
        Ok(x) => x,
        Err(e) => {
            log::keep(NAME, KIND, &format!("送っていない発注の下書きの控えを読めないので戻しませんでした(控えは残しています: {}): {e}", path.display()));
            return None;
        }
    };
    {
        let mut d = ok(app.desk.lock());
        if !d.work.orders.is_empty() {
            log::keep(NAME, KIND, &format!("送っていない発注の下書きの控えがありますが、いま別の下書きがあるので戻しません(控えは残しています): {}", path.display()));
            return None;
        }
        d.work.set_orders(orders);
        d.work.orders_restored = true;
    }
    let label = v["label"].as_str().filter(|s| !s.is_empty()).unwrap_or(ORDERS_LABEL);
    let note = format!("{} に管理者の停止で送れなかった{label}を戻しました(まだ送っていません)。倉庫連携の画面で確かめて送ってください。要らなければ「入力を消す」で捨ててください", short_time(v["saved_at"].as_f64().unwrap_or(0.0)));
    log::keep(NAME, KIND, &note);
    done(dir, ORDERS);
    Some(note)
}
