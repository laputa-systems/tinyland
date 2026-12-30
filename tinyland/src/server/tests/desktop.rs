use super::surfaces::{wire, Peer};
use super::*;
use crate::json::{self, Value};
use crate::server::control::{Control, MAX_CLIENTS, MAX_REQUEST_BYTES};
use crate::config::{Action, DesktopConfig, Shot};
use crate::input::{BTN_LEFT, BTN_RIGHT};
use crate::layout::{Arrangement, Kind, Placement, Step, Swap, WindowId, MAX_FLOAT_SIDE};
use std::time::{Duration, Instant};

mod bar;
mod budget;
#[cfg(feature = "cua-qualification")]
mod agent_input;
#[cfg(feature = "cua-qualification")]
mod capture;
mod launcher;
mod lock;
#[cfg(feature = "physical")]
mod new_size;
mod room;
mod title_bars;
mod touchpad;

const REGISTRY: u32 = 2;
const SURFACE_ATTACH: u16 = 1;
const SURFACE_FRAME: u16 = 3;
const SURFACE_COMMIT: u16 = 6;
const POINTER_SET_CURSOR: u16 = 0;
const XDG_SET_WINDOW_GEOMETRY: u16 = 3;
const TOPLEVEL_SET_PARENT: u16 = 1;
const TOPLEVEL_SET_TITLE: u16 = 2;
const TOPLEVEL_SET_APP_ID: u16 = 3;
const TOPLEVEL_SET_MAX_SIZE: u16 = 7;
const TOPLEVEL_SET_MIN_SIZE: u16 = 8;
const TOPLEVEL_SET_MAXIMIZED: u16 = 9;
const TOPLEVEL_SET_FULLSCREEN: u16 = 11;
const TOPLEVEL_SET_MINIMIZED: u16 = 13;
const TOPLEVEL_UNSET_FULLSCREEN: u16 = 12;
const STATE_MAXIMIZED: u32 = 1;
const STATE_FULLSCREEN: u32 = 2;
const STATE_ACTIVATED: u32 = 4;
const TILED: [u32; 4] = [5, 6, 7, 8];
const FOCUSED: u8 = 0xf0;
const NORMAL: u8 = 0x70;
const STYLE: &str = "gap 4\nborder 2\nmaster-percent 50\nfocused-border f0f0f0\nnormal-border 707070\npointer-modifier super\n";

struct Window {
    surface: u32,
    xdg: u32,
    top: u32,
    fill: u8,
    /// The size used when the compositor leaves it to the client.
    natural: (i32, i32),
    configured: (i32, i32),
    states: Vec<u32>,
    unanswered: Vec<u32>,
    configures: usize,
    closed: usize,
}

/// A Wayland client on its own connection, speaking the wire protocol; only its buffers are made on the server side.
struct App {
    peer: Peer,
    globals: Events,
    next: u32,
    compositor: u32,
    base: u32,
    seat: u32,
    pointer: u32,
    keyboard: u32,
    windows: Vec<Window>,
    events: Events,
}

struct World {
    f: Fixture,
    apps: Vec<App>,
}

fn text(value: &str) -> Vec<u32> {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    let length = bytes.len() as u32;
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    std::iter::once(length).chain(bytes.chunks_exact(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap()))).collect()
}

impl World {
    fn new(size: (u32, u32), config: &str) -> Self {
        Self::configured(size, &format!("{STYLE}{config}"))
    }

    fn configured(size: (u32, u32), config: &str) -> Self {
        let mut f = Fixture::with_output(size);
        f.state.has_pointer = true;
        create_globals(&f.display.handle(), 3, 2);
        gestures::create_global(&f.display.handle());
        decoration::create_global(&f.display.handle());
        let config = DesktopConfig::parse(config).unwrap();
        f.state.desktop = Some(Desktop::new(config, size, Children::new(Vec::new())));
        World { f, apps: Vec::new() }
    }

    fn connect(&mut self) -> usize {
        self.connect_of(None)
    }

    /// Another connection of the process `pid`.
    fn connect_of(&mut self, pid: Option<i32>) -> usize {
        let peer = self.f.peer_of(pid);
        self.apps.push(App { peer, globals: Vec::new(), next: 3, compositor: 0, base: 0, seat: 0, pointer: 0, keyboard: 0, windows: Vec::new(), events: Vec::new() });
        let app = self.apps.len() - 1;
        let globals = self.call(app, 1, 1, &[REGISTRY]);
        self.apps[app].globals = globals;
        let compositor = self.bind(app, "wl_compositor", 4);
        let base = self.bind(app, "xdg_wm_base", 2);
        let seat = self.bind(app, "wl_seat", 5);
        let (pointer, keyboard) = (self.id(app), self.id(app));
        self.call(app, seat, 0, &[pointer]);
        self.call(app, seat, 1, &[keyboard]);
        let data = &mut self.apps[app];
        (data.compositor, data.base, data.seat, data.pointer, data.keyboard) = (compositor, base, seat, pointer, keyboard);
        app
    }

    fn bind(&mut self, app: usize, interface: &str, version: u32) -> u32 {
        let wanted = text(interface);
        let announces = |(object, opcode, args): &&(u32, u16, Vec<u32>)| *object == REGISTRY && *opcode == 0 && args[1..].starts_with(&wanted);
        let name = self.apps[app].globals.iter().find(announces).unwrap().2[0];
        let id = self.id(app);
        let mut args = vec![name];
        args.extend(wanted);
        args.extend([version, id]);
        self.call(app, REGISTRY, 0, &args);
        id
    }

    fn id(&mut self, app: usize) -> u32 {
        self.apps[app].next += 1;
        self.apps[app].next - 1
    }

    fn receive(&mut self, app: usize, bytes: &[u8]) -> Events {
        let app = &mut self.apps[app];
        let events = messages(bytes);
        for (object, opcode, args) in &events {
            for window in &mut app.windows {
                match opcode {
                    0 if window.top == *object => {
                        window.configured = (args[0] as i32, args[1] as i32);
                        window.states = args[3..].to_vec();
                        window.states.sort_unstable();
                        window.configures += 1;
                    }
                    1 if window.top == *object => window.closed += 1,
                    0 if window.xdg == *object => window.unanswered.push(args[0]),
                    _ => {}
                }
            }
        }
        app.events.extend(events.iter().cloned());
        events
    }

    fn call(&mut self, app: usize, object: u32, opcode: u16, args: &[u32]) -> Events {
        let bytes = wire(&mut self.f.display, &mut self.f.state, &mut self.apps[app].peer.socket, object, opcode, args);
        self.receive(app, &bytes)
    }

    fn drain(&mut self) {
        self.f.display.flush_clients().unwrap();
        for app in 0..self.apps.len() {
            let bytes = drain_socket(&mut self.apps[app].peer.socket);
            self.receive(app, &bytes);
        }
    }

    fn take_events(&mut self, app: usize) -> Events {
        self.drain();
        std::mem::take(&mut self.apps[app].events)
    }

    fn create(&mut self, app: usize, fill: u8, natural: (i32, i32)) -> usize {
        let (surface, xdg, top) = (self.id(app), self.id(app), self.id(app));
        let (compositor, base) = (self.apps[app].compositor, self.apps[app].base);
        self.apps[app].windows.push(Window {
            surface, xdg, top, fill, natural,
            configured: (0, 0), states: Vec::new(), unanswered: Vec::new(), configures: 0, closed: 0,
        });
        self.call(app, compositor, 0, &[surface]);
        self.call(app, base, 2, &[xdg, surface]);
        self.call(app, xdg, 1, &[top]);
        self.apps[app].windows.len() - 1
    }

    fn window(&self, at: (usize, usize)) -> &Window {
        &self.apps[at.0].windows[at.1]
    }

    fn ask(&mut self, at: (usize, usize), opcode: u16, args: &[u32]) -> Events {
        let top = self.window(at).top;
        self.call(at.0, top, opcode, args)
    }

    fn commit(&mut self, at: (usize, usize)) -> Events {
        let surface = self.window(at).surface;
        self.call(at.0, surface, SURFACE_COMMIT, &[])
    }

    fn paint(&mut self, at: (usize, usize), size: (i32, i32)) -> Events {
        let (surface, fill) = (self.window(at).surface, self.window(at).fill);
        let peer = &self.apps[at.0].peer;
        let bytes = vec![fill; size.0 as usize * size.1 as usize * 4];
        let file = tempfile::tempfile().unwrap();
        std::os::unix::fs::FileExt::write_all_at(&file, &bytes, 0).unwrap();
        let buffer = peer.client.create_resource::<wl_buffer::WlBuffer, (), State>(&self.f.state.dh, 1, ()).unwrap();
        self.f.state.buffers.insert(buffer.id(), (buffer.clone(), ShmBufferData {
            file: Arc::new(file), offset: 0, width: size.0, height: size.1, stride: size.0 * 4, format: ShmFormat::Xrgb8888,
        }));
        self.call(at.0, surface, SURFACE_ATTACH, &[buffer.id().protocol_id(), 0, 0]);
        let events = self.commit(at);
        self.f.state.buffers.remove(&buffer.id());
        events
    }

    fn ack(&mut self, at: (usize, usize)) -> bool {
        let window = &mut self.apps[at.0].windows[at.1];
        let (xdg, serial) = (window.xdg, window.unanswered.pop());
        window.unanswered.clear();
        if let Some(serial) = serial {
            self.call(at.0, xdg, 4, &[serial]);
        }
        serial.is_some()
    }

    fn wanted_size(&self, at: (usize, usize)) -> (i32, i32) {
        let window = self.window(at);
        let side = |configured: i32, natural: i32| if configured == 0 { natural } else { configured };
        (side(window.configured.0, window.natural.0), side(window.configured.1, window.natural.1))
    }

    /// Lets every client answer its configures with a matching frame until none is left.
    fn settle(&mut self) {
        for _ in 0..50 {
            self.drain();
            let mut quiet = true;
            for app in 0..self.apps.len() {
                for window in 0..self.apps[app].windows.len() {
                    if self.ack((app, window)) {
                        quiet = false;
                        self.paint((app, window), self.wanted_size((app, window)));
                    }
                }
            }
            if quiet {
                return;
            }
        }
        panic!("the compositor never stops configuring");
    }

    fn open(&mut self, app: usize, fill: u8) -> (usize, usize) {
        self.open_with(app, fill, (60, 40), |_, _| {})
    }

    fn open_with(&mut self, app: usize, fill: u8, natural: (i32, i32), prepare: impl FnOnce(&mut Self, (usize, usize))) -> (usize, usize) {
        let at = (app, self.create(app, fill, natural));
        prepare(self, at);
        self.commit(at);
        self.settle();
        at
    }

    /// Opens a popup at a place in the geometry of its parent.
    fn open_popup(&mut self, parent: (usize, usize), [x, y, width, height]: [u32; 4], fill: u8) -> (usize, usize) {
        let app = parent.0;
        let (base, compositor, parent_xdg) = (self.apps[app].base, self.apps[app].compositor, self.window(parent).xdg);
        let (positioner, surface, xdg, popup) = (self.id(app), self.id(app), self.id(app), self.id(app));
        self.call(app, base, 1, &[positioner]);
        self.call(app, positioner, 1, &[width, height]);
        self.call(app, positioner, 2, &[x, y, 1, 1]);
        self.call(app, positioner, 4, &[8]);
        self.call(app, compositor, 0, &[surface]);
        self.call(app, base, 2, &[xdg, surface]);
        self.call(app, xdg, 2, &[popup, parent_xdg, positioner]);
        let events = self.call(app, surface, SURFACE_COMMIT, &[]);
        let configure = events.iter().find(|(object, opcode, _)| *object == popup && *opcode == 0).unwrap();
        assert_eq!(configure.2, [x, y, width, height]);
        let serial = events.iter().find(|(object, opcode, _)| *object == xdg && *opcode == 0).unwrap().2[0];
        self.call(app, xdg, 4, &[serial]);
        self.apps[app].windows.push(Window {
            surface, xdg, top: popup, fill, natural: (width as i32, height as i32),
            configured: (0, 0), states: Vec::new(), unanswered: Vec::new(), configures: 0, closed: 0,
        });
        let at = (app, self.apps[app].windows.len() - 1);
        self.paint(at, (width as i32, height as i32));
        at
    }

