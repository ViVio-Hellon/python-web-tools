//! ボードの選定と配置
use std::convert::Infallible;

use pt_biz::board_select::{self as bs, apply_protec_rules, select_boards};
use pt_biz::boards::{build_fatigue_map, Board, FatMap, LOWER, UPPER};
use pt_biz::locations::{nearest_for_board, BasePoint};
use pt_biz::pallets::{self, BoardRow};
use pt_biz::placement::{auto_place, PlaceFlags, Placed};
use pt_biz::user_log::bridge;
use serde_json::{json, Value as J};

use super::*;

fn label(category: &str) -> Option<&'static str> {
    match category {
        "upper" => Some(UPPER),
        "lower" => Some(LOWER),
        _ => None,
    }
}
pub(super) fn log_placed(ulog: &mut UserLog, placed: &[Placed]) {
    for p in placed {
        ulog.log(format!("  配置: [{}] {} x {} @ ({}, {})", or(&p.category, "?"), p.width, p.length, p.x, p.y));
    }
}

impl Desk {
    pub fn board_types(&mut self, e: Env) -> Vec<String> {
        let types = pallets::board_types(e.conn);
        if !types.contains(&self.board_type) {
            self.board_type = types.first().cloned().unwrap_or_default();
        }
        types
    }
    pub fn candidates(&self, e: Env) -> Vec<BoardRow> {
        pallets::boards(e.conn, &self.board_type, self.stock.as_ref())
    }
    pub(super) fn stock_of(rows: &[BoardRow]) -> Vec<Board> {
        rows.iter().map(|r| Board { width: r.width, length: r.length, low: r.low }).collect()
    }
    pub fn set_board_type(&mut self, e: Env, board_type: &str) -> Op {
        if !self.board_types(e).iter().any(|t| t == board_type) {
            return no(format!("ボード種別 '{board_type}' はマスタにありません。"), NOT_LISTED);
        }
        self.board_type = board_type.into();
        done(format!("ボード種別: {board_type}"))
    }
    pub(super) fn needs_sizes(&self) -> Option<Op> {
        if !is_set(&self.palette) {
            return Some(no("先にパレットサイズを設定してください。", NEEDS_SIZES));
        }
        (!product_set(&self.product)).then(|| no("先に製品サイズを設定してください。", NEEDS_SIZES))
    }

