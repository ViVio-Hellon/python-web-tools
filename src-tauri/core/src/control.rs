//! 連携契約 v1 の「通知・状態・停止」。
//!
//! ```text
//! 動いている exe ── runtime\state.json(状態。変わるたびに書く)
//!               ◀─ runtime\stop_request.json(別に起こした exe --stop の頼み)
//!               ── runtime\stop_reply.json(返事)
//! ```
//!
//! **止めてよいかの判定は Python がする**(処理中・保存していない入力・管理者以外停止モード。
//! `app/routes/control.py`)。ここは頼みと返事の受け渡しと、外へ見せる形だけを持つ。
//! 状態ファイルは外枠どうしだけで読み書きする(Microsoft Store の Python はローカル領域を
//! 別の場所に置き換えるので、Python とはファイルで受け渡さない)。

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Map, Value};

use crate::{config, instance, logs, process};

pub const PROTOCOL: i64 = 1;
/// 準備中の知らせを、これより長く途切れさせない(ランチャーは止まったのと見分けられない)
const PROGRESS_EVERY: Duration = Duration::from_secs(8);
/// ready の前に状態ファイルを書けるまで待つ上限
const READY_WRITE_LIMIT: Duration = Duration::from_secs(3);

// ------------------------------------------------------------------
// 標準出力。**書けなくても止まらない**(println! は書けないと落ちるので使わない)
// ------------------------------------------------------------------
pub fn out_line(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(format!("{text}\n").as_bytes());
    let _ = out.flush();
}

static LAUNCHER: AtomicBool = AtomicBool::new(false);
/// start.bat(診断)から起こされた。経過をコンソールへ文で書く
static CONSOLE: AtomicBool = AtomicBool::new(false);

/// `--launcher-protocol 1` で起こされたか(ブラウザもエラーの窓も自分で出さない)
pub fn launcher() -> bool {
    LAUNCHER.load(Ordering::SeqCst)
}

pub fn set_launcher(on: bool) {
    LAUNCHER.store(on, Ordering::SeqCst);
}

pub fn set_console(on: bool) {
    CONSOLE.store(on, Ordering::SeqCst);
}

pub fn console_line(text: &str) {
    if CONSOLE.load(Ordering::SeqCst) && !launcher() {
        out_line(text);
    }
}

fn emit(event: &str, mode: &str, pid: u32, extra: Value) {
    if !launcher() {
        return;
    }
    let mut m = json!({
        "protocol": PROTOCOL, "event": event, "app_id": config::app_id(),
        "mode": mode, "pid": pid, "version": config::version(),
    });
    if let (Some(m), Value::Object(extra)) = (m.as_object_mut(), extra) {
        m.extend(extra);
    }
    out_line(&m.to_string());
}

pub fn emit_progress(mode: &str, message: &str) {
    emit("progress", mode, std::process::id(), json!({"message": message}));
}

pub fn emit_ready(mode: &str, pid: u32, url: &str, reused: bool) {
    let mut extra = json!({"reused": reused});
    if mode == "browser" {
        extra["url"] = json!(url);
    }
    emit("ready", mode, pid, extra);
}

pub fn emit_error(mode: &str, code: &str, message: &str) {
    logs::info(&format!("起動できません({code}): {message}"));
    // 通知は1行。改行入りの理由は1行にまとめる
    let one = message.split('\n').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    emit("error", mode, std::process::id(), json!({"code": code, "message": one}));
}

// ------------------------------------------------------------------
// 受け渡しのファイル
// ------------------------------------------------------------------
fn state_file() -> PathBuf {
    config::runtime_dir().join("state.json")
}
fn request_file() -> PathBuf {
    config::runtime_dir().join("stop_request.json")
}
fn reply_file() -> PathBuf {
    config::runtime_dir().join("stop_reply.json")
}

