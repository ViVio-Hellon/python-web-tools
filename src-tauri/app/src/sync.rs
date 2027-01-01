//! 共有との取り込み・書き戻し(元: `data_sync.py` `sync_import.py` `sync_refresh.py` `sync_writeback.py` `sync_auto.py` の段取り)。
//! 表の中身を読み書きするのは `pt_biz` で、ここは「どのファイルを・どの順に・何を伝えるか」だけ
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pt_biz::imports::{self, comma, Diag, Env, Outcome, Progress, Quiet};
use pt_biz::source_db as sdb;
use pt_biz::sqlite_toolkit::now_db_string;
use pt_biz::sync_sources::{self as src, describe_dir, material_db_missing_why};
use pt_biz::writeback::{self as wb, new_op_id, Guards, WriteBackResult};
use pt_biz::{dedupe, log, lot_plans, master_admin, pallet_fit, patterns, test_lots};
use rusqlite::Connection;
use serde_json::Value as J;

use crate::hub::Revs;
use crate::sites::Sites;
use crate::works::Works;

const AUTO: &str = "packaging_tool.data_sync.auto";
const IMPORT: &str = "packaging_tool.data_sync.import";
const REFRESH: &str = "packaging_tool.data_sync.refresh";
const WRITE: &str = "packaging_tool.data_sync.writeback";
const STAMP_TABLE: &str = "Access取込記録";
const PALLETS: &str = "PalletMaster";
const USAGE: &str = "ボード使用実績";
const SLOW_SEC: f64 = 10.0;

pub struct Sync {
    pub sites: Arc<Sites>,
    pub revs: Arc<Revs>,
    pub works: Works,
    guards: Guards,
    /// 種類と道ごとの、最後に読み終えたときのファイルの印
    seen: Mutex<HashMap<(&'static str, PathBuf), src::Stamp>>,
}

/// 発注まわりを取り込み直した結果
#[derive(Debug, Default, Clone)]
pub struct Refresh {
    pub looked: bool,
    pub changed: bool,
    pub imported: i64,
    pub tables: usize,
    pub errors: Vec<String>,
    pub reason: String,
    pub pending: bool,
}
impl Refresh {
    pub fn updated(&self) -> bool {
        self.changed && self.tables > 0
    }
    pub fn waiting() -> Refresh {
        Refresh { looked: true, pending: true, reason: "取り込み元の応答を待っています(背景で取り込みを続けています。届いたら一覧が変わります)。".into(), ..Default::default() }
    }
    pub fn message(&self) -> String {
        if self.pending {
            self.reason.clone()
        } else if !self.looked {
            if self.reason.is_empty() { "取り込み元を見に行けませんでした。".into() } else { self.reason.clone() }
        } else if self.tables == 0 && !self.errors.is_empty() {
            "取り込み元を見に行きましたが、取り込めませんでした。".into()
        } else if !self.changed {
            "取り込み元を見ました。新しいものはありません。".into()
        } else {
            format!("取り込み元から{}件を取り込みました。", self.imported)
        }
    }
}

/// 進み具合を画面の帯にも伝える
struct Told<'a> {
    to: &'a dyn Progress,
    works: &'a Works,
}
impl Progress for Told<'_> {
    fn notify(&self, pct: i64, message: &str, ok: bool) {
        self.to.notify(pct, message, ok);
    }
    fn step(&self, text: &str, done: i64, total: i64) {
        self.works.step(text, (total > 0).then_some((done, total)));
    }
}

fn mtime(path: &Path) -> std::io::Result<f64> {
    let t = std::fs::metadata(path)?.modified()?;
    Ok(t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0))
}
fn when(t: f64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t as i64, 0).single().map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}
/// 取り込み元の表だけ(看板・閾値は別のファイル)
fn material_tables() -> Vec<String> {
    let apart = [imports::table_list("kanban"), imports::table_list("threshold")].concat();
    imports::table_list("tables").into_iter().filter(|t| !apart.contains(t)).collect()
}

impl Sync {
    pub fn new(sites: Arc<Sites>, revs: Arc<Revs>) -> Sync {
        Sync { sites, revs, works: Works::default(), guards: Guards::default(), seen: Mutex::default() }
    }
    fn diag(&self) -> Diag {
        Diag { path: Some(self.sites.diag()), ..Default::default() }
    }
    fn touch(&self, out: &Outcome) {
        self.revs.touch(&out.imported.iter().map(|x| x.0.clone()).collect::<Vec<_>>());
    }
    /// 前に読み終えたときから変わったファイルなら、いまの印
    fn fresh(&self, kind: &'static str, path: &Path) -> Option<src::Stamp> {
        let now = src::source_stamp(path)?;
        (self.seen.lock().unwrap_or_else(|e| e.into_inner()).get(&(kind, path.to_path_buf())) != Some(&now)).then_some(now)
    }
    fn saw(&self, kind: &'static str, path: &Path, stamp: src::Stamp) {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).insert((kind, path.to_path_buf()), stamp);
    }

