//! パレット適合設定の、書いたあとの追いつきと見張り(元: `packaging_tool/fit_setting.py` の `_follow`・`state`・`refresh_in_background`)
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pt_biz::fit_setting::{self as fit, Applied, Places};
use pt_biz::imports::{self, Quiet};
use pt_biz::local_db::get_connection;
use pt_biz::log;
use pt_biz::pynum::Value;
use pt_biz::source_db as sdb;
use rusqlite::Connection;
use serde_json::{json, Value as J};

use crate::bounded::{wait_seconds, Flight};
use crate::world::World;

const NAME: &str = "packaging_tool.fit_setting";
const PALLETS: &str = "PalletMaster";
const LIMITS: &str = "パレット限定条件";
const WATCH_EVERY: Duration = Duration::from_secs(30);

/// 変更の見張り
#[derive(Default)]
struct Seen {
    at: Option<Instant>,
    running: bool,
    /// いちばん新しく見た変更の記録の番号(まだ見ていなければ None)
    latest: Option<i64>,
}
pub struct Watch {
    seen: Arc<Mutex<Seen>>,
    place: Arc<Flight<J>>,
}
impl Default for Watch {
    fn default() -> Self {
        Watch { seen: Arc::default(), place: Flight::new("pallet-fit-where") }
    }
}

/// 書く先と、見つからない理由
pub fn places(w: &World) -> Places {
    let s = &w.sync.sites;
    Places {
        threshold: s.find_threshold(), threshold_why: format!("パレット閾値マスタ({})が見つかりません。設定の「取り込み元」で {} を確かめてください。", s.names().threshold, s.threshold().display()),
        master: s.find_material(), master_why: s.material_missing_why(), backup: s.local.join("backup"), refused: None, pc: w.who.pc_name.clone(), login: w.who.login_id.clone(),
    }
}
/// 最新の記録の番号と、新しい50件(番号・種類)
fn latest(path: &Path) -> Result<(i64, Vec<(i64, String)>), String> {
    if !sdb::list_tables(path, true)?.iter().any(|t| t == fit::LOG_TABLE) {
        return Ok((0, vec![]));
    }
    let rows = sdb::read_query(path, &format!("SELECT 番号, 種類 FROM {} ORDER BY 番号 DESC LIMIT 50", sdb::quote_identifier(fit::LOG_TABLE)), &[])?;
    let rows: Vec<(i64, String)> = rows.iter().map(|r| (if let Value::Int(n) = r.get("番号") { *n } else { 0 }, r.get("種類").text_or_empty())).collect();
    Ok((rows.first().map_or(0, |r| r.0), rows))
}

