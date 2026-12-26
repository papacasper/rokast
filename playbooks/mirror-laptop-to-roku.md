# mirror-laptop-to-roku

when: user wants the laptop screen (and audio) on a Roku TV with nothing installed on the TV, or the mirror is broken
tools: scripts/rokast (runs target/release/rokast: src/rokast/ + src/rokast-core/src/{link,p2p,wfd,rtsp,capture}.rs), scripts/build-supplicant (patches/), scripts/install, ui/ (GTK4 Rust app), paths in src/rokast-core/src/paths.rs
cost: free

## How it works

Native Miracast (Wi-Fi Display), same as Windows/Android "Cast":
1. NetworkManager's wpa_supplicant (`p2p-dev-wlo1`, or `wlo1` when there is none: ctrl.rs) finds the TV and sends a PBC provision discovery -> the TV opens a WPS push-button window on its always-on P2P group.
2. A **patched** wpa_supplicant (ours, `/run/rokast`) on our own P2P-client iface `p2p-wlo1-mir` joins that group by WPS, with a phone-style P2P IE + WFD IE in the assoc request (p2p.rs).
3. dhcpcd on the group iface (no gateway, no DNS). The TV connects to OUR :7236 ~0.5 s after its lease; RTSP M1..M7 (wfd.rs, rtsp.rs).
4. x11grab (X11) or portal ScreenCast + PipeWire via gst-launch pipewiresrc -> raw I420 on ffmpeg stdin (Wayland, wayland.rs) + NVENC -> RTP/MPEG-TS to the TV (capture.rs).

## Preconditions

- X11 session (XFCE here), or Wayland with xdg-desktop-portal + backend, gst-plugin-pipewire. Wi-Fi chip with P2P (Intel AX211: yes; `iw list | rg P2P`).
- NetworkManager's wpa_supplicant has a control socket, `p2p-dev-<wifi>` or `<wifi>` (check: `sudo ls /run/wpa_supplicant`).
- Patched supplicant built: `scripts/install` or `scripts/build-supplicant` (clones hostap_2_11 into `~/.cache/rokast/hostap-src`, applies `patches/hostap-2.11-roku.patch`, installs to `~/.local/share/rokast/supplicant/` with a `patch.sha256` stamp; `doctor` FAILs when the stamp no longer matches the patch).
- Roku: Settings > System > Screen mirroring = "Prompt" or "Always allow".
- `scripts/rokast doctor` prints only `ok`.

## Steps

