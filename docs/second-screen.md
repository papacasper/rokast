# Second screen and Secure Boot

[Back to the README](../README.md)

## Second screen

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

> **Two other ways are turned off** until they are proven on more hardware, because they add a video output, and on a
> laptop with Intel graphics and Cinnamon that turned every screen black until the desktop was restarted. Save your work
> before trying one.
>
> - `ROKAST_FORCE_PORT=1 rokast start` (**full**): a free video port of the laptop's Intel or AMD graphics is made to
>   look connected, with a screen description of the TV's size (a kernel debug setting). Windows open and maximise there.
> - `ROKAST_VKMS=1 rokast start` (**virtual**): the kernel's `vkms` driver adds a screen with no hardware behind it.
>   This one caused the black screens in 0.10.1-alpha.6 to alpha.9.

**Why this is hard on X11.** X11 has no standard way to add a screen that exists only in software, so it has to come
from the kernel: a real video port told that a monitor is plugged in. For **full**, a free DisplayPort (including one over
USB-C) normally expects a real monitor to answer before it turns on, so faking one can fail. A free HDMI port is tried
first.

> **Untested:** the Wayland second screen has not been tried on a real GNOME or KDE laptop with a TV yet. It passes
> the automated test on a headless GNOME session; KDE could not be tested there. Please report how it goes.

On Wayland, GNOME and KDE Plasma add the screen themselves: rokast asks the screen-sharing portal for a *virtual
monitor* of the TV's size (1920x1080, or 1280x720 if `RES` starts with 720p) and streams it. The desktop decides
where it goes (`EXTEND_SIDE` does not apply; move it in Display Settings) and removes it when you stop. The first
time, the desktop may ask whether to allow it. Other Wayland desktops (sway, Hyprland...) can't add a screen this
way; rokast says so and mirrors. `rokast doctor` (with `SCREEN=extend`) says which you have.

## Secure Boot

Short answer: **mirroring works with Secure Boot on.** The second screen on X11 is the same
with it on or off (it only matters to **full**), and
NVIDIA hardware encoding needs a signed driver (your distro's job, not rokast's).

| | With Secure Boot on |
|---|---|
| Mirroring (picture and sound) | works. rokast builds no kernel module: the patched `wpa_supplicant` and the helper are ordinary programs |
| Second screen, Wayland (GNOME, KDE) | works the same: the desktop adds the screen ([not yet tried with a real TV](#second-screen)) |
| Second screen, X11 | **basic**, as without it. **full** (`ROKAST_FORCE_PORT=1`) is blocked |
| NVIDIA encoding (NVENC) | needs the NVIDIA driver loaded, which with Secure Boot means a signed module. Ubuntu's driver installer signs it (you set a password once and confirm it at the next boot, the blue "MOK" screen). If the driver isn't loaded, rokast uses the Intel/AMD GPU or software encoding; `rokast doctor` names the encoder |

Why **full** is blocked: it gives a free video port a screen description through a kernel debug setting, and a
locked-down kernel (many distros lock it down when Secure Boot is on) refuses debug settings.

Check yours:

```bash
mokutil --sb-state                     # SecureBoot enabled / disabled
cat /sys/kernel/security/lockdown      # the word in [brackets]: none = not locked down
rokast doctor                          # with SCREEN=extend: says what you get, and why
```

What to do for a real second screen, where windows open and maximise:

1. **Use Wayland:** at the login screen pick "GNOME" or "Plasma (Wayland)" instead of an X11 session. Nothing to
   turn off.
2. **Or use `ROKAST_FORCE_PORT=1`** (see the warning above). With Secure Boot on it also needs Secure Boot turned off
   in the firmware setup (usually F2 or Del at power-on). Before you do: if the disk is
   encrypted with the TPM (BitLocker on a dual-boot Windows, or LUKS unlocked by the TPM), have the recovery key,
   because it will be asked for. And a signed NVIDIA driver keeps working with Secure Boot off.

Don't turn Secure Boot off for mirroring alone: it isn't needed.
