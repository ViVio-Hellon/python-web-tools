//! テストロット(特殊モードの確かめ用。この PC だけ。元: `packaging_tool/test_lots.py`)。
//! 共有には書かない。仕掛台帳を取り込み直すと手元の表が入れ替わるので、そのあとに入れ直す
use std::sync::LazyLock;

use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use crate::pynum::{py_float, strip, Value};
use crate::sqlite_toolkit::{error_text, run, select, utf8};
use crate::{log, pyjson};

const NAME: &str = "packaging_tool.test_lots";
const TABLE: &str = "テストロット";
const MAX_LOTS: i64 = 50;
static DATA: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../../../config/test_lots.json")).expect("config/test_lots.json"));

pub fn data() -> &'static J {
    &DATA
}
/// テストロットか(倉庫送信などを断るため)
pub fn is_test_lot(no: &str) -> bool {
    let t = strip(no).to_uppercase();
    t.strip_prefix("TST").is_some_and(|d| d.chars().count() == 4 && d.chars().all(|c| crate::pynum::digit(c).is_some()))
}
fn e(x: rusqlite::Error) -> String {
    error_text(&x)
}
fn ensure(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(&format!("CREATE TABLE IF NOT EXISTS \"{TABLE}\" (ロット番号 TEXT PRIMARY KEY, 名前 TEXT NOT NULL DEFAULT '', 期待 TEXT NOT NULL DEFAULT '', 設定 TEXT NOT NULL DEFAULT '{{}}', 作成日時 TEXT NOT NULL DEFAULT '')")).map_err(e)
}
fn preset(key: &str) -> Option<&'static J> {
    DATA["presets"].as_array()?.iter().find(|p| p["key"] == key)
}
/// 種類の値に、画面で打った値を重ねる
fn values_of(key: &str, typed: &J) -> Result<Map<String, J>, String> {
    let p = preset(key).ok_or("知らない種類です。")?;
    let mut v = DATA["base"].as_object().cloned().unwrap_or_default();
    v.extend(p["values"].as_object().cloned().unwrap_or_default());
    for f in DATA["fields"].as_array().into_iter().flatten() {
        let (k, label) = (f[0].as_str().unwrap_or(""), f[1].as_str().unwrap_or(""));
        let Some(raw) = typed.get(k) else { continue };
        let text = strip(&if raw.is_null() { String::new() } else { pyjson::py_str(raw) }).to_string();
        let one = if DATA["numbers"].as_array().into_iter().flatten().any(|n| n == k) {
            json!(if text.is_empty() { 0.0 } else { py_float(&text).ok_or(format!("{label} は数で入れてください({text})。"))? })
        } else {
            json!(text)
        };
        v.insert(k.into(), one);
    }
    Ok(v)
}
fn erase(conn: &Connection, no: &str) -> Result<(), String> {
    for (t, k, v) in [("仕掛ロット", "ロット番号", no.to_string()), ("仕掛引当", "ロット番号", no.to_string()), ("仕掛受注", "受注番号", format!("{no}-受注"))] {
        run(conn, &format!("DELETE FROM {t} WHERE {k} = ?"), &[v.into()]).map_err(e)?;
    }
    Ok(())
}
fn insert(conn: &Connection, table: &str, cells: Vec<(&str, Value)>) -> Result<(), String> {
    let cols: Vec<&str> = cells.iter().map(|c| c.0).collect();
    let args: Vec<Value> = cells.into_iter().map(|c| c.1).collect();
    run(conn, &format!("INSERT INTO {table} ({}) VALUES ({})", cols.join(", "), vec!["?"; args.len()].join(",")), &args).map(drop).map_err(e)
}
/// 仕掛ロット・仕掛引当・仕掛受注へ入れる
fn write(conn: &Connection, no: &str, v: &Map<String, J>) -> Result<(), String> {
    erase(conn, no)?;
    let g = |k: &str| match v.get(k) {
        Some(J::String(s)) => Value::Text(s.clone()),
        Some(J::Number(n)) => n.as_i64().map(Value::Int).or(n.as_f64().map(Value::Float)).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let t = |s: &str| Value::Text(s.into());
    let course = g("course");
    let boxed = { let c = course.py_str(); crate::lots::BOX_COURSES.iter().any(|b| c.contains(b)) };
    let only = |v: Value| if boxed { v } else { Value::Int(0) };
    let order = format!("{no}-受注");
    insert(conn, "仕掛ロット", vec![("ロット番号", t(no)), ("用途コード", g("yoto")), ("用途名", t("テスト")), ("製造材質", g("material")), ("製造調質", g("temper")), ("製造板厚", g("thickness")), ("製造板幅", g("width")),
        ("製造板丈", g("length")), ("オーダー板厚", g("order_thickness")), ("オーダー板幅", g("width")), ("オーダー板丈", g("length")), ("設計_設備コース", course.clone()), ("実績_設備コース", course),
        ("BOX最終実績_設備名", t(if boxed { "BOX" } else { "" })), ("BOX最終実績_板厚", only(g("thickness"))), ("BOX最終実績_板幅", only(g("width"))), ("BOX最終実績_板丈", only(g("length"))), ("BOX最終実績_枚本数", only(Value::Int(10))),
        ("品質グレード_表面処理", t("S")), ("検査番号", t("TEST0000"))])?;
    let tail: String = no.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    insert(conn, "仕掛引当", vec![("ロット番号", t(no)), ("受注番号", t(&order)), ("引当数量", Value::Int(10)), ("引当調整NO", t("")), ("引当番号", t(&format!("9{tail}000")))])?;
    insert(conn, "仕掛受注", vec![("受注番号", t(&order)), ("納入先名称", t("テスト納入先")), ("包装仕様NO", g("spec")), ("取引先名称", g("customer")), ("送り先名称", t("テスト送り先")), ("納送用コメント", t("テストロット")), ("工場用コメント", t("テストロット")),
        ("VC_表", t("")), ("VC_裏", t("")), ("EX_輸出区分", g("ex")), ("材質_比重", Value::Float(2.7)), ("梱包単位_重量", Value::Float(500.0)), ("梱包単位_枚数", Value::Float(20.0))])
}
fn together(conn: &Connection, work: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    conn.execute_batch("BEGIN").map_err(e)?;
    match work().and_then(|_| conn.execute_batch("COMMIT").map_err(e)) {
        Ok(()) => Ok(()),
        Err(m) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(m)
        }
    }
}

