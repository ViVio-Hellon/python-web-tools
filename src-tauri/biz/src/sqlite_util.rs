//! SQLite の値の受け渡し(Coil-tools の sqlite_toolkit の読み書きの部分とそろえてある)

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, ToSql};

use crate::pynum::Value;

impl ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Value::Null => ValueRef::Null,
            Value::Bool(b) => ValueRef::Integer(*b as i64),
            Value::Int(i) => ValueRef::Integer(*i),
            Value::Float(v) => ValueRef::Real(*v),
            Value::Text(s) => ValueRef::Text(s.as_bytes()),
            Value::Blob(b) => ValueRef::Blob(b),
        }))
    }
}

/// 1行。列の並びは SELECT のまま
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row(pub Vec<(String, Value)>);

impl Row {
    /// 列の値。無ければ Null。同じ名前が2つあれば後ろ(Python の `dict(zip(names, row))`)
    pub fn get(&self, name: &str) -> &Value {
        self.0.iter().rev().find(|(n, _)| n == name).map_or(&Value::Null, |(_, v)| v)
    }

    /// Python の `dict(zip(names, row))`: 同じ名前は1つにまとめ(最初の位置・最後の値)
    pub fn as_dict(&self) -> Vec<(String, Value)> {
        let mut out: Vec<(String, Value)> = Vec::new();
        for (k, v) in &self.0 {
            match out.iter_mut().find(|(n, _)| n == k) {
                Some(slot) => slot.1 = v.clone(),
                None => out.push((k.clone(), v.clone())),
            }
        }
        out
    }
}

/// SQLite の言い方だけを取り出す(Python の `str(exc)` と同じ文)
pub fn error_text(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.clone(),
        rusqlite::Error::SqliteFailure(err, None) => err.to_string(),
        rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
        other => other.to_string(),
    }
}

/// 値を取り出す。文字は `text` が読む(読めなければ None)
pub fn read_value(v: ValueRef<'_>, text: &dyn Fn(&[u8]) -> Option<String>) -> Option<Value> {
    Some(match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Float(f),
        ValueRef::Text(b) => Value::Text(text(b)?),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    })
}

/// 1文を引く。文字は `text` で読む
pub fn select(conn: &Connection, sql: &str, params: &[Value], text: &dyn Fn(&[u8]) -> Option<String>) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = conn.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut cells = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let value = read_value(row.get_ref(i)?, text)
                .ok_or_else(|| rusqlite::Error::InvalidColumnType(i, name.clone(), rusqlite::types::Type::Text))?;
            cells.push((name.clone(), value));
        }
        out.push(Row(cells));
    }
    Ok(out)
}

pub fn utf8(b: &[u8]) -> Option<String> {
    std::str::from_utf8(b).ok().map(str::to_string)
}

/// 1文を動かして、書いた行数を返す。行を書く文でなければ -1(Python の `cursor.rowcount`)
pub fn run(conn: &Connection, sql: &str, params: &[Value]) -> rusqlite::Result<i64> {
    let n = conn.execute(sql, rusqlite::params_from_iter(params))?;
    let word = sql.split_whitespace().next().unwrap_or("").to_uppercase();
    Ok(if ["INSERT", "UPDATE", "DELETE", "REPLACE"].contains(&word.as_str()) { n as i64 } else { -1 })
}
