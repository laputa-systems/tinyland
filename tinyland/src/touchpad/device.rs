use super::slots::SlotState;
use super::Config;
use super::Vec2;

/// Size assumed for an axis when neither position axis reports a resolution.
const ASSUMED_SIZE: Vec2 = Vec2::new(100.0, 60.0);
const MIN_WIDTH_FOR_EDGE_ZONES: f64 = 70.0;
const MIN_HEIGHT_FOR_THUMB_ZONE: f64 = 50.0;
const PALM_PRESSURE: f64 = 0.6;

/// The range of one absolute axis, as `EVIOCGABS` reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Axis {
    pub min: i32,
    pub max: i32,
    /// Units per millimetre, or 0 when the device does not say.
    pub resolution: i32,
}

/// What the engine needs to know about a touchpad.
///
/// When only one position axis has a resolution, the other uses the same one. When neither has, the pad is
/// taken to be 100 mm by 60 mm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub x: Axis,
    pub y: Axis,
    pub pressure: Option<Axis>,
    pub touch_major: Option<Axis>,
    /// Number of multitouch slots. Fingers beyond it are counted from `BTN_TOOL_*`.
    pub slots: u8,
    /// `INPUT_PROP_BUTTONPAD`: the pad itself is the button, so clicks go by finger count.
    pub clickpad: bool,
}

#[derive(Clone, Copy, Debug)]
struct Scale {
    min: f64,
    max: f64,
    per_mm: f64,
}

impl Scale {
    fn new(axis: Axis, other: Axis, assumed: f64) -> Self {
        let (min, max) = (f64::from(axis.min), f64::from(axis.max.max(axis.min)));
        let per_mm = if axis.resolution > 0 {
            f64::from(axis.resolution)
        } else if other.resolution > 0 {
            f64::from(other.resolution)
        } else if max > min {
            (max - min) / assumed
        } else {
            1.0
        };
        Self { min, max, per_mm }
    }

    fn to_mm(self, value: i32) -> f64 { (f64::from(value).clamp(self.min, self.max) - self.min) / self.per_mm }

    fn size(self) -> f64 { (self.max - self.min) / self.per_mm }
}

/// Device units, zones and thresholds in millimetres.
#[derive(Clone, Copy, Debug)]
pub(super) struct Geometry {
    x: Scale,
    y: Scale,
    pressure_limit: Option<f64>,
    major_per_mm: Option<f64>,
    palm_size: f64,
    edge: f64,
    thumb_line: f64,
}

impl Geometry {
    pub(super) fn new(device: &DeviceInfo, config: &Config) -> Self {
        let x = Scale::new(device.x, device.y, ASSUMED_SIZE.x);
        let y = Scale::new(device.y, device.x, ASSUMED_SIZE.y);
        let major_per_mm = device.touch_major.map(|axis| {
            if axis.resolution > 0 { f64::from(axis.resolution) } else { x.per_mm }
        });
        let pressure_limit = device.pressure.filter(|axis| axis.max > axis.min).map(|axis| {
            f64::from(axis.min) + PALM_PRESSURE * (f64::from(axis.max) - f64::from(axis.min))
        });
        Self {
            x,
            y,
            pressure_limit: if major_per_mm.is_some() { None } else { pressure_limit },
            major_per_mm,
            palm_size: config.palm_size,
            edge: if x.size() >= MIN_WIDTH_FOR_EDGE_ZONES { config.palm_edge } else { 0.0 },
            thumb_line: if y.size() >= MIN_HEIGHT_FOR_THUMB_ZONE { y.size() - config.thumb_zone } else { y.size() },
        }
    }

    pub(super) fn position(&self, slot: &SlotState) -> Vec2 { Vec2::new(self.x.to_mm(slot.x), self.y.to_mm(slot.y)) }

    pub(super) fn is_palm_sized(&self, slot: &SlotState) -> bool {
        self.major_per_mm.is_some_and(|per_mm| f64::from(slot.touch_major) / per_mm >= self.palm_size)
            || self.pressure_limit.is_some_and(|limit| f64::from(slot.pressure) >= limit)
    }

    pub(super) fn in_side_zone(&self, position: Vec2) -> bool {
        position.x < self.edge || position.x > self.x.size() - self.edge
    }

    pub(super) fn in_top_zone(&self, position: Vec2) -> bool { position.y < self.edge }

    pub(super) fn in_thumb_zone(&self, position: Vec2) -> bool { position.y > self.thumb_line }
}
