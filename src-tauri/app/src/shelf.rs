//! 棚検索の作業の状態と見え方(元: `layout_session.py` `presenters/layout.py`)
use std::collections::BTreeSet;

use pt_biz::angles::{carry_angle, carry_board};
use pt_biz::boards::fat_dist_score;
use pt_biz::floor_plan::{Item, DEFAULT_BASE_POINTS};
use pt_biz::locations::{self as loc, BasePoint, Hit, BASE_PREFIX};
use pt_biz::pyjson::py_str_plain;
use pt_biz::pynum::{format_g, strip};
use pt_biz::settings::base_key;
use pt_biz::sqlite_toolkit::{fetch_all, Retry};
use pt_biz::{log, master_admin as ma, source_db as sdb};
use serde_json::{json, Map, Value as J};
use unicode_normalization::UnicodeNormalization;

use crate::drawing::{Drawing, SHELVES};
use crate::master;
use crate::sel::{done, no, Env, Op, BAD_INPUT, FAILED, NOT_FOUND, NOT_LISTED};
use crate::web::parse_int;

const NAME: &str = "packaging_tool.layout_session";
const BOARDS: &str = "BoardMaster";
const ANGLES: &str = "CornerboardMaster";
pub const NO_HANDOFF: &str = "no_handoff";
pub const NOT_ALLOWED: &str = "not_allowed";
pub const BOARD: &str = "board";

fn label_of(kind: &str) -> &'static str {
    if kind == BOARD { "ボード" } else { "アングル" }
}
#[derive(Default, PartialEq, Clone, Copy)]
enum Showing {
    #[default]
    Nothing,
    Search,
    Selection,
}
pub struct Shelf {
    pub map: Drawing,
    kind: String,
    width: String,
    length: String,
    result: String,
    highlight: BTreeSet<String>,
    showing: Showing,
    items: Vec<J>,
    selected: String,
    /// 最後に見た、置き場の書いてある表の版
    revs: Option<(u64, u64)>,
    /// マスタが変わって図や答えを直したときの一言(1度だけ出す)
    pub note: String,
}

fn base_at(name: &str, x: f64, y: f64) -> Item {
    Item::new(name, x, y, 66.0, 12.0)
}
fn is_default(name: &str) -> Option<&'static str> {
    DEFAULT_BASE_POINTS.into_iter().find(|d| base_key(d) == base_key(name))
}

impl Shelf {
    pub fn open(e: Env) -> Shelf {
        Shelf {
            map: Drawing::open(&SHELVES, e.hub.floor_plan.clone()), kind: BOARD.into(), width: String::new(), length: String::new(), result: String::new(), highlight: BTreeSet::new(),
            showing: Showing::Nothing, items: vec![], selected: String::new(), revs: None, note: String::new(),
        }
    }
    /// 測る原点。**保存してある図**で見る(直している途中の図ではない)
    fn origin(e: Env) -> BasePoint {
        e.hub.base_point(&e.hub.plan())
    }
    fn unfound(&mut self, why: String) -> Op {
        self.result = why.clone();
        no(why, NOT_FOUND)
    }

    // -------------------------------------------------------------- マスタに付いていく
    pub fn follow_master(&mut self, e: Env) {
        let revs = Some((e.hub.revs.table(BOARDS), e.hub.revs.table(ANGLES)));
        if self.revs == revs {
            return;
        }
        self.drop_stale_bases(e);
        if std::mem::replace(&mut self.revs, revs).is_some() && self.redo(e) {
            self.note = "置き場(マスタのデータラベル)が変わったので、最寄りの答えを出し直しました".into();
        }
    }
    fn redo(&mut self, e: Env) -> bool {
        match self.showing {
            Showing::Selection if !self.items.is_empty() => {
                let items = self.items.clone();
                self.show_selection(e, &items);
            }
            Showing::Search if !self.width.is_empty() || !self.length.is_empty() => {
                let (w, l) = (self.width.clone(), self.length.clone());
                self.search(e, &w, &l);
            }
            _ => return false,
        }
        true
    }
    fn drop_stale_bases(&mut self, e: Env) {
        let names: Vec<String> = self.map.plan.base_points.iter().map(|b| b.name.clone()).collect();
        let here = base_key(&e.hub.position());
        let (keep, drop): (Vec<String>, Vec<String>) = loc::stale_bases(e.conn, &names).into_iter().partition(|n| base_key(n) == here);
        if !keep.is_empty() {
            self.note = format!("拠点 {} はマスタで消されましたが、この端末でいま選んでいる拠点なので図に残しています。拠点を切り替えてください", keep.join("・"));
        }
        if drop.is_empty() {
            return;
        }
        self.map.plan.base_points.retain(|b| !drop.contains(&b.name));
        drop.iter().for_each(|n| self.forget(n));
        // 直している途中でなければ、その場で保存する
        self.map.dirty = self.map.dirty || !self.map.write();
        log::info(NAME, &format!("マスタで消された拠点を図から消しました: {}", drop.join("・")));
        self.note = format!("マスタで消された拠点 {} を図から消しました", drop.join("・"));
    }
    fn forget(&mut self, name: &str) {
        self.highlight.remove(name);
        if self.selected == name {
            self.selected.clear();
        }
    }

