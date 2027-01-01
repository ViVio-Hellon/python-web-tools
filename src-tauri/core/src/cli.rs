//! 入口。引数を読み、窓 / ブラウザ版 / 状態 / 停止 / 診断へ振り分ける。
//!
//! ```text
//! (なし)              デスクトップ版(窓)。ポートは開かない
//! --browser           ブラウザ版。127.0.0.1 の、OS が選んだポートで待ち受ける
//!   --launcher-protocol 1   ランチャー管理下。標準出力に通知(JSON Lines)を書き、ブラウザも
//!                           エラーの窓も自分で出さない
//!   --diagnostic            3機能とも細かいログまで残す
//!   --console               経過を呼び出し元のコンソールに書く(start.bat)
//! --status [--text]   状態。0 = 使える / 2 = 準備中 / 1 = 動いていない
//! --stop [--force]    停止。0 = 止めた / 3 = 処理中・未保存なので止めない / 1 = 止められない
//! --check             実行環境の確認だけして終わる(start.bat --check)
//! --can-ask           人が答えられる窓から呼ばれたか(0 = はい。stop.bat が質問の前に使う)
//! ```

use std::fs::File;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::bridge::{self, Bridge, Event, Phase, Shell};
use crate::control::{self, Answer};
use crate::router::{self, Shared, Via};
use crate::{config, instance, logs, process, web};

/// 同じものを2つ起こしたとき、動いている方の準備を待つ上限(取り込みを待つ 150 秒より長く)
const REUSE_WAIT: Duration = Duration::from_secs(180);
/// 起動できなかった理由の画面が、だれにも見られなくなってから終わるまで
const FAILED_QUIET_SECS: u64 = 120;
/// Python に「止めてよいか」を訊いて待つ上限
const JUDGE_WAIT: Duration = Duration::from_secs(10);

/// 窓の動かし方(Tauri の側が持つ)
pub type Desktop = fn(DesktopStart) -> i32;

pub struct DesktopStart {
    pub bridge: Arc<Bridge>,
    /// 窓からの要求の答え方(ブラウザ版と同じ Router)
    pub router: axum::Router,
    /// もう窓が動いている。新しく開かず、前に出してもらって終わる
    pub second: bool,
}

pub fn run(args: &[String], desktop: Option<Desktop>) -> i32 {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str);
    control::set_launcher(after("--launcher-protocol") == Some("1"));
    process::keep_std_handles_private();
    if has("--can-ask") {
        return i32::from(!process::can_ask());
    }
    if ["--status", "--stop", "--check", "--console"].iter().any(|f| has(f)) {
        process::attach_console();
    }
    control::set_console(has("--console"));
    if has("--status") {
        let (line, code) = control::status(has("--text"));
        control::out_line(&line);
        return code;
    }
    if has("--stop") {
        let (line, code) = stop(has("--force"));
        control::out_line(&line);
        return code;
    }
    if has("--check") {
        return check();
    }
    if has("--browser") {
        return run_browser(has("--diagnostic"));
    }
    match desktop {
        Some(window) => run_desktop(has("--diagnostic"), window),
        None => {
            control::emit_error("desktop", "internal", "この実行ファイルは窓を持っていません");
            1
        }
    }
}

// ------------------------------------------------------------------
// 始めてよいか(1台で1つだけ)
// ------------------------------------------------------------------
enum Entry {
    /// 始めてよい。錠は終わるまで握る
    Go(File),
    /// 始めない(終了コード)
    Done(i32),
    /// 窓がもう動いている(単独で起こされた窓だけ。前に出してもらう)
    Second,
}

