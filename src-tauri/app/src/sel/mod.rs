//! 資材選択の作業の状態(元: `packaging_tool/selection_session.py` と `presenters/selection.py` の前半)。
//!
//! ロットから決まること(EX・裸梱包・プロテック・パレット限定・保護材)と、選んだ物(パレット・製品・ボード・アングル)を持つ。
mod angle;
mod boards;
pub mod outputs;
mod records;
mod tiling;
pub mod view;

use std::collections::{BTreeMap, HashMap};

use pt_biz::board_select as bs;
use pt_biz::boards::{Cuts, Palette, Picked, Product, Protec as CutPlan, Sel};
use pt_biz::log;
use pt_biz::lots::{self, g, Found};
use pt_biz::materials::{self, StockMap, ANGLE, NO_HIT};
use pt_biz::pallets::{self, Flags, Pallet, DAI, MAI, WIDTH2};
use pt_biz::placement::Plan as Placement;
use pt_biz::pynum::{py_float, strip};
use pt_biz::special::{self, Limit, Materials, Protec, SPEC_1P0113};
use pt_biz::user_log::UserLog;
use rusqlite::Connection;

use crate::hub::Hub;
use crate::work::Work;

const NAME: &str = "packaging_tool.selection_session";

pub const LIST_ALL: &str = "all";
pub const LIST_PRODUCT: &str = "product";
pub const LIST_DIRECT: &str = "direct";
pub const LIST_LIVE: &str = "product_live";

pub const BAD_INPUT: &str = "bad_input";
pub const NOT_LISTED: &str = "not_listed";
pub const NEEDS_SIZES: &str = "needs_sizes";
pub const NO_CANDIDATES: &str = "no_candidates";
pub const NOT_FOUND: &str = "not_found";
pub const DENIED: &str = "denied";
pub const FAILED: &str = "failed";

const QTY: (i64, i64) = (1, 10);
const SIZE_1P0113_MAX: i64 = 20000;

/// 共有の接続と、画面によらない物
#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub conn: &'a Connection,
    pub hub: &'a Hub,
}

/// 操作の結果
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Op {
    pub ok: bool,
    pub message: String,
    pub reason: &'static str,
    pub notes: Vec<String>,
}
pub fn done(message: impl Into<String>) -> Op {
    Op { ok: true, message: message.into(), ..Default::default() }
}
pub fn no(message: impl Into<String>, reason: &'static str) -> Op {
    Op { message: message.into(), reason, ..Default::default() }
}

/// 読み込んだ実績・敷き詰めの「切った記録」(選定の結果の代わり)
#[derive(Debug, Clone, Default)]
pub struct Facts {
    narrow: (bool, bool),
    protec: CutPlan,
    cut: Cuts,
    length_cut: Cuts,
    length_count: Cuts,
}

pub type Edits = BTreeMap<String, String>;

#[derive(Default)]
pub struct Desk {
    /// ロット一覧の絞り込み
    pub lots: pt_biz::lot_query::Browse,
    pub work: Work,
    pub ulog: UserLog,
    // ロットから決まること
    pub lot_no: String,
    pub lot: Option<Found>,
    pub thickness: Option<f64>,
    pub is_ex: bool,
    pub bare: bool,
    pub force_bare: bool,
    pub force_protec: bool,
    pub protec: Protec,
    pub limit: Option<Limit>,
    pub hosozai: String,
    pub materials: Materials,
    // 選んだ物
    pub palette: Palette,
    pub product: Product,
    pub show_all: bool,
    pub ex_only: bool,
    pub two_stack: bool,
    pub stack_dir: String,
    /// 2山で倍にした向き(幅・丈)
    stack_axis: Option<Axis>,
    pub stack_note: String,
    pub list_mode: &'static str,
    pub direct: [String; 2],
    pub live_product: [String; 2],
    pub live_pallet: [String; 2],
    pub pallet: Option<Pallet>,
    pub lid: Option<Pallet>,
    revs_seen: HashMap<&'static str, u64>,
    pub master_note: String,
    pub board_type: String,
    selected_with_fatigue: bool,
    pub stock: Option<StockMap>,
    pub lower: Vec<Sel>,
    pub upper: Vec<Sel>,
    picked: Option<Picked>,
    tiling: Option<tiling::State>,
    pub qty: i64,
    pub admin: bool,
    pub placement: Option<Placement>,
    method: String,
    placed_sign: String,
    product_rotated: bool,
    restored: Option<Facts>,
    usage_key: String,
    edits: HashMap<String, Edits>,
    pub angles: Vec<i64>,
    pub angle_cut: bool,
    pub angle_drawn: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Axis {
    Width,
    Length,
}

pub fn is_set(p: &Palette) -> bool {
    p.width > 0 && p.length > 0
}
pub fn product_set(p: &Product) -> bool {
    p.width > 0 && p.length > 0
}
fn on(v: bool) -> &'static str {
    if v { "ON" } else { "OFF" }
}
fn or<'a>(s: &'a str, other: &'a str) -> &'a str {
    if s.is_empty() { other } else { s }
}

impl Desk {
    pub fn new() -> Desk {
        Desk { list_mode: LIST_ALL, qty: 1, ..Default::default() }
    }

