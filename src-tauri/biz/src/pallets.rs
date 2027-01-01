//! パレットの一覧・絞り込み・自動選定と、ボード・寸法の受け付け
//! (元: `packaging_tool/pallet_common.py` `pallet_list.py` `pallet_auto_select.py` `board_selection_service.py`)
use std::collections::HashSet;

use rusqlite::Connection;
use serde_json::{json, Value as J};

use crate::boards::{Palette, Product, Sel};
use crate::materials::{StockMap, ANGLE, NO_HIT};
use crate::pallet_fit::{base_symbol, size};
use crate::pynum::{py_float, repr, strip, Value};
use crate::say;
use crate::special::Limit;
use crate::sqlite_toolkit::{fetch_all, fetch_one, Retry, Row};
use crate::user_log::{Rejects, UserLog};

pub const MATRIX: &str = "単価表のマトリックス";
pub const DAI: &str = "台";
pub const MAI: &str = "枚";
pub const WIDTH2: &str = "幅2山";
pub const LEN2: &str = "丈2山";
const LOOSE: i64 = 5;
const PHYSICAL_MARGIN: i64 = 5;
const SEARCH_RANGE: i64 = 50;
const NEAR_MISS: usize = 3;

/// 数として読めるか(Python の `float()` で、有限)
pub fn number(text: &str) -> Option<f64> {
    py_float(text).filter(|v| v.is_finite())
}
fn whole(text: &str) -> Option<i64> {
    number(text).map(|v| v.trunc() as i64)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pallet {
    pub id: i64,
    pub width: i64,
    pub length: i64,
    pub w_min: i64,
    pub w_max: i64,
    pub l_min: i64,
    pub l_max: i64,
    pub industry: String,
    pub symbol: String,
    pub legs: i64,
    pub keta: i64,
    pub code: String,
    pub unit: String,
    pub remark: String,
    pub rotated: bool,
    pub exact: bool,
    pub tolerance: i64,
    pub two_stack: String,
}
impl Pallet {
    fn new(r: &Row) -> Pallet {
        let (n, t) = (|k: &str| size(r.get(k)), |k: &str| r.get(k).text_or_empty());
        Pallet {
            id: n("管理番号"), width: n("幅"), length: n("丈"), w_min: n("巾適合min"), w_max: n("巾適合max"), l_min: n("丈適合min"), l_max: n("丈適合max"),
            industry: t("業界"), symbol: strip(&t("記号")).into(), legs: n("脚数"), keta: n("桁数"), code: t("コード"), unit: t("単位"), remark: t("備考"), ..Default::default()
        }
    }
    /// 一覧に出す名前(記号・台か蓋か・備考)
    pub fn list_label(&self) -> String {
        let base = base_symbol(&Value::from(self.symbol.as_str()));
        let kind = match strip(&self.unit) {
            DAI => "ﾊﾟﾚｯﾄ台",
            MAI => "ﾊﾟﾚｯﾄ蓋",
            _ => "",
        };
        let note = strip(&self.remark);
        let note = if note == base { "" } else { note };
        [base.as_str(), kind, note].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
    }
    pub fn to_json(&self) -> J {
        json!([self.id, self.width, self.length, self.w_min, self.w_max, self.l_min, self.l_max, self.industry, self.symbol, self.legs, self.keta, self.code, self.unit, self.remark, self.rotated, self.exact, self.tolerance, self.two_stack, self.list_label()])
    }
    pub fn is_unit(&self, unit: &str) -> bool {
        strip(&self.unit) == unit
    }
    fn is_ex(&self) -> bool {
        self.symbol.to_uppercase().contains("EX")
    }
    /// 適合範囲が入っているか・逆さでないか
    fn range_ok(&self) -> bool {
        self.w_min != 0 && self.w_max != 0 && self.l_min != 0 && self.l_max != 0
    }
    fn inverted(&self) -> bool {
        self.w_max < self.w_min || self.l_max < self.l_min
    }
    fn fits(&self, w: Option<i64>, l: Option<i64>, tol: i64) -> bool {
        w.is_none_or(|w| self.w_min - tol <= w && w <= self.w_max + tol) && l.is_none_or(|l| self.l_min - tol <= l && l <= self.l_max + tol)
    }
    /// 現物に載るか
    fn carries(&self, w: i64, l: i64) -> bool {
        self.width == 0 || self.length == 0 || (w <= self.width + PHYSICAL_MARGIN && l <= self.length + PHYSICAL_MARGIN)
    }
}

/// 一覧・自動選定の絞り方
#[derive(Debug, Clone, Default)]
pub struct Flags<'a> {
    pub show_all: bool,
    pub ex_only: bool,
    pub is_ex_order: bool,
    pub two_stack: bool,
    pub hosozai: &'a str,
    pub limit: Option<&'a Limit>,
    /// 製造板厚(5×10 の強度UP の見分け)
    pub thickness: Option<f64>,
}

