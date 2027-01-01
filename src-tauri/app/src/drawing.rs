//! 図の手直し(棚検索の配置図・簡易在庫の保管位置マップに共通。元: `layout_session.py` `pallet_map_session.py` の同じ部分)
use std::path::PathBuf;

use pt_biz::floor_plan::{self as fp, Background, Plan, Rect};
use pt_biz::log;
use pt_biz::pynum::strip;
use serde_json::Value as J;

use crate::sel::{done, no, Op, BAD_INPUT, FAILED, NOT_LISTED};

/// 図の種類ごとに違うところ
pub struct Kind {
    log: &'static str,
    /// 図の名前
    name: &'static str,
    /// 図に置く物の名前
    pub thing: &'static str,
    /// 保存していないときの呼び名
    pub unsaved: &'static str,
    /// 足した物の大きさ
    size: (f64, f64),
    load: fn(&std::path::Path) -> Plan,
    json: fn(&Plan) -> J,
}
pub static SHELVES: Kind = Kind { log: "packaging_tool.layout_session", name: "配置図", thing: "置き場", unsaved: "棚検索の配置図", size: (18.0, 18.0), load: fp::load, json: Plan::to_json };
pub static PALLETS: Kind = Kind { log: "packaging_tool.pallet_map_session", name: "保管位置マップ", thing: "保管位置", unsaved: "簡易在庫の保管位置マップ", size: (24.0, 36.0), load: fp::load_pallets, json: fp::pallets_json };

pub struct Drawing {
    pub kind: &'static Kind,
    file: PathBuf,
    pub plan: Plan,
    pub editing: bool,
    pub dirty: bool,
}