    /// Opens the window of a program of its own that has an app ID.
    fn open_as(&mut self, app_id: &str, fill: u8) -> (usize, usize) {
        let app = self.connect();
        self.open_with(app, fill, (60, 40), |w, at| {
            w.ask(at, TOPLEVEL_SET_APP_ID, &text(app_id));
        })
    }

    /// Maps a window that was unmapped, which also lost its app ID.
    fn map_as(&mut self, at: (usize, usize), app_id: &str) {
        self.ask(at, TOPLEVEL_SET_APP_ID, &text(app_id));
        self.commit(at);
        self.settle();
    }

    /// Ends the connection of an app that has a window. A test that starts a program at this moment may keep the socket open a little longer.
    fn disconnect(&mut self, app: usize) {
        let before = self.f.state.toplevels.len();
        drop(self.apps.remove(app));
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.f.state.toplevels.len() == before {
            assert!(Instant::now() < deadline, "the client stays connected");
            self.f.display.dispatch_clients(&mut self.f.state).unwrap();
        }
    }

    fn unmap(&mut self, at: (usize, usize)) {
        let surface = self.window(at).surface;
        self.call(at.0, surface, SURFACE_ATTACH, &[0, 0, 0]);
        self.commit(at);
        self.settle();
    }

    fn managed(&self, at: (usize, usize)) -> WindowId {
        let top = self.window(at).top;
        let client = self.apps[at.0].peer.client.id();
        self.f.state.toplevels.values()
            .find(|data| data.resource.id().protocol_id() == top && data.resource.client().is_some_and(|owner| owner.id() == client))
            .and_then(|data| data.managed.window).expect("the window is mapped")
    }

    fn act(&mut self, action: Action) {
        self.f.state.run_action(&action).unwrap();
        self.settle();
    }

    /// Presents one frame and checks the damage-tracked output against an independent full composition.
    fn present(&mut self) -> Vec<(u32, u32, u32, u32)> {
        assert!(self.f.state.presentable(Instant::now()), "nothing holds the frame");
        let rects = self.f.state.submit_damage();
        self.f.state.complete_frame(1);
        assert!(self.f.state.framebuffer == self.f.state.compose(), "damage-tracked output differs from a full composition");
        rects
    }

    fn at(&self, x: i32, y: i32) -> u8 {
        self.f.state.framebuffer[(y as usize * self.f.state.out_size.0 as usize + x as usize) * 4]
    }

    fn focused_surface(&self) -> Option<(usize, u32)> {
        let focus = self.f.state.active_surface()?;
        let client = self.f.state.client_of_surface(&focus)?;
        Some((self.apps.iter().position(|app| app.peer.client.id() == client)?, focus.protocol_id()))
    }

    fn assert_focused(&self, at: (usize, usize)) {
        assert_eq!(self.focused_surface(), Some((at.0, self.window(at).surface)));
        assert!(self.window(at).states.contains(&STATE_ACTIVATED));
    }
}

fn with(states: &[u32], more: &[u32]) -> Vec<u32> {
    let mut all = [states, more].concat();
    all.sort_unstable();
    all
}

#[test]
fn two_clients_are_tiled_with_borders_and_only_the_focused_one_is_activated() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    assert_eq!((w.window(first).configured, w.window(first).states.clone()), ((188, 88), with(&TILED, &[STATE_ACTIVATED])));
    assert_eq!(w.window(first).configures, 1, "the first configure already names the tile");
    let second = w.open(b, 20);
    assert_eq!((w.window(second).configured, w.window(second).states.clone()), ((90, 88), with(&TILED, &[STATE_ACTIVATED])));
    assert_eq!((w.window(first).configured, w.window(first).states.clone()), ((90, 88), TILED.to_vec()));
    w.assert_focused(second);
    w.present();
    assert_eq!((w.at(3, 50), w.at(4, 50), w.at(6, 50), w.at(95, 50), w.at(96, 50)), (0, FOCUSED, 20, 20, FOCUSED));
    assert_eq!((w.at(99, 50), w.at(102, 50), w.at(104, 50), w.at(193, 50), w.at(195, 50), w.at(196, 50)), (0, NORMAL, 10, 10, NORMAL, 0));

    w.act(Action::Swap(Swap::Master));
    w.present();
    assert_eq!((w.at(50, 50), w.at(150, 50)), (10, 20));
    w.act(Action::Focus(Step::Next));
    w.assert_focused(first);
    assert!(!w.window(second).states.contains(&STATE_ACTIVATED));
}

#[test]
fn a_resized_tile_keeps_the_previous_frame_until_its_client_answers() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    w.present();
    let second = (b, w.create(b, 20, (60, 40)));
    w.commit(second);
    w.ack(second);
    w.paint(second, w.wanted_size(second));
    w.drain();
    assert_eq!(w.window(first).configured, (90, 88));

    let start = Instant::now();
    assert!(!w.f.state.presentable(start), "the first client has not answered its new size");
    w.paint(first, (188, 88));
    assert!(!w.f.state.presentable(start), "a frame committed before the acknowledgment is not the resized one");
    w.ack(first);
    assert!(!w.f.state.presentable(start), "an acknowledgment without a frame shows nothing new");
    assert!(w.f.state.hold_timeout(start).is_some_and(|left| left > Duration::ZERO));
    w.paint(first, (90, 88));
    assert!(w.f.state.presentable(start));
    w.present();
    assert_eq!((w.at(50, 50), w.at(150, 50)), (20, 10));
}

#[test]
fn each_new_size_is_waited_for_as_long_as_the_first() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.present();
    let mut now = Instant::now();
    for _ in 0..2 {
        w.f.state.run_action(&Action::ResizeMaster(5)).unwrap();
        w.drain();
        assert!(!w.f.state.presentable(now), "both have yet to answer");
        assert!(!w.f.state.presentable(now + Duration::from_millis(99)));
        for window in [first, second] {
            w.ack(window);
            w.paint(window, w.wanted_size(window));
        }
        assert!(w.f.state.presentable(now + Duration::from_millis(99)));
        w.present();
        now += Duration::from_secs(1);
    }
}

#[test]
fn a_client_that_never_answers_delays_one_frame_and_is_clipped_to_its_tile() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let stuck = w.open(a, 10);
    w.present();
    let second = (b, w.create(b, 20, (60, 40)));
    w.commit(second);
    w.ack(second);
    w.paint(second, w.wanted_size(second));
    let start = Instant::now();
    assert!(!w.f.state.presentable(start));
    assert!(!w.f.state.presentable(start + Duration::from_millis(99)));
    assert!(w.f.state.presentable(start + Duration::from_millis(100)));
    w.present();
    assert_eq!((w.at(50, 50), w.at(150, 50), w.at(195, 50), w.at(197, 50)), (20, 10, NORMAL, 0), "the old frame does not leave its tile");
    w.f.state.run_action(&Action::ResizeMaster(10)).unwrap();
    w.drain();
    w.ack(second);
    w.paint(second, w.wanted_size(second));
    assert!(w.f.state.presentable(start + Duration::from_millis(101)), "an unresponsive client holds nothing a second time");
    w.settle();
    assert!(w.window(stuck).unanswered.is_empty());
    w.present();
}

#[test]
fn a_late_client_holds_the_output_again_only_after_answering_with_the_wanted_size() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let slow = w.open(a, 10);
    w.present();
    let second = (b, w.create(b, 20, (60, 40)));
    w.commit(second);
    w.ack(second);
    w.paint(second, w.wanted_size(second));
    let start = Instant::now();
    assert!(!w.f.state.presentable(start));
    assert!(w.f.state.presentable(start + Duration::from_millis(100)));
    w.present();
    let resize = |w: &mut World, percent: i32| {
        w.f.state.run_action(&Action::ResizeMaster(percent)).unwrap();
        w.drain();
        w.ack(second);
        w.paint(second, w.wanted_size(second));
    };
    w.drain();
    w.ack(slow);
    w.commit(slow);
    resize(&mut w, 10);
    assert!(w.f.state.presentable(Instant::now()), "acknowledging without a new frame earns no second hold");
    w.settle();
    w.present();
    resize(&mut w, -10);
    assert!(!w.f.state.presentable(Instant::now()), "a client that caught up is waited for again");
}

#[test]
fn a_floating_window_cannot_claim_a_size_that_overflows_the_layout() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let window = w.open(app, 10);
    w.act(Action::ToggleFloating);
    let xdg = w.window(window).xdg;
    w.call(app, xdg, XDG_SET_WINDOW_GEOMETRY, &[0, 0, i32::MAX as u32, i32::MAX as u32]);
    w.commit(window);
    w.settle();
    w.present();
    let content = w.placed(window).content;
    assert_eq!((content.width, content.height), (MAX_FLOAT_SIDE, MAX_FLOAT_SIDE));
}

#[test]
fn the_pointer_is_shown_again_when_a_client_that_hid_it_disconnects() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    w.open(app, 10);
    w.f.move_pointer(100.0, 50.0);
    w.drain();
    let shown = w.f.state.arrow_placement();
    assert!(shown.is_some());
    let pointer = w.apps[app].pointer;
    let serial = w.f.state.pointer.enter_serial;
    w.call(app, pointer, POINTER_SET_CURSOR, &[serial, 0, 0, 0]);
    w.present();
    assert_eq!(w.f.state.arrow_placement(), None, "the client hides the pointer");
    w.disconnect(app);
    assert!(w.f.state.toplevels.is_empty());
    assert_eq!(w.f.state.arrow_placement(), shown);
    w.present();
}

#[test]
fn a_client_waiting_for_its_frame_callback_is_not_kept_waiting_by_a_resize() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let animated = w.open(a, 10);
    w.present();
    let callback = w.id(a);
    let surface = w.window(animated).surface;
    w.call(a, surface, SURFACE_FRAME, &[callback]);
    w.commit(animated);
    let second = (b, w.create(b, 20, (60, 40)));
    w.commit(second);
    w.ack(second);
    w.paint(second, w.wanted_size(second));
    w.present();
    let events = w.take_events(a);
    assert!(events.iter().any(|(object, opcode, _)| *object == callback && *opcode == 0), "the frame completes its callback");
}

#[test]
fn size_limits_shape_configures_and_fixed_size_windows_float() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let bounded = w.open_with(app, 10, (60, 40), |w, at| {
        w.ask(at, TOPLEVEL_SET_MIN_SIZE, &[30, 95]);
        w.ask(at, TOPLEVEL_SET_MAX_SIZE, &[120, 0]);
    });
    assert_eq!(w.window(bounded).configured, (120, 95));
    w.present();
    assert_eq!((w.at(100, 93), w.at(100, 94), w.at(100, 96)), (10, FOCUSED, 0), "a client larger than its tile is clipped to it");
    let fixed = w.open_with(app, 20, (50, 30), |w, at| {
        w.ask(at, TOPLEVEL_SET_MIN_SIZE, &[50, 30]);
        w.ask(at, TOPLEVEL_SET_MAX_SIZE, &[50, 30]);
    });
    assert_eq!((w.window(fixed).configured, w.window(fixed).states.clone()), ((0, 0), vec![STATE_ACTIVATED]));
    w.present();
    assert_eq!((w.at(75, 35), w.at(74, 35), w.at(124, 64), w.at(125, 64)), (20, FOCUSED, 20, FOCUSED));
    assert_eq!((w.at(73, 33), w.at(126, 33), w.at(73, 66), w.at(126, 66)), (FOCUSED, FOCUSED, FOCUSED, FOCUSED), "the border has its corners");
    assert_eq!((w.at(72, 33), w.at(72, 66)), (10, 10));

    w.ask(bounded, TOPLEVEL_SET_MAX_SIZE, &[110, 0]);
    w.commit(bounded);
    w.settle();
    assert_eq!(w.window(bounded).configured, (110, 95), "a limit that changes later counts too");

    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let window = (app, w.create(app, 1, (10, 10)));
    w.ask(window, TOPLEVEL_SET_MIN_SIZE, &[50, 30]);
    w.ask(window, TOPLEVEL_SET_MAX_SIZE, &[40, 30]);
    let events = w.commit(window);
    assert_eq!(display_errors(&events), [(w.window(window).top, 2)], "a minimum above the maximum is invalid_size");
}

