//! SCREEN=extend: the TV becomes a second screen beside the laptop instead of a copy of it (X11).
//! "virtual" (off unless ROKAST_VKMS=1: it turned every screen black on a laptop with Intel graphics and Cinnamon):
//! the kernel's vkms driver adds a screen with no hardware behind it (loaded through the privileged helper); no port
//! is needed. "full" (off unless ROKAST_FORCE_PORT=1): a free video port on an Intel/AMD GPU is made to look connected
//! (debugfs `edid_override` + `force`, as root through the privileged helper) with an EDID of the TV's size; X then has
//! a real output that windows open and maximise on, and rokast captures its area. "basic" (the default): the X screen
//! grows and `--setmonitor` declares the TV's area; ffmpeg captures it, but desktops ignore it for placing windows, so
//! they are dragged over by hand. Both "virtual" and "full" add a video output, which the graphics driver and desktop
//! then lay out again; that is where every screen can go black.
//! What was changed is written to $XDG_RUNTIME_DIR/rokast/extend.json first, so a crash is undone by the next start
//! or `rokast doctor --fix`. XFCE's "display connected" dialog is held off while the port appears.
use crate::capture::{self, Monitor};
use crate::edid::edid;
use crate::fit::{self, Output};
use crate::pyfmt::repr;
use crate::{link, proc, update, virt, Env};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const DEBUGFS: &str = "/sys/kernel/debug/dri";
const DRIVERS: [&str; 3] = ["i915", "xe", "amdgpu"]; // NVIDIA's has the files but ignores them
const BASIC: &str = "rokast-tv";

/// "mirror" or "extend" (empty = mirror).
pub fn parse_screen(value: &str) -> Result<&'static str, String> {
    match value.trim() {
        "" | "mirror" => Ok("mirror"),
        "extend" => Ok("extend"),
        other => Err(format!("SCREEN must be mirror or extend (got {})", repr(other))),
    }
}

/// Where the TV goes: right (default), left, above, below.
pub fn parse_side(value: &str) -> Result<&'static str, String> {
    match value.trim() {
        "" | "right" => Ok("right"),
        "left" => Ok("left"),
        "above" => Ok("above"),
        "below" => Ok("below"),
        other => Err(format!("EXTEND_SIDE must be right, left, above or below (got {})", repr(other))),
    }
}

/// A kernel connector (`/sys/class/drm/card1-HDMI-A-2`).
#[derive(Debug, Clone, PartialEq)]
pub struct Port {
    pub card: u32,
    pub name: String,
    pub connected: bool,
    pub driver: String,
}

/// The names X drivers give a kernel connector: modesetting `HDMI-2`, amdgpu `HDMI-A-2`, intel `HDMI2`.
pub fn x_names(kernel: &str) -> Vec<String> {
    let short = kernel.replacen("HDMI-A-", "HDMI-", 1);
    let mut v = vec![short.clone(), kernel.to_string(), short.replacen('-', "", 1)];
    v.dedup();
    v
}

/// Free external ports on a supported GPU that X lists as disconnected outputs -> (port, X name), HDMI first: a
/// forced DisplayPort with nothing plugged in fails link training and never shows up (this laptop's DP-1).
pub fn pick_ports<'a>(ports: &'a [Port], outs: &[Output]) -> Vec<(&'a Port, String)> {
    let mut v: Vec<_> = ports
        .iter()
        .filter(|p| !p.connected && DRIVERS.contains(&p.driver.as_str()))
        .filter_map(|p| {
            let n = x_names(&p.name).into_iter().find(|n| outs.iter().any(|o| &o.name == n && !o.connected))?;
            Some((p, n))
        })
        .collect();
    v.sort_by_key(|(p, _)| !p.name.starts_with("HDMI")); // stable: card/name order otherwise
    v
}

const NO_PORT: &str = "no free video port on an Intel or AMD GPU";

/// The kernel's lockdown mode when it is on ("integrity" or "confidentiality"), from "none [integrity] confidentiality".
pub fn parse_lockdown(text: &str) -> Option<String> {
    let on = text.split_whitespace().find(|w| w.starts_with('['))?.trim_matches(['[', ']']);
    (!on.is_empty() && on != "none").then(|| on.to_string())
}

