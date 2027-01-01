//! 起動と見張り(元: `start_app.py`・`legacy_data.py`)。外枠は、ここへ置き場所と種類を渡し、進みの知らせを受ける
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

use pt_biz::access::{mode_label, Identity};
use pt_biz::local_db::{apply_schema, get_connection, prepare};
use pt_biz::settings::UserSettings;
use pt_biz::spec_sheet::Fetcher;
use pt_biz::sync_sources::Names;
use pt_biz::{distribution as dist, floor_plan as fp, imports, log, logs, source_db};
use serde_json::Value as J;

use crate::frame::{ok, App, Conf};
use crate::hub::{Hub, Revs};
use crate::log_file::LogFile;
use crate::screens::{CLOSED, TICK};
use crate::settings::{dist_env, MAP_KEYS};
use crate::sites::{Defaults, Sites};
use crate::sync::Sync as Syncer;
use crate::web::truthy;
use crate::world::World;
use crate::{control, log_home, remote_stop, selection_log, stall, stop_keep};

const NAME: &str = "packaging_tool.launcher";
/// 取り込みを待つ上限。過ぎたら先に画面を開き、取り込みは裏で続ける
const IMPORT_WAIT: Duration = Duration::from_secs(120);
/// 手元の置き場所の中のフォルダ
const FOLDERS: [&str; 8] = ["runtime", "logs", "pycache", "cache", "work", "backup", "data", "export"];

/// 社内の置き場所の既定
static PLACES: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../../../config/places.json")).expect("config/places.json"));
static OWN: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../../biz/data/places.json")).expect("places.json"));

/// 外枠へ知らせること
#[derive(Debug, Clone, PartialEq)]
pub enum Say {
    Stage(String),
    /// 画面を開ける
    Ready,
    /// 残っている物と、管理者以外停止のお願いを受けているか
    Left(Vec<String>, bool),
    /// 始められなかった(種類・理由・次の一手)
    Failed(&'static str, String, String),
    /// 終わってよい
    Quit,
}
pub type Tell = Arc<dyn Fn(Say) + Send + Sync>;

/// 外枠が決めること
#[derive(Clone, Default)]
pub struct Start {
    /// desktop / browser
    pub kind: &'static str,
    pub port: u16,
    pub token: String,
    pub root: PathBuf,
    pub local: PathBuf,
    /// `config/app.json`
    pub conf: J,
    pub app_id: String,
    pub version: String,
    pub display_name: String,
    /// Access の変換に使う Python(無ければ空)
    pub pythons: Vec<Vec<String>>,
    pub fetcher: Option<&'static Fetcher>,
}
/// 始められない理由(理由・次の一手)
pub type Stuck = (String, String);

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}
fn place(names: &[&str], other: impl FnOnce() -> PathBuf) -> PathBuf {
    names.iter().find_map(|n| env(n)).map_or_else(other, PathBuf::from)
}
impl Start {
    fn db(&self) -> PathBuf {
        place(&["PACKAGING_TOOL_DB_PATH"], || self.local.join("data").join("packaging_tool.db"))
    }
    fn settings(&self) -> PathBuf {
        place(&["PACKAGING_TOOL_CONFIG_PATH"], || self.local.join("data").join("user_config.json"))
    }
    fn defaults(&self) -> Defaults {
        let text = |v: &J, k: &str| v[k].as_str().unwrap_or("").to_string();
        let name = |e: &str, k: &str| env(e).unwrap_or_else(|| text(&OWN, k));
        let master = place(&["PACKAGING_TOOL_MASTER_DB_DIR", "PACKAGING_TOOL_ACCDB_DIR"], || text(&PLACES, "master").into());
        Defaults {
            kanban: place(&["PACKAGING_TOOL_KANBAN_DB_DIR"], || master.clone()), threshold: place(&["PACKAGING_TOOL_THRESHOLD_DB_DIR"], || master.clone()), master,
            lot: place(&["PACKAGING_TOOL_LOT_DB_DIR"], || text(&PLACES, "lot").into()), export: place(&["PACKAGING_TOOL_EXPORT_DIR"], || self.local.join("export")),
            names: Names { material: name("PACKAGING_TOOL_MATERIAL_DB", "material_db"), kanban: name("PACKAGING_TOOL_KANBAN_DB", "kanban_db"), threshold: name("PACKAGING_TOOL_THRESHOLD_DB", "threshold_db") },
            logs: place(&["PACKAGING_TOOL_LOG_DIR"], || self.local.join("logs")).join(logs::TOOL_ID), logs_locked: env("PACKAGING_TOOL_LOG_DIR").is_some(),
        }
    }
}
/// 使っている人と PC(Windows は `USERNAME`・`COMPUTERNAME` を必ず持つ。無いのは開発機だけなので、そのときは Linux の置き場所から引く)
pub fn identity() -> Identity {
    let pick = |names: &[&str]| names.iter().filter_map(|n| std::env::var(n).ok()).map(|v| v.trim().to_string()).find(|v| !v.is_empty());
    let text = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let user = || {
        let uid = text("/proc/self/status").lines().find_map(|l| l.strip_prefix("Uid:")?.split_whitespace().next().map(String::from))?;
        text("/etc/passwd").lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.get(2) == Some(&uid.as_str())).map(|f| f[0].to_string())
    };
    Identity {
        login_id: pick(&["PACKAGING_TOOL_LOGIN_ID", "USERNAME", "LOGNAME", "USER", "LNAME"]).or_else(user).unwrap_or_default(),
        pc_name: pick(&["PACKAGING_TOOL_PC_NAME", "COMPUTERNAME"]).unwrap_or_else(|| text("/proc/sys/kernel/hostname").trim().into()),
    }
}
/// 手元の置き場所を作れて、書けるか
pub fn check_writable(local: &Path) -> Result<(), Stuck> {
    for f in FOLDERS {
        std::fs::create_dir_all(local.join(f)).map_err(|e| (format!("作業用フォルダを作れません: {e}"), "書き込みの権限があるか、ディスクの空きがあるか確認してください。".to_string()))?;
    }
    let probe = local.join("runtime").join(".write-test");
    std::fs::write(&probe, "ok").and_then(|_| std::fs::remove_file(&probe)).map_err(|e| (format!("作業用フォルダに書き込めません: {}", local.display()), e.to_string()))
}

