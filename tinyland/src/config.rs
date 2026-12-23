use crate::layout::{Arrangement, Reserved, Step, Style, Swap, WindowId, MAX_MASTER_COUNT, MAX_MASTER_PERCENT, MIN_MASTER_PERCENT, WORKSPACES};
use crate::shell::MAX_LABEL_BYTES;
use crate::touchpad::{self, ThreeFingers};
use evdev::KeyCode;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_GAP: i32 = 256;
const MAX_BORDER: i32 = 64;
const MAX_BAR_HEIGHT: i32 = 256;
const MAX_LOCK_AFTER: i32 = 24 * 60 * 60;

const SHIFT: u32 = 0x01;
const CTRL: u32 = 0x04;
const ALT: u32 = 0x08;
const SUPER: u32 = 0x40;
const BINDABLE: u32 = SHIFT | CTRL | ALT | SUPER;

/// One thing a key binding or a control request can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Spawn(Vec<String>),
    Close,
    Focus(Step),
    FocusWindow(WindowId),
    Swap(Swap),
    ResizeMaster(i32),
    MasterCount(i32),
    Arrange(Arrangement),
    ToggleFloating,
    ToggleFullscreen,
    Workspace(usize),
    MoveToWorkspace(usize),
    Screenshot(Shot),
    Lock,
    Exit,
}

/// The program that draws a strip along one side of the output, and the window by which it is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bar {
    pub app_id: String,
    pub reserved: Reserved,
    pub command: Vec<String>,
}

impl Bar {
    fn parse(words: &[String]) -> Result<Self, String> {
        let [id, edge, height, command @ ..] = words else {
            return Err("bar needs an app ID, top or bottom, a height and a command".into());
        };
        let height = number(height, 1, MAX_BAR_HEIGHT)?;
        let reserved = match edge.as_str() {
            "top" => Reserved { top: height, bottom: 0 },
            "bottom" => Reserved { top: 0, bottom: height },
            _ => return Err(format!("unknown edge '{edge}': expected top or bottom")),
        };
        if command.first().is_none_or(String::is_empty) {
            return Err("bar needs a command".into());
        }
        Ok(Bar { app_id: app_id(id)?, reserved, command: command.to_vec() })
    }
}

/// What a screenshot shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shot {
    Output,
    Window,
}

impl Action {
    pub(crate) fn parse(words: &[String]) -> Result<Self, String> {
        let (name, arguments) = words.split_first().ok_or("missing action")?;
        if name == "spawn" {
            return match arguments.first() {
                Some(program) if !program.is_empty() => Ok(Action::Spawn(arguments.to_vec())),
                _ => Err("spawn needs a command".into()),
            };
        }
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let action = match (name.as_str(), arguments.as_slice()) {
            ("close", []) => Action::Close,
            ("focus", ["next"]) => Action::Focus(Step::Next),
            ("focus", ["prev"]) => Action::Focus(Step::Previous),
            ("focus", ["window", id]) => Action::FocusWindow(id.parse().map_err(|_| format!("invalid window '{id}'"))?),
            ("swap", ["next"]) => Action::Swap(Swap::Step(Step::Next)),
            ("swap", ["prev"]) => Action::Swap(Swap::Step(Step::Previous)),
            ("swap", ["master"]) => Action::Swap(Swap::Master),
            ("resize-master", [change]) => Action::ResizeMaster(number(change, -100, 100)?),
            ("master-count", [change]) => Action::MasterCount(number(change, -MAX_MASTER_COUNT, MAX_MASTER_COUNT)?),
            ("layout", [name]) => Action::Arrange(arrangement(name)?),
            ("toggle-floating", []) => Action::ToggleFloating,
            ("toggle-fullscreen", []) => Action::ToggleFullscreen,
            ("workspace", [name]) => Action::Workspace(workspace(name)?),
            ("move-to-workspace", [name]) => Action::MoveToWorkspace(workspace(name)?),
            ("screenshot", ["output"]) => Action::Screenshot(Shot::Output),
            ("screenshot", ["window"]) => Action::Screenshot(Shot::Window),
            ("lock", []) => Action::Lock,
            ("exit", []) => Action::Exit,
            _ => return Err(format!("unknown action '{}'", words.join(" "))),
        };
        Ok(action)
    }
}

