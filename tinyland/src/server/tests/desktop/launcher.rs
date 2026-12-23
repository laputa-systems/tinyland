use super::*;

const D: u16 = 32;
const CONFIG: &str = "launcher menu\nbind super+d workspace 2\nbind super+q lock\nunlock-check /bin/sh -c \"exit 1\"\n";

impl World {
    fn open_as(&mut self, app_id: &str) -> (usize, usize) {
        let app = self.connect();
        self.open_with(app, 30, (60, 40), |w, at| {
            w.ask(at, TOPLEVEL_SET_APP_ID, &text(app_id));
        })
    }

    fn kind(&self, at: (usize, usize)) -> Placement {
        self.f.state.desktop.as_ref().unwrap().layout.placement(self.managed(at)).unwrap()
    }
}

#[test]
fn a_launcher_floats_in_the_middle_and_leaves_the_tiles_alone() {
    let mut w = World::new((200, 100), CONFIG);
    let app = w.connect();
    let tile = w.open(app, 10);
    let before = w.window(tile).configured;
    let launcher = w.open_as("menu");
    w.assert_focused(launcher);
    let placement = w.kind(launcher);
    assert_eq!((placement.kind, placement.content), (Kind::Floating, crate::positioner::Rect { x: 70, y: 30, width: 60, height: 40 }));
    assert_eq!(w.window(tile).configured, before);
    assert_eq!(w.window(launcher).closed, 0);
    let other = w.open_as("editor");
    assert_eq!(w.kind(other).kind, Kind::Tiled);
}

#[test]
fn a_launcher_is_asked_to_close_when_it_loses_the_focus() {
    let mut w = World::new((200, 100), CONFIG);
    let app = w.connect();
    let tile = w.open(app, 10);

    let clicked_away = w.open_as("menu");
    w.f.move_pointer(10.0, 10.0);
    w.button(BTN_LEFT, true);
    w.button(BTN_LEFT, false);
    w.assert_focused(tile);
    assert_ne!(w.window(clicked_away).closed, 0);

    let replaced = w.open_as("menu");
    let last = w.open_as("menu");
    assert_ne!(w.window(replaced).closed, 0);
    assert_eq!(w.window(last).closed, 0);

    w.key(KEY_SUPER, true);
    w.key(D, true);
    w.key(D, false);
    w.key(KEY_SUPER, false);
    w.drain();
    assert_ne!(w.window(last).closed, 0, "another workspace is shown");
    assert_eq!(w.window(tile).closed, 0);
}

#[test]
fn a_lock_closes_a_launcher_and_lets_none_stay_open_behind_it() {
    let mut w = World::new((200, 100), CONFIG);
    let open = w.open_as("menu");
    w.f.state.run_action(&Action::Lock).unwrap();
    w.drain();
    assert_ne!(w.window(open).closed, 0);

    let late = w.open_as("menu");
    assert_ne!(w.window(late).closed, 0);
    let other = w.open_as("editor");
    assert_eq!(w.window(other).closed, 0);
}
