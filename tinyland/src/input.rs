use crate::touchpad::{DeviceInfo, RawEvent, Snapshot, Timestamp};
use rustix::fs::{MemfdFlags, SealFlags};
use std::fs::File;
use std::io::Write;
use std::time::{Duration, SystemTime};
use wayland_server::protocol::{wl_keyboard, wl_pointer, wl_seat};

#[cfg(feature = "physical")]
mod device;
#[cfg(all(test, feature = "physical"))]
pub(crate) mod fake;
#[cfg(feature = "physical")]
mod nodes;
#[cfg(feature = "physical")]
mod touchpad;

#[cfg(feature = "physical")]
pub(crate) use device::{device_from_fd, is_gone, open_node, require_keyboard, vt_switch_target, InputDevice, Touchpads};
#[cfg(feature = "physical")]
pub(crate) use nodes::{NodeId, NodeWatch};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct InputId(pub u32);

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Released {
    pub keys: Vec<u16>,
    pub buttons: Vec<u16>,
}

type Owners = std::collections::BTreeMap<u16, std::collections::BTreeSet<InputId>>;

fn acquire(owners: &mut Owners, owner: InputId, code: u16) -> bool {
    let holders = owners.entry(code).or_default();
    let first = holders.is_empty();
    holders.insert(owner) && first
}

fn relinquish(owners: &mut Owners, owner: InputId, code: u16) -> bool {
    let Some(holders) = owners.get_mut(&code) else { return false };
    if !holders.remove(&owner) {
        return false;
    }
    let last = holders.is_empty();
    if last {
        owners.remove(&code);
    }
    last
}

fn relinquish_all(owners: &mut Owners, owner: InputId) -> Vec<u16> {
    let held: Vec<u16> = owners.iter().filter(|(_, holders)| holders.contains(&owner)).map(|(code, _)| *code).collect();
    held.into_iter().filter(|code| relinquish(owners, owner, *code)).collect()
}

#[derive(Debug, Default)]
pub(crate) struct HeldInput {
    keys: Owners,
    buttons: Owners,
}

impl HeldInput {
    pub(crate) fn key(&mut self, owner: InputId, code: u16, down: bool) -> bool {
        if down { acquire(&mut self.keys, owner, code) } else { relinquish(&mut self.keys, owner, code) }
    }

    pub(crate) fn button(&mut self, owner: InputId, code: u16, down: bool) -> bool {
        if down { acquire(&mut self.buttons, owner, code) } else { relinquish(&mut self.buttons, owner, code) }
    }

    pub(crate) fn lose(&mut self, owner: InputId) -> Released {
        Released { keys: relinquish_all(&mut self.keys, owner), buttons: relinquish_all(&mut self.buttons, owner) }
    }

    pub(crate) fn release_all(&mut self) -> Released {
        Released {
            keys: std::mem::take(&mut self.keys).into_keys().collect(),
            buttons: std::mem::take(&mut self.buttons).into_keys().collect(),
        }
    }

    #[cfg(feature = "cua-qualification")]
    pub(crate) fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = u16> + '_ {
        self.keys.keys().copied()
    }
}

#[derive(Debug)]
pub(crate) struct SeatData {
    pub resource: wl_seat::WlSeat,
    pub keyboards: Vec<wl_keyboard::WlKeyboard>,
    pub pointers: Vec<wl_pointer::WlPointer>,
    pub keyboard_focus: Option<wayland_server::backend::ObjectId>,
    pub released: bool,
}

impl SeatData {
    pub(crate) fn new(resource: wl_seat::WlSeat) -> Self {
        Self { resource, keyboards: Vec::new(), pointers: Vec::new(), keyboard_focus: None, released: false }
    }

    /// Whether any object of this binding is left. Keyboards and pointers outlive the seat they came from.
    pub(crate) fn in_use(&self) -> bool {
        !self.released || !self.keyboards.is_empty() || !self.pointers.is_empty()
    }
}

/// Which lights of a keyboard are on.
#[cfg(feature = "physical")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Lights {
    pub caps_lock: bool,
    pub num_lock: bool,
}

