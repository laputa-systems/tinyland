use tinyland::touchpad::{Axis, Button, Config, DeviceInfo, GestureOutcome, Output, RecordKind, SwipeAxis, ThreeFingers, Touchpad};

use crate::pad::{device, ms, Pad, Played, ABS, KEY, PRESSURE, TRACKING_ID, TRIPLETAP, X, Y};

const LEFT_CLICK: [(Button, bool); 2] = [(Button::Left, true), (Button::Left, false)];
const RIGHT_CLICK: [(Button, bool); 2] = [(Button::Right, true), (Button::Right, false)];
const MIDDLE_CLICK: [(Button, bool); 2] = [(Button::Middle, true), (Button::Middle, false)];

fn close(actual: f64, expected: f64) -> bool { (actual - expected).abs() <= 0.02 * expected.abs().max(1.0) }

fn swipe_ends(played: &Played) -> Vec<(GestureOutcome, f64, f64)> {
    played.outputs().filter_map(|output| match output {
        Output::SwipeEnd { outcome, progress, velocity, .. } => Some((outcome, progress, velocity)),
        _ => None,
    }).collect()
}

fn progress(played: &Played) -> Vec<f64> {
    played.outputs().filter_map(|output| match output {
        Output::SwipeUpdate { progress, .. } => Some(progress),
        _ => None,
    }).collect()
}

fn three_down(pad: &mut Pad) {
    pad.down(0, 40.0, 30.0).down(1, 55.0, 28.0).down(2, 70.0, 30.0).frame();
}

fn three_up(pad: &mut Pad) {
    pad.up(0).up(1).up(2).frame();
}

fn all(dx: f64, dy: f64) -> [(usize, f64, f64); 3] { [(0, dx, dy), (1, dx, dy), (2, dx, dy)] }

fn both(dx: f64, dy: f64) -> [(usize, f64, f64); 2] { [(0, dx, dy), (1, dx, dy)] }

#[test]
fn one_finger_moves_the_pointer() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 30.0).frame().glide(&[(0, 1.0, 0.5)], 20).up(0).frame();
    let played = pad.play();
    let plain = played.plain_motion();
    assert!(plain.x > 17.0 * 12.0 && plain.x <= 20.0 * 12.0, "{plain:?}");
    assert!(close(plain.y, plain.x / 2.0), "{plain:?}");
    assert!(played.outputs().all(|output| matches!(output, Output::Motion { .. })));
}

#[test]
fn faster_fingers_move_the_pointer_farther() {
    let travel = |step: f64, frames: usize| {
        let mut pad = Pad::new();
        pad.down(0, 20.0, 30.0).frame().wait(200).glide(&[(0, 0.0, 0.0)], 2).glide(&[(0, step, 0.0)], frames);
        let played = pad.play();
        (played.motion().x, played.plain_motion().x)
    };
    let (slow, slow_plain) = travel(0.1, 400);
    let (fast, fast_plain) = travel(4.0, 10);
    assert!(close(slow_plain, fast_plain), "{slow_plain} {fast_plain}");
    assert!(slow < slow_plain && fast > fast_plain && fast > 2.0 * slow, "{slow} {fast}");
}

#[test]
fn pointer_speed_scales_only_accelerated_motion() {
    let mut pad = Pad::new();
    pad.down(0, 20.0, 30.0).frame().glide(&[(0, 1.0, 0.0)], 20);
    let (normal, double) = (pad.play(), pad.play_with(Config { pointer_speed: 2.0, ..Config::default() }));
    assert!(close(double.motion().x, 2.0 * normal.motion().x));
    assert_eq!(double.plain_motion(), normal.plain_motion());
}

#[test]
fn two_fingers_scroll_with_sub_pixel_steps_and_one_stop() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 30.0).down(1, 55.0, 30.0).frame();
    pad.glide(&both(0.0, 0.1), 100).up(0).up(1).frame();
    let natural = pad.play();
    let scroll = natural.scroll();
    assert!(scroll.y < -8.0 * 8.0 && scroll.y >= -10.0 * 8.0, "{scroll:?}");
    assert_eq!(scroll.x, 0.0);
    assert!(natural.has(|output| matches!(output, Output::Scroll { delta } if delta.y.abs() < 1.0)));
    assert_eq!(natural.stops(), [(false, true)]);
    assert!(matches!(natural.outputs().last(), Some(Output::ScrollStop { .. })));
    assert_eq!(natural.plain_motion().length(), 0.0);
    assert!(natural.buttons().is_empty());

    let traditional = pad.play_with(Config { natural_scroll: false, ..Config::default() });
    assert_eq!(traditional.scroll().y, -scroll.y);
}

#[test]
fn scroll_keeps_its_axis_until_the_fingers_clearly_turn() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 10.0).down(1, 55.0, 10.0).frame().glide(&both(0.1, 1.0), 30);
    assert_eq!(pad.play().scroll().x, 0.0);
    pad.glide(&both(1.0, 0.0), 20).up(0).up(1).frame();
    let turned = pad.play();
    assert!(turned.scroll().x < -80.0, "{:?}", turned.scroll());
    assert_eq!(turned.stops(), [(true, true)]);
}

