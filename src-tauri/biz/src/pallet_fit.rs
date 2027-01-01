//! パレットの適合範囲・桁数・脚数を決める計算(元: `packaging_tool/pallet_threshold.py`・`pallet_service.fit_row`/
//! `recompute_fit_ranges`・`pallet_symbol.base_symbol`)。
//!
//! - 決まりの順: 組合せ表(業界|記号)→ 記号表 → 業界表 → 帯(丈・幅)。記号と業界は同じ辞書(記号が勝つ)
//! - 帯の上限は現物−10mm で頭打ち。帯が 0〜999999 まで続いていなければ**1行も直さない**
//! - 脚数・桁数は空のときだけ補う(記号表で当たった行は表の値)
//! - 計算は `fit_row` の1か所。画面の見本(`fit_setting`)と実際の計算し直しが同じ道を通る
use std::collections::HashMap;

use rusqlite::Connection;
use serde_json::{json, Value as J};

use crate::pynum::{digit, py_float, strip, Value};
use crate::sqlite_toolkit::{error_text, run, select, utf8, Row};

pub const NO_HIT: i64 = -999999;
pub const BAND_TOP: i64 = 999999;
pub const BAND_TABLES: [&str; 4] = ["PalletDakeThreshold", "PalletHabaThreshold", "PalletAshiThreshold", "PalletKetaThreshold"];
pub const TABLES: [&str; 7] = ["PalletDakeThreshold", "PalletHabaThreshold", "PalletAshiThreshold", "PalletKetaThreshold",
                               "PalletSymbolMaster", "PalletIndustryMaster", "PalletComboMaster"];
/// 製品とパレットの現物サイズの間に必ず取る余裕(mm)
pub const CLEARANCE: i64 = 10;

fn e(err: rusqlite::Error) -> String {
    error_text(&err)
}

// ------------------------------------------------------------------ 文字・数
const KIND_MARKS: [&str; 4] = ["ﾊﾟﾚｯﾄ台", "ﾊﾟﾚｯﾄ蓋", "パレット台", "パレット蓋"];

/// もとの記号。品種の印(ﾊﾟﾚｯﾄ台/蓋)より前を、前後の空白を除いて返す
pub fn base_symbol(symbol: &Value) -> String {
    let text = symbol.text_or_empty();
    let cut = KIND_MARKS.iter().filter_map(|m| text.find(m)).min().unwrap_or(text.len());
    strip(&text[..cut]).to_string()
}

/// Python の `str.isdigit`(10進の数字のほかに、上付き・丸数字なども)
fn is_digit(c: char) -> bool {
    const OTHER: [(u32, u32); 20] = [
        (0xb2, 0xb3), (0xb9, 0xb9), (0x1369, 0x1371), (0x19da, 0x19da), (0x2070, 0x2070), (0x2074, 0x2079), (0x2080, 0x2089),
        (0x2460, 0x2468), (0x2474, 0x247c), (0x2488, 0x2490), (0x24ea, 0x24ea), (0x24f5, 0x24fd), (0x24ff, 0x24ff), (0x2776, 0x277e),
        (0x2780, 0x2788), (0x278a, 0x2792), (0x10a40, 0x10a43), (0x10e60, 0x10e68), (0x11052, 0x1105a), (0x1f100, 0x1f10a)];
    digit(c).is_some() || OTHER.iter().any(|(a, b)| (*a..=*b).contains(&(c as u32)))
}

/// 固定適合表を引くための鍵をそろえる(空白を詰める・全角英数を半角に・大文字に・数字に挟まれた x と * は ×)
pub fn normalize_key(s: &str) -> String {
    let mut chars: Vec<char> = Vec::new();
    for c in strip(s).chars() {
        let code = c as u32;
        chars.push(match c {
            ' ' | '\t' | '\u{a0}' | '\u{3000}' => continue,
            '×' | '✕' | '✖' | '╳' => '×',
            '０'..='９' => char::from(b'0' + (code - '０' as u32) as u8),
            'Ａ'..='Ｚ' => char::from(b'A' + (code - 'Ａ' as u32) as u8),
            'ａ'..='ｚ' => char::from(b'A' + (code - 'ａ' as u32) as u8),
            _ => c.to_ascii_uppercase(),
        });
    }
    for i in 0..chars.len() {
        let side = |k: Option<usize>| k.and_then(|k| chars.get(k)).is_some_and(|c| is_digit(*c));
        if matches!(chars[i], 'X' | '*' | '＊') && side(i.checked_sub(1)) && side(Some(i + 1)) {
            chars[i] = '×';
        }
    }
    chars.into_iter().collect()
}