fn number(text: &str, min: i32, max: i32) -> Result<i32, String> {
    text.parse().ok().filter(|value| (min..=max).contains(value)).ok_or_else(|| format!("expected a number from {min} to {max}, not '{text}'"))
}

fn arrangement(name: &str) -> Result<Arrangement, String> {
    Arrangement::from_name(name).ok_or_else(|| format!("unknown layout '{name}': expected tile, monocle or floating"))
}

fn workspace(name: &str) -> Result<usize, String> {
    number(name, 1, WORKSPACES as i32).map(|number| number as usize - 1)
}

fn color(text: &str) -> Result<[u8; 3], String> {
    let value = u32::from_str_radix(text, 16).ok().filter(|_| text.len() == 6 && text.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let [_, red, green, blue] = value.ok_or_else(|| format!("expected a color as RRGGBB, not '{text}'"))?.to_be_bytes();
    Ok([blue, green, red])
}

fn modifier(name: &str) -> Option<u32> {
    match name {
        "shift" => Some(SHIFT),
        "ctrl" => Some(CTRL),
        "alt" => Some(ALT),
        "super" => Some(SUPER),
        _ => None,
    }
}

fn three_fingers(name: &str) -> Result<ThreeFingers, String> {
    match name {
        "swipe" => Ok(ThreeFingers::Swipe),
        "drag" => Ok(ThreeFingers::Drag),
        _ => Err(format!("unknown three-finger gesture '{name}': expected swipe or drag")),
    }
}

fn yes(text: &str) -> Result<bool, String> {
    match text {
        "yes" => Ok(true),
        "no" => Ok(false),
        _ => Err(format!("expected yes or no, not '{text}'")),
    }
}

fn chord(text: &str) -> Result<(u32, u16), String> {
    let mut names: Vec<String> = text.split('+').map(str::to_ascii_lowercase).collect();
    let key = names.pop().filter(|key| !key.is_empty()).ok_or_else(|| format!("missing key in '{text}'"))?;
    let mut modifiers = 0;
    for name in &names {
        let bit = modifier(name).ok_or_else(|| format!("unknown modifier '{name}': expected super, alt, ctrl or shift"))?;
        if modifiers & bit != 0 {
            return Err(format!("modifier '{name}' is repeated"));
        }
        modifiers |= bit;
    }
    let code: KeyCode = format!("KEY_{}", key.to_ascii_uppercase()).parse().map_err(|_| format!("unknown key '{key}'"))?;
    if crate::input::is_modifier(code.code()) {
        return Err(format!("'{key}' is a modifier and cannot be bound"));
    }
    Ok((modifiers, code.code()))
}

fn app_id(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > MAX_LABEL_BYTES {
        return Err(format!("expected an app ID of 1 to {MAX_LABEL_BYTES} bytes"));
    }
    Ok(value.to_string())
}

fn words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() && !rest.starts_with('#') {
        let end = if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"').ok_or("unterminated quote")?;
            words.push(quoted[..end].to_string());
            end + 2
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            words.push(rest[..end].to_string());
            end
        };
        if !rest[end..].is_empty() && !rest[end..].starts_with(char::is_whitespace) {
            return Err("expected a space after a quoted word".into());
        }
        rest = rest[end..].trim_start();
    }
    Ok(words)
}

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopConfig {
    pub(crate) style: Style,
    pub(crate) focused_border: [u8; 3],
    pub(crate) normal_border: [u8; 3],
    pub(crate) pointer_modifier: Option<u32>,
    pub(crate) touchpad: touchpad::Config,
    /// The program and arguments that decide whether a password unlocks the session.
    pub(crate) unlock_check: Vec<String>,
    pub(crate) lock_after: Option<Duration>,
    pub(crate) lock_at_start: bool,
    /// The app ID of the window that floats and closes when it loses the focus.
    pub(crate) launcher: Option<String>,
    pub(crate) bar: Option<Bar>,
    bindings: Vec<((u32, u16), Action)>,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        DesktopConfig {
            style: Style { gap: 8, border: 2, ..Style::default() },
            focused_border: [0xc1, 0xa1, 0x81],
            normal_border: [0x52, 0x42, 0x3b],
            pointer_modifier: None,
            touchpad: touchpad::Config::default(),
            unlock_check: Vec::new(),
            lock_after: None,
            lock_at_start: false,
            launcher: None,
            bar: None,
            bindings: Vec::new(),
        }
    }
}

