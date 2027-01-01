//! 選定ログ(画面の「選定ログ」。元: `packaging_tool/user_log.py`)
//!
//! - 新しいほうから 5000 行まで覚える。書く先(日ごとのファイル)は `sink`
//! - `area` はその行がどの欄の仕事か(パレット・ボード)。仕事の入口で付け、終わったら戻す
use std::collections::VecDeque;

use serde_json::{json, Value as J};

pub const MAX_ENTRIES: usize = 5000;
/// 「却下」の行を画面に出す数(続きは数だけ)
pub const REJECT_LIMIT: usize = 10;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    pub text: String,
    pub emphasis: bool,
    pub seq: u64,
    pub at: String,
    pub login_id: String,
    pub pc_name: String,
    pub area: String,
}

impl Line {
    pub fn to_json(&self) -> J {
        json!({"text": self.text, "emphasis": self.emphasis, "seq": self.seq, "at": self.at, "login_id": self.login_id, "pc_name": self.pc_name, "area": self.area})
    }
}

type Sink = Box<dyn Fn(&Line) + Send>;

#[derive(Default)]
pub struct UserLog {
    pub entries: VecDeque<Line>,
    pub last_seq: u64,
    /// 書いた人(ログインID・PC名)
    pub who: (String, String),
    pub area: String,
    pub sink: Option<Sink>,
}

impl UserLog {
    pub fn log(&mut self, text: impl Into<String>) {
        self.put(text.into(), false);
    }
    /// 太字で出す行
    pub fn strong(&mut self, text: impl Into<String>) {
        self.put(text.into(), true);
    }
    fn put(&mut self, text: String, emphasis: bool) {
        self.last_seq += 1;
        let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let line = Line { text, emphasis, seq: self.last_seq, at, login_id: self.who.0.clone(), pc_name: self.who.1.clone(), area: self.area.clone() };
        // 溢れて先頭を捨てた回は、Python もファイルへは書かない
        if self.entries.len() >= MAX_ENTRIES {
            self.entries.pop_front();
        } else if let Some(sink) = &self.sink {
            sink(&line);
        }
        self.entries.push_back(line);
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    /// 欄の名前を付けて動かす(終わったら元へ)
    pub fn within<T>(&mut self, area: &str, work: impl FnOnce(&mut Self) -> T) -> T {
        let before = std::mem::replace(&mut self.area, area.into());
        let out = work(self);
        self.area = before;
        out
    }
}

/// 数を絞って出す行(除外の理由など)
pub struct Rejects {
    shown: usize,
    hidden: usize,
}
impl Rejects {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Rejects { shown: 0, hidden: 0 }
    }
    pub fn log(&mut self, to: &mut UserLog, text: String) {
        if self.shown < REJECT_LIMIT {
            to.log(text);
            self.shown += 1;
        } else {
            self.hidden += 1;
        }
    }
    pub fn flush(&mut self, to: &mut UserLog, label: &str) {
        if self.hidden > 0 {
            to.log(format!("  …ほか{}件を{label}(表示は先頭{REJECT_LIMIT}件まで)", self.hidden));
            self.hidden = 0;
        }
    }
}

/// 計算の途中の記録(`log::watch` で見たもの)を画面のログへ写す。`names` のロガーとその下だけ
pub fn bridge(to: &mut UserLog, names: &[&str], lines: &[(String, String)]) {
    let mut rejects = Rejects::new();
    for (name, text) in lines {
        if !names.iter().any(|n| name.strip_prefix(n).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))) {
            continue;
        }
        if text.contains("却下") {
            rejects.log(to, format!("  {text}"));
        } else {
            rejects.flush(to, "却下");
            to.log(format!("  {text}"));
        }
    }
    rejects.flush(to, "却下");
}