pub(crate) struct Keyboard {
    machine: kbvm::state_machine::StateMachine,
    state: kbvm::state_machine::State,
    components: kbvm::Components,
    lookup: kbvm::lookup::LookupTable,
    pub keymap: File,
    pub keymap_size: u32,
}

const EMBEDDED_KEYMAP: &str = include_str!("../data/us.xkb");
const SYSTEM_XKB_ROOT: &str = "/usr/share/X11/xkb";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeymapSource {
    RulesOverride,
    RulesSystem,
    Embedded,
}

impl KeymapSource {
    fn describe(self) -> &'static str {
        match self {
            Self::RulesOverride => "xkb rules (TINYLAND_XKB_ROOT)",
            Self::RulesSystem => "xkb rules (system)",
            Self::Embedded => "embedded us keymap",
        }
    }
}

fn system_rules_present() -> bool {
    let root = std::env::var_os("XKB_CONFIG_ROOT").unwrap_or_else(|| SYSTEM_XKB_ROOT.into());
    let extra = std::env::var_os("XKB_CONFIG_EXTRA_PATH").unwrap_or_else(|| "/etc/xkb".into());
    [root, extra].iter().any(|dir| std::path::Path::new(dir).join("rules/evdev").exists())
}

fn keymap_from_rules(context: &kbvm::xkb::Context) -> Result<kbvm::xkb::Keymap, String> {
    let groups = [kbvm::xkb::rmlvo::Group { layout: "us", variant: "" }];
    let keymap = context.keymap_from_names(
        kbvm::xkb::diagnostic::WriteToLog,
        Some("evdev"),
        Some("pc105"),
        Some(&groups),
        Some(&[]),
    );
    if keymap.keys().count() == 0 {
        return Err(format!(
            "compile US XKB keymap from rules (override={:?}, system-rules-present={})",
            std::env::var_os("TINYLAND_XKB_ROOT").or_else(|| std::env::var_os("XKB_CONFIG_ROOT")),
            system_rules_present(),
        ));
    }
    Ok(keymap)
}

/// Refuses a keymap that cannot type. A symbols file without the letters leaves one that has all its keys.
fn checked_letters(keymap: kbvm::xkb::Keymap) -> Result<kbvm::xkb::Keymap, String> {
    let lookup = keymap.to_builder().build_lookup_table();
    let state = kbvm::Components::default();
    let types = |code: &u32| lookup.lookup(state.group, state.mods, kbvm::Keycode::from_evdev(*code)).into_iter().any(|entry| entry.char().is_some_and(char::is_alphanumeric));
    let count = (1..128).filter(types).count();
    if count < 26 { return Err(format!("only {count} keys of the keymap from the rules type a letter or a digit")); }
    Ok(keymap)
}

fn keymap_embedded(context: &kbvm::xkb::Context) -> Result<kbvm::xkb::Keymap, String> {
    context
        .keymap_from_bytes(kbvm::xkb::diagnostic::WriteToLog, None, EMBEDDED_KEYMAP)
        .map_err(|e| format!("parse embedded US keymap: {e}"))
}

fn xkb_context() -> Result<(kbvm::xkb::Context, KeymapSource), String> {
    let mut builder = kbvm::xkb::Context::builder();
    let source = if let Some(root) = std::env::var_os("TINYLAND_XKB_ROOT") {
        let path = std::path::PathBuf::from(&root);
        if !path.exists() {
            return Err(format!("TINYLAND_XKB_ROOT {} missing", path.display()));
        }
        builder.prepend_path(&path);
        KeymapSource::RulesOverride
    } else if system_rules_present() {
        KeymapSource::RulesSystem
    } else {
        KeymapSource::Embedded
    };
    Ok((builder.build(), source))
}

/// A sealed file with the text of a keymap for clients, and its size.
fn keymap_file(keymap: &kbvm::xkb::Keymap) -> Result<(File, u32), String> {
    let mut bytes = format!("{}\n", keymap.format()).into_bytes();
    bytes.push(0);
    let mut file = File::from(rustix::fs::memfd_create("tinyland-keymap", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)
        .map_err(|e| format!("keymap memfd: {e}"))?);
    file.write_all(&bytes).map_err(|e| format!("keymap write: {e}"))?;
    // Every client gets this very file. The plain write seal would also refuse old clients that map it shared to read it.
    let seals = SealFlags::SHRINK | SealFlags::GROW | SealFlags::FUTURE_WRITE | SealFlags::SEAL;
    if let Err(error) = rustix::fs::fcntl_add_seals(&file, seals) { eprintln!("TINYLAND_KEYMAP_UNSEALED {error}"); }
    Ok((file, bytes.len() as u32))
}

