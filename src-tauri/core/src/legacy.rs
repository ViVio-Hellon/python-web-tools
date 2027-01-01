//! 4.9.10 以前の版(Python がポートで待ち受ける。`runtime\field.lock`・`material.lock`)が残っているときの扱い。
//! 動いていれば終わらせて立て直す。処理中で止められないときは、そちらを使う(元: `launch_guard.py`・`process_manager.py`)
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::{config, logs, process};

const MODES: [&str; 2] = ["field", "material"];
/// 書いた本人かを起動時刻で比べるときの許し幅(秒)
const TOLERANCE: f64 = 2.0;
/// 「終わります」と答えた前の版が消えるまで待つ上限。前の版は、つながったままの画面があると片付けに10秒かかる
/// (4.9.10 の `server.py` 3秒 + `start_app.py` 6秒 + α)。遅い PC の分を足す
const LEAVING: Duration = Duration::from_secs(25);

struct Lock {
    path: PathBuf,
    v: Value,
}
enum Asked {
    Stopping,
    /// 処理中・保存していない物の名前
    Busy(Vec<String>),
    No,
}

impl Lock {
    fn read(mode: &str) -> Option<Lock> {
        let path = config::runtime_dir().join(format!("{mode}.lock"));
        let text = std::fs::read_to_string(&path).ok()?;
        serde_json::from_str(&text).ok().filter(Value::is_object).map(|v| Lock { path, v })
    }
    fn pid(&self) -> u32 {
        self.v["pid"].as_u64().unwrap_or(0) as u32
    }
    fn port(&self) -> u16 {
        self.v["port"].as_u64().unwrap_or(0) as u16
    }
    fn url(&self) -> String {
        self.v["url"].as_str().unwrap_or("").into()
    }
    /// 書いた本人がまだ動いているか(番号の使い回しを本人と取り違えない)
    fn alive(&self) -> bool {
        let Some(at) = process::started_epoch(self.pid()) else { return false };
        let (own, written) = (self.v["proc_started"].as_f64().unwrap_or(0.0), self.v["started_at"].as_f64().unwrap_or(0.0));
        if own != 0.0 { (at - own).abs() <= TOLERANCE } else { written == 0.0 || at <= written + TOLERANCE }
    }
    /// 読んだときのままなら消す(もう別の物が書いていたら触らない)
    fn remove(&self) {
        let now = std::fs::read_to_string(&self.path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        if now.is_some_and(|n| n["pid"] == self.v["pid"] && n["started_at"] == self.v["started_at"]) {
            let _ = std::fs::remove_file(&self.path);
            logs::info(&format!("前の版の錠を片付けました: {}", self.path.display()));
        }
    }
    /// このアプリが答えるか(忙しいだけかもしれないので、待ち受けている間は聞き直す)
    fn health(&self) -> Option<Value> {
        for wait in [1.5, 3.0, 5.0] {
            match http(self.port(), "GET", "/api/health", "", b"", Duration::from_secs_f64(wait)) {
                Some((200, body)) => return serde_json::from_slice::<Value>(&body).ok().filter(|v| v["app_id"] == json!(config::app_id())),
                Some(_) => return None,
                None if !listening(self.port()) => return None,
                None => {}
            }
        }
        None
    }
    fn ask(&self, force: bool) -> Asked {
        let token = self.v["token"].as_str().unwrap_or("");
        match http(self.port(), "POST", "/api/shutdown", token, json!({"force": force}).to_string().as_bytes(), Duration::from_secs(5)) {
            Some((200, b)) if serde_json::from_slice::<Value>(&b).is_ok_and(|v| v["stopped"] == json!(true)) => Asked::Stopping,
            Some((409, b)) => {
                let v = serde_json::from_slice::<Value>(&b).unwrap_or_default();
                Asked::Busy(v["running"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_else(|| vec!["(不明)".into()]))
            }
            _ => Asked::No,
        }
    }
    fn gone(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if !self.alive() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }
    /// 「終わります」と答えたあと、消えるまで待つ。待ちきれなければ落とす(処理中・未保存が無いことは、答えた本人が確かめている)
    fn leave(&self) -> Option<&'static str> {
        if self.gone(LEAVING) {
            return Some("正常に終了しました");
        }
        logs::info(&format!("前の版(pid {})が「終わります」と答えたのに {} 秒で終わらないので、終わらせます", self.pid(), LEAVING.as_secs()));
        (self.ours() && process::kill_tree(self.pid()) && self.gone(Duration::from_secs(5)) || !self.alive()).then_some("終わらないので強制終了しました")
    }
    /// その番号が本当にこのアプリか(落とす前に必ず確かめる)。取れなければ違うとみなす
    fn ours(&self) -> bool {
        let flat = |s: &str| s.replace('\\', "/");
        let line = flat(&process::command_line(self.pid()));
        let root = flat(self.v["app_root"].as_str().unwrap_or(""));
        !line.is_empty() && (!root.is_empty() && line.contains(&root) || line.contains("start_app.py"))
    }
}

fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(500)).is_ok()
}
/// 自分の PC の中への要求(プロキシを通さない)。(番号, 本文)
fn http(port: u16, method: &str, path: &str, token: &str, body: &[u8], limit: Duration) -> Option<(u16, Vec<u8>)> {
    let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), limit).ok()?;
    let end = Instant::now() + limit;
    s.set_write_timeout(Some(limit)).ok()?;
    let head = format!("{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Tool-Token: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(head.as_bytes()).and_then(|_| s.write_all(body)).ok()?;
    let mut all = Vec::new();
    let mut part = [0u8; 8192];
    loop {
        s.set_read_timeout(Some(end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?)).ok()?;
        match s.read(&mut part) {
            Ok(0) => break,
            Ok(n) => all.extend_from_slice(&part[..n]),
            Err(_) => return None,
        }
        // つないだままにする相手でも、長さの分だけ読めたら終わる
        if complete(&all) {
            break;
        }
    }
    let at = all.windows(4).position(|w| w == b"\r\n\r\n")?;
    let code = std::str::from_utf8(&all[..at]).ok()?.split_whitespace().nth(1)?.parse().ok()?;
    Some((code, all[at + 4..].to_vec()))
}
fn complete(all: &[u8]) -> bool {
    let Some(at) = all.windows(4).position(|w| w == b"\r\n\r\n") else { return false };
    let head = String::from_utf8_lossy(&all[..at]).to_lowercase();
    head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).is_some_and(|n| all.len() >= at + 4 + n)
}

