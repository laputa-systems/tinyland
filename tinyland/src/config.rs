use crate::layout::{Arrangement, Reserved, Step, Style, Swap, WindowId, MAX_MASTER_COUNT, MAX_MASTER_PERCENT, MIN_MASTER_PERCENT, WORKSPACES};
use crate::shell::MAX_LABEL_BYTES;
use crate::touchpad::{self, ThreeFingers};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_GAP: i32 = 256;
const MAX_BORDER: i32 = 64;
const MAX_BAR_HEIGHT: i32 = 256;
const MAX_LOCK_AFTER: i32 = 24 * 60 * 60;

/// How many problems of later files are kept and named. The rest is counted.
const MAX_PROBLEMS: usize = 16;
const MAX_PROBLEM_BYTES: usize = 200;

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
    ToggleLayout,
    PreviousView,
    Relative(Step),
    MoveRelative(Step),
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
            ("layout", ["toggle"]) => Action::ToggleLayout,
            ("workspace", ["previous"]) => Action::PreviousView,
            ("workspace", ["next"]) => Action::Relative(Step::Next),
            ("workspace", ["prev"]) => Action::Relative(Step::Previous),
            ("move-to-workspace", ["next"]) => Action::MoveRelative(Step::Next),
            ("move-to-workspace", ["prev"]) => Action::MoveRelative(Step::Previous),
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
    if name == "all" { return Ok(crate::layout::ALL); }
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
    let code = crate::keys::code(&key).ok_or_else(|| format!("unknown key '{key}'"))?;
    if crate::input::is_modifier(code) {
        return Err(format!("'{key}' is a modifier and cannot be bound"));
    }
    Ok((modifiers, code))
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

/// Whether a program could be started by this name.
fn runs(program: &str) -> bool {
    let runs = |path: &Path| path.is_file() && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok();
    if program.contains('/') {
        return runs(Path::new(program));
    }
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|directory| runs(&directory.join(program))))
}

/// Whether an `unlock-check` can work, as far as one can see without a password.
fn can_check(words: &[String]) -> Result<(), String> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let Some((program, arguments)) = words.split_first() else { return Err("needs a program".into()) };
    if !runs(program) {
        return Err(format!("'{program}' can't be run"));
    }
    // The program may only start the one that decides, as doas does. It may see files that Tinyland is not allowed to see.
    let missing = |word: &&String| word.starts_with('/') && std::fs::metadata(word).is_err_and(|error| matches!(error.kind(), NotFound | NotADirectory));
    arguments.iter().find(missing).map_or(Ok(()), |word| Err(format!("'{word}' doesn't exist")))
}

