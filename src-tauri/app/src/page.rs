//! テンプレート(`app/templates`)を、Flask の Jinja2 と同じ書き出しで組み立てる
use std::path::Path;

use minijinja::value::{Kwargs, Value, ViaDeserialize};
use minijinja::{AutoEscape, Environment, Error, ErrorKind, State};
use pt_biz::memo_store::ascii;
use pt_biz::pyjson::dumps_sorted;
use serde_json::Value as J;

pub struct Pages(Environment<'static>);

/// `url_for("static", filename=…)`
pub fn static_url(file: &str, version: &str) -> String {
    format!("/static/{file}?v={version}")
}
/// Flask の `|tojson`(HTML の中に置ける形)
pub fn tojson(v: &J) -> String {
    ascii(&dumps_sorted(v)).replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026").replace('\'', "\\u0027")
}
fn urlencode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
/// markupsafe の逃がし方(引用符は番号で書く)
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&#34;").replace('\'', "&#39;")
}
/// 値の出し方(真偽・なしは Python の書き方、文字は markupsafe と同じ逃がし方)
fn show(out: &mut minijinja::Output, state: &State, v: &Value) -> Result<(), Error> {
    use minijinja::value::ValueKind::*;
    let text = match v.kind() {
        Undefined => return Ok(()),
        None => "None".to_string(),
        Bool => if v.is_true() { "True" } else { "False" }.to_string(),
        _ if v.is_safe() || state.auto_escape() == AutoEscape::None => v.to_string(),
        _ => escape(&v.to_string()),
    };
    out.write_str(&text).map_err(|_| Error::new(ErrorKind::WriteFailure, "書けません"))
}

impl Pages {
    /// 置き場所のテンプレートを全部読む。1つでも読めなければ理由を返す
    pub fn load(folder: &Path, version: &str) -> Result<Pages, String> {
        let mut env = Environment::new();
        env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
        env.set_formatter(show);
        env.set_auto_escape_callback(|_| AutoEscape::Html);
        let version = version.to_string();
        env.add_function("url_for", move |_endpoint: &str, kw: Kwargs| -> Result<String, Error> { Ok(static_url(kw.get("filename")?, &version)) });
        env.add_filter("tojson", |v: ViaDeserialize<J>| Value::from_safe_string(tojson(&v.0)));
        env.add_filter("urlencode", |v: &str| urlencode(v));
        env.add_filter("forceescape", |v: Value| Value::from_safe_string(escape(&v.to_string())));
        for entry in std::fs::read_dir(folder).map_err(|e| format!("テンプレートの置き場所を読めません: {} ({e})", folder.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if name.ends_with(".html") {
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{name} を読めません: {e}"))?.replace("\r\n", "\n");
                env.add_template_owned(name.clone(), text).map_err(|e| format!("{name}: {e:#}"))?;
            }
        }
        Ok(Pages(env))
    }
    pub fn render(&self, name: &str, context: &J) -> Result<String, String> {
        self.0.get_template(name).and_then(|t| t.render(context)).map_err(|e| format!("{e:#}"))
    }
}

