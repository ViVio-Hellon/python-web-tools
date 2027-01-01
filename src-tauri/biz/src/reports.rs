//! 帳票(Lot 貼付用・切断依頼書。元: `packaging_tool/reports.py`・`printing.py`)。
//!
//! 体裁と画面の動き(決まった文)は `data/print_parts.json`(Python から写したもの)。ここは中身を入れて1枚の HTML にする。

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::Value as J;

use crate::boards::{Protec, Sel, TAG_CUT_PREMISE};
use crate::floor_plan::round;
use crate::log;
use crate::lots::HikiKind;
use crate::placement::Placed;
use crate::pynum::{repr, strip};
use crate::render::Cut;

const NAME: &str = "packaging_tool.reports";
static PARTS: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../data/print_parts.json")).expect("print_parts.json"));
fn part(key: &str) -> &'static str {
    PARTS[key].as_str().unwrap_or("")
}

/// Python の `html.escape`(引用符も)
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}
pub type Edits = BTreeMap<String, String>;

/// その場で直せる欄
fn editable(key: &str, value: &str, placeholder: &str) -> String {
    let ph = if placeholder.is_empty() { String::new() } else { format!(" data-placeholder=\"{}\"", escape(placeholder)) };
    format!("<span class=\"edit\" contenteditable=\"true\" spellcheck=\"false\" data-edit=\"{}\"{ph}>{}</span>", escape(key), escape(value))
}

pub struct Report {
    pub title: String,
    pub sheet: String,
    cut: bool,
}

impl Report {
    /// 倉庫へ送る形(切断依頼書)
    pub fn to_send(&self) -> crate::cut_requests::Report {
        crate::cut_requests::Report { title: self.title.clone(), sheets: vec![self.sheet.clone()], paper: "A4".into(), orientation: "portrait".into(), margin_mm: serde_json::json!(10.0), extra_css: part("cut_css").into() }
    }
}

/// 上の帯(印刷する・閉じる・倉庫へ送る)
pub fn print_bar(note: &str, send_url: &str) -> String {
    let note = escape(if note.is_empty() { part("note") } else { note });
    if send_url.is_empty() {
        part("bar").replace("@@NOTE@@", &note)
    } else {
        part("bar_send").replace("@@NOTE@@", &note).replace("\"@@URL@@\"", &crate::pyjson::dumps(&send_url.into()))
    }
}

/// 倉庫へ送られた切断依頼の紙面(固めてあった物をそのまま出す)
pub fn sent_page(r: &crate::cut_requests::Report, note: &str) -> String {
    let (w, h) = match r.paper.as_str() { "A3" => (297.0, 420.0), "B5" => (182.0, 257.0), _ => (210.0, 297.0) };
    let (w, h) = if r.orientation == "landscape" { (h, w) } else { (w, h) };
    let (w, h, m) = (repr(w), repr(h), repr(r.margin_mm.as_f64().unwrap_or(0.0).max(6.0)));
    let sheets: Vec<String> = r.sheets.iter().map(|s| format!("<div class=\"sheet\">{s}</div>")).collect();
    format!(
        "<!DOCTYPE html>\n<html lang=\"ja\"><head><meta charset=\"utf-8\"><title>{}</title><style>@page {{ size: {} {}; margin: {m}mm; }}\n{}\n@media screen {{\n  .sheet {{ position: relative; width: {w}mm; min-height: {h}mm; padding: {m}mm; }}\n  .sheet::after {{ content: ''; position: absolute; inset: {m}mm; border: 1px dashed #c7ccd4; pointer-events: none; }}\n}}\n\n\n{}</style></head><body>{}{}</body></html>",
        escape(&r.title), r.paper, r.orientation, part("base_css"), r.extra_css, print_bar(note, ""), sheets.join("\n"),
    )
}

