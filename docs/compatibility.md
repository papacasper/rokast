# Status / compatibility

[Back to the README](../README.md)

`rokast selftest` runs the real capture + encode pipeline into a file for 5 seconds and checks it with ffprobe, without
a TV, so capture and encoding can be tested on any machine. A still Wayland screen may give only a few frames a second
there, which is not a fault. `rokast doctor --report` adds it to a full hardware report.

| Path | Result | Tested on |
|---|---|---|
| Full mirror to a Roku | works | Roku TV G512X; Manjaro, XFCE on X11, Intel AX211 Wi-Fi (iwlwifi) |
| Second screen (`SCREEN=extend`), X11 | basic area only by default: drag windows over ([why](second-screen.md#second-screen)) | same laptop; Linux Mint 27 live session, Cinnamon on X11 |
| X11 capture + NVENC | works (selftest + live) | same laptop, NVIDIA RTX 4060 Mobile |
| X11 capture + VAAPI (Intel) | works (selftest) | same laptop, Intel Raptor Lake UHD, intel-media-driver |
| X11 capture + libx264 | works (selftest) | same laptop |
| Wayland, wlroots portal | works (live) | sway 1.12 + xdg-desktop-portal-wlr (headless session, same laptop) |
| Desktop app without a tray host | works | same laptop, app on a D-Bus session with no StatusNotifierWatcher |
| Wayland, GNOME portal | works (CI) | GNOME Shell 49 headless + xdg-desktop-portal-gnome, Fedora 43 (`wayland` workflow: selftest through the real share dialog) |
| Wayland, KDE portal | needs a report | Plasma 6 share dialog opens and is answered in CI, but KWin screencasts only with OpenGL compositing, which needs a GPU the CI runners lack; please [report](https://github.com/papacasper/rokast/issues/new/choose) how it goes |
| FreeBSD, X11, over the home network | needs a report | picture and sound on FreeBSD 14.5 with one Roku TV and on 15.2 against a simulated one, both in a virtual machine ([FreeBSD](freebsd.md)) |
| VAAPI (AMD) | untested | |
| Full mirror on another Wi-Fi chip (Intel AX201) | works; some starts with sound stay black ([#79](https://github.com/papacasper/rokast/issues/79)) | TCL 75R635 (Roku OS 16.0.4); Arch Linux, Hyprland, ThinkPad T14s Gen 2i ([#80](https://github.com/papacasper/rokast/issues/80)) |
| Full mirror on another Wi-Fi chip (Qualcomm WCN785x) | works after two Fedora setup steps ([troubleshooting](troubleshooting.md)); the first join sometimes fails and is retried | ELEPHAS H211 Roku projector; Fedora 43, XFCE on X11 ([#74](https://github.com/papacasper/rokast/issues/74)) |
| Over the home network (`LINK=lan`) | works; same black starts as above | TCL 75R635; Arch Linux, X11 and Wayland ([#80](https://github.com/papacasper/rokast/issues/80)) |
| Second screen (`SCREEN=extend`), X11, AMD | works: a real second screen (Secure Boot off) | Fedora 43, XFCE, Radeon 740M ([#74](https://github.com/papacasper/rokast/issues/74)) |

It should work on any Roku device that accepts screen mirroring from Android phones, and on any
Linux machine whose Wi-Fi chip supports P2P-client mode (`iw list` shows `P2P-client` under
"Supported interface modes"; most Intel AX2xx/AX1xx/9xxx cards do). Reports for other hardware
are welcome: open a [hardware report](https://github.com/papacasper/rokast/issues/new?template=hardware-report.md)
with the output of `rokast doctor --report`.

Limitations:
- What follows about NetworkManager and the privileged helper is for Wi-Fi Direct, the default. `LINK=lan` needs neither,
  but only some TVs offer it, and it is unencrypted (see [Over the home network](usage.md#over-the-home-network)).
- Needs **NetworkManager** using wpa_supplicant, with a control socket (`sudo ls /run/wpa_supplicant` shows
  `p2p-dev-<wifi>` or `<wifi>`). Cards whose driver offers no `P2P-device`, such as the Realtek RTL8852BE on the stock
  `rtw89` driver, are driven through `<wifi>`; mirroring that way has worked on an RTL8852BE
  ([#27](https://github.com/papacasper/rokast/issues/27)).
- Uses a privileged helper for the network setup (interface creation, wpa_supplicant, dhcpcd). One admin password per run; members of the `rokast` group are not asked, and the password is never stored.
- VAAPI needs your GPU's VA-API driver: `intel-media-driver` (Intel Broadwell and newer; the old `libva-intel-driver`
  does not support recent chips) or Mesa's VA-API driver (AMD). `ENCODER=auto` only picks VAAPI if a few frames
  actually encode in the CBR mode the stream uses. The free Intel driver often cannot do CBR (only CQP); `rokast
  doctor` says so and suggests the non-free build (`intel-media-va-driver-non-free` on Debian/Ubuntu). Until that is
  installed, rokast uses CQP on the same GPU, or libx264 if VAAPI cannot encode at all.
- Non-Roku Miracast sinks (Samsung/LG TVs, dongles) may work but are untested.
