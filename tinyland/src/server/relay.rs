//! Passes messages between clients and the Wayland library, a bounded amount from each client in one turn of the loop.
//!
//! The library serves a client until its socket is empty, so a client that writes without a pause would keep it from
//! ever coming back to the others. It gets one end of a socket pair in place of the client's socket, and never finds
//! more there than the relay has put in. That is a small part at a time, so a client with costly requests can be left
//! for the next turn between two of them.

use rustix::event::{poll, PollFd, PollFlags};
use rustix::io::Errno;
use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage,
    SendFlags,
};
use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// What one read takes, and one turn from each client. The library reads and sends no more than this at once either.
pub(super) const MAX_BYTES: usize = 4096;
pub(super) const MAX_DESCRIPTORS: usize = 28;
/// What the library gets at once, and so how far a client can overrun [`MAX_TIME`]: two or three commits with damage.
pub(super) const PART: usize = 128;
/// How long one client is served in one turn before the rest of what was read from it waits for the next.
pub(super) const MAX_TIME: Duration = Duration::from_millis(2);
/// How long a client that is being disconnected has to read what was sent to it, which may be the reason.
pub(super) const LINGER: Duration = Duration::from_secs(1);
/// How soon to try again what could not be sent for a reason that no poll reports the end of.
pub(super) const RETRY: Duration = Duration::from_millis(10);

// How often the relays of this thread have read from a socket.
#[cfg(test)]
thread_local!(pub(super) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

enum Received {
    Something,
    Nothing,
    /// The other side is gone, and everything it sent has been taken.
    End,
}

/// What was read from one side and has yet to be sent to the other.
#[derive(Default)]
struct Passage {
    bytes: Vec<u8>,
    sent: usize,
    /// They arrived with these bytes and leave with the first of them.
    descriptors: Vec<OwnedFd>,
}

impl Passage {
    fn is_empty(&self) -> bool {
        self.sent == self.bytes.len()
    }

    fn clear(&mut self) {
        self.bytes.clear();
        self.sent = 0;
        self.descriptors.clear();
    }

    /// Reads once into an empty passage. The kernel ends a read at a message that carries descriptors, so they never
    /// arrive after the bytes they belong to.
    fn receive(&mut self, from: &UnixStream) -> Received {
        debug_assert!(self.is_empty());
        #[cfg(test)]
        READS.set(READS.get() + 1);
        self.clear();
        self.bytes.resize(MAX_BYTES, 0);
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_DESCRIPTORS))];
        let mut ancillary = RecvAncillaryBuffer::new(&mut space);
        let flags = RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC;
        let received = rustix::io::retry_on_intr(|| {
            recvmsg(from, &mut [IoSliceMut::new(&mut self.bytes)], &mut ancillary, flags)
        });
        let count = received.as_ref().map_or(0, |message| message.bytes);
        self.bytes.truncate(count);
        for message in ancillary.drain() {
            if let RecvAncillaryMessage::ScmRights(descriptors) = message {
                self.descriptors.extend(descriptors);
            }
        }
        // The space can hold one more than it was made for, depending on where it lies.
        self.descriptors.truncate(MAX_DESCRIPTORS);
        match received {
            Err(Errno::AGAIN) => Received::Nothing,
            _ if count == 0 => Received::End,
            _ => Received::Something,
        }
    }

    /// Sends what is left. After an error the rest stays.
    fn send(&mut self, to: &UnixStream) -> Result<(), Errno> {
        while !self.is_empty() {
            self.send_part(to, MAX_BYTES)?;
        }
        Ok(())
    }

    /// Sends at most `length` bytes of what is left.
    fn send_part(&mut self, to: &UnixStream, length: usize) -> Result<(), Errno> {
        let descriptors: Vec<_> = self.descriptors.iter().map(AsFd::as_fd).collect();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_DESCRIPTORS))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !descriptors.is_empty() {
            assert!(ancillary.push(SendAncillaryMessage::ScmRights(&descriptors)));
        }
        let end = self.bytes.len().min(self.sent + length);
        let part = [IoSlice::new(&self.bytes[self.sent..end])];
        let flags = SendFlags::DONTWAIT | SendFlags::NOSIGNAL;
        self.sent += rustix::io::retry_on_intr(|| sendmsg(to, &part, &mut ancillary, flags))?;
        self.descriptors.clear();
        Ok(())
    }
}

/// Whether a failed send means that the other side is gone, so that nothing more can reach it.
fn is_gone(error: Errno) -> bool {
    matches!(error, Errno::PIPE | Errno::CONNRESET)
}

pub(super) struct Relay {
    client: UnixStream,
    library: UnixStream,
    requests: Passage,
    events: Passage,
    /// The library did not take the last part.
    stuck: bool,
    /// The client has closed its side.
    ended: bool,
    /// The client's socket is full.
    full: bool,
    /// The last call passed events on, so the library has room for more.
    passed: bool,
    /// Set when the library has disconnected a client that has yet to read what was sent to it.
    closes_at: Option<Instant>,
    /// The process of the client, if it is known.
    pub(super) pid: Option<i32>,
}

