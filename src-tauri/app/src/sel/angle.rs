//! アングルの選定
use pt_biz::angles::{self, max_pieces};
use pt_biz::locations::angle_map;

use super::*;

impl Desk {
    pub fn draw_angles(&mut self) -> Op {
        if !product_set(&self.product) {
            return no("先に製品サイズを設定してください。", NEEDS_SIZES);
        }
        if self.angles.is_empty() {
            return no("先にアングルを選んでください。", NO_CANDIDATES);
        }
        self.angle_drawn = true;
        done(format!("アングルを配置しました({}本)", self.angles.len()))
    }
    pub fn legs(&self, e: Env) -> i64 {
        match &self.pallet {
            Some(p) if (p.width, p.length) == (self.palette.width, self.palette.length) => p.legs,
            _ => angles::leg_count(e.conn, self.palette.width, self.palette.length),
        }
    }
    pub fn angle_candidates(e: Env) -> Vec<i64> {
        angles::all_lengths(e.conn).into_iter().filter(|l| *l != 0).collect()
    }
    fn angles_changed(&mut self) {
        self.angle_cut = false;
        self.angle_drawn = false;
    }
    pub fn add_angle(&mut self, e: Env, length: i64) -> Op {
        if !Self::angle_candidates(e).contains(&length) {
            return no(format!("アングル丈 {length} は候補一覧にありません。一覧から選んでください。"), NOT_LISTED);
        }
        let limit = max_pieces(self.product.length);
        if self.angles.len() as i64 >= limit {
            return no(format!("アングルは最大{limit}本までです(製品丈 {}mm のとき)。外してから足してください。", self.product.length), BAD_INPUT);
        }
        self.angles.push(length);
        self.angles_changed();
        done(format!("アングル {length} を追加しました"))
    }
    pub fn remove_angle(&mut self, index: i64) -> Op {
        if !(0..self.angles.len() as i64).contains(&index) {
            return no("その行はもうありません。表示を取り直してください。", BAD_INPUT);
        }
        let gone = self.angles.remove(index as usize);
        self.angles_changed();
        done(format!("アングル {gone} を外しました"))
    }
    pub fn auto_select_angles(&mut self, e: Env) -> Op {
        self.ulog.strong("アングル自動選定を開始します");
        if !product_set(&self.product) {
            self.ulog.strong("  → 中止: 製品サイズが未設定です");
            return no("先に製品サイズを設定してください。", NEEDS_SIZES);
        }
        let lengths = Self::angle_candidates(e);
        if lengths.is_empty() {
            self.ulog.strong("  → 中止: アングルデータが0件です");
            return no("アングルデータがありません。", NO_CANDIDATES);
        }
        let product = self.product.length;
        self.ulog.log(format!("  製品丈: {product} / 候補: {}件", lengths.len()));
        let (mut pallet, mut legs) = (0, 0);
        if is_set(&self.palette) {
            (pallet, legs) = (self.palette.length, self.legs(e));
            self.ulog.log(format!("  パレット丈: {pallet} / 脚数: {legs}"));
        } else {
            self.ulog.log("  パレット未設定のため、脚数を考慮せずに選定します");
        }
        let (mut notes, mut map) = (vec![], None);
        if self.work.fatigue {
            let plan = e.hub.plan();
            let base = e.hub.base_point(&plan);
            let why = if base.known {
                map = Some(angle_map(e.conn, &plan, &lengths, &base.name)).filter(|m| !m.is_empty());
                map.is_none().then(|| "[疲労度優先] アングルの棚が引けないため通常の優先順位で選定します".to_string())
            } else {
                Some(format!("[疲労度優先] 拠点「{}」が棚の配置図に無いため通常の優先順位で選定します", base.name))
            };
            if let Some(m) = why {
                self.ulog.log(m.as_str());
                notes.push(m);
            }
        }
        let got = match &map {
            Some(map) => {
                let (got, n, f) = angles::select_lowest_fatigue(product, &lengths, pallet, legs, map);
                self.ulog.log(format!("  疲労度の比べ: 通常の選定 {n:.1}点 / 疲労度の選定 {f:.1}点 → {}", if got.need_cut { "どちらも切るので、点の低いほうを採りました" } else { "切らずに済む選定を採りました(カットは最終手段)" }));
                got
            }
            None => angles::select(product, &lengths, pallet, legs, None),
        };
        self.angle_cut = got.need_cut;
        self.angle_drawn = false;
        self.angles = got.angles.clone();
        let n = got.count();
        if n == 0 {
            self.ulog.strong("  → 適合するアングルがありませんでした");
            return Op { notes, ..no("適合するアングルが見つかりませんでした。", NOT_FOUND) };
        }
        for l in &self.angles {
            self.ulog.log(format!("  アングル: {l}mm"));
        }
        if got.need_cut {
            self.ulog.log("  ※切断が必要です");
        }
        self.ulog.strong(format!("アングル選定完了: {n}本 {} → アングル配置ボタンで描画してください", got.info));
        Op { notes, ..done(format!("アングルを{n}本 選定しました: {}", got.info)) }
    }
}
