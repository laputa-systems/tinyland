//! A limit for a system call that waits in the kernel without one, but gives up when a signal arrives.

use std::ptr;
use std::sync::Once;
use std::time::Duration;

/// How long the call may wait. It can be twice that when the first signal comes just before the call.
pub(crate) const WAIT: Duration = Duration::from_millis(2);

/// Interrupts this thread's system calls every [`WAIT`] until it is dropped.
///
/// The process's real-time timer sends `SIGALRM`, which the kernel hands to the main thread if there is more than one.
/// Neither the timer nor the handler reaches a program that this process starts.
pub(crate) struct Limit(());

extern "C" fn interrupt(_: libc::c_int) {}

impl Limit {
    pub(crate) fn start() -> Self {
        static HANDLER: Once = Once::new();
        HANDLER.call_once(|| {
            // SAFETY: all zeros is a valid action without flags, so the call isn't restarted, and the handler does
            // nothing.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
                libc::sigaction(libc::SIGALRM, &action, ptr::null_mut());
            }
        });
        // Whoever started the process may have left the signal blocked.
        // SAFETY: the set is initialized before it is used.
        unsafe {
            let mut signals: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut signals);
            libc::sigaddset(&mut signals, libc::SIGALRM);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &signals, ptr::null_mut());
        }
        set_timer(WAIT);
        Self(())
    }
}

impl Drop for Limit {
    fn drop(&mut self) {
        set_timer(Duration::ZERO);
    }
}

fn set_timer(every: Duration) {
    // Repeated, because the first signal may come before the call has begun to wait.
    let every = libc::timeval { tv_sec: 0, tv_usec: every.subsec_micros().into() };
    let timer = libc::itimerval { it_interval: every, it_value: every };
    // SAFETY: `timer` is valid, and the old value isn't asked for.
    unsafe { libc::setitimer(libc::ITIMER_REAL, &timer, ptr::null_mut()) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::time::Instant;

    #[test]
    fn a_call_that_waits_is_interrupted_even_if_the_signal_was_blocked() {
        let (reader, writer) = std::io::pipe().unwrap();
        // The handler is set up by now, whatever other tests do during the fork.
        drop(Limit::start());
        // SAFETY: the child has one thread, so the signals are its own, and it makes only system calls before `_exit`.
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            unsafe {
                let mut all: libc::sigset_t = std::mem::zeroed();
                libc::sigfillset(&mut all);
                libc::pthread_sigmask(libc::SIG_BLOCK, &all, ptr::null_mut());
                let limit = Limit::start();
                let mut byte = 0_u8;
                let count = libc::read(reader.as_raw_fd(), ptr::from_mut(&mut byte).cast(), 1);
                let interrupted = count < 0 && *libc::__errno_location() == libc::EINTR;
                drop(limit);
                libc::_exit(if interrupted { 0 } else { 1 });
            }
        }
        let started = Instant::now();
        let mut status = 0;
        // SAFETY: the child is this test's own and not reaped yet, and `status` is valid.
        while unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) } == 0 {
            if started.elapsed() > Duration::from_secs(5) {
                unsafe { libc::kill(child, libc::SIGKILL) };
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(status, 0, "the call waited for {:?}", started.elapsed());
        drop(writer);
    }
}