#[test]
fn a_menu_covers_a_window_that_floats_over_its_own() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let tile = w.open(app, 10);
    let top = w.window(tile).top;
    w.open_with(app, 20, (100, 60), |w, at| {
        w.ask(at, TOPLEVEL_SET_PARENT, &[top]);
    });
    w.act(Action::FocusWindow(w.managed(tile)));
    w.assert_focused(tile);
    w.present();
    assert_eq!(w.at(90, 40), 20, "the dialog floats over the tile");

    let menu = w.open_popup(tile, [80, 30, 40, 40], 40);
    w.present();
    assert_eq!((w.at(90, 40), w.at(124, 40), w.at(60, 40)), (40, 40, 20));
    w.f.move_pointer(90.0, 40.0);
    let events = w.take_events(app);
    let pointer = w.apps[app].pointer;
    let enter = events.iter().rev().find(|(object, opcode, _)| *object == pointer && *opcode == POINTER_ENTER).unwrap();
    assert_eq!(enter.2[1], w.window(menu).surface, "the menu gets the pointer too");

    let popup = w.window(menu).top;
    w.act(Action::Focus(Step::Next));
    let events = w.take_events(app);
    assert!(events.iter().any(|(object, opcode, _)| (*object, *opcode) == (popup, POPUP_DONE)), "a menu closes when another window gets the focus");
    w.present();
    assert_eq!(w.at(124, 40), 20);
    w.paint(menu, (40, 40));
    w.present();
    assert_eq!(w.at(124, 40), 20, "and does not come back with its next picture");
}

#[test]
fn a_dialog_floats_over_its_parent_and_a_popup_reaches_over_the_neighbouring_tile() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let parent = w.open(a, 10);
    let other = w.open(b, 20);
    let parent_top = w.window(parent).top;
    let dialog = w.open_with(a, 30, (40, 20), |w, at| {
        w.ask(at, TOPLEVEL_SET_PARENT, &[parent_top]);
    });
    w.assert_focused(dialog);
    w.present();
    assert_eq!((w.at(149, 50), w.at(129, 50), w.at(128, 50), w.at(120, 50)), (30, 30, FOCUSED, 10), "centered over the parent");

    w.act(Action::Focus(Step::Next));
    w.act(Action::FocusWindow(w.managed(other)));
    w.present();
    assert_eq!(w.at(149, 50), 30, "a dialog stays above the tiles without the focus");

    let popup = w.open_popup(other, [80, 10, 30, 10], 40);
    let surface = w.window(popup).surface;
    w.present();
    assert_eq!((w.at(86, 16), w.at(115, 16), w.at(116, 16)), (40, 40, 10), "the popup starts at its parent's origin and covers the next tile");
    w.f.move_pointer(110.0, 18.0);
    let events = w.take_events(b);
    let pointer = w.apps[b].pointer;
    let enter = events.iter().rev().find(|(object, opcode, _)| *object == pointer && *opcode == POINTER_ENTER).unwrap();
    assert_eq!(enter.2[1], surface);
    assert!(enter.2[2].abs_diff(fixed(24.0)) <= 1 && enter.2[3].abs_diff(fixed(2.0)) <= 1, "{enter:?}");
}

#[test]
fn a_window_cannot_become_its_own_ancestor() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let parent = w.open(app, 10);
    let parent_top = w.window(parent).top;
    let child = w.open_with(app, 20, (40, 20), |w, at| {
        w.ask(at, TOPLEVEL_SET_PARENT, &[parent_top]);
    });
    let child_top = w.window(child).top;
    let events = w.ask(parent, TOPLEVEL_SET_PARENT, &[child_top]);
    assert_eq!(display_errors(&events), [(parent_top, 1)]);
}

#[test]
fn fullscreen_covers_the_output_and_returns_to_its_tile() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.present();
    w.ask(second, TOPLEVEL_SET_FULLSCREEN, &[0]);
    w.settle();
    assert_eq!((w.window(second).configured, w.window(second).states.clone()), ((200, 100), vec![STATE_FULLSCREEN, STATE_ACTIVATED]));
    w.present();
    assert_eq!((w.at(0, 0), w.at(199, 99)), (20, 20));
    w.paint(second, (100, 60));
    w.present();
    assert_eq!((w.at(0, 0), w.at(49, 50), w.at(50, 50), w.at(149, 79), w.at(150, 79)), (0, 0, 20, 20, 0), "a smaller surface is centered on black");
    w.ask(second, TOPLEVEL_UNSET_FULLSCREEN, &[]);
    w.settle();
    assert_eq!((w.window(second).configured, w.window(second).states.clone()), ((90, 88), with(&TILED, &[STATE_ACTIVATED])));
    w.present();
    assert_eq!((w.at(50, 50), w.at(150, 50)), (20, 10));

    let before = w.window(first).configures;
    w.ask(first, TOPLEVEL_SET_MAXIMIZED, &[]);
    assert_eq!(w.window(first).configures, before + 1, "a tiled client that asks to be maximized still gets its answer");
    assert_eq!((w.window(first).configured, w.window(first).states.clone()), ((90, 88), TILED.to_vec()));
    w.act(Action::Arrange(Arrangement::Floating));
    assert_eq!((w.window(first).configured, w.window(first).states.clone()), ((200, 100), vec![STATE_MAXIMIZED]));
}

#[test]
fn a_window_that_asks_to_be_minimized_is_told_that_it_stays() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.present();
    for (window, states) in [(second, with(&TILED, &[STATE_ACTIVATED])), (first, TILED.to_vec())] {
        let before = (w.window(window).configures, w.window(window).configured);
        w.ask(window, TOPLEVEL_SET_MINIMIZED, &[]);
        assert_eq!((w.window(window).configures, w.window(window).configured), (before.0 + 1, before.1));
        assert_eq!(w.window(window).states, states);
    }
    w.assert_focused(second);
    w.present();
    assert_eq!((w.at(50, 50), w.at(150, 50)), (20, 10), "both are still shown");
}

#[test]
fn shipped_tags_select_move_wrap_and_show_each_window_once() {
    let mut w = World::configured((200, 100), include_str!("../../../data/desktop.conf"));
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    let press = |w: &mut World, code, shift| {
        w.key(KEY_SUPER, true);
        if shift { w.key(KEY_SHIFT, true); }
        w.key(code, true);
        w.key(code, false);
        if shift { w.key(KEY_SHIFT, false); }
        w.key(KEY_SUPER, false);
        w.settle();
    };
    let view = |w: &World| w.f.state.desktop.as_ref().unwrap().layout.visible_workspace();
    press(&mut w, 105, true);
    assert_eq!(view(&w), 0);
    w.assert_focused(first);
    w.present();
    assert_eq!((w.at(0, 0), w.at(199, 99)), (10, 10));
    press(&mut w, 105, false);
    assert_eq!(view(&w), 4);
    w.assert_focused(second);
    press(&mut w, 106, false);
    w.assert_focused(first);
    press(&mut w, 15, false);
    assert_eq!(view(&w), 4);
    press(&mut w, 11, false);
    w.present();
    assert_eq!((w.at(109, 30), w.at(110, 30)), (20, 10));
    assert_eq!(number(&field(&json::parse(&w.f.state.describe_state()).unwrap(), "workspace")), 0.0);
    press(&mut w, 11, true);
    press(&mut w, 106, false);
    assert_eq!(view(&w), 1, "the lowest selected tag anchors relative actions");
    w.assert_focused(second);
    press(&mut w, 2, false);
    w.assert_focused(second);
    w.present();
    assert_eq!((w.at(0, 0), w.at(199, 99)), (20, 10));
    let state = json::parse(&w.f.state.describe_state()).unwrap();
    let windows = field(&state, "windows");
    let windows = windows.as_array().unwrap();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows.iter().filter(|window| number(&field(window, "workspace")) == 0.0).count(), 1);
    assert_eq!(field(&state, "workspaces").as_array().unwrap().len(), 5);
    press(&mut w, 18, false);
    assert_eq!(w.placed(first).kind, Kind::Floating);
    press(&mut w, 18, false);
    assert_eq!(w.placed(first).kind, Kind::Tiled);
    press(&mut w, 32, false);
    assert_eq!(w.placed(first).content.width, 200);
    assert_eq!(w.placed(first).content.height, 50);
    press(&mut w, 23, false);
    assert_eq!(w.placed(first).content.width, 90);
}

#[test]
fn motion_middle_and_wheel_follow_the_pointer_modifier() {
    let mut w = World::new((200, 100), "focus-follows-pointer yes");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.f.move_pointer(150.0, 50.0);
    w.settle();
    w.assert_focused(first);
    w.key(KEY_SUPER, true);
    for (delta, focus) in [(-1, second), (1, first)] {
        w.f.state.input_event(InputId(2), InputEvent::Pointer(PointerFrame { wheel: (delta, 0), ..Default::default() }));
        w.settle();
        w.assert_focused(focus);
    }
    w.button(crate::input::BTN_MIDDLE, true);
    w.button(crate::input::BTN_MIDDLE, false);
    w.settle();
    assert_eq!(w.placed(first).kind, Kind::Floating);
}

#[test]
fn workspaces_hide_their_windows_and_restore_focus_and_arrangement() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.act(Action::MoveToWorkspace(1));
    w.assert_focused(first);
    w.present();
    assert_eq!((w.window(first).configured, w.at(60, 20)), ((188, 88), 10));
    w.act(Action::Workspace(1));
    w.assert_focused(second);
    assert!(!w.window(first).states.contains(&STATE_ACTIVATED));
    w.present();
    assert_eq!(w.at(60, 20), 20);
    w.act(Action::Workspace(5));
    assert_eq!(w.focused_surface(), None);
    w.present();
    assert_eq!(w.at(100, 80), 0);
    let third = w.open(a, 30);
    w.act(Action::Workspace(0));
    w.assert_focused(first);
    assert_eq!(w.f.state.desktop.as_ref().unwrap().layout.workspace_of(w.managed(third)), Some(5));
}

#[test]
fn an_unmapped_window_leaves_the_layout_and_can_be_mapped_again() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.unmap(second);
    w.assert_focused(first);
    w.present();
    assert_eq!(w.at(50, 50), 10);
    w.commit(second);
    w.settle();
    w.assert_focused(second);
    w.present();
    assert_eq!((w.at(50, 50), w.at(150, 50)), (20, 10));
}

#[test]
fn the_desktop_outlives_its_windows_and_programs() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let desktop = w.f.state.desktop.as_mut().unwrap();
    desktop.children.spawn(&["sh", "-c", "exit 3"]).unwrap();
    assert!(desktop.children.spawn(&["/nonexistent/program"]).is_err());
    let window = w.open(app, 10);
    let top = w.window(window).top;
    w.call(app, top, 0, &[]);
    w.settle();
    assert!(w.f.state.toplevels.is_empty());
    w.present();
    assert_eq!(w.at(100, 80), 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    while w.f.state.desktop.as_ref().unwrap().children.running() > 0 {
        assert_eq!(service_session(&mut None, &mut w.f.state), Ok(None));
        assert!(Instant::now() < deadline, "the exited program was never reaped");
        std::thread::sleep(Duration::from_millis(5));
    }
    w.apps[app].peer.socket.shutdown(std::net::Shutdown::Both).unwrap();
    w.f.display.dispatch_clients(&mut w.f.state).unwrap();
    assert_eq!(service_session(&mut None, &mut w.f.state), Ok(None));
}

#[test]
fn ending_the_desktop_ends_programs_that_ignore_being_asked() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let mut children = Children::new(vec![("READY", ready.clone().into())]);
    children.spawn(&["sh", "-c", "trap '' TERM; echo $$ > \"$READY\"; while :; do sleep 1; done"]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&ready).ok().and_then(|text| text.trim().parse::<i32>().ok()) { break pid; }
        assert!(Instant::now() < deadline, "the program did not start");
        std::thread::sleep(Duration::from_millis(5));
    };
    drop(children);
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}

