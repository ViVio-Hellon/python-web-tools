//! 設定の画面の中身(元: `presenters/settings.py`): 共有フォルダの点検・この端末の様子・保存
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pt_biz::access::{self, mode_label, mode_permission, Resolver, Rule, MODES, TABLE as RIGHTS};
use pt_biz::distribution as dist;
use pt_biz::imports::{self, comma};
use pt_biz::local_db::get_connection;
use pt_biz::pyjson::py_str_plain;
use pt_biz::pynum::strip;
use pt_biz::source_db::{self as sdb, Probe, SourceConnection, WAY_COPY};
use pt_biz::{board_usage, dedupe, locations, log, lot_first_failures as fails, lot_query, master_admin, pallet_fit, patterns, settings::MIN_LENGTH, spec_sheet, sync_sources, writeback as wb};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use crate::bounded::{wait_seconds, Flight};
use crate::frame::{App, Ctx};
use crate::sites::{resolve, Sites};
use crate::web::truthy;

const NAME: &str = "packaging_tool.presenters.settings";
const SAMPLE: usize = 3;
const STATUS_WAIT: f64 = 2.0;
const STATUS_RETRY_MS: i64 = 3000;
const LS4: &str = "LS4LOT";
const LS4_TABLE: &str = "仕掛";
const SELECTION_LOG_DAYS: i64 = 60;

pub const TABS: [(&str, &str); 14] = [("run", "取り込みと反映"), ("status", "いまの状態"), ("master", "マスタ管理"), ("source", "取り込み元"), ("behavior", "動作"), ("password", "パスワード"), ("distribution", "配布設定"), ("filters", "よく使う条件"),
    ("worklines", "作業ライン"), ("boards", "ボード人気度"), ("maintenance", "保守"), ("history", "最近の結果"), ("logs", "ログ"), ("storage", "保存場所")];
pub const TARGETS: [(&str, &str, &str); 3] = [("all", "まとめて取り込み", "梱包資材マスタと仕掛台帳の両方を読み直します"), ("master", "マスタだけ", "梱包資材マスタ(パレット・ボード・アングル等)"), ("lot", "仕掛台帳だけ", "SIKALOT / SIKAHIKI / SIKAODR の3ファイル")];

// ------------------------------------------------------------------ 節と確かめ
#[derive(Debug, Clone, Copy, PartialEq)]
enum Level {
    Ng,
    Warn,
    Ok,
    Info,
}
use Level::{Info, Ng, Ok as Good, Warn};
impl Level {
    fn key(self) -> &'static str {
        match self { Ng => "ng", Warn => "warn", Good => "ok", Info => "info" }
    }
    fn label(self) -> &'static str {
        match self { Ng => "足りません", Warn => "要確認", Good => "問題なし", Info => "情報" }
    }
    fn worst(all: impl Iterator<Item = Level> + Clone) -> Level {
        [Ng, Warn, Good].into_iter().find(|l| all.clone().any(|x| x == *l)).unwrap_or(Info)
    }
}
pub fn level_labels() -> J {
    json!({"ok": Good.label(), "warn": Warn.label(), "ng": Ng.label(), "info": Info.label()})
}
#[derive(Debug, Clone)]
struct Check {
    label: String,
    value: String,
    level: Level,
    detail: String,
}
type Fix = (&'static str, &'static str);
const FIX_SOURCE: Fix = ("置き場所を直す", "source");
const FIX_ACCESS: Fix = ("マスタ管理でアクセス権限を編集", "master");
const FIX_IMPORT: Fix = ("取り込み直す", "run");
const FIX_DEDUPE: Fix = ("--fix を実行(重複を消す)へ", "run");

#[derive(Debug, Clone)]
struct Section {
    title: &'static str,
    mark: &'static str,
    checks: Vec<Check>,
    fix: Option<Fix>,
}
impl Section {
    fn new(title: &'static str, mark: &'static str) -> Section {
        Section { title, mark, checks: vec![], fix: None }
    }
    fn add(&mut self, label: impl Into<String>, value: impl Into<String>, level: Level, detail: impl Into<String>) {
        self.checks.push(Check { label: label.into(), value: value.into(), level, detail: detail.into() });
    }
    fn level(&self) -> Level {
        Level::worst(self.checks.iter().map(|c| c.level))
    }
    fn to_json(&self) -> J {
        let level = self.level();
        json!({"title": self.title, "level": level.key(), "mark": self.mark, "badge_tone": match level { Ng | Warn => "ng", Good => "ok", Info => "accent" }, "label": level.label(),
               "action": self.fix.map(|(label, tab)| json!({"label": label, "tab": tab})),
               "checks": self.checks.iter().map(|c| json!({"label": c.label, "value": c.value, "level": c.level.key(), "detail": c.detail})).collect::<Vec<_>>()})
    }
}
fn shown(p: &Path) -> String {
    p.display().to_string()
}
fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
fn suffixes() -> String {
    sdb::SUFFIXES.join(" / ")
}

