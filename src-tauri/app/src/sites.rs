//! 取り込み元・出力先の置き場所(元: `config.py` の場所の決め方・`sync_sources.py` の探す所)。設定を毎回見る
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use pt_biz::pynum::strip;
use pt_biz::settings::UserSettings;
use pt_biz::source_db::{self as sdb, LedgerPlaces};
use pt_biz::sync_sources::{self, Names};
use pt_biz::{imports, nippou};
use serde_json::Value as J;

const LS4_FILE: &str = "LS4LOT.sqlite3";

/// 設定に無いときの場所と名前(起動のときに決まる)
#[derive(Debug, Clone, Default)]
pub struct Defaults {
    pub master: PathBuf,
    pub kanban: PathBuf,
    pub threshold: PathBuf,
    pub lot: PathBuf,
    pub export: PathBuf,
    pub names: Names,
    /// ログの既定の出力先と、それが環境変数で決められているか
    pub logs: PathBuf,
    pub logs_locked: bool,
}

pub struct Sites {
    pub settings: Arc<UserSettings>,
    /// アプリの置き場所(相対の道はここから)
    pub base: PathBuf,
    /// この端末の置き場所(`backup`・`work` など)
    pub local: PathBuf,
    pub defaults: Defaults,
    /// 設定で選んだログの出力先(既定なら None)と、選んだ所に書けない理由
    pub log_to: RwLock<(Option<PathBuf>, String)>,
    pub pc: String,
    pub version: String,
}

pub fn resolve(base: &Path, text: &str) -> Option<PathBuf> {
    let t = strip(text).trim_matches('"');
    if t.is_empty() {
        return None;
    }
    let home = || std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let p = match t.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => home().map(|h| h.join(rest.trim_start_matches(['/', '\\']))).unwrap_or_else(|| t.into()),
        _ => PathBuf::from(t),
    };
    Some(if p.is_absolute() { p } else { base.join(p) })
}

impl Sites {
    fn text(&self, key: &str) -> Option<String> {
        self.settings.get(key)?.as_str().map(strip).filter(|s| !s.is_empty()).map(String::from)
    }
    fn dir(&self, key: &str) -> Option<PathBuf> {
        resolve(&self.base, &self.text(key)?)
    }
    pub fn names(&self) -> &Names {
        &self.defaults.names
    }
    pub fn master(&self) -> PathBuf {
        self.dir("master_db_dir").or_else(|| self.dir("accdb_dir")).unwrap_or_else(|| self.defaults.master.clone())
    }
    pub fn kanban(&self) -> PathBuf {
        self.dir("kanban_db_dir").unwrap_or_else(|| self.defaults.kanban.clone())
    }
    pub fn threshold(&self) -> PathBuf {
        self.dir("threshold_db_dir").unwrap_or_else(|| self.defaults.threshold.clone())
    }
    pub fn lot(&self) -> PathBuf {
        self.dir("lot_db_dir").unwrap_or_else(|| self.defaults.lot.clone())
    }
    pub fn lot2(&self) -> Option<PathBuf> {
        self.dir("lot_db_dir2")
    }
    /// 2つ目の置き場所のファイル名(表, 名前)
    pub fn lot2_files(&self) -> Vec<(String, String)> {
        let set = self.settings.get("lot_db2_files").unwrap_or(J::Null);
        imports::lot_files().into_iter().map(|(t, f)| {
            let own = set[&t].as_str().map(strip).filter(|s| !s.is_empty()).map(String::from);
            (t, own.unwrap_or(f))
        }).collect()
    }
    /// 見に行くフォルダ(1つ目・2つ目)
    pub fn lot_dirs(&self) -> Vec<PathBuf> {
        let mut v = vec![self.lot()];
        v.extend(self.lot2().filter(|d| *d != v[0]));
        v
    }
    pub fn export(&self) -> PathBuf {
        self.dir("export_dir").unwrap_or_else(|| self.defaults.export.clone())
    }
    pub fn order_csv(&self) -> PathBuf {
        self.dir("order_csv_dir").unwrap_or_else(|| self.export())
    }
    pub fn nippou(&self) -> Option<PathBuf> {
        self.dir("nippou_db_dir")
    }
    pub fn nippou_file(&self) -> Option<PathBuf> {
        nippou::find_file(self.nippou().as_deref())
    }
    pub fn ls4(&self) -> Option<PathBuf> {
        self.dir("ls4_db_dir")
    }
    pub fn ls4_name(&self) -> String {
        self.text("ls4_db_name").unwrap_or_else(|| LS4_FILE.into())
    }
    pub fn ls4_name2(&self) -> String {
        self.settings.get("lot_db2_files").and_then(|v| v["LS4LOT"].as_str().map(|s| strip(s).to_string())).filter(|s| !s.is_empty()).unwrap_or_else(|| LS4_FILE.into())
    }

    pub fn find_material(&self) -> Option<PathBuf> {
        sync_sources::find_material_db(&self.master(), self.names())
    }
    pub fn material_missing_why(&self) -> String {
        sync_sources::material_db_missing_why(&self.master(), self.names())
    }
    pub fn find_kanban(&self) -> Option<PathBuf> {
        sdb::find(&self.kanban(), &[&self.names().kanban])
    }
    pub fn find_threshold(&self) -> Option<PathBuf> {
        sdb::find(&self.threshold(), &[&self.names().threshold])
    }
    /// 仕掛台帳(表, ファイル)。1つ目の置き場所だけ
    pub fn find_lots(&self) -> Vec<(String, PathBuf)> {
        let dir = self.lot();
        let found = imports::lot_files().into_iter().filter_map(|(t, f)| sdb::find(&dir, &[&f]).map(|p| (t, p))).collect();
        if sdb::listing_of(&dir).is_none() {
            pt_biz::log::warn("packaging_tool.data_sync.sources", &format!("仕掛台帳の1つ目の置き場所を読めません({})", dir.display()));
        }
        found
    }
    pub fn find_lots2(&self) -> Vec<(String, PathBuf)> {
        match self.lot2() {
            Some(d) if d != self.lot() => self.lot2_files().into_iter().filter_map(|(t, f)| sdb::find_named(&d, &f).map(|p| (t, p))).collect(),
            _ => vec![],
        }
    }
    /// 仕掛台帳は手元へ写してから読む(共有の上で直接開かない)。その見分けに使う
    pub fn ledger(&self) -> LedgerPlaces {
        let mut folders = self.lot_dirs();
        let mut names: Vec<String> = imports::lot_files().into_iter().chain(self.lot2_files()).map(|x| x.1).collect();
        names.push(self.ls4_name2());
        if let Some(d) = self.ls4() {
            folders.push(d);
            names.push(self.ls4_name());
        }
        LedgerPlaces { folders, stems: names.iter().map(|n| sdb::stem_of(n).to_lowercase()).collect() }
    }
    pub fn logs(&self) -> PathBuf {
        self.log_to.read().unwrap_or_else(|e| e.into_inner()).0.clone().unwrap_or_else(|| self.defaults.logs.clone())
    }
    /// きょうの取り込み診断
    pub fn diag(&self) -> PathBuf {
        self.logs().join(pt_biz::logs::diag_log(chrono::Local::now().date_naive(), &self.pc))
    }
}
