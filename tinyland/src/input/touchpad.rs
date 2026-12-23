use super::InputEvent;
use crate::touchpad::{Axis, DeviceInfo, RawEvent, SlotState, Snapshot, Timestamp, MAX_CONTACTS};
use evdev::raw_stream::RawDevice;
use evdev::{AbsInfo, AbsoluteAxisCode, KeyCode, PropType, SynchronizationCode};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, SystemTime};

/// How often a snapshot is taken again because the fingers moved while it was read.
const SNAPSHOT_ATTEMPTS: usize = 8;

type SlotField = fn(&mut SlotState) -> &mut i32;

/// What a touchpad tells the engine, in order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TouchpadInput {
    /// The device was opened; its events follow.
    Attached(DeviceInfo),
    Event(RawEvent),
    /// The device's state when it was opened, or after it lost events.
    Resync(Box<Snapshot>),
}

/// The current time on the clock that stamps touchpad and keyboard events in a desktop session.
pub(crate) fn monotonic_now() -> SystemTime {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    SystemTime::UNIX_EPOCH + Duration::new(now.tv_sec.unsigned_abs(), now.tv_nsec as u32)
}

/// A monotonic device time as the gesture engine counts it.
pub(crate) fn engine_time(time: SystemTime) -> Timestamp {
    let since = time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    Timestamp::from_micros(u64::try_from(since.as_micros()).unwrap_or(u64::MAX))
}

/// A touchpad read without the `evdev` crate's own recovery from lost events, which merges all slots into one.
pub(crate) struct TouchpadReader {
    device: RawDevice,
    info: DeviceInfo,
    slots: usize,
    attached: bool,
}

impl TouchpadReader {
    /// Returns `None` for anything but an indirect multitouch pad that reports fingers.
    pub(super) fn open(fd: BorrowedFd<'_>) -> io::Result<Option<Self>> {
        let device = RawDevice::from_fd(fd.try_clone_to_owned()?)?;
        let Some(info) = describe(&device)? else { return Ok(None) };
        let slots = usize::from(info.slots).min(MAX_CONTACTS);
        Ok(Some(Self { device, info, slots, attached: false }))
    }

    pub(super) fn name(&self) -> Option<&str> { self.device.name() }

    pub(super) fn grab(&mut self) -> io::Result<()> { self.device.grab() }

    pub(super) fn as_fd(&self) -> BorrowedFd<'_> { self.device.as_fd() }

    /// Everything queued on the device.
    pub(super) fn read(&mut self) -> io::Result<Vec<(SystemTime, InputEvent)>> {
        let mut inputs = Vec::new();
        if !self.attached {
            let (time, snapshot) = self.settled_snapshot()?;
            self.attached = true;
            inputs.push((time, TouchpadInput::Attached(self.info)));
            inputs.push((time, TouchpadInput::Resync(snapshot)));
        }
        loop {
            let events = match self.fetch() {
                Ok(events) => events,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if inputs.is_empty() => return Err(error),
                Err(_) => break,
            };
            for (time, event) in events {
                inputs.push((time, TouchpadInput::Event(event)));
                if (event.kind, event.code) != (0, SynchronizationCode::SYN_DROPPED.0) { continue; }
                let (time, snapshot) = self.settled_snapshot()?;
                eprintln!("TINYLAND_TOUCHPAD_RESYNC");
                let report = RawEvent { kind: 0, code: SynchronizationCode::SYN_REPORT.0, value: 0 };
                inputs.push((time, TouchpadInput::Event(report)));
                inputs.push((time, TouchpadInput::Resync(snapshot)));
                break;
            }
        }
        Ok(inputs.into_iter().map(|(time, input)| (time, InputEvent::Touchpad(engine_time(time), input))).collect())
    }

    fn fetch(&mut self) -> io::Result<Vec<(SystemTime, RawEvent)>> {
        let events = self.device.fetch_events()?;
        Ok(events.map(|event| {
            (event.timestamp(), RawEvent { kind: event.event_type().0, code: event.code(), value: event.value() })
        }).collect())
    }

    /// Drops queued events and returns how many there were.
    fn discard(&mut self) -> io::Result<usize> {
        let mut dropped = 0;
        loop {
            match self.fetch() {
                Ok(events) => dropped += events.len(),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(dropped),
                Err(error) => return Err(error),
            }
        }
    }

