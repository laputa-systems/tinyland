use super::*;
use crate::server::lock::{since_boot, Lock};
use crate::server::remote::Transport;
use tinyland_remote::{HostMessage, Size};

const ESC: u16 = 1;
const BACKSPACE: u16 = 14;
const ENTER: u16 = 28;
const X: u16 = 45;
const Y: u16 = 21;
const CONFIG: &str = "bind super+q lock\nbind super+j workspace 3\nunlock-check /bin/sh -c \"test $(cat) = xY\"\n";

impl World {
    fn tap(&mut self, codes: &[u16]) {
        for code in codes {
            self.key(*code, true);
            self.key(*code, false);
        }
    }

    fn type_right(&mut self) {
        self.tap(&[X]);
        self.key(KEY_SHIFT, true);
        self.tap(&[Y]);
        self.key(KEY_SHIFT, false);
    }

    fn checked(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert_eq!(service_session(&mut None, &mut self.f.state), Ok(None));
            let lock = self.f.state.desktop.as_ref().unwrap().lock.as_ref();
            if !lock.is_some_and(Lock::checking) { break; }
            assert!(Instant::now() < deadline, "the check does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
        self.settle();
    }

    fn sleep(&mut self, seconds: u64) {
        self.f.state.desktop.as_mut().unwrap().last_input -= Duration::from_secs(seconds);
    }

    fn wait_out_the_refusal(&self) {
        std::thread::sleep(Duration::from_millis(1050));
    }

    fn unanswered(&mut self, caller: &mut Caller) {
        for _ in 0..3 { self.turn(); }
        let mut byte = [0];
        assert_eq!(caller.stream.read(&mut byte).unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "nothing is answered yet");
    }

    fn shows_no_client(&self) -> bool {
        self.f.state.framebuffer.chunks_exact(4).all(|pixel| ![[10; 3], [20; 3], [30; 3], [FOCUSED; 3], [NORMAL; 3]].iter().any(|color| pixel[..3] == *color))
    }
}

#[test]
fn a_locked_session_shows_nothing_of_its_clients_and_gives_them_no_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), CONFIG);
    let marker = dir.path().join("marker");
    w.f.state.desktop.as_mut().unwrap().lock_marker = Some(marker.clone());
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    let (a, b) = (w.connect(), w.connect());
    let first = w.open(a, 10);
    let second = w.open(b, 20);
    let manager = w.bind(a, "wl_data_device_manager", 3);
    let clipboard = w.id(a);
    let seat = w.apps[a].seat;
    w.call(a, manager, 1, &[clipboard, seat]);
    w.f.move_pointer(50.0, 50.0);
    w.button(BTN_LEFT, true);
    w.key(X, true);
    w.present();
    assert!(!w.shows_no_client());
    w.keys_seen(b);

    w.key(KEY_SUPER, true);
    w.key(KEY_Q, true);
    assert!(w.f.state.locked() && marker.exists());
    let events = w.take_events(b);
    let (keyboard, pointer) = (w.apps[b].keyboard, w.apps[b].pointer);
    let released: Vec<_> = events.iter().filter(|(object, opcode, _)| *object == keyboard && *opcode == KEYBOARD_KEY).map(|(_, _, args)| (args[2], args[3])).collect();
    assert_eq!(released, [(KEY_SUPER.into(), 1), (X.into(), 0), (KEY_SUPER.into(), 0)], "what was held is let go first");
    assert!(events.iter().any(|(object, opcode, args)| *object == pointer && *opcode == POINTER_BUTTON && args[3] == 0));
    assert!(events.iter().any(|(object, opcode, _)| *object == pointer && *opcode == POINTER_LEAVE));
    assert_eq!(w.focused_surface(), None);
    w.present();
    assert!(w.shows_no_client());
    for (code, down) in [(X, false), (KEY_Q, false), (KEY_SUPER, false)] { w.key(code, down); }
    w.button(BTN_LEFT, false);

    w.f.state.suspend_input();
    w.f.state.abandon_frame();
    w.f.state.pending_present = true;
    w.present();
    assert!(w.f.state.locked() && w.shows_no_client(), "leaving and returning to the virtual terminal keeps the lock");

    let frame = w.id(b);
    let surface = w.window(second).surface;
    w.call(b, surface, SURFACE_FRAME, &[frame]);
    w.paint(second, (90, 88));
    let third = w.open(a, 30);
    w.apps[a].events.clear();
    w.apps[b].events.clear();
    w.f.move_pointer(120.0, 40.0);
    w.button(BTN_LEFT, true);
    w.button(BTN_LEFT, false);
    w.f.state.input_event(InputId(2), InputEvent::Pointer(PointerFrame { wheel: (1, 0), ..Default::default() }));
    w.key(KEY_SUPER, true);
    w.tap(&[KEY_J]);
    w.button(BTN_LEFT, true);
    w.f.move_pointer(20.0, 20.0);
    w.button(BTN_LEFT, false);
    w.key(KEY_SUPER, false);
    w.f.state.begin_swipe(InputId(3));
    assert!(!w.f.state.swiping() && !w.f.state.dragging());
    w.settle();
    w.present();
    assert!(w.shows_no_client(), "neither a new window nor a new frame appears");
    let late = w.connect();
    for app in [a, b, late] {
        let (keyboard, pointer) = (w.apps[app].keyboard, w.apps[app].pointer);
        let events = w.take_events(app);
        assert!(events.iter().all(|(object, _, _)| *object != frame && *object != pointer), "{events:?}");
        assert!(events.iter().all(|(object, opcode, _)| *object != keyboard || ![KEYBOARD_ENTER, KEYBOARD_KEY].contains(opcode)), "{events:?}");
    }

    for action in ["[\"exit\"]", "[\"spawn\",\"true\"]", "[\"screenshot\",\"output\"]", "[\"workspace\",\"3\"]", "[\"close\"]", "[\"focus\",\"next\"]"] {
        let answer = w.request(&mut caller, &format!("{{\"request\":\"run\",\"action\":{action}}}"));
        assert_eq!(field(&answer, "error").as_str(), Some("the session is locked"), "{action}");
    }
    w.run(&mut caller, &["lock"]);
    assert_eq!(field(&w.state(&mut caller), "locked"), Value::Bool(true));
    assert_eq!(w.f.state.desktop.as_ref().unwrap().layout.visible_workspace(), 0);
    assert_eq!((w.f.state.desktop.as_ref().unwrap().children.running(), service_session(&mut None, &mut w.f.state)), (0, Ok(None)));
    let mut transport = Transport::test_transport();
    transport.handle(&mut w.f.state, Size::new(200, 100).unwrap(), HostMessage::Clipboard { source: 9, text: "copied outside".into() }).unwrap();
    w.drain();
    assert!(w.apps[a].events.iter().all(|(object, _, _)| *object != clipboard), "copied text is not offered yet");

    w.tap(&[ESC]);
    w.type_right();
    w.key(ENTER, true);
    w.checked();
    assert!(!w.f.state.locked() && !marker.exists());
    w.key(ENTER, false);
    w.assert_focused(third);
    assert!(w.apps[a].events.iter().any(|(object, _, _)| *object == clipboard), "text copied while locked is there afterwards");
    assert_eq!(w.keys_seen(a), (vec![vec![]], vec![]), "the key that unlocked the session stays unknown");
    w.present();
    assert_eq!((w.at(50, 50), w.at(150, 30)), (30, 20));
    assert_eq!(field(&w.state(&mut caller), "locked"), Value::Bool(false));
    w.tap(&[X]);
    assert_eq!(w.keys_seen(a).1, [(X.into(), true), (X.into(), false)]);
    assert_eq!(w.window(first).closed, 0);
}

