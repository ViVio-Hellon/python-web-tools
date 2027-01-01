//! ロット一覧の絞り込み(元: `packaging_tool/lot_query.py`・`lot_browse_session.py`・`presenters/lot_list.py`)
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use crate::log;
use crate::pyjson::{py_repr, py_str_plain};
use crate::pynum::{py_float, strip, Value};
use crate::settings::UserSettings;
use crate::sqlite_toolkit::{fetch_all, fetch_one, Retry, Row};

const NAME: &str = "packaging_tool.lot_browse_session";
pub const BAD_INPUT: &str = "bad_input";
pub const NOT_LISTED: &str = "not_listed";
const FILLED: &str = "あり";
const BLANK: &str = "なし";
const CONTAINS: &str = "含む";
const OPS_TEXT: [&str; 3] = ["=", "≠", CONTAINS];
const OPS_NUMBER: [&str; 6] = ["=", "≠", "≥", "≤", ">", "<"];
const HIKI_EXISTS: &str = "(EXISTS (SELECT 1 FROM 仕掛引当 h WHERE h.\"ロット番号\" = 仕掛ロット.\"ロット番号\"))";
const HIKI_COUNT: &str = "(SELECT NULLIF(COUNT(*), 0) FROM 仕掛引当 h WHERE h.\"ロット番号\" = 仕掛ロット.\"ロット番号\")";
/// 同じロット番号が2行あっても、初めの1行だけ
const ONE_ROW: &str = "\"管理番号\" = (SELECT MIN(s.\"管理番号\") FROM 仕掛ロット s WHERE s.\"ロット番号\" = 仕掛ロット.\"ロット番号\")";
pub const PAGE_SIZES: [i64; 4] = [50, 100, 200, 500];
const SUGGEST_PER_COLUMN: i64 = 5;
const SUGGEST_TOTAL: usize = 12;
const LOT_DIGITS: usize = 7;
const SAVED_KEY: &str = "lot_filters";
const SAVED_MAX: usize = 20;
const NAME_MAX: usize = 24;

pub struct Column {
    pub key: &'static str,
    pub label: &'static str,
    /// 数の列なら小数の桁。文字の列は None
    digits: Option<usize>,
    /// 計算で出す列の式(空なら表の列)
    expr: &'static str,
    choices: &'static [&'static str],
    suggest: bool,
}
const fn col(key: &'static str, label: &'static str, digits: Option<usize>) -> Column {
    Column { key, label, digits, expr: "", choices: &[], suggest: true }
}
pub const COLUMNS: [Column; 21] = [
    col("lot_no", "ロット番号", None), Column { expr: HIKI_EXISTS, choices: &["0", "1"], ..col("hiki", "引当有無", Some(0)) }, Column { expr: HIKI_COUNT, suggest: false, ..col("hiki_count", "引当数", Some(0)) },
    col("yoto_code", "用途コード", None), col("yoto_name", "用途名", None), col("zaishitsu", "製造材質", None), col("choshitsu", "製造調質", None),
    col("thickness", "製造板厚", Some(3)), col("width", "製造板幅", Some(1)), col("length", "製造板丈", Some(1)),
    col("order_thickness", "オーダー板厚", Some(3)), col("order_width", "オーダー板幅", Some(1)), col("order_length", "オーダー板丈", Some(1)),
    col("course_plan", "設計_設備コース", None), col("course_actual", "実績_設備コース", None), col("final_equipment", "BOX最終実績_設備名", None),
    col("final_thickness", "BOX最終実績_板厚", Some(3)), col("final_width", "BOX最終実績_板幅", Some(1)), col("final_length", "BOX最終実績_板丈", Some(1)), col("final_count", "BOX最終実績_枚本数", Some(0)),
    col("grade_surface", "品質グレード_表面処理", None),
];
impl Column {
    fn sql(&self) -> String {
        if self.expr.is_empty() { format!("\"{}\"", self.label) } else { self.expr.into() }
    }
    fn number(&self) -> bool {
        self.digits.is_some()
    }
    fn ops(&self) -> &'static [&'static str] {
        if self.number() { &OPS_NUMBER } else { &OPS_TEXT }
    }
    fn show(&self, v: &Value) -> String {
        let text = v.text_or_empty();
        let text = if matches!(v, Value::Int(_) | Value::Float(_)) { v.py_str() } else { text };
        let Some(digits) = self.digits.filter(|_| !text.is_empty()) else { return text };
        let Some(n) = py_float(&text) else { return text };
        if digits == 0 {
            return format!("{:.0}", n.trunc()).replace("-0", "0");
        }
        let s = format!("{n:.digits$}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        if s.is_empty() { "0".into() } else { s.into() }
    }
}
fn by_key(key: &str) -> Option<&'static Column> {
    COLUMNS.iter().find(|c| c.key == key)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cond {
    col: &'static str,
    op: &'static str,
    value: String,
}
impl Cond {
    fn column(&self) -> &'static Column {
        by_key(self.col).unwrap_or(&COLUMNS[0])
    }
    fn label(&self) -> String {
        let s = format!("{} {} {}", self.column().label, self.op, self.value);
        s.trim_end_matches(crate::pynum::is_space).into()
    }
    fn to_json(&self) -> J {
        json!({"column": self.col, "op": self.op, "value": self.value, "label": self.label()})
    }
}

