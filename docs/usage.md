# Usage

[Back to the README](../README.md) · [All commands](commands.md)

From a source folder without installing, use `scripts/rokast` in place of `rokast`.

```bash
rokast list                  # Rokus on your LAN (name, IP, model); --json for scripts
rokast start "Living Room"   # or just `rokast start` with TARGET set in config
rokast start --mac 4c:50:dd:21:8b:c4   # a TV that is not on your network, by its Wi-Fi MAC (see TV_MAC)
# Ctrl+C to stop
rokast selftest              # capture + encode 5 s to a file and check it (no TV needed); --seconds N, --out FILE
rokast doctor --report       # all checks + system info + selftest, for a hardware report
rokast monitors              # X11 monitors, for MONITOR= (--json for scripts)
rokast update                # install the latest release (see Updating); --check, --rollback
```

On first use the TV may ask whether to allow the device. It shows this computer's name (the pretty
hostname, else the hostname; set `NAME` or use the desktop app's **Name on TV** field to change it).
Choose **Always allow** so it does not ask again. `rokast name` prints the name that will be used.

On **Wayland** the desktop's screen-sharing dialog asks which screen to mirror on the first run.
The choice is remembered (portal restore token in `~/.config/rokast/portal-token`), so later runs
don't ask again on desktops that support it.

