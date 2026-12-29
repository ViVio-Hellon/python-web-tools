//! 梱包資材総合ツールの exe(窓の側)。VER4.10.0 から入口はこの exe 1つ(連携契約 v1)
//!
//! ```text
//! PackagingTool.exe              窓(WebView) ──app://localhost/──▶ pt-core の振り分け ─▶ Python(bridge.py)
//! PackagingTool.exe --browser    ブラウザ版。127.0.0.1(OS が選んだポート)──▶ 同じ振り分け
//! PackagingTool.exe --status / --stop / --check   状態・停止・診断(窓を出さない)
//! ```
//!
//! ここが持つのは**窓まわりだけ**: 窓・終了の確認(× で訊く窓)・帳票の窓・社内サイトを既定の
//! ブラウザで開く。引数の読み方・起動と停止・連携契約の通知・Python との通り道・要求の振り分けは
//! `core/`(窓と関係なく試験できる)。
//!
//! 窓はポートを開かない。画面(WebView)は独自の宛先 `app://localhost/`(Windows では
//! `http://app.localhost/`)を読み、その要求をここで受けて振り分けへ渡す。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};
use tauri_plugin_opener::OpenerExt;

use pt_core::bridge::Bridge;
use pt_core::cli::{self, DesktopStart};
use pt_core::{config, control, logs, router};

/// 画面の宛先の名前。Python 側の `app_config.BRIDGE_HOSTS` と揃える
const SCHEME: &str = "app";
const TITLE: &str = "梱包資材総合ツール";

/// 画面の宛先の頭。Windows(WebView2)は `http://<名前>.localhost`、ほかは `<名前>://localhost`
fn origin() -> String {
    if cfg!(windows) {
        format!("http://{SCHEME}.localhost")
    } else {
        format!("{SCHEME}://localhost")
    }
}

fn app_url(path: &str) -> tauri::Url {
    format!("{}{}", origin(), path).parse().expect("app url")
}

fn is_app_url(url: &tauri::Url) -> bool {
    url.as_str().starts_with(&origin())
}

/// 窓の通し試験(msedgedriver)が環境変数で渡す WebView2 の指定を、窓にもそのまま渡す。
///
/// msedgedriver は `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`(リモートデバッグの口など)と
/// `WEBVIEW2_USER_DATA_FOLDER` を付けて exe を起こし、その置き場所に DevToolsActivePort が
/// できるのを待つ。Tauri は WebView2 の引数とデータの置き場所を自分で決めて渡すので、
/// GitHub Actions では「DevToolsActivePort file doesn't exist」で窓を開けなかった。
/// ふだんの起動ではこの環境変数は無いので、何も変わらない。
/// 帳票の窓も同じ指定にする(同じ置き場所の WebView2 は同じ引数でないと開けない)。
fn with_webview2_env<'a, R: tauri::Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    #[cfg(windows)]
    {
        let mut builder = builder;
        if let Ok(extra) = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
            if !extra.trim().is_empty() {
                // wry の既定(小さなメニュー・SmartScreen を出さない)も残す
                builder = builder.additional_browser_args(&format!(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {}",
                    extra.trim()
                ));
            }
        }
        if let Ok(dir) = std::env::var("WEBVIEW2_USER_DATA_FOLDER") {
            if !dir.trim().is_empty() {
                builder = builder.data_directory(std::path::PathBuf::from(dir.trim()));
            }
        }
        builder
    }
    #[cfg(not(windows))]
    builder
}

// ------------------------------------------------------------------
// 画面から呼ぶもの(`app/static/js/desktop.js`)
// ------------------------------------------------------------------
static WINDOWS: AtomicU64 = AtomicU64::new(1);

