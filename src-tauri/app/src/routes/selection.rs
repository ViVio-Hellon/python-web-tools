//! 資材選択と帳票(元: `app/routes/selection.py`)
use pt_biz::access::FIELD;
use pt_biz::pynum::{strip, Value};
use pt_biz::reports::{self, escape, print_bar};
use pt_biz::sqlite_toolkit::{now_db_string, select, utf8};
use pt_biz::{cut_requests, log, pyjson, writeback};
use serde_json::{json, Map, Value as J};

use super::Answer;
use crate::world::ACTION;
use crate::frame::Ctx;
use crate::sel::{self, outputs, view, Desk, Op};
use crate::web::{to_int, Body, Reply};

const NAME: &str = "app.routes.selection";
const PLAN_NOTE: &str = "用紙は A4横 です。印刷ダイアログで向きと余白を確認してください。";

fn bad(code: &str, message: &str) -> Answer {
    Ok(Some(Reply::error(400, code, message)))
}
/// いまの状態 + 足す分
fn state(c: &Ctx, d: &mut Desk, status: u16, extra: J) -> Answer {
    let mut v = d.state(c.env());
    if let (Some(v), J::Object(extra)) = (v.as_object_mut(), extra) {
        v.extend(extra);
    }
    Ok(Some(Reply::json(status, &v)))
}
fn said(c: &Ctx, d: &mut Desk, message: impl Into<String>) -> Answer {
    state(c, d, 200, json!({"message": message.into()}))
}
/// 操作の結果。断りは、画面に状態を添えて返す(入力の誤りだけは理由だけ)
fn done(c: &Ctx, d: &mut Desk, r: Op) -> Answer {
    let status = match r.reason {
        _ if r.ok => 200,
        sel::NEEDS_SIZES | sel::NO_CANDIDATES | sel::NOT_FOUND => 422,
        sel::DENIED => 403,
        sel::FAILED => 500,
        _ => return bad(r.reason, &r.message),
    };
    state(c, d, status, json!({"message": r.message, "notes": r.notes}))
}
fn size_of(b: &Body, w: &str, l: &str) -> Option<(i64, i64)> {
    Some((b.int(w)?, b.int(l)?))
}
fn trimmed(b: &Body, w: &str, l: &str) -> [String; 2] {
    [strip(&b.text(w)).into(), strip(&b.text(l)).into()]
}
fn typed(b: &Body) -> (String, String) {
    (b.text("product_width"), b.text("product_length"))
}

/// 画面の行の番号。取り込みで番号が変わっていたら、発注コードで引き直す
pub fn row_id(c: &Ctx, b: &Body, size: (i64, i64)) -> Option<i64> {
    let id = b.int("id");
    let (code, symbol) = (b.text_or("code"), b.text_or("symbol"));
    let (code, symbol) = (strip(&code), strip(&symbol));
    if code.is_empty() {
        return id;
    }
    let find = |by: &str, v: Value| -> Vec<i64> {
        let text = |v: &Value| strip(&v.text_or_empty()).to_string();
        select(&c.conn, &format!("SELECT 管理番号, 幅, 丈, 記号, コード FROM PalletMaster WHERE {by} = ?"), &[v], &utf8).unwrap_or_default().iter()
            .filter(|r| (r.get("幅"), r.get("丈")) == (&size.0.into(), &size.1.into()) && text(r.get("記号")) == symbol && text(r.get("コード")) == code)
            .filter_map(|r| if let Value::Int(n) = r.get("管理番号") { Some(*n) } else { None }).collect()
    };
    if id.is_some_and(|id| id != 0 && !find("管理番号", id.into()).is_empty()) {
        return id;
    }
    match find("TRIM(コード)", code.into())[..] {
        [one] => {
            log::info(NAME, &format!("画面の行の番号 {id:?} が古かったので、発注コード {code} で引き直しました({one})"));
            Some(one)
        }
        _ => id,
    }
}

pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    match (method, parts) {
        ("GET", ["selection"]) => page(c),
        ("GET", ["api", "selection", "state"]) => state(c, &mut bound(c), 200, json!({})),
        ("GET", ["report", name]) => report(c, name),
        ("POST", ["api", "selection", "report", "cut-request", "send"]) => send_cut(c),
        ("POST", ["api", "selection", "report", name, "edits"]) => {
            if ![outputs::LABEL, outputs::CUT].contains(name) {
                return Ok(Some(Reply::error(404, "not_found", &format!("知らない帳票です: {name}"))));
            }
            let b = c.req.json();
            let Some(J::Object(edits)) = b.get("edits") else { return bad("bad_edits", "直した内容が読めませんでした。") };
            bound(c).set_edits(name, clean(edits));
            Ok(Some(Reply::json(200, &json!({"ok": true, "message": "保存しました"}))))
        }
        ("POST", ["api", "selection", rest @ ..]) => post(c, rest),
        _ => Ok(None),
    }
}
/// 使う前に、マスタの直しを映した状態
pub fn bound<'a>(c: &Ctx<'a>) -> std::sync::MutexGuard<'a, Desk> {
    let mut d = c.desk();
    d.bind(c.env());
    d
}
/// その表を直せない理由。見る前に、選んでいる物をいまのマスタに合わせておく(Python の `can_edit` と同じ順)
pub(super) fn barred(c: &Ctx, table: &str) -> Option<String> {
    drop(bound(c));
    crate::master::refused(c.env(), table)
}
fn clean(edits: &Map<String, J>) -> sel::Edits {
    edits.iter().filter(|(k, _)| !k.is_empty()).map(|(k, v)| (k.clone(), pyjson::py_str_plain(v))).collect()
}

fn page(c: &Ctx) -> Answer {
    let (v, s) = {
        let mut d = bound(c);
        let v = d.view(c.env());
        let s = view::public(v.clone());
        (v, s)
    };
    c.page("selection.html", "selection", json!({"view": v, "state": s, "columns": view::pallet_columns(), "board_columns": view::board_columns(), "selected_columns": view::selected_columns(), "pending": []})).map(Some)
}

