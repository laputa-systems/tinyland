//! The launcher and the bar as real clients of a Tinyland desktop session, whose binary `cargo test --workspace` builds beside it.
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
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
const TWO: u16 = 3;
const R: u16 = 19;
const U: u16 = 22;
const X: u16 = 45;
const V: u16 = 47;
const DOWN: u16 = 108;
const WINDOW: &str = "\"app_id\":\"tinyland-launcher\"";
const WIDTH: usize = 800;
const BAR_HEIGHT: usize = 28;
const BAR_BACKGROUND: [u8; 3] = [0x20, 0x1c, 0x1a];
const BAR_SELECTED: [u8; 3] = [0x52, 0x42, 0x3b];
const BAR_ACCENT: [u8; 3] = [0xc1, 0xa1, 0x81];

struct Session {
    dir: tempfile::TempDir,
    compositor: Child,
    host: Arc<Mutex<ChildStdin>>,
    reader: Option<std::thread::JoinHandle<()>>,
    output: Arc<Mutex<Vec<u8>>>,
}

fn tinyland() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_tinyland-launcher")).with_file_name("tinyland");
    assert!(path.exists(), "{} is missing: run cargo build -p tinyland, or the tests of the whole workspace", path.display());
    path
}

impl Session {
    fn start() -> Self {
        Self::start_with(|_, _| String::new())
    }

    /// Adds settings, which are given the session's directory and the font.
    fn start_with(settings: impl FnOnce(&Path, &str) -> String) -> Self {
        Self::start_logging(None, settings)
    }

    /// Sends the log of the session elsewhere than to the file that `log` reads.
    fn fixture(settings: impl FnOnce(&Path, &str) -> String) -> tempfile::TempDir {
        let dir = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let entries = at("entries");
        std::fs::create_dir(&entries).unwrap();
        let entry = |file: &str, name: &str, exec: &str| std::fs::write(entries.join(file), format!("[Desktop Entry]\nName={name}\nExec={exec}\n")).unwrap();
        entry("mark.desktop", "Mark", &format!("sh -c \"echo mark >> {}\"", at("started").display()));
        entry("marker.desktop", "Marker", &format!("sh -c \"echo marker >> {}\"", at("started").display()));
        entry("missing.desktop", "Not there", "/nonexistent/program");
        (0..8).for_each(|number| entry(&format!("other{number}.desktop"), &format!("Other {number}"), "/nonexistent/program"));
        entry("wheel.desktop", "Wheel", &format!("sh -c \"echo wheel >> {}\"", at("started").display()));
        entry("broken.desktop", "Broken", "\"unterminated");
        let font = std::env::var("TINYLAND_TEST_FONT").expect("TINYLAND_TEST_FONT names DejaVuSans.ttf");
        std::fs::write(at("desktop.conf"), format!(
            "{}launcher tinyland-launcher\nbind super+2 workspace 2\nbind super+d spawn \"{}\" --font \"{font}\" --entries \"{}\"\nbind super+l lock\nunlock-check /bin/sh -c \"exit 1\"\n",
            settings(dir.path(), &font), env!("CARGO_BIN_EXE_tinyland-launcher"), entries.display(),
        )).unwrap();
        dir
    }

