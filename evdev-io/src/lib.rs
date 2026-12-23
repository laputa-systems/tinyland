//! The evdev requests the `evdev` crate does not offer, behind safe functions.
//!
//! Keeps `unsafe` syscalls out of the `tinyland` compositor crate.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

const EVIOCSCLOCKID: libc::c_ulong = write_request(0xa0, size_of::<libc::c_int>());
const EVIOCGMTSLOTS: u32 = 0x0a;
/// The size field of an ioctl request has 14 bits.
const MAX_REQUEST_BYTES: usize = (1 << 14) - 1;

const fn request(direction: libc::c_ulong, number: u32, bytes: usize) -> libc::c_ulong {
    direction << 30 | (bytes as libc::c_ulong) << 16 | (b'E' as libc::c_ulong) << 8 | number as libc::c_ulong
}

const fn write_request(number: u32, bytes: usize) -> libc::c_ulong { request(1, number, bytes) }

const fn read_request(number: u32, bytes: usize) -> libc::c_ulong { request(2, number, bytes) }

fn checked(result: libc::c_int) -> io::Result<()> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Stamps this descriptor's later events with `CLOCK_MONOTONIC` instead of the wall clock.
///
/// The kernel discards events already queued on the descriptor.
///
/// # Errors
///
/// Returns the kernel's error, such as `ENOTTY` for a descriptor that is not an evdev device.
pub fn use_monotonic_clock(device: BorrowedFd<'_>) -> io::Result<()> {
    let clock: libc::c_int = libc::CLOCK_MONOTONIC;
    // SAFETY: EVIOCSCLOCKID reads one int from the pointer, which refers to a live local.
    checked(unsafe { libc::ioctl(device.as_raw_fd(), EVIOCSCLOCKID as libc::Ioctl, &raw const clock) })
}

/// Reads one `ABS_MT_*` axis of the first `slots` multitouch slots.
///
/// # Errors
///
/// Returns `InvalidInput` for more slots than one request can describe, and otherwise the kernel's error, such as
/// `EINVAL` when the device lacks the axis.
pub fn slot_values(device: BorrowedFd<'_>, axis: u16, slots: usize) -> io::Result<Vec<i32>> {
    let bytes = slots.checked_add(1).and_then(|words| words.checked_mul(size_of::<i32>())).filter(|bytes| *bytes <= MAX_REQUEST_BYTES);
    let bytes = bytes.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "too many multitouch slots"))?;
    let mut request = vec![0_i32; slots + 1];
    request[0] = i32::from(axis);
    // SAFETY: EVIOCGMTSLOTS reads the axis from the first word and writes at most `bytes` bytes, the size encoded in
    // the request, which is exactly the size of the live and exclusively borrowed buffer.
    checked(unsafe { libc::ioctl(device.as_raw_fd(), read_request(EVIOCGMTSLOTS, bytes) as libc::Ioctl, request.as_mut_ptr()) })?;
    request.remove(0);
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::{read_request, slot_values, use_monotonic_clock, EVIOCSCLOCKID};
    use std::fs::File;
    use std::os::fd::AsFd;

    #[test]
    fn requests_match_linux_input_h() {
        assert_eq!(EVIOCSCLOCKID, 0x4004_45a0);
        assert_eq!(read_request(0x0a, 44), 0x802c_450a);
    }

    #[test]
    fn other_descriptors_and_impossible_sizes_are_errors() {
        let null = File::open("/dev/null").expect("/dev/null opens");
        assert_eq!(use_monotonic_clock(null.as_fd()).unwrap_err().raw_os_error(), Some(libc::ENOTTY));
        assert_eq!(slot_values(null.as_fd(), 0x35, 5).unwrap_err().raw_os_error(), Some(libc::ENOTTY));
        assert_eq!(slot_values(null.as_fd(), 0x35, 5000).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(slot_values(null.as_fd(), 0x35, usize::MAX).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    }
}
