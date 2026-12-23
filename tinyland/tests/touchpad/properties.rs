use std::collections::BTreeMap;
use std::time::Duration;

use tinyland::touchpad::{
    replay, Axis, Button, ButtonState, Config, DeviceInfo, Output, RawEvent, Record, RecordKind, Role, SlotState,
    Snapshot, SyncStatus, ThreeFingers, Timestamp, Touchpad, Trace, Vec2, MAX_CONTACTS,
};

use crate::pad::{device, Pad, ABS, DROPPED, KEY, LEFT, MAJOR, PRESSURE, REPORT, SLOT, SYN, TRACKING_ID, TRIPLETAP, X, Y};

const SEQUENCES: u64 = 12_000;

struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self { Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1) }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 16
    }

    fn below(&mut self, limit: u64) -> u64 { self.next() % limit }

    fn chance(&mut self, percent: u64) -> bool { self.below(100) < percent }

    fn between(&mut self, low: f64, high: f64) -> f64 { low + (high - low) * self.below(10_001) as f64 / 10_000.0 }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T { items[self.below(items.len() as u64) as usize] }

    fn value(&mut self) -> i32 {
        match self.below(6) {
            0 => i32::MIN,
            1 => i32::MAX,
            2 => -1,
            3 => self.below(20) as i32,
            4 => self.next() as i32,
            _ => self.below(4400) as i32,
        }
    }
}

/// Checks that an output stream is well formed.
#[derive(Default)]
struct Checker {
    held: Option<Button>,
    scrolling: Option<(bool, bool)>,
    pinching: bool,
    swiping: bool,
    holding: bool,
    seen: BTreeMap<&'static str, u64>,
}

impl Checker {
    fn take(&mut self, output: Output) {
        assert!(!self.holding || matches!(output, Output::HoldEnd { .. }), "{output:?} inside a hold");
        let finite = |vector: Vec2| vector.x.is_finite() && vector.y.is_finite();
        let name = match output {
            Output::Motion { accelerated, unaccelerated } => {
                assert!(finite(accelerated) && finite(unaccelerated), "{output:?}");
                assert!(!self.pinching && !self.swiping && self.scrolling.is_none(), "motion inside a gesture");
                "motion"
            }
            Output::Scroll { delta } => {
                assert!(finite(delta), "{output:?}");
                assert!(!self.pinching && !self.swiping, "scroll inside a gesture");
                let axes = self.scrolling.get_or_insert((false, false));
                axes.0 |= delta.x != 0.0;
                axes.1 |= delta.y != 0.0;
                "scroll"
            }
            Output::ScrollStop { horizontal, vertical } => {
                assert_eq!(self.scrolling.take(), Some((horizontal, vertical)), "a stop names the axes that moved");
                "scroll stop"
            }
            Output::Button { button, state: ButtonState::Pressed } => {
                assert_eq!(self.held.replace(button), None, "pressed while another press is open");
                "press"
            }
            Output::Button { button, state: ButtonState::Released } => {
                assert_eq!(self.held.take(), Some(button), "released a button that was not pressed");
                "release"
            }
            Output::PinchBegin => {
                assert!(!std::mem::replace(&mut self.pinching, true) && !self.swiping && self.scrolling.is_none());
                "pinch begin"
            }
            Output::PinchUpdate { scale, delta } => {
                assert!(self.pinching && scale.is_finite() && scale > 0.0 && finite(delta), "{output:?}");
                "pinch update"
            }
            Output::PinchEnd { scale, .. } => {
                assert!(std::mem::take(&mut self.pinching) && scale.is_finite(), "{output:?}");
                "pinch end"
            }
            Output::SwipeBegin { .. } => {
                assert!(!std::mem::replace(&mut self.swiping, true) && !self.pinching && self.scrolling.is_none());
                assert_eq!(self.held, None, "a swipe competes with a drag");
                "swipe begin"
            }
            Output::SwipeUpdate { progress, velocity, delta } => {
                assert!(self.swiping && progress.is_finite() && velocity.is_finite() && finite(delta), "{output:?}");
                "swipe update"
            }
            Output::SwipeEnd { progress, velocity, .. } => {
                assert!(std::mem::take(&mut self.swiping) && progress.is_finite() && velocity.is_finite(), "{output:?}");
                "swipe end"
            }
            Output::HoldBegin { fingers } => {
                assert!(fingers >= 2 && !self.pinching && !self.swiping && self.scrolling.is_none(), "{output:?}");
                assert_eq!(self.held, None, "a hold under a button");
                self.holding = true;
                "hold begin"
            }
            Output::HoldEnd { .. } => {
                assert!(std::mem::take(&mut self.holding), "a hold that never began ended");
                "hold end"
            }
        };
        *self.seen.entry(name).or_default() += 1;
    }

