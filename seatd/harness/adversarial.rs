use seatd::conn::{Conn, CONNECTION_BUFFER_SIZE, MAX_FDS};

// Test threads share one fd table, so fd-number asserts would race with
// opens in other threads. Every test holds this for its whole body.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
use std::io::Read;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};

fn daemon_bin() -> String {
    env!("CARGO_BIN_EXE_seatd").to_string()
}

struct Daemon {
    child: Child,
}

fn spawn_daemon(sock: &str, args: &[&str], capture_stderr: bool) -> (Daemon, Option<Vec<u8>>) {
    try_unlink(sock);
    let mut rfd = [0; 2];
    assert_eq!(unsafe { libc::pipe(rfd.as_mut_ptr()) }, 0);
    let (r, w) = (rfd[0], rfd[1]);
    let mut cmd = Command::new(daemon_bin());
    cmd.arg("-l")
        .arg(if capture_stderr { "info" } else { "silent" })
        .arg("-n")
        .arg(w.to_string())
        .args(args)
        .env("SEATD_SOCK", sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if capture_stderr {
        cmd.stderr(Stdio::piped());
    } else {
        cmd.stderr(Stdio::null());
    }
    let child = cmd.spawn().expect("spawn seatd");
    unsafe {
        libc::close(w);
    }
    let mut one = [0u8; 1];
    let n = unsafe { libc::read(r, one.as_mut_ptr() as *mut _, 1) };
    unsafe {
        libc::close(r);
    }
    assert_eq!((n, one), (1, *b"\n"), "readiness byte");
    (Daemon { child }, None)
}

fn terminate(child: &mut Child) {
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
}

fn try_unlink(path: &str) {
    unsafe {
        let c = std::ffi::CString::new(path).unwrap();
        libc::unlink(c.as_ptr());
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn admit_socket_serves_and_unlinks() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-serve.sock";
    let (mut d, _) = spawn_daemon(sock, &[], false);
    let s = std::os::unix::net::UnixStream::connect(sock).expect("connect");
    drop(s);
    terminate(&mut d.child);
    d.child.wait().expect("wait");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!std::path::Path::new(sock).exists(), "socket unlinked on shutdown");
    let _ = &mut d;
}

#[test]
fn admit_sigkill_leaves_socket_for_next_start() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-killed.sock";
    let (mut d, _) = spawn_daemon(sock, &[], false);
    d.child.kill().expect("kill");
    d.child.wait().expect("wait");
    assert!(std::path::Path::new(sock).exists(), "SIGKILL leaves the socket behind");
    let (mut e, _) = spawn_daemon(sock, &[], false);
    std::os::unix::net::UnixStream::connect(sock).expect("replacement serves");
    terminate(&mut e.child);
    e.child.wait().ok();
    let _ = &mut d;
}

#[test]
fn log_that_cannot_be_written_neither_ends_nor_freezes_the_daemon() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/log-broken.sock";
    for case in ["full", "closed", "stuck", "terminal"] {
        try_unlink(sock);
        let (reader, log) = if case == "terminal" { terminal() } else {
            let (reader, log) = UnixStream::pair().unwrap();
            (reader.into(), if case == "full" { std::fs::File::options().write(true).open("/dev/full").unwrap().into() } else { log.into() })
        };
        let mut child = Command::new(daemon_bin())
            .env("SEATD_SOCK", sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log.try_clone().unwrap()))
            .spawn()
            .expect("spawn");
        for _ in 0..500 {
            if std::path::Path::new(sock).exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Nobody reads the log from here on. Every connection is logged, and enough of them fill a terminal.
        let mut connections = 3;
        let mut kept = Some(reader);
        match case {
            "closed" => kept = None,
            "stuck" => {
                let log = UnixStream::from(log);
                log.set_nonblocking(true).unwrap();
                while (&log).write(&[b'x'; 4096]).is_ok() {}
                log.set_nonblocking(false).unwrap();
            }
            _ => connections = 1000,
        }
        let answered = (0..connections).take_while(|_| {
            let Ok(mut client) = UnixStream::connect(sock) else { return false };
            client.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
            // A ping.
            let _ = client.write_all(&[7, 0, 0, 0]);
            client.read_exact(&mut [0; 4]).is_ok()
        }).count();
        let running = child.try_wait().unwrap().is_none();
        // Its end is logged too.
        terminate(&mut child);
        let ended = (0..500).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            child.try_wait().unwrap()
        });
        let _ = child.kill();
        let _ = child.wait();
        drop(kept);
        let left = std::path::Path::new(sock).exists();
        try_unlink(sock);
        assert!(running && answered == connections, "{case}: running: {running}, answered {answered} of {connections}");
        assert!(ended.is_some_and(|status| status.success()) && !left, "{case}: ended with {ended:?}, socket left: {left}");
    }
}

/// Both ends of a new terminal, the reading one first.
fn terminal() -> (OwnedFd, OwnedFd) {
    let (mut primary, mut secondary) = (0, 0);
    let null = std::ptr::null_mut();
    unsafe {
        assert_eq!(libc::openpty(&mut primary, &mut secondary, null, null.cast(), null.cast()), 0);
        (OwnedFd::from_raw_fd(primary), OwnedFd::from_raw_fd(secondary))
    }
}

#[test]
fn admit_peer_credentials_logged() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-peer.sock";
    try_unlink(sock);
    let mut rfd = [0; 2];
    assert_eq!(unsafe { libc::pipe(rfd.as_mut_ptr()) }, 0);
    let (r, w) = (rfd[0], rfd[1]);
    let mut child = Command::new(daemon_bin())
        .arg("-l")
        .arg("info")
        .arg("-n")
        .arg(w.to_string())
        .env("SEATD_SOCK", sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    unsafe {
        libc::close(w);
    }
    let mut one = [0u8; 1];
    assert_eq!(unsafe { libc::read(r, one.as_mut_ptr() as *mut _, 1) }, 1);
    unsafe {
        libc::close(r);
    }
    let s = std::os::unix::net::UnixStream::connect(sock).expect("connect");
    drop(s);
    std::thread::sleep(std::time::Duration::from_millis(500));
    child.kill().expect("kill");
    child.wait().expect("wait");
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    assert!(
        err.contains(&format!("uid: {uid}")) && err.contains(&format!("gid: {gid}")),
        "peer creds in log: {err}"
    );
}

