//! 業1 マスタ管理(元: `packaging_tool/master_admin.py`・`master_columns.py`・`master_schema.py`・`master_browse.py`・`pallet_dupes.py`)。
//!
//! - 見る: 表の一覧と、1つの表の中身(`browse`)。**取り込み元を直に読む**(直したものが本当に入ったかを見るため)
//! - 直す: 行を直す・足す・消す、表を作る・作り直す・消す、列を足す。行は「画面が見ていたとおり」のときだけ書く
//! - 取り込みの前に、発火条件の表を取り込み元に用意する(`ensure_rule_tables`)
//!
//! 直せるかどうか(権限・管理者認証)・置き場所・書いたあとの取り込み直しは Python が受け持ち、場所と断りの文を渡してくる。
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use crate::imports::{self, Diag};
use crate::local_db;
use crate::log;
use crate::pyjson::{py_repr_str, py_str_plain};
use crate::pynum::{py_float, repr, strip, Value};
use crate::source_db::{self as sdb, quote_identifier as q, SourceConnection};
use crate::sqlite_toolkit::{select, utf8, Row};
use crate::stock_reserve::j;
use crate::sync_sources::{material_db_missing_why, where_written, Names};

const NAME: &str = "packaging_tool.master_admin";
const SCHEMA: &str = "packaging_tool.master_admin.schema";
const PALLETS: &str = "PalletMaster";

static DATA: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../data/master_admin.json")).expect("master_admin.json"));

/// 案内の例に出す取引先名。名前を持つのは手元DB の初期値(`local_schema.json`)の1か所だけ
static CUSTOMER: LazyLock<String> = LazyLock::new(|| {
    let seed = local_db::DATA["seeds"].as_array().unwrap().iter().find(|t| t["table"] == "パレット限定条件").expect("パレット限定条件の初期値");
    seed["rows"][0].as_array().unwrap().iter().find(|c| c[0] == "取引先名称").and_then(|c| c[1].as_str()).expect("取引先名称").into()
});

fn s(v: &J) -> &str {
    v.as_str().unwrap_or("")
}

fn has(list: &J, name: &str) -> bool {
    list.as_array().is_some_and(|a| a.iter().any(|x| x == name))
}

fn strings(list: &J) -> Vec<&str> {
    list.as_array().into_iter().flatten().filter_map(J::as_str).collect()
}

/// 画面から来た値(JSON)→ 値
fn val(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Float(n.as_f64().unwrap_or(0.0))),
        J::String(t) => Value::Text(t.clone()),
        _ => Value::Text(py_str_plain(v)),
    }
}

fn text(t: impl Into<String>) -> Value {
    Value::Text(t.into())
}

fn names_text(names: &[&str]) -> String {
    format!("[{}]", names.iter().map(|n| py_repr_str(n)).collect::<Vec<_>>().join(", "))
}

// ------------------------------------------------------------------ 断り・結果
pub const NOT_ALLOWED: &str = "not_allowed";
pub const NOT_EDITABLE: &str = "not_editable";
pub const BAD_VALUE: &str = "bad_value";
pub const NO_SOURCE: &str = "no_source";
pub const NO_ROW: &str = "no_row";
pub const WRITE_FAILED: &str = "write_failed";
pub const NOT_CREATABLE: &str = "not_creatable";
pub const ALREADY: &str = "already";
/// 頼みそのもののしくじり(Python では例外になるもの)
const INTERNAL: &str = "internal";

#[derive(Debug, Clone, PartialEq)]
pub struct Refused(pub String, pub &'static str);
type Done<T> = Result<T, Refused>;

fn no<T>(why: impl Into<String>, reason: &'static str) -> Done<T> {
    Err(Refused(why.into(), reason))
}

/// SQLite に入らない大きさの整数。Python は**書こうとしたとき**に例外になる(それまでの断りのほうが先)
const TOO_BIG: &str = "Python int too large to convert to SQLite INTEGER";

fn write_failed(table: &str, why: String) -> Refused {
    if why == TOO_BIG {
        return Refused(why, INTERNAL);
    }
    log::warn(NAME, &format!("{table} へ書けませんでした: {why}"));
    Refused(format!("取り込み元へ書けませんでした: {why}"), WRITE_FAILED)
}

/// 呼ぶ側(Python)が決めるもの
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// その表のあるファイル
    pub path: Option<PathBuf>,
    /// 見つからないときの呼び名と置き場所
    pub label: String,
    pub dir: String,
    /// 梱包資材マスタ(「持ってきた表」の記録はここにある)
    pub material: Option<PathBuf>,
    /// 直せない理由(直せるなら None)
    pub refused: Option<String>,
    pub admin: bool,
    pub pc: String,
    pub backup: PathBuf,
    pub diag: Option<PathBuf>,
    pub now: String,
}

impl Places {
    fn missing(&self) -> Refused {
        Refused(format!("{}が見つかりません。{} を確かめてください。", self.label, self.dir), NO_SOURCE)
    }
}

// ------------------------------------------------------------------ どの表を直せるか(master_common)
pub fn managed(table: &str) -> bool {
    DATA["managed"].as_array().unwrap().iter().any(|m| m[0] == table)
}

pub fn brought_tables(path: Option<&Path>) -> HashSet<String> {
    let Some(path) = path else { return HashSet::new() };
    sdb::read_query(path, &format!("SELECT 表 FROM {}", q(s(&DATA["brought"]))), &[])
        .unwrap_or_default()
        .iter()
        .map(|r| r.get("表").text_or_empty())
        .filter(|t| !t.is_empty())
        .collect()
}

/// このツールの控えの表(足した表・足した列)
pub fn registries() -> [&'static str; 2] {
    [s(&DATA["brought"]), s(&DATA["added"])]
}
/// このツールが初期値入りで作る表
pub fn auto_created() -> Vec<&'static str> {
    strings(&DATA["auto_create"])
}

fn added_columns(path: &Path, table: &str) -> Vec<(String, String)> {
    added_columns_strict(path, table).unwrap_or_default()
}
/// マスタ管理で足した列(列, 型)。控えの表が無いのは「無し」、読めないのは Err
pub fn added_columns_strict(path: &Path, table: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    if table.is_empty() {
        return Ok(out);
    }
    let rows = match sdb::read_query(path, &format!("SELECT 列, 型 FROM {} WHERE 表 = ? ORDER BY rowid", q(s(&DATA["added"]))), &[text(table)]) {
        Ok(r) => r,
        Err(e) if sdb::is_missing_error(&e) => return Ok(out),
        Err(e) => return Err(e),
    };
    for r in rows {
        if !r.get("列").truthy() {
            continue;
        }
        let kind = if r.get("型").truthy() { r.get("型").py_str() } else { "text".into() };
        let name = r.get("列").py_str();
        match out.iter_mut().find(|x| x.0 == name) {
            Some(x) => x.1 = kind,
            None => out.push((name, kind)),
        }
    }
    Ok(out)
}

fn fit_locked(table: &str) -> bool {
    has(&DATA["fit_locked"], table)
}

fn fit_rows_locked(table: &str) -> bool {
    fit_locked(table) || DATA["fit_only"].get(table).is_some()
}

fn fit_table_why(table: &str) -> &'static str {
    s(if fit_locked(table) { &DATA["fit_page_why"] } else { &DATA["fit_only_why"][table] })
}

fn column_locked(table: &str, name: &str, adding: bool) -> bool {
    if has(&DATA["fit_computed"][table], name) {
        return true;
    }
    if let Some(only) = DATA["fit_only"].get(table) {
        return !has(only, name);
    }
    !adding && has(&DATA["fit_locked_on_edit"][table], name)
}

fn view_only_why(table: &str, material: Option<&Path>) -> String {
    if fit_locked(table) {
        return s(&DATA["fit_page_why"]).into();
    }
    if managed(table) || brought_tables(material).contains(table) {
        return String::new();
    }
    DATA["view_only"].get(table).map_or(s(&DATA["view_only_default"]), s).into()
}

