//! Keyboards and pointers read from evdev nodes.

#[cfg(test)]
use super::fake;
use super::touchpad::TouchpadReader;
use super::{InputEvent, Lights, Motion, PointerFrame, BTN_LEFT};
use evdev::{AbsoluteAxisCode, AttributeSetRef, Device, EventType, KeyCode, LedCode, RelativeAxisCode, SynchronizationCode};
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::SystemTime;

const BTN_TASK: u16 = 0x117;
const BTN_MISC: u16 = 0x100;
const BTN_GEAR_UP: u16 = 0x151;
/// Those of joysticks and gamepads.
const GAME_BUTTONS: std::ops::RangeInclusive<u16> = 0x120..=0x13f;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AbsRange {
    minimum: i32,
    maximum: i32,
}

impl AbsRange {
    fn new(minimum: i32, maximum: i32) -> Option<Self> {
        (maximum > minimum).then_some(AbsRange { minimum, maximum })
    }

    fn normalize(&self, value: i32) -> f64 {
        let clamped = value.clamp(self.minimum, self.maximum);
        f64::from(clamped - self.minimum) / f64::from(self.maximum - self.minimum)
    }
}

#[derive(Debug)]
enum Axes {
    Absolute { x: AbsRange, y: AbsRange, position: (f64, f64) },
    Relative,
}

#[derive(Debug)]
pub(crate) struct PointerReader {
    axes: Axes,
    pending: PointerFrame,
}

impl PointerReader {
    fn absolute(x: AbsRange, y: AbsRange, start: (i32, i32)) -> Self {
        let position = (x.normalize(start.0), y.normalize(start.1));
        PointerReader { axes: Axes::Absolute { x, y, position }, pending: PointerFrame::default() }
    }

    fn relative() -> Self {
        PointerReader { axes: Axes::Relative, pending: PointerFrame::default() }
    }

    fn feed(&mut self, event: &evdev::InputEvent) -> Option<PointerFrame> {
        match (event.event_type(), &mut self.axes) {
            (EventType::ABSOLUTE, Axes::Absolute { x, y, position }) => {
                if event.code() == AbsoluteAxisCode::ABS_X.0 {
                    position.0 = x.normalize(event.value());
                } else if event.code() == AbsoluteAxisCode::ABS_Y.0 {
                    position.1 = y.normalize(event.value());
                } else {
                    return None;
                }
                self.pending.motion = Some(Motion::Absolute { x: position.0, y: position.1 });
            }
            (EventType::RELATIVE, axes) => {
                let code = RelativeAxisCode(event.code());
                let value = event.value();
                let delta = match code {
                    RelativeAxisCode::REL_X => (f64::from(value), 0.0),
                    RelativeAxisCode::REL_Y => (0.0, f64::from(value)),
                    RelativeAxisCode::REL_WHEEL => {
                        self.pending.wheel.0 += value;
                        return None;
                    }
                    RelativeAxisCode::REL_HWHEEL => {
                        self.pending.wheel.1 += value;
                        return None;
                    }
                    _ => return None,
                };
                if matches!(axes, Axes::Relative) {
                    let (dx, dy) = match self.pending.motion {
                        Some(Motion::Relative { dx, dy }) => (dx, dy),
                        _ => (0.0, 0.0),
                    };
                    self.pending.motion = Some(Motion::Relative { dx: dx + delta.0, dy: dy + delta.1 });
                }
            }
            (EventType::KEY, _) if (BTN_LEFT..=BTN_TASK).contains(&event.code()) && event.value() != 2 => {
                self.pending.buttons.push((event.code(), event.value() != 0));
            }
            (EventType::SYNCHRONIZATION, _) if event.code() == SynchronizationCode::SYN_REPORT.0 => {
                let frame = std::mem::take(&mut self.pending);
                return (!frame.is_empty()).then_some(frame);
            }
            _ => {}
        }
        None
    }
}

fn is_button(code: u16) -> bool {
    (BTN_MISC..=BTN_GEAR_UP).contains(&code)
}

/// Whether a touchpad is driven by the gesture engine or, as in the kiosk, read like any other pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Touchpads {
    Gestures,
    PlainPointers,
}

pub(crate) enum InputDevice {
    Plain(PlainDevice),
    Touchpad(TouchpadReader),
    #[cfg(test)]
    Fake(fake::FakeDevice),
}

