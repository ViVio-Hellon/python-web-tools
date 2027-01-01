//! 画面の要求の振り分け(**Axum の Router。窓もブラウザ版も同じもの**)
//!
//! ```text
//! 窓(app://)──┐
//!              ├─▶ 入口の確かめ ─▶ Rust にある機能(いまは静的ファイル・準備中の答え)
//! ブラウザ版 ──┘                 └▶ 無ければ Python(bridge.py)へ中継
//! ```
//!
//! 機能を Rust へ移すときは、`router()` に `.route(...)` を足すだけでよい(残りは中継のまま)。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::Router;
use serde_json::json;
use tower::ServiceExt;

use crate::bridge::{Bridge, Phase};
use crate::{config, pages};

/// 画面が、Python の受け付け開始を待つ上限。過ぎたら「起動しています」を出して読み直してもらう
const PAGE_WAIT: Duration = Duration::from_millis(400);
/// 画面以外(静的ファイル・API)が待つ上限
const CALL_WAIT: Duration = Duration::from_secs(120);
/// 本文の上限(`bridge.py` の MAX_BODY と同じ)
const BODY_LIMIT: usize = crate::bridge::MAX_BODY;

/// 要求がどこから来るか
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Via {
    /// 窓。外枠の中だけの宛先なので、合言葉は外枠が付ける
    Window,
    /// ブラウザ版(ポート)。ほかのページからも届くので、Host・Origin・Sec-Fetch-Site を確かめ、
    /// 通ったものにだけ合言葉を付けて Python へ渡す(照合報告 3。URL に `?t=` を載せない)
    Browser(u16),
}

#[derive(Clone)]
pub struct Shared {
    pub bridge: Arc<Bridge>,
    pub via: Via,
    born: Instant,
    /// 最後に要求が来た時刻(`born` からの秒)
    touched: Arc<AtomicU64>,
}

impl Shared {
    pub fn new(bridge: Arc<Bridge>, via: Via) -> Self {
        Self { bridge, via, born: Instant::now(), touched: Arc::new(AtomicU64::new(0)) }
    }

    /// 最後の要求から何秒たったか
    pub fn quiet_secs(&self) -> u64 {
        self.born.elapsed().as_secs().saturating_sub(self.touched.load(Ordering::SeqCst))
    }
}

pub fn router(shared: Shared) -> Router {
    use axum::routing::{any, get, post};
    Router::new()
        // ここに Rust へ移した機能の経路を足していく(docs/Rust移行台帳.md)
        // メモの未送信の変更の控え(Python が落ちていても書けるように、Rust が直接書く。`memo.rs`)
        .route("/api/memo/sheets/{id}/backup", get(memo_backup_read).post(memo_backup_write))
        .route("/api/memo/backup/import", post(memo_backup_import))
        // 業10 メモ(`pt_biz::memo_store`)。画面(`/memo`・`/memo/print`)の組み立ては終2 まで Python
        .route("/api/memo/sheets", any(memo_api))
        .route("/api/memo/sheets/{id}", any(memo_api))
        .route("/api/memo/sheets/{id}/{action}", any(memo_api))
        // 業9 包装仕様書(`pt_biz::spec_sheet`)。ロット検索からの取り始めは Python が外枠に頼む(`spec_prefetch`)
        .route("/api/spec-sheet/{no}", any(spec_api))
        .route("/api/spec-sheet/{no}/{tail}", any(spec_api))
        // 業8 倉庫連携(`pt_biz::warehouse_api`)。送信・下書き・在庫を充てる確かめは資材選択の作業状態を使うので、
        // 業4 まで Python が受け、表に書くところだけ外枠に頼む(`do_ask`)
        .route("/api/warehouse/orders", any(warehouse_api))
        .route("/api/warehouse/refresh", any(warehouse_api))
        .route("/api/warehouse/same-lot", any(warehouse_api))
        .route("/api/warehouse/export", any(warehouse_api))
        .route("/api/warehouse/comments", any(warehouse_api))
        .route("/api/warehouse/comments/read-all", any(warehouse_api))
        .route("/api/warehouse/comment", any(warehouse_api))
        .route("/api/warehouse/cancel", any(warehouse_api))
        .route("/api/warehouse/confirm", any(warehouse_api))
        .route("/api/warehouse/unconfirm", any(warehouse_api))
        .route("/api/cut-requests", any(warehouse_api))
        .route("/api/cut-requests/{what}", any(warehouse_api))
        .route("/report/cut-sent/{id}", any(warehouse_api))
        // 外枠だけが Python に頼む口。画面からは通さない
        .route("/api/_rust/{*rest}", any(|| async { json_error(StatusCode::NOT_FOUND, "not_found", "その道はありません") }))
        .fallback(relay)
        .layer(middleware::from_fn_with_state(shared.clone(), gate))
        .with_state(shared)
}

