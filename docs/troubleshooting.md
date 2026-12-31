# Troubleshooting

[Back to the README](../README.md)

| Symptom | Fix |
|---|---|
| `no wpa_supplicant control socket`, or `offers no Wi-Fi Direct` | check that Wi-Fi is on and managed by NetworkManager (`nmcli device status`), and that `iw list` shows `P2P-client` |
| `no wpa_supplicant control socket` on Fedora | Fedora starts wpa_supplicant without one. Put `OTHER_ARGS="-s -O /run/wpa_supplicant"` in `/etc/sysconfig/wpa_supplicant`, then `sudo systemctl restart wpa_supplicant NetworkManager` |
| Fedora: the TV joins but never connects | `firewalld` blocks TCP port 7236. rokast and `rokast doctor` print a rule that opens it on the mirroring interface only |
| `patched wpa_supplicant missing` | run `scripts/install` (or `scripts/build-supplicant`) |
| `selftest` FAIL with `h264_vaapi` / `VAAPI` errors | install your GPU's VA-API driver (see [Limitations](compatibility.md)), or set `ENCODER=libx264` |
| `doctor`: `h264_vaapi CBR encode failed` | the free Intel driver has no CBR. Install `intel-media-va-driver-non-free` (Debian/Ubuntu; the upstream project is intel-media-driver). Until then rokast uses CQP, or libx264 if that also fails |
| Picture stutters, freezes or falls behind | The stream does not adapt to the link. Lower it from the default `12M`: `BITRATE=8M rokast start`, or less on weak or 2.4 GHz Wi-Fi (the app: the bitrate list). To keep it, set `BITRATE` in `rokast.conf` ([Usage](usage.md#configuration-configrokastrokastconf)) |
| Picture lags (mouse feels late) | `ROKAST_TIMING=1 rokast start` prints where the time goes (see [Where the delay is](#where-the-delay-is)). `rokast doctor` warns when this computer and the TV's Wi-Fi Direct group are on different channels |
| `doctor`: supplicant built from an older patch | an upgrade changed the patch; run `scripts/build-supplicant` |
| `could not join the TV's Wi-Fi Direct group` | TV screen mirroring mode must be Prompt/Always allow; stand closer; retry |
| `found over Wi-Fi Direct but it named no group to join` | some Roku TVs (seen on JVC SI50UR and SI70URF) don't keep their Wi-Fi Direct group up from the home screen. Open a screen-mirroring app on the TV first (for example "Screen Mirroring for Roku"), then start rokast |
| `the TV joined but never opened RTSP` | the TV's prompt was declined or timed out, a firewall on this computer keeps the TV out (rokast prints the rule if ufw or firewalld is on), or the device is in the TV's blocked list (Settings > System > Screen mirroring > Screen mirroring devices) |
| `the TV ... did not answer on port 7250` | the TV does not take mirroring over the home network, or is still starting. Use `LINK=direct` (see [Over the home network](usage.md#over-the-home-network)) |
| `the TV was told, but did not connect to TCP port 7236` | a firewall on this computer keeps the TV out ([rules](usage.md#over-the-home-network)), or the TV's prompt was declined |
| `LINK=lan`: the TV stays black, or on its loading screen | rokast may notice this after 12 seconds and ask the TV once more by itself. If it is still black: stop and start again, perhaps with `AUDIO=off`; `LINK=direct` if it keeps happening |
| `no screen-sharing portal` | install `xdg-desktop-portal` and your desktop's backend; `rokast doctor` checks it (Cinnamon needs none: rokast uses its compositor directly) |
| `screen sharing was cancelled` | the screen picker was closed; start again and pick a screen |
| Black picture on Wayland | force the portal path with `CAPTURE=wayland` (x11grab under XWayland sees only X11 windows) |
| Wrong screen on Wayland | delete `~/.config/rokast/portal-token` to get the picker again |
| Debug the link | `sudo cat /run/rokast/supplicant.log` while running |

## The app stops responding

Seen a few times with the second screen on; the cause is not known yet. To get out of it:

1. Press **Force Quit** in the "rokast is not responding" dialog, or run `pkill -KILL -x rokast-ui`.
2. The stream to the TV is a separate process and may keep going. Stop it cleanly, which also removes the second
   screen:

       pkill -TERM -f 'rokast start'

3. If something is left over (the extra screen, sound, Wi-Fi): `rokast doctor --fix`. A restart also undoes everything.

Please report it, with what you were doing and the output of `rokast doctor --report`.

## What the TV sends back

`ROKAST_RTCP_LOG=1 rokast start` logs what the TV sends to the stream's UDP ports: receiver reports (packets lost,
jitter), requests to send packets again (NACK) or for a keyframe, and `wfd_idr_request`. rokast acts on none of it;
it says whether a TV reports anything at all. After 20 seconds with nothing it says that too. It also asks the TV for
what it declares as `wfd_idr_request_capability` and `wfd_uibc_capability` (two more names in the question rokast
always asks) and logs the answer, or that there was none. If a TV stops connecting with the switch on, turn it off. A firewall here may drop what the TV sends from a port rokast has not sent to. Needs Linux 5.6 or
newer.

## What the TV supports

The Wi-Fi Display extensions (Microsoft's
[MS-WFDPE](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-wfdpe/)) let a TV say it has a latency
mode, a maximum bitrate, more resolutions and so on. rokast does not use them. This asks the TV which it has, so we
know which are worth adding:

```bash
ROKAST_WFD_PROBE=1 rokast start
```

Once the picture plays, rokast asks about each parameter in turn and logs the answers. It only logs them: the
format, the sound and the picture stay as they were. Wait for `wfd probe: done` (usually a few seconds; longer if
the TV is slow to answer), then stop as usual.

Send back every line that starts with `wfd probe:`, the `wfd: sink caps` line, and the TV's model and software
version. `intel_friendly_name` is the name you gave the TV; remove it first if you don't want to share it.

A TV that doesn't know a name should leave it out of its answer. If yours drops the session instead, the log names the
parameter it was being asked about: send that line, and run without the variable.

## Where the delay is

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