#[test]
fn admit_refuses_non_socket_path() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let path = ".work/tmp/admit-regular-file.sock";
    std::fs::write(path, b"not a socket").unwrap();
    let out = Command::new(daemon_bin())
        .arg("-l")
        .arg("silent")
        .env("SEATD_SOCK", path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(std::fs::read(path).unwrap(), b"not a socket");
    try_unlink(path);
}

#[test]
fn admit_z_flag_refuses_competing_instance() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-compete.sock";
    let (_d, _) = spawn_daemon(sock, &[], false);
    let out = Command::new(daemon_bin())
        .arg("-l")
        .arg("silent")
        .arg("-z")
        .env("SEATD_SOCK", sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn admit_replaces_leftover_socket() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-replace.sock";
    let (mut first, _) = spawn_daemon(sock, &[], false);
    let (mut second, _) = spawn_daemon(sock, &[], false);
    std::os::unix::net::UnixStream::connect(sock).expect("second serves");
    second.child.kill().ok();
    second.child.wait().ok();
    first.child.kill().ok();
    first.child.wait().ok();
}

#[test]
fn admit_rejects_bad_user_group_and_levels() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    for args in [
        vec!["-u", "no-such-user-xyz"],
        vec!["-g", "no-such-group-xyz"],
        vec!["-u", "root", "-z"],
        vec!["-l", "bogus"],
    ] {
        let out = Command::new(daemon_bin())
            .args(&args)
            .env("SEATD_SOCK", ".work/tmp/admit-cli.sock")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(1), "args {args:?}");
    }
}

#[test]
fn admit_group_socket_gets_0770() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-mode.sock";
    let gid = unsafe { libc::getgid() };
    let group = unsafe {
        let gr = libc::getgrgid(gid);
        assert!(!gr.is_null());
        std::ffi::CStr::from_ptr((*gr).gr_name).to_string_lossy().into_owned()
    };
    let (mut d, _) = spawn_daemon(sock, &["-g", &group], false);
    let mode = std::os::unix::fs::MetadataExt::mode(&std::fs::metadata(sock).unwrap());
    assert_eq!(mode & 0o777, 0o770, "socket mode");
    d.child.kill().ok();
    d.child.wait().ok();
}

struct Contender {
    child: Child,
    ready: OwnedFd,
}

fn spawn_contender(sock: &str, args: &[&str]) -> Contender {
    let mut fds = [0; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let (r, w) = (fds[0], fds[1]);
    assert_eq!(unsafe { libc::fcntl(r, libc::F_SETFD, libc::FD_CLOEXEC) }, 0);
    let child = Command::new(daemon_bin())
        .args(["-l", "silent", "-n", &w.to_string()])
        .args(args)
        .env("SEATD_SOCK", sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn seatd");
    unsafe {
        libc::close(w);
    }
    Contender { child, ready: unsafe { OwnedFd::from_raw_fd(r) } }
}

fn poll_readable(fd: i32, what: &str) {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    assert_eq!(unsafe { libc::poll(&mut p, 1, 10_000) }, 1, "{what}: timed out");
}

impl Contender {
    fn is_waiting_for_lock(&self) -> bool {
        let locks = std::fs::read_to_string("/proc/locks").expect("read /proc/locks");
        let pid = self.child.id().to_string();
        locks.lines().any(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            f.get(1) == Some(&"->") && f.iter().position(|t| *t == "WRITE").and_then(|i| f.get(i + 1)) == Some(&pid.as_str())
        })
    }

    fn wait_for_lock(&mut self, what: &str) {
        for _ in 0..1000 {
            if self.is_waiting_for_lock() {
                return;
            }
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("{what}: exited with {status} instead of waiting for the startup lock");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{what}: never reached the startup lock");
    }

    fn started(&mut self) -> bool {
        poll_readable(self.ready.as_raw_fd(), "contender outcome");
        let mut b = [0u8; 1];
        let n = unsafe { libc::read(self.ready.as_raw_fd(), b.as_mut_ptr().cast(), 1) };
        assert!(n == 0 || (n == 1 && b == *b"\n"), "unexpected readiness read {n}");
        n == 1
    }

    fn refused(&mut self) {
        assert!(!self.started(), "contender started instead of refusing");
        assert_eq!(self.child.wait().unwrap().code(), Some(1));
    }
}

impl Drop for Contender {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn hold_startup_lock(sock: &str) -> OwnedFd {
    let c = std::ffi::CString::new(format!("{sock}.lock")).unwrap();
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC, 0o600) };
    assert!(fd >= 0);
    assert_eq!(unsafe { libc::flock(fd, libc::LOCK_EX) }, 0);
    unsafe { OwnedFd::from_raw_fd(fd) }
}

fn fresh_path(sock: &str) {
    std::fs::create_dir_all(".work/tmp").unwrap();
    try_unlink(sock);
    try_unlink(&format!("{sock}.lock"));
}

fn leave_stale_socket(sock: &str) -> u64 {
    drop(std::os::unix::net::UnixListener::bind(sock).unwrap());
    assert!(std::os::unix::net::UnixStream::connect(sock).is_err());
    socket_ino(sock).unwrap()
}

fn socket_ino(sock: &str) -> Option<u64> {
    std::fs::symlink_metadata(sock).ok().map(|m| std::os::unix::fs::MetadataExt::ino(&m))
}

#[test]
fn admit_contenders_leave_stale_socket_alone_until_locked() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-contend.sock";
    fresh_path(sock);
    let stale = leave_stale_socket(sock);
    let lock = hold_startup_lock(sock);
    let mut a = spawn_contender(sock, &[]);
    let mut b = spawn_contender(sock, &[]);
    a.wait_for_lock("first contender");
    b.wait_for_lock("second contender");
    assert_eq!(socket_ino(sock), Some(stale), "stale socket reclaimed outside the startup lock");
    drop(lock);
    let (a_won, b_won) = (a.started(), b.started());
    assert!(a_won != b_won, "exactly one contender must own the socket");
    let (mut winner, mut loser) = if a_won { (a, b) } else { (b, a) };
    assert_eq!(loser.child.wait().unwrap().code(), Some(1));
    std::os::unix::net::UnixStream::connect(sock).expect("winner serves");
    terminate(&mut winner.child);
    assert!(winner.child.wait().unwrap().success());
    assert!(!std::path::Path::new(sock).exists());
}

