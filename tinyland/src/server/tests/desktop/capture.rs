use super::*;
use crate::server::agent_grants::Grants;
use crate::server::capture::MAX_CAPTURE_SESSIONS_PER_CLIENT;
use crate::server::lock::Lock;
use std::os::unix::fs::FileExt;

const OUTPUTS: &str = "ext_output_image_capture_source_manager_v1";
const TOPLEVELS: &str = "ext_foreign_toplevel_image_capture_source_manager_v1";
const COPIES: &str = "ext_image_copy_capture_manager_v1";
pub(super) const LIST: &str = "ext_foreign_toplevel_list_v1";
const WINDOWS: &str = "tinyland_observer_v1";
/// The first ID of the objects that the compositor makes.
pub(super) const SERVER_IDS: u32 = 0xff00_0000;
const PAINT_CURSORS: u32 = 1;
const FRAME_ATTACH: u16 = 1;
const FRAME_DAMAGE: u16 = 2;
const FRAME_CAPTURE: u16 = 3;
const READY: u16 = 3;
pub(super) const FAILED: u16 = 4;
const BUFFER_CONSTRAINTS: u32 = 1;
pub(super) const STOPPED: u32 = 2;

pub(super) struct Observer {
    pub(super) app: usize,
    pub(super) list: u32,
    outputs: u32,
    toplevels: u32,
    copies: u32,
    windows: u32,
    output: u32,
}

/// What an observer is told of a window: its title, place, shown part and focus.
type Told = (String, [i32; 4], [i32; 4], bool);

pub(super) struct Copy {
    session: u32,
    pub(super) frame: u32,
    buffer: wl_buffer::WlBuffer,
}

impl World {
    pub(super) fn observe(&mut self) -> Observer {
        self.f.state.offer_agents(Grants { observe: true, input: false });
        self.f.state.sync_discovery();
        self.f.state.create_capture_globals();
        let (socket, server) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let client = self.f.state.dh.insert_client(server, Arc::new(Connection { observer: true, ..Default::default() })).unwrap();
        self.apps.push(App { peer: Peer { client, socket }, globals: Vec::new(), next: 3, compositor: 0, base: 0, seat: 0, pointer: 0, keyboard: 0, windows: Vec::new(), events: Vec::new() });
        let app = self.apps.len() - 1;
        self.apps[app].globals = self.call(app, 1, 1, &[REGISTRY]);
        let output = self.bind(app, "wl_output", 2);
        let [outputs, toplevels, copies, list, windows] = [OUTPUTS, TOPLEVELS, COPIES, LIST, WINDOWS].map(|name| self.bind(app, name, 1));
        Observer { app, list, outputs, toplevels, copies, windows, output }
    }

    /// The handle the list last gave a window with this title.
    fn handle(&self, o: &Observer, title: &str) -> u32 {
        let events = &self.apps[o.app].events;
        let titled: Vec<u32> = events.iter().filter(|(id, opcode, args)| *id >= SERVER_IDS && *opcode == 2 && string(args) == title.as_bytes()).map(|(id, _, _)| *id).collect();
        events.iter().rev().find(|(id, opcode, args)| *id == o.list && *opcode == 0 && titled.contains(&args[0])).unwrap().2[0]
    }

    pub(super) fn session(&mut self, o: &Observer, handle: Option<u32>, options: u32) -> u32 {
        let (source, session) = (self.id(o.app), self.id(o.app));
        let (manager, of) = handle.map_or((o.outputs, o.output), |handle| (o.toplevels, handle));
        self.call(o.app, manager, 0, &[source, of]);
        self.call(o.app, o.copies, 0, &[session, source, options]);
        session
    }

    /// Serves the captures, and returns what the observer is told.
    pub(super) fn serve(&mut self, o: &Observer) -> Events {
        self.f.state.sync_discovery();
        self.f.state.service_captures();
        self.take_events(o.app)
    }

    fn told_size(&mut self, o: &Observer, session: u32) -> (i32, i32) {
        let events = self.serve(o);
        let own: Vec<_> = events.iter().filter(|(id, _, _)| *id == session).collect();
        assert_eq!(own.iter().map(|(_, opcode, _)| *opcode).collect::<Vec<_>>(), [0, 1, 4]);
        assert_eq!(own[1].2, [1], "XRGB8888");
        (own[0].2[0] as i32, own[0].2[1] as i32)
    }