    fn start_logging(log: Option<File>, settings: impl FnOnce(&Path, &str) -> String) -> Self {
        let dir = Self::fixture(settings);
        let at = |name: &str| dir.path().join(name);
        let own_log = File::create(at("log")).unwrap();
        let mut compositor = Command::new(tinyland())
            .args(["--remote", "--width", "800", "--height", "600", "--socket", "wayland-test", "--desktop"])
            .arg(at("desktop.conf"))
            .env("XDG_RUNTIME_DIR", dir.path()).env("HOME", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log.unwrap_or(own_log))
            .spawn().unwrap();
        let size = Size::new(800, 600).unwrap();
        let mut stream = compositor.stdout.take().unwrap();
        assert_eq!(tinyland_remote::read_compositor(&mut stream, None).unwrap().unwrap(), CompositorMessage::Ready { size });
        let host = Arc::new(Mutex::new(compositor.stdin.take().unwrap()));
        let acknowledge = Arc::clone(&host);
        let output = Arc::new(Mutex::new(vec![0; WIDTH * 600 * 4]));
        let shown = Arc::clone(&output);
        let reader = std::thread::spawn(move || {
            while let Ok(Some(message)) = tinyland_remote::read_compositor(&mut stream, Some(size)) {
                let serial = match message {
                    CompositorMessage::Frame { serial, pixels } => {
                        *shown.lock().unwrap() = pixels;
                        serial
                    }
                    CompositorMessage::Damage { serial, rects } => {
                        let mut shown = shown.lock().unwrap();
                        for (rect, pixels) in rects {
                            for (row, line) in pixels.chunks_exact(rect.width as usize * 4).enumerate() {
                                shown[((rect.y as usize + row) * WIDTH + rect.x as usize) * 4..][..line.len()].copy_from_slice(line);
                            }
                        }
                        serial
                    }
                    _ => continue,
                };
                if tinyland_remote::write_host(&mut *acknowledge.lock().unwrap(), &HostMessage::Presented { serial }).is_err() { return; }
            }
        });
        Session { dir, compositor, host, reader: Some(reader), output }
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
        self.request("{\"request\":\"state\"}")
    }

    fn request(&self, request: &str) -> String {
        let mut stream = UnixStream::connect(self.dir.path().join("tinyland-wayland-test.sock")).unwrap();
        stream.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    }

    /// The rows at the top of the output that the bar has.
    fn bar(&self) -> Vec<[u8; 3]> {
        let output = self.output.lock().unwrap();
        output.chunks_exact(4).take(WIDTH * BAR_HEIGHT).map(|pixel| [pixel[0], pixel[1], pixel[2]]).collect()
    }