    // -------------------------------------------------------------- 表の取り込み
    /// 取り込み元の表を総入れ替えで取り込み、長くかかったら残し、変わった表を知らせる
    pub fn import_tables(&self, conn: &Connection, path: &Path, tables: &[String], progress: &dyn Progress, range: (i64, i64)) -> Result<Outcome, String> {
        self.one(conn, path, progress, |env, out| imports::import_tables(env, path, "tables", tables, range, out))
    }
    /// 続けて別のファイルから取り込み、`out` に足す。前のファイルの表も、もう一度「変わった」と知らせる(Python と同じ数え方)
    fn import_more(&self, conn: &Connection, path: &Path, tables: &[String], progress: &dyn Progress, range: (i64, i64), out: &mut Outcome) -> Result<(), String> {
        out.merge(self.read(conn, path, progress, |env, out| imports::import_tables(env, path, "tables", tables, range, out))?);
        self.touch(out);
        Ok(())
    }
    fn one(&self, conn: &Connection, path: &Path, progress: &dyn Progress, work: impl FnOnce(&Env<'_>, &mut Outcome) -> Result<(), String>) -> Result<Outcome, String> {
        let out = self.read(conn, path, progress, work)?;
        self.touch(&out);
        Ok(out)
    }
    fn read(&self, conn: &Connection, path: &Path, progress: &dyn Progress, work: impl FnOnce(&Env<'_>, &mut Outcome) -> Result<(), String>) -> Result<Outcome, String> {
        sdb::set_ledger_places(Some(self.sites.ledger()));
        let (diag, now, told) = (self.diag(), now_db_string(), Told { to: progress, works: &self.works });
        let mut out = Outcome::default();
        work(&Env { conn, diag: &diag, progress: &told, now: &now }, &mut out)?;
        let seconds: f64 = out.parts.iter().map(|p| p.1).sum();
        if seconds >= SLOW_SEC {
            let mut top = out.parts.clone();
            top.sort_by(|a, b| b.1.total_cmp(&a.1));
            let detail: Vec<String> = top.iter().take(5).filter(|p| p.1 >= 0.05).map(|p| format!("{} {:.1}秒", p.0, p.1)).collect();
            let what = format!("{} の取り込み", sdb::file_name(path));
            let tail = if detail.is_empty() { String::new() } else { format!("。長かった表: {}", detail.join("、")) };
            log::once(IMPORT, &format!("時間のかかった取り込み|{what}"), "時間のかかった取り込み", &format!("{what} に {seconds:.1}秒 かかりました(取り込みのあいだ、画面の読み取りが待たされることがあります){tail}"), 3600.0);
        }
        Ok(out)
    }
    fn import_lot(&self, conn: &Connection, table: &str, path: &Path, second: Option<&Path>, progress: &dyn Progress, range: (i64, i64)) -> Result<Outcome, String> {
        self.one(conn, path, progress, |env, out| imports::import_lot_table(env, table, path, second, range, out))
    }
    fn lot_missing(&self, conn: &Connection, table: &str, second: Option<&Path>, why: &str) -> Result<Outcome, String> {
        self.one(conn, Path::new(""), &Quiet, |env, out| imports::first_unavailable(env, table, second, why, out))
    }
    fn import_patterns(&self, conn: &Connection, path: &Path) -> Result<imports::Patterns, String> {
        let (diag, now, told) = (self.diag(), now_db_string(), Told { to: &Quiet, works: &self.works });
        let got = imports::import_patterns(&Env { conn, diag: &diag, progress: &told, now: &now }, path)?;
        if got.imported + got.updated + got.removed > 0 {
            self.revs.touch(&[patterns::HEADER.to_string()]);
        }
        Ok(got)
    }

    /// 適合範囲を計算し直す。だめなら理由
    pub fn recompute(&self, conn: &Connection) -> Result<(), String> {
        self.recompute_told(conn)?.map(drop)
    }
    /// 適合範囲を計算し直して、何をしたか残す。Ok(画面に出す文)か、計算できない理由(思わぬ失敗は外側の Err)
    pub fn recompute_told(&self, conn: &Connection) -> Result<Result<String, String>, String> {
        const LIST: usize = 10;
        const NAME: &str = "packaging_tool.pallet_service";
        let got = pallet_fit::recompute(conn)?;
        if got["ok"] != true {
            let why = got["error"].as_str().unwrap_or("").to_string();
            if got["threshold"] == true {
                log::warn(NAME, &format!("閾値が読めないため再計算しません: {why}"));
            }
            return Ok(Err(why));
        }
        let counted: Vec<(&str, i64)> = [("丈適合min更新", "dake_min"), ("丈適合max更新", "dake_max"), ("巾適合min補完", "haba_min"), ("巾適合max補完", "haba_max"), ("脚数補完", "ashi"), ("桁数補完", "keta"), ("固定適合上書き", "fixed")]
            .iter().map(|(n, k)| (*n, got[*k].as_i64().unwrap_or(0))).collect();
        let mut said = vec![format!("{}行を見直しました。", got["total"])];
        said.extend(counted.iter().map(|(n, c)| format!("  {n}: {c}件")));
        if got["total"] == 0 {
            return Ok(Ok(said.join("\n")));
        }
        log::info(NAME, &format!("適合範囲を計算し直しました({}行): {}", got["total"], counted.iter().map(|(n, c)| format!("{n}={c}")).collect::<Vec<_>>().join(" / ")));
        let text = |v: &J| v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
        let lines = |k: &str| got[k].as_array().cloned().unwrap_or_default();
        let loose: Vec<String> = lines("loose").iter().map(|m| format!("管理番号 {}  {}「{}」→ {}", m[0], text(&m[1]), text(&m[2]), text(&m[3]))).collect();
        if !loose.is_empty() {
            log::info(NAME, &format!("書き方をそろえて拾った行 {}件:\n  {}", loose.len(), loose.join("\n  ")));
        }
        let miss: Vec<String> = lines("band_miss").iter().map(text).collect();
        if !miss.is_empty() {
            log::warn(NAME, &format!("帯に当たらなかった行 {}件:\n  {}", miss.len(), miss.join("\n  ")));
        }
        for (list, head, note) in [(&miss, "閾値の帯に当たらなかった行", "寸法が基準表の範囲外です。この行の適合範囲はそのままにしてあります"), (&loose, "書き方をそろえて拾った行", "選定は通ります。マスタ側をそろえておくと確実です")] {
            if list.is_empty() {
                continue;
            }
            said.extend([String::new(), format!("{head}: {}件", list.len()), format!("  ({note})")]);
            said.extend(list.iter().take(LIST).map(|m| format!("  {m}")));
            if list.len() > LIST {
                said.push(format!("  ほか {}件(全部は app.log に出ています)", list.len() - LIST));
            }
        }
        self.revs.touch(&[PALLETS.to_string()]);
        Ok(Ok(said.join("\n")))
    }

    // -------------------------------------------------------------- 書き戻し
    /// 手元で増えた分を共有へ送る。続けてしくじったら残す
    pub fn write_back(&self, conn: &Connection, path: Option<&Path>) -> WriteBackResult {
        let _w = self.works.work("共有への送信(発注・受払・コメント・実績)");
        let found = path.map(PathBuf::from).or_else(|| self.sites.find_material());
        let missing = format!("書き戻し先のファイルが見つかりません。{} に {} を置くか、設定画面で置き場所を直してください。", self.sites.master().display(), self.sites.names().material);
        let result = wb::write_back_to(conn, found.as_deref(), &self.guards, &mut new_op_id, &now_db_string(), &missing, &[], None).unwrap_or_else(|m| WriteBackResult { skipped_reason: m, ..Default::default() });
        const KEY: &str = "書き戻し";
        if result.errors.is_empty() && result.skipped_reason.is_empty() {
            log::ok(WRITE, KEY);
        } else {
            let why = if result.skipped_reason.is_empty() { result.errors.iter().take(3).cloned().collect::<Vec<_>>().join(" / ") } else { result.skipped_reason.clone() };
            log::failed(WRITE, KEY, "送れない", "共有への発注・受払・コメントなどの送信", &why);
        }
        result
    }
    /// 送り残しを先に送り、それでも残った表
    fn flush(&self, conn: &Connection, path: &Path) -> (Vec<(String, usize)>, String) {
        let unsent = wb::unsent_all(conn);
        if unsent.is_empty() {
            return (unsent, String::new());
        }
        self.works.step("まだ送れていない発注などを先に送っています", None);
        let said = self.write_back(conn, Some(path));
        (wb::unsent_all(conn), said.skipped_reason)
    }

    // -------------------------------------------------------------- 発注まわり
    pub fn refresh_orders(&self, conn: &Connection, only_if_changed: bool) -> Result<Refresh, String> {
        let _w = self.works.work("発注まわりの取り込み直し");
        let mut r = Refresh::default();
        let Some(path) = self.sites.find_material() else {
            r.reason = "取り込み元が見つかりません。設定画面で置き場所を確かめてください。".into();
            return Ok(r);
        };
        if src::source_stamp(&path).is_none() {
            r.reason = format!("取り込み元に届きませんでした({})。共有に繋がっているか確かめてください。", path.display());
            return Ok(r);
        }
        r.looked = true;
        let changed = src::source_changed(&path);
        if only_if_changed && !changed {
            return Ok(r);
        }
        let ours: Vec<&str> = wb::specs().iter().map(|s| s.sqlite_table).collect();
        let mut tables: Vec<String> = imports::table_list("tables").into_iter().filter(|t| ours.contains(&t.as_str()) || t == PALLETS).collect();
        let (unsent, _) = self.flush(conn, &path);
        for (t, _) in &unsent {
            tables.retain(|x| x != t);
            r.errors.push(format!("{t}: まだ取り込み元へ送れていないものがあるため、取り込みを見送りました"));
        }
        if !unsent.iter().any(|x| x.0 == patterns::HEADER) {
            self.works.step("実績を取り込み直しています", None);
            let got = self.import_patterns(conn, &path)?;
            if !got.error.is_empty() {
                r.errors.push(format!("{}: {}", patterns::HEADER, got.error));
            }
        }
        if tables.is_empty() {
            return Ok(r);
        }
        let mut got = self.import_tables(conn, &path, &tables, &Quiet, (0, 100))?;
        // 使用実績は数えない。発注に付く物は、まとめて1つと数える
        got.take(USAGE);
        let extra: Vec<Option<i64>> = ["発注コメント", "発注コメント閲覧", "切断依頼", "切断依頼状態", "パレット在庫引当", "予定ロット"].iter().map(|t| got.take(t)).collect();
        if got.take(PALLETS).is_some_and(|n| n != 0) {
            let _ = self.recompute(conn);
        }
        r.imported = got.total();
        r.tables = got.imported.len() + extra.iter().any(Option::is_some) as usize;
        r.errors.append(&mut got.errors);
        r.changed = changed;
        if r.tables > 0 && got.unreadable.is_empty() {
            src::note_source_read(&path);
        }
        log::info(REFRESH, &format!("発注を取り込み直しました: {}件(変化={})", r.imported, if changed { "True" } else { "False" }));
        Ok(r)
    }
    /// 使用実績だけ(変わっていれば)
    pub fn refresh_usage(&self, conn: &Connection) -> Result<bool, String> {
        let Some((path, stamp)) = self.sites.find_material().and_then(|p| self.fresh("usage", &p).map(|s| (p, s))) else { return Ok(false) };
        if wb::unsent_all(conn).iter().any(|x| x.0 == USAGE) {
            return Ok(false);
        }
        let got = self.import_tables(conn, &path, &[USAGE.to_string()], &Quiet, (0, 100))?;
        if got.unreadable.is_empty() {
            self.saw("usage", &path, stamp);
        }
        let Some(n) = got.imported.iter().find(|x| x.0 == USAGE).map(|x| x.1) else { return Ok(false) };
        log::info("packaging_tool.board_usage", &format!("使用実績を取り込み直しました: {n}件"));
        Ok(true)
    }
    /// 予定ロットだけ(変わっていれば)。送っていない行があれば残したまま混ぜる
    pub fn refresh_plans(&self, conn: &Connection) -> Result<bool, String> {
        const NAME: &str = "packaging_tool.lot_plans";
        let Some((path, stamp)) = self.sites.find_material().and_then(|p| self.fresh("plans", &p).map(|s| (p, s))) else { return Ok(false) };
        let table = lot_plans::TABLE.to_string();
        if wb::unsent_all(conn).iter().any(|x| x.0 == table) {
            let got = lot_plans::merge_keeping_unsent(conn, &path, &now_db_string())?;
            let outcome = got["outcome"].as_str().unwrap_or("");
            if ["done", "missing"].contains(&outcome) {
                self.saw("plans", &path, stamp);
            }
            if outcome == "done" {
                self.revs.touch(&[table]);
            }
            return Ok(outcome == "done");
        }
        let got = self.import_tables(conn, &path, std::slice::from_ref(&table), &Quiet, (0, 100))?;
        if got.unreadable.is_empty() {
            self.saw("plans", &path, stamp);
        }
        let Some(n) = got.imported.iter().find(|x| x.0 == table).map(|x| x.1) else { return Ok(false) };
        log::info(NAME, &format!("予定ロットを取り込み直しました: {n}件"));
        self.revs.touch(&[table]);
        Ok(true)
    }
    /// 実績だけ(変わっていれば)。手元が変わったら true
    pub fn refresh_patterns(&self, conn: &Connection) -> Result<bool, String> {
        let Some((path, stamp)) = self.sites.find_material().and_then(|p| self.fresh("patterns", &p).map(|s| (p, s))) else { return Ok(false) };
        let got = self.import_patterns(conn, &path)?;
        if got.error.is_empty() && got.skipped_reason.is_empty() {
            self.saw("patterns", &path, stamp);
        }
        Ok(got.imported + got.updated + got.removed > 0)
    }
    /// アクセス権限だけ読み直す。読み直せたら true
    pub fn resync_access(&self, conn: &Connection) -> bool {
        let table = pt_biz::access::TABLE.to_string();
        let Some(path) = self.sites.find_material() else { return false };
        match self.import_tables(conn, &path, std::slice::from_ref(&table), &Quiet, (0, 100)) {
            Ok(out) if out.has(&table) => {
                self.revs.changed();
                true
            }
            Ok(_) => false,
            Err(m) => {
                log::warn("packaging_tool.access_control", &format!("{table} の読み直しに失敗しました: {m}"));
                false
            }
        }
    }

    // -------------------------------------------------------------- マスタ・仕掛台帳
    /// 診断の記録に「始まり・終わり」を書いて囲む
    fn told(&self, label: &str, point: bool, work: impl FnOnce() -> Result<Outcome, String>) -> Result<Outcome, String> {
        let (d, began, s) = (self.diag(), Instant::now(), &self.sites);
        d.write(&"=".repeat(70));
        d.write(&format!("■ {label}  (版 {})", s.version));
        d.write(&format!("  マスタの場所: {}", s.master().display()));
        d.write(&format!("  仕掛台帳の場所: {}", s.lot().display()));
        if let Some(two) = s.lot2() {
            d.write(&format!("  仕掛台帳の2つ目の場所: {}", two.display()));
        }
        let got = work().map(|mut out| {
            let empty = !point && out.imported.is_empty() && out.errors.is_empty();
            d.write(&format!("  まとめ: {}", if empty { "読んだ表はありません".into() } else { out.summary().replace('\n', "\n    ") }));
            if point {
                out.notes.push(format!("取り込みの記録は、この下の「取り込みの記録」の「記録を見る」で開けます(ファイル: {})", s.diag().display()));
            }
            out
        });
        d.write(&format!("■ 終わり ({:.1}秒)", began.elapsed().as_secs_f64()));
        got
    }
    fn describe(&self, label: &str, path: Option<&Path>, searched: &[PathBuf]) {
        let d = self.diag();
        let Some(path) = path else {
            let at = searched.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
            return d.write(&format!("[{label}] 見つかりません  探した場所: {at}"));
        };
        match std::fs::metadata(path) {
            Ok(m) => {
                d.write(&format!("[{label}] {}", path.display()));
                d.write(&format!("    大きさ {} バイト / 更新 {}", comma(m.len() as i64), when(mtime(path).unwrap_or(0.0))));
            }
            Err(x) => d.write(&format!("[{label}] {}  (見に行けません: {x})", path.display())),
        }
    }

    fn master(&self, conn: &Connection, source: Option<&Path>, progress: &dyn Progress, range: (i64, i64)) -> Result<Outcome, String> {
        let (s, d, mut out) = (&self.sites, self.diag(), Outcome::default());
        let path = source.map(PathBuf::from).or_else(|| s.find_material());
        self.describe("梱包資材マスタ", path.as_deref(), &[s.master()]);
        let Some(path) = path else {
            out.errors.push(material_db_missing_why(&s.master(), s.names()));
            return Ok(out);
        };
        let counts: Vec<String> = sdb::table_counts(&path).iter().map(|(k, v)| format!("{k} {}", comma(*v))).collect();
        d.write(&format!("    表と行数: {}", if counts.is_empty() { "(数えられません)".into() } else { counts.join(", ") }));
        log::info(IMPORT, &format!("マスタ取り込み開始: {}", path.display()));
        let created = master_admin::ensure_rule_tables(conn, &path);
        let (mut mine, kanban, threshold) = (material_tables(), imports::table_list("kanban"), imports::table_list("threshold"));
        let (unsent, why) = self.flush(conn, &path);
        for (t, n) in &unsent {
            mine.retain(|x| x != t);
            out.errors.push(format!("{t}: 未送信の行が残っているため取り込みを見送りました({})", if why.is_empty() { "取り込み元へ送れなかった行があります" } else { &why }));
            log::warn(IMPORT, &format!("{t}: 未送信 {n}件のため総入れ替えを見送り"));
        }
        let (total, span) = (((mine.len() + kanban.len() + threshold.len()) as i64).max(1), range.1 - range.0);
        let one = range.0 + span * mine.len() as i64 / total;
        let two = one + span * kanban.len() as i64 / total;
        out.notes.extend(created);
        out.merge(self.import_tables(conn, &path, &mine, progress, (range.0, one))?);

        let k = s.find_kanban();
        self.describe("看板マスタ", k.as_deref(), &[s.kanban()]);
        match k {
            None => {
                log::info(IMPORT, &format!("看板マスタが見つかりません({}): {}", s.kanban().display(), s.names().kanban));
                out.notes.push(format!("{} が見つかりません(探した場所: {})。見つかると Form状態管理・看板_*(在庫薄警告)の8テーブルが取り込まれます。", s.names().kanban, s.kanban().display()));
            }
            Some(p) => {
                log::info(IMPORT, &format!("看板マスタ取り込み: {}", p.display()));
                self.import_more(conn, &p, &kanban, progress, (one, two), &mut out)?;
            }
        }
        let t = s.find_threshold();
        self.describe("パレット閾値マスタ", t.as_deref(), &[s.master()]);
        match t {
            None => {
                log::info(IMPORT, &format!("パレット閾値マスタが見つかりません({}): {}", s.threshold().display(), s.names().threshold));
                out.notes.push(format!("{} が見つかりません(探した場所: {})。見つかるとパレット適合閾値の7テーブルが取り込まれます。いまは手元に入れてある基準表の初期値で動いています。", s.names().threshold, s.threshold().display()));
            }
            Some(p) => {
                log::info(IMPORT, &format!("パレット閾値マスタ取り込み: {}", p.display()));
                self.import_more(conn, &p, &threshold, progress, (two, range.1), &mut out)?;
            }
        }
        let head = patterns::HEADER;
        if !unsent.iter().any(|x| x.0 == head) {
            let got = self.import_patterns(conn, &path)?;
            if !got.error.is_empty() {
                out.errors.push(format!("{head}: {}", got.error));
            } else if !got.skipped_reason.is_empty() {
                out.errors.push(format!("{head}: 取り込みを見送りました({})", got.skipped_reason));
            } else if !got.missing {
                out.set(head, got.imported + got.updated + got.unchanged);
            }
        }
        for line in wb::ensure_guards(&path, &self.guards) {
            d.write(&format!("  {line}"));
            out.notes.push(line);
        }
        for spec in wb::specs().iter().filter(|s| out.has(s.sqlite_table)).collect::<Vec<_>>() {
            let same = dedupe::count_local(conn, spec.sqlite_table).map_or(0, |c| c.drop.len());
            if same > 0 {
                out.notes.push(format!("{}: 中身が同じ行が {same}件 あります(設定の「--fix を実行(重複を消す)」で消せます)", spec.sqlite_table));
            }
        }
        if out.imported.iter().any(|x| x.0 == PALLETS && x.1 != 0) {
            if let Err(m) = self.recompute(conn) {
                out.errors.push(format!("適合範囲の再計算: {m}"));
            }
        }
        if out.unreadable.is_empty() {
            src::note_source_read(&path);
        }
        Ok(out)
    }
    fn master_kept(&self, conn: &Connection, source: Option<&Path>, progress: &dyn Progress, range: (i64, i64)) -> Result<Outcome, String> {
        const KEY: &str = "マスタの取り込み";
        let _w = self.works.work(KEY);
        let out = self.master(conn, source, progress, range)?;
        if out.errors.is_empty() {
            log::ok(IMPORT, KEY);
        } else {
            log::failed(IMPORT, KEY, "共有を読めない", "共有の梱包資材マスタの取り込み", &out.errors.iter().take(3).cloned().collect::<Vec<_>>().join(" / "));
        }
        if !out.imported.is_empty() {
            self.revs.changed();
        }
        Ok(out)
    }
    fn ledger(&self, conn: &Connection, progress: &dyn Progress, range: (i64, i64)) -> Result<Outcome, String> {
        let (s, mut out) = (&self.sites, Outcome::default());
        let (found, second, dirs, files) = (s.find_lots(), s.find_lots2(), s.lot_dirs(), imports::lot_files());
        let pick = |v: &[(String, PathBuf)], t: &str| v.iter().find(|x| x.0 == t).map(|x| x.1.clone());
        for (t, f) in &files {
            self.describe(&format!("仕掛台帳 {f}"), pick(&found, t).as_deref(), &dirs);
        }
        if found.is_empty() {
            let (two, own) = (s.lot2(), s.lot2_files());
            let seen: Vec<String> = dirs.iter().enumerate().map(|(i, d)| {
                let names: Vec<&str> = if i > 0 && two.as_ref() == Some(d) { &own } else { &files }.iter().map(|x| x.1.as_str()).collect();
                describe_dir(d, &names)
            }).collect();
            out.errors.push(format!("仕掛台帳({})が第1パスに見つかりません。見た場所:\n  {}", files.iter().map(|x| x.1.clone()).collect::<Vec<_>>().join("・"), seen.join("\n  ")));
        }
        let (span, n) = ((range.1 - range.0).max(0), found.len() as i64);
        for (i, (t, p)) in found.iter().enumerate() {
            let i = i as i64;
            out.merge(self.import_lot(conn, t, p, pick(&second, t).as_deref(), progress, (range.0 + span * i / n, range.0 + span * (i + 1) / n))?);
        }
        let why = if sdb::listing_of(&s.lot()).is_some() { "ファイルがありません" } else { "フォルダに届きません" };
        for (t, f) in files.iter().filter(|x| pick(&found, &x.0).is_none()) {
            out.merge(self.lot_missing(conn, t, pick(&second, t).as_deref(), why)?);
            out.errors.push(format!("{f} が第1パスに無いため {t} は入れ替えていません({why})"));
        }
        test_lots::reapply(conn);
        Ok(out)
    }
    /// 設定の「マスタを取り込む」
    pub fn import_master(&self, conn: &Connection, source: Option<&Path>, progress: &dyn Progress) -> Result<Outcome, String> {
        self.told("マスタの取り込み", true, || self.master_kept(conn, source, progress, (0, 100)))
    }
    /// 設定の「仕掛台帳を取り込む」
    pub fn import_ledger(&self, conn: &Connection, progress: &dyn Progress) -> Result<Outcome, String> {
        self.told("仕掛台帳の取り込み", true, || self.ledger(conn, progress, (0, 100)))
    }
    /// 設定の「まとめて取り込む」
    pub fn import_all(&self, conn: &Connection, progress: &dyn Progress) -> Result<Outcome, String> {
        self.told("まとめて取り込み", true, || {
            let mut out = self.master_kept(conn, None, progress, (0, 50))?;
            out.merge(self.ledger(conn, progress, (50, 100))?);
            Ok(out)
        })
    }

    /// 二重登録の防止の覚え
    pub fn guards(&self) -> &Guards {
        &self.guards
    }
    /// マスタを直したあと、手元のその表をそろえる。画面の言葉の続き(「。手元も…」)
    pub fn follow(&self, conn: &Connection, path: Option<&Path>, table: &str) -> String {
        let threshold = imports::table_list("threshold");
        if ![imports::table_list("tables"), threshold.clone()].concat().iter().any(|t| t == table) {
            return "。".into();
        }
        let Some(path) = path else { return "。".into() };
        let out = match self.import_tables(conn, path, &[table.to_string()], &Quiet, (0, 100)) {
            Ok(out) => out,
            Err(m) => {
                log::warn("packaging_tool.master_admin.common", &format!("{table} を取り込み直せません: {m}"));
                return "。ただし手元に取り込めなかったので「まとめて取り込み」を押してください".into();
            }
        };
        let Some(n) = out.imported.iter().find(|x| x.0 == table).map(|x| x.1) else { return format!("。ただし手元に取り込めませんでした: {}", out.errors.join(" / ")) };
        let mut notes = vec![format!("手元も{n}件に更新しました")];
        self.revs.changed();
        if table == PALLETS || threshold.iter().any(|t| t == table) {
            notes.push(self.recompute(conn).map_or_else(|m| format!("ただし適合範囲の再計算に失敗しました({m})"), |_| "適合範囲も計算し直しました".into()));
        }
        let when = "ほかの端末は、次の取り込みのあとから効きます";
        notes.extend(match table {
            "プロテック条件" => Some(format!("この端末では開いているロットにもすぐ効きます(判定が変わったら選んだボードを外します)。{when}")),
            "梱包保護材" => Some(format!("この端末では開いているロットにもすぐ効きます(上下共用が変わったら選んだボードを外します)。{when}")),
            "パレット限定条件" => Some(format!("この端末では開いているロットにもすぐ効きます(限定に合わないパレットは外します)。{when}")),
            "外注条件" | "外注条件明細" => Some(format!("次にロットを開いたときから効きます(開いているロットは、ロット検索から開き直してください)。{when}")),
            "看板置き場" => Some(format!("この端末では在庫考慮の地図にもすぐ効きます。{when}")),
            "アクセス権限" => Some(format!("権限はこの端末ではすぐ効きます(開いているモードの権限を外したら、使えるモードへ切り替えます)。{when}")),
            _ => None,
        });
        if !out.errors.is_empty() {
            notes.push(format!("なお {}", out.errors.join(" / ")));
        }
        format!("。{}。", notes.join("、"))
    }

    // -------------------------------------------------------------- 起動時の自動取り込み
    fn stamp_table(&self, conn: &Connection) -> Result<(), String> {
        conn.execute_batch(&format!("CREATE TABLE IF NOT EXISTS [{STAMP_TABLE}] ( ファイル   TEXT PRIMARY KEY, 更新時刻   REAL NOT NULL, 取込日時   TEXT NOT NULL DEFAULT (datetime('now','localtime')))")).map_err(|e| e.to_string())
    }
    /// 読むか(前に取り込んだときから更新されているか)と、その理由
    pub fn reason(&self, conn: &Connection, path: &Path) -> Result<(bool, String), String> {
        self.stamp_table(conn)?;
        let at = match mtime(path) {
            Ok(t) => t,
            Err(x) => return Ok((false, format!("見に行けません({x})"))),
        };
        let row: Option<(f64, String)> = conn.query_row(&format!("SELECT 更新時刻, 取込日時 FROM [{STAMP_TABLE}] WHERE ファイル = ?"), [path.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        let now = when(at);
        Ok(match row {
            None => (true, format!("この場所から取り込んだ記録が無い(ファイルの更新 {now})")),
            Some((t, _)) if at > t + 1.0 => (true, format!("更新されている(前回取り込んだ時点 {} → いま {now})", when(t))),
            Some((t, day)) => (false, format!("前回取り込んだ時点({}、取り込んだのは {day})から更新時刻が進んでいない(いま {now})。中身を差し替えたのに読まれないときは、設定画面から手で取り込んでください", when(t))),
        })
    }
    pub fn mark(&self, conn: &Connection, path: &Path) -> Result<(), String> {
        self.stamp_table(conn)?;
        let Ok(at) = mtime(path) else { return Ok(()) };
        conn.execute(&format!("INSERT OR REPLACE INTO [{STAMP_TABLE}] (ファイル, 更新時刻) VALUES (?, ?)"), rusqlite::params![path.to_string_lossy(), at]).map(drop).map_err(|e| e.to_string())
    }
    /// 前に取り込んだときから変わったファイルだけ取り込む
    pub fn auto_import(&self, conn: &Connection, progress: &dyn Progress) -> Result<Outcome, String> {
        self.told("起動時の自動取り込み", false, || {
            let (s, d, mut out) = (&self.sites, self.diag(), Outcome::default());
            let master = s.find_material();
            let group: Vec<PathBuf> = [master.clone(), s.find_kanban(), s.find_threshold()].into_iter().flatten().collect();
            self.describe("梱包資材マスタ", master.as_deref(), &[s.master()]);
            let judge = |list: &[PathBuf]| -> Result<bool, String> {
                let mut any = false;
                for p in list {
                    let (read, why) = self.reason(conn, p)?;
                    d.write(&format!("  {}: {} ── {why}", if read { "読む" } else { "見送り" }, sdb::file_name(p)));
                    any |= read;
                }
                Ok(any)
            };
            let any = judge(&group)?;
            if let Some(m) = master.as_deref().filter(|_| any) {
                log::info(AUTO, &format!("自動取り込み(マスタ): {}", m.display()));
                let got = self.master_kept(conn, Some(m), progress, (0, 50))?;
                if got.unreadable.is_empty() {
                    for p in &group {
                        self.mark(conn, p)?;
                    }
                }
                out.merge(got);
            }
            let (found, second, dirs, files) = (s.find_lots(), s.find_lots2(), s.lot_dirs(), imports::lot_files());
            let pick = |v: &[(String, PathBuf)], t: &str| v.iter().find(|x| x.0 == t).map(|x| x.1.clone());
            for (t, f) in &files {
                self.describe(&format!("仕掛台帳 {f}"), pick(&found, t).as_deref(), &dirs);
            }
            for (t, p) in &found {
                let two = pick(&second, t);
                let group: Vec<PathBuf> = [Some(p.clone()), two.clone()].into_iter().flatten().collect();
                if !judge(&group)? {
                    continue;
                }
                log::info(AUTO, &format!("自動取り込み(仕掛台帳): {}", p.display()));
                let got = self.import_lot(conn, t, p, two.as_deref(), progress, (50, 100))?;
                if got.unreadable.is_empty() {
                    for p in &group {
                        self.mark(conn, p)?;
                    }
                }
                out.merge(got);
            }
            let why = if sdb::listing_of(&s.lot()).is_some() { "ファイルがありません" } else { "フォルダに届きません" };
            for (t, _) in files.iter().filter(|x| pick(&found, &x.0).is_none()) {
                out.merge(self.lot_missing(conn, t, pick(&second, t).as_deref(), why)?);
            }
            Ok(out)
        })
    }

    // -------------------------------------------------------------- 重複を消す
    /// 共有の重複を消して取り込み直す。(うまくいったか, 画面に出す文)
    pub fn fix(&self, conn: &Connection, progress: &dyn Progress) -> Result<(bool, String), String> {
        let Some(path) = self.sites.find_material() else {
            let fixed = dedupe::Fixed { error: self.sites.material_missing_why(), ..Default::default() };
            return Ok((false, format!("{}\n取り込み直しはしていません(共有の重複を消せなかったため)。", fixed.summary())));
        };
        let fixed = dedupe::fix_shared(&path);
        if !fixed.ok() {
            return Ok((false, format!("{}\n取り込み直しはしていません(共有の重複を消せなかったため)。", fixed.summary())));
        }
        let imported = self.import_master(conn, Some(&path), progress)?;
        let (removed, left) = (dedupe::fix_local(conn)?, dedupe::local_duplicates(conn));
        let say = |v: &[(String, usize)]| v.iter().map(|(t, n)| format!("{t} {n}件")).collect::<Vec<_>>().join("、");
        let mut l = vec![fixed.summary()];
        if !removed.is_empty() {
            l.push(format!("この端末の重複を消しました: {}", say(&removed)));
        }
        l.push(if left.is_empty() { "この端末の重複も無くなりました。ほかの端末も、次の取り込み(起動時・倉庫連携の見張り・設定の取り込み)で直ります。".into() } else { format!("この端末にはまだ重複が残っています: {}", say(&left)) });
        l.extend([String::new(), "【取り込み直しの結果】".into(), imported.summary()]);
        Ok((imported.ok() && left.is_empty(), l.join("\n")))
    }
}
