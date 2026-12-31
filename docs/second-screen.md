## Second screen

[Back to the README](../README.md)

![A Linux Mint desktop extended onto the TV: laptop screen on the left, TV on the right](../assets/screenshot-extend.jpg)

With `SCREEN=extend` (the app's **TV as a second screen** switch) the TV becomes an extra screen beside the laptop
instead of a copy of it: drag a window (or a video) to the right edge and it shows on the TV only, while the laptop
keeps its own desktop. `EXTEND_SIDE` puts it `left`, `above` or `below` instead. When mirroring stops the screen goes
away and windows on it come back to the laptop; after a crash the next `rokast start` or `rokast doctor --fix` removes it.

**Keep this screen?** On X11, rokast asks after adding the screen and removes it unless you answer within 15 seconds:
in the app press **Keep this screen**, in a terminal press Enter. So if a screen ever goes black, wait: it undoes itself
and mirroring stops. When rokast is started by a script, with nobody to ask, the screen stays.

How: on X11 the TV area is added to the screen you have (**basic**): it exists and is shown, but windows don't open or
maximise there by themselves; drag them over. If the desktop won't make room for it, rokast mirrors instead and says why.

> **Another way is turned off** until it is proven on more hardware, because it adds a video output, and on a laptop
> with Intel graphics that can turn every screen black until the desktop is restarted. Save your work before trying it.
>
> `ROKAST_FORCE_PORT=1 rokast start` (**full**) makes a free video port of the laptop's Intel or AMD graphics look
> connected, with a screen description of the TV's size (a kernel debug setting, written as root through the same
> privileged helper used for Wi-Fi), so the desktop treats it like a real monitor. A free DisplayPort normally expects
> a real monitor to answer, so this can fail; a free HDMI port is tried first.

> **Untested:** the Wayland second screen has not been tried on a real GNOME or KDE laptop with a TV yet. It passes
> the automated test on a headless GNOME session; KDE could not be tested there. Please report how it goes.

On Wayland, GNOME and KDE Plasma add the screen themselves: rokast asks the screen-sharing portal for a *virtual
monitor* of the TV's size (1920x1080, or 1280x720 if `RES` starts with 720p) and streams it. The desktop decides
where it goes (`EXTEND_SIDE` does not apply; move it in Display Settings) and removes it when you stop. The first
time, the desktop may ask whether to allow it. Other Wayland desktops (sway, Hyprland...) can't add a screen this
way; rokast says so and mirrors. `rokast doctor` (with `SCREEN=extend`) says which you have.