fn enter(mode: &str) -> Entry {
    let mut replaced = false;
    let mut end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(lock) = instance::acquire(&config::runtime_dir()) {
            return Entry::Go(lock);
        }
        let s = control::seen();
        if s.pid.is_none() && !control::launcher() && mode == "desktop" && Instant::now() + Duration::from_secs(26) > end {
            // 状態を書かない 4.9.10 以前の窓が動いている。その窓を前に出してもらう
            return Entry::Second;
        }
        if s.pid.is_none() || s.stopping {
            // 起動した直後か、終わるところ。どちらかに決まるまで少し待つ
            if Instant::now() > end {
                let why = "梱包資材総合ツールがもう動いています。その窓を閉じるか、少し待ってからもう一度起動してください。";
                control::emit_error(mode, "internal", why);
                process::notice(why);
                return Entry::Done(1);
            }
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        if s.mode != mode {
            let why = if s.mode == "browser" {
                "ブラウザ版の梱包資材総合ツールが動いています。ブラウザの画面を使うか、「終了」を押してから開いてください。"
            } else {
                "デスクトップ版の梱包資材総合ツールが動いています。その窓を使うか、窓を閉じてから開いてください。"
            };
            control::emit_error(mode, "already_running_other_mode", why);
            process::notice(why);
            return Entry::Done(1);
        }
        // 違う版・起動できなかった理由の画面のままなら、終わらせて立て直す。
        // **処理中か未保存なら止めずに、動いている方を使う**(停止の判定は --stop と同じ)
        let old = !s.versions.is_empty() && s.versions != config::version_set();
        if !replaced && (!s.failed.is_empty() || (old && s.state == "ready")) {
            replaced = true;
            control::emit_progress(mode, "前の版を終わらせています");
            let (why, code) = control::stop(false);
            logs::info(&format!("動いていたもの({})を立て直します: {code} {why}", s.versions));
            if code == 0 {
                end = Instant::now() + Duration::from_secs(30);
                continue;
            }
        }
        return reuse(mode);
    }
}

/// 同じモードでもう動いている。動いている方を使う(契約 §3)
fn reuse(mode: &str) -> Entry {
    if !control::launcher() {
        if mode == "desktop" {
            return Entry::Second;
        }
        // 準備中でも開く(待機画面が出る)
        open_browser(&control::seen().url);
        return Entry::Done(0);
    }
    let end = Instant::now() + REUSE_WAIT;
    let mut said = Instant::now();
    loop {
        let s = control::seen();
        match (s.state.as_str(), s.pid) {
            ("ready" | "busy", Some(pid)) => {
                control::emit_ready(mode, pid, &s.url, true);
                return Entry::Done(0);
            }
            ("starting", _) if s.failed.is_empty() && !s.stopping && Instant::now() < end => {
                if said.elapsed() > Duration::from_secs(5) {
                    said = Instant::now();
                    control::emit_progress(mode, &format!("動いている方の準備を待っています: {}", s.stage));
                }
                thread::sleep(Duration::from_millis(200));
            }
            _ => {
                let why = if s.failed.is_empty() { "動いている方の準備が終わりません".into() } else { s.failed };
                control::emit_error(mode, "internal", &why);
                return Entry::Done(1);
            }
        }
    }
}

fn open_browser(url: &str) {
    if url.is_empty() {
        return;
    }
    if let Err(e) = open::that_detached(url) {
        process::notice(&format!("ブラウザを開けませんでした({e})。ブラウザで {url} を開いてください。"));
    }
}

// ------------------------------------------------------------------
// 起動
// ------------------------------------------------------------------
fn begin(mode: &'static str, port: u16, diagnostic: bool) -> Arc<Bridge> {
    logs::info(&format!(
        "起動: {mode} {}{} 本体 {}",
        config::version(),
        if control::launcher() { "(ランチャー管理下)" } else { "" },
        config::app_root().display()
    ));
    let shell = Shell { kind: mode, port, diagnostic };
    let bridge = Bridge::new(config::app_root().to_path_buf(), bridge::new_token(), shell);
    let judge = bridge.clone();
    control::begin(mode, move |force| may_stop(&judge, force));
    bridge
}

/// 止めてよいか。**決めるのは Python**(`app/routes/control.py`)
fn may_stop(bridge: &Bridge, force: bool) -> Answer {
    let go = || Answer::new(0, "終了します");
    if bridge.phase() != Phase::Started {
        return go(); // まだ始まっていない・もう居ない。失うものが無い
    }
    match bridge.ask("/api/control/stop", &json!({"force": force}), JUDGE_WAIT) {
        Ok(v) => {
            let code = v["code"].as_i64().unwrap_or(1) as i32;
            if code == 0 && v["pages"].as_u64().unwrap_or(0) > 0 {
                // 開いている画面が「終了しました」に替わるのを少し待つ(画面は毎秒たずねている)
                thread::sleep(Duration::from_millis(1300));
            }
            Answer::new(code, v["message"].as_str().unwrap_or(""))
        }
        Err(e) if e == "HTTP 503" => go(), // 本体を組み立てている途中(待機画面が答えている)
        Err(e) => {
            logs::info(&format!("止めてよいかを Python に訊けませんでした: {e}"));
            if !force {
                Answer::new(1, "処理が答えないので、止めてよいか確かめられません。少し待ってからもう一度止めてください")
            } else if control::admin_stop() {
                Answer::new(1, "処理が答えず、打ちかけの控えを残せないので止めませんでした")
            } else {
                go()
            }
        }
    }
}