    fn assert_closed(&self) {
        assert!(self.held.is_none() && self.scrolling.is_none() && !self.pinching && !self.swiping && !self.holding, "left open");
    }
}

fn moves(output: &Output) -> bool {
    matches!(
        output,
        Output::Motion { .. } | Output::Scroll { .. } | Output::PinchUpdate { .. } | Output::SwipeUpdate { .. }
    )
}

fn has_finger(touchpad: &Touchpad) -> bool { touchpad.contacts().any(|contact| contact.role == Role::Finger) }

fn random_axis(random: &mut Random) -> Axis {
    Axis { min: random.value(), max: random.value(), resolution: random.pick(&[0, 0, 1, 40, -5, i32::MAX]) }
}

fn random_device(random: &mut Random) -> DeviceInfo {
    if random.chance(50) { return DeviceInfo { slots: random.below(6) as u8, ..device() }; }
    DeviceInfo {
        x: random_axis(random),
        y: random_axis(random),
        pressure: random.chance(50).then(|| random_axis(random)),
        touch_major: random.chance(50).then(|| random_axis(random)),
        slots: random.next() as u8,
        clickpad: random.chance(50),
    }
}

fn random_config(random: &mut Random) -> Config {
    if random.chance(50) { return Config::default(); }
    let mut number = || random.pick(&[f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0, 1.0, 12.0, 1e300]);
    let (pointer_speed, scroll_speed, palm_edge) = (number(), number(), number());
    let (palm_size, thumb_zone, swipe_distance) = (number(), number(), number());
    let mut time = || random.pick(&[Duration::ZERO, Duration::from_millis(180), Duration::MAX]);
    let (tap_timeout, drag_timeout, typing_timeout) = (time(), time(), time());
    Config {
        pointer_speed,
        scroll_speed,
        natural_scroll: random.chance(50),
        tap_to_click: random.chance(80),
        tap_and_drag: random.chance(80),
        tap_timeout,
        drag_timeout,
        click_by_finger_count: random.chance(80),
        palm_edge,
        palm_size,
        thumb_zone,
        disable_while_typing: random.chance(80),
        typing_timeout,
        swipe_distance,
        three_fingers: random.pick(&[ThreeFingers::Swipe, ThreeFingers::Drag]),
    }
}

fn random_event(random: &mut Random) -> RawEvent {
    let (kind, code) = random.pick(&[
        (SYN, REPORT), (SYN, REPORT), (SYN, REPORT), (SYN, REPORT), (SYN, DROPPED), (SYN, 9),
        (KEY, LEFT), (KEY, 0x145), (KEY, 0x148), (KEY, 0x14d), (KEY, TRIPLETAP), (KEY, 0x14f), (KEY, 30),
        (ABS, SLOT), (ABS, SLOT), (ABS, MAJOR), (ABS, PRESSURE), (ABS, 0), (2, 0),
        (ABS, X), (ABS, X), (ABS, X), (ABS, Y), (ABS, Y), (ABS, Y), (ABS, TRACKING_ID), (ABS, TRACKING_ID),
    ]);
    let value = match (kind, code) {
        (KEY, _) => random.below(2) as i32,
        (ABS, SLOT) if random.chance(90) => random.below(5) as i32,
        (ABS, X | Y) if random.chance(80) => 1200 + random.below(400) as i32,
        _ => random.value(),
    };
    RawEvent { kind, code, value }
}