#[test]
fn admit_contender_refuses_socket_published_while_paused() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-published.sock";
    fresh_path(sock);
    let stale = leave_stale_socket(sock);
    let lock = hold_startup_lock(sock);
    let mut a = spawn_contender(sock, &[]);
    a.wait_for_lock("paused contender");
    assert_eq!(socket_ino(sock), Some(stale), "stale socket reclaimed outside the startup lock");
    try_unlink(sock);
    let published = std::os::unix::net::UnixListener::bind(sock).unwrap();
    let live = socket_ino(sock).unwrap();
    drop(lock);
    a.refused();
    assert_eq!(socket_ino(sock), Some(live), "live socket was unlinked");
    std::os::unix::net::UnixStream::connect(sock).expect("published socket still live");
    drop(published);
    try_unlink(sock);
}

#[test]
fn admit_z_refusal_is_decided_under_the_startup_lock() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-z-lock.sock";
    fresh_path(sock);
    let stale = leave_stale_socket(sock);
    let lock = hold_startup_lock(sock);
    let mut refused = spawn_contender(sock, &["-z"]);
    refused.wait_for_lock("-z contender over stale socket");
    drop(lock);
    refused.refused();
    assert_eq!(socket_ino(sock), Some(stale), "-z removed the stale socket");

    try_unlink(sock);
    let lock = hold_startup_lock(sock);
    let mut vacated = spawn_contender(sock, &["-z"]);
    vacated.wait_for_lock("-z contender over vacated path");
    drop(lock);
    assert!(vacated.started(), "-z must start when the path was vacated while it waited");
    std::os::unix::net::UnixStream::connect(sock).expect("-z contender serves");
    terminate(&mut vacated.child);
    assert!(vacated.child.wait().unwrap().success());
}

#[test]
fn admit_non_socket_path_is_inspected_under_the_startup_lock() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-regular-lock.sock";
    fresh_path(sock);
    std::fs::write(sock, b"policy").unwrap();
    let lock = hold_startup_lock(sock);
    let mut a = spawn_contender(sock, &[]);
    a.wait_for_lock("contender over regular file");
    drop(lock);
    a.refused();
    assert_eq!(std::fs::read(sock).unwrap(), b"policy");
    try_unlink(sock);
}

#[test]
fn admit_stopping_daemon_leaves_a_replacement_socket_alone() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-replaced.sock";
    fresh_path(sock);
    let mut old = spawn_contender(sock, &[]);
    assert!(old.started());
    let lock = hold_startup_lock(sock);
    terminate(&mut old.child);
    old.wait_for_lock("stopping daemon");
    try_unlink(sock);
    let replacement = std::os::unix::net::UnixListener::bind(sock).unwrap();
    let live = socket_ino(sock).unwrap();
    drop(lock);
    assert!(old.child.wait().unwrap().success());
    assert_eq!(socket_ino(sock), Some(live), "the replacement's socket was unlinked");
    std::os::unix::net::UnixStream::connect(sock).expect("replacement socket still live");
    drop(replacement);
    try_unlink(sock);
}

#[test]
fn admit_contender_does_not_wait_for_a_full_backlog() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/admit-backlog.sock";
    fresh_path(sock);
    let (mut daemon, _) = spawn_daemon(sock, &[], false);
    assert_eq!(unsafe { libc::kill(daemon.child.id() as i32, libc::SIGSTOP) }, 0);
    let mut queued = Vec::new();
    while let Some(client) = connect_without_waiting(sock) {
        queued.push(client);
        assert!(queued.len() < 1000, "the backlog never filled");
    }
    spawn_contender(sock, &[]).refused();
    assert_eq!(unsafe { libc::kill(daemon.child.id() as i32, libc::SIGCONT) }, 0);
    drop(queued);
    terminate(&mut daemon.child);
    assert!(daemon.child.wait().unwrap().success());
    assert!(!std::path::Path::new(sock).exists());
}

/// A connection, or `None` when the listener has no room for one.
fn connect_without_waiting(sock: &str) -> Option<OwnedFd> {
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0);
        assert!(fd >= 0);
        let fd = OwnedFd::from_raw_fd(fd);
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (to, from) in addr.sun_path.iter_mut().zip(sock.bytes()) {
            *to = from as libc::c_char;
        }
        let len = std::mem::size_of_val(&addr) as libc::socklen_t;
        if libc::connect(fd.as_raw_fd(), &addr as *const _ as *const libc::sockaddr, len) == 0 {
            return Some(fd);
        }
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN));
        None
    }
}

fn spawn_readiness_three(sock: &str, inherit: bool) -> (Child, OwnedFd) {
    spawn_readiness_env(sock, None, inherit)
}

