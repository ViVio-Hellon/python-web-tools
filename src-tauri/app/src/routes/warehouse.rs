//! 倉庫連携(元: `app/routes/warehouse.py`)。一覧・確認・取消・コメント・切断依頼は `pt_biz::warehouse_api`
use pt_biz::access::{self, FIELD, MATERIAL};
use pt_biz::pynum::{py_float, strip, Value};
use pt_biz::sqlite_toolkit::now_db_string;
use pt_biz::stock_reserve::{self as sr, j, Take};
use pt_biz::warehouse_api::{self as api, Reply as Said};
use pt_biz::{cut_requests as cr, locations, log, lot_plans, order_comments as oc, reports, warehouse as ws, work_lines, writeback};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::selection::bound;
use super::Answer;
use crate::frame::Ctx;
use crate::sel::outputs::Choice;
use crate::sel::Desk;
use crate::sync::Refresh;
use crate::web::{as_int, Body, Reply};
use crate::work::Order;
use crate::world::{ACTION, BUTTON, PAGE};

const NAME: &str = "app.routes.warehouse";
const PEEK_WHY: &str = "この発注のロット情報です。資材展開はロット検索から行います。";
const STOCK_ONLY_DRAFT: &str = "在庫を充てられるのは、資材選択から届いた1行の発注だけです。";
/// (見出し, 鍵, 必須, 数, 広い)
const FIELDS: [(&str, &str, bool, bool, bool); 12] = [
    ("LotNo", "lot_no", true, false, false), ("品名", "hinmei", true, false, true), ("発注コード", "hatchu_code", true, false, false), ("単位", "tani", false, false, false), ("材質", "zaisitu", false, false, false), ("調質", "choshitu", false, false, false),
    ("厚", "atu", false, true, false), ("幅", "haba", false, true, false), ("丈", "take", false, true, false), ("用途コード", "yoto_code", false, false, false), ("納入先", "nounyusaki", false, false, true), ("発注数", "hatchu_suu", true, true, false),
];
/// EX の合図だけの発注では入れない欄
const EX_BLANK: [&str; 3] = ["hatchu_code", "tani", "hatchu_suu"];
const SENT_SHOWN: usize = 5;

fn yes(v: J) -> Answer {
    Ok(Some(Reply::json(200, &v)))
}
fn refuse(status: u16, code: &str, message: impl AsRef<str>) -> Reply {
    Reply::error(status, code, message.as_ref())
}
fn text(o: &Order, k: &str) -> String {
    o.get(k).filter(|v| crate::web::truthy(v)).map_or(String::new(), |v| strip(&pt_biz::pyjson::py_str_plain(v)).to_string())
}

/// 仕事が共有とやりとりするところ
struct Hooks<'c, 'a>(&'c Ctx<'a>);
impl api::Hooks for Hooks<'_, '_> {
    fn catch_up(&self, wait: &str, force: bool) -> J {
        let c = self.0;
        let wait = match wait { "page" => PAGE, "button" => BUTTON, _ => ACTION };
        match c.app.hub.world.catch_up(wait, force) {
            Err(m) => {
                log::warn(NAME, &format!("取り込み直しに失敗(手元の状態で続けます): {m}"));
                json!({"error": m})
            }
            Ok(got) => {
                let got = got.unwrap_or_else(Refresh::waiting);
                got.errors.iter().for_each(|m| log::warn(NAME, &format!("発注の取り込み直し: {m}")));
                let mut v = json!({"refresh": {"updated": got.updated(), "looked": got.looked, "errors": got.errors, "message": got.message(), "pending": got.pending}});
                if let (Some(v), J::Object(more)) = (v.as_object_mut(), side_notes(c)) {
                    v.extend(more);
                }
                v
            }
        }
    }
    fn after_write(&self, note: bool) -> String {
        let world = &self.0.app.hub.world;
        world.push();
        if note { world.queued_note().into() } else { String::new() }
    }
}
fn order_why(c: &Ctx) -> String {
    let hub = &c.app.hub;
    if c.app.mode() != FIELD || hub.can_order(&c.conn) { String::new() } else { access::not_orderer(&hub.who) }
}
/// 下書きの姿(変わったら画面が読み直す)
fn drafts_sig(c: &Ctx) -> String {
    c.desk().work.orders.iter().map(|o| ["hatchu_code", "tani", "hinmei"].map(|k| text(o, k)).join("|")).collect::<Vec<_>>().join("\n")
}
fn side_notes(c: &Ctx) -> J {
    json!({"order_why": order_why(c), "drafts_sig": drafts_sig(c)})
}

