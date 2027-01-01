//! 設定(元: `app/routes/settings.py`)
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use pt_biz::access::{self, FIELD};
use pt_biz::imports::{Diag, Progress};
use pt_biz::local_db::{apply_schema, get_connection};
use pt_biz::logs::{self, Pattern};
use pt_biz::pyjson::py_str_plain;
use pt_biz::pynum::strip;
use pt_biz::settings::PwResult;
use pt_biz::source_db::SUFFIXES;
use pt_biz::sync_sources::where_written;
use pt_biz::table_bring as tb;
use pt_biz::{client_store, distribution as dist, log, lot_query, test_lots, work_lines};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::{lot, selection, Answer};
use crate::frame::Ctx;
use crate::jobs::Ended;
use crate::settings::{self as view, dist_env, Refusal, MAP_KEYS, TABS, TARGETS};
use crate::web::{truthy, Reply};
use crate::world::{World, SETTINGS};
use crate::{fs_browse, log_home, remote_stop, screens};

const NAME: &str = "app.routes.settings";
/// Python 側の出し方のまま(charset が2回付く)
const TEXT: &str = "text/plain; charset=utf-8; charset=utf-8";

fn yes(v: J) -> Answer {
    Ok(Some(Reply::json(200, &v)))
}
pub(super) fn no(status: u16, code: &str, message: &str) -> Answer {
    Ok(Some(Reply::error(status, code, message)))
}
/// 画面のまるごと。管理者かを見る前に、選んでいる物をいまのマスタに合わせておく
fn whole(c: &Ctx, fresh: bool) -> J {
    drop(selection::bound(c));
    view::state(c, fresh)
}
/// 保存したあとの、画面のまるごとと一言
fn said(c: &Ctx, message: &str, fresh: bool) -> Answer {
    let mut v = whole(c, fresh);
    v["message"] = json!(message);
    yes(v)
}
fn caught_up(c: &Ctx) {
    c.app.hub.world.catch_up_or_go_on(SETTINGS, false, "設定画面の前");
}
pub fn answer(c: &Ctx, method: &str, parts: &[&str]) -> Answer {
    let b = c.req.json();
    match (method, parts) {
        ("GET", ["settings"]) => page(c),
        ("GET", ["api", "fs", "list"]) => yes(fs_browse::browse(&c.app.conf.root, &c.req.arg_or("path", ""), c.req.arg("access").as_deref() == Some("1"))),
        ("GET", ["report", "import-diag"]) => diag_report(c),
        ("POST", ["api", "client-store"]) => {
            let set = b.get("set").and_then(J::as_object).cloned().unwrap_or_default();
            let drop: Vec<String> = b.get("delete").and_then(J::as_array).into_iter().flatten().filter_map(|k| k.as_str().map(String::from)).collect();
            yes(json!({"ok": true, "done": client_store::apply(&c.conn, &set, &drop, b.on("only_missing")).map_err(|e| e.to_string())?}))
        }
        ("GET", ["api", "settings", rest @ ..]) => get(c, rest),
        ("POST", ["api", "settings", rest @ ..]) => post(c, rest),
        _ => Ok(None),
    }
}
fn get(c: &Ctx, what: &[&str]) -> Answer {
    match what {
        ["state"] => yes(whole(c, c.req.arg("fresh").as_deref() == Some("1"))),
        ["work-lines"] => yes(lines(c)),
        ["nippou-done"] => yes(c.app.hub.world.nippou_last()),
        ["test-lots"] => tests(c, json!({})),
        ["remote-stop"] => yes(stop_state(c)),
        ["table-bring", "progress"] => yes(c.app.bring.progress()),
        ["table-bring", "plan"] => bring_plan(c),
        _ => Ok(None),
    }
}
fn post(c: &Ctx, what: &[&str]) -> Answer {
    let (b, hub) = (c.req.json(), &c.app.hub);
    let refuse = |r: Refusal| no(if r.0 == "need_password" { 403 } else { 400 }, r.0, &r.1);
    match what {
        ["save"] => match view::save(c, &b.0) {
            Ok(m) => {
                let mut keys: Vec<&str> = b.0.keys().map(String::as_str).collect();
                keys.sort();
                log::info(NAME, &format!("設定を保存しました: {}", keys.join(", ")));
                said(c, m, true)
            }
            Err(r) => refuse(r),
        },
        ["admin-password"] => {
            let admin = hub.admin_password();
            let salt: Vec<u8> = screens::hex(16).as_bytes().chunks(2).filter_map(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()).collect();
            let got: PwResult = if b.on("reset") { admin.reset(&b.text("current")) } else { admin.change(&b.text("current"), &b.text("new"), &b.text("confirm"), &salt) };
            if got.ok { said(c, &got.message, false) } else { no(400, &got.reason, &got.message) }
        }
        ["admin-auth"] => {
            let got = selection::bound(c).authenticate(c.env(), &b.text("password"));
            let admin = hub.revs.admin.load(Ordering::SeqCst);
            let mut v = json!({"admin": {"authenticated": admin}, "message": got.message, "auth": {"admin": admin, "epoch": hub.revs.auth.load(Ordering::SeqCst)}});
            if !got.ok {
                v["error"] = json!({"code": "denied", "message": got.message});
            }
            Ok(Some(Reply::json(if got.ok { 200 } else { 422 }, &v)))
        }
        ["distribution", how] => distribution(c, how),
        ["lot-filter", "delete"] => match lot_query::Browse::delete(&hub.settings, &b.text("name")) {
            Ok(m) => said(c, &m, false),
            Err((code, m)) => no(400, code, &m),
        },
        ["board-usage", "export"] => {
            let dir = match b.get("dir") {
                None | Some(J::Null) => "",
                Some(J::String(s)) => s.as_str(),
                Some(_) => return no(400, "bad_dir", "書き出し先はフォルダの道(文字)で指定してください"),
            };
            caught_up(c);
            match view::export_usage(c, dir) {
                Ok(m) => said(c, &m, false),
                Err(r) => refuse(r),
            }
        }
        ["import"] => import(c),
        ["import-diag", "save"] => diag_save(c),
        ["write-back"] => start(c, "write_back", "取り込み元へ反映", |w, conn, _| {
            let got = w.send_now(conn);
            Ok((got.ok(), got.summary()))
        }),
        ["recompute"] => start(c, "recompute", "適合範囲の再計算", |w, conn, _| {
            Ok(match w.sync.recompute_told(conn)? {
                Ok(m) => (true, m),
                Err(why) => (false, format!("適合範囲を再計算できませんでした。\n{why}")),
            })
        }),
        ["dedupe"] => {
            drop(selection::bound(c));
            if !hub.revs.admin.load(Ordering::SeqCst) {
                return no(403, "not_allowed", "--fix(重複を消す)には管理者認証が必要です。「パスワード」の面で認証してください。");
            }
            if let Some(why) = selection::barred(c, "") {
                return no(403, "not_allowed", &why);
            }
            if hub.world.sync.sites.find_material().is_none() {
                return no(422, "no_source", &hub.world.sync.sites.material_missing_why());
            }
            start(c, "dedupe", "--fix(重複を消す)", |w, conn, p| w.sync.fix(conn, p))
        }
        ["remote-stop", how @ ("start" | "clear")] => {
            let got = if *how == "start" { remote_stop::issue(c, &b.text("password"), &b.text("reason")) } else { remote_stop::clear(c, &b.text("password")) };
            let (Ok(m) | Err((_, m))) = &got;
            let mut v = json!({"message": m, "state": stop_state(c)});
            let Err((code, m)) = &got else { return yes(v) };
            v["error"] = json!({"code": code, "message": m});
            let status = match *code {
                remote_stop::PASSWORD | remote_stop::NOT_ADMIN => 403,
                remote_stop::ALREADY | remote_stop::NOT_ACTIVE => 409,
                _ => 422,
            };
            Ok(Some(Reply::json(status, &v)))
        }
        ["table-bring", "upload"] => {
            let name = c.req.arg_or("name", "");
            if name.is_empty() {
                return no(400, "no_file", "ファイルが届きませんでした");
            }
            match c.app.bring.save_upload(&c.app.conf.local, &name, &c.req.body, c.req.arg("size").and_then(|s| s.parse().ok())) {
                Ok(p) => yes(json!({"path": p.display().to_string()})),
                Err(why) => no(400, "bad_file", &why),
            }
        }
        ["table-bring"] | ["table-refresh"] => bring(c, what[0] == "table-refresh"),
        ["work-lines", "test"] => yes(work_lines::decide(&c.conn, &b.text_or("lot_no"), &hub.world.sync.sites.master()).to_json()),
        ["nippou-done"] => yes(hub.world.nippou_now(&c.conn)?),
        ["test-lots"] => match test_lots::create(&c.conn, &b.text_or("preset"), b.get("values").filter(|v| truthy(v)).unwrap_or(&json!({}))) {
            Ok(made) => {
                let t = |k: &str| made[k].as_str().unwrap_or("").to_string();
                tests(c, json!({"message": format!("テストロット {}({})を作りました", t("lot_no"), t("name")), "made": made}))
            }
            Err(m) => no(400, "test_lot", &m),
        },
        ["test-lots", "check"] => tests_check(c),
        ["test-lots", no_, "delete"] => match test_lots::delete(&c.conn, no_) {
            Ok(()) => tests(c, json!({"message": format!("テストロット {} を消しました", no_.to_uppercase())})),
            Err(m) => no(400, "test_lot", &m),
        },
        ["test-lots", no_, "open"] => {
            if c.app.mode() != FIELD {
                return no(403, "wrong_mode", "資材選択は現場モードの画面です。");
            }
            let id = no_.to_uppercase();
            let got = check_one(c, &id);
            if got["found"] != true {
                return no(404, "not_found", got["why"].as_str().unwrap_or(""));
            }
            yes(json!({"ok": true, "next": "/selection", "message": format!("Lot {id} を開きました({})", got["kind_label"].as_str().unwrap_or(""))}))
        }
        _ => Ok(None),
    }
}

