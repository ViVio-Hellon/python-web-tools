//! 配置図・アングル図の描き方(業4。元: `packaging_tool/placement_render.py`・`angle_render.py`・`presenters/render_json.py`)。
//!
//! 画面へ渡す図の中身(矩形・色の名前)をつくる。色は画面の側の変数の名前(`--mat-…`)も付ける。

use serde_json::{json, Value as J};

use crate::boards::UPPER;
use crate::floor_plan::round;
use crate::placement::Placed;

const CUT_TOLERANCE: i64 = 3;
pub const CANVAS: (f64, f64) = (980.0, 460.0);
pub const ANGLE_CANVAS: (f64, f64) = (980.0, 136.0);
pub const VIEW_BOX: &str = "0 0 980 460";
pub const ANGLE_VIEW_BOX: &str = "0 0 980 136";
const THIN_LIMIT: f64 = 30.0;

const CUT_LINE: &str = "#dc2800";
const CUT_ZONE: &str = "#ff8c1e";
const BOARD_OUTLINE: &str = "#646464";
const FILL_OUTLINE: &str = "#8a6d1f";
const OVERHANG_LINE: &str = "#883c02";
const BARS: [&str; 6] = ["#4682b4", "#64b464", "#b48246", "#8246b4", "#46b482", "#b44646"];

fn fill_token(color: &str) -> String {
    match color {
        "" => "",
        "#c8ffc8" => "--mat-lower-fill",
        "#ffc8c8" => "--mat-upper-fill",
        CUT_ZONE => "--cut-zone",
        CUT_LINE | "#dc0000" => "--cut-line",
        "#3c78c8" => "--coded-30",
        "#50a050" => "--coded-50",
        "#783ca0" => "--coded-100",
        "#c83c3c" => "--coded-tiny",
        "#e67850" => "--coded-small",
        "#3c8c8c" => "--coded-other",
        "#e0c264" => "--mat-fill-fill",
        "#b4783c" => "--angle-pallet",
        "#8c8c8c" => "--faint",
        "#c80000" => "--angle-edge",
        "#a0a0a0" => "--angle-waste",
        "#ff0000" => "--state-error",
        "#3c3c3c" => "--angle-waste-fg",
        "#ffffff" => "--angle-bar-fg",
        c => return BARS.iter().position(|b| *b == c).map_or("--ink".into(), |i| format!("--angle-bar-{}", i + 1)),
    }
    .into()
}

fn line_token(color: &str, category: &str) -> &'static str {
    match color {
        "" => "",
        // アングル図の枠(脚・廃材)も同じ色だが、そちらは category が空 → 下用の線(いまの Python の答えのまま)
        BOARD_OUTLINE if category == UPPER => "--mat-upper-line",
        BOARD_OUTLINE => "--mat-lower-line",
        FILL_OUTLINE => "--mat-fill-line",
        OVERHANG_LINE => "--cut-line",
        _ => "--ink",
    }
}

fn px(v: f64) -> J {
    let r = round(v, 3);
    json!(if r == 0.0 { 0.0 } else { r })
}

// ------------------------------------------------------------------ 切る量
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Cut {
    /// 幅のカット量(0 なら切らない)
    pub width: i64,
    /// 丈のカット量(0 なら切らない)
    pub length: i64,
}

impl Cut {
    fn note(&self) -> String {
        let mut note = String::new();
        if self.length != 0 {
            note += &format!("←{}カット", self.length);
        }
        if self.width != 0 {
            note += &format!("↑{}カット", self.width);
        }
        note
    }
    pub fn of(p: &Placed) -> Cut {
        detect_cut(p.original_width, p.original_length, p.width, p.length)
    }
}