/// 窓の要求1件に答える(窓の宛先は Axum の待ち受けを通らないので、ここから Router を呼ぶ)
pub async fn answer(router: Router, request: axum::http::Request<Vec<u8>>) -> axum::http::Response<Vec<u8>> {
    let reply = match router.oneshot(request.map(Body::from)).await {
        Ok(reply) => reply,
        Err(never) => match never {},
    };
    let (parts, body) = reply.into_parts();
    let body = to_bytes(body, usize::MAX).await.map(|b| b.to_vec()).unwrap_or_default();
    axum::http::Response::from_parts(parts, body)
}

// ------------------------------------------------------------------
// 入口の確かめ
// ------------------------------------------------------------------
async fn gate(State(shared): State<Shared>, mut request: Request, next: Next) -> Response {
    shared.touched.store(shared.born.elapsed().as_secs(), Ordering::SeqCst);
    // 「確かめだけ」の印は外枠だけが付ける(`rust_part`)
    request.headers_mut().remove(RUST_GATE_HEADER);
    if let Via::Browser(port) = shared.via {
        if let Err((code, why)) = allowed(port, request.headers()) {
            return json_error(StatusCode::FORBIDDEN, code, why);
        }
    }
    next.run(request).await
}

/// ブラウザ版: このアプリの宛先への、このアプリの画面からの要求か。
///
/// Host は別の名前でこのPCを指す手口(DNS リバインディング)を、Origin は別のページからの送信を断る。
/// 送信元を隠した要求(Origin: null)は、ブラウザが同じ画面からだと言っているときだけ通す
fn allowed(port: u16, headers: &HeaderMap) -> Result<(), (&'static str, &'static str)> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    let names = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !names.iter().any(|n| n == text("host")) {
        return Err(("bad_host", "このアドレスからは利用できません"));
    }
    // 別のサイトのページが埋め込んだ・送らせた要求(画像・フォームなど)を断る。
    // `none` は人がアドレスを打った・ブックマーク・ランチャーが開いた
    if matches!(text("sec-fetch-site"), "cross-site" | "same-site") {
        return Err(("cross_site", "別のページからは利用できません"));
    }
    let origin = text("origin");
    let same = origin.is_empty()
        || names.iter().any(|n| origin == format!("http://{n}"))
        || (origin == "null" && text("sec-fetch-site") == "same-origin");
    if !same {
        return Err(("cross_origin", "別のページからは利用できません"));
    }
    Ok(())
}

// ------------------------------------------------------------------
// 答え方
// ------------------------------------------------------------------
fn html(status: StatusCode, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .expect("画面")
}

fn json_reply(status: StatusCode, body: serde_json::Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body.to_string()))
        .expect("JSON")
}

fn json_error(status: StatusCode, code: &str, message: &str) -> Response {
    json_reply(status, json!({"error": {"code": code, "message": message}}))
}

/// Python がまだ答えられないときの `/api/health`(身元は合っていて、まだ使えない)
fn health_before_start() -> Response {
    json_reply(
        StatusCode::OK,
        json!({
            "app_id": config::app_id(), "display_name": config::display_name(), "version": config::version(),
            "pid": std::process::id(), "ready": false, "stage": "起動しています", "stage_key": "env",
            "startup_error": "", "job": null,
        }),
    )
}

