use crate::server::gestures::MAX_GESTURES_PER_CLIENT;
use super::*;
use crate::input::{engine_time, monotonic_now, TouchpadInput};
use crate::touchpad::{Axis, DeviceInfo, RawEvent};
use std::time::SystemTime;

const PAD: InputId = InputId(5);
const UNITS: f64 = 40.0;
const POINTER_AXIS_SOURCE: u16 = 6;
const POINTER_AXIS_STOP: u16 = 7;
const FROM_FINGERS: u32 = 1;
const KEY_A: u16 = 30;
const BEGIN: u16 = 0;
const UPDATE: u16 = 1;
const END: u16 = 2;
const HOLD_END: u16 = 1;
const WIDTH: i32 = 200;

/// Fingers on a clickpad of 110 mm by 70 mm. Positions are millimetres; every frame takes 10 ms.
pub(super) struct Pad {
    now: SystemTime,
    next_id: i32,
    at: [(f64, f64); 5],
    waiting: Option<Vec<(SystemTime, InputEvent)>>,
}

impl Pad {
    pub(super) fn attach(w: &mut World) -> Self {
        let device = DeviceInfo {
            x: Axis { min: 0, max: 4400, resolution: 40 },
            y: Axis { min: 0, max: 2800, resolution: 40 },
            pressure: None,
            touch_major: None,
            slots: 5,
            clickpad: true,
        };
        let mut pad = Pad { now: monotonic_now(), next_id: 1, at: [(0.0, 0.0); 5], waiting: None };
        pad.send(w, TouchpadInput::Attached(device));
        pad
    }

    fn send(&mut self, w: &mut World, input: TouchpadInput) {
        let event = InputEvent::Touchpad(engine_time(self.now), input);
        match &mut self.waiting {
            Some(waiting) => waiting.push((self.now, event)),
            None => assert!(w.f.state.input_event(PAD, event)),
        }
    }

    fn raw(&mut self, w: &mut World, kind: u16, code: u16, value: i32) {
        self.send(w, TouchpadInput::Event(RawEvent { kind, code, value }));
    }

    fn place(&mut self, w: &mut World, finger: usize, (x, y): (f64, f64)) {
        self.at[finger] = (x, y);
        self.raw(w, 3, 0x35, (x * UNITS) as i32);
        self.raw(w, 3, 0x36, (y * UNITS) as i32);
    }

    fn frame(&mut self, w: &mut World) {
        self.raw(w, 0, 0, 0);
        self.rest(w, 10);
    }

    pub(super) fn rest(&mut self, w: &mut World, milliseconds: u64) {
        self.now += Duration::from_millis(milliseconds);
        if self.waiting.is_none() {
            w.f.state.advance_touchpads(self.now);
            w.drain();
        }
    }

    pub(super) fn land(&mut self, w: &mut World, fingers: usize) {
        for finger in 0..fingers {
            self.raw(w, 3, 0x2f, finger as i32);
            self.raw(w, 3, 0x39, self.next_id);
            self.next_id += 1;
            self.place(w, finger, (25.0 + 15.0 * finger as f64, 30.0));
        }
        self.frame(w);
    }

    pub(super) fn glide(&mut self, w: &mut World, fingers: usize, (dx, dy): (f64, f64), frames: usize) {
        self.spread(w, &vec![(dx, dy); fingers], frames);
    }

    fn spread(&mut self, w: &mut World, steps: &[(f64, f64)], frames: usize) {
        for _ in 0..frames {
            for (finger, (dx, dy)) in steps.iter().enumerate() {
                self.raw(w, 3, 0x2f, finger as i32);
                let (x, y) = self.at[finger];
                self.place(w, finger, (x + dx, y + dy));
            }
            self.frame(w);
        }
    }

    pub(super) fn lift(&mut self, w: &mut World, fingers: std::ops::Range<usize>) {
        for finger in fingers {
            self.raw(w, 3, 0x2f, finger as i32);
            self.raw(w, 3, 0x39, -1);
        }
        self.frame(w);
    }

    fn click(&mut self, w: &mut World, down: bool) {
        self.raw(w, 1, BTN_LEFT, i32::from(down));
        self.frame(w);
    }
}

struct Listener {
    swipe: u32,
    pinch: u32,
    hold: u32,
}

