//! Screen capture -> H.264(+audio) -> RTP/MPEG-TS, parameterised by the negotiated WFD format
//!: monitor parsing, the encoder probe, the ffmpeg command line, starting it.
use crate::extend::{screen_size, xrandr};
use crate::proc;
use crate::pyfmt::repr;
use crate::wayland::{NodeSize, Reading};
use crate::wfd::Negotiated;
use crate::Env;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use std::task::Poll;
use std::time::{Duration, Instant};

/// Auto-detect order: NVIDIA, Intel/AMD (VAAPI), software; libopenh264 is the software encoder Fedora's
/// ffmpeg-free has.
pub const ENCODERS: [&str; 4] = ["h264_nvenc", "h264_vaapi", "libx264", "libopenh264"];
pub const BETTER_ENCODER: &str = "full ffmpeg (Fedora: RPM Fusion's ffmpeg) has libx264, sharper at the same bitrate";
pub const VAAPI_DEVICE: &str = "/dev/dri/renderD128";
/// QP when h264_vaapi cannot do CBR. The free Intel driver often only has CQP; 23 is a sharp screen picture.
pub const VAAPI_CQP_QP: u8 = 23;
/// Kernel UDP send buffer for the RTP socket. The default is ~200 KB, which at 4 Mbit/s is several hundred
/// milliseconds of video that stays queued when the 2.4 GHz link drains slower than the encoder writes.
pub const RTP_BUFFER_BYTES: u32 = 65_536;
/// ffmpeg's `-force_key_frames`: a keyframe whenever a second has passed since the last forced one; the second one
/// comes half a second after the first, for a TV still setting up when the stream began.
const KEYFRAME_EVERY: &str = "expr:if(isnan(prev_forced_t),1,gte(t,prev_forced_t+if(eq(n_forced,1),0.5,1)))";

/// `renderD128` style names from a `/dev/dri` listing -> full paths, in number order.
pub fn render_nodes<S: AsRef<str>>(names: &[S]) -> Vec<String> {
    let mut nums: Vec<u32> = names
        .iter()
        .filter_map(|n| n.as_ref().strip_prefix("renderD"))
        .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|d| d.parse().ok())
        .collect();
    nums.sort_unstable();
    nums.dedup();
    nums.into_iter().map(|n| format!("/dev/dri/renderD{n}")).collect()
}

/// The render nodes the h264_vaapi probe tries, in order (GitHub issue #20). VAAPI_DEVICE=auto (or empty): every
/// `/dev/dri/renderD*`, since the numbering is not fixed and on a dual-GPU laptop the NVIDIA card (no VA-API encode)
/// often holds renderD128 while the Intel/AMD GPU has renderD129; `VAAPI_DEVICE` when there are none. Anything
/// else is the one node to use.
pub fn vaapi_devices(setting: &str) -> Vec<String> {
    if !setting.is_empty() && setting != "auto" {
        return vec![setting.to_string()];
    }
    let names: Vec<String> = std::fs::read_dir("/dev/dri")
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    let nodes = render_nodes(&names);
    if nodes.is_empty() {
        vec![VAAPI_DEVICE.to_string()]
    } else {
        nodes
    }
}

/// CBR is what the stream asks for. CQP is the h264_vaapi fallback when the driver rejects CBR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RateControl {
    #[default]
    Cbr,
    Cqp,
}

/// The encoder `start` will actually run, after a probe that encodes a few frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderChoice {
    pub name: String,
    pub rc: RateControl,
    /// Set when this is not what was asked for (VAAPI CBR unavailable, or VAAPI failed and a software encoder is used).
    pub note: Option<String>,
    /// h264_vaapi: the render node the probe encoded on (goes to `Opts::vaapi_device`).
    pub device: Option<String>,
}

impl EncoderChoice {
    /// `h264_vaapi CBR` / `h264_vaapi CQP`, or the bare name for the others.
    pub fn label(&self) -> String {
        if self.name == "h264_vaapi" {
            let rc = match self.rc {
                RateControl::Cbr => "CBR",
                RateControl::Cqp => "CQP",
            };
            format!("{} {rc}", self.name)
        } else {
            self.name.clone()
        }
    }

    /// `label()`, plus ` on /dev/dri/renderDNNN` for h264_vaapi (doctor and start say which GPU it is).
    pub fn describe(&self) -> String {
        match &self.device {
            Some(d) => format!("{} on {d}", self.label()),
            None => self.label(),
        }
    }
}

/// What one probe encode did. `error` is ffmpeg's last line when it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub ok: bool,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Monitor {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
}

/// One `xrandr --listmonitors` line: ` 1: +*HDMI-1 2560/597x1440/336+1920+0  HDMI-1`.
fn parse_monitor_line(ln: &str) -> Option<Monitor> {
    let rest = ln.trim_start();
    let (idx, rest) = rest.split_once(':')?;
    if idx.is_empty() || !idx.bytes().all(|b| b.is_ascii_digit()) || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let flags_len = rest.find(|c| c != '+' && c != '*').unwrap_or(rest.len());
    let (flags, rest) = rest.split_at(flags_len);
    let (name, rest) = rest.split_once(char::is_whitespace)?;
    let geo = rest.split_whitespace().next()?;
    let num =
        |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<i64>().ok()).flatten();
    // W/mmW x H/mmH + X + Y
    let (w, rest) = geo.split_once('/')?;
    let (_mmw, rest) = rest.split_once('x')?;
    let (h, rest) = rest.split_once('/')?;
    let mut parts = rest.splitn(3, '+');
    let _mmh = num(parts.next()?)?;
    let x = parts.next()?;
    let y_full = parts.next()?;
    let y_len = y_full.find(|c: char| !c.is_ascii_digit()).unwrap_or(y_full.len());
    Some(Monitor {
        name: name.to_string(),
        width: num(w)? as u32,
        height: num(h)? as u32,
        x: num(x)? as i32,
        y: num(&y_full[..y_len])? as i32,
        primary: flags.contains('*'),
    })
}

/// `xrandr --listmonitors` -> monitors.
pub fn parse_monitors(xrandr_output: &str) -> Vec<Monitor> {
    xrandr_output.lines().filter_map(parse_monitor_line).collect()
}

