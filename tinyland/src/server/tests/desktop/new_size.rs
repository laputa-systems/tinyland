//! What a display of another size changes for the session on it.
use super::*;
use crate::positioner::Rect;

const BAR: &str = "bar status bottom 10 status\n";
const MODE: u16 = 1;
const DONE: u16 = 2;

fn floats_at(w: &World, at: (usize, usize)) -> (i32, i32, i32, i32) {
    let Rect { x, y, width, height } = w.placed(at).content;
    (x, y, width, height)
}

/// Windows and a bar on three workspaces, the last with a full window.
fn full_desk(size: (u32, u32)) -> (World, [(usize, usize); 6]) {
    let mut w = World::new(size, BAR);
    let app = w.connect();
    let bar = w.open_as("status", 50);
    let tiles = [w.open(app, 10), w.open(app, 20)];
    w.act(Action::Workspace(2));
    let floating = w.open(app, 30);
    w.act(Action::ToggleFloating);
    let hidden = w.open(app, 40);
    w.act(Action::Workspace(3));
    let full = w.open(app, 60);
    w.act(Action::ToggleFullscreen);
    w.present();
    (w, [bar, tiles[0], tiles[1], floating, hidden, full])
}

#[test]
fn windows_and_the_bar_follow_the_size_of_the_display() {
    // The first change keeps the number of pixels.
    for size in [(100, 200), (400, 300), (150, 80), (200, 100)] {
        let (mut w, windows) = full_desk((200, 100));
        let app = windows[1].0;
        let output = w.bind(app, "wl_output", 2);
        w.f.move_pointer(199.0, 99.0);
        w.apps[app].events.clear();
        w.f.state.show_on(size);
        let events: Vec<_> = w.take_events(app).into_iter().filter(|(object, ..)| *object == output).collect();
        if size == (200, 100) {
            assert!(events.is_empty(), "nothing changed");
        } else {
            assert_eq!(events, [(output, MODE, vec![3, size.0, size.1, 60000]), (output, DONE, vec![])]);
        }
        w.settle();
        let (fresh, others) = full_desk(size);
        for (index, (at, other)) in windows.into_iter().zip(others).enumerate() {
            // The floating one keeps its own size and place.
            if index == 3 { continue; }
            assert_eq!(w.window(at).configured, fresh.window(other).configured, "window {index} on {size:?}");
        }
        let (width, height) = (size.0 as i32, size.1 as i32);
        assert_eq!(w.window(windows[5]).configured, (width, height));
        assert_eq!(w.window(windows[0]).configured, (width, 10));
        let (x, y) = w.f.state.pointer.position;
        assert!(x < f64::from(size.0) && y < f64::from(size.1));
        let (x, y, wide, high) = floats_at(&w, windows[3]);
        assert!(x >= 0 && y >= 0 && (x + wide <= width || x <= 2) && (y + high <= height - 10 || y <= 2), "{x} {y} {wide} {high} on {size:?}");

        // The picture is whole, with nothing left of the old one.
        for workspace in 1..=3 {
            w.act(Action::Workspace(workspace));
            w.present();
            assert_eq!(w.f.state.framebuffer.len(), (width * height * 4) as usize);
            assert_eq!(w.f.state.framebuffer, w.f.state.compose(), "workspace {workspace} on {size:?}");
        }
    }
}

#[test]
fn a_popup_and_a_drag_end_with_the_old_size() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let at = w.open(app, 10);
    w.act(Action::ToggleFloating);
    w.f.move_pointer(100.0, 50.0);
    w.key(KEY_SUPER, true);
    w.button(BTN_LEFT, true);
    w.f.move_pointer(110.0, 50.0);
    assert!(w.f.state.desktop.as_ref().unwrap().drag.is_some());
    let base = w.apps[app].base;
    let (positioner, surface) = (w.id(app), w.id(app));
    w.call(app, base, 1, &[positioner]);
    w.call(app, positioner, 1, &[20, 20]);
    w.call(app, positioner, 2, &[0, 0, 5, 5]);
    let compositor = w.apps[app].compositor;
    w.call(app, compositor, 0, &[surface]);
    let xdg = w.id(app);
    w.call(app, base, 2, &[xdg, surface]);
    let popup = w.id(app);
    let parent = w.window(at).xdg;
    w.call(app, xdg, 2, &[popup, parent, positioner]);
    w.call(app, surface, SURFACE_COMMIT, &[]);
    w.apps[app].events.clear();
    w.f.state.show_on((300, 200));
    let events = w.take_events(app);
    assert!(events.contains(&(popup, 1, vec![])), "the popup is done: {events:?}");
    let place = w.placed(at).content;
    w.f.move_pointer(200.0, 150.0);
    assert_eq!(w.placed(at).content, place, "the pointer moves on alone");
    w.alive(app);
}

