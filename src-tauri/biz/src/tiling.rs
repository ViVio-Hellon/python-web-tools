//! 敷き詰め(「候補変更」の A/B/C)。`tiling_algorithm.py` の移し
//!
//! 行(幅方向に並べた1列)を作り、それを丈方向に積む。いまの配置とは縦横が逆なので、置くのもここの専用の所。

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use serde_json::{json, Value as J};

use crate::boards::*;
use crate::placement::{How, Piece, Plan, CUT_UPPER_MINUS};

const MAX_THIN_ROW: i64 = 4;
const MAX_THIN_PER: usize = 3;
const MAX_PER_ROW: i64 = 8;
const MAX_ROWS: i64 = 8;
const MAX_BOARDS: i64 = 10;
const MAX_B_EXTRA: i64 = 3;
const UPPER_W_MINUS: i64 = 80;
const UPPER_L_MINUS: i64 = 5;
const THIN: [(i64, i64); 4] = [(30, 2500), (50, 1600), (100, 2000), (100, 2500)];

pub const AXIS_NAMES: [&str; 3] = ["A(枚数最小)", "B(種類最小)", "C(カット1枚許容)"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sku {
    pub width: i64,
    pub length: i64,
    pub thin: bool,
}

/// 1行の幅構成
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    pub dims: Vec<i64>,
    pub qty: Vec<i64>,
    pub thin_qty: [i64; 3],
    pub thin_th: [i64; 3],
    pub width: i64,
    pub boards: i64,
    pub w_cut: i64,
    pub n_sku: i64,
    pub over_w: i64,
}

/// 候補1件(行高は2種まで + 丈補填の行)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cand {
    pub h1: i64,
    pub n1: i64,
    pub c1: Arc<Row>,
    pub h2: i64,
    pub n2: i64,
    pub c2: Option<Arc<Row>>,
    pub thin_rows: Vec<i64>,
    pub cuts: i64,
    pub board_count: i64,
    pub type_count: i64,
    pub tier: i64,
    pub tot_w: i64,
    pub tot_l: i64,
    pub over_w: i64,
    pub over_l: i64,
}

impl Cand {
    /// 画面に出るものが同じかを見る鍵
    pub fn signature(&self) -> J {
        let row = |c: &Row, h: i64, n: i64| json!([h, n, c.dims, c.qty, c.thin_qty, c.thin_th, c.width, c.w_cut]);
        json!([row(&self.c1, self.h1, self.n1), self.c2.as_ref().map(|c| row(c, self.h2, self.n2)), self.thin_rows])
    }
    fn width_cuts(&self) -> i64 {
        self.c1.w_cut * self.n1 + self.c2.as_ref().map_or(0, |c| c.w_cut * self.n2)
    }
    /// 丈方向で最後の行を切る案か
    pub fn is_length_cut(&self) -> bool {
        self.cuts > self.width_cuts()
    }
    pub fn json(&self) -> J {
        json!([self.signature(), self.cuts, self.board_count, self.type_count, self.tier, self.tot_w, self.tot_l, self.over_w, self.over_l])
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub w: (i64, i64),
    pub l: (i64, i64),
    pub over: (i64, i64),
    pub cut_w: i64,
}

pub fn build_stock(boards: &[Board]) -> Vec<Sku> {
    let mut seen = HashSet::new();
    boards
        .iter()
        .filter(|b| seen.insert((b.width, b.length)))
        .map(|b| Sku { width: b.width, length: b.length, thin: THIN.iter().any(|&t| t == (b.width, b.length) || t == (b.length, b.width)) })
        .collect()
}

pub fn bounds(is_upper: bool, share: bool, product: &Product, palette: &Palette) -> Bounds {
    if is_upper && !share {
        return Bounds {
            w: (product.width - UPPER_W_MINUS, product.width - 1),
            l: (product.length - UPPER_L_MINUS, product.length + 50),
            over: (product.width, product.length),
            cut_w: product.width - CUT_UPPER_MINUS,
        };
    }
    Bounds { w: (product.width - 20, palette.width + 50), l: (product.length - 20, scaled(palette.length)), over: (palette.width, palette.length), cut_w: palette.width }
}

// ------------------------------------------------------------------ 行構成
struct Rows<'a> {
    cores: Vec<i64>,
    th: [i64; 3],
    b: &'a Bounds,
    limit: i64,
    qty: Vec<i64>,
    out: Vec<Row>,
}

fn span(th: i64, max: i64) -> std::ops::RangeInclusive<i64> {
    0..=if th != 0 { max.max(0) } else { 0 }
}