1. `scripts/rokast list` -> the TV name (only Rokus answering on OUR LAN are listed; neighbours' TVs are unselectable by design).
2. `scripts/rokast start` (TARGET from `~/.config/rokast/rokast.conf` (`rokast config` prints it), or `start "<name>"`). Accept the prompt on the TV if shown. ~20 s to picture.
3. Ctrl+C (or SIGTERM) stops mirroring, stops our supplicant, removes the group iface.

Desktop app: `scripts/install` once (cargo build or prebuilt + menu entry), then `rokast ui`. It runs `rokast list --json` and
`rokast start <tv>` (settings passed as RES/BITRATE/AUDIO env), follows the `status: <state>` lines, and stops with SIGTERM
(also on Quit, waiting for teardown). Keep the status line names stable: the UI keys off them.
Tray icon (ui/src/tray.rs, ksni StatusNotifierItem, icon drawn in code: grey idle, amber connecting, green mirroring, red error):
left click toggles the window; menu = status, Start/Stop, Show/Hide, Quit. With a tray, closing the window only hides it
(mirroring continues); without a StatusNotifier host the tray is skipped and close stops+quits as before. `rokast ui --tray` starts hidden.

## Verify

- Capture without a TV: `rokast selftest` (`selftest: ok h264 1920x1080 ~146 frames, aac audio`; `ENCODER=h264_vaapi|libx264`
  to test the others). Hardware report: `rokast doctor --report`. Results table: README "Status / compatibility".

- Monitor choice (X11): `rokast monitors`; `bash tests/test_monitor_capture.sh` checks MONITOR= in a scratch Xvfb
  (never run `xrandr --setmonitor` on the real display).

- Install/upgrade: `bash tests/test_install.sh` (scratch HOME: v0.1.0 layout -> upgrade, prune, rollback, uninstall).
  Real layout: `~/.local/share/rokast/{versions/<v>,current,previous,supplicant}`, `~/.local/bin/rokast -> current/scripts/rokast`.

- `cargo test --workspace` (handshake vs fake Roku sink, IE bytes vs the working phone, command builders, allowlist); `tests/parity/run.sh` and `tests/parity/cli.sh` (same answers and output as before the Rust port).
- Live: `link up: p2p-wlo1-mir ...`, `wfd: sink ... connected`, `wfd: negotiated 1920x1080@30 ...`, ffmpeg line; TV shows the screen;
  `curl -s <tv-ip>:8060/query/active-app` -> RokuCast.
- After stop: `iw dev` shows only wlo1; no `~/.local/share/rokast/supplicant` process; wlo1 keeps its LAN IP.
- Join stuck in SCANNING, then `could not join` (fixed 2026-10-12, Phase 6): the Roku's group beacons carry an empty
  SSID, and wpa_supplicant skips those ("skip - SSID not known" in the supplicant log); it joins only once a probe
  response names the group, and the TV does not always answer wildcard probes (most often after sitting idle).
  `p2p._probe_for` puts the peer's `oper_ssid` on the WPS network with `scan_ssid=1`, so every scan probes for it by
  name; the CLI also starts over once (`status: retrying`) if the join or RTSP fails before streaming. If it fails
  again, read `~/.cache/rokast/join-failures/<newest>/` (`rokast doctor --report` prints the summary): each attempt's
  supplicant log, the peer entry and the TV's power mode. Check cold starts with `tests/live_join_soak.sh 10 15`.

- Every attempt fails ~15 s after `pbc` although the log shows `WPS-SUCCESS` and the link going UP right at the end
  (fixed 2026-10-14): the TV's beacon showed "active PBC" only on the 2nd scan (~8 s apart), so the join finished
  0.2 s after the deadline. Now 25 s per attempt (`start.rs`), plus `link::JOIN_GRACE` while wpa_state is mid-join.
  Read it from `summary.json` (`pbc` vs `failed_at`) and the attempt log (`skip - WPS AP without active PBC
  Registrar`, then `selected based on WPS IE (Active PBC)` just before the end).
- `not visible over Wi-Fi Direct` with the TV on and answering ECP (2026-10-13): the TV has stopped advertising P2P
  (`sudo wpa_cli -i p2p-dev-wlo1 p2p_find 30` then `p2p_peers` lacks its p2p MAC; other Rokus show). Seen after 3.7 days
  up. ECP Home and PowerOff/PowerOn (standby only, `uptime` keeps counting) do NOT fix it; a real restart does
  (Settings > System > Power > System restart, or unplug 30 s; check `uptime` in device-info dropped). Then it is visible in ~2 s.

## Why each piece exists (do not "simplify" these away)

- NM's own `p2p_connect <mac> pbc join` joins and gets DHCP but the Roku NEVER opens RTSP (days of IE/name/type variants: no effect).
  Joining from our own supplicant with the P2P IE in the assoc request works.
- Without a P2P IE in the assoc request the TV deauths (reason 1) right after association.
- The group PSK rotates per group instance -> stored credentials don't survive; WPS every time. The PD from p2p-dev is what opens the TV's PBC window (single enrollee, short).
- Patches (patches/hostap-2.11-roku.patch): keep a pre-created `__p2pcl` iface in P2P-client mode (driver init + `WPA_FORCE_P2P_GROUP` at associate);
  null-check `global->p2p` in the WPS credential path (segfault right after WPS-CRED-RECEIVED when `p2p_disabled=1`).
- `iw ... interface add ... type __p2pcl` alone yields managed mode; `iw dev X set type __p2pcl` is required.
- Chip allows ONE P2P-client/GO iface: NM's group iface and ours cannot coexist; disconnect() removes all `p2p-<wifi>-*`.
- Listener binds to the group iface (SO_BINDTODEVICE) BEFORE dhcp: the TV retries only ~4 s after its lease; not reachable from the LAN.
- dhcpcd `--nogateway --nohook resolv.conf`: LAN default route and DNS stay on wlo1.

## Notes

- NAME default = pretty hostname/hostname (`rokast name`); the TV accepted a renamed source without blocking (tested "BlackBox").
- Wayland test without a Wayland desktop: headless sway (WLR_BACKENDS=headless WLR_RENDERER=pixman) in `dbus-run-session`, own XDG_CONFIG_HOME with
  xdg-desktop-portal-wlr `chooser_type=none output_name=HEADLESS-1`, start xdg-desktop-portal-wlr + xdg-desktop-portal, put a Wayland window up
  (swaybg is not a dependency: an empty output captures black), then `rokast start`. Portal open happens BEFORE the join (status `sharing`).
- UI test without clicking by hand: launch with DISPLAY=:0, `xdotool search --name '^rokast$'`, `import -window` for screenshots, `xdotool mousemove --window W x y click 1`.
- Tray test without clicking: bus name `org.kde.StatusNotifierItem-<pid>-1`; `gdbus call --session -d $N -o /StatusNotifierItem -m org.kde.StatusNotifierItem.Activate 0 0`
  (left click); menu: `... -o /MenuBar -m com.canonical.dbusmenu.GetLayout -- 0 -1 '["label"]'` and `... Event -- <id> clicked '<0>' 0`.
  Close the window with `wmctrl -i -c <id>` (a real close request); `xdotool windowclose` destroys the X window and breaks GTK.

- Do not derive the LAN from the default route (a VPN may own it). Use the Wi-Fi interface address.
- P2P address of a Roku = its wifi MAC with first octet |= 0x02 (4c: -> 4e:). The allowlist relies on this. Group BSSID comes from `p2p_peer` `interface_addr`.
- `$DISPLAY` is often `:0.0`; capture strips the screen suffix. The agent shell has no X auth env; cli sets DISPLAY/XAUTHORITY for ffmpeg.
- "<TV> not visible over Wi-Fi Direct in 30s" (2026-10-15): run a scan yourself:
  `sudo wpa_cli -i p2p-dev-wlo1 p2p_find`, wait ~25 s, `p2p_peers` + `p2p_peer <mac>`. If the TV's P2P address
  (its `wifi-mac` from `:8060/query/device-info`, first octet |= 0x02) is missing while other Rokus show up, the TV's
  Wi-Fi Direct is stuck (Living Room, 2 days up, ECP still answering): restart the TV (Settings > System > Power >
  System restart). If it IS listed, compare its `device_name` with the LAN name: up to 0.8.2 rokast also required
  them equal, and `43" onn. Roku TV` calls itself "onn Roku TV - SAL" over Wi-Fi Direct; now only the address counts.
  An `attempt-N.log` from before the attempt is replaced by a note (older versions kept the last session's log).
- TV not on the laptop's LAN (2026-11-30, a user by email: `target 'TV.roku' matched 0 LAN Rokus`, doctor `FAIL Rokus
  on LAN`): set `TV_MAC=<the TV's Wireless MAC, Settings > Network > About>` or `rokast start --mac MAC`
  (0.9.0-beta.1+). The P2P address is that MAC with the first octet |= 0x02; a LAN Roku with the same address still
  wins (its name and IP are shown). With `--mac` the flag beats a LAN name match; with TV_MAC in the conf a LAN name match wins.
- Peer found but never ready, `p2p_peer` shows `interface_addr=00:00:00:00:00:00`, `oper_freq=0`, `oper_ssid` set
  (2026-11-30, issue #2, Qualcomm ath11k QCNFA765, Roku 55R6DX): rokast now treats `oper_ssid` as ready and joins with
  `wps_pbc any` plus a scan for that SSID (`group_bssid`/`peer_ready` in link.rs).
- `no such interface` on a long Wi-Fi name (issue #3, `wlp0s20f3`): the control socket is cut to 15 chars,
  `p2p-dev-wlp0s20`; `lan::wifi_of` maps it back to the one real interface that starts with the cut name.
- Input lag that survives both encoders and a matched Wi-Fi channel: `ROKAST_TIMING=1 rokast start` prints capture,
  encode and send once a second. Small `capture_ms` / `pipe_bytes` / `encode_ms` with a still-late picture is the
  network or the TV's player (the WFD parameters have no buffer field). `rokast doctor` warns when the computer and
  the TV's Wi-Fi Direct group are on different channels. VAAPI is probed in CBR; the free Intel driver often only has
  CQP and doctor names `intel-media-va-driver-non-free`.
- Sound out of step with the picture by a fixed amount (2026-10-13, Living Room: picture first): TV-side latency, not
  capture (x11grab and pulse start within ~35 ms of each other). Fix with `AUDIO_DELAY=<ms>` (negative = sound earlier),
  which is `-itsoffset` on the pulse input; verified with a click at 1.0 s moving to 0.75 s at `-250`. If it grows
  over time instead, that is clock drift: a different bug (aresample async=1 should be correcting it).
- Audio is only sent when the TV offers AAC (WFD LPCM framing is not what ffmpeg's pcm muxing produces).
- Debug: `sudo cat /run/rokast/supplicant.log` (WPS-CRED-RECEIVED, COMPLETED); kernel `segfault` lines in `journalctl -k` mean the patch is missing.
- Backgrounded from a non-interactive shell, SIGINT is ignored; use SIGTERM to stop it in tests.
- Fallbacks if a TV firmware update breaks this: HDMI cable, or a ~$25 Miracast dongle.
