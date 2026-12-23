use super::Vec2;

/// A logical pointer button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    /// The evdev code, which `wl_pointer.button` also uses.
    pub const fn code(self) -> u16 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ButtonState {
    Pressed,
    Released,
}

/// How a pinch, swipe or hold ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GestureOutcome {
    /// The fingers lifted and, for a swipe, travelled or flicked far enough.
    Completed,
    /// The gesture was interrupted, or a swipe fell short or was reversed.
    Cancelled,
}

/// The axis a swipe is locked to when it begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwipeAxis {
    Horizontal,
    Vertical,
}

/// One result of touchpad input. Distances named pixels are logical pixels with sub-pixel precision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    /// Relative pointer motion in pixels, with and without acceleration.
    Motion { accelerated: Vec2, unaccelerated: Vec2 },
    /// Two-finger scrolling in pixels, for `wl_pointer` axis source `finger`. Positive y scrolls down.
    Scroll { delta: Vec2 },
    /// The end of finger scrolling on each axis that moved. Clients start kinetic scrolling here.
    ScrollStop { horizontal: bool, vertical: bool },
    Button { button: Button, state: ButtonState },
    PinchBegin,
    /// `scale` is the finger distance relative to the start of the pinch; `delta` moves its centre in pixels.
    PinchUpdate { scale: f64, delta: Vec2 },
    PinchEnd { outcome: GestureOutcome, scale: f64 },
    /// A swipe of three or four fingers, locked to `axis` until it ends.
    SwipeBegin { axis: SwipeAxis, fingers: u8 },
    /// `progress` is cumulative travel along the axis, where 1.0 is the configured swipe distance and positive
    /// is right or down. `velocity` is progress per second. `delta` is unaccelerated movement in pixels.
    SwipeUpdate { progress: f64, velocity: f64, delta: Vec2 },
    /// The final progress and release velocity, from which an animation can settle. `interrupted` tells a swipe
    /// that something else ended from one whose fingers lifted, however far they went.
    SwipeEnd { outcome: GestureOutcome, progress: f64, velocity: f64, interrupted: bool },
    /// Two or more fingers rest on the pad without tapping or moving, which stops kinetic scrolling.
    HoldBegin { fingers: u8 },
    /// Cancelled when the fingers went on to do something else.
    HoldEnd { outcome: GestureOutcome },
}
