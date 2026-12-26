#!/bin/sh
# Tests the build without the machine's own devices, and that it takes in none of their crates.
set -eu
crates=$(cargo tree --offline --locked -p tinyland --no-default-features --edges normal --prefix none)
if printf '%s\n' "$crates" | grep -E '^(drm|evdev|seatd)'; then
    echo 'FAIL: a remote-only build takes in the crates above' >&2
    exit 1
fi
exec cargo test --offline --locked -p tinyland --no-default-features