#[test]
fn a_window_that_was_told_a_size_and_shows_nothing_yet_is_told_the_new_one() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let at = (app, w.create(app, 10, (60, 40)));
    w.commit(at);
    assert_eq!(w.window(at).configured, (188, 88));
    w.f.state.show_on((300, 200));
    w.drain();
    assert_eq!((w.window(at).configured, w.window(at).configures), ((288, 188), 2));
    w.settle();
    w.present();
    assert_eq!(w.at(150, 100), 10);
}

#[test]
fn the_only_application_of_a_session_follows_too() {
    let mut f = Fixture::with_output((4, 2));
    let (surface, _, _) = mapped_toplevel(&mut f, 1);
    f.state.submit_damage();
    f.state.complete_frame(1);
    f.events();
    f.state.show_on((2, 4));
    let events = f.events();
    let top = f.state.toplevels.keys().next().unwrap().protocol_id();
    assert_eq!(events.iter().filter(|(object, opcode, _)| (*object, *opcode) == (top, 0)).map(|(_, _, args)| args[..2].to_vec()).collect::<Vec<_>>(), [[2, 4]]);
    // Its old picture is cut to the new shape, though the number of pixels is the same.
    f.state.submit_damage();
    assert_eq!(f.state.framebuffer, f.state.compose());
    f.state.complete_frame(2);
    f.show(&surface, 2, 4, 7);
    f.state.submit_damage();
    assert_eq!(f.state.framebuffer, f.state.compose());
    assert_eq!(f.state.framebuffer.len(), 32);
}

#[test]
fn without_a_display_a_lock_holds_at_once_and_is_what_the_next_one_shows() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "unlock-check /bin/sh -c \"exit 1\"\n");
    let app = w.connect();
    let at = w.open(app, 10);
    w.present();
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    w.f.state.abandon_frame();
    w.f.state.display_lost();
    // Windows live on meanwhile.
    assert_eq!(display_errors(&w.paint(at, w.window(at).configured)), []);
    let late = w.open(app, 20);
    w.assert_focused(late);
    w.run(&mut caller, &["lock"]);
    assert_eq!(field(&w.state(&mut caller), "locked"), Value::Bool(true));
    // One that the last display had not shown yet holds as well.
    let mut other = World::new((200, 100), "unlock-check /bin/sh -c \"exit 1\"\n");
    other.f.state.lock().unwrap();
    assert!(!other.f.state.lock_settled());
    other.f.state.display_lost();
    for _ in 0..200 {
        if other.f.state.lock_settled() { break; }
        other.f.state.service_lock(Instant::now(), crate::server::lock::since_boot());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(other.f.state.lock_settled() && other.f.state.locked());

    w.f.state.show_on((300, 200));
    assert!(w.f.state.pending_present);
    w.f.state.submit_damage();
    assert!(w.f.state.framebuffer.chunks(4).all(|pixel| pixel[0] != 10 && pixel[0] != 20), "no window shows");
}

/// Qt leaves the place of its content as it was if the new size comes while it waits to draw.
#[test]
fn a_program_that_waits_to_draw_may_do_so_before_it_is_told_another_size() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let hidden = w.open(app, 10);
    w.act(Action::Workspace(2));
    let shown = w.open(app, 20);
    w.present();
    w.f.state.display_lost();
    let [hidden_frame, shown_frame] = [hidden, shown].map(|at| {
        let (surface, callback) = (w.window(at).surface, w.id(app));
        w.call(app, surface, SURFACE_FRAME, &[callback]);
        w.call(app, surface, SURFACE_COMMIT, &[]);
        callback
    });
    w.apps[app].events.clear();
    w.f.state.show_on((200, 100));
    assert!(w.take_events(app).is_empty(), "the same size waits for the picture as ever");
    w.f.state.display_lost();
    w.f.state.show_on((300, 200));
    let objects: Vec<_> = w.take_events(app).into_iter().map(|(object, ..)| object).collect();
    let at = |object: u32| objects.iter().position(|other| *other == object);
    assert!(at(shown_frame).expect("it may draw") < at(w.window(shown).top).expect("it gets the new size"), "{objects:?}");
    assert_eq!(at(hidden_frame), None, "nobody sees this one");
    w.alive(app);
}