pub fn detect_cut(orig_w: i64, orig_l: i64, placed_w: i64, placed_l: i64) -> Cut {
    if orig_w <= 0 || orig_l <= 0 {
        return Cut::default();
    }
    let (ya, xa, yb, xb) = (orig_w - placed_w, orig_l - placed_l, orig_l - placed_w, orig_w - placed_l);
    let (ok_a, ok_b) = (ya >= -CUT_TOLERANCE && xa >= -CUT_TOLERANCE, yb >= -CUT_TOLERANCE && xb >= -CUT_TOLERANCE);
    let use_b = if ok_a && ok_b { yb.abs() + xb.abs() <= ya.abs() + xa.abs() } else { ok_b };
    let (x, y) = if use_b { (xb, yb) } else { (xa, ya) };
    Cut { width: if y > CUT_TOLERANCE { y } else { 0 }, length: if x > CUT_TOLERANCE { x } else { 0 } }
}

fn of<'a>(placed: &'a [Placed], category: &'a str) -> impl Iterator<Item = &'a Placed> + 'a {
    placed.iter().filter(move |p| p.category == category)
}

// ------------------------------------------------------------------ 使用率・はみ出し・足りない分
pub fn usage_ratio(placed: &[Placed], category: &str, palette_w: i64, palette_l: i64) -> f64 {
    let mut total = 0.0;
    for p in of(placed, category) {
        let l = if p.x + p.length > palette_l { (palette_l - p.x).max(0) } else { p.length };
        let w = if p.y + p.width > palette_w { (palette_w - p.y).max(0) } else { p.width };
        if l > 0 && w > 0 {
            total += (l * w) as f64;
        }
    }
    let area = palette_w as f64 * palette_l as f64;
    if placed.is_empty() || area <= 0.0 { 0.0 } else { total / area * 100.0 }
}

pub fn overhang_ratio(placed: &[Placed], category: &str, palette_w: i64, palette_l: i64) -> f64 {
    if palette_w == 0 || palette_l == 0 {
        return 0.0;
    }
    let mut total = 0.0;
    for p in of(placed, category) {
        let (right, bottom) = (p.x + p.length - palette_l, p.y + p.width - palette_w);
        if right > 0 {
            total += (right * p.width) as f64;
        }
        if bottom > 0 {
            total += (bottom * p.length) as f64;
        }
        if right > 0 && bottom > 0 {
            total -= right as f64 * bottom as f64;
        }
    }
    total / (palette_w as f64 * palette_l as f64) * 100.0
}

pub const NO_CUT: &str = "カットなし";

pub fn cut_summary(placed: &[Placed], category: &str, base_w: i64, base_l: i64) -> String {
    let (mut right, mut bottom, mut cut_l, mut cut_w) = (0, 0, 0, 0);
    for p in of(placed, category) {
        right = right.max(p.x + p.length - base_l);
        bottom = bottom.max(p.y + p.width - base_w);
        let cut = Cut::of(p);
        cut_l = cut_l.max(cut.length);
        cut_w = cut_w.max(cut.width);
    }
    let mut parts = vec![];
    if right > 0 {
        parts.push(format!("はみ出し丈カット: 約{right}mm"));
    }
    if bottom > 0 {
        parts.push(format!("はみ出し幅カット: 約{bottom}mm"));
    }
    if cut_l > CUT_TOLERANCE {
        parts.push(format!("ボード丈カット: {cut_l}mm"));
    }
    if cut_w > CUT_TOLERANCE {
        parts.push(format!("ボード幅カット: {cut_w}mm"));
    }
    if parts.is_empty() { NO_CUT.into() } else { parts.join("  ") }
}

pub fn coverage_deficit(placed: &[Placed], category: &str, product_w: i64, product_l: i64) -> String {
    let (mut max_x, mut max_y, mut min_x) = (0, 0, None::<i64>);
    for p in of(placed, category) {
        max_y = max_y.max(p.y + p.width);
        max_x = max_x.max(p.x + p.length);
        min_x = Some(min_x.map_or(p.x, |m| m.min(p.x)));
    }
    let say = |name: &str, deficit: i64| match deficit {
        d if d > CUT_TOLERANCE => format!("{name}-{d}mm"),
        d if d >= -CUT_TOLERANCE => format!("{name}OK"),
        d => format!("{name}+{}mm超", d.abs()),
    };
    format!("{}  {}", say("幅", product_w - max_y), say("丈", product_l - (max_x - min_x.unwrap_or(0))))
}

