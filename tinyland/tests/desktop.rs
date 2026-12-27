use std::io::{BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tinyland_remote::{CompositorMessage, HostMessage, Size};

const KEY_Q: u16 = 16;
const KEY_ENTER: u16 = 28;
const KEY_F: u16 = 33;
const KEY_L: u16 = 38;
const KEY_SUPER: u16 = 125;
const CONFIG: &str = "bind super+enter spawn sh -c \"echo $$ > $XDG_RUNTIME_DIR/spawned; exec sleep 60\"\nbind super+q exit\n";

/// A remote desktop session with a host that acknowledges every frame.
struct Session {
    dir: Arc<tempfile::TempDir>,
    compositor: Child,
    host: Arc<Mutex<ChildStdin>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    fn start(command: &[&str]) -> Self {
        Self::start_in(Arc::new(tempfile::tempdir().unwrap()), CONFIG, command)
    }

    fn start_in(dir: Arc<tempfile::TempDir>, settings: &str, command: &[&str]) -> Self {
        Self::start_logging(dir, settings, command, Stdio::inherit())
    }

    fn start_logging(dir: Arc<tempfile::TempDir>, settings: &str, command: &[&str], log: Stdio) -> Self {
        let config = dir.path().join("desktop.conf");
        std::fs::write(&config, settings).unwrap();
        // The file that a person has changed, if a test has made one.
        let own = dir.path().join("own.conf");
        let mut compositor = Command::new(env!("CARGO_BIN_EXE_tinyland"))
            .args(["--remote", "--width", "64", "--height", "48", "--socket", "wayland-test", "--desktop"])
            .arg(&config)
            .args(own.exists().then_some(["--desktop".as_ref(), own.as_os_str()]).iter().flatten())
            .arg("--")
            .args(command)
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("XKB_CONFIG_EXTRA_PATH", dir.path().join("xkb"))
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log)
            .spawn().unwrap();
        let size = Size::new(64, 48).unwrap();
        let mut output = compositor.stdout.take().unwrap();
        let ready = tinyland_remote::read_compositor(&mut output, None).unwrap().unwrap();
        assert_eq!(ready, CompositorMessage::Ready { size });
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

    fn press(&self, codes: &[u16]) {
        let mut host = self.host.lock().unwrap();
        for (code, pressed) in codes.iter().map(|code| (*code, true)).chain(codes.iter().rev().map(|code| (*code, false))) {
            tinyland_remote::write_host(&mut *host, &HostMessage::Key { source: 1, code, pressed }).unwrap();
        }
        host.flush().unwrap();
    }

    fn pid(&self, name: &str) -> u32 {
        eventually("the program did not start", || std::fs::read_to_string(self.dir.path().join(name)).ok()?.trim().parse().ok())
    }

    fn running(&mut self) -> bool {
        self.compositor.try_wait().unwrap().is_none()
    }

    fn end(&mut self) -> std::process::ExitStatus {
        eventually("the compositor did not exit", || self.compositor.try_wait().unwrap())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.running() {
            let _ = self.compositor.kill();
            let _ = self.compositor.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn eventually<T>(failure: &str, mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = poll() { return value; }
        assert!(Instant::now() < deadline, "{failure}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exists(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn the_desktop_outlives_its_first_program_and_ends_its_programs_on_exit() {
    let mut session = Session::start(&["sh", "-c", "echo $$ > \"$XDG_RUNTIME_DIR/first\""]);
    let first = session.pid("first");
    eventually("the exited program was not reaped", || (!exists(first)).then_some(()));
    assert!(session.running());
    session.press(&[KEY_SUPER, KEY_ENTER]);
    let spawned = session.pid("spawned");
    assert!(exists(spawned));
    session.press(&[KEY_SUPER, KEY_Q]);
    assert!(session.end().success());
    assert!(!exists(spawned));
}

/// Both ends of a new terminal, the reading one first.
fn terminal() -> (OwnedFd, OwnedFd) {
    use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
    let primary = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&primary).unwrap();
    unlockpt(&primary).unwrap();
    let name = ptsname(&primary, Vec::new()).unwrap();
    let flags = rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOCTTY;
    let secondary = rustix::fs::open(name, flags, rustix::fs::Mode::empty()).unwrap();
    (primary, secondary)
}

#[test]
fn a_log_that_cannot_be_written_does_not_end_or_freeze_the_session() {
    for case in ["full", "closed", "stuck", "terminal"] {
        let (reader, log) = UnixStream::pair().unwrap();
        let (_unread, terminal) = terminal();
        let stderr: OwnedFd = match case {
            "full" => std::fs::File::options().write(true).open("/dev/full").unwrap().into(),
            "terminal" => terminal,
            _ => log.try_clone().unwrap().into(),
        };
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let settings = format!("{CONFIG}bind super+f close\n");
        let mut session = Session::start_logging(dir, &settings, &["sleep", "60"], stderr.into());
        if case == "closed" {
            drop(reader);
        } else if case == "stuck" {
            log.set_nonblocking(true).unwrap();
            while (&log).write(&[b'x'; 4096]).is_ok() {}
            log.set_nonblocking(false).unwrap();
        } else if case == "terminal" {
            // Each time there is no window to close, which is logged. So many lines fill a terminal, and the presses fit into
            // the pipe to a session that has stopped reading.
            for _ in 0..900 { session.press(&[KEY_SUPER, KEY_F]); }
        }
        // Starting a program writes a line.
        session.press(&[KEY_SUPER, KEY_ENTER]);
        session.pid("spawned");
        let mut caller = UnixStream::connect(session.dir.path().join("tinyland-wayland-test.sock")).unwrap();
        caller.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        caller.write_all(b"{\"request\":\"state\"}\n").unwrap();
        let answer = BufReader::new(caller).lines().next().and_then(Result::ok);
        assert!(answer.is_some_and(|line| line.starts_with("{\"ok\":true")), "{case}: the session answers");
        assert!(session.running(), "{case}");
    }
}

/// Asks the compositor for an answer as a program with a window would, and says whether it came.
fn answers_a_client(dir: &std::path::Path) -> bool {
    let mut client = UnixStream::connect(dir.join("wayland-test")).unwrap();
    client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    // wl_display.sync under number 2, and its wl_callback.done.
    let request: Vec<u8> = [1u32, 12 << 16, 2].iter().flat_map(|word| word.to_ne_bytes()).collect();
    client.write_all(&request).unwrap();
    let mut answer = [0; 4];
    std::io::Read::read_exact(&mut client, &mut answer).is_ok() && u32::from_ne_bytes(answer) == 2
}

#[test]
fn a_full_disk_takes_the_log_and_the_lock_marker_but_not_the_session() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let marker = dir.path().join("tinyland-wayland-test.locked");
    // Nobody can write this file either, not even root.
    std::fs::create_dir(&marker).unwrap();
    let settings = "bind super+l lock\nbind super+f close\nbind super+q exit\nunlock-check /bin/sh -c \"test $(cat) = q\"\n";
    std::fs::write(dir.path().join("own.conf"), "gap many\n").unwrap();
    let full = std::fs::File::options().write(true).open("/dev/full").unwrap();
    let mut session = Session::start_logging(Arc::clone(&dir), settings, &["sleep", "60"], full.into());
    let state = || {
        let mut caller = UnixStream::connect(dir.path().join("tinyland-wayland-test.sock")).unwrap();
        caller.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        caller.write_all(b"{\"request\":\"state\"}\n").unwrap();
        BufReader::new(caller).lines().next().unwrap().unwrap()
    };
    let locked = |locked: bool| eventually("the lock did not change", || state().ends_with(&format!("\"locked\":{locked}}}}}")).then_some(()));
    // Each of these has something to say.
    session.press(&[KEY_SUPER, KEY_F]);
    assert!(answers_a_client(dir.path()));
    session.press(&[KEY_SUPER, KEY_L]);
    locked(true);
    eventually("the marker's failure is not told", || state().contains("\"lock_error\":\"lock marker").then_some(()));
    assert!(answers_a_client(dir.path()));
    session.press(&[KEY_F]);
    session.press(&[KEY_ENTER]);
    std::thread::sleep(Duration::from_millis(1500));
    locked(true);
    session.press(&[KEY_Q]);
    session.press(&[KEY_ENTER]);
    locked(false);
    assert!(answers_a_client(dir.path()));
    session.press(&[KEY_SUPER, KEY_Q]);
    assert!(session.end().success());
}

#[test]
fn a_bad_configuration_is_reported_before_anything_starts() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("desktop.conf");
    std::fs::write(&config, "gap 4\nbind super+q dance\n").unwrap();
    let modes = [&["--remote"][..], &["--drm-device", "/nonexistent/card"]];
    // A build without the machine's devices has only the first.
    for mode in &modes[..if cfg!(feature = "physical") { 2 } else { 1 }] {
        let output = Command::new(env!("CARGO_BIN_EXE_tinyland")).args(*mode).arg("--desktop").arg(&config)
            .env_remove("XDG_RUNTIME_DIR").output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let expected = format!("{}:2: unknown action 'dance'", config.display());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(&expected), "{error}");
        let missing = Command::new(env!("CARGO_BIN_EXE_tinyland")).args(*mode).args(["--desktop", "/nonexistent/desktop.conf"]).output().unwrap();
        assert_eq!(missing.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&missing.stderr).contains("/nonexistent/desktop.conf"));
    }
}

