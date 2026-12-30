# Native Wayland driver qualification

Run only in a disposable, isolated session. A build with the feature
`cua-qualification` takes `--observer-socket PATH` together with `--remote` and
`--desktop`. Clients of that second Wayland socket can list the windows
(`ext_foreign_toplevel_list_v1`) and copy the output or single windows
(`ext_image_copy_capture_manager_v1`). The applications' own socket offers
neither. The physical compositor, default builds and installed image need no
driver, desktop service or additional runtime.

## The observer socket

- `PATH` is absolute, and its directory must be closed to other users (mode
  0700). Programs of the same user that find the path can still connect, so the
  directory must stay out of the applications' sandbox.
- Give it the file name of the applications' socket in another directory. The
  driver finds a window's process by comparing `WAYLAND_DISPLAY`, and an
  absolute path matches a bare name only if the file names are equal.
- A window's copy has the size of its geometry and shows that window alone,
  whatever covers it and whichever workspace it is on. Borders, popups and other
  windows are not in it. The cursor is in a copy of the output if the client
  asks for it.
- Buffers are `wl_shm` in XRGB8888. The first frame of a session is answered at
  once, a later one when the source has changed.
- `tinyland_observer_v1` ([protocol](../../protocols/tinyland-observer-v1.xml))
  gives the windows of a copy of the output together with it: their identifiers
  from the window list, places, shown parts and focus, in drawing order. What is
  asked for right before or after a copy could be of another moment. The driver
  doesn't know this protocol without [window-places.patch](window-places.patch).
- The lock ends every session, and none starts while the desktop is locked. A
  window that closes ends its sessions. An ended session never resumes.
- A client has at most 16 sessions. The next one is stopped at once, as is a
  session for the cursor alone.

## Input of agents

`--observer-input` is a grant of its own: only with it do the clients of the
observer socket also get `zwlr_virtual_pointer_manager_v1` (version 2) and
`zwp_virtual_keyboard_manager_v1`.

- A virtual pointer does what the user's pointer does, title bars, focus and
  popups included. Every request counts at once, and wheel steps with the frame.
- A virtual keyboard types with its own keymap, and only in the window that has
  the focus. Its keys never run a binding of the compositor. The window gets the
  session's keymap back when the keyboard ends. A keymap is a regular file of at
  most 1 MiB, and what it includes comes from the compositor's XKB data.
- Input of the user cancels every virtual device: what it holds is released and
  it does nothing more. One that is used while the user holds a key or button, or
  within a second of the user's last input, is cancelled too. So is every device
  by a lock, and a keyboard by another focus or a key of another one. A client goes on with a new device,
  as the driver makes for each action. It isn't told of the cancellation, so it
  must look at the result.
- Input of an agent does not put off the lock of an idle session.
- A client has at most 16 devices.

## Taking a grant back