/// 状態の行の種類(足りない・切る・そのまま)
pub fn status_kind(cut: &str, deficit: &str) -> &'static str {
    if deficit.contains('-') {
        "deficit"
    } else if cut != NO_CUT {
        "cut"
    } else {
        "ok"
    }
}

// ------------------------------------------------------------------ 配置図
#[derive(Default)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    fill: String,
    outline: &'static str,
    caption: String,
    font: i64,
    line: f64,
    cx: Option<f64>,
    cy: Option<f64>,
}

impl Rect {
    fn mark(x: f64, y: f64, w: f64, h: f64, fill: &str, caption: &str) -> Self {
        Rect { x, y, w, h, fill: fill.into(), caption: caption.into(), font: 14, line: 1.0, ..Default::default() }
    }
    fn json(&self, category: &str) -> J {
        let mut o = json!({"x": px(self.x), "y": px(self.y), "width": px(self.w), "height": px(self.h), "fill": self.fill, "outline": self.outline, "caption": self.caption,
                           "font_size": self.font, "outline_width": px(self.line), "fill_token": fill_token(&self.fill), "line_token": line_token(self.outline, category)});
        for (key, v) in [("caption_cx", self.cx), ("caption_cy", self.cy)] {
            if let Some(v) = v {
                o[key] = px(v);
            }
        }
        o
    }
}

/// 主のボードと、その外に出ている補填を囲む箱(左・上・右・下)
fn bounds(placed: &[Placed], category: &str, base_l: i64, base_w: i64, min_side: i64) -> (i64, i64, i64, i64) {
    let (mut right, mut bottom, mut left, mut top) = (0, 0, i32::MAX as i64, i32::MAX as i64);
    for p in of(placed, category).filter(|p| !p.is_fill && p.width.min(p.length) >= min_side) {
        right = right.max(p.x + p.length);
        bottom = bottom.max(p.y + p.width);
        left = left.min(p.x);
        top = top.min(p.y);
    }
    if right == 0 && bottom == 0 {
        return (0, 0, base_l, base_w);
    }
    let (main_right, main_bottom) = (right, bottom);
    left = if left == i32::MAX as i64 { 0 } else { left };
    top = if top == i32::MAX as i64 { 0 } else { top };
    let main_top = top;
    for p in of(placed, category).filter(|p| p.is_fill) {
        if p.y >= main_bottom {
            bottom = bottom.max(p.y + p.width);
        }
        if p.y + p.width <= main_top {
            top = top.min(p.y);
        }
        if p.x >= main_right {
            right = right.max(p.x + p.length);
        }
    }
    (left, top, right, bottom)
}

fn strip_color(side: i64) -> Option<&'static str> {
    match side {
        30 => Some("#3c78c8"),
        50 => Some("#50a050"),
        100 => Some("#783ca0"),
        _ => None,
    }
}

fn caption_fits(caption: &str, font: i64, width: f64) -> bool {
    if caption.is_empty() {
        return true;
    }
    // Python の sum は左から順に足す(小数の丸めを合わせる。0 は整数から始まる)
    let em = |line: &str| line.chars().fold(0.0, |t, c| t + if c.is_ascii() { 0.6 } else { 1.0 });
    caption.split('\n').map(em).fold(f64::MIN, f64::max) * font as f64 <= width
}