    /// 欄の名前を付けて動かす(画面のログの「欄」)
    fn tagged<T>(&mut self, area: &str, work: impl FnOnce(&mut Self) -> T) -> T {
        let before = std::mem::replace(&mut self.ulog.area, area.into());
        let out = work(self);
        self.ulog.area = before;
        out
    }

    fn with_flags<T>(&self, two_stack: bool, work: impl FnOnce(&Flags) -> T) -> T {
        work(&Flags { show_all: self.show_all, ex_only: self.ex_only, is_ex_order: self.is_ex, two_stack, hosozai: &self.hosozai, limit: self.limit.as_ref(), thickness: self.thickness })
    }

    // -------------------------------------------------------------- ロットから決まること
    pub fn spec(&self) -> String {
        self.lot.as_ref().map_or(String::new(), |r| r.odr.spec.clone())
    }
    fn order_size(&self) -> [f64; 3] {
        self.lot.as_ref().map_or([0.0; 3], |r| [r.lot.order.0, r.lot.order.1, r.lot.order.2])
    }
    fn shared_hosozai(&self) -> bool {
        !["", NO_HIT, ANGLE].contains(&self.hosozai.as_str())
    }
    /// 蓋を選べるか
    pub fn lid_mode(&self) -> bool {
        !self.bare && (self.is_ex || self.shared_hosozai())
    }
    /// 上用と下用が同じ板か
    pub fn shared(&self) -> bool {
        self.protec.on || self.shared_hosozai()
    }
    pub fn show_angle(&self) -> bool {
        !self.shared_hosozai()
    }

    /// 裸梱包に入る・出る。返すのは数量の初めの値(変えるときだけ)
    fn apply_bare(&mut self, e: Env, spec: &str, size: (i64, i64)) -> Option<i64> {
        let now = self.force_bare || strip(spec) == SPEC_1P0113;
        if now == self.bare {
            return if now { self.load_materials(e, size) } else { None };
        }
        self.bare = now;
        if now {
            self.ulog.strong(format!("[{SPEC_1P0113}] 裸梱包モード有効 (パレット・ボードは使わず角材+松板で組みます)"));
            return self.load_materials(e, size);
        }
        self.ulog.log(format!("[{SPEC_1P0113}] 裸梱包モード解除"));
        None
    }
    fn load_materials(&mut self, e: Env, size: (i64, i64)) -> Option<i64> {
        if !self.bare {
            return None;
        }
        let changed = size != (self.materials.width, self.materials.length);
        self.materials = special::load_materials(e.conn, size.0, size.1);
        let m = &self.materials;
        if m.kakuzai.is_ok() && m.matsuita.is_ok() {
            self.ulog.log(format!("[{SPEC_1P0113}] 角材 {}mm {}本 / 松板 {}mm {}枚", m.kakuzai_length, m.base_kakuzai, m.a_value, m.base_matsuita));
        } else {
            let missing: Vec<&str> = [&m.kakuzai, &m.matsuita].iter().filter(|h| !h.is_ok()).map(|h| h.name).collect();
            self.ulog.strong(format!("[{SPEC_1P0113}] 資材が引けません: {} ({})", missing.join("・"), m.kakuzai.info));
        }
        if !changed {
            return None;
        }
        let packages = self.lot.as_ref().map_or(0, |r| lots::total_packages(r).unwrap_or(-1));
        Some(if packages > 0 { packages } else { 1 }.min(10))
    }
    fn reset_qty(&mut self, v: Option<i64>) {
        if let Some(v) = v {
            self.qty = v.clamp(QTY.0, QTY.1);
        }
    }

    /// プロテックか決め直す。返すのは (切り替える先の種別, マスタに無い種別)
    fn check_protec(&mut self, e: Env, spec: &str, order: [f64; 3], types: &[String]) -> (bool, bool) {
        let rules = special::protec_rules(e.conn);
        let was = self.protec.on;
        self.protec = special::protec_state(&rules, spec, order, self.force_protec);
        let target = self.protec.board_type();
        if !self.protec.on && !spec.is_empty() {
            let near = special::specs_with_size(&rules, spec);
            if !near.is_empty() {
                let text: Vec<String> = near.iter().map(|r| r.describe()).collect();
                self.ulog.log(format!("[プロテック] 包装仕様NO={spec} の条件にｵｰﾀﾞｰ寸法が当たりません(厚 {} / 幅 {} / 丈 {}。条件: {})。通常のボードで選定します", g(order[0]), g(order[1]), g(order[2]), text.join(" または ")));
            }
        }
        if was && !self.protec.on {
            self.ulog.log("[プロテックモード] 解除");
        }
        let listed = types.iter().any(|t| t == target);
        let switch = listed && self.board_type != target;
        if !listed {
            log::warn("packaging_tool.presenters.selection", &format!("ボード種別 '{target}' がマスタにありません"));
            self.ulog.strong(format!("ボード種別 '{target}' がマスタにありません。種別を切り替えずに選定します"));
        }
        if self.protec.on {
            let p = &self.protec;
            let why = if p.forced && p.rule.is_empty() { "強制".to_string() } else { format!("条件 {}{}", p.rule, if p.forced { "・強制" } else { "" }) };
            self.ulog.strong(format!("[プロテックモード] 有効 包装仕様NO={}({why}) (上用は下用と同サイズ・許容-{}mm)", or(spec, "(なし)"), bs::PROTEC_TOLERANCE));
        }
        if switch {
            self.board_type = target.into();
        }
        (switch, !listed)
    }
    fn check_limit(&mut self, e: Env) {
        let Some(r) = &self.lot else { return };
        let was = self.limit.is_some();
        self.limit = special::check_limit(&special::limit_rules(e.conn), &r.odr.spec, &r.odr.customer, [r.lot.size.1, r.lot.size.2], self.order_size(), &r.odr.delivery);
        if let (Some(l), false) = (&self.limit, was) {
            let to = if r.odr.delivery.is_empty() { String::new() } else { format!(" 納入先={}", r.odr.delivery) };
            self.ulog.strong(format!("[{}モード パレット限定] 有効 取引先={}{to}(条件 {})", l.spec, r.odr.customer, l.rule));
        }
    }
    fn apply_hosozai(&mut self, hosozai: String) {
        self.hosozai = hosozai;
        if self.shared() {
            let why = if self.protec.on { "プロテック" } else { &self.hosozai };
            self.ulog.log(format!("[上下共用({why})] 上用は下用と同サイズになります"));
        }
    }
    fn lookup_hosozai(&self, e: Env) -> String {
        self.lot.as_ref().map_or(String::new(), |r| {
            let l = &r.lot;
            materials::upper_part_material(e.conn, &r.odr.spec, &l.zaishitsu, &l.choshitsu, &l.yoto_code, [l.size.0, l.size.1, l.size.2])
        })
    }
    pub fn lot_caption(&self) -> String {
        self.lot.as_ref().map_or(String::new(), |r| format!("Lot {} / 板厚 {}{}", r.lot.lot_no, g(r.lot.size.0), if r.odr.is_ex { "  [EX]" } else { "" }))
    }

