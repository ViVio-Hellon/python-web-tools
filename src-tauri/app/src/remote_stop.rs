//! 管理者以外停止(元: `packaging_tool/remote_stop.py`)。共有のフォルダに置いたお願いを見張り、帯を出して止まる。
//! **読めないことを「お願いは無い」にしない**(前の判断のまま)。お願いを出した PC は止めない
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{Local, TimeZone};
use pt_biz::access::{is_admin, Identity};
use pt_biz::{log, pyjson};
use serde_json::{json, Value as J};

use crate::frame::{ok, App, Ctx};
use crate::screens::hex;

const NAME: &str = "packaging_tool.remote_stop";
const KIND: &str = "管理者以外停止";
const FOLDER: &str = "管理者以外停止";
const GRACE: f64 = 300.0;
const NOTICE: f64 = 30.0;
pub const POLL: Duration = Duration::from_secs(5);
const BEAT: f64 = 60.0;
const STALE: f64 = 180.0;
/// 起動を止めたとき、理由の画面を出しておく秒数
pub const BLOCK_SHOW: u64 = 60;
const RETRY: [f64; 3] = [0.2, 0.5, 1.0];

const RUNNING: &str = "running";
const NOTICED: &str = "notice";
const WAITING: &str = "waiting";
const STOPPED: &str = "stopped";
const FORCED: &str = "forced";
fn label_of(state: &str) -> &str {
    match state {
        RUNNING => "動いています",
        NOTICED => "お願いを受けました(まもなく止まります)",
        WAITING => "利用者を待っています",
        STOPPED => "止まりました",
        FORCED => "強制で止めました",
        other => other,
    }
}

/// 断り(種類, 文)
pub type Refused = (&'static str, String);
pub const PASSWORD: &str = "wrong_password";
pub const NOT_ADMIN: &str = "not_administrator";
pub const ALREADY: &str = "already_active";
pub const NOT_ACTIVE: &str = "not_active";

fn now() -> f64 {
    Local::now().timestamp_micros() as f64 / 1e6
}
fn t<'a>(v: &'a J, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn or<'a>(s: &'a str, other: &'a str) -> &'a str {
    if s.is_empty() { other } else { s }
}
fn num(v: &J, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}
fn at(sec: f64, form: &str) -> String {
    Local.timestamp_opt(sec as i64, 0).single().map_or(String::new(), |d| d.format(form).to_string())
}
/// 「月/日 時:分」
pub fn short_time(sec: f64) -> String {
    at(sec, "%m/%d %H:%M")
}
fn same_pc(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && a.trim().to_lowercase() == b.trim().to_lowercase()
}
fn safe(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if r#"\/:*?"<>|"#.contains(c) || c.is_whitespace() {
            if !out.ends_with('\u{0}') {
                out.push('\u{0}');
            }
        } else {
            out.push(c);
        }
    }
    or(&out.replace('\u{0}', "_"), "不明").to_string()
}