/// 1つの側(下用/上用)の図
pub fn board_plan(placed: &[Placed], category: &str, base_w: i64, base_l: i64, narrow: bool) -> J {
    let (cw, ch) = CANVAS;
    let scale = if base_w <= 0 || base_l <= 0 { 0.0 } else { (cw * 0.9 / base_l as f64).min(ch * 0.9 / base_w as f64) };
    if scale <= 0.0 {
        return json!({"scale": 0.0, "offset_x": 0.0, "offset_y": 0.0, "border": null, "boards": [], "cut_marks": [], "legend": []});
    }
    let (bw, bl) = (base_w as f64, base_l as f64);
    let (mut ox, mut oy) = ((cw - bl * scale) / 2.0, (ch - bw * scale) / 2.0);
    let border = Rect { x: ox, y: oy, w: bl * scale, h: bw * scale, outline: "#000000", font: 14, line: 1.0, ..Default::default() };
    let (left, top, right, bottom) = bounds(placed, category, base_l, base_w, if narrow { 0 } else { 100 });
    if right <= base_l {
        ox += (base_l - right - left) as f64 / 2.0 * scale;
    }
    if bottom <= base_w {
        oy += (base_w - bottom - top) as f64 / 2.0 * scale;
    }
    let (frame_right, frame_bottom) = (ox + bl * scale, oy + bw * scale);
    let mut boards = vec![];
    let mut marks: Vec<Rect> = vec![];
    let mut legend: std::collections::BTreeMap<i64, String> = Default::default();
    for p in of(placed, category) {
        let (x, y, w, h) = (ox + p.x as f64 * scale, oy + p.y as f64 * scale, p.length as f64 * scale, p.width as f64 * scale);
        let side = p.width.min(p.length);
        let cut = Cut::of(p);
        let note = cut.note();
        let mut thin = w < THIN_LIMIT || h < THIN_LIMIT;
        let (mut caption, mut font) = (String::new(), 14);
        if !thin {
            (caption, font) = if h >= 60.0 {
                (format!("幅{}\n丈{}{}", p.width, p.length, if note.is_empty() { String::new() } else { format!("\n{note}") }), 24)
            } else if h >= 28.0 {
                (format!("幅{} 丈{}{}", p.width, p.length, if note.is_empty() { String::new() } else { format!(" {note}") }), 24)
            } else {
                (format!("幅{}", p.width), 22)
            };
            if !caption_fits(&caption, font, w) {
                (caption, font, thin) = (String::new(), 14, true);
            }
        }
        let strip = p.is_fill && side <= 100;
        let fill = if strip {
            strip_color(side).unwrap_or("#e0c264")
        } else if thin {
            strip_color(side).unwrap_or(if h < 6.0 { "#c83c3c" } else if h < 12.0 { "#e67850" } else { "#3c8c8c" })
        } else if category == UPPER {
            "#ffc8c8"
        } else {
            "#c8ffc8"
        };
        let over = p.x < 0 || p.y < 0 || p.x + p.length > base_l || p.y + p.width > base_w;
        let (outline, line) = if over { (OVERHANG_LINE, 2.5) } else if strip { (FILL_OUTLINE, 1.0) } else { (BOARD_OUTLINE, 1.0) };
        let (keep_right, keep_bottom) = ((x + w).min(frame_right), (y + h).min(frame_bottom));
        let rect = Rect {
            x, y, w, h, fill: fill.into(), outline, caption, font, line,
            cx: (keep_right < x + w).then(|| (x + keep_right) / 2.0),
            cy: (keep_bottom < y + h).then(|| (y + keep_bottom) / 2.0),
        };
        let mut o = rect.json(category);
        o["key"] = json!(board_key(category, p.original_width, p.original_length));
        o["title"] = json!(format!("幅{} × 丈{}", p.width, p.length));
        boards.push(o);
        if thin || (strip && [30, 50, 100].contains(&side)) {
            legend.entry(side).or_insert_with(|| fill.into());
        }
        if cut.length != 0 {
            marks.push(Rect::mark(x + w - 1.0, y, 3.0, h, CUT_LINE, ""));
            let zone = ((p.length + cut.length) as f64 * scale - w).min(frame_right - (x + w));
            if zone > 2.0 {
                marks.push(Rect::mark(x + w, y, zone, h, CUT_ZONE, "|||"));
            }
        }
        if cut.width != 0 {
            marks.push(Rect::mark(x, y + h - 1.0, w, 3.0, CUT_LINE, ""));
            let zone = ((p.width + cut.width) as f64 * scale - h).min(frame_bottom - (y + h));
            if zone > 2.0 {
                marks.push(Rect::mark(x, y + h, w, zone, CUT_ZONE, "==="));
            }
        }
    }
    let over_right: Vec<&Placed> = of(placed, category).filter(|p| p.x + p.length > base_l).collect();
    let over_bottom: Vec<&Placed> = of(placed, category).filter(|p| p.y + p.width > base_w).collect();
    for p in &over_right {
        marks.push(Rect::mark(frame_right, oy + p.y as f64 * scale, (p.x + p.length - base_l) as f64 * scale, p.width as f64 * scale, CUT_ZONE, "|||"));
    }
    for p in &over_bottom {
        marks.push(Rect::mark(ox + p.x as f64 * scale, frame_bottom, p.length as f64 * scale, (p.y + p.width - base_w) as f64 * scale, CUT_ZONE, "==="));
    }
    if let (Some(a), Some(b)) = (over_right.iter().map(|p| p.y).min(), over_right.iter().map(|p| p.y + p.width).max()) {
        marks.push(Rect::mark(frame_right - 1.0, oy + a as f64 * scale, 3.0, (b - a) as f64 * scale, CUT_LINE, ""));
    }
    if let (Some(a), Some(b)) = (over_bottom.iter().map(|p| p.x).min(), over_bottom.iter().map(|p| p.x + p.length).max()) {
        marks.push(Rect::mark(ox + a as f64 * scale, frame_bottom - 1.0, (b - a) as f64 * scale, 3.0, CUT_LINE, ""));
    }
    json!({"scale": px(scale), "offset_x": px(ox), "offset_y": px(oy), "border": border.json(category), "boards": boards,
           "cut_marks": marks.iter().map(|m| m.json(category)).collect::<Vec<_>>(), "legend": legend.iter().map(|(w, c)| json!([w, fill_token(c)])).collect::<Vec<_>>()})
}