/// 結果。断りなら (理由, 文)
pub type Said = Result<String, (&'static str, String)>;
fn bad<T>(m: impl Into<String>) -> Result<T, (&'static str, String)> {
    Err((BAD_INPUT, m.into()))
}
fn unknown<T>(m: impl Into<String>) -> Result<T, (&'static str, String)> {
    Err((NOT_LISTED, m.into()))
}

fn make(column: &str, op: &str, value: &str) -> Result<Cond, (&'static str, String)> {
    let Some(c) = by_key(column) else { return unknown(format!("「{column}」は一覧にない列です。")) };
    if let Some(op) = [FILLED, BLANK].into_iter().find(|o| *o == op && !c.number()) {
        return Ok(Cond { col: c.key, op, value: String::new() });
    }
    let Some(op) = c.ops().iter().find(|o| **o == op) else { return unknown(format!("{} に「{op}」は使えません。使えるのは {} です。", c.label, c.ops().join(" / "))) };
    let text = strip(value);
    if text.is_empty() {
        return bad(format!("{} の値を入れてください。", c.label));
    }
    if c.number() && py_float(text).is_none() {
        return bad(format!("{} には数値を入れてください。", c.label));
    }
    Ok(Cond { col: c.key, op, value: text.into() })
}

/// すぐ絞るボタン(名前・組・条件・文字)
const QUICK: [(&str, &str, (&str, &str, &str), &str); 4] = [
    ("plate", "shape", ("length", ">", "0"), "板"), ("coil", "shape", ("length", "=", "0"), "コイル"),
    ("done", "final", ("final_equipment", FILLED, ""), "実績あり"), ("notdone", "final", ("final_equipment", BLANK, ""), "実績なし"),
];
fn quick(c: (&'static str, &'static str, &'static str)) -> Cond {
    Cond { col: c.0, op: c.1, value: c.2.into() }
}

fn filter(conds: &[Cond], text: &str) -> (String, Vec<Value>) {
    let (mut all, mut args) = (vec![ONE_ROW.to_string()], vec![]);
    for c in conds {
        let (column, sql) = (c.column(), c.column().sql());
        match c.op {
            CONTAINS => {
                all.push(format!("{sql} LIKE ?"));
                args.push(format!("%{}%", c.value).as_str().into());
            }
            FILLED | BLANK => all.push(format!("TRIM(COALESCE(CAST({sql} AS TEXT), '')) {} ''", if c.op == FILLED { "<>" } else { "=" })),
            op => {
                let op = match op { "≠" => "<>", "≥" => ">=", "≤" => "<=", o => o };
                all.push(format!("{sql} {op} ?"));
                args.push(if column.number() { Value::Float(py_float(&c.value).unwrap_or(0.0)) } else { c.value.as_str().into() });
            }
        }
    }
    let text = strip(text);
    if !text.is_empty() {
        let any: Vec<String> = COLUMNS.iter().map(|c| format!("CAST({} AS TEXT) LIKE ?", c.sql())).collect();
        all.push(format!("({})", any.join(" OR ")));
        args.extend(COLUMNS.iter().map(|_| Value::from(format!("%{text}%").as_str())));
    }
    if !text.to_uppercase().contains("TST") {
        all.push("\"ロット番号\" NOT GLOB 'TST[0-9][0-9][0-9][0-9]'".into());
    }
    (format!(" WHERE {}", all.join(" AND ")), args)
}

fn cap_digits(text: &str) -> String {
    if text.len() > LOT_DIGITS && text.bytes().all(|b| b.is_ascii_alphanumeric()) { text[..LOT_DIGITS].into() } else { text.into() }
}

/// 一覧の、いまの絞り込みと並び
#[derive(Debug, Clone)]
pub struct Browse {
    conds: Vec<Cond>,
    text: String,
    sort: &'static str,
    down: bool,
    page: i64,
}
impl Default for Browse {
    fn default() -> Self {
        Browse { conds: vec![], text: String::new(), sort: "lot_no", down: false, page: 200 }
    }
}
impl Browse {
    pub fn add(&mut self, column: &str, op: &str, value: &str) -> Said {
        let c = make(column, op, value)?;
        if self.conds.contains(&c) {
            return Ok(format!("{} は既に入っています", c.label()));
        }
        log::info(NAME, &format!("条件を追加: {}", c.label()));
        let said = format!("{} で絞りました", c.label());
        self.conds.push(c);
        Ok(said)
    }
    pub fn toggle_quick(&mut self, name: &str) -> Said {
        let Some((_, group, c, text)) = QUICK.iter().find(|q| q.0 == name) else { return unknown(format!("「{name}」というボタンはありません。")) };
        let c = quick(*c);
        if let Some(i) = self.conds.iter().position(|x| *x == c) {
            self.conds.remove(i);
            log::info(NAME, &format!("すぐ絞る: {text} を外した"));
            return Ok(format!("{} を外しました", c.label()));
        }
        self.conds.retain(|x| !QUICK.iter().any(|q| q.1 == *group && quick(q.2) == *x));
        log::info(NAME, &format!("すぐ絞る: {text}"));
        let said = format!("{} で絞りました", c.label());
        self.conds.push(c);
        Ok(said)
    }
    pub fn remove(&mut self, index: i64) -> Said {
        match usize::try_from(index) {
            Ok(i) if i < self.conds.len() => Ok(format!("{} を外しました", self.conds.remove(i).label())),
            _ => bad("その条件はもうありません。表示を取り直してください。"),
        }
    }
    pub fn clear(&mut self) -> Said {
        self.conds.clear();
        self.text.clear();
        Ok("条件をすべて外しました".into())
    }
    pub fn set_text(&mut self, text: &str) -> Said {
        let half: String = text.chars().map(|c| match c as u32 {
            n @ 0xFF01..=0xFF5E => char::from_u32(n - 0xFEE0).unwrap_or(c),
            0x3000 => ' ',
            _ => c,
        }).collect();
        self.text = cap_digits(strip(&half));
        Ok(String::new())
    }
    pub fn set_sort(&mut self, column: &str) -> Said {
        let Some(c) = by_key(column) else { return unknown(format!("「{column}」は一覧にない列です。")) };
        self.down = c.key == self.sort && !self.down;
        self.sort = c.key;
        Ok(String::new())
    }
    pub fn set_page(&mut self, size: Option<i64>) -> Said {
        let Some(n) = size else { return bad("表示件数には数値を指定してください。") };
        if !PAGE_SIZES.contains(&n) {
            return unknown(format!("表示件数は {} から選んでください。", PAGE_SIZES.map(|n| n.to_string()).join(" / ")));
        }
        self.page = n;
        Ok(format!("表示件数: {n}"))
    }

    // -------------------------------------------------------------- よく使う条件
    pub fn save(&self, s: &UserSettings, name: &str) -> Said {
        let name = strip(name);
        if name.is_empty() {
            return bad("名前を入れてください。");
        }
        if name.chars().count() > NAME_MAX {
            return bad(format!("名前は{NAME_MAX}文字までにしてください。"));
        }
        if self.conds.is_empty() {
            return bad("先に条件を1つ以上足してください。");
        }
        let mut all = saved(s);
        if !all.contains_key(name) && all.len() >= SAVED_MAX {
            return bad(format!("よく使う条件は{SAVED_MAX}件までです。要らないものを消してください。"));
        }
        all.insert(name.into(), self.conds.iter().map(|c| json!({"column": c.col, "op": c.op, "value": c.value})).collect());
        s.save(SAVED_KEY, J::Object(all));
        log::info(NAME, &format!("よく使う条件を保存: {name} ({}件)", self.conds.len()));
        Ok(format!("「{name}」を保存しました"))
    }
    pub fn load(&mut self, s: &UserSettings, name: &str) -> Said {
        let all = saved(s);
        let Some(items) = all.get(name).and_then(J::as_array) else { return unknown(format!("「{name}」は登録されていません。")) };
        let mut added = 0;
        for i in items {
            let t = |k: &str| i.get(k).map_or(String::new(), py_str_plain);
            match self.add(&t("column"), &t("op"), &t("value")) {
                Ok(_) => added += 1,
                Err((_, m)) => log::warn(NAME, &format!("保存条件を復元できません: {} ({m})", py_repr(i))),
            }
        }
        if added == 0 {
            return unknown(format!("「{name}」の条件を復元できませんでした。"));
        }
        Ok(format!("「{name}」を足しました"))
    }
    pub fn delete(s: &UserSettings, name: &str) -> Said {
        let mut all = saved(s);
        if all.shift_remove(name).is_none() {
            return unknown(format!("「{name}」は登録されていません。"));
        }
        s.save(SAVED_KEY, J::Object(all));
        Ok(format!("「{name}」を消しました"))
    }

    // -------------------------------------------------------------- 一覧
    fn rows(&self, conn: &Connection) -> Vec<Row> {
        let (w, mut args) = filter(&self.conds, &self.text);
        args.push(self.page.into());
        let more: Vec<String> = COLUMNS.iter().filter(|c| !c.expr.is_empty()).map(|c| format!("{} AS \"{}\"", c.expr, c.label)).collect();
        let sql = format!("SELECT *, {} FROM 仕掛ロット{w} ORDER BY \"{}\" {}, \"ロット番号\" ASC, \"管理番号\" ASC LIMIT ?", more.join(", "), by_key(self.sort).unwrap_or(&COLUMNS[0]).label, if self.down { "DESC" } else { "ASC" });
        fetch_all(conn, &sql, &args, "lot_query.fetch", Retry::default()).unwrap_or_default()
    }
    fn total(&self, conn: &Connection) -> i64 {
        let (w, args) = filter(&self.conds, &self.text);
        match fetch_one(conn, &format!("SELECT COUNT(*) AS c FROM 仕掛ロット{w}"), &args, "lot_query.count", Retry::default()).map(|r| r.get("c").clone()) {
            Some(Value::Int(n)) => n,
            _ => 0,
        }
    }
    /// 画面に出す形
    pub fn view(&self, conn: &Connection, s: &UserSettings, available: bool, current: &str) -> J {
        let mut v = json!({"available": available, "unavailable_message": "", "headers": [], "rows": [], "conditions": [], "quick": [], "text": "", "saved": [], "page_size": self.page, "page_sizes": PAGE_SIZES, "total": 0, "shown": 0,
            "count_note": "", "empty_why": "", "can_save": false, "save_why": "", "search_hint": "", "lot_digits": LOT_DIGITS, "row_hint": ""});
        if !available {
            v["unavailable_message"] = json!("仕掛台帳が未取り込みです。設定画面から取り込んでください。");
            return v;
        }
        v["headers"] = COLUMNS.iter().map(|c| json!({"key": c.key, "label": c.label, "numeric": c.number(), "sorted": match c.key == self.sort { true if self.down => "desc", true => "asc", _ => "" }})).collect();
        let rows = self.rows(conn);
        v["rows"] = rows.iter().map(|r| {
            let no = r.get("ロット番号").py_str();
            json!({"values": COLUMNS.iter().map(|c| c.show(r.get(c.label))).collect::<Vec<_>>(), "current": !current.is_empty() && no == current, "lot_no": no})
        }).collect();
        v["conditions"] = self.conds.iter().map(Cond::to_json).collect();
        v["quick"] = QUICK.iter().map(|(name, group, c, text)| json!({"name": name, "group": group, "text": text, "on": self.conds.contains(&quick(*c)), "title": quick(*c).label()})).collect();
        v["text"] = json!(self.text);
        let mut names: Vec<String> = saved(s).keys().cloned().collect();
        names.sort();
        v["saved"] = json!(names);
        let (total, shown) = (self.total(conn), rows.len() as i64);
        v["total"] = json!(total);
        v["shown"] = json!(shown);
        v["count_note"] = json!(if total != 0 && shown < total { format!("{total} 件中 {shown} 件を表示(表示件数 {})", self.page) } else { format!("{total} 件") });
        if rows.is_empty() {
            v["empty_why"] = json!(match (self.conds.is_empty(), self.text.is_empty()) {
                (false, false) => "条件と検索語の両方に合うロットがありません。検索語を消すか、条件を1つ外してみてください。".into(),
                (false, true) => "この条件に合うロットがありません。条件を1つ外してみてください。".into(),
                (true, false) => format!("「{}」を含むロットがありません。", self.text),
                _ => "仕掛ロットが1件もありません。設定画面から取り込んでください。".into(),
            });
        } else {
            v["row_hint"] = json!("行をダブルクリック(またはEnter)で詳細を開きます。");
        }
        v["can_save"] = json!(!self.conds.is_empty());
        v["save_why"] = json!(if self.conds.is_empty() { "先に条件を1つ以上足してください。" } else { "" });
        v["search_hint"] = json!("打つたびに一覧を絞り込みます(開きはしません)。1件に絞れたら Enter で開きます。用途・材質・寸法でも絞れます。");
        v
    }
}

fn saved(s: &UserSettings) -> Map<String, J> {
    let Some(J::Object(raw)) = s.get(SAVED_KEY) else { return Map::new() };
    raw.into_iter().filter_map(|(k, v)| match v {
        J::Array(a) => Some((k, a.into_iter().filter(J::is_object).collect())),
        _ => None,
    }).collect()
}

/// 覚えた条件の名前と、その中身の言い方(設定の「よく使う条件」)
pub fn saved_labels(s: &UserSettings) -> Vec<(String, Vec<String>)> {
    let mut all: Vec<(String, Vec<String>)> = saved(s).into_iter().map(|(name, items)| {
        let t = |v: &J, k: &str| v.get(k).map_or(String::new(), crate::pyjson::py_str_plain);
        let labels = items.as_array().into_iter().flatten().filter_map(|i| Some(format!("{} {} {}", by_key(i.get("column")?.as_str()?)?.label, t(i, "op"), t(i, "value")))).collect();
        (name, labels)
    }).collect();
    all.sort();
    all
}

/// 検索欄の候補(よく使う条件・列の名前・値)
pub fn suggest(conn: &Connection, text: &str, s: &UserSettings) -> Vec<J> {
    let text = strip(text);
    let mut names: Vec<String> = saved(s).keys().filter(|n| n.contains(text)).cloned().collect();
    names.sort();
    let mut out: Vec<J> = names.iter().map(|n| json!({"kind": "saved", "label": n, "column": "", "op": "", "value": "", "name": n})).collect();
    if text.is_empty() {
        out.truncate(SUGGEST_TOTAL);
        return out;
    }
    let (number, folded) = (py_float(text).is_some(), text.to_lowercase());
    let named = |c: &Column| c.label.to_lowercase().contains(&folded);
    let mut order: Vec<&Column> = COLUMNS.iter().collect();
    order.sort_by_key(|c| match () {
        _ if named(c) => -2,
        _ if !c.suggest => 2,
        _ if !c.choices.is_empty() => if c.choices.contains(&text) { -1 } else { 1 },
        _ => if number && c.number() { 0 } else { 1 },
    });
    let hit = |c: &Column, op: &str, v: &str| json!({"kind": "condition", "label": format!("{} {op} {v}", c.label), "column": c.key, "op": op, "value": v, "name": ""});
    for c in order {
        if out.len() >= SUGGEST_TOTAL {
            break;
        }
        let sql = c.sql();
        if named(c) {
            let by = if c.number() { "CAST(v AS REAL) DESC" } else { "n DESC, v" };
            let q = format!("SELECT {sql} AS v, COUNT(*) AS n FROM 仕掛ロット WHERE {ONE_ROW} AND {sql} IS NOT NULL AND {sql} <> '' GROUP BY v ORDER BY {by} LIMIT ?");
            for r in fetch_all(conn, &q, &[SUGGEST_PER_COLUMN.into()], "lot_query.suggest.named", Retry::default()).unwrap_or_default() {
                let v = c.show(r.get("v"));
                if !v.is_empty() {
                    out.push(hit(c, "=", &v));
                }
            }
        } else if !c.suggest {
        } else if !c.choices.is_empty() {
            if c.choices.contains(&text) {
                out.push(hit(c, "=", text));
            }
        } else if c.number() {
            if number {
                out.extend(["=", "≥", "≤"].map(|op| hit(c, op, text)));
            }
        } else {
            let q = format!("SELECT DISTINCT {sql} AS v FROM 仕掛ロット WHERE {ONE_ROW} AND {sql} LIKE ? AND {sql} <> '' ORDER BY {sql} LIMIT ?");
            for r in fetch_all(conn, &q, &[format!("%{text}%").as_str().into(), SUGGEST_PER_COLUMN.into()], "lot_query.suggest", Retry::default()).unwrap_or_default() {
                out.push(hit(c, "=", &r.get("v").py_str()));
            }
        }
    }
    out.truncate(SUGGEST_TOTAL);
    out
}
