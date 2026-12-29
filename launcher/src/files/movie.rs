use super::image::Image;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const FRAME_LIMIT: usize = 225;

pub(super) fn video(path: &Path) -> bool {
    matches!(path.extension().and_then(|s| s.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "mpeg" | "mpg"))
}

struct Player(Child);

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Pipe<'a> {
    output: ChildStdout,
    cancelled: &'a dyn Fn() -> bool,
    deadline: Instant,
}

impl Read for Pipe<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        loop {
            if (self.cancelled)() { return Err(io::Error::other("Preview cancelled")); }
            if Instant::now() >= self.deadline { return Err(io::Error::other("Player timeout")); }
            let mut fds = [PollFd::new(&self.output, PollFlags::IN)];
            if poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 100_000_000 }))? != 0 {
                return self.output.read(bytes);
            }
        }
    }
}

pub(super) fn decode(
    player: &Path, path: &Path, full: bool, cancelled: impl Fn() -> bool,
    mut emit: impl FnMut(Image) -> bool,
) -> io::Result<Option<Image>> {
    if !path.symlink_metadata()?.is_file() || !path.is_absolute() || !player.is_absolute() {
        return Err(io::Error::other("Expected a local movie and absolute player path"));
    }
    let (command, width, height) = if full { ("preview", 512, 512) } else { ("thumbnail", 144, 88) };
    let mut child = Player(Command::new(player)
        .args([command, "--width", &width.to_string(), "--height", &height.to_string(), "--"])
        .arg(path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?);
    let output = child.0.stdout.take().expect("piped output");
    let deadline = Instant::now() + Duration::from_secs(if full { 25 } else { 6 });
    let mut stream = BufReader::new(Pipe { output, cancelled: &cancelled, deadline });
    let mut still = None;
    for count in 1..=FRAME_LIMIT {
        let image = frame(&mut stream, width, height)?;
        if full {
            if !emit(image) { return Err(io::Error::other("Preview stopped")); }
        } else {
            still = Some(image);
        }
        if stream.fill_buf()?.is_empty() { break; }
        if !full || count == FRAME_LIMIT { return Err(io::Error::other("Too many frames")); }
    }
    while !cancelled() && Instant::now() < deadline {
        if let Some(status) = child.0.try_wait()? {
            return if status.success() { Ok(still) } else { Err(io::Error::other("Player failed")) };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::other("Preview stopped"))
}

fn frame(input: &mut impl BufRead, width_limit: usize, height_limit: usize) -> io::Result<Image> {
    let mut header = String::new();
    let mut bounded = input.by_ref().take(40);
    for _ in 0..3 { bounded.read_line(&mut header)?; }
    let invalid = || io::Error::other("Invalid Player frame");
    let dimensions = header.strip_prefix("P6\n").and_then(|h| h.strip_suffix("\n255\n")).ok_or_else(invalid)?;
    let (w, h) = dimensions.split_once(' ').ok_or_else(invalid)?;
    let width = w.parse::<usize>().map_err(|_| invalid())?;
    let height = h.parse::<usize>().map_err(|_| invalid())?;
    if !(1..=width_limit).contains(&width) || !(1..=height_limit).contains(&height) {
        return Err(invalid());
    }
    let mut rgb = vec![0; width * height * 3];
    input.read_exact(&mut rgb)?;
    let mut rgba = Vec::with_capacity(width * height * 4);
    for pixel in rgb.chunks_exact(3) {
        rgba.extend_from_slice(pixel);
        rgba.push(255);
    }
    Ok(Image { width, height, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ppm_frames_are_exact_and_bounded() {
        let mut stream = &b"P6\n1 1\n255\n\n\0 P6\n1 1\n255\nabc"[..];
        assert_eq!(frame(&mut stream, 1, 1).unwrap().rgba, [10, 0, 32, 255]);
        assert_eq!(frame(&mut stream, 1, 1).unwrap().rgba, [97, 98, 99, 255]);
        for invalid in ["P6\n1 1\n255\nab", "P6\n0 0\n255\n", "P6\n1 1\n256\nabc", "P6\n513 1\n255\n", "P6\n18446744073709551615 2\n255\n"] {
            assert!(frame(&mut invalid.as_bytes(), 512, 512).is_err());
        }
    }
}