fn spawn_readiness_env(sock: &str, vtbound: Option<&str>, inherit: bool) -> (Child, OwnedFd) {
    let mut fds = [0; 2];
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    let (r, w) = (fds[0], fds[1]);
    let mut cmd = Command::new(daemon_bin());
    cmd.args(["-l", "silent", "-n", "3"])
        .env("SEATD_SOCK", sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(v) = vtbound {
        cmd.env("SEATD_VTBOUND", v);
    }
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(move || {
            if inherit {
                if libc::dup2(w, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            } else {
                libc::close(3);
            }
            Ok(())
        });
    }
    let child = cmd.spawn().expect("spawn seatd");
    unsafe {
        libc::close(w);
        (child, OwnedFd::from_raw_fd(r))
    }
}

#[test]
fn readiness_closed_descriptor_is_rejected_before_setup() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/readiness-closed.sock";
    fresh_path(sock);
    let (mut child, _ready) = spawn_readiness_three(sock, false);
    let mut status = None;
    for _ in 0..500 {
        status = child.try_wait().unwrap();
        if status.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let created = std::path::Path::new(sock).exists();
    let _ = child.kill();
    let _ = child.wait();
    try_unlink(sock);
    assert_eq!(status.and_then(|s| s.code()), Some(1), "closed readiness descriptor was accepted");
    assert!(!created, "socket was created before the readiness descriptor was validated");
}

#[test]
fn readiness_inherited_pipe_is_notified_and_closed() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/readiness-pipe.sock";
    fresh_path(sock);
    let (mut child, ready) = spawn_readiness_three(sock, true);
    let fd = ready.as_raw_fd();
    let mut b = [0u8; 2];
    poll_readable(fd, "readiness byte");
    let n = unsafe { libc::read(fd, b.as_mut_ptr().cast(), 2) };
    assert_eq!((n, b[0]), (1, b'\n'));
    poll_readable(fd, "readiness close");
    assert_eq!(unsafe { libc::read(fd, b.as_mut_ptr().cast(), 2) }, 0);
    std::os::unix::net::UnixStream::connect(sock).expect("daemon serves");
    terminate(&mut child);
    assert!(child.wait().unwrap().success());
    assert!(!std::path::Path::new(sock).exists());
}

fn pair() -> (Conn, Conn) {
    unsafe {
        let mut fds = [0; 2];
        assert_eq!(
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                fds.as_mut_ptr()
            ),
            0
        );
        (
            Conn::new(OwnedFd::from_raw_fd(fds[0])),
            Conn::new(OwnedFd::from_raw_fd(fds[1])),
        )
    }
}

fn dev_null() -> OwnedFd {
    unsafe {
        let fd = libc::open(
            c"/dev/null".as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC,
        );
        assert!(fd >= 0);
        OwnedFd::from_raw_fd(fd)
    }
}

fn fd_is_open(fd: i32) -> bool {
    unsafe { libc::fcntl(fd, libc::F_GETFD) >= 0 }
}

#[test]
fn wire_fragmented_header_reassembles() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, mut b) = pair();
    a.put(&[1u8, 0, 0, 0]).unwrap();
    a.flush().unwrap();
    for _ in 0..4 {
        let n = b.read().unwrap();
        assert!(n <= 4);
        if b.pending() == 4 {
            break;
        }
    }
    assert_eq!(b.pending(), 4);
    let mut hdr = [0u8; 4];
    b.get(&mut hdr).unwrap();
    assert_eq!(hdr, [1u8, 0, 0, 0]);
}

#[test]
fn wire_coalesced_frames_parse_in_order() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, mut b) = pair();
    a.put(&[1u8, 0, 0, 0, 7u8, 0, 0, 0]).unwrap();
    a.flush().unwrap();
    b.read().unwrap();
    assert_eq!(b.pending(), 8);
    let mut first = [0u8; 4];
    let mut second = [0u8; 4];
    b.get(&mut first).unwrap();
    b.get(&mut second).unwrap();
    assert_eq!(first, [1u8, 0, 0, 0]);
    assert_eq!(second, [7u8, 0, 0, 0]);
}

#[test]
fn wire_empty_read_is_clean_eof() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (a, mut b) = pair();
    drop(a);
    assert_eq!(b.read().unwrap(), 0);
    assert_eq!(b.pending(), 0);
}

#[test]
fn wire_oversized_put_fails_loudly() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, _b) = pair();
    assert_eq!(a.put(&[0u8; CONNECTION_BUFFER_SIZE + 1]), Err(libc::EOVERFLOW));
    let exact = [0u8; CONNECTION_BUFFER_SIZE];
    a.put(&exact).unwrap();
}

#[test]
fn wire_malformed_short_get_is_eagain() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, mut b) = pair();
    a.put(&[9u8]).unwrap();
    a.flush().unwrap();
    b.read().unwrap();
    let mut hdr = [0u8; 4];
    assert_eq!(b.get(&mut hdr), Err(libc::EAGAIN));
    assert_eq!(b.pending(), 1);
}

#[test]
fn wire_fd_round_trip_exactly_once() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, mut b) = pair();
    let null = dev_null();
    let null_raw = null.as_raw_fd();
    a.put_fd(null).unwrap();
    a.put(&[0xABu8]).unwrap();
    a.flush().unwrap();
    assert!(!fd_is_open(null_raw), "queued fd must be closed after flush");
    b.read().unwrap();
    assert_eq!(b.queued_fds(), 1);
    let got = b.get_fd().unwrap();
    let mut data = [0u8; 1];
    b.get(&mut data).unwrap();
    assert_eq!(data, [0xAB]);
    assert!(matches!(b.get_fd(), Err(libc::EAGAIN)));
    let got_raw = got.as_raw_fd();
    assert!(fd_is_open(got_raw));
    drop(got);
    assert!(!fd_is_open(got_raw));
}

#[test]
fn wire_unexpected_fds_have_one_owner() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, mut b) = pair();
    let f1 = dev_null();
    let f2 = dev_null();
    let r1 = f1.as_raw_fd();
    let r2 = f2.as_raw_fd();
    a.put_fd(f1).unwrap();
    a.put_fd(f2).unwrap();
    a.put(&[1u8]).unwrap();
    a.flush().unwrap();
    assert!(!fd_is_open(r1));
    assert!(!fd_is_open(r2));
    b.read().unwrap();
    assert_eq!(b.queued_fds(), 2);
    let g1 = b.get_fd().unwrap();
    let g2 = b.get_fd().unwrap();
    assert!(fd_is_open(g1.as_raw_fd()));
    assert!(fd_is_open(g2.as_raw_fd()));
}

#[test]
fn wire_fd_queue_overflow_fails_loudly() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, _b) = pair();
    for _ in 0..MAX_FDS {
        a.put_fd(dev_null()).unwrap();
    }
    assert_eq!(a.put_fd(dev_null()), Err(libc::EOVERFLOW));
}

