//! 時間のかかる仕事を裏で1つずつ走らせ、進みを残す(元: `jobs.py` と、`presenters/settings.py` の見せ方)
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use pt_biz::floor_plan::round;
use pt_biz::imports::Progress;
use pt_biz::logs::RefMaker;
use pt_biz::pynum::{is_space, strip};
use pt_biz::{log, pyjson};
use serde_json::{json, Value as J};

use crate::bounded::panic_text;
use crate::screens::hex;

const NAME: &str = "packaging_tool.jobs";
const MAX_RECENT: usize = 20;
const LANE_LIMIT: usize = 6;
const RUNNING: &str = "running";
const DONE: &str = "done";
const FAILED: &str = "failed";
const INTERRUPTED: &str = "interrupted";

fn now() -> f64 {
    chrono::Local::now().timestamp_micros() as f64 / 1e6
}
#[derive(Debug, Clone, PartialEq)]
struct Step {
    label: String,
    started: f64,
    finished: f64,
    ok: bool,
}
impl Step {
    fn running(&self) -> bool {
        self.finished == 0.0
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: String,
    pub kind: String,
    pub label: String,
    state: String,
    pct: i64,
    message: String,
    started: f64,
    finished: f64,
    ok: bool,
    summary: String,
    error: String,
    steps: Vec<Step>,
}
fn span(started: f64, finished: f64) -> f64 {
    round(((if finished == 0.0 { now() } else { finished }) - started).max(0.0), 1)
}
/// 「〜を読み込み中…」の尻を落とした、段の名前
fn step_title(message: &str) -> String {
    let t = message.trim_end_matches(is_space).trim_end_matches(['.', '。', '…']);
    let cut = ["中", "しています"].iter().filter_map(|tail| t.strip_suffix(tail)).map(|head| {
        // 尻の前の、空白と「を」を含まない8字までの語ごと落とす(いちばん前から始まる形を採る)
        let chars: Vec<char> = head.chars().collect();
        let n = chars.iter().rev().take(8).take_while(|c| !is_space(**c) && **c != 'を').count();
        let mut i = chars.len() - n;
        if i > 0 && chars[i - 1] == 'を' {
            i -= 1;
        }
        while i > 0 && is_space(chars[i - 1]) {
            i -= 1;
        }
        chars[..i].iter().collect::<String>()
    }).min_by_key(|s| s.len());
    let got = cut.unwrap_or_else(|| message.to_string());
    let got = strip(&got);
    if got.is_empty() { strip(message).to_string() } else { got.to_string() }
}
impl Job {
    fn to_store(&self) -> J {
        let steps: Vec<J> = self.steps.iter().map(|s| json!({"label": s.label, "started_at": s.started, "finished_at": s.finished, "ok": s.ok})).collect();
        json!({"id": self.id, "kind": self.kind, "label": self.label, "state": self.state, "pct": self.pct, "message": self.message, "started_at": self.started, "finished_at": self.finished, "ok": self.ok, "summary": self.summary, "error": self.error, "steps": steps})
    }
    fn from_store(v: &J) -> Option<Job> {
        let t = |v: &J, k: &str| v[k].as_str().unwrap_or("").to_string();
        let f = |v: &J, k: &str| v[k].as_f64().unwrap_or(0.0);
        let must = |k: &str| v.get(k).map(|x| x.as_str().unwrap_or("").to_string());
        let steps = v["steps"].as_array().into_iter().flatten().filter(|s| s.get("label").is_some())
            .map(|s| Step { label: t(s, "label"), started: f(s, "started_at"), finished: f(s, "finished_at"), ok: s["ok"].as_bool().unwrap_or(true) }).collect();
        Some(Job { id: must("id")?, kind: must("kind")?, label: must("label")?, state: v.get("state").map_or(RUNNING.into(), |_| t(v, "state")), pct: v["pct"].as_i64().unwrap_or(0), message: t(v, "message"), started: f(v, "started_at"),
                   finished: f(v, "finished_at"), ok: v["ok"] == true, summary: t(v, "summary"), error: t(v, "error"), steps })
    }
    /// 画面に出す形
    pub fn to_json(&self) -> J {
        let (label, kind) = match self.state.as_str() { RUNNING => ("実行中", "run"), DONE => ("完了", "ok"), FAILED => ("失敗", "ng"), INTERRUPTED => ("中断", "warn"), other => (other, "run") };
        let lanes = self.lanes();
        let bad = |s: &&Step| !s.running() && !s.ok;
        let (hidden, missed) = (self.steps.len() - lanes.len(), self.steps.iter().filter(bad).count() - lanes.iter().filter(|i| bad(&&self.steps[**i])).count());
        let note = if hidden == 0 { String::new() } else if missed > 0 { format!("ほか {hidden} 件(うち {missed} 件が失敗)") } else { format!("ほか {hidden} 件は完了しました") };
        let steps: Vec<J> = lanes.iter().map(|i| {
            let s = &self.steps[*i];
            let (state, label) = if s.running() { ("run", "実行中") } else if s.ok { ("done", "完了") } else { ("ng", "失敗") };
            json!({"no": i + 1, "total": self.steps.len(), "label": step_title(&s.label), "state": state, "state_label": label, "elapsed_sec": span(s.started, s.finished)})
        }).collect();
        json!({"id": self.id, "kind": self.kind, "label": self.label, "state": self.state, "state_label": label, "state_kind": kind, "pct": self.pct, "message": self.message, "ok": self.ok, "summary": self.summary, "error": self.error,
               "elapsed_sec": span(self.started, self.finished), "running": self.state == RUNNING, "steps": steps, "steps_total": self.steps.len(), "steps_note": note})
    }
    /// 出す段(失敗・いまの段・新しいものから6つまで)
    fn lanes(&self) -> Vec<usize> {
        let n = self.steps.len();
        if n < 2 {
            return vec![];
        }
        let of = |f: &dyn Fn(&Step) -> bool| self.steps.iter().enumerate().filter(|(_, s)| f(s)).map(|(i, _)| i).collect::<Vec<_>>();
        let order = of(&|s| !s.running() && !s.ok).into_iter().chain(of(&|s| s.running())).chain((0..n).rev());
        let mut keep: Vec<usize> = Vec::new();
        for i in order {
            if !keep.contains(&i) && keep.len() < LANE_LIMIT {
                keep.push(i);
            }
        }
        keep.sort();
        keep
    }
}

#[derive(Default)]
struct Held {
    running: Option<Job>,
    recent: Vec<Job>,
    /// 前の記録を読めず、別名にも移せなかった(上書きしない)
    keep_unreadable: bool,
}
pub struct Jobs {
    held: Mutex<Held>,
    store: PathBuf,
    refs: RefMaker,
    /// その場で済ませる(並べて比べる試験用)
    inline: bool,
}
/// 仕事の答え(うまくいったか, まとめ)
pub type Ended = Result<(bool, String), String>;
struct Told(Arc<Jobs>);
impl Progress for Told {
    fn notify(&self, pct: i64, message: &str, ok: bool) {
        self.0.progress(pct, message, ok);
    }
}
impl Jobs {
    pub fn new(store: PathBuf, inline: bool) -> Arc<Jobs> {
        let held = restore(&store);
        Arc::new(Jobs { held: Mutex::new(held), store, refs: RefMaker::default(), inline })
    }
    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn running(&self) -> Option<Job> {
        self.lock().running.clone()
    }
    /// 待機の画面に出すぶん
    pub fn note(&self) -> J {
        self.running().map_or(J::Null, |j| json!({"label": j.label, "pct": j.pct, "message": j.message}))
    }
    pub fn labels(&self) -> Vec<String> {
        self.running().map(|j| j.label).into_iter().collect()
    }
    pub fn is_running(&self, id: &str) -> bool {
        self.running().is_some_and(|j| j.id == id)
    }
    /// いまと最近の仕事(`/api/jobs`)
    pub fn to_json(&self) -> J {
        let h = self.lock();
        json!({"running": h.running.iter().map(Job::to_json).collect::<Vec<_>>(), "recent": h.recent.iter().map(Job::to_json).collect::<Vec<_>>(), "busy": h.running.is_some()})
    }
    /// 始める。ほかが走っていれば Err(その仕事)
    pub fn start(self: &Arc<Self>, kind: &str, label: &str, work: impl FnOnce(&dyn Progress) -> Ended + Send + 'static) -> Result<Job, Job> {
        let job = Job { id: hex(6), kind: kind.into(), label: label.into(), state: RUNNING.into(), pct: 0, message: format!("{label}を準備しています"), started: now(), finished: 0.0, ok: false, summary: String::new(), error: String::new(), steps: vec![] };
        {
            let mut h = self.lock();
            if let Some(r) = &h.running {
                return Err(r.clone());
            }
            h.running = Some(job.clone());
            self.persist(&h);
        }
        let parent = log::current_operation().and_then(|o| o["id"].as_str().map(|s| format!(" 始めた操作 [{s}]"))).unwrap_or_default();
        log::info(NAME, &format!("開始: {label} ({kind}) id={}{parent}", job.id));
        let (me, mine) = (self.clone(), job.clone());
        let go = move || log::operation(json!({"id": mine.id[..6].to_string(), "job": mine.label, "kind": mine.kind}), || me.run(&mine, work));
        if self.inline {
            go();
            return Ok(self.lock().recent.iter().find(|j| j.id == job.id).cloned().unwrap_or(job));
        }
        if let Err(x) = std::thread::Builder::new().name(format!("job-{kind}")).spawn(go) {
            self.finish(FAILED, false, String::new(), x.to_string(), true);
        }
        Ok(job)
    }
    fn run(self: &Arc<Self>, job: &Job, work: impl FnOnce(&dyn Progress) -> Ended) {
        let told = Told(self.clone());
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&told))).unwrap_or_else(|p| Err(panic_text(p.as_ref())));
        match got {
            Ok((ok, summary)) => self.finish(if ok { DONE } else { FAILED }, ok, summary, String::new(), false),
            Err(why) => {
                let id = self.refs.make(chrono::Local::now().naive_local(), &mut hex);
                log::error_with_ref(NAME, &id, &format!("失敗: {} id={}: {why}", job.label, job.id));
                self.finish(FAILED, false, String::new(), format!("{why}(エラー番号 {id})"), true);
            }
        }
    }
    fn progress(&self, pct: i64, message: &str, ok: bool) {
        let mut h = self.lock();
        let Some(j) = h.running.as_mut() else { return };
        j.pct = pct.clamp(0, 100);
        if !message.is_empty() && message != j.message {
            let at = now();
            if let Some(s) = j.steps.last_mut().filter(|s| s.running()) {
                s.finished = at;
            }
            j.steps.push(Step { label: message.into(), started: at, finished: 0.0, ok: true });
        } else if let Some(s) = j.steps.last_mut().filter(|s| !ok && s.running()) {
            s.ok = false;
        }
        if !message.is_empty() {
            j.message = message.into();
        }
        if j.pct % 10 == 0 {
            self.persist(&h);
        }
    }
    fn finish(&self, state: &str, ok: bool, summary: String, error: String, last_failed: bool) {
        let mut h = self.lock();
        let Some(mut j) = h.running.take() else { return };
        (j.state, j.ok, j.summary, j.error, j.finished) = (state.into(), ok, summary, error, now());
        j.pct = if ok { 100 } else { j.pct };
        j.message.clear();
        let at = j.finished;
        if let Some(s) = j.steps.last_mut().filter(|s| s.running()) {
            s.finished = at;
            s.ok &= !last_failed;
        }
        let said = format!("終了: {} id={} state={state} {:.1}秒", j.label, j.id, j.finished - j.started);
        h.recent.insert(0, j);
        h.recent.truncate(MAX_RECENT);
        self.persist(&h);
        drop(h);
        log::info(NAME, &said);
    }
    fn persist(&self, h: &Held) {
        if h.keep_unreadable {
            return;
        }
        let v = json!({"running": h.running.as_ref().map(Job::to_store), "recent": h.recent.iter().map(Job::to_store).collect::<Vec<_>>()});
        let write = || {
            std::fs::create_dir_all(self.store.parent().unwrap_or(&self.store))?;
            let tmp = self.store.with_extension("json.tmp");
            std::fs::write(&tmp, pyjson::dumps_indent(&v, 1))?;
            std::fs::rename(&tmp, &self.store)
        };
        if let Err(x) = write() {
            log::warn(NAME, &format!("進捗の保存に失敗: {x}"));
        }
    }
}
fn restore(path: &PathBuf) -> Held {
    let mut h = Held::default();
    if !path.exists() {
        return h;
    }
    let read = || -> Result<J, String> { pyjson::loads(&std::fs::read_to_string(path).map_err(|e| e.to_string())?) };
    let v = match read() {
        Ok(v) => v,
        Err(m) => {
            log::warn(NAME, &format!("進捗の読み直しに失敗(前の記録は別名で残します): {m}"));
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            h.keep_unreadable = std::fs::rename(path, path.with_file_name(format!("{name}.読めなかった"))).is_err();
            return h;
        }
    };
    h.recent = v["recent"].as_array().into_iter().flatten().filter_map(Job::from_store).collect();
    if let Some(mut j) = Job::from_store(&v["running"]) {
        (j.state, j.message, j.error) = (INTERRUPTED.into(), String::new(), "アプリが終了したため、途中で止まっています".into());
        log::warn(NAME, &format!("前回の {} は中断扱いにしました id={}", j.label, j.id));
        h.recent.insert(0, j);
    }
    h.recent.truncate(MAX_RECENT);
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 段の名前から_進行中の言い方を落とす() {
        for (a, b) in [("PalletMaster を読み込み中", "PalletMaster"), ("表を見比べています…", "表を見比べています…"), ("マスタを取り込んでいます", "マスタを取り込んでいます"), ("準備しています", "準備しています"), ("仕掛ロット を入れ替えています。", "仕掛ロット を入れ替えています。"), ("A を取り込み中です", "A を取り込み中です"), ("中", "中"), ("x y z中", "x y"), ("中 しています", "中"), ("読み込み中 。", "読み込み中 。"), ("あいうえおかきくけこさ中", "あいう"), ("PalletMaster を読み込み中...", "PalletMaster")] {
            assert_eq!(step_title(a), b, "{a}");
        }
    }
    #[test]
    fn 二つ目は断り_落ちた仕事も残る() {
        let dir = std::env::temp_dir().join(format!("pt_jobs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let jobs = Jobs::new(dir.join("jobs.json"), false);
        let (send, wait) = std::sync::mpsc::channel::<()>();
        jobs.start("a", "長い仕事", move |p| {
            p.notify(10, "一つ目", true);
            p.notify(20, "二つ目", true);
            let _ = wait.recv();
            Err("だめ".into())
        }).unwrap();
        assert_eq!(jobs.start("b", "次", |_| Ok((true, String::new()))).unwrap_err().label, "長い仕事");
        let stopped = restore(&dir.join("jobs.json"));
        assert_eq!(stopped.recent[0].state, INTERRUPTED, "途中で終わった仕事は、次の起動で中断になる");
        send.send(()).unwrap();
        while jobs.running().is_some() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let v = jobs.to_json();
        assert_eq!((v["recent"][0]["state_label"].as_str(), v["recent"][0]["steps"][1]["state"].as_str()), (Some("失敗"), Some("ng")));
        assert!(v["recent"][0]["error"].as_str().unwrap().starts_with("だめ(エラー番号 E"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