pub fn list(conn: &Connection) -> Result<Vec<J>, String> {
    ensure(conn)?;
    let rows = select(conn, &format!("SELECT ロット番号, 名前, 期待, 設定, 作成日時 FROM \"{TABLE}\" ORDER BY ロット番号"), &[], &utf8).map_err(e)?;
    rows.iter().map(|r| {
        let (t, want) = (|k: &str| r.get(k).text_or_empty(), r.get("期待").text_or_empty());
        let values: J = serde_json::from_str(&t("設定")).map_err(|x| x.to_string())?;
        Ok(json!({"lot_no": t("ロット番号"), "name": t("名前"), "expect": want, "expect_label": DATA["expect_label"].get(&want).cloned().unwrap_or_else(|| json!(want)), "values": values, "created": t("作成日時")}))
    }).collect()
}
/// 作る。作った1件
pub fn create(conn: &Connection, key: &str, typed: &J) -> Result<J, String> {
    ensure(conn)?;
    let values = values_of(key, typed)?;
    let used = list(conn)?;
    if used.len() as i64 >= MAX_LOTS {
        return Err(format!("テストロットは {MAX_LOTS} 件までです。使い終わったものを消してください。"));
    }
    let no = (1..10000).map(|n| format!("TST{n:04}")).find(|no| !used.iter().any(|u| u["lot_no"] == no.as_str())).ok_or("テストロットの番号が尽きました。")?;
    let p = preset(key).ok_or("知らない種類です。")?;
    let text = |k: &str| Value::Text(p[k].as_str().unwrap_or("").into());
    let body = pyjson::dumps(&J::Object(values.clone()));
    together(conn, || {
        let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        insert(conn, &format!("\"{TABLE}\""), vec![("ロット番号", no.as_str().into()), ("名前", text("label")), ("期待", text("expect")), ("設定", Value::Text(body.clone())), ("作成日時", Value::Text(now))])?;
        write(conn, &no, &values)
    })?;
    log::info(NAME, &format!("テストロットを作りました: {no}({}){body}", p["label"].as_str().unwrap_or("")));
    list(conn)?.into_iter().find(|r| r["lot_no"] == no.as_str()).ok_or(format!("テストロット {no} はありません。"))
}
pub fn delete(conn: &Connection, no: &str) -> Result<(), String> {
    ensure(conn)?;
    let no = strip(no).to_uppercase();
    if !is_test_lot(&no) {
        return Err("テストロット(TST から始まる番号)だけ消せます。".into());
    }
    together(conn, || {
        run(conn, &format!("DELETE FROM \"{TABLE}\" WHERE ロット番号 = ?"), &[no.as_str().into()]).map_err(e)?;
        erase(conn, &no)
    })?;
    log::info(NAME, &format!("テストロットを消しました: {no}"));
    Ok(())
}
/// 仕掛台帳を取り込み直したあとに入れ直す
pub fn reapply(conn: &Connection) {
    let work = || -> Result<usize, String> {
        ensure(conn)?;
        let rows = select(conn, &format!("SELECT ロット番号, 設定 FROM \"{TABLE}\""), &[], &utf8).map_err(e)?;
        together(conn, || {
            for r in &rows {
                let mut v = DATA["base"].as_object().cloned().unwrap_or_default();
                let own: J = serde_json::from_str(&r.get("設定").text_or_empty()).map_err(|x| x.to_string())?;
                v.extend(own.as_object().cloned().unwrap_or_default());
                write(conn, &r.get("ロット番号").text_or_empty(), &v)?;
            }
            Ok(())
        })?;
        Ok(rows.len())
    };
    match work() {
        Ok(0) => {}
        Ok(n) => log::info(NAME, &format!("テストロットを {n}件 入れ直しました")),
        Err(m) => log::warn(NAME, &format!("テストロットを入れ直せませんでした: {m}")),
    }
}