    // -------------------------------------------------------------- 探す
    pub fn set_base_point(&mut self, e: Env, name: &str) -> Op {
        let on_plan = self.map.plan.base_points.iter().any(|b| b.name == name);
        if !on_plan && !loc::base_point_names(e.conn, &e.hub.plan()).iter().any(|n| n == name) {
            return no(format!("拠点 '{name}' は配置図にもマスタにもありません。"), NOT_LISTED);
        }
        if !e.hub.settings.save("position", json!(name)) {
            return no("設定を保存できませんでした。", FAILED);
        }
        log::info(NAME, &format!("拠点を切り替えました: {name}"));
        self.redo(e);
        done(if on_plan { format!("拠点を {name} にしました") } else { format!("拠点を {name} にしました。まだ図に置いていないので距離を測れません ──「配置編集」で図に出して置いてください") })
    }
    pub fn search(&mut self, e: Env, width: &str, length: &str) -> Op {
        for (label, text) in [("幅", width), ("丈", length)] {
            if !strip(text).is_empty() && parse_int(text).is_none() {
                return no(format!("{label}は数字で入力してください。"), BAD_INPUT);
            }
        }
        let (w, l) = (parse_int(width), parse_int(length));
        if w.is_none() && l.is_none() {
            return no("幅か丈のどちらかを入力してください。", BAD_INPUT);
        }
        (self.width, self.length, self.showing) = (width.into(), length.into(), Showing::Search);
        self.highlight.clear();
        self.result.clear();
        let plan = e.hub.plan();
        let origin = e.hub.base_point(&plan);
        if !origin.known {
            return self.unfound(origin.note());
        }
        let hits = loc::find_by_size(e.conn, &plan, w, l, &origin.name, "");
        if hits.is_empty() {
            let size = match (w, l) {
                (Some(w), Some(l)) => format!("{w}×{l}"),
                (Some(w), None) => format!("幅{w}"),
                (_, l) => format!("丈{}", l.unwrap_or(0)),
            };
            return self.unfound(format!("{size} の資材が見当たりません。寸法を確かめてください(片方だけでも探せます)。"));
        }
        let (found, missing): (Vec<&Hit>, Vec<&Hit>) = hits.iter().partition(|h| h.nearest.shelf.is_some());
        let Some(first) = found.first() else {
            let sorted = |v: BTreeSet<String>| v.into_iter().collect::<Vec<_>>().join(" / ");
            let names = sorted(hits.iter().map(|h| label_of(h.kind).to_string()).collect());
            let sizes = sorted(hits.iter().flat_map(|h| h.sizes.clone()).collect());
            return self.unfound(format!("{names} {sizes} はありますが、配置図のどこに置いてあるかが分かりません。置き場の登録がまだのようです ── 資材課の人に伝えてください(マスタの「データラベル」欄)。"));
        };
        let parts: Vec<String> = found.iter().map(|h| {
            let (n, shelf) = (&h.nearest, h.nearest.shelf.clone().unwrap_or_default());
            let carry = if h.kind == BOARD { carry_board(w.unwrap_or(0), l.unwrap_or(0), 1) } else { carry_angle(l.unwrap_or(0), 1) };
            let text = format!("{} {} → {shelf}(距離{:.0} 疲労度{:.1} 候補{}件)", label_of(h.kind), h.sizes.join(" / "), n.distance, fat_dist_score(n.distance) + carry, n.count);
            self.highlight.insert(shelf);
            text
        }).collect();
        (self.kind, self.selected) = (first.kind.into(), first.nearest.shelf.clone().unwrap_or_default());
        let mut tail = if missing.is_empty() { String::new() } else { format!("  ※{}は置き場が未登録", missing.iter().map(|h| label_of(h.kind)).collect::<Vec<_>>().join(" / ")) };
        if !origin.note().is_empty() {
            tail += &format!("  ※{}", origin.note());
        }
        self.result = format!("最寄り: {}{tail}", parts.join("  "));
        done(self.result.as_str())
    }
    /// 資材選択で選んだ物の置き場をまとめて出す
    pub fn show_selection(&mut self, e: Env, items: &[J]) -> Op {
        self.highlight.clear();
        self.result.clear();
        (self.showing, self.items) = (Showing::Selection, items.to_vec());
        if items.is_empty() {
            return no("選定した資材がありません。先に資材選択でボードを決めてください。", NO_HANDOFF);
        }
        let origin = Self::origin(e);
        if !origin.known {
            return self.unfound(origin.note());
        }
        let (plan, base) = (e.hub.plan(), origin.name.as_str());
        let (mut total, mut found, mut missing, mut skipped) = (0.0, 0, Vec::<String>::new(), Vec::<String>::new());
        for item in items {
            let text = |k: &str, other: &str| item.get(k).map_or(other.to_string(), py_str_plain);
            let board = text("kind", BOARD) == BOARD;
            let (w, l, n) = (parse_int(&text("width", "")), parse_int(&text("length", "")), parse_int(&text("count", "1")).filter(|n| *n != 0).unwrap_or(1));
            let (near, carry, label) = match (board, w, l) {
                (true, Some(w), Some(l)) => {
                    let skip = item["skip_shelves"].as_array().into_iter().flatten().map(py_str_plain).collect();
                    let near = loc::nearest_for_board(e.conn, &plan, w, l, base, item["board_type"].as_str().unwrap_or(""), &skip);
                    if !near.skipped.is_empty() {
                        skipped.push(format!("{w}×{l}(棚{})", near.skipped.iter().map(|s| s.replace("lblItem", "")).collect::<Vec<_>>().join("・")));
                    }
                    (near, carry_board(w, l, n), format!("{w}×{l}"))
                }
                (false, _, Some(l)) => (loc::nearest_for_angle(e.conn, &plan, l, base), carry_angle(l, n), format!("アングル {l}")),
                _ => continue,
            };
            let Some(shelf) = near.shelf else {
                missing.push(label);
                continue;
            };
            if self.highlight.insert(shelf) {
                total += fat_dist_score(near.distance);
            }
            total += carry;
            found += 1;
        }
        if self.highlight.is_empty() {
            return self.unfound("選定した資材が、配置図のどこに置いてあるか分かりません。置き場の登録がまだのようです ── 資材課の人に伝えてください(マスタの「データラベル」欄)。".into());
        }
        self.kind = BOARD.into();
        self.selected.clear();
        let mut note = if missing.is_empty() { String::new() } else { format!("({}件は置き場が未登録: {})", missing.len(), missing.join(", ")) };
        if !skipped.is_empty() {
            note += &format!("  看板が出ている置き場は外しました: {}", skipped.join(", "));
        }
        if !origin.note().is_empty() {
            note += &format!("  ※{}", origin.note());
        }
        self.result = strip(&format!("選定した資材 {found}件 / 置き場 {}か所  合計疲労度={total:.1}  {note}", self.highlight.len())).to_string();
        done(self.result.as_str())
    }
    pub fn select(&mut self, name: &str) -> Op {
        if self.map.plan.item(name).is_none() {
            return self.map.absent(name);
        }
        self.selected = name.into();
        done("")
    }

