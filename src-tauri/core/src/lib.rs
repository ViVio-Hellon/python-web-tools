//! 梱包資材総合ツールの外枠のうち、窓と関係の無い部分(VER4.10.0。連携契約 v1 の第1段)。
//!
//! ```text
//! cli      … 引数を読み、入口(窓 / --browser / --status / --stop / --check / --can-ask)へ振り分ける
//! control  … 連携契約 v1 の通知・状態・停止(別に起こした exe とのやりとりは runtime\ のファイル)
//! instance … 1台で1つだけ動かす錠(窓もブラウザ版も同じ1つ)
//! router   … 画面の要求の振り分け(Axum)。静的ファイルとメモの控えはここ、ほかは業務の処理へ
//! memo     … メモの未送信の変更の控え(外枠が直接ファイルに書く。落ちても残る)
//! web      … ブラウザ版の待ち受け(127.0.0.1・OS が選んだポート)
//! bridge   … 業務の処理への通り道
//! native   … 業務の処理(`pt_app`)をこの exe の中だけで動かす
//! legacy   … 4.9.10 以前の版が残っているときの片付け
//! ```
//!
//! 作りは Coil-tools(コイル梱包ツール)の `src-tauri/core` とそろえてある。
pub mod bridge;
pub mod cli;
pub mod config;
pub mod control;
pub mod instance;
mod legacy;
mod native;
pub mod logs;
pub mod memo;
pub mod pages;
pub mod process;
pub mod router;
pub mod web;
