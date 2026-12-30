//! Input of agents: virtual pointers and keyboards of clients that were given input (`zwlr_virtual_pointer_v1`,
//! `zwp_virtual_keyboard_v1`).
//!
//! An agent's pointer does what the user's does. Its keys go to the focused window alone, with the agent's own keymap,
//! and never to the compositor's bindings. Input of the user, a lock, the end of the grant and, for a keyboard, another focus or a key of
//! another virtual keyboard cancel a device: what it holds is let go of, and it does nothing more. So an action never
//! goes on where the user interrupted it, or in another window.

use super::pointer::WHEEL_STEP;
use super::{display_error, now_ms, Connection, State};
use crate::input::{self, Motion, PointerFrame};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};
use super::agent_protocols::virtual_keyboard::{
    zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
    zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
};
use super::agent_protocols::virtual_pointer::{
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
};
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::protocol::{wl_keyboard, wl_pointer};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum};

/// How long the user must have been quiet before an agent may act.
pub(super) const USER_QUIET: Duration = Duration::from_secs(1);
pub(super) const MAX_AGENT_DEVICES_PER_CLIENT: usize = 16;
const MAX_KEYMAP_BYTES: u64 = 1 << 20;
const MAX_KEY: u32 = 0x2ff;
const BUTTONS: std::ops::RangeInclusive<u32> = 0x110..=0x117;
/// The most steps of a wheel in one frame.
const MAX_STEPS: i32 = 120;

#[derive(Default)]
struct VirtualPointer {
    buttons: BTreeSet<u16>,
    /// The steps to the bottom and to the right that the next frame scrolls.
    steps: (i32, i32),
}

#[derive(Default)]
struct VirtualKeyboard {
    keymap: Option<(File, u32)>,
    keys: BTreeSet<u16>,
    modifiers: [u32; 4],
}

/// The window that has the keymap of a virtual keyboard.
struct Typing {
    device: ObjectId,
    client: ClientId,
    surface: ObjectId,
}

/// The devices that may still act.
#[derive(Default)]
pub(super) struct AgentInput {
    pointers: HashMap<ObjectId, VirtualPointer>,
    keyboards: HashMap<ObjectId, VirtualKeyboard>,
    typing: Option<Typing>,
    pub(super) user_at: Option<Instant>,
}

impl AgentInput {
    fn full(&self, device: &ObjectId) -> bool {
        self.pointers.keys().chain(self.keyboards.keys()).filter(|id| id.same_client_as(device)).count() >= MAX_AGENT_DEVICES_PER_CLIENT
    }
}

fn read_keymap(fd: OwnedFd, size: u32) -> Result<(File, u32), String> {
    let file = File::from(fd);
    let held = file.metadata().map_err(|error| error.to_string())?;
    // Reading anything else could wait.
    if !held.is_file() { return Err("not a regular file".into()); }
    if u64::from(size) > held.len().min(MAX_KEYMAP_BYTES) { return Err(format!("{size} bytes are more than its file has or than {MAX_KEYMAP_BYTES}")); }
    let mut text = vec![0; size as usize];
    file.read_exact_at(&mut text, 0).map_err(|error| error.to_string())?;
    input::resolve_keymap(text.strip_suffix(&[0]).unwrap_or(&text))
}

impl State {
    pub(super) fn create_agent_input_globals(&self) {
        self.dh.create_global::<State, ZwlrVirtualPointerManagerV1, ()>(2, ());
        self.dh.create_global::<State, ZwpVirtualKeyboardManagerV1, ()>(1, ());
    }

    pub(super) fn user_acts(&mut self) {
        self.agent.user_at = Some(Instant::now());
        self.cancel_agent_input();
    }

    pub(super) fn cancel_agent_input(&mut self) {
        let devices: Vec<ObjectId> = self.agent.pointers.keys().chain(self.agent.keyboards.keys()).cloned().collect();
        for device in devices { self.cancel_agent_device(&device); }
    }

    /// Gives the window that an agent types in the session's keymap back, and ends that keyboard.
    pub(super) fn stop_agent_typing(&mut self) {
        if let Some(device) = self.agent.typing.as_ref().map(|typing| typing.device.clone()) { self.cancel_agent_device(&device); }
    }

    pub(super) fn stop_agent_typing_in(&mut self, surface: &ObjectId) {
        if self.agent.typing.as_ref().is_some_and(|typing| typing.surface == *surface) { self.stop_agent_typing(); }
    }