/// The monitor to capture. `name` empty = the primary one (else the first). None when xrandr listed no monitors
/// (capture the whole X screen). Unknown name -> error naming the choices.
pub fn monitor_geometry(xrandr_output: &str, name: &str) -> Result<Option<Monitor>, String> {
    let mons = parse_monitors(xrandr_output);
    if mons.is_empty() {
        return Ok(None);
    }
    if name.is_empty() {
        return Ok(Some(mons.iter().find(|m| m.primary).unwrap_or(&mons[0]).clone()));
    }
    if let Some(m) = mons.iter().find(|m| m.name == name) {
        return Ok(Some(m.clone()));
    }
    let names: Vec<&str> = mons.iter().map(|m| m.name.as_str()).collect();
    Err(format!("MONITOR={} not found; monitors: {}", repr(name), names.join(", ")))
}

/// `g` cut to the X `screen`. With fractional scaling xrandr can list a monitor a pixel larger than the screen it is on
/// (#72: 1229x692 on 1228x691), and x11grab refuses an area that reaches outside. Unknown size, or a monitor that is
/// not on the screen at all: `g` as it is. An odd size is fine: ffmpeg scales it to the TV's.
pub fn clamp(g: Monitor, screen: Option<(u32, u32)>) -> Monitor {
    let Some((sw, sh)) = screen else { return g };
    match (sw.saturating_sub(g.x as u32), sh.saturating_sub(g.y as u32)) {
        (0, _) | (_, 0) => g,
        (w, h) => Monitor { width: g.width.min(w), height: g.height.min(h), ..g },
    }
}

/// The area to capture: `g` cut to the X screen's size now. Call it last, after SCREEN=extend and FIT changed things.
pub fn on_screen(g: Option<Monitor>, display: &str, env: &Env) -> Option<Monitor> {
    let g = g?;
    let size = xrandr(display, env, &["--current"]).ok().and_then(|q| screen_size(&q));
    Some(clamp(g, size))
}

/// ffmpeg arguments that test whether `encoder` really encodes here (being listed doesn't mean the GPU is there).
pub fn probe_args(encoder: &str) -> Vec<String> {
    let mut a: Vec<&str> = Vec::new();
    if encoder == "h264_vaapi" {
        a.extend(["-vaapi_device", VAAPI_DEVICE]);
    }
    a.extend(["-f", "lavfi", "-i", "testsrc2=s=640x360:d=0.2"]);
    if encoder == "h264_vaapi" {
        a.extend(["-vf", "format=nv12,hwupload"]);
    }
    a.extend(["-c:v", encoder]);
    a.into_iter().map(String::from).collect()
}

/// h264_vaapi opened with the rate control rokast will actually use, encoding a handful of frames.
/// The plain `probe_args` encode lets the driver pick a mode, so a driver that only has CQP still "works" and then
/// the real stream fails on `-rc_mode CBR`. `device` is the render node to try.
pub fn vaapi_probe_args(rc: RateControl, device: &str) -> Vec<String> {
    let qp = VAAPI_CQP_QP.to_string();
    let mut a = vec![
        "-vaapi_device",
        device,
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=640x360:r=30",
        "-vf",
        "format=nv12,hwupload",
        "-c:v",
        "h264_vaapi",
        "-bf",
        "0",
        "-async_depth",
        "1",
        "-frames:v",
        "5",
    ];
    match rc {
        RateControl::Cbr => a.extend(["-rc_mode", "CBR", "-b:v", "1M", "-maxrate", "1M", "-bufsize", "1M"]),
        RateControl::Cqp => a.extend(["-rc_mode", "CQP", "-qp", qp.as_str()]),
    }
    a.into_iter().map(String::from).collect()
}

fn last_ffmpeg_line(stderr: &str) -> String {
    let line =
        stderr.lines().map(str::trim).rfind(|l| !l.is_empty() && !l.starts_with("frame=")).unwrap_or("encode failed");
    line.chars().take(240).collect()
}

/// What to install for h264_vaapi CBR on an Intel GPU, and on an AMD one.
const INTEL_ADVICE: &str = "The free Intel VA-API driver often supports only CQP; \
    install the non-free intel-media-driver (Debian/Ubuntu package intel-media-va-driver-non-free) for CBR.";
const AMD_ADVICE: &str = "Some distros build Mesa without H.264 encoding for AMD: on Fedora install \
    mesa-va-drivers-freeworld from RPM Fusion (Debian/Ubuntu: mesa-va-drivers).";

/// The advice for the GPU whose PCI vendor id (as sysfs writes it) is `vendor`; Intel's when it can't be told.
fn advice_for(vendor: &str) -> &'static str {
    if vendor.trim() == "0x1002" {
        AMD_ADVICE
    } else {
        INTEL_ADVICE
    }
}

/// The VA-API advice for the GPU behind `device` (/dev/dri/renderD128).
pub fn vaapi_advice(device: &str) -> &'static str {
    let node = device.rsplit('/').next().unwrap_or_default();
    advice_for(&std::fs::read_to_string(format!("/sys/class/drm/{node}/device/vendor")).unwrap_or_default())
}

/// Shown when CBR cannot be used. Names the non-free Intel driver: the free one reports CQP only on UHD 620.
pub fn vaapi_cbr_note(cbr_error: &str, using: &str) -> String {
    let err = if cbr_error.is_empty() { "encode failed" } else { cbr_error };
    format!("h264_vaapi CBR encode failed ({err}). {INTEL_ADVICE} {using}")
}

