//! The launcher as a real client of a Tinyland desktop session, whose binary `cargo test --workspace` builds beside it.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tinyland_remote::{Button, CompositorMessage, HostMessage, Size};

const ESCAPE: u16 = 1;
const ENTER: u16 = 28;
const SUPER: u16 = 125;
const D: u16 = 32;
const L: u16 = 38;
const A: u16 = 30;
const K: u16 = 37;
const M: u16 = 50;
const R: u16 = 19;
const DOWN: u16 = 108;
const WINDOW: &str = "\"app_id\":\"tinyland-launcher\"";

struct Session {
    dir: tempfile::TempDir,
    compositor: Child,
    host: Arc<Mutex<ChildStdin>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

fn tinyland() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_tinyland-launcher")).with_file_name("tinyland");
    assert!(path.exists(), "{} is missing: run cargo build -p tinyland, or the tests of the whole workspace", path.display());
    path
}

impl Session {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let entries = at("entries");
        std::fs::create_dir(&entries).unwrap();
        let entry = |file: &str, name: &str, exec: &str| std::fs::write(entries.join(file), format!("[Desktop Entry]\nName={name}\nExec={exec}\n")).unwrap();
        entry("mark.desktop", "Mark", &format!("sh -c \"echo mark >> {}\"", at("started").display()));
        entry("marker.desktop", "Marker", &format!("sh -c \"echo marker >> {}\"", at("started").display()));
        entry("missing.desktop", "Not there", "/nonexistent/program");
        entry("broken.desktop", "Broken", "\"unterminated");
        let font = std::env::var("TINYLAND_TEST_FONT").expect("TINYLAND_TEST_FONT names DejaVuSans.ttf");
        std::fs::write(at("desktop.conf"), format!(
            "launcher tinyland-launcher\nbind super+d spawn \"{}\" --font \"{font}\" --entries \"{}\"\nbind super+l lock\nunlock-check /bin/sh -c \"exit 1\"\n",
            env!("CARGO_BIN_EXE_tinyland-launcher"), entries.display(),
        )).unwrap();
        let mut compositor = Command::new(tinyland())
            .args(["--remote", "--width", "800", "--height", "600", "--socket", "wayland-test", "--desktop"])
            .arg(at("desktop.conf"))
            .env("XDG_RUNTIME_DIR", dir.path()).env("HOME", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(std::fs::File::create(at("log")).unwrap())
            .spawn().unwrap();
        let size = Size::new(800, 600).unwrap();
        let mut output = compositor.stdout.take().unwrap();
        assert_eq!(tinyland_remote::read_compositor(&mut output, None).unwrap().unwrap(), CompositorMessage::Ready { size });
        let host = Arc::new(Mutex::new(compositor.stdin.take().unwrap()));
        let acknowledge = Arc::clone(&host);
        let reader = std::thread::spawn(move || {
            while let Ok(Some(message)) = tinyland_remote::read_compositor(&mut output, Some(size)) {
                if let CompositorMessage::Frame { serial, .. } | CompositorMessage::Damage { serial, .. } = message {
                    if tinyland_remote::write_host(&mut *acknowledge.lock().unwrap(), &HostMessage::Presented { serial }).is_err() { return; }
                }
            }
        });
        Session { dir, compositor, host, reader: Some(reader) }
    }

    fn send(&self, message: HostMessage) {
        let mut host = self.host.lock().unwrap();
        tinyland_remote::write_host(&mut *host, &message).unwrap();
        host.flush().unwrap();
    }

    fn press(&self, codes: &[u16]) {
        for (code, pressed) in codes.iter().map(|code| (*code, true)).chain(codes.iter().rev().map(|code| (*code, false))) {
            self.send(HostMessage::Key { source: 1, code, pressed });
        }
    }

    fn state(&self) -> String {
        let mut stream = UnixStream::connect(self.dir.path().join("tinyland-wayland-test.sock")).unwrap();
        stream.write_all(b"{\"request\":\"state\"}\n").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    }

    fn windows(&self, count: usize) -> String {
        self.eventually(&format!("there are not {count} launchers"), || Some(self.state()).filter(|state| state.matches(WINDOW).count() == count))
    }

    fn open(&self) -> String {
        self.press(&[SUPER, D]);
        self.windows(1)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap()
    }

    fn started(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("started")).unwrap_or_default()
    }

    fn eventually<T>(&self, failure: &str, mut poll: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(value) = poll() { return value; }
            assert!(Instant::now() < deadline, "{failure}\n{}", self.log());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.compositor.kill();
        let _ = self.compositor.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[test]
fn typing_and_enter_start_a_program_in_the_session() {
    let session = Session::start();
    let state = session.open();
    assert!(state.contains("\"focused\":true,\"visible\":true,\"floating\":true"), "{state}");
    assert!(state.contains("\"x\":140,\"y\":136,\"width\":520,\"height\":328"), "{state}");
    assert!(session.log().contains("broken.desktop\": Exec has an unterminated quote"), "{}", session.log());
    for key in [M, A, R, K, DOWN, ENTER] {
        session.press(&[key]);
    }
    session.eventually("the program did not start", || (session.started() == "marker\n").then_some(()));
    session.windows(0);
    let log = session.log();
    assert!(log.contains("program=\"sh\""), "the session started it and ends it: {log}");
}

#[test]
fn a_click_starts_the_program_under_the_pointer() {
    let session = Session::start();
    session.open();
    session.send(HostMessage::Pointer { source: 1, x: 200, y: 136 + 48 + 10 });
    for pressed in [true, false] {
        session.send(HostMessage::Button { source: 1, button: Button::Left, pressed });
    }
    session.eventually("the program did not start", || (session.started() == "mark\n").then_some(()));
    session.windows(0);
}

#[test]
fn escape_a_lost_focus_and_a_lock_close_it_without_starting_anything() {
    let session = Session::start();
    session.open();
    session.press(&[ESCAPE]);
    session.windows(0);

    let first = session.open();
    session.press(&[SUPER, D]);
    session.eventually("the second did not replace the first", || Some(session.state()).filter(|state| *state != first && state.matches(WINDOW).count() == 1));

    session.press(&[SUPER, L]);
    session.windows(0);
    session.press(&[SUPER, D]);
    std::thread::sleep(Duration::from_millis(300));
    let state = session.windows(0);
    assert!(state.contains("\"locked\":true"), "{state}");
    assert_eq!(session.started(), "");
}

#[test]
fn a_program_that_cannot_start_leaves_the_launcher_open() {
    let session = Session::start();
    session.open();
    session.press(&[DOWN]);
    session.press(&[DOWN]);
    session.press(&[ENTER]);
    session.eventually("the failure is not reported", || session.log().contains("tinyland-launcher: start \"Not there\"").then_some(()));
    session.windows(1);
    session.press(&[ESCAPE]);
    session.windows(0);
}
