//! ロット検索(元: `app/routes/lot.py`・`packaging_tool/presenters/lot.py`)
use pt_biz::access::{self, FIELD};
use pt_biz::lot_query::{self, Browse, Said};
use pt_biz::lots::{self, Found, Lot, Order};
use pt_biz::pynum::strip;
use pt_biz::sqlite_toolkit::now_db_string;
use pt_biz::{log, lot_plans, special, spec_sheet, writeback};
use serde_json::{json, Value as J};

use super::selection::bound;
use super::Answer;
use crate::world::ACTION;
use crate::frame::Ctx;
use crate::web::Reply;

const NAME: &str = "app.routes.lot";
const ABSENT_WHY: &str = "資材展開は現場モードの操作です。ここでは届いた発注のロット情報を確かめられます。";
const URL_LOT: &str = "http://nlmfangyweb1a/lotdsp/";
const URL_SPEC: &str = "http://nlmfangysysv:9084/NgyPkgWeb/#!/home?mode=hosoShiyoshoEtsuran";
const BARE_NO_SIZE: &str = "裸梱包(1P0113)です。仕掛台帳に使える寸法が無いので、資材選択の「BOX実績寸法」の欄に現物の幅・丈を打ち込んでください";

fn yes(v: J) -> Answer {
    Ok(Some(Reply::json(200, &v)))
}
fn refuse(status: u16, code: &str, message: &str) -> Answer {
    Ok(Some(Reply::error(status, code, message)))
}

pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    match (method, parts) {
        ("GET", ["lot"]) => page(c),
        ("GET", ["api", "lot", "plans"]) => {
            let fresh = c.req.arg("refresh").as_deref() == Some("1");
            if fresh {
                c.app.hub.world.check_nippou(false);
            }
            yes(plans(c, fresh)?)
        }
        ("GET", ["api", "lot", "list"]) => list_state(c, "", 200),
        ("GET", ["api", "lot", "list", "suggest"]) => yes(json!({"items": lot_query::suggest(&c.conn, &c.req.arg_or("q", ""), &c.app.hub.settings)})),
        ("GET", ["api", "lot", no]) if !no.is_empty() => {
            let mut v = select(c, no);
            v["ribbon"] = c.desk().work.ribbon();
            v["list"] = list_view(c, true);
            yes(v)
        }
        ("GET", ["api", "lot", no, "peek"]) if !no.is_empty() => {
            let no = lots::narrow_no(no);
            let r = lots::search(&c.conn, &no, &box_pick(c, &no, false), "");
            yes(shown(c, &r))
        }
        ("GET", ["api", "lot", no, "hiki", hiki]) if !no.is_empty() && !hiki.is_empty() => pick_hiki(c, no, hiki),
        ("POST", ["api", "lot", "expand"]) => expand(c),
        ("POST", ["api", "lot", "plans", "start"]) => start(c),
        ("POST", ["api", "lot", "plans", id, "seen"]) if !id.is_empty() => {
            if !lot_plans::mark_seen(&c.conn, id, c.req.json().on("opened"), &now_db_string()) {
                return refuse(404, "not_found", "その予定ロットは見つかりません。画面を更新してください。");
            }
            yes(plans(c, false)?)
        }
        ("POST", ["api", "lot", "plans", id, "done"]) if !id.is_empty() => plan_done(c, id),
        ("POST", ["api", "lot", "list", rest @ ..]) => list_post(c, rest),
        _ => Ok(None),
    }
}

fn page(c: &Ctx) -> Answer {
    let available = lots::has_data(&c.conn);
    c.page("lot.html", "lot", json!({
        "available": available, "open_lot": strip(&c.req.arg_or("lot", "")), "list_view": list_view(c, available), "unavailable_message": if available { "" } else { "仕掛台帳が未取り込みです。設定画面から取り込んでください。" },
        "can_expand_here": c.app.mode() == FIELD, "expand_absent_why": ABSENT_WHY, "lot_url": URL_LOT, "url_hoso": URL_SPEC, "plans": plans(c, false)?,
    })).map(Some)
}

