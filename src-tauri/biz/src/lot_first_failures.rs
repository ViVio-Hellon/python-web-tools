//! 仕掛台帳の第1パスが続けて読めなかった回数(土2。元: `packaging_tool/lot_first_failures.py`。VER4.9.9)。
//!
//! 現場の決め:「3回続けて無ければ第2パスへ」。1回と数えるのは前に数えてから 60 秒たってから
//! (上流がファイルを置き換える数秒のあいだに3回に届かないように)。時刻は呼ぶ側が渡す(試験で決められるように)

use rusqlite::{params, Connection, OptionalExtension};

use crate::log;

const NAME: &str = "packaging_tool.lot_first_failures";
pub const TABLE: &str = "仕掛台帳_1つ目の失敗";
pub const THRESHOLD: i64 = 3;
pub const GAP_SEC: i64 = 60;

pub fn ensure(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS \"{TABLE}\" (表 TEXT PRIMARY KEY, 回数 INTEGER NOT NULL DEFAULT 0, \
         最初 TEXT NOT NULL DEFAULT '', 最後 TEXT NOT NULL DEFAULT '', 理由 TEXT NOT NULL DEFAULT '')"))
}

/// "YYYY-MM-DD HH:MM:SS" → 1970 からの秒。読めなければ None
pub fn parse_time(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() != 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b' ' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| text.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let mdays = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&mo) || d < 1 || d > mdays[(mo - 1) as usize] || h > 23 || mi > 59 || s > 59 || y < 1 {
        return None;
    }
    // 日数(1970-01-01 から)
    let (yy, mm) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

/// 読めなかった。(続けての回数, 今回1回と数えたか)。`now` は "YYYY-MM-DD HH:MM:SS"
pub fn failed(conn: &Connection, table: &str, why: &str, now: &str) -> rusqlite::Result<(i64, bool)> {
    ensure(conn)?;
    let row: Option<(i64, String, String)> = conn
        .query_row(&format!("SELECT 回数, 最初, 最後 FROM \"{TABLE}\" WHERE 表 = ?"), [table], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    if let Some((count, _, last)) = &row {
        if *count > 0 && !last.is_empty() {
            let since = match (parse_time(now), parse_time(last)) {
                (Some(a), Some(b)) => a - b,
                _ => GAP_SEC,
            };
            if (0..GAP_SEC).contains(&since) {
                return Ok((*count, false));
            }
        }
    }
    let count = row.as_ref().map_or(0, |r| r.0) + 1;
    let first = match &row {
        Some((c, f, _)) if *c > 0 && !f.is_empty() => f.clone(),
        _ => now.to_string(),
    };
    conn.execute(
        &format!("INSERT OR REPLACE INTO \"{TABLE}\" (表, 回数, 最初, 最後, 理由) VALUES (?,?,?,?,?)"),
        params![table, count, first, now, why],
    )?;
    log::warn(NAME, &format!("{table}: 仕掛台帳の1つ目を読めません({count}回続けて): {why}"));
    Ok((count, true))
}

pub fn succeeded(conn: &Connection, table: &str) -> rusqlite::Result<()> {
    ensure(conn)?;
    conn.execute(&format!("DELETE FROM \"{TABLE}\" WHERE 表 = ?"), [table]).map(|_| ())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub table: String,
    pub count: i64,
    pub since: String,
    pub last: String,
    pub why: String,
    pub second_used: bool,
}

pub fn current(conn: &Connection) -> Vec<Item> {
    let read = || -> rusqlite::Result<Vec<Item>> {
        ensure(conn)?;
        let mut stmt = conn.prepare(&format!("SELECT 表, 回数, 最初, 最後, 理由 FROM \"{TABLE}\" WHERE 回数 > 0 ORDER BY 表"))?;
        let rows = stmt.query_map([], |r| {
            let count: i64 = r.get(1)?;
            Ok(Item { table: r.get(0)?, count, since: r.get(2)?, last: r.get(3)?, why: r.get(4)?, second_used: count >= THRESHOLD })
        })?;
        rows.collect()
    };
    read().unwrap_or_default()
}

pub fn note(item: &Item) -> String {
    if item.second_used {
        return format!(
            "{}: 第1パスが {}回続けて読めていません({} から。{})。手元に無いロット・受注だけを第2パスから足しています(手元は入れ替えていません)",
            item.table, item.count, item.since, item.why);
    }
    format!(
        "{}: 第1パスが {}回続けて読めていません({} から。{})。第2パスはまだ使っていません({THRESHOLD}回続いたら、手元に無い分だけ第2パスから足します)",
        item.table, item.count, item.since, item.why)
}