#[test]
fn wire_receiver_fd_overflow_closes_extras() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, mut b) = pair();
    for _ in 0..MAX_FDS {
        a.put_fd(dev_null()).unwrap();
        a.put(&[0u8]).unwrap();
        a.flush().unwrap();
        b.read().unwrap();
    }
    assert_eq!(b.pending(), MAX_FDS);
    assert_eq!(b.queued_fds(), MAX_FDS);
    let extra = dev_null();
    let extra_raw = extra.as_raw_fd();
    a.put_fd(extra).unwrap();
    a.put(&[0u8]).unwrap();
    a.flush().unwrap();
    assert!(!fd_is_open(extra_raw));
    assert_eq!(b.read(), Err(libc::EOVERFLOW));
    let mut drained = 0;
    while b.get_fd().is_ok() {
        drained += 1;
    }
    assert_eq!(drained, MAX_FDS);
}

#[test]
fn wire_partial_write_keeps_fd_exactly_once() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let mut fds = [0; 2];
        assert_eq!(
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                fds.as_mut_ptr()
            ),
            0
        );
        let mut a = Conn::new(OwnedFd::from_raw_fd(fds[0]));
        let mut b = Conn::new(OwnedFd::from_raw_fd(fds[1]));
        let small: libc::c_int = 1024;
        libc::setsockopt(
            b.raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            &small as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as u32,
        );
        libc::setsockopt(
            a.raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &small as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as u32,
        );
        let payload = [0x55u8; CONNECTION_BUFFER_SIZE];
        a.put(&payload).unwrap();
        let null = dev_null();
        let null_raw = null.as_raw_fd();
        a.put_fd(null).unwrap();
        let mut sent_total = 0usize;
        for _ in 0..200 {
            match a.flush() {
                Ok(n) => {
                    sent_total += n;
                    if sent_total >= CONNECTION_BUFFER_SIZE {
                        break;
                    }
                }
                Err(e) if e == libc::EAGAIN => {
                    let _ = b.read();
                }
                Err(e) => panic!("unexpected flush error {e}"),
            }
        }
        assert_eq!(sent_total, CONNECTION_BUFFER_SIZE);
        assert!(!fd_is_open(null_raw), "fd consumed exactly once on first send");
        loop {
            match b.read() {
                Ok(_) => {
                    if b.pending() >= CONNECTION_BUFFER_SIZE {
                        break;
                    }
                }
                Err(e) if e == libc::EAGAIN => break,
                Err(e) => panic!("unexpected read error {e}"),
            }
        }
        let mut out = [0u8; CONNECTION_BUFFER_SIZE];
        b.get(&mut out).unwrap();
        assert_eq!(out, payload);
        let mut fd_count = 0;
        while b.get_fd().is_ok() {
            fd_count += 1;
        }
        assert_eq!(fd_count, 1, "ancillary rights must not be resent on retry");
    }
}

use std::io::Write as _Write;
use std::os::unix::net::UnixStream;

struct Raw {
    s: UnixStream,
}

impl Raw {
    fn connect(sock: &str) -> Raw {
        let s = UnixStream::connect(sock).expect("connect");
        s.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        s.set_write_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        Raw { s }
    }

    fn send(&mut self, opcode: u16, body: &[u8]) {
        let mut f = Vec::with_capacity(4 + body.len());
        f.extend_from_slice(&opcode.to_ne_bytes());
        f.extend_from_slice(&(body.len() as u16).to_ne_bytes());
        f.extend_from_slice(body);
        self.s.write_all(&f).unwrap();
    }

    fn recv(&mut self) -> Option<(u16, Vec<u8>)> {
        let mut hdr = [0u8; 4];
        match self.s.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset) => return None,
            Err(e) => panic!("read {e}"),
        }
        let opcode = u16::from_ne_bytes([hdr[0], hdr[1]]);
        let size = u16::from_ne_bytes([hdr[2], hdr[3]]) as usize;
        let mut body = vec![0u8; size];
        self.s.read_exact(&mut body).unwrap();
        Some((opcode, body))
    }

    fn expect_eof(&mut self) {
        let mut buf = [0u8; 16];
        match self.s.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => panic!("{n} bytes after expected eof"),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            Err(e) => panic!("read {e}"),
        }
    }
}

const S_OPEN: u16 = 0x8001;
const S_CLOSED: u16 = 0x8002;
const S_PONG: u16 = 0x8007;

fn spawn_with_env(sock: &str, vtbound: Option<&str>) -> Daemon {
    try_unlink(sock);
    let (child, ready) = spawn_readiness_env(sock, vtbound, true);
    let fd = ready.as_raw_fd();
    poll_readable(fd, "readiness byte");
    let mut one = [0u8; 1];
    let n = unsafe { libc::read(fd, one.as_mut_ptr().cast(), 1) };
    assert_eq!((n, one), (1, *b"\n"), "readiness byte");
    Daemon { child }
}

#[test]
fn proto_open_ping_close_unbound() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/proto-unbound.sock";
    let _d = spawn_with_env(sock, Some("0"));
    let mut c = Raw::connect(sock);
    c.send(1, &[]);
    assert_eq!(c.recv().unwrap().0, S_OPEN);
    assert_eq!(c.recv().unwrap().0, 0x8006);
    c.send(7, &[]);
    assert_eq!(c.recv().unwrap().0, S_PONG);
    c.send(2, &[]);
    assert_eq!(c.recv().unwrap().0, S_CLOSED);
}

// The VT-bound tests must not take over a real console, or answer for the
// session that has it when a switch is signalled. Do not open
// it even to probe access; a present entry or uncertain lookup is a refusal.
fn with_absent_console<T>(path: &std::path::Path, start: impl FnOnce() -> T) -> std::io::Result<T> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(start()),
        Err(e) => Err(e),
        Ok(_) => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "console path exists")),
    }
}

fn spawn_vt_bound(sock: &str, vtbound: Option<&str>) -> Daemon {
    with_absent_console(std::path::Path::new("/dev/tty0"), || spawn_with_env(sock, vtbound))
        .expect("refusing to start VT-bound daemon: absence of /dev/tty0 required")
}