A request on the [control socket](../../docs/desktop.md#control-socket) says what
agents may do from now on:

```json
{"request":"agents","allow":["observe"]}
```

- `allow` holds `observe`, `input`, both or neither. A grant that it leaves out is
  taken back, and has ended when the answer comes: the window lists and capture
  sessions stop as with a lock, and the virtual devices are cancelled as by input
  of the user.
- A grant can be given again, but only one that the command line offered. What
  ended stays so, and clients start anew.
- `STATE` has the member `agents` with the names of the current grants, or null
  without `--observer-socket`.
- An agent that can reach the control socket can give itself the grant again, and
  run every action besides. Keep that socket out of its sandbox.

## External oracle on x86-64 musl

Use the upstream source and Cargo.lock at `cua-driver-rs-v0.87.0`. Its SDK
omits desktop tools on **all** musl builds. Keep an unmodified binary as a
negative control. The test-only `desktop-musl.patch` enables the existing desktop
registry on dynamically linked musl while leaving static musl headless. Remove it
once the upstream dynamic build registers the desktop backend.

`window-places.patch` makes the driver take the places of windows from
`tinyland_observer_v1` where a compositor offers it, on any libc. Without it the
windows have size 0. It reads the protocol from this repository's XML, which the
recipe copies.

Use a disposable Alpine x86-64 build guest with Rust 1.97.1, Kache, mold,
pkgconf, the C build toolchain, X11 development headers and xorgproto.
Place the APKs named in [apks.sha256](apks.sha256) under
`.work/tmp/apks` and check them before extraction. These include development
and test data inputs. Direct ELF dependencies of the driver are libX11,
libXi, libxkbcommon, libgcc_s and musl. Supply libwayland-client for native
Wayland. The build enables the upstream portal features. The test supplies
neither a portal nor a session bus, X server or host display.

From Tinyland's root, with a fresh scratch directory:

```sh
export TMPDIR="$PWD/.work/tmp"
recipe="$PWD/tinyland/harness/cu4"
mkdir -p "$TMPDIR/sys"
(cd "$TMPDIR/apks" && sha256sum -c "$recipe/apks.sha256") || exit 1
for package in "$TMPDIR"/apks/*.apk; do
  tar -xzf "$package" -C "$TMPDIR/sys" usr || exit 1
done
rev=58fd2cf726de3cfae1cba29e0498a2fd97b2bdd1
git init "$TMPDIR/upstream"
git -C "$TMPDIR/upstream" remote add origin https://github.com/trycua/cua.git
git -C "$TMPDIR/upstream" fetch --filter=blob:none --depth=1 origin "$rev"
git -C "$TMPDIR/upstream" sparse-checkout set libs/cua-driver libs/cua libs/images
git -C "$TMPDIR/upstream" checkout --detach "$rev"
manifest="$TMPDIR/upstream/libs/cua-driver/rust/Cargo.toml"
echo "c8d31d547376eb9848865af050f7c7116152dbf894e142ae0d648bc0eb51e459  ${manifest%/*}/Cargo.lock" | sha256sum -c - || exit 1
export RUSTC_WRAPPER="$HOME/.cargo/bin/kache"
export CARGO_TARGET_DIR="$TMPDIR/driver-target"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_INCREMENTAL=false
export PKG_CONFIG_PATH="$TMPDIR/sys/usr/lib/pkgconfig"
export LIBRARY_PATH="$TMPDIR/sys/usr/lib" LD_LIBRARY_PATH="$TMPDIR/sys/usr/lib"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-feature=-crt-static -C link-arg=-fuse-ld=mold -L native=$TMPDIR/sys/usr/lib"
```

Run the following build from **outside** the Tinyland checkout with those
variables exported, so Cargo uses the external oracle's original registry.
Run once before patching and save the binary, then run again after:

```sh
git -C "$TMPDIR/upstream" apply --unidiff-zero "$recipe/desktop-musl.patch"
git -C "$TMPDIR/upstream" apply "$recipe/window-places.patch"
cp "$recipe/../../protocols/tinyland-observer-v1.xml" "${manifest%/*}/crates/platform-linux/protocol/"
```

Repeat with a second target directory and `--offline` to compare hashes.

```sh
cargo +1.97.1 build --locked --manifest-path "$manifest" -p cua-driver \
  --bin cua-driver --target x86_64-unknown-linux-musl \
  --features cua-driver/portal-input,cua-driver/portal-capture
sha256sum "$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/debug/cua-driver"
```

With `window-places.patch` also run its unit test. The harnesses show no window
that is off the output, so only this test covers one without a place:

```sh
cargo +1.97.1 test --locked --manifest-path "$manifest" -p platform-linux --lib \
  --target x86_64-unknown-linux-musl wayland::tinyland_observer
```

## Run

Back at the workspace root in a fresh shell, use the workspace nightly,
Kache and the XSH and DejaVuSans.ttf inputs from Dockerfile.test. Stage the
latter two under `.work/tmp` as `xsh` and `font.ttf`. Keep a separate build of
the default remote compositor without the qualification feature as a control.

```sh
export TMPDIR="$PWD/.work/tmp" RUSTC_WRAPPER="$HOME/.cargo/bin/kache"
mkdir -p "$TMPDIR/pictures"
cargo build --locked -p tinyland-launcher --bin view
cargo build --locked -p tinyland --no-default-features --features cua-qualification --bin tinyland
bwrap --unshare-pid --unshare-net --unshare-user --die-with-parent --clearenv \
  --ro-bind /usr /usr --ro-bind /bin /bin --ro-bind /lib /lib --dev /dev --proc /proc \
  --tmpfs /tmp --dir /home/test --ro-bind "$PWD/tinyland/xsh" /test/tinyland/xsh \
  --ro-bind "$PWD/launcher/tests" /test/launcher/tests \
  --ro-bind "$TMPDIR/xsh" /test/xsh --ro-bind "$TMPDIR/font.ttf" /test/font \
  --ro-bind "$TMPDIR/sys/usr/lib" /test/lib --ro-bind "$PWD/target/debug/view" /test/view \
  --ro-bind "$TMPDIR/driver-target/x86_64-unknown-linux-musl/debug/cua-driver" /test/driver \
  --ro-bind "$PWD/target/debug/tinyland" /test/opt --bind "$TMPDIR/pictures" /pictures --chdir /test \
  --setenv HOME /home/test --setenv PATH /usr/bin:/bin --setenv TMPDIR /tmp \
  --setenv XSH_MODULE_PATH /test --setenv LD_LIBRARY_PATH /test/lib \
  /test/xsh launcher/tests/cua-driver.xsh -- /test/opt /test/view /test/driver /test/font /test/lib /pictures
```

The harness starts a private daemon with native Wayland enabled. A daemon on
the applications' socket must be refused the list and the capture. On the
observer socket it requires one mapped view window with stable identity, a
positive PID and its exact place, a capture of the display and one of the window,
then an empty list and a refused capture after lock. The pictures stay in
`pictures`: the window's is 780x580 and equals the display's from (10, 10). The unmodified
musl control must report an unknown tool, and the driver without
`window-places.patch` must fail at the window's place. The default compositor
must refuse `--observer-socket`. An independent control for the place is the
upstream Linux x86-64 binary (release tarball SHA-256
`80206d5a4573f9f8ed033dcadb5b2ceb35fc0b74bfd3074756f609b5c8bed131`)
in an isolated glibc guest: it lists the window, and the harness stops at size 0.

An Ubuntu 24.04 container without a network, with `libxkbcommon0`, `xkb-data`,
`libxi6` and `libx11-6`, is such a guest: Tinyland, `view` and XSH are static
and run there unchanged.

With the patch `list_windows` gives the place of each window in the picture of the
display, the drawing order as `z_index` and whether any of it is on the output.
The places come from a copy that the driver makes for the list, so the picture of
a later `get_desktop_state` can already show others. Activation is not offered,
so the driver can act on the display (`scope` `desktop`) but not on a window it
names. TLR drives the lock transition
independently.

`launcher/tests/cua-input.xsh` lets the driver act. With `foot` and `wtype` in the
Ubuntu guest, run it with the compositor, the driver, `/usr/bin/foot` and the
guest's library directory:

```sh
XSH_MODULE_PATH=/test /test/xsh launcher/tests/cua-input.xsh -- /test/opt /test/driver /usr/bin/foot /usr/lib/x86_64-linux-gnu
```

The driver clicks into the middle of two terminals, where it says they are, and
types `héllo 😀`, a line that Ctrl+U clears, and another. A key of the user keeps
out what the driver types right after it, and a lock keeps out everything. The
terminals must have read exactly the expected lines. A drag must reach a terminal
that reports the mouse as one press, motion with the button held and one release.

`launcher/tests/cua-popup.xsh` needs `weston-terminal` in the Ubuntu guest and
takes it in place of `foot` (`/usr/bin/weston-terminal`). The driver opens the terminal's menu, closes it with
a click beside it, opens it again and chooses the entry that opens a second
terminal, which the driver must then list. The menu holds a grab, and it stays
although the driver's device that opened it is gone.
