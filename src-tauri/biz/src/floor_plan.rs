//! 棚の配置図と、図の部品(元: `packaging_tool/floor_plan.py` `map_data.py`)
//!
//! - 直した図は手元DB の隣の `floor_plan.json`。無ければ出荷時の図
//! - **直した図を読めなかったときは保存しない**(出荷時の図で上書きしないため)。`BLOCKED` がその覚え
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde_json::{json, Value as J};

use crate::settings::base_key;
use crate::{log, pyjson, pynum};

const NAME: &str = "packaging_tool.map_data";
pub const FILE: &str = "floor_plan.json";
pub const DEFAULT: &str = include_str!("../data/floor_plan_default.json");
pub const DEFAULT_BASE_POINTS: [&str; 3] = ["L-1", "HVC", "LVC"];

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Python の `round(v, n)`
pub fn round(v: f64, n: usize) -> f64 {
    format!("{v:.n$}").parse().unwrap_or(v)
}

fn num(d: &J, key: &str, default: f64) -> f64 {
    match &d[key] {
        J::Number(n) => n.as_f64().unwrap_or(default),
        J::String(s) => pynum::py_float(s).unwrap_or(default),
        J::Bool(b) => *b as i64 as f64,
        _ => default,
    }
}
fn text(d: &J, key: &str) -> String {
    match &d[key] {
        J::Null => String::new(),
        J::String(s) => s.clone(),
        v => v.to_string(),
    }
}

impl Item {
    pub fn new(name: &str, x: f64, y: f64, w: f64, h: f64) -> Item {
        Item { name: name.into(), x, y, w, h }
    }
    pub fn from_json(d: &J) -> Item {
        Item { name: text(d, "name"), x: num(d, "x", 0.0), y: num(d, "y", 0.0), w: num(d, "w", 18.0), h: num(d, "h", 18.0) }
    }
    pub fn to_json(&self) -> J {
        json!({"name": self.name, "x": self.x, "y": self.y, "w": self.w, "h": self.h})
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}
pub fn items_of(d: &J, key: &str) -> Vec<Item> {
    d[key].as_array().into_iter().flatten().map(Item::from_json).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Background {
    pub image: String,
    pub x: f64,
    pub y: f64,
    pub scale: f64,
}
impl Default for Background {
    fn default() -> Self {
        Background { image: String::new(), x: 0.0, y: 0.0, scale: 1.0 }
    }
}
impl Background {
    pub fn from_json(d: &J) -> Background {
        Background { image: text(d, "image"), x: num(d, "x", 0.0), y: num(d, "y", 0.0), scale: num(d, "scale", 1.0) }
    }
    pub fn to_json(&self) -> J {
        json!({"image": self.image, "x": self.x, "y": self.y, "scale": self.scale})
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub width: f64,
    pub height: f64,
    pub base_points: Vec<Item>,
    pub items: Vec<Item>,
    pub areas: Vec<Item>,
    pub background: Background,
}
impl Default for Plan {
    fn default() -> Self {
        Plan { width: 1000.0, height: 570.0, base_points: vec![], items: vec![], areas: vec![], background: Background::default() }
    }
}

impl Plan {
    pub fn from_json(d: &J) -> Plan {
        let mut plan = Plan {
            width: num(&d["canvas"], "width", 1000.0),
            height: num(&d["canvas"], "height", 570.0),
            base_points: items_of(d, "base_points"),
            items: items_of(d, "items"),
            areas: items_of(d, "areas"),
            background: Background::from_json(&d["background"]),
        };
        // 既定の拠点と同じものは既定の書き方に(L1 → L-1)
        for b in &mut plan.base_points {
            b.name = crate::settings::canonical_position(&b.name);
        }
        plan
    }
    pub fn to_json(&self) -> J {
        let all = |v: &[Item]| v.iter().map(Item::to_json).collect::<Vec<_>>();
        json!({"canvas": {"width": self.width, "height": self.height}, "background": self.background.to_json(), "base_points": all(&self.base_points), "items": all(&self.items), "areas": all(&self.areas)})
    }
    pub fn item(&self, name: &str) -> Option<&Item> {
        self.items.iter().chain(&self.base_points).find(|i| i.name == name)
    }
    pub fn base_point(&self, name: &str) -> Option<&Item> {
        self.base_points.iter().find(|i| i.name == name).or_else(|| self.base_points.iter().find(|i| base_key(&i.name) == base_key(name)))
    }
    pub fn distance(&self, item: &str, base: &str) -> Option<f64> {
        let (t, b) = (self.item(item)?, self.base_point(base)?);
        let (dx, dy) = (t.x - b.x, t.y - b.y);
        Some((dx * dx + dy * dy).sqrt())
    }
    /// いちばん近いもの・その距離・測れた数
    pub fn nearest<'a>(&self, names: impl IntoIterator<Item = &'a String>, base: &str) -> (Option<String>, Option<f64>, usize) {
        let (mut best, mut count): (Option<(&String, f64)>, _) = (None, 0);
        for name in names {
            let Some(d) = self.distance(name, base) else { continue };
            count += 1;
            if best.is_none_or(|b| d < b.1) {
                best = Some((name, d));
            }
        }
        (best.map(|b| b.0.clone()), best.map(|b| b.1), count)
    }
    fn any_mut(&mut self, name: &str) -> Option<&mut Item> {
        self.items.iter_mut().chain(&mut self.base_points).chain(&mut self.areas).find(|i| i.name == name)
    }
    pub fn move_item(&mut self, name: &str, x: f64, y: f64) -> bool {
        self.any_mut(name).map(|i| (i.x, i.y) = (round(x, 1), round(y, 1))).is_some()
    }
    pub fn resize_item(&mut self, name: &str, w: f64, h: f64) -> bool {
        self.any_mut(name).map(|i| (i.w, i.h) = (round(w, 1), round(h, 1))).is_some()
    }
    pub fn add_item(&mut self, name: &str, x: f64, y: f64, w: f64, h: f64) {
        self.items.push(Item::new(name, round(x, 1), round(y, 1), w, h));
    }
    pub fn remove_item(&mut self, name: &str) -> bool {
        let at = self.items.iter().position(|i| i.name == name);
        at.map(|i| self.items.remove(i)).is_some()
    }
    /// 図の拠点と既定の拠点(図に無い既定は後ろに足す)
    pub fn base_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.base_points.iter().map(|b| b.name.clone()).collect();
        let keys: Vec<String> = names.iter().map(|n| base_key(n)).collect();
        names.extend(DEFAULT_BASE_POINTS.iter().filter(|d| !keys.contains(&base_key(d))).map(|d| d.to_string()));
        names
    }
}

// ------------------------------------------------------------------ 読む・書く
static BLOCKED: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

/// 図のデータを読む。無ければ None、読めなければ理由
pub fn read_json(path: &Path) -> Result<Option<J>, String> {
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(x) if x.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(x) => return Err(format!("{} を読めません: {x}", path.display())),
    };
    let text = String::from_utf8_lossy(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)).into_owned();
    match serde_json::from_str::<J>(&text) {
        Ok(d) if d.is_object() => Ok(Some(d)),
        Ok(_) => Err(format!("{} の中身が図の形ではありません", path.display())),
        Err(x) => Err(format!("{} の中身を読めません(書きかけか壊れています): {x}", path.display())),
    }
}

