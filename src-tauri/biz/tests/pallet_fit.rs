//! 業6 パレットの適合範囲の計算し直しが Python と同じか
mod common;
use common::*;
use pt_biz::pallet_fit as pf;
use pt_biz::pynum::Value;
use pt_biz::sqlite_toolkit::{select, utf8};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};

#[test]
fn 適合範囲の計算し直しはpythonと同じ() {
    let g = golden("業6_適合範囲.json");
    let mut d = Diff::new();
    for k in list(&g["keys"]) {
        let s = k[0].as_str().unwrap();
        d.eq("鍵", &k[0], json!([s, pf::normalize_key(s), pf::base_symbol(&Value::Text(s.into()))]), k);
    }
    let mut written = 0;
    for (i, s) in list(&g["sets"]).iter().enumerate() {
        let conn = Connection::open_in_memory().unwrap();
        pt_biz::local_db::apply_schema(&conn).unwrap();
        for q in list(&s["sql"]) {
            conn.execute_batch(q.as_str().unwrap()).unwrap();
        }
        for r in list(&s["rows"]) {
            conn.execute("INSERT INTO PalletMaster (幅, 丈, 業界, 記号, 脚数, 桁数, 位置, 更新日時) VALUES (?, ?, ?, ?, ?, ?, '', '')", params_from_iter(list(r).iter().map(value))).unwrap();
        }
        let mut got = pf::recompute(&conn).unwrap();
        got.as_object_mut().unwrap().remove("threshold");
        let mut want = s["got"].clone();
        if got["ok"] == false {
            want = json!({"ok": want["ok"], "error": want["error"], "total": want["total"]});
        }
        d.eq("まとめ", &json!([i, s["sql"]]), got, &want);
        let db: Vec<J> = select(&conn, "SELECT 管理番号, 巾適合min, 巾適合max, 丈適合min, 丈適合max, 脚数, 桁数 FROM PalletMaster ORDER BY 管理番号", &[], &utf8).unwrap()
            .iter().map(|r| J::Array(r.0.iter().map(|x| enc(&x.1)).collect())).collect();
        written += db.len();
        d.eq("手元DB", &json!(i), json!(db), &s["db"]);
    }
    assert!(written > 300, "見本が空に近い({written})");
    d.done(list(&g["sets"]).len());
}
