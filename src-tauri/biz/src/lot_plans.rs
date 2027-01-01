//! 業3 予定ロット(元: `packaging_tool/lot_plans.py`)と、業11 日報から作業済みにする突き合わせ(元: `nippou_done.check`)。
//!
//! - 予定ロットは**足すだけの表**。入れる・外す・作業済みは、押すたびに1行足す(書き直さない)
//! - いまの予定は**共有に入った順**(共有番号 → まだ送っていない手元の行)で決める。PC の時計は使わない
//! - 作業済みは、同じラインの予定にだけ効く
//! - まだ送っていない行がある取り込みは、その行を残して、ほかを共有の中身に入れ替える
use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Value as J};
use unicode_normalization::UnicodeNormalization;

use crate::imports;
use crate::log;
use crate::nippou;
use crate::patterns as pt;
use crate::pynum::{strip, Value};
use crate::source_db as sdb;
use crate::sqlite_toolkit::{error_text, select, utf8};
use crate::warehouse::{is_test_lot, refuse_test_lot};
use crate::writeback as wb;

pub const TABLE: &str = "予定ロット";
pub const SEEN_TABLE: &str = "予定ロット確認";
pub const PLANNED: &str = "予定";
pub const CANCELLED: &str = "取り消し";
pub const DONE: &str = "作業済み";
pub const LIST_DAYS: i64 = 7;
pub const LIST_LIMIT: usize = 50;
const NAME: &str = "packaging_tool.lot_plans";

fn e(err: rusqlite::Error) -> String {
    error_text(&err)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub reason: String,
    pub plan_id: String,
    pub changed: bool,
}

impl Outcome {
    fn new(ok: bool, message: String, reason: &str, plan_id: &str, changed: bool) -> Outcome {
        Outcome { ok, message, reason: reason.into(), plan_id: plan_id.into(), changed }
    }
    pub fn to_json(&self) -> J {
        json!({"ok": self.ok, "message": self.message, "reason": self.reason, "plan_id": self.plan_id, "changed": self.changed})
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub plan_id: String,
    pub lot_no: String,
    pub line: String,
    pub state: String,
    pub terminal: String,
    pub sender: String,
    pub sent_at: String,
    pub summary: String,
    pub seen_at: String,
    pub opened: bool,
}

impl Plan {
    pub fn to_json(&self) -> J {
        json!({"plan_id": self.plan_id, "lot_no": self.lot_no, "line": self.line, "state": self.state, "terminal": self.terminal,
               "sender": self.sender, "sent_at": self.sent_at, "sent_label": short_time(&self.sent_at), "summary": self.summary,
               "seen": !self.seen_at.is_empty(), "seen_at": self.seen_at, "opened": self.opened})
    }
}

pub fn normalize_lot(text: &str) -> String {
    strip(&text.nfkc().collect::<String>()).to_uppercase()
}

/// ラインの名前を突き合わせる形(文字の幅と前後の空白だけをそろえる)
pub fn line_key(name: &str) -> String {
    strip(&name.nfkc().collect::<String>()).to_string()
}

pub fn short_time(at: &str) -> String {
    let c: Vec<char> = at.chars().collect();
    let cut = |a: usize, b: usize| c[a.min(c.len())..b.min(c.len())].iter().collect::<String>();
    format!("{}/{} {}", cut(5, 7), cut(8, 10), cut(11, 16))
}

// ------------------------------------------------------------------ 読む
/// この端末で入れた・外したが、まだ共有へ届いていない予定
pub fn unsent(conn: &Connection, plan_id: &str) -> bool {
    wb::specs().iter().filter(|s| s.sqlite_table == TABLE).filter_map(|s| wb::pending_rows(conn, s, true).ok()).flatten().any(|r| r.get("予定ID").py_str() == plan_id)
}

fn events(conn: &Connection, where_: &str, args: &[Value]) -> Result<Vec<Plan>, String> {
    let sql = format!("SELECT 予定ID, LotNo, ライン, 状態, 送った端末, 送った人, 送った日時, 要約 FROM {TABLE} WHERE 予定ID <> ''{where_} \
                       ORDER BY (共有番号 IS NULL), 共有番号, 管理番号");
    match select(conn, &sql, args, &utf8) {
        Ok(rows) => Ok(rows.iter().map(|r| {
            let s = |k: &str| r.get(k).py_str();
            Plan { plan_id: s("予定ID"), lot_no: s("LotNo"), line: s("ライン"), state: s("状態"), terminal: s("送った端末"), sender: s("送った人"),
                   sent_at: s("送った日時"), summary: s("要約"), ..Default::default() }
        }).collect()),
        // **読めないのを「1件も無い」にしない**(表が無いときだけ空)
        Err(x) => {
            let m = e(x);
            if m.to_lowercase().contains("no such table") { Ok(Vec::new()) } else { Err(m) }
        }
    }
}

/// ロットごとのいまの行(古い順に読み、あとの行が勝つ)。並びは、そのロットが最初に出た順
fn latest_by_lot(events: Vec<Plan>) -> Vec<(String, Plan)> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(String, Plan)> = Vec::new();
    for ev in events {
        let lot = normalize_lot(&ev.lot_no);
        let i = at.get(&lot).copied();
        if ev.state == DONE && !i.is_some_and(|i| out[i].1.state == PLANNED && line_key(&out[i].1.line) == line_key(&ev.line)) {
            continue; // 予定でない・ほかのラインの予定には効かない
        }
        match i {
            Some(i) => out[i].1 = ev,
            None => {
                at.insert(lot.clone(), out.len());
                out.push((lot, ev));
            }
        }
    }
    out
}