impl Rows<'_> {
    fn go(&mut self, i: usize, cur: i64, n: i64) {
        if cur > self.limit || n > MAX_PER_ROW || n > MAX_BOARDS {
            return;
        }
        if i >= self.cores.len() {
            if cur > self.b.w.1 {
                if n >= 1 {
                    self.add(n, [0; 3], if self.b.cut_w > 0 { self.b.cut_w } else { self.b.w.1 }, 1);
                }
                return;
            }
            let (t, max) = (self.th, MAX_THIN_PER as i64);
            for a in span(t[0], max) {
                for b in span(t[1], max - a) {
                    for c in span(t[2], max - a - b) {
                        let width = cur + a * t[0] + b * t[1] + c * t[2];
                        if (1..=MAX_BOARDS).contains(&(n + a + b + c)) && self.b.w.0 <= width && width <= self.b.w.1 {
                            self.add(n, [a, b, c], width, 0);
                        }
                    }
                }
            }
            return;
        }
        let d = self.cores[i];
        let mut m = 0;
        while cur + d * m <= self.limit && n + m <= MAX_PER_ROW {
            self.qty[i] = m;
            self.go(i + 1, cur + d * m, n + m);
            self.qty[i] = 0;
            m += 1;
        }
    }

    fn add(&mut self, n: i64, thin_qty: [i64; 3], width: i64, w_cut: i64) {
        let (dims, qty): (Vec<i64>, Vec<i64>) = self.cores.iter().zip(&self.qty).filter(|(_, q)| **q > 0).map(|(d, q)| (*d, *q)).unzip();
        let row = Row {
            thin_qty,
            thin_th: self.th,
            width,
            boards: n + thin_qty.iter().sum::<i64>(),
            w_cut,
            n_sku: dims.len() as i64 + thin_qty.iter().filter(|q| **q > 0).count() as i64,
            over_w: (width - self.b.over.0).max(0),
            dims,
            qty,
        };
        // 4つの指標ぜんぶで負けていれば捨てる(先に残したものとだけ比べる)
        if !self.out.iter().any(|k| k.boards <= row.boards && k.n_sku <= row.n_sku && k.w_cut <= row.w_cut && k.over_w <= row.over_w) {
            self.out.push(row);
        }
    }
}

fn row_comps(stock: &[Sku], height: i64, b: &Bounds) -> Vec<Arc<Row>> {
    let (mut cores, mut max): (Vec<i64>, i64) = (vec![], 0);
    for s in stock.iter().filter(|s| !s.thin) {
        let d = if s.width == height { s.length } else if s.length == height { s.width } else { 0 };
        if d > 0 && !cores.contains(&d) {
            cores.push(d);
        }
        max = max.max(s.width).max(s.length);
    }
    if cores.is_empty() {
        return vec![];
    }
    cores.sort_by(|a, b| b.cmp(a));
    let (mut th, mut n) = ([0; 3], 0);
    for s in stock.iter().filter(|s| s.thin && s.length >= height) {
        if th[..n].contains(&s.width) {
            continue;
        }
        if n >= MAX_THIN_PER {
            crate::say!("packaging_tool.tiling_algorithm", "細ボードの厚みが3種類を超えました: {} を無視します", s.width);
            continue;
        }
        th[n] = s.width;
        n += 1;
    }
    let mut rows = Rows { qty: vec![0; cores.len()], cores, th, b, limit: b.w.1 + max, out: vec![] };
    rows.go(0, 0, 0);
    rows.out.into_iter().map(Arc::new).collect()
}

// ------------------------------------------------------------------ 行高の組み合わせ
fn tier(over: i64) -> i64 {
    match over {
        ..=50 => 0,
        51..=200 => 1,
        _ => 2,
    }
}

fn count_skus(rows: [(Option<&Row>, i64); 2], thin: &[i64]) -> i64 {
    let mut keys = HashSet::new();
    let mut put = |a: i64, b: i64| {
        keys.insert((a.min(b), a.max(b)));
    };
    for (c, h) in rows {
        let Some(c) = c else { continue };
        c.dims.iter().for_each(|d| put(*d, h));
        (0..3).filter(|&i| c.thin_qty[i] > 0).for_each(|i| put(c.thin_th[i], 9999));
    }
    thin.iter().for_each(|t| put(*t, 9999));
    keys.len() as i64
}

type Level<'a> = (i64, i64, &'a Arc<Row>);

#[allow(clippy::too_many_arguments)]
fn cand(a: Level, second: Option<Level>, thin: Vec<i64>, cuts: i64, boards: i64, tot_w: i64, tot_l: i64, b: &Bounds) -> Cand {
    let thin: Vec<i64> = thin.into_iter().filter(|t| *t > 0).take(MAX_THIN_ROW as usize).collect();
    let (over_w, over_l) = ((tot_w - b.over.0).max(0), (tot_l - b.over.1).max(0));
    let (h2, n2) = second.map_or((0, 0), |s| (s.0, s.1));
    Cand {
        h1: a.0,
        n1: a.1,
        c1: a.2.clone(),
        h2,
        n2,
        c2: second.map(|s| s.2.clone()),
        cuts,
        board_count: boards,
        type_count: count_skus([(Some(a.2), a.0), (second.map(|s| &**s.2), h2)], &thin),
        tier: tier(over_w + over_l),
        tot_w,
        tot_l,
        over_w,
        over_l,
        thin_rows: thin,
    }
}