// ------------------------------------------------------------------ 列の形(master_columns)
#[derive(Debug, Clone, Default)]
struct Column {
    name: String,
    kind: String,
    required: bool,
    stamp: bool,
    note: String,
    blank_text: bool,
    blank_value: Option<Value>,
    locked: bool,
    locked_edit: bool,
}

impl Column {
    fn to_json(&self) -> J {
        json!({"name": self.name, "kind": self.kind, "required": self.required, "note": self.note, "locked": self.locked, "locked_edit": self.locked_edit})
    }
}

pub fn kind_label(kind: &str) -> &'static str {
    s(&DATA["kind_label"][kind])
}

fn kind_of(declared: &str) -> &'static str {
    let up = declared.to_uppercase();
    if up.contains("INT") {
        "int"
    } else if ["REAL", "FLOA", "DOUB"].iter().any(|k| up.contains(k)) {
        "real"
    } else {
        "text"
    }
}

/// 手元のスキーマの既定値(PRAGMA の字面)を値に
fn default_value(declared: &Value) -> Option<Value> {
    if *declared == Value::Null {
        return None;
    }
    let t = declared.py_str();
    let t = strip(&t);
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return Some(text(t[1..t.len() - 1].replace("''", "'")));
    }
    let n = py_float(t)?;
    Some(if n.fract() == 0.0 { Value::Int(n as i64) } else { Value::Float(n) })
}

/// 型の書いていない列の型を、入っている値から決める
fn kind_by_values(path: &Path, table: &str, column: &str) -> &'static str {
    let c = q(column);
    let Ok(rows) = sdb::read_query(path, &format!("SELECT typeof({c}) AS t, COUNT(*) AS n FROM {} WHERE {c} IS NOT NULL GROUP BY 1", q(table)), &[]) else {
        return "text";
    };
    let seen: BTreeSet<String> = rows.iter().map(|r| r.get("t").py_str()).collect();
    if seen.is_empty() || !seen.iter().all(|t| t == "integer" || t == "real") {
        "text"
    } else if seen.contains("real") {
        "real"
    } else {
        "int"
    }
}

/// 「表を持ってくる」で足した表の列。取り込み元の表の定義から
fn brought_columns(path: &Path, table: &str) -> Vec<Column> {
    let rows = match sdb::read_query(path, &format!("PRAGMA table_info({})", q(table)), &[]) {
        Ok(r) => r,
        Err(e) => {
            log::warn("packaging_tool.master_admin.columns", &format!("{table} の列を引けません: {e}"));
            return Vec::new();
        }
    };
    rows.iter()
        .map(|r| {
            let (name, declared) = (r.get("name").py_str(), r.get("type").text_or_empty());
            let auto = r.get("pk").truthy() && declared.to_uppercase().contains("INT");
            let stamp = has(&DATA["stamp"], &name);
            Column {
                kind: if declared.is_empty() { kind_by_values(path, table, &name) } else { kind_of(&declared) }.into(),
                required: r.get("notnull").truthy() && *r.get("dflt_value") == Value::Null && !auto && !stamp,
                note: if auto { "空欄なら番号が自動で入ります" } else if stamp { "空欄なら今の日時が入ります" } else { "" }.into(),
                name,
                stamp,
                ..Default::default()
            }
        })
        .collect()
}

fn local_info(conn: &Connection, table: &str) -> Vec<Row> {
    select(conn, &format!("PRAGMA table_info({})", q(table)), &[], &utf8).unwrap_or_default()
}

fn column_note(table: &str, name: &str) -> String {
    DATA["column_note"].as_array().unwrap().iter().find(|n| n[0] == table && n[1] == name).map_or("", |n| s(&n[2])).replace("{取引先の例}", &CUSTOMER)
}

/// その表で直せる列。`present` は取り込み元にある列
fn columns(conn: &Connection, table: &str, present: &[String], path: Option<&Path>) -> Vec<Column> {
    let Some(spec) = imports::data()["tables"].get(table) else {
        return match path {
            Some(p) if brought_tables(path).contains(table) => brought_columns(p, table),
            _ => Vec::new(),
        };
    };
    let info = local_info(conn, table);
    let mut out: Vec<Column> = Vec::new();
    for c in spec.as_array().unwrap() {
        let (local, source) = (s(&c[0]), s(&c[1]));
        let Some(row) = info.iter().find(|r| r.get("name").py_str() == local) else { continue };
        if !present.iter().any(|p| p == source) {
            continue;
        }
        let stamp = has(&DATA["stamp"], local);
        let blank_text = has(&DATA["blank_text"][table], local);
        let dflt = row.get("dflt_value");
        let locked = column_locked(table, local, true);
        let locked_edit = column_locked(table, local, false);
        let note = if locked && DATA["fit_computed"].get(table).is_some() {
            s(&DATA["fit_computed_note"]).into()
        } else if locked || locked_edit {
            s(&DATA["fit_column_note"]).into()
        } else if stamp {
            "空欄なら今の日時が入ります".into()
        } else {
            column_note(table, local)
        };
        out.push(Column {
            name: local.into(),
            kind: kind_of(&row.get("type").py_str()).into(),
            required: row.get("notnull").truthy() && *dflt == Value::Null && !stamp && !blank_text && !locked,
            stamp,
            note,
            blank_text,
            blank_value: (has(&DATA["empty_text"], table) && !stamp).then(|| default_value(dflt)).flatten(),
            locked,
            locked_edit,
        });
    }
    // マスタ管理で足した列。取り込みは読まないが、足した人が直すために足した列なので直せる
    for (name, kind) in path.map(|p| added_columns(p, table)).unwrap_or_default() {
        if out.iter().any(|c| c.name == name) || !present.contains(&name) {
            continue;
        }
        let kind = if DATA["kind_label"].get(&kind).is_some() { kind } else { "text".into() };
        out.push(Column { name, kind, note: "マスタ管理で足した列(計算・帳票には使われません)".into(), ..Default::default() });
    }
    out
}

fn expected_columns(table: &str) -> Vec<&'static str> {
    imports::data()["tables"][table].as_array().into_iter().flatten().map(|c| s(&c[1])).collect()
}

/// 表はあるのに、列名が想定と1つも合わない理由。それ以外は空
fn column_mismatch_why(table: &str, present: &[String]) -> String {
    let expected = expected_columns(table);
    if expected.is_empty() || expected.iter().any(|e| present.iter().any(|p| p == e)) {
        return String::new();
    }
    format!("{table} は取り込み元にありますが、列名が想定と違うため1つも打ち込めません。このツールが読む列名は {} です。取り込み元の実際の列名({})と見比べて、列名を合わせてください。",
            expected.join(" / "), if present.is_empty() { "(列が無い)".into() } else { present.join(", ") })
}

// ------------------------------------------------------------------ 表を作る・作り直す・消す・列を足す(master_schema)
fn can_create(table: &str) -> bool {
    has(&DATA["creatable"], table)
}

fn create_why(table: &str) -> &'static str {
    s(&DATA["create_why"][table])
}

/// 取り込み元へ作る文。列の定義は手元のスキーマから
fn ddl_for(conn: &Connection, table: &str) -> Result<String, String> {
    let rows = local_info(conn, table);
    if rows.is_empty() {
        return Err(format!("手元のスキーマに {table} がありません"));
    }
    let parts: Vec<String> = rows
        .iter()
        .map(|r| {
            let mut piece = vec![q(&r.get("name").py_str()), r.get("type").py_str()];
            let dflt = r.get("dflt_value");
            if r.get("pk").truthy() {
                piece.push("PRIMARY KEY".into());
            }
            if r.get("notnull").truthy() && *dflt == Value::Null {
                piece.push("NOT NULL".into());
            }
            if *dflt != Value::Null {
                piece.push(format!("DEFAULT {}", dflt.py_str()));
            }
            piece.join(" ")
        })
        .collect();
    Ok(format!("CREATE TABLE {} ({})", q(table), parts.join(", ")))
}