impl World {
    fn listen_to_gestures(&mut self, app: usize) -> Listener {
        let manager = self.bind(app, "zwp_pointer_gestures_v1", 3);
        let (swipe, pinch, hold) = (self.id(app), self.id(app), self.id(app));
        let pointer = self.apps[app].pointer;
        self.call(app, manager, 0, &[swipe, pointer]);
        self.call(app, manager, 1, &[pinch, pointer]);
        self.call(app, manager, 3, &[hold, pointer]);
        self.take_events(app);
        Listener { swipe, pinch, hold }
    }

    fn heard(&mut self, app: usize, object: u32) -> Vec<(u16, Vec<u32>)> {
        self.take_events(app).into_iter().filter(|(from, _, _)| *from == object).map(|(_, opcode, args)| (opcode, args)).collect()
    }

    fn shown_workspace(&self) -> usize {
        self.f.state.desktop.as_ref().unwrap().layout.visible_workspace()
    }

    fn present_after(&mut self, elapsed: Duration) {
        assert!(self.f.state.presentable(Instant::now() + elapsed));
        self.f.state.submit_damage();
        self.f.state.complete_frame(1);
        assert!(self.f.state.framebuffer == self.f.state.compose(), "damage-tracked output differs from a full composition");
    }

    fn settle_workspaces(&mut self) {
        self.present();
        if self.f.state.swiping() {
            self.present_after(Duration::from_secs(2));
        }
        self.drain();
        assert!(!self.f.state.swiping());
    }

    /// The columns of the output that show each of two fills, along a line that crosses their windows.
    fn columns(&self, left: u8, right: u8) -> (Vec<i32>, Vec<i32>) {
        let of = |fill| (0..WIDTH).filter(|x| self.at(*x, 50) == fill).collect();
        (of(left), of(right))
    }
}

/// One maximized-looking tile on each of the first three workspaces, with the second one visible.
fn three_workspaces(config: &str) -> (World, Pad, [(usize, usize); 3]) {
    let mut w = World::new((WIDTH as u32, 100), config);
    let app = w.connect();
    let windows = [0, 1, 2].map(|index| {
        w.act(Action::Workspace(index));
        w.open(app, 10 * (index as u8 + 1))
    });
    w.act(Action::Workspace(1));
    w.present();
    w.take_events(app);
    let pad = Pad::attach(&mut w);
    (w, pad, windows)
}

#[test]
fn one_finger_moves_the_pointer_and_a_tap_clicks_when_its_time_is_up() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    w.open(app, 10);
    w.f.move_pointer(50.0, 50.0);
    w.pointer_events(app);
    let mut pad = Pad::attach(&mut w);

    pad.land(&mut w, 1);
    pad.glide(&mut w, 1, (0.5, 0.0), 10);
    pad.lift(&mut w, 0..1);
    let events = w.pointer_events(app);
    assert!(events.len() > 5 && events.iter().all(|opcode| *opcode == POINTER_MOTION), "{events:?}");
    let (x, y) = w.f.state.pointer.position;
    assert!(x > 55.0 && y == 50.0, "{x} {y}");

    pad.rest(&mut w, 500);
    assert_eq!(w.f.state.touchpad_timeout(), None, "an idle touchpad needs no wake-up");
    pad.land(&mut w, 1);
    pad.lift(&mut w, 0..1);
    assert_eq!(w.pointer_events(app), [POINTER_BUTTON]);
    assert!(w.f.state.wake_within(Instant::now()).is_some(), "the release must not wait for another event");
    pad.rest(&mut w, 500);
    assert_eq!(w.pointer_events(app), [POINTER_BUTTON]);
    assert!(w.f.state.pointer.pressed.is_empty());
}