/// Checks the text of a client's keymap, and puts in what it includes, which other clients may not have.
#[cfg(feature = "cua-qualification")]
pub(crate) fn resolve_keymap(text: &[u8]) -> Result<(File, u32), String> {
    let (context, _) = xkb_context()?;
    let keymap = context.keymap_from_bytes(kbvm::xkb::diagnostic::WriteToLog, None, text).map_err(|error| error.to_string())?;
    keymap_file(&keymap)
}

impl Keyboard {
    pub(crate) fn new() -> Result<Self, String> {
        let (context, source) = xkb_context()?;
        let (keymap, source) = match source {
            KeymapSource::Embedded => (keymap_embedded(&context)?, source),
            KeymapSource::RulesOverride => (keymap_from_rules(&context)?, source),
            // One wrong file of the system's must not leave a machine without a session, or with one that nobody can unlock.
            KeymapSource::RulesSystem => match keymap_from_rules(&context).and_then(checked_letters) {
                Ok(keymap) => (keymap, source),
                Err(error) => {
                    eprintln!("TINYLAND_KEYMAP_FAILED {error}");
                    (keymap_embedded(&context)?, KeymapSource::Embedded)
                }
            },
        };
        eprintln!("tinyland keymap source: {}", source.describe());
        let (file, size) = keymap_file(&keymap)?;
        let agent = keymap.to_builder();
        let machine = agent.build_state_machine();
        let lookup = agent.build_lookup_table();
        let state = machine.create_state();
        Ok(Self { machine, state, components: kbvm::Components::default(), lookup, keymap: file, keymap_size: size })
    }

    pub(crate) fn update(&mut self, code: u16, down: bool) -> [u32; 4] {
        let key = kbvm::Keycode::from_evdev(u32::from(code));
        let direction = if down {
            kbvm::state_machine::Direction::Down
        } else {
            kbvm::state_machine::Direction::Up
        };
        let mut events = Vec::new();
        self.machine.handle_key(&mut self.state, &mut events, key, direction);
        for event in events {
            self.components.apply_event(event);
        }
        self.modifiers()
    }

    pub(crate) fn modifiers(&self) -> [u32; 4] {
        [self.components.mods_pressed.0, self.components.mods_latched.0, self.components.mods_locked.0, self.components.group.0]
    }

    #[cfg(feature = "physical")]
    pub(crate) fn lights(&self) -> Lights {
        let locked = self.components.mods_locked;
        let on = |modifier| locked & modifier != kbvm::ModifierMask::NONE;
        // Every keymap from the rules has Num Lock on the second modifier.
        Lights { caps_lock: on(kbvm::ModifierMask::LOCK), num_lock: on(kbvm::ModifierMask::MOD2) }
    }

    /// The text a key gives with the modifiers now held.
    pub(crate) fn key_utf8(&self, xkb_code: u32) -> String {
        let evdev = xkb_code.saturating_sub(8);
        let key = kbvm::Keycode::from_evdev(evdev);
        self.lookup.lookup(self.components.group, self.components.mods, key).into_iter().flat_map(|p| p.char()).collect()
    }

    pub(crate) fn reset_stuck(&mut self) -> [u32; 4] {
        self.state = self.machine.create_state();
        self.components = kbvm::Components::default();
        self.modifiers()
    }
}

