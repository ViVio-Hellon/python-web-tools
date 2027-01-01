//! 権限(土5。元: `packaging_tool/access_control.py`・`line_names.py`・`modes.py`)。
//!
//! 決まり(Python と同じ):
//! - 「アクセス権限」の行は、ログインID・PC名の**少なくとも一方が埋まっている**ときだけ効く(全員への許可にしない)。
//!   大文字小文字は問わない
//! - このツールの権限は `mode:field`・`mode:material`。ほかのツールの権限は読み飛ばす
//! - 読めないときは、前に読めた権限で続ける(無ければ現場モードだけ)
//! - ライン・作業長・Administrator は「権限」の欄の言葉で決める(全角半角はそろえる)
//! - 書き間違いらしい権限コードは、近いものを1つ示す(Python の difflib と同じ近さ・0.85 以上)
//!
//! 端末の身元(ログインID・PC名)は呼ぶ側が渡す。

use std::collections::{BTreeSet, HashMap};

use rusqlite::Connection;
use serde_json::{json, Value as J};
use unicode_normalization::UnicodeNormalization;

use crate::log;

const NAME: &str = "packaging_tool.access_control";
pub const TABLE: &str = "アクセス権限";
pub const PERM_PREFIX_MODE: &str = "mode:";
pub const TYPO_CUTOFF: f64 = 0.85;

// ------------------------------------------------------------------ モード
pub struct Mode {
    pub key: &'static str,
    pub label: &'static str,
    pub detail: &'static str,
}
pub const MODES: [Mode; 2] = [
    Mode { key: "field", label: "現場", detail: "ロットを引いて資材を選び、発注を出す" },
    Mode { key: "material", label: "資材", detail: "受け取った発注を確認する。取り消しもできる" },
];
pub const MATERIAL: &str = "material";
pub const FIELD: &str = "field";
pub const DEFAULT_MODE: &str = "field";

pub fn mode_label(key: &str) -> &'static str {
    MODES.iter().find(|m| m.key == key).map_or("", |m| m.label)
}

pub fn normalize_mode(key: &str) -> String {
    let t = crate::pynum::strip(key);
    if t == "warehouse" { "material".into() } else { t.into() }
}

pub fn mode_permission(mode: &str) -> String {
    format!("{PERM_PREFIX_MODE}{mode}")
}

/// (コード, 呼び名, 説明)
pub fn permissions() -> Vec<(String, String, String)> {
    MODES.iter().map(|m| (mode_permission(m.key), format!("{}モード", m.label), m.detail.to_string())).collect()
}

pub fn is_known(code: &str) -> bool {
    permissions().iter().any(|(c, _, _)| c == code)
}

// ------------------------------------------------------------------ ラインの名前
pub const OFFICIAL: [&str; 10] = ["L-1", "LVC", "HVC", "機側", "AIM", "コイル", "トット", "バランサー", "NS1", "SVC"];
pub const LEADER: &str = "作業長";
pub const ADMINISTRATOR: &str = "Administrator";

/// 比べる形(NFKC・前後の空白)
pub fn same(text: &str) -> String {
    crate::pynum::strip(&text.nfkc().collect::<String>()).to_string()
}

pub fn tokens(value: &str) -> Vec<String> {
    value.split(|c: char| ",、/／・;；".contains(c)).map(|t| crate::pynum::strip(t).to_string()).filter(|t| !t.is_empty()).collect()
}

pub fn official(text: &str) -> String {
    let key = same(text);
    OFFICIAL.iter().find(|o| same(o) == key).map_or(String::new(), |o| o.to_string())
}

fn casefold(s: &str) -> String {
    s.chars().flat_map(|c| match c {
        'ß' | 'ẞ' => vec!['s', 's'],
        'ſ' => vec!['s'],
        other => other.to_lowercase().collect(),
    }).collect()
}

pub fn is_administrator(token: &str) -> bool {
    casefold(&same(token)) == casefold(ADMINISTRATOR)
}

pub fn has_administrator<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    values.into_iter().any(|v| tokens(v).iter().any(|t| is_administrator(t)))
}