    /// Waits until the left half of the bar, which has no clock, has changed and returns the bar with the columns that did.
    fn bar_after(&self, before: &[[u8; 3]]) -> (Vec<[u8; 3]>, Vec<usize>) {
        self.eventually("the bar does not change", || {
            let now = self.bar();
            let mut columns: Vec<usize> = (0..now.len()).filter(|at| now[*at] != before[*at]).map(|at| at % WIDTH).filter(|column| *column < WIDTH / 2).collect();
            columns.sort_unstable();
            columns.dedup();
            (!columns.is_empty()).then_some((now, columns))
        })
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
#[ignore = "run by the remote-only CI job with the pinned XSH"]
fn xsh_owns_the_launcher_session() {
    let dir = Session::fixture(|_, _| "bind super+q exit\n".into());
    let status = Command::new(std::env::var_os("TINYLAND_TEST_XSH").unwrap())
        .env("XDG_RUNTIME_DIR", dir.path()).env("HOME", dir.path())
        .args(["tests/launcher.xsh", "--"]).arg(tinyland()).arg(dir.path())
        .status().unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(dir.path().join("started")).unwrap(), "wheel\n");
    assert!(!dir.path().join("tinyland-wayland-test.sock").exists());
    assert!(!dir.path().join("wayland-test").exists());
}

#[test]
#[ignore = "requires a remote-only tinyland and the pinned TINYLAND_TEST_XSH"]
fn xsh_filters_and_clicks_a_real_wayland_launcher() {
    let xsh = std::env::var_os("TINYLAND_TEST_XSH").expect("set TINYLAND_TEST_XSH to the XSH executable");
    let mut session = Session::start();
    assert_eq!(session.dir.path().metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let input = |step: &str| {
        let emitted = Command::new(&xsh)
            .env_clear()
            .args(["tests/remote-input.xsh", "--", step])
            .output().unwrap();
        assert!(emitted.status.success(), "{step}: {}", String::from_utf8_lossy(&emitted.stderr));
        let mut messages = emitted.stdout.as_slice();
        while let Some(message) = tinyland_remote::read_host(&mut messages).unwrap() {
            match message {
                HostMessage::Key { source: 1, .. } | HostMessage::Pointer { source: 1, .. }
                | HostMessage::Button { source: 1, .. } => session.send(message),
                _ => panic!("unexpected launcher input: {message:?}"),
            }
        }
    };
    let state = session.open();
    assert!(state.contains("\"focused\":true,\"visible\":true"), "{state}");
    let rows = |second_empty: bool| {
        let output = session.output.lock().unwrap();
        let pixel = |x, y| {
            let start = (y * WIDTH + x) * 4;
            &output[start..start + 3]
        };
        let (left, top, height) = (140, 136 + 48, 34);
        let selected = pixel(left + 500, top + height / 2) == BAR_SELECTED;
        let empty = (top + height..top + 2 * height)
            .all(|y| (left + 18..left + 150).all(|x| pixel(x, y) == BAR_BACKGROUND));
        (selected && empty == second_empty).then_some(())
    };
    session.eventually("the populated launcher was not shown", || rows(false));
    input("type-wheel");
    session.eventually("the filter did not remove the second row", || rows(true));
    assert_eq!(session.started(), "");
    input("click-first");
    session.eventually("the filtered program did not run", || (session.started() == "wheel\n").then_some(()));
    session.windows(0);

    let control = session.dir.path().join("tinyland-wayland-test.sock");
    UnixStream::connect(&control).unwrap().write_all(b"{\"request\":\"run\",\"action\":[\"exit\"]}\n").unwrap();
    session.eventually("desktop failed to stop", || session.reader.as_ref().unwrap().is_finished().then_some(()));
    session.reader.take().unwrap().join().unwrap();
    assert!(session.compositor.wait().unwrap().success());
    assert!(!control.exists() && !session.dir.path().join("wayland-test").exists());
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
fn a_wheel_reaches_the_entries_that_do_not_fit() {
    let session = Session::start();
    session.open();
    session.send(HostMessage::Pointer { source: 1, x: 200, y: 136 + 48 + 7 * 34 + 10 });
    for _ in 0..2 {
        session.send(HostMessage::Wheel { source: 1, horizontal: 0, vertical: -1 });
    }
    for pressed in [true, false] {
        session.send(HostMessage::Button { source: 1, button: Button::Left, pressed });
    }
    session.eventually("the program did not start", || (session.started() == "wheel\n").then_some(()));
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

#[test]
fn a_log_that_takes_nothing_does_not_stop_the_launcher() {
    let (_unread, pipe) = rustix::pipe::pipe().unwrap();
    let mut pipe = File::from(pipe);
    pipe.write_all(&vec![b'x'; rustix::pipe::fcntl_getpipe_size(&pipe).unwrap()]).unwrap();
    for log in [File::options().write(true).open("/dev/full").unwrap(), pipe] {
        // It has something to say about an entry before it opens, and about a program that can't start.
        let session = Session::start_logging(Some(log), |_, _| String::new());
        session.open();
        for key in [DOWN, DOWN, ENTER, M, A, R, K, ENTER] {
            session.press(&[key]);
        }
        session.eventually("the program did not start", || (session.started() == "mark\n").then_some(()));
        session.windows(0);
    }
}

#[test]
fn the_bar_follows_the_session_and_gives_its_place_back_when_it_is_killed() {
    let session = Session::start_with(|dir, font| format!(
        "bar tinyland-bar top {BAR_HEIGHT} /bin/sh -c \"echo $$ > {}; exec {} --font {font}\"\n", dir.join("bar").display(), env!("CARGO_BIN_EXE_tinyland-bar"),
    ));
    let first = session.eventually("the bar does not appear", || Some(session.bar()).filter(|bar| bar[0] == BAR_SELECTED && bar[WIDTH / 2] == BAR_BACKGROUND));
    assert!(first[WIDTH - 100..].iter().any(|pixel| ![BAR_BACKGROUND, BAR_SELECTED].contains(pixel)), "the time is drawn");
    assert!(!session.state().contains("tinyland-bar"), "the bar is no window");

    let state = session.open();
    assert!(state.contains("\"x\":140,\"y\":150,\"width\":520,\"height\":328"), "{state}");
    let (titled, columns) = session.bar_after(&first);
    assert!(columns[0] > 20, "the title is drawn after the workspaces: {columns:?}");
    session.press(&[ESCAPE]);
    session.windows(0);
    let (untitled, _) = session.bar_after(&titled);
    session.press(&[SUPER, TWO]);
    let (_, columns) = session.bar_after(&untitled);
    assert!(columns[columns.len() - 1] < 40, "another workspace is marked: {columns:?}");

    let (notified, columns) = {
        let before = session.bar();
        assert!(session.request("{\"request\":\"notify\",\"text\":\"sdb can be unplugged\"}").starts_with("{\"ok\":true"));
        session.bar_after(&before)
    };
    assert!(columns[0] > 20 && notified.contains(&BAR_ACCENT), "it is drawn after the workspaces: {columns:?}");
    session.eventually("the notification stays", || (!session.bar().contains(&BAR_ACCENT)).then_some(()));

    let bar = std::fs::read_to_string(session.dir.path().join("bar")).unwrap();
    assert!(Command::new("kill").args(["-KILL", bar.trim()]).status().unwrap().success());
    session.eventually("the bar stays", || session.bar().iter().all(|pixel| *pixel == [0; 3]).then_some(()));
    let state = session.open();
    assert!(state.contains("\"x\":140,\"y\":136,\"width\":520,\"height\":328"), "{state}");
}

impl Session {
    fn view(&self, dir: &Path, options: &[&str]) -> Child {
        self.view_with_player(dir, options, Path::new(""))
    }

    fn view_with_player(&self, dir: &Path, options: &[&str], player: &Path) -> Child {
        let child = Command::new(env!("CARGO_BIN_EXE_view"))
            .env("TINYLAND_PLAYER_PREVIEWS", player)
            .env("TINYLAND_MEDIA_ROOT", self.dir.path().join("media"))
            .env("TINYLAND_CONTROL", self.dir.path().join("tinyland-wayland-test.sock"))
            .env("XDG_RUNTIME_DIR", self.dir.path()).env("WAYLAND_DISPLAY", "wayland-test")
            .arg("--font").arg(std::env::var_os("TINYLAND_TEST_FONT").unwrap())
            .args(options).arg(dir).stdout(Stdio::piped()).spawn().unwrap();
        self.eventually("view did not map", || self.state().contains("\"app_id\":\"view\"").then_some(()));
        child
    }

    fn finish_picker(&self, mut child: Child) -> Vec<u8> {
        self.eventually("picker did not return", || child.try_wait().unwrap());
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{:?}", output.status);
        output.stdout
    }
}

#[test]
fn interrupting_the_picker_closes_the_window_without_selecting_a_file() {
    use std::os::unix::process::ExitStatusExt;
    use rustix::process::{kill_process, Pid, Signal};
    let session = Session::start();
    for signal in [Signal::INT, Signal::TERM] {
        let mut child = session.view(session.dir.path(), &["--pick"]);
        kill_process(Pid::from_child(&child), signal).unwrap();
        let status = session.eventually("interrupted picker", || child.try_wait().unwrap());
        assert_eq!(status.signal(), Some(signal.as_raw()));
        assert!(child.wait_with_output().unwrap().stdout.is_empty());
        session.eventually("picker stayed mapped", || (!session.state().contains("\"app_id\":\"view\"")).then_some(()));
    }
}

#[test]
fn picker_preserves_paths_and_only_returns_confirmed_choices() {
    use std::os::unix::ffi::OsStrExt;
    let session = Session::start();
    let dir = session.dir.path().join("folder");
    std::fs::create_dir(&dir).unwrap();
    let first = dir.join(std::ffi::OsStr::from_bytes(b"a\n\xff"));
    let second = dir.join("b");
    std::fs::write(&first, []).unwrap();
    std::fs::write(&second, []).unwrap();
    let pick = |flags: &[&str], keys: &[u16]| {
        let child = session.view(&dir, flags);
        for key in keys { session.press(&[*key]); }
        let output = session.finish_picker(child);
        session.eventually("picker stayed mapped", || (!session.state().contains("\"app_id\":\"view\"")).then_some(()));
        output
    };
    let result = |path: &Path| [path.as_os_str().as_bytes(), &[0]].concat();
    assert!(pick(&["--pick"], &[ESCAPE]).is_empty());
    assert_eq!(pick(&["--pick"], &[ENTER]), result(&first));
    assert_eq!(pick(&["--chooser-v1", "--pick"], &[ENTER]), result(&first));
    assert!(pick(&["--chooser-v1", "--save"], &[ESCAPE]).is_empty());
    assert_eq!(pick(&["--multiple"], &[57, 106, 57, ENTER]), [result(&first), result(&second)].concat());
    assert_eq!(pick(&["--directory"], &[57]), result(&dir));
    assert_eq!(pick(&["--save"], &[48, ENTER, A, ENTER]), result(&dir.join("ba")));
    assert!(!dir.join("ba").exists());
}

#[test]
fn renaming_and_undo_in_a_live_folder_never_replace_an_existing_file() {
    let session = Session::start();
    let dir = session.dir.path().join("edits");
    std::fs::create_dir(&dir).unwrap();
    let source = dir.join("a");
    let destination = dir.join("b");
    std::fs::write(&source, b"memo").unwrap();
    let child = session.view(&dir, &[]);
    for key in [49, 48, ENTER] { session.press(&[key]); }
    session.eventually("rename", || destination.exists().then_some(()));
    assert!(!source.exists());
    std::fs::write(&source, b"new").unwrap();
    session.press(&[22]);
    session.press(&[ESCAPE]);
    assert!(session.finish_picker(child).is_empty());
    assert_eq!(std::fs::read(&source).unwrap(), b"new");
    assert_eq!(std::fs::read(&destination).unwrap(), b"memo");
}

#[test]
fn cut_paste_and_undo_cross_filesystems() {
    use std::os::unix::fs::MetadataExt;
    let session = Session::start();
    let dir = session.dir.path().join("edits");
    std::fs::create_dir(&dir).unwrap();
    let media = tempfile::tempdir_in("/dev/shm").unwrap();
    assert_ne!(dir.metadata().unwrap().dev(), media.path().metadata().unwrap().dev());
    std::os::unix::fs::symlink(media.path(), session.dir.path().join("media")).unwrap();
    let (original, moved) = (dir.join("a"), media.path().join("a"));
    std::fs::write(&original, b"memo").unwrap();
    let child = session.view(&dir, &[]);
    for key in [X, M, V] { session.press(&[key]); }
    session.eventually("move to the other filesystem", || (!original.exists()).then_some(()));
    assert_eq!(std::fs::read(&moved).unwrap(), b"memo");
    session.eventually("move back", || {
        session.press(&[U]);
        (!moved.exists()).then_some(())
    });
    assert_eq!(std::fs::read(&original).unwrap(), b"memo");
    session.press(&[ESCAPE]);
    assert!(session.finish_picker(child).is_empty());
}

#[cfg(feature = "test-player")]
#[test]
#[ignore = "requires TINYLAND_TEST_PLAYER and Play's picture-mpeg4.mp4 at TINYLAND_TEST_MOVIE"]
fn installed_player_draws_a_thumbnail_and_a_silent_movie_preview() {
    let player = PathBuf::from(std::env::var_os("TINYLAND_TEST_PLAYER").unwrap());
    let movie = std::env::var_os("TINYLAND_TEST_MOVIE").unwrap();
    let session = Session::start();
    let dir = session.dir.path().join("videos");
    std::fs::create_dir(&dir).unwrap();
    std::fs::copy(movie, dir.join("clip 1.mp4")).unwrap();
    let child = session.view_with_player(&dir, &[], &player);
    let colors = || session.output.lock().unwrap().chunks_exact(4)
        .filter(|p| p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap() > 128).count();
    session.eventually("color bars in thumbnail", || (colors() > 1000).then_some(()));
    session.press(&[57]);
    session.eventually("color bars in preview", || (colors() > 40_000).then_some(()));
    session.press(&[ESCAPE]);
    session.eventually("back to grid", || ((1001..20_000).contains(&colors())).then_some(()));
    session.press(&[ESCAPE]);
    assert!(session.finish_picker(child).is_empty());
}

#[test]
fn movie_thumbnail_and_preview_share_a_cancellable_bounded_player() {
    let session = Session::start();
    let dir = session.dir.path().join("videos");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("clip 1.mp4"), []).unwrap();
    let player = session.dir.path().join("test player");
    std::fs::write(&player, r#"#!/bin/sh
set -eu
[ "$#" -eq 7 ] && [ "$2" = --width ] && [ "$4" = --height ] && [ "$6" = -- ] && [ "$7" = "$(dirname "$0")/videos/clip 1.mp4" ] || exit 1
case "$1:$3:$5" in
  thumbnail:144:88) printf 'P6\n1 1\n255\nabc' ;;
  preview:512:512) printf 'P6\n1 1\n255\ndefP6\n1 1\n255\nghi'; exec sleep 60 ;;
  *) exit 1 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&player, std::fs::Permissions::from_mode(0o755)).unwrap();
    let child = session.view_with_player(&dir, &[], &player);
    let count = |rgb: &[u8]| session.output.lock().unwrap().chunks_exact(4).filter(|p| &p[..3] == rgb).count();
    session.eventually("movie thumbnail", || (count(b"cba") > 500).then_some(()));
    session.press(&[57]);
    session.eventually("second frame", || (count(b"ihg") > 100_000).then_some(()));
    session.press(&[ESCAPE]);
    session.eventually("back to grid", || (count(b"cba") > 500).then_some(()));
    session.press(&[ESCAPE]);
    assert!(session.finish_picker(child).is_empty());
}

