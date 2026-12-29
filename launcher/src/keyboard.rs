use kbvm::lookup::LookupTable;
use kbvm::{syms, GroupIndex, Keycode, ModifierMask};
use std::fs::File;
use std::time::{Duration, Instant};
use wayland_client_core::keyboard::{read_keymap, repeat_pace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Character(char),
    Erase,
    Up,
    Down,
    Left,
    Right,
    Tab,
    PageUp,
    PageDown,
    First,
    Last,
    Start,
    Close,
}

struct Repeat {
    key: u32,
    press: Press,
    next: Instant,
}

/// Turns the keyboard events of the compositor into what they mean here.
#[derive(Default)]
pub struct Keyboard {
    table: Option<LookupTable>,
    group: GroupIndex,
    modifiers: ModifierMask,
    /// The delay before a held key repeats, and the time between repeats.
    pace: Option<(Duration, Duration)>,
    repeat: Option<Repeat>,
}

impl Keyboard {
    pub fn set_keymap(&mut self, file: &File, size: u32) -> Result<(), String> {
        self.release_all();
        self.table = None;
        self.table = Some(read_keymap(file, size).map_err(|error| format!("load the keymap: {error}"))?);
        Ok(())
    }

    pub fn set_modifiers(&mut self, modifiers: u32, group: u32) {
        self.modifiers = ModifierMask(modifiers);
        self.group = GroupIndex(group);
    }

    pub fn set_pace(&mut self, rate: i32, delay: i32) {
        self.pace = repeat_pace(rate, delay);
        self.repeat = None;
    }

    pub fn press(&mut self, key: u32, now: Instant) -> Option<Press> {
        self.repeat = None;
        let table = self.table.as_ref()?;
        let code = Keycode::from_evdev(key);
        let press = self.meaning(table, code)?;
        if let Some((delay, _)) = self.pace.filter(|_| table.repeats(code) && !matches!(press, Press::Start | Press::Close | Press::Tab)) {
            self.repeat = Some(Repeat { key, press, next: now + delay });
        }
        Some(press)
    }

    fn meaning(&self, table: &LookupTable, code: Keycode) -> Option<Press> {
        let found = table.lookup(self.group, self.modifiers, code).into_iter().next()?;
        let symbol = found.keysym();
        for (symbols, press) in [
            ([syms::Return, syms::KP_Enter], Press::Start),
            ([syms::Escape; 2], Press::Close),
            ([syms::BackSpace; 2], Press::Erase),
            ([syms::Up, syms::KP_Up], Press::Up),
            ([syms::Down, syms::KP_Down], Press::Down),
            ([syms::Left, syms::KP_Left], Press::Left),
            ([syms::Right, syms::KP_Right], Press::Right),
            ([syms::Tab; 2], Press::Tab),
            ([syms::Prior, syms::KP_Prior], Press::PageUp),
            ([syms::Next, syms::KP_Next], Press::PageDown),
            ([syms::Home, syms::KP_Home], Press::First),
            ([syms::End, syms::KP_End], Press::Last),
        ] {
            if symbols.contains(&symbol) {
                return Some(press);
            }
        }
        let shortcut = ModifierMask::CONTROL | ModifierMask::MOD1 | ModifierMask::MOD4;
        if self.modifiers & shortcut != ModifierMask::default() {
            return None;
        }
        found.char().filter(|character| !character.is_control()).map(Press::Character)
    }

    pub fn release(&mut self, key: u32) {
        if self.repeat.as_ref().is_some_and(|repeat| repeat.key == key) {
            self.repeat = None;
        }
    }

    pub fn release_all(&mut self) {
        self.repeat = None;
    }

    pub fn next_repeat(&self) -> Option<Instant> {
        self.repeat.as_ref().map(|repeat| repeat.next)
    }

