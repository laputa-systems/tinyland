# Native Wayland driver qualification

Run only in a disposable, isolated session. Every client of a qualification
desktop can read unlocked window titles. Build with `cua-qualification` and
run with both `--remote` and `--desktop` to offer
`ext_foreign_toplevel_list_v1`. The physical compositor, default builds and
installed image need no driver, desktop service or additional runtime.

## External oracle on x86-64 musl

Use the upstream source and Cargo.lock at `cua-driver-rs-v0.87.0`. Its SDK
omits desktop tools on **all** musl builds. Keep an unmodified binary as a
negative control. The test-only patch enables the existing desktop registry
on dynamically linked musl while leaving static musl headless. Remove it once
the upstream dynamic build registers the desktop backend.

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
Run once before patching and save the binary, then run again after
`git -C "$TMPDIR/upstream" apply --unidiff-zero "$recipe/desktop-musl.patch"`.
Repeat with a second target directory and `--offline` to compare hashes.

```sh
cargo +1.97.1 build --locked --manifest-path "$manifest" -p cua-driver \
  --bin cua-driver --target x86_64-unknown-linux-musl \
  --features cua-driver/portal-input,cua-driver/portal-capture
sha256sum "$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/debug/cua-driver"
```

## Run

Back at the workspace root in a fresh shell, use the workspace nightly,
Kache and the XSH and DejaVuSans.ttf inputs from Dockerfile.test. Stage the
latter two under `.work/tmp` as `xsh` and `font.ttf`. Keep a separate build of
the default remote compositor without the qualification feature as a control.

```sh
export TMPDIR="$PWD/.work/tmp" RUSTC_WRAPPER="$HOME/.cargo/bin/kache"
cargo build --locked -p tinyland-launcher --bin view
cargo build --locked -p tinyland --no-default-features --features cua-qualification --bin tinyland
bwrap --unshare-pid --unshare-net --unshare-user --die-with-parent --clearenv \
  --ro-bind /usr /usr --ro-bind /bin /bin --ro-bind /lib /lib --dev /dev --proc /proc \
  --tmpfs /tmp --dir /home/test --ro-bind "$PWD/tinyland/xsh" /test/tinyland/xsh \
  --ro-bind "$PWD/launcher/tests" /test/launcher/tests \
  --ro-bind "$TMPDIR/xsh" /test/xsh --ro-bind "$TMPDIR/font.ttf" /test/font \
  --ro-bind "$TMPDIR/sys/usr/lib" /test/lib --ro-bind "$PWD/target/debug/view" /test/view \
  --ro-bind "$TMPDIR/driver-target/x86_64-unknown-linux-musl/debug/cua-driver" /test/driver \
  --ro-bind "$PWD/target/debug/tinyland" /test/opt --chdir /test \
  --setenv HOME /home/test --setenv PATH /usr/bin:/bin --setenv TMPDIR /tmp \
  --setenv XSH_MODULE_PATH /test --setenv LD_LIBRARY_PATH /test/lib \
  /test/xsh launcher/tests/cua-driver.xsh -- /test/opt /test/view /test/driver /test/font /test/lib
```

The harness starts a private daemon with native Wayland enabled. It requires
one mapped view window with stable identity and a positive PID, then an
empty list after lock. The unmodified musl control must report an unknown
tool. The default compositor must fail enumeration. For an independent
positive control substitute the upstream Linux x86-64 binary (release tarball
SHA-256 `80206d5a4573f9f8ed033dcadb5b2ceb35fc0b74bfd3074756f609b5c8bed131`)
with its glibc loader and libraries in an isolated glibc guest.

Only discovery is gated. The JSON reports display and capture probe results
separately. The list protocol supplies no bounds, activation or input.
Native output capture needs a supported source such as wlr screencopy.
Virtual pointer and keyboard injection require separate authorization and
protocol support. TLR drives the lock transition independently.