// ------------------------------------------------------------------ 画面
fn page(c: &Ctx) -> Answer {
    let app = c.app;
    app.status.start(app);
    caught_up(c);
    let state = whole(c, false);
    let want = c.req.arg_or("tab", "");
    let tab = if TABS.iter().any(|t| t.0 == want) { want.as_str() } else { TABS[0].0 };
    let why = selection::barred(c, "");
    let master = json!({"can_edit": why.is_none(), "edit_why": why.unwrap_or_default(), "source_dir": app.hub.world.sync.sites.master().display().to_string(), "loaded": false, "source": "", "source_note": "", "source_why": "", "tables": [], "table": "", "query": "",
                        "columns": [], "page": null, "row_key": "__行", "message": ""});
    let rail = &state["rail_badge"];
    let t = |k: &str| rail[k].as_str().unwrap_or("").to_string();
    let badge = [t("text"), t("kind"), t("title")];
    let own = json!({"view": state, "master": master, "targets": TARGETS, "suffixes": SUFFIXES.join(" / "), "level_label": view::level_labels(), "tabs": TABS, "default_tab": tab, "storage": view::storage(app), "logs": log_home::state(&app.hub.world.sync.sites),
                     "tab_badges": state["tab_badges"], "source_state": state["source_state"], "state": state, "job_state": app.jobs.to_json()});
    c.page_with("settings.html", "settings", own, &[("settings", [&badge[0], &badge[1], &badge[2]])]).map(Some)
}
fn distribution(c: &Ctx, how: &str) -> Answer {
    let (b, env) = (c.req.json(), dist_env(c.app));
    let password = b.text("password");
    let got = match how {
        "export" => {
            let list = |k: &str| -> Option<Vec<String>> { b.get(k)?.as_array()?.iter().map(|x| x.as_str().map(String::from)).collect() };
            let (Some(items), Some(maps)) = (list("items"), list("maps")) else { return no(400, "bad_input", "入れる項目の形が違います。") };
            let refs = |v: &'_ [String]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            let (items, maps) = (refs(&items), refs(&maps));
            dist::export(&env, &password, &items.iter().map(String::as_str).collect::<Vec<_>>(), &maps.iter().map(String::as_str).collect::<Vec<_>>(), &MAP_KEYS)
        }
        "remove" => dist::remove(&env, &password),
        "reapply" => dist::reapply(&env, &password, &MAP_KEYS),
        _ => return Ok(None),
    };
    if got.ok {
        return said(c, &got.message, false);
    }
    no(match got.reason.as_str() { "need_password" => 403, "failed" => 500, _ => 400 }, &got.reason, &got.message)
}

