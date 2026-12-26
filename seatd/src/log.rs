use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Silent = 0,
    Error = 1,
    Info = 2,
    Debug = 3,
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn emit(level: Level, file: &str, line: u32, msg: std::fmt::Arguments) {
    if level as u8 <= LEVEL.load(Ordering::Relaxed) && level != Level::Silent {
        let tag = match level {
            Level::Error => "error",
            Level::Info => "info",
            Level::Debug => "debug",
            Level::Silent => "silent",
        };
        let text = format!("[{tag}] [{file}:{line}] {msg}");
        // The test harness collects what the standard macro prints.
        if cfg!(test) { eprintln!("{text}") } else { write_line(std::io::stderr().as_fd(), text) }
    }
}

/// A pipe that is ready for writing has room for this much, so a longer line could still wait.
const MAX_LINE: usize = 4096;

/// Drops a line that can't be written at once. The standard macro panics when the disk with the log is full or its reader
/// is gone, and waits when the reader is stuck, and either would end or freeze every session on the seat.
fn write_line(out: BorrowedFd<'_>, text: String) {
    let mut bytes = text.into_bytes();
    bytes.truncate(MAX_LINE - 1);
    bytes.push(b'\n');
    let mut ready = libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
    // SAFETY: `ready` is one live pollfd, and `bytes` outlives the write of its own length.
    unsafe {
        if libc::poll(&mut ready, 1, 0) == 1 && ready.revents & libc::POLLOUT != 0 {
            libc::write(ready.fd, bytes.as_ptr().cast(), bytes.len());
        }
    }
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::log::emit($crate::log::Level::Error, file!(), line!(), format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::log::emit($crate::log::Level::Info, file!(), line!(), format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::log::emit($crate::log::Level::Debug, file!(), line!(), format_args!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_line_that_cannot_be_written_is_dropped() {
        let full = std::fs::File::options().write(true).open("/dev/full").unwrap();
        write_line(full.as_fd(), "full disk".into());
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        write_line(writer.as_fd(), "no reader".into());

        let (mut reader, writer) = std::io::pipe().unwrap();
        write_line(writer.as_fd(), "first".into());
        for _ in 0..100 { write_line(writer.as_fd(), "x".repeat(2 * MAX_LINE)); }
        drop(writer);
        let mut text = String::new();
        reader.read_to_string(&mut text).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "first");
        assert!(text.ends_with('\n') && (2..100).contains(&lines.len()), "{} lines", lines.len());
        assert!(lines[1..].iter().all(|line| line.len() == MAX_LINE - 1), "no line is cut in two");
    }
}
