use super::seat::never;
use super::*;
use crate::input::fake::FakeDevice;
use crate::input::{InputDevice, Lights, NodeWatch, Touchpads};
use crate::seat::fake_broker::{seat_opened_body, start_server};
use crate::seat::Session;
use crate::server::physical::{InputRead, OpenInput};
use seatd_protocol::wire::{
    CLIENT_CLOSE_DEVICE, CLIENT_DISABLE_SEAT, CLIENT_OPEN_DEVICE, CLIENT_OPEN_SEAT, CLIENT_SWITCH_SESSION, SERVER_DEVICE_CLOSED,
    SERVER_DEVICE_OPENED, SERVER_DISABLE_SEAT, SERVER_ENABLE_SEAT, SERVER_ERROR, SERVER_SEAT_DISABLED, SERVER_SEAT_OPENED,
    SERVER_SESSION_SWITCHED,
};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SEAT_CAPABILITIES: u16 = 0;
const SEAT_GET_POINTER: u16 = 0;
const KEYBOARD_KEYMAP: u16 = 0;

/// The session that the seat is on.
const HERE: i32 = 1;
const REFUSED: i32 = 3;
const AWAY_AGAIN: i32 = 10;

type Log = Arc<Mutex<Vec<String>>>;

/// Answers like seatd: it opens the files it is asked for, hands out the same open file again while a path is not closed,
/// and refuses what nobody may read. A switch away takes the seat, and the acknowledgment gives it back. After a switch
/// to session `AWAY_AGAIN` plus a number, the seat is lost once more when that many devices are open again.
fn broker(log: Log) -> std::os::fd::OwnedFd {
    let (client, _) = start_server(move |conn| {
        let mut open: Vec<(i32, String, File, usize)> = Vec::new();
        let (mut last, mut active, mut again) = (0, true, None);
        while let Some((opcode, body)) = conn.next_msg() {
            match opcode {
                CLIENT_OPEN_SEAT => conn.send(SERVER_SEAT_OPENED, &seat_opened_body("seat0")),
                CLIENT_OPEN_DEVICE => {
                    let path = std::str::from_utf8(&body[2..body.len() - 1]).unwrap().to_owned();
                    log.lock().unwrap().push(format!("open {}", name(&path)));
                    if again == Some(open.len()) {
                        again = None;
                        active = false;
                        conn.send(SERVER_ERROR, &rustix::io::Errno::PERM.raw_os_error().to_ne_bytes());
                        conn.send(SERVER_DISABLE_SEAT, &[]);
                        continue;
                    }
                    let known = open.iter().position(|(_, known, ..)| *known == path);
                    let readable = std::fs::metadata(&path).is_ok_and(|file| file.permissions().mode() & 0o444 != 0);
                    if !active || known.is_none() && !readable {
                        conn.send(SERVER_ERROR, &rustix::io::Errno::ACCESS.raw_os_error().to_ne_bytes());
                        continue;
                    }
                    let index = known.unwrap_or_else(|| {
                        last += 1;
                        let file = File::open(&path).unwrap();
                        open.push((last, path, file, 0));
                        open.len() - 1
                    });
                    open[index].3 += 1;
                    let copy = open[index].2.try_clone().unwrap();
                    conn.send_fd(SERVER_DEVICE_OPENED, &open[index].0.to_ne_bytes(), copy.into());
                }
                CLIENT_CLOSE_DEVICE => {
                    let id = i32::from_ne_bytes(body.try_into().unwrap());
                    let index = open.iter().position(|(known, ..)| *known == id).unwrap();
                    log.lock().unwrap().push(format!("close {}", name(&open[index].1)));
                    open[index].3 -= 1;
                    if open[index].3 == 0 { open.remove(index); }
                    conn.send(SERVER_DEVICE_CLOSED, &[]);
                }
                CLIENT_SWITCH_SESSION => {
                    let session = i32::from_ne_bytes(body.try_into().unwrap());
                    if session == REFUSED {
                        conn.send(SERVER_ERROR, &rustix::io::Errno::INVAL.raw_os_error().to_ne_bytes());
                        continue;
                    }
                    if session == HERE {
                        conn.send(SERVER_SESSION_SWITCHED, &[]);
                        continue;
                    }
                    active = false;
                    again = usize::try_from(session - AWAY_AGAIN).ok();
                    conn.send(SERVER_SESSION_SWITCHED, &[]);
                    conn.send(SERVER_DISABLE_SEAT, &[]);
                }
                CLIENT_DISABLE_SEAT => {
                    active = true;
                    conn.send(SERVER_SEAT_DISABLED, &[]);
                    conn.send(SERVER_ENABLE_SEAT, &[]);
                }
                other => panic!("unexpected request {other}"),
            }
        }
    });
    client
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap()
}

