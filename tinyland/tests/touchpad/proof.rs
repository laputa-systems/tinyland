use tinyland::touchpad::{replay, Config, Trace};

use crate::pad::Pad;
use crate::scenarios::SCENARIOS;
use crate::summary::{seen, summary};

/// The guest proof compares a real session and libinput with these same summaries.
#[test]
fn every_scenario_of_the_guest_proof_has_its_stated_outcome() {
    let mut wrong = String::new();
    for scenario in SCENARIOS {
        let mut pad = Pad::new();
        (scenario.play)(&mut pad);
        assert!(!scenario.stalled || pad.trace.records.len() > 1000, "{}: the kernel would keep every event", scenario.name);
        assert_ne!(scenario.client, Some(scenario.engine), "{}: no difference to state", scenario.name);
        let explained = scenario.libinput.is_none_or(|(text, reason)| text != scenario.engine && !reason.is_empty());
        assert!(explained, "{}: a difference needs a reason", scenario.name);
        pad.wait(1000).frame();
        let trace: Trace = pad.trace;
        let config = Config { three_fingers: scenario.three_fingers, ..Config::default() };
        let actual = summary(replay(&trace, config).into_iter().map(|(_, output)| seen(output)));
        if actual != scenario.engine {
            wrong += &format!("{}: expected '{}', got '{actual}'\n", scenario.name, scenario.engine);
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
