use std::fmt::Write;

use tinyland::touchpad::{Button, ButtonState, GestureOutcome, Output, SwipeAxis, Vec2};

/// Something that a touchpad did, in terms that the engine, a Wayland client and libinput share.
#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    Motion(Vec2),
    Button(Button, bool),
    Scroll(Vec2),
    ScrollStop { horizontal: bool, vertical: bool },
    Begin(&'static str, u32),
    Moved(&'static str, Vec2),
    Scaled(f64),
    End { gesture: &'static str, cancelled: bool },
    Workspace(u32),
}

fn button(button: Button) -> &'static str {
    match button {
        Button::Left => "left",
        Button::Right => "right",
        Button::Middle => "middle",
    }
}

fn direction(sum: Vec2) -> &'static str {
    match (sum.x.abs() > sum.y.abs(), sum.x > 0.0, sum.y > 0.0) {
        (true, true, _) => "right",
        (true, false, _) => "left",
        (false, _, true) => "down",
        (false, _, false) => "up",
    }
}

fn describe(seen: &Seen) -> String {
    match seen {
        Seen::Motion(sum) => format!("move {}", direction(*sum)),
        Seen::Button(code, down) => format!("{} {}", if *down { "press" } else { "release" }, button(*code)),
        Seen::Scroll(sum) => format!("scroll {}", direction(*sum)),
        Seen::ScrollStop { horizontal: true, vertical: true } => "stop both".into(),
        Seen::ScrollStop { horizontal: true, .. } => "stop horizontal".into(),
        Seen::ScrollStop { .. } => "stop vertical".into(),
        Seen::Begin(gesture, fingers) => format!("{gesture} {fingers}"),
        Seen::Moved(gesture, sum) => format!("{gesture} {}", direction(*sum)),
        Seen::Scaled(scale) => if *scale > 1.0 { "spread".into() } else { "squeeze".into() },
        Seen::End { gesture, cancelled } => format!("{gesture} {}", if *cancelled { "cancelled" } else { "ended" }),
        Seen::Workspace(number) => format!("workspace {number}"),
    }
}

/// Joins runs of small movements and names what is left, in order.
pub fn summary(events: impl IntoIterator<Item = Seen>) -> String {
    let mut merged: Vec<Seen> = Vec::new();
    for event in events {
        match (merged.last_mut(), &event) {
            (Some(Seen::Motion(sum)), Seen::Motion(more)) | (Some(Seen::Scroll(sum)), Seen::Scroll(more)) => *sum += *more,
            (Some(Seen::Moved(kind, sum)), Seen::Moved(other, more)) if kind == other => *sum += *more,
            (Some(Seen::Scaled(scale)), Seen::Scaled(latest)) => *scale = *latest,
            _ => merged.push(event),
        }
    }
    let mut text = String::new();
    for event in &merged {
        let separator = if text.is_empty() { "" } else { ", " };
        write!(text, "{separator}{}", describe(event)).expect("a string takes any text");
    }
    text
}

/// What an engine output looks like to a client. A pinch also moves its centre, which says nothing here.
pub fn seen(output: Output) -> Seen {
    let ended = |gesture, outcome| Seen::End { gesture, cancelled: outcome == GestureOutcome::Cancelled };
    match output {
        Output::Motion { accelerated, .. } => Seen::Motion(accelerated),
        Output::Button { button, state } => Seen::Button(button, state == ButtonState::Pressed),
        Output::Scroll { delta } => Seen::Scroll(delta),
        Output::ScrollStop { horizontal, vertical } => Seen::ScrollStop { horizontal, vertical },
        Output::PinchBegin => Seen::Begin("pinch", 2),
        Output::PinchUpdate { scale, .. } => Seen::Scaled(scale),
        Output::PinchEnd { outcome, .. } => ended("pinch", outcome),
        Output::SwipeBegin { axis: SwipeAxis::Horizontal | SwipeAxis::Vertical, fingers } => Seen::Begin("swipe", fingers.into()),
        Output::SwipeUpdate { delta, .. } => Seen::Moved("swipe", delta),
        Output::SwipeEnd { outcome, .. } => ended("swipe", outcome),
        Output::HoldBegin { fingers } => Seen::Begin("hold", fingers.into()),
        Output::HoldEnd { outcome } => ended("hold", outcome),
    }
}
