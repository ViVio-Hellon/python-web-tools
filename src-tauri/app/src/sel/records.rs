//! 管理者の確かめ・実績の保存と読み込み・使用実績
use pt_biz::board_usage::{self, Used};
use pt_biz::boards::{LOWER, UPPER};
use pt_biz::pattern_store::{self as store, Cells, Summary};
use pt_biz::patterns::pt_long;
use pt_biz::placement::Placed;
use pt_biz::pynum::Value;
use pt_biz::warehouse::{is_test_lot, refuse_test_lot};
use serde_json::{json, Value as J};

use super::*;

const LIST_LIMIT: i64 = 300;
const REC: &str = "packaging_tool.selection_session.records";

fn cut_text(s: &str, n: usize) -> Value {
    s.chars().take(n).collect::<String>().into()
}
fn rows_of(boards: &[Sel], category: &str) -> Vec<Cells> {
    boards.iter().zip(1i64..).map(|(b, i)| vec![("区分", category.into()), ("行順", i.into()), ("幅", b.width.into()), ("丈", b.length.into()), ("枚数", b.count.into()), ("タグ", cut_text(strip(&b.tag), 20))]).collect()
}

impl Desk {
    pub fn authenticate(&mut self, e: Env, password: &str) -> Op {
        let ok = e.hub.admin_password().verify(password);
        if self.admin != ok {
            e.hub.revs.auth_changed();
        }
        self.admin = ok;
        e.hub.revs.admin.store(ok, std::sync::atomic::Ordering::SeqCst);
        if !ok {
            log::warn(REC, "管理者認証に失敗しました");
            return no("パスワードが正しくありません。", DENIED);
        }
        log::info(REC, "管理者認証に成功しました");
        done("認証しました")
    }
    /// 狭幅パレットとして選んだか(下用・上用)
    pub fn narrow(&self) -> (bool, bool) {
        match (&self.picked, &self.restored) {
            (Some(p), _) => (p.lower_result.state.narrow_pallet, p.upper_result.narrow_pallet),
            (None, Some(f)) => f.narrow,
            _ => (false, false),
        }
    }
    pub(super) fn fixed_protec(&self) -> Option<CutPlan> {
        match (&self.picked, &self.restored) {
            (Some(p), _) => Some(p.lower_result.protec.clone()),
            (None, Some(f)) if f.protec.valid => Some(f.protec.clone()),
            _ => None,
        }
    }
    fn sign(&self) -> String {
        let rows = |b: &[Sel]| b.iter().map(|b| format!("{},{},{},{};", b.width, b.length, b.count, strip(&b.tag))).collect::<String>();
        format!("P:{}x{}|S:{}x{}|L:{}|U:{}", self.palette.width, self.palette.length, self.product.width, self.product.length, rows(&self.lower), rows(&self.upper))
    }
    pub(super) fn record_placement(&mut self, method: String) {
        self.method = method;
        self.placed_sign = self.sign();
    }
    pub fn placed(&self) -> &[Placed] {
        self.placement.as_ref().map_or(&[], |p| &p.placed)
    }
    fn test_lot(&self, what: &str) -> Option<String> {
        self.lot.as_ref().filter(|r| is_test_lot(&r.lot.lot_no)).map(|r| refuse_test_lot(&r.lot.lot_no, what))
    }

