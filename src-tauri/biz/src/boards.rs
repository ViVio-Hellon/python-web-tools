//! ボードの点数・向き・決まりの数値(`board_scoring.py` `board_selection_common.py` `board_selection_types.py` `models.py` の移し)
//!
//! 判断(どれを選ぶか)は `board_select.rs`。途中の判断の記録(DEBUG)は画面の選定ログにも出るので、文と順番まで同じにする。

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value as J};

pub const LOWER_OVERHANG_Y: f64 = 1.2;
pub const UPPER_WIDTH_TOLERANCE: i64 = 80;
pub const PASS1_TOLERANCE: i64 = 11;
pub const WIDTH_OVERSHOOT_LIMIT: i64 = 3;
pub const MAX_WIDTH_STRIPS: i64 = 3;
pub const STOCK_BONUS: f64 = 1e9;
const WIDTH_SCORE_MULTIPLIER: i64 = 10000;

pub const FILLS: [i64; 3] = [30, 50, 100];
pub const FILL_OVER_MARGIN: i64 = 30;
pub const LENGTH_FILL_COUNT_CAP: i64 = 4;
pub const LENGTH_FILL_THRESHOLD: i64 = 400;
pub const LENGTH_FILL_BOARD_W: i64 = 100;
pub const COVERED_TOLERANCE: i64 = 3;
pub const FILL_RETRY_LIMIT: i64 = 5;
const GAP_FILLER_OVER_MARGIN: i64 = 50;
pub const MAX_MAIN_BOARD_KINDS: i64 = 3;
pub const LENGTH_CUT_REMAIN_THRESHOLD: i64 = 100;
pub const NARROW_MIN_SHORT_SIDE: i64 = 10;

pub const TAG_MAIN: &str = "主";
pub const TAG_WIDTH_FILL: &str = "幅補填";
pub const TAG_LENGTH_FILL: &str = "丈補填";
pub const TAG_CUT_PREMISE: &str = "カット前提";

pub const LOWER: &str = "下用";
pub const UPPER: &str = "上用";

// 疲労度(`angle_service.py`)
pub const FAT_MAX_DIST: f64 = 1000.0;
pub const FAT_MAX_LEN: f64 = 3000.0;
pub const FAT_SCORE_CAP: f64 = 50.0;
pub const FAT_DIST_DEFAULT: f64 = 25.0;
pub const FAT_SHEET_SCORE: f64 = 5.0;
pub const CUT_FAT_MULT: f64 = 233.0;

/// 判断の記録を1行(`say!(ロガー名, 書式, …)`)
#[macro_export]
macro_rules! say {
    ($name:expr, $($a:tt)*) => { $crate::log::debug($name, &format!($($a)*)) };
}
/// Python の True / False
pub fn yes(v: bool) -> &'static str {
    if v { "True" } else { "False" }
}

/// Python の `//`(負は下へ)
pub fn fd(a: i64, b: i64) -> i64 {
    a.div_euclid(b)
}
/// 切り上げの割り算(`-(-a // b)`)
pub fn up(a: i64, b: i64) -> i64 {
    -fd(-a, b)
}

pub fn fat_dist_score(dist: f64) -> f64 {
    (dist / FAT_MAX_DIST * FAT_SCORE_CAP).min(FAT_SCORE_CAP)
}
pub fn fat_area_score1(w: i64, l: i64) -> f64 {
    (w as f64 * l as f64 / (FAT_MAX_LEN * FAT_MAX_LEN) * FAT_SCORE_CAP).min(FAT_SCORE_CAP)
}
pub fn fat_cut_score1(line: i64) -> f64 {
    if line <= 0 {
        return 0.0;
    }
    (line as f64 / FAT_MAX_LEN * CUT_FAT_MULT).min(CUT_FAT_MULT)
}

/// 在庫のボード1種類
#[derive(Debug, Clone, PartialEq)]
pub struct Board {
    pub width: i64,
    pub length: i64,
    pub low: bool,
}

impl Board {
    pub fn short(&self) -> i64 {
        self.width.min(self.length)
    }
    pub fn long(&self) -> i64 {
        self.width.max(self.length)
    }
}