fn latest(conn: &Connection, lot: &str) -> Result<Option<Plan>, String> {
    if lot.is_empty() {
        return Ok(None);
    }
    Ok(latest_by_lot(events(conn, " AND LotNo = ?", &[Value::Text(lot.into())])?).into_iter().find(|x| x.0 == lot).map(|x| x.1))
}

pub fn current(conn: &Connection, lot_no: &str) -> Result<Option<Plan>, String> {
    Ok(latest(conn, &normalize_lot(lot_no))?.filter(|p| p.state == PLANNED))
}

pub fn last_done(conn: &Connection, lot_no: &str) -> Result<Option<Plan>, String> {
    Ok(latest(conn, &normalize_lot(lot_no))?.filter(|p| p.state == DONE))
}

fn seen(conn: &Connection) -> HashMap<String, (String, bool)> {
    select(conn, &format!("SELECT 予定ID, 確認日時, 開いた FROM {SEEN_TABLE}"), &[], &utf8).unwrap_or_default().iter()
        .map(|r| (r.get("予定ID").py_str(), (r.get("確認日時").text_or_empty(), r.get("開いた").truthy()))).collect()
}

/// そのラインのいまの予定。未確認を先に、そのあと新しい順
pub fn for_lines(conn: &Connection, lines: &[String], now: NaiveDateTime, days: i64, limit: usize) -> Result<Vec<Plan>, String> {
    let keys: HashSet<String> = lines.iter().map(|n| line_key(n)).filter(|k| !k.is_empty()).collect();
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let since = (now - Duration::days(days)).format("%Y-%m-%d %H:%M:%S").to_string();
    let seen = seen(conn);
    let mut found: Vec<Plan> = Vec::new();
    for (_, mut p) in latest_by_lot(events(conn, "", &[])?) {
        if p.state != PLANNED || !keys.contains(&line_key(&p.line)) || p.sent_at < since {
            continue;
        }
        if let Some((at, opened)) = seen.get(&p.plan_id) {
            p.seen_at = at.clone();
            p.opened = *opened;
        }
        found.push(p);
    }
    found.sort_by(|a, b| b.sent_at.cmp(&a.sent_at));
    found.sort_by_key(|p| !p.seen_at.is_empty());
    found.truncate(limit);
    Ok(found)
}

// ------------------------------------------------------------------ 入れる・外す・作業済み・確認
/// 書く人(端末・送った人・いまの時刻・番号の振り方)
pub struct By<'a> {
    pub terminal: &'a str,
    pub sender: &'a str,
    pub now: &'a str,
    pub new_id: &'a mut dyn FnMut() -> String,
}

