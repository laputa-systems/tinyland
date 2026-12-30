use rustix::io::Errno;
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use std::ffi::OsStr;
use std::fs::{File, FileTimes, Metadata, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

pub(super) const RESTORED: &str = "Restored original name and folder";
const SYNC_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Directory {
    pub path: PathBuf,
    device: u64,
    inode: u64,
}

impl Directory {
    pub fn capture(path: &Path) -> io::Result<Self> {
        let meta = path.metadata()?;
        Ok(Self { path: path.into(), device: meta.dev(), inode: meta.ino() })
    }

    fn open(&self) -> io::Result<File> {
        let dir = File::from(fs::open(&self.path, OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::RDONLY, Mode::empty())?);
        let meta = dir.metadata()?;
        if meta.dev() != self.device || meta.ino() != self.inode {
            return Err(io::Error::other("Folder changed. Refresh and try again"));
        }
        Ok(dir)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    change: (i64, i64),
    size: u64,
}

impl Stamp {
    fn read(meta: Metadata) -> io::Result<Self> {
        if !meta.is_file() { return Err(io::Error::other("Select a regular file")); }
        Ok(Self { device: meta.dev(), inode: meta.ino(), change: (meta.ctime(), meta.ctime_nsec()), size: meta.len() })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Source {
    dir: Directory,
    pub path: PathBuf,
    stamp: Stamp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Transfer { Copy, Move }

/// A copy that is not complete yet.
struct Stage {
    file: File,
    /// Absent if the filesystem can hold a file without a name.
    name: Option<String>,
}

impl Stage {
    fn open(destination: &File) -> io::Result<Self> {
        // An unnamed inode cannot leave a partial copy on cancellation or power loss.
        match fs::openat(destination, ".", OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC, Mode::RUSR | Mode::WUSR) {
            Ok(file) => Ok(Self { file: file.into(), name: None }),
            Err(Errno::OPNOTSUPP | Errno::ISDIR) => Self::named(destination),
            Err(error) => Err(error.into()),
        }
    }

    /// FAT and exFAT have no unnamed files. The name shows what an interruption leaves behind.
    fn named(destination: &File) -> io::Result<Self> {
        for number in 0..64 {
            let name = format!(".view-partial-{number}");
            match fs::openat(destination, name.as_str(), OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::RUSR | Mode::WUSR) {
                Ok(file) => return Ok(Self { file: file.into(), name: Some(name) }),
                Err(Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::other("Too many interrupted copies. Delete .view-partial files in the destination folder"))
    }

    fn publish(&self, destination: &File, name: &OsStr) -> io::Result<()> {
        if let Some(staged) = &self.name {
            fs::renameat_with(destination, staged.as_str(), destination, name, RenameFlags::NOREPLACE)?;
        } else {
            let fd = format!("/proc/self/fd/{}", self.file.as_raw_fd());
            fs::linkat(fs::CWD, fd.as_str(), destination, name, AtFlags::SYMLINK_FOLLOW)?;
        }
        Ok(())
    }

    /// Returns once the device holds the copy under its final name.
    fn settle(&self, destination: &File) -> io::Result<()> {
        // vfat does not write a rename when its directory is synchronized. The second call flushes the device cache.
        if self.name.is_some() { fs::syncfs(destination)?; }
        destination.sync_all()
    }

    fn discard(&self, destination: &File, error: io::Error) -> io::Error {
        let Some(name) = &self.name else { return error };
        match fs::unlinkat(destination, name.as_str(), AtFlags::empty()) {
            Ok(()) => error,
            Err(_) => io::Error::other(format!("{error}. {name} may remain in the destination folder")),
        }
    }
}

fn component(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(|| io::Error::other("Expected a file name"))
}

fn inspect(dir: &File, path: &Path) -> io::Result<Stamp> {
    let handle = fs::openat(dir, component(path)?, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
    Stamp::read(File::from(handle).metadata()?)
}

impl Source {
    pub fn capture(folder: &super::Folder) -> io::Result<Self> {
        let path = folder.current().ok_or_else(|| io::Error::other("Select a file"))?.path.clone();
        let dir = folder.directory.clone();
        let stamp = inspect(&dir.open()?, &path)?;
        Ok(Self { dir, path, stamp })
    }

    pub fn name(&self) -> &OsStr {
        self.path.file_name().expect("source has a file name")
    }

    fn checked(&self) -> io::Result<File> {
        let parent = self.dir.open()?;
        if inspect(&parent, &self.path)? != self.stamp {
            return Err(io::Error::other("File changed. Select it again"));
        }
        Ok(parent)
    }

    pub fn relocate(&self, to: &Directory, name: &OsStr) -> io::Result<Undo> {
        if Path::new(name).file_name() != Some(name) { return Err(io::Error::other("Enter a single file name")); }
        let destination = to.open()?;
        let parent = self.checked()?;
        fs::renameat_with(&parent, self.name(), &destination, name, RenameFlags::NOREPLACE)?;
        let path = to.path.join(name);
        let stamp = inspect(&destination, &path)?;
        if (stamp.device, stamp.inode) != (self.stamp.device, self.stamp.inode) {
            return Err(io::Error::other("File changed during move. Check both folders"));
        }
        let result = Source { dir: to.clone(), path, stamp };
        Ok(Undo { result, original: Some((self.dir.clone(), self.path.clone())) })
    }

    fn transfer(&self, to: Directory, transfer: Transfer, stop: &AtomicBool) -> io::Result<Transferred> {
        let destination = to.open()?;
        let stage = Stage::open(&destination)?;
        self.transfer_through(stage, &destination, to, transfer, stop)
    }

    fn transfer_through(&self, stage: Stage, destination: &File, to: Directory, transfer: Transfer, stop: &AtomicBool) -> io::Result<Transferred> {
        self.fill(&stage.file, transfer, stop)
            .and_then(|()| to.open())
            .and_then(|_| cancelled(stop))
            .and_then(|()| stage.publish(destination, self.name()))
            .map_err(|error| stage.discard(destination, error))?;
        let result = Source { path: to.path.join(self.name()), dir: to, stamp: Stamp::read(stage.file.metadata()?)? };
        // The original goes only after the device has confirmed the copy and its name.
        let settled = match stage.settle(destination) {
            Err(error) => Err(format!("Copied, but the device did not confirm it: {error}")),
            Ok(()) if transfer == Transfer::Move => self.remove().map_err(|error| format!("Copied, but the original was not removed: {error}")),
            Ok(()) => return Ok(Transferred { undo: Undo { result, original: None }, warning: None }),
        };
        let original = settled.is_ok().then(|| (self.dir.clone(), self.path.clone()));
        Ok(Transferred { undo: Undo { result, original }, warning: settled.err() })
    }

    fn remove(&self) -> io::Result<()> {
        // Taking the name first shows whether another writer has replaced the file.
        let parked = self.relocate(&self.dir, OsStr::new(&format!(".view-moved-{}", self.stamp.inode)))?.result;
        fs::unlinkat(&parked.dir.open()?, parked.name(), AtFlags::empty())?;
        Ok(())
    }

    fn fill(&self, mut out: &File, transfer: Transfer, stop: &AtomicBool) -> io::Result<()> {
        let parent = self.checked()?;
        let mut input = File::from(fs::openat(&parent, self.name(), OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty())?);
        let meta = input.metadata()?;
        let (mode, modified) = (meta.mode() & 0o777, meta.modified()?);
        if Stamp::read(meta)? != self.stamp { return Err(io::Error::other("Source changed")); }
        let mut bytes = self.stamp.size;
        let mut chunk = vec![0; 128 * 1024];
        while bytes > 0 {
            cancelled(stop)?;
            let count = bytes.min(chunk.len() as u64) as usize;
            input.read_exact(&mut chunk[..count])?;
            out.write_all(&chunk[..count])?;
            bytes -= count as u64;
            // A slow device would otherwise take its data in one sync that cannot be cancelled.
            if bytes > 0 && bytes % SYNC_BYTES < count as u64 { out.sync_data()?; }
        }
        if transfer == Transfer::Move {
            // FAT and exFAT take their modes from the mount.
            match out.set_permissions(Permissions::from_mode(mode)) {
                Err(error) if !matches!(error.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported) => return Err(error),
                _ => {}
            }
            out.set_times(FileTimes::new().set_modified(modified))?;
        }
        out.sync_all()?;
        self.checked()?;
        Ok(())
    }
}

fn cancelled(stop: &AtomicBool) -> io::Result<()> {
    if stop.load(Ordering::Relaxed) { Err(io::Error::other("Copy cancelled")) } else { Ok(()) }
}

#[derive(Debug)]
pub(super) struct Transferred {
    pub undo: Undo,
    pub warning: Option<String>,
}

#[derive(Debug)]
pub(super) struct Undo {
    pub result: Source,
    original: Option<(Directory, PathBuf)>,
}

impl Undo {
    /// Move the file back when its original folder is on another filesystem.
    pub fn restore_across(&self) -> io::Result<CopyJob> {
        let (dir, _) = self.original.as_ref().ok_or_else(|| io::Error::other("Nothing to move back"))?;
        CopyJob::start(self.result.clone(), dir.clone(), Transfer::Move)
    }

    pub fn restore(&self) -> io::Result<String> {
        if let Some((dir, path)) = &self.original {
            self.result.relocate(dir, component(path)?)?;
            return Ok(RESTORED.into());
        }
        // Keep the copy recoverable even if another writer races the last identity check.
        let name = format!(".view-undo-{}", self.result.stamp.inode);
        self.result.relocate(&self.result.dir, OsStr::new(&name))?;
        Ok(format!("Copy parked as {name} in the destination folder"))
    }
}

pub(super) struct CopyJob {
    pub wake: UnixStream,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<Transferred>>>,
}

impl CopyJob {
    pub fn start(source: Source, to: Directory, transfer: Transfer) -> io::Result<Self> {
        let (wake, signal) = UnixStream::pair()?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = std::thread::Builder::new().name("file-copy".into()).spawn(move || {
            let result = source.transfer(to, transfer, &flag);
            drop(signal);
            result
        })?;
        Ok(Self { wake, stop, worker: Some(worker) })
    }

    pub fn cancel(&self) { self.stop.store(true, Ordering::Relaxed); }

    pub fn finish(mut self) -> io::Result<Transferred> {
        self.worker.take().expect("one copy worker").join().map_err(|_| io::Error::other("Copy worker failed"))?
    }
}

impl Drop for CopyJob {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::Folder;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn source(path: &Path) -> Source {
        Source::capture(&Folder::load(path.into()).unwrap()).unwrap()
    }

    #[test]
    fn undo_requires_both_the_same_file_and_a_free_original_name() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("a");
        fs::write(&path, b"original").unwrap();
        let file = source(temp.path());
        for bad in [".", "..", "../escaped", "a/b", "", "a"] {
            assert!(file.relocate(&file.dir, OsStr::new(bad)).is_err());
        }
        let undo = file.relocate(&file.dir, OsStr::new("b")).unwrap();
        fs::write(&path, b"new").unwrap();
        assert!(undo.restore().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_file(&path).unwrap();
        undo.restore().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original");
        let file = source(temp.path());
        let moved = tempfile::tempdir().unwrap();
        let dest = Directory::capture(moved.path()).unwrap();
        let undo = file.relocate(&dest, file.name()).unwrap();
        fs::write(&undo.result.path, b"changed").unwrap();
        assert!(undo.restore().is_err());
        assert!(!path.exists());
    }

    #[test]
    fn copy_publishes_only_complete_bytes_and_undo_keeps_a_recoverable_copy() {
        let from = tempfile::tempdir().unwrap();
        let into = tempfile::tempdir().unwrap();
        let data = vec![35; 350_000];
        fs::write(from.path().join("a"), &data).unwrap();
        let dir = Directory::capture(into.path()).unwrap();
        let target = into.path().join("a");
        let file = source(from.path());
        assert!(file.transfer(dir.clone(), Transfer::Copy, &AtomicBool::new(true)).is_err());
        assert_eq!(fs::read_dir(into.path()).unwrap().count(), 0);
        let job = CopyJob::start(file, dir.clone(), Transfer::Copy).unwrap();
        let undo = job.finish().unwrap().undo;
        assert_eq!(fs::read(&target).unwrap(), data);
        assert!(source(from.path()).transfer(dir, Transfer::Copy, &AtomicBool::new(false)).is_err());
        undo.restore().unwrap();
        assert!(!target.exists());
        let recovered = fs::read_dir(into.path()).unwrap().next().unwrap().unwrap().path();
        assert_eq!(fs::read(recovered).unwrap(), data);
        assert_eq!(fs::read(from.path().join("a")).unwrap(), data);
    }

    /// Two folders on different filesystems. Set TINYLAND_TEST_MEDIA to a mounted FAT or exFAT device to test that one.
    fn two_filesystems() -> (tempfile::TempDir, tempfile::TempDir) {
        let media = std::env::var_os("TINYLAND_TEST_MEDIA").unwrap_or_else(|| "/dev/shm".into());
        let (disk, device) = (tempfile::tempdir().unwrap(), tempfile::tempdir_in(media).unwrap());
        assert_ne!(disk.path().metadata().unwrap().dev(), device.path().metadata().unwrap().dev());
        (disk, device)
    }

    fn names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn a_move_to_another_filesystem_keeps_the_original_until_the_copy_is_complete_and_can_be_undone() {
        let (disk, device) = two_filesystems();
        let data = vec![7; 350_000];
        let path = disk.path().join("a");
        fs::write(&path, &data).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
        let (home, media) = (Directory::capture(disk.path()).unwrap(), Directory::capture(device.path()).unwrap());
        let file = source(disk.path());
        assert_eq!(file.relocate(&media, file.name()).unwrap_err().kind(), io::ErrorKind::CrossesDevices);
        assert!(file.transfer(media.clone(), Transfer::Move, &AtomicBool::new(true)).is_err());
        assert_eq!((names(disk.path()), names(device.path())), (vec!["a".into()], vec![]));

        let moved = file.transfer(media.clone(), Transfer::Move, &AtomicBool::new(false)).unwrap();
        assert_eq!(moved.warning, None);
        assert_eq!((names(disk.path()), names(device.path())), (vec![], vec!["a".into()]));
        assert_eq!(fs::read(device.path().join("a")).unwrap(), data);
        assert_eq!(moved.undo.result.dir, media);
        assert_eq!(moved.undo.restore().unwrap_err().kind(), io::ErrorKind::CrossesDevices);

        fs::write(&path, b"new").unwrap();
        assert!(moved.undo.restore_across().unwrap().finish().is_err());
        assert_eq!((fs::read(&path).unwrap(), names(device.path())), (b"new".to_vec(), vec!["a".into()]));
        fs::remove_file(&path).unwrap();
        let back = moved.undo.restore_across().unwrap().finish().unwrap();
        assert_eq!((back.warning, back.undo.result.dir), (None, home));
        assert_eq!((names(disk.path()), names(device.path())), (vec!["a".into()], vec![]));
        assert_eq!(fs::read(&path).unwrap(), data);
        assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
        if std::env::var_os("TINYLAND_TEST_MEDIA").is_none() {
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o640);
        }
    }

    /// Move 64 MiB between filesystems and print COPYING when the device at TINYLAND_TEST_MEDIA has to go.
    fn pulled(from: &Path, to: &Path) -> io::Error {
        let path = from.join("a");
        fs::write(&path, vec![7; 64 << 20]).unwrap();
        let written = File::open(&path).unwrap();
        written.sync_all().unwrap();
        rustix::fs::fadvise(&written, 0, None, rustix::fs::Advice::DontNeed).unwrap();
        drop(written);
        let job = CopyJob::start(source(from), Directory::capture(to).unwrap(), Transfer::Move).unwrap();
        println!("COPYING");
        job.finish().unwrap_err()
    }

    #[test]
    #[ignore = "unplug the device at TINYLAND_TEST_MEDIA when this prints COPYING"]
    fn a_destination_pulled_during_a_move_keeps_the_original() {
        let (disk, device) = two_filesystems();
        println!("{}", pulled(disk.path(), device.path()));
        assert_eq!(names(disk.path()), ["a"]);
        assert_eq!(fs::read(disk.path().join("a")).unwrap(), vec![7; 64 << 20]);
        assert!(!device.path().join("a").exists());
    }

    #[test]
    #[ignore = "unplug the device at TINYLAND_TEST_MEDIA when this prints COPYING"]
    fn a_source_pulled_during_a_move_leaves_nothing_at_the_destination() {
        let (disk, device) = two_filesystems();
        println!("{}", pulled(device.path(), disk.path()));
        assert_eq!(names(disk.path()), Vec::<String>::new());
    }

    #[test]
    fn a_named_stage_never_replaces_a_file_and_is_removed_when_the_copy_fails() {
        let (disk, device) = two_filesystems();
        fs::write(disk.path().join("a"), b"memo").unwrap();
        fs::write(device.path().join(".view-partial-0"), b"interrupted").unwrap();
        let file = source(disk.path());
        let media = Directory::capture(device.path()).unwrap();
        let through = |stop| {
            let destination = media.open().unwrap();
            let stage = Stage::named(&destination).unwrap();
            assert_eq!(stage.name.as_deref(), Some(".view-partial-1"));
            file.transfer_through(stage, &destination, media.clone(), Transfer::Copy, &AtomicBool::new(stop))
        };
        assert!(through(true).is_err());
        assert_eq!(names(device.path()), [".view-partial-0"]);
        through(false).unwrap();
        assert_eq!(fs::read(device.path().join("a")).unwrap(), b"memo");
        fs::write(device.path().join("a"), b"theirs").unwrap();
        assert!(through(false).is_err());
        assert_eq!(fs::read(device.path().join("a")).unwrap(), b"theirs");
        assert_eq!(fs::read(device.path().join(".view-partial-0")).unwrap(), b"interrupted");
        assert_eq!(names(device.path()).len(), 2);
    }

    #[test]
    fn replaced_devices_and_symlinks_do_not_redirect_pastes() {
        let from = tempfile::tempdir().unwrap();
        let media = tempfile::tempdir().unwrap();
        let path = from.path().join("a");
        fs::write(&path, b"source").unwrap();
        let file = source(from.path());
        let mount = media.path().join("flash");
        fs::create_dir(&mount).unwrap();
        let dir = Directory::capture(&mount).unwrap();
        fs::rename(&mount, media.path().join("old")).unwrap();
        fs::create_dir(&mount).unwrap();
        assert!(file.relocate(&dir, file.name()).is_err());
        assert!(file.transfer(dir, Transfer::Copy, &AtomicBool::new(false)).is_err());
        assert!(!mount.join("a").exists());
        fs::remove_file(&path).unwrap();
        symlink("other", &path).unwrap();
        assert!(file.relocate(&file.dir, OsStr::new("b")).is_err());
        assert!(Source::capture(&Folder::load(from.path().into()).unwrap()).is_err());
    }
}