    pub fn save_refusal(&self) -> String {
        if !self.admin {
            return "管理者認証が必要です。".into();
        }
        if self.placed().is_empty() {
            return "先に配置を実行してください。".into();
        }
        if let Some(why) = self.test_lot("実績の保存") {
            return why;
        }
        if self.sign() != self.placed_sign {
            return "配置後にパレット・製品サイズまたはボードが変更されています。「ボード配置」または「候補変更」で配置し直してから保存してください。".into();
        }
        String::new()
    }
    fn method(&self) -> &str {
        or(&self.method, store::METHOD_NORMAL)
    }
    pub fn save_confirm(&self) -> J {
        if !self.save_refusal().is_empty() {
            return json!({});
        }
        let body = [format!("パレット: {} × {}", self.palette.width, self.palette.length), format!("製品: {} × {}", self.product.width, self.product.length), format!("配置方式: {}", self.method()),
            format!("ボード: 下用{}行 / 上用{}行(配置{}枚)", self.lower.len(), self.upper.len(), self.placed().len())];
        json!({"title": "この内容で実績を保存します", "body": body.join("\n")})
    }
    pub fn save_pattern(&mut self, e: Env) -> Op {
        let why = self.save_refusal();
        let Some(plan) = self.placement.as_ref().filter(|_| why.is_empty()) else { return no(why, if self.admin { NO_CANDIDATES } else { DENIED }) };
        let (mut cut, len, count) = match (&self.picked, &self.restored) {
            (Some(p), _) => (p.cut_info.clone(), p.length_cut_info.clone(), p.length_cut_count.clone()),
            (None, Some(f)) => (f.cut.clone(), f.length_cut.clone(), f.length_count.clone()),
            _ => Default::default(),
        };
        for (k, v) in &plan.cut_info.0 {
            cut.set_default(k, *v);
        }
        let protec = if !self.protec.on {
            String::new()
        } else if plan.protec.valid {
            store::protec_to_text(&plan.protec)
        } else {
            self.fixed_protec().map_or(String::new(), |p| store::protec_to_text(&p))
        };
        let (narrow, angles) = (self.narrow(), self.angles.iter().map(i64::to_string).collect::<Vec<_>>().join(","));
        let b = |v: bool| Value::Int(v as i64);
        let header: Cells = vec![("パレット幅", self.palette.width.into()), ("パレット丈", self.palette.length.into()), ("製品幅", self.product.width.into()), ("製品丈", self.product.length.into()), ("製品回転", b(self.product_rotated)),
            ("ボード種別", self.board_type.as_str().into()), ("配置方式", self.method().into()), ("狭幅下", b(narrow.0)), ("狭幅上", b(narrow.1)), ("保護材", self.hosozai.as_str().into()), ("アングル", angles.into()),
            ("プロテック確定値", protec.into()), ("LotNo", self.lot_no.as_str().into()), ("拠点", e.hub.settings.get_position("").into())];
        let select = [rows_of(&self.lower, LOWER), rows_of(&self.upper, UPPER)].concat();
        let place: Vec<Cells> = plan.placed.iter().zip(1i64..).map(|(p, i)| vec![("区分", p.category.as_str().into()), ("順番", i.into()), ("板ID", p.id.into()), ("インスタンスID", cut_text(&p.instance_id, 50)), ("座標X", p.x.into()), ("座標Y", p.y.into()),
            ("幅", p.width.into()), ("丈", p.length.into()), ("元幅", p.original_width.into()), ("元丈", p.original_length.into()), ("補填", b(p.is_fill))]).collect();
        let cuts: Vec<Cells> = [(&cut, store::CUT_WIDTH), (&len, store::CUT_LENGTH), (&count, store::CUT_LENGTH_COUNT)].iter().flat_map(|(c, kind)| c.0.iter().map(|(k, v)| vec![("種別", (*kind).into()), ("キー", cut_text(k, 50)), ("値", (*v).into())])).collect();
        let n = place.len();
        let id = match store::save(e.conn, header, [select, place, cuts]) {
            Ok(id) => id,
            Err(m) => return no(format!("保存エラー: {m}"), FAILED),
        };
        self.ulog.strong(format!("[実績保存] ID {id}(配置方式: {} / 配置{n}枚)", or(&self.method, store::METHOD_NORMAL)));
        e.hub.world.push();
        done(format!("実績を保存しました(ID: {id})"))
    }

