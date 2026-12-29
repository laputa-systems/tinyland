use super::desktop::{Desktop, Drawn};
use super::State;
use crate::damage::intersect;
use crate::input::InputId;
use crate::layout::{Kind, WORKSPACES};
use crate::positioner::Rect;
use crate::touchpad::GestureOutcome;
use std::time::{Duration, Instant};

/// How fast released workspaces settle, per second. The motion is a critically damped spring.
const STIFFNESS: f64 = 25.0;
/// How long the session loop may sleep while workspaces settle, in case no page flip wakes it.
const SETTLE_WAKE: Duration = Duration::from_millis(8);

/// Workspaces moving sideways, first under the fingers and then by themselves until the visible one fills the output.
#[derive(Clone, Copy, Debug)]
pub(super) struct Swipe {
    /// What the output shows, counted in workspaces: 2.5 is halfway between the third and the fourth.
    view: f64,
    /// The visible workspace the movement belongs to.
    home: usize,
    motion: Motion,
}

#[derive(Clone, Copy, Debug)]
enum Motion {
    /// `view` is `anchor` moved by the fingers on this touchpad.
    Following { source: InputId, anchor: f64 },
    /// Released at `from` with a velocity in workspaces per second. The clock starts with the first frame.
    Settling { from: f64, velocity: f64, since: Option<Instant> },
}

fn on_a_workspace(view: f64) -> f64 {
    view.clamp(0.0, (WORKSPACES - 1) as f64)
}

/// Where a view released at `from` is after `elapsed`, or `None` once it has reached `home` to within half a pixel.
fn settle(from: f64, velocity: f64, home: f64, elapsed: Duration, width: f64) -> Option<f64> {
    let (start, time) = (from - home, elapsed.as_secs_f64());
    let distance = (start + (velocity + STIFFNESS * start) * time) * (-STIFFNESS * time).exp();
    let arrived = distance * start <= 0.0 || distance.abs() * width < 0.5;
    (!arrived).then(|| on_a_workspace(home + distance))
}

impl Drawn {
    /// Moves the thing sideways and keeps it within its own workspace.
    fn shifted(self, area: Rect) -> Self {
        let moved = |rect: Rect| intersect(Rect { x: rect.x.saturating_add(area.x), ..rect }, area);
        match self {
            Drawn::Surface { id, origin: (x, y), clip } => {
                Drawn::Surface { id, origin: (x.saturating_add(area.x), y), clip: Some(clip.map_or(area, moved)) }
            }
            Drawn::Fill { rect, color } => Drawn::Fill { rect: moved(rect), color },
            Drawn::Arrow { at: (x, y) } => Drawn::Arrow { at: (x.saturating_add(area.x), y) },
        }
    }
}

impl Desktop {
    /// Forgets a movement that a change of the visible workspace has overtaken.
    pub(super) fn drop_stale_swipe(&mut self) {
        if self.swipe.is_some_and(|swipe| swipe.home != self.layout.visible_workspace()) {
            self.swipe = None;
        }
    }
}

impl State {
    pub(super) fn swiping(&self) -> bool {
        self.desktop.as_ref().is_some_and(|desktop| desktop.swipe.is_some())
    }

    /// Everything the workspaces on the output show, in drawing order.
    pub(super) fn desktop_drawing(&self) -> Vec<Drawn> {
        let Some(desktop) = &self.desktop else { return Vec::new() };
        if let Some(lock) = &desktop.lock { return lock.drawing(self.out_size); }
        let Some(swipe) = desktop.swipe else {
            let fullscreen = desktop.layout.visible().iter().any(|placement| placement.kind == Kind::Fullscreen);
            let bar = self.bar_drawing().filter(|_| !fullscreen);
            return bar.into_iter().chain(self.workspace_drawing(desktop.layout.visible_workspace())).collect();
        };
        let (width, height) = (self.out_size.0 as i32, self.out_size.1 as i32);
        let offset = (swipe.view * f64::from(width)).round() as i32;
        let workspaces = (0..desktop.layout.count())
            .map(|index| (index, Rect { x: index as i32 * width - offset, y: 0, width, height }))
            .filter(|(_, area)| area.x.abs() < width)
            .flat_map(|(index, area)| self.workspace_drawing(index).into_iter().map(move |drawn| drawn.shifted(area)));
        self.bar_drawing().into_iter().chain(workspaces).collect()
    }

