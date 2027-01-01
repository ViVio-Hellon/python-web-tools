//! 返らない操作を記録に残す(元: `packaging_tool/stall_watch.py`。呼び出しの並びは Rust では取れないので書かない)
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pt_biz::log;
use serde_json::Value as J;

const NAME: &str = "packaging_tool.stall_watch";
const STALL: Duration = Duration::from_secs(20);
pub const CHECK: Duration = Duration::from_secs(5);
const CROWD: usize = 4;

struct One {
    label: String,
    began: Instant,
    told: bool,
    op: J,
}
#[derive(Default)]
struct Held {
    next: u64,
    active: HashMap<u64, One>,
    crowd_told: bool,
}
#[derive(Default)]
pub struct Stall(Mutex<Held>);
pub struct Going<'a>(&'a Stall, u64);
impl Drop for Going<'_> {
    fn drop(&mut self) {
        self.0.lock().active.remove(&self.1);
    }
}
impl Stall {
    fn lock(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// 操作が始まった。返した物を捨てたら終わり
    pub fn begin(&self, label: String, op: J) -> Going<'_> {
        let mut h = self.lock();
        h.next += 1;
        let id = h.next;
        h.active.insert(id, One { label, began: Instant::now(), told: false, op });
        Going(self, id)
    }
    /// 1回見て回る。書いた件数を返す
    pub fn check(&self, now: Instant) -> usize {
        let mut h = self.lock();
        let late = |o: &One| now.saturating_duration_since(o.began);
        let mut report = Vec::new();
        for o in h.active.values_mut().filter(|o| !o.told && late(o) >= STALL) {
            o.told = true;
            report.push((o.label.clone(), late(o), o.op.clone()));
        }
        let stuck: Vec<String> = h.active.values().filter(|o| late(o) >= STALL).map(|o| o.label.clone()).collect();
        let crowd = stuck.len() > CROWD && !h.crowd_told;
        h.crowd_told = stuck.len() > CROWD;
        drop(h);
        for (label, took, op) in &report {
            log::operation(op.clone(), || log::keep(NAME, "返らない操作", &format!("要求が {:.0}秒 返っていません: {label}", took.as_secs_f64())));
        }
        if crowd {
            log::warn(NAME, &format!("返らない要求が {}件 あります(受付がふさがりかけています): {}", stuck.len(), stuck.join(" / ")));
        }
        report.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 返らない操作は1度だけ書く() {
        let s = Stall::default();
        let a = s.begin("GET /a".into(), J::Null);
        let later = Instant::now() + Duration::from_secs(21);
        assert_eq!((s.check(Instant::now()), s.check(later), s.check(later)), (0, 1, 0));
        drop(a);
        assert!(s.lock().active.is_empty());
    }
}
