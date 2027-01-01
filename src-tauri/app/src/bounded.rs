//! 共有フォルダを見に行く仕事を、画面の要求の中で待ちすぎない(元: `bounded.py`)。
//! 仕事は背景の1本だけ。同じ仕事を同時に2本走らせず、待つのは上限まで
use std::any::Any;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pt_biz::log;

const NAME: &str = "packaging_tool.bounded";

/// 画面の要求が待つ上限(秒)。試験機だけ、環境変数でまとめて長くできる
pub fn wait_seconds(default: f64) -> f64 {
    std::env::var("PACKAGING_TOOL_WAIT_SEC").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite()).map_or(default, |v| v.max(default))
}

/// 待った結果
pub struct Outcome<T> {
    /// 待っているあいだに終わったか
    pub done: bool,
    pub value: Option<Result<T, String>>,
    /// 前の回で、待つのをやめたあとに終わっていた結果(まだ誰にも渡していない)
    pub late: Option<T>,
}
struct State<T> {
    round: u64,
    running: bool,
    value: Option<Result<T, String>>,
    abandoned: bool,
    late: Option<T>,
}
pub struct Flight<T> {
    name: &'static str,
    state: Mutex<State<T>>,
    ended: Condvar,
}
impl<T: Clone + Send + 'static> Flight<T> {
    pub fn new(name: &'static str) -> Arc<Flight<T>> {
        Arc::new(Flight { name, state: Mutex::new(State { round: 0, running: false, value: None, abandoned: false, late: None }), ended: Condvar::new() })
    }
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn take_late(&self) -> Option<T> {
        self.lock().late.take()
    }
    /// 始めて(走っていればそれに乗って)`wait` 秒まで待つ。`busy` は、もう走っていたときに待つ秒数
    pub fn run(self: &Arc<Self>, wait: f64, busy: Option<f64>, work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Outcome<T> {
        let mut s = self.lock();
        let (late, already) = (s.late.take(), s.running);
        if !already {
            s.round += 1;
            (s.running, s.value, s.abandoned) = (true, None, false);
            let me = self.clone();
            let began = std::thread::Builder::new().name(format!("bg-{}", self.name)).spawn(move || me.work(work));
            if let Err(x) = began {
                s.running = false;
                return Outcome { done: true, value: Some(Err(x.to_string())), late };
            }
        }
        let round = s.round;
        let wait = Duration::from_secs_f64(busy.filter(|_| already).unwrap_or(wait).max(0.0));
        let (mut s, _) = self.ended.wait_timeout_while(s, wait, |s| s.running && s.round == round).unwrap_or_else(|e| e.into_inner());
        if s.running && s.round == round {
            s.abandoned = true;
            return Outcome { done: false, value: None, late };
        }
        Outcome { done: true, value: if s.round == round { s.value.clone() } else { None }, late }
    }
    /// 走っている1本が終わるのを `wait` 秒まで待つ(始めはしない)
    pub fn wait_idle(&self, wait: f64) {
        let s = self.lock();
        let _ = self.ended.wait_timeout_while(s, Duration::from_secs_f64(wait.max(0.0)), |s| s.running);
    }
    fn work(&self, work: impl FnOnce() -> Result<T, String>) {
        let began = Instant::now();
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|p| Err(panic_text(p.as_ref())));
        if let Err(m) = &got {
            log::warn(NAME, &format!("{}: 背景の仕事が失敗しました: {m}", self.name));
        }
        let mut s = self.lock();
        let abandoned = s.abandoned;
        if let (true, Ok(v)) = (abandoned, &got) {
            s.late = Some(v.clone());
        }
        (s.running, s.value) = (false, Some(got));
        drop(s);
        self.ended.notify_all();
        if abandoned {
            log::info(NAME, &format!("{}: 背景で {:.1}秒 かかって終わりました(画面は待たずに出しています)", self.name, began.elapsed().as_secs_f64()));
        }
    }
}
pub fn panic_text(p: &(dyn Any + Send)) -> String {
    p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "予期しない終わり方".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn 待ちきれなければ手元で進み_終わりは次の人へ渡る() {
        let f = Flight::<i32>::new("試験");
        let got = f.run(0.02, None, || {
            std::thread::sleep(Duration::from_millis(150));
            Ok(7)
        });
        assert!(!got.done && got.value.is_none());
        let n = Arc::new(AtomicUsize::new(0));
        let m = n.clone();
        let again = f.run(5.0, None, move || {
            m.fetch_add(1, Ordering::SeqCst);
            Ok(8)
        });
        assert_eq!((again.value, n.load(Ordering::SeqCst)), (Some(Ok(7)), 0), "走っている1本に乗る");
        assert_eq!(f.take_late(), Some(7));
        assert_eq!(f.take_late(), None);
    }
    #[test]
    fn 落ちた仕事は誤りとして返り_次は走れる() {
        let f = Flight::<i32>::new("試験");
        assert_eq!(f.run(5.0, None, || panic!("だめ")).value, Some(Err("だめ".into())));
        assert_eq!(f.run(5.0, None, || Ok(1)).value, Some(Ok(1)));
    }
}
