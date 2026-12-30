use super::super::clipboard::send_with_fd;
use super::capture::{of, FAILED, LIST, SERVER_IDS, STOPPED};
use super::*;
use crate::server::agent_grants::Grants;
use crate::server::agent_input::{MAX_AGENT_DEVICES_PER_CLIENT, USER_QUIET};
use crate::server::lock::Lock;

const POINTERS: &str = "zwlr_virtual_pointer_manager_v1";
const KEYBOARDS: &str = "zwp_virtual_keyboard_manager_v1";
const MOTION: u16 = 0;
const MOTION_ABSOLUTE: u16 = 1;
const BUTTON: u16 = 2;
const AXIS: u16 = 3;
const FRAME: u16 = 4;
const AXIS_DISCRETE: u16 = 7;
const POINTER_DESTROY: u16 = 8;
const KEYMAP: u16 = 0;
const KEY: u16 = 1;
const MODIFIERS: u16 = 2;
const KEYBOARD_DESTROY: u16 = 3;
const KEYBOARD_KEYMAP: u16 = 0;
const KEYBOARD_MODIFIERS: u16 = 4;
const IMPLEMENTATION: u32 = 3;
const EMOJI: &str = r#"xkb_keymap {
  xkb_keycodes { <K1> = 9; };
  xkb_types { type "ONE_LEVEL" { modifiers = none; level_name[1] = "Any"; }; };
  xkb_compatibility { };
  xkb_symbols { key <K1> { [ U1F600 ] }; };
};"#;

struct Agent {
    app: usize,
    pointers: u32,
    keyboards: u32,
}

impl World {
    fn agent(&mut self) -> Agent {
        self.f.state.offer_agents(Grants { observe: true, input: true });
        self.f.state.create_agent_input_globals();
        let app = self.agent_client(true);
        let [pointers, keyboards] = [(POINTERS, 2), (KEYBOARDS, 1)].map(|(name, version)| self.bind(app, name, version));
        Agent { app, pointers, keyboards }
    }

    fn agent_client(&mut self, input: bool) -> usize {
        let (socket, server) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let client = self.f.state.dh.insert_client(server, Arc::new(Connection { observer: true, input, ..Default::default() })).unwrap();
        self.apps.push(App { peer: Peer { client, socket }, globals: Vec::new(), next: 3, compositor: 0, base: 0, seat: 0, pointer: 0, keyboard: 0, windows: Vec::new(), events: Vec::new() });
        let app = self.apps.len() - 1;
        self.apps[app].globals = self.call(app, 1, 1, &[REGISTRY]);
        app
    }

    fn virtual_pointer(&mut self, agent: &Agent) -> u32 {
        let id = self.id(agent.app);
        assert_eq!(display_errors(&self.call(agent.app, agent.pointers, 0, &[0, id])), []);
        id
    }

    fn virtual_keyboard(&mut self, agent: &Agent, keymap: &str) -> u32 {
        let (seat, id) = (self.bind(agent.app, "wl_seat", 5), self.id(agent.app));
        assert_eq!(display_errors(&self.call(agent.app, agent.keyboards, 0, &[seat, id])), []);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(format!("{keymap}\0").as_bytes()).unwrap();
        self.give_keymap(agent, id, file, keymap.len() as u32 + 1);
        id
    }

    fn give_keymap(&mut self, agent: &Agent, keyboard: u32, fd: impl std::os::fd::AsFd, size: u32) -> Events {
        let bytes: Vec<u8> = [keyboard, 16 << 16 | u32::from(KEYMAP), 1, size].iter().flat_map(|word| word.to_ne_bytes()).collect();
        send_with_fd(&self.apps[agent.app].peer.socket, &bytes, fd);
        self.f.display.dispatch_clients(&mut self.f.state).unwrap();
        self.take_events(agent.app)
    }

    /// Requests of a virtual pointer, and a frame after them.
    fn point(&mut self, agent: &Agent, pointer: u32, requests: &[(u16, &[u32])]) {
        for (opcode, args) in requests { self.call(agent.app, pointer, *opcode, args); }
        self.call(agent.app, pointer, FRAME, &[]);
    }

    fn hit(&mut self, agent: &Agent, keyboard: u32, code: u16, down: bool) {
        self.call(agent.app, keyboard, KEY, &[0, u32::from(code), u32::from(down)]);
    }