#[test]
fn every_window_change_presents_exactly_what_a_full_composition_would() {
    let mut w = World::new((160, 120), "bar status bottom 14 status");
    let apps = [w.connect(), w.connect()];
    let bar = w.open_as("status", 250);
    let mut bar_shown = true;
    let mut rng = super::damage::Lcg(11);
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut sparse = 0;
    let mut held = None;
    let (mut dragged, mut swiped) = (0, 0);
    let mut pad = touchpad::Pad::attach(&mut w);
    let mut fingers = 0;
    let start = Instant::now();
    w.key(KEY_SUPER, true);
    for step in 0..900 {
        let some = (!open.is_empty()).then(|| open[rng.below(open.len() as u32) as usize]);
        match (rng.below(29), some) {
            (0..=1, _) | (_, None) if open.len() < 6 => {
                let app = apps[rng.below(2) as usize];
                let natural = (10 + rng.below(120) as i32, 10 + rng.below(90) as i32);
                let parent = some.filter(|parent| parent.0 == app && rng.below(2) == 0).map(|parent| w.window(parent).top);
                let window = w.open_with(app, 1 + (step % 200) as u8, natural, |w, at| {
                    if let Some(parent) = parent {
                        w.ask(at, TOPLEVEL_SET_PARENT, &[parent]);
                    }
                });
                open.push(window);
            }
            (2, Some(window)) => {
                w.ask(window, 0, &[]);
                open.retain(|other| *other != window);
            }
            (3, Some(window)) => {
                let on = if rng.below(2) == 0 { TOPLEVEL_SET_FULLSCREEN } else { TOPLEVEL_UNSET_FULLSCREEN };
                w.ask(window, on, if on == TOPLEVEL_SET_FULLSCREEN { &[0] } else { &[] });
            }
            (4, Some(window)) => w.act(Action::FocusWindow(w.managed(window))),
            (5, _) => w.act(Action::Focus(Step::Next)),
            (6, Some(_)) => w.f.state.run_action(&Action::Swap(Swap::Step(Step::Next))).unwrap_or(()),
            (7, _) => w.act(Action::ResizeMaster(rng.below(30) as i32 - 15)),
            (8, _) => w.act(Action::Arrange([Arrangement::Tile, Arrangement::Monocle, Arrangement::Floating][rng.below(3) as usize])),
            (9, _) => w.act(Action::Workspace(rng.below(2) as usize)),
            (10, Some(_)) => w.f.state.run_action(&Action::ToggleFloating).unwrap_or(()),
            (11, Some(_)) => w.f.state.run_action(&Action::MoveToWorkspace(rng.below(2) as usize)).unwrap_or(()),
            (14, _) => {
                let down = held.is_none();
                let button = held.take().unwrap_or([BTN_LEFT, BTN_RIGHT][rng.below(2) as usize]);
                w.button(button, down);
                held = down.then_some(button);
            }
            (12..=13, Some(window)) => {
                let id = w.managed(window);
                let (x, y) = (rng.below(200) as i32 - 30, rng.below(160) as i32 - 30);
                let desktop = w.f.state.desktop.as_mut().unwrap();
                if desktop.layout.placement(id).is_some_and(|placement| placement.kind == Kind::Floating) {
                    desktop.layout.move_float(id, x, y);
                    w.f.state.sync_desktop();
                }
            }
            (16..=26, _) => match fingers {
                0 => {
                    fingers = 3;
                    pad.land(&mut w, fingers);
                }
                _ if rng.below(4) == 0 => pad.lift(&mut w, 0..std::mem::take(&mut fingers)),
                _ => pad.glide(&mut w, fingers, (f64::from(rng.below(9)) - 4.0, 0.0), 4),
            },
            (27, _) => {
                bar_shown = !bar_shown;
                if bar_shown { w.map_as(bar, "status"); } else { w.unmap(bar); }
            }
            _ => w.f.move_pointer(f64::from(rng.below(160)), f64::from(rng.below(120))),
        }
        w.settle();
        w.f.state.settle_swipe(start + Duration::from_millis(16 * step));
        let rects = w.f.state.submit_damage();
        w.f.state.complete_frame(1);
        assert!(w.f.state.framebuffer == w.f.state.compose(), "step {step}: damage-tracked output differs from a full composition");
        dragged += usize::from(w.f.state.dragging());
        swiped += usize::from(w.f.state.swiping());
        sparse += usize::from(rects.iter().map(|r| (r.2 - r.0) * (r.3 - r.1)).sum::<u32>() < 160 * 120);
    }
    assert!(swiped > 50, "the workspaces should move in many steps, got {swiped}");
    assert!(dragged > 25, "the pointer should drag windows in many steps, got {dragged}");
    assert!(sparse > 150, "most steps should present less than the whole output, got {sparse}");
}

#[test]
fn labels_are_bounded() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let window = w.open(app, 10);
    w.ask(window, TOPLEVEL_SET_TITLE, &text(&"é".repeat(400)));
    w.ask(window, TOPLEVEL_SET_APP_ID, &text("editor"));
    let managed = &w.f.state.toplevels.values().next().unwrap().managed;
    assert_eq!((managed.title.as_str(), managed.app_id.as_str()), ("é".repeat(128).as_str(), "editor"));
}

const KEY_Q: u16 = 16;
const KEY_J: u16 = 36;
const KEY_SHIFT: u16 = 42;
const KEY_SUPER: u16 = 125;
const KEYBOARD_ENTER: u16 = 1;
const KEYBOARD_LEAVE: u16 = 2;
const KEYBOARD_KEY: u16 = 3;

impl World {
    fn key(&mut self, code: u16, down: bool) {
        self.f.state.input_event(InputId(1), InputEvent::Key { code, down });
        self.drain();
    }

    /// The keys a client was told are held on entering, and the presses and releases it was sent.
    fn keys_seen(&mut self, app: usize) -> (Vec<Vec<u32>>, Vec<(u32, bool)>) {
        let keyboard = self.apps[app].keyboard;
        let events = self.take_events(app);
        let of = |wanted: u16| events.iter().filter(move |(object, opcode, _)| *object == keyboard && *opcode == wanted).map(|(_, _, args)| args);
        (of(KEYBOARD_ENTER).map(|args| args[3..].to_vec()).collect(), of(KEYBOARD_KEY).map(|args| (args[2], args[3] == 1)).collect())
    }
}

#[test]
fn a_bound_key_and_its_release_reach_no_client_even_when_the_focus_moves() {
    let mut w = World::new((200, 100), "bind super+j focus next\nbind super+shift+q close\n");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.keys_seen(a);
    w.keys_seen(b);
    let (super_, j, q) = (u32::from(KEY_SUPER), u32::from(KEY_J), u32::from(KEY_Q));

    w.key(KEY_SUPER, true);
    w.key(KEY_J, true);
    w.assert_focused(first);
    assert_eq!(w.keys_seen(b), (vec![], vec![(super_, true)]));
    assert_eq!(w.keys_seen(a), (vec![vec![super_]], vec![]), "the new focus is not told about the taken key");
    w.key(KEY_SUPER, false);
    w.key(KEY_J, false);
    assert_eq!(w.keys_seen(a), (vec![], vec![(super_, false)]));
    assert_eq!(w.keys_seen(b), (vec![], vec![]));

    w.key(KEY_J, true);
    w.key(KEY_SUPER, true);
    w.key(KEY_J, false);
    w.key(KEY_SUPER, false);
    assert_eq!(w.keys_seen(a).1, [(j, true), (super_, true), (j, false), (super_, false)], "a key pressed before the modifier belongs to the client");

    w.key(KEY_SUPER, true);
    w.key(KEY_SHIFT, true);
    w.key(KEY_Q, true);
    assert_eq!((w.window(first).closed, w.window(second).closed), (1, 0));
    assert!(w.keys_seen(a).1.iter().all(|(code, _)| *code != q));
    w.f.state.suspend_input();
    assert!(w.f.state.desktop.as_ref().unwrap().taken.keys.is_empty());
    let released: Vec<_> = w.keys_seen(a).1;
    assert!(released.iter().all(|(code, down)| *code != q && !down) && released.len() == 2, "{released:?}");
    w.key(KEY_Q, true);
    assert_eq!(w.keys_seen(a).1, [(q, true)]);
}

const VOLUME_UP: u16 = 115;
const MUTE: u16 = 113;

/// A held volume key whose binding moves the master area by a percent each time, and what it is at.
struct Held {
    w: World,
    since: Instant,
}

impl Held {
    fn new(config: &str) -> Self {
        let mut w = World::new((200, 100), &format!("bind volumeup resize-master 1\nbind mute resize-master 1\n{config}"));
        w.key(VOLUME_UP, true);
        Held { w, since: Instant::now() }
    }

    fn percent(&self) -> i32 {
        self.w.f.state.desktop.as_ref().unwrap().layout.workspace(0).master_percent
    }

    /// How often the binding has run after so many milliseconds, looked at every ten.
    fn runs(&mut self, before: u64, after: u64) -> i32 {
        let was = self.percent();
        for elapsed in (before..after).step_by(10) {
            self.w.f.state.service_repeat(self.since + Duration::from_millis(elapsed));
        }
        self.percent() - was
    }

    fn assert_stopped(&mut self) {
        assert!(self.w.f.state.repeat_wake(self.since).is_none());
        assert_eq!(self.runs(700, 5000), 0);
    }
}

#[test]
fn a_held_volume_key_repeats_like_keys_in_programs_until_it_is_released() {
    let mut held = Held::new("");
    let first = held.percent();
    let wake = held.w.f.state.wake_within(held.since).unwrap();
    assert!(wake <= Duration::from_millis(600) && wake > Duration::from_millis(500), "{wake:?}");
    assert_eq!(held.runs(0, 600), 0);
    assert_eq!(held.runs(600, 1600), 25);
    assert_eq!(held.percent(), first + 25);
    held.w.f.state.service_repeat(held.since + Duration::from_secs(9));
    assert_eq!(held.percent(), first + 26, "what was missed is not made up for");
    held.w.key(VOLUME_UP, false);
    held.since += Duration::from_secs(10);
    held.assert_stopped();
    assert_eq!(held.percent(), first + 26);
}

#[test]
fn all_volume_and_brightness_keys_repeat() {
    for name in ["volumeup", "volumedown", "brightnessup", "brightnessdown"] {
        let mut held = Held::new("bind volumedown resize-master 1\nbind brightnessup resize-master 1\nbind brightnessdown resize-master 1\n");
        held.w.key(VOLUME_UP, false);
        held.w.key(crate::keys::code(name).unwrap(), true);
        held.since = Instant::now();
        assert_eq!(held.runs(600, 700), 3, "{name}");
    }
}

#[test]
fn other_bound_keys_run_once_however_long_they_are_held() {
    for config in ["", "bind super+j resize-master 1\n"] {
        let mut held = Held::new(config);
        held.w.key(VOLUME_UP, false);
        let before = held.percent();
        for code in if config.is_empty() { vec![MUTE] } else { vec![KEY_SUPER, KEY_J] } { held.w.key(code, true); }
        assert_eq!(held.percent(), before + 1);
        held.assert_stopped();
    }
}

#[test]
fn a_held_volume_key_stops_when_another_key_is_pressed() {
    for code in [KEY_J, MUTE, KEY_SHIFT] {
        let mut held = Held::new("");
        assert_eq!(held.runs(600, 700), 3);
        held.w.key(code, true);
        held.assert_stopped();
        held.w.key(code, false);
        held.assert_stopped();
    }
    // The other of the two takes over.
    let mut held = Held::new("bind volumedown resize-master -1\n");
    assert_eq!(held.runs(600, 700), 3);
    held.w.key(VOLUME_UP - 1, true);
    held.since = Instant::now();
    held.w.key(VOLUME_UP, false);
    assert_eq!(held.runs(600, 700), -3);
}

#[test]
fn a_held_volume_key_stops_when_its_modifier_is_released() {
    let mut held = Held::new("bind super+volumeup resize-master 2\n");
    held.w.key(VOLUME_UP, false);
    held.w.key(KEY_SUPER, true);
    held.w.key(VOLUME_UP, true);
    held.since = Instant::now();
    assert_eq!(held.runs(600, 700), 6);
    held.w.key(KEY_SUPER, false);
    assert_eq!(held.runs(700, 5000), 0, "neither the binding with it nor the one without");
    held.assert_stopped();
}

#[test]
fn a_held_volume_key_stops_when_the_session_locks_or_the_terminal_is_switched() {
    let lock = "unlock-check /bin/true\n";
    let stops: [fn(&mut World); 3] = [
        |w| w.f.state.lock().unwrap(),
        |w| w.f.state.suspend_input(),
        |w| w.f.state.input_lost(InputId(1)),
    ];
    for stop in stops {
        let mut held = Held::new(lock);
        assert_eq!(held.runs(600, 700), 3);
        stop(&mut held.w);
        held.assert_stopped();
    }
    let mut held = Held::new(lock);
    held.w.f.state.lock().unwrap();
    held.w.key(VOLUME_UP, true);
    held.since = Instant::now();
    held.assert_stopped();
}