/// 書いて置き換える。Windows では、ほかの人(ランチャー・`--status`)が読んでいる最中だと置き換えが断られるので、
/// 少し待って何度かやり直す(1回で諦めると、ready のあとも「準備中」が残っていた)
fn write_json(path: &PathBuf, v: &Value) -> bool {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if std::fs::write(&tmp, v.to_string()).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    for _ in 0..WRITE_TRIES {
        if std::fs::rename(&tmp, path).is_ok() {
            return true;
        }
        std::thread::sleep(RETRY_GAP);
    }
    let _ = std::fs::remove_file(&tmp);
    false
}

const WRITE_TRIES: usize = 20;
const READ_TRIES: usize = 10;
const RETRY_GAP: Duration = Duration::from_millis(50);

/// 読む。ファイルはあるのに読めない(置き換えの最中・書きかけ)ときは、少し待って何度か読み直す
fn read_json(path: &PathBuf) -> Option<Value> {
    for i in 0..READ_TRIES {
        match std::fs::read(path) {
            Ok(bytes) => {
                if let Ok(v) = serde_json::from_slice(&bytes) {
                    return Some(v);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => {}
        }
        if i + 1 < READ_TRIES {
            std::thread::sleep(RETRY_GAP);
        }
    }
    None
}

// ------------------------------------------------------------------
// 動いている側
// ------------------------------------------------------------------
/// 停止の頼みへの答え
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// 0 = 終わる / 3 = 処理中・未保存なので止めない / 1 = 止められない
    pub code: i32,
    pub message: String,
}

impl Answer {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// 止めてよいかを決めるもの(引数は `--force` か)。Python に訊く
type Judge = Box<dyn Fn(bool) -> Answer + Send + Sync>;
/// 終わり方(窓を閉じる・待ち受けを止める)。引数は終了コード
type ExitHook = Box<dyn Fn(i32) + Send + Sync>;

#[derive(Default)]
struct Live {
    mode: String,
    url: String,
    nonce: String,
    started: u64,
    versions: String,
    stage: String,
    ready: bool,
    /// 起動できなかった・途中で止まった理由(理由の画面を出したまま残っている)
    failed: String,
    stopping: bool,
    /// Python が知らせた、処理中のもの・保存していない入力
    left: Vec<String>,
    /// 管理者以外停止モード中(Python が答えないときの判断に使う)
    admin_stop: bool,
    test_busy: bool,
    last_written: String,
    last_progress: Option<(Instant, String)>,
    began: Option<Instant>,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
static JUDGE: OnceLock<Judge> = OnceLock::new();
static EXIT: OnceLock<ExitHook> = OnceLock::new();
static EXIT_CODE: Mutex<Option<i32>> = Mutex::new(None);

fn live() -> MutexGuard<'static, Option<Live>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

fn update(f: impl FnOnce(&mut Live)) {
    if let Some(l) = live().as_mut() {
        f(l);
    }
    write_state();
}

/// 起動を始めた(錠を握ったあと)。見回りを始める
pub fn begin(mode: &str, judge: impl Fn(bool) -> Answer + Send + Sync + 'static) {
    // 試験用の「処理中」。ランチャー管理下の印と両方そろったときだけ効く(契約 §9)
    let test_busy = launcher() && std::env::var("LAUNCHER_CONTRACT_TEST_BUSY").map(|v| v.trim() == "1").unwrap_or(false);
    *live() = Some(Live {
        mode: mode.into(),
        nonce: crate::bridge::new_token(),
        started: process::started(std::process::id()).unwrap_or(0),
        versions: config::version_set(),
        stage: "起動しています".into(),
        test_busy,
        began: Some(Instant::now()),
        ..Live::default()
    });
    let _ = JUDGE.set(Box::new(judge));
    let _ = std::fs::remove_file(request_file());
    let _ = std::fs::remove_file(reply_file());
    if test_busy {
        logs::info("試験のため、起動直後から処理中として振る舞います(LAUNCHER_CONTRACT_TEST_BUSY)");
    }
    write_state();
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(300));
        progress();
        handle_request();
        write_state();
    });
}

