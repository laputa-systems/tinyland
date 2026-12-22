/// The most contacts the engine tracks. Events for higher slots are ignored.
pub const MAX_CONTACTS: usize = 16;

pub(super) const EV_SYN: u16 = 0x00;
pub(super) const EV_KEY: u16 = 0x01;
pub(super) const EV_ABS: u16 = 0x03;
pub(super) const SYN_REPORT: u16 = 0;
pub(super) const SYN_DROPPED: u16 = 3;
pub(super) const BTN_LEFT: u16 = 0x110;
pub(super) const BTN_TOOL_FINGER: u16 = 0x145;
pub(super) const BTN_TOOL_QUINTTAP: u16 = 0x148;
pub(super) const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
pub(super) const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
pub(super) const BTN_TOOL_QUADTAP: u16 = 0x14f;
pub(super) const ABS_MT_SLOT: u16 = 0x2f;
pub(super) const ABS_MT_TOUCH_MAJOR: u16 = 0x30;
pub(super) const ABS_MT_POSITION_X: u16 = 0x35;
pub(super) const ABS_MT_POSITION_Y: u16 = 0x36;
pub(super) const ABS_MT_TRACKING_ID: u16 = 0x39;
pub(super) const ABS_MT_PRESSURE: u16 = 0x3a;

/// One evdev event without its time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// The kernel's state for one multitouch slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotState {
    /// The contact in this slot, or a negative number when it is empty.
    pub tracking_id: i32,
    pub x: i32,
    pub y: i32,
    pub pressure: i32,
    pub touch_major: i32,
}

impl SlotState {
    pub const EMPTY: Self = Self { tracking_id: -1, x: 0, y: 0, pressure: 0, touch_major: 0 };

    pub const fn is_active(&self) -> bool { self.tracking_id >= 0 }
}

/// Device state read back with `EVIOCGMTSLOTS`, `EVIOCGKEY` and `EVIOCGABS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// The current `ABS_MT_SLOT`.
    pub slot: i32,
    /// `BTN_LEFT` is down.
    pub button: bool,
    /// The finger count of the `BTN_TOOL_*` key that is down, or 0.
    pub tool_fingers: u8,
    pub contacts: [SlotState; MAX_CONTACTS],
}

impl Snapshot {
    pub const EMPTY: Self = Self { slot: 0, button: false, tool_fingers: 0, contacts: [SlotState::EMPTY; MAX_CONTACTS] };
}

/// Whether the engine's view of the device is complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum SyncStatus {
    Synced,
    /// Events were lost. Read the device state and pass it to [`Touchpad::resync`](super::Touchpad::resync)
    /// before the next event; otherwise that event lifts every contact and releases the button.
    NeedsSnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Pending,
    Frame,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    Live,
    Discarding,
    AwaitingSnapshot,
}

/// Multitouch protocol B state. Axis values outlive contacts because the kernel omits unchanged ones.
#[derive(Clone, Copy, Debug)]
pub(super) struct Slots {
    states: [SlotState; MAX_CONTACTS],
    generations: [u32; MAX_CONTACTS],
    current: i32,
    button: bool,
    tools: u8,
    stream: Stream,
}

const fn tool_bit(code: u16) -> Option<u8> {
    match code {
        BTN_TOOL_FINGER => Some(0),
        BTN_TOOL_DOUBLETAP => Some(1),
        BTN_TOOL_TRIPLETAP => Some(2),
        BTN_TOOL_QUADTAP => Some(3),
        BTN_TOOL_QUINTTAP => Some(4),
        _ => None,
    }
}

impl Slots {
    pub(super) const fn new() -> Self {
        Self {
            states: [SlotState::EMPTY; MAX_CONTACTS],
            generations: [0; MAX_CONTACTS],
            current: 0,
            button: false,
            tools: 0,
            stream: Stream::Live,
        }
    }

    pub(super) fn awaiting_snapshot(&self) -> bool { self.stream == Stream::AwaitingSnapshot }

    pub(super) fn current(&self) -> i32 { self.current }

    pub(super) fn button(&self) -> bool { self.button }

    pub(super) fn state(&self, index: usize) -> &SlotState { &self.states[index] }

    /// Changes whenever a different contact takes the slot, even within one frame.
    pub(super) fn generation(&self, index: usize) -> u32 { self.generations[index] }

    /// Fingers the device counts but has no slot for.
    pub(super) fn uncounted(&self, slots: u8) -> usize {
        let active = self.states.iter().filter(|state| state.is_active()).count();
        let counted = 8 - self.tools.leading_zeros() as usize;
        if active >= usize::from(slots) { counted.saturating_sub(active) } else { 0 }
    }

    pub(super) fn apply(&mut self, event: RawEvent) -> Step {
        match (event.kind, event.code) {
            (EV_SYN, SYN_DROPPED) => self.stream = Stream::Discarding,
            (EV_SYN, SYN_REPORT) if self.stream == Stream::Discarding => {
                self.stream = Stream::AwaitingSnapshot;
                return Step::Lost;
            }
            _ if self.stream == Stream::Discarding => {}
            (EV_SYN, SYN_REPORT) => return Step::Frame,
            (EV_KEY, BTN_LEFT) => self.button = event.value != 0,
            (EV_KEY, code) => {
                if let Some(bit) = tool_bit(code) {
                    if event.value != 0 { self.tools |= 1 << bit } else { self.tools &= !(1 << bit) }
                }
            }
            (EV_ABS, ABS_MT_SLOT) => self.current = event.value,
            (EV_ABS, code) => self.axis(code, event.value),
            _ => {}
        }
        Step::Pending
    }

    fn axis(&mut self, code: u16, value: i32) {
        let Some(index) = usize::try_from(self.current).ok().filter(|index| *index < MAX_CONTACTS) else { return };
        let state = &mut self.states[index];
        match code {
            ABS_MT_TRACKING_ID => {
                if value >= 0 && value != state.tracking_id {
                    self.generations[index] = self.generations[index].wrapping_add(1);
                }
                state.tracking_id = value.max(-1);
            }
            ABS_MT_POSITION_X => state.x = value,
            ABS_MT_POSITION_Y => state.y = value,
            ABS_MT_PRESSURE => state.pressure = value,
            ABS_MT_TOUCH_MAJOR => state.touch_major = value,
            _ => {}
        }
    }

    pub(super) fn restore(&mut self, snapshot: &Snapshot) {
        for (index, state) in snapshot.contacts.iter().enumerate() {
            if state.is_active() && state.tracking_id != self.states[index].tracking_id {
                self.generations[index] = self.generations[index].wrapping_add(1);
            }
            self.states[index] = *state;
        }
        self.current = snapshot.slot;
        self.button = snapshot.button;
        self.tools = snapshot.tool_fingers.checked_sub(1).map_or(0, |bit| 1 << bit.min(4));
        self.stream = Stream::Live;
    }
}