#[test]
fn two_fingers_scroll_with_a_stop_and_nothing_follows_the_lift() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    w.open(app, 10);
    w.f.move_pointer(50.0, 50.0);
    let mut pad = Pad::attach(&mut w);
    let pointer = w.apps[app].pointer;
    w.heard(app, pointer);

    pad.land(&mut w, 2);
    pad.glide(&mut w, 2, (0.0, 1.0), 10);
    let scrolled = w.heard(app, pointer);
    assert!(scrolled.len() >= 3 * 5, "{scrolled:?}");
    for group in scrolled.chunks(3) {
        assert_eq!(group[0], (POINTER_AXIS_SOURCE, vec![FROM_FINGERS]));
        assert_eq!((group[1].0, group[1].1[1]), (POINTER_AXIS, 0), "vertical only");
        assert!((group[1].1[2] as i32) < 0, "content follows the fingers");
        assert_eq!(group[2].0, POINTER_FRAME);
    }

    pad.lift(&mut w, 0..2);
    let stop = w.heard(app, pointer);
    assert_eq!(stop.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>(), [POINTER_AXIS_SOURCE, POINTER_AXIS_STOP, POINTER_FRAME]);
    assert_eq!((stop[0].1[0], stop[1].1[1]), (FROM_FINGERS, 0));
    for _ in 0..100 {
        pad.rest(&mut w, 10);
    }
    assert!(w.heard(app, pointer).is_empty(), "momentum belongs to the client");
}

#[test]
fn a_scroll_that_changes_surface_does_not_stop_on_one_that_never_scrolled() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    w.open(a, 10);
    w.open(b, 20);
    w.f.move_pointer(50.0, 50.0);
    let mut pad = Pad::attach(&mut w);
    pad.land(&mut w, 2);
    pad.glide(&mut w, 2, (0.0, 1.0), 10);
    w.f.move_pointer(150.0, 50.0);
    w.pointer_events(a);
    pad.lift(&mut w, 0..2);
    assert!(w.pointer_events(a).is_empty());
}

#[test]
fn pinches_swipes_and_holds_reach_the_client_under_the_pointer() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    w.open(b, 20);
    w.f.move_pointer(150.0, 50.0);
    let (listener, other) = (w.listen_to_gestures(a), w.listen_to_gestures(b));
    let surface = w.window(first).surface;
    let mut pad = Pad::attach(&mut w);

    pad.land(&mut w, 2);
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 12);
    pad.lift(&mut w, 0..2);
    let pinch = w.heard(a, listener.pinch);
    assert_eq!((pinch[0].0, pinch[0].1[2], pinch[0].1[3]), (BEGIN, surface, 2));
    let updates = &pinch[1..pinch.len() - 1];
    assert!(updates.len() > 5 && updates.iter().all(|(opcode, args)| *opcode == UPDATE && args[4] == 0), "{pinch:?}");
    assert!(updates.windows(2).all(|pair| pair[0].1[3] < pair[1].1[3]) && updates[0].1[3] > 256, "the scale grows from one");
    assert_eq!((pinch[pinch.len() - 1].0, pinch[pinch.len() - 1].1[2]), (END, 0));

    pad.rest(&mut w, 500);
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (0.0, 1.0), 12);
    pad.lift(&mut w, 0..3);
    let swipe = w.heard(a, listener.swipe);
    assert_eq!((swipe[0].0, swipe[0].1[2], swipe[0].1[3]), (BEGIN, surface, 3));
    assert!(swipe[1..swipe.len() - 1].iter().all(|(opcode, args)| *opcode == UPDATE && args[1] == 0 && args[2] as i32 > 0), "{swipe:?}");
    assert_eq!((swipe[swipe.len() - 1].0, swipe[swipe.len() - 1].1[2]), (END, 0), "a client decides for itself how far is enough");
    assert_eq!(w.shown_workspace(), 0);

    pad.rest(&mut w, 500);
    pad.land(&mut w, 2);
    pad.rest(&mut w, 300);
    let hold = w.heard(a, listener.hold);
    assert_eq!((hold.len(), hold[0].0, hold[0].1[2], hold[0].1[3]), (1, BEGIN, surface, 2));
    pad.glide(&mut w, 2, (0.0, 1.0), 10);
    let hold = w.heard(a, listener.hold);
    assert_eq!((hold.len(), hold[0].0, hold[0].1[2]), (1, HOLD_END, 1), "scrolling cancels the hold");
    pad.lift(&mut w, 0..2);

    let heard: Vec<u32> = w.take_events(b).into_iter().map(|(object, _, _)| object).collect();
    assert!([other.swipe, other.pinch, other.hold].iter().all(|object| !heard.contains(object)));
}

