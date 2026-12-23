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