/// `wanted` is `auto` (or empty) or one of ENCODERS; any other name is an error. `probe(encoder, rc, device)` encodes a
/// few frames (`device` is "" except for h264_vaapi). h264_vaapi is tried with CBR (what the stream uses) on each of
/// `devices` (the render nodes, see `vaapi_devices`), then with CQP on each: CBR on a second GPU beats CQP on the first.
/// A VAAPI failure falls through to libx264, then libopenh264.
pub fn choose_encoder(
    wanted: &str,
    devices: &[String],
    mut probe: impl FnMut(&str, RateControl, &str) -> Probe,
) -> Result<EncoderChoice, String> {
    let wanted = if wanted.is_empty() { "auto" } else { wanted };
    if wanted != "auto" && !ENCODERS.contains(&wanted) {
        return Err(format!("ENCODER must be auto or one of {} (got {})", ENCODERS.join(", "), repr(wanted)));
    }
    if wanted != "auto" && wanted != "h264_vaapi" {
        return Ok(EncoderChoice { name: wanted.into(), rc: RateControl::Cbr, note: None, device: None });
    }
    let fallback = [VAAPI_DEVICE.to_string()];
    let devices = if devices.is_empty() { &fallback[..] } else { devices };
    // One node: ffmpeg's error as it was. Several: each one's, named, so a report shows what every GPU said.
    let tag = |dev: &str, err: String| if devices.len() > 1 { format!("{dev}: {err}") } else { err };
    let order: &[&str] = if wanted == "auto" { &ENCODERS } else { &["h264_vaapi", "libx264", "libopenh264"] };
    let mut cbr_err: Option<String> = None;
    let mut cqp_err: Option<String> = None;
    for enc in order {
        if *enc == "h264_vaapi" {
            let mut cbr_errs = Vec::new();
            for dev in devices {
                let cbr = probe(enc, RateControl::Cbr, dev);
                if cbr.ok {
                    let device = Some(dev.clone());
                    return Ok(EncoderChoice { name: (*enc).into(), rc: RateControl::Cbr, note: None, device });
                }
                cbr_errs.push((dev, cbr.error));
            }
            cbr_err = Some(cbr_errs.iter().map(|(d, e)| tag(d, e.clone())).collect::<Vec<_>>().join("; "));
            let mut cqp_errs = Vec::new();
            for dev in devices {
                let cqp = probe(enc, RateControl::Cqp, dev);
                if cqp.ok {
                    // the note quotes this node's CBR error: the one that explains why it runs CQP
                    let why = cbr_errs.iter().find(|(d, _)| *d == dev).map(|(_, e)| e.as_str()).unwrap_or("");
                    let using = format!("Using h264_vaapi with CQP (qp {VAAPI_CQP_QP}).");
                    return Ok(EncoderChoice {
                        name: (*enc).into(),
                        rc: RateControl::Cqp,
                        note: Some(vaapi_cbr_note(why, &using)),
                        device: Some(dev.clone()),
                    });
                }
                cqp_errs.push(tag(dev, cqp.error));
            }
            cqp_err = Some(cqp_errs.join("; "));
            continue;
        }
        if probe(enc, RateControl::Cbr, "").ok {
            let note = match (&cbr_err, &cqp_err) {
                (Some(cbr), Some(cqp)) => Some(vaapi_cbr_note(cbr, &format!("CQP also failed ({cqp}). Using {enc}."))),
                _ => None,
            };
            return Ok(EncoderChoice { name: (*enc).into(), rc: RateControl::Cbr, note, device: None });
        }
    }
    match (cbr_err, cqp_err) {
        (Some(cbr), Some(cqp)) => Err(vaapi_cbr_note(
            &cbr,
            &format!("CQP also failed ({cqp}). No software H.264 encoder worked either (install ffmpeg with libx264; Fedora: ffmpeg from RPM Fusion)."),
        )),
        _ => Err("no working H.264 encoder (install ffmpeg with libx264; Fedora: ffmpeg from RPM Fusion)".into()),
    }
}

/// The default sink's monitor, the sound to send (None without PulseAudio/PipeWire-pulse).
pub fn default_monitor() -> Option<String> {
    let o = proc::run(&["pactl", "get-default-sink"], &[], Duration::from_secs(10)).filter(proc::Output::ok)?;
    let sink = o.stdout.trim();
    (!sink.is_empty()).then(|| format!("{sink}.monitor"))
}

fn home(env: &Env) -> String {
    env.get("HOME").cloned().unwrap_or_default()
}

/// The session's X cookie file: $XAUTHORITY (display managers like SDDM put it in /tmp/xauth_*), else ~/.Xauthority.
pub fn xauthority(env: &Env) -> String {
    env.get("XAUTHORITY").filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| format!("{}/.Xauthority", home(env)))
}

/// `xrandr --listmonitors` output for `display` ("" if xrandr is missing or fails).
pub fn x11_monitors(display: &str, env: &Env) -> String {
    let xauth = xauthority(env);
    let envs = [("DISPLAY", display), ("XAUTHORITY", xauth.as_str())];
    proc::run(&["xrandr", "--listmonitors"], &envs, Duration::from_secs(10)).map(|o| o.stdout).unwrap_or_default()
}

fn run_probe(encoder: &str, rc: RateControl, device: &str) -> Probe {
    let owned = if encoder == "h264_vaapi" { vaapi_probe_args(rc, device) } else { probe_args(encoder) };
    let mut argv = vec!["ffmpeg", "-hide_banner", "-loglevel", "error"];
    argv.extend(owned.iter().map(String::as_str));
    argv.extend(["-f", "null", "-"]);
    match proc::run(&argv, &[], Duration::from_secs(30)) {
        Some(o) if o.ok() => Probe { ok: true, error: String::new() },
        Some(o) => Probe { ok: false, error: last_ffmpeg_line(&o.stderr) },
        None => Probe { ok: false, error: "ffmpeg did not finish".into() },
    }
}

/// `wanted` itself, or for "auto" the first encoder that actually encodes here.
/// h264_vaapi is only chosen after a few frames encode with CBR (the mode the stream uses). If the driver
/// rejects CBR, CQP is tried, then libx264. `note` says which, and names the non-free Intel driver.
/// `vaapi_device` is the VAAPI_DEVICE setting: `auto` tries every render node (see `vaapi_devices`).
pub fn pick_encoder(wanted: &str, vaapi_device: &str) -> Result<EncoderChoice, String> {
    let devices = if matches!(wanted, "" | "auto" | "h264_vaapi") { vaapi_devices(vaapi_device) } else { Vec::new() };
    let advice = vaapi_advice(devices.first().map_or(VAAPI_DEVICE, String::as_str));
    let fix = |note: String| note.replace(INTEL_ADVICE, advice);
    choose_encoder(wanted, &devices, run_probe).map(|c| EncoderChoice { note: c.note.map(fix), ..c }).map_err(fix)
}

/// Milliseconds as ffmpeg expression seconds (`0.150`).
fn secs(ms: i32) -> String {
    format!("{:.3}", f64::from(ms) / 1000.0)
}

/// The error when ffmpeg exits while the TV is playing (X11). The session joins the TV again (session.rs).
pub fn ffmpeg_lost(status: &str) -> String {
    format!("ffmpeg stopped ({status}): nothing was being sent to the TV")
}

/// ffmpeg, optionally fed by a GStreamer PipeWire capture (the Wayland path).
pub struct Pipeline {
    pub procs: Vec<Child>,
}

impl Pipeline {
    /// ffmpeg, the last process.
    pub fn ffmpeg(&mut self) -> &mut Child {
        self.procs.last_mut().expect("a pipeline has ffmpeg")
    }