#[test]
fn a_gesture_ends_once_when_its_surface_loses_the_pointer() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    w.open(b, 20);
    w.f.move_pointer(150.0, 50.0);
    let (listener, other) = (w.listen_to_gestures(a), w.listen_to_gestures(b));
    let mut pad = Pad::attach(&mut w);

    pad.land(&mut w, 2);
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 8);
    w.heard(a, listener.pinch);
    w.f.move_pointer(50.0, 50.0);
    let events = w.take_events(a);
    let ended = events.iter().position(|(object, opcode, args)| *object == listener.pinch && *opcode == END && args[2] == 1).unwrap();
    let left = events.iter().position(|(object, opcode, _)| *object == w.apps[a].pointer && *opcode == POINTER_LEAVE).unwrap();
    assert!(ended < left, "the gesture ends before the pointer leaves");
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 4);
    pad.lift(&mut w, 0..2);
    assert!(w.heard(a, listener.pinch).is_empty() && w.heard(b, other.pinch).is_empty());

    w.f.move_pointer(150.0, 50.0);
    pad.rest(&mut w, 500);
    pad.land(&mut w, 2);
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 8);
    w.ask(first, 0, &[]);
    w.settle();
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 4);
    pad.lift(&mut w, 0..2);
    let ends = w.heard(a, listener.pinch).iter().filter(|(opcode, _)| *opcode == END).count();
    assert_eq!(ends, 1);
}

#[test]
fn a_gesture_ends_when_its_surface_is_destroyed_and_nothing_is_below_it() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let window = w.open(app, 10);
    let listener = w.listen_to_gestures(app);
    // The window takes no input itself, a child of it does.
    let (compositor, parent) = (w.apps[app].compositor, w.window(window).surface);
    let subcompositor = w.bind(app, "wl_subcompositor", 1);
    let (region, child, role) = (w.id(app), w.id(app), w.id(app));
    w.call(app, compositor, 1, &[region]);
    w.call(app, parent, 5, &[region]);
    w.call(app, compositor, 0, &[child]);
    w.call(app, subcompositor, 1, &[role, child, parent]);
    w.call(app, role, 5, &[]);
    w.apps[app].windows.push(Window {
        surface: child, xdg: 0, top: 0, fill: 30, natural: (60, 40),
        configured: (0, 0), states: Vec::new(), unanswered: Vec::new(), configures: 0, closed: 0,
    });
    w.paint((app, 1), (60, 40));
    w.commit(window);
    w.f.move_pointer(30.0, 30.0);
    assert_eq!(w.f.state.pointer.focus.as_ref().map(|focus| focus.protocol_id()), Some(child));

    let mut pad = Pad::attach(&mut w);
    pad.land(&mut w, 2);
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 8);
    assert!(!w.heard(app, listener.pinch).is_empty());
    w.call(app, child, 0, &[]);
    assert_eq!(w.f.state.pointer.focus, None);
    let ends = w.heard(app, listener.pinch).iter().filter(|(opcode, args)| *opcode == END && args[2] == 1).count();
    assert_eq!(ends, 1);
}

#[test]
fn a_gesture_object_destroyed_during_its_gesture_hears_no_more() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    w.open(app, 10);
    w.f.move_pointer(50.0, 50.0);
    let listener = w.listen_to_gestures(app);
    let mut pad = Pad::attach(&mut w);
    pad.land(&mut w, 2);
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 8);
    assert!(!w.heard(app, listener.pinch).is_empty());
    w.call(app, listener.pinch, 0, &[]);
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 4);
    pad.lift(&mut w, 0..2);
    assert!(w.heard(app, listener.pinch).is_empty());
}

#[test]
fn a_client_may_not_hoard_gesture_objects() {
    let mut w = World::new((200, 100), "");
    let (greedy, other) = (w.connect(), w.connect());
    let manager = w.bind(greedy, "zwp_pointer_gestures_v1", 3);
    let pointer = w.apps[greedy].pointer;
    let refused = |events: &Events| events.iter().any(|(object, opcode, _)| *object == 1 && *opcode == 0);
    for _ in 0..2 * MAX_GESTURES_PER_CLIENT {
        let object = w.id(greedy);
        assert!(!refused(&w.call(greedy, manager, 0, &[object, pointer])));
        w.call(greedy, object, 0, &[]);
    }
    for _ in 0..MAX_GESTURES_PER_CLIENT {
        let object = w.id(greedy);
        assert!(!refused(&w.call(greedy, manager, 1, &[object, pointer])));
    }
    let object = w.id(greedy);
    assert!(refused(&w.call(greedy, manager, 3, &[object, pointer])));
    w.listen_to_gestures(other);
    w.open(other, 10);
}