#[test]
fn console_guard_only_starts_with_an_absent_path() {
    use std::io::ErrorKind;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Only ordinary files and a dangling link in a private test directory.
    let dir = std::path::PathBuf::from(format!(".work/tmp/console-guard-{}", std::process::id()));
    std::fs::create_dir_all(".work/tmp").unwrap();
    std::fs::create_dir(&dir).unwrap();
    let absent = dir.join("absent");
    let present = dir.join("present");
    let dangling = dir.join("dangling");
    std::fs::write(&present, b"not a device").unwrap();
    std::os::unix::fs::symlink("absent", &dangling).unwrap();
    let starts = std::cell::Cell::new(0);
    let start = || starts.set(starts.get() + 1);
    with_absent_console(&absent, start).unwrap();
    assert_eq!(starts.get(), 1);
    for (path, kind) in [
        (&present, ErrorKind::AlreadyExists),
        (&dangling, ErrorKind::AlreadyExists),
        (&present.join("child"), ErrorKind::NotADirectory),
    ] {
        assert_eq!(with_absent_console(path, start).unwrap_err().kind(), kind);
        assert_eq!(starts.get(), 1, "refusal must precede start");
    }
    std::fs::remove_file(&present).unwrap();
    std::fs::remove_file(&dangling).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn vtbound_rejection_oracle_distinguishes_eof_from_acceptance() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (s, peer) = UnixStream::pair().unwrap();
    drop(peer);
    Raw { s }.expect_eof();

    let (s, mut peer) = UnixStream::pair().unwrap();
    peer.write_all(&S_OPEN.to_ne_bytes()).unwrap();
    peer.write_all(&0u16.to_ne_bytes()).unwrap();
    drop(peer);
    assert!(std::panic::catch_unwind(|| Raw { s }.expect_eof()).is_err());
}

#[test]
fn proto_vtbound_without_tty_fails_loudly() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/proto-vtbound.sock";
    let _d = spawn_vt_bound(sock, Some("1"));
    let mut c = Raw::connect(sock);
    c.send(1, &[]);
    c.expect_eof();
}

const S_ERROR: u16 = 0xffff;

fn open_unbound_client(sock: &str) -> (Daemon, Raw) {
    let d = spawn_with_env(sock, Some("0"));
    let mut c = Raw::connect(sock);
    c.send(1, &[]);
    assert_eq!(c.recv().unwrap().0, S_OPEN);
    assert_eq!(c.recv().unwrap().0, 0x8006);
    (d, c)
}

#[test]
fn device_short_pipelined_frame_does_not_kill_daemon() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/dev-short-pipeline.sock";
    let (_d, mut c) = open_unbound_client(sock);
    let mut survivor = Raw::connect(sock);
    let mut frames = seatd::wire::Header { opcode: 3, size: 0 }.encode().to_vec();
    frames.extend_from_slice(&seatd::wire::Header { opcode: 7, size: 0 }.encode());
    c.s.write_all(&frames).unwrap();
    c.expect_eof();
    survivor.send(7, &[]);
    assert_eq!(survivor.recv().unwrap().0, 0x8007);
}

#[test]
fn device_unsupported_paths_are_errors_not_death() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/dev-unsupported.sock";
    let (_d, mut c) = open_unbound_client(sock);
    // NOTE: valid-prefix paths that resolve to real host devices are N2
    // material and never touched here.
    for path in [
        "/dev/null",
        "/dev/zero",
        "/dev/tty",
        "/dev/dri/card99",
        "/dev/input/event99",
        "/dev/hidraw99",
        "/dev/../dev/null",
        "/dev/input/../null",
        "",
    ] {
        let mut req = ((path.len() + 1) as u16).to_ne_bytes().to_vec();
        req.extend_from_slice(path.as_bytes());
        req.push(0);
        c.send(3, &req);
        let (op, body) = c.recv().unwrap();
        assert_eq!(op, S_ERROR, "path {path:?}");
        let code = i32::from_ne_bytes(body[..4].try_into().unwrap());
        assert_eq!(code, libc::ENOENT, "path {path:?}");
    }
    c.send(7, &[]);
    assert_eq!(c.recv().unwrap().0, S_PONG);
}

#[test]
fn device_overlong_path_is_protocol_error() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/dev-overlong.sock";
    let (_d, mut c) = open_unbound_client(sock);
    let long = "a".repeat(300);
    let mut req = ((long.len() + 1) as u16).to_ne_bytes().to_vec();
    req.extend_from_slice(long.as_bytes());
    req.push(0);
    c.send(3, &req);
    c.expect_eof();
}

/// An open-device request whose path field, with its NUL, takes `field` bytes.
fn open_missing_device(field: usize) -> Vec<u8> {
    let mut path = b"/dev/dri/".to_vec();
    path.resize(field - 1, b'a');
    path.push(0);
    let mut frame = seatd::wire::Header { opcode: 3, size: (2 + field) as u16 }.encode().to_vec();
    frame.extend_from_slice(&(field as u16).to_ne_bytes());
    frame.extend_from_slice(&path);
    frame
}

fn expect_missing_device(c: &mut Raw, what: &str) {
    let (op, body) = c.recv().unwrap_or_else(|| panic!("{what}: disconnected"));
    assert_eq!(op, S_ERROR, "{what}");
    assert_eq!(i32::from_ne_bytes(body.try_into().unwrap()), libc::ENOENT, "{what}");
}

#[test]
fn device_paths_up_to_the_wire_limit_are_served() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/dev-longest.sock";
    let (_d, mut c) = open_unbound_client(sock);
    let ping = seatd::wire::Header { opcode: 7, size: 0 }.encode();
    for field in [249, 250, 251, 255, 256] {
        let frame = open_missing_device(field);
        // Whole, with other frames around it, and in pieces, at offsets that move through the daemon's buffer.
        for _ in 0..8 {
            c.s.write_all(&frame).unwrap();
            expect_missing_device(&mut c, &format!("path field of {field}"));
        }
        c.s.write_all(&[&ping[..], &frame, &ping, &frame, &ping].concat()).unwrap();
        for expected in [S_PONG, S_ERROR, S_PONG, S_ERROR, S_PONG] {
            assert_eq!(c.recv().unwrap().0, expected, "path field of {field} between other frames");
        }
        for piece in [1, 5, 100, 255] {
            for part in frame.chunks(piece) {
                c.s.write_all(part).unwrap();
                if piece > 1 { std::thread::sleep(std::time::Duration::from_millis(2)); }
            }
            expect_missing_device(&mut c, &format!("path field of {field} in pieces of {piece}"));
        }
    }
}