    pub fn auto_select_boards(&mut self, e: Env) -> Op {
        self.tagged("ボード", |s| s.auto_select_in(e))
    }
    fn auto_select_in(&mut self, e: Env) -> Op {
        self.ulog.strong("ボード自動選定を開始します");
        self.ulog.log(format!("  パレット: {} x {} / 製品: {} x {}", self.palette.width, self.palette.length, self.product.width, self.product.length));
        self.ulog.log(format!("  ボード種別: {} / 疲労度={} / 在庫考慮={}", or(&self.board_type, "(未指定)"), on(self.work.fatigue), on(self.stock.is_some())));
        if let Some(r) = self.needs_sizes() {
            self.ulog.strong(format!("  → 中止: {}", r.message));
            return r;
        }
        let available = Self::stock_of(&self.candidates(e));
        if available.is_empty() {
            self.ulog.strong("  → 中止: 候補ボードが0件です");
            return no("候補ボードがありません。ボード種別を確認してください。", NO_CANDIDATES);
        }
        self.ulog.log(format!("  候補ボード: {}件", available.len()));
        let mut notes = vec![];
        let maps = if self.work.fatigue { self.fatigue_maps(e, &available, &mut notes) } else { None };
        let flags = bs::Flags { stock_aware: self.stock.is_some(), is_protec_mode: self.protec.on, is_protec_1p1216: self.protec.is_1p1216, last_hosozai: &self.hosozai };
        let (got, lines) = log::watch(|| select_boards(&available, &self.palette, &self.product, maps.as_ref().map(|(a, b)| (a, b)), &flags));
        bridge(&mut self.ulog, &["packaging_tool.board_selection_algorithm", "packaging_tool.board_selection", "packaging_tool.board_scoring"], &lines);
        if !got.low_sizes.is_empty() {
            if got.avoided_low {
                self.ulog.strong(format!("  在庫考慮: 在庫薄の板 {}種を外して選びました", got.low_sizes.len()));
            } else if !got.low_used.is_empty() {
                self.ulog.strong(format!("  在庫考慮: 在庫薄の板を外すと選べないため、在庫薄も入れて選びました(使った在庫薄: {})", got.low_used.join("・")));
            }
        }
        if let Some(c) = &got.choice {
            if c.compared {
                self.ulog.log(format!("  疲労度の比べ: 通常の選定 {}", c.normal.text()));
                self.ulog.log(format!("               疲労度の選定 {}", c.fatigue.text()));
            }
            self.ulog.strong(format!("  → {}", c.why()));
        }
        self.restored = None;
        self.selected_with_fatigue = maps.is_some();
        self.lower = got.result.lower.clone();
        self.upper = got.result.upper.clone();
        self.picked = Some(got.result);
        self.tiling = None;
        self.placement = None;
        self.log_selected(false);
        let (u, l) = (self.upper.len(), self.lower.len());
        log::info(NAME, &format!("自動選定: 上用{u}種 下用{l}種 (疲労度={} 在庫考慮={})", pt_biz::boards::yes(self.work.fatigue), pt_biz::boards::yes(self.stock.is_some())));
        self.ulog.strong(format!("ボード自動選定 完了: 上用 {u}種 / 下用 {l}種"));
        Op { notes, ..done(format!("ボードを自動選択しました。上用 {u}種類 / 下用 {l}種類")) }
    }
    pub(super) fn log_selected(&mut self, with_tag: bool) {
        for (name, boards) in [(UPPER, &self.upper), (LOWER, &self.lower)] {
            if boards.is_empty() {
                self.ulog.log(format!("  {name}: なし"));
            }
            for b in boards {
                let tag = if with_tag { format!(" [{}]", b.tag) } else { String::new() };
                self.ulog.log(format!("  {name}: {} x {} × {}枚{tag}", b.width, b.length, b.count));
            }
        }
    }
    fn fatigue_maps(&mut self, e: Env, available: &[Board], notes: &mut Vec<String>) -> Option<(FatMap, FatMap)> {
        let plan = e.hub.plan();
        let base: BasePoint = e.hub.base_point(&plan);
        if !base.known {
            notes.push(format!("拠点「{}」が棚の配置図に無いため距離を測れません。通常選定で実行しました(設定画面の「動作」で拠点を選び直してください)。", base.name));
            self.ulog.log(format!("  ※拠点 {} が配置図に無いため、通常選定に切り替えました", base.name));
            return None;
        }
        let make = |target: i64, len: i64, category: &str| {
            let near = |w, l| {
                let skip = self.stock.as_ref().filter(|_| !self.board_type.is_empty()).map_or_else(Default::default, |m| m.out_for(&self.board_type, w, l));
                let n = nearest_for_board(e.conn, &plan, w, l, &base.name, &self.board_type, &skip);
                Ok::<_, Infallible>(n.shelf.is_some().then_some(n.distance))
            };
            build_fatigue_map(available, target, len, category, near).unwrap_or_else(|e| match e {})
        };
        let maps = (make(self.palette.width, self.palette.length, LOWER), make(self.product.width, self.product.length, UPPER));
        self.log_skipped(available);
        self.ulog.log(format!("  疲労度マップ: 拠点 {}{}", base.name, if base.chosen { "" } else { "(未登録のため既定)" }));
        Some(maps)
    }
    fn skip_shelves(&self, width: i64, length: i64) -> Vec<String> {
        match &self.stock {
            Some(m) if !self.board_type.is_empty() => m.out_for(&self.board_type, width, length).into_iter().collect(),
            _ => vec![],
        }
    }
    fn log_skipped(&mut self, available: &[Board]) {
        let (mut seen, mut parts) = (std::collections::HashSet::new(), vec![]);
        for b in available.iter().filter(|b| seen.insert((b.short(), b.long()))) {
            let skip = self.skip_shelves(b.width, b.length);
            if !skip.is_empty() {
                parts.push(format!("{}×{}(棚{})", b.width, b.length, skip.iter().map(|s| s.replace("lblItem", "")).collect::<Vec<_>>().join("・")));
            }
        }
        if !parts.is_empty() {
            self.ulog.log(format!("  在庫考慮: 看板が出ている置き場を外して距離を測ります: {}", parts.join(" / ")));
        }
    }

    pub fn add_board(&mut self, e: Env, category: &str, size: (i64, i64), count: i64) -> Op {
        self.tagged("ボード", |s| {
            let Some(name) = label(category) else { return no(format!("上用/下用のどちらかを指定してください: {category}"), BAD_INPUT) };
            if !s.candidates(e).iter().any(|r| (r.width, r.length) == size) {
                return no(format!("{}×{} は候補一覧にありません。一覧から選んでください。", size.0, size.1), NOT_LISTED);
            }
            let to = if name == UPPER { &mut s.upper } else { &mut s.lower };
            if let Err((m, _)) = pallets::add_board(to, size.0, size.1, count) {
                return no(m, BAD_INPUT);
            }
            s.picked = None;
            s.restored = None;
            s.placement = None;
            s.ulog.log(format!("[手動] {name}に追加: {} x {} × {count}枚", size.0, size.1));
            done(format!("{name}に {}×{} を{count}枚 追加しました", size.0, size.1))
        })
    }
    pub fn remove_board(&mut self, category: &str, index: i64) -> Op {
        self.tagged("ボード", |s| {
            let Some(name) = label(category) else { return no(format!("上用/下用のどちらかを指定してください: {category}"), BAD_INPUT) };
            let from = if name == UPPER { &mut s.upper } else { &mut s.lower };
            if !(0..from.len() as i64).contains(&index) {
                return no("その行はもうありません。表示を取り直してください。", BAD_INPUT);
            }
            let b = from.remove(index as usize);
            s.placement = None;
            s.ulog.log(format!("[手動] {name}から除外: {} x {}", b.width, b.length));
            done(format!("{name}から {}×{} を外しました", b.width, b.length))
        })
    }

