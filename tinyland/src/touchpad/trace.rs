use std::fmt;
use std::str::{FromStr, SplitWhitespace};

use super::slots;
use super::Axis;
use super::Config;
use super::DeviceInfo;
use super::Output;
use super::RawEvent;
use super::SlotState;
use super::Snapshot;
use super::SyncStatus;
use super::Timestamp;
use super::Touchpad;
use super::MAX_CONTACTS;

const HEADER: &str = "tinyland-touchpad-trace 1";

const NAMES: [(u16, u16, &str, &str); 15] = [
    (slots::EV_SYN, slots::SYN_REPORT, "EV_SYN", "SYN_REPORT"),
    (slots::EV_SYN, slots::SYN_DROPPED, "EV_SYN", "SYN_DROPPED"),
    (slots::EV_KEY, slots::BTN_LEFT, "EV_KEY", "BTN_LEFT"),
    (slots::EV_KEY, slots::BTN_TOOL_FINGER, "EV_KEY", "BTN_TOOL_FINGER"),
    (slots::EV_KEY, slots::BTN_TOOL_DOUBLETAP, "EV_KEY", "BTN_TOOL_DOUBLETAP"),
    (slots::EV_KEY, slots::BTN_TOOL_TRIPLETAP, "EV_KEY", "BTN_TOOL_TRIPLETAP"),
    (slots::EV_KEY, slots::BTN_TOOL_QUADTAP, "EV_KEY", "BTN_TOOL_QUADTAP"),
    (slots::EV_KEY, slots::BTN_TOOL_QUINTTAP, "EV_KEY", "BTN_TOOL_QUINTTAP"),
    (slots::EV_ABS, slots::ABS_MT_SLOT, "EV_ABS", "ABS_MT_SLOT"),
    (slots::EV_ABS, slots::ABS_MT_TOUCH_MAJOR, "EV_ABS", "ABS_MT_TOUCH_MAJOR"),
    (slots::EV_ABS, slots::ABS_MT_POSITION_X, "EV_ABS", "ABS_MT_POSITION_X"),
    (slots::EV_ABS, slots::ABS_MT_POSITION_Y, "EV_ABS", "ABS_MT_POSITION_Y"),
    (slots::EV_ABS, slots::ABS_MT_TRACKING_ID, "EV_ABS", "ABS_MT_TRACKING_ID"),
    (slots::EV_ABS, slots::ABS_MT_PRESSURE, "EV_ABS", "ABS_MT_PRESSURE"),
    (slots::EV_KEY, 0x14a, "EV_KEY", "BTN_TOUCH"),
];

/// A recorded touchpad session in the text format of `tinyland/docs/touchpad.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trace {
    pub device: DeviceInfo,
    /// In time order.
    pub records: Vec<Record>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub time: Timestamp,
    pub kind: RecordKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordKind {
    Event(RawEvent),
    /// A key press on the keyboard, without saying which key.
    KeyPress,
    /// The device state read after `SYN_DROPPED`.
    Resync(Box<Snapshot>),
}

/// Why a trace did not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseTraceError {
    line: usize,
    reason: &'static str,
}

impl ParseTraceError {
    /// The line at fault, counted from 1.
    pub fn line(&self) -> usize { self.line }
}

impl fmt::Display for ParseTraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "trace line {}: {}", self.line, self.reason) }
}

impl std::error::Error for ParseTraceError {}

#[derive(Default)]
struct Header {
    x: Option<Axis>,
    y: Option<Axis>,
    pressure: Option<Axis>,
    touch_major: Option<Axis>,
    slots: Option<u8>,
    clickpad: Option<bool>,
}