    // -------------------------------------------------------------- 図を直す
    pub fn set_editing(&mut self, e: Env, on: bool) -> Op {
        self.highlight.clear();
        self.selected.clear();
        let said = self.map.set_editing(on);
        if !said.ok || !on {
            return said;
        }
        let names = loc::unplaced_bases(e.conn, &e.hub.plan());
        if names.is_empty() {
            return said;
        }
        self.map.plan.base_points.extend(names.iter().enumerate().map(|(i, n)| base_at(n, 10.0, 10.0 + i as f64 * 18.0)));
        self.map.dirty = true;
        log::info(NAME, &format!("マスタの拠点を図に出しました: {}", names.join("・")));
        done(format!("配置編集: ON ── マスタで足した拠点 {} を図の左上に出しました。動かして置いてください(編集を終えると保存します)", names.join("・")))
    }
    pub fn add(&mut self, name: &str) -> Result<Op, Op> {
        let said = self.map.add(name)?;
        self.selected = strip(name).into();
        Ok(said)
    }
    /// 拠点を足す。マスタに無ければマスタ(共有)にも書く
    pub fn add_base(&mut self, e: Env, name: &str) -> Result<Op, Op> {
        self.map.require()?;
        let text: String = name.nfkc().collect();
        let text = strip(&text);
        let text = text.strip_prefix(BASE_PREFIX).map_or(text, strip).to_string();
        if text.is_empty() {
            return Err(no("拠点の名前を入力してください(例 大板)。", BAD_INPUT));
        }
        if text.contains([',', '、']) {
            return Err(no("拠点の名前に「,」は使えません(マスタのデータラベルの区切りです)。", BAD_INPUT));
        }
        if let Some(d) = is_default(&text) {
            return Err(no(format!("{d} は既定の拠点です(足さなくても使えます)。"), BAD_INPUT));
        }
        let key = base_key(&text);
        if let Some(b) = self.map.plan.base_points.iter().find(|b| base_key(&b.name) == key) {
            return Err(no(format!("拠点 {} はもう図にあります。", b.name), BAD_INPUT));
        }
        let mut said = "";
        if !loc::master_base_points(e.conn).iter().any(|n| base_key(n) == key) {
            let row = json!({"ボード幅": "0", "ボード丈": "0", "ボードタイプ": BASE_PREFIX, "データラベル": format!("{BASE_PREFIX}{text}")});
            let at = master::places(e, BOARDS, None);
            ma::add_row(e.conn, BOARDS, row.as_object().unwrap_or(&Map::new()), &at).map_err(|r| no(format!("拠点 {text} をマスタに足せませんでした: {}", r.0), refusal(r.1)))?;
            e.hub.world.sync.follow(e.conn, at.path.as_deref(), BOARDS);
            said = "マスタ(BoardMaster)に足し、";
        }
        let (x, y) = (self.map.plan.width / 2.0, self.map.plan.height / 2.0);
        self.map.plan.base_points.push(base_at(&text, x, y));
        self.map.dirty = true;
        log::info(NAME, &format!("拠点を足しました: {text}(マスタ{})", if said.is_empty() { "にあった" } else { "に足した" }));
        Ok(done(format!("拠点 {text} を{said}図の中央に置きました。動かして置いてください(編集を終えると保存します)。ほかの端末には次の取り込みで選択肢に出ます")))
    }
    pub fn remove(&mut self, e: Env, name: &str) -> Result<Op, Op> {
        self.map.require()?;
        let Some(at) = self.map.plan.base_points.iter().position(|b| b.name == name) else {
            let said = self.map.remove(name)?;
            self.forget(name);
            return Ok(said);
        };
        if is_default(name).is_some() {
            return Err(no(format!("{name} は既定の拠点なので消せません(動かすことはできます)。"), BAD_INPUT));
        }
        if base_key(&e.hub.position()) == base_key(name) {
            return Err(no(format!("{name} はこの端末でいま選んでいる拠点なので消せません(消すと距離を測れなくなります)。先に拠点を切り替えてください。"), BAD_INPUT));
        }
        let said = remove_from_master(e, name)?;
        self.map.plan.base_points.remove(at);
        self.map.dirty = true;
        self.forget(name);
        log::info(NAME, &format!("拠点を消しました: {name}({})", if said.is_empty() { "マスタは触らず" } else { &said }));
        Ok(done(format!("拠点 {name} を{said}図から消しました(編集を終えると保存します)。ほかの端末でも、次の取り込みで選択肢と図から消えます")))
    }
    pub fn reset(&mut self) -> Op {
        self.highlight.clear();
        self.selected.clear();
        self.map.reset()
    }

