//! Which device nodes a folder holds, and when to look at it again.

use rustix::fs::inotify::{self, WatchFlags};
use rustix::io::Errno;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long after a change the folder is looked at. A device brings several nodes, and their permissions come after
/// them, so one look then sees all of it. It also bounds how often a folder that keeps changing is read.
const SETTLE: Duration = Duration::from_millis(50);

/// Which file a path named. A node that is removed and made again is another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NodeId {
    device: u64,
    inode: u64,
}

impl NodeId {
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self { device: metadata.dev(), inode: metadata.ino() })
    }
}

/// Says when the nodes of a folder may have changed. What changed is found by listing them, so lost notices do no harm.
pub(crate) struct NodeWatch {
    folder: PathBuf,
    notices: Option<OwnedFd>,
    /// The watch on the folder that holds this one, while this one is gone.
    parent: Option<i32>,
    look_at: Option<Instant>,
}

impl NodeWatch {
    pub(crate) fn new(folder: &Path) -> Self {
        let notices = inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)
            .inspect_err(|error| eprintln!("TINYLAND_INPUT_WATCH_FAILED {error}"))
            .ok();
        Self { folder: folder.to_path_buf(), notices, parent: None, look_at: None }
    }

    /// The event nodes of the folder, in order.
    pub(crate) fn list(&self) -> Result<Vec<PathBuf>, String> {
        let folder = self.folder.display();
        let entries = match std::fs::read_dir(&self.folder) {
            // The kernel removes the folder with its last node.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries.map_err(|e| format!("read {folder}: {e}"))?,
        };
        let mut entries = entries
            .collect::<Result<Vec<_>, _>>().map_err(|e| format!("read input entry: {e}"))?;
        entries.sort_by_key(|e| e.path());
        Ok(entries.into_iter().filter(|e| e.file_name().as_encoded_bytes().starts_with(b"event")).map(|e| e.path()).collect())
    }

    /// Forgets every change up to now, for a caller that lists the folder next.
    pub(crate) fn start_over(&mut self) {
        self.look_at = None;
        self.noticed();
        // Watching the same folder again changes nothing, and a folder that was replaced needs a new watch. The end of a
        // watch, when its folder is removed, is a notice too.
        let mut watched = self.watch(&self.folder);
        if watched == Err(Errno::NOENT) {
            // It comes back with the next device. It may do so before the watch on its parent starts, so look again.
            if let Some(parent) = self.folder.parent() { self.parent = self.watch(parent).ok().flatten(); }
            watched = self.watch(&self.folder);
        }
        match watched {
            Ok(_) => {
                if let Some((notices, parent)) = self.notices.as_ref().zip(self.parent.take()) { let _ = inotify::remove_watch(notices, parent); }
            }
            Err(Errno::NOENT) if self.parent.is_some() => {}
            Err(error) => eprintln!("TINYLAND_INPUT_WATCH_FAILED {}: {error}", self.folder.display()),
        }
    }

    fn watch(&self, folder: &Path) -> Result<Option<i32>, Errno> {
        let Some(notices) = &self.notices else { return Ok(None) };
        let changes = WatchFlags::CREATE | WatchFlags::MOVED_TO | WatchFlags::ATTRIB;
        inotify::add_watch(notices, folder, changes | WatchFlags::ONLYDIR).map(Some)
    }

    /// Whether the folder changed a moment ago and is to be listed now.
    pub(crate) fn due(&mut self, now: Instant) -> bool {
        match self.look_at {
            None => {
                if self.noticed() { self.look_at = Some(now + SETTLE); }
                false
            }
            Some(at) if now < at => false,
            Some(_) => {
                self.start_over();
                true
            }
        }
    }

    /// What to poll for the next change. Further ones say nothing new while a look is already planned.
    pub(crate) fn poll_fd(&self) -> Option<BorrowedFd<'_>> {
        if self.look_at.is_some() { return None; }
        self.notices.as_ref().map(AsFd::as_fd)
    }

    pub(crate) fn wake(&self, now: Instant) -> Option<Duration> {
        self.look_at.map(|at| at.saturating_duration_since(now))
    }

    /// Takes the queued notices, up to the kernel's usual limit of them, and returns whether there were any.
    fn noticed(&self) -> bool {
        let Some(notices) = &self.notices else { return false };
        let mut chunk = [0u8; 4096];
        (0..128).take_while(|_| rustix::io::read(notices, &mut chunk).is_ok_and(|bytes| bytes > 0)).count() > 0
    }
}