pub fn page(r: &Report, edit_url: &str, send_url: &str) -> String {
    let setup = if r.cut { &PARTS["cut_pages"] } else { &PARTS["pages"]["landscape"] };
    let (css, script) = if r.cut { (part("cut_css"), "") } else { (part("label_css"), part("label_script")) };
    let edit = |key: &str| if edit_url.is_empty() { "" } else { part(key) };
    format!(
        "<!DOCTYPE html>\n<html lang=\"ja\"><head><meta charset=\"utf-8\"><title>{}</title><style>{}\n{}\n{}\n{}\n{css}</style></head><body>{}{}<div class=\"sheet\">{}</div>{script}{}</body></html>",
        escape(&r.title), setup[0].as_str().unwrap_or(""), part("base_css"), setup[1].as_str().unwrap_or(""), edit("edit_css"), print_bar("", send_url), edit("edit_hint"), r.sheet,
        edit("edit_script").replace("@@URL@@", &crate::pyjson::dumps(&edit_url.into())),
    )
}

fn side(v: f64) -> String {
    if v == v.trunc() { format!("{v:.0}") } else { format!("{v:.1}") }
}
fn product_size(s: (f64, f64, f64)) -> String {
    format!("{:.2} × {} × {}", s.0, side(s.1), side(s.2))
}
fn lines(parts: &[&str]) -> String {
    parts.iter().map(|p| escape(p)).collect::<Vec<_>>().join("<br>")
}

// ------------------------------------------------------------------ Lot 貼付用
const PT_MM: f64 = 25.4 / 72.0;
const ROWS_PT: [f64; 7] = [32.0, 80.0, 80.0, 75.0, 120.0, 85.0, 65.0];
const ROOM: &str = "135.0";

/// Python の `str.isdigit`(丸数字・上付きなども数字)
fn is_digit(c: char) -> bool {
    crate::pynum::digit(c).is_some()
        || matches!(c, '²' | '³' | '¹' | '⁰' | '⁴'..='⁹' | '₀'..='₉' | '①'..='⑨' | '⑴'..='⑼' | '⒈'..='⒐' | '⓪' | '⓵'..='⓽' | '⓿' | '❶'..='❾' | '➀'..='➈' | '➊'..='➒')
}

fn fit(text: &str, cap: f64) -> String {
    let em = text.chars().fold(0.0, |t, c| {
        t + if is_digit(c) {
            0.55
        } else if " .,-".contains(c) {
            0.28
        } else if c == '×' || c as u32 >= 11904 {
            1.0
        } else {
            0.62
        }
    });
    repr(if em <= 0.0 { cap } else { round(cap.min(126.0 / (em * PT_MM)), 1) })
}

#[derive(Debug, Clone, Default)]
pub struct LabelData {
    pub lot_no: String,
    pub vc: (String, String),
    pub size: (f64, f64, f64),
    /// 幅・丈・業界・記号。幅が空なら出さない
    pub pallet: [String; 4],
    pub packages: i64,
    pub unit: String,
    pub code: String,
    pub yoto: [String; 2],
    pub zai: [String; 2],
    pub order: [String; 3],
    pub delivery: String,
    pub customer: String,
    pub ship_to: String,
    pub delivery_comment: String,
    pub factory_comment: String,
    pub hiki_kind: Option<HikiKind>,
    pub hiki: Vec<[String; 3]>,
    pub bare: bool,
    /// 角材・松板の本数の言い方、寸法、マスタの中身
    pub kakuzai: [String; 3],
    pub matsuita: [String; 3],
    pub edits: Edits,
}