/// Which of the sockets have something to read or have lost their other side.
fn readable<'a>(sockets: impl Iterator<Item = &'a UnixStream>) -> Vec<bool> {
    let mut fds: Vec<_> = sockets.map(|socket| PollFd::new(socket, PollFlags::IN)).collect();
    let at_once = rustix::time::Timespec { tv_sec: 0, tv_nsec: 0 };
    // Without an answer, a read from each will tell.
    let unknown = rustix::io::retry_on_intr(|| poll(&mut fds, Some(&at_once))).is_err();
    fds.iter().map(|fd| unknown || !fd.revents().is_empty()).collect()
}

/// Which of the relays have something to read from their clients. One call in place of a read from every silent client.
pub(super) fn with_requests<'a>(relays: impl Iterator<Item = &'a Relay>) -> Vec<bool> {
    readable(relays.map(|relay| &relay.client))
}

/// Which of the relays have something to read from the library.
pub(super) fn with_events<'a>(relays: impl Iterator<Item = &'a Relay>) -> Vec<bool> {
    readable(relays.map(|relay| &relay.library))
}

impl Relay {
    /// `library` is the end whose other half the library got.
    pub(super) fn new(client: UnixStream, library: UnixStream) -> Self {
        Relay {
            client,
            library,
            requests: Passage::default(),
            events: Passage::default(),
            stuck: false,
            ended: false,
            full: false,
            passed: false,
            closes_at: None,
            pid: None,
        }
    }

    fn takes_requests(&self) -> bool {
        self.requests.is_empty() && !self.ended && self.closes_at.is_none()
    }

    /// What to wait for. A client with more to say is readable at once, so the loop comes back for the rest.
    pub(super) fn poll_fd(&self) -> Option<PollFd<'_>> {
        let mut flags = PollFlags::empty();
        flags.set(PollFlags::IN, self.takes_requests());
        flags.set(PollFlags::OUT, self.full);
        (!flags.is_empty()).then(|| PollFd::new(&self.client, flags))
    }

    /// When to come back if nothing else happens. A send with descriptors also fails while too many are on their way
    /// between the sockets of one user, which another program can cause.
    pub(super) fn wake(&self) -> Option<Duration> {
        if !self.requests.is_empty() && !self.stuck {
            return Some(Duration::ZERO);
        }
        let retry = (!self.requests.is_empty() || !self.events.is_empty() && !self.full).then_some(RETRY);
        retry.into_iter().chain(self.closes_at.map(|end| end.saturating_duration_since(Instant::now()))).min()
    }

    /// Reads once from the client, unless something is left from the last turn.
    pub(super) fn take_requests(&mut self) {
        if self.takes_requests() {
            if let Received::End = self.requests.receive(&self.client) {
                self.ended = true;
                // The library still finds what was sent before, and then the end.
                let _ = self.library.shutdown(Shutdown::Write);
            }
        }
    }

    /// Passes a part of what was read on to the library. Returns whether there is something new for it.
    pub(super) fn pass_part(&mut self) -> bool {
        if self.requests.is_empty() {
            return false;
        }
        // The library empties its end after every part, so what cannot be sent now is tried again in a later turn.
        let sent = self.requests.send_part(&self.library, PART);
        if sent.is_err_and(is_gone) {
            self.requests.clear();
        }
        self.stuck = sent.is_err();
        sent.is_ok()
    }

    /// Passes everything the library has sent on to the client, as far as the client reads it: what is left from earlier,
    /// and then the rest, if there is something to read. Returns false when the library has disconnected the client and
    /// there is nothing left to do.
    pub(super) fn pass_events(&mut self, now: Instant, readable: bool) -> bool {
        self.full = false;
        self.passed = false;
        loop {
            let holds = !self.events.is_empty();
            match self.events.send(&self.client) {
                Ok(()) => self.passed |= holds,
                // Its last requests may still be waiting, so only what was meant for it is dropped.
                Err(error) if is_gone(error) => self.events.clear(),
                Err(error) => {
                    self.full = error == Errno::AGAIN;
                    break;
                }
            }
            if !readable {
                return true;
            }
            match self.events.receive(&self.library) {
                Received::Something => {}
                Received::Nothing => return true,
                Received::End => return false,
            }
        }
        if self.closes_at.is_none() && self.is_disconnected() {
            self.closes_at = Some(now + LINGER);
        }
        self.closes_at.is_none_or(|end| now < end)
    }

    /// Whether the last [`Relay::pass_events`] made room for what the library may still hold.
    pub(super) fn passed(&self) -> bool {
        self.passed
    }

    fn is_disconnected(&self) -> bool {
        let mut library = [PollFd::new(&self.library, PollFlags::empty())];
        let at_once = rustix::time::Timespec { tv_sec: 0, tv_nsec: 0 };
        poll(&mut library, Some(&at_once)).is_ok() && library[0].revents().contains(PollFlags::HUP)
    }
}