    pub fn place_boards(&mut self) -> Op {
        self.tagged("ボード", Desk::place_in)
    }
    fn place_in(&mut self) -> Op {
        self.ulog.strong("ボード配置を開始します");
        if let Some(r) = self.needs_sizes() {
            self.ulog.strong(format!("  → 中止: {}", r.message));
            return r;
        }
        if self.lower.is_empty() && self.upper.is_empty() {
            self.ulog.strong("  → 中止: ボードが選定されていません");
            return no("先にボードを選定してください。", NO_CANDIDATES);
        }
        let narrow = self.narrow();
        let protec = self.protec_plan();
        if self.picked.is_none() && self.restored.is_none() {
            self.ulog.log("  ※手で増減したため、狭幅パレットの前提は引き継ぎません");
        }
        let yes = |v: bool| if v { "はい" } else { "いいえ" };
        self.ulog.log(format!("  狭幅パレット: 下用={} / 上用={}", yes(narrow.0), yes(narrow.1)));
        let flags = PlaceFlags { narrow_lower: narrow.0, narrow_upper: narrow.1, protec: protec.unwrap_or_default(), is_protec_mode: self.protec.on };
        let (plan, lines) = log::watch(|| auto_place(&self.lower, &self.upper, &self.palette, &self.product, &flags));
        bridge(&mut self.ulog, &["packaging_tool.placement_algorithm"], &lines);
        let n = plan.placed.len();
        log::info(NAME, &format!("配置完了: {n}枚"));
        log_placed(&mut self.ulog, &plan.placed);
        let mut notes = vec![];
        for miss in plan.unplaced.iter().map(|m| m.label()) {
            self.ulog.strong(format!("  置けませんでした: {miss}"));
            log::info(NAME, &format!("配置できず: {miss}"));
            notes.push(miss);
        }
        for cut in plan.trimmed.iter().map(|t| t.label()) {
            self.ulog.strong(format!("  はみ出す分を切って置きました: {cut}"));
            log::info(NAME, &format!("切って配置: {cut}"));
            notes.push(format!("切って置きました: {cut}"));
        }
        self.placement = Some(plan);
        self.ulog.strong(format!("ボード配置 完了: {n}枚"));
        self.record_placement(pt_biz::pattern_store::METHOD_NORMAL.into());
        if n == 0 && !notes.is_empty() {
            return Op { notes, ..no("ボードを配置できませんでした。", NOT_FOUND) };
        }
        Op { notes, ..done(format!("ボードを配置しました({n}枚)")) }
    }
    /// プロテックの切り方(決まっていれば、それを。無ければ下用の先頭から決める)
    pub(super) fn protec_plan(&mut self) -> Option<CutPlan> {
        self.fixed_protec().or_else(|| self.protec.on.then(|| apply_protec_rules(&mut self.lower, &self.product, &self.palette)))
    }

    pub fn clear_boards(&mut self) -> Op {
        self.lower.clear();
        self.upper.clear();
        self.picked = None;
        self.restored = None;
        self.tiling = None;
        self.placement = None;
        done("選定したボードをクリアしました")
    }

    /// 棚検索へ渡す物
    pub fn map_items(&self) -> Vec<J> {
        let mut items: Vec<(&str, i64, i64, i64)> = vec![];
        for (category, boards) in [(LOWER, &self.lower), (UPPER, &self.upper)] {
            for b in boards {
                match items.iter_mut().find(|i| (i.0, i.1, i.2) == (category, b.width, b.length)) {
                    Some(i) => i.3 += b.count,
                    None => items.push((category, b.width, b.length, b.count)),
                }
            }
        }
        let boards = items.iter().map(|(c, w, l, n)| json!({"kind": "board", "category": c, "width": w, "length": l, "count": n, "board_type": self.board_type, "skip_shelves": self.skip_shelves(*w, *l)}));
        boards.chain(self.angles.iter().map(|l| json!({"kind": "angle", "width": 0, "length": l, "count": 1}))).collect()
    }
}