    // -------------------------------------------------------------- 見え方
    pub fn view(&self, e: Env, handoff: usize) -> J {
        let (plan, map) = (&self.map.plan, &self.map);
        let available = fetch_all(e.conn, "SELECT 1 AS n FROM BoardMaster LIMIT 1", &[], "layout.has_data", Retry::default()).is_some_and(|r| !r.is_empty());
        let (base, saved) = (e.hub.position(), e.hub.plan());
        let kinds = if available { loc::label_categories(e.conn) } else { Default::default() };
        let one = |i: &Item, state: &str, category: &str, far: Option<f64>| json!({"name": i.name, "x": i.x, "y": i.y, "w": i.w, "h": i.h, "state": state, "category": category, "distance": far.map(|d| d.round_ties_even() as i64)});
        let shelves: Vec<J> = plan.items.iter().map(|i| {
            let here = kinds.get(&i.name).filter(|k| !k.is_empty());
            let state = if self.highlight.contains(&i.name) { "hit" } else if here.is_some() { "idle" } else { "empty" };
            let category = here.map_or("", |k| if k.len() > 1 { "混在" } else { k.first().map_or("", String::as_str) });
            one(i, state, category, plan.distance(&i.name, &base))
        }).collect();
        let (mut materials, mut said) = (vec![], String::new());
        if !self.selected.is_empty() {
            materials = loc::materials_at(e.conn, &self.selected).iter().map(|m| json!({"category": m.category, "size": match m.width.filter(|w| *w != 0) { Some(w) => format!("{w}×{}", m.length), None => format!("丈 {}", m.length) }})).collect();
            said = if materials.is_empty() { format!("{} に置いてある資材が登録されていません。資材課の人に伝えてください(マスタの「データラベル」欄)。", self.selected) } else { format!("{} の資材 {} 件", self.selected, materials.len()) };
        }
        json!({
            "available": available, "unavailable_message": if available { "" } else { "ボードマスタが未取り込みです。設定画面から取り込んでください。" },
            "view_box": format!("0 0 {} {}", format_g(plan.width, 6), format_g(plan.height, 6)), "width": plan.width, "height": plan.height,
            "background": if plan.background.image.is_empty() { "" } else { "/api/layout/map/background" }, "background_x": plan.background.x, "background_y": plan.background.y, "background_scale": plan.background.scale,
            "shelves": shelves, "bases": plan.base_points.iter().map(|b| one(b, "base", "", None)).collect::<Vec<_>>(), "areas": plan.areas.iter().map(|a| one(a, "area", "", None)).collect::<Vec<_>>(),
            "base_point": base, "base_points": if available { loc::base_point_names(e.conn, &saved) } else { plan.base_points.iter().map(|b| b.name.clone()).collect() },
            "kind": self.kind, "width_text": self.width, "length_text": self.length, "result": self.result, "found": !self.highlight.is_empty(), "handoff": handoff, "selected": self.selected,
            "materials": materials, "materials_note": said, "editing": map.editing, "unplaced": if available { loc::unplaced_labels(e.conn, &saved) } else { vec![] }, "dirty": map.dirty,
        })
    }
}
fn refusal(reason: &str) -> &'static str {
    if reason == NOT_ALLOWED { NOT_ALLOWED } else { FAILED }
}

