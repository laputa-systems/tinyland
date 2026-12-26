# Recover after a daemon or client failure

## Graceful shutdown

Send SIGINT or SIGTERM. Seatd stops admission, removes sessions, attempts device
revocation, unlinks the socket, closes its descriptors, and exits. Cleanup errors
appear in stderr. It unlinks the socket under the startup lock, and only when its
device and inode still match the socket captured at startup. A replacement daemon's
socket remains available, also when that daemon starts during the shutdown.

Use a socket directory writable only by the supervisor or administrator.
The lock and the identity check do not make unlink atomic against a hostile
writer in that directory.

## Daemon crash or SIGKILL

SIGKILL performs no userspace cleanup and leaves the socket path behind.
The kernel closes the daemon's descriptors. Descriptor copies already passed
to clients remain open. Do not assume closing the daemon's copy revokes DRM
master or input access. No crash-time revoke ioctl runs.

Recover in this order:

1. Stop every client of the failed daemon and close its device descriptors.
2. Start the replacement daemon on the same socket path.
3. Restart clients so they reconnect and reopen every device.

A normal start reclaims a stale socket and refuses a live listener or a
non-socket file. With `-z`, remove a stale socket from the
administrator-controlled directory before restarting. That option rejects
stale paths as well as live ones.

Input descriptors successfully revoked before the crash remain revoked.
Clients must close every reference and reopen evdev and hidraw devices after
reactivation. There is no transparent recovery across daemon death.

## Client crash

Seatd removes a disconnected client's session, attempts device revocation,
closes daemon-held device descriptors, and activates a waiting session.
Revocation failures are logged. Closing a daemon descriptor does not guarantee
that a descriptor retained by another process has lost its authority.

## VT-bound operation

Use the [disposable VM harness](../harness/VM.md) to qualify VT switching and
graceful restoration. A crash does not guarantee restoration of keyboard,
display, or VT modes.
Use the VM's separate management console to recover its console state before
restarting clients. Do not apply VM qualification steps to the host console.