The laptop must be on the same LAN as the TV **once per run** so the tool can verify which TV is
yours (see [Safety](how-it-works.md#safety)). The mirror itself runs over Wi-Fi Direct, unless you choose
[the home network](#over-the-home-network). If the TV is not on your network (another network, or
none), set `TV_MAC` instead: the TV's **Wireless MAC address** from Settings > Network > About. In the app, type
it in the **TV's Wi-Fi MAC** box (it turns red until it looks like `4c:50:dd:21:8b:c4`, and the TV then shows in the
list). After a TV has mirrored once, rokast remembers it (`~/.config/rokast/known-tvs.json`), so later runs find it by
name even when it is not on your network, with no MAC to type; `rokast list` shows it as "not on LAN".
In the app, the **Report** button next to Details makes the same report, with the log of the last mirror.

If a start fails, `rokast doctor --report` collects what is needed for a bug report or a
[hardware report](https://github.com/papacasper/rokast/issues/new/choose).

## Configuration (`~/.config/rokast/rokast.conf`)

`rokast config` prints the file in use; `ROKAST_CONFIG=/path/to/file` uses another one.
Environment variables with the same names override the file. The [desktop app](desktop-app.md) reads and writes the same
file.

| Key | Default | Meaning |
|---|---|---|
| `TARGET` | | TV name exactly as `rokast list` prints it |
| `TV_MAC` | | The TV's Wi-Fi MAC address (Settings > Network > About, "Wireless MAC address"), for a TV that is not on your network; `rokast start --mac MAC` sets it for one run. With it set, rokast finds the TV over Wi-Fi Direct by that address and does not need the TV on your network. Added in 0.9.0-beta.1 |
| `LINK` | `direct` | How the picture gets to the TV (see [Over the home network](#over-the-home-network)): `direct` (Wi-Fi Direct), `lan` (over your home network, **unencrypted**) or `auto` (over your home network, **unencrypted**, where the TV offers it, else Wi-Fi Direct) |
| `NAME` | this computer's name | Name the TV shows for this computer (max 32 bytes) |
| `RES` | `1080p30,720p60,720p30` | Preference order; the best mode the TV supports is used |
| `BITRATE` | `12M` | Video bitrate, from `100k` to `100M`. It does not adapt to the link: if the picture stutters or falls behind, set `8M` (the earlier default) or lower |
| `SENDER` | `ffmpeg` | Experimental: `own` uses rokast's own sender, which can send a keyframe when the TV asks, change the bitrate while it runs, send lost packets again and send LPCM sound. Needs a build with `--features own-sender`; otherwise `ffmpeg` is used ([plan](plan-own-sender.md)) |
| `ENCODER` | `auto` | `auto`, `h264_nvenc`, `h264_vaapi`, `libx264` or `libopenh264` (Fedora's `ffmpeg-free`) |
| `VAAPI_DEVICE` | `auto` | GPU for `h264_vaapi`: `auto` tries each `/dev/dri/renderD*` and uses the first that encodes (`rokast doctor` names it); or one node, e.g. `/dev/dri/renderD129` |
| `AUDIO` | `tv` | Where the sound goes (see [Sound](#sound)): `tv` (only the TV; `1` means the same), `both` (TV and this computer), `off`, `app:<name>` (one app only), `device:<output>` (what plays on that output) |
| `CAPTURE` | `auto` | `auto` (Wayland session → `wayland`, else `x11`), `x11` or `wayland` |
| `MONITOR` | primary monitor | Monitor to mirror, as `rokast monitors` names it (X11 only; on Wayland the screen-sharing dialog asks) |
| `FIT` | `bars` | How the picture fits the TV (see [Picture size](#picture-size)): `bars` (scaled in, black bars when the shapes differ) or `match` (this computer's screen takes the TV's size while mirroring; X11 only) |
| `FPS` | `tv` | Frames a second (see [Smooth motion](#smooth-motion)): `tv` (what the TV asks for, 30 at HD on Roku TVs) or `60` |
| `AUDIO_DELAY` | `0` | Shift the TV's sound by this many milliseconds (see [Sound](#sound)): negative plays it earlier, e.g. `-200` when the picture comes before the sound |
| `SKIP_FIRST_SOUND` | `0` | `1`: leave out the first 0.2 seconds of the TV's sound, for a TV that sometimes stays black at the start (see [Sound](#sound)). Does nothing with `SENDER=own` |
| `SCREEN` | `mirror` | `mirror` (the TV shows this screen) or `extend` (the TV is a second screen; see [Second screen](second-screen.md#second-screen); X11, GNOME and KDE (untested)) |
| `EXTEND_SIDE` | `right` | Where the second screen sits: `right`, `left`, `above` or `below` |
| `DISPLAY` | `:0` | X display to capture (X11 only) |
| `CHECK_UPDATES` | `1` | Once a day, ask GitHub for the latest release and show a notice if it is newer (`rokast version --check`); `0` turns it off. Only `rokast update` (or the app's **Update** button) downloads anything |
| `UPDATE_CHANNEL` | `stable` | Which releases `rokast update` and the update notice look at: `stable`, `beta` (also beta and rc pre-releases) or `alpha` (everything). `rokast update --channel NAME` sets it |
| `AUTO_UPDATE` | `0` | `1`: the desktop app installs a new release by itself when it starts (`rokast update --auto`), only for installs made by `scripts/install` and never while mirroring |

Every key can also be set as an environment variable, e.g. `BITRATE=8M scripts/rokast start`.

## Over the home network

By default (`LINK=direct`) picture and sound go to the TV over Wi-Fi Direct. Some Roku TVs can also be asked over the
network they are on (Miracast over Infrastructure). rokast then needs no Wi-Fi Direct, no patched `wpa_supplicant` and
no admin password (`SCREEN=extend` on X11 may still ask for one), and the computer and the TV may each be on Wi-Fi or on
a cable.

> **Picture and sound cross your home network unencrypted**, with `LINK=lan` and with `LINK=auto` whenever it goes this
> way. Anybody who can listen in on that network can watch and hear them. Wi-Fi Direct encrypts its link. rokast prints
> which way it goes each time it connects.

| `LINK=` | |
|---|---|
| `direct` | Wi-Fi Direct only (the default; [FreeBSD](freebsd.md) has none, there set `lan`) |
| `lan` | the home network only; an error if the TV does not offer it |
| `auto` | the home network, **unencrypted**, where the TV offers it; else Wi-Fi Direct. In an open Wi-Fi (no password) always Wi-Fi Direct |

`LINK=lan rokast start "Living Room"` tries it once without editing the file. The desktop app has no switch for it, but
follows the line in `rokast.conf`.

**Firewall.** The TV connects to this computer on **TCP port 7236**, so a firewall here has to let the TV in. With the
TV's address from `rokast list` (`192.0.2.10` in these examples; give the TV a fixed address in your router):

```bash
sudo ufw allow proto tcp from 192.0.2.10 to any port 7236                             # ufw
sudo firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address=192.0.2.10 port port=7236 protocol=tcp accept' \
  && sudo firewall-cmd --reload                                                      # firewalld
sudo nft insert rule inet filter input ip saddr 192.0.2.10 tcp dport 7236 accept      # nftables (your table and chain; until the next restart)
```

rokast itself lets only the TV's address in, and closes the port once its session begins. Picture and sound go out
from this computer (UDP) and need no rule.

What to expect:

- The TV has to be found on a network this computer is in. `TV_MAC` and remembered TVs do not help with `LINK=lan`.
- `rokast doctor` leaves out the Wi-Fi Direct checks with `LINK=lan`. It cannot tell whether your TV offers this way:
  a start does, with an error if TCP port 7250 of the TV does not answer.
- With `LINK=auto` a TV that was asked and has not connected within 30 seconds is joined over Wi-Fi Direct.

## Sound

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

**If the TV sometimes stays black at the start** while rokast says `streaming`, try `SKIP_FIRST_SOUND=1`. It leaves out
the first sound of a session, to give the picture a chance to start first. You don't hear that part: 192 ms with 48 kHz AAC
sound and the default `AUDIO_DELAY`. The sound after it keeps its place, so this is no lasting delay. A start takes a
little longer. On one Roku TV fewer starts stayed black with it, and why is not known. It is off by default because that TV
also restarted itself during a few starts with builds that did this, and it isn't known whether that has to do with it. It
needs AAC sound (rokast picks it when the TV offers it) and ffmpeg 5.0 or newer (`rokast start` says when yours can't do
it), and it does nothing with `SENDER=own` or with an `AUDIO_DELAY` of 192 or more.

**Least delay with sound on:** `AUDIO_DELAY=150` (in the app: Sound timing +150 ms). The sound reaches rokast about
110 ms after the picture, and the picture waits for it; playing the sound 150 ms later ends the wait (measured:
101 ms to 19 ms per frame), at the cost of the sound being a little behind. With `AUDIO=0` nothing waits.

## Picture size

A laptop screen is often taller than a TV (16:10, e.g. 1920x1200, against the TV's 16:9 1920x1080). By default
(`FIT=bars`) rokast scales the picture in, so the TV shows thin black bars at the sides. With `FIT=match` (the app's
**Fill the TV** switch) the laptop screen switches to the TV's size once the TV starts playing, so the picture fills
the TV exactly, with nothing cut off or stretched; the laptop itself shows the TV's shape while you mirror. When
mirroring stops it switches back; after a crash the next `rokast start` or `rokast doctor --fix` does. X11 only (on
Wayland the bars stay), and only when the screen offers a mode of that size (`xrandr` lists them); otherwise rokast
says so and keeps the bars.

## Smooth motion

Roku TVs ask for HD at 30 frames a second at most, so fast movement (scrolling, dragging, games) looks a little
jerky. With `FPS=60` (the app's **Smooth motion** switch) rokast sends 60 frames a second anyway, labelled with the
H.264 level that needs (4.2 at 1080p); the TVs tested play it. It works when mirroring, with **Fill the TV** and with
**TV as a second screen**. On X11 the laptop screen also runs at 60 Hz while mirroring (switched back when you stop)
so frames come at even intervals; a fast panel's 165 Hz doesn't divide into 60. It uses a bit more Wi-Fi and
encoder time; if the picture stutters or freezes on your TV, set `FPS=tv`.

## Updating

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