/// `%E3%81%82` のような書き方を元の文字に戻す。崩れていれば `None`。
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// 拡張子から中身の種類(Python の `mimetypes` と同じ名前)
fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("ico") => "image/vnd.microsoft.icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// **静的ファイルは Rust がその場で返す**(Python を通さない)。
///
/// 置き場所は Python が教えた表(Flask の `*.static` の経路)。控えの決まりは
/// `app/__init__.py` と同じ: 版の付いた URL(`?v=`)は長く控えてよく、
/// それ以外は使う前に確かめる。表に無い・ファイルが無いときは `None`(Python に任せる)。
fn serve_static(bridge: &Bridge, path: &str, query: &str) -> Option<Response> {
    for (head, folder) in bridge.statics() {
        let Some(rest) = path.strip_prefix(head.as_str()) else { continue };
        let rel = percent_decode(rest)?;
        // フォルダの外へ出させない(`..`・絶対パス・ドライブ名)
        if rel.contains('\\')
            || rel.contains(':')
            || rel.split('/').any(|part| part.is_empty() || part == "." || part == "..")
        {
            return None;
        }
        let file = folder.join(&rel).canonicalize().ok()?;
        if !file.starts_with(&folder) || !file.is_file() {
            return None;
        }
        let body = std::fs::read(&file).ok()?;
        let versioned = query.split('&').any(|kv| kv.starts_with("v=") && kv.len() > 2);
        let cache = if versioned { "public, max-age=604800, immutable" } else { "no-cache" };
        return Response::builder()
            .header(header::CONTENT_TYPE, content_type(&file))
            .header(header::CACHE_CONTROL, cache)
            .header("X-Content-Type-Options", "nosniff")
            // 外枠が返した印(試験と、困ったときの切り分け用)
            .header("X-Served-By", "desktop")
            .body(Body::from(body))
            .ok();
    }
    None
}

// ------------------------------------------------------------------
// Python への中継(静的ファイルはその場で返す)
// ------------------------------------------------------------------
async fn relay(State(shared): State<Shared>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        // **大きすぎる本文は送る前に断る**(VER4.8.82。前は Python が受け付けごと止まった)
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "too_large", crate::bridge::TOO_LARGE_MESSAGE);
    };
    // Python の答えを待つ・ファイルを読むので、待ち受けのスレッドは使わない
    tokio::task::spawn_blocking(move || relay_blocking(&shared, &parts, &body))
        .await
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "処理できませんでした"))
}

fn relay_blocking(shared: &Shared, parts: &axum::http::request::Parts, body: &[u8]) -> Response {
    let bridge = &shared.bridge;
    let path = parts.uri.path();
    let query = parts.uri.query().unwrap_or("");
    let get = parts.method == Method::GET;
    if get {
        if let Some(reply) = serve_static(bridge, path, query) {
            return reply;
        }
    }
    let wants_page = get && !path.starts_with("/api/") && !path.starts_with("/static/");
    if bridge.phase() == Phase::Starting {
        if path == "/api/health" {
            return health_before_start();
        }
        let limit = if wants_page { PAGE_WAIT } else { CALL_WAIT };
        if !bridge.wait_started(limit) && bridge.phase() == Phase::Starting {
            return html(StatusCode::OK, pages::starting());
        }
    }
    let down = |reason: &str| {
        if wants_page {
            let page =
                pages::failure(bridge.failure().as_ref(), (!crate::switch::native()).then(|| bridge.python()).as_deref(), &bridge.stderr_tail(), &config::log_hint());
            html(StatusCode::SERVICE_UNAVAILABLE, page)
        } else {
            json_error(StatusCode::SERVICE_UNAVAILABLE, "python_down", reason)
        }
    };
    if bridge.phase() != Phase::Started {
        return down("Python の処理が動いていません。アプリを開き直してください。");
    }

    let mut headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect();
    if shared.via == Via::Window {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("host"));
        headers.push(("Host".into(), parts.uri.host().unwrap_or("app.localhost").to_string()));
    }
    // 入口の確かめ(`gate`)を通ったものだけがここへ来る
    headers = bridge.with_token(headers);
    let reply = match bridge.call(parts.method.as_str(), path, query, headers, body) {
        Ok(reply) => reply,
        Err(reason) => return down(&reason),
    };
    if shared.via == Via::Window && wants_page && (300..400).contains(&reply.status) {
        // **画面の移り先(302 など)は、WebView が独自の宛先ではたどらない**
        // (「Redirecting...」のまま止まった)。移り先へ自分で移るページに替える
        let target = reply
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("/");
        return html(StatusCode::OK, pages::moving_to(target));
    }
    let mut builder = Response::builder().status(reply.status);
    for (k, v) in &reply.headers {
        // 長さと転送の方法は送る側が自分で決める
        if ["content-length", "transfer-encoding", "connection"].iter().any(|n| k.eq_ignore_ascii_case(n)) {
            continue;
        }
        builder = builder.header(k.as_str(), v.as_str());
    }
    builder
        .body(Body::from(reply.body))
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "bad_reply", "応答を組み立てられませんでした"))
}


