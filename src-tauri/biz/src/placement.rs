//! 配置図の自動配置(`placement_{types,fit,fill,try,algorithm}.py` の移し)
//!
//! X = 丈方向 / Y = 幅方向。単位は mm。

use serde_json::{json, Value as J};

use crate::board_select::narrow_lower_x_start;
use crate::board_select::PROTEC_TOLERANCE;
use crate::boards::*;
use crate::say;

const FIT: &str = "packaging_tool.placement.fit";
const FILLER: &str = "packaging_tool.placement.fill";
const TRY: &str = "packaging_tool.placement.try";
const ALG: &str = "packaging_tool.placement_algorithm";

const TAG_Y_STACK: &str = "Y積み";
const GRID_STEP: usize = 20;
const SNAP_STEP: usize = 5;
const FINE_RANGE: i64 = 20;
const X_OVERHANG_LIMIT: i64 = 80;
const UPPER_SCAN_MARGIN: i64 = 200;
pub const CUT_UPPER_MINUS: i64 = 20;
const FAR: f64 = 1e15;

/// 置くボード(1枚ぶん)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Piece {
    pub id: i64,
    pub width: i64,
    pub length: i64,
    pub instance_id: String,
    pub category: String,
}

impl Piece {
    pub fn new(width: i64, length: i64, category: &str) -> Self {
        Piece { width, length, category: category.into(), ..Default::default() }
    }
    fn of(b: &Sel, i: usize, category: &str, prefix: &str) -> Self {
        Piece { id: i as i64 + 1, width: b.width, length: b.length, instance_id: format!("{category}_{prefix}{}", i + 1), category: category.into() }
    }
    fn dims(&self, rotate: bool) -> (i64, i64) {
        if rotate { (self.length, self.width) } else { (self.width, self.length) }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Placed {
    pub id: i64,
    pub width: i64,
    pub length: i64,
    pub instance_id: String,
    pub x: i64,
    pub y: i64,
    pub category: String,
    pub original_width: i64,
    pub original_length: i64,
    pub is_fill: bool,
}

impl Placed {
    pub fn json(&self) -> J {
        json!([self.id, self.width, self.length, self.instance_id, self.x, self.y, self.category, self.original_width, self.original_length, self.is_fill])
    }
    fn hits(&self, x: i64, y: i64, w: i64, l: i64) -> bool {
        x < self.x + self.length && x + l > self.x && y < self.y + self.width && y + w > self.y
    }
}

/// 切って置いたボード
#[derive(Debug, Clone, PartialEq)]
pub struct Trimmed {
    pub category: String,
    pub width: i64,
    pub length: i64,
    pub placed_width: i64,
    pub placed_length: i64,
    pub count: i64,
}

fn sheets(n: i64) -> String {
    if n > 1 { format!(" × {n}枚") } else { String::new() }
}

impl Trimmed {
    pub fn label(&self) -> String {
        let mut cuts = vec![];
        if self.placed_width < self.width {
            cuts.push(format!("幅カット{}mm", self.width - self.placed_width));
        }
        if self.placed_length < self.length {
            cuts.push(format!("丈カット{}mm", self.length - self.placed_length));
        }
        let cuts = if cuts.is_empty() { "カット".into() } else { cuts.join("・") };
        format!("{} {}x{} → {}x{}{}({cuts})", self.category, self.width, self.length, self.placed_width, self.placed_length, sheets(self.count))
    }
}

/// 置けなかったボード
#[derive(Debug, Clone, PartialEq)]
pub struct Unplaced {
    pub category: String,
    pub width: i64,
    pub length: i64,
    pub count: i64,
    pub reason: String,
}

impl Unplaced {
    pub fn label(&self) -> String {
        format!("{} {}x{}{}: {}", self.category, self.width, self.length, sheets(self.count), self.reason)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub palette: Palette,
    pub product: Product,
    pub placed: Vec<Placed>,
    pub lower_order: Vec<Sel>,
    pub upper_order: Vec<Sel>,
    pub protec: Protec,
    pub is_protec_mode: bool,
    pub cut_info: Cuts,
    pub unplaced: Vec<Unplaced>,
    pub trimmed: Vec<Trimmed>,
}

/// 置き方の指定(境界を見ない・切った寸法・補填か)
#[derive(Debug, Clone, Copy, Default)]
pub struct How {
    pub bypass: bool,
    pub cut: (i64, i64),
    pub fill: bool,
}

impl Plan {
    pub fn new(palette: Palette, product: Product) -> Self {
        Plan { palette, product, ..Default::default() }
    }
    pub fn limit_width(&self, category: &str) -> i64 {
        if category == UPPER { self.product.width } else { self.palette.width }
    }
    fn of<'a>(&'a self, category: &'a str) -> impl Iterator<Item = &'a Placed> {
        self.placed.iter().filter(move |p| p.category == category)
    }

    fn explain(&self, w: i64, l: i64, category: &str) -> String {
        let (base_w, limit_w, base_l, limit_l, wn, ln) = if category == UPPER {
            (self.product.width, self.product.width, self.product.length, self.product.length + X_OVERHANG_LIMIT, "製品幅", "製品丈")
        } else {
            (self.palette.width, scaled(self.palette.width), self.palette.length, self.palette.length, "パレット幅", "パレット丈")
        };
        let bound = |base: i64, limit: i64| if limit == base { format!("{base}mm") } else { format!("{base}mm(はみ出し許容を入れて{limit}mm)") };
        let fits: Vec<i64> = [(w, l), (l, w)].into_iter().filter(|x| x.0 <= limit_w).map(|x| x.1).collect();
        let Some(shortest) = fits.into_iter().min() else {
            return format!("幅が{wn}{}を超えています(どちらの向きでも {}mm)", bound(base_w, limit_w), w.min(l));
        };
        if shortest > limit_l {
            return format!("丈が{ln}{}を超えています(入る向きで {shortest}mm)", bound(base_l, limit_l));
        }
        "寸法は入りますが、置ける場所が残っていません(先のボードで埋まっています)".into()
    }

    fn free(&self, x: i64, y: i64, w: i64, l: i64, category: &str) -> bool {
        !self.placed.iter().any(|p| p.category == category && p.hits(x, y, w, l))
    }

    pub fn can_place(&self, x: i64, y: i64, b: &Piece, rotate: bool) -> bool {
        let (w, l) = b.dims(rotate);
        if b.category == UPPER {
            if x < 0 || x >= self.product.length || y < 0 || y + w > self.product.width + UPPER_WIDTH_TOLERANCE {
                return false;
            }
        } else if x < 0 || (y as f64) < -w as f64 * (self.palette.overhang_ratio - 1.0) || y + w > scaled(self.palette.width) {
            return false;
        }
        self.free(x, y, w, l, &b.category)
    }

    pub fn place(&mut self, x: i64, y: i64, b: &Piece, rotate: bool, how: How) -> bool {
        if !how.bypass && !self.can_place(x, y, b, rotate) {
            say!(FIT, "配置失敗(最終チェック): {x},{y}");
            return false;
        }
        let (ow, ol) = b.dims(rotate);
        let (w, l) = if how.cut.0 > 0 && how.cut.1 > 0 { how.cut } else { (ow, ol) };
        self.placed.push(Placed {
            id: b.id,
            width: w,
            length: l,
            instance_id: format!("{}_{}", b.instance_id, self.placed.len() + 1),
            x,
            y,
            category: b.category.clone(),
            original_width: ow,
            original_length: ol,
            is_fill: how.fill,
        });
        say!(FIT, "配置完了: {} {w}x{l} at({x},{y}) isFill={}", b.category, yes(how.fill));
        true
    }

    // -------------------------------------------------------------- 補填
    fn effective_tag(&self, boards: &[Sel], i: usize, category: &str) -> String {
        let b = &boards[i];
        let tag = b.tag.trim();
        if !tag.is_empty() {
            return tag.into();
        }
        if b.short() > 100 || i == 0 {
            return String::new();
        }
        let main = orientation(boards[0].width, boards[0].length, self.limit_width(category), category).1;
        let gap = self.product.width - main;
        let tol = if category == UPPER { UPPER_WIDTH_TOLERANCE } else { PASS1_TOLERANCE };
        let tag = if gap <= tol { TAG_LENGTH_FILL } else { TAG_WIDTH_FILL };
        say!(FILLER, "GetEffectiveTag: {} [{category}] 主ボード幅={main} 製品幅={} 差={gap} 許容={tol} → {tag}", b.key(), self.product.width);
        tag.into()
    }

    /// 幅補填の列の数のうち、上側に置く数と、その幅
    fn upper_strips(&self, boards: &[Sel], category: &str) -> (usize, i64) {
        let s: Vec<i64> = (0..boards.len()).filter(|&i| self.effective_tag(boards, i, category) == TAG_WIDTH_FILL).map(|i| boards[i].short()).collect();
        if s.len() < 2 {
            return (0, 0);
        }
        let n = s.len() / 2;
        let offset = s[..n].iter().sum();
        say!(ALG, "{category} 幅補填振り分け: 計{}本 → 上{n}本/下{}本 主ボードYオフセット={offset}", s.len(), s.len() - n);
        (n, offset)
    }

    fn place_length_fills(&mut self, boards: &[Sel], category: &str) {
        let limit = self.limit_width(category);
        for i in 0..boards.len() {
            if self.effective_tag(boards, i, category) != TAG_LENGTH_FILL {
                continue;
            }
            let b = &boards[i];
            let piece = Piece::of(b, i, category, "LF_");
            let (short, long) = (b.short(), b.long());
            if long > limit {
                self.cut_info.set_default(&b.key(), short);
                say!(FILLER, "[丈補填][幅カット] {} 幅{long}→{limit}mmへカット", b.key());
            }
            let w = long.min(limit);
            for _ in 0..b.count {
                let x = self.of(category).map(|p| p.x + p.length).fold(0, i64::max);
                if let Some(p) = self.of(category).find(|p| p.hits(x, 0, w, short)) {
                    say!(FILLER, "CheckLengthFillOverlap: 重なり検出 placeX={x} bShort={short} limitW={w} vs pb({},{} {}x{})", p.x, p.y, p.length, p.width);
                    say!(FILLER, "[丈補填配置] 重なり検出 → スキップ {} at({x},0)", b.key());
                    break;
                }
                say!(FILLER, "[丈補填配置] {} at({x},0) placeW={w} bL={short} needsFillCut={}", b.key(), yes(long > limit));
                self.place(x, 0, &piece, b.length > b.width, How { bypass: true, cut: (w, short), fill: true });
            }
        }
    }

    // -------------------------------------------------------------- 探して置く
    fn search(&self, b: &Piece, rotate: bool, mut waste: f64, y_start: i64) -> Option<(i64, i64)> {
        let (w, l) = b.dims(rotate);
        let (end_y, end_x) =
            if b.category == UPPER { (self.limit_width(UPPER) - w, self.palette.length * 5) } else { (scaled(self.palette.width) - w, self.palette.length - l) };
        if end_y < 0 || y_start > end_y {
            return None;
        }
        let mut best = None;
        let mut see = |x: i64, y: i64, best: &mut Option<(i64, i64)>| {
            let v = (x + y) as f64;
            if v < waste && self.can_place(x, y, b, rotate) {
                waste = v;
                *best = Some((x, y));
            }
        };
        for y in (y_start..=end_y).step_by(GRID_STEP) {
            for x in (0..=end_x).step_by(GRID_STEP) {
                see(x, y, &mut best);
            }
        }
        if b.category == LOWER {
            for p in self.of(&b.category) {
                for y in (y_start..=end_y).step_by(SNAP_STEP) {
                    see(p.x + p.length, y, &mut best);
                }
            }
        }
        let (bx, by) = best?;
        for y in y_start.max(by - FINE_RANGE)..=(by + FINE_RANGE).min(end_y) {
            for x in (bx - FINE_RANGE).max(0)..=bx + FINE_RANGE {
                see(x, y, &mut best);
            }
        }
        best
    }

    fn place_inside(&mut self, b: &Piece, y_start: i64) -> bool {
        let target = self.limit_width(&b.category);
        let (dn, dr) = ((b.width - target).abs(), (b.length - target).abs());
        let near = dn <= dr;
        let size = format!("{}x{}", b.width, b.length);
        let mut straight = near;
        if self.is_protec_mode && b.category == LOWER {
            let ok = |v: i64| self.product.width >= v && v >= self.product.width - PROTEC_TOLERANCE;
            let (n, r) = (ok(b.width), ok(b.length));
            straight = match (n, r) {
                (true, false) => true,
                (false, true) => false,
                _ => near,
            };
            if !n && !r {
                say!(
                    TRY,
                    "TryPlaceInsidePalette[プロテック][警告] {size} はどちらの向きも製品幅許容(-{PROTEC_TOLERANCE}mm〜0mm)を満たしません。SelectProtecLowerBoardsを経由しない追加の可能性があります。productWidth={}",
                    self.product.width
                );
            }
            say!(TRY, "TryPlaceInsidePalette[プロテック]: {size} target={target} protecTol={PROTEC_TOLERANCE} normalOK={} rotatedOK={} normalFirst={}", yes(n), yes(r), yes(straight));
        }
        say!(TRY, "TryPlaceInsidePalette: {size} target={target} distN={dn} distR={dr} normalFirst={}", yes(straight));
        for rotate in [!straight, straight] {
            if let Some((x, y)) = self.search(b, rotate, FAR, y_start) {
                return self.place(x, y, b, rotate, How::default());
            }
        }
        false
    }

    fn place_fixed(&mut self, b: &Piece, rotate: bool, y_start: i64) -> bool {
        let waste = self.palette.length as f64 * self.palette.width as f64 * 10.0;
        match self.search(b, rotate, waste, y_start) {
            Some((x, y)) => self.place(x, y, b, rotate, How::default()),
            None => false,
        }
    }

    fn place_upper_at(&mut self, b: &Piece, y: i64, state: &mut Turned) -> bool {
        let limit = self.limit_width(&b.category);
        let (rot, eff_w, eff_l) = orientation(b.width, b.length, limit - y, &b.category);
        say!(TRY, "TryPlaceUpperWithYOffset: {}x{} yOffset={y} limitW={limit} remainingY={} effW={eff_w} effL={eff_l} rot={}", b.width, b.length, limit - y, yes(rot));
        if !state.placed {
            *state = Turned { placed: true, rotation: rot };
        }
        let (w, l) = b.dims(state.rotation);
        if y + w > limit + UPPER_WIDTH_TOLERANCE {
            say!(TRY, "  Y方向オーバー → 配置不可");
            return false;
        }
        let end = (self.of(UPPER).map(|p| p.x + p.length).fold(0, i64::max) + eff_l + UPPER_SCAN_MARGIN).max(self.product.length);
        let spot = (0..=end).step_by(GRID_STEP).find(|&x| x + l <= self.product.length + X_OVERHANG_LIMIT && y + w <= limit && self.free(x, y, w, l, &b.category));
        say!(TRY, "  bestX={}", spot.unwrap_or(-1));
        match spot {
            Some(x) => self.place(x, y, b, state.rotation, How { bypass: true, ..Default::default() }),
            None => false,
        }
    }

    fn place_upper_length_fill(&mut self, b: &Piece) -> bool {
        let x = self.of(UPPER).filter(|p| p.y == 0).map(|p| p.x + p.length).fold(0, i64::max);
        let rotate = b.width < b.length;
        let (w, l) = b.dims(rotate);
        let top = self.of(UPPER).filter(|p| p.y == 0).map(|p| p.y + p.width).fold(0, i64::max);
        say!(TRY, "TryPlaceUpperLengthFill: {}x{} maxX={x} mainMaxY={top} → bW(Y)={w} bL(X)={l}", b.width, b.length);
        if w <= 0 || l <= 0 {
            return false;
        }
        if self.of(UPPER).any(|p| p.y == 0 && p.hits(x, 0, w, l)) {
            say!(TRY, "  重なり検出(主ボード) → 配置不可");
            return false;
        }
        self.place(x, 0, b, rotate, How { bypass: true, ..Default::default() })
    }

    fn place_companion(&mut self, b: &Piece, above: bool) -> bool {
        let category = b.category.as_str();
        let short = b.width.min(b.length);
        let mains = || self.of(category).filter(|p| !p.is_fill);
        let fills = || self.of(category).filter(|p| p.is_fill);
        let Some(gap) = mains().min_by_key(|p| p.y + p.width) else { return false };
        let (gap_x, min_end, main_min) = (gap.x, gap.y + gap.width, mains().map(|p| p.y).min().unwrap());
        let mut end = mains().map(|p| p.x + p.length).fold(0, i64::max);
        if category == UPPER {
            end = end.min(self.product.length);
        }
        let inside = |p: &&Placed| p.x >= gap_x && p.x < end;
        let row: Option<i64> = if above {
            fills().filter(|p| p.y < main_min).filter(inside).map(|p| p.y).min()
        } else {
            fills().map(|p| p.y).max().filter(|y| *y >= min_end)
        };
        let (mut y, mut from) = (if above { main_min - short } else { min_end }, 0);
        if let Some(row) = row {
            let reach = fills().filter(|p| p.y == row && (!above || inside(p))).map(|p| p.x + p.length).fold(0, i64::max);
            if reach < end {
                (y, from) = (row, reach);
            } else if above {
                y = row - short;
            } else {
                let tall = fills().filter(|p| p.y == row).map(|p| p.width).fold(0, i64::max);
                y = row + if tall <= 0 { short } else { tall };
            }
        }
        if above && y < 0 {
            say!(TRY, "TryPlaceYCompanion[上側] placeY={y} が負 → オフセット不足のため配置不可");
            return false;
        }
        let x = if from > 0 { from } else { gap_x };
        if x >= end {
            return false;
        }
        let rotate = b.width > b.length;
        let (w, l) = b.dims(rotate);
        let l = l.min(end - x);
        if l <= 0 {
            return false;
        }
        say!(TRY, "TryPlaceYCompanion{}: {}x{} → at({x},{y}) bW={w} bL={l}", if above { "[上側]" } else { "" }, b.width, b.length);
        self.place(x, y, b, rotate, How { bypass: true, cut: (w, l), fill: true })
    }

    // -------------------------------------------------------------- 1つの用途ぶん
    fn place_cut_premise(&mut self, b: &Sel, i: usize, category: &str) {
        let piece = Piece::of(b, i, category, "");
        let p = &self.protec;
        let (short, rotate, width) = if p.valid {
            (if p.eff_length != 0 { p.eff_length } else { p.orig_width.min(p.orig_length) }, p.is_rotated, p.cut_eff_width)
        } else {
            (b.short(), b.width < b.length, self.limit_width(category) - if category == UPPER { CUT_UPPER_MINUS } else { 0 })
        };
        let mut x = 0;
        for _ in 0..b.count {
            if x >= self.product.length {
                break;
            }
            self.place(x, 0, &piece, rotate, How { bypass: true, cut: (width, short), fill: false });
            x += short;
        }
    }

    fn place_trimmed(&mut self, b: &Sel, i: usize, category: &str, y: i64) -> i64 {
        let piece = Piece::of(b, i, category, "");
        let limit = self.limit_width(category);
        let (rot, eff_w, eff_l) = orientation(b.width, b.length, limit - y, category);
        let (base, bound, cut) = if category == UPPER {
            (self.product.length, self.product.width + UPPER_WIDTH_TOLERANCE, limit - CUT_UPPER_MINUS)
        } else {
            (self.palette.length, scaled(self.palette.width), limit)
        };
        let width = if y + eff_w <= bound { eff_w } else { (cut - y).max(0) };
        if width <= 0 {
            return 0;
        }
        let mut put = 0;
        for _ in 0..b.count {
            let mut starts: Vec<i64> = std::iter::once(0).chain(self.of(category).map(|p| p.x + p.length)).collect();
            starts.sort();
            let spot = starts.into_iter().map(|x| (x, eff_l.min(base - x))).find(|&(x, l)| l > 0 && self.can_place(x, y, &Piece::new(width, l, category), false));
            let Some((x, l)) = spot else { break };
            self.place(x, y, &piece, rot, How { bypass: true, cut: (width, l), fill: false });
            put += 1;
        }
        if put > 0 {
            let last = self.placed.last().unwrap();
            say!(ALG, "  {category} {}: はみ出す分を切って {put}枚置きました(→ {}x{})", b.key(), last.width, last.length);
            self.trimmed.push(Trimmed { category: category.into(), width: eff_w, length: eff_l, placed_width: last.width, placed_length: last.length, count: put });
        }
        put
    }

    /// 上用を、横向きに並べて重ねる方が丈に合うか
    fn y_stack(&self, b: &Piece, rot: bool, eff_l: i64) -> bool {
        let need = self.product.length - COVERED_TOLERANCE;
        let (w, l) = b.dims(!rot);
        if eff_l >= need || l < need || w <= 0 {
            return false;
        }
        let n = fd(self.product.width, w);
        let ok = n > 0 && self.product.width - w * n <= 50;
        if ok {
            say!(ALG, "  手動ボードをY積みに自動変換: {}x{}", b.width, b.length);
        }
        ok
    }

    pub fn place_list(&mut self, source: &[Sel], category: &str) -> Vec<Sel> {
        let mut boards = source.to_vec();
        if boards.is_empty() {
            return boards;
        }
        say!(ALG, "{category}ボード配置開始: {}種類", boards.len());
        let limit = self.limit_width(category);
        let (strips, offset) = self.upper_strips(&boards, category);
        let mut used = 0;
        let (mut rot, mut eff_w, mut eff_l) = (false, 0, 0);
        let mut last: Option<Placed> = None;
        for pass in [1, 2] {
            let mut y = offset;
            if pass == 2 {
                y = self.of(category).filter(|p| !p.is_fill).map(|p| p.y + p.width).fold(0, i64::max);
            }
            for i in 0..boards.len() {
                let b = boards[i].clone();
                let eff_tag = self.effective_tag(&boards, i, category);
                let filler = eff_tag == TAG_WIDTH_FILL || eff_tag == TAG_LENGTH_FILL;
                if eff_tag == TAG_CUT_PREMISE {
                    if pass == 1 {
                        self.place_cut_premise(&b, i, category);
                    }
                    continue;
                }
                if (pass == 1 && filler) || (pass == 2 && eff_tag != TAG_WIDTH_FILL) {
                    continue;
                }
                let above = pass == 2 && used < strips;
                if above {
                    used += 1;
                }
                let piece = Piece::of(&b, i, category, "");
                if pass == 1 {
                    (rot, eff_w, eff_l) = orientation(b.width, b.length, limit - y, category);
                }
                let stack = b.tag.trim() == TAG_Y_STACK || (category == UPPER && eff_tag.is_empty() && pass == 1 && self.y_stack(&piece, rot, eff_l));
                say!(ALG, "  {category}{}: {} Type=[{}]", piece.id, b.key(), if stack { TAG_Y_STACK } else { b.tag.trim() });
                let mut state = Turned { placed: false, rotation: rot };
                let mut length_fill = false;
                let mut put = 0;
                for _ in 0..b.count {
                    let ok = if stack {
                        let ok = self.place_fixed(&piece, b.width > b.length, 0);
                        if ok {
                            last = self.placed.last().cloned();
                            y += last.as_ref().unwrap().width;
                        }
                        ok
                    } else if pass == 2 {
                        (above && self.place_companion(&piece, true)) || self.place_companion(&piece, false)
                    } else if category == UPPER && i > 0 {
                        length_fill = b.short() > self.product.width - y + 5;
                        if length_fill { self.place_upper_length_fill(&piece) } else { self.place_upper_at(&piece, y, &mut state) }
                    } else if !state.placed {
                        let ok = self.place_inside(&piece, offset);
                        if ok {
                            last = self.placed.last().cloned();
                            let p = last.as_ref().unwrap();
                            state = Turned { placed: true, rotation: if category == UPPER { p.width == b.length } else { p.width != b.width } };
                        }
                        ok
                    } else {
                        self.place_fixed(&piece, state.rotation, offset)
                    };
                    if !ok {
                        break;
                    }
                    put += 1;
                }
                if put == 0 && pass == 1 && !b.tag.trim().is_empty() && !stack && !filler {
                    put = self.place_trimmed(&b, i, category, y);
                    if put > 0 {
                        last = self.placed.last().cloned();
                    }
                }
                if put == 0 {
                    let reason = self.explain(b.width, b.length, category);
                    say!(ALG, "  {category}{}: 置けませんでした ── {reason}", piece.id);
                    self.unplaced.push(Unplaced { category: category.into(), width: b.width, length: b.length, count: b.count, reason });
                }
                if pass == 1 && !stack {
                    if !length_fill {
                        y += match &last {
                            Some(p) if state.placed => p.width,
                            _ => eff_w,
                        };
                    }
                    if i == 0 && boards.len() > 1 {
                        sort_fills(&mut boards, limit - y);
                    }
                }
            }
            if pass == 1 {
                self.place_length_fills(&boards.clone(), category);
            }
        }
        boards
    }

    pub fn center(&mut self, category: &str) {
        let limit = self.limit_width(category);
        let mut at: Vec<usize> = (0..self.placed.len()).filter(|&i| self.placed[i].category == category).collect();
        at.sort_by_key(|&i| (self.placed[i].x, self.placed[i].length));
        let (mut groups, mut reach): (Vec<Vec<usize>>, i64) = (vec![], 0);
        for i in at {
            let p = &self.placed[i];
            match groups.last_mut() {
                Some(g) if p.x < reach => {
                    g.push(i);
                    reach = reach.max(p.x + p.length);
                }
                _ => {
                    groups.push(vec![i]);
                    reach = p.x + p.length;
                }
            }
        }
        for g in groups {
            let fills = g.iter().filter(|&&i| self.placed[i].is_fill).count();
            let x = self.placed[g[0]].x;
            if fills > 0 && fills != g.len() {
                say!(ALG, "センタリング({category}): x={x} は幅補填の振り分けがあるので触りません");
                continue;
            }
            let min = g.iter().map(|&i| self.placed[i].y).min().unwrap();
            let max = g.iter().map(|&i| self.placed[i].y + self.placed[i].width).max().unwrap();
            let gap = limit - (max - min);
            if gap > 0 {
                let shift = gap / 2 - min;
                g.iter().for_each(|&i| self.placed[i].y += shift);
                if shift != 0 {
                    say!(ALG, "センタリング({category}): x={x} の {}枚を {shift} だけ寄せました (幅{} / 基準{limit})", g.len(), max - min);
                }
            }
        }
    }

    fn place_narrow(&mut self, boards: &[Sel], category: &str) {
        let upper = category == UPPER;
        let total: i64 = boards.iter().filter(|b| b.tag != TAG_LENGTH_FILL).map(Sel::short).sum();
        let mut y = fd(self.limit_width(category) - total, 2).max(0);
        let start = if upper { 0 } else { narrow_lower_x_start(&self.palette, &self.product) };
        let want = self.product.length;
        say!(ALG, "PlaceNarrowPaletteBoards({category}): totalNarrowW={total} yStart={y} xStart={start}");
        let (mut lane_y, mut lane_w, mut lane_end) = (0, 0, 0);
        for (i, b) in boards.iter().enumerate() {
            let (short, long, rotate) = (b.short(), b.long(), b.length > b.width);
            if b.tag == TAG_LENGTH_FILL {
                if lane_w > 0 {
                    self.place(lane_end, lane_y, &Piece::of(b, i, category, "NF_"), rotate, How { bypass: true, cut: (lane_w, short), fill: true });
                    say!(ALG, "  {category}丈補填: {} at({lane_end},{lane_y}) 幅{lane_w}に切って厚み{short}", b.key());
                } else {
                    say!(ALG, "  {category}丈補填: 直前の帯が無いため配置しません {}", b.key());
                }
                continue;
            }
            let piece = Piece::of(b, i, category, "N_");
            let mut x = start;
            for _ in 0..b.count {
                let laid = x - start;
                if laid >= want {
                    break;
                }
                let l = long.min(if upper { want } else { want - laid });
                self.place(x, y, &piece, rotate, How { bypass: true, cut: (short, l), fill: false });
                say!(ALG, "  配置: {} at({x},{y}) 丈={l}", b.key());
                x += l;
            }
            (lane_y, lane_w, lane_end) = (y, short, x);
            y += short;
        }
    }

    pub fn json(&self) -> J {
        json!({
            "placed": self.placed.iter().map(Placed::json).collect::<Vec<_>>(),
            "lower_order": self.lower_order.iter().map(Sel::json).collect::<Vec<_>>(),
            "upper_order": self.upper_order.iter().map(Sel::json).collect::<Vec<_>>(),
            "cut_info": self.cut_info.json(),
            "unplaced": self.unplaced.iter().map(Unplaced::label).collect::<Vec<_>>(),
            "trimmed": self.trimmed.iter().map(Trimmed::label).collect::<Vec<_>>(),
        })
    }
}

struct Turned {
    placed: bool,
    rotation: bool,
}

/// 2行目からを、幅に入るもの → 入らないものの順に並べ替える
fn sort_fills(boards: &mut [Sel], remaining: i64) {
    boards[1..].sort_by_key(|b| b.short() > remaining + 5);
}

#[derive(Debug, Clone, Default)]
pub struct PlaceFlags {
    pub narrow_lower: bool,
    pub narrow_upper: bool,
    pub protec: Protec,
    pub is_protec_mode: bool,
}

pub fn auto_place(lower: &[Sel], upper: &[Sel], palette: &Palette, product: &Product, flags: &PlaceFlags) -> Plan {
    let mut plan = Plan { protec: flags.protec.clone(), is_protec_mode: flags.is_protec_mode, ..Plan::new(palette.clone(), *product) };
    for (boards, category, narrow) in [(lower, LOWER, flags.narrow_lower), (upper, UPPER, flags.narrow_upper)] {
        let order = if narrow {
            plan.place_narrow(boards, category);
            boards.to_vec()
        } else {
            let order = plan.place_list(boards, category);
            plan.center(category);
            order
        };
        if category == LOWER {
            plan.lower_order = order;
        } else {
            plan.upper_order = order;
        }
    }
    say!(ALG, "=== AutoPlaceBoards 完了: {}個配置 ===", plan.placed.len());
    plan
}