impl DesktopConfig {
    /// Reads the files in order. What a later one sets or binds replaces what an earlier one did.
    pub fn load(paths: &[PathBuf]) -> Result<Self, String> {
        let mut config = Self::default();
        for path in paths {
            config.add(&Self::read(path)?).map_err(|(line, message)| format!("{}:{line}: {message}", path.display()))?;
        }
        Ok(config)
    }

    fn read(path: &Path) -> Result<String, String> {
        let describe = |error: std::io::Error| format!("{}: {error}", path.display());
        let metadata = std::fs::metadata(path).map_err(describe)?;
        if !metadata.is_file() {
            return Err(format!("{}: not a regular file", path.display()));
        }
        if metadata.len() > MAX_CONFIG_BYTES {
            return Err(format!("{}: larger than {MAX_CONFIG_BYTES} bytes", path.display()));
        }
        std::fs::read_to_string(path).map_err(describe)
    }

    #[cfg(test)]
    pub(crate) fn parse(text: &str) -> Result<Self, (usize, String)> {
        let mut config = Self::default();
        config.add(text)?;
        Ok(config)
    }

    fn add(&mut self, text: &str) -> Result<(), (usize, String)> {
        let mut seen = Vec::new();
        let replaceable = self.bindings.len();
        for (index, line) in text.lines().enumerate() {
            let words = words(line).map_err(|message| (index + 1, message))?;
            if !words.is_empty() {
                self.apply(&words, &mut seen, replaceable).map_err(|message| (index + 1, message))?;
            }
        }
        if self.unlock_check.is_empty() {
            for (name, set) in [("lock-after", self.lock_after.is_some()), ("lock-at-start", self.lock_at_start)] {
                if set {
                    return Err((text.lines().count(), format!("'{name}' needs an 'unlock-check'")));
                }
            }
        }
        Ok(())
    }