#[test]
fn a_repeated_program_ends_before_it_starts_again_and_one_that_cannot_start_does_not_repeat() {
    let mut w = World::new((200, 100), "bind volumeup spawn /bin/sleep 1000\nbind volumedown spawn /does/not/exist\n");
    let running = |w: &World| w.f.state.desktop.as_ref().unwrap().children.running();
    w.key(VOLUME_UP, true);
    let since = Instant::now();
    for elapsed in (600..2000).step_by(10) { w.f.state.service_repeat(since + Duration::from_millis(elapsed)); }
    assert_eq!(running(&w), 1);
    let program = w.f.state.desktop.as_ref().unwrap().children.newest().unwrap();
    rustix::process::kill_process(rustix::process::Pid::from_raw(program as i32).unwrap(), rustix::process::Signal::KILL).unwrap();
    while running(&w) > 0 { w.f.state.desktop.as_mut().unwrap().children.reap(); }
    w.f.state.service_repeat(since + Duration::from_secs(3));
    assert_eq!(running(&w), 1);

    w.key(VOLUME_UP - 1, true);
    assert!(w.f.state.repeat_wake(since).is_none());
}

#[test]
fn bindings_work_without_any_window_and_the_exit_binding_ends_the_session() {
    let mut w = World::new((200, 100), "bind super+j workspace 3\nbind super+shift+q exit\n");
    w.key(KEY_SUPER, true);
    w.key(KEY_J, true);
    assert_eq!(w.f.state.desktop.as_ref().unwrap().layout.visible_workspace(), 2);
    assert_eq!(service_session(&mut None, &mut w.f.state), Ok(None));
    w.key(KEY_SHIFT, true);
    w.key(KEY_Q, true);
    assert_eq!(service_session(&mut None, &mut w.f.state), Ok(Some("exit requested")));
}

const TOPLEVEL_MOVE: u16 = 5;
const TOPLEVEL_RESIZE: u16 = 6;
const STATE_RESIZING: u32 = 3;
const POINTER_FRAME: u16 = 5;

impl World {
    fn button(&mut self, button: u16, down: bool) {
        self.f.state.input_event(InputId(2), InputEvent::Pointer(PointerFrame { buttons: vec![(button, down)], ..Default::default() }));
        self.drain();
    }

    fn pointer_events(&mut self, app: usize) -> Vec<u16> {
        let pointer = self.apps[app].pointer;
        self.take_events(app).into_iter().filter(|(object, opcode, _)| *object == pointer && *opcode != POINTER_FRAME).map(|(_, opcode, _)| opcode).collect()
    }

    fn placed(&self, at: (usize, usize)) -> Placement {
        self.f.state.desktop.as_ref().unwrap().layout.placement(self.managed(at)).unwrap()
    }
}

#[test]
fn dragging_with_the_modifier_floats_and_moves_a_window_without_telling_its_client() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    w.f.move_pointer(150.0, 50.0);
    w.pointer_events(a);
    w.present();
    w.key(KEY_SUPER, true);
    w.button(BTN_LEFT, true);
    w.settle();
    w.assert_focused(first);
    assert_eq!(w.pointer_events(a), [POINTER_LEAVE], "the press is the desktop's");
    let start = w.placed(first);
    assert_eq!((start.kind, start.content.x, start.content.y), (Kind::Floating, 104, 6));
    for x in [130.0, 110.0, 90.0] {
        w.f.move_pointer(x, 60.0);
        w.settle();
        let rects = w.present();
        assert!(!rects.is_empty(), "the moved window damages the output");
    }
    assert_eq!((w.placed(first).content.x, w.placed(first).content.y), (44, 16));
    assert_eq!((w.at(50, 50), w.at(20, 50)), (10, 20), "the moved window is drawn over the other");
    assert_eq!(w.window(second).configured, (188, 88), "the remaining tile takes the space");
    w.key(KEY_SUPER, false);
    w.button(BTN_LEFT, false);
    assert_eq!(w.pointer_events(a), [POINTER_ENTER], "releasing the modifier first does not leak the button's release");
    w.button(BTN_LEFT, true);
    w.button(BTN_LEFT, false);
    assert_eq!(w.pointer_events(a), [POINTER_BUTTON, POINTER_BUTTON]);
}

#[test]
fn a_window_opened_after_a_full_one_was_floated_can_be_seen() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let first = w.open(app, 10);
    w.act(Action::ToggleFloating);
    w.present();
    assert_eq!(w.window(first).configured, (150, 75), "its client is told to draw smaller");
    let second = w.open(app, 20);
    w.present();
    w.assert_focused(second);
    assert_eq!((w.at(15, 50), w.at(190, 50), w.at(60, 92), w.at(60, 50)), (20, 20, 20, 10));
}

#[test]
fn dragging_a_full_window_shrinks_it_under_the_pointer() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let window = w.open(app, 10);
    let full = w.placed(window).content;
    w.f.move_pointer(180.0, 20.0);
    w.key(KEY_SUPER, true);
    w.button(BTN_LEFT, true);
    w.settle();
    w.f.move_pointer(170.0, 25.0);
    w.settle();
    w.present();
    let held = w.placed(window).content;
    assert_eq!((held.width, held.height), (150, 75));
    assert!(held.x < 170 && 170 < held.x + held.width && held.y < 25 && 25 < held.y + held.height, "{held:?}");
    assert_eq!((w.at(held.x + 5, held.y + 5), w.at(5, 90)), (10, 0));
    w.button(BTN_LEFT, false);
    w.act(Action::ToggleFloating);
    w.f.move_pointer(180.0, 90.0);
    w.button(BTN_RIGHT, true);
    w.settle();
    assert_eq!(w.placed(window).content, full, "a resize starts from the size there is");
    w.f.move_pointer(150.0, 80.0);
    w.settle();
    assert_eq!(w.placed(window).content, Rect { width: full.width - 30, height: full.height - 10, ..full });
}

#[test]
fn dragging_a_corner_resizes_within_the_limits_and_holds_the_opposite_corner() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let window = w.open_with(app, 10, (80, 40), |w, at| {
        w.ask(at, TOPLEVEL_SET_MIN_SIZE, &[20, 20]);
    });
    w.act(Action::ToggleFloating);
    w.ask(window, TOPLEVEL_SET_MIN_SIZE, &[50, 30]);
    w.commit(window);
    let id = w.managed(window);
    let layout = &mut w.f.state.desktop.as_mut().unwrap().layout;
    layout.float_at(id, Rect { x: 60, y: 30, width: 80, height: 40 });
    w.f.state.sync_desktop();
    w.settle();
    w.f.move_pointer(65.0, 35.0);
    w.key(KEY_SUPER, true);
    w.button(BTN_RIGHT, true);
    w.settle();
    assert!(w.window(window).states.contains(&STATE_RESIZING));
    w.f.move_pointer(55.0, 30.0);
    w.settle();
    w.present();
    assert_eq!(w.placed(window).content, Rect { x: 50, y: 25, width: 90, height: 45 });
    assert_eq!(w.window(window).configured, (90, 45));
    w.f.move_pointer(180.0, 90.0);
    w.drain();
    let shown = w.f.state.desktop_origin(&w.f.state.active_surface().unwrap()).unwrap();
    assert_eq!(shown, (50, 25), "until the client answers, its old frame keeps the held corner");
    w.settle();
    w.present();
    assert_eq!(w.placed(window).content, Rect { x: 90, y: 40, width: 50, height: 30 });
    w.button(BTN_RIGHT, false);
    w.settle();
    assert_eq!((w.window(window).configured, w.window(window).states.clone()), ((50, 30), vec![STATE_ACTIVATED]));
}

#[test]
fn a_client_may_drag_its_floating_window_only_while_it_holds_the_button() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    w.open(app, 10);
    w.act(Action::Arrange(Arrangement::Floating));
    let window = w.open_with(app, 20, (60, 40), |_, _| {});
    let seat = w.apps[app].seat;
    let serial = w.f.state.serial;
    w.ask(window, TOPLEVEL_MOVE, &[seat, serial]);
    assert!(!w.f.state.dragging(), "no button is held");
    let content = w.placed(window).content;
    w.f.move_pointer(f64::from(content.x + 30), f64::from(content.y + 20));
    w.button(BTN_LEFT, true);
    let serial = w.f.state.serial;
    w.pointer_events(app);
    w.ask(window, TOPLEVEL_MOVE, &[seat, serial]);
    assert!(w.f.state.dragging());
    w.f.move_pointer(f64::from(content.x + 45), f64::from(content.y + 25));
    w.settle();
    w.present();
    assert_eq!(w.placed(window).content, Rect { x: content.x + 15, y: content.y + 5, ..content });
    w.button(BTN_LEFT, false);
    assert!(!w.f.state.dragging());
    assert_eq!(w.pointer_events(app), [POINTER_LEAVE, POINTER_ENTER]);

    w.button(BTN_LEFT, true);
    let serial = w.f.state.serial;
    w.ask(window, TOPLEVEL_RESIZE, &[seat, serial, 10]);
    w.f.move_pointer(f64::from(content.x + 55), f64::from(content.y + 35));
    w.settle();
    assert_eq!(w.window(window).configured, (70, 50));
    w.ask(window, 0, &[]);
    assert!(!w.f.state.dragging(), "a drag ends with its window");
    w.pointer_events(app);
    w.button(BTN_LEFT, false);
    assert!(!w.pointer_events(app).contains(&POINTER_BUTTON));
}

#[test]
fn an_unknown_resize_edge_is_a_protocol_error() {
    let mut w = World::new((200, 100), "");
    let app = w.connect();
    let window = w.open(app, 10);
    let seat = w.apps[app].seat;
    let events = w.ask(window, TOPLEVEL_RESIZE, &[seat, 1, 3]);
    assert_eq!(display_errors(&events), [(w.window(window).top, 0)]);
}

#[test]
fn clicking_a_window_focuses_it_and_still_reaches_its_client() {
    let mut w = World::new((200, 100), "");
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    w.open(b, 20);
    w.f.move_pointer(150.0, 50.0);
    w.pointer_events(a);
    w.button(BTN_LEFT, true);
    w.button(BTN_LEFT, false);
    w.assert_focused(first);
    assert_eq!(w.pointer_events(a), [POINTER_BUTTON, POINTER_BUTTON]);
}

struct Caller {
    stream: UnixStream,
    received: Vec<u8>,
}

impl World {
    fn listen(&mut self, dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("control.sock");
        self.f.state.desktop.as_mut().unwrap().control = Some(Control::bind(&path).unwrap());
        path
    }

    fn turn(&mut self) {
        assert_ne!(service_session(&mut None, &mut self.f.state), Ok(Some("primary client exited")));
        self.f.state.publish_state();
        self.settle();
    }

    fn call_in(&mut self, path: &std::path::Path) -> Caller {
        let stream = UnixStream::connect(path).unwrap();
        stream.set_nonblocking(true).unwrap();
        Caller { stream, received: Vec::new() }
    }

    /// Runs the session until the caller has a line, or returns None once the connection is closed.
    fn hear(&mut self, caller: &mut Caller) -> Option<Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(end) = caller.received.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = caller.received.drain(..=end).collect();
                return Some(json::parse(std::str::from_utf8(&line).unwrap()).unwrap());
            }
            self.turn();
            let mut chunk = [0; 65536];
            match caller.stream.read(&mut chunk) {
                Ok(0) => return None,
                Ok(count) => caller.received.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => return None,
                Err(error) => panic!("{error}"),
            }
            assert!(Instant::now() < deadline, "no answer");
        }
    }

    fn request(&mut self, caller: &mut Caller, line: &str) -> Value {
        caller.stream.write_all(format!("{line}\n").as_bytes()).unwrap();
        self.hear(caller).expect("an answer")
    }

    fn run(&mut self, caller: &mut Caller, words: &[&str]) {
        let words: Vec<String> = words.iter().map(|word| json::quote(word)).collect();
        let answer = self.request(caller, &format!("{{\"request\":\"run\",\"action\":[{}]}}", words.join(",")));
        assert_eq!(answer.get("ok"), Some(&Value::Bool(true)), "{answer:?}");
        self.settle();
    }

    fn state(&mut self, caller: &mut Caller) -> Value {
        self.request(caller, "{\"request\":\"state\"}").get("state").unwrap().clone()
    }
}