pub fn set_exit_hook(f: impl Fn(i32) + Send + Sync + 'static) {
    let _ = EXIT.set(Box::new(f));
}

/// ブラウザ版の入口(待ち受けを始めたとき)
pub fn set_url(url: &str) {
    update(|l| l.url = url.into());
}

/// いま準備の何をしているか
pub fn set_stage(stage: &str) {
    if stage.is_empty() {
        return;
    }
    console_line(stage);
    update(|l| l.stage = stage.into());
    progress();
}

/// 準備中なら、していることを知らせる。変わったとき、または前の知らせから間が空いたとき
fn progress() {
    if !launcher() {
        return;
    }
    let mut guard = live();
    let Some(l) = guard.as_mut() else { return };
    if l.ready || l.stopping || !l.failed.is_empty() {
        return;
    }
    let again = match &l.last_progress {
        Some((at, stage)) if *stage == l.stage => {
            if at.elapsed() < PROGRESS_EVERY {
                return;
            }
            true
        }
        _ => false,
    };
    let secs = l.began.map(|b| b.elapsed().as_secs()).unwrap_or(0);
    let message = if again { format!("{}({secs}秒)", l.stage) } else { l.stage.clone() };
    l.last_progress = Some((Instant::now(), l.stage.clone()));
    let mode = l.mode.clone();
    // 錠を持ったまま書く(ready のあとに準備中の知らせが出ないように)
    emit_progress(&mode, &message);
}

/// 業務画面を開けるようになった。知らせるのは1回だけ
pub fn set_ready() {
    let mut said = None;
    {
        let mut guard = live();
        if let Some(l) = guard.as_mut() {
            if !l.ready && !l.stopping {
                l.ready = true;
                said = Some((l.mode.clone(), l.url.clone(), l.began.map(|b| b.elapsed().as_secs()).unwrap_or(0)));
            }
        }
    }
    // 先に状態を書く(知らせを受けてすぐ --status を呼ばれても食い違わない)。**書けるまで ready を出さない**
    let deadline = Instant::now() + READY_WRITE_LIMIT;
    while !write_state() && Instant::now() < deadline {
        std::thread::sleep(RETRY_GAP);
    }
    if let Some((mode, url, secs)) = said {
        logs::info(&format!("使えるようになりました({mode}・{secs}秒)"));
        emit_ready(&mode, std::process::id(), &url, false);
    }
}

pub fn is_ready() -> bool {
    live().as_ref().map(|l| l.ready).unwrap_or(false)
}

/// Python の知らせ: 処理中のもの・保存していない入力・管理者以外停止モード
pub fn set_left(left: Vec<String>, admin_stop: bool) {
    update(|l| {
        l.left = left;
        l.admin_stop = admin_stop;
    });
}

/// 管理者以外停止モード中か(Python が最後に知らせたもの)
pub fn admin_stop() -> bool {
    live().as_ref().map(|l| l.admin_stop).unwrap_or(false)
}

pub fn failed() -> bool {
    live().as_ref().map(|l| !l.failed.is_empty()).unwrap_or(false)
}

/// 起動できなかった(理由の画面を出したまま残る)
pub fn set_failed(why: &str) {
    update(|l| l.failed = why.split('\n').next().unwrap_or("").to_string());
}

/// 終わる。終わり方は入口ごと(窓・ブラウザ版)に登録したもの
pub fn request_exit(code: i32) {
    {
        let mut slot = EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return; // もう終わり始めている
        }
        *slot = Some(code);
    }
    update(|l| l.stopping = true);
    // 片付けで固まっても必ず終わる
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        logs::info("片付けが終わらないので、そのまま終わります");
        finish();
        std::process::exit(code);
    });
    match EXIT.get() {
        Some(f) => f(code),
        None => {
            finish();
            std::process::exit(code)
        }
    }
}

