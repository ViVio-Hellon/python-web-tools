//! アングルの選定(元: `packaging_tool/angle_service.py`)。点数の部品は `boards.rs`
use std::collections::{BTreeSet, HashMap};

use rusqlite::Connection;
use serde_json::{json, Value as J};

use crate::boards::{fat_area_score1, FAT_DIST_DEFAULT, FAT_MAX_LEN, FAT_SCORE_CAP, FAT_SHEET_SCORE};
use crate::pallet_fit::size;
use crate::pynum::Value;
use crate::say;
use crate::sqlite_toolkit::{fetch_all, fetch_one, Retry};

const NAME: &str = "packaging_tool.angle_service";
const STEP1_TOL_PCT: f64 = 0.05;
const STEP1_MIN_TOL: i64 = 30;
const STEP2_MAX_LEN: i64 = 2500;
const MULTI_THRESHOLD: i64 = 5000;
/// 角を切る線の長さ(画面の説明に出す)
pub const CUT_LINE: i64 = 50;
const CUT_SCORE: f64 = FAT_SCORE_CAP;

pub type AngleMap = HashMap<i64, f64>;

/// 製品丈ごとの、使える最大の本数
pub fn max_pieces(product_len: i64) -> i64 {
    if product_len >= MULTI_THRESHOLD { 6 } else { 3 }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Picked {
    pub angles: Vec<i64>,
    pub total_len: i64,
    pub overlap: i64,
    pub need_cut: bool,
    pub info: String,
}

impl Picked {
    fn new(angles: Vec<i64>, product_len: i64, need_cut: bool, info: String) -> Picked {
        let total_len = angles.iter().sum();
        Picked { angles, total_len, overlap: total_len - product_len, need_cut, info }
    }
    pub fn count(&self) -> usize {
        self.angles.len()
    }
    pub fn to_json(&self) -> J {
        json!([self.angles, self.total_len, self.overlap, self.need_cut, self.info])
    }
}

pub fn length_score1(len: i64) -> f64 {
    (len as f64 / FAT_MAX_LEN * FAT_SCORE_CAP).min(FAT_SCORE_CAP)
}
fn dist_of(map: Option<&AngleMap>, len: i64) -> f64 {
    map.and_then(|m| m.get(&len)).copied().unwrap_or(FAT_DIST_DEFAULT)
}
fn score(len: i64, count: i64, cut: bool, map: Option<&AngleMap>) -> f64 {
    dist_of(map, len) + (length_score1(len) + FAT_SHEET_SCORE) * count as f64 + if cut { CUT_SCORE } else { 0.0 }
}

/// 選んだ物の疲れの合計(取りに行く先ごと1回・運ぶのは本数ぶん・切るなら上乗せ)
pub fn fatigue(p: &Picked, map: Option<&AngleMap>) -> f64 {
    let pieces: Vec<i64> = p.angles.iter().copied().filter(|a| *a > 0).collect();
    let mut total = 0.0;
    for a in pieces.iter().collect::<BTreeSet<_>>() {
        total += dist_of(map, *a);
    }
    for a in &pieces {
        total += length_score1(*a) + FAT_SHEET_SCORE;
    }
    if p.need_cut { total + CUT_SCORE } else { total }
}

/// ふつうの選び方と疲労度の選び方を比べて採る。返すのは (採った物, ふつうの点, 疲労度の点)
pub fn select_lowest_fatigue(product_len: i64, angles: &[i64], pallet_len: i64, legs: i64, map: &AngleMap) -> (Picked, f64, f64) {
    let normal = select(product_len, angles, pallet_len, legs, None);
    let tired = select(product_len, angles, pallet_len, legs, Some(Some(map)));
    let of = |p: &Picked| if p.count() > 0 { fatigue(p, Some(map)) } else { f64::INFINITY };
    let (n, f) = (of(&normal), of(&tired));
    let rank = |p: &Picked, s: f64| (p.count() > 0, !p.need_cut && p.count() > 0, -s);
    let use_tired = rank(&tired, f).partial_cmp(&rank(&normal, n)).is_some_and(|o| o.is_ge());
    (if use_tired { tired } else { normal }, n, f)
}

/// `least` 以上でいちばん短いもの(超えは 999999 未満)
fn shortest(u: &[i64], least: i64, min_len: i64) -> Option<i64> {
    u.iter().copied().find(|a| *a >= least && ok(*a, min_len)).filter(|a| a - least < 999999)
}
fn ok(a: i64, min_len: i64) -> bool {
    min_len == 0 || a >= min_len
}

/// 2本の組で、超えがいちばん小さいもの(長いほうが先)
fn pair(u: &[i64], product_len: i64, min_len: i64) -> Option<(i64, i64)> {
    let mut best = (999999, None);
    for (i, a) in u.iter().enumerate().filter(|x| min_len <= 0 || *x.1 >= min_len) {
        for b in u[i..].iter().filter(|b| min_len <= 0 || **b >= min_len) {
            let over = a + b - product_len;
            if over >= 0 && over < best.0 {
                best = (over, Some((*b, *a)));
            }
        }
    }
    best.1
}

/// `tired` が Some なら疲労度の選び方を先に試す
pub fn select(product_len: i64, angles: &[i64], pallet_len: i64, legs: i64, tired: Option<Option<&AngleMap>>) -> Picked {
    let u: Vec<i64> = angles.iter().copied().filter(|a| *a > 0).collect::<BTreeSet<_>>().into_iter().collect();
    if u.is_empty() {
        return Picked::default();
    }
    let min_len = if pallet_len > 0 && legs >= 2 { pallet_len / (legs + 1) * 2 } else { 0 };
    say!(NAME, "select_angles: product_len={product_len} pallet_len={pallet_len} min_len={min_len}");
    let new = |v: Vec<i64>, cut, info| Picked::new(v, product_len, cut, info);
    if let (Some(map), true) = (tired, pallet_len > 0) {
        let mut best: Option<(f64, Picked)> = None;
        let mut offer = |s: f64, v: Vec<i64>, cut: bool, info: String| {
            if best.as_ref().is_none_or(|b| s < b.0) {
                best = Some((s, new(v, cut, format!("{info} (score={s:.1})"))));
            }
        };
        for &a in u.iter().filter(|a| **a >= product_len && **a <= pallet_len && ok(**a, min_len)) {
            offer(score(a, 1, false, map), vec![a], false, format!("[疲労]1本 {a}mm 超過{}mm", a - product_len));
        }
        if product_len < STEP2_MAX_LEN {
            for &a in u.iter().filter(|a| **a >= product_len && ok(**a, min_len)) {
                offer(score(a, 1, product_len > 0, map), vec![a], true, format!("[疲労]1本カット {a}mm->{product_len}mm"));
            }
        }
        for &a in u.iter().filter(|a| **a * 2 >= product_len && ok(**a, min_len)) {
            offer(score(a, 2, false, map), vec![a, a], false, format!("[疲労]2本対称 {a}mm×2 被り{}mm", a * 2 - product_len));
        }
        if let Some((_, p)) = best {
            say!(NAME, "select_angles fatigue 採用: {}", p.info);
            return p;
        }
    }
    let tolerance = ((product_len as f64 * STEP1_TOL_PCT) as i64).max(STEP1_MIN_TOL);
    if let Some(a) = shortest(&u, product_len, min_len).filter(|a| *a <= product_len + tolerance) {
        return new(vec![a], false, format!("1本 {a}mm (超過{}mm)", a - product_len));
    }
    if product_len < STEP2_MAX_LEN {
        if let Some(a) = shortest(&u, product_len, min_len) {
            return new(vec![a], true, format!("1本カット {a}mm → {product_len}mm"));
        }
    }
    let half = (product_len + 1).div_euclid(2).max(min_len);
    if let Some(a) = shortest(&u, half, 0) {
        let over = a * 2 - product_len;
        let info = if over <= 50 { format!("2本対称 {a}mm×2  被りなし(差{over}mm)") } else { format!("2本対称 {a}mm×2  被り{over}mm") };
        return new(vec![a, a], false, info);
    }
    if let Some((a, b)) = pair(&u, product_len, min_len) {
        return new(vec![a, b], false, format!("2本 {a}+{b}mm  被り{}mm", a + b - product_len));
    }
    for n in 3..=max_pieces(product_len) {
        let Some(side) = shortest(&u, (product_len / n).max(min_len), min_len) else { continue };
        if n % 2 == 1 {
            let pairs = (n - 1) / 2;
            let need = product_len - side * pairs * 2;
            if need <= 0 {
                continue;
            }
            let Some(center) = shortest(&u, need, min_len) else { continue };
            let wing = vec![side; pairs as usize];
            let all = [wing.clone(), vec![center], wing].concat();
            let over = all.iter().sum::<i64>() - product_len;
            let names: Vec<String> = all.iter().map(|v| format!("{v}mm")).collect();
            return new(all, false, format!("{n}本(両サイド先行) {}  被り{over}mm", names.join(" + ")));
        }
        if side * n >= product_len {
            return new(vec![side; n as usize], false, format!("{n}本(均等) {side}mm×{n}  被り{}mm", side * n - product_len));
        }
    }
    if let Some((a, b)) = pair(&u, product_len, 0) {
        return new(vec![a, b], false, format!("2本(FB) {a}+{b}mm  被り{}mm", a + b - product_len));
    }
    Picked { info: "該当なし".into(), ..Default::default() }
}

/// パレットの脚数(同じ寸法の最初の行)
pub fn leg_count(conn: &Connection, width: i64, length: i64) -> i64 {
    fetch_one(conn, "SELECT 脚数 FROM PalletMaster WHERE 幅 = ? AND 丈 = ? LIMIT 1", &[Value::Int(width), Value::Int(length)], "get_leg_count", Retry::default())
        .map_or(0, |r| size(r.get("脚数")))
}

/// 候補のアングル丈。1件も無ければ [0]
pub fn all_lengths(conn: &Connection) -> Vec<i64> {
    let rows = fetch_all(conn, "SELECT DISTINCT アングル丈 FROM CornerboardMaster WHERE アングル丈 > 0 ORDER BY アングル丈", &[], "load_all_angle_lengths", Retry::default()).unwrap_or_default();
    if rows.is_empty() { vec![0] } else { rows.iter().map(|r| size(r.get("アングル丈"))).collect() }
}

/// ボードを運ぶ点(距離は含まない)
pub fn carry_board(width: i64, length: i64, count: i64) -> f64 {
    (fat_area_score1(width, length) + FAT_SHEET_SCORE) * count.max(1) as f64
}
pub fn carry_angle(length: i64, count: i64) -> f64 {
    (length_score1(length) + FAT_SHEET_SCORE) * count.max(1) as f64
}
