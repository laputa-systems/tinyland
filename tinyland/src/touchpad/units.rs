use std::ops::{Add, AddAssign, Mul, Sub};
use std::time::Duration;

/// A time in microseconds on whichever monotonic clock the caller uses for every call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(u64);

impl Timestamp {
    pub const fn from_micros(micros: u64) -> Self { Self(micros) }

    pub const fn as_micros(self) -> u64 { self.0 }

    /// The time since `earlier`, or zero when `earlier` is later.
    pub const fn since(self, earlier: Self) -> Duration { Duration::from_micros(self.0.saturating_sub(earlier.0)) }

    /// This time plus `delay`, saturating at the largest representable time.
    pub fn after(self, delay: Duration) -> Self {
        Self(self.0.saturating_add(u64::try_from(delay.as_micros()).unwrap_or(u64::MAX)))
    }
}

/// A two-dimensional quantity: x grows to the right and y grows towards the user.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f64,
    pub y: f64,
}

impl Vec2 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    pub const fn new(x: f64, y: f64) -> Self { Self { x, y } }

    pub fn length(self) -> f64 { self.x.hypot(self.y) }
}

impl Add for Vec2 {
    type Output = Self;
    fn add(self, other: Self) -> Self { Self::new(self.x + other.x, self.y + other.y) }
}

impl AddAssign for Vec2 {
    fn add_assign(&mut self, other: Self) { *self = *self + other; }
}

impl Sub for Vec2 {
    type Output = Self;
    fn sub(self, other: Self) -> Self { Self::new(self.x - other.x, self.y - other.y) }
}

impl Mul<f64> for Vec2 {
    type Output = Self;
    fn mul(self, factor: f64) -> Self { Self::new(self.x * factor, self.y * factor) }
}
