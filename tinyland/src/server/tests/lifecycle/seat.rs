use super::*;
use crate::input::Touchpads;
use crate::seat::Session;
use crate::server::physical::InputRead;
use crate::seat::fake_broker::{seat_opened_body, start_server};
use seatd_protocol::wire::{
    CLIENT_CLOSE_DEVICE, CLIENT_DISABLE_SEAT, CLIENT_OPEN_DEVICE, CLIENT_OPEN_SEAT, SERVER_DEVICE_CLOSED,
    SERVER_DISABLE_SEAT, SERVER_ENABLE_SEAT, SERVER_ERROR, SERVER_SEAT_DISABLED, SERVER_SEAT_OPENED,
};
use std::collections::VecDeque;
use std::time::Duration;

struct FakeDevices {
    count: usize,
    reads: VecDeque<Vec<(InputId, InputRead)>>,
    log: Vec<&'static str>,
    broker_ids: Vec<i32>,
    refused_reopens: usize,
}

impl FakeDevices {
    fn new(count: usize, broker_ids: &[i32]) -> Self {
        Self { count, reads: VecDeque::new(), log: Vec::new(), broker_ids: broker_ids.to_vec(), refused_reopens: 0 }
    }
}

impl SeatDevices for FakeDevices {
    fn read_inputs(&mut self) -> Result<Vec<(InputId, InputRead)>, String> {
        Ok(self.reads.pop_front().unwrap_or_default())
    }

    fn remove_input(&mut self, _id: InputId, _broker: Option<&Session<'_>>) {
        self.count -= 1;
        self.log.push("remove");
    }

    fn input_count(&self) -> usize {
        self.count
    }

    fn release(&mut self, broker: &Session<'_>) -> Result<(), String> {
        self.log.push("release");
        self.count = 0;
        for id in &self.broker_ids {
            broker.close_device(*id, "fake")?;
        }
        Ok(())
    }

    fn reopen(&mut self, _broker: &Session<'_>) -> Result<(), String> {
        self.log.push("reopen");
        if self.refused_reopens > 0 {
            self.refused_reopens -= 1;
            return Err("seatd error: Operation not permitted".into());
        }
        self.count = 1;
        Ok(())
    }

    fn look(&mut self, _now: std::time::Instant) -> Vec<InputId> { Vec::new() }
    fn open_queued(&mut self, _broker: Option<&Session<'_>>) -> bool { false }
    fn has_pointer(&self) -> bool { false }
}

pub(super) fn never() -> bool {
    false
}

fn seat_with<'a>(
    client: std::os::fd::OwnedFd,
    cancel: &'a dyn Fn() -> bool,
    devices: FakeDevices,
) -> Seat<'a, FakeDevices> {
    let session = Session::from_conn(client, cancel, Duration::from_secs(5)).unwrap();
    Seat { broker: Some(session), devices }
}

fn disable_script(
    go: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Receiver<()>,
) -> (std::os::fd::OwnedFd, std::thread::JoinHandle<()>) {
    start_server(move |conn| {
        assert_eq!(conn.read_msg().0, CLIENT_OPEN_SEAT);
        conn.send(SERVER_SEAT_OPENED, &seat_opened_body("seat0"));
        go.recv().unwrap();
        conn.send(SERVER_DISABLE_SEAT, &[]);
        let (opcode, body) = conn.read_msg();
        assert_eq!((opcode, i32::from_ne_bytes(body.try_into().unwrap())), (CLIENT_CLOSE_DEVICE, 1));
        conn.send(SERVER_DEVICE_CLOSED, &[]);
        let (opcode, body) = conn.read_msg();
        assert_eq!((opcode, i32::from_ne_bytes(body.try_into().unwrap())), (CLIENT_CLOSE_DEVICE, 2));
        conn.send(SERVER_DEVICE_CLOSED, &[]);
        assert_eq!(conn.read_msg().0, CLIENT_DISABLE_SEAT);
        conn.send(SERVER_SEAT_DISABLED, &[]);
        conn.send(SERVER_ENABLE_SEAT, &[]);
        release.recv().unwrap();
    })
}

