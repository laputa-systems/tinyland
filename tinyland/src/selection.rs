use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_server::backend::ObjectId;
use wayland_server::protocol::{wl_data_device, wl_data_source};

const MAX_TRANSFERS: usize = 16;
/// How long a reader may take nothing before it is given up.
const TRANSFER_IDLE_LIMIT: Duration = Duration::from_secs(5);
const MAX_KEPT_BYTES: usize = 16 * 1024 * 1024;
const TEXT_TYPES: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];
/// Kept if there is no text. Programs that take pictures all read it.
const PICTURE_TYPES: [&str; 1] = ["image/png"];

#[derive(Debug)]
pub(crate) struct DataSourceData {
    pub resource: wl_data_source::WlDataSource,
    pub mime_types: Vec<String>,
}

impl DataSourceData {
    /// The type in which the compositor keeps what this source has.
    fn kept_type(&self) -> Option<&'static str> {
        TEXT_TYPES.into_iter().chain(PICTURE_TYPES).find(|mime| self.mime_types.iter().any(|offered| offered == mime))
    }
}

/// Text or a picture that the compositor holds, and the types in which it is offered.
#[derive(Clone, Debug)]
pub(crate) struct Held {
    pub bytes: Arc<[u8]>,
    pub types: &'static [&'static str],
}

impl Held {
    pub(crate) fn text(bytes: Arc<[u8]>) -> Self { Self { bytes, types: &TEXT_TYPES } }
}

#[derive(Debug)]
pub(crate) enum Offer {
    Client(wl_data_source::WlDataSource),
    Host(Held),
}

/// Text or a picture on its way to a program that pastes. It arrives whole even if the program has destroyed the offer
/// meanwhile, as toolkits do when they hear of the next one, or if something else is copied.
#[derive(Debug)]
pub(crate) struct Transfer {
    fd: OwnedFd,
    bytes: Arc<[u8]>,
    written: usize,
    pub(crate) deadline: Instant,
}

