//! 動作ログとエラー記録をファイルに書く(元: `packaging_tool/logging_utils.py`)
//!
//! - 書くのは専用の1本(画面を待たせない)。日ごとのファイルと、エラー・注意の記録(JSON の1行)
//! - 出力先(共有フォルダなど)に書けない・返らない・遅いときは既定の場所へ切り替え、その旨を設定の「ログ」に出す
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDateTime};
use pt_biz::access::Identity;
use pt_biz::log::{self, Level};
use pt_biz::logs::{day_log, error_entry, error_log, format_line, Recent, RefMaker};
use serde_json::{json, Value as J};

use crate::screens::hex;
use crate::sites::Sites;

const SLOW_WRITE: Duration = Duration::from_secs(5);
const STUCK: Duration = Duration::from_secs(15);
const MAX_PENDING: usize = 20000;

struct Row {
    folder: PathBuf,
    at: NaiveDateTime,
    line: String,
    entry: Option<String>,
}
#[derive(Default)]
struct State {
    rows: VecDeque<Row>,
    /// 書いている最中の行の置き場所と、始めた時
    busy: Option<(Instant, PathBuf)>,
    /// 書く係の代(返らない係を置いて、次の係に替える)
    turn: u64,
    running: bool,
    gone: HashSet<PathBuf>,
    dropped: usize,
}
pub struct LogFile {
    sites: Arc<Sites>,
    who: Vec<(String, String)>,
    state: Mutex<State>,
    changed: Condvar,
    recent: Recent,
    refs: RefMaker,
}

