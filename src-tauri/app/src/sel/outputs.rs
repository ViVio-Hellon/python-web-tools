//! 出す物(Lot 印刷・切断依頼・配置図)と、倉庫へ渡す下書き(元: `presenters/outputs.py`)
use pt_biz::access::{can_order, load_rules};
use pt_biz::boards::{LOWER, UPPER};
use pt_biz::lots::{dimension_text, filter_symbol, hinmei, packages_by_order, thickness_text, total_packages};
use pt_biz::reports::{self, CutInfo, CutRequest, LabelData, Report};
use pt_biz::warehouse::{is_test_lot, refuse_test_lot};
use serde_json::{json, Value as J};

use super::*;
use crate::work::Order;

pub const LABEL: &str = "label";
pub const CUT: &str = "cut-request";
pub const PLAN: &str = "plan";
const NO_CODE: &str = "---";
const NEEDS_LOT: &str = "先にロット検索でロットを確定してください。";
const LID_NOTICE: &str = "パレット(台)と蓋(枚)を2行まとめて送ります(1行目が台、2行目が枚)。蓋の発注数は入れていないので、「次へ」で2行目に移って入れてください。";
const LID_ONLY_NOTICE: &str = "蓋(枚)だけを送ります(パレットは選んでいません)。蓋の発注数は入れていないので入れてください。パレットも送るときは、資材選択で台の行を「パレット決定」してから倉庫送信してください。";
const EX_WITH_PALLET_NOTICE: &str = "EXオーダーですが、パレットを選んだので品名・発注コード・発注数を通常どおり送ります(EXの合図だけを送るときは、パレットを選ばずに倉庫送信してください)。";
const NO_LOT_NOTICE: &str = "ロット検索をしていないので、品名・発注コード・単位だけを入れました。LotNo・発注数などの必須の欄は打ち込んでください(この下書きはどの欄も打ち直せます)。";

/// 送る受注番号の選び方
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub picked: String,
    pub by_user: bool,
    pub reason: String,
    /// 受注番号・納入先・梱包数
    pub orders: Vec<(String, String, Option<i64>)>,
}
impl Choice {
    pub fn to_json(&self) -> J {
        let orders: Vec<J> = self.orders.iter().map(|(no, to, n)| json!({"order_no": no, "delivery": to, "packages": n, "picked": *no == self.picked})).collect();
        json!({"picked": self.picked, "picked_by_user": self.by_user, "reason": self.reason, "orders": orders})
    }
    fn nos(&self) -> Vec<&str> {
        self.orders.iter().map(|o| o.0.as_str()).collect()
    }
    /// 送る受注番号(選んだ物が先)と、全部
    pub fn fields(&self, included: Option<&[String]>) -> (Vec<String>, String) {
        let every = self.nos();
        let inside = |o: &str| match included {
            Some(list) => list.iter().any(|i| i == o),
            None => !self.by_user || o == self.picked,
        };
        let keep = std::iter::once(self.picked.as_str()).chain(every.iter().copied().filter(|o| *o != self.picked && inside(o))).map(str::to_string).collect();
        (keep, every.join("・"))
    }
    pub fn packages(&self, included: &[String]) -> Option<i64> {
        included.iter().map(|i| self.orders.iter().find(|o| o.0 == *i).and_then(|o| o.2)).sum()
    }
    fn delivery(&self) -> &str {
        self.orders.iter().find(|o| o.0 == self.picked).map_or("", |o| &o.1)
    }
}