pub fn allowed_units(hosozai: &str, ex: bool) -> &'static [&'static str] {
    if ex || (!hosozai.is_empty() && hosozai != ANGLE && hosozai != NO_HIT) { &[DAI, MAI] } else { &[DAI] }
}
impl Flags<'_> {
    fn unit_ok(&self, p: &Pallet) -> bool {
        allowed_units(self.hosozai, self.is_ex_order).contains(&strip(&p.unit))
    }
    fn ex_mode(&self) -> bool {
        self.is_ex_order && self.ex_only
    }
    fn listed(&self, p: &Pallet) -> bool {
        if self.ex_mode() { p.is_ex() } else { self.unit_ok(p) && (self.show_all || !p.is_ex()) }
    }
    fn limited_out(&self, p: &Pallet) -> bool {
        self.limit.is_some_and(|l| l.rejects(&p.industry, p.width, p.length))
    }
}

fn all(conn: &Connection, order: &str, caller: &str) -> Vec<Pallet> {
    fetch_all(conn, &format!("SELECT * FROM PalletMaster ORDER BY {order}"), &[], caller, Retry::default()).unwrap_or_default().iter().map(Pallet::new).collect()
}

/// 実コードのある寸法(同じ寸法の「単価表のマトリックス」の行は出さない)
fn coded(rows: &[Pallet]) -> HashSet<(i64, i64)> {
    rows.iter().filter(|r| !matches!(strip(&r.code), "" | MATRIX)).map(|r| (r.width, r.length)).collect()
}
fn hidden(coded: &HashSet<(i64, i64)>, p: &Pallet) -> bool {
    strip(&p.code) == MATRIX && coded.contains(&(p.width, p.length))
}

/// 寸法と記号(と行の番号)でその行を引く。番号があるのに中身が違えば None
pub fn find(conn: &Connection, width: i64, length: i64, symbol: &str, row_id: Option<i64>, hosozai: &str, ex: bool) -> Option<Pallet> {
    let same = |p: &Pallet| (p.width, p.length) == (width, length) && p.symbol == strip(symbol);
    if let Some(id) = row_id.filter(|i| *i != 0) {
        return fetch_one(conn, "SELECT * FROM PalletMaster WHERE 管理番号 = ?", &[Value::Int(id)], "find_pallet_row", Retry::default()).map(|r| Pallet::new(&r)).filter(same);
    }
    let rows: Vec<Pallet> = by_size(conn, width, length, "find_pallet_row").into_iter().filter(same).collect();
    let flags = Flags { hosozai, is_ex_order: ex, ..Default::default() };
    rows.iter().find(|p| flags.unit_ok(p)).or(rows.first()).cloned()
}
fn by_size(conn: &Connection, width: i64, length: i64, caller: &str) -> Vec<Pallet> {
    fetch_all(conn, "SELECT * FROM PalletMaster WHERE 幅 = ? AND 丈 = ? ORDER BY 管理番号", &[Value::Int(width), Value::Int(length)], caller, Retry::default()).unwrap_or_default().iter().map(Pallet::new).collect()
}