/// 作ったばかりの表に初期値を入れる(初期値を持つ表だけ)
fn seed_source(src: &SourceConnection, table: &str) -> sdb::Source<usize> {
    let Some(seed) = local_db::DATA["seeds"].as_array().unwrap().iter().find(|x| x["table"] == table) else { return Ok(0) };
    let rows = seed["rows"].as_array().unwrap();
    for row in rows {
        let cells = row.as_array().unwrap();
        let cols: Vec<String> = cells.iter().map(|c| q(s(&c[0]))).collect();
        let args: Vec<Value> = cells.iter().map(|c| local_db::value_of(&c[1])).collect();
        src.execute(&format!("INSERT INTO {} ({}) VALUES ({})", q(table), cols.join(", "), vec!["?"; args.len()].join(", ")), &args)?;
    }
    Ok(rows.len())
}

pub fn create_table(conn: &Connection, table: &str, at: &Places) -> Done<String> {
    allowed(at)?;
    if !can_create(table) {
        return no(format!("{table}は、このツールが作る表ではありません。取り込み元にあるはずのものなので、ファイルの置き場所を確かめてください。"), NOT_CREATABLE);
    }
    let path = at.path.as_deref().ok_or_else(|| at.missing())?;
    let ddl = ddl_for(conn, table).map_err(|e| Refused(e, NOT_CREATABLE))?;
    let work = || -> sdb::Source<Option<usize>> {
        let src = SourceConnection::open(path)?;
        if src.table_names()?.iter().any(|t| t == table) {
            return Ok(None);
        }
        src.execute(&ddl, &[])?;
        seed_source(&src, table).map(Some)
    };
    let Some(seeded) = work().map_err(|e| write_failed(table, e))? else {
        return no(format!("{table}はもう取り込み元にあります。一覧を出し直してください。"), ALREADY);
    };
    log::info(SCHEMA, &format!("取り込み元に表を作りました: {table} ({}, 初期値{seeded}件)", path.display()));
    let seeds = if seeded > 0 { format!("(基準表の初期値{seeded}件を入れてあります)") } else { String::new() };
    Ok(format!("{table}を取り込み元に作りました{seeds}"))
}

/// 条件の表の空の ID を、いちばん大きい番号の続きで埋める。埋めた行数
fn fill_missing_ids(src: &SourceConnection, table: &str) -> sdb::Source<usize> {
    let t = q(table);
    let info = src.query(&format!("PRAGMA table_info({t})"), &[])?;
    let plain = info.iter().find(|r| r.get("name").text_or_empty().to_uppercase() == "ID")
        .is_some_and(|r| !(r.get("pk").truthy() && r.get("type").text_or_empty().to_uppercase().contains("INT")));
    if !plain {
        return Ok(0);
    }
    let empty = src.query(&format!("SELECT rowid AS r FROM {t} WHERE ID IS NULL OR TRIM(CAST(ID AS TEXT)) = '' ORDER BY rowid"), &[])?;
    if empty.is_empty() {
        return Ok(0);
    }
    let top = src.query(&format!("SELECT COALESCE(MAX(CAST(ID AS INTEGER)), 0) AS n FROM {t} WHERE ID IS NOT NULL AND TRIM(CAST(ID AS TEXT)) <> ''"), &[])?;
    let mut number = match top.first().map(|r| r.get("n")) {
        Some(Value::Int(n)) => *n,
        _ => 0,
    };
    for row in &empty {
        number += 1;
        src.execute(&format!("UPDATE {t} SET ID = ? WHERE rowid = ?"), &[Value::Int(number), row.get("r").clone()])?;
    }
    log::info(SCHEMA, &format!("{table} の空の ID を {}行 埋めました", empty.len()));
    Ok(empty.len())
}

/// あとの版で足した列を、取り込み元の表にも足す
fn add_missing_rule_columns(path: &Path, table: &str) -> Vec<String> {
    let here = [&local_db::DATA["pallet_limit"], &local_db::DATA["kanban"]];
    let Some(spec) = here.into_iter().find(|x| x["table"] == table) else { return Vec::new() };
    let kanban = spec.get("l1").is_some();
    let mut notes = Vec::new();
    let present = || sdb::columns(path, table, false).unwrap_or_default();
    if !kanban {
        let have = present();
        if have.iter().any(|h| *h == s(&spec["old"])) {
            let said = SourceConnection::open(path).and_then(|src| local_db::merge_delivery_columns(src.connection(), &have)).unwrap_or_else(|e| {
                log::warn(SCHEMA, &format!("取り込み元の {table} の納入先の列をまとめられませんでした: {e}"));
                format!("{table} の納入先の列をまとめられませんでした({e})")
            });
            if !said.is_empty() {
                notes.push(format!("梱包資材マスタの {table}: {said}"));
            }
        }
    }
    let have = present();
    let missing: Vec<(&str, &str)> = spec["added"].as_array().unwrap().iter().map(|c| (s(&c[0]), s(&c[1]))).filter(|c| !have.iter().any(|h| h == c.0)).collect();
    if have.is_empty() || missing.is_empty() {
        return notes;
    }
    let work = || -> Result<i64, String> {
        let src = SourceConnection::open(path)?;
        for (column, kind) in &missing {
            src.execute(&format!("ALTER TABLE {} ADD COLUMN {} {kind}", q(table), q(column)), &[])?;
        }
        if kanban { local_db::upgrade_kanban_rows(src.connection()) } else { Ok(0) }
    };
    let names: Vec<&str> = missing.iter().map(|c| c.0).collect();
    match work() {
        Err(e) => {
            log::warn(SCHEMA, &format!("取り込み元の {table} に列を足せませんでした: {e}"));
            notes.push(format!("{table} に列を足せませんでした({e})"));
        }
        Ok(upgraded) => {
            log::info(SCHEMA, &format!("取り込み元の {table} に列を足しました: {}", names.join(", ")));
            notes.push(format!("梱包資材マスタの {table} に列を足しました({}。空 = 見ない)", names.join("・")));
            if upgraded > 0 {
                notes.push(format!("梱包資材マスタの {table} に現場で了承した対応を足しました({upgraded}行)"));
            }
        }
    }
    notes
}

/// 取り込み元に発火条件の表が無ければ、初期値入りで作る。言うことの一覧
pub fn ensure_rule_tables(conn: &Connection, path: &Path) -> Vec<String> {
    let present = sdb::list_tables(path, false).unwrap_or_default();
    let mut notes = Vec::new();
    if present.is_empty() {
        return notes;                                 // 読めない・空のファイル。取り込み側が言う
    }
    for table in strings(&DATA["auto_create"]) {
        if present.iter().any(|t| t == table) {
            notes.extend(add_missing_rule_columns(path, table));
            let filled = SourceConnection::open(path).and_then(|src| fill_missing_ids(&src, table)).unwrap_or_else(|e| {
                log::warn(SCHEMA, &format!("取り込み元の {table} の ID を埋められませんでした: {e}"));
                0
            });
            if filled > 0 {
                notes.push(format!("梱包資材マスタの {table} の空の ID を {filled}行 埋めました"));
            }
            continue;
        }
        let work = || -> Result<Option<usize>, String> {
            let ddl = ddl_for(conn, table)?;
            let src = SourceConnection::open(path)?;
            if src.table_names()?.iter().any(|t| t == table) {
                return Ok(None);
            }
            src.execute(&ddl, &[])?;
            seed_source(&src, table).map(Some)
        };
        match work() {
            Err(e) => {
                log::warn(SCHEMA, &format!("取り込み元に {table} を作れませんでした: {e}"));
                notes.push(format!("{table} を取り込み元に作れませんでした({e})。手元の初期値で動きます"));
            }
            Ok(None) => {}
            Ok(Some(seeded)) => {
                log::info(SCHEMA, &format!("取り込み元に {table} を作りました(初期値{seeded}件): {}", path.display()));
                notes.push(format!("梱包資材マスタに {table} が無かったので作りました(初期値{seeded}件)"));
            }
        }
    }
    notes
}

