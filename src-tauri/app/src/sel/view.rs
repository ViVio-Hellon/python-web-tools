//! 画面へ返す中身(元: `presenters/selection.py` の `build_view`・`to_dict`)
use pt_biz::board_usage;
use pt_biz::boards::{LOWER, UPPER};
use pt_biz::placement::{Placed, Plan};
use pt_biz::render::{self, ANGLE_VIEW_BOX, VIEW_BOX};
use pt_biz::sqlite_toolkit::{fetch_all, Retry};
use serde_json::{json, Value as J};

use super::outputs::{count_text, CUT, LABEL, PLAN};
use super::tiling::PROTEC_REFUSAL;
use super::*;

const TOLERANCE: i64 = 50;
/// 一覧の見出し(名前・鍵・数か)
pub fn pallet_columns() -> J {
    json!([["幅", "width", true], ["丈", "length", true], ["巾min", "w_min", true], ["巾max", "w_max", true], ["丈min", "l_min", true], ["丈max", "l_max", true], ["業界", "industry", false], ["記号(品種・備考)", "list_label", false], ["単位", "unit", false], ["脚数", "leg_count", true], ["桁数", "keta", true]])
}
pub fn board_columns() -> J {
    json!([["幅", "width", true], ["丈", "length", true], ["在庫", "stock", false]])
}
pub fn selected_columns() -> J {
    json!([["種別", "tag", false], ["幅", "width", true], ["丈", "length", true], ["枚", "count", true]])
}
/// テンプレートだけが使う欄(JSON の答えには出さない)
const TEMPLATE_ONLY: [&str; 5] = ["ex_signal_only", "lid_only", "can_order", "lid_label", "search_tolerance"];

pub fn public(mut v: J) -> J {
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !TEMPLATE_ONLY.contains(&k.as_str()));
    }
    v
}

pub fn has_data(conn: &Connection) -> bool {
    !fetch_all(conn, "SELECT 1 FROM PalletMaster LIMIT 1", &[], "selection.has_data", Retry::default()).unwrap_or_default().is_empty()
}

fn s(v: &J, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}
fn is(v: &J, k: &str) -> bool {
    v[k].as_bool().unwrap_or(false)
}
fn filled(v: &J, k: &str) -> bool {
    v[k].as_str().is_some_and(|t| !t.is_empty())
}

impl Desk {
    /// JSON の答え(ribbon 込み)
    pub fn state(&mut self, e: Env) -> J {
        let mut v = public(self.view(e));
        v["ribbon"] = self.work.ribbon();
        v
    }