// ------------------------------------------------------------------ 共有フォルダの点検(待つのは上限まで)
/// 共有フォルダを見て分かったこと
#[derive(Clone)]
struct Facts {
    material: Option<PathBuf>,
    probe: Option<Probe>,
    /// 二重登録の防止で効いていないもの(確かめられなければ None)
    guard: Option<Vec<String>>,
    no_lots: bool,
    sections: [Section; 3],
    at: String,
    signature: J,
}
pub struct Status {
    flight: Arc<Flight<Facts>>,
    last: Arc<Mutex<Option<Facts>>>,
}
impl Default for Status {
    fn default() -> Self {
        Status { flight: Flight::new("設定画面の状態の確認"), last: Arc::default() }
    }
}
fn signature(s: &Sites) -> J {
    let dirs: Vec<String> = s.lot_dirs().iter().map(|d| shown(d)).collect();
    json!([shown(&s.master()), dirs, shown(&s.kanban()), shown(&s.threshold()), s.ls4().map(|d| shown(&d)), second_names(s)])
}
fn gather(s: &Sites, db: &Path) -> Facts {
    let signature = signature(s);
    let material = s.find_material();
    let probe = material.as_deref().map(sdb::probe);
    let guard = material.as_deref().filter(|_| probe.as_ref().is_some_and(Probe::ok)).and_then(guard_broken);
    let lots = s.find_lots();
    let names = s.names();
    let kanban = plain_section("看板マスタ", "看", s.find_kanban().as_deref(), &s.kanban(), &names.kanban, "kanban", "在庫薄警告(Form状態管理・看板_*)を使わないなら、このままで構いません。");
    let threshold = plain_section("パレット閾値マスタ", "閾", s.find_threshold().as_deref(), &s.threshold(), &names.threshold, "threshold",
        "いまは手元に入れてある基準表の初期値で動いています ── 資材課が直した値を使うには、このファイルの置き場所を指してください。");
    Facts { material, probe, guard, no_lots: lots.is_empty(), sections: [kanban, threshold, lot_section(s, db, &lots)], at: chrono::Local::now().format("%H:%M:%S").to_string(), signature }
}
impl Status {
    fn look(&self, app: &App, wait: f64) -> crate::bounded::Outcome<Facts> {
        let (sites, db, last) = (app.hub.world.sync.sites.clone(), app.conf.db.clone(), self.last.clone());
        self.flight.run(wait, None, move || {
            let facts = gather(&sites, &db);
            *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(facts.clone());
            Ok(facts)
        })
    }
    /// 待たずに始める(画面の用意と並べて進める)
    pub fn start(&self, app: &App) {
        self.look(app, 0.0);
    }
    /// (見えたこと, まだ確かめている途中か)。間に合わなければ前の結果を出す
    fn facts(&self, app: &App, fresh: bool) -> (Option<Facts>, bool) {
        let wait = wait_seconds(STATUS_WAIT);
        if fresh {
            self.flight.wait_idle(wait);
        }
        let sign = signature(&app.hub.world.sync.sites);
        let mut got = self.look(app, wait);
        if matches!(&got.value, Some(Ok(f)) if f.signature != sign) {
            got = self.look(app, wait);
        }
        match got.value {
            Some(Ok(f)) if f.signature == sign => return (Some(f), false),
            Some(Err(m)) => log::warn(NAME, &format!("設定画面の状態を確かめられませんでした: {m}")),
            _ => {}
        }
        (self.last.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|f| f.signature == sign), true)
    }
}
fn waiting_section(facts: Option<&Facts>) -> Section {
    let mut s = Section::new("共有フォルダの確認", "待");
    match facts {
        None => s.add("取り込み元", "確かめています", Info, "共有フォルダの応答を待っています。終わったらこの面を出し直します。そのあいだも、取り込み・取り込み元・動作・ログの面は使えます。"),
        Some(f) => s.add("取り込み元", "確かめ直しています", Info, format!("共有フォルダの応答に時間がかかっているので、{} に確かめた結果を出しています。終わったらこの面を出し直します。", f.at)),
    }
    s
}

// ------------------------------------------------------------------ ファイルの開き方
fn why_unreadable(p: &Probe) -> String {
    let mut facts = vec![format!("大きさ {} バイト", comma(p.size as i64))];
    if !p.sidecars.is_empty() {
        facts.push(format!("付き添いファイル {}", p.sidecars.join(" / ")));
    }
    let facts = facts.join(", ");
    let tried = p.attempts.iter().map(|(n, w)| format!("{n}={}", if w.is_empty() { "OK" } else { w })).collect::<Vec<_>>().join("、");
    if !p.is_sqlite {
        return format!("先頭が sqlite3 の印ではありません({facts})。名前だけ変えた別形式のファイル(Access 等)ではないか、変換が途中で止まっていないかを確かめてください。");
    }
    if p.sidecars.iter().any(|x| x == "wal") {
        return format!("WAL のまま置かれています({facts})。共有フォルダの上では WAL のファイルは開けません。変換したPCで `PRAGMA journal_mode=DELETE;` を実行してから置き直してください。試した順: {tried}");
    }
    format!("{facts}。他のアプリ(変換ツール・Access 等)が掴んでいないか、共有フォルダの読み取り権限があるかを確かめてください。試した順: {tried}")
}
fn why_normal(p: &Probe) -> String {
    if p.opened_by != WAY_COPY {
        return "共有の上から直接読めています。".into();
    }
    let mut note = String::from("読むたびに手元へ写してから読んでいます。共有のファイルを開いたままにすると、変換する側が新しいファイルに置き換えられず、共有に `.pending_…` が溜まるためです(中身が変わったときだけ写し直します)。");
    if p.journal.eq_ignore_ascii_case("wal") {
        note += "なおこのファイルは WAL です。変換したPCで `PRAGMA journal_mode=DELETE;` を実行して置き直すと、共有の上でも開けるようになります(必須ではありません)。";
    }
    note
}
fn why_detoured(p: &Probe) -> String {
    let broke = p.failures().iter().map(|(n, w)| format!("{n}: {w}")).collect::<Vec<_>>().join(" / ");
    let mut tail = String::new();
    if p.opened_by == WAY_COPY {
        tail += "いまは手元へ写して読んでいるので動いていますが、置かれ方に手当てが要ります。";
        if p.journal.eq_ignore_ascii_case("wal") {
            tail += "元が WAL です。変換したPCで `PRAGMA journal_mode=DELETE;` を実行して置き直してください。";
        }
    }
    format!("通らなかった開き方があります({broke})。{tail}")
}
fn opening_check(s: &mut Section, p: &Probe) {
    if p.normal() {
        s.add("開き方", &p.opened_by, Good, why_normal(p));
    } else {
        s.add("開き方", &p.opened_by, Warn, why_detoured(p));
    }
}
fn encoding_check(s: &mut Section, p: &Probe) {
    if p.encoding.is_empty() {
        return;
    }
    let cp932 = p.encoding == "cp932";
    let how = if cp932 { "中の日本語がCP932で入っていると判断しました。読むときに変換します。" } else { "中の日本語がUTF-8で入っていると判断しました。そのまま読みます。" };
    s.add("文字の入れ方", if cp932 { "Shift-JIS(CP932)" } else { "UTF-8" }, Info, format!("{how}  ここが実際と食い違っていると文字化けします(化けているのにここが合っていれば、元のファイル側の問題です)。"));
}
fn tables_check(s: &mut Section, p: &Probe, want: &[String]) {
    let missing: Vec<&str> = want.iter().filter(|t| !p.tables.contains(t)).map(String::as_str).collect();
    if missing.is_empty() {
        s.add("テーブル", format!("{}個", p.tables.len()), Good, "");
    } else {
        s.add("テーブル", format!("{}個(不足 {}件)", p.tables.len(), missing.len()), Warn, format!("取り込む予定なのに無い: {}", missing.join(", ")));
    }
}
/// 看板マスタ・パレット閾値マスタの節(無くても動くもの)
fn plain_section(title: &'static str, mark: &'static str, path: Option<&Path>, dir: &Path, name: &str, kind: &str, without: &str) -> Section {
    let mut s = Section::new(title, mark);
    let Some(path) = path else {
        s.add("ファイル", "見つかりません", Warn, format!("探した場所: {}(名前は {name}。拡張子 {} を見ます)。{without}", dir.display(), suffixes()));
        s.fix = Some(FIX_SOURCE);
        return s;
    };
    s.add("ファイル", name_of(path), Good, shown(path));
    let p = sdb::probe(path);
    if !p.ok() {
        s.add("中身", "開けませんでした", Ng, why_unreadable(&p));
        s.fix = Some(FIX_SOURCE);
        return s;
    }
    opening_check(&mut s, &p);
    tables_check(&mut s, &p, &imports::table_list(kind));
    s
}
fn guard_broken(path: &Path) -> Option<Vec<String>> {
    let src = SourceConnection::open(path).ok()?;
    let have = src.table_names().ok()?;
    let mut out: Vec<String> = wb::specs().iter().filter(|sp| have.iter().any(|t| t == sp.access_table)).map(|sp| wb::guard_state(&src, sp)).filter(|g| !g.ok()).map(|g| g.why()).collect();
    out.extend(patterns::guard_state(&src).filter(|w| !w.is_empty()));
    Some(out)
}