/// 列名が想定と違う表を、**中身を捨てずに**(別の名前で残して)作り直す
pub fn rebuild_table(conn: &Connection, table: &str, at: &Places) -> Done<String> {
    allowed(at)?;
    if !can_create(table) {
        return no(format!("{table}は、このツールが作り直す表ではありません。"), NOT_CREATABLE);
    }
    let path = at.path.as_deref().ok_or_else(|| at.missing())?;
    let present = sdb::columns(path, table, false).unwrap_or_default();
    if present.is_empty() {
        return no(format!("{table}は取り込み元にまだありません。「取り込み元へ作る」を使ってください。"), NOT_CREATABLE);
    }
    if column_mismatch_why(table, &present).is_empty() {
        return no(format!("{table}は列名が一部一致しているため、作り直しの対象ではありません。一致していない列だけ、取り込み元で直してください。"), NOT_CREATABLE);
    }
    let ddl = ddl_for(conn, table).map_err(|e| Refused(e, NOT_CREATABLE))?;
    let digits: String = at.now.chars().filter(char::is_ascii_digit).collect();
    let old = format!("{table}_旧_{digits}");
    let work = || -> sdb::Source<Option<Refused>> {
        let src = SourceConnection::open(path)?;
        let tables = src.table_names()?;
        if !tables.iter().any(|t| t == table) {
            return Ok(Some(Refused(format!("{table}はもうありません。一覧を出し直してください。"), NO_ROW)));
        }
        if tables.contains(&old) {
            return Ok(Some(Refused("退避先の表名が衝突しました。もう一度押してください。".into(), ALREADY)));
        }
        src.execute(&format!("ALTER TABLE {} RENAME TO {}", q(table), q(&old)), &[])?;
        src.execute(&ddl, &[])?;
        Ok(None)
    };
    if let Some(refused) = work().map_err(|e| write_failed(table, e))? {
        return Err(refused);
    }
    log::info(SCHEMA, &format!("取り込み元で作り直しました: {table} -> 退避 {old}、新規作成 ({})", path.display()));
    Ok(format!("{table}を正しい列名で作り直しました。元の表は {old} という名前で残しています(中身が要らないと分かれば、あとで消してください)"))
}

fn drop_why(table: &str, path: Option<&Path>) -> String {
    if table.is_empty() {
        "表を選んでください。".into()
    } else if has(&DATA["tool_tables"], table) {
        "このツールが使っている表なので消せません。".into()
    } else if !path.is_some_and(|p| sdb::list_tables(p, false).unwrap_or_default().iter().any(|t| t == table)) {
        format!("{table} は取り込み元にありません。")
    } else {
        String::new()
    }
}

fn drop_note(table: &str, path: &Path) -> &'static str {
    if brought_tables(Some(path)).contains(table) {
        "「表を持ってくる」で足した表です。"
    } else {
        "このツールでは使っていない表ですが、VBA などほかの道具が使っているかもしれません。"
    }
}

/// 取り込み元から表を消す。**戻せない。** 消す前に控えを取る
pub fn drop_table(table: &str, confirm: &str, at: &Places) -> Done<String> {
    allowed(at)?;
    if !at.admin {
        return no("表を消すには管理者認証が要ります。「パスワード」の面で認証してください。", NOT_ALLOWED);
    }
    let why = drop_why(table, at.path.as_deref());
    if !why.is_empty() {
        return no(why, NOT_EDITABLE);
    }
    if strip(confirm) != table {
        return no(format!("確かめのため、表の名前「{table}」をそのまま入れてください。"), BAD_VALUE);
    }
    let path = at.path.as_deref().ok_or_else(|| at.missing())?;
    let name = sdb::file_name(path);
    let digits: String = at.now.chars().filter(char::is_ascii_digit).collect();
    let (day, time) = digits.split_at_checked(8).unwrap_or((&digits, ""));
    let backup = at.backup.join(format!("{}_表を持ってくる前_{day}_{time}{}", sdb::stem_of(&name), sdb::py_suffix(&name)));
    if let Err(e) = std::fs::create_dir_all(&at.backup).and_then(|_| sdb::copy_file(path, &backup)) {
        return no(format!("消す前の控えを取れませんでした({e})。何も消していません。"), WRITE_FAILED);
    }
    SourceConnection::open(path)
        .and_then(|src| {
            src.transaction(|tx| {
                tx.execute(&format!("DROP TABLE {}", q(table)), &[])?;
                // 足した表・足した列の記録からも外す(同じ名前で持ってきたとき、前の表の列が残らないように)
                for registry in strings(&DATA["registries"]) {
                    if !tx.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", &[text(registry)])?.is_empty() {
                        tx.execute(&format!("DELETE FROM {} WHERE 表 = ?", q(registry)), &[text(table)])?;
                    }
                }
                Ok(())
            })
        })
        .map_err(|e| write_failed(table, e))?;
    let (path, backup) = (path.display(), backup.display());
    log::info(SCHEMA, &format!("取り込み元から表を消しました: {table} ({path}) 控え: {backup}"));
    Diag { path: at.diag.clone(), ..Default::default() }.write(&format!("■ 表を消した: {table}({path}) 消す前の控え: {backup}"));
    Ok(format!("{table} を梱包資材マスタから消しました。消す前の控え: {backup}"))
}

fn add_column_why(table: &str, at: &Places) -> String {
    if table.is_empty() {
        return "表を選んでください。".into();
    }
    let path = at.path.as_deref();
    if !managed(table) && !brought_tables(path).contains(table) {
        return format!("マスタ管理で直す表にだけ列を足せます。{}", view_only_why(table, at.material.as_deref()));
    }
    let Some(path) = path else { return format!("{}が見つかりません。", at.label) };
    if sdb::columns(path, table, false).unwrap_or_default().is_empty() {
        return format!("{table} は取り込み元にまだありません。");
    }
    String::new()
}

fn add_column_note(table: &str) -> &'static str {
    if imports::data()["tables"].get(table).is_some() {
        "足した列はマスタ管理で見る・直すだけです。選定や配置の計算・帳票には使われません(使うにはプログラムを直します)。列は消せません。"
    } else {
        "足した列は、ほかの列と同じようにマスタ管理で直せます。「表を持ってくる」で Access の最新に入れ替えると、この列は残りますが値は空になります(入れ替える前に確かめます)。列は消せません。"
    }
}

const COLUMN_NAME_LIMIT: usize = 40;

fn name_why(name: &str, have: &[String]) -> String {
    if name.is_empty() {
        return "列の名前を入れてください。".into();
    }
    if name.chars().count() > COLUMN_NAME_LIMIT {
        return format!("列の名前は{COLUMN_NAME_LIMIT}文字までにしてください。");
    }
    let bad: BTreeSet<char> = name.chars().filter(|c| "[]\"`'.".contains(*c) || c.is_ascii_control()).collect();
    if !bad.is_empty() {
        let shown: String = bad.iter().map(|c| if c.is_ascii_control() { "(改行など)".into() } else { c.to_string() }).collect();
        return format!("列の名前に {shown} は使えません。");
    }
    if ["rowid", "oid", "_rowid_"].contains(&name.to_lowercase().as_str()) || name.starts_with("__") {
        return format!("「{name}」はこのツールが内部で使う名前なので使えません。");
    }
    match have.iter().find(|c| c.to_lowercase() == name.to_lowercase()) {
        Some(c) => format!("「{c}」という列がもうあります。"),
        None => String::new(),
    }
}

/// `int(float(raw))`。読めない・大きさが無いときは None。入らない大きさは小数のまま(`fits` で止める)
fn whole(raw: &str) -> Option<Value> {
    let n = py_float(raw).filter(|n| n.is_finite())?.trunc();
    Some(if (-9.223372036854775808e18..9.223372036854775808e18).contains(&n) { Value::Int(n as i64) } else { Value::Float(n) })
}