// ------------------------------------------------------------------
// Rust へ移した区切り(docs/Rust移行台帳.md)
// ------------------------------------------------------------------
/// Python に「確かめだけ」を頼む印(`app/__init__.py` の `_register_rust_gate`)
const RUST_GATE_HEADER: &str = "x-rust-gate";

/// Rust の答えにも、Python(`_register_security` の `_headers`・`_apply_cache_policy`)と同じ頭を付ける
fn flask_reply(status: u16, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-Content-Type-Options", "nosniff")
        .header("X-Frame-Options", "SAMEORIGIN")
        .header("Referrer-Policy", "no-referrer")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::PRAGMA, "no-cache")
        .header(header::EXPIRES, "0")
        .body(Body::from(body))
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "bad_reply", "応答を組み立てられませんでした"))
}

/// 同じ要求に「確かめだけ」の印を付けたもの
fn gate_parts(parts: &axum::http::request::Parts) -> axum::http::request::Parts {
    let mut builder = axum::http::Request::builder().method(parts.method.clone()).uri(parts.uri.clone()).version(parts.version);
    for (k, v) in &parts.headers {
        builder = builder.header(k, v);
    }
    let mut out = builder.body(()).map(|r| r.into_parts().0).unwrap_or_else(|_| axum::http::Request::new(()).into_parts().0);
    out.headers.insert(RUST_GATE_HEADER, axum::http::HeaderValue::from_static("1"));
    out
}

/// 区切りを Rust で答える。Python に戻す設定なら、Python に渡す。
/// 先に Python で確かめ(合言葉・譲ったタブ・権限・操作の記録)を通し、断られたらその答えを返す。
/// `work` が None を返したら(Python と同じにできない入力)、Python に渡す
fn rust_part(shared: &Shared, part: &str, parts: &axum::http::request::Parts, body: &[u8],
             work: impl FnOnce(&axum::http::request::Parts, &[u8]) -> Option<Response>) -> Response {
    rust_part_with(shared, part, parts, body, |parts, body, _context| work(parts, body))
}

/// `rust_part` と同じ。Python が確かめのときに教えたもの(`X-Rust-Context`)も渡す
fn rust_part_with(shared: &Shared, part: &str, parts: &axum::http::request::Parts, body: &[u8],
                  work: impl FnOnce(&axum::http::request::Parts, &[u8], &str) -> Option<Response>) -> Response {
    // この exe の中だけで動くときは、確かめも答えも業務の処理(`pt_app`)が持つ
    if shared.bridge.native() || !crate::switch::rust_on(part) {
        return relay_blocking(shared, parts, body);
    }
    let checked = relay_blocking(shared, &gate_parts(parts), body);
    if checked.status() != StatusCode::NO_CONTENT {
        return checked;
    }
    let context = checked.headers().get("x-rust-context").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    match work(parts, body, &context) {
        Some(reply) => reply,
        None => relay_blocking(shared, parts, body),
    }
}

