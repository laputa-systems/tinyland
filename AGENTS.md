# Tinyland workspace

Read the [Tinyland Charter](docs/charter.md) before design or priority decisions.

This repository owns the compositor, its launcher and status bar, the separately privileged
seatd daemon, and their shared seatd-protocol crate. Read each component's AGENTS.md before
editing it. Keep device authority in the daemon and compositor policy in
Tinyland. Broker loss fails closed; there is no direct-device fallback.

Run `cargo test --locked --workspace` with the pinned nightly,
`RUSTC_WRAPPER=$HOME/.cargo/bin/kache`, and `XKB_CONFIG_ROOT` pointing to
xkeyboard-config 2.43-r0 data, and `TINYLAND_TEST_FONT` naming DejaVuSans.ttf 2.37. `make test` uses the pinned Alpine image and requires Docker.
Tests do not qualify real devices, VT transitions, or downstream images.
Keep installation, supervision, and distribution policy outside the workspace.

Do not run formatters or change the pinned nightly. Use kache for Rust builds
and mold for Linux musl links. Keep scratch in ignored `.work/`.

## Verification

`make clean` removes this checkout’s build output in `./target`. It refuses symlinks and ordinary files at those paths.

- Edit: a named test in the pinned image (`region_`: 0.13s execution,
  build separate). Change: `make test` (ground 17.41s warm; candidate 22.54s,
  both observed on a busy host); `make lint` candidate 18.07s. Scenario:
  adversarial and differential harnesses (3.60s and 0.20s execution at ground).
  Full: real device, VT, VM, oracle and downstream qualification are separate.
- `make test` runs the locked workspace suite in pinned Alpine with Linux kache and mold, and then
  `tinyland/harness/remote-only.sh`, the compositor's tests without its `physical` feature.
  `make test-ci` aliases it. `make lint` runs `cargo check` on both with warnings denied in the image.
  On Linux ARM64 under Docker on macOS ARM64, observed cold and warm kache runs
  took 49.69s and 17.41s; lint took 54.64s including image rebuild. The host was busy.
- Tinyland CLI and exit 2: `tinyland/tests/cli.rs`; seatd CLI flags and exit codes: none.
- Wayland socket and presentation: `tinyland/src/server/tests.rs` and its modules.
  Desktop mode: `tinyland/src/layout/tests.rs`, `tinyland/src/server/tests/desktop.rs` and `tinyland/tests/desktop.rs`.
  Touchpad: `tinyland/tests/touchpad/`, `tinyland/src/server/tests/desktop/touchpad.rs` and, in a guest against libinput,
  `tinyland/harness/touchpad-proof.sh`.
  Remote stream and API: `tinyland/tests/remote.rs`, `remote-protocol/src/lib.rs` tests.
  Files, memory and times with many connected applications: `tinyland/tests/density.rs`.
- Dma-buf import: `tinyland/src/server/tests/dmabuf.rs` and, in a guest with real dma-bufs and pending fences,
  `tinyland/harness/dmabuf-proof.sh`.
- Launcher and bar: unit tests in `launcher/src/`, and `launcher/tests/session.rs` against a real session.
  Their window rules: `launcher.rs` and `bar.rs` in `tinyland/src/server/tests/desktop/`.
- Seatd socket admission and daemon behavior: `seatd/harness/adversarial.rs`.
  Session switches, and files, memory and times with many clients: `seatd/harness/storm.rs`.
  Libseat wire, FD transfer, and protocol API: `seatd/harness/differential.rs`,
  `seatd/harness/protocol.golden`, and `seatd-protocol` tests. The transcript is finite.
- Embedded `tinyland/data/us.xkb`: `tinyland/src/input.rs` compares pinned XKB data.
  It is generated from [xkeyboard-config](https://gitlab.freedesktop.org/xkeyboard-config/xkeyboard-config) 2.43-r0;
  `tinyland/harness/regenerate-keymap.sh` regenerates it. No vendored source trees are tracked.
- Library consumers: tinyland and seatd consume seatd-protocol; tinyland and downstream bctl
  consume tinyland-remote. bctl must test candidate changes to its contract.
- Headed bctl damage workload: `docs/roadmap.md`. Real device, VT, VM, oracle,
  and downstream qualification are separate: `tinyland/docs/verification.md` and
  `seatd/doc/validation.md`. The ordinary suite does not qualify them.

## Map

- Compositor runtime and limits: [session contract](tinyland/docs/session.md).
- Desktop mode, its configuration, actions and control socket: [desktop mode](tinyland/docs/desktop.md).
- Launcher, its entries and limits: `launcher/` and [desktop mode](tinyland/docs/desktop.md#launcher).
- Status bar and what it reads: `launcher/src/bar.rs`, `launcher/src/bar/` and [desktop mode](tinyland/docs/desktop.md#bar).
- ALSA requests that need `unsafe`: `alsa-io/`.
- Touchpad engine, gestures and trace format: [touchpad](tinyland/docs/touchpad.md).
- Evdev requests that need `unsafe`: `evdev-io/`.
- Compositor builds, component tests, and guest proofs: [verification](tinyland/docs/verification.md).
- Daemon operation and recovery: [runtime](seatd/doc/runtime.md) and [recovery](seatd/doc/recovery.md).
- Daemon tests and device qualification: [validation](seatd/doc/validation.md).
- Performance workload driver (`make bench`): [bench](docs/bench.md).
- Intermittent seatd test failures and their fixes: [seatd flakes](docs/seatd-flakes.md).
- What the tests miss, by coverage and by changing the code: `scripts/test-strength.py` and [test strength](docs/test-strength.md).
- Deferred fixes and draft designs: [work/tickets](work/tickets).
- Active and future work: [roadmap](docs/roadmap.md); its Status is the only handoff. Keep upstream ownership and coordinate the pinned bctl integration.
