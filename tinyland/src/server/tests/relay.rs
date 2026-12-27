use super::surfaces::Peer;
use super::*;
use crate::server::relay::{Relay, LINGER, MAX_BYTES, MAX_DESCRIPTORS, PART, READS, RETRY};
use std::io::ErrorKind;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

/// Asks for an answer under number 2, which is free again once it has come.
const SYNC: [u32; 3] = [1, 12 << 16, 2];

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_ne_bytes()).collect()
}

fn numbered(length: usize) -> Vec<u8> {
    (0..length).map(|at| (at % 251) as u8).collect()
}

fn socket_pair() -> (UnixStream, UnixStream) {
    let (one, other) = UnixStream::pair().unwrap();
    one.set_nonblocking(true).unwrap();
    other.set_nonblocking(true).unwrap();
    (one, other)
}

/// A client's socket, its relay and the end that the library would have.
fn relayed() -> (UnixStream, Relay, UnixStream) {
    let (client, accepted) = socket_pair();
    let (library, ours) = socket_pair();
    (client, Relay::new(accepted, ours), library)
}

pub(super) fn send_with(socket: &UnixStream, bytes: &[u8], descriptors: &[OwnedFd]) {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let descriptors: Vec<_> = descriptors.iter().map(AsFd::as_fd).collect();
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2 * MAX_DESCRIPTORS))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(&descriptors)));
    assert_eq!(sendmsg(socket, &[std::io::IoSlice::new(bytes)], &mut ancillary, SendFlags::empty()).unwrap(), bytes.len());
}

fn receive_with(socket: &UnixStream) -> (Vec<u8>, Vec<OwnedFd>) {
    use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags};
    let mut bytes = vec![0; 2 * MAX_BYTES];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_DESCRIPTORS))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let count = recvmsg(socket, &mut [std::io::IoSliceMut::new(&mut bytes)], &mut ancillary, RecvFlags::empty()).unwrap().bytes;
    bytes.truncate(count);
    let mut descriptors = Vec::new();
    for message in ancillary.drain() {
        if let RecvAncillaryMessage::ScmRights(received) = message { descriptors.extend(received); }
    }
    (bytes, descriptors)
}

/// Reads what is there, and tells whether the other side has closed.
fn read_all(socket: &mut UnixStream) -> (Vec<u8>, bool) {
    let mut all = Vec::new();
    match socket.read_to_end(&mut all) {
        Ok(_) => (all, true),
        Err(error) if error.kind() == ErrorKind::WouldBlock => (all, false),
        Err(error) if error.kind() == ErrorKind::ConnectionReset => (all, true),
        Err(error) => panic!("read: {error}"),
    }
}

/// Writes until the socket is full.
fn fill(socket: &mut UnixStream, bytes: &[u8]) -> usize {
    let mut written = 0;
    while let Ok(count) = socket.write(&bytes[written % bytes.len()..]) { written += count; }
    written
}

/// Passes on what one turn takes from a client whose requests cost nothing.
fn pass_requests(relay: &mut Relay) {
    relay.take_requests();
    while relay.pass_part() {}
}

/// Whether the loop would come back at once for this relay.
fn is_due(relay: &Relay) -> bool {
    let mut fds: Vec<_> = relay.poll_fd().into_iter().collect();
    rustix::event::poll(&mut fds, Some(&rustix::time::Timespec { tv_sec: 0, tv_nsec: 0 })).unwrap() == 1
}

fn named_file(name: &str) -> OwnedFd {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(name.as_bytes()).unwrap();
    file.into()
}

fn name(descriptor: OwnedFd) -> String {
    let mut name = [0; 16];
    let count = std::os::unix::fs::FileExt::read_at(&File::from(descriptor), &mut name, 0).unwrap();
    String::from_utf8(name[..count].to_vec()).unwrap()
}

#[test]
fn a_turn_passes_on_a_bounded_part_and_comes_back_for_the_rest() {
    let (mut client, mut relay, mut library) = relayed();
    let sent = numbered(2 * MAX_BYTES + 100);
    client.write_all(&sent).unwrap();
    let mut arrived = Vec::new();
    for length in [MAX_BYTES, MAX_BYTES, 100] {
        assert!(is_due(&relay));
        pass_requests(&mut relay);
        let part = drain_socket(&mut library);
        assert_eq!(part.len(), length);
        arrived.extend(part);
    }
    assert_eq!(arrived, sent);
    assert!(!is_due(&relay));
}

