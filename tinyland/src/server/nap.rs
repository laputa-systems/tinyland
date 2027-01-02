//! How long a session loop sleeps between its turns.

use rustix::event::{poll, PollFd, PollFlags};
use rustix::time::{timerfd_create, timerfd_settime, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec};
use std::os::fd::OwnedFd;
use std::time::Duration;

/// How soon a turn in which something happened is followed by another one. It sees to what that turn left for the next.
const SETTLE: Duration = Duration::from_millis(500);

/// Crabc's allocator keeps what was freed a moment ago until a second pass, 100 ms or more after the first.
#[cfg(feature = "crabc-idle")]
const SECOND_PASS: Duration = Duration::from_millis(200);

/// How often a session that never comes to rest gives free memory back, as one does while a client animates.
#[cfg(feature = "crabc-idle")]
const BUSY_PASS: Duration = Duration::from_secs(5);

pub(super) struct Nap {
    /// Set to when an idle session is to be locked. A timeout stands still while the machine sleeps, and this does not.
    lock_timer: OwnedFd,
    lock_at: Option<Duration>,
    /// Nothing has happened for a while, so only what is waited for ends the sleep.
    settled: bool,
    #[cfg(feature = "crabc-idle")]
    released: std::time::Instant,
}

impl Nap {
    pub(super) fn new() -> Result<Self, String> {
        let lock_timer = timerfd_create(TimerfdClockId::Boottime, TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK)
            .map_err(|error| format!("lock timer: {error}"))?;
        Ok(Nap {
            lock_timer,
            lock_at: None,
            settled: false,
            #[cfg(feature = "crabc-idle")]
            released: std::time::Instant::now(),
        })
    }

    /// Sleeps until one of `fds` is ready, for `wake` at most, or until `lock_at`, counted from the start of the machine.
    /// A signal ends the sleep with an error, and the turn that follows tries again.
    pub(super) fn sleep<'a>(&'a mut self, mut fds: Vec<PollFd<'a>>, lock_at: Option<Duration>, wake: Option<Duration>) -> rustix::io::Result<()> {
        self.set_lock_timer(lock_at)?;
        fds.push(PollFd::new(&self.lock_timer, PollFlags::IN));
        #[cfg(feature = "crabc-idle")]
        let wake = if self.settled {
            release_free_memory();
            if wake.is_none_or(|wake| wake > SECOND_PASS) {
                let second_pass = Timespec { tv_sec: 0, tv_nsec: SECOND_PASS.as_nanos() as _ };
                if poll(&mut fds, Some(&second_pass))? != 0 {
                    self.settled = false;
                    return Ok(());
                }
                release_free_memory();
                wake.map(|wake| wake - SECOND_PASS)
            } else { wake }
        } else {
            if self.released.elapsed() >= BUSY_PASS {
                release_free_memory();
                self.released = std::time::Instant::now();
            }
            wake
        };
        let limit = if self.settled { wake } else { Some(wake.map_or(SETTLE, |wake| wake.min(SETTLE))) };
        let timeout = limit.and_then(|limit| Timespec::try_from(limit).ok());
        let ready = poll(&mut fds, timeout.as_ref())?;
        self.settled = ready == 0 && !self.settled && wake.is_none_or(|wake| wake > SETTLE);
        Ok(())
    }

    fn set_lock_timer(&mut self, lock_at: Option<Duration>) -> rustix::io::Result<()> {
        if self.lock_at == lock_at { return Ok(()); }
        let never = Timespec { tv_sec: 0, tv_nsec: 0 };
        let it_value = lock_at.and_then(|at| Timespec::try_from(at.max(Duration::from_nanos(1))).ok()).unwrap_or(never);
        timerfd_settime(&self.lock_timer, TimerfdTimerFlags::ABSTIME, &Itimerspec { it_interval: never, it_value })?;
        self.lock_at = lock_at;
        Ok(())
    }
}

/// Nothing else returns free memory while the loop sleeps, because Crabc's allocator has no thread of its own.
#[cfg(feature = "crabc-idle")]
fn release_free_memory() {
    unsafe extern "C" {
        safe fn __crabc_malloc_idle();
    }
    __crabc_malloc_idle();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::time::Instant;

    fn slept(nap: &mut Nap, fds: Vec<PollFd<'_>>, lock_at: Option<Duration>, wake: Option<Duration>) -> Duration {
        let start = Instant::now();
        nap.sleep(fds, lock_at, wake).unwrap();
        start.elapsed()
    }

    #[test]
    fn a_quiet_loop_takes_one_more_turn_and_then_sleeps_until_it_is_called() {
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        let waits = || vec![PollFd::new(&reader, PollFlags::IN)];
        let mut nap = Nap::new().unwrap();
        for _ in 0..2 {
            let first = slept(&mut nap, waits(), None, None);
            assert!(first >= SETTLE && first < 2 * SETTLE, "{first:?}");
            // Nothing else is due, so this would last until the pipe is written to.
            let second = slept(&mut nap, waits(), None, Some(3 * SETTLE));
            assert!(second >= 3 * SETTLE, "{second:?}");
        }
        assert!(slept(&mut nap, waits(), None, Some(Duration::ZERO)) < SETTLE);
        let last = slept(&mut nap, waits(), None, Some(3 * SETTLE));
        assert!(last < 2 * SETTLE, "what was due may leave something for the next turn: {last:?}");
        rustix::io::write(&writer, b"x").unwrap();
        assert!(slept(&mut nap, waits(), None, None) < SETTLE);
        rustix::io::read(&reader, &mut [0; 1]).unwrap();
        let last = slept(&mut nap, waits(), None, Some(3 * SETTLE));
        assert!(last < 2 * SETTLE, "so may what has happened: {last:?}");
    }

    #[test]
    fn the_time_to_lock_goes_on_while_the_machine_sleeps() {
        let now = || {
            let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
            Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
        };
        let mut nap = Nap::new().unwrap();
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", nap.lock_timer.as_raw_fd())).unwrap();
        // CLOCK_BOOTTIME
        assert!(info.lines().any(|line| line == "clockid: 7"), "{info}");

        slept(&mut nap, Vec::new(), None, None);
        let at = now() + 2 * SETTLE;
        slept(&mut nap, Vec::new(), Some(at), Some(20 * SETTLE));
        assert!(now() >= at && now() < at + 4 * SETTLE);
        // It is due until the session is locked, and then forgotten.
        assert!(slept(&mut nap, Vec::new(), Some(at), None) < SETTLE);
        assert!(slept(&mut nap, Vec::new(), None, None) >= SETTLE);
        assert!(slept(&mut nap, Vec::new(), Some(Duration::ZERO), None) < SETTLE, "a time long past is due");
    }
}