#[test]
fn finger_lifted_during_a_scroll_stops_it_without_moving_the_pointer() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 20.0).down(1, 55.0, 20.0).frame().glide(&both(0.0, 1.0), 10);
    pad.up(1).glide(&[(0, 0.0, 1.0)], 5);
    let lifted = pad.play();
    assert_eq!(lifted.stops(), [(false, true)]);
    assert_eq!(lifted.motion().length(), 0.0);

    pad.wait(150).glide(&[(0, 1.0, 0.0)], 10);
    assert!(pad.play().motion().x > 0.0, "the remaining finger points once it has settled");

    pad.down(1, 60.0, 35.0).frame().glide(&both(0.0, 1.0), 10).up(0).up(1).frame();
    assert_eq!(pad.play().stops().len(), 2, "a second finger starts a new scroll");
}

#[test]
fn taps_click_by_finger_count() {
    for (fingers, expected) in [(1, LEFT_CLICK), (2, RIGHT_CLICK), (3, MIDDLE_CLICK)] {
        let mut pad = Pad::new();
        pad.tap(fingers);
        let played = pad.play();
        assert_eq!(played.clicks(), expected);
        assert_eq!(played.0.len(), 2, "a tap does nothing else");
        assert!(pad.play_with(Config { tap_to_click: false, ..Config::default() }).is_silent());
    }
}

#[test]
fn fingers_landing_and_lifting_a_frame_apart_are_one_tap() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 30.0).frame().down(1, 55.0, 30.0).frame().down(2, 70.0, 30.0).frame().wait(30);
    pad.up(2).frame().up(0).frame().up(1).frame();
    assert_eq!(pad.play().clicks(), MIDDLE_CLICK);
}

#[test]
fn long_or_moving_touches_are_not_taps() {
    let mut long = Pad::new();
    long.down(0, 40.0, 30.0).frame().wait(200).up(0).frame();
    assert!(long.play().is_silent());

    let mut moving = Pad::new();
    moving.down(0, 40.0, 30.0).frame().glide(&[(0, 1.0, 0.0)], 3).up(0).frame();
    assert!(moving.play().buttons().is_empty());

    let mut rested = Pad::new();
    rested.down(0, 40.0, 30.0).frame().wait(400).down(1, 55.0, 30.0).frame().up(0).up(1).frame();
    assert!(rested.play().is_silent(), "a resting finger does not make the next one a two-finger tap");
}

#[test]
fn tap_release_waits_for_a_drag_then_times_out() {
    let mut pad = Pad::new();
    pad.tap(1);
    assert_eq!(pad.play().buttons(), [(50, Button::Left, true), (250, Button::Left, false)]);
    let plain = pad.play_with(Config { tap_and_drag: false, ..Config::default() });
    assert_eq!(plain.buttons(), [(50, Button::Left, true), (50, Button::Left, false)]);
}

#[test]
fn deadline_is_the_pending_tap_release() {
    let mut pad = Pad::new();
    pad.tap(1);
    let mut touchpad = Touchpad::new(device(), Config::default());
    let mut outputs = Vec::new();
    for record in &pad.trace.records {
        assert_eq!(touchpad.next_deadline(), None);
        let RecordKind::Event(event) = record.kind else { panic!("only device events") };
        let _ = touchpad.event(record.time, event, &mut |output| outputs.push(output));
    }
    let lifted = pad.trace.records.last().expect("events").time;
    let deadline = touchpad.next_deadline().expect("a pending release");
    assert_eq!(deadline, lifted.after(ms(200)));
    touchpad.advance(lifted.after(ms(199)), &mut |output| outputs.push(output));
    assert_eq!(outputs.len(), 1);
    touchpad.advance(deadline, &mut |output| outputs.push(output));
    assert_eq!(outputs.len(), 2);
    assert_eq!(touchpad.next_deadline(), None);
}

#[test]
fn tap_then_held_finger_drags() {
    let mut pad = Pad::new();
    pad.tap(1).wait(60).down(0, 40.0, 30.0).frame().glide(&[(0, 1.0, 0.0)], 40).wait(500).up(0).frame();
    let played = pad.play();
    assert_eq!(played.clicks(), LEFT_CLICK);
    let press = played.0.iter().position(|(_, output)| matches!(output, Output::Button { .. }));
    let release = played.0.iter().rposition(|(_, output)| matches!(output, Output::Button { .. }));
    assert_eq!((press, release), (Some(0), Some(played.0.len() - 1)), "all motion happens with the button down");
    assert!(played.motion().x > 100.0);
}

#[test]
fn tap_then_still_finger_holds_the_button() {
    let mut pad = Pad::new();
    pad.tap(1).wait(60).down(0, 40.0, 30.0).frame().wait(600).glide(&[(0, 0.0, 0.0)], 1).up(0).frame();
    assert_eq!(pad.play().buttons(), [(50, Button::Left, true), (740, Button::Left, false)]);
}

#[test]
fn two_quick_taps_are_a_double_click() {
    let mut pad = Pad::new();
    pad.tap(1).wait(60).tap(1);
    assert_eq!(pad.play().clicks(), [LEFT_CLICK, LEFT_CLICK].concat());
}

#[test]
fn tap_then_two_fingers_scrolls_instead_of_dragging() {
    let mut pad = Pad::new();
    pad.tap(1).wait(60).down(0, 40.0, 30.0).frame().down(1, 55.0, 30.0).frame();
    pad.glide(&both(0.0, 1.0), 15).up(0).up(1).frame();
    let played = pad.play();
    assert_eq!(played.clicks(), LEFT_CLICK);
    assert!(played.scroll().y < -80.0);
    assert_eq!(played.motion().length(), 0.0);
}