#[test]
fn what_cannot_be_sent_yet_is_tried_again_without_spinning() {
    let (mut client, mut relay, mut library) = relayed();
    let mut sent = Vec::new();
    assert_eq!(relay.wake(), None);
    // The other end is not emptied here, so at some point a send falls short.
    while relay.wake().is_none() {
        let next = [sent.len() as u8; 1001];
        client.write_all(&next).unwrap();
        sent.extend(next);
        pass_requests(&mut relay);
        assert!(sent.len() < 8 << 20, "the inner socket has no limit");
    }
    client.write_all(b"more").unwrap();
    sent.extend(b"more");
    pass_requests(&mut relay);
    assert_eq!(relay.wake(), Some(RETRY));
    assert!(!is_due(&relay), "nothing more is read while something waits");
    let mut arrived = drain_socket(&mut library);
    pass_requests(&mut relay);
    assert_eq!(relay.wake(), None);
    assert!(is_due(&relay));
    pass_requests(&mut relay);
    arrived.extend(drain_socket(&mut library));
    assert!(arrived == sent, "{} of {} bytes", arrived.len(), sent.len());
}

#[test]
fn descriptors_arrive_in_order_and_no_later_than_their_bytes() {
    let (client, mut relay, library) = relayed();
    let sent = numbered(6100);
    send_with(&client, &sent[..3000], &[named_file("first")]);
    // The second message is split between two turns.
    send_with(&client, &sent[3000..6000], &[named_file("second"), named_file("third")]);
    send_with(&client, &sent[6000..], &[named_file("fourth")]);
    let (mut arrived, mut names) = (Vec::new(), Vec::new());
    while arrived.len() < sent.len() {
        pass_requests(&mut relay);
        let (part, descriptors) = receive_with(&library);
        arrived.extend(part);
        names.extend(descriptors.into_iter().map(name));
        for (start, count) in [(0, 1), (3000, 3), (6000, 4)] {
            assert!(arrived.len() <= start || names.len() >= count, "{} bytes came with {names:?}", arrived.len());
        }
    }
    assert_eq!(arrived, sent);
    assert_eq!(names, ["first", "second", "third", "fourth"]);
}

#[test]
fn a_message_passes_as_many_descriptors_as_the_library_takes() {
    for count in [MAX_DESCRIPTORS, MAX_DESCRIPTORS + 1, 2 * MAX_DESCRIPTORS] {
        let (client, mut relay, library) = relayed();
        let files: Vec<_> = (0..count).map(|number| named_file(&number.to_string())).collect();
        send_with(&client, b"all", &files);
        pass_requests(&mut relay);
        let (bytes, descriptors) = receive_with(&library);
        assert_eq!(bytes, b"all");
        let names: Vec<_> = descriptors.into_iter().map(name).collect();
        assert_eq!(names, (0..MAX_DESCRIPTORS).map(|number| number.to_string()).collect::<Vec<_>>());
    }
}

/// Whether nobody holds the writing end any more.
fn is_closed(pipe: &std::io::PipeReader) -> bool {
    let mut fds = [rustix::event::PollFd::new(pipe, rustix::event::PollFlags::IN)];
    rustix::event::poll(&mut fds, Some(&rustix::time::Timespec { tv_sec: 0, tv_nsec: 0 })).unwrap() == 1
}

/// Whether every descriptor of this pipe in the process is closed when it starts a program.
fn stays_out_of_programs(pipe: &std::io::PipeReader) -> bool {
    use std::os::fd::AsRawFd;
    let link = |number: &str| std::fs::read_link(format!("/proc/self/fd/{number}")).ok();
    let this = link(&pipe.as_raw_fd().to_string());
    let numbers = std::fs::read_dir("/proc/self/fd").unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let ends: Vec<_> = numbers.filter(|number| link(number) == this).collect();
    assert!(ends.len() > 1, "nothing holds the other end");
    ends.iter().all(|number| {
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{number}")).unwrap();
        let flags = info.lines().find_map(|line| line.strip_prefix("flags:")).unwrap();
        u32::from_str_radix(flags.trim(), 8).unwrap() & 0o2000000 != 0
    })
}

