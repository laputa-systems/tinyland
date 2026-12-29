//! Native file browsing, selection and image viewing in separate Wayland clients.
mod catalog;
mod image;
mod preview;
mod render;

use crate::canvas::Font;
use crate::keyboard::Press;
use crate::window;
use catalog::{Entry, Kind};
use preview::{Pictures, Transform};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const VIEW: &str = "\
Usage: view [--font FILE] [--pick | --multiple | --directory | --save] [--] [DIRECTORY]
Arrows select, Enter opens, Backspace goes up, Space previews an image.
g toggles grid/list, m browses mounts, r refreshes, t/Tab/w open/switch/close tabs.
Pickers write NUL-terminated paths on acceptance. Escape cancels.
--multiple marks with Space. --directory chooses the current directory with Space.
--save accepts a new name typed into the prompt. Enter opens a folder when empty.";

const SEE: &str = "\
Usage: see [--font FILE] [--] IMAGE_OR_DIRECTORY
Left/Right change images, +/- zoom, hjkl pan, r rotates, 0 fits, Escape exits.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    See,
    Pick,
    Multiple,
    Directory,
    Save,
}

struct Options {
    mode: Mode,
    font: PathBuf,
    path: PathBuf,
}

fn options(mut mode: Mode, mut args: impl Iterator<Item = OsString>) -> Result<Option<Options>, String> {
    let mut font = None;
    let mut path = None;
    let mut flags = true;
    while let Some(arg) = args.next() {
        if flags && arg.as_bytes().starts_with(b"-") {
            match arg.to_str() {
                Some("--") => flags = false,
                Some("--help" | "-h") => return Ok(None),
                Some("--font") if font.is_none() => font = Some(args.next().ok_or("missing font")?),
                Some("--pick") if mode == Mode::Browse => mode = Mode::Pick,
                Some("--multiple") if mode == Mode::Browse => mode = Mode::Multiple,
                Some("--directory") if mode == Mode::Browse => mode = Mode::Directory,
                Some("--save") if mode == Mode::Browse => mode = Mode::Save,
                _ => return Err(format!("unexpected option {arg:?}")),
            }
        } else if path.replace(arg).is_some() {
            return Err("expected one path".into());
        }
    }
    if mode == Mode::See && path.is_none() { return Err("missing image or directory".into()); }
    let font = font.map(PathBuf::from).unwrap_or_else(|| "/usr/share/fonts/TTF/DejaVuSans.ttf".into());
    let path = std::path::absolute(path.unwrap_or_else(|| ".".into())).map_err(|e| e.to_string())?;
    Ok(Some(Options { mode, font, path }))
}

/// Run the file browser or one of its selection modes with the process arguments.
pub fn view() -> ExitCode {
    run(Mode::Browse, "view", VIEW)
}

/// Run the standalone image viewer with the process arguments.
pub fn see() -> ExitCode {
    run(Mode::See, "see", SEE)
}

fn run(mode: Mode, name: &str, help: &str) -> ExitCode {
    let options = match options(mode, std::env::args_os().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => return match writeln!(std::io::stdout().lock(), "{help}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        Err(error) => { eprintln!("{name}: {error}\n{help}"); return ExitCode::from(2); }
    };
    let launch = || {
        let font = Font::load(&options.font)?;
        let browser = Browser::new(options).map_err(|error| error.to_string())?;
        window::files(browser, font, name)
    };
    match launch() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => { eprintln!("{name}: {error}"); ExitCode::FAILURE }
    }
}

struct Folder {
    path: PathBuf,
    entries: Vec<Entry>,
    selected: usize,
    first: usize,
}

impl Folder {
    fn load(path: PathBuf) -> std::io::Result<Self> {
        let entries = catalog::read(&path)?;
        Ok(Self { path, entries, selected: 0, first: 0 })
    }

    fn current(&self) -> Option<&Entry> {
        self.entries.get(self.selected)
    }

    fn step(&mut self, delta: isize) {
        self.selected = self.selected.saturating_add_signed(delta).min(self.entries.len().saturating_sub(1));
    }
}