#[test]
fn a_wrong_line_in_a_later_file_does_not_keep_the_session_from_starting() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let own = dir.path().join("own.conf");
    std::fs::write(&own, "gap 4\nborder many\nlock-atstart yes\n").unwrap();
    let check = "unlock-check /bin/sh -c \"test $(cat)\"\n";
    let log = tempfile::NamedTempFile::new().unwrap();
    let session = Session::start_logging(Arc::clone(&dir), check, &["sh", "-c", "echo $$ > \"$XDG_RUNTIME_DIR/first\"; exec sleep 60"], log.reopen().unwrap().into());
    session.pid("first");
    let state = || {
        let mut caller = UnixStream::connect(dir.path().join("tinyland-wayland-test.sock")).unwrap();
        caller.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        caller.write_all(b"{\"request\":\"state\"}\n").unwrap();
        BufReader::new(caller).lines().next().unwrap().unwrap()
    };
    eventually("a wrong line about the lock locks", || state().ends_with(",\"locked\":true}}").then_some(()));
    let problems = [format!("{}:2: expected a number from 0 to 64, not 'many'", own.display()), format!("{}:3: unknown setting 'lock-atstart'", own.display())];
    assert!(state().contains(&format!("\"config_errors\":[\"{}\",\"{}\"]", problems[0], problems[1])), "{}", state());
    let text = std::fs::read_to_string(log.path()).unwrap();
    for line in problems.iter().map(String::as_str).chain(["what was skipped may be about locking, so the session starts locked"]) {
        assert!(text.contains(&format!("desktop configuration: {line}\n")), "{text}");
    }
    session.press(&[KEY_Q, KEY_ENTER]);
    eventually("the session did not unlock", || state().ends_with(",\"locked\":false}}").then_some(()));
}