fn label_left(d: &LabelData) -> [String; 7] {
    let nv = |s: &str| if s == "---" { String::new() } else { s.to_string() };
    let (front, back) = (nv(&d.vc.0), nv(&d.vc.1));
    let mut c: [String; 7] = Default::default();
    if front.is_empty() {
        let size = (ROWS_PT[1] + ROWS_PT[2]) * PT_MM * 0.95;
        c[1] = format!("<div class=\"circle-k\" style=\"width:{size:.1}mm;height:{size:.1}mm;font-size:{:.1}mm\">K</div>", size * 0.8);
    } else {
        c[1] = format!("<span class=\"vc\">{}</span>", escape(&front));
        if front == back {
            c[2] = "<div class=\"wvc\">WVC</div>".into();
        }
    }
    let dim = product_size(d.size);
    c[3] = format!("<span class=\"dim\" data-room-mm=\"{ROOM}\" data-fit=\"52.0\" style=\"font-size:{}pt\">{}</span>", fit(&dim, 52.0), escape(&dim));
    let least = |texts: &[&str]| texts.iter().map(|t| fit(t, 52.0)).min_by(|a, b| a.parse::<f64>().unwrap().total_cmp(&b.parse::<f64>().unwrap())).unwrap();
    if d.bare {
        let rows = ["裸梱包".to_string(), format!("{} ({})", d.kakuzai[0], d.kakuzai[1]), format!("{} ({})", d.matsuita[0], d.matsuita[1])];
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        c[4] = format!("<div class=\"bare\" data-room-mm=\"{ROOM}\" data-fit=\"52.0\" style=\"font-size:{}pt\">{}</div>", least(&rows), lines(&rows));
    } else {
        let [w, l, industry, symbol] = &d.pallet;
        if !w.is_empty() {
            let prefix = [industry, symbol].iter().filter(|s| !s.is_empty()).map(|s| s.as_str()).collect::<Vec<_>>().join(" ");
            let size = format!("{w} × {l}");
            let body = if prefix.is_empty() { escape(&size) } else { lines(&[&prefix, &size]) };
            c[4] = format!("<div class=\"pal\" data-room-mm=\"{ROOM}\" data-fit=\"52.0\" style=\"font-size:{}pt\">{body}</div>", least(&[&size, &prefix]));
        }
        let pick = |key: &str, now: &str| d.edits.get(key).cloned().unwrap_or_else(|| now.into());
        let count = if d.packages == 0 { String::new() } else { d.packages.to_string() };
        let (pkg, unit) = (pick("pkg", &count), pick("pkg_unit", &d.unit));
        c[5] = format!("<span class=\"pkg\" data-room-mm=\"{ROOM}\" data-fit=\"72.0\" style=\"font-size:{}pt\">{}{}</span>", fit(&format!("{pkg}{unit}"), 72.0), editable("pkg", &pkg, "—"), editable("pkg_unit", &unit, "台"));
    }
    c[6] = format!("<span class=\"lot\">{}</span>", escape(&d.lot_no));
    c
}

