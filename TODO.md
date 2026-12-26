Prefix: TINY
Next: 32

# Open work

### TINY-27 · P1 · A client can crash the compositor by restacking subsurfaces

- **Area:** Lifetimes
- **Where:** `tinyland/src/server/dispatch_impl.rs` (`GetSubsurface`, `restack`, `WlSubsurface::destroyed`), `tinyland/src/server.rs` (`PendingDmabufCommit`, `finish_surface_commit`)
- **Problem:** A new subsurface joins its parent's current and pending order, but not one that already waits for a grandparent's commit or a dma-buf fence. The waiting order then replaces the current one without it. A later restack finds the new child in the current order and not in the pending one, and unwraps `None`. Ordinary requests of one client get there: restack two children of a synchronized subsurface, commit it, add a third child, restack that one, and commit the levels in turn. The opposite also happens: a child that leaves stays in an order that waits for a fence. If it has become the parent of its former parent by then, the two surfaces contain each other and the next commit recurses until the stack overflows. Either way every client loses its session. Reproduced on 2026-12-26: a real client ended a remote session with the first sequence, and a test on the server's state left the child in the order with the second.
- **Recommendation:** Let every change of a parent's children go through one place that updates all its orders, waiting ones included.
- **Acceptance:** Both sequences keep every order equal to the parent's children, and no request ends the compositor.
- **Fix with:** none
- **Effort:** S

### TINY-28 · P1 · Running out of descriptors ends a remote session

- **Area:** Limits
- **Where:** `tinyland/src/server/remote.rs` (`run_session`), `tinyland/src/server.rs` (`run`)
- **Problem:** A failed `accept` on the Wayland socket ends a remote session and with it every client. Linux takes the new descriptor before it looks at the queue, so `accept` fails as soon as the process is at its limit, even when nobody connects. A client's connections, pools, buffers and dma-buf planes count towards that limit, about 200 for each connection, and connections are not limited. The DRM session stays up, but polls the readable socket without a pause and logs a line each time until a descriptor is free.
- **Recommendation:** Leave the socket out of the poll after a failed `accept`, try again on a later turn and log the failure once, as the control socket and seatd do. Share the code between both loops.
- **Acceptance:** With more connections than descriptors a remote session goes on, idles, and serves a client that connects once descriptors are free.
- **Fix with:** none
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

### TINY-30 · P2 · Data offers that a client never destroys grow without limit

- **Area:** Limits
- **Where:** `tinyland/src/server/dispatch_impl.rs` (`send_selection`), `tinyland/src/selection.rs` (`offers`)
- **Problem:** Every change of the selection or the focus makes one offer for each data device of the focused client, up to 16. Only the client can destroy them, and nothing limits how many it keeps. A focused client that alternates between two sources makes 16 objects with two short requests, so the compositor's memory grows as long as the client goes on. Every other kind of object a client can hold has a limit.
- **Recommendation:** Limit the offers of one client. Focus changes make most of them, without a request, so don't disconnect a client that only forgets to destroy them: tell it that there is no selection, and log that once.
- **Acceptance:** A client at the limit stays connected and gets no further offer, and one that destroys an offer gets the next one.
- **Fix with:** none
- **Effort:** S

### TINY-31 · P2 · A few connections of one program can use up what all clients share

- **Area:** Limits
- **Where:** `tinyland/src/server.rs` (`MAX_TOTAL_BYTES`, `apply_commit`, `charge_bytes`, `run`)
- **Problem:** Limits hold for each connection, and connections are not limited. Four connections with 64 MiB of surface pixels each fill the 256 MiB that all clients share, and from then on any other client that shows a larger or a new window is disconnected with `no_memory`. About five connections that hold every pool, buffer and dma-buf plane they may reach the usual limit of 1024 descriptors, and then no new client can connect and requests of others that carry a descriptor fail. Found by reading; not measured.
- **Recommendation:** Decide what one program may use. Count the limits for each client process (`SO_PEERCRED`) instead of each connection, limit its connections, and raise the soft descriptor limit at start, restoring it for the programs the desktop starts. When the shared budget is full, prefer refusing the program that uses the most over the one that asks next.
- **Acceptance:** A program that opens connections until it is refused leaves room for another client's window.
- **Fix with:** none
- **Effort:** M

### TINY-29 · P3 · The owner of the selection is asked for types it never offered

- **Area:** Protocol
- **Where:** `tinyland/src/server/dispatch_impl.rs` (`WlDataOffer::request`)
- **Problem:** A client that reads the selection names the type it accepts or wants, and the compositor passes that name on to the client that owns the selection without a look at what it offered. The protocol says that the owner hears of no type when none of its own is accepted, so an owner can be asked for data that it never said it had. No client is disconnected by it: `wayland-backend` reads no message longer than an event may be, and drops only the sender of a longer one.
- **Recommendation:** Pass on only the types that the source offered. Tell the source of an unknown accepted type as none, and close the pipe of a request for one.
- **Acceptance:** A source hears only of types it offered, and a reader that asks for another gets an empty answer.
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