pub fn exiting() -> bool {
    EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub fn exit_code() -> i32 {
    EXIT_CODE.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(0)
}

/// 終わるときに状態を片付ける(この exe が書いたものだけ)
pub fn finish() {
    let mut guard = live();
    if guard.take().is_some() {
        if let Some(v) = read_json(&state_file()) {
            if v["pid"].as_u64() == Some(std::process::id() as u64) {
                let _ = std::fs::remove_file(state_file());
            }
        }
        logs::info("終了しました");
    }
}

/// 状態ファイルを書く。書けた(または変わっていない)なら true
fn write_state() -> bool {
    let mut guard = live();
    let Some(l) = guard.as_mut() else { return true };
    let state = if !l.ready || l.stopping || !l.failed.is_empty() {
        "starting"
    } else if l.test_busy || !l.left.is_empty() {
        "busy"
    } else {
        "ready"
    };
    let v = json!({
        "app_id": config::app_id(), "pid": std::process::id(), "started": l.started, "mode": l.mode,
        "url": l.url, "state": state, "stage": l.stage, "failed": l.failed, "stopping": l.stopping,
        "left": l.left, "admin_stop": l.admin_stop, "nonce": l.nonce, "versions": l.versions,
    });
    let text = v.to_string();
    // 書けなかったら(読まれている最中など)、次の見回りでもう一度書く
    if text == l.last_written {
        return true;
    }
    if write_json(&state_file(), &v) {
        l.last_written = text;
        return true;
    }
    false
}

fn handle_request() {
    let Some(req) = read_json(&request_file()) else { return };
    let _ = std::fs::remove_file(request_file());
    let force = req["force"].as_bool().unwrap_or(false);
    let (nonce_ok, test_busy, stopping) = {
        let guard = live();
        let Some(l) = guard.as_ref() else { return };
        (req["nonce"].as_str() == Some(l.nonce.as_str()), l.test_busy, l.stopping)
    };
    let answer = if !nonce_ok {
        Answer::new(1, "停止の頼みが、いま動いているものへの頼みではありません。もう一度止めてください。")
    } else if stopping {
        Answer::new(0, "終了します。")
    } else if test_busy && !force {
        Answer::new(3, "処理中です(連携契約の確認の試験)。終わってから止めてください。")
    } else {
        JUDGE.get().map(|judge| judge(force)).unwrap_or_else(|| Answer::new(0, "終了します。"))
    };
    logs::info(&format!("停止の頼み{}: {} {}", if force { "(強制)" } else { "" }, answer.code, answer.message));
    write_json(
        &reply_file(),
        &json!({"id": req["id"], "code": answer.code, "message": answer.message.replace('\n', " ")}),
    );
    if answer.code == 0 {
        request_exit(0);
    }
}

// ------------------------------------------------------------------
// 別に起こした exe の側(--status / --stop / 2つ目の起動)
// ------------------------------------------------------------------
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    /// stopped / starting / ready / busy
    pub state: String,
    pub mode: String,
    pub pid: Option<u32>,
    pub url: String,
    pub stage: String,
    pub failed: String,
    pub stopping: bool,
    pub left: Vec<String>,
    pub versions: String,
    admin_stop: bool,
    started: u64,
    nonce: String,
}

