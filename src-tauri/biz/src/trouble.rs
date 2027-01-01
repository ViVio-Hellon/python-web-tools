//! 画面の記録(設定の「ログ」)に何を出すかの決まり(元: `packaging_tool/trouble.py`)
//!
//! その日のログには全部書く。画面の記録には、人が何かしないといけないものだけ出す。
//! 同じ失敗は、続いているときに1件だけ(回数・最初に起きた時刻つき)。直ったら「直った」も1件
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use crate::log;

/// 「続いている」とみなすまで: この秒数たっても直らず、2回以上しくじったとき
pub const CONTINUE_SEC: f64 = 300.0;
pub const CONTINUE_COUNT: u64 = 2;
/// 続いたままのときに、もう一度だけ言う間隔
pub const REMIND_SEC: f64 = 6.0 * 3600.0;
const RECOVERED: &str = "直った";

struct Streak {
    what: String,
    first: f64,
    count: u64,
    noted: Option<f64>,
}
static STREAKS: LazyLock<Mutex<HashMap<String, Streak>>> = LazyLock::new(Mutex::default);
static ONCE: LazyLock<Mutex<HashMap<String, (f64, u64)>>> = LazyLock::new(Mutex::default);

pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}
fn when(at: f64) -> String {
    chrono::DateTime::from_timestamp(at as i64, 0).map(|d| d.with_timezone(&chrono::Local).format("%m/%d %H:%M").to_string()).unwrap_or_default()
}
/// しくじった。続いているときだけ画面の記録に1件出す(出したら true)
pub fn failed(name: &str, key: &str, kind: &str, what: &str, reason: &str, at: f64) -> bool {
    let said = {
        let mut all = STREAKS.lock().unwrap_or_else(|e| e.into_inner());
        let s = all.entry(key.into()).or_insert_with(|| Streak { what: what.into(), first: at, count: 0, noted: None });
        s.count += 1;
        let due = match s.noted {
            None => s.count >= CONTINUE_COUNT && at - s.first >= CONTINUE_SEC,
            Some(t) => at - t >= REMIND_SEC,
        };
        if !due {
            return false;
        }
        let again = s.noted.replace(at).is_some();
        format!("{what} が{}続いています: {}回・{} から({}分)。最後の理由: {reason}", if again { "まだ" } else { "" }, s.count, when(s.first), ((at - s.first) / 60.0).floor() as i64)
    };
    log::keep(name, kind, &said);
    true
}
/// うまくいった。画面に出していた失敗なら「直った」を1件出す(出したら true)
pub fn ok(name: &str, key: &str, at: f64) -> bool {
    let Some(s) = STREAKS.lock().unwrap_or_else(|e| e.into_inner()).remove(key).filter(|s| s.noted.is_some()) else { return false };
    log::keep(name, RECOVERED, &format!("直りました: {}({} から {}分・{}回しくじっていました)", s.what, when(s.first), ((at - s.first) / 60.0).floor() as i64, s.count));
    true
}
/// 自分の判断で共有を変えたことなどを言う。同じ `key` は `every` 秒に1件だけ画面に出し、あいだの回数は次に添える
pub fn once(name: &str, key: &str, kind: &str, message: &str, every: f64, at: f64) -> bool {
    let (show, skipped) = {
        let mut all = ONCE.lock().unwrap_or_else(|e| e.into_inner());
        let (last, skipped) = all.get(key).copied().unwrap_or((0.0, 0));
        let show = last == 0.0 || at - last >= every;
        all.insert(key.into(), if show { (at, 0) } else { (last, skipped + 1) });
        (show, skipped)
    };
    if show {
        log::keep(name, kind, &format!("{message}{}", if skipped > 0 { format!("(前に記録してから {skipped}回)") } else { String::new() }));
    } else {
        log::warn(name, message);
    }
    show
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 続いた失敗だけを1件出し_直ったら1件出す() {
        let f = |at| failed("t", "k", "送れない", "共有", "届かない", at);
        assert_eq!([0.0, 10.0, 299.0, 301.0, 400.0].map(|t| f(1000.0 + t)), [false, false, false, true, false]);
        assert!(f(1000.0 + 301.0 + REMIND_SEC));
        assert!(ok("t", "k", 30000.0) && !ok("t", "k", 30001.0));
        assert!(!f(40000.0) && !ok("t", "k", 40001.0), "1回きりは出さない");
    }
    #[test]
    fn 同じ知らせは間を空ける() {
        assert_eq!([10.0, 20.0, 3700.0].map(|t| once("t", "o", "重複", "消した", 3600.0, t)), [true, false, true]);
    }
}