// ------------------------------------------------------------------ 梱包資材マスタ
fn material_section(app: &App, conn: &Connection, f: &Facts) -> Section {
    let sites = &app.hub.world.sync.sites;
    let mut s = Section::new("梱包資材マスタ", "材");
    local_master(&mut s, app, conn);
    let Some(path) = &f.material else {
        s.add("ファイル", "見つかりません", Ng, format!("探した場所: {}(名前は {}。拡張子 {} を見ます)", sites.master().display(), sites.names().material, suffixes()));
        s.fix = Some(FIX_SOURCE);
        return s;
    };
    s.add("ファイル", name_of(path), Good, shown(path));
    link_check(&mut s, path, conn);
    let p = f.probe.clone().unwrap_or_default();
    if !p.ok() {
        s.add("中身", "開けませんでした", Ng, why_unreadable(&p));
        s.fix = Some(FIX_SOURCE);
        return s;
    }
    opening_check(&mut s, &p);
    encoding_check(&mut s, &p);
    let (kanban, optional) = (imports::table_list("kanban"), imports::table_list("optional"));
    let want: Vec<String> = imports::table_list("tables").into_iter().filter(|t| !kanban.contains(t) && !optional.contains(t)).collect();
    tables_check(&mut s, &p, &want);
    let none: Vec<&str> = optional.iter().filter(|t| !p.tables.contains(t)).map(String::as_str).collect();
    if !none.is_empty() {
        s.add("任意のテーブル", format!("{}件が未作成", none.len()), Info, format!("無くても動きます: {}", none.join(", ")));
    }
    let broken = f.guard.clone().or_else(|| guard_broken(path)).unwrap_or_default();
    if !broken.is_empty() {
        s.add("二重登録の防止", format!("効いていません({}件)", broken.len()), Warn, broken.join("  "));
    }
    s
}
fn link_check(s: &mut Section, path: &Path, conn: &Connection) {
    let Ok(previous) = wb::remembered(conn) else { return };
    let current = shown(path);
    let Some(prev) = previous.filter(|p| !wb::same_place(p, &current)) else {
        s.add("つながっている共有", path.parent().map(name_of).unwrap_or_default(), Good, format!("この端末の中身は {current} のものです"));
        return;
    };
    let pending = wb::unsent_all(conn).iter().map(|x| x.1).sum();
    let link = wb::Link { current: current.clone(), previous: Some(prev.clone()), pending, switched: false };
    if link.blocked() {
        s.add("つながっている共有", "置き場所が変わりました", Ng, link.why());
    } else {
        s.add("つながっている共有", "置き場所が変わりました", Info, format!("前: {prev} → いま: {current}。送る物は残っていないので、次の取り込みで中身を入れ替えて、こちらに切り替えます"));
    }
}
/// 手元の写しの様子(共有に届かなくても分かること)
fn local_master(s: &mut Section, app: &App, conn: &Connection) {
    match app.hub.settings.state() {
        ("broken", why) => s.add("設定ファイル", "壊れていて読めません", Warn, format!("{why}。前に読めた値で動いていますが、設定の保存と配布設定の読み込みはしません(ほかの設定を消さないため)。ファイルを直すか、消すと既定値から始まります。")),
        ("unreadable", why) => s.add("設定ファイル", "いま読めません", Warn, format!("{why}。ほかが一時的に掴んでいるのかもしれません。読めるようになるまで保存はしません。")),
        _ => {}
    }
    for spec in wb::specs() {
        let same = dedupe::count_local(conn, spec.sqlite_table).map_or(0, |c| c.drop.len());
        if same > 0 {
            s.add("重複", format!("{} に {same}件", spec.sqlite_table), Warn, "この端末の手元のDBに、中身がまったく同じ行があります(同じ1件が2回以上入ったもの)。「取り込み」の面の「--fix を実行(重複を消す)」を押すと消えます。");
            s.fix = Some(FIX_DEDUPE);
        }
    }
    let copies = patterns::local_copies(conn);
    if copies > 0 {
        s.add("重複", format!("{} に写し {copies}件", patterns::HEADER), Warn, "同じ1件の実績(登録日時・中身が同じ)が何件も入っています。共有の梱包資材マスタから取り込んだものです。「取り込み」の面の「--fix を実行(重複を消す)」を押すと、控えを取ってから共有の写しを消し、この端末も取り込み直します(ほかの端末は次の取り込みで直ります)。");
        s.fix = Some(FIX_DEDUPE);
    }
    let loose = pallet_fit::loose_key_rows(conn);
    if !loose.is_empty() {
        let sample = loose.iter().take(SAMPLE).map(|m| format!("{}→{}", m.2, m.3)).collect::<Vec<_>>().join("、");
        s.add("書き方のゆれ", format!("パレットマスタに {}件", loose.len()), Warn, format!("{sample}{}。そろえて拾っているので選定は通りますが、マスタ側をそろえておくと確実です。「適合範囲を再計算」を押すと、どの行かが全部出ます。", more(loose.len(), "件")));
    }
    let dupes = master_admin::local_dupes(conn);
    if !dupes.is_empty() {
        let sample = dupes.iter().take(SAMPLE).map(|g| g.describe()).collect::<Vec<_>>().join("、");
        s.add("発注コードの重複", format!("パレットマスタに {}種({}行)", dupes.len(), dupes.iter().map(|g| g.rows.len()).sum::<usize>()), Warn,
            format!("{}。例: {sample}{}。同じコードが別の品物を指すと、倉庫がどちらを用意するか決められません。「マスタ管理」で PalletMaster を開き「発注コードの重複だけ」を押すと全部出ます(直すのは Access の PalletMaster か、マスタ管理で)。", master_admin::dup_summary(&dupes), more(dupes.len(), "種")));
    }
    let garbled = imports::mojibake_rows(conn);
    if !garbled.is_empty() {
        let detail = garbled.iter().map(|(t, n)| format!("{t} {n}件")).collect::<Vec<_>>().join(" / ");
        s.add("文字化けした行", format!("{}件", garbled.iter().map(|x| x.1).sum::<i64>()), Warn, format!("{detail}。取り込み元をUTF-8として決め打ちで読んでいたころに入った字です(読み方は直しました)。**置き換わった字は戻らない**ので、「まとめて取り込み」を押して入れ直してください。"));
        s.fix = Some(FIX_IMPORT);
    }
    let empty = imports::missing_master_tables(conn);
    if empty.is_empty() {
        s.add("手元の中身", "取り込み済み", Good, "");
    } else {
        s.add("手元の中身", format!("{}件が空", empty.len()), Ng, format!("空のまま: {}。「まとめて取り込み」を押してください。", empty.join(" / ")));
    }
}
fn more(n: usize, unit: &str) -> String {
    if n > SAMPLE { format!(" ほか{}{unit}", n - SAMPLE) } else { String::new() }
}

