//! The parts of the touchpad proof that run inside its disposable guest. See `harness/touchpad-proof.sh`.
//!
//! `play` needs `/dev/uinput` and creates a touchpad there: never run it on a machine someone uses.

#[path = "../tests/touchpad/pad.rs"]
#[expect(dead_code, reason = "shared with the engine's tests")]
mod pad;
#[path = "../tests/touchpad/scenarios.rs"]
mod scenarios;
#[path = "../tests/touchpad/summary.rs"]
#[expect(dead_code, reason = "shared with the engine's tests")]
mod summary;

use evdev::uinput::VirtualDevice;
use evdev::{AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, InputEvent, InputId, KeyCode, PropType, UinputAbsSetup};
use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
use std::error::Error;
use std::fs::File;
use std::io::{BufRead, BufReader, IoSlice, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use summary::{summary, Seen};
use tinyland::touchpad::{Axis, Button, RecordKind, ThreeFingers, Vec2};

type Outcome<T> = Result<T, Box<dyn Error>>;

const MARK: &str = "scenario ";
/// Longer than any timer in the engine or libinput, so that one scenario cannot leak into the next.
const BETWEEN: Duration = Duration::from_millis(1200);
const TOOLS: [KeyCode; 5] = [
    KeyCode::BTN_TOOL_FINGER,
    KeyCode::BTN_TOOL_DOUBLETAP,
    KeyCode::BTN_TOOL_TRIPLETAP,
    KeyCode::BTN_TOOL_QUADTAP,
    KeyCode::BTN_TOOL_QUINTTAP,
];

fn main() -> Outcome<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["play", node, control] => play(node, control),
        ["client"] => client(),
        ["check", reader, setting, log] => check(reader, setting, log),
        _ => Err("usage: touchpad_proof play NODE_FILE COMMAND_FIFO | client | check session|libinput swipe|drag LOG".into()),
    }
}

fn setting(name: &str) -> Outcome<ThreeFingers> {
    match name {
        "swipe" => Ok(ThreeFingers::Swipe),
        "drag" => Ok(ThreeFingers::Drag),
        _ => Err(format!("unknown setting '{name}'").into()),
    }
}

fn touchpad() -> Outcome<VirtualDevice> {
    let device = pad::device();
    let absolute = |code: AbsoluteAxisCode, axis: Axis| UinputAbsSetup::new(code, AbsInfo::new(0, axis.min, axis.max, 0, 0, axis.resolution));
    let mut keys: AttributeSet<KeyCode> = TOOLS.into_iter().collect();
    keys.insert(KeyCode::BTN_TOUCH);
    keys.insert(KeyCode::BTN_LEFT);
    let properties: AttributeSet<PropType> = [PropType::POINTER, PropType::BUTTONPAD].into_iter().collect();
    let slots = Axis { min: 0, max: i32::from(device.slots) - 1, resolution: 0 };
    let ids = Axis { min: 0, max: 65535, resolution: 0 };
    Ok(VirtualDevice::builder()?
        .name("Tinyland proof touchpad")
        .input_id(InputId::new(BusType::BUS_I2C, 0x1234, 0x5678, 1))
        .with_keys(&keys)?
        .with_properties(&properties)?
        .with_absolute_axis(&absolute(AbsoluteAxisCode::ABS_X, device.x))?
        .with_absolute_axis(&absolute(AbsoluteAxisCode::ABS_Y, device.y))?
        .with_absolute_axis(&absolute(AbsoluteAxisCode::ABS_MT_SLOT, slots))?
        .with_absolute_axis(&absolute(AbsoluteAxisCode::ABS_MT_TRACKING_ID, ids))?
        .with_absolute_axis(&absolute(AbsoluteAxisCode::ABS_MT_POSITION_X, device.x))?
        .with_absolute_axis(&absolute(AbsoluteAxisCode::ABS_MT_POSITION_Y, device.y))?
        .build()?)
}

