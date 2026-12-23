# live-usb

when: testing rokast on real hardware (Wi-Fi chip, Intel/NVIDIA) under every desktop without changing the installed system
tools: tests/liveusb/{build.sh,test-boot.sh,packages.x86_64,airootfs/,ventoy/ventoy.json}
cost: free (needs a USB stick of 32 GB or more)

## What it is

An Arch live ISO with GNOME, KDE Plasma, Hyprland, Sway, COSMIC (Wayland) and XFCE, Cinnamon (X11), NVIDIA (nvidia-open)
and Intel VA-API drivers, NetworkManager on wpa_supplicant, Chromium + mpv, and rokast-git built from the repo's
committed HEAD. Login: `tester` / `rokast` (sudo without password, in the rokast group). The login screen (SDDM) lists
every session. On Ventoy, a persistence file keeps /home, reports and newer rokast builds across boots.

## Build (any Arch host, as root)

1. Commit what should be tested (the package is built from HEAD, not the working tree).
2. `sudo bash tests/liveusb/build.sh` (output in `/var/tmp/rokast-live/out/`, or give an out-dir).
3. `sudo bash tests/liveusb/test-boot.sh /var/tmp/rokast-live/out/rokast-live-<date>-x86_64.iso`

## Verify

- build: `build: ok <iso>` and a `.sha256` next to it.
- test-boot: every `LIVECHECK ok`, then `test-boot: ok` (sddm, NetworkManager, tester in rokast group, rokast +
  helper + patched supplicant, nvidia module, all 7 sessions).

## Make the USB (erases the whole drive)

1. Persistence file (once): `cd /var/tmp/rokast-live/out && truncate -s 16G rokast-live.dat &&
   mkfs.ext4 -F -L vtoycow rokast-live.dat` (label `vtoycow` is what Ventoy and archiso expect for Arch).
2. Ventoy 1.1.19 (`ventoy-1.1.19-linux.tar.gz` from github.com/ventoy/Ventoy releases; check its sha256 against the
   release notes). Find the drive with `lsblk -o NAME,SIZE,MODEL,TRAN` and be sure of it: this wipes it.
   `sudo sh Ventoy2Disk.sh -i -g /dev/sdX` (GPT; Secure Boot support is on by default).
3. Mount the data partition (label `Ventoy`, exFAT) and copy: `rokast-live-<date>-x86_64.iso` as `rokast-live.iso`,
   `rokast-live.dat` to `persistence/` (copy to a temporary name and rename when complete, so an interrupted copy is
   never taken for the real file), `tests/liveusb/ventoy/ventoy.json` to `ventoy/`, and make `rokast-reports/`.
4. Verify: `sha256sum` of `rokast-live.iso` on the drive equals the `.sha256` next to the built image, and of
   `persistence/rokast-live.dat` equals the source file's.
5. New image later: copy the new ISO only (keep Ventoy and the persistence file). New rokast only: copy
   `rokast-git-*.pkg.tar.zst` (`/var/tmp/rokast-live/pkg/`) to the drive's root, run `rokast-usb-update` on the live
   system. More ISOs (multiboot): copy them to the drive's root.

## Boot

- Pick the USB (UEFI) in the firmware's boot menu.
- Secure Boot: Ventoy's own loader can be enrolled on first boot (MOK screen, "Enroll key from disk"), but Arch's
  kernel and the NVIDIA module are not signed, so plan on Secure Boot off. If the machine has disk encryption tied to
  Secure Boot / the TPM, have its recovery key before changing that setting.
- Ventoy menu: `rokast-live.iso` (persistence is chosen automatically, ventoy.json `autosel`), then in the image's
  menu "rokast test USB, persistent (Ventoy)". The plain entry boots clean (4 GB of RAM-backed changes).

## Test session

- Log in to one desktop, run `rokast-report "<what you tested>"`: saves doctor --report, selftest, GPUs, render nodes,
  Wi-Fi modes, portals to `~/rokast-reports/` and to `<USB>/rokast-reports/`. Log out, next desktop.
- Cast only when the TV owner says the TV is free, each time.

## Not covered

- Secure Boot on, other laptops' Wi-Fi chips (see the USB Wi-Fi + VM idea in the vault note), Ubuntu/.deb packaging.