impl Header {
    fn line(&mut self, key: &str, words: &mut SplitWhitespace<'_>) -> Result<(), &'static str> {
        match key {
            "axis" => {
                let field = match words.next() {
                    Some("x") => &mut self.x,
                    Some("y") => &mut self.y,
                    Some("pressure") => &mut self.pressure,
                    Some("major") => &mut self.touch_major,
                    _ => return Err("expected axis x, y, pressure or major"),
                };
                set(field, Axis { min: number(words)?, max: number(words)?, resolution: number(words)? })
            }
            "slots" => set(&mut self.slots, number(words)?),
            "clickpad" => set(&mut self.clickpad, flag(words)?),
            _ => Err("unknown header line"),
        }
    }

    fn finish(self) -> Result<DeviceInfo, &'static str> {
        Ok(DeviceInfo {
            x: self.x.ok_or("header has no axis x")?,
            y: self.y.ok_or("header has no axis y")?,
            pressure: self.pressure,
            touch_major: self.touch_major,
            slots: self.slots.ok_or("header has no slots")?,
            clickpad: self.clickpad.ok_or("header has no clickpad")?,
        })
    }
}

fn set<T>(field: &mut Option<T>, value: T) -> Result<(), &'static str> {
    if field.replace(value).is_some() { Err("repeated header line") } else { Ok(()) }
}