    pub fn view(&mut self, e: Env) -> J {
        let available = has_data(e.conn);
        let banner = self.banner();
        let text = |v: i64| v.to_string();
        let (pw, pl) = match (&self.pallet, is_set(&self.palette)) {
            (Some(p), _) => (text(p.width), text(p.length)),
            (None, true) => (text(self.palette.width), text(self.palette.length)),
            _ => Default::default(),
        };
        let work = self.work.product;
        let sized = work.0 != 0 && work.1 != 0;
        let pallet_set = is_set(&self.palette);
        let product_ok = product_set(&self.product);
        let mut v = json!({
            "available": available, "unavailable_message": if available { "" } else { "梱包資材マスタが未取り込みです。設定画面から取り込んでください。" },
            "lot_no": self.lot_no, "lot_caption": self.lot_caption(), "protec_forced": self.force_protec,
            "banner": {"kind": banner.0, "text": banner.1, "visible": !banner.1.is_empty()},
            "list_mode": self.list_mode, "show_all": self.show_all, "ex_only": self.ex_only, "two_stack": self.two_stack, "mode_1p0113": self.bare,
            "ex_only_enabled": self.is_ex, "ex_only_why": if self.is_ex { "" } else { "EX受注のロットを引くと使えます" },
            "pallet_width": pw, "pallet_length": pl,
            "pallet_status": if pallet_set { format!("パレット: {} × {} (設定済)", self.palette.width, self.palette.length) } else { "パレット: 未設定".into() }, "pallet_set": pallet_set,
            "product_width": if sized { text(work.0) } else { String::new() }, "product_length": if sized { text(work.1) } else { String::new() },
            "pallet_find_width": self.live_pallet[0], "pallet_find_length": self.live_pallet[1],
            "product_status": if product_ok { format!("製品: {} × {} (設定済){}", self.product.width, self.product.length, self.stack_note) } else { "製品サイズ: 未設定".into() }, "product_set": product_ok,
            "product_from": if sized && !self.work.lot_no.is_empty() { format!("Lot {} の製造板幅×板丈です(ロット検索の「資材展開」で入りました)", self.work.lot_no) } else { String::new() },
            "can_decide": self.pallet.is_some(), "decide_why": if self.pallet.is_some() { "" } else { "一覧からパレットを選んでください" },
            "can_set_product": pallet_set, "set_product_why": if pallet_set { "" } else { "先にパレットを決めてください(「パレットを選ぶ」で一度に決まります)" },
            "search_tolerance": TOLERANCE,
        });
        let rows = self.list_rows(e);
        v["rows"] = self.rows_json(&rows);
        v["list_note"] = json!(self.list_note(rows.len()));
        let (note, lid_set) = self.lid_note();
        v["lid_note"] = json!(note);
        v["lid_set"] = json!(lid_set);
        v["lid_label"] = json!(self.lid.as_ref().filter(|_| lid_set).map_or(String::new(), |l| format!("{}×{}", l.width, l.length)));
        v["lid_enabled"] = json!(self.lid_mode());
        v["boards"] = self.boards_json(e);
        v["angles"] = self.angles_json(e);
        v["plans"] = self.plans_json(e);
        v["p1"] = self.bare_json();
        v["admin"] = self.admin_json(e);
        v["outputs"] = self.outputs_json(e);
        let lid_only = self.lid_only();
        v["lid_only"] = json!(lid_only);
        v["ex_signal_only"] = json!(self.is_ex && !self.bare && !self.ex_pallet_chosen() && !lid_only);
        v["can_order"] = json!(e.hub.can_order(e.conn));
        v["master_note"] = json!(self.master_note);
        steps(&mut v);
        v
    }

    fn banner(&self) -> (&'static str, String) {
        if self.bare {
            return ("1p0113", format!("【{SPEC_1P0113} 裸梱包モード】角材+松板で組みます"));
        }
        let limit = self.limit.as_ref().map(|l| format!("【{}モード {} 限定表示】", l.spec, l.pallet_text()));
        if self.protec.on {
            return ("protec", format!("【プロテックボードオーダー選択中】{}{}", if self.protec.forced { "(強制)" } else { "" }, limit.unwrap_or_default()));
        }
        if let Some(l) = limit {
            return ("1p1185", l);
        }
        match (self.shared(), self.is_ex) {
            (true, true) => ("shared_ex", "【上下共用・EXオーダー選択中】".into()),
            (true, false) => ("shared", "【上下共用ボードオーダー選択中】".into()),
            (false, true) => ("ex", "【EXオーダー選択中】".into()),
            _ => ("", String::new()),
        }
    }

