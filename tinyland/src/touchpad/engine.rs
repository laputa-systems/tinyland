use std::time::Duration;

use super::contact::{Contact, Hold};
use super::device::Geometry;
use super::history::History;
use super::slots::{Slots, Step};
use super::Button;
use super::ButtonState;
use super::Config;
use super::ContactView;
use super::DeviceInfo;
use super::GestureOutcome;
use super::Output;
use super::RawEvent;
use super::Role;
use super::Snapshot;
use super::SwipeAxis;
use super::SyncStatus;
use super::Timestamp;
use super::Vec2;
use super::MAX_CONTACTS;

/// Farthest a finger moves in a tap, and the pointer dead zone on landing.
const TAP_RADIUS: f64 = 1.0;
/// Dead zone after a physical press or release, which shift the finger.
const CLICK_RADIUS: f64 = 1.5;
/// Movement that turns a possible thumb into a finger.
const THUMB_RADIUS: f64 = 3.0;
/// A contact that moved less than this while another moved `THUMB_RADIUS` is resting.
const THUMB_STILL: f64 = 1.0;
/// How far below another finger a thumb rests.
const THUMB_DROP: f64 = 15.0;
/// Fingers that land closer together than this belong to one gesture.
const TOGETHER: Duration = Duration::from_millis(100);
const EDGE_DECISION: Duration = Duration::from_millis(200);
const EDGE_TRAVEL: f64 = 3.0;
const FIRST_KEY_TIMEOUT: Duration = Duration::from_millis(200);

const SCROLL_START: f64 = 1.0;
const PINCH_START: f64 = 2.5;
const SWIPE_START: f64 = 2.0;
/// Fingers left behind by a gesture do nothing for this long, so lifting them one by one stays quiet.
const SETTLE: Duration = Duration::from_millis(150);

/// Sideways drift that releases a scroll from its first axis.
const SCROLL_DRIFT: f64 = 3.0;
const SCROLL_LOCK_RATIO: f64 = 2.0;

const SWIPE_COMPLETE: f64 = 0.4;
const SWIPE_FLICK: f64 = 100.0;
const SWIPE_FLICK_MIN: f64 = 0.05;

const SHORTEST_SEPARATION: f64 = 1.0;

/// Pointer pixels per millimetre: slow movement, fast movement, without acceleration.
const PRECISE_GAIN: f64 = 5.0;
const FAST_GAIN: f64 = 30.0;
const PLAIN_GAIN: f64 = 12.0;
/// Finger speed, in millimetres per second, halfway between the slow and fast gain.
const GAIN_MIDPOINT: f64 = 150.0;

type Sink<'a> = &'a mut dyn FnMut(Output);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Touch {
    /// Still short and still enough to be a tap.
    valid: bool,
    last_landing: Timestamp,
    fingers: usize,
}

/// Tap recognition. `Tapped`, `Retouched` and `Dragging` hold the left button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tap {
    Idle,
    Touching(Touch),
    Tapped { release_at: Timestamp },
    Retouched { landed: Timestamp },
    Dragging,
}

#[derive(Clone, Copy, Debug)]
struct Scroll {
    lock: Option<SwipeAxis>,
    drift: f64,
    horizontal: bool,
    vertical: bool,
}

