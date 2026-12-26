Prefix: TINY
Next: 54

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

### TINY-50 · P3 · A seatd test takes over the console when it runs as root

- **Area:** Tests
- **Where:** `seatd/harness/adversarial.rs` (`proto_vtbound_without_tty_fails_loudly`)
- **Problem:** The test needs a daemon that cannot open a console, and relies on the machine for that. As root on a machine with a console the daemon opens it, turns its keyboard off, puts it in graphics mode and accepts the client, so the test fails. The test then kills the daemon, which leaves the console that way. Found when it failed on a cloud machine with `/dev/tty0`; a system call trace showed the calls. The test image has no console, so the hosted job passes.
- **Recommendation:** Give the daemon of this test a console that cannot be opened on any machine, without a switch in the released daemon, for example a mount namespace with an empty `/dev`. Where that cannot be set up, refuse to start the daemon if `/dev/tty0` can be opened.
- **Acceptance:** On a machine with a console the test never opens it, and it still fails when the daemon accepts a client without one.
- **Fix with:** none
- **Effort:** S

### TINY-52 · P3 · A child's newer picture shows with an older one of its parent

- **Area:** Protocol
- **Where:** `tinyland/src/server.rs` (`apply_commit`, `finish_surface_commit`, `flush_applied`)
- **Problem:** A window commits a dma-buf that is not ready yet, and then a synchronized child commits. The child's state should wait for the window's next commit, but it is applied with the one that waits. A test with a window of one color and a child that covers it shows the child's new picture as soon as the window's fence signals. The two are out of step until the window's next commit, usually for one frame. Place and order of children don't have this fault.
- **Recommendation:** At the parent's commit, set aside what its children have cached, and apply only that with the parent. One more slot for each surface is enough, since later commits of the parent join or replace the one that waits. The slot also has to count towards the client's bytes, be the base for partial reads, take in a child's own late picture, and follow the child when its role ends. Then let `tests/damage/scanout.rs` expect it.
- **Acceptance:** In that test the child's new picture shows only with the window's next commit, and the random scanout check passes without joining the two.
- **Fix with:** test-first
- **Effort:** M

### TINY-53 · P2 · An app with a few large windows is disconnected

- **Area:** Limits
- **Where:** `tinyland/src/server.rs` (`MAX_PER_CLIENT_BYTES`, `charge_bytes`, `MAX_TOPLEVELS_PER_CLIENT`)
- **Problem:** One connection may have 64 MiB of pixels, whatever the size of the display. On a 3840x2160 output an app with a window alone on each of two workspaces fits in that. A third window, or a large menu, ends its connection with `no_memory` (run in a test). At 2560x1440 that happens to the fifth such window. All clients together have 256 MiB, which is eight 4K windows. An app with more than 32 windows is disconnected too, however small they are.
- **Recommendation:** Decide together with TINY-31 what one program may use, and let the limits follow the size of the outputs, for example eight outputs full of pixels for one program and 32 for all, but no less than today.
- **Acceptance:** On a 3840x2160 output an app shows a full window on each of six workspaces.
- **Fix with:** none
- **Effort:** S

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

### TINY-20 · P3 · Times for startup, answers and idling have no accepted reference

- **Area:** Performance
- **Where:** tinyland/tests/density.rs; seatd/harness/storm.rs (`storm_many_clients_cost_one_file_each_and_leave_nothing_behind`, `storm_idle_stays_quiet`); docs/bench.md
- **Problem:** Both components now have a test with 1, 50 and 200 clients that checks files and retained memory and prints how long startup and an answer take. Nothing compares those times with an earlier version, so a slower startup or answer passes unnoticed. The idle test of seatd runs only by hand.
- **Recommendation:** On a host that passes `perf-gate-ready`, take interleaved samples of a pinned reference and the candidate from these tests, and record the accepted values with their spread. Use separate CPU sampling, allocation and syscall tracing for attribution.
- **Fix with:** bench-pyramid
- **Effort:** M

### TINY-25 · P3 · Remote transport sends scrolled output as pixels instead of moves

- **Area:** Performance
- **Where:** `remote-protocol/src/lib.rs`, `tinyland/src/server/remote.rs`; parked branch `perf/damage-moves` (`5c3d360`, on origin)
- **Problem:** Scrolling repaints a viewport whose rows mostly reappear a few rows away, and every remote frame crosses vsock as pixels. Branch `perf/damage-moves` (4 commits, 2026-11-18, on origin, 44 commits behind main) adds `tinyland/src/moves.rs`, keeps the output as the host last received it, votes on the vertical offset of rows per 64-pixel band, verifies matches exactly, and sends moves as damage message type 5, which replaces type 4. It backs off on content that does not scroll. It is unmerged and has no recorded qualification; since it was parked, main assigned message type 5 to Cursor (commit 121c2fd), so the branch collides on the tag.
- **Recommendation:** Rebase the branch onto main, allocate a new damage message type for moves after Cursor, update the host side and `tinyland/docs/session.md` to accept it, measure vsock bytes and guest CPU on bctl's scrolling and video pages against main, and land it only with that host support.
- **Fix with:** `make-it-fast`
- **Effort:** M
