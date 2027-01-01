//! この端末の設定・管理パスワードの照合(土5。元: `packaging_tool/user_settings.py`・`admin_password.py`)。
//!
//! 決まり(Python と同じ):
//! - 設定ファイル(user_config.json)が**読めないときは保存しない**(ほかの設定を消さないように)。読むときは
//!   前に読めた値で続ける。少し待って読み直す(0.2・0.5・1.0 秒)
//! - 書くときは一時ファイルに書いて入れ替える(Windows で一瞬開かれていたら5回まで待つ)。形は indent 2 の JSON
//! - 管理パスワードは pbkdf2(SHA-256・20万回・塩16バイト)で持つ。設定に無ければ既定の値と比べる
//!   (**既定の値はここに書かない**。呼ぶ側が渡す)

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value as J};
use unicode_normalization::UnicodeNormalization;

use crate::{log, pyjson};

const NAME: &str = "packaging_tool.user_settings";
pub const READ_RETRY: [f64; 3] = [0.2, 0.5, 1.0];
pub const KEY_POSITION: &str = "position";
pub const DEFAULT_POSITION: &str = "L-1";
pub const UNSET_LABEL: &str = "未登録";
pub const KEY_THEME: &str = "theme";
pub const THEMES: [&str; 2] = ["light", "dark"];
pub const DEFAULT_BASE_POINTS: [&str; 3] = ["L-1", "HVC", "LVC"];
pub const HIDDEN_IN_LOG: [&str; 1] = ["admin_password"];

#[derive(Debug, Clone, PartialEq)]
pub struct Unreadable {
    pub message: String,
    /// 中身が壊れている(読めたが JSON・設定の形でない)
    pub broken: bool,
}

pub struct UserSettings {
    pub path: PathBuf,
    /// 読み直すまでに待つ秒(試験では 0)
    pub retry: Vec<f64>,
    last_good: Mutex<Map<String, J>>,
}

impl UserSettings {
    pub fn new(path: &Path) -> Self {
        Self { path: path.to_path_buf(), retry: READ_RETRY.to_vec(), last_good: Mutex::new(Map::new()) }
    }

