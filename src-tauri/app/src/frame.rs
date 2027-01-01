//! 要求の入口(元: `app/__init__.py`・`app/shell.py`): 確かめ・権限・モード・共通の部分・足跡
use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use pt_biz::access::{self, mode_label, Grant, Resolver, FIELD, MATERIAL, MODES};
use pt_biz::local_db::get_connection;
use pt_biz::logs::{describe_input, RefMaker};
use pt_biz::reports::escape;
use pt_biz::{client_store, log, lot_plans};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use crate::world::{ACTION, PAGE};
use crate::drawing::{Drawing, PALLETS, SHELVES};
use crate::hub::Hub;
use crate::jobs::Jobs;
use pt_biz::table_bring::Converter;
use crate::page::{static_url, Pages};
use crate::routes;
use crate::screens::{hex, Idle, Screens, HEADER};
use crate::sel::{Desk, Env};
use crate::settings::Status;
use crate::shelf::Shelf;
use crate::web::{unquote, Reply, Req, HTML};

const NAME: &str = "app";
/// 前の書く要求を待つ上限
const WRITE_WAIT: Duration = Duration::from_secs(30);
const NO_LOCK: [&str; 8] = ["/api/jobs", "/api/mode", "/api/log", "/api/alive", "/api/client-error", "/api/pallet-fit/find", "/api/pallet-fit/plan", "/api/pallet-fit/check"];
const TOKEN_FREE: [&str; 2] = ["/api/health", "/api/alive"];
const SCREEN_FREE: [&str; 4] = ["/api/health", "/api/alive", "/api/client-error", "/api/busy"];
const QUIET: [&str; 6] = ["/static/", "/api/alive", "/api/health", "/api/busy", "/api/jobs", "/api/client-error"];
/// 現場モードの権限が無いと出さない画面
const FIELD_ONLY: [&str; 9] = ["/log", "/api/log", "/selection", "/api/selection", "/report/label", "/report/cut-request", "/report/plan", "/layout", "/api/layout"];
const FOREIGN: &str = include_str!("foreign.html");

/// 配る一式・この端末の置き場所と、起動のときに決まる値
#[derive(Debug, Clone, Default)]
pub struct Conf {
    /// 配る一式(`app/templates` がある所)
    pub root: PathBuf,
    /// 手元の DB
    pub db: PathBuf,
    /// 共有マスタの場所(名前を画面に出す)
    pub shared: PathBuf,
    pub local: PathBuf,
    pub app_id: String,
    pub version: String,
    pub display_name: String,
    pub token: String,
    pub port: u16,
    pub health_poll_sec: i64,
    pub job_poll_ms: i64,
    /// Access の変換に使う Python(試す順)
    pub pythons: Vec<Vec<String>>,
    /// 窓(外枠の中だけの宛先)からも受けるか
    pub bridge: bool,
}

/// いまのモードと、起動の進み
#[derive(Debug, Clone, Default)]
pub struct Live {
    pub mode: String,
    /// 権限が無くて開けなかった・外れたモード
    pub note_mode: String,
    pub mode_note: String,
    pub ready: bool,
    pub stage: String,
    pub stage_key: String,
    pub startup_error: String,
}

pub struct App {
    pub conf: Conf,
    pub hub: Hub,
    pub live: RwLock<Live>,
    pub desk: Mutex<Desk>,
    pub maps: Mutex<Maps>,
    /// 保存していない図(棚検索・簡易在庫)。見張りが錠を待たずに見る
    unsaved: [AtomicBool; 2],
    pub screens: Screens,
    pub idle: Idle,
    pub stall: crate::stall::Stall,
    pub resolver: Resolver,
    pub startup: Grant,
    /// 裏で1つずつ走る仕事(取り込みなど)
    pub jobs: Arc<Jobs>,
    /// 設定の「いまの状態」
    pub status: Status,
    /// 起動のときに配布設定を読めなかった理由
    pub dist_problem: Mutex<String>,
    pub started: Instant,
    pub refs: RefMaker,
    pub fit: crate::fit::Watch,
    /// 管理者以外停止の見張り
    pub remote: crate::remote_stop::Watch,
    /// 表を持ってくる道具
    pub bring: pt_biz::table_bring::Tool,
    /// 止め方(外枠が入れる。無ければ止められない)
    pub stopper: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>>,
    /// ログを書く係(試験では置かないこともある)
    pub log_file: std::sync::OnceLock<Arc<crate::log_file::LogFile>>,
    pages: Pages,
    writing: Mutex<()>,
    writer: Mutex<String>,
}

