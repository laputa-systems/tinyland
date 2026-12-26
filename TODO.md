Prefix: TINY
Next: 43

# Open work

### TINY-38 · P1 · An app that is busy for a moment is disconnected when the pointer moves over it

- **Area:** Limits
- **Where:** `tinyland/src/server.rs` (`run`), `tinyland/src/server/remote.rs` (`run_session`), `tinyland/src/server/headless.rs`
- **Problem:** What a client has not read yet waits in its socket and in 4096 bytes of the Wayland library, which disconnects the client when both are full. Each turn of the loop sends one small message, and the kernel counts each of them as about 768 bytes, so a socket takes only 278 of them. Pointer motion is 28 bytes a turn. An app that does not read for a while, because it loads a file or waits for a disk, is therefore disconnected after about 850 turns with motion: less than a second with a mouse that reports 1000 times a second, 14 seconds with a viewer that sends 60. It loses its window and unsaved work. The limit of the sockets was measured on 2026-12-26 (Linux 6.18), and the library's found by reading `wayland-backend` 0.3.17.
- **Recommendation:** Raise the library's limit for each client with `set_default_max_buffer_size`, as other compositors do. It needs the feature `libwayland_1_23`, which adds no dependency. What waits in the library must then go out without waiting for another event.
- **Acceptance:** A client that reads nothing during 10,000 motions gets all of them afterwards, and one that never reads is still disconnected.
- **Fix with:** none
- **Effort:** S

### TINY-39 · P2 · A slow viewer ends the remote session although it keeps up

- **Area:** Remote
- **Where:** `tinyland/src/server/remote.rs` (`Transport::read`, `Transport::write`)
- **Problem:** The five seconds after which a stalled viewer ends the session count from the first byte of a message, not from the last sign of life. A clipboard of 1 MiB that takes longer than five seconds to arrive ends the session and every app in it, and so does a frame that takes longer to send. Input without a gap does the same: when a read never ends at the end of a message, the time runs on over all of them.
- **Recommendation:** Start the five seconds again whenever bytes move in the direction they are counted for.
- **Acceptance:** A clipboard and a frame that arrive in parts over a longer time than the limit are handled, and a viewer that stops halfway still ends the session after five seconds.
- **Fix with:** none
- **Effort:** S

### TINY-41 · P2 · A session that hangs keeps every other session off the seat

- **Area:** Lifetimes
- **Where:** `seatd/src/session.rs` (`seat_disable_client`, `seat_vt_activate`, `seat_ack_disable_client`), `seatd/src/loop.rs` (`poll_timeout`)
- **Problem:** After a VT switch the daemon waits for the old session to acknowledge that it is disabled before it enables the next, and it waits without a limit. A compositor that hangs never does, so the session on the other VT, where the user went to get out of it, gets no display and no input until somebody ends the hung one. The daemon has taken the devices away by then, so the acknowledgment protects nothing.
- **Recommendation:** Wait five seconds, then go on as if it had come. A later acknowledgment still counts, also when the user has gone back to that session in the meantime.
- **Acceptance:** With a client that never answers, the client on the next VT is enabled after the wait, and the first one again once it answers on its own VT.
- **Fix with:** lifecycle-concurrency
- **Effort:** S

### TINY-14 · P2 · Incremental Wayland damage is discarded across composition and scanout