fn fits(kind: &str, v: &Value) -> sdb::Source<()> {
    if kind == "int" && matches!(v, Value::Float(_)) { Err(TOO_BIG.into()) } else { Ok(()) }
}

/// 取り込み元の表に列を1つ足す。列・最初の値・記録を**1回で確定**する
pub fn add_column(table: &str, name: &J, kind: &J, initial: &J, at: &Places) -> Done<String> {
    allowed(at)?;
    let why = add_column_why(table, at);
    if !why.is_empty() {
        return no(why, NOT_EDITABLE);
    }
    let path = at.path.as_deref().ok_or_else(|| at.missing())?;
    let name = val(name).text_or_empty();
    let name = strip(&name);
    let kind = Some(val(kind).text_or_empty()).filter(|k| !k.is_empty()).unwrap_or_else(|| "text".into());
    let sql_type = match kind.as_str() {
        "text" => "TEXT",
        "int" => "INTEGER",
        "real" => "REAL",
        _ => return no("列の型は 文字 / 整数 / 小数 から選んでください。", BAD_VALUE),
    };
    let why = name_why(name, &sdb::columns(path, table, false).unwrap_or_default());
    if !why.is_empty() {
        return no(why, BAD_VALUE);
    }
    let raw = if initial.is_null() { String::new() } else { val(initial).py_str() };
    let raw = strip(&raw);
    let value = if raw.is_empty() {
        None
    } else {
        let got = match kind.as_str() {
            "int" => whole(raw),
            "real" => py_float(raw).map(Value::Float),
            _ => Some(text(raw)),
        };
        if got.is_none() {
            return no(format!("最初の値は{}で入れてください。", kind_label(&kind)), BAD_VALUE);
        }
        got
    };
    let registry = q(s(&DATA["added"]));
    let filled = SourceConnection::open(path)
        .and_then(|src| {
            src.transaction(|tx| {
                let have: Vec<String> = tx.query(&format!("PRAGMA table_info({})", q(table)), &[])?.iter().map(|r| r.get("name").py_str()).collect();
                let why = name_why(name, &have);
                if !why.is_empty() {
                    return Ok(Err(Refused(why, ALREADY)));       // 確かめたあとに、ほかの端末が足した
                }
                tx.execute(&format!("ALTER TABLE {} ADD COLUMN {} {sql_type}", q(table), q(name)), &[])?;
                let filled = match &value {
                    Some(v) => fits(&kind, v).and_then(|_| tx.execute(&format!("UPDATE {} SET {} = ?", q(table), q(name)), std::slice::from_ref(v)))?,
                    None => 0,
                };
                tx.execute(&format!("CREATE TABLE IF NOT EXISTS {registry} (表 TEXT, 列 TEXT, 型 TEXT, 足した端末 TEXT, 足した日時 TEXT, PRIMARY KEY (表, 列))"), &[])?;
                tx.execute(&format!("INSERT OR REPLACE INTO {registry} (表, 列, 型, 足した端末, 足した日時) VALUES (?, ?, ?, ?, ?)"),
                           &[text(table), text(name), text(&kind), text(&at.pc), text(&at.now)])?;
                Ok(Ok(filled))
            })
        })
        .map_err(|e| write_failed(table, e))??;
    let shown = value.as_ref().map_or("None".into(), |v| if let Value::Text(t) = v { py_repr_str(t) } else { v.py_str() });
    log::info(SCHEMA, &format!("取り込み元の表に列を足しました: {table}.{name} ({kind}) 最初の値={shown} {filled}行 ({})", path.display()));
    let more = if value.is_some() { format!("。いまある {filled}行 に {raw} を入れました") } else { String::new() };
    Ok(format!("{table} に列「{name}」({})を足しました{more}", kind_label(&kind)))
}

// ------------------------------------------------------------------ 行を直す・足す・消す(master_admin)
fn allowed(at: &Places) -> Done<()> {
    match &at.refused {
        Some(why) => no(why.clone(), NOT_ALLOWED),
        None => Ok(()),
    }
}

/// 書く前に通す関門。**権限 → 表 → 届くか → 表が本当にあるか**
pub fn ready<'a>(table: &str, at: &'a Places) -> Done<(&'a Path, Vec<String>)> {
    allowed(at)?;
    if fit_locked(table) {
        return no(s(&DATA["fit_page_why"]), NOT_EDITABLE);
    }
    let path = at.path.as_deref();
    if !managed(table) && !brought_tables(path).contains(table) {
        if path.is_some_and(|p| sdb::columns(p, table, false).unwrap_or_default().is_empty()) {
            return no(format!("{table}はもう梱包資材マスタにありません(ほかで消されました)。一覧を出し直してください。"), NO_ROW);
        }
        let why = view_only_why(table, at.material.as_deref());
        return no(if why.is_empty() { "直せない表です。".into() } else { why }, NOT_EDITABLE);
    }
    let path = path.ok_or_else(|| at.missing())?;
    let present = sdb::columns(path, table, false).unwrap_or_default();
    if present.is_empty() {
        return no(if can_create(table) { format!("{table}はまだ取り込み元にありません。先に「取り込み元に作る」で表を作ってください。") }
                  else { format!("{table}は取り込み元にありません。") }, NOT_CREATABLE);
    }
    if !column_mismatch_why(table, &present).is_empty() {
        return no(format!("{table}は列名が想定と違うため、1つも打ち込めません。「列名を直して作り直す」で表を作り直してください。"), NOT_CREATABLE);
    }
    Ok((path, present))
}

/// 列の名前・書く値・列の型
type Cells = Vec<(String, Value, String)>;

/// 画面から来た値を、取り込み元へ入れられる形にする。`filling` は新しい行
fn clean(conn: &Connection, table: &str, values: &Map<String, J>, filling: bool, present: &[String], path: &Path, now: &str) -> Done<Cells> {
    let mut out = Cells::new();
    for c in columns(conn, table, present, Some(path)) {
        let given = values.get(&c.name);
        if given.is_none() && !filling {
            continue;
        }
        let raw = given.map_or(String::new(), |v| val(v).py_str());
        let raw = strip(&raw);
        let wrong = || Refused(format!("「{}」は{}で入れてください。", c.name, kind_label(&c.kind)), BAD_VALUE);
        let value = if raw.is_empty() {
            if c.stamp {
                text(now)
            } else if c.required {
                return no(format!("「{}」は空にできません。", c.name), BAD_VALUE);
            } else if c.blank_text {
                text("")
            } else {
                c.blank_value.clone().unwrap_or(Value::Null)
            }
        } else {
            match c.kind.as_str() {
                "int" => whole(raw).ok_or_else(wrong)?,
                "real" => Value::Float(py_float(raw).ok_or_else(wrong)?),
                _ => text(raw),
            }
        };
        out.push((c.name, value, c.kind));
    }
    Ok(out)
}

fn same_value(now: &Value, was: &Value) -> bool {
    let number = |v: &Value| match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    };
    match (now, was) {
        (Value::Null, _) | (_, Value::Null) => now == was,
        _ => match (number(now), number(was)) {
            (Some(a), Some(b)) => a == b,
            _ => now.py_str() == was.py_str(),
        },
    }
}

fn row_at(key: &J) -> [Value; 1] {
    [val(key)]
}

/// マスタ管理では触らせない列を除く。**いまの値と同じなら黙って除き**、違えば断る
fn drop_locked(path: &Path, table: &str, key: &J, clean: Cells) -> Done<Cells> {
    let locked: Vec<String> = clean.iter().filter(|c| column_locked(table, &c.0, false)).map(|c| c.0.clone()).collect();
    if locked.is_empty() {
        return Ok(clean);
    }
    let now = sdb::read_query(path, &format!("SELECT * FROM {} WHERE rowid = ?", q(table)), &row_at(key)).unwrap_or_default().into_iter().next().unwrap_or_default();
    let changed: Vec<&str> = clean.iter().filter(|c| locked.contains(&c.0) && !same_value(now.get(&c.0), &c.1)).map(|c| c.0.as_str()).collect();
    if !changed.is_empty() {
        let why = Some(fit_table_why(table)).filter(|w| !w.is_empty()).unwrap_or_else(|| s(&DATA["fit_page_why"]));
        return no(format!("{} はマスタ管理では直せません。{why}", changed.join("・")), NOT_EDITABLE);
    }
    Ok(clean.into_iter().filter(|c| !locked.contains(&c.0)).collect())
}

