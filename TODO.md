Prefix: TINY
Next: 49

# Open work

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

### TINY-31 · P2 · A few connections of one program can use up what all clients share

- **Area:** Limits
- **Where:** `tinyland/src/server.rs` (`MAX_TOTAL_BYTES`, `apply_commit`, `charge_bytes`, `run`)
- **Problem:** Limits hold for each connection, and connections are not limited. Four connections with 64 MiB of surface pixels each fill the 256 MiB that all clients share, and from then on any other client that shows a larger or a new window is disconnected with `no_memory`. About five connections that hold every pool, buffer and dma-buf plane they may reach the usual limit of 1024 descriptors, and then no new client can connect and requests of others that carry a descriptor fail. Found by reading; not measured.
- **Recommendation:** Decide what one program may use. Count the limits for each client process (`SO_PEERCRED`) instead of each connection, limit its connections, and raise the soft descriptor limit at start, restoring it for the programs the desktop starts. When the shared budget is full, prefer refusing the program that uses the most over the one that asks next.
- **Acceptance:** A program that opens connections until it is refused leaves room for another client's window.
- **Fix with:** none
- **Effort:** M

### TINY-43 · P2 · Losing the last input device or changing the display ends the session

- **Area:** Devices
- **Where:** `tinyland/src/server.rs` (`Seat::service_inputs`, `Seat::service_new_inputs`, `Devices::reopen`, `run`), `tinyland/src/input.rs` (`require_keyboard`), `tinyland/src/output.rs` (`open_from_file`, `queue_present`)
- **Problem:** A desktop session holds unsaved work, but it ends when its last input device is unplugged, for example with a dock or a KVM switch. A resume ends the session when no keyboard is there, when the display was unplugged meanwhile and no connector has a mode, or when the new display has another size, because the output size is fixed at the start and a frame of the old size is refused. `enodev_without_a_disable_is_a_real_unplug` pins the first case on purpose. Found by reading; not shown on a device.
- **Recommendation:** Decide which losses a desktop session should outlive. Without devices it could stay up until one is plugged in. The kernel removes `/dev/input` itself with its last node, so its parent has to be watched then. With another display the output size has to change, which clients would have to be told.
- **Acceptance:** Set with the decision.
- **Fix with:** none
- **Effort:** L

### TINY-15 · P3 · Use the remote-only build in the Nanos appliance

- **Area:** Build
- **Where:** bctl guest/tinyland.rev integration
- **Problem:** The Nanos appliance uses only Tinyland's remote backend, but its compositor is still the full build, with the seat, DRM/KMS and evdev code and their crates. Tinyland builds without them with `--no-default-features` since 2026-12-26 ([session contract](tinyland/docs/session.md#remote-session)); physical SmolVM and native users keep the full build.
- **Recommendation:** Pin a revision with the `physical` feature in bctl, build the Nanos compositor with `--no-default-features`, and qualify the image in both modes.
- **Effort:** S

### TINY-19 · P3 · Establish representative compositor performance evidence

- **Area:** Performance
- **Where:** docs/roadmap.md; tinyland/src/server/tests/damage.rs:88
- **Problem:** The 300-step headless damage differential checks pixels and sparse updates but does not measure shipped frame throughput, latency, CPU, allocations or bytes. The headed bctl comparison is historical and lacks a reproducible pinned baseline and retained samples here. No current evidence detects a performance regression or attributes it across compositor, guest and viewer.
- **Recommendation:** Extend the existing headed damage campaign with pinned candidate and reference, completed-frame and pixel checks, interleaved gated samples, stage CPU and byte counters, and separate sampling or tracing for attribution. Qualify actual devices and downstream separately.
- **Fix with:** bench-pyramid
- **Effort:** L

### TINY-20 · P3 · Measure seatd responsiveness and startup

- **Area:** Performance
- **Where:** seatd/harness/storm.rs:201; seatd/doc/validation.md:55; tinyland/docs/verification.md:92
- **Problem:** The switch storm checks 60 completed transitions and post-cleanup daemon RSS and descriptors, not per-client retained or peak memory, latency or throughput. The ignored idle test samples only daemon CPU ticks and voluntary switches over five seconds. seatd has no startup measurement or interleaved baseline; regressions in these outcomes can go unnoticed. The compositor's files, retained memory, startup and answer time with up to 200 connected applications are in `tinyland/tests/density.rs`; it only prints the times.
- **Recommendation:** Give seatd the same journey: startup, request-response and client density with completion checks, operation counts and retained memory. Use gated interleaved samples and an accepted reference for times, and separate CPU sampling, allocation and syscall tracing for attribution; document overhead and host validity.
- **Fix with:** bench-pyramid
- **Effort:** M

### TINY-25 · P3 · Remote transport sends scrolled output as pixels instead of moves

- **Area:** Performance
- **Where:** `remote-protocol/src/lib.rs`, `tinyland/src/server/remote.rs`; parked branch `perf/damage-moves` (`5c3d360`, on origin)
- **Problem:** Scrolling repaints a viewport whose rows mostly reappear a few rows away, and every remote frame crosses vsock as pixels. Branch `perf/damage-moves` (4 commits, 2026-11-18, on origin, 44 commits behind main) adds `tinyland/src/moves.rs`, keeps the output as the host last received it, votes on the vertical offset of rows per 64-pixel band, verifies matches exactly, and sends moves as damage message type 5, which replaces type 4. It backs off on content that does not scroll. It is unmerged and has no recorded qualification; since it was parked, main assigned message type 5 to Cursor (commit 121c2fd), so the branch collides on the tag.
- **Recommendation:** Rebase the branch onto main, allocate a new damage message type for moves after Cursor, update the host side and `tinyland/docs/session.md` to accept it, measure vsock bytes and guest CPU on bctl's scrolling and video pages against main, and land it only with that host support.
- **Fix with:** `make-it-fast`
- **Effort:** M

### TINY-48 · P3 · Every request costs three reads for each connected application that is silent

- **Area:** Performance
- **Where:** `tinyland/src/server.rs` (`ClientSocket::pass_requests`, `ClientSocket::flush`); `tinyland/src/server/relay.rs` (`Relay::pass_requests`, `Relay::pass_events`)
- **Problem:** A turn of the session loop reads once from every application and once or twice from the library's end of every relay, also where the poll reported nothing. On 2026-12-26 at 695846e, strace counted 6 reads for a request with 1 application connected and 306 with 100. A round trip took 34 µs with 1, 125 µs with 100, 370 µs with 200 and 809 µs with 400 idle applications (medians of 2000, release build, host not gated).
- **Recommendation:** Read only from applications that the poll reported ready and from relays the library has written to. Keep serving a relay that still holds requests or events from an earlier turn, and one whose connection is about to close. Count the reads in a test with 1 and 200 applications; `tinyland/tests/density.rs` prints the time an answer takes.
- **Fix with:** `make-it-fast`
- **Effort:** S
