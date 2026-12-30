//! 配布設定(土5。元: `packaging_tool/distribution.py`)── ツールの直下の `配布設定\` を、配った先が起動時に読む。
//!
//! 決まり(Python と同じ):
//! - 読む: 形の番号が 1 のときだけ。知らない鍵は捨てる。設定も配置図も無ければ「無い」
//! - 入れる: 無い・空の項目は埋める。**書き出し直した配布**(印が変わった)なら、前の配布のまま変えていない項目も
//!   新しい値に入れ替える。その端末で変えた値・保存した配置図は上書きしない(「読み込み直す」のときだけ全部入れる)
//! - 設定ファイルが**壊れていれば読まない**(あとで直す)。たまたま読めないだけなら、あとで読み直す
//! - 何を入れたかの控え(`distribution_applied`)を設定に残す
//!
//! 端末の配置図の置き場所・日時・端末の名前は呼ぶ側が渡す(`Env`)。

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value as J};
use sha2::{Digest, Sha256};

use crate::pyjson;
use crate::settings::{AdminPassword, UserSettings};

pub const SETTINGS_NAME: &str = "設定.json";
pub const MAPS_DIRNAME: &str = "配置図";
pub const README_NAME: &str = "はじめに読む.txt";
pub const FORMAT: i64 = 1;
pub const KEY_APPLIED: &str = "distribution_applied";
pub const ADMIN_KEY: &str = "admin_password";
pub const LOG_DIR_KEY: &str = "log_dir";

/// (鍵, 呼び名, 既定で入れるか)
pub const ITEMS: [(&str, &str, bool); 16] = [
    ("master_db_dir", "梱包資材マスタの置き場所", true),
    ("lot_db_dir", "仕掛台帳の置き場所", true),
    ("lot_db_dir2", "仕掛台帳の2つ目の置き場所", true),
    ("lot_db2_files", "仕掛台帳の2つ目のファイル名(LS4LOT の2つ目の名前も)", true),
    ("ls4_db_dir", "LS4LOT の置き場所", true),
    ("ls4_db_name", "LS4LOT のファイル名", true),
    ("nippou_db_dir", "日報データの置き場所", true),
    ("kanban_db_dir", "看板マスタの置き場所", true),
    ("threshold_db_dir", "パレット閾値マスタの置き場所", true),
    ("spec_sheet_url", "包装仕様書の図面URL", true),
    ("auto_import_on_start", "起動時の自動取り込み", true),
    ("export_dir", "書き出し先", true),
    ("order_csv_dir", "発注CSVの出力先", true),
    ("log_dir", "ログの出力先", true),
    ("admin_password", "管理者パスワード", true),
    ("position", "拠点(ラインごとに違う)", false),
];
pub const MAPS: [(&str, &str); 2] = [("floor_plan", "棚検索の配置図"), ("pallet_map", "簡易在庫の保管位置マップ")];

pub fn item_label(key: &str) -> &'static str {
    ITEMS.iter().find(|(k, _, _)| *k == key).map_or("", |(_, l, _)| l)
}
pub fn map_label(key: &str) -> &'static str {
    MAPS.iter().find(|(k, _)| *k == key).map_or("", |(_, l)| l)
}
fn is_item(key: &str) -> bool {
    ITEMS.iter().any(|(k, _, _)| *k == key)
}
fn is_map(key: &str) -> bool {
    MAPS.iter().any(|(k, _)| *k == key)
}

/// 呼ぶ側が渡すもの
pub struct Env<'a> {
    /// 配布設定のフォルダ
    pub dir: PathBuf,
    pub settings: &'a UserSettings,
    pub admin: AdminPassword<'a>,
    /// この端末の配置図(鍵 → 道)
    pub terminal_maps: Vec<(String, PathBuf)>,
    /// 出荷時の配置図(この端末で保存していなければ書き出すもの)
    pub default_maps: Vec<(String, PathBuf)>,
    /// いまの日時("YYYY-MM-DD HH:MM:SS")と端末の名前
    pub now: String,
    pub node: String,
}