#[derive(Clone, Copy, Debug)]
struct Swipe {
    axis: SwipeAxis,
    /// Millimetres along `axis`.
    travel: f64,
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    /// At most one finger.
    Pointing,
    /// A button is held, and whichever finger moves most drives the pointer.
    ButtonHeld,
    /// Two or three fingers whose gesture is not clear yet.
    Undecided,
    Scroll(Scroll),
    Pinch { separation: f64, scale: f64 },
    Swipe(Swipe),
    Settling { until: Timestamp },
    /// More fingers than any gesture uses.
    Crowded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndCause {
    Lifted,
    Interrupted,
}

#[derive(Clone, Copy, Debug)]
struct Typing {
    since: Timestamp,
    until: Timestamp,
}

/// Changes to the set of fingers in one frame.
#[derive(Clone, Copy, Debug, Default)]
struct Changes {
    joined: bool,
    lifted: bool,
}

/// The gesture engine for one touchpad.
///
/// Every method that takes a time uses the same clock as the events. Times that go backwards are read as no
/// time passing. Process queued events before calling [`Touchpad::advance`] with the current time, so that a
/// late wakeup does not expire a timer ahead of the finger that would have met it.
///
/// ```
/// use tinyland::touchpad::{Axis, Config, DeviceInfo, RawEvent, SyncStatus, Timestamp, Touchpad};
///
/// let device = DeviceInfo {
///     x: Axis { min: 0, max: 4400, resolution: 40 },
///     y: Axis { min: 0, max: 2800, resolution: 40 },
///     pressure: None,
///     touch_major: None,
///     slots: 5,
///     clickpad: true,
/// };
/// let mut touchpad = Touchpad::new(device, Config::default());
/// let button_down = RawEvent { kind: 1, code: 0x110, value: 1 };
/// let report = RawEvent { kind: 0, code: 0, value: 0 };
/// let mut outputs = 0;
/// for event in [button_down, report] {
///     let status = touchpad.event(Timestamp::from_micros(1000), event, &mut |_| outputs += 1);
///     assert_eq!(status, SyncStatus::Synced);
/// }
/// assert_eq!(outputs, 1);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Touchpad {
    config: Config,
    geometry: Geometry,
    slot_count: u8,
    clickpad: bool,
    slots: Slots,
    contacts: [Option<Contact>; MAX_CONTACTS],
    clock: Timestamp,
    mode: Mode,
    /// Fingers at the end of the last frame.
    count: usize,
    tap: Tap,
    click: Option<Button>,
    typing: Option<Typing>,
    history: History,
}

impl Touchpad {
    /// Starts with no contacts. Pass the device's state to [`Touchpad::resync`] if it may already be touched.
    pub fn new(device: DeviceInfo, config: Config) -> Self {
        let config = config.sanitized();
        Self {
            config,
            geometry: Geometry::new(&device, &config),
            slot_count: device.slots,
            clickpad: device.clickpad,
            slots: Slots::new(),
            contacts: [None; MAX_CONTACTS],
            clock: Timestamp::default(),
            mode: Mode::Pointing,
            count: 0,
            tap: Tap::Idle,
            click: None,
            typing: None,
            history: History::starting(Timestamp::default()),
        }
    }

    /// Takes one device event. Outputs appear when a `SYN_REPORT` completes a frame.
    pub fn event(&mut self, now: Timestamp, event: RawEvent, out: Sink<'_>) -> SyncStatus {
        self.advance(now, out);
        if self.slots.awaiting_snapshot() {
            self.resync(now, &Snapshot { slot: self.slots.current(), ..Snapshot::EMPTY }, out);
        }
        match self.slots.apply(event) {
            Step::Pending => {}
            Step::Frame => self.frame(false, out),
            Step::Lost => return SyncStatus::NeedsSnapshot,
        }
        SyncStatus::Synced
    }

    /// Replaces the device state after lost events. Contacts that survived continue without moving, and a
    /// gesture that lost a finger is cancelled.
    pub fn resync(&mut self, now: Timestamp, snapshot: &Snapshot, out: Sink<'_>) {
        self.advance(now, out);
        self.slots.restore(snapshot);
        let lost = (0..MAX_CONTACTS).any(|index| {
            self.contacts[index].is_some_and(|contact| contact.role == Role::Finger && self.is_gone(index, &contact))
        });
        if lost {
            self.interrupt(out);
            self.spoil_tap();
        }
        self.frame(true, out);
    }

    /// Reports a key press on the keyboard. Leave out modifiers, so that modified clicks and scrolls work.
    pub fn key_press(&mut self, now: Timestamp, out: Sink<'_>) {
        self.advance(now, out);
        if !self.config.disable_while_typing { return; }
        let now = self.clock;
        let long = self.config.typing_timeout;
        let active = self.typing.filter(|typing| now < typing.until);
        let typing = match active {
            Some(typing) => Typing { since: typing.since, until: now.after(long) },
            None => Typing { since: now, until: now.after(long.min(FIRST_KEY_TIMEOUT)) },
        };
        self.typing = Some(typing);
        for contact in self.contacts.iter_mut().flatten() {
            if contact.role == Role::Paused && active.is_some() && contact.landed >= typing.since {
                contact.role = Role::Palm;
            }
        }
        if self.button_held() { return; }
        self.interrupt(out);
        self.release_tap(out);
        for contact in self.contacts.iter_mut().flatten() {
            if contact.role == Role::Finger { contact.role = Role::Paused; }
        }
        self.count = 0;
        self.enter(Mode::Pointing);
    }