#[test]
fn physical_clicks_follow_the_finger_count() {
    for (fingers, expected) in [(1, LEFT_CLICK), (2, RIGHT_CLICK), (3, MIDDLE_CLICK)] {
        let mut pad = Pad::new();
        for slot in 0..fingers { pad.down(slot, 35.0 + 15.0 * slot as f64, 30.0); }
        pad.frame().wait(50).button(true).frame().wait(50).button(false).frame();
        for slot in 0..fingers { pad.up(slot); }
        pad.frame();
        assert_eq!(pad.play().clicks(), expected, "a click is not also a tap");
        assert_eq!(pad.play_with(Config { click_by_finger_count: false, ..Config::default() }).clicks(), LEFT_CLICK);

        pad.trace.device.clickpad = false;
        assert_eq!(pad.play().clicks(), LEFT_CLICK, "a separate button is always left");
    }
}

#[test]
fn pressing_does_not_nudge_the_pointer_but_dragging_moves_it() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 30.0).frame().wait(300).button(true).frame().glide(&[(0, 0.2, 0.2)], 4);
    assert_eq!(pad.play().motion().length(), 0.0);
    pad.glide(&[(0, 1.0, 0.0)], 20).button(false).frame().up(0).frame();
    let played = pad.play();
    assert!(played.motion().x > 100.0);
    assert_eq!(played.clicks(), LEFT_CLICK);
}

#[test]
fn second_finger_drags_while_the_first_holds_the_button() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 50.0).frame().button(true).frame().wait(100).down(1, 60.0, 30.0).frame();
    pad.glide(&[(1, 1.0, 0.0)], 20).button(false).frame().up(0).up(1).frame();
    let played = pad.play();
    assert!(played.motion().x > 100.0);
    assert_eq!(played.scroll().length(), 0.0);
    assert_eq!(played.clicks(), LEFT_CLICK, "the button stays the one that was pressed");
}

#[test]
fn pressing_during_a_scroll_stops_it_first() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 20.0).down(1, 55.0, 20.0).frame().glide(&both(0.0, 1.0), 10).button(true).frame();
    let outputs: Vec<Output> = pad.play().outputs().collect();
    assert!(matches!(
        outputs[outputs.len() - 2..],
        [Output::ScrollStop { .. }, Output::Button { button: Button::Right, .. }]
    ));
}

#[test]
fn spreading_and_closing_fingers_pinch() {
    for (step, grows) in [(1.0, true), (-0.5, false)] {
        let mut pad = Pad::new();
        pad.down(0, 40.0, 30.0).down(1, 70.0, 30.0).frame();
        pad.glide(&[(0, -step, 0.0), (1, step, 0.0)], 20).up(0).up(1).frame();
        let outputs: Vec<Output> = pad.play().outputs().collect();
        assert_eq!(outputs.first(), Some(&Output::PinchBegin));
        let scales: Vec<f64> = outputs.iter().filter_map(|output| match output {
            Output::PinchUpdate { scale, .. } => Some(*scale),
            _ => None,
        }).collect();
        assert!(scales.len() > 10);
        assert!(scales.windows(2).all(|pair| (pair[1] > pair[0]) == grows), "{scales:?}");
        assert!((scales[0] - 1.0).abs() < 0.1, "the scale starts near 1: {scales:?}");
        let last = scales[scales.len() - 1];
        let expected = (30.0 + 40.0 * step) / 30.0;
        assert!((last / expected - 1.0).abs() < 0.15, "{last} {expected}");
        assert_eq!(outputs.last(), Some(&Output::PinchEnd { outcome: GestureOutcome::Completed, scale: last }));
        assert_eq!(outputs.len(), scales.len() + 2);
    }
}

#[test]
fn long_swipe_completes_with_continuous_progress() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(0.5, 0.0), 60).wait(200);
    three_up(&mut pad);
    let played = pad.play();
    let steps = progress(&played);
    assert!(steps.len() > 50);
    assert!(steps.windows(2).all(|pair| pair[1] > pair[0] && pair[1] - pair[0] < 0.02), "{steps:?}");
    assert_eq!(played.outputs().next(), Some(Output::SwipeBegin { axis: SwipeAxis::Horizontal, fingers: 3 }));
    let ends = swipe_ends(&played);
    let [(GestureOutcome::Completed, end, velocity)] = ends[..] else { panic!("{ends:?}") };
    assert!(close(end, 0.56) && velocity == 0.0, "{end} {velocity}");
    assert_eq!(played.motion().length() + played.scroll().length(), 0.0);
}

#[test]
fn swipe_velocity_is_progress_per_second() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(0.0, -0.5), 40);
    let played = pad.play();
    assert!(played.has(|output| *output == Output::SwipeBegin { axis: SwipeAxis::Vertical, fingers: 3 }));
    let Some(Output::SwipeUpdate { velocity, .. }) = played.outputs().last() else { panic!("still swiping") };
    assert!(close(velocity, -1.0), "50 mm/s over a 50 mm swipe: {velocity}");
}

#[test]
fn swipe_outcome_weighs_distance_and_velocity() {
    let finish = |moves: &[(f64, usize)], rest: u64| {
        let mut pad = Pad::new();
        three_down(&mut pad);
        for &(step, frames) in moves { pad.glide(&all(step, 0.0), frames); }
        pad.wait(rest);
        three_up(&mut pad);
        let ends = swipe_ends(&pad.play());
        assert_eq!(ends.len(), 1);
        ends[0].0
    };
    assert_eq!(finish(&[(0.5, 20)], 200), GestureOutcome::Cancelled, "short and slow");
    assert_eq!(finish(&[(2.0, 5)], 0), GestureOutcome::Completed, "short flick");
    assert_eq!(finish(&[(2.0, 5)], 200), GestureOutcome::Cancelled, "short, stopped before lifting");
    assert_eq!(finish(&[(1.0, 35), (-2.0, 6)], 0), GestureOutcome::Cancelled, "long, thrown back");
    assert_eq!(finish(&[(1.0, 35)], 200), GestureOutcome::Completed, "long and still");
}

