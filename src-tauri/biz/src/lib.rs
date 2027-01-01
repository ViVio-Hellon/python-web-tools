//! 梱包資材総合ツールの業務の処理(Rust 版)。
//!
//! `docs/Rust移行台帳.md` の 土1〜土6。**まだ exe に組み込んでいない**(画面は Python のまま)。
//! 同じかどうかは、Python の答えを固めた見本(`tests/golden/`。`tools/rust_golden.py` が作る)と全件比べて確かめる。
//! 作りは Coil-tools の `src-tauri/biz` とそろえてある(`pynum` はそのまま使う)。
//!
//! 名前(欄・関数)は、読み比べやすいように Python の元と同じにしてある。
#![allow(non_snake_case, uncommon_codepoints, mixed_script_confusables, confusable_idents)]

// 土1 丸め・文字(取り込みの値の読み替え。元: packaging_tool/import_specs.py)
mod nd_table;
pub use rusqlite::Connection;

pub mod cp932;
pub mod log;
pub mod import_values;
pub mod pynum;
pub mod sqlite_util;
// 土2 取り込み元の読み方(元: packaging_tool/source_db.py)
pub mod source_db;
pub mod sync_sources;
pub mod lot_first_failures;
// 土3 手元DB(元: packaging_tool/db.py)
pub mod local_db;
pub mod sqlite_toolkit;
pub mod pyjson;
// 土4 ログ・エラーの記録(元: packaging_tool/log_names.py・logging_utils.py・trace_log.py・user_log.py)
pub mod logs;
// 土5 設定・管理パスワードの照合(元: packaging_tool/user_settings.py・admin_password.py)
pub mod settings;
pub mod distribution;
pub mod access;
pub mod access_ace;
// 画面の覚え(元: packaging_tool/client_store.py)
pub mod client_store;
// 土6 共有DBへの書き込みの守り(元: packaging_tool/outbox_sync.py・sync_writeback.py・shared_link.py)
pub mod work_lines;
pub mod writeback;
// 業10 メモ(元: packaging_tool/memo_store.py・app/routes/memo.py の API)
pub mod memo_backup;
pub mod memo_store;
// 業9 包装仕様書(元: packaging_tool/spec_sheet.py・app/routes/spec_sheet.py)。取り方は urllib と同じ(pyurl)
pub mod pyurl;
pub mod spec_sheet;
// 業11 の部品(日報の読み方・終わった判定。書き込みは業3 と同じ版でつなぐ)
pub mod nippou;
// 業8 の部品(倉庫連携。画面につなぐのは業2 と同じ版)
pub mod order_comments;
// 実績の送信(共有へ。元: packaging_tool/pattern_sync.py の push・pattern_copies.py)
pub mod pattern_store;
pub mod patterns;
// 業2 取り込み(表を書き換える所)
pub mod imports;
// 業3 予定ロット・業11 日報との突き合わせ
pub mod lot_plans;
// 業3 ロット検索(外注条件の読み替えも)
pub mod lot_query;
pub mod lots;
pub mod outsource;
// 業6 パレット選定の別枠(適合範囲の計算)
pub mod pallet_fit;
pub mod fit_setting;
// 業1 マスタ管理(見る・直す・表と列)と、発火条件の表を共有に用意する所
pub mod master_admin;
// 業4・業5(選定と配置の計算)
pub mod board_usage;
pub mod boards;
pub mod board_select;
pub mod placement;
pub mod tiling;
pub mod angles;
pub mod render;
pub mod reports;
pub mod floor_plan;
pub mod locations;
pub mod materials;
pub mod pallets;
pub mod special;
pub mod trouble;
pub mod user_log;
pub mod cut_requests;
pub mod dedupe;
pub mod order_export;
pub mod stock_reserve;
pub mod warehouse;
// 業8 の道(倉庫連携の API)と、Python からの頼みを受ける所
pub mod warehouse_api;
pub mod stock;
pub mod table_bring;
pub mod test_lots;