fn thin_rows(out: &mut Vec<Cand>, a: Level, second: Option<Level>, base: i64, rem: i64, th: &[i64], b: &Bounds) {
    let t = [0, 1, 2].map(|i| th.get(i).copied().unwrap_or(0));
    let max = MAX_THIN_ROW.min(rem);
    let of = |f: fn(&Row) -> i64| f(a.2) * a.1 + second.map_or(0, |s| f(s.2) * s.1);
    for x in span(t[0], max) {
        for y in span(t[1], max - x) {
            for z in span(t[2], max - x - y) {
                let total = base + x * t[0] + y * t[1] + z * t[2];
                if total < b.l.0 || total > b.l.1 {
                    continue;
                }
                let thin = [(x, t[0]), (y, t[1]), (z, t[2])].into_iter().flat_map(|(n, t)| std::iter::repeat_n(t, n as usize)).collect();
                let width = a.2.width.max(second.map_or(i64::MIN, |s| s.2.width));
                out.push(cand(a, second, thin, of(|r| r.w_cut), of(|r| r.boards) + x + y + z, width, total, b));
            }
        }
    }
}

/// 候補をすべて作る
pub fn solve(stock: &[Sku], b: &Bounds) -> Vec<Cand> {
    let dims: BTreeSet<i64> = stock.iter().flat_map(|s| [s.width, s.length]).collect();
    let table: Vec<(i64, Vec<Arc<Row>>)> = dims.into_iter().filter(|d| *d <= b.l.1).map(|d| (d, row_comps(stock, d, b))).filter(|t| !t.1.is_empty()).collect();
    let thicks: Vec<i64> = stock.iter().filter(|s| s.thin && s.length >= b.over.0).map(|s| s.width).collect::<BTreeSet<_>>().into_iter().collect();
    let mut out = vec![];
    for (i, (h1, comps)) in table.iter().enumerate() {
        for c1 in comps {
            let p1 = c1.boards;
            for n1 in 1..=MAX_ROWS {
                if p1 * n1 > MAX_BOARDS {
                    break;
                }
                let base = n1 * h1;
                let a = (*h1, n1, c1);
                if base > b.l.1 {
                    if base - h1 < b.l.0 {
                        out.push(cand(a, None, vec![], c1.w_cut * n1 + p1, p1 * n1, c1.width, b.over.1, b));
                    }
                    break;
                }
                let rem = MAX_BOARDS - p1 * n1;
                thin_rows(&mut out, a, None, base, rem, &thicks, b);
                for (h2, comps2) in &table[..i] {
                    for c2 in comps2.iter().filter(|c| c.boards > 0 && c.boards <= rem) {
                        for n2 in 1..=MAX_ROWS - n1 {
                            let base2 = base + n2 * h2;
                            if c2.boards * n2 > rem || base2 > b.l.1 {
                                break;
                            }
                            thin_rows(&mut out, a, Some((*h2, n2, c2)), base2, rem - c2.boards * n2, &thicks, b);
                        }
                    }
                }
            }
        }
    }
    out
}

/// A(枚数最小)/ B(種類最小)/ C(カット1枚まで)
pub fn pick_axes(cands: &[Cand]) -> [Option<&Cand>; 3] {
    let a = cands.iter().filter(|c| c.cuts == 0).min_by_key(|c| (c.board_count, c.tier, c.type_count));
    let b = cands.iter().filter(|c| c.cuts == 0).min_by_key(|c| (c.type_count, c.board_count, c.tier));
    let c = cands.iter().filter(|c| c.cuts <= 1).min_by_key(|c| (c.board_count, c.cuts, c.tier, c.type_count));
    let many = matches!((a, b), (Some(a), Some(b)) if b.board_count > a.board_count + MAX_B_EXTRA);
    [a, if many { None } else { b }, c]
}

// ------------------------------------------------------------------ 候補 → 選定リスト
fn thin_pair(th: i64, cover: i64) -> (i64, i64) {
    match th {
        50 => (50, 1600),
        100 => (100, if cover <= 2000 { 2000 } else { 2500 }),
        _ => (th, 2500),
    }
}

fn put(out: &mut Vec<Sel>, (w, l): (i64, i64), count: i64, tag: &str) {
    if count <= 0 {
        return;
    }
    match out.iter_mut().find(|s| s.is(w, l) && s.tag == tag) {
        Some(s) => s.count += count,
        None => out.push(Sel::new(w, l, count, tag)),
    }
}

