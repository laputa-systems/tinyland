//! Limits that hold for a program, however many connections it has.
use super::*;
use crate::server::budget::{PixelLimits, Room};
use crate::server::program::MAX_CONNECTIONS_PER_PROGRAM;
use std::time::{Duration, Instant};

/// Takes the connections that wait, and returns how many there are now.
fn accept(socket: &mut ClientSocket, f: &mut Fixture) -> usize {
    socket.accept(&mut f.state.dh);
    socket.relays.len()
}

#[test]
fn a_program_that_connects_until_it_is_refused_leaves_room_for_others() {
    let mut f = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wayland");
    let mut socket = ClientSocket {
        socket: ListeningSocket::bind_absolute(path.clone()).unwrap(), relays: Vec::new(), pair: None, resting: false, refused: None,
    };
    let connect = || UnixStream::connect(&path).unwrap();
    let mut greedy: Vec<_> = (0..MAX_CONNECTIONS_PER_PROGRAM).map(|_| connect()).collect();
    assert_eq!(accept(&mut socket, &mut f), MAX_CONNECTIONS_PER_PROGRAM);
    let pid = std::process::id() as i32;
    assert!(socket.relays.iter().all(|(_, relay)| relay.pid == Some(pid)));
    for _ in 0..3 {
        let mut refused = connect();
        assert_eq!(accept(&mut socket, &mut f), MAX_CONNECTIONS_PER_PROGRAM);
        refused.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        assert_eq!(refused.read(&mut [0; 8]).unwrap(), 0, "it is closed");
    }

    // One that ends makes room for the next.
    greedy.pop();
    socket.dispatch(&mut f.display, &mut f.state).unwrap();
    socket.flush(&mut f.display).unwrap();
    greedy.push(connect());
    assert_eq!(accept(&mut socket, &mut f), MAX_CONNECTIONS_PER_PROGRAM);

    // The connections of other programs don't count.
    for (_, relay) in &mut socket.relays { relay.pid = Some(pid + 1); }
    let _other = connect();
    assert_eq!(accept(&mut socket, &mut f), MAX_CONNECTIONS_PER_PROGRAM + 1);
}

#[test]
fn connecting_without_a_pause_does_not_hold_up_a_turn() {
    let mut f = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wayland");
    let mut socket = ClientSocket {
        socket: ListeningSocket::bind_absolute(path.clone()).unwrap(), relays: Vec::new(), pair: None, resting: false, refused: None,
    };
    let _waiting: Vec<_> = (0..MAX_ACCEPTS + 5).map(|_| UnixStream::connect(&path).unwrap()).collect();
    accept(&mut socket, &mut f);
    let waits = |socket: &ClientSocket| {
        let mut fds = [rustix::event::PollFd::new(&socket.socket, rustix::event::PollFlags::IN)];
        rustix::event::poll(&mut fds, Some(&rustix::time::Timespec { tv_sec: 0, tv_nsec: 0 })).unwrap() == 1
    };
    assert!(waits(&socket), "the rest is taken in the next turn");
    accept(&mut socket, &mut f);
    assert!(!waits(&socket));
}

#[test]
fn the_connections_of_a_program_share_its_limit_for_pixels() {
    let mut f = Fixture::with_output((8, 8));
    let (a, b, other, alone) = (f.peer_of(Some(7)), f.peer_of(Some(7)), f.peer_of(Some(8)), f.peer_of(None));
    let [a, b, other, alone] = [a, b, other, alone].map(|peer| { let surface = f.peer_surface(&peer).id(); (peer, surface) });
    let room = |f: &Fixture, peer: &(surfaces::Peer, ObjectId), more| f.state.room(&peer.1, more, 0, None);
    f.state.client_bytes.insert(a.0.client.id(), PixelLimits::LEAST.program - 4);
    f.state.total_bytes = PixelLimits::LEAST.program - 4;
    for peer in [&a, &b] {
        assert_eq!((room(&f, peer, 4), room(&f, peer, 5)), (Room::Enough, Room::None));
    }
    for peer in [&other, &alone] { assert_eq!(room(&f, peer, 5), Room::Enough); }
    // What a connection held goes away with it.
    f.state.release_bytes(a.0.client.id(), PixelLimits::LEAST.program - 4);
    assert_eq!(room(&f, &b, 5), Room::Enough);
}

#[test]
fn the_connections_of_a_program_share_its_limits_for_descriptors() {
    use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1;
    let mut f = Fixture::new();
    let (a, b, other, alone) = (f.peer_of(Some(7)), f.peer_of(Some(7)), f.peer_of(Some(8)), f.peer_of(None));
    for peer in [&a, &b, &b, &other, &alone] {
        let buffer = peer.client.create_resource::<wl_buffer::WlBuffer, (), State>(&f.state.dh, 1, ()).unwrap();
        let file = Arc::new(tempfile::tempfile().unwrap());
        f.state.buffers.insert(buffer.id(), (buffer.clone(), ShmBufferData { file, offset: 0, width: 1, height: 1, stride: 4, format: ShmFormat::Xrgb8888 }));
        let params = peer.client.create_resource::<ZwpLinuxBufferParamsV1, (), State>(&f.state.dh, 3, ()).unwrap();
        f.state.dmabuf_params.insert(params.id(), Default::default());
    }
    for (peer, count) in [(&a, 3), (&b, 3), (&other, 1), (&alone, 1)] {
        let object = peer.client.create_resource::<wl_surface::WlSurface, (), State>(&f.state.dh, 4, ()).unwrap().id();
        assert_eq!((f.state.count_program_files(&object), f.state.count_program_dmabuf_params(&object)), (count, count));
    }
}

/// The only test that may touch the limit, which belongs to the whole process.
#[test]
fn started_programs_keep_the_descriptor_limit_this_process_had() {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    let limit = getrlimit(Resource::Nofile);
    let before = limit.maximum.map_or(4096, |maximum| maximum.min(4096));
    setrlimit(Resource::Nofile, Rlimit { current: Some(before), ..limit }).unwrap();
    super::super::program::raise_descriptor_limit();
    assert_eq!(getrlimit(Resource::Nofile), Rlimit { current: limit.maximum, ..limit });
    let mut child = std::process::Command::new("/bin/sh").args(["-c", "read go; ulimit -Sn"])
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    super::super::program::restore_descriptor_limit(&child);
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert_eq!(String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap().trim(), before.to_string());
}

#[test]
fn the_session_ends_with_the_program_it_was_started_for() {
    let mut f = Fixture::new();
    let mut end = |command: &str| {
        let mut app = Some(spawn_app("wayland", "/", "none", &["/bin/sh".into(), "-c".into(), command.into()]).unwrap());
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match service_session(&mut app, &mut f.state) {
                Ok(None) => assert!(Instant::now() < deadline, "the end of {command} goes unnoticed"),
                end => return end,
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert_eq!(end("sleep 0.1"), Ok(Some("primary client exited")));
    assert!(end("exit 3").is_err_and(|error| error.contains('3')));
}
