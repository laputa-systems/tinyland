//! Hears from the kernel that a display was plugged in, unplugged or changed.

use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::io::Errno;
use rustix::net::netlink::{SocketAddrNetlink, KOBJECT_UEVENT};
use rustix::net::{bind, recv, socket_with, AddressFamily, RecvFlags, SocketFlags, SocketType};

/// The kernel's own messages, not those that a device manager sends on.
const KERNEL: u32 = 1;

pub(crate) struct DisplayWatch(Option<OwnedFd>);

impl DisplayWatch {
    /// Without a watch a changed display is found only when the seat comes back or a frame fails.
    pub(crate) fn new() -> Self {
        let open = || {
            let socket = socket_with(AddressFamily::NETLINK, SocketType::DGRAM, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, Some(KOBJECT_UEVENT))?;
            bind(&socket, &SocketAddrNetlink::new(0, KERNEL))?;
            Ok::<_, Errno>(socket)
        };
        Self(open().inspect_err(|error| eprintln!("TINYLAND_DISPLAY_WATCH_FAILED {error}")).ok())
    }

    pub(crate) fn poll_fd(&self) -> Option<BorrowedFd<'_>> {
        self.0.as_ref().map(AsFd::as_fd)
    }

    /// Takes the messages that wait, and returns whether one was about a display.
    pub(crate) fn noticed(&self) -> bool {
        let Some(socket) = &self.0 else { return false };
        let mut message = [0; 8192];
        let mut noticed = false;
        // A machine that is busy with other devices gets its turn again next time.
        for _ in 0..64 {
            match recv(socket, &mut message, RecvFlags::empty()) {
                Ok((length, _)) => noticed |= about_a_display(&message[..length]),
                // Some were lost, and one of them may have mattered.
                Err(Errno::NOBUFS) => noticed = true,
                Err(Errno::INTR) => {}
                Err(_) => break,
            }
        }
        noticed
    }
}

/// Whether a kernel message says that a display may have changed or that a graphics card came or went.
fn about_a_display(message: &[u8]) -> bool {
    let says = |line: &[u8]| message.split(|byte| *byte == 0).any(|part| part == line);
    says(b"SUBSYSTEM=drm") && [&b"HOTPLUG=1"[..], b"ACTION=add", b"ACTION=remove"].into_iter().any(says)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_messages_about_displays_count() {
        let message = |lines: &[&str]| lines.join("\0").into_bytes();
        for (counts, lines) in [
            (true, &["change@/devices/pci/drm/card0", "ACTION=change", "SUBSYSTEM=drm", "HOTPLUG=1", "CONNECTOR=33", ""][..]),
            (true, &["add@/devices/pci/drm/card1", "ACTION=add", "SUBSYSTEM=drm", "DEVNAME=dri/card1"]),
            (true, &["remove@/devices/pci/drm/card1", "ACTION=remove", "SUBSYSTEM=drm"]),
            (false, &["change@/devices/pci/drm/card0", "ACTION=change", "SUBSYSTEM=drm", "LEASE=1"]),
            (false, &["add@/devices/usb", "ACTION=add", "SUBSYSTEM=usb", "HOTPLUG=1"]),
            (false, &["add@/devices/usb", "ACTION=add", "NAME=SUBSYSTEM=drm"]),
            (false, &[""]),
        ] {
            assert_eq!(about_a_display(&message(lines)), counts, "{lines:?}");
        }
    }

    #[test]
    fn a_quiet_watch_is_read_without_waiting() {
        let watch = DisplayWatch::new();
        for _ in 0..3 { watch.noticed(); }
    }
}