fn post(c: &Ctx, what: &[&str]) -> Answer {
    let (e, b) = (c.env(), c.req.json());
    let mut guard = bound(c);
    let d = &mut *guard;
    let size = size_of(&b, "width", "length");
    match what {
        ["pallet", "apply"] => match d.apply_pallet(&b.text("width"), &b.text("length")) {
            Err((m, _)) => bad("bad_size", &m),
            Ok(m) => said(c, d, m),
        },
        ["pallet", "pick"] => {
            let Some(size) = size else { return bad("bad_size", "一覧から行を選んでください。") };
            let (r, _) = d.decide(e, size, &b.text("symbol"), row_id(c, &b, size), typed(&b));
            if r.ok { said(c, d, r.message) } else { done(c, d, r) }
        }
        ["pallet", "list"] => {
            d.list_mode = sel::LIST_LIVE;
            d.live_product = trimmed(&b, "product_width", "product_length");
            d.live_pallet = trimmed(&b, "pallet_width", "pallet_length");
            state(c, d, 200, json!({}))
        }
        ["pallet", "search"] => search(c, d, &b),
        ["lid", "pick"] => {
            let Some(size) = size else { return bad("bad_size", "一覧から蓋(単位が枚の行)を選んでください。") };
            let r = d.pick_lid(e, size, &b.text("symbol"), row_id(c, &b, size));
            if !r.ok {
                return done(c, d, r);
            }
            d.prepare_draft(e);
            said(c, d, r.message)
        }
        ["lid", "clear"] => {
            let r = d.drop_lid();
            d.prepare_draft(e);
            said(c, d, r.message)
        }
        ["product", "apply"] => match d.apply_product(&b.text("width"), &b.text("length"), false) {
            Err((m, why)) if why == pt_biz::pallets::BAD_INPUT => bad("bad_size", &m),
            Err((m, _)) => Ok(Some(Reply::error(422, "cannot_set", &m))),
            Ok((m, rotated)) => {
                if d.bare {
                    d.reload_materials(e);
                }
                state(c, d, 200, json!({"message": m, "rotated": rotated}))
            }
        },
        ["clear"] => {
            let gone = d.start_over(e);
            d.work.forget_lot();
            let modes = if gone.is_empty() { String::new() } else { format!("(モードも外しました: {})", gone.join("・")) };
            said(c, d, format!("ロット・パレット・製品サイズを外し、何も選んでいない状態に戻しました{modes}。ロット検索からロットを選び直してください"))
        }
        ["toggle", name] => match d.toggle(e, name) {
            None => bad("bad_toggle", &format!("知らない切り替えです: {name}")),
            Some(true) if *name == "ex_only" && !d.is_ex => said(c, d, "EXオンリーはEX受注のロットでのみ効きます"),
            Some(_) => state(c, d, 200, json!({})),
        },
        ["1p0113", "force"] => run(c, d, |d| d.force_1p0113(e)),
        ["protec", "force"] => run(c, d, |d| d.force_protec_mode(e)),
        ["1p0113", "qty"] => match b.int("qty") {
            None => Ok(Some(Reply::error_at(400, "bad_qty", "数量は数字で入力してください。", "qty"))),
            Some(n) => run(c, d, |d| d.set_qty(e, n)),
        },
        ["1p0113", "size"] => {
            let size = if b.on("reset") {
                let lot = d.lot.as_ref().map_or((0, 0), |r| (r.lot.size.1 as i64, r.lot.size.2 as i64));
                if lot.0 <= 0 || lot.1 <= 0 {
                    return Ok(Some(Reply::error(422, "no_lot_size", "ロットの寸法がありません(仕掛台帳に無いか、使えない値です)。幅・丈を打ち込んでください。")));
                }
                lot
            } else {
                let Some(size) = size else { return Ok(Some(Reply::error_at(400, "bad_size", "幅・丈は数字で入れてください。", "width"))) };
                size
            };
            run(c, d, |d| d.set_bare_size(e, size))
        }
        ["board-type"] => run(c, d, |d| d.set_board_type(e, &b.text("board_type"))),
        ["boards", "auto-select"] => run(c, d, |d| d.auto_select_boards(e)),
        ["boards", "add"] => {
            let Some(n) = b.int("count") else { return Ok(Some(Reply::error_at(400, "bad_count", "枚数は数字で入力してください。", "count"))) };
            let Some(size) = size else { return bad("bad_size", "ボードを一覧から選んでください。") };
            run(c, d, |d| d.add_board(e, &b.text("category"), size, n))
        }
        ["boards", "remove"] => match b.int("index") {
            None => bad("bad_index", "外す行を選んでください。"),
            Some(i) => run(c, d, |d| d.remove_board(&b.text("category"), i)),
        },
        ["boards", "place"] => run(c, d, Desk::place_boards),
        ["boards", "use"] => run(c, d, |d| d.record_usage(e)),
        ["boards", "candidate"] => run(c, d, |d| d.change_candidate(e)),
        ["boards", "clear"] => run(c, d, Desk::clear_boards),
        ["angles", "auto"] => run(c, d, |d| d.auto_select_angles(e)),
        ["angles", "add"] => match b.int("length") {
            None => bad("bad_length", "追加するアングルを選んでください。"),
            Some(n) => run(c, d, |d| d.add_angle(e, n)),
        },
        ["angles", "remove"] => match b.int("index") {
            None => bad("bad_index", "外すアングルを選んでください。"),
            Some(i) => run(c, d, |d| d.remove_angle(i)),
        },
        ["angles", "draw"] => run(c, d, Desk::draw_angles),
        ["auth"] => run(c, d, |d| d.authenticate(e, &b.text("password"))),
        ["pattern", "save"] => run(c, d, |d| d.save_pattern(e)),
        ["pattern", "load"] => match b.int("id") {
            None => bad("bad_id", "読み込むパターンを選んでください。"),
            Some(id) => run(c, d, |d| d.load_pattern(e, id, b.get("was"))),
        },
        ["pattern", "delete"] => match b.int("id") {
            None => bad("bad_id", "削除するパターンを選んでください。"),
            Some(id) => run(c, d, |d| d.delete_pattern(e, id, b.get("was"))),
        },
        ["map"] => {
            let items = d.map_items();
            if items.is_empty() {
                return Ok(Some(Reply::error(422, "no_selection", "先にボードかアングルを決めてください。")));
            }
            let n = items.len();
            d.work.set_map_items(items);
            Ok(Some(Reply::json(200, &json!({"ok": true, "count": n, "next": "/layout"}))))
        }
        ["stock"] => {
            if !sel::is_set(&d.palette) {
                return Ok(Some(Reply::error(422, "no_pallet", "先にパレットを決めてください。")));
            }
            let (w, l) = (d.palette.width, d.palette.length);
            d.work.set_stock_size((w, l));
            Ok(Some(Reply::json(200, &json!({"ok": true, "width": w, "length": l, "next": "/inventory"}))))
        }
        ["send"] => {
            if let Some(r) = d.send_refusal(e) {
                return state(c, d, 422, json!({"message": r.message}));
            }
            let orders = d.build_orders();
            let n = orders.len();
            d.work.set_orders(orders);
            log::info(NAME, &format!("倉庫送信の下書きを {n} 行 渡しました"));
            state(c, d, 200, json!({"message": format!("倉庫連携へ {n} 行 渡しました"), "sent": n, "next_url": "/warehouse"}))
        }
        _ => Ok(None),
    }
}
fn run(c: &Ctx, d: &mut Desk, work: impl FnOnce(&mut Desk) -> Op) -> Answer {
    let r = work(d);
    done(c, d, r)
}

