//! Python(`bridge.py`)を子として起動し、標準入出力で要求を渡す。
//!
//! やりとりの形は `bridge.py` の説明と同じ:
//!
//! ```text
//! 要求  {"id": 7, "method": "POST", "path": "/api/x", "query": "", "headers": [[k, v]], "len": 12}\n<本文>
//! 応答  {"id": 7, "status": 200, "headers": [[k, v]], "len": 345}\n<本文>
//! 知らせ {"event": "started" | "static" | "stage" | "ready" | "state" | "failed" | "existing" | "quit" | "fatal", ...}\n
//! ```
//!
//! **Python はポートを開かない**(窓もブラウザ版も同じ)。画面からの要求は外枠が受けて
//! (窓は独自の宛先 `app://`、ブラウザ版は Axum)、ここから Python へ渡す。

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use pt_app::frame::App;

use serde_json::{json, Value};

/// 標準エラーの末尾を何行覚えておくか(起動に失敗したとき画面に出す)
const STDERR_LINES: usize = 60;

/// 1件の本文の上限(`bridge.py` の `MAX_BODY` と同じ値)。「表を持ってくる」の Access ファイルが数十MBになる
pub const MAX_BODY: usize = 512 * 1024 * 1024;
/// 上限を超えたときの言い分(`bridge.py` の `TOO_LARGE_MESSAGE` と同じ文)
pub const TOO_LARGE_MESSAGE: &str =
    "512MB を超えるファイルは、落として渡せません。「参照」でファイルの場所を選んでください";

/// 1件の応答を待つ上限。取り込みなどの長い処理は背景で走るので、
/// 1件がこれほど掛かることは無い。止まったまま待たせきりにしないための上限
const REPLY_TIMEOUT: Duration = Duration::from_secs(600);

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
    pub log_dir: String,
    /// 連携契約の error の code(`internal` / `config_error` / `data_unavailable` ほか)
    pub code: String,
}

/// Python からの知らせ・Python の生き死に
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
    /// 1.2.83 以前のブラウザ版が動いていて、止められない(url, pid)
    Existing(String, u32),
    /// 「終了してよい」と言われた
    Quit,
    /// 包装仕様書を裏で取り始めてほしい(業9 を Rust で答えるとき。Python のロット検索から)
    SpecPrefetch(String),
    /// Python の残りの処理からの頼み(番号, 何を, 中身)。答えは `answer` で返す
    Ask(u64, String, Value),
    /// 言われもせずに居なくなった
    Lost,
}

/// Python に渡す、外枠の種類と身元
#[derive(Clone, Debug)]
pub struct Shell {
    /// desktop / browser
    pub kind: &'static str,
    /// ブラウザ版の待ち受けポート(窓は 0)
    pub port: u16,
    /// 細かいログまで残す(`--diagnostic`)
    pub diagnostic: bool,
}

/// 静的ファイルの経路の頭と、そのフォルダ(Python が `static` の知らせで教える)
pub type StaticMap = Vec<(String, PathBuf)>;

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// まだ Python を起動していない / 起動待ち
    Starting,
    /// 要求を受け付けている
    Started,
    /// 終わった(終了してよいと言われた・落ちた)
    Ended,
}

struct State {
    phase: Phase,
    failure: Option<Failure>,
    /// どの Python で動いているか(画面の診断用)
    python: String,
}

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Reply>>>>;

pub struct Bridge {
    root: PathBuf,
    token: String,
    state: Mutex<State>,
    changed: Condvar,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    pending: Pending,
    next_id: AtomicU64,
    stderr: Arc<Mutex<VecDeque<String>>>,
    on_event: Mutex<Option<Arc<dyn Fn(Event) + Send + Sync>>>,
    shell: Shell,
    /// 終わり始めた(候補を変えて起こし直さない)
    closing: AtomicBool,
    statics: Mutex<StaticMap>,
    /// この exe の中で動いている業務の処理(Python を起こさないとき。`native.rs`)
    app: OnceLock<Arc<App>>,
}

impl Bridge {
    pub fn new(root: PathBuf, token: String, shell: Shell) -> Arc<Self> {
        Arc::new(Self {
            root,
            token,
            state: Mutex::new(State {
                phase: Phase::Starting,
                failure: None,
                python: String::new(),
            }),
            changed: Condvar::new(),
            stdin: Mutex::new(None),
            child: Mutex::new(None),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            stderr: Arc::new(Mutex::new(VecDeque::new())),
            on_event: Mutex::new(None),
            shell,
            closing: AtomicBool::new(false),
            statics: Mutex::new(Vec::new()),
            app: OnceLock::new(),
        })
    }

