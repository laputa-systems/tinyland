use super::desktop::Drawn;
use super::State;
use crate::positioner::Rect;
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const MAX_PASSWORD_BYTES: usize = 256;
const CHECK_LIMIT: Duration = Duration::from_secs(10);
/// How often a running check is looked at, since its end wakes nothing.
const CHECK_WAKE: Duration = Duration::from_millis(20);
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// How long locking waits to learn that an empty password would unlock.
const EMPTY_CHECK_LIMIT: Duration = Duration::from_secs(1);

const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;
const KEY_ENTER: u16 = 28;
const KEY_KPENTER: u16 = 96;

const CURTAIN: [u8; 3] = [0x20, 0x1c, 0x1a];
const TYPING: [u8; 3] = [0xc1, 0xa1, 0x81];
const CHECKING: [u8; 3] = [0x8b, 0xcb, 0xeb];
const REFUSED: [u8; 3] = [0x6a, 0x61, 0xbf];
const MARKS: i32 = 16;
const MARK: i32 = 8;

/// The typed password. Its bytes are overwritten before the memory is given back.
struct Password(Vec<u8>);

impl Password {
    fn new() -> Self {
        Password(Vec::with_capacity(MAX_PASSWORD_BYTES))
    }

    fn push(&mut self, text: &str) {
        if self.0.len() + text.len() <= MAX_PASSWORD_BYTES {
            self.0.extend_from_slice(text.as_bytes());
        }
    }

    fn pop(&mut self) {
        while self.0.pop().is_some_and(|byte| byte & 0xc0 == 0x80) {}
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

/// A locked desktop: nothing of a client is shown and no client gets input until a password is accepted.
pub(super) struct Lock {
    typed: Password,
    check: Option<(Child, Instant)>,
    refused: Option<Instant>,
}

impl Lock {
    pub(super) fn new() -> Self {
        Lock { typed: Password::new(), check: None, refused: None }
    }

    #[cfg(test)]
    pub(super) fn checking(&self) -> bool {
        self.check.is_some()
    }

    /// A box in the middle of an empty output, with a mark for each character typed.
    pub(super) fn drawing(&self, output: (u32, u32)) -> Vec<Drawn> {
        let (width, height) = (output.0 as i32, output.1 as i32);
        let middle = |(w, h): (i32, i32)| Rect { x: (width - w) / 2, y: (height - h) / 2, width: w, height: h };
        let color = match self.check {
            Some(_) => CHECKING,
            None if self.refused.is_some() && self.typed.0.is_empty() => REFUSED,
            None => TYPING,
        };
        let inside = (2 * MARK * (MARKS + 1), 5 * MARK);
        let marks = String::from_utf8_lossy(&self.typed.0).chars().count().min(MARKS as usize) as i32;
        let row = middle((MARK * (2 * marks - 1), MARK));
        [
            (Rect { x: 0, y: 0, width, height }, CURTAIN),
            (middle((inside.0 + 4, inside.1 + 4)), color),
            (middle(inside), CURTAIN),
        ]
        .into_iter()
        .chain((0..marks).map(|index| (Rect { x: row.x + 2 * MARK * index, width: MARK, ..row }, color)))
        .map(|(rect, color)| Drawn::Fill { rect, color })
        .collect()
    }
}

impl State {
    pub(super) fn locked(&self) -> bool {
        self.desktop.as_ref().is_some_and(|desktop| desktop.lock.is_some())
    }

    pub(super) fn lock(&mut self) -> Result<(), String> {
        let Some(desktop) = &self.desktop else { return Err("not a desktop session".into()) };
        if desktop.lock.is_some() {
            return Ok(());
        }
        if desktop.config.unlock_check.is_empty() {
            return Err("no unlock-check is set, so nothing could unlock the session".into());
        }
        if self.opens_without_password() {
            return Err("the unlock-check accepts an empty password, so anyone could unlock the session: set a password first".into());
        }
        let Some(desktop) = &self.desktop else { return Ok(()) };
        if let Some(marker) = &desktop.lock_marker {
            // A session that cannot be locked again after a crash is still better locked now.
            if let Err(error) = std::fs::write(marker, b"") {
                eprintln!("lock marker {}: {error}", marker.display());
            }
        }
        self.release_input();
        if let Some(focused) = self.active_surface() {
            let serial = self.next_serial();
            self.dismiss_popups(&focused);
            self.leave_keyboard(&focused, serial);
        }
        if let Some(desktop) = &mut self.desktop {
            desktop.lock = Some(Lock::new());
        }
        self.refocus_pointer();
        self.pending_present = true;
        eprintln!("TINYLAND_LOCKED");
        Ok(())
    }

    /// Asks the check about an empty password. Without an answer in time, or with a broken check, the session is locked.
    fn opens_without_password(&mut self) -> bool {
        let Some(desktop) = &mut self.desktop else { return false };
        let mut child = match start_check(&desktop.config.unlock_check, &Password::new()) {
            Ok(child) => child,
            Err(error) => {
                eprintln!("TINYLAND_UNLOCK_CHECK {error}");
                return false;
            }
        };
        let deadline = Instant::now() + EMPTY_CHECK_LIMIT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Ok(None) => {
                    desktop.children.abandon(child);
                    return false;
                }
                Err(error) => {
                    eprintln!("TINYLAND_UNLOCK_CHECK {error}");
                    return false;
                }
            }
        }
    }