#[test]
fn the_relay_keeps_no_descriptor() {
    // Passed on.
    let (client, mut relay, library) = relayed();
    let (unread, writer) = std::io::pipe().unwrap();
    send_with(&client, b"request", &[writer.into()]);
    pass_requests(&mut relay);
    let (_, descriptors) = receive_with(&library);
    assert!(!is_closed(&unread));
    drop(descriptors);
    assert!(is_closed(&unread));

    // On its way when the library disconnects the client.
    let (unread, writer) = std::io::pipe().unwrap();
    send_with(&client, b"request", &[writer.into()]);
    drop(library);
    pass_requests(&mut relay);
    assert!(is_closed(&unread));

    // The client's socket is full, so one waits in the relay and one behind it.
    let (_client, mut accepted) = socket_pair();
    let (library, ours) = socket_pair();
    fill(&mut accepted, &numbered(MAX_BYTES));
    let mut relay = Relay::new(accepted, ours);
    let unread: Vec<_> = (0..2)
        .map(|_| {
            let (unread, writer) = std::io::pipe().unwrap();
            send_with(&library, b"event", &[writer.into()]);
            assert!(relay.pass_events(Instant::now(), true));
            unread
        })
        .collect();
    assert!(!unread.iter().any(is_closed));
    assert!(stays_out_of_programs(&unread[0]));
    drop(relay);
    assert!(unread.iter().all(is_closed));
}

#[test]
fn what_was_sent_before_a_close_still_arrives() {
    let (mut client, mut relay, mut library) = relayed();
    let sent = numbered(2 * MAX_BYTES);
    client.write_all(&sent).unwrap();
    drop(client);
    // The library has something for the client, which is gone, and its last requests still count.
    library.write_all(b"event").unwrap();
    assert!(relay.pass_events(Instant::now(), true));
    let mut arrived = Vec::new();
    for _ in 0..3 {
        pass_requests(&mut relay);
        let (part, closed) = read_all(&mut library);
        arrived.extend(part);
        assert_eq!(closed, relay.poll_fd().is_none());
    }
    assert_eq!(arrived, sent);
    drop(library);
    assert!(!relay.pass_events(Instant::now(), true));

    let (mut client, mut relay, mut library) = relayed();
    client.write_all(b"never read").unwrap();
    pass_requests(&mut relay);
    library.write_all(&sent).unwrap();
    drop(library);
    assert!(!relay.pass_events(Instant::now(), true));
    drop(relay);
    assert_eq!(read_all(&mut client), (sent, true));
}

#[test]
fn a_client_that_reads_late_gets_everything_and_one_that_never_reads_is_dropped() {
    for reads in [true, false] {
        let (mut client, mut relay, mut library) = relayed();
        let now = Instant::now();
        let mut sent = Vec::new();
        let mut stuck = false;
        loop {
            let next = [sent.len() as u8; 1001];
            match library.write(&next) {
                Ok(count) => {
                    sent.extend(&next[..count]);
                    stuck = false;
                }
                Err(_) if stuck => break,
                Err(_) => {
                    assert!(relay.pass_events(now, true));
                    stuck = true;
                }
            }
            assert!(sent.len() < 8 << 20, "the backlog has no limit");
        }
        drop(library);
        assert!(relay.pass_events(now, true), "the client still has time to read");
        assert!(!is_due(&relay), "a full socket is waited for");
        assert!(relay.wake().is_some_and(|left| left > LINGER / 2 && left <= LINGER), "nothing else ends the client's time to read");
        if reads {
            let mut arrived = Vec::new();
            loop {
                arrived.extend(read_all(&mut client).0);
                assert!(is_due(&relay), "the client reads again");
                if !relay.pass_events(now, true) { break; }
            }
            drop(relay);
            arrived.extend(read_all(&mut client).0);
            assert!(arrived == sent, "{} of {} bytes", arrived.len(), sent.len());
        } else {
            assert!(!relay.pass_events(now + LINGER, true));
        }
    }
}

impl Fixture {
    /// A client of the real library, behind a relay.
    fn relayed_peer(&mut self) -> (Peer, (ClientId, Relay)) {
        let (socket, accepted) = socket_pair();
        let (ours, library) = UnixStream::pair().unwrap();
        let client = self.state.dh.insert_client(library, Arc::<Connection>::default()).unwrap();
        let id = client.id();
        (Peer { client, socket }, (id, Relay::new(accepted, ours)))
    }

