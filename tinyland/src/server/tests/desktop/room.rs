//! Programs that together fill the memory for pictures.
use super::*;
use crate::server::budget::{PixelLimits, Room, OVERDUE};
use crate::server::MAX_CALLBACKS_PER_SURFACE;

const TOTAL: usize = PixelLimits::LEAST.total;
/// An output full of pixels.
const SCREEN: usize = 1000 * 500 * 4;

impl World {
    /// Lets programs that the test has no connections of have `bytes`.
    fn others_have(&mut self, bytes: usize) {
        self.f.state.total_bytes = self.f.state.client_bytes.values().sum::<usize>() + bytes;
        self.f.state.service_held_commits();
    }

    fn shows(&self, at: (usize, usize)) -> bool { self.pixels(at).is_some() }

    fn released(&mut self, app: usize) -> usize {
        self.take_events(app).iter().filter(|(object, opcode, _)| (0xff00_0000..).contains(object) && *opcode == 0).count()
    }

    /// Makes everything that waits look as if it had waited longer.
    fn wait(&mut self, time: Duration) {
        for commit in self.f.state.held_commits.values_mut() { commit.waits.as_mut().unwrap().since -= time; }
        self.f.state.service_held_commits();
    }
}

#[test]
fn one_greedy_program_leaves_room_for_small_ones() {
    let mut w = World::new((1000, 500), "");
    w.others_have(TOTAL - 8 * SCREEN);
    let greedy = [w.connect_of(Some(7)), w.connect_of(Some(7))];
    // One window fills a workspace. Windows on others stay.
    let windows: Vec<_> = (0..6).map(|index| {
        w.act(Action::Workspace(index + 1));
        w.open(greedy[index % 2], 10 + index as u8)
    }).collect();
    let shown: Vec<_> = windows.iter().map(|at| w.shows(*at)).collect();
    assert_eq!(shown, [true, true, true, true, false, false], "as much stays free as it has");
    for app in greedy { w.alive(app); }

    let small: Vec<_> = (0..3).map(|index| {
        w.act(Action::Workspace(7 + index));
        let app = w.connect_of(Some(100 + index as i32));
        w.open(app, 60 + index as u8)
    }).collect();
    assert!(small.iter().all(|at| w.shows(*at)));
    assert_eq!(w.f.state.held_commits.len(), 2);
    assert!(w.f.state.wake_within(Instant::now()).is_some_and(|left| left > OVERDUE / 2 && left <= OVERDUE), "it is tried again once it is overdue");
    w.f.state.service_held_commits();
    assert_eq!(w.f.state.waiting_json(), "[{\"program\":\"app 7\",\"pid\":7}]");
    // The greedy one can still give memory back, and that is enough for its next window.
    w.take_events(greedy[0]);
    w.unmap(windows[0]);
    w.unmap(windows[1]);
    w.unmap(windows[2]);
    w.f.state.service_held_commits();
    assert!(w.shows(windows[4]) && w.shows(windows[5]));
    assert!(w.released(greedy[0]) > 0, "its buffer goes back");
    assert_eq!(w.f.state.waiting_json(), "[]");
    for app in 0..w.apps.len() { w.alive(app); }
}

#[test]
fn a_program_that_ends_makes_room_and_stops_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((1000, 500), "");
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    let (first, second) = (w.connect_of(Some(7)), w.connect_of(Some(8)));
    let a = w.open(first, 10);
    // Nothing is left, for a second window as little as for a first one.
    w.others_have(TOTAL - SCREEN);
    let hidden = w.open(first, 20);
    w.act(Action::Workspace(2));
    let b = w.open(second, 30);
    assert!(w.shows(a) && !w.shows(hidden) && !w.shows(b));
    w.f.state.service_held_commits();
    let waiting = |state: &Value| {
        let programs = field(state, "waiting_for_memory");
        programs.as_array().unwrap().iter().map(|program| field(program, "pid")).collect::<Vec<_>>()
    };
    let state = w.state(&mut caller);
    assert_eq!(waiting(&state), [Value::Number(7.0), Value::Number(8.0)]);
    assert_eq!(field(&state, "windows").as_array().unwrap().len(), 1);
    // The one that waits for a second window ends, and the other's first window appears.
    w.disconnect(first);
    w.f.state.service_held_commits();
    let b = (0, b.1);
    assert!(w.shows(b));
    assert_eq!(waiting(&w.state(&mut caller)), []);
    w.settle();
    w.present();
    assert_eq!(w.at(300, 250), 30);
    w.alive(0);
}

