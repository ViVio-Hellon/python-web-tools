//! 外注条件(包装仕様NO の読み替え。元: `packaging_tool/outsource_rules.py`)。

use rusqlite::Connection;
use unicode_normalization::UnicodeNormalization;

use crate::local_db::seed_rows;
use crate::log;
use crate::lots::Lot;
use crate::pynum::{digit, is_space, py_float, Value};
use crate::sqlite_toolkit::{error_text, select, utf8, Row};

const NAME: &str = "packaging_tool.outsource_rules";
const TABLE: &str = "外注条件";
const DETAIL: &str = "外注条件明細";
const EPS: f64 = 1e-6;

/// 全角・半角をそろえ、空白を抜く
pub fn norm(text: &str) -> String {
    text.nfkc().filter(|c| !is_space(*c)).collect()
}

fn like(value: &[char], pattern: &[char]) -> bool {
    match pattern.split_first() {
        None => value.is_empty(),
        Some(('*', rest)) => (0..=value.len()).any(|i| like(&value[i..], rest)),
        Some((p, rest)) => value.split_first().is_some_and(|(v, left)| match p {
            '?' => true,
            '#' => digit(*v).is_some(),
            p => p == v,
        } && like(left, rest)),
    }
}

fn compare(value: &str, op: &str, target: &str) -> bool {
    let op = norm(op).to_uppercase();
    let (text, want) = (norm(value).to_uppercase(), norm(target).to_uppercase());
    let (a, b) = (py_float(&text), py_float(&want));
    match op.as_str() {
        "LIKE" => like(&text.chars().collect::<Vec<_>>(), &want.chars().collect::<Vec<_>>()),
        "含む" => !want.is_empty() && text.contains(&want),
        "含まない" => want.is_empty() || !text.contains(&want),
        "=" | "<>" => {
            let same = match (a, b) {
                (Some(a), Some(b)) => (a - b).abs() < EPS,
                _ => text == want,
            };
            same == (op == "=")
        }
        _ => match (a, b) {
            (Some(a), Some(b)) => match op.as_str() {
                ">=" => a >= b - EPS,
                "<=" => a <= b + EPS,
                ">" => a > b + EPS,
                "<" => a < b - EPS,
                _ => false,
            },
            _ => false,
        },
    }
}

fn lot_value(lot: &Lot, item: &str) -> Option<String> {
    let num = |v: f64| crate::pynum::repr(v);
    Some(match norm(item).as_str() {
        "材質" | "製造材質" => lot.zaishitsu.clone(),
        "調質" | "製造調質" => lot.choshitsu.clone(),
        "用途コード" => lot.yoto_code.clone(),
        "厚" | "製造板厚" => num(lot.made.0),
        "幅" | "製造板幅" => num(lot.made.1),
        "丈" | "製造板丈" => num(lot.made.2),
        "オーダー厚" | "オーダー板厚" => num(lot.order.0),
        "オーダー幅" | "オーダー板幅" => num(lot.order.1),
        "オーダー丈" | "オーダー板丈" => num(lot.order.2),
        "コース" | "設計_設備コース" => lot.design_course.clone(),
        _ => return None,
    })
}

#[derive(Debug, Clone)]
struct Detail {
    number: i64,
    item: String,
    op: String,
    target: String,
}

impl Detail {
    fn known(&self) -> bool {
        lot_value(&Lot::default(), &self.item).is_some() && ["=", "<>", "LIKE", "含む", "含まない", ">=", "<=", ">", "<"].contains(&norm(&self.op).to_uppercase().as_str())
    }
    fn matches(&self, lot: &Lot) -> bool {
        // 0 は Python の `str(text or "")` で空になる
        lot_value(lot, &self.item).is_some_and(|v| self.known() && compare(if v == "0.0" || v == "-0.0" { "" } else { &v }, &self.op, &self.target))
    }
}

#[derive(Debug, Clone)]
pub struct Rule {
    pub name: String,
    pub spec: String,
    groups: Vec<Vec<Vec<Detail>>>,
}

impl Rule {
    fn matches(&self, lot: &Lot) -> bool {
        self.groups.iter().any(|group| group.iter().all(|same| same.iter().any(|d| d.matches(lot))))
    }
}

fn int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(n) => Some(*n),
        Value::Float(f) if f.is_finite() => Some(*f as i64),
        Value::Text(t) => crate::memo_store::int_text(t),
        _ => None,
    }
}

fn build(heads: &[Row], details: &[Row]) -> Vec<Rule> {
    let mut found: Vec<(i64, Detail)> = vec![];
    for row in details {
        let number = if row.get("条件番号").truthy() { int(row.get("条件番号")) } else { Some(0) };
        let (Some(head), Some(number)) = (int(row.get("条件管理番号")), number) else { continue };
        let t = |k: &str| row.get(k).text_or_empty();
        found.push((head, Detail { number, item: t("対象項目"), op: t("判定方法"), target: t("判定値") }));
    }
    let mut rules = vec![];
    for row in heads {
        let Some(key) = int(row.get("管理番号")) else { continue };
        let spec = norm(&row.get("戻り値").text_or_empty()).to_uppercase();
        let mine: Vec<Detail> = found.iter().filter(|(h, _)| *h == key).map(|(_, d)| d.clone()).collect();
        if spec.is_empty() || mine.is_empty() {
            continue;
        }
        for d in mine.iter().filter(|d| !d.known()) {
            log::warn(NAME, &format!("{}({key})の明細「{} {} {}」は読めません(この行は当たりません)", row.get("条件名").py_str(), d.item, d.op, d.target));
        }
        // 条件番号が小さい方へ戻ったら、次の組
        let mut groups: Vec<std::collections::BTreeMap<i64, Vec<Detail>>> = vec![];
        let mut last = None;
        for d in mine {
            if last.is_none_or(|l| d.number < l) {
                groups.push(Default::default());
            }
            last = Some(d.number);
            groups.last_mut().unwrap().entry(d.number).or_default().push(d);
        }
        rules.push(Rule { name: row.get("条件名").text_or_empty(), spec, groups: groups.into_iter().map(|g| g.into_values().collect()).collect() });
    }
    rules
}

pub fn load(conn: &Connection) -> Vec<Rule> {
    let rows = |table: &str, order: &str| select(conn, &format!("SELECT * FROM \"{table}\" WHERE COALESCE(有効, 1) <> 0 ORDER BY {order}"), &[], &utf8);
    match rows(TABLE, "優先順位, 管理番号").and_then(|h| Ok((h, rows(DETAIL, "管理番号")?))) {
        Ok((heads, details)) => build(&heads, &details),
        Err(e) => {
            log::warn(NAME, &format!("{TABLE} を読めません(初期値で判定します): {}", error_text(&e)));
            build(&seed_rows(TABLE), &seed_rows(DETAIL))
        }
    }
}

pub fn find<'a>(rules: &'a [Rule], lot: &Lot) -> Option<&'a Rule> {
    rules.iter().find(|r| r.matches(lot))
}