#[cfg(feature = "physical")]
mod typing {
    use super::*;
    use crate::seat::Session;
    use crate::server::physical::{InputRead, Seat, SeatDevices};

    struct Batches(Vec<Vec<(InputId, InputRead)>>);

    impl SeatDevices for Batches {
        fn read_inputs(&mut self) -> Result<Vec<(InputId, InputRead)>, String> { Ok(self.0.pop().unwrap_or_default()) }
        fn remove_input(&mut self, _id: InputId, _broker: Option<&Session<'_>>) {}
        fn input_count(&self) -> usize { 2 }
        fn release(&mut self, _broker: &Session<'_>) -> Result<(), String> { Ok(()) }
        fn open_inputs(&mut self, _broker: Option<&Session<'_>>) {}
        fn open_display(&mut self, _broker: Option<&Session<'_>>) -> Result<(u32, u32), String> { unreachable!() }
        fn close_display(&mut self, _broker: Option<&Session<'_>>) {}
        fn has_display(&self) -> bool { true }
        fn display_noticed(&mut self) -> bool { false }
        fn display_is_current(&self) -> bool { true }
        fn look(&mut self, _now: std::time::Instant) -> Vec<InputId> { Vec::new() }
        fn open_queued(&mut self, _broker: Option<&Session<'_>>) {}
        fn has_pointer(&self) -> bool { true }
    }

    #[test]
    fn typing_makes_the_touchpad_ignore_the_palm_but_a_modifier_does_not() {
        for (code, ignored) in [(KEY_A, true), (KEY_SHIFT, false)] {
            let mut w = World::new((200, 100), "");
            let app = w.connect();
            w.open(app, 10);
            w.f.move_pointer(50.0, 50.0);
            let resting = w.f.state.pointer.position;
            let mut pad = Pad::attach(&mut w);
            let typed = (pad.now, InputEvent::Key { code, down: true });
            pad.now += Duration::from_millis(5);
            pad.waiting = Some(Vec::new());
            pad.land(&mut w, 1);
            pad.glide(&mut w, 1, (0.5, 0.0), 10);
            let moved = pad.waiting.take().unwrap();
            let read = vec![(PAD, InputRead::Events(moved)), (InputId(1), InputRead::Events(vec![typed]))];
            let mut seat = Seat::new(None, Batches(vec![read]));
            seat.service_inputs(&mut w.f.state).unwrap();
            assert_eq!(w.f.state.pointer.position == resting, ignored, "key {code}");
        }
    }
}

#[test]
fn losing_the_touchpad_ends_what_it_was_doing_and_leaves_the_mouse_alone() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    w.open(app, 10);
    w.f.move_pointer(50.0, 50.0);
    let listener = w.listen_to_gestures(app);
    let mut pad = Pad::attach(&mut w);
    w.button(BTN_RIGHT, true);
    pad.land(&mut w, 2);
    pad.spread(&mut w, &[(-0.8, 0.0), (0.8, 0.0)], 8);
    w.f.state.input_lost(PAD);
    let pinch = w.heard(app, listener.pinch);
    assert_eq!((pinch[pinch.len() - 1].0, pinch[pinch.len() - 1].1[2]), (END, 1));
    assert_eq!(w.f.state.pointer.pressed, [BTN_RIGHT]);
    assert_eq!(w.f.state.touchpad_timeout(), None);
    w.button(BTN_RIGHT, false);

    let mut pad = Pad::attach(&mut w);
    pad.land(&mut w, 1);
    pad.click(&mut w, true);
    assert_eq!(w.f.state.pointer.pressed, [BTN_LEFT]);
    w.f.state.suspend_input();
    assert!(w.f.state.pointer.pressed.is_empty());
    w.pointer_events(app);
    pad.glide(&mut w, 1, (1.0, 0.0), 5);
    assert!(w.pointer_events(app).is_empty(), "a suspended touchpad starts again from its next attachment");
}

#[test]
fn workspaces_follow_three_fingers_turn_back_with_them_and_settle_on_the_next() {
    let (mut w, mut pad, windows) = three_workspaces("");
    w.f.move_pointer(100.0, 50.0);
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (-1.0, 0.0), 20);
    w.present();
    let (home, next) = w.columns(20, 30);
    assert!(home.len() > 50 && next.len() > 30 && home.last() < next.first(), "{home:?} {next:?}");
    assert_eq!(w.f.state.pointer.focus, None);
    assert_eq!(w.shown_workspace(), 1, "nothing changes before the fingers lift");

    pad.glide(&mut w, 3, (1.0, 0.0), 10);
    w.present();
    assert!(w.columns(20, 30).0.len() > home.len(), "the workspaces turn back with the fingers");
    pad.glide(&mut w, 3, (1.0, 0.0), 20);
    w.present();
    let (previous, home) = w.columns(10, 20);
    assert!(previous.len() > 20 && previous.last() < home.first(), "{previous:?} {home:?}");

    pad.glide(&mut w, 3, (-1.0, 0.0), 45);
    pad.lift(&mut w, 0..3);
    w.assert_focused(windows[2]);
    assert_eq!(w.shown_workspace(), 2);
    assert!(w.f.state.swiping() && w.f.state.wake_within(Instant::now()).is_some());
    let mut before = 0;
    for step in 0..6 {
        w.present_after(Duration::from_millis(16 * step));
        let shown = w.columns(20, 30).1.len();
        assert!(shown >= before, "the workspace moves only towards its place");
        before = shown;
    }
    w.settle_workspaces();
    assert_eq!(w.columns(20, 30).0.len(), 0);
    assert_eq!(w.f.state.pointer.focus.as_ref().map(|id| id.protocol_id()), Some(w.window(windows[2]).surface));
}

#[test]
fn a_short_swipe_returns_and_the_outer_workspaces_are_the_ends() {
    let (mut w, mut pad, _) = three_workspaces("");
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (-0.4, 0.0), 25);
    pad.rest(&mut w, 200);
    pad.lift(&mut w, 0..3);
    assert_eq!(w.shown_workspace(), 1);
    w.settle_workspaces();
    assert_eq!(w.columns(10, 30), (vec![], vec![]));

    w.act(Action::Workspace(0));
    w.present();
    let resting = w.f.state.framebuffer.clone();
    pad.rest(&mut w, 500);
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (1.0, 0.0), 40);
    w.present();
    assert!(w.f.state.framebuffer == resting, "there is nothing left of the first workspace");
    pad.lift(&mut w, 0..3);
    assert_eq!(w.shown_workspace(), 0);
    w.settle_workspaces();
}

#[test]
fn a_new_swipe_catches_the_workspaces_while_they_settle() {
    let (mut w, mut pad, _) = three_workspaces("");
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (-1.5, 0.0), 20);
    pad.lift(&mut w, 0..3);
    assert_eq!(w.shown_workspace(), 2);
    w.present();
    w.present_after(Duration::from_millis(20));

