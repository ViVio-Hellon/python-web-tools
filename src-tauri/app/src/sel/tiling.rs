//! 候補変更(敷き詰め方式で作った3つの案を、押すたびに替える)
use pt_biz::boards::{LOWER, TAG_CUT_PREMISE, UPPER};
use pt_biz::pattern_store::METHOD_TILING;
use pt_biz::placement::Placed;
use pt_biz::render::detect_cut;
use pt_biz::tiling::{self as tl, Cand, AXIS_NAMES};

use super::*;

pub(super) const PROTEC_REFUSAL: &str = "プロテックモードでは「候補変更」は使えません。「ボード選定」「ボード配置」で配置してください。";

type Key = ((i64, i64), (i64, i64), String, bool, bool, Vec<(i64, i64)>);

/// 作った3案(下用・上用)と、いま出している案
pub struct State {
    key: Key,
    lower: [Option<Cand>; 3],
    upper: [Option<Cand>; 3],
    pub axis: Option<usize>,
}
impl State {
    fn sign(&self, i: usize) -> (Option<serde_json::Value>, Option<serde_json::Value>) {
        (self.lower[i].as_ref().map(Cand::signature), self.upper[i].as_ref().map(Cand::signature))
    }
    fn empty(&self, i: usize) -> bool {
        self.lower[i].is_none() && self.upper[i].is_none()
    }
    fn same_as_earlier(&self, i: usize) -> Option<usize> {
        (0..i).find(|&j| !self.empty(j) && self.sign(j) == self.sign(i))
    }
}

fn note(c: &Option<Cand>) -> String {
    c.as_ref().map_or("なし".into(), |c| format!(" {}枚 {}種 カット{}枚 超過{}mm", c.board_count, c.type_count, c.cuts, c.over_w + c.over_l))
}