    fn usage_now(&self) -> String {
        let mut boards: Vec<(i64, i64)> = self.placed().iter().map(|b| (b.width, b.length)).collect();
        if boards.is_empty() {
            return String::new();
        }
        boards.sort();
        let boards: Vec<String> = boards.iter().map(|(w, l)| format!("{w}x{l}")).collect();
        format!("{}|{}|{}x{}|{}x{}|{}", self.lot_no, self.board_type, self.palette.width, self.palette.length, self.product.width, self.product.length, boards.join(";"))
    }
    pub fn usage_refusal(&self) -> String {
        if self.placed().is_empty() { "先にボードを配置してください。".into() } else { self.test_lot("使用実績の記録").unwrap_or_default() }
    }
    pub fn usage_done(&self) -> bool {
        let key = self.usage_now();
        !key.is_empty() && key == self.usage_key
    }
    pub fn record_usage(&mut self, e: Env) -> Op {
        let why = self.usage_refusal();
        if !why.is_empty() {
            return no(why, NO_CANDIDATES);
        }
        if self.usage_done() {
            return done("この配置はもう記録してあります(二重には積みません)。");
        }
        let used = Used { board_type: &self.board_type, product: (self.product.width, self.product.length), palette: (self.palette.width, self.palette.length), lot: &self.lot_no };
        let n = board_usage::record(e.conn, self.placed(), &used);
        self.usage_key = self.usage_now();
        self.ulog.strong(format!("[使用実績] {} {n}枚を記録しました", self.board_type));
        e.hub.world.push();
        done(format!("使用実績に{n}枚を記録しました。"))
    }