// ------------------------------------------------------------------ 管理者以外停止・表を持ってくる
fn stop_state(c: &Ctx) -> J {
    let hub = &c.app.hub;
    let admin = access::is_admin(&hub.rules(&c.conn), &hub.who);
    let mut v = remote_stop::overview(&hub.world.sync.sites.master(), &hub.who, admin);
    v["administrator"] = json!(admin);
    v
}
/// 変換ツールのフォルダの覚え(設定の鍵)
const CONVERTER: &str = "converter_dir";
fn with_bring<T>(c: &Ctx, work: impl FnOnce(&tb::Env) -> T) -> T {
    let sites = &c.app.hub.world.sync.sites;
    let dest = sites.find_material();
    let saved = c.app.hub.settings.get(CONVERTER).filter(truthy).map_or(String::new(), |v| py_str_plain(&v));
    let diag = Diag { path: Some(sites.diag()), ..Diag::default() };
    work(&tb::Env { dest_why: if dest.is_none() { sites.material_missing_why() } else { String::new() }, dest_note: where_written(dest.as_deref(), sites.names()), dest, local: &c.app.conf.local, diag: &diag, converter: saved })
}
fn bring_plan(c: &Ctx) -> Answer {
    let path = c.req.arg_or("path", "");
    if let Some(folder) = c.req.arg("converter") {
        if let Some(why) = tb::Tool::converter_problem(&folder) {
            return yes(tb::plan_refused(&path, &why));
        }
        c.app.hub.settings.save(CONVERTER, json!(strip(&folder)));
    }
    yes(with_bring(c, |e| c.app.bring.plan(e, &path))?)
}
/// 表を足す・入れ替える。共有のマスタに書くので、マスタ管理と同じ関門を通す
fn bring(c: &Ctx, refresh: bool) -> Answer {
    let (b, hub) = (c.req.json(), &c.app.hub);
    drop(selection::bound(c));
    if !hub.revs.admin.load(Ordering::SeqCst) {
        return no(403, "need_auth", "管理者認証が必要です。この画面のパスワード欄で認証すると、そのまま続けます。");
    }
    if let Some(why) = selection::barred(c, "") {
        return no(403, "not_allowed", &why);
    }
    let Some(J::Array(tables)) = b.get("tables") else {
        return no(400, "bad_tables", if refresh { "入れ替える表の指定が正しくありません" } else { "持ってくる表の指定が正しくありません" });
    };
    let (path, tables): (String, Vec<String>) = (b.text("path"), tables.iter().map(py_str_plain).collect());
    let sync = &hub.world.sync;
    let (got, plan) = with_bring(c, |e| -> Result<_, String> {
        let got = if refresh {
            c.app.bring.refresh(e, &path, &tables, b.yes("empty_ok"), sync.guards(), &|t| sync.follow(&c.conn, e.dest.as_deref(), t))
        } else {
            c.app.bring.bring(e, &path, &tables)
        }?;
        Ok((got, c.app.bring.plan_after(e, &path)?))
    })?;
    let mut v = json!({"ok": got.ok, "message": got.message, "backup": got.backup, "plan": plan});
    if refresh {
        v["refreshed"] = got.refreshed.iter().map(|(n, b, a)| json!({"name": n, "before": b, "after": a})).collect();
        v["kept_old"] = got.kept_old.iter().map(|(n, o)| json!({"name": n, "old": o})).collect();
        v["appended"] = got.appended.iter().map(|(n, r, s)| json!({"name": n, "rows": r, "same": s})).collect();
        v["deduped"] = J::Object(got.deduped.iter().map(|(t, n)| (t.clone(), json!(n))).collect());
    } else {
        v["brought"] = got.brought.iter().map(|(n, r)| json!({"name": n, "rows": r})).collect();
    }
    if got.ok {
        return yes(v);
    }
    v["error"] = json!({"code": got.reason, "message": got.message});
    let status = match (got.reason, refresh) {
        (tb::NOTHING, _) => 400,
        (tb::EXISTS, false) | (tb::NEED_CONFIRM, true) => 409,
        _ => 422,
    };
    Ok(Some(Reply::json(status, &v)))
}