pub fn has_leader<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    values.into_iter().any(|v| tokens(v).iter().any(|t| same(t) == LEADER || is_administrator(t)))
}

pub fn lines_in<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let values: Vec<&str> = values.into_iter().collect();
    if has_administrator(values.iter().copied()) {
        return OFFICIAL.iter().map(|s| s.to_string()).collect();
    }
    let mut found: Vec<String> = Vec::new();
    for v in values {
        for t in tokens(v) {
            let name = official(&t);
            if !name.is_empty() && !found.contains(&name) {
                found.push(name);
            }
        }
    }
    found
}

// ------------------------------------------------------------------ 身元と行
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub login_id: String,
    pub pc_name: String,
}

impl Identity {
    pub fn label(&self) -> String {
        let or = |s: &str| if s.is_empty() { "(不明)".to_string() } else { s.to_string() };
        format!("{} @ {}", or(&self.login_id), or(&self.pc_name))
    }
}

pub fn same_id(a: &str, b: &str) -> bool {
    casefold(a) == casefold(b)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rule {
    pub login_id: String,
    pub pc_name: String,
    pub permission: String,
    pub enabled: bool,
    pub note: String,
}

impl Rule {
    pub fn has_condition(&self) -> bool {
        !self.login_id.is_empty() || !self.pc_name.is_empty()
    }
    /// `[\s,、;；|｜]+` で区切ったコード
    pub fn codes(&self) -> Vec<String> {
        self.permission.split(|c: char| c.is_whitespace() || ",、;；|｜".contains(c)).filter(|c| !c.is_empty()).map(String::from).collect()
    }
    pub fn own_codes(&self) -> Vec<String> {
        self.codes().into_iter().filter(|c| is_known(c)).collect()
    }
    pub fn other_codes(&self) -> Vec<String> {
        self.codes().into_iter().filter(|c| !is_known(c)).collect()
    }
    pub fn matches(&self, id: &Identity) -> bool {
        if !self.enabled || !self.has_condition() {
            return false;
        }
        if !self.login_id.is_empty() && !same_id(&self.login_id, &id.login_id) {
            return false;
        }
        if !self.pc_name.is_empty() && !same_id(&self.pc_name, &id.pc_name) {
            return false;
        }
        true
    }
    pub fn condition_label(&self) -> String {
        let mut parts = Vec::new();
        if !self.login_id.is_empty() {
            parts.push(format!("ID {}", self.login_id));
        }
        if !self.pc_name.is_empty() {
            parts.push(format!("PC {}", self.pc_name));
        }
        if parts.is_empty() { "(条件なし)".into() } else { parts.join(" かつ ") }
    }
    pub fn to_json(&self) -> J {
        json!({"login_id": self.login_id, "pc_name": self.pc_name, "permission": self.permission, "enabled": self.enabled,
               "note": self.note, "condition": self.condition_label()})
    }
}

fn clean(v: &rusqlite::types::Value) -> String {
    use rusqlite::types::Value as V;
    let t = match v {
        V::Null => String::new(),
        V::Text(s) => s.clone(),
        V::Integer(i) => i.to_string(),
        V::Real(f) => crate::pynum::repr(*f),
        V::Blob(b) => String::from_utf8_lossy(b).into_owned(),
    };
    crate::pynum::strip(&t).to_string()
}

fn truthy(v: &rusqlite::types::Value) -> bool {
    use rusqlite::types::Value as V;
    match v {
        V::Null => false,
        V::Integer(i) => *i != 0,
        V::Real(f) => *f != 0.0,
        V::Text(s) => !s.is_empty(),
        V::Blob(b) => !b.is_empty(),
    }
}

/// 行を読む。表が無ければ空。読めなければ(`strict` なら)Err
pub fn load_rules(conn: &Connection, strict: bool, waits: &[f64]) -> Result<Vec<Rule>, String> {
    let sql = format!("SELECT \"ログインID\", \"PC名\", \"権限\", \"有効\", \"備考\" FROM {TABLE} ORDER BY \"管理番号\"");
    let mut last = String::new();
    for (i, wait) in std::iter::once(0.0).chain(waits.iter().copied()).enumerate() {
        if i > 0 && wait > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
        }
        let read = (|| -> rusqlite::Result<Vec<Rule>> {
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |r| {
                let v = |i: usize| r.get::<_, rusqlite::types::Value>(i);
                Ok(Rule { login_id: clean(&v(0)?), pc_name: clean(&v(1)?), permission: clean(&v(2)?), enabled: truthy(&v(3)?), note: clean(&v(4)?) })
            })?;
            rows.collect()
        })();
        match read {
            Ok(rules) => return Ok(rules),
            Err(e) => {
                let msg = crate::sqlite_toolkit::error_text(&e);
                if msg.to_lowercase().contains("no such table") {
                    log::info(NAME, &format!("{TABLE} がまだ手元にありません(未取り込み): {msg}"));
                    return Ok(Vec::new());
                }
                last = msg;
            }
        }
    }
    log::keep(NAME, "権限を読めない", &format!("{TABLE} を読めませんでした({}回読み直しても): {last}", waits.len()));
    if strict { Err(last) } else { Ok(Vec::new()) }
}

