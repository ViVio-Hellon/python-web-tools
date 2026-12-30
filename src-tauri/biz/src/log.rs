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

pub fn write(name: &str, level: Level, message: &str) {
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