    /// Runs timers that are due at `now`.
    pub fn advance(&mut self, now: Timestamp, out: Sink<'_>) {
        self.clock = self.clock.max(now);
        if self.next_deadline().is_some_and(|deadline| self.clock >= deadline) { self.release_tap(out); }
    }

    /// When [`Touchpad::advance`] must next be called if no event arrives first.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        match self.tap {
            Tap::Tapped { release_at } => Some(release_at),
            _ => None,
        }
    }

    /// Ends every gesture, releases every button and forgets every contact, for a lost or suspended device.
    pub fn reset(&mut self, now: Timestamp, out: Sink<'_>) {
        self.advance(now, out);
        self.interrupt(out);
        self.release_tap(out);
        self.release_click(out);
        self.slots = Slots::new();
        self.contacts = [None; MAX_CONTACTS];
        self.typing = None;
        self.count = 0;
        self.enter(Mode::Pointing);
    }

    /// The contacts as of the last frame.
    pub fn contacts(&self) -> impl Iterator<Item = ContactView> + '_ {
        self.contacts.iter().enumerate().filter_map(|(index, contact)| {
            contact.as_ref().map(|contact| contact.view(index, self.slots.state(index)))
        })
    }

    fn frame(&mut self, rebase: bool, out: Sink<'_>) {
        let mut changes = Changes::default();
        self.track_contacts(rebase, &mut changes, out);
        if changes.lifted && self.fingers() == 0 { self.finish_tap(out); }
        self.settle_ignored(&mut changes);
        self.land_contacts(&mut changes, out);
        self.check_tap();
        self.update_click(out);
        self.update_gesture(changes, out);
    }

    fn is_gone(&self, index: usize, contact: &Contact) -> bool {
        !self.slots.state(index).is_active() || self.slots.generation(index) != contact.generation
    }

    fn track_contacts(&mut self, rebase: bool, changes: &mut Changes, out: Sink<'_>) {
        for index in 0..MAX_CONTACTS {
            let Some(mut contact) = self.contacts[index] else { continue };
            if self.is_gone(index, &contact) {
                changes.lifted |= contact.role == Role::Finger;
                self.contacts[index] = None;
                continue;
            }
            let state = self.slots.state(index);
            contact.track(self.clock, self.geometry.position(state), rebase);
            let palm = self.click.is_none() && self.geometry.is_palm_sized(state);
            self.contacts[index] = Some(contact);
            if palm && contact.role != Role::Palm { self.demote(index, Role::Palm, out); }
        }
    }

    /// Takes a contact out of the working fingers.
    fn demote(&mut self, index: usize, role: Role, out: Sink<'_>) {
        let Some(contact) = self.contacts[index].as_mut() else { return };
        let was_finger = contact.role == Role::Finger;
        contact.role = role;
        contact.anchor = contact.position;
        if !was_finger { return; }
        self.interrupt(out);
        self.spoil_tap();
        if self.fingers() == 0 { self.release_tap(out); }
    }

    /// Turns edge, paused and thumb contacts into fingers or palms once that is clear.
    fn settle_ignored(&mut self, changes: &mut Changes) {
        let now = self.clock;
        let typing = self.is_typing();
        let alone = self.fingers() == 0;
        let geometry = self.geometry;
        for contact in self.contacts.iter_mut().flatten() {
            let accepted = match contact.role {
                Role::Finger | Role::Palm => false,
                Role::Paused => !typing,
                Role::Thumb if !alone => {
                    contact.anchor = contact.position;
                    false
                }
                Role::Thumb => (contact.position - contact.anchor).length() > THUMB_RADIUS,
                Role::Edge => {
                    let travel = contact.position - contact.start;
                    let sideways = travel.x.abs() > travel.y.abs();
                    let inside = !geometry.in_side_zone(contact.position) && !geometry.in_top_zone(contact.position);
                    let crossed = if geometry.in_side_zone(contact.start) { sideways } else { !sideways };
                    let late = now.since(contact.landed) > EDGE_DECISION;
                    if typing || late || (travel.length() > EDGE_TRAVEL && !crossed) { contact.role = Role::Palm; }
                    contact.role == Role::Edge && inside && crossed
                }
            };
            if accepted {
                contact.become_finger();
                changes.joined = true;
            }
        }
    }

    fn land_contacts(&mut self, changes: &mut Changes, out: Sink<'_>) {
        for index in 0..MAX_CONTACTS {
            if self.contacts[index].is_some() || !self.slots.state(index).is_active() { continue; }
            let state = *self.slots.state(index);
            let position = self.geometry.position(&state);
            let mut contact = Contact::landing(self.slots.generation(index), self.clock, position);
            contact.in_thumb_zone = self.geometry.in_thumb_zone(position);
            contact.role = if self.geometry.is_palm_sized(&state) {
                Role::Palm
            } else if self.geometry.in_side_zone(position) || self.geometry.in_top_zone(position) {
                Role::Edge
            } else if self.is_typing() {
                Role::Paused
            } else if self.rests_below_finger(&contact) {
                Role::Thumb
            } else {
                Role::Finger
            };
            if contact.role != Role::Finger {
                self.contacts[index] = Some(contact);
                continue;
            }
            contact.hold = Some(if contact.in_thumb_zone {
                Hold { radius: THUMB_RADIUS, until: None }
            } else {
                Hold { radius: TAP_RADIUS, until: Some(self.clock.after(self.config.tap_timeout)) }
            });
            if !contact.in_thumb_zone && self.click.is_none() { self.demote_rested_thumbs(position, out); }
            let first = self.fingers() == 0;
            self.contacts[index] = Some(contact);
            changes.joined = true;
            self.start_tap(first, out);
        }
    }

    fn rests_below_finger(&self, contact: &Contact) -> bool {
        contact.in_thumb_zone && self.contacts.iter().flatten().any(|other| {
            other.role == Role::Finger
                && !other.in_thumb_zone
                && contact.position.y - other.position.y >= THUMB_DROP
                && contact.landed.since(other.landed) >= TOGETHER
        })
    }

    fn demote_rested_thumbs(&mut self, landing: Vec2, out: Sink<'_>) {
        for index in 0..MAX_CONTACTS {
            let rested = self.contacts[index].is_some_and(|contact| {
                contact.role == Role::Finger
                    && contact.in_thumb_zone
                    && contact.landing_travel() < THUMB_RADIUS
                    && contact.position.y - landing.y >= THUMB_DROP
                    && self.clock.since(contact.landed) >= TOGETHER
            });
            if rested { self.demote(index, Role::Thumb, out); }
        }
    }

    fn is_typing(&self) -> bool { self.typing.is_some_and(|typing| self.clock < typing.until) }

    fn button_held(&self) -> bool { self.click.is_some() || self.tap == Tap::Dragging }

    fn working(&self) -> impl Iterator<Item = &Contact> {
        self.contacts.iter().flatten().filter(|contact| contact.role == Role::Finger)
    }

    fn fingers(&self) -> usize {
        let tracked = self.working().count();
        if tracked == 0 { 0 } else { tracked + self.slots.uncounted(self.slot_count) }
    }

    fn start_tap(&mut self, first: bool, out: Sink<'_>) {
        if !self.config.tap_to_click || self.click.is_some() { return; }
        let now = self.clock;
        let fresh = Touch { valid: true, last_landing: now, fingers: 1 };
        self.tap = match self.tap {
            Tap::Dragging => Tap::Dragging,
            Tap::Tapped { .. } => Tap::Retouched { landed: now },
            Tap::Retouched { landed } => {
                self.release_tap(out);
                let valid = now.since(landed) <= self.config.tap_timeout;
                Tap::Touching(Touch { valid, last_landing: now, fingers: 2 })
            }
            _ if first => Tap::Touching(fresh),
            Tap::Touching(touch) => {
                let valid = touch.valid && now.since(touch.last_landing) <= self.config.tap_timeout;
                Tap::Touching(Touch { valid, last_landing: now, fingers: touch.fingers })
            }
            Tap::Idle => Tap::Idle,
        };
    }

    fn check_tap(&mut self) {
        let fingers = self.fingers();
        let moved = self.working().any(|contact| contact.landing_travel() > TAP_RADIUS);
        match &mut self.tap {
            Tap::Touching(touch) => {
                touch.valid &= !moved;
                touch.fingers = touch.fingers.max(fingers);
            }
            Tap::Retouched { landed } => {
                if moved || self.clock.since(*landed) >= self.config.tap_timeout { self.tap = Tap::Dragging; }
            }
            Tap::Idle | Tap::Tapped { .. } | Tap::Dragging => {}
        }
    }

    /// The current touch can no longer click.
    fn spoil_tap(&mut self) {
        match &mut self.tap {
            Tap::Touching(touch) => touch.valid = false,
            Tap::Retouched { .. } => self.tap = Tap::Dragging,
            Tap::Idle | Tap::Tapped { .. } | Tap::Dragging => {}
        }
    }

    /// The last finger lifted.
    fn finish_tap(&mut self, out: Sink<'_>) {
        let now = self.clock;
        let timeout = self.config.tap_timeout;
        let tapped = match self.tap {
            Tap::Touching(touch) if touch.valid && now.since(touch.last_landing) <= timeout => {
                button_for(touch.fingers)
            }
            Tap::Retouched { landed } if now.since(landed) <= timeout => Some(Button::Left),
            _ => None,
        };
        self.release_tap(out);
        let Some(button) = tapped else { return };
        out(Output::Button { button, state: ButtonState::Pressed });
        if button == Button::Left && self.config.tap_and_drag {
            self.tap = Tap::Tapped { release_at: now.after(self.config.drag_timeout) };
        } else {
            out(Output::Button { button, state: ButtonState::Released });
        }
    }

    /// Abandons tap recognition, releasing the button if a tap holds it.
    fn release_tap(&mut self, out: Sink<'_>) {
        if matches!(self.tap, Tap::Tapped { .. } | Tap::Retouched { .. } | Tap::Dragging) {
            out(Output::Button { button: Button::Left, state: ButtonState::Released });
        }
        self.tap = Tap::Idle;
    }

    fn update_click(&mut self, out: Sink<'_>) {
        if self.slots.button() == self.click.is_some() { return; }
        if self.click.is_some() {
            self.release_click(out);
        } else {
            self.interrupt(out);
            self.release_tap(out);
            let button = self.click_button();
            self.click = Some(button);
            out(Output::Button { button, state: ButtonState::Pressed });
        }
        for contact in self.contacts.iter_mut().flatten() {
            if contact.role == Role::Finger { contact.hold_still(CLICK_RADIUS); }
        }
    }

    fn release_click(&mut self, out: Sink<'_>) {
        if let Some(button) = self.click.take() { out(Output::Button { button, state: ButtonState::Released }); }
    }

    /// Fingers on the pad when it is pressed choose the button. A thumb low on the pad does not count.
    fn click_button(&self) -> Button {
        if !self.clickpad || !self.config.click_by_finger_count { return Button::Left; }
        let counts = |contact: &&Contact| matches!(contact.role, Role::Finger | Role::Paused);
        let highest = self.contacts.iter().flatten().filter(counts).map(|contact| contact.position.y);
        let top = highest.fold(f64::INFINITY, f64::min);
        let fingers = self.contacts.iter().flatten().filter(counts).filter(|contact| {
            !(self.geometry.in_thumb_zone(contact.position) && contact.position.y - top >= THUMB_DROP)
        }).count();
        button_for(fingers + self.slots.uncounted(self.slot_count)).unwrap_or(Button::Left)
    }

    fn enter(&mut self, mode: Mode) {
        self.mode = mode;
        self.history = History::starting(self.clock);
        for contact in self.contacts.iter_mut().flatten() { contact.base = contact.position; }
    }

    fn settling(&self) -> Mode { Mode::Settling { until: self.clock.after(SETTLE) } }

    fn interrupt(&mut self, out: Sink<'_>) {
        if matches!(self.mode, Mode::Scroll(_) | Mode::Pinch { .. } | Mode::Swipe(_)) {
            self.end_gesture(EndCause::Interrupted, out);
            self.enter(self.settling());
        }
    }

    fn end_gesture(&mut self, cause: EndCause, out: Sink<'_>) {
        let outcome = match cause {
            EndCause::Lifted => GestureOutcome::Completed,
            EndCause::Interrupted => GestureOutcome::Cancelled,
        };
        match self.mode {
            Mode::Scroll(scroll) => {
                if scroll.horizontal || scroll.vertical {
                    out(Output::ScrollStop { horizontal: scroll.horizontal, vertical: scroll.vertical });
                }
            }
            Mode::Pinch { scale, .. } => out(Output::PinchEnd { outcome, scale }),
            Mode::Swipe(swipe) => {
                let progress = swipe.travel / self.config.swipe_distance;
                let speed = along(swipe.axis, self.history.velocity(self.clock));
                let outcome = match cause {
                    EndCause::Lifted => swipe_outcome(progress, speed),
                    EndCause::Interrupted => GestureOutcome::Cancelled,
                };
                out(Output::SwipeEnd { outcome, progress, velocity: speed / self.config.swipe_distance });
            }
            Mode::Pointing | Mode::ButtonHeld | Mode::Undecided | Mode::Settling { .. } | Mode::Crowded => {}
        }
        self.mode = Mode::Pointing;
    }

    fn update_gesture(&mut self, changes: Changes, out: Sink<'_>) {
        let fingers = self.fingers();
        let grew = changes.joined || fingers > self.count;
        let changed = grew || changes.lifted || fingers != self.count;
        self.count = fingers;
        if self.button_held() {
            if !matches!(self.mode, Mode::ButtonHeld) {
                self.interrupt(out);
                self.enter(Mode::ButtonHeld);
            }
            self.move_pointer(out);
            return;
        }
        if matches!(self.mode, Mode::ButtonHeld) {
            self.enter(if fingers <= 1 { Mode::Pointing } else { self.settling() });
        } else if changed {
            self.end_gesture(if changes.lifted { EndCause::Lifted } else { EndCause::Interrupted }, out);
            self.enter(if grew || fingers == 0 { mode_for(fingers) } else { self.settling() });
        } else if matches!(self.mode, Mode::Settling { until } if self.clock >= until) {
            self.enter(mode_for(fingers));
        }
        match self.mode {
            Mode::Pointing => self.move_pointer(out),
            Mode::Undecided => self.decide(fingers, out),
            Mode::Scroll(scroll) => self.scroll(scroll, out),
            Mode::Pinch { separation, scale } => self.pinch(separation, scale, out),
            Mode::Swipe(swipe) => self.swipe(swipe, out),
            Mode::ButtonHeld | Mode::Settling { .. } | Mode::Crowded => {}
        }
    }

    fn move_pointer(&mut self, out: Sink<'_>) {
        let mut delta = Vec2::ZERO;
        for contact in self.working() {
            if contact.free && contact.delta.length() > delta.length() { delta = contact.delta; }
        }
        if delta == Vec2::ZERO { return; }
        self.history.push(self.clock, delta);
        let speed = self.history.velocity(self.clock).length();
        out(Output::Motion {
            accelerated: delta * (pointer_gain(speed) * self.config.pointer_speed),
            unaccelerated: delta * PLAIN_GAIN,
        });
    }

    /// Movement this frame, averaged over the fingers.
    fn mean_delta(&self) -> Vec2 { mean(self.working().map(|contact| contact.delta)) }

    fn pair(&self) -> Option<(&Contact, &Contact)> {
        let mut working = self.working();
        Some((working.next()?, working.next()?))
    }

    fn decide(&mut self, fingers: usize, out: Sink<'_>) {
        let farthest = self.working().map(Contact::base_travel).fold(0.0, f64::max);
        let is_resting = |contact: &Contact| {
            contact.role == Role::Finger && contact.in_thumb_zone && contact.base_travel() < THUMB_STILL
        };
        if let Some(index) = self.contacts.iter().position(|contact| contact.as_ref().is_some_and(is_resting)) {
            if farthest >= THUMB_RADIUS {
                self.demote(index, Role::Thumb, out);
                self.count = self.fingers();
                self.enter(mode_for(self.count));
            }
            return;
        }
        let travel = mean(self.working().map(|contact| contact.position - contact.base));
        if fingers == 3 {
            if travel.length() >= SWIPE_START {
                let axis = if travel.x.abs() >= travel.y.abs() { SwipeAxis::Horizontal } else { SwipeAxis::Vertical };
                self.spoil_tap();
                self.enter(Mode::Swipe(Swipe { axis, travel: 0.0 }));
                out(Output::SwipeBegin { axis });
            }
            return;
        }
        let mut spread = 0.0;
        let mut separation = SHORTEST_SEPARATION;
        if let Some((a, b)) = self.pair() {
            separation = (a.position - b.position).length();
            spread = (separation - (a.base - b.base).length()).abs();
        }
        if spread > travel.length() {
            if spread >= PINCH_START {
                self.spoil_tap();
                self.enter(Mode::Pinch { separation: separation.max(SHORTEST_SEPARATION), scale: 1.0 });
                out(Output::PinchBegin);
            }
        } else if travel.length() >= SCROLL_START {
            let (x, y) = (travel.x.abs(), travel.y.abs());
            let lock = if y >= x * SCROLL_LOCK_RATIO {
                Some(SwipeAxis::Vertical)
            } else if x >= y * SCROLL_LOCK_RATIO {
                Some(SwipeAxis::Horizontal)
            } else {
                None
            };
            self.spoil_tap();
            self.enter(Mode::Scroll(Scroll { lock, drift: 0.0, horizontal: false, vertical: false }));
        }
    }

    fn scroll(&mut self, mut scroll: Scroll, out: Sink<'_>) {
        let mut delta = self.mean_delta();
        if let Some(axis) = scroll.lock {
            let (ahead, aside) = match axis {
                SwipeAxis::Horizontal => (delta.x.abs(), delta.y.abs()),
                SwipeAxis::Vertical => (delta.y.abs(), delta.x.abs()),
            };
            scroll.drift = (scroll.drift + aside - ahead / SCROLL_LOCK_RATIO).max(0.0);
            if scroll.drift > SCROLL_DRIFT { scroll.lock = None; }
            match axis {
                SwipeAxis::Horizontal => delta.y = 0.0,
                SwipeAxis::Vertical => delta.x = 0.0,
            }
        }
        if delta != Vec2::ZERO {
            scroll.horizontal |= delta.x != 0.0;
            scroll.vertical |= delta.y != 0.0;
            let direction = if self.config.natural_scroll { -1.0 } else { 1.0 };
            out(Output::Scroll { delta: delta * (self.config.scroll_speed * direction) });
        }
        self.mode = Mode::Scroll(scroll);
    }

    fn pinch(&mut self, separation: f64, previous: f64, out: Sink<'_>) {
        let Some((a, b)) = self.pair() else { return };
        let scale = (a.position - b.position).length().max(SHORTEST_SEPARATION) / separation;
        let delta = self.mean_delta() * PLAIN_GAIN;
        if scale == previous && delta == Vec2::ZERO { return; }
        self.mode = Mode::Pinch { separation, scale };
        out(Output::PinchUpdate { scale, delta });
    }

    fn swipe(&mut self, mut swipe: Swipe, out: Sink<'_>) {
        let delta = self.mean_delta();
        if delta == Vec2::ZERO { return; }
        self.history.push(self.clock, delta);
        swipe.travel += along(swipe.axis, delta);
        self.mode = Mode::Swipe(swipe);
        let distance = self.config.swipe_distance;
        out(Output::SwipeUpdate {
            progress: swipe.travel / distance,
            velocity: along(swipe.axis, self.history.velocity(self.clock)) / distance,
            delta: delta * PLAIN_GAIN,
        });
    }
}

