use super::*;

const CLIENT_SIDE: u32 = 1;
const SERVER_SIDE: u32 = 2;

impl World {
    fn decorate(&mut self, at: (usize, usize)) -> (u32, Events) {
        let manager = self.bind(at.0, "zxdg_decoration_manager_v1", 2);
        let decoration = self.id(at.0);
        let top = self.window(at).top;
        let events = self.call(at.0, manager, 1, &[decoration, top]);
        (decoration, events)
    }
}

/// The modes that a decoration object was told, and how many configures came with them.
fn told(events: &Events, decoration: u32, xdg: u32) -> (Vec<u32>, usize) {
    let modes = events.iter().filter(|(object, opcode, _)| (*object, *opcode) == (decoration, 0)).map(|(_, _, args)| args[0]).collect();
    (modes, events.iter().filter(|(object, opcode, _)| (*object, *opcode) == (xdg, 0)).count())
}

#[test]
fn an_app_is_told_to_leave_out_its_title_bar_before_it_draws() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let at = (app, w.create(app, 10, (60, 40)));
    let (decoration, events) = w.decorate(at);
    let (xdg, top) = (w.window(at).xdg, w.window(at).top);
    assert_eq!(told(&events, decoration, xdg), (vec![], 0), "not before the first commit");
    let events: Vec<_> = w.commit(at).into_iter().filter(|(object, _, _)| [decoration, top, xdg].contains(object)).collect();
    assert_eq!(events.iter().map(|(object, _, _)| *object).collect::<Vec<_>>(), [decoration, top, xdg]);
    assert_eq!(events[0].2, [SERVER_SIDE]);
    w.settle();
    // It has its border and nothing else, like any other window.
    let mut plain = World::new((200, 100), "");
    let other = plain.connect();
    plain.open(other, 10);
    w.present();
    plain.present();
    assert_eq!(w.f.state.framebuffer, plain.f.state.framebuffer);
    // The mode isn't repeated with what else changes.
    w.apps[app].events.clear();
    let next = w.connect();
    w.open(next, 20);
    assert_eq!(told(&w.take_events(app), decoration, xdg).0, []);
}

#[test]
fn an_app_may_change_its_mind_about_its_title_bar() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let at = w.open(app, 10);
    let xdg = w.window(at).xdg;
    let size = w.window(at).configured;
    // A window that shows a picture may ask too.
    let (decoration, events) = w.decorate(at);
    assert_eq!(told(&events, decoration, xdg), (vec![SERVER_SIDE], 1));
    w.settle();
    for (opcode, args, mode) in [
        (1, &[CLIENT_SIDE][..], CLIENT_SIDE), (1, &[CLIENT_SIDE], CLIENT_SIDE), (1, &[SERVER_SIDE], SERVER_SIDE),
        (1, &[CLIENT_SIDE], CLIENT_SIDE), (2, &[], SERVER_SIDE),
    ] {
        assert_eq!(told(&w.call(app, decoration, opcode, args), decoration, xdg), (vec![mode], 1));
        w.settle();
        assert_eq!(w.window(at).configured, size);
    }
    // One that asks faster than it answers gets the last mode in the end.
    for turn in 0..50 { w.call(app, decoration, 1, &[1 + turn % 2]); }
    assert!(w.window(at).unanswered.len() < 10, "{:?}", w.window(at).unanswered);
    w.call(app, decoration, 1, &[CLIENT_SIDE]);
    w.apps[app].events.clear();
    w.settle();
    let events = w.take_events(app);
    assert_eq!(told(&events, decoration, xdg).0.last(), Some(&CLIENT_SIDE));
    w.alive(app);
}

#[test]
fn a_title_bar_object_and_its_window_may_go_in_any_order() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let at = w.open(app, 10);
    let (surface, xdg, top) = (w.window(at).surface, w.window(at).xdg, w.window(at).top);
    let (first, _) = w.decorate(at);
    w.call(app, first, 0, &[]);
    let (decoration, events) = w.decorate(at);
    assert_eq!(told(&events, decoration, xdg), (vec![SERVER_SIDE], 1));
    w.call(app, decoration, 1, &[CLIENT_SIDE]);
    w.settle();
    // A window that hides is told again when it comes back.
    w.call(app, surface, SURFACE_ATTACH, &[0, 0, 0]);
    w.commit(at);
    w.apps[app].windows[at.1].unanswered.clear();
    let events = w.commit(at);
    assert_eq!(told(&events, decoration, xdg), (vec![CLIENT_SIDE], 1));
    w.settle();
    w.call(app, top, 0, &[]);
    for (opcode, args) in [(1, &[SERVER_SIDE][..]), (2, &[]), (0, &[])] {
        assert_eq!(told(&w.call(app, decoration, opcode, args), decoration, xdg), (vec![], 0));
    }
    w.alive(app);
}

#[test]
fn a_second_title_bar_object_and_an_unknown_mode_are_errors() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let at = w.open(app, 10);
    w.decorate(at);
    let (second, events) = w.decorate(at);
    assert_eq!(display_errors(&events), [(second, 1)]);
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let at = w.open(app, 10);
    let (decoration, _) = w.decorate(at);
    assert_eq!(display_errors(&w.call(app, decoration, 1, &[3])), [(decoration, 3)]);
}
