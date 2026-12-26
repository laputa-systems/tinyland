// A session without devices leaves parts of the compositor unused. The full build still reports code that nothing uses.
#![cfg_attr(not(feature = "physical"), allow(dead_code))]

// First, because its macro counts only in the modules after it.
#[macro_use]
pub mod diagnostics;

pub mod config;
mod damage;
#[cfg(feature = "physical")]
mod display_watch;
mod dmabuf;
mod input;
mod json;
mod keys;
mod layout;
#[cfg(feature = "physical")]
pub mod output;
mod png;
mod positioner;
#[cfg(feature = "physical")]
mod seat;
mod selection;
pub mod server;
mod shell;
mod shm;
pub mod shutdown;
mod surface;
pub mod touchpad;
