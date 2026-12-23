use tinyland::touchpad::ThreeFingers;

use crate::pad::Pad;

/// One hand movement, and what each reader of the same events makes of it.
pub struct Scenario {
    pub name: &'static str,
    pub three_fingers: ThreeFingers,
    /// The compositor is stopped while the fingers move, so the kernel drops events.
    pub stalled: bool,
    pub play: fn(&mut Pad),
    pub engine: &'static str,
    /// What a Wayland client and the control socket are told, where that is not what the engine says.
    pub client: Option<&'static str>,
    /// What libinput says instead of the engine, and why.
    pub libinput: Option<(&'static str, &'static str)>,
}

const PLAIN: Scenario = Scenario {
    name: "",
    three_fingers: ThreeFingers::Swipe,
    stalled: false,
    play: |_| {},
    engine: "",
    client: None,
    libinput: None,
};

const DRAG: Scenario = Scenario { three_fingers: ThreeFingers::Drag, ..PLAIN };

const HOLDS_SOONER: &str = "libinput also holds with one finger, and sooner, so a hold can come before a tap, a click or a movement";
const STOPS_BOTH: &str = "libinput ends scrolling on both axes at once; here only an axis that scrolled stops";

fn land(pad: &mut Pad, fingers: usize) {
    for finger in 0..fingers {
        pad.down(finger, 28.0 + 16.0 * finger as f64, 30.0 + 2.0 * (finger % 2) as f64);
    }
    pad.frame();
}

fn lift(pad: &mut Pad, fingers: std::ops::Range<usize>) {
    for finger in fingers {
        pad.up(finger);
    }
    pad.frame();
}

fn glide(pad: &mut Pad, fingers: usize, (dx, dy): (f64, f64), frames: usize) {
    let steps: Vec<(usize, f64, f64)> = (0..fingers).map(|finger| (finger, dx, dy)).collect();
    pad.glide(&steps, frames);
}

fn sweep(pad: &mut Pad, fingers: usize, step: (f64, f64), frames: usize) {
    land(pad, fingers);
    glide(pad, fingers, step, frames);
    lift(pad, 0..fingers);
}