/// Python の知らせを受ける。`lost` は、動いていた Python が居なくなったときの画面の出し方
fn listen(mode: &'static str, bridge: &Arc<Bridge>, lost: impl Fn() + Send + Sync + 'static) {
    let asked = Arc::downgrade(bridge);
    bridge.set_on_event(move |event| match event {
        Event::Stage(text) => control::set_stage(&text),
        Event::Ready => {
            control::console_line("使えるようになりました");
            control::set_ready();
        }
        Event::Left(left, admin_stop) => control::set_left(left, admin_stop),
        Event::Failed(f) => {
            let text = if f.hint.is_empty() { f.message.clone() } else { format!("{}\n{}", f.message, f.hint) };
            control::console_line(&format!("起動できませんでした: {text}"));
            if control::launcher() && !control::is_ready() {
                control::emit_error(mode, &f.code, &text);
                control::request_exit(1);
            } else {
                logs::info(&format!("起動できませんでした({}): {text}", f.code));
                control::set_failed(&f.message);
            }
        }
        Event::Existing(url, pid) => {
            // 4.9.10 以前のブラウザ版(ポートで待ち受ける Python)が使用中。そちらを使う。
            // その版は URL の `?t=` で合言葉を受けるので、URL はそのまま渡す(入れ替えの間だけ)
            if control::launcher() {
                control::emit_ready(mode, pid, &url, true);
            } else {
                open_browser(&url);
            }
            control::request_exit(0);
        }
        Event::Quit => control::request_exit(0),
        Event::Ask(number, what, body) => {
            // 頼みは別のスレッドで(Python の知らせを読む所を止めない)
            if let Some(bridge) = asked.upgrade() {
                std::thread::spawn(move || bridge.answer(number, &crate::router::do_ask(&what, &body, &|v| bridge.tell_progress(number, &v))));
            }
        }
        Event::SpecPrefetch(no) => {
            crate::router::spec_fetcher().prefetch(&no);
        }
        Event::Lost if control::exiting() => {}
        Event::Lost => {
            logs::info("Python が途中で居なくなりました");
            control::set_failed("処理が途中で止まりました。開き直してください");
            lost();
        }
    });
}

fn run_browser(diagnostic: bool) -> i32 {
    let _lock = match enter("browser") {
        Entry::Go(lock) => lock,
        Entry::Done(code) => return code,
        Entry::Second => return 0,
    };
    let start = || -> std::io::Result<_> {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let (listener, port) = rt.block_on(web::bind())?;
        Ok((rt, listener, port))
    };
    let (rt, listener, port) = match start() {
        Ok(v) => v,
        Err(e) => {
            let why = format!("127.0.0.1 で待ち受けを始められませんでした: {e}");
            control::emit_error("browser", "bind_failed", &why);
            process::notice(&why);
            return 1;
        }
    };
    let url = format!("http://127.0.0.1:{port}/");
    let bridge = begin("browser", port, diagnostic);
    control::set_url(&url);
    logs::info(&format!("待ち受けを始めました: {url}"));

    let (tell_stop, stop) = tokio::sync::watch::channel(false);
    control::set_exit_hook(move |_| {
        let _ = tell_stop.send(true);
    });
    // 居なくなったら、ブラウザ版は終わる(画面には「通信できません」が出る。残ると次の起動の邪魔になる)
    listen("browser", &bridge, || control::request_exit(1));
    let starter = bridge.clone();
    thread::spawn(move || starter.start());

    let shared = Shared::new(bridge.clone(), Via::Browser(port));
    let watched = shared.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(5));
        if control::failed() && watched.quiet_secs() > FAILED_QUIET_SECS {
            logs::info("起動できなかった理由の画面が見られていないので終わります");
            control::request_exit(1);
            return;
        }
    });
    if !control::launcher() {
        control::console_line(&format!("画面を開きます: {url}"));
        open_browser(&url);
    }
    if let Err(e) = rt.block_on(web::serve(listener, router::router(shared), stop)) {
        logs::info(&format!("待ち受けが止まりました: {e}"));
    }
    rt.shutdown_timeout(Duration::from_millis(500));
    bridge.shutdown(Duration::from_secs(8));
    control::finish();
    control::exit_code()
}

