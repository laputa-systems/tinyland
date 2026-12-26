#!/bin/sh
# dma-buf proof: a remote session inside a disposable guest, given vgem dma-bufs whose fences are still pending.
#
# The guest is the pinned kernel, its vgem module, busybox and two static binaries in an initramfs. It needs no disk, no
# GPU and no network, and it runs without KVM, only slower.
set -eu
cd "${0%/*}/.."
LOCK="$PWD/guest/dmabuf-packages.sha256"
CACHE="$PWD/.work/dl/apk"
ROOT="$PWD/.work/dmabuf-root"
CONSOLE="$PWD/.work/dmabuf-console.log"
MIRROR="${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}"
mkdir -p .work/tmp
export TMPDIR="$PWD/.work/tmp"
rm -rf "$PWD/.work/dmabuf-root"
mkdir -p "$ROOT/packages" "$ROOT/image/bin" "$ROOT/image/dev" "$ROOT/image/proc" "$ROOT/image/sys" "$ROOT/image/tmp"
while read -r _ package; do
  [ -f "$CACHE/$package" ] && continue
  mkdir -p "$CACHE/${package%/*}"
  curl --fail --location "$MIRROR/$package" --output "$CACHE/$package.part"
  mv "$CACHE/$package.part" "$CACHE/$package"
done < "$LOCK"
(cd "$CACHE" && sha256sum -c "$LOCK")
while read -r _ package; do
  # An apk is three concatenated gzip streams; tar warns about its checksum headers.
  tar -xzf "$CACHE/$package" -C "$ROOT/packages" 2>/dev/null
done < "$LOCK"
cargo build --locked --release --target x86_64-unknown-linux-musl -p tinyland --bin tinyland --example dmabuf_proof
RELEASE=../target/x86_64-unknown-linux-musl/release
cp "$ROOT/packages/bin/busybox.static" "$ROOT/image/bin/busybox"
cp "${TINYLAND_BIN:-$RELEASE/tinyland}" "$ROOT/image/bin/tinyland"
cp "$RELEASE/examples/dmabuf_proof" "$ROOT/image/bin/"
cp guest/dmabuf-proof "$ROOT/image/init"
chmod +x "$ROOT/image/init"
gzip -dc "$ROOT"/packages/lib/modules/*/kernel/drivers/gpu/drm/vgem/vgem.ko.gz > "$ROOT/image/vgem.ko"
(cd "$ROOT/image" && find . | cpio -o -H newc 2>/dev/null) | gzip -1 > "$ROOT/initramfs"
timeout 300 "${QEMU:-qemu-system-x86_64}" -M q35 -m 512 -smp 2 -cpu max -accel kvm -accel tcg \
  -kernel "$ROOT/packages/boot/vmlinuz-lts" -initrd "$ROOT/initramfs" \
  -append "console=ttyS0 quiet panic=-1" \
  -nodefaults -display none -serial file:"$CONSOLE" -no-reboot || { tail -n 40 "$CONSOLE"; exit 1; }
if ! grep -q '^DMABUF_PROOF_OK' "$CONSOLE"; then
  tail -n 40 "$CONSOLE"
  exit 1
fi
grep '^DMABUF_PROOF' "$CONSOLE"
