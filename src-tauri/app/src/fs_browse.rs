//! フォルダを選ぶ小窓に出す一覧(元: `presenters/fs_browse.py`)
use std::path::{Path, PathBuf};

use pt_biz::source_db::{py_suffix, SUFFIXES};
use pt_biz::{log, pynum::strip};
use serde_json::{json, Value as J};

use crate::sites::resolve;

const MAX: usize = 300;
const ACCESS: [&str; 2] = [".accdb", ".mdb"];

fn entry(name: &str, path: &Path, is_dir: bool) -> J {
    json!({"name": name, "path": path.display().to_string(), "is_dir": is_dir})
}
fn roots() -> Vec<J> {
    if cfg!(windows) {
        return ('A'..='Z').map(|c| (c, PathBuf::from(format!("{c}:\\")))).filter(|(_, p)| p.exists()).map(|(c, p)| entry(&format!("{c}:"), &p, true)).collect();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    [Some(PathBuf::from("/")), home].into_iter().flatten().map(|p| entry(&p.display().to_string(), &p, true)).collect()
}
/// `text` のフォルダの中身。`access` なら Access のファイルも出す
pub fn browse(base: &Path, text: &str, access: bool) -> J {
    let mut v = json!({"path": text, "parent": "", "exists": false, "readable": false, "message": "", "dirs": [], "files": [], "truncated": false, "roots": roots(), "relative_to": "", "picked": ""});
    let say = |mut v: J, m: String| {
        v["message"] = json!(m);
        v
    };
    let Some(mut path) = resolve(base, text) else { return say(v, "フォルダを選んでください。".into()) };
    let bare = strip(text).trim_matches('"');
    if !Path::new(bare).is_absolute() && !bare.starts_with('~') {
        v["relative_to"] = json!(base.display().to_string());
    }
    if path.exists() && !path.is_dir() {
        v["picked"] = json!(path.file_name().unwrap_or_default().to_string_lossy());
        path.pop();
    }
    v["path"] = json!(path.display().to_string());
    v["parent"] = json!(path.parent().map_or(String::new(), |p| p.display().to_string()));
    if !path.exists() {
        return say(v, "そのフォルダはこのPCから見えません。".into());
    }
    v["exists"] = json!(true);
    let mut names: Vec<(String, PathBuf)> = match std::fs::read_dir(&path) {
        Ok(list) => list.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect(),
        Err(x) => {
            log::info("packaging_tool.presenters.fs_browse", &format!("フォルダを読めません({}): {x}", path.display()));
            return say(v, format!("このフォルダを読めません({x})。"));
        }
    };
    v["readable"] = json!(true);
    names.sort_by_key(|n| n.0.to_lowercase());
    let (mut dirs, mut files, mut cut) = (vec![], vec![], false);
    for (name, p) in names {
        if dirs.len() + files.len() >= MAX {
            cut = true;
            break;
        }
        let ext = py_suffix(&name).to_lowercase();
        if p.is_dir() {
            dirs.push(entry(&name, &p, true));
        } else if SUFFIXES.contains(&ext.as_str()) || access && ACCESS.contains(&ext.as_str()) {
            files.push(entry(&name, &p, false));
        }
    }
    let mut message = if !files.is_empty() { format!("取り込み元ファイル {} 件が見つかりました。", files.len()) } else if dirs.is_empty() { "このフォルダは空です。".into() } else { String::new() };
    if cut {
        message += &format!("(先頭 {MAX} 件まで表示しています)");
    }
    (v["dirs"], v["files"], v["truncated"]) = (json!(dirs), json!(files), json!(cut));
    say(v, message)
}
