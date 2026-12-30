//! 土4 ログ・エラーの記録: Python(log_names・logging_utils・trace_log・user_log)と全件同じか
mod common;

use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use common::*;
use pt_biz::logs::{self as lg, Pattern, Places};
use serde_json::{json, Value as J};

fn s(v: &J) -> &str {
    v.as_str().unwrap_or("")
}

fn at(t: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S").unwrap()
}

#[test]
fn 名前と1行の形とエラー番号() {
    let g = golden("土4_ログ.json");
    let mut d = Diff::new();
    for x in list(&g["safe"]) {
        d.eq("safe", &x[0], json!(lg::safe(s(&x[0]))), &x[1]);
    }
    let day = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
    let names = json!({"day": lg::day_log(day, "PC1"), "error": lg::error_log(at("2026-12-30 09:08:07"), "PC1"),
                       "diag": lg::diag_log(day, "PC1"), "old_day": lg::old_day_log(day)});
    d.eq("名前", &json!("names"), names, &g["names"]);
    for m in list(&g["match"]) {
        let n = s(&m["name"]);
        for (k, kind) in [("Day", Pattern::Day), ("Diag", Pattern::Diag), ("Error", Pattern::Error)] {
            let got = json!([lg::match_new(kind, n).map(|(p, x)| json!([p, x])), lg::match_old(kind, n)]);
            d.eq(k, &m["name"], got, &m[k]);
        }
    }
    for l in list(&g["lines"]) {
        let got = lg::format_line(at("2026-12-30 09:08:07"), "packaging_tool.x", s(&l["level"]), s(&l["op_id"]), s(&l["ref"]), s(&l["message"]));
        d.eq("1行の形", &l["message"], json!(got), &l["line"]);
    }
    let r = &g["refs"];
    let mut picks = list(&r["picks"]).iter().map(|x| s(x).to_string()).collect::<Vec<_>>().into_iter();
    let mut widths = Vec::new();
    let maker = lg::RefMaker::default();
    let mut pick = |w: usize| {
        widths.push(w);
        picks.next().unwrap()
    };
    let mut refs = Vec::new();
    for _ in 0..3 {
        refs.push(maker.make(at("2026-12-30 09:08:07"), &mut pick));
    }
    refs.push(maker.make(at("2026-12-30 09:08:08"), &mut pick));
    for _ in 0..255 {
        maker.make(at("2026-12-30 09:09:00"), &mut pick);
    }
    refs.push(maker.make(at("2026-12-30 09:09:00"), &mut pick));
    refs.push(maker.make(at("2026-12-30 09:09:00"), &mut pick));
    d.eq("エラー番号", &json!("refs"), json!(refs), &r["refs"]);
    d.eq("乱数の幅", &json!("widths"), json!(widths), &r["widths"]);
    let who: Vec<(String, String)> = list(&g["entries"]["who"]).iter().map(|x| (s(&x[0]).into(), s(&x[1]).into())).collect();
    for e in list(&g["entries"]["items"]) {
        let recent: Vec<String> = list(&e["recent"]).iter().map(|x| s(x).into()).collect();
        let got = lg::error_entry("E26-x", at("2026-12-30 09:08:07"), s(&e["level"]), s(&e["kind"]), e["error"].as_bool().unwrap(),
                                  "packaging_tool.y", "起きた: 値", s(&e["detail"]), &e["operation"], &recent, &who);
        d.eq("エラー記録の1件", &e["kind"], json!(got), &e["line"]);
    }
    d.done(list(&g["lines"]).len());
}