// ------------------------------------------------------------------ 入口
/// 資材モードだけの操作。権限が無い・モードが違うなら断り
fn material_only(c: &Ctx) -> Option<Reply> {
    if !c.allows_acting(MATERIAL) {
        let grant = c.grant();
        let why = access::explain(&grant, Some(&c.app.hub.rules(&c.conn)));
        log::warn(NAME, &format!("資材モードの権限が無いため断りました: {} / {why}", c.req.path));
        return Some(refuse(404, "not_found", format!("その操作はこの端末では使えません(資材モードの権限が見つかりません)。{why}。設定画面「いまの状態」でアクセス権限の登録状況を確認してください。")));
    }
    wrong_mode(c, MATERIAL)
}
fn wrong_mode(c: &Ctx, mode: &str) -> Option<Reply> {
    (c.app.mode() != mode).then(|| {
        let label = access::mode_label(mode);
        log::info(NAME, &format!("{label}モードではないため断りました: {}", c.req.path));
        refuse(403, "wrong_mode", format!("この操作は{label}モードでのみ行えます。右上でモードを切り替えてください。"))
    })
}

pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let gate = match (method, parts) {
        ("POST", ["api", "warehouse", "confirm" | "unconfirm"] | ["api", "cut-requests", "cut"]) => material_only(c),
        ("GET", ["api", "warehouse", "same-lot" | "lot-plan"])
        | ("POST", ["api", "warehouse", "send" | "cancel" | "lot-plan"] | ["api", "warehouse", "stock", "plan"] | ["api", "warehouse", "drafts", "discard"] | ["api", "warehouse", "lot-plan", "cancel"] | ["api", "cut-requests", "cancel"]) => wrong_mode(c, FIELD),
        ("GET" | "POST", ["api", "warehouse" | "cut-requests", ..]) | ("GET", ["warehouse"] | ["report", "cut-sent", _]) => None,
        _ => return Ok(None),
    };
    if gate.is_some() {
        return Ok(gate);
    }
    match (method, parts) {
        ("GET", ["warehouse"]) => page(c),
        ("POST", ["api", "warehouse", "send"]) => send(c),
        ("POST", ["api", "warehouse", "stock", "plan"]) => {
            let drafts = c.desk().work.orders.clone();
            let [draft] = &drafts[..] else { return Ok(Some(refuse(400, "bad_stock", STOCK_ONLY_DRAFT))) };
            if draft_pallet(draft).is_none() {
                return Ok(Some(refuse(400, "bad_stock", STOCK_ONLY_DRAFT)));
            }
            yes(match stock_view(&c.conn, draft, c.req.json().get("qty")) {
                Some(v) => json!({"stock": v}),
                None => json!({"stock": null, "message": "使える在庫がありません(ほかの発注が持ち出し待ちにしている分は使えません)。"}),
            })
        }
        ("POST", ["api", "warehouse", "drafts", "discard"]) => {
            c.desk().work.drop_orders();
            yes(json!({"ok": true}))
        }
        ("GET", ["api", "warehouse", "lot-plan"]) => {
            let lot = or_working(c, c.req.arg_or("lot_no", ""));
            yes(plan_state(c, &lot)?)
        }
        ("POST", ["api", "warehouse", "lot-plan"]) => plan_send(c),
        ("POST", ["api", "warehouse", "lot-plan", "cancel"]) => plan_cancel(c),
        _ => shared(c, method, parts),
    }
}
/// `pt_biz::warehouse_api` が受け持つ道
fn shared(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let J::Object(mut raw) = side_notes(c) else { unreachable!() };
    raw.insert("export_dir".into(), json!(c.app.hub.world.sync.sites.order_csv().to_string_lossy()));
    let ctx = api::Ctx { material: c.app.mode() == MATERIAL, terminal: c.app.hub.who.pc_name.clone(), raw };
    let now = chrono::Local::now().naive_local();
    match api::answer(&c.conn, method, parts, &c.req.args(), &c.req.json().0, &ctx, &Hooks(c), &now, &mut writeback::new_op_id) {
        Said::Json(status, v) => Ok(Some(Reply::json(status, &v))),
        Said::Python => match parts {
            ["report", "cut-sent", id] => sent_paper(c, id),
            _ => Ok(None),
        },
    }
}
fn sent_paper(c: &Ctx, id: &str) -> Answer {
    let (Some(paper), Some(r)) = (cr::report_of(&c.conn, id), cr::get(&c.conn, id)?) else {
        return Ok(Some(Reply::html(404, "<!doctype html><html lang=\"ja\"><head><meta charset=\"utf-8\"><title>切断依頼が見つかりません</title></head><body><p>この切断依頼は見つかりません。倉庫連携の画面を更新してください。</p></body></html>")));
    };
    let head = if r.state == cr::CANCELLED {
        "⚠ この切断依頼は取り消されています。"
    } else if !r.replaced_by.is_empty() {
        "⚠ この切断依頼は送り直されています(新しいほうを使ってください)。"
    } else {
        ""
    };
    let note = format!("{head}Lot {} の切断依頼({} が {} に送ったもの)。いまの状態: {}。", r.lot_no, r.terminal, r.sent_at, cr::state_text(&r));
    Ok(Some(Reply::html(200, reports::sent_page(&paper, &note))))
}