/// 一覧の行と図の板を結ぶ印
pub fn board_key(category: &str, w: i64, l: i64) -> String {
    format!("{category}:{}x{}", w.min(l), w.max(l))
}

pub fn count(placed: &[Placed], category: &str) -> usize {
    of(placed, category).count()
}

// ------------------------------------------------------------------ アングル図
const BAR_H: f64 = 24.0;
const BAR_GAP: f64 = 4.0;
const PALLET_H: f64 = 10.0;
const LEG: f64 = 20.0;

#[derive(Default)]
struct Bar<'a> {
    at: [f64; 4],
    fill: &'a str,
    outline: &'a str,
    caption: String,
    text: &'a str,
    bold: bool,
    font: i64,
}

impl Bar<'_> {
    fn json(&self) -> J {
        let text = if self.text.is_empty() { "#000000" } else { self.text };
        let [x, y, w, h] = self.at;
        json!({"x": px(x), "y": px(y), "width": px(w), "height": px(h), "fill": self.fill, "outline": self.outline, "caption": self.caption, "text_color": text, "bold": self.bold,
               "font_size": self.font, "fill_token": fill_token(self.fill), "line_token": line_token(self.outline, ""), "text_token": fill_token(text)})
    }
}

fn no_overlap_2(lens: &[i64], pallet: i64, product: i64) -> bool {
    let total = lens[0] + lens[1];
    if pallet > 0 { total <= pallet } else { total - product <= 50 }
}

fn bar_lefts(lens: &[i64], left: f64, width: f64, scale: f64, pallet: i64, product: i64) -> Vec<f64> {
    let n = lens.len();
    let at = |i: usize| lens[i] as f64 * scale;
    match n {
        0 => vec![],
        1 => vec![left],
        2 if no_overlap_2(lens, pallet, product) => {
            let offset = (lens[0] + lens[1] - product) as f64 / 2.0 * scale;
            vec![left - offset, left - offset + at(0)]
        }
        2 => vec![left, left + width - at(1)],
        _ => {
            let mut lefts = vec![0.0; n];
            let half = if n % 2 == 1 { (n - 1) / 2 } else { n / 2 };
            let mut mm = 0.0;
            for i in 0..half {
                lefts[i] = left + mm * scale;
                mm += lens[i] as f64;
            }
            mm = 0.0;
            for i in (n - half..n).rev() {
                lefts[i] = left + width - (mm + lens[i] as f64) * scale;
                mm += lens[i] as f64;
            }
            if n % 2 == 1 {
                lefts[half] = (lefts[half - 1] + at(half - 1) + lefts[n - half]) / 2.0 - at(half) / 2.0;
            }
            lefts
        }
    }
}

