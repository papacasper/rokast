#!/usr/bin/env bash
# tests/liveusb/test-boot.sh <iso>: boot the test USB image in QEMU (KVM, no screen) with rokast.check=1; the image
# reports its checks on the serial console and powers off. Pass = no "LIVECHECK FAIL" and a "LIVECHECK done".
set -euo pipefail
iso="${1:?iso}"
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
bsdtar -xf "$iso" -C "$t" arch/boot/x86_64/vmlinuz-linux arch/boot/x86_64/initramfs-linux.img
label=$(isoinfo -d -i "$iso" 2>/dev/null | sed -n 's/^Volume id: //p' || true)
label="${label:-ROKAST_LIVE}"
timeout 900 qemu-system-x86_64 -enable-kvm -cpu host -m 6144 -smp 4 -display none -vga std \
    -drive file="$iso",media=cdrom,readonly=on -no-reboot \
    -kernel "$t/arch/boot/x86_64/vmlinuz-linux" -initrd "$t/arch/boot/x86_64/initramfs-linux.img" \
    -append "archisobasedir=arch archisolabel=$label copytoram=n cow_spacesize=1G console=tty0 rokast.check=1" \
    -serial file:"$t/serial.log" || true
grep '^LIVECHECK' "$t/serial.log" | tr -d '\r' || true
grep -q '^LIVECHECK done' "$t/serial.log" || { echo "test-boot: FAIL (no report; last serial lines below)"; tail -20 "$t/serial.log"; exit 1; }
if grep -q '^LIVECHECK FAIL' "$t/serial.log"; then echo "test-boot: FAIL"; exit 1; fi
echo "test-boot: ok"