#[test]
fn a_wrong_keyboard_file_leaves_a_session_in_which_one_can_type() {
    for (path, text) in [("rules/evdev", "! model = keycodes\n * = nothing\n"), ("symbols/us", "default xkb_symbols \"basic\" { };\n")] {
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let file = dir.path().join("xkb").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
        let check = "unlock-check /bin/sh -c \"test \\$(cat) = q\"\nlock-at-start yes\n".replace('\\', "");
        let log = tempfile::NamedTempFile::new().unwrap();
        let session = Session::start_logging(Arc::clone(&dir), &check, &["sleep", "60"], log.reopen().unwrap().into());
        let read = || std::fs::read_to_string(log.path()).unwrap();
        eventually("the session is not locked", || read().contains("TINYLAND_LOCKED").then_some(()));
        assert!(read().contains("TINYLAND_KEYMAP_FAILED") && read().contains("keymap source: embedded us keymap"), "{path}: {}", read());
        session.press(&[KEY_Q, KEY_ENTER]);
        eventually("the password can't be typed", || read().contains("TINYLAND_UNLOCKED").then_some(()));
    }
}

#[test]
fn a_program_controls_the_desktop_through_the_socket_it_was_given() {
    let mut session = Session::start(&["sh", "-c", "echo $TINYLAND_CONTROL > \"$XDG_RUNTIME_DIR/path\"; echo $$ > \"$XDG_RUNTIME_DIR/first\"; exec sleep 60"]);
    let first = session.pid("first");
    let path = std::fs::read_to_string(session.dir.path().join("path")).unwrap();
    let path = std::path::Path::new(path.trim());
    assert_eq!(path.parent(), Some(session.dir.path()));
    assert_eq!(std::fs::metadata(path).unwrap().mode() & 0o777, 0o600);
    let subscriber = UnixStream::connect(path).unwrap();
    subscriber.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    (&subscriber).write_all(b"{\"request\":\"subscribe\"}\n").unwrap();
    let mut events = BufReader::new(&subscriber).lines();
    assert!(events.next().unwrap().unwrap().starts_with("{\"ok\":true,\"state\":{\"workspace\":1,"));
    let mut caller = UnixStream::connect(path).unwrap();
    caller.write_all(b"{\"request\":\"run\",\"action\":[\"workspace\",\"3\"]}\n").unwrap();
    assert!(events.next().unwrap().unwrap().starts_with("{\"event\":\"state\",\"state\":{\"workspace\":3,"));
    caller.write_all(b"{\"request\":\"run\",\"action\":[\"exit\"]}\n").unwrap();
    assert!(session.end().success());
    assert!(!path.exists() && !exists(first));
}