// ------------------------------------------------------------------ 権限を決める
#[derive(Debug, Clone, PartialEq)]
pub struct Grant {
    pub identity: Identity,
    pub codes: BTreeSet<String>,
    pub matched: Vec<Rule>,
    pub has_master: bool,
    pub reason: String,
}

impl Grant {
    pub fn allows_mode(&self, mode: &str) -> bool {
        self.codes.contains(&mode_permission(mode))
    }
    pub fn allowed_modes(&self) -> Vec<&'static str> {
        MODES.iter().filter(|m| self.allows_mode(m.key)).map(|m| m.key).collect()
    }
    pub fn startup_mode(&self) -> &'static str {
        let a = self.allowed_modes();
        if a.is_empty() { DEFAULT_MODE } else if a.contains(&FIELD) { FIELD } else { a[0] }
    }
    pub fn to_json(&self) -> J {
        json!({"login_id": self.identity.login_id, "pc_name": self.identity.pc_name, "label": self.identity.label(),
               "codes": self.codes.iter().collect::<Vec<_>>(), "matched": self.matched.iter().map(Rule::to_json).collect::<Vec<_>>(),
               "has_master": self.has_master, "reason": self.reason, "allowed_modes": self.allowed_modes()})
    }
}

fn fallback() -> BTreeSet<String> {
    [mode_permission(DEFAULT_MODE)].into()
}

/// 前に読めた権限(身元ごと)
#[derive(Default)]
pub struct Resolver {
    last_good: std::sync::Mutex<HashMap<(String, String), Grant>>,
    pub waits: Vec<f64>,
}

impl Resolver {
    pub fn resolve(&self, conn: &Connection, id: &Identity) -> Grant {
        let g = |codes, matched, has_master, reason: String| Grant { identity: id.clone(), codes, matched, has_master, reason };
        let key = (casefold(&id.login_id), casefold(&id.pc_name));
        let rules = match load_rules(conn, true, &self.waits) {
            Ok(r) => r,
            Err(e) => {
                if let Some(last) = self.last_good.lock().unwrap_or_else(|x| x.into_inner()).get(&key) {
                    return g(last.codes.clone(), last.matched.clone(), last.has_master,
                             format!("{TABLE} を読めなかったので、前に読めた権限で続けています({e})"));
                }
                return g(fallback(), vec![], false, format!("{TABLE} を読めませんでした({e})。現場モードだけで続けています"));
            }
        };
        if rules.is_empty() {
            return g(fallback(), vec![], false, format!("{TABLE} がまだ取り込まれていません"));
        }
        let own: Vec<&Rule> = rules.iter().filter(|r| !r.own_codes().is_empty()).collect();
        if own.is_empty() {
            return g(fallback(), vec![], false, format!("{TABLE} に本ツールの権限の行がまだありません(ほかのツールの行だけです)"));
        }
        let matched: Vec<Rule> = own.iter().filter(|r| r.matches(id)).map(|r| (*r).clone()).collect();
        let mut codes: BTreeSet<String> = matched.iter().flat_map(|r| r.own_codes()).collect();
        if codes.is_empty() {
            return g(fallback(), matched, true, format!("{TABLE} に {} の登録がありません", id.label()));
        }
        let mut reason = String::new();
        if !codes.iter().any(|c| c.starts_with(PERM_PREFIX_MODE)) {
            codes.extend(fallback());
            reason = format!("{TABLE} の登録にモードの権限が無いため、現場モードだけを使えるようにしています");
        }
        let grant = g(codes, matched, true, reason);
        self.last_good.lock().unwrap_or_else(|x| x.into_inner()).insert(key, grant.clone());
        grant
    }
}

