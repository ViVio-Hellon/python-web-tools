//! 共有フォルダ・背景の仕事とのやりとり。画面の要求が待つのは上限まで(`bounded`)で、間に合わなければ手元の値で続ける。
//! 前の回の終わりは次に呼んだ人へ渡り、変わった表は `Revs` の番号で開いている画面へ伝わる
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pt_biz::access::{self, Identity};
use pt_biz::local_db::get_connection;
use pt_biz::spec_sheet::Fetcher;
use pt_biz::writeback::{self, new_op_id, WriteBackResult};
use pt_biz::{log, lot_plans, sync_sources};
use rusqlite::Connection;
use serde_json::{json, Value as J};

use crate::bounded::{wait_seconds, Flight, Outcome};
use crate::sync::{Refresh, Sync};

/// 画面を出す前に待つ秒数
pub const PAGE: f64 = 2.0;
pub const SETTINGS: f64 = 1.0;
/// 送る・確かめる・取り消すの前
pub const ACTION: f64 = 5.0;
/// 「取り込み直す」を押したとき
pub const BUTTON: f64 = 10.0;
const REACH: f64 = 1.0;
const QUEUED_NOTE: &str = "(共有フォルダに届かないため、相手にはまだ見えていません。つながると自動で送ります)";
const PLANS_EVERY: Duration = Duration::from_secs(15);
const RETRY_EVERY: Duration = Duration::from_secs(30);
const RESYNC_EVERY: Duration = Duration::from_secs(30);
const NIPPOU_EVERY: Duration = Duration::from_secs(300);
const WRITE: &str = "packaging_tool.data_sync.writeback";
const NIPPOU: &str = "packaging_tool.nippou_done";

/// 日報の係が最後に見た結果(設定の画面に出す)
#[derive(Default)]
struct Nippou {
    last: Option<Instant>,
    result: J,
}
pub struct World {
    pub sync: Arc<Sync>,
    pub db: PathBuf,
    pub who: Identity,
    /// 包装仕様書を取りに行く係(無ければ先取りしない)
    pub fetcher: Option<&'static Fetcher>,
    /// 背景の仕事をその場で済ませる(並べて比べる試験用)
    pub inline: bool,
    orders: [Arc<Flight<Refresh>>; 2],
    plans: Arc<Flight<bool>>,
    usage: Arc<Flight<bool>>,
    patterns: Arc<Flight<bool>>,
    access: Arc<Flight<bool>>,
    screen: Arc<Flight<bool>>,
    reach: Arc<Flight<bool>>,
    screen_seen: Arc<Mutex<(Option<Instant>, Option<sync_sources::Stamp>)>>,
    sending: Arc<Mutex<()>>,
    retry_at: Mutex<Option<Instant>>,
    plan_watch: Arc<Mutex<(Option<Instant>, bool)>>,
    retrying: Arc<AtomicBool>,
    nippou: Arc<Mutex<Nippou>>,
}

fn came<T>(o: &Outcome<T>) -> Option<&T> {
    o.value.as_ref().and_then(|v| v.as_ref().ok())
}

