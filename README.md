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
  <a href="docs/commands.md">Commands</a> ·
  <a href="#documentation">Documentation</a> ·
  <a href="#problems">Problems</a>
</p>

<p align="center">
  <img src="assets/screenshot-app.png" alt="The rokast app while mirroring to a TV" width="360">
</p>

rokast uses **native Miracast** (Wi-Fi Display), the same way Android "Smart View"/"Cast" and Windows "Connect" (Win+K)
do it. The video goes from the laptop to the TV directly over Wi-Fi Direct. With `LINK=lan` or `LINK=auto` it can go over
your home network instead: [off by default, and **unencrypted**](docs/usage.md#over-the-home-network).

- **1080p30 with sound**, hardware encoding (NVENC / VAAPI) with software fallback
- **X11 and Wayland** (GNOME, KDE, sway, Hyprland...)
- **About 20 seconds** from start to picture; stopping cleans everything up
- **Your Wi-Fi stays connected** the whole time
- **Use the TV as a second screen**, not only a copy ([which desktops can](docs/second-screen.md))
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
| [Commands](docs/commands.md) | every command, by what you want to do |
| [Usage](docs/usage.md) | configuration file, sound, picture size, smooth motion, updating |
| [Desktop app](docs/desktop-app.md) | the window, the tray icon, start at login |
| [Second screen and Secure Boot](docs/second-screen.md) | use the TV as an extra screen, and when that works |
| [Compatibility](docs/compatibility.md) | what has been tested, and the limitations |
| [Troubleshooting](docs/troubleshooting.md) | common errors, lag |
| [How it works](docs/how-it-works.md) | why a Roku needs a patched `wpa_supplicant` |
| [FreeBSD](docs/freebsd.md) | building it there, sound, and what does not work |
| [Development](docs/development.md) | tests, releases, source layout |

## Problems

Run `rokast doctor`, then look in [troubleshooting](docs/troubleshooting.md). Still stuck, or it works on hardware not
listed? Open a [hardware report](https://github.com/papacasper/rokast/issues/new?template=hardware-report.md) with the
output of `rokast doctor --report`. To send a change, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Safety

- **Only your own TV can be selected**, never a neighbour's.
- rokast listens only on the direct link to the TV, not on your network.
- **`LINK=lan` and `LINK=auto` (both off by default) are different: picture and sound cross your home network
  unencrypted**, with `auto` whenever the TV offers it, and rokast listens there, for the TV's address only. See
  [Over the home network](docs/usage.md#over-the-home-network).
- Everything it sets up is removed when you stop.

[The details](docs/how-it-works.md#safety).

## License

MIT for this project's code (see [LICENSE](LICENSE)). `patches/hostap-2.11-roku.patch` modifies
[hostap](https://w1.fi/) and is distributed under hostap's BSD license; `scripts/build-supplicant`
downloads hostap from its upstream repository at build time.

Not affiliated with Roku, Inc. "Roku" is a trademark of Roku, Inc.; "Miracast" and "Wi-Fi Direct"
are trademarks of the Wi-Fi Alliance.
