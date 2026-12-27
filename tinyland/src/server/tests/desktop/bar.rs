use super::*;
use crate::positioner::Rect;

const BAR: u8 = 50;
const CONFIG: &str = "bar status top 10 status\nbind super+q lock\nunlock-check /bin/sh -c \"exit 1\"\n";

fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect { x, y, width, height }
}

#[test]
fn a_bar_has_its_rows_to_itself_and_is_no_window() {
    for (edge, bar_y, free_y) in [("top", 0, 10), ("bottom", 90, 0)] {
        let dir = tempfile::tempdir().unwrap();
        let mut w = World::new((200, 100), &format!("bar status {edge} 10 status\n"));
        let path = w.listen(dir.path());
        let mut caller = w.call_in(&path);
        let app = w.connect();
        let tile = w.open(app, 10);
        assert_eq!(w.placed(tile).content, rect(6, 6, 188, 88));

        let bar = w.open_as("status", BAR);
        assert_eq!((w.window(bar).configured, w.window(bar).states.clone(), w.window(bar).configures), ((200, 10), TILED.to_vec(), 1));
        assert_eq!((w.placed(tile).content, w.window(tile).configured), (rect(6, free_y + 6, 188, 78), (188, 78)));
        w.present();
        assert_eq!((w.at(0, bar_y), w.at(199, bar_y + 9), w.at(150, free_y + 2), w.at(150, free_y + 50)), (BAR, BAR, 0, 10));

        w.f.move_pointer(100.0, f64::from(bar_y + 5));
        w.button(BTN_LEFT, true);
        w.button(BTN_LEFT, false);
        w.act(Action::Focus(Step::Next));
        w.assert_focused(tile);
        w.act(Action::Close);
        assert_eq!((w.window(tile).closed, w.window(bar).closed), (1, 0));
        let state = w.state(&mut caller);
        assert_eq!(field(&state, "windows").as_array().unwrap().len(), 1);
        assert_eq!(field(&field(&state, "workspaces").as_array().unwrap()[0], "windows").as_array().unwrap().len(), 1);
        w.f.move_pointer(199.0, 99.0);
        w.present();
        let picture = w.f.state.screenshot_into(dir.path(), Shot::Window).unwrap().join().unwrap().unwrap();
        assert!(crate::png::tests::decode(&std::fs::read(picture).unwrap()) == (188, 78, vec![10; 188 * 78 * 3]));

        w.act(Action::Arrange(Arrangement::Monocle));
        assert_eq!(w.placed(tile).outer(), rect(0, free_y, 200, 90));
        w.act(Action::Arrange(Arrangement::Floating));
        w.ask(tile, TOPLEVEL_SET_MAXIMIZED, &[]);
        w.settle();
        assert_eq!(w.window(tile).configured, (200, 90));
    }
}

#[test]
fn the_place_of_a_bar_that_ends_goes_back_to_the_windows() {
    let mut w = World::new((200, 100), CONFIG);
    let app = w.connect();
    let tile = w.open(app, 10);
    let bar = w.open_as("status", BAR);
    w.unmap(bar);
    assert_eq!(w.window(tile).configured, (188, 88));
    w.map_as(bar, "status");
    assert_eq!(w.window(tile).configured, (188, 78));

    w.present();
    w.disconnect(bar.0);
    w.settle();
    assert_eq!(w.window(tile).configured, (188, 88));
    w.present();
    assert_eq!((w.at(100, 0), w.at(100, 6)), (0, 10));

    w.open_as("status", BAR);
    assert_eq!(w.window(tile).configured, (188, 78), "a new bar gets the place again");
}

