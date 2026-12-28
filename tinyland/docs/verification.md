# Verify the compositor

Run commands from the workspace root with the toolchain and wrappers in
[AGENTS.md](../../AGENTS.md).

## Private Wayland launcher session

`make test` runs the two launcher proofs in its remote-only container.
`Dockerfile.test` verifies a pinned XSH release for each Linux architecture.
To repeat just the remote checks with networking disabled, run

```sh
make test-image
docker run --rm --network none --init --cpus 2 -e CARGO_BUILD_JOBS=2 \
  tinyland-tests:local sh tinyland/harness/remote-only.sh
```

Each test creates a disposable `--remote --desktop` session without a host
display or input devices. In `launcher/tests/launcher.xsh`, the XSH client
starts the compositor with a 30-second lifetime, reconstructs BGRX frames,
acknowledges presentation and waits for the menu to change before clicking.
`frames.xsh` compares raw and tiled updates and checks malformed messages.
Rust checks the program receipt and socket cleanup.

In the independent Rust session, `remote-input.xsh` emits keyboard and pointer
events. The harness accepts only keys, motion and buttons from source 1 and
owns frame acknowledgements. It checks focus, observes the second menu row
disappear after typing “wheel”, and clicks the remaining row. The launched
program writes a separate receipt. The test checks window closure, successful
compositor exit and removal of both sockets. This covers foreground input
through a private host channel. It does not qualify desktop permissions,
physical devices, background input or cua-driver.

## Headless Ghostty

The terminal proof needs a Laputa `ghostty-custom` package and its runtime
dependencies. Keep it separate from the launcher CI job. Set `GUEST` to the
absolute path of the assembled packages' `usr` directory, including Mesa,
Wayland client libraries, Hack fonts and keyboard data. From the workspace
root after `make test-image`, run

```sh
docker run --rm --network none --init --cpus 2 \
  -v "$GUEST:/guest:ro" -v "$GUEST/share/fonts:/usr/share/fonts:ro" \
  tinyland-tests:local sh -ec '
    cargo build --offline --locked -p tinyland --no-default-features
    mkdir -m700 /session
    export LD_LIBRARY_PATH=/guest/lib LIBGL_ALWAYS_SOFTWARE=1
    export HOME=/session XDG_RUNTIME_DIR=/session XSH_MODULE_PATH=/src
    xsh launcher/tests/ghostty.xsh -- /src/target/debug/tinyland /guest/bin/ghostty-custom /session
  '
```

The terminal shell paints a known background. The XSH host waits for its
center pixel, types `xsh` and Enter through TLR1, checks the shell's line
receipt and waits for clean shutdown and Wayland socket removal. Use a fresh
private runtime directory for each run. The container supplies the shell and
musl loader. Installed desktop, seat and device tests remain separate.

For the offline Chromium proof, set `TINYLAND`, `CHROMIUM` and `XSH` to absolute
paths of a remote-only Tinyland, a native Wayland Chromium and the pinned XSH.
Set `SESSION` to a new absolute directory path. On Linux with unprivileged user
and network namespaces, run from the workspace root:

```sh
mkdir -m 700 "$SESSION"
unshare --user --map-current-user --net env \
  XDG_RUNTIME_DIR="$SESSION" HOME="$SESSION" XSH_MODULE_PATH="$PWD" \
  "$XSH" launcher/tests/chromium.xsh -- "$TINYLAND" "$CHROMIUM" \
  "$SESSION" "$PWD/launcher/tests/fixtures/chromium"
```

The local pages change their rendered colors after navigation, the exact input,
scrolling, popup creation and a click in that popup with its opener present. The
host observes those colors, exits the desktop and checks both socket paths are
removed. Chromium runs with its default sandbox and a fresh profile. This does
not qualify an installed guest or physical devices.

## Component tests

On Linux, run the workspace tests in the pinned Alpine image:

```sh
make test
```

For local tests, set `XKB_CONFIG_ROOT` to xkeyboard-config 2.43-r0 data and
`RUSTC_WRAPPER` to the kache executable:

```sh
cargo test --locked -p tinyland
cargo test --locked -p seatd-protocol
```

`make test` also runs `tinyland/harness/remote-only.sh`. It tests the build
without the `physical` feature and fails if that build takes in a DRM, evdev or
seatd crate.

The tests exercise protocol errors, shared-memory validation and ownership,
commit transactions, focus restoration, pointer and popup behavior, keyboard
translation, and broker failure. The optional `oracle` feature compares
keyboard behavior with libxkbcommon. That feature requires the oracle library;
it is not a runtime dependency of the compositor.