/// 選んである行を、いまのマスタから引き直す(コード → 寸法・記号・業界・単位)
pub fn refind(conn: &Connection, row: &Pallet) -> Option<Pallet> {
    let code = strip(&row.code);
    let mut found = None;
    if !matches!(code, "" | MATRIX) {
        let hits = fetch_all(conn, "SELECT * FROM PalletMaster WHERE TRIM(コード) = ? ORDER BY 管理番号", &[code.into()], "refind_pallet_row", Retry::default()).unwrap_or_default();
        found = (hits.len() == 1).then(|| Pallet::new(&hits[0]));
    }
    let found = found.or_else(|| {
        let same: Vec<Pallet> = by_size(conn, row.width, row.length, "refind_pallet_row").into_iter()
            .filter(|h| h.symbol == strip(&row.symbol) && strip(&h.industry) == strip(&row.industry) && strip(&h.unit) == strip(&row.unit)).collect();
        same.iter().find(|h| strip(&h.code) == code).or(same.first()).cloned()
    })?;
    Some(Pallet { rotated: row.rotated, exact: row.exact, tolerance: row.tolerance, two_stack: row.two_stack.clone(), ..found })
}

/// 全部の一覧(幅の順)
pub fn list(conn: &Connection, f: &Flags) -> Vec<Pallet> {
    let rows = all(conn, "幅", "list_pallet_sizes");
    let coded = coded(&rows);
    rows.into_iter().filter(|p| p.width != 0 && p.length != 0 && !f.limited_out(p) && !hidden(&coded, p) && f.listed(p)).collect()
}

/// パレットの寸法で直に探す(±50mm)
pub fn search_direct(conn: &Connection, width: &str, length: &str, f: &Flags) -> Vec<Pallet> {
    let (w, l) = (whole(width).unwrap_or(0), whole(length).unwrap_or(0));
    let rows = all(conn, "管理番号", "search_pallet_direct");
    let coded = coded(&rows);
    let near = |want: i64, v: i64| want == 0 || (v - want).abs() <= SEARCH_RANGE;
    rows.into_iter().filter(|p| p.width != 0 && p.length != 0 && !f.limited_out(p) && !hidden(&coded, p) && near(w, p.width) && near(l, p.length) && f.listed(p)).collect()
}

/// 5×10 の板厚の条件: (使ってよいか, 板厚が分からないので注意を出すか)
fn thickness_5x10(symbol: &str, thickness: Option<f64>) -> (bool, bool) {
    let strong = base_symbol(&Value::from(symbol)) == "強度UP";
    match thickness {
        None => (true, true),
        Some(t) => (if t <= 13.0 { strong } else { !strong }, false),
    }
}
fn or_none(s: &str) -> &str {
    if s.is_empty() { "(なし)" } else { s }
}
fn side(v: Option<i64>) -> String {
    v.map_or("(未入力)".into(), |v| v.to_string())
}
fn thick_text(t: Option<f64>) -> String {
    t.map_or("None".into(), repr)
}