// ------------------------------------------------------------------ 裏で走らせる仕事
fn import(c: &Ctx) -> Answer {
    let b = c.req.json();
    let target = if b.get("target").is_some() { b.text("target") } else { "all".into() };
    let Some((key, label, _)) = TARGETS.iter().find(|t| t.0 == target) else { return no(400, "bad_target", "取り込む対象が正しくありません") };
    start(c, "import", label, move |w, conn, p| {
        let got = match *key {
            "master" => w.sync.import_master(conn, None, p),
            "lot" => w.sync.import_ledger(conn, p),
            _ => w.sync.import_all(conn, p),
        }?;
        Ok((got.ok(), got.summary()))
    })
}
fn start(c: &Ctx, kind: &str, label: &str, work: impl FnOnce(&World, &Connection, &dyn Progress) -> Ended + Send + 'static) -> Answer {
    let world = c.app.hub.world.clone();
    let got = c.app.jobs.start(kind, label, move |p| {
        let conn = get_connection(&world.db).map_err(|e| e.to_string())?;
        apply_schema(&conn)?;
        work(&world, &conn, p)
    });
    Ok(Some(match got {
        Ok(job) => Reply::json(202, &json!({"job": job.to_json()})),
        Err(job) => Reply::json(409, &json!({"error": {"code": "busy", "message": format!("{}を実行中です。終わってからもう一度押してください", job.label)}, "job": job.to_json()})),
    }))
}