    /// The device's state with no older event left in the queue, and the time from which events add to it.
    fn settled_snapshot(&mut self) -> io::Result<(SystemTime, Box<Snapshot>)> {
        self.discard()?;
        let mut attempts = 0;
        loop {
            let time = monotonic_now();
            let snapshot = Box::new(self.snapshot()?);
            attempts += 1;
            if self.discard()? == 0 || attempts == SNAPSHOT_ATTEMPTS { return Ok((time, snapshot)); }
        }
    }

    fn snapshot(&self) -> io::Result<Snapshot> {
        let keys = self.device.get_key_state()?;
        let tools = [
            KeyCode::BTN_TOOL_FINGER,
            KeyCode::BTN_TOOL_DOUBLETAP,
            KeyCode::BTN_TOOL_TRIPLETAP,
            KeyCode::BTN_TOOL_QUADTAP,
            KeyCode::BTN_TOOL_QUINTTAP,
        ];
        let tool_fingers = tools.iter().rposition(|tool| keys.contains(*tool)).map_or(0, |index| index as u8 + 1);
        let slot = self.device.get_abs_state()?[usize::from(AbsoluteAxisCode::ABS_MT_SLOT.0)].value;
        let mut contacts = [SlotState::EMPTY; MAX_CONTACTS];
        let fields: [(AbsoluteAxisCode, SlotField); 5] = [
            (AbsoluteAxisCode::ABS_MT_TRACKING_ID, |state| &mut state.tracking_id),
            (AbsoluteAxisCode::ABS_MT_POSITION_X, |state| &mut state.x),
            (AbsoluteAxisCode::ABS_MT_POSITION_Y, |state| &mut state.y),
            (AbsoluteAxisCode::ABS_MT_PRESSURE, |state| &mut state.pressure),
            (AbsoluteAxisCode::ABS_MT_TOUCH_MAJOR, |state| &mut state.touch_major),
        ];
        for (axis, field) in fields {
            if !self.device.supported_absolute_axes().is_some_and(|axes| axes.contains(axis)) { continue; }
            let values = evdev_io::slot_values(self.device.as_fd(), axis.0, self.slots)?;
            for (contact, value) in contacts.iter_mut().zip(values) { *field(contact) = value; }
        }
        Ok(Snapshot { slot, button: keys.contains(KeyCode::BTN_LEFT), tool_fingers, contacts })
    }
}

fn describe(device: &RawDevice) -> io::Result<Option<DeviceInfo>> {
    let keys = |key: KeyCode| device.supported_keys().is_some_and(|keys| keys.contains(key));
    let tracks_fingers = keys(KeyCode::BTN_TOOL_FINGER) && !keys(KeyCode::BTN_TOOL_PEN);
    if !tracks_fingers || device.properties().contains(PropType::DIRECT) { return Ok(None); }
    let axes: Vec<(AbsoluteAxisCode, AbsInfo)> = device.get_absinfo()?.collect();
    let find = |code: AbsoluteAxisCode| axes.iter().find(|(axis, _)| *axis == code).map(|(_, info)| info);
    let axis = |code: AbsoluteAxisCode| {
        find(code).map(|info| Axis { min: info.minimum(), max: info.maximum(), resolution: info.resolution() })
    };
    let position = axis(AbsoluteAxisCode::ABS_MT_POSITION_X).zip(axis(AbsoluteAxisCode::ABS_MT_POSITION_Y));
    let tracked = find(AbsoluteAxisCode::ABS_MT_TRACKING_ID).and(find(AbsoluteAxisCode::ABS_MT_SLOT));
    let Some(((x, y), slot)) = position.zip(tracked) else { return Ok(None) };
    Ok(Some(DeviceInfo {
        x,
        y,
        pressure: axis(AbsoluteAxisCode::ABS_MT_PRESSURE),
        touch_major: axis(AbsoluteAxisCode::ABS_MT_TOUCH_MAJOR),
        slots: u8::try_from(slot.maximum().saturating_add(1)).unwrap_or(u8::MAX),
        clickpad: device.properties().contains(PropType::BUTTONPAD),
    }))
}