    /// The requests of one commit, whose surface is damaged all over and so is copied whole. It is so large that the commits
    /// in one or two parts take up the time of a turn on any machine.
    fn costly_commit(&mut self, peer: &Peer) -> Vec<u8> {
        let surface = peer.client.create_resource::<wl_surface::WlSurface, (), State>(&self.state.dh, 4, ()).unwrap();
        self.state.surfaces.insert(surface.id(), SurfaceData::new(surface.clone()));
        let file = tempfile::tempfile().unwrap();
        let (width, height) = (3840, 2160);
        file.set_len(u64::from(width * height * 4)).unwrap();
        let buffer = peer.client.create_resource::<wl_buffer::WlBuffer, (), State>(&self.state.dh, 1, ()).unwrap();
        self.state.buffers.insert(buffer.id(), (buffer.clone(), ShmBufferData {
            file: Arc::new(file), offset: 0, width: width as i32, height: height as i32, stride: width as i32 * 4,
            format: ShmFormat::Xrgb8888,
        }));
        let id = surface.id().protocol_id();
        bytes(&[id, 20 << 16 | 1, buffer.id().protocol_id(), 0, 0, id, 24 << 16 | 9, 0, 0, width, height, id, 8 << 16 | 6])
    }

    /// One turn of the loop. Returns how many requests it served.
    fn turn(&mut self, relays: &mut Vec<(ClientId, Relay)>, now: Instant) -> usize {
        let served = serve(relays, &mut self.display, &mut self.state).unwrap();
        deliver(relays, &mut self.display, now).unwrap();
        served
    }
}

#[test]
fn a_request_split_between_two_turns_keeps_its_descriptor() {
    let mut f = Fixture::new();
    let (mut peer, relay) = f.relayed_peer();
    let mut relays = vec![relay];
    let shm = peer.client.create_resource::<wl_shm::WlShm, (), State>(&f.state.dh, 1, ()).unwrap();
    let mut requests = bytes(&SYNC).repeat(MAX_BYTES / 12);
    let create_pool = [shm.id().protocol_id(), 16 << 16, 2, 4096];
    requests.extend(bytes(&create_pool));
    assert!(requests.len() > MAX_BYTES && requests.len() - 16 < MAX_BYTES);
    let file = tempfile::tempfile().unwrap();
    file.set_len(4096).unwrap();
    send_with(&peer.socket, &requests, &[file.into()]);
    f.turn(&mut relays, Instant::now());
    assert!(f.state.pools.is_empty());
    // On a busy machine, what was read may take more than the time of one turn.
    for _ in 0..MAX_BYTES / PART {
        f.turn(&mut relays, Instant::now());
    }
    assert_eq!(f.state.pools.len(), 1);
    assert!(display_errors(&messages(&drain_socket(&mut peer.socket))).is_empty());
}

#[test]
fn a_disconnected_client_reads_the_reason_before_the_end() {
    let mut f = Fixture::new();
    let (mut peer, relay) = f.relayed_peer();
    let mut relays = vec![relay];
    // Number 1 is taken by the display, so this is fatal, whatever comes after it.
    peer.socket.write_all(&bytes(&[1, 12 << 16, 1])).unwrap();
    fill(&mut peer.socket, &bytes(&SYNC).repeat(100));
    f.turn(&mut relays, Instant::now());
    assert!(relays.is_empty());
    let (events, closed) = read_all(&mut peer.socket);
    assert_eq!(display_errors(&messages(&events)).len(), 1);
    assert!(closed);
}

#[test]
fn a_client_that_does_not_read_is_dropped_without_holding_up_another() {
    let mut f = Fixture::new();
    let (mut deaf, deaf_relay) = f.relayed_peer();
    let (mut quiet, quiet_relay) = f.relayed_peer();
    let mut relays = vec![deaf_relay, quiet_relay];
    let start = Instant::now();
    let requests = bytes(&SYNC).repeat(100);
    let mut written = 0;
    for turn in 0..1000 {
        while let Ok(count) = deaf.socket.write(&requests[written % requests.len()..]) { written += count; }
        quiet.socket.write_all(&bytes(&SYNC)).unwrap();
        f.turn(&mut relays, start + turn * Duration::from_millis(10));
        assert!(!drain_socket(&mut quiet.socket).is_empty(), "no answer in turn {turn}");
        if relays.len() == 1 { return; }
    }
    panic!("the client that does not read is still there");
}