    pub(super) fn capture(&mut self, o: &Observer, session: u32, size: (i32, i32)) -> Copy {
        let frame = self.id(o.app);
        self.call(o.app, session, 0, &[frame]);
        self.capture_in(o, session, frame, size)
    }

    /// A copy of the output, and the list of the windows in it.
    fn capture_windows(&mut self, o: &Observer, session: u32) -> (Copy, u32) {
        let (width, height) = self.f.state.out_size;
        let (frame, list) = (self.id(o.app), self.id(o.app));
        self.call(o.app, session, 0, &[frame]);
        self.call(o.app, o.windows, 1, &[list, frame]);
        (self.capture_in(o, session, frame, (width as i32, height as i32)), list)
    }

    /// The windows in a copy that is ready, or nothing while it waits.
    fn told(&mut self, o: &Observer, (copy, list): &(Copy, u32)) -> Option<Vec<Told>> {
        let events = self.serve(o);
        let own: Vec<_> = events.iter().filter(|(id, _, _)| [copy.frame, *list].contains(id)).collect();
        if own.is_empty() { return None; }
        let count = own.iter().filter(|(id, opcode, _)| id == list && *opcode == 0).count();
        let expected = [vec![(*list, 0); count], vec![(*list, 1)], [0, 1, 2, READY].map(|opcode| (copy.frame, opcode)).to_vec()].concat();
        assert_eq!(own.iter().map(|(id, opcode, _)| (*id, *opcode)).collect::<Vec<_>>(), expected);
        Some(own[..count].iter().map(|(_, _, args)| {
            let words = 1 + args[0].div_ceil(4) as usize;
            let numbers: Vec<i32> = args[words..].iter().map(|word| *word as i32).collect();
            let place = |from: usize| numbers[from..from + 4].try_into().unwrap();
            (self.title_of(&string(args)), place(0), place(4), numbers[8] == 1)
        }).collect())
    }

    fn title_of(&self, identifier: &[u8]) -> String {
        let window = self.f.state.discovery.window(std::str::from_utf8(identifier).unwrap()).unwrap();
        self.f.state.toplevels[window].managed.title.clone()
    }

    fn capture_in(&mut self, o: &Observer, session: u32, frame: u32, (width, height): (i32, i32)) -> Copy {
        let buffer = self.f.peer_buffer(&self.apps[o.app].peer, width, height, 0xee);
        self.call(o.app, frame, FRAME_ATTACH, &[buffer.id().protocol_id()]);
        self.call(o.app, frame, FRAME_DAMAGE, &[0, 0, width as u32, height as u32]);
        self.call(o.app, frame, FRAME_CAPTURE, &[]);
        Copy { session, frame, buffer }
    }

    fn end(&mut self, o: &Observer, copy: &Copy) {
        self.call(o.app, copy.frame, 0, &[]);
    }

    /// The blue bytes of a copy.
    fn copied(&self, copy: &Copy) -> Vec<u8> {
        let data = &self.f.state.buffers[&copy.buffer.id()].1;
        let mut bytes = vec![0; data.width as usize * data.height as usize * 4];
        data.file.read_exact_at(&mut bytes, 0).unwrap();
        bytes.chunks_exact(4).map(|pixel| pixel[0]).collect()
    }

    fn titled(&mut self, title: &str, fill: u8) -> (usize, usize) {
        let app = self.connect();
        self.open_with(app, fill, (60, 40), |w, at| { w.ask(at, TOPLEVEL_SET_TITLE, &text(title)); })
    }
}

/// The bytes of a string argument. What pads it to a whole word is arbitrary.
fn string(args: &[u32]) -> Vec<u8> {
    args[1..].iter().flat_map(|word| word.to_ne_bytes()).take(args[0] as usize - 1).collect()
}

pub(super) fn of(events: &Events, object: u32) -> Vec<(u16, Vec<u32>)> {
    events.iter().filter(|(id, _, _)| *id == object).map(|(_, opcode, args)| (*opcode, args.clone())).collect()
}

fn opcodes(events: &Events, object: u32) -> Vec<u16> {
    of(events, object).into_iter().map(|(opcode, _)| opcode).collect()
}

#[test]
fn only_clients_of_the_observer_socket_are_offered_the_windows_and_their_pictures() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    let app = w.connect();
    let offers = |w: &World, app: usize, name: &str| w.apps[app].globals.iter().any(|(_, _, args)| args[1..].starts_with(&text(name)));
    for name in [OUTPUTS, TOPLEVELS, COPIES, LIST, WINDOWS] {
        assert!(offers(&w, o.app, name) && !offers(&w, app, name), "{name}");
    }
}

