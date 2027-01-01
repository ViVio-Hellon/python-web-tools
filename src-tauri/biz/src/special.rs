//! 特別な梱包: プロテックの判定・パレット限定・裸梱包(1P0113)の資材
//! (元: `packaging_tool/special_packaging.py` `protec_rules.py` `pallet_limit_rules.py`)
use rusqlite::Connection;

use crate::local_db::rule_rows;
use crate::pallet_fit::size;
use crate::pynum::{format_g, py_float, repr, strip, Value};
use crate::sqlite_toolkit::{fetch_all, Retry, Row};
use crate::{log, say};

const NAME: &str = "packaging_tool.special_packaging";
pub const SPEC_1P0113: &str = "1P0113";
pub const SPEC_1P1216: &str = "1P1216";
pub const PROTEC_BOARD_TYPE: &str = "プロテックボード";
pub const DEFAULT_BOARD_TYPE: &str = "ハードボード";
pub const PROTEC_TABLE: &str = "プロテック条件";
pub const LIMIT_TABLE: &str = "パレット限定条件";
const EPS: f64 = 1e-6;

/// 包装仕様NO の比べ方(空白を全部除いて大文字に)
pub fn normalize_spec(s: &str) -> String {
    s.split(crate::pynum::is_space).collect::<String>().to_uppercase()
}

// ------------------------------------------------------------------ 範囲
type Range = (Option<f64>, Option<f64>);

/// 空・読めない・0 は「決めていない」
fn bound(v: &Value) -> Option<f64> {
    match v {
        Value::Null => None,
        v => py_float(&v.py_str()).filter(|f| *f != 0.0),
    }
}
fn range(r: &Row, name: &str) -> Range {
    (bound(r.get(&format!("{name}_最小"))), bound(r.get(&format!("{name}_最大"))))
}
fn within((low, high): Range, v: f64, eps: f64) -> bool {
    (low.is_none() && high.is_none()) || (v > 0.0 && low.is_none_or(|x| v >= x - eps) && high.is_none_or(|x| v <= x + eps))
}
fn range_text(r: Range, eps: f64) -> Option<String> {
    let g = |v| format_g(v, 6);
    Some(match r {
        (None, None) => return None,
        (Some(a), Some(b)) if a == b || (a - b).abs() < eps => g(a),
        (Some(a), Some(b)) => format!("{}〜{}", g(a), g(b)),
        (Some(a), None) => format!("{}以上", g(a)),
        (None, Some(b)) => format!("{}以下", g(b)),
    })
}

// ------------------------------------------------------------------ プロテック
#[derive(Debug, Clone, PartialEq)]
pub struct ProtecRule {
    pub spec: String,
    pub ranges: [Range; 3],
}
impl ProtecRule {
    pub fn has_size(&self) -> bool {
        self.ranges.iter().any(|r| r.0.is_some() || r.1.is_some())
    }
    pub fn describe(&self) -> String {
        let parts: Vec<String> = self.ranges.iter().zip(["厚", "幅", "丈"]).filter_map(|(r, n)| Some(format!("{n} {}", range_text(*r, EPS)?))).collect();
        if parts.is_empty() { self.spec.clone() } else { format!("{} ｵｰﾀﾞｰ{}", self.spec, parts.join(" / ")) }
    }
}
pub fn protec_rules(conn: &Connection) -> Vec<ProtecRule> {
    rule_rows(conn, PROTEC_TABLE, "packaging_tool.protec_rules").iter()
        .map(|r| ProtecRule { spec: normalize_spec(&r.get("包装仕様NO").text_or_empty()), ranges: ["オーダー厚", "オーダー幅", "オーダー丈"].map(|n| range(r, n)) })
        .filter(|r| !r.spec.is_empty()).collect()
}
/// その包装仕様で、寸法の条件が付いているもの
pub fn specs_with_size<'a>(rules: &'a [ProtecRule], spec: &str) -> Vec<&'a ProtecRule> {
    let key = normalize_spec(spec);
    rules.iter().filter(|r| r.spec == key && r.has_size()).collect()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Protec {
    pub on: bool,
    pub is_1p1216: bool,
    pub forced: bool,
    pub rule: String,
}
impl Protec {
    pub fn board_type(&self) -> &'static str {
        if self.on { PROTEC_BOARD_TYPE } else { DEFAULT_BOARD_TYPE }
    }
}