#[test]
fn a_client_that_was_busy_during_ten_thousand_motions_gets_them_all() {
    let mut f = Fixture::with_output((100, 50));
    let pointer = f.pointer_seat();
    mapped_toplevel(&mut f, 7);
    f.move_pointer(10.0, 10.0);
    f.events();
    for turn in 0..10_000u32 {
        f.move_pointer(f64::from(20 + turn % 2), 20.0);
        f.display.flush_clients().unwrap();
    }
    let mut received = Vec::new();
    loop {
        let part = drain_socket(&mut f.socket);
        if part.is_empty() { break; }
        received.extend(part);
        f.display.flush_clients().unwrap();
    }
    assert_eq!(sent(&messages(&received), &pointer, POINTER_MOTION).len(), 10_000);
}

#[test]
fn a_burst_larger_than_the_sockets_goes_out_as_fast_as_it_is_read() {
    let mut f = Fixture::new();
    let (mut peer, relay) = f.relayed_peer();
    let mut relays = vec![relay];
    let output = peer.client.create_resource::<wl_output::WlOutput, (), State>(&f.state.dh, 3, ()).unwrap();
    const EVENTS: usize = 100_000;
    for _ in 0..EVENTS { output.done(); }
    let mut received = 0;
    while received < 8 * EVENTS {
        f.turn(&mut relays, Instant::now());
        let part = drain_socket(&mut peer.socket).len();
        assert!(part > 0, "the rest waits in the compositor after {received} bytes");
        received += part;
        assert!(received == 8 * EVENTS || is_due(&relays[0].1), "nothing wakes the loop after {received} bytes");
    }
    assert_eq!(received, 8 * EVENTS);
}

/// Writes requests without a pause for half a second, and reads the answers.
fn flood(mut socket: UnixStream, requests: Vec<u8>) -> usize {
    let start = Instant::now();
    let mut written = 0;
    while start.elapsed() < Duration::from_millis(500) {
        match socket.write(&requests[written % requests.len()..]) {
            Ok(count) => written += count,
            Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock),
        }
        assert!(!read_all(&mut socket).1, "the busy client was disconnected");
    }
    written
}