/// マスタ(共有)のデータラベルから、その拠点の名前だけを消す。ほかに書いてある棚は残す
fn remove_from_master(e: Env, name: &str) -> Result<String, Op> {
    let whole = |why: &str| format!("拠点 {name} をマスタから消せませんでした(図も消していません): {why}");
    let at = master::places(e, BOARDS, None);
    let (path, _) = ma::ready(BOARDS, &at).map_err(|r| no(whole(&r.0), refusal(r.1)))?;
    let q = sdb::quote_identifier;
    let rows = sdb::read_query(path, &format!("SELECT rowid AS k, {} AS v FROM {}", q("データラベル"), q(BOARDS)), &[]).map_err(|m| no(whole(&m), FAILED))?;
    let mut touched = false;
    for row in &rows {
        let all = loc::tokens(row.get("v"));
        let rest: Vec<&String> = all.iter().filter(|t| loc::base_name(t).is_none_or(|n| base_key(&n) != base_key(name))).collect();
        if rest.len() == all.len() {
            continue;
        }
        let (key, cell) = (pt_biz::stock_reserve::j(row.get("k")), |v: J| Map::from_iter([("データラベル".to_string(), v)]));
        let seen = cell(pt_biz::stock_reserve::j(row.get("v")));
        let got = if rest.is_empty() {
            ma::delete_row(BOARDS, &key, Some(&seen), &at)
        } else {
            let left = rest.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(",");
            ma::save_row(e.conn, BOARDS, &key, &cell(json!(left)), Some(&seen), &at)
        };
        got.map_err(|r| no(format!("拠点 {name} をマスタから消せませんでした{}: {}", if touched { "(途中まで消しています)" } else { "(図も消していません)" }, r.0), FAILED))?;
        e.hub.world.sync.follow(e.conn, Some(path), BOARDS);
        touched = true;
    }
    Ok(if touched { format!("マスタ(BoardMaster)の「{BASE_PREFIX}{name}」から消し、") } else { String::new() })
}