// ------------------------------------------------------------------ 仕掛台帳
fn lot_section(s: &Sites, db: &Path, lots: &[(String, PathBuf)]) -> Section {
    let files = imports::lot_files();
    let first = |t: &str| files.iter().find(|f| f.0 == t).map_or("", |f| f.1.as_str());
    let (total, mut sec) = (files.len(), Section::new("仕掛台帳", "台"));
    sec.add("そろい具合", format!("{}/{total} ファイル", lots.len()), if lots.len() == total { Good } else if lots.is_empty() { Ng } else { Warn }, "");
    for (table, file) in &files {
        match lots.iter().find(|l| l.0 == *table) {
            Some((_, p)) => sec.add(file, shown(p), Good, ""),
            None => sec.add(file, "見つかりません", Ng, ""),
        }
    }
    if let Some((_, p)) = lots.first() {
        encoding_check(&mut sec, &sdb::probe(p));
    }
    sec.add("探した場所", s.lot_dirs().iter().map(|d| shown(d)).collect::<Vec<_>>().join(" → "), Info, "第1パスだけを読みます。第2パスは、第1パスが3回続けて読めなかったとき(無い・開けない・0行・届かない)だけ、手元に無いロット・受注を足すのに使います(手元を入れ替えることはしません)");
    for i in get_connection(db).map(|c| fails::current(&c)).unwrap_or_default() {
        sec.add(format!("第1パス {}", i.table), format!("{}回続けて読めていません({} から)", i.count, i.since), if i.second_used { Ng } else { Warn }, fails::note(&i));
    }
    if let Some(second) = s.lot2() {
        let extra = s.find_lots2();
        sec.add("2つ目の置き場所", format!("{}({}/{total} ファイル)", second.display(), extra.len()), if extra.is_empty() { Warn } else { Good },
            "1つ目を読めたときは、1つ目に無いロット・受注を取り込みのあとに2つ目から足します(同じものは1つ目を使う)。1つ目が読めないときは、3回続いてから(1回は1分以上あけて数えます)手元に無い分だけ2つ目から足します");
        for (table, file) in s.lot2_files() {
            let one = first(&table);
            let Some((_, p)) = extra.iter().find(|l| l.0 == table) else {
                sec.add(format!("2つ目 {file}"), "見つかりません", Warn, format!("{one} の2つ目として探す名前です"));
                continue;
            };
            let lacking = second_lacks(p, &table);
            if lacking.is_empty() {
                sec.add(format!("2つ目 {file}"), shown(p), Good, format!("{one} の2つ目。要る列はそろっています"));
            } else {
                let box_note = if lacking.iter().any(|c| c == "設計_設備ｺｰｽ") { "設計_設備ｺｰｽ が無いと、2つ目から出したロットは BOX かどうか分かりません" } else { "" };
                sec.add(format!("2つ目 {file}"), format!("足りない列: {}", lacking.join(", ")), Warn, format!("{one} の2つ目として読みますが、要る列が足りません(ファイル名は変えてよいが、中身の要る列はそろえる約束です)。{box_note}"));
            }
        }
    }
    ls4_checks(&mut sec, s);
    if lots.len() < total {
        sec.fix = Some(FIX_SOURCE);
    }
    sec
}
/// 2つ目のファイルに足りない列
fn second_lacks(path: &Path, table: &str) -> Vec<String> {
    let data = imports::data();
    let source = data["lot_source"].as_str().unwrap_or(LS4_TABLE);
    let want: Vec<String> = data["lots"][table].as_array().into_iter().flatten().filter_map(|c| c[1].as_str().map(String::from)).collect();
    let may: Vec<String> = data["optional_columns"][table].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect();
    sync_sources::second_missing_columns(&sdb::columns(path, source, false).unwrap_or_default(), &want, &may)
}
fn ls4_checks(sec: &mut Section, s: &Sites) {
    let mut places = vec![];
    match s.ls4() {
        None => sec.add("LS4LOT(1つ目)", "置き場所を設定していません", Info, "LS4LOT は仕掛台帳(SIKALOT・SIKAHIKI・SIKAODR)とは別の置き場所です。空なら見ません"),
        Some(d) => places.push(("LS4LOT(1つ目)", d, s.ls4_name())),
    }
    places.extend(s.lot2().map(|d| ("LS4LOT(2つ目)", d, s.ls4_name2())));
    for (label, dir, name) in places {
        let Some(path) = sdb::find_named(&dir, &name) else {
            sec.add(label, "見つかりません", Warn, format!("{} に {name} を探しました", dir.display()));
            continue;
        };
        let p = sdb::probe(&path);
        if !p.ok() {
            sec.add(label, "読めません", Warn, format!("{}: {}", path.display(), p.error));
        } else if !p.tables.iter().any(|t| t == LS4_TABLE) {
            sec.add(label, format!("表「{LS4_TABLE}」がありません"), Warn, format!("{} にある表: {}", path.display(), if p.tables.is_empty() { "なし".into() } else { p.tables.join(", ") }));
        } else if !p.normal() {
            sec.add(label, shown(&path), Warn, why_detoured(&p));
        } else {
            sec.add(label, shown(&path), Good, format!("{}で読めました(表「{LS4_TABLE}」あり)。このツールはまだ LS4LOT の中身を使っていません", p.opened_by));
        }
    }
}

