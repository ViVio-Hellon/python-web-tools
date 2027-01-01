//! 業務の処理を、この exe の中だけで動かす(Python を起こさない)。docs/Rust移行台帳.md の「画面」の区切り。
//!
//! 外枠から見た形(起動・要求・知らせ・終わり方)は Python を起こすときと同じにして、`bridge.rs` の裏で替わる。
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use pt_app::boot::{self, Say, Start};
use pt_app::frame::App;
use pt_app::web::{unquote, Req};

use crate::bridge::{Bridge, Event, Failure, Phase, Reply, Shell};
use crate::{config, legacy};

pub fn start_of(token: &str, shell: &Shell) -> Start {
    Start {
        kind: shell.kind, port: shell.port, token: token.into(), root: config::app_root().into(), local: config::local_root(), conf: config::conf().clone(), app_id: config::app_id(), version: config::version(), display_name: config::display_name(),
        pythons: crate::bridge::python_candidates().into_iter().map(|(p, a)| std::iter::once(p).chain(a).collect()).collect(), fetcher: Some(crate::router::spec_fetcher()),
    }
}
fn failure(code: &str, message: String, hint: String) -> Failure {
    Failure { code: code.into(), message, hint, log_dir: String::new() }
}

/// 起こす(呼ぶ側のスレッドで、画面を開けるようになるまで)
pub fn start(bridge: &Arc<Bridge>, shell: &Shell) {
    if let Some((url, pid)) = legacy::join_or_replace() {
        bridge.set_phase(Phase::Ended, Some(failure("already_running_other_mode", "前の版のブラウザ版が動いています".into(), String::new())));
        return bridge.tell(Event::Existing(url, pid));
    }
    let app = match catch_unwind(AssertUnwindSafe(|| boot::open(&start_of(bridge.token(), shell)))) {
        Ok(Ok(app)) => app,
        Ok(Err((why, hint))) => return bridge.fail(failure("config_error", why, hint)),
        Err(_) => return bridge.fail(failure("internal", "起動中に思わぬエラーが起きました".into(), "ログを確認してください。".into())),
    };
    bridge.serve(app.clone());
    let to = Arc::downgrade(bridge);
    let tell: boot::Tell = Arc::new(move |say| {
        if let Some(b) = to.upgrade() {
            b.tell(match say {
                Say::Stage(t) => Event::Stage(t),
                Say::Ready => Event::Ready,
                Say::Left(v, admin) => Event::Left(v, admin),
                Say::Failed(code, why, hint) => Event::Failed(failure(code, why, hint)),
                Say::Quit => Event::Quit,
            })
        }
    });
    if catch_unwind(AssertUnwindSafe(|| boot::run(&app, shell.kind, tell))).is_err() {
        bridge.tell(Event::Failed(failure("internal", "初期化に失敗しました".into(), "ログを確認してください。".into())));
    }
}

pub fn call(app: &App, method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: &[u8]) -> Reply {
    let r = app.handle(&Req { method: method.into(), path: unquote(path, false), query: query.into(), headers, body: body.to_vec() });
    Reply { status: r.status, headers: r.headers, body: r.body }
}

/// 上限つきで待つ(外枠自身の頼み)
pub fn call_within(app: &Arc<App>, method: &str, path: &str, headers: Vec<(String, String)>, body: &[u8], limit: Duration) -> Option<Reply> {
    let (app, method, path, body) = (app.clone(), method.to_string(), path.to_string(), body.to_vec());
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(call(&app, &method, &path, "", headers, &body));
    });
    wait.recv_timeout(limit).ok()
}
