//! 業9 包装仕様書: 試験用の閲覧システムを立て、Python(Flask の試験用の口)と同じ要求で同じ答えか
mod common;
use common::*;
use pt_biz::spec_sheet as s;
use serde_json::{json, Value as J};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

/// 立てているあいだは返さない(「取り直す」の答えより先に取り終わると、答えが変わる)
static HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
use std::sync::atomic::Ordering::SeqCst;

fn serve(spec: J) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in l.incoming().flatten() {
            let spec = spec.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                while HOLD.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let path = line.split(' ').nth(1).unwrap_or("").to_string();
                let (status, headers, body) = match spec.get(&path) {
                    Some(v) => (v[0].as_u64().unwrap(), v[1].as_array().unwrap().clone(), v[2].as_str().unwrap().to_string()),
                    None => (404, vec![], String::new()),
                };
                let (data, chunked) = match body.strip_prefix("chunked:") {
                    Some(h) => (unhex(h), true),
                    None => (unhex(&body), false),
                };
                let mut out = format!("HTTP/1.1 {status} X\r\n");
                for h in &headers {
                    out.push_str(&format!("{}: {}\r\n", h[0].as_str().unwrap(), h[1].as_str().unwrap()));
                }
                if !chunked {
                    out.push_str(&format!("Content-Length: {}\r\n", data.len()));
                }
                out.push_str("Connection: close\r\n\r\n");
                let mut w = conn;
                let mut bytes = out.into_bytes();
                if chunked {
                    bytes.extend(format!("{:x}\r\n", data.len()).bytes());
                    bytes.extend(&data);
                    bytes.extend(b"\r\n0\r\n\r\n");
                } else {
                    bytes.extend(&data);
                }
                let _ = w.write_all(&bytes);
            });
        }
    });
    port
}

fn mask(text: &str, port: u16, closed: u16) -> String {
    let t = text.replace(&format!(":{port}/"), ":<port>/").replace(&format!(":{closed}/"), ":<closed>/");
    let mut out = String::new();
    let mut rest = t.as_str();
    while let Some(i) = rest.find("\"fetched_at\":") {
        let (a, b) = rest.split_at(i + 13);
        out.push_str(a);
        let end = b.find([',', '}']).unwrap_or(b.len());
        let num = &b[..end];
        out.push_str(if num == "0.0" { num } else { "\"<時刻>\"" });
        rest = &b[end..];
    }
    out.push_str(rest);
    out
}

#[test]
fn 包装仕様書のapiはpythonと全件同じ() {
    let g = golden("業9_包装仕様書.json");
    let port = serve(g["server"].clone());
    let closed = { let l = TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
    let dir = std::env::temp_dir().join(format!("pt-spec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let place = s::Place { cache_dir: dir.join("cache").join("spec"), user_config: dir.join("user_config.json"),
                           max_bytes: g["max_bytes"].as_u64().unwrap() as usize };
    let fetcher = s::Fetcher::new(place.clone());
    let mut d = Diff::new();
    let steps = list(&g["steps"]);
    for st in steps {
        let kind = st["kind"].as_str().unwrap();
        // つながらない・名前が引けないときの理由の文は OS が書く(見本は Linux)。Windows では
        // 同じ Windows の上で Python 版と並べて比べる(tools/part_compare.py --part 業9)
        if cfg!(windows) && (kind == "refused" || kind == "dns") {
            continue;
        }
        let template = match kind {
            "unset" => String::new(),
            "server" => format!("http://127.0.0.1:{port}/spec/{{no}}"),
            "refused" => format!("http://127.0.0.1:{closed}/spec/{{no}}"),
            "dns" => "http://nohost.invalid/spec/{no}".into(),
            _ => "ftp://x/{no}".into(),
        };
        std::fs::write(&place.user_config, pt_biz::pyjson::dumps(&json!({"spec_sheet_url": template}))).unwrap();
        let method = st["method"].as_str().unwrap();
        let path = st["path"].as_str().unwrap();
        let (no, tail) = s::route_parts(path).unwrap();
        let no = s::decode_path(&no);
        HOLD.store(method == "POST", SeqCst);
        let mut reply = s::answer(&fetcher, method, &no, &tail);
        HOLD.store(false, SeqCst);
        fetcher.wait_idle(Duration::from_secs(30));
        if method == "GET" && tail.is_empty() {
            reply = s::answer(&fetcher, method, &no, &tail);
        }
        let label = json!(path);
        let (status, ctype, body, disp, csp) = match reply {
            s::Reply::Json(code, v) => (code, "application/json".to_string(), mask(&pt_biz::memo_store::flask_json(&v), port, closed), String::new(), String::new()),
            s::Reply::Image(bytes, ct, no) => (200, ct, bytes.iter().map(|b| format!("{b:02x}")).collect(), format!("inline; filename=\"{no}\""),
                                                "default-src 'none'; sandbox".to_string()),
            s::Reply::Python => (0, String::new(), String::new(), String::new(), String::new()),
        };
        d.eq("状態番号", &label, json!(status), &st["status"]);
        d.eq("種類", &label, json!(ctype), &st["content_type"]);
        d.eq("本文", &label, json!(body), &st["body"]);
        d.eq("Content-Disposition", &label, json!(disp), &st["disposition"]);
        d.eq("CSP", &label, json!(csp), &st["csp"]);
    }
    d.done(steps.len());
}