pub fn label(d: &LabelData) -> Report {
    let ed = |key: &str, value: &str| editable(key, d.edits.get(key).map_or(value, |v| v), "");
    let ed_lines = |key: &str, parts: &[&str]| parts.iter().enumerate().map(|(i, p)| ed(&format!("{key}{i}"), p)).collect::<Vec<_>>().join("<br>");
    let left = label_left(d);
    let circle = d.vc.0.is_empty() || d.vc.0 == "---";
    let cell = |row: usize, extra: &str| format!("<td class=\"lmain\" style=\"height:{:.1}mm\"{extra}>{}</td>", ROWS_PT[row] * PT_MM, left[row]);
    let header = match d.hiki_kind {
        Some(HikiKind::Adjusted) => "引当調整NO",
        Some(_) => "引当数量",
        None => "引当数量/調整NO",
    };
    let hiki = if d.hiki.is_empty() {
        "(引当なし)".to_string()
    } else {
        d.hiki.iter().map(|[shown, no, order]| format!("{header}：{shown}\n引当番号：{no}\n受注番号：{order}")).collect::<Vec<_>>().join("\n\n")
    };
    let broken = |t: &str| t.split('\n').map(escape).collect::<Vec<_>>().join("<br>");
    let cap = |t: &str| format!("<td class=\"cap\">{t}</td>");
    let s = |v: &[String]| v.iter().map(String::as_str).collect::<Vec<_>>().join("\u{0}");
    let split = |v: String, key: &str| ed_lines(key, &v.split('\u{0}').collect::<Vec<_>>());
    let mut rows = String::new();
    rows += &format!("<tr>{}<td class=\"gap\" rowspan=\"7\"></td>{}<td class=\"val\" colspan=\"3\">{}</td><td class=\"cap\" rowspan=\"3\">引当等:</td><td class=\"val hiki\" colspan=\"5\" rowspan=\"3\" style=\"font-size:{}pt\">{}</td></tr>",
                     cell(0, ""), cap("用途ｺｰﾄ:ﾞ<br>用途:"), split(s(&d.yoto), "yoto"), if d.hiki.len() > 2 { 7 } else { 9 }, broken(&hiki));
    rows += &format!("<tr>{}{}<td class=\"val\" colspan=\"3\">{}</td></tr>", cell(1, if circle { " rowspan=\"2\"" } else { "" }), cap("材質:<br>調質:"), split(s(&d.zai), "zai"));
    rows += &format!("<tr>{}{}<td class=\"val\" colspan=\"3\">{}</td></tr>", if circle { String::new() } else { cell(2, "") }, cap("ｵｰﾀﾞｰｻｲｽﾞ:"), split(s(&d.order), "odr"));
    rows += &format!("<tr>{}{}<td class=\"val addr\" colspan=\"9\">{}</td></tr>", cell(3, ""), cap("宛先情報:"),
                     ed_lines("addr", &[&format!("納入：{}", d.delivery), &format!("取引：{}", d.customer), &format!("送り：{}", d.ship_to)]));
    let fifth = if d.bare {
        format!("<td class=\"val matcell\" colspan=\"4\">{}</td><td class=\"val matcell\" colspan=\"6\">{}</td>", broken(&d.kakuzai[2]), broken(&d.matsuita[2]))
    } else {
        format!("{}<td class=\"val unit\" colspan=\"3\">{}</td>{}<td class=\"val code\" colspan=\"5\">{}</td>", cap("単位:"), ed("unit", &d.unit), cap("ｺｰﾄﾞ:"), ed("code", &d.code))
    };
    rows += &format!("<tr>{}{fifth}</tr>", cell(4, ""));
    rows += &format!("<tr>{}{}<td class=\"val deliv\" colspan=\"9\">{}</td></tr>", cell(5, ""), cap("納送ｺﾒﾝﾄ:"), ed("deliv", &d.delivery_comment));
    rows += &format!("<tr>{}{}<td class=\"val factory\" colspan=\"9\">{}</td></tr>", cell(6, ""), cap("工場ｺﾒﾝﾄ:"), ed("factory", &d.factory_comment));
    let mut widths = vec!["47.74%".to_string(), "4.53%".into(), "6.97%".into()];
    widths.extend(vec![format!("{:.2}%", 13.59 / 3.0); 3]);
    widths.push("4.53%".into());
    widths.extend(vec![format!("{:.2}%", 22.64 / 5.0); 5]);
    let cols: String = widths.iter().map(|w| format!("<col style=\"width:{w}\">")).collect();
    Report { title: strip(&format!("Lot貼付用 {}", d.lot_no)).into(), sheet: format!("<table class=\"label\"><colgroup>{cols}</colgroup>{rows}</table>"), cut: false }
}