    pad.rest(&mut w, 50);
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (-0.5, 0.0), 8);
    w.present_after(Duration::from_secs(10));
    let (home, next) = w.columns(20, 30);
    assert!(w.f.state.swiping() && !home.is_empty() && next.len() > home.len(), "{home:?} {next:?}");

    pad.glide(&mut w, 3, (-1.5, 0.0), 20);
    pad.lift(&mut w, 0..3);
    assert_eq!(w.shown_workspace(), 3);
    w.settle_workspaces();
    assert_eq!(w.columns(20, 30), (vec![], vec![]));
}

#[test]
fn whatever_interrupts_a_swipe_leaves_one_workspace_in_place() {
    type Interruption = fn(&mut World, &mut Pad);
    let interruptions: [(&str, Interruption, usize); 6] = [
        ("mouse click", |w, _| { w.button(BTN_LEFT, true); w.button(BTN_LEFT, false); }, 1),
        ("clickpad click", |w, pad| { pad.click(w, true); pad.click(w, false); }, 1),
        ("workspace command", |w, _| w.act(Action::Workspace(4)), 4),
        ("other command", |w, _| w.act(Action::Focus(Step::Next)), 1),
        ("vt switch", |w, _| w.f.state.suspend_input(), 1),
        ("unplugging", |w, _| w.f.state.input_lost(PAD), 1),
    ];
    for released in [false, true] {
        for (name, interrupt, expected) in interruptions {
            let (mut w, mut pad, _) = three_workspaces("");
            w.f.move_pointer(100.0, 50.0);
            pad.land(&mut w, 3);
            pad.glide(&mut w, 3, (-1.0, 0.0), 20);
            w.present();
            let expected = if released && expected == 1 { 2 } else { expected };
            if released {
                pad.glide(&mut w, 3, (-1.0, 0.0), 15);
                pad.lift(&mut w, 0..3);
                w.present();
                w.present_after(Duration::from_millis(16));
            }
            assert!(w.f.state.swiping(), "{name}");
            w.pointer_events(0);
            interrupt(&mut w, &mut pad);
            if name.ends_with("click") {
                let events = w.pointer_events(0);
                assert_eq!(events, [POINTER_ENTER, POINTER_BUTTON, POINTER_BUTTON], "{name}");
            }
            assert_eq!(w.shown_workspace(), expected, "{name}");
            assert_eq!(w.f.state.swiping(), name == "unplugging", "{name}");
            if name == "unplugging" {
                w.settle_workspaces();
            } else {
                w.present();
            }
            if !released {
                if name != "clickpad click" {
                    pad.glide(&mut w, 3, (-1.0, 0.0), 20);
                }
                pad.lift(&mut w, 0..3);
            }
            assert_eq!((w.shown_workspace(), w.f.state.swiping()), (expected, false), "{name}: the same fingers start nothing new");
            let resting = w.f.state.framebuffer.clone();
            w.f.state.last_scene = None;
            w.f.state.pending_present = true;
            w.present();
            assert!(w.f.state.framebuffer == resting, "{name}");
        }
    }
}