async fn memo_api(State(shared): State<Shared>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "too_large", crate::bridge::TOO_LARGE_MESSAGE);
    };
    tokio::task::spawn_blocking(move || rust_part(&shared, "業10", &parts, &body, memo_work))
        .await
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "処理できませんでした"))
}

fn memo_work(parts: &axum::http::request::Parts, body: &[u8]) -> Option<Response> {
    use pt_biz::memo_store as m;
    let path = parts.uri.path().strip_prefix("/api/memo/")?;
    let pieces: Vec<&str> = path.split('/').collect();
    let content_type = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let body = m::body_of(content_type, body)?;
    let conn = match pt_biz::local_db::get_connection(&crate::switch::local_db_path()) {
        Ok(c) => c,
        Err(e) => {
            crate::logs::info(&format!("メモ: 手元の DB を開けませんでした: {e}"));
            return Some(json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "手元の DB を開けませんでした"));
        }
    };
    let now = chrono::Local::now().naive_local();
    let backup = |id: i64| crate::memo::read(&id.to_string());
    match m::answer(&conn, parts.method.as_str(), &pieces, &body, &now, &backup) {
        m::Reply::Python => None,
        m::Reply::Json(status, value) => {
            if status == 500 {
                crate::logs::info(&format!("メモ: 思わぬエラー {} {}: {value}", parts.method, parts.uri.path()));
            }
            Some(flask_reply(status, m::flask_json(&value)))
        }
    }
}

// ------------------------------------------------------------------ 業8 倉庫連携
/// まだ Python にある仕事(共有からの取り込み・送り始め)を頼む
struct PythonHooks<'a>(&'a Bridge);

impl pt_biz::warehouse_api::Hooks for PythonHooks<'_> {
    fn catch_up(&self, wait: &str, force: bool) -> serde_json::Value {
        self.0.ask("/api/_rust/catch-up", &json!({"wait": wait, "force": force}), CALL_WAIT).unwrap_or_else(|e| json!({"error": e}))
    }
    fn after_write(&self, note: bool) -> String {
        self.0.ask("/api/_rust/after-write", &json!({"note": note}), CALL_WAIT).ok().and_then(|v| v["note"].as_str().map(str::to_string)).unwrap_or_default()
    }
}

async fn warehouse_api(State(shared): State<Shared>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "too_large", crate::bridge::TOO_LARGE_MESSAGE);
    };
    tokio::task::spawn_blocking(move || {
        let bridge = shared.bridge.clone();
        rust_part_with(&shared, "業8", &parts, &body, |parts, body, context| warehouse_work(&bridge, parts, body, context))
    })
    .await
    .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "処理できませんでした"))
}

fn local_db(what: &str) -> Result<pt_biz::Connection, Response> {
    pt_biz::local_db::get_connection(&crate::switch::local_db_path()).map_err(|e| {
        crate::logs::info(&format!("{what}: 手元の DB を開けませんでした: {e}"));
        json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "手元の DB を開けませんでした")
    })
}

fn warehouse_work(bridge: &Bridge, parts: &axum::http::request::Parts, body: &[u8], context: &str) -> Option<Response> {
    use pt_biz::warehouse_api as w;
    let ctx = w::Ctx::parse(context)?;
    let pieces: Vec<String> = parts.uri.path().trim_start_matches('/').split('/').map(pt_biz::spec_sheet::decode_path).collect();
    let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
    let content_type = parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let body = pt_biz::memo_store::body_of(content_type, body)?;
    let query = pt_biz::pyurl::parse_query(parts.uri.query().unwrap_or(""));
    let conn = match local_db("倉庫連携") {
        Ok(c) => c,
        Err(reply) => return Some(reply),
    };
    let now = chrono::Local::now().naive_local();
    match w::answer(&conn, parts.method.as_str(), &pieces, &query, &body, &ctx, &PythonHooks(bridge), &now, &mut pt_biz::writeback::new_op_id) {
        w::Reply::Python => None,
        w::Reply::Json(status, value) => Some(flask_reply(status, pt_biz::memo_store::flask_json(&value))),
    }
}