impl LogFile {
    pub fn new(sites: Arc<Sites>, who: &Identity) -> Arc<LogFile> {
        let who = vec![("pc".into(), who.pc_name.clone()), ("login".into(), who.login_id.clone()), ("version".into(), sites.version.clone())];
        Arc::new(LogFile { sites, who, state: Mutex::default(), changed: Condvar::new(), recent: Recent::default(), refs: RefMaker::default() })
    }
    /// このプロセスのログの書く先にする
    pub fn install(self: &Arc<Self>) {
        let me = self.clone();
        log::set_sink(Some(Box::new(move |name, level, text| me.take(name, level, text))));
    }
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn take(self: &Arc<Self>, name: &str, level: Level, text: &str) {
        let (at, op, kind, error) = (Local::now().naive_local(), log::current_operation(), log::current_kind(), level == Level::Error);
        let mut id = log::current_ref();
        if error && id.is_empty() {
            id = self.refs.make(at, &mut hex);
        }
        let line = format_line(at, name, level.name(), op.as_ref().and_then(|o| o["id"].as_str()).unwrap_or(""), &id, text);
        let before = error.then(|| self.recent.lines());
        if level >= Level::Info {
            self.recent.push(&line);
        }
        let entry = (error || !kind.is_empty()).then(|| {
            if id.is_empty() {
                id = self.refs.make(at, &mut hex);
            }
            error_entry(&id, at, level.name(), &kind, error, name, text, &log::current_detail(), &op.unwrap_or_else(|| json!({})), &before.unwrap_or_else(|| self.recent.lines()), &self.who)
        });
        self.put(Row { folder: self.sites.logs(), at, line, entry }, level);
    }
    fn put(self: &Arc<Self>, row: Row, level: Level) {
        let mut s = self.lock();
        if let Some(folder) = s.busy.as_ref().filter(|b| b.0.elapsed() >= STUCK && b.1 != self.sites.defaults.logs).map(|b| b.1.clone()) {
            s.turn += 1;
            (s.busy, s.running) = (None, false);
            self.leave(&mut s, &folder, &format!("{} への書き込みが {}秒 返らないので", folder.display(), STUCK.as_secs()));
        }
        if level < Level::Info && s.rows.len() >= MAX_PENDING {
            s.dropped += 1;
            return;
        }
        s.rows.push_back(row);
        if !s.running {
            let (me, turn) = (self.clone(), s.turn);
            s.running = std::thread::Builder::new().name("log-writer".into()).spawn(move || me.work(turn)).is_ok();
        }
        drop(s);
        self.changed.notify_all();
    }
    /// その出力先をやめて、既定の場所へ書く
    fn leave(&self, s: &mut State, folder: &Path, why: &str) {
        s.gone.insert(folder.into());
        let mut to = self.sites.log_to.write().unwrap_or_else(|e| e.into_inner());
        if to.0.as_deref() == Some(folder) {
            *to = (None, format!("{why}、{} に書いています({})", self.sites.defaults.logs.display(), Local::now().format("%Y/%m/%d %H:%M")));
        }
    }
    fn work(self: Arc<Self>, turn: u64) {
        let mut open: Option<(PathBuf, std::fs::File)> = None;
        loop {
            let mut s = self.lock();
            while s.rows.is_empty() {
                if s.turn != turn {
                    return;
                }
                s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if s.turn != turn {
                return;
            }
            let Some(row) = s.rows.pop_front() else { continue };
            let here = self.sites.logs();
            let folder = if s.gone.contains(&row.folder) && row.folder != here { here } else { row.folder.clone() };
            let lost = std::mem::take(&mut s.dropped);
            let began = Instant::now();
            s.busy = Some((began, folder.clone()));
            drop(s);
            if lost > 0 {
                let note = format_line(row.at, "packaging_tool", "WARNING", "", "", &format!("書き待ちが多すぎた・書けなかったので、{lost}行 捨てました"));
                let _ = self.write(&mut open, &folder, row.at, &note, None);
            }
            let done = self.write(&mut open, &folder, row.at, &row.line, row.entry.as_deref());
            let mut s = self.lock();
            if s.turn != turn {
                return;
            }
            let other = folder != self.sites.defaults.logs;
            match done {
                Err(_) if other => {
                    self.leave(&mut s, &folder, &format!("{} に書けなくなったので", folder.display()));
                    s.rows.push_front(Row { folder: self.sites.logs(), ..row });
                }
                _ if other && began.elapsed() >= SLOW_WRITE => {
                    let why = format!("{} への書き込みに {:.0}秒 かかったので(共有フォルダの応答が戻ったら、ログの面で出力先を保存し直してください)", folder.display(), began.elapsed().as_secs_f64());
                    self.leave(&mut s, &folder, &why);
                }
                _ => {}
            }
            s.busy = None;
            drop(s);
            self.changed.notify_all();
        }
    }
    fn write(&self, open: &mut Option<(PathBuf, std::fs::File)>, folder: &Path, at: NaiveDateTime, line: &str, entry: Option<&str>) -> std::io::Result<()> {
        let append = |p: &Path| std::fs::OpenOptions::new().create(true).append(true).open(p);
        let ready = || if folder == self.sites.defaults.logs { std::fs::create_dir_all(folder) } else if folder.is_dir() { Ok(()) } else { std::fs::create_dir(folder) };
        let path = folder.join(day_log(Local::now().date_naive(), &self.sites.pc));
        if open.as_ref().is_none_or(|o| o.0 != path) {
            ready()?;
            *open = Some((path.clone(), append(&path)?));
        }
        let text = format!("{line}\n").replace('\n', if cfg!(windows) { "\r\n" } else { "\n" });
        let wrote = open.as_mut().map_or(Ok(()), |o| o.1.write_all(text.as_bytes()));
        if wrote.is_err() {
            *open = None;
        }
        wrote?;
        if let Some(e) = entry {
            append(&folder.join(error_log(at, &self.sites.pc)))?.write_all(format!("{e}\n").as_bytes())?;
        }
        Ok(())
    }
    /// 書き終わるのを待つ(上限つき)
    pub fn flush(&self, limit: Duration) -> bool {
        let (s, t) = self.changed.wait_timeout_while(self.lock(), limit, |s| !s.rows.is_empty() || s.busy.is_some()).unwrap_or_else(|e| e.into_inner());
        drop(s);
        !t.timed_out()
    }
}
/// いまの操作に、画面の側の知らせを足した形
pub fn client_operation(page: &str) -> J {
    let mut op = log::current_operation().unwrap_or_else(|| json!({}));
    if let Some(o) = op.as_object_mut() {
        o.insert("client".into(), json!(true));
        o.insert("page".into(), json!(page));
        o.remove("input");
    }
    op
}
