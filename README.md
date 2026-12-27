<p align="center">
  <img src="assets/logo.svg" alt="Rokast — Linux to Roku screen mirroring" width="700">
</p>

# rokast

[![ci](https://github.com/papacasper/rokast/actions/workflows/ci.yml/badge.svg)](https://github.com/papacasper/rokast/actions/workflows/ci.yml)

> **Poll: which display server do you run rokast on?** Your answer helps decide how much X11 support to keep.
> [Vote in Discussions](https://github.com/papacasper/rokast/discussions/25), it takes one click.

Mirror a Linux desktop to a Roku TV over **native Miracast** (Wi-Fi Display), the same way Android
"Smart View"/"Cast" and Windows "Connect" (Win+K) do it. Nothing is installed on the TV and no
app or account is needed. The video goes from the laptop to the TV directly over Wi-Fi Direct.

- 1080p30 H.264 video + AAC audio, hardware encoding (NVENC / VAAPI) with software fallback
- X11 and Wayland (GNOME, KDE, sway, Hyprland... through the standard screen-sharing portal)
- ~20 s from `rokast start` to picture, Ctrl+C to stop and fully clean up
- Your normal Wi-Fi connection stays up the whole time (routes and DNS untouched)
- One Rust program plus `ffmpeg`, `iw`, `dhcpcd` and a patched `wpa_supplicant` (and GStreamer on Wayland); no Python

```
$ scripts/rokast start "Living Room"
target: Living Room (192.168.1.50, p2p 4e:xx:xx:xx:xx:xx)
joining the TV's Wi-Fi Direct group...
wfd: listening on p2p-wlo1-mir:7236 for the sink
wfd: sink 172.29.243.225 connected
link up: p2p-wlo1-mir 172.29.243.238, waiting for the TV to connect
wfd: negotiated 1920x1080@30 high L4.0 AAC
encoder: h264_nvenc
```

> **Why does this exist?** The standard Linux way to join a Wi-Fi Direct group
> (`wpa_supplicant`'s `p2p_connect ... join`, which NetworkManager-based tools use) gets a link to a
> Roku, but the Roku never starts the stream, at least on the hardware tested here. [docs/how-it-works.md](docs/how-it-works.md) explains what the Roku actually
> requires and why a small patch to `wpa_supplicant` is needed.

## Status / compatibility

`rokast selftest` runs the real capture + encode pipeline into a file for 5 seconds and checks it with ffprobe, without
a TV, so capture and encoding can be tested on any machine. `rokast doctor --report` adds it to a full hardware report.

| Path | Result | Tested on |
|---|---|---|
| Full mirror to a Roku | works | Roku TV G512X; Manjaro, XFCE on X11, Intel AX211 Wi-Fi (iwlwifi) |
| X11 capture + NVENC | works (selftest + live) | same laptop, NVIDIA RTX 4060 Mobile |
| X11 capture + VAAPI (Intel) | works (selftest) | same laptop, Intel Raptor Lake UHD, intel-media-driver |
| X11 capture + libx264 | works (selftest) | same laptop |
| Wayland, wlroots portal | works (live) | sway 1.12 + xdg-desktop-portal-wlr (headless session, same laptop) |
| Desktop app without a tray host | works | same laptop, app on a D-Bus session with no StatusNotifierWatcher |
| Wayland, GNOME portal | works (CI) | GNOME Shell 49 headless + xdg-desktop-portal-gnome, Fedora 43 (`wayland` workflow: selftest through the real share dialog) |
| Wayland, KDE portal | needs a report | Plasma 6 share dialog opens and is answered in CI, but KWin screencasts only with OpenGL compositing, which needs a GPU the CI runners lack; please [report](https://github.com/papacasper/rokast/issues/new/choose) how it goes |
| VAAPI (AMD) | untested | |
| Full mirror on another Wi-Fi chip | untested | |

It should work on any Roku device that accepts screen mirroring from Android phones, and on any
Linux machine whose Wi-Fi chip supports P2P-client mode (`iw list` shows `P2P-client` under
"Supported interface modes"; most Intel AX2xx/AX1xx/9xxx cards do). Reports for other hardware
are welcome: open a [hardware report](https://github.com/papacasper/rokast/issues/new?template=hardware-report.md)
with the output of `rokast doctor --report`.

Limitations:
- Needs **NetworkManager** using wpa_supplicant, with a control socket (`sudo ls /run/wpa_supplicant` shows
  `p2p-dev-<wifi>` or `<wifi>`). Cards whose driver offers no `P2P-device`, such as the Realtek RTL8852BE on the stock
  `rtw89` driver, are driven through `<wifi>`; joining a TV that way has not been confirmed yet
  ([#27](https://github.com/papacasper/rokast/issues/27)).
- Uses a privileged helper for the network setup (interface creation, wpa_supplicant, dhcpcd). One admin password per run; members of the `rokast` group are not asked, and the password is never stored.
- VAAPI needs your GPU's VA-API driver: `intel-media-driver` (Intel Broadwell and newer; the old `libva-intel-driver`
  does not support recent chips) or Mesa's VA-API driver (AMD). `ENCODER=auto` only picks VAAPI if a few frames
  actually encode in the CBR mode the stream uses. The free Intel driver often cannot do CBR (only CQP); `rokast
  doctor` says so and suggests the non-free build (`intel-media-va-driver-non-free` on Debian/Ubuntu). Until that is
  installed, rokast uses CQP on the same GPU, or libx264 if VAAPI cannot encode at all.
- Non-Roku Miracast sinks (Samsung/LG TVs, dongles) may work but are untested.

## Install

**Packages** (from v0.3.0; they include the patched `wpa_supplicant` and the desktop app; skip the steps below):

- Arch / Manjaro: from the AUR, `yay -S rokast` (or `rokast-git` for main).
- Debian 12+ / Ubuntu 22.04+: download `rokast_X.Y.Z_amd64.deb` from the
  [latest release](https://github.com/papacasper/rokast/releases/latest), then `sudo apt install ./rokast_*_amd64.deb`.
- Fedora 43+ (from v0.4.0): download `rokast-X.Y.Z-1.x86_64.rpm` from the latest release, then
  `sudo dnf install ./rokast-*.x86_64.rpm`. Fedora's own `ffmpeg-free` has no libx264, so rokast encodes with
  libopenh264 unless you have a GPU encoder; RPM Fusion's `ffmpeg` gives a sharper picture (`rokast doctor` says
  which encoder it uses).

Then run `rokast doctor`. Update with your package manager (or a newer package).

**From source / release tarball:**

1. Dependencies:

   ```bash
   # Arch / Manjaro
   sudo pacman -S --needed git base-devel ffmpeg iw dhcpcd wpa_supplicant libnl openssl
   # Debian / Ubuntu
   sudo apt install git build-essential pkg-config ffmpeg iw dhcpcd wpasupplicant libnl-3-dev libnl-genl-3-dev libssl-dev
   # (older releases: dhcpcd5; newer: dhcpcd-base)
   # Fedora
   sudo dnf install git gcc make pkgconf ffmpeg iw dhcpcd wpa_supplicant libnl3-devel openssl-devel
   # Wayland sessions additionally need GStreamer with PipeWire:
   #   Arch/Manjaro:  sudo pacman -S --needed gstreamer gst-plugins-base gst-plugin-pipewire
   #   Debian/Ubuntu: sudo apt install gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-pipewire
   #   Fedora:        sudo dnf install gstreamer1 gstreamer1-plugins-base pipewire-gstreamer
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
   it; see [Updating](#updating)), or run `scripts/install` from the newer release yourself. Your settings are kept,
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

## Desktop app

A small GTK 4 window (written in Rust) for people who'd rather click: pick the TV, quality,
bitrate and where the sound goes, then press **Start mirroring**. It shows live progress (finding the TV,
connecting, waiting for the TV, mirroring), lets you set the **Name on TV**, has a Details pane with the full log, and cleans the
connection up when you press Stop or quit. It drives the same `rokast` command
underneath, so it behaves exactly like the CLI.

It also puts an icon in the **system tray**: grey when idle, amber while connecting, green while
mirroring, red on an error. Left-click shows or hides the window; right-click has Start/Stop mirroring,
Show/Hide window and Quit. Closing the window just hides it to the tray (mirroring keeps going), and
**Quit** stops mirroring and exits. `rokast ui --tray` starts straight into the tray, handy for autostart.
The tray works on desktops with StatusNotifierItem support (KDE, XFCE, Cinnamon, MATE, LXQt, Budgie,
waybar/sway/Hyprland bars). GNOME needs the *AppIndicator and KStatusNotifierItem Support* extension.
Without a tray, closing the window stops mirroring and quits.

Turn on **Start with my computer, in the tray** to have it start as a tray icon (no window) when you log in;
that writes `~/.config/autostart/io.github.papacasper.rokast.desktop`, and turning it off removes it. With two or
more monitors on X11, a **Monitor** dropdown picks which one to mirror (on Wayland the screen-sharing dialog asks).

```bash
# needs Rust (cargo) 1.92 or newer and GTK 4 development files:
#   Arch/Manjaro: sudo pacman -S --needed rust gtk4    Fedora: sudo dnf install cargo gtk4-devel
#   Debian 13, Ubuntu 24.04 (their `cargo` package is too old): sudo apt install rustup libgtk-4-dev && rustup default stable
scripts/install        # (step 2) builds it, or uses the release tarball's prebuilt binary, and adds "rokast" to the app menu
rokast ui              # or launch from the menu; `rokast ui --tray` to start in the tray
```

It asks for your password once per mirror (a system dialog, or `zenity` / `kdialog` where polkit is not available). Members of the `rokast` group are not asked.
Your last choices, the window size and whether Details is open are remembered in `~/.config/rokast/ui.json`.

## Usage

```bash
scripts/rokast list                  # Rokus on your LAN (name, IP, model); --json for scripts
scripts/rokast start "Living Room"   # or just `scripts/rokast start` with TARGET set in config
scripts/rokast start --mac 4c:50:dd:21:8b:c4   # a TV that is not on your network, by its Wi-Fi MAC (see TV_MAC)
# Ctrl+C to stop
scripts/rokast selftest              # capture + encode 5 s to a file and check it (no TV needed); --seconds N, --out FILE
scripts/rokast doctor --report       # all checks + system info + selftest, for a hardware report
scripts/rokast monitors              # X11 monitors, for MONITOR= (--json for scripts)
scripts/rokast update                # install the latest release (see Updating); --check, --rollback
```

On first use the TV may ask whether to allow the device. It shows this computer's name (the pretty
hostname, else the hostname; set `NAME` or use the desktop app's **Name on TV** field to change it).
Choose **Always allow** so it does not ask again. `rokast name` prints the name that will be used.

On **Wayland** the desktop's screen-sharing dialog asks which screen to mirror on the first run.
The choice is remembered (portal restore token in `~/.config/rokast/portal-token`), so later runs
don't ask again on desktops that support it.

The laptop must be on the same LAN as the TV **once per run** so the tool can verify which TV is
yours (see Safety). The mirror itself runs over Wi-Fi Direct. If the TV is not on your network (another network, or
none), set `TV_MAC` instead: the TV's **Wireless MAC address** from Settings > Network > About. In the app, type
it in the **TV's Wi-Fi MAC** box (it turns red until it looks like `4c:50:dd:21:8b:c4`, and the TV then shows in the
list). After a TV has mirrored once, rokast remembers it (`~/.config/rokast/known-tvs.json`), so later runs find it by
name even when it is not on your network, with no MAC to type; `rokast list` shows it as "not on LAN".
If a start fails, `rokast doctor --report` collects what is needed for a bug report or a
[hardware report](https://github.com/papacasper/rokast/issues/new/choose).

### Configuration (`~/.config/rokast/rokast.conf`)

`rokast config` prints the file in use; `ROKAST_CONFIG=/path/to/file` uses another one.
Environment variables with the same names override the file.

| Key | Default | Meaning |
|---|---|---|
| `TARGET` | | TV name exactly as `rokast list` prints it |
| `TV_MAC` | | The TV's Wi-Fi MAC address (Settings > Network > About, "Wireless MAC address"), for a TV that is not on your network; `rokast start --mac MAC` sets it for one run. With it set, rokast finds the TV over Wi-Fi Direct by that address and does not need the TV on your network. Added in 0.9.0-beta.1 |
| `NAME` | this computer's name | Name the TV shows for this computer (max 32 bytes) |
| `RES` | `1080p30,720p60,720p30` | Preference order; the best mode the TV supports is used |
| `BITRATE` | `8M` | Video bitrate, from `100k` to `100M` |
| `ENCODER` | `auto` | `auto`, `h264_nvenc`, `h264_vaapi`, `libx264` or `libopenh264` (Fedora's `ffmpeg-free`) |
| `VAAPI_DEVICE` | `auto` | GPU for `h264_vaapi`: `auto` tries each `/dev/dri/renderD*` and uses the first that encodes (`rokast doctor` names it); or one node, e.g. `/dev/dri/renderD129` |
| `AUDIO` | `tv` | Where the sound goes (see [Sound](#sound)): `tv` (only the TV; `1` means the same), `both` (TV and this computer), `off`, `app:<name>` (one app only), `device:<output>` (what plays on that output) |
| `CAPTURE` | `auto` | `auto` (Wayland session → `wayland`, else `x11`), `x11` or `wayland` |
| `MONITOR` | primary monitor | Monitor to mirror, as `rokast monitors` names it (X11 only; on Wayland the screen-sharing dialog asks) |
| `FIT` | `bars` | How the picture fits the TV (see [Picture size](#picture-size)): `bars` (scaled in, black bars when the shapes differ) or `match` (this computer's screen takes the TV's size while mirroring; X11 only) |
| `FPS` | `tv` | Frames a second (see [Smooth motion](#smooth-motion)): `tv` (what the TV asks for, 30 at HD on Roku TVs) or `60` |
| `AUDIO_DELAY` | `0` | Shift the TV's sound by this many milliseconds (see [Sound](#sound)): negative plays it earlier, e.g. `-200` when the picture comes before the sound |
| `SCREEN` | `mirror` | `mirror` (the TV shows this screen) or `extend` (the TV is a second screen; see [Second screen](#second-screen); X11, GNOME and KDE (untested)) |
| `EXTEND_SIDE` | `right` | Where the second screen sits: `right`, `left`, `above` or `below` |
| `DISPLAY` | `:0` | X display to capture (X11 only) |
| `CHECK_UPDATES` | `1` | Once a day, ask GitHub for the latest release and show a notice if it is newer (`rokast version --check`); `0` turns it off. Only `rokast update` (or the app's **Update** button) downloads anything |
| `UPDATE_CHANNEL` | `stable` | Which releases `rokast update` and the update notice look at: `stable`, `beta` (also beta and rc pre-releases) or `alpha` (everything). `rokast update --channel NAME` sets it |
| `AUTO_UPDATE` | `0` | `1`: the desktop app installs a new release by itself when it starts (`rokast update --auto`), only for installs made by `scripts/install` and never while mirroring |

Every key can also be set as an environment variable, e.g. `BITRATE=12M scripts/rokast start`.

### Sound

By default the sound plays **only on the TV** while you mirror: once the TV starts playing, rokast adds a silent
output called *rokast (TV)*, makes it the default and moves the playing apps onto it, so the laptop speakers go
quiet and the TV gets no echo. When mirroring stops, everything goes back where it was. If rokast crashes, the next
`rokast start` puts it back, or run `rokast doctor --fix`.

`rokast audio` lists your outputs and the apps playing sound right now. With those names:

- `AUDIO=both`: the TV and this computer both play (how 0.5 and earlier worked: you hear it twice, slightly out of step)
- `AUDIO=app:Firefox`: only that app goes to the TV, the rest stays on the speakers (new tabs too)
- `AUDIO=device:<output>`: send whatever plays on that output, without moving anything
- `AUDIO=off`: video only

The app's **Sound** menu offers the same choices.

If the TV shows the picture before you hear the sound (or the other way round), set `AUDIO_DELAY` in milliseconds,
as in mpv: `AUDIO_DELAY=-200` plays the sound 200 ms earlier, a positive number plays it later. TVs differ, so try
steps of 50 to 100 and restart mirroring each time (`AUDIO_DELAY=-200 rokast start` tries one without editing the file).
The app's **Sound timing** slider does the same from −500 to 500 ms (slide left when the picture comes first); until
you move it, the app uses the file's value.

**Least delay with sound on:** `AUDIO_DELAY=150` (in the app: Sound timing +150 ms). The sound reaches rokast about
110 ms after the picture, and the picture waits for it; playing the sound 150 ms later ends the wait (measured:
101 ms to 19 ms per frame), at the cost of the sound being a little behind. With `AUDIO=0` nothing waits.

### Picture size

A laptop screen is often taller than a TV (16:10, e.g. 1920x1200, against the TV's 16:9 1920x1080). By default
(`FIT=bars`) rokast scales the picture in, so the TV shows thin black bars at the sides. With `FIT=match` (the app's
**Fill the TV** switch) the laptop screen switches to the TV's size once the TV starts playing, so the picture fills
the TV exactly, with nothing cut off or stretched; the laptop itself shows the TV's shape while you mirror. When
mirroring stops it switches back; after a crash the next `rokast start` or `rokast doctor --fix` does. X11 only (on
Wayland the bars stay), and only when the screen offers a mode of that size (`xrandr` lists them); otherwise rokast
says so and keeps the bars.

### Where the delay is

The time from a mouse move to the TV is the sum of capture, encode, the Wi-Fi send, and the TV's own buffer.
`ROKAST_TIMING=1` logs the first three to stderr once a second while `rokast start` or `rokast selftest` is running
(the desktop app shows the same lines in its log when it is started from a shell that has the variable set):

```bash
ROKAST_TIMING=1 rokast start
ROKAST_TIMING=1 rokast selftest --seconds 10
```

```
timing: summary capture_ms=12 qcap_ms=4 qout_ms=1 pipe_bytes=0 encode_ms=6 mux_ms=8 ffmpeg_ms=9 slowest=encode:6 send_gap_ms=33 video_frames=30
timing: frame pts_time=1.234 t_capture_in_ms=1000 t_encode_out_ms=1006 t_send_ms=1008
```

- `capture_ms`: how long the latest frame sat in the PipeWire → GStreamer chain (Wayland). `na` on X11.
- `qcap_ms` / `qout_ms`: how long it waited in the capture queue and in the queue in front of ffmpeg.
- `pipe_bytes`: bytes sitting in the pipe between GStreamer and ffmpeg. One 1280x720 frame is 1,382,400 bytes and one
  1920x1080 frame is 3,110,400. A number that keeps growing means encode is behind capture.
- `encode_ms`: frame read by ffmpeg → packet out of the encoder.
- `mux_ms`: frame read → packet handed to UDP (encode plus the MPEG-TS mux).
- `ffmpeg_ms` / `slowest`: ffmpeg's own frame-read → send figure and its slowest stage (ffmpeg 7.1 and newer print
  it; on those, `encode_ms` / `mux_ms` stay `na` because each stage numbers frames differently). `slowest=encode:65`
  at 30 fps means the encoder is holding frames.
- `send_gap_ms`: time between video packets (about 33 at 30 fps, 17 at 60, when the sender is keeping up).
- The `frame` line is one sample from that second. The `t_*` numbers are milliseconds since the pipeline started, so
  `t_send_ms - t_capture_in_ms` is the same delay as `mux_ms`.

Paste a few seconds of these lines into a hardware report. If capture, the pipe and encode stay around a frame or
two and the TV still lags, the rest is the network or the TV's player. The Wi-Fi Display parameters the TV offers
have no buffer-size field, so rokast cannot shrink that part.

`rokast doctor` also warns when this computer's Wi-Fi channel and the TV's Wi-Fi Direct group are different. One
card hops between them while streaming (the kernel logs missed beacons) and that adds delay on its own. Put the
computer on the TV's channel. The check uses the peer cache, so it speaks up after a start has seen the TV.

### Smooth motion

Roku TVs ask for HD at 30 frames a second at most, so fast movement (scrolling, dragging, games) looks a little
jerky. With `FPS=60` (the app's **Smooth motion** switch) rokast sends 60 frames a second anyway, labelled with the
H.264 level that needs (4.2 at 1080p); the TVs tested play it. It works when mirroring, with **Fill the TV** and with
**TV as a second screen**. On X11 the laptop screen also runs at 60 Hz while mirroring (switched back when you stop)
so frames come at even intervals; a fast panel's 165 Hz doesn't divide into 60. It uses a bit more Wi-Fi and
encoder time; if the picture stutters or freezes on your TV, set `FPS=tv`.

### Second screen

With `SCREEN=extend` (the app's **TV as a second screen** switch) the TV becomes an extra screen beside the laptop
instead of a copy of it: drag a window (or a video) to the right edge and it shows on the TV only, while the laptop
keeps its own desktop. `EXTEND_SIDE` puts it `left`, `above` or `below` instead. When mirroring stops the screen goes
away and windows on it come back to the laptop; after a crash the next `rokast start` or `rokast doctor --fix` removes it.

How: on X11 rokast makes a free video port of the laptop's Intel or AMD graphics look connected, with a screen
description of the TV's size (a kernel debug setting, written as root through the same privileged helper used for Wi-Fi), so
the desktop treats it like a real monitor. `rokast doctor` (with `SCREEN=extend`) says whether this works here:
**full**, or **basic** when there is no free port (NVIDIA-only laptops) or the kernel blocks debug settings. In
basic mode the TV area exists and is shown, but windows don't open or maximise there by themselves; drag them over.
If the desktop won't even make room for it, rokast mirrors instead and says why.

With Secure Boot on, X11 usually gets only basic: see [Secure Boot](#secure-boot).

> **Untested:** the Wayland second screen has not been tried on a real GNOME or KDE laptop with a TV yet. It passes
> the automated test on a headless GNOME session; KDE could not be tested there. Please report how it goes.

On Wayland, GNOME and KDE Plasma add the screen themselves: rokast asks the screen-sharing portal for a *virtual
monitor* of the TV's size (1920x1080, or 1280x720 if `RES` starts with 720p) and streams it. The desktop decides
where it goes (`EXTEND_SIDE` does not apply; move it in Display Settings) and removes it when you stop. The first
time, the desktop may ask whether to allow it. Other Wayland desktops (sway, Hyprland...) can't add a screen this
way; rokast says so and mirrors. `rokast doctor` (with `SCREEN=extend`) says which you have.

### Secure Boot

Short answer: **mirroring works with Secure Boot on.** Only the second screen on X11 is limited, and NVIDIA
hardware encoding needs a signed driver (your distro's job, not rokast's).

| | With Secure Boot on |
|---|---|
| Mirroring (picture and sound) | works. rokast loads no kernel module: the patched `wpa_supplicant` and the helper are ordinary programs |
| Second screen, Wayland (GNOME, KDE) | works the same: the desktop adds the screen ([not yet tried with a real TV](#second-screen)) |
| Second screen, X11 | **basic only** on distros that lock the kernel down with Secure Boot (Ubuntu, Mint, Zorin, Fedora and others): windows don't open or maximise on the TV, you drag them over. On some desktops not even that, and rokast mirrors |
| NVIDIA encoding (NVENC) | needs the NVIDIA driver loaded, which with Secure Boot means a signed module. Ubuntu's driver installer signs it (you set a password once and confirm it at the next boot, the blue "MOK" screen). If the driver isn't loaded, rokast uses the Intel/AMD GPU or software encoding; `rokast doctor` names the encoder |

Why X11 is limited: rokast's real second screen on X11 works by giving a free video port a screen description
through a kernel debug setting. A locked-down kernel refuses debug settings, so the port can't be made to look
connected. Nothing in rokast can get around that; other ways to make a virtual screen on X11 also need a kernel
module, which brings the same signing question.

Check yours:

```bash
mokutil --sb-state                     # SecureBoot enabled / disabled
cat /sys/kernel/security/lockdown      # the word in [brackets]: none = not locked down
rokast doctor                          # with SCREEN=extend: says "full" or "basic", and why
```

What to do, if you want a real second screen and Secure Boot is on:

1. **Use Wayland:** at the login screen pick "GNOME" or "Plasma (Wayland)" instead of an X11 session. Nothing to
   turn off.
2. **Or turn Secure Boot off** in the firmware setup (usually F2 or Del at power-on). Before you do: if the disk is
   encrypted with the TPM (BitLocker on a dual-boot Windows, or LUKS unlocked by the TPM), have the recovery key,
   because it will be asked for. And a signed NVIDIA driver keeps working with Secure Boot off.

Don't turn Secure Boot off for mirroring alone: it isn't needed.

### Updating

How you update depends on how you installed:

| Installed with | Update with |
|---|---|
| a release tarball or git clone + `scripts/install` | `rokast update` (or **Update** in the app). It downloads the latest release, refuses it unless its signature checks out against the key your install already has (`config/release-signers`), installs it next to the old version and switches over; `rokast update --rollback` goes back. It won't update while you are mirroring |
| the .deb or .rpm | `rokast update` downloads and checks the new package, then installs it through your package manager (it asks for your password) |
| the AUR | your AUR helper, e.g. `yay -Syu rokast` |
| running from a git clone without installing | `git pull` |

**Pre-releases:** `rokast update --channel beta` (or `alpha`) updates from pre-releases too and remembers the choice.
Alpha builds have not been run on real hardware. `rokast update --channel stable` goes back to stable releases, but
never installs an older version: you get the next stable release newer than what you have. The signature check is the
same on every channel.

`rokast update --check` only says whether there is something newer. Updating from v0.3.0 or older: install the new
release by hand once (step 2 above); those versions don't have `rokast update` yet. Checking signatures needs
`ssh-keygen` (package `openssh`, or `openssh-client` on Debian/Ubuntu; the .deb and .rpm pull it in).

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

## Troubleshooting

| Symptom | Fix |
|---|---|
| `no wpa_supplicant control socket`, or `offers no Wi-Fi Direct` | check that Wi-Fi is on and managed by NetworkManager (`nmcli device status`), and that `iw list` shows `P2P-client` |
| `patched wpa_supplicant missing` | run `scripts/install` (or `scripts/build-supplicant`) |
| `selftest` FAIL with `h264_vaapi` / `VAAPI` errors | install your GPU's VA-API driver (see Limitations), or set `ENCODER=libx264` |
| `doctor`: `h264_vaapi CBR encode failed` | the free Intel driver has no CBR. Install `intel-media-va-driver-non-free` (Debian/Ubuntu; the upstream project is intel-media-driver). Until then rokast uses CQP, or libx264 if that also fails |
| Picture lags (mouse feels late) | `ROKAST_TIMING=1 rokast start` prints where the time goes (see [Where the delay is](#where-the-delay-is)). `rokast doctor` warns when this computer and the TV's Wi-Fi Direct group are on different channels |
| `doctor`: supplicant built from an older patch | an upgrade changed the patch; run `scripts/build-supplicant` |
| `could not join the TV's Wi-Fi Direct group` | TV screen mirroring mode must be Prompt/Always allow; stand closer; retry |
| `found over Wi-Fi Direct but it named no group to join` | some Roku TVs (seen on JVC SI50UR and SI70URF) don't keep their Wi-Fi Direct group up from the home screen. Open a screen-mirroring app on the TV first (for example "Screen Mirroring for Roku"), then start rokast |
| `the TV joined but never opened RTSP` | the TV's prompt was declined or timed out, or the device is in the TV's blocked list (Settings > System > Screen mirroring > Screen mirroring devices) |
| `no screen-sharing portal` | install `xdg-desktop-portal` and your desktop's backend; `rokast doctor` checks it (Cinnamon needs none: rokast uses its compositor directly) |
| `screen sharing was cancelled` | the screen picker was closed; start again and pick a screen |
| Black picture on Wayland | force the portal path with `CAPTURE=wayland` (x11grab under XWayland sees only X11 windows) |
| Wrong screen on Wayland | delete `~/.config/rokast/portal-token` to get the picker again |
| Debug the link | `sudo cat /run/rokast/supplicant.log` while running |

## How it works (short)

1. NetworkManager's `wpa_supplicant` discovers the TV over Wi-Fi Direct and sends a push-button
   *provision discovery*, which opens a WPS window on the TV's always-on P2P group.
2. A second, patched `wpa_supplicant` on a dedicated P2P-client interface joins that group via
   WPS, sending the same P2P and Wi-Fi Display information elements an Android phone sends.
3. DHCP from the TV; the TV then opens RTSP to us on port 7236 (the Miracast M1–M7 handshake).
4. `ffmpeg` captures the screen (X11: `x11grab`; Wayland: portal + PipeWire via GStreamer) and
   audio, encodes H.264/AAC and sends RTP/MPEG-TS to the TV.

The full write-up, including what did *not* work and why, is in
[docs/how-it-works.md](docs/how-it-works.md).

## Development

How to report problems and send changes (pull requests go to the `alpha` branch): [CONTRIBUTING.md](CONTRIBUTING.md).

```bash
bash tests/check.sh                         # before pushing: fmt, clippy, tests, parity, app tests, shellcheck (CI runs the same on GitHub)
cargo test --workspace                     # RTSP handshake vs a fake Roku sink, IE bytes, command builders, allowlist, paths, selftest, update
tests/parity/run.sh; tests/parity/cli.sh  # same answers and output as before the Rust port (frozen in tests/parity)
(cd ui && cargo test)                      # the desktop app
bash tests/test_install.sh                 # installer: upgrade, rollback, uninstall in a throwaway HOME
bash tests/test_monitor_capture.sh         # MONITOR= captures the right monitor (Xvfb + ffmpeg + ImageMagick; not in CI)
bash tests/test_fit_live.sh                # FIT=match on the real screen: switch, restore on stop and after a crash (not in CI)
bash tests/test_extend_live.sh             # SCREEN=extend on the real screen: second screen added, GDK + grab, removed on stop and after a crash (sudo; not in CI)
bash tests/test_pkg_deb.sh <deb>; bash tests/test_pkg_rpm.sh <rpm>   # packages in clean containers (docker; CI runs both)
bash tests/live_join_soak.sh 10 15         # 10 cold-start joins with the real TV idle 15 min between (not in CI)
```

Releases (alphas from the `alpha` branch, betas and rcs from `beta`, stable from `main`; `scripts/promote` moves
changes up): add a `## X.Y.Z` section to `CHANGELOG.md`, then `scripts/release X.Y.Z` and `scripts/release-local X.Y.Z`,
which builds, tests, signs and publishes the release on the maintainer's computer, not on GitHub (see `playbooks/release.md`).

Layout: `src/rokast-core/` (the library: p2p, link, wfd, rtsp, capture, wayland, audio, fit, extend, edid, paths, selftest, update),
`src/rokast/` (the `rokast` command), `ui/` (Rust GTK 4 desktop app),
`patches/` (wpa_supplicant patch + build config), `scripts/` (entry points), `playbooks/` (operational runbook).

`rokast start` prints machine-readable progress lines, `status: scanning|sharing|joining|waiting|streaming|stopped|error [detail]`,
which the desktop app follows; other front ends can use them too.

## License

MIT for this project's code (see [LICENSE](LICENSE)). `patches/hostap-2.11-roku.patch` modifies
[hostap](https://w1.fi/) and is distributed under hostap's BSD license; `scripts/build-supplicant`
downloads hostap from its upstream repository at build time.

Not affiliated with Roku, Inc. "Roku" is a trademark of Roku, Inc.; "Miracast" and "Wi-Fi Direct"
are trademarks of the Wi-Fi Alliance.