/// The time that this thread has worked. A busy machine that lets it wait does not count.
fn worked() -> Duration {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// How long a second client waits for an answer, at the worst, while others flood the compositor.
fn worst_wait(kinds: &[&str]) {
    let mut f = Fixture::new();
    let (mut quiet, relay) = f.relayed_peer();
    let mut relays = vec![relay];
    let mut floods = Vec::new();
    for kind in kinds {
        let (busy, relay) = f.relayed_peer();
        relays.push(relay);
        let request = if *kind == "sync" { SYNC.to_vec() } else {
            let surface = busy.client.create_resource::<wl_surface::WlSurface, (), State>(&f.state.dh, 4, ()).unwrap();
            f.state.surfaces.insert(surface.id(), SurfaceData::new(surface.clone()));
            vec![surface.id().protocol_id(), 24 << 16 | 2, 0, 0, 1, 1]
        };
        let requests = bytes(&request).repeat(200);
        floods.push(std::thread::spawn(move || flood(busy.socket, requests)));
    }
    let most = relays.len() * MAX_BYTES / 12 + relays.len();
    let (mut worst, mut answers) = (Duration::ZERO, 0);
    while floods.iter().any(|flood| !flood.is_finished()) {
        quiet.socket.write_all(&bytes(&SYNC)).unwrap();
        let asked = worked();
        loop {
            let served = f.turn(&mut relays, Instant::now());
            assert!(served <= most, "one turn served {served} requests");
            if !drain_socket(&mut quiet.socket).is_empty() { break; }
        }
        worst = worst.max(worked() - asked);
        answers += 1;
    }
    let written: usize = floods.into_iter().map(|flood| flood.join().unwrap()).sum();
    println!("{kinds:?}: {answers} answers, the slowest after {worst:?}, beside {written} bytes of requests");
    assert!(answers > 10 && worst < Duration::from_millis(100), "{answers} answers, the slowest after {worst:?}");
}

/// Seventy-eight of these commits fit in one read.
#[test]
fn a_flood_of_costly_commits_is_cut_short_and_does_not_hold_up_another_client() {
    let mut f = Fixture::new();
    let (mut quiet, relay) = f.relayed_peer();
    let (mut busy, busy_relay) = f.relayed_peer();
    let mut relays = vec![relay, busy_relay];
    let requests = f.costly_commit(&busy).repeat(100);
    let (mut written, mut worst) = (0, Duration::ZERO);
    for turn in 0..30 {
        while let Ok(count) = busy.socket.write(&requests[written % requests.len()..]) { written += count; }
        quiet.socket.write_all(&bytes(&SYNC)).unwrap();
        let start = Instant::now();
        let served = f.turn(&mut relays, start);
        worst = worst.max(start.elapsed());
        assert!((1..=2 * PART / 16).contains(&served), "turn {turn} served {served} requests");
        assert!(!drain_socket(&mut quiet.socket).is_empty(), "no answer in turn {turn}");
        // What was read is served before anything more is, and then the client's socket wakes the loop.
        assert!(relays[1].1.wake() == Some(Duration::ZERO) || is_due(&relays[1].1), "nothing wakes the loop for the rest");
        drain_socket(&mut busy.socket);
    }
    println!("the longest of 30 turns took {worst:?}");
}

#[test]
fn a_flood_of_ordinary_requests_does_not_hold_up_another_client() {
    worst_wait(&["damage"]);
}

#[test]
fn a_flood_of_sync_does_not_hold_up_another_client() {
    worst_wait(&["sync"]);
}

#[test]
fn two_floods_at_once_do_not_hold_up_another_client() {
    worst_wait(&["damage", "sync"]);
}

#[test]
fn silent_clients_are_not_read_from() {
    let mut f = Fixture::new();
    let (mut asking, relay) = f.relayed_peer();
    let mut relays = vec![relay];
    let mut silent = Vec::new();
    let mut counts = Vec::new();
    for clients in [1, 200] {
        while relays.len() < clients {
            let (peer, relay) = f.relayed_peer();
            silent.push(peer);
            relays.push(relay);
        }
        f.turn(&mut relays, Instant::now());
        asking.socket.write_all(&bytes(&SYNC)).unwrap();
        let (before, start) = (READS.get(), Instant::now());
        assert_eq!(f.turn(&mut relays, start), 1);
        println!("{clients} clients: {} reads for a request, answered after {:?}", READS.get() - before, start.elapsed());
        counts.push(READS.get() - before);
        assert_eq!(drain_socket(&mut asking.socket).len(), 24);

        let before = READS.get();
        f.turn(&mut relays, Instant::now());
        assert_eq!(READS.get(), before, "nobody said anything");
    }
    assert_eq!(counts[0], counts[1]);
}

/// The first turn ends early with most of the requests still in the relay, and nothing more arrives.
#[test]
fn requests_left_from_a_turn_are_served_without_more_from_the_client() {
    let mut f = Fixture::new();
    let (mut busy, relay) = f.relayed_peer();
    let mut relays = vec![relay];
    let commit = f.costly_commit(&busy);
    let commits = MAX_BYTES / commit.len();
    busy.socket.write_all(&commit.repeat(commits)).unwrap();
    let mut served = f.turn(&mut relays, Instant::now());
    assert!(served < 3 * commits, "one turn served all of {served} requests");
    while served < 3 * commits {
        assert_eq!(relays[0].1.wake(), Some(Duration::ZERO));
        assert!(!is_due(&relays[0].1));
        let more = f.turn(&mut relays, Instant::now());
        assert!(more > 0, "{served} of {} requests were served", 3 * commits);
        served += more;
    }
    assert_eq!(relays[0].1.wake(), None);
}

/// The client's socket is full with a little left in the relay, and nothing in the library.
#[test]
fn events_left_from_a_turn_go_out_without_more_from_the_library() {
    let mut f = Fixture::new();
    let (mut peer, relay) = f.relayed_peer();
    let mut relays = vec![relay];
    let output = peer.client.create_resource::<wl_output::WlOutput, (), State>(&f.state.dh, 3, ()).unwrap();
    let mut sent = 0;
    while rustix::io::ioctl_fionread(&peer.socket).unwrap() == sent {
        for _ in 0..MAX_BYTES / 8 { output.done(); }
        sent += MAX_BYTES as u64;
        f.turn(&mut relays, Instant::now());
        assert!(sent < 8 << 20, "the client's socket has no limit");
    }
    let first = drain_socket(&mut peer.socket).len();
    f.turn(&mut relays, Instant::now());
    let rest = drain_socket(&mut peer.socket).len();
    assert_eq!((first + rest) as u64, sent);
    assert!((1..=MAX_BYTES).contains(&rest));
}