impl World {
    pub fn new(sync: Arc<Sync>, db: PathBuf, who: Identity, fetcher: Option<&'static Fetcher>, inline: bool) -> World {
        World {
            sync, db, who, fetcher, inline,
            orders: [Flight::new("発注の取り込み直し"), Flight::new("発注の取り込み直し(押された)")],
            plans: Flight::new("予定ロットの取り込み直し"), usage: Flight::new("使用実績の取り込み直し"), patterns: Flight::new("実績の取り込み直し"),
            access: Flight::new("アクセス権限の読み直し"), screen: Flight::new("画面の権限の見張り"), reach: Flight::new("取り込み元が見えるか"),
            screen_seen: Default::default(), sending: Default::default(), retry_at: Default::default(), plan_watch: Default::default(), retrying: Default::default(), nippou: Default::default(),
        }
    }
    /// 手元のDBを自分で開いて動く、背景の仕事の中身
    fn job<T>(&self, work: impl FnOnce(&Sync, &Connection) -> Result<T, String> + Send + 'static) -> impl FnOnce() -> Result<T, String> + Send + 'static {
        let (sync, db) = (self.sync.clone(), self.db.clone());
        move || work(&sync, &get_connection(&db).map_err(|e| e.to_string())?)
    }
    /// 画面を待たせない仕事を始める
    fn behind(&self, name: &str, work: impl FnOnce() + Send + 'static) {
        if self.inline {
            work();
        } else if let Err(x) = std::thread::Builder::new().name(name.into()).spawn(work) {
            log::warn("packaging_tool.data_sync", &format!("{name} を始められませんでした: {x}"));
        }
    }

    // -------------------------------------------------------------- 取り込み直し
    /// 発注まわりを取り込み直す。間に合わなければ None(取り込みは背景で続く)
    pub fn catch_up(&self, wait: f64, force: bool) -> Result<Option<Refresh>, String> {
        let got = self.orders[force as usize].run(wait_seconds(wait), None, self.job(move |s, c| s.refresh_orders(c, !force)));
        let late = got.late.or_else(|| self.orders[!force as usize].take_late()).filter(|l| l.updated());
        let now = got.value.transpose()?;
        Ok(match late {
            Some(l) if !now.as_ref().is_some_and(|n| n.updated()) => Some(l),
            _ => now,
        })
    }
    /// 発注まわりを取り込み直す。だめでも手元の値で続ける
    pub fn catch_up_or_go_on(&self, wait: f64, force: bool, when: &str) {
        match self.catch_up(wait, force) {
            Ok(got) => got.iter().flat_map(|g| &g.errors).for_each(|m| log::warn("data_sync", &format!("{when}の発注の取り込み直し: {m}"))),
            Err(m) => log::warn("data_sync", &format!("{when}に発注を取り込み直せませんでした(手元の値で続けます): {m}")),
        }
    }
    pub fn refresh_plans(&self) -> bool {
        let got = self.plans.run(wait_seconds(PAGE), None, self.job(|s, c| s.refresh_plans(c)));
        came(&got) == Some(&true) || got.late == Some(true)
    }
    /// 使用実績。走っている(= 止まっているかもしれない)なら待たない
    pub fn refresh_usage(&self) {
        self.usage.run(wait_seconds(1.0), Some(0.0), self.job(|s, c| s.refresh_usage(c)));
    }
    pub fn refresh_patterns(&self) {
        self.patterns.run(wait_seconds(1.0), Some(0.0), self.job(|s, c| s.refresh_patterns(c)));
    }
    /// アクセス権限を共有から読み直す。読み直せたら true
    pub fn resync_access(&self, wait: f64) -> bool {
        let got = self.access.run(wait_seconds(wait), None, self.job(|s, c| Ok(s.resync_access(c))));
        came(&got) == Some(&true) || got.late == Some(true)
    }
    /// 権限が足りない端末の見張り。共有が変わったか、しばらく見ていなければ読み直す
    pub fn watch_access(&self) -> bool {
        let seen = self.screen_seen.clone();
        let got = self.screen.run(wait_seconds(PAGE), Some(0.0), self.job(move |s, c| {
            let stamp = s.sites.find_material().and_then(|p| sync_sources::source_stamp(&p));
            {
                let mut last = seen.lock().unwrap_or_else(|e| e.into_inner());
                let fresh = stamp.is_some() && stamp != last.1;
                if !fresh && last.0.is_some_and(|t| t.elapsed() < RESYNC_EVERY) {
                    return Ok(false);
                }
                *last = (Some(Instant::now()), stamp);
            }
            Ok(s.resync_access(c))
        }));
        came(&got) == Some(&true) || got.late == Some(true)
    }
    /// 共有の取り込み元が見えるか(間に合わなければ「見えない」)
    pub fn shared_reachable(&self) -> bool {
        let sites = self.sync.sites.clone();
        let got = self.reach.run(wait_seconds(REACH), None, move || Ok(sites.find_material().is_some()));
        came(&got) == Some(&true)
    }
    /// 共有が見えないときだけ添える一言
    pub fn queued_note(&self) -> &'static str {
        if self.shared_reachable() { "" } else { QUEUED_NOTE }
    }