// ------------------------------------------------------------------ 前の版の場所から写す
/// (前の場所, 新しい場所, 何か)
fn old_places(s: &Start) -> Vec<(PathBuf, PathBuf, &'static str)> {
    let (old, db, mut v) = (s.root.join("data"), s.db(), Vec::new());
    if env("PACKAGING_TOOL_DB_PATH").is_none() {
        v.push((old.join("packaging_tool.db"), db.clone(), "作業用DB"));
        v.extend([fp::FILE, fp::PALLET_FILE].map(|n| (old.join(n), db.with_file_name(n), "直した図")));
    }
    if env("PACKAGING_TOOL_CONFIG_PATH").is_none() {
        v.push((old.join("user_config.json"), s.settings(), "この端末の設定"));
    }
    v.retain(|(a, b, _)| a != b);
    v
}
fn carry(src: &Path, dest: &Path, tmp: &Path) -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(dest.parent().unwrap_or(dest)).map_err(text)?;
    if src.extension().is_some_and(|e| e == "db") {
        // 書いている途中の姿を写さない(`-wal` の中身も入る)
        let _ = std::fs::remove_file(tmp);
        let from = rusqlite::Connection::open_with_flags(src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
        let mut to = rusqlite::Connection::open(tmp).map_err(|e| e.to_string())?;
        rusqlite::backup::Backup::new(&from, &mut to).and_then(|b| b.run_to_completion(500, Duration::ZERO, None)).map_err(|e| e.to_string())?;
    } else {
        std::fs::copy(src, tmp).map_err(text)?;
    }
    std::fs::rename(tmp, dest).map_err(text)
}
/// 前の版がツールのフォルダの中に書いていた物で、新しい場所にまだ無い物を写す(前の場所は消さない)
pub fn migrate(s: &Start) {
    for (src, dest, what) in old_places(s) {
        let there = match (dest.try_exists(), src.try_exists()) {
            (Ok(d), Ok(s)) => d || !s,
            (Err(e), _) | (_, Err(e)) => {
                log::warn(NAME, &format!("{what} を確かめられないので写しません({} → {}): {e}", src.display(), dest.display()));
                continue;
            }
        };
        if there {
            continue;
        }
        let mut tmp = dest.clone().into_os_string();
        tmp.push(".移し中");
        let tmp = PathBuf::from(tmp);
        match carry(&src, &dest, &tmp) {
            Ok(()) => log::info(NAME, &format!("{what}を前の場所(ツールのフォルダの中)から写しました: {} → {}", src.display(), dest.display())),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                log::keep(NAME, "前の場所から写せない", &format!("{what} を前の場所から写せませんでした(写さずに続けます。前の場所はそのまま): {} → {}: {e}", src.display(), dest.display()));
            }
        }
    }
}