fn set(o: &mut Order, cells: impl IntoIterator<Item = (&'static str, J)>) {
    o.extend(cells.into_iter().map(|(k, v)| (k.to_string(), v)));
}
fn code(p: &Pallet) -> &str {
    strip(&p.code)
}
fn name_of(p: &Pallet) -> String {
    hinmei(&p.industry, &p.symbol, p.width, p.length)
}

impl Desk {
    fn has_lot(&self) -> Option<Op> {
        self.lot.is_none().then(|| no(NEEDS_LOT, "needs_lot"))
    }
    fn refuse_test(&self, what: &str) -> Option<Op> {
        self.lot.as_ref().filter(|r| is_test_lot(&r.lot.lot_no)).map(|r| no(refuse_test_lot(&r.lot.lot_no, what), "needs_lot"))
    }
    pub fn label_refusal(&self) -> Option<Op> {
        self.has_lot()
    }
    pub fn cut_refusal(&self) -> Option<Op> {
        self.has_lot().or_else(|| self.refuse_test("切断依頼")).or_else(|| {
            if self.lower.is_empty() && self.upper.is_empty() {
                return Some(no("先にボードを選定してください。", NO_CANDIDATES));
            }
            (!self.protec.on && self.placed().is_empty()).then(|| no("先に配置を実行してください。", NO_CANDIDATES))
        })
    }
    pub fn plan_refusal(&self) -> Option<Op> {
        self.has_lot().or_else(|| self.placed().is_empty().then(|| no("先にボードを配置してください。", NO_CANDIDATES)))
    }
    fn cut_targets(&self) -> [(i64, Vec<String>); 2] {
        [reports::cut_targets(&self.upper, self.placed(), UPPER, self.product.width, self.product.length), reports::cut_targets(&self.lower, self.placed(), LOWER, self.palette.width, self.palette.length)]
    }
    /// 丈カットをするか聞く中身(聞かなくてよければ空)
    pub fn cut_question(&mut self) -> J {
        let ask = if self.protec.on {
            self.protec_plan().is_some_and(|p| p.valid && !p.need_length_cut && p.len_cut_optional)
        } else {
            !self.placed().is_empty() && self.cut_targets().iter().map(|t| t.0).sum::<i64>() != 0
        };
        if !ask {
            return json!({});
        }
        let choice = |k: &str, l: &str, n: &str| json!({"key": k, "label": l, "note": n});
        json!({"title": "丈カットを行いますか？", "body": "丈方向の合計はパレット内に収まっています。", "choices": [choice("yes", "丈カットあり", "幅カットと幅＋丈カットを分けて出力"), choice("no", "丈カットなし", "丈カット分を幅カットにまとめて出力"), choice("cancel", "キャンセル", "出力しない")]})
    }

    // -------------------------------------------------------------- 倉庫送信
    pub fn send_refusal(&self, e: Env) -> Option<Op> {
        let rules = load_rules(e.conn, false, &[0.2, 0.6, 1.2]).unwrap_or_default();
        if !can_order(&rules, &e.hub.who) {
            return Some(no(format!("倉庫送信は作業長の端末だけです。{} を作業長にするには、アクセス権限のこの端末の行の「権限」に「作業長」(または Administrator)と書きます。", e.hub.who.label()), "not_orderer"));
        }
        if self.lot.is_none() {
            if self.no_lot_draft() {
                return None;
            }
            return Some(no(if self.bare { NEEDS_LOT } else { "先にロット検索でロットを確定してください(ロット検索なしで送るときは、パレットを一覧から選んでください)。" }, "needs_lot"));
        }
        if let Some(r) = self.refuse_test("倉庫送信") {
            return Some(r);
        }
        if self.is_ex || self.lid_only() {
            return None;
        }
        if self.bare {
            let m = &self.materials;
            if !(m.kakuzai.is_ok() && m.matsuita.is_ok()) {
                return Some(no("角材・松板をマスタから引けていません。製品サイズを設定してから送信してください。", NEEDS_SIZES));
            }
            let missing: Vec<&str> = [(&m.kakuzai, special::KAKUZAI_SIZE_LABEL), (&m.matsuita, special::MATSUITA_SIZE_LABEL)].iter().filter(|(h, _)| ["", NO_CODE].contains(&strip(&h.code))).map(|(_, l)| *l).collect();
            return (!missing.is_empty()).then(|| no(format!("資材マスタに該当がない資材があるため、倉庫に送信できません({} の発注コードがありません)。資材マスタ(松板角材)の丈の範囲とコードを確認してください。", missing.join("・")), NEEDS_SIZES));
        }
        if !is_set(&self.palette) {
            return Some(no("パレットを設定してください。", NEEDS_SIZES));
        }
        self.pallet.as_ref().is_none_or(|p| p.code.is_empty()).then(|| no("パレット一覧から該当行を選んでください。発注コードと単位は一覧の行から取ります。", NEEDS_SIZES))
    }
    fn pallet_chosen(&self) -> Option<&Pallet> {
        self.pallet.as_ref().filter(|p| is_set(&self.palette) && !code(p).is_empty())
    }
    fn no_lot_draft(&self) -> bool {
        self.lot.is_none() && !self.bare && self.pallet_chosen().is_some()
    }
    pub fn ex_pallet_chosen(&self) -> bool {
        !self.bare && self.pallet_chosen().is_some()
    }
    /// 蓋だけを送る形か
    pub fn lid_only(&self) -> bool {
        self.lot.is_some() && self.lid_mode() && self.lid.as_ref().is_some_and(|l| !code(l).is_empty()) && self.pallet_chosen().is_none()
    }

    pub fn order_choice(&self) -> Option<Choice> {
        let r = self.lot.as_ref().filter(|r| r.found)?;
        let orders = r.order_nos();
        let first = orders.first()?;
        let by_user = orders.contains(&self.work.picked_order);
        let picked = if by_user { &self.work.picked_order } else if orders.contains(&r.odr.order_no) { &r.odr.order_no } else { first }.clone();
        let counts = packages_by_order(r);
        let n = |o: &str| counts.as_ref().ok().and_then(|c| c.get(o)).copied();
        let rows = orders.iter().map(|o| (o.clone(), strip(r.odr.deliveries.get(o).map_or("", |d| d)).to_string(), n(o))).collect();
        Some(Choice { picked, by_user, reason: counts.as_ref().err().map_or("", |m| m).into(), orders: rows })
    }

    pub fn build_orders(&self) -> Vec<Order> {
        let Some(r) = &self.lot else { return vec![self.order_no_lot()] };
        if self.lid_only() {
            let lid = self.lid.as_ref().expect("蓋");
            let mut o = Order::new();
            set(&mut o, [("lot_no", json!(r.lot.lot_no)), ("hinmei", json!(name_of(lid))), ("hatchu_code", json!(lid.code)), ("tani", json!(lid.unit)), ("hatchu_suu", json!(""))]);
            o.extend(self.common(r));
            set(&mut o, [("notice", json!(LID_ONLY_NOTICE))]);
            return vec![o];
        }
        if !self.is_ex {
            return self.rows(r);
        }
        if self.ex_pallet_chosen() {
            let mut rows = self.rows(r);
            for o in &mut rows {
                let was = o.get("notice").and_then(J::as_str).unwrap_or("").to_string();
                let text = if was.is_empty() { EX_WITH_PALLET_NOTICE.to_string() } else { format!("{EX_WITH_PALLET_NOTICE} {was}") };
                set(o, [("notice", json!(text))]);
            }
            return rows;
        }
        let mut rows = if self.bare {
            self.bare_rows(r)
        } else if let Some(p) = self.pallet.as_ref().filter(|_| is_set(&self.palette)) {
            vec![self.normal(r, p)]
        } else {
            let mut o = Order::new();
            set(&mut o, [("lot_no", json!(r.lot.lot_no))]);
            o.extend(self.common(r));
            vec![o]
        };
        for o in &mut rows {
            set(o, [("hinmei", json!("EX")), ("hatchu_code", json!("")), ("tani", json!("")), ("hatchu_suu", json!("")), ("is_ex_order", json!(true))]);
        }
        rows
    }
    fn order_no_lot(&self) -> Order {
        let mut o = Order::new();
        let Some(p) = &self.pallet else { return o };
        let (w, l) = (self.palette.width, self.palette.length);
        set(&mut o, [("lot_no", json!("")), ("hinmei", json!(hinmei(&p.industry, &p.symbol, w, l))), ("hatchu_code", json!(p.code)), ("tani", json!(p.unit))]);
        set(&mut o, ["hatchu_suu", "zaisitu", "choshitu", "atu", "haba", "take", "nounyusaki", "yoto_code", "juchu_no", "lot_orders"].map(|k| (k, json!(""))));
        set(&mut o, [("pallet_width", json!(w)), ("pallet_length", json!(l)), ("no_lot", json!(true)), ("notice", json!(NO_LOT_NOTICE))]);
        o
    }
    fn rows(&self, r: &Found) -> Vec<Order> {
        if self.bare {
            return self.bare_rows(r);
        }
        let Some(p) = &self.pallet else { return vec![] };
        let mut o = self.normal(r, p);
        let mut notice = self.delivery_notice(r, &o);
        let lid = self.lid.as_ref().filter(|l| self.lid_mode() && !code(l).is_empty() && p.is_unit(DAI) && !code(p).is_empty());
        if lid.is_some() {
            notice = if notice.is_empty() { LID_NOTICE.into() } else { format!("{LID_NOTICE} {notice}") };
        }
        if !notice.is_empty() {
            set(&mut o, [("notice", json!(notice))]);
        }
        let Some(lid) = lid else { return vec![o] };
        let mut second = o.clone();
        set(&mut second, [("hinmei", json!(name_of(lid))), ("hatchu_code", json!(lid.code)), ("tani", json!(lid.unit)), ("hatchu_suu", json!("")), ("pallet_width", json!(lid.width)), ("pallet_length", json!(lid.length)), ("notice", json!(""))]);
        vec![o, second]
    }
    fn delivery_notice(&self, r: &Found, o: &Order) -> String {
        let names = r.delivery_names();
        if names.len() < 2 {
            return String::new();
        }
        let c = self.order_choice();
        let which = if c.as_ref().is_some_and(|c| c.by_user) { "ロット検索で選んだ" } else { "受注情報に出ている" };
        let to = o.get("nounyusaki").and_then(J::as_str).unwrap_or("");
        format!("このロットには納入先の違う引当があります({})。倉庫には 納入先: {}({which}オーダー {}) で送ります。ほかのオーダーを一緒に送るかは下の「一緒に送るオーダー」で選んでください。", names.join("・"), or(to, NO_CODE), c.map_or(String::new(), |c| c.picked))
    }
    fn common(&self, r: &Found) -> Order {
        let (l, c) = (&r.lot, self.order_choice());
        let (keep, every) = c.as_ref().map_or_else(Default::default, |c| c.fields(None));
        let to = c.as_ref().map_or("", |c| c.delivery());
        let mut o = Order::new();
        set(&mut o, [("zaisitu", json!(l.zaishitsu)), ("choshitu", json!(l.choshitsu)), ("atu", json!(thickness_text(l.size.0))), ("haba", json!(dimension_text(l.size.1))), ("take", json!(dimension_text(l.size.2))),
            ("nounyusaki", json!(or(to, &r.odr.delivery))), ("yoto_code", json!(l.yoto_code)), ("juchu_no", json!(keep.join("・"))), ("lot_orders", json!(every))]);
        o
    }
    fn normal(&self, r: &Found, p: &Pallet) -> Order {
        let (w, l) = (self.palette.width, self.palette.length);
        let n = match self.order_choice().filter(|c| c.by_user) {
            Some(c) => c.packages(std::slice::from_ref(&c.picked)).unwrap_or(-1),
            None => total_packages(r).unwrap_or(-1),
        };
        let mut o = Order::new();
        set(&mut o, [("lot_no", json!(r.lot.lot_no)), ("hinmei", json!(hinmei(&p.industry, &p.symbol, w, l))), ("hatchu_code", json!(p.code)), ("tani", json!(p.unit)), ("hatchu_suu", json!(if n > 0 { n.to_string() } else { String::new() }))]);
        o.extend(self.common(r));
        set(&mut o, [("pallet_width", json!(w)), ("pallet_length", json!(l))]);
        o
    }
    fn bare_rows(&self, r: &Found) -> Vec<Order> {
        let m = &self.materials;
        [(&m.kakuzai, special::KAKUZAI_SIZE_LABEL, m.base_kakuzai * self.qty), (&m.matsuita, special::MATSUITA_SIZE_LABEL, m.base_matsuita * self.qty)].into_iter().map(|(hit, label, n)| {
            let info = hit.full_info();
            let mut o = Order::new();
            set(&mut o, [("lot_no", json!(r.lot.lot_no)), ("hinmei", json!(format!("{label} 丈:{}", parse_info(&info, "丈")))), ("hatchu_code", json!(parse_info(&info, "CD"))), ("tani", json!(parse_info(&info, "単位"))), ("hatchu_suu", json!(n.to_string()))]);
            o.extend(self.common(r));
            o
        }).collect()
    }

    // -------------------------------------------------------------- 帳票
    fn package_count(&mut self) -> i64 {
        match self.lot.as_ref().map(total_packages) {
            None => 0,
            Some(Ok(n)) => n,
            Some(Err(why)) => {
                self.ulog.log(format!("梱包数:計算不可({why})"));
                0
            }
        }
    }
    pub fn build_label(&mut self, e: Env) -> Option<Report> {
        if self.bare {
            self.reload_materials(e);
        }
        let packages = self.package_count();
        let r = self.lot.as_ref()?;
        let (l, o) = (&r.lot, &r.odr);
        let (industry, symbol, code, unit) = self.pallet.as_ref().map_or_else(|| (String::new(), String::new(), String::new(), "台".to_string()), |p| (p.industry.clone(), filter_symbol(&p.symbol), p.code.clone(), or(&p.unit, "台").to_string()));
        let unit = if self.shared() && unit == "台" { "組".into() } else { unit };
        let m = &self.materials;
        let size = |v: i64| if is_set(&self.palette) { v.to_string() } else { String::new() };
        Some(reports::label(&LabelData {
            lot_no: l.lot_no.clone(), vc: (o.vc_front.clone(), o.vc_back.clone()), size: l.size, pallet: [size(self.palette.width), size(self.palette.length), industry, symbol], packages, unit, code,
            yoto: [l.yoto_code.clone(), l.yoto_name.clone()], zai: [l.zaishitsu.clone(), l.choshitsu.clone()], order: [thickness_text(l.order.0), dimension_text(l.order.1), dimension_text(l.order.2)],
            delivery: o.delivery.clone(), customer: o.customer.clone(), ship_to: o.ship_to.clone(), delivery_comment: o.delivery_comment.clone(), factory_comment: o.factory_comment.clone(),
            hiki_kind: r.hiki.first().map(|h| h.kind), hiki: r.hiki.iter().map(|h| [h.shown.clone(), h.hiki_no.clone(), h.order_no.clone()]).collect(), bare: self.bare,
            kakuzai: [count_text(special::KAKUZAI, m.base_kakuzai * self.qty, "本"), m.kakuzai_label(), m.kakuzai.cell_text()],
            matsuita: [count_text(special::MATSUITA, m.base_matsuita * self.qty, "枚"), m.matsuita_label(), m.matsuita.cell_text()], edits: self.edits_for(LABEL),
        }))
    }
    pub fn build_cut(&mut self, len_cut: bool) -> Result<Report, Op> {
        let (upper, lower) = if self.protec.on {
            let plan = self.protec_plan().unwrap_or_default();
            (reports::protec_cut(&plan, len_cut), CutInfo::default())
        } else {
            let targets = self.cut_targets();
            for line in targets.iter().flat_map(|t| &t.1) {
                self.ulog.log(line.as_str());
            }
            if targets.iter().map(|t| t.0).sum::<i64>() == 0 {
                self.ulog.log("[切断依頼] カット前提のボードがないため、切断依頼は不要です");
                return Err(no("カット前提のボードがないため、切断依頼は不要です。", NOT_FOUND));
            }
            let mut said = vec![];
            let mut warn = |s: &str| said.push(s.to_string());
            let got = (reports::cut_info(&self.upper, self.placed(), UPPER, self.product.length, len_cut, &mut warn), reports::cut_info(&self.lower, self.placed(), LOWER, self.palette.length, len_cut, &mut warn));
            for line in said {
                self.ulog.log(line);
            }
            got
        };
        if [&upper.width_only, &upper.both, &lower.width_only, &lower.both].iter().all(|s| s.size.is_empty()) {
            return Err(no("カットが必要なボードはありません。(選定結果に幅カット・丈カットの記録がないため依頼は不要です)", NOT_FOUND));
        }
        let packages = self.package_count();
        let l = self.lot.as_ref().map(|r| &r.lot);
        Ok(reports::cut_request(&CutRequest {
            lot_no: l.map_or(String::new(), |l| l.lot_no.clone()), board_type: self.board_type.clone(), size: l.map_or_else(Default::default, |l| l.size), pallet: is_set(&self.palette).then_some((self.palette.width, self.palette.length)),
            packages, protec: self.protec.on, upper, lower, today: chrono::Local::now().format("%Y/%m/%d").to_string(), edits: self.edits_for(CUT),
        }))
    }
    pub fn cut_summary(&self) -> String {
        let mut parts = vec![];
        if !self.board_type.is_empty() {
            parts.push(self.board_type.clone());
        }
        if self.protec.on {
            parts.push("プロテック".into());
        }
        let size = self.lot.as_ref().map_or_else(Default::default, |r| r.lot.size);
        parts.push(format!("製品 {}×{}×{}", g(size.0), g(size.1), g(size.2)));
        if is_set(&self.palette) {
            parts.push(format!("パレット {}×{}", self.palette.width, self.palette.length));
        }
        parts.join(" / ")
    }
}

pub fn count_text(name: &str, n: i64, unit: &str) -> String {
    format!("{name}: {n}{unit}")
}
/// 「CD:1234」のような欄を取り出す
pub fn parse_info(info: &str, key: &str) -> String {
    let lead = format!("{key}:");
    info.replace('\n', " ").split(' ').find_map(|t| strip(t).strip_prefix(&lead).map(|v| strip(v).to_string())).unwrap_or_default()
}
