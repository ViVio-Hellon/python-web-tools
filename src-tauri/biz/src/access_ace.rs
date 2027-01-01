//! Access(.accdb / .mdb)の全部の表を、cscript → VBScript → ADODB → ACE で読んで sqlite3 に写す(Python を使わない読み方)。
//! 出来上がりは `vendor/accdb_converter`(pyodbc + ACE)と同じ: 型の無い列・日付は ISO の文字・金額は小数・はい/いいえは 1/0
use std::path::{Path, PathBuf};

use rusqlite::{params_from_iter, types::Value as V, Connection};

use crate::source_db::quote_identifier as q;

const SCRIPT: &str = include_str!("access_read.vbs");
/// この PC に ACE が無い
pub const NO_ENGINE: &str = "NOENGINE";

/// 道具と、渡す順の引数。64ビットの ACE と 32ビットの ACE のどちらでも読めるように、両方の cscript を試す
pub fn commands(work: &Path, src: &Path, text: &Path) -> Result<Vec<Vec<String>>, String> {
    let script = work.join("access_read.vbs");
    std::fs::write(&script, SCRIPT.replace("\r\n", "\n").replace('\n', "\r\n")).map_err(|e| e.to_string())?;
    let root = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()));
    let found: Vec<PathBuf> = ["System32", "SysWOW64"].iter().map(|d| root.join(d).join("cscript.exe")).filter(|p| p.is_file()).collect();
    let show = |p: &Path| p.to_string_lossy().into_owned();
    Ok(found.iter().map(|c| vec![show(c), "//nologo".into(), "//e:vbscript".into(), show(&script), show(src), show(text)]).collect())
}
/// 言い分の `\uXXXX` を元の字に
pub fn said(text: &str) -> String {
    let mut out = Vec::new();
    let mut rest = text.trim();
    while let Some(at) = rest.find("\\u") {
        out.extend(rest[..at].encode_utf16());
        match rest.get(at + 2..at + 6).and_then(|h| u16::from_str_radix(h, 16).ok()) {
            Some(c) => {
                out.push(c);
                rest = &rest[at + 6..];
            }
            None => {
                out.extend("\\u".encode_utf16());
                rest = &rest[at + 2..];
            }
        }
    }
    out.extend(rest.encode_utf16());
    String::from_utf16_lossy(&out).trim().to_string()
}
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        out.push(if c != '\\' { c } else { match it.next() { Some('t') => '\t', Some('r') => '\r', Some('n') => '\n', Some(x) => x, None => '\\' } });
    }
    out
}
fn value(s: &str) -> Result<V, String> {
    let bad = || format!("読めない値です: {}", s.chars().take(40).collect::<String>());
    let num = |t: &str| t.parse::<f64>().map_err(|_| bad());
    let (Some(kind), rest) = (s.chars().next(), s.get(1..).unwrap_or("")) else { return Err(bad()) };
    Ok(match kind {
        'n' => V::Null,
        's' => V::Text(plain(rest)),
        'd' => V::Text(rest.into()),
        'i' => V::Integer(rest.parse().map_err(|_| bad())?),
        'f' => V::Real(num(rest)?),
        // 指数の符号と取り違えないよう、`E` の直後でない最後の `+` で分ける
        'g' => {
            let at = rest.rmatch_indices('+').map(|(i, _)| i).find(|i| *i > 0 && !rest[..*i].ends_with(['E', 'e'])).ok_or_else(bad)?;
            V::Real(num(&rest[..at])? + num(&rest[at + 1..])?)
        }
        // 範囲の端の数は、2のべきで寄せて来る
        'k' | 'j' => match value(rest)? {
            V::Real(x) => V::Real(if kind == 'k' { x * 1024.0 } else { x / (1u64 << 60) as f64 }),
            _ => return Err(bad()),
        },
        'x' => V::Blob((0..rest.len()).step_by(2).map(|i| rest.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or_else(bad)).collect::<Result<_, _>>()?),
        _ => return Err(bad()),
    })
}
fn unique(name: &str, used: &mut Vec<String>) -> String {
    let (mut one, mut i) = (name.to_string(), 1);
    while one.is_empty() || used.contains(&one) {
        one = format!("{name}_{i}");
        i += 1;
    }
    used.push(one.clone());
    one
}
/// 読んだ文(UTF-16)を sqlite3 にする。返すのは使った道具の名前
pub fn store(text: &[u8], out: &Path) -> Result<String, String> {
    let units: Vec<u16> = text.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    let all = String::from_utf16_lossy(units.strip_prefix(&[0xFEFF]).unwrap_or(&units));
    let all = all.strip_suffix("Z\r\n").ok_or("Access の読み取りが途中で終わりました")?;
    let _ = std::fs::remove_file(out);
    let db = |e: rusqlite::Error| e.to_string();
    let mut conn = Connection::open(out).map_err(db)?;
    let tx = conn.transaction().map_err(db)?;
    let (mut engine, mut tables, mut name, mut width, mut insert) = (String::new(), Vec::new(), String::new(), 0, String::new());
    for line in all.split("\r\n").filter(|l| !l.is_empty()) {
        let (kind, rest) = line.split_at(1);
        match kind {
            "E" => engine = rest.into(),
            "T" => name = unique(&plain(rest), &mut tables),
            "C" => {
                let mut used = Vec::new();
                let cols: Vec<String> = rest.split('\t').map(|c| q(&unique(&plain(c), &mut used))).collect();
                width = cols.len();
                tx.execute(&format!("CREATE TABLE {} ({})", q(&name), cols.join(", ")), []).map_err(db)?;
                insert = format!("INSERT INTO {} VALUES ({})", q(&name), vec!["?"; width].join(", "));
            }
            "R" => {
                let row = rest.split('\t').map(value).collect::<Result<Vec<V>, _>>()?;
                if row.len() != width {
                    return Err(format!("{name} の行の列の数が合いません({} / {width})", row.len()));
                }
                tx.prepare_cached(&insert).and_then(|mut s| s.execute(params_from_iter(row))).map_err(db)?;
            }
            _ => return Err(format!("読めない行です: {}", line.chars().take(40).collect::<String>())),
        }
    }
    tx.commit().map_err(db)?;
    Ok(engine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 読んだ文をそのままの値で写す() {
        let text = "EMicrosoft.ACE.OLEDB.12.0\r\nT表\\\\1\r\nC番号\t名前\t名前\r\nRi1\tsあ\\tい\\r\\n\tn\r\nRf1.5\tg0.333333333333333+3.33066907387547E-16\txFF00\r\nRd2026-01-02T03:04:05\tg1E+20+16384\ti-1\r\nT空\r\nCa\r\nZ\r\n";
        let bytes: Vec<u8> = std::iter::once(0xFEFFu16).chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        let out = std::env::temp_dir().join(format!("pt_ace_{}.sqlite3", std::process::id()));
        assert_eq!(store(&bytes, &out).unwrap(), "Microsoft.ACE.OLEDB.12.0");
        let conn = Connection::open(&out).unwrap();
        let rows: Vec<[V; 3]> = conn.prepare("SELECT * FROM \"表\\1\"").unwrap().query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?])).unwrap().map(Result::unwrap).collect();
        let t = |s: &str| V::Text(s.into());
        assert_eq!(rows, [[V::Integer(1), t("あ\tい\r\n"), V::Null], [V::Real(1.5), V::Real(1.0 / 3.0), V::Blob(vec![255, 0])], [t("2026-01-02T03:04:05"), V::Real(1e20 + 16384.0), V::Integer(-1)]]);
        assert!(store(&bytes[..bytes.len() - 6], &out).is_err(), "途中で終わった物は使わない");
        let _ = std::fs::remove_file(&out);
        for (text, want) in [("kg1.75554943389117E+305+3.06542E+290", 1.75554943389117e305 * 1024.0), ("jf5.6962", 5.6962 / 1152921504606846976.0)] {
            assert!(matches!(value(text), Ok(V::Real(x)) if (x / want - 1.0).abs() < 1e-14), "{text}");
        }
        assert_eq!(said("ACE: \\u3042 x"), "ACE: あ x");
    }
}