impl Watch {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// 書いたあと、手元も追いつかせて、そのことを言い足す
    pub fn follow(&self, w: &World, conn: &Connection, got: Applied) -> Applied {
        if !got.follow {
            return got;
        }
        let p = places(w);
        let mut notes: Vec<String> = vec![];
        if let Some(path) = &p.threshold {
            match w.sync.import_tables(conn, path, &imports::table_list("threshold"), &Quiet, (0, 100)) {
                Ok(out) if out.unreadable.is_empty() => {
                    let _ = w.sync.mark(conn, path);
                }
                Ok(_) => {}
                Err(x) => {
                    log::warn(NAME, &format!("閾値マスタを取り込み直せませんでした: {x}"));
                    notes.push("ただし閾値を手元へ取り込み直せませんでした(設定の「取り込み直す」を押してください)".into());
                }
            }
        }
        if let Some(path) = p.master.as_ref().filter(|_| got.master) {
            match w.sync.import_tables(conn, path, &[PALLETS.into(), LIMITS.into()], &Quiet, (0, 100)) {
                Ok(out) if out.imported.iter().any(|x| x.0 == PALLETS) => {}
                Ok(out) => notes.push(format!("ただしパレットを手元へ取り込み直せませんでした({})", if out.errors.is_empty() { "理由不明".into() } else { out.errors.join(" / ") })),
                Err(x) => {
                    log::warn(NAME, &format!("パレットを取り込み直せませんでした: {x}"));
                    notes.push("ただしパレットを手元へ取り込み直せませんでした".into());
                }
            }
        }
        if let Err(why) = w.sync.recompute(conn) {
            notes.push(format!("ただし適合範囲の再計算に失敗しました({why})"));
        }
        w.sync.revs.changed();
        if let Some(Ok((n, _))) = p.threshold.as_deref().map(latest) {
            self.seen().latest = Some(n);
        }
        let tail = if notes.is_empty() { String::new() } else { format!(" {}。", notes.join("。")) };
        Applied { message: format!("{} この端末にはもう効いています。ほかの端末には30秒ほどで届きます(開き直しは要りません)。{tail}", got.message), ..got }
    }
    /// 書く先と最近の変更。共有は背景の1本で見に行き、上限までしか待たない(まだなら null)
    pub fn place(&self, w: &Arc<World>) -> J {
        let w = w.clone();
        let got = self.place.run(wait_seconds(2.0), None, move || {
            let p = places(&w);
            let shown = |f: &Option<std::path::PathBuf>| f.as_ref().map_or(String::new(), |f| f.display().to_string());
            Ok(json!({"threshold": shown(&p.threshold), "master": shown(&p.master), "history": fit::history(&p, 30)}))
        });
        got.value.and_then(Result::ok).or(got.late).unwrap_or(J::Null)
    }
    /// ほかの端末の変更に気づく。間を空け、同時に2つは走らせない
    pub fn look(&self, w: &Arc<World>) {
        {
            let mut s = self.seen();
            if s.running || s.at.is_some_and(|t| t.elapsed() < WATCH_EVERY) {
                return;
            }
            (s.at, s.running) = (Some(Instant::now()), true);
        }
        let (seen, w2) = (self.seen.clone(), w.clone());
        let work = move || {
            let done = get_connection(&w2.db).map_err(|e| e.to_string()).and_then(|conn| refresh(&seen, &w2, &conn));
            if let Err(x) = done {
                log::warn(NAME, &format!("パレット適合の変更の確かめで例外(手元の値で続けます): {x}"));
            }
            seen.lock().unwrap_or_else(|e| e.into_inner()).running = false;
        };
        if w.inline {
            work();
        } else if std::thread::Builder::new().name("fit-watch".into()).spawn(work).is_err() {
            self.seen().running = false;
        }
    }
}
/// 閾値マスタが変わっていれば取り込み直して計算し直す。サイズの直しがあればパレットも
fn refresh(seen: &Mutex<Seen>, w: &World, conn: &Connection) -> Result<(), String> {
    let lock = || seen.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = w.sync.sites.find_threshold() else { return Ok(()) };
    if lock().latest.is_none() {
        if let Ok((n, _)) = latest(&path) {
            lock().latest = Some(n);
        }
    }
    if !w.sync.reason(conn, &path)?.0 {
        return Ok(());
    }
    let out = w.sync.import_tables(conn, &path, &imports::table_list("threshold"), &Quiet, (0, 100))?;
    if !out.unreadable.is_empty() {
        return Ok(());
    }
    let (n, rows) = match latest(&path) {
        Ok(x) => x,
        Err(x) => {
            log::warn(NAME, &format!("パレット適合の変更記録を読めません(次にやり直します): {x}"));
            return Ok(());
        }
    };
    w.sync.mark(conn, &path)?;
    let before = lock().latest.replace(n);
    let sizes = before.is_some_and(|b| rows.iter().any(|(no, kind)| *no > b && ["サイズ", "元に戻す"].contains(&kind.as_str())));
    if let Some(m) = w.sync.sites.find_material().filter(|_| sizes) {
        w.sync.import_tables(conn, &m, &[PALLETS.into(), LIMITS.into()], &Quiet, (0, 100))?;
    }
    if !out.imported.is_empty() || sizes {
        let _ = w.sync.recompute(conn);
        w.sync.revs.changed();
        log::info(NAME, &format!("パレット適合の変更に気づいて取り込み直しました(閾値 {}表{})", out.imported.len(), if sizes { "・パレット" } else { "" }));
    }
    Ok(())
}