    /// What the keyboard of an app was told: the size of a keymap, the pressed modifiers, or a key.
    fn typed(&mut self, app: usize) -> Vec<(u16, u32, u32)> {
        let keyboard = self.apps[app].keyboard;
        self.take_events(app).into_iter().filter(|(object, _, _)| *object == keyboard).map(|(_, opcode, args)| match opcode {
            KEYBOARD_KEYMAP => (opcode, args[1], 0),
            KEYBOARD_MODIFIERS => (opcode, args[1], args[3]),
            KEYBOARD_KEY => (opcode, args[2], args[3]),
            _ => (opcode, 0, 0),
        }).collect()
    }

    fn quiet(&mut self) {
        self.f.state.agent.user_at = Some(Instant::now().checked_sub(USER_QUIET).unwrap());
    }
}

/// The user's keymap as clients are told it, and the modifiers with it.
fn given_back(w: &World) -> [(u16, u32, u32); 2] {
    [(KEYBOARD_KEYMAP, w.f.state.keyboard.keymap_size, 0), (KEYBOARD_MODIFIERS, 0, 0)]
}

#[test]
fn an_observer_is_offered_input_only_with_its_own_grant() {
    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let observer = w.agent_client(false);
    let app = w.connect();
    let offers = |w: &World, app: usize, name: &str| w.apps[app].globals.iter().any(|(_, _, args)| args[1..].starts_with(&text(name)));
    for name in [POINTERS, KEYBOARDS] {
        assert!(offers(&w, agent.app, name) && !offers(&w, observer, name) && !offers(&w, app, name), "{name}");
    }
}

#[test]
fn a_virtual_pointer_reaches_the_pixel_it_names_and_clicks_and_scrolls_there() {
    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    w.open(b, 20);
    let pointer = w.virtual_pointer(&agent);
    for (at, extent, wanted) in [([199, 99], [200, 100], (199.0, 99.0)), ([0, 0], [200, 100], (0.0, 0.0)), ([50, 25], [100, 50], (100.0, 50.0)), ([150, 30], [200, 100], (150.0, 30.0))] {
        w.point(&agent, pointer, &[(MOTION_ABSOLUTE, &[0, at[0], at[1], extent[0], extent[1]])]);
        let (x, y) = w.f.state.pointer.position;
        assert!((x - wanted.0).abs() < 1e-6 && (y - wanted.1).abs() < 1e-6, "{:?}", (x, y));
    }
    w.point(&agent, pointer, &[(MOTION, &[0, 256, 512])]);
    assert_eq!(w.f.state.pointer.position, (151.0, 32.0));
    w.point(&agent, pointer, &[(MOTION_ABSOLUTE, &[0, 1, 1, 0, 0])]);
    assert_eq!(w.f.state.pointer.position, (151.0, 32.0), "an output without a size has no places");
    w.pointer_events(a);
    w.point(&agent, pointer, &[(BUTTON, &[0, 0x110, 1])]);
    w.point(&agent, pointer, &[(BUTTON, &[0, 0x110, 0])]);
    assert_eq!(w.pointer_events(a), [3, 3]);
    assert_eq!(w.f.state.active_surface().unwrap().protocol_id(), w.window(first).surface, "a click focuses as the user's does");
    // A step is told as its distance too, and counts once.
    w.point(&agent, pointer, &[(AXIS, &[0, 0, 10 * 256][..]), (AXIS_DISCRETE, &[0, 0, 10 * 256, 1])]);
    let id = w.apps[a].pointer;
    let scrolled: Vec<_> = w.take_events(a).into_iter().filter(|(object, opcode, _)| *object == id && *opcode == 4).map(|(_, _, args)| args[1..].to_vec()).collect();
    assert_eq!(scrolled, [[0, 10 * 256]]);
}