// ------------------------------------------------------------------ 画面
fn page(c: &Ctx) -> Answer {
    let (hub, mode) = (&c.app.hub, c.app.mode());
    let (field, material) = (mode == FIELD, mode == MATERIAL);
    let mut state = api::view(&c.conn, "", "", false, &hub.who.pc_name, material);
    let mut drafts = c.desk().work.orders.clone();
    if !drafts.is_empty() {
        log::info(NAME, &format!("倉庫送信の下書きを {} 行 出します", drafts.len()));
    }
    if field && !drafts.is_empty() {
        apply_orders(c, &mut drafts);
    }
    if let ([draft], true) = (&mut drafts[..], field) {
        let v = stock_view(&c.conn, draft, draft.get("hatchu_suu"));
        draft.insert("stock".into(), json!(v));
    }
    state.insert("drafts_sig".into(), json!(drafts_sig(c)));
    let lot = drafts.first().and_then(|d| d["lot_no"].as_str()).filter(|l| !l.is_empty()).map_or_else(|| c.desk().work.lot_no.clone(), str::to_string);
    let ctx = api::Ctx { material, terminal: hub.who.pc_name.clone(), raw: Map::new() };
    let (today, n) = (chrono::Local::now().date_naive(), |k: &str| state[k].as_i64().unwrap_or(0));
    let cut_unread = if material { cr::unread_count(&c.conn)? } else { 0 };
    let counts = [(n("pending"), ""), (n("unread_comments"), "新"), (cut_unread as i64, "切")];
    let badge = counts.iter().filter(|x| x.0 > 0).map(|(n, head)| format!("{head}{n}")).collect::<Vec<_>>().join("・");
    let badges: &[(&str, [&str; 3])] = if badge.is_empty() { &[] } else { &[("warehouse", [&badge, "todo", ""])] };
    let own = json!({
        "columns": state["columns"], "action_width": "20%", "fields": FIELDS, "date_filters": [["", "すべて"], ["today", "今日"], ["week", "1週間"], ["month", "1か月"]], "is_material": material, "can_expand_here": false,
        "lot_peek_why": PEEK_WHY, "expand_absent_why": PEEK_WHY, "cut_state": api::cut_list(&c.conn, &ctx)?, "order_why": order_why(c), "lot_plan": if field { plan_state(c, &lot)? } else { J::Null },
        "export_start": today.format("%Y-%m-01").to_string(), "export_end": today.to_string(), "export_dir": hub.world.sync.sites.order_csv().to_string_lossy(), "state": state, "drafts": drafts,
    });
    c.page_with("warehouse.html", "warehouse", own, badges).map(Some)
}

// ------------------------------------------------------------------ 下書きと受注番号
/// 作業中のロットの受注番号の選び方(そのロットを開いていなければ None)
fn choice_for(d: &Desk, lot_no: &str) -> Option<Choice> {
    d.order_choice().filter(|_| d.lot.as_ref().is_some_and(|r| r.lot.lot_no == lot_no))
}
/// パレット以外の行がある = ロット全体の資材(受注番号は全部)
fn lot_wide(drafts: &[Order]) -> bool {
    drafts.len() > 1 && !drafts.iter().all(|d| d.get("pallet_width").is_some_and(crate::web::truthy))
}
fn is_ex(o: &Order) -> bool {
    o.get("is_ex_order").is_some_and(crate::web::truthy)
}
fn set_order_nos(o: &mut Order, choice: &Choice, included: Option<&[String]>) {
    let (keep, every) = choice.fields(included);
    o.insert("juchu_no".into(), json!(keep.join("・")));
    o.insert("lot_orders".into(), json!(every));
}
fn every(choice: &Choice) -> Vec<String> {
    choice.nos().into_iter().map(String::from).collect()
}
fn apply_orders(c: &Ctx, drafts: &mut [Order]) {
    if is_ex(&drafts[0]) {
        return;
    }
    let Some(choice) = choice_for(&bound(c), &text(&drafts[0], "lot_no")) else { return };
    let wide = lot_wide(drafts);
    let all = every(&choice);
    for d in drafts.iter_mut() {
        d.insert("nounyusaki".into(), json!(choice.delivery()));
        set_order_nos(d, &choice, wide.then_some(&all));
    }
    let first = &mut drafts[0];
    if wide || !first.get("pallet_width").is_some_and(crate::web::truthy) {
        return;
    }
    let (included, _) = choice.fields(None);
    if let Some(n) = choice.packages(&included) {
        first.insert("hatchu_suu".into(), json!(if n > 0 { n.to_string() } else { String::new() }));
    }
    if choice.orders.len() > 1 {
        let block = orders_block(&choice, &included, &text(first, "lot_no"));
        first.insert("orders".into(), block);
    }
}
fn orders_block(choice: &Choice, included: &[String], lot_no: &str) -> J {
    let or_none = |s: &str| if s.is_empty() { "納入先なし".to_string() } else { s.to_string() };
    let which = if choice.by_user { "ロット検索で選んだ" } else { "受注情報に出ている" };
    let items: Vec<J> = choice.orders.iter().map(|(no, to, n)| {
        let (count, picked) = (n.map_or("梱包数不明".into(), |n| format!("{n}梱包")), *no == choice.picked);
        json!({"order_no": no, "label": format!("{no}  {}  {count}{}", or_none(to), if picked { "  ← 納入先のオーダー" } else { "" }), "packages": n, "picked": picked, "checked": included.contains(no)})
    }).collect();
    json!({
        "lead": format!("このロット({lot_no})はオーダーが {}件あります。同じ資材で一緒に送るオーダーにチェックを付けてください。発注数はチェックしたオーダーの梱包数の合計です(手で直すこともできます)。納入先は{which}オーダー {}({})です。倉庫の一覧には、含めたオーダーと含めなかったオーダーが出ます。", choice.orders.len(), choice.picked, or_none(choice.delivery())),
        "reason": if choice.orders.iter().all(|o| o.2.is_some()) { String::new() } else { format!("梱包数を計算できません({})。発注数は手で入れてください。", choice.reason) },
        "items": items,
    })
}