pub fn ok<T>(r: std::sync::LockResult<T>) -> T {
    r.unwrap_or_else(|e| e.into_inner())
}

/// 図の画面の状態(開いたときに作る)
#[derive(Default)]
pub struct Maps {
    pub shelf: Option<Shelf>,
    pub pallets: Option<Drawing>,
}

/// 1件の要求の間だけ持つ物
pub struct Ctx<'a> {
    pub app: &'a App,
    pub req: &'a Req,
    pub conn: Connection,
    grant: RefCell<Option<Grant>>,
}

impl App {
    /// `mode` は開きたいモード(`auto` なら、この端末の権限で決める)。権限が無ければ現場で開き、その旨を残す
    pub fn new(conf: Conf, hub: Hub, mode: &str) -> Result<App, String> {
        let pages = Pages::load(&conf.root.join("app").join("templates"), &conf.version)?;
        let mut resolver = Resolver::default();
        resolver.waits = vec![0.2, 0.6, 1.2];
        let startup = match get_connection(&conf.db) {
            Ok(conn) => resolver.resolve(&conn, &hub.who),
            Err(e) => Grant { identity: hub.who.clone(), codes: [access::mode_permission(FIELD)].into(), matched: vec![], has_master: false, reason: format!("権限を引けませんでした: {e}") },
        };
        let mode = if ["", "auto"].contains(&mode) { startup.startup_mode() } else { mode };
        let mut live = Live { mode: access::normalize_mode(mode), stage: "アプリを準備中".into(), stage_key: "prepare".into(), ..Default::default() };
        if !startup.allows_mode(&live.mode) {
            live.mode_note = format!("{}モードの権限が無いため、{}モードで開いています", mode_label(&live.mode), mode_label(FIELD));
            log::warn(NAME, &format!("{} ({})", live.mode_note, startup.identity.label()));
            live.note_mode = std::mem::replace(&mut live.mode, FIELD.into());
        }
        log::info(NAME, &format!("create_app: mode={} port={} 権限={:?} ({})", live.mode, conf.port, startup.codes, startup.identity.label()));
        let mut desk = Desk::new();
        desk.ulog.who = (hub.who.login_id.clone(), hub.who.pc_name.clone());
        let folder = crate::selection_log::folder(&conf.local);
        desk.ulog.sink = Some(Box::new(move |l| crate::selection_log::append(&folder, l)));
        let jobs = Jobs::new(conf.local.join("cache").join("jobs.json"), hub.world.inline);
        let bring = pt_biz::table_bring::Tool::new(Converter { bundled: conf.root.join("vendor").join("accdb_converter"), pythons: conf.pythons.clone() });
        Ok(App { fit: Default::default(), remote: Default::default(), stopper: Default::default(), bring, log_file: Default::default(), jobs, status: Status::default(), dist_problem: Mutex::default(), conf, hub, live: RwLock::new(live), desk: Mutex::new(desk), maps: Mutex::default(), unsaved: Default::default(), screens: Screens::default(), idle: Idle::default(), stall: Default::default(), resolver, startup, started: Instant::now(), refs: RefMaker::default(), pages, writing: Mutex::new(()), writer: Mutex::new(String::new()) })
    }
    pub fn note_unsaved(&self, m: &Maps) {
        for (flag, on) in self.unsaved.iter().zip([m.shelf.as_ref().is_some_and(|s| s.map.dirty), m.pallets.as_ref().is_some_and(|p| p.dirty)]) {
            flag.store(on, Ordering::SeqCst);
        }
    }
    /// 保存していない図 {鍵: 呼び名}
    pub fn unsaved(&self) -> J {
        let names = [("layout", SHELVES.unsaved), ("inventory", PALLETS.unsaved)];
        J::Object(names.iter().zip(&self.unsaved).filter(|(_, f)| f.load(Ordering::SeqCst)).map(|((k, n), _)| (k.to_string(), json!(n))).collect())
    }
    /// 答えを返し終えてから止める
    pub fn stop_soon(self: &App) {
        if let Some(stop) = self.stopper.get().cloned() {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                stop();
            });
        }
    }
    /// 終わると消える物(図と、送っていない発注の下書き){鍵, 呼び名}
    pub fn unsaved_all(&self) -> Vec<(String, String)> {
        let maps = self.unsaved();
        let orders = crate::stop_keep::orders_left(&ok(self.desk.lock()).work).map(|l| ("orders".to_string(), l));
        maps.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).chain(orders).collect()
    }
    /// 走っている仕事の名前(途中で止めると、半端になる)
    pub fn busy_labels(&self) -> Vec<String> {
        let mut v = self.jobs.labels();
        if self.bring.converting() {
            v.push("Access の変換(表を持ってくる)".into());
        }
        v
    }
    pub fn live(&self) -> Live {
        ok(self.live.read()).clone()
    }
    pub fn mode(&self) -> String {
        self.live().mode
    }

    /// 1件に答える。中で落ちても、番号を付けて断る
    pub fn handle(&self, req: &Req) -> Reply {
        let began = Instant::now();
        let work = || {
            let conn = get_connection(&self.conf.db).map_err(|e| format!("手元の DB を開けませんでした: {e}"))?;
            Ctx { app: self, req, conn, grant: RefCell::new(None) }.answer()
        };
        let input = if req.method == "POST" { describe_input(&J::Object(req.json().0)) } else { String::new() };
        let page: String = unquote(req.header("x-tool-page"), false).chars().take(300).collect();
        let op = json!({"id": hex(3), "method": req.method, "path": req.path, "page": page, "query": req.query.chars().take(300).collect::<String>(), "input": input});
        let _going = self.stall.begin(format!("{} {}", req.method, req.path), op.clone());
        log::operation(op, || {
            let mut r = match catch_unwind(AssertUnwindSafe(work)) {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => self.broken(req, &e),
                Err(p) => {
                    let why = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    self.broken(req, &why)
                }
            };
        for (k, v) in [("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "SAMEORIGIN"), ("Referrer-Policy", "no-referrer"), ("Cache-Control", "no-store"), ("Pragma", "no-cache"), ("Expires", "0")] {
            r.headers.push((k.into(), v.into()));
        }
        footprint(req, &r, began.elapsed(), &input);
        r
        })
    }
    fn broken(&self, req: &Req, why: &str) -> Reply {
        let id = self.refs.make(chrono::Local::now().naive_local(), &mut hex);
        log::error_with_ref(NAME, &id, &format!("思わぬエラー: {} {}: {why}", req.method, req.path));
        let message = format!("思わぬエラーが起きました(エラー番号 {id})。もう一度試しても同じなら、この番号を担当に伝えてください(設定 →「ログ」で中身を見られます)。");
        if req.path.starts_with("/api/") {
            return Reply::json(500, &json!({"error": {"code": "internal", "message": message, "ref": id}}));
        }
        Reply::html(500, format!("<!doctype html><meta charset=\"utf-8\"><title>エラー</title><body style=\"font-family:sans-serif;padding:2em\"><p>{message}</p>"))
    }
    /// 書く要求は1つずつ。前が終わらなければ断る
    fn take_turn(&self, path: &str) -> Result<MutexGuard<'_, ()>, Reply> {
        let until = Instant::now() + WRITE_WAIT;
        loop {
            match self.writing.try_lock() {
                Ok(g) => {
                    *ok(self.writer.lock()) = path.into();
                    return Ok(g);
                }
                Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
                Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(3)),
                Err(_) => {
                    log::warn(NAME, &format!("前の書く要求が {}秒 終わらないので断りました: {path}(前の要求: {})", WRITE_WAIT.as_secs(), ok(self.writer.lock())));
                    return Err(Reply::error(503, "busy", "前の操作がまだ終わっていません(共有フォルダの応答を待っていることがあります)。少し待ってから、もう一度押してください。"));
                }
            }
        }
    }
}