// ------------------------------------------------------------------ この端末
fn access_section(app: &App, conn: &Connection, rules: &[Rule]) -> Section {
    let (mut s, who) = (Section::new("この端末の権限", "権"), &app.hub.who);
    let grant = Resolver::default().resolve(conn, who);
    let me = grant.identity.label();
    s.add("ログインID / PC名", &me, Info, "Windows から取った値です。画面からは変えられません。");
    let (allowed, codes) = (grant.allowed_modes(), access::summarize(&grant.codes.iter().cloned().collect::<Vec<_>>()));
    let labels = |m: &[&str]| m.iter().map(|k| mode_label(k)).collect::<Vec<_>>().join(" / ");
    s.add("使えるモード", if allowed.is_empty() { "なし".into() } else { labels(&allowed) }, if allowed.is_empty() { Ng } else { Good }, format!("持っている権限: {}", if codes.is_empty() { "なし".into() } else { codes.join(", ") }));
    let state = access::line_state(rules, who);
    let (admin, leader) = (state["admin"] == true, state["leader"] == true);
    let mine: Vec<&str> = state["lines"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
    let value = if admin { "すべて(Administrator)".into() } else if mine.is_empty() { "登録されていません".into() } else { mine.join(" / ") };
    if mine.is_empty() {
        s.add("作業ライン", value, Info, format!("{RIGHTS} の、この端末({me})の行の「権限」にラインを正規の呼び名で書くと({}。L1・LS は読みません)、そのラインの予定ロットがロット検索に知らせとして届きます。{}", access::OFFICIAL.join(" / "), state["near_text"].as_str().unwrap_or("")));
    } else {
        s.add("作業ライン", value, Good, "このラインに入れた予定ロットが、ロット検索に知らせとして届きます。");
    }
    let table = access::registered_lines(rules);
    let on = |k: &str| table.iter().find(|t| t.0 == k).map_or(String::new(), |t| t.1.join(", "));
    let or_none = |t: String| if t.is_empty() { "なし".to_string() } else { t };
    let used = access::OFFICIAL.iter().filter(|n| !on(n).is_empty()).count();
    s.add("登録ライン", format!("{used} / {} ライン", access::OFFICIAL.len()), Info, format!("{RIGHTS} の「権限」に書いてあるライン(どの端末に知らせが届くか): {} / 作業長: {} / Administrator(すべてのライン): {}。「なし」のラインに入れた予定ロットは、Administrator の端末にしか届きません。",
        access::OFFICIAL.iter().map(|n| format!("{n}: {}", or_none(on(n)))).collect::<Vec<_>>().join(" / "), or_none(on(access::LEADER)), or_none(on(access::ADMINISTRATOR))));
    if leader {
        s.add("作業長", if admin { "はい(Administrator)" } else { "はい" }, Good, "倉庫連携の「作業予定ライン」でロットをラインに入れられます。");
    } else {
        s.add("作業長", "いいえ", Info, format!("「作業予定ライン」を送れるのは作業長の端末だけです。{RIGHTS} の、この端末({me})の行の「権限」に「作業長」(すべてのラインも持たせるなら Administrator)と書きます。"));
    }
    s.add("マスタを直すパスワードの入力欄", "この画面の「動作」タブ「マスタ編集の認証」欄", Info, format!("{RIGHTS}を含め、マスタを直すには資材モードに加えて管理者パスワードが要ります。入力は設定画面の「動作」タブにある「マスタ編集の認証」で行います(この端末で一度通せば、他の画面からもそのまま使えます)。パスワードそのものはここには出しません。"));
    let id = |t: &str, alone: &str| if t.is_empty() { format!("(空で{alone}だけでもよい)") } else { t.to_string() };
    let row = format!("ログインID = {} / PC名 = {}", id(&grant.identity.login_id, "PC名"), id(&grant.identity.pc_name, "ID"));
    let all_codes = access::permissions();
    if grant.reason.is_empty() {
        s.add("権限の出どころ", format!("{RIGHTS} の {}行", grant.matched.len()), Good, grant.matched.iter().map(|r| format!("{} → {}", r.condition_label(), r.own_codes().join(", "))).collect::<Vec<_>>().join(" / "));
        let missing: Vec<&str> = MODES.iter().map(|m| m.key).filter(|m| !allowed.contains(m)).collect();
        if !missing.is_empty() {
            let codes = missing.iter().map(|m| format!("{}({}モード)", mode_permission(m), mode_label(m))).collect::<Vec<_>>().join(", ");
            s.add("他のモードを使うには", format!("{} は未許可", labels(&missing)), Info, format!("資材モードを持つ人に「設定 > マスタ管理 > {RIGHTS}」で次の行を足してもらってください: {row} / 権限 = {codes}。"));
            s.fix = Some(FIX_ACCESS);
        }
    } else {
        let codes = all_codes.iter().map(|p| format!("{}({})", p.0, p.1)).collect::<Vec<_>>().join(", ");
        s.add("権限の出どころ", "既定を使っています", Warn, format!("{}。直すには、資材モードを持つ人に「設定 > マスタ管理 > {RIGHTS}」で次の行を足してもらってください: {row} / 権限 = 使いたいモードのコード({codes})。自分がその資材モードを持っていれば、下のボタンから直接開けます。", grant.reason));
        s.fix = Some(FIX_ACCESS);
    }
    for p in access::problems(rules, who) {
        s.add("マスタの問題", "確認してください", Warn, p);
    }
    let foreign = access::foreign_codes(rules);
    if !foreign.is_empty() {
        s.add("ほかのツールの権限", format!("{}種類を読み飛ばしています", foreign.len()), Info, format!("{RIGHTS} の権限の列には、本ツールでは読まない値があります(ほかのツール用として読み飛ばしています。直す必要はありません): {}", foreign.join(", ")));
    }
    s.add("使える権限コード", all_codes.len().to_string(), Info, all_codes.iter().map(|p| format!("{} = {}", p.0, p.1)).collect::<Vec<_>>().join(" / "));
    s
}
fn version_problem(v: &str) -> String {
    let parts: Vec<&str> = v.split('.').collect();
    if parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        return String::new();
    }
    format!("版の書き方が違います: {}。config/app.json の version は「1.0.0」のように数字3つで書いてください。", pt_biz::pyjson::py_repr_str(v))
}
fn terminal_section(app: &App) -> Section {
    let (mut s, conf) = (Section::new("この端末", "端"), &app.conf);
    s.add("手元のデータベース", shown(&conf.db), Info, "");
    s.add("ログ", shown(&app.hub.world.sync.sites.logs()), Info, "");
    s.add("読み取り方式", "sqlite3", Good, "取り込み元が sqlite3 なので、追加のドライバは要りません");
    let problem = version_problem(&conf.version);
    s.add("バージョン", format!("VER{}", conf.version), if problem.is_empty() { Info } else { Warn }, problem);
    s.add("アプリの置き場所", shown(&conf.root), Info, "版が古いときは、入れ替えたフォルダとここが同じか確かめてください");
    s.add("Python", "使っていません", Info, "");
    s
}