/// Adds what a real touchpad reports beside its slots: the finger count, and the first finger as a plain pointer.
struct Hand {
    slot: usize,
    down: [bool; 5],
}

impl Hand {
    fn frame(&mut self, events: &[InputEvent]) -> Vec<InputEvent> {
        let count = |down: &[bool; 5]| down.iter().filter(|down| **down).count();
        let before = count(&self.down);
        let mut out = events.to_vec();
        for event in events.iter().filter(|event| event.event_type() == evdev::EventType::ABSOLUTE) {
            match AbsoluteAxisCode(event.code()) {
                AbsoluteAxisCode::ABS_MT_SLOT => self.slot = event.value() as usize,
                AbsoluteAxisCode::ABS_MT_TRACKING_ID => self.down[self.slot] = event.value() >= 0,
                code @ (AbsoluteAxisCode::ABS_MT_POSITION_X | AbsoluteAxisCode::ABS_MT_POSITION_Y)
                    if self.down.iter().position(|down| *down) == Some(self.slot) =>
                {
                    let plain = if code == AbsoluteAxisCode::ABS_MT_POSITION_X { AbsoluteAxisCode::ABS_X } else { AbsoluteAxisCode::ABS_Y };
                    out.push(InputEvent::new(event.event_type().0, plain.0, event.value()));
                }
                _ => {}
            }
        }
        let after = count(&self.down);
        if before != after {
            let key = |code: KeyCode, down: bool| InputEvent::new(evdev::EventType::KEY.0, code.0, i32::from(down));
            if (before == 0) != (after == 0) { out.push(key(KeyCode::BTN_TOUCH, after > 0)); }
            if before > 0 { out.push(key(TOOLS[before - 1], false)); }
            if after > 0 { out.push(key(TOOLS[after - 1], true)); }
        }
        out
    }
}

fn signal(name: &str, pid: &str) -> Outcome<()> {
    let sent = Command::new("kill").args([name, pid]).status()?.success();
    if sent { Ok(()) } else { Err(format!("cannot send {name} to {pid}").into()) }
}

/// Creates the touchpad, writes its device node to `node`, and plays the scenarios for each line of `control`:
/// `SETTING PID LOG`, where `PID` reads the touchpad and `LOG` receives a line before each scenario.
fn play(node: &str, control: &str) -> Outcome<()> {
    let mut device = touchpad()?;
    let path = device.enumerate_dev_nodes_blocking()?.next().ok_or("the touchpad has no device node")??;
    std::fs::write(node, path.display().to_string())?;
    let mut hand = Hand { slot: 0, down: [false; 5] };
    for line in BufReader::new(File::open(control)?).lines() {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        let [name, pid, log] = words[..] else { return Err(format!("bad command '{line}'").into()) };
        let three_fingers = setting(name)?;
        for scenario in scenarios::SCENARIOS.iter().filter(|scenario| scenario.three_fingers == three_fingers) {
            writeln!(std::fs::OpenOptions::new().append(true).open(log)?, "{MARK}{}", scenario.name)?;
            println!("TOUCHPAD_PLAYING {}", scenario.name);
            let mut pad = pad::Pad::new();
            (scenario.play)(&mut pad);
            if scenario.stalled { signal("-STOP", pid)?; }
            let start = Instant::now();
            // Every hand starts in slot 0, wherever the last one left the device.
            let mut waiting = vec![InputEvent::new(pad::ABS, pad::SLOT, 0)];
            let first = pad.trace.records.first().map_or(0, |record| record.time.as_micros());
            for (index, record) in pad.trace.records.iter().enumerate() {
                let RecordKind::Event(event) = &record.kind else { return Err("a scenario may only move fingers".into()) };
                if event.kind != pad::SYN {
                    waiting.push(InputEvent::new(event.kind, event.code, event.value));
                    continue;
                }
                let due = Duration::from_micros(record.time.as_micros() - first);
                std::thread::sleep(due.saturating_sub(start.elapsed()));
                device.emit(&hand.frame(&std::mem::take(&mut waiting)))?;
                if scenario.stalled && hand.down.iter().any(|down| *down) && index > 1000 { signal("-CONT", pid)?; }
            }
            if scenario.stalled { signal("-CONT", pid)?; }
            std::thread::sleep(BETWEEN);
        }
        writeln!(std::fs::OpenOptions::new().append(true).open(log)?, "{MARK}")?;
        println!("TOUCHPAD_PLAYED {name}");
    }
    Ok(())
}