#[test]
fn an_output_copy_is_what_the_output_shows() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    w.titled("a", 10);
    w.titled("b", 20);
    let session = w.session(&o, None, 0);
    assert_eq!(w.told_size(&o, session), (200, 100));
    let copy = w.capture(&o, session, (200, 100));
    let events = w.serve(&o);
    let answer = of(&events, copy.frame);
    assert_eq!(answer.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>(), [0, 1, 2, READY]);
    assert_eq!((&answer[0].1[..], &answer[1].1[..]), (&[0][..], &[0, 0, 200, 100][..]));
    // The copy was made before the output showed the same.
    w.f.state.remote_cursor = true;
    w.present();
    assert_eq!(w.copied(&copy), w.f.state.framebuffer.chunks_exact(4).map(|pixel| pixel[0]).collect::<Vec<_>>());
}

#[test]
fn the_cursor_is_in_a_copy_only_when_asked_for() {
    for remote in [false, true] {
        let mut w = World::new((64, 64), "");
        let o = w.observe();
        w.f.state.remote_cursor = remote;
        let [without, with] = [0, PAINT_CURSORS].map(|options| {
            let session = w.session(&o, None, options);
            w.told_size(&o, session);
            let copy = w.capture(&o, session, (64, 64));
            w.serve(&o);
            w.copied(&copy)
        });
        assert!(without.iter().all(|blue| *blue == 0));
        assert!(with[32 * 64 + 32..].iter().any(|blue| *blue != 0), "the arrow is in the middle");
    }
}

#[test]
fn a_window_copy_shows_that_window_alone_wherever_it_is() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    let a = w.titled("a", 10);
    w.titled("b", 20);
    w.open_popup(a, [0, 0, 30, 20], 30);
    // Its picture has a shadow, which the window's geometry leaves out.
    let inside = |x: usize, y: usize| (3..83).contains(&x) && (2..72).contains(&y);
    let pixels: Vec<u8> = (0..88).flat_map(|y| (0..90).flat_map(move |x| [if inside(x, y) { 10 } else { 1 }; 4])).collect();
    let picture = w.f.peer_buffer(&w.apps[a.0].peer, 90, 88, 0);
    w.f.state.buffers[&picture.id()].1.file.write_all_at(&pixels, 0).unwrap();
    let (surface, xdg) = (w.window(a).surface, w.window(a).xdg);
    w.call(a.0, xdg, XDG_SET_WINDOW_GEOMETRY, &[3, 2, 80, 70]);
    w.call(a.0, surface, SURFACE_ATTACH, &[picture.id().protocol_id(), 0, 0]);
    w.commit(a);
    w.f.state.run_action(&Action::Workspace(3)).unwrap();
    w.f.state.sync_discovery();
    w.drain();
    let handle = w.handle(&o, "a");
    let session = w.session(&o, Some(handle), 0);
    assert_eq!(w.told_size(&o, session), (80, 70));
    let copy = w.capture(&o, session, (80, 70));
    assert_eq!(opcodes(&w.serve(&o), copy.frame).last(), Some(&READY));
    assert_eq!(w.copied(&copy), vec![10; 80 * 70]);
}

#[test]
fn a_later_copy_waits_for_the_window_to_change() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    let (a, b) = (w.titled("a", 10), w.titled("b", 20));
    w.drain();
    w.f.state.sync_discovery();
    w.drain();
    let handle = w.handle(&o, "a");
    let session = w.session(&o, Some(handle), 0);
    let size = w.told_size(&o, session);
    assert_eq!(size, (90, 88));
    let first = w.capture(&o, session, size);
    assert_eq!(opcodes(&w.serve(&o), first.frame).last(), Some(&READY));
    assert_eq!(w.copied(&first), vec![10; 90 * 88], "the other window and the borders are not in it");
    w.end(&o, &first);

    let next = w.capture(&o, session, size);
    assert!(of(&w.serve(&o), next.frame).is_empty());
    w.paint(b, size);
    assert!(of(&w.serve(&o), next.frame).is_empty(), "another window changed");
    assert_eq!(w.copied(&next), vec![0xee; 90 * 88]);
    w.apps[a.0].windows[a.1].fill = 11;
    w.paint(a, size);
    assert_eq!(opcodes(&w.serve(&o), next.frame).last(), Some(&READY));
    assert_eq!(w.copied(&next), vec![11; 90 * 88]);
    w.end(&o, &next);

    // Another size is told before a frame of the old one is refused.
    let late = w.capture(&o, session, size);
    w.disconnect(b.0);
    w.settle();
    let events = w.serve(&o);
    assert_eq!(of(&events, session)[0], (0, vec![188, 88]));
    assert_eq!(of(&events, late.frame), [(FAILED, vec![BUFFER_CONSTRAINTS])]);
}