    fn apply(&mut self, words: &[String], seen: &mut Vec<String>, replaceable: usize) -> Result<(), String> {
        if words[0] == "bind" {
            let chord = chord(words.get(1).ok_or("bind needs a key and an action")?)?;
            if self.bindings[replaceable..].iter().any(|(bound, _)| *bound == chord) {
                return Err(format!("'{}' is already bound", words[1]));
            }
            self.bindings.push((chord, Action::parse(&words[2..])?));
            return Ok(());
        }
        if seen.contains(&words[0]) {
            return Err(format!("'{}' is set twice", words[0]));
        }
        if words[0] == "unlock-check" {
            if words.get(1).is_none_or(String::is_empty) {
                return Err("unlock-check needs a program".into());
            }
            self.unlock_check = words[1..].to_vec();
            seen.push(words[0].clone());
            return Ok(());
        }
        if words[0] == "bar" {
            self.bar = Some(Bar::parse(&words[1..])?);
            seen.push(words[0].clone());
            return Ok(());
        }
        let [name, value] = words else {
            return Err(format!("expected a setting and one value, not '{}'", words.join(" ")));
        };
        match name.as_str() {
            "gap" => self.style.gap = number(value, 0, MAX_GAP)?,
            "border" => self.style.border = number(value, 0, MAX_BORDER)?,
            "layout" => self.style.arrangement = arrangement(value)?,
            "master-percent" => self.style.master_percent = number(value, MIN_MASTER_PERCENT, MAX_MASTER_PERCENT)?,
            "master-count" => self.style.master_count = number(value, 1, MAX_MASTER_COUNT)?,
            "focused-border" => self.focused_border = color(value)?,
            "normal-border" => self.normal_border = color(value)?,
            "pointer-modifier" => self.pointer_modifier = Some(modifier(value).ok_or_else(|| format!("unknown modifier '{value}': expected super, alt, ctrl or shift"))?),
            "three-fingers" => self.touchpad.three_fingers = three_fingers(value)?,
            "lock-after" => self.lock_after = Some(Duration::from_secs(number(value, 1, MAX_LOCK_AFTER)? as u64)),
            "launcher" => self.launcher = Some(app_id(value)?),
            "lock-at-start" => self.lock_at_start = yes(value)?,
            _ => return Err(format!("unknown setting '{name}'")),
        }
        seen.push(name.clone());
        Ok(())
    }

    pub(crate) fn binding(&self, depressed: u32, code: u16) -> Option<&Action> {
        let chord = (depressed & BINDABLE, code);
        self.bindings.iter().rev().find(|(bound, _)| *bound == chord).map(|(_, action)| action)
    }