/// 直した図 → 無ければ出荷時の図
pub fn load_first(user: &Path, shipped: &str, what: &str) -> J {
    let mut blocked = BLOCKED.lock().unwrap_or_else(|e| e.into_inner());
    match read_json(user) {
        Ok(found) => {
            blocked.remove(user);
            if let Some(d) = found {
                return d;
            }
        }
        Err(why) => {
            blocked.insert(user.into(), why.clone());
            log::once(NAME, &format!("図を読めない:{}", user.display()), "図を読めない", &format!("{what}を読めません。出荷時の図で出しますが、保存はしません(直した図を上書きしないため): {why}"), 0.0);
        }
    }
    serde_json::from_str(shipped).expect("出荷時の図")
}
pub fn blocked_why(path: &Path) -> Option<String> {
    BLOCKED.lock().unwrap_or_else(|e| e.into_inner()).get(path).cloned()
}

pub fn write_json(path: &Path, data: &J) -> bool {
    if let Some(why) = blocked_why(path) {
        log::once(NAME, &format!("図を保存しない:{}", path.display()), "図を読めない", &format!("図のデータを保存しませんでした(開いたときに読めなかったため。直した図を上書きしない): {why}"), 0.0);
        return false;
    }
    let tmp = path.with_file_name(format!("{}.{}.tmp", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let done = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&tmp, pyjson::dumps_indent(data, 2))).and_then(|_| std::fs::rename(&tmp, path));
    if let Err(x) = done {
        let _ = std::fs::remove_file(&tmp);
        log::warn(NAME, &format!("図のデータを保存できませんでした({}): {x}", path.display()));
        return false;
    }
    log::info(NAME, &format!("図のデータを保存しました: {}", path.display()));
    true
}