fn starts(path: &str, heads: &[&str]) -> bool {
    heads.iter().any(|h| path.starts_with(h))
}
/// 道の型(`<>` は1区切り・`<int:…>` は数字・`<path:…>` は残り全部)に合うか
fn fits(rule: &str, path: &str) -> bool {
    if let Some((head, _)) = rule.split_once("<path:") {
        return path.strip_prefix(head).is_some_and(|r| !r.is_empty());
    }
    let (mut r, mut p) = (rule.split('/'), path.split('/'));
    loop {
        match (r.next(), p.next()) {
            (None, None) => return true,
            (Some(r), Some(p)) if r == "<>" && !p.is_empty() || r.starts_with("<int:") && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) || r == p => {}
            _ => return false,
        }
    }
}
/// 道の区切りで前が合うか(`/log` に `/login` は入れない)
fn under(path: &str, heads: &[&str]) -> bool {
    heads.iter().any(|h| path.strip_prefix(h).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// 操作の足跡(1要求1行)
fn footprint(req: &Req, r: &Reply, took: Duration, input: &str) {
    if starts(&req.path, &QUIET) || (req.method == "GET" && req.path.starts_with("/api/log")) || req.arg("only_if_changed").as_deref() == Some("1") {
        return;
    }
    let ms = took.as_millis();
    let what = format!("{} {}{}{}", req.method, req.path, if req.query.is_empty() { "" } else { "?" }, req.query);
    let tail = if input.is_empty() { String::new() } else { format!(" 入力 {input}") };
    if r.status >= 400 && r.header("content-type") == "application/json" {
        let v: J = serde_json::from_slice(&r.body).unwrap_or(J::Null);
        let why = v["error"]["message"].as_str().or(v["message"].as_str()).unwrap_or("");
        let said = format!("断り {what} → {} {}「{why}」({ms}ms){tail}", r.status, v["error"]["code"].as_str().unwrap_or(""));
        // 権限・モード・混んでいる で断ったものは、画面の記録にも残す
        if [403, 404, 503].contains(&r.status) {
            log::keep(NAME, "断った操作", &said);
        } else {
            log::warn(NAME, &said);
        }
    } else {
        log::info(NAME, &format!("操作 {what} → {} ({ms}ms){tail}", r.status));
    }
    if ms >= 30_000 {
        log::keep(NAME, "時間のかかった操作", &format!("時間のかかった操作: {what} → {}({:.0}秒){tail}", r.status, took.as_secs_f64()));
    }
}

impl<'a> Ctx<'a> {
    fn answer(&self) -> Result<Reply, String> {
        let (app, req, path) = (self.app, self.req, self.req.path.as_str());
        if let Some(r) = self.check() {
            return Ok(r);
        }
        let screen = req.header(HEADER);
        if path != "/api/alive" {
            app.idle.beat(screen, None);
        }
        let writes = !["GET", "HEAD", "OPTIONS"].contains(&req.method.as_str()) && !starts(path, &NO_LOCK);
        let _turn = if writes {
            match app.take_turn(path) {
                Ok(g) => Some(g),
                Err(r) => return Ok(r),
            }
        } else {
            None
        };
        if app.live().ready && path != "/api/alive" && !(path == "/api/health" && screen.is_empty()) {
            self.follow_grant();
        }
        if under(path, &FIELD_ONLY) && !self.allows(FIELD) {
            log::info(NAME, &format!("現場モードの権限が無いため断りました: {path}"));
            return Ok(self.not_found());
        }
        Ok(routes::answer(self)?.or_else(|| self.wrong_method()).unwrap_or_else(|| self.not_found()))
    }

    /// 合言葉・送り元・譲ったタブ
    fn check(&self) -> Option<Reply> {
        let (app, req) = (self.app, self.req);
        let (path, host) = (req.path.as_str(), req.header("host").split(':').next().unwrap_or(""));
        if !(["127.0.0.1", "localhost"].contains(&host) || app.conf.bridge && host == "app.localhost") {
            log::warn(NAME, &format!("Host不一致で拒否: {}", req.header("host")));
            return Some(Reply::error(400, "bad_host", "このアドレスからは利用できません"));
        }
        let site = req.header("sec-fetch-site");
        if !(path.starts_with("/api/") || path.starts_with("/report/")) {
            if req.method == "GET" && ["cross-site", "same-site"].contains(&site) {
                log::warn(NAME, &format!("ほかのページからの画面の読み込みを断りました: {path} ({site})"));
                return Some(Reply::new(403, HTML, FOREIGN.trim_end()));
            }
            return None;
        }
        if !["", "same-origin", "none"].contains(&site) {
            log::warn(NAME, &format!("別オリジンからの要求を拒否: {site} {path}"));
            return Some(Reply::error(403, "cross_origin", "別のページからは利用できません"));
        }
        if TOKEN_FREE.contains(&path) {
            return None;
        }
        let sent = req.header("x-tool-token");
        let sent = if sent.is_empty() { req.arg_or("t", "") } else { sent.into() };
        let same = sent.len() == app.conf.token.len() && sent.bytes().zip(app.conf.token.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0;
        if !same {
            log::warn(NAME, &format!("トークン不一致で拒否: {path}"));
            return Some(Reply::error(401, "bad_token", "この画面は無効になりました。アプリを開き直してください"));
        }
        if !SCREEN_FREE.contains(&path) && !app.screens.is_active(req.header(HEADER)) {
            log::warn(NAME, &format!("譲ったタブからの要求を拒否: {path}"));
            return Some(Reply::error(409, "screen_taken", "このタブは、あとから開いたタブに操作を譲りました。続きはそちらで行ってください(このタブで続けるなら、読み込み直してください)。"));
        }
        None
    }

    // -------------------------------------------------------------- 権限とモード
    pub fn grant(&self) -> Grant {
        if let Some(g) = self.grant.borrow().as_ref() {
            return g.clone();
        }
        let first = self.app.resolver.resolve(&self.conn, &self.app.hub.who);
        // 使えないモードがある端末は、共有で権限が足されていないかを見に行く(足りていれば行かない)
        let got = if first.allowed_modes().len() < MODES.len() && self.app.hub.world.watch_access() { self.app.resolver.resolve(&self.conn, &self.app.hub.who) } else { first };
        self.grant.borrow_mut().insert(got).clone()
    }
    /// このモードを使えるか(無ければ、共有を読み直してもう一度)
    pub fn allows(&self, mode: &str) -> bool {
        self.allows_within(mode, PAGE)
    }
    /// 押した操作の前に、このモードを使えるか(共有を長めに待つ)
    pub fn allows_acting(&self, mode: &str) -> bool {
        self.allows_within(mode, ACTION)
    }
    fn allows_within(&self, mode: &str, wait: f64) -> bool {
        self.grant().allows_mode(mode) || {
            self.app.hub.world.resync_access(wait) && {
                *self.grant.borrow_mut() = None;
                self.grant().allows_mode(mode)
            }
        }
    }
    pub fn set_mode(&self, mode: &str) -> bool {
        if !self.allows_within(mode, ACTION) {
            return false;
        }
        ok(self.app.live.write()).mode = mode.into();
        log::info(NAME, &format!("モードを切り替えました: {mode}"));
        self.left_field(mode);
        true
    }
    fn follow_grant(&self) {
        let mode = self.app.mode();
        if self.allows(&mode) || self.grant().allowed_modes().is_empty() {
            return;
        }
        let new = self.grant().startup_mode();
        {
            let mut live = ok(self.app.live.write());
            live.mode_note = format!("{}モードの権限が外れたため、{}モードに切り替えました", mode_label(&mode), mode_label(new));
            log::warn(NAME, &format!("{} ({})", live.mode_note, self.app.hub.who.label()));
            live.note_mode = std::mem::replace(&mut live.mode, new.into());
        }
        self.left_field(new);
    }
    /// 現場モードを離れたら、保管位置マップの手直しをやめる(直したままなら保存し、できなければ中身は残す)
    fn left_field(&self, mode: &str) {
        if mode == FIELD {
            return;
        }
        let mut maps = self.maps();
        let Some(map) = maps.pallets.as_mut().filter(|m| m.editing) else { return };
        let said = map.set_editing(false);
        if !said.ok {
            map.editing = false;
            log::warn("packaging_tool.pallet_map_session", &format!("資材モードへ移るときに保管位置マップを保存できませんでした(中身は残しています): {}", said.message));
        }
        log::info("packaging_tool.pallet_map_session", &format!("資材モードへ移ったため、保管位置マップの配置編集を切りました: {}", said.message));
        self.app.note_unsaved(&maps);
    }

    // -------------------------------------------------------------- 答えの組み立て
    pub fn desk(&self) -> MutexGuard<'a, Desk> {
        ok(self.app.desk.lock())
    }
    /// 図の画面の状態。`desk` より先に取る
    pub fn maps(&self) -> MutexGuard<'a, Maps> {
        ok(self.app.maps.lock())
    }
    pub fn env(&self) -> Env<'_> {
        Env { conn: &self.conn, hub: &self.app.hub }
    }
    /// 画面1枚。`own` はその画面だけの値、`active` はいまの画面の名前(共通の部分を足す。空なら足さない)
    pub fn page(&self, name: &str, active: &str, own: J) -> Result<Reply, String> {
        self.page_with(name, active, own, &[])
    }
    pub fn page_with(&self, name: &str, active: &str, own: J, badges: &[(&str, [&str; 3])]) -> Result<Reply, String> {
        let J::Object(mut all) = own else { return Err("画面の値が表ではありません".into()) };
        if !active.is_empty() {
            all.extend(self.shell(active, badges));
        }
        self.app.pages.render(name, &J::Object(all)).map(|s| Reply::html(200, s))
    }

    fn shell(&self, active: &str, badges: &[(&str, [&str; 3])]) -> Map<String, J> {
        let (app, live, grant) = (self.app, self.app.live(), self.grant());
        let allowed = grant.allowed_modes();
        let mut badges: Vec<(&str, [String; 3])> = badges.iter().map(|(k, b)| (*k, b.map(str::to_string))).collect();
        if !badges.iter().any(|b| b.0 == "lot") {
            let n = self.unseen_plans();
            if n > 0 {
                badges.push(("lot", [format!("予{n}"), "todo".into(), format!("まだ確認していない予定ロットが {n}件 あります")]));
            }
        }
        let options: Vec<J> = MODES.iter().filter(|m| allowed.contains(&m.key)).map(|m| json!({"key": m.key, "label": m.label, "detail": m.detail, "current": m.key == live.mode})).collect();
        let note = if !live.mode_note.is_empty() && !grant.allows_mode(&live.note_mode) { format!("{} ", live.mode_note) } else { String::new() };
        let shared = app.hub.world.sync.sites.master();
        let name = shared.file_name().map_or_else(|| shared.display().to_string(), |n| n.to_string_lossy().into_owned());
        let count = |n: &std::sync::atomic::AtomicU64| n.load(std::sync::atomic::Ordering::SeqCst);
        let J::Object(m) = json!({
            "client_store": client_store::all_values(&self.conn), "active": active, "nav": nav(&live.mode, &badges), "mode": live.mode, "mode_label": mode_label(&live.mode), "mode_options": options,
            "mode_note": format!("{note}{}", access::explain_grant(&grant)), "display_name": app.conf.display_name, "version_label": format!("VER{}", app.conf.version), "theme": app.hub.settings.get_theme(), "favicon": favicon(&live.mode),
            "auth_epoch": count(&app.hub.revs.auth), "data_epoch": count(&app.hub.revs.data), "token": app.conf.token, "screen_id": app.screens.for_request(self.req.header(HEADER)), "base_point": app.hub.settings.get_position_label(),
            "shared_name": name, "shared_path": shared.display().to_string(), "ribbon": self.desk().work.ribbon(), "health_poll_ms": app.conf.health_poll_sec * 1000, "log_poll_ms": (app.conf.job_poll_ms * 3).max(500), "alive_poll_ms": 20000,
        }) else { unreachable!() };
        m
    }
    /// まだ確認していない、この端末のラインの予定
    pub fn unseen_plans(&self) -> usize {
        let lines = access::lines(&self.app.hub.rules(&self.conn), &self.app.hub.who);
        lot_plans::for_lines(&self.conn, &lines, chrono::Local::now().naive_local(), lot_plans::LIST_DAYS, lot_plans::LIST_LIMIT).map_or(0, |p| p.iter().filter(|p| p.seen_at.is_empty()).count())
    }

    /// 道はあるが、その方法では受けない
    fn wrong_method(&self) -> Option<Reply> {
        static ROUTES: std::sync::LazyLock<Map<String, J>> = std::sync::LazyLock::new(|| serde_json::from_str(include_str!("../../biz/data/routes.json")).expect("routes.json"));
        let allow: Vec<&str> = ROUTES.iter().filter(|(rule, _)| fits(rule, &self.req.path)).flat_map(|(_, m)| m.as_array().into_iter().flatten().filter_map(J::as_str)).collect();
        (!allow.is_empty() && !allow.contains(&self.req.method.as_str())).then(|| {
            Reply::html(405, "<!doctype html>\n<html lang=en>\n<title>405 Method Not Allowed</title>\n<h1>Method Not Allowed</h1>\n<p>The method is not allowed for the requested URL.</p>\n").with("Allow", &allow.join(", "))
        })
    }

    pub fn not_found(&self) -> Reply {
        if self.req.path.starts_with("/api/") {
            return Reply::error(404, "not_found", "その操作はこのモードでは使えません");
        }
        let html = include_str!("not_found.html").trim_end();
        Reply::html(404, html.replace("@@CSS@@", &static_url("css/tokens.css", &self.app.conf.version)).replace("@@PATH@@", &escape(&self.req.path)).replace("@@WHERE@@", &format!("{}モードでは", mode_label(&self.app.mode()))))
    }
}

