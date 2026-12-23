use super::{Paint, State};
use crate::config::Shot;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `YYYY-MM-DD-HHMMSS-mmm` in UTC.
fn stamp(since_epoch: Duration) -> String {
    let seconds = since_epoch.as_secs();
    let (days, time) = (seconds / 86400, seconds % 86400);
    let shifted = days + 719_468;
    let era_day = shifted % 146_097;
    let era_year = (era_day - era_day / 1460 + era_day / 36524 - era_day / 146_096) / 365;
    let year_day = era_day - (365 * era_year + era_year / 4 - era_year / 100);
    let march_month = (5 * year_day + 2) / 153;
    let day = year_day - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 { march_month + 3 } else { march_month - 9 };
    let year = era_year + shifted / 146_097 * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}-{:02}{:02}{:02}-{:03}", time / 3600, time / 60 % 60, time % 60, since_epoch.subsec_millis())
}

/// The picture being written. It is finished before the session is gone.
#[derive(Default)]
pub(super) struct Writing(pub(super) Option<JoinHandle<Option<PathBuf>>>);

impl Drop for Writing {
    fn drop(&mut self) {
        if self.0.take().is_some_and(|writer| writer.join().is_err()) {
            eprintln!("TINYLAND_ACTION_FAILED the screenshot was not written");
        }
    }
}

impl State {
    /// Writes what the output last showed, or the focused window's part of it, to a new picture in the user's home.
    pub(super) fn screenshot(&mut self, shot: Shot) -> Result<(), String> {
        let writing = self.desktop.as_ref().and_then(|desktop| desktop.screenshot.0.as_ref());
        if writing.is_some_and(|writer| !writer.is_finished()) {
            return Err("the last screenshot is still being written".into());
        }
        let home = std::env::var_os("HOME").filter(|home| !home.is_empty()).ok_or("HOME is not set")?;
        let writer = self.screenshot_into(Path::new(&home), shot)?;
        if let Some(desktop) = &mut self.desktop {
            desktop.screenshot = Writing(Some(writer));
        }
        Ok(())
    }

    /// The picture is encoded and written on its own thread, so that no frame waits for it.
    pub(super) fn screenshot_into(&self, dir: &Path, shot: Shot) -> Result<JoinHandle<Option<PathBuf>>, String> {
        let (pixels, width) = self.presented(shot)?;
        let name = format!("screenshot-{}.png", stamp(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()));
        let (path, partial) = (dir.join(&name), dir.join(format!(".{name}.part")));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)
            .map_err(|error| format!("{}: {error}", partial.display()))?;
        let unwritten = partial.clone();
        let writer = std::thread::Builder::new().spawn(move || {
            let written = file.write_all(&crate::png::encode(&pixels, width)).and_then(|()| std::fs::rename(&partial, &path));
            if let Err(error) = written {
                eprintln!("TINYLAND_ACTION_FAILED {}: {error}", path.display());
                let _ = std::fs::remove_file(&partial);
                return None;
            }
            eprintln!("TINYLAND_SCREENSHOT {}", path.display());
            Some(path)
        });
        writer.map_err(|error| {
            let _ = std::fs::remove_file(&unwritten);
            format!("screenshot thread: {error}")
        })
    }

    fn presented(&self, shot: Shot) -> Result<(Vec<u8>, u32), String> {
        let (width, height) = self.out_size;
        let scene = self.last_scene.as_ref().ok_or("nothing has been shown yet")?;
        let (x0, y0, x1, y1) = match shot {
            Shot::Output => (0, 0, width, height),
            Shot::Window => {
                let window = Paint::Surface(self.active_surface().ok_or("no focused window")?);
                let item = scene.iter().find(|item| item.paint == window).ok_or("the focused window is not on the output")?;
                crate::damage::clip(item.extent(), width, height).ok_or("the focused window is not on the output")?
            }
        };
        let row = |y: u32| (y as usize * width as usize + x0 as usize) * 4;
        let pixels = (y0..y1).flat_map(|y| &self.framebuffer[row(y)..][..(x1 - x0) as usize * 4]).copied().collect();
        Ok((pixels, x1 - x0))
    }
}

#[cfg(test)]
mod tests {
    use super::stamp;
    use std::time::Duration;

    #[test]
    fn names_carry_the_date_and_time() {
        for (seconds, expected) in [
            (0, "1970-01-01-000000-007"),
            (951_782_399, "2000-02-28-235959-007"),
            (951_782_400, "2000-02-29-000000-007"),
            (1_735_689_599, "2024-12-31-235959-007"),
            (4_107_542_400, "2100-03-01-000000-007"),
        ] {
            assert_eq!(stamp(Duration::from_millis(seconds * 1000 + 7)), expected);
        }
    }
}