    // -------------------------------------------------------------- パレットの一覧
    fn list_rows(&mut self, e: Env) -> Vec<Pallet> {
        let flags = Flags { show_all: self.show_all, ex_only: self.ex_only, is_ex_order: self.is_ex, two_stack: self.two_stack, hosozai: &self.hosozai, limit: self.limit.as_ref(), thickness: self.thickness };
        let (w, l) = self.work.product;
        match self.list_mode {
            LIST_PRODUCT if w != 0 && l != 0 => pallets::list_for_product(e.conn, Some(w), Some(l), &flags, &mut self.ulog),
            LIST_LIVE if live(&self.live_product, &self.live_pallet) => pallets::search_direct(e.conn, &self.live_pallet[0], &self.live_pallet[1], &flags),
            LIST_LIVE => pallets::list_by_text(e.conn, &self.live_product[0], &self.live_product[1], &flags, &mut self.ulog),
            LIST_DIRECT => pallets::search_direct(e.conn, &self.direct[0], &self.direct[1], &flags),
            _ => pallets::list(e.conn, &flags),
        }
    }
    fn rows_json(&self, rows: &[Pallet]) -> J {
        let best = self.suggested(rows);
        rows.iter().enumerate().map(|(i, p)| {
            let mut how = String::new();
            if p.exact || p.tolerance != 0 {
                how = format!("   当たり方: {} / {}", if p.rotated { "回転あり" } else { "回転なし" }, if p.exact { "厳密".into() } else { format!("+{}mm", p.tolerance) });
                if !p.two_stack.is_empty() {
                    how += &format!(" / {}", p.two_stack);
                }
            }
            let same = |o: &Option<Pallet>| o.as_ref().is_some_and(|o| o.id == p.id);
            json!({
                "values": [p.width.to_string(), p.length.to_string(), p.w_min.to_string(), p.w_max.to_string(), p.l_min.to_string(), p.l_max.to_string(), p.industry, p.list_label(), p.unit, p.legs.to_string(), p.keta.to_string()],
                "width": p.width, "length": p.length, "symbol": p.symbol, "is_ex": p.symbol.to_uppercase().contains("EX"), "note": format!("単位: {}   コード: {}{how}", or(&p.unit, "---"), or(&p.code, "---")),
                "id": p.id, "picked": same(&self.pallet), "paired": same(&self.lid), "unit": strip(&p.unit), "code": strip(&p.code), "suggested": best == Some(i),
            })
        }).collect()
    }
    fn suggested(&self, rows: &[Pallet]) -> Option<usize> {
        let both = self.list_mode == LIST_LIVE && self.live_product.iter().all(|t| !strip(t).is_empty());
        if !(self.list_mode == LIST_PRODUCT || both) || self.lid_mode() || self.bare || self.pallet.is_some() {
            return None;
        }
        (0..rows.len()).min_by_key(|&i| (rows[i].width * rows[i].length, i))
    }
    fn list_note(&self, n: usize) -> String {
        let near = |t: &[String; 2]| format!("パレット寸法 {}×{} の前後 {TOLERANCE}mm: {n} 件", or(&t[0], "—"), or(&t[1], "—"));
        match self.list_mode {
            LIST_PRODUCT => format!("製品サイズに収まる候補 {n} 件"),
            LIST_LIVE if self.live_search() == "pallet" => near(&self.live_pallet),
            LIST_LIVE => {
                let has = |t: &String| !strip(t).is_empty();
                let unused = if self.live_pallet.iter().any(has) { "(製品サイズが入っているので、パレット 幅・丈では探していません)" } else { "" };
                match (has(&self.live_product[0]), has(&self.live_product[1])) {
                    (true, true) => format!("製品サイズに収まる候補 {n} 件(入力中){unused}"),
                    (true, false) => format!("製品 幅に近いパレット {n} 件(丈も入れると絞り込みます){unused}"),
                    (false, true) => format!("製品 丈に近いパレット {n} 件(幅も入れると絞り込みます){unused}"),
                    _ => format!("{n} 件"),
                }
            }
            LIST_DIRECT => near(&self.direct),
            _ if self.show_all => format!("全 {n} 件(EXまで表示)"),
            _ => format!("{n} 件"),
        }
    }
    fn lid_note(&self) -> (String, bool) {
        if !self.lid_mode() {
            return (String::new(), false);
        }
        let mode = self.lid_mode_name();
        let Some(lid) = &self.lid else {
            return (format!("{mode}: パレットは単位が台の行を「パレット決定」で、蓋も発注するときは単位が枚の行を「蓋選択」で選んでください(蓋は倉庫連携にだけ効きます。ボード選定には関わりません)。"), false);
        };
        let lid = format!("蓋 {}×{}(コード {})", lid.width, lid.length, or(&lid.code, "---"));
        let text = match self.pallet.as_ref().filter(|p| p.is_unit(DAI)) {
            None => format!("{mode}: {lid}を選んであります。パレット(台)を「パレット決定」で決めると、倉庫連携へ2行まとめて渡します(パレットを決めずに送ると、蓋だけの1行です)。"),
            Some(p) => format!("{mode}: パレット {}×{}(コード {})と、{lid}を倉庫連携へ2行まとめて渡します。蓋をやめるとき(台だけを送るとき)は「蓋を外す」を押してください。", p.width, p.length, or(&p.code, "---")),
        };
        (text, true)
    }

