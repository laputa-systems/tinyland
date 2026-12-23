use std::time::Duration;

use tinyland::touchpad::{
    replay, Axis, Button, ButtonState, Config, DeviceInfo, Output, RawEvent, Record, RecordKind, SlotState, Snapshot,
    Timestamp, Trace, Vec2,
};

pub const SYN: u16 = 0;
pub const KEY: u16 = 1;
pub const ABS: u16 = 3;
pub const REPORT: u16 = 0;
pub const DROPPED: u16 = 3;
pub const LEFT: u16 = 0x110;
pub const TRIPLETAP: u16 = 0x14e;
pub const SLOT: u16 = 0x2f;
pub const MAJOR: u16 = 0x30;
pub const X: u16 = 0x35;
pub const Y: u16 = 0x36;
pub const TRACKING_ID: u16 = 0x39;
pub const PRESSURE: u16 = 0x3a;

pub const UNITS: f64 = 40.0;
pub const FRAME_MS: u64 = 10;

/// 110 mm by 70 mm, 40 units per millimetre, reporting contact size.
pub fn device() -> DeviceInfo {
    DeviceInfo {
        x: Axis { min: 0, max: 4400, resolution: 40 },
        y: Axis { min: 0, max: 2800, resolution: 40 },
        pressure: None,
        touch_major: Some(Axis { min: 0, max: 2000, resolution: 40 }),
        slots: 5,
        clickpad: true,
    }
}

/// Writes a trace the way a finger would: positions in millimetres, one frame every 10 ms.
pub struct Pad {
    pub trace: Trace,
    time: u64,
    next_id: i32,
    slot: i32,
    /// Where each finger is, in millimetres.
    pub at: [Vec2; 5],
}

impl Pad {
    pub fn new() -> Self { Self::on(device()) }

    pub fn on(device: DeviceInfo) -> Self {
        Self {
            trace: Trace { device, records: Vec::new() },
            time: 1_000_000,
            next_id: 100,
            slot: 0,
            at: [Vec2::ZERO; 5],
        }
    }

    pub fn record(&mut self, kind: RecordKind) {
        self.trace.records.push(Record { time: Timestamp::from_micros(self.time), kind });
    }

    pub fn raw(&mut self, kind: u16, code: u16, value: i32) {
        self.record(RecordKind::Event(RawEvent { kind, code, value }));
    }

    pub fn select(&mut self, slot: usize) {
        let slot = i32::try_from(slot).expect("small slot");
        if slot != self.slot { self.raw(ABS, SLOT, slot); }
        self.slot = slot;
    }

    pub fn place(&mut self, slot: usize, x: f64, y: f64) {
        self.select(slot);
        self.at[slot] = Vec2::new(x, y);
        self.raw(ABS, X, (x * UNITS).round() as i32);
        self.raw(ABS, Y, (y * UNITS).round() as i32);
    }

    pub fn down(&mut self, slot: usize, x: f64, y: f64) -> &mut Self {
        self.select(slot);
        self.raw(ABS, TRACKING_ID, self.next_id);
        self.next_id += 1;
        self.place(slot, x, y);
        self
    }

    pub fn size(&mut self, slot: usize, mm: f64) -> &mut Self {
        self.select(slot);
        self.raw(ABS, MAJOR, (mm * UNITS) as i32);
        self
    }

    pub fn up(&mut self, slot: usize) -> &mut Self {
        self.select(slot);
        self.raw(ABS, TRACKING_ID, -1);
        self
    }

    pub fn button(&mut self, down: bool) -> &mut Self {
        self.raw(KEY, LEFT, i32::from(down));
        self
    }

    pub fn frame(&mut self) -> &mut Self {
        self.raw(SYN, REPORT, 0);
        self.wait(FRAME_MS)
    }

    pub fn wait(&mut self, ms: u64) -> &mut Self {
        self.time += ms * 1000;
        self
    }

    pub fn key(&mut self) -> &mut Self {
        self.record(RecordKind::KeyPress);
        self
    }