/// その行がまだ画面で見ていたとおりなら書く。書いた行数(0 = 変わっていた)。確かめと書き込みは1回で確定する
fn write_row(path: &Path, table: &str, key: &J, seen: Option<&Map<String, J>>, cells: &Cells, sql: &str, args: &[Value]) -> sdb::Source<i64> {
    SourceConnection::open(path)?.transaction(|tx| {
        let rows = tx.query(&format!("SELECT * FROM {} WHERE rowid = ?", q(table)), &row_at(key))?;
        let Some(now) = rows.first() else { return Ok(0) };
        let moved = seen.into_iter().flatten().any(|(k, was)| now.0.iter().any(|c| &c.0 == k) && !same_value(now.get(k), &val(was)));
        if moved {
            return Ok(0);
        }
        cells.iter().try_for_each(|c| fits(&c.2, &c.1))?;
        tx.execute(sql, args)
    })
}

fn sorted_names(clean: &Cells) -> String {
    let mut names: Vec<&str> = clean.iter().map(|c| c.0.as_str()).collect();
    names.sort_unstable();
    names_text(&names)
}

pub fn save_row(conn: &Connection, table: &str, key: &J, values: &Map<String, J>, seen: Option<&Map<String, J>>, at: &Places) -> Done<String> {
    let (path, present) = ready(table, at)?;
    let clean = drop_locked(path, table, key, clean(conn, table, values, false, &present, path, &at.now)?)?;
    if clean.is_empty() {
        return no("変える値がありません。", BAD_VALUE);
    }
    let sets: Vec<String> = clean.iter().map(|c| format!("{} = ?", q(&c.0))).collect();
    let args: Vec<Value> = clean.iter().map(|c| c.1.clone()).chain(row_at(key)).collect();
    let n = write_row(path, table, key, seen, &clean, &format!("UPDATE {} SET {} WHERE rowid = ?", q(table), sets.join(", ")), &args).map_err(|e| write_failed(table, e))?;
    if n == 0 {
        return no(s(&DATA["stale_row"]), NO_ROW);
    }
    log::info(NAME, &format!("マスタを直しました: {table} rowid={} {}", val(key).py_str(), sorted_names(&clean)));
    Ok(format!("{table}の1行を直しました"))
}

pub fn add_row(conn: &Connection, table: &str, values: &Map<String, J>, at: &Places) -> Done<String> {
    let (path, present) = ready(table, at)?;
    if fit_rows_locked(table) {
        return no(fit_table_why(table), NOT_EDITABLE);
    }
    // 計算し直す列(適合の4列)は足すときも入れない
    let values: Map<String, J> = values.iter().filter(|(k, _)| !column_locked(table, k, true)).map(|(k, v)| (k.clone(), v.clone())).collect();
    let clean = clean(conn, table, &values, true, &present, path, &at.now)?;
    if clean.is_empty() {
        return no("入れる値がありません。", BAD_VALUE);
    }
    let pairs: Vec<(&str, Value)> = clean.iter().map(|c| (c.0.as_str(), c.1.clone())).collect();
    SourceConnection::open(path)
        .and_then(|src| {
            clean.iter().try_for_each(|c| fits(&c.2, &c.1))?;
            src.insert(table, &pairs)?;
            // 条件の表は ID を空にしない(自動で番号が入らない作りの表でも)
            if has(&DATA["empty_text"], table) { fill_missing_ids(&src, table) } else { Ok(0) }
        })
        .map_err(|e| write_failed(table, e))?;
    log::info(NAME, &format!("マスタに足しました: {table} {}", sorted_names(&clean)));
    Ok(format!("{table}に1行足しました"))
}

/// 消すと0行になる表なら、断る理由。**数えられないのを「残る」にしない**
fn last_row_why(path: &Path, table: &str) -> String {
    let why = s(&DATA["keep_last_row"][table]);
    if why.is_empty() {
        return String::new();
    }
    match sdb::read_query(path, &format!("SELECT COUNT(*) AS n FROM {}", q(table)), &[]) {
        Err(e) => format!("何行あるか確かめられないので消しません({e})"),
        Ok(rows) => if matches!(rows.first().map(|r| r.get("n")), Some(Value::Int(n)) if *n <= 1) { why.into() } else { String::new() },
    }
}

pub fn delete_row(table: &str, key: &J, seen: Option<&Map<String, J>>, at: &Places) -> Done<String> {
    let (path, _) = ready(table, at)?;
    if fit_rows_locked(table) {
        return no(fit_table_why(table), NOT_EDITABLE);
    }
    let why = last_row_why(path, table);
    if !why.is_empty() {
        return no(why, BAD_VALUE);
    }
    let n = write_row(path, table, key, seen, &Cells::new(), &format!("DELETE FROM {} WHERE rowid = ?", q(table)), &row_at(key)).map_err(|e| write_failed(table, e))?;
    if n == 0 {
        return no(s(&DATA["stale_row"]), NO_ROW);
    }
    log::info(NAME, &format!("マスタから消しました: {table} rowid={}", val(key).py_str()));
    Ok(format!("{table}の1行を消しました"))
}

// ------------------------------------------------------------------ 発注コードの重複(pallet_dupes)
const DUP_KINDS: [&str; 4] = ["寸法が違う", "単位が違う", "記号・備考だけ違う", "全く同じ"];
const DUP_COLUMNS: [&str; 8] = ["管理番号", "幅", "丈", "単位", "記号", "備考", "コード", "位置"];

pub struct DupGroup {
    pub code: String,
    pub kind: usize,
    pub rows: Vec<Row>,
}

fn trimmed(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { strip(&v.py_str()).into() }
}

fn same_size(v: &Value) -> String {
    let t = trimmed(v);
    match py_float(&t) {
        None => t,
        Some(n) if n.is_finite() && n.fract() == 0.0 => format!("{:.0}", if n == 0.0 { 0.0 } else { n }),
        Some(n) => repr(n),
    }
}

fn dup_kind(rows: &[Row]) -> usize {
    let differ = |f: &dyn Fn(&Row) -> (String, String)| rows.iter().map(f).collect::<HashSet<_>>().len() > 1;
    if differ(&|r| (same_size(r.get("幅")), same_size(r.get("丈")))) {
        0
    } else if differ(&|r| (trimmed(r.get("単位")), String::new())) {
        1
    } else if differ(&|r| (trimmed(r.get("記号")), trimmed(r.get("備考")))) {
        2
    } else {
        3
    }
}

/// 重複している発注コードの組。危ない種類から、同じ種類はコードの順。在庫の行(位置のある行)は数えない
pub fn find_dupes(rows: Vec<Row>) -> Vec<DupGroup> {
    let mut order: Vec<String> = Vec::new();
    let mut by: HashMap<String, Vec<Row>> = HashMap::new();
    for row in rows {
        let code = trimmed(row.get("コード"));
        if code.is_empty() || code == "---" || !trimmed(row.get("位置")).is_empty() {
            continue;
        }
        by.entry(code.clone()).or_insert_with(|| {
            order.push(code);
            Vec::new()
        }).push(row);
    }
    let mut out: Vec<DupGroup> = order.into_iter().filter_map(|code| {
        let rows = by.remove(&code)?;
        (rows.len() > 1).then(|| DupGroup { kind: dup_kind(&rows), code, rows })
    }).collect();
    out.sort_by(|a, b| (a.kind, &a.code).cmp(&(b.kind, &b.code)));
    out
}

