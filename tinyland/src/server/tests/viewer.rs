use super::*;
use crate::server::remote::Transport;
use std::time::Duration;
use tinyland_remote::{write_host, HostMessage, Size};

/// A pipe that neither side waits for.
fn pipe() -> (File, File) {
    let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    (reader.into(), writer.into())
}

fn drain_file(file: &mut File) -> usize {
    let mut bytes = Vec::new();
    assert_eq!(file.read_to_end(&mut bytes).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    bytes.len()
}

#[test]
fn a_viewer_that_sends_slowly_has_time_as_long_as_it_sends() {
    let mut f = Fixture::with_output((8, 4));
    let size = Size::new(8, 4).unwrap();
    let (input, mut viewer) = pipe();
    let mut transport = Transport::over(input, File::open("/dev/null").unwrap());
    let mut message = Vec::new();
    let text = "clipboard".repeat(1000);
    write_host(&mut message, &HostMessage::Clipboard { source: 1, text: text.clone() }).unwrap();
    let mut last = None;
    for part in message.chunks(message.len().div_ceil(4)) {
        assert!(f.state.selection.host.is_none());
        std::thread::sleep(Duration::from_millis(2));
        viewer.write_all(part).unwrap();
        transport.read(&mut f.state, size).unwrap();
        let (deadline, _) = transport.deadlines();
        assert!(deadline.is_none() || deadline > last, "the time runs from the first part");
        last = deadline;
    }
    assert_eq!(last, None, "nothing is missing any more");
    assert_eq!(f.state.selection.host.as_ref().map(|held| &*held.bytes), Some(text.as_bytes()));
}

/// Makes a client show a cursor whose image is larger than what a pipe holds.
fn show_large_cursor(f: &mut Fixture) {
    let pointer = f.pointer_seat();
    mapped_toplevel(f, 1);
    f.move_pointer(5.0, 2.0);
    let cursor = f.surface();
    let serial = f.state.pointer.enter_serial;
    f.request(&pointer, 0, &[serial, cursor.id().protocol_id(), 0, 0]);
    f.show(&cursor, 256, 256, 7);
}

#[test]
fn a_viewer_that_reads_slowly_has_time_as_long_as_it_reads() {
    let mut f = Fixture::with_output((8, 4));
    show_large_cursor(&mut f);
    let (mut viewer, output) = pipe();
    let mut transport = Transport::over(File::open("/dev/null").unwrap(), output);
    transport.queue_cursor(&f.state).unwrap();
    let mut last = transport.deadlines().1;
    assert!(last.is_some());
    let mut received = 0;
    loop {
        std::thread::sleep(Duration::from_millis(2));
        transport.write().unwrap();
        let (_, deadline) = transport.deadlines();
        if deadline.is_none() { break; }
        assert!(deadline > last, "the time runs from the first part");
        last = deadline;
        received += drain_file(&mut viewer);
    }
    assert!(transport.sent().is_empty());
    assert_eq!(received + drain_file(&mut viewer), 9 + 16 + 256 * 256 * 4);
}

#[test]
fn a_viewer_that_stops_reading_after_a_frame_is_still_given_up() {
    let mut f = Fixture::with_output((8, 4));
    let size = Size::new(8, 4).unwrap();
    let (_viewer, output) = pipe();
    let mut transport = Transport::over(File::open("/dev/null").unwrap(), output);
    transport.queue_frame(&mut f.state, size).unwrap();
    transport.write().unwrap();
    show_large_cursor(&mut f);
    transport.queue_cursor(&f.state).unwrap();
    transport.write().unwrap();
    assert!(!transport.sent().is_empty(), "the cursor waits for the viewer");
    transport.handle(&mut f.state, size, HostMessage::Presented { serial: 1 }).unwrap();
    assert!(transport.deadlines().1.is_some(), "nothing would end the wait");
}
