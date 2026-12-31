# Plan: rokast's own sender

Today rokast hands the whole stream to the `ffmpeg` command: capture, encode, MPEG-TS and RTP. Nothing can reach it
while it runs, so rokast cannot send a keyframe when the TV asks, change the bitrate, or send a lost packet again. It
also cannot make Wi-Fi Display's LPCM audio, which every TV must play: with ffmpeg, a TV that takes only LPCM gets no sound.

The new sender keeps all of that in rokast. The ffmpeg path stays the default until the new one has worked on real TVs.

## Choosing it

`SENDER=own` in `rokast.conf` (or the environment). Anything else, or unset, is ffmpeg. If the new sender cannot run
(not built in, a plugin missing, no encoder works), rokast says why and uses ffmpeg.

## Parts

| Part | Where | Needs |
|---|---|---|
| MPEG-TS muxer: H.264, AAC (ADTS), LPCM | `send/ts.rs` | nothing new |
| RTP packets, sent-packet history, resend on NACK, reading RTCP | `send/rtp.rs` | nothing new |
| Bitrate controller | `send/rate.rs` | nothing new |
| What to send, from what the TV declares | `wfd.rs`, `rtsp.rs` | nothing new |
| Capture and encode, in process | `send/gst.rs` | GStreamer, cargo feature `own-sender` |
| The running stream: keyframes, bitrate, reports | `send/stream.rs` | nothing new |
| `SENDER=own`, for `rokast start` and `selftest` | `send/own.rs` | |

Capture and encode use GStreamer because rokast already uses it on Wayland and it covers every encoder: `nvh264enc`
(NVIDIA), `vah264enc` / `vah264lpenc` (Intel, AMD), `x264enc` or `openh264enc` (software). In process (`appsrc`,
`appsink`) a keyframe can be forced and the bitrate set while it runs. X11 captures with `ximagesrc`, Wayland with
`pipewiresrc` as now.

## Dependencies

Nothing changes for a default build. With `--features own-sender`:

- Build: the crates `gstreamer` and `gstreamer-app`; the development files of GStreamer and gst-plugins-base
  (Arch: `gstreamer`, `gst-plugins-base-libs`; Debian: `libgstreamer1.0-dev`, `libgstreamer-plugins-base1.0-dev`).
- Run: the GStreamer libraries, plus the plugins for what is used (Arch names): `gst-plugins-base` (appsrc, convert),
  `gst-plugins-good` (ximagesrc, pulsesrc), `gst-plugin-pipewire` (Wayland), `gst-plugins-bad` (parsers, nvh264enc),
  `gst-plugin-va` (VAAPI), `gst-plugins-ugly` (x264enc), `gst-libav` or `gst-plugins-bad` (an AAC encoder; without
  one the new sender sends LPCM, or ffmpeg is used for a TV that takes only AAC).

The feature is off by default so that packages and release builds gain no dependency until the maintainer decides.

## Every TV, not one

Nothing is tuned to a model. Each choice comes from what the TV declares, with a fallback every Wi-Fi Display TV must
take:

| Choice | From | Fallback |
|---|---|---|
| H.264 profile | `wfd_video_formats` profile bits: Constrained High if offered | Constrained Baseline |
| Level | the level declared, no higher than the mode needs; `BITRATE` is held within it | 3.1 |
| Size and rate | CEA modes offered, `RES` / `FPS` first | 640x480 at 60 |
| Audio | `wfd_audio_codecs`: AAC if offered and there is an encoder | LPCM 48 kHz stereo |
| Bitrate | `BITRATE`; lowered on a slow Wi-Fi Direct link, loss or slow sends, and back | `BITRATE` |
| Resend, keyframe on request, reports | used when the TV sends them | a keyframe per second, fixed bitrate |

A TV that answers the choice with an error gets the fallback column once, before rokast gives up.

## Stages

Each stage is one commit with its tests; the clean-room note is re-read before each.

1. Muxer. Checked against ffprobe and by decoding what it wrote.
2. RTP sender, history, NACK, RTCP reading. Checked over loopback.
3. Bitrate controller. Checked with made-up reports and send times.
4. Choosing from TV capabilities, with the fallbacks. Checked with varied capability strings.
5. Capture and encode with GStreamer. Checked with a test picture on the encoders this machine has.
6. `SENDER=own` wired into `rokast start` and `selftest`, with the fallback to ffmpeg.

Numbers that are not confirmed (history length, step sizes, send-time limits) are constants at the top of their file.

## State

All six stages are in. What has run, and what has not:

- Tested: the muxer (decoded by ffmpeg), RTP, resend and RTCP over loopback, the rate controller, negotiation against
  varied capability strings, and capture to loopback with `nvh264enc`, `x264enc` and `openh264enc` (keyframes on
  request, live bitrate, level), with sound as LPCM and as AAC (`avenc_aac`):
  `cargo test -p rokast-core --features own-sender`.
- Tested: X11 screen capture (`ximagesrc`, one monitor of two) with a tone recorded through `pulsesrc`, in a scratch
  Xvfb with `rokast selftest`; picture and sound checked in the decoded stream.
- Tested: `pipewiresrc` at 30 and at 1 frame a second (`tests/test_pipewire_capture.sh`), and the screen-sharing portal
  on a headless GNOME (`tests/wayland_desktop.sh gnome` and `gnome extend` with `SENDER=own`, openh264, with and
  without sound), in a Fedora 43 container.
- Not run: the VA encoders, `fdkaacenc` and `voaacenc`, KDE (its headless compositor cannot share without a GPU), a
  desktop on real hardware, following the Wi-Fi link's speed with `iw` (only the reading of its output is tested), and
  any TV.

Known limits: `VAAPI_DEVICE` is not applied (VA picks its own device); `ROKAST_TIMING` measures the ffmpeg path only.

On Wi-Fi Direct the bitrate is held to 6/10 of the speed the card sends at (6/20 when it is also in another network on
another channel), as Windows does; over the home network it is not. The keyframe every second is rokast's choice:
Windows leaves the interval to the encoder.

## Still needs real hardware

TVs: Roku TVs and Roku sticks or boxes; Android TV and Google TV sets (only those whose maker includes a Miracast
receiver); Samsung; LG webOS; Sony; Vizio; Fire TV; Microsoft Wireless Display Adapter; ScreenBeam; no-name HDMI
dongles; projectors.

Encoders: NVIDIA, Intel (VA), AMD (VA), x264 and openh264 in software, each on X11 and on Wayland, with a real
screen and GPU.