pub(crate) struct PlainDevice {
    device: Device,
    pointer: Option<PointerReader>,
    /// How the lights were when it was opened, on a device with keys.
    found: Option<Lights>,
}

impl AsFd for InputDevice {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Plain(plain) => plain.device.as_fd(),
            Self::Touchpad(touchpad) => touchpad.as_fd(),
            #[cfg(test)]
            Self::Fake(fake) => fake.file.as_fd(),
        }
    }
}

impl InputDevice {
    pub(crate) fn is_pointer(&self) -> bool {
        match self {
            Self::Plain(plain) => plain.pointer.is_some(),
            Self::Touchpad(_) => true,
            #[cfg(test)]
            Self::Fake(fake) => fake.pointer,
        }
    }

    pub(crate) fn is_keyboard(&self) -> bool {
        match self {
            Self::Plain(plain) => is_keyboard(&plain.device),
            Self::Touchpad(_) => false,
            #[cfg(test)]
            Self::Fake(fake) => fake.keyboard,
        }
    }

    /// Turns the lights of a keyboard on or off. The kernel leaves them alone while the device is grabbed.
    pub(crate) fn show_lights(&mut self, lights: Lights) -> Result<(), std::io::Error> {
        match self {
            Self::Plain(plain) => plain.show_lights(lights),
            Self::Touchpad(_) => Ok(()),
            #[cfg(test)]
            Self::Fake(fake) => { fake.lights.push(lights); Ok(()) }
        }
    }

    /// Puts the lights back as they were found, for whoever has the keyboard next.
    pub(crate) fn restore_lights(&mut self) {
        match self {
            Self::Plain(plain) => plain.restore_lights(),
            Self::Touchpad(_) => {}
            #[cfg(test)]
            Self::Fake(fake) => fake.restored += 1,
        }
    }

    pub(crate) fn read(&mut self) -> Result<Vec<(SystemTime, InputEvent)>, std::io::Error> {
        match self {
            Self::Plain(plain) => plain.read(),
            Self::Touchpad(touchpad) => touchpad.read(),
            #[cfg(test)]
            Self::Fake(fake) => fake.read(),
        }
    }
}

impl Drop for PlainDevice {
    fn drop(&mut self) {
        self.restore_lights();
    }
}

impl PlainDevice {
    fn restore_lights(&mut self) {
        // The broker may have taken the device away already, and then nobody here can.
        if let Some(found) = self.found { let _ = self.show_lights(found); }
    }

    fn show_lights(&mut self, lights: Lights) -> Result<(), std::io::Error> {
        let (Some(has), Some(_)) = (self.device.supported_leds(), self.found) else { return Ok(()) };
        let mut events: Vec<evdev::InputEvent> = [(LedCode::LED_CAPSL, lights.caps_lock), (LedCode::LED_NUML, lights.num_lock)]
            .into_iter()
            .filter(|(light, _)| has.contains(*light))
            .map(|(light, on)| evdev::InputEvent::new(EventType::LED.0, light.0, on.into()))
            .collect();
        events.push(evdev::InputEvent::new(EventType::SYNCHRONIZATION.0, SynchronizationCode::SYN_REPORT.0, 0));
        self.device.send_events(&events)
    }

    fn translate(&mut self, events: impl Iterator<Item = evdev::InputEvent>) -> Vec<(SystemTime, InputEvent)> {
        let mut out = Vec::new();
        for event in events {
            if event.event_type() == EventType::KEY && event.value() != 2 && !is_button(event.code()) {
                out.push((event.timestamp(), InputEvent::Key { code: event.code(), down: event.value() != 0 }));
                continue;
            }
            if let Some(frame) = self.pointer.as_mut().and_then(|pointer| pointer.feed(&event)) {
                out.push((event.timestamp(), InputEvent::Pointer(frame)));
            }
        }
        out
    }