pub(crate) struct Browser {
    mode: Mode,
    font: PathBuf,
    folder: Folder,
    tabs: Vec<Folder>,
    marks: BTreeSet<PathBuf>,
    name: String,
    grid: bool,
    layout: render::Layout,
    last_click: Option<(usize, Instant)>,
    notice: String,
    pictures: Pictures,
    preview: Option<Transform>,
}

impl Browser {
    fn new(options: Options) -> std::io::Result<Self> {
        let Options { mode, font, path } = options;
        let see = mode == Mode::See;
        let file = see && !path.is_dir();
        let mut folder = Folder::load(if file {
            path.parent().ok_or_else(|| std::io::Error::other("invalid path"))?.into()
        } else { path.clone() })?;
        if see {
            folder.selected = folder.entries.iter().position(|entry| {
                entry.kind == Kind::Image && (!file || entry.path == path)
            }).ok_or_else(|| std::io::Error::other("expected a PNG or JPEG image"))?;
        }
        Ok(Self {
            mode, font, folder, tabs: Vec::new(), marks: BTreeSet::new(), name: String::new(),
            grid: true, layout: render::Layout::new((800, 560), true), last_click: None,
            notice: String::new(), pictures: Pictures::new()?, preview: see.then(Transform::default),
        })
    }

    pub(crate) fn wake(&self) -> &UnixStream { &self.pictures.wake }

    pub(crate) fn receive(&mut self) -> Result<bool, String> {
        let current = self.preview.as_ref().and_then(|_| self.folder.current()).map(|entry| entry.path.as_path());
        self.pictures.receive(current)
    }

    fn navigate(&mut self, dir: PathBuf) {
        match Folder::load(dir) {
            Ok(mut next) => {
                let prefer = if next.path == self.folder.path {
                    self.folder.current().map(|e| &e.path)
                } else {
                    Some(&self.folder.path)
                };
                next.selected = next.entries.iter().position(|e| Some(&e.path) == prefer).unwrap_or(0);
                self.folder = next;
                self.pictures.clear();
                self.marks.clear();
            }
            Err(error) => self.notice = format!("Cannot read directory: {error}"),
        }
    }

    fn step(&mut self, delta: isize) {
        if let Some(transform) = &mut self.preview {
            let folder = &mut self.folder;
            let count = folder.entries.len();
            let step = if delta < 0 { count - 1 } else { 1 };
            for _ in 0..count {
                folder.selected = (folder.selected + step) % count;
                if folder.entries[folder.selected].kind == Kind::Image { break; }
            }
            *transform = Transform::default();
        } else {
            self.folder.step(delta);
        }
    }

    pub(crate) fn scroll(&mut self, rows: isize) {
        if rows != 0 {
            self.last_click = None;
            self.step(rows.saturating_mul(self.layout.columns as isize));
        }
    }

    pub(crate) fn click(&mut self, (x, y): (f64, f64), now: Instant) -> bool {
        if self.preview.is_some() { return false; }
        let index = self.layout.hit(x, y).map(|index| self.folder.first + index);
        let Some(index) = index.filter(|i| *i < self.folder.entries.len()) else {
            self.last_click = None;
            return false;
        };
        self.folder.selected = index;
        if self.last_click.take().is_some_and(|(at, when)| at == index && now.duration_since(when) <= Duration::from_millis(400)) {
            return true;
        }
        self.last_click = Some((index, now));
        false
    }

    fn preview_key(&mut self, press: Press) -> bool {
        let Some(transform) = &mut self.preview else { return false };
        match press {
            Press::Close | Press::Character(' ') => {
                if self.mode == Mode::See { return true; }
                self.preview = None;
                self.pictures.close();
            }
            Press::Left | Press::Up => self.step(-1),
            Press::Right | Press::Down => self.step(1),
            Press::Character('r') => transform.rotation = (transform.rotation + 1) % 4,
            Press::Character('0') => *transform = Transform::default(),
            Press::Character('+' | '=') => transform.zoom = (transform.zoom + 1).min(5),
            Press::Character('-') => transform.zoom = (transform.zoom - 1).max(-4),
            Press::Character('h') => transform.offset.0 = (transform.offset.0 - 64).max(-131072),
            Press::Character('l') => transform.offset.0 = (transform.offset.0 + 64).min(131072),
            Press::Character('k') => transform.offset.1 = (transform.offset.1 - 64).max(-131072),
            Press::Character('j') => transform.offset.1 = (transform.offset.1 + 64).min(131072),
            _ => {}
        }
        false
    }