#[test]
fn device_path_past_the_wire_limit_disconnects_only_its_client() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/dev-past-limit.sock";
    let (_d, mut survivor) = open_unbound_client(sock);
    for field in [257, 300, 600, 60_000] {
        let mut c = Raw::connect(sock);
        c.send(1, &[]);
        assert_eq!(c.recv().unwrap().0, S_OPEN);
        // The daemon may hang up before it has read everything.
        let _ = c.s.write_all(&open_missing_device(field));
        c.expect_eof();
        survivor.ping();
    }
}

#[test]
fn device_ops_without_seat_destroy() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/dev-noseat.sock";
    let _d = spawn_with_env(sock, Some("0"));
    let mut c = Raw::connect(sock);
    let mut req = 10u16.to_ne_bytes().to_vec();
    req.extend_from_slice(b"/dev/null\0");
    c.send(3, &req);
    c.expect_eof();
    let mut c2 = Raw::connect(sock);
    c2.send(4, &1i32.to_ne_bytes());
    c2.expect_eof();
}

#[test]
fn device_close_then_stale_id_is_ebadf() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/dev-stale.sock";
    let (_d, mut c) = open_unbound_client(sock);
    c.send(4, &1i32.to_ne_bytes());
    let (op, body) = c.recv().unwrap();
    assert_eq!(op, S_ERROR);
    assert_eq!(i32::from_ne_bytes(body[..4].try_into().unwrap()), libc::EBADF);
    c.send(4, &1i32.to_ne_bytes());
    let (op, _) = c.recv().unwrap();
    assert_eq!(op, S_ERROR);
}

fn signal_child(child: &mut Child, sig: i32) {
    unsafe {
        libc::kill(child.id() as i32, sig);
    }
}

#[test]
fn vt_signals_unbound_are_noops() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/vt-sig-unbound.sock";
    let mut d = spawn_with_env(sock, Some("0"));
    signal_child(&mut d.child, libc::SIGUSR1);
    signal_child(&mut d.child, libc::SIGUSR2);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut c = Raw::connect(sock);
    c.send(1, &[]);
    assert_eq!(c.recv().unwrap().0, S_OPEN);
    assert_eq!(c.recv().unwrap().0, 0x8006);
    c.send(7, &[]);
    assert_eq!(c.recv().unwrap().0, S_PONG);
}

#[test]
fn vt_signal_release_without_tty_keeps_serving() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/vt-sig-bound.sock";
    let mut d = spawn_vt_bound(sock, None);
    signal_child(&mut d.child, libc::SIGUSR1);
    std::thread::sleep(std::time::Duration::from_millis(300));
    signal_child(&mut d.child, libc::SIGUSR2);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut c = Raw::connect(sock);
    c.send(7, &[]);
    assert_eq!(c.recv().unwrap().0, S_PONG);
}

fn proc_fd_count(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count()).unwrap_or(usize::MAX)
}

fn rest_fd_count(child: &Child) -> usize {
    std::thread::sleep(std::time::Duration::from_millis(200));
    proc_fd_count(child.id())
}

fn wait_for_fds(child: &Child, want: usize) {
    for _ in 0..300 {
        if proc_fd_count(child.id()) <= want {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!(
        "fd count {} did not settle to {want}",
        proc_fd_count(child.id())
    );
}

fn settle_fds(child: &Child, sock: &str, want: usize) {
    let mut c = Raw::connect(sock);
    c.send(7, &[]);
    assert_eq!(c.recv().unwrap().0, S_PONG);
    drop(c);
    wait_for_fds(child, want);
}

#[test]
fn shutdown_fd_count_settles_only_after_backlogged_connections_are_accepted() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/storm-backlog.sock";
    let mut d = spawn_with_env(sock, Some("0"));
    let baseline = rest_fd_count(&d.child);
    let pid = d.child.id() as i32;
    unsafe {
        libc::kill(pid, libc::SIGSTOP);
    }
    for _ in 0..8 {
        drop(Raw::connect(sock));
    }
    assert_eq!(proc_fd_count(d.child.id()), baseline, "a stopped daemon has accepted nothing");
    let resumed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waker = {
        let resumed = resumed.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            resumed.store(true, std::sync::atomic::Ordering::SeqCst);
            unsafe {
                libc::kill(pid, libc::SIGCONT);
            }
        })
    };
    settle_fds(&d.child, sock, baseline);
    assert!(
        resumed.load(std::sync::atomic::Ordering::SeqCst),
        "fd count settled while connections were still queued unaccepted"
    );
    assert_eq!(proc_fd_count(d.child.id()), baseline);
    waker.join().unwrap();
    terminate(&mut d.child);
    d.child.wait().ok();
}

#[test]
fn shutdown_reconnect_storm_leaks_no_fds() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/storm-reconnect.sock";
    let mut d = spawn_with_env(sock, Some("0"));
    let baseline = rest_fd_count(&d.child);
    let mut c = Raw::connect(sock);
    c.send(1, &[]);
    assert_eq!(c.recv().unwrap().0, S_OPEN);
    drop(c);
    wait_for_fds(&d.child, baseline);
    for _ in 0..200 {
        let s = Raw::connect(sock);
        drop(s);
    }
    settle_fds(&d.child, sock, baseline);
    assert_eq!(proc_fd_count(d.child.id()), baseline);
    for _ in 0..800 {
        let s = Raw::connect(sock);
        drop(s);
    }
    settle_fds(&d.child, sock, baseline);
    assert_eq!(proc_fd_count(d.child.id()), baseline, "0 fd growth over 1000 reconnects");
    terminate(&mut d.child);
    d.child.wait().ok();
}