#[test]
fn swipe_fingers_landing_and_lifting_apart_stay_quiet() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 30.0).frame().down(1, 55.0, 28.0).frame().down(2, 70.0, 30.0).frame();
    pad.glide(&all(1.0, 0.0), 30).up(2).glide(&both(1.0, 0.0), 1).up(1).glide(&[(0, 1.0, 0.0)], 1).up(0).frame();
    let played = pad.play();
    assert_eq!(swipe_ends(&played).len(), 1);
    assert!(played.outputs().all(|output| {
        matches!(output, Output::SwipeBegin { .. } | Output::SwipeUpdate { .. } | Output::SwipeEnd { .. })
    }));
}

#[test]
fn third_finger_turns_a_scroll_into_a_swipe() {
    let mut pad = Pad::new();
    pad.down(0, 30.0, 30.0).down(1, 45.0, 30.0).frame().glide(&both(1.0, 0.0), 6);
    pad.down(2, 66.0, 30.0).frame().glide(&all(1.0, 0.0), 30);
    three_up(&mut pad);
    let played = pad.play();
    assert_eq!(played.stops(), [(true, false)]);
    let kinds: Vec<u8> = played.outputs().map(|output| match output {
        Output::Scroll { .. } => 0,
        Output::ScrollStop { .. } => 1,
        Output::SwipeBegin { .. } => 2,
        Output::SwipeUpdate { .. } => 3,
        Output::SwipeEnd { .. } => 4,
        _ => 9,
    }).collect();
    assert!(kinds.is_sorted() && kinds.last() == Some(&4), "{kinds:?}");
    assert_eq!(swipe_ends(&played)[0].0, GestureOutcome::Completed);
}

#[test]
fn fourth_finger_cancels_a_swipe() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 30).down(3, 30.0, 40.0).frame();
    assert_eq!(swipe_ends(&pad.play())[0].0, GestureOutcome::Cancelled);
}

#[test]
fn swipe_works_on_a_pad_with_two_slots() {
    let mut pad = Pad::on(DeviceInfo { slots: 2, ..device() });
    pad.down(0, 40.0, 30.0).down(1, 55.0, 30.0).raw(KEY, TRIPLETAP, 1);
    pad.frame().glide(&both(1.0, 0.0), 30).up(0).up(1).raw(KEY, TRIPLETAP, 0);
    pad.frame();
    let played = pad.play();
    assert_eq!(swipe_ends(&played).len(), 1);
    assert_eq!(played.scroll().length(), 0.0);
}

#[test]
fn edge_contacts_are_palms_unless_they_cross_into_the_pad() {
    let mut resting = Pad::new();
    resting.down(0, 2.0, 40.0).frame().glide(&[(0, 0.0, 0.5)], 40);
    assert!(resting.play().is_silent());
    resting.glide(&[(0, 1.0, 0.0)], 60).up(0).frame();
    assert!(resting.play().is_silent(), "a palm stays a palm after it leaves the edge");

    let mut tapping = Pad::new();
    tapping.down(0, 108.0, 40.0).frame().up(0).frame();
    assert!(tapping.play().is_silent());

    let mut crossing = Pad::new();
    crossing.down(0, 2.0, 40.0).frame().glide(&[(0, 1.5, 0.1)], 30).up(0).frame();
    assert!(crossing.play().motion().x > 100.0, "a quick stroke from the edge is a finger");
    assert!(crossing.play().buttons().is_empty());
}

#[test]
fn palm_beside_a_finger_does_not_make_it_scroll() {
    let mut pad = Pad::new();
    pad.down(1, 108.0, 50.0).frame().wait(300).down(0, 40.0, 30.0).frame();
    pad.glide(&[(0, 1.0, 0.0), (1, 0.0, 0.2)], 20);
    let played = pad.play();
    assert!(played.motion().x > 100.0);
    assert_eq!(played.scroll().length(), 0.0);
}

#[test]
fn large_contacts_are_palms_for_good() {
    let mut pad = Pad::new();
    pad.size(0, 30.0).down(0, 50.0, 40.0).frame().glide(&[(0, 1.0, 0.0)], 10);
    pad.size(0, 8.0).glide(&[(0, 1.0, 0.0)], 20).up(0).frame();
    assert!(pad.play().is_silent());

    let mut growing = Pad::new();
    growing.size(0, 8.0).down(0, 50.0, 40.0).frame().glide(&[(0, 1.0, 0.0)], 10);
    let before = growing.play().motion();
    growing.size(0, 30.0).glide(&[(0, 1.0, 0.0)], 5).size(0, 8.0).glide(&[(0, 1.0, 0.0)], 20);
    assert_eq!(growing.play().motion(), before);
}

#[test]
fn pressure_stands_in_for_size() {
    let pressure = Some(Axis { min: 0, max: 255, resolution: 0 });
    let mut pad = Pad::on(DeviceInfo { pressure, touch_major: None, ..device() });
    pad.raw(ABS, PRESSURE, 200);
    pad.down(0, 50.0, 40.0).frame().raw(ABS, PRESSURE, 60);
    pad.glide(&[(0, 1.0, 0.0)], 20);
    assert!(pad.play().is_silent());
}