/// 見本と同じフォルダ・ファイルを作る(Python の golden_logs と同じ中身)
fn build(base: &Path) {
    let local = base.join("local/logs/packagingtool");
    let shared = base.join("共有ログ");
    let active = shared.join("packagingtool");
    for f in [&local, &active, &local.parent().unwrap().to_path_buf(), &shared.join("PC1"), &shared.join("packaging_tool/PC1"), &shared.join("packaging_tool/PC2")] {
        std::fs::create_dir_all(f).unwrap();
    }
    let rec = |r: &str, a: &str, extra: J| {
        let mut m = serde_json::Map::new();
        m.insert("ref".into(), json!(r));
        m.insert("at".into(), json!(a));
        if let J::Object(o) = extra {
            m.extend(o);
        }
        pt_biz::pyjson::dumps(&J::Object(m))
    };
    let body = |n: &str| -> String {
        match n {
            "packagingtool_エラー記録_PC1_202612.jsonl" => [
                rec("E1", "2026/12/30 09:00:00", json!({"message": "一つ目\n続き", "where": "packaging_tool.a", "level": "ERROR",
                    "operation": {"id": "op1", "path": "/api/lot", "method": "GET"}, "detail": "詳しく", "recent": ["a", "b"]})),
                "書きかけ{".into(),
                rec("E2", "2026/12/30 09:00:00", json!({"message": "同じ時刻", "level": "WARNING", "operation": {"client": 1, "page": "/lot"}})),
                pt_biz::pyjson::dumps(&json!({"ref": "", "at": "x"})),
                rec("E3", "2026/12/29 10:00:00", json!({"kind": "注意", "operation": {"job": "取り込み"}, "message": "パスワード", "detail": "token が見えた"})),
            ].join("\n") + "\n",
            "packagingtool_エラー記録_PC2_202612.jsonl" => rec("E9", "2026/12/30 10:00:00", json!({"message": "ほかの端末"})) + "\n",
            "エラー記録_202612.jsonl" => rec("E5", "2026/12/28 08:00:00", json!({"message": "前の場所", "pc": "PCX"})) + "\r\n",
            "packagingtool_PC1_20261230.log" => "2026/12/30 08:59:59 | packaging_tool.a | INFO | [op1] 操作 GET /api/lot → 200 (5ms)\n\
                2026/12/30 09:00:00 | packaging_tool.a | ERROR | [op1] <E1> 一つ目\n2026/12/30 09:00:01 | packaging_tool.a | INFO | [op2] ほか\n".into(),
            other => {
                let c: Vec<char> = other.chars().collect();
                let tag: String = c[c.len() - 14..c.len() - 6].iter().collect();
                rec(&format!("Eold-{tag}"), "2024/11/01 00:00:00", json!({}))
            }
        }
    };
    let files: [(&PathBuf, &[&str]); 4] = [
        (&active, &["packagingtool_PC1_20261230.log", "packagingtool_PC2_20261230.log", "packagingtool_PC1_20260901.log",
                    "packagingtool_エラー記録_PC1_202612.jsonl", "packagingtool_エラー記録_PC2_202612.jsonl",
                    "packagingtool_エラー記録_PC1_202411.jsonl", "packagingtool_エラー記録_PC1_202412.jsonl",
                    "packagingtool_エラー記録_PC1_202510.jsonl", "packagingtool_エラー記録_PC1_202511.jsonl",
                    "packagingtool_取り込み診断_PC1_20260930.log", "packagingtool_取り込み診断_PC1_20261001.log"]),
        (&local, &["packagingtool_PC1_20261229.log", "packagingtool_エラー記録_PC1_202612.jsonl"]),
        (&local.parent().unwrap().to_path_buf(), &["packaging_tool_20260101.log", "エラー記録_202612.jsonl"]),
        (&shared.join("packaging_tool/PC2"), &["エラー記録_202612.jsonl"]),
    ];
    for (folder, names) in files {
        for n in names {
            std::fs::write(folder.join(n), body(n)).unwrap();
        }
    }
}

fn rel(base: &Path, v: J) -> J {
    let b = base.to_string_lossy().into_owned();
    match v {
        J::String(t) => json!(t.replace(&b, "<D>")),
        J::Array(a) => J::Array(a.into_iter().map(|x| rel(base, x)).collect()),
        J::Object(o) => J::Object(o.into_iter().map(|(k, x)| (k, rel(base, x))).collect()),
        other => other,
    }
}