/// 寸法・閾値の欄を整数に(空・読めない値は 0)
pub fn size(v: &Value) -> i64 {
    match v {
        Value::Null => 0,
        Value::Int(i) => *i,
        _ => {
            let t = v.py_str();
            match strip(&t) {
                "" => 0,
                s => py_float(s).filter(|f| f.is_finite()).map_or(0, |f| f.trunc() as i64),
            }
        }
    }
}

/// Python の `int(value or 0)`(読めない字は例外)
fn strict_int(v: &Value) -> Result<i64, String> {
    Ok(match v {
        v if !v.truthy() => 0,
        Value::Int(i) => *i,
        Value::Float(f) if f.is_finite() => f.trunc() as i64,
        Value::Bool(_) => 1,
        v => {
            let t = v.py_str();
            let s = strip(&t);
            let whole = s.trim_start_matches(['+', '-']).chars().all(|c| c == '_' || digit(c).is_some());
            return py_float(s).filter(|_| whole).map(|f| f as i64).ok_or_else(|| format!("invalid literal for int() with base 10: '{t}'"));
        }
    })
}

/// VBA `IsEmpty2`: NULL・空文字・0 をすべて「空」とみなす
pub fn is_blank(v: &Value) -> bool {
    let t = match v {
        Value::Null => return true,
        v => v.py_str(),
    };
    strip(&t).is_empty() || py_float(&t) == Some(0.0)
}

// ------------------------------------------------------------------ 閾値
#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    pub in_min: i64,
    pub in_max: i64,
    pub lo: i64,
    pub hi: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Thresholds {
    pub dake: Vec<Band>,
    pub haba: Vec<Band>,
    pub ashi: Vec<Band>,
    pub keta: Vec<Band>,
}

fn order_of(table: &str) -> &'static str {
    if BAND_TABLES.contains(&table) { "入力最小値" } else { "並び順" }
}

/// その表の有効な行だけを並び順で
pub fn rows(conn: &Connection, table: &str) -> Result<Vec<Row>, String> {
    select(conn, &format!("SELECT * FROM [{table}] WHERE [有効] <> 0 ORDER BY [{}], [ID]", order_of(table)), &[], &utf8)
        .map_err(|x| format!("{table} を読めません: {}", e(x)))
}

/// `rows` と同じ選び方を、手元のDBを通さずに(画面の見本で使う。ID が無ければ `__行` = 共有の rowid の順)
pub fn select_rows(table: &str, raw: &[Row]) -> Vec<Row> {
    let has = |r: &Row, k: &str| r.0.iter().any(|(n, _)| n == k);
    let enabled = |r: &Row| match r.get("有効") {
        Value::Null => false,
        v => {
            let t = v.py_str();
            py_float(&t).map_or_else(|| !matches!(strip(&t), "" | "0"), |f| f != 0.0)
        }
    };
    let mut out: Vec<Row> = raw.iter().filter(|r| enabled(r)).cloned().collect();
    out.sort_by_key(|r| (size(r.get(order_of(table))), size(r.get(if has(r, "ID") { "ID" } else { "__行" }))));
    out
}

fn band_from(table: &str, found: &[Row]) -> Result<Vec<Band>, String> {
    let (lo, hi) = match table {
        "PalletAshiThreshold" => ("脚数", "脚数"),
        "PalletKetaThreshold" => ("桁数", "桁数"),
        _ => ("適合最小値", "適合最大値"),
    };
    if found.is_empty() {
        return Err(format!("{table} に有効な行がありません"));
    }
    Ok(found.iter().map(|r| Band { in_min: size(r.get("入力最小値")), in_max: size(r.get("入力最大値")), lo: size(r.get(lo)), hi: size(r.get(hi)) }).collect())
}