fn random_snapshot(random: &mut Random) -> Snapshot {
    let mut contacts = [SlotState::EMPTY; MAX_CONTACTS];
    for contact in &mut contacts {
        if random.chance(20) {
            *contact = SlotState {
                tracking_id: random.value(),
                x: random.value(),
                y: random.value(),
                pressure: random.value(),
                touch_major: random.value(),
            };
        }
    }
    Snapshot { slot: random.value(), button: random.chance(30), tool_fingers: random.next() as u8, contacts }
}

#[test]
fn arbitrary_input_gives_well_formed_output() {
    for seed in 0..SEQUENCES {
        let random = &mut Random::new(seed + 1);
        let mut touchpad = Touchpad::new(random_device(random), random_config(random));
        let mut checker = Checker::default();
        let mut time = random.pick(&[0, 1_000_000, u64::MAX - 1_000_000]);
        for _ in 0..random.below(200) {
            time = match random.below(40) {
                0 => random.next(),
                1 => time.saturating_add(1_000_000),
                _ => time.saturating_add(random.below(4_000)),
            };
            let now = Timestamp::from_micros(time);
            let before = has_finger(&touchpad);
            let mut moved = false;
            let mut sink = |output: Output| {
                moved |= moves(&output);
                checker.take(output);
            };
            match random.below(50) {
                0 => touchpad.key_press(now, &mut sink),
                1 => touchpad.advance(now, &mut sink),
                2 => touchpad.resync(now, &random_snapshot(random), &mut sink),
                3 if random.chance(20) => touchpad.reset(now, &mut sink),
                _ => {
                    let status = touchpad.event(now, random_event(random), &mut sink);
                    if status == SyncStatus::NeedsSnapshot && random.chance(70) {
                        touchpad.resync(now, &random_snapshot(random), &mut sink);
                    }
                }
            }
            assert!(!moved || before || has_finger(&touchpad), "seed {seed}: motion without a finger");
        }
        touchpad.reset(Timestamp::from_micros(time), &mut |output| checker.take(output));
        checker.assert_closed();
        assert_eq!(touchpad.next_deadline(), None);
    }
}

/// Hands that land, glide together, pinch, rest, click, type and lift at random.
fn random_hand(random: &mut Random) -> Trace {
    let mut pad = Pad::new();
    let mut down = [false; 5];
    for _ in 0..random.below(12) + 4 {
        match random.below(10) {
            0..=3 => {
                for (slot, touching) in down.iter_mut().enumerate().take(random.below(4) as usize + 1) {
                    if *touching { continue; }
                    let x = if random.chance(25) { random.pick(&[2.0, 108.0]) } else { random.between(8.0, 100.0) };
                    let size = if random.chance(10) { 30.0 } else { 8.0 };
                    pad.size(slot, size).down(slot, x, random.between(2.0, 69.0));
                    *touching = true;
                    if random.chance(30) { pad.frame(); }
                }
                pad.frame();
            }
            4..=6 => {
                let common = (random.between(-2.0, 2.0), random.between(-2.0, 2.0));
                let spread = if random.chance(30) { random.between(-1.0, 1.0) } else { 0.0 };
                let steps: Vec<(usize, f64, f64)> = (0..5).filter(|slot| down[*slot]).map(|slot| {
                    if random.chance(20) { return (slot, random.between(-2.0, 2.0), random.between(-2.0, 2.0)); }
                    let sign = if slot % 2 == 0 { spread } else { -spread };
                    (slot, common.0 + sign, common.1 + sign)
                }).collect();
                pad.glide(&steps, random.below(20) as usize + 1);
            }
            7 => {
                let kept = random.below(3) as usize;
                for (slot, touching) in down.iter_mut().enumerate().skip(kept) {
                    if std::mem::take(touching) { pad.up(slot); }
                }
                pad.frame();
            }
            8 => {
                pad.button(true).frame().wait(random.below(100)).button(false).frame();
            }
            _ => {
                if random.chance(50) { pad.key(); }
            }
        }
        if random.chance(20) { pad.wait(random.below(400)); }
    }
    pad.trace
}