type Nav = [(&'static str, &'static str, &'static str, &'static str)];
const FIELD_NAV: &Nav = &[("lot", "ロット検索", "/lot", "仕掛から引く"), ("selection", "資材選択", "/selection", "パレットとボードを決める"), ("inventory", "簡易在庫", "/inventory", "保管位置と受け払い"), ("warehouse", "倉庫連携", "/warehouse", "発注を送る・確認する"), ("layout", "棚検索", "/layout", "最寄りの置き場を探す"), ("log", "選定ログ", "/log", "何が起きたかを追う"), ("settings", "設定", "/settings", "取り込み元と端末"), ("memo", "メモ", "/memo", "表に書いて残す")];
const MATERIAL_NAV: &Nav = &[("warehouse", "発注一覧", "/warehouse", "現場から届いた発注"), ("lot", "ロット検索", "/lot", "発注のLotを確かめる"), ("inventory", "簡易在庫", "/inventory", "保管位置と受け払い"), ("settings", "設定", "/settings", "取り込み元と端末")];

fn nav_of(mode: &str) -> &'static Nav {
    if mode == MATERIAL { MATERIAL_NAV } else { FIELD_NAV }
}
fn nav(mode: &str, badges: &[(&str, [String; 3])]) -> J {
    nav_of(mode).iter().map(|(key, label, url, note)| {
        let b = badges.iter().find(|b| b.0 == *key).map_or_else(|| ["".into(), "todo".into(), "".into()], |b| b.1.clone());
        json!({"key": key, "label": label, "url": url, "note": note, "badge": b[0], "badge_kind": b[1], "badge_title": b[2], "ready": true})
    }).collect()
}
/// そのモードの最初の画面
pub fn home_url(mode: &str) -> &'static str {
    nav_of(mode)[0].2
}
fn favicon(mode: &str) -> String {
    let (color, mark) = if mode == MATERIAL { ("#b45309", "資") } else { ("#1d4ed8", "現") };
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 32 32\"><rect width=\"32\" height=\"32\" rx=\"6\" fill=\"{color}\"/><text x=\"16\" y=\"23\" font-size=\"20\" font-family=\"sans-serif\" text-anchor=\"middle\" fill=\"#ffffff\">{mark}</text></svg>")
}