// ------------------------------------------------------------------ 画面に出す形
fn text_of(s: &Sites, key: &str) -> String {
    s.settings.get(key).and_then(|v| v.as_str().map(|t| strip(t).to_string())).unwrap_or_default()
}
/// 打たれたまま(空なら、いま使う場所)
fn typed(s: &Sites, keys: &[&str], now: PathBuf) -> String {
    keys.iter().map(|k| text_of(s, k)).find(|t| !t.is_empty()).unwrap_or_else(|| shown(&now))
}
fn first_names() -> Vec<(String, String)> {
    imports::lot_files().into_iter().chain([(LS4.to_string(), format!("{LS4}.sqlite3"))]).collect()
}
fn second_names(s: &Sites) -> Vec<(String, String)> {
    s.lot2_files().into_iter().chain([(LS4.to_string(), s.ls4_name2())]).collect()
}
fn usage(conn: &Connection) -> J {
    let line = |r: &board_usage::Popular| json!({"width": r.width, "length": r.length, "board_type": r.board_type, "sheets": r.sheets, "times": r.times, "share": r.share, "last_used_at": r.last, "used": r.sheets > 0});
    let (got, unsent) = (board_usage::popularity(conn, ""), board_usage::unsent_sheets(conn));
    let top = got.rows.first().filter(|r| r.sheets > 0).map(|t| format!("よく使うのは {} {}×{}({}%)", t.board_type, t.width, t.length, pt_biz::pynum::repr(t.share))).unwrap_or_default();
    let mut summary = if !top.is_empty() { format!("{top} / 全端末の累計 {}枚", got.total) } else if got.rows.is_empty() { "0 件".into() } else { "まだ使われていません".into() };
    if unsent > 0 {
        summary += &format!("(うち、この端末からまだ送れていない {unsent}枚)");
    }
    json!({"unsent_sheets": unsent, "summary": summary, "rows": got.rows.iter().map(line).collect::<Vec<_>>(), "unlisted": got.unlisted.iter().map(line).collect::<Vec<_>>(), "total_sheets": got.total, "top": top})
}
/// 配布設定で使うもの(置き場所・この端末の図)
pub fn dist_env(app: &App) -> dist::Env<'_> {
    let (root, db) = (&app.conf.root, &app.conf.db);
    let map = |f: &dyn Fn(&str) -> PathBuf| dist::MAPS.iter().map(|(k, _)| (k.to_string(), f(k))).collect();
    dist::Env {
        dir: std::env::var_os("PACKAGING_TOOL_DISTRIBUTION_DIR").map_or_else(|| root.join("配布設定"), PathBuf::from), settings: &app.hub.settings, admin: app.hub.admin_password(),
        terminal_maps: map(&|k| if k == "floor_plan" { app.hub.floor_plan.clone() } else { db.with_file_name(format!("{k}.json")) }),
        default_maps: map(&|k| root.join("packaging_tool").join(format!("{k}_default.json"))),
        now: pt_biz::sqlite_toolkit::now_db_string(), node: app.hub.who.pc_name.clone(),
    }
}
pub const MAP_KEYS: [&str; 2] = ["floor_plan", "pallet_map"];
fn distribution(app: &App) -> J {
    let env = dist_env(app);
    let got = dist::read(&env, &MAP_KEYS);
    let at = app.hub.settings.get(dist::KEY_APPLIED).and_then(|v| v["at"].as_str().map(String::from)).unwrap_or_default();
    json!({"exists": got.is_some(), "path": shown(&env.dir), "items": dist::ITEMS.iter().map(|(k, l, d)| json!({"key": k, "label": l, "default": d})).collect::<Vec<_>>(), "maps": dist::MAPS.iter().map(|(k, l)| json!({"key": k, "label": l})).collect::<Vec<_>>(),
           "applied_at": at, "problem": app.dist_problem.lock().unwrap_or_else(|e| e.into_inner()).clone(), "contents": got.as_ref().map(dist::summary_contents).unwrap_or_default(),
           "created_at": got.as_ref().map_or("", |b| &b.created_at), "created_on": got.as_ref().map_or("", |b| &b.created_on)})
}
/// 気になる所(足りない物が先)を2つまで
fn attention(sections: &[&Section]) -> String {
    let mut all: Vec<(&Section, &Check)> = sections.iter().flat_map(|s| s.checks.iter().map(move |c| (*s, c))).filter(|x| matches!(x.1.level, Ng | Warn)).collect();
    all.sort_by_key(|x| x.1.level != Ng);
    let head = all.iter().take(2).map(|(s, c)| format!("{} › {}: {}", s.title, c.label, c.value)).collect::<Vec<_>>().join(" / ");
    if all.len() > 2 { format!("{head} ほか{}件", all.len() - 2) } else { head }
}
/// 「設定」の中身のまるごと
pub fn state(c: &Ctx, fresh: bool) -> J {
    let (app, conn) = (c.app, &c.conn);
    let (hub, sites) = (&app.hub, &app.hub.world.sync.sites);
    let (facts, pending) = app.status.facts(app, fresh);
    let rules = hub.rules(conn);
    let mut sections = Vec::new();
    if pending || facts.is_none() {
        sections.push(waiting_section(facts.as_ref()));
    }
    if let Some(f) = &facts {
        sections.push(material_section(app, conn, f));
        sections.extend(f.sections.iter().cloned());
    }
    sections.extend([access_section(app, conn, &rules), terminal_section(app)]);
    let stuck = facts.as_ref().is_some_and(|f| f.material.is_none() && f.no_lots);
    let dirs = sites.lot_dirs().iter().map(|d| shown(d)).collect::<Vec<_>>().join(" / ");
    let files = imports::lot_files().into_iter().map(|f| f.1).collect::<Vec<_>>().join(" / ");
    let reason = if stuck { format!("取り込み元のファイルが1つも見つかりません。探した場所は {}({})と {dirs}({files})です。「いまの状態」に節ごとの結果が出ています。", sites.master().display(), sites.names().material) } else { String::new() };
    let level = Level::worst(sections.iter().map(Section::level));
    let all: Vec<&Section> = sections.iter().collect();
    let source: Vec<&Section> = sections.iter().filter(|s| ["梱包資材マスタ", "看板マスタ", "パレット閾値マスタ", "仕掛台帳"].contains(&s.title)).collect();
    let source_level = Level::worst(source.iter().map(|s| s.level()));
    let url = text_of(sites, spec_sheet::KEY_SPEC_SHEET_URL);
    let url_problem = spec_sheet::template_problem(&url);
    let filters: Vec<J> = lot_query::saved_labels(&hub.settings).into_iter().map(|(n, l)| json!({"name": n, "conditions": l})).collect();
    let mut badges = Map::new();
    if matches!(level, Ng | Warn) {
        badges.insert("status".into(), json!({"level": level.key(), "text": level.label()}));
    }
    if stuck {
        badges.insert("run".into(), json!({"level": "ng", "text": "できません"}));
    }
    if !url_problem.is_empty() {
        badges.insert("behavior".into(), json!({"level": "warn", "text": "要確認"}));
    }
    if !filters.is_empty() {
        badges.insert("filters".into(), json!({"level": "info", "text": filters.len().to_string()}));
    }
    let mark = match level { Ng => "!", Warn => "?", _ => "" };
    let detail = attention(&all);
    let rail = json!({"text": mark, "kind": if mark.is_empty() { "done" } else { "todo" }, "title": if mark.is_empty() || detail.is_empty() { String::new() } else { format!("{}: {detail}", level.label()) }});
    let firsts = first_names();
    let mut v = json!({
        "level": level.key(), "tab_badges": badges, "source_state": {"level": source_level.key(), "label": source_level.label(), "text": attention(&source)}, "rail_badge": rail, "level_label": level_labels(),
        "sections": sections.iter().map(Section::to_json).collect::<Vec<_>>(), "path_base": shown(&sites.base),
        "lot_files2": second_names(sites).into_iter().map(|(t, n)| json!({"first": firsts.iter().find(|f| f.0 == t).map(|f| &f.1), "table": t, "name": n})).collect::<Vec<_>>(), "ls4_name": text_of(sites, "ls4_db_name"),
        "auto_import": hub.settings.get("auto_import_on_start").is_none_or(|x| truthy(&x)), "position": hub.settings.get_position(""), "positions": locations::base_point_names(conn, &hub.plan()),
        "spec_sheet_url": url, "spec_sheet_problem": url_problem, "spec_sheet_placeholder": spec_sheet::PLACEHOLDER, "admin_custom": hub.admin_password().is_custom(), "admin_min_length": MIN_LENGTH,
        "admin_authenticated": hub.revs.admin.load(std::sync::atomic::Ordering::SeqCst), "distribution": distribution(app), "lot_filters": filters, "board_usage": usage(conn), "can_import": !stuck, "import_reason": reason,
        "status_pending": pending, "status_retry_ms": STATUS_RETRY_MS,
    });
    let opt = |d: Option<PathBuf>| d.map_or(String::new(), |d| shown(&d));
    for (key, said, real) in [
        ("master_dir", typed(sites, &["master_db_dir", "accdb_dir"], sites.master()), shown(&sites.master())), ("lot_dir", typed(sites, &["lot_db_dir"], sites.lot()), shown(&sites.lot())),
        ("lot_dir2", text_of(sites, "lot_db_dir2"), opt(sites.lot2())), ("ls4_dir", text_of(sites, "ls4_db_dir"), opt(sites.ls4())), ("nippou_dir", text_of(sites, "nippou_db_dir"), opt(sites.nippou())),
        ("kanban_dir", typed(sites, &["kanban_db_dir"], sites.kanban()), shown(&sites.kanban())), ("threshold_dir", typed(sites, &["threshold_db_dir"], sites.threshold()), shown(&sites.threshold())),
        ("export_dir", typed(sites, &["export_dir"], sites.export()), shown(&sites.export())), ("order_csv_dir", text_of(sites, "order_csv_dir"), shown(&sites.order_csv())),
    ] {
        v[format!("{key}_real")] = json!(if real == said { String::new() } else { real });
        v[key] = json!(said);
    }
    v
}
/// 「保存場所」の面
pub fn storage(app: &App) -> J {
    let (conf, sites) = (&app.conf, &app.hub.world.sync.sites);
    let place = |what: &str, at: String, contents: &str, carry: &str| json!({"what": what, "where": at, "contents": contents, "carry": carry});
    let in_dir = |d: PathBuf, n: &str| shown(&d.join(n));
    let n = sites.names();
    json!({
        "local": [
            place("設定ファイル", shown(&app.hub.settings.path), "取り込み元・書き出し先・ログの出力先の場所、拠点、自動取り込み、図面URL、管理者パスワード(撹拌した値)、よく使う条件", "設定し直し。新しい版に入れ替えるときは data フォルダごと持っていく"),
            place("手元のDB", shown(&conf.db), "取り込んだマスタ・仕掛台帳の写し、選定の記録、発注・受払・使用実績・コメントの控え(まだ共有へ送れていないものも)、コメントの既読", "取り込めば戻る。ただし、まだ共有へ送れていないものは戻らない"),
            place("棚検索の配置図", shown(&app.hub.floor_plan), "配置編集で動かした置き場と背景の写真", "配置編集をやり直し(無ければ出荷時の配置で動く)"),
            place("簡易在庫の保管位置マップ", shown(&conf.db.with_file_name(pt_biz::floor_plan::PALLET_FILE)), "配置編集で動かした保管位置と背景の写真", "配置編集をやり直し(無ければ出荷時の配置で動く)"),
            place("動作ログ・エラー記録", shown(&sites.logs()), "操作ごとの記録とエラー記録(設定の「ログ」の面で出力先を変えられる。共有フォルダを指せば、ほかのPCからも見られる)", "無くても動く。困ったときに開発担当へ送るもの"),
            place("選定ログ", shown(&conf.local.join("logs").join("selection")), &format!("選定ログ(日ごと。{SELECTION_LOG_DAYS}日で消える)"), "無くても動く"),
            place("作業用フォルダ", shown(&conf.local), "一時ファイル、表を持ってくる前のバックアップ など", "無くても動く"),
        ],
        "shared": [
            place("梱包資材マスタ", in_dir(sites.master(), &n.material), "マスタ(ボード・パレット・資材など)、倉庫への発注、受払の履歴、ボード使用実績、発注コメント、実績パターン", "各PCが書き戻しで送り、取り込みで受け取る"),
            place("仕掛台帳", sites.lot_dirs().iter().map(|d| shown(d)).collect::<Vec<_>>().join(" / "), "仕掛ロット・仕掛引当・仕掛受注(2つ目は、1つ目に無いファイル・ロットだけ読む)", "読むだけ"),
            place("看板マスタ", in_dir(sites.kanban(), &n.kanban), "在庫(看板)の表", "読むだけ"),
            place("パレット閾値マスタ", in_dir(sites.threshold(), &n.threshold), "パレット選定の閾値", "読むだけ"),
        ],
        "export": shown(&sites.export()),
    })
}

