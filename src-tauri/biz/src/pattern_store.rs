//! 実績(配置の控え)を手元に保存・読み込みする(元: `packaging_tool/pattern_store.py`)。共有へ渡すのは `patterns.rs`。
use std::collections::HashMap;

use rusqlite::{params_from_iter, Connection};

use crate::boards::Protec;
use crate::log;
use crate::patterns::{pt_long, DELETED, DETAIL_TABLES, HEADER};
use crate::pynum::{strip, Value};
use crate::source_db::quote_identifier as q;
use crate::sqlite_toolkit::{error_text, now_db_string, select, utf8, Row};

const NAME: &str = "packaging_tool.pattern_store";
pub const FORMAT: i64 = 2;
pub const CUT_WIDTH: &str = "幅カット";
pub const CUT_LENGTH: &str = "丈カット長";
pub const CUT_LENGTH_COUNT: &str = "丈カット枚数";
pub const METHOD_NORMAL: &str = "通常";
pub const METHOD_TILING: &str = "別案";
/// 1度の問い合わせで引く実績の数
const CHUNK: usize = 500;

pub type Cells = Vec<(&'static str, Value)>;
type R<T> = Result<T, String>;

fn read(conn: &Connection, sql: &str, args: &[Value]) -> R<Vec<Row>> {
    select(conn, sql, args, &utf8).map_err(|e| error_text(&e))
}
fn empty_is_null(v: &Value) -> Value {
    match v {
        Value::Text(s) if s.is_empty() => Value::Null,
        Value::Bool(b) => Value::Int(*b as i64),
        other => other.clone(),
    }
}
fn insert(conn: &Connection, table: &str, cells: &[(&str, Value)]) -> rusqlite::Result<i64> {
    let cols: Vec<String> = cells.iter().map(|(k, _)| q(k)).collect();
    let sql = format!("INSERT INTO {} ({}) VALUES ({})", q(table), cols.join(", "), vec!["?"; cells.len()].join(", "));
    conn.execute(&sql, params_from_iter(cells.iter().map(|(_, v)| empty_is_null(v))))?;
    Ok(conn.last_insert_rowid())
}

/// 1件(ヘッダ + 明細3表)を1つの取引で足す
pub fn save(conn: &Connection, header: Cells, details: [Vec<Cells>; 3]) -> R<i64> {
    let now = now_db_string();
    let mut head = header;
    head.extend([("保存形式", Value::Int(FORMAT)), ("登録日時", now.as_str().into()), ("更新日時", now.as_str().into()), ("使用回数", Value::Int(0)), ("送信ID", crate::writeback::new_op_id().into())]);
    let work = || -> rusqlite::Result<i64> {
        let tx = conn.unchecked_transaction()?;
        let id = insert(&tx, HEADER, &head)?;
        for ((table, _, _), rows) in DETAIL_TABLES.iter().zip(&details) {
            for row in rows {
                let mut cells: Vec<(&str, Value)> = vec![("実績ID", Value::Int(id))];
                cells.extend(row.iter().cloned());
                insert(&tx, table, &cells)?;
            }
        }
        tx.commit()?;
        Ok(id)
    };
    let id = work().map_err(|e| {
        let m = error_text(&e);
        log::error(NAME, &format!("save_pattern_snapshot エラー(ロールバック済): {m}"));
        m
    })?;
    log::info(NAME, &format!("save_pattern_snapshot: 保存完了 実績ID={id} 選定={} 配置={} カット={}", details[0].len(), details[1].len(), details[2].len()));
    Ok(id)
}

pub struct Snapshot {
    pub header: Row,
    /// 選定・配置・カット
    pub details: [Vec<Row>; 3],
}

/// 読み込む(使った回数を1つ足す)
pub fn load(conn: &Connection, id: i64) -> R<Snapshot> {
    let header = read(conn, &format!("SELECT * FROM {} WHERE 実績ID = ?", q(HEADER)), &[Value::Int(id)])?.into_iter().next().ok_or_else(|| format!("実績が見つかりません(ID: {id})"))?;
    let format = pt_long(header.get("保存形式"));
    if format != FORMAT {
        return Err(format!("保存形式が異なるため読み込めません(形式: {format})"));
    }
    let of = |i: usize| {
        let (table, _, order) = DETAIL_TABLES[i];
        read(conn, &format!("SELECT * FROM {} WHERE 実績ID = ? ORDER BY {order}", q(table)), &[Value::Int(id)])
    };
    let details = [of(0)?, of(1)?, of(2)?];
    conn.execute(&format!("UPDATE {} SET 使用回数 = COALESCE(使用回数, 0) + 1, 使用回数未反映 = COALESCE(使用回数未反映, 0) + 1, 更新日時 = ? WHERE 実績ID = ?", q(HEADER)), rusqlite::params![now_db_string(), id]).map_err(|e| error_text(&e))?;
    log::info(NAME, &format!("load_pattern_snapshot: 実績ID={id} 選定={} 配置={} カット={}", details[0].len(), details[1].len(), details[2].len()));
    Ok(Snapshot { header, details })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub id: i64,
    pub product: (i64, i64),
    pub registered_at: String,
    pub usage: i64,
    pub method: String,
    pub boards: String,
    pub unsent: bool,
}

pub fn text(v: &Value) -> String {
    if matches!(v, Value::Null) { String::new() } else { v.py_str() }
}
fn tag_mark(tag: &str) -> &'static str {
    match strip(tag) {
        "幅補填" => "[幅]",
        "丈補填" => "[丈]",
        "カット前提" => "[切]",
        "Y積み" => "[Y]",
        _ => "",
    }
}