    /// Which process ended by itself, and how; None while all of them run. One takes the other with it through the
    /// pipe (gst's end is ffmpeg's end of input, ffmpeg's end is gst's SIGPIPE) and either can be seen first: the
    /// other one gets a moment, so that the cause is named.
    pub fn ended(&mut self) -> Option<String> {
        const MOMENT: Duration = Duration::from_secs(1);
        let mut ffmpeg = self.ffmpeg().try_wait().ok().flatten();
        if self.procs.len() > 1 {
            let mut gst = self.procs[0].try_wait().ok().flatten();
            if gst.is_none() && ffmpeg.is_some() {
                gst = proc::wait_for(&mut self.procs[0], MOMENT);
            }
            if let Some(st) = gst {
                let hint = match st.signal() {
                    Some(libc::SIGPIPE) => {
                        ffmpeg = ffmpeg.or_else(|| proc::wait_for(self.ffmpeg(), MOMENT));
                        ""
                    }
                    // the abort G_DEBUG=fatal-criticals asks for
                    Some(libc::SIGTRAP | libc::SIGABRT) => "; did the shared window change size?",
                    _ => "",
                };
                if st.signal() != Some(libc::SIGPIPE) || ffmpeg.is_none() {
                    return Some(format!("GStreamer stopped ({st}){hint}"));
                }
            }
        }
        ffmpeg.map(|f| format!("ffmpeg stopped ({f})"))
    }

    /// SIGTERM each, ffmpeg first, then SIGKILL what is left after `grace`.
    pub fn terminate(&mut self, grace: Duration) {
        for p in self.procs.iter_mut().rev() {
            proc::terminate(p, grace);
        }
    }
}

/// A pipeline that is dropped, or replaced, takes its processes with it: ffmpeg left running goes on capturing the
/// screen and sending it, also after rokast has exited.
impl Drop for Pipeline {
    fn drop(&mut self) {
        self.terminate(Duration::from_secs(5));
    }
}

/// Times a Wayland capture that ends by itself is started again within RESTART_WINDOW. A source that dies at once must
/// not loop, so after these the session joins the TV again.
pub const MAX_RESTARTS: usize = 8;
pub const RESTART_WINDOW: Duration = Duration::from_secs(60);

/// The times of the last restarts, to count them against MAX_RESTARTS.
#[derive(Default)]
struct Restarts(Vec<Instant>);

impl Restarts {
    /// Counts one restart at `now`; false when that is one too many.
    fn allow(&mut self, now: Instant) -> bool {
        self.0.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
        let ok = self.0.len() < MAX_RESTARTS;
        if ok {
            self.0.push(now);
        }
        ok
    }
}

/// How often the size of the shared stream is read.
const SIZE_EVERY: Duration = Duration::from_millis(400);

/// Tells when the capture has to be started again for the size of the shared stream. A new size counts when two readings
/// agree on it, with no other size between them (a resize animation passes through many sizes). The known size counts
/// again after one reading of another: gst can have stopped at that one. A reading without an answer changes nothing.
#[derive(Default)]
struct SizeWatch {
    current: Option<(u32, u32)>, // None: the next reading is it
    pending: Option<(u32, u32)>,
}

impl SizeWatch {
    /// One reading; the new size when the capture has to be started again for it. No reading changes nothing.
    fn changed(&mut self, now: Option<(u32, u32)>) -> Option<(u32, u32)> {
        let now = now?;
        let current = *self.current.get_or_insert(now);
        if now == current {
            return self.pending.take().map(|_| now);
        } else if self.pending.replace(now) == Some(now) {
            *self = SizeWatch { current: Some(now), pending: None };
            return Some(now);
        }
        None
    }
}

/// A capture that ended by itself and waits for the size to settle before it is started again.
struct Ended {
    why: String,
    size: Option<(u32, u32)>, // the last reading
    reads: u32,
}

/// The capture of a live session: the running pipeline and what it takes to start it again (`cmd`: see `resumed`).
pub struct Capture {
    pipeline: Pipeline,
    cmd: Vec<String>,
    display: String,
    env: Env,
    feeder: Option<(Vec<String>, i32)>, // Wayland: gst argv and the PipeWire fd it reads
    restarts: Restarts,
    read_size: Box<dyn FnMut() -> Reading>, // of the shared stream
    reading: bool,                          // `read_size` has not answered yet
    size: SizeWatch,
    size_read: Instant,
    ended: Option<Ended>,
}

impl Capture {
    /// The ffmpeg that runs now (another one after a restart).
    pub fn ffmpeg_pid(&mut self) -> u32 {
        self.pipeline.ffmpeg().id()
    }

    /// `node` is the portal's PipeWire node, watched for a new size (None on X11).
    pub fn start(
        cmd: Vec<String>,
        display: &str,
        env: &Env,
        feeder: Option<(Vec<String>, i32)>,
        node: Option<u32>,
    ) -> std::io::Result<Self> {
        let pipeline = start(&cmd, display, env, feeder.as_ref().map(|(argv, fd)| (argv.as_slice(), *fd)))?;
        let cmd = resumed(cmd);
        let mut node = node.map(NodeSize::new);
        Ok(Capture {
            pipeline,
            cmd,
            display: display.into(),
            env: env.clone(),
            feeder,
            restarts: Restarts::default(),
            read_size: Box::new(move || node.as_mut().map_or(Poll::Ready(None), |n| n.poll())),
            reading: false,
            size: SizeWatch::default(),
            size_read: Instant::now(),
            ended: None,
        })
    }

    /// Why the capture has to be started again now; None: not, or not yet. Reads the size of the shared stream and never
    /// waits for the answer.
    ///
    /// The capture may have ended by itself because the shared window is changing its size right now. A new gst that
    /// starts in the middle of that can get no picture at all, so two readings have to agree first (not for ever, and
    /// not when there is no answer). They can agree on a size from the middle of the change, because the stream follows
    /// the window only while something reads it. So the known size is forgotten: the first reading after the new start is
    /// not a reason for a second one.
    fn due(&mut self) -> Option<String> {
        if !self.reading {
            let at_once = self.ended.as_ref().is_some_and(|e| e.reads == 0);
            if !at_once && self.size_read.elapsed() < SIZE_EVERY {
                return None;
            }
            self.size_read = Instant::now();
        }
        let Poll::Ready(size) = (self.read_size)() else {
            self.reading = true;
            return None;
        };
        self.reading = false;
        let Some(e) = &mut self.ended else {
            return self.size.changed(size).map(|(w, h)| format!("the shared window is now {w}x{h}"));
        };
        e.reads += 1;
        if size.is_some() && size != e.size && e.reads < 6 {
            e.size = size;
            return None;
        }
        self.size = SizeWatch::default();
        self.ended.take().map(|e| e.why)
    }