#[test]
fn a_virtual_keyboard_types_with_its_own_keymap_in_the_focused_window_alone() {
    let mut w = World::new((200, 100), "bind super+j workspace 2\n");
    let agent = w.agent();
    let (a, b) = (w.connect(), w.connect());
    w.open(a, 10);
    w.open(b, 20);
    let keyboard = w.virtual_keyboard(&agent, EMOJI);
    w.typed(a);
    w.typed(b);
    w.hit(&agent, keyboard, 1, true);
    let typed = w.typed(b);
    assert!(typed[0].0 == KEYBOARD_KEYMAP && typed[0].1 != w.f.state.keyboard.keymap_size, "{typed:?}");
    assert_eq!(typed[1..], [(KEYBOARD_MODIFIERS, 0, 0), (KEYBOARD_KEY, 1, 1)]);
    w.hit(&agent, keyboard, 1, true);
    w.hit(&agent, keyboard, 1, false);
    // No binding of the compositor is the agent's to run.
    w.call(agent.app, keyboard, MODIFIERS, &[64, 0, 0, 0]);
    w.hit(&agent, keyboard, KEY_SUPER, true);
    w.hit(&agent, keyboard, KEY_J, true);
    let (super_, j) = (u32::from(KEY_SUPER), u32::from(KEY_J));
    assert_eq!(w.typed(b), [(KEYBOARD_KEY, 1, 0), (KEYBOARD_MODIFIERS, 64, 0), (KEYBOARD_KEY, super_, 1), (KEYBOARD_KEY, j, 1)]);
    assert_eq!(w.f.state.keyboard.modifiers(), [0; 4]);
    w.call(agent.app, keyboard, KEYBOARD_DESTROY, &[]);
    let released = w.typed(b);
    assert_eq!(released[..2], [(KEYBOARD_KEY, j, 0), (KEYBOARD_KEY, super_, 0)]);
    assert_eq!(released[2..], given_back(&w));
    assert!(w.typed(a).is_empty());
    w.key(KEY_Q, true);
    assert_eq!(w.typed(b), [(KEYBOARD_KEY, u32::from(KEY_Q), 1), (KEYBOARD_MODIFIERS, 0, 0)]);
}

#[test]
fn a_virtual_keyboard_ends_another_only_with_a_key_of_its_own() {
    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let app = w.connect();
    w.open(app, 10);
    let (typing, other) = (w.virtual_keyboard(&agent, EMOJI), w.virtual_keyboard(&agent, EMOJI));
    w.hit(&agent, typing, 1, true);
    w.typed(app);
    w.hit(&agent, other, 1, false);
    w.call(agent.app, other, KEY, &[0, 1, 2]);
    assert!(w.typed(app).is_empty(), "neither a key that is up nor an unknown state is a key");
    w.hit(&agent, other, 1, true);
    let typed = w.typed(app);
    assert_eq!((typed[0], &typed[1..3]), ((KEYBOARD_KEY, 1, 0), &given_back(&w)[..]));
    assert_eq!(typed.last(), Some(&(KEYBOARD_KEY, 1, 1)));
    w.hit(&agent, typing, 1, true);
    assert!(w.typed(app).is_empty());
}

#[test]
fn input_of_the_user_ends_what_an_agent_does_for_good() {
    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let app = w.connect();
    w.open(app, 10);
    let (pointer, keyboard) = (w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI));
    w.point(&agent, pointer, &[(BUTTON, &[0, 0x110, 1])]);
    w.hit(&agent, keyboard, 1, true);
    assert_eq!(w.f.state.pointer.pressed, [BTN_LEFT]);
    w.typed(app);
    w.key(KEY_Q, true);
    let mut wanted = vec![(KEYBOARD_KEY, 1, 0)];
    wanted.extend(given_back(&w));
    wanted.extend([(KEYBOARD_KEY, u32::from(KEY_Q), 1), (KEYBOARD_MODIFIERS, 0, 0)]);
    assert_eq!(w.typed(app), wanted);
    assert!(w.f.state.pointer.pressed.is_empty());

    // Not while the user holds a key, nor right after, and what was refused once stays so.
    let at = w.f.state.pointer.position;
    let still = |w: &mut World, devices: [u32; 2]| {
        w.point(&agent, devices[0], &[(MOTION_ABSOLUTE, &[0, 0, 0, 200, 100][..]), (BUTTON, &[0, 0x110, 1])]);
        w.hit(&agent, devices[1], 1, true);
        assert_eq!(w.f.state.pointer.position, at);
        assert!(w.f.state.pointer.pressed.is_empty() && w.typed(app).is_empty());
    };
    w.quiet();
    still(&mut w, [pointer, keyboard]);
    let holding = [w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI)];
    still(&mut w, holding);
    w.key(KEY_Q, false);
    w.typed(app);
    let early = [w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI)];
    still(&mut w, early);
    w.quiet();
    still(&mut w, early);
    let (pointer, keyboard) = (w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI));
    w.point(&agent, pointer, &[(MOTION_ABSOLUTE, &[0, 0, 0, 200, 100])]);
    w.hit(&agent, keyboard, 1, true);
    assert_eq!(w.f.state.pointer.position, (0.0, 0.0));
    assert_eq!(w.typed(app).last(), Some(&(KEYBOARD_KEY, 1, 1)));
}

