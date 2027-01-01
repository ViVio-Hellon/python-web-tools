//! 業6 パレット適合設定(元: `packaging_tool/fit_setting.py`)── 探す・見本(書かない)・共有への反映・元に戻す。
//!
//! - 見本と反映は同じ計算(`pallet_fit::fit_row`)。見本は共有の閾値マスタを読んだ姿で計算する
//! - 反映は、消す・直す行が**見本のときの値のまま**かを、書くのと同じ取引の中で確かめてから(違えば何も書かない)
//! - 書く順は 梱包資材マスタ → 閾値マスタ(変更の記録も同じ取引)。2つ目で止まっても記録だけは残す
//!
//! 置き場所・権限・手元への取り込み直しは Python が受け持ち、場所と「直せるか」を渡してくる(`Places`)。
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use crate::imports;
use crate::log;
use crate::pallet_fit::{self as pf, base_symbol, cap_to_pallet, normalize_key, size, Engine, RowFit, CLEARANCE, FIT_COLUMNS,
                        RULE_BAND, RULE_COMBO, RULE_INDUSTRY, RULE_SYMBOL};
use crate::pyjson::{self, py_str_plain};
use crate::pynum::{py_float, strip, Value};
use crate::source_db::{self as sdb, quote_identifier as q};
use crate::sqlite_toolkit::{error_text, run, select, utf8, Row};
use crate::stock_reserve::j;

const NAME: &str = "packaging_tool.fit_setting";
pub const LOG_TABLE: &str = "パレット適合の変更記録";
const SPLIT_MARK: &str = "パレット適合設定で分けた";
const ADDED_MARK: &str = "パレット適合設定で足した";
const LIMIT_TABLE: &str = "パレット限定条件";
const PALLETS: &str = "PalletMaster";
const THRESHOLD: &str = "threshold";
const MASTER: &str = "master";
const SHOWN: [&str; 6] = ["巾適合min", "巾適合max", "丈適合min", "丈適合max", "桁数", "脚数"];
const PLAN_TTL: Duration = Duration::from_secs(30 * 60);
const PLAN_KEEP: usize = 20;
const SHOW_LIMIT: usize = 300;
const TOLERANCE: i64 = 5;
const BLANK_INDUSTRY: &str = "一般";
const KIND_UNDO: &str = "元に戻す";

fn rule_label(rule: &str) -> &'static str {
    match rule {
        RULE_COMBO => "組合せ表(業界×記号)",
        RULE_SYMBOL => "記号表",
        RULE_INDUSTRY => "業界表",
        RULE_BAND => "帯(丈の帯・幅の帯)",
        _ => "",
    }
}

fn table_label(table: &str) -> &str {
    match table {
        "PalletDakeThreshold" => "丈の帯",
        "PalletHabaThreshold" => "幅の帯",
        "PalletAshiThreshold" => "脚数の帯",
        "PalletKetaThreshold" => "桁数の帯",
        "PalletSymbolMaster" => "記号表",
        "PalletIndustryMaster" => "業界表",
        "PalletComboMaster" => "組合せ表",
        PALLETS => "パレット(PalletMaster)",
        LIMIT_TABLE => "パレット限定条件(1P1185)",
        t => t,
    }
}

/// 見本を作れない・反映できない理由(文と、断りの種別)
#[derive(Debug, Clone, PartialEq)]
pub struct FitError(pub String, pub &'static str);
type Fit<T> = Result<T, FitError>;

pub const BAD_INPUT: &str = "bad_input";
pub const NOT_FOUND: &str = "not_found";
pub const NO_SOURCE: &str = "no_source";
pub const NOT_ALLOWED: &str = "not_allowed";
pub const CHANGED: &str = "changed";
pub const EXPIRED: &str = "expired";
pub const UNSAFE: &str = "unsafe";

fn bad<T>(m: impl Into<String>) -> Fit<T> {
    Err(FitError(m.into(), BAD_INPUT))
}

/// 呼ぶ側(Python)が決めるもの
#[derive(Debug, Clone, Default)]
pub struct Places {
    pub threshold: Option<PathBuf>,
    pub threshold_why: String,
    pub master: Option<PathBuf>,
    pub master_why: String,
    pub backup: PathBuf,
    /// 直せないときの理由(直せるなら None)
    pub refused: Option<String>,
    pub pc: String,
    pub login: String,
}

impl Places {
    fn threshold(&self) -> Fit<&Path> {
        self.threshold.as_deref().ok_or_else(|| FitError(self.threshold_why.clone(), NO_SOURCE))
    }
    fn master(&self) -> Fit<&Path> {
        self.master.as_deref().ok_or_else(|| FitError(self.master_why.clone(), NO_SOURCE))
    }
}

pub struct Now(pub NaiveDateTime);
impl Now {
    fn stamp(&self) -> String {
        self.0.format("%Y/%m/%d %H:%M:%S").to_string()
    }
    fn day(&self) -> String {
        self.0.format("%Y/%m/%d").to_string()
    }
    fn file(&self) -> String {
        self.0.format("%Y%m%d_%H%M%S").to_string()
    }
}

// ------------------------------------------------------------------ 値
type Pairs = Vec<(String, Value)>;

fn val(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Float(n.as_f64().unwrap_or(0.0))),
        J::String(s) => Value::Text(s.clone()),
        _ => Value::Text(py_str_plain(v)),
    }
}

fn num(req: &J, key: &str) -> i64 {
    size(&val(&req[key]))
}

/// `str(value or "")`
fn text(v: &J) -> String {
    val(v).text_or_empty()
}

fn stripped(v: &Value) -> String {
    strip(&v.text_or_empty()).to_string()
}

fn t(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

fn pairs<const N: usize>(items: [(&str, Value); N]) -> Pairs {
    items.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// Python の辞書への代入(あれば同じ位置・無ければ最後)
fn put(to: &mut Pairs, key: &str, v: Value) {
    match to.iter_mut().find(|p| p.0 == key) {
        Some(p) => p.1 = v,
        None => to.push((key.into(), v)),
    }
}

fn find_in<'a>(p: &'a Pairs, key: &str) -> Option<&'a Value> {
    p.iter().find(|x| x.0 == key).map(|x| &x.1)
}

fn object(p: &Pairs) -> J {
    J::Object(p.iter().map(|(k, v)| (k.clone(), j(v))).collect())
}

fn from_object(v: &J) -> Pairs {
    v.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), val(v))).collect()
}

/// `SELECT rowid AS __行, *` の行から、共有の値だけ
fn plain(row: &Row) -> Pairs {
    row.as_dict().into_iter().filter(|p| p.0 != "__行").collect()
}

// ------------------------------------------------------------------ 読む
struct Shared {
    path: PathBuf,
    raw: HashMap<&'static str, Vec<Row>>,
    conv: HashMap<&'static str, Vec<Row>>,
}

fn convert(table: &str, raw: &Row, rowid: Value, now: &str) -> Row {
    let (names, values) = imports::converted(table, raw, now, "");
    Row(std::iter::once(("__行".to_string(), rowid)).chain(names.into_iter().zip(values)).collect())
}

fn read_shared(path: &Path, now: &Now) -> Fit<Shared> {
    let (mut raw, mut conv) = (HashMap::new(), HashMap::new());
    for table in pf::TABLES {
        let rows = sdb::read_query(path, &format!("SELECT rowid AS __行, * FROM {}", q(table)), &[])
            .map_err(|x| FitError(format!("パレット閾値マスタの {table} を読めません: {x}"), NO_SOURCE))?;
        conv.insert(table, rows.iter().map(|r| convert(table, r, r.0[0].1.clone(), &now.stamp())).collect());
        raw.insert(table, rows);
    }
    Ok(Shared { path: path.into(), raw, conv })
}

type Conv = HashMap<&'static str, Vec<Row>>;

fn engine(conv: &Conv) -> Fit<Engine> {
    pf::engine(&|t| Ok(pf::select_rows(t, conv.get(t).map_or(&[][..], Vec::as_slice))))
        .map_err(|m| FitError(format!("閾値の表が正しくありません: {m}"), UNSAFE))
}

#[derive(Debug, Clone)]
struct Pallet {
    row: Row,
    no: i64,
    w: i64,
    l: i64,
}

impl Pallet {
    fn s(&self, k: &str) -> String {
        self.row.get(k).text_or_empty()
    }
    fn code(&self) -> String {
        stripped(self.row.get("コード"))
    }
    fn stock(&self) -> bool {
        !stripped(self.row.get("位置")).is_empty()
    }
    fn sized(&self, w: i64, l: i64) -> Pallet {
        let mut p = self.clone();
        for (k, v) in p.row.0.iter_mut() {
            match k.as_str() {
                "幅" => *v = Value::Int(w),
                "丈" => *v = Value::Int(l),
                _ => {}
            }
        }
        (p.w, p.l) = (w, l);
        p
    }
    fn group(&self) -> String {
        group_key(&self.row)
    }
    fn label(&self) -> String {
        let sym = base_symbol(self.row.get("記号"));
        let sym = if sym.is_empty() { sym } else { format!(" {sym}") };
        strip(&format!("{}×{} {}{sym} {} {}", self.w, self.l, self.s("業界"), self.s("単位"), self.code())).to_string()
    }
    fn view(&self) -> Map<String, J> {
        let J::Object(m) = json!({"no": self.no, "code": self.code(), "unit": self.s("単位"), "width": self.w, "length": self.l,
            "industry": self.s("業界"), "symbol": self.s("記号"), "position": stripped(self.row.get("位置")), "stock": size(self.row.get("在庫数")),
            "kind": if self.stock() { "stock" } else { "catalog" }}) else { unreachable!() };
        m
    }
}

fn pallets(conn: &Connection) -> Fit<Vec<Pallet>> {
    let rows = select(conn, "SELECT 管理番号, 幅, 丈, 業界, 記号, 脚数, 桁数, コード, 単位, 位置, 在庫数, リスト管理, 巾適合min, 巾適合max, 丈適合min, 丈適合max \
                             FROM PalletMaster ORDER BY 管理番号", &[], &utf8).map_err(|x| FitError(error_text(&x), "internal"))?;
    Ok(rows.into_iter().map(|row| {
        let (no, w, l) = (size(row.get("管理番号")), size(row.get("幅")), size(row.get("丈")));
        Pallet { row, no, w, l }.sized(w, l)
    }).collect())
}