#[test]
fn typing_silences_the_pad_until_it_stops() {
    let mut pad = Pad::new();
    for _ in 0..5 { pad.key().wait(100); }
    pad.down(0, 40.0, 30.0).frame().glide(&[(0, 1.0, 0.0)], 20);
    assert!(pad.play().is_silent());
    assert!(!pad.play_with(Config { disable_while_typing: false, ..Config::default() }).is_silent());
    pad.wait(300).glide(&[(0, 1.0, 0.0)], 15);
    assert!(pad.play().motion().x > 50.0, "a finger that landed after the last key works once typing ends");
    assert!(pad.play().buttons().is_empty());
}

#[test]
fn palm_that_landed_between_keys_stays_ignored() {
    let mut pad = Pad::new();
    pad.key().wait(100).key().wait(100).down(0, 40.0, 40.0).frame().key().wait(1000);
    pad.glide(&[(0, 1.0, 0.0)], 20).up(0).frame();
    assert!(pad.play().is_silent());
}

#[test]
fn typing_ends_a_scroll_and_a_pending_tap_but_not_a_drag() {
    let mut scrolling = Pad::new();
    scrolling.down(0, 40.0, 20.0).down(1, 55.0, 20.0).frame().glide(&both(0.0, 1.0), 10).key();
    assert_eq!(scrolling.play().stops().len(), 1);

    let mut tapped = Pad::new();
    tapped.tap(1).key().wait(1000).key();
    assert_eq!(tapped.play().buttons(), [(50, Button::Left, true), (60, Button::Left, false)]);

    let mut dragging = Pad::new();
    dragging.down(0, 20.0, 30.0).button(true).frame().glide(&[(0, 1.0, 0.0)], 10);
    let before = dragging.play().motion().x;
    dragging.key().glide(&[(0, 1.0, 0.0)], 10);
    assert!(dragging.play().motion().x > before + 50.0);
    assert_eq!(dragging.play().clicks(), [(Button::Left, true)]);
}

#[test]
fn physical_click_works_while_typing() {
    let mut pad = Pad::new();
    pad.key().wait(50).down(0, 40.0, 30.0).frame().button(true).frame().button(false).frame().up(0).frame();
    assert_eq!(pad.play().clicks(), LEFT_CLICK);
}

#[test]
fn resting_thumb_does_not_disturb_one_finger() {
    let mut pad = Pad::new();
    pad.down(1, 50.0, 65.0).frame().wait(300).down(0, 45.0, 30.0).frame();
    pad.glide(&[(0, 1.0, 0.0), (1, 0.02, 0.0)], 20);
    let pointing = pad.play();
    assert!(pointing.motion().x > 100.0);
    assert_eq!(pointing.scroll().length(), 0.0);
    pad.wait(100).button(true).frame().wait(50).button(false).frame().up(0).frame();
    assert_eq!(pad.play().clicks(), LEFT_CLICK, "the thumb does not count towards the click");

    pad.wait(300).down(0, 45.0, 30.0).frame().wait(40).up(0).frame();
    assert_eq!(pad.play().clicks(), [LEFT_CLICK, LEFT_CLICK].concat(), "nor towards a tap");
}

#[test]
fn thumb_that_lands_while_pointing_only_clicks() {
    let mut pad = Pad::new();
    pad.down(0, 30.0, 30.0).frame().glide(&[(0, 1.0, 0.0)], 20).down(1, 45.0, 65.0).frame();
    pad.glide(&[(0, 0.5, 0.0)], 10).button(true).frame().button(false).frame();
    let played = pad.play();
    assert_eq!(played.clicks(), LEFT_CLICK);
    assert_eq!(played.scroll().length(), 0.0);
}

#[test]
fn thumb_landing_with_the_finger_is_found_by_its_stillness() {
    let mut pad = Pad::new();
    pad.down(0, 45.0, 30.0).down(1, 50.0, 65.0).frame().glide(&[(0, 0.0, -0.5)], 30);
    let played = pad.play();
    assert!(played.motion().y < -50.0);
    assert!(played.outputs().all(|output| matches!(output, Output::Motion { .. })));
}

#[test]
fn thumb_alone_can_point() {
    let mut pad = Pad::new();
    pad.down(0, 50.0, 65.0).frame().glide(&[(0, 0.5, 0.0)], 40);
    assert!(pad.play().motion().x > 50.0);
}

#[test]
fn dropped_events_do_not_break_a_scroll_whose_fingers_stayed() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 10.0).down(1, 55.0, 10.0).frame().glide(&both(0.0, 1.0), 10);
    let before = pad.play();
    pad.overflow();
    pad.at[0].y += 20.0;
    pad.at[1].y += 20.0;
    let moved = pad.snapshot(&[(0, 100), (1, 101)], false);
    pad.record(RecordKind::Resync(Box::new(moved)));
    let after = pad.play();
    assert_eq!(after.scroll(), before.scroll(), "the gap is not scrolled in one jump");
    pad.wait(10).glide(&both(0.0, 1.0), 10).up(0).up(1).frame();
    let played = pad.play();
    assert_eq!(played.stops().len(), 1);
    assert!(close(played.scroll().y, before.scroll().y - 80.0), "{:?}", played.scroll());
}

#[test]
fn fingers_lost_in_dropped_events_cancel_the_swipe() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 30).overflow();
    let left = pad.snapshot(&[(0, 100)], false);
    pad.record(RecordKind::Resync(Box::new(left)));
    pad.wait(10).glide(&[(0, 1.0, 0.0)], 5);
    let played = pad.play();
    assert_eq!(swipe_ends(&played).len(), 1);
    assert_eq!(swipe_ends(&played)[0].0, GestureOutcome::Cancelled);
    assert_eq!(played.motion().length(), 0.0);
}