/// 帯が 0〜999999 まで隙間なく続いているか。どこで切れているかを言う
fn check_band(table: &str, bands: &[Band]) -> Result<(), String> {
    let (mut expect, mut last) = (0, -1);
    for (i, b) in bands.iter().enumerate() {
        let n = i + 1;
        if b.in_min != expect {
            return Err(format!("{table} の帯が繋がっていません。{n}行目の入力最小値が {} ですが、{expect} から続く必要があります", b.in_min));
        }
        if b.in_min > b.in_max {
            return Err(format!("{table} の{n}行目で入力最小値({})が入力最大値({})を超えています", b.in_min, b.in_max));
        }
        expect = b.in_max.saturating_add(1);
        last = b.in_max;
    }
    if last != BAND_TOP {
        return Err(format!("{table} の最終行の入力最大値が {last} です。{BAND_TOP} まで覆う必要があります(そこまでの寸法が来ても判定できるようにするため)"));
    }
    Ok(())
}

fn lookup(value: i64, bands: &[Band]) -> (i64, i64) {
    bands.iter().find(|b| b.in_min <= value && value <= b.in_max).map_or((NO_HIT, NO_HIT), |b| (b.lo, b.hi))
}

/// 固定適合の表(記号・業界は同じ辞書。組合せは別)
#[derive(Debug, Clone, Default)]
pub struct RangeTable {
    pub single: HashMap<String, [i64; 4]>,
    pub combo: HashMap<String, [i64; 4]>,
    /// 記号表の (桁数, 脚数)
    pub legs: HashMap<String, (i64, i64)>,
}

#[derive(Debug, Clone, Default)]
pub struct Engine {
    pub thresholds: Thresholds,
    pub table: RangeTable,
}

pub const RANGE_COLUMNS: [&str; 4] = ["巾適合最小値", "巾適合最大値", "丈適合最小値", "丈適合最大値"];

/// 帯と固定の表を組み立てて検査する。`get(表)` は有効な行を並び順で返す
pub fn engine(get: &dyn Fn(&str) -> Result<Vec<Row>, String>) -> Result<Engine, String> {
    let band = |t: &str| band_from(t, &get(t)?);
    let th = Thresholds { dake: band(BAND_TABLES[0])?, haba: band(BAND_TABLES[1])?, ashi: band(BAND_TABLES[2])?, keta: band(BAND_TABLES[3])? };
    for (t, b) in BAND_TABLES.iter().zip([&th.dake, &th.haba, &th.ashi, &th.keta]) {
        check_band(t, b)?;
    }
    crate::log::info("packaging_tool.pallet_threshold", &format!("閾値を読みました 丈={}帯 幅={}帯 脚={}帯 桁={}帯", th.dake.len(), th.haba.len(), th.ashi.len(), th.keta.len()));
    let range = |r: &Row| -> Result<[i64; 4], String> {
        let mut out = [0; 4];
        for (o, c) in out.iter_mut().zip(RANGE_COLUMNS) {
            *o = strict_int(r.get(c))?;
        }
        Ok(out)
    };
    let key = |r: &Row, c: &str| normalize_key(&r.get(c).text_or_empty());
    let mut t = RangeTable::default();
    for r in get("PalletIndustryMaster")? {
        t.single.insert(key(&r, "業界"), range(&r)?);
    }
    for r in get("PalletSymbolMaster")? {
        let k = key(&r, "記号");
        t.single.insert(k.clone(), range(&r)?);
        t.legs.insert(k, (strict_int(r.get("桁数"))?, strict_int(r.get("脚数"))?));
    }
    for r in get("PalletComboMaster")? {
        t.combo.insert(format!("{}|{}", key(&r, "業界"), key(&r, "記号")), range(&r)?);
    }
    Ok(Engine { thresholds: th, table: t })
}

pub fn local_engine(conn: &Connection) -> Result<Engine, String> {
    engine(&|t| rows(conn, t))
}