pub(crate) const BTN_LEFT: u16 = 0x110;
pub(crate) const BTN_RIGHT: u16 = 0x111;
pub(crate) const BTN_MIDDLE: u16 = 0x112;
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Motion {
    Absolute { x: f64, y: f64 },
    Relative { dx: f64, dy: f64 },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PointerFrame {
    pub motion: Option<Motion>,
    pub buttons: Vec<(u16, bool)>,
    pub wheel: (i32, i32),
}

impl PointerFrame {
    pub(crate) fn is_empty(&self) -> bool {
        self.motion.is_none() && self.buttons.is_empty() && self.wheel == (0, 0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum InputEvent {
    Key { code: u16, down: bool },
    Pointer(PointerFrame),
    Touchpad(Timestamp, TouchpadInput),
}

/// What a touchpad tells the engine, in order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TouchpadInput {
    /// The device was opened; its events follow.
    Attached(DeviceInfo),
    Event(RawEvent),
    /// The device's state when it was opened, or after it lost events.
    Resync(Box<Snapshot>),
}

/// The current time on the clock that stamps touchpad and keyboard events in a desktop session.
pub(crate) fn monotonic_now() -> SystemTime {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    SystemTime::UNIX_EPOCH + Duration::new(now.tv_sec.unsigned_abs(), now.tv_nsec as u32)
}

/// A monotonic device time as the gesture engine counts it.
pub(crate) fn engine_time(time: SystemTime) -> Timestamp {
    let since = time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    Timestamp::from_micros(u64::try_from(since.as_micros()).unwrap_or(u64::MAX))
}

/// Left and right Shift, Ctrl, Alt and Super.
const MODIFIER_KEYS: [u16; 8] = [42, 54, 29, 97, 56, 100, 125, 126];

pub(crate) fn is_modifier(code: u16) -> bool {
    MODIFIER_KEYS.contains(&code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::KeyCode;

    #[test]
    fn modifier_keys_have_their_evdev_codes() {
        let modifiers = [
            KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_RIGHTSHIFT, KeyCode::KEY_LEFTCTRL, KeyCode::KEY_RIGHTCTRL,
            KeyCode::KEY_LEFTALT, KeyCode::KEY_RIGHTALT, KeyCode::KEY_LEFTMETA, KeyCode::KEY_RIGHTMETA,
        ];
        assert_eq!(MODIFIER_KEYS.map(KeyCode), modifiers);
    }

    #[test]
    fn a_client_cannot_change_the_keymap_that_all_of_them_read() {
        use std::os::unix::fs::FileExt;
        let keyboard = Keyboard::new().unwrap();
        // A client gets a copy of the descriptor.
        let received = keyboard.keymap.try_clone().unwrap();
        assert!(received.write_at(b"x", 0).is_err());
        assert!(received.set_len(0).is_err());
        assert!(received.set_len(u64::from(keyboard.keymap_size) + 1).is_err());
        let mut text = vec![0; keyboard.keymap_size as usize];
        received.read_exact_at(&mut text, 0).unwrap();
        let text = std::ffi::CStr::from_bytes_with_nul(&text).unwrap();
        assert!(text.to_str().unwrap().contains("xkb_keymap"), "it can still be read");
    }

    #[test]
    fn embedded_keymap_maps_evdev_codes_to_keysyms() {
        let context = kbvm::xkb::Context::builder().build();
        let keymap = keymap_embedded(&context).unwrap();
        let builder = keymap.to_builder();
        let lookup = builder.build_lookup_table();
        let machine = builder.build_state_machine();
        let mut state = machine.create_state();
        let mut components = kbvm::Components::default();
        let syms = |components: &kbvm::Components, code: KeyCode| -> Vec<kbvm::Keysym> {
            lookup
                .lookup(components.group, components.mods, kbvm::Keycode::from_evdev(u32::from(code.code())))
                .into_iter()
                .map(|p| p.keysym())
                .collect()
        };
        assert_eq!(syms(&components, KeyCode::KEY_A), [kbvm::syms::a]);
        assert_eq!(syms(&components, KeyCode::KEY_SEMICOLON), [kbvm::syms::semicolon]);
        let mut events = Vec::new();
        machine.handle_key(&mut state, &mut events, kbvm::Keycode::from_evdev(u32::from(KeyCode::KEY_LEFTSHIFT.code())), kbvm::state_machine::Direction::Down);
        for event in events {
            components.apply_event(event);
        }
        assert_eq!(syms(&components, KeyCode::KEY_1), [kbvm::syms::exclam]);
        assert_eq!(syms(&components, KeyCode::KEY_SEMICOLON), [kbvm::syms::colon]);
    }

    #[test]
    fn embedded_keymap_matches_the_rules() {
        let context = kbvm::xkb::Context::builder().build();
        let from_rules = keymap_from_rules(&context).unwrap();
        let embedded = keymap_embedded(&context).unwrap();
        assert_eq!(
            embedded.format().to_string(),
            from_rules.format().to_string(),
            "data/us.xkb drifted from xkeyboard-config; run harness/regenerate-keymap.sh"
        );
    }

    #[test]
    #[ignore = "writes data/us.xkb; run through harness/regenerate-keymap.sh"]
    fn regenerate_embedded_keymap() {
        let out = std::env::var_os("TINYLAND_KEYMAP_OUT").expect("TINYLAND_KEYMAP_OUT");
        let context = kbvm::xkb::Context::builder().build();
        let keymap = keymap_from_rules(&context).unwrap();
        std::fs::write(out, format!("{}\n", keymap.format())).unwrap();
    }

    #[test]
    fn shift_changes_text_and_releases_its_modifier() {
        let mut keyboard = Keyboard::new().unwrap();
        let a = KeyCode::KEY_A.code() as u32 + 8;
        assert_eq!(keyboard.key_utf8(a), "a");
        assert_ne!(keyboard.update(KeyCode::KEY_LEFTSHIFT.code(), true)[0], 0);
        assert_eq!(keyboard.key_utf8(a), "A");
        assert_eq!(keyboard.update(KeyCode::KEY_LEFTSHIFT.code(), false)[0], 0);
        assert_eq!(keyboard.key_utf8(a), "a");
    }

    #[test]
    fn shifted_punctuation_produces_the_us_symbols() {
        let mut keyboard = Keyboard::new().unwrap();
        let cases = [
            (KeyCode::KEY_1, "1", "!"),
            (KeyCode::KEY_SEMICOLON, ";", ":"),
            (KeyCode::KEY_APOSTROPHE, "'", "\""),
            (KeyCode::KEY_MINUS, "-", "_"),
            (KeyCode::KEY_EQUAL, "=", "+"),
            (KeyCode::KEY_DOT, ".", ">"),
            (KeyCode::KEY_SLASH, "/", "?"),
        ];
        for (key, plain, shifted) in cases {
            let code = key.code() as u32 + 8;
            assert_eq!(keyboard.key_utf8(code), plain);
            keyboard.update(KeyCode::KEY_RIGHTSHIFT.code(), true);
            assert_eq!(keyboard.key_utf8(code), shifted, "{key:?}");
            keyboard.update(KeyCode::KEY_RIGHTSHIFT.code(), false);
        }
    }

    #[test]
    fn modifier_chords_keep_each_held_modifier_until_its_own_release() {
        let mut keyboard = Keyboard::new().unwrap();
        let ctrl = keyboard.update(KeyCode::KEY_LEFTCTRL.code(), true)[0];
        let ctrl_shift = keyboard.update(KeyCode::KEY_LEFTSHIFT.code(), true)[0];
        let ctrl_shift_alt = keyboard.update(KeyCode::KEY_LEFTALT.code(), true)[0];
        assert_ne!(ctrl, 0);
        assert_eq!(ctrl_shift & ctrl, ctrl);
        assert_ne!(ctrl_shift, ctrl);
        assert_eq!(ctrl_shift_alt & ctrl_shift, ctrl_shift);
        assert_ne!(ctrl_shift_alt, ctrl_shift);
        assert_eq!(keyboard.update(KeyCode::KEY_LEFTSHIFT.code(), false)[0], ctrl_shift_alt & !(ctrl_shift & !ctrl));
        keyboard.update(KeyCode::KEY_LEFTALT.code(), false);
        assert_eq!(keyboard.update(KeyCode::KEY_LEFTCTRL.code(), false)[0], 0);
    }

    #[test]
    fn reset_clears_depressed_modifiers_for_resume() {
        let mut keyboard = Keyboard::new().unwrap();
        assert_ne!(keyboard.update(KeyCode::KEY_LEFTSHIFT.code(), true)[0], 0);
        assert_eq!(keyboard.reset_stuck(), [0, 0, 0, 0]);
    }
}