#[test]
fn a_compositor_that_died_while_locked_comes_back_locked() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let start = || Session::start_in(Arc::clone(&dir), "unlock-check /bin/sh -c \"test $(cat)\"\n", &["sleep", "60"]);
    let ask = |line: &str| {
        let mut caller = UnixStream::connect(dir.path().join("tinyland-wayland-test.sock")).unwrap();
        caller.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        caller.write_all(format!("{line}\n").as_bytes()).unwrap();
        BufReader::new(caller).lines().next().unwrap().unwrap()
    };
    let locked = || ask("{\"request\":\"state\"}").ends_with(",\"locked\":true}}");
    let mut session = start();
    assert!(!locked());
    assert_eq!(ask("{\"request\":\"run\",\"action\":[\"lock\"]}"), "{\"ok\":true}");
    assert!(locked());
    session.compositor.kill().unwrap();
    session.end();
    drop(session);

    let session = start();
    eventually("the session is not locked again", || locked().then_some(()));
    session.press(&[KEY_Q, KEY_ENTER]);
    eventually("the session did not unlock", || (!locked()).then_some(()));
    drop(session);
    let session = start();
    assert!(!locked(), "an unlocked session comes back unlocked");
    drop(session);

    let check = "unlock-check /bin/sh -c \"test $(cat)\"\nlock-at-start yes\n";
    let session = Session::start_in(Arc::clone(&dir), check, &["sleep", "60"]);
    eventually("a session can start locked", || locked().then_some(()));
    drop(session);
    let marker = dir.path().join("tinyland-wayland-test.locked");
    assert!(marker.exists());
    let _session = Session::start_in(Arc::clone(&dir), "unlock-check /bin/true\nlock-at-start yes\n", &["sleep", "60"]);
    eventually("without a password the session does not stay locked", || (!marker.exists()).then_some(()));
    assert!(!locked());
}

/// How often a process has gone to sleep.
fn sleeps(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    status.lines().find_map(|line| line.strip_prefix("voluntary_ctxt_switches:")).unwrap().trim().parse().unwrap()
}

#[test]
fn an_idle_session_sleeps_and_still_sees_its_programs_end_and_the_signal_to_end_itself() {
    let mut session = Session::start(&["sleep", "60"]);
    let compositor = session.compositor.id();
    let settle = || std::thread::sleep(Duration::from_millis(1500));
    session.press(&[KEY_SUPER, KEY_ENTER]);
    let spawned = session.pid("spawned");
    assert!(answers_a_client(session.dir.path()));
    settle();
    let before = sleeps(compositor);
    std::thread::sleep(Duration::from_secs(3));
    let woken = sleeps(compositor) - before;
    assert!(woken <= 1, "woken {woken} times in 3 seconds without anything to do");

    let soon = |what: &str, happened: &mut dyn FnMut() -> bool| {
        let start = Instant::now();
        while !happened() {
            assert!(start.elapsed() < Duration::from_secs(3), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let kill = |pid: u32, signal: &str| assert!(Command::new("kill").args([signal, &pid.to_string()]).status().unwrap().success());
    kill(spawned, "-KILL");
    soon("a program that ended is not reaped", &mut || !exists(spawned));
    settle();
    assert!(answers_a_client(session.dir.path()));
    settle();
    kill(compositor, "-TERM");
    soon("the signal did not end the session", &mut || !session.running());
}

#[test]
fn an_idle_session_locks_at_its_time() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let session = Session::start_in(Arc::clone(&dir), "unlock-check /bin/sh -c \"test $(cat)\"\nlock-after 3\n", &["sleep", "60"]);
    let marker = dir.path().join("tinyland-wayland-test.locked");
    std::thread::sleep(Duration::from_secs(1));
    session.press(&[KEY_Q]);
    let typed = Instant::now();
    eventually("the session did not lock", || marker.exists().then_some(()));
    let after = typed.elapsed();
    assert!(after > Duration::from_millis(2800) && after < Duration::from_secs(5), "{after:?}");
}