/// プロテックか。`order` はオーダーの厚・幅・丈(0 は分からない)
pub fn protec_state(rules: &[ProtecRule], spec: &str, order: [f64; 3], forced: bool) -> Protec {
    let spec = normalize_spec(spec);
    let hit = rules.iter().find(|r| r.spec == spec && !spec.is_empty() && r.ranges.iter().zip(order).all(|(r, v)| within(*r, v, EPS)));
    let on = forced || hit.is_some();
    let got = Protec { on, is_1p1216: on && spec == SPEC_1P1216, forced, rule: hit.map_or(String::new(), ProtecRule::describe) };
    say!(NAME, "protec_state: spec={spec} 厚={} 幅={} 丈={} 強制={} -> is_protec={} ({})", plain(order[0]), plain(order[1]), plain(order[2]), crate::boards::yes(forced), crate::boards::yes(on), got.rule);
    got
}
/// 数の見せ方(0 は Python では整数の 0 が渡る)
fn plain(v: f64) -> String {
    if v == 0.0 { "0".into() } else { repr(v) }
}

// ------------------------------------------------------------------ パレット限定
#[derive(Debug, Clone, PartialEq)]
pub struct LimitRule {
    pub spec: String,
    pub customer: String,
    pub delivery: String,
    pub made: [Range; 2],
    pub order: [Range; 3],
    pub industry: String,
    pub pallet: (i64, i64),
}
fn pallet_text(industry: &str, p: (i64, i64)) -> String {
    format!("{industry}{}{}×{}", if industry.is_empty() { "" } else { " " }, p.0, p.1)
}
impl LimitRule {
    pub fn describe(&self) -> String {
        let mut parts = vec![];
        if !self.customer.is_empty() {
            parts.push(format!("取引先 {}", self.customer));
        }
        if !self.delivery.is_empty() {
            parts.push(format!("納入先 {}", self.delivery));
        }
        let mut add = |rs: &[Range], names: &[&str], eps| parts.extend(rs.iter().zip(names).filter_map(|(r, n)| Some(format!("{n} {}", range_text(*r, eps)?))));
        add(&self.made, &["製造板幅", "製造板丈"], 0.0);
        add(&self.order, &["ｵｰﾀﾞｰ厚", "ｵｰﾀﾞｰ幅", "ｵｰﾀﾞｰ丈"], EPS);
        let head = if parts.is_empty() { self.spec.clone() } else { format!("{} {}", self.spec, parts.join(" / ")) };
        format!("{head} → {}", pallet_text(&self.industry, self.pallet))
    }
}
pub fn limit_rules(conn: &Connection) -> Vec<LimitRule> {
    let name = "packaging_tool.pallet_limit_rules";
    let t = |v: &Value| strip(&v.text_or_empty()).to_string();
    rule_rows(conn, LIMIT_TABLE, name).iter().map(|r| LimitRule {
        spec: normalize_spec(&r.get("包装仕様NO").text_or_empty()),
        customer: t(r.get("取引先名称")),
        delivery: t(if r.get("納入先名称").truthy() { r.get("納入先名称") } else { r.get("納入先") }),
        made: ["製造板幅", "製造板丈"].map(|n| range(r, n)),
        order: ["オーダー板厚", "オーダー板幅", "オーダー板丈"].map(|n| range(r, n)),
        industry: t(r.get("業界")),
        pallet: (size(r.get("パレット幅")), size(r.get("パレット丈"))),
    }).filter(|r| !r.spec.is_empty()).filter(|r| {
        let usable = r.pallet.0 > 0 && r.pallet.1 > 0;
        if !usable {
            log::warn(name, &format!("{LIMIT_TABLE}: パレット幅・丈が無い行は使いません({})", r.spec));
        }
        usable
    }).collect()
}

/// 効いているパレット限定
#[derive(Debug, Clone, PartialEq)]
pub struct Limit {
    pub industry: String,
    pub pallet: (i64, i64),
    pub rule: String,
    pub spec: String,
}
impl Limit {
    pub fn pallet_text(&self) -> String {
        pallet_text(&self.industry, self.pallet)
    }
    /// 限定のときに外すパレットか
    pub fn rejects(&self, industry: &str, width: i64, length: i64) -> bool {
        (!self.industry.is_empty() && strip(industry) != self.industry) || (width, length) != self.pallet
    }
}