/// いま動いているもの(錠と、状態ファイルの pid・起動時刻の組で確かめる)
pub fn seen() -> Seen {
    let file = read_json(&state_file());
    if let Some(v) = &file {
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let pid = v["pid"].as_u64().unwrap_or(0) as u32;
        let started = v["started"].as_u64().unwrap_or(0);
        if pid != 0 && process::started(pid) == Some(started) {
            return Seen {
                state: text("state"),
                mode: text("mode"),
                pid: Some(pid),
                url: text("url"),
                stage: text("stage"),
                failed: text("failed"),
                stopping: v["stopping"].as_bool().unwrap_or(false),
                left: v["left"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default(),
                versions: text("versions"),
                admin_stop: v["admin_stop"].as_bool().unwrap_or(false),
                started,
                nonce: text("nonce"),
            };
        }
    }
    let held = instance::held(&config::runtime_dir());
    if !held && file.is_some() {
        // 前に落ちたときの残り。新しく始まったものが書いた直後ではないか、もう一度だけ見る
        if read_json(&state_file()) == file {
            let _ = std::fs::remove_file(state_file());
            logs::info("前の起動の状態ファイルが残っていたので片付けました");
        }
    }
    Seen { state: if held { "starting" } else { "stopped" }.into(), ..Seen::default() }
}

fn mode_label(mode: &str) -> &'static str {
    match mode {
        "browser" => "ブラウザ版",
        "desktop" => "デスクトップ版",
        _ => "梱包資材総合ツール",
    }
}

/// `--status`。(標準出力の1行, 終了コード 0 = 使える / 2 = 準備中 / 1 = 動いていない)
pub fn status(text: bool) -> (String, i32) {
    describe(&seen(), text)
}

fn describe(s: &Seen, text: bool) -> (String, i32) {
    let label = mode_label(&s.mode);
    // いまのランチャーは答えの行の**はじめの80字**から URL を読むので、長くなり得るものより前に書く
    let at = if s.mode == "browser" { format!("({})", s.url) } else { String::new() };
    let (message, code) = match s.state.as_str() {
        "ready" => (format!("{label}が使えます{at}"), 0),
        "busy" if s.left.is_empty() => (format!("{label}が使えます{at}。処理中です"), 0),
        "busy" => (format!("{label}が使えます{at}。残っているもの: {}", s.left.join("、")), 0),
        "starting" if s.stopping => (format!("{label}は終わるところです"), 2),
        "starting" if !s.failed.is_empty() => (format!("{label}を始められませんでした: {}", s.failed), 2),
        "starting" if s.stage.is_empty() => (format!("{label}の準備中です"), 2),
        "starting" => (format!("{label}の準備中です: {}", s.stage), 2),
        _ => ("動いていません".to_string(), 1),
    };
    if text {
        return (message, code);
    }
    let mut m = Map::new();
    m.insert("protocol".into(), json!(PROTOCOL));
    m.insert("app_id".into(), json!(config::app_id()));
    m.insert("state".into(), json!(s.state));
    m.insert("mode".into(), if s.mode.is_empty() { Value::Null } else { json!(s.mode) });
    m.insert("pid".into(), json!(s.pid));
    if s.mode == "browser" && !s.url.is_empty() {
        m.insert("url".into(), json!(s.url));
    }
    m.insert("message".into(), json!(message));
    (Value::Object(m).to_string(), code)
}

