use std::time::Duration;

/// What three fingers moving together do. A swipe with the other number of fingers does nothing, so dragging and
/// swiping never compete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThreeFingers {
    /// Three fingers swipe.
    #[default]
    Swipe,
    /// Three fingers drag with the left button and four fingers swipe.
    Drag,
}

impl ThreeFingers {
    pub(super) const fn swipe_fingers(self) -> usize {
        match self {
            Self::Swipe => 3,
            Self::Drag => 4,
        }
    }
}

/// User preferences for a touchpad. Distances are millimetres on the pad.
///
/// [`Touchpad::new`](super::Touchpad::new) replaces a non-finite number with its default and clamps the rest to
/// the range given on each field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    /// Multiplies accelerated pointer motion, from 0.1 to 10.
    pub pointer_speed: f64,
    /// Pixels scrolled for each millimetre of finger movement, from 0.1 to 100.
    pub scroll_speed: f64,
    /// Content follows the fingers, as on macOS, instead of the viewport.
    pub natural_scroll: bool,
    pub tap_to_click: bool,
    /// A tap followed at once by a held finger drags with the left button.
    pub tap_and_drag: bool,
    /// The longest contact that is still a tap. Two or more fingers that rest longer are a hold.
    pub tap_timeout: Duration,
    /// How long after a tap a new finger still starts a drag. The tap's button release waits this long.
    pub drag_timeout: Duration,
    /// Two and three fingers click right and middle. When off, every physical click is left.
    pub click_by_finger_count: bool,
    /// Width of the left, right and top palm zones, from 0 (off) to 20.
    pub palm_edge: f64,
    /// Contacts at least this long are palms, from 5 to 100. Needs a touchpad that reports contact size.
    pub palm_size: f64,
    /// Height of the zone at the bottom where a still contact beside another finger is a resting thumb,
    /// from 0 (off) to 40.
    pub thumb_zone: f64,
    pub disable_while_typing: bool,
    /// How long the touchpad stays quiet after the last key of continuous typing. A single key press uses at
    /// most 200 ms.
    pub typing_timeout: Duration,
    /// Finger travel that counts as swipe progress 1.0, from 5 to 500.
    pub swipe_distance: f64,
    pub three_fingers: ThreeFingers,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            pointer_speed: 1.0,
            scroll_speed: 8.0,
            natural_scroll: true,
            tap_to_click: true,
            tap_and_drag: true,
            tap_timeout: Duration::from_millis(180),
            drag_timeout: Duration::from_millis(200),
            click_by_finger_count: true,
            palm_edge: 5.0,
            palm_size: 22.0,
            thumb_zone: 12.0,
            disable_while_typing: true,
            typing_timeout: Duration::from_millis(500),
            swipe_distance: 50.0,
            three_fingers: ThreeFingers::default(),
        }
    }
}

fn bounded(value: f64, default: f64, low: f64, high: f64) -> f64 {
    if value.is_finite() { value.clamp(low, high) } else { default }
}

impl Config {
    pub(super) fn sanitized(self) -> Self {
        let default = Self::default();
        Self {
            pointer_speed: bounded(self.pointer_speed, default.pointer_speed, 0.1, 10.0),
            scroll_speed: bounded(self.scroll_speed, default.scroll_speed, 0.1, 100.0),
            palm_edge: bounded(self.palm_edge, default.palm_edge, 0.0, 20.0),
            palm_size: bounded(self.palm_size, default.palm_size, 5.0, 100.0),
            thumb_zone: bounded(self.thumb_zone, default.thumb_zone, 0.0, 40.0),
            swipe_distance: bounded(self.swipe_distance, default.swipe_distance, 5.0, 500.0),
            ..self
        }
    }
}