fn industry_of(v: &Value) -> String {
    let s = stripped(v);
    if s.is_empty() { BLANK_INDUSTRY.into() } else { s }
}

fn group_key(row: &Row) -> String {
    format!("{}|{}", normalize_key(&industry_of(row.get("業界"))), normalize_key(&base_symbol(row.get("記号"))))
}

fn group_label(industry: &str, symbol: &str) -> String {
    format!("{}・{}", if industry.is_empty() { "(業界なし)" } else { industry }, if symbol.is_empty() { "記号なし" } else { symbol })
}

fn split_label(p: &Pallet) -> String {
    group_label(&industry_of(p.row.get("業界")), &base_symbol(p.row.get("記号")))
}

type Shape = [i64; 6];

/// 計算したあとの値(計算が触らなかった列は今の値)
fn effective(p: &Pallet, fit: Option<&RowFit>) -> Shape {
    SHOWN.map(|c| fit.and_then(|f| f.get(c)).unwrap_or_else(|| size(p.row.get(c))))
}

fn shape_json(s: &Shape) -> J {
    J::Object(SHOWN.iter().zip(s).map(|(c, v)| (c.to_string(), json!(v))).collect())
}

fn fits_all(rows: &[Pallet], en: &Engine) -> Vec<Shape> {
    rows.iter().map(|p| effective(p, Some(&pf::fit_row(&p.row, en)))).collect()
}

// ------------------------------------------------------------------ 探す
pub fn find(conn: &Connection, width: &J, length: &J) -> Fit<J> {
    let (w, l) = (size(&val(width)), size(&val(length)));
    if w <= 0 || l <= 0 {
        return bad("パレットの幅と丈を入れてください。");
    }
    let all = pallets(conn)?;
    let en = pf::local_engine(conn).ok();
    let mut groups: Vec<Map<String, J>> = Vec::new();
    for p in all.iter().filter(|p| p.w == w && p.l == l) {
        let key = p.group();
        let i = groups.iter().position(|g| g["key"] == json!(key)).unwrap_or_else(|| {
            let fit = en.as_ref().map(|e| pf::fit_row(&p.row, e));
            let J::Object(g) = json!({"key": key, "industry": industry_of(p.row.get("業界")), "symbol": base_symbol(p.row.get("記号")), "label": split_label(p),
                "rule": fit.as_ref().map_or("", |f| f.rule), "rule_key": fit.as_ref().map_or("", |f| &f.key),
                "rule_label": fit.as_ref().map_or("閾値が読めません", |f| rule_label(f.rule)), "fit": shape_json(&effective(p, fit.as_ref())), "rows": []}) else { unreachable!() };
            groups.push(g);
            groups.len() - 1
        });
        if let Some(rows) = groups[i]["rows"].as_array_mut() {
            rows.push(J::Object(p.view()));
        }
    }
    for g in &mut groups {
        let n = |k: &str| g["rows"].as_array().map_or(0, |r| r.iter().filter(|x| x["kind"] == k).count());
        let (c, s) = (n("catalog"), n("stock"));
        g.insert("catalog".into(), json!(c));
        g.insert("stock_rows".into(), json!(s));
    }
    let mut nearby = Vec::new();
    if groups.is_empty() {
        let mut say = |head: String, found: BTreeSet<i64>| {
            if !found.is_empty() {
                let shown: Vec<String> = found.iter().take(12).map(i64::to_string).collect();
                nearby.push(format!("{head}{}{}", shown.join("・"), if found.len() > 12 { " ほか" } else { "" }));
            }
        };
        say(format!("幅{w} のパレットの丈: "), all.iter().filter(|p| p.w == w).map(|p| p.l).collect());
        say(format!("丈{l} のパレットの幅: "), all.iter().filter(|p| p.l == l).map(|p| p.w).collect());
    }
    let message = if groups.is_empty() { format!("{w}×{l} のパレットはマスタにありません。") } else { String::new() };
    Ok(json!({"ok": true, "width": w, "length": l, "groups": groups, "nearby": nearby, "message": message}))
}

// ------------------------------------------------------------------ 見本
#[derive(Debug, Clone, PartialEq)]
enum Act {
    Update,
    Insert,
    Delete,
}

impl Act {
    fn name(&self) -> &'static str {
        match self {
            Act::Update => "update",
            Act::Insert => "insert",
            Act::Delete => "delete",
        }
    }
}

/// 共有のファイルへの書き込み1つ。`before` は見本を作ったときのその行の値
#[derive(Debug, Clone)]
struct Op {
    file: &'static str,
    table: String,
    act: Act,
    rowid: Option<i64>,
    before: Pairs,
    values: Pairs,
    note: String,
}

impl Op {
    fn update(file: &'static str, table: &str, rowid: i64, before: Pairs, values: Pairs, note: String) -> Op {
        Op { file, table: table.into(), act: Act::Update, rowid: Some(rowid), before, values, note }
    }
    fn insert(file: &'static str, table: &str, values: Pairs, note: String) -> Op {
        Op { file, table: table.into(), act: Act::Insert, rowid: None, before: vec![], values, note }
    }
    fn delete(file: &'static str, table: &str, rowid: i64, before: Pairs, note: String) -> Op {
        Op { file, table: table.into(), act: Act::Delete, rowid: Some(rowid), before, values: vec![], note }
    }
    fn to_json(&self) -> Map<String, J> {
        let J::Object(m) = json!({"file": self.file, "table": self.table, "action": self.act.name(), "rowid": self.rowid,
                                  "before": object(&self.before), "values": object(&self.values), "note": self.note}) else { unreachable!() };
        m
    }
}

#[derive(Debug, Clone)]
struct Plan {
    id: String,
    size: bool,
    made: Instant,
    summary: String,
    ops: Vec<Op>,
    affected: Vec<Map<String, J>>,
    warnings: Vec<String>,
    notes: Vec<String>,
    options: Vec<Map<String, J>>,
    option: String,
    threshold: PathBuf,
    master: Option<PathBuf>,
    before: Vec<Shape>,
    after: Vec<Shape>,
    sizes: Vec<(i64, i64)>,
    sizes_after: Vec<(i64, i64)>,
    labels: Vec<String>,
}

impl Plan {
    fn to_json(&self) -> J {
        json!({"id": self.id, "kind": if self.size { "size" } else { "fit" }, "summary": self.summary,
               "ops": self.ops.iter().map(|o| json!({"table": table_label(&o.table), "action": o.act.name(), "note": o.note})).collect::<Vec<_>>(),
               "affected": self.affected.iter().take(SHOW_LIMIT).collect::<Vec<_>>(), "affected_count": self.affected.len(),
               "affected_more": self.affected.len().saturating_sub(SHOW_LIMIT), "warnings": self.warnings, "notes": self.notes,
               "options": self.options, "option": self.option, "can_apply": !self.ops.is_empty()})
    }
}

static PLANS: Mutex<Vec<Plan>> = Mutex::new(Vec::new());

fn keep(plan: Plan) -> J {
    let out = plan.to_json();
    let mut all = PLANS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|p| p.made.elapsed() <= PLAN_TTL);
    while all.len() >= PLAN_KEEP {
        all.remove(0); // 古い順に並んでいる
    }
    all.push(plan);
    out
}

fn get_plan(id: &str) -> Fit<Plan> {
    let all = PLANS.lock().unwrap_or_else(|e| e.into_inner());
    all.iter().find(|p| p.id == id && p.made.elapsed() <= PLAN_TTL).cloned()
        .ok_or_else(|| FitError("見本が古くなりました。もう一度「変わるところを見る」を押してください。".into(), EXPIRED))
}

fn diff(rows: &[Pallet], before: &[Shape], after: &[Shape], sizes: &[(i64, i64)]) -> Vec<Map<String, J>> {
    let mut list = Vec::new();
    for (i, p) in rows.iter().enumerate() {
        if before[i] == after[i] && sizes[i] == (p.w, p.l) {
            continue;
        }
        let mut v = p.view();
        v.insert("before".into(), shape_json(&before[i]));
        v.insert("after".into(), shape_json(&after[i]));
        v.insert("width_after".into(), json!(sizes[i].0));
        v.insert("length_after".into(), json!(sizes[i].1));
        v.insert("changed".into(), json!(SHOWN.iter().enumerate().filter(|(k, _)| before[i][*k] != after[i][*k]).map(|x| x.1).collect::<Vec<_>>()));
        list.push(v);
    }
    list
}

fn range(req: &J, prefix: &str) -> Fit<(i64, i64)> {
    let (lo, hi) = (num(req, &format!("{prefix}_min")), num(req, &format!("{prefix}_max")));
    let name = if prefix == "w" { "巾" } else { "丈" };
    if lo <= 0 || hi <= 0 {
        return bad(format!("{name}適合の最小・最大を入れてください(1以上の整数)。"));
    }
    if lo > hi {
        return bad(format!("{name}適合の最小({lo})が最大({hi})より大きくなっています。"));
    }
    Ok((lo, hi))
}

fn key_of(row: &Row, column: &str) -> String {
    normalize_key(&row.get(column).text_or_empty())
}

/// その鍵の範囲を**実際に決めている**表と行(記号表で最後に当たる行 → 業界表で最後に当たる行)
fn fixed_source(conv: &Conv, rule: &str, key: &str) -> Option<(&'static str, Row)> {
    let last = |table: &'static str, name: &dyn Fn(&Row) -> String| {
        pf::select_rows(table, &conv[table]).into_iter().filter(|r| name(r) == key).next_back().map(|r| (table, r))
    };
    if rule == RULE_COMBO {
        return last("PalletComboMaster", &|r| format!("{}|{}", key_of(r, "業界"), key_of(r, "記号")));
    }
    last("PalletSymbolMaster", &|r| key_of(r, "記号")).or_else(|| last("PalletIndustryMaster", &|r| key_of(r, "業界")))
}

