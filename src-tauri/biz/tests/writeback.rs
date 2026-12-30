//! 土6 共有DBへの書き込みの守り: 送る表の決まり・守りの文言が Python と同じか。
//! 送る動き(2台同時・通信切れ・2回送る)は tools/writeback_check.py で Python 版と並べて確かめる。
mod common;
use common::*;
use pt_biz::writeback as wb;
use serde_json::{json, Value as J};

fn strs(v: &[&str]) -> J {
    json!(v)
}

#[test]
fn writeback_matches_python() {
    let g = golden("土6_書き戻し.json");
    let mut d = Diff::new();
    let mut n = 0;
    let specs = wb::specs();
    d.eq("表の数", &json!(null), json!(specs.len()), &json!(list(&g["specs"]).len()));
    for (s, want) in specs.iter().zip(list(&g["specs"])) {
        let got = json!({"sqlite_table": s.sqlite_table, "access_table": s.access_table, "key_column": s.key_column,
            "op_id_column": s.op_id_column, "use_op_id_guard": s.use_op_id_guard, "mark_columns": strs(s.mark_columns),
            "mark_pending": s.mark_pending, "source_key": s.source_key,
            "mark_blockers": s.mark_blockers.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
            "unique_column": s.unique_column, "match_columns": strs(s.match_columns), "on_insert": s.on_insert.is_some(),
            "optional_columns": strs(s.optional_columns), "number_column": s.number_column,
            "identity_columns": strs(s.identity_columns), "local_columns": strs(s.local_columns),
            "origin_column": s.origin_column, "unmark": strs(s.unmark),
            "index": wb::index_name_for(s), "identity_index": wb::identity_index_name(s),
            "ddl": wb::shared_table_ddl(s.access_table)});
        d.eq("表の決まり", &json!(s.sqlite_table), got, want);
        n += 1;
    }
    let consts = json!([wb::SYNC_LOG_TABLE, wb::SYNC_SENDING, wb::SYNC_DONE, wb::STALE_CLAIM_MINUTES, wb::DEFAULT_OP_ID_COLUMN,
                        wb::ORIGIN_LOCAL, wb::ORIGIN_IMPORTED, wb::UNMARK_PREFIX, wb::ORIGIN_COLUMN, wb::LINK_TABLE]);
    d.eq("決まった名前", &json!(null), consts, &g["consts"]);
    let mut added = serde_json::Map::new();
    for (t, cols) in wb::SHARED_ADDED_COLUMNS {
        added.insert(t.into(), json!(cols.iter().map(|(c, k)| json!([c, k])).collect::<Vec<_>>()));
    }
    d.eq("足す列", &json!(null), J::Object(added), &g["added"]);
    for case in list(&g["states"]) {
        let kw = &case[0];
        let st = wb::GuardState {
            table: "表".into(),
            has_column: kw["has_column"].as_bool().unwrap_or(false),
            has_index: kw["has_index"].as_bool().unwrap_or(false),
            blanks: kw["blanks"].as_i64().unwrap_or(0),
            error: kw["error"].as_str().unwrap_or("").into(),
            has_identity_index: kw["has_identity_index"].as_bool().unwrap_or(true),
            identity_dupes: kw["identity_dupes"].as_i64().unwrap_or(0),
            identity_missing: kw["identity_missing"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap().into()).collect()).unwrap_or_default(),
            identity_columns: kw["identity_columns"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap().into()).collect()).unwrap_or_default(),
        };
        d.eq("守りの様子", kw, json!([st.ok(), st.why()]), &json!([case[1], case[2]]));
        n += 1;
    }
    // 置き場所の比べ方は OS で決まりが違う(見本は Linux で作る)
    if !cfg!(windows) {
        for case in list(&g["same_place"]) {
            let got = wb::same_place(case[0].as_str().unwrap(), case[1].as_str().unwrap());
            d.eq("同じ共有か", case, json!(got), &case[2]);
            n += 1;
        }
    }
    for case in list(&g["links"]) {
        let lk = wb::Link { current: "/x/a.db".into(), previous: case[0].as_str().map(String::from),
                            pending: case[1].as_u64().unwrap() as usize, switched: false };
        let blocked = if cfg!(windows) { case[2].clone() } else { json!(lk.blocked()) };
        d.eq("取り違えの防止", case, json!([blocked, if cfg!(windows) { case[3].clone() } else { json!(lk.why()) }]), &json!([case[2], case[3]]));
        n += 1;
    }
    d.done(n);
}