    /// The held key, when it is time for it to act again.
    pub fn repeated(&mut self, now: Instant) -> Option<Press> {
        let (_, interval) = self.pace?;
        let repeat = self.repeat.as_mut().filter(|repeat| repeat.next <= now)?;
        repeat.next = now + interval;
        Some(repeat.press)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Seek, Write};

    const LEFT_SHIFT: u32 = 1;
    const CONTROL: u32 = 4;

    fn keyboard() -> Keyboard {
        let mut keyboard = Keyboard::default();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(include_bytes!("../../tinyland/data/us.xkb")).unwrap();
        file.write_all(b"\0\0").unwrap();
        let size = file.stream_position().unwrap();
        keyboard.set_keymap(&file, size as u32).unwrap();
        assert_eq!(file.stream_position().unwrap(), size);
        keyboard.set_pace(25, 600);
        keyboard
    }

    #[test]
    fn keys_mean_what_the_keymap_says() {
        let mut keyboard = keyboard();
        let now = Instant::now();
        for (key, press) in [(30, Press::Character('a')), (28, Press::Start), (96, Press::Start), (1, Press::Close), (14, Press::Erase), (103, Press::Up), (108, Press::Down), (104, Press::PageUp), (109, Press::PageDown), (102, Press::First), (107, Press::Last)] {
            assert_eq!(keyboard.press(key, now), Some(press));
        }
        keyboard.set_modifiers(LEFT_SHIFT, 0);
        assert_eq!(keyboard.press(30, now), Some(Press::Character('A')));
        keyboard.set_modifiers(CONTROL, 0);
        assert_eq!(keyboard.press(30, now), None);
        assert_eq!(keyboard.press(42, now), None);
    }

    #[test]
    fn horizontal_arrows_and_tab_use_the_session_keymap() {
        let mut keyboard = keyboard();
        for (key, expected) in [(105, Press::Left), (106, Press::Right), (15, Press::Tab)] {
            assert_eq!(keyboard.press(key, Instant::now()), Some(expected));
        }
        assert!(keyboard.next_repeat().is_none());
    }

    #[test]
    fn a_held_key_repeats_until_it_is_released() {
        let mut keyboard = keyboard();
        let start = Instant::now();
        let after = |milliseconds| start + Duration::from_millis(milliseconds);
        keyboard.press(30, start);
        assert_eq!(keyboard.repeated(after(599)), None);
        assert_eq!(keyboard.repeated(after(600)), Some(Press::Character('a')));
        assert_eq!(keyboard.repeated(after(639)), None);
        assert_eq!(keyboard.repeated(after(640)), Some(Press::Character('a')));
        keyboard.release(31);
        assert!(keyboard.next_repeat().is_some());
        keyboard.release(30);
        assert_eq!((keyboard.next_repeat(), keyboard.repeated(after(9000))), (None, None));
        keyboard.press(28, start);
        assert_eq!(keyboard.next_repeat(), None, "a held Enter starts one program");
    }

    #[test]
    fn a_bad_keymap_is_an_error_and_cancels_held_keys() {
        let mut keyboard = keyboard();
        let now = Instant::now();
        keyboard.press(30, now);
        assert!(keyboard.next_repeat().is_some());
        let mut file = tempfile::tempfile().unwrap();
        let invalid = b"xkb_keymap {";
        file.write_all(invalid).unwrap();
        assert!(keyboard.set_keymap(&file, invalid.len() as u32).is_err());
        assert_eq!(keyboard.next_repeat(), None);
        assert_eq!(keyboard.press(30, now), None);
    }

    #[test]
    fn keymap_size_is_bounded_before_reading() {
        let file = tempfile::tempfile().unwrap();
        let limit = 4 * 1024 * 1024;
        assert_eq!(read_keymap(&file, limit + 1).err().unwrap().kind(), ErrorKind::InvalidData);
        assert_eq!(read_keymap(&file, limit).err().unwrap().kind(), ErrorKind::UnexpectedEof);
    }
}
