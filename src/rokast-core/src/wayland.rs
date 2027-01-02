//! Wayland screen capture through the xdg-desktop-portal ScreenCast API + PipeWire.
//!
//! ffmpeg has no PipeWire input, so GStreamer's pipewiresrc delivers raw frames (already scaled to the negotiated
//! mode, letterboxed, one per screen update) to ffmpeg's stdin, which makes the frame rate constant; the encode/RTP side is the same as on X11. Works on any
//! desktop with a ScreenCast portal backend (GNOME, KDE, wlroots: sway, Hyprland...).
//!
//! The portal asks the user to pick a screen, so `open` runs BEFORE joining the TV (its RTSP window is short). With
//! portal v4+ the choice is remembered (restore token) and later runs don't ask again.
//!
//! SCREEN=extend: asked for source type VIRTUAL, the portal has the compositor add a new screen and streams that
//! (GNOME's and KDE's portals; others list only MONITOR/WINDOW in AvailableSourceTypes and get a copy instead).
//!
//! Cinnamon on Wayland has no ScreenCast portal backend (xapp and gtk don't implement it, and GNOME's portal needs
//! org.gnome.Mutter.ScreenCast). Its compositor Muffin has the same screen-cast API under its own name, so with no
//! portal rokast asks Muffin directly for the primary monitor: no picker, no fd (pipewiresrc connects to the
//! user's PipeWire itself), and SCREEN=extend mirrors.
use crate::stop::{self, Fail};
use crate::{proc, Env};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::task::Poll;
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

const BUS: &str = "org.freedesktop.portal.Desktop";
const OBJ: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.ScreenCast";
const MONITOR: u32 = 1; // source types
const VIRTUAL: u32 = 4;
const CURSOR_EMBEDDED: u32 = 2;
const CURSOR_HIDDEN: u32 = 1;
const PERSIST_UNTIL_REVOKED: u32 = 2;
const MUFFIN: &str = "org.cinnamon.Muffin.ScreenCast"; // bus name and interface prefix
const MUFFIN_OBJ: &str = "/org/cinnamon/Muffin/ScreenCast";
const MUFFIN_CURSOR_EMBEDDED: u32 = 1; // Mutter's cursor-mode numbering, not the portal's
const HYPRLAND_DIALOG: &str = "hyprland-share-picker";

/// Where the portal's restore token is kept: $XDG_CONFIG_HOME/rokast/portal-token, or portal-token-virtual for a
/// virtual screen (a monitor's token must not restore a virtual session, nor the reverse).
pub fn token_file(env: &Env, virt: bool) -> PathBuf {
    let cfg = env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = || PathBuf::from(env.get("HOME").cloned().unwrap_or_default()).join(".config");
    cfg.unwrap_or_else(home).join("rokast").join(if virt { "portal-token-virtual" } else { "portal-token" })
}

/// The size to ask for a virtual screen, before the TV has said what it plays: the first RES preference's
/// (720p.. -> 1280x720, else 1920x1080; every Roku tested plays 1080p). ffmpeg scales if the TV picks another.
pub fn virtual_size(res: &str) -> (u32, u32) {
    match res.split(',').next().map(str::trim) {
        Some(r) if r.starts_with("720") => (1280, 720),
        _ => (1920, 1080),
    }
}

/// What SCREEN=extend got on Wayland, for the log.
pub fn extend_note(virt: Option<(u32, u32)>) -> String {
    match virt {
        Some((w, h)) => format!("extend: the TV is a new {w}x{h} screen from the desktop (virtual monitor)"),
        None => {
            "extend: this desktop's screen-sharing portal can't add a screen (no virtual monitors); mirroring".into()
        }
    }
}

/// The source type to ask for: a virtual screen when wanted and the portal offers one (AvailableSourceTypes bitmask).
pub fn source_type(want_virtual: bool, available: u32) -> u32 {
    if want_virtual && available & VIRTUAL != 0 {
        VIRTUAL
    } else {
        MONITOR
    }
}

fn token() -> String {
    format!("rokast{:08x}", RandomState::new().build_hasher().finish() as u32)
}

type Results = HashMap<String, OwnedValue>;

/// One portal session; keep it alive while streaming (dropping it closes the session and the PipeWire fd).
pub struct ScreenCast {
    bus: Connection,
    sender: String,
    session: Option<OwnedObjectPath>,
    pub fd: Option<OwnedFd>,
    pub node: u32,
    /// Some(size) when the stream is a virtual screen the compositor added (SCREEN=extend).
    pub virt: Option<(u32, u32)>,
    /// The session is Muffin's own (Cinnamon), not the portal's.
    muffin: bool,
}