    /// 業務の処理を受け持つものが決まった。ここから要求に答える
    pub(crate) fn serve(&self, app: Arc<App>) {
        *self.statics.lock().unwrap() = self.root.join("app").join("static").canonicalize().map(|p| vec![("/static/".to_string(), p)]).unwrap_or_default();
        let _ = self.app.set(app);
        self.set_phase(Phase::Started, None);
    }

    /// Python を起こさずに動いているか
    pub fn native(&self) -> bool {
        self.app.get().is_some()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Python からの知らせを受けるもの。`start` の前に登録する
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

    pub fn python(&self) -> String {
        self.state.lock().unwrap().python.clone()
    }

    /// 静的ファイルの置き場所(まだ教わっていなければ空 = Python に任せる)
    pub fn statics(&self) -> StaticMap {
        self.statics.lock().unwrap().clone()
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lock().unwrap().iter().cloned().collect()
    }

    /// 受け付けが始まるか、終わるまで待つ。始まっていれば `true`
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
        // 一度失敗の理由が入ったら、あとの「終わった」で消さない
        if failure.is_some() || state.failure.is_none() {
            if failure.is_some() {
                state.failure = failure;
            }
        }
        state.phase = phase;
        self.changed.notify_all();
    }

    /// Python を探して起動する。**見つかるまで候補を順に試す。**
    ///
    /// Windows には「Python が入っていないのに `python.exe` がある」状態がある
    /// (Microsoft Store へ案内するだけの代役)。それは何も話さずにすぐ終わるので、
    /// 1行も返さずに終わった候補は「使えない」として次へ進む。
    pub fn start(self: &Arc<Self>) {
        if crate::switch::native() {
            return crate::native::start(self, &self.shell);
        }
        let script = self.root.join("bridge.py");
        if !script.is_file() {
            self.fail(Failure {
                    code: "config_error".into(),
                    message: format!("bridge.py が見つかりません: {}", script.display()),
                    hint: "PackagingTool.exe は、アプリ一式が入ったフォルダの中に置いてください\
                           (ショートカットを作るのは大丈夫です)。"
                        .into(),
                    log_dir: String::new(),
            });
            return;
        }
        let mut tried = Vec::new();
        for (program, args) in python_candidates() {
            tried.push(program.clone());
            match self.spawn(&program, &args, &script) {
                Ok(()) => {}
                Err(_) => continue, // 見つからない
            }
            // 1行目(started / fatal)か、何も言わずに終わるのを待つ
            let mut state = self.state.lock().unwrap();
            while state.phase == Phase::Starting {
                state = self.changed.wait(state).unwrap();
            }
            let spoke = state.phase == Phase::Started || state.failure.is_some();
            drop(state);
            if spoke || self.closing.load(Ordering::SeqCst) {
                return;
            }
            // 何も言わずに終わった。次の候補へ
            let mut state = self.state.lock().unwrap();
            state.phase = Phase::Starting;
        }
        self.fail(Failure {
                code: "config_error".into(),
                message: "Python が見つかりません(または起動できません)".into(),
                hint: format!(
                    "https://www.python.org/downloads/ から Python 3.9 以上を入れてください。\
                     インストーラの最初の画面で「Add python.exe to PATH」に必ずチェックを入れます。\n\
                     入れたあと、コマンドプロンプトでこのフォルダへ移り、次を1度だけ実行してください:\n\
                     python -m pip install -r requirements.txt\n\n試したもの: {}",
                    tried.join(" / ")
                ),
                log_dir: String::new(),
        });
    }

    fn spawn(self: &Arc<Self>, program: &str, args: &[String], script: &Path) -> std::io::Result<()> {
        // 動かし方は 4.9.10 までの窓と同じ(UTF-8 モード・カレントはアプリの置き場所)
        let mut command = Command::new(program);
        command
            .args(args)
            .arg("-X")
            .arg("utf8")
            .arg(script)
            .current_dir(&self.root)
            .env("PACKAGING_TOOL_TOKEN", &self.token)
            .env("PACKAGING_TOOL_KIND", self.shell.kind)
            // 画面・確認(/api/health)に出す番号は外枠のもの(止める・見張る相手は外枠)。
            // Python の親は py.exe のこともあるので、親の番号ではなくこれを使う
            .env("PACKAGING_TOOL_EXE_PID", std::process::id().to_string())
            .env("PACKAGING_TOOL_SHELL_PORT", self.shell.port.to_string())
            .env("PACKAGING_TOOL_DIAGNOSTIC", if self.shell.diagnostic { "1" } else { "" })
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // コンソールの窓を出さない
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        crate::process::tie_to_me(&child);
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        *self.stdin.lock().unwrap() = child.stdin.take();
        *self.child.lock().unwrap() = Some(child);
        self.state.lock().unwrap().python = program.to_string();

        // 標準エラー: 末尾だけ覚える(Python のログもここに出る)
        let tail = self.stderr.clone();
        thread::Builder::new()
            .name("python-stderr".into())
            .spawn(move || {
                // 読めない字(UTF-8 でない行)が混じっても読み続ける(`lines()` はそこで止まる)
                let mut reader = BufReader::new(stderr);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let line = String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string();
                    let mut tail = tail.lock().unwrap();
                    if tail.len() >= STDERR_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            })?;

        // 標準出力: 応答と知らせを読む
        let me = self.clone();
        thread::Builder::new()
            .name("python-stdout".into())
            .spawn(move || me.read_loop(stdout))?;
        Ok(())
    }