// ------------------------------------------------------------------ 組み立て
/// 受け口を1つ組み立てる。画面に答えられるようになるが、まだ準備中
pub fn open(s: &Start) -> Result<Arc<App>, Stuck> {
    check_writable(&s.local)?;
    let (who, defaults, settings) = (identity(), s.defaults(), s.settings());
    // 設定を読むより先に、ログの置き場所だけ決めて記録を始める。設定・DB は、写してから読む
    let settings = Arc::new(UserSettings::new(&settings));
    let sites = Arc::new(Sites { settings: settings.clone(), base: s.root.clone(), local: s.local.clone(), defaults, log_to: RwLock::default(), pc: who.pc_name.clone(), version: s.version.clone() });
    let logger = LogFile::new(sites.clone(), &who);
    logger.install();
    migrate(s);
    log_home::apply(&sites);
    for (n, t) in [("", "=".repeat(60)), ("起動", format!("{} pid={}", s.kind, std::process::id())), ("アプリ本体", s.root.display().to_string()), ("ローカル領域", s.local.display().to_string())] {
        log::info(NAME, &if n.is_empty() { t } else { format!("{n}: {t}") });
    }
    let gone = logs::prune(&log_home::places(&sites), chrono::Local::now().date_naive());
    if !gone.is_empty() {
        log::info("packaging_tool.trace_log", &format!("古いログを消しました: {}", gone.join(", ")));
    }
    let revs = Arc::new(Revs::default());
    let db = s.db();
    let n = |k: &str, d: i64| s.conf["monitoring"][k].as_i64().unwrap_or(d);
    let conf = Conf { root: s.root.clone(), db: db.clone(), shared: sites.master(), local: s.local.clone(), app_id: s.app_id.clone(), version: s.version.clone(), display_name: s.display_name.clone(), token: s.token.clone(), port: s.port,
                      health_poll_sec: n("health_poll_seconds", 15), job_poll_ms: n("job_poll_ms", 300), pythons: s.pythons.clone(), bridge: s.kind != "browser" };
    let world = Arc::new(World::new(Arc::new(Syncer::new(sites.clone(), revs.clone())), db.clone(), who.clone(), s.fetcher, false));
    let admin_default = env("PACKAGING_TOOL_ADMIN_PASSWORD").unwrap_or_else(|| OWN["admin"].as_str().unwrap_or("").into());
    let hub = Hub { settings, floor_plan: db.with_file_name(fp::FILE), who, revs, admin_default, world };
    let app = App::new(conf, hub, &env("PACKAGING_TOOL_MODE").unwrap_or_else(|| "auto".into())).map_err(|e| (format!("アプリを組み立てられませんでした: {e}"), "ツールのフォルダが欠けていないか確かめてください(入れ替えの途中なら、終わってから開き直してください)。".to_string()))?;
    let _ = app.log_file.set(logger);
    log::info("app", &format!("起動: 版 {} / 手元のDB {} / マスタ {} / ログ {}", s.version, db.display(), sites.master().display(), sites.logs().display()));
    Ok(Arc::new(app))
}

