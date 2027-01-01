//! ロット検索(業3。元: `packaging_tool/lot_service.py`)。仕掛ロット・仕掛引当・仕掛受注から、ロットの中身・引当・受注・梱包数を引く。

use std::collections::HashMap;

use rusqlite::Connection;

use crate::import_values::{clng, to_number, to_real, Int, Number};
use crate::log;
use crate::outsource;
use crate::pallet_fit::base_symbol;
use crate::pynum::{format_g, py_float, strip, Value};
use crate::sqlite_toolkit::{fetch_all, fetch_one, select, utf8, Retry, Row};

const NAME: &str = "packaging_tool.lot_service";
pub const BOX_COURSES: [&str; 3] = ["GFS", "GCT", "GSS"];
pub const BLANK: &str = "空";
const THICKNESS_LIMIT: f64 = 3.0;
const YOTO_PREFIXES: [&str; 3] = ["T", "D1", "D2"];
const EXEMPT: [&str; 2] = ["S", "T"];
const HIDDEN_SYMBOLS: [&str; 9] = ["G1", "G2", "A2", "A3", "A4", "A5", "A6", "A7", "A8"];

pub fn filter_symbol(symbol: &str) -> String {
    let base = base_symbol(&symbol.into());
    if HIDDEN_SYMBOLS.contains(&base.as_str()) { String::new() } else { base }
}
pub fn hinmei(industry: &str, symbol: &str, width: i64, length: i64) -> String {
    format!("{industry}\u{3000}{}\u{3000}{width}x{length}", filter_symbol(symbol))
}
pub fn thickness_text(v: f64) -> String {
    format!("{v:.3}")
}
pub fn dimension_text(v: f64) -> String {
    format!("{v:.1}")
}
pub fn g(v: f64) -> String {
    format_g(v, 6)
}

/// 表の値 → 小数(空は 0)
pub fn real(v: &Value) -> f64 {
    match v {
        Value::Int(n) => *n as f64,
        Value::Float(f) => *f,
        Value::Bool(b) => *b as i64 as f64,
        Value::Text(t) => py_float(t).unwrap_or(0.0),
        _ => 0.0,
    }
}
fn text(row: &Row, key: &str) -> String {
    row.get(key).text_or_empty()
}