    pub(crate) fn grabs_pointer(&self, depressed: u32) -> bool {
        self.pointer_modifier == Some(depressed & BINDABLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_example_binds_every_kind_of_action() {
        let config = DesktopConfig::parse(include_str!("../data/desktop.conf")).unwrap();
        let bound = |matches: fn(&Action) -> bool| config.bindings.iter().any(|(_, action)| matches(action));
        assert!(bound(|action| matches!(action, Action::Spawn(_))));
        assert!(bound(|action| *action == Action::Close));
        assert!(bound(|action| *action == Action::Exit));
        assert!(bound(|action| *action == Action::Lock));
        assert!(bound(|action| *action == Action::Screenshot(Shot::Output)));
        assert!(bound(|action| *action == Action::Screenshot(Shot::Window)));
        for index in 0..WORKSPACES {
            assert!(config.bindings.iter().any(|(_, action)| *action == Action::Workspace(index)));
            assert!(config.bindings.iter().any(|(_, action)| *action == Action::MoveToWorkspace(index)));
        }
        assert_eq!(config.pointer_modifier, Some(SUPER));
    }

    #[test]
    fn bindings_match_their_exact_modifiers_and_ignore_locks() {
        let config = DesktopConfig::parse("bind super+Enter spawn foot --title \"two words\" # comment\nbind super+shift+q close\n").unwrap();
        assert_eq!(config.binding(SUPER, 28), Some(&Action::Spawn(["foot", "--title", "two words"].map(String::from).to_vec())));
        assert_eq!(config.binding(SUPER | SHIFT, 16), Some(&Action::Close));
        assert_eq!(config.binding(SUPER | SHIFT | 0x12, 16), Some(&Action::Close), "caps and num lock do not matter");
        assert_eq!(config.binding(SUPER, 16), None);
        assert_eq!(config.binding(SUPER | SHIFT | CTRL, 16), None);
    }

    #[test]
    fn errors_name_the_line_and_the_problem() {
        for (text, line, message) in [
            ("gap 4\n\nbogus 1", 3, "unknown setting 'bogus'"),
            ("gap many", 1, "expected a number from 0 to 256"),
            ("gap 1\ngap 2", 2, "'gap' is set twice"),
            ("bind super+nokey close", 1, "unknown key 'nokey'"),
            ("bind hyper+q close", 1, "unknown modifier 'hyper'"),
            ("bind super+leftmeta close", 1, "is a modifier"),
            ("bind super+q", 1, "missing action"),
            ("bind super+q close now", 1, "unknown action 'close now'"),
            ("bind super+q spawn", 1, "spawn needs a command"),
            ("bind super+q workspace 10", 1, "expected a number from 1 to 9"),
            ("bind super+q close\nbind SUPER+Q exit", 2, "already bound"),
            ("bind super+q spawn \"foot", 1, "unterminated quote"),
            ("focused-border blue", 1, "RRGGBB"),
            ("focused-border #102030", 1, "one value"),
            ("border +12345678901", 1, "expected a number"),
            ("three-fingers pinch", 1, "expected swipe or drag"),
            ("unlock-check", 1, "needs a program"),
            ("unlock-check a\nunlock-check b", 2, "set twice"),
            ("lock-after 0\nunlock-check a", 1, "expected a number from 1"),
            ("gap 1\nlock-after 60", 2, "needs an 'unlock-check'"),
            ("lock-at-start yes", 1, "needs an 'unlock-check'"),
            ("launcher \"\"", 1, "expected an app ID"),
            ("lock-at-start maybe", 1, "expected yes or no"),
            ("bar status top", 1, "bar needs an app ID, top or bottom, a height and a command"),
            ("bar status top 24", 1, "bar needs a command"),
            ("bar status left 24 status", 1, "unknown edge 'left'"),
            ("bar status top 0 status", 1, "expected a number from 1 to 256"),
            ("bar \"\" top 24 status", 1, "expected an app ID"),
            ("bar a top 24 a\nbar b top 24 b", 2, "'bar' is set twice"),
        ] {
            let (at, found) = DesktopConfig::parse(text).unwrap_err();
            assert_eq!(at, line, "{text:?}");
            assert!(found.contains(message), "{text:?} reported {found:?}");
        }
    }

    #[test]
    fn a_later_file_replaces_what_an_earlier_one_set() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let shipped = write("shipped", "gap 4\nborder 1\nunlock-check a b\nbind super+q close\nbind super+w exit\n");
        let own = write("own", "gap 6\nlock-after 60\nbind super+q lock\n");
        let config = DesktopConfig::load(&[shipped.clone(), own.clone()]).unwrap();
        assert_eq!((config.style.gap, config.style.border, config.lock_after), (6, 1, Some(Duration::from_secs(60))));
        assert_eq!((config.binding(SUPER, 16), config.binding(SUPER, 17)), (Some(&Action::Lock), Some(&Action::Exit)));
        assert_eq!(DesktopConfig::load(&[shipped.clone(), write("empty", "")]), DesktopConfig::load(std::slice::from_ref(&shipped)));

        assert!(DesktopConfig::load(&[own, shipped.clone()]).unwrap_err().contains("own:3: 'lock-after' needs"));
        for (text, message) in [("gap 1\ngap 2", "bad:2: 'gap' is set twice"), ("bind super+q exit\nbind super+q lock", "bad:2: 'super+q' is already bound")] {
            let error = DesktopConfig::load(&[shipped.clone(), write("bad", text)]).unwrap_err();
            assert!(error.ends_with(message), "{error}");
        }
    }

    #[test]
    fn three_fingers_swipe_unless_they_are_set_to_drag() {
        let three_fingers = |text: &str| DesktopConfig::parse(text).unwrap().touchpad.three_fingers;
        assert_eq!(three_fingers(""), ThreeFingers::Swipe);
        assert_eq!(three_fingers(include_str!("../data/desktop.conf")), ThreeFingers::Swipe);
        assert_eq!(three_fingers("three-fingers drag"), ThreeFingers::Drag);
    }

    #[test]
    fn colors_are_kept_in_framebuffer_order() {
        assert_eq!(DesktopConfig::parse("focused-border 102030").unwrap().focused_border, [0x30, 0x20, 0x10]);
    }
}