fn insert(conn: &Connection, lot: &str, line: &str, state: &str, summary: &str, by: &mut By<'_>) -> Result<String, String> {
    let pid = (by.new_id)();
    conn.execute(&format!("INSERT INTO {TABLE} (予定ID, LotNo, ライン, 状態, 送った端末, 送った人, 送った日時, 要約) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"),
                 params![pid, lot, line, state, by.terminal, by.sender, by.now, summary]).map_err(e)?;
    log::info(NAME, &format!("予定ロット: Lot={lot} ライン={line} 状態={state} 端末={} 予定ID={pid}", by.terminal));
    Ok(pid)
}

pub fn send(conn: &Connection, lot_no: &str, line: &str, summary: &str, by: &mut By<'_>) -> Result<Outcome, String> {
    let lot = normalize_lot(lot_no);
    if lot.is_empty() {
        return Ok(Outcome::new(false, "ロットNOがありません。ロット検索でロットを開いてから入れてください。".into(), "no_lot", "", false));
    }
    if is_test_lot(&lot) {
        return Ok(Outcome::new(false, refuse_test_lot(&lot, "作業予定ラインへの登録"), "no_lot", "", false));
    }
    let name = strip(line).to_string();
    if line_key(&name).is_empty() {
        return Ok(Outcome::new(false, "作業ラインを選んでください。".into(), "no_line", "", false));
    }
    let now = current(conn, &lot)?;
    if let Some(p) = now.as_ref().filter(|p| line_key(&p.line) == line_key(&name)) {
        return Ok(Outcome::new(true, format!("ロット {lot} はもう {} の予定です({} {})。", p.line, short_time(&p.sent_at), p.terminal), "", &p.plan_id, false));
    }
    let pid = insert(conn, &lot, &name, PLANNED, summary, by)?;
    let said = match &now {
        Some(p) => format!("ロット {lot} を {} から {name} の予定に入れ直しました。{name} の端末のロット検索に知らせが出ます。", p.line),
        None => format!("ロット {lot} を {name} の予定に入れました。{name} の端末のロット検索に知らせが出ます。"),
    };
    Ok(Outcome::new(true, said, "", &pid, true))
}

pub fn cancel(conn: &Connection, lot_no: &str, by: &mut By<'_>) -> Result<Outcome, String> {
    let lot = normalize_lot(lot_no);
    let Some(p) = current(conn, &lot)? else {
        return Ok(Outcome::new(false, format!("ロット {} はどのラインの予定にも入っていません。", if lot.is_empty() { "(なし)" } else { &lot }), "not_planned", "", false));
    };
    let pid = insert(conn, &lot, &p.line, CANCELLED, &p.summary, by)?;
    Ok(Outcome::new(true, format!("ロット {lot} を {} の予定から外しました。", p.line), "", &pid, true))
}

fn find(conn: &Connection, pid: &str) -> Result<Option<Plan>, String> {
    Ok(events(conn, " AND 予定ID = ?", &[Value::Text(pid.into())])?.into_iter().next())
}

pub fn finish(conn: &Connection, plan_id: &str, lines: &[String], leader: bool, by: &mut By<'_>) -> Result<Outcome, String> {
    let pid = strip(plan_id);
    let found = if pid.is_empty() { None } else { find(conn, pid)? };
    let Some(found) = found else {
        return Ok(Outcome::new(false, "その予定ロットは見つかりません。画面を更新してください。".into(), "not_planned", "", false));
    };
    let Some(p) = current(conn, &found.lot_no)?.filter(|p| p.plan_id == pid) else {
        if let Some(l) = latest(conn, &normalize_lot(&found.lot_no))?.filter(|l| l.state == DONE) {
            return Ok(Outcome::new(true, format!("ロット {} はもう作業済みです({} {})。", found.lot_no, short_time(&l.sent_at), l.terminal), "", &l.plan_id, false));
        }
        return Ok(Outcome::new(false, format!("ロット {} の予定は入れ直されたか外されています。画面を更新してください。", found.lot_no), "not_planned", "", false));
    };
    if !leader && !lines.iter().map(|n| line_key(n)).any(|k| !k.is_empty() && k == line_key(&p.line)) {
        return Ok(Outcome::new(false, format!("ロット {} は {} の予定です。作業済みにできるのは {} の端末と作業長です。", p.lot_no, p.line, p.line), "not_mine", "", false));
    }
    let id = insert(conn, &p.lot_no, &p.line, DONE, &p.summary, by)?;
    Ok(Outcome::new(true, format!("ロット {} を作業済みにしました({} の予定欄から消えます)。", p.lot_no, p.line), "", &id, true))
}