pub fn lines(rules: &[Rule], id: &Identity) -> Vec<String> {
    lines_in(rules.iter().filter(|r| r.matches(id)).map(|r| r.permission.as_str()))
}

pub fn is_leader(rules: &[Rule], id: &Identity) -> bool {
    has_leader(rules.iter().filter(|r| r.matches(id)).map(|r| r.permission.as_str()))
}

pub fn is_admin(rules: &[Rule], id: &Identity) -> bool {
    has_administrator(rules.iter().filter(|r| r.matches(id)).map(|r| r.permission.as_str()))
}

/// 倉庫送信してよいか。作業長の行が1つも無ければ誰でも
pub fn can_order(rules: &[Rule], id: &Identity) -> bool {
    let live: Vec<&Rule> = rules.iter().filter(|r| r.enabled && r.has_condition()).collect();
    if !live.iter().any(|r| has_leader([r.permission.as_str()])) {
        return true;
    }
    has_leader(live.iter().filter(|r| r.matches(id)).map(|r| r.permission.as_str()))
}

/// 倉庫送信できない理由
pub fn not_orderer(id: &Identity) -> String {
    format!("倉庫送信は作業長の端末だけです。{} を作業長にするには、アクセス権限のこの端末の行の「権限」に「作業長」(または Administrator)と書きます。", id.label())
}

/// この端末のライン・作業長・Administrator と、ログインIDが違うので効いていない行
pub fn line_state(rules: &[Rule], id: &Identity) -> J {
    let mine: Vec<&str> = rules.iter().filter(|r| r.matches(id)).map(|r| r.permission.as_str()).collect();
    let line_like = |p: &str| !lines_in([p]).is_empty() || has_leader([p]);
    let near: Vec<&Rule> = rules.iter()
        .filter(|r| r.enabled && !r.pc_name.is_empty() && !r.login_id.is_empty() && !r.matches(id) && same_id(&r.pc_name, &id.pc_name) && line_like(&r.permission))
        .collect();
    let lines = lines_in(mine.iter().copied());
    let (leader, admin) = (has_leader(mine.iter().copied()), has_administrator(mine.iter().copied()));
    let role = if admin { "admin" } else if leader { "leader" } else if !lines.is_empty() { "line" } else { "none" };
    let label = if admin {
        "この端末: Administrator(作業長・すべてのライン)".to_string()
    } else if leader {
        if lines.is_empty() { "この端末: 作業長(ラインなし)".into() } else { format!("この端末: 作業長 / ライン {}", lines.join(" / ")) }
    } else if !lines.is_empty() {
        format!("この端末のライン: {}", lines.join(" / "))
    } else {
        "この端末のライン: 未登録".into()
    };
    let near_text = if near.is_empty() {
        String::new()
    } else {
        let parts: Vec<String> = near.iter().map(|r| format!("「{}」(ログインID {})", r.permission, r.login_id)).collect();
        format!("PC名 {} の行は {} がありますが、いまのログインID {} と違うので効いていません(ログインIDを空にすると、この PC なら誰でも効きます)。",
                id.pc_name, parts.join("、"), if id.login_id.is_empty() { "(不明)" } else { &id.login_id })
    };
    json!({"lines": lines, "leader": leader, "admin": admin, "role": role, "label": label, "near_text": near_text})
}