// ------------------------------------------------------------------ 取り込みの記録
/// いちばん新しい記録(きょうの分、無ければこの端末の前の分)
fn latest_diag(c: &Ctx) -> Option<PathBuf> {
    let sites = &c.app.hub.world.sync.sites;
    let today = sites.diag();
    if today.exists() {
        return Some(today);
    }
    let here = logs::Source { folder: sites.logs(), new: true, pc: sites.pc.clone() };
    let old = logs::sources(&log_home::places(sites), false).into_iter().filter(|s| !s.new);
    [here].into_iter().chain(old).flat_map(|s| logs::files(&s, Pattern::Diag)).filter_map(|f| Some((f.0.metadata().ok()?.modified().ok()?, f.0))).max_by_key(|f| f.0).map(|f| f.1)
}
fn diag_report(c: &Ctx) -> Answer {
    let text = |status, body: String| Ok(Some(Reply::new(status, TEXT, body)));
    let Some(path) = latest_diag(c) else { return text(200, "まだ取り込みの記録がありません。\n取り込みを1回実行すると作られます(起動時の自動取り込みでも作られます)。\n".into()) };
    match std::fs::read(&path) {
        Ok(b) => text(200, String::from_utf8_lossy(&b).replace("\r\n", "\n")),
        Err(x) => text(500, format!("記録を読めません: {}\n{x}\n", path.display())),
    }
}
/// 同じ名前があれば `名前(2).拡張子` にする
pub(super) fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    std::iter::once(dir.join(name)).chain((2..).map(|n| dir.join(format!("{stem}({n}){ext}")))).find(|p| !p.exists()).unwrap_or_else(|| dir.join(name))
}
fn diag_save(c: &Ctx) -> Answer {
    let Some(path) = latest_diag(c) else { return no(404, "no_diag", "まだ取り込みの記録がありません。取り込みを1回実行すると作られます。") };
    let dir = c.app.hub.world.sync.sites.export();
    let target = unique_path(&dir, &path.file_name().unwrap_or_default().to_string_lossy());
    if let Err(x) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::copy(&path, &target)) {
        log::warn(NAME, &format!("取り込みの記録を書けません: {} → {}: {x}", path.display(), dir.display()));
        return no(500, "write_failed", &format!("書き出し先に書けません({}): {x}", dir.display()));
    }
    log::info(NAME, &format!("取り込みの記録を書き出しました: {}", target.display()));
    yes(json!({"ok": true, "path": target.display().to_string(), "message": format!("保存しました: {}", target.display())}))
}