fn wait_gone(s: &Seen, limit: Duration) -> bool {
    let pid = s.pid.unwrap_or(0);
    let end = SystemTime::now() + limit;
    loop {
        if process::started(pid) != Some(s.started) {
            return true;
        }
        if SystemTime::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `--stop`。(標準出力の1行, 終了コード 0 = 止めた / 3 = 止めなかった / 1 = 止められない)
pub fn stop(force: bool) -> (String, i32) {
    let end = SystemTime::now() + Duration::from_secs(5);
    let mut s = seen();
    while s.state != "stopped" && s.pid.is_none() && SystemTime::now() < end {
        std::thread::sleep(Duration::from_millis(200));
        s = seen();
    }
    if s.state == "stopped" {
        return ("動いていません(止める必要はありません)".into(), 0);
    }
    if s.pid.is_none() {
        return ("起動した直後で、止める相手を確かめられませんでした。少し待ってからもう一度止めてください".into(), 1);
    }
    let label = mode_label(&s.mode);
    let id = crate::bridge::new_token();
    let _ = std::fs::remove_file(reply_file());
    if !write_json(&request_file(), &json!({"id": id, "force": force, "nonce": s.nonce})) {
        return (format!("停止の頼みを書けませんでした({})", config::runtime_dir().display()), 1);
    }
    let end = SystemTime::now() + Duration::from_secs(20);
    let mut reply = None;
    while reply.is_none() && SystemTime::now() < end && process::started(s.pid.unwrap_or(0)) == Some(s.started) {
        reply = read_json(&reply_file()).filter(|r| r["id"].as_str() == Some(id.as_str()));
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_file(request_file());
    if let Some(r) = &reply {
        let _ = std::fs::remove_file(reply_file());
        let code = r["code"].as_i64().unwrap_or(1) as i32;
        if code != 0 {
            return (r["message"].as_str().unwrap_or("止められませんでした").to_string(), code);
        }
    }
    if reply.is_some() || !force {
        if wait_gone(&s, Duration::from_secs(if reply.is_some() { 25 } else { 0 })) {
            return (format!("{label}を終了しました"), 0);
        }
        if !force {
            return (
                match reply {
                    Some(_) => format!("{label}は終わる手続きを始めましたが、まだ動いています。少し待ってください"),
                    None => format!("{label}が答えません(処理の途中かもしれません)。少し待ってからもう一度、強制的に止めるときは --force を付けてください"),
                },
                1,
            );
        }
    }
    // 管理者以外停止モード中は、控えを残せたと確かめられないまま落とさない
    if s.admin_stop && reply.is_none() {
        return (format!("{label}が答えず、打ちかけの控えを残せたか確かめられないので止めませんでした"), 1);
    }
    if process::started(s.pid.unwrap_or(0)) != Some(s.started) {
        return (format!("{label}を終了しました"), 0);
    }
    if process::kill(s.pid.unwrap_or(0)) && wait_gone(&s, Duration::from_secs(10)) {
        logs::info(&format!("{label}が答えないので強制終了しました(pid {:?})", s.pid));
        return (format!("{label}が答えないので強制終了しました"), 0);
    }
    (format!("{label}を強制終了できませんでした。タスクマネージャーで確かめてください"), 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(state: &str, mode: &str) -> Seen {
        Seen { state: state.into(), mode: mode.into(), pid: Some(7), url: "http://127.0.0.1:5000/".into(), ..Seen::default() }
    }

    #[test]
    fn 状態の文と終了コード() {
        assert_eq!(describe(&at("ready", "browser"), true), ("ブラウザ版が使えます(http://127.0.0.1:5000/)".into(), 0));
        assert_eq!(describe(&at("ready", "desktop"), true), ("デスクトップ版が使えます".into(), 0));
        let mut busy = at("busy", "browser");
        busy.left = vec!["資材計算の取り込み".into()];
        assert_eq!(describe(&busy, true).1, 0);
        assert!(describe(&busy, true).0.starts_with("ブラウザ版が使えます(http://127.0.0.1:5000/)。"), "URL は80字までに入る");
        assert_eq!(describe(&at("starting", "desktop"), true).1, 2);
        assert_eq!(describe(&Seen { state: "stopped".into(), ..Seen::default() }, true), ("動いていません".into(), 1));
    }

    #[test]
    fn 状態のjsonは契約の形() {
        let v: Value = serde_json::from_str(&describe(&at("ready", "browser"), false).0).unwrap();
        assert_eq!(v["protocol"], 1);
        assert_eq!(v["app_id"], "nlm.packaging-tool");
        assert_eq!(v["url"], "http://127.0.0.1:5000/");
        assert_eq!(v["pid"], 7);
        let v: Value = serde_json::from_str(&describe(&at("ready", "desktop"), false).0).unwrap();
        assert!(v.get("url").is_none(), "デスクトップ版は url を出さない");
        let v: Value = serde_json::from_str(&describe(&Seen { state: "stopped".into(), ..Seen::default() }, false).0).unwrap();
        assert!(v["mode"].is_null() && v["pid"].is_null() && v.get("message").is_some());
    }
}
