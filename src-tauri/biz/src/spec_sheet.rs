//! 業9 包装仕様書の図面(元: `packaging_tool/spec_sheet.py` と `app/routes/spec_sheet.py`)。
//!
//! 取得先 URL のひな形(設定の `spec_sheet_url`)の `{no}` に包装仕様NOを入れて取りに行き、
//! 手元(`<ローカル領域>\cache\spec\<NO>.bin` と `.json`)に置く。置き場所と書き方は Python と同じ。
//! 取りに行っている最中・失敗したもの(3分は叩き直さない)はこの係(`Fetcher`)が覚える。
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value as J};

use crate::log;
use crate::pyjson;
use crate::pyurl::{self, UrlFail};

const NAME: &str = "packaging_tool.spec_sheet";
pub const PLACEHOLDER: &str = "{no}";
pub const TIMEOUT_SEC: u64 = 15;
pub const MAX_BYTES: usize = 20 * 1024 * 1024;
pub const CACHE_TTL_SEC: f64 = 24.0 * 60.0 * 60.0;
pub const FAILED_TTL_SEC: f64 = 3.0 * 60.0;
pub const STATE_UNSET: &str = "unset";
pub const STATE_LOADING: &str = "loading";
pub const STATE_READY: &str = "ready";
pub const STATE_ERROR: &str = "error";
pub const UNSET_MESSAGE: &str = "包装仕様書の取得先URLが未設定です。設定画面で設定すると、ここに図面が出ます";
pub const KEY_SPEC_SHEET_URL: &str = "spec_sheet_url";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Status {
    pub no: String,
    pub state: String,
    pub message: String,
    pub content_type: String,
    pub size: i64,
    pub fetched_at: f64,
    pub source_url: String,
}

impl Status {
    fn new(no: &str, state: &str, message: &str) -> Self {
        Status { no: no.into(), state: state.into(), message: message.into(), ..Default::default() }
    }
    pub fn ready(&self) -> bool {
        self.state == STATE_READY
    }
    pub fn to_dict(&self) -> J {
        json!({"no": self.no, "state": self.state, "message": self.message, "content_type": self.content_type,
               "size": self.size, "fetched_at": self.fetched_at, "source_url": self.source_url,
               "image_url": if self.ready() { format!("/api/spec-sheet/{}/image", self.no) } else { String::new() }})
    }
}

/// `[0-9A-Za-z]{1,12}`
/// 取得先URLの書き方で困るところ(無ければ空)
pub fn template_problem(template: &str) -> String {
    let t = crate::pynum::strip(template);
    let low = t.to_lowercase();
    if t.is_empty() {
        String::new()
    } else if !low.starts_with("http://") && !low.starts_with("https://") {
        "http:// または https:// で始めてください".into()
    } else if !t.contains(PLACEHOLDER) {
        format!("包装仕様NOの位置に {PLACEHOLDER} を入れてください")
    } else {
        String::new()
    }
}