impl ScreenCast {
    pub fn new() -> Result<Self, String> {
        let bus = Connection::session().map_err(|e| format!("no D-Bus session bus: {e}"))?;
        let sender = bus.unique_name().map(|n| n.as_str()[1..].replace('.', "_")).unwrap_or_default();
        Ok(ScreenCast { bus, sender, session: None, fd: None, node: 0, virt: None, muffin: false })
    }

    /// Is Muffin's (Cinnamon's compositor) screen-cast service on the bus?
    pub fn has_muffin(&self) -> bool {
        self.bus
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(MUFFIN,),
            )
            .ok()
            .and_then(|r| r.body().deserialize::<bool>().ok())
            .unwrap_or(false)
    }

    /// What will capture the screen, for doctor: "screen-sharing portal v5" or "Cinnamon screen cast (Muffin)".
    pub fn backend(&self) -> Result<String, String> {
        match self.prop("version") {
            Ok(v) => Ok(format!("screen-sharing portal v{v}")),
            Err(_) if self.has_muffin() => Ok("Cinnamon screen cast (Muffin, no portal needed)".into()),
            Err(e) => Err(no_portal(&e)),
        }
    }

    /// A ScreenCast property (version, AvailableCursorModes).
    pub fn prop(&self, name: &str) -> Result<u32, String> {
        let r = self
            .bus
            .call_method(Some(BUS), OBJ, Some("org.freedesktop.DBus.Properties"), "Get", &(IFACE, name))
            .map_err(|e| e.to_string())?;
        let v: OwnedValue = r.body().deserialize().map_err(|e| e.to_string())?;
        let v = match &*v {
            Value::Value(inner) => inner.try_clone().map_err(|e| e.to_string())?.try_into(),
            _ => v.try_clone().map_err(|e| e.to_string())?.try_into(),
        };
        v.map_err(|e: zbus::zvariant::Error| format!("{name}: {e}"))
    }

    /// Call a portal method that answers through a Request object's Response signal.
    fn request<B>(&self, method: &str, body: impl FnOnce(String) -> B, timeout: u64) -> Result<Results, Fail>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let tok = token();
        let path = format!("{OBJ}/request/{}/{tok}", self.sender);
        let err = |e: zbus::Error| Fail::Err(format!("screen-sharing portal: {method}: {e}"));
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BUS)
            .and_then(|b| b.interface("org.freedesktop.portal.Request"))
            .and_then(|b| b.member("Response"))
            .and_then(|b| b.path(path.as_str()))
            .map_err(err)?
            .build();
        // Hyprland's portal takes one request after the other and shows one dialog at a time. So the dialog is ours if
        // none was open before this call, and nobody else had a request at the portal when it had taken ours.
        let first = method == "SelectSources" && proc::pids_named(HYPRLAND_DIALOG).is_empty();
        let signals = MessageIterator::for_match_rule(rule, &self.bus, Some(4)).map_err(err)?; // before the call
        self.bus.call_method(Some(BUS), OBJ, Some(IFACE), method, &body(tok)).map_err(err)?;
        let ours = first && self.only_we_ask();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            if let Some(m) = signals.into_iter().next() {
                let _ = tx.send(m.and_then(|m| m.body().deserialize::<(u32, Results)>()));
            }
        });
        let end = Instant::now() + Duration::from_secs(timeout);
        let (code, results) = loop {
            if stop::stopped() {
                if ours && rx.try_recv().is_err() {
                    close_dialog(HYPRLAND_DIALOG);
                }
                return Err(Fail::Stop);
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => break r.map_err(err)?,
                Err(RecvTimeoutError::Timeout) if Instant::now() < end => {}
                Err(_) => return Err(format!("screen-sharing portal: no answer to {method} in {timeout}s").into()),
            }
        };
        match code {
            0 => Ok(results),
            1 => Err("screen sharing was cancelled".into()),
            c => Err(format!("screen-sharing portal refused {method} (code {c})").into()),
        }
    }

    /// Is ours the only program with a request open at the portal? No when that can't be told.
    fn only_we_ask(&self) -> bool {
        let path = format!("{OBJ}/request");
        self.bus
            .call_method(Some(BUS), path.as_str(), Some("org.freedesktop.DBus.Introspectable"), "Introspect", &())
            .ok()
            .and_then(|r| r.body().deserialize::<String>().ok())
            .is_some_and(|xml| only_child(&xml, &self.sender))
    }

    /// Ask for a screen (the portal may show its picker) and open the PipeWire stream: `fd` and `node` are set.
    /// `virt`: a new screen of that size instead, if the portal can (then `self.virt` is set; else a picked monitor).
    pub fn open(&mut self, env: &Env, virt: Option<(u32, u32)>) -> Result<(), Fail> {
        let props = self.prop("version").and_then(|v| Ok((v, self.prop("AvailableCursorModes")?)));
        let (version, cursors) = match props {
            Ok(p) => p,
            Err(_) if self.has_muffin() => return self.open_muffin(),
            Err(e) => return Err(no_portal(&e).into()),
        };
        let session_tok = token();
        let res =
            self.request(
                "CreateSession",
                |t| {
                    (HashMap::from([
                        ("handle_token", Value::from(t)),
                        ("session_handle_token", Value::from(session_tok)),
                    ]),)
                },
                120,
            )?;
        let handle = res.get("session_handle").and_then(|v| String::try_from(v.try_clone().ok()?).ok());
        let handle = handle.ok_or("screen-sharing portal: CreateSession gave no session_handle")?;
        let session = OwnedObjectPath::try_from(handle).map_err(|e| e.to_string())?;
        self.session = Some(session.clone());
        let cursor = if cursors & CURSOR_EMBEDDED != 0 { CURSOR_EMBEDDED } else { CURSOR_HIDDEN };
        let kind = source_type(virt.is_some(), self.prop("AvailableSourceTypes").unwrap_or(MONITOR));
        self.virt = virt.filter(|_| kind == VIRTUAL);
        let file = token_file(env, self.virt.is_some());
        let restore = std::fs::read_to_string(&file).ok().map(|t| t.trim().to_string());
        let s = session.clone();
        self.request(
            "SelectSources",
            move |t| {
                let mut o = HashMap::from([
                    ("handle_token", Value::from(t)),
                    ("types", Value::from(kind)),
                    ("multiple", Value::from(false)),
                    ("cursor_mode", Value::from(cursor)),
                ]);
                if version >= 4 {
                    o.insert("persist_mode", Value::from(PERSIST_UNTIL_REVOKED));
                    if let Some(r) = restore {
                        o.insert("restore_token", Value::from(r));
                    }
                }
                (s, o)
            },
            120,
        )?;
        let s = session.clone();
        let res = self.request("Start", move |t| (s, "", HashMap::from([("handle_token", Value::from(t))])), 120)?;
        let streams = res.get("streams").and_then(|v| Vec::<(u32, Results)>::try_from(v.try_clone().ok()?).ok());
        self.node =
            streams.and_then(|s| s.first().map(|(n, _)| *n)).ok_or("screen-sharing portal returned no stream")?;
        if let Some(t) = res.get("restore_token").and_then(|v| String::try_from(v.try_clone().ok()?).ok()) {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&file, t);
        }
        let opts: HashMap<&str, Value> = HashMap::new();
        let r = self
            .bus
            .call_method(Some(BUS), OBJ, Some(IFACE), "OpenPipeWireRemote", &(&session, opts))
            .map_err(|e| format!("screen-sharing portal: OpenPipeWireRemote: {e}"))?;
        let fd: zbus::zvariant::OwnedFd = r.body().deserialize().map_err(|e| e.to_string())?;
        self.fd = Some(fd.into());
        Ok(())
    }

    /// Cinnamon: record the primary monitor through Muffin's own screen-cast API (Mutter's, renamed). The session
    /// lives as long as this bus connection; the stream's PipeWire node comes in a signal after Start.
    fn open_muffin(&mut self) -> Result<(), Fail> {
        let err = |what: &str, e: zbus::Error| Fail::Err(format!("Cinnamon screen cast: {what}: {e}"));
        let session_iface = format!("{MUFFIN}.Session");
        let opts: HashMap<&str, Value> = HashMap::new();
        let r = self
            .bus
            .call_method(Some(MUFFIN), MUFFIN_OBJ, Some(MUFFIN), "CreateSession", &(opts,))
            .map_err(|e| err("CreateSession", e))?;
        let session: OwnedObjectPath = r.body().deserialize().map_err(|e| err("CreateSession", e))?;
        self.session = Some(session.clone());
        self.muffin = true;
        // Muffin's RecordVirtual is not used: SCREEN=extend mirrors here
        self.virt = None;
        // "" is the primary monitor
        let props = HashMap::from([("cursor-mode", Value::from(MUFFIN_CURSOR_EMBEDDED))]);
        let r = self
            .bus
            .call_method(Some(MUFFIN), &session, Some(session_iface.as_str()), "RecordMonitor", &("", props))
            .map_err(|e| err("RecordMonitor", e))?;
        let stream: OwnedObjectPath = r.body().deserialize().map_err(|e| err("RecordMonitor", e))?;
        let stream_iface = format!("{MUFFIN}.Stream");
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(MUFFIN)
            .and_then(|b| b.interface(stream_iface.as_str()))
            .and_then(|b| b.member("PipeWireStreamAdded"))
            .and_then(|b| b.path(stream.as_str()))
            .map_err(|e| err("signal", e))?
            .build();
        let signals = MessageIterator::for_match_rule(rule, &self.bus, Some(4)).map_err(|e| err("signal", e))?;
        self.bus
            .call_method(Some(MUFFIN), &session, Some(session_iface.as_str()), "Start", &())
            .map_err(|e| err("Start", e))?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            if let Some(m) = signals.into_iter().next() {
                let _ = tx.send(m.and_then(|m| m.body().deserialize::<(u32,)>()));
            }
        });
        let end = Instant::now() + Duration::from_secs(15);
        let (node,) = loop {
            stop::check()?;
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => break r.map_err(|e| err("PipeWireStreamAdded", e))?,
                Err(RecvTimeoutError::Timeout) if Instant::now() < end => {}
                Err(_) => return Err("Cinnamon screen cast: no PipeWire stream in 15s".into()),
            }
        };
        self.node = node;
        Ok(())
    }

    /// The portal's PipeWire fd, or -1 when there is none (Muffin: pipewiresrc connects to PipeWire itself).
    pub fn raw_fd(&self) -> i32 {
        self.fd.as_ref().map(AsRawFd::as_raw_fd).unwrap_or(-1)
    }

    pub fn close(&mut self) {
        self.fd = None;
        if let Some(s) = self.session.take() {
            if self.muffin {
                let iface = format!("{MUFFIN}.Session");
                let _ = self.bus.call_method(Some(MUFFIN), &s, Some(iface.as_str()), "Stop", &());
            } else {
                let _ = self.bus.call_method(Some(BUS), &s, Some("org.freedesktop.portal.Session"), "Close", &());
            }
        }
    }
}

