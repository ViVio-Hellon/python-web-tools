//! ボード使用実績(元: `packaging_tool/board_usage.py`)。
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::floor_plan::round;
use crate::log;
use crate::pallet_fit::size;
use crate::placement::Placed;
use crate::pynum::{repr, Value};
use crate::sqlite_toolkit::{fetch_all, insert_record, now_db_string, Retry, Row};

const NAME: &str = "packaging_tool.board_usage";
pub const TABLE: &str = "ボード使用実績";
const BOARDS_ONLY: &str = "ボード幅 > 0 AND ボード丈 > 0 AND COALESCE(ボードタイプ, '') <> '拠点'";

fn rows(conn: &Connection, sql: &str, args: &[Value], caller: &str) -> Vec<Row> {
    fetch_all(conn, sql, args, caller, Retry::default()).unwrap_or_default()
}

pub struct Used<'a> {
    pub board_type: &'a str,
    pub product: (i64, i64),
    pub palette: (i64, i64),
    pub lot: &'a str,
}

/// 置いた板を記録する(切った物は元の寸法で数え、切ったあとの寸法も残す)。返すのは枚数
pub fn record(conn: &Connection, placed: &[Placed], u: &Used) -> i64 {
    if placed.is_empty() {
        return 0;
    }
    let listed: HashSet<(i64, i64)> = rows(conn, "SELECT ボード幅, ボード丈 FROM BoardMaster WHERE ボードタイプ = ?", &[u.board_type.into()], "board_usage._listed_sizes").iter().map(|r| (size(r.get("ボード幅")), size(r.get("ボード丈")))).collect();
    let mut counts: Vec<(((i64, i64), (i64, i64)), i64)> = vec![];
    for b in placed {
        let or = |a: i64, b: i64| if a != 0 { a } else { b };
        let taken = (or(b.original_width, b.width), or(b.original_length, b.length));
        let cut = if (b.width, b.length) != taken { (b.width, b.length) } else { (0, 0) };
        let flipped = (taken.1, taken.0);
        let key = (if !listed.contains(&taken) && listed.contains(&flipped) { flipped } else { taken }, cut);
        match counts.iter_mut().find(|(k, _)| *k == key) {
            Some((_, n)) => *n += 1,
            None => counts.push((key, 1)),
        }
    }
    let now = now_db_string();
    for ((taken, cut), n) in &counts {
        insert_record(conn, TABLE, &[("ボード幅", taken.0.into()), ("ボード丈", taken.1.into()), ("ボードタイプ", u.board_type.into()), ("枚数", (*n).into()), ("切断後幅", cut.0.into()), ("切断後丈", cut.1.into()),
            ("製品幅", u.product.0.into()), ("製品丈", u.product.1.into()), ("パレット幅", u.palette.0.into()), ("パレット丈", u.palette.1.into()), ("ロット番号", u.lot.into()), ("使用日時", now.as_str().into())], Retry::default());
    }
    let total = counts.iter().map(|(_, n)| n).sum();
    log::info(NAME, &format!("board_usage.record_usage: {}種類 計{total}枚 (タイプ={} 製品={}×{} パレット={}×{} ロット={})", counts.len(), u.board_type, u.product.0, u.product.1, u.palette.0, u.palette.1, if u.lot.is_empty() { "—" } else { u.lot }));
    total
}

