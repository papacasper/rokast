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
> With Secure Boot on, this usually fails too: see [Secure Boot](#secure-boot).

> **Untested:** the Wayland second screen has not been tried on a real GNOME or KDE laptop with a TV yet. It passes
> the automated test on a headless GNOME session; KDE could not be tested there. Please report how it goes.

On Wayland, GNOME and KDE Plasma add the screen themselves: rokast asks the screen-sharing portal for a *virtual
monitor* of the TV's size (1920x1080, or 1280x720 if `RES` starts with 720p) and streams it. The desktop decides
where it goes (`EXTEND_SIDE` does not apply; move it in Display Settings) and removes it when you stop. The first
time, the desktop may ask whether to allow it. Other Wayland desktops (sway, Hyprland...) can't add a screen this
way; rokast says so and mirrors. `rokast doctor` (with `SCREEN=extend`) says which you have.

## Secure Boot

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
