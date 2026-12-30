# Install from source or a release tarball

[Back to the README](../README.md)

1. Dependencies:

   ```bash
   # Arch / Manjaro
   sudo pacman -S --needed git base-devel ffmpeg iw dhcpcd wpa_supplicant libnl openssl
   # Debian / Ubuntu
   sudo apt install git build-essential pkg-config ffmpeg iw dhcpcd wpasupplicant libnl-3-dev libnl-genl-3-dev libssl-dev
   # (older releases: dhcpcd5; newer: dhcpcd-base)
   # Fedora
   sudo dnf install git gcc make pkgconf ffmpeg iw dhcpcd wpa_supplicant libnl3-devel openssl-devel
   # Wayland sessions additionally need GStreamer with PipeWire, and pw-dump to notice that a shared window changed size:
   #   Arch/Manjaro:  sudo pacman -S --needed gstreamer gst-plugins-base gst-plugin-pipewire pipewire
   #   Debian/Ubuntu: sudo apt install gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-pipewire pipewire-bin
   #   Fedora:        sudo dnf install gstreamer1 gstreamer1-plugins-base pipewire-gstreamer pipewire-utils
   # plus your desktop's portal backend (usually already installed: xdg-desktop-portal-gnome / -kde / -wlr / -hyprland)
   # A git clone also needs Rust 1.92 or newer (cargo, from https://rustup.rs or your distro; the `cargo` package of
   # Debian 13 and Ubuntu 24.04 is older, see "Desktop app") and the GTK 4 dev files for the app (libgtk-4-dev /
   # gtk4-devel / gtk4); a release tarball has both programs prebuilt.
   ```

2. Get rokast, either the latest [release](https://github.com/papacasper/rokast/releases) tarball
   (`tar xzf rokast-*-x86_64-linux.tar.gz && cd rokast-*`; `rokast` and the desktop app are prebuilt, so no Rust needed)
   or a git clone as below. Then install it for your user. This puts `rokast` on your PATH (`~/.local/bin`), adds the
   desktop app to the app menu, and builds the patched `wpa_supplicant` (it is only used by this tool, in its own
   control directory; your system `wpa_supplicant` is not replaced):

   ```bash
   git clone https://github.com/papacasper/rokast && cd rokast
   scripts/install
   ```

   Installed files live in `~/.local/share/rokast/` (one folder per version), settings in `~/.config/rokast/`.
   To upgrade, run `rokast update` (from v0.5.0 on: downloads the latest release, checks its signature, installs
   it; see [Updating](usage.md#updating)), or run `scripts/install` from the newer release yourself. Your settings are kept,
   and the supplicant is only rebuilt when its patch changed. `scripts/install --rollback` goes back to the previous version,
   `scripts/install --uninstall` removes everything except your settings. Upgrading from v0.1.0 moves your old
   `config/rokast.conf` to `~/.config/rokast/rokast.conf` automatically.

3. Configure (optional):

   ```bash
   mkdir -p ~/.config/rokast && cp config/rokast.conf.example ~/.config/rokast/rokast.conf   # set TARGET to your TV's name
   ```

4. On the TV: **Settings > System > Screen mirroring > Screen mirroring mode = Prompt** (or Always allow).

5. Check everything:

   ```bash
   rokast doctor
   ```

   (Without installing, everything also runs straight from the folder: `scripts/build-supplicant` once, then
   `scripts/rokast ...`.)

   **Password.** A mirror asks for your password once, through polkit (or once through `sudo` where polkit is not
   installed). It is not saved. To skip the prompt, join the `rokast` group and log out and back in:

   ```bash
   sudo usermod -aG rokast "$USER"    # packages create the group; from a git clone, run scripts/install-priv first
   ```

   `scripts/install-priv` installs the helper, the polkit policy and a sudoers rule that allows only that helper.
   `rokast doctor` reports whether they are installed.
