//! 簡易在庫: 探す・受け入れる・払い出す(元: `packaging_tool/pallet_service.py` の在庫の部分)
use rusqlite::Connection;

use crate::pynum::{strip, Value};
use crate::sqlite_toolkit::{error_text, fetch_all, now_db_string, run, sanitize_for_db, select, utf8, Retry, Row};
use crate::stock_reserve::{consume, consumed_note, IN_STOCK};
use crate::log;

const NAME: &str = "packaging_tool.pallet_service";
/// 「±」で探すときの幅(mm)
pub const TOLERANCE: i64 = 50;

fn fetch(conn: &Connection, sql: &str, args: &[Value], caller: &str) -> Vec<Row> {
    fetch_all(conn, sql, args, caller, Retry::default()).unwrap_or_default()
}
/// その寸法の在庫。`near` なら前後 `TOLERANCE` まで
pub fn search(conn: &Connection, width: i64, length: i64, near: bool) -> Vec<Row> {
    let (cond, args) = if near {
        ("ABS(幅 - ?) <= ? AND ABS(丈 - ?) <= ?", vec![width, TOLERANCE, length, TOLERANCE])
    } else {
        ("幅 = ? AND 丈 = ?", vec![width, length])
    };
    fetch(conn, &format!("SELECT * FROM PalletMaster WHERE 位置 <> '' AND {cond} AND {IN_STOCK}"), &args.into_iter().map(Value::Int).collect::<Vec<_>>(), "search_pallets")
}
pub fn at_position(conn: &Connection, position: &str) -> Vec<Row> {
    fetch(conn, &format!("SELECT * FROM PalletMaster WHERE TRIM(位置) = TRIM(?) COLLATE NOCASE AND {IN_STOCK}"), &[position.into()], "pallets_at_position")
}
pub fn positions(conn: &Connection) -> Vec<String> {
    fetch(conn, "SELECT DISTINCT 位置 FROM PalletMaster WHERE 位置 <> '' ORDER BY 位置", &[], "list_positions").iter().map(|r| r.get("位置").py_str()).collect()
}

/// 受け入れ・払い出しの結果
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub stock: Option<Value>,
    /// ほかの端末が先に動かした
    pub conflict: bool,
}
fn refused(message: impl Into<String>) -> Outcome {
    Outcome { message: message.into(), ..Default::default() }
}
fn conflict() -> Outcome {
    Outcome { conflict: true, ..refused("他の端末がこの在庫を同時に更新しました。画面を更新してからやり直してください。") }
}
/// 途中でやめる理由: 断り・DB の誤り・思わぬ中身
enum Stop {
    Said(Outcome),
    Db(rusqlite::Error),
    Broken(String),
}
impl From<rusqlite::Error> for Stop {
    fn from(e: rusqlite::Error) -> Self {
        Stop::Db(e)
    }
}

/// 1件の記録をまとめて書く。断る・誤るなら何も残さない
fn together(conn: &Connection, what: &str, work: impl FnOnce() -> Result<Outcome, Stop>) -> Result<Outcome, String> {
    let all = || {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let got = work()?;
        conn.execute_batch("COMMIT")?;
        Ok(got)
    };
    all().or_else(|stop| {
        if !conn.is_autocommit() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        match stop {
            Stop::Said(o) => Ok(o),
            Stop::Db(e) => {
                let why = error_text(&e);
                log::warn(NAME, &format!("{what}: エラー {why}"));
                Ok(refused(format!("データベース更新に失敗しました。({why})")))
            }
            Stop::Broken(m) => Err(m),
        }
    })
}
fn or(v: &Value, other: &str) -> Value {
    if v.truthy() { v.clone() } else { other.into() }
}
fn place(conn: &Connection, width: i64, length: i64, position: &str) -> Result<Option<Row>, Stop> {
    let mut rows = select(conn, "SELECT * FROM PalletMaster WHERE 幅 = ? AND 丈 = ? AND 位置 = ?", &[width.into(), length.into(), position.into()], &utf8)?;
    if rows.len() > 1 {
        let marks: Vec<String> = rows.iter().map(|r| format!("{}/{}", or(r.get("記号"), "記号なし").py_str(), or(r.get("業界"), "").py_str())).collect();
        return Err(Stop::Said(refused(format!("同じ位置({})に {}×{} の在庫が{}行あります({})。どちらを動かすか決められないので、マスタ管理で1行にまとめてから受入・払出してください。",
            rows[0].get("位置").py_str(), rows[0].get("幅").py_str(), rows[0].get("丈").py_str(), rows.len(), marks.join("・")))));
    }
    Ok(rows.pop())
}
fn plus(v: &Value, n: i64) -> Result<Value, Stop> {
    match v {
        Value::Int(i) => Ok(Value::Int(i + n)),
        Value::Float(f) => Ok(Value::Float(f + n as f64)),
        other => Err(Stop::Broken(format!("在庫数が数ではありません: {}", other.py_str()))),
    }
}
fn history(conn: &Connection, cells: [Value; 10]) -> rusqlite::Result<()> {
    run(conn, "INSERT INTO パレット入出庫履歴 (幅, 丈, 業界, 記号, 位置, 区分, 数量, 在庫数_更新後, 更新日時, 備考) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)", &cells).map(drop)
}

