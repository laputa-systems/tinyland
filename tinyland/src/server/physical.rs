//! The machine's own display and input devices, opened directly or through the seat broker.

use super::State;
use crate::input::{self, InputDevice, InputEvent, InputId, NodeId, NodeWatch, Touchpads};
use crate::output::DrmOutput;
use crate::seat::Session;
use std::fs::File;

const REVOKE_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

pub(super) struct OpenInput {
    pub(super) id: InputId,
    broker_id: Option<i32>,
    pub(super) path: std::path::PathBuf,
    node: Option<NodeId>,
    pub(super) device: InputDevice,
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
    fn reopen(&mut self, broker: &Session<'_>) -> Result<(), String>;
    /// Queues the nodes that came since the last look, if it is time for one, and returns the inputs they replace.
    fn look(&mut self, now: std::time::Instant) -> Vec<InputId>;
    /// Opens one queued node and returns whether more wait.
    fn open_queued(&mut self, broker: Option<&Session<'_>>) -> bool;
    fn has_pointer(&self) -> bool;
}

type OpenedInput = Result<Option<InputDevice>, String>;

pub(super) struct Devices {
    pub(super) output: Option<DrmOutput>,
    drm_id: Option<i32>,
    pub(super) inputs: Vec<OpenInput>,
    next_input: u32,
    drm_path: std::path::PathBuf,
    width: u32,
    height: u32,
    touchpads: Touchpads,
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
            output: None, drm_id: None, inputs: Vec::new(), next_input: 0, drm_path: drm_path.to_path_buf(), width, height, touchpads,
            nodes: NodeWatch::new(std::path::Path::new("/dev/input")),
            queued: Default::default(), others: Vec::new(), read_device: input::device_from_fd,
        }
    }

    /// Opens every input that is there now. One of them has to be a keyboard.
    pub(super) fn open_all_inputs(&mut self, broker: Option<&Session<'_>>) -> Result<(), String> {
        self.queued.clear();
        self.others.clear();
        self.nodes.start_over();
        for path in self.nodes.list()? { self.try_input(broker, &path); }
        input::require_keyboard(self.inputs.iter().map(|input| &input.device))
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
                self.inputs.push(OpenInput { id, broker_id, path: path.to_path_buf(), node, device });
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

    /// How long the loop may wait before it has to see to new nodes.
    pub(super) fn wake(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        if self.queued.is_empty() { self.nodes.wake(now) } else { Some(std::time::Duration::ZERO) }
    }

    pub(super) fn open_direct(&mut self) -> Result<(), String> {
        self.output = Some(
            DrmOutput::open(&self.drm_path, self.width, self.height)
                .map_err(|error| format!("display init failed: {error}"))?,
        );
        self.open_all_inputs(None).map_err(|error| format!("input discovery: {error}"))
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

    fn reopen(&mut self, broker: &Session<'_>) -> Result<(), String> {
        let (fd, id) = broker.open_device(&self.drm_path)?;
        let origin = format!("seat:{}", self.drm_path.display());
        self.drm_id = Some(id);
        self.output = Some(DrmOutput::open_from_file(File::from(fd), self.width, self.height, Some(origin))?);
        self.open_all_inputs(Some(broker))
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

    fn open_queued(&mut self, broker: Option<&Session<'_>>) -> bool {
        if let Some(path) = self.queued.pop_front() { self.try_input(broker, &path); }
        !self.queued.is_empty()
    }

    fn has_pointer(&self) -> bool {
        self.inputs.iter().any(|input| input.device.is_pointer())
    }
}

pub(super) struct Seat<'a, D> {
    pub(super) broker: Option<Session<'a>>,
    pub(super) devices: D,
}

impl<D: SeatDevices> Seat<'_, D> {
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
        state.output_lost();
        Ok(())
    }

    fn resume(&mut self, state: &mut State) -> Result<(), String> {
        let broker = self.broker.as_ref().expect("a seat resumes only under a broker");
        if let Err(error) = self.devices.reopen(broker) {
            return match self.suspend_if_disabled(state) {
                Ok(true) => Ok(()),
                Ok(false) | Err(_) => Err(format!("seat resume failed: {error}")),
            };
        }
        state.pending_present = true;
        state.suspended = false;
        eprintln!("TINYLAND_SEAT_ENABLED");
        seat_marker("laputa-seat-enabled");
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
            if remaining == 0 {
                return Err("no input devices remain".into());
            }
        }
        Ok(())
    }

    /// Takes in the devices that were plugged in since the last look, one a turn, because opening one can take a while.
    /// Those that come while the seat is away are found by the resume.
    pub(super) fn service_new_inputs(&mut self, state: &mut State, now: std::time::Instant) -> Result<(), String> {
        if state.suspended { return Ok(()); }
        // The broker hands out the device it has open under a path, so an old one is closed before its successor opens.
        for id in self.devices.look(now) {
            state.input_lost(id);
            self.devices.remove_input(id, self.broker.as_ref());
        }
        let more = self.devices.open_queued(self.broker.as_ref());
        // This also covers a pointer that a resume found.
        if self.devices.has_pointer() { state.pointer_arrived(); }
        if !more && self.devices.input_count() == 0 { return Err("no input devices remain".into()); }
        Ok(())
    }

    fn request_vt_switch(&mut self, state: &mut State, code: u16) {
        let Some(vt) = input::vt_switch_target(code, state.keyboard.modifiers()[0]) else { return };
        let Some(broker) = self.broker.as_ref() else { return };
        eprintln!("TINYLAND_VT_SWITCH vt={vt}");
        if let Err(error) = broker.switch_session(vt) {
            eprintln!("seat switch failed: {error}");
        }
    }
}

fn seat_marker(name: &str) {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let _ = std::fs::write(std::path::Path::new(&dir).join(name), b"1\n");
    }
}
