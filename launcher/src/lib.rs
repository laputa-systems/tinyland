//! The launcher and the bar of a Tinyland desktop session, and what they share to draw their windows.
pub mod bar;
pub mod canvas;
mod client;
mod control;
pub mod entries;
#[path = "../../tinyland/src/json.rs"]
mod json;
mod keyboard;
pub mod menu;
mod view;
pub mod window;
