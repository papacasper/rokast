# Changelog

Each `## <version>` section becomes the GitHub release notes for that tag (see `playbooks/release.md`).

## Unreleased

- **Fix: on Wayland, rokast could leave a core dump entry** in `coredumpctl list` or a crash report each time the screen
  capture ended at an error and was started again. rokast's limit against core files was one that Linux ignores when a
  program such as systemd-coredump or apport collects them.

## 0.11.0-alpha.3

- **Each mirror's log is kept** (the last 5, in `~/.cache/rokast/sessions/`), with the time of every line, your settings,
  ffmpeg's messages, the TV's model and software, and what its player says 12 seconds after the picture should start.
  **New command `rokast report`** (the same as `rokast doctor --report`) and the Report button include all of them, with
  hardware addresses and your home folder hidden. Nothing is sent anywhere.

## 0.11.0-alpha.2

- **rokast builds on FreeBSD**, for mirroring an X11 screen over the home network. FreeBSD has no Wi-Fi Direct,
  so a start asks for `LINK=lan` in `rokast.conf`: picture and sound cross the home network unencrypted, and that is
  never chosen by itself. The sound comes from the loopback device of `virtual_oss`; where that is missing, the picture
  goes without sound, and `rokast doctor` and `rokast audio` say what to do. See `docs/freebsd.md`. Nothing changes on Linux.

## 0.11.0-alpha.1

- **Experimental: rokast's own sender (`SENDER=own`)**, for builds with `--features own-sender` (GStreamer). It
  captures and encodes in rokast's own process, so it can make a keyframe when the TV asks, lower and raise the bitrate
  while it runs, send lost packets again, and send LPCM sound to a TV that takes no AAC. Not yet tried on a TV; ffmpeg
  stays the default and takes over when the own sender cannot run. See `docs/plan-own-sender.md`.
- **A second keyframe half a second after the picture starts**, for a TV that was not ready for the first one.
- **A TV that offers both H.264 profiles now gets Constrained High instead of Constrained Baseline**, with CABAC (also
  from libx264): a better picture for the same bitrate. Every codec entry a TV lists is read, not only the first.
- **The keepalive comes less often, at the Windows sender's times:** the first 55 s after the picture starts, then
  every 50 s (it was every 20 s). A TV that goes away without closing anything is noticed later by this check.
- **The RTSP answers are filled in as the Windows sender fills them:** a `Date`, no `timeout=` on the session, and on
  SETUP the RTP payload size (`Blocksize`) and the stream's `ssrc`; a sink that asks for `RTP/AVPF` gets it named back
  (rokast still resends nothing). A request naming another session gets `454`, an unknown `Require` gets `551`.
- **The stream is packed as the Wi-Fi Display streams are:** seven MPEG-TS packets in each datagram (it was six,
  because the 12 bytes of RTP counted against the 1316), video on PID 0x1011, sound on 0x1100, PMT on 0x0100,
  transport stream id 0x4B47. The MPEG-TS options given for the network stream had never reached the muxer.
- **The default bitrate is 12 Mbit/s, up from 8.** It does not adapt to the link: if the picture stutters on your Wi-Fi,
  set `BITRATE=8M` or lower. A `BITRATE` you set (file, environment or the app) is kept; a `rokast.conf` copied from the
  earlier example says `8M` and stays there.

- **A still Wayland screen is sent at about 24 pictures a second (at 30 fps) instead of 4 to 10.** When the desktop
  sends nothing new, the last picture is repeated after one frame period and 8 ms. The repeats still give way to new
  pictures when the link is slow; they cost some CPU and bandwidth.
- **A keyframe every second of time, not every 30 (or 60) pictures.** A TV that lost picture waited several seconds
  for the next one when few pictures were being sent. rokast still cannot send one the moment the TV asks.
- **TVs that declare little or refuse rokast's choice** now get the picture every Wi-Fi Display TV must take
  (640x480 at 60, Constrained Baseline), and a TV with only 25, 50 or 24 Hz sizes gets one of those.