fn stage(app: &App, tell: &Tell, text: &str) {
    {
        let mut l = ok(app.live.write());
        (l.stage, l.stage_key) = (text.into(), "prepare".into());
    }
    tell(Say::Stage(text.into()));
}
fn stuck(app: &App, tell: &Tell, code: &'static str, shown: &str, message: &str, hint: &str) {
    log::error(NAME, shown);
    {
        let mut l = ok(app.live.write());
        (l.startup_error, l.stage, l.ready) = (shown.into(), "起動に失敗しました".into(), false);
    }
    tell(Say::Failed(code, message.into(), hint.into()));
}
fn ready(app: &App, tell: &Tell) {
    {
        let mut l = ok(app.live.write());
        (l.ready, l.stage, l.stage_key) = (true, "起動完了".into(), "done".into());
    }
    // 残っている物を先に(ready を受けてすぐ --status を呼ばれても食い違わない)
    tell(Say::Left(control::left(app), app.remote.asked()));
    tell(Say::Ready);
}
/// 裏で決まった間隔で回す。`false` を返したら終わり
fn every(name: &str, wait: Duration, mut work: impl FnMut() -> bool + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(move || loop {
        std::thread::sleep(wait);
        if !std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut work)).unwrap_or(true) {
            return;
        }
    });
}