#[test]
fn a_client_that_exits_during_a_swipe_does_not_stop_it() {
    let (mut w, mut pad, windows) = three_workspaces("");
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (-1.0, 0.0), 20);
    w.present();
    for window in &windows[1..] {
        w.ask(*window, 0, &[]);
        w.settle();
        w.present();
        assert!(w.f.state.swiping());
    }
    pad.glide(&mut w, 3, (-1.0, 0.0), 15);
    pad.lift(&mut w, 0..3);
    w.settle_workspaces();
    assert_eq!((w.shown_workspace(), w.f.state.active_surface()), (2, None));
}

#[test]
fn a_held_button_keeps_the_workspaces_still() {
    let (mut w, mut pad, _) = three_workspaces("");
    w.f.move_pointer(100.0, 50.0);
    w.button(BTN_LEFT, true);
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (-1.5, 0.0), 30);
    assert!(!w.f.state.swiping());
    pad.lift(&mut w, 0..3);
    assert_eq!(w.shown_workspace(), 1);
}

#[test]
fn with_three_finger_dragging_four_fingers_switch_workspaces() {
    let (mut w, mut pad, _) = three_workspaces("three-fingers drag\n");
    w.f.move_pointer(50.0, 50.0);
    w.pointer_events(0);
    pad.land(&mut w, 3);
    pad.glide(&mut w, 3, (0.5, 0.0), 20);
    assert_eq!(w.f.state.pointer.pressed, [BTN_LEFT]);
    assert!(w.f.state.pointer.position.0 > 60.0 && !w.f.state.swiping());
    pad.lift(&mut w, 0..3);
    pad.rest(&mut w, 1000);
    let events = w.pointer_events(0);
    assert_eq!(events.iter().filter(|opcode| **opcode == POINTER_BUTTON).count(), 2);
    assert_eq!((events.last(), w.shown_workspace()), (Some(&POINTER_BUTTON), 1));

    pad.land(&mut w, 4);
    pad.glide(&mut w, 4, (-0.7, 0.0), 50);
    assert!(w.f.state.swiping() && w.f.state.pointer.pressed.is_empty());
    pad.lift(&mut w, 0..4);
    w.settle_workspaces();
    assert_eq!(w.shown_workspace(), 2);
}
