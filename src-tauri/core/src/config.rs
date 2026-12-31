//! アプリの置き場所・固有値(config/app.json)・この端末のローカル領域。
//! 決め方は Python の `packaging_tool/app_config.py` と同じ。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;

fn env_text(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// アプリ一式のフォルダ(`bridge.py` がある所)。
///
/// 配るときは exe をフォルダの直下に置く。開発中は `src-tauri/target/...` から
/// 動くので、上へたどって探す。`PACKAGING_TOOL_ROOT` で指定もできる。
pub fn app_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(root) = env_text("PACKAGING_TOOL_ROOT") {
            return PathBuf::from(root);
        }
        let exe = std::env::current_exe().unwrap_or_default();
        let start = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut dir = start.clone();
        // 新しい cargo は試験の実行ファイルを target/debug/build/<名前>/<印>/out の下に置く
        for _ in 0..12 {
            if dir.join("bridge.py").is_file() {
                return dir;
            }
            match dir.parent() {
                Some(parent) => dir = parent.to_path_buf(),
                None => break,
            }
        }
        start
    })
}

fn read_json(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok())
        .unwrap_or(Value::Null)
}

pub(crate) fn conf() -> &'static Value {
    static CONF: OnceLock<Value> = OnceLock::new();
    CONF.get_or_init(|| read_json(&app_root().join("config").join("app.json")))
}

fn conf_text(key: &str, fallback: &str) -> String {
    conf()[key].as_str().map(str::trim).filter(|v| !v.is_empty()).unwrap_or(fallback).to_string()
}

pub fn app_id() -> String {
    conf_text("app_id", "nlm.packaging-tool")
}

pub fn display_name() -> String {
    conf_text("display_name", "梱包資材総合ツール")
}

/// 版(config/app.json)。読めなければ外枠を組んだときの版
pub fn version() -> String {
    conf_text("version", env!("CARGO_PKG_VERSION"))
}

/// 入れ替えたあと、古いまま動いているものを見分ける印(このアプリは版が1つだけ)
pub fn version_set() -> String {
    format!("app={}", version())
}

/// この端末のローカル領域(Python の `app_config.local_root()` と同じ決め方)
pub fn local_root() -> PathBuf {
    if let Some(dir) = env_text("PACKAGING_TOOL_LOCAL_DIR") {
        return PathBuf::from(dir);
    }
    let name = conf_text("local_dir_name", "PackagingTool");
    if let Some(base) = env_text("LOCALAPPDATA").or_else(|| env_text("XDG_DATA_HOME")) {
        return PathBuf::from(base).join(name);
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local").join("share").join(name)
}

/// 試し・試験の置き場所で動いているか(ふだんの置き場所のものと並べて動かしてよい)
pub fn separate_place() -> bool {
    env_text("PACKAGING_TOOL_LOCAL_DIR").is_some()
}

pub fn runtime_dir() -> PathBuf {
    let dir = local_root().join("runtime");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 起動できないときに案内するログの場所(Python が答えられないとき用)
pub fn log_hint() -> String {
    local_root().join("logs").display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 本物の設定を読む() {
        // 試験はリポジトリの中で動くので、上へたどって本物の設定を読む
        assert!(app_root().join("bridge.py").is_file(), "{}", app_root().display());
        assert_eq!(app_id(), "nlm.packaging-tool");
        assert!(version().contains('.'));
        assert_eq!(version_set(), format!("app={}", version()));
    }
}