/// 重い初期化。終わったら(取り込みは待ってから)画面を開けるようにする
pub fn run(app: &Arc<App>, kind: &'static str, tell: Tell) {
    let t = tell.clone();
    let _ = app.stopper.set(Arc::new(move || t(Say::Quit)));
    watch_left(app, &tell);
    let master = app.hub.world.sync.sites.master();
    if let Some(why) = remote_stop::startup_block(&master, &app.hub.who) {
        // 更新の上書きの途中かもしれないので、ここから先へ進まない
        stuck(app, &tell, "data_unavailable", &why, "管理者が更新のため停止中です", &why);
        std::thread::sleep(Duration::from_secs(remote_stop::BLOCK_SHOW));
        tell(Say::Quit);
        return;
    }
    watch_stop(app, kind, &tell);
    stage(app, &tell, "アプリを準備中");
    if let Err(e) = prepare_all(app) {
        let why = format!("初期化に失敗しました: {e}");
        stuck(app, &tell, "internal", &why, &why, "");
        return;
    }
    if kind == "browser" {
        watch_idle(app, &tell);
    }
    notice(app);
    diagnose(app);
    import_then_ready(app, &tell);
}
fn prepare_all(app: &Arc<App>) -> Result<(), String> {
    let sites = &app.hub.world.sync.sites;
    let here = |p: &Path| std::fs::create_dir_all(p).map_err(|e| e.to_string());
    here(app.conf.db.parent().unwrap_or(&app.conf.local))?;
    here(&app.conf.local.join("data"))?;
    let _ = here(&sites.logs());
    // 置き場所が入っているので、取り込みより先に読む
    if give(app).reason == "settings_unreadable" {
        retry_give(app);
    }
    let rebuilt = prepare(&app.conf.db, &chrono::Local::now().format("%Y%m%d_%H%M%S").to_string())?;
    if !rebuilt.is_empty() {
        ok(app.desk.lock()).ulog.strong(format!("[起動] {rebuilt}"));
    }
    selection_log::prune(&selection_log::folder(&app.conf.local));
    source_db::sweep_old_copies(6.0);
    Ok(())
}
/// 配布設定を読む
fn give(app: &App) -> dist::Outcome {
    let out = dist::apply_on_start(&dist_env(app), &MAP_KEYS);
    *ok(app.dist_problem.lock()) = if out.ok { String::new() } else { out.message.clone() };
    if !out.applied.is_empty() {
        log_home::apply(&app.hub.world.sync.sites);
        log::info("packaging_tool.distribution", &format!("配布設定を読み込みました: {}(すでにあったので読まなかったもの: {})", out.applied.join(", "), if out.kept.is_empty() { "なし".into() } else { out.kept.join(", ") }));
    }
    out
}
/// この端末の設定をたまたま読めなかったときは、裏で読み直す
fn retry_give(app: &Arc<App>) {
    let (app, mut left) = (app.clone(), 40);
    every("distribution-retry", Duration::from_secs(15), move || {
        left -= 1;
        if give(&app).reason != "settings_unreadable" {
            return false;
        }
        if left == 0 {
            log::keep("packaging_tool.distribution", "設定を保存できない", "配布設定を読めませんでした(この端末の設定ファイルを40回読み直しても読めませんでした)。次の起動でもう一度読みます");
        }
        left > 0
    });
}
/// 新しい版で最初に開いたときの一言
fn notice(app: &App) {
    let mark = app.conf.local.join("data").join(OWN["notice_mark"].as_str().unwrap_or("notice.txt"));
    if mark.exists() {
        return;
    }
    if let Err(e) = std::fs::write(&mark, "VER4.10.0 の一言を知らせました\n") {
        log::warn("packaging_tool.version_notice", &format!("一言の印を書けません(次の起動でもう一度知らせます): {e}"));
    }
    app.remote.note(OWN["notice"].as_str().unwrap_or(""));
}
/// 取り込み元を1つずつ開いて、結果を記録に残す
fn diagnose(app: &App) {
    let s = &app.hub.world.sync.sites;
    let found: Vec<(String, PathBuf)> = s.find_material().map(|p| (s.names().material.clone(), p)).into_iter().chain(s.find_lots()).collect();
    if found.is_empty() {
        return log::warn(NAME, &format!("取り込み元が1つも見つかりません: マスタ={} 台帳={}", s.master().display(), s.lot().display()));
    }
    for (name, path) in found {
        let p = source_db::probe(&path);
        let side = if p.sidecars.is_empty() { String::new() } else { format!(" / 付き添い {}", p.sidecars.join(",")) };
        if p.ok() {
            log::info(NAME, &format!("取り込み元 {name}: 開けました({} / {}表 / {} / {} バイト{side})", p.opened_by, p.tables.len(), p.journal, p.size));
        } else {
            log::warn(NAME, &format!("取り込み元 {name}: 開けません({} バイト / 印={}{side}): {}", p.size, if p.is_sqlite { "あり" } else { "なし" }, p.error));
        }
    }
}
/// 起動のときの取り込み。終わるまで(上限つきで)待って、画面を開けるようにする
fn import_then_ready(app: &Arc<App>, tell: &Tell) {
    if !app.hub.settings.get("auto_import_on_start").is_none_or(|v| truthy(&v)) {
        log::info(NAME, "起動時の自動取り込みは設定でOFFになっています");
        return ready(app, tell);
    }
    let world = app.hub.world.clone();
    let got = app.jobs.start("import", "起動時の自動取り込み", move |p: &dyn imports::Progress| {
        let conn = get_connection(&world.db).map_err(|e| e.to_string())?;
        apply_schema(&conn)?;
        let out = world.sync.auto_import(&conn, p)?;
        Ok((out.ok(), out.summary()))
    });
    let Ok(job) = got else {
        log::warn(NAME, "すでに処理が走っているため自動取り込みは見送りました");
        return ready(app, tell);
    };
    stage(app, tell, "取り込み中");
    let until = Instant::now() + IMPORT_WAIT;
    while app.jobs.is_running(&job.id) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    if app.jobs.is_running(&job.id) {
        log::warn(NAME, &format!("取り込みが {}秒 で終わらないので、先に画面を開きます", IMPORT_WAIT.as_secs()));
    } else {
        follow_grant(app);
    }
    ready(app, tell);
}
/// 取り込んだアクセス権限で、開くモードを決め直す
fn follow_grant(app: &App) {
    let Ok(conn) = get_connection(&app.conf.db) else { return };
    let grant = app.resolver.resolve(&conn, &app.hub.who);
    if !grant.has_master {
        return;
    }
    let mut l = ok(app.live.write());
    let asked = env("PACKAGING_TOOL_MODE").filter(|m| m != "auto");
    let want = if asked.is_none() { grant.startup_mode().to_string() } else if l.note_mode.is_empty() { l.mode.clone() } else { l.note_mode.clone() };
    if want == l.mode || !grant.allows_mode(&want) {
        return;
    }
    log::info(NAME, &format!("取り込んだアクセス権限で、開くモードを {} から {} にしました", mode_label(&l.mode), mode_label(&want)));
    (l.mode, l.mode_note, l.note_mode) = (want, String::new(), String::new());
}

