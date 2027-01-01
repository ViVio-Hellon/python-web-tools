//! ログの出力先を選ぶ(元: `trace_log.py` の前半)
use std::path::{Path, PathBuf};

use pt_biz::log;
use pt_biz::logs::{Places, KEEP_DAYS, KEEP_ERROR_MONTHS, TOOL_ID};
use pt_biz::pynum::strip;
use pt_biz::settings::AdminPassword;
use serde_json::{json, Value as J};

use crate::sites::{resolve, Sites};

const NAME: &str = "packaging_tool.trace_log";
const KEY: &str = "log_dir";

fn configured(s: &Sites) -> String {
    s.settings.get(KEY).and_then(|v| v.as_str().map(|t| strip(t).to_string())).unwrap_or_default()
}
fn base(s: &Sites, text: &str) -> PathBuf {
    resolve(&s.base, text).unwrap_or_else(|| s.base.clone())
}
/// 書けない理由(書けるなら空)
fn unwritable(folder: &Path) -> String {
    let parent = folder.parent().unwrap_or(folder);
    if !parent.is_dir() {
        return format!("{} に書けません({} が見つかりません。届かないか、まだありません)", folder.display(), parent.display());
    }
    let probe = folder.join(".書けるか確認");
    let made = if folder.is_dir() { Ok(()) } else { std::fs::create_dir(folder) };
    match made.and_then(|_| std::fs::write(&probe, "ok")).and_then(|_| std::fs::remove_file(&probe)) {
        Ok(()) => String::new(),
        Err(x) => format!("{} に書けません({x})", folder.display()),
    }
}
/// 設定のとおりに出力先を選ぶ。書けなければ既定へ書き、理由を残す
pub fn apply(s: &Sites) -> PathBuf {
    let before = s.logs();
    let text = if s.defaults.logs_locked { String::new() } else { configured(s) };
    let (mut chosen, mut why) = (None, String::new());
    if !text.is_empty() {
        let target = base(s, &text).join(TOOL_ID);
        let bad = unwritable(&target);
        if bad.is_empty() {
            chosen = Some(target);
        } else {
            why = format!("{bad}。既定の {} に書いています(共有フォルダに届かない日など)", s.defaults.logs.display());
            log::warn(NAME, &format!("ログの出力先: {why}"));
        }
    }
    let after = chosen.clone().unwrap_or_else(|| s.defaults.logs.clone());
    if after != before {
        log::info(NAME, &format!("ログの出力先を変えます: {} → {}", before.display(), after.display()));
    }
    *s.log_to.write().unwrap_or_else(|e| e.into_inner()) = (chosen, why);
    if after != before {
        log::info(NAME, &format!("ログの出力先をここに変えました(前は {})", before.display()));
    }
    after
}
pub fn state(s: &Sites) -> J {
    let to = s.log_to.read().unwrap_or_else(|e| e.into_inner()).clone();
    let (source, label) = if s.defaults.logs_locked {
        ("env", "環境変数 PACKAGING_TOOL_LOG_DIR で決まっています(設定画面より優先)")
    } else if to.0.is_some() {
        ("setting", "設定画面で指定したフォルダ(の下の packagingtool フォルダ)")
    } else {
        ("default", "既定(この端末のローカル領域)")
    };
    json!({"path": s.logs().display().to_string(), "default": s.defaults.logs.display().to_string(), "configured": configured(s), "source": source, "source_label": label, "locked": s.defaults.logs_locked, "warn": to.1, "pc": s.pc,
           "keep_days": KEEP_DAYS, "keep_months": KEEP_ERROR_MONTHS})
}
/// 出力先を変える。Ok(言うこと) か Err(理由, 言うこと)
pub fn set(s: &Sites, admin: &AdminPassword, text: &str, password: &str) -> Result<String, (&'static str, String)> {
    let bad = |m: String| Err(("bad_input", m));
    if s.defaults.logs_locked {
        return bad("いまは環境変数 PACKAGING_TOOL_LOG_DIR で決まっているので、ここでは変えられません。".into());
    }
    if !admin.verify(password) {
        return Err(("need_password", "ログの出力先を変えるには管理者パスワードが要ります。".into()));
    }
    let text = strip(text).trim_matches('"');
    if !text.is_empty() {
        if !(Path::new(text).is_absolute() || text.starts_with('~')) {
            return bad("フォルダは C:\\… や \\\\サーバ\\共有\\… のように頭から書いてください。".into());
        }
        let why = unwritable(&base(s, text).join(TOOL_ID));
        if !why.is_empty() {
            return bad(format!("{why}。保存していません。"));
        }
    }
    if !s.settings.save(KEY, json!(text)) {
        return bad("設定ファイルに書けませんでした。".into());
    }
    let place = apply(s);
    log::info(NAME, &format!("ログの出力先: {}", place.display()));
    Ok(format!("{}: {}", if text.is_empty() { "ログの出力先を既定に戻しました" } else { "ログの出力先を変えました" }, place.display()))
}
/// 読む・消すときに見る場所
pub fn places(s: &Sites) -> Places {
    let chosen = s.log_to.read().unwrap_or_else(|e| e.into_inner()).0.clone();
    let text = if s.defaults.logs_locked { String::new() } else { configured(s) };
    let configured_base = match &chosen {
        Some(d) => d.parent().map(PathBuf::from),
        None => Some(text).filter(|t| !t.is_empty()).map(|t| base(s, &t)),
    };
    Places { current: s.logs(), default: s.defaults.logs.clone(), shared: chosen.is_some(), configured_base, pc: s.pc.clone() }
}
