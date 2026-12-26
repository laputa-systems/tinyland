//! Lines on standard error that can neither end nor hold up the session.
//!
//! The standard `eprintln!` panics when the disk with the log is full or nobody reads the pipe any more, and it waits when
//! the reader is stuck. This one takes its place in every module of the crate and drops the line instead.

use rustix::event::{poll, PollFd, PollFlags};
use rustix::time::Timespec;
use std::os::fd::AsFd;

/// A pipe that is ready for writing has room for this much, so a longer line could still wait.
const MAX_LINE: usize = 4096;

macro_rules! eprintln {
    ($($message:tt)*) => { $crate::diagnostics::line(format_args!($($message)*)) };
}

pub(crate) fn line(message: std::fmt::Arguments<'_>) {
    // The test harness collects what the standard macro prints.
    if cfg!(test) { std::eprintln!("{message}"); } else { write_line(std::io::stderr(), message); }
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