/// 帳票などを別の窓で開く。`url` はアプリの中の経路(`/report/plan` など)だけ受ける。
#[tauri::command]
async fn open_window(app: AppHandle, url: String, title: Option<String>) -> Result<(), String> {
    if !url.starts_with('/') || url.starts_with("//") {
        return Err("アプリの中の経路だけ開けます".into());
    }
    let title = title.unwrap_or_else(|| TITLE.to_string());
    let build = |app: &AppHandle| {
        let label = format!("report-{}", WINDOWS.fetch_add(1, Ordering::SeqCst));
        with_webview2_env(WebviewWindowBuilder::new(app, label, WebviewUrl::External(app_url(&url))))
            .title(&title)
            .inner_size(1100.0, 900.0)
            .disable_drag_drop_handler()
            .build()
            .map(|_| ())
    };
    // 別の窓を閉じた直後は WebView2 の後片付けと重なって作れないことがある(Windows の CI)。
    // 少し待って1度だけやり直す
    build(&app).or_else(|first| {
        logs::info(&format!("窓を開けませんでした(やり直します): {first}"));
        std::thread::sleep(std::time::Duration::from_millis(400));
        build(&app)
    })
    .map_err(|e| format!("窓を開けませんでした: {e}"))
}

/// その窓を閉じる(帳票の「閉じる」)。いちばん大きい窓なら、ふだんの閉じ方(確認つき)を通る
#[tauri::command]
fn close_window(window: WebviewWindow) {
    let _ = window.close();
}

/// 社内サイトなど、アプリの外のページを既定のブラウザで開く
#[tauri::command]
fn open_external(app: AppHandle, url: String) -> Result<(), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("http(s) のアドレスだけ開けます".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------
// 終わり方
// ------------------------------------------------------------------
/// 終わり方を確かめている最中か(VER4.8.126)。確かめの窓を出しているあいだに、もう一度「閉じて」が
/// 来ても(× を続けて押した・stop.bat やランチャーが1分ごとに止め直す)、窓を重ねて出さない
static CONFIRMING: AtomicBool = AtomicBool::new(false);

/// いちばん大きい窓の × を押した。**画面の「終了」と同じ確認を通る**
/// (保存していない配置図・実行中の取り込みがあれば訊く)。
fn confirm_close(app: AppHandle, bridge: Arc<Bridge>) {
    if CONFIRMING.swap(true, Ordering::SeqCst) {
        // もう確かめている。いま出ている窓を前に出すだけ
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        return;
    }
    thread::spawn(move || {
        let json = bridge.with_token(vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Host".to_string(), "app.localhost".to_string()),
        ]);
        let ask = bridge.call("POST", "/api/shutdown", "", json.clone(), b"{}");
        match ask {
            Ok(reply) if reply.status == 409 => {
                let message = serde_json::from_slice::<serde_json::Value>(&reply.body)
                    .ok()
                    .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_string))
                    .unwrap_or_else(|| "実行中の処理があります。終了しますか?".into());
                let answer = app
                    .dialog()
                    .message(message)
                    .title(TITLE)
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom(QUIT_YES.into(), QUIT_NO.into()))
                    .blocking_show_with_result();
                if chose_quit(&answer) {
                    let _ = bridge.call("POST", "/api/shutdown", "", json, br#"{"force": true}"#);
                    exit_soon(app);
                } else {
                    // 「やめる」。次の「閉じて」でまた確かめる
                    CONFIRMING.store(false, Ordering::SeqCst);
                }
            }
            // 200: Python が「終わってよい」を知らせてくる。来なくても少し待って終える
            // それ以外(Python が居ない等): そのまま終える
            _ => exit_soon(app),
        }
    });
}

/// × の確かめの窓のボタン。
const QUIT_YES: &str = "終了する";
const QUIT_NO: &str = "やめる";

/// × の確かめの窓で「終了する」を押したか。**はっきり「終了する」のときだけ真。**
///
/// 窓の答えの読み方は部品(tauri-plugin-dialog)まかせにしない ── 窓が出せなかった・
/// 窓の × で閉じた・知らない答え は、どれも「やめる」(終わらない)。確かめが黙って
/// 「はい」になると、保存していない配置図や途中の取り込みが消える。
fn chose_quit(answer: &MessageDialogResult) -> bool {
    match answer {
        MessageDialogResult::Custom(label) => label == QUIT_YES,
        // ボタンの名前を出せない環境(Windows の古い窓など)では OK / キャンセルで返る
        MessageDialogResult::Ok => true,
        _ => false,
    }
}