fn field(value: &Value, path: &str) -> Value {
    path.split('.').fold(value.clone(), |value, name| match name.parse::<usize>() {
        Ok(index) => value.as_array().unwrap()[index].clone(),
        Err(_) => value.get(name).unwrap_or_else(|| panic!("no {name} in {value:?}")).clone(),
    })
}

fn window_named(state: &Value, title: &str) -> Value {
    field(state, "windows").as_array().unwrap().iter().find(|window| field(window, "title").as_str() == Some(title)).unwrap().clone()
}

fn geometry(window: &Value) -> [f64; 4] {
    ["x", "y", "width", "height"].map(|name| number(&field(window, name)))
}

fn number(value: &Value) -> f64 {
    let Value::Number(number) = value else { panic!("{value:?} is not a number") };
    *number
}

#[test]
fn two_clients_are_driven_through_a_session_over_the_control_socket() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "");
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    let (a, b) = (w.connect(), w.connect());
    let named = |title: &'static str| move |w: &mut World, at: (usize, usize)| {
        w.ask(at, TOPLEVEL_SET_TITLE, &text(title));
        w.ask(at, TOPLEVEL_SET_APP_ID, &text("test"));
    };
    let first = w.open_with(a, 10, (60, 40), named("say \"one\""));
    let second = w.open_with(b, 20, (60, 40), named("two"));

    let state = w.state(&mut caller);
    assert_eq!((geometry(&window_named(&state, "two")), geometry(&window_named(&state, "say \"one\""))), ([6.0, 6.0, 90.0, 88.0], [104.0, 6.0, 90.0, 88.0]));
    assert_eq!(field(&window_named(&state, "two"), "app_id").as_str(), Some("test"));
    assert_eq!(field(&state, "focused"), field(&window_named(&state, "two"), "id"));
    assert_eq!(field(&state, "workspaces.0.layout").as_str(), Some("tile"));
    assert_eq!(field(&state, "workspaces.0.windows").as_array().unwrap().len(), 2);
    assert_eq!(number(&field(&state, "output.width")), 200.0);
    w.present();

    let id = number(&field(&window_named(&state, "say \"one\""), "id")).to_string();
    w.run(&mut caller, &["focus", "window", &id]);
    w.assert_focused(first);
    w.present();
    w.run(&mut caller, &["toggle-fullscreen"]);
    w.present();
    assert_eq!((w.at(0, 0), w.at(199, 99)), (10, 10));
    assert_eq!(field(&window_named(&w.state(&mut caller), "say \"one\""), "fullscreen"), Value::Bool(true));
    w.run(&mut caller, &["toggle-fullscreen"]);
    w.run(&mut caller, &["toggle-floating"]);
    w.present();
    assert_eq!(field(&window_named(&w.state(&mut caller), "say \"one\""), "floating"), Value::Bool(true));
    let before = geometry(&window_named(&w.state(&mut caller), "say \"one\""));
    w.f.move_pointer(150.0, 50.0);
    w.key(KEY_SUPER, true);
    w.button(BTN_LEFT, true);
    w.f.move_pointer(130.0, 40.0);
    w.button(BTN_LEFT, false);
    w.key(KEY_SUPER, false);
    w.settle();
    w.present();
    let after = geometry(&window_named(&w.state(&mut caller), "say \"one\""));
    assert_eq!(after, [before[0] - 20.0, before[1] - 10.0, before[2], before[3]]);

    w.run(&mut caller, &["move-to-workspace", "4"]);
    w.present();
    w.assert_focused(second);
    w.run(&mut caller, &["workspace", "4"]);
    w.present();
    w.assert_focused(first);
    let state = w.state(&mut caller);
    assert_eq!((number(&field(&state, "workspace")), number(&field(&window_named(&state, "two"), "workspace"))), (4.0, 1.0));
    assert_eq!(field(&window_named(&state, "two"), "visible"), Value::Bool(false));

    w.run(&mut caller, &["close"]);
    assert_eq!((w.window(first).closed, w.window(second).closed), (1, 0));
    w.ask(first, 0, &[]);
    w.settle();
    w.present();
    let state = w.state(&mut caller);
    assert_eq!((field(&state, "windows").as_array().unwrap().len(), field(&state, "focused")), (1, Value::Null));
    w.run(&mut caller, &["exit"]);
    assert_eq!(service_session(&mut None, &mut w.f.state), Ok(Some("exit requested")));
}

#[test]
fn a_screenshot_holds_what_was_presented_and_belongs_to_the_user() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "");
    let shoot = |w: &World, shot: Shot| {
        let path = w.f.state.screenshot_into(dir.path(), shot).unwrap().join().unwrap().expect("the picture is written");
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let picture = crate::png::tests::decode(&std::fs::read(&path).unwrap());
        std::fs::remove_file(path).unwrap();
        picture
    };
    let colors = |pixels: &[u8]| -> Vec<u8> { pixels.chunks_exact(4).flat_map(|pixel| [pixel[2], pixel[1], pixel[0]]).collect() };
    assert!(w.f.state.screenshot_into(dir.path(), Shot::Output).is_err(), "nothing was presented");
    let (a, b) = (w.connect(), w.connect());
    w.open(a, 10);
    let second = w.open(b, 20);
    w.present();
    let (width, height, pixels) = shoot(&w, Shot::Output);
    assert!((width, height) == (200, 100) && pixels == colors(&w.f.state.framebuffer));
    assert!(shoot(&w, Shot::Window) == (90, 88, vec![20; 90 * 88 * 3]));

    w.paint(second, (90, 88));
    let shown = colors(&w.f.state.framebuffer);
    w.apps[b].windows[second.1].fill = 30;
    w.paint(second, (90, 88));
    assert!(shoot(&w, Shot::Output).2 == shown, "a committed frame is not in the picture before it is presented");
    w.act(Action::ToggleFloating);
    w.act(Action::Workspace(3));
    w.present();
    assert!(w.f.state.screenshot_into(dir.path(), Shot::Window).is_err(), "no window is focused");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "failures leave nothing behind");
    assert!(w.f.state.screenshot_into(&dir.path().join("missing"), Shot::Output).is_err());

    let (finish, finished) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || finished.recv().ok().and(None));
    w.f.state.desktop.as_mut().unwrap().screenshot.0 = Some(writer);
    let refused = w.f.state.screenshot(Shot::Output).unwrap_err();
    finish.send(()).unwrap();
    assert!(refused.contains("still being written"), "{refused}");
}

#[test]
fn bad_requests_are_answered_and_harm_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "");
    let path = w.listen(dir.path());
    let app = w.connect();
    w.open(app, 10);
    let mut caller = w.call_in(&path);
    for line in [
        "", "nonsense", "[]", "{}", "{\"request\":1}", "{\"request\":\"dance\"}", "{\"request\":\"run\"}", "{\"request\":\"run\",\"action\":[]}",
        "{\"request\":\"run\",\"action\":[1]}", "{\"request\":\"run\",\"action\":[\"workspace\",\"10\"]}", "{\"request\":\"run\",\"action\":[\"spawn\",\"a\\u0000b\"]}",
        "{\"request\":\"run\",\"action\":[\"spawn\",\"/nonexistent/program\"]}", "{\"request\":\"run\",\"action\":[\"focus\",\"window\",\"99\"]}",
    ] {
        let answer = w.request(&mut caller, line);
        assert_eq!(answer.get("ok"), Some(&Value::Bool(false)), "{line}");
        assert!(field(&answer, "error").as_str().is_some_and(|error| !error.is_empty()), "{line}");
    }
    caller.stream.write_all(b"\xff\xfe\n").unwrap();
    assert_eq!(field(&w.hear(&mut caller).unwrap(), "ok"), Value::Bool(false));

    let padding = " ".repeat(MAX_REQUEST_BYTES - "{\"request\":\"state\"}".len());
    let answer = w.request(&mut caller, &format!("{{\"request\":\"state\"}}{padding}"));
    assert_eq!(field(&answer, "ok"), Value::Bool(true), "the longest request is answered");
    caller.stream.write_all(&vec![b'x'; MAX_REQUEST_BYTES + 1]).unwrap();
    assert_eq!(field(&w.hear(&mut caller).unwrap(), "error").as_str(), Some("request too long"));
    assert_eq!(w.hear(&mut caller), None, "an endless request ends the connection");

    let mut rng = super::damage::Lcg(5);
    for _ in 0..200 {
        let mut noisy = w.call_in(&path);
        let alphabet = b"{}[]\",:\\u019ntrequest\xff\n\0 ";
        let bytes: Vec<u8> = (0..rng.below(400)).map(|_| alphabet[rng.below(alphabet.len() as u32) as usize]).collect();
        noisy.stream.write_all(&bytes).unwrap();
        w.turn();
    }
    let mut split = w.call_in(&path);
    for byte in b"{\"request\":\"state\"}\n" {
        split.stream.write_all(&[*byte]).unwrap();
        w.turn();
    }
    assert_eq!(field(&w.hear(&mut split).unwrap(), "ok"), Value::Bool(true));
    w.present();
}

#[test]
fn subscribers_hear_every_change_and_a_slow_one_skips_to_the_latest() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "");
    let path = w.listen(dir.path());
    let (mut listener, mut stalled, mut caller) = (w.call_in(&path), w.call_in(&path), w.call_in(&path));
    for subscriber in [&mut listener, &mut stalled] {
        let answer = w.request(subscriber, "{\"request\":\"subscribe\"}");
        assert_eq!(number(&field(&answer, "state.workspace")), 1.0);
    }
    let app = w.connect();
    let window = w.open(app, 10);
    let event = w.hear(&mut listener).unwrap();
    assert_eq!((field(&event, "event").as_str(), field(&event, "state.windows").as_array().unwrap().len()), (Some("state"), 1));
    w.ask(window, TOPLEVEL_SET_TITLE, &text("renamed"));
    loop {
        let event = w.hear(&mut listener).unwrap();
        if field(&event, "state.windows.0.title").as_str() == Some("renamed") { break; }
    }

    for step in 0..3000 {
        w.f.state.run_action(&Action::Workspace(step % 9)).unwrap();
        w.f.state.service_control();
        w.f.state.publish_state();
    }
    w.run(&mut caller, &["workspace", "7"]);
    let mut events = 0;
    loop {
        events += 1;
        if number(&field(&w.hear(&mut stalled).unwrap(), "state.workspace")) == 7.0 && stalled.received.is_empty() { break; }
    }
    assert!(events < 3000, "a stalled subscriber got {events} events");
    w.turn();
    let more = stalled.stream.read(&mut [0; 1]);
    assert!(more.is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock), "an unchanged state is not repeated");
}

#[test]
fn control_clients_are_counted_and_the_socket_belongs_to_the_user() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "");
    let path = w.listen(dir.path());
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    let mut callers: Vec<Caller> = (0..MAX_CLIENTS).map(|_| w.call_in(&path)).collect();
    w.turn();
    let mut refused = w.call_in(&path);
    assert_eq!(field(&w.hear(&mut refused).unwrap(), "error").as_str(), Some("too many control clients"));
    assert_eq!(w.hear(&mut refused), None);
    // A program that another test is starting may still hold a copy of the socket, so closing it is not enough.
    callers.pop().unwrap().stream.shutdown(std::net::Shutdown::Both).unwrap();
    w.turn();
    let mut replacement = w.call_in(&path);
    w.state(&mut replacement);

    let mut hasty = callers.pop().unwrap();
    hasty.stream.write_all(b"{\"request\":\"state\"}\n{\"request\":\"state\"}\n").unwrap();
    hasty.stream.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(w.hear(&mut hasty).is_some() && w.hear(&mut hasty).is_some(), "requests sent before closing are answered");
    assert_eq!(w.hear(&mut hasty), None);

    assert_eq!(w.f.state.wake_within(Instant::now()), None);
    w.f.state.desktop.as_mut().unwrap().control.as_mut().unwrap().resting = true;
    assert!(w.f.state.wake_within(Instant::now()).is_some_and(|left| left <= Duration::from_millis(500)), "a failed accept is tried again");
    w.f.state.desktop.as_mut().unwrap().control = None;
    assert!(!path.exists());
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    w.listen(dir.path());
    let mut caller = w.call_in(&path);
    w.state(&mut caller);
    let file = dir.path().join("file");
    std::fs::write(&file, "mine").unwrap();
    assert!(Control::bind(&file).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
}

