//! 画面の受け口。Flask の `app/` と、画面の状態を持つ `packaging_tool/*_session.py`・`presenters/` の移し先。
pub mod bounded;
pub mod drawing;
pub mod frame;
pub mod hub;
pub mod works;
pub mod world;
pub mod sync;
pub mod sites;
pub mod inventory;
pub mod master;
pub mod page;
pub mod shelf;
mod routes;
pub mod screens;
pub mod sel;
pub mod web;
pub mod work;