fn search(c: &Ctx, d: &mut Desk, b: &Body) -> Answer {
    let e = c.env();
    let [w, l] = trimmed(b, "product_width", "product_length");
    if w.is_empty() || l.is_empty() {
        let pallet = trimmed(b, "pallet_width", "pallet_length");
        if pallet.iter().all(|t| t.is_empty()) {
            return state(c, d, 422, json!({"message": "パレット幅またはパレット丈を入れてください(製品サイズが空のときは、パレットの寸法で探します)", "found": false}));
        }
        d.list_mode = sel::LIST_DIRECT;
        d.direct = pallet;
        return state(c, d, 200, json!({"direct": true, "message": "製品サイズが空なので、パレット寸法で直接検索しました"}));
    }
    d.forget_stack_dir();
    let got = d.auto_pallet(e, (&w, &l));
    let size = (to_int(&w), to_int(&l));
    if size.0 != 0 && size.1 != 0 {
        d.work.product = size;
        d.list_mode = sel::LIST_PRODUCT;
    }
    if !got.ok {
        return state(c, d, 422, json!({"message": got.message, "found": false}));
    }
    d.stack_dir = got.stack_dir.clone();
    let size = (got.width, got.length);
    let _ = d.apply_pallet(&size.0.to_string(), &size.1.to_string());
    let picked = d.pick_row(e, size, &got.symbol, Some(got.row_id).filter(|id| *id != 0));
    if !picked.ok {
        log::warn(NAME, &format!("自動選定した {}×{} {} を一覧から引けませんでした: {}", size.0, size.1, got.symbol, picked.message));
    }
    let note = d.settle_product(typed(b), got.rotated);
    d.prepare_draft(e);
    log::info(NAME, &format!("パレット自動選定: {}×{} ({})", size.0, size.1, got.pass_label));
    state(c, d, 200, json!({"found": true, "message": format!("{}: {}×{}{note}", got.message, size.0, size.1), "rotated": got.rotated, "selected": {"width": size.0, "length": size.1}, "thickness_warning": got.needs_thickness_warning}))
}

