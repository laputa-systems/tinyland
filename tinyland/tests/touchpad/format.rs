use tinyland::touchpad::{replay, Button, ButtonState, Config, Output, RecordKind, Trace};

const EXAMPLE: &str = include_str!("two-finger-tap.trace");

fn failing_line(text: &str) -> usize { text.parse::<Trace>().expect_err("the trace is invalid").line() }

#[test]
fn hand_written_trace_replays() {
    let trace: Trace = EXAMPLE.parse().expect("the example parses");
    let states: Vec<Output> = replay(&trace, Config::default()).into_iter().map(|(_, output)| output).collect();
    let click = |state| Output::Button { button: Button::Right, state };
    assert_eq!(states, [click(ButtonState::Pressed), click(ButtonState::Released)]);
}

#[test]
fn numeric_and_named_events_are_the_same() {
    let named = EXAMPLE.lines().map(|line| {
        line.replace("EV_ABS ABS_MT_SLOT", "3 47").replace("EV_SYN SYN_REPORT", "0 0") + "\n"
    });
    assert_eq!(named.collect::<String>().parse::<Trace>(), EXAMPLE.parse::<Trace>());
}

#[test]
fn unknown_codes_survive_a_round_trip() {
    let text = format!("{EXAMPLE}900000 4 4 -7\n");
    let trace: Trace = text.parse().expect("numeric events parse");
    assert!(matches!(trace.records.last().map(|record| &record.kind), Some(RecordKind::Event(event)) if event.value == -7));
    assert_eq!(trace.to_string().parse::<Trace>(), Ok(trace));
}

#[test]
fn errors_name_the_line() {
    let header = "tinyland-touchpad-trace 1\naxis x 0 100 1\naxis y 0 100 1\nslots 2\nclickpad yes\n";
    let events = |lines: &str| format!("{header}events\n{lines}");
    assert!(events("").parse::<Trace>().is_ok());
    assert_eq!(failing_line(""), 1);
    assert_eq!(failing_line("tinyland-touchpad-trace 2\n"), 1);
    assert_eq!(failing_line(header), 5);
    assert_eq!(failing_line("tinyland-touchpad-trace 1\nslots 2\nevents\n"), 3);
    assert_eq!(failing_line(&format!("{header}slots 3\nevents\n")), 6);
    assert_eq!(failing_line(&format!("{header}wheel yes\nevents\n")), 6);
    assert_eq!(failing_line(&events("5 EV_ABS ABS_MT_SLOT")), 7);
    assert_eq!(failing_line(&events("5 EV_ABS ABS_MT_WRONG 1")), 7);
    assert_eq!(failing_line(&events("5 EV_ABS ABS_MT_SLOT 99999999999")), 7);
    assert_eq!(failing_line(&events("5 EV_ABS ABS_MT_SLOT 1 2")), 7);
    assert_eq!(failing_line(&events("5 key\n4 key")), 8);
    assert_eq!(failing_line(&events("contact 0 id 1 x 1 y 1 pressure 0 major 0")), 7);
    assert_eq!(failing_line(&events("5 resync slot 0 button 0 fingers 0\ncontact 16 id 1 x 1 y 1 pressure 0 major 0")), 8);
}