// ------------------------------------------------------------------ 作業ライン・テストロット
fn lines(c: &Ctx) -> J {
    match work_lines::load(&c.app.hub.world.sync.sites.master()) {
        Err(why) => json!({"ok": false, "why": why, "groups": [], "info": {}}),
        Ok(t) => json!({"ok": true, "path": t.path.display().to_string(), "basis": t.basis(), "info": t.info.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<Map<_, _>>(),
                        "groups": t.groups.iter().map(|g| json!({"rank": g.rank, "name": g.name, "line": g.line, "vc_first": g.vc_first, "use_not": g.use_not, "cond": g.conds(""), "not_cond": if g.use_not { g.conds("除外_") } else { Map::new() }})).collect::<Vec<_>>()}),
    }
}
fn expect_label(key: &str) -> J {
    test_lots::data()["expect_label"].get(key).cloned().unwrap_or_else(|| json!(key))
}
fn tests(c: &Ctx, more: J) -> Answer {
    let d = test_lots::data();
    let list = |k: &str| d[k].as_array().cloned().unwrap_or_default();
    let presets: Vec<J> = list("presets").iter().map(|p| {
        let mut values = d["base"].as_object().cloned().unwrap_or_default();
        values.extend(p["values"].as_object().cloned().unwrap_or_default());
        json!({"key": p["key"], "label": p["label"], "expect": p["expect"], "expect_label": expect_label(p["expect"].as_str().unwrap_or("")), "note": p["note"], "values": values})
    }).collect();
    let fields: Vec<J> = list("fields").iter().map(|f| json!({"key": f[0], "label": f[1], "number": list("numbers").contains(&f[0])})).collect();
    let mut v = json!({"presets": presets, "fields": fields, "lots": test_lots::list(&c.conn)?, "field_mode": c.app.mode() == FIELD});
    for (k, x) in more.as_object().into_iter().flatten() {
        v[k] = x.clone();
    }
    yes(v)
}
/// テストロットを引いて資材展開し、資材選択がどのモードになるか見る
fn check_one(c: &Ctx, no: &str) -> J {
    let detail = lot::select(c, no);
    if detail["found"] != true {
        return json!({"lot_no": no, "found": false, "why": "ロットが見つかりません"});
    }
    let (kind, text) = {
        let mut d = selection::bound(c);
        d.work.expand();
        if d.bare {
            d.reload_materials(c.env());
        }
        let v = d.view(c.env());
        let t = |k: &str| v["banner"][k].as_str().unwrap_or("").to_string();
        (t("kind"), t("text"))
    };
    let kind = if text.is_empty() { "" } else { kind.as_str() };
    let badges: Vec<J> = detail["odr_badges"].as_array().into_iter().flatten().map(|b| b.get("text").cloned().unwrap_or_else(|| json!(""))).collect();
    json!({"lot_no": no, "found": true, "spec": detail.get("packaging_spec").map_or(String::new(), py_str_plain), "badges": badges, "kind": kind, "kind_label": expect_label(kind), "banner": text})
}
fn tests_check(c: &Ctx) -> Answer {
    if c.app.mode() != FIELD {
        return no(403, "wrong_mode", "特殊モードの確かめは現場モードで行います(資材選択が現場モードの画面のため)。");
    }
    let only = strip(&c.req.json().text_or("lot_no")).to_uppercase();
    let before = c.desk().work.lot_no.clone();
    let mut results = Vec::new();
    for lot in test_lots::list(&c.conn)?.iter().filter(|l| only.is_empty() || l["lot_no"] == only.as_str()) {
        let mut got = check_one(c, lot["lot_no"].as_str().unwrap_or(""));
        let ok = got["found"] == true && got["kind"] == lot["expect"];
        for (k, x) in [("name", lot["name"].clone()), ("expect", lot["expect"].clone()), ("expect_label", lot["expect_label"].clone()), ("ok", json!(ok))] {
            got[k] = x;
        }
        results.push(got);
    }
    if !before.is_empty() && !test_lots::is_test_lot(&before) && only.is_empty() {
        lot::select(c, &before);
    }
    let passed = results.iter().filter(|r| r["ok"] == true).count();
    let message = format!("確かめました: {passed} / {} 件 期待どおり", results.len());
    tests(c, json!({"results": results, "message": message}))
}