    /// Call often while the TV plays. When a Wayland capture ended by itself or the shared window changed size (gst
    /// keeps running then, but may send nothing new), gst and ffmpeg are started again (the
    /// RTSP session and the Wi-Fi Direct link stay up) and the reason is returned. An Err means the stream is lost
    /// and the session has to join the TV again: ffmpeg ended on X11, the capture keeps ending, or it won't start.
    pub fn check(&mut self) -> Result<Option<String>, String> {
        if self.feeder.is_none() {
            return match self.pipeline.ffmpeg().try_wait() {
                Ok(Some(st)) => Err(ffmpeg_lost(&st.to_string())),
                _ => Ok(None),
            };
        }
        if self.ended.is_none() {
            if let Some(why) = self.pipeline.ended() {
                if !self.restarts.allow(Instant::now()) {
                    let secs = RESTART_WINDOW.as_secs();
                    return Err(format!(
                        "the screen capture keeps ending ({MAX_RESTARTS} restarts in {secs} s): {why}"
                    ));
                }
                self.ended = Some(Ended { why, size: None, reads: 0 });
            }
        }
        // a new size is not counted as a restart: the window can be resized as often as one likes
        let Some(why) = self.due() else { return Ok(None) };
        self.pipeline.terminate(Duration::from_millis(500)); // the other one; frees the RTP port
        let feeder = self.feeder.as_ref().map(|(argv, fd)| (argv.as_slice(), *fd));
        self.pipeline = start(&self.cmd, &self.display, &self.env, feeder)
            .map_err(|e| format!("could not start the screen capture again: {e} ({why})"))?;
        self.size_read = Instant::now();
        Ok(Some(why))
    }
}

fn watch_ffmpeg(child: &mut Child, env: &Env) {
    if crate::timing::enabled(env) {
        crate::timing::spawn_watch(None::<std::process::ChildStderr>, child.stderr.take(), -1);
    } else if let Some(err) = child.stderr.take() {
        crate::sessionlog::follow("ffmpeg", err);
    }
}

/// Start ffmpeg; with `feeder` (gst argv and the PipeWire fd it reads) gst's stdout becomes ffmpeg's stdin.
/// `ROKAST_TIMING=1` captures both stderrs and the bytes waiting in the pipe (see `timing`).
pub fn start(cmd: &[String], display: &str, env: &Env, feeder: Option<(&[String], i32)>) -> std::io::Result<Pipeline> {
    let timing = crate::timing::enabled(env);
    let xauth = xauthority(env);
    let mut ff = Command::new(&cmd[0]);
    ff.args(&cmd[1..]).env("DISPLAY", display).env("XAUTHORITY", xauth);
    proc::end_with_us(&mut ff);
    ff.stderr(Stdio::piped()); // passed on and kept in the session log (timing reads it itself)
    let Some((gst_argv, fd)) = feeder else {
        let mut child = ff.spawn()?;
        watch_ffmpeg(&mut child, env);
        return Ok(Pipeline { procs: vec![child] });
    };
    let mut gst = Command::new(&gst_argv[0]);
    // pipewiresrc can keep the old frame size when the shared window shrinks, and log "gst_video_frame_map_id: assertion
    // 'info->width <= meta->width' failed" for every frame from then on (GitHub issue #22). Fatal criticals end gst at
    // the first one, and Capture::check starts a new one, which takes the new size. Not every change of size gives a
    // critical, so `check` also watches the size itself.
    gst.args(&gst_argv[1..]).stdout(Stdio::piped()).env("G_DEBUG", "fatal-criticals");
    proc::end_with_us(&mut gst);
    if timing {
        gst.stderr(Stdio::piped());
        for (k, v) in crate::timing::gst_env() {
            gst.env(k, v);
        }
    }
    // SAFETY: only fcntl and setrlimit between fork and exec (async-signal-safe): keep the portal's fd open in gst
    // (pass_fds); -1: no fd (Muffin).
    unsafe {
        gst.pre_exec(move || {
            if fd >= 0 && libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // no core dump for the abort asked for above (never fatal). Linux ignores a limit of 0 when core_pattern is a
            // pipe (systemd-coredump, apport) and runs that program all the same; 1 byte stops it, and is too small for
            // a core file as well.
            let bytes = if cfg!(target_os = "linux") { 1 } else { 0 };
            let none = libc::rlimit { rlim_cur: bytes, rlim_max: bytes };
            libc::setrlimit(libc::RLIMIT_CORE, &none);
            Ok(())
        });
    }
    let mut g = gst.spawn()?;
    let out = g.stdout.take().expect("piped"); // ffmpeg owns the read end; gst gets SIGPIPE if ffmpeg dies
                                               // a frame is megabytes and a pipe holds 64 kB by default: the most an unprivileged pipe may be (never fatal)
                                               // SAFETY: fcntl on a pipe fd this process owns.
    let raw = std::os::fd::AsRawFd::as_raw_fd(&out);
    #[cfg(not(target_os = "freebsd"))] // there a pipe grows by itself and has no size to ask for
    unsafe {
        libc::fcntl(raw, libc::F_SETPIPE_SZ, 1 << 20);
    }
    let probe = if timing { crate::timing::dup_cloexec(raw) } else { -1 };
    match ff.stdin(Stdio::from(out)).spawn() {
        Ok(mut f) => {
            if timing {
                let gst_err = g.stderr.take();
                let ff_err = f.stderr.take();
                crate::timing::spawn_watch(gst_err, ff_err, probe);
            } else {
                watch_ffmpeg(&mut f, env);
            }
            Ok(Pipeline { procs: vec![g, f] })
        }
        Err(e) => {
            if probe >= 0 {
                // SAFETY: close of a dup this process still owns; spawn failed before the watch thread took it.
                unsafe { libc::close(probe) };
            }
            proc::terminate(&mut g, Duration::from_secs(1));
            Err(e)
        }
    }
}