    fn cancel_agent_device(&mut self, device: &ObjectId) {
        if let Some(pointer) = self.agent.pointers.remove(device) {
            if !pointer.buttons.is_empty() {
                self.pointer_frame(PointerFrame { buttons: pointer.buttons.into_iter().map(|code| (code, false)).collect(), ..Default::default() });
            }
        }
        let Some(keyboard) = self.agent.keyboards.remove(device) else { return };
        let Some(typing) = self.agent.typing.take_if(|typing| typing.device == *device) else { return };
        let serial = self.next_serial();
        let [depressed, latched, locked, group] = self.keyboard.modifiers();
        for seat in self.seats.iter().filter(|seat| seat.resource.client().is_some_and(|client| client.id() == typing.client)) {
            let focused = seat.keyboard_focus.as_ref() == Some(&typing.surface);
            for resource in &seat.keyboards {
                for code in keyboard.keys.iter().filter(|_| focused) {
                    resource.key(serial, now_ms(), u32::from(*code), wl_keyboard::KeyState::Released);
                }
                resource.keymap(wl_keyboard::KeymapFormat::XkbV1, self.keyboard.keymap.as_fd(), self.keyboard.keymap_size);
                if focused { resource.modifiers(serial, depressed, latched, locked, group); }
            }
        }
    }

    /// Whether an agent may act now. A device that tries when it may not is cancelled.
    fn admit_agent(&mut self, device: &ObjectId) -> bool {
        let quiet = self.held.is_empty() && self.agent.user_at.is_none_or(|at| at.elapsed() >= USER_QUIET);
        if quiet && self.agents.allowed.input && !self.locked() { return true; }
        self.cancel_agent_device(device);
        false
    }

    fn agent_pointer(&mut self, device: &ObjectId, request: zwlr_virtual_pointer_v1::Request) {
        use zwlr_virtual_pointer_v1::Request;
        if !self.agent.pointers.contains_key(device) || !self.admit_agent(device) { return; }
        let Some(pointer) = self.agent.pointers.get_mut(device) else { return };
        let mut scroll = |axis, steps: i32| {
            let steps = steps.clamp(-MAX_STEPS, MAX_STEPS);
            match axis {
                WEnum::Value(wl_pointer::Axis::VerticalScroll) => pointer.steps.0 = steps,
                WEnum::Value(wl_pointer::Axis::HorizontalScroll) => pointer.steps.1 = steps,
                _ => {}
            }
        };
        let frame = match request {
            Request::Motion { dx, dy, .. } => PointerFrame { motion: Some(Motion::Relative { dx, dy }), ..Default::default() },
            Request::MotionAbsolute { x, y, x_extent, y_extent, .. } if x_extent > 0 && y_extent > 0 => {
                // The pixel x of an output that is x_extent pixels wide.
                let along = |at: u32, extent: u32, size: u32| f64::from(at) * f64::from(size) / f64::from(extent) / f64::from(size.saturating_sub(1).max(1));
                let motion = Motion::Absolute { x: along(x, x_extent, self.out_size.0), y: along(y, y_extent, self.out_size.1) };
                PointerFrame { motion: Some(motion), ..Default::default() }
            }
            Request::Button { button, state: WEnum::Value(state), .. } if BUTTONS.contains(&button) => {
                let (code, down) = (button as u16, state == wl_pointer::ButtonState::Pressed);
                if !(if down { pointer.buttons.insert(code) } else { pointer.buttons.remove(&code) }) { return; }
                PointerFrame { buttons: vec![(code, down)], ..Default::default() }
            }
            Request::Axis { axis, value, .. } => return scroll(axis, (value / WHEEL_STEP).round() as i32),
            Request::AxisDiscrete { axis, discrete, .. } => return scroll(axis, discrete),
            Request::Frame => {
                let (down, right) = std::mem::take(&mut pointer.steps);
                PointerFrame { wheel: (-down, right), ..Default::default() }
            }
            _ => return,
        };
        if !frame.is_empty() { self.pointer_frame(frame); }
    }

    fn agent_key(&mut self, device: &ObjectId, code: u16, state: wl_keyboard::KeyState) {
        if !self.admit_agent(device) { return; }
        let target = self.active_surface().and_then(|surface| Some((self.client_of_surface(&surface)?, surface)));
        let Some((client, surface)) = target else { return self.cancel_agent_device(device) };
        let Some(keyboard) = self.agent.keyboards.get_mut(device) else { return };
        let changed = if state == wl_keyboard::KeyState::Pressed { keyboard.keys.insert(code) } else { keyboard.keys.remove(&code) };
        if !changed { return; }
        let starts = self.agent.typing.as_ref().is_none_or(|typing| typing.device != *device);
        if starts { self.stop_agent_typing(); }
        let serial = self.next_serial();
        let Some(VirtualKeyboard { keymap: Some((file, size)), modifiers: [depressed, latched, locked, group], .. }) = self.agent.keyboards.get(device) else { return };
        for resource in self.seats.iter().filter(|seat| seat.keyboard_focus.as_ref() == Some(&surface)).flat_map(|seat| &seat.keyboards) {
            if starts {
                resource.keymap(wl_keyboard::KeymapFormat::XkbV1, file.as_fd(), *size);
                resource.modifiers(serial, *depressed, *latched, *locked, *group);
            }
            resource.key(serial, now_ms(), u32::from(code), state);
        }
        if starts { self.agent.typing = Some(Typing { device: device.clone(), client, surface }); }
    }