    fn read_once(&self) -> Result<Map<String, J>, Unreadable> {
        let raw = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(e) => return Err(Unreadable { message: format!("{} を読めません: {e}", self.path.display()), broken: false }),
        };
        let text = match std::str::from_utf8(&raw) {
            Ok(t) => t.trim_start_matches('\u{feff}').to_string(),
            Err(e) => return Err(Unreadable { message: format!("{} の中身を読めません: {e}", self.path.display()), broken: true }),
        };
        match pyjson::loads(&text) {
            Ok(J::Object(m)) => Ok(m),
            Ok(_) => Err(Unreadable { message: format!("{} の中身が設定の形ではありません", self.path.display()), broken: true }),
            Err(e) => Err(Unreadable { message: format!("{} の中身を読めません: {e}", self.path.display()), broken: true }),
        }
    }

    fn read(&self, retry: bool) -> Result<Map<String, J>, Unreadable> {
        let delays: Vec<f64> = if retry { self.retry.clone() } else { Vec::new() };
        let mut last = None;
        for (i, wait) in std::iter::once(0.0).chain(delays.iter().copied()).enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_secs_f64(wait));
            }
            match self.read_once() {
                Ok(m) => return Ok(m),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap())
    }

    pub fn load_all_strict(&self) -> Result<Map<String, J>, Unreadable> {
        let data = self.read(true)?;
        *self.last_good.lock().unwrap_or_else(|e| e.into_inner()) = data.clone();
        Ok(data)
    }

    /// 読めなければ前に読めた値
    pub fn load_all(&self) -> Map<String, J> {
        match self.read(false) {
            Ok(data) => {
                *self.last_good.lock().unwrap_or_else(|e| e.into_inner()) = data.clone();
                data
            }
            Err(e) => {
                log::warn(NAME, &format!("設定ファイルを読めません(前に読めた値で続けます。保存はしません): {}", e.message));
                self.last_good.lock().unwrap_or_else(|e| e.into_inner()).clone()
            }
        }
    }

    pub fn readable(&self, retry: bool) -> (bool, String) {
        match self.read(retry) {
            Ok(_) => (true, String::new()),
            Err(e) => (false, e.message),
        }
    }

    /// ("ok" | "broken" | "unreadable", 理由)
    pub fn state(&self) -> (&'static str, String) {
        match self.read(false) {
            Ok(_) => ("ok", String::new()),
            Err(e) => (if e.broken { "broken" } else { "unreadable" }, e.message),
        }
    }

    pub fn get(&self, key: &str) -> Option<J> {
        self.load_all().get(key).cloned()
    }

    fn write(&self, data: &Map<String, J>) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let name = self.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = self.path.with_file_name(format!("{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, pyjson::dumps_indent(&J::Object(data.clone()), 2))?;
        for attempt in 0..5u64 {
            match std::fs::rename(&tmp, &self.path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                    std::thread::sleep(Duration::from_millis(100 * (attempt + 1)));
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// 1つ保存する。**読めなければ保存しない**
    pub fn save(&self, key: &str, value: J) -> bool {
        let mut data = match self.read(true) {
            Ok(d) => d,
            Err(e) => {
                log::keep(NAME, "設定を保存できない", &format!("設定を保存しませんでした(設定ファイルを読めないため。ほかの設定を消さないように): {key} {}", e.message));
                return false;
            }
        };
        data.insert(key.into(), value.clone());
        if let Err(e) = self.write(&data) {
            log::warn(NAME, &format!("設定ファイルに書けませんでした: {e}"));
            return false;
        }
        *self.last_good.lock().unwrap_or_else(|e| e.into_inner()) = data;
        let shown = if HIDDEN_IN_LOG.contains(&key) { "(伏せます)".into() } else { pyjson::py_str(&value) };
        log::info(NAME, &format!("設定を保存しました: {key}={shown}"));
        true
    }

    pub fn get_position(&self, default: &str) -> String {
        match self.get(KEY_POSITION) {
            Some(J::String(s)) if !s.is_empty() => canonical_position(&s),
            _ => default.into(),
        }
    }

    pub fn get_position_label(&self) -> String {
        self.get_position(UNSET_LABEL)
    }

    pub fn get_theme(&self) -> String {
        match self.get(KEY_THEME) {
            Some(J::String(s)) if THEMES.contains(&s.as_str()) => s,
            _ => String::new(),
        }
    }

    pub fn set_theme(&self, value: &str) -> bool {
        self.save(KEY_THEME, J::String(if THEMES.contains(&value) { value.into() } else { String::new() }))
    }

    pub fn is_position_set(&self) -> bool {
        self.get(KEY_POSITION).is_some_and(|v| crate::logs::truthy(&v))
    }
}

/// 拠点名の突き合わせの形(`floor_plan._base_key`: NFKC・区切りを除く・大文字)
pub fn base_key(name: &str) -> String {
    let mut t: String = name.nfkc().collect();
    for ch in ['-', 'ー', '‐', '−', '_', ' ', '\u{3000}'] {
        t = t.replace(ch, "");
    }
    t.to_uppercase()
}

/// 既定の拠点と同じものは、既定の書き方にそろえる(L1 → L-1)
pub fn canonical_position(value: &str) -> String {
    let key = base_key(value);
    DEFAULT_BASE_POINTS.iter().find(|d| base_key(d) == key).map_or(value.to_string(), |d| d.to_string())
}

// ------------------------------------------------------------------ 管理パスワード
pub const KEY: &str = "admin_password";
pub const SCHEME: &str = "pbkdf2";
pub const ITERATIONS: u32 = 200_000;
pub const SALT_BYTES: usize = 16;
pub const MIN_LENGTH: usize = 4;

/// 保存する形 `pbkdf2$<回数>$<塩 base64>$<結果 base64>`
pub fn encode(password: &str, salt: &[u8], iterations: u32) -> String {
    use base64::Engine;
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), salt, iterations, &mut out);
    let b = base64::engine::general_purpose::STANDARD;
    format!("{SCHEME}${iterations}${}${}", b.encode(salt), b.encode(out))
}

pub fn matches(password: &str, stored: &str) -> bool {
    use base64::Engine;
    let parts: Vec<&str> = stored.split('$').collect();
    let [scheme, iterations, salt, _] = parts[..] else { return false };
    if scheme != SCHEME {
        return false;
    }
    // Python の int() は前後の空白・`_` も読む
    let Some(n) = crate::pynum::py_float(iterations).filter(|_| !iterations.contains(['.', 'e', 'E']) && !iterations.to_lowercase().contains("inf") && !iterations.to_lowercase().contains("nan")) else { return false };
    if n < 1.0 || n > u32::MAX as f64 {
        return false;
    }
    let Ok(salt) = base64::engine::general_purpose::STANDARD.decode(salt) else { return false };
    constant_eq(encode(password, &salt, n as u32).as_bytes(), stored.as_bytes())
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Debug, Clone, PartialEq)]
pub struct PwResult {
    pub ok: bool,
    pub message: String,
    pub reason: String,
}