/// Lockdown is on: many distros (Ubuntu, Mint, Zorin, Fedora) turn it on with Secure Boot, and it blocks the
/// debugfs files "full" writes, so X11 can only get "basic". None when it is off or can't be read.
pub fn lockdown() -> Option<String> {
    fs::read_to_string("/sys/kernel/security/lockdown").ok().and_then(|t| parse_lockdown(&t))
}

/// What to do for a real second screen when lockdown blocks "full" (doctor and the docs say the same).
pub const LOCKDOWN_WAY_OUT: &str =
    "for a real second screen, log in to GNOME or KDE on Wayland (the desktop adds the screen), or turn Secure Boot off";

fn locked_why(mode: &str) -> String {
    format!("the kernel is locked down ({mode}, usually because Secure Boot is on), which blocks the debug setting a real screen needs")
}

fn debugfs_dir(p: &Port, env: &Env) -> Result<String, String> {
    // first: under lockdown the files are there to see, and only the write is refused (issue #27)
    if let Some(m) = lockdown() {
        return Err(locked_why(&m));
    }
    let dir = format!("{DEBUGFS}/{}/{}", p.card, p.name);
    crate::lan::sh(&["sudo", "test", "-e", &format!("{dir}/edid_override")], true, env)
        .map_err(|_| format!("{dir}/edid_override not reachable (debugfs not mounted, or kernel lockdown)"))?;
    Ok(dir)
}

/// External connectors from /sys/class/drm.
pub fn ports() -> Vec<Port> {
    let mut v = Vec::new();
    for e in fs::read_dir("/sys/class/drm").into_iter().flatten().flatten() {
        let f = e.file_name().to_string_lossy().to_string();
        let Some((card, name)) = f.strip_prefix("card").and_then(|r| r.split_once('-')) else { continue };
        let Ok(card) = card.parse::<u32>() else { continue };
        if !["HDMI-A-", "DP-", "DVI-"].iter().any(|t| name.starts_with(t)) {
            continue;
        }
        let status = fs::read_to_string(e.path().join("status")).unwrap_or_default();
        let driver = fs::read_link(format!("/sys/class/drm/card{card}/device/driver"))
            .ok()
            .and_then(|l| l.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_default();
        v.push(Port { card, name: name.into(), connected: status.trim() == "connected", driver });
    }
    v.sort_by(|a, b| (a.card, &a.name).cmp(&(b.card, &b.name)));
    v
}

/// What an Extender changed, as saved in extend.json.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub display: String,
    /// the new X output (virtual, full) or the --setmonitor name (basic); empty until virtual's appears
    pub output: String,
    /// the port's debugfs folder (full); None = basic or virtual
    pub debugfs: Option<String>,
    /// where the other outputs were, put back afterwards (left/above move them)
    pub positions: Vec<(String, i32, i32)>,
    /// the X screen size before (basic grows it)
    pub fb: (u32, u32),
    /// XFCE's displays /Notify before
    pub notify: Option<String>,
    /// virtual: the screen is vkms's (absent in records written by older versions)
    #[serde(default)]
    pub vkms: bool,
}

pub fn state_file(env: &Env) -> PathBuf {
    update::lock_file(env).with_file_name("extend.json")
}

/// The X screen's current size from xrandr's "Screen 0: minimum 8 x 8, current 3200 x 1080, maximum ..." line.
pub(crate) fn screen_size(query: &str) -> Option<(u32, u32)> {
    let cur = query.lines().find(|l| l.starts_with("Screen "))?.split(", current ").nth(1)?;
    let mut it = cur.split(',').next()?.split(" x ");
    Some((it.next()?.trim().parse().ok()?, it.next()?.trim().parse().ok()?))
}

pub(crate) fn xrandr(display: &str, env: &Env, args: &[&str]) -> Result<String, String> {
    let xauth = capture::xauthority(env);
    let mut argv = vec!["xrandr"];
    argv.extend_from_slice(args);
    match proc::run(&argv, &[("DISPLAY", display), ("XAUTHORITY", &xauth)], Duration::from_secs(15)) {
        Some(o) if o.ok() => Ok(o.stdout),
        Some(o) => Err(format!("xrandr {}: {}", args.join(" "), o.stderr.trim())),
        None => Err("xrandr not found or timed out".into()),
    }
}