/// A Wayland connection of numbers: requests go out by object id, and events come back undecoded.
struct Wire {
    socket: UnixStream,
    next: u32,
}

fn text(value: &str) -> Vec<u32> {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    let length = bytes.len() as u32;
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    std::iter::once(length).chain(bytes.chunks_exact(4).map(|word| u32::from_ne_bytes([word[0], word[1], word[2], word[3]]))).collect()
}

impl Wire {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    fn message(object: u32, opcode: u32, arguments: &[u32]) -> Vec<u8> {
        let header = [object, (8 + 4 * arguments.len() as u32) << 16 | opcode];
        header.iter().chain(arguments).flat_map(|word| word.to_ne_bytes()).collect()
    }

    fn send(&mut self, object: u32, opcode: u32, arguments: &[u32]) -> Outcome<()> {
        Ok(self.socket.write_all(&Self::message(object, opcode, arguments))?)
    }

    fn send_file(&mut self, object: u32, opcode: u32, arguments: &[u32], file: &File) -> Outcome<()> {
        let bytes = Self::message(object, opcode, arguments);
        let files = [file.as_fd()];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        ancillary.push(SendAncillaryMessage::ScmRights(&files));
        let sent = sendmsg(&self.socket, &[IoSlice::new(&bytes)], &mut ancillary, SendFlags::empty())?;
        if sent == bytes.len() { Ok(()) } else { Err("a request was cut short".into()) }
    }

    fn receive(&mut self) -> Outcome<(u32, u32, Vec<u32>)> {
        let mut header = [0; 8];
        self.socket.read_exact(&mut header)?;
        let word = |bytes: &[u8]| u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let (object, second) = (word(&header), word(&header[4..]));
        let mut body = vec![0; (second >> 16) as usize - 8];
        self.socket.read_exact(&mut body)?;
        Ok((object, second & 0xffff, body.chunks_exact(4).map(word).collect()))
    }
}

