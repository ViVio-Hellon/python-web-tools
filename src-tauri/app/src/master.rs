//! マスタを直せるかと、直す先(元: `master_common.py` の `can_edit`・`source_for`)
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use pt_biz::access::{mode_label, mode_permission, Resolver, MATERIAL, TABLE as RIGHTS};
use pt_biz::imports;
use pt_biz::master_admin::Places;
use pt_biz::sqlite_toolkit::now_db_string;

use crate::sel::Env;

/// 直せない理由(直せるなら None)
pub fn refused(e: Env, table: &str) -> Option<String> {
    let (grant, admin) = (Resolver::default().resolve(e.conn, &e.hub.who), e.hub.revs.admin.load(Ordering::SeqCst));
    let material = mode_label(MATERIAL);
    if !grant.has_master {
        return (!admin).then(|| format!("マスタを直すには管理者パスワードが要ります。設定画面の「マスタ編集の認証」でパスワードを入れてください({RIGHTS} に本ツールの権限の行がまだ無いので、資材モードは問いません)。"));
    }
    if table == RIGHTS {
        return (!admin).then(|| format!("{RIGHTS} は書き間違えると誰も直せなくなるおそれがあるので、管理者パスワードを入れないと直せません(モードは問いません)。設定画面の「パスワード」タブ「マスタ編集の認証」でパスワードを入れてから、もう一度この面を開いてください。"));
    }
    if !grant.allows_mode(MATERIAL) {
        return Some(format!("マスタを直せるのは{material}モードを持つ端末だけです。{RIGHTS} に {} と {} の行を足してください。(いまの権限は「いまの状態」の面で確かめられます)", grant.identity.label(), mode_permission(MATERIAL)));
    }
    (!admin).then(|| format!("{material}モードに加えて、管理者パスワードを入れないと直せません。設定画面の「パスワード」タブ「マスタ編集の認証」でパスワードを入れてから、もう一度この面を開いてください。"))
}

/// その表を直す先と、書く人。`path` を渡せばそのファイル
pub fn places(e: Env, table: &str, path: Option<&Path>) -> Places {
    let sites = &e.hub.world.sync.sites;
    let refused = refused(e, table);
    if refused.is_some() {
        return Places { refused, ..Places::default() };
    }
    let threshold = imports::table_list("threshold").iter().any(|t| t == table);
    let (found, label, dir): (Option<PathBuf>, String, PathBuf) = if threshold {
        (sites.find_threshold(), format!("パレット閾値マスタ({})", sites.names().threshold), sites.threshold())
    } else {
        (sites.find_material(), format!("梱包資材マスタ({})", sites.names().material), sites.master())
    };
    Places {
        material: if threshold || path.is_some() { sites.find_material() } else { found.clone() },
        path: path.map(PathBuf::from).or(found), label, dir: dir.display().to_string(), refused: None, admin: e.hub.revs.admin.load(Ordering::SeqCst),
        pc: e.hub.who.pc_name.clone(), backup: sites.local.join("backup"), diag: Some(sites.diag()), now: now_db_string(),
    }
}
