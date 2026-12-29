//! Tinyland desktop clients and their shared Wayland window and drawing code.
// First, because its macro counts only in the modules after it.
#[macro_use]
#[path = "../../tinyland/src/diagnostics.rs"]
pub mod diagnostics;

pub mod bar;
pub mod canvas;
mod client;
mod control;
pub mod entries;
pub mod files;
#[path = "../../tinyland/src/json.rs"]
mod json;
mod keyboard;
pub mod menu;
#[path = "../../tinyland/src/shutdown.rs"]
mod shutdown;
mod view;
pub mod window;
