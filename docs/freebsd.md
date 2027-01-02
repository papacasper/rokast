# rokast on FreeBSD

[Back to the README](../README.md)

Run on FreeBSD 15.2 (amd64) against a simulated TV, and on FreeBSD 14.5 with one real Roku TV: an X11 screen, with sound.
Both computers were virtual machines. On that TV some starts stay dark, there as on Linux: stop and start again. Reports are
welcome, most of all from a physical computer.

| | On FreeBSD |
|---|---|
| Wi-Fi Direct (`LINK=direct`, the default on Linux) | no: FreeBSD's Wi-Fi has no P2P mode |
| Mirroring an X11 screen over the home network | yes, once `LINK=lan` is set. Picture and sound are **not encrypted** on the way, and the TV has to take mirroring over the home network ([Over the home network](usage.md#over-the-home-network)) |
| The sound of this computer | yes, all programs together, once `virtual_oss` runs ([below](#sound)). One program alone (`AUDIO=app:`) no |
| Keeping the screen on | no: switch the screen saver off yourself (`xset s off -dpms`) |
| Wayland, the TV as a second screen, the desktop app | not tried |
| `rokast update` | no: the releases are for Linux. Build it from source |

## Build

    pkg install rust ffmpeg xrandr
    cargo build --release --locked -p rokast
    target/release/rokast doctor

The own sender (`SENDER=own`, `--features own-sender`) isn't built or tested on FreeBSD.

`bash tests/check.sh` runs there too (`pkg install bash git gtk4 pkgconf hs-ShellCheck gsed`), with GNU sed as `sed` in the
PATH, because the test of `scripts/promote` needs it. It leaves out the tests that put a stand-in in the place of `ip`, `iw`
or `pactl`, the ones that stop rokast at the password of Wi-Fi Direct, and one that looks in `/proc`.

Set `LINK=lan` in `rokast.conf` (`rokast config` prints its path). Without it, or with `LINK=direct`, `rokast start` and
`rokast list` end with an error before anything goes over the network, because the way over the home network is not
encrypted. `LINK=auto` counts as asking for it.

rokast changes no firewall. With pf on, let the TV in on TCP port 7236.

## Sound

`rokast audio` says whether the sound of this computer can go to the TV, and if not, the commands that change that.
`rokast doctor` says the same in short. Without sound the picture is mirrored all the same.

FreeBSD's `virtual_oss` makes `/dev/dsp`, which programs play to, and the loopback `/dev/dsp.loop`, which rokast records.
On 15.2, as root:

    sysrc virtual_oss_enable=YES
    service virtual_oss start
    pw groupmod audio -m USER       # only this group may read the loopback; log in again

- Programs that played before have to be started again. One that opens `/dev/dsp0` itself is not heard.
- The speakers play too. For sound on the TV only, or on a computer without a sound card, let `virtual_oss` play to
  nowhere:
  `sysrc virtual_oss_dsp="-S -C 2 -c 2 -r 48000 -b 24 -s 8ms -i 8 -f /dev/null -d dsp -l dsp.loop -t vdsp.ctl"`.
- Before 15.2 the start script makes no loopback by itself: use the same line, with your sound card (`/dev/dsp0`) in
  place of `/dev/null`. On 14 `virtual_oss` is a package (`pkg install virtual_oss`).
- `AUDIO=tv` and `AUDIO=both` are the same here. `AUDIO=device:/dev/...` records another device.
- If `virtual_oss` loses its sound card while you mirror, the picture may stand still: stop and start again.

## What differs in the code

- `rokast-core/src/freebsd.rs`: the interfaces (`getifaddrs`), the way to the TV (the address of a connected UDP socket)
  and the host name, where Linux has `ip` and `/proc`.
- `rokast-core/src/oss.rs`: the sound device, and what it lacks.
- `lib.rs` `WIFI_DIRECT` is false, and `over_lan.rs` `parse_link` takes only `lan` and `auto`.
- `privops.rs` `die_with_parent` and `proc.rs` `end_with_us`: `procctl(PROC_PDEATHSIG_CTL)` in place of `prctl`.
- `rtcp.rs`: `ROKAST_RTCP_LOG=1` can't read what the TV sends back, because FreeBSD has no `pidfd_getfd`. rokast says so once.
- `capture.rs`: the pipes keep their size (no `F_SETPIPE_SZ`). The screen is taken by the same `x11grab` command.
