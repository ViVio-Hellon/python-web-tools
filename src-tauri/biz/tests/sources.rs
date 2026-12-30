//! 土2 取り込み元の読み方: Python(`packaging_tool/source_db.py`)の答えと全件同じか。
//! 試験用の取り込み元は、見本に入っている作り方(SQL・中身)で同じものを作ってから比べる
mod common;

use std::path::{Path, PathBuf};

use common::*;
use pt_biz::pynum::Value;
use pt_biz::source_db::{self as s, LedgerPlaces};
use pt_biz::sqlite_util::Row;
use serde_json::{json, Value as J};

fn make(base: &Path, sources: &J) {
    for spec in list(sources) {
        let path = base.join(spec["name"].as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if let Some(raw) = spec["raw"].as_str() {
            std::fs::write(&path, unhex(raw)).unwrap();
            continue;
        }
        let conn = rusqlite::Connection::open(&path).unwrap();
        if spec["wal"].as_bool() == Some(true) {
            conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
        }
        for sql in list(&spec["sql"]) {
            conn.execute_batch(sql.as_str().unwrap()).unwrap();
        }
        drop(conn);
        if let Some(stale) = spec["stale_wal"].as_str() {
            let mut p = path.as_os_str().to_os_string();
            p.push("-wal");
            std::fs::write(PathBuf::from(p), unhex(stale)).unwrap();
        }
    }
}

struct Ctx {
    base: PathBuf,
}

impl Ctx {
    fn rel(&self, t: &str) -> String {
        t.replace(&self.base.to_string_lossy().into_owned(), "<D>")
    }
    fn path(&self, p: &Option<PathBuf>) -> J {
        p.as_ref().map_or(J::Null, |p| json!(self.rel(&p.to_string_lossy())))
    }
    fn guard<T>(&self, r: Result<T, String>, ok: impl Fn(T) -> J) -> J {
        match r {
            Ok(v) => json!({"ok": ok(v)}),
            Err(e) => json!({"err": self.rel(&e)}),
        }
    }
}

fn rows(rows: Vec<Row>) -> J {
    J::Array(rows.iter().map(|r| J::Array(r.as_dict().iter().map(|(k, v)| json!([k, enc(v)])).collect())).collect())
}

fn strs(v: Vec<String>) -> J {
    json!(v)
}

#[test]
fn 取り込み元の読み方はpythonと全件同じ() {
    let g = golden("土2_取り込み元.json");
    let base = std::env::temp_dir().join(format!("pt-src-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let base = s::abspath(&base);
    make(&base, &g["sources"]);
    let stems = list(&g["ledger_stems"]).iter().map(|v| v.as_str().unwrap().to_string()).collect();
    s::set_ledger_places(Some(LedgerPlaces { folders: vec![base.join("台帳")], stems }));
    let c = Ctx { base: base.clone() };
    let mut d = Diff::new();

    for want in list(&g["files"]) {
        let name = want["name"].as_str().unwrap();
        let path = base.join(name);
        let label = json!(name);
        // 1バイトだけのファイルの開き方は SQLite の作り(OS)で変わる。見本は Linux。Windows では見ない(実機待ち)
        if cfg!(windows) && name == "Sub/other.txt" {
            continue;
        }
        let p = s::probe(&path);
        let got = json!({
            "exists": p.exists, "size": p.size, "is_sqlite": p.is_sqlite, "opened_by": p.opened_by,
            "journal": p.journal, "sidecars": p.sidecars, "tables": p.tables, "encoding": p.encoding,
            "attempts": p.attempts.iter().map(|(n, w)| json!([n, !w.is_empty()])).collect::<Vec<_>>(),
            "error": c.rel(&p.error),
        });
        d.eq("probe", &label, got, &want["probe"]);
        d.eq("is_wal_file", &label, json!(s::is_wal_file(&path)), &want["is_wal_file"]);
        d.eq("has_stale_wal", &label, json!(s::has_stale_wal(&path)), &want["has_stale_wal"]);
        d.eq("is_lot_ledger", &label, json!(s::is_lot_ledger(&s::abspath(&path))), &want["is_lot_ledger"]);
        d.eq("is_readable", &label, json!(s::is_readable(&path)), &want["is_readable"]);
        d.eq("list_tables", &label, c.guard(s::list_tables(&path, false), strs), &want["list_tables"]);
        d.eq("list_tables_strict", &label, c.guard(s::list_tables(&path, true), strs), &want["list_tables_strict"]);
        let counts = s::table_counts(&path);
        let counts = J::Object(counts.into_iter().map(|(k, n)| (k, json!(n))).collect());
        d.eq("table_counts", &label, json!({"ok": counts}), &want["table_counts"]);
        for (table, t) in want["tables"].as_object().unwrap() {
            let l = json!(format!("{name}/{table}"));
            d.eq("columns", &l, c.guard(s::columns(&path, table, false), strs), &t["columns"]);
            d.eq("read_table", &l, c.guard(s::read_table(&path, table), rows), &t["rows"]);
        }
        for q in list(&want["queries"]) {
            let params: Vec<Value> = list(&q["params"]).iter().map(value).collect();
            let got = c.guard(s::read_query(&path, q["sql"].as_str().unwrap(), &params), rows);
            d.eq("read_query", &q["sql"], got, &q["rows"]);
        }
    }

    // 書き戻し
    let conn = s::SourceConnection::open(&base.join("utf8.sqlite3")).unwrap();
    let t = |v: &str| Value::Text(v.into());
    let mut got: Vec<(String, J)> = vec![
        ("insert".into(), c.guard(conn.insert("梱包資材", &[("資材コード", t("C3")), ("名称", t("横板")), ("幅", Value::Int(7))]), |n| json!(n))),
        ("update".into(), c.guard(conn.update("梱包資材", &[("幅", Value::Int(8))], &[("資材コード", t("C3"))]), |n| json!(n))),
        ("update_none".into(), c.guard(conn.update("梱包資材", &[("幅", Value::Int(9))], &[("資材コード", t("無い"))]), |n| json!(n))),
        ("delete".into(), c.guard(conn.delete("梱包資材", &[("資材コード", t("C3"))]), |n| json!(n))),
        ("execute_ddl".into(), c.guard(conn.execute("CREATE TABLE \"追加\" (x)", &[]), |n| json!(n))),
        ("duplicate".into(), c.guard(conn.execute("CREATE TABLE \"追加\" (x)", &[]), |n| json!(n))),
        ("update_no_where".into(), c.guard(conn.update("梱包資材", &[("幅", Value::Int(1))], &[]), |n| json!(n))),
        ("insert_empty".into(), c.guard(conn.insert("梱包資材", &[]), |n| json!(n))),
        ("query".into(), c.guard(conn.query("SELECT \"資材コード\", \"幅\" FROM \"梱包資材\" ORDER BY 1", &[]), rows)),
        ("table_names".into(), c.guard(conn.table_names(), strs)),
    ];
    got.push(("tx_ok".into(), c.guard(conn.transaction(|tx| {
        let a = tx.insert("梱包資材", &[("資材コード", t("T1"))])?;
        let b = tx.execute("UPDATE \"梱包資材\" SET \"幅\" = 5 WHERE \"資材コード\" = ?", &[t("T1")])?;
        Ok(json!([a > 0, b]))
    }), |v| v)));
    got.push(("tx_fail".into(), c.guard(conn.transaction(|tx| {
        tx.insert("梱包資材", &[("資材コード", t("T2"))])?;
        tx.execute("INSERT INTO \"無い表\" VALUES (1)", &[])?;
        Ok(json!("通った"))
    }), |v| v)));
    got.push(("after_tx".into(), c.guard(conn.query("SELECT \"資材コード\", \"幅\" FROM \"梱包資材\" ORDER BY 1", &[]), rows)));
    for (i, w) in list(&g["writes"]).iter().enumerate() {
        d.eq("書き戻し", &w[0], got[i].1.clone(), &w[1]);
    }
    drop(conn);
    let stale = c.guard(s::SourceConnection::open(&base.join("stale.sqlite3")).map(|_| ()), |_| json!(true));
    d.eq("stale_write", &json!("stale"), stale, &g["stale_write"]);

    // 探す
    for f in list(&g["finds"]) {
        let dir = base.join(f["dir"].as_str().unwrap());
        let names: Vec<&str> = list(&f["names"]).iter().map(|v| v.as_str().unwrap()).collect();
        d.eq("find", &f["dir"], c.path(&s::find(&dir, &names)), &f["find"]);
        let each: Vec<J> = names.iter().map(|n| c.path(&s::find(&dir, &[n]))).collect();
        d.eq("find(1つずつ)", &f["dir"], json!(each), &f["each"]);
        let mut named_names = names.clone();
        named_names.extend(["blobs.db", " utf8.sqlite3 ", "x.", ""]);
        let named: Vec<J> = named_names.iter().map(|n| c.path(&s::find_named(&dir, n))).collect();
        d.eq("find_named", &f["dir"], json!(named), &f["named"]);
    }
    for (dir, want) in g["listing"].as_object().unwrap() {
        let got: Vec<J> = s::list_source_files(&base.join(dir)).iter().map(|p| json!(c.rel(&p.to_string_lossy()))).collect();
        // Windows はファイル名の大文字・小文字を区別しない(Python の glob も同じ)。見本は Linux なので Windows では見ない
        if !cfg!(windows) {
            d.eq("list_source_files", &json!(dir), json!(got), want);
        }
    }
    for k in list(&g["kinds"]) {
        let m = k[0].as_str().unwrap();
        let got = json!([m, s::is_lock_error(m), s::is_duplicate_error(m), s::is_already_exists_error(m), s::is_missing_error(m)]);
        d.eq("エラーの種別", &k[0], got, k);
    }
    if !cfg!(windows) {
        for u in list(&g["uris"]) {
            d.eq("to_uri", &u[0], json!(s::to_uri(Path::new(u[0].as_str().unwrap()))), &u[1]);
        }
    }
    for u in list(&g["uris_unc"]) {
        d.eq("to_uri(UNC)", &u[0], json!(s::to_uri(Path::new(u[0].as_str().unwrap()))), &u[1]);
    }
    for q in list(&g["quotes"]) {
        d.eq("quote_identifier", &q[0], json!(s::quote_identifier(q[0].as_str().unwrap())), &q[1]);
    }
    s::set_ledger_places(None);
    let _ = std::fs::remove_dir_all(&base);
    d.done(list(&g["files"]).len());
}