- **Area:** Performance
- **Where:** `tinyland/src/server/dispatch_impl.rs`, `tinyland/src/shm.rs`, `tinyland/src/server.rs`, `tinyland/src/output.rs`
- **Problem:** The remote and DRM paths now track incremental damage (2026-11-18); DRM repairs missed damage independently for each scanout buffer. On 2026-11-18, bctl's SmolVM runtime ran it on virtio-gpu's double-buffered scanout for idle, typing, scrolling, animation, video and dashboard pages. Every page loaded and passed its content checks (joshuarli/bctl tests/bench/results/2026-11-18-realistic-headed/#smolvm). Exact-pixel comparison through a real device, physical DRM devices and VT transitions remain pending. The remote path: Damage and DamageBuffer are tracked, commits patch only damaged rows, only damaged output rectangles are recomposed and sent, and the ship interval scales with the damaged fraction from the 30 frames-a-second full-output ceiling down to the 60 Hz refresh (commits f5d4854, 4796621); cursor changes are sent as compositor message type 5 instead of being composited (commit 121c2fd).
- **Recommendation:** Continue [the upstream damage campaign](docs/roadmap.md#campaign-incremental-wayland-damage-and-scanout-qualification): qualify real DRM devices, VT transitions, callback ordering and recovery, and the pinned downstream bctl integration. Complete the remaining fixture and performance gates before closing.
- **Fix with:** `make-it-fast`
- **Effort:** L

Priorities are assigned from impact and likelihood. Source-confirmed findings
below include a concrete event sequence; they are not claims of device or VM
qualification. Runtime proof gaps are stated in each ticket.

### TINY-22 · P2 · Qualify repeatable coverage and mutation checks

- **Area:** Tests
- **Where:** Makefile; tinyland/src/server/dispatch_impl.rs; remote-protocol/src/lib.rs
- **Problem:** A coverage and mutation run used ephemeral tools, and the available checks do not provide a qualified repeatable coverage and bounded mutation recipe. The prior crate mirror lacked cargo-llvm-cov and cargo-mutants; current mirror availability is unverified. Coverage of critical behavior and mutation survivors remain unproven beyond the narrow trial.
- **Recommendation:** Check tool availability, establish a reproducible bounded coverage and mutation recipe, and use negative controls to verify the checks detect relevant faults. Disposition survivors in critical code.
- **Fix with:** test-audit
- **Effort:** M

### TINY-23 · P2 · Qualify the warm workspace test cost

- **Area:** Tests
- **Where:** Makefile; docs/bench.md
- **Problem:** The recorded warm workspace test comparison ran on a busy host and cannot establish whether the test cost budget holds. A valid comparison remains unproven.
- **Recommendation:** On an idle host, measure interleaved warm baseline and candidate workspace test runs with readiness checks before and after, and assess the test cost against its budget and observed spread.
- **Fix with:** benchmark-checklist
- **Effort:** S

### TINY-24 · P2 · A fence added after commit can still block dma-buf readback

- **Area:** Concurrency
- **Where:** `dmabuf-io/src/lib.rs` (`dmabuf_fence_ready`, `SyncGuard::start_read`); `tinyland/src/server.rs` (`commit`, `service_pending_dmabufs`, `read_dmabuf_for_surface`); `tinyland/harness/dmabuf-proof.sh`; [Linux v7.2.15 dma-buf CPU access](https://github.com/gregkh/linux/blob/v7.2.15/drivers/dma-buf/dma-buf.c#L1500-L1554)
- **Problem:** Buffer creation no longer waits for a pending fence, but a read still polls the fence and then issues DMA_BUF_IOCTL_SYNC START, which waits without a limit for whatever write fences the buffer holds by then. A client that adds one between the two steps stalls the single Wayland dispatch thread, and with it every other client, until that fence signals. Creation has the same gap between its poll and its probe. Reproduced on 2026-12-26 in the dma-buf proof's guest (Linux 6.12.123, vgem, emulated CPU): a client that attached a 100 ms fence within 1 ms after each commit delayed another client's round trip by the whole 100 ms in 7 of 400 commits. A well-behaved client does not write to a buffer it has committed, so this takes a faulty or hostile one.
- **Recommendation:** Move START off the dispatch thread, for example to a helper that reports through a descriptor in the poll set, and read the pixels once START has returned. This gives the compositor its first thread, against the single-threaded invariant in `tinyland/AGENTS.md`, so settle that first. Keep the format, descriptor, size and coherency checks. No new production dependency.
- **Acceptance:** A step in `tinyland/harness/dmabuf-proof.sh` attaches fences right after commits, fails on the current code, and shows no stalled round trip for another client.
- **Fix with:** lifecycle-concurrency, os-boundaries
- **Effort:** M

### TINY-31 · P2 · A few connections of one program can use up what all clients share

- **Area:** Limits
- **Where:** `tinyland/src/server.rs` (`MAX_TOTAL_BYTES`, `apply_commit`, `charge_bytes`, `run`)
- **Problem:** Limits hold for each connection, and connections are not limited. Four connections with 64 MiB of surface pixels each fill the 256 MiB that all clients share, and from then on any other client that shows a larger or a new window is disconnected with `no_memory`. About five connections that hold every pool, buffer and dma-buf plane they may reach the usual limit of 1024 descriptors, and then no new client can connect and requests of others that carry a descriptor fail. Found by reading; not measured.
- **Recommendation:** Decide what one program may use. Count the limits for each client process (`SO_PEERCRED`) instead of each connection, limit its connections, and raise the soft descriptor limit at start, restoring it for the programs the desktop starts. When the shared budget is full, prefer refusing the program that uses the most over the one that asks next.
- **Acceptance:** A program that opens connections until it is refused leaves room for another client's window.
- **Fix with:** none
- **Effort:** M

### TINY-35 · P2 · Unplugging the last input device or changing the display ends the session

- **Area:** Devices
- **Where:** `tinyland/src/server.rs` (`Seat::service_inputs`, `Devices::reopen`, `run`), `tinyland/src/input.rs` (`require_keyboard`), `tinyland/src/output.rs` (`open_from_file`, `queue_present`)
- **Problem:** A desktop session holds unsaved work, but it ends when its last input device is unplugged, for example with a dock or a KVM switch, and nothing uses a device that is plugged in later. A resume ends the session when no keyboard is there, when the display was unplugged meanwhile and no connector has a mode, or when the new display has another size, because the output size is fixed at the start and a frame of the old size is refused. `enodev_without_a_disable_is_a_real_unplug` pins the first case on purpose. Found by reading; not shown on a device.
- **Recommendation:** Decide which losses a desktop session should outlive. Without devices it could stay up and look for new ones; with another display it needs the output size to change, which clients would have to be told.
- **Acceptance:** Set with the decision.
- **Fix with:** none
- **Effort:** L

### TINY-40 · P3 · A viewer that stops reading after a frame is never given up

- **Area:** Remote
- **Where:** `tinyland/src/server/remote.rs` (`Transport::handle`)
- **Problem:** The acknowledgment of a frame ends the wait for the viewer even if a cursor image is still being written. If the viewer reads nothing more, the screen stays as it is without an end, while for any other stall the session ends after five seconds.
- **Recommendation:** Keep a limit as long as something waits to be written.
- **Acceptance:** A viewer that acknowledges a frame and then reads nothing ends the session like any other stall.
- **Fix with:** none
- **Effort:** S

### TINY-42 · P3 · The seat daemon keeps descriptors that a client sends it

- **Area:** Limits
- **Where:** `seatd/src/loop.rs` (`handle_client_readable`), `seatd-protocol/src/conn.rs` (`Conn::read`)
- **Problem:** No request carries a descriptor, but the daemon keeps up to 64 for each connection until it closes. Sixteen connections with one message each fill the usual limit of 1024. The daemon then accepts nobody, and cannot open a device for the active session either, which ends that session at its next resume.
- **Recommendation:** Close them as they come in.
- **Acceptance:** A connection takes one descriptor of the daemon whatever its client sends.
- **Fix with:** os-boundaries
- **Effort:** S

### TINY-37 · P3 · A client's turn is bounded in bytes, not in time

- **Area:** Concurrency
- **Where:** `tinyland/src/server/relay.rs` (`MAX_BYTES`, `Relay::pass_requests`)
- **Problem:** One turn of the loop takes at most 4096 bytes from each client, but requests differ in cost. That is room for 78 commits of a fully damaged surface, and each copies all its pixels. Measured on 2026-12-26 with a release build: while one client sent such commits of 1920x1080 without a pause, another waited up to 62 ms for an answer, about four frames at 60 Hz. An app that waits for its buffers or frame callbacks does not get there.
- **Recommendation:** Time the dispatch for each client, halve what it may pass on after a slow turn and let it grow back after quick ones. The library waits for the rest of a split request, so the share needs no message boundary.
- **Acceptance:** The same flood delays another client by no more than one frame, and an ordinary client keeps its full share.
- **Fix with:** none
- **Effort:** S

### TINY-15 · P3 · offer a remote-only Tinyland build without physical device dependencies

- **Area:** Build
- **Where:** tinyland/Cargo.toml; tinyland/src/server/remote.rs; tinyland/src/seat.rs; tinyland/src/output.rs; bctl guest/tinyland.rev integration
- **Problem:** The Nanos appliance uses only Tinyland's remote backend and opens no physical seat, DRM/KMS or evdev device. Its compositor executable still includes physical-backend code and dependency obligations. The actual removable size is unmeasured; physical SmolVM and native users still require those backends.
- **Recommendation:** Add an explicit upstream remote-only build configuration that excludes unused physical device plumbing without duplicating compositor ownership in bctl. Preserve the physical backend and seatd consumers. Verify Linux remote workspace/render/input/clipboard/lifecycle tests, inspect dependency closure, then pin and qualify the downstream Nanos image in both modes.
- **Fix with:** `api-surface-and-module-boundaries`
- **Effort:** M

### TINY-19 · P3 · Establish representative compositor performance evidence

- **Area:** Performance
- **Where:** docs/roadmap.md; tinyland/src/server/tests/damage.rs:88
- **Problem:** The 300-step headless damage differential checks pixels and sparse updates but does not measure shipped frame throughput, latency, CPU, allocations or bytes. The headed bctl comparison is historical and lacks a reproducible pinned baseline and retained samples here. No current evidence detects a performance regression or attributes it across compositor, guest and viewer.
- **Recommendation:** Extend the existing headed damage campaign with pinned candidate and reference, completed-frame and pixel checks, interleaved gated samples, stage CPU and byte counters, and separate sampling or tracing for attribution. Qualify actual devices and downstream separately.
- **Fix with:** bench-pyramid
- **Effort:** L

### TINY-20 · P3 · Measure client density, seatd responsiveness and startup

- **Area:** Performance
- **Where:** seatd/harness/storm.rs:201; seatd/doc/validation.md:55; tinyland/docs/verification.md:92
- **Problem:** The switch storm checks 60 completed transitions and post-cleanup daemon RSS and descriptors, not per-client retained or peak memory, latency or throughput. The ignored idle test samples only daemon CPU ticks and voluntary switches over five seconds. Neither component has a startup measurement or an interleaved baseline; regressions in these outcomes can go unnoticed.
- **Recommendation:** Add representative client-density, request-response and startup journeys with completion checks, per-process and container memory scope, operation counts, gated interleaved samples and an accepted reference. Use separate CPU sampling, allocation and syscall tracing for attribution; document overhead and host validity.
- **Fix with:** bench-pyramid
- **Effort:** M

### TINY-25 · P3 · Remote transport sends scrolled output as pixels instead of moves

- **Area:** Performance
- **Where:** `remote-protocol/src/lib.rs`, `tinyland/src/server/remote.rs`; parked branch `perf/damage-moves` (`5c3d360`, on origin)
- **Problem:** Scrolling repaints a viewport whose rows mostly reappear a few rows away, and every remote frame crosses vsock as pixels. Branch `perf/damage-moves` (4 commits, 2026-11-18, on origin, 44 commits behind main) adds `tinyland/src/moves.rs`, keeps the output as the host last received it, votes on the vertical offset of rows per 64-pixel band, verifies matches exactly, and sends moves as damage message type 5, which replaces type 4. It backs off on content that does not scroll. It is unmerged and has no recorded qualification; since it was parked, main assigned message type 5 to Cursor (commit 121c2fd), so the branch collides on the tag.
- **Recommendation:** Rebase the branch onto main, allocate a new damage message type for moves after Cursor, update the host side and `tinyland/docs/session.md` to accept it, measure vsock bytes and guest CPU on bctl's scrolling and video pages against main, and land it only with that host support.
- **Fix with:** `make-it-fast`
- **Effort:** M

