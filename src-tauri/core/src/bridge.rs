//! 業務の処理(`pt_app`)への通り道。窓もブラウザ版も、要求はここを通る。
//!
//! 起動(`native.rs`)が終わるまでは「準備中」、始められなければ理由を持つ。ポートは業務の処理の側では開かない。
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pt_app::frame::App;
use serde_json::Value;

/// 1件の本文の上限。「表を持ってくる」の Access ファイルが数十MBになる
pub const MAX_BODY: usize = 512 * 1024 * 1024;
/// 上限を超えたときの言い分
pub const TOO_LARGE_MESSAGE: &str =
    "512MB を超えるファイルは、落として渡せません。「参照」でファイルの場所を選んでください";

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// 起動できなかった理由。画面にそのまま出す
#[derive(Clone, Debug)]
pub struct Failure {
    pub message: String,
    pub hint: String,
    /// 連携契約の error の code(`internal` / `config_error` / `data_unavailable` ほか)
    pub code: String,
}

/// 業務の処理からの知らせ
#[derive(Clone, Debug)]
pub enum Event {
    /// 準備の何をしているか
    Stage(String),
    /// 業務画面を開ける
    Ready,
    /// 残っているもの(処理中・保存していない入力)と、管理者以外停止モードか
    Left(Vec<String>, bool),
    /// 起動できなかった
    Failed(Failure),
    /// 4.9.10 以前のブラウザ版が動いていて、止められない(url, pid)
    Existing(String, u32),
    /// 「終了してよい」と言われた
    Quit,
}

/// 外枠の種類と身元
#[derive(Clone, Debug)]
pub struct Shell {
    /// desktop / browser
    pub kind: &'static str,
    /// ブラウザ版の待ち受けポート(窓は 0)
    pub port: u16,
}

/// 静的ファイルの経路の頭と、そのフォルダ
pub type StaticMap = Vec<(String, PathBuf)>;

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// 起動待ち
    Starting,
    /// 要求を受け付けている
    Started,
    /// 始められなかった
    Ended,
}

struct State {
    phase: Phase,
    failure: Option<Failure>,
}

type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Bridge {
    root: PathBuf,
    token: String,
    state: Mutex<State>,
    changed: Condvar,
    on_event: Mutex<Option<OnEvent>>,
    shell: Shell,
    /// 終わり始めた
    closing: AtomicBool,
    statics: OnceLock<StaticMap>,
    app: OnceLock<Arc<App>>,
}

impl Bridge {
    pub fn new(root: PathBuf, token: String, shell: Shell) -> Arc<Self> {
        Arc::new(Self {
            root,
            token,
            state: Mutex::new(State { phase: Phase::Starting, failure: None }),
            changed: Condvar::new(),
            on_event: Mutex::new(None),
            shell,
            closing: AtomicBool::new(false),
            statics: OnceLock::new(),
            app: OnceLock::new(),
        })
    }

    /// 業務の処理を受け持つものが決まった。ここから要求に答える
    pub(crate) fn serve(&self, app: Arc<App>) {
        let _ = self.statics.set(self.root.join("app").join("static").canonicalize().map(|p| vec![("/static/".to_string(), p)]).unwrap_or_default());
        let _ = self.app.set(app);
        self.set_phase(Phase::Started, None);
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 知らせを受けるもの。`start` の前に登録する
    pub fn set_on_event(&self, f: impl Fn(Event) + Send + Sync + 'static) {
        *self.on_event.lock().unwrap() = Some(Arc::new(f));
    }

    pub(crate) fn tell(&self, event: Event) {
        // 錠を離してから呼ぶ(呼んだ先が長くかかっても、ほかを待たせない)
        let f = self.on_event.lock().unwrap().clone();
        if let Some(f) = f {
            f(event);
        }
    }

    pub(crate) fn fail(&self, failure: Failure) {
        self.set_phase(Phase::Ended, Some(failure.clone()));
        self.tell(Event::Failed(failure));
    }

    pub fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase.clone()
    }

    pub fn failure(&self) -> Option<Failure> {
        self.state.lock().unwrap().failure.clone()
    }

    /// 静的ファイルの置き場所(まだ決まっていなければ空)
    pub fn statics(&self) -> &[(String, PathBuf)] {
        self.statics.get().map_or(&[], Vec::as_slice)
    }

    /// 受け付けが始まるか、始められないと分かるまで待つ。始まっていれば `true`
    pub fn wait_started(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut state = self.state.lock().unwrap();
        while state.phase == Phase::Starting {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self.changed.wait_timeout(state, deadline - now).unwrap().0;
        }
        state.phase == Phase::Started
    }

    pub(crate) fn set_phase(&self, phase: Phase, failure: Option<Failure>) {
        let mut state = self.state.lock().unwrap();
        if failure.is_some() {
            state.failure = failure;
        }
        state.phase = phase;
        self.changed.notify_all();
    }

    /// 起こす(呼ぶ側のスレッドで、画面を開けるようになるまで)
    pub fn start(self: &Arc<Self>) {
        crate::native::start(self, &self.shell);
    }

    /// 合言葉(外枠が業務の処理へ渡す要求に付ける)
    pub fn token(&self) -> &str {
        &self.token
    }

    /// 外枠自身が頼む(画面からではない)。合言葉を付け、待つ上限を決める
    pub fn ask(&self, path: &str, body: &Value, limit: Duration) -> Result<Value, String> {
        let app = self.app.get().ok_or("まだ始まっていません")?;
        let host = if self.shell.port == 0 { "app.localhost".to_string() } else { format!("127.0.0.1:{}", self.shell.port) };
        let headers = self.with_token(vec![("Content-Type".to_string(), "application/json".to_string()), ("Host".to_string(), host)]);
        let reply = crate::native::call_within(app, "POST", path, headers, body.to_string().as_bytes(), limit).ok_or("応答がありません")?;
        match serde_json::from_slice::<Value>(&reply.body) {
            Ok(v) if reply.status == 200 => Ok(v),
            _ => Err(format!("HTTP {}", reply.status)),
        }
    }

    /// 合言葉を付ける。窓の要求と、入口の確かめ(Host・Origin・Sec-Fetch-Site)を通ったブラウザ版の要求に付ける
    /// (照合報告 3 の決め。ブラウザ版の URL に `?t=` を載せない)
    pub fn with_token(&self, mut headers: Vec<(String, String)>) -> Vec<(String, String)> {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-tool-token"));
        headers.push(("X-Tool-Token".into(), self.token.clone()));
        headers
    }

    /// 要求を1件渡して、答えを受け取る
    pub fn call(&self, method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: &[u8]) -> Result<Reply, String> {
        let app = self.app.get().ok_or("まだ始まっていません")?;
        Ok(crate::native::call(app, method, path, query, headers, body))
    }

    /// 終える。後始末は `grace` まで
    pub fn shutdown(&self, grace: Duration) {
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(app) = self.app.get() {
            pt_app::boot::close(app, grace);
        }
    }
}

/// 起動ごとの合言葉
pub fn new_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut text = String::new();
    for _ in 0..4 {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(Instant::now().elapsed().as_nanos());
        h.write_u32(std::process::id());
        text.push_str(&format!("{:016x}", h.finish()));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 合言葉は毎回違い十分に長い() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }
}