// ------------------------------------------------------------------ 予定ロット
fn plans(c: &Ctx, fresh: bool) -> Result<J, String> {
    let hub = &c.app.hub;
    if fresh {
        hub.world.refresh_plans();
    }
    let s = access::line_state(&hub.rules(&c.conn), &hub.who);
    let lines: Vec<String> = s["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(str::to_string)).collect();
    let items: Vec<J> = lot_plans::for_lines(&c.conn, &lines, chrono::Local::now().naive_local(), lot_plans::LIST_DAYS, lot_plans::LIST_LIMIT)?.iter().map(|p| p.to_json()).collect();
    let why = if !lines.is_empty() {
        String::new()
    } else if s["leader"] == json!(true) {
        "作業長の端末です(ラインは持っていません)。作業予定ラインで入れたロットは、そのラインの端末に届きます。この端末にも届けたいときは、この端末の行の「権限」にラインを書きます(すべてなら Administrator)。".into()
    } else {
        format!("この端末({})の作業ラインが登録されていません。アクセス権限 のこの端末の行の「権限」にラインを正規の呼び名で書くと({}。L1・LS は読みません)、そのラインに入った予定ロットがここに届きます。{}", hub.who.label(), access::OFFICIAL.join(" / "), s["near_text"].as_str().unwrap_or(""))
    };
    let unseen = items.iter().filter(|i| i["seen"] != json!(true)).count();
    Ok(json!({"lines": lines, "label": s["label"], "role": s["role"], "items": items, "unseen": unseen, "days": lot_plans::LIST_DAYS, "why": why}))
}
fn plan_done(c: &Ctx, id: &str) -> Answer {
    let hub = &c.app.hub;
    let rules = hub.rules(&c.conn);
    let mut by = lot_plans::By { terminal: &hub.who.pc_name, sender: &hub.who.login_id, now: &now_db_string(), new_id: &mut writeback::new_op_id };
    let r = lot_plans::finish(&c.conn, id, &access::lines(&rules, &hub.who), access::is_leader(&rules, &hub.who), &mut by)?;
    if !r.ok {
        return refuse(if r.reason == "not_mine" { 403 } else { 409 }, &r.reason, &r.message);
    }
    if r.changed {
        hub.world.push();
    }
    let mut v = plans(c, false)?;
    v["message"] = json!(r.message);
    yes(v)
}

/// 予定ロットを開く: ロットを引く → 発注を取り込み直す → 発注したパレットで決める
fn start(c: &Ctx) -> Answer {
    let b = c.req.json();
    let no = lots::narrow_no(&b.text("lot_no"));
    let step = match b.text_or("step") {
        s if s.is_empty() => "all".to_string(),
        s => s,
    };
    if !["open", "orders", "pallet", "all"].contains(&step.as_str()) {
        return refuse(400, "bad_step", &format!("知らない手順です: {step}"));
    }
    if ["all", "open"].contains(&step.as_str()) {
        if let Some(r) = plan_open(c, &no)? {
            return Ok(Some(r));
        }
        if step == "open" {
            return yes(json!({"ok": true, "next_step": "orders"}));
        }
    }
    if ["all", "orders"].contains(&step.as_str()) {
        c.app.hub.world.catch_up_or_go_on(ACTION, true, "予定ロットを開く前");
        if step == "orders" {
            return yes(json!({"ok": true, "next_step": "pallet"}));
        }
    }
    let ready = {
        let d = c.desk();
        d.work.lot_no == no && d.work.expanded
    };
    if !ready {
        if let Some(r) = plan_open(c, &no)? {
            return Ok(Some(r));
        }
    }
    plan_pallet(c, &no)
}
fn stay(c: &Ctx, mut v: J, message: &str) -> Answer {
    v["ribbon"] = c.desk().work.ribbon();
    v["list"] = list_view(c, true);
    v["next"] = json!("");
    v["message"] = json!(message);
    yes(v)
}
fn go(c: &Ctx, message: &str, warn: bool) -> Answer {
    yes(json!({"ok": true, "next": "/selection", "message": message, "warn": warn, "ribbon": c.desk().work.ribbon()}))
}
fn plan_open(c: &Ctx, no: &str) -> Answer {
    let v = select(c, no);
    if c.app.mode() != FIELD || v["found"] != json!(true) {
        return stay(c, v, "");
    }
    let (expanded, bare, no) = {
        let mut d = bound(c);
        let expanded = d.work.expand();
        if expanded && d.bare {
            d.reload_materials(c.env());
        }
        (expanded, d.bare, d.work.lot_no.clone())
    };
    match (expanded, bare) {
        (false, true) => go(c, &format!("Lot {no}: 裸梱包です。資材選択の BOX実績寸法(幅・丈)を打ち込んでください"), false),
        (false, false) => stay(c, v, "製造板幅・板丈が取得できていないので、資材選択へは移りません(ロット情報を開きました)。"),
        (true, true) => go(c, &format!("資材展開: Lot {no}(裸梱包 1P0113 なのでパレットは使いません)"), false),
        _ => Ok(None),
    }
}
fn plan_pallet(c: &Ctx, no: &str) -> Answer {
    let p = match lot_plans::ordered_pallet(&c.conn, no) {
        Ok(p) => p,
        Err(why) => return stay(c, select(c, no), &format!("{why} ロット情報を開きました(資材展開してパレットを選んでください)。")),
    };
    let size = (p.width, p.length);
    let (r, sized) = {
        let mut d = bound(c);
        if p.size_only { d.decide_size(size) } else { d.decide(c.env(), size, &p.symbol, Some(p.row_id), Default::default()) }
    };
    let what = if p.hinmei.is_empty() { format!("{}x{}", size.0, size.1) } else { p.hinmei.clone() };
    let source = format!("発注したパレット {what}{}", if p.code.is_empty() || p.size_only { String::new() } else { format!("(発注コード {})", p.code) });
    if !r.ok {
        return go(c, &format!("{source} を決められませんでした: {}", r.message), true);
    }
    let mut notes = vec![];
    if p.size_only {
        notes.push("パレットマスタに無い寸法なので、寸法だけ決めました(Lot印刷・倉庫送信には一覧から行を選んでください)");
    } else if p.by_name {
        notes.push("発注コードでは引けなかったので、品名の寸法で選びました");
    }
    if !sized {
        notes.push("製品サイズは載るか確かめられなかったので、資材選択で確かめてください");
    }
    let message = format!("{source} で決めました: {}{}", r.message, notes.iter().map(|n| format!(" / {n}")).collect::<String>());
    log::info(NAME, &format!("予定ロットを開いた: Lot {} {message}", c.desk().work.lot_no));
    go(c, &message, !notes.is_empty())
}

// ------------------------------------------------------------------ 一覧
fn list_view(c: &Ctx, available: bool) -> J {
    let (b, now) = {
        let d = c.desk();
        (d.lots.clone(), d.work.lot_no.clone())
    };
    b.view(&c.conn, &c.app.hub.settings, available, &now)
}
fn list_state(c: &Ctx, message: &str, status: u16) -> Answer {
    let mut v = list_view(c, lots::has_data(&c.conn));
    v["message"] = json!(message);
    Ok(Some(Reply::json(status, &v)))
}
fn list_post(c: &Ctx, what: &[&str]) -> Answer {
    let (b, s) = (c.req.json(), &c.app.hub.settings);
    let said: Said = {
        let mut guard = c.desk();
        let l = &mut guard.lots;
        match what {
            ["filter", "add"] => l.add(&b.text("column"), &b.text("op"), &b.text("value")),
            ["filter", "remove"] => match b.get("index").map_or(Some(-1), |_| b.int("index")) {
                None => return refuse(400, lot_query::BAD_INPUT, "外す条件を指定してください。"),
                Some(i) => l.remove(i),
            },
            ["filter", "quick"] => l.toggle_quick(&b.text("name")),
            ["filter", "clear"] => l.clear(),
            ["search"] => l.set_text(&b.text("text")),
            ["sort"] => l.set_sort(&b.text("column")),
            ["page-size"] => l.set_page(b.int("size")),
            ["saved", "save"] => l.save(s, &b.text("name")),
            ["saved", "load"] => l.load(s, &b.text("name")),
            ["saved", "delete"] => Browse::delete(s, &b.text("name")),
            _ => return Ok(None),
        }
    };
    match said {
        Ok(m) => list_state(c, &m, 200),
        Err((code, m)) => refuse(400, code, &m),
    }
}

// ------------------------------------------------------------------ ロット1本
fn box_pick(c: &Ctx, no: &str, remember: bool) -> String {
    let mut d = c.desk();
    let Some(pick) = c.req.arg("box_pick") else { return d.work.box_picks.get(no).cloned().unwrap_or_default() };
    if remember {
        if pick.is_empty() {
            d.work.box_picks.remove(no);
        } else {
            d.work.box_picks.insert(no.into(), pick.clone());
        }
    }
    pick
}
/// 引いたロットを画面の形にする(包装仕様書も先に取り始める)
fn shown(c: &Ctx, r: &Found) -> J {
    if r.found && spec_sheet::is_valid_no(&r.odr.spec) {
        c.app.hub.world.prefetch_spec(&r.odr.spec);
    }
    let dir2 = c.app.hub.settings.get("lot_db_dir2").is_some_and(|v| v.as_str().is_some_and(|s| !strip(s).is_empty()));
    view(r, dir2)
}
/// ロットを引いて、いまの作業にする
pub(super) fn select(c: &Ctx, no: &str) -> J {
    let no = lots::narrow_no(no);
    let picked = {
        let d = c.desk();
        if d.work.lot_no == no { d.work.picked_order.clone() } else { String::new() }
    };
    let r = lots::search(&c.conn, &no, &box_pick(c, &no, true), &picked);
    c.desk().work.apply_lot(Some(&r));
    if c.app.mode() == FIELD {
        let mut d = bound(c);
        if r.found {
            let size = d.work.product;
            d.apply_lot(c.env(), &r, size);
        } else {
            d.forget_lot();
        }
    }
    shown(c, &r)
}
fn pick_hiki(c: &Ctx, no: &str, hiki_no: &str) -> Answer {
    let no = lots::narrow_no(no);
    let Some((odr, hiki, lot)) = lots::for_hiki(&c.conn, &no, hiki_no) else { return refuse(404, "not_found", &format!("引当NO {hiki_no} はロット {no} にありません。")) };
    let picked = c.req.arg("pick").as_deref() == Some("1") && c.app.mode() == FIELD && c.desk().work.pick_order(&no, &odr.order_no);
    let mut v = json!({"order_no": odr.order_no, "odr_badges": odr_badges(&lot, &odr), "odr_fields": odr_fields(&odr), "packaging_spec": odr.spec, "specific_gravity": lots::g(odr.gravity), "is_ex": odr.is_ex, "picked": picked});
    if picked {
        let r = lots::search(&c.conn, &no, &box_pick(c, &no, false), &odr.order_no);
        if r.found {
            let mut d = bound(c);
            let was = d.lot.as_ref().filter(|w| w.lot.lot_no == no && w.odr.order_no != r.odr.order_no).map(|w| w.odr.order_no.clone());
            d.work.apply_lot(Some(&r));
            let size = d.work.product;
            d.apply_lot(c.env(), &r, size);
            if let Some(was) = was {
                d.forget_pallet(&format!("オーダーを {was} から {} に選び直した", r.odr.order_no));
                d.work.drop_orders();
            }
        }
        v["ribbon"] = c.desk().work.ribbon();
    }
    v["hiki"] = hiki.iter().map(|h| json!({"order_no": h.order_no, "hiki_no": h.hiki_no, "selected": h.hiki_no == hiki_no})).collect();
    yes(v)
}
fn expand(c: &Ctx) -> Answer {
    if c.app.mode() != FIELD {
        log::info(NAME, &format!("現場モードではないため断りました: {}", c.req.path));
        return refuse(403, "wrong_mode", ABSENT_WHY);
    }
    let mut d = bound(c);
    let (expanded, no) = (d.work.expand(), d.work.lot_no.clone());
    let message = if expanded {
        if d.bare {
            d.reload_materials(c.env());
        }
        format!("資材展開: Lot {no} 製品サイズ {}×{}", d.work.product.0, d.work.product.1)
    } else if !no.is_empty() && d.bare {
        format!("Lot {no}: 裸梱包です。BOX実績寸法(幅・丈)を打ち込んでください")
    } else {
        return refuse(422, "cannot_expand", if no.is_empty() { "先にロットを検索してください" } else { "製造板幅・板丈が取得できていません" });
    };
    yes(json!({"ok": true, "next": "/selection", "message": message, "ribbon": d.work.ribbon()}))
}

// ------------------------------------------------------------------ 画面の形
fn badge(text: impl Into<String>, kind: &str) -> J {
    json!({"text": text.into(), "kind": kind})
}
fn field(label: &str, key: &str, value: &str, highlight: bool, wide: bool, url: &str, group: &str) -> J {
    json!({"label": label, "key": key, "value": value, "highlight": highlight, "wide": wide, "url": url, "group": group})
}
fn or_dash(s: &str) -> &str {
    if s.is_empty() { "---" } else { s }
}
fn odr_badges(lot: &Lot, odr: &Order) -> Vec<J> {
    let mut v = vec![];
    if odr.is_ex {
        v.push(badge("EX", "alert"));
    }
    if !lot.box_course.is_empty() {
        v.push(badge(lot.box_course.as_str(), "info"));
    }
    if !odr.spec_rule.is_empty() {
        v.push(badge(format!("外注条件: {}", odr.spec_rule), "alert"));
    }
    v
}
fn odr_fields(o: &Order) -> Vec<J> {
    [("納入先名称", "delivery_name", &o.delivery), ("包装仕様NO", "packaging_spec", &o.spec), ("取引先名称", "customer_name", &o.customer), ("送り先名称", "ship_to_name", &o.ship_to), ("納送用コメント", "delivery_comment", &o.delivery_comment),
     ("工場用コメント", "factory_comment", &o.factory_comment), ("VC_表", "vc_front", &o.vc_front), ("VC_裏", "vc_back", &o.vc_back)]
        .into_iter().map(|(label, key, v)| field(label, key, or_dash(v), false, false, if key == "packaging_spec" { URL_SPEC } else { "" }, "")).collect()
}
fn lot_fields(l: &Lot) -> Vec<J> {
    let made = format!("{}寸法", l.source());
    let blank = |v: f64| !l.box_problem.is_empty() && l.box_pick.is_empty() && v == 0.0;
    let thick = |v: f64| lots::thickness_text(v);
    let dim = |v: f64| lots::dimension_text(v);
    let size = |label: &str, key: &str, v: f64, text: String| field(label, key, if blank(v) { "" } else { or_dash(&text) }, l.is_box, false, "", &made);
    let text = |group: &str, label: &str, key: &str, v: &str| field(label, key, or_dash(v), false, false, "", group);
    let inspection = if l.inspection_no.is_empty() { "未決定".into() } else if l.inspection_from == "SIKAHIKI" { format!("{}(引当より)", l.inspection_no) } else { l.inspection_no.clone() };
    vec![
        text("品目", "用途コード", "yoto_code", &l.yoto_code), text("品目", "用途名", "yoto_name", &l.yoto_name), text("品目", "製造材質", "zaishitsu", &l.zaishitsu), text("品目", "製造調質", "choshitsu", &l.choshitsu),
        size("板厚", "thickness", l.size.0, thick(l.size.0)), size("板幅", "width", l.size.1, dim(l.size.1)), size("板丈", "length", l.size.2, dim(l.size.2)),
        text("オーダー寸法", "オーダー板厚", "order_thickness", &thick(l.order.0)), text("オーダー寸法", "オーダー板幅", "order_width", &dim(l.order.1)), text("オーダー寸法", "オーダー板丈", "order_length", &dim(l.order.2)),
        field("設計_設備コース", "design_course", or_dash(&l.design_course), l.is_box, true, "", "設備コース"), field("実績_設備コース", "actual_course", or_dash(&l.actual_course), false, true, "", "設備コース"),
        text("検査", "検査番号", "inspection_no", &inspection),
    ]
}
fn dimension_note(l: &Lot, dir2: bool) -> String {
    if !l.is_box {
        return if l.course_unknown { "1つ目の仕掛台帳にこのロットが無い(または読めない)ため2つ目から出しています。2つ目には設計_設備コースが無いため、BOX かどうか分かりません。製造寸法を表示しています".into() } else { String::new() };
    }
    let note = format!("設計_設備コースが {} のため、製造寸法ではなくBOX実績寸法を表示しています", l.box_course);
    let why = if l.box_hot() { format!("1つ目の仕掛台帳の BOX最終実績_設備名が {} のため、その寸法は使いません", l.box_problem) } else { "1つ目の仕掛台帳に BOX最終実績寸法がありません".into() };
    if let Some(p) = l.picked() {
        return format!("{note}。{why}。2つ目の {} の{}寸法を使っています", if p.equipment.is_empty() { "(設備名なし)" } else { &p.equipment }, p.source);
    }
    if !l.box_choices.is_empty() {
        return format!("{note}。{why}。横の欄で、2つ目の仕掛台帳の BOX設計_設備名 を選ぶと、その寸法を使います");
    }
    if l.box_problem.is_empty() {
        return note;
    }
    format!("{note}。{why}({})", if dir2 { "2つ目の仕掛台帳にもありません" } else { "2つ目の仕掛台帳の置き場所を設定すると、そちらから選べます" })
}

pub fn view(r: &Found, dir2: bool) -> J {
    let titles = ("ロット情報 (SIKALOT)", "受注情報 (SIKAODR)");
    if !r.found {
        return json!({"found": false, "message": r.message, "lot_no": "", "lot_title": titles.0, "odr_title": titles.1, "lot_badges": [], "odr_badges": [], "dimension_note": "", "dimension_group": "", "box_choices": [], "box_pick": "", "is_box": false, "is_ex": false,
            "test_slip": "---", "test_slip_needed": false, "test_slip_checks": [], "test_slip_note": "", "lot_fields": [], "odr_fields": [], "hiki": [], "packaging_spec": "", "specific_gravity": "", "final_process_count": 0, "can_expand": false, "expand_reason": ""});
    }
    let (l, o) = (&r.lot, &r.odr);
    let count = if l.final_text.is_empty() { l.final_count.to_string() } else { l.final_text.clone() };
    let mut badges = vec![badge(format!("最終実績数 {count}枚"), "info")];
    if l.is_box {
        badges.insert(0, badge("BOX実績寸法", "alert"));
    }
    let sized = l.size.1 != 0.0 && l.size.2 != 0.0;
    let bare = special::is_1p0113(&o.spec) && !sized;
    let surface = strip(&l.surface);
    let slip_note = if l.needs_test_slip() {
        "先行データ(試験指示票)を用意してください。".into()
    } else if ["S", "T"].contains(&surface) {
        format!("品質グレード_表面処理が {surface} のため不要です。")
    } else {
        "板厚・用途コードのどちらも該当しないため不要です。".into()
    };
    let reason = match () {
        _ if sized => "",
        _ if !l.box_choices.is_empty() && l.box_pick.is_empty() => "BOX実績寸法の横の欄で、使う寸法を選んでください",
        _ if bare => BARE_NO_SIZE,
        _ => "製造板幅・板丈が取得できていません",
    };
    let now = r.hiki.iter().position(|h| h.order_no == o.order_no);
    let hiki: Vec<J> = r.hiki.iter().enumerate().map(|(i, h)| json!({"order_no": h.order_no, "quantity": lots::g(h.quantity), "quantity_text": h.quantity_text(), "adjust_no": h.adjust_no, "hiki_no": h.hiki_no, "display_value": h.shown, "is_all": h.kind == lots::HikiKind::All, "selected": Some(i) == now})).collect();
    json!({"found": true, "message": r.message, "lot_no": l.lot_no, "lot_title": titles.0, "odr_title": titles.1, "lot_badges": badges, "odr_badges": odr_badges(l, o), "dimension_note": dimension_note(l, dir2), "dimension_group": format!("{}寸法", l.source()),
        "box_choices": l.box_choices.iter().map(|c| json!({"key": c.key, "label": c.label(), "equipment": c.equipment, "selected": c.key == l.box_pick})).collect::<Vec<_>>(), "box_pick": l.box_pick, "is_box": l.is_box, "is_ex": o.is_ex,
        "test_slip": l.test_slip_text(), "test_slip_needed": l.needs_test_slip(), "test_slip_checks": l.test_slip_checks().iter().map(|(label, met, v)| json!({"label": label, "met": met, "value": v})).collect::<Vec<_>>(), "test_slip_note": slip_note,
        "lot_fields": lot_fields(l), "odr_fields": odr_fields(o), "hiki": hiki, "packaging_spec": o.spec, "specific_gravity": lots::g(o.gravity), "final_process_count": l.final_count, "can_expand": sized || bare, "expand_reason": reason})
}
