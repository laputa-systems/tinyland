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
const OPEN_TO_ANYONE: &str = "the unlock-check accepts an empty password, so anyone could unlock the session: set a password first";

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

enum Stage {
    /// The output may still show what it did before.
    Covering,
    /// The output shows the lock, and the check is asked whether an empty password would open it.
    Asking { child: Child, until: Instant },
    Held,
}

/// A marker that is not written, so that a compositor started after a crash would come back unlocked.
struct Unmarked {
    error: String,
    retry: Instant,
}

/// A locked desktop: nothing of a client is shown and no client gets input until a password is accepted.
pub(super) struct Lock {
    typed: Password,
    check: Option<(Child, Instant)>,
    refused: Option<Instant>,
    stage: Stage,
    unmarked: Option<Unmarked>,
}

impl Lock {
    pub(super) fn new() -> Self {
        Lock { typed: Password::new(), check: None, refused: None, stage: Stage::Covering, unmarked: None }
    }

    /// Why the session would come back unlocked if the compositor were killed.
    pub(super) fn error(&self) -> Option<&str> {
        self.unmarked.as_ref().map(|unmarked| unmarked.error.as_str())
    }

    /// Whether the output shows nothing but the lock.
    pub(super) fn covers(&self) -> bool {
        !matches!(self.stage, Stage::Covering)
    }

    pub(super) fn checking(&self) -> bool {
        self.check.is_some() || matches!(self.stage, Stage::Asking { .. })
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
        self.hide_session();
        Ok(())
    }

    /// Hides the session behind a lock. It counts as locked once the output shows that.
    pub(super) fn hide_session(&mut self) {
        #[cfg(feature = "cua-qualification")]
        self.cancel_agent_input();
        self.release_input();
        if let Some(focused) = self.active_surface() {
            let serial = self.next_serial();
            self.dismiss_popups(&focused);
            self.leave_keyboard(&focused, serial);
        }
        if let Some(desktop) = &mut self.desktop {
            desktop.lock = Some(Lock::new());
        }
        #[cfg(feature = "cua-qualification")]
        self.sync_discovery();
        self.mark_locked(Instant::now());
        self.close_launchers();
        self.refocus_pointer();
        self.pending_present = true;
        if self.suspended || self.dark {
            self.lock_covers();
        }
    }

    fn mark_locked(&mut self, now: Instant) {
        let Some(desktop) = &mut self.desktop else { return };
        let (Some(lock), Some(marker)) = (&mut desktop.lock, &desktop.lock_marker) else { return };
        let failed = std::fs::write(marker, b"").err().map(|error| format!("lock marker {}: {error}", marker.display()));
        if let Some(error) = failed.as_deref().filter(|error| lock.error() != Some(error)) {
            eprintln!("{error}");
        }
        lock.unmarked = failed.map(|error| Unmarked { error, retry: now + RETRY_DELAY });
    }

    /// Called when the output shows the frame composed last.
    pub(super) fn frame_shown(&mut self) {
        if self.framebuffer_locked {
            self.lock_covers();
        }
    }

    pub(super) fn lock_covers(&mut self) {
        let Some(desktop) = &mut self.desktop else { return };
        let Some(lock) = desktop.lock.as_mut().filter(|lock| !lock.covers()) else { return };
        eprintln!("TINYLAND_LOCKED");
        match start_check(&desktop.config.unlock_check, &Password::new()) {
            Ok(child) => lock.stage = Stage::Asking { child, until: Instant::now() + CHECK_LIMIT },
            Err(error) => {
                eprintln!("TINYLAND_UNLOCK_CHECK {error}");
                self.hold_lock();
            }
        }
    }

    fn hold_lock(&mut self) {
        if let Some(lock) = self.desktop.as_mut().and_then(|desktop| desktop.lock.as_mut()) {
            lock.stage = Stage::Held;
        }
        self.answer_lock(Ok(()));
    }

    /// Whether a request to lock can be answered: the session is locked for good, or not any more.
    pub(super) fn lock_settled(&self) -> bool {
        let lock = self.desktop.as_ref().and_then(|desktop| desktop.lock.as_ref());
        lock.is_none_or(|lock| matches!(lock.stage, Stage::Held))
    }

    fn unlock(&mut self) {
        self.answer_lock(Ok(()));
        let Some(desktop) = &mut self.desktop else { return };
        if let Some(Lock { stage: Stage::Asking { child, .. }, .. }) = desktop.lock.take() {
            desktop.children.abandon(child);
        }
        desktop.last_input = since_boot();
        if let Some(marker) = &desktop.lock_marker {
            if let Err(error) = std::fs::remove_file(marker).or_else(ignore_missing) {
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

    /// Acts on the answer about an empty password. Without one in time, or with a broken check, the session stays locked.
    fn service_empty_check(&mut self, now: Instant) {
        let Some(desktop) = &mut self.desktop else { return };
        let Some(Lock { stage, .. }) = &mut desktop.lock else { return };
        let Stage::Asking { child, until } = stage else { return };
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                eprintln!("TINYLAND_ACTION_FAILED {OPEN_TO_ANYONE}");
                *stage = Stage::Held;
                self.answer_lock(Err(OPEN_TO_ANYONE));
                return self.unlock();
            }
            Ok(Some(_)) => {}
            Ok(None) if now < *until => return,
            Ok(None) => {
                eprintln!("TINYLAND_UNLOCK_CHECK timed out");
                if let Stage::Asking { child, .. } = std::mem::replace(stage, Stage::Held) {
                    desktop.children.abandon(child);
                }
            }
            Err(error) => eprintln!("TINYLAND_UNLOCK_CHECK {error}"),
        }
        self.hold_lock();
    }

    /// Locks an idle session and acts on finished checks.
    pub(super) fn service_lock(&mut self, now: Instant, since_boot: Duration) {
        if self.lock_at().is_some_and(|at| at <= since_boot) {
            if let Err(error) = self.lock() {
                eprintln!("TINYLAND_ACTION_FAILED {error}");
                if let Some(desktop) = &mut self.desktop {
                    desktop.last_input = since_boot;
                }
            }
        }
        let unmarked = self.desktop.as_ref().and_then(|desktop| desktop.lock.as_ref()?.unmarked.as_ref());
        if unmarked.is_some_and(|unmarked| now >= unmarked.retry) {
            self.mark_locked(now);
        }
        self.service_empty_check(now);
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

    /// When an idle session is to be locked, counted from the start of the machine.
    pub(super) fn lock_at(&self) -> Option<Duration> {
        let desktop = self.desktop.as_ref().filter(|desktop| desktop.lock.is_none())?;
        Some(desktop.last_input + desktop.config.lock_after?)
    }

    pub(super) fn lock_wake(&self, now: Instant) -> Option<Duration> {
        let lock = self.desktop.as_ref()?.lock.as_ref()?;
        if lock.checking() {
            return Some(CHECK_WAKE);
        }
        lock.unmarked.as_ref().map(|unmarked| unmarked.retry.saturating_duration_since(now))
    }
}

fn ignore_missing(error: std::io::Error) -> std::io::Result<()> {
    if error.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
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
    super::program::restore_descriptor_limit(&child);
    if let Some(mut input) = child.stdin.take() {
        // A check that does not read is judged by how it exits.
        let _ = input.write_all(&password.0);
    }
    Ok(child)
}