// ------------------------------------------------------------------ 保存
/// 断り(理由, 言うこと)
pub type Refusal = (&'static str, String);

fn bad_name(name: &str) -> bool {
    name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
}
const BAD_CHARS: &str = "ファイル名に使えない文字(\\ / : * ? \" < > |)";
fn files2_problem(sent: &J) -> Option<String> {
    let Some(sent) = sent.as_object() else { return Some("仕掛台帳の2つ目のファイル名の送り方が正しくありません。".into()) };
    let firsts = first_names();
    for (table, v) in sent {
        let Some((_, first)) = firsts.iter().find(|f| f.0 == *table) else { return Some(format!("仕掛台帳の2つ目に、知らない表 {table} のファイル名が送られました。")) };
        let text = if truthy(v) { strip(&py_str_plain(v)).to_string() } else { String::new() };
        if bad_name(&text) {
            return Some(format!("{first} の2つ目のファイル名「{text}」に、{BAD_CHARS}があります。フォルダは「仕掛台帳(2つ目)」の欄に入れてください。"));
        }
    }
    None
}
fn files2_cleaned(s: &Sites, sent: &J) -> Vec<(String, String)> {
    let mut names = first_names();
    for (table, name) in &mut names {
        if table == LS4 && sent.get(LS4).is_none() {
            *name = s.ls4_name2();
        }
        if let Some(t) = sent.get(table.as_str()).and_then(J::as_str).map(strip).filter(|t| !t.is_empty()) {
            *name = t.into();
        }
    }
    names
}
/// 画面が送ってきた分だけ保存する。置き場所を変えるには管理者パスワードが要る
pub fn save(c: &Ctx, sent: &Map<String, J>) -> Result<&'static str, Refusal> {
    let (hub, s) = (&c.app.hub, &c.app.hub.world.sync.sites);
    let pick = |k: &str| sent.get(k).map(|v| strip(&py_str_plain(v)).to_string());
    let bad = |m: String| Err(("bad_input", m));
    let url = pick("spec_sheet_url");
    if let Some(m) = url.as_deref().map(spec_sheet::template_problem).filter(|m| !m.is_empty()) {
        return bad(m);
    }
    let position = sent.get("position").map(py_str_plain);
    if let Some(p) = &position {
        let allowed = locations::base_point_names(&c.conn, &hub.plan());
        if !allowed.contains(p) {
            return Err(("not_listed", format!("拠点は {} から選んでください。", allowed.join(" / "))));
        }
    }
    let files2 = sent.get("lot_files2").filter(|v| !v.is_null());
    if let Some(m) = files2.and_then(files2_problem) {
        return bad(m);
    }
    if let Some(n) = pick("ls4_name").filter(|n| bad_name(n)) {
        return bad(format!("LS4LOT のファイル名「{n}」に、{BAD_CHARS}があります。フォルダは「LS4LOT」の置き場所の欄に入れてください。"));
    }
    // 画面の名前, 設定の鍵, いまの値, 呼び名
    let places = [
        ("master_dir", "master_db_dir", typed(s, &["master_db_dir", "accdb_dir"], s.master()), "梱包資材マスタの置き場所"), ("lot_dir", "lot_db_dir", typed(s, &["lot_db_dir"], s.lot()), "仕掛台帳の置き場所"),
        ("lot_dir2", "lot_db_dir2", text_of(s, "lot_db_dir2"), "仕掛台帳の2つ目の置き場所"), ("ls4_dir", "ls4_db_dir", text_of(s, "ls4_db_dir"), "LS4LOT の置き場所"), ("ls4_name", "ls4_db_name", text_of(s, "ls4_db_name"), "LS4LOT のファイル名"),
        ("nippou_dir", "nippou_db_dir", text_of(s, "nippou_db_dir"), "日報データの置き場所"), ("kanban_dir", "kanban_db_dir", typed(s, &["kanban_db_dir"], s.kanban()), "看板マスタの置き場所"),
        ("threshold_dir", "threshold_db_dir", typed(s, &["threshold_db_dir"], s.threshold()), "パレット閾値マスタの置き場所"),
    ];
    let mut changing: Vec<&str> = places.iter().filter(|p| pick(p.0).is_some_and(|v| v != p.2)).map(|p| p.3).collect();
    let cleaned = files2.map(|v| files2_cleaned(s, v));
    if cleaned.as_ref().is_some_and(|f| *f != second_names(s)) {
        changing.push("仕掛台帳の2つ目のファイル名");
    }
    if !changing.is_empty() {
        if !hub.admin_password().verify(&pick_raw(sent, "password")) {
            log::warn(NAME, &format!("置き場所の変更を断りました(管理者パスワード): {}", changing.join(" / ")));
            return Err(("need_password", format!("{}を変えるには管理者パスワードが要ります。", changing.join(" と "))));
        }
        log::info(NAME, &format!("置き場所を変えます(管理者パスワード確認済み): {}", changing.join(" / ")));
    }
    for (name, key, ..) in &places {
        if let Some(v) = pick(name) {
            hub.settings.save(key, json!(v));
        }
    }
    if let Some(f) = cleaned {
        hub.settings.save("lot_db2_files", J::Object(f.into_iter().map(|(t, n)| (t, json!(n))).collect()));
    }
    for (key, v) in [("order_csv_dir", pick("order_csv_dir").map(J::from)), ("auto_import_on_start", sent.get("auto_import").map(|v| json!(truthy(v)))), (spec_sheet::KEY_SPEC_SHEET_URL, url.map(J::from)), ("position", position.map(J::from))] {
        if let Some(v) = v {
            hub.settings.save(key, v);
        }
    }
    Ok("設定を保存しました")
}
fn pick_raw(sent: &Map<String, J>, key: &str) -> String {
    sent.get(key).filter(|v| truthy(v)).map(py_str_plain).unwrap_or_default()
}
/// ボード人気度を書き出す
pub fn export_usage(c: &Ctx, dir: &str) -> Result<String, Refusal> {
    let (s, text) = (&c.app.hub.world.sync.sites, strip(dir));
    if !text.is_empty() {
        s.settings.save("export_dir", json!(text));
    }
    let folder = resolve(&s.base, text).unwrap_or_else(|| s.export());
    board_usage::write_csv(&c.conn, &folder, "").map(|p| format!("書き出しました: {}", p.display())).map_err(|x| {
        log::warn(NAME, &format!("ボード人気度を書き出せません({}): {x}", folder.display()));
        ("bad_input", format!("{} に書き出せませんでした({x})。書き出し先を確かめてください。", folder.display()))
    })
}