fn notify(set: Option<&str>) -> Option<String> {
    let mut argv = vec!["xfconf-query", "-c", "displays", "-p", "/Notify"];
    if let Some(v) = set {
        argv.extend(["-s", v]);
    }
    proc::run(&argv, &[], Duration::from_secs(5)).filter(|o| o.ok()).map(|o| o.stdout.trim().to_string())
}

/// Undo what `st` describes. Every step runs even if one fails.
pub fn restore_state(st: &State, env: &Env) -> Result<(), String> {
    undo(st, env, lockdown().is_some())
}

/// `locked`: the kernel refuses the debugfs writes, so the port was never changed and there is nothing to write back.
/// Trying anyway fails every time and keeps the saved state for good, which blocks every later extend.
fn undo(st: &State, env: &Env, locked: bool) -> Result<(), String> {
    let mut errs = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let real_output = st.debugfs.is_some() || st.vkms;
    if real_output {
        if !st.output.is_empty() {
            args.extend(["--output".into(), st.output.clone(), "--off".into()]);
        }
        for (n, x, y) in &st.positions {
            args.extend(["--output".into(), n.clone(), "--pos".into(), format!("{x}x{y}")]);
        }
    }
    match &st.debugfs {
        _ if st.vkms => {
            if !args.is_empty() {
                let a: Vec<&str> = args.iter().map(String::as_str).collect();
                errs.extend(xrandr(&st.display, env, &a).err());
            }
            // unplug it: the module cannot be unloaded while X holds it, and the desktop would bring it back
            errs.extend(virt::unplug(env).err());
        }
        Some(dir) => {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            errs.extend(xrandr(&st.display, env, &a).err());
            if !locked {
                errs.extend(link::sudo_write(&format!("{dir}/force"), "unspecified", env).err());
                errs.extend(link::sudo_write(&format!("{dir}/edid_override"), "reset", env).err());
            }
        }
        None => {
            let _ = xrandr(&st.display, env, &["--delmonitor", &st.output]);
            errs.extend(xrandr(&st.display, env, &["--fb", &format!("{}x{}", st.fb.0, st.fb.1)]).err());
        }
    }
    if let Some(v) = &st.notify {
        std::thread::sleep(Duration::from_millis(500)); // let XFCE see the port go before it may ask again
        notify(Some(v));
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

/// A previous session died with the TV screen still there: remove it. Ok(true) if removed, Ok(false) if there was
/// nothing to undo, Err if the removal failed (the saved state is kept).
pub fn recover(env: &Env) -> Result<bool, String> {
    let path = state_file(env);
    let Some(st) = fs::read(&path).ok().and_then(|b| serde_json::from_slice::<State>(&b).ok()) else {
        return Ok(false);
    };
    restore_state(&st, env).map_err(|e| format!("{e} (saved state kept: {})", path.display()))?;
    let _ = fs::remove_file(path);
    Ok(true)
}

/// Why the virtual screen is not tried. Seen with Intel graphics, nouveau and Cinnamon on X11: every screen, the
/// laptop's too, went black as soon as vkms's was plugged in, and stayed black after it was removed.
const VKMS_OFF: &str = "turned off, it can turn every screen black (ROKAST_VKMS=1 tries it all the same)";

fn vkms_on(env: &Env) -> bool {
    env.get("ROKAST_VKMS").is_some_and(|v| v == "1")
}

/// Why no video port is forced: like the virtual screen it adds an output, and is not proven on enough hardware.
const PORT_OFF: &str = "turned off, a new output can turn screens black (ROKAST_FORCE_PORT=1 tries it all the same)";

pub fn forced_port_on(env: &Env) -> bool {
    env.get("ROKAST_FORCE_PORT").is_some_and(|v| v == "1")
}

/// A line for the log of a session. Not println!, which panics on a closed terminal.
fn log(m: &str) {
    let _ = writeln!(std::io::stdout(), "extend: {m}");
}

/// The X screen's size and the monitors on it, for the log: what a step really changed.
fn layout(display: &str, env: &Env) -> String {
    let Ok(q) = xrandr(display, env, &["--current"]) else {
        return "X did not answer xrandr".into(); // don't wait out a second time-out on it
    };
    let size = screen_size(&q);
    let size = size.map_or("unknown".into(), |(w, h)| format!("{w}x{h}"));
    let mons: Vec<String> = capture::parse_monitors(&capture::x11_monitors(display, env))
        .iter()
        .map(|m| format!("{} {}x{}+{}+{}", m.name, m.width, m.height, m.x, m.y))
        .collect();
    format!("X screen {size}, monitors: {}", if mons.is_empty() { "none".into() } else { mons.join(", ") })
}

/// The kernel drivers of the graphics cards, for the log.
fn drivers() -> String {
    let mut names: Vec<String> = fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().strip_prefix("card").is_some_and(|n| n.parse::<u32>().is_ok()))
        .filter_map(|e| fs::read_link(e.path().join("device/driver")).ok())
        .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
        .collect();
    names.sort();
    names.join(", ")
}

/// Whether a real second screen works here: Ok(how) or Err(why not) (then "basic"). Changes nothing.
pub fn probe(display: &str, env: &Env) -> Result<String, String> {
    if vkms_on(env) && virt::available() {
        return Ok("virtual screen (vkms)".into());
    }
    if !forced_port_on(env) {
        return Err(PORT_OFF.into());
    }
    let outs = fit::parse_query(&xrandr(display, env, &["--query"])?);
    let ports = ports();
    let (p, xname) = pick_ports(&ports, &outs).into_iter().next().ok_or(NO_PORT)?;
    debugfs_dir(p, env)?;
    Ok(format!("on {} (X {xname})", p.name))
}

fn bounds(mons: &[Monitor]) -> (u32, u32) {
    let w = mons.iter().map(|m| m.x + m.width as i32).max().unwrap_or(0);
    let h = mons.iter().map(|m| m.y + m.height as i32).max().unwrap_or(0);
    (w.max(0) as u32, h.max(0) as u32)
}

/// apply() once the TV plays, restore() in every exit path (and Drop).
pub struct Extender {
    pub screen: &'static str,
    side: &'static str,
    display: String,
    env: Env,
    saved: Option<State>,
}

impl Extender {
    pub fn new(screen: &str, side: &str, display: &str, env: &Env) -> Result<Self, String> {
        let (screen, side) = (parse_screen(screen)?, parse_side(side)?);
        Ok(Extender { screen, side, display: display.into(), env: env.clone(), saved: None })
    }

    fn save(&mut self, st: State) -> Result<(), String> {
        let path = state_file(&self.env);
        if self.saved.is_none() && path.exists() {
            return Err("an earlier session's TV screen is still to be removed (run rokast doctor --fix)".into());
        }
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        fs::write(&path, serde_json::to_string(&st).expect("state serializes")).map_err(|e| format!("{e}"))?;
        self.saved = Some(st);
        Ok(())
    }

    /// Add a `w`x`h` screen on `side` of `anchor`. Ok(Some((its area, "virtual"/"full"/"basic: why"))), Ok(None) for
    /// SCREEN=mirror, Err when none works (the caller mirrors).
    pub fn apply(&mut self, anchor: &Monitor, w: u32, h: u32) -> Result<Option<(Monitor, String)>, String> {
        if self.screen != "extend" {
            return Ok(None);
        }
        let desktop = self.env.get("XDG_CURRENT_DESKTOP").cloned().unwrap_or_default();
        log(&format!(
            "want {w}x{h} {} of {}; desktop {desktop}, graphics {}, lockdown {}",
            self.side,
            anchor.name,
            drivers(),
            lockdown().unwrap_or_else(|| "none".into())
        ));
        log(&format!("before: {}", layout(&self.display, &self.env)));
        let tried = if vkms_on(&self.env) {
            log("trying the virtual screen (vkms)");
            self.virtual_screen(anchor, w, h)
        } else {
            Err(VKMS_OFF.into())
        };
        let virtual_why = match tried {
            Ok(m) => {
                log(&format!("virtual screen is on: {}", layout(&self.display, &self.env)));
                return Ok(Some((m, "virtual".into())));
            }
            Err(why) => {
                log(&format!("no virtual screen: {why}"));
                self.restore();
                why
            }
        };
        let full = if forced_port_on(&self.env) {
            log("trying a forced video port");
            self.full(anchor, w, h)
        } else {
            Err(PORT_OFF.into())
        };
        match full {
            Ok(m) => {
                log(&format!("forced port is on: {}", layout(&self.display, &self.env)));
                Ok(Some((m, "full".into())))
            }
            Err(why) => {
                log(&format!("no forced port: {why}"));
                self.restore();
                let why = format!("virtual screen: {virtual_why}; forced port: {why}");
                // both reasons: the full one is the only clue to why the port did not come up (issue #27)
                let m = self.basic(w, h).map_err(|basic| {
                    self.restore();
                    format!("{basic}; before that, a full second screen failed: {why}")
                })?;
                log(&format!("basic area is on: {}", layout(&self.display, &self.env)));
                Ok(Some((m, format!("basic: {why}"))))
            }
        }
    }

    /// Each free port in turn until one comes up.
    fn full(&mut self, anchor: &Monitor, w: u32, h: u32) -> Result<Monitor, String> {
        let blob = edid(w, h)?;
        let outs = fit::parse_query(&xrandr(&self.display, &self.env, &["--query"])?);
        let ports = ports();
        let cands = pick_ports(&ports, &outs);
        let mut errs = Vec::new();
        for (p, xname) in &cands {
            log(&format!("port {} (X {xname})", p.name));
            let dir = debugfs_dir(p, &self.env)?; // same for every port: debugfs or lockdown
            match self.try_port(anchor, w, h, &blob, &outs, dir, xname) {
                Ok(m) => return Ok(m),
                Err(e) => {
                    self.restore();
                    errs.push(e);
                }
            }
        }
        Err(if errs.is_empty() { NO_PORT.into() } else { errs.join("; ") })
    }

    #[allow(clippy::too_many_arguments)]
    fn try_port(
        &mut self,
        anchor: &Monitor,
        w: u32,
        h: u32,
        blob: &[u8],
        outs: &[Output],
        dir: String,
        xname: &str,
    ) -> Result<Monitor, String> {
        let xname = xname.to_string();
        let old = self.save_real(outs, xname.clone(), Some(dir.clone()))?;
        if let Err(e) = link::sudo_write(&format!("{dir}/edid_override"), blob, &self.env) {
            // the first write was refused: the port is untouched, so there is nothing to undo
            self.saved = None;
            let _ = fs::remove_file(state_file(&self.env));
            if let Some(v) = &old {
                notify(Some(v));
            }
            return Err(e);
        }
        link::sudo_write(&format!("{dir}/force"), "on", &self.env)?;
        let mode = format!("{w}x{h}");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // --query makes X probe the outputs again
            let outs = fit::parse_query(&xrandr(&self.display, &self.env, &["--query"])?);
            if outs.iter().any(|o| o.name == xname && o.connected && o.modes.iter().any(|(m, _)| *m == mode)) {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!("{xname} did not show up as connected"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.turn_on(anchor, &xname, w, h)
    }

    /// Save what a real extra output (virtual, full) will change, and hold XFCE's dialog off. Ok(its /Notify before).
    fn save_real(
        &mut self,
        outs: &[Output],
        output: String,
        debugfs: Option<String>,
    ) -> Result<Option<String>, String> {
        let mons = capture::parse_monitors(&capture::x11_monitors(&self.display, &self.env));
        let positions = mons
            .iter()
            .filter(|m| outs.iter().any(|o| o.name == m.name && o.current.is_some()))
            .map(|m| (m.name.clone(), m.x, m.y))
            .collect();
        let old = notify(None);
        let vkms = debugfs.is_none();
        self.save(State {
            display: self.display.clone(),
            output,
            debugfs,
            positions,
            fb: bounds(&mons),
            notify: old.clone(),
            vkms,
        })?;
        if old.is_some() {
            notify(Some("0"));
        }
        Ok(old)
    }

    /// Set the TV's mode on `xname` beside `anchor` and wait for X to report that area.
    fn turn_on(&self, anchor: &Monitor, xname: &str, w: u32, h: u32) -> Result<Monitor, String> {
        let mode = format!("{w}x{h}");
        let rel = format!(
            "--{}",
            if matches!(self.side, "right" | "left") { format!("{}-of", self.side) } else { self.side.into() }
        );
        xrandr(&self.display, &self.env, &["--output", xname, "--mode", &mode, &rel, &anchor.name])?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let mons = capture::parse_monitors(&capture::x11_monitors(&self.display, &self.env));
            if let Some(m) = mons.iter().find(|m| m.name == xname && (m.width, m.height) == (w, h)) {
                return Ok(m.clone());
            }
            if Instant::now() >= deadline {
                return Err(format!("{xname} did not turn on at {mode}"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// A vkms screen. Only a connected output that was not there before counts: connector ids repeat across GPUs.
    fn virtual_screen(&mut self, anchor: &Monitor, w: u32, h: u32) -> Result<Monitor, String> {
        let outs = fit::parse_query(&xrandr(&self.display, &self.env, &["--query"])?);
        if !virt::available() {
            return Err("this kernel has no vkms module".into());
        }
        if virt::connector(Path::new(virt::SYSFS)).is_some_and(|c| c.connected) {
            return Err("vkms already has a screen that something else set up".into());
        }
        let before: Vec<String> = outs.iter().filter(|o| o.connected).map(|o| o.name.clone()).collect();
        self.save_real(&outs, String::new(), None)?;
        virt::plug(&self.env)?;
        let xname = virt::wait_for_output(&self.display, &self.env, &before)?;
        if let Some(st) = self.saved.clone() {
            self.save(State { output: xname.clone(), ..st })?; // so an undo can turn it off
        }
        std::thread::sleep(Duration::from_millis(1500)); // the desktop turns a new screen on by itself; let it finish
        self.turn_on(anchor, &xname, w, h)?;
        std::thread::sleep(Duration::from_millis(1000)); // and make sure it did not put its own layout back
        let mons = capture::parse_monitors(&capture::x11_monitors(&self.display, &self.env));
        mons.into_iter()
            .find(|m| m.name == xname && (m.width, m.height) == (w, h))
            .ok_or_else(|| format!("{xname} did not stay on at {w}x{h}"))
    }

    /// Grow the X screen and declare the TV's area beside it (right, or below for above/below).
    fn basic(&mut self, w: u32, h: u32) -> Result<Monitor, String> {
        let mons = capture::parse_monitors(&capture::x11_monitors(&self.display, &self.env));
        let (fw, fh) = bounds(&mons);
        let (x, y) = if matches!(self.side, "above" | "below") { (0, fh) } else { (fw, 0) };
        let (nw, nh) = ((x + w).max(fw), (y + h).max(fh));
        self.save(State {
            display: self.display.clone(),
            output: BASIC.into(),
            debugfs: None,
            positions: Vec::new(),
            fb: (fw, fh),
            notify: None,
            vkms: false,
        })?;
        let geo = format!("{w}/880x{h}/500+{x}+{y}");
        xrandr(&self.display, &self.env, &["--fb", &format!("{nw}x{nh}"), "--setmonitor", BASIC, &geo, "none"])?;
        // xrandr can succeed and the screen still not grow (#16: Zorin's X11 desktop put it back), and then ffmpeg
        // fails ("outside the screen size") and every reconnect flashes the screen. Check it grew, and stayed grown
        // a moment later; else the caller mirrors.
        let size = || screen_size(&xrandr(&self.display, &self.env, &["--current"]).unwrap_or_default());
        let grown = |s: Option<(u32, u32)>| s.is_some_and(|(cw, ch)| cw >= nw && ch >= nh);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !grown(size()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(500));
        let now = size();
        if !grown(now) {
            let is = now.map_or("unknown".into(), |(cw, ch)| format!("{cw}x{ch}"));
            return Err(format!(
                "the X screen did not grow to {nw}x{nh} for the TV (it is {is}); this desktop resets it"
            ));
        }
        Ok(Monitor { name: BASIC.into(), width: w, height: h, x: x as i32, y: y as i32, primary: false })
    }

    pub fn restore(&mut self) {
        if let Some(st) = self.saved.take() {
            log(&format!("removing {}: {}", st.output, layout(&self.display, &self.env)));
            match crate::stop::clean_up(|| restore_state(&st, &self.env)) {
                Ok(()) => {
                    log(&format!("removed: {}", layout(&self.display, &self.env)));
                    let _ = fs::remove_file(state_file(&self.env));
                }
                // kept for the next try. Not eprintln!, which panics on a closed terminal: Drop runs this
                Err(e) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "extend: the TV screen was not removed: {e} (run rokast doctor --fix)"
                    );
                }
            }
        }
    }
}

impl Drop for Extender {
    /// An early return or a panic between apply() and restore() still removes the TV screen.
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse_screen(""), Ok("mirror"));
        assert_eq!(parse_screen(" extend "), Ok("extend"));
        assert_eq!(parse_screen("both"), Err("SCREEN must be mirror or extend (got 'both')".into()));
        assert_eq!(parse_side(""), Ok("right"));
        assert_eq!(parse_side("above"), Ok("above"));
        assert!(parse_side("up").is_err());
    }

    #[test]
    fn says_why_both_ways_failed() {
        // no such X display (or no xrandr at all): neither way can work, and nothing is changed
        let t = tempfile::tempdir().unwrap();
        let mut env: Env = [("XDG_RUNTIME_DIR".to_string(), t.path().to_string_lossy().into_owned())].into();
        env.insert("ROKAST_FORCE_PORT".into(), "1".into());
        let mut x = Extender::new("extend", "right", ":987", &env).unwrap();
        let anchor = Monitor { name: "eDP-1".into(), width: 1920, height: 1200, x: 0, y: 0, primary: true };
        let e = x.apply(&anchor, 1920, 1080).unwrap_err();
        let (basic, full) = e.split_once("; before that, a full second screen failed: ").expect(&e);
        assert!(basic.contains("xrandr") && full.contains("xrandr"), "{e}");
    }

    // neither way that adds a video output is tried unless asked for: they turned screens black
    #[test]
    fn adding_an_output_is_off_by_default() {
        let t = tempfile::tempdir().unwrap();
        let env: Env = [("XDG_RUNTIME_DIR".to_string(), t.path().to_string_lossy().into_owned())].into();
        let mut x = Extender::new("extend", "right", ":987", &env).unwrap();
        let anchor = Monitor { name: "eDP-1".into(), width: 1920, height: 1200, x: 0, y: 0, primary: true };
        let e = x.apply(&anchor, 1920, 1080).unwrap_err();
        assert!(e.contains(VKMS_OFF) && e.contains(PORT_OFF), "{e}");
        assert_eq!(probe(":987", &env).err().as_deref(), Some(PORT_OFF));
    }

    // a record left by a write the lockdown refused must clear, without trying to write again
    #[test]
    fn a_locked_down_undo_writes_nothing() {
        let st = State {
            display: ":987".into(),
            output: "DP-1".into(),
            debugfs: Some("/sys/kernel/debug/dri/1/DP-1".into()),
            positions: Vec::new(),
            fb: (1920, 1080),
            notify: None,
            vkms: false,
        };
        // no such X display: xrandr's is the only error, none from the writes
        let e = undo(&st, &Env::default(), true).unwrap_err();
        assert!(e.contains("xrandr") && !e.contains("debug/dri"), "{e}");
    }

    #[test]
    fn reads_the_lockdown_mode() {
        assert_eq!(parse_lockdown("none [integrity] confidentiality\n"), Some("integrity".into()));
        assert_eq!(parse_lockdown("none integrity [confidentiality]\n"), Some("confidentiality".into()));
        assert_eq!(parse_lockdown("[none] integrity confidentiality\n"), None);
        assert_eq!(parse_lockdown(""), None);
    }

    #[test]
    fn reads_the_x_screen_size() {
        let q = "Screen 0: minimum 320 x 200, current 3200 x 1080, maximum 16384 x 16384\neDP-1 connected primary";
        assert_eq!(screen_size(q), Some((3200, 1080)));
        assert_eq!(screen_size("eDP-1 connected primary 1920x1080+0+0\n"), None);
        assert_eq!(screen_size(""), None);
    }

    #[test]
    fn names() {
        assert_eq!(x_names("HDMI-A-2"), ["HDMI-2", "HDMI-A-2", "HDMI2"]);
        assert_eq!(x_names("DP-1"), ["DP-1", "DP1"]);
    }

    // this laptop: Intel (card1) drives X, NVIDIA (card0) is the render offload GPU
    #[test]
    fn picks_a_free_intel_port() {
        let q = "eDP-1 connected primary 1920x1200+0+0 (normal) 344mm x 215mm\n   1920x1200    165.00*+\n\
                 DP-1 disconnected (normal)\nHDMI-1 connected (normal)\n   1920x1080     60.00 +\n\
                 HDMI-2 disconnected (normal)\nHDMI-1-0 disconnected (normal)\n";
        let outs = fit::parse_query(q);
        let port = |card, name: &str, connected, driver: &str| Port {
            card,
            name: name.into(),
            connected,
            driver: driver.into(),
        };
        let ports = [
            port(0, "HDMI-A-3", false, "nvidia"),
            port(1, "DP-1", true, "i915"),
            port(1, "HDMI-A-1", false, "i915"), // kernel says free, X says connected: skip
            port(1, "HDMI-A-2", false, "i915"),
        ];
        let v = pick_ports(&ports, &outs);
        let (p, x) = &v[0];
        assert_eq!((p.card, p.name.as_str(), x.as_str()), (1, "HDMI-A-2", "HDMI-2"));
        assert_eq!(v.len(), 1);
        assert!(pick_ports(&ports[..1], &outs).is_empty(), "NVIDIA ignores the override");
    }

    #[test]
    fn state_roundtrip_and_bounds() {
        let st = State {
            display: ":0".into(),
            output: "HDMI-2".into(),
            debugfs: Some("/sys/kernel/debug/dri/1/HDMI-A-2".into()),
            positions: vec![("eDP-1".into(), 0, 0)],
            fb: (1920, 1200),
            notify: Some("1".into()),
            vkms: false,
        };
        let back: State = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
        assert_eq!(back, st);
        // a record written before virtual screens existed still reads
        let old = r#"{"display":":0","output":"rokast-tv","debugfs":null,"positions":[],"fb":[1,1],"notify":null}"#;
        assert!(!serde_json::from_str::<State>(old).unwrap().vkms);
        let env: Env = [("XDG_RUNTIME_DIR".to_string(), "/run/user/1000".to_string())].into();
        assert_eq!(state_file(&env), PathBuf::from("/run/user/1000/rokast/extend.json"));
        let m = |w, h, x, y| Monitor { name: "m".into(), width: w, height: h, x, y, primary: false };
        assert_eq!(bounds(&[m(1920, 1200, 0, 0), m(1920, 1080, 1920, 0)]), (3840, 1200));
    }

    /// The stop is one flag for the whole program, so the test runs itself once more, as a program of its own.
    #[test]
    fn the_tv_screen_is_removed_after_a_stop() {
        use std::os::unix::fs::PermissionsExt;
        const NAME: &str = "extend::tests::the_tv_screen_is_removed_after_a_stop";
        let Some(dir) = std::env::var_os("ROKAST_TEST_STOPPED").map(PathBuf::from) else {
            let t = tempfile::tempdir().unwrap();
            // sudo is the helper as well, and says yes to everything
            let sudo = "echo '{\"ready\":true}'\nid=0\nwhile read -r op; do\n    id=$((id + 1))\n    echo x >> \"$HOME/asked\"\n    \
                echo '{\"id\":'$id',\"ok\":true,\"code\":0,\"stdout\":\"\",\"stderr\":\"\",\"error\":\"\"}'\ndone";
            for (name, text) in [("sudo", sudo), ("pkexec", "exit 127"), ("xrandr", "exit 0")] {
                let path = t.path().join(name);
                fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env("ROKAST_TEST_STOPPED", t.path())
                .env("PATH", format!("{}:/usr/bin:/bin", t.path().display()))
                .env("HOME", t.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            // a locked-down kernel refuses these writes, then nothing is asked
            assert!(lockdown().is_some() || t.path().join("asked").exists(), "it did not ask");
            return;
        };
        let mut env: Env = std::env::vars().collect();
        env.insert("XDG_RUNTIME_DIR".into(), dir.display().to_string());
        env.insert("ROKAST_HELPER".into(), dir.join("sudo").display().to_string()); // root starts it without sudo
        let mut e = Extender::new("extend", "right", ":9", &env).unwrap();
        e.save(State {
            display: ":9".into(),
            output: "HDMI-2".into(),
            debugfs: Some("/sys/kernel/debug/dri/1/HDMI-A-2".into()),
            positions: Vec::new(),
            fb: (1920, 1080),
            notify: None,
            vkms: false,
        })
        .unwrap();
        crate::stop::install();
        // SAFETY: a signal to ourselves, and its handler was just installed.
        unsafe { libc::raise(libc::SIGTERM) };
        assert!(crate::stop::stopped());
        e.restore();
        assert!(!state_file(&env).exists(), "the TV screen was not removed");
    }
}