fn raw_of(shared: &Shared, table: &str, rowid: &Value) -> Fit<Pairs> {
    shared.raw.get(table).into_iter().flatten().find(|r| &r.0[0].1 == rowid).map(plain)
        .ok_or_else(|| FitError(format!("{table} の行(rowid {})が共有にありません。", rowid.py_str()), CHANGED))
}

/// 見本のために、7表の写しへ ops を当てる(共有には書かない)
fn apply_conv(shared: &Shared, ops: &[Op], now: &Now) -> Conv {
    let mut conv = shared.conv.clone();
    let mut fake = 1 + conv.values().flatten().map(|r| size(r.get("__行"))).max().unwrap_or(0);
    for op in ops.iter().filter(|o| o.file == THRESHOLD) {
        let Some(rows) = pf::TABLES.iter().find(|t| **t == op.table).and_then(|t| conv.get_mut(t)) else { continue };
        let at = op.rowid.map(Value::Int);
        match op.act {
            Act::Update => for row in rows.iter_mut().filter(|r| Some(r.get("__行")) == at.as_ref()) {
                let mut merged = op.before.clone();
                op.values.iter().for_each(|(k, v)| put(&mut merged, k, v.clone()));
                *row = convert(&op.table, &Row(merged), Value::Int(op.rowid.unwrap_or(0)), &now.stamp());
            },
            Act::Insert => {
                rows.push(convert(&op.table, &Row(op.values.clone()), Value::Int(fake), &now.stamp()));
                fake += 1;
            }
            Act::Delete => rows.retain(|r| Some(r.get("__行")) != at.as_ref()),
        }
    }
    conv
}

fn rowid_of(row: &Row) -> i64 {
    size(row.get("__行"))
}

/// 帯を直す。`split` なら**この寸法だけ**の帯を作る(帯を3つ/2つに分ける)
fn band_ops(shared: &Shared, table: &'static str, n: i64, lo: i64, hi: i64, split: bool, dim: &str, now: &Now) -> Fit<Vec<Op>> {
    let bands = pf::select_rows(table, &shared.conv[table]);
    let i = |r: &Row, k: &str| size(r.get(k));
    let Some(hit) = bands.iter().find(|b| i(b, "入力最小値") <= n && n <= i(b, "入力最大値")) else {
        return Err(FitError(format!("{}に {dim}{n} の帯がありません。", table_label(table)), UNSAFE));
    };
    let rid = rowid_of(hit);
    let before = raw_of(shared, table, hit.get("__行"))?;
    let (b_min, b_max) = (i(hit, "入力最小値"), i(hit, "入力最大値"));
    let (was_lo, was_hi) = (i(hit, "適合最小値"), i(hit, "適合最大値"));
    let stamp = || t(now.stamp());
    let name = format!("{} {b_min}〜{b_max}", table_label(table));
    if !split || (b_min == b_max && b_max == n) {
        return Ok(vec![Op::update(THRESHOLD, table, rid, before, pairs([("適合最小値", Value::Int(lo)), ("適合最大値", Value::Int(hi)), ("更新日時", stamp())]),
                                  format!("{name} の適合を {was_lo}〜{was_hi} → {lo}〜{hi} にします"))]);
    }
    let base: Pairs = before.iter().filter(|p| p.0 != "ID").cloned().collect();
    let with = |items: Pairs| {
        let mut v = base.clone();
        items.into_iter().for_each(|(k, x)| put(&mut v, &k, x));
        v
    };
    let mid = format!("{SPLIT_MARK}({dim}{n} だけ。{})", now.day());
    let mut ops = Vec::new();
    if n > b_min {
        ops.push(Op::update(THRESHOLD, table, rid, before, pairs([("入力最大値", Value::Int(n - 1)), ("更新日時", stamp())]),
                            format!("{name} を {b_min}〜{} に縮めます(適合はそのまま)", n - 1)));
        ops.push(Op::insert(THRESHOLD, table, with(pairs([("入力最小値", Value::Int(n)), ("入力最大値", Value::Int(n)), ("適合最小値", Value::Int(lo)), ("適合最大値", Value::Int(hi)),
                                                          ("有効", Value::Int(1)), ("備考", t(mid)), ("更新日時", stamp())])),
                            format!("{dim}{n} だけの帯を足します(適合 {lo}〜{hi})")));
    } else {
        ops.push(Op::update(THRESHOLD, table, rid, before, pairs([("入力最大値", Value::Int(n)), ("適合最小値", Value::Int(lo)), ("適合最大値", Value::Int(hi)), ("備考", t(mid)), ("更新日時", stamp())]),
                            format!("{name} を {dim}{n} だけの帯にします(適合 {lo}〜{hi})")));
    }
    if n < b_max {
        ops.push(Op::insert(THRESHOLD, table, with(pairs([("入力最小値", Value::Int(n + 1)), ("入力最大値", Value::Int(b_max)), ("有効", Value::Int(1)), ("更新日時", stamp())])),
                            format!("残りの {}〜{b_max} の帯を足します(適合は元のまま {was_lo}〜{was_hi})", n + 1)));
    }
    Ok(ops)
}

/// みんな同じ数ならその数
fn consistent(rows: &[&Pallet], column: &str) -> Option<i64> {
    let seen: HashSet<i64> = rows.iter().map(|r| size(r.row.get(column))).collect();
    (seen.len() == 1).then(|| seen.into_iter().next()).flatten()
}

fn key_label(rule: &str, key: &str) -> String {
    if rule == RULE_COMBO {
        let (a, b) = key.split_once('|').unwrap_or((key, ""));
        return format!("{a} × {b}");
    }
    key.to_string()
}

fn sizes_of(rows: &[&Pallet]) -> usize {
    rows.iter().map(|r| (r.w, r.l)).collect::<HashSet<_>>().len()
}

fn option(id: &str, label: String, note: String, affected: J, default: bool, available: bool) -> Map<String, J> {
    let J::Object(m) = json!({"id": id, "label": label, "note": note, "affected": affected, "default": default, "available": available}) else { unreachable!() };
    m
}

/// 直し方の選択肢。**変わるパレットがいちばん少ないものを先に選んでおく。**
fn fit_options(rule: &str, key: &str, table: &str, targets: &[&Pallet], all: &[Pallet], fits: &[RowFit]) -> Vec<Map<String, J>> {
    let (width, length) = (targets[0].w, targets[0].l);
    if rule != RULE_BAND {
        let same = |r: &str| if rule == RULE_COMBO { r == rule } else { r == RULE_SYMBOL || r == RULE_INDUSTRY };
        let governed: Vec<&Pallet> = all.iter().zip(fits).filter(|(_, f)| same(f.rule) && f.key == key).map(|x| x.0).collect();
        let name = format!("{}「{}」", table_label(table), key_label(rule, key));
        return vec![option("edit", format!("{name}の行を直す"), format!("{name}で決まっている {}行(寸法 {}種類)すべてに効きます。", governed.len(), sizes_of(&governed)),
                           json!(governed.len()), true, true)];
    }
    let mut out = Vec::new();
    let sym = |p: &Pallet| normalize_key(&base_symbol(p.row.get("記号")));
    let ind = |p: &Pallet| normalize_key(&industry_of(p.row.get("業界")));
    let shown = base_symbol(targets[0].row.get("記号"));
    let symbol = normalize_key(&shown);
    if !symbol.is_empty() && targets.iter().all(|r| sym(r) == symbol) {
        let same: Vec<&Pallet> = all.iter().filter(|r| sym(r) == symbol).collect();
        let kinds = sizes_of(&same);
        let label = format!("記号表に「{shown}」を足す");
        out.push(if kinds == 1 && consistent(targets, "桁数").is_some() && consistent(targets, "脚数").is_some() {
            option("add_symbol", label, format!("記号「{shown}」のパレット {}行 だけが変わります(桁数・脚数は今の値を写します)。", same.len()), json!(same.len()), true, true)
        } else {
            let why = if kinds > 1 {
                format!("記号「{shown}」は {kinds}種類の寸法にまたがるので、記号表には足せません(1つの範囲で全部の寸法を決めてしまうため)。")
            } else {
                "桁数・脚数がそろっていないので、記号表には足せません。".into()
            };
            option("add_symbol", label, why, json!(0), false, false)
        });
    }
    let industry = industry_of(targets[0].row.get("業界"));
    let key_i = normalize_key(&industry);
    if symbol.is_empty() && industry != BLANK_INDUSTRY && targets.iter().all(|r| base_symbol(r.row.get("記号")).is_empty() && ind(r) == key_i) {
        let same: Vec<&Pallet> = all.iter().filter(|r| ind(r) == key_i).collect();
        let kinds = sizes_of(&same);
        let label = format!("業界表に「{industry}」を足す");
        out.push(if kinds == 1 {
            option("add_industry", label, format!("業界「{industry}」のパレット {}行 だけが変わります。", same.len()), json!(same.len()), true, true)
        } else {
            option("add_industry", label, format!("業界「{industry}」は {kinds}種類の寸法にまたがるので、業界表には足せません(1つの範囲で全部の寸法を決めてしまうため)。"), json!(0), false, false)
        });
    }
    let band = |f: &dyn Fn(&Pallet) -> bool| all.iter().zip(fits).filter(|(p, r)| f(p) && r.rule == RULE_BAND).count();
    let first = !out.iter().any(|o| o["default"] == true);
    out.push(option("split", "帯を分ける(この寸法だけ)".into(),
                    format!("直した向きの帯だけを分けます。巾適合を直すと幅{width} のパレット {}行、丈適合を直すと丈{length} のパレット {}行 に効きます(業界は問いません)。",
                            band(&|p| p.w == width), band(&|p| p.l == length)), J::Null, first, true));
    out.push(option("band", "帯ぜんぶを変える".into(), "その寸法が入っている帯の、全部のパレットに効きます(数は見本で出します)。".into(), J::Null, false, true));
    out
}