The [workspace merge](https://github.com/laputa-systems/tinyland/commit/9e5a708679d43f95af6da5352688c72d0eb2d60c)
records 173 passing tests on the host and in Alpine, two deliberate ignores,
and a negative control for toplevel retirement. This is historical evidence
for that revision. The idle timing and embedded-keymap regeneration tests
remain opt-in.

For a narrow harness check without a Rust build:

```sh
mkdir -p tinyland/.work/tmp
python3 -B tinyland/harness/test-guest-lock.py
python3 -B tinyland/harness/test-qmp.py
```

The first checks cached-package corruption before installation in an isolated
fixture. The second checks QMP input transaction and uncertainty handling and
requires Unix sockets. Neither launches a VM or qualifies the compositor.

## Disposable QEMU guest

Prepare the pinned Alpine x86_64 guest and build both binaries:

```sh
/bin/bash tinyland/harness/build-guest.sh
cd tinyland
/bin/bash harness/seat-proof.sh
```

The seat proof runs the daemon separately, denies direct device access to the
session user, and checks brokered DRM and input, visible client pixels, a
post-input marker, and confirmed presentation. The harness owns and reaps its
QEMU process. It never treats a timeout or uncertain input outcome as success.

### Touchpad

```sh
/bin/sh tinyland/harness/touchpad-proof.sh
```

This boots its own guest with a virtual touchpad made by the guest's `uinput`.
It never touches an input device of the host. libinput 1.30.3 from pinned Alpine
packages reads the movements of `tests/touchpad/scenarios.rs` first, then a
desktop session reads them through seatd, once for each `three-fingers` setting.
A Wayland client and a control socket subscriber record what the session does.
Each reader must report exactly what the table states for it. The proof also
stops the readers until the kernel drops events, takes a screenshot of a
workspace held halfway, and unplugs the touchpad from the running session.
libinput is only this oracle; nothing links or ships it.

It does not cover VT switches or typing, which the component tests do, and a
virtual touchpad says nothing about how a real one feels.

### Dma-bufs

```sh
/bin/sh tinyland/harness/dmabuf-proof.sh
```

This boots a pinned kernel with its `vgem` driver, which exports real dma-bufs
and holds their fences pending, and runs a remote session against them. A
second client must be served while a buffer is created, committed or abandoned
with its fence pending, and the pixels must appear only after the fence
signals. The second client must also be served when a fence comes just after
the request that makes Tinyland read the buffer. It needs QEMU but not KVM. It
does not cover a GPU driver's own fences or scanout. A read that the driver
holds up for more than 2 ms is given up and tried again once the fence is
ready. What happens with a driver that does so while its fence looks ready is
untested: the read would be tried again and again, and the pixels not appear.

### Other harnesses

Additional retained harnesses cover smoke pixels, page-flip presentation,
atomic and legacy modeset parity, and deliberate guest failures. Requalify
them on the exact release binaries and guest inputs under test. Earlier VM
results do not qualify the current merged workspace. Use virtual devices for
these proofs rather than host console, GPU, or input devices.

## Real programs

The component tests speak the protocol themselves. Before and after a large change to the compositor, also run it
with programs that people use:

```sh
cargo build --locked --release -p tinyland
python3 -B tinyland/harness/real-apps.py PATH/TO/tinyland [OUTPUT_DIRECTORY]
```

It opens remote sessions, so it needs no display and no device, and takes about a minute. It checks that each program
starts and draws, that a window looks the same after its size changed and changed back, that a menu shows over a
floating window, that the clipboard works both ways, that programs can end while they draw, and that programs which
find the memory for windows full wait and then show. A step whose program is missing is skipped, and the exit status is
1 if one fails. Then look through the pictures in the output directory: the script can't tell whether a window looks
right. Each program's protocol log is beside them.

On Ubuntu 24.04 all steps ran on 2026-12-26 with these packages: `foot` 1.16.2, `weston` 13.0.0 (its demo programs),
`gtk-3-examples` 3.24.41, `gtk-4-examples` 4.14.5, `featherpad` 1.4.1 with `qtwayland5`, `epiphany-browser` 46.5,
`wl-clipboard` 2.2.1, `dbus-daemon` and `fonts-dejavu-core`. Firefox and Chromium are only snaps there.

By hand, these were tried too: menus, submenus, combo boxes, tooltips and dialogs of GTK 3, GTK 4 and Qt; typing in an
emoji chooser; typing, a list and a button on a page in the browser; `mpv --vo=wlshm`; and the same toolkits in a
session without a desktop. `weston-editor` ends at once (TINY-57), and programs can't drag anything to each other
(TINY-56).

It says nothing about a real display, a GPU or dma-bufs.

## Wayland conformance

The headless server is available with the `headless` feature. The WLCS adapter
and its pinned test runner are under `tinyland/harness/wlcs/`:

```sh
/bin/sh tinyland/harness/wlcs/run.sh --sweep
```

Inspect each reported result. Passing selected cases does not establish full
protocol conformance. A headless pump composes and completes callbacks in one
step; it does not reproduce commits arriving during an outstanding DRM flip.
The adapter does not exercise kernel scanout, input revocation, or VT ordering.

## Dependency audit

Build the final x86_64 musl release and inspect the linked binary:

```sh
cargo build --locked --release --target x86_64-unknown-linux-musl -p tinyland
make -C tinyland audit
```

The audit rejects forbidden compositor libraries, runtime libxkbcommon,
dynamic dependencies in the static build, and unsafe compositor source.
The release build, device proof, binary size, startup, and idle measurements
remain separate checks. Record their actual inputs and results when run.

Remote protocol and presentation tests are included in the workspace suite.
The macOS Nanos appliance and actual headed browser require separate runtime
qualification by the appliance owner; these tests do not establish it.

The remote clipboard can be exercised with a real terminal in the disposable
Linux test image after building the workspace. Install `foot`, `python3`, and
`font-dejavu` in the container, set `TINYLAND_BIN` to the built Tinyland binary,
`TMPDIR` to a writable scratch directory, and `XKB_CONFIG_ROOT` to the image's
xkeyboard-config data. Run `python3 tinyland/src/server/tests/remote_clipboard_proof.py`.
The proof sends the remote Clipboard message and Ctrl+Shift+V to foot, then
checks the text received by its shell. It uses a disposable local string and
no account credentials.

For Linux socket tests launched from macOS, put `TMPDIR=/src/.work/tmp` on a
Docker volume mounted at that path. Stale-socket assertions failed on the
host-shared directory and passed with a Linux volume. The target directory can
remain on the source mount. An anonymous volume with `docker run --rm` is
removed with the container.