// ------------------------------------------------------------------ 在庫を充てる
fn draft_pallet(draft: &Order) -> Option<(Value, Value)> {
    if is_ex(draft) {
        return None;
    }
    let side = |k: &str| {
        let v = ws::from_json(draft.get(k)?);
        py_float(&v.py_str()).is_some_and(|f| f > 0.0).then(|| sr::size(&v))
    };
    Some((side("pallet_width")?, side("pallet_length")?))
}
/// 整数で打った数だけ
fn whole(v: Option<&J>) -> Option<i64> {
    let f = py_float(&pt_biz::pyjson::py_str_plain(v?))?;
    (f.fract() == 0.0).then_some(f as i64)
}
fn stock_view(conn: &Connection, draft: &Order, qty: Option<&J>) -> Option<J> {
    let (w, l) = draft_pallet(draft)?;
    let found = sr::offer(conn, &w, &l);
    let total = found.total();
    if total == 0 {
        return None;
    }
    let places = found.places.iter().map(|p| format!("{} に {}台", p.position, p.free)).collect::<Vec<_>>().join("・");
    let mut v = json!({"total": total, "ask": format!("※在庫があります: {}×{} が {places}(計 {total}台)。在庫分を発注数から引きますか?", w.py_str(), l.py_str()), "use": 0, "before": null, "after": null, "change": "", "why": "", "used_text": "", "takes": []});
    let Some(qty) = whole(qty).filter(|q| *q > 0) else {
        v["why"] = json!("発注数を入れてから「在庫分を引く」を押してください。");
        return Some(v);
    };
    let n = total.min(qty);
    let (takes, after) = (sr::plan(&found, n), qty - n);
    (v["use"], v["before"], v["after"], v["change"]) = (json!(n), json!(qty), json!(after), json!(format!("発注数 {qty} → {after}")));
    v["takes"] = takes.iter().map(|t| json!({"position": t.position, "count": t.count})).collect();
    v["used_text"] = json!(format!("在庫から {n}台 使います({})。「倉庫へ送信」を押すと発注数 {after} で送り、倉庫へのコメントを1件付け、簡易在庫の図のその置き場に「持出」の印を付けます。{}", sr::describe(&takes), if after == 0 { "在庫で全部まかなえるので、倉庫には発注数 0 で知らせます。" } else { "" }));
    Some(v)
}

