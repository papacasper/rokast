<p align="center">
  <img src="assets/logo.svg" alt="Rokast — Linux to Roku screen mirroring" width="700">
</p>

<p align="center">
  <b>Mirror a Linux desktop to a Roku TV over Wi-Fi. No cable, no app on the TV, no account.</b>
</p>

<p align="center">
  <a href="https://github.com/papacasper/rokast/actions/workflows/ci.yml"><img src="https://github.com/papacasper/rokast/actions/workflows/ci.yml/badge.svg" alt="ci"></a>
  <a href="https://github.com/papacasper/rokast/releases/latest"><img src="https://img.shields.io/github/v/release/papacasper/rokast" alt="latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#use-it">Use it</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="#problems">Problems</a>
</p>

rokast uses **native Miracast** (Wi-Fi Display), the same way Android "Smart View"/"Cast" and Windows "Connect" (Win+K)
do it. The video goes from the laptop to the TV directly over Wi-Fi Direct.

- **1080p30 with sound**, hardware encoding (NVENC / VAAPI) with software fallback
- **X11 and Wayland** (GNOME, KDE, sway, Hyprland...)
- **About 20 seconds** from start to picture; stopping cleans everything up
- **Your Wi-Fi stays connected** the whole time
- **Desktop app and tray icon**, or one command in a terminal

> **Poll: which display server do you run rokast on?** Your answer helps decide how much X11 support to keep.
> [Vote in Discussions](https://github.com/papacasper/rokast/discussions/25), it takes one click.

## Install

| Your system | How |
|---|---|
| Arch / Manjaro | `yay -S rokast` (AUR; `rokast-git` for main) |
| Debian 12+ / Ubuntu 22.04+ | download the `.deb` from the [latest release](https://github.com/papacasper/rokast/releases/latest), then `sudo apt install ./rokast_*_amd64.deb` |
| Fedora 43+ | download the `.rpm` from the latest release, then `sudo dnf install ./rokast-*.x86_64.rpm` |
| Anything else | [from source or the release tarball](docs/install.md) |

Fedora's own `ffmpeg-free` has no libx264; RPM Fusion's `ffmpeg` gives a sharper picture (`rokast doctor` says which
encoder it uses).

## Use it

1. **On the TV:** Settings > System > Screen mirroring > Screen mirroring mode = **Prompt** (or Always allow).
2. **Check your computer:** `rokast doctor`
3. **Mirror:** open the **rokast** app (or run `rokast ui`), pick the TV and press **Start mirroring**. In a terminal:

   ```bash
   rokast list                  # the Rokus on your network
   rokast start "Living Room"   # Ctrl+C to stop
   ```

The computer and the TV need to be on the same network once per run, so rokast can check the TV is yours. For a TV
that is not on your network, see [usage](docs/usage.md).

## Documentation

| Page | What's in it |
|---|---|
| [Usage](docs/usage.md) | commands, configuration file, sound, picture size, smooth motion, updating |
| [Desktop app](docs/desktop-app.md) | the window, the tray icon, start at login |
| [Second screen and Secure Boot](docs/second-screen.md) | use the TV as an extra screen, and when that works |
| [Compatibility](docs/compatibility.md) | what has been tested, and the limitations |
| [Troubleshooting](docs/troubleshooting.md) | common errors, lag |
| [How it works](docs/how-it-works.md) | why a Roku needs a patched `wpa_supplicant` |
| [Development](docs/development.md) | tests, releases, source layout |

## Problems

Run `rokast doctor`, then look in [troubleshooting](docs/troubleshooting.md). Still stuck, or it works on hardware not
listed? Open a [hardware report](https://github.com/papacasper/rokast/issues/new?template=hardware-report.md) with the
output of `rokast doctor --report`. To send a change, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Safety

- **Only your own TV can be selected.** A Wi-Fi Direct peer is only connectable if a Roku on your
  own LAN (answering Roku ECP on port 8060) reports the same name *and* a Wi-Fi MAC matching the
  peer's P2P address. Neighbours' TVs that are merely in radio range are never used.
  With `TV_MAC` (or `--mac`) you vouch for the TV yourself: rokast uses only the TV with that address, without the
  network check. Copy it from the TV's own screen. A TV is remembered (`known-tvs.json`) only after it has played
  rokast's stream, so a neighbour's TV never gets in by accident.
- The RTSP listener is bound to the Wi-Fi Direct interface only (`SO_BINDTODEVICE`), never the LAN.
- DHCP on the TV link installs no default route and no DNS servers.
- Everything is removed on exit: the patched supplicant, the P2P interface and the DHCP client.

## License

MIT for this project's code (see [LICENSE](LICENSE)). `patches/hostap-2.11-roku.patch` modifies
[hostap](https://w1.fi/) and is distributed under hostap's BSD license; `scripts/build-supplicant`
downloads hostap from its upstream repository at build time.

Not affiliated with Roku, Inc. "Roku" is a trademark of Roku, Inc.; "Miracast" and "Wi-Fi Direct"
are trademarks of the Wi-Fi Alliance.