    /// Moves each listed finger by its step in every frame.
    pub fn glide(&mut self, steps: &[(usize, f64, f64)], frames: usize) -> &mut Self {
        for _ in 0..frames {
            for &(slot, dx, dy) in steps {
                let to = self.at[slot] + Vec2::new(dx, dy);
                self.place(slot, to.x, to.y);
            }
            self.frame();
        }
        self
    }

    /// Lands and lifts fingers side by side, 50 ms apart.
    pub fn tap(&mut self, fingers: usize) -> &mut Self {
        for slot in 0..fingers { self.down(slot, 35.0 + 15.0 * slot as f64, 30.0); }
        self.frame().wait(40);
        for slot in 0..fingers { self.up(slot); }
        self.frame()
    }

    /// The kernel state of the listed fingers, as `EVIOCGMTSLOTS` would return it.
    pub fn snapshot(&self, held: &[(usize, i32)], button: bool) -> Snapshot {
        let mut snapshot = Snapshot { slot: self.slot, button, ..Snapshot::EMPTY };
        for &(slot, tracking_id) in held {
            let at = self.at[slot];
            snapshot.contacts[slot] = SlotState {
                tracking_id,
                x: (at.x * UNITS) as i32,
                y: (at.y * UNITS) as i32,
                pressure: 0,
                touch_major: 0,
            };
        }
        snapshot
    }

    pub fn overflow(&mut self) -> &mut Self {
        self.raw(SYN, DROPPED, 0);
        self.raw(ABS, X, 4000);
        self.raw(SYN, REPORT, 0);
        self
    }

    pub fn play(&self) -> Played { self.play_with(Config::default()) }

    /// Replays through the text format, so every behaviour test also covers it.
    pub fn play_with(&self, config: Config) -> Played {
        let trace: Trace = self.trace.to_string().parse().expect("a written trace parses");
        assert_eq!(trace, self.trace, "a trace survives its text form");
        Played(replay(&trace, config))
    }
}

pub struct Played(pub Vec<(Timestamp, Output)>);

impl Played {
    pub fn outputs(&self) -> impl Iterator<Item = Output> + '_ { self.0.iter().map(|(_, output)| *output) }

    pub fn motion(&self) -> Vec2 {
        self.outputs().fold(Vec2::ZERO, |sum, output| match output {
            Output::Motion { accelerated, .. } => sum + accelerated,
            _ => sum,
        })
    }

    pub fn plain_motion(&self) -> Vec2 {
        self.outputs().fold(Vec2::ZERO, |sum, output| match output {
            Output::Motion { unaccelerated, .. } => sum + unaccelerated,
            _ => sum,
        })
    }

    pub fn scroll(&self) -> Vec2 {
        self.outputs().fold(Vec2::ZERO, |sum, output| match output {
            Output::Scroll { delta } => sum + delta,
            _ => sum,
        })
    }

    pub fn stops(&self) -> Vec<(bool, bool)> {
        self.outputs().filter_map(|output| match output {
            Output::ScrollStop { horizontal, vertical } => Some((horizontal, vertical)),
            _ => None,
        }).collect()
    }

    /// Button changes with milliseconds since the start of the trace.
    pub fn buttons(&self) -> Vec<(u64, Button, bool)> {
        self.0.iter().filter_map(|(time, output)| match output {
            Output::Button { button, state } => {
                let at = time.since(Timestamp::from_micros(1_000_000));
                Some((at.as_millis() as u64, *button, *state == ButtonState::Pressed))
            }
            _ => None,
        }).collect()
    }

    /// Only button changes, without times.
    pub fn clicks(&self) -> Vec<(Button, bool)> {
        self.buttons().into_iter().map(|(_, button, down)| (button, down)).collect()
    }

    pub fn has(&self, wanted: impl Fn(&Output) -> bool) -> bool { self.0.iter().any(|(_, output)| wanted(output)) }

    pub fn is_silent(&self) -> bool { self.0.is_empty() }
}

pub fn ms(ms: u64) -> Duration { Duration::from_millis(ms) }