    fn read(&mut self) -> Result<Vec<(SystemTime, InputEvent)>, std::io::Error> {
        let events: Vec<evdev::InputEvent> = match self.device.fetch_events() {
            Ok(events) => events.collect(),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(self.translate(events.into_iter()))
    }
}

fn is_keyboard(device: &Device) -> bool {
    device.supported_keys().is_some_and(|keys|
        [KeyCode::KEY_A, KeyCode::KEY_Z, KeyCode::KEY_ENTER].iter().all(|key| keys.contains(*key)))
}

/// Whether these are keys for the session on a node that is no whole keyboard. Those for the volume and the like are often on
/// a node of their own, and so are the keys of a separate keypad. A button for the power stays free for a program that
/// waits for it, and a gamepad for the games.
fn has_session_keys(keys: &AttributeSetRef<KeyCode>) -> bool {
    const POWER: [KeyCode; 4] = [KeyCode::KEY_POWER, KeyCode::KEY_SLEEP, KeyCode::KEY_WAKEUP, KeyCode::KEY_SUSPEND];
    !keys.iter().any(|key| GAME_BUTTONS.contains(&key.code()))
        && keys.iter().any(|key| (1..BTN_MISC).contains(&key.code()) && !POWER.contains(&key))
}

fn pointer_reader(device: &Device, origin: &str) -> Result<Option<PointerReader>, String> {
    if !device.supported_keys().is_some_and(|keys| keys.contains(KeyCode::BTN_LEFT)) {
        return Ok(None);
    }
    let absolute = device.supported_absolute_axes().is_some_and(|axes|
        axes.contains(AbsoluteAxisCode::ABS_X) && axes.contains(AbsoluteAxisCode::ABS_Y));
    if absolute {
        let mut x = None;
        let mut y = None;
        for (axis, info) in device.get_absinfo().map_err(|e| format!("input {origin} absinfo: {e}"))? {
            let range = AbsRange::new(info.minimum(), info.maximum()).map(|range| (range, info.value()));
            if axis == AbsoluteAxisCode::ABS_X { x = range; }
            if axis == AbsoluteAxisCode::ABS_Y { y = range; }
        }
        let (Some((x, x_value)), Some((y, y_value))) = (x, y) else {
            return Err(format!("input {origin} reports an empty absolute pointer range"));
        };
        return Ok(Some(PointerReader::absolute(x, y, (x_value, y_value))));
    }
    let relative = device.supported_relative_axes().is_some_and(|axes|
        axes.contains(RelativeAxisCode::REL_X) && axes.contains(RelativeAxisCode::REL_Y));
    Ok(relative.then(PointerReader::relative))
}

pub(crate) fn device_from_fd(fd: std::os::fd::OwnedFd, origin: &str, touchpads: Touchpads) -> Result<Option<InputDevice>, String> {
    let device = Device::from_fd(fd).map_err(|e| format!("input from {origin}: {e}"))?;
    adopt(device, origin, touchpads)
}

fn adopt(device: Device, origin: &str, touchpads: Touchpads) -> Result<Option<InputDevice>, String> {
    if touchpads == Touchpads::Gestures {
        let touchpad = TouchpadReader::open(device.as_fd()).map_err(|e| format!("input {origin} touchpad: {e}"))?;
        if let Some(touchpad) = touchpad {
            device.set_nonblocking(true).map_err(|e| format!("input nonblocking: {e}"))?;
            evdev_io::grab(touchpad.as_fd()).map_err(|e| format!("input grab: {e}"))?;
            evdev_io::use_monotonic_clock(touchpad.as_fd()).map_err(|e| format!("input {origin} clock: {e}"))?;
            eprintln!("TINYLAND_POINTER device={origin} kind=touchpad name={:?}", touchpad.name());
            return Ok(Some(InputDevice::Touchpad(touchpad)));
        }
    }
    let keyboard = is_keyboard(&device);
    let pointer = pointer_reader(&device, origin)?;
    let keys = keyboard || device.supported_keys().is_some_and(has_session_keys);
    if !keys && pointer.is_none() {
        return Ok(None);
    }
    device.set_nonblocking(true).map_err(|e| format!("input nonblocking: {e}"))?;
    evdev_io::grab(device.as_fd()).map_err(|e| format!("input grab: {e}"))?;
    if touchpads == Touchpads::Gestures {
        evdev_io::use_monotonic_clock(device.as_fd()).map_err(|e| format!("input {origin} clock: {e}"))?;
    }
    if keyboard {
        eprintln!("TINYLAND_KEYBOARD device={origin} name={:?}", device.name());
    }
    if !keyboard && pointer.is_none() {
        eprintln!("TINYLAND_KEYS device={origin} name={:?}", device.name());
    }
    if let Some(pointer) = &pointer {
        let kind = match pointer.axes { Axes::Absolute { .. } => "absolute", Axes::Relative => "relative" };
        eprintln!("TINYLAND_POINTER device={origin} kind={kind} name={:?}", device.name());
    }
    let found = device.get_led_state().ok().filter(|_| keys).map(|on| Lights {
        caps_lock: on.contains(LedCode::LED_CAPSL),
        num_lock: on.contains(LedCode::LED_NUML),
    });
    Ok(Some(InputDevice::Plain(PlainDevice { device, pointer, found })))
}

/// Opens a device node without a broker, for writing too where that is allowed.
pub(crate) fn open_node(path: &std::path::Path) -> Result<std::os::fd::OwnedFd, String> {
    File::options().read(true).write(true).open(path)
        .or_else(|_| File::open(path))
        .map(Into::into)
        .map_err(|e| format!("open {}: {e}", path.display()))
}

pub(crate) fn require_keyboard<'a>(devices: impl IntoIterator<Item = &'a InputDevice>) -> Result<(), String> {
    if devices.into_iter().any(InputDevice::is_keyboard) {
        Ok(())
    } else {
        Err("no keyboard with alphabetic and enter keys".into())
    }
}