#[test]
fn a_program_that_waits_may_end_too() {
    let mut w = World::new((1000, 500), "");
    let (first, second) = (w.connect_of(Some(7)), w.connect_of(Some(8)));
    let shown = w.open(first, 10);
    w.others_have(TOTAL - SCREEN);
    w.act(Action::Workspace(2));
    let waits = w.open(second, 30);
    assert!(w.shows(shown) && !w.shows(waits));
    w.f.state.service_held_commits();
    assert_eq!(w.f.state.waiting_json(), "[{\"program\":\"app 8\",\"pid\":8}]");
    w.disconnect(second);
    w.f.state.service_held_commits();
    assert!(w.f.state.held_commits.is_empty());
    assert_eq!(w.f.state.waiting_json(), "[]");
    w.alive(first);
}

/// A program of its own that has `bytes`, with a surface and nothing of what the wire would add.
fn program(w: &mut World, pid: i32, bytes: usize) -> (Peer, wl_surface::WlSurface) {
    let peer = w.f.peer_of(Some(pid));
    let surface = w.f.peer_surface(&peer);
    w.f.state.client_bytes.insert(peer.client.id(), bytes);
    w.f.state.total_bytes += bytes;
    (peer, surface)
}

#[test]
fn full_windows_on_the_largest_outputs_always_have_room_to_change_their_size() {
    const GIB: usize = 1024 * 1024 * 1024;
    for (size, name) in [((3840, 2160), "4K"), ((7680, 4320), "8K")] {
        let full = size.0 as usize * size.1 as usize * 4;
        for memory in [None, Some(GIB / 2), Some(GIB), Some(2 * GIB), Some(16 * GIB)] {
            let mut w = World::new(size, "bar status top 30 status\n");
            w.f.state.memory = memory;
            let bar = size.0 as usize * 30 * 4;
            w.f.state.total_bytes = bar;
            // Two full windows of two programs, each of which was half as large and grows, one after the other.
            let (a, b) = (program(&mut w, 7, full / 2), program(&mut w, 8, full / 2));
            assert_eq!(w.f.state.room(&a.1.id(), full, full / 2, None), Room::Enough, "{name} with {memory:?}");
            let owner = Some(a.0.client.id());
            w.f.state.account(owner, full, full / 2);
            assert_eq!(w.f.state.room(&b.1.id(), full, full / 2, None), Room::Enough, "{name} with {memory:?}");
            let owner = Some(b.0.client.id());
            w.f.state.account(owner, full, full / 2);
            for (_, surface) in [&a, &b] { assert_eq!(w.f.state.room(&surface.id(), full, full, None), Room::Enough, "a picture of the same size"); }
        }
    }
}

#[test]
fn room_is_kept_for_a_picture_that_has_waited_too_long() {
    // An output takes 400 bytes.
    let mut w = World::new((10, 10), "");
    let mut large = program(&mut w, 7, 1200);
    let medium = program(&mut w, 8, 800);
    let small = program(&mut w, 9, 0);
    w.f.state.total_bytes = TOTAL - 3000;
    let buffer = w.f.peer_buffer(&large.0, 100, 10, 1).id().protocol_id();
    w.f.peer_request(&mut large.0, &large.1, SURFACE_ATTACH, &[buffer, 0, 0]);
    w.f.peer_request(&mut large.0, &large.1, SURFACE_COMMIT, &[]);
    let now = Instant::now();
    let long_ago = now.checked_sub(2 * OVERDUE).unwrap();
    let since = |w: &World| w.f.state.held_commits[&large.1.id()].waits.unwrap().since;
    let set = |w: &mut World, since, shared| w.f.state.held_commits.get_mut(&large.1.id()).unwrap().waits = Some(crate::server::held::Wait { since, shared });
    assert!(since(&w) <= now);
    let room = |w: &World, program: &(Peer, wl_surface::WlSurface), since| w.f.state.room(&program.1.id(), 400, 0, since);
    assert_eq!(room(&w, &medium, None), Room::Enough, "it may pass at first");
    set(&mut w, long_ago, true);
    assert_eq!(room(&w, &medium, None), Room::Full, "not any more");
    assert_eq!(room(&w, &medium, Some(now)), Room::Full);
    assert_eq!(room(&w, &medium, Some(long_ago - OVERDUE)), Room::Enough, "this one has waited even longer");
    assert_eq!(room(&w, &small, None), Room::Enough, "it fills no more than the output");
    assert_eq!(room(&w, &large, None), Room::Enough, "another picture of the same program");
    set(&mut w, long_ago, false);
    assert_eq!(room(&w, &medium, None), Room::Enough, "that one waits for its own program");
    // A picture that waited is not an error when it has become too large meanwhile.
    let size = PixelLimits::LEAST.program;
    assert_eq!((w.f.state.room(&small.1.id(), size + 1, 0, None), w.f.state.room(&small.1.id(), size + 1, 0, Some(now))), (Room::None, Room::Shrunk));
}