// ------------------------------------------------------------------ 送る
/// 打たれた行を確かめる。Err は (欄, 理由)
fn checked(raw: &Order) -> Result<Order, (&'static str, String)> {
    let ex = is_ex(raw);
    let body = Body(raw.clone());
    let mut o: Order = FIELDS.iter().map(|f| (f.1.to_string(), json!(strip(&body.text(f.1))))).collect();
    let blank = |o: &Order, k: &str| o[k] == "";
    for (label, k, required, ..) in FIELDS {
        if required && blank(&o, k) && !(ex && EX_BLANK.contains(&k)) {
            return Err((k, format!("{label}を入れてください")));
        }
    }
    for (label, k, _, number, _) in FIELDS {
        if number && !blank(&o, k) && py_float(o[k].as_str().unwrap_or("")).is_none() {
            return Err((k, format!("{label}は数字で入れてください")));
        }
    }
    for (_, k, _, number, _) in FIELDS {
        if number && blank(&o, k) && !(ex && EX_BLANK.contains(&k)) {
            o.insert(k.into(), json!("0"));
        }
    }
    o.insert("is_ex_order".into(), json!(ex));
    Ok(o)
}
/// 画面を出したあとで下書きが作り直されていないか
fn stale(orders: &[Order], held: &[Order]) -> Option<String> {
    for (i, (sent, now)) in orders.iter().zip(held).enumerate() {
        for (k, label) in [("hatchu_code", "発注コード"), ("tani", "単位"), ("hinmei", "品名")] {
            let (a, b) = (text(sent, k), text(now, k));
            if a != b {
                let (row, or) = (if orders.len() > 1 { format!("{}行目の", i + 1) } else { String::new() }, |s: String| if s.is_empty() { "---".into() } else { s });
                return Some(format!("マスタが変わったので、下書きを作り直しました({row}{label} {} → {})。画面を読み直したので、確かめてから送ってください。", or(a), or(b)));
            }
        }
    }
    None
}
/// 同じロットの送信済みがあれば、訊く中身を返す
fn ask_duplicate(c: &Ctx, orders: &[Order]) -> Option<Reply> {
    let mut seen: Vec<String> = Vec::new();
    for lot in orders.iter().map(|o| text(o, "lot_no")) {
        if seen.contains(&lot) {
            continue;
        }
        let ask = |title: &str, lead: String, why: String, ok: &str, fields: Vec<J>| json!({"title": title, "lead": format!("{lead}同じものをもう一度送ると、二重発注になります。"), "why": why, "ok": ok, "compact": true, "fields": fields});
        let (message, ask) = match ws::already_sent(&c.conn, &lot, true) {
            Ok(sent) if sent.is_empty() => {
                seen.push(lot);
                continue;
            }
            Ok(sent) => {
                log::info(NAME, &format!("同じロットの送信済みがあるので確かめます: LotNo={lot} {}件", sent.len()));
                let s = |v: &J| v.as_str().unwrap_or("").to_string();
                let mut fields: Vec<J> = sent.iter().take(SENT_SHOWN).map(|i| {
                    let qty = if s(&i["qty"]).is_empty() { "---".into() } else { s(&i["qty"]) };
                    json!({"label": i["registered"], "value": format!("{}\u{3000}発注数:{qty}{}", s(&i["hinmei"]), if i["confirmed"] == true { "\u{3000}[倉庫確認済]" } else { "" })})
                }).collect();
                if sent.len() > SENT_SHOWN {
                    fields.push(json!({"label": "ほか", "value": format!("{}件", sent.len() - SENT_SHOWN)}));
                }
                let (lead, n) = (api::same_lot_text(&lot, &sent), sent.len());
                let why = format!("取り消していない発注 {n}件 を新しい順に{}件まで出しています(ほかの端末で出した分も含みます)。追加の注文なら、そのまま送信してください。", n.min(SENT_SHOWN));
                (lead.clone(), ask("同じロットで発注しています", lead, why, "送信する(追加の注文)", fields))
            }
            Err(why) => (
                format!("このロット({lot})の送信済みの発注を確かめられませんでした。"),
                ask("同じロットの発注を確かめられません", format!("このロット({lot})をもう発注しているか、手元の記録を読めませんでした。"), format!("読めなかった理由: {why}。少し待ってから送り直すと確かめられることがあります。"), "確かめずに送信する", vec![]),
            ),
        };
        return Some(Reply::json(409, &json!({"error": {"code": "already_sent", "message": message}, "ask": ask})));
    }
    None
}
/// 送る受注番号と納入先を、いまのロットから入れ直す
fn set_orders(c: &Ctx, orders: &mut [Order], picked: Option<&J>) -> Option<Reply> {
    if is_ex(&orders[0]) {
        return None;
    }
    let d = bound(c);
    let choice = choice_for(&d, &text(&orders[0], "lot_no"))?;
    let all = every(&choice);
    let held = &d.work.orders;
    let included = if orders.len() > 1 && lot_wide(if held.is_empty() { orders } else { held }) {
        Some(all)
    } else if let Some(J::Array(list)) = picked {
        let list: Vec<String> = list.iter().map(pt_biz::pyjson::py_str_plain).collect();
        let stray: Vec<&str> = list.iter().filter(|o| !all.contains(o)).map(String::as_str).collect();
        if !stray.is_empty() {
            return Some(Reply::error_at(400, "invalid", &format!("このロットに無いオーダーです: {}。画面を開き直してください。", stray.join("・")), "orders"));
        }
        Some(list)
    } else {
        None
    };
    for o in orders {
        set_order_nos(o, &choice, included.as_deref());
        o.insert("nounyusaki".into(), json!(choice.delivery()));
    }
    None
}
fn stock_to_use(c: &Ctx, orders: &[Order], n: i64, from_draft: bool) -> Result<((Value, Value), Vec<Take>), Reply> {
    let drafts = c.desk().work.orders.clone();
    let size = if let [d] = &drafts[..] { draft_pallet(d) } else { None };
    let Some((w, l)) = size.filter(|_| from_draft && !is_ex(&orders[0])) else { return Err(Reply::error_at(400, "bad_stock", STOCK_ONLY_DRAFT, "hatchu_suu")) };
    let found = sr::offer(&c.conn, &w, &l);
    let total = found.total();
    if total < n {
        let before = whole(orders[0].get("hatchu_suu")).unwrap_or(0) + n;
        log::info(NAME, &format!("在庫が足りなくなっていたので送りませんでした: {}×{} 引く{n}台 / 使える{total}台", w.py_str(), l.py_str()));
        return Err(Reply::json(409, &json!({
            "error": {"code": "stock_changed", "field": "hatchu_suu", "message": format!("在庫が変わりました(ほかの端末が先に使った・払い出した)。いま使える在庫は {total}台 です。発注数を {before} に戻したので、もう一度確かめてから送ってください。")},
            "before": before, "stock": stock_view(&c.conn, &drafts[0], Some(&json!(before))),
        })));
    }
    let takes = sr::plan(&found, n);
    Ok(((w, l), takes))
}

