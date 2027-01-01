//! いまの作業(ロット・寸法・倉庫へ渡す下書き)。画面をまたいで使う(元: `packaging_tool/work_context.py`)
use chrono::{Datelike, Local, NaiveDate};
use pt_biz::log;
use pt_biz::lots::Found;
use serde_json::{json, Map, Value as J};

const NAME: &str = "packaging_tool.work_context";
pub type Order = Map<String, J>;

#[derive(Default, Clone)]
pub struct Work {
    pub lot_no: String,
    pub is_ex: bool,
    pub spec: String,
    pub lot_size: (f64, f64),
    pub lot_day: Option<NaiveDate>,
    /// 製品の幅・丈
    pub product: (i64, i64),
    pub pallet_label: String,
    pub fatigue: bool,
    pub expanded: bool,
    pub orders: Vec<Order>,
    pub orders_restored: bool,
    pub map_items: Vec<J>,
    pub map_arrived: bool,
    pub stock_size: Option<(i64, i64)>,
    pub picked_order: String,
    pub box_picks: std::collections::HashMap<String, String>,
}

impl Work {
    fn clear(&mut self) {
        self.product = (0, 0);
        self.pallet_label.clear();
        self.expanded = false;
        self.orders.clear();
        self.map_items.clear();
        self.map_arrived = false;
        self.stock_size = None;
        self.picked_order.clear();
    }
    pub fn apply_lot(&mut self, r: Option<&Found>) {
        let Some(r) = r.filter(|r| r.found) else { return self.forget_lot() };
        if r.lot.lot_no != self.lot_no {
            self.clear();
        }
        self.lot_no = r.lot.lot_no.clone();
        self.is_ex = r.odr.is_ex;
        self.spec = r.odr.spec.clone();
        self.lot_size = (r.lot.size.1, r.lot.size.2);
        self.lot_day = Some(Local::now().date_naive());
        log::info(NAME, &format!("作業中のロット: {} (EX={})", self.lot_no, pt_biz::boards::yes(self.is_ex)));
    }
    pub fn forget_lot(&mut self) {
        if !self.lot_no.is_empty() {
            log::info(NAME, &format!("ロットが見つからないので作業中のロット {} を外します", self.lot_no));
        }
        self.clear();
        self.lot_no.clear();
        self.is_ex = false;
        self.spec.clear();
        self.lot_size = (0.0, 0.0);
        self.lot_day = None;
    }
    pub fn set_map_items(&mut self, items: Vec<J>) {
        log::info(NAME, &format!("置き場をまとめて見る: {}件 (Lot {})", items.len(), self.lot_no));
        self.map_items = items;
        self.map_arrived = true;
    }
    pub fn pick_order(&mut self, lot_no: &str, order_no: &str) -> bool {
        if lot_no.is_empty() || lot_no != self.lot_no || order_no.is_empty() {
            return false;
        }
        self.picked_order = order_no.into();
        log::info(NAME, &format!("選んだオーダー: {order_no} (Lot {lot_no})"));
        true
    }
    pub fn set_stock_size(&mut self, size: (i64, i64)) {
        self.stock_size = Some(size);
        log::info(NAME, &format!("在庫を見る: {}×{} (Lot {})", size.0, size.1, self.lot_no));
    }
    pub fn set_orders(&mut self, orders: Vec<Order>) {
        self.orders = orders;
        self.orders_restored = false;
        log::info(NAME, &format!("倉庫送信の下書き: {}行 (Lot {})", self.orders.len(), self.lot_no));
    }
    pub fn drop_orders(&mut self) {
        self.orders_restored = false;
        if !self.orders.is_empty() {
            log::info(NAME, &format!("倉庫送信の下書きを手放しました: {}行 (Lot {})", self.orders.len(), self.lot_no));
        }
        self.orders.clear();
    }
    pub fn can_expand(&self) -> bool {
        !self.lot_no.is_empty() && self.lot_size.0 != 0.0 && self.lot_size.1 != 0.0
    }
    /// 資材展開(ロットの寸法を製品の寸法にする)
    pub fn expand(&mut self) -> bool {
        if !self.can_expand() {
            return false;
        }
        let n = |v: f64| v.round_ties_even() as i64;
        self.product = (n(self.lot_size.0), n(self.lot_size.1));
        self.expanded = true;
        log::info(NAME, &format!("資材展開: Lot {} 製品サイズ {}×{}", self.lot_no, self.product.0, self.product.1));
        true
    }
    pub fn ribbon(&self) -> J {
        let or = |s: &str, d: &str| if s.is_empty() { d.to_string() } else { s.to_string() };
        let product = if self.product.0 != 0 && self.product.1 != 0 { format!("{}×{}", self.product.0, self.product.1) } else { String::new() };
        let mut modes = vec![];
        if let Some(day) = self.lot_day.filter(|d| !self.lot_no.is_empty() && *d != Local::now().date_naive()) {
            modes.push(json!({"text": format!("{}/{}から", day.month(), day.day()), "kind": "info"}));
        }
        if self.is_ex {
            modes.push(json!({"text": "EX", "kind": "ex"}));
        }
        if self.fatigue {
            modes.push(json!({"text": "疲労度優先", "kind": "fatigue"}));
        }
        json!({"lot": or(&self.lot_no, "—"), "pallet": or(&self.pallet_label, "未設定"), "product": or(&product, "未設定"), "modes": modes})
    }
    pub fn to_json(&self) -> J {
        json!({"lot_no": self.lot_no, "is_ex": self.is_ex, "packaging_spec": self.spec, "lot_width": self.lot_size.0, "lot_length": self.lot_size.1, "product_width": self.product.0, "product_length": self.product.1,
            "pallet_label": self.pallet_label, "fatigue": self.fatigue, "expanded": self.expanded, "ribbon": self.ribbon()})
    }
}