#[test]
fn browse_preview_and_open_the_same_image_in_see() {
    use img::png_stream as png;
    let session = Session::start();
    let dir = session.dir.path().join("pictures");
    std::fs::create_dir(&dir).unwrap();
    let bytes = png::encode(1, 1, png::ColorType::Rgb, png::BitDepth::Eight, &[240, 50, 9], png::Compression::Low).unwrap();
    std::fs::write(dir.join("frame 2.png"), bytes).unwrap();
    std::fs::write(dir.join("frame 10.png"), b"corrupt").unwrap();
    let mut child = session.view(&dir, &[]);
    let pixels = || session.output.lock().unwrap().chunks_exact(4).filter(|pixel| pixel[..3] == [9, 50, 240]).count();
    session.eventually("thumbnail", || (pixels() > 500).then_some(()));
    session.press(&[57]);
    session.eventually("inline preview", || (pixels() > 100_000).then_some(()));
    session.press(&[106]);
    session.eventually("corrupt image kept old pixels", || (pixels() == 0).then_some(()));
    session.press(&[105]);
    session.eventually("previous image", || (pixels() > 100_000).then_some(()));
    session.press(&[ESCAPE]);
    session.eventually("grid", || (500..30_000).contains(&pixels()).then_some(()));
    session.press(&[ENTER]);
    session.eventually("see window", || session.state().contains("\"app_id\":\"see\"").then_some(()));
    session.eventually("standalone viewer", || (pixels() > 50_000).then_some(()));
    session.press(&[ESCAPE]);
    session.eventually("see did not close", || (!session.state().contains("\"app_id\":\"see\"")).then_some(()));
    session.press(&[ESCAPE]);
    assert!(session.eventually("view did not close", || child.try_wait().unwrap()).success());
}