/// True when the read error means the device is gone (unplugged).
pub(crate) fn is_gone(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(rustix::io::Errno::NODEV.raw_os_error())
}

pub(crate) fn vt_switch_target(code: u16, depressed: u32) -> Option<i32> {
    if depressed & 0x0c != 0x0c {
        return None;
    }
    if (KeyCode::KEY_F1.code()..=KeyCode::KEY_F10.code()).contains(&code) {
        Some(i32::from(code - KeyCode::KEY_F1.code()) + 1)
    } else if (KeyCode::KEY_F11.code()..=KeyCode::KEY_F12.code()).contains(&code) {
        Some(i32::from(code - KeyCode::KEY_F11.code()) + 11)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Keyboard;
    use evdev::AttributeSet;

    #[test]
    fn gone_matches_unplug_errno_only() {
        let gone = std::io::Error::from_raw_os_error(rustix::io::Errno::NODEV.raw_os_error());
        assert!(is_gone(&gone));
        assert!(!is_gone(&std::io::Error::from(std::io::ErrorKind::WouldBlock)));
        assert!(!is_gone(&std::io::Error::from_raw_os_error(
            rustix::io::Errno::INVAL.raw_os_error()
        )));
    }

    #[test]
    fn vt_switch_needs_ctrl_alt_and_function_key() {
        let mut keyboard = Keyboard::new().unwrap();
        assert_eq!(vt_switch_target(KeyCode::KEY_F2.code(), keyboard.modifiers()[0]), None);
        keyboard.update(KeyCode::KEY_LEFTCTRL.code(), true);
        assert_eq!(vt_switch_target(KeyCode::KEY_F2.code(), keyboard.modifiers()[0]), None);
        keyboard.update(KeyCode::KEY_LEFTALT.code(), true);
        assert_eq!(vt_switch_target(KeyCode::KEY_F2.code(), keyboard.modifiers()[0]), Some(2));
        assert_eq!(vt_switch_target(KeyCode::KEY_F10.code(), keyboard.modifiers()[0]), Some(10));
        assert_eq!(vt_switch_target(KeyCode::KEY_F11.code(), keyboard.modifiers()[0]), Some(11));
        assert_eq!(vt_switch_target(KeyCode::KEY_F12.code(), keyboard.modifiers()[0]), Some(12));
        assert_eq!(vt_switch_target(KeyCode::KEY_A.code(), keyboard.modifiers()[0]), None);
        keyboard.update(KeyCode::KEY_LEFTCTRL.code(), false);
        assert_eq!(vt_switch_target(KeyCode::KEY_F2.code(), keyboard.modifiers()[0]), None);
    }

    #[test]
    fn seat_fd_that_is_not_an_input_device_is_rejected() {
        let fd = rustix::fs::memfd_create("tinyland-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        assert!(device_from_fd(fd, "test", Touchpads::Gestures).is_err());
    }

    #[test]
    fn nodes_with_a_part_of_a_keyboard_are_taken_and_power_buttons_and_gamepads_are_not() {
        let taken = |keys: &[KeyCode]| has_session_keys(&keys.iter().copied().collect::<AttributeSet<_>>());
        assert!(taken(&[KeyCode::KEY_VOLUMEUP, KeyCode::KEY_MUTE, KeyCode::KEY_POWER]));
        assert!(taken(&[KeyCode::KEY_BRIGHTNESSUP]));
        assert!(taken(&[KeyCode::KEY_NUMLOCK, KeyCode::KEY_KP5]));
        assert!(!taken(&[KeyCode::KEY_POWER]));
        assert!(!taken(&[KeyCode::KEY_POWER, KeyCode::KEY_SLEEP, KeyCode::KEY_WAKEUP]));
        assert!(!taken(&[KeyCode::BTN_SOUTH, KeyCode::KEY_BACK]));
        assert!(!taken(&[KeyCode::BTN_TRIGGER, KeyCode::KEY_BACK]));
        assert!(!taken(&[KeyCode::BTN_LEFT, KeyCode::BTN_TOUCH]));
        assert!(!taken(&[]));
    }

    fn event(kind: EventType, code: u16, value: i32) -> evdev::InputEvent {
        evdev::InputEvent::new(kind.0, code, value)
    }

    fn syn() -> evdev::InputEvent {
        event(EventType::SYNCHRONIZATION, SynchronizationCode::SYN_REPORT.0, 0)
    }

    fn feed_all(reader: &mut PointerReader, events: &[evdev::InputEvent]) -> Vec<PointerFrame> {
        events.iter().filter_map(|event| reader.feed(event)).collect()
    }

    #[test]
    fn absolute_tablet_reports_normalized_position_once_per_report() {
        let range = AbsRange::new(0, 32767).unwrap();
        let mut reader = PointerReader::absolute(range, range, (0, 0));
        let frames = feed_all(&mut reader, &[
            event(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_X.0, 32767),
            event(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_Y.0, 16383),
            syn(),
            event(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_Y.0, 0),
            syn(),
        ]);
        assert_eq!(frames.len(), 2);
        let Some(Motion::Absolute { x, y }) = frames[0].motion else { panic!("{frames:?}") };
        assert_eq!(x, 1.0);
        assert!((y - 0.5).abs() < 0.001);
        assert_eq!(frames[1].motion, Some(Motion::Absolute { x: 1.0, y: 0.0 }));
    }

    #[test]
    fn absolute_values_outside_the_range_are_clamped() {
        let range = AbsRange::new(100, 200).unwrap();
        let mut reader = PointerReader::absolute(range, range, (150, 150));
        let frames = feed_all(&mut reader, &[event(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_X.0, 900), syn()]);
        assert_eq!(frames[0].motion, Some(Motion::Absolute { x: 1.0, y: 0.5 }));
        assert!(AbsRange::new(5, 5).is_none());
    }

    #[test]
    fn relative_mouse_accumulates_deltas_buttons_and_wheel_within_a_report() {
        let mut reader = PointerReader::relative();
        let frames = feed_all(&mut reader, &[
            event(EventType::RELATIVE, RelativeAxisCode::REL_X.0, 3),
            event(EventType::RELATIVE, RelativeAxisCode::REL_X.0, 2),
            event(EventType::RELATIVE, RelativeAxisCode::REL_Y.0, -4),
            event(EventType::KEY, BTN_LEFT, 1),
            event(EventType::RELATIVE, RelativeAxisCode::REL_WHEEL.0, -1),
            syn(),
            syn(),
            event(EventType::KEY, BTN_LEFT, 0),
            syn(),
        ]);
        assert_eq!(frames, vec![
            PointerFrame { motion: Some(Motion::Relative { dx: 5.0, dy: -4.0 }), buttons: vec![(BTN_LEFT, true)], wheel: (-1, 0) },
            PointerFrame { motion: None, buttons: vec![(BTN_LEFT, false)], wheel: (0, 0) },
        ]);
    }

    #[test]
    fn buttons_reach_the_pointer_and_never_the_keyboard() {
        let mut reader = PointerReader::relative();
        assert!(reader.feed(&event(EventType::KEY, 0x14a, 1)).is_none());
        assert!(reader.feed(&syn()).is_none());
        assert!(is_button(BTN_LEFT));
        assert!(is_button(0x14a));
        assert!(!is_button(KeyCode::KEY_A.code()));
    }
}