// ------------------------------------------------------------------ 1行の計算
pub const RULE_COMBO: &str = "combo";
pub const RULE_SYMBOL: &str = "symbol";
pub const RULE_INDUSTRY: &str = "industry";
pub const RULE_BAND: &str = "band";

/// 1行ぶんの計算結果(**書かない**)
#[derive(Debug, Clone, Default)]
pub struct RowFit {
    pub updates: Vec<(&'static str, i64)>,
    pub rule: &'static str,
    pub key: String,
    /// (列, 元の字, そろえた鍵)
    pub loose: Vec<(&'static str, String, String)>,
    pub band_miss: Vec<String>,
    pub dake: i64,
    pub haba: i64,
    pub ashi: i64,
    pub keta: i64,
}

impl RowFit {
    pub fn get(&self, column: &str) -> Option<i64> {
        self.updates.iter().find(|u| u.0 == column).map(|u| u.1)
    }
}

pub const FIT_COLUMNS: [&str; 4] = ["巾適合min", "巾適合max", "丈適合min", "丈適合max"];

pub fn cap_to_pallet(band_max: i64, pallet_size: i64) -> i64 {
    band_max.min(pallet_size - CLEARANCE)
}

pub fn fit_row(row: &Row, en: &Engine) -> RowFit {
    let (th, table) = (&en.thresholds, &en.table);
    let mut got = RowFit { rule: RULE_BAND, ..Default::default() };
    let (dake, haba) = (size(row.get("丈")), size(row.get("幅")));
    let sym_raw = base_symbol(row.get("記号"));
    let sym = normalize_key(&sym_raw);
    let industry = row.get("業界").text_or_empty();
    let gyk = normalize_key(&industry);
    let both = format!("{gyk}|{sym}");
    let mut loose = |column, text: &str, key: &str| {
        if strip(text) != key {
            got.loose.push((column, text.to_string(), key.to_string()));
        }
    };
    let fixed = if let Some(v) = table.combo.get(&both) {
        loose("業界", &industry, &gyk);
        loose("記号", &sym_raw, &sym);
        Some((RULE_COMBO, both, *v))
    } else if let Some(v) = table.single.get(&sym) {
        loose("記号", &sym_raw, &sym);
        Some((RULE_SYMBOL, sym.clone(), *v))
    } else if let Some(v) = table.single.get(&gyk).filter(|_| !gyk.is_empty()) {
        loose("業界", &industry, &gyk);
        Some((RULE_INDUSTRY, gyk.clone(), *v))
    } else {
        None
    };
    let miss = |out: &mut Vec<String>, side: &str, n: i64| {
        out.push(format!("管理番号 {}  {side}={n}(帯の範囲外なのでこの列は触っていません)", row.get("管理番号").py_str()));
    };
    if let Some((rule, key, v)) = fixed {
        got.updates.extend(FIT_COLUMNS.into_iter().zip(v));
        if rule == RULE_SYMBOL {
            if let Some((keta, ashi)) = table.legs.get(&sym) {
                got.updates.extend([("桁数", *keta), ("脚数", *ashi)]);
            }
        }
        got.rule = rule;
        got.key = key;
    } else {
        for (side, n, bands, cols) in [("丈", dake, &th.dake, ["丈適合min", "丈適合max"]), ("幅", haba, &th.haba, ["巾適合min", "巾適合max"])] {
            if n <= 0 {
                continue;
            }
            let (lo, hi) = lookup(n, bands);
            if lo == NO_HIT || hi == NO_HIT {
                miss(&mut got.band_miss, side, n);
                continue;
            }
            got.updates.extend([(cols[0], lo), (cols[1], cap_to_pallet(hi, n))]);
            *(if side == "丈" { &mut got.dake } else { &mut got.haba }) = 1;
        }
    }
    for (side, n, bands, col) in [("丈", dake, &th.ashi, "脚数"), ("幅", haba, &th.keta, "桁数")] {
        if n <= 0 || got.get(col).is_some() || !is_blank(row.get(col)) {
            continue;
        }
        let v = lookup(n, bands).0;
        if v == NO_HIT {
            miss(&mut got.band_miss, side, n);
            continue;
        }
        got.updates.push((col, v));
        *(if col == "脚数" { &mut got.ashi } else { &mut got.keta }) = 1;
    }
    got
}

/// 固定の適合表を引くときにそろえた、書き方のゆれ(管理番号, 列, 元, 表の書き方)
pub fn loose_key_rows(conn: &Connection) -> Vec<(i64, &'static str, String, String)> {
    let t = match local_engine(conn) {
        Ok(en) => en.table,
        Err(m) => {
            crate::log::warn("packaging_tool.pallet_service", &format!("固定適合表を読めないので表記ゆれを数えません: {m}"));
            return vec![];
        }
    };
    let rows = select(conn, "SELECT 管理番号, 記号, 業界 FROM PalletMaster", &[], &utf8).unwrap_or_default();
    let mut out = Vec::new();
    for r in &rows {
        for column in ["業界", "記号"] {
            let raw = if column == "記号" { base_symbol(r.get(column)) } else { r.get(column).text_or_empty() };
            let key = normalize_key(&raw);
            if key.is_empty() || strip(&raw) == key {
                continue;
            }
            if t.single.contains_key(&key) || t.combo.keys().any(|pair| pair.split('|').any(|k| k == key)) {
                out.push((size(r.get("管理番号")), column, raw, key));
            }
        }
    }
    out
}

// ------------------------------------------------------------------ 全部の計算し直し
/// PalletMaster 全行を計算し直す。答えは Python の `RecomputeSummary` の中身(記録と画面の文は Python が書く)
pub fn recompute(conn: &Connection) -> Result<J, String> {
    let bad = |m: String| json!({"ok": false, "error": m, "total": 0});
    let (th, all) = match local_engine(conn) {
        Ok(en) => (en, select(conn, "SELECT 管理番号, 幅, 丈, 記号, 業界, 脚数, 桁数 FROM PalletMaster", &[], &utf8)),
        Err(m) if m.starts_with("invalid literal") => return Err(m),
        Err(m) => {
            let mut out = bad(m);
            out["threshold"] = json!(true);
            return Ok(out);
        }
    };
    let Ok(all) = all else { return Ok(bad("PalletMasterの読み取りに失敗しました".into())) };
    let mut sum = [0i64; 6]; // 固定・帯・丈・幅・脚・桁
    let (mut loose, mut band_miss) = (Vec::new(), Vec::new());
    let work = (|| -> Result<(), String> {
        conn.execute_batch("BEGIN").map_err(e)?;
        for row in &all {
            let fit = fit_row(row, &th);
            loose.extend(fit.loose.iter().map(|(c, raw, key)| json!([row.get("管理番号").py_str().parse::<i64>().unwrap_or(0), c, raw, key])));
            band_miss.extend(fit.band_miss.iter().cloned());
            for (s, n) in sum.iter_mut().zip([(fit.rule != RULE_BAND) as i64, (fit.rule == RULE_BAND) as i64, fit.dake, fit.haba, fit.ashi, fit.keta]) {
                *s += n;
            }
            if fit.updates.is_empty() {
                continue;
            }
            let set = fit.updates.iter().map(|u| format!("[{}] = ?", u.0)).collect::<Vec<_>>().join(", ");
            let mut args: Vec<Value> = fit.updates.iter().map(|u| Value::Int(u.1)).collect();
            args.push(row.get("管理番号").clone());
            run(conn, &format!("UPDATE PalletMaster SET {set} WHERE 管理番号 = ?"), &args).map_err(e)?;
        }
        conn.execute_batch("COMMIT").map_err(e)
    })();
    if let Err(m) = work {
        if !conn.is_autocommit() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        return Err(m);
    }
    Ok(json!({"ok": true, "error": null, "total": all.len(), "fixed": sum[0], "calculated": sum[1], "dake_min": sum[2], "dake_max": sum[2],
              "haba_min": sum[3], "haba_max": sum[3], "ashi": sum[4], "keta": sum[5], "loose": loose, "band_miss": band_miss}))
}