/// 直した図を消して、出荷時に戻す
pub fn drop_user_file(path: &Path) {
    BLOCKED.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
    if path.exists() {
        match std::fs::remove_file(path) {
            Ok(()) => log::info(NAME, &format!("編集した図のデータを削除しました: {}", path.display())),
            Err(x) => log::warn(NAME, &format!("図のデータを削除できませんでした: {x}")),
        }
    }
}

pub fn load(user: &Path) -> Plan {
    Plan::from_json(&load_first(user, DEFAULT, "配置図"))
}


// ------------------------------------------------------------------ 簡易在庫の保管位置マップ(元: `pallet_map.py`)
pub const PALLET_FILE: &str = "pallet_map.json";
const PALLET_DEFAULT: &str = include_str!("../data/pallet_map_default.json");

/// 保管位置は `items` に入れる(ファイルの形は `positions`)
pub fn load_pallets(user: &Path) -> Plan {
    pallets_from(&load_first(user, PALLET_DEFAULT, "保管位置マップ"))
}
pub fn pallets_from(d: &J) -> Plan {
    Plan { width: num(&d["canvas"], "width", 840.0), height: num(&d["canvas"], "height", 540.0), items: items_of(d, "positions"), background: Background::from_json(&d["background"]), ..Plan::default() }
}
pub fn pallets_json(p: &Plan) -> J {
    json!({"canvas": {"width": p.width, "height": p.height}, "background": p.background.to_json(), "positions": p.items.iter().map(Item::to_json).collect::<Vec<_>>()})
}

// ------------------------------------------------------------------ 並べる
pub const MIN_ITEM_SIZE: f64 = 4.0;
pub const SCALE: (f64, f64) = (0.1, 10.0);

pub fn clamp_size(w: f64, h: f64, max_w: f64, max_h: f64) -> (f64, f64) {
    let one = |v: f64, max: f64| v.max(MIN_ITEM_SIZE).min(max.max(MIN_ITEM_SIZE));
    (one(w, max_w), one(h, max_h))
}
pub fn clamp_scale(s: f64) -> f64 {
    s.max(SCALE.0).min(SCALE.1)
}
pub fn clamp_point(x: f64, y: f64, w: f64, h: f64, width: f64, height: f64) -> (f64, f64) {
    (x.max(0.0).min((width - w).max(0.0)), y.max(0.0).min((height - h).max(0.0)))
}

pub fn arrange_label(op: &str) -> Option<&'static str> {
    Some(match op {
        "left" => "左をそろえました",
        "right" => "右をそろえました",
        "top" => "上をそろえました",
        "bottom" => "下をそろえました",
        "same_width" => "幅をそろえました",
        "same_height" => "高さをそろえました",
        "pack_row" => "横の隙間をなくしました",
        "pack_column" => "縦の隙間をなくしました",
        _ => return None,
    })
}

pub type Rect = [f64; 4];

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    if v.len() % 2 == 1 { v[m] } else { (v[m - 1] + v[m]) / 2.0 }
}

/// 選んだ四角を並べ直す(名前 → x, y, w, h)。並びは渡された順のまま
pub fn arrange(boxes: &[(String, Rect)], op: &str) -> Vec<(String, Rect)> {
    let mut out = boxes.to_vec();
    if out.len() < 2 {
        return out;
    }
    let (min, max) = (f64::INFINITY, f64::NEG_INFINITY);
    match op {
        "left" | "top" => {
            let k = (op == "top") as usize;
            let edge = out.iter().map(|b| b.1[k]).fold(min, f64::min);
            out.iter_mut().for_each(|b| b.1[k] = edge);
        }
        "right" | "bottom" => {
            let k = (op == "bottom") as usize;
            let edge = out.iter().map(|b| b.1[k] + b.1[k + 2]).fold(max, f64::max);
            out.iter_mut().for_each(|b| b.1[k] = edge - b.1[k + 2]);
        }
        "same_width" | "same_height" => {
            let k = 2 + (op == "same_height") as usize;
            let mid = median(out.iter().map(|b| b.1[k]).collect());
            out.iter_mut().for_each(|b| b.1[k] = mid);
        }
        "pack_row" | "pack_column" => {
            let k = (op == "pack_column") as usize;
            out.sort_by(|a, b| a.1[k].total_cmp(&b.1[k]).then(a.1[1 - k].total_cmp(&b.1[1 - k])).then_with(|| a.0.cmp(&b.0)));
            let mut at = out[0].1[k];
            for b in &mut out {
                b.1[k] = at;
                at += b.1[k + 2];
            }
        }
        _ => {}
    }
    out
}