fn exit_soon(_app: AppHandle) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(1500));
        control::request_exit(0);
    });
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(cli::run(&args, Some(run_window)));
}

/// 窓を出して、閉じるまで動かす。終了コードを返す
fn run_window(start: DesktopStart) -> i32 {
    let DesktopStart { bridge, router: routes, second } = start;
    let for_setup = bridge.clone();
    let for_close: Arc<Bridge> = bridge.clone();

    let mut builder = tauri::Builder::default();
    // 2つ目を開こうとしたら、開いている窓を前に出すだけ。
    // 試し・試験の置き場所で動かすときは使わない(ふだんの窓と名前が同じなので、そちらが前に出てしまう)
    if !config::separate_place() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .register_asynchronous_uri_scheme_protocol(SCHEME, move |_ctx, request, responder| {
            let routes = routes.clone();
            // 要求ごとに並んで答える(画面は見張り・心拍・操作を同時に出す)
            tauri::async_runtime::spawn(async move { responder.respond(router::answer(routes, request).await) });
        })
        .invoke_handler(tauri::generate_handler![open_window, close_window, open_external])
        .on_window_event(move |window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    confirm_close(window.app_handle().clone(), for_close.clone());
                }
            }
        })
        .setup(move |app| {
            if second {
                // 前に出すのは single-instance の仕事(ふつうはここまで来ない)。使えない環境でも2つ目は開かない
                app.handle().exit(0);
                return Ok(());
            }
            let handle = app.handle().clone();
            control::set_exit_hook(move |code| handle.exit(code));

            // 窓を先に出す(「起動しています」)。Python は別のスレッドで起こす
            with_webview2_env(WebviewWindowBuilder::new(app, "main", WebviewUrl::External(app_url("/"))))
                .title(TITLE)
                .inner_size(1440.0, 900.0)
                .min_inner_size(1024.0, 680.0)
                .center()
                // 「表を持ってくる」のドラッグ&ドロップを画面(HTML)で受けるため、
                // Tauri がファイルの落下を横取りしないようにする
                .disable_drag_drop_handler()
                // アプリの外のページは窓の中で開かない(既定のブラウザへ)
                .on_navigation(is_app_url)
                .build()?;
            let handle = app.handle().clone();
            cli::start_python(&for_setup, move || {
                // 理由の画面を出す(読み直すと、振り分けが失敗の画面を返す)
                if let Some(window) = handle.get_webview_window("main") {
                    let _ = window.eval("location.reload()");
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(e) => {
            let why = format!("窓を作れませんでした: {e}");
            control::emit_error("desktop", "internal", &why);
            pt_core::process::notice(&why);
            control::finish();
            return 1;
        }
    };
    app.run_return(move |_app, event| {
        if let RunEvent::Exit = event {
            if !second {
                cli::close(&bridge);
            }
        }
    });
    control::exit_code()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 画面の宛先はosで決まる() {
        let url = app_url("/report/plan?t=x");
        assert!(is_app_url(&url));
        assert!(url.as_str().ends_with("/report/plan?t=x"));
        assert!(!is_app_url(&"http://nlmfangysysv:9084/".parse().unwrap()));
    }

    #[test]
    fn 終了の確かめは終了するを押したときだけ終わる() {
        assert!(chose_quit(&MessageDialogResult::Custom(QUIT_YES.into())));
        assert!(chose_quit(&MessageDialogResult::Ok));
        // やめる・窓の × で閉じた・知らない答え は、どれも終わらない
        assert!(!chose_quit(&MessageDialogResult::Custom(QUIT_NO.into())));
        assert!(!chose_quit(&MessageDialogResult::Cancel));
        assert!(!chose_quit(&MessageDialogResult::No));
        assert!(!chose_quit(&MessageDialogResult::Custom("".into())));
        assert!(!chose_quit(&MessageDialogResult::Custom("OK".into())));
    }
}