/// 製品の寸法に合うパレット(片方の辺だけでもよい)
pub fn list_for_product(conn: &Connection, width: Option<i64>, length: Option<i64>, f: &Flags, ulog: &mut UserLog) -> Vec<Pallet> {
    ulog.within("パレット", |ulog| for_product(conn, width, length, f, ulog))
}
fn for_product(conn: &Connection, width: Option<i64>, length: Option<i64>, f: &Flags, ulog: &mut UserLog) -> Vec<Pallet> {
    type Try = (Option<i64>, Option<i64>, bool, &'static str);
    let rows = all(conn, "管理番号", "list_pallets_for_product");
    let coded = coded(&rows);
    let mut rejects = Rejects::new();
    let both = width.is_some() && length.is_some();
    ulog.strong(format!("[パレット絞り込み] 製品 {} x {}{}{}", side(width), side(length), if f.two_stack { "【2山積】" } else { "" }, if both { "" } else { "(打った辺の適合範囲だけ見ます)" }));
    ulog.log(format!("  マスタ {}件 / 許容差 ±{LOOSE}mm / EX表示={}{}", rows.len(), if f.show_all { "する" } else { "しない" }, if f.ex_mode() { "  EXオンリー" } else { "" }));
    let twice = |v: i64| Some(v * 2);
    let tries: Vec<Try> = match (width, length, f.two_stack) {
        (Some(w), Some(l), true) => vec![(twice(w), Some(l), false, WIDTH2), (twice(l), Some(w), true, WIDTH2), (Some(w), twice(l), false, LEN2), (Some(l), twice(w), true, LEN2)],
        (Some(w), Some(l), false) => vec![(Some(w), Some(l), false, ""), (Some(l), Some(w), true, "")],
        (Some(w), None, true) => vec![(twice(w), None, false, WIDTH2)],
        (Some(w), None, false) => vec![(Some(w), None, false, "")],
        (None, Some(l), true) => vec![(None, twice(l), false, LEN2)],
        (None, Some(l), false) => vec![(None, Some(l), false, "")],
        (None, None, _) => vec![],
    };
    let mut out = vec![];
    for mut p in rows {
        if p.width == 0 || p.length == 0 {
            continue;
        }
        let label = format!("{}x{}", p.width, p.length);
        let mut no = |why: String| rejects.log(ulog, format!("  ×除外: {label} {why}"));
        if f.limited_out(&p) {
            no("1P1185モード対象外です".into());
            continue;
        }
        if hidden(&coded, &p) {
            no("単価表のマトリックス(実コード行と重複)です".into());
            continue;
        }
        if !p.range_ok() || p.inverted() {
            no("適合範囲がマスタ側で不正です".into());
            continue;
        }
        let allowed: Vec<&Try> = tries.iter().filter(|t| match t.3 {
            WIDTH2 => p.industry == "スカシ" || (p.keta > 0 && p.keta % 2 == 1),
            LEN2 => matches!(p.industry.as_str(), "スカシ" | "タイト") && p.legs >= 3,
            _ => true,
        }).collect();
        if f.two_stack && allowed.is_empty() {
            no(format!("2山積の条件に合いません(業界 {} / 桁数 {} / 脚数 {})", or_none(&p.industry), p.keta, p.legs));
            continue;
        }
        let Some(&&(w, l, rotated, kind)) = allowed.iter().find(|t| p.fits(t.0, t.1, LOOSE)) else {
            no(format!("適合範囲外(巾{}〜{} / 丈{}〜{})", p.w_min, p.w_max, p.l_min, p.l_max));
            continue;
        };
        if !p.carries(w.unwrap_or(0), l.unwrap_or(0)) {
            no(format!("現物に載りません(製品 {}x{})", side(w), side(l)));
            continue;
        }
        if f.ex_mode() {
            if !p.is_ex() {
                no("EXオンリーですがEXではありません".into());
                continue;
            }
        } else if !f.show_all && p.is_ex() {
            no(format!("EX({})なので既定では出しません", p.symbol));
            continue;
        }
        if !f.unit_ok(&p) {
            no(format!("単位が{}です(出すのは{})", or_none(&p.unit), allowed_units(f.hosozai, f.is_ex_order).join("/")));
            continue;
        }
        if p.industry == "5×10" && !thickness_5x10(&p.symbol, f.thickness).0 {
            no(format!("5×10の板厚条件に合いません(記号 {} / 板厚 {})", p.symbol, thick_text(f.thickness)));
            continue;
        }
        p.exact = p.fits(w, l, 0);
        (p.rotated, p.tolerance, p.two_stack) = (rotated, if p.exact { 0 } else { LOOSE }, kind.into());
        ulog.log(format!("  ○候補: {label}{}{}{}", if rotated { "(回転)" } else { "" }, if kind.is_empty() { String::new() } else { format!("({kind})") }, if p.exact { "(厳密)".to_string() } else { format!("(+{LOOSE}mm)") }));
        out.push(p);
    }
    rejects.flush(ulog, "除外");
    ulog.strong(format!("[パレット絞り込み] {}件が候補です", out.len()));
    out
}

/// 打たれた字のまま(片方でも数なら絞り込み、どちらも無ければ全部)
pub fn list_by_text(conn: &Connection, width: &str, length: &str, f: &Flags, ulog: &mut UserLog) -> Vec<Pallet> {
    let (w, l) = (whole(width), whole(length));
    if w.is_some() || l.is_some() { list_for_product(conn, w, l, f, ulog) } else { list(conn, f) }
}

// ------------------------------------------------------------------ 自動選定
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Auto {
    pub ok: bool,
    pub message: String,
    pub width: i64,
    pub length: i64,
    pub industry: String,
    pub symbol: String,
    pub pass_label: String,
    pub rotated: bool,
    pub needs_thickness_warning: bool,
    pub search_width: i64,
    pub search_length: i64,
    pub stack_dir: String,
    pub row_id: i64,
}
impl Auto {
    pub fn to_json(&self) -> J {
        json!([self.ok, self.message, self.width, self.length, self.industry, self.symbol, self.pass_label, self.rotated, self.needs_thickness_warning, self.search_width, self.search_length, self.stack_dir, self.row_id])
    }
}

fn category(industry: &str) -> &'static str {
    match industry {
        "1×2" | "4×8" | "4×10" | "5×10" | "3×6" | "5×8" => "特定業界",
        "タイト" => "タイト",
        "全面" => "全面",
        _ => "一般",
    }
}