    fn agent_modifiers(&mut self, device: &ObjectId, modifiers: [u32; 4]) {
        if !self.admit_agent(device) { return; }
        let Some(keyboard) = self.agent.keyboards.get_mut(device) else { return };
        keyboard.modifiers = modifiers;
        // A window that it does not type in is told with the first key.
        let Some(surface) = self.agent.typing.as_ref().filter(|typing| typing.device == *device).map(|typing| typing.surface.clone()) else { return };
        let serial = self.next_serial();
        let [depressed, latched, locked, group] = modifiers;
        for resource in self.seats.iter().filter(|seat| seat.keyboard_focus.as_ref() == Some(&surface)).flat_map(|seat| &seat.keyboards) {
            resource.modifiers(serial, depressed, latched, locked, group);
        }
    }
}

macro_rules! input_global {
    ($($manager:ty),*) => {$(
        impl GlobalDispatch<$manager, ()> for State {
            fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<$manager>, _: &(), init: &mut DataInit<'_, Self>) {
                init.init(resource, ());
            }
            fn can_view(client: Client, _: &()) -> bool { client.get_data::<Connection>().is_some_and(|connection| connection.input) }
        }
    )*};
}

input_global!(ZwlrVirtualPointerManagerV1, ZwpVirtualKeyboardManagerV1);

const TOO_MANY: &str = "too many virtual input devices";

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for State {
    fn request(state: &mut Self, _: &Client, manager: &ZwlrVirtualPointerManagerV1, request: zwlr_virtual_pointer_manager_v1::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        use zwlr_virtual_pointer_manager_v1::Request;
        // The session has one seat and one output.
        let (Request::CreateVirtualPointer { id, .. } | Request::CreateVirtualPointerWithOutput { id, .. }) = request else { return };
        let device = init.init(id, ()).id();
        if state.agent.full(&device) { return display_error::post(manager, display_error::DisplayError::NoMemory, TOO_MANY); }
        state.agent.pointers.insert(device, VirtualPointer::default());
    }
}

impl Dispatch<ZwlrVirtualPointerV1, ()> for State {
    fn request(state: &mut Self, _: &Client, resource: &ZwlrVirtualPointerV1, request: zwlr_virtual_pointer_v1::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        state.agent_pointer(&resource.id(), request);
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &ZwlrVirtualPointerV1, _: &()) { state.cancel_agent_device(&resource.id()); }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for State {
    fn request(state: &mut Self, _: &Client, manager: &ZwpVirtualKeyboardManagerV1, request: zwp_virtual_keyboard_manager_v1::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        let zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { id, .. } = request;
        let device = init.init(id, ()).id();
        if state.agent.full(&device) { return display_error::post(manager, display_error::DisplayError::NoMemory, TOO_MANY); }
        state.agent.keyboards.insert(device, VirtualKeyboard::default());
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for State {
    fn request(state: &mut Self, _: &Client, resource: &ZwpVirtualKeyboardV1, request: zwp_virtual_keyboard_v1::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        use zwp_virtual_keyboard_v1::{Error, Request};
        let device = resource.id();
        let Some(keyboard) = state.agent.keyboards.get_mut(&device) else { return };
        match request {
            Request::Keymap { format, fd, size } => {
                if keyboard.keymap.is_some() {
                    return display_error::post(resource, display_error::DisplayError::Implementation, "a virtual keyboard keeps its first keymap");
                }
                match read_keymap(fd, size) {
                    Ok(keymap) if format == wl_keyboard::KeymapFormat::XkbV1 as u32 => keyboard.keymap = Some(keymap),
                    Ok(_) => eprintln!("agent keymap: unknown format {format}"),
                    Err(error) => eprintln!("agent keymap: {error}"),
                }
            }
            Request::Key { .. } | Request::Modifiers { .. } if keyboard.keymap.is_none() => resource.post_error(Error::NoKeymap, "no usable keymap was given"),
            Request::Key { key, state: 0, .. } if key <= MAX_KEY => state.agent_key(&device, key as u16, wl_keyboard::KeyState::Released),
            Request::Key { key, state: 1, .. } if key <= MAX_KEY => state.agent_key(&device, key as u16, wl_keyboard::KeyState::Pressed),
            Request::Modifiers { mods_depressed, mods_latched, mods_locked, group } => state.agent_modifiers(&device, [mods_depressed, mods_latched, mods_locked, group]),
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &ZwpVirtualKeyboardV1, _: &()) { state.cancel_agent_device(&resource.id()); }
}
