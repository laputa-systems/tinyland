//! Native file browsing, selection and image viewing in separate Wayland clients.
mod catalog;
mod edit;
mod image;
mod movie;
mod preview;
mod render;

use crate::canvas::Font;
use crate::keyboard::Press;
use crate::window;
use catalog::{Entry, Kind};
use edit::{CopyJob, Directory, RESTORED, Source, Transfer, Undo};
use preview::{Pictures, Transform};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::event::PollFlags;
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const DEFAULT_FONT: &str = "/usr/share/fonts/TTF/DejaVuSans.ttf";
const FALLBACK_FONT: &str = "/usr/share/fonts/dejavu/DejaVuSans.ttf";
const FONT: &str = "--font";
const PICKERS: &[(&str, Mode, &str)] = &[
    ("--pick", Mode::Pick, "Choose one regular file with Enter"),
    ("--multiple", Mode::Multiple, "Mark files with Space and confirm with Enter"),
    ("--directory", Mode::Directory, "Choose the current folder with Space"),
    ("--save", Mode::Save, "Type a new filename and confirm with Enter"),
];

fn help(mode: Mode, name: &str) -> String {
    let (path, description, example) = if mode == Mode::See {
        ("IMAGE_OR_DIRECTORY", "View PNG, JPEG, WebP or AVIF, or browse the images in a folder.\nLeft/Right change images, +/- zoom, hjkl pan, r rotates, 0 fits, Escape exits.", "photo.jpg")
    } else {
        ("[DIRECTORY]", "Browse a folder (default .). Arrows select, Enter opens, Backspace goes up.\nSpace previews, g toggles the grid, m shows mounts, r refreshes, t/Tab/w manage tabs.", "Downloads")
    };
    let mut text = format!("Usage: {name} [OPTIONS] [--] {path}\n{description}\n\n  {FONT} FILE   Font for labels (default {DEFAULT_FONT}, then {FALLBACK_FONT})\n  -h, --help    Show this help\n  --version     Show the build version\n");
    if mode == Mode::Browse {
        text.push_str("\nChoose at most one picker mode. Each selected path ends with NUL on stdout.\nEscape cancels with no output. Discard any reply on failure or interruption.\n");
        text.push_str("Browse only: n renames, c copies, x cuts, v pastes, u undoes the last file action.\n");
        for (flag, _, description) in PICKERS {
            text.push_str(&format!("  {flag:13} {description}\n"));
        }
        text.push_str("  --chooser-v1  Require one picker mode and the NUL-delimited path protocol\n");
        text.push_str("Press m to browse TINYLAND_MEDIA_ROOT (default /run/media).\n");
        text.push_str("Opening a viewer requires TINYLAND_CONTROL in a Tinyland session.\n");
    }
    text.push_str(&format!("\nUse WAYLAND_DISPLAY in XDG_RUNTIME_DIR. Ctrl-C stops after the current operation (130).\nExit 0 on success or cancellation, 1 on failure, 2 on bad arguments.\nExample: {name} {example}"));
    text
}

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

enum Action {
    Help,
    Version,
    Launch(Options),
}

fn options(mut mode: Mode, mut args: impl Iterator<Item = OsString>) -> Result<Action, String> {
    let mut font = None;
    let mut path = None;
    let mut flags = true;
    let mut chooser = false;
    while let Some(arg) = args.next() {
        if flags && arg.as_bytes().starts_with(b"-") {
            match arg.to_str() {
                Some("--") => flags = false,
                Some("--chooser-v1") if !chooser && mode == Mode::Browse => chooser = true,
                Some("--help" | "-h") => return Ok(Action::Help),
                Some("--version") => return Ok(Action::Version),
                Some(FONT) if font.is_none() => font = Some(args.next().ok_or("missing font")?),
                Some(option) if mode == Mode::Browse => {
                    let (_, picker, _) = PICKERS.iter().find(|(flag, ..)| *flag == option)
                        .ok_or_else(|| format!("unexpected option {arg:?}"))?;
                    mode = *picker;
                }
                _ => return Err(format!("unexpected option {arg:?}")),
            }
        } else if path.replace(arg).is_some() {
            return Err("expected one path".into());
        }
    }
    if chooser && mode == Mode::Browse { return Err("--chooser-v1 requires a picker mode".into()); }
    if mode == Mode::See && path.is_none() { return Err("missing image or directory".into()); }
    let font = font.map(PathBuf::from).unwrap_or_else(|| default_font(Path::new(DEFAULT_FONT), Path::new(FALLBACK_FONT)));
    let path = std::path::absolute(path.unwrap_or_else(|| ".".into())).map_err(|e| e.to_string())?;
    Ok(Action::Launch(Options { mode, font, path }))
}