impl Drawing {
    pub fn open(kind: &'static Kind, file: PathBuf) -> Drawing {
        let plan = (kind.load)(&file);
        log::info(kind.log, &format!("{}のセッションを開始しました", if kind.name == "配置図" { "棚検索" } else { kind.name }));
        Drawing { kind, file, plan, editing: false, dirty: false }
    }
    pub fn plan_json(&self) -> J {
        (self.kind.json)(&self.plan)
    }
    pub fn require(&self) -> Result<(), Op> {
        if self.editing { Ok(()) } else { Err(no("先に「配置編集」をONにしてください。", BAD_INPUT)) }
    }
    pub fn absent(&self, name: &str) -> Op {
        no(format!("{name} は{}にありません。", self.kind.name), NOT_LISTED)
    }
    fn place(&self, name: &str) -> Result<Rect, Op> {
        self.plan.item(name).map(|i| [i.x, i.y, i.w, i.h]).ok_or_else(|| self.absent(name))
    }
    /// 切るときに直したままなら保存する
    pub fn set_editing(&mut self, on: bool) -> Op {
        if !on && self.editing && self.dirty {
            let saved = self.save();
            if !saved.ok {
                return no(format!("{}編集はそのまま続けています。「配置を保存」をもう一度押してください。", saved.message), saved.reason);
            }
            self.editing = false;
            return done(format!("編集を終わりました。{}を保存しました", self.kind.name));
        }
        self.editing = on;
        done(if on { "配置編集: ON" } else { "配置編集: OFF" })
    }
    pub fn shift(&mut self, name: &str, x: f64, y: f64) -> Result<Op, Op> {
        self.require()?;
        let [_, _, w, h] = self.place(name)?;
        let (x, y) = fp::clamp_point(x, y, w, h, self.plan.width, self.plan.height);
        self.plan.move_item(name, x, y);
        self.dirty = true;
        Ok(done(""))
    }
    pub fn resize(&mut self, name: &str, w: f64, h: f64) -> Result<Op, Op> {
        self.require()?;
        let [x, y, ..] = self.place(name)?;
        let (w, h) = fp::clamp_size(w, h, self.plan.width, self.plan.height);
        self.plan.resize_item(name, w, h);
        let (x, y) = fp::clamp_point(x, y, w, h, self.plan.width, self.plan.height);
        self.plan.move_item(name, x, y);
        self.dirty = true;
        Ok(done(""))
    }
    pub fn arrange(&mut self, names: &[String], op: &str) -> Result<Op, Op> {
        self.require()?;
        let label = fp::arrange_label(op).ok_or_else(|| no("その並べ方はありません。", BAD_INPUT))?;
        let mut once: Vec<&String> = Vec::new();
        names.iter().for_each(|n| if !once.contains(&n) { once.push(n) });
        if once.len() < 2 {
            return Err(no("Shift+クリックで2つ以上選んでから押してください。", BAD_INPUT));
        }
        let boxes = once.iter().map(|n| Ok((n.to_string(), self.place(n)?))).collect::<Result<Vec<_>, Op>>()?;
        for (name, [x, y, w, h]) in fp::arrange(&boxes, op) {
            if boxes.iter().any(|b| b.0 == name && b.1[2..] != [w, h]) {
                self.resize(&name, w, h)?;
            }
            self.shift(&name, x, y)?;
        }
        Ok(done(format!("{label}({}件)", once.len())))
    }
    pub fn place_background(&mut self, x: f64, y: f64, scale: f64) -> Result<Op, Op> {
        self.require()?;
        let b = &mut self.plan.background;
        (b.x, b.y, b.scale) = (fp::round(x, 1), fp::round(y, 1), fp::round(fp::clamp_scale(scale), 3));
        self.dirty = true;
        Ok(done(""))
    }
    pub fn set_background(&mut self, image: String) -> Result<Op, Op> {
        self.require()?;
        let said = if image.is_empty() { "背景画像を外しました" } else { "背景画像を差し替えました" };
        self.plan.background = Background { image, ..Background::default() };
        self.dirty = true;
        Ok(done(said))
    }
    /// 図の中央に1つ足す
    pub fn add(&mut self, name: &str) -> Result<Op, Op> {
        self.require()?;
        let (name, k) = (strip(name), self.kind);
        if name.is_empty() {
            return Err(no(format!("{}の名前を入力してください。", k.thing), BAD_INPUT));
        }
        if self.plan.item(name).is_some() {
            return Err(no(format!("{name} はすでにあります。"), BAD_INPUT));
        }
        self.plan.add_item(name, self.plan.width / 2.0, self.plan.height / 2.0, k.size.0, k.size.1);
        self.dirty = true;
        log::info(k.log, &format!("{}を追加しました: {name}", k.thing));
        Ok(done(format!("{name} を図の中央に置きました。動かしてください")))
    }
    pub fn remove(&mut self, name: &str) -> Result<Op, Op> {
        self.require()?;
        if !self.plan.remove_item(name) {
            return Err(self.absent(name));
        }
        self.dirty = true;
        log::info(self.kind.log, &format!("{}を削除しました: {name}", self.kind.thing));
        Ok(done(format!("{name} を消しました")))
    }
    pub fn write(&self) -> bool {
        fp::write_json(&self.file, &(self.kind.json)(&self.plan))
    }
    pub fn save(&mut self) -> Op {
        let name = self.kind.name;
        if !self.write() {
            return no(match fp::blocked_why(&self.file) {
                Some(why) => format!("{name}を保存しませんでした。開いたときに、この端末で直した{name}を読めなかったためです(直した図を上書きしないように)。開き直してください: {why}"),
                None => format!("{name}を保存できませんでした。"),
            }, FAILED);
        }
        self.dirty = false;
        log::info(self.kind.log, &format!("{name}を保存しました"));
        done(format!("{name}を保存しました"))
    }
    /// 出荷時の図に戻す
    pub fn reset(&mut self) -> Op {
        fp::drop_user_file(&self.file);
        self.plan = (self.kind.load)(&self.file);
        self.dirty = false;
        log::info(self.kind.log, &format!("{}を既定に戻しました", self.kind.name));
        done("出荷時の配置に戻しました")
    }
}