/// 共有の PalletMaster に**書いてある**適合の値が、計算した値と違えば並べて出す(読めなければ何もしない)
fn note_shared_values(affected: &mut [Map<String, J>], master: Option<&Path>) {
    let Some(master) = master.filter(|_| !affected.is_empty()) else { return };
    let sql = format!("SELECT TRIM(コード) AS コード, {} FROM {} WHERE TRIM(COALESCE(コード, '')) <> ''", FIT_COLUMNS.join(", "), q(PALLETS));
    let Ok(rows) = sdb::read_query(master, &sql, &[]) else { return };
    let by: HashMap<String, [i64; 4]> = rows.iter().map(|r| (r.get("コード").py_str(), FIT_COLUMNS.map(|c| size(r.get(c))))).collect();
    for a in affected {
        let Some(now) = by.get(a["code"].as_str().unwrap_or("")) else { continue };
        if FIT_COLUMNS.iter().zip(now).any(|(c, v)| a["before"][*c] != json!(v)) {
            a.insert("shared_now".into(), J::Object(FIT_COLUMNS.iter().zip(now).map(|(c, v)| (c.to_string(), json!(v))).collect()));
        }
    }
}

/// 現物より大きい製品の範囲になるなら**止める**。余裕が10mmを切るなら言う(変わった列だけで見る)
fn guard_physical(affected: &[Map<String, J>], warnings: &mut Vec<String>) -> Fit<()> {
    let n = |v: &J| v.as_i64().unwrap_or(0);
    let over = |a: &Map<String, J>, room: i64| {
        let changed = |c: &str| a["changed"].as_array().is_some_and(|x| x.iter().any(|y| y == c));
        (changed("巾適合max") && n(&a["after"]["巾適合max"]) > n(&a["width_after"]) - room)
            || (changed("丈適合max") && n(&a["after"]["丈適合max"]) > n(&a["length_after"]) - room)
    };
    let name = |a: &Map<String, J>| {
        let code = a["code"].as_str().unwrap_or("");
        format!("例 {}×{} {}", a["width_after"], a["length_after"], if code.is_empty() { a["position"].as_str().unwrap_or("") } else { code })
    };
    let (big, rest): (Vec<_>, Vec<_>) = affected.iter().partition(|a| over(a, 0));
    if let Some(a) = big.first() {
        return Err(FitError(format!("現物より大きい製品まで載ることになるパレットがあります({}行。{})。範囲を見直してください。", big.len(), name(a)), UNSAFE));
    }
    let tight: Vec<_> = rest.into_iter().filter(|a| over(a, CLEARANCE)).collect();
    if let Some(a) = tight.first() {
        warnings.push(format!("現物との余裕が {CLEARANCE}mm より小さくなるパレットが {}行 あります({})。", tight.len(), name(a)));
    }
    Ok(())
}

fn mark_targets(mut affected: Vec<Map<String, J>>, chosen: &HashSet<i64>) -> Vec<Map<String, J>> {
    for a in &mut affected {
        let hit = a["no"].as_i64().is_some_and(|n| chosen.contains(&n));
        a.insert("target".into(), json!(hit));
    }
    affected.sort_by_cached_key(|a| (a["target"] != true, a["width"].as_i64(), a["length"].as_i64(), a["code"].as_str().unwrap_or("").to_string()));
    affected
}

/// 適合を直す見本
pub fn plan_fit(conn: &Connection, req: &J, places: &Places, now: &Now, id: String) -> Fit<J> {
    let (width, length) = (num(req, "width"), num(req, "length"));
    let group = text(&req["group"]);
    let (w, l) = (range(req, "w")?, range(req, "l")?);
    let shared = read_shared(places.threshold()?, now)?;
    let en = engine(&shared.conv)?;
    let all = pallets(conn)?;
    let at: Vec<usize> = (0..all.len()).filter(|i| all[*i].w == width && all[*i].l == length && (group.is_empty() || all[*i].group() == group)).collect();
    if at.is_empty() {
        return Err(FitError(format!("{width}×{length} のパレットが見つかりません。"), NOT_FOUND));
    }
    let targets: Vec<&Pallet> = at.iter().map(|i| &all[*i]).collect();
    let fits: Vec<RowFit> = all.iter().map(|p| pf::fit_row(&p.row, &en)).collect();
    let (rule, key) = (fits[at[0]].rule, fits[at[0]].key.clone());
    if at.iter().any(|i| fits[*i].rule != rule || fits[*i].key != key) {
        return bad("この寸法には、適合範囲の決まり方が違うパレットが混ざっています。業界・記号を選んでから直してください。");
    }
    let before: Vec<Shape> = all.iter().zip(&fits).map(|(p, f)| effective(p, Some(f))).collect();
    let cur = before[at[0]];
    let (changed_w, changed_l) = (w != (cur[0], cur[1]), l != (cur[2], cur[3]));
    if !changed_w && !changed_l {
        return bad("いまと同じ範囲です。変えたい値を入れてください。");
    }
    let source = if rule == RULE_BAND { None } else { fixed_source(&shared.conv, rule, &key) };
    if rule != RULE_BAND && source.is_none() {
        return Err(FitError("決めている行が共有の表に見つかりません。取り込み直してからもう一度。".into(), CHANGED));
    }
    let mut options = fit_options(rule, &key, source.as_ref().map_or("", |s| s.0), &targets, &all, &fits);
    let asked = text(&req["option"]);
    let chosen = if asked.is_empty() { options.iter().find(|o| o["default"] == true).and_then(|o| o["id"].as_str()).unwrap_or("").to_string() } else { asked };
    if !options.iter().any(|o| o["id"] == json!(chosen) && o["available"] == true) {
        return bad("その直し方はこのパレットでは選べません。");
    }
    for o in &mut options {
        let on = o["id"] == json!(chosen);
        o.insert("selected".into(), json!(on));
    }
    let (mut ops, mut notes, mut warnings) = (Vec::new(), Vec::new(), Vec::new());
    let first = targets[0];
    let int = Value::Int;
    let where_;
    match chosen.as_str() {
        "edit" => {
            let (table, row) = source.as_ref().expect("edit は固定の表だけ");
            let mut values = pairs([("更新日時", t(now.stamp()))]);
            if changed_w {
                values.extend(pairs([("巾適合最小値", int(w.0)), ("巾適合最大値", int(w.1))]));
            }
            if changed_l {
                values.extend(pairs([("丈適合最小値", int(l.0)), ("丈適合最大値", int(l.1))]));
            }
            where_ = format!("{}「{}」の行を直します", table_label(table), key_label(rule, &key));
            ops.push(Op::update(THRESHOLD, table, rowid_of(row), raw_of(&shared, table, row.get("__行"))?, values, where_.clone()));
        }
        "add_symbol" | "add_industry" => {
            let by_symbol = chosen == "add_symbol";
            let (table, column, name) = if by_symbol { ("PalletSymbolMaster", "記号", base_symbol(first.row.get("記号"))) } else { ("PalletIndustryMaster", "業界", industry_of(first.row.get("業界"))) };
            let (keta, ashi) = (consistent(&targets, "桁数").unwrap_or(0), consistent(&targets, "脚数").unwrap_or(0));
            let mut values = pairs([(column, t(name.clone())), ("巾適合最小値", int(w.0)), ("巾適合最大値", int(w.1)), ("丈適合最小値", int(l.0)), ("丈適合最大値", int(l.1))]);
            let label = if by_symbol {
                values.extend(pairs([("桁数", int(keta)), ("脚数", int(ashi))]));
                format!("記号表に「{name}」を足します(桁数 {keta}・脚数 {ashi} は今の値)")
            } else {
                format!("業界表に「{name}」を足します")
            };
            values.extend(pairs([("有効", int(1)), ("並び順", int(0)), ("備考", t(format!("{ADDED_MARK}({width}×{length})"))), ("更新日時", t(now.stamp()))]));
            where_ = format!("{}に「{name}」を足します", table_label(table));
            // 外してある(有効 0)同じ鍵の行があれば、足さずにそれを直して戻す
            match shared.conv[table].iter().find(|r| key_of(r, column) == normalize_key(&name)) {
                Some(r) => ops.push(Op::update(THRESHOLD, table, rowid_of(r), raw_of(&shared, table, r.get("__行"))?, values,
                                               format!("{}の「{name}」の行(外してあった)を直して使います", table_label(table)))),
                None => ops.push(Op::insert(THRESHOLD, table, values, label)),
            }
        }
        _ => {
            let split = chosen == "split";
            where_ = if split {
                let parts: Vec<String> = [(changed_w, format!("幅{width}")), (changed_l, format!("丈{length}"))].into_iter().filter(|x| x.0).map(|x| x.1).collect();
                format!("帯を分けて、{} だけの帯を作ります", parts.join("・"))
            } else {
                "帯ぜんぶの範囲を変えます".into()
            };
            for (on, table, n, r, dim) in [(changed_w, "PalletHabaThreshold", width, w, "幅"), (changed_l, "PalletDakeThreshold", length, l, "丈")] {
                if !on {
                    continue;
                }
                ops.extend(band_ops(&shared, table, n, r.0, r.1, split, dim, now)?);
                if r.1 > n - CLEARANCE {
                    notes.push(format!("{dim}の上限は現物−{CLEARANCE}mm の {} になります(帯で決まるパレットは、現物より {CLEARANCE}mm 小さい製品までしか載せません)。", cap_to_pallet(r.1, n)));
                }
            }
        }
    }
    let after = fits_all(&all, &engine(&apply_conv(&shared, &ops, now))?);
    let sizes: Vec<(i64, i64)> = all.iter().map(|p| (p.w, p.l)).collect();
    let mut affected = diff(&all, &before, &after, &sizes);
    if affected.is_empty() {
        warnings.push("この直し方では、変わるパレットがありません(上の決まりで上書きされています)。".into());
    }
    guard_physical(&affected, &mut warnings)?;
    note_shared_values(&mut affected, places.master.as_deref());
    let chosen_no: HashSet<i64> = targets.iter().map(|p| p.no).collect();
    let other = affected.iter().filter(|a| !a["no"].as_i64().is_some_and(|n| chosen_no.contains(&n))).count();
    if other > 0 {
        notes.push(format!("選んだパレットのほかに {other}行 変わります(一覧の「ほか」)。"));
    }
    let parts: Vec<String> = [(changed_w, "巾", cur[0], cur[1], w), (changed_l, "丈", cur[2], cur[3], l)].into_iter().filter(|x| x.0)
        .map(|(_, n, a, b, r)| format!("{n}適合 {a}〜{b} → {}〜{}", r.0, r.1)).collect();
    let label = if group.is_empty() { String::new() } else { format!(" {}", split_label(first)) };
    let summary = format!("{width}×{length}{label}: {where_}({})。変わるパレット {}行。", parts.join(" / "), affected.len());
    Ok(keep(Plan { id, size: false, made: Instant::now(), summary, ops, affected: mark_targets(affected, &chosen_no), warnings, notes, options, option: chosen,
                   threshold: shared.path, master: None, before, after, sizes_after: sizes.clone(), sizes, labels: all.iter().map(Pallet::label).collect() }))
}