    /// Lets the fingers take hold of the workspaces, even while they still settle from the last swipe. No client has the
    /// pointer until they have settled.
    pub(super) fn begin_swipe(&mut self, source: InputId) {
        if self.locked() || self.dragging() || !self.pointer.pressed.is_empty() {
            return;
        }
        let Some(desktop) = &mut self.desktop else { return };
        let home = desktop.layout.visible_workspace();
        if home >= desktop.layout.count() { return; }
        let anchor = match desktop.swipe {
            Some(Swipe { motion: Motion::Following { .. }, .. }) => return,
            Some(swipe) => swipe.view,
            None => home as f64,
        };
        desktop.swipe = Some(Swipe { view: anchor, home, motion: Motion::Following { source, anchor } });
        self.refocus_pointer();
    }

    fn followed(&mut self, source: InputId) -> Option<&mut Swipe> {
        let swipe = self.desktop.as_mut()?.swipe.as_mut()?;
        matches!(swipe.motion, Motion::Following { source: other, .. } if other == source).then_some(swipe)
    }

    /// Returns false when these fingers do not hold the workspaces. Moving right by one swipe distance brings in the
    /// workspace on the left.
    pub(super) fn follow_swipe(&mut self, source: InputId, progress: f64) -> bool {
        let last = self.desktop.as_ref().map_or(0, |desktop| desktop.layout.count() - 1);
        let Some(swipe) = self.followed(source) else { return false };
        if let Motion::Following { anchor, .. } = swipe.motion {
            swipe.view = (anchor - progress.clamp(-1.0, 1.0)).clamp(0.0, last as f64);
        }
        self.pending_present = true;
        true
    }

    /// Lets go of the workspaces. The one the swipe ended on becomes visible at once and settles from where it is.
    pub(super) fn release_swipe(&mut self, source: InputId, outcome: GestureOutcome, progress: f64, velocity: f64) -> bool {
        let last = self.desktop.as_ref().map_or(0, |desktop| desktop.layout.count() - 1);
        let Some(swipe) = self.followed(source) else { return false };
        if outcome == GestureOutcome::Completed {
            swipe.home = if progress > 0.0 { swipe.home.saturating_sub(1) } else { (swipe.home + 1).min(last) };
        }
        swipe.motion = Motion::Settling { from: swipe.view, velocity: -velocity, since: None };
        let home = swipe.home;
        self.pending_present = true;
        if let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.layout.visible_workspace() != home) {
            desktop.layout.show_workspace(home);
            self.sync_desktop();
        }
        true
    }

    /// Moves settling workspaces to where they are at `now`.
    pub(super) fn settle_swipe(&mut self, now: Instant) {
        let width = f64::from(self.out_size.0);
        let Some(desktop) = &mut self.desktop else { return };
        let Some(swipe) = &mut desktop.swipe else { return };
        let Motion::Settling { from, velocity, since } = &mut swipe.motion else { return };
        let elapsed = now.saturating_duration_since(*since.get_or_insert(now));
        match settle(*from, *velocity, swipe.home as f64, elapsed, width) {
            Some(view) => {
                swipe.view = view.min((desktop.layout.count() - 1) as f64);
                self.pending_present = true;
            }
            None => self.finish_swipe(),
        }
    }

    /// Puts the visible workspace in place at once, for input or a command that is about it.
    pub(super) fn finish_swipe(&mut self) {
        if self.desktop.as_mut().and_then(|desktop| desktop.swipe.take()).is_some() {
            self.pending_present = true;
            self.refocus_pointer();
        }
    }

    pub(super) fn settle_wake(&self) -> Option<Duration> {
        let swipe = self.desktop.as_ref()?.swipe?;
        matches!(swipe.motion, Motion::Settling { .. }).then_some(SETTLE_WAKE)
    }
}

#[cfg(test)]
mod tests {
    use super::{settle, WORKSPACES};
    use std::time::Duration;

    #[test]
    fn a_released_view_reaches_home_without_overshooting_or_leaving_the_workspaces() {
        for home in 0..WORKSPACES {
            for (offset, velocity) in [(0.4, 0.0), (-0.4, 0.0), (0.9, -40.0), (-0.9, 40.0), (0.3, 40.0), (-0.3, -40.0), (1.5, 2.0), (0.0, 9.0)] {
                let from = (home as f64 + offset).clamp(0.0, 8.0);
                let mut arrived = None;
                for step in 0..200 {
                    let elapsed = Duration::from_millis(5 * step);
                    let view = settle(from, velocity, home as f64, elapsed, 1920.0);
                    let Some(view) = view else { arrived = Some(elapsed); break };
                    assert!((0.0..=8.0).contains(&view));
                    assert!((view - home as f64) * offset >= 0.0, "{home} {offset} {velocity}: passed the workspace");
                }
                assert!(arrived.is_some_and(|elapsed| elapsed <= Duration::from_millis(650)), "{home} {offset} {velocity} {arrived:?}");
            }
        }
    }
}