fn button_for(fingers: usize) -> Option<Button> {
    match fingers {
        1 => Some(Button::Left),
        2 => Some(Button::Right),
        3 => Some(Button::Middle),
        _ => None,
    }
}

fn mode_for(fingers: usize) -> Mode {
    match fingers {
        0 | 1 => Mode::Pointing,
        2 | 3 => Mode::Undecided,
        _ => Mode::Crowded,
    }
}

fn along(axis: SwipeAxis, vector: Vec2) -> f64 {
    match axis {
        SwipeAxis::Horizontal => vector.x,
        SwipeAxis::Vertical => vector.y,
    }
}

fn mean(vectors: impl Iterator<Item = Vec2>) -> Vec2 {
    let mut sum = Vec2::ZERO;
    let mut count = 0.0;
    for vector in vectors {
        sum += vector;
        count += 1.0;
    }
    if count > 0.0 { sum * (1.0 / count) } else { Vec2::ZERO }
}

/// Rises smoothly from the precise gain to the fast gain, so slow aiming and quick crossings share one curve.
fn pointer_gain(speed: f64) -> f64 {
    let square = speed * speed;
    PRECISE_GAIN + (FAST_GAIN - PRECISE_GAIN) * square / (square + GAIN_MIDPOINT * GAIN_MIDPOINT)
}

/// `speed` is in millimetres per second along the swipe.
fn swipe_outcome(progress: f64, speed: f64) -> GestureOutcome {
    let flicked = speed.abs() >= SWIPE_FLICK;
    let onward = speed * progress > 0.0;
    let complete = if flicked { onward && progress.abs() >= SWIPE_FLICK_MIN } else { progress.abs() >= SWIPE_COMPLETE };
    if complete { GestureOutcome::Completed } else { GestureOutcome::Cancelled }
}