/// The selected text or picture as the compositor holds it, so that it outlives the client that offered it.
#[derive(Debug, Default)]
enum Kept {
    #[default]
    Nothing,
    Reading { mime: &'static str, fd: OwnedFd, bytes: Vec<u8> },
    Whole { mime: &'static str, bytes: Arc<[u8]> },
}

#[derive(Debug, Default)]
pub(crate) struct SelectionState {
    pub sources: HashMap<ObjectId, DataSourceData>,
    pub devices: HashMap<ObjectId, wl_data_device::WlDataDevice>,
    pub offers: HashMap<ObjectId, Offer>,
    /// Devices whose client reached the limit of offers, which is logged once for each.
    pub without_offers: HashSet<ObjectId>,
    pub selection: Option<ObjectId>,
    pub host: Option<Held>,
    pub transfers: Vec<Transfer>,
    kept: Kept,
}

impl SelectionState {
    pub(crate) fn replace(&mut self, next: Option<ObjectId>) {
        if let Some(id) = self.selection.take() {
            if let Some(old) = self.sources.get(&id) { old.resource.cancelled(); }
        }
        self.offers.retain(|_, offer| matches!(offer, Offer::Client(_)));
        self.host = None;
        self.selection = next;
        self.kept = Kept::Nothing;
        if let Err(error) = self.keep() { eprintln!("clipboard copy: {error}"); }
    }

    fn keep(&mut self) -> rustix::io::Result<()> {
        let Some(source) = self.selection.as_ref().and_then(|id| self.sources.get(id)) else { return Ok(()); };
        let Some(mime) = source.kept_type() else { return Ok(()); };
        let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        rustix::fs::fcntl_setfl(&reader, rustix::fs::OFlags::NONBLOCK)?;
        source.resource.send(mime.into(), writer.as_fd());
        self.kept = Kept::Reading { mime, fd: reader, bytes: Vec::new() };
        Ok(())
    }

    fn read_kept(&mut self) {
        let Kept::Reading { mime, fd, bytes } = &mut self.kept else { return; };
        let mut chunk = [0; 65536];
        loop {
            match rustix::io::read(&*fd, &mut chunk) {
                Ok(0) if bytes.is_empty() => break,
                Ok(0) => {
                    self.kept = Kept::Whole { mime, bytes: Arc::from(std::mem::take(bytes)) };
                    return;
                }
                Ok(count) if bytes.len() + count > MAX_KEPT_BYTES => break,
                Ok(count) => bytes.extend_from_slice(&chunk[..count]),
                Err(rustix::io::Errno::INTR) => {}
                Err(rustix::io::Errno::AGAIN) => return,
                Err(_) => break,
            }
        }
        self.kept = Kept::Nothing;
    }

    /// What a source has in this type, if it has handed it over. Whoever pastes it need not wait for a program that hangs.
    pub(crate) fn kept_of(&self, source: &ObjectId, mime_type: &str) -> Option<Arc<[u8]>> {
        let Kept::Whole { mime, bytes } = &self.kept else { return None; };
        (self.selection.as_ref() == Some(source) && *mime == mime_type).then(|| bytes.clone())
    }

    /// Forgets a source. Text or a picture it had already handed over stays on offer; returns whether the selection changed.
    pub(crate) fn remove_source(&mut self, id: &ObjectId) -> bool {
        self.sources.remove(id);
        if self.selection.as_ref() != Some(id) { return false; }
        self.selection = None;
        self.read_kept();
        if let Kept::Whole { mime, bytes } = std::mem::take(&mut self.kept) {
            self.host = Some(Held { bytes, types: if TEXT_TYPES.contains(&mime) { &TEXT_TYPES } else { &PICTURE_TYPES } });
        }
        true
    }

    /// Starts to hand text or a picture over. Gives the descriptor back if it is not the writing end of a pipe or too many pastes are under way.
    pub(crate) fn receive_host(&mut self, fd: OwnedFd, bytes: Arc<[u8]>) -> Result<(), OwnedFd> {
        use rustix::fs::{FileType, OFlags};
        let writable_pipe = || {
            let pipe = FileType::from_raw_mode(rustix::fs::fstat(&fd)?.st_mode) == FileType::Fifo;
            let flags = rustix::fs::fcntl_getfl(&fd)?;
            if !pipe || !flags.intersects(OFlags::WRONLY | OFlags::RDWR) { return Ok(false); }
            rustix::fs::fcntl_setfl(&fd, flags | OFlags::NONBLOCK)?;
            rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
            rustix::io::Result::Ok(true)
        };
        if self.transfers.len() >= MAX_TRANSFERS || writable_pipe() != Ok(true) { return Err(fd); }
        self.transfers.push(Transfer { fd, bytes, written: 0, deadline: Instant::now() + TRANSFER_IDLE_LIMIT });
        Ok(())
    }

    pub(crate) fn poll_fds(&self) -> Vec<rustix::event::PollFd<'_>> {
        let reading = match &self.kept {
            Kept::Reading { fd, .. } => Some(rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)),
            Kept::Nothing | Kept::Whole { .. } => None,
        };
        self.transfers.iter().map(|transfer| rustix::event::PollFd::new(&transfer.fd, rustix::event::PollFlags::OUT)).chain(reading).collect()
    }

    /// When a reader that takes nothing is given up.
    pub(crate) fn wake(&self, now: Instant) -> Option<Duration> {
        self.transfers.iter().map(|transfer| transfer.deadline.saturating_duration_since(now)).min()
    }

    pub(crate) fn service_transfers(&mut self) {
        self.read_kept();
        let now = Instant::now();
        self.transfers.retain_mut(|transfer| {
            if now >= transfer.deadline { return false; }
            while transfer.written < transfer.bytes.len() {
                match rustix::io::write(&transfer.fd, &transfer.bytes[transfer.written..]) {
                    Ok(0) => return false,
                    Ok(n) => {
                        transfer.written += n;
                        transfer.deadline = now + TRANSFER_IDLE_LIMIT;
                    }
                    Err(rustix::io::Errno::AGAIN) => return true,
                    Err(rustix::io::Errno::INTR) => return true,
                    Err(_) => return false,
                }
            }
            false
        });
    }
}
