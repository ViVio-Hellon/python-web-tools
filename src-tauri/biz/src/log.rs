//! ログへの1行。どこへ書くかは土4(`logs.rs`)が決める。決めるまでは捨てる(Python の試験と同じ静かさ)

use std::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
}

impl Level {
    /// Python の logging と同じ名前(ログの1行に出す)
    pub fn name(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
        }
    }
}

type Sink = Box<dyn Fn(&str, Level, &str) + Send + Sync>;
static SINK: RwLock<Option<Sink>> = RwLock::new(None);

/// 書く先を決める(None で捨てる)
pub fn set_sink(sink: Option<Sink>) {
    *SINK.write().unwrap_or_else(|e| e.into_inner()) = sink;
}

// ------------------------------------------------------------------ 覗く(計算の途中の記録を、画面のログにも出す)
thread_local! {
    static WATCH: std::cell::RefCell<Option<Vec<(String, String)>>> = const { std::cell::RefCell::new(None) };
}
/// この仕事のあいだの記録の写し(名前・文)も返す。書く先へはいつもどおり出す
pub fn watch<T>(work: impl FnOnce() -> T) -> (T, Vec<(String, String)>) {
    WATCH.with(|w| *w.borrow_mut() = Some(Vec::new()));
    let out = work();
    (out, WATCH.with(|w| w.borrow_mut().take()).unwrap_or_default())
}

pub fn write(name: &str, level: Level, message: &str) {
    WATCH.with(|w| if let Some(list) = w.borrow_mut().as_mut() { list.push((name.into(), message.into())) });
    if gather(serde_json::json!({"note": "log", "name": name, "level": level.name(), "message": message})) {
        return;
    }
    if let Some(sink) = SINK.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        sink(name, level, message);
    }
}

pub fn debug(name: &str, message: &str) {
    write(name, Level::Debug, message);
}
pub fn info(name: &str, message: &str) {
    write(name, Level::Info, message);
}
pub fn warn(name: &str, message: &str) {
    write(name, Level::Warning, message);
}
pub fn error(name: &str, message: &str) {
    write(name, Level::Error, message);
}

// ------------------------------------------------------------------ 集める(Python に頼まれた仕事の記録を、答えに添えて返す)
thread_local! {
    static COLLECT: std::cell::RefCell<Option<Vec<serde_json::Value>>> = const { std::cell::RefCell::new(None) };
}

fn gather(v: serde_json::Value) -> bool {
    COLLECT.with(|c| match c.borrow_mut().as_mut() {
        Some(list) => {
            list.push(v);
            true
        }
        None => false,
    })
}

/// この仕事のあいだの記録を集めて返す(集めた分は書く先へは出さない)
pub fn collect<T>(work: impl FnOnce() -> T) -> (T, Vec<serde_json::Value>) {
    COLLECT.with(|c| *c.borrow_mut() = Some(Vec::new()));
    let out = work();
    (out, COLLECT.with(|c| c.borrow_mut().take()).unwrap_or_default())
}

/// `trouble.once`(自分の判断で共有を変えた・守りが効かない、など。同じ `key` は `every` 秒に1件だけ画面に出す)
pub fn once(name: &str, key: &str, kind: &str, message: &str, every: f64) {
    if !gather(serde_json::json!({"note": "once", "name": name, "key": key, "kind": kind, "message": message, "every": every})) {
        warn(name, message);
    }
}

/// `trouble.failed`(しくじった。続いているときだけ画面に出す)
pub fn failed(name: &str, key: &str, kind: &str, what: &str, reason: &str) {
    if !gather(serde_json::json!({"note": "failed", "name": name, "key": key, "kind": kind, "what": what, "reason": reason})) {
        warn(name, &format!("{what} ができません: {reason}"));
    }
}

/// `trouble.ok`(うまくいった。続いていた失敗なら「直った」を出す)
pub fn ok(name: &str, key: &str) {
    gather(serde_json::json!({"note": "ok", "name": name, "key": key}));
}