/// Where the frames come from and where the stream goes.
#[derive(Debug, Clone)]
pub struct Opts {
    pub display: String,
    pub encoder: String,
    pub bitrate: String,
    pub audio: bool,
    pub monitor: Option<String>, // pulse source for the sound
    pub audio_delay_ms: i32,     // AUDIO_DELAY: negative plays the sound earlier
    pub source: String,          // "x11" | "raw" (I420 frames on stdin: the Wayland path)
    pub old_ffmpeg: bool,        // ffmpeg before 5.1: no -fps_mode, use -vsync (see has_fps_mode)
    pub drops_sound: bool,       // leave out the first packets of the sound (SKIP_FIRST_SOUND, see drops_sound)
    pub input_queue: bool,       // ffmpeg takes -thread_queue_size on an input (not 9.1: see input_queue_ok)
    pub out: Option<String>,     // MPEG-TS file instead of RTP (selftest)
    pub seconds: Option<u32>,
    pub geometry: Option<Monitor>, // x11grab only that monitor
    pub rc: RateControl,           // h264_vaapi: CBR, or CQP when the driver has no CBR
    pub vaapi_device: String,      // h264_vaapi: the render node pick_encoder found (EncoderChoice::device)
    pub timing: bool,              // ROKAST_TIMING: -debug_ts so the watch thread can stamp stages
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            display: ":0".into(),
            encoder: "h264_nvenc".into(),
            bitrate: "12M".into(),
            audio: true,
            monitor: None,
            audio_delay_ms: 0,
            source: "x11".into(),
            old_ffmpeg: false,
            drops_sound: false,
            input_queue: true,
            out: None,
            seconds: None,
            geometry: None,
            rc: RateControl::Cbr,
            vaapi_device: VAAPI_DEVICE.into(),
            timing: false,
        }
    }
}

/// Does this ffmpeg know `-fps_mode`? It came with ffmpeg 5.1; before that the option is `-vsync` (Ubuntu 22.04 has 4.4).
/// Asked of ffmpeg itself rather than read off its version number, which distributions patch. Unknown (ffmpeg won't
/// run) counts as yes: the start then fails on ffmpeg itself, with its own message.
pub fn has_fps_mode() -> bool {
    let help = proc::run(&["ffmpeg", "-hide_banner", "-h", "full"], &[], Duration::from_secs(20));
    help.is_none_or(|o| help_has_option(&o.stdout, "fps_mode"))
}

/// Does this ffmpeg take `-thread_queue_size` on an input? ffmpeg 9.1 refuses it there and exits (GitHub issue #8),
/// though `-h full` still lists it (as a muxer option), so a tiny run decides. Anything but a clean run counts as
/// no: the option only shortens a queue, and leaving it out never stops the stream.
pub fn input_queue_ok() -> bool {
    let argv = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-thread_queue_size", "2", "-f", "lavfi"];
    let rest = ["-i", "nullsrc=s=16x16:d=0.1", "-frames:v", "1", "-f", "null", "-"];
    let all: Vec<&str> = argv.iter().chain(rest.iter()).copied().collect();
    proc::run(&all, &[], Duration::from_secs(20)).is_some_and(|o| o.ok())
}

/// The start of the output for ffmpeg's `tee` with one output, which leaves out the first `frames` packets of the sound.
/// They go after ffmpeg has put picture and sound in order, so that each picture still leaves in its turn; a filter
/// before that (`-bsf:a`) holds the first pictures back, and they leave all at once. Here the smallest
/// `max_interleave_delta` is safe, because the packets are in order already.
fn without_first_sound(frames: u32, format: &str) -> String {
    let rest = "max_interleave_delta=1:max_delay=0:flush_packets=1";
    format!("[f={format}:bsfs/a=noise=drop=not(floor(n/{frames})):{rest}]")
}

/// Can this ffmpeg leave out the first packets of the sound (`build_cmd`)? The filter's `drop` came with ffmpeg 5.0
/// (Ubuntu 22.04 has 4.4), and a build may lack the filter or `tee`, so a tiny run decides. Anything but a clean run
/// counts as no: the sound then begins where it always did.
pub fn drops_sound() -> bool {
    let argv = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", "anullsrc"];
    let out = without_first_sound(1, "null") + "-";
    let rest = ["-t", "0.1", "-map", "0:a", "-c:a", "aac", "-f", "tee", &out];
    let all: Vec<&str> = argv.iter().chain(rest.iter()).copied().collect();
    proc::run(&all, &[], Duration::from_secs(20)).is_some_and(|o| o.ok())
}

/// `cmd` for a stream that goes on in the same TV session (PLAY after a PAUSE, a capture that is started again): the
/// TV shows a picture already, so nothing of the sound is left out.
pub fn resumed(mut cmd: Vec<String>) -> Vec<String> {
    if let Some(i) = cmd.iter().position(|a| a == "tee") {
        cmd[i] = "rtp_mpegts".into();
        cmd[i + 1] = cmd[i + 1].split(']').next_back().unwrap_or_default().into();
    }
    cmd
}

fn help_has_option(help: &str, name: &str) -> bool {
    help.lines().any(|l| l.trim_start().strip_prefix('-').is_some_and(|r| r.starts_with(name)))
}

/// FPS: "tv" (empty too: the negotiated rate) -> None, or "60" -> Some(60).
pub fn parse_fps(value: &str) -> Result<Option<u32>, String> {
    match value.trim() {
        "" | "tv" => Ok(None),
        "60" => Ok(Some(60)),
        other => Err(format!("FPS must be tv or 60 (got {})", crate::pyfmt::repr(other))),
    }
}

/// FPS=60: encode at `fps` whatever was negotiated (the TVs offer HD at 30 at most, but play 60), with the H.264
/// level raised to what the size needs at that rate (macroblocks per second, H.264 table A-1): 1080p60 4.2, 720p60 3.2.
/// nvenc refuses a level that is too low. Unchanged when the negotiated rate is already that high.
pub fn smooth(n: &Negotiated, fps: u32) -> Negotiated {
    if n.fps >= fps {
        return n.clone();
    }
    const LEVELS: [(&str, u64); 5] =
        [("3.1", 108_000), ("3.2", 216_000), ("4.0", 245_760), ("4.1", 245_760), ("4.2", 522_240)];
    let mbps = u64::from(n.width.div_ceil(16) * n.height.div_ceil(16)) * u64::from(fps);
    let level = LEVELS.iter().find(|(l, max)| *l >= n.level.as_str() && *max >= mbps).map_or("4.2", |(l, _)| l);
    Negotiated { fps, level: level.into(), ..n.clone() }
}

fn level_flag(level: &str) -> &str {
    match level {
        "3.1" | "3.2" | "4.0" | "4.1" | "4.2" => level,
        _ => "4.0",
    }
}

