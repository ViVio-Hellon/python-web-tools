//! 裏で動いている仕事と、いま何をしているか(画面の帯に出す。元: `work_status.py`)
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use pt_biz::floor_plan::round;
use serde_json::{json, Value as J};

/// これより短い仕事は出さない
const SHOW_AFTER_SEC: f64 = 2.0;

struct Item {
    id: u64,
    name: String,
    started: Instant,
    step: String,
    count: Option<(i64, i64)>,
    step_started: Instant,
}
#[derive(Default)]
pub struct Works {
    items: Mutex<Vec<Item>>,
    next: AtomicU64,
}
thread_local! {
    static CURRENT: Cell<u64> = const { Cell::new(0) };
}
/// 仕事の間だけ持つ。離すと終わる
pub struct Doing<'a> {
    works: &'a Works,
    id: u64,
}
impl Drop for Doing<'_> {
    fn drop(&mut self) {
        if self.id != 0 {
            CURRENT.set(0);
            self.works.lock().retain(|i| i.id != self.id);
        }
    }
}
impl Works {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Item>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// 仕事を始める。同じ流れの中でもう始まっていれば、その段として出す
    pub fn work(&self, name: &str) -> Doing<'_> {
        if CURRENT.get() != 0 {
            self.step(name, None);
            return Doing { works: self, id: 0 };
        }
        let (id, now) = (self.next.fetch_add(1, Ordering::SeqCst) + 1, Instant::now());
        self.lock().push(Item { id, name: name.into(), started: now, step: String::new(), count: None, step_started: now });
        CURRENT.set(id);
        Doing { works: self, id }
    }
    pub fn step(&self, text: &str, count: Option<(i64, i64)>) {
        let id = CURRENT.get();
        if let Some(i) = self.lock().iter_mut().find(|i| id != 0 && i.id == id) {
            (i.step, i.count, i.step_started) = (text.into(), count, Instant::now());
        }
    }
    /// 帯に出す1行ずつ
    pub fn lines(&self) -> Vec<String> {
        self.snapshot().iter().map(|i| {
            let (t, n) = (|k: &str| i[k].as_str().unwrap_or(""), |k: &str| i[k].as_i64().unwrap_or(0));
            let step = if t("step").is_empty() { String::new() } else { format!(" ── {}{}", t("step"), if n("total") != 0 { format!("({}/{})", n("done"), n("total")) } else { String::new() }) };
            format!("{}{step}・{}秒", t("name"), i["elapsed_sec"].as_f64().unwrap_or(0.0) as i64)
        }).collect()
    }
    pub fn snapshot(&self) -> Vec<J> {
        self.lock().iter().filter(|i| i.started.elapsed().as_secs_f64() >= SHOW_AFTER_SEC).map(|i| json!({
            "name": i.name, "step": i.step, "done": i.count.map(|c| c.0), "total": i.count.map(|c| c.1), "detail": "",
            "elapsed_sec": round(i.started.elapsed().as_secs_f64(), 1), "step_sec": round(i.step_started.elapsed().as_secs_f64(), 1)
        })).collect()
    }
}