    // -------------------------------------------------------------- ボード・アングル
    fn missing_sizes(&self) -> &'static str {
        if !is_set(&self.palette) {
            "先にパレットサイズを適用してください。"
        } else if !product_set(&self.product) {
            "先に製品サイズをセットしてください。"
        } else {
            ""
        }
    }
    fn boards_json(&mut self, e: Env) -> J {
        let types = self.board_types(e);
        let rows = self.candidates(e);
        let (shared, missing, none) = (self.shared(), self.missing_sizes(), rows.is_empty());
        let empty = "候補ボードがありません。ボード種別を確認してください。";
        let select_why = if missing.is_empty() && none { empty } else { missing };
        let chosen = !(self.upper.is_empty() && self.lower.is_empty());
        let place_why = if missing.is_empty() && !chosen { "先にボードを選定してください。" } else { missing };
        let change_why = if !missing.is_empty() || none { select_why } else if self.protec.on { PROTEC_REFUSAL } else { "" };
        let note = if self.board_type.is_empty() { "ボードマスタが未取り込みです".into() } else { format!("{} {} 件{}", self.board_type, rows.len(), if self.stock.is_some() { "(在庫考慮)" } else { "" }) };
        let list = |boards: &[Sel], category: &str| -> J {
            boards.iter().enumerate().map(|(i, b)| json!({"index": i, "values": [b.tag, b.width.to_string(), b.length.to_string(), b.count.to_string()], "width": b.width, "length": b.length, "count": b.count, "tag": b.tag,
                "key": render::board_key(category, b.width, b.length), "tag_kind": match b.tag.as_str() { "" => "", "主" => "main", _ => "fill" }})).collect()
        };
        json!({
            "board_types": types, "board_type": self.board_type, "candidate_note": note,
            "candidates": rows.iter().map(|r| json!({"values": [r.width.to_string(), r.length.to_string(), if r.low { "▲薄" } else { "" }], "width": r.width, "length": r.length, "stock_low": r.low})).collect::<J>(),
            "upper": list(&self.upper, UPPER), "lower": list(&self.lower, LOWER), "upper_title": "【上用ボード】※製品幅以下", "lower_title": if shared { "【上下共用ボード】" } else { "【下用ボード】" }, "show_upper": !shared,
            "summary": self.summary(), "fatigue": self.work.fatigue, "stock_aware": self.stock.is_some(), "base_point": e.hub.settings.get_position_label(),
            "can_select": select_why.is_empty(), "select_why": select_why, "can_place": place_why.is_empty(), "place_why": place_why, "can_change": change_why.is_empty(), "change_why": change_why, "change_axis": self.tiling_axis(),
        })
    }
    fn summary(&self) -> String {
        if self.upper.is_empty() && self.lower.is_empty() {
            return "まだ選定していません".into();
        }
        let of = |b: &[Sel]| {
            if b.is_empty() {
                return "なし".to_string();
            }
            let sizes: Vec<String> = b.iter().map(|b| format!("{}×{}×{}", b.width, b.length, b.count)).collect();
            format!("{}種 {}枚({})", b.len(), b.iter().map(|b| b.count).sum::<i64>(), sizes.join(", "))
        };
        format!("上用 {} / 下用 {}", of(&self.upper), of(&self.lower))
    }
    fn angles_json(&self, e: Env) -> J {
        let show = self.show_angle();
        let mut v = json!({"show": show, "hosozai_label": if show || self.hosozai.is_empty() { String::new() } else { format!("使用保護材: {}", self.hosozai) }, "candidates": [], "selected": self.angles, "need_cut": self.angle_cut,
            "can_auto": false, "auto_why": "", "can_draw": false, "draw_why": "", "why": []});
        if !show {
            return v;
        }
        let list = Self::angle_candidates(e);
        let size = if product_set(&self.product) { "" } else { "先に製品サイズをセットしてください。" };
        let auto = if size.is_empty() && list.is_empty() { "アングルデータがありません。" } else { size };
        let draw = if size.is_empty() && self.angles.is_empty() { "先にアングルを選んでください。" } else { size };
        v["candidates"] = json!(list);
        v["auto_why"] = json!(auto);
        v["can_auto"] = json!(auto.is_empty());
        v["draw_why"] = json!(draw);
        v["can_draw"] = json!(draw.is_empty());
        v["why"] = json!(lots::distinct([auto, draw].iter().map(|s| s.to_string())));
        v
    }

    // -------------------------------------------------------------- 図
    fn plans_json(&self, e: Env) -> J {
        let shared = self.shared();
        let angle = (self.angle_drawn && !self.angles.is_empty() && product_set(&self.product)).then(|| {
            let (len, legs) = if is_set(&self.palette) { (self.palette.length, self.legs(e)) } else { (0, 0) };
            render::angle_plan(&self.angles, self.product.length, len, legs, self.angle_cut)
        });
        let mut v = json!({"placed": false, "status": "未配置", "view_box": VIEW_BOX, "angle_view_box": ANGLE_VIEW_BOX, "upper_title": "【上用ボード配置】", "lower_title": if shared { "【上下共用ボード配置】" } else { "【下用ボード配置】" },
            "angle_title": "【アングル配置】", "show_upper": !shared, "upper": null, "lower": null, "angle": angle, "usage": "", "lines": []});
        let Some(plan) = &self.placement else { return v };
        let (narrow, placed) = (self.narrow(), &plan.placed);
        v["placed"] = json!(true);
        v["lower"] = render::board_plan(placed, LOWER, self.palette.width, self.palette.length, narrow.0);
        if !shared {
            v["upper"] = render::board_plan(placed, UPPER, self.product.width, self.product.length, narrow.1);
        }
        v["status"] = json!(place_status(plan));
        let (usage, lines) = self.info_lines(placed, shared);
        v["usage"] = json!(usage);
        v["lines"] = lines;
        v
    }
    fn info_lines(&self, placed: &[Placed], shared: bool) -> (String, J) {
        let (p, q) = (&self.palette, &self.product);
        let line = |label: &str, category: &str, base: (i64, i64)| {
            let cut = render::cut_summary(placed, category, base.0, base.1);
            let lack = render::coverage_deficit(placed, category, q.width, q.length);
            json!({"label": label, "text": format!("{cut}  ／  {lack}"), "kind": render::status_kind(&cut, &lack)})
        };
        let used = |c: &str| render::usage_ratio(placed, c, p.width, p.length);
        let over = render::overhang_ratio(placed, LOWER, p.width, p.length);
        let lower = line(if shared { "上下共用" } else { LOWER }, LOWER, (p.width, p.length));
        if shared {
            return (format!("使用率: {:.1}%\u{3000}はみ出し: {over:.1}%", used(LOWER)), json!([lower]));
        }
        (format!("下用: {:.1}%\u{3000}上用: {:.1}%\u{3000}下はみ出し: {over:.1}%", used(LOWER), used(UPPER)), json!([line(UPPER, UPPER, (q.width, q.length)), lower]))
    }

    // -------------------------------------------------------------- 裸梱包・実績・出す
    fn bare_json(&self) -> J {
        let mut v = json!({"on": self.bare, "forced": self.force_bare, "materials": [], "tip": "", "qty": self.qty, "qty_min": QTY.0, "qty_max": QTY.1, "ready": false, "why": "", "width": 0, "length": 0, "lot_width": 0, "lot_length": 0, "size_source": "", "edited": false, "rule": ""});
        if !self.bare {
            return v;
        }
        let m = &self.materials;
        let row = |key: &str, h: &special::MaterialHit, label: String, n: i64, unit: &str| json!({"key": key, "name": h.name, "label": label, "info": h.full_info(), "count_caption": count_text(h.name, n * self.qty, unit), "ok": h.is_ok()});
        v["materials"] = json!([row("mat", &m.matsuita, m.matsuita_label(), m.base_matsuita, "枚"), row("kak", &m.kakuzai, m.kakuzai_label(), m.base_kakuzai, "本")]);
        let (w, l) = self.work.product;
        v["width"] = json!(w);
        v["length"] = json!(l);
        if let Some(r) = &self.lot {
            let (lw, ll) = (r.lot.size.1 as i64, r.lot.size.2 as i64);
            v["lot_width"] = json!(lw);
            v["lot_length"] = json!(ll);
            v["size_source"] = json!(format!("{}寸法", r.lot.source()));
            v["edited"] = json!(lw != 0 && (w, l) != (lw, ll));
        }
        v["rule"] = json!(special::RULE_TEXT);
        v["tip"] = json!(format!("溝切角材 コード: {} 単位: {}   松板 コード: {} 単位: {}", or(&m.kakuzai.code, "---"), or(&m.kakuzai.unit, "---"), or(&m.matsuita.code, "---"), or(&m.matsuita.unit, "---")));
        let missing: Vec<&str> = [&m.kakuzai, &m.matsuita].iter().filter(|h| !h.is_ok()).map(|h| h.name).collect();
        v["ready"] = json!(missing.is_empty());
        if !missing.is_empty() {
            v["why"] = json!(format!("{} をマスタから引けていません。BOX実績寸法(幅・丈)を入れてください。", missing.join("・")));
        }
        v
    }
    fn admin_json(&self, e: Env) -> J {
        let why = self.save_refusal();
        e.hub.world.refresh_usage();
        let usage: J = board_usage::list(e.conn).into_iter().map(|(w, l, t, n, at)| json!({"width": w, "length": l, "board_type": t, "usage_count": n, "last_used_at": at})).collect();
        let (mut list, mut note) = (json!([]), "パレットサイズを適用すると実績を探せます".to_string());
        if is_set(&self.palette) {
            let (rows, total) = self.patterns(e);
            let (w, l) = (self.palette.width, self.palette.length);
            note = match rows.len() as i64 {
                0 => format!("{w}×{l} の実績はありません"),
                n => format!("{w}×{l} の実績 {total} 件{}", if total > n { format!("(新しい {n}件を出しています)") } else { String::new() }),
            };
            list = rows.into_iter().map(|p| json!({"id": p.id, "product": if p.product.0 != 0 && p.product.1 != 0 { format!("{}×{}", p.product.0, p.product.1) } else { "—".into() }, "registered_at": p.registered_at, "usage_count": p.usage, "boards": p.boards, "method": p.method, "unsent": p.unsent})).collect();
        }
        json!({"authenticated": self.admin, "can_save": why.is_empty(), "save_why": why, "save_confirm": self.save_confirm(), "patterns": list, "patterns_note": note, "usage": usage})
    }
    fn outputs_json(&mut self, e: Env) -> J {
        let mut reports = vec![];
        for (key, label, refusal) in [(LABEL, "Lot印刷", self.label_refusal()), (CUT, "切断依頼", self.cut_refusal()), (PLAN, "配置図印刷", self.plan_refusal())] {
            let ask = if key == CUT && refusal.is_none() { self.cut_question() } else { json!({}) };
            reports.push(json!({"key": key, "label": label, "url": format!("/report/{key}"), "can": refusal.is_none(), "why": refusal.map_or(String::new(), |r| r.message), "ask": ask}));
        }
        let (send, why, used) = (self.send_refusal(e), self.usage_refusal(), self.usage_done());
        json!({"reports": reports, "can_send": send.is_none(), "send_why": send.map_or(String::new(), |r| r.message), "can_use": why.is_empty() && !used, "use_why": if why.is_empty() && used { "この配置はもう記録してあります。".to_string() } else { why }, "use_done": used})
    }
}

