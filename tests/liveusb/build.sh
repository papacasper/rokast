#!/usr/bin/env bash
# tests/liveusb/build.sh [out-dir]: build the rokast test USB image (Arch live ISO, every desktop, rokast-git from this
# repo's committed HEAD). Run as root on Arch. Needs archiso and docker.
# Playbook: playbooks/live-usb.md. Work files in /var/tmp/rokast-live (needs a Linux filesystem).
set -euo pipefail
here="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
w=/var/tmp/rokast-live
out="${1:-$w/out}"
[ "$(id -u)" = 0 ] || { echo "build: run as root"; exit 1; }
pacman -S --noconfirm --needed archiso grub libisoburn >/dev/null   # grub: the uefi.grub boot mode

# 1. rokast-git package from the committed HEAD (clean-container build + its tests), unless one is already there
mkdir -p "$w/pkg"
head=$(git -c safe.directory="$repo" -C "$repo" rev-parse --short=7 HEAD)   # the checkout may be owned by another uid
if [ -z "$(find "$w/pkg" -name "rokast-git-*g$head*-x86_64.pkg.tar.zst" 2>/dev/null)" ]; then
    rm -f "$w/pkg"/rokast-git-*.pkg.tar.zst
    bash "$repo/tests/test_pkg_arch.sh" rokast-git "$w/pkg"
fi
pkg=$(find "$w/pkg" -name "rokast-git-*g$head*-x86_64.pkg.tar.zst" ! -name "*debug*" | head -1)
echo "build: package $(basename "$pkg")"
rm -rf "$w/repo" && mkdir -p "$w/repo"
cp "$pkg" "$w/repo/"
repo-add -q "$w/repo/rokast-local.db.tar.gz" "$w/repo/$(basename "$pkg")"

# 2. profile = archiso baseline + ours
p="$w/profile"
rm -rf "$p" && cp -R /usr/share/archiso/configs/baseline "$p"
rm -f "$p/airootfs/etc/systemd/network/20-ethernet.network"   # NetworkManager runs the network here
rm -rf "$p/airootfs/etc/systemd/system/systemd-networkd-wait-online.service.d"
cp -R "$here/airootfs/." "$p/airootfs/"
rel=/usr/share/archiso/configs/releng/airootfs/etc/systemd/system
cp "$rel/pacman-init.service" "$rel/etc-pacman.d-gnupg.mount" "$p/airootfs/etc/systemd/system/"
# files from a non-Linux filesystem may carry no real modes: set them
find "$p/airootfs" -type f -exec chmod 644 {} +
chmod 755 "$p"/airootfs/usr/local/bin/*
chmod 440 "$p/airootfs/etc/sudoers.d/10-live-wheel"
chmod 400 "$p/airootfs/etc/shadow"
s="$p/airootfs/etc/systemd/system"
mkdir -p "$s/multi-user.target.wants"
ln -sf /usr/lib/systemd/system/sddm.service "$s/display-manager.service"
ln -sf /usr/lib/systemd/system/NetworkManager.service "$s/multi-user.target.wants/NetworkManager.service"
for u in rokast-live-setup.service rokast-live-check.service pacman-init.service; do
    ln -sf "/etc/systemd/system/$u" "$s/multi-user.target.wants/$u"
done

# packages: baseline minus VM agents and cloud-init (it waits for a cloud at boot), plus ours
grep -vxE 'cloud-init|hyperv|open-vm-tools|qemu-guest-agent|virtualbox-guest-utils-nox' "$p/packages.x86_64" > "$p/pk"
grep -vE '^\s*(#|$)' "$here/packages.x86_64" >> "$p/pk"
sort -u "$p/pk" > "$p/packages.x86_64" && rm "$p/pk"
printf '\n[rokast-local]\nSigLevel = Optional TrustAll\nServer = file://%s\n' "$w/repo" >> "$p/pacman.conf"

sed -i -e 's/^iso_name=.*/iso_name="rokast-live"/' \
       -e 's/^iso_label=.*/iso_label="ROKAST_LIVE"/' \
       -e 's/^iso_application=.*/iso_application="rokast test USB"/' \
       -e 's/^iso_publisher=.*/iso_publisher="rokast <https:\/\/github.com\/papacasper\/rokast>"/' "$p/profiledef.sh"
cat >> "$p/profiledef.sh" <<'PERMS'
file_permissions+=(
  ["/etc/sudoers.d/10-live-wheel"]="0:0:440"
  ["/usr/local/bin/rokast-live-setup"]="0:0:755"
  ["/usr/local/bin/rokast-live-check"]="0:0:755"
  ["/usr/local/bin/rokast-report"]="0:0:755"
  ["/usr/local/bin/rokast-usb-update"]="0:0:755"
)
PERMS

# 3. boot entries: no copy to RAM (the image is several GB), 4 GB of writable space, and a "persistent" entry that
# keeps changes in Ventoy's persistence file (an ext4 image labelled vtoycow)
params='copytoram=n cow_spacesize=4G'
for f in "$p/grub/grub.cfg" "$p/grub/loopback.cfg"; do
    python3 - "$f" "$params" <<'PY'
import re, sys
path, params = sys.argv[1], sys.argv[2]
s = open(path).read()
s = re.sub(r'(\n\s*linux /%INSTALL_DIR%/boot/%ARCH%/vmlinuz-linux [^\n]*)', lambda m: m.group(1) + ' ' + params, s, count=1)
m = re.search(r'\nmenuentry "Arch Linux[^\n]*\{.*?\n\}', s, re.S)
assert m, path
first = m.group(0)
named = first.replace('"Arch Linux', '"rokast test USB', 1)
pers = named.replace('rokast test USB', 'rokast test USB, persistent (Ventoy)', 1)
pers = re.sub(r"--id '[^']*'", "--id 'rokast-persistent'", pers)
pers = re.sub(r'(vmlinuz-linux [^\n]*)', lambda m: m.group(1) + ' cow_label=vtoycow', pers, count=1)
s = s.replace(first, named + pers, 1)
open(path, 'w').write(s)
PY
done
sl="$p/syslinux/syslinux-linux.cfg"
sed -i "s|^APPEND archisobasedir.*|& $params|; s|^MENU LABEL Arch Linux|MENU LABEL rokast test USB|" "$sl"
printf '\nLABEL rokastp\nMENU LABEL rokast test USB, persistent (Ventoy, BIOS)\n%s\n%s\n%s cow_label=vtoycow\n' \
    "$(grep '^LINUX' "$sl" | head -1)" "$(grep '^INITRD' "$sl" | head -1)" "$(grep '^APPEND' "$sl" | head -1)" >> "$sl"
grep -c cow_label=vtoycow "$p/grub/grub.cfg" "$p/grub/loopback.cfg" "$sl"

# 4. build
rm -rf "$w/work"
mkdir -p "$out"
mkarchiso -v -r -w "$w/work" -o "$out" "$p"
iso=$(find "$out" -maxdepth 1 -name "rokast-live-*.iso" -newer "$p/profiledef.sh" | head -1)
sha256sum "$iso" > "$iso.sha256"
echo "build: ok $iso ($(du -h "$iso" | cut -f1))"