impl Desk {
    pub fn tiling_axis(&self) -> &'static str {
        self.tiling.as_ref().and_then(|t| t.axis).map_or("", |a| AXIS_NAMES[a])
    }
    fn missing(&self, t: &State, i: usize) -> Vec<&'static str> {
        let mut out = vec![];
        if t.lower[i].is_none() {
            out.push(LOWER);
        }
        if !self.shared() && t.upper[i].is_none() {
            out.push(UPPER);
        }
        out
    }
    /// 次に出す案と、中身が同じで飛ばした案
    fn next_axis(&mut self, t: &State) -> (Option<usize>, Vec<(usize, usize)>) {
        let (start, n) = t.axis.map_or((0, 3), |a| (a + 1, 2));
        let seen: Vec<(usize, Option<usize>)> = (0..n).map(|i| (start + i) % 3).filter(|&i| !t.empty(i)).map(|i| (i, t.same_as_earlier(i).or(t.axis.filter(|&a| t.sign(a) == t.sign(i))))).collect();
        let usable: Vec<usize> = seen.iter().filter(|(_, same)| same.is_none()).map(|(i, _)| *i).collect();
        let whole = usable.iter().copied().find(|&i| self.missing(t, i).is_empty());
        let chosen = whole.or(usable.first().copied());
        if let (Some(c), None) = (chosen, whole) {
            log::info("packaging_tool.selection_session.tiling", &format!("候補変更: 軸{} は片側だけですが、両方そろう軸がありません", AXIS_NAMES[c]));
        }
        let mut skipped = vec![];
        for (i, same) in seen.into_iter().take_while(|(i, _)| Some(*i) != chosen) {
            if let Some(s) = same {
                self.ulog.log(format!("  候補{} は候補{} と同じ内容のため飛ばしました", AXIS_NAMES[i], AXIS_NAMES[s]));
                skipped.push((i, s));
            }
        }
        (chosen, skipped)
    }
    pub fn change_candidate(&mut self, e: Env) -> Op {
        self.tagged("ボード", |s| s.change_in(e))
    }
    fn change_in(&mut self, e: Env) -> Op {
        if let Some(r) = self.needs_sizes() {
            return r;
        }
        if self.protec.on {
            return no(PROTEC_REFUSAL, NO_CANDIDATES);
        }
        let rows = self.candidates(e);
        if rows.is_empty() {
            return no("候補ボードがありません。ボード種別を確認してください。", NO_CANDIDATES);
        }
        let mut sizes: Vec<(i64, i64)> = rows.iter().map(|r| (r.width, r.length)).collect();
        sizes.sort();
        let key: Key = ((self.palette.width, self.palette.length), (self.product.width, self.product.length), self.board_type.clone(), self.stock.is_some(), self.shared(), sizes);
        let mut t = match self.tiling.take() {
            Some(t) if t.key == key => t,
            old => {
                if old.is_some() {
                    self.ulog.log("[候補変更] 前提が変わったので候補を作り直します");
                }
                self.build_tiling(&Self::stock_of(&rows), key)
            }
        };
        let (axis, skipped) = self.next_axis(&t);
        let before = t.axis;
        if axis.is_some() {
            t.axis = axis;
        }
        let out = match (axis, before) {
            (Some(i), _) => self.apply_tiling(&t, i, &skipped),
            (None, Some(now)) => {
                let name = AXIS_NAMES[now];
                self.ulog.strong(format!("[候補変更] ほかの軸は候補{name} と同じ内容でした"));
                no(format!("ほかに別の候補はありません。A/B/C とも候補{name} と同じ内容になりました。"), NOT_FOUND)
            }
            (None, None) => {
                self.ulog.strong("[候補変更] 別候補が見つかりませんでした");
                no("別候補が見つかりませんでした。", NOT_FOUND)
            }
        };
        self.tiling = Some(t);
        out
    }
    fn build_tiling(&mut self, available: &[pt_biz::boards::Board], key: Key) -> State {
        let (stock, share) = (tl::build_stock(available), self.shared());
        self.ulog.strong("[候補変更] 敷き詰め方式で候補を作ります");
        self.ulog.log(format!("  パレット: {} x {} / 製品: {} x {} / 在庫: {}種", self.palette.width, self.palette.length, self.product.width, self.product.length, stock.len()));
        let mut solve = |is_upper: bool| {
            let b = tl::bounds(is_upper, share, &self.product, &self.palette);
            let cands = tl::solve(&stock, &b);
            self.ulog.log(format!("  {} 許容幅[{},{}] 許容丈[{},{}] → 候補 {}件", if is_upper { UPPER } else { LOWER }, b.w.0, b.w.1, b.l.0, b.l.1, cands.len()));
            tl::pick_axes(&cands).map(|c| c.cloned())
        };
        let lower = solve(false);
        let upper = if share { lower.clone() } else { solve(true) };
        let t = State { key, lower, upper, axis: None };
        for (i, name) in AXIS_NAMES.iter().enumerate() {
            if t.empty(i) {
                self.ulog.log(format!("  候補{name}: なし"));
                continue;
            }
            let same = t.same_as_earlier(i).map_or(String::new(), |j| format!(" ※候補{} と同じ内容", AXIS_NAMES[j]));
            self.ulog.log(format!("  候補{name}: {LOWER}{} / {UPPER}{}{same}", note(&t.lower[i]), note(&t.upper[i])));
        }
        t
    }
    fn apply_tiling(&mut self, t: &State, i: usize, skipped: &[(usize, usize)]) -> Op {
        let (name, share) = (AXIS_NAMES[i], self.shared());
        let mut plan = Placement::new(self.palette.clone(), self.product);
        if let Some(c) = &t.lower[i] {
            tl::place(&mut plan, c, LOWER);
        }
        if let (Some(c), false) = (&t.upper[i], share) {
            tl::place(&mut plan, c, UPPER);
        }
        if plan.placed.is_empty() {
            self.ulog.strong(format!("[候補変更] 候補{name} は1枚も置けませんでした"));
            return no(format!("候補{name} は配置できませんでした。いまの選定はそのままにしています。"), NOT_FOUND);
        }
        let boards = |c: &Option<Cand>| c.as_ref().map_or(vec![], tl::selected);
        self.lower = boards(&t.lower[i]);
        self.upper = boards(&t.upper[i]);
        self.picked = None;
        self.restored = Some(facts(&self.upper, &self.lower, &plan.placed, self.product.length, self.palette.length));
        let placed = plan.placed.clone();
        self.placement = Some(plan);
        self.record_placement(format!("{METHOD_TILING}{}", ["A", "B", "C"][i]));
        self.ulog.strong(format!("[候補変更] 候補{name} に切り替えました"));
        self.log_selected(true);
        super::boards::log_placed(&mut self.ulog, &placed);
        log::info("packaging_tool.selection_session.tiling", &format!("候補変更: 軸={name} 上用{}種 下用{}種 配置{}枚", self.upper.len(), self.lower.len(), placed.len()));
        let mut notes: Vec<String> = skipped.iter().map(|(a, b)| format!("候補{} は候補{} と同じ内容だったので飛ばしました。", AXIS_NAMES[*a], AXIS_NAMES[*b])).collect();
        let missing = self.missing(t, i);
        if !missing.is_empty() {
            let text = format!("{}は敷き詰めで置ける組み合わせがどの候補にもありませんでした(その分は空になります)。", missing.join("・"));
            self.ulog.log(format!("  ※{text}"));
            notes.push(text);
        }
        Op { notes, ..done(format!("候補{name} に切り替えました。上用 {}種類 / 下用 {}種類", self.upper.len(), self.lower.len())) }
    }
}

/// 敷き詰めの配置から、切った記録を起こす(切断依頼書に使う)
fn facts(upper: &[Sel], lower: &[Sel], placed: &[Placed], product_l: i64, palette_l: i64) -> Facts {
    let mut f = Facts::default();
    for (category, boards, base, prefix) in [(UPPER, upper, product_l, "U_"), (LOWER, lower, palette_l, "L_")] {
        let sku = |w: i64, l: i64| (w.min(l), w.max(l));
        let cut: HashMap<_, _> = boards.iter().filter(|b| strip(&b.tag) == TAG_CUT_PREMISE).map(|b| (sku(b.width, b.length), format!("{}x{}", b.width, b.length))).collect();
        for p in placed.iter().filter(|p| p.category == category && !p.is_fill) {
            let Some(key) = cut.get(&sku(p.original_width, p.original_length)) else { continue };
            let c = detect_cut(p.original_width, p.original_length, p.width, p.length);
            if c.width != 0 {
                f.cut.set(key, p.length);
            }
            if p.x + p.length > base || c.length != 0 {
                let key = format!("{prefix}{key}");
                f.length_cut.set(&key, p.width);
                f.length_count.set(&key, f.length_count.get(&key).unwrap_or(0) + 1);
            }
        }
    }
    f
}