/// パレットが限定されるロットか
pub fn check_limit(rules: &[LimitRule], spec: &str, customer: &str, made: [f64; 2], order: [f64; 3], delivery: &str) -> Option<Limit> {
    let key = normalize_spec(spec);
    let hit = rules.iter().find(|r| {
        r.spec == key && (r.customer.is_empty() || customer.contains(&r.customer)) && (r.delivery.is_empty() || delivery.contains(&r.delivery))
            && r.made.iter().zip(made).all(|(r, v)| within(*r, v.trunc(), 0.0)) && r.order.iter().zip(order).all(|(r, v)| within(*r, v, EPS))
    });
    let got = hit.map(|r| Limit { industry: r.industry.clone(), pallet: r.pallet, rule: r.describe(), spec: r.spec.clone() });
    say!(NAME, "check_1p1185_mode: hosoNo={spec} 取引先={customer} 納入先={delivery} 幅={} 丈={} -> {} ({})", plain(made[0]), plain(made[1]), crate::boards::yes(got.is_some()), got.as_ref().map_or("", |g| &g.rule));
    got
}

// ------------------------------------------------------------------ 裸梱包(1P0113)
pub fn is_1p0113(spec: &str) -> bool {
    strip(spec) == SPEC_1P0113
}
/// 長さと本数の決まりの説明(裸梱包の画面)
pub const RULE_TEXT: &str = "溝切角材の長さ = 幅 + 10mm(コードは幅で引く)。本数は丈で決まる(〜1800: 2本 / 〜2400: 3本 / それより長い: 4本)。松板の長さは丈で決まる(〜949: 丈のまま / 〜1800: 950 / 〜2400: 1600 / それより長い: 2330)。";
pub const KAKUZAI: &str = "溝切角材";
pub const MATSUITA: &str = "松板";
pub const KAKUZAI_SIZE_LABEL: &str = "溝切角材\u{3000}75x75";
pub const MATSUITA_SIZE_LABEL: &str = "松板\u{3000}24x120";
const NOT_FOUND: &str = "該当なし";
const NO_SIZE: &str = "製品ｻｲｽﾞ未設定";