/// Does a D-Bus introspection answer name `me` as the one child? The portal keeps open requests at request/SENDER/TOKEN.
fn only_child(xml: &str, me: &str) -> bool {
    let mut names = xml.split("<node name=\"").skip(1).filter_map(|n| n.split('"').next());
    names.next() == Some(me) && names.next().is_none()
}

/// End Hyprland's share dialog after a stop. Its portal waits for the dialog, and hears no request to close until then:
/// the dialog stayed open, and the next start got none. With more than one open it isn't clear which: none is ended.
fn close_dialog(name: &str) {
    let [pid] = proc::pids_named(name)[..] else { return };
    // SAFETY: a signal to a process of this user, found by its name a moment ago.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end && proc::pids_named(name).contains(&pid) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The error when there is no way to capture: no ScreenCast portal and no Muffin.
fn no_portal(e: &str) -> String {
    format!("no screen-sharing portal (install xdg-desktop-portal + a backend for your desktop): {e}")
}

impl Drop for ScreenCast {
    fn drop(&mut self) {
        self.close();
    }
}

/// A Wayland session (XWayland's $DISPLAY only sees X11 windows, so x11grab would capture black).
pub fn is_wayland(env: &Env) -> bool {
    env.get("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || env.get("XDG_SESSION_TYPE").map(String::as_str) == Some("wayland")
}

/// Does this GStreamer have `videoconvertscale` (1.22+)? Unknown (gst-inspect won't run) counts as yes, so the
/// start fails on GStreamer itself, with its own message.
pub fn has_videoconvertscale() -> bool {
    crate::proc::run(&["gst-inspect-1.0", "videoconvertscale"], &[], Duration::from_secs(30)).is_none_or(|o| o.ok())
}

/// What pipewiresrc is asked for, best first. It doesn't say what shape the pixels have, and with nothing asked
/// GStreamer settles on the lowest value it can write, 1/2147483647: the scaler below then adds no borders (the picture
/// is stretched over the whole TV) or borders larger than the frame (it is never filled in). So square pixels come
/// first; the request without a shape stays last, for a PipeWire that doesn't take the first.
fn source_caps(size: &str, fps: u32) -> String {
    let ask = |shape: &str| format!("video/x-raw{size},max-framerate={fps}/1{shape};video/x-raw{size}{shape}");
    format!("{};{}", ask(",pixel-aspect-ratio=1/1"), ask(""))
}

/// pipewiresrc's settings.
fn pipewire_args(fd: i32, node: u32, fps: u32) -> Vec<String> {
    let mut v = Vec::new();
    if fd >= 0 {
        v.push(format!("fd={fd}")); // the portal's PipeWire remote; without one (Muffin) the user's own PipeWire
    }
    // keepalive: PipeWire only delivers frames on damage; after one frame period and 8 ms without one, resend the
    // last, so a static screen keeps flowing at close to the full rate (41 ms at 30 fps, 24 at 60)
    let keepalive = format!("keepalive-time={}", 1000 / fps.max(1) + 8);
    v.extend([format!("path={node}"), "do-timestamp=true".into(), keepalive, "always-copy=true".into()]);
    v
}

/// The same source for a pipeline in this process, in gst-launch words.
pub fn source_words(fd: i32, node: u32, fps: u32, virt: Option<(u32, u32)>) -> String {
    let size = virt.map(|(w, h)| format!(",width={w},height={h}")).unwrap_or_default();
    format!("pipewiresrc {} ! capsfilter caps=\"{}\"", pipewire_args(fd, node, fps).join(" "), source_caps(&size, fps))
}

/// PipeWire stream -> raw I420 frames of exactly width x height on stdout, at most `fps` of them a second: one per
/// screen update, as it happens. ffmpeg stamps them on arrival and sends them as they come (capture.rs). Nothing
/// here retimes frames: a videorate here picked frames by arrival time in a thread that was also converting them,
/// which repeated and skipped frames (judder) and held each frame until the next one came.
/// - `max-framerate`: the compositor does the limiting, evenly (a 120 Hz screen would otherwise send 120 full-size
///   frames a second to convert, more than one thread can do). Asked for as one value with the same caps without it
///   as second choice: a screen slower than `fps` (59.95 Hz) cannot give that value and no stream would start, and
///   of a range PipeWire takes the lowest (1 fps, seen with KWin 6.8).
/// - the queues put capture, conversion and the pipe in a thread each; the first one drops the oldest frame rather
///   than fall behind when conversion is slow.
///
/// - `convertscale`: one `videoconvertscale` element (GStreamer 1.22+); without it (Ubuntu 22.04 has 1.20) the same
///   job is `videoconvert ! videoscale`, which does the same with one more copy of each frame.
///
/// `virt`: the stream is a virtual screen; asking for that size right at the source makes the compositor give the
/// screen that size.
pub fn gst_cmd(
    fd: i32,
    node: u32,
    width: u32,
    height: u32,
    fps: u32,
    virt: Option<(u32, u32)>,
    convertscale: bool,
) -> Vec<String> {
    let caps = format!("video/x-raw,format=I420,width={width},height={height},pixel-aspect-ratio=1/1");
    let size = virt.map(|(w, h)| format!(",width={w},height={h}")).unwrap_or_default();
    // The first queue is leaky and holds 2 buffers: conversion can be a frame behind without blocking PipeWire
    // (a blocked screen-cast consumer makes the compositor keep extra buffers, which is more delay). The queue
    // after conversion holds 1: every buffer there is a finished frame waiting to be written, so 2 was a frame
    // of delay for nothing. Names are what ROKAST_TIMING's latency tracer reports.
    let queue = |name: &str, buffers: u8, leaky: bool| {
        let mut q = vec![
            "queue".to_string(),
            format!("name={name}"),
            format!("max-size-buffers={buffers}"),
            "max-size-bytes=0".into(),
            "max-size-time=0".into(),
        ];
        if leaky {
            q.push("leaky=downstream".into());
        }
        q
    };
    #[rustfmt::skip]
    let mut v: Vec<String> = vec![
        "gst-launch-1.0".into(), "-q".into(), "pipewiresrc".into(),
    ];
    v.extend(pipewire_args(fd, node, fps));
    v.extend(["!".into(), source_caps(&size, fps), "!".into()]);
    v.extend(queue("qcap", 2, true));
    if convertscale {
        v.extend(["!", "videoconvertscale", "add-borders=true", "n-threads=4", "!"].map(String::from));
    } else {
        v.extend(["!", "videoconvert", "n-threads=4", "!", "videoscale", "add-borders=true", "!"].map(String::from));
    }
    v.extend([caps, "!".into()]);
    v.extend(queue("qout", 1, false));
    v.extend(["!", "fdsink", "fd=1", "sync=false"].map(String::from));
    v
}

/// The line for a computer without `pw-dump`: nothing watches the size of the shared window there.
pub fn no_pw_dump_note(env: &Env) -> Option<&'static str> {
    proc::which("pw-dump", env).is_none().then_some(
        "note: pw-dump is missing (package pipewire, pipewire-bin, or pipewire-utils): the picture on the TV can stop \
         when the shared window changes size",
    )
}

/// The frame size in a `pw-dump <node>` answer (`info.params.Format[0].size`).
pub fn parse_node_size(dump: &str) -> Option<(u32, u32)> {
    let v: serde_json::Value = serde_json::from_str(dump).ok()?;
    let size = v.as_array()?.iter().find_map(|o| o.pointer("/info/params/Format/0/size"))?;
    let n = |k: &str| size.get(k)?.as_u64().and_then(|x| u32::try_from(x).ok());
    Some((n("width")?, n("height")?))
}

/// How long `pw-dump` may take, and how long it is left alone when it did not answer several times in a row.
const DUMP_LIMIT: Duration = Duration::from_secs(2);
const DUMP_PAUSE: Duration = Duration::from_secs(10);

/// A `pw-dump` that is running. Dropped, it is ended, also when it is a script that started other programs.
struct PwDump {
    child: Option<Child>,
    answer: Receiver<String>,
}

impl PwDump {
    fn start(argv: &[String]) -> Option<Self> {
        let mut child = Command::new(argv.first()?)
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .ok()?;
        let mut out = child.stdout.take()?;
        let (tx, answer) = channel();
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out.read_to_end(&mut b);
            let _ = tx.send(String::from_utf8_lossy(&b).into_owned());
        });
        Some(PwDump { child: Some(child), answer })
    }
}