/// 日報から作業済みにする。いまも「予定」のときだけ
pub fn finish_auto(conn: &Connection, plan_id: &str, note: &str, by: &mut By<'_>) -> Result<Outcome, String> {
    let Some(found) = find(conn, plan_id)? else {
        return Ok(Outcome::new(false, "その予定ロットは見つかりません。".into(), "not_planned", "", false));
    };
    let Some(p) = current(conn, &found.lot_no)?.filter(|p| p.plan_id == found.plan_id) else {
        return Ok(Outcome::new(true, format!("ロット {} はもう予定ではありません。", found.lot_no), "", "", false));
    };
    let summary = [p.summary.as_str(), note].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" / ");
    let id = insert(conn, &p.lot_no, &p.line, DONE, &summary, by)?;
    Ok(Outcome::new(true, format!("ロット {} を日報から作業済みにしました。", p.lot_no), "", &id, true))
}

pub fn mark_seen(conn: &Connection, plan_id: &str, opened: bool, now: &str) -> bool {
    let pid = strip(plan_id);
    if pid.is_empty() {
        return false;
    }
    let work = || -> rusqlite::Result<bool> {
        if conn.query_row(&format!("SELECT 1 FROM {TABLE} WHERE 予定ID = ?"), [pid], |_| Ok(())).optional()?.is_none() {
            return Ok(false);
        }
        conn.execute(&format!("INSERT INTO {SEEN_TABLE} (予定ID, 確認日時, 開いた) VALUES (?, ?, ?) ON CONFLICT(予定ID) DO UPDATE SET 開いた = MAX(開いた, excluded.開いた)"),
                     params![pid, now, opened as i64])?;
        Ok(true)
    };
    work().unwrap_or_else(|x| {
        log::warn(NAME, &format!("予定ロットの確認を書けませんでした: {}", e(x)));
        false
    })
}

