use super::slots::SlotState;
use super::Timestamp;
use super::Vec2;

/// Movement in one frame beyond this is a sensor jump, not a finger.
const JUMP: f64 = 25.0;

/// What a contact is taken to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// Drives the pointer, clicks and gestures.
    Finger,
    /// Rests at the bottom while other fingers work. It becomes a finger if it moves alone.
    Thumb,
    /// Landed in a palm zone and is ignored until it proves to be a finger or a palm.
    Edge,
    /// Ignored until it lifts.
    Palm,
    /// Ignored until typing stops.
    Paused,
}

/// One contact as the engine sees it, for diagnostics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactView {
    pub slot: usize,
    pub tracking_id: i32,
    pub role: Role,
    /// Millimetres from the top left corner.
    pub position: Vec2,
}

/// Keeps a finger from moving the pointer until it leaves a radius or a time passes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Hold {
    pub(super) radius: f64,
    pub(super) until: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Contact {
    pub(super) generation: u32,
    pub(super) role: Role,
    pub(super) landed: Timestamp,
    pub(super) position: Vec2,
    /// Movement in the current frame.
    pub(super) delta: Vec2,
    /// Whether `delta` may move the pointer.
    pub(super) free: bool,
    /// Where it landed; measures taps.
    pub(super) start: Vec2,
    /// Where the current gesture decision began.
    pub(super) base: Vec2,
    /// Centre of `hold`.
    pub(super) anchor: Vec2,
    pub(super) hold: Option<Hold>,
    pub(super) in_thumb_zone: bool,
}

impl Contact {
    pub(super) fn landing(generation: u32, now: Timestamp, position: Vec2) -> Self {
        Self {
            generation,
            role: Role::Finger,
            landed: now,
            position,
            delta: Vec2::ZERO,
            free: false,
            start: position,
            base: position,
            anchor: position,
            hold: None,
            in_thumb_zone: false,
        }
    }

    /// Moves to `position`. A jump, or `rebase`, shifts every reference point instead of counting as movement.
    pub(super) fn track(&mut self, now: Timestamp, position: Vec2, rebase: bool) {
        let delta = position - self.position;
        self.position = position;
        if rebase || delta.length() > JUMP {
            self.start += delta;
            self.base += delta;
            self.anchor += delta;
            self.delta = Vec2::ZERO;
        } else {
            self.delta = delta;
        }
        self.free = self.hold.is_none();
        if let Some(hold) = self.hold {
            let escaped = (self.position - self.anchor).length() > hold.radius;
            if escaped || hold.until.is_some_and(|until| now >= until) { self.hold = None; }
        }
    }

    pub(super) fn hold_still(&mut self, radius: f64) {
        self.anchor = self.position;
        self.hold = Some(Hold { radius, until: None });
        self.free = false;
    }

    pub(super) fn become_finger(&mut self) {
        self.role = Role::Finger;
        self.base = self.position;
        self.hold = None;
        self.free = false;
    }

    pub(super) fn landing_travel(&self) -> f64 { (self.position - self.start).length() }

    pub(super) fn base_travel(&self) -> f64 { (self.position - self.base).length() }

    pub(super) fn view(&self, slot: usize, state: &SlotState) -> ContactView {
        ContactView { slot, tracking_id: state.tracking_id, role: self.role, position: self.position }
    }
}