pub fn is_valid_no(no: &str) -> bool {
    (1..=12).contains(&no.len()) && no.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn build_url(template: &str, no: &str) -> String {
    template.replace(PLACEHOLDER, no)
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// 置き場所と設定(呼ぶ側が決める)
#[derive(Clone, Debug)]
pub struct Place {
    pub cache_dir: PathBuf,
    pub user_config: PathBuf,
    /// 試験で小さくする(ふだんは MAX_BYTES)
    pub max_bytes: usize,
}

impl Place {
    fn paths(&self, no: &str) -> (PathBuf, PathBuf) {
        (self.cache_dir.join(format!("{no}.bin")), self.cache_dir.join(format!("{no}.json")))
    }

    pub fn url_template(&self) -> String {
        match crate::settings::UserSettings::new(&self.user_config).get(KEY_SPEC_SHEET_URL) {
            Some(J::String(s)) => crate::pynum::strip(&s).to_string(),
            _ => String::new(),
        }
    }

    fn read_meta(&self, no: &str) -> Option<Map<String, J>> {
        let (body, meta) = self.paths(no);
        if !(body.exists() && meta.exists()) {
            return None;
        }
        let text = std::fs::read_to_string(&meta).ok()?;
        match pyjson::loads(&text) {
            Ok(J::Object(m)) => Some(m),
            _ => None,
        }
    }

    fn write(&self, no: &str, payload: &[u8], content_type: &str, source_url: &str) -> std::io::Result<()> {
        let (body, meta) = self.paths(no);
        std::fs::create_dir_all(&self.cache_dir)?;
        let tmp = body.with_extension("part");
        std::fs::write(&tmp, payload)?;
        std::fs::rename(&tmp, &body)?;
        let mut m = Map::new();
        m.insert("content_type".into(), json!(content_type));
        m.insert("size".into(), json!(payload.len()));
        m.insert("fetched_at".into(), json!(now()));
        m.insert("source_url".into(), json!(source_url));
        std::fs::write(&meta, pyjson::dumps(&J::Object(m)))
    }

    /// (中身, Content-Type)。無ければ None
    pub fn read_cached(&self, no: &str) -> Option<(Vec<u8>, String)> {
        let meta = self.read_meta(no)?;
        let (body, _) = self.paths(no);
        let bytes = std::fs::read(body).ok()?;
        Some((bytes, text_of(meta.get("content_type"))))
    }

    pub fn clear(&self, no: &str) {
        let (a, b) = self.paths(no);
        let _ = std::fs::remove_file(a);
        let _ = std::fs::remove_file(b);
    }
}

/// `str(値 or "")`
fn text_of(v: Option<&J>) -> String {
    match v {
        None | Some(J::Null) | Some(J::Bool(false)) => String::new(),
        Some(J::String(s)) => s.clone(),
        Some(J::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(other) => pyjson::py_str_plain(other),
    }
}

fn num_of(v: Option<&J>) -> f64 {
    match v {
        Some(J::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(J::String(s)) => crate::pynum::py_float(s).unwrap_or(0.0),
        Some(J::Bool(b)) => *b as i64 as f64,
        _ => 0.0,
    }
}

fn is_stale(meta: &Map<String, J>) -> bool {
    now() - num_of(meta.get("fetched_at")) > CACHE_TTL_SEC
}

/// 失敗の理由を、現場が次に何をすればよいか分かる言葉にする(`_describe`)
fn describe(fail: &UrlFail, url: &str) -> String {
    match fail {
        UrlFail::Http(code) if *code == 401 || *code == 403 => {
            format!("閲覧システムに拒否されました (HTTP {code})。ブラウザで一度ログインしてから、もう一度試してください")
        }
        UrlFail::Http(404) => "その包装仕様NOの図面が見つかりません (HTTP 404)。取得先URLの形が違う可能性もあります".into(),
        UrlFail::Http(code) => format!("閲覧システムがエラーを返しました (HTTP {code})"),
        UrlFail::Url(reason) => format!("閲覧システムに接続できません ({reason})。{url}"),
        UrlFail::Other(text) => format!("取得に失敗しました: {text}"),
    }
}

/// 1件取りに行く(呼んだスレッドを止める)
pub fn fetch(place: &Place, no: &str, template: &str) -> Status {
    let url = build_url(template, no);
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Status { source_url: url, ..Status::new(no, STATE_ERROR, "取得先URLは http:// または https:// で始めてください") };
    }
    let got = match pyurl::get(&url, Duration::from_secs(TIMEOUT_SEC), place.max_bytes + 1) {
        Ok(g) => g,
        Err(fail) => {
            log::warn(NAME, &format!("包装仕様書を取得できませんでした: {no} ({fail:?})"));
            return Status { source_url: url.clone(), ..Status::new(no, STATE_ERROR, &describe(&fail, &url)) };
        }
    };
    let content_type = got.content_type.split(';').next().unwrap_or("").trim().to_string();
    if got.body.len() > place.max_bytes {
        let mb = place.max_bytes / 1024 / 1024;
        return Status { source_url: url, ..Status::new(no, STATE_ERROR, &format!("図面が大きすぎます({mb}MB超)。取得先URLが図面以外を指している可能性があります")) };
    }
    if !(content_type.starts_with("image/") || content_type.starts_with("application/pdf")) {
        let what = if content_type.is_empty() { "不明な形式" } else { &content_type };
        return Status { source_url: url, ..Status::new(no, STATE_ERROR, &format!("図面ではなく {what} が返りました。取得先URLは画面ではなく**画像を返すアドレス**を指定してください")) };
    }
    if let Err(e) = place.write(no, &got.body, &content_type, &url) {
        return Status { source_url: url, ..Status::new(no, STATE_ERROR, &format!("取得に失敗しました: {e}")) };
    }
    log::info(NAME, &format!("包装仕様書を取得しました: {no} ({content_type}, {} bytes)", got.body.len()));
    Status { no: no.into(), state: STATE_READY.into(), message: String::new(), content_type, size: got.body.len() as i64, fetched_at: now(), source_url: url }
}

#[derive(Default)]
struct Memory {
    running: HashSet<String>,
    failed: HashMap<String, (f64, Status)>,
}

/// 裏で取りに行く係。プロセスに1つ
#[derive(Clone)]
pub struct Fetcher {
    place: Place,
    memory: Arc<Mutex<Memory>>,
}

impl Fetcher {
    pub fn new(place: Place) -> Self {
        Fetcher { place, memory: Arc::default() }
    }

    pub fn place(&self) -> &Place {
        &self.place
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self, no: &str) -> Status {
        if self.place.url_template().is_empty() {
            return Status::new(no, STATE_UNSET, UNSET_MESSAGE);
        }
        if let Some(meta) = self.place.read_meta(no) {
            return Status { no: no.into(), state: STATE_READY.into(), message: String::new(), content_type: text_of(meta.get("content_type")),
                            size: num_of(meta.get("size")).trunc() as i64, fetched_at: num_of(meta.get("fetched_at")), source_url: text_of(meta.get("source_url")) };
        }
        let m = self.lock();
        if m.running.contains(no) {
            return Status::new(no, STATE_LOADING, "図面を取得しています");
        }
        if let Some((_, s)) = m.failed.get(no) {
            return s.clone();
        }
        Status::new(no, STATE_LOADING, "図面を取得しています")
    }

    /// 裏で取り始める。始めたら true(手元にある・走っている・3分以内に失敗した、なら始めない)
    pub fn prefetch(&self, no: &str) -> bool {
        let template = self.place.url_template();
        if template.is_empty() || !is_valid_no(no) {
            return false;
        }
        if let Some(meta) = self.place.read_meta(no) {
            if !is_stale(&meta) {
                return false;
            }
        }
        {
            let mut m = self.lock();
            if m.running.contains(no) {
                return false;
            }
            if let Some((at, _)) = m.failed.get(no) {
                if now() - at < FAILED_TTL_SEC {
                    return false;
                }
            }
            m.failed.remove(no);
            m.running.insert(no.to_string());
        }
        let me = self.clone();
        let no = no.to_string();
        std::thread::Builder::new()
            .name(format!("spec-{no}"))
            .spawn(move || {
                let result = fetch(&me.place, &no, &template);
                let mut m = me.lock();
                m.running.remove(&no);
                if result.state == STATE_ERROR {
                    m.failed.insert(no, (now(), result));
                }
            })
            .is_ok()
    }

    /// 手元のものを捨てて取り直す(「再取得」)
    pub fn refresh(&self, no: &str) -> bool {
        self.place.clear(no);
        self.lock().failed.remove(no);
        self.prefetch(no)
    }

    /// 走っているものが無くなるまで待つ(試験用)
    pub fn wait_idle(&self, limit: Duration) {
        let end = std::time::Instant::now() + limit;
        while !self.lock().running.is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// 答え
pub enum Reply {
    Json(u16, J),
    Image(Vec<u8>, String, String),
    Python,
}

fn bad_no(no: &str) -> Reply {
    Reply::Json(400, json!({"error": {"code": "bad_no", "message": format!("包装仕様NOの形が正しくありません: {no}")}}))
}

/// `/api/spec-sheet/<no>[/refresh|/image]` に答える。`no` は経路から取り出したもの(URL の %xx は戻してある)
pub fn answer(fetcher: &Fetcher, method: &str, no: &str, tail: &str) -> Reply {
    match (method, tail) {
        ("GET", "") => {
            if !is_valid_no(no) {
                return bad_no(no);
            }
            fetcher.prefetch(no);
            Reply::Json(200, fetcher.status(no).to_dict())
        }
        ("POST", "refresh") => {
            if !is_valid_no(no) {
                return bad_no(no);
            }
            fetcher.refresh(no);
            Reply::Json(200, fetcher.status(no).to_dict())
        }
        ("GET", "image") => {
            if !is_valid_no(no) {
                return bad_no(no);
            }
            match fetcher.place().read_cached(no) {
                None => Reply::Json(404, json!({"error": {"code": "not_ready", "message": "図面がまだ手元にありません"}})),
                Some((bytes, ct)) => Reply::Image(bytes, if ct.is_empty() { "application/octet-stream".into() } else { ct }, no.to_string()),
            }
        }
        _ => Reply::Python,
    }
}

/// 経路の `<no>` の部分(Flask の既定の変換と同じく `/` を含まない1区切り)
pub fn route_parts(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/api/spec-sheet/")?;
    let mut it = rest.split('/');
    let no = it.next()?.to_string();
    let tail = it.next().unwrap_or("").to_string();
    if it.next().is_some() || no.is_empty() || (rest.contains('/') && tail.is_empty()) {
        return None;
    }
    Some((no, tail))
}

/// 経路の `%xx` を戻す(Flask と同じく UTF-8。読めない並びは置き換え文字)
pub fn decode_path(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