fn by_pallet(pallet: Option<(i64, i64)>, sql: &mut String, args: &mut Vec<Value>) {
    if let Some((w, l)) = pallet.filter(|(w, l)| *w > 0 && *l > 0) {
        *sql += " AND パレット幅 = ? AND パレット丈 = ?";
        args.extend([Value::Int(w), Value::Int(l)]);
    }
}

pub fn count(conn: &Connection, pallet: Option<(i64, i64)>) -> R<i64> {
    let (mut sql, mut args) = (format!("SELECT COUNT(*) AS n FROM {} WHERE 保存形式 = ?", q(HEADER)), vec![Value::Int(FORMAT)]);
    by_pallet(pallet, &mut sql, &mut args);
    Ok(read(conn, &sql, &args)?.first().map_or(0, |r| pt_long(r.get("n"))))
}

/// 新しい順の一覧。`only` はその1件だけ
pub fn list(conn: &Connection, pallet: Option<(i64, i64)>, limit: Option<i64>, only: Option<i64>) -> R<Vec<Summary>> {
    let (mut sql, mut args) = (format!("SELECT * FROM {} WHERE 保存形式 = ?", q(HEADER)), vec![Value::Int(FORMAT)]);
    by_pallet(pallet, &mut sql, &mut args);
    if let Some(id) = only {
        sql += " AND 実績ID IN (?)";
        args.push(Value::Int(id));
    }
    sql += " ORDER BY 実績ID DESC";
    if let Some(n) = limit {
        sql += " LIMIT ?";
        args.push(Value::Int(n));
    }
    let headers = read(conn, &sql, &args)?;
    let ids: Vec<Value> = headers.iter().map(|h| h.get("実績ID").clone()).collect();
    let (mut lower, mut upper) = (HashMap::<i64, Vec<String>>::new(), HashMap::<i64, Vec<String>>::new());
    for chunk in ids.chunks(CHUNK) {
        let sql = format!("SELECT * FROM {} WHERE 実績ID IN ({}) ORDER BY 実績ID, 行順", q(DETAIL_TABLES[0].0), vec!["?"; chunk.len()].join(", "));
        for r in read(conn, &sql, chunk)? {
            let n = |k: &str| pt_long(r.get(k));
            let to = if text(r.get("区分")) == crate::boards::UPPER { &mut upper } else { &mut lower };
            to.entry(n("実績ID")).or_default().push(format!("{}x{}({}){}", n("幅"), n("丈"), n("枚数"), tag_mark(&text(r.get("タグ")))));
        }
    }
    Ok(headers.iter().map(|h| {
        let (id, method) = (pt_long(h.get("実績ID")), text(h.get("配置方式")));
        let of = |m: &HashMap<i64, Vec<String>>| m.get(&id).map_or(String::new(), |v| v.join(" "));
        Summary {
            id, product: (pt_long(h.get("製品幅")), pt_long(h.get("製品丈"))), registered_at: text(h.get("登録日時")), usage: pt_long(h.get("使用回数")),
            boards: format!("[{method}] 下:{} / 上:{}", of(&lower), of(&upper)), method, unsent: matches!(h.get("取込元実績ID"), Value::Null),
        }
    }).collect())
}