/// Python の残りの処理からの頼み(共有への送り・発注の登録・切断依頼)。答えには、出た記録を添える
pub fn do_ask(what: &str, body: &serde_json::Value, tell: &dyn Fn(serde_json::Value)) -> serde_json::Value {
    static GUARDS: std::sync::LazyLock<pt_biz::writeback::Guards> = std::sync::LazyLock::new(Default::default);
    // **共有へ送るのは同時に1本だけ**(同じ PC の中で鍵を取り合わない)
    static SENDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = matches!(what, "write_back" | "guards").then(|| SENDING.lock().unwrap_or_else(|e| e.into_inner()));
    let (got, notes) = pt_biz::log::collect(|| {
        let conn = pt_biz::local_db::get_connection(&crate::switch::local_db_path()).map_err(|e| format!("手元の DB を開けませんでした: {e}"))?;
        match pt_biz::imports::ask(&conn, what, body, tell) {
            Some(got) => got,
            None => match pt_biz::lot_plans::ask(&conn, what, body, &mut pt_biz::writeback::new_op_id) {
                Some(got) => got,
                None => match pt_biz::fit_setting::ask(&conn, what, body, &mut pt_biz::writeback::new_op_id) {
                    Some(got) => got,
                    None => match pt_biz::master_admin::ask(&conn, what, body) {
                        Some(got) => got,
                        None => pt_biz::warehouse_api::ask(&conn, what, body, &GUARDS, &mut pt_biz::writeback::new_op_id),
                    },
                },
            },
        }
    });
    let mut out = got.unwrap_or_else(|e| {
        crate::logs::info(&format!("頼まれた仕事({what})ができませんでした: {e}"));
        json!({"error": e})
    });
    out["_log"] = serde_json::Value::Array(notes);
    crate::logs::info(&format!("頼まれた仕事を済ませました: {what}"));
    out
}

/// 包装仕様書を取りに行く係(プロセスに1つ)
pub fn spec_fetcher() -> &'static pt_biz::spec_sheet::Fetcher {
    static ONE: std::sync::OnceLock<pt_biz::spec_sheet::Fetcher> = std::sync::OnceLock::new();
    ONE.get_or_init(|| {
        let user_config = match std::env::var_os("PACKAGING_TOOL_CONFIG_PATH").filter(|v| !v.is_empty()) {
            Some(p) => std::path::PathBuf::from(p),
            None => config::local_root().join("data").join("user_config.json"),
        };
        pt_biz::spec_sheet::Fetcher::new(pt_biz::spec_sheet::Place {
            cache_dir: config::local_root().join("cache").join("spec"),
            user_config,
            max_bytes: pt_biz::spec_sheet::MAX_BYTES,
        })
    })
}

async fn spec_api(State(shared): State<Shared>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "too_large", crate::bridge::TOO_LARGE_MESSAGE);
    };
    tokio::task::spawn_blocking(move || rust_part(&shared, "業9", &parts, &body, spec_work))
        .await
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "処理できませんでした"))
}

fn spec_work(parts: &axum::http::request::Parts, _body: &[u8]) -> Option<Response> {
    use pt_biz::spec_sheet as s;
    let (no, tail) = s::route_parts(parts.uri.path())?;
    let no = s::decode_path(&no);
    match s::answer(spec_fetcher(), parts.method.as_str(), &no, &tail) {
        s::Reply::Python => None,
        s::Reply::Json(status, value) => Some(flask_reply(status, pt_biz::memo_store::flask_json(&value))),
        s::Reply::Image(bytes, content_type, no) => Response::builder()
            .status(200)
            .header(header::CONTENT_TYPE, content_type)
            .header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy", "default-src 'none'; sandbox")
            .header("Content-Disposition", format!("inline; filename=\"{no}\""))
            .header("X-Frame-Options", "SAMEORIGIN")
            .header("Referrer-Policy", "no-referrer")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::PRAGMA, "no-cache")
            .header(header::EXPIRES, "0")
            .body(Body::from(bytes))
            .ok(),
    }
}

