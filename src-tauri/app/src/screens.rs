//! いま使っているタブ(元: `screen_lock.py`)と、誰も見ていないときの自動終了(元: `idle_exit.py`)
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pt_biz::log;

pub const HEADER: &str = "x-screen-id";

#[derive(Default)]
pub struct Screens(Mutex<Option<String>>);

fn head(s: &str) -> String {
    s.chars().take(8).collect()
}
pub fn hex(bytes: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    // 起動ごとに違う種(OS の乱数)を使う標準の HashMap の仕組みで足りる: 画面を見分ける番号で、秘密ではない
    let mut out = String::new();
    while out.len() < bytes * 2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        out += &format!("{:016x}", h.finish());
    }
    out.truncate(bytes * 2);
    out
}

impl Screens {
    /// 画面を開いた。このタブがいまのタブになる
    pub fn for_request(&self, sent: &str) -> String {
        let id = if sent.trim().is_empty() { hex(16) } else { sent.trim().to_string() };
        let before = self.0.lock().unwrap_or_else(|e| e.into_inner()).replace(id.clone());
        if let Some(b) = before.filter(|b| *b != id) {
            log::info("screen_lock", &format!("使う画面が替わりました: {} → {}", head(&b), head(&id)));
        }
        id
    }
    pub fn is_active(&self, id: &str) -> bool {
        id.is_empty() || self.0.lock().unwrap_or_else(|e| e.into_inner()).as_deref().is_none_or(|a| a == id)
    }
    pub fn release(&self, id: &str) {
        let mut a = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if a.as_deref() == Some(id) {
            *a = None;
            log::info("screen_lock", &format!("使っていた画面が閉じました: {}", head(id)));
        }
    }
}

const IDLE: Duration = Duration::from_secs(180);
const HIDDEN: Duration = Duration::from_secs(12 * 3600);
const GRACE: Duration = Duration::from_secs(8);
pub const TICK: Duration = Duration::from_secs(2);
/// これより長く止まっていたらスリープとみなす
const SLEEP: f64 = 32.0;
pub const CLOSED: &str = "画面が閉じられました";

struct Seen {
    at: Instant,
    hidden: bool,
    leaving: Option<Instant>,
}
#[derive(Default)]
struct Watch {
    on: bool,
    screens: HashMap<String, Seen>,
    ever: bool,
    resumed: Option<Instant>,
}
/// 見張りを始めるまでは、心拍を受けても何もしない
#[derive(Default)]
pub struct Idle(Mutex<Watch>);

fn name(s: &str) -> &str {
    if s.is_empty() { "-" } else { s }
}
const LOG: &str = "idle_exit";

impl Idle {
    fn w(&self) -> std::sync::MutexGuard<'_, Watch> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn watching(&self) -> bool {
        self.w().on
    }
    pub fn start(&self) {
        self.w().on = true;
        log::info(LOG, "自動終了の見張りを始めました(無通信 180秒 / 閉じたら 8秒 / 裏に回った画面は落とさない)");
    }
    pub fn beat(&self, screen: &str, visible: Option<bool>) {
        self.note(screen, visible, false)
    }
    pub fn hidden(&self, screen: &str) {
        self.note(screen, Some(false), true)
    }
    fn note(&self, screen: &str, visible: Option<bool>, keep_leaving: bool) {
        let mut w = self.w();
        if !w.on {
            return;
        }
        w.ever = true;
        let now = Instant::now();
        let s = w.screens.entry(screen.into()).or_insert(Seen { at: now, hidden: false, leaving: None });
        s.at = now;
        if !keep_leaving {
            s.leaving = None;
        }
        if let Some(v) = visible.filter(|v| s.hidden == *v) {
            s.hidden = !v;
            log::info(LOG, &format!("画面が{}になりました({})", if v { "表" } else { "裏" }, name(screen)));
        }
    }
    pub fn resumed(&self, screen: &str, gap: f64, visible: bool) {
        if gap > 0.0 {
            log::info(LOG, &format!("画面がスリープなどから戻りました({gap:.0}秒 止まっていた / {})", name(screen)));
        }
        self.beat(screen, Some(visible));
    }
    pub fn leaving(&self, screen: &str) {
        let mut w = self.w();
        if !w.ever {
            return;
        }
        let now = Instant::now();
        w.screens.entry(screen.into()).or_insert(Seen { at: now, hidden: false, leaving: None }).leaving = Some(now);
        let others = w.screens.iter().filter(|(k, v)| !k.is_empty() && *k != screen && v.leaving.is_none()).count();
        log::info(LOG, &if others > 0 { format!("画面が1つ閉じました(ほかに {others} つ開いています)") } else { "画面が閉じました。8秒 待って終了します".into() });
    }
    /// 見張りの1回(前の回からの秒を、時計と経過の両方で渡す)。終わってよければ理由
    pub fn tick(&self, wall: f64, mono: f64) -> Option<&'static str> {
        let mut w = self.w();
        let now = Instant::now();
        let gap = wall.max(mono).max((wall - mono).abs());
        if gap >= SLEEP {
            w.resumed = Some(now);
            log::info(LOG, &format!("スリープから戻ったようです({gap:.0}秒 止まっていた)。画面が戻るのを 180秒 待ちます"));
        }
        if !w.ever || w.resumed.is_some_and(|t| now - t < IDLE) {
            return None;
        }
        let keyed = w.screens.keys().any(|k| !k.is_empty());
        let (mut closed, mut alive) = (false, false);
        w.screens.retain(|key, s| {
            if let Some(t) = s.leaving {
                if now - t < GRACE {
                    alive = true;
                    return true;
                }
                closed = true;
                return false;
            }
            let limit = if s.hidden { HIDDEN } else if !key.is_empty() || !keyed { IDLE } else { GRACE };
            alive |= now - s.at < limit;
            true
        });
        if alive {
            return None;
        }
        Some(if closed { CLOSED } else { "180秒 心拍がありません" })
    }
}
