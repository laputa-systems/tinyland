# Roadmap

This is the single plan for this repository: all current and future work, and the handoff for resuming it. Campaigns are sections below, and their items interleave in **Sequence**. "Resume the roadmap" means continue from **Status**.

## Status

### Desktop clients

Keep the [file browser and image viewer](../tinyland/docs/desktop.md#files-and-images)
in the client workspace. The compositor owns presentation and input. Laputa
owns installation, mounts and Workstation qualification. Use `make test` for
the real remote session and picker tests. Remaining gates are independent.

- D1/D2 — Browse mode supports no-replace regular-file rename, move, staged
  copy and single-step undo, also between filesystems and on FAT and exFAT.
  Tests cover cancellation, occupied names and directory replacement. Two
  ignored tests in `launcher/src/files/edit.rs` need a device that is pulled
  while they run; they passed on emulated USB storage. Check physical removal
  on actual media. Remaining work includes path entry, filtering, text shaping
  and directory operations.
- D3 — The shared img display API prepares oriented sRGB thumbnails and
  full images. Confirm the new decoder closure on each distribution before
  refreshing the package pins. The optional Play preview uses a bounded pipe so the launcher can
  run without FFmpeg. Qualify the installed player and launcher together
  before enabling it by default. Keep standalone playback on Enter.
- D4 — Qualify drag and drop (TINY-56), activation and clipboard transfers
  across applications. Keep notifications in the existing bar.
- D5/D7 — The active folder follows inotify and mountinfo. Test hotplug,
  busy eject and removed mounts through Laputa's
  drives interface. Verify the installed image, dependency and execution
  census, launcher, idle process count and actual media opens.
- D6 — Qualify `view --chooser-v1` through the trusted browser
  process with real upload, save, failure and cancellation. A path reply
  alone does not qualify browser sandbox integration (LAP-221/222).

### Terminal client convergence

The launcher and XTTY share `wayland-client-core` for bounded SHM allocation,
damage clipping, release tracking, keymap reads and repeat timing. Keep window
policy, shortcut interpretation, stale regions and draw scheduling in each
consumer. This crate has no compositor or seat authority. Inside the pinned test image run
`cargo build --locked -p tinyland --no-default-features` before
`cargo test --locked -p wayland-client-core -p tinyland-launcher`.
Use `sh tinyland/harness/remote-only.sh` for remote sessions. Check XTTY under Sway
before updating its pin. Extend the shared surface only where a second client
uses the same protocol behavior. Ghostty needs one Rust owner for the display
and all its proxies before replacing its C client. Keep mixer controls in
`alsa-io` separate from PCM playback.

### Compositor

- State: active; campaign: incremental Wayland damage and scanout qualification (TINY-14).
- In progress: remaining device and downstream qualification; no individual slice is recorded as underway.
- Last accepted revision: not recorded; integration branch green: not recorded.
- Parked branches: `lane/manganese-drag` (drag and drop, TINY-56), based on `4796621` from before the desktop mode's current drawing.
- Next slice: representative compositor performance evidence (TINY-19).
- Resume prompt: “resume the roadmap” (“resume the campaign” means the same).

### Handoff, 2026-12-27

The owner stopped the agent fleet's work on this day. Nothing here is running, no pull request is open, and no commit is
missing from `main`. The last change to Tinyland itself is `9e42070c` (pull request 107). Laputa's Workstation uses that commit.

**Done in the fleet's last two days,** each with a test that fails without it: limits per program, fair turns between programs,
pictures that wait for a fence, title bars left out, menus above floating windows, a second display, local
time in the bar, keys on separate input nodes, keyboard lights, a repeated volume key, a window that fills the display, and a copied picture
that stays after its program closes. A session also survives a full disk, broken settings files, and the loss
of its keyboard or display.

**Tested:** all of `make test`, real programs of Ubuntu 24.04 and Laputa's own browser and terminal, and QEMU's virtio
display with displays resized and unplugged. Each change was read by a second Claude session; no person has
reviewed them. **Not tested:** a physical display (TINY-54), touchpad or keyboard, a graphics card, and arm64.

**Next step:** the sequence below, which needs a quiet host or a real device from the start.

**Choices from the handoff, reconciled with the current desktop plan:**

- **Drag and drop (TINY-56):** the current desktop plan calls for qualification. Input methods are deferred: decision:TINY-57/input-methods; without them, Chinese, Japanese and Korean can't be typed.
- **Keyboard layouts other than US (TINY-72):** configurable layouts are requested; switching and lock dead keys are decision:TINY-86/switching and decision:TINY-87/lock-dead-keys.
- **A window that asks for attention (TINY-74):** activation qualification excludes default focus theft; explicit token-following is decision:TINY-88/activation.
- **A program that hangs:** decision:TINY-80/hung-close.
- **Displays:** decision:TINY-81/lid-display and decision:TINY-82/idle-display.
- **Browser popups and picture in picture:** decision:TINY-83/browser-popups and decision:TINY-84/picture-in-picture.
- **Middle-button paste:** decision:TINY-85/middle-paste.
- **The [agent-operated desktop](#campaign-agent-operated-desktop-and-headless-computer-use):** the current campaign assigns its slices and acceptance gates.

## Sequence

1. **TINY-19 · Incremental damage:** Establish representative compositor performance evidence with pinned candidate and reference, completed frames, pixel checks, interleaved gated samples, stage CPU and byte counters, and separate attribution. Owned files: `tinyland/src/server/tests/damage.rs` and the downstream headed benchmark. Prerequisites: a repeatable workload and a quiet qualified host. Acceptance: run `perf-gate-ready` immediately before and `perf-gate-ready -1` immediately after the interleaved measurements; compare the results against the campaign gates. The workload command and pinned reference still need to be established.
2. **TINY-14-C · Incremental damage:** Qualify the double-buffered device path, VT transitions, and pinned bctl integration. Owned files: `tinyland/src/output.rs`, device qualification artifacts, and the downstream bctl pin. Prerequisites: upstream tests pass and the region/generation contract is documented. Acceptance: run the applicable device and guest procedures in [compositor verification](../tinyland/docs/verification.md), then demonstrate BCTL-22 integration; an exact device-specific command remains to be established.
3. **Desktop window management:** Qualify `--desktop` on a real device with real applications. Owned files: `tinyland/src/layout.rs`, `tinyland/src/config.rs`, `tinyland/src/server/desktop.rs` and its neighbours. Prerequisites: `make test` passes, and a Laputa guest or device with a keyboard and pointer. Acceptance: the procedure under the campaign's remaining work.
4. **Touchpad on real hardware:** No physical touchpad has been tested. Pointer motion, scrolling, gestures and workspace swipes are proved with component tests and a virtual touchpad in a guest ([touchpad engine](../tinyland/docs/touchpad.md)). Owned files: `tinyland/src/touchpad/`, `tinyland/src/input/touchpad.rs`, `tinyland/src/server/touchpad.rs`, `gestures.rs` and `swipe.rs`. Prerequisites: `tinyland/harness/touchpad-proof.sh` passes, and a device with a touchpad. Acceptance: record traces of every gesture on the device, tune the thresholds and the acceleration curve from them, keep them as tests, and check VT switches during a gesture on the device.

5. **Agent-operated desktop (CU0–CU5):** Add the headless CUA qualification campaign below. Begin independent headless/oracle work without displacing TINY-19, TINY-14-C or device qualification; freeze shared interfaces before compositor changes.

## Campaign: Incremental Wayland damage and scanout qualification

### Goal and state

**Active · TINY-14 · P2.** Complete transactional damage and scanout qualification without changing the minimal software-only, DRM, and seatd architecture. Downstream integration is tracked by joshuarli/bctl BCTL-22 and BCTL-28. Keep TINY-11–13 independent.

### Decisions

1. Track pending surface-local damage (Damage and DamageBuffer with correct coordinate semantics, scaling, transforms and clipping), committed state, synchronized subsurface state, and output-space accumulated damage separately. A commit is the transactional boundary; multiple commits before a flip must union, never replace, dirty regions. New buffers, size/scale/transform changes, first presentation, invalidated contents and unknown age conservatively mark full extents.
2. Preserve surface and SHM buffer lifetime: snapshot only safely accessible dirty pixels into owned persistent storage, never retain borrowed mappings past buffer release, never read freed or unmapped data, and preserve exact pixels outside the dirty region. Define and test invalid, empty, negative, overflowed, fragmented and out-of-bounds rectangles; cap complexity and fall back to full damage.
3. For stacking, movement, destruction, occlusion, opacity and popup transitions, damage both old and new visible extents. Recompose the affected scene region from all intersecting surfaces in stacking order for correct alpha blending. Dirty cursor old and new footprints, including cursor removal.
4. Maintain persistent output composition storage and persistent per-scanout-buffer generation and valid-region state. A back buffer may lag several generations: repair the union of missed changes. Unknown age, resize, modeset, failed or aborted flip, suspend/resume or reset requires conservative invalidation. Full refresh must reestablish valid generations so sparse frames recover.
5. Keep pending_present, flip-in-flight and frame-callback semantics correct. A callback-only commit progresses without unnecessary pixel copies. A commit during an in-flight flip must not be lost or acknowledged early. Complete callbacks only for the appropriate confirmed presentation.
6. Preserve synchronized subsurfaces, opaque regions, transforms, popup positioning, pointer focus and damage clipping. Respect explicit regions when safe; do not infer opaque pixels without proof.

### Baseline

The remote path tracks Damage and DamageBuffer, patches damaged rows of retained surface pixels, recomposes damaged output rectangles into a persistent framebuffer, and sends Damage messages paced to 30 frames a second ([session contract](../tinyland/docs/session.md#remote-session)). A differential test checks every presented frame of random damage, move and resize sequences against independent full composition. In bctl's headed benchmark on 2026-11-18, idle, typing, scrolling and a small animation matched a Sway and wayvnc reference in CPU, and the remote path sent fewer bytes. TINY-19 records that this historical comparison lacks a reproducible pinned baseline and retained samples here.

The DRM path recomposes output damage into the persistent framebuffer and repairs missed damage separately for each scanout buffer. Initial and invalidated buffers receive a full copy. One test follows random clients through both (`tinyland/src/server/tests/damage/scanout.rs`): windows, nested subsurfaces, a popup, a cursor, awkward damage, several commits to a frame, pictures that wait for a fence, and late, failed and lost flips. It draws the expected frame from the clients' own pictures and compares every shown buffer and every frame callback with it. It injects no allocation failures and has one output size. A deterministic differential scanout test exercises delayed and failed flips, and a 1280x800 fixture checks two 16x16 changes across alternating buffers. bctl's SmolVM virtio-gpu double-buffered scanout ran idle, typing, scrolling, animation, video and dashboard pages with content checks on 2026-11-18. Exact-pixel comparison through a real device, physical DRM devices, VT and downstream qualification remain open.

The original full-frame path discarded surface damage, copied whole SHM buffers, cleared and composed full outputs, and copied full frames into DRM dumb buffers. Event-driven pending_present avoided an unconditional render loop but did not make rendering incremental.

### Acceptance

Maintain the protocol and model slice's typed bounded region operations, pending and committed damage, buffer-space conversion, surface-tree extents and generation accounting. Preserve reusable owned surface snapshots, row-range copies and persistent partial composition; use alpha or opaque fast paths only after equivalence tests. Record per-frame bytes read, copied, cleared, blended and allocated. For DRM track buffer generation, copied bytes, flip submission and callback timestamps.

Use an independent full-render oracle to compare exact output pixels and callback/event ordering. Begin with a 16x16 update on a 1280x800 output and two alternating buffers, then use deterministic randomized sequences and injected lost or late flips, allocation failures and invalidation. Verify that deliberately broken accumulation fails the harness.

Required fixtures:

- Initial full frame and one small SHM rectangle; two or three alternating buffers, multiple commits before a flip, and slow or skipped frames.
- Cursor move, shape and hide; popup move, resize and close; toplevel swap, overlap, transparency, occlusion, expose and destruction.
- Synchronized and desynchronized subsurfaces, buffer attach, replace and release, and supported scale, transform and viewport behavior.
- Damage and DamageBuffer coordinate conversions, clipped and fragmented rectangles, zero-size and overflow attempts.
- Flip timeout, page-flip failure, modeset, VT loss and restore, reconnect and output resize; full-refresh recovery to sparse operation.
- Callback-only commits and no-op frames without spurious full copies or early callbacks.

Capture reproducible before/after fixtures, commands, host and guest versions, screenshots or hashes, exact pixel diffs, frame latencies, compositor CPU, allocations, memory, copied, cleared and blended bytes, and fallback counts. Distinguish compositor, DRM, host adapter and viewer stages; VNC payload alone is not proof. Proposed quiet-host sparse-fixture targets are at least 80% less compositor CPU, substantially fewer bytes touched, and no more than 5% sustained fullscreen regression; these are goals, not results. Exact pixels and callback ordering are hard gates, along with bounded memory and no new stalls. Run existing unit, integration and device gates. Do not close TINY-14 until a real double-buffered path and downstream BCTL-22 integration are demonstrated.

### Needs environment

Real-device, physical DRM, VT and downstream qualification remain pending. Label unavailable physical DRM or macOS SmolVM tests as pending. Performance measurement requires a quiet repeatable host and the gates in the sequence.

### Execution boundary and non-goals

Tinyland owns Wayland protocol semantics, scene damage and guest scanout. bctl owns libkrun/SmolVM host display, immutable publication and VNC. Freeze a small documented region/generation contract before integration; one integration owner updates the pinned Tinyland revision only after upstream tests pass. No EGL, GBM, Vulkan, GPU passthrough or speculative GPU migration is required by this campaign.

### Reference

See [TINY-14 and TINY-19](../work/tickets) for open qualification and performance evidence gaps, and [compositor verification](../tinyland/docs/verification.md) for device and guest procedures.

## Campaign: Desktop window management

### Goal and state

**Implemented headless; device qualification open.** Tinyland serves daily work on a Laputa workstation, not only one application at a time. This is stage W2 of the Laputa Workstation campaign, which laputa-systems/laputa describes in its `docs/roadmap.md`. `tinyland --desktop FILE` adds tiling, floating and fullscreen windows on nine workspaces, key bindings, pointer moves and resizes, and a control socket. [Desktop mode](../tinyland/docs/desktop.md) is the contract. The single-application session stays the default, because bctl and Laputa's kiosk profile depend on it.

### Decisions

1. The layout is a pure module without Wayland types or I/O. Everything that moves a window changes the layout, and one function then brings focus, configures and the scene in line with it.
2. Borders, backdrops and the built-in pointer are scene items, so the damage rules and the independent full-render oracle above cover them.
3. A resized tile holds the previous frame for at most 100 ms, and an unresponsive client cannot hold a second one. A client that waits for a frame callback is never held, since it could not answer.
4. The control socket runs the same actions as key bindings. Policy such as launchers and scripts belongs to its callers.
5. A bar is a client with an app ID that one setting names. It gets a reserved strip and no part in the layout. There is no layer-shell.

### Remaining work

- On a real device: start `--seat --desktop` with foot and a browser, then exercise every binding in `tinyland/data/desktop.conf`, both pointer drags, and a VT switch while a bound key and a drag are held.

Not part of this campaign: several outputs, fractional scaling, layer-shell, screen lock and gestures.

## Campaign: Agent-operated desktop and headless computer use

**Owner scope, 2026-12-27.** Qualify Tinyland for cua-driver and first-class
headless GUI testing; pursue XSH-native computer use and a Skydive-like live
interactive experience downstream in Laputa. This is an explicit addition to
desktop scope, not a reopening of unrelated desktop expansion. Preserve the
existing damage, physical-device and bctl qualification gates.

### Decisions and dependency boundaries

- Pin the compatibility oracle to [cua-driver 0.87.0](https://github.com/trycua/cua/releases/tag/cua-driver-rs-v0.87.0),
  prerelease source commit `58fd2cf726de3cfae1cba29e0498a2fd97b2bdd1`.
  Audit its exact Linux dependency and protocol closure; use its native Rust
  executable, not npm/Python wrappers, as an optional qualification tool. Start
  with a disposable reference compositor environment if needed. No X11/XWayland,
  D-Bus, systemd, portal stack, PipeWire or new permanent service in the default
  Tinyland/Laputa closure merely to satisfy the oracle. Report unsupported
  accessibility/backend routes separately; upstream a minimal Tinyland adapter
  if necessary rather than impersonating Sway or silently falling back.
- Reuse `--remote --desktop`, the remote-only build, `remote-protocol`, the
  control socket, and the existing scene/damage engine. One compositor owner
  freezes the observation/action semantics before other lanes implement adapters.
  Avoid a second compositor or parallel rendering path.
- Native window identity, geometry, focus, lifetime and present generations
  come from the compositor. Prefer the exact ext/wlr protocols used by the
  pinned driver where their semantics fit (foreign-toplevel discovery and image
  capture); use an explicitly identified, versioned Tinyland adapter for
  missing geometry, activation or input authorization. Don't advertise
  unsupported protocol globals. Capture and injection are independently
  authorized; no arbitrary background keystrokes pretending a target is focused.
- Separate user and agent input source ownership. Start with exclusive input
  in isolated sessions and explicit foreground grants on physical sessions.
  Later qualify per-window/seat background delivery for each actual toolkit;
  reject ambiguous/stale targets, held grabs, revocation and lock. Hardware
  user input preempts agent input; disconnect/suspend/revoke releases only
  the agent's held keys and buttons. No capture while locked; old queued
  captures/actions cannot survive revocation. Same-UID untrusted clients
  cannot acquire privileges merely by discovering a socket; use explicitly
  provisioned private channels/FDs and session-scoped grants.
- Keep policy, approval UI, model/voice runtime and task orchestration out of
  the compositor. Expose a small typed, versioned observation/action contract
  suitable for a native XSH client; keep pixel capture, compositor state and
  input dispatch in Tinyland. Preserve existing bctl wire compatibility or
  explicitly negotiate a version and qualify the downstream pin.

### Execution slices (dependency-driven)

| Slice | Ownership | Deliverable / acceptance |
| --- | --- | --- |
| CU0 | Integration coordinator; `remote-protocol/`, documented contracts | Freeze stable session/window IDs, frame serials, action results and permissions; inspect pinned cua-driver Linux routes and record native protocol/ABI/dependency matrix and exact build/run commands for x86_64/aarch64 musl. |
| CU1 | Headless harness; `tinyland/tests/remote.rs`, `tinyland/tests/desktop.rs`, new fixtures | Start disposable remote-only desktops with no DRM/input devices, X11 or D-Bus; prove launch, list, focus, type, pointer, scroll, drag, popup, resize, clipboard, capture, close, and cleanup through real Wayland clients and independent application state. Reuse the current frame/ack transport. |
| CU2 | Compositor observation; `tinyland/src/server/` scene and desktop IPC | Add required window enumeration, output/window capture and generation-consistent snapshots/damage; exact-pixel oracle, bounds/occlusion/stale-ID checks, slow observer and lock tests. One writer for shared scene state. |
| CU3 | Compositor action and authorization | Explicit virtual input capability, foreground actions, human preemption, cancellation, revocation, source-specific release, session isolation; adversarial tests and no policy bypass on direct IPC or Wayland paths. CU2/CU3 share coordinator-owned interfaces and serialize only overlapping code. |
| CU4 | Independent cua-driver compatibility lane | Run pinned upstream harness/catalog against a reference and then Tinyland, initially in isolated headless sessions; verify window discovery/capture/activation, raw input, browser identity and CDP handoff, popup/clipboard behaviors and refused routes. Native Wayland required; qualify applications/toolkits independently. Contribute minimal upstream fixes; if upstream changes are needed pin a reviewed patch/revision. |
| CU5 | Performance and downstream owner | Stream observation/damage with bounded backpressure and resync; measure action-to-application-state and action-to-present p50/p95/p99, frame age, CPU/RSS/bytes and concurrent headless density, using existing quiet-host gates. Verify bctl compatibility and hand a pinned accepted Tinyland revision to Laputa. |

CU2 so far: a build with `cua-qualification` offers window enumeration and
output and window capture to the clients of `--observer-socket` alone, and the
unmodified driver 0.87.0 uses both through native Wayland
([record](../tinyland/harness/cu4/README.md)). `tinyland_observer_v1` gives the
places of the windows together with the copy that shows them, and a pinned patch
makes the driver use it for `list_windows`. An observer that does not read is
dropped once 1 MiB waits for it, and delays nobody.

CU3 so far: with `--observer-input` the same clients get a virtual pointer and
keyboard, and the unmodified driver clicks and types through them in the
foreground. The user's input and a lock cancel them, and their keys reach no
binding. The control socket takes both grants back and gives them again while the
session runs. Activation of a named window (`TINY-88/activation`), and drags and
popup grabs under the driver remain.

CU1 and CU4 reference setup begin as soon as CU0 freezes the interface;
performance baseline collection and independent conformance tests run in
parallel. Reuse the existing damage oracle; do not replace TINY-19 with CUA
benchmarks. Run `make test`, `make lint`, remote-only proof, adversarial tests
and downstream bctl gates; record exact commands, revisions and skipped physical
tests. No claimed native compatibility from a successful XWayland fallback.

### Headless acceptance and later work

Target a deterministic replayable GUI scenario suite using real Wayland apps,
with direct state assertions wherever possible and screenshot/damage diffs
for rendering. Test multiple simultaneous isolated sessions, fresh/stale
frame generations, resize, cursor inclusion/exclusion, non-US keyboard/text,
drag and popup grabs, slow consumers, crash/reconnect, lock, privilege denial
and input-source cleanup. Use a reference before setting absolute latency
budgets; proposed stretch target is p95 local injection-to-observable-present
under 50 ms for a simple fixture at 1280x800, excluding model inference.
Distinguish app/render wait from transport/driver cost. Keep physical DRM/VT
and real human/agent arbitration as separate hardware gates. Background input
is admitted per tested app/toolkit rather than claimed universally.

Later: qualified continuous observation with event-driven damage and optional
video encoding downstream, cursor/annotation overlays excluded from agent
capture, and a compositor-native action/observation surface usable without
cua-driver. Voice, model loop, XSH SDK and interactive takeover belong to the
[Laputa campaign](https://github.com/laputa-systems/laputa/blob/master/docs/roadmap.md#campaign-agent-operated-laputa-desktop).

## Later

- Retire seat bindings while preserving live input accounting (TINY-11, TINY-21).
- Prevent direct DRM reads from blocking past flip deadlines (TINY-12).
- Admit the maximum legal device path frame (TINY-13).
- Qualify the remote-only build in the Nanos appliance (TINY-15).
- Diagnose and fix the intermittent crash-reclaim admission test (TINY-16).
- Prevent accept-failure spin and restore admission (TINY-17).
- Bound aggregate decoded remote damage pixels (TINY-18).
- Keep reference times for startup, answers and idling (TINY-20).