/// How many letters have to be added, left out or changed to turn one word into the other.
fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.bytes().enumerate() {
        let mut above_left = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.bytes().enumerate() {
            let changed = above_left + usize::from(x != y);
            above_left = row[j + 1];
            row[j + 1] = changed.min(above_left + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Whether a wrong line was probably meant to say something about locking.
fn is_about_locking(line: &[u8]) -> bool {
    let text = String::from_utf8_lossy(line);
    // Nobody can tell what this was, for example in a file of another encoding.
    let unreadable = |character: char| character == char::REPLACEMENT_CHARACTER || character.is_control();
    if text.split_whitespace().next().is_some_and(|name| name.contains(unreadable)) {
        return true;
    }
    let mut words = text
        .split_whitespace()
        .take_while(|word| !word.starts_with('#'))
        .flat_map(|word| word.split(['=', ':']))
        .map(|word| word.chars().filter(char::is_ascii_alphanumeric).map(|letter| letter.to_ascii_lowercase()).take(32).collect::<String>())
        .filter(|word| !word.is_empty())
        .peekable();
    words.peek().is_some_and(|first| first.starts_with("lock") || first.starts_with("unlock"))
        || words.any(|word| ["lockatstart", "lockafter", "unlockcheck"].iter().any(|name| distance(&word, name) <= 2))
}

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopConfig {
    pub(crate) style: Style,
    pub(crate) focused_border: [u8; 3],
    pub(crate) normal_border: [u8; 3],
    pub(crate) focus_follows_pointer: bool,
    pub(crate) pointer_modifier: Option<u32>,
    pub(crate) touchpad: touchpad::Config,
    /// The program and arguments that decide whether a password unlocks the session.
    pub(crate) unlock_check: Vec<String>,
    pub(crate) lock_after: Option<Duration>,
    pub(crate) lock_at_start: bool,
    /// The app ID of the window that floats and closes when it loses the focus.
    pub(crate) launcher: Option<String>,
    pub(crate) bar: Option<Bar>,
    bindings: Vec<((u32, u16), Option<Action>)>,
    /// What was wrong in later files and skipped, as far as it is kept, and how much more there was.
    pub(crate) problems: Vec<String>,
    pub(crate) more_problems: usize,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        DesktopConfig {
            style: Style { gap: 8, border: 2, ..Style::default() },
            focused_border: [0xc1, 0xa1, 0x81],
            normal_border: [0x52, 0x42, 0x3b],
            focus_follows_pointer: false,
            pointer_modifier: None,
            touchpad: touchpad::Config::default(),
            unlock_check: Vec::new(),
            lock_after: None,
            lock_at_start: false,
            launcher: None,
            bar: None,
            bindings: Vec::new(),
            problems: Vec::new(),
            more_problems: 0,
        }
    }
}

impl DesktopConfig {
    /// Reads the files in order. What a later one sets or binds replaces what an earlier one did.
    ///
    /// The first file has to be right. The later ones are those that people edit, perhaps on a machine where this session
    /// is the only way in, so what is wrong there is named and skipped.
    pub fn load(paths: &[PathBuf]) -> Result<Self, String> {
        let mut config = Self::default();
        let Some((first, later)) = paths.split_first() else { return Ok(config) };
        let text = String::from_utf8(Self::read(first)?).map_err(|_| format!("{}: not UTF-8", first.display()))?;
        config.add(&text).map_err(|(line, message)| format!("{}:{line}: {message}", first.display()))?;
        let mut lock = false;
        for path in later {
            lock |= config.add_later(path);
        }
        for problem in &config.problems {
            eprintln!("desktop configuration: {problem}");
        }
        if config.more_problems > 0 {
            eprintln!("desktop configuration: {} more lines are wrong", config.more_problems);
        }
        if lock && !config.lock_at_start {
            // The person may have asked for a lock that is not there now. A lock that nothing opens would shut them out.
            config.lock_at_start = can_check(&config.unlock_check).is_ok();
            let outcome = if config.lock_at_start { "starts locked" } else { "starts unlocked, as no unlock-check can work" };
            eprintln!("desktop configuration: what was skipped may be about locking, so the session {outcome}");
        }
        Ok(config)
    }

    /// Adds a file of which wrong lines are skipped. Returns whether one of them may have been about locking.
    fn add_later(&mut self, path: &Path) -> bool {
        if std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
            eprintln!("desktop configuration: {}: there is no such file, so it changes nothing", path.display());
            return false;
        }
        let bytes = match Self::read(path) {
            Ok(bytes) => bytes,
            Err(problem) => {
                self.skipped(problem);
                return true;
            }
        };
        let (mut seen, replaceable, mut lock) = (Vec::new(), self.bindings.len(), false);
        for (index, line) in bytes.split(|byte| *byte == b'\n').enumerate() {
            if let Err(message) = self.add_line(line, &mut seen, replaceable) {
                self.skipped(format!("{}:{}: {message}", path.display(), index + 1));
                lock |= is_about_locking(line);
            }
        }
        if let Err(message) = self.lock_can_open() {
            self.skipped(format!("{}: {message}", path.display()));
            (self.lock_after, self.lock_at_start) = (None, false);
        }
        lock
    }

    fn add_line(&mut self, line: &[u8], seen: &mut Vec<String>, replaceable: usize) -> Result<(), String> {
        let text = String::from_utf8_lossy(line);
        let words = words(&text)?;
        // Other bytes do no harm in a comment.
        if matches!(text, std::borrow::Cow::Owned(_)) && words.iter().any(|word| word.contains(char::REPLACEMENT_CHARACTER)) {
            return Err("not UTF-8".into());
        }
        match words.as_slice() {
            [] => Ok(()),
            // Otherwise a mistake in the name would show only when the session is locked for good.
            [name, check @ ..] if name == "unlock-check" && check.first().is_some_and(|program| !program.is_empty()) => {
                can_check(check).map_err(|problem| format!("unlock-check: {problem}"))?;
                self.apply(&words, seen, replaceable)
            }
            words => self.apply(words, seen, replaceable),
        }
    }

    fn skipped(&mut self, problem: String) {
        if self.problems.len() == MAX_PROBLEMS {
            self.more_problems += 1;
            return;
        }
        let mut problem: String = problem.chars().map(|character| if character.is_control() { ' ' } else { character }).collect();
        if problem.len() > MAX_PROBLEM_BYTES {
            problem.truncate(problem.floor_char_boundary(MAX_PROBLEM_BYTES));
            problem.push_str("...");
        }
        self.problems.push(problem);
    }

    /// The first problem and how many more there are.
    pub(crate) fn first_problem(&self) -> Option<String> {
        let first = self.problems.first()?;
        let more = self.problems.len() - 1 + self.more_problems;
        Some(if more > 0 { format!("{first} (and {more} more)") } else { first.clone() })
    }

    fn lock_can_open(&self) -> Result<(), String> {
        for (name, set) in [("lock-after", self.lock_after.is_some()), ("lock-at-start", self.lock_at_start)] {
            if set && self.unlock_check.is_empty() {
                return Err(format!("'{name}' needs an 'unlock-check'"));
            }
        }
        Ok(())
    }

    fn read(path: &Path) -> Result<Vec<u8>, String> {
        let describe = |error: std::io::Error| format!("{}: {error}", path.display());
        let metadata = std::fs::metadata(path).map_err(describe)?;
        if !metadata.is_file() {
            return Err(format!("{}: not a regular file", path.display()));
        }
        if metadata.len() > MAX_CONFIG_BYTES {
            return Err(format!("{}: larger than {MAX_CONFIG_BYTES} bytes", path.display()));
        }
        std::fs::read(path).map_err(describe)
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
        self.lock_can_open().map_err(|message| (text.lines().count(), message))
    }

    fn apply(&mut self, words: &[String], seen: &mut Vec<String>, replaceable: usize) -> Result<(), String> {
        if matches!(words[0].as_str(), "bind" | "unbind") {
            if words[0] == "unbind" && words.len() != 2 { return Err("unbind needs just a key".into()); }
            let chord = chord(words.get(1).ok_or("bind needs a key and an action")?)?;
            if self.bindings[replaceable..].iter().any(|(bound, _)| *bound == chord) {
                return Err(format!("'{}' is already bound", words[1]));
            }
            let action = if words[0] == "bind" { Some(Action::parse(&words[2..])?) } else { None };
            self.bindings.push((chord, action));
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
            "tags" => self.style.tags = Some(number(value, 1, WORKSPACES as i32)? as usize),
            "focus-follows-pointer" => self.focus_follows_pointer = yes(value)?,
            "gap" => self.style.gap = number(value, 0, MAX_GAP)?,
            "border" => self.style.border = number(value, 0, MAX_BORDER)?,
            "layout" => self.style.arrangement = arrangement(value)?,
            "master-percent" => self.style.master_percent = number(value, MIN_MASTER_PERCENT, MAX_MASTER_PERCENT)?,
            "master-count" => self.style.master_count = number(value, 0, MAX_MASTER_COUNT)?,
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
        self.bindings.iter().rev().find(|(bound, _)| *bound == chord).and_then(|(_, action)| action.as_ref())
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
        let bound = |matches: fn(&Action) -> bool| config.bindings.iter().any(|(_, action)| action.as_ref().is_some_and(matches));
        assert!(bound(|action| matches!(action, Action::Spawn(_))));
        assert!(bound(|action| *action == Action::Close));
        assert!(bound(|action| *action == Action::Exit));
        assert!(bound(|action| *action == Action::Lock));
        assert!(bound(|action| *action == Action::Screenshot(Shot::Output)));
        assert!(bound(|action| *action == Action::Screenshot(Shot::Window)));
        assert_eq!(config.style.tags, Some(5));
        for index in 0..5 {
            assert!(config.bindings.iter().any(|(_, action)| *action == Some(Action::Workspace(index))));
            assert!(config.bindings.iter().any(|(_, action)| *action == Some(Action::MoveToWorkspace(index))));
        }
        assert_eq!(config.pointer_modifier, Some(SUPER));
    }

    #[test]
    fn shipped_chords_keep_application_clipboard_keys_and_can_be_unbound() {
        let config = DesktopConfig::parse(include_str!("../data/desktop.conf")).unwrap();
        for (chord, expected) in [
            ((SUPER, 28), "spawn foot"), ((CTRL, 28), "spawn foot"),
            ((SUPER, 37), "close"), ((SUPER, 50), "toggle-fullscreen"), ((SUPER, 33), "toggle-floating"),
            ((SUPER, 35), "resize-master -5"), ((SUPER, 38), "resize-master 5"),
            ((SUPER, 36), "focus next"), ((SUPER, 1), "exit"), ((CTRL | ALT, 14), "exit"),
            ((SUPER | SHIFT, 1), "lock"), ((SUPER, 48), "spawn browser"), ((SUPER | SHIFT, 18), "spawn view"),
            ((0, 113), "spawn volume mute"), ((0, 114), "spawn volume down"), ((0, 115), "spawn volume up"),
        ] {
            let expected = Action::parse(&words(expected).unwrap()).unwrap();
            assert_eq!(config.binding(chord.0, chord.1), Some(&expected));
        }
        assert!(matches!(config.binding(SHIFT, 28), Some(Action::Spawn(args)) if args[0] == "tinyland-launcher"));
        for modifier in [CTRL, CTRL | SHIFT] {
            for key in [46, 47] { assert_eq!(config.binding(modifier, key), None); }
        }
        assert_eq!(config.binding(SUPER, 7), None);
        let own = after("bind ctrl+enter spawn foot\nbind super+enter spawn foot", &[b"unbind ctrl+enter"]);
        assert_eq!(own.binding(CTRL, 28), None);
        assert_eq!(own.binding(SUPER, 28), config.binding(SUPER, 28));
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
            assert!(DesktopConfig::load(&[write("bad", text), shipped.clone()]).unwrap_err().ends_with(message));
            let config = DesktopConfig::load(&[shipped.clone(), write("bad", text)]).unwrap();
            assert!(config.problems.len() == 1 && config.problems[0].ends_with(message), "{:?}", config.problems);
        }
    }

    /// A first file with these lines, and later ones.
    fn after(first: &str, later: &[&[u8]]) -> DesktopConfig {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: String, text: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let mut paths = vec![write("first".into(), first.as_bytes())];
        paths.extend(later.iter().enumerate().map(|(index, text)| write(format!("later{index}"), text)));
        let mut config = DesktopConfig::load(&paths).unwrap();
        for problem in &mut config.problems {
            *problem = problem.replace(&format!("{}/", dir.path().display()), "");
        }
        config
    }

    const LOCKS: &str = "gap 4\nunlock-check /bin/sh first\nlock-after 60\nbind super+q close\n";

    #[test]
    fn a_wrong_line_in_a_later_file_is_skipped_and_named() {
        let config = after(LOCKS, &[b"border 7\ngap many\nbind super+w exit\nbogus 1\nbind super+q dance\nmaster-count 3\n", b"gap 9\nbar status\n"]);
        assert_eq!((config.style.gap, config.style.border, config.style.master_count), (9, 7, 3));
        assert_eq!((config.binding(SUPER, 16), config.binding(SUPER, 17)), (Some(&Action::Close), Some(&Action::Exit)), "the first binding stays");
        assert_eq!(config.problems, [
            "later0:2: expected a number from 0 to 256, not 'many'",
            "later0:4: unknown setting 'bogus'",
            "later0:5: unknown action 'dance'",
            "later1:2: bar needs an app ID, top or bottom, a height and a command",
        ]);
        assert_eq!(config.first_problem().unwrap(), "later0:2: expected a number from 0 to 256, not 'many' (and 3 more)");
        assert!(!config.lock_at_start && config.lock_after == Some(Duration::from_secs(60)));

        let config = after("gap 1", &[b"\r\ngap 2\r\nborder 3"]);
        assert_eq!((config.style.gap, config.style.border, config.first_problem()), (2, 3, None));

        // However much is wrong, what is kept of it stays small and can be shown.
        let config = after("gap 1", &[format!("\x1b[2J{} 1\n", "x".repeat(300)).repeat(40).as_bytes()]);
        assert_eq!((config.problems.len(), config.more_problems), (MAX_PROBLEMS, 40 - MAX_PROBLEMS));
        let first = config.first_problem().unwrap();
        assert!(first.len() < 256 && !first.contains(char::is_control) && first.ends_with("... (and 39 more)"), "{first}");
    }

    #[test]
    fn a_later_file_that_is_not_text_or_cannot_be_read_changes_only_what_it_can() {
        let config = after("gap 1", &[b"# M\xfcller\ngap 5\nlauncher M\xfcller\nborder 5\n"]);
        assert_eq!((config.style.gap, config.style.border, config.launcher.as_deref()), (5, 5, None));
        assert_eq!(config.problems, ["later0:3: not UTF-8"]);
        for (line, lock) in [(&b"launcher M\xfcller"[..], false), (b"l\xf6ck yes", true), (b"g\0a\0p\0 \05\0", true), (b"gap\t\x0b5x", false)] {
            assert_eq!(after(LOCKS, &[line]).lock_at_start, lock, "{:?}", String::from_utf8_lossy(line));
        }
        // As some editors on other systems write it.
        let wide: Vec<u8> = "gap 5\nlock-at-start yes\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let config = after(LOCKS, &[&wide]);
        assert!(config.style.gap == 4 && config.lock_at_start && !config.problems.is_empty());

        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        std::fs::write(&first, LOCKS).unwrap();
        let load = |later: &Path| DesktopConfig::load(&[first.clone(), later.to_path_buf()]).unwrap();
        let missing = load(&dir.path().join("missing"));
        assert!(missing.problems.is_empty() && !missing.lock_at_start, "nobody has to have a file of their own");
        let (large, link) = (dir.path().join("large"), dir.path().join("link"));
        std::fs::write(&large, "#".repeat(MAX_CONFIG_BYTES as usize + 1)).unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing"), &link).unwrap();
        for unreadable in [dir.path(), &large, &link, &first.join("below")] {
            let config = load(unreadable);
            assert_eq!((config.problems.len(), config.lock_at_start, config.style.gap), (1, true, 4), "{unreadable:?}");
            assert_eq!(config.unlock_check, ["/bin/sh", "first"]);
        }
    }

    #[test]
    fn a_wrong_line_about_locking_starts_the_session_locked() {
        for line in [
            "lock-after 6O", "lock-at-start maybe", "lock-at-start", "unlock-check", "unlock-check /nonexistent/check", "unlock-check nonexistent-check",
            "unlock-check /bin/sh /nonexistent/check", "unlock-check /bin/sh -c /bin/sh/check",
            "unlock-check \"/bin/sh", "lock-atstart yes", "Lock-At-Start yes", "lock_after 60", "lok-after 60", "lcok-at-start yes", "unlockcheck /bin/sh",
            "lock at start yes", "lock-after=60", "set lock-after 60", "\u{feff}lock-at-start yes", "lock-after 60\nlock-after 90", "lock yes",
        ] {
            let config = after(LOCKS, &[line.as_bytes()]);
            assert!(config.lock_at_start && config.problems.len() == 1, "{line:?}: {:?}", config.problems);
            assert_eq!((&config.unlock_check[..], config.lock_after), (&["/bin/sh".to_string(), "first".into()][..], Some(Duration::from_secs(60))), "{line:?}");
            // Nothing could open the lock.
            for first in ["gap 4", "unlock-check /nonexistent/check", "unlock-check /bin/sh /nonexistent/check"] {
                assert!(!after(first, &[line.as_bytes()]).lock_at_start, "{line:?} after {first:?}");
            }
        }
        for line in ["gap many", "launcher", "bogus 1 # lock-after 60", "bind hyper+l lock", "layout block"] {
            let config = after(LOCKS, &[line.as_bytes()]);
            assert!(!config.lock_at_start && config.problems.len() == 1, "{line:?}: {:?}", config.problems);
        }

        // What a later file sets in vain does not count, and what it sets rightly does.
        let config = after("gap 4", &[b"lock-after 60\ngap 5\nlock-at-start yes"]);
        assert_eq!((config.lock_after, config.lock_at_start, config.style.gap), (None, false, 5));
        assert_eq!(config.problems, ["later0: 'lock-after' needs an 'unlock-check'"]);
        let config = after(LOCKS, &[b"unlock-check sh later\nlock-after 90"]);
        assert_eq!((&config.unlock_check[..], config.lock_after, config.lock_at_start), (&["sh".to_string(), "later".into()][..], Some(Duration::from_secs(90)), false));
        assert_eq!(config.problems, [""; 0]);
        // Only a whole word that is an absolute path says for certain which file is meant.
        for check in ["/bin/sh /bin/sh", "/bin/sh nonexistent/check --file=/nonexistent/check"] {
            let config = after(LOCKS, &[format!("unlock-check {check}").as_bytes()]);
            assert_eq!((config.unlock_check.join(" "), config.problems.len()), (check.into(), 0));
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
