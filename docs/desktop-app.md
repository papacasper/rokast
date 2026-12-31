# Desktop app

[Back to the README](../README.md)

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

**Help & tools**, at the top of the window, has the rest of what the `rokast` command does, so you never need a
terminal: **Check my computer**, **Fix sound and screen**, **Test screen capture**, **Report a problem**, checking
for updates, updating, going back a version, choosing stable, beta or alpha releases, which side the second screen
goes on, how to reach the TV, and opening the settings file.

Turn on **Start with my computer, in the tray** to have it start as a tray icon (no window) when you log in;
that writes `~/.config/autostart/io.github.papacasper.rokast.desktop`, and turning it off removes it. With two or
more monitors on X11, a **Monitor** dropdown picks which one to mirror (on Wayland the screen-sharing dialog asks).

```bash
# needs Rust (cargo) 1.92 or newer and GTK 4 development files:
#   Arch/Manjaro: sudo pacman -S --needed rust gtk4    Fedora: sudo dnf install cargo gtk4-devel
#   Debian 13, Ubuntu 24.04 (their `cargo` package is too old): sudo apt install rustup libgtk-4-dev && rustup default stable
scripts/install        # ([install.md](install.md), step 2) builds it, or uses the release tarball's prebuilt binary, and adds "rokast" to the app menu
rokast ui              # or launch from the menu; `rokast ui --tray` to start in the tray
```

It asks for your password once per mirror (a system dialog, or `zenity` / `kdialog` where polkit is not available). Members of the `rokast` group are not asked.
The app and the `rokast` command share [`~/.config/rokast/rokast.conf`](usage.md#configuration-configrokastrokastconf):
what the file sets is what the app shows, and what you change in the app is written back to it on **Start**, keeping your
other lines and comments. The window size and whether Details is open are remembered in `~/.config/rokast/ui.json`.