impl Env<'_> {
    fn terminal_map(&self, key: &str) -> PathBuf {
        self.terminal_maps.iter().find(|(k, _)| k == key).map(|(_, p)| p.clone()).unwrap_or_default()
    }
    pub fn settings_path(&self) -> PathBuf {
        self.dir.join(SETTINGS_NAME)
    }
    pub fn map_file(&self, key: &str) -> PathBuf {
        self.dir.join(MAPS_DIRNAME).join(format!("{key}.json"))
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub reason: String,
    pub applied: Vec<String>,
    pub kept: Vec<String>,
}

fn refuse(message: &str, reason: &str) -> Outcome {
    Outcome { ok: false, message: message.into(), reason: reason.into(), ..Default::default() }
}

#[derive(Debug, Clone)]
pub struct Bundle {
    pub settings: Map<String, J>,
    /// 鍵 → 配置図のファイル(MAP_KEYS の並びではなく、見つかった順)
    pub maps: Vec<(String, PathBuf)>,
    pub created_at: String,
    pub created_on: String,
}

pub fn file_digest(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(b) => hex(&Sha256::digest(&b)),
        Err(_) => String::new(),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Bundle {
    /// 配布の印(設定の中身と配置図の中身から)。書き出し直すと変わる
    pub fn fingerprint(&self) -> String {
        let mut h = Sha256::new();
        h.update(pyjson::dumps_sorted(&J::Object(self.settings.clone())).as_bytes());
        let mut keys: Vec<&(String, PathBuf)> = self.maps.iter().collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, p) in keys {
            h.update(k.as_bytes());
            h.update(file_digest(p).as_bytes());
        }
        hex(&h.finalize())
    }
}

