use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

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

#[derive(Debug, PartialEq, Eq)]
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

#[derive(Debug)]
pub(super) struct Source {
    dir: Directory,
    pub path: PathBuf,
    stamp: Stamp,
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

    fn copy(&self, to: Directory, stop: &AtomicBool) -> io::Result<Undo> {
        let parent = self.checked()?;
        let mut input = File::from(fs::openat(&parent, self.name(), OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty())?);
        if Stamp::read(input.metadata()?)? != self.stamp { return Err(io::Error::other("Source changed")); }
        let destination = to.open()?;
        // An unnamed inode cannot leave a partial named copy on cancellation or power loss.
        let mut out = File::from(fs::openat(&destination, ".", OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC, Mode::RUSR | Mode::WUSR)?);
        let mut bytes = self.stamp.size;
        let mut chunk = vec![0; 128 * 1024];
        while bytes > 0 {
            cancelled(stop)?;
            let count = bytes.min(chunk.len() as u64) as usize;
            input.read_exact(&mut chunk[..count])?;
            out.write_all(&chunk[..count])?;
            bytes -= count as u64;
        }
        out.sync_all()?;
        self.checked()?;
        to.open()?;
        cancelled(stop)?;
        let fd = format!("/proc/self/fd/{}", out.as_raw_fd());
        fs::linkat(fs::CWD, fd.as_str(), &destination, self.name(), AtFlags::SYMLINK_FOLLOW)?;
        let result = Source { path: to.path.join(self.name()), dir: to, stamp: Stamp::read(out.metadata()?)? };
        Ok(Undo { result, original: None })
    }
}

fn cancelled(stop: &AtomicBool) -> io::Result<()> {
    if stop.load(Ordering::Relaxed) { Err(io::Error::other("Copy cancelled")) } else { Ok(()) }
}

#[derive(Debug)]
pub(super) struct Undo {
    pub result: Source,
    original: Option<(Directory, PathBuf)>,
}

impl Undo {
    pub fn restore(&self) -> io::Result<String> {
        if let Some((dir, path)) = &self.original {
            self.result.relocate(dir, component(path)?)?;
            return Ok("Restored original name and folder".into());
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
    worker: Option<JoinHandle<io::Result<Undo>>>,
}

impl CopyJob {
    pub fn start(source: Source, to: Directory) -> io::Result<Self> {
        let (wake, signal) = UnixStream::pair()?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = std::thread::Builder::new().name("file-copy".into()).spawn(move || {
            let result = source.copy(to, &flag);
            drop(signal);
            result
        })?;
        Ok(Self { wake, stop, worker: Some(worker) })
    }

    pub fn cancel(&self) { self.stop.store(true, Ordering::Relaxed); }

    pub fn finish(mut self) -> io::Result<Undo> {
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
        assert!(file.copy(dir.clone(), &AtomicBool::new(true)).is_err());
        assert_eq!(fs::read_dir(into.path()).unwrap().count(), 0);
        let job = CopyJob::start(file, dir.clone()).unwrap();
        let undo = job.finish().unwrap();
        assert_eq!(fs::read(&target).unwrap(), data);
        assert!(source(from.path()).copy(dir, &AtomicBool::new(false)).is_err());
        undo.restore().unwrap();
        assert!(!target.exists());
        let recovered = fs::read_dir(into.path()).unwrap().next().unwrap().unwrap().path();
        assert_eq!(fs::read(recovered).unwrap(), data);
        assert_eq!(fs::read(from.path().join("a")).unwrap(), data);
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
        assert!(file.copy(dir, &AtomicBool::new(false)).is_err());
        assert!(!mount.join("a").exists());
        fs::remove_file(&path).unwrap();
        symlink("other", &path).unwrap();
        assert!(file.relocate(&file.dir, OsStr::new("b")).is_err());
        assert!(Source::capture(&Folder::load(from.path().into()).unwrap()).is_err());
    }
}