/// 適合するいちばん小さいパレットを、段(業界の分類 × 厳密/±5 × 向き)の順に探す。先にログを空にする
pub fn auto_select(conn: &Connection, width: &str, length: &str, f: &Flags, ulog: &mut UserLog) -> Auto {
    let fail = |m: &str| Auto { message: m.into(), ..Default::default() };
    let (Some(pw), Some(pl)) = (whole(width), whole(length)) else { return fail("製品サイズが不正です") };
    if pw == 0 && pl == 0 {
        return fail("製品サイズが不正です");
    }
    let two = f.two_stack;
    ulog.clear();
    ulog.strong(format!("パレット検索を開始します...{}", if two { "【2山モード】" } else { "" }));
    ulog.log(format!("製品サイズ: {pw} x {pl}"));
    if two {
        ulog.log(format!("幅2山: 幅×2={} (通常) / 丈×2={} (回転) ※桁数奇数", pw * 2, pl * 2));
        ulog.log(format!("丈2山: 丈×2={} (通常) / 幅×2={} (回転) ※スカシ限定", pl * 2, pw * 2));
    }
    ulog.log(f.thickness.map_or("製造板厚: 未取得（Lot未検索）".into(), |t| format!("製造板厚: {}", repr(t))));
    let rows = all(conn, "管理番号", "auto_select_pallet");
    let coded = coded(&rows);
    let total = rows.len();
    let rows: Vec<Pallet> = rows.into_iter().filter(|p| p.width != 0 && p.length != 0 && p.range_ok() && !f.limited_out(p) && !hidden(&coded, p)).collect();
    if let Some(l) = f.limit {
        ulog.strong(format!("【{}モード】{} 限定で検索します", l.spec, l.pallet_text()));
    }
    let skipped = total - rows.len();
    ulog.log(format!("パレットマスタ: {total}件中 {}件を探索対象にします{}", rows.len(), if skipped > 0 { format!(" (幅/丈または適合範囲が未設定の{skipped}件を除外)") } else { String::new() }));
    let inverted = rows.iter().filter(|p| p.inverted()).count();
    if inverted > 0 {
        ulog.log(format!("  ※適合範囲がマスタ側で逆転している行が{inverted}件あります(この行は何を検索してもヒットしません。マスタ修正が必要)"));
    }
    // 蓋(枚)も一覧に出るときでも、自動で選ぶのは台だけ
    let only_dai = f.is_ex_order || allowed_units(f.hosozai, false).contains(&MAI);
    let listable = |p: &&Pallet| (!only_dai || p.is_unit(DAI)) && f.listed(p);
    let smallest = |found: &[&Pallet]| found.iter().copied().min_by_key(|p| p.width * p.length).cloned();
    let picked = |p: &Pallet| Auto { ok: true, width: p.width, length: p.length, industry: p.industry.clone(), symbol: p.symbol.clone(), row_id: p.id, ..Default::default() };
    let mut told = HashSet::new();
    let mut number = 0;
    let groups: &[&str] = if two { &["特定業界", "一般", "タイト", "全面", LEN2] } else { &["特定業界", "一般", "タイト", "全面"] };
    for (group, tol, turned) in groups.iter().flat_map(|g| [(*g, 0, false), (*g, 0, true), (*g, LOOSE, false), (*g, LOOSE, true)]) {
        number += 1;
        let len2 = group == LEN2;
        let (a, b) = if turned { (pl, pw) } else { (pw, pl) };
        let (w, l) = if len2 { (a, b * 2) } else if two { (a * 2, b) } else { (a, b) };
        let label = format!("{}({}/{})", if turned { "回転" } else { "通常" }, if len2 { "丈2山/スカシ・タイト" } else { group }, if tol == 0 { "厳密".to_string() } else { format!("±{tol}") });
        let tag = if len2 { "【丈2山】" } else if two { "【幅2山】" } else { "" };
        ulog.log(format!("Pass {number}: {label}{tag} (W={w} L={l} tol=±{tol})"));
        let (mut found, mut warn, mut near, mut even): (Vec<&Pallet>, HashSet<i64>, Vec<(i64, String)>, Vec<String>) = Default::default();
        for p in rows.iter().filter(listable) {
            let industry = if p.industry.is_empty() { "一般" } else { &p.industry };
            let size_ok = p.fits(Some(w), Some(l), tol);
            let type_ok = if len2 { matches!(industry, "スカシ" | "タイト") } else { category(industry) == group };
            let keta_ok = if len2 { p.legs >= 3 } else { !two || industry == "スカシ" || (p.keta > 0 && p.keta % 2 == 1) };
            let fits = p.carries(w, l);
            let at = format!("{}x{}", p.width, p.length);
            if size_ok && !fits && told.insert((p.width, p.length)) {
                ulog.log(format!("  ×除外: {at} (製品{w}x{l}が現物からはみ出す→適合範囲が現物より広い。設定画面の「適合範囲を再計算」で直ります)"));
            }
            if !(size_ok && type_ok && keta_ok && fits) {
                let range = format!("(W:{}~{} L:{}~{})", p.w_min, p.w_max, p.l_min, p.l_max);
                let mut why = vec![];
                if !size_ok {
                    why.push(format!("{}{range}", if p.inverted() { "適合範囲がマスタ側で逆転" } else { "範囲外" }));
                }
                if !fits {
                    why.push(format!("現物に載らない(製品{w}x{l} > パレット{at})"));
                }
                if !type_ok {
                    why.push(format!("属性({industry})"));
                }
                if two && !keta_ok {
                    why.push(if len2 { format!("脚数不足({}本)", p.legs) } else { format!("桁数偶数({})", p.keta) });
                }
                near.push(((p.width - w).abs() + (p.length - l).abs(), format!("{at} → {}", why.join("+"))));
                if two && !len2 && size_ok && type_ok && !keta_ok {
                    even.push(format!("{at} (桁数={}/偶数のため2山不可)", p.keta));
                }
                continue;
            }
            if industry == "5×10" {
                let (ok, needs) = thickness_5x10(&p.symbol, f.thickness);
                if !ok {
                    let t = thick_text(f.thickness);
                    ulog.log(if f.thickness.is_some_and(|t| t <= 13.0) {
                        format!("  △スキップ: {at} (5×10/板厚{t}≦13.0 記号={} → 強度UP以外は除外)", p.symbol)
                    } else {
                        format!("  △スキップ: {at} (5×10/板厚{t}>13.0 → 強度UPは薄板専用のため除外)")
                    });
                    continue;
                }
                if needs {
                    warn.insert(p.id);
                }
            }
            found.push(p);
            ulog.log(format!("  候補: {at} ({industry})"));
        }
        if found.is_empty() {
            near.sort_by_key(|n| n.0);
            near.iter().take(NEAR_MISS).for_each(|n| ulog.log(format!("  ×惜しい: {}", n.1)));
        }
        if !even.is_empty() {
            ulog.log(format!("  △桁数偶数のため2山除外({}件):", even.len()));
            even.iter().for_each(|t| ulog.log(format!("    ×{t}")));
        }
        let Some(best) = smallest(&found) else {
            ulog.log("  → 該当なし");
            continue;
        };
        let detail = if two && !len2 { format!(" / 桁数={}", best.keta) } else { String::new() };
        let more = if found.len() > 1 { format!(" ← {}件中最小", found.len()) } else { String::new() };
        ulog.strong(format!("  決定(最小面積): {}x{} ({}{detail}){more}", best.width, best.length, best.industry));
        let warning = warn.contains(&best.id);
        if warning {
            ulog.log("板厚13.0mmに注意（板厚情報なし）");
        }
        ulog.strong(format!("Pass {number} で決定{}", if turned { "（製品回転）" } else { "" }));
        let dir = if !two { "" } else if len2 { "丈" } else { "幅" };
        if two {
            ulog.strong(format!("2山の向き: {dir}方向（製品サイズの「セット」で{dir}を2倍して扱います）"));
        }
        return Auto { message: format!("パレットを自動選定しました({label})"), pass_label: label, rotated: turned, needs_thickness_warning: warning, search_width: w, search_length: l, stack_dir: dir.into(), ..picked(&best) };
    }
    ulog.strong("適合なし → 強制入替えサイズ検索中...");
    let (w, l) = if two { (pw * 2, pl) } else { (pl, pw) };
    let found: Vec<&Pallet> = rows.iter().filter(listable).filter(|p| p.fits(Some(w), Some(l), 0) && p.carries(w, l) && (!two || p.industry == "スカシ" || (p.keta > 0 && p.keta % 2 == 1))).collect();
    if let Some(best) = smallest(&found) {
        ulog.strong(format!("【決定】強制入替えで適合: {} x {}", best.width, best.length));
        return Auto { message: "パレットを自動選定しました(強制フォールバック)".into(), pass_label: "強制フォールバック".into(), search_width: w, search_length: l, stack_dir: if two { "幅" } else { "" }.into(), ..picked(&best) };
    }
    ulog.strong("適合パレットなし");
    fail("適合するパレットが見つかりませんでした")
}