#[test]
fn a_closed_window_and_a_lock_end_the_sessions_for_good() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    let a = w.titled("a", 10);
    w.f.state.sync_discovery();
    w.drain();
    let handle = w.handle(&o, "a");
    let (window, output) = (w.session(&o, Some(handle), 0), w.session(&o, None, 0));
    w.serve(&o);
    let first = w.capture(&o, window, (188, 88));
    w.serve(&o);
    w.end(&o, &first);
    let waits = w.capture(&o, window, (188, 88));
    w.unmap(a);
    let events = w.serve(&o);
    assert_eq!((opcodes(&events, window), of(&events, waits.frame)), (vec![5], vec![(FAILED, vec![STOPPED])]));
    assert!(opcodes(&events, output).is_empty());

    w.settle();
    let hidden = w.capture(&o, output, (200, 100));
    w.f.state.desktop.as_mut().unwrap().lock = Some(Lock::new());
    let events = w.serve(&o);
    assert_eq!((opcodes(&events, output), of(&events, hidden.frame)), (vec![5], vec![(FAILED, vec![STOPPED])]));
    assert_eq!(w.copied(&hidden), vec![0xee; 200 * 100]);
    let locked = w.session(&o, None, 0);
    assert_eq!(opcodes(&w.serve(&o), locked), [5]);
    w.f.state.desktop.as_mut().unwrap().lock = None;
    w.end(&o, &hidden);
    let later = w.capture(&o, output, (200, 100));
    assert_eq!(of(&w.serve(&o), later.frame), [(FAILED, vec![STOPPED])]);
    let stale = w.session(&o, Some(handle), 0);
    assert_eq!(opcodes(&w.serve(&o), stale), [5]);
}

#[test]
fn a_copy_comes_with_the_windows_in_it() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    w.titled("a", 10);
    w.titled("b", 20);
    w.f.state.sync_discovery();
    w.drain();
    let session = w.session(&o, None, 0);
    w.told_size(&o, session);
    let first = w.capture_windows(&o, session);
    let windows = w.told(&o, &first).unwrap();
    assert_eq!(windows.len(), 2);
    let pixels = w.copied(&first.0);
    for (title, place, shown, focused) in &windows {
        let fill = if title == "a" { 10 } else { 20 };
        assert_eq!((place, *focused), (shown, title == "b"));
        let [x, y, width, height] = place.map(|side| side as usize);
        let inside = |at: usize| (x..x + width).contains(&(at % 200)) && (y..y + height).contains(&(at / 200));
        assert!(pixels.iter().enumerate().all(|(at, blue)| inside(at) == (*blue == fill)), "{title}");
    }
    w.end(&o, &first.0);

    // A floating window is told after what it covers.
    w.f.state.run_action(&Action::ToggleFloating).unwrap();
    w.settle();
    let floats = w.capture_windows(&o, session);
    let windows = w.told(&o, &floats).unwrap();
    assert_eq!(windows.iter().map(|(title, ..)| title.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    let [x, y, width, height] = windows[1].2;
    let within = |[left, top, wide, high]: [i32; 4]| left <= x && x + width <= left + wide && top <= y && y + height <= top + high;
    assert!(within(windows[0].2), "{windows:?}");
    assert_eq!(w.copied(&floats.0)[(y * 200 + x) as usize], 20);
    w.end(&o, &floats.0);

    let next = w.capture_windows(&o, session);
    assert_eq!(w.told(&o, &next), None);
    w.f.state.run_action(&Action::Workspace(3)).unwrap();
    assert_eq!(w.told(&o, &next), Some(Vec::new()));
}

#[test]
fn a_change_of_the_windows_alone_answers_a_frame_that_asks_for_them() {
    let mut w = World::configured((200, 100), &STYLE.replace("border 2", "border 0"));
    let o = w.observe();
    w.titled("a", 10);
    w.titled("b", 20);
    w.f.state.sync_discovery();
    w.drain();
    let session = w.session(&o, None, 0);
    w.told_size(&o, session);
    let focus = |windows: Option<Vec<Told>>| windows.unwrap().into_iter().find(|(.., focused)| *focused).unwrap().0;
    let first = w.capture_windows(&o, session);
    assert_eq!(focus(w.told(&o, &first)), "b");
    w.end(&o, &first.0);
    let next = w.capture_windows(&o, session);
    w.f.state.run_action(&Action::Focus(Step::Next)).unwrap();
    assert_eq!(focus(w.told(&o, &next)), "a");
    w.end(&o, &next.0);
    let pixels = w.capture(&o, session, (200, 100));
    assert!(of(&w.serve(&o), pixels.frame).is_empty());
    w.f.state.run_action(&Action::Focus(Step::Next)).unwrap();
    assert!(of(&w.serve(&o), pixels.frame).is_empty());
}

#[test]
fn a_window_that_fails_to_fit_is_told_whole_and_as_shown() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    let a = w.titled("a", 10);
    w.titled("b", 20);
    w.paint(a, (150, 120));
    w.f.state.sync_discovery();
    w.drain();
    let session = w.session(&o, None, 0);
    w.told_size(&o, session);
    let copy = w.capture_windows(&o, session);
    let windows = w.told(&o, &copy).unwrap();
    let (_, place, shown, _) = windows.iter().find(|(title, ..)| title == "a").unwrap();
    assert_eq!((place[2..].to_vec(), shown[2..].to_vec()), (vec![150, 120], vec![90, 88]));
    assert_eq!(place[..2], shown[..2]);
}