/// Shows one magenta window and prints what the touchpad does to it, and which workspace is visible.
fn client() -> Outcome<()> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?);
    let display = std::env::var_os("WAYLAND_DISPLAY").ok_or("no WAYLAND_DISPLAY")?;
    let mut wire = Wire { socket: UnixStream::connect(runtime.join(display))?, next: 2 };
    let (registry, synced) = (wire.id(), wire.id());
    wire.send(1, 1, &[registry])?;
    wire.send(1, 0, &[synced])?;
    let mut globals = Vec::new();
    loop {
        let (object, _, arguments) = wire.receive()?;
        if object == synced { break; }
        if object == registry { globals.push(arguments); }
    }
    let mut bind = |interface: &str, version: u32| -> Outcome<u32> {
        let wanted = text(interface);
        let global = globals.iter().find(|global| global[1..].starts_with(&wanted)).ok_or_else(|| format!("no {interface}"))?;
        let id = wire.id();
        wire.send(registry, 0, &[&[global[0]], &wanted[..], &[version, id]].concat())?;
        Ok(id)
    };
    let (compositor, shm) = (bind("wl_compositor", 4)?, bind("wl_shm", 1)?);
    let (base, seat, gestures) = (bind("xdg_wm_base", 1)?, bind("wl_seat", 5)?, bind("zwp_pointer_gestures_v1", 3)?);
    let (pointer, swipe, pinch, hold) = (wire.id(), wire.id(), wire.id(), wire.id());
    let (surface, xdg, toplevel) = (wire.id(), wire.id(), wire.id());
    wire.send(seat, 0, &[pointer])?;
    wire.send(gestures, 0, &[swipe, pointer])?;
    wire.send(gestures, 1, &[pinch, pointer])?;
    wire.send(gestures, 3, &[hold, pointer])?;
    wire.send(compositor, 0, &[surface])?;
    wire.send(base, 2, &[xdg, surface])?;
    wire.send(xdg, 1, &[toplevel])?;
    wire.send(surface, 6, &[])?;
    std::thread::spawn(|| {
        if let Err(error) = watch_workspaces() { println!("failed workspaces: {error}"); }
    });

    let (mut size, mut shown) = ((0, 0), (0, 0));
    let mut at: Option<Vec2> = None;
    loop {
        let (object, opcode, arguments) = wire.receive()?;
        let number = |index: usize| f64::from(arguments[index] as i32) / 256.0;
        match (object, opcode) {
            (1, 0) => return Err(format!("protocol error {arguments:?}").into()),
            (id, 0) if id == toplevel => size = (arguments[0], arguments[1]),
            (id, 0) if id == base => wire.send(base, 3, &[arguments[0]])?,
            (id, 0) if id == xdg => {
                wire.send(xdg, 4, &[arguments[0]])?;
                if size != shown {
                    let bytes = size.0 * size.1 * 4;
                    let path = runtime.join("touchpad-proof-pixels");
                    std::fs::write(&path, [0xff, 0x00, 0xff, 0xff].repeat((size.0 * size.1) as usize))?;
                    let (pool, buffer) = (wire.id(), wire.id());
                    wire.send_file(shm, 0, &[pool, bytes], &File::options().read(true).write(true).open(&path)?)?;
                    wire.send(pool, 0, &[buffer, 0, size.0, size.1, size.0 * 4, 1])?;
                    wire.send(surface, 1, &[buffer, 0, 0])?;
                    wire.send(surface, 9, &[0, 0, size.0, size.1])?;
                    shown = size;
                }
                wire.send(surface, 6, &[])?;
            }
            (id, 0) if id == pointer => at = Some(Vec2::new(number(2), number(3))),
            (id, 1) if id == pointer => at = None,
            (id, 2) if id == pointer => {
                let now = Vec2::new(number(1), number(2));
                if let Some(before) = at.replace(now) { println!("motion {} {}", now.x - before.x, now.y - before.y); }
            }
            (id, 3) if id == pointer => println!("button {} {}", arguments[2], arguments[3]),
            (id, 4) if id == pointer => println!("axis {} {}", arguments[1], number(2)),
            (id, 5) if id == pointer => println!("frame"),
            (id, 6) if id == pointer => println!("source {}", arguments[0]),
            (id, 7) if id == pointer => println!("stop {}", arguments[1]),
            (id, 0) if [swipe, pinch, hold].contains(&id) => println!("begin {} {}", gesture(id, swipe, pinch), arguments[3]),
            (id, 1) if id == swipe => println!("moved {} {}", number(1), number(2)),
            (id, 1) if id == pinch => println!("scaled {}", number(3)),
            (id, 1) if id == hold => println!("end hold {}", arguments[2]),
            (id, 2) if [swipe, pinch].contains(&id) => println!("end {} {}", gesture(id, swipe, pinch), arguments[2]),
            _ => {}
        }
    }
}

fn gesture(id: u32, swipe: u32, pinch: u32) -> &'static str {
    if id == swipe { "swipe" } else if id == pinch { "pinch" } else { "hold" }
}