    pub(crate) fn press(&mut self, press: Press) -> Result<bool, String> {
        self.last_click = None;
        self.notice.clear();
        if self.preview.is_some() { return Ok(self.preview_key(press)); }
        let columns = self.layout.columns as isize;
        let page = columns * self.layout.rows as isize;
        match press {
            Press::Close => return Ok(true),
            Press::Start => return self.open(),
            Press::Left => self.step(-1),
            Press::Right => self.step(1),
            Press::Up => self.step(-columns),
            Press::Down => self.step(columns),
            Press::PageUp => self.step(-page),
            Press::PageDown => self.step(page),
            Press::First => self.step(-isize::MAX),
            Press::Last => self.step(isize::MAX),
            Press::Erase if !self.name.is_empty() => { self.name.pop(); }
            Press::Erase => {
                if let Some(parent) = self.folder.path.parent() { self.navigate(parent.into()); }
            }
            Press::Character(c) if self.mode == Mode::Save => {
                if c != '/' && self.name.len() + c.len_utf8() <= 255 {
                    self.name.push(c);
                } else {
                    self.notice = "Type a file name of at most 255 bytes without /".into();
                }
            }
            Press::Character('g') => self.grid = !self.grid,
            Press::Character('m') => self.navigate("/run/media".into()),
            Press::Character('r') => self.navigate(self.folder.path.clone()),
            Press::Character('t') if self.mode == Mode::Browse => {
                match Folder::load(self.folder.path.clone()) {
                    Ok(folder) => {
                        self.tabs.push(std::mem::replace(&mut self.folder, folder));
                        self.pictures.clear();
                    }
                    Err(error) => self.notice = error.to_string(),
                }
            }
            Press::Tab if !self.tabs.is_empty() => {
                std::mem::swap(&mut self.tabs[0], &mut self.folder);
                self.tabs.rotate_left(1);
                self.pictures.clear();
            }
            Press::Character('w') if !self.tabs.is_empty() => {
                self.folder = self.tabs.remove(0);
                self.pictures.clear();
            }
            Press::Character(' ') if self.mode == Mode::Directory => {
                return self.accept(&[self.folder.path.clone()]);
            }
            Press::Character(' ') => {
                if let Some(entry) = self.folder.current() {
                    if self.mode == Mode::Multiple && regular(&entry.path) {
                        if !self.marks.remove(&entry.path) { self.marks.insert(entry.path.clone()); }
                    } else if entry.kind == Kind::Image {
                        self.preview = Some(Transform::default());
                    }
                }
            }
            _ => {}
        }
        Ok(false)
    }

    fn open(&mut self) -> Result<bool, String> {
        if !self.name.is_empty() {
            let path = self.folder.path.join(&self.name);
            return self.accept(&[path]);
        }
        if !self.marks.is_empty() {
            let marked: Vec<_> = self.marks.iter().cloned().collect();
            return self.accept(&marked);
        }
        let Some(entry) = self.folder.current() else { return Ok(false) };
        let path = &entry.path;
        if entry.kind == Kind::Directory && path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            self.navigate(path.clone());
        } else if matches!(self.mode, Mode::Pick | Mode::Multiple) {
            return self.accept(&[path.clone()]);
        } else if self.mode == Mode::Browse && regular(path) {
            if let Err(error) = launch(entry, &self.font) {
                self.notice = error;
            }
        } else {
            self.notice = "Unavailable for this action".into();
        }
        Ok(false)
    }

    fn accept(&mut self, paths: &[PathBuf]) -> Result<bool, String> {
        let valid = paths.iter().all(|path| match self.mode {
            Mode::Save => self.folder.path.is_dir() && path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            Mode::Directory => path.symlink_metadata().is_ok_and(|meta| meta.is_dir()),
            Mode::Pick | Mode::Multiple => regular(path),
            _ => false,
        });
        if !valid {
            self.notice = "Selection unavailable or name already exists".into();
            return Ok(false);
        }
        let mut output = std::io::stdout().lock();
        for path in paths {
            output.write_all(path.as_os_str().as_bytes()).and_then(|()| output.write_all(&[0])).map_err(|e| e.to_string())?;
        }
        output.flush().map_err(|e| e.to_string())?;
        Ok(true)
    }
}