// ------------------------------------------------------------------ 見張り
/// 残っている物が変わるたびに外枠へ知らせ、返らない操作を記録する
fn watch_left(app: &Arc<App>, tell: &Tell) {
    let (a, t, mut last) = (app.clone(), tell.clone(), None);
    every("control-state", Duration::from_secs(1), move || {
        let now = (control::left(&a), a.remote.asked());
        if last.as_ref() != Some(&now) {
            t(Say::Left(now.0.clone(), now.1));
            last = Some(now);
        }
        true
    });
    let a = app.clone();
    every("stall-watch", stall::CHECK, move || {
        a.stall.check(Instant::now());
        true
    });
}
/// 管理者以外停止のお願いの見張り。前に止められたときの控えも戻す
fn watch_stop(app: &Arc<App>, kind: &'static str, tell: &Tell) {
    for note in stop_keep::restore(app) {
        app.remote.note(note);
    }
    app.remote.install(kind, &app.mode());
    let (a, t) = (app.clone(), tell.clone());
    let look = move || {
        let end = a.remote.tick(&a, chrono::Local::now().timestamp_micros() as f64 / 1e6);
        if end {
            t(Say::Quit);
        }
        !end
    };
    let first = look.clone();
    let _ = std::thread::Builder::new().name("remote-stop-first".into()).spawn(move || first());
    every("remote-stop", remote_stop::POLL, look);
}
/// 画面が居なくなったら終わる(ブラウザ版だけ)
fn watch_idle(app: &Arc<App>, tell: &Tell) {
    app.idle.start();
    let (a, t) = (app.clone(), tell.clone());
    let (mut wall, mut mono, mut kept) = (SystemTime::now(), Instant::now(), false);
    every("idle-exit", TICK, move || {
        let (w, m) = (SystemTime::now(), Instant::now());
        // 時計を戻されたときは、戻された分を「ずれ」として見る
        let gap = w.duration_since(wall).map_or_else(|e| -e.duration().as_secs_f64(), |d| d.as_secs_f64());
        let why = a.idle.tick(gap, (m - mono).as_secs_f64());
        (wall, mono) = (w, m);
        let Some(why) = why else { return true };
        if !a.busy_labels().is_empty() {
            log::info("packaging_tool.idle_exit", "誰も見ていませんが、処理中なので待ちます");
            return true;
        }
        if why != CLOSED && a.unsaved().as_object().is_some_and(|o| !o.is_empty()) {
            if !kept {
                log::warn("packaging_tool.idle_exit", &format!("画面が見えなくなりました({why})が、保存していない図があるので終了しません。開き直して保存するか、画面の「終了」で閉じてください"));
                kept = true;
            }
            return true;
        }
        log::info("packaging_tool.idle_exit", &format!("誰も見ていないので終了します({why})"));
        t(Say::Quit);
        false
    });
}

/// 終わるときの後始末。共有が応答しなくても、上限で抜ける
pub fn close(app: &Arc<App>, limit: Duration) {
    app.bring.kill_children();
    let (a, (done, wait)) = (app.clone(), std::sync::mpsc::channel());
    std::thread::spawn(move || {
        a.remote.leave(&a);
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(limit);
    log::info(NAME, &format!("終了しました: mode={}", app.mode()));
    if let Some(f) = app.log_file.get() {
        f.flush(Duration::from_secs(3));
    }
}

/// `--check` に出す、実行環境の確認の結果(出す行, 使えるか)
pub fn check(s: &Start) -> (Vec<String>, bool) {
    let mut v = vec![format!("アプリ: {} VER{}({})", s.display_name, s.version, s.app_id), format!("ローカル領域: {}", s.local.display()), format!("作業用DB: {}", s.db().display())];
    if s.conf.is_null() {
        v.push("【注意】config\\app.json を読めませんでした。既定値で動作します".into());
    }
    if let Err((why, hint)) = check_writable(&s.local) {
        v.extend([format!("[エラー] {why}"), hint]);
        return (v, false);
    }
    if let Err(e) = crate::page::Pages::load(&s.root.join("app").join("templates"), &s.version) {
        v.extend([format!("[エラー] {e}"), "ツールのフォルダが欠けていないか確かめてください。".into()]);
        return (v, false);
    }
    v.push("確認できました".into());
    (v, true)
}
