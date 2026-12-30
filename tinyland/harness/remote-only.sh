#!/bin/sh
# Tests the build without the machine's own devices, and that it takes in none of their crates.
set -eu
XSH_MODULE_PATH="$PWD${XSH_MODULE_PATH:+:$XSH_MODULE_PATH}"
export XSH_MODULE_PATH
crates=$(cargo tree --offline --locked -p tinyland --no-default-features --edges normal --prefix none)
if printf '%s\n' "$crates" | grep -E '^(drm|evdev|seatd)'; then
    echo 'FAIL: a remote-only build takes in the crates above' >&2
    exit 1
fi
cargo test --offline --locked -p tinyland --no-default-features
cargo test --offline --locked -p tinyland --no-default-features --features cua-qualification --lib --test cli
cargo build --offline --locked -p tinyland --no-default-features
"$TINYLAND_TEST_XSH" launcher/tests/frames.xsh
exec cargo test --offline --locked -p tinyland-launcher --test session -- --ignored