- **`ROKAST_RTCP_LOG=1` logs what the TV sends back** (receiver reports, requests for packets or a keyframe) and whether
  it declares it can ask for keyframes or send input. Off by default; the only thing it changes on the wire is two more
  names in the capability question. See [troubleshooting](docs/troubleshooting.md#what-the-tv-sends-back).
- **Diagnostic: `ROKAST_WFD_PROBE=1 rokast start` logs which Wi-Fi Display extensions the TV has.** Off by default.
  Once the picture plays it asks the TV about each one and logs the answer; nothing about the stream changes. See
  "What the TV supports" in `docs/troubleshooting.md`.
- **Help & tools** in the app: check your computer, fix sound and screen, test screen capture, updates and release
  channels, and more settings, without a terminal.
- **Over the home network (`LINK=lan` or `auto`), a TV that takes the stream and stays black is asked once more.** rokast
  sees it by the TV's own player, which stands still, and starts the session over after about 12 seconds. If the second try
  is black too, it says so and goes on.
- **A Report button in the app, next to Details.** It runs `rokast doctor --report`, adds the log of the last mirror,
  hides MAC addresses, copies the text and asks where to save it. Nothing is sent anywhere.
- **New setting `SKIP_FIRST_SOUND=1`, off by default, for a TV that sometimes stays black at the start.** It leaves out the
  first 0.2 seconds of the sound in a new session, to give the picture a chance to start first. On one Roku TV fewer
  starts stayed black with it, and why is not known. That TV also restarted itself during a few starts with builds that
  did this, and it isn't known whether that has to do with it. It needs AAC sound and ffmpeg 5.0 or newer.

## 0.10.1

- **Fix: `SCREEN=extend` on X11 could turn every screen black, the laptop's too, until the desktop was restarted**, by
  adding a video output. That is now off: the second screen is only the basic area (you drag windows onto it).
  `ROKAST_FORCE_PORT=1` turns the port back on; save your work first. See [second screen](docs/second-screen.md).
- **New: "Keep this screen?"** On X11 the second screen is removed, and mirroring stops, unless you keep it within 15
  seconds (the app's button, or Enter in a terminal).
- This turns off a cause we know of. It does not prove that no computer can show a black screen: if one does, wait 15
  seconds, and please report it.
- **Security:** `rustls` updated.

## 0.10.1-alpha.10

- **Fix: `SCREEN=extend` on X11 could turn every screen black, the laptop's too, until the desktop was restarted.** The
  virtual screen (`vkms`) added in 0.10.1-alpha.6 did that on a laptop with Intel graphics and Cinnamon. It is now off.
- **X11 second screen: only the basic area is used by default** (you drag windows onto it). The forced video port is off
  too: it also adds an output, and is not proven on enough hardware. `ROKAST_FORCE_PORT=1` (port) and `ROKAST_VKMS=1`
  (virtual screen) turn them on again; save your work first. See [second screen](docs/second-screen.md).
- **New: "Keep this screen?"** On X11 the second screen is removed, and mirroring stops, unless you keep it within 15
  seconds (the app's button, or Enter in a terminal).
- `SCREEN=extend` now logs each step: what it tried, why that failed, and the screens before and after.
- This turns off the causes we know of. It does not prove that no computer can show a black screen: if one does, wait 15
  seconds, and please report it.
- **Fix: ffmpeg went on capturing the screen and sending it after rokast was killed outright** (SIGKILL). ffmpeg and
  GStreamer now end with rokast.
- **Fix: the app's `sudo` password window stayed open after its question was over:** after Stop, or when nobody answered
  for 3 minutes. A password typed into it went nowhere. It now closes together with `sudo`.

## 0.10.1-alpha.9

- **Fix: with `firewalld` on, the command rokast printed for Wi-Fi Direct did not work.** `firewall-cmd` refuses
  `--add-interface` and `--add-port` in one call, so port 7236 stayed closed. The new command makes a zone
  `rokast-mirror`, and it changes nothing when a zone of that name is there already.
- **Fix: Stop did nothing while the password was asked for**: rokast ended only when it was answered, or after 3
  minutes. A stop now ends the start's question. A later one of the clean-up still waits for an answer, up to 3
  minutes, and a second stop doesn't end it.
- **Fix: rokast hung after an answer of its privileged helper that it could not read,** or that came too late. It now ends
  with the error.
- **Fix: the picture on the TV could freeze when a shared window changed size on Wayland** (GitHub issue #22). rokast now
  reads the size of the shared window with `pw-dump` (part of PipeWire's tools) and restarts the capture when the window
  has a new size. The connection to the TV stays.

## 0.10.1-alpha.8

- **Fedora and AMD, from a hardware report (#74):** the "no control socket" error says what to change on Fedora; the
  VA-API note gives AMD advice on an AMD GPU; a password prompt that nobody answers is not shown again (`doctor
  --report` waited for it several times over); and a join whose radio is too busy to scan stops the TV discovery
  still running (not yet tried on the reported hardware).

## 0.10.1-alpha.7

- **Fix: on X11 with fractional scaling, mirroring could fail with "Capture area ... outside the screen size"** (GitHub
  issue #72). `xrandr` can list a monitor a pixel larger than the X screen; rokast now captures only what is on the
  screen.
- **If the TV joins but never connects and `ufw` or `firewalld` is on, the error and `rokast doctor` now show the exact
  rule** that lets the TV in. rokast never changes the firewall itself.

## 0.10.1-alpha.6

- **`SCREEN=extend` on X11 can add a virtual screen** (kernel `vkms`), tried before the two earlier ways, which stay as
  fallbacks. It needs no free video port. Tried on Linux Mint Cinnamon only; see
  [second screen](docs/second-screen.md).
- **Fix: with PulseAudio instead of PipeWire no session with sound started** ("Module initialization failed"). On
  PipeWire the output is now shown as "rokast (TV)", not cut to "rokast".
- **Fix: a message from the TV whose stated length is no number, or too large a number to hold,** passed the size limit
  as a message without a body. It is now refused like one that is too large.
- **Fix: Ctrl+C left rokast's own `wpa_supplicant` running** after "status: stopped", until the next start. Ctrl+C
  ended the privileged helper, which the teardown needs.
- **Fix: on a link slower than the stream, the picture fell further and further behind.** ffmpeg filled the time in which
  the link took nothing with copies of the last picture. rokast now sends only the pictures it has. A still Wayland
  screen can go out at 4 to 10 pictures a second instead of the full rate, when the desktop sends nothing new.
  `rokast selftest` allows for that: on Wayland it wants 2 pictures a second on average, and pictures up to at least
  80 % of the test's length.
- Updated dependencies, including `rustls` 0.23.49.
- **Known issue:** the desktop app has sometimes stopped responding while the second screen is on. The cause is not
  known yet; the command line is not affected as far as we know. If it happens, see
  [how to close it](docs/troubleshooting.md#the-app-stops-responding).

## 0.10.1-alpha.5

- **`SCREEN=extend` with kernel lockdown (usually Secure Boot) no longer gets stuck** (GitHub issue #27). rokast now
  checks for lockdown before changing anything. Before, the refused change left a saved record that blocked every later
  try, the simpler fallback included, and `rokast doctor` reported that the full second screen would work.

## 0.10.1-alpha.4

- **`SCREEN=extend` on X11 now says why both ways failed** (GitHub issue #27). Before, the reason the full second screen
  failed was dropped.
- **Wi-Fi power saving is turned off on the link to the TV** (GitHub issue #60), which can cause stutter and freezes.
  Only on rokast's own Wi-Fi Direct interface.
- **The app and `rokast start` share `rokast.conf`** (GitHub issue #19). The app shows what the file sets and writes
  your changes back on Start, keeping your other lines and comments. A setting in the file now wins over the one the app
  remembered; on the first run, a remembered choice replaces a line that still holds the default.
- **Mirroring over the home network** (GitHub issue #40), off by default. With `LINK=lan` the TV connects to this
  computer over your network: no Wi-Fi Direct, no patched `wpa_supplicant`, no admin password. **Picture and sound then
  cross the home network unencrypted.** `LINK=auto` does that where the TV offers it, else Wi-Fi Direct. A firewall has
  to let the TV reach TCP port 7236: see [usage](docs/usage.md#over-the-home-network).
- **On Wayland, a screen capture that stops by itself no longer drops the cast** (part of GitHub issue #22). rokast
  restarts only the capture and keeps the connection to the TV (`status: restarting`). After more than 8 restarts in a
  minute it joins the TV again. X11 is unchanged.
- **The connection with the TV now has limits** on message size (16 KB of lines, 64 KB of body), on waiting messages,
  and on a TV that stops reading (5 seconds). A connection that is silent or hangs up no longer keeps the TV out.
- **Fix: closing the terminal of `rokast start`** left the computer's sound on rokast's silent output and the Wi-Fi link
  up. It now stops as with Ctrl+C. Under `nohup` it still runs on.
- **Fix: a second `rokast start`** undid the running session's sound and screen setup. It now says another session is
  running and changes nothing.
- **Fix: rokast forgot what it had to put back** when putting it back failed. `rokast doctor --fix` and the next start
  now report the failure and try again later.
- **Fix: a TV missed by the first Wi-Fi Direct scan** was only found 30 seconds later. rokast now repeats the scan, up
  to 3 times.
- **Fix: on Hyprland, the share dialog stayed open** when rokast was stopped before you picked a screen (GitHub issue
  #37). rokast now closes it when it can tell the dialog is its own.
- Docs: a plain list of every command (`docs/commands.md`), screenshots, and a shorter README.

## 0.10.1-alpha.3

Alpha build for testers: 0.10.1-alpha.2 plus the changes below. Not run against a real TV yet.

- **Finding the TV is faster**: all 254 addresses of the network are asked at once, not 64 at a time. If the system
  will not give rokast that many threads, it searches with the ones it gets (GitHub issue #39).
- **Security**: `rustls`, the TLS library `rokast update` and the app's update check use, is at 0.23.46 again; an
  earlier merge had put 0.23.45 back.

Three things a TV could do that rokast handled badly (GitHub issue #38; no TV is known to do any of them):

- **PAUSE stops the stream** until the TV plays again. It used to be answered and ignored.
- **Fix: a SETUP naming RTP port 0** made ffmpeg exit, and the error did not say why. The port from the TV's
  capabilities is used instead.
- **Fix: lines ending in LF instead of CRLF** were not understood, so the connection never got as far as playing.

## 0.10.1-alpha.2

Alpha build for testers: 0.10.1-alpha.1 plus the fixes below. Not run against a real TV yet.

- **Fix: `rokast update` could fail on a .deb install and leave it half installed** when `/etc/sudoers.d/rokast` had
  been changed (GitHub issue #27): apt asked what to do with it and got no answer. Your file is now kept. This
  applies to updates made from a version that has this fix.
- **`rokast doctor --report` no longer prints your Wi-Fi network name** or its access point address in the join
  failure it includes.
- **Fix: a TV that hides its group name could make a join attempt fail** (GitHub issue #27): the hidden name, all zero
  bytes, is now treated as no name.
- **Fix: a second PLAY from the TV started a second stream and ended the session.** The first ffmpeg was
  not stopped and could keep running after rokast had exited. A PLAY while the stream runs is now answered and nothing
  more. A PLAY before the picture format is agreed no longer counts as a running stream.
- **Fix: a shared window or screen that isn't 16:9 was stretched over the whole picture, or came out plain green**
  (Wayland, seen on GNOME and Hyprland). PipeWire doesn't say what shape the pixels have, and rokast didn't ask for
  square ones, so GStreamer scaled the picture wrongly. It now keeps its shape, with black bars
  at the sides or above and below.
- **Fix: on Debian, `rokast doctor` said `wpa_cli`, `dhcpcd` and `iw` were not installed when they were.** Debian keeps
  them in `/usr/sbin`, which is not on a normal user's PATH. rokast now looks there too, also when it runs `iw` itself.
- **README and CONTRIBUTING: a Rust that can build rokast on Debian 13 and Ubuntu 24.04.** `apt install cargo` gives
  one that is too old there (rokast needs 1.92 or newer with the desktop app); they now name `rustup`, which is a
  package in both.
- **ffmpeg is stopped whenever its stream is dropped or replaced**, so it cannot be left capturing and sending the
  screen.
- **The search for TVs takes only so much from one device.** An answer on the home network now has a largest size
  (256 KB) and a longest time (4.5 seconds), and control characters are taken out of the TV's name and model, which are
  cut at 100 characters.
- **A wrong ENCODER or BITRATE is an error now.** An unknown encoder name (`nvenc`, `vaapi`, a typo) ran libx264 while
  rokast reported the name you gave; it now lists the names it knows. BITRATE must be from 100k to 100M: with `0`
  libx264 ignored the limit, and a word failed only in ffmpeg. Both are checked before the TV is joined, and by
  `rokast doctor`.

## 0.10.1-alpha.1

Alpha build for testers: 0.10.0 plus the fixes that are only on the alpha channel. Some have not been run against a
real TV yet.

- **Cards with no `p2p-dev-*` interface can be used** (GitHub issue #27, e.g. Realtek RTL8852BE), and the network
  search for TVs works on them. Joining a TV this way has not been run against a real TV yet.
- **The TV is asked to end the session before rokast disconnects**, so it takes the next one without a restart
  (GitHub issue #18).
- **Clearer errors when NetworkManager's wpa_supplicant can't be reached**, and no false "sudoers fallback" failure
  in `rokast doctor` on Fedora (GitHub issue #26).
- Also the fixes listed under 0.9.2-alpha.2 below (GitHub issues #14, #16, #17, #20, #23 and Cinnamon on Wayland).

## 0.10.0

- **Update channels:** `rokast update --channel beta` or `--channel alpha` also updates from pre-releases; the choice
  is saved as `UPDATE_CHANNEL`. The default, `stable`, behaves as before.

## 0.9.2-alpha.3

- **Cards with no `p2p-dev-*` interface can now be used** (GitHub issue #27, e.g. Realtek RTL8852BE): rokast finds the
  TV through the Wi-Fi interface's own wpa_supplicant socket, also when a `p2p-dev-*` socket is dead. Joining a TV this
  way has not been run against a real TV yet. If you installed from source, run `scripts/install` again: the helper
  changed. `doctor` calls its check "Wi-Fi Direct control socket" and names the socket used.
- **Fix: the search for TVs on the network failed on cards with no `p2p-dev-*` interface** (GitHub issue #27).
  `rokast doctor`, `list` and the app now search from the Wi-Fi interface.

- **Clearer errors when NetworkManager's wpa_supplicant can't be reached** (GitHub issue #26, Fedora 43). `rokast
  start` used to show a raw `wpa_cli ... Connection refused`, and `rokast doctor` said the p2p-dev interface was
  fine. Both now talk to the control socket first and say whether it is stale or missing, and what to do.

- **Fix: `rokast doctor` failed "sudoers fallback" on Fedora although it was installed** (GitHub issue #26). Files
  in directories only root can read are now reported as "can't check" instead.

- **Fix: the TV often refused the next session after a stop until it was restarted** (GitHub issue #18). When
  rokast ended a session it dropped the Wi-Fi Direct link without telling the TV, so some TVs kept waiting for the
  old session. rokast now asks the TV to end it first (the Wi-Fi Display TEARDOWN trigger, as Android does) and
  waits at most 2 seconds for its answer before it disconnects.

## 0.9.2-alpha.2

- **Fix: SCREEN=extend in "basic" mode reconnected over and over when the desktop kept its screen size** (GitHub
  issue #16, X11 with Secure Boot lockdown). rokast took xrandr's word that the screen grew for the TV; on some
  desktops it doesn't, so ffmpeg failed ("outside the screen size"), the laptop screen flashed and the TV went back
  to its home screen at each retry. rokast now checks the screen really grew and otherwise mirrors, with a message
  saying why.

- **Secure Boot and the second screen, said plainly.** When the kernel is locked down (many distros do that with
  Secure Boot), a real second screen on X11 isn't possible; `rokast doctor` and `rokast start` now say that is the
  reason, and that GNOME or KDE on Wayland (or Secure Boot off) gives a real one. Mirroring is not affected.

- **Fix: "helper: response too large" on every step after a few failed joins** (GitHub issue #16). The supplicant
  log rokast reads after a failure can be larger than the helper's replies were allowed to be, and the cut-off
  reply then broke every later call. Replies may now be as large as the helper sends, and a helper whose replies
  got out of step is replaced by a new one.

- **Fix: X11 capture failed with "Authorization required ... Cannot open display"** under display managers that keep
  the X cookie outside `~/.Xauthority` (SDDM puts it in `/tmp/xauth_*`; seen on XFCE). ffmpeg now gets `$XAUTHORITY`,
  like rokast's other X calls already did.

- **Cinnamon on Wayland can mirror.** Cinnamon has no screen-sharing portal ("No such interface
  org.freedesktop.portal.ScreenCast"), so Wayland capture failed there. With no portal, rokast now asks Cinnamon's
  compositor (Muffin) for the primary monitor directly; `rokast doctor` says "Cinnamon screen cast". SCREEN=extend
  mirrors on Cinnamon.

- **Fix: "found over Wi-Fi Direct but it named no group to join" on a Roku Express 4K+** (GitHub issue #14). Some
  Roku devices run their Wi-Fi Direct group under their own Wi-Fi Direct address, and wpa_supplicant then reports no
  group address (and here no group name either), so rokast never tried to join. A TV that says it is running its
  group now counts as ready, and rokast joins it at its Wi-Fi Direct address.

- **Fix: hardware encoding disabled on dual-GPU laptops** (GitHub issue #20). VA-API used a fixed
  `/dev/dri/renderD128`, which on a laptop with an NVIDIA dGPU is the NVIDIA card (which has no VA-API), so
  `h264_vaapi` always failed and rokast silently fell back to software `libx264`. rokast now probes each
  `/dev/dri/renderD*` node and uses the first one that actually encodes (CBR on any GPU before CQP on any);
  `rokast doctor` and `rokast start` name it, and `VAAPI_DEVICE=/dev/dri/renderDNNN` in rokast.conf picks one.

- **Fix: `rokast doctor` said "FAIL rokast group rule" on Debian, Ubuntu and Mint** (GitHub issues #16, #17). The
  rule was installed, but `/var/lib/polkit-1` there is readable only by polkit, so doctor could not read it as you
  and called it missing. A rule file you may not read now counts as installed.

- **The .deb and .rpm recommend the Wayland capture packages** (GitHub issue #23). GStreamer's PipeWire source,
  gst-launch and the desktop portal were only suggested, so on a fresh Wayland system the capture found 0 frames
  until you installed them by hand. apt and dnf install recommended packages by default.

- **No more "unknown setting: 'requiretty'" on every sudo call with sudo-rs** (GitHub issue #23, Pop!_OS, Ubuntu
  25.10+). The sudoers file for the rokast group no longer has that line.

- **5 and 6 Mbit/s in the app's bitrate list** (GitHub issue #19), between 4 and 8, for Wi-Fi where 4 looks soft
  and 8 stutters. Your saved choice keeps its rate.

## 0.9.2-alpha.1

Pre-release for testing (not yet run against a TV): `rokast update` and the update notice skip it; install it from
the release page.

- **Fix: "rejected: untrusted path" said nothing about why** (GitHub issue #10). Since 0.9.0 the helper refuses to
  run the patched wpa_supplicant as root if anyone but you (or root) could replace it, e.g. a folder in its path
  owned by another user or writable by everyone. The message now names every such folder, the reason, and the
  command that fixes it, and `rokast doctor` runs the same check instead of reporting "ok".

## 0.9.1

- **Fix: no picture with ffmpeg 9.1** (GitHub issue #8; Arch has 9.1 now). ffmpeg 9.1 refuses `-thread_queue_size`
  on an input and exits at once. rokast now asks ffmpeg whether it takes the option and leaves it out when not.

## 0.9.0

Everything since 0.8.2, including the three 0.9.0 betas. Upgrade with `rokast update` (or the app's Update button),
your package manager, or the files below.

**Less delay**

- **About 65 ms less delay on NVIDIA.** NVENC held each finished frame back by about two frames; it now hands it
  out at once. Measured on an RTX laptop at 1080p30: 69 ms to 4 ms per frame.
- **Least delay with sound on: `AUDIO_DELAY=150`** (the app's **Sound timing** at +150 ms). The sound reaches rokast
  about 110 ms after the picture and the picture waits for it; playing the sound 150 ms later ends that wait
  (measured: 101 ms to 19 ms per frame). With `AUDIO=0` nothing waits.
- **Shorter queues in the capture and send path:** a 2-frame video input queue instead of 8, a 1-frame queue in
  front of ffmpeg, VAAPI with one frame in flight and the same 1 Mbit rate-control buffer as the other encoders,
  and a 64 KB RTP socket buffer. Wayland frames are no longer scaled a second time.
- **Smoother picture on large or fast Wayland screens** (e.g. 2560x1600 at 120 Hz), and sound and picture leave
  together. Older ffmpeg (< 5.1) and GStreamer (< 1.22), as on Ubuntu 22.04, still work.
- **The app offers 2 and 3 Mbit/s** for weak Wi-Fi. A bitrate chosen before keeps the same rate.
- **A note when the TV picks a different Wi-Fi channel** than this computer's network, once mirroring starts (also
  in the app), and in `rokast doctor`. One Wi-Fi card switching between two channels adds delay; the TV picks its
  channel each time.
- **`ROKAST_TIMING=1`** prints once a second where the delay is (capture, encode, send; ffmpeg's own per-frame figure
  on ffmpeg 7.1 and newer). See "Where the delay is" in the README.

**Fewer prompts, more TVs**

- **One admin password per mirror, or none.** The network setup goes through one privileged helper. Polkit asks
  once per session; members of the `rokast` group are not asked. The password is never stored.
- **Mirror a TV that is not on your network:** type its Wi-Fi MAC in the app's new **TV's Wi-Fi MAC** box, or use
  `TV_MAC` / `rokast start --mac`. TVs that have mirrored are remembered and can be picked by name later.
- **Fix: TVs that hide their group address could not be joined** (e.g. Qualcomm ath11k Wi-Fi).
- **Fix: "no such interface" with a long Wi-Fi interface name** (e.g. `wlp0s20f3`).
- **Fix: some TVs were never found** when their Wi-Fi Direct name differs from their network name.
- **Fix: a TV whose details wpa_supplicant refused timed out as "not visible over Wi-Fi Direct"** (GitHub issue #2).
- **A join that finds no TV says why:** not listed at all (with the Roku devices that were seen, strongest first),
  listed but its details refused, or found without a group. A failed start points to `rokast doctor --report`.

**Steadier mirroring**

- **If ffmpeg stops while mirroring, rokast joins the TV again** (up to 3 times; the app says "Reconnecting") and
  then ends with an error, instead of a frozen picture.
- **Fix: `AUDIO_DELAY` / Sound timing did nothing.** It now shifts the sound (positive) or the picture (negative).
- **`rokast doctor` encodes a few frames with h264_vaapi** as the stream does, and names the non-free Intel driver
  when the free one only has CQP.
- MAC addresses are checked harder (all zeros and group addresses are refused). Someone on a pre-release is
  offered the full release once it is out.

## 0.9.0-beta.3

Pre-release for testing: `rokast update` and the update notice skip it; install it from the release page.

- **Fix: the tarball of a pre-release could not be installed.** `scripts/install` refused a version like
  `0.9.0-beta.2` ("bad VERSION"). The .deb and .rpm were not affected. Everything else is as in beta.2.

## 0.9.0-beta.2

Pre-release for testing: `rokast update` and the update notice skip it; install it from the release page.

- **The app has a "TV's Wi-Fi MAC" box.** For a TV that is not on your network, type its Wireless MAC address
  (Settings > Network > About). It is checked as you type (red until it looks like a MAC), the TV then appears in the
  list, and the box is remembered. Until now this was only possible with `TV_MAC` or `--mac` on the command line.
- **TVs that have mirrored are remembered** (`~/.config/rokast/known-tvs.json`): mirror to them by name later, also
  when they are not on your network, with no MAC to type. `rokast list` and `rokast doctor` show them.
- **MAC addresses are checked harder:** all zeros and group addresses (like `ff:ff:ff:ff:ff:ff`) are refused.
- **A failed start says what to send.** The command line and the app point to `rokast doctor --report` and the
  hardware-report issue form.
- **A Ko-fi link in the app**, for anyone who wants to say thanks. Nothing is locked behind it.

- **Smoother, less delayed picture on Wayland.** On a large or fast (e.g. 2560x1600, 120 Hz) screen the capture
  repeated and skipped frames: every full-size frame was converted in one thread, and frames were then picked by
  when that thread got to them. The desktop is now asked for no more than the TV's frame rate, conversion has its
  own threads, and ffmpeg keeps the rate constant, repeating or dropping a frame only when it must.
- **Sound and picture leave together.** ffmpeg read the sound 50 ms at a time and held the picture back for it;
  it now reads 10 ms at a time (the sound also arrives ~70 ms earlier than before: check **Sound timing**).
- **Older ffmpeg and GStreamer still work on Wayland.** The new capture chain needs ffmpeg 5.1 and GStreamer 1.22;
  with older ones (Ubuntu 22.04 has ffmpeg 4.4 and GStreamer 1.20) rokast uses the equivalent older options, and
  `rokast doctor` says so. Tried on Ubuntu 22.04: a 30 fps source comes out at a steady 60 fps.

## 0.9.0-beta.1

Pre-release for testing: `rokast update` and the update notice skip it; install it from the release page.

- **Mirror a TV that is not on your network:** set `TV_MAC` to the TV's Wi-Fi MAC address (Settings > Network >
  About, "Wireless MAC address"), or run `rokast start --mac 4c:50:dd:21:8b:c4`. rokast then finds the TV over
  Wi-Fi Direct by that address, without asking it over the network first. `rokast list` and `rokast doctor` show it.
- **Fix: TVs that hide their group address could not be joined** (e.g. with Qualcomm ath11k Wi-Fi, where the TV
  showed as found but never "ready"). rokast now joins such a TV by its group name.
- **Fix: "no such interface" on laptops with a long Wi-Fi interface name** (e.g. `wlp0s20f3`, which the system shortens
  in `p2p-dev-wlp0s20`). rokast now finds the real interface.
- When the TV is powered on but not seen over Wi-Fi Direct, the error says that restarting the TV usually helps.
- Someone on a pre-release is offered the full release once it is out.
- **Fix: some TVs were never found.** A TV whose Wi-Fi Direct name differs from its network name (e.g. a TV named
  `43" onn. Roku TV` that calls itself "onn Roku TV - SAL" when mirroring) failed with "not visible over Wi-Fi
  Direct". rokast now recognises the TV by its address alone.
- Join-failure details no longer include an older session's log when the TV was not found.

## 0.8.2

- **Sound in step with the picture:** `AUDIO_DELAY` (milliseconds, as in mpv) shifts the TV's sound. Negative plays
  it earlier, for TVs that show the picture before the sound; `rokast doctor` checks the value. The app has a
  **Sound timing** slider for it.
- **App: closing Details shrinks the window again** instead of leaving the empty space the log took.

## 0.8.1

- **Fix: joining the TV failed on some tries.** When the TV took two Wi-Fi scans to open its pairing window, the join
  completed a fraction of a second after rokast had given up, on every attempt. rokast now waits 25 s per attempt and
  never cuts off a join that is already connecting.

## 0.8.0

- **Second screen on Wayland (GNOME, KDE):** `SCREEN=extend` (the app's **TV as a second screen** switch) now works
  on GNOME and KDE Plasma Wayland too: the desktop adds a virtual screen of the TV's size through the screen-sharing
  portal and rokast streams it. Other Wayland desktops still mirror (and say so); `rokast doctor` tells which.
  Untested on real GNOME/KDE hardware so far (passes CI on headless GNOME).

## 0.7.0

- **Fill the TV:** `FIT=match` (the app's **Fill the TV** switch) makes the laptop screen take the TV's size while
  mirroring, so a 16:10 laptop fills a 16:9 TV with no black bars and nothing cut off. It switches back when you
  stop, and after a crash on the next start or with `rokast doctor --fix`. X11 only; `FIT=bars` (default) is unchanged.
- **TV as a second screen:** `SCREEN=extend` (the app's **TV as a second screen** switch) makes the TV an extra
  screen beside the laptop (`EXTEND_SIDE=right|left|above|below`) instead of a copy. On X11 a free Intel/AMD video
  port is made to look connected with a screen description of the TV's size, so windows open and maximise on it;
  `rokast doctor` says whether that works here ("full") or only "basic" (drag windows over). Removed when you stop,
  after a crash on the next start or with `rokast doctor --fix`.
- **Smooth motion:** `FPS=60` (the app's **Smooth motion** switch) sends 60 frames a second instead of the 30 the TV
  asks for at HD, in mirror, Fill the TV and second-screen modes. On X11 the laptop screen runs at 60 Hz while
  mirroring so frames are evenly spaced. `FPS=tv` (default) is unchanged.

## 0.6.0

- **Sound plays only on the TV:** while mirroring, the laptop goes quiet and the TV gets no echo (`AUDIO=tv`, the
  new default; `AUDIO=1` now means this too). The sound goes back when you stop, and after a crash on the next
  start or with `rokast doctor --fix`. `AUDIO=both` keeps the old behaviour (TV and laptop).
- **Pick what goes to the TV:** `AUDIO=app:<name>` sends one app only (its new streams too), `AUDIO=device:<output>`
  one output. `rokast audio` lists both; the app's **Sound** menu replaces the on/off switch.

## 0.5.0

- **One Rust program, no Python:** `rokast` is now a single Rust binary (prebuilt in releases and packages; a
  git clone builds it with cargo). Python is no longer needed, and the packages no longer pull it in. Commands,
  output and config are unchanged (checked against answers recorded from the Python version).

## 0.4.0

- **Desktop app opens again:** the 0.3.0 app closed straight away at start (it set its icon before GTK was ready).
  CI now starts the app on a headless screen, so this can't ship again.
- **Self-update:** `rokast update` installs the latest release: it downloads it, checks its signature and checksum,
  installs it beside the current one and checks it runs, rolling back by itself if not (`rokast update --rollback`
  to go back by hand). The app's update banner has an **Update** button and then **Restart rokast**; the tray line
  does the same. It refuses while you are mirroring. `.deb`/`.rpm` installs update through your package manager
  (it asks for your password; without a password prompt it prints the command to run). AUR and git installs are
  told how to update. `AUTO_UPDATE=1` in `rokast.conf` installs updates when the app starts (off by default).
- **Signed releases:** each release's `SHA256SUMS` is signed (`SHA256SUMS.sig`); `rokast update` only installs a
  release signed by the key in `config/release-signers`. Check one by hand with
  `ssh-keygen -Y verify -f config/release-signers -I rokast-release -n rokast-release -s SHA256SUMS.sig < SHA256SUMS`.
- `scripts/install` builds the supplicant before switching to the new version, so a failed build changes nothing.
- **Upgrading:** from 0.3.0 or older, update by hand once (download the release and run `scripts/install`, or install
  the new package); after that, `rokast update` does it.
- **Join reliability:** fixed the first connection after the TV sat idle often failing (stuck "Connecting", then
  "could not join"). The TV hides its group's name in its beacons and does not always answer a general search;
  rokast now asks for the group by name. If a start still fails before the picture appears, it starts over once
  by itself ("starting over once more").
- **Fedora package:** `rokast-X.Y.Z-1.x86_64.rpm` for Fedora 43+, attached to each release (`sudo dnf install
  ./rokast-*.rpm`). With Fedora's own ffmpeg (no libx264) rokast now falls back to the libopenh264 encoder.
- **Evidence for join problems:** a failed join attempt's details are kept in `~/.cache/rokast/join-failures/`
  (newest 5), and `rokast doctor --report` includes the latest, so a bug report can show what went wrong.
- **Wayland on GNOME tested:** a new CI job runs the Wayland capture through GNOME's real screen-sharing dialog
  (headless GNOME Shell 49, Fedora 43) and it works. KDE's dialog is exercised too, but its screen capture needs a GPU
  the CI machines lack, so KDE is still marked "needs a report".

## 0.3.0

- **Packages:** an Arch/Manjaro AUR package (`rokast`, and `rokast-git` for main) and a `.deb` for Debian 12+ /
  Ubuntu 22.04+, attached to each release. Both install to `/usr/lib/rokast` with the patched `wpa_supplicant`
  prebuilt, so there is nothing to compile; `rokast` is on your PATH and in the app menu.
- **Update notice:** once a day the desktop app checks for a newer release and shows a banner and a tray menu line
  linking to it. `rokast version --check` does the same from the terminal. Nothing is downloaded; `CHECK_UPDATES=0`
  turns it off. Packaged installs are told to update with their package manager.
- rokast has its own icon now.
- `rokast doctor` no longer crashes when Wi-Fi or wpa_supplicant is not available; it reports it.

## 0.2.0

- `scripts/install`: installs for your user into `~/.local/share/rokast/versions/<version>/` with a `current` link,
  puts `rokast` on your PATH and in the app menu, and keeps the previous version for `scripts/install --rollback`.
  `--uninstall` removes everything except your settings.
- Settings now live in `~/.config/rokast/rokast.conf` (`rokast config` prints the path, `ROKAST_CONFIG` overrides it).
- The patched `wpa_supplicant` now lives in `~/.local/share/rokast/supplicant/`, outside the install folder, and is only
  rebuilt when its patch changes. `rokast doctor` reports a supplicant built from an older patch.
- CI runs the tests, shell checks and desktop app build on every push.
- `rokast selftest`: captures and encodes 5 seconds to a file and checks it with ffprobe, no TV needed.
  `rokast doctor --report` adds system info and the selftest, for the new hardware report issue template.
- **X11 now mirrors one monitor**, the primary one by default, instead of the whole X screen (with two monitors
  that was both side by side, squeezed onto the TV). `MONITOR=HDMI-1` picks another; `rokast monitors` lists them,
  and the desktop app has a Monitor dropdown when there are two or more.
- Desktop app: **Start with my computer, in the tray** (off by default) adds a login autostart entry that starts in
  the tray. The window size and the Details pane state are remembered.
- Fixed: VAAPI encoding (Intel/AMD) failed: ffmpeg's h264_vaapi needs `constrained_baseline` and a numeric level.

### Upgrading from 0.1.0

1. Extract the new tarball anywhere and run `scripts/install` from it. It needs the same build packages as
   `scripts/build-supplicant` did, because it rebuilds the patched `wpa_supplicant` in its new location.
2. Run `rokast doctor`.

Your `config/rokast.conf` is moved to `~/.config/rokast/rokast.conf` (the old file is renamed `rokast.conf.moved`).
The hostap source checkout from the old folder is reused, so nothing is downloaded again. The app menu entry and
`~/.local/bin/rokast` now point at the new install. After that, the old rokast folder is no longer used and can be deleted.

## 0.1.0

First release.

- Native Miracast (Wi-Fi Display) from Linux to Roku TVs, with nothing installed on the TV: 1080p30 H.264 + AAC audio,
  NVENC / VAAPI / libx264 picked automatically.
- Joins the TV's Wi-Fi Direct group with a patched `wpa_supplicant` (`scripts/build-supplicant`) while your normal
  Wi-Fi connection, routes and DNS stay untouched; everything is torn down on exit.
- Only your own TV can be selected: a Wi-Fi Direct peer must match a Roku on your LAN by name and MAC.
- X11 and Wayland capture (xdg-desktop-portal ScreenCast + PipeWire via GStreamer; screen choice remembered).
- The TV shows this computer's name (configurable with `NAME` or in the app).
- Desktop app (GTK 4, Rust): pick TV, quality, bitrate and audio, live progress, log pane.
- System tray icon coloured by state, with Start/Stop, Show/Hide and Quit; `rokast ui --tray` starts hidden.
- `rokast list | start | name | doctor | ui | version`.

Release tarball: source plus a prebuilt `ui/target/release/rokast-ui` (x86_64, GTK 4.6+, glibc 2.35+), so the desktop
app installs without Rust. You still build the patched `wpa_supplicant` with `scripts/build-supplicant`.