// ------------------------------------------------------------------ サイズを直す
/// 前の寸法を決め打っているパレット限定条件(業界が空か同じもの)。**読めないのを「無い」にしない**
fn limit_rows(master: &Path, width: i64, length: i64, row: &Row) -> Fit<Vec<Row>> {
    let found = (|| -> Result<Vec<Row>, String> {
        if !sdb::list_tables(master, true)?.iter().any(|t| t == LIMIT_TABLE) {
            return Ok(vec![]);
        }
        sdb::read_query(master, &format!("SELECT rowid AS __行, * FROM {} WHERE CAST(パレット幅 AS INTEGER) = ? AND CAST(パレット丈 AS INTEGER) = ?", q(LIMIT_TABLE)),
                        &[Value::Int(width), Value::Int(length)])
    })().map_err(|x| FitError(format!("パレット限定条件を読めないので、見本を作れません: {x}"), NO_SOURCE))?;
    let industry = normalize_key(&industry_of(row.get("業界")));
    Ok(found.into_iter().filter(|r| stripped(r.get("業界")).is_empty() || key_of(r, "業界") == industry).collect())
}

fn pattern_count(conn: &Connection, width: i64, length: i64) -> i64 {
    [crate::patterns::HEADER, "PalletPatterns"].iter().filter_map(|table| {
        conn.query_row(&format!("SELECT COUNT(*) FROM [{table}] WHERE CAST(パレット幅 AS INTEGER) = ? AND CAST(パレット丈 AS INTEGER) = ?"), [width, length], |r| r.get::<_, i64>(0)).ok()
    }).sum()
}

/// この画面が分けた1寸法だけの帯が、**もうどのパレットにも使われない**ならつなぎ直す
fn merge_ops(shared: &Shared, after: &[Pallet], en: &Engine, width: i64, length: i64, now: &Now) -> Fit<(Vec<Op>, Vec<String>)> {
    let (mut ops, mut notes) = (Vec::new(), Vec::new());
    let i = |r: &Row, k: &str| size(r.get(k));
    for (table, n, dim) in [("PalletHabaThreshold", width, "幅"), ("PalletDakeThreshold", length, "丈")] {
        let bands = pf::select_rows(table, &shared.conv[table]);
        let Some(at) = bands.iter().position(|b| i(b, "入力最小値") == n && i(b, "入力最大値") == n && b.get("備考").text_or_empty().starts_with(SPLIT_MARK)) else { continue };
        let users = after.iter().filter(|r| (if dim == "幅" { r.w } else { r.l }) == n && pf::fit_row(&r.row, en).rule == RULE_BAND).count();
        if users > 0 {
            notes.push(format!("{dim}{n} だけの帯は、まだ {users}行 が使っているので残します。"));
            continue;
        }
        let fit = |b: &Row| (i(b, "適合最小値"), i(b, "適合最大値"));
        let sides = at.checked_sub(1).and_then(|k| bands.get(k)).zip(bands.get(at + 1)).filter(|(a, b)| fit(a) == fit(b));
        let Some((left, right)) = sides else {
            notes.push(format!("{dim}{n} だけの帯は使われなくなりますが、両隣の帯の範囲が違うのでそのまま残します。"));
            continue;
        };
        ops.push(Op::update(THRESHOLD, table, rowid_of(left), raw_of(shared, table, left.get("__行"))?,
                            pairs([("入力最大値", Value::Int(i(right, "入力最大値"))), ("更新日時", t(now.stamp()))]),
                            format!("{}を {}〜{} につなぎ直します", table_label(table), i(left, "入力最小値"), i(right, "入力最大値"))));
        for b in [&bands[at], right] {
            ops.push(Op::delete(THRESHOLD, table, rowid_of(b), raw_of(shared, table, b.get("__行"))?,
                                format!("{} {}〜{} を消します(つなぎ直したので)", table_label(table), i(b, "入力最小値"), i(b, "入力最大値"))));
        }
        notes.push(format!("{dim}{n} だけの帯は使われなくなるので、元の帯につなぎ直します。"));
    }
    Ok((ops, notes))
}