    /// いまのパレットの実績(新しい順)と、全部の件数
    pub fn patterns(&self, e: Env) -> (Vec<Summary>, i64) {
        // ほかの端末が保存した実績も出す
        if self.palette.width > 0 && self.palette.length > 0 {
            e.hub.world.refresh_patterns();
        }
        let size = Some((self.palette.width, self.palette.length));
        let rows = store::list(e.conn, size, Some(LIST_LIMIT), None).unwrap_or_default();
        let n = rows.len() as i64;
        let all = if n >= LIST_LIMIT { store::count(e.conn, size).unwrap_or(n) } else { n };
        (rows, all)
    }
    /// 画面で見ていた実績と、いまの中身が違わないか
    fn stale(e: Env, id: i64, seen: Option<&J>) -> Option<Op> {
        let seen = seen.and_then(J::as_object).filter(|s| !s.is_empty())?;
        let Some(now) = store::list(e.conn, None, None, Some(id)).unwrap_or_default().into_iter().next() else {
            return Some(no("その実績はもうありません(ほかの端末で消されたか、番号が振り直されました)。一覧を確かめてください。", NOT_FOUND));
        };
        let t = |k: &str| seen.get(k).map_or(String::new(), pt_biz::pyjson::py_str);
        (t("registered_at") != now.registered_at || t("boards") != now.boards).then(|| no("実績の一覧が新しくなっています(ほかの端末の保存・削除で番号が振り直されました)。一覧を確かめてから、もう一度押してください。", NOT_FOUND))
    }
    pub fn delete_pattern(&mut self, e: Env, id: i64, seen: Option<&J>) -> Op {
        if !self.admin {
            return no("管理者認証が必要です。", DENIED);
        }
        if let Some(r) = Self::stale(e, id, seen) {
            return r;
        }
        match store::delete(e.conn, id) {
            Err(m) => return no(format!("削除エラー: {m}"), FAILED),
            Ok(false) => return no("その実績は見つかりませんでした。", NOT_FOUND),
            Ok(true) => {}
        }
        log::info(REC, &format!("実績を削除しました: ID {id}"));
        self.ulog.strong(format!("[実績] ID {id} を削除しました"));
        e.hub.world.push();
        done(format!("実績 ID {id} を削除しました"))
    }
    /// 保存したときのまま戻す(計算し直さない)
    pub fn load_pattern(&mut self, e: Env, id: i64, seen: Option<&J>) -> Op {
        if let Some(r) = Self::stale(e, id, seen) {
            return r;
        }
        let snap = match store::load(e.conn, id) {
            Ok(s) => s,
            Err(m) => {
                let why = if m.contains("見つかりません") { NOT_FOUND } else { FAILED };
                return no(format!("読込エラー: {m}"), why);
            }
        };
        let (n, t) = (|k: &str| pt_long(snap.header.get(k)), |k: &str| store::text(snap.header.get(k)));
        let saved = t("ボード種別");
        if !saved.is_empty() && saved != self.board_type && pallets::board_types(e.conn).contains(&saved) {
            self.board_type = saved;
        }
        self.palette = Palette::new(n("パレット幅"), n("パレット丈"));
        if self.pallet.as_ref().is_some_and(|p| (p.width, p.length) != (self.palette.width, self.palette.length)) {
            self.pallet = None;
        }
        self.product = Product { width: n("製品幅"), length: n("製品丈") };
        self.product_rotated = n("製品回転") != 0;
        self.stack_dir.clear();
        self.forget_stack();
        self.lower.clear();
        self.upper.clear();
        for r in &snap.details[0] {
            let b = Sel::new(pt_long(r.get("幅")), pt_long(r.get("丈")), pt_long(r.get("枚数")), &store::text(r.get("タグ")));
            if store::text(r.get("区分")) == UPPER { &mut self.upper } else { &mut self.lower }.push(b);
        }
        self.angles = t("アングル").split(',').map(|a| pt_long(&a.into())).filter(|a| *a > 0).collect();
        self.angle_drawn = false;
        let mut f = Facts { narrow: (n("狭幅下") != 0, n("狭幅上") != 0), protec: store::protec_from_text(&t("プロテック確定値")), ..Default::default() };
        for r in &snap.details[2] {
            let to = match store::text(r.get("種別")).as_str() {
                store::CUT_WIDTH => &mut f.cut,
                store::CUT_LENGTH => &mut f.length_cut,
                store::CUT_LENGTH_COUNT => &mut f.length_count,
                _ => continue,
            };
            to.set(&store::text(r.get("キー")), pt_long(r.get("値")));
        }
        self.picked = None;
        self.tiling = None;
        let mut plan = Placement { protec: f.protec.clone(), is_protec_mode: self.protec.on, lower_order: self.lower.clone(), upper_order: self.upper.clone(), ..Placement::new(self.palette.clone(), self.product) };
        plan.placed = snap.details[1].iter().map(|r| {
            let n = |k: &str| pt_long(r.get(k));
            Placed { id: n("板ID"), instance_id: store::text(r.get("インスタンスID")), x: n("座標X"), y: n("座標Y"), width: n("幅"), length: n("丈"), original_width: n("元幅"), original_length: n("元丈"), category: store::text(r.get("区分")), is_fill: n("補填") != 0 }
        }).collect();
        let count = plan.placed.len();
        self.restored = Some(f);
        self.placement = Some(plan);
        self.record_placement(or(&t("配置方式"), store::METHOD_NORMAL).into());
        self.sync_ribbon();
        let mut warn = vec![];
        if t("プロテック確定値").is_empty() == self.protec.on {
            warn.push("プロテック指定が現在のロットと異なります".to_string());
        }
        let (was, now) = (t("保護材"), &self.hosozai);
        if !was.is_empty() && !now.is_empty() && was != *now {
            warn.push(format!("保護材が異なります(保存時: {was} / 現在: {now})"));
        }
        self.ulog.strong(format!("[実績読込] ID {id}(配置方式: {} / 配置{count}枚)── 計算し直さずに戻しました", self.method));
        for w in &warn {
            self.ulog.strong(format!("  確認してください: {w}"));
        }
        log::info(REC, &format!("実績を読み込みました: ID {id} 方式={} 配置={count}枚", self.method));
        e.hub.world.push();
        Op { notes: warn.iter().map(|w| format!("確認してください: {w}")).collect(), ..done(format!("実績を読み込みました(配置方式: {})", self.method)) }
    }
}