#[test]
fn another_focus_or_a_lock_ends_a_virtual_keyboard_and_a_gone_client_lets_go() {
    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let (a, b) = (w.connect(), w.connect());
    w.open(a, 10);
    let keyboard = w.virtual_keyboard(&agent, EMOJI);
    w.hit(&agent, keyboard, 1, true);
    w.typed(a);
    let second = w.open(b, 20);
    let left = w.typed(a);
    assert_eq!((left[0], &left[1..3], left[3].0), ((KEYBOARD_KEY, 1, 0), &given_back(&w)[..], KEYBOARD_LEAVE));
    w.typed(b);
    w.hit(&agent, keyboard, 1, false);
    w.hit(&agent, keyboard, 1, true);
    assert!(w.typed(a).is_empty() && w.typed(b).is_empty(), "it does not go on in another window");

    // A window that is gone takes its client's keymap with it.
    let keyboard = w.virtual_keyboard(&agent, EMOJI);
    w.hit(&agent, keyboard, 1, true);
    w.typed(b);
    w.unmap(second);
    assert!(w.typed(b).windows(2).any(|pair| pair == given_back(&w)));

    let (pointer, keyboard) = (w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI));
    w.point(&agent, pointer, &[(BUTTON, &[0, 0x110, 1])]);
    w.hit(&agent, keyboard, 1, true);
    w.f.state.hide_session();
    assert!(w.f.state.locked() && w.f.state.pointer.pressed.is_empty());
    w.typed(a);
    let at = w.f.state.pointer.position;
    let locked = (w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI));
    w.point(&agent, locked.0, &[(MOTION_ABSOLUTE, &[0, 0, 0, 200, 100])]);
    w.hit(&agent, locked.1, KEY_Q, true);
    assert_eq!(w.f.state.pointer.position, at);
    assert!(w.typed(a).is_empty());
    w.f.state.desktop.as_mut().unwrap().lock = None::<Lock>;
    w.point(&agent, pointer, &[(MOTION_ABSOLUTE, &[0, 0, 0, 200, 100])]);
    assert_eq!(w.f.state.pointer.position, at, "a lock is an end too");

    let pointer = w.virtual_pointer(&agent);
    w.point(&agent, pointer, &[(BUTTON, &[0, 0x111, 1])]);
    assert_eq!(w.f.state.pointer.pressed, [BTN_RIGHT]);
    w.apps[agent.app].peer.socket.shutdown(std::net::Shutdown::Both).unwrap();
    w.f.display.dispatch_clients(&mut w.f.state).unwrap();
    assert!(w.f.state.pointer.pressed.is_empty());
}

#[test]
fn input_of_an_agent_does_not_keep_the_session_unlocked() {
    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let app = w.connect();
    w.open(app, 10);
    let before = w.f.state.desktop.as_ref().unwrap().last_input;
    let (pointer, keyboard) = (w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI));
    w.point(&agent, pointer, &[(MOTION, &[0, 256, 0])]);
    w.hit(&agent, keyboard, 1, true);
    assert_eq!(w.f.state.desktop.as_ref().unwrap().last_input, before);
}

#[test]
fn wrong_keymaps_and_too_many_devices_are_errors() {
    let no_keymap = 0;
    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let garbage = w.virtual_keyboard(&agent, "not a keymap");
    assert_eq!(display_errors(&w.call(agent.app, garbage, KEY, &[0, 1, 1])), [(garbage, no_keymap)]);

    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let keyboard = w.virtual_keyboard(&agent, EMOJI);
    let file = tempfile::tempfile().unwrap();
    assert_eq!(display_errors(&w.give_keymap(&agent, keyboard, file, 0)), [(1, IMPLEMENTATION)]);

    // A pipe would never end, and a file may be shorter than told.
    let (_reader, writer) = std::io::pipe().unwrap();
    for (fd, size) in [(std::os::fd::OwnedFd::from(writer), 4096), (tempfile::tempfile().unwrap().into(), 4096)] {
        let mut w = World::new((200, 100), "");
        let agent = w.agent();
        let (seat, id) = (w.bind(agent.app, "wl_seat", 5), w.id(agent.app));
        w.call(agent.app, agent.keyboards, 0, &[seat, id]);
        assert_eq!(display_errors(&w.give_keymap(&agent, id, fd, size)), []);
        assert_eq!(display_errors(&w.call(agent.app, id, MODIFIERS, &[0; 4])), [(id, no_keymap)]);
    }

    let mut w = World::new((200, 100), "");
    let agent = w.agent();
    let devices: Vec<u32> = (0..MAX_AGENT_DEVICES_PER_CLIENT).map(|_| w.virtual_pointer(&agent)).collect();
    w.call(agent.app, devices[0], POINTER_DESTROY, &[]);
    w.virtual_pointer(&agent);
    let id = w.id(agent.app);
    assert_eq!(display_errors(&w.call(agent.app, agent.pointers, 0, &[0, id])), [(1, DISPLAY_NO_MEMORY)]);
}