#[test]
fn a_fullscreen_window_and_the_lock_hide_the_bar_and_let_it_rest() {
    let mut w = World::new((200, 100), CONFIG);
    let app = w.connect();
    let window = w.open(app, 10);
    let bar = w.open_as("status", BAR);
    let shows = |w: &World| w.f.state.framebuffer.chunks_exact(4).any(|pixel| pixel[..3] == [BAR; 3]);
    let hidden = |w: &mut World, hide: &mut dyn FnMut(&mut World)| {
        hide(w);
        w.present();
        let (frame, surface) = (w.id(bar.0), w.window(bar).surface);
        w.call(bar.0, surface, SURFACE_FRAME, &[frame]);
        w.paint(bar, (200, 10));
        w.f.state.pending_present = true;
        w.present();
        assert!(!shows(w));
        assert!(w.take_events(bar.0).iter().all(|(object, _, _)| *object != frame), "a hidden bar is not told to draw");
        frame
    };
    w.present();
    assert!(shows(&w));
    let frame = hidden(&mut w, &mut |w| w.act(Action::ToggleFullscreen));
    assert_eq!(w.window(window).configured, (200, 100));
    w.act(Action::ToggleFullscreen);
    w.present();
    assert!(shows(&w) && w.take_events(bar.0).iter().any(|(object, _, _)| *object == frame));

    hidden(&mut w, &mut |w| {
        w.f.state.run_action(&Action::Lock).unwrap();
        w.settle();
    });
}

#[test]
fn a_second_bar_is_never_shown() {
    let mut w = World::new((200, 100), CONFIG);
    let first = w.open_as("status", BAR);
    let second = w.open_as("status", 60);
    assert_ne!(w.window(second).closed, 0);
    assert_eq!(w.window(first).closed, 0);
    w.present();
    assert_eq!((w.at(0, 0), w.at(100, 50)), (BAR, 0));
}

#[test]
fn windows_dragged_over_the_bar_cover_it() {
    let mut w = World::new((200, 100), CONFIG);
    w.open_as("status", BAR);
    let window = w.open_as("editor", 10);
    w.act(Action::ToggleFloating);
    let id = w.managed(window);
    w.f.state.desktop.as_mut().unwrap().layout.move_float(id, 50, 0);
    w.f.state.sync_desktop();
    w.settle();
    w.present();
    assert_eq!((w.at(10, 5), w.at(80, 5)), (BAR, 10));
}

#[test]
fn a_notification_is_in_the_state_for_its_time_and_only_while_a_bar_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), CONFIG);
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    let app = w.connect();
    w.open(app, 10);
    let notify = |w: &mut World, caller: &mut Caller, text: &str| {
        let answer = w.request(caller, &format!("{{\"request\":\"notify\",\"text\":{}}}", json::quote(text)));
        answer.get("error").and_then(Value::as_str).map(String::from)
    };
    let shown = |w: &mut World, caller: &mut Caller| w.state(caller).get("notification").unwrap().as_str().map(String::from);
    assert_eq!(notify(&mut w, &mut caller, "early").as_deref(), Some("no bar is shown"));
    assert_eq!(shown(&mut w, &mut caller), None);

    let bar = w.open_as("status", BAR);
    for text in ["", "  ", "two\nlines", "\u{1b}[2J", &"x".repeat(257)] {
        assert!(notify(&mut w, &mut caller, text).is_some(), "{text:?}");
    }
    for request in ["{\"request\":\"notify\"}", "{\"request\":\"notify\",\"text\":7}"] {
        assert_eq!(w.request(&mut caller, request).get("ok"), Some(&Value::Bool(false)));
    }
    let mut watcher = w.call_in(&path);
    w.request(&mut watcher, "{\"request\":\"subscribe\"}");
    let longest = "\"\\é".repeat(64);
    let before = Instant::now();
    assert_eq!(notify(&mut w, &mut caller, &longest), None);
    assert_eq!(field(&w.hear(&mut watcher).unwrap(), "state.notification").as_str(), Some(longest.as_str()));
    assert!(notify(&mut w, &mut caller, "too soon").is_some_and(|error| error.contains("second")));
    assert_eq!(shown(&mut w, &mut caller), Some(longest.clone()));

    assert!(w.f.state.wake_within(before).is_some_and(|left| left >= Duration::from_secs(5) && left < Duration::from_secs(6)));
    w.f.state.service_notification(before + Duration::from_millis(4999));
    assert_eq!(shown(&mut w, &mut caller), Some(longest));
    w.f.state.service_notification(Instant::now() + Duration::from_secs(5));
    assert_eq!(shown(&mut w, &mut caller), None);
    assert_eq!(w.f.state.wake_within(Instant::now()), None);

    type Step<'a> = &'a dyn Fn(&mut World);
    let ways: [(&str, Step, Step); 3] = [
        ("no bar is shown", &|w| w.act(Action::ToggleFullscreen), &|w| w.act(Action::ToggleFullscreen)),
        ("no bar is shown", &|w| w.unmap(bar), &|w| w.map_as(bar, "status")),
        ("the session is locked", &|w| w.f.state.run_action(&Action::Lock).unwrap(), &|_| {}),
    ];
    for (error, hide, show) in ways {
        assert_eq!(notify(&mut w, &mut caller, "sdb is ejected"), None);
        hide(&mut w);
        assert_eq!(shown(&mut w, &mut caller), None, "{error}");
        assert_eq!(notify(&mut w, &mut caller, "sdb is ejected").as_deref(), Some(error));
        show(&mut w);
    }
}