#[test]
fn a_frame_that_fails_tells_no_windows() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    w.titled("a", 10);
    w.f.state.sync_discovery();
    w.drain();
    let session = w.session(&o, None, 0);
    w.told_size(&o, session);
    let (copy, list) = w.capture_windows(&o, session);
    w.f.state.desktop.as_mut().unwrap().lock = Some(Lock::new());
    let events = w.serve(&o);
    assert_eq!((of(&events, copy.frame), of(&events, list)), (vec![(FAILED, vec![STOPPED])], Vec::new()));
}

#[test]
fn wrong_requests_for_windows_are_errors() {
    let wrong: [(&str, bool, fn(&mut World, &Observer, u32) -> Events, u32); 3] = [
        ("captured", false, |w, o, session| { let copy = w.capture(o, session, (64, 64)); let list = w.id(o.app); w.call(o.app, o.windows, 1, &[list, copy.frame]) }, 1),
        ("asked", false, |w, o, session| {
            let ids = [w.id(o.app), w.id(o.app), w.id(o.app)];
            w.call(o.app, session, 0, &[ids[0]]);
            w.call(o.app, o.windows, 1, &[ids[1], ids[0]]);
            w.call(o.app, o.windows, 1, &[ids[2], ids[0]])
        }, 2),
        ("a window", true, |w, o, session| { let ids = [w.id(o.app), w.id(o.app)]; w.call(o.app, session, 0, &[ids[0]]); w.call(o.app, o.windows, 1, &[ids[1], ids[0]]) }, 3),
    ];
    for (name, of_window, act, code) in wrong {
        let mut w = World::new((64, 64), "");
        let o = w.observe();
        w.titled("a", 10);
        w.f.state.sync_discovery();
        w.drain();
        let handle = of_window.then(|| w.handle(&o, "a"));
        let session = w.session(&o, handle, 0);
        let events = act(&mut w, &o, session);
        assert_eq!(display_errors(&events), [(o.windows, code)], "{name}");
    }
}