pub const SCENARIOS: &[Scenario] = &[
    Scenario { name: "pointer", play: |pad| sweep(pad, 1, (0.5, 0.0), 30), engine: "move right", ..PLAIN },
    Scenario { name: "tap", play: |pad| { pad.tap(1); }, engine: "press left, release left", libinput: Some(("hold 1, hold ended, press left, release left", HOLDS_SOONER)), ..PLAIN },
    Scenario { name: "two-finger-tap", play: |pad| { pad.tap(2); }, engine: "press right, release right", libinput: Some(("hold 2, hold ended, press right, release right", HOLDS_SOONER)), ..PLAIN },
    Scenario { name: "three-finger-tap", play: |pad| { pad.tap(3); }, engine: "press middle, release middle", ..PLAIN },
    Scenario {
        name: "tap-and-drag",
        play: |pad| {
            pad.tap(1).wait(60);
            pad.down(0, 50.0, 30.0).frame().wait(30);
            glide(pad, 1, (-0.5, 0.0), 30);
            pad.up(0).frame();
        },
        engine: "press left, move left, release left",
        libinput: Some(("hold 1, hold ended, press left, move left, release left", HOLDS_SOONER)),
        ..PLAIN
    },
    Scenario {
        name: "click",
        play: |pad| {
            pad.down(0, 50.0, 30.0).frame().wait(300);
            pad.button(true).frame().wait(50);
            pad.button(false).frame().wait(50);
            pad.up(0).frame();
        },
        engine: "press left, release left",
        libinput: Some(("hold 1, hold ended, press left, release left", HOLDS_SOONER)),
        ..PLAIN
    },
    Scenario {
        name: "two-finger-click",
        play: |pad| {
            land(pad, 2);
            pad.wait(50).button(true).frame().wait(50);
            pad.button(false).frame().wait(50);
            lift(pad, 0..2);
        },
        engine: "press right, release right",
        libinput: Some(("hold 2, hold ended, press right, release right", HOLDS_SOONER)),
        ..PLAIN
    },
    Scenario { name: "scroll-down", play: |pad| sweep(pad, 2, (0.0, -0.6), 30), engine: "scroll down, stop vertical", libinput: Some(("scroll down, stop both", STOPS_BOTH)), ..PLAIN },
    Scenario { name: "scroll-sideways", play: |pad| sweep(pad, 2, (0.6, 0.0), 30), engine: "scroll left, stop horizontal", libinput: Some(("scroll left, stop both", STOPS_BOTH)), ..PLAIN },
    Scenario {
        name: "pinch",
        play: |pad| {
            land(pad, 2);
            pad.glide(&[(0, -0.5, 0.0), (1, 0.5, 0.0)], 30);
            lift(pad, 0..2);
        },
        engine: "pinch 2, spread, pinch ended",
        ..PLAIN
    },
    Scenario {
        name: "hold",
        play: |pad| {
            land(pad, 2);
            pad.wait(500);
            lift(pad, 0..2);
        },
        engine: "hold 2, hold ended",
        ..PLAIN
    },
    Scenario {
        name: "hold-then-scroll",
        play: |pad| {
            land(pad, 2);
            pad.wait(500);
            glide(pad, 2, (0.0, 0.6), 30);
            lift(pad, 0..2);
        },
        engine: "hold 2, hold cancelled, scroll up, stop vertical",
        libinput: Some(("hold 2, hold cancelled, scroll up, stop both", STOPS_BOTH)),
        ..PLAIN
    },
    Scenario {
        name: "resting-palm",
        play: |pad| {
            pad.down(0, 1.5, 15.0).frame();
            glide(pad, 1, (0.0, 0.5), 60);
            pad.up(0).frame();
        },
        engine: "",
        ..PLAIN
    },
    Scenario { name: "swipe-up", play: |pad| sweep(pad, 3, (0.0, -0.8), 30), engine: "swipe 3, swipe up, swipe ended", ..PLAIN },
    Scenario { name: "swipe-to-the-next-workspace", play: |pad| sweep(pad, 3, (-1.0, 0.0), 35), engine: "swipe 3, swipe left, swipe ended", client: Some("workspace 2"), ..PLAIN },
    Scenario { name: "swipe-back", play: |pad| sweep(pad, 3, (1.0, 0.0), 35), engine: "swipe 3, swipe right, swipe ended", client: Some("workspace 1"), ..PLAIN },
    Scenario {
        name: "swipe-that-pauses-and-returns",
        play: |pad| {
            land(pad, 3);
            glide(pad, 3, (-1.0, 0.0), 25);
            pad.wait(3000);
            glide(pad, 3, (1.0, 0.0), 20);
            pad.wait(200);
            lift(pad, 0..3);
        },
        engine: "swipe 3, swipe left, swipe cancelled",
        libinput: Some(("swipe 3, swipe left, swipe ended", "libinput reports only that the fingers lifted; how far a swipe must go is left to the compositor")),
        client: Some(""),
        ..PLAIN
    },
    Scenario {
        name: "lost-events",
        stalled: true,
        play: |pad| {
            land(pad, 1);
            for _ in 0..20 {
                glide(pad, 1, (0.5, 0.0), 10);
                glide(pad, 1, (-0.5, 0.0), 10);
            }
            lift(pad, 0..1);
            pad.wait(1000);
            pad.down(1, 60.0, 30.0).frame();
            pad.glide(&[(1, -0.5, 0.0)], 30);
            pad.up(1).frame();
        },
        engine: "move left",
        libinput: Some(("hold 1, hold cancelled, move left", HOLDS_SOONER)),
        ..PLAIN
    },
    Scenario { name: "three-finger-drag", play: |pad| sweep(pad, 3, (0.5, 0.0), 30), engine: "press left, move right, release left", ..DRAG },
    Scenario {
        name: "drag-with-a-new-grip",
        play: |pad| {
            sweep(pad, 3, (0.5, 0.0), 20);
            pad.wait(100);
            sweep(pad, 3, (0.5, 0.0), 20);
        },
        engine: "press left, move right, release left",
        ..DRAG
    },
    Scenario {
        name: "drag-that-loses-a-finger",
        play: |pad| {
            land(pad, 3);
            glide(pad, 3, (-0.5, 0.0), 20);
            lift(pad, 2..3);
            glide(pad, 2, (-0.5, 0.0), 20);
            lift(pad, 0..2);
        },
        engine: "press left, move left, release left",
        ..DRAG
    },
    Scenario { name: "three-finger-tap-with-dragging", play: |pad| { pad.tap(3); }, engine: "press middle, release middle", ..DRAG },
    Scenario { name: "four-finger-swipe", play: |pad| sweep(pad, 4, (-0.7, 0.0), 40), engine: "swipe 4, swipe left, swipe ended", client: Some("workspace 2"), ..DRAG },
    Scenario { name: "four-finger-swipe-back", play: |pad| sweep(pad, 4, (0.7, 0.0), 40), engine: "swipe 4, swipe right, swipe ended", client: Some("workspace 1"), ..DRAG },
];
