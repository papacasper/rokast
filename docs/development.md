# Development

[Back to the README](../README.md)

How to report problems and send changes (pull requests go to the `alpha` branch): [CONTRIBUTING.md](../CONTRIBUTING.md).

```bash
bash tests/check.sh                         # before pushing: fmt, clippy, tests, parity, app tests, shellcheck (CI runs the same on GitHub)
cargo test --workspace                     # RTSP handshake vs a fake Roku sink, IE bytes, command builders, allowlist, paths, selftest, update
tests/parity/run.sh; tests/parity/cli.sh  # same answers and output as before the Rust port (frozen in tests/parity)
(cd ui && cargo test)                      # the desktop app
bash tests/test_install.sh                 # installer: upgrade, rollback, uninstall in a throwaway HOME
bash tests/test_monitor_capture.sh         # MONITOR= captures the right monitor (Xvfb + ffmpeg + ImageMagick; not in CI)
bash tests/test_fit_live.sh                # FIT=match on the real screen: switch, restore on stop and after a crash (not in CI)
bash tests/test_extend_live.sh             # SCREEN=extend on the real screen: second screen added, GDK + grab, removed on stop and after a crash (sudo; not in CI)
bash tests/test_pkg_deb.sh <deb>; bash tests/test_pkg_rpm.sh <rpm>   # packages in clean containers (docker; CI runs both)
bash tests/live_join_soak.sh 10 15         # 10 cold-start joins with the real TV idle 15 min between (not in CI)
```

Releases (alphas from the `alpha` branch, betas and rcs from `beta`, stable from `main`; `scripts/promote` moves
changes up): add a `## X.Y.Z` section to `CHANGELOG.md`, then `scripts/release X.Y.Z`;
the pushed tag starts the `release` workflow, which builds, tests, signs and publishes (see `playbooks/release.md`).

Layout: `src/rokast-core/` (the library: p2p, link, over_lan, wfd, rtsp, capture, wayland, audio, fit, extend, edid, paths, selftest, update),
`src/rokast/` (the `rokast` command), `ui/` (Rust GTK 4 desktop app), FreeBSD's own parts in `freebsd.rs` and `oss.rs` ([freebsd.md](freebsd.md)),
`patches/` (wpa_supplicant patch + build config), `scripts/` (entry points), `playbooks/` (operational runbook).

`rokast start` prints machine-readable progress lines, `status: scanning|sharing|joining|waiting|streaming|restarting|stopped|error [detail]`
(`restarting`: only the screen capture, with the reason; `streaming` follows), which the desktop app follows; other front
ends can use them too.

# How it works (short)

1. NetworkManager's `wpa_supplicant` discovers the TV over Wi-Fi Direct and sends a push-button
   *provision discovery*, which opens a WPS window on the TV's always-on P2P group.
2. A second, patched `wpa_supplicant` on a dedicated P2P-client interface joins that group via
   WPS, sending the same P2P and Wi-Fi Display information elements an Android phone sends.
3. DHCP from the TV; the TV then opens RTSP to us on port 7236 (the Miracast M1–M7 handshake).
4. `ffmpeg` captures the screen (X11: `x11grab`; Wayland: portal + PipeWire via GStreamer) and
   audio, encodes H.264/AAC and sends RTP/MPEG-TS to the TV.

With `LINK=lan` there are no steps 1 and 2 and no DHCP: rokast tells the TV over the home network (its TCP port 7250) to
connect to port 7236 here (`over_lan.rs`).

The full write-up, including what did *not* work and why, is in
[how-it-works.md](how-it-works.md).