impl World {
    /// Gives the window's surface new xdg objects after the old ones, as toolkits do that hide a window and show it again.
    fn recreate(&mut self, at: (usize, usize), whole: bool) -> Events {
        let (surface, base) = (self.window(at).surface, self.apps[at.0].base);
        let (old_xdg, old_top) = (self.window(at).xdg, self.window(at).top);
        let mut events = self.call(at.0, old_top, 0, &[]);
        if whole { events.extend(self.call(at.0, old_xdg, 0, &[])); }
        self.call(at.0, surface, SURFACE_ATTACH, &[0, 0, 0]);
        events.extend(self.commit(at));
        let xdg = if whole { self.id(at.0) } else { old_xdg };
        let top = self.id(at.0);
        let window = &mut self.apps[at.0].windows[at.1];
        (window.xdg, window.top) = (xdg, top);
        window.unanswered.clear();
        if whole { events.extend(self.call(at.0, base, 2, &[xdg, surface])); }
        events.extend(self.call(at.0, xdg, 1, &[top]));
        events
    }
}

#[test]
fn a_hidden_window_shows_again_on_the_same_surface() {
    for whole in [true, false] {
        let mut w = World::new((100, 60), "");
        let app = w.connect();
        let (first, second) = (w.open(app, 10), w.open(app, 20));
        w.assert_focused(second);
        let id = w.managed(second);
        // Its shadow, which a new role must not inherit.
        let xdg = w.window(second).xdg;
        w.call(app, xdg, XDG_SET_WINDOW_GEOMETRY, &[1, 1, 5, 5]);
        w.commit(second);
        w.settle();
        let events = w.recreate(second, whole);
        assert_eq!(display_errors(&events), []);
        w.settle();
        w.assert_focused(first);
        w.present();
        w.commit(second);
        w.settle();
        w.assert_focused(second);
        assert_ne!(w.managed(second), id, "it is a new window");
        w.present();
        assert_eq!(w.at(20, 20), 20);
        let surface = w.window(second).surface;
        let xdg = w.f.state.xdg_surfaces.values().find(|xdg| xdg.surface.protocol_id() == surface).unwrap();
        assert_eq!(xdg.geometry, None);
    }
}

/// What clients may do and what used to end their connection.
mod tolerated {
    use super::*;

