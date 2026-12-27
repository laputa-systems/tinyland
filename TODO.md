Prefix: TINY
Next: 79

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

### TINY-72 · P3 · Every keyboard has the US layout

- **Area:** Desktop
- **Where:** `tinyland/src/input.rs` (`keymap_from_rules`, `keymap_embedded`), `tinyland/src/config.rs`, `tinyland/src/server/lock.rs`
- **Problem:** Tinyland compiles its keymap for the layout `us` without a variant or an option, and no setting changes that. On a German or French keyboard many keys type something else than they show, also into the [lock](tinyland/docs/desktop.md#lock), and Caps Lock can't be made a Ctrl. Programs get their keymap from Tinyland, so a setting of their own doesn't help.
- **Facts:** KBVM takes a layout, variants, options and several layouts at once, so building the keymap needs no new dependency. The rules and symbols of xkeyboard-config are on Laputa's Workstation already. On 2026-12-27, 97 of the 100 country and language layouts in Alpine's copy of them passed Tinyland's check for a keymap that can type; `apl`, `bqn` and `pc` are no layouts to use alone. The embedded keymap, used when those files are missing or broken, is `us` only. Of the 100, 47 have dead keys. Programs put a dead key and a letter together themselves, but the lock takes only keys that type a character, so an é made of two keys would be missing from a password. Laputa has no login screen; its text consoles use the kernel's built-in US keymap, and it ships no tool that loads another one.
- **Recommendation:** Josh decides whether Tinyland should have it. The smallest form is one line in the desktop's settings file, such as `keyboard-layout de`, with an optional variant and XKB options such as `ctrl:nocaps`, read at the start and used for the desktop and the lock alike. A layout that can't be compiled falls back to `us` and says so, as a broken settings line does now. To decide with it:
  - Several layouts at once, and how to switch: XKB's own options, such as `grp:alt_shift_toggle` for Shift+Alt, would work without more code, also in the lock. Bindings name positions on the keyboard and don't change. The lock and the bar would then have to show which layout is in use, or a password is typed in the wrong one. Without switching, none of this is needed.
  - The lock: put dead keys together as programs do, or document that a password can't use them.
  - Laputa's installer and text consoles: ask for the layout and load it there too, or leave both at US. A password chosen in one layout has to be typed in the same one at `doas` on a console.
- **Fix with:** none
- **Effort:** S for one layout, M with switching and dead keys in the lock

### TINY-74 · P3 · A window on another workspace can't ask for attention

- **Area:** Protocol
- **Where:** `tinyland/src/server/dispatch_impl.rs` (globals), `tinyland/src/server/control.rs` (state), `launcher/` (the bar)
- **Problem:** When a program has something new in a window that isn't on the display, nothing shows it. On 2026-12-27, with Laputa's Chromium on workspace 1, `chromium ADDRESS` was started from a terminal on workspace 2. The address became a tab in the first window, and workspace 2 stayed as it was, the bar included. It looks as if the link had not worked.
- **Facts:** The protocol for this is `xdg_activation_v1`, which wayland-protocols has among its staging protocols and which the `wayland-protocols` crate that Tinyland uses already contains. Chromium and foot know it; Laputa's Ghostty doesn't. A program asks for a token, says with which surface and input serial it does so, and hands the token to the program it starts, usually in `XDG_ACTIVATION_TOKEN`. That one then asks to activate its window with it. The compositor decides what happens.
- **Recommendation:** Josh decides whether Tinyland should have the protocol and what an activation does. The suggestion is that it never changes the workspace or the focus, so that no program takes over what a person is typing:
  - A window that asks for activation and doesn't have the focus is marked. The bar shows its workspace marked, and the state on the control socket names the window. The mark goes away when the window gets the focus.
  - A program without a token, or with one that is old, unknown or not made for a recent key or click, gets the same mark and no more. Then no token has to be judged, and the link above is covered although Ghostty hands none on.
  - On the visible workspace, a marked window could get a border of its own.
  - While the session is locked the mark is kept and the lock shows nothing of it.
  - The other choice is to follow a token that comes from the focused window's own latest key or click, by switching to the window. Clicking a link would then lead to the browser. Tokens would have to be checked, and Ghostty would have to pass one on.
- **Fix with:** none
- **Effort:** M