fn watch_workspaces() -> Outcome<()> {
    let mut control = UnixStream::connect(std::env::var_os("TINYLAND_CONTROL").ok_or("no TINYLAND_CONTROL")?)?;
    control.write_all(b"{\"request\":\"subscribe\"}\n")?;
    let mut visible = 1;
    for line in BufReader::new(control).lines() {
        let line = line?;
        let (_, rest) = line.split_once("\"workspace\":").ok_or("no workspace in the state")?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let now = digits.parse()?;
        if now != visible { println!("workspace {now}"); }
        visible = now;
    }
    Ok(())
}

fn button(code: &str) -> Outcome<Button> {
    match code {
        "272" => Ok(Button::Left),
        "273" => Ok(Button::Right),
        "274" => Ok(Button::Middle),
        _ => Err(format!("unknown button {code}").into()),
    }
}

fn gesture_name(name: &str) -> Outcome<&'static str> {
    ["swipe", "pinch", "hold"].into_iter().find(|known| *known == name).ok_or_else(|| format!("unknown gesture '{name}'").into())
}

/// Reads the client's lines. Scrolling must say that fingers did it, and every group of pointer events must end.
fn session_events(lines: &[&str]) -> Outcome<Vec<Seen>> {
    let mut events = Vec::new();
    let (mut fingers, mut open) = (false, false);
    for line in lines {
        let words: Vec<&str> = line.split_whitespace().collect();
        open = match words[0] {
            "frame" => false,
            "motion" | "button" | "source" | "axis" | "stop" => true,
            _ => open,
        };
        match words[..] {
            ["frame"] => fingers = false,
            ["source", source] => fingers = source == "1",
            ["axis" | "stop", ..] if !fingers => return Err("scrolling without its source".into()),
            ["motion", x, y] => events.push(Seen::Motion(Vec2::new(x.parse()?, y.parse()?))),
            ["button", code, state] => events.push(Seen::Button(button(code)?, state == "1")),
            ["axis", "0", distance] => events.push(Seen::Scroll(Vec2::new(0.0, distance.parse()?))),
            ["axis", "1", distance] => events.push(Seen::Scroll(Vec2::new(distance.parse()?, 0.0))),
            ["stop", axis] => events.push(Seen::ScrollStop { horizontal: axis == "1", vertical: axis == "0" }),
            ["begin", name, count] => events.push(Seen::Begin(gesture_name(name)?, count.parse()?)),
            ["moved", x, y] => events.push(Seen::Moved("swipe", Vec2::new(x.parse()?, y.parse()?))),
            ["scaled", scale] => events.push(Seen::Scaled(scale.parse()?)),
            ["end", name, cancelled] => events.push(Seen::End { gesture: gesture_name(name)?, cancelled: cancelled == "1" }),
            ["workspace", number] => events.push(Seen::Workspace(number.parse()?)),
            _ => return Err(format!("unexpected line '{line}'").into()),
        }
    }
    if open { return Err("a group of pointer events has no frame".into()); }
    Ok(events)
}