// ------------------------------------------------------------------ 切断依頼書
/// 切るサイズ・枚数・元のサイズ
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Slot {
    pub size: String,
    pub count: i64,
    pub orig: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CutInfo {
    pub width_only: Slot,
    pub both: Slot,
}

fn sku(a: i64, b: i64) -> (i64, i64) {
    (a.min(b), a.max(b))
}

/// カット前提のボード(向きによらない寸法 → 元の言い方)
fn premise(boards: &[Sel]) -> BTreeMap<(i64, i64), String> {
    let mut out = BTreeMap::new();
    for b in boards.iter().filter(|b| strip(&b.tag) == TAG_CUT_PREMISE) {
        out.entry(sku(b.width, b.length)).or_insert_with(|| format!("{}×{}", b.width, b.length));
    }
    out
}

pub fn cut_info(boards: &[Sel], placed: &[Placed], category: &str, target_l: i64, len_cut: bool, warn: &mut dyn FnMut(&str)) -> CutInfo {
    let mut out = CutInfo::default();
    let skus = premise(boards);
    for p in placed.iter().filter(|p| p.category == category && !p.is_fill) {
        let Some(orig) = skus.get(&sku(p.original_width, p.original_length)) else { continue };
        let cut = Cut::of(p);
        let over = (p.x + p.length - target_l).max(0);
        let has_l = len_cut && (over > 0 || cut.length != 0);
        if cut.width == 0 && !has_l {
            continue;
        }
        let size = format!("{}x{}", p.width, if has_l { p.length - over } else { p.length });
        let (slot, name) = if has_l { (&mut out.both, "丈カットあり") } else { (&mut out.width_only, "幅カットのみ") };
        if slot.size.is_empty() {
            *slot = Slot { size, count: 1, orig: orig.clone() };
        } else if slot.size == size {
            slot.count += 1;
        } else {
            let text = format!("[切断依頼][{category}][警告] {name}に別サイズの板があります({} と {size})。依頼書には {} だけ載ります", slot.size, slot.size);
            log::warn(NAME, &text);
            warn(&text);
        }
    }
    out
}

/// 切断依頼に載る枚数と、載らない板の言い方
pub fn cut_targets(boards: &[Sel], placed: &[Placed], category: &str, base_w: i64, base_l: i64) -> (i64, Vec<String>) {
    let skus = premise(boards);
    let mut count = 0;
    let mut others: Vec<((String, String), i64)> = vec![];
    for p in placed.iter().filter(|p| p.category == category && !p.is_fill) {
        let cut = Cut::of(p);
        let (over_w, over_l) = ((p.y + p.width - base_w).max(0), (p.x + p.length - base_l).max(0));
        if skus.contains_key(&sku(p.original_width, p.original_length)) {
            count += (cut.width != 0 || cut.length != 0 || over_l > 0) as i64;
            continue;
        }
        let reason: String = [("幅はみ出し", over_w), ("丈はみ出し", over_l), ("幅カット", cut.width), ("丈カット", cut.length)].iter().filter(|(_, n)| *n > 0).map(|(t, n)| format!(" {t}{n}mm")).collect();
        if reason.is_empty() {
            continue;
        }
        let key = (format!("{}x{}", p.original_width, p.original_length), reason);
        match others.iter_mut().find(|(k, _)| *k == key) {
            Some((_, n)) => *n += 1,
            None => others.push((key, 1)),
        }
    }
    (count, others.into_iter().map(|((size, reason), n)| format!("[切断依頼対象外] {category} {size} {n}枚:{reason}(カット前提ではないため依頼しません)")).collect())
}

/// プロテックの切断(上用・下用で同じものを2枚ずつ)
pub fn protec_cut(pr: &Protec, len_cut: bool) -> CutInfo {
    let mut out = CutInfo::default();
    if !pr.valid {
        return out;
    }
    let (mut need_len, mut width_only, mut both, after);
    if pr.len_cut_optional && len_cut {
        (need_len, width_only, both, after) = (true, pr.len_opt_normal_cnt * 2, pr.len_opt_cut_cnt * 2, pr.len_opt_cut_eff);
    } else {
        let (normal, cut) = if pr.len_normal_cnt != 0 || pr.len_cut_cnt != 0 {
            (pr.len_normal_cnt, pr.len_cut_cnt)
        } else {
            let cut = pr.need_length_cut as i64;
            ((pr.count - cut).max(0), cut)
        };
        (need_len, width_only, both, after) = (pr.need_length_cut, normal * 2, cut * 2, pr.length_cut_eff);
    }
    if !len_cut && need_len {
        width_only = if pr.need_cut { width_only + both } else { 0 };
        (need_len, both) = (false, 0);
    }
    let orig = format!("{}×{}", pr.orig_width, pr.orig_length);
    if need_len {
        out.both = Slot { size: format!("{}x{after}", pr.cut_eff_width), count: both, orig: orig.clone() };
    }
    if pr.need_cut && width_only > 0 {
        out.width_only = Slot { size: format!("{}x{}", pr.cut_eff_width, pr.eff_length), count: width_only, orig };
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct CutRequest {
    pub lot_no: String,
    pub board_type: String,
    pub size: (f64, f64, f64),
    pub pallet: Option<(i64, i64)>,
    pub packages: i64,
    pub protec: bool,
    pub upper: CutInfo,
    pub lower: CutInfo,
    /// 依頼日(年/月/日)
    pub today: String,
    pub edits: Edits,
}

pub fn cut_request(d: &CutRequest) -> Report {
    let ed = |key: &str, value: &str, ph: &str| editable(key, d.edits.get(key).map_or(value, |v| v), ph);
    let title = format!("{}切断依頼書", if d.board_type.is_empty() { "ボード" } else { &d.board_type });
    let pallet = d.pallet.map_or(String::new(), |(w, l)| format!("{w} × {l}"));
    let mut rows = format!("<tr><td class=\"title\" colspan=\"4\" style=\"height:21.2mm\">{} {}</td></tr>", ed("title_prefix", "", "拠点"), escape(&title));
    rows += "<tr><td class=\"head\" colspan=\"3\">ロットNO</td><td class=\"head center\">担当者</td></tr>";
    rows += &format!("<tr><td colspan=\"3\" style=\"height:21.2mm\"><span class=\"value28\">{}</span></td><td class=\"center\">{}</td></tr>", ed("lot_no", &d.lot_no, "ロットNO"), ed("tantou", "", "—"));
    rows += "<tr><td class=\"head\" colspan=\"4\">製品サイズ</td></tr>";
    rows += &format!("<tr><td class=\"center\" colspan=\"4\" style=\"height:21.2mm\"><span class=\"value28\">{}</span></td></tr>", ed("product_size", &product_size(d.size), ""));
    rows += "<tr><td class=\"head\" colspan=\"3\">パレットサイズ</td><td class=\"head center\">台</td></tr>";
    rows += &format!("<tr><td class=\"center\" colspan=\"3\" style=\"height:21.2mm\"><span class=\"value28\">{}</span></td><td class=\"center\"><span class=\"value28\">{}</span></td></tr>",
                     ed("pallet_size", &pallet, ""), ed("total_packages", &d.packages.to_string(), ""));
    rows += "<tr><td class=\"diag\"></td><td class=\"head\" colspan=\"2\">切断サイズ</td><td class=\"head center\">枚数</td></tr>";
    let none = CutInfo::default();
    let (sections, per) = if d.protec { ([("", &d.upper), ("", &none)], "上下") } else { ([("上", &d.upper), ("下", &d.lower)], "") };
    for (i, (name, info)) in sections.iter().enumerate() {
        let slots = [("w", &info.width_only), ("b", &info.both)];
        let sizes: String = slots.iter().map(|(n, s)| {
            let key = |tail: &str| format!("cut{i}_{n}_{tail}");
            let orig = if s.orig.is_empty() { ed(&key("orig"), "", "元のサイズ") } else { format!("（元: {}）", ed(&key("orig"), &s.orig, "")) };
            let per_text = if s.count > 0 { format!("{per}1梱{}枚", s.count) } else { String::new() };
            format!("<div><span class=\"cutline\"><span class=\"cutsize\">{}</span><span class=\"orig\">{orig}</span><span class=\"per\">{}</span></span></div>",
                    ed(&key("size"), &s.size, "幅x丈"), ed(&key("per"), &per_text, &format!("{per}1梱N枚")))
        }).collect();
        let totals: String = slots.iter().map(|(n, s)| {
            let total = if s.count <= 0 { String::new() } else { (s.count * if d.packages > 0 { d.packages } else { 1 }).to_string() };
            format!("<div class=\"total\">{}</div>", ed(&format!("cut{i}_{n}_count"), &total, ""))
        }).collect();
        rows += &format!("<tr><td class=\"side\" style=\"height:31.8mm\">{name}</td><td class=\"pack\" colspan=\"2\"><div class=\"block\">{sizes}</div></td><td class=\"pack\"><div class=\"block\">{totals}</div></td></tr>");
    }
    rows += "<tr><td class=\"head\" colspan=\"2\">依頼日</td><td class=\"head\" colspan=\"2\">期限日</td></tr>";
    rows += &format!("<tr><td class=\"center\" colspan=\"2\" style=\"height:21.2mm\">{}</td><td class=\"center\" colspan=\"2\">{}</td></tr>", ed("request_date", &d.today, ""), ed("due_date", "", "年/月/日"));
    let lot = d.edits.get("lot_no").map(|t| strip(t)).filter(|t| !t.is_empty()).unwrap_or(&d.lot_no);
    Report {
        title: strip(&format!("切断依頼書 {lot}")).into(),
        sheet: format!("<table class=\"cut\"><colgroup><col style=\"width:8.6%\"><col style=\"width:37.6%\"><col style=\"width:37.6%\"><col style=\"width:16.2%\"></colgroup>{rows}</table>"),
        cut: true,
    }
}