/// 画面の使用実績の一覧(幅・丈・種別ごと)
pub fn list(conn: &Connection) -> Vec<(i64, i64, String, i64, String)> {
    rows(conn, &format!("SELECT ボード幅, ボード丈, ボードタイプ,        SUM(枚数) AS 枚数, MAX(使用日時) AS 最終使用日時 FROM {TABLE} GROUP BY ボード幅, ボード丈, ボードタイプ ORDER BY 枚数 DESC, 最終使用日時 DESC"), &[], "board_usage.list_usage").iter()
        .map(|r| (size(r.get("ボード幅")), size(r.get("ボード丈")), r.get("ボードタイプ").text_or_empty(), size(r.get("枚数")), r.get("最終使用日時").text_or_empty())).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Popular {
    pub width: i64,
    pub length: i64,
    pub board_type: String,
    pub sheets: i64,
    pub times: i64,
    pub share: f64,
    pub last: String,
}
pub struct Popularity {
    pub rows: Vec<Popular>,
    pub total: i64,
    /// 一覧(ボードマスタ)に無い寸法
    pub unlisted: Vec<Popular>,
}

/// よく使うボードの並び
pub fn popularity(conn: &Connection, board_type: &str) -> Popularity {
    let args: Vec<Value> = if board_type.is_empty() { vec![] } else { vec![board_type.into()] };
    let only = |lead: &str| if board_type.is_empty() { String::new() } else { format!("{lead} ボードタイプ = ?") };
    let key = |r: &Row| (size(r.get("ボード幅")), size(r.get("ボード丈")), r.get("ボードタイプ").text_or_empty());
    let listed = rows(conn, &format!("SELECT ボード幅, ボード丈, ボードタイプ FROM BoardMaster WHERE {BOARDS_ONLY} {} ORDER BY ボードタイプ, ボード幅, ボード丈", only("AND")), &args, "board_usage.popularity.listed");
    let used = rows(conn, &format!("SELECT ボード幅, ボード丈, ボードタイプ,        SUM(枚数) AS 枚数, COUNT(*) AS 回数,        MAX(使用日時) AS 最終使用日時 FROM {TABLE} {} GROUP BY ボード幅, ボード丈, ボードタイプ", only("WHERE")), &args, "board_usage.popularity.used");
    let total: i64 = used.iter().map(|r| size(r.get("枚数"))).sum();
    let make = |k: &(i64, i64, String), hit: Option<&Row>| {
        let sheets = hit.map_or(0, |r| size(r.get("枚数")));
        let share = if total != 0 { round(sheets as f64 * 100.0 / total as f64, 1) } else { 0.0 };
        Popular { width: k.0, length: k.1, board_type: k.2.clone(), sheets, times: hit.map_or(0, |r| size(r.get("回数"))), share, last: hit.map_or(String::new(), |r| r.get("最終使用日時").text_or_empty()) }
    };
    let by: HashMap<_, _> = used.iter().map(|r| (key(r), r)).collect();
    let mut seen = HashSet::new();
    let mut out: Vec<Popular> = listed.iter().map(key).filter(|k| seen.insert(k.clone())).map(|k| make(&k, by.get(&k).copied())).collect();
    out.sort_by(|a, b| (-a.sheets, &a.board_type, a.width, a.length).cmp(&(-b.sheets, &b.board_type, b.width, b.length)));
    let mut unlisted: Vec<Popular> = used.iter().map(|r| (key(r), r)).filter(|(k, _)| !seen.contains(k)).map(|(k, r)| make(&k, Some(r))).collect();
    unlisted.sort_by_key(|r| -r.sheets);
    Popularity { rows: out, total, unlisted }
}

/// まだ共有へ送れていない枚数
pub fn unsent_sheets(conn: &Connection) -> i64 {
    let specs = crate::writeback::specs();
    let Some(spec) = specs.iter().find(|s| s.sqlite_table == TABLE) else { return 0 };
    crate::writeback::pending_rows(conn, spec, true).map_or(0, |rows| rows.iter().map(|r| size(r.get("枚数"))).sum())
}

pub fn board_types(conn: &Connection) -> Vec<String> {
    rows(conn, &format!("SELECT DISTINCT ボードタイプ FROM BoardMaster WHERE ボードタイプ <> '' AND {BOARDS_ONLY} ORDER BY ボードタイプ"), &[], "board_usage.board_types").iter().map(|r| r.get("ボードタイプ").text_or_empty()).collect()
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.into() }
}
/// 表計算で開ける形で書き出す(置き場はその場のフォルダ)
pub fn write_csv(conn: &Connection, folder: &Path, board_type: &str) -> std::io::Result<PathBuf> {
    let got = popularity(conn, board_type);
    let mut text = String::from("\u{feff}区分,種別,幅,丈,枚数,回数,割合(%),最終使用\r\n");
    for (kind, list) in [("一覧", &got.rows), ("一覧に無い", &got.unlisted)] {
        for r in list {
            text += &format!("{kind},{},{},{},{},{},{},{}\r\n", csv_cell(&r.board_type), r.width, r.length, r.sheets, r.times, repr(r.share), csv_cell(&r.last));
        }
    }
    std::fs::create_dir_all(folder)?;
    let path = folder.join(chrono::Local::now().format("ボード人気度_%Y%m%d_%H%M%S.csv").to_string());
    std::fs::write(&path, text)?;
    log::info(NAME, &format!("ボード人気度を書き出しました: {} ({}行)", path.display(), got.rows.len() + got.unlisted.len()));
    Ok(path)
}