fn run_desktop(diagnostic: bool, window: Desktop) -> i32 {
    let (_lock, second) = match enter("desktop") {
        Entry::Go(lock) => (Some(lock), false),
        Entry::Done(code) => return code,
        Entry::Second => (None, true),
    };
    let bridge = if second {
        Bridge::new(config::app_root().to_path_buf(), String::new(), Shell { kind: "desktop", port: 0, diagnostic })
    } else {
        begin("desktop", 0, diagnostic)
    };
    let router = router::router(Shared::new(bridge.clone(), Via::Window));
    window(DesktopStart { bridge, router, second })
}

/// 窓の側から呼ぶ: 知らせの受け方を登録して、Python を起こす
pub fn start_python(bridge: &Arc<Bridge>, lost: impl Fn() + Send + Sync + 'static) {
    listen("desktop", bridge, lost);
    let starter = bridge.clone();
    thread::spawn(move || starter.start());
}

/// 窓の側から呼ぶ: 終わるときの片付け
pub fn close(bridge: &Bridge) -> i32 {
    // 標準入力を閉じて Python に終わってもらう。終わらなければ止める
    bridge.shutdown(Duration::from_secs(8));
    control::finish();
    control::exit_code()
}

// ------------------------------------------------------------------
// 停止・診断
// ------------------------------------------------------------------
fn stop(force: bool) -> (String, i32) {
    let before = control::seen();
    let runtime = config::runtime_dir();
    if before.state == "stopped" && ["field.lock", "material.lock"].iter().any(|n| runtime.join(n).is_file()) {
        // 入れ替える前の版(4.9.10 まで。Python がポートで待ち受ける)が残っているかもしれない。
        // 止め方はその版の決まり(process_manager.py)に任せる
        let args: &[&str] = if force { &["--all", "--force"] } else { &["--all"] };
        if let Some((text, code)) = python("process_manager.py", args, Duration::from_secs(40)) {
            let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("止めました").to_string();
            return (line, code);
        }
    }
    control::stop(force)
}

fn check() -> i32 {
    control::out_line(&format!("外枠: {} {}", config::display_name(), config::version()));
    control::out_line(&format!("本体: {}", config::app_root().display()));
    match python("start_app.py", &["--check"], Duration::from_secs(120)) {
        Some((text, code)) => {
            control::out_line(text.trim_end());
            code
        }
        None => {
            control::out_line("[エラー] Python が見つかりません(または起動できません)。");
            control::out_line("https://www.python.org/downloads/ から入れ、最初の画面で「Add python.exe to PATH」に必ずチェックを入れてください。");
            1
        }
    }
}

/// アプリの Python を1つ動かして、出力と終了コードを受け取る。Python が無ければ `None`
fn python(script: &str, args: &[&str], limit: Duration) -> Option<(String, i32)> {
    use std::io::Read;
    for (program, first) in bridge::python_candidates() {
        let mut command = Command::new(&program);
        command
            .args(first)
            .arg(config::app_root().join(script))
            .args(args)
            .current_dir(std::env::temp_dir())
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // 窓を出さない
        let Ok(mut child) = command.spawn() else { continue };
        let mut out = child.stdout.take()?;
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = out.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).replace('\r', "")
        });
        let end = Instant::now() + limit;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code().unwrap_or(1),
                _ if Instant::now() > end => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Some((format!("{script} が終わりません"), 1));
                }
                _ => thread::sleep(Duration::from_millis(50)),
            }
        };
        let text = reader.join().unwrap_or_default();
        if text.trim().is_empty() && code != 0 {
            continue; // Microsoft Store へ案内するだけの代役(何も言わずに終わる)
        }
        return Some((text, code));
    }
    None
}
