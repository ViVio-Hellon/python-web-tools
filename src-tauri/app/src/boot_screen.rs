//! 起動待機の画面(元: `packaging_tool/boot_screen.py`。形は `rust_golden.py` が写す)
use std::sync::LazyLock;

use pt_biz::pyjson;
use serde_json::{json, Value as J};

use crate::frame::{home_url, App};

static DATA: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../../biz/data/boot_screen.json")).expect("boot_screen.json"));

fn part(k: &str) -> &'static str {
    DATA[k].as_str().unwrap_or("")
}
pub fn render(app: &App) -> String {
    let (conf, home) = (&app.conf, home_url(&app.mode()));
    let css = std::fs::read_to_string(conf.root.join("app/static/css/tokens.css")).unwrap_or_else(|_| part("fallback").into());
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let js = |s: &str| pyjson::dumps(&json!(s));
    let mut out = part("page").to_string();
    for (mark, value) in [("@@CSS@@", css), ("@@NAME@@", esc(&conf.display_name)), ("@@VERSION@@", esc(&format!("VER{}", conf.version))), ("\"@@TOKEN@@\"", js(&conf.token)), ("\"@@APP@@\"", js(&conf.app_id)), ("987654321", conf.job_poll_ms.to_string()), ("\"@@HOME@@\"", js(home)), ("@@HOME@@", esc(home))] {
        out = out.replace(mark, &value);
    }
    out
}