// ------------------------------------------------------------------ まだ送っていない行を残した取り込み
/// 結果: `blocked`(別の共有向けの未送信)・`missing`(共有に表が無い)・`unreadable`・`failed`・`done`
pub fn merge_keeping_unsent(conn: &Connection, path: &Path, now: &str) -> Result<J, String> {
    let specs = wb::specs();
    let spec = specs.iter().find(|s| s.sqlite_table == TABLE).ok_or("予定ロットの送り箱の決まりがありません")?;
    let n: usize = pt::pending(conn).iter().map(|x| x.1).sum();
    let extra = if n > 0 { vec![(pt::HEADER.to_string(), n)] } else { vec![] };
    if !wb::bind(conn, path, &specs, &extra)?.why().is_empty() {
        return Ok(json!({"outcome": "blocked"}));
    }
    let rows = match sdb::read_table(path, TABLE) {
        Ok(r) => r,
        Err(m) if sdb::is_missing_error(&m) => return Ok(json!({"outcome": "missing"})),
        Err(m) => {
            log::warn(NAME, &format!("予定ロットを読めないので、取り込み直しを見送りました(次の見張りでやり直します): {m}"));
            return Ok(json!({"outcome": "unreadable"}));
        }
    };
    wb::ensure_sync_table(conn)?; // 確定するので、取引の前に
    let (mut kept_count, mut imported) = (0usize, 0i64);
    let work = (|| -> Result<(), String> {
        conn.execute_batch("BEGIN IMMEDIATE").map_err(e)?;
        let kept = wb::pending_rows(conn, spec, false)?;
        kept_count = kept.len();
        let ids: Vec<String> = kept.iter().map(|r| r.get("管理番号").py_str()).collect();
        let keep = if ids.is_empty() { "NULL".to_string() } else { ids.join(",") };
        conn.execute(&format!("DELETE FROM \"{TABLE}\" WHERE 管理番号 NOT IN ({keep})"), []).map_err(e)?;
        conn.execute(&format!("DELETE FROM [{}] WHERE テーブル名 = ? AND CAST(行ID AS INTEGER) NOT IN ({keep})", wb::SYNC_LOG_TABLE), [TABLE]).map_err(e)?;
        let kept_plans: HashSet<String> = kept.iter().map(|r| r.get("予定ID").py_str()).collect();
        for row in &rows {
            let (names, mut values) = imports::converted(TABLE, row, now, "共有番号");
            let plan_id = strip(&values[0].text_or_empty()).to_string();
            if plan_id.is_empty() || kept_plans.contains(&plan_id) {
                continue;
            }
            values.push(Value::Text(wb::ORIGIN_IMPORTED.into()));
            let cols = names.iter().map(|c| format!("\"{c}\"")).chain([format!("\"{}\"", spec.origin_column)]).collect::<Vec<_>>();
            conn.execute(&format!("INSERT INTO \"{TABLE}\" ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", ")), params_from_iter(values)).map_err(e)?;
            conn.execute(&format!("INSERT INTO [{}] (テーブル名, 行ID, 状態) VALUES (?, ?, ?)", wb::SYNC_LOG_TABLE),
                         params![TABLE, conn.last_insert_rowid(), wb::SYNC_DONE]).map_err(e)?;
            imported += 1;
        }
        conn.execute_batch("COMMIT").map_err(e)
    })();
    if let Err(m) = work {
        if !conn.is_autocommit() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        log::warn(NAME, &format!("予定ロットの取り込み直しを見送りました(手元はそのまま): {m}"));
        return Ok(json!({"outcome": "failed"}));
    }
    log::info(NAME, &format!("予定ロットを取り込み直しました(まだ送っていない {kept_count}件は残しました): {imported}件"));
    Ok(json!({"outcome": "done", "kept": kept_count, "imported": imported}))
}

// ------------------------------------------------------------------ 業11 日報との突き合わせ
fn day_of(at: &str) -> Result<Option<NaiveDate>, String> {
    let d: String = at.chars().take(10).collect();
    if d.is_empty() {
        return Ok(None);
    }
    NaiveDate::parse_from_str(&d, "%Y-%m-%d").map(Some).map_err(|_| format!("time data '{d}' does not match format '%Y-%m-%d'"))
}

/// この端末のラインの予定ロットを日報と突き合わせ、終わったものを作業済みにする
pub fn check_nippou(conn: &Connection, path: &Path, lines: &[String], terminal: &str, now: NaiveDateTime, new_id: &mut dyn FnMut() -> String) -> Result<J, String> {
    let stamp = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let plans = for_lines(conn, lines, now, LIST_DAYS, LIST_LIMIT)?;
    let (mut ok, mut done, mut notes) = (true, Vec::<J>::new(), Vec::<String>::new());
    let mut by_line: Vec<(String, Vec<&Plan>)> = Vec::new();
    for p in &plans {
        match by_line.iter_mut().find(|x| x.0 == p.line) {
            Some(x) => x.1.push(p),
            None => by_line.push((p.line.clone(), vec![p])),
        }
    }
    let back = Duration::days(nippou::LOOKBACK_DAYS);
    for (line, items) in &by_line {
        let mut days = Vec::new();
        for p in items {
            days.extend(day_of(&p.sent_at)?);
        }
        let since = (days.iter().min().copied().unwrap_or(now.date()) - back).to_string();
        let rows = match nippou::read_rows(path, line, &since) {
            Ok(r) => r,
            Err(m) => {
                ok = false;
                notes.push(format!("{line}: 日報を読めません({m})"));
                continue;
            }
        };
        for p in items {
            let from = day_of(&p.sent_at)?.map(|d| (d - back).to_string()).unwrap_or_else(|| since.clone());
            let mine: Vec<nippou::Row> = rows.iter().filter(|r| r.key.0 >= from).cloned().collect();
            let Some((last, after)) = nippou::finished_after(&mine, &p.lot_no) else { continue };
            let note = format!("日報: {} のあとに {}({})", last.where_, after.lot, after.where_);
            let got = finish_auto(conn, &p.plan_id, &note, &mut By { terminal, sender: nippou::SENDER, now: &stamp, new_id })?;
            if got.ok && got.changed {
                done.push(json!({"lot": p.lot_no, "line": line, "after": after.lot, "where": after.where_}));
            }
        }
    }
    if !done.is_empty() {
        let said: Vec<String> = done.iter().map(|d| format!("{}({})", d["lot"].as_str().unwrap_or(""), d["line"].as_str().unwrap_or(""))).collect();
        log::info("packaging_tool.nippou_done", &format!("日報から作業済みにしました: {}", said.join(", ")));
    }
    Ok(json!({"ok": ok, "why": "", "at": stamp, "path": path.to_string_lossy(), "checked": plans.len(), "done": done, "notes": notes}))
}

// ------------------------------------------------------------------ Python からの頼み
pub fn ask(conn: &Connection, what: &str, b: &J, new_id: &mut dyn FnMut() -> String) -> Option<Result<J, String>> {
    let s = |k: &str| b[k].as_str().unwrap_or("");
    let lines: Vec<String> = b["lines"].as_array().into_iter().flatten().filter_map(J::as_str).map(String::from).collect();
    let mut by = By { terminal: s("terminal"), sender: s("sender"), now: s("now"), new_id };
    Some(match what {
        "plan_send" => send(conn, s("lot_no"), s("line"), s("summary"), &mut by).map(|o| o.to_json()),
        "plan_cancel" => cancel(conn, s("lot_no"), &mut by).map(|o| o.to_json()),
        "plan_finish" => finish(conn, s("plan_id"), &lines, b["leader"] == true, &mut by).map(|o| o.to_json()),
        "plan_finish_auto" => finish_auto(conn, s("plan_id"), s("note"), &mut by).map(|o| o.to_json()),
        "plan_seen" => Ok(json!({"ok": mark_seen(conn, s("plan_id"), b["opened"] == true, s("now"))})),
        "plan_merge" => merge_keeping_unsent(conn, Path::new(s("path")), s("now")),
        "nippou_check" => match NaiveDateTime::parse_from_str(s("now"), "%Y-%m-%d %H:%M:%S") {
            Ok(now) => check_nippou(conn, Path::new(s("path")), &lines, s("terminal"), now, by.new_id),
            Err(x) => Err(format!("時刻を読めません: {x}")),
        },
        _ => return None,
    })
}

/// 画面に出す形の一覧(試験と、この先の道で使う)
pub fn list_json(plans: &[Plan]) -> J {
    J::Array(plans.iter().map(Plan::to_json).collect())
}

// ------------------------------------------------------------------ 発注したパレット
/// 「業界 記号 幅x丈」(全角の空白で区切る)
fn split_hinmei(text: &str) -> Option<(&str, &str, i64, i64)> {
    let mut it = text.split('\u{3000}');
    let (industry, symbol, size) = (it.next()?, it.next()?, it.next()?);
    let (w, l) = size.split_once('x')?;
    let n = |t: &str| -> Option<i64> { t.chars().try_fold(0i64, |v, c| v.checked_mul(10)?.checked_add(crate::pynum::digit(c)? as i64)).filter(|_| !t.is_empty()) };
    if it.next().is_some() {
        return None;
    }
    Some((industry, symbol, n(w)?, n(l)?))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Ordered {
    pub width: i64,
    pub length: i64,
    pub symbol: String,
    pub row_id: i64,
    pub code: String,
    pub hinmei: String,
    pub sent_at: String,
    /// 発注コードでは引けず、品名の寸法で選んだ
    pub by_name: bool,
    /// パレットマスタに無い寸法
    pub size_only: bool,
}

/// このロットで発注したパレット(新しい発注から)。無ければ、その訳
pub fn ordered_pallet(conn: &Connection, lot_no: &str) -> Result<Ordered, String> {
    let lot = normalize_lot(lot_no);
    if lot.is_empty() {
        return Err("ロット番号がありません。".into());
    }
    let sql = "SELECT 品名, 発注コード, 単位, 登録日時 FROM 資材パレット注文管理 WHERE UPPER(TRIM(LotNo)) = ? AND (取り消し済 IS NULL OR 取り消し済 <> '1') ORDER BY 登録日時 DESC, 管理番号 DESC";
    let rows = select(conn, sql, &[lot.as_str().into()], &utf8).map_err(|x| {
        log::warn(NAME, &format!("発注を読めません: {}", e(x)));
        "倉庫連携の発注を読めませんでした。".to_string()
    })?;
    if rows.is_empty() {
        return Err(format!("Lot {lot} の倉庫連携の発注がありません(まだ届いていないか、取り消されています)。"));
    }
    let text = |r: &crate::sqlite_toolkit::Row, k: &str| strip(&r.get(k).text_or_empty()).to_string();
    let num = |r: &crate::sqlite_toolkit::Row, k: &str| if let Value::Int(n) = r.get(k) { *n } else { 0 };
    let masters = |by: &str, v: &[Value]| select(conn, &format!("SELECT * FROM PalletMaster WHERE {by} ORDER BY 管理番号"), v, &utf8).unwrap_or_default();
    let mut kinds: Vec<String> = vec![];
    for r in &rows {
        let (hinmei, code, unit) = (text(r, "品名"), text(r, "発注コード"), text(r, "単位"));
        let sent_at = r.get("登録日時").text_or_empty();
        if unit == "枚" {
            kinds.push("蓋".into());
            continue;
        }
        if hinmei == "EX" {
            kinds.push("EX".into());
            continue;
        }
        let named = split_hinmei(&hinmei);
        let mut hit = if code.is_empty() || code == "---" { None } else { masters("TRIM(コード) = ?", &[code.as_str().into()]).into_iter().next() };
        let by_name = hit.is_none();
        if let (true, Some((industry, symbol, w, l))) = (by_name, named) {
            let mut same: Vec<_> = masters("幅 = ? AND 丈 = ?", &[w.into(), l.into()]).into_iter()
                .filter(|m| text(m, "業界") == strip(industry) && crate::lots::filter_symbol(&m.get("記号").text_or_empty()) == strip(symbol)).collect();
            same.sort_by_key(|m| text(m, "単位") != unit);
            hit = same.into_iter().next();
        }
        if let Some(m) = hit {
            return Ok(Ordered { width: num(&m, "幅"), length: num(&m, "丈"), symbol: text(&m, "記号"), row_id: num(&m, "管理番号"), code: text(&m, "コード"), hinmei, sent_at, by_name, size_only: false });
        }
        if let Some((_, symbol, width, length)) = named {
            let symbol = strip(symbol).to_string();
            return Ok(Ordered { width, length, symbol, row_id: 0, code, hinmei, sent_at, by_name: true, size_only: true });
        }
        kinds.push([hinmei.as_str(), &code, "(空)"].into_iter().find(|s| !s.is_empty()).unwrap_or_default().into());
    }
    let signal = |k: &String| k == "EX" || k == "蓋";
    if kinds.iter().all(signal) {
        let what = crate::lots::distinct(kinds.iter().map(|k| if k == "EX" { "EX の合図(品名 EX)".to_string() } else { "蓋(枚)".into() }));
        return Err(format!("Lot {lot} の発注は {} だけなので、パレットは決まっていません。", what.join("・")));
    }
    let rest: Vec<String> = kinds.into_iter().filter(|k| !signal(k)).collect();
    Err(format!("Lot {lot} の発注({})のパレットが、パレットマスタに見つかりません。", rest.join("・")))
}