    fn read_loop(self: Arc<Self>, stdout: impl Read) {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut was_started = false;
        let mut said_quit = false;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let head: Value = match serde_json::from_str(line.trim_end()) {
                Ok(v) => v,
                Err(_) => continue, // 形の崩れた行は飛ばす(本来は来ない)
            };
            let len = head.get("len").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut body = vec![0u8; len];
            if len > 0 && reader.read_exact(&mut body).is_err() {
                break;
            }
            if let Some(event) = head.get("event").and_then(Value::as_str) {
                was_started |= event == "started";
                said_quit |= event == "quit";
                self.on_event(event, &head);
                continue;
            }
            let id = head.get("id").and_then(Value::as_u64).unwrap_or(0);
            let reply = Reply {
                status: head.get("status").and_then(Value::as_u64).unwrap_or(500) as u16,
                headers: head
                    .get("headers")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|pair| {
                                let pair = pair.as_array()?;
                                Some((pair.first()?.as_str()?.to_string(), pair.get(1)?.as_str()?.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                body,
            };
            if let Some(sender) = self.pending.lock().unwrap().remove(&id) {
                let _ = sender.send(reply);
            }
        }
        // 終わった。待っている要求には「答えられない」を返す(送り手を捨てる)
        self.pending.lock().unwrap().clear();
        self.set_phase(Phase::Ended, None);
        if was_started && !said_quit {
            self.tell(Event::Lost);
        }
    }

    fn on_event(&self, event: &str, head: &Value) {
        match event {
            "started" => self.set_phase(Phase::Started, None),
            "static" => {
                // 経路の頭とフォルダ。フォルダは実在するものだけ(正しい形に直して持つ)
                let map: StaticMap = head
                    .get("static")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|pair| {
                                let pair = pair.as_array()?;
                                let prefix = pair.first()?.as_str()?.to_string();
                                let folder = PathBuf::from(pair.get(1)?.as_str()?).canonicalize().ok()?;
                                (prefix.starts_with('/') && prefix.ends_with('/')).then_some((prefix, folder))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                *self.statics.lock().unwrap() = map;
            }
            "fatal" | "failed" => {
                let text = |key: &str| head.get(key).and_then(Value::as_str).unwrap_or("").to_string();
                let code = Some(text("code")).filter(|c| !c.is_empty()).unwrap_or_else(|| "internal".into());
                let failure = Failure { message: text("message"), hint: text("hint"), log_dir: text("log_dir"), code };
                if event == "fatal" {
                    self.fail(failure); // もう答えない
                } else {
                    self.tell(Event::Failed(failure)); // 理由の画面は Python が出し続ける
                }
            }
            "stage" => self.tell(Event::Stage(head["text"].as_str().unwrap_or("").to_string())),
            "ready" => self.tell(Event::Ready),
            "ask" => self.tell(Event::Ask(head["ask"].as_u64().unwrap_or(0), head["what"].as_str().unwrap_or("").to_string(), head["body"].clone())),
            "spec_prefetch" => self.tell(Event::SpecPrefetch(head["no"].as_str().unwrap_or("").to_string())),
            "state" => self.tell(Event::Left(
                head["left"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default(),
                head["admin_stop"].as_bool().unwrap_or(false),
            )),
            "existing" => {
                // このあと Python は終わる。候補を変えて起こし直さない
                self.set_phase(
                    Phase::Ended,
                    Some(Failure {
                        code: "already_running_other_mode".into(),
                        message: "前の版のブラウザ版が動いています".into(),
                        hint: String::new(),
                        log_dir: String::new(),
                    }),
                );
                self.tell(Event::Existing(
                    head["url"].as_str().unwrap_or("").to_string(),
                    head["pid"].as_u64().unwrap_or(0) as u32,
                ));
            }
            "quit" => self.tell(Event::Quit),
            _ => {}
        }
    }

    /// 合言葉(外枠が Python へ渡す要求に付ける)
    pub fn token(&self) -> &str {
        &self.token
    }

    /// 外枠自身が Python に頼む(画面からではない)。合言葉を付け、待つ上限を決める
    pub fn ask(&self, path: &str, body: &Value, limit: Duration) -> Result<Value, String> {
        let host = if self.shell.port == 0 { "app.localhost".to_string() } else { format!("127.0.0.1:{}", self.shell.port) };
        let headers = vec![("Content-Type".to_string(), "application/json".to_string()), ("Host".to_string(), host)];
        let (headers, body) = (self.with_token(headers), body.to_string().into_bytes());
        let reply = match self.app.get() {
            Some(app) => crate::native::call_within(app, "POST", path, headers, &body, limit).ok_or("応答がありません")?,
            None => self.call_within("POST", path, "", headers, &body, limit)?,
        };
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

    /// 要求を1件渡して、応答を待つ。
    pub fn call(&self, method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: &[u8]) -> Result<Reply, String> {
        if let Some(app) = self.app.get().filter(|_| self.phase() == Phase::Started) {
            return Ok(crate::native::call(app, method, path, query, headers, body));
        }
        self.call_within(method, path, query, headers, body, REPLY_TIMEOUT)
    }

    fn call_within(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: Vec<(String, String)>,
        body: &[u8],
        limit: Duration,
    ) -> Result<Reply, String> {
        if self.phase() != Phase::Started {
            return Err("Python が動いていません".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let head = json!({
            "id": id,
            "method": method,
            "path": path,
            "query": query,
            "headers": headers.iter().map(|(k, v)| vec![k.clone(), v.clone()]).collect::<Vec<_>>(),
            "len": body.len(),
        });
        let (sender, receiver) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, sender);
        {
            let mut stdin = self.stdin.lock().unwrap();
            let Some(pipe) = stdin.as_mut() else {
                self.pending.lock().unwrap().remove(&id);
                return Err("Python への通り道が閉じています".into());
            };
            let mut frame = serde_json::to_vec(&head).map_err(|e| e.to_string())?;
            frame.push(b'\n');
            frame.extend_from_slice(body);
            if let Err(e) = pipe.write_all(&frame).and_then(|_| pipe.flush()) {
                self.pending.lock().unwrap().remove(&id);
                return Err(format!("Python へ渡せませんでした: {e}"));
            }
        }
        receiver.recv_timeout(limit).map_err(|_| {
            self.pending.lock().unwrap().remove(&id);
            "Python から応答がありません".to_string()
        })
    }

    /// Python の頼み(`Event::Ask`)に答える
    pub fn answer(&self, number: u64, body: &Value) {
        self.frame("answer", number, body);
    }

    /// 頼まれた仕事の途中の知らせ
    pub fn tell_progress(&self, number: u64, body: &Value) {
        self.frame("tell", number, body);
    }

    fn frame(&self, kind: &str, number: u64, body: &Value) {
        let body = body.to_string().into_bytes();
        let mut frame = format!("{{\"{kind}\": {number}, \"len\": {}}}\n", body.len()).into_bytes();
        frame.extend_from_slice(&body);
        if let Some(pipe) = self.stdin.lock().unwrap().as_mut() {
            let _ = pipe.write_all(&frame).and_then(|_| pipe.flush());
        }
    }

    /// 終える。標準入力を閉じて Python に終わってもらい、終わらなければ止める。
    pub fn shutdown(&self, grace: Duration) {
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(app) = self.app.get() {
            return pt_app::boot::close(app, grace);
        }
        self.stdin.lock().unwrap().take(); // 閉じる = 「もう要求は来ない」
        let mut child = self.child.lock().unwrap();
        if let Some(child) = child.as_mut() {
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// 試す Python の順番。`PACKAGING_TOOL_PYTHON` があればそれだけを使う。
pub fn python_candidates() -> Vec<(String, Vec<String>)> {
    if let Ok(path) = std::env::var("PACKAGING_TOOL_PYTHON") {
        if !path.trim().is_empty() {
            return vec![(path, vec![])];
        }
    }
    if cfg!(windows) {
        // python.exe → py ランチャ(PATH に入れ忘れても py は入っていることが多い)
        vec![("python.exe".into(), vec![]), ("py.exe".into(), vec!["-3".into()])]
    } else {
        vec![("python3".into(), vec![]), ("python".into(), vec![])]
    }
}

/// 起動ごとの合言葉。ほかのプロセスから Python へ要求は届かないが
/// (標準入出力は親子だけのもの)、アプリ側の確認はそのまま生かす。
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

    #[test]
    fn 環境変数があればそのpythonだけを使う() {
        std::env::set_var("PACKAGING_TOOL_PYTHON", "/opt/py/bin/python3");
        assert_eq!(python_candidates(), vec![("/opt/py/bin/python3".to_string(), vec![])]);
        std::env::remove_var("PACKAGING_TOOL_PYTHON");
    }
}
