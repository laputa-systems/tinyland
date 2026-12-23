//! Touchpad engine: raw evdev multitouch events in, pointer motion, scrolling, clicks and gestures out.
//!
//! The module never reads a clock, a file or a device. The caller passes every event with its time to
//! [`Touchpad::event`], reports key presses with [`Touchpad::key_press`], and calls [`Touchpad::advance`]
//! when [`Touchpad::next_deadline`] passes. Nothing on that path allocates.
#![forbid(unsafe_code)]

mod config;
mod contact;
mod device;
mod engine;
mod history;
mod output;
mod slots;
mod trace;
mod units;

#[doc(inline)]
pub use config::{Config, ThreeFingers};
#[doc(inline)]
pub use contact::{ContactView, Role};
#[doc(inline)]
pub use device::{Axis, DeviceInfo};
#[doc(inline)]
pub use engine::Touchpad;
#[doc(inline)]
pub use output::{Button, ButtonState, GestureOutcome, Output, SwipeAxis};
#[doc(inline)]
pub use slots::{RawEvent, SlotState, Snapshot, SyncStatus, MAX_CONTACTS};
#[doc(inline)]
pub use trace::{replay, ParseTraceError, Record, RecordKind, Trace};
#[doc(inline)]
pub use units::{Timestamp, Vec2};