fn default_font(primary: &Path, fallback: &Path) -> PathBuf {
    if matches!(primary.try_exists(), Ok(false)) && fallback.is_file() { fallback.into() } else { primary.into() }
}

fn media_root(configured: Option<OsString>) -> PathBuf {
    configured.filter(|path| !path.is_empty()).map_or_else(|| PathBuf::from("/run/media"), PathBuf::from)
}

/// Run the file browser or one of its selection modes with the process arguments.
pub fn view() -> ExitCode {
    run(Mode::Browse, "view")
}

/// Run the standalone image viewer with the process arguments.
pub fn see() -> ExitCode {
    run(Mode::See, "see")
}

fn run(mode: Mode, name: &str) -> ExitCode {
    let options = match options(mode, std::env::args_os().skip(1)) {
        Ok(Action::Launch(options)) => options,
        Ok(action) => {
            let text = match action {
                Action::Version => {
                    let revision = option_env!("TINYLAND_REVISION").unwrap_or("source archive");
                    format!("{name} {} ({revision})", env!("CARGO_PKG_VERSION"))
                }
                _ => help(mode, name),
            };
            return match writeln!(std::io::stdout().lock(), "{text}") {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        Err(error) => { eprintln!("{name}: {error}\n{}", help(mode, name)); return ExitCode::from(2); }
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
    directory: Directory,
    watch: Option<OwnedFd>,
    entries: Vec<Entry>,
    selected: usize,
    first: usize,
}

impl Folder {
    fn load(path: PathBuf) -> std::io::Result<Self> {
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).ok().and_then(|fd| {
            let changes = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVED_FROM
                | WatchFlags::MOVED_TO | WatchFlags::CLOSE_WRITE | WatchFlags::DELETE_SELF
                | WatchFlags::MOVE_SELF | WatchFlags::ONLYDIR;
            inotify::add_watch(&fd, &path, changes).ok().map(|_| fd)
        });
        let directory = Directory::capture(&path)?;
        let entries = catalog::read(&path)?;
        if Directory::capture(&path)? != directory { return Err(std::io::Error::other("Folder changed while loading")); }
        Ok(Self { directory, watch, entries, selected: 0, first: 0 })
    }

    fn current(&self) -> Option<&Entry> {
        self.entries.get(self.selected)
    }

    fn step(&mut self, delta: isize) {
        self.selected = self.selected.saturating_add_signed(delta).min(self.entries.len().saturating_sub(1));
    }
}

enum Edit {
    Rename(Source, String),
    Copy(Source),
    Cut(Source),
    Working { job: CopyJob, restoring: bool },
}

pub(crate) struct Browser {
    edit: Option<Edit>,
    undo: Option<Undo>,
    mounts: Option<std::fs::File>,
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
            }).ok_or_else(|| std::io::Error::other("expected a PNG, JPEG, WebP or AVIF image"))?;
        }
        Ok(Self {
            edit: None, undo: None,
            mounts: std::fs::File::open("/proc/self/mountinfo").ok(),
            mode, font, folder, tabs: Vec::new(), marks: BTreeSet::new(), name: String::new(),
            grid: true, layout: render::Layout::new((800, 560), true), last_click: None,
            notice: String::new(), pictures: Pictures::new(if mode == Mode::Browse {
                std::env::var_os("TINYLAND_PLAYER_PREVIEWS").map(PathBuf::from).filter(|p| p.is_absolute())
            } else { None })?, preview: see.then(Transform::default),
        })
    }

    pub(crate) fn sources<'a>(&'a self, stop: BorrowedFd<'a>) -> Vec<(BorrowedFd<'a>, PollFlags)> {
        let mut sources = vec![(self.pictures.wake.as_fd(), PollFlags::IN), (stop, PollFlags::IN)];
        if let Some(Edit::Working { job, .. }) = &self.edit { sources.push((job.wake.as_fd(), PollFlags::IN)); }
        if self.mode != Mode::See {
            if let Some(watch) = &self.folder.watch { sources.push((watch.as_fd(), PollFlags::IN)); }
            // proc mountinfo is always readable. Only priority events indicate mount changes.
            if let Some(mounts) = &self.mounts { sources.push((mounts.as_fd(), PollFlags::PRI)); }
        }
        sources
    }

    pub(crate) fn changed(&mut self, ready: &[bool]) -> bool {
        if matches!(self.edit, Some(Edit::Working { .. })) && ready[0] {
            let Some(Edit::Working { job, restoring }) = self.edit.take() else { unreachable!() };
            match job.finish() {
                Ok(done) => {
                    self.notice = done.warning.unwrap_or_default();
                    if restoring && self.notice.is_empty() {
                        self.undo = None;
                        self.refresh();
                        self.notice = RESTORED.into();
                    } else {
                        self.completed(done.undo);
                    }
                }
                Err(error) => self.notice = format!("Copy failed: {error}"),
            }
        } else if ready.iter().any(|&event| event) {
            self.refresh();
        } else {
            return false;
        }
        true
    }

    fn refresh(&mut self) {
        self.last_click = None;
        self.pictures.clear();
        let path = &self.folder.directory.path;
        let loaded = Folder::load(path.clone()).and_then(|folder| {
            if folder.directory == self.folder.directory { Ok(folder) }
            else { Err(std::io::Error::other("Mounted folder changed")) }
        });
        match loaded {
            Ok(mut next) => {
                let current = self.folder.current();
                if let Some(index) = next.entries.iter().position(|e| Some(e) == current) {
                    next.selected = index;
                    next.first = self.folder.first;
                } else {
                    self.preview = None;
                    next.selected = self.folder.selected.min(next.entries.len().saturating_sub(1));
                }
                self.marks.retain(|path| regular(path));
                self.folder = next;
            }
            Err(error) => {
                self.folder.watch = None;
                self.folder.entries.clear();
                self.folder.selected = 0;
                self.folder.first = 0;
                self.preview = None;
                self.marks.clear();
                self.name.clear();
                if matches!(self.edit, Some(Edit::Rename(..))) { self.edit = None; }
                self.notice = format!("Directory unavailable: {error}. Backspace to go up");
            }
        }
    }

    pub(crate) fn receive(&mut self) -> Result<bool, String> {
        let current = self.preview.as_ref().and_then(|_| self.folder.current()).map(|entry| entry.path.as_path());
        self.pictures.receive(current)
    }

    fn navigate(&mut self, dir: PathBuf) {
        match Folder::load(dir) {
            Ok(mut next) => {
                let prefer = if next.directory == self.folder.directory {
                    self.folder.current().map(|e| &e.path)
                } else {
                    Some(&self.folder.directory.path)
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
            self.pictures.close();
            let folder = &mut self.folder;
            let count = folder.entries.len();
            let step = if delta < 0 { count - 1 } else { 1 };
            for _ in 0..count {
                folder.selected = (folder.selected + step) % count;
                let entry = &folder.entries[folder.selected];
                if entry.kind == Kind::Image || self.pictures.can_preview(entry) { break; }
            }
            *transform = Transform::default();
        } else {
            self.folder.step(delta);
        }
    }

    pub(crate) fn scroll(&mut self, rows: isize) {
        if rows != 0 && !matches!(self.edit, Some(Edit::Rename(..) | Edit::Working { .. })) {
            self.last_click = None;
            self.step(rows.saturating_mul(self.layout.columns as isize));
        }
    }

    pub(crate) fn click(&mut self, (x, y): (f64, f64), now: Instant) -> bool {
        if self.preview.is_some() || matches!(self.edit, Some(Edit::Rename(..) | Edit::Working { .. })) { return false; }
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

    fn completed(&mut self, undo: Undo) {
        self.edit = None;
        self.refresh();
        if let Some(index) = self.folder.entries.iter().position(|entry| entry.path == undo.result.path) {
            self.folder.selected = index;
        }
        self.undo = Some(undo);
        if self.notice.is_empty() { self.notice = "Done. Press u to undo".into(); }
    }

    fn edit_key(&mut self, press: Press) -> std::io::Result<bool> {
        match (&mut self.edit, press) {
            (Some(Edit::Working { job, .. }), key) => {
                if matches!(key, Press::Close) { job.cancel(); }
            }
            (Some(_), Press::Close) => self.edit = None,
            (Some(Edit::Rename(source, name)), Press::Start) => {
                let undo = source.relocate(&self.folder.directory, name.as_ref())?;
                self.completed(undo);
            }
            (Some(Edit::Rename(_, name)), Press::Erase) => { name.pop(); }
            (Some(Edit::Rename(_, name)), Press::Character(c)) => {
                if c != '/' && !c.is_control() && name.len() + c.len_utf8() <= 255 { name.push(c); }
                else { return Err(std::io::Error::other("Use a file name up to 255 bytes without /")); }
            }
            (Some(Edit::Rename(..)), _) => {}
            (_, Press::Character('n')) => self.edit = Some(Edit::Rename(Source::capture(&self.folder)?, String::new())),
            (_, Press::Character('c')) => self.edit = Some(Edit::Copy(Source::capture(&self.folder)?)),
            (_, Press::Character('x')) => self.edit = Some(Edit::Cut(Source::capture(&self.folder)?)),
            (Some(Edit::Cut(source)), Press::Character('v')) => {
                match source.relocate(&self.folder.directory, source.name()) {
                    Err(error) if error.kind() == ErrorKind::CrossesDevices => {
                        let job = CopyJob::start(source.clone(), self.folder.directory.clone(), Transfer::Move)?;
                        self.edit = Some(Edit::Working { job, restoring: false });
                    }
                    moved => { let undo = moved?; self.completed(undo); }
                }
            }
            (Some(Edit::Copy(_)), Press::Character('v')) => {
                let Some(Edit::Copy(source)) = self.edit.take() else { unreachable!() };
                let job = CopyJob::start(source, self.folder.directory.clone(), Transfer::Copy)?;
                self.edit = Some(Edit::Working { job, restoring: false });
            }
            (_, Press::Character('u')) => {
                let undo = self.undo.as_ref().ok_or_else(|| std::io::Error::other("Nothing to undo"))?;
                self.notice = match undo.restore() {
                    Err(error) if error.kind() == ErrorKind::CrossesDevices => {
                        self.edit = Some(Edit::Working { job: undo.restore_across()?, restoring: true });
                        return Ok(true);
                    }
                    restored => restored?,
                };
                self.undo = None;
                self.edit = None;
                self.refresh();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(crate) fn press(&mut self, press: Press) -> Result<bool, String> {
        self.last_click = None;
        self.notice.clear();
        if self.preview.is_some() { return Ok(self.preview_key(press)); }
        if self.mode == Mode::Browse {
            match self.edit_key(press) {
                Ok(true) => return Ok(false),
                Err(error) => { self.notice = error.to_string(); return Ok(false); }
                Ok(false) => {}
            }
        }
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
                if let Some(parent) = self.folder.directory.path.parent() { self.navigate(parent.into()); }
            }
            Press::Character(c) if self.mode == Mode::Save => {
                if c != '/' && self.name.len() + c.len_utf8() <= 255 {
                    self.name.push(c);
                } else {
                    self.notice = "Type a file name of at most 255 bytes without /".into();
                }
            }
            Press::Character('g') => self.grid = !self.grid,
            Press::Character('m') => self.navigate(media_root(std::env::var_os("TINYLAND_MEDIA_ROOT"))),
            Press::Character('r') => self.refresh(),
            Press::Character('t') if self.mode == Mode::Browse => {
                match Folder::load(self.folder.directory.path.clone()) {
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
                return self.accept(&[self.folder.directory.path.clone()]);
            }
            Press::Character(' ') => {
                if let Some(entry) = self.folder.current() {
                    if self.mode == Mode::Multiple && regular(&entry.path) {
                        if !self.marks.remove(&entry.path) { self.marks.insert(entry.path.clone()); }
                    } else if entry.kind == Kind::Image || self.pictures.can_preview(entry) {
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
            let path = self.folder.directory.path.join(&self.name);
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
            Mode::Save => self.folder.directory.path.is_dir() && path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            Mode::Directory => path.symlink_metadata().is_ok_and(|meta| meta.is_dir()),
            Mode::Pick | Mode::Multiple => regular(path),
            _ => false,
        });
        if !valid || Directory::capture(&self.folder.directory.path).as_ref().ok() != Some(&self.folder.directory) {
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
        assert_eq!(browser.folder.directory.path, dir);
        browser.press(Press::Tab).unwrap();
        assert_eq!(browser.folder.directory.path, tmp.path());
        std::fs::remove_dir(&dir).unwrap();
        browser.press(Press::Start).unwrap();
        assert!(!browser.notice.is_empty());
        assert_eq!(browser.folder.directory.path, tmp.path());
        browser.press(Press::Character('w')).unwrap();
        browser.press(Press::Erase).unwrap();
        assert!(browser.folder.entries.is_empty());
        assert_eq!(browser.folder.directory.path, tmp.path());
    }

    #[test]
    fn folder_notifications_preserve_selection_and_cancel_stale_double_clicks() {
        use rustix::event::{poll, PollFd, Timespec};
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("drives");
        std::fs::create_dir(&dir).unwrap();
        let mut browser = browse(&dir);
        let wait = |browser: &Browser| {
            let fd = browser.folder.watch.as_ref().unwrap();
            let mut fds = [PollFd::new(fd, PollFlags::IN)];
            assert_eq!(poll(&mut fds, Some(&Timespec { tv_sec: 2, tv_nsec: 0 })).unwrap(), 1);
        };
        let card = dir.join("card");
        std::fs::create_dir(&card).unwrap();
        wait(&browser);
        browser.refresh();
        assert_eq!(browser.folder.current().unwrap().path, card);
        browser.click((15., 48.), Instant::now());
        std::fs::create_dir(dir.join("backup")).unwrap();
        wait(&browser);
        browser.refresh();
        assert_eq!(browser.folder.current().unwrap().path, card);
        assert!(!browser.click((15., 48.), Instant::now()));
        std::fs::remove_dir_all(&dir).unwrap();
        wait(&browser);
        browser.refresh();
        assert!(browser.folder.current().is_none());
        assert!(browser.folder.watch.is_none());
        assert!(browser.notice.contains("unavailable"));
        browser.press(Press::Erase).unwrap();
        assert_eq!(browser.folder.directory.path, temp.path());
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
    fn workstation_paths_have_overrides_for_other_installations() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("primary.ttf");
        let fallback = dir.path().join("fallback.ttf");
        std::fs::write(&fallback, []).unwrap();
        assert_eq!(default_font(&primary, &fallback), fallback);
        std::fs::write(&primary, []).unwrap();
        assert_eq!(default_font(&primary, &fallback), primary);
        assert_eq!(media_root(None), Path::new("/run/media"));
        assert_eq!(media_root(Some("/media".into())), Path::new("/media"));
        for mode in [Mode::Browse, Mode::See] {
            let args = ["--font", "explicit.ttf", "."].map(OsString::from);
            let Action::Launch(parsed) = options(mode, args.into_iter()).unwrap() else { panic!() };
            assert_eq!(parsed.font, Path::new("explicit.ttf"));
        }
    }

    #[test]
    fn examples_and_picker_help_use_the_parser() {
        for (mode, name) in [(Mode::Browse, "view"), (Mode::See, "see")] {
            let text = help(mode, name);
            let (_, invocation) = text.split_once("Example: ").unwrap();
            let args = invocation.split_whitespace().skip(1).map(OsString::from);
            assert!(matches!(options(mode, args), Ok(Action::Launch(_))));
        }
        for &(flag, mode, _) in PICKERS {
            let Action::Launch(parsed) = options(Mode::Browse, [flag.into()].into_iter()).unwrap() else { panic!() };
            assert!(parsed.mode == mode);
        }
    }

    #[test]
    fn chooser_version_requires_a_single_picker_and_preserves_literal_paths() {
        for &(flag, mode, _) in PICKERS {
            let args = ["--chooser-v1", flag, "--", "-dir"].map(OsString::from);
            let Action::Launch(parsed) = options(Mode::Browse, args.into_iter()).unwrap() else { panic!() };
            assert!(parsed.mode == mode);
            assert_eq!(parsed.path, std::env::current_dir().unwrap().join("-dir"));
        }
        for flags in ["--chooser-v1", "--chooser-v2 --pick", "--chooser-v1 --pick --save", "--chooser-v1 --chooser-v1 --directory"] {
            assert!(options(Mode::Browse, flags.split_whitespace().map(OsString::from)).is_err());
        }
        assert!(options(Mode::See, ["--chooser-v1", "--pick"].map(OsString::from).into_iter()).is_err());
    }

    #[test]
    fn picker_flags_do_not_compose_or_change_the_viewer_mode() {
        assert!(options(Mode::Browse, ["--pick".into(), "--save".into()].into_iter()).is_err());
        assert!(options(Mode::See, ["--directory".into()].into_iter()).is_err());
        assert!(options(Mode::See, std::iter::empty()).is_err());
    }
}
