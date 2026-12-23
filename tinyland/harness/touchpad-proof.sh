#!/bin/sh
# Touchpad proof: a uinput touchpad inside a disposable guest, read by libinput and by a seat-mediated desktop.
#
# Every scenario in tests/touchpad/scenarios.rs states what each reader must report, and why the two differ.
set -eu
cd "${0%/*}/.."
mkdir -p .work/tmp
BUILD=.work/touchpad-build.log
bash harness/build-guest.sh > "$BUILD" 2>&1 || { tail -n 20 "$BUILD"; exit 1; }
ORACLE="$PWD/.work/libinput-root"
bash harness/prepare-guest.sh "$ORACLE" guest/libinput-packages.sha256 3.23.3 \
  42d0e6d8de5521e7bf92e075e032b5690c1d948fa9775efa32a51a38b25460fb > "$BUILD" 2>&1 || { tail -n 20 "$BUILD"; exit 1; }
export TMPDIR="$PWD/.work/tmp"
cargo build --locked --release --target x86_64-unknown-linux-musl -p tinyland --example touchpad_proof
PROOF=../target/x86_64-unknown-linux-musl/release/examples/touchpad_proof
ROOT="$PWD/.work/touchpad-root"
IMAGE="$PWD/.work/touchpad.img"
rm -rf "$ROOT"
cp -a .work/guest-root "$ROOT"
cp -a "$ORACLE" "$ROOT/oracle"
cp "$PROOF" guest/touchpad-proof "$ROOT/usr/local/bin/"
chmod +x "$ROOT/usr/local/bin/touchpad-proof"
truncate -s 0 "$IMAGE"
truncate -s 1G "$IMAGE"
mkfs.ext4 -q -d "$ROOT" "$IMAGE"

QMP_SOCK="$PWD/.work/qmp-touchpad.sock"
CONSOLE="$PWD/.work/touchpad-console.log"
REPORT="$PWD/.work/touchpad-report.log"
SCREENSHOT="$PWD/.work/touchpad.png"
rm -f "$QMP_SOCK" "$CONSOLE" "$REPORT" "$SCREENSHOT"
cleanup() {
  result=$?
  trap - EXIT
  if [ -n "${QEMU_PID:-}" ]; then
    kill "$QEMU_PID" 2>/dev/null || true
    wait "$QEMU_PID" 2>/dev/null || true
  fi
  rm -f "$QMP_SOCK"
  exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
"${QEMU:-qemu-system-x86_64}" -M q35 -m 1024 -cpu host -enable-kvm \
  -vga none -device virtio-gpu-pci -device virtio-keyboard-pci \
  -kernel .work/vmlinuz-virt -initrd .work/initramfs-virt \
  -append "console=tty0 console=ttyS0 root=/dev/vda rootfstype=ext4 rw init=/init TINYLAND_MODE=touchpad" \
  -drive file="$IMAGE",format=raw,if=virtio \
  -display none -serial file:"$CONSOLE" -serial file:"$REPORT" \
  -qmp unix:"$QMP_SOCK",server=on,wait=off \
  -no-reboot > .work/qemu-touchpad.log 2>&1 &
QEMU_PID=$!
attempts=600
while [ "$attempts" -gt 0 ]; do
  attempts=$((attempts - 1))
  if rg -q TOUCHPAD_PROOF_FAILED "$CONSOLE" 2>/dev/null; then break; fi
  # libinput is first to see the pause, the desktop second.
  pauses="$(rg -c 'TOUCHPAD_PLAYING swipe-that-pauses' "$CONSOLE" 2>/dev/null || true)"
  if [ ! -e "$SCREENSHOT" ] && [ "$pauses" = 2 ]; then
    sleep 1.5
    python3 harness/qmp.py "$QMP_SOCK" screendump "$SCREENSHOT"
  fi
  if ! kill -0 "$QEMU_PID" 2>/dev/null; then break; fi
  sleep 0.5
done
if ! rg -q TOUCHPAD_PROOF_DONE "$CONSOLE"; then
  tail -n 40 "$CONSOLE"
  echo 'FAIL: the guest did not finish'
  exit 1
fi
READ_LINES=.work/touchpad-lines.log
tr -d '\r' < "$REPORT" > "$READ_LINES"
result=0
for reader in libinput session; do
  for setting in swipe drag; do
    log=".work/touchpad-$reader-$setting.log"
    sed -n "s/^$reader-$setting|//p" "$READ_LINES" > "$log"
    echo "== $reader, three fingers $setting"
    "$PROOF" check "$reader" "$setting" "$log" || result=1
  done
done
python3 -B harness/check-swipe.py "$SCREENSHOT" || result=1
rg -q 'compositor-swipe\|TINYLAND_POINTER .*kind=touchpad' "$REPORT" || { echo 'FAIL: the session did not adopt the touchpad'; result=1; }
rg -q 'compositor-swipe\|TINYLAND_TOUCHPAD_RESYNC' "$REPORT" || { echo 'FAIL: the kernel dropped no events'; result=1; }
rg -q 'TOUCHPAD_UNPLUGGED' "$CONSOLE" || { echo 'FAIL: unplugging was not exercised'; result=1; }
if [ "$result" = 0 ]; then echo TOUCHPAD_PROOF_OK; fi
exit "$result"