// ------------------------------------------------------------------ 帳票
fn problem(message: &str, status: u16) -> Answer {
    let html = format!("<!doctype html><html lang=\"ja\"><head><meta charset=\"utf-8\"><title>帳票を出せません</title><style>body{{font-family:'Meiryo UI',sans-serif;margin:40px;line-height:1.8}}p{{font-size:15px}}button{{font:inherit;padding:8px 16px;margin-top:16px}}</style></head><body><h1>帳票を出せません</h1><p>{}</p><button type=\"button\" onclick=\"window.close()\">閉じる</button></body></html>", escape(message));
    Ok(Some(Reply::html(status, html)))
}
fn report(c: &Ctx, name: &str) -> Answer {
    let len_cut = c.req.arg_or("use_len_cut", "1") != "0";
    let built = {
        let mut guard = bound(c);
        let d = &mut *guard;
        let refusal = match name {
            outputs::PLAN => d.plan_refusal(),
            outputs::LABEL => d.label_refusal(),
            outputs::CUT => d.cut_refusal(),
            _ => return problem(&format!("知らない帳票です: {name}"), 404),
        };
        if let Some(r) = refusal {
            return problem(&r.message, 422);
        }
        if name == outputs::PLAN {
            let v = d.view(c.env());
            d.ulog.strong("配置図を出力しました");
            drop(guard);
            let plan: J = ["upper", "lower", "angle", "view_box", "angle_view_box"].iter().map(|k| (k.to_string(), v["plans"][*k].clone())).collect::<Map<_, _>>().into();
            return c.page("plan_report.html", "", json!({"view": v, "plan": plan, "print_bar": print_bar(PLAN_NOTE, ""), "selected_columns": view::selected_columns()})).map(Some);
        }
        let built = if name == outputs::LABEL { d.build_label(c.env()).ok_or_else(|| sel::no("", sel::NOT_FOUND)) } else { d.build_cut(len_cut) };
        let built = match built {
            Ok(r) => r,
            Err(r) => return problem(&r.message, 422),
        };
        d.ulog.strong(format!("{} を出力しました", built.title));
        built
    };
    let token = match c.req.arg_or("t", "") {
        t if t.is_empty() => t,
        t => pt_biz::warehouse_api::quote(&t),
    };
    let edit = format!("/api/selection/report/{name}/edits{}", if token.is_empty() { String::new() } else { format!("?t={token}") });
    let send = if name == outputs::CUT && c.app.mode() == FIELD {
        format!("/api/selection/report/{name}/send?use_len_cut={}{}", if len_cut { "1" } else { "0" }, if token.is_empty() { String::new() } else { format!("&t={token}") })
    } else {
        String::new()
    };
    Ok(Some(Reply::html(200, reports::page(&built, &edit, &send))))
}

fn send_cut(c: &Ctx) -> Answer {
    if c.app.mode() != FIELD {
        return Ok(Some(Reply::error(403, "wrong_mode", "切断依頼を送れるのは現場モードだけです。")));
    }
    let b = c.req.json();
    let refused = |r: Op| Ok(Some(Reply::error(422, "refused", &r.message)));
    let (built, lot_no, summary) = {
        let mut d = bound(c);
        if let Some(J::Object(edits)) = b.get("edits").filter(|e| crate::web::truthy(e)) {
            d.set_edits(outputs::CUT, clean(edits));
        }
        if let Some(r) = d.cut_refusal() {
            return refused(r);
        }
        let built = match d.build_cut(c.req.arg_or("use_len_cut", "1") != "0") {
            Ok(r) => r,
            Err(r) => return refused(r),
        };
        let typed = d.edits_for(outputs::CUT).get("lot_no").map_or(String::new(), |t| strip(t).to_string());
        let lot_no = if typed.is_empty() { d.lot.as_ref().map_or(String::new(), |r| r.lot.lot_no.clone()) } else { typed };
        (built, lot_no, d.cut_summary())
    };
    let world = &c.app.hub.world;
    world.catch_up_or_go_on(ACTION, false, "切断依頼を送る前");
    let me = &c.app.hub.who.pc_name;
    let r = cut_requests::send(&c.conn, &built.to_send(), &lot_no, &summary, me, b.yes("replace"), b.yes("again"), &now_db_string(), &mut writeback::new_op_id)?;
    if !r.ok {
        let mut v = json!({"error": {"code": r.reason, "message": r.message}});
        if r.reason != "need_confirm" {
            return Ok(Some(Reply::json(422, &v)));
        }
        let was = cut_requests::get(&c.conn, &r.request_id)?;
        let mine = was.is_some_and(|w| w.state == cut_requests::SENT && pt_biz::access::same_id(strip(&w.terminal), strip(me)));
        v["error"]["retry"] = if mine { json!({"replace": true}) } else { json!({"again": true}) };
        return Ok(Some(Reply::json(409, &v)));
    }
    c.desk().ulog.strong(r.message.as_str());
    world.push();
    if !world.shared_reachable() {
        return Ok(Some(Reply::json(200, &json!({"ok": true, "queued": true, "id": r.request_id, "message": format!("切断依頼(Lot {lot_no})をこの端末に預かりましたが、共有フォルダに届かないため、まだ倉庫には届いていません。つながると自動で送ります。")}))));
    }
    Ok(Some(Reply::json(200, &json!({"ok": true, "message": format!("{}倉庫連携の「切断依頼」で状態を見られます。", r.message), "id": r.request_id}))))
}
