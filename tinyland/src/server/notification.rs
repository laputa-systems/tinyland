use super::State;
use crate::layout::Kind;
use std::time::{Duration, Instant};

const MAX_TEXT_BYTES: usize = 256;
const NOT_SAVED: &str = "The screenshot was not saved";
const SHOWN: Duration = Duration::from_secs(5);
/// What is wrong in the configuration is said only once, and comes while the person looks at a new session.
const PROBLEM_SHOWN: Duration = Duration::from_secs(20);
/// How long a program's notification is safe from the next one.
const SPACING: Duration = Duration::from_secs(1);
/// How often a picture being written is looked at, since its end wakes nothing.
const WRITING_WAKE: Duration = Duration::from_millis(100);

/// A short text for the bar to show. Nothing remembers it once its time is over.
pub(super) struct Notification {
    pub(super) text: String,
    since: Instant,
    shown: Duration,
}

pub(super) fn checked_text(text: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err("notify needs a text".into());
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(format!("a notification has at most {MAX_TEXT_BYTES} bytes"));
    }
    if text.contains(char::is_control) {
        return Err("a notification must not contain control characters".into());
    }
    Ok(text.into())
}

impl State {
    /// Whether the output has a bar on it, which a fullscreen window and the lock hide.
    pub(super) fn bar_shows(&self) -> bool {
        let fullscreen = self.desktop.as_ref().is_some_and(|desktop| desktop.layout.visible().iter().any(|placement| placement.kind == Kind::Fullscreen));
        !self.locked() && !fullscreen && self.bar_drawing().is_some()
    }

    pub(super) fn notify(&mut self, text: String, now: Instant) -> Result<(), String> {
        if self.locked() {
            return Err("the session is locked".into());
        }
        if !self.bar_shows() {
            return Err("no bar is shown".into());
        }
        let Some(desktop) = &mut self.desktop else { return Err("not a desktop session".into()) };
        if desktop.notification.as_ref().is_some_and(|last| now.saturating_duration_since(last.since) < SPACING) {
            return Err("the last notification is less than a second old".into());
        }
        desktop.notification = Some(Notification { text, since: now, shown: SHOWN });
        Ok(())
    }

    /// Without a file there is nothing else to see, and on a full disk nothing in the log either.
    pub(super) fn screenshot_failed(&mut self) {
        let shows = self.bar_shows();
        if let Some(desktop) = self.desktop.as_mut().filter(|_| shows) {
            desktop.notification = Some(Notification { text: NOT_SAVED.into(), since: Instant::now(), shown: SHOWN });
        }
    }

    /// When a notification is over or a screenshot may be done.
    pub(super) fn notification_wake(&self, now: Instant) -> Option<Duration> {
        let desktop = self.desktop.as_ref()?;
        let over = desktop.notification.as_ref().map(|last| (last.since + last.shown).saturating_duration_since(now));
        over.into_iter().chain(desktop.screenshot.0.as_ref().map(|_| WRITING_WAKE)).min()
    }

    /// Says what was wrong in the configuration and when a screenshot is done, and ends the notification whose time is over or that nobody can see.
    pub(super) fn service_notification(&mut self, now: Instant) {
        let shows = self.bar_shows();
        let Some(desktop) = &mut self.desktop else { return };
        if let Some(writer) = desktop.screenshot.0.take_if(|writer| writer.is_finished()) {
            let text = match writer.join().ok().flatten().as_deref().and_then(std::path::Path::file_name) {
                Some(name) => format!("Saved {}", name.to_string_lossy()),
                None => NOT_SAVED.into(),
            };
            desktop.notification = Some(Notification { text, since: now, shown: SHOWN });
        }
        if let Some(text) = desktop.problem_to_tell.take_if(|_| shows) {
            desktop.notification = Some(Notification { text, since: now, shown: PROBLEM_SHOWN });
        }
        if !shows || desktop.notification.as_ref().is_some_and(|last| now.saturating_duration_since(last.since) >= last.shown) {
            desktop.notification = None;
        }
    }
}
