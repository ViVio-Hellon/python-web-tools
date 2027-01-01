//! 画面の受け口。Flask の `app/` と、画面の状態を持つ `packaging_tool/*_session.py`・`presenters/` の移し先。
pub mod frame;
pub mod hub;
pub mod page;
mod routes;
pub mod screens;
pub mod sel;
pub mod web;
pub mod work;