#[test]
fn shutdown_malformed_storm_leaks_no_fds() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/storm-malformed.sock";
    let mut d = spawn_with_env(sock, Some("0"));
    let baseline = rest_fd_count(&d.child);
    let mut c = Raw::connect(sock);
    c.send(1, &[]);
    assert_eq!(c.recv().unwrap().0, S_OPEN);
    drop(c);
    wait_for_fds(&d.child, baseline);
    for i in 0..100 {
        let mut s = Raw::connect(sock);
        s.send(0x7000 + (i % 100) as u16, &[0xAAu8; 32]);
        let mut buf = [0u8; 64];
        use std::io::Read as _Read;
        let _ = s.s.read(&mut buf);
    }
    settle_fds(&d.child, sock, baseline);
    assert_eq!(proc_fd_count(d.child.id()), baseline);
    terminate(&mut d.child);
    d.child.wait().ok();
}

#[test]
fn shutdown_preserves_replacement_socket() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/shutdown-replacement.sock";
    let (mut first, _) = spawn_daemon(sock, &[], false);
    let (mut second, _) = spawn_daemon(sock, &[], false);
    terminate(&mut first.child);
    assert!(first.child.wait().unwrap().success());
    let mut c = Raw::connect(sock);
    c.send(7, &[]);
    assert_eq!(c.recv().unwrap().0, 0x8007);
    terminate(&mut second.child);
    assert!(second.child.wait().unwrap().success());
    assert!(!std::path::Path::new(sock).exists());
}

#[test]
fn shutdown_graceful_restart_serves() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sock = ".work/tmp/shutdown-restart.sock";
    let mut first = spawn_with_env(sock, Some("0"));
    terminate(&mut first.child);
    first.child.wait().ok();
    assert!(!std::path::Path::new(sock).exists());
    let mut second = spawn_with_env(sock, Some("0"));
    let mut c = Raw::connect(sock);
    c.send(1, &[]);
    assert_eq!(c.recv().unwrap().0, S_OPEN);
    terminate(&mut second.child);
    second.child.wait().ok();
}

const NOFILE: usize = 24;

struct Exhausted {
    daemon: Daemon,
    survivor: Raw,
    held: Vec<UnixStream>,
    log: String,
}

/// Connect without blocking on a full backlog, which `connect` reports as `EAGAIN`.
fn try_connect(sock: &str) -> Result<UnixStream, i32> {
    unsafe {
        let fd = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        );
        assert!(fd >= 0);
        let stream = UnixStream::from_raw_fd(fd);
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (to, from) in addr.sun_path.iter_mut().zip(sock.bytes()) {
            *to = from as libc::c_char;
        }
        let len = std::mem::size_of_val(&addr) as libc::socklen_t;
        if libc::connect(fd, (&raw const addr).cast(), len) != 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap());
        }
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        Ok(stream)
    }
}

fn connect_within_5s(sock: &str) -> Raw {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match try_connect(sock) {
            Ok(s) => return Raw { s },
            Err(e) => assert!(std::time::Instant::now() < deadline, "connect: errno {e}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Start a daemon with a low descriptor limit and connect until it can accept no more and its
/// backlog is full. The first client is known to have been accepted.
fn exhaust_descriptors(tag: &str) -> Exhausted {
    use std::os::unix::process::CommandExt;
    let sock = format!(".work/tmp/admit-{tag}.sock");
    let log = format!(".work/tmp/admit-{tag}.log");
    fresh_path(&sock);
    let mut cmd = Command::new(daemon_bin());
    cmd.args(["-l", "error"])
        .env("SEATD_SOCK", &sock)
        .env("SEATD_VTBOUND", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap());
    unsafe {
        cmd.pre_exec(|| {
            let mut limit: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
            limit.rlim_cur = NOFILE as libc::rlim_t;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let daemon = Daemon { child: cmd.spawn().expect("spawn seatd") };
    let mut survivor = connect_within_5s(&sock);
    survivor.ping();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut held = Vec::new();
    loop {
        // Read the count first: an accept after a refused connect frees a backlog slot.
        let exhausted = proc_fd_count(daemon.child.id()) == NOFILE;
        match try_connect(&sock) {
            Ok(s) => held.push(s),
            Err(libc::EAGAIN) if exhausted => break,
            Err(libc::EAGAIN) => std::thread::sleep(std::time::Duration::from_millis(5)),
            Err(e) => panic!("connect: errno {e}"),
        }
        assert!(std::time::Instant::now() < deadline, "descriptors were never exhausted");
    }
    Exhausted { daemon, survivor, held, log }
}

impl Raw {
    fn ping(&mut self) {
        self.send(7, &[]);
        assert_eq!(self.recv().unwrap().0, S_PONG);
    }
}

fn cpu_seconds(pid: u32) -> f64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    ticks as f64 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64
}

#[test]
fn admit_descriptor_exhaustion_neither_spins_nor_floods_the_log() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut x = exhaust_descriptors("exhausted");
    let sock = ".work/tmp/admit-exhausted.sock";
    let pid = x.daemon.child.id();
    let (cpu, start) = (cpu_seconds(pid), std::time::Instant::now());
    let mut refused = 0;
    while start.elapsed() < std::time::Duration::from_secs(2) {
        assert_eq!(try_connect(sock).err(), Some(libc::EAGAIN), "the pressure did not hold");
        refused += 1;
        x.survivor.ping();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let load = (cpu_seconds(pid) - cpu) / start.elapsed().as_secs_f64();
    let lines = std::fs::read_to_string(&x.log).unwrap().lines().count();
    println!("exhausted: cpu={load:.2} refused={refused} log lines={lines}");
    assert!(load < 0.2, "daemon used {load:.2} of a core while it could not accept");
    assert!((1..=2).contains(&lines), "{lines} log lines while accept failed");

    x.held.clear();
    connect_within_5s(sock).ping();
    x.survivor.ping();
}

#[test]
fn admit_recovers_from_descriptor_exhaustion_without_a_disconnect() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut x = exhaust_descriptors("raised");
    let mut queued = Raw { s: x.held.pop().unwrap() };
    unsafe {
        let pid = x.daemon.child.id() as libc::pid_t;
        let mut limit: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::prlimit(pid, libc::RLIMIT_NOFILE, std::ptr::null(), &mut limit), 0);
        limit.rlim_cur = 4 * NOFILE as libc::rlim_t;
        assert_eq!(libc::prlimit(pid, libc::RLIMIT_NOFILE, &limit, std::ptr::null_mut()), 0);
    }
    queued.ping();
    x.survivor.ping();
}