/// 受け入れる物
pub struct Coming<'a> {
    pub width: i64,
    pub length: i64,
    pub qty: i64,
    pub position: &'a str,
    pub symbol: &'a str,
    pub industry: &'a str,
    pub unit: &'a str,
    pub note: &'a str,
}
/// 受け入れを登録する(このあと適合範囲を計算し直すこと)
pub fn receive(conn: &Connection, c: &Coming) -> Result<Outcome, String> {
    if c.qty <= 0 {
        return Ok(refused("台数は1以上を入力してください。"));
    }
    if c.position.is_empty() {
        return Ok(refused("位置を入力してください。"));
    }
    let (note, now) = (Value::Text(sanitize_for_db(c.note)), Value::Text(now_db_string()));
    let industry: Value = if c.industry.is_empty() { "一般" } else { c.industry }.into();
    together(conn, "receive", || {
        let (stock, symbol, industry) = match place(conn, c.width, c.length, c.position)? {
            Some(row) => {
                let stock = plus(row.get("在庫数"), c.qty)?;
                let mut sets = vec![("在庫数", stock.clone()), ("更新日時", now.clone())];
                if !c.unit.is_empty() {
                    sets.push(("単位", c.unit.into()));
                }
                if note.truthy() {
                    sets.push(("備考", note.clone()));
                }
                let names: Vec<String> = sets.iter().map(|s| format!("[{}] = ?", s.0)).collect();
                let mut args: Vec<Value> = sets.into_iter().map(|s| s.1).collect();
                args.extend([row.get("管理番号").clone(), row.get("更新日時").clone()]);
                if run(conn, &format!("UPDATE PalletMaster SET {} WHERE 管理番号 = ? AND 更新日時 = ?", names.join(", ")), &args)? == 0 {
                    return Err(Stop::Said(conflict()));
                }
                (stock, or(row.get("記号"), c.symbol), if row.get("業界").truthy() { row.get("業界").clone() } else { industry.clone() })
            }
            None => {
                run(conn, "INSERT INTO PalletMaster (幅, 丈, 巾適合min, 巾適合max, 丈適合min, 丈適合max, 業界, 記号, 位置, 在庫数, リスト管理, 桁数, 脚数, コード, 単位, 備考, 更新日時) VALUES (?, ?, 0, 0, 0, 0, ?, ?, ?, ?, '', 0, 0, '', ?, ?, ?)",
                    &[c.width.into(), c.length.into(), industry.clone(), c.symbol.into(), c.position.into(), c.qty.into(), c.unit.into(), note.clone(), now.clone()])?;
                (c.qty.into(), c.symbol.into(), industry.clone())
            }
        };
        history(conn, [c.width.into(), c.length.into(), industry, symbol, c.position.into(), "受入".into(), c.qty.into(), stock.clone(), now.clone(), note.clone()])?;
        Ok(Outcome { ok: true, message: format!("受け入れを登録しました(在庫数: {})。", stock.py_str()), stock: Some(stock), conflict: false })
    })
}

/// 払い出しを登録する。引き当ててあった分は持ち出し済みにする
pub fn issue(conn: &Connection, width: i64, length: i64, position: &str, qty: i64, terminal: &str, new_id: &mut dyn FnMut() -> String) -> Result<Outcome, String> {
    if qty <= 0 {
        return Ok(refused("数量は1以上を入力してください。"));
    }
    let now = now_db_string();
    together(conn, "issue", || {
        let Some(row) = place(conn, width, length, position)? else { return Err(Stop::Said(refused("対象レコードが見つかりませんでした。"))) };
        let have = row.get("在庫数");
        let stock = plus(have, -qty)?;
        let left = match &stock { Value::Int(i) => *i as f64, Value::Float(f) => *f, _ => 0.0 };
        if left < 0.0 {
            return Err(Stop::Said(refused(format!("在庫数を超える数量は払い出せません。(在庫数: {}, 要求数: {qty})", have.py_str()))));
        }
        let at = [row.get("管理番号").clone(), row.get("更新日時").clone()];
        let changed = if left == 0.0 && strip(&row.get("リスト管理").text_or_empty()) != "要" {
            run(conn, "DELETE FROM PalletMaster WHERE 管理番号 = ? AND 更新日時 = ?", &at)?
        } else {
            let [id, was] = at;
            run(conn, "UPDATE PalletMaster SET 在庫数 = ?, 更新日時 = ? WHERE 管理番号 = ? AND 更新日時 = ?", &[stock.clone(), now.as_str().into(), id, was])?
        };
        if changed == 0 {
            return Err(Stop::Said(conflict()));
        }
        history(conn, [width.into(), length.into(), row.get("業界").clone(), row.get("記号").clone(), position.into(), "払出".into(), qty.into(), stock.clone(), now.as_str().into(), "".into()])?;
        let taken = consume(conn, &width.into(), &length.into(), position, qty, terminal, &now, new_id)?;
        Ok(Outcome { ok: true, message: format!("払い出しを登録しました(在庫数: {})。{}", stock.py_str(), consumed_note(&taken)), stock: Some(stock), conflict: false })
    })
}