pub fn plan_size(conn: &Connection, req: &J, places: &Places, now: &Now, id: String) -> Fit<J> {
    let (width, length, new_w, new_l) = (num(req, "width"), num(req, "length"), num(req, "new_width"), num(req, "new_length"));
    let group = text(&req["group"]);
    if new_w <= 0 || new_l <= 0 {
        return bad("新しい幅と丈を入れてください。");
    }
    if (new_w, new_l) == (width, length) {
        return bad("いまと同じ寸法です。");
    }
    if group.is_empty() {
        return bad("業界・記号を選んでください(サイズはパレットごとに直します)。");
    }
    let all = pallets(conn)?;
    let rows: Vec<&Pallet> = all.iter().filter(|p| p.w == width && p.l == length && p.group() == group).collect();
    let (stock, catalog): (Vec<&Pallet>, Vec<&Pallet>) = rows.into_iter().partition(|p| p.stock());
    let wanted: HashSet<String> = req["rows"].as_array().into_iter().flatten().map(|c| strip(&text(c)).to_string()).filter(|c| !c.is_empty()).collect();
    let chosen: Vec<&Pallet> = catalog.into_iter().filter(|p| wanted.is_empty() || wanted.contains(&p.code())).collect();
    if chosen.is_empty() {
        return Err(FitError("直すパレットの行を選んでください。".into(), NOT_FOUND));
    }
    let codes: HashMap<String, String> = req["codes"].as_object().into_iter().flatten()
        .map(|(k, v)| (strip(k).to_string(), strip(&text(v)).to_string())).filter(|x| !x.1.is_empty()).collect();
    let change_code = !codes.is_empty();
    let or = |k: &str, d: &str| { let s = text(&req[k]); if s.is_empty() { d.to_string() } else { s } };
    let (stock_move, limit_move) = (or("stock", "keep") == "move", or("limit", "move") == "move");

    if let Some(c) = all.iter().find(|p| (p.w, p.l) == (new_w, new_l) && !p.stock() && p.group() == group && chosen.iter().any(|c| c.s("単位") == p.s("単位"))) {
        return bad(format!("{new_w}×{new_l} には、同じ業界・記号・単位のパレットがもうあります({})。そちらを使うか、先に整理してください。", c.label()));
    }
    if change_code {
        let used: HashSet<String> = all.iter().map(Pallet::code).collect();
        for p in &chosen {
            let old = p.code();
            let Some(new) = codes.get(&old) else { return bad(format!("{}({old})の新しいコードを入れてください。", p.s("単位"))) };
            if used.contains(new) {
                return bad(format!("コード {new} はもうマスタにあります。"));
            }
        }
        if codes.values().collect::<HashSet<_>>().len() != codes.len() {
            return bad("新しいコードが重なっています。");
        }
    }
    let master = places.master()?;
    let cannot = |x: String| FitError(format!("梱包資材マスタを読めません: {x}"), NO_SOURCE);
    let int = Value::Int;
    let sized = || pairs([("幅", int(new_w)), ("丈", int(new_l)), ("更新日時", t(now.stamp()))]);
    let mut found_rows = Vec::new();
    for p in &chosen {
        let code = p.code();
        if code.is_empty() {
            return bad(format!("コードの無い行は選べません({})。", p.label()));
        }
        let mut found = sdb::read_query(master, &format!("SELECT rowid AS __行, * FROM {} WHERE TRIM(コード) = ?", q(PALLETS)), &[t(code.clone())]).map_err(cannot)?;
        if found.len() != 1 || (size(found[0].get("幅")), size(found[0].get("丈"))) != (width, length) {
            return Err(FitError(format!("共有のパレット(コード {code})が {width}×{length} の1行として見つかりません。取り込み直してからもう一度。"), CHANGED));
        }
        found_rows.push(found.remove(0));
    }
    let mut ops = Vec::new();
    for (p, raw) in chosen.iter().zip(&found_rows) {
        let (rid, before, old, unit) = (rowid_of(raw), plain(raw), p.code(), p.s("単位"));
        if change_code {
            let new = &codes[&old];
            let mut values: Pairs = before.iter().filter(|x| x.0 != "管理番号").cloned().collect();
            for (k, v) in [("幅", int(new_w)), ("丈", int(new_l)), ("コード", t(new.clone())), ("更新日時", t(now.stamp()))] {
                put(&mut values, k, v);
            }
            for x in values.iter_mut().filter(|x| FIT_COLUMNS.contains(&x.0.as_str())) {
                x.1 = int(0);
            }
            ops.push(Op::insert(MASTER, PALLETS, values, format!("{unit} {new}({new_w}×{new_l})を足します")));
            ops.push(Op::delete(MASTER, PALLETS, rid, before, format!("{unit} {old}({width}×{length})を消します")));
        } else {
            ops.push(Op::update(MASTER, PALLETS, rid, before, sized(), format!("{unit} {old} を {width}×{length} → {new_w}×{new_l} にします")));
        }
    }
    let (mut notes, mut warnings) = (Vec::new(), Vec::new());
    let mut moved: HashSet<i64> = chosen.iter().map(|p| p.no).collect();
    let chosen_no = moved.clone();
    if !stock.is_empty() && stock_move {
        // 在庫の行はコードを持たないので、寸法・位置・業界・記号で共有の行を探す(同じ行を2度書かない)
        let found = sdb::read_query(master, &format!("SELECT rowid AS __行, * FROM {} WHERE CAST(幅 AS INTEGER) = ? AND CAST(丈 AS INTEGER) = ? AND TRIM(COALESCE(位置, '')) <> ''", q(PALLETS)),
                                    &[int(width), int(length)]).map_err(cannot)?;
        for raw in found.iter().filter(|r| group_key(r) == group) {
            ops.push(Op::update(MASTER, PALLETS, rowid_of(raw), plain(raw), sized(),
                                format!("在庫の行(位置 {}・{} {})も {new_w}×{new_l} にします", stripped(raw.get("位置")), raw.get("単位").text_or_empty(), size(raw.get("在庫数")))));
        }
        moved.extend(stock.iter().map(|p| p.no));
    } else if !stock.is_empty() {
        notes.push(format!("倉庫にある前のサイズの在庫 {}行(合計 {})は前の寸法のまま残します。在庫がある間は前のサイズも候補に出て、払い出しで0になると自動で消えます。",
                           stock.len(), stock.iter().map(|p| size(p.row.get("在庫数"))).sum::<i64>()));
    }
    // パレット限定条件。前の寸法にほかのパレットが残るときは、そのパレットを指しているかもしれないので書き換えない
    let remaining: Vec<&Pallet> = all.iter().filter(|p| (p.w, p.l) == (width, length) && !p.stock() && !chosen_no.contains(&p.no)).collect();
    for raw in limit_rows(master, width, length, &chosen[0].row)? {
        let spec = stripped(raw.get("包装仕様NO"));
        let industry = key_of(&raw, "業界");
        let still: Vec<&&Pallet> = remaining.iter().filter(|p| industry.is_empty() || normalize_key(&industry_of(p.row.get("業界"))) == industry).collect();
        if let Some(s) = still.first() {
            notes.push(format!("パレット限定条件({spec})は前の寸法 {width}×{length} のまま残します(その寸法に {} ほか {}行 が残るため)。", s.label(), still.len()));
        } else if limit_move {
            ops.push(Op::update(MASTER, LIMIT_TABLE, rowid_of(&raw), plain(&raw), pairs([("パレット幅", int(new_w)), ("パレット丈", int(new_l)), ("更新日時", t(now.stamp()))]),
                                format!("パレット限定条件({spec})の決め打つ寸法を {new_w}×{new_l} にします")));
        } else {
            warnings.push(format!("パレット限定条件({spec})は前の寸法 {width}×{length} を決め打ったままになります(そのロットでは、在庫が尽きるとパレットが出なくなります)。"));
        }
    }
    let patterns = pattern_count(conn, width, length);
    if patterns > 0 {
        notes.push(format!("前の寸法 {width}×{length} の実績パターン {patterns}件は、そのまま残ります(この版では新しい寸法へは写しません。新しい寸法で覚え直してください)。"));
    }
    let shared = read_shared(places.threshold()?, now)?;
    let en = engine(&shared.conv)?;
    let before = fits_all(&all, &en);
    let after_rows: Vec<Pallet> = all.iter().map(|p| if moved.contains(&p.no) { p.sized(new_w, new_l) } else { p.clone() }).collect();
    if req["merge"] != false {
        let (more, said) = merge_ops(&shared, &after_rows, &en, width, length, now)?;
        ops.extend(more);
        notes.extend(said);
    }
    let en_after = engine(&apply_conv(&shared, &ops, now))?;
    let after = fits_all(&after_rows, &en_after);
    let sizes_after: Vec<(i64, i64)> = after_rows.iter().map(|p| (p.w, p.l)).collect();
    let mut affected = diff(&all, &before, &after, &sizes_after);
    if change_code {
        for a in affected.iter_mut().filter(|a| a["no"].as_i64().is_some_and(|n| chosen_no.contains(&n))) {
            let code = a["code"].as_str().unwrap_or("").to_string();
            a.insert("code_after".into(), json!(codes.get(&code).unwrap_or(&code)));
        }
    }
    note_shared_values(&mut affected, places.master.as_deref());
    let first = chosen[0].sized(new_w, new_l);
    let fit = pf::fit_row(&first.row, &en_after);
    if fit.rule != RULE_BAND {
        let f = effective(&first, Some(&fit));
        let name = rule_label(fit.rule);
        notes.push(format!("適合は{name}「{}」で決まるので、寸法に合わせては変わりません(巾 {}〜{} / 丈 {}〜{})。合わなければ、続けて「適合」で直してください。", key_label(fit.rule, &fit.key), f[0], f[1], f[2], f[3]));
        if f[1] > new_w || f[3] > new_l {
            warnings.push(format!("いまの{name}の範囲は、新しい寸法 {new_w}×{new_l} より大きい製品まで入っています。続けて「適合」で直してください。"));
        }
    }
    let summary = format!("{width}×{length} {} を {new_w}×{new_l} に{}。変わる行 {}行。", split_label(chosen[0]),
                          if change_code { "入れ替えます(新しいコード)" } else { "直します(コードはそのまま)" }, affected.len());
    Ok(keep(Plan { id, size: true, made: Instant::now(), summary, ops, affected: mark_targets(affected, &moved), warnings, notes, options: vec![], option: String::new(),
                   threshold: shared.path, master: Some(master.into()), before, after, sizes: all.iter().map(|p| (p.w, p.l)).collect(), sizes_after,
                   labels: all.iter().map(Pallet::label).collect() }))
}

// ------------------------------------------------------------------ 製品で確かめる
pub fn check_product(plan_id: &str, width: &J, length: &J) -> Fit<J> {
    let plan = get_plan(plan_id)?;
    let (w, l) = (size(&val(width)), size(&val(length)));
    if w <= 0 || l <= 0 {
        return bad("製品の幅と丈を入れてください。");
    }
    let t = TOLERANCE;
    let hits = |fits: &[Shape], sizes: &[(i64, i64)]| -> HashSet<usize> {
        fits.iter().zip(sizes).enumerate().filter(|(_, (f, s))| {
            [(w, l), (l, w)].iter().any(|&(a, b)| f[0] - t <= a && a <= f[1] + t && f[2] - t <= b && b <= f[3] + t && a <= s.0 + t && b <= s.1 + t)
        }).map(|x| x.0).collect()
    };
    let (before, after) = (hits(&plan.before, &plan.sizes), hits(&plan.after, &plan.sizes_after));
    let names = |a: &HashSet<usize>, b: &HashSet<usize>| {
        let mut out: Vec<&str> = a.difference(b).map(|i| plan.labels[*i].as_str()).collect();
        out.sort_unstable();
        out.truncate(30);
        out
    };
    Ok(json!({"ok": true, "width": w, "length": l, "before": before.len(), "after": after.len(), "added": names(&after, &before), "removed": names(&before, &after),
              "kept": before.intersection(&after).count(),
              "note": "適合範囲と現物の寸法だけで見た候補です(±5mm・向きは両方)。業界の順や2山の決まりは資材選択で決まります。"}))
}

// ------------------------------------------------------------------ 共有へ書く
fn as_float(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        Value::Bool(b) => Some(*b as i64 as f64),
        v => py_float(&v.py_str()),
    }
}

fn same(now: &Value, was: &Value) -> bool {
    if matches!(now, Value::Null) || matches!(was, Value::Null) {
        return now == was;
    }
    match (as_float(now), as_float(was)) {
        (Some(a), Some(b)) => a == b,
        _ => now.py_str() == was.py_str(),
    }
}

/// `value` を、その列に**いま入っている値と同じ形**で(Access から変換した表は、数も文字で入っている)
fn like(sample: &Value, value: Value) -> Value {
    match (sample, value) {
        (Value::Text(_), Value::Int(i)) => t(i.to_string()),
        (Value::Text(_), Value::Float(f)) => t(if f.fract() == 0.0 { (f as i64).to_string() } else { Value::Float(f).py_str() }),
        (Value::Float(_), Value::Int(i)) => Value::Float(i as f64),
        (_, v) => v,
    }
}

/// 更新日時も、その列にいま入っている書き方にそろえる
fn stamp_like(sample: &Value, value: Value) -> Value {
    let (Value::Text(s), Value::Text(v)) = (sample, &value) else { return value };
    let Some(at) = exact(v, "%Y/%m/%d %H:%M:%S", "dddd/dd/dd dd:dd:dd") else { return value };
    for (form, shape) in [("%Y-%m-%dT%H:%M:%S", "dddd-dd-ddTdd:dd:dd"), ("%Y-%m-%d %H:%M:%S", "dddd-dd-dd dd:dd:dd")] {
        if shaped(strip(s), shape) {
            return t(at.format(form).to_string());
        }
    }
    value
}

fn shaped(s: &str, shape: &str) -> bool {
    s.chars().count() == shape.chars().count() && s.chars().zip(shape.chars()).all(|(c, p)| if p == 'd' { crate::pynum::digit(c).is_some() } else { c == p })
}

fn exact(s: &str, form: &str, shape: &str) -> Option<NaiveDateTime> {
    shaped(s, shape).then(|| NaiveDateTime::parse_from_str(s, form).ok()).flatten()
}

/// 取引の中の手
struct Tx<'a>(&'a sdb::Reader);

impl Tx<'_> {
    fn query(&self, sql: &str, args: &[Value]) -> Fit<Vec<Row>> {
        self.0.query(sql, args).map_err(|m| FitError(m, SOURCE))
    }
    fn run(&self, sql: &str, args: &[Value]) -> Fit<i64> {
        run(self.0.connection(), sql, args).map_err(|x| FitError(error_text(&x), SOURCE))
    }
    fn insert(&self, table: &str, values: &Pairs) -> Fit<i64> {
        if values.is_empty() {
            return Err(FitError("入れる値がありません。".into(), SOURCE));
        }
        let cols: Vec<String> = values.iter().map(|v| q(&v.0)).collect();
        let args: Vec<Value> = values.iter().map(|v| v.1.clone()).collect();
        self.run(&format!("INSERT INTO {} ({}) VALUES ({})", q(table), cols.join(", "), vec!["?"; args.len()].join(", ")), &args)?;
        Ok(self.0.connection().last_insert_rowid())
    }
}