    // -------------------------------------------------------------- マスタが変わったら
    /// 使う前に必ず呼ぶ。マスタの直しを、選んである物へ映す
    pub fn bind(&mut self, e: Env) {
        let mut changed = |t: &'static str| {
            let now = e.hub.revs.table(t);
            self.revs_seen.insert(t, now).is_some_and(|seen| seen != now)
        };
        let [pallet, bare, protec, hosozai, limit, boards, kanban] = ["PalletMaster", "松板角材", special::PROTEC_TABLE, "梱包保護材", special::LIMIT_TABLE, "BoardMaster", "看板置き場"].map(&mut changed);
        let mut notes: Vec<String> = vec![];
        if pallet {
            notes.extend(self.follow_pallets(e));
        }
        if bare {
            notes.extend(self.follow_bare(e));
        }
        if protec {
            notes.extend(self.follow_protec(e));
        }
        if hosozai {
            notes.extend(self.follow_hosozai(e));
        }
        if limit {
            notes.extend(self.follow_limit(e));
        }
        if boards || kanban {
            notes.extend(self.follow_stock(e));
        }
        if notes.is_empty() {
            return;
        }
        self.master_note = notes.join(" / ");
        self.ulog.strong(format!("[マスタ] {}", self.master_note));
        if !self.work.orders.is_empty() && !self.work.orders_restored {
            if self.send_refusal(e).is_none() {
                let orders = self.build_orders();
                self.work.set_orders(orders);
            } else {
                self.work.drop_orders();
            }
        }
    }
    fn follow_pallets(&mut self, e: Env) -> Vec<String> {
        let mut notes = vec![];
        for (slot, label) in [(&mut self.pallet, "パレット"), (&mut self.lid, "蓋")] {
            let Some(old) = slot.take() else { continue };
            *slot = pallets::refind(e.conn, &old);
            let dash = |s: &str| or(s, "---").to_string();
            match slot {
                None => notes.push(format!("選んでいた{label}({}×{} {} コード {})がパレットマスタに見つからなくなったので外しました。一覧から選び直してください", old.width, old.length, old.symbol, dash(&old.code))),
                Some(new) => {
                    let n = |v: i64| if v == 0 { "---".to_string() } else { v.to_string() };
                    let cells = |p: &Pallet| [("コード", dash(&p.code), p.code.clone()), ("単位", dash(&p.unit), p.unit.clone()), ("業界", dash(&p.industry), p.industry.clone()), ("記号", dash(&p.symbol), p.symbol.clone()),
                        ("脚数", n(p.legs), p.legs.to_string()), ("桁数", n(p.keta), p.keta.to_string()), ("備考", dash(&p.remark), p.remark.clone())];
                    let diff: Vec<String> = cells(&old).iter().zip(cells(new)).filter(|(a, b)| a.2 != b.2).map(|(a, b)| format!("{} {}→{}", a.0, a.1, b.1)).collect();
                    if !diff.is_empty() {
                        notes.push(format!("選んでいた{label}をパレットマスタのいまの中身にしました({})", diff.join("・")));
                    }
                }
            }
        }
        notes
    }
    fn follow_bare(&mut self, e: Env) -> Vec<String> {
        if !self.bare {
            return vec![];
        }
        let before = self.materials.clone();
        self.load_materials(e, (before.width, before.length));
        let after = &self.materials;
        [("角材", &before.kakuzai, &after.kakuzai), ("松板", &before.matsuita, &after.matsuita)].into_iter().filter(|(_, a, b)| (&a.code, &a.unit, a.is_ok(), &a.info) != (&b.code, &b.unit, b.is_ok(), &b.info))
            .map(|(label, a, b)| format!("{label}を松板角材のいまの中身にしました(コード {}→{}{})", or(&a.code, "---"), or(&b.code, "---"), if b.is_ok() { "" } else { "。マスタに該当がありません" })).collect()
    }
    fn follow_protec(&mut self, e: Env) -> Option<String> {
        let spec = self.lot.as_ref().filter(|r| r.found)?.odr.spec.clone();
        let was = self.protec.on;
        let types = self.board_types(e);
        let chosen = self.board_type.clone();
        self.check_protec(e, &spec, self.order_size(), &types);
        if self.protec.on == was {
            self.board_type = chosen;                                       // 判定が同じなら、選んである種別はそのまま
            return None;
        }
        let mut note = format!("プロテック条件が変わったので、このロットは{}(ボード種別 {})", if self.protec.on { "プロテックになりました" } else { "プロテックではなくなりました" }, self.board_type);
        if self.drop_boards() {
            note += "。前の判定で選んだボード・配置を外しました。選定し直してください";
        }
        Some(note)
    }
    fn follow_hosozai(&mut self, e: Env) -> Option<String> {
        self.lot.as_ref().filter(|r| r.found)?;
        let (before, after) = (self.hosozai.clone(), self.lookup_hosozai(e));
        if before == after {
            return None;
        }
        let mut note = format!("梱包保護材が変わったので、このロットの使用保護材を {} → {} にしました", or(&before, "なし"), or(&after, "なし"));
        let (shared, angle) = (self.shared(), self.show_angle());
        self.apply_hosozai(after);
        if self.shared() != shared && self.drop_boards() {
            note += "。上下共用が変わったので、選んだボード・配置を外しました(選定し直してください)";
        }
        if angle && !self.show_angle() && !self.angles.is_empty() {
            self.angles.clear();
            self.angle_drawn = false;
            note += "。アングルを使わなくなったので、選んだアングルを外しました";
        }
        if !self.lid_mode() && self.lid.take().is_some() {
            note += "。蓋を選べなくなったので、選んだ蓋を外しました";
        }
        Some(note)
    }
    fn follow_stock(&mut self, e: Env) -> Option<String> {
        let before = self.stock.clone()?;
        self.refresh_stock(e);
        (self.stock.as_ref() != Some(&before)).then(|| "置き場(ボードマスタのデータラベル・看板置き場)が変わったので、在庫考慮の地図を作り直しました(▲薄の印・在庫の加点が変わることがあります)".into())
    }
    fn follow_limit(&mut self, e: Env) -> Option<String> {
        self.lot.as_ref().filter(|r| r.found)?;
        let key = |l: &Option<Limit>| l.as_ref().map(|l| (l.industry.clone(), l.pallet));
        let before = key(&self.limit);
        self.check_limit(e);
        if before == key(&self.limit) {
            return None;
        }
        let Some(l) = self.limit.clone() else {
            self.sync_ribbon();
            return Some("パレット限定条件が変わったので、このロットのパレット限定を外しました".into());
        };
        let mut note = format!("パレット限定条件が変わったので、このロットのパレット限定を「{}」にしました", l.pallet_text());
        let now = (self.palette.width, self.palette.length);
        if is_set(&self.palette) && now != l.pallet && now != (l.pallet.1, l.pallet.0) {
            self.forget_pallet("パレット限定が変わった");
            note += "。決めていたパレットは限定に合わないので外しました(選び直してください)";
        }
        self.sync_ribbon();
        Some(note)
    }
    fn drop_boards(&mut self) -> bool {
        let had = !(self.lower.is_empty() && self.upper.is_empty());
        if had {
            self.clear_boards();
        }
        had
    }

    // -------------------------------------------------------------- パレットと製品
    pub fn apply_pallet(&mut self, width: &str, length: &str) -> Result<String, pallets::Refusal> {
        self.tagged("パレット", |s| {
            let (message, palette) = pallets::apply_palette(width, length).inspect_err(|r| s.ulog.log(format!("[パレット確定] 断りました: {}", r.0)))?;
            let before = is_set(&s.palette).then_some((s.palette.width, s.palette.length));
            let now = (palette.width, palette.length);
            s.palette = palette;
            s.ulog.strong(format!("[パレット確定] {} x {}", now.0, now.1));
            if s.pallet.as_ref().is_some_and(|p| (p.width, p.length) != now) {
                s.pallet = None;
            }
            s.placement = None;
            if product_set(&s.product) && before != Some(now) {
                s.forget_product();
                let n = |v: Option<i64>| v.map_or("None".into(), |v| v.to_string());
                s.ulog.log(format!("  ※パレットが {} x {} から変わったため、製品サイズの確定を解除しました", n(before.map(|b| b.0)), n(before.map(|b| b.1))));
            }
            s.sync_ribbon();
            Ok(message)
        })
    }
    fn forget_product(&mut self) {
        self.product = Product::default();
        self.forget_stack();
    }
    fn forget_stack(&mut self) {
        self.stack_axis = None;
        self.stack_note.clear();
    }
    fn clear_sizes(&mut self) {
        self.palette = Palette::default();
        self.forget_product();
        self.list_mode = LIST_ALL;
        self.direct = Default::default();
        self.live_product = Default::default();
        self.live_pallet = Default::default();
        self.pallet = None;
        self.lid = None;
        self.placement = None;
        self.sync_ribbon();
    }
    pub fn forget_pallet(&mut self, why: &str) {
        if is_set(&self.palette) || self.pallet.is_some() || self.lid.is_some() {
            self.ulog.log(format!("[パレット] {why}ので、決めたパレット・蓋を外しました"));
        }
        self.palette = Palette::default();
        self.forget_product();
        self.pallet = None;
        self.lid = None;
        self.placement = None;
        self.sync_ribbon();
    }
    fn clear_special(&mut self, e: Env) -> Vec<&'static str> {
        let mut cleared = vec![];
        if self.limit.take().is_some() {
            cleared.push("1P1185");
        }
        if self.protec.on || self.force_protec {
            self.force_protec = false;
            let types = self.board_types(e);
            self.check_protec(e, "", [0.0; 3], &types);
            cleared.push("プロテック");
        }
        if self.bare || self.force_bare {
            self.force_bare = false;
            let v = self.apply_bare(e, "", (0, 0));
            self.reset_qty(v);
            cleared.push(SPEC_1P0113);
        }
        if !cleared.is_empty() {
            let text = cleared.join("・");
            log::info(NAME, &format!("やり直す: 特殊モードを外しました: {text}"));
            self.ulog.strong(format!("[やり直す] 特殊モードを外しました: {text}(ロットを展開し直すと、包装仕様NOから判定し直します)"));
        }
        self.sync_ribbon();
        cleared
    }
    /// やり直す(ロットごと外す)
    pub fn start_over(&mut self, e: Env) -> Vec<&'static str> {
        let mut cleared = self.clear_special(e);
        if self.is_ex {
            cleared.push("EX");
        }
        if self.shared() {
            cleared.push("上下共用");
        }
        self.clear_for_new_lot();
        self.lot = None;
        self.lot_no.clear();
        self.thickness = None;
        self.is_ex = false;
        self.hosozai.clear();
        self.ex_only = false;
        log::info(NAME, &format!("やり直す: ロットの選択ごと外しました({})", or(&cleared.join("・"), "モードなし")));
        self.sync_ribbon();
        cleared
    }
    pub fn pick_row(&mut self, e: Env, size: (i64, i64), symbol: &str, id: Option<i64>) -> Op {
        let Some(row) = pallets::find(e.conn, size.0, size.1, symbol, id, &self.hosozai, self.is_ex) else { return not_listed(size, symbol) };
        self.pallet = Some(row);
        self.master_note.clear();
        done("")
    }
    fn find_any(&self, e: Env, size: (i64, i64), symbol: &str, id: Option<i64>) -> Option<Pallet> {
        pallets::find(e.conn, size.0, size.1, symbol, id, &self.hosozai, true)
    }
    fn lid_mode_name(&self) -> &'static str {
        if self.is_ex { "EX" } else { "上下共用" }
    }
    /// 蓋を選べるロットの「パレット決定」は台の行だけ
    pub fn lid_refusal(&self, e: Env, size: (i64, i64), symbol: &str, id: Option<i64>) -> Option<Op> {
        if !self.lid_mode() {
            return None;
        }
        let row = self.find_any(e, size, symbol, id)?;
        if row.is_unit(DAI) {
            return None;
        }
        let hint = if row.is_unit(MAI) { "「蓋選択」で選んでください。" } else { "台の行を選んでください。" };
        Some(no(format!("{}のときの「パレット決定」は単位が台の行だけです(選んだ行は {})。{hint}", self.lid_mode_name(), or(&row.unit, "---")), NOT_LISTED))
    }
    pub fn pick_lid(&mut self, e: Env, size: (i64, i64), symbol: &str, id: Option<i64>) -> Op {
        if !self.lid_mode() {
            return no("蓋選択はEX受注か上下共用モードのときだけ使えます。", NOT_LISTED);
        }
        let Some(row) = self.find_any(e, size, symbol, id) else { return not_listed(size, symbol) };
        if !row.is_unit(MAI) {
            return no(format!("「蓋選択」は単位が枚の行だけです(選んだ行は {})。台の行は「パレット決定」で選んでください。", or(&row.unit, "---")), NOT_LISTED);
        }
        self.master_note.clear();
        self.ulog.strong(format!("[{}] 蓋: {} x {} {} コード {}", self.lid_mode_name(), row.width, row.length, row.symbol, row.code));
        let message = format!("蓋 {}×{}(コード {})にしました。倉庫連携へパレット(台)と2行まとめて渡します。", row.width, row.length, or(&row.code, "---"));
        self.lid = Some(row);
        done(message)
    }
    pub fn drop_lid(&mut self) -> Op {
        if self.lid.take().is_some() {
            self.ulog.log(format!("[{}] 蓋を外しました", self.lid_mode_name()));
        }
        done("蓋を外しました(倉庫連携へはパレットの1行だけを渡します)。")
    }
    /// 2山のとき、選んだ行がどの向きで当たったかを決める。返すのは回して当たったか
    pub fn decide_stack(&mut self, e: Env, size: (i64, i64), symbol: &str, product: (i64, i64)) -> bool {
        self.stack_dir.clear();
        if !(self.two_stack && product.0 > 0 && product.1 > 0) {
            return false;
        }
        let rows = self.with_flags(true, |f| pallets::list_for_product(e.conn, Some(product.0), Some(product.1), f, &mut UserLog::default()));
        let Some(hit) = rows.iter().find(|r| (r.width, r.length) == size && strip(&r.symbol) == strip(symbol)).filter(|r| !r.two_stack.is_empty()) else { return false };
        self.stack_dir = if hit.two_stack == WIDTH2 { "幅" } else { "丈" }.into();
        self.ulog.strong(format!("2山の向き: {}方向（{}{}で当たった行。製品サイズの{}を2倍して扱います）", self.stack_dir, hit.two_stack, if hit.rotated { "・回転" } else { "" }, self.stack_dir));
        hit.rotated
    }
    /// 製品の寸法を決める。返すのは (文, 回したか)
    pub fn apply_product(&mut self, width: &str, length: &str, searched_rotated: bool) -> Result<(String, bool), pallets::Refusal> {
        let pre = searched_rotated && self.two_stack && !self.stack_dir.is_empty();
        let (width, length) = if pre { (length, width) } else { (width, length) };
        let (message, product, fit) = pallets::apply_product(width, length, is_set(&self.palette).then_some(&self.palette), self.two_stack, &self.stack_dir).inspect_err(|r| self.ulog.log(format!("[製品サイズ確定] 断りました: {}", r.0)))?;
        self.product = product;
        self.stack_axis = match self.stack_dir.as_str() {
            _ if !self.two_stack => None,
            "幅" => Some(if fit { Axis::Length } else { Axis::Width }),
            "丈" => Some(if fit { Axis::Width } else { Axis::Length }),
            _ => None,
        };
        let rotated = fit != pre;
        self.product_rotated = rotated;
        let single = match self.stack_axis {
            Some(Axis::Width) => product.width / 2,
            Some(Axis::Length) => product.length / 2,
            None => 0,
        };
        self.stack_note = pallets::stack_note(self.two_stack, &self.stack_dir, single);
        self.ulog.strong(format!("[製品サイズ確定] {} x {}{}{}", product.width, product.length, if rotated { "(製品を回転させました)" } else { "" }, self.stack_note));
        self.placement = None;
        self.sync_ribbon();
        Ok((message, rotated))
    }
    pub fn product_single(&self) -> (i64, i64) {
        let p = self.product;
        match self.stack_axis {
            Some(Axis::Width) => (p.width / 2, p.length),
            Some(Axis::Length) => (p.width, p.length / 2),
            None => (p.width, p.length),
        }
    }
    // -------------------------------------------------------------- 一度に決める(一覧の行 → パレット・製品・下書き)
    /// 送れる形になっていれば、倉庫連携の下書きにしておく
    pub fn prepare_draft(&mut self, e: Env) {
        if self.send_refusal(e).is_none() {
            let orders = self.build_orders();
            self.work.set_orders(orders);
        }
    }
    /// 製品を決める(打った値。空なら、いまのロットの値)。返すのは文に足す分
    pub fn settle_product(&mut self, typed: (String, String), searched_rotated: bool) -> String {
        let (w, l) = self.product_texts(typed);
        if w.is_empty() || l.is_empty() {
            return String::new();
        }
        let Ok((_, rotated)) = self.apply_product(&w, &l, searched_rotated) else { return String::new() };
        self.work.product = self.product_single();
        format!(" / 製品 {}×{} を確定{}{}", self.product.width, self.product.length, if rotated { "(回転)" } else { "" }, self.stack_note)
    }
    pub fn product_texts(&self, typed: (String, String)) -> (String, String) {
        let (w, l) = (strip(&typed.0), strip(&typed.1));
        if !w.is_empty() && !l.is_empty() {
            return (w.into(), l.into());
        }
        let text = |v: i64| if v == 0 { String::new() } else { v.to_string() };
        (text(self.work.product.0), text(self.work.product.1))
    }
    /// 一覧の行で決める。断りは Op のまま返す(`bad_size` は寸法の断り)。2つ目は、製品の寸法も決まったか
    pub fn decide(&mut self, e: Env, size: (i64, i64), symbol: &str, id: Option<i64>, typed: (String, String)) -> (Op, bool) {
        if let Some(r) = self.lid_refusal(e, size, symbol, id) {
            return (r, false);
        }
        let message = match self.apply_pallet(&size.0.to_string(), &size.1.to_string()) {
            Ok(m) => m,
            Err((m, _)) => return (no(m, "bad_size"), false),
        };
        let picked = self.pick_row(e, size, symbol, id);
        if !picked.ok {
            return (picked, false);
        }
        let (w, l) = self.product_texts(typed.clone());
        let rotated = self.decide_stack(e, size, symbol, (crate::web::to_int(&w), crate::web::to_int(&l)));
        let note = self.settle_product(typed, rotated);
        self.prepare_draft(e);
        (done(format!("{message}{note}")), !note.is_empty())
    }
    /// パレットマスタに無い寸法で決める(寸法だけ)
    pub fn decide_size(&mut self, size: (i64, i64)) -> (Op, bool) {
        match self.apply_pallet(&size.0.to_string(), &size.1.to_string()) {
            Err((m, _)) => (no(m, "bad_size"), false),
            Ok(m) => {
                let note = self.settle_product(Default::default(), false);
                (done(format!("{m}{note}")), !note.is_empty())
            }
        }
    }
    /// 製品に合うパレットを自動で選ぶ(検索ボタン)
    pub fn auto_pallet(&mut self, e: Env, product: (&str, &str)) -> pallets::Auto {
        let mut log = std::mem::take(&mut self.ulog);
        let got = self.with_flags(self.two_stack, |f| pallets::auto_select(e.conn, product.0, product.1, f, &mut log));
        self.ulog = log;
        got
    }

    fn sync_ribbon(&mut self) {
        self.work.pallet_label = if is_set(&self.palette) { format!("{}×{}", self.palette.width, self.palette.length) } else { String::new() };
        if product_set(&self.product) {
            self.work.product = self.product_single();
        }
    }

    // -------------------------------------------------------------- 切り替え
    /// 知らない名前なら None
    pub fn toggle(&mut self, e: Env, name: &str) -> Option<bool> {
        let now = match name {
            "stock_aware" => {
                self.stock = if self.stock.is_none() { Some(materials::stock_map(e.conn)) } else { None };
                log::info(NAME, &self.stock.as_ref().map_or("在庫考慮OFF".into(), |m| format!("在庫考慮ON: {}件", m.low.len())));
                self.stock.is_some()
            }
            "show_all" => {
                self.show_all = !self.show_all;
                self.ex_only &= !self.show_all;
                self.show_all
            }
            "ex_only" => {
                self.ex_only = !self.ex_only;
                self.show_all &= !self.ex_only;
                self.ex_only
            }
            "two_stack" => {
                self.two_stack = !self.two_stack;
                self.stack_dir.clear();
                self.ulog.strong(format!("[2山積] {}(2山の向きはパレット検索で決め直します)", on(self.two_stack)));
                self.two_stack
            }
            "fatigue" => {
                let now = !self.work.fatigue;
                self.work.fatigue = now;
                self.ulog.strong(format!("[疲労度優先] {}", on(now)));
                if !(self.lower.is_empty() && self.upper.is_empty()) && self.selected_with_fatigue != now {
                    self.ulog.log(format!("  ※出ているボードは疲労度{}で選んだものです。新しい設定で選ぶには、もう一度ボード選定を押してください", on(self.selected_with_fatigue)));
                }
                now
            }
            _ => return None,
        };
        Some(now)
    }
    fn refresh_stock(&mut self, e: Env) {
        if self.stock.is_some() {
            let map = materials::stock_map(e.conn);
            log::info(NAME, &format!("在庫マップを引き直しました: {}件", map.low.len()));
            self.stock = Some(map);
        }
    }

    // -------------------------------------------------------------- 裸梱包・プロテックの強制
    pub fn set_qty(&mut self, e: Env, qty: i64) -> Op {
        if !(QTY.0..=QTY.1).contains(&qty) {
            return no(format!("数量は{}〜{}で指定してください。", QTY.0, QTY.1), BAD_INPUT);
        }
        self.qty = qty;
        self.follow_bare_draft(e);
        done(format!("数量: ×{qty}"))
    }
    pub fn set_bare_size(&mut self, e: Env, size: (i64, i64)) -> Op {
        let ok = |v: i64| 0 < v && v <= SIZE_1P0113_MAX;
        if !(ok(size.0) && ok(size.1)) {
            return no(format!("幅・丈は 1〜{SIZE_1P0113_MAX} の数で入れてください。"), BAD_INPUT);
        }
        if !self.bare {
            return no("裸梱包(1P0113)のときだけ使えます。", NEEDS_SIZES);
        }
        let (before, old) = (self.materials.clone(), self.work.product);
        self.work.product = size;
        self.reload_materials(e);
        let m = &self.materials;
        let text = [("松板", before.a_value, m.a_value, &before.matsuita, &m.matsuita), ("溝切角材", before.kakuzai_length, m.kakuzai_length, &before.kakuzai, &m.kakuzai)].map(|(name, a, b, x, y)| {
            let code = |h: &special::MaterialHit| if h.is_ok() { or(&h.code, "---").to_string() } else { format!("なし({})", h.info) };
            let len = if a == b || a == 0 { format!("{b}mm") } else { format!("{a}→{b}mm") };
            if code(x) == code(y) { format!("{name} {len}(コード {} のまま)", code(y)) } else { format!("{name} {len}(コード {}→{})", code(x), code(y)) }
        }).join(" / ");
        self.ulog.strong(format!("[1P0113] BOX実績寸法を {}×{} → {}×{} に打ち直しました: {text}", old.0, old.1, size.0, size.1));
        done(format!("寸法 {}×{}: {text}", size.0, size.1))
    }
    fn toggle_bare(&mut self, e: Env) -> Option<i64> {
        self.force_bare = !self.force_bare;
        let spec = if self.force_bare { SPEC_1P0113.to_string() } else { self.spec() };
        self.apply_bare(e, &spec, self.work.product)
    }
    pub fn force_1p0113(&mut self, e: Env) -> Op {
        let v = self.toggle_bare(e);
        self.reset_qty(v);
        self.follow_bare_draft(e);
        done(format!("1P0113強制: {}", on(self.force_bare)))
    }
    pub fn force_protec_mode(&mut self, e: Env) -> Op {
        if self.bare && !self.force_protec {
            return no("裸梱包(1P0113)の最中はプロテック強制を使えません。先に裸梱包を外してください(1P0113 強制で入れたなら、もう一度押すと外れます)。", NEEDS_SIZES);
        }
        let had = !(self.lower.is_empty() && self.upper.is_empty());
        let types = self.board_types(e);
        self.force_protec = !self.force_protec;
        self.ulog.strong(format!("[プロテック強制] {}", on(self.force_protec)));
        let before = self.board_type.clone();
        let (switched, missing) = self.check_protec(e, &self.spec(), self.order_size(), &types);
        self.apply_hosozai(self.hosozai.clone());
        if switched && before != self.board_type {
            log::info(NAME, &format!("プロテック強制のためボード種別を切り替えました: {}", self.board_type));
        }
        if had {
            self.clear_boards();
            self.ulog.log("[プロテック強制] 選定したボードを外しました(選定し直してください)");
        }
        let mut message = format!("プロテック強制: {}", on(self.force_protec));
        if !self.force_protec && self.protec.on {
            message += "(包装仕様NOの条件でプロテックのままです)";
        }
        if missing {
            message += &format!("(ボード種別「{}」がマスタにありません)", self.protec.board_type());
        }
        if had {
            message += "。選定したボードを外しました。選定し直してください";
        }
        done(message)
    }
    pub fn reload_materials(&mut self, e: Env) {
        let v = self.load_materials(e, self.work.product);
        self.reset_qty(v);
        self.follow_bare_draft(e);
    }
    /// 裸梱包の下書きを、いまの数量・寸法に合わせる
    fn follow_bare_draft(&mut self, e: Env) {
        if self.work.orders_restored {
            return;
        }
        if self.bare {
            if self.send_refusal(e).is_none() {
                let orders = self.build_orders();
                self.work.set_orders(orders);
            }
            return;
        }
        let bare = |o: &crate::work::Order| {
            let name = o.get("hinmei").and_then(|v| v.as_str()).unwrap_or("");
            name.starts_with(special::KAKUZAI_SIZE_LABEL) || name.starts_with(special::MATSUITA_SIZE_LABEL)
        };
        if !self.work.orders.is_empty() && self.work.orders.iter().all(bare) {
            self.work.drop_orders();
        }
    }

    // -------------------------------------------------------------- ロット
    /// ロットを当てはめる(違うロットなら、前の作業を捨ててから)
    pub fn apply_lot(&mut self, e: Env, r: &Found, size: (i64, i64)) {
        if r.found && self.lot.as_ref().is_some_and(|now| now.lot.lot_no != r.lot.lot_no) {
            self.clear_for_new_lot();
        }
        self.refresh_stock(e);
        let types = self.board_types(e);
        let (was_protec, was_shared) = (self.protec.on, self.shared());
        self.lot_no = r.lot.lot_no.clone();
        self.lot = Some(r.clone());
        self.thickness = (r.lot.size.0 != 0.0).then_some(r.lot.size.0);
        if self.force_bare {
            self.force_bare = false;
            self.apply_bare(e, &r.odr.spec, size);
        }
        if self.force_protec {
            self.force_protec = false;
            self.ulog.log("[プロテック強制] ロットを切り替えたので解除しました");
        }
        self.is_ex = r.odr.is_ex;
        let qty = self.apply_bare(e, &r.odr.spec, size);
        let (switched, _) = self.check_protec(e, &r.odr.spec, self.order_size(), &types);
        self.check_limit(e);
        let hosozai = self.lookup_hosozai(e);
        self.apply_hosozai(hosozai);
        if switched {
            log::info(NAME, &format!("プロテックのためボード種別を切り替えました: {}", self.board_type));
        }
        if self.protec.on != was_protec && self.drop_boards() {
            self.ulog.log("[プロテック] 判定が変わったので、選定したボード・配置を外しました(選定し直してください)");
        }
        if self.shared() != was_shared && self.drop_boards() {
            self.ulog.log("[上下共用] 変わったので、選定したボード・配置を外しました(選定し直してください)");
        }
        self.ex_only = self.is_ex;
        if !self.lid_mode() {
            self.lid = None;
        }
        self.reset_qty(qty);
    }
    pub fn forget_lot(&mut self) {
        if self.lot.is_some() {
            self.clear_for_new_lot();
            self.lot = None;
            self.lot_no.clear();
        }
    }
    fn clear_for_new_lot(&mut self) {
        log::info(NAME, "ロットが変わったので資材選択の作業を捨てます");
        self.clear_sizes();
        self.stack_dir.clear();
        self.clear_boards();
        self.edits.clear();
        self.angles.clear();
        self.angle_drawn = false;
        self.angle_cut = false;
    }
    /// 入力中の検索は、製品か・パレットか
    pub fn live_search(&self) -> &'static str {
        let any = |t: &[String; 2]| t.iter().any(|s| py_float(strip(s)).is_some_and(|v| v > 0.0));
        if any(&self.live_product) {
            "product"
        } else if any(&self.live_pallet) {
            "pallet"
        } else {
            ""
        }
    }
    pub fn forget_stack_dir(&mut self) {
        self.stack_dir.clear();
    }
    pub fn edits_for(&self, report: &str) -> Edits {
        self.edits.get(report).cloned().unwrap_or_default()
    }
    pub fn set_edits(&mut self, report: &str, edits: Edits) {
        log::info(NAME, &format!("帳票を直しました: {report} {}件", edits.len()));
        self.edits.insert(report.into(), edits);
    }
}

fn not_listed(size: (i64, i64), symbol: &str) -> Op {
    no(format!("{}×{} {symbol} は一覧にありません。", size.0, size.1), NOT_LISTED)
}