// ------------------------------------------------------------------ 寸法・ボードの受け付け
pub const BAD_INPUT: &str = "bad_input";
pub const BUSINESS: &str = "business";

/// 断り: (文, 種類)
pub type Refusal = (String, &'static str);

fn bad(m: &str) -> Refusal {
    (m.into(), BAD_INPUT)
}

/// パレットの寸法を決める
pub fn apply_palette(width: &str, length: &str) -> Result<(String, Palette), Refusal> {
    let (Some(w), Some(l)) = (whole(width), whole(length)) else { return Err(bad("パレットサイズには数値を入力してください。")) };
    if w <= 0 || l <= 0 {
        return Err(bad("パレットサイズには正の数を入力してください。"));
    }
    Ok((format!("パレット: {w} × {l} (設定済)"), Palette::new(w, l)))
}

pub fn stack_note(two: bool, dir: &str, single: i64) -> String {
    match dir {
        _ if !two => String::new(),
        "幅" | "丈" => format!(" ※2山({dir}{single}×2)"),
        _ => " ※2山積(向き未決定→1山扱い)".into(),
    }
}

/// 製品の寸法を決める(2山は倍にする・収まる向きへ回す)。返すのは (文, 寸法, 回したか)
pub fn apply_product(width: &str, length: &str, palette: Option<&Palette>, two: bool, dir: &str) -> Result<(String, Product, bool), Refusal> {
    let (Some(mut w), Some(mut l)) = (whole(width), whole(length)) else { return Err(bad("製品サイズには数値を入力してください。")) };
    if w <= 0 || l <= 0 {
        return Err(bad("製品サイズには正の数を入力してください。"));
    }
    let Some(p) = palette else { return Err(("先にパレットサイズを設定してください。".into(), BUSINESS)) };
    let note = stack_note(two, dir, if dir == "幅" { w } else { l });
    if two {
        match dir {
            "幅" => w *= 2,
            "丈" => l *= 2,
            _ => {}
        }
        say!("packaging_tool.board_selection_service", "apply_product_size: 2山 向き=[{dir}] → 製品 {w}x{l}");
    }
    let straight = w <= p.width && l <= p.length;
    if !straight && !(w <= p.length && l <= p.width) {
        return Err((format!("製品サイズがパレットに収まりません。\nパレット: {} × {}\n製品: {w} × {l}", p.width, p.length), BUSINESS));
    }
    if !straight {
        (w, l) = (l, w);
    }
    Ok((format!("製品: {w} × {l} (設定済){}{note}", if straight { "" } else { " ※回転済(幅丈入替)" }), Product { width: w, length: l }, !straight))
}

const BOARDS_ONLY: &str = "ボード幅 > 0 AND ボード丈 > 0 AND COALESCE(ボードタイプ, '') <> '拠点'";

pub fn board_types(conn: &Connection) -> Vec<String> {
    let mut seen: Vec<String> = vec![];
    for r in fetch_all(conn, &format!("SELECT ボードタイプ FROM BoardMaster WHERE {BOARDS_ONLY} ORDER BY ボード幅"), &[], "list_board_types", Retry::default()).unwrap_or_default() {
        let t = r.get("ボードタイプ").text_or_empty();
        if !t.is_empty() && !seen.contains(&t) {
            seen.push(t);
        }
    }
    seen
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoardRow {
    pub id: i64,
    pub width: i64,
    pub length: i64,
    pub board_type: String,
    pub low: bool,
}
/// 候補のボード(幅の順)。`map` があれば在庫が薄い印を付ける
pub fn boards(conn: &Connection, board_type: &str, map: Option<&StockMap>) -> Vec<BoardRow> {
    let mut sql = format!("SELECT * FROM BoardMaster WHERE {BOARDS_ONLY}");
    let mut args: Vec<Value> = vec![];
    if !board_type.is_empty() {
        sql += " AND ボードタイプ = ?";
        args.push(board_type.into());
    }
    fetch_all(conn, &format!("{sql} ORDER BY ボード幅"), &args, "list_available_boards", Retry::default()).unwrap_or_default().iter().map(|r| {
        let (w, l, t) = (size(r.get("ボード幅")), size(r.get("ボード丈")), r.get("ボードタイプ").text_or_empty());
        BoardRow { id: size(r.get("管理番号")), width: w, length: l, low: map.is_some_and(|m| m.is_low(&t, w, l)), board_type: t }
    }).collect()
}

/// 手で足す
pub fn add_board(to: &mut Vec<Sel>, width: i64, length: i64, count: i64) -> Result<(), Refusal> {
    if !(1..=100).contains(&count) {
        return Err(bad("枚数は1〜100で入力してください。"));
    }
    to.push(Sel::new(width, length, count, ""));
    Ok(())
}