fn send(c: &Ctx) -> Answer {
    let (hub, b) = (&c.app.hub, c.req.json());
    if !hub.can_order(&c.conn) {
        return Ok(Some(refuse(403, "not_orderer", access::not_orderer(&hub.who))));
    }
    let bad = |field: &str, message: String| Ok(Some(Reply::error_at(400, "invalid", &message, field)));
    let whole_body = [J::Object(b.0.clone())];
    let rows: &[J] = b.get("rows").and_then(J::as_array).filter(|r| !r.is_empty()).map_or(&whole_body, |r| r);
    let mut orders = Vec::new();
    for (i, raw) in rows.iter().enumerate() {
        match checked(raw.as_object().unwrap_or(&Map::new())) {
            Ok(o) => orders.push(o),
            Err((field, message)) => {
                let at = if rows.len() > 1 { format!("{}行目: ", i + 1) } else { String::new() };
                return Ok(Some(Reply::json(400, &json!({"error": {"code": "invalid", "message": format!("{at}{message}"), "field": field, "row": i}}))));
            }
        }
    }
    let from_draft = b.on("from_draft");
    let (held, working) = {
        let d = bound(c);
        (d.work.orders.clone(), strip(&d.work.lot_no).to_string())
    };
    if from_draft {
        if let Some(why) = stale(&orders, &held) {
            return Ok(Some(refuse(409, "draft_changed", why)));
        }
        if !held.first().is_some_and(|o| o.get("no_lot").is_some_and(crate::web::truthy)) {
            if working.is_empty() {
                return Ok(Some(Reply::error_at(400, "no_lot", "作業中のロットがありません。ロット検索でロットを開き直してから、資材選択でパレットを決め直してください。", "lot_no")));
            }
            if let Some(wrong) = orders.iter().map(|o| text(o, "lot_no")).find(|l| *l != working) {
                log::warn(NAME, &format!("下書きのLotNoが作業中と違います: {wrong} ≠ {working}"));
                return Ok(Some(Reply::error_at(400, "lot_mismatch", &format!("下書きのLotNoが作業中のロット({working})と違います。画面を開き直してください。"), "lot_no")));
            }
        }
    }
    let note = strip(&b.text_or("comment")).to_string();
    let long = note.chars().count();
    if long > oc::MAX_LENGTH {
        return bad("comment", format!("コメントは{}文字までです(いま{long}文字)。", oc::MAX_LENGTH));
    }
    hub.world.catch_up_or_go_on(ACTION, false, "送る前の確かめ");
    if !b.on("confirm_duplicate") {
        if let Some(r) = ask_duplicate(c, &orders) {
            return Ok(Some(r));
        }
    }
    if from_draft {
        if let Some(r) = set_orders(c, &mut orders, b.get("orders")) {
            return Ok(Some(r));
        }
    }
    let n = as_int(b.get("use_stock")).unwrap_or(0).max(0);
    let (mut notes, mut stock_note, mut reserve) = (vec![note], String::new(), None);
    if n > 0 {
        let qty = whole(orders[0].get("hatchu_suu")).filter(|_| orders.len() == 1);
        let Some(qty) = qty else { return bad("hatchu_suu", "発注数は整数で入れてください。".into()) };
        let (size, takes) = match stock_to_use(c, &orders, n, from_draft) {
            Ok(got) => got,
            Err(r) => return Ok(Some(r)),
        };
        orders[0].insert("stock_used".into(), json!(n));
        notes.push(sr::comment_text(&size.0, &size.1, &takes, qty + n, qty));
        stock_note = format!(" 在庫から {n}台 使います({})。簡易在庫の図に「持出」の印を付けました。", sr::describe(&takes));
        reserve = Some(json!({"size": [j(&size.0), j(&size.1)], "takes": takes.iter().map(|t| json!([t.position, t.count])).collect::<Vec<_>>()}));
    }
    let side = if c.app.mode() == MATERIAL { oc::SIDE_MATERIAL } else { oc::SIDE_FIELD };
    let asked = json!({"orders": orders, "terminal": hub.who.pc_name, "now": now_db_string(), "reserve": reserve, "comments": notes, "side": side});
    let got = api::ask(&c.conn, "orders", &asked, &writeback::Guards::default(), &mut writeback::new_op_id)?;
    if got["ok"] != true {
        return Ok(Some(Reply::json(422, &json!({"ok": false, "message": got["message"], "error": {"code": "rejected", "message": got["message"]}}))));
    }
    let nos = got["mgr_nos"].as_array().cloned().unwrap_or_default();
    log::info(NAME, &format!("発注を登録しました: 管理番号={}", got["mgr_nos"]));
    if from_draft {
        c.desk().work.drop_orders();
    }
    hub.world.push();
    let queued = !hub.world.shared_reachable();
    let mut message = got["message"].as_str().unwrap_or("").to_string();
    if queued {
        let rows = if nos.len() > 1 { format!("{}行まとめて", nos.len()) } else { String::new() };
        message = format!("発注を{rows}この端末に登録しましたが、共有フォルダに届かないため、まだ倉庫には届いていません。つながると自動で送ります(一覧に「未送信」と出ている間は届いていません)。");
        log::warn(NAME, &format!("共有フォルダが見えないため、発注を手元に預かりました: 管理番号={}", got["mgr_nos"]));
    }
    message += &stock_note;
    if queued {
        message += " 共有フォルダに届かないため、作業予定ラインには自動で入れていません(あとで手で入れてください)。";
    } else {
        let planned = auto_plan(c, &orders);
        if !planned.is_empty() {
            message += &format!(" {planned}");
            hub.world.push();
        }
    }
    yes(json!({"ok": true, "message": message, "queued": queued, "mgr_no": nos.first(), "mgr_nos": nos}))
}