#[test]
fn grants_are_taken_back_and_given_again_over_the_control_socket() {
    const SESSION_STOPPED: u16 = 5;
    const HANDLE_CLOSED: u16 = 0;
    const LIST_FINISHED: u16 = 1;
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "");
    let o = w.observe();
    let agent = w.agent();
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    let app = w.connect();
    let window = w.open(app, 10);
    let allowed = |w: &mut World, caller: &mut Caller| field(&w.state(caller), "agents").as_array().unwrap().iter().map(|name| name.as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let allow = |w: &mut World, caller: &mut Caller, names: &str| field(&w.request(caller, &format!("{{\"request\":\"agents\",\"allow\":{names}}}")), "ok") == Value::Bool(true);
    assert_eq!(allowed(&mut w, &mut caller), ["observe", "input"]);

    let session = w.session(&o, None, 0);
    let first = w.capture(&o, session, (200, 100));
    w.serve(&o);
    w.call(o.app, first.frame, 0, &[]);
    let waits = w.capture(&o, session, (200, 100));
    let (pointer, keyboard) = (w.virtual_pointer(&agent), w.virtual_keyboard(&agent, EMOJI));
    w.point(&agent, pointer, &[(MOTION_ABSOLUTE, &[0, 100, 50, 200, 100][..]), (BUTTON, &[0, 0x110, 1])]);
    w.hit(&agent, keyboard, 1, true);
    w.typed(app);
    w.take_events(o.app);
    let at = w.f.state.pointer.position;
    assert!(allow(&mut w, &mut caller, "[]"));
    assert!(allowed(&mut w, &mut caller).is_empty());
    let events = w.take_events(o.app);
    assert_eq!((of(&events, session), of(&events, waits.frame)), (vec![(SESSION_STOPPED, vec![])], vec![(FAILED, vec![STOPPED])]));
    assert!(w.f.state.pointer.pressed.is_empty());
    assert_eq!(w.typed(app)[0], (KEYBOARD_KEY, 1, 0));

    // The list ended with the grant, and says nothing of windows from now on.
    let handles = |events: &Events| events.iter().filter(|(id, _, _)| *id >= SERVER_IDS).map(|(_, opcode, _)| *opcode).collect::<Vec<_>>();
    assert_eq!((of(&events, o.list), handles(&events)), (vec![(LIST_FINISHED, vec![])], vec![HANDLE_CLOSED]));
    w.ask(window, TOPLEVEL_SET_TITLE, &text("secret"));
    let list = w.bind(o.app, LIST, 1);
    let events = w.serve(&o);
    assert_eq!((of(&events, list), of(&events, o.list), handles(&events)), (vec![(LIST_FINISHED, vec![])], vec![], vec![]));

    assert!(!allow(&mut w, &mut caller, r#"["observe","everything"]"#));
    let refused = w.session(&o, None, 0);
    assert_eq!(of(&w.serve(&o), refused), [(SESSION_STOPPED, vec![])]);
    assert!(allow(&mut w, &mut caller, r#"["observe"]"#));
    let again = w.session(&o, None, 0);
    assert_eq!(of(&w.serve(&o), again)[0], (0, vec![200, 100]));
    let refused = w.virtual_pointer(&agent);
    w.point(&agent, refused, &[(MOTION, &[0, 256, 0])]);
    assert_eq!(w.f.state.pointer.position, at);

    // What was cancelled stays so.
    assert!(allow(&mut w, &mut caller, r#"["observe","input"]"#));
    for device in [pointer, refused] { w.point(&agent, device, &[(MOTION, &[0, 256, 0])]); }
    assert_eq!(w.f.state.pointer.position, at);
    let device = w.virtual_pointer(&agent);
    w.point(&agent, device, &[(MOTION, &[0, 256, 0])]);
    assert_eq!(w.f.state.pointer.position, (at.0 + 1.0, at.1));
}

#[test]
fn only_what_the_command_line_offered_can_be_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "");
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    assert_eq!(field(&w.state(&mut caller), "agents"), Value::Null);
    for (offer, names) in [(false, r#"["observe"]"#), (true, r#"["observe","input"]"#)] {
        if offer { w.observe(); }
        let before = field(&w.state(&mut caller), "agents");
        let answer = w.request(&mut caller, &format!("{{\"request\":\"agents\",\"allow\":{names}}}"));
        assert_eq!(field(&answer, "ok"), Value::Bool(false));
        assert_eq!(field(&w.state(&mut caller), "agents"), before);
    }
}