fn put_row(out: &mut Vec<Sel>, c: &Row, h: i64, rows: i64, cut: bool) {
    if rows <= 0 {
        return;
    }
    for (i, &d) in c.dims.iter().enumerate() {
        let size = (d.min(h), d.max(h));
        if cut {
            put(out, size, c.qty[i] * rows, TAG_CUT_PREMISE);
        } else if c.w_cut > 0 && i + 1 == c.dims.len() {
            put(out, size, (c.qty[i] - 1) * rows, TAG_MAIN);
            put(out, size, rows, TAG_CUT_PREMISE);
        } else {
            put(out, size, c.qty[i] * rows, TAG_MAIN);
        }
    }
    for i in (0..3).filter(|&i| c.thin_qty[i] > 0) {
        put(out, thin_pair(c.thin_th[i], h), c.thin_qty[i] * rows, TAG_WIDTH_FILL);
    }
}

pub fn selected(c: &Cand) -> Vec<Sel> {
    let mut out = vec![];
    let cut = c.is_length_cut();
    put_row(&mut out, &c.c1, c.h1, c.n1 - cut as i64, false);
    if cut {
        put_row(&mut out, &c.c1, c.h1, 1, true);
        crate::say!("packaging_tool.tiling_algorithm", "[敷詰]cand_to_selected: 丈カットの案 → 最後の行をカット前提に");
    }
    if let Some(c2) = &c.c2 {
        put_row(&mut out, c2, c.h2, c.n2, false);
    }
    for &t in &c.thin_rows {
        put(&mut out, thin_pair(t, c.c1.width), 1, TAG_LENGTH_FILL);
    }
    out
}

// ------------------------------------------------------------------ 配置
/// 幅補填が無く、基準の幅より狭い行だけ中央へ寄せる
fn center_offset(c: &Row, over_w: i64) -> i64 {
    if c.thin_qty == [0; 3] && c.width < over_w { (over_w - c.width) / 2 } else { 0 }
}

struct Seq<'a> {
    plan: &'a mut Plan,
    category: &'a str,
    n: i64,
}

impl Seq<'_> {
    #[allow(clippy::too_many_arguments)]
    fn put(&mut self, (w, l): (i64, i64), x: i64, y: i64, rotate: bool, cut: (i64, i64), fill: bool) {
        self.n += 1;
        let piece = Piece { id: self.n, instance_id: format!("{}_T{}", self.category, self.n), ..Piece::new(w, l, self.category) };
        self.plan.place(x, y, &piece, rotate, How { bypass: true, cut, fill });
    }

    fn one(&mut self, d: i64, h: i64, x: i64, y: i64, limit: i64, thin: bool) {
        let size = if thin { thin_pair(d, h) } else { (d.min(h), d.max(h)) };
        let w = d.min(limit - y);
        if w > 0 {
            self.put(size, x, y, size.0 != d, (w, h), thin);
        }
    }

    /// 1行。幅補填が2枚以上なら上下に振り分ける(半分が上)
    fn row(&mut self, c: &Row, h: i64, x: i64, over_w: i64) {
        let thins: Vec<i64> = (0..3).flat_map(|i| std::iter::repeat_n(c.thin_th[i], c.thin_qty[i] as usize)).collect();
        let (top, bottom) = thins.split_at(thins.len() / 2);
        let mut y = center_offset(c, over_w);
        let limit = c.width + y;
        for &t in top {
            self.one(t, h, x, y, limit, true);
            y += t;
        }
        for (&d, &q) in c.dims.iter().zip(&c.qty) {
            for _ in 0..q {
                if y >= limit {
                    break;
                }
                self.one(d, h, x, y, limit, false);
                y += d.min(limit - y);
            }
        }
        for &t in bottom {
            self.one(t, h, x, y, limit, true);
            y += t;
        }
    }
}

pub fn place(plan: &mut Plan, c: &Cand, category: &str) {
    let over_w = plan.limit_width(category);
    let mut s = Seq { plan, category, n: 0 };
    let mut x = 0;
    for _ in 0..c.n1 {
        s.row(&c.c1, c.h1, x, over_w);
        x += c.h1;
    }
    if let Some(c2) = &c.c2 {
        for _ in 0..c.n2 {
            s.row(c2, c.h2, x, over_w);
            x += c.h2;
        }
    }
    // 丈補填の行は、幅いっぱいに寝かせる。幅方向の位置はメインの行とそろえる
    let y = center_offset(&c.c1, over_w);
    for &t in &c.thin_rows {
        s.put(thin_pair(t, c.c1.width), x, y, true, (c.c1.width, t), true);
        x += t;
    }
}