pub fn angle_plan(selected: &[i64], product: i64, pallet: i64, legs: i64, need_cut: bool) -> J {
    let base = if pallet > 0 { pallet } else { product };
    let empty = json!({"scale": 0.0, "pallet_bar": null, "legs": [], "product_edges": [], "bars": [], "cut_marks": [], "notes": []});
    if product <= 0 || base <= 0 {
        return empty;
    }
    let cw = ANGLE_CANVAS.0;
    let scale = cw * 0.88 / base as f64;
    let screen = base as f64 * scale;
    let pal_left = (cw - screen) / 2.0;
    let (y_angle, y_pallet) = (6.0, 6.0 + BAR_H * 2.0 + 12.0);
    let y_leg = y_pallet + PALLET_H + 2.0;
    let pallet_bar = Bar { at: [pal_left, y_pallet, screen, PALLET_H], fill: "#b4783c", ..Default::default() }.json();
    let legs = legs.max(2);
    let spacing = base / (legs + 1);
    let feet: Vec<J> = (1..=legs)
        .map(|i| Bar { at: [pal_left + (spacing * i) as f64 * scale - LEG / 2.0, y_leg, LEG, LEG], fill: "#8c8c8c", outline: "#646464", ..Default::default() }.json())
        .collect();
    let left = pal_left + (base - product) as f64 / 2.0 * scale;
    let width = product as f64 * scale;
    let edges: Vec<J> = [left, left + width].iter().map(|x| Bar { at: [*x, y_pallet - 4.0, 1.0, PALLET_H + 8.0], fill: "#c80000", ..Default::default() }.json()).collect();
    let lens: Vec<i64> = selected.iter().copied().filter(|a| *a > 0).collect();
    let n = lens.len();
    let (mut bars, mut marks, mut notes) = (vec![], vec![], vec![]);
    if n > 0 {
        let lefts = bar_lefts(&lens, left, width, scale, pallet, product);
        let low = y_angle + BAR_H + BAR_GAP;
        let (mut tops, mut order) = (vec![y_angle; n], (0..n).collect::<Vec<_>>());
        if n == 2 && !no_overlap_2(&lens, pallet, product) {
            tops[1] = low;
        } else if n >= 3 && n % 2 == 1 {
            let c = (n - 1) / 2;
            order.retain(|i| *i != c);
            order.push(c);
            tops = (0..n).map(|i| if i == c { y_angle } else { low }).collect();
        }
        for i in order {
            bars.push(Bar { at: [lefts[i], tops[i], lens[i] as f64 * scale, BAR_H], fill: BARS[i % 6], outline: "#323232", caption: format!("{}mm", lens[i]), text: "#ffffff", bold: true, font: 18 }.json());
        }
        let note = |x: f64, y: f64, text: String, color: &str| json!({"x": px(x), "y": px(y), "text": text, "color": color, "bold": true, "color_token": fill_token(color)});
        if need_cut && n == 1 {
            let (cut_x, waste) = (lefts[0] + width, (lens[0] - product) as f64 * scale);
            if waste > 0.0 {
                marks.push(Bar { at: [cut_x, tops[0], waste, BAR_H], fill: "#a0a0a0", outline: "#646464", caption: format!("廃材 {}mm", lens[0] - product), text: "#3c3c3c", bold: false, font: 18 }.json());
            }
            marks.push(Bar { at: [cut_x - 1.0, tops[0] - 8.0, 2.0, BAR_H + 16.0], fill: "#dc0000", ..Default::default() }.json());
            notes.push(note(cut_x + 20.0, tops[0] - 32.0, format!("カット {}->{product}mm", lens[0]), "#dc0000"));
        }
        let overlap = lens.iter().sum::<i64>() - product;
        if overlap > 0 && n >= 2 && !(n == 2 && no_overlap_2(&lens, pallet, product)) {
            notes.push(note(left + width / 2.0, 96.0, format!("ｱﾝｸﾞﾙ被り{overlap}mm"), "#ff0000"));
        }
    }
    json!({"scale": px(scale), "pallet_bar": pallet_bar, "legs": feet, "product_edges": edges, "bars": bars, "cut_marks": marks, "notes": notes})
}