    fn unlock(&mut self) {
        let Some(desktop) = &mut self.desktop else { return };
        desktop.lock = None;
        desktop.last_input = since_boot();
        if let Some(marker) = &desktop.lock_marker {
            if let Err(error) = std::fs::remove_file(marker) {
                eprintln!("lock marker {}: {error}", marker.display());
            }
        }
        if let Some(focused) = self.active_surface() {
            let serial = self.next_serial();
            self.enter_keyboard(&focused, serial);
        }
        self.send_selection();
        self.refocus_pointer();
        self.pending_present = true;
        eprintln!("TINYLAND_UNLOCKED");
    }

    /// Takes a key pressed while the session is locked.
    pub(super) fn type_password(&mut self, code: u16) {
        let text = self.keyboard.key_utf8(u32::from(code) + 8);
        let Some(desktop) = &mut self.desktop else { return };
        let Some(lock) = desktop.lock.as_mut().filter(|lock| lock.check.is_none()) else { return };
        match code {
            KEY_ENTER | KEY_KPENTER => {
                if lock.refused.is_some_and(|since| since.elapsed() < RETRY_DELAY) {
                    return;
                }
                let password = std::mem::replace(&mut lock.typed, Password::new());
                match start_check(&desktop.config.unlock_check, &password) {
                    Ok(child) => lock.check = Some((child, Instant::now() + CHECK_LIMIT)),
                    Err(error) => {
                        eprintln!("TINYLAND_UNLOCK_CHECK {error}");
                        lock.refused = Some(Instant::now());
                    }
                }
            }
            KEY_ESC => lock.typed = Password::new(),
            KEY_BACKSPACE => lock.typed.pop(),
            _ if text.is_empty() || text.chars().any(char::is_control) => return,
            _ => lock.typed.push(&text),
        }
        self.pending_present = true;
    }

    /// Locks an idle session and acts on a finished password check.
    pub(super) fn service_lock(&mut self, now: Instant, since_boot: Duration) {
        if self.idle_left(since_boot) == Some(Duration::ZERO) {
            if let Err(error) = self.lock() {
                eprintln!("TINYLAND_ACTION_FAILED {error}");
                if let Some(desktop) = &mut self.desktop {
                    desktop.last_input = since_boot;
                }
            }
        }
        let Some(desktop) = &mut self.desktop else { return };
        let Some(lock) = &mut desktop.lock else { return };
        let Some((child, deadline)) = &mut lock.check else { return };
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return self.unlock(),
            Ok(None) if now < *deadline => return,
            Ok(Some(status)) => eprintln!("TINYLAND_UNLOCK_CHECK {status}"),
            Ok(None) => {
                eprintln!("TINYLAND_UNLOCK_CHECK timed out");
                if let Some((child, _)) = lock.check.take() {
                    desktop.children.abandon(child);
                }
            }
            Err(error) => eprintln!("TINYLAND_UNLOCK_CHECK {error}"),
        }
        lock.check = None;
        lock.refused = Some(now);
        self.pending_present = true;
    }

    fn idle_left(&self, since_boot: Duration) -> Option<Duration> {
        let desktop = self.desktop.as_ref().filter(|desktop| desktop.lock.is_none())?;
        Some((desktop.last_input + desktop.config.lock_after?).saturating_sub(since_boot))
    }

    pub(super) fn lock_wake(&self) -> Option<Duration> {
        let checking = self.desktop.as_ref()?.lock.as_ref().is_some_and(|lock| lock.check.is_some());
        if checking { Some(CHECK_WAKE) } else { self.idle_left(since_boot()) }
    }
}

/// The time since boot, which unlike `Instant` goes on while the machine sleeps.
pub(super) fn since_boot() -> Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    Duration::new(now.tv_sec.unsigned_abs(), now.tv_nsec as u32)
}

/// Runs the check with the password as its whole standard input.
fn start_check(command: &[String], password: &Password) -> Result<Child, String> {
    let (program, arguments) = command.split_first().ok_or("no unlock-check is set")?;
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    if let Some(mut input) = child.stdin.take() {
        // A check that does not read is judged by how it exits.
        let _ = input.write_all(&password.0);
    }
    Ok(child)
}