    // -------------------------------------------------------------- 送る
    /// 共有へ送る仕事の中身。同じ端末の中で同時に2本走らせない
    fn sender(&self) -> impl Fn(&Connection) -> WriteBackResult + Send + 'static {
        let (sync, sending) = (self.sync.clone(), self.sending.clone());
        move |conn| {
            let _one = sending.lock().unwrap_or_else(|e| e.into_inner());
            sync.write_back(conn, None)
        }
    }
    /// いま送って、結果を返す(「取り込み元へ反映」)
    pub fn send_now(&self, conn: &Connection) -> WriteBackResult {
        self.sender()(conn)
    }
    /// 手元の記録を背景で送る。送れなくても画面には何も出さない(手元には残っている)
    pub fn push(&self) {
        let (send, db) = (self.sender(), self.db.clone());
        self.behind("writeback", move || match get_connection(&db) {
            Ok(conn) => tell(&send(&conn), "取り込み元へ自動反映"),
            Err(m) => log::warn(WRITE, &format!("取り込み元への自動反映で例外(手元の登録は完了しています): {m}")),
        });
    }
    /// 心拍から、予定ロットを背景で取り込み直す。間を空け、同時に2つは走らせない
    pub fn watch_plans(&self) {
        {
            let mut w = self.plan_watch.lock().unwrap_or_else(|e| e.into_inner());
            if w.1 || w.0.is_some_and(|t| t.elapsed() < PLANS_EVERY) {
                return;
            }
            *w = (Some(Instant::now()), true);
        }
        let (job, watch) = (self.job(|s, c| s.refresh_plans(c)), self.plan_watch.clone());
        self.behind("lot-plans-refresh", move || {
            if let Err(m) = job() {
                log::warn("packaging_tool.lot_plans", &format!("予定ロットの取り込み直しで例外(手元の予定で続けます): {m}"));
            }
            watch.lock().unwrap_or_else(|e| e.into_inner()).1 = false;
        });
    }
    /// 送れていない分があれば送り直す(心拍のついで)。間を空け、同時に2つは走らせない
    pub fn retry_unsent(&self) {
        {
            let mut at = self.retry_at.lock().unwrap_or_else(|e| e.into_inner());
            if at.is_some_and(|t| t.elapsed() < RETRY_EVERY) || self.retrying.swap(true, Ordering::SeqCst) {
                return;
            }
            *at = Some(Instant::now());
        }
        struct Free(Arc<AtomicBool>);
        impl Drop for Free {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let (send, db, free) = (self.sender(), self.db.clone(), Free(self.retrying.clone()));
        self.behind("writeback-retry", move || {
            let _free = free;
            let conn = match get_connection(&db) {
                Ok(c) => c,
                Err(m) => return log::warn(WRITE, &format!("送れていない分の送り直しで例外(手元の登録は残っています): {m}")),
            };
            let waiting = writeback::unsent_all(&conn);
            if waiting.is_empty() {
                return;
            }
            log::info(WRITE, &format!("送れていない分を送り直します: {}", waiting.iter().map(|(t, n)| format!("{t} {n}件")).collect::<Vec<_>>().join("、")));
            let got = send(&conn);
            if !got.skipped_reason.is_empty() {
                log::info(WRITE, &format!("まだ送れません: {}", got.skipped_reason));
            }
            tell(&got, "送れていなかった分を送りました");
        });
    }

    // -------------------------------------------------------------- 日報・仕様書
    /// 日報から作業済みを拾う(間隔が来ていれば。`force` ならすぐ)。始めたら true
    pub fn check_nippou(&self, force: bool) -> bool {
        if self.sync.sites.nippou().is_none() {
            return false;
        }
        {
            let mut n = self.nippou.lock().unwrap_or_else(|e| e.into_inner());
            if !force && n.last.is_some_and(|t| t.elapsed() < NIPPOU_EVERY) {
                return false;
            }
            n.last = Some(Instant::now());
        }
        let (sync, db, who, keep, send) = (self.sync.clone(), self.db.clone(), self.who.clone(), self.nippou.clone(), self.sender());
        self.behind("nippou_done", move || {
            let now = chrono::Local::now().naive_local();
            let at = now.format("%Y-%m-%d %H:%M:%S").to_string();
            let work = || -> Result<J, String> {
                let conn = get_connection(&db).map_err(|e| e.to_string())?;
                let Some(path) = sync.sites.nippou_file() else {
                    return Ok(json!({"ok": false, "why": nippou_missing(&sync), "at": at, "done": []}));
                };
                let rules = access::load_rules(&conn, false, &[0.2, 0.6, 1.2]).unwrap_or_default();
                let lines: Vec<String> = if access::is_leader(&rules, &who) { access::OFFICIAL.iter().map(|s| s.to_string()).collect() } else { access::lines(&rules, &who) };
                let got = lot_plans::check_nippou(&conn, &path, &lines, &who.pc_name, now, &mut new_op_id)?;
                if got["done"].as_array().is_some_and(|d| !d.is_empty()) {
                    tell(&send(&conn), "取り込み元へ自動反映");
                }
                Ok(got)
            };
            let got = work().unwrap_or_else(|m| {
                log::warn(NIPPOU, &format!("日報の突き合わせで落ちました: {m}"));
                json!({"ok": false, "why": format!("日報の突き合わせで落ちました: {m}"), "at": at, "done": []})
            });
            keep.lock().unwrap_or_else(|e| e.into_inner()).result = got;
        });
        true
    }
    pub fn nippou_last(&self) -> J {
        let last = self.nippou.lock().unwrap_or_else(|e| e.into_inner()).result.clone();
        nippou_full(&if last.is_null() { json!({"why": "まだ見ていません"}) } else { last })
    }
    /// いま日報を見て、作業済みを拾う(設定の「いま確かめる」)
    pub fn nippou_now(&self, conn: &Connection) -> Result<J, String> {
        let now = chrono::Local::now().naive_local();
        let sites = &self.sync.sites;
        let rules = access::load_rules(conn, false, &[0.2, 0.6, 1.2]).unwrap_or_default();
        let lines: Vec<String> = if access::is_leader(&rules, &self.who) { access::OFFICIAL.iter().map(|s| s.to_string()).collect() } else { access::lines(&rules, &self.who) };
        let got = match sites.nippou_file() {
            Some(path) => lot_plans::check_nippou(conn, &path, &lines, &self.who.pc_name, now, &mut new_op_id)?,
            None => {
                let why = if sites.nippou().is_none() { "日報データの置き場所が決めてありません(設定の「取り込み元」)。".into() } else { nippou_missing(&self.sync) };
                json!({"ok": false, "why": why, "at": now.format("%Y-%m-%d %H:%M:%S").to_string()})
            }
        };
        let got = nippou_full(&got);
        self.nippou.lock().unwrap_or_else(|e| e.into_inner()).result = got.clone();
        if got["done"].as_array().is_some_and(|d| !d.is_empty()) {
            self.push();
        }
        Ok(got)
    }
    pub fn prefetch_spec(&self, no: &str) {
        if let Some(f) = self.fetcher {
            f.prefetch(no);
        }
    }
}
/// 足りない欄を、初めの値で埋める
fn nippou_full(v: &J) -> J {
    let mut all = json!({"ok": true, "why": "", "at": "", "path": "", "checked": 0, "done": [], "notes": []});
    for (k, x) in v.as_object().into_iter().flatten() {
        all[k] = x.clone();
    }
    all
}
fn nippou_missing(sync: &Sync) -> String {
    format!("{} に {} がありません。", sync.sites.nippou().unwrap_or_default().display(), pt_biz::nippou::FILE_NAMES.join(" / "))
}
fn tell(r: &WriteBackResult, what: &str) {
    let n = r.total();
    if n > 0 {
        log::info(WRITE, &format!("{what}: {n}件"));
    }
    r.errors.iter().for_each(|m| log::warn(WRITE, &format!("取り込み元へ反映できず: {m}")));
}
