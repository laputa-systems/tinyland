use rustix::event::{PollFd, PollFlags};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

pub struct Shutdown {
    signal: Arc<AtomicUsize>,
    /// Readable from the first signal on. One that comes just before a wait would not end it otherwise.
    arrived: UnixStream,
    registrations: Vec<signal_hook::SigId>,
}

impl Shutdown {
    pub fn new() -> std::io::Result<Self> {
        let (arrived, tell) = UnixStream::pair()?;
        let mut shutdown = Self { signal: Arc::new(AtomicUsize::new(0)), arrived, registrations: Vec::new() };
        for signal in [signal_hook::consts::SIGHUP, signal_hook::consts::SIGINT,
            signal_hook::consts::SIGTERM, signal_hook::consts::SIGQUIT] {
            shutdown.registrations.push(signal_hook::flag::register_usize(signal, shutdown.signal.clone(), signal as usize)?);
            shutdown.registrations.push(signal_hook::low_level::pipe::register(signal, tell.try_clone()?)?);
        }
        Ok(shutdown)
    }

    /// What to wait for beside everything else, so that a signal ends the wait whenever it comes.
    pub fn poll_fd(&self) -> PollFd<'_> {
        PollFd::new(&self.arrived, PollFlags::IN)
    }

    pub fn signal(&self) -> Option<i32> {
        match self.signal.load(Ordering::SeqCst) { 0 => None, signal => Some(signal as i32) }
    }
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) { signal_hook::low_level::unregister(registration); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn termination_signal_reaches_shutdown_owner() {
        let shutdown = Shutdown::new().unwrap();
        let now = rustix::time::Timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(rustix::event::poll(&mut [shutdown.poll_fd()], Some(&now)), Ok(0));
        signal_hook::low_level::raise(signal_hook::consts::SIGTERM).unwrap();
        assert_eq!(shutdown.signal(), Some(signal_hook::consts::SIGTERM));
        // Also for a loop that looked at the signal just before it came.
        for _ in 0..2 { assert_eq!(rustix::event::poll(&mut [shutdown.poll_fd()], Some(&now)), Ok(1)); }
    }
}
