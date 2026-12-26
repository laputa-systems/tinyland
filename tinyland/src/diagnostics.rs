//! Lines on standard error that can neither end nor hold up the session.
//!
//! The standard `eprintln!` panics when the disk with the log is full or nobody reads the pipe any more, and it waits when
//! the reader is stuck. This one takes its place in every module of the crate and drops the line instead.

use rustix::event::{poll, PollFd, PollFlags};
use rustix::fs::{FileType, Mode, OFlags};
use rustix::time::Timespec;
use std::io::IsTerminal;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::OnceLock;

/// A pipe that is ready for writing has room for this much, so a longer line could still wait.
const MAX_LINE: usize = 4096;

#[macro_export]
macro_rules! eprintln {
    ($($message:tt)*) => { $crate::diagnostics::line(format_args!($($message)*)) };
}

pub fn line(message: std::fmt::Arguments<'_>) {
    static OWN: OnceLock<Option<OwnedFd>> = OnceLock::new();
    // The test harness collects what the standard macro prints.
    if cfg!(test) { return std::eprintln!("{message}"); }
    match OWN.get_or_init(|| reopen(std::io::stderr().as_fd())) {
        Some(own) => write_line(own, message),
        None => write_line(std::io::stderr(), message),
    }
}

/// Opens a terminal or a pipe a second time, so that a write to it never waits. A terminal is ready while it has any room at
/// all, and another program can take the room in a pipe first. The descriptor itself stays as it is, because the programs of
/// the session share it. A regular file opened again would start at its beginning, and a socket can't be opened.
fn reopen(out: BorrowedFd<'_>) -> Option<OwnedFd> {
    let pipe = rustix::fs::fstat(out).is_ok_and(|file| FileType::from_raw_mode(file.st_mode) == FileType::Fifo);
    if !pipe && !out.is_terminal() { return None; }
    let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    rustix::fs::open(format!("/proc/self/fd/{}", out.as_raw_fd()), flags, Mode::empty()).ok()
}

fn write_line(out: impl AsFd, message: std::fmt::Arguments<'_>) {
    let mut bytes = message.to_string().into_bytes();
    bytes.truncate(MAX_LINE - 1);
    bytes.push(b'\n');
    let mut ready = [PollFd::new(&out, PollFlags::OUT)];
    let now = Timespec { tv_sec: 0, tv_nsec: 0 };
    if poll(&mut ready, Some(&now)).is_ok() && ready[0].revents().contains(PollFlags::OUT) {
        let _ = rustix::io::write(&out, &bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};

    #[test]
    fn a_line_that_cannot_be_written_is_dropped() {
        write_line(File::options().write(true).open("/dev/full").unwrap(), format_args!("full disk"));
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        drop(reader);
        write_line(writer, format_args!("no reader"));

        let (reader, writer) = rustix::pipe::pipe().unwrap();
        write_line(&writer, format_args!("frame {}", 1));
        // Whole lines fill the pipe, then further ones are dropped although the pipe is a blocking one.
        for _ in 0..100 { write_line(&writer, format_args!("{}", "x".repeat(2 * MAX_LINE))); }
        drop(writer);
        let mut text = String::new();
        File::from(reader).read_to_string(&mut text).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "frame 1");
        assert!(text.ends_with('\n') && (2..100).contains(&lines.len()), "{} lines", lines.len());
        assert!(lines[1..].iter().all(|line| line.len() == MAX_LINE - 1), "no line is cut in two");
    }

    #[test]
    fn a_line_does_not_wait_for_a_terminal_that_nobody_reads() {
        use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
        let primary = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&primary).unwrap();
        unlockpt(&primary).unwrap();
        let name = ptsname(&primary, Vec::new()).unwrap();
        let terminal = rustix::fs::open(name, OFlags::RDWR | OFlags::NOCTTY, Mode::empty()).unwrap();
        let shared = terminal.try_clone().unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let own = reopen(terminal.as_fd());
            for number in 0..5000 { write_line(own.as_ref().unwrap_or(&terminal), format_args!("{number} {}", "x".repeat(95))); }
            done.send(()).unwrap();
        });
        finished.recv_timeout(std::time::Duration::from_secs(10)).expect("a line waited");
        assert!(!rustix::fs::fcntl_getfl(&shared).unwrap().contains(OFlags::NONBLOCK), "other programs still wait");
        let mut start = [0; 5];
        File::from(primary).read_exact(&mut start).unwrap();
        assert_eq!(&start, b"0 xxx");
    }

    #[test]
    fn only_terminals_and_pipes_are_opened_again() {
        let (_reader, writer) = rustix::pipe::pipe().unwrap();
        let own = reopen(writer.as_fd()).unwrap();
        assert!(rustix::fs::fcntl_getfl(&own).unwrap().contains(OFlags::NONBLOCK));
        assert!(!rustix::fs::fcntl_getfl(&writer).unwrap().contains(OFlags::NONBLOCK));
        assert!(reopen(tempfile::tempfile().unwrap().as_fd()).is_none());
        assert!(reopen(std::os::unix::net::UnixStream::pair().unwrap().0.as_fd()).is_none());
    }

    #[test]
    fn a_line_goes_to_an_ordinary_file_as_it_is() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"before\n").unwrap();
        write_line(&file, format_args!("TINYLAND_PRESENTED sequence={}", 7));
        std::io::Seek::rewind(&mut file).unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "before\nTINYLAND_PRESENTED sequence=7\n");
    }
}