/// ラインごとに登録されている端末(設定画面)
pub fn registered_lines(rules: &[Rule]) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = OFFICIAL.iter().map(|n| (n.to_string(), vec![])).collect();
    out.push((LEADER.into(), vec![]));
    out.push((ADMINISTRATOR.into(), vec![]));
    let mut put = |key: &str, who: &str| {
        if let Some((_, list)) = out.iter_mut().find(|(k, _)| k == key) {
            if !list.iter().any(|w| w == who) {
                list.push(who.into());
            }
        }
    };
    for r in rules {
        if !r.enabled || !r.has_condition() {
            continue;
        }
        let who = if r.pc_name.is_empty() { format!("ID {}", r.login_id) } else { r.pc_name.clone() };
        if has_administrator([r.permission.as_str()]) {
            put(ADMINISTRATOR, &who);
            continue;
        }
        if has_leader([r.permission.as_str()]) {
            put(LEADER, &who);
        }
        for name in lines_in([r.permission.as_str()]) {
            put(&name, &who);
        }
    }
    out
}

pub fn explain(grant: &Grant, rules: Option<&[Rule]>) -> String {
    let or = |s: &str| if s.is_empty() { "(不明)".to_string() } else { s.to_string() };
    let mut parts = vec![format!("この端末: ID {} / PC {}", or(&grant.identity.login_id), or(&grant.identity.pc_name))];
    let allowed = grant.allowed_modes();
    parts.push(format!("使えるモード: {}", if allowed.is_empty() { "なし".into() } else { allowed.iter().map(|m| mode_label(m)).collect::<Vec<_>>().join("・") }));
    if !grant.reason.is_empty() {
        parts.push(grant.reason.clone());
    }
    if let Some(rules) = rules {
        let unknown: BTreeSet<String> = rules.iter().filter(|r| r.matches(&grant.identity)).flat_map(|r| r.other_codes()).filter(|c| c.starts_with(PERM_PREFIX_MODE)).collect();
        if !unknown.is_empty() {
            let modes: Vec<String> = MODES.iter().map(|m| mode_permission(m.key)).collect();
            parts.push(format!("この端末の行にある {} はこのツールでは読みません(このツールのモードは {})",
                               unknown.into_iter().collect::<Vec<_>>().join(", "), modes.join(", ")));
        }
    }
    parts.join("。")
}

pub fn explain_grant(grant: &Grant) -> String {
    let allowed = grant.allowed_modes();
    let labels = allowed.iter().map(|m| mode_label(m)).collect::<Vec<_>>().join("/");
    let mut text = format!("{} が使えるのは{}モードだけです。", grant.identity.label(), if labels.is_empty() { "なし".into() } else { labels });
    if !grant.reason.is_empty() {
        text = format!("{}。{text}", grant.reason);
    }
    let missing: Vec<&Mode> = MODES.iter().filter(|m| !allowed.contains(&m.key)).collect();
    if missing.is_empty() {
        return text;
    }
    let codes = missing.iter().map(|m| format!("{}({}モード)", mode_permission(m.key), m.label)).collect::<Vec<_>>().join(", ");
    let labels = missing.iter().map(|m| m.label).collect::<Vec<_>>().join("/");
    let login = if grant.identity.login_id.is_empty() { "(空でPC名だけでもよい)" } else { &grant.identity.login_id };
    let pc = if grant.identity.pc_name.is_empty() { "(空でIDだけでもよい)" } else { &grant.identity.pc_name };
    text + &format!("{labels}モードを増やすには、資材モードを持つ人に「設定 > マスタ管理 > {TABLE}」で次の行を足してもらってください: \
                     ログインID = {login} / PC名 = {pc} / 権限 = {codes}。")
}