// ------------------------------------------------------------------ 読み書き
pub fn folder(master: &Path) -> PathBuf {
    master.join(FOLDER)
}
fn request_path(master: &Path) -> PathBuf {
    folder(master).join("お願い.json")
}
fn presence_dir(master: &Path) -> PathBuf {
    folder(master).join("稼働中")
}
/// 無いと確かめられたときだけ None。読めなければ Err(`retry` なら読み直してから)
fn read_json(path: &Path, retry: bool) -> Result<Option<J>, String> {
    let once = || -> Result<Option<J>, String> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let v = pyjson::loads(text.trim_start_matches('\u{feff}'))?;
        if v.is_object() { Ok(Some(v)) } else { Err("中身が JSON のまとまりではありません".into()) }
    };
    let mut last = once();
    for wait in RETRY.iter().filter(|_| retry) {
        if last.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_secs_f64(*wait));
        last = once();
    }
    last.map_err(|e| format!("{}: {e}", path.display()))
}
/// 丸ごと書いてから入れ替える(書きかけを読ませない)
pub fn write_json(path: &Path, data: &J, failed: &dyn Fn(&str)) -> bool {
    let tmp = path.with_file_name(format!("{}.{}.tmp", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let put = || {
        std::fs::create_dir_all(path.parent().unwrap_or(path))?;
        std::fs::write(&tmp, pyjson::dumps_indent(data, 2))?;
        std::fs::rename(&tmp, path)
    };
    match put() {
        Ok(()) => true,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            failed(&format!("({}): {e}", path.display()));
            false
        }
    }
}
fn put(path: &Path, data: &J, warn: bool) -> bool {
    write_json(path, data, &|why| {
        let m = format!("管理者以外停止のファイルを書けませんでした{why}");
        if warn { log::warn(NAME, &m) } else { log::debug(NAME, &m) }
    })
}
/// いま出ているお願い。無い・解除済みなら None
fn read_request(master: &Path, retry: bool) -> Result<Option<J>, String> {
    Ok(read_json(&request_path(master), retry)?.filter(|v| crate::web::truthy(&v["active"])))
}
fn by(r: &J) -> String {
    format!("{}({})", or(t(r, "by_pc"), "?"), or(t(r, "by_login"), "?"))
}
fn describe(r: &J) -> String {
    format!("{} が {} に出しました: {}", by(r), short_time(num(r, "created_at")), or(t(r, "reason"), "更新のため"))
}

// ------------------------------------------------------------------ 管理者の PC
fn can_issue(c: &Ctx, password: &str) -> Result<PathBuf, Refused> {
    let hub = &c.app.hub;
    if !hub.admin_password().verify(password) {
        return Err((PASSWORD, "管理者パスワードが違います。".into()));
    }
    let (me, master) = (&hub.who, hub.world.sync.sites.master());
    if !is_admin(&hub.rules(&c.conn), me) {
        return Err((NOT_ADMIN, format!("この端末({} / {})のアクセス権限に Administrator がありません。管理者以外停止モードは Administrator の端末からだけ使えます。", me.pc_name, me.login_id)));
    }
    if !master.is_dir() {
        return Err(("no_folder", format!("共有の梱包資材マスタのフォルダに届きません: {}(お願いはそのフォルダに置きます)", master.display())));
    }
    Ok(master)
}
/// お願いを出す。出ているお願いがあれば出さない
pub fn issue(c: &Ctx, password: &str, reason: &str) -> Result<String, Refused> {
    let master = can_issue(c, password)?;
    match read_request(&master, true) {
        Err(e) => return Err(("unreadable", format!("いまのお願いを読めないので出しません(上書きしないため): {e}"))),
        Ok(Some(r)) => return Err((ALREADY, format!("もうお願いが出ています。{}", describe(&r)))),
        Ok(None) => {}
    }
    let me = &c.app.hub.who;
    let reason: String = pt_biz::pynum::strip(reason).chars().take(200).collect();
    let data = json!({"active": true, "id": hex(16), "by_pc": me.pc_name, "by_login": me.login_id, "reason": or(&reason, "更新のため"), "created_at": now(), "grace_sec": GRACE as i64, "version": c.app.conf.version});
    if !put(&request_path(&master), &data, true) {
        return Err(("write_failed", format!("お願いを書けませんでした: {}", request_path(&master).display())));
    }
    log::keep(NAME, KIND, &format!("管理者以外停止のお願いを出しました: {}", describe(&data)));
    forget_old(&master);
    Ok(format!("お願いを出しました。ほかの PC は保存していない図・処理中が無ければまもなく止まり、残っていても {}分で強制で止まります。", GRACE as i64 / 60))
}
/// 解除する(更新が終わった)
pub fn clear(c: &Ctx, password: &str) -> Result<String, Refused> {
    let master = can_issue(c, password)?;
    let mut r = match read_request(&master, true) {
        Err(e) => return Err(("unreadable", format!("いまのお願いを読めないので解除しません: {e}"))),
        Ok(None) => return Err((NOT_ACTIVE, "お願いは出ていません。".into())),
        Ok(Some(r)) => r,
    };
    let me = &c.app.hub.who;
    (r["active"], r["cleared_at"], r["cleared_by_pc"], r["cleared_by_login"]) = (json!(false), json!(now()), json!(me.pc_name), json!(me.login_id));
    if !put(&request_path(&master), &r, true) {
        return Err(("write_failed", format!("解除を書けませんでした: {}", request_path(&master).display())));
    }
    log::keep(NAME, KIND, &format!("管理者以外停止を解除しました({} / {})。ほかの PC も起動できます", me.pc_name, me.login_id));
    forget_old(&master);
    Ok("解除しました。ほかの PC も起動できます。".into())
}
fn presences(master: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(presence_dir(master)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    v.sort();
    v
}
/// 止まった・古い知らせを片付ける(読めたものだけ)
fn forget_old(master: &Path) {
    for p in presences(master) {
        let Ok(Some(v)) = read_json(&p, false) else { continue };
        if [STOPPED, FORCED].contains(&t(&v, "state")) || now() - num(&v, "beat_at") > STALE * 10.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}
/// いまのお願いと各 PC の様子(`full` でなければお願いだけ)
pub fn overview(master: &Path, me: &Identity, full: bool) -> J {
    let mut out = json!({"available": true, "why": "", "request": null, "request_text": "", "unreadable": "", "pcs": [], "me_pc": me.pc_name, "grace_sec": GRACE as i64});
    if !master.is_dir() {
        (out["available"], out["why"]) = (json!(false), json!(format!("共有の梱包資材マスタのフォルダに届きません: {}", master.display())));
        return out;
    }
    let mut req = J::Null;
    match read_request(master, false) {
        Ok(Some(r)) => {
            out["request_text"] = json!(describe(&r));
            req = r;
        }
        Ok(None) => {}
        Err(e) => out["unreadable"] = json!(format!("お願いのファイルを読めません: {e}")),
    }
    out["request"] = req.clone();
    if !full {
        return out;
    }
    let (rid, now) = (t(&req, "id"), now());
    let mut pcs = Vec::new();
    for p in presences(master) {
        let v = match read_json(&p, false) {
            Ok(Some(v)) => v,
            Ok(None) => continue,
            Err(_) => {
                pcs.push(json!({"pc": p.file_stem().unwrap_or_default().to_string_lossy(), "state": "", "label": "読めません", "beat": "", "stale": true}));
                continue;
            }
        };
        let state = or(t(&v, "state"), RUNNING);
        let answered = !rid.is_empty() && t(&v, "request_id") == rid;
        let finished = [STOPPED, FORCED].contains(&state);
        let stale = !finished && now - num(&v, "beat_at") > STALE;
        if finished && !answered {
            continue;
        }
        let issuer = !rid.is_empty() && same_pc(t(&v, "pc"), t(&req, "by_pc"));
        let mine = same_pc(t(&v, "pc"), &me.pc_name);
        let mut label = label_of(state).to_string();
        if stale {
            label = "応答なし(知らせが途絶えています)".into();
        } else if !rid.is_empty() && !answered && !issuer {
            label = "まだお願いを受けていません".into();
        }
        if issuer && mine {
            label = "この PC(あなたがお願いを出した PC)。止めません。更新の前に、このツールを閉じてください".into();
        } else if issuer {
            label += "(お願いを出した PC。止めません)";
        } else if mine {
            label += "(この PC)";
        }
        pcs.push(json!({"pc": t(&v, "pc"), "login": t(&v, "login"), "kind": t(&v, "kind"), "version": t(&v, "version"), "state": state, "label": label, "detail": t(&v, "detail"), "stale": stale, "me": mine, "beat": at(num(&v, "beat_at"), "%H:%M:%S")}));
    }
    out["pcs"] = json!(pcs);
    out
}

// ------------------------------------------------------------------ 起動・外からの停止
/// 起動してよいか。止めるなら理由。**読めないときは止めない**
pub fn startup_block(master: &Path, me: &Identity) -> Option<String> {
    let r = match read_request(master, true) {
        Ok(r) => r?,
        Err(e) => {
            log::keep(NAME, KIND, &format!("管理者以外停止のお願いを確かめられないまま起動します: {e}"));
            return None;
        }
    };
    if same_pc(&me.pc_name, t(&r, "by_pc")) {
        log::info(NAME, &format!("管理者以外停止のお願いが出ていますが、お願いを出した PC なので起動します: {}", describe(&r)));
        return None;
    }
    log::keep(NAME, KIND, &format!("管理者以外停止モード中のため起動しません: {}", describe(&r)));
    Some(format!("管理者が更新のためツールを止めています(管理者以外停止モード)。更新が終わるまで起動できません。\n{}\nこの画面は {BLOCK_SHOW}秒後に閉じます。しばらくしてから起動し直してください。\n(管理者へ: お願いを出した PC で解除できないときは、{} を別の名前に変えると解除できます)", describe(&r), request_path(master).display()))
}
/// `stop.bat`(ランチャーの「全 PC で止める」)を断る理由。読めなければ断らない
pub fn stop_refusal(master: &Path) -> Option<String> {
    let r = read_request(master, true).ok()??;
    Some(format!("管理者以外停止モード中のため、stop.bat(ランチャーの「全 PC で止める」)は使いません。 解除してから使ってください({})", describe(&r)))
}

// ------------------------------------------------------------------ 受け側の見張り
#[derive(Default, Clone)]
struct State {
    on: bool,
    kind: String,
    mode: String,
    started: f64,
    state: &'static str,
    detail: String,
    request: Option<J>,
    deadline: f64,
    notice_until: f64,
    stopping: bool,
    last_beat: f64,
    beat_failing: bool,
}
#[derive(Default)]
pub struct Watch {
    /// 見張りの1回と終わりの片付けは、重ねない(共有を待つ間も、画面への答えは止めない)
    turn: Mutex<()>,
    st: Mutex<State>,
    notes: Mutex<Vec<String>>,
}
impl Watch {
    fn st(&self) -> MutexGuard<'_, State> {
        ok(self.st.lock())
    }
    /// 見張りを始める(`kind` は desktop / browser。`mode` は起動したときのモード)
    pub fn install(&self, kind: &str, mode: &str) {
        *self.st() = State { on: true, kind: kind.into(), mode: mode.into(), started: now(), state: RUNNING, ..State::default() };
    }
    /// お願いを受けているか
    pub fn asked(&self) -> bool {
        self.st().request.is_some()
    }
    /// 帯に出すもの
    pub fn screen(&self) -> J {
        let s = self.st();
        let Some(r) = &s.request else { return J::Null };
        let left: Vec<&str> = if s.detail.is_empty() { vec![] } else { s.detail.split('、').collect() };
        json!({"id": t(r, "id"), "text": describe(r), "by": by(r), "reason": or(t(r, "reason"), "更新のため"), "deadline_ms": (s.deadline * 1000.0) as i64, "now_ms": (now() * 1000.0) as i64, "left": left, "state": s.state})
    }
    /// 画面に一度だけ出す一言
    pub fn note(&self, text: impl Into<String>) {
        ok(self.notes.lock()).push(text.into());
    }
    pub fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *ok(self.notes.lock()))
    }

    fn presence(master: &Path, me: &Identity) -> PathBuf {
        presence_dir(master).join(format!("{}__{}__{}.json", safe(&me.pc_name), safe(&me.login_id), std::process::id()))
    }
    fn beat(&self, s: &mut State, app: &App, now: f64, force: bool) {
        let master = app.hub.world.sync.sites.master();
        if !force && now - s.last_beat < BEAT || !master.is_dir() {
            return;
        }
        s.last_beat = now;
        *self.st() = s.clone();
        let (me, path) = (&app.hub.who, Self::presence(&master, &app.hub.who));
        let data = json!({"pc": me.pc_name, "login": me.login_id, "pid": std::process::id(), "kind": s.kind, "mode": s.mode, "version": app.conf.version, "started_at": s.started, "beat_at": now, "state": s.state, "detail": s.detail, "request_id": s.request.as_ref().map_or("", |r| t(r, "id"))});
        let done = put(&path, &data, !s.beat_failing);
        if !done && !s.beat_failing {
            log::warn(NAME, &format!("管理者以外停止の知らせを共有に書けません(書けるようになるまで記録しません): {}", path.display()));
        } else if done && s.beat_failing {
            log::info(NAME, "管理者以外停止の知らせを共有に書けるようになりました");
        }
        s.beat_failing = !done;
    }
    /// 見張りの1回。止めるべきなら true(1度だけ)
    pub fn tick(&self, app: &App, now: f64) -> bool {
        let _turn = ok(self.turn.lock());
        let mut held = self.st().clone();
        let end = self.look(app, now, &mut held);
        *self.st() = held;
        end
    }
    fn look(&self, app: &App, now: f64, s: &mut State) -> bool {
        if !s.on || s.stopping {
            return false;
        }
        let r = match read_request(&app.hub.world.sync.sites.master(), true) {
            Ok(r) => r,
            Err(e) => {
                log::debug(NAME, &format!("管理者以外停止のお願いを読めません(前の判断のまま): {e}"));
                s.request.clone()
            }
        };
        let Some(r) = r.filter(|r| !same_pc(&app.hub.who.pc_name, t(r, "by_pc"))) else {
            if s.request.take().is_some() {
                log::info(NAME, "管理者以外停止のお願いが取り下げられました。止めずに続けます");
                self.note("管理者が停止のお願いを取り下げました。そのまま使えます");
            }
            (s.state, s.detail) = (RUNNING, String::new());
            self.beat(s, app, now, false);
            return false;
        };
        if s.request.as_ref().is_none_or(|old| t(old, "id") != t(&r, "id")) {
            let grace = num(&r, "grace_sec");
            (s.deadline, s.notice_until) = (now + if grace != 0.0 { grace } else { GRACE }, now + NOTICE);
            log::keep(NAME, KIND, &format!("管理者以外停止のお願いを受けました: {}", describe(&r)));
            s.request = Some(r);
        }
        let left: Vec<String> = app.unsaved_all().into_iter().map(|x| x.1).chain(app.busy_labels()).collect();
        let end = if left.is_empty() && (now >= s.notice_until || s.state == WAITING) {
            Some((STOPPED, "保存していない図・実行中の処理が無いので止めました".to_string()))
        } else if now >= s.deadline {
            let saved = crate::stop_keep::save(app);
            let mut d = String::from("5分たっても止まらないので強制で止めました");
            if !left.is_empty() {
                d += &format!("(残っていたもの: {})", left.join("、"));
            }
            if !saved.is_empty() {
                d += &format!("。保存していない図は控えに残しました: {}", saved.join("、"));
            }
            Some((FORCED, d))
        } else {
            None
        };
        if let Some((state, detail)) = end {
            (s.state, s.detail, s.stopping) = (state, detail, true);
            self.beat(s, app, now, true);
            log::keep(NAME, KIND, &format!("管理者以外停止: {}", s.detail));
            return true;
        }
        (s.state, s.detail) = (if left.is_empty() { NOTICED } else { WAITING }, left.join("、"));
        self.beat(s, app, now, true);
        false
    }
    /// 終わるとき。止まった答えは残す。ふだんの終わりなら知らせを消す
    pub fn leave(&self, app: &App) {
        let _turn = ok(self.turn.lock());
        let mut held = self.st().clone();
        let s = &mut held;
        if !s.on || [STOPPED, FORCED].contains(&s.state) {
            return;
        }
        s.stopping = true;
        if s.request.is_some() {
            let kept = crate::stop_keep::save_orders(app);
            s.state = STOPPED;
            s.detail = format!("利用者が終了しました{}", if kept.is_empty() { String::new() } else { format!("(控えに残しました: {})", kept.join("、")) });
            self.beat(s, app, now(), true);
            *self.st() = held;
            return;
        }
        *self.st() = held;
        let _ = std::fs::remove_file(Self::presence(&app.hub.world.sync.sites.master(), &app.hub.who));
    }
}
