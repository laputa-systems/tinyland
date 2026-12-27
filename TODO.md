Prefix: TINY
Next: 64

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

### TINY-15 · P3 · Use the remote-only build in the Nanos appliance

- **Area:** Build
- **Where:** bctl guest/tinyland.rev integration
- **Problem:** The Nanos appliance uses only Tinyland's remote backend, but its compositor is still the full build, with the seat, DRM/KMS and evdev code and their crates. Tinyland builds without them with `--no-default-features` since 2026-12-26 ([session contract](tinyland/docs/session.md#remote-session)); physical SmolVM and native users keep the full build.
- **Recommendation:** Pin a revision with the `physical` feature in bctl, build the Nanos compositor with `--no-default-features`, and qualify the image in both modes.
- **Fix with:** none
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

### TINY-50 · P3 · Qualify the seatd test's refusal on a console-equipped machine

- **Area:** Tests
- **Where:** `seatd/harness/adversarial.rs` (`proto_vtbound_without_tty_fails_loudly`)
- **Problem:** PR #75 replaced the old console assumption with a metadata-only guard that refuses to start the VT-bound daemon unless `/dev/tty0` is absent. Synthetic present, dangling-link and ambiguous-path controls prove refusal before start, and the pinned Alpine run passed those controls, the actual no-console rejection and the synthetic accepted-response refusal. A post-fix run on a machine with a real console has not been observed. The guard is not mount-namespace isolation against concurrent device-node creation.
- **Recommendation:** In an authorized console-equipped environment, qualify the test's early refusal without starting the daemon or opening the console. Retain the existing no-console rejection assertion and synthetic controls. Do not run the unsafe old test.
- **Acceptance:** On a machine with a console the guarded test refuses before daemon startup without opening the console. The pinned no-console rejection test and accepted-response negative control remain green.
- **Fix with:** none
- **Effort:** S

### TINY-54 · P3 · Losing and changing a display is not proven on a physical one

- **Area:** Devices
- **Where:** `tinyland/src/output.rs` (`pick_connector`, `is_current`), `tinyland/src/display_watch.rs`, `tinyland/src/server/physical.rs` (`service_display`)
- **Problem:** On 2026-12-27 a session with seatd, the bar and foot ran on virtio-gpu in QEMU, with Linux's own driver. The display was resized, unplugged and plugged in again with the same and with another size, each also while switched away and most while locked; it changed 60 times in a second and was plugged in 40 times; and the card's driver was taken away and given back. Windows showed again each time, and no descriptor or memory was left behind. A physical display was never tried. Three cases are known from reading. A display that is unplugged and back before its connectors are read counts as the same one, and may stay black if its link has to be trained again. Reading connectors blocks the session for as long as the driver needs, on some machines more than 100 ms. The path of the card is fixed at the start, so a card that comes back under another name is never found.
- **Recommendation:** On a machine with a removable display, unplug it, plug it in again, plug in one of another size, and do each while switched away. If a quick reconnection stays black, compare the connector's `link-status` property too. For a card that comes back, remember its device path from sysfs (`/sys/dev/char`, `ID_PATH`) at the start, look for the card with that path when the kernel says that one was added, and open that; if there is none, whether to take any other card is a decision.
- **Acceptance:** Windows show again on the display after each of these, and the log of each run is kept.
- **Fix with:** none
- **Effort:** S

### TINY-56 · P3 · Nothing can be dragged between or within programs

- **Area:** Protocol
- **Where:** `tinyland/src/server/dispatch_impl.rs` (`wl_data_device`, `StartDrag`); branch `lane/manganese-drag` (`d54fc33`, on origin)
- **Problem:** Tinyland cancels every drag as soon as a program starts it. On 2026-12-26 GTK 3, GTK 4, Qt 5 and `weston-dnd` each asked for one. Selected text that is dragged stays where it is, and all of them go on without a protocol error. The documents don't say that this is meant, and `6255963` calls it a product defect. The branch holds an unmerged implementation of 2026-12-03 with tests and drag icons. It is based on `4796621`, before the desktop mode's current drawing and pointer code.
- **Recommendation:** Josh decides whether Tinyland should have it. If so, start from the branch, bring it to main, and try it with the programs of [real programs](tinyland/docs/verification.md#real-programs), between two programs and within one. If not, say so in `tinyland/docs/desktop.md` and drop the branch.
- **Fix with:** none
- **Effort:** L

### TINY-57 · P3 · Input methods can't reach programs

- **Area:** Protocol
- **Where:** `tinyland/src/server/dispatch_impl.rs` (globals)
- **Problem:** Tinyland offers no text input protocol, so no input method can work with it: Chinese, Japanese or Korean can't be typed. On 2026-12-26 `weston-editor`, which insists on the old first version of the protocol, ended with "No text input manager global". GTK, Qt, foot and GNOME Web go on without one, and their own emoji choosers and the keyboard layouts work. The documents don't mention it.
- **Recommendation:** Josh decides whether Tinyland should have it. If so, choose the protocols first: `zwp_text_input_v3` towards programs, which GTK and foot use, and one for the input method itself. Neither is a stable protocol. If not, say so in `tinyland/docs/desktop.md`.
- **Fix with:** none
- **Effort:** L