/// Negotiated + target -> ffmpeg argv.
pub fn build_cmd(n: &Negotiated, sink_ip: Option<&str>, server_port: Option<u16>, o: &Opts) -> Vec<String> {
    // A keyframe every second of time, not every `fps` pictures: a still screen sends fewer of those, and nothing
    // here can ask a running ffmpeg for one when the TV asks. -g is only the backstop behind it.
    let gop = (n.fps * 2).to_string(); // 1s GOP, and no B-frames below: a shorter GOP does not cut steady-state delay
                                       // (the decoder shows each frame as it arrives) and spends bits on a weak link
    let display = o.display.split('.').next().unwrap_or(""); // ":0.0" (inherited $DISPLAY) -> ":0"
    let vaapi = o.encoder == "h264_vaapi";
    let mut cmd: Vec<String> = Vec::new();
    let mut add = |items: &[&str]| cmd.extend(items.iter().map(|s| s.to_string()));
    // -flags low_delay here applies to the input. The encoder gets its own copy further down: that is the one
    // that sets the H.264 low-delay constraint. -debug_ts is info-level, so timing raises the log level to match.
    let loglevel = if o.timing { "info" } else { "warning" };
    add(&["ffmpeg", "-hide_banner", "-loglevel", loglevel, "-nostdin", "-fflags", "nobuffer", "-flags", "low_delay"]);
    if o.timing {
        add(&["-debug_ts"]);
    }
    if vaapi {
        add(&["-vaapi_device", &o.vaapi_device]);
    }
    // Don't let the demuxer queue the default 8 frames (~266 ms at 30 fps) ahead of the encoder, and don't spend
    // the default 5 s analyzeduration on a live source whose format is already given.
    add(&["-probesize", "32", "-analyzeduration", "0"]);
    if o.input_queue {
        add(&["-thread_queue_size", "2"]);
    }
    let (w, h, fps) = (n.width, n.height, n.fps.to_string());
    if o.source == "raw" {
        // frames come as the screen updates (wayland.rs): stamp each on arrival
        add(&["-use_wallclock_as_timestamps", "1"]);
        add(&["-f", "rawvideo", "-pix_fmt", "yuv420p", "-video_size", &format!("{w}x{h}")]);
        add(&["-framerate", &fps, "-i", "pipe:0"]);
    } else {
        add(&["-f", "x11grab", "-framerate", &fps, "-draw_mouse", "1"]);
        let (x, y) = o.geometry.as_ref().map(|g| (g.x, g.y)).unwrap_or((0, 0));
        if let Some(g) = &o.geometry {
            add(&["-video_size", &format!("{}x{}", g.width, g.height)]);
        }
        add(&["-i", &format!("{display}.0+{x},{y}")]);
    }
    let monitor = o.monitor.as_deref().filter(|m| o.audio && !m.is_empty());
    if let Some(m) = monitor {
        // 10 ms of 48 kHz s16 stereo. ffmpeg's default is 50 ms, and the muxer holds every video frame until the
        // sound up to it has come: frames left three at a time every 50 ms, and the sound ran ~70 ms late.
        if o.input_queue {
            add(&["-thread_queue_size", "512"]);
        }
        if crate::oss::is_device(m) {
            // One clock for the screen and the sound. The device now and then gives its first sound a second
            // late. ffmpeg then took both to begin at 0 and held x11grab back for the rest of the session: 2 pictures a second.
            if o.source != "raw" {
                add(&["-isync", "0"]);
            }
            add(&crate::oss::input(m));
        } else {
            add(&["-fragment_size", "1920"]);
            add(&["-f", "pulse", "-i", m]);
        }
    }
    // Wayland frames are already exactly w x h and letterboxed (wayland::gst_cmd). Scaling them again is a full
    // extra copy on the encode path. x11grab still scales: the monitor is often a different size from the TV.
    let vf = if o.source == "raw" {
        vaapi.then(|| "format=nv12,hwupload".to_string())
    } else {
        let fmt = if vaapi { "format=nv12,hwupload" } else { "format=yuv420p" };
        Some(format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,{fmt}"))
    };
    // AUDIO_DELAY < 0 (sound earlier): the sound cannot be stamped before it was recorded, so the picture is
    // stamped later instead. The TV then shows it later, and the muxer holds it until the sound has caught up.
    let vf = match (o.monitor.is_some() && o.audio_delay_ms < 0, vf) {
        (true, Some(vf)) => Some(format!("setpts=PTS+{}/TB,{vf}", secs(-o.audio_delay_ms))),
        (true, None) => Some(format!("setpts=PTS+{}/TB", secs(-o.audio_delay_ms))),
        (false, vf) => vf,
    };
    add(&["-map", "0:v"]);
    if let Some(vf) = vf.as_deref() {
        add(&["-vf", vf]);
    }
    // No constant frame rate (ffmpeg's default for RTP too): while the link takes no packets ffmpeg stands still, and it
    // filled that time with copies, sent before the newer pictures, so the TV fell further and further behind.
    add(&[if o.old_ffmpeg { "-vsync" } else { "-fps_mode:v" }, "vfr"]);
    let b = o.bitrate.as_str();
    match o.encoder.as_str() {
        "h264_nvenc" => add(&[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p1",
            "-tune",
            "ll",
            "-rc",
            "cbr",
            "-b:v",
            b,
            "-maxrate",
            b,
            "-bufsize",
            "1M",
            "-bf",
            "0",
            "-rc-lookahead",
            "0",
            // without these NVENC holds finished frames before handing them out: measured 69 ms -> 4 ms per frame
            // at 1080p30 (ffmpeg 9.0, -debug_ts muxer latency). -delay is the output delay in frames.
            "-delay",
            "0",
            "-zerolatency",
            "1",
            "-forced-idr",
            "1",
        ]),
        // async_depth defaults to 2 frames inside the driver. bufsize matches the other encoders' 1 Mbit VBV;
        // without it the driver picks a large CPB and the decoder-side buffer grows with it.
        "h264_vaapi" if o.rc == RateControl::Cqp => {
            let qp = VAAPI_CQP_QP.to_string();
            add(&["-c:v", "h264_vaapi", "-rc_mode", "CQP", "-qp", &qp, "-bf", "0", "-async_depth", "1"]);
        }
        "h264_vaapi" => add(&[
            "-c:v",
            "h264_vaapi",
            "-rc_mode",
            "CBR",
            "-b:v",
            b,
            "-maxrate",
            b,
            "-bufsize",
            "1M",
            "-bf",
            "0",
            "-async_depth",
            "1",
        ]),
        // no presets/tune; no B-frames by design; skipping frames would stall the TV
        "libopenh264" => add(&["-c:v", "libopenh264", "-b:v", b, "-maxrate", b, "-allow_skip_frames", "0"]),
        _ => add(&[
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-b:v",
            b,
            "-maxrate",
            b,
            "-bufsize",
            "1M",
            "-bf",
            "0",
            "-x264-params",
            "aud=1",
            "-forced-idr", // the timed keyframes (-force_key_frames) as IDR, not just I
            "1",
        ]),
    }
    // the ultrafast preset turns CABAC off; only Constrained Baseline has to be without it
    if n.profile != "baseline" && !matches!(o.encoder.as_str(), "h264_nvenc" | "h264_vaapi" | "libopenh264") {
        add(&["-coder", "1"]);
    }
    // On the output, so the encoder (not the raw/x11 input) is marked low-delay: no reordered frames.
    add(&["-flags", "low_delay"]);
    let level = level_flag(&n.level);
    let baseline = n.profile == "baseline";
    if vaapi {
        // its names differ: "constrained_baseline", and level as level_idc ("4.0" breaks encoding)
        let idc = (level.parse::<f64>().unwrap_or(4.0) * 10.0).round() as u32;
        add(&["-profile:v", if baseline { "constrained_baseline" } else { "high" }, "-level", &idc.to_string()]);
    } else if o.encoder == "libopenh264" {
        // constrained baseline only (a High decoder plays it); its -level is an int, so leave the level to it
        add(&["-profile:v", "constrained_baseline"]);
    } else {
        add(&["-profile:v", if baseline { "baseline" } else { "high" }, "-level", level]);
    }
    add(&["-g", &gop, "-keyint_min", &gop, "-force_key_frames", KEYFRAME_EVERY]);
    if monitor.is_some() {
        add(&["-map", "1:a"]);
        if n.audio == "AAC" {
            add(&["-c:a", "aac", "-b:a", "160k"]);
        } else {
            add(&["-c:a", "pcm_s16be"]);
        }
        // AUDIO_DELAY > 0 (sound later): shift the stamps after aresample. `-itsoffset` on the input did nothing:
        // first_pts=0 starts the sound at 0 again. The sound's stamps trail the picture's by ~110 ms, and the muxer
        // holds each frame until the sound up to it has come; +150 ms ends that wait (measured: 101 -> 19 ms).
        // virtual_oss leaves out a block of 8 ms when it is late, and async=1 mends that only from 100 ms on: 240 samples
        // a second (0.5 %) keep the sound with the picture and are not heard.
        let soft = if monitor.is_some_and(crate::oss::is_device) { 240 } else { 1 };
        let af = match o.audio_delay_ms {
            d if d > 0 => format!("aresample=async={soft}:first_pts=0,asetpts=PTS+{}/TB", secs(d)),
            _ => format!("aresample=async={soft}:first_pts=0"),
        };
        add(&["-ar", "48000", "-ac", "2", "-af", &af]);
    }
    // No -max_interleave_delta cap: the sound's stamps trail the picture's by ~110 ms (measured, PulseAudio
    // monitor), so a smaller cap lets a video packet out before older audio, and the rtp muxer then aborts on
    // non-monotonic dts ("Conversion failed!" after ~30 s, picture frozen). ffmpeg's default holds instead.
    add(&["-muxdelay", "0", "-muxpreload", "0", "-flush_packets", "1"]);
    // The PIDs Wi-Fi Display gives the streams: video 0x1011 (the PCR travels on it), sound 0x1100.
    add(&["-streamid", "0:4113"]);
    if monitor.is_some() {
        add(&["-streamid", "1:4352"]);
    }
    if let Some(out) = o.out.as_deref().filter(|s| !s.is_empty()) {
        add(&["-mpegts_flags", "+resend_headers", "-pat_period", "0.2"]);
        add(&["-mpegts_transport_stream_id", TS_ID, "-mpegts_pmt_start_pid", PMT_PID]);
        if let Some(s) = o.seconds.filter(|s| *s > 0) {
            add(&["-t", &s.to_string()]);
        }
        add(&["-y", "-f", "mpegts", out]);
    } else {
        let ip = sink_ip.unwrap_or("None");
        let lp = server_port.map(|p| p.to_string()).unwrap_or_else(|| "None".into());
        // the MPEG-TS muxer inside rtp_mpegts takes its options only this way
        let ts = format!("mpegts_transport_stream_id={TS_ID}:mpegts_pmt_start_pid={PMT_PID}");
        add(&["-mpegts_muxer_options", &ts]);
        // `tee` hands on only what stands in its brackets, where each ":" of a value is escaped twice
        let mut format = format!("rtp_mpegts:mpegts_muxer_options={}", ts.replace(':', r"\\:"));
        // 12 bytes of RTP header and seven TS packets of 188
        let pkt = 12 + RTP_PAYLOAD;
        if n.ssrc != 0 {
            let ssrc = format!("ssrc={}", n.ssrc);
            add(&["-rtp_muxer_options", &ssrc]);
            format += &format!(":rtp_muxer_options={ssrc}");
        }
        let url = format!("rtp://{ip}:{}?localport={lp}&pkt_size={pkt}&buffer_size={RTP_BUFFER_BYTES}", n.rtp_port);
        // ffmpeg stamps the first sound a little before the first picture, and now and then a TV then stays dark. With
        // SKIP_FIRST_SOUND=1 the first 9 AAC frames (192 ms) are left out, so that the picture begins first. On a very
        // busy computer the sound can still be first. No stamp moves. Only at the start of a TV session: see `resumed`.
        let early = (192 - o.audio_delay_ms).max(0) as f64;
        let frames = (early * 48.0 / 1024.0).ceil() as u32;
        if o.monitor.is_some() && n.audio == "AAC" && o.drops_sound && frames > 0 {
            add(&["-f", "tee", &(without_first_sound(frames, &format) + &url)]);
        } else {
            add(&["-f", "rtp_mpegts", &url]);
        }
    }
    cmd
}

/// The RTP payload of one datagram: seven MPEG-TS packets.
pub const RTP_PAYLOAD: u32 = 7 * 188;
/// transport_stream_id 0x4B47 and the PMT's PID 0x0100, as Wi-Fi Display streams carry them.
const TS_ID: &str = "19271";
const PMT_PID: &str = "256";

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;

#[cfg(test)]
mod advice_tests {
    use super::*;

    #[test]
    fn an_amd_gpu_is_not_told_to_install_the_intel_driver() {
        assert_eq!(advice_for("0x1002\n"), AMD_ADVICE);
        for other in ["0x8086\n", ""] {
            assert_eq!(advice_for(other), INTEL_ADVICE);
        }
        assert!(vaapi_cbr_note("x", "y").contains(INTEL_ADVICE)); // what pick_encoder swaps
    }
}
