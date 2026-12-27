//! The machine's own display and input devices, opened directly or through the seat broker.

use super::State;
use crate::input::{self, InputDevice, InputEvent, InputId, Lights, NodeId, NodeWatch, Touchpads};
use crate::display_watch::DisplayWatch;
use crate::output::{DrmOutput, Pick, Socket};
use crate::seat::Session;
use std::fs::File;

const REVOKE_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);
/// How often a session without a display tries to open one, beside when the kernel says that something changed.
const DISPLAY_RETRY: std::time::Duration = std::time::Duration::from_secs(2);
/// How long after Ctrl+Alt+Fn the seat may still be taken away. No switch comes to the terminal that the session is on.
const SWITCH_SETTLE: std::time::Duration = std::time::Duration::from_secs(1);

pub(super) struct OpenInput {
    pub(super) id: InputId,
    broker_id: Option<i32>,
    pub(super) path: std::path::PathBuf,
    node: Option<NodeId>,
    pub(super) device: InputDevice,
    /// What its lights were last told to show.
    lights: Option<Lights>,
}

pub(super) enum InputRead {
    Events(Vec<(std::time::SystemTime, InputEvent)>),
    Gone,
}

pub(super) trait SeatDevices {
    fn read_inputs(&mut self) -> Result<Vec<(InputId, InputRead)>, String>;
    fn remove_input(&mut self, id: InputId, broker: Option<&Session<'_>>);
    fn input_count(&self) -> usize;
    fn release(&mut self, broker: &Session<'_>) -> Result<(), String>;
    /// Opens every input that is there.
    fn open_inputs(&mut self, broker: Option<&Session<'_>>);
    /// Opens a display and returns its size.
    fn open_display(&mut self, broker: Option<&Session<'_>>) -> Result<(u32, u32), String>;
    fn close_display(&mut self, broker: Option<&Session<'_>>);
    fn has_display(&self) -> bool;
    /// Whether the kernel said since the last call that a display may have changed.
    fn display_noticed(&mut self) -> bool;
    /// Whether the open display is still the one to use, in the mode it has.
    fn display_is_current(&self) -> bool;
    /// Queues the nodes that came since the last look, if it is time for one, and returns the inputs they replace.
    fn look(&mut self, now: std::time::Instant) -> Vec<InputId>;
    /// Opens one queued node.
    fn open_queued(&mut self, broker: Option<&Session<'_>>);
    fn has_pointer(&self) -> bool;
    fn show_lights(&mut self, _lights: Lights) {}
    fn restore_lights(&mut self) {}
}

type OpenedInput = Result<Option<InputDevice>, String>;

pub(super) struct Devices {
    pub(super) output: Option<DrmOutput>,
    drm_id: Option<i32>,
    pub(super) inputs: Vec<OpenInput>,
    next_input: u32,
    drm_path: std::path::PathBuf,
    pick: Pick,
    /// The displays that this session was shown on, the first one first.
    used: Vec<Socket>,
    touchpads: Touchpads,
    pub(super) displays: DisplayWatch,
    pub(super) nodes: NodeWatch,
    /// Nodes that came while the session ran, still to be opened.
    queued: std::collections::VecDeque<std::path::PathBuf>,
    /// Nodes that turned out to be neither a keyboard nor a pointer.
    others: Vec<(std::path::PathBuf, NodeId)>,
    pub(super) read_device: fn(std::os::fd::OwnedFd, &str, Touchpads) -> OpenedInput,
}

impl Devices {
    pub(super) fn new(drm_path: &std::path::Path, width: u32, height: u32, touchpads: Touchpads) -> Self {
        Self {
            output: None, drm_id: None, inputs: Vec::new(), next_input: 0, drm_path: drm_path.to_path_buf(), touchpads,
            pick: Pick::First { width, height }, used: Vec::new(), displays: DisplayWatch::new(),
            nodes: NodeWatch::new(std::path::Path::new("/dev/input")),
            queued: Default::default(), others: Vec::new(), read_device: input::device_from_fd,
        }
    }

    /// Opens the display and the inputs that a session starts with. One of these has to be a keyboard.
    pub(super) fn open_first(&mut self, broker: Option<&Session<'_>>) -> Result<(), String> {
        self.open_display(broker)?;
        self.open_inputs(broker);
        input::require_keyboard(self.inputs.iter().map(|input| &input.device)).map_err(|error| format!("input discovery: {error}"))
    }

    /// Opens an input, or leaves it out. A node often comes before its permissions, and their change leads to another look.
    pub(super) fn try_input(&mut self, broker: Option<&Session<'_>>, path: &std::path::Path) {
        if let Err(error) = self.open_input(broker, path) {
            let what = if path.exists() { "REFUSED" } else { "VANISHED" };
            eprintln!("TINYLAND_INPUT_{what} {error}");
        }
    }

    fn open_input(&mut self, broker: Option<&Session<'_>>, path: &std::path::Path) -> Result<(), String> {
        let node = NodeId::of(path);
        let (fd, broker_id, origin) = match broker {
            Some(broker) => {
                let (fd, id) = broker.open_device(path)?;
                (fd, Some(id), format!("seat:{}", path.display()))
            }
            None => (input::open_node(path)?, None, path.display().to_string()),
        };
        let close = || broker.zip(broker_id).map_or(Ok(()), |(broker, id)| broker.close_device(id, &origin));
        match (self.read_device)(fd, &origin, self.touchpads) {
            Ok(Some(device)) => {
                let id = InputId(self.next_input);
                self.next_input += 1;
                self.inputs.push(OpenInput { id, broker_id, path: path.to_path_buf(), node, device, lights: None });
                Ok(())
            }
            Ok(None) => {
                self.others.extend(node.map(|node| (path.to_path_buf(), node)));
                close()
            }
            Err(error) => {
                let _ = close();
                Err(error)
            }
        }
    }

    /// How long the loop may wait before it has to see to new nodes or give up a flip.
    pub(super) fn wake(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let nodes = if self.queued.is_empty() { self.nodes.wake(now) } else { Some(std::time::Duration::ZERO) };
        let flip = self.output.as_ref().and_then(|output| output.flip_deadline()).map(|deadline| deadline.saturating_duration_since(now));
        nodes.into_iter().chain(flip).min()
    }
}

impl SeatDevices for Devices {
    fn read_inputs(&mut self) -> Result<Vec<(InputId, InputRead)>, String> {
        let mut reads = Vec::new();
        for input in &mut self.inputs {
            match input.device.read() {
                Ok(events) => reads.push((input.id, InputRead::Events(events))),
                Err(error) if input::is_gone(&error) => reads.push((input.id, InputRead::Gone)),
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(reads)
    }

    fn remove_input(&mut self, id: InputId, broker: Option<&Session<'_>>) {
        let Some(position) = self.inputs.iter().position(|input| input.id == id) else { return };
        let input = self.inputs.remove(position);
        drop(input.device);
        if let (Some(broker), Some(broker_id)) = (broker, input.broker_id) {
            let _ = broker.close_device(broker_id, "input");
        }
    }

    fn input_count(&self) -> usize {
        self.inputs.len()
    }

    fn release(&mut self, broker: &Session<'_>) -> Result<(), String> {
        self.output = None;
        for input in self.inputs.drain(..) {
            drop(input.device);
            if let Some(id) = input.broker_id {
                broker.close_device(id, "input")?;
            }
        }
        if let Some(id) = self.drm_id.take() {
            broker.close_device(id, "drm")?;
        }
        Ok(())
    }

    fn open_inputs(&mut self, broker: Option<&Session<'_>>) {
        self.queued.clear();
        self.others.clear();
        self.nodes.start_over();
        match self.nodes.list() {
            Ok(paths) => for path in paths { self.try_input(broker, &path); },
            Err(error) => eprintln!("TINYLAND_INPUT_LOOK_FAILED {error}"),
        }
    }

    fn open_display(&mut self, broker: Option<&Session<'_>>) -> Result<(u32, u32), String> {
        // What changed up to now shows in what is opened.
        self.displays.noticed();
        let output = match broker {
            Some(broker) => {
                let (fd, id) = broker.open_device(&self.drm_path)?;
                self.drm_id = Some(id);
                DrmOutput::open_from_file(File::from(fd), self.pick, &self.used, Some(format!("seat:{}", self.drm_path.display())))
            }
            None => DrmOutput::open(&self.drm_path, self.pick, &self.used),
        };
        let output = output.inspect_err(|_| self.close_display(broker))?;
        if matches!(self.pick, Pick::First { .. }) { self.pick = if output.is_a_guess() { Pick::Any } else { Pick::Connected }; }
        if !output.is_a_guess() && !self.used.contains(&output.socket()) { self.used.push(output.socket()); }
        let size = output.size();
        self.output = Some(output);
        Ok(size)
    }

    fn close_display(&mut self, broker: Option<&Session<'_>>) {
        self.output = None;
        if let Some((broker, id)) = broker.zip(self.drm_id.take()) {
            if let Err(error) = broker.close_device(id, "drm") { eprintln!("TINYLAND_DISPLAY_CLOSE_FAILED {error}"); }
        }
    }

    fn has_display(&self) -> bool { self.output.is_some() }

    fn display_noticed(&mut self) -> bool { self.displays.noticed() }

    fn display_is_current(&self) -> bool {
        self.output.as_ref().is_some_and(|output| output.is_current(self.pick, &self.used))
    }

    fn look(&mut self, now: std::time::Instant) -> Vec<InputId> {
        // Every queued node gets its turn before the folder is listed again.
        if !self.queued.is_empty() || !self.nodes.due(now) { return Vec::new(); }
        let listed = self.nodes.list().unwrap_or_else(|error| {
            eprintln!("TINYLAND_INPUT_LOOK_FAILED {error}");
            Vec::new()
        });
        self.others.retain(|(path, node)| NodeId::of(path) == Some(*node));
        let mut replaced = Vec::new();
        for path in listed {
            let Some(node) = NodeId::of(&path) else { continue };
            if let Some(input) = self.inputs.iter().find(|input| input.path == path) {
                if input.node == Some(node) { continue; }
                replaced.push(input.id);
            } else if self.others.iter().any(|(other, _)| *other == path) {
                continue;
            }
            self.queued.push_back(path);
        }
        replaced
    }

    fn open_queued(&mut self, broker: Option<&Session<'_>>) {
        if let Some(path) = self.queued.pop_front() { self.try_input(broker, &path); }
    }

    fn has_pointer(&self) -> bool {
        self.inputs.iter().any(|input| input.device.is_pointer())
    }

    fn show_lights(&mut self, lights: Lights) {
        for input in self.inputs.iter_mut().filter(|input| input.lights != Some(lights)) {
            input.lights = Some(lights);
            // Only a light is lost, on a device that is being unplugged or whose node can only be read.
            let _ = input.device.show_lights(lights);
        }
    }

    fn restore_lights(&mut self) {
        for input in &mut self.inputs {
            input.device.restore_lights();
            input.lights = None;
        }
    }
}

impl Seat<'_, Devices> {
    /// How long the loop may wait for the devices of a seat that is not away.
    pub(super) fn wake(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let lights = self.leaving.map(|until| until.saturating_duration_since(now));
        self.devices.wake(now).into_iter().chain(self.display_wake(now)).chain(lights).min()
    }
}

pub(super) struct Seat<'a, D> {
    /// Before the broker, so that the devices are let go of first: the broker revokes them when its connection closes.
    pub(super) devices: D,
    pub(super) broker: Option<Session<'a>>,
    /// When to try again to open a display, while there is none.
    retry: Option<std::time::Instant>,
    opened: Option<std::time::Instant>,
    /// Why there is no display, as last said in the log.
    missing: String,
    /// Until when a requested switch may still come. The lights stay as they were found for that long.
    leaving: Option<std::time::Instant>,
}

impl<'a, D: SeatDevices> Seat<'a, D> {
    pub(super) fn new(broker: Option<Session<'a>>, devices: D) -> Self {
        Self { broker, devices, retry: None, opened: None, missing: String::new(), leaving: None }
    }

    pub(super) fn service_broker(&mut self, state: &mut State) -> Result<(), String> {
        let Some(broker) = self.broker.as_ref() else { return Ok(()) };
        broker.dispatch().map_err(|error| format!("seat dispatch failed: {error}"))?;
        if broker.take_disabled() {
            self.suspend(state)
        } else if broker.take_enabled() && state.suspended {
            self.resume(state)
        } else {
            Ok(())
        }
    }

    fn suspend(&mut self, state: &mut State) -> Result<(), String> {
        let broker = self.broker.as_ref().expect("a seat suspends only under a broker");
        // An enable from before this disable is over. The next one comes only after the acknowledgment.
        broker.take_enabled();
        state.suspend_input();
        state.abandon_frame();
        self.devices
            .release(broker)
            .and_then(|()| broker.acknowledge_disable())
            .map_err(|error| format!("seat disable failed: {error}"))?;
        eprintln!("TINYLAND_SEAT_DISABLED");
        seat_marker("laputa-seat-disabled");
        state.suspended = true;
        self.leaving = None;
        state.lock_covers();
        Ok(())
    }

    fn resume(&mut self, state: &mut State) -> Result<(), String> {
        let display = self.devices.open_display(self.broker.as_ref());
        // The seat may have gone away again, which shows in a refusal before the notice comes.
        if display.is_err() && self.suspend_if_disabled(state)? { return Ok(()); }
        self.devices.open_inputs(self.broker.as_ref());
        state.suspended = false;
        self.take_display(state, display);
        eprintln!("TINYLAND_SEAT_ENABLED");
        seat_marker("laputa-seat-enabled");
        Ok(())
    }

    /// Goes on with a display that was opened, or without one.
    fn take_display(&mut self, state: &mut State, display: Result<(u32, u32), String>) {
        match display {
            Ok(size) => {
                self.retry = None;
                self.opened = Some(std::time::Instant::now());
                if !self.missing.is_empty() { eprintln!("TINYLAND_DISPLAY_BACK size={}x{}", size.0, size.1); }
                self.missing.clear();
                state.show_on(size);
            }
            Err(error) => {
                self.retry = Some(std::time::Instant::now() + DISPLAY_RETRY);
                if self.missing != error { eprintln!("TINYLAND_DISPLAY_MISSING {error}"); }
                self.missing = error;
                state.display_lost();
            }
        }
    }

    /// When to try again to open a display, if there is none.
    pub(super) fn display_wake(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        if self.devices.has_display() { return None; }
        Some(self.retry.map_or(std::time::Duration::ZERO, |retry| retry.saturating_duration_since(now)))
    }

    /// Follows a display that was changed, unplugged or plugged in. The session goes on without one.
    pub(super) fn service_display(&mut self, state: &mut State, now: std::time::Instant) {
        if state.suspended { return; }
        let noticed = self.devices.display_noticed();
        if self.devices.has_display() {
            if !noticed || self.devices.display_is_current() { return; }
            state.abandon_frame();
            self.devices.close_display(self.broker.as_ref());
        } else if !noticed && self.retry.is_some_and(|retry| now < retry) {
            return;
        }
        let display = self.devices.open_display(self.broker.as_ref());
        self.take_display(state, display);
    }

    /// Lets go of a display that failed, unless the broker took it. It is opened again
    /// at the next turn, or a little later if it had only just been opened. A session whose display never showed
    /// anything ends instead, so that whoever started it can say so.
    pub(super) fn display_failed(&mut self, state: &mut State, error: String) -> Result<(), String> {
        if self.suspend_if_disabled(state)? { return Ok(()); }
        if !state.shown { return Err(error); }
        state.abandon_frame();
        self.devices.close_display(self.broker.as_ref());
        self.take_display(state, Err(error));
        self.retry = self.opened.map(|opened| opened + DISPLAY_RETRY);
        Ok(())
    }

    /// Suspends if the broker took the devices away, and returns whether it did. That shows in a failed request before the
    /// notice arrives, so a failure counts only after this returns false.
    pub(super) fn suspend_if_disabled(&mut self, state: &mut State) -> Result<bool, String> {
        let Some(broker) = self.broker.as_ref() else { return Ok(false) };
        if !broker.take_disabled() {
            broker.dispatch_wait(REVOKE_SETTLE).map_err(|error| format!("seat dispatch failed: {error}"))?;
            if !broker.take_disabled() {
                return Ok(false);
            }
        }
        self.suspend(state)?;
        Ok(true)
    }

    pub(super) fn service_inputs(&mut self, state: &mut State) -> Result<(), String> {
        let mut arrived = Vec::new();
        let mut lost = Vec::new();
        let now = input::monotonic_now();
        for (id, read) in self.devices.read_inputs()? {
            match read {
                InputRead::Events(events) => {
                    arrived.extend(events.into_iter().map(|(time, event)| (time, id, event)));
                }
                InputRead::Gone => lost.push(id),
            }
        }
        if !lost.is_empty() && self.suspend_if_disabled(state)? {
            return Ok(());
        }
        arrived.sort_by_key(|(time, _, _)| *time);
        for (time, id, event) in arrived {
            let pressed = match &event {
                InputEvent::Key { code, down: true } => Some(*code),
                _ => None,
            };
            if state.input_event(id, event) {
                if let Some(code) = pressed {
                    state.key_typed(time, code);
                    self.request_vt_switch(state, code);
                }
            }
        }
        state.advance_touchpads(now);
        if !lost.is_empty() {
            for id in lost {
                state.input_lost(id);
                self.devices.remove_input(id, self.broker.as_ref());
            }
            let remaining = self.devices.input_count();
            eprintln!("TINYLAND_INPUT_LOST remaining={remaining}");
        }
        Ok(())
    }

    /// Has every keyboard's lights say what is locked, also on one that was only just opened.
    pub(super) fn show_lights(&mut self, state: &State, now: std::time::Instant) {
        if self.leaving.is_some_and(|until| now < until) { return; }
        self.leaving = None;
        self.devices.show_lights(state.keyboard.lights());
    }

    /// Takes in the devices that were plugged in since the last look, one a turn, because opening one can take a while.
    /// Those that come while the seat is away are found by the resume.
    pub(super) fn service_new_inputs(&mut self, state: &mut State, now: std::time::Instant) {
        if state.suspended { return; }
        // The broker hands out the device it has open under a path, so an old one is closed before its successor opens.
        for id in self.devices.look(now) {
            state.input_lost(id);
            self.devices.remove_input(id, self.broker.as_ref());
        }
        self.devices.open_queued(self.broker.as_ref());
        // This also covers a pointer that a resume found.
        if self.devices.has_pointer() { state.pointer_arrived(); }
    }

    fn request_vt_switch(&mut self, state: &mut State, code: u16) {
        let Some(vt) = input::vt_switch_target(code, state.keyboard.modifiers()[0]) else { return };
        let Some(broker) = self.broker.as_ref() else { return };
        eprintln!("TINYLAND_VT_SWITCH vt={vt}");
        // The broker takes the devices before it says so, and then it is too late for this.
        self.devices.restore_lights();
        match broker.switch_session(vt) {
            Ok(()) => self.leaving = Some(std::time::Instant::now() + SWITCH_SETTLE),
            Err(error) => eprintln!("seat switch failed: {error}"),
        }
    }
}

fn seat_marker(name: &str) {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let _ = std::fs::write(std::path::Path::new(&dir).join(name), b"1\n");
    }
}