// ------------------------------------------------------------------ 作業予定ライン
fn or_working(c: &Ctx, lot_no: String) -> String {
    if lot_no.is_empty() { c.desk().work.lot_no.clone() } else { lot_no }
}
/// 拠点のうち、ラインの呼び名の物と、そうでない物
fn plan_lines(c: &Ctx) -> (Vec<String>, Vec<String>) {
    use pt_biz::settings::base_key;
    let bases = locations::base_point_names(&c.conn, &c.app.hub.plan());
    let has = |all: &[String], name: &str| all.iter().any(|b| base_key(b) == base_key(name));
    let official: Vec<String> = access::OFFICIAL.iter().map(|o| o.to_string()).collect();
    (official.iter().filter(|o| has(&bases, o)).cloned().collect(), bases.iter().filter(|b| !has(&official, b)).cloned().collect())
}
fn choice_of(line: &str, lines: &[String]) -> String {
    lines.iter().find(|l| lot_plans::line_key(l) == lot_plans::line_key(line)).cloned().unwrap_or_default()
}
/// 条件表で決まるライン(選べなければ空)と、その説明
fn suggest(c: &Ctx, lot: &str, lines: &[String]) -> (String, String) {
    let d = work_lines::decide(&c.conn, lot, &c.app.hub.world.sync.sites.master());
    if d.line.is_empty() {
        return (String::new(), d.why);
    }
    let choice = choice_of(&d.line, lines);
    if choice.is_empty() {
        return (choice, format!("条件表では {0}(グループ「{1}」)ですが、{0} は作業予定ラインの選択肢(拠点)にありません。", d.line, d.group));
    }
    let note = format!("条件表で {choice}(グループ「{}」)に決まります。", d.group);
    (choice, note)
}
fn leader_why(c: &Ctx) -> String {
    let hub = &c.app.hub;
    if access::is_leader(&hub.rules(&c.conn), &hub.who) {
        return String::new();
    }
    format!("作業予定ラインを送れるのは作業長の端末だけです。{} を作業長にするには、アクセス権限のこの端末の行の「権限」に「作業長」(または Administrator)と書きます。", hub.who.label())
}
fn plan_state(c: &Ctx, lot_no: &str) -> Result<J, String> {
    let lot = lot_plans::normalize_lot(lot_no);
    let plan = if lot.is_empty() { None } else { lot_plans::current(&c.conn, &lot)? };
    let done = if lot.is_empty() || plan.is_some() { None } else { lot_plans::last_done(&c.conn, &lot)? };
    let (lines, others) = plan_lines(c);
    let note = if lines.is_empty() {
        format!("拠点にラインの呼び名({})がありません。BoardMaster のデータラベルに「拠点L-1」のように書くと選べます。", access::OFFICIAL.join(" / "))
    } else if !others.is_empty() {
        format!("拠点 {} はアクセス権限のラインの呼び名({})ではないので出していません(入れてもどの端末にも届きません)。", others.join("・"), access::OFFICIAL.join(" / "))
    } else {
        String::new()
    };
    let (line, why) = if lot.is_empty() || plan.is_some() { Default::default() } else { suggest(c, &lot, &lines) };
    let refused = leader_why(c);
    Ok(json!({
        "lot_no": lot, "suggested_line": line, "suggest_note": why, "can_send": refused.is_empty(), "send_why": refused, "plan": plan.as_ref().map(|p| p.to_json()), "done": done.map(|p| p.to_json()),
        "selected_line": plan.as_ref().map_or(String::new(), |p| choice_of(&p.line, &lines)), "lines": lines, "lines_note": note, "unsent": plan.is_some_and(|p| lot_plans::unsent(&c.conn, &p.plan_id)),
    }))
}
fn summary(c: &Ctx, lot_no: &str) -> String {
    let work = &c.desk().work;
    let same = lot_plans::normalize_lot(&work.lot_no) == lot_plans::normalize_lot(lot_no);
    let (w, l) = work.product;
    if same && w != 0 && l != 0 { format!("製品 {w}×{l}") } else { String::new() }
}
fn with_by<T>(c: &Ctx, work: impl FnOnce(&mut lot_plans::By) -> T) -> T {
    let who = &c.app.hub.who;
    work(&mut lot_plans::By { terminal: &who.pc_name, sender: &who.login_id, now: &now_db_string(), new_id: &mut writeback::new_op_id })
}
/// 送った発注のロットを、条件表のラインの予定に入れる。入れた分の一言
fn auto_plan(c: &Ctx, orders: &[Order]) -> String {
    let (lines, _) = plan_lines(c);
    let mut lots: Vec<String> = Vec::new();
    for lot in orders.iter().map(|o| text(o, "lot_no")).filter(|l| !l.is_empty()).map(|l| lot_plans::normalize_lot(&l)) {
        if !lots.contains(&lot) {
            lots.push(lot);
        }
    }
    let one = |lot: &str| -> Result<Option<String>, String> {
        if lot_plans::current(&c.conn, lot)?.is_some() || lot_plans::last_done(&c.conn, lot)?.is_some() {
            return Ok(None);
        }
        let (choice, note) = suggest(c, lot, &lines);
        if choice.is_empty() {
            log::info(NAME, &format!("作業予定ラインに自動で入れませんでした(Lot {lot}): {note}"));
            return Ok(None);
        }
        let head = summary(c, lot);
        let r = with_by(c, |by| lot_plans::send(&c.conn, lot, &choice, strip(&format!("{head} 自動(条件表)")), by))?;
        Ok((r.ok && r.changed).then(|| format!("Lot {lot} を作業予定ライン {choice} に自動で入れました。")))
    };
    let said: Vec<String> = lots.iter().filter_map(|lot| one(lot).unwrap_or_else(|m| {
        log::warn(NAME, &format!("作業予定ラインに自動で入れられませんでした(Lot {lot}): {m}"));
        None
    })).collect();
    said.join(" ")
}
fn plan_send(c: &Ctx) -> Answer {
    let b = c.req.json();
    let (lot, line) = (or_working(c, b.text_or("lot_no")), b.text_or("line"));
    let why = leader_why(c);
    if !why.is_empty() {
        return Ok(Some(refuse(403, "not_leader", why)));
    }
    let (lines, _) = plan_lines(c);
    let choice = choice_of(&line, &lines);
    if !line.is_empty() && choice.is_empty() {
        return Ok(Some(refuse(400, "no_line", format!("{line} は選べるラインにありません({})。", lines.join(" / ")))));
    }
    let head = summary(c, &lot);
    let r = with_by(c, |by| lot_plans::send(&c.conn, &lot, if line.is_empty() { "" } else { &choice }, &head, by))?;
    if !r.ok {
        return Ok(Some(refuse(400, &r.reason, &r.message)));
    }
    if r.changed {
        c.app.hub.world.push();
    }
    plan_said(c, &lot, &r.message)
}
fn plan_cancel(c: &Ctx) -> Answer {
    let lot = or_working(c, c.req.json().text_or("lot_no"));
    let why = leader_why(c);
    if !why.is_empty() {
        return Ok(Some(refuse(403, "not_leader", why)));
    }
    let r = with_by(c, |by| lot_plans::cancel(&c.conn, &lot, by))?;
    if !r.ok {
        return Ok(Some(refuse(409, &r.reason, &r.message)));
    }
    c.app.hub.world.push();
    plan_said(c, &lot, &r.message)
}
fn plan_said(c: &Ctx, lot: &str, message: &str) -> Answer {
    let mut v = plan_state(c, lot)?;
    v["message"] = json!(message);
    yes(v)
}