impl Drop for PwDump {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        // SAFETY: signalling the process group of our own child, which is not yet reaped.
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        std::thread::spawn(move || child.wait());
    }
}

/// A size that was read, or `Pending`; None: not known.
pub type Reading = Poll<Option<(u32, u32)>>;

/// Reads the size the portal's stream has right now; a shared window that changes size changes it.
pub struct NodeSize {
    argv: Vec<String>,
    reading: Option<PwDump>, // one at a time
    asked: Instant,
    unanswered: u32, // in a row
}

impl NodeSize {
    pub fn new(node: u32) -> Self {
        let argv = vec!["pw-dump".to_string(), node.to_string()];
        NodeSize { argv, reading: None, asked: Instant::now(), unanswered: 0 }
    }

    /// Never waits, since the session loop calls it: starts `pw-dump`, and is `Pending` until that has answered. None
    /// when it is missing or does not answer in time.
    pub fn poll(&mut self) -> Reading {
        if self.reading.is_none() {
            if self.unanswered >= 3 && self.asked.elapsed() < DUMP_PAUSE {
                return Poll::Ready(None);
            }
            self.asked = Instant::now();
            self.reading = PwDump::start(&self.argv);
        }
        let Some(dump) = &self.reading else { return Poll::Ready(None) };
        let size = match dump.answer.try_recv() {
            Ok(text) => {
                self.unanswered = 0;
                parse_node_size(&text)
            }
            Err(_) if self.asked.elapsed() < DUMP_LIMIT => return Poll::Pending,
            Err(_) => {
                self.unanswered += 1;
                None
            }
        };
        self.reading = None;
        Poll::Ready(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    fn env_of(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn a_missing_pw_dump_is_said() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from([("PATH".to_string(), dir.path().display().to_string())]);
        let pw_dump = dir.path().join("pw-dump");
        std::fs::write(&pw_dump, "").unwrap();
        std::fs::set_permissions(&pw_dump, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(no_pw_dump_note(&env), None);
        std::fs::remove_file(&pw_dump).unwrap();
        assert!(no_pw_dump_note(&env).unwrap().contains("pw-dump is missing"));
    }

    #[test]
    fn node_size_from_pw_dump() {
        let dump = r#"[{"id":108,"type":"PipeWire:Interface:Node","info":{"state":"running","params":{"EnumFormat":[],
            "Format":[{"mediaType":"video","format":"BGRA","size":{"width":890,"height":970},
            "maxFramerate":{"num":30,"denom":1}}]}}}]"#;
        assert_eq!(parse_node_size(dump), Some((890, 970)));
        assert_eq!(parse_node_size(r#"[{"id":1,"info":{"params":{"Format":[]}}}]"#), None);
        assert_eq!(parse_node_size("not json"), None);
    }

    #[test]
    fn a_pw_dump_that_never_answers_is_ended_and_asked_less_often() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        let mut n = NodeSize::new(1);
        n.argv = vec!["sh".into(), "-c".into(), format!("echo >> {}; sleep 60; :", calls.display())];
        let count = || std::fs::read_to_string(&calls).unwrap_or_default().len();
        for i in 1..=3 {
            assert_eq!(n.poll(), Poll::Pending);
            let end = Instant::now() + Duration::from_secs(10);
            while count() < i {
                assert!(Instant::now() < end, "waited 10 s for call {i} of the stand-in for pw-dump");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(n.poll(), Poll::Pending, "the same one is still running");
            n.asked = Instant::now() - DUMP_LIMIT;
            assert_eq!(n.poll(), Poll::Ready(None));
        }
        assert_eq!(n.poll(), Poll::Ready(None), "left alone for a while");
        assert_eq!(count(), 3);
        n.asked = Instant::now() - DUMP_PAUSE;
        assert_eq!(n.poll(), Poll::Pending, "asked again");
        n.argv = vec!["/nonexistent/pw-dump".into()];
        (n.reading, n.unanswered) = (None, 0);
        assert_eq!(n.poll(), Poll::Ready(None), "not installed");
    }

    #[test]
    fn test_gst_delivers_exact_negotiated_frames() {
        let cmd = gst_cmd(7, 42, 1920, 1080, 30, None, true);
        assert_eq!(cmd[..4], ["gst-launch-1.0", "-q", "pipewiresrc", "fd=7"]);
        assert!(cmd.iter().any(|a| a == "path=42"));
        let caps = "video/x-raw,format=I420,width=1920,height=1080,pixel-aspect-ratio=1/1";
        assert!(cmd.iter().any(|a| a == caps));
        assert_eq!(cmd[cmd.len() - 3..], ["fdsink", "fd=1", "sync=false"]);
        // the compositor limits the rate; nothing here retimes frames
        assert!(cmd.iter().any(|a| a.starts_with("video/x-raw,max-framerate=30/1")));
        assert!(!cmd.iter().any(|a| a == "videorate" || a.contains("width=1920,height=1080,max")));
        let q = cmd.iter().position(|a| a == "queue").expect("a queue after the source");
        assert!(cmd[q..q + 6].contains(&"leaky=downstream".to_string()));
        assert!(cmd[q..q + 6].contains(&"name=qcap".to_string()));
        assert!(cmd.iter().any(|a| a == "name=qout"));
        assert!(cmd.iter().any(|a| a == "max-size-buffers=1"));
    }

    #[test]
    fn the_in_process_source_has_the_same_settings() {
        let words = source_words(7, 42, 30, None);
        assert!(words.starts_with("pipewiresrc fd=7 path=42 do-timestamp=true keepalive-time=41 always-copy=true !"));
        assert!(words.contains("capsfilter caps=\"video/x-raw,max-framerate=30/1,pixel-aspect-ratio=1/1;"));
    }

    #[test]
    fn a_still_screen_is_repeated_after_a_frame_and_8_ms() {
        for (fps, ms) in [(24, 49), (30, 41), (60, 24)] {
            let cmd = gst_cmd(7, 42, 1920, 1080, fps, None, true);
            assert!(cmd.contains(&format!("keepalive-time={ms}")), "{fps} fps: {cmd:?}");
        }
    }

    #[test]
    fn asks_for_square_pixels_first() {
        // the older request, without a shape, stays as the last choice
        let cmd = gst_cmd(7, 42, 1920, 1080, 30, None, true);
        let asked = cmd.iter().find(|a| a.contains("max-framerate")).expect("source caps");
        assert_eq!(
            asked.split(';').collect::<Vec<_>>(),
            [
                "video/x-raw,max-framerate=30/1,pixel-aspect-ratio=1/1",
                "video/x-raw,pixel-aspect-ratio=1/1",
                "video/x-raw,max-framerate=30/1",
                "video/x-raw",
            ]
        );
    }

    #[test]
    fn no_fd_without_a_portal() {
        // Muffin (Cinnamon) gives no fd: pipewiresrc then connects to the user's PipeWire by itself
        let cmd = gst_cmd(-1, 42, 1920, 1080, 30, None, true);
        assert_eq!(cmd[..4], ["gst-launch-1.0", "-q", "pipewiresrc", "path=42"]);
        assert_eq!(cmd.iter().filter(|a| a.starts_with("fd=")).count(), 1, "only fdsink's fd=1");
        assert_eq!(cmd.len(), gst_cmd(7, 42, 1920, 1080, 30, None, true).len() - 1);
    }

    #[test]
    fn old_gstreamer_converts_and_scales_in_two_steps() {
        let cmd = gst_cmd(7, 42, 1920, 1080, 30, None, false);
        assert!(!cmd.iter().any(|a| a == "videoconvertscale"), "GStreamer before 1.22 has no such element");
        let at = cmd.iter().position(|a| a == "videoconvert").expect("videoconvert");
        assert_eq!(cmd[at + 3..at + 5], ["videoscale", "add-borders=true"]);
        // the rest of the chain is the same as the new one
        let new = gst_cmd(7, 42, 1920, 1080, 30, None, true);
        assert_eq!(cmd.len(), new.len() + 2);
        assert_eq!(cmd[cmd.len() - 3..], ["fdsink", "fd=1", "sync=false"]);
    }

    #[test]
    fn virtual_screen() {
        let cmd = gst_cmd(7, 42, 1920, 1080, 60, Some((1920, 1080)), true);
        let at = cmd
            .iter()
            .position(|a| {
                a.ends_with(";video/x-raw,width=1920,height=1080,max-framerate=60/1;video/x-raw,width=1920,height=1080")
            })
            .expect("size caps");
        assert!(cmd[at].split(';').all(|c| c.starts_with("video/x-raw,width=1920,height=1080")), "never another size");
        assert_eq!(cmd[at - 1], "!");
        assert!(cmd[at - 2].starts_with("always-copy"), "right after pipewiresrc");
        assert_eq!(cmd[cmd.len() - 3..], ["fdsink", "fd=1", "sync=false"]);
        assert_eq!(virtual_size("1080p30,720p60"), (1920, 1080));
        assert_eq!(virtual_size(" 720p60,1080p30"), (1280, 720));
        assert_eq!(virtual_size(""), (1920, 1080));
        assert_eq!(source_type(true, 1 | 2 | 4), 4);
        assert_eq!(source_type(true, 1 | 2), 1);
        assert_eq!(source_type(false, 7), 1);
    }

    #[test]
    fn token_file_follows_xdg_config_home() {
        let e = env_of(&[("XDG_CONFIG_HOME", "/c"), ("HOME", "/h")]);
        assert_eq!(token_file(&e, false), PathBuf::from("/c/rokast/portal-token"));
        assert_eq!(token_file(&e, true), PathBuf::from("/c/rokast/portal-token-virtual"));
        assert_eq!(token_file(&env_of(&[("HOME", "/h")]), false), PathBuf::from("/h/.config/rokast/portal-token"));
        assert!(token().starts_with("rokast") && token().len() == 14);
    }

    #[test]
    #[cfg_attr(target_os = "freebsd", ignore = "finds the dialog in /proc, which is not there")]
    fn a_stop_ends_the_share_dialog_when_it_is_the_only_one() {
        // programs under a name nobody else uses, in place of the dialog
        let name = format!("rokast-dialog-{}", std::process::id());
        let open = || {
            let mut sh = Command::new("sh");
            sh.arg0(&name).args(["-c", "read x"]).stdin(Stdio::piped()).spawn().unwrap()
        };
        let mut two = [open(), open()];
        // a program that has just been started has no name in /proc for a moment
        let end = Instant::now() + Duration::from_secs(5);
        while proc::pids_named(&name).len() < 2 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(proc::pids_named(&name).len(), 2, "both programs run");
        close_dialog(&name);
        assert!(two.iter_mut().all(|d| d.try_wait().unwrap().is_none()));
        two[0].kill().unwrap();
        two[0].wait().unwrap();
        let t0 = Instant::now();
        close_dialog(&name);
        // a program that ends loses its name a moment before it can be waited for
        while two[1].try_wait().unwrap().is_none() && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(two[1].try_wait().unwrap().is_some() && t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn whose_requests_the_portal_has() {
        let xml = |names: &[&str]| {
            let n: String = names.iter().map(|n| format!("  <node name=\"{n}\"/>\n")).collect();
            format!("<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\">\n<node>\n{n}</node>\n")
        };
        assert!(only_child(&xml(&["1_42"]), "1_42"));
        assert!(!only_child(&xml(&["1_42", "1_7"]), "1_42") && !only_child(&xml(&["1_7", "1_42"]), "1_42"));
        assert!(!only_child(&xml(&["1_4"]), "1_42") && !only_child(&xml(&[]), "1_42") && !only_child("", "1_42"));
    }

    #[test]
    fn test_session_detection() {
        assert!(is_wayland(&env_of(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]))); // XWayland present
        assert!(is_wayland(&env_of(&[("XDG_SESSION_TYPE", "wayland")])));
        assert!(!is_wayland(&env_of(&[("DISPLAY", ":0"), ("XDG_SESSION_TYPE", "x11")])));
    }
}