/// 置かれている配布設定。無い・読めない・形が違うなら None。`map_keys` は Python の `MAP_KEYS`(frozenset)の並び
pub fn read(env: &Env<'_>, map_keys: &[&str]) -> Option<Bundle> {
    if !env.dir.is_dir() {
        return None;
    }
    let mut settings = Map::new();
    let mut meta = Map::new();
    let path = env.settings_path();
    if path.exists() {
        let text = std::fs::read(&path).ok().map(|b| String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').to_string())?;
        let data = pyjson::loads(&text).ok()?;
        let J::Object(data) = data else { return None };
        if data.get("format").and_then(J::as_i64) != Some(FORMAT) || data.get("format").is_some_and(J::is_f64) {
            return None;
        }
        if let Some(J::Object(raw)) = data.get("settings") {
            for (k, v) in raw {
                if is_item(k) {
                    settings.insert(k.clone(), v.clone());
                }
            }
        }
        meta = data;
    }
    let maps: Vec<(String, PathBuf)> = map_keys.iter().filter(|k| env.map_file(k).is_file()).map(|k| (k.to_string(), env.map_file(k))).collect();
    if settings.is_empty() && maps.is_empty() {
        return None;
    }
    let text = |k: &str| meta.get(k).map(|v| match v { J::String(s) => s.clone(), o => pyjson::py_str(o) }).unwrap_or_default();
    Some(Bundle { settings, maps, created_at: text("created_at"), created_on: text("created_on") })
}

/// 画面に出す値
pub fn show(value: &J) -> String {
    match value {
        J::Bool(b) => if *b { "する" } else { "しない" }.into(),
        J::Object(m) => {
            let t = m.values().map(pyjson::py_str_plain).collect::<Vec<_>>().join(" / ");
            if t.is_empty() { "(既定)".into() } else { t }
        }
        other => {
            let t = pyjson::py_str_plain(other);
            if t.is_empty() { "(既定)".into() } else { t }
        }
    }
}

pub fn readme(created_at: &str, created_on: &str, settings: &Map<String, J>, maps: &[&str]) -> String {
    let mut lines: Vec<String> = vec![
        "梱包資材総合ツール 配布設定".into(), String::new(), format!("作成: {created_at}({created_on})"), String::new(),
        "このフォルダに入っているもの".into(),
    ];
    for (k, v) in settings {
        let shown = if k == ADMIN_KEY { "(設定済み)".into() } else { show(v) };
        lines.push(format!("  {}: {shown}", item_label(k)));
    }
    for k in maps {
        lines.push(format!("  {}: {MAPS_DIRNAME}\\{k}.json", map_label(k)));
    }
    for l in ["", "配った先で起きること", "  起動したときにこのフォルダを読み込みます。",
              "  無い項目・空の項目は埋めます。書き出し直したものなら、前の配布のまま変えていない",
              "  項目も新しい値に入れ替えます。その端末で変えた設定・保存した配置図は上書きしません。",
              "  揃えたいときは、設定画面の「配布設定」→「配布設定を読み込み直す」。", "", "配置図を差し替えたいとき"] {
        lines.push(l.into());
    }
    lines.push(format!("  {MAPS_DIRNAME} の中の .json を置き換えてください(配置編集で「配置を保存」した"));
    lines.push("  端末の data\\floor_plan.json / pallet_map.json と同じ形です)。".into());
    lines.push(String::new());
    lines.join("\n")
}

/// 何を入れたかの控え
fn applied_record(env: &Env<'_>) -> (String, String, Map<String, J>, Map<String, J>) {
    let Some(J::Object(raw)) = env.settings.get(KEY_APPLIED) else { return Default::default() };
    let text = |k: &str| raw.get(k).map(|v| match v { J::String(s) => s.clone(), J::Null => "None".into(), o => pyjson::py_str(o) }).unwrap_or_default();
    let obj = |k: &str| match raw.get(k) { Some(J::Object(m)) => m.clone(), _ => Map::new() };
    (text("at"), text("fingerprint"), obj("values"), obj("maps"))
}

fn mark_applied(env: &Env<'_>, bundle: Option<&Bundle>, values: &Map<String, J>, maps: &Map<String, J>, touched: bool) {
    let (at, fp, mut pv, mut pm) = applied_record(env);
    for (k, v) in values {
        pv.insert(k.clone(), v.clone());
    }
    for (k, v) in maps {
        pm.insert(k.clone(), v.clone());
    }
    let record = json!({"at": if touched { env.now.clone() } else { at }, "fingerprint": bundle.map_or(fp, Bundle::fingerprint),
                        "values": pv, "maps": pm});
    env.settings.save(KEY_APPLIED, record);
}

fn blank(v: Option<&J>) -> bool {
    match v {
        None | Some(J::Null) => true,
        Some(J::String(s)) => crate::pynum::strip(s).is_empty(),
        _ => false,
    }
}

/// 図のデータを読む(`map_data.read_json`)。無ければ None、読めなければ Err
fn read_map(path: &Path) -> Result<Option<Map<String, J>>, String> {
    let b = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let text = std::str::from_utf8(&b).map_err(|e| e.to_string())?.trim_start_matches('\u{feff}');
    match pyjson::loads(text)? {
        J::Object(m) => Ok(Some(m)),
        _ => Err("図の形ではありません".into()),
    }
}

fn write_map(path: &Path, data: &Map<String, J>) -> bool {
    let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}.{}.tmp", std::process::id()));
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::write(&tmp, pyjson::dumps_indent(&J::Object(data.clone()), 2)).is_err() || std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// 配布設定を入れる。`overwrite` は「読み込み直す」(全部入れる)
pub fn apply(env: &Env<'_>, bundle: &Bundle, overwrite: bool) -> Outcome {
    let current = match env.settings.load_all_strict() {
        Ok(c) => c,
        Err(e) if e.broken => {
            let m = format!("この端末の設定ファイルが壊れていて読めないので、配布設定は読みませんでした({})。\
                             ファイルを直すか消すと、次の起動で配布設定を読みます。", e.message);
            return refuse(&m, "settings_broken");
        }
        Err(e) => {
            let m = format!("この端末の設定ファイルをいま読めないので、配布設定はあとで読み直します({})。", e.message);
            return refuse(&m, "settings_unreadable");
        }
    };
    let mut out = Outcome { ok: true, ..Default::default() };
    let (_, fp, rec_values, rec_maps) = applied_record(env);
    let renewed = !fp.is_empty() && fp != bundle.fingerprint();
    let mut given = Map::new();
    for (key, value) in &bundle.settings {
        let have = current.get(key);
        let take = if overwrite || !current.contains_key(key) || blank(have) {
            true
        } else if have == Some(value) {
            given.insert(key.clone(), value.clone());
            continue;
        } else {
            renewed && rec_values.contains_key(key) && have == rec_values.get(key)
        };
        if take && env.settings.save(key, value.clone()) {
            out.applied.push(item_label(key).into());
            given.insert(key.clone(), value.clone());
        } else if !take {
            out.kept.push(item_label(key).into());
        }
    }
    let mut given_maps = Map::new();
    for (key, src) in &bundle.maps {
        let dest = env.terminal_map(key);
        let src_digest = file_digest(src);
        let dest_digest = if dest.exists() { file_digest(&dest) } else { String::new() };
        if !dest_digest.is_empty() && dest_digest == src_digest {
            given_maps.insert(key.clone(), json!(src_digest));
            continue;
        }
        let same_as_before = renewed && !dest_digest.is_empty() && rec_maps.get(key) == Some(&json!(dest_digest));
        if !(overwrite || !dest.exists() || same_as_before) {
            out.kept.push(map_label(key).into());
            continue;
        }
        let Ok(Some(plan)) = read_map(src) else { continue };
        if write_map(&dest, &plan) {
            out.applied.push(map_label(key).into());
            given_maps.insert(key.clone(), json!(file_digest(&dest)));
        }
    }
    mark_applied(env, Some(bundle), &given, &given_maps, !out.applied.is_empty());
    out
}

/// 起動のときに読む
pub fn apply_on_start(env: &Env<'_>, map_keys: &[&str]) -> Outcome {
    let Some(bundle) = read(env, map_keys) else { return Outcome { ok: true, ..Default::default() } };
    let mut out = apply(env, &bundle, false);
    if !out.applied.is_empty() {
        out.message = "配布設定を読み込みました".into();
    }
    out
}

/// 「配布設定を読み込み直す」(管理者)
pub fn reapply(env: &Env<'_>, password: &str, map_keys: &[&str]) -> Outcome {
    if !env.admin.verify(password) {
        return refuse("配布設定を読み込み直すには管理者パスワードが要ります。", "need_password");
    }
    let Some(bundle) = read(env, map_keys) else { return refuse("配布設定が置かれていません。", "bad_input") };
    let mut out = apply(env, &bundle, true);
    if out.reason == "settings_unreadable" {
        return refuse("この端末の設定ファイルをいま読めないので、読み込み直していません。少し待ってから、もう一度押してください。", "settings_unreadable");
    }
    if !out.ok {
        return out;
    }
    out.message = format!("配布設定を読み込みました({}項目)", out.applied.len());
    out
}

/// 画面に出す中身(`summary` の contents・created_*)
pub fn summary_contents(bundle: &Bundle) -> Vec<J> {
    let mut out: Vec<J> = bundle.settings.iter()
        .map(|(k, v)| json!({"label": item_label(k), "value": if k == ADMIN_KEY { "(設定済み)".into() } else { show(v) }}))
        .collect();
    for (k, p) in &bundle.maps {
        let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        out.push(json!({"label": map_label(k), "value": format!("{MAPS_DIRNAME}\\{name}")}));
    }
    out
}

fn replace_file(target: &Path, data: &[u8]) -> std::io::Result<()> {
    let name = target.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = target.with_file_name(format!("{name}.書き出し中"));
    let mut last = Ok(());
    for attempt in 1..=5u64 {
        let r = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, target));
        let _ = std::fs::remove_file(&tmp);
        match r {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 5 => {
                std::thread::sleep(std::time::Duration::from_millis(200 * attempt));
                last = Err(e);
            }
            Err(e) => return Err(e),
        }
    }
    last
}