#[test]
fn only_a_check_that_succeeds_unlocks() {
    let mut w = World::new((200, 100), CONFIG);
    w.act(Action::Lock);
    let mut drawn = Vec::new();
    for attempt in [&[X, X, ENTER][..], &[ENTER], &[X, Y, BACKSPACE, ENTER]] {
        w.tap(attempt);
        w.checked();
        assert!(w.f.state.locked(), "{attempt:?}");
        w.present();
        drawn.push(w.f.state.framebuffer.clone());
        w.type_right();
        w.tap(&[ENTER]);
        w.checked();
        assert!(w.f.state.locked(), "an answer right after a refusal is not checked");
        w.tap(&[ESC]);
        w.wait_out_the_refusal();
    }
    w.type_right();
    w.present();
    assert!(drawn.iter().all(|before| *before != w.f.state.framebuffer), "typing and refusal look different");
    w.tap(&[BACKSPACE, X, BACKSPACE]);
    w.key(KEY_SHIFT, true);
    w.tap(&[Y]);
    w.key(KEY_SHIFT, false);
    w.tap(&[ENTER]);
    w.checked();
    assert!(!w.f.state.locked());

    for check in ["/nonexistent/check", "/bin/sh -c \"kill -9 $$\""] {
        let mut w = World::new((200, 100), &format!("unlock-check {check}\n"));
        w.act(Action::Lock);
        w.tap(&[X, ENTER]);
        w.checked();
        assert!(w.f.state.locked(), "{check}");
        w.present();
    }

    let mut w = World::new((200, 100), "unlock-check /bin/sleep 60\n");
    w.act(Action::Lock);
    w.tap(&[ENTER]);
    w.f.state.service_lock(Instant::now() + Duration::from_secs(11), since_boot());
    let desktop = w.f.state.desktop.as_ref().unwrap();
    assert!(desktop.lock.as_ref().is_some_and(|lock| !lock.checking()) && desktop.children.running() == 1);
    assert_eq!(w.f.state.poll_fds().len(), 1, "its end is an event");
    assert_eq!(w.f.state.wake_within(Instant::now()), None);
    w.f.state.desktop.as_mut().unwrap().children.lose_watches();
    assert!(w.f.state.poll_fds().is_empty());
    assert!(w.f.state.wake_within(Instant::now()).is_some_and(|left| left <= Duration::from_millis(500)), "or it is looked at");

    let mut w = World::new((200, 100), "");
    assert!(w.f.state.run_action(&Action::Lock).is_err(), "nothing could unlock it");
    assert!(!w.f.state.locked());
}