fn pw(ok: bool, message: &str, reason: &str) -> PwResult {
    PwResult { ok, message: message.into(), reason: reason.into() }
}

pub struct AdminPassword<'a> {
    pub settings: &'a UserSettings,
    /// 設定に無いときに比べる既定の値(呼ぶ側が渡す。コードに書かない)
    pub default: String,
}

impl AdminPassword<'_> {
    fn stored(&self) -> Option<String> {
        match self.settings.get(KEY) {
            Some(J::String(s)) if !crate::pynum::strip(&s).is_empty() => Some(s),
            _ => None,
        }
    }

    pub fn is_custom(&self) -> bool {
        self.stored().is_some()
    }

    pub fn verify(&self, password: &str) -> bool {
        if let Some(stored) = self.stored() {
            return matches(password, &stored);
        }
        let (ok, why) = self.settings.readable(true);
        if !ok {
            log::warn("packaging_tool.admin_password", &format!("管理者パスワードを確かめられません(設定ファイルを読めない): {why}"));
            return false;
        }
        // 配る一式の既定は、値ではなく確かめられる形(`encode`)で持つ
        if self.default.starts_with("pbkdf2$") {
            return matches(password, &self.default);
        }
        constant_eq(password.as_bytes(), self.default.as_bytes())
    }

    pub fn change(&self, current: &str, new: &str, confirm: &str, salt: &[u8]) -> PwResult {
        if !self.verify(current) {
            return pw(false, "いまのパスワードが違います。", "wrong_password");
        }
        if new.chars().count() < MIN_LENGTH {
            return pw(false, &format!("新しいパスワードは{MIN_LENGTH}文字以上にしてください。"), "too_short");
        }
        if new != confirm {
            return pw(false, "確認用と一致しません。", "mismatch");
        }
        if self.verify(new) {
            return pw(false, "いまと同じパスワードです。", "same");
        }
        if !self.settings.save(KEY, J::String(encode(new, salt, ITERATIONS))) {
            return pw(false, "設定ファイルに書けなかったので、変えていません。", "wrong_password");
        }
        pw(true, "管理者パスワードを変えました。", "")
    }

    pub fn reset(&self, current: &str) -> PwResult {
        if !self.verify(current) {
            return pw(false, "いまのパスワードが違います。", "wrong_password");
        }
        if !self.settings.save(KEY, J::String(String::new())) {
            return pw(false, "設定ファイルに書けなかったので、戻していません。", "wrong_password");
        }
        pw(true, "既定のパスワードに戻しました。", "")
    }
}