#[test]
fn a_disable_that_arrives_while_the_last_input_reads_enodev_suspends_instead_of_failing() {
    let (go, wait_go) = std::sync::mpsc::channel();
    let (release, wait_release) = std::sync::mpsc::channel();
    let (client, server) = disable_script(wait_go, wait_release);
    let mut f = Fixture::new();
    let cancel = never;
    let mut seat = seat_with(client, &cancel, FakeDevices::new(1, &[1, 2]));

    seat.service_broker(&mut f.state).unwrap();
    assert!(!f.state.suspended);
    go.send(()).unwrap();
    seat.devices.reads.push_back(vec![(InputId(0), InputRead::Gone)]);
    seat.service_inputs(&mut f.state).expect("the compositor stays alive");

    assert!(f.state.suspended);
    assert_eq!(seat.devices.log, ["release"]);
    for _ in 0..100 {
        if !f.state.suspended {
            break;
        }
        seat.service_broker(&mut f.state).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!f.state.suspended, "the seat resumed on enable");
    assert_eq!(seat.devices.log, ["release", "reopen"]);
    release.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn input_collected_in_the_tick_a_disable_arrives_is_discarded() {
    let (mut f, keyboard) = keyboard_world();
    let (go, wait_go) = std::sync::mpsc::channel();
    let (release, wait_release) = std::sync::mpsc::channel();
    let (client, server) = disable_script(wait_go, wait_release);
    let cancel = never;
    let mut seat = seat_with(client, &cancel, FakeDevices::new(2, &[1, 2]));

    go.send(()).unwrap();
    let press = (std::time::SystemTime::now(), InputEvent::Key { code: KEY_A, down: true });
    seat.devices.reads.push_back(vec![
        (InputId(0), InputRead::Gone),
        (InputId(1), InputRead::Events(vec![press])),
    ]);
    seat.service_inputs(&mut f.state).unwrap();

    assert!(f.state.suspended);
    assert!(key_events(&f.events(), &keyboard).is_empty(), "a press from before the suspend is not replayed");
    release.send(()).unwrap();
    server.join().unwrap();
}

/// A broker that switches the seat away twice and gives it back each time; `between` runs before the second time.
fn switched_twice(between: impl FnOnce() + Send + 'static, done: std::sync::mpsc::Receiver<()>) -> (std::os::fd::OwnedFd, std::thread::JoinHandle<()>) {
    start_server(move |conn| {
        assert_eq!(conn.read_msg().0, CLIENT_OPEN_SEAT);
        conn.send(SERVER_SEAT_OPENED, &seat_opened_body("seat0"));
        conn.send(SERVER_DISABLE_SEAT, &[]);
        assert_eq!(conn.read_msg().0, CLIENT_DISABLE_SEAT);
        conn.send(SERVER_SEAT_DISABLED, &[]);
        conn.send(SERVER_ENABLE_SEAT, &[]);
        between();
        conn.send(SERVER_DISABLE_SEAT, &[]);
        assert_eq!(conn.read_msg().0, CLIENT_DISABLE_SEAT);
        conn.send(SERVER_SEAT_DISABLED, &[]);
        conn.send(SERVER_ENABLE_SEAT, &[]);
        done.recv().unwrap();
    })
}

fn serve_until(seat: &mut Seat<'_, FakeDevices>, state: &mut State, log: &[&str]) {
    for _ in 0..200 {
        seat.service_broker(state).expect("the compositor stays alive");
        if seat.devices.log == log && !state.suspended { return; }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("suspended: {}, devices: {:?}", state.suspended, seat.devices.log);
}

#[test]
fn a_resume_refused_because_the_seat_went_away_again_waits_for_the_next_enable() {
    let (done, wait_done) = std::sync::mpsc::channel();
    // The refused reopen comes first, the notice that explains it a little later.
    let (client, server) = switched_twice(|| std::thread::sleep(Duration::from_millis(50)), wait_done);
    let mut f = Fixture::new();
    let cancel = never;
    let mut devices = FakeDevices::new(1, &[]);
    devices.refused_reopens = 1;
    let mut seat = seat_with(client, &cancel, devices);
    serve_until(&mut seat, &mut f.state, &["release", "reopen", "release", "reopen"]);
    done.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn a_seat_enabled_and_disabled_at_once_stays_suspended() {
    let (sent, wait_sent) = std::sync::mpsc::channel();
    let (done, wait_done) = std::sync::mpsc::channel();
    let (client, server) = start_server(move |conn| {
        assert_eq!(conn.read_msg().0, CLIENT_OPEN_SEAT);
        conn.send(SERVER_SEAT_OPENED, &seat_opened_body("seat0"));
        conn.send(SERVER_ENABLE_SEAT, &[]);
        conn.send(SERVER_DISABLE_SEAT, &[]);
        sent.send(()).unwrap();
        assert_eq!(conn.read_msg().0, CLIENT_DISABLE_SEAT);
        conn.send(SERVER_SEAT_DISABLED, &[]);
        wait_done.recv().unwrap();
        conn.send(SERVER_ENABLE_SEAT, &[]);
        wait_done.recv().unwrap();
    });
    let mut f = Fixture::new();
    let cancel = never;
    let mut seat = seat_with(client, &cancel, FakeDevices::new(1, &[]));
    wait_sent.recv().unwrap();
    for _ in 0..5 { seat.service_broker(&mut f.state).unwrap(); }
    assert!(f.state.suspended);
    assert_eq!(seat.devices.log, ["release"]);
    done.send(()).unwrap();
    serve_until(&mut seat, &mut f.state, &["release", "reopen"]);
    done.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn a_resume_refused_while_the_seat_is_ours_is_fatal() {
    let (go, wait_go) = std::sync::mpsc::channel();
    let (release, wait_release) = std::sync::mpsc::channel();
    let (client, server) = disable_script(wait_go, wait_release);
    let mut f = Fixture::new();
    let cancel = never;
    let mut devices = FakeDevices::new(1, &[1, 2]);
    devices.refused_reopens = 1;
    let mut seat = seat_with(client, &cancel, devices);
    go.send(()).unwrap();
    let error = (0..200).find_map(|_| {
        std::thread::sleep(Duration::from_millis(10));
        seat.service_broker(&mut f.state).err()
    });
    assert_eq!(error.as_deref(), Some("seat resume failed: seatd error: Operation not permitted"));
    release.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn a_frame_refused_because_the_seat_went_away_is_shown_after_the_next_enable() {
    let (go, wait_go) = std::sync::mpsc::channel();
    let (release, wait_release) = std::sync::mpsc::channel();
    let (client, server) = disable_script(wait_go, wait_release);
    let mut f = Fixture::new();
    let surface = mapped_frame(&mut f, 1);
    let cancel = never;
    let mut seat = seat_with(client, &cancel, FakeDevices::new(1, &[1, 2]));
    assert_eq!(seat.suspend_if_disabled(&mut f.state), Ok(false), "without a disable a failure stays a failure");

    f.request(&surface, 3, &[2]);
    f.show(&surface, 2, 1, 2);
    f.state.submit_damage();
    go.send(()).unwrap();
    assert_eq!(seat.suspend_if_disabled(&mut f.state), Ok(true));
    assert!(f.state.suspended);
    serve_until(&mut seat, &mut f.state, &["release", "reopen"]);
    assert!(f.state.pending_present);
    assert_eq!(f.state.submit_frame()[0], 2);
    f.state.complete_frame(100);
    assert_eq!(done_times(&f.events(), 2), [100]);
    release.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn a_device_that_went_away_or_fails_since_it_was_listed_is_left_out() {
    let (client, server) = start_server(|conn| {
        assert_eq!(conn.read_msg().0, CLIENT_OPEN_SEAT);
        conn.send(SERVER_SEAT_OPENED, &seat_opened_body("seat0"));
        for _ in 0..3 {
            assert_eq!(conn.read_msg().0, CLIENT_OPEN_DEVICE);
            conn.send(SERVER_ERROR, &rustix::io::Errno::NODEV.raw_os_error().to_ne_bytes());
        }
    });
    let cancel = never;
    let broker = Session::from_conn(client, &cancel, Duration::from_secs(5)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let present = dir.path().join("event1");
    std::fs::write(&present, b"").unwrap();
    let mut devices = Devices::new(std::path::Path::new("/dev/null"), 2, 1, Touchpads::PlainPointers);
    for path in [dir.path().join("event0"), present, dir.path().join("event2")] { devices.try_input(Some(&broker), &path); }
    assert_eq!(devices.input_count(), 0);
    server.join().unwrap();
}

#[test]
fn enodev_without_a_disable_is_a_real_unplug() {
    let (release, wait_release) = std::sync::mpsc::channel();
    let (client, server) = start_server(move |conn| {
        assert_eq!(conn.read_msg().0, CLIENT_OPEN_SEAT);
        conn.send(SERVER_SEAT_OPENED, &seat_opened_body("seat0"));
        wait_release.recv().unwrap();
    });
    let mut f = Fixture::new();
    let cancel = never;
    let mut seat = seat_with(client, &cancel, FakeDevices::new(1, &[1, 2]));

    seat.devices.reads.push_back(vec![(InputId(0), InputRead::Gone)]);
    let error = seat.service_inputs(&mut f.state).unwrap_err();
    assert!(error.contains("no input devices remain"), "unexpected: {error}");
    assert!(!f.state.suspended);
    assert_eq!(seat.devices.log, ["remove"]);
    release.send(()).unwrap();
    server.join().unwrap();
}
