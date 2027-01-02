---
name: Hardware report
about: Tell us whether rokast works (or not) on your TV, distro, desktop, GPU or Wi-Fi chip
title: "Hardware report: <distro> / <desktop> / <TV model>"
labels: hardware-report
---

**Result:** works / partly works / does not work

**TV model** (Settings > System > About):

**What you tried** (`rokast start`, the desktop app, `rokast selftest`, ENCODER=...):

**What happened** (picture on the TV? audio? lag? error message?):

If the picture lags, also paste a few seconds of `ROKAST_TIMING=1 rokast start` (stderr). The lines are
`timing: summary ...` and `timing: frame ...`. They have no names or addresses.

**Report** (paste the output of `rokast doctor --report`; it includes a 5-second capture self-test and no personal data
beyond your computer's name, distro and hardware model names. From 0.11 on it also has the logs of your last
mirrors: your settings, the TV's name and local network addresses, with hardware addresses and your home folder hidden.
Read it before you paste):

```
paste here
```

If mirroring failed after joining, also attach `sudo cat /run/rokast/supplicant.log` from while it was running
(it can contain your TV's Wi-Fi Direct name and MAC address).
