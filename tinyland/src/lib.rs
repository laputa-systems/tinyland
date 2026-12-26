// First, because its macro counts only in the modules after it.
#[macro_use]
mod diagnostics;

pub mod config;
mod damage;
mod dmabuf;
mod input;
mod json;
mod layout;
pub mod output;
mod png;
mod positioner;
mod seat;
mod selection;
pub mod server;
mod shell;
mod shm;
pub mod shutdown;
mod surface;
pub mod touchpad;