#[test]
fn held_button_survives_dropped_events_only_if_still_down() {
    for still_down in [true, false] {
        let mut pad = Pad::new();
        pad.down(0, 40.0, 30.0).button(true).frame().glide(&[(0, 1.0, 0.0)], 5).overflow();
        let state = pad.snapshot(&[(0, 100)], still_down);
        pad.record(RecordKind::Resync(Box::new(state)));
        assert_eq!(pad.play().clicks().len(), if still_down { 1 } else { 2 });
    }
}

#[test]
fn dropped_events_without_a_snapshot_release_everything() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 30).overflow().wait(10).glide(&all(1.0, 0.0), 10);
    three_up(&mut pad);
    let played = pad.play();
    assert_eq!(swipe_ends(&played).len(), 1);
    assert_eq!(swipe_ends(&played)[0].0, GestureOutcome::Cancelled);
    assert!(matches!(played.outputs().last(), Some(Output::SwipeEnd { .. })), "contacts stay lost until they lift");
    pad.wait(300).tap(1);
    assert_eq!(pad.play().clicks(), LEFT_CLICK, "new contacts work");
}

#[test]
fn slot_reused_in_one_frame_is_a_new_contact() {
    let mut pad = Pad::new();
    pad.down(0, 30.0, 30.0).frame().glide(&[(0, 1.0, 0.0)], 20);
    let before = pad.play().motion();
    pad.up(0).down(0, 90.0, 60.0).frame();
    assert_eq!(pad.play().motion(), before, "the pointer does not jump to the new contact");
    pad.up(0).frame();
    assert_eq!(pad.play().clicks(), LEFT_CLICK, "the new contact can tap");
}

#[test]
fn slot_reused_during_a_scroll_ends_it() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 20.0).down(1, 55.0, 20.0).frame().glide(&both(0.0, 1.0), 10);
    let before = pad.play().scroll();
    pad.raw(ABS, TRACKING_ID, 900);
    pad.place(1, 62.0, 40.0);
    pad.frame();
    let played = pad.play();
    assert_eq!(played.stops().len(), 1);
    assert_eq!(played.scroll(), before);
}

#[test]
fn reused_slot_keeps_axis_values_the_kernel_does_not_repeat() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 30.0).frame().wait(300).up(0).frame().wait(300);
    pad.raw(ABS, TRACKING_ID, 900);
    pad.raw(ABS, X, 1640);
    pad.frame().glide(&[(0, 0.0, 0.0)], 1);
    pad.raw(ABS, Y, 1200);
    pad.frame().up(0).frame();
    assert_eq!(pad.play().clicks(), LEFT_CLICK, "y is 30 mm throughout, so the contact never moved");
}

#[test]
fn sensor_jump_is_not_motion() {
    let mut pad = Pad::new();
    pad.down(0, 30.0, 30.0).frame().wait(300).glide(&[(0, 0.0, 0.0)], 2).glide(&[(0, 60.0, 0.0)], 1);
    assert!(pad.play().is_silent());
}

#[test]
fn missing_resolution_falls_back_to_a_known_size() {
    let mut pad = Pad::new();
    pad.down(0, 40.0, 30.0).frame().glide(&[(0, 1.0, 0.7)], 20);
    let known = pad.play().plain_motion();

    pad.trace.device.y.resolution = 0;
    assert_eq!(pad.play().plain_motion(), known, "one resolution serves both axes");

    pad.trace.device.x.resolution = 0;
    let assumed = pad.play().plain_motion();
    assert!(close(assumed.x, known.x * 100.0 / 110.0), "{assumed:?} {known:?}");
    assert!(close(assumed.y, known.y * 60.0 / 70.0), "{assumed:?} {known:?}");
}

#[test]
fn thresholds_are_physical_distances() {
    let mut coarse = Pad::new();
    coarse.down(0, 40.0, 30.0).frame().glide(&[(0, 0.5, 0.0)], 1).up(0).frame();
    assert_eq!(coarse.play().clicks(), LEFT_CLICK, "half a millimetre is still a tap");
    let units = |axis: Axis| Axis { resolution: 10, ..axis };
    coarse.trace.device.x = units(coarse.trace.device.x);
    coarse.trace.device.y = units(coarse.trace.device.y);
    assert!(coarse.play().buttons().is_empty(), "the same units on a coarser pad are two millimetres");
}

#[test]
fn reset_closes_what_is_open() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 30);
    let mut touchpad = Touchpad::new(device(), Config::default());
    let mut outputs = Vec::new();
    for record in &pad.trace.records {
        let RecordKind::Event(event) = record.kind else { panic!("only device events") };
        let _ = touchpad.event(record.time, event, &mut |output| outputs.push(output));
    }
    let now = pad.trace.records.last().expect("events").time;
    touchpad.reset(now, &mut |output| outputs.push(output));
    assert!(matches!(outputs.last(), Some(Output::SwipeEnd { outcome: GestureOutcome::Cancelled, .. })));
    assert_eq!(touchpad.contacts().count(), 0);
}

fn hold_ends(played: &Played) -> Vec<(u64, u8, u64, GestureOutcome)> {
    let start = tinyland::touchpad::Timestamp::from_micros(1_000_000);
    let mut begun = None;
    played.0.iter().filter_map(|(time, output)| {
        let at = time.since(start).as_millis() as u64;
        match *output {
            Output::HoldBegin { fingers } => { begun = Some((at, fingers)); None }
            Output::HoldEnd { outcome } => begun.take().map(|(from, fingers)| (from, fingers, at, outcome)),
            _ => None,
        }
    }).collect()
}