fn number<T: FromStr>(words: &mut SplitWhitespace<'_>) -> Result<T, &'static str> {
    words.next().ok_or("missing number")?.parse().map_err(|_| "invalid number")
}

fn flag(words: &mut SplitWhitespace<'_>) -> Result<bool, &'static str> {
    match words.next() {
        Some("yes") => Ok(true),
        Some("no") => Ok(false),
        _ => Err("expected yes or no"),
    }
}

fn labelled<T: FromStr>(words: &mut SplitWhitespace<'_>, label: &str) -> Result<T, &'static str> {
    if words.next() != Some(label) { return Err("expected a different field name"); }
    number(words)
}

fn event_kind(word: &str) -> Result<u16, &'static str> {
    let named = NAMES.iter().find(|(_, _, name, _)| *name == word).map(|entry| entry.0);
    named.or_else(|| word.parse().ok()).ok_or("unknown event type")
}

fn event_code(kind: u16, word: &str) -> Result<u16, &'static str> {
    let named = NAMES.iter().find(|entry| entry.0 == kind && entry.3 == word).map(|entry| entry.1);
    named.or_else(|| word.parse().ok()).ok_or("unknown event code")
}

fn record(first: &str, words: &mut SplitWhitespace<'_>, records: &mut Vec<Record>) -> Result<(), &'static str> {
    if first == "contact" {
        let Some(RecordKind::Resync(snapshot)) = records.last_mut().map(|record| &mut record.kind) else {
            return Err("contact without a resync before it");
        };
        let slot: usize = number(words)?;
        let state = snapshot.contacts.get_mut(slot).ok_or("contact slot is out of range")?;
        *state = SlotState {
            tracking_id: labelled(words, "id")?,
            x: labelled(words, "x")?,
            y: labelled(words, "y")?,
            pressure: labelled(words, "pressure")?,
            touch_major: labelled(words, "major")?,
        };
        return Ok(());
    }
    let time = Timestamp::from_micros(first.parse().map_err(|_| "expected a time in microseconds")?);
    if records.last().is_some_and(|last| last.time > time) { return Err("time goes backwards"); }
    let kind = match words.next().ok_or("missing event type")? {
        "key" => RecordKind::KeyPress,
        "resync" => RecordKind::Resync(Box::new(Snapshot {
            slot: labelled(words, "slot")?,
            button: labelled::<u8>(words, "button")? != 0,
            tool_fingers: labelled(words, "fingers")?,
            contacts: [SlotState::EMPTY; MAX_CONTACTS],
        })),
        word => {
            let kind = event_kind(word)?;
            let code = event_code(kind, words.next().ok_or("missing event code")?)?;
            RecordKind::Event(RawEvent { kind, code, value: number(words)? })
        }
    };
    records.push(Record { time, kind });
    Ok(())
}

impl FromStr for Trace {
    type Err = ParseTraceError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut lines = text.lines().enumerate().map(|(index, line)| (index + 1, line.trim()));
        let started = lines.next().is_some_and(|(_, line)| line == HEADER);
        if !started { return Err(ParseTraceError { line: 1, reason: "expected tinyland-touchpad-trace 1" }); }
        let mut header = Header::default();
        let mut device = None;
        let mut records = Vec::new();
        let mut last = 1;
        for (line, content) in lines {
            last = line;
            let mut words = content.split_whitespace();
            let Some(first) = words.next().filter(|word| !word.starts_with('#')) else { continue };
            let parsed = if device.is_some() {
                record(first, &mut words, &mut records)
            } else if first == "events" {
                std::mem::take(&mut header).finish().map(|info| device = Some(info))
            } else {
                header.line(first, &mut words)
            };
            parsed.map_err(|reason| ParseTraceError { line, reason })?;
            if words.next().is_some() { return Err(ParseTraceError { line, reason: "unexpected text at the end" }); }
        }
        let device = device.ok_or(ParseTraceError { line: last, reason: "no events line" })?;
        Ok(Self { device, records })
    }
}

fn write_axis(f: &mut fmt::Formatter<'_>, name: &str, axis: Axis) -> fmt::Result {
    writeln!(f, "axis {name} {} {} {}", axis.min, axis.max, axis.resolution)
}

impl fmt::Display for Trace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{HEADER}")?;
        write_axis(f, "x", self.device.x)?;
        write_axis(f, "y", self.device.y)?;
        if let Some(axis) = self.device.pressure { write_axis(f, "pressure", axis)?; }
        if let Some(axis) = self.device.touch_major { write_axis(f, "major", axis)?; }
        writeln!(f, "slots {}", self.device.slots)?;
        writeln!(f, "clickpad {}", if self.device.clickpad { "yes" } else { "no" })?;
        writeln!(f, "events")?;
        for record in &self.records {
            write!(f, "{} ", record.time.as_micros())?;
            match &record.kind {
                RecordKind::KeyPress => writeln!(f, "key")?,
                RecordKind::Event(event) => {
                    match NAMES.iter().find(|entry| (entry.0, entry.1) == (event.kind, event.code)) {
                        Some((_, _, kind, code)) => writeln!(f, "{kind} {code} {}", event.value)?,
                        None => writeln!(f, "{} {} {}", event.kind, event.code, event.value)?,
                    }
                }
                RecordKind::Resync(snapshot) => {
                    let button = u8::from(snapshot.button);
                    writeln!(f, "resync slot {} button {button} fingers {}", snapshot.slot, snapshot.tool_fingers)?;
                    for (slot, state) in snapshot.contacts.iter().enumerate() {
                        if *state == SlotState::EMPTY { continue; }
                        let SlotState { tracking_id, x, y, pressure, touch_major } = state;
                        writeln!(f, "contact {slot} id {tracking_id} x {x} y {y} pressure {pressure} major {touch_major}")?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Runs a trace through a new engine, firing timers between records and after the last one.
///
/// A trace without a `resync` after `SYN_DROPPED` replays as a caller that does not read the state back.
pub fn replay(trace: &Trace, config: Config) -> Vec<(Timestamp, Output)> {
    let mut touchpad = Touchpad::new(trace.device, config);
    let mut outputs = Vec::new();
    for record in &trace.records {
        while let Some(deadline) = touchpad.next_deadline().filter(|deadline| *deadline <= record.time) {
            touchpad.advance(deadline, &mut |output| outputs.push((deadline, output)));
        }
        let time = record.time;
        let mut sink = |output| outputs.push((time, output));
        match &record.kind {
            RecordKind::Event(event) => {
                let _: SyncStatus = touchpad.event(time, *event, &mut sink);
            }
            RecordKind::KeyPress => touchpad.key_press(time, &mut sink),
            RecordKind::Resync(snapshot) => touchpad.resync(time, snapshot, &mut sink),
        }
    }
    while let Some(deadline) = touchpad.next_deadline() {
        touchpad.advance(deadline, &mut |output| outputs.push((deadline, output)));
    }
    outputs
}