#[test]
fn a_lock_is_reported_once_the_output_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), CONFIG);
    let path = w.listen(dir.path());
    let app = w.connect();
    w.open(app, 10);
    let (mut caller, mut watcher) = (w.call_in(&path), w.call_in(&path));
    w.request(&mut watcher, "{\"request\":\"subscribe\"}");

    w.f.state.submit_damage();
    caller.stream.write_all(b"{\"request\":\"run\",\"action\":[\"lock\"]}\n{\"request\":\"state\"}\n").unwrap();
    w.unanswered(&mut caller);
    assert!(w.f.state.locked(), "input is withheld from the start");
    w.f.state.complete_frame(1);
    w.unanswered(&mut caller);
    w.f.state.submit_damage();
    w.unanswered(&mut caller);
    assert_eq!(field(&w.state(&mut watcher), "locked"), Value::Bool(false));
    w.f.state.complete_frame(2);
    assert_eq!(field(&w.hear(&mut caller).unwrap(), "ok"), Value::Bool(true));
    assert_eq!(field(&w.hear(&mut caller).unwrap(), "state.locked"), Value::Bool(true));
    assert_eq!(field(&w.hear(&mut watcher).unwrap(), "state.locked"), Value::Bool(true));

    let mut w = World::new((200, 100), CONFIG);
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    caller.stream.write_all(b"{\"request\":\"run\",\"action\":[\"lock\"]}\n").unwrap();
    w.unanswered(&mut caller);
    w.f.state.suspended = true;
    w.f.state.lock_covers();
    assert_eq!(field(&w.hear(&mut caller).unwrap(), "ok"), Value::Bool(true), "without an output nothing is left to cover");
    w.type_right();
    w.tap(&[ENTER]);
    w.checked();
    assert!(!w.f.state.locked());
    w.run(&mut caller, &["lock"]);
    assert_eq!(field(&w.state(&mut caller), "locked"), Value::Bool(true));

    let mut w = World::new((200, 100), "unlock-check /bin/sleep 60\n");
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    caller.stream.write_all(b"{\"request\":\"run\",\"action\":[\"lock\"]}\n").unwrap();
    w.unanswered(&mut caller);
    w.present();
    w.unanswered(&mut caller);
    w.f.state.service_lock(Instant::now() + Duration::from_secs(11), since_boot());
    assert_eq!(field(&w.hear(&mut caller).unwrap(), "ok"), Value::Bool(true), "a check that does not answer leaves the session locked");
}