/// 選定リストの1行
#[derive(Debug, Clone, PartialEq)]
pub struct Sel {
    pub width: i64,
    pub length: i64,
    pub count: i64,
    pub tag: String,
}

impl Sel {
    pub fn new(width: i64, length: i64, count: i64, tag: &str) -> Self {
        Sel { width, length, count, tag: tag.into() }
    }
    pub fn short(&self) -> i64 {
        self.width.min(self.length)
    }
    pub fn long(&self) -> i64 {
        self.width.max(self.length)
    }
    pub fn is(&self, w: i64, l: i64) -> bool {
        self.width == w && self.length == l
    }
    pub fn key(&self) -> String {
        format!("{}x{}", self.width, self.length)
    }
    pub fn json(&self) -> J {
        json!([self.width, self.length, self.count, self.tag])
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Palette {
    pub width: i64,
    pub length: i64,
    pub overhang_ratio: f64,
    pub max_width: f64,
    pub max_length: f64,
}

pub const PALETTE_OVERHANG_RATIO: f64 = 1.1;

impl Palette {
    pub fn new(width: i64, length: i64) -> Self {
        Palette { width, length, overhang_ratio: PALETTE_OVERHANG_RATIO, max_width: width as f64 * PALETTE_OVERHANG_RATIO, max_length: length as f64 * PALETTE_OVERHANG_RATIO }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Product {
    pub width: i64,
    pub length: i64,
}

/// 入れた順を保つ辞書(Python の dict と同じ並び)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cuts(pub Vec<(String, i64)>);

impl Cuts {
    pub fn get(&self, key: &str) -> Option<i64> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    pub fn set(&mut self, key: &str, value: i64) {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value,
            None => self.0.push((key.into(), value)),
        }
    }
    pub fn set_default(&mut self, key: &str, value: i64) {
        if !self.has(key) {
            self.0.push((key.into(), value));
        }
    }
    pub fn update(&mut self, other: &Cuts) {
        for (k, v) in &other.0 {
            self.set(k, *v);
        }
    }
    pub fn json(&self) -> J {
        json!(self.0)
    }
}

// ------------------------------------------------------------------ 疲労度
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fatigue {
    pub dist: f64,
    pub area: f64,
    pub width_cut: f64,
    pub length_cut: f64,
}

pub type FatMap = HashMap<String, Fatigue>;

pub fn scaled(target: i64) -> i64 {
    (target as f64 * LOWER_OVERHANG_Y) as i64
}

fn estimate_cut_fatigue(width: i64, length: i64, target: i64, base_len: i64, category: &str) -> (f64, f64) {
    let (_, eff_w, eff_l) = orientation(width, length, target, category);
    let limit = if category == LOWER { scaled(target) } else { target };
    let width_cut = if eff_w > limit { fat_cut_score1(eff_l) } else { 0.0 };
    let mut length_cut = 0.0;
    if eff_l > 0 && base_len > 0 {
        let count = up(base_len, eff_l).max(1);
        if count * eff_l > base_len && base_len % eff_l != 0 {
            length_cut = fat_cut_score1(eff_w);
        }
    }
    (width_cut, length_cut)
}

/// 疲労度の表。`dist` はその寸法の一番近い棚までの距離(棚が無ければ None)
pub fn build_fatigue_map<E>(boards: &[Board], target: i64, base_len: i64, category: &str, mut dist: impl FnMut(i64, i64) -> Result<Option<f64>, E>) -> Result<FatMap, E> {
    let mut out = FatMap::new();
    for b in boards {
        for (w, l) in [(b.width, b.length), (b.length, b.width)] {
            let key = format!("{w}x{l}");
            if out.contains_key(&key) {
                continue;
            }
            let near = dist(w, l)?;
            let (width_cut, length_cut) = if target > 0 { estimate_cut_fatigue(w, l, target, base_len, category) } else { (0.0, 0.0) };
            out.insert(key, Fatigue { dist: near.map_or(FAT_DIST_DEFAULT, fat_dist_score), area: fat_area_score1(w, l), width_cut, length_cut });
        }
    }
    Ok(out)
}

pub fn total_fatigue(map: Option<&FatMap>, key: &str, count: i64, length_cut: bool, handling: bool) -> f64 {
    let Some(e) = map.and_then(|m| m.get(key)) else { return 0.0 };
    let n = count.max(1) as f64;
    let sheet = if handling { FAT_SHEET_SCORE } else { 0.0 };
    let mut total = e.dist + (e.area + sheet) * n + e.width_cut * n;
    if length_cut {
        total += e.length_cut;
    }
    total
}

/// 幅の近さで並べる(同じ寸法は1つにする)
pub fn sort_by_width(boards: &[Board], target: i64, strict: bool, map: Option<&FatMap>, base_length: i64, stock_aware: bool, label: &str) -> Vec<Board> {
    let fit = if strict { target } else { scaled(target) };
    let mut scored: Vec<(f64, &Board, i64, i64)> = boards
        .iter()
        .map(|b| {
            let (mut w, mut l, mut dist) = (0, 0, None);
            if b.width <= fit {
                (w, l, dist) = (b.width, b.length, Some((target - b.width).abs()));
            }
            if b.length <= fit {
                let d = (target - b.length).abs();
                if dist.is_none_or(|x| d < x) {
                    (w, l) = (b.length, b.width);
                }
            }
            let mut score = -1.0;
            if w > 0 {
                score = (w * WIDTH_SCORE_MULTIPLIER + l) as f64;
                if target > 0 {
                    let gap = (target - w) as f64 / target as f64;
                    if gap > 0.0 {
                        score *= 1.0 - gap * 0.5;
                    }
                }
                let key = format!("{}x{}", b.width, b.length);
                if map.is_some_and(|m| m.contains_key(&key)) {
                    let count = if base_length > 0 && l > 0 { up(base_length, l).max(1) } else { 1 };
                    score *= 100.0 / (100.0 + total_fatigue(map, &key, count, true, false));
                }
            }
            if stock_aware && score > 0.0 && !b.low {
                score += STOCK_BONUS;
            }
            (score, b, w, l)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let shown: Vec<_> = scored.iter().filter(|x| x.0 > 0.0).take(5).collect();
    if !label.is_empty() && !shown.is_empty() {
        say!("packaging_tool.board_scoring", "{label}ソート上位{}件:", shown.len());
        for (i, (score, b, w, l)) in shown.into_iter().enumerate() {
            let count = if base_length > 0 && *l > 0 { up(base_length, *l).max(1) } else { 1 };
            say!("packaging_tool.board_scoring", "  {}. {}x{} effW={w} score={score:.0} x{count}枚", i + 1, b.width, b.length);
        }
    }
    let mut seen = HashSet::new();
    scored.into_iter().map(|x| x.1).filter(|b| seen.insert((b.width, b.length))).cloned().collect()
}

/// 向き(回したか・有効幅・有効丈)
pub fn orientation(w: i64, l: i64, target: i64, category: &str) -> (bool, i64, i64) {
    let fit = if category == LOWER { scaled(target) } else { target };
    let (straight, turned) = ((false, w, l), (true, l, w));
    match (w <= fit, l <= fit) {
        (true, true) if (target - w).abs() <= (target - l).abs() => straight,
        (true, true) => turned,
        (true, false) => straight,
        (false, true) => turned,
        (false, false) if w <= l => straight,
        _ => turned,
    }
}

pub type Turn = (bool, i64, i64);

pub fn adjust_for_coverage(bw: i64, bl: i64, tw: i64, tl: i64, now: Turn, category: &str) -> Turn {
    if now.1 <= tw {
        return now;
    }
    let alt = if now.0 { (false, bw, bl) } else { (true, bl, bw) };
    let fit = if category == UPPER { tw } else { scaled(tw) };
    if alt.1 > fit || alt.2 < tl {
        return now;
    }
    say!("packaging_tool.board_selection.common", "adjust_orientation: 逆向き採用 {}x{} (幅カット回避・丈カバー優先)", alt.1, alt.2);
    alt
}

pub fn orient_lower(bw: i64, bl: i64, palette: &Palette, product: &Product) -> Turn {
    let now = adjust_for_coverage(bw, bl, palette.width, product.length, orientation(bw, bl, palette.width, LOWER), LOWER);
    if now.1 <= scaled(palette.width) {
        return now;
    }
    let (long, short) = (bw.max(bl), bw.min(bl));
    if short <= palette.width {
        return (short == bl, short, long);
    }
    now
}

pub fn covered_length(boards: &[Sel], palette: &Palette) -> i64 {
    boards.iter().map(|b| orientation(b.width, b.length, palette.width, LOWER).2 * b.count).sum()
}

pub fn fill_consistency_ok(boards: &[Sel], eff_w: i64, palette: &Palette, product: &Product) -> bool {
    if boards.is_empty() {
        return true;
    }
    let (mut min, mut full) = (999999, false);
    for b in boards.iter().filter(|b| b.tag != TAG_WIDTH_FILL && b.tag != TAG_LENGTH_FILL) {
        let w = orientation(b.width, b.length, palette.width, LOWER).1;
        min = min.min(w);
        full |= w >= product.width;
    }
    full || eff_w >= min - 5
}

pub fn can_cover_with_fill(gap: i64, slots: i64, available: &[Board]) -> bool {
    if gap <= PASS1_TOLERANCE {
        return true;
    }
    let cap = |i: usize| if available.iter().any(|b| b.short() == FILLS[i]) { slots.min(fd(gap, FILLS[i])) } else { 0 };
    let max = [cap(0), cap(1), cap(2)];
    for n2 in 0..=max[2] {
        for n1 in 0..=max[1].min(slots - n2) {
            for n0 in 0..=max[0].min(slots - n2 - n1) {
                let total = n2 * FILLS[2] + n1 * FILLS[1] + n0 * FILLS[0];
                if (gap - PASS1_TOLERANCE..=gap + FILL_OVER_MARGIN).contains(&total) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn pick_gap_filler(boards: &[Sel], sorted: &[Board], gap: i64, max_w: i64) -> Option<Board> {
    let (mut best, mut best_diff): (Option<&Board>, i64) = (None, 999999);
    for c in sorted {
        let (short, long) = (c.short(), c.long());
        if short < NARROW_MIN_SHORT_SIDE || long < max_w {
            continue;
        }
        if boards.iter().any(|b| b.is(c.width, c.length) && b.tag == TAG_LENGTH_FILL && b.count >= LENGTH_FILL_COUNT_CAP) {
            continue;
        }
        let over = best.is_some_and(|b| b.short() > gap);
        if short <= gap {
            let diff = gap - short;
            if diff < best_diff || over {
                (best, best_diff) = (Some(c), diff);
            }
        } else if short <= gap + GAP_FILLER_OVER_MARGIN && (best.is_none() || over) {
            let diff = short - gap;
            if best.is_none() || diff < best_diff {
                (best, best_diff) = (Some(c), diff);
            }
        }
    }
    best.cloned()
}

pub fn add_or_increment(boards: &mut Vec<Sel>, w: i64, l: i64, tag: &str, count: i64) {
    if let Some(b) = boards.iter_mut().find(|b| b.is(w, l)) {
        if b.count < LENGTH_FILL_COUNT_CAP {
            b.count = (b.count + count).min(LENGTH_FILL_COUNT_CAP);
        }
        return;
    }
    boards.push(Sel::new(w, l, count, tag));
}

/// 選んだものの最大幅・最小幅・丈の合計
pub fn measure(boards: &[Sel], palette: &Palette, product: &Product) -> (i64, i64, i64) {
    let (mut max, mut min, mut total) = (0, 999999, 0);
    for b in boards {
        let t = adjust_for_coverage(b.width, b.length, palette.width, product.length, orientation(b.width, b.length, palette.width, LOWER), LOWER);
        max = max.max(t.1);
        min = min.min(t.1);
        total += t.2 * b.count;
    }
    (max, if min == 999999 { 0 } else { min }, total)
}

pub fn find_size(available: &[Board], w: i64, l: i64) -> Option<&Board> {
    available.iter().find(|b| (b.width, b.length) == (w, l) || (b.width, b.length) == (l, w))
}

pub fn is_5x8(p: &Product) -> bool {
    (1498..=1535).contains(&p.width) && (2499..=2505).contains(&p.length)
}

/// 業界の決まった寸法(1×2・4×8)
pub fn industry_size(p: &Product) -> Option<(i64, i64)> {
    if (997..=1005).contains(&p.width) && (1997..=2005).contains(&p.length) {
        return Some((1000, 2000));
    }
    if (1248..=1255).contains(&p.width) && (2499..=2505).contains(&p.length) {
        return Some((1250, 2500));
    }
    None
}

pub fn find_small_board<'a>(available: &'a [Board], sizes: &[i64], gap: i64) -> Option<&'a Board> {
    let (mut best, mut size): (Option<&Board>, i64) = (None, 0);
    for &s in sizes {
        if s < gap || (size != 0 && s >= size) {
            continue;
        }
        if let Some(b) = available.iter().find(|b| b.short() == s) {
            (best, size) = (Some(b), s);
        }
    }
    best
}

// ------------------------------------------------------------------ 結果の形
#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    pub remaining_len: i64,
    pub selected_count: i64,
    pub pass1_done: bool,
    pub pass15_used: bool,
    pub narrow_pallet: bool,
    pub cut_info: Cuts,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Protec {
    pub valid: bool,
    pub orig_width: i64,
    pub orig_length: i64,
    pub is_rotated: bool,
    pub eff_width_before_cut: i64,
    pub cut_eff_width: i64,
    pub eff_length: i64,
    pub need_cut: bool,
    pub need_length_cut: bool,
    pub length_cut_eff: i64,
    pub count: i64,
    pub len_normal_cnt: i64,
    pub len_cut_cnt: i64,
    pub len_cut_optional: bool,
    pub len_opt_normal_cnt: i64,
    pub len_opt_cut_cnt: i64,
    pub len_opt_cut_eff: i64,
}

impl Default for Protec {
    fn default() -> Self {
        Protec {
            valid: false,
            orig_width: 0,
            orig_length: 0,
            is_rotated: false,
            eff_width_before_cut: 0,
            cut_eff_width: 0,
            eff_length: 0,
            need_cut: false,
            need_length_cut: false,
            length_cut_eff: 0,
            count: 1,
            len_normal_cnt: 0,
            len_cut_cnt: 0,
            len_cut_optional: false,
            len_opt_normal_cnt: 0,
            len_opt_cut_cnt: 0,
            len_opt_cut_eff: 0,
        }
    }
}

impl Protec {
    pub fn json(&self) -> J {
        json!([
            self.valid, self.orig_width, self.orig_length, self.is_rotated, self.eff_width_before_cut, self.cut_eff_width, self.eff_length, self.need_cut, self.need_length_cut,
            self.length_cut_eff, self.count, self.len_normal_cnt, self.len_cut_cnt, self.len_cut_optional, self.len_opt_normal_cnt, self.len_opt_cut_cnt, self.len_opt_cut_eff
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lower {
    pub state: State,
    pub post_fill_max_w: i64,
    pub needs_wide_cut: bool,
    pub needs_narrow: bool,
    pub wide_fallback: bool,
    pub length_cut_info: Cuts,
    pub protec: Protec,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Upper {
    pub mode: String,
    pub narrow_pallet: bool,
    pub needs_wide_cut: bool,
    pub wide_fallback: bool,
    pub cut_info: Cuts,
    pub length_cut_info: Cuts,
    pub protec: Protec,
}

/// 下用・上用の選定の結果
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Picked {
    pub lower: Vec<Sel>,
    pub upper: Vec<Sel>,
    pub lower_result: Lower,
    pub upper_result: Upper,
    pub cut_info: Cuts,
    pub length_cut_info: Cuts,
    pub length_cut_count: Cuts,
}