#[test]
fn resting_fingers_hold_once_they_can_no_longer_tap() {
    for fingers in [2, 3] {
        let mut pad = Pad::new();
        for slot in 0..fingers { pad.down(slot, 35.0 + 15.0 * slot as f64, 30.0); }
        pad.frame().wait(490);
        for slot in 0..fingers { pad.up(slot); }
        pad.frame();
        let played = pad.play();
        assert_eq!(hold_ends(&played), [(180, fingers as u8, 500, GestureOutcome::Completed)]);
        assert_eq!(played.0.len(), 2, "a hold does nothing else");
    }
    let mut one = Pad::new();
    one.down(0, 40.0, 30.0).frame().wait(500).up(0).frame();
    assert!(one.play().is_silent(), "a single finger may be about to point");
}

#[test]
fn hold_is_cancelled_by_what_the_fingers_do_next() {
    let mut scrolled = Pad::new();
    scrolled.down(0, 40.0, 20.0).down(1, 55.0, 20.0).frame().wait(300).glide(&both(0.0, 1.0), 10);
    let played = scrolled.play();
    assert!(matches!(hold_ends(&played)[..], [(180, 2, _, GestureOutcome::Cancelled)]));
    let end = played.outputs().position(|output| matches!(output, Output::HoldEnd { .. }));
    let scroll = played.outputs().position(|output| matches!(output, Output::Scroll { .. }));
    assert!(end < scroll, "the hold ends before the scroll begins");

    let mut clicked = Pad::new();
    clicked.down(0, 40.0, 20.0).down(1, 55.0, 20.0).frame().wait(300).button(true).frame();
    let played = clicked.play();
    assert!(matches!(hold_ends(&played)[..], [(180, 2, _, GestureOutcome::Cancelled)]));
    assert_eq!(played.clicks(), [(Button::Right, true)]);

    let mut joined = Pad::new();
    joined.down(0, 40.0, 20.0).down(1, 55.0, 20.0).frame().wait(300).down(2, 70.0, 20.0).frame().wait(300);
    three_up(&mut joined);
    let ends: Vec<(u8, GestureOutcome)> = hold_ends(&joined.play()).into_iter().map(|(_, fingers, _, how)| (fingers, how)).collect();
    assert_eq!(ends, [(2, GestureOutcome::Cancelled), (3, GestureOutcome::Completed)]);
}

fn dragging() -> Config { Config { three_fingers: ThreeFingers::Drag, ..Config::default() } }

#[test]
fn three_fingers_drag_only_when_configured() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 30);
    three_up(&mut pad);
    let played = pad.play_with(dragging());
    assert_eq!(played.clicks(), LEFT_CLICK);
    assert!(played.motion().x > 200.0);
    assert!(swipe_ends(&played).is_empty() && played.scroll().length() == 0.0);
    assert!(matches!(played.outputs().next(), Some(Output::Button { .. })), "nothing moves before the button is down");
    assert!(matches!(played.outputs().last(), Some(Output::Button { .. })), "nor after it is released");
    let (pressed, released) = (played.buttons()[0].0, played.buttons()[1].0);
    assert!(pressed <= 40 && released == 310 + 300, "{pressed} {released}: the release waits for the fingers to return");

    assert!(pad.play().buttons().is_empty());
    let mut tapped = Pad::new();
    tapped.tap(3);
    assert_eq!(tapped.play_with(dragging()).clicks(), MIDDLE_CLICK, "a tap is still a tap");
}

#[test]
fn drag_keeps_going_when_one_finger_lifts() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 20);
    let before = pad.play_with(dragging()).motion().x;
    pad.up(2).glide(&both(1.0, 0.0), 40);
    let two = pad.play_with(dragging());
    assert!(two.motion().x > before + 300.0, "two fingers carry on for as long as they like");
    assert_eq!((two.scroll().length(), two.clicks().len()), (0.0, 1));
    pad.down(2, 80.0, 30.0).glide(&all(-1.0, 0.0), 20);
    three_up(&mut pad);
    assert_eq!(pad.play_with(dragging()).clicks(), LEFT_CLICK, "the third finger may come back at any time");
}

#[test]
fn drag_survives_a_short_repositioning_even_with_fingers_moving_one_by_one() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 20).up(2).frame().up(1).frame().up(0).frame().wait(150);
    let lifted = pad.play_with(dragging()).motion().x;
    pad.down(0, 30.0, 30.0).frame().down(1, 45.0, 30.0).frame().down(2, 60.0, 30.0).frame();
    assert_eq!(pad.play_with(dragging()).motion().x, lifted, "moving the hand back does not move the pointer");
    pad.wait(600).glide(&all(1.0, 0.0), 20);
    three_up(&mut pad);
    let played = pad.play_with(dragging());
    assert_eq!(played.clicks(), LEFT_CLICK, "one press and one release");
    assert!(played.motion().x > 1.8 * lifted);
    assert!(hold_ends(&played).is_empty(), "resting fingers keep the drag, not a hold");
}