fn regular(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
}

fn launch(entry: &Entry, font: &Path) -> Result<(), String> {
    let socket = std::env::var_os("TINYLAND_CONTROL").ok_or("Open requires a Tinyland desktop session")?;
    let see = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("see");
    crate::control::spawn(Path::new(&socket), &opener(entry, font, &see)?)
}

fn opener(entry: &Entry, font: &Path, see: &Path) -> Result<Vec<String>, String> {
    let arg = |path: &Path| path.to_str().map(String::from).ok_or("The session needs UTF-8 paths");
    let path = arg(&entry.path)?;
    match entry.kind {
        Kind::Image => Ok(vec![arg(see)?, "--font".into(), arg(font)?, "--".into(), path]),
        Kind::Media => Ok(vec!["/usr/bin/player".into(), path]),
        _ => Err("No viewer for this file".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn browse(dir: &Path) -> Browser {
        Browser::new(Options { mode: Mode::Browse, path: dir.into(), font: "test.ttf".into() }).unwrap()
    }

    #[test]
    fn selection_launches_only_named_viewers_with_one_literal_file_argument() {
        let font = Path::new("/a font");
        let see = Path::new("/usr/bin/see");
        let mut entry = Entry { kind: Kind::Image, path: "/tmp/--fs; $x.jpg".into() };
        assert_eq!(opener(&entry, font, see).unwrap(), ["/usr/bin/see", "--font", "/a font", "--", "/tmp/--fs; $x.jpg"]);
        entry.kind = Kind::Media;
        entry.path = "/run/media/drive/my movie.mkv".into();
        assert_eq!(opener(&entry, font, see).unwrap(), ["/usr/bin/player", "/run/media/drive/my movie.mkv"]);
        entry.kind = Kind::Other;
        assert!(opener(&entry, font, see).is_err());
    }

    #[test]
    fn tabs_keep_separate_selections_and_removal_does_not_redirect_open() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("volume");
        std::fs::create_dir(&dir).unwrap();
        let mut browser = browse(tmp.path());
        browser.press(Press::Character('t')).unwrap();
        browser.press(Press::Start).unwrap();
        assert_eq!(browser.folder.path, dir);
        browser.press(Press::Tab).unwrap();
        assert_eq!(browser.folder.path, tmp.path());
        std::fs::remove_dir(&dir).unwrap();
        browser.press(Press::Start).unwrap();
        assert!(!browser.notice.is_empty());
        assert_eq!(browser.folder.path, tmp.path());
        browser.press(Press::Character('w')).unwrap();
        browser.press(Press::Erase).unwrap();
        assert!(browser.folder.entries.is_empty());
        assert_eq!(browser.folder.path, tmp.path());
    }

    #[test]
    fn only_two_clicks_on_the_same_cell_in_time_confirm() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["a", "b"] { std::fs::write(tmp.path().join(name), []).unwrap(); }
        let mut browser = browse(tmp.path());
        let now = Instant::now();
        assert!(!browser.click((20., 60.), now));
        assert!(!browser.click((240., 60.), now));
        let later = now + Duration::from_secs(1);
        assert!(!browser.click((240., 60.), later));
        assert!(browser.click((240., 60.), later));
        assert_eq!(browser.folder.selected, 1);
    }

    #[test]
    fn picker_flags_do_not_compose_or_change_the_viewer_mode() {
        assert!(options(Mode::Browse, ["--pick".into(), "--save".into()].into_iter()).is_err());
        assert!(options(Mode::See, ["--directory".into()].into_iter()).is_err());
        assert!(options(Mode::See, std::iter::empty()).is_err());
    }
}