/// Reads `libinput debug-events`: device, event name, time, and what is particular to the event. Its complaints about
/// the virtual device or a slow machine are not events.
fn libinput_events(lines: &[&str]) -> Outcome<Vec<Seen>> {
    let pair = |text: &str| -> Outcome<Vec2> {
        let (x, y) = text.split_once('/').ok_or_else(|| format!("no pair in '{text}'"))?;
        Ok(Vec2::new(x.trim().trim_end_matches('*').parse()?, y.trim().trim_end_matches('*').parse()?))
    };
    let mut events = Vec::new();
    for line in lines {
        if line.starts_with("libinput error: ") || line.starts_with("See https://") {
            continue;
        }
        let mut fields = line.split('\t').map(str::trim).filter(|field| !field.is_empty());
        let name = fields.next().unwrap_or_default().split_whitespace().nth(1).unwrap_or_default();
        let detail = line.rsplit('\t').next().unwrap_or_default().trim();
        let words: Vec<&str> = detail.split_whitespace().collect();
        let kind = |name: &str| gesture_name(&name.split('_').nth(1).unwrap_or_default().to_lowercase());
        match name {
            "POINTER_MOTION" => events.push(Seen::Motion(pair(detail.split('(').next().unwrap_or_default())?)),
            "POINTER_BUTTON" => {
                let code = detail.split(['(', ')']).nth(1).unwrap_or_default();
                events.push(Seen::Button(button(code)?, detail.contains("pressed")));
            }
            "POINTER_SCROLL_FINGER" => {
                let along = |axis: &str| -> Outcome<(f64, bool)> {
                    let at = words.iter().position(|word| *word == axis).ok_or_else(|| format!("no {axis} in '{line}'"))?;
                    let value = words[at + 1];
                    Ok((value.split('/').next().unwrap_or_default().parse()?, value.ends_with('*')))
                };
                let ((y, vertical), (x, horizontal)) = (along("vert")?, along("horiz")?);
                if x == 0.0 && y == 0.0 {
                    events.push(Seen::ScrollStop { horizontal, vertical });
                } else {
                    events.push(Seen::Scroll(Vec2::new(x, y)));
                }
            }
            "GESTURE_SWIPE_BEGIN" | "GESTURE_PINCH_BEGIN" | "GESTURE_HOLD_BEGIN" => events.push(Seen::Begin(kind(name)?, words[0].parse()?)),
            "GESTURE_SWIPE_UPDATE" => {
                let moved = detail.split_once(char::is_whitespace).map_or("", |(_, rest)| rest);
                events.push(Seen::Moved("swipe", pair(moved.split('(').next().unwrap_or_default())?));
            }
            "GESTURE_PINCH_UPDATE" => {
                let after = detail.split(')').nth(1).unwrap_or_default();
                events.push(Seen::Scaled(after.split_whitespace().next().unwrap_or_default().parse()?));
            }
            "GESTURE_SWIPE_END" | "GESTURE_PINCH_END" | "GESTURE_HOLD_END" => {
                events.push(Seen::End { gesture: kind(name)?, cancelled: detail.contains("cancelled") });
            }
            "DEVICE_ADDED" => {}
            _ => return Err(format!("unexpected line '{line}'").into()),
        }
    }
    Ok(events)
}

/// Compares a log with the outcome that every scenario states for its reader.
fn check(reader: &str, name: &str, log: &str) -> Outcome<()> {
    let three_fingers = setting(name)?;
    let log = std::fs::read_to_string(log)?;
    let mut wrong = 0;
    for scenario in scenarios::SCENARIOS.iter().filter(|scenario| scenario.three_fingers == three_fingers) {
        let mark = format!("{MARK}{}", scenario.name);
        let mut lines = log.lines().map(str::trim_end).skip_while(|line| *line != mark);
        lines.next().ok_or_else(|| format!("{} was not played", scenario.name))?;
        let lines: Vec<&str> = lines.take_while(|line| !line.starts_with(MARK.trim_end())).filter(|line| !line.is_empty()).collect();
        let (events, expected, reason) = match reader {
            "session" => (session_events(&lines), scenario.client.unwrap_or(scenario.engine), None),
            "libinput" => (libinput_events(&lines), scenario.libinput.map_or(scenario.engine, |(text, _)| text), scenario.libinput.map(|(_, reason)| reason)),
            _ => return Err(format!("unknown reader '{reader}'").into()),
        };
        let actual = events.map(summary).unwrap_or_else(|error| format!("unreadable: {error}"));
        if actual == expected {
            let reason = reason.map(|reason| format!(" (not '{}': {reason})", scenario.engine)).unwrap_or_default();
            println!("ok {}: {actual}{reason}", scenario.name);
        } else {
            wrong += 1;
            println!("WRONG {}: expected '{expected}', got '{actual}'", scenario.name);
        }
    }
    if wrong == 0 { Ok(()) } else { Err(format!("{wrong} scenarios differ from their stated outcome").into()) }
}
