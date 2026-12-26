//! What a session costs with many connected applications. The times are only printed, because a busy machine changes
//! them; what the test requires holds on any machine.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const APPS: [usize; 3] = [1, 50, 200];
const REQUESTS: u32 = 20;
/// The connection itself, and the two ends of the pair behind it.
const FILES_PER_APP: usize = 3;
/// How many more times the applications come and go. What they leak adds up, and what the allocator keeps does not.
const ROUNDS: usize = 10;
/// How much more memory those rounds may leave behind than the first, in KiB.
const MAX_GROWTH: u64 = 512;

/// How many connections one process makes. A program may not have many more.
const PER_PROCESS: usize = 30;
const SOCKET: &str = "TINYLAND_TEST_CROWD_SOCKET";
const COUNT: &str = "TINYLAND_TEST_CROWD_COUNT";

/// Connected applications: some of this process, and the rest of processes that end with this.
struct Crowd {
    ours: Vec<UnixStream>,
    others: Vec<Child>,
}

impl Drop for Crowd {
    fn drop(&mut self) {
        for other in &mut self.others { let _ = other.kill(); }
        for other in &mut self.others { let _ = other.wait(); }
    }
}

struct Session {
    dir: tempfile::TempDir,
    compositor: Child,
    startup: Duration,
}

impl Session {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let mut compositor = Command::new(env!("CARGO_BIN_EXE_tinyland"))
            .args(["--remote", "--width", "1024", "--height", "768", "--socket", "wayland-test", "--", "/bin/sleep", "60"])
            .env("XDG_RUNTIME_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().unwrap();
        tinyland_remote::read_compositor(compositor.stdout.as_mut().unwrap(), None).unwrap().unwrap();
        Session { dir, compositor, startup: start.elapsed() }
    }

    /// Connects that many applications, and returns once each has had an answer.
    fn crowd(&self, count: usize) -> Crowd {
        let socket = self.dir.path().join("wayland-test");
        let ours = count.min(PER_PROCESS);
        let mut crowd = Crowd { ours: Vec::new(), others: Vec::new() };
        for from in (ours..count).step_by(PER_PROCESS) {
            crowd.others.push(Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "part_of_a_crowd", "--ignored", "--nocapture"])
                .env(SOCKET, &socket).env(COUNT, (count - from).min(PER_PROCESS).to_string())
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
        }
        crowd.ours = connect(&socket, ours);
        for other in &mut crowd.others {
            let mut lines = BufReader::new(other.stdout.as_mut().unwrap()).lines();
            assert!(lines.any(|line| line.unwrap().ends_with("served")), "every application is served");
        }
        crowd
    }

    fn proc(&self, name: &str) -> std::path::PathBuf {
        Path::new("/proc").join(self.compositor.id().to_string()).join(name)
    }

    fn files(&self) -> usize {
        std::fs::read_dir(self.proc("fd")).unwrap().count()
    }

    /// The memory that belongs to the session alone, in KiB.
    fn memory(&self) -> u64 {
        let status = std::fs::read_to_string(self.proc("status")).unwrap();
        let line = status.lines().find_map(|line| line.strip_prefix("RssAnon:")).unwrap();
        line.trim().trim_end_matches(" kB").parse().unwrap()
    }

    /// Waits until as many files are open as before the applications came.
    fn wait_for_files(&self, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.files() != expected {
            assert!(Instant::now() < deadline, "{} files are open instead of {expected}", self.files());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.compositor.kill();
        let _ = self.compositor.wait();
    }
}

fn connect(socket: &Path, count: usize) -> Vec<UnixStream> {
    let mut apps: Vec<UnixStream> = (0..count).map(|_| {
        let app = UnixStream::connect(socket).unwrap();
        app.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        app
    }).collect();
    apps.iter_mut().for_each(request);
    apps.iter_mut().for_each(answer);
    apps
}

/// What a process of a crowd does. It holds its connections until it is killed or the test that started it ends.
#[test]
#[ignore = "started by the test for a crowd"]
fn part_of_a_crowd() {
    let (Some(socket), Ok(count)) = (std::env::var_os(SOCKET), std::env::var(COUNT)) else { return };
    let _apps = connect(Path::new(&socket), count.parse().unwrap());
    println!("served");
    let _ = std::io::stdin().read(&mut [0]);
}

/// Asks for an answer under number 2.
fn request(app: &mut UnixStream) {
    let sync: Vec<u8> = [1u32, 12 << 16, 2].iter().flat_map(|word| word.to_ne_bytes()).collect();
    app.write_all(&sync).unwrap();
}

/// Reads the answer, with the notice that the number is free again.
fn answer(app: &mut UnixStream) {
    let mut answer = [0; 24];
    app.read_exact(&mut answer).expect("the application is served");
    assert_eq!(answer[..4], 2u32.to_ne_bytes());
}

#[test]
fn connected_applications_cost_a_fixed_number_of_files_and_leave_nothing_behind() {
    for count in APPS {
        let session = Session::start();
        // Remote READY can be written before the accept loop reserves its next socket pair.
        // A sync reply proves that loop ran. Remove the probe's three files and wait for the
        // exact idle count before measuring the crowd.
        let probe = session.crowd(1);
        let files = session.files().checked_sub(FILES_PER_APP).expect("files for the probe application");
        drop(probe);
        session.wait_for_files(files);
        let alone = session.memory();
        let mut crowd = session.crowd(count);
        assert_eq!(session.files(), files + FILES_PER_APP * count, "files for {count} applications");
        let held = session.memory();
        let start = Instant::now();
        for _ in 0..REQUESTS {
            request(&mut crowd.ours[0]);
            answer(&mut crowd.ours[0]);
        }
        let each = start.elapsed() / REQUESTS;
        println!("{count} applications: ready after {:?}, {} KiB alone, {held} KiB with them, {each:?} an answer", session.startup, alone);

        drop(crowd);
        session.wait_for_files(files);
        let first = session.memory();
        for _ in 0..ROUNDS {
            drop(session.crowd(count));
            session.wait_for_files(files);
        }
        let last = session.memory();
        println!("{count} applications: {first} KiB once they left, {last} KiB after {ROUNDS} more rounds");
        assert!(last <= first + MAX_GROWTH, "{first} KiB after one crowd of {count}, {last} KiB after {ROUNDS} more");
    }
}