/// The real devices of a session, without its display.
struct Inputs(Devices);

impl SeatDevices for Inputs {
    fn read_inputs(&mut self) -> Result<Vec<(InputId, InputRead)>, String> { self.0.read_inputs() }
    fn remove_input(&mut self, id: InputId, broker: Option<&Session<'_>>) { self.0.remove_input(id, broker); }
    fn input_count(&self) -> usize { self.0.input_count() }
    fn release(&mut self, broker: &Session<'_>) -> Result<(), String> { self.0.release(broker) }
    fn open_inputs(&mut self, broker: Option<&Session<'_>>) { self.0.open_inputs(broker); }
    fn open_display(&mut self, _broker: Option<&Session<'_>>) -> Result<(u32, u32), String> { Ok((2, 1)) }
    fn close_display(&mut self, _broker: Option<&Session<'_>>) {}
    fn has_display(&self) -> bool { true }
    fn display_noticed(&mut self) -> bool { false }
    fn display_is_current(&self) -> bool { true }
    fn look(&mut self, now: Instant) -> Vec<InputId> { self.0.look(now) }
    fn open_queued(&mut self, broker: Option<&Session<'_>>) { self.0.open_queued(broker); }
    fn has_pointer(&self) -> bool { self.0.has_pointer() }
    fn show_lights(&mut self, lights: Lights) { self.0.show_lights(lights); }
    fn restore_lights(&mut self) { self.0.restore_lights(); }
}

/// A session whose device folder is a temporary one.
struct Desk {
    f: Fixture,
    folder: tempfile::TempDir,
    inner: &'static str,
    seat: Seat<'static, Inputs>,
    log: Log,
}

impl Desk {
    /// Starts with one keyboard, `event0`.
    fn new(f: Fixture, brokered: bool) -> Self {
        Self::inside(f, brokered, "")
    }

    /// The same with the nodes in a folder inside of the temporary one.
    fn inside(f: Fixture, brokered: bool, inner: &'static str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let nodes = folder.path().join(inner);
        std::fs::create_dir_all(&nodes).unwrap();
        plug(&nodes, "event0", "keyboard");
        let log = Log::default();
        let broker = brokered.then(|| Session::from_conn(broker(log.clone()), &never, Duration::from_secs(5)).unwrap());
        let mut devices = Devices::new(Path::new("/dev/null"), 2, 1, Touchpads::PlainPointers);
        devices.nodes = NodeWatch::new(&nodes);
        devices.read_device = FakeDevice::open;
        devices.open_inputs(broker.as_ref());
        log.lock().unwrap().clear();
        Self { f, folder, inner, seat: Seat::new(broker, Inputs(devices)), log }
    }

    fn nodes(&self) -> std::path::PathBuf {
        self.folder.path().join(self.inner)
    }

    fn plug(&self, name: &str, kind: &str) {
        plug(&self.nodes(), name, kind);
    }

    fn unplug(&self, name: &str) {
        std::fs::remove_file(self.nodes().join(name)).unwrap();
    }

    fn allow(&self, name: &str, mode: u32) {
        std::fs::set_permissions(self.nodes().join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Adds an event to a device.
    fn send(&self, name: &str, event: &str) {
        let mut file = File::options().append(true).open(self.nodes().join(name)).unwrap();
        writeln!(file, "{event}").unwrap();
    }

    fn turn(&mut self, now: Instant) {
        self.seat.service_new_inputs(&mut self.f.state, now);
    }

    /// Notices what changed, and lets the loop go on until all of it is seen to.
    fn settle(&mut self) {
        let now = Instant::now();
        self.turn(now);
        // Moving the watch to another folder is a change too.
        for second in 1..=20 { self.turn(now + Duration::from_secs(second)); }
        assert_eq!(self.devices().wake(now), None, "nothing is left to look at");
    }

    fn devices(&self) -> &Devices {
        &self.seat.devices.0
    }

    fn open(&self) -> Vec<&str> {
        self.devices().inputs.iter().map(|input| name(input.path.to_str().unwrap())).collect()
    }

    /// What the lights of each device were told to show since it was opened.
    fn lights(&mut self) -> Vec<Vec<Lights>> {
        self.lights_at(Instant::now())
    }

    fn lights_at(&mut self, now: Instant) -> Vec<Vec<Lights>> {
        self.seat.show_lights(&self.f.state, now);
        let told = |input: &OpenInput| match &input.device {
            InputDevice::Fake(fake) => fake.lights.clone(),
            _ => unreachable!(),
        };
        self.devices().inputs.iter().map(told).collect()
    }

    /// What the broker was asked since the last call.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }

    fn switch(&self, session: i32) {
        self.seat.broker.as_ref().unwrap().switch_session(session).unwrap();
    }

    fn serve_broker_until(&mut self, suspended: bool) {
        for _ in 0..200 {
            self.seat.service_broker(&mut self.f.state).unwrap();
            if self.f.state.suspended == suspended { return; }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the seat never became suspended: {suspended}");
    }
}

fn plug(folder: &Path, name: &str, kind: &str) {
    std::fs::write(folder.join(name), format!("{kind}\n")).unwrap();
}

#[test]
fn a_keyboard_plugged_in_types_with_the_locks_the_session_has() {
    let (mut f, keyboard) = keyboard_world();
    key(&mut f, 9, KEY_CAPSLOCK, true);
    key(&mut f, 9, KEY_CAPSLOCK, false);
    let locked = f.state.keyboard.modifiers()[2];
    assert_ne!(locked, 0);
    f.events();

    let mut desk = Desk::new(f, true);
    desk.plug("event1", "keyboard");
    desk.settle();
    assert_eq!(desk.open(), ["event0", "event1"]);
    desk.send("event1", &KEY_A.to_string());
    desk.seat.service_inputs(&mut desk.f.state).unwrap();
    let events = desk.f.events();
    assert_eq!(key_events(&events, &keyboard), [(u32::from(KEY_A), 1)]);
    assert!(sent(&events, &keyboard, KEYBOARD_KEYMAP).is_empty(), "the layout stays the one the client has");
    assert_eq!(desk.f.state.keyboard.modifiers()[2], locked);
}

#[test]
fn the_lights_of_every_keyboard_say_what_is_locked() {
    let lights = |caps_lock, num_lock| Lights { caps_lock, num_lock };
    let mut desk = Desk::new(Fixture::with_output((100, 100)), true);
    let press = |desk: &mut Desk, code| {
        key(&mut desk.f, 9, code, true);
        key(&mut desk.f, 9, code, false);
    };
    assert_eq!(desk.lights(), [[lights(false, false)]], "a light that was on before the session goes out");
    press(&mut desk, KEY_A);
    assert_eq!(desk.lights(), [[lights(false, false)]], "nothing new is not said again");
    press(&mut desk, KEY_CAPSLOCK);
    assert_eq!(desk.lights(), [[lights(false, false), lights(true, false)]]);
    press(&mut desk, KEY_NUMLOCK);
    desk.plug("event1", "keyboard");
    desk.settle();
    assert_eq!(desk.lights(), [vec![lights(false, false), lights(true, false), lights(true, true)], vec![lights(true, true)]]);
    press(&mut desk, KEY_CAPSLOCK);
    assert_eq!(desk.lights()[1], [lights(true, true), lights(false, true)]);

    let restored = |desk: &Desk| match &desk.devices().inputs[0].device {
        InputDevice::Fake(fake) => fake.restored,
        _ => unreachable!(),
    };
    for code in [KEY_LEFTCTRL, KEY_LEFTALT] { desk.send("event0", &code.to_string()); }
    desk.seat.service_inputs(&mut desk.f.state).unwrap();
    assert_eq!(restored(&desk), 0);
    desk.send("event0", &KEY_F2.to_string());
    desk.seat.service_inputs(&mut desk.f.state).unwrap();
    assert_eq!(restored(&desk), 1, "while the devices are still the session's");
    // The next one to open it reads what it is from the start of the file.
    desk.plug("event0", "keyboard");
    desk.serve_broker_until(true);
    assert!(desk.lights().is_empty());
    desk.serve_broker_until(false);
    assert_eq!(desk.lights(), [[lights(false, false)], [lights(false, false)]], "the locks end with a switch away");
}

#[test]
fn the_lights_come_back_when_no_switch_follows() {
    let (off, caps) = (Lights { caps_lock: false, num_lock: false }, Lights { caps_lock: true, num_lock: false });
    for (session, function_key) in [(HERE, KEY_F1), (REFUSED, KEY_F3)] {
        let mut desk = Desk::new(Fixture::with_output((100, 100)), true);
        key(&mut desk.f, 9, KEY_CAPSLOCK, true);
        key(&mut desk.f, 9, KEY_CAPSLOCK, false);
        assert_eq!(desk.lights(), [[caps]]);
        for code in [KEY_LEFTCTRL, KEY_LEFTALT, function_key] { desk.send("event0", &code.to_string()); }
        desk.seat.service_inputs(&mut desk.f.state).unwrap();
        let now = Instant::now();
        if session == HERE {
            assert_eq!(desk.lights_at(now), [[caps]], "a switch may still come");
            key(&mut desk.f, 9, KEY_CAPSLOCK, true);
            key(&mut desk.f, 9, KEY_CAPSLOCK, false);
            assert_eq!(desk.lights_at(now), [[caps]], "also with a lock that changes meanwhile");
            assert_eq!(desk.lights_at(now + Duration::from_secs(2)), [[caps, off]]);
        } else {
            assert_eq!(desk.lights_at(now), [[caps, caps]], "a refusal is known at once");
        }
        assert!(!desk.f.state.suspended);
    }
}

#[test]
fn the_first_pointer_is_announced_once_and_enters_the_window_under_it() {
    let mut f = Fixture::with_output((100, 100));
    let seats: Vec<_> = (0..2).map(|_| {
        let seat = f.client.create_resource::<wl_seat::WlSeat, (), State>(&f.state.dh, 5, ()).unwrap();
        f.state.seats.push(SeatData::new(seat.clone()));
        seat
    }).collect();
    f.state.seats[1].released = true;
    mapped_toplevel(&mut f, 3);
    f.events();

    let mut desk = Desk::new(f, true);
    desk.settle();
    assert!(desk.f.events().is_empty(), "a keyboard is no news");
    desk.plug("event1", "mouse");
    desk.settle();
    let events = desk.f.events();
    assert_eq!(sent(&events, &seats[0], SEAT_CAPABILITIES), [[3]]);
    assert!(sent(&events, &seats[1], SEAT_CAPABILITIES).is_empty(), "a released seat is told nothing");
    let events = messages(&desk.f.request(&seats[0], SEAT_GET_POINTER, &[2]));
    assert!(events.iter().any(|(object, opcode, _)| (*object, *opcode) == (2, POINTER_ENTER)), "{events:?}");

    let before = desk.f.state.pointer.position;
    desk.send("event1", "move");
    desk.seat.service_inputs(&mut desk.f.state).unwrap();
    assert_eq!(desk.f.state.pointer.position, (before.0 + 1.0, before.1));

    desk.plug("event2", "mouse");
    desk.settle();
    assert!(sent(&desk.f.events(), &seats[0], SEAT_CAPABILITIES).is_empty(), "a second pointer is no news");
}

#[test]
fn a_node_that_may_not_be_opened_yet_is_tried_again_when_it_changes() {
    let mut desk = Desk::new(Fixture::new(), true);
    desk.plug("event1", "keyboard");
    desk.allow("event1", 0);
    desk.settle();
    assert_eq!((desk.open(), desk.asked()), (vec!["event0"], vec!["open event1".to_string()]));
    desk.settle();
    assert!(desk.asked().is_empty(), "nothing is tried without a change");
    desk.allow("event1", 0o600);
    desk.settle();
    assert_eq!((desk.open(), desk.asked()), (vec!["event0", "event1"], vec!["open event1".to_string()]));
}

#[test]
fn an_open_device_is_not_opened_again() {
    let mut desk = Desk::new(Fixture::new(), true);
    desk.plug("event1", "mouse");
    desk.settle();
    desk.asked();
    desk.allow("event1", 0o600);
    desk.plug("mouse0", "mouse");
    desk.settle();
    assert_eq!(desk.open(), ["event0", "event1"]);
    assert!(desk.asked().is_empty());
}

#[test]
fn a_device_plugged_in_around_a_switch_is_opened_once_when_the_seat_is_back() {
    for noticed in [false, true] {
        let mut desk = Desk::new(Fixture::new(), true);
        desk.plug("event1", "keyboard");
        if noticed { desk.turn(Instant::now()); }
        desk.switch(2);
        desk.serve_broker_until(true);
        desk.plug("event2", "mouse");
        for _ in 0..5 { desk.turn(Instant::now() + Duration::from_secs(1)); }
        assert_eq!(desk.asked(), ["close event0"], "nothing is opened while the seat is away");
        assert!(!desk.f.state.has_pointer);

        desk.serve_broker_until(false);
        desk.settle();
        assert_eq!(desk.open(), ["event0", "event1", "event2"]);
        assert_eq!(desk.asked(), ["open event0", "open event1", "open event2"]);
        assert!(desk.f.state.has_pointer, "a pointer found on return counts too");
    }
}

#[test]
fn a_node_that_comes_back_under_its_name_is_a_new_device() {
    for read_first in [true, false] {
        let mut desk = Desk::new(Fixture::new(), true);
        desk.plug("event1", "keyboard");
        desk.settle();
        desk.send("event1", &KEY_A.to_string());
        desk.seat.service_inputs(&mut desk.f.state).unwrap();
        assert_eq!(desk.f.state.held.keys().collect::<Vec<_>>(), [KEY_A]);
        let old = desk.devices().inputs[1].id;
        desk.asked();

        desk.unplug("event1");
        desk.plug("event1", "keyboard");
        if read_first { desk.seat.service_inputs(&mut desk.f.state).unwrap(); }
        desk.settle();
        assert_eq!(desk.open(), ["event0", "event1"]);
        assert_eq!(desk.asked(), ["close event1", "open event1"], "the broker lets go of the old one first");
        assert_ne!(desk.devices().inputs[1].id, old);
        assert_eq!(desk.f.state.held.keys().count(), 0, "keys of the old one are let go");
        desk.send("event1", &KEY_B.to_string());
        desk.seat.service_inputs(&mut desk.f.state).unwrap();
        assert_eq!(desk.f.state.held.keys().collect::<Vec<_>>(), [KEY_B]);
    }
}

#[test]
fn a_flood_of_changes_leads_to_one_look_and_one_open_a_turn() {
    let mut desk = Desk::new(Fixture::new(), true);
    let names: Vec<String> = (1..=9).map(|number| format!("event{number}")).collect();
    for name in &names { desk.plug(name, "mouse"); }
    // More than the kernel queues for a watch, so some notices are lost.
    for round in 0..20_000 { desk.allow(&names[round % names.len()], if round % 2 == 0 { 0o600 } else { 0o644 }); }
    let now = Instant::now();
    assert!(desk.devices().nodes.poll_fd().is_some());
    desk.turn(now);
    assert!(desk.devices().nodes.poll_fd().is_none(), "more notices do not wake the loop");
    let wait = desk.devices().wake(now).unwrap();
    assert!(!wait.is_zero());
    desk.turn(now + wait / 2);
    assert!(desk.asked().is_empty(), "it is too early to look");
    for opened in 1..=names.len() {
        // One that comes in between has to wait for the next look, however late it gets.
        if opened == 2 { desk.plug("event10", "mouse"); }
        desk.turn(now + wait + Duration::from_secs(opened as u64));
        assert_eq!(desk.open().len(), 1 + opened);
        assert_eq!(desk.devices().wake(now), (opened < names.len()).then_some(Duration::ZERO));
    }
    desk.settle();
    let opened: Vec<String> = names.iter().map(String::as_str).chain(["event10"]).map(|name| format!("open {name}")).collect();
    assert_eq!(desk.asked(), opened);
}

#[test]
fn a_device_that_is_no_keyboard_or_pointer_is_closed_and_left_alone() {
    let mut desk = Desk::new(Fixture::new(), true);
    desk.plug("event1", "lid switch");
    desk.settle();
    assert_eq!(desk.asked(), ["open event1", "close event1"]);
    desk.allow("event1", 0o600);
    desk.settle();
    assert_eq!((desk.open(), desk.asked()), (vec!["event0"], Vec::new()));

    desk.plug("next", "keyboard");
    std::fs::rename(desk.folder.path().join("next"), desk.folder.path().join("event1")).unwrap();
    desk.settle();
    assert_eq!((desk.open(), desk.asked()), (vec!["event0", "event1"], vec!["open event1".to_string()]));
}

#[test]
fn a_broken_device_is_closed_and_the_session_goes_on() {
    let mut desk = Desk::new(Fixture::new(), true);
    desk.plug("event1", "teapot");
    desk.settle();
    assert_eq!((desk.open(), desk.asked()), (vec!["event0"], vec!["open event1".to_string(), "close event1".to_string()]));

    desk.unplug("event0");
    desk.plug("event0", "teapot");
    desk.settle();
    assert_eq!(desk.open(), [""; 0], "the last input is gone too");
    desk.plug("event2", "keyboard");
    desk.settle();
    assert_eq!(desk.open(), ["event2"]);
}

#[test]
fn a_resume_leaves_out_the_inputs_that_are_refused() {
    let mut desk = Desk::new(Fixture::new(), true);
    desk.plug("event1", "teapot");
    desk.plug("event2", "keyboard");
    desk.allow("event2", 0);
    desk.switch(2);
    desk.serve_broker_until(true);
    desk.asked();
    desk.serve_broker_until(false);
    desk.settle();
    assert_eq!(desk.open(), ["event0"]);
    assert_eq!(desk.asked(), ["open event0", "open event1", "close event1", "open event2"]);
    desk.allow("event2", 0o600);
    desk.settle();
    assert_eq!(desk.open(), ["event0", "event2"], "it is tried again when it changes");
}

#[test]
fn a_resume_without_a_keyboard_waits_for_one() {
    let mut desk = Desk::new(Fixture::new(), true);
    desk.allow("event0", 0);
    desk.switch(2);
    desk.serve_broker_until(true);
    desk.serve_broker_until(false);
    desk.settle();
    assert_eq!(desk.open(), [""; 0]);
    desk.allow("event0", 0o600);
    desk.settle();
    assert_eq!(desk.open(), ["event0"]);
}

/// The kernel removes `/dev/input` with its last node, and makes it anew with the next one.
#[test]
fn a_session_outlives_its_last_input_and_the_folder_of_the_nodes() {
    for how in 0..3 {
        let mut desk = Desk::inside(Fixture::new(), true, "input");
        let input = desk.nodes();
        desk.send("event0", &KEY_A.to_string());
        desk.seat.service_inputs(&mut desk.f.state).unwrap();
        assert_eq!(desk.f.state.held.keys().count(), 1);
        desk.unplug("event0");
        if how != 1 { std::fs::remove_dir(&input).unwrap(); }
        desk.seat.service_inputs(&mut desk.f.state).unwrap();
        if how != 2 { desk.settle(); }
        assert_eq!(desk.open(), [""; 0]);
        assert_eq!(desk.f.state.held.keys().count(), 0, "keys of the last one are let go");
        // Twice, since the watch has to move back and forth.
        for name in ["event3", "event4"] {
            std::fs::create_dir_all(&input).unwrap();
            desk.plug(name, "keyboard");
            desk.settle();
            assert_eq!(desk.open(), [name]);
            std::fs::write(desk.folder.path().join("other"), b"").unwrap();
            desk.turn(Instant::now());
            assert_eq!(desk.devices().wake(Instant::now()), None, "nothing else around the folder matters while it is there");
            desk.send(name, &KEY_B.to_string());
            desk.seat.service_inputs(&mut desk.f.state).unwrap();
            assert_eq!(desk.f.state.held.keys().collect::<Vec<_>>(), [KEY_B]);
            desk.unplug(name);
            std::fs::remove_dir(&input).unwrap();
            desk.seat.service_inputs(&mut desk.f.state).unwrap();
            desk.settle();
        }
        assert!(desk.devices().nodes.poll_fd().is_some());
    }
}

#[test]
fn a_seat_lost_again_while_its_inputs_open_is_no_missing_keyboard() {
    for opened in 0..2 {
        let mut desk = Desk::new(Fixture::new(), true);
        desk.plug("event1", "mouse");
        desk.switch(AWAY_AGAIN + opened);
        desk.serve_broker_until(true);
        desk.asked();
        for _ in 0..200 {
            desk.seat.service_broker(&mut desk.f.state).expect("the session waits for the next enable");
            if desk.open().len() == 2 { break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!desk.f.state.suspended);
        assert_eq!(desk.open(), ["event0", "event1"], "after {opened} devices");
        let asked = desk.asked();
        assert_eq!(asked.iter().filter(|line| *line == "open event1").count(), 2, "{asked:?}");
    }
}

#[test]
fn a_session_without_a_broker_takes_new_devices_too() {
    let mut desk = Desk::new(Fixture::new(), false);
    desk.plug("event1", "mouse");
    desk.settle();
    assert_eq!(desk.open(), ["event0", "event1"]);
    assert!(desk.f.state.has_pointer);
}