/// 配布設定を書き出す(管理者)。`map_keys` は Python の `MAP_KEYS` の並び
pub fn export(env: &Env<'_>, password: &str, items: &[&str], maps: &[&str], map_keys: &[&str]) -> Outcome {
    if !env.admin.verify(password) {
        return refuse("配布設定を書き出すには管理者パスワードが要ります。", "need_password");
    }
    let unknown: Vec<&str> = items.iter().chain(maps).copied().filter(|k| !is_item(k) && !is_map(k)).collect();
    if !unknown.is_empty() {
        return refuse(&format!("知らない項目です: {}", unknown.join(", ")), "bad_input");
    }
    if items.is_empty() && maps.is_empty() {
        return refuse("入れる項目を1つ以上選んでください。", "bad_input");
    }
    let current = match env.settings.load_all_strict() {
        Ok(c) => c,
        Err(e) => return refuse(&format!("この端末の設定ファイルを読めないので、書き出しませんでした({})。", e.message), "failed"),
    };
    let mut settings = Map::new();
    for k in items {
        if let Some(v) = current.get(*k) {
            settings.insert(k.to_string(), v.clone());
        }
    }
    let defaults: Vec<&str> = items.iter().filter(|k| !current.contains_key(**k)).map(|k| item_label(k)).collect();
    let map_sources: Vec<(String, PathBuf)> = maps.iter().map(|k| {
        let own = env.terminal_map(k);
        let src = if own.exists() { own } else { env.default_maps.iter().find(|(m, _)| m == k).map(|(_, p)| p.clone()).unwrap_or_default() };
        (k.to_string(), src)
    }).collect();
    if settings.is_empty() && map_sources.is_empty() {
        return refuse(&format!("書き出せる設定が無いので、フォルダは作っていません({} はこの端末で変えていないため既定のままです。\
                               配置図を選べば、配置図だけでも書き出せます)。", defaults.join("・")), "bad_input");
    }
    let meta = json!({"format": FORMAT, "created_at": env.now, "created_on": env.node, "settings": settings.clone()});
    let written = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(env.dir.join(MAPS_DIRNAME))?;
        for k in map_keys {
            let target = env.map_file(k);
            if let Some((_, src)) = map_sources.iter().find(|(m, _)| m == k) {
                replace_file(&target, &std::fs::read(src)?)?;
            } else if target.exists() {
                std::fs::remove_file(&target)?;
            }
        }
        let keys: Vec<&str> = map_sources.iter().map(|(k, _)| k.as_str()).collect();
        let text = readme(&env.now, &env.node, &settings, &keys);
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(text.as_bytes());
        replace_file(&env.dir.join(README_NAME), &bom)?;
        replace_file(&env.settings_path(), pyjson::dumps_indent(&meta, 2).as_bytes())
    })();
    let full = crate::source_db::abspath(&env.dir);
    if let Err(e) = written {
        return refuse(&format!("配布設定を書き出せませんでした: {} ({e})。フォルダに書く権限があるか、開いているファイルが無いか確かめてください。", full.display()), "failed");
    }
    let Some(bundle) = read(env, map_keys) else {
        return refuse(&format!("配布設定を書いたはずの {} から読み直せませんでした。", full.display()), "failed");
    };
    let digests: Map<String, J> = bundle.maps.iter().map(|(k, p)| (k.clone(), json!(file_digest(p)))).collect();
    mark_applied(env, Some(&bundle), &settings, &digests, true);
    let names: Vec<String> = settings.keys().map(|k| item_label(k).to_string()).chain(map_sources.iter().map(|(k, _)| map_label(k).to_string())).collect();
    let mut message = format!("配布設定を書き出しました({}項目): {} 。配るときは scripts\\make_dist.bat で配布用フォルダを作ってください(このフォルダも入ります)。",
                              names.len(), full.display());
    if !defaults.is_empty() {
        message += &format!(" 既定のままなので入れていないもの(配った先も既定で動きます): {}。", defaults.join("・"));
    }
    Outcome { ok: true, message, applied: names, ..Default::default() }
}

/// 配布設定を消す(管理者)
pub fn remove(env: &Env<'_>, password: &str) -> Outcome {
    if !env.admin.verify(password) {
        return refuse("配布設定を消すには管理者パスワードが要ります。", "need_password");
    }
    if env.dir.exists() {
        if let Err(e) = std::fs::remove_dir_all(&env.dir) {
            return refuse(&format!("消せませんでした: {e}"), "failed");
        }
    }
    Outcome { ok: true, message: "配布設定を消しました。この端末の設定はそのままです。".into(), ..Default::default() }
}