#[test]
fn the_end_of_a_screenshot_is_notified_where_a_bar_shows_it() {
    let mut w = World::new((200, 100), &format!("{CONFIG}\nbind super+p screenshot output"));
    let notified = |w: &mut World, written: Option<&str>| {
        let written = written.map(std::path::PathBuf::from);
        let writer = std::thread::spawn(move || written);
        while !writer.is_finished() {
            std::thread::yield_now();
        }
        w.f.state.desktop.as_mut().unwrap().screenshot.0 = Some(writer);
        assert!(w.f.state.wake_within(Instant::now()).is_some_and(|left| left <= Duration::from_millis(100)), "its end wakes nothing");
        w.f.state.service_notification(Instant::now());
        let desktop = w.f.state.desktop.as_mut().unwrap();
        assert!(desktop.screenshot.0.is_none());
        desktop.notification.take().map(|shown| shown.text)
    };
    assert_eq!(notified(&mut w, Some("/home/a/screenshot-1.png")), None);
    w.open_as("status", BAR);
    assert_eq!(notified(&mut w, Some("/home/a/screenshot-1.png")).as_deref(), Some("Saved screenshot-1.png"));
    assert_eq!(notified(&mut w, None).as_deref(), Some("The screenshot was not saved"));
    // A key press gets no answer, so this is all that a person sees if there is not even room for the file's name.
    assert!(w.f.state.last_scene.is_none(), "there is nothing to save yet");
    for (code, down) in [(125, true), (25, true), (25, false), (125, false)] { w.key(code, down); }
    assert_eq!(w.f.state.desktop.as_mut().unwrap().notification.take().unwrap().text, "The screenshot was not saved");
}

#[test]
fn what_was_wrong_in_the_configuration_is_told_once_there_is_a_bar_to_see_it() {
    let mut w = World::new((200, 100), CONFIG);
    let desktop = w.f.state.desktop.as_mut().unwrap();
    desktop.config.problems = vec!["own:2: \"a\"".into(), "own:3: b".into()];
    desktop.problem_to_tell = desktop.config.first_problem();
    let told = |w: &mut World, now: Instant| {
        w.f.state.service_notification(now);
        w.f.state.desktop.as_ref().unwrap().notification.as_ref().map(|shown| shown.text.clone())
    };
    assert_eq!(told(&mut w, Instant::now()), None, "there is no bar yet");
    w.open_as("status", BAR);
    w.act(Action::Lock);
    assert_eq!(told(&mut w, Instant::now()), None, "the lock hides it");
    w.f.state.desktop.as_mut().unwrap().lock = None;
    let start = Instant::now();
    let text = Some("own:2: \"a\" (and 1 more)".to_string());
    assert_eq!(told(&mut w, start), text);
    assert_eq!(told(&mut w, start + Duration::from_millis(19_999)), text);
    assert_eq!(told(&mut w, start + Duration::from_secs(20)), None);
    assert_eq!(told(&mut w, start + Duration::from_secs(21)), None, "it is told once");
    let dir = tempfile::tempdir().unwrap();
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    let state = w.state(&mut caller);
    let kept: Vec<_> = state.get("config_errors").unwrap().as_array().unwrap().iter().map(|text| text.as_str().unwrap()).collect();
    assert_eq!(kept, ["own:2: \"a\"", "own:3: b"]);
}