/// 松板の丈(A寸法)
pub fn a_value(length: i64) -> i64 {
    match length {
        ..=949 => length,
        950..=1800 => 950,
        1801..=2400 => 1600,
        _ => 2330,
    }
}
fn kakuzai_base(length: i64) -> i64 {
    match length {
        ..=1800 => 2,
        1801..=2400 => 3,
        _ => 4,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialHit {
    pub name: &'static str,
    pub found: bool,
    pub info: String,
    pub code: String,
    pub unit: String,
}
impl MaterialHit {
    fn none(name: &'static str, info: &str) -> Self {
        MaterialHit { name, found: false, info: info.into(), code: String::new(), unit: String::new() }
    }
    pub fn is_ok(&self) -> bool {
        self.found && ![NOT_FOUND, "DB接続エラー", "テーブル名エラー"].contains(&self.info.as_str())
    }
    pub fn full_info(&self) -> String {
        format!("{} {}  CD:{}  単位:{}", self.name, self.info, dash(&self.code), dash(&self.unit))
    }
    pub fn cell_text(&self) -> String {
        if !self.is_ok() {
            return format!("{} {}", self.name, self.info);
        }
        format!("{}\n{}\nコード:{}\n単位:{}", self.name, self.info, dash(&self.code), dash(&self.unit))
    }
}
/// 空なら「---」
pub fn dash(s: &str) -> &str {
    if s.is_empty() { "---" } else { s }
}

fn find_material(conn: &Connection, name: &'static str, atsu: i64, haba: i64, target: i64) -> MaterialHit {
    let args = [Value::from(name), Value::Int(atsu), Value::Int(haba), Value::Int(target), Value::Int(target)];
    let sql = "SELECT 品名, 厚, 幅, 丈min, 丈max, コード, 単位, 備考 FROM 松板角材 WHERE 品名 = ? AND 厚 = ? AND 幅 = ? AND 丈min <= ? AND 丈max >= ? ORDER BY 管理番号";
    let rows = fetch_all(conn, sql, &args, "find_material", Retry::default()).unwrap_or_default();
    let Some(row) = rows.first() else {
        say!(NAME, "find_material: 該当なし {name} 厚={atsu} 幅={haba} 丈={target}");
        return MaterialHit::none(name, NOT_FOUND);
    };
    let t = |r: &Row, k: &str| strip(&r.get(k).text_or_empty()).to_string();
    let n = |k: &str| match row.get(k) {
        Value::Null => String::new(),
        Value::Float(f) if f.fract() == 0.0 => format!("{f:.0}"),
        v => v.py_str(),
    };
    let mut info = format!("{}x{} 丈:{}-{}", n("厚"), n("幅"), n("丈min"), n("丈max"));
    let note = t(row, "備考");
    if !note.is_empty() {
        info += &format!(" ({note})");
    }
    let codes: Vec<String> = rows.iter().map(|r| r.get("コード").text_or_empty()).collect();
    if codes.iter().any(|c| *c != codes[0]) {
        let label = |r: &Row| {
            let note = t(r, "備考");
            format!("{}({})", r.get("コード").py_str(), if note.is_empty() { "備考なし" } else { &note })
        };
        info += &format!(" ※同じ条件で{}件: {}。{} を使います", codes.len(), rows.iter().map(label).collect::<Vec<_>>().join("・"), label(row));
        let list = codes.iter().map(|c| crate::pyjson::py_repr_str(c)).collect::<Vec<_>>().join(", ");
        log::warn(NAME, &format!("find_material: 同じ条件で複数のコード {name} 厚={atsu} 幅={haba} 丈={target} → [{list}]"));
    }
    let hit = MaterialHit { name, found: true, info, code: codes[0].clone(), unit: row.get("単位").text_or_empty() };
    say!(NAME, "find_material: ヒット {} code={}", hit.info, hit.code);
    hit
}

#[derive(Debug, Clone, PartialEq)]
pub struct Materials {
    pub width: i64,
    pub length: i64,
    pub a_value: i64,
    pub kakuzai_length: i64,
    pub base_kakuzai: i64,
    pub base_matsuita: i64,
    pub kakuzai: MaterialHit,
    pub matsuita: MaterialHit,
}
impl Default for Materials {
    fn default() -> Self {
        Materials { width: 0, length: 0, a_value: 0, kakuzai_length: 0, base_kakuzai: 0, base_matsuita: 2, kakuzai: MaterialHit::none(KAKUZAI, NOT_FOUND), matsuita: MaterialHit::none(MATSUITA, NOT_FOUND) }
    }
}
impl Materials {
    pub fn kakuzai_label(&self) -> String {
        if self.kakuzai.is_ok() { format!("{}mm", self.kakuzai_length) } else { self.kakuzai.info.clone() }
    }
    pub fn matsuita_label(&self) -> String {
        if self.matsuita.is_ok() { format!("{}mm", self.a_value) } else { self.matsuita.info.clone() }
    }
    pub fn tip(&self) -> String {
        format!("角材 CD:{}  松板 CD:{}  単位:{}", dash(&self.kakuzai.code), dash(&self.matsuita.code), dash(&self.matsuita.unit))
    }
}

pub fn load_materials(conn: &Connection, width: i64, length: i64) -> Materials {
    if width <= 0 || length <= 0 {
        say!(NAME, "load_materials: 製品サイズ未設定 w={width} l={length}");
        return Materials { width, length, kakuzai: MaterialHit::none(KAKUZAI, NO_SIZE), matsuita: MaterialHit::none(MATSUITA, NO_SIZE), ..Default::default() };
    }
    let a = a_value(length);
    let m = Materials {
        width, length, a_value: a, kakuzai_length: width + 10, base_kakuzai: kakuzai_base(length), base_matsuita: 2,
        kakuzai: find_material(conn, KAKUZAI, 75, 75, width),
        matsuita: find_material(conn, MATSUITA, 24, 120, a),
    };
    say!(NAME, "load_materials: A={a} 角材丈={} 本数={} 松板={}枚", m.kakuzai_length, m.base_kakuzai, m.base_matsuita);
    m
}
