# Second screen and Secure Boot

[Back to the README](../README.md)

## Second screen

![A Linux Mint desktop extended onto the TV: laptop screen on the left, TV on the right](../assets/screenshot-extend.jpg)

With `SCREEN=extend` (the app's **TV as a second screen** switch) the TV becomes an extra screen beside the laptop
instead of a copy of it: drag a window (or a video) to the right edge and it shows on the TV only, while the laptop
keeps its own desktop. `EXTEND_SIDE` puts it `left`, `above` or `below` instead. When mirroring stops the screen goes
away and windows on it come back to the laptop; after a crash the next `rokast start` or `rokast doctor --fix` removes it.

How: on X11 rokast tries these in order, and `rokast start` names the one it got:

1. **virtual:** Linux's own virtual display driver (`vkms`) adds a screen with no hardware behind it, loaded through
   the same privileged helper used for Wi-Fi. No video port is needed. The module stays loaded until you reboot; its
   screen is unplugged when mirroring stops.
2. **full:** if the kernel has no `vkms` or it doesn't work, a free video port of the laptop's Intel or AMD graphics is
   made to look connected, with a screen description of the TV's size (a kernel debug setting).
3. **basic:** the TV area exists and is shown, but windows don't open or maximise there by themselves; drag them over.

If the desktop won't even make room for basic, rokast mirrors instead and says why. `rokast doctor` (with
`SCREEN=extend`) says what to expect.

> **New:** the virtual screen has been tried on Linux Mint Cinnamon only, and not yet with AMD or NVIDIA as the main
> graphics. Please report how it goes.

**Why this is hard on X11.** X11 has no standard way to add a screen that exists only in software, so it has to come
from the kernel: `vkms`, or a real video port told that a monitor is plugged in. A free DisplayPort (including one over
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

Short answer: **mirroring works with Secure Boot on.** On X11 the second screen depends on the virtual screen there, and
NVIDIA hardware encoding needs a signed driver (your distro's job, not rokast's).

| | With Secure Boot on |
|---|---|
| Mirroring (picture and sound) | works. rokast builds no kernel module: the patched `wpa_supplicant` and the helper are ordinary programs |
| Second screen, Wayland (GNOME, KDE) | works the same: the desktop adds the screen ([not yet tried with a real TV](#second-screen)) |
| Second screen, X11 | **virtual** should work: `vkms` is signed by your distro, so a locked-down kernel loads it (tried with a locked-down kernel in a virtual machine only). **full** is blocked; without `vkms` you get **basic** |
| NVIDIA encoding (NVENC) | needs the NVIDIA driver loaded, which with Secure Boot means a signed module. Ubuntu's driver installer signs it (you set a password once and confirm it at the next boot, the blue "MOK" screen). If the driver isn't loaded, rokast uses the Intel/AMD GPU or software encoding; `rokast doctor` names the encoder |

Why **full** is blocked: it gives a free video port a screen description through a kernel debug setting, and a
locked-down kernel (many distros lock it down when Secure Boot is on) refuses debug settings.

Check yours:

```bash
mokutil --sb-state                     # SecureBoot enabled / disabled
cat /sys/kernel/security/lockdown      # the word in [brackets]: none = not locked down
rokast doctor                          # with SCREEN=extend: says "full" or "basic", and why
```

What to do, if rokast only gets **basic** and Secure Boot is on:

1. **Use Wayland:** at the login screen pick "GNOME" or "Plasma (Wayland)" instead of an X11 session. Nothing to
   turn off.
2. **Or turn Secure Boot off** in the firmware setup (usually F2 or Del at power-on). Before you do: if the disk is
   encrypted with the TPM (BitLocker on a dual-boot Windows, or LUKS unlocked by the TPM), have the recovery key,
   because it will be asked for. And a signed NVIDIA driver keeps working with Secure Boot off.

Don't turn Secure Boot off for mirroring alone: it isn't needed.
