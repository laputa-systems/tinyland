use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn start(dir: &std::path::Path) -> Child {
    start_with(Command::new(env!("CARGO_BIN_EXE_tinyland")), dir)
}

fn start_with(mut compositor: Command, dir: &std::path::Path) -> Child {
    compositor
        .args(["--remote", "--width", "2", "--height", "1", "--socket", "wayland-test", "--", "/bin/sh", "-c", "echo $$ > \"$REMOTE_TEST_PID\"; exec sleep 60"])
        .env("XDG_RUNTIME_DIR", dir)
        .env("REMOTE_TEST_PID", dir.join("child.pid"))
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap()
}

fn child_pid(dir: &std::path::Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(pid) = std::fs::read_to_string(dir.join("child.pid")) {
            if let Ok(pid) = pid.trim().parse() { return pid; }
        }
        assert!(Instant::now() < deadline, "child did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() { return status; }
        if Instant::now() >= deadline { let _ = child.kill(); let _ = child.wait(); panic!("compositor did not exit"); }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn remote_eof_reaps_the_command_and_reserves_stdout_for_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = start(dir.path());
    let message = tinyland_remote::read_compositor(child.stdout.as_mut().unwrap(), None).unwrap().unwrap();
    assert_eq!(message, tinyland_remote::CompositorMessage::Ready { size: tinyland_remote::Size::new(2, 1).unwrap() });
    let pid = child_pid(dir.path());
    drop(child.stdin.take());
    assert!(!wait(&mut child).success());
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    let mut rest = Vec::new(); child.stdout.take().unwrap().read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
}

#[test]
fn remote_signal_reaps_the_command() {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir().unwrap();
    let mut child = start(dir.path());
    let _ = tinyland_remote::read_compositor(child.stdout.as_mut().unwrap(), None).unwrap().unwrap();
    let pid = child_pid(dir.path());
    assert!(Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap().success());
    assert_eq!(wait(&mut child).signal(), Some(15));
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}

#[test]
fn an_idle_session_ends_with_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = start(dir.path());
    let _ = tinyland_remote::read_compositor(child.stdout.as_mut().unwrap(), None).unwrap().unwrap();
    let pid = child_pid(dir.path());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(Command::new("kill").args(["-KILL", &pid.to_string()]).status().unwrap().success());
    let ended = Instant::now();
    wait(&mut child);
    assert!(ended.elapsed() < Duration::from_secs(1), "{:?}", ended.elapsed());
}

#[test]
fn remote_rejects_conflicting_modes_before_opening_devices() {
    let bin = env!("CARGO_BIN_EXE_tinyland");
    for args in [&["--remote", "--seat", "--", "true"][..], &["--remote", "--drm-proof", "--", "true"], &["--remote", "--width", "4097", "--", "true"], &["--remote"]] {
        let out = Command::new(bin).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn stalled_partial_host_message_ends_the_session_and_reaps_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = start(dir.path());
    let _ = tinyland_remote::read_compositor(child.stdout.as_mut().unwrap(), None).unwrap().unwrap();
    let pid = child_pid(dir.path());
    child.stdin.as_mut().unwrap().write_all(b"T").unwrap();
    assert!(!wait(&mut child).success());
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}

fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

/// Asks for an answer under number 2, which is free again once it has come.
fn sync() -> Vec<u8> {
    [1u32, 12 << 16, 2].iter().flat_map(|word| word.to_ne_bytes()).collect()
}

/// Asks for an answer and reads it, with the notice that its number is free again.
fn ask(client: &mut UnixStream) {
    client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    client.write_all(&sync()).unwrap();
    let mut answer = [0; 24];
    client.read_exact(&mut answer).expect("the client is served");
    assert_eq!(answer[..4], 2u32.to_ne_bytes());
}

#[test]
fn clients_that_write_without_a_pause_do_not_hold_up_another() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = start(dir.path());
    let _ = tinyland_remote::read_compositor(child.stdout.as_mut().unwrap(), None).unwrap().unwrap();
    let socket = dir.path().join("wayland-test");
    let mut quiet = UnixStream::connect(&socket).unwrap();
    ask(&mut quiet);
    let floods: Vec<_> = (0..2).map(|_| {
        let mut writer = UnixStream::connect(&socket).unwrap();
        let mut reader = writer.try_clone().unwrap();
        std::thread::spawn(move || while reader.read(&mut [0; 65536]).is_ok_and(|count| count > 0) {});
        std::thread::spawn(move || {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) { writer.write_all(&sync().repeat(300)).expect("the busy client stays connected"); }
            writer.shutdown(std::net::Shutdown::Both).unwrap();
        })
    }).collect();
    std::thread::sleep(Duration::from_millis(100));
    let (mut worst, mut answers) = (Duration::ZERO, 0);
    while !floods.iter().any(|flood| flood.is_finished()) {
        let asked = Instant::now();
        ask(&mut quiet);
        worst = worst.max(asked.elapsed());
        answers += 1;
    }
    println!("{answers} answers, the slowest after {worst:?}");
    assert!(answers > 10 && worst < Duration::from_millis(250), "{answers} answers, the slowest after {worst:?}");
    for flood in floods { flood.join().unwrap(); }
    drop(child.stdin.take());
    wait(&mut child);
}

#[test]
fn more_connections_than_descriptors_neither_end_the_session_nor_spin_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut limited = Command::new("/bin/sh");
    limited.args(["-c", "ulimit -n 40; exec \"$0\" \"$@\"", env!("CARGO_BIN_EXE_tinyland")]);
    let mut child = start_with(limited, dir.path());
    let _ = tinyland_remote::read_compositor(child.stdout.as_mut().unwrap(), None).unwrap().unwrap();
    let socket = dir.path().join("wayland-test");
    let mut early = UnixStream::connect(&socket).unwrap();
    ask(&mut early);
    let crowd: Vec<UnixStream> = (0..64).map(|_| UnixStream::connect(&socket).unwrap()).collect();
    let before = cpu_ticks(child.id());
    std::thread::sleep(Duration::from_secs(1));
    if let Some(status) = child.try_wait().unwrap() { panic!("the session ended: {status}"); }
    let spent = cpu_ticks(child.id()) - before;
    assert!(spent < 30, "{spent} ticks of processor time in one second without a request");
    ask(&mut early);

    drop(crowd);
    let mut late = UnixStream::connect(&socket).unwrap();
    ask(&mut late);
    drop(child.stdin.take());
    wait(&mut child);
}