fn live(product: &[String; 2], pallet: &[String; 2]) -> bool {
    let any = |t: &[String; 2]| t.iter().any(|s| py_float(strip(s)).is_some_and(|v| v > 0.0));
    !any(product) && any(pallet)
}

fn place_status(plan: &Plan) -> String {
    let placed = &plan.placed;
    let n = |c| render::count(placed, c);
    let counts = format!("上用{}枚 / 下用{}枚 (計{}枚)", n(UPPER), n(LOWER), placed.len());
    let cut = if plan.trimmed.is_empty() { String::new() } else { format!(" / ✂ はみ出す分を切って置いたボード: {}", plan.trimmed.iter().map(|t| t.label()).collect::<Vec<_>>().join(" / ")) };
    if plan.unplaced.is_empty() {
        return format!("配置完了: {counts}{cut}");
    }
    let missed: i64 = plan.unplaced.iter().map(|m| if m.count == 0 { 1 } else { m.count }).sum();
    format!("⚠ 置けなかったボードがあります({missed}枚): {} ── 置けた分: {counts}{cut}", plan.unplaced.iter().map(|m| m.label()).collect::<Vec<_>>().join(" / "))
}

const NUMBERS: [i64; 4] = [1, 3, 4, 5];

/// 段(番号・状態・要約)と、次の一手
fn steps(v: &mut J) {
    let bare = is(v, "mode_1p0113");
    let after = |k: &str| s(v, k).split_once(':').map_or_else(|| strip(&s(v, k)).to_string(), |(_, t)| strip(t).to_string());
    let mut parts = vec![];
    if is(v, "product_set") {
        parts.push(format!("製品 {}", after("product_status")));
    }
    if is(v, "pallet_set") {
        parts.push(format!("パレット {}", after("pallet_status")));
    }
    let lid = s(v, "lid_label");
    if is(v, "lid_enabled") && !bare && !(parts.is_empty() && lid.is_empty()) {
        parts.push(if lid.is_empty() { "蓋 未選択".into() } else { format!("蓋 {lid}") });
    }
    let size_text = if parts.is_empty() { s(v, "product_status") } else { parts.join(" / ") };
    let (b, a, o) = (&v["boards"], &v["angles"], &v["outputs"]);
    let chosen = ["upper", "lower"].iter().any(|k| b[k].as_array().is_some_and(|l| !l.is_empty()));
    let size_done = if bare { is(&v["p1"], "ready") || is(v, "product_set") } else { is(v, "product_set") && is(v, "pallet_set") };
    let lid_open = is(v, "lid_enabled") && !bare && !(is(v, "pallet_set") && is(v, "lid_set")) && is(v, "can_order");
    let can_send = is(o, "can_send");
    let mut list = [
        ("size", if bare { "裸梱包(1P0113)" } else { "パレットを決める" }, if bare { s(&v["p1"], "tip") } else { size_text.clone() }, size_done, false, lid_open),
        ("boards", "ボード", if chosen { s(b, "summary") } else { s(b, "candidate_note") }, is(&v["plans"], "placed"), bare, false),
        ("angles", "アングル", s(a, "hosozai_label"), !v["plans"]["angle"].is_null(), !is(a, "show"), false),
        ("outputs", "出す", "帳票と倉庫送信".into(), false, false, (is(v, "ex_signal_only") || is(v, "lid_only")) && can_send),
    ].into_iter().enumerate().map(|(i, (key, title, summary, finished, hidden, open))| (json!({"key": key, "number": NUMBERS[i], "title": title, "summary": summary, "state": if finished { "done" } else { "todo" }, "hidden": hidden, "open": open}), finished, hidden)).collect::<Vec<_>>();
    let current = list.iter().position(|(_, finished, hidden)| !finished && !hidden);
    if let Some(i) = current {
        list[i].0["state"] = json!("current");
    }
    for (n, (step, ..)) in list.iter_mut().filter(|l| !l.2).enumerate() {
        step["number"] = json!(n + 1);
    }
    let next: (&str, String) = match current {
        Some(0) if bare => ("p1Qty", "数量を確かめてください。角材の本数と松板の枚数に掛かります。".into()),
        Some(0) if is(v, "can_decide") => ("decide", "一覧で選んだパレットで確定するので、「パレット決定」を押します。別のものにしたいときは一覧の別の行を押します。".into()),
        Some(0) if is(v, "ex_signal_only") && can_send => ("sendWarehouse", "EX受注です。パレットを選ばずに、下の「出す」の「倉庫送信」で送れます(品名 EX の合図だけを送ります)。パレットの中身を送るときは、一覧から選んで「パレット決定」を押してから送ります。".into()),
        Some(0) if is(v, "lid_only") && can_send => ("sendWarehouse", "蓋(枚)だけを選んでいます。このまま下の「出す」の「倉庫送信」で、蓋だけの1行を送れます。パレットも送るときは、台の行を選んで「パレット決定」を押してから送ります。".into()),
        Some(0) if filled(v, "product_width") && filled(v, "product_length") => ("palletRows", "一覧からパレットを選んでください。".into()),
        Some(0) => ("prodWidth", "製品の幅・丈を入れてください(ロットを選ぶと入ります)。".into()),
        Some(1) if is(b, "can_place") => ("place", "選んだボードを「ボード配置」で図にします。".into()),
        Some(1) if is(b, "can_select") => ("autoSelect", "「ボード選定」でボードを自動で選びます。".into()),
        Some(1) => ("", s(b, "select_why")),
        Some(2) if is(a, "can_draw") => ("drawAngle", "「アングル配置」で図にします。".into()),
        Some(2) if is(a, "can_auto") => ("autoAngle", "「アングル自動」で選びます。".into()),
        Some(3) if can_send => ("sendWarehouse", "帳票を出すか、倉庫へ送ります。".into()),
        _ => ("", String::new()),
    };
    v["primary_action"] = json!(next.0);
    v["next_hint"] = json!(next.1);
    v["size_status"] = json!(size_text);
    v["steps"] = list.into_iter().map(|l| l.0).collect();
}