#[test]
fn a_remote_lock_is_reported_once_the_host_shows_it() {
    let size = Size::new(200, 100).unwrap();
    let mut w = World::new((200, 100), CONFIG);
    let covered = |w: &World| w.f.state.desktop.as_ref().unwrap().lock.as_ref().unwrap().covers();
    let mut transport = Transport::test_transport();
    let start = Instant::now();
    let step = |transport: &mut Transport, w: &mut World, millis: u64| {
        for message in ["cursor", "frame"] {
            transport.tick(&mut w.f.state, size, start + Duration::from_millis(millis)).expect(message);
            transport.write().unwrap();
        }
    };
    w.f.state.pending_present = true;
    step(&mut transport, &mut w, 0);
    transport.handle(&mut w.f.state, size, HostMessage::Presented { serial: 1 }).unwrap();
    w.act(Action::Lock);
    step(&mut transport, &mut w, 17);
    assert!(!w.f.state.pending_present && !covered(&w), "the frame waits for its turn to be sent");
    step(&mut transport, &mut w, 40);
    assert!(!covered(&w));
    transport.handle(&mut w.f.state, size, HostMessage::Presented { serial: 2 }).unwrap();
    assert!(covered(&w));
}

#[test]
fn a_session_without_a_password_opens_again_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), "unlock-check /bin/sh -c \"test -z $(cat)\"\nlock-after 60\n");
    let marker = dir.path().join("marker");
    w.f.state.desktop.as_mut().unwrap().lock_marker = Some(marker.clone());
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    caller.stream.write_all(b"{\"request\":\"run\",\"action\":[\"lock\"]}\n").unwrap();
    w.unanswered(&mut caller);
    assert!(w.f.state.locked() && marker.exists(), "the output is covered before the check is asked");
    w.present();
    let answer = w.hear(&mut caller).unwrap();
    assert!(field(&answer, "error").as_str().unwrap().contains("set a password first"), "{answer:?}");
    assert!(!w.f.state.locked() && !marker.exists());

    w.sleep(60);
    w.f.state.service_lock(Instant::now(), since_boot());
    assert!(w.f.state.locked());
    w.present();
    w.checked();
    assert!(!w.f.state.locked());
    assert!(w.f.state.lock_at().is_some_and(|at| at > since_boot() + Duration::from_secs(50)), "it is not asked again at once");
}

#[test]
fn a_marker_that_cannot_be_written_is_told_and_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new((200, 100), CONFIG);
    let marker = dir.path().join("later/marker");
    w.f.state.desktop.as_mut().unwrap().lock_marker = Some(marker.clone());
    let path = w.listen(dir.path());
    let mut caller = w.call_in(&path);
    assert_eq!(field(&w.state(&mut caller), "lock_error"), Value::Null);
    w.act(Action::Lock);
    w.present();
    w.checked();
    let error = field(&w.state(&mut caller), "lock_error");
    assert!(error.as_str().is_some_and(|error| error.contains("later/marker")), "{error:?}");
    assert_eq!(field(&w.state(&mut caller), "locked"), Value::Bool(true));
    assert!(w.f.state.wake_within(Instant::now()).is_some_and(|left| left <= Duration::from_secs(1)));

    std::fs::create_dir(dir.path().join("later")).unwrap();
    w.f.state.service_lock(Instant::now() + Duration::from_secs(1), since_boot());
    assert!(marker.exists());
    assert_eq!(field(&w.state(&mut caller), "lock_error"), Value::Null);
    assert_eq!(w.f.state.wake_within(Instant::now()), None);
}

#[test]
fn an_idle_session_locks_itself_even_after_the_machine_slept() {
    let mut w = World::new((200, 100), &format!("{CONFIG}lock-after 60\n"));
    w.tap(&[X]);
    w.sleep(59);
    let left = w.f.state.lock_at().unwrap() - since_boot();
    assert!(left <= Duration::from_secs(1) && left > Duration::from_millis(500), "{left:?}");
    w.tap(&[X]);
    let (awake, typed) = (Instant::now(), since_boot());
    w.f.state.service_lock(awake, typed + Duration::from_secs(59));
    assert!(!w.f.state.locked());
    w.f.state.service_lock(awake, typed + Duration::from_secs(60));
    assert!(w.f.state.locked(), "sleep counts as time without input");
    w.type_right();
    w.tap(&[ENTER]);
    w.checked();
    assert!(!w.f.state.locked(), "unlocking counts as activity");
}