#[test]
fn wrong_requests_are_errors_and_sessions_are_bounded() {
    let wrong: [(&str, fn(&mut World, &Observer, u32) -> (u32, Events), u32); 5] = [
        ("no buffer", |w, o, session| { let frame = w.id(o.app); w.call(o.app, session, 0, &[frame]); (frame, w.call(o.app, frame, FRAME_CAPTURE, &[])) }, 1),
        ("damage", |w, o, session| { let frame = w.id(o.app); w.call(o.app, session, 0, &[frame]); (frame, w.call(o.app, frame, FRAME_DAMAGE, &[0, 0, 0, 1])) }, 2),
        ("captured", |w, o, session| { let copy = w.capture(o, session, (64, 64)); (copy.frame, w.call(o.app, copy.frame, FRAME_CAPTURE, &[])) }, 3),
        ("frame", |w, o, session| { let copy = w.capture(o, session, (64, 64)); let frame = w.id(o.app); (copy.session, w.call(o.app, session, 0, &[frame])) }, 1),
        ("option", |w, o, _| { let (source, session) = (w.id(o.app), w.id(o.app)); w.call(o.app, o.outputs, 0, &[source, o.output]); (o.copies, w.call(o.app, o.copies, 0, &[session, source, 2])) }, 1),
    ];
    for (name, act, code) in wrong {
        let mut w = World::new((64, 64), "");
        let o = w.observe();
        let session = w.session(&o, None, 0);
        let (object, events) = act(&mut w, &o, session);
        assert_eq!(display_errors(&events), [(object, code)], "{name}");
    }
    let mut w = World::new((64, 64), "");
    let o = w.observe();
    let sessions: Vec<u32> = (0..=MAX_CAPTURE_SESSIONS_PER_CLIENT).map(|_| w.session(&o, None, 0)).collect();
    let events = w.serve(&o);
    assert!(sessions[..MAX_CAPTURE_SESSIONS_PER_CLIENT].iter().all(|session| opcodes(&events, *session) == [0, 1, 4]));
    assert_eq!(opcodes(&events, sessions[MAX_CAPTURE_SESSIONS_PER_CLIENT]), [5]);
    let refused = w.capture(&o, sessions[MAX_CAPTURE_SESSIONS_PER_CLIENT], (64, 64));
    assert_eq!(of(&w.serve(&o), refused.frame), [(FAILED, vec![STOPPED])]);
    assert_eq!(w.f.state.captures.len(), MAX_CAPTURE_SESSIONS_PER_CLIENT);
    w.call(o.app, sessions[0], 1, &[]);
    let next = w.session(&o, None, 0);
    assert_eq!(w.told_size(&o, next), (64, 64));
}

#[test]
fn an_observer_that_does_not_read_delays_nobody_and_is_dropped() {
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    let window = w.titled("a", 10);
    let session = w.session(&o, None, 0);
    w.capture(&o, session, (200, 100));
    w.serve(&o);
    let (mut other, _peer) = UnixStream::pair().unwrap();
    other.set_nonblocking(true).unwrap();
    let name = |number: usize| format!("{number:0>200}");
    let retitle = |w: &mut World, number: usize| {
        w.ask(window, TOPLEVEL_SET_TITLE, &text(&name(number)));
        w.f.state.sync_discovery();
        w.f.state.service_captures();
        w.drain();
        assert_eq!(w.f.state.toplevels.values().next().unwrap().managed.title, name(number));
    };

    // One that is only busy gets everything when it reads again.
    std::mem::swap(&mut w.apps[o.app].peer.socket, &mut other);
    for number in 0..2000 { retitle(&mut w, number); }
    let mut unread = Vec::new();
    loop {
        w.f.display.flush_clients().unwrap();
        let bytes = drain_socket(&mut other);
        if bytes.is_empty() { break; }
        unread.extend(bytes);
    }
    let told: Vec<_> = messages(&unread).iter().filter(|(id, opcode, _)| *id >= SERVER_IDS && *opcode == 2).map(|(_, _, args)| string(args).to_vec()).collect();
    assert_eq!(told, (0..2000).map(|number| name(number).into_bytes()).collect::<Vec<_>>());

    // One that never reads is dropped, with its copies.
    let dropped = (0..100_000).find(|number| { retitle(&mut w, *number); w.f.state.captures.is_empty() }).unwrap();
    assert!((MAX_UNREAD_BYTES / 256..4 * MAX_UNREAD_BYTES / 200).contains(&dropped), "after {dropped} titles");
    w.f.state.sync_discovery();
    let o = w.observe();
    let session = w.session(&o, None, 0);
    assert_eq!(w.told_size(&o, session), (200, 100));
}

#[test]
fn the_observer_socket_needs_a_directory_of_its_owner_alone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wayland-0");
    let bind = |mode: u32| {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        ClientSocket::bind_observer(&path)
    };
    for mode in [0o710, 0o701, 0o755] {
        assert!(bind(mode).err().unwrap().contains("others may enter"));
        assert!(!path.exists());
    }
    let socket = bind(0o700).unwrap();
    assert!(socket.observer && path.exists());
    assert!(ClientSocket::bind_observer(&path).is_err(), "it is in use");
    assert!(ClientSocket::bind_observer(std::path::Path::new("wayland-0")).err().unwrap().contains("absolute"));
}