impl DupGroup {
    /// 「コード(幅×丈 単位 / …)」
    pub fn describe(&self) -> String {
        let unit = |r: &Row| Some(trimmed(r.get("単位"))).filter(|u| !u.is_empty()).unwrap_or_else(|| "(単位なし)".into());
        let all: Vec<String> = self.rows.iter().map(|r| format!("{}×{} {}", same_size(r.get("幅")), same_size(r.get("丈")), unit(r))).collect();
        format!("{}({})", self.code, all.join(" / "))
    }
}
/// 手元の写しで、重複している発注コード
pub fn local_dupes(conn: &Connection) -> Vec<DupGroup> {
    let names: Vec<String> = select(conn, "PRAGMA table_info(PalletMaster)", &[], &utf8).unwrap_or_default().iter().map(|r| r.get("name").py_str()).collect();
    if !names.iter().any(|n| n == "コード") {
        return Vec::new();
    }
    find_dupes(select(conn, &format!("SELECT {} FROM PalletMaster", dup_select(&names)), &[], &utf8).unwrap_or_default())
}
fn dup_select(names: &[String]) -> String {
    DUP_COLUMNS.iter().map(|c| if names.iter().any(|n| n == c) { q(c) } else { format!("NULL AS {}", q(c)) }).collect::<Vec<_>>().join(", ")
}

pub fn dup_summary(groups: &[DupGroup]) -> String {
    if groups.is_empty() {
        return String::new();
    }
    let detail: Vec<String> = DUP_KINDS.iter().enumerate().map(|(i, k)| (k, groups.iter().filter(|g| g.kind == i).count())).filter(|x| x.1 > 0).map(|(k, n)| format!("{k} {n}")).collect();
    format!("{}種({}行)。{}", groups.len(), groups.iter().map(|g| g.rows.len()).sum::<usize>(), detail.join("・"))
}

fn dupes_of(path: &Path, names: &[String]) -> Vec<DupGroup> {
    if !names.iter().any(|n| n == "コード") {
        return Vec::new();
    }
    find_dupes(sdb::read_query(path, &format!("SELECT rowid AS \"_rid\", {} FROM {}", dup_select(names), q(PALLETS)), &[]).unwrap_or_default())
}

/// 取り込み元で、重複している発注コード
pub fn shared_dupes(path: &Path) -> Vec<DupGroup> {
    dupes_of(path, &sdb::columns(path, PALLETS, false).unwrap_or_default())
}

// ------------------------------------------------------------------ 中身を見る(master_browse)
fn tables(path: Option<&Path>, threshold: Option<&Path>) -> Vec<J> {
    let Some(path) = path else { return Vec::new() };
    let mut counts: Vec<(String, i64)> = sdb::table_counts(path);
    if counts.is_empty() {
        return Vec::new();
    }
    if let Some(t) = threshold.filter(|t| *t != path) {
        for (name, n) in sdb::table_counts(t) {
            if !has(&imports::data()["threshold"], &name) {
                continue;
            }
            match counts.iter_mut().find(|c| c.0 == name) {
                Some(c) => c.1 = n,
                None => counts.push((name, n)),
            }
        }
    }
    let info = |table: &str, mark: &str, note: &str, rows: i64, editable: bool, why: &str, missing: bool, group: &str| {
        json!({"table": table, "label": table, "mark": mark, "note": note, "rows": rows, "editable": editable, "why": why, "missing": missing, "group": group})
    };
    let mut out = Vec::new();
    for m in DATA["managed"].as_array().unwrap() {
        let (table, mark, note, group) = (s(&m[0]), s(&m[1]), s(&m[2]), s(&m[3]));
        match counts.iter().find(|c| c.0 == table) {
            Some(c) => out.push(info(table, mark, note, c.1, !fit_locked(table), fit_table_why(table), false, group)),
            None if can_create(table) => out.push(info(table, mark, note, 0, !fit_locked(table), create_why(table), true, group)),
            None => {}
        }
    }
    counts.retain(|c| !managed(&c.0));
    counts.sort();
    let brought = brought_tables(Some(path));
    for (name, n) in counts.iter().filter(|c| brought.contains(&c.0)) {
        out.push(info(name, "足", "Access から持ってきた表", *n, true, "", false, ""));
    }
    for (name, n) in counts.iter().filter(|c| !brought.contains(&c.0) && !has(&DATA["registries"], &c.0)) {
        // (呼ぶ側の梱包資材マスタが `path`。「持ってきた表」は上で出した)
        out.push(info(name, "他", "", *n, false, DATA["view_only"].get(name).map_or(s(&DATA["view_only_default"]), s), false, ""));
    }
    out
}

/// 一覧に出す列の並び。条件の表だけ、取り込みの定義の順にそろえる
fn display_order(table: &str, names: &[String]) -> Vec<String> {
    if !has(&DATA["empty_text"], table) {
        return names.to_vec();
    }
    let ordered: Vec<String> = expected_columns(table).into_iter().filter(|n| names.iter().any(|x| x == n)).map(String::from).collect();
    let rest = names.iter().filter(|n| !ordered.contains(n));
    let (head, tail): (Vec<&String>, Vec<&String>) = rest.partition(|n| n.to_uppercase() == "ID");
    head.into_iter().cloned().chain(ordered.iter().cloned()).chain(tail.into_iter().cloned()).collect()
}

/// 見出しクリックの並び。**数字は数の大きさで**(Access から変換した表は数字が文字で入っている)
fn order_by(names: &[String], sort: &str, down: bool) -> Option<String> {
    if sort.is_empty() || !names.iter().any(|n| n == sort) {
        return None;
    }
    let dir = if down { "DESC" } else { "ASC" };
    let col = q(sort);
    let t = format!("TRIM(CAST({col} AS TEXT))");
    let unsigned = format!("LTRIM({t}, '+-')");
    let number = format!("(typeof({col}) IN ('integer', 'real') OR ({unsigned} GLOB '[0-9]*' AND {unsigned} NOT GLOB '*[^0-9.]*' AND LENGTH({t}) - LENGTH(REPLACE({t}, '.', '')) <= 1 AND LENGTH({t}) - LENGTH({unsigned}) <= 1))");
    Some(format!("ORDER BY ({col} IS NULL OR {t} = '') ASC, {number} DESC, CASE WHEN {number} THEN CAST({t} AS REAL) END {dir}, {col} {dir}, rowid ASC"))
}

pub struct Look<'a> {
    pub query: &'a str,
    pub sort: &'a str,
    pub sort_dir: &'a str,
    pub dupes: bool,
}

