//! 外枠の記録(`logs\shell.log`)。Python のログとは別のファイルにする
//! (Microsoft Store の Python はローカル領域を別の場所に置き換えるので、同じファイルへは書かない)。
//! **URL の「?」以降と合言葉は書かない。** 書けなくても止まらない。

use std::io::Write;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 1024 * 1024;
static LOCK: Mutex<()> = Mutex::new(());

/// 日本の時刻(UTC+9)で「2026-12-28 09:15:02」
fn stamp(secs: u64) -> String {
    let t = secs + 9 * 3600;
    let (days, rest) = ((t / 86400) as i64, t % 86400);
    // 日数 → 年月日(グレゴリオ暦)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60)
}

pub fn info(text: &str) {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = crate::config::local_root().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("shell.log");
    if std::fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("shell.log.1"));
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let line = format!("{} [{}] {}\n", stamp(now), std::process::id(), text.replace('\n', " / "));
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn 日本の時刻で書く() {
        assert_eq!(super::stamp(0), "1970-01-01 09:00:00");
        assert_eq!(super::stamp(1_709_132_399), "2024-02-28 23:59:59");
        assert_eq!(super::stamp(1_709_132_400), "2024-02-29 00:00:00");
    }
}