// ------------------------------------------------------------------
// メモの控え(`memo.rs`)
// ------------------------------------------------------------------
async fn memo_backup_read(axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    if !crate::memo::valid_id(&id) {
        return json_error(StatusCode::BAD_REQUEST, "bad_sheet", "シートIDが不正です");
    }
    json_reply(StatusCode::OK, json!({"backup": crate::memo::read(&id)}))
}

/// 本文は JSON(閉じる瞬間の sendBeacon は Content-Type を選べないので、種類は見ない)
async fn memo_backup_write(axum::extract::Path(id): axum::extract::Path<String>, body: axum::body::Bytes) -> Response {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "bad_body", "控えの形が読めません");
    };
    match tokio::task::spawn_blocking(move || crate::memo::write(&id, &v)).await {
        Ok(Ok(())) => json_reply(StatusCode::OK, json!({"ok": true})),
        Ok(Err(why)) => json_error(StatusCode::BAD_REQUEST, "backup_failed", &format!("控えを書けません({why})。")),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "控えを書けませんでした"),
    }
}

async fn memo_backup_import(body: axum::body::Bytes) -> Response {
    let v = serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
    let moved = tokio::task::spawn_blocking(move || crate::memo::import_missing(&v["items"])).await.unwrap_or(0);
    json_reply(StatusCode::OK, json!({"moved": moved}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::Shell;

    fn headers(items: &[(&'static str, &str)]) -> HeaderMap {
        items.iter().map(|(k, v)| (axum::http::HeaderName::from_static(k), v.parse().unwrap())).collect()
    }

    #[test]
    fn 自分の画面からの要求だけ通す() {
        let ok = |items: &[(&'static str, &str)]| allowed(5000, &headers(items)).is_ok();
        assert!(ok(&[("host", "127.0.0.1:5000")]));
        assert!(ok(&[("host", "localhost:5000"), ("origin", "http://localhost:5000")]));
        assert!(!ok(&[]), "Host が無い");
        assert!(!ok(&[("host", "127.0.0.1:5001")]), "ポート違い");
        assert!(!ok(&[("host", "evil.example:5000")]));
        assert!(!ok(&[("host", "127.0.0.1:5000"), ("origin", "http://127.0.0.1:8740")]), "同じPCの別のアプリ");
        assert!(!ok(&[("host", "127.0.0.1:5000"), ("origin", "null")]));
        assert!(ok(&[("host", "127.0.0.1:5000"), ("origin", "null"), ("sec-fetch-site", "same-origin")]));
        assert!(!ok(&[("host", "127.0.0.1:5000"), ("sec-fetch-site", "cross-site")]), "別のサイトの画像・フォーム");
        assert!(ok(&[("host", "127.0.0.1:5000"), ("sec-fetch-site", "none")]), "人がアドレスを打った");
    }

    #[test]
    fn 元の文字に戻す() {
        assert_eq!(percent_decode("css/a%20b.css").as_deref(), Some("css/a b.css"));
        assert_eq!(percent_decode("%E6%A2%B1.png").as_deref(), Some("梱.png"));
        assert_eq!(percent_decode("%ZZ"), None);
        assert_eq!(content_type(Path::new("x/app.CSS")), "text/css; charset=utf-8");
        assert_eq!(content_type(Path::new("font.ttf")), "font/ttf");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 準備中は身元だけ答え_画面には起動していますを出す() {
        let shell = Shell { kind: "browser", port: 5000, diagnostic: false };
        let bridge = Bridge::new(std::path::PathBuf::from("/nowhere"), "secret".into(), shell);
        let router = router(Shared::new(bridge, Via::Browser(5000)));
        let ask = |path: &str| axum::http::Request::builder().uri(path).header("host", "127.0.0.1:5000").body(vec![]).unwrap();
        let reply = answer(router.clone(), ask("/api/health")).await;
        let v: serde_json::Value = serde_json::from_slice(reply.body()).unwrap();
        assert_eq!(v["pid"], std::process::id());
        assert_eq!(v["ready"], false);
        let page = answer(router, ask("/")).await;
        assert_eq!(page.status(), 200);
        assert!(String::from_utf8_lossy(page.body()).contains("起動しています"));
    }
}