/// 共有のファイルの側のしくじり(Python の `SourceError`)
const SOURCE: &str = "source";

/// 書く値を、その行(無ければ表の1行目)の値の形にそろえる
fn typed(tx: &Tx, table: &str, values: &Pairs, before: Option<&Row>) -> Fit<Pairs> {
    let first;
    let sample = match before {
        Some(r) => Some(r),
        None => {
            first = tx.query(&format!("SELECT * FROM {} LIMIT 1", q(table)), &[])?;
            first.first()
        }
    };
    Ok(values.iter().map(|(k, v)| {
        let s = sample.and_then(|r| r.0.iter().rev().find(|x| &x.0 == k)).map(|x| &x.1);
        (k.clone(), match s {
            None => v.clone(),
            Some(s) if k == "更新日時" => stamp_like(s, v.clone()),
            Some(s) => like(s, v.clone()),
        })
    }).collect())
}

fn moved_error(table: &str) -> FitError {
    FitError(format!("{}が、見本を作ったあとにほかで変わりました。もう一度「変わるところを見る」を押してください。", table_label(table)), CHANGED)
}

fn still_same(now: &[Row], op: &Op) -> bool {
    now.first().is_some_and(|r| op.before.iter().all(|(k, v)| same(r.get(k), v)))
}

/// 足す行の番号。元に戻すときは**元の番号**を使う(空いていれば)。無ければ最大+1
fn free_number(tx: &Tx, table: &str, column: &str, wanted: Option<&Value>, next: &mut HashMap<String, i64>) -> Fit<i64> {
    if let Some(w) = wanted.filter(|w| !matches!(w, Value::Null) && **w != t("")) {
        if tx.query(&format!("SELECT 1 FROM {} WHERE CAST({} AS INTEGER) = ?", q(table), q(column)), &[Value::Int(size(w))])?.is_empty() {
            return Ok(size(w));
        }
    }
    if !next.contains_key(table) {
        let top = tx.query(&format!("SELECT MAX(CAST({} AS INTEGER)) AS n FROM {}", q(column), q(table)), &[])?;
        next.insert(table.into(), top.first().map_or(0, |r| size(r.get("n"))) + 1);
    }
    let n = next.get_mut(table).expect("いま入れた");
    *n += 1;
    Ok(*n - 1)
}

type Finish<'a> = &'a dyn Fn(&Tx, &[J]) -> Fit<i64>;

/// 1つのファイルへ ops をまとめて書く(**全部か、何もしないか**)。返すのは、元に戻すための記録と `finish` の返した値
fn run_ops(path: &Path, ops: &[Op], finish: Option<Finish>) -> Fit<(Vec<J>, Option<i64>)> {
    let (reader, _) = sdb::open(path, false, &mut Vec::new()).map_err(|m| FitError(m, SOURCE))?;
    let conn = reader.connection();
    conn.execute_batch("BEGIN IMMEDIATE").map_err(|x| FitError(error_text(&x), SOURCE))?;
    let tx = Tx(&reader);
    let work = || -> Fit<(Vec<J>, Option<i64>)> {
        let mut done = Vec::new();
        let mut next = HashMap::new();
        for op in ops {
            let mut entry = op.to_json();
            let at = Value::Int(op.rowid.unwrap_or(0));
            let now = if op.act == Act::Insert { vec![] } else {
                let now = tx.query(&format!("SELECT * FROM {} WHERE rowid = ?", q(&op.table)), std::slice::from_ref(&at))?;
                if !still_same(&now, op) {
                    return Err(moved_error(&op.table));
                }
                now
            };
            match op.act {
                Act::Update => {
                    let values = typed(&tx, &op.table, &op.values, now.first())?;
                    let sets: Vec<String> = values.iter().map(|v| format!("{} = ?", q(&v.0))).collect();
                    let args: Vec<Value> = values.iter().map(|v| v.1.clone()).chain([at]).collect();
                    tx.run(&format!("UPDATE {} SET {} WHERE rowid = ?", q(&op.table), sets.join(", ")), &args)?;
                    entry.insert("after".into(), object(&values));
                }
                Act::Delete => {
                    tx.run(&format!("DELETE FROM {} WHERE rowid = ?", q(&op.table)), &[at])?;
                }
                Act::Insert => {
                    let present: HashSet<String> = tx.query(&format!("PRAGMA table_info({})", q(&op.table)), &[])?.iter().map(|r| r.get("name").py_str()).collect();
                    let mut values: Pairs = op.values.iter().filter(|v| present.contains(&v.0)).cloned().collect();
                    // 番号の列は空にしない(Access から変換した表は自動で番号が入らない)
                    let number = if op.table == PALLETS { "管理番号" } else { "ID" };
                    if present.contains(number) {
                        let n = free_number(&tx, &op.table, number, find_in(&values, number), &mut next)?;
                        put(&mut values, number, Value::Int(n));
                    }
                    let values = typed(&tx, &op.table, &values, None)?;
                    let rid = tx.insert(&op.table, &values)?;
                    entry.insert("rowid".into(), json!(rid));
                    entry.insert("after".into(), object(&values));
                }
            }
            done.push(J::Object(entry));
        }
        let extra = finish.map(|f| f(&tx, &done)).transpose()?;
        Ok((done, extra))
    };
    match work().and_then(|got| conn.execute_batch("COMMIT").map(|_| got).map_err(|x| FitError(error_text(&x), SOURCE))) {
        Ok(got) => Ok(got),
        Err(x) => {
            if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK");
            }
            Err(x)
        }
    }
}

/// 書く前に、消す・直す行がまだ見本のときのままかを**読むだけで**確かめる
fn precheck(path: &Path, ops: &[Op]) -> Fit<()> {
    for op in ops.iter().filter(|o| o.act != Act::Insert) {
        let now = sdb::read_query(path, &format!("SELECT * FROM {} WHERE rowid = ?", q(&op.table)), &[Value::Int(op.rowid.unwrap_or(0))]).map_err(|m| FitError(m, SOURCE))?;
        if !still_same(&now, op) {
            return Err(moved_error(&op.table));
        }
    }
    Ok(())
}

/// 書く前に共有のファイルを手元へ写す
fn backup(path: &Path, folder: &Path, why: &str, now: &Now) -> Fit<String> {
    let name = sdb::file_name(path);
    let target = folder.join(format!("{}_{why}_{}{}", sdb::stem_of(&name), now.file(), sdb::py_suffix(&name)));
    std::fs::create_dir_all(folder).and_then(|_| sdb::copy_file(path, &target)).map_err(|x| FitError(x.to_string(), SOURCE))?;
    Ok(target.to_string_lossy().into_owned())
}

fn write_log(tx: &Tx, entry: &Pairs, done: &[J]) -> Fit<i64> {
    tx.run(&format!("CREATE TABLE IF NOT EXISTS {} ( 番号 INTEGER PRIMARY KEY AUTOINCREMENT, 日時 TEXT NOT NULL DEFAULT '', 端末 TEXT NOT NULL DEFAULT '', \
                     利用者 TEXT NOT NULL DEFAULT '', 種類 TEXT NOT NULL DEFAULT '', 内容 TEXT NOT NULL DEFAULT '', 行数 INTEGER NOT NULL DEFAULT 0, \
                     操作 TEXT NOT NULL DEFAULT '', 戻した INTEGER NOT NULL DEFAULT 0, 戻した日時 TEXT NOT NULL DEFAULT '')", q(LOG_TABLE)), &[])?;
    let mut values = entry.clone();
    put(&mut values, "操作", t(pyjson::dumps(&J::Array(done.to_vec()))));
    tx.insert(LOG_TABLE, &values)
}

/// 反映・元に戻すの結果。`follow` なら、Python が手元へ取り込み直して、その一言を `message` の後ろに足す
#[derive(Debug, Clone, Default)]
pub struct Applied {
    pub ok: bool,
    pub message: String,
    pub log_no: Option<i64>,
    pub reason: String,
    pub follow: bool,
    /// 梱包資材マスタも書いた(取り込み直す)
    pub master: bool,
}

impl Applied {
    fn refuse(x: FitError) -> Applied {
        Applied { message: x.0, reason: if x.1 == SOURCE { NO_SOURCE } else { x.1 }.into(), ..Default::default() }
    }
    pub fn to_json(&self) -> J {
        json!({"ok": self.ok, "message": self.message, "log_no": self.log_no, "reason": self.reason, "follow": self.follow, "master": self.master})
    }
}

fn entry_of(places: &Places, now: &Now, kind: &str, what: String, rows: i64) -> Pairs {
    pairs([("日時", t(now.stamp())), ("端末", t(places.pc.clone())), ("利用者", t(places.login.clone())), ("種類", t(kind)), ("内容", t(what)), ("行数", Value::Int(rows))])
}

pub fn apply(plan_id: &str, places: &Places, now: &Now) -> Applied {
    apply_inner(plan_id, places, now).unwrap_or_else(Applied::refuse)
}