/// 1つの表の中身。答えは Python の `Page` の欄のまま
fn page(path: Option<&Path>, table: &str, look: &Look<'_>, missing_why: &str, material: Option<&Path>) -> Map<String, J> {
    let brought = brought_tables(path).contains(table);
    let why = if brought { String::new() } else { Some(view_only_why(table, material)).filter(|w| !w.is_empty()).unwrap_or_else(|| fit_table_why(table).into()) };
    let editable = (managed(table) || brought) && !fit_locked(table);
    let J::Object(mut v) = json!({"table": table, "label": table, "editable": editable, "why": why, "can_add_row": !fit_rows_locked(table)}) else { unreachable!() };
    let Some(path) = path else {
        v.insert("error".into(), json!(missing_why));
        return v;
    };
    let names = sdb::columns(path, table, false).unwrap_or_default();
    if names.is_empty() {
        if can_create(table) {
            v.insert("missing".into(), json!(true));
            v.insert("why".into(), json!(create_why(table)));
        } else {
            v.insert("error".into(), json!(format!("{table} は取り込み元にありません。")));
        }
        return v;
    }
    v.insert("columns".into(), json!(display_order(table, &names)));
    if drop_why(table, Some(path)).is_empty() {
        v.insert("droppable".into(), json!(true));
        v.insert("drop_note".into(), json!(drop_note(table, path)));
    }
    if editable {
        v.insert("can_add_column".into(), json!(true));
        v.insert("add_column_note".into(), json!(add_column_note(table)));
    }
    let word = strip(look.query);
    let (mut cond, mut args) = (String::new(), Vec::new());
    if !word.is_empty() {
        cond = format!(" WHERE ({})", names.iter().map(|n| format!("CAST({} AS TEXT) LIKE ?", q(n))).collect::<Vec<_>>().join(" OR "));
        args = vec![text(format!("%{word}%")); names.len()];
    }
    let down = look.sort_dir == "desc";
    let sorted = order_by(&names, look.sort, down);
    v.insert("sort".into(), json!(if sorted.is_some() { look.sort } else { "" }));
    v.insert("sort_dir".into(), json!(if down { "desc" } else { "asc" }));
    let mut order = sorted.clone().unwrap_or_else(|| "ORDER BY rowid ASC".into());
    if table == s(&DATA["dupes_table"]) {
        // 発注コードの重複を知らせる(同じコードが2つの品物を指すと、倉庫がどちらを用意するか決められない)
        let groups = dupes_of(path, &names);
        v.insert("dupes_available".into(), json!(!groups.is_empty()));
        v.insert("dupes_groups".into(), json!(groups.len()));
        v.insert("dupes_text".into(), json!(dup_summary(&groups)));
        if look.dupes && !groups.is_empty() {
            v.insert("dupes_on".into(), json!(true));
            let ids: Vec<Value> = groups.iter().flat_map(|g| &g.rows).map(|r| r.get("_rid").clone()).collect();
            let inside = format!("rowid IN ({})", vec!["?"; ids.len()].join(", "));
            cond = if cond.is_empty() { format!(" WHERE {inside}") } else { format!("{cond} AND {inside}") };
            args.extend(ids);
            if sorted.is_none() {
                order = format!("ORDER BY TRIM(CAST({} AS TEXT)), rowid ASC", q("コード"));
            }
        }
    }
    let limit = DATA["row_limit"].as_i64().unwrap_or(200);
    let read = || -> sdb::Source<(i64, Vec<Row>)> {
        let count = sdb::read_query(path, &format!("SELECT COUNT(*) AS n FROM {}{cond}", q(table)), &args)?;
        let total = match count.first().map(|r| r.get("n")) {
            Some(Value::Int(n)) => *n,
            _ => 0,
        };
        let args: Vec<Value> = args.iter().cloned().chain([Value::Int(limit)]).collect();
        Ok((total, sdb::read_query(path, &format!("SELECT rowid AS {}, * FROM {}{cond} {order} LIMIT ?", q(s(&DATA["row_key"])), q(table)), &args)?))
    };
    match read() {
        Err(e) => {
            v.insert("error".into(), json!(e));
        }
        Ok((total, rows)) => {
            v.insert("total".into(), json!(total));
            let hidden = total - rows.len() as i64;
            if hidden > 0 {
                v.insert("note".into(), json!(format!("{total}件のうち {}件を出しています(ほか {hidden}件)。絞り込むと目当ての行が出ます。見出しを押すと、出ていない行も含めた全件で並び替えます。", rows.len())));
            }
            v.insert("rows".into(), J::Array(rows.iter().map(|r| J::Object(r.as_dict().iter().map(|(k, x)| (k.clone(), j(x))).collect())).collect()));
        }
    }
    v
}

/// 面を開いたとき・直したあとに返す、まるごとの中身(直せるかどうかは Python が足す)
pub fn browse(conn: &Connection, wanted: &str, look: &Look<'_>, material: Option<&Path>, threshold: Option<&Path>, dir: &Path, names: &Names) -> J {
    let missing_why = || material_db_missing_why(dir, names);
    let list = tables(material, threshold);
    let table = list.iter().map(|t| s(&t["table"])).find(|t| *t == wanted && !wanted.is_empty()).or_else(|| list.first().map(|t| s(&t["table"]))).unwrap_or("").to_string();
    let shown = |p: Option<&Path>| p.map_or(String::new(), |p| p.to_string_lossy().into_owned());
    let source_why = if material.is_none() { missing_why() } else { String::new() };
    if table.is_empty() {
        return json!({"tables": list, "table": "", "source": shown(material), "source_note": "", "source_why": source_why, "columns": [],
                      "page": page(None, "", look, &missing_why(), material)});
    }
    // 表ごとに取り込み元が違う(パレット適合閾値の7表は別のファイル)
    let path = if has(&imports::data()["threshold"], &table) { threshold.or(material) } else { material };
    let mut view = page(path, &table, look, &missing_why(), material);
    let cols: Vec<String> = strings(view.get("columns").unwrap_or(&J::Null)).into_iter().map(String::from).collect();
    let fields = columns(conn, &table, &cols, path);
    if fields.is_empty() && view.get("missing").is_none() && view.get("error").is_none() && view["editable"] == true {
        // 表はあるのに1つも打ち込めない ── たいてい列名が想定と違う。作り直せることを画面に伝える
        let why = column_mismatch_why(&table, &cols);
        if !why.is_empty() {
            view.insert("why".into(), json!(why));
            view.insert("rebuildable".into(), json!(true));
        }
    }
    let note = path.map_or(String::new(), |p| where_written(Some(p), names) + "。手元の写しではなく元のファイルを直すので、他の端末にも効きます。");
    json!({"tables": list, "table": table, "source": shown(path), "source_note": note, "source_why": source_why,
           "columns": fields.iter().map(Column::to_json).collect::<Vec<_>>(), "page": view})
}

// ------------------------------------------------------------------ 頼みを受ける
pub fn ask(conn: &Connection, what: &str, b: &J) -> Option<Result<J, String>> {
    if !what.starts_with("master_") {
        return None;
    }
    let t = |k: &str| s(&b[k]).to_string();
    let path = |k: &str| Some(s(&b[k])).filter(|p| !p.is_empty()).map(PathBuf::from);
    let table = t("table");
    if what == "master_rules" {
        return Some(Ok(json!({"notes": path("path").map(|p| ensure_rule_tables(conn, &p)).unwrap_or_default()})));
    }
    if what == "master_browse" {
        let names = Names { material: t("material_name"), kanban: t("kanban_name"), threshold: t("threshold_name") };
        let (query, sort, sort_dir) = (t("query"), t("sort"), t("sort_dir"));
        let look = Look { query: &query, sort: &sort, sort_dir: &sort_dir, dupes: b["dupes"] == true };
        return Some(Ok(browse(conn, &table, &look, path("material").as_deref(), path("threshold").as_deref(), Path::new(&t("dir")), &names)));
    }
    let now = Some(t("now")).filter(|n| !n.is_empty()).unwrap_or_else(crate::sqlite_toolkit::now_db_string);
    let at = Places { path: path("path"), label: t("label"), dir: t("dir"), material: path("material"), refused: b["refused"].as_str().map(String::from), admin: b["admin"] == true,
                      pc: t("pc"), backup: PathBuf::from(t("backup")), diag: path("diag"), now };
    let empty = Map::new();
    let values = b["values"].as_object().unwrap_or(&empty);
    let seen = b["seen"].as_object();
    let key = &b["key"];
    let got = match what {
        "master_save" => save_row(conn, &table, key, values, seen, &at),
        "master_add" => add_row(conn, &table, values, &at),
        "master_delete" => delete_row(&table, key, seen, &at),
        "master_create" => create_table(conn, &table, &at),
        "master_rebuild" => rebuild_table(conn, &table, &at),
        "master_drop" => drop_table(&table, s(&b["confirm"]), &at),
        "master_column" => add_column(&table, &b["name"], &b["kind"], &b["initial"], &at),
        _ => return None,
    };
    Some(match got {
        Ok(message) => Ok(json!({"ok": true, "message": message, "reason": ""})),
        Err(Refused(why, INTERNAL)) => Err(why),
        Err(Refused(message, reason)) => Ok(json!({"ok": false, "message": message, "reason": reason})),
    })
}
