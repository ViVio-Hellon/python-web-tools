//! 取り込み元のファイルの選び方(土2。元: `packaging_tool/sync_sources.py`)。
//!
//! - 梱包資材マスタは決まった名前を探し、無ければ**候補が1つのときだけ**それを使う(推し量って選ばない)
//! - 候補から外すもの: 仕掛台帳(SIKA…)・看板・パレット閾値・書きかけ(.pending_)・控え(.bak-・.bak_)・.tmp
//! - 中身が変わったかは、大きさと更新時刻(ns)で見る

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::log;
use crate::source_db::{self, file_name, py_suffix, stem_of};

const NAME: &str = "packaging_tool.sync_sources";

/// 取り込み元の名前(Python は `config` の値)
#[derive(Debug, Clone)]
pub struct Names {
    pub material: String,
    pub kanban: String,
    pub threshold: String,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            material: "梱包資材マスタ.sqlite3".into(),
            kanban: "看板マスタ.sqlite3".into(),
            threshold: "PalletThresholdMaster.sqlite3".into(),
        }
    }
}

pub fn material_candidates(dir: &Path, names: &Names) -> Vec<PathBuf> {
    let known: HashSet<String> = [stem_of(&names.kanban), stem_of(&names.threshold)].into();
    source_db::list_source_files(dir)
        .into_iter()
        .filter(|f| {
            let name = file_name(f);
            let stem = stem_of(&name);
            !stem.to_uppercase().starts_with("SIKA")
                && !known.contains(&stem)
                && !name.contains(".pending_")
                && !name.contains(".bak-")
                && !name.contains(".bak_")
                && !name.ends_with(".tmp")
        })
        .collect()
}

pub fn find_material_db(dir: &Path, names: &Names) -> Option<PathBuf> {
    if let Some(named) = source_db::find(dir, &[&names.material]) {
        return Some(named);
    }
    source_db::listing_of(dir)?;
    let found = material_candidates(dir, names);
    if found.len() == 1 {
        log::info(NAME, &format!("梱包資材マスタとして {} を使います(既定の名前のファイルが無いため)", file_name(&found[0])));
        return found.into_iter().next();
    }
    if !found.is_empty() {
        let list: Vec<String> = found.iter().map(|f| file_name(f)).collect();
        log::warn(NAME, &format!("梱包資材マスタを決められません。候補が {} 個あります: {}", found.len(), list.join(", ")));
    }
    None
}

pub fn material_db_missing_why(dir: &Path, names: &Names) -> String {
    let found = material_candidates(dir, names);
    let stem = stem_of(&names.material);
    if found.len() > 1 {
        let list: Vec<String> = found.iter().map(|f| file_name(f)).collect();
        return format!(
            "梱包資材マスタを決められません。{} に {stem}.sqlite3 が無く、sqlite3 が {} 個あります({})。\
             使うファイルの名前を {stem}.sqlite3 にしてください(関係の無いファイルに書かないよう、推し量って選びません)。",
            dir.display(), found.len(), list.join("、"));
    }
    format!("梱包資材マスタが見つかりません({})。「取り込み元」で置き場所を確かめてください。", dir.display())
}

pub fn where_written(path: Option<&Path>, names: &Names) -> String {
    let Some(path) = path else { return String::new() };
    let mut said = format!("書き先のファイル: {}", path.display());
    let stem = stem_of(&names.material);
    if stem_of(&file_name(path)) != stem {
        said += &format!("(フォルダに {stem}.sqlite3 が無いので、このファイルを梱包資材マスタとして使っています)");
    }
    let me = file_name(path);
    let others: Vec<String> = path
        .parent()
        .map(|d| material_candidates(d, names))
        .unwrap_or_default()
        .iter()
        .map(|f| file_name(f))
        .filter(|n| *n != me)
        .collect();
    if !others.is_empty() {
        said += &format!("。同じフォルダのほかのファイル({})には書いていません", others.join("、"));
    }
    said
}

/// 第2パスに無くてよい列(`SECOND_NOT_NEEDED`)
pub const SECOND_NOT_NEEDED: [&str; 4] = ["BOX実績_板厚", "BOX実績_板幅", "BOX実績_板丈", "検査番号"];

/// 第2パスの取り込み元に無い列。`wanted` は取り込み定義の元の列の並び、`may_lack` は無くてよい列。
/// 列を読めない・1つも無いときは空(Python と同じく、ここでは止めない)
pub fn second_missing_columns(have: &[String], wanted: &[String], may_lack: &[String]) -> Vec<String> {
    if have.is_empty() {
        return Vec::new();
    }
    let have: HashSet<&str> = have.iter().map(String::as_str).collect();
    let lack: HashSet<&str> = may_lack.iter().map(String::as_str).chain(SECOND_NOT_NEEDED).collect();
    wanted.iter().filter(|s| !have.contains(s.as_str()) && !lack.contains(s.as_str())).cloned().collect()
}

/// フォルダの様子を1行で(設定画面の「いまの状態」)
pub fn describe_dir(base: &Path, wanted: &[&str]) -> String {
    let names = match std::fs::read_dir(base) {
        Ok(r) => r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return format!("{}: フォルダがありません", base.display()),
        Err(e) => return format!("{}: フォルダを開けません({e})", base.display()),
    };
    let mut files: Vec<String> = names.into_iter().filter(|n| source_db::SUFFIXES.contains(&py_suffix(n).to_lowercase().as_str())).collect();
    files.sort();
    let want: HashSet<String> = wanted.iter().map(|w| stem_of(w).to_lowercase()).collect();
    let hits: Vec<&String> = files.iter().filter(|n| want.contains(&stem_of(n).to_lowercase())).collect();
    if !hits.is_empty() {
        let hits: Vec<&str> = hits.iter().map(|s| s.as_str()).collect();
        return format!("{}: {} が見えています", base.display(), hits.join(", "));
    }
    let mut shown = files.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
    if files.len() > 8 {
        shown += " …";
    }
    format!("{}: 開けましたが該当するファイルがありません(ある取り込み元: {})", base.display(), if shown.is_empty() { "なし".into() } else { shown })
}

pub type Stamp = (u64, i128);

pub fn source_stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    let ns = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as i128).ok()?;
    Some((m.len(), ns))
}

static LAST: std::sync::LazyLock<Mutex<HashMap<String, Stamp>>> = std::sync::LazyLock::new(Mutex::default);

pub fn note_source_read(path: &Path) {
    if let Some(s) = source_stamp(path) {
        LAST.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_string_lossy().into_owned(), s);
    }
}

/// 前に読んでから変わったか。届かないときは「変わっていない」(見に行けない)
pub fn source_changed(path: &Path) -> bool {
    let Some(s) = source_stamp(path) else { return false };
    LAST.lock().unwrap_or_else(|e| e.into_inner()).get(path.to_string_lossy().as_ref()) != Some(&s)
}