#[test]
fn of_two_pictures_that_fit_the_older_is_taken() {
    for first in [0, 1] {
        let mut w = World::new((10, 10), "");
        let mut programs = [program(&mut w, 7, 0), program(&mut w, 8, 0)];
        w.f.state.total_bytes = TOTAL;
        for index in [first, 1 - first] {
            let (peer, surface) = &mut programs[index];
            w.f.peer_commit(peer, surface, 5);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(w.f.state.held_commits.len(), 2);
        w.f.state.total_bytes = TOTAL - 8;
        w.f.state.service_held_commits();
        let shows = |index: usize| w.f.state.surfaces[&programs[index].1.id()].pixels.is_some();
        assert_eq!([shows(first), shows(1 - first)], [true, false]);
    }
}

#[test]
fn the_longest_wait_ends_first_and_a_large_program_is_not_passed_over_for_ever() {
    let mut w = World::new((1000, 500), "");
    let apps = [7, 8, 9].map(|pid| w.connect_of(Some(pid)));
    let full = (1000, 500);
    // The first has three outputs full and wants a fourth, the second has one and wants another.
    let shown: Vec<_> = [apps[0], apps[0], apps[0], apps[1]].into_iter().map(|app| w.open(app, 10)).collect();
    let [large, medium, small] = apps.map(|app| w.open(app, 20));
    for at in shown { w.paint(at, full); }
    // All that was opened so far had room. Now each asks for a full picture.
    let has = |w: &World| w.f.state.client_bytes.values().sum::<usize>();
    let grown = |w: &World, at| w.pixels(at).is_some_and(|pixels| pixels.bytes.len() == SCREEN);
    w.others_have(TOTAL - has(&w));
    for at in [large, medium, small] { w.paint(at, full); std::thread::sleep(Duration::from_millis(2)); }
    assert!(![large, medium, small].iter().any(|at| grown(&w, *at)));

    // Room for one: the first would have more than stays free, and so would the second. The small one goes.
    w.others_have(TOTAL - has(&w) - SCREEN);
    assert_eq!([large, medium, small].map(|at| grown(&w, at)), [false, false, true]);
    // As much free as the second has: it passes the first, which has waited longer.
    w.others_have(TOTAL - has(&w) - 4 * SCREEN);
    assert_eq!([large, medium].map(|at| grown(&w, at)), [false, true]);

    // The second gives it back and wants it again, but by now the first has waited too long to be passed.
    w.others_have(TOTAL - has(&w));
    w.paint(medium, (10, 10));
    w.others_have(TOTAL - has(&w));
    w.wait(OVERDUE);
    assert_eq!(w.f.state.wake_within(Instant::now()), None, "one that is overdue is tried only when something happens");
    w.paint(medium, full);
    let need = SCREEN - w.pixels(large).map_or(0, |pixels| pixels.bytes.len());
    w.others_have(TOTAL - has(&w) - need + 1);
    assert_eq!([large, medium].map(|at| grown(&w, at)), [false, false]);
    // A window of a program with little else is still not held up.
    w.paint(small, (10, 10));
    w.paint(small, (20, 10));
    assert_eq!(w.pixels(small).unwrap().width, 20);
    // Just enough for its picture ends its wait, and then the second's turn comes.
    w.others_have(TOTAL - has(&w) - need);
    assert_eq!([large, medium].map(|at| grown(&w, at)), [true, false]);
    w.others_have(TOTAL - has(&w) - 4 * SCREEN);
    assert!(grown(&w, medium));
    assert!(w.f.state.held_commits.is_empty());
    for app in apps { w.alive(app); }
}

#[test]
fn the_bar_and_the_lock_need_no_room() {
    let mut w = World::new((1000, 500), "bar status top 10 status\nunlock-check /bin/sh -c \"test $(cat) = x\"\n");
    let app = w.connect_of(Some(7));
    let window = w.open(app, 10);
    w.others_have(TOTAL + 1);
    let bar = w.open_as("status", 50);
    assert!(w.shows(bar));
    w.settle();
    w.present();
    assert_eq!((w.at(5, 5), w.at(300, 250)), (50, 10));
    // A bar as high as a window would be no bar.
    w.paint(bar, (1000, 21));
    assert_eq!(w.pixels(bar).unwrap().height, 10);

    w.f.state.lock().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !w.f.state.lock_settled() {
        assert!(Instant::now() < deadline);
        if w.f.state.presentable(Instant::now()) && w.f.state.pending_present { w.present(); }
        let _ = service_session(&mut None, &mut w.f.state);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(w.f.state.locked());
    for code in [45, 28] { w.key(code, true); w.key(code, false); }
    while w.f.state.locked() {
        assert!(Instant::now() < deadline);
        let _ = service_session(&mut None, &mut w.f.state);
        std::thread::sleep(Duration::from_millis(2));
    }
    w.settle();
    w.present();
    assert_eq!(w.at(300, 250), 10);
    assert!(w.shows(window));
}

#[test]
fn what_a_program_queues_while_it_waits_is_bounded_and_its_own() {
    let mut w = World::new((1000, 500), "");
    let app = w.connect_of(Some(7));
    let at = w.open(app, 10);
    w.others_have(TOTAL);
    w.take_events(app);
    // A program that draws by its own clock and asks for a callback each time.
    let surface = w.window(at).surface;
    let mut callbacks = Vec::new();
    let mut since = Vec::new();
    for _ in 0..3 * MAX_CALLBACKS_PER_SURFACE {
        let callback = w.id(app);
        w.call(app, surface, SURFACE_FRAME, &[callback]);
        callbacks.push(callback);
        let events = w.paint(at, (1000, 500));
        assert_eq!(display_errors(&events), []);
        since.push(w.f.state.held_commits.values().next().unwrap().waits.unwrap().since);
    }
    assert!(since.iter().all(|time| *time == since[0]), "a newer picture keeps the place in the line");
    let held = w.f.state.held_commits.values().next().unwrap();
    let left = held.callbacks.len();
    assert!(w.f.state.held_commits.len() == 1 && left <= MAX_CALLBACKS_PER_SURFACE);
    let events = w.take_events(app);
    let answered = callbacks.iter().filter(|callback| events.iter().any(|(object, opcode, _)| object == *callback && *opcode == 0)).count();
    assert_eq!(answered, callbacks.len() - left);
    let released = events.iter().filter(|(object, opcode, args)| *object >= 0xff00_0000 && *opcode == 0 && args.is_empty()).count();
    assert_eq!(released, callbacks.len() - 1, "only the newest buffer is kept");
    // Its file counts as the program's, though the program has destroyed the buffer.
    let object = w.f.state.surfaces.keys().next().unwrap().clone();
    assert_eq!((w.f.state.buffers.len(), w.f.state.count_program_files(&object)), (0, 1));
    w.others_have(0);
    assert_eq!((w.f.state.held_commits.len(), w.f.state.count_program_files(&object)), (0, 0));
    assert_eq!(w.pixels(at).unwrap().width, 1000);

    // A surface that goes away takes what waits with it.
    w.others_have(TOTAL);
    w.paint(at, (1000, 501));
    w.take_events(app);
    let (top, xdg) = (w.window(at).top, w.window(at).xdg);
    for object in [top, xdg, surface] { w.call(app, object, 0, &[]); }
    assert_eq!((w.f.state.held_commits.len(), w.released(app)), (0, 1));
}