// ------------------------------------------------------------------ 書き間違いの見つけ方(difflib と同じ)
/// difflib.SequenceMatcher(None, a, b).ratio()(autojunk は 200 文字以上だけに効くので、ここでは効かない)
pub fn ratio(a: &[char], b: &[char]) -> f64 {
    fn longest(a: &[char], _b: &[char], alo: usize, ahi: usize, blo: usize, bhi: usize, b2j: &HashMap<char, Vec<usize>>) -> (usize, usize, usize) {
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for i in alo..ahi {
            let mut new: HashMap<usize, usize> = HashMap::new();
            if let Some(js) = b2j.get(&a[i]) {
                for &j in js {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let k = j2len.get(&(j.wrapping_sub(1))).copied().unwrap_or(0) + 1;
                    new.insert(j, k);
                    if k > bestsize {
                        besti = i + 1 - k;
                        bestj = j + 1 - k;
                        bestsize = k;
                    }
                }
            }
            j2len = new;
        }
        (besti, bestj, bestsize)
    }
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, c) in b.iter().enumerate() {
        b2j.entry(*c).or_default().push(j);
    }
    let mut queue = vec![(0, a.len(), 0, b.len())];
    let mut matched = 0;
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest(a, b, alo, ahi, blo, bhi, &b2j);
        if k > 0 {
            matched += k;
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    let total = a.len() + b.len();
    if total == 0 { 1.0 } else { 2.0 * matched as f64 / total as f64 }
}

/// difflib.get_close_matches(word, possibilities, n=1, cutoff)
pub fn close_match(word: &str, possibilities: &[String], cutoff: f64) -> Option<String> {
    let w: Vec<char> = word.chars().collect();
    let mut best: Option<(f64, String)> = None;
    for p in possibilities {
        let x: Vec<char> = p.chars().collect();
        let r = ratio(&x, &w);
        if r >= cutoff {
            // heapq.nlargest は (点, 文字) で比べる(同点なら文字の大きいほう)
            let better = match &best {
                None => true,
                Some((br, bs)) => r > *br || (r == *br && p > bs),
            };
            if better {
                best = Some((r, p.clone()));
            }
        }
    }
    best.map(|(_, s)| s)
}

pub fn typo_codes(rules: &[Rule]) -> Vec<(String, String)> {
    let mut known: Vec<String> = permissions().into_iter().map(|(c, _, _)| c).collect();
    known.sort();
    let others: BTreeSet<String> = rules.iter().flat_map(|r| r.other_codes()).collect();
    others.into_iter().filter_map(|c| close_match(&c, &known, TYPO_CUTOFF).map(|n| (c, n))).collect()
}

/// 設定画面に出す、行の困りごと
pub fn problems(rules: &[Rule], me: &Identity) -> Vec<String> {
    if rules.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let typos = typo_codes(rules);
    if !typos.is_empty() {
        out.push(format!("本ツールの権限コードの書き間違いと思われる行があります(効きません): {}",
                         typos.iter().map(|(c, n)| format!("{c} → {n} のことですか?")).collect::<Vec<_>>().join(", ")));
    }
    let blank = rules.iter().filter(|r| !r.has_condition() && (!r.own_codes().is_empty() || r.other_codes().iter().any(|c| typos.iter().any(|(t, _)| t == c)))).count();
    if blank > 0 {
        let or = |s: &str| if s.is_empty() { "(空)".to_string() } else { s.to_string() };
        out.push(format!("ログインID も PC名 も空の行が {blank} 件あります(全員への許可になるので効かせていません)。\
                          どちらか一方でも埋めれば効きます ── この端末なら ログインID = {} / PC名 = {} です。", or(&me.login_id), or(&me.pc_name)));
    }
    out
}

/// ほかのツールの権限(書き間違いでも、ラインの名前でもないもの)
pub fn foreign_codes(rules: &[Rule]) -> Vec<String> {
    let typos = typo_codes(rules);
    let read_by_lines = |c: &str| !official(c).is_empty() || same(c) == LEADER || is_administrator(c);
    let set: BTreeSet<String> = rules.iter().flat_map(|r| r.other_codes())
        .filter(|c| !typos.iter().any(|(t, _)| t == c) && !read_by_lines(c)).collect();
    set.into_iter().collect()
}

pub fn summarize(codes: &[String]) -> Vec<String> {
    let mut sorted = codes.to_vec();
    sorted.sort();
    sorted.iter().map(|c| permissions().into_iter().find(|(x, _, _)| x == c).map_or(format!("{c}(不明)"), |(_, l, _)| l)).collect()
}