/// 前の版が動いていれば終わらせる。止められないとき(処理中など)は、そちらの宛先と番号を返す
pub fn join_or_replace() -> Option<(String, u32)> {
    for mode in MODES {
        let Some(mut lock) = Lock::read(mode) else { continue };
        // 立ち上がる途中(ポートがまだ 0)なら、決まるまで待つ
        let end = Instant::now() + Duration::from_secs(20);
        while lock.alive() && lock.port() == 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(300));
            match Lock::read(mode) {
                Some(l) => lock = l,
                None => break,
            }
        }
        if !lock.alive() {
            lock.remove();
            continue;
        }
        if lock.health().is_none() {
            // 自分のアプリだが固まっている(待ち受けているのに答えない)ときだけ終わらせる
            if lock.port() != 0 && listening(lock.port()) && lock.ours() {
                logs::info(&format!("前の版(pid {})が答えないので終わらせます", lock.pid()));
                process::kill_tree(lock.pid());
                lock.gone(Duration::from_secs(8));
            }
            lock.remove();
            continue;
        }
        logs::info(&format!("前の版のブラウザ版(pid {})が動いているので終わらせます", lock.pid()));
        if matches!(lock.ask(false), Asked::Stopping) && lock.leave().is_some() {
            lock.remove();
            continue;
        }
        logs::info("前の版を終わらせられないので、そちらを使います");
        return Some((lock.url(), lock.pid()));
    }
    None
}

/// 前の版が残っているか(`--stop` の入口)
pub fn left() -> bool {
    MODES.iter().any(|m| Lock::read(m).is_some())
}
/// 前の版を止める。(標準出力の1行, 終了コード 0 = 止めた / 3 = 処理中 / 1 = 止められない)
pub fn stop(force: bool) -> (String, i32) {
    let (mut said, mut code) = (Vec::new(), 0);
    for mode in MODES {
        let Some(lock) = Lock::read(mode) else { continue };
        if !lock.alive() {
            lock.remove();
            said.push("動いていませんでした(残っていた錠を片付けました)".to_string());
            continue;
        }
        if lock.health().is_some() {
            match lock.ask(force) {
                Asked::Busy(what) => {
                    said.push(format!("処理中のため止めません: {}", what.join("、")));
                    code = code.max(3);
                    continue;
                }
                Asked::Stopping => {
                    if let Some(how) = lock.leave() {
                        lock.remove();
                        said.push(how.into());
                        continue;
                    }
                }
                Asked::No => {}
            }
        }
        if !lock.ours() {
            said.push(format!("止められませんでした: pid {} はこのアプリだと確かめられないので止めません。タスクマネージャーで確かめてください", lock.pid()));
            code = code.max(1);
        } else if process::kill_tree(lock.pid()) && lock.gone(Duration::from_secs(5)) {
            lock.remove();
            said.push("答えないので強制終了しました".into());
        } else {
            said.push("止められませんでした: 強制終了できません。タスクマネージャーで確かめてください".into());
            code = code.max(1);
        }
    }
    (if said.is_empty() { "動いていません(止める必要はありません)".into() } else { said.join(" / ") }, code)
}