struct Observed {
    outputs: Vec<(Timestamp, Output)>,
    /// Indices of records that touch a contact after it was marked as a palm.
    palm_records: Vec<bool>,
}

fn observe(trace: &Trace, config: Config) -> Observed {
    let mut touchpad = Touchpad::new(trace.device, config);
    let mut outputs = Vec::new();
    let mut palm_records = Vec::new();
    let mut slot = 0;
    for Record { time, kind } in &trace.records {
        while let Some(deadline) = touchpad.next_deadline().filter(|deadline| deadline <= time) {
            touchpad.advance(deadline, &mut |output| outputs.push((deadline, output)));
        }
        let mut palm = false;
        let mut sink = |output| outputs.push((*time, output));
        match kind {
            RecordKind::Event(event) => {
                if (event.kind, event.code) == (ABS, SLOT) { slot = event.value as usize; }
                let moves = event.kind == ABS && [X, Y, MAJOR].contains(&event.code);
                palm = moves && touchpad.contacts().any(|contact| contact.slot == slot && contact.role == Role::Palm);
                let status = touchpad.event(*time, *event, &mut sink);
                assert_eq!(status, SyncStatus::Synced);
            }
            RecordKind::KeyPress => touchpad.key_press(*time, &mut sink),
            RecordKind::Resync(_) => panic!("hands do not lose events"),
        }
        palm_records.push(palm);
    }
    while let Some(deadline) = touchpad.next_deadline() {
        touchpad.advance(deadline, &mut |output| outputs.push((deadline, output)));
    }
    Observed { outputs, palm_records }
}

#[test]
fn random_hands_are_well_formed_and_palm_movement_changes_nothing() {
    let mut seen = BTreeMap::new();
    let mut frozen = 0_u64;
    for seed in 0..SEQUENCES {
        let trace = random_hand(&mut Random::new(seed + 1));
        let three_fingers = if seed % 2 == 0 { ThreeFingers::Swipe } else { ThreeFingers::Drag };
        let config = Config { three_fingers, ..Config::default() };
        let observed = observe(&trace, config);
        assert_eq!(observed.outputs, replay(&trace, config), "seed {seed}: replay is deterministic");
        for (_, output) in &observed.outputs {
            let Output::SwipeBegin { fingers, .. } = output else { continue };
            assert_eq!(*fingers, if three_fingers == ThreeFingers::Swipe { 3 } else { 4 }, "seed {seed}");
        }

        let mut checker = Checker::default();
        for (_, output) in &observed.outputs { checker.take(*output); }
        for (name, count) in checker.seen { *seen.entry(name).or_insert(0) += count; }

        let kept = trace.records.iter().zip(&observed.palm_records).filter(|(_, palm)| !**palm);
        let records: Vec<Record> = kept.map(|(record, _)| record.clone()).collect();
        frozen += (trace.records.len() - records.len()) as u64;
        // A kept lift or landing in the slot still ends the palm; only its movement is gone.
        let still = Trace { device: trace.device, records };
        assert_eq!(replay(&still, config), observed.outputs, "seed {seed}: a palm had an effect");
    }
    assert_eq!(seen.len(), 13, "every kind of output occurs: {seen:?}");
    assert!(seen.values().all(|count| *count > 100), "{seen:?}");
    assert!(frozen > 10_000, "palms moved in many sequences: {frozen}");
}

#[test]
fn engine_owns_no_heap_memory() {
    fn assert_copy<T: Copy>(_: &T) {}
    assert_copy(&Touchpad::new(device(), Config::default()));
}
