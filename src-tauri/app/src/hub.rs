//! どの画面からも使うもの(端末の設定・配置図の場所・この端末の名前・表の版)。画面の状態は持たない
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use pt_biz::access::{self, Identity, Rule};
use pt_biz::floor_plan::{self, Plan};
use pt_biz::locations::BasePoint;
use pt_biz::settings::{AdminPassword, UserSettings, DEFAULT_POSITION};
use rusqlite::Connection;

/// 表が変わった回数と、画面が見張る番号(元: `master_state.py`・`auth_state.py`)
#[derive(Default)]
pub struct Revs {
    tables: Mutex<HashMap<String, u64>>,
    pub data: AtomicU64,
    pub auth: AtomicU64,
    /// 管理者として入っているか(見張りが画面の錠を待たずに見る)
    pub admin: std::sync::atomic::AtomicBool,
}
impl Revs {
    pub fn table(&self, name: &str) -> u64 {
        self.tables.lock().unwrap_or_else(|e| e.into_inner()).get(name).copied().unwrap_or(0)
    }
    /// 変わった表を知らせる。マスタなら画面の番号も上げる
    pub fn touch(&self, names: &[String]) {
        let mut t = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        let mut master = false;
        for n in names.iter().filter(|n| !n.is_empty()) {
            *t.entry(n.clone()).or_default() += 1;
            master |= pt_biz::master_admin::managed(n);
        }
        if master {
            self.data.fetch_add(1, Ordering::SeqCst);
        }
    }
    pub fn auth_changed(&self) {
        self.auth.fetch_add(1, Ordering::SeqCst);
    }
}

/// 共有フォルダ・背景の仕事・外枠とのやりとり。既定は「共有がまだ無い端末」
pub trait World: Send + Sync {
    /// 手元の記録を共有へ送る(背景で)
    fn push(&self) {}
    /// アクセス権限を共有から読み直す(待つ上限つき)。読み直せたら true
    fn resync_access(&self, _conn: &Connection) -> bool {
        false
    }
    /// 発注まわりを取り込み直す(待つ上限つき)。`force` は、変わっていなくても読む
    fn catch_up(&self, _conn: &Connection, _wait: f64, _force: bool) {}
    /// 予定ロットだけを取り込み直す(待つ上限つき)
    fn refresh_plans(&self, _conn: &Connection) {}
    /// 日報から作業済みを拾う(間隔が来ていれば)
    fn check_nippou(&self) {}
    /// 包装仕様書を先に取り始める
    fn prefetch_spec(&self, _no: &str) {}
    fn shared_reachable(&self) -> bool {
        false
    }
}
/// 何もつながっていない(試験用)
pub struct Alone;
impl World for Alone {}

pub struct Hub {
    pub settings: UserSettings,
    /// 利用者が直した配置図の場所
    pub floor_plan: PathBuf,
    pub who: Identity,
    pub revs: Revs,
    /// 初めの管理者パスワード(config の値)
    pub admin_default: String,
    /// 共有フォルダ・背景の仕事・外枠
    pub world: Box<dyn World>,
}
impl Hub {
    pub fn plan(&self) -> Plan {
        floor_plan::load(&self.floor_plan)
    }
    pub fn position(&self) -> String {
        self.settings.get_position(DEFAULT_POSITION)
    }
    pub fn base_point(&self, plan: &Plan) -> BasePoint {
        BasePoint::new(self.position(), self.settings.is_position_set(), plan)
    }
    pub fn rules(&self, conn: &Connection) -> Vec<Rule> {
        access::load_rules(conn, false, &[0.2, 0.6, 1.2]).unwrap_or_default()
    }
    pub fn can_order(&self, conn: &Connection) -> bool {
        access::can_order(&self.rules(conn), &self.who)
    }
    pub fn admin_password(&self) -> AdminPassword<'_> {
        AdminPassword { settings: &self.settings, default: self.admin_default.clone() }
    }
}