fn apply_inner(plan_id: &str, places: &Places, now: &Now) -> Fit<Applied> {
    let plan = get_plan(plan_id)?;
    if let Some(why) = &places.refused {
        return Err(FitError(why.clone(), NOT_ALLOWED));
    }
    if plan.ops.is_empty() {
        return bad("変えるものがありません。");
    }
    let (on_master, on_threshold): (Vec<Op>, Vec<Op>) = plan.ops.iter().cloned().partition(|o| o.file == MASTER);
    let threshold = places.threshold()?;
    if threshold != plan.threshold {
        return Err(FitError("パレット閾値マスタの置き場所が変わりました。見本を作り直してください。".into(), CHANGED));
    }
    let master = if on_master.is_empty() { None } else { Some(places.master()?) };
    if master.is_some() && plan.master.is_some() && master != plan.master.as_deref() {
        return Err(FitError("梱包資材マスタの置き場所が変わりました。見本を作り直してください。".into(), CHANGED));
    }
    let entry = |what: String| entry_of(places, now, if plan.size { "サイズ" } else { "適合" }, what, plan.affected.len() as i64);
    let mut done: Vec<J> = Vec::new();
    let mut backups = Vec::new();
    let record = |what: String, prefix: &[J], ops: &[Op]| {
        let e = entry(what);
        run_ops(threshold, ops, Some(&|tx: &Tx, now_done: &[J]| write_log(tx, &e, &[prefix, now_done].concat())))
    };
    let wrote = (|| {
        if let Some(m) = master {
            precheck(threshold, &on_threshold)?;
            backups.push(backup(m, &places.backup, "パレット適合設定の前", now)?);
            done = run_ops(m, &on_master, None)?.0;
        }
        backups.push(backup(threshold, &places.backup, "パレット適合設定の前", now)?);
        record(plan.summary.clone(), &done, &on_threshold)
    })();
    match wrote {
        Ok((_, log_no)) => {
            PLANS.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p.id != plan.id);
            log::info(NAME, &format!("パレット適合設定を反映しました(記録 {}): {} 控え {}", log_no.unwrap_or(0), plan.summary, backups.join(" / ")));
            Ok(Applied { ok: true, message: format!("反映しました。{}", plan.summary), log_no, follow: true, master: master.is_some(), ..Default::default() })
        }
        Err(x) if done.is_empty() => {
            log::warn(NAME, &format!("パレット適合設定: 共有へ書けませんでした: {}", x.0));
            Err(if x.1 == SOURCE { FitError(format!("共有のマスタへ書けませんでした: {}", x.0), NO_SOURCE) } else { x })
        }
        Err(x) => {
            // パレットの行は書けた。帯のつなぎ直しはあきらめて、記録だけ残す(元に戻せるように)
            log::error(NAME, &format!("パレット適合設定: パレットは直したが閾値マスタで止まりました: {}", x.0));
            let log_no = match record(format!("{}(帯のつなぎ直しはできませんでした)", plan.summary), &done, &[]) {
                Ok((_, n)) => n,
                Err(again) => {
                    log::error(NAME, &format!("パレット適合設定: 変更の記録も書けませんでした: {} / 書いた行: {}", again.0, pyjson::dumps(&J::Array(done))));
                    None
                }
            };
            let tail = if log_no.is_some() { "変更の記録は残したので、元に戻せます。" } else { "変更の記録も残せませんでした(ログに書いた行を残しました)。" };
            Ok(Applied { ok: false, message: format!("パレットの行は直しましたが、閾値マスタで止まりました({})。{tail}", x.0), log_no,
                         reason: if x.1 == SOURCE { NO_SOURCE } else { x.1 }.into(), follow: true, master: true })
        }
    }
}

// ------------------------------------------------------------------ 記録・元に戻す
pub fn history(places: &Places, limit: i64) -> J {
    let Some(path) = &places.threshold else { return json!([]) };
    let got = (|| -> Result<Vec<Row>, String> {
        if !sdb::list_tables(path, true)?.iter().any(|t| t == LOG_TABLE) {
            return Ok(vec![]);
        }
        sdb::read_query(path, &format!("SELECT 番号, 日時, 端末, 利用者, 種類, 内容, 行数, 戻した, 戻した日時 FROM {} ORDER BY 番号 DESC LIMIT ?", q(LOG_TABLE)), &[Value::Int(limit)])
    })();
    json!(got.unwrap_or_default().iter().map(|r| object(&r.as_dict())).collect::<Vec<_>>())
}

pub fn undo(log_no: &J, places: &Places, now: &Now) -> Applied {
    undo_inner(log_no, places, now).unwrap_or_else(Applied::refuse)
}

fn undo_inner(log_no: &J, places: &Places, now: &Now) -> Fit<Applied> {
    if let Some(why) = &places.refused {
        return Err(FitError(why.clone(), NOT_ALLOWED));
    }
    let number = size(&val(log_no));
    let unread = |m: String| FitError(format!("記録を読めません: {m}"), NO_SOURCE);
    let threshold = places.threshold().map_err(|x| unread(x.0))?;
    let rows = if sdb::list_tables(threshold, true).map_err(unread)?.iter().any(|t| t == LOG_TABLE) {
        sdb::read_query(threshold, &format!("SELECT * FROM {} WHERE 番号 = ?", q(LOG_TABLE)), &[Value::Int(number)]).map_err(unread)?
    } else {
        vec![]
    };
    let Some(entry) = rows.first() else { return Err(FitError("その記録はありません。".into(), NOT_FOUND)) };
    if size(entry.get("戻した")) != 0 {
        return bad("この記録はもう元に戻してあります。");
    }
    if entry.get("種類").text_or_empty() == KIND_UNDO {
        return bad("「元に戻した」記録は戻せません(戻したい変更をもう一度反映してください)。");
    }
    let text = entry.get("操作").text_or_empty();
    let Ok(done) = pyjson::loads(if text.is_empty() { "[]" } else { &text }) else {
        return Err(FitError("記録を読めません(中身が壊れています)。".into(), UNSAFE));
    };
    let (mut on_master, mut on_threshold) = (Vec::new(), Vec::new());
    for d in done.as_array().into_iter().flatten().rev() {
        let (after, before) = (from_object(&d["after"]), from_object(&d["before"]));
        let table = d["table"].as_str().unwrap_or("");
        let file = if d["file"] == MASTER { MASTER } else { THRESHOLD };
        let rowid = d["rowid"].as_i64().unwrap_or(0);
        let label = table_label(table);
        let op = match d["action"].as_str() {
            Some("update") => {
                let back = after.iter().map(|(k, _)| (k.clone(), find_in(&before, k).cloned().unwrap_or(Value::Null))).collect();
                Op::update(file, table, rowid, after, back, format!("{label}の行を元の値へ"))
            }
            Some("insert") => Op::delete(file, table, rowid, after.into_iter().filter(|x| x.0 != "更新日時").collect(), format!("{label}の足した行を消す")),
            Some("delete") => Op::insert(file, table, before, format!("{label}の消した行を戻す")),
            _ => continue,
        };
        if file == MASTER { on_master.push(op) } else { on_threshold.push(op) }
    }
    let e = entry_of(places, now, KIND_UNDO, format!("記録 {number} を元に戻しました: {}", entry.get("内容").text_or_empty()), size(entry.get("行数")));
    let finish = |tx: &Tx, _: &[J]| -> Fit<i64> {
        let n = tx.run(&format!("UPDATE {} SET 戻した = 1, 戻した日時 = ? WHERE 番号 = ? AND 戻した = 0", q(LOG_TABLE)), &[t(now.stamp()), Value::Int(number)])?;
        if n != 1 {
            return Err(FitError("この記録は、ほかの端末がいま元に戻しました。".into(), CHANGED));
        }
        write_log(tx, &e, &[])
    };
    (|| {
        if !on_master.is_empty() {
            precheck(threshold, &on_threshold)?;
            let m = places.master()?;
            backup(m, &places.backup, "パレット適合設定を戻す前", now)?;
            run_ops(m, &on_master, None)?;
        }
        backup(threshold, &places.backup, "パレット適合設定を戻す前", now)?;
        run_ops(threshold, &on_threshold, Some(&finish))
    })().map_err(|x: FitError| {
        if x.1 == SOURCE {
            return FitError(format!("共有のマスタへ書けませんでした: {}", x.0), NO_SOURCE);
        }
        let more = if x.1 == CHANGED { "(あとの記録から順に戻してください)" } else { "" };
        FitError(x.0.replace("見本を作ったあとに", "反映したあとに") + more, x.1)
    })?;
    log::info(NAME, &format!("パレット適合設定: 記録 {number} を元に戻しました"));
    Ok(Applied { ok: true, message: format!("記録 {number} を元に戻しました。"), log_no: Some(number), follow: true, master: !on_master.is_empty(), ..Default::default() })
}

// ------------------------------------------------------------------ Python からの頼み
pub fn ask(conn: &Connection, what: &str, b: &J, new_id: &mut dyn FnMut() -> String) -> Option<Result<J, String>> {
    if what == "fit_recompute" {
        return Some(pf::recompute(conn).map(|mut got| {
            // `error` は「頼みそのもののしくじり」の印なので、できなかった理由は別の名前で返す
            if let Some(o) = got.as_object_mut() {
                let why = o.remove("error").unwrap_or(J::Null);
                o.insert("why".into(), why);
            }
            got
        }));
    }
    if !what.starts_with("fit_") {
        return None;
    }
    let s = |k: &str| b[k].as_str().unwrap_or("").to_string();
    let path = |k: &str| b[k].as_str().filter(|p| !p.is_empty()).map(PathBuf::from);
    let places = Places { threshold: path("threshold"), threshold_why: s("threshold_why"), master: path("master"), master_why: s("master_why"), backup: PathBuf::from(s("backup")),
                          refused: b["refused"].as_str().map(String::from), pc: s("pc"), login: s("login") };
    let now = match NaiveDateTime::parse_from_str(&s("now"), "%Y-%m-%d %H:%M:%S") {
        Ok(n) => Now(n),
        Err(_) => Now(chrono::Local::now().naive_local()),
    };
    let req = &b["req"];
    let got = match what {
        "fit_find" => find(conn, &req["width"], &req["length"]),
        "fit_plan" if req["kind"] == "size" => plan_size(conn, req, &places, &now, new_id()),
        "fit_plan" => plan_fit(conn, req, &places, &now, new_id()),
        "fit_check" => check_product(&text(&req["plan_id"]), &req["width"], &req["length"]),
        "fit_apply" => Ok(apply(&s("plan_id"), &places, &now).to_json()),
        "fit_undo" => Ok(undo(&b["log_no"], &places, &now).to_json()),
        "fit_history" => Ok(json!({"history": history(&places, 30)})),
        _ => return None,
    };
    Some(match got {
        Ok(v) => Ok(json!({"got": v})),
        Err(FitError(m, "internal")) => Err(m),
        Err(FitError(m, reason)) => Ok(json!({"refused": m, "reason": reason})),
    })
}