#[test]
fn drag_ends_when_the_fingers_stay_away_or_do_something_else() {
    let drag = |rest: u64| {
        let mut pad = Pad::new();
        three_down(&mut pad);
        pad.glide(&all(1.0, 0.0), 20);
        three_up(&mut pad);
        pad.wait(rest);
        pad
    };
    let mut late = drag(400);
    three_down(&mut late);
    late.glide(&all(1.0, 0.0), 20);
    assert_eq!(late.play_with(dragging()).clicks(), [(Button::Left, true), (Button::Left, false), (Button::Left, true)]);

    let mut pointed = drag(50);
    let before = pointed.play_with(dragging()).motion().x;
    pointed.down(0, 30.0, 30.0).frame().glide(&[(0, 1.0, 0.0)], 20);
    let played = pointed.play_with(dragging());
    assert_eq!(played.clicks(), LEFT_CLICK);
    assert!(played.buttons()[1].0 < 310 && played.motion().x > before + 100.0, "one finger points as soon as it moves");

    let mut scrolled = drag(50);
    scrolled.down(0, 30.0, 20.0).down(1, 45.0, 20.0).frame().glide(&both(0.0, 1.0), 20);
    let played = scrolled.play_with(dragging());
    assert_eq!(played.clicks(), LEFT_CLICK);
    assert!(played.scroll().y < -80.0);

    let mut tapped = drag(50);
    tapped.tap(1);
    assert_eq!(tapped.play_with(dragging()).clicks(), [LEFT_CLICK, LEFT_CLICK].concat(), "a tap clicks after the drop");

    let mut left = Pad::new();
    three_down(&mut left);
    left.glide(&all(1.0, 0.0), 20).up(2).up(1).frame().wait(400);
    let before = left.play_with(dragging()).motion().x;
    left.glide(&[(0, 1.0, 0.0)], 20);
    let played = left.play_with(dragging());
    assert_eq!(played.clicks(), LEFT_CLICK);
    assert!(played.motion().x > before, "the finger left behind points again");
}

#[test]
fn drag_yields_to_a_press_a_reset_and_lost_fingers_but_not_to_typing() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.glide(&all(1.0, 0.0), 20);
    let before = pad.play_with(dragging()).motion().x;
    let mut typed = Pad::new();
    three_down(&mut typed);
    typed.glide(&all(1.0, 0.0), 20).key().glide(&all(1.0, 0.0), 10);
    let played = typed.play_with(dragging());
    assert_eq!(played.clicks(), [(Button::Left, true)]);
    assert!(played.motion().x > before + 100.0);

    pad.button(true).frame();
    assert_eq!(pad.play_with(dragging()).clicks(), [LEFT_CLICK.as_slice(), &[(Button::Middle, true)]].concat());

    let mut lost = Pad::new();
    three_down(&mut lost);
    lost.glide(&all(1.0, 0.0), 20).overflow();
    let left = lost.snapshot(&[(0, 100)], false);
    lost.record(RecordKind::Resync(Box::new(left)));
    assert_eq!(lost.play_with(dragging()).clicks(), LEFT_CLICK);

    let mut touchpad = Touchpad::new(device(), dragging());
    let mut outputs = Vec::new();
    let mut held = Pad::new();
    three_down(&mut held);
    held.glide(&all(1.0, 0.0), 20);
    for record in &held.trace.records {
        let RecordKind::Event(event) = record.kind else { panic!("only device events") };
        let _ = touchpad.event(record.time, event, &mut |output| outputs.push(output));
    }
    touchpad.reset(held.trace.records.last().expect("events").time, &mut |output| outputs.push(output));
    assert!(matches!(outputs.last(), Some(Output::Button { state: tinyland::touchpad::ButtonState::Released, .. })));
    assert_eq!(touchpad.next_deadline(), None);
}

#[test]
fn four_fingers_swipe_when_three_drag() {
    let mut pad = Pad::new();
    three_down(&mut pad);
    pad.down(3, 25.0, 34.0).frame();
    let four = [(0, 1.0, 0.0), (1, 1.0, 0.0), (2, 1.0, 0.0), (3, 1.0, 0.0)];
    pad.glide(&four, 30).up(3);
    three_up(&mut pad);
    let played = pad.play_with(dragging());
    assert_eq!(played.outputs().next(), Some(Output::SwipeBegin { axis: SwipeAxis::Horizontal, fingers: 4 }));
    let ends = swipe_ends(&played);
    let [(GestureOutcome::Completed, end, _)] = ends[..] else { panic!("{ends:?}") };
    assert!(close(end, 0.56), "{end}");
    assert!(played.buttons().is_empty());
    assert!(pad.play().is_silent(), "four fingers do nothing while three swipe");

    let mut joined = Pad::new();
    three_down(&mut joined);
    joined.glide(&all(1.0, 0.0), 10).down(3, 25.0, 34.0).frame().glide(&four, 30);
    let played = joined.play_with(dragging());
    assert_eq!(played.clicks(), LEFT_CLICK, "a fourth finger drops what three were dragging");
    assert!(played.has(|output| matches!(output, Output::SwipeBegin { fingers: 4, .. })));
}

#[test]
fn only_an_interrupted_swipe_says_so() {
    let ended = |finish: fn(&mut Pad)| {
        let mut pad = Pad::new();
        three_down(&mut pad);
        pad.glide(&all(0.5, 0.0), 10).wait(200);
        finish(&mut pad);
        pad.play().outputs().find_map(|output| match output {
            Output::SwipeEnd { outcome, interrupted, .. } => Some((outcome, interrupted)),
            _ => None,
        })
    };
    assert_eq!(ended(three_up), Some((GestureOutcome::Cancelled, false)), "too short, but the user finished it");
    assert_eq!(ended(|pad| { pad.button(true).frame(); }), Some((GestureOutcome::Cancelled, true)));
}