#[test]
fn 置き場所と読み方と片付けと遅い操作() {
    let g = golden("土4_ログ.json");
    let base = std::env::temp_dir().join(format!("pt-log-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let base = pt_biz::source_db::abspath(&base);
    build(&base);
    let local = base.join("local/logs/packagingtool");
    let active = base.join("共有ログ/packagingtool");
    let p = Places { current: active.clone(), default: local.clone(), shared: true, configured_base: Some(base.join("共有ログ")), pc: "PC1".into() };
    let mut d = Diff::new();
    let places = json!({"current": active.to_string_lossy(), "default": local.to_string_lossy(), "shared": true,
                        "configured_base": base.join("共有ログ").to_string_lossy(), "pc": "PC1"});
    d.eq("places", &json!("places"), rel(&base, places), &g["places"]);
    for e in [false, true] {
        let got: Vec<J> = lg::sources(&p, e).iter().map(|x| json!([x.folder.to_string_lossy(), x.new, x.pc])).collect();
        d.eq("sources", &json!(e), rel(&base, json!(got)), &g["sources"][if e { "True" } else { "False" }]);
    }
    d.eq("records", &json!("全員"), rel(&base, json!(lg::read_records(&p, true))), &g["records"]);
    d.eq("records", &json!("自分"), rel(&base, json!(lg::read_records(&p, false))), &g["records_mine"]);
    for (q, want) in g["list"].as_object().unwrap() {
        d.eq("list_errors", &json!(q), rel(&base, json!(lg::list_errors(&p, true, q, lg::LIST_LIMIT))), want);
    }
    d.eq("list_errors(2件まで)", &json!(2), rel(&base, json!(lg::list_errors(&p, true, "", 2))), &g["list_limit"]);
    // find_error = 読んだ記録 + operation_lines + screen
    let found = lg::read_records(&p, true).into_iter().find(|r| r["ref"] == "E1").map(|mut r| {
        let lines = lg::operation_lines(&p, &r, lg::OP_LINES_LIMIT);
        let screen = lg::screen_of(&r);
        r["operation_lines"] = json!(lines);
        r["screen"] = json!(screen);
        r
    });
    d.eq("find_error", &json!("E1"), rel(&base, json!(found)), &g["find"]);
    let row = json!({"operation": {"id": "op1"}, "at": "2026/12/30 09:00:00", "_folder": active.to_string_lossy(), "_log_pc": "PC1"});
    d.eq("operation_lines(上限)", &json!(1), json!(lg::operation_lines(&p, &row, 1)), &g["op_lines_limit"]);
    let why: Vec<String> = lg::read_records(&p, true).iter().map(lg::why_why_text).collect();
    d.eq("why_why_text", &json!("why"), rel(&base, json!(why)), &rel(&base, g["why"].clone()));
    for m in list(&g["mask"]) {
        fn deep(v: &J) -> J {
            match v {
                J::Object(o) if o.len() == 1 && o.contains_key("f") => json!(float(v)),
                J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), deep(x))).collect()),
                J::Array(a) => J::Array(a.iter().map(deep).collect()),
                other => other.clone(),
            }
        }
        let v = deep(&m[0]);
        d.eq("mask_input", &m[0], lg::mask_input(&v, 0), &deep(&m[1]));
        d.eq("describe_input", &m[0], json!(lg::describe_input(&v)), &m[2]);
    }
    let lines: Vec<&str> = list(&g["slow"]["lines"]).iter().map(s).collect();
    let day = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
    d.eq("slow_operations", &json!(1000), lg::slow_operations(&lines, day, 1000, 200), &g["slow"]["result"]);
    d.eq("slow_operations", &json!(500), lg::slow_operations(&lines, day, 500, 2), &g["slow"]["result_500"]);
    d.eq("slow_operations(ログなし)", &json!(0), lg::slow_operations(&[], NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(), 1000, 200), &g["slow_none"]);
    // 片付けは最後(ファイルを消すので)
    let mut removed = lg::prune(&p, NaiveDate::from_ymd_opt(2026, 12, 30).unwrap());
    removed.sort();
    d.eq("prune", &json!("消した"), json!(removed), &g["prune"]);
    let mut left: Vec<String> = Vec::new();
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() { walk(&p, base, out) } else { out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned()) }
        }
    }
    walk(&base, &base, &mut left);
    left.retain(|x| !x.ends_with("20261231.log"));
    left.sort();
    let mut want: Vec<String> = list(&g["after_prune"]).iter().map(|x| s(x).to_string()).filter(|x| !x.ends_with("20261231.log") && !x.starts_with("e")).collect();
    want.sort();
    d.eq("残ったファイル", &json!("after"), json!(left), &json!(want));
    // 利用者向けの記録
    let u = &g["user_log"];
    let mut log = lg::UserLog::new(3);
    let mut steps = Vec::new();
    for t in ["一", "二", "三", "四", "五"] {
        log.log(t, t == "三", "", "u1", "PC1", "");
        steps.push(json!(log.entries().iter().map(|e| e.text.clone()).collect::<Vec<_>>()));
    }
    d.eq("UserLog", &json!("steps"), json!(steps), &u["steps"]);
    d.eq("UserLog.text", &json!("text"), json!(log.text()), &u["text"]);
    d.eq("UserLog.last_seq", &json!("seq"), json!(log.last_seq()), &u["last_seq"]);
    d.eq("UserLog.since", &json!(3), json!(log.entries_since(3).iter().map(|e| e.seq).collect::<Vec<_>>()), &u["since"]);
    d.eq("UserLog.who", &json!("who"), json!(log.entries().iter().map(|e| e.who()).collect::<Vec<_>>()), &u["who"]);
    let mut rej = lg::RejectLog::new(2);
    let mut shown: Vec<String> = (0..5).filter_map(|i| rej.log(&format!("却下{i}"))).collect();
    shown.extend(rej.flush("却下"));
    shown.extend(rej.flush("却下"));
    d.eq("RejectLog", &json!("rejects"), json!(shown), &u["rejects"]);
    let _ = std::fs::remove_dir_all(&base);
    d.done(1);
}