    #[test]
    fn a_configure_that_crossed_the_unmapping_may_still_be_acked() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let (_, second) = (w.open(app, 10), w.open(app, 20));
        // The window is resized, and hides before its client has read that.
        w.f.state.run_action(&Action::ToggleFullscreen).unwrap();
        w.drain();
        let (xdg, serial) = (w.window(second).xdg, *w.window(second).unanswered.last().expect("a configure is under way"));
        let surface = w.window(second).surface;
        w.call(app, surface, SURFACE_ATTACH, &[0, 0, 0]);
        w.commit(second);
        assert_eq!(display_errors(&w.call(app, xdg, 4, &[serial])), []);
        // It counts for nothing: the window has to be configured anew before it may show a picture.
        let top = w.f.state.toplevels.values().find(|top| top.surface.protocol_id() == surface).unwrap();
        assert!(!top.configures.acked());
        w.apps[app].windows[second.1].unanswered.clear();
        // The client commits anew, and reads another one from before only now.
        w.commit(second);
        assert_eq!(display_errors(&w.call(app, xdg, 4, &[serial])), []);
        assert_eq!(display_errors(&w.paint(second, (60, 40))), []);
        w.settle();
        w.assert_focused(second);
        // One that never was is refused as before.
        assert_ne!(display_errors(&w.call(app, xdg, 4, &[0x7fff_ffff])), []);
    }

    impl World {
        /// A pool of its own for one picture, as many toolkits have for each buffer.
        fn pool(&mut self, app: usize, shm: u32, size: u32) -> u32 {
            let pool = self.id(app);
            let file = tempfile::tempfile().unwrap();
            file.set_len(u64::from(size)).unwrap();
            let words = [shm, 16 << 16, pool, size];
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
            super::super::relay::send_with(&self.apps[app].peer.socket, &bytes, &[file.into()]);
            self.f.display.dispatch_clients(&mut self.f.state).unwrap();
            pool
        }

        fn buffer(&mut self, app: usize, pool: u32, offset: u32) -> u32 {
            let buffer = self.id(app);
            self.call(app, pool, 0, &[buffer, offset, 2, 1, 8, 1]);
            buffer
        }

        /// Fails if the app was disconnected.
        pub(super) fn alive(&mut self, app: usize) {
            let callback = self.id(app);
            let events = self.call(app, 1, 0, &[callback]);
            assert_eq!(display_errors(&events), []);
            assert!(events.iter().any(|(object, _, _)| *object == callback), "{events:?}");
        }
    }

    #[test]
    fn each_of_many_windows_may_have_its_own_pools() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let shm = w.bind(app, "wl_shm", 1);
        for _ in 0..16 {
            for _ in 0..3 {
                let pool = w.pool(app, shm, 8);
                w.buffer(app, pool, 0);
                w.alive(app);
            }
        }
    }

    #[test]
    fn the_files_that_a_client_makes_us_hold_are_limited() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let shm = w.bind(app, "wl_shm", 1);
        let mut buffers = Vec::new();
        for _ in 0..80 {
            let pool = w.pool(app, shm, 8);
            // The buffer still needs the file once its pool is gone, and all of a pool need only one.
            buffers = vec![w.buffer(app, pool, 0), w.buffer(app, pool, 0)];
            w.call(app, pool, 1, &[]);
        }
        w.alive(app);
        w.call(app, buffers[0], 0, &[]);
        w.call(app, buffers[1], 0, &[]);
        w.pool(app, shm, 8);
        w.alive(app);
        w.pool(app, shm, 8);
        assert_eq!(display_errors(&w.take_events(app)).len(), 1);
    }

    #[test]
    fn the_pictures_of_animated_cursors_may_all_stay() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let shm = w.bind(app, "wl_shm", 1);
        let pool = w.pool(app, shm, 8 * 200);
        for index in 0..200 { w.buffer(app, pool, index * 8); }
        w.alive(app);
    }

    #[test]
    fn a_pool_may_be_resized_to_the_size_it_has() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let shm = w.bind(app, "wl_shm", 1);
        let pool = w.pool(app, shm, 8);
        w.call(app, pool, 2, &[8]);
        w.alive(app);
        assert_ne!(display_errors(&w.call(app, pool, 2, &[4])), []);
    }

    #[test]
    fn a_selection_may_come_in_many_types() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let manager = w.bind(app, "wl_data_device_manager", 3);
        let source = w.id(app);
        w.call(app, manager, 0, &[source]);
        for index in 0..60 { w.call(app, source, 0, &text(&format!("application/x-{index}"))); }
        w.call(app, source, 0, &text("text/plain"));
        w.alive(app);
        let offered = w.f.state.selection.sources.values().next().unwrap();
        assert!(offered.mime_types.iter().any(|mime| mime == "text/plain"));
        let long = "x".repeat(4000);
        for _ in 0..20 { w.call(app, source, 0, &text(&long)); }
        w.alive(app);
        let offered = w.f.state.selection.sources.values().next().unwrap();
        assert_eq!(offered.mime_types.iter().filter(|mime| **mime == long).count(), 16);
    }

    #[test]
    fn a_window_may_have_the_shape_of_a_large_circle() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let region = w.id(app);
        w.call(app, w.apps[app].compositor, 1, &[region]);
        for row in 0..400_i32 {
            let half = f64::from(200 * 200 - (row - 200).pow(2)).sqrt() as i32;
            w.call(app, region, 1, &[(200 - half) as u32, row as u32, 2 * half as u32, 1]);
        }
        w.alive(app);
        let region = w.f.state.regions.values().next().unwrap();
        assert!(region.contains(200.0, 1.0) && region.contains(200.0, 399.0) && !region.contains(20.0, 20.0));
    }

    #[test]
    fn a_child_whose_parent_is_gone_may_still_be_restacked() {
        let mut w = World::new((200, 100), "");
        let app = w.connect();
        let compositor = w.apps[app].compositor;
        let subcompositor = w.bind(app, "wl_subcompositor", 1);
        let (parent, child, sibling, role, other) = (w.id(app), w.id(app), w.id(app), w.id(app), w.id(app));
        for surface in [parent, child, sibling] { w.call(app, compositor, 0, &[surface]); }
        w.call(app, subcompositor, 1, &[role, child, parent]);
        w.call(app, subcompositor, 1, &[other, sibling, parent]);
        w.call(app, parent, 0, &[]);
        for opcode in [2, 3] { w.call(app, role, opcode, &[sibling]); }
        w.call(app, role, 1, &[4, 4]);
        w.call(app, child, SURFACE_COMMIT, &[]);
        w.alive(app);
    }

    #[test]
    fn a_client_that_was_busy_may_answer_every_configure() {
        let mut configures = crate::shell::Configures::default();
        for serial in 1..=100 { configures.send(serial); }
        for serial in 1..=100 { assert!(configures.ack(serial), "{serial}"); }
        assert!(!configures.ack(100), "each only once");
        assert!(!configures.ack(50), "none older than the last");
        assert!(!configures.ack(101));
    }

    #[test]
    fn answers_go_forward_only_also_around_an_unmapping() {
        let mut configures = crate::shell::Configures::default();
        for serial in 1..=40 { configures.send(serial); }
        assert!(configures.ack(3) && !configures.ack(3) && !configures.ack(2) && configures.ack(4));
        configures.reset();
        configures.reset();
        assert!(configures.ack(39) && configures.ack(40) && !configures.acked());
        configures.send(41);
        assert!(configures.ack(40) && configures.acked());
        assert!(configures.ack(41) && !configures.ack(40) && !configures.ack(42));
    }

    /// One window or popup of the random client.
    #[derive(Default)]
    struct Shown {
        surface: u32,
        xdg: u32,
        role: u32,
        popup: bool,
        /// Its xdg_surface's parent, for a popup.
        parent: u32,
        /// Committed without a picture since it was created or hidden.
        begun: bool,
        acked: bool,
        /// Configures that the client has not read or not answered yet.
        serials: Vec<u32>,
        callbacks: Vec<u32>,
        decoration: Option<u32>,
    }

    /// A client that uses all its objects in any order and is slow to read. The one thing it does that xdg-shell calls
    /// an error is to end a window before its popups, which we allow.
    struct Whim {
        w: World,
        app: usize,
        rng: super::super::damage::Lcg,
        shown: Vec<Shown>,
        /// Subsurfaces, with the surface each was made for.
        children: Vec<(u32, u32)>,
        pool: u32,
        subcompositor: u32,
        manager: u32,
        decorations: u32,
        device: u32,
        sources: Vec<u32>,
        offers: Vec<u32>,
        enter: u32,
        serial: u32,
        log: Vec<String>,
        crowded: bool,
    }

    impl Whim {
        fn new(seed: u32, desktop: bool) -> Self {
            let mut w = World::new((200, 120), "");
            if !desktop { w.f.state.desktop = None; }
            let app = w.connect();
            let shm = w.bind(app, "wl_shm", 1);
            let pool = w.pool(app, shm, 64 * 64 * 4);
            let subcompositor = w.bind(app, "wl_subcompositor", 1);
            let manager = w.bind(app, "wl_data_device_manager", 3);
            let decorations = w.bind(app, "zxdg_decoration_manager_v1", 2);
            let device = w.id(app);
            let seat = w.apps[app].seat;
            w.call(app, manager, 1, &[device, seat]);
            Whim { w, app, rng: super::super::damage::Lcg(seed), shown: Vec::new(), children: Vec::new(), pool, subcompositor, manager, decorations, device, sources: Vec::new(), offers: Vec::new(), enter: 0, serial: 0, log: Vec::new(), crowded: false }
        }

        fn below(&mut self, limit: usize) -> usize { self.rng.below(limit as u32) as usize }

        fn send(&mut self, object: u32, opcode: u16, args: &[u32]) {
            self.log.push(format!("{object}.{opcode} {args:?}"));
            let events = self.w.call(self.app, object, opcode, args);
            self.hear(events);
            let callback = self.new_id();
            let events = self.w.call(self.app, 1, 0, &[callback]);
            assert!(events.iter().any(|(object, _, _)| *object == callback), "no answer after {:#?}", &self.log[self.log.len().saturating_sub(60)..]);
            self.hear(events);
        }

        fn hear(&mut self, events: Events) {
            for (object, opcode, args) in events {
                assert!((object, opcode) != (1, 0), "protocol error {args:?} after {:#?}", &self.log[self.log.len().saturating_sub(60)..]);
                if object == self.device && opcode == 0 { self.offers.push(args[0]); }
                if object == self.w.apps[self.app].pointer && opcode == 0 { self.enter = args[0]; }
                if object == self.w.apps[self.app].keyboard && opcode < 5 && opcode > 0 { self.serial = args[0]; }
                for shown in &mut self.shown {
                    if object == shown.xdg && opcode == 0 { shown.serials.push(args[0]); }
                    shown.callbacks.retain(|callback| *callback != object);
                }
            }
        }

        fn new_id(&mut self) -> u32 { self.w.id(self.app) }

        fn buffer(&mut self) -> u32 {
            let buffer = self.new_id();
            let (width, height) = (1 + self.below(64) as u32, 1 + self.below(64) as u32);
            self.send(self.pool, 0, &[buffer, 0, width, height, 256, 1]);
            buffer
        }

        fn open(&mut self, surface: Option<u32>) {
            let base = self.w.apps[self.app].base;
            let surface = surface.unwrap_or_else(|| {
                let surface = self.new_id();
                self.send(self.w.apps[self.app].compositor, 0, &[surface]);
                surface
            });
            let xdg = self.new_id();
            self.send(base, 2, &[xdg, surface]);
            let role = self.new_id();
            self.send(xdg, 1, &[role]);
            self.shown.push(Shown { surface, xdg, role, ..Shown::default() });
        }

        fn open_popup(&mut self, at: usize) {
            let base = self.w.apps[self.app].base;
            let parent = self.shown[at].xdg;
            let positioner = self.new_id();
            self.send(base, 1, &[positioner]);
            let sizes = [self.below(90) as u32 + 1, self.below(90) as u32 + 1];
            self.send(positioner, 1, &sizes);
            let anchor = [self.below(300) as u32, self.below(300) as u32, self.below(9) as u32, self.below(9) as u32];
            self.send(positioner, 2, &anchor);
            for opcode in [3, 4] { let side = self.below(9) as u32; self.send(positioner, opcode, &[side]); }
            let adjustment = self.below(64) as u32;
            self.send(positioner, 5, &[adjustment]);
            let surface = self.new_id();
            self.send(self.w.apps[self.app].compositor, 0, &[surface]);
            let xdg = self.new_id();
            self.send(base, 2, &[xdg, surface]);
            let role = self.new_id();
            self.send(xdg, 2, &[role, parent, positioner]);
            self.send(positioner, 0, &[]);
            if self.below(2) == 0 { let serial = self.serial; self.send(role, 1, &[self.w.apps[self.app].seat, serial]); }
            self.shown.push(Shown { surface, xdg, role, popup: true, parent, ..Shown::default() });
        }

        /// Ends a window or popup, its popups before or after it.
        fn close(&mut self, at: usize, keep: bool) {
            let shown = self.shown.remove(at);
            if self.below(2) == 0 {
                while let Some(child) = self.shown.iter().position(|other| other.popup && other.parent == shown.xdg) { self.close(child, false); }
            }
            // Its title bar's object goes before or after it.
            let before = self.below(2) == 0;
            if let Some(decoration) = shown.decoration.filter(|_| before) { self.send(decoration, 0, &[]); }
            self.send(shown.role, 0, &[]);
            self.send(shown.xdg, 0, &[]);
            if let Some(decoration) = shown.decoration.filter(|_| !before) { self.send(decoration, 0, &[]); }
            // No popup can be opened on what is gone.
            for other in &mut self.shown { if other.parent == shown.xdg { other.parent = 0; } }
            if keep {
                self.send(shown.surface, SURFACE_ATTACH, &[0, 0, 0]);
                self.send(shown.surface, SURFACE_COMMIT, &[]);
                self.open(Some(shown.surface));
            } else {
                self.send(shown.surface, 0, &[]);
                self.children.retain(|(_, surface)| *surface != shown.surface);
            }
        }

        fn step(&mut self) {
            if self.shown.is_empty() { self.open(None); }
            let at = self.below(self.shown.len());
            let (surface, xdg, role, popup) = (self.shown[at].surface, self.shown[at].xdg, self.shown[at].role, self.shown[at].popup);
            // Half of the time it goes on with showing a window, or few would ever be seen.
            let on = if !self.shown[at].begun { 7 } else if !self.shown[at].serials.is_empty() { 3 } else { 8 };
            match if self.below(2) == 0 { on } else { self.below(28) } {
                0 if self.shown.len() < 6 => self.open(None),
                1 if self.shown.len() < 9 => self.open_popup(at),
                2 => { let keep = !popup && self.below(2) == 0; self.close(at, keep); }
                3..=6 if !self.shown[at].serials.is_empty() => {
                    // Any of them, which answers the older ones too.
                    let index = self.below(self.shown[at].serials.len());
                    let serial = self.shown[at].serials.drain(..=index).next_back().unwrap();
                    self.send(xdg, 4, &[serial]);
                    self.shown[at].acked |= self.shown[at].begun;
                }
                7 if !self.shown[at].begun => {
                    self.send(surface, SURFACE_COMMIT, &[]);
                    self.shown[at].begun = true;
                }
                8..=11 if self.shown[at].acked => {
                    let buffer = self.buffer();
                    self.send(surface, SURFACE_ATTACH, &[buffer, 0, 0]);
                    if self.below(4) == 0 { self.send(buffer, 0, &[]); } else {
                        self.send(surface, SURFACE_COMMIT, &[]);
                        self.send(buffer, 0, &[]);
                    }
                }
                12 if self.shown[at].begun => {
                    self.send(surface, SURFACE_ATTACH, &[0, 0, 0]);
                    self.send(surface, SURFACE_COMMIT, &[]);
                    (self.shown[at].begun, self.shown[at].acked) = (false, false);
                }
                13 => { let args = [self.below(9) as u32, self.below(9) as u32, self.below(90) as u32 + 1, self.below(90) as u32 + 1]; self.send(xdg, 3, &args); }
                14 if !popup => { let min = self.below(50) as u32; self.send(role, TOPLEVEL_SET_MIN_SIZE, &[min, min]); self.send(role, TOPLEVEL_SET_MAX_SIZE, &[if min % 2 == 0 { 0 } else { min }, 0]); }
                15 if !popup => { let opcode = [9, 10, 12, 13][self.below(4)]; self.send(role, opcode, &[]); }
                16 if !popup => self.send(role, TOPLEVEL_SET_FULLSCREEN, &[0]),
                17 if !popup => { let serial = self.serial; let seat = self.w.apps[self.app].seat; self.send(role, 5, &[seat, serial]); self.send(role, 6, &[seat, serial, 10]); }
                18 if self.shown[at].callbacks.len() < 20 => {
                    let callback = self.new_id();
                    self.send(surface, SURFACE_FRAME, &[callback]);
                    self.shown[at].callbacks.push(callback);
                }
                19 if self.children.len() < 12 => {
                    let child = self.new_id();
                    self.send(self.w.apps[self.app].compositor, 0, &[child]);
                    let id = self.new_id();
                    self.send(self.subcompositor, 1, &[id, child, surface]);
                    if self.below(2) == 0 { self.send(id, 2, &[surface]); }
                    self.children.push((id, surface));
                    let buffer = self.buffer();
                    self.send(child, SURFACE_ATTACH, &[buffer, 0, 0]);
                    self.send(child, SURFACE_COMMIT, &[]);
                }
                20 if !self.children.is_empty() => {
                    let index = self.below(self.children.len());
                    let (id, _) = self.children[index];
                    match self.below(4) { 0 => { self.children.remove(index); self.send(id, 0, &[]); } 1 => self.send(id, 4, &[]), 2 => self.send(id, 5, &[]), _ => self.send(id, 1, &[3, 3]) }
                }
                21 => {
                    let source = self.new_id();
                    self.send(self.manager, 0, &[source]);
                    for mime in ["text/plain", "image/png"] { self.send(source, 0, &text(mime)); }
                    let serial = self.serial;
                    self.send(self.device, 1, &[source, serial]);
                    self.sources.push(source);
                    if self.sources.len() > 3 { let old = self.sources.remove(0); self.send(old, 1, &[]); }
                }
                22 if !self.offers.is_empty() => {
                    let index = self.below(self.offers.len());
                    let offer = self.offers[index];
                    match self.below(3) {
                        0 => { self.offers.remove(index); self.send(offer, 2, &[]); }
                        1 => { let mut args = vec![0]; args.extend(text("image/png")); self.send(offer, 0, &args); }
                        _ => self.receive(offer),
                    }
                }
                23 => {
                    let pointer = self.w.apps[self.app].pointer;
                    let serial = self.enter;
                    self.send(pointer, POINTER_SET_CURSOR, &[serial, 0, 0, 0]);
                }
                24 | 25 if !popup => match self.shown[at].decoration {
                    None => {
                        let decoration = self.new_id();
                        self.send(self.decorations, 1, &[decoration, role]);
                        self.shown[at].decoration = Some(decoration);
                    }
                    Some(decoration) => match self.below(4) {
                        0 => { self.shown[at].decoration = None; self.send(decoration, 0, &[]); }
                        1 => self.send(decoration, 2, &[]),
                        mode => self.send(decoration, 1, &[mode as u32 - 1]),
                    },
                },
                _ => self.happen(),
            }
        }

        fn receive(&mut self, offer: u32) {
            let (_reader, writer) = std::io::pipe().unwrap();
            let mime = text("text/plain");
            let mut words = vec![offer, ((8 + mime.len() as u32 * 4) << 16) | 1];
            words.extend(mime);
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
            super::super::relay::send_with(&self.w.apps[self.app].peer.socket, &bytes, &[writer.into()]);
            self.w.f.display.dispatch_clients(&mut self.w.f.state).unwrap();
        }

        /// What the person and the display do meanwhile.
        fn happen(&mut self) {
            match self.below(7) {
                // Other programs fill the memory for pictures, or give it back.
                6 => {
                    self.crowded = !self.crowded;
                    let others = crate::server::budget::PixelLimits::LEAST.total;
                    let total = &mut self.w.f.state.total_bytes;
                    if self.crowded { *total += others } else { *total -= others }
                    self.w.f.state.service_held_commits();
                }
                #[cfg(feature = "physical")]
                5 => {
                    self.w.f.state.display_lost();
                    let size = [(200, 120), (120, 200), (90, 60), (640, 480)][self.below(4)];
                    if self.below(2) == 0 { self.w.f.state.show_on(size); }
                }
                0 => { self.w.f.state.submit_frame(); self.w.f.state.complete_frame(1); }
                1 => { let (x, y) = (self.below(200) as f64, self.below(120) as f64); self.w.f.move_pointer(x, y); }
                2 => { let down = self.below(2) == 0; self.w.f.press(down); }
                _ if self.w.f.state.desktop.is_some() => {
                    let action = [Action::ToggleFullscreen, Action::ToggleFloating, Action::Focus(Step::Next), Action::Workspace(1), Action::Workspace(2), Action::Close, Action::Swap(Swap::Step(Step::Next))][self.below(7)].clone();
                    let _ = self.w.f.state.run_action(&action);
                }
                _ => {}
            }
            self.w.f.display.flush_clients().unwrap();
            let bytes = drain_socket(&mut self.w.apps[self.app].peer.socket);
            let events = self.w.receive(self.app, &bytes);
            self.hear(events);
        }
    }

    #[test]
    fn a_client_that_does_everything_out_of_order_keeps_its_connection() {
        for seed in 1..=12 {
            let mut client = Whim::new(seed, seed % 3 != 0);
            for _ in 0..300 { client.step(); }
            if client.crowded { client.w.f.state.total_bytes -= crate::server::budget::PixelLimits::LEAST.total; }
            client.w.f.state.service_held_commits();
            assert!(client.w.f.state.held_commits.is_empty(), "everything is shown once there is room");
            while !client.shown.is_empty() { let at = client.below(client.shown.len()); client.close(at, false); }
            client.w.alive(client.app);
        }
    }
}