/// 消す(共有にもある物は「削除待ち」へ控える)。無ければ false
pub fn delete(conn: &Connection, id: i64) -> R<bool> {
    let Some(head) = read(conn, &format!("SELECT 取込元実績ID, 送信ID FROM {} WHERE 実績ID = ?", q(HEADER)), &[Value::Int(id)])?.into_iter().next() else { return Ok(false) };
    let (source, send) = (head.get("取込元実績ID").clone(), head.get("送信ID").clone());
    (|| -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        for (table, _, _) in DETAIL_TABLES {
            tx.execute(&format!("DELETE FROM {} WHERE 実績ID = ?", q(table)), [id])?;
        }
        tx.execute(&format!("DELETE FROM {} WHERE 実績ID = ?", q(HEADER)), [id])?;
        if !matches!(source, Value::Null) || send.truthy() {
            tx.execute(&format!("INSERT INTO {} (取込元実績ID, 送信ID, 登録日時) VALUES (?, ?, ?)", q(DELETED)), rusqlite::params![source, send, now_db_string()])?;
        }
        tx.commit()
    })().map_err(|e| error_text(&e))?;
    log::info(NAME, &format!("delete_pattern_by_id: 削除完了 実績ID={id}"));
    Ok(true)
}

// ------------------------------------------------------------------ プロテックの決まった値(カンマ区切り。並びは VBA と同じ)
fn cells(p: &Protec) -> [i64; 17] {
    let b = |v: bool| v as i64;
    [b(p.valid), p.orig_width, p.orig_length, b(p.is_rotated), p.cut_eff_width, p.eff_length, b(p.need_cut), p.count, b(p.need_length_cut), p.len_normal_cnt, p.len_cut_cnt, p.length_cut_eff,
        b(p.len_cut_optional), p.len_opt_normal_cnt, p.len_opt_cut_cnt, p.len_opt_cut_eff, p.eff_width_before_cut]
}
pub fn protec_to_text(p: &Protec) -> String {
    if p.valid { cells(p).map(|v| v.to_string()).join(",") } else { String::new() }
}
pub fn protec_from_text(s: &str) -> Protec {
    let v: Vec<i64> = s.split(',').map(|p| pt_long(&strip(p).into())).collect();
    if strip(s).is_empty() || v.len() < 16 {
        return Protec::default();
    }
    Protec {
        valid: v[0] != 0, orig_width: v[1], orig_length: v[2], is_rotated: v[3] != 0, cut_eff_width: v[4], eff_length: v[5], need_cut: v[6] != 0, count: v[7], need_length_cut: v[8] != 0,
        len_normal_cnt: v[9], len_cut_cnt: v[10], length_cut_eff: v[11], len_cut_optional: v[12] != 0, len_opt_normal_cnt: v[13], len_opt_cut_cnt: v[14], len_opt_cut_eff: v[15],
        eff_width_before_cut: if v.len() > 16 { v[16] } else { v[4] },
    }
}