/// 同じロットの2つ目の BOX 実績(作業者が選ぶ)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BoxChoice {
    pub key: String,
    pub equipment: String,
    pub box_no: String,
    pub size: (f64, f64, f64),
    pub source: String,
}
impl BoxChoice {
    pub fn label(&self) -> String {
        let name = if self.equipment.is_empty() { "(設備名なし)" } else { &self.equipment };
        let no = if self.box_no.is_empty() { String::new() } else { format!("・BOX{}", self.box_no) };
        format!("{name}({} × {} × {}{no})", thickness_text(self.size.0), dimension_text(self.size.1), dimension_text(self.size.2))
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lot {
    pub lot_no: String,
    pub yoto_code: String,
    pub yoto_name: String,
    pub zaishitsu: String,
    pub choshitsu: String,
    /// 使う寸法(BOX のロットは BOX 実績)。厚・幅・丈
    pub size: (f64, f64, f64),
    pub order: (f64, f64, f64),
    pub made: (f64, f64, f64),
    pub design_course: String,
    pub actual_course: String,
    pub is_box: bool,
    pub box_course: String,
    pub final_count: i64,
    pub final_text: String,
    pub surface: String,
    pub inspection_no: String,
    pub inspection_from: String,
    pub box_choices: Vec<BoxChoice>,
    pub box_pick: String,
    pub box_problem: String,
    pub course_unknown: bool,
}

impl Lot {
    pub fn box_hot(&self) -> bool {
        !["", BLANK].contains(&self.box_problem.as_str())
    }
    pub fn picked(&self) -> Option<&BoxChoice> {
        self.box_choices.iter().find(|c| c.key == self.box_pick)
    }
    pub fn source(&self) -> &'static str {
        if self.is_box { "BOX実績" } else { "製造" }
    }
    pub fn needs_test_slip(&self) -> bool {
        let yoto = YOTO_PREFIXES.iter().any(|p| self.yoto_code.starts_with(p));
        !EXEMPT.contains(&strip(&self.surface)) && (self.made.0 <= THICKNESS_LIMIT || yoto)
    }
    pub fn test_slip_text(&self) -> &'static str {
        if self.needs_test_slip() { "要" } else { "不要" }
    }
    /// 前検伝票の要・不要の3つの判断(言い方・当たったか・いまの値)
    pub fn test_slip_checks(&self) -> [(String, bool, String); 3] {
        let surface = strip(&self.surface);
        let or = |s: &str| if s.is_empty() { "(空)".to_string() } else { s.to_string() };
        [
            ("製造板厚が 3.0mm 以下".into(), self.made.0 <= THICKNESS_LIMIT, format!("{}mm", g(self.made.0))),
            (format!("品質グレード_表面処理が {} 以外", EXEMPT.join("・")), !EXEMPT.contains(&surface), or(surface)),
            (format!("用途コードが {} で始まる", YOTO_PREFIXES.join("・")), YOTO_PREFIXES.iter().any(|p| self.yoto_code.starts_with(p)), or(&self.yoto_code)),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HikiKind {
    Adjusted,
    Quantity,
    All,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hiki {
    pub order_no: String,
    pub quantity: f64,
    pub adjust_no: String,
    pub hiki_no: String,
    pub kind: HikiKind,
    pub shown: String,
}
impl Hiki {
    pub fn quantity_text(&self) -> String {
        if self.kind == HikiKind::All { self.shown.clone() } else { g(self.quantity) }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Order {
    pub order_no: String,
    pub delivery: String,
    pub spec: String,
    pub spec_rule: String,
    pub customer: String,
    pub ship_to: String,
    pub delivery_comment: String,
    pub factory_comment: String,
    pub vc_front: String,
    pub vc_back: String,
    pub is_ex: bool,
    pub gravity: f64,
    pub unit_weight: HashMap<String, f64>,
    pub unit_count: HashMap<String, f64>,
    pub deliveries: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Found {
    pub found: bool,
    pub message: String,
    pub lot: Lot,
    pub hiki: Vec<Hiki>,
    pub odr: Order,
}

impl Found {
    fn missing(message: String) -> Self {
        Found { message, ..Default::default() }
    }
    pub fn lot_header(&self) -> String {
        let count = if self.lot.final_text.is_empty() { self.lot.final_count.to_string() } else { self.lot.final_text.clone() };
        format!("ロット情報 (SIKALOT){}最終実績数: {count}枚", if self.lot.is_box { "---【BOX実績寸法】---" } else { "-----------" })
    }
    pub fn odr_header(&self) -> String {
        let course = &self.lot.box_course;
        if self.odr.is_ex {
            format!("受注情報 (SIKAODR)-----------EX{}", if course.is_empty() { String::new() } else { format!(" {course}") })
        } else if course.is_empty() {
            "受注情報 (SIKAODR)".into()
        } else {
            format!("受注情報 (SIKAODR)-----------{course}")
        }
    }
    /// 引当の受注番号(重ねずに・並びのまま)
    pub fn order_nos(&self) -> Vec<String> {
        distinct(self.hiki.iter().map(|h| h.order_no.clone()))
    }
    /// 引当の納入先(重ねずに)
    pub fn delivery_names(&self) -> Vec<String> {
        distinct(self.hiki.iter().map(|h| self.odr.deliveries.get(&h.order_no).map_or(String::new(), |d| strip(d).to_string())))
    }
}

/// 空と重なりを抜く(並びはそのまま)
pub fn distinct(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for x in items {
        if !x.is_empty() && !out.contains(&x) {
            out.push(x);
        }
    }
    out
}

fn undecided(v: &str) -> bool {
    strip(v).replace('\u{3000}', "").chars().all(|c| c == '0' || c == '０')
}

fn inspection_no(conn: &Connection, lot_no: &str, from_lot: &Value) -> (String, String) {
    let own = from_lot.text_or_empty();
    if !undecided(&own) {
        return (strip(&own).into(), "SIKALOT".into());
    }
    let rows = select(conn, "SELECT 検査番号 FROM 仕掛引当 WHERE ロット番号 = ? ORDER BY 管理番号", &[lot_no.into()], &utf8).unwrap_or_default();
    let found = distinct(rows.iter().map(|r| strip(&r.0[0].1.text_or_empty()).to_string()).filter(|v| !undecided(v)));
    if found.is_empty() { Default::default() } else { (found.join("・"), "SIKAHIKI".into()) }
}

/// BOX 最終実績が使えないとき、その理由(設備名 HOT・寸法が空)
pub fn box_problem(row: &Row) -> String {
    let equipment = strip(&text(row, "BOX最終実績_設備名")).to_uppercase();
    if equipment == "HOT" {
        return equipment;
    }
    let coil = to_real(row.get("製造板丈")) == Some(0.0);
    let dims: &[&str] = if coil { &["板厚", "板幅"] } else { &["板厚", "板幅", "板丈"] };
    if dims.iter().any(|d| !row.get(&format!("BOX最終実績_{d}")).truthy()) { BLANK.into() } else { String::new() }
}

fn box_choices(conn: &Connection, lot_no: &str) -> Vec<BoxChoice> {
    let sql = "SELECT BOX番号, BOX設計_設備名, 板厚, 板幅, 板丈, 出どころ FROM 仕掛ロット_2つ目 WHERE ロット番号 = ? ORDER BY CAST(BOX番号 AS INTEGER), 管理番号";
    select(conn, sql, &[lot_no.into()], &utf8).unwrap_or_default().iter()
        .map(|r| {
            let v: Vec<&Value> = r.0.iter().map(|(_, v)| v).collect();
            let size = (real(v[2]), real(v[3]), real(v[4]));
            BoxChoice {
                key: format!("{}|{}|{}|{}|{}", v[0].py_str(), v[1].py_str(), g(size.0), g(size.1), g(size.2)),
                equipment: v[1].text_or_empty(), box_no: v[0].text_or_empty(), size, source: v[5].text_or_empty(),
            }
        })
        .collect()
}

fn load_lot(conn: &Connection, lot_no: &str, pick: &str) -> Option<Lot> {
    let row = fetch_one(conn, "SELECT * FROM 仕掛ロット WHERE ロット番号 = ? ORDER BY 管理番号 LIMIT 1", &[lot_no.into()], "lot_service._load_lot_info", Retry::default())?;
    let course = text(&row, "設計_設備コース");
    let box_course = BOX_COURSES.iter().find(|c| course.contains(**c)).copied().unwrap_or("");
    let is_box = !box_course.is_empty();
    let first = |a: &str, b: &str| if row.get(a).truthy() { row.get(a).clone() } else { row.get(b).clone() };
    let size = |name: &str| if is_box { real(&first(&format!("BOX最終実績_{name}"), &format!("BOX実績_{name}"))) } else { real(row.get(&format!("製造{name}"))) };
    let count = first("BOX最終実績_枚本数", "BOX実績_枚本数");
    let three = |head: &str| (real(row.get(&format!("{head}板厚"))), real(row.get(&format!("{head}板幅"))), real(row.get(&format!("{head}板丈"))));
    let (inspection_no, inspection_from) = inspection_no(conn, lot_no, row.get("検査番号"));
    let mut lot = Lot {
        lot_no: lot_no.into(), yoto_code: text(&row, "用途コード"), yoto_name: text(&row, "用途名"), zaishitsu: text(&row, "製造材質"), choshitsu: text(&row, "製造調質"),
        size: (size("板厚"), size("板幅"), size("板丈")), order: three("オーダー"), made: three("製造"),
        actual_course: text(&row, "実績_設備コース"), is_box, box_course: box_course.into(),
        final_count: match clng(&count) { Int::Small(n) => n, Int::Big(_) => i64::MAX },
        final_text: match to_number(&count) {
            None => "0".into(),
            Some(Number::Int(Int::Small(n))) => n.to_string(),
            Some(Number::Int(Int::Big(t))) => t,
            Some(Number::Real(v)) => crate::pynum::repr(v),
        },
        surface: text(&row, "品質グレード_表面処理"), inspection_no, inspection_from,
        course_unknown: course.is_empty() && select(conn, "SELECT 1 FROM 仕掛ロット_コース不明 WHERE ロット番号 = ?", &[lot_no.into()], &utf8).is_ok_and(|r| !r.is_empty()),
        design_course: course, ..Default::default()
    };
    if is_box {
        lot.box_problem = box_problem(&row);
    }
    if !lot.box_problem.is_empty() {
        if lot.box_problem != BLANK {
            lot.size = (0.0, 0.0, 0.0);
        }
        lot.box_choices = box_choices(conn, lot_no);
        if let Some(c) = lot.box_choices.iter().find(|c| c.key == pick) {
            (lot.box_pick, lot.size) = (c.key.clone(), c.size);
        }
    }
    Some(lot)
}

fn load_hiki(conn: &Connection, lot_no: &str) -> Vec<Hiki> {
    let sql = "SELECT 受注番号, 引当数量, 引当調整NO, 引当番号 FROM 仕掛引当 WHERE ロット番号 = ? ORDER BY 引当番号";
    fetch_all(conn, sql, &[lot_no.into()], "lot_service._load_hiki", Retry::default()).unwrap_or_default().iter()
        .map(|r| {
            let adjust = strip(&text(r, "引当調整NO")).to_string();
            let quantity = real(r.get("引当数量"));
            let (kind, shown) = if !["", "0"].contains(&adjust.as_str()) {
                (HikiKind::Adjusted, adjust.clone())
            } else if quantity != 0.0 {
                (HikiKind::Quantity, g(quantity))
            } else {
                (HikiKind::All, "全量".into())
            };
            Hiki { order_no: text(r, "受注番号"), quantity, adjust_no: adjust, hiki_no: text(r, "引当番号"), kind, shown }
        })
        .collect()
}

fn load_order(conn: &Connection, orders: &[String]) -> Order {
    if orders.is_empty() {
        return Order::default();
    }
    let marks = vec!["?"; orders.len()].join(", ");
    let args: Vec<Value> = orders.iter().map(|o| o.clone().into()).collect();
    let rows = fetch_all(conn, &format!("SELECT * FROM 仕掛受注 WHERE 受注番号 IN ({marks})"), &args, "lot_service._load_odr", Retry::default()).unwrap_or_default();
    let rank = |r: &Row| orders.iter().position(|o| *o == r.get("受注番号").py_str()).unwrap_or(orders.len());
    let Some(row) = rows.iter().min_by_key(|r| rank(r)) else { return Order::default() };
    let t = |k: &str| text(row, k);
    let mut odr = Order {
        order_no: t("受注番号"), delivery: t("納入先名称"), spec: t("包装仕様NO"), customer: t("取引先名称"), ship_to: t("送り先名称"), delivery_comment: t("納送用コメント"), factory_comment: t("工場用コメント"),
        vc_front: t("VC_表"), vc_back: t("VC_裏"), is_ex: !strip(&t("EX_輸出区分")).is_empty(), gravity: real(row.get("材質_比重")), ..Default::default()
    };
    let units = fetch_all(conn, &format!("SELECT 受注番号, 梱包単位_重量, 梱包単位_枚数, 納入先名称 FROM 仕掛受注 WHERE 受注番号 IN ({marks})"), &args, "lot_service._load_odr.units", Retry::default());
    for r in units.unwrap_or_default() {
        let no = r.get("受注番号").py_str();
        odr.unit_weight.insert(no.clone(), real(r.get("梱包単位_重量")));
        odr.unit_count.insert(no.clone(), real(r.get("梱包単位_枚数")));
        odr.deliveries.entry(no).or_insert_with(|| strip(&text(&r, "納入先名称")).to_string());
    }
    odr
}

fn override_spec(conn: &Connection, odr: &mut Order, lot: &Lot) {
    let rules = outsource::load(conn);
    let Some(rule) = outsource::find(&rules, lot) else { return };
    let or = |s: &str| if odr.spec.is_empty() { s.to_string() } else { odr.spec.clone() };
    log::info(NAME, &format!("外注条件「{}」に当たりました: Lot {} 包装仕様NO {} → {}", rule.name, lot.lot_no, or("(空)"), rule.spec));
    odr.spec_rule = format!("{}(元の包装仕様NO {})", rule.name, or("空"));
    odr.spec = rule.spec.clone();
}

/// ロットを引く。`box_pick` は選んだ BOX 実績、`order_pick` は選んだオーダー
pub fn search(conn: &Connection, lot_no: &str, box_pick: &str, order_pick: &str) -> Found {
    let lot_no = strip(lot_no);
    if lot_no.is_empty() {
        return Found::missing("ロット番号を入力してください。".into());
    }
    let Some(lot) = load_lot(conn, lot_no, box_pick) else { return Found::missing(format!("未発見: ロット {lot_no}")) };
    let hiki = load_hiki(conn, lot_no);
    let orders = distinct(hiki.iter().map(|h| h.order_no.clone()));
    let mut odr = load_order(conn, &orders);
    let pick = strip(order_pick).to_string();
    if orders.contains(&pick) && pick != odr.order_no {
        let chosen = load_order(conn, &[pick]);
        if !chosen.order_no.is_empty() {
            odr = Order { unit_weight: odr.unit_weight, unit_count: odr.unit_count, deliveries: odr.deliveries, ..chosen };
        }
    }
    override_spec(conn, &mut odr, &lot);
    Found { found: true, message: format!("ロット {lot_no}"), lot, hiki, odr }
}

/// 引当の1行を押したとき、その行の受注を引き直す
pub fn for_hiki(conn: &Connection, lot_no: &str, hiki_no: &str) -> Option<(Order, Vec<Hiki>, Lot)> {
    let hiki_no = strip(hiki_no);
    if hiki_no.is_empty() {
        return None;
    }
    let lot = load_lot(conn, lot_no, "")?;
    let hiki = load_hiki(conn, lot_no);
    let Some(order_no) = hiki.iter().find(|h| h.hiki_no == hiki_no).map(|h| h.order_no.clone()).filter(|o| !o.is_empty()) else {
        log::warn(NAME, &format!("load_odr_for_hiki_row: 引当NO {hiki_no} はロット {lot_no} にありません"));
        return None;
    };
    let mut odr = load_order(conn, &[order_no]);
    override_spec(conn, &mut odr, &lot);
    Some((odr, hiki, lot))
}

pub fn has_data(conn: &Connection) -> bool {
    fetch_one(conn, "SELECT COUNT(*) AS c FROM 仕掛ロット WHERE ロット番号 NOT GLOB 'TST[0-9][0-9][0-9][0-9]'", &[], "lot_service.has_lot_data", Retry::default()).is_some_and(|r| r.get("c").truthy())
}

// ------------------------------------------------------------------ 梱包数
/// 梱包単位(重さ kg か枚数か)と値
pub fn unit_of(odr: &Order, order_no: &str) -> (&'static str, f64) {
    match (odr.unit_weight.get(order_no), odr.unit_count.get(order_no)) {
        (Some(w), _) if *w != 0.0 => ("kg", *w),
        (_, Some(c)) if *c != 0.0 => ("mai", *c),
        _ => ("", 0.0),
    }
}

/// 1枚の重さ(kg)
pub fn sheet_weight(lot: &Lot, gravity: f64) -> f64 {
    if gravity <= 0.0 { 0.0 } else { lot.size.0 * lot.size.1 * lot.size.2 * gravity / 1_000_000.0 }
}

pub fn per_package(kind: &str, unit: f64, per_sheet: f64) -> i64 {
    (if kind == "kg" { (unit * 1.05 / per_sheet) as i64 } else { unit as i64 }).max(1)
}

fn package_rows(r: &Found) -> Result<Vec<(String, i64)>, &'static str> {
    if r.hiki.iter().any(|h| h.kind == HikiKind::Adjusted) {
        return Err("引当調整NO混在");
    }
    let sheet = sheet_weight(&r.lot, r.odr.gravity);
    if sheet <= 0.0 && r.hiki.iter().any(|h| unit_of(&r.odr, &h.order_no).0 == "kg") {
        return Err("比重または寸法が未設定");
    }
    let mut remaining = r.lot.final_count;
    let mut out = vec![];
    for h in &r.hiki {
        if remaining <= 0 {
            break;
        }
        let (kind, unit) = unit_of(&r.odr, &h.order_no);
        let shown = h.shown.replace("Kg", "").replace('枚', "").replace("全量", "0").replace('全', "0");
        let qty = py_float(&shown).filter(|v| v.is_finite()).map_or(0, |v| v as i64);
        let mut actual = if qty <= 0 { remaining } else { qty.min(remaining) };
        let packages = if !kind.is_empty() && unit > 0.0 && (kind == "mai" || sheet > 0.0) {
            let per = per_package(kind, unit, sheet);
            if h.kind == HikiKind::All {
                actual = remaining;
            }
            actual.div_euclid(per) + (actual.rem_euclid(per) != 0) as i64
        } else {
            1
        };
        out.push((h.order_no.clone(), packages));
        remaining -= actual;
    }
    Ok(out)
}

/// 梱包数。出せないときは理由
pub fn total_packages(r: &Found) -> Result<i64, &'static str> {
    Ok(package_rows(r)?.iter().map(|(_, n)| n).sum())
}

/// オーダーごとの梱包数
pub fn packages_by_order(r: &Found) -> Result<HashMap<String, i64>, &'static str> {
    let mut counts: HashMap<String, i64> = r.order_nos().into_iter().map(|o| (o, 0)).collect();
    for (o, n) in package_rows(r)? {
        if !o.is_empty() {
            *counts.entry(o).or_default() += n;
        }
    }
    Ok(counts)
}

/// 入力欄のロット番号を、半角の大文字と数字だけにする
pub fn narrow_no(text: &str) -> String {
    text.chars().map(|c| match c as u32 {
        n @ (0xFF10..=0xFF19 | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A) => char::from_u32(n - 0xFEE0).unwrap_or(c),
        _ => c,
    }).filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}
