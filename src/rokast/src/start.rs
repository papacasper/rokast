//! `rokast start [name]`: find the TV, join its Wi-Fi Direct group (or ask it over the home network, LINK), stream until
//! stopped.
use crate::keep::{self, Keep, Look};
use crate::{die, Ctx};
use rokast_core::audio::{self, Router};
use rokast_core::capture::{self, Capture, Monitor, Opts};
use rokast_core::conf::{self, Conf};
use rokast_core::extend::{self, Extender};
use rokast_core::firewall::{self, From};
use rokast_core::fit::{self, Fitter};
use rokast_core::link::{self, Radio, Wpa};
use rokast_core::over_lan::{self, Announced, Door, Heard};
use rokast_core::playing;
use rokast_core::rtsp::{self, Source};
use rokast_core::send::{own, stream::Running};
use rokast_core::session::{self, Link};
use rokast_core::stop::{self, Fail};
use rokast_core::wayland::ScreenCast;
use rokast_core::wfd::Negotiated;
use rokast_core::{ctrl, lan, p2p::Roku, rtcp, sessionlog, update};
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Machine-readable progress line (the UI keys off these):
/// scanning, sharing (Wayland screen picker), joining, retrying, waiting, streaming, restarting (the capture only,
/// then streaming again), reconnecting, stopped, error.
fn status(state: &str, detail: &str) {
    say(&format!("status: {state}{}", if detail.is_empty() { String::new() } else { format!(" {detail}") }));
}

/// A closed terminal or pipe must not end the session early: println! would panic there, before the teardown.
fn say(m: &str) {
    sessionlog::line(m);
    let _ = writeln!(std::io::stdout(), "{m}");
}

/// Over the home network: how long the TV may take to connect after it was told, and to play.
const LAN_WAIT: Duration = Duration::from_secs(30);

/// What is sending: ffmpeg, or rokast itself (SENDER=own).
#[allow(clippy::large_enum_variant)] // one per session, on the stack
enum Sending {
    Ffmpeg(Capture),
    Own(Running),
}

/// What it takes to start sending, and the "streaming" detail that goes with it.
enum Start {
    /// ffmpeg's command, and gst's on Wayland.
    Ffmpeg(Vec<String>, Option<(Vec<String>, i32)>, String),
    Own(own::Ready, Box<(own::Setup, Negotiated)>, String),
}

/// How the session gets to the TV.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Direct, // Wi-Fi Direct
    Lan,    // over the home network (over_lan.rs)
    Auto,   // LINK=auto, until the TV was asked: over the home network if it answers there
}

struct RealLink<'a> {
    radio: Wpa,
    dev: &'a mut Option<String>, // the control socket, once Wi-Fi Direct is used: `run` disconnects it at the end
    way: Way,
    auto: bool,                      // LINK=auto
    told: Option<(Door, Announced)>, // over the home network, from `connect` to `stream`
    unheard: bool,                   // the TV was told, and never connected
    joins: u32,                      // so far in this session, with the one that runs
    target: Roku,
    conf: &'a Conf,
    geometry: Option<Monitor>,
    rc: capture::RateControl,
    vaapi_device: String, // the render node the encoder probe used
    cast: Option<&'a ScreenCast>,
    own: Option<own::Ready>, // SENDER=own, and it can run here
    router: Router,          // its Drop restores the sound in any exit path
    fitter: Fitter,          // and this one the screen mode
    extender: Extender,      // and this one the TV screen (SCREEN=extend)
    lost: bool,              // the last stream lost ffmpeg while the TV played (session.rs joins again)
}

impl RealLink<'_> {
    /// Over the home network: our side first, then the TV hears of it. Ok(Err(why)): the TV does not take it.
    fn tell(&mut self) -> Result<Result<String, String>, Fail> {
        let route = match over_lan::route(&self.target.ip, &self.radio.env) {
            Ok(route) => route,
            Err(e) => return Ok(Err(e)),
        };
        let open = over_lan::open_wifi(&route.0, &self.radio.env);
        if open && self.way == Way::Auto {
            let why = "is in an open Wi-Fi, where anybody near could watch and listen (LINK=lan uses it all the same)";
            return Ok(Err(format!("{} {why}", route.0)));
        }
        // an error of its own, also for LINK=auto: Wi-Fi Direct needs the same port
        let door = over_lan::open_door(route, 7236)?;
        say(&format!("wfd: listening on {}:7236 for the sink", door.ours));
        stop::check()?;
        let announced = match door.announce(&self.target.ip, &self.conf["NAME"]) {
            Ok(announced) => announced,
            Err(e) => return Ok(Err(e)),
        };
        say(&format!("link: over the home network ({} {}): {}", door.iface, door.ours, over_lan::UNENCRYPTED));
        if open {
            say("link: this computer is in an open Wi-Fi: anybody near can watch and listen");
        }
        let iface = door.iface.clone();
        self.told = Some((door, announced));
        Ok(Ok(iface))
    }

    /// The interface to join the TV's Wi-Fi Direct group with, if that is possible at all.
    fn direct_dev(&self) -> Result<String, String> {
        if self.target.p2p_mac.is_empty() {
            return Err("this TV reports no Wi-Fi address".into());
        }
        Ok(ctrl::find(&self.radio.env)?.dev)
    }
}

impl Link for RealLink<'_> {
    fn connect(&mut self) -> Result<String, Fail> {
        self.joins += 1;
        if self.way != Way::Direct {
            match self.tell()? {
                Ok(iface) => {
                    self.way = Way::Lan;
                    return Ok(iface);
                }
                Err(why) if self.way == Way::Lan => return Err(why.into()),
                Err(why) => {
                    stop::check()?; // before it asks for the password
                    let dev = self.direct_dev();
                    stop::check()?; // while it waited for the password
                    let dev = dev.map_err(|e| format!("{why}; and no Wi-Fi Direct: {e}"))?;
                    say(&format!("link: Wi-Fi Direct, because {why}"));
                    say(session::JOINING);
                    self.way = Way::Direct;
                    *self.dev = Some(dev);
                }
            }
        }
        let dev = self.dev.clone().ok_or("no Wi-Fi Direct control socket")?;
        // per attempt, from the WPS push: the TV's group shows WPS ready in a scan ~8 s apart, sometimes the 2nd one
        let tries_timeout = Duration::from_secs(25);
        link::connect(&mut self.radio, &dev, &self.target, &self.conf["NAME"], 4, tries_timeout, &say)
    }

    fn stream(&mut self, iface: &str, played: &mut bool) -> Result<(), Fail> {
        let (tx, rx) = channel();
        // `announced` ends the mirroring on the TV when it is dropped, after the session
        let (l, mut announced) = match self.told.take() {
            Some((door, announced)) => {
                let _ = tx.send(Ok(door.ours)); // we have our address already
                (door.listener, Some(announced))
            }
            None => {
                // must listen BEFORE the lease: the TV connects ~0.5 s after it
                let l = rtsp::listen(7236, Some(iface), "").map_err(|e| format!("wfd: listen on {iface}:7236: {e}"))?;
                say(&format!("wfd: listening on {iface}:7236 for the sink"));
                let (i, env) = (iface.to_string(), self.radio.env.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(link::dhcp(&i, 15, &env));
                });
                (l, None)
            }
        };
        let over_lan = announced.is_some();
        let wait = if over_lan { LAN_WAIT } else { Duration::from_secs(20) };
        let came = Cell::new(false); // the TV connected
        let tv_ip = self.target.ip.clone();
        let mut began = false; // and played: also true in a pause
        let mut lease: Option<Receiver<_>> = Some(rx);
        let mut deadline: Option<Instant> = None;
        // the capture once the TV plays and its "streaming" detail, shared with `poll`, which notices when it ends
        let ff: RefCell<Option<(Sending, String)>> = RefCell::new(None);
        let own_failed = Cell::new(false); // then ffmpeg, also for this PLAY's successors
        let rtcp_log: RefCell<Option<rtcp::Watch>> = RefCell::new(None); // ROKAST_RTCP_LOG
        let lost = Cell::new(false);
        // over the home network: what the TV's player says when it took the stream and does not play it
        let (still_tx, still_rx) = channel();
        // a PAUSE or a new capture since: then that is no verdict on the start, and nobody asks any more
        let disturbed = Arc::new(AtomicBool::new(false));
        let first = self.joins == 1;
        let black = Cell::new(false);
        let keep = Keep::default(); // the "keep this screen?" question of SCREEN=extend
        let mut poll = |playing: bool| -> Result<(), Fail> {
            stop::check()?;
            began |= playing;
            match keep.look() {
                Look::Nothing => {}
                Look::Kept => status("kept", ""),
                Look::Expired => {
                    status("error", keep::NOT_KEPT);
                    return Err(Fail::Stop); // the way out of the session puts the screens back
                }
            }
            // over the home network: what the TV says on the connection it was told on
            match announced.as_mut().map_or(Heard::Nothing, Announced::look) {
                Heard::Nothing => {}
                Heard::Stop if began => {
                    say("the TV ended the mirroring");
                    return Err(Fail::Stop);
                }
                Heard::Stop => return Err("the TV refused the mirroring".into()),
                Heard::Closed if !came.get() => {
                    return Err("the TV closed the connection it was told about this computer on".into());
                }
                // the picture has a connection of its own, which ends when the TV ends it
                Heard::Closed => say("wfd: the TV closed its connection on port 7250; the session goes on"),
            }
            if playing {
                deadline = None; // the wait for PLAY is over, also for a later PAUSE
                if let (Ok(Some(said)), false) = (still_rx.try_recv(), disturbed.load(Ordering::Relaxed)) {
                    if first {
                        black.set(true); // session.rs asks the TV once more
                        return Err(format!("the TV took the stream but does not play it ({said})").into());
                    }
                    say(&format!(
                        "note: the TV does not play the stream ({said}). If its screen is black, stop and start again"
                    ));
                }
            } else if ff.borrow_mut().take().is_some() {
                disturbed.store(true, Ordering::Relaxed);
                say("wfd: the TV paused: nothing is sent until it plays again");
                status("waiting", "");
            }
            if let Some((sending, streaming)) = ff.borrow_mut().as_mut() {
                match sending {
                    Sending::Ffmpeg(capture) => {
                        match capture.check() {
                            Ok(None) => {}
                            Ok(Some(why)) => {
                                disturbed.store(true, Ordering::Relaxed);
                                status("restarting", &format!("the screen capture: {why}"));
                                status("streaming", streaming);
                            }
                            Err(e) => {
                                lost.set(true); // session.rs joins the TV again
                                return Err(e.into());
                            }
                        }
                        if let Some(watch) = rtcp_log.borrow_mut().as_mut() {
                            watch.poll(capture.ffmpeg_pid(), &say);
                        }
                    }
                    Sending::Own(running) => {
                        if let Err(e) = running.check(&say) {
                            say(&format!("sender: {e}; ffmpeg from now on"));
                            own_failed.set(true);
                            lost.set(true);
                            return Err(e.into());
                        }
                    }
                }
            }
            if let Some(rx) = &lease {
                match rx.try_recv() {
                    Ok(Ok(ip)) => {
                        say(&format!("link up: {iface} {ip}, waiting for the TV to connect"));
                        status("waiting", "");
                        deadline = Some(Instant::now() + wait);
                        lease = None;
                    }
                    Ok(Err(e)) => return Err(e.into()),
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => return Err("dhcp: no answer".into()),
                }
            }
            if !playing && deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(match (over_lan, came.get()) {
                    (false, _) => format!(
                        "the TV joined but never opened RTSP to us (screen-mirroring prompt declined?){}",
                        firewall::hint(From::Iface(iface))
                    ),
                    (_, false) => format!(
                        "the TV was told, but did not connect to TCP port 7236 here (a firewall on this computer, or the \
                         screen-mirroring prompt declined?){}",
                        firewall::hint(From::Tv(&tv_ip))
                    ),
                    (_, true) => "the TV connected, but did not begin to play".into(),
                }
                .into());
            }
            Ok(())
        };
        let (conf, geometry, env, cast) = (self.conf, self.geometry.clone(), &self.radio.env, self.cast);
        let (router, fitter, extender) = (&mut self.router, &mut self.fitter, &mut self.extender);
        let tv = self.target.clone();
        // what starts the sending, kept for a PLAY after a PAUSE: the screen and sound are set up once
        let mut prepared: Option<Start> = None;
        let own = self.own;
        let key = std::sync::Arc::<std::sync::atomic::AtomicBool>::default(); // the TV asks for a keyframe
        let begin = |start: &Start| -> Result<(), String> {
            // one stream at a time: the old one holds the port the new one sends from
            drop(ff.borrow_mut().take());
            let (sending, what) = match start {
                Start::Ffmpeg(cmd, feeder, what) => {
                    let capture =
                        Capture::start(cmd.clone(), &conf["DISPLAY"], env, feeder.clone(), cast.map(|c| c.node))
                            .map_err(|e| format!("ffmpeg: {e}"))?;
                    (Sending::Ffmpeg(capture), what)
                }
                Start::Own(ready, plan, what) => (Sending::Own(own::start(*ready, &plan.0, &plan.1)?), what),
            };
            *ff.borrow_mut() = Some((sending, what.clone()));
            status("streaming", what);
            Ok(())
        };
        let idr = key.clone();
        let mut on_play = |n: &Negotiated, ip: &str, port: u16| -> Result<(), String> {
            if rtcp::enabled(env) && own.is_none() {
                *rtcp_log.borrow_mut() = ip.parse().ok().map(|tv| rtcp::Watch::new(tv, port));
            }
            if let Some(start) = &prepared {
                return begin(start);
            }
            let freq =
                |dev: &str| lan::parse_info_freq(&lan::sh(&["iw", "dev", dev, "info"], false, env).unwrap_or_default());
            // the channel of the Wi-Fi network this computer is on
            let home = || self.dev.as_deref().and_then(|d| ctrl::wifi_behind(env, d).ok()).and_then(|w| freq(&w));
            // route only now: the laptop keeps its sound until the TV actually plays
            // the own sender makes LPCM and, with an encoder for it, AAC; ffmpeg only AAC
            let ours = own.filter(|r| r.aac || n.audio != "AAC");
            let source = match (n.audio == "AAC" || ours.is_some()).then(|| router.route()) {
                None => None,
                Some(Ok(source)) => source,
                // there sound takes more than a desktop brings along: the picture goes without it
                Some(Err(why)) if cfg!(target_os = "freebsd") => {
                    say(&format!("audio: the TV gets no sound: {why}"));
                    None
                }
                Some(Err(e)) => return Err(e),
            };
            if n.audio != "AAC" && ours.is_none() {
                say("audio: the TV takes only LPCM, which needs SENDER=own: no sound");
            }
            if let Some(s) = &source {
                say(&format!("audio: AUDIO={} recording {s}", router.kind));
            }
            let audio = source.is_some();
            // SCREEN=extend: a second screen of the TV's size beside this one, captured instead (never fatal: mirror)
            let mut geometry = geometry.clone();
            let mut extended = false;
            if let (None, Some(g)) = (cast, &geometry) {
                match extender.apply(g, n.width, n.height) {
                    Ok(Some((new, kind))) => {
                        let at = format!("{}x{}+{}+{}", new.width, new.height, new.x, new.y);
                        say(&format!("extend: the TV is screen {} {at} ({kind})", new.name));
                        if kind.starts_with("basic") && extend::forced_port_on(env) && extend::lockdown().is_some() {
                            say(&format!("extend: {}", extend::LOCKDOWN_WAY_OUT));
                        }
                        geometry = Some(new);
                        extended = true;
                        if let Some(line) = keep.ask(env) {
                            say(&line);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        say(&format!("extend: mirroring instead: {e}"));
                        if extend::forced_port_on(env) && extend::lockdown().is_some() {
                            say(&format!("extend: {}", extend::LOCKDOWN_WAY_OUT));
                        }
                    }
                }
            }
            // FPS=60: 60 fps whatever was negotiated (the TVs offer HD at 30 at most, but play 60)
            let fps = capture::parse_fps(&conf["FPS"]).ok().flatten();
            let sent = fps.map_or_else(|| n.clone(), |f| capture::smooth(n, f));
            if sent.fps != n.fps {
                say(&format!("fps: sending {} fps, level {} (the TV offered {})", sent.fps, sent.level, n.fps));
            }
            // FIT=match: the laptop takes the TV's size, so the picture fills it; FPS=60 also puts it at 60 Hz so
            // frames are evenly spaced (never fatal: as it was). A second screen is 60 Hz already.
            if let (None, false, Some(g)) = (cast, extended, &geometry) {
                match fitter.apply(g, n.width, n.height, sent.fps == 60) {
                    Ok(Some((new, hz))) => {
                        say(&format!(
                            "fit: {} switched to {}x{} at {hz} Hz for the TV",
                            new.name, new.width, new.height
                        ));
                        geometry = Some(new);
                    }
                    Ok(None) => {}
                    Err(e) => say(&format!("fit: leaving the screen as it is: {e}")),
                }
            }
            let geometry = capture::on_screen(geometry, &conf["DISPLAY"], env);
            let a = if source.is_some() { n.audio.as_str() } else { "no audio" };
            let what = format!("{}x{}@{} {a}", n.width, n.height, sent.fps);
            let audio_delay_ms = conf::audio_delay(&conf["AUDIO_DELAY"]).unwrap_or(0);
            if let Some(ready) = ours {
                let screen = match cast {
                    Some(c) => own::Screen::Wayland { fd: c.raw_fd(), node: c.node, virt: c.virt },
                    None => own::Screen::X11 { display: conf["DISPLAY"].clone(), monitor: geometry.clone() },
                };
                let setup = own::Setup {
                    screen,
                    sound: source.clone(),
                    audio_delay_ms,
                    bitrate: conf::bitrate(&conf["BITRATE"])?,
                    port,
                    tv: std::net::SocketAddr::new(ip.parse().map_err(|e| format!("TV address {ip}: {e}"))?, n.rtp_port),
                    log_reports: rtcp::enabled(env),
                    key: idr.clone(),
                    link: (!over_lan)
                        .then(|| (iface.to_string(), lan::channel_mismatch(home(), freq(iface)).is_some())),
                };
                say(&format!("sender: rokast's own, {}", ready.encoder));
                match begin(&Start::Own(ready, Box::new((setup.clone(), sent.clone())), what.clone())) {
                    Ok(()) => {
                        prepared = Some(Start::Own(ready, Box::new((setup, sent.clone())), what.clone()));
                        *played = true;
                    }
                    Err(e) => say(&format!("sender: {e}; using ffmpeg")),
                }
            }
            if prepared.is_none() {
                // ffmpeg makes no LPCM
                let audio = audio && n.audio == "AAC";
                let skip = audio && conf::skip_first_sound(&conf["SKIP_FIRST_SOUND"]).unwrap_or(false);
                let drops_sound = skip && capture::drops_sound();
                if skip && !drops_sound {
                    say("audio: SKIP_FIRST_SOUND=1 does nothing with this ffmpeg (5.0 or newer can do it)");
                }
                let opts = Opts {
                    display: conf["DISPLAY"].clone(),
                    encoder: conf["ENCODER"].clone(),
                    bitrate: conf["BITRATE"].clone(),
                    audio,
                    monitor: source.filter(|_| audio),
                    audio_delay_ms,
                    source: if cast.is_some() { "raw" } else { "x11" }.into(),
                    old_ffmpeg: !capture::has_fps_mode(),
                    drops_sound,
                    input_queue: capture::input_queue_ok(),
                    out: None,
                    seconds: None,
                    geometry,
                    rc: self.rc,
                    vaapi_device: self.vaapi_device.clone(),
                    timing: rokast_core::timing::enabled(&self.radio.env),
                };
                let cmd = capture::build_cmd(&sent, Some(ip), Some(port), &opts);
                let feeder = cast.map(|c| {
                    let convertscale = rokast_core::wayland::has_videoconvertscale();
                    let gst = rokast_core::wayland::gst_cmd(
                        c.raw_fd(),
                        c.node,
                        n.width,
                        n.height,
                        sent.fps,
                        c.virt,
                        convertscale,
                    );
                    (gst, c.raw_fd())
                });
                if let Some((argv, _)) = &feeder {
                    say(&format!("gst: {}", argv.join(" ")));
                }
                say(&format!("ffmpeg: {}", cmd.join(" ")));
                *played = true;
                begin(prepared.insert(Start::Ffmpeg(cmd, feeder, what)))?;
                if let Some(Start::Ffmpeg(cmd, ..)) = &mut prepared {
                    *cmd = capture::resumed(std::mem::take(cmd));
                }
            }
            // it played: remember it, so it can be mirrored to again by name, off the LAN, without typing its MAC
            let known = rokast_core::known::path_beside(&conf["_file"]);
            match rokast_core::known::remember(&known, &tv) {
                Ok(true) => say(&format!("remembered {} ({}) in {}", tv.name, tv.wifi_mac, known.display())),
                Ok(false) => {}
                Err(e) => say(&format!("could not remember the TV in {}: {e}", known.display())),
            }
            report_player(tv.ip.clone(), disturbed.clone());
            if over_lan {
                let (ip, tx, over) = (tv.ip.clone(), still_tx.clone(), disturbed.clone());
                std::thread::spawn(move || {
                    let (ask, needed) = (|| playing::report(&ip), || !over.load(Ordering::Relaxed));
                    let every = Duration::from_secs(1);
                    let _ = tx.send(playing::stands_still(ask, needed, playing::WAIT, every, playing::QUICK));
                });
                say(&format!("note: unencrypted: {}", over_lan::UNENCRYPTED));
                return Ok(()); // no second channel to compare
            }
            // the TV picks its group channel each time: say so when it is not the one this computer is on
            if let Some(note) = lan::channel_mismatch(home(), freq(iface)) {
                say(&format!("note: {note}"));
            }
            Ok(())
        };
        let prefs = conf["RES"].split(',').map(|p| p.trim().to_string()).collect();
        let mut src = Source::new(prefs, &say);
        src.log_requests = rtcp::enabled(env);
        src.aac = own.is_none_or(|r| r.aac);
        src.idr = key;
        src.probe = rokast_core::rtsp::probe_enabled(&self.radio.env);
        let only = over_lan.then_some(self.target.ip.as_str()); // others on the home network can reach the port too
        let res = src.accept(&l, only, &came, &mut poll).and_then(|sink| {
            if over_lan {
                drop(l); // nobody else on the home network gets to it
            }
            src.run(sink, &mut poll, &mut on_play)
        });
        disturbed.store(true, Ordering::Relaxed); // also when the session joins again: that one asks for itself
        self.unheard = over_lan && !came.get();
        if black.get() {
            *played = false;
        }
        drop(ff); // stops the capture
        self.lost = lost.get();
        if own_failed.get() {
            self.own = None;
        }
        self.router.restore(); // before a retry joins again, and so the laptop has its sound back at once
        self.fitter.restore();
        self.extender.restore();
        res
    }

    fn disconnect(&mut self) {
        if let (Way::Direct, Some(dev)) = (self.way, self.dev.as_deref()) {
            self.radio.disconnect(dev, None);
        }
        // LINK=auto: the TV answered, but did not come (a firewall here, or it refuses): the other way, if there is one
        if std::mem::take(&mut self.unheard) && self.auto {
            match self.direct_dev() {
                Ok(dev) => {
                    say("link: Wi-Fi Direct, because the TV did not come over the home network");
                    self.way = Way::Direct;
                    *self.dev = Some(dev);
                }
                Err(e) => say(&format!("link: over the home network once more; no Wi-Fi Direct: {e}")),
            }
        }
    }

    fn joining(&self) -> &'static str {
        match self.way {
            Way::Direct => session::JOINING,
            _ => "asking the TV over the home network...",
        }
    }

    fn take_lost(&mut self) -> bool {
        std::mem::take(&mut self.lost)
    }
}

/// `start [name] [--mac MAC]` -> (name, MAC given on the command line).
pub fn parse_args(args: &[String]) -> Result<(String, Option<String>), String> {
    let (mut name, mut mac) = (String::new(), None);
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mac" => mac = Some(it.next().ok_or("--mac needs the TV's wireless MAC address")?.clone()),
            _ if a.starts_with("--mac=") => mac = Some(a["--mac=".len()..].to_string()),
            _ if name.is_empty() => name = a.clone(),
            _ => return Err(format!("unexpected argument {a:?}")),
        }
    }
    Ok((name, mac))
}

fn steps(
    ctx: &Ctx,
    conf: &mut Conf,
    mode: &str,
    (name, mac, mac_first): (&str, &str, bool),
    dev: &mut Option<String>,
) -> Result<(), Fail> {
    let link = over_lan::parse_link(&conf["LINK"])?;
    status("scanning", name);
    let known = rokast_core::known::load(&rokast_core::known::path_beside(&conf["_file"]));
    let remembered = rokast_core::known::find(&known, name).is_some();
    stop::check()?;
    let found = lan::lan_rokus(link, &ctx.env);
    stop::check()?; // while it waited for the password
    let rokus = if link == "lan" || (mac.trim().is_empty() && !remembered) {
        found?
    } else {
        // the TV may not be on our LAN, nor this computer on any Wi-Fi network: the LAN is only a bonus here
        found.unwrap_or_default()
    };
    let target = rokast_core::p2p::resolve(&rokus, &known, name, mac, mac_first)?;
    let ip = if target.ip.is_empty() { "not on the LAN" } else { target.ip.as_str() };
    let p2p = if target.p2p_mac.is_empty() { "none" } else { target.p2p_mac.as_str() };
    say(&format!("target: {} ({ip}, p2p {p2p})", target.name));
    if link == "lan" {
        over_lan::route(&target.ip, &ctx.env)?; // a second round would not find it either
    }
    if !target.ip.is_empty() {
        if let Some(tv) = lan::ecp_get(&target.ip, "device-info") {
            let tag = |t| lan::tag(&tv, t);
            sessionlog::line(&format!(
                "tv: {} software {} build {}",
                tag("model-number"),
                tag("software-version"),
                tag("software-build")
            ));
        }
    }
    stop::check()?;
    let own = match own::chosen(&conf["SENDER"])? {
        true => match own::check(&conf["ENCODER"], mode == "wayland") {
            Ok(ready) => Some(ready),
            Err(why) => {
                say(&format!("sender: not rokast's own ({why}); using ffmpeg"));
                None
            }
        },
        false => None,
    };
    let enc = capture::pick_encoder(&conf["ENCODER"], &conf["VAAPI_DEVICE"])?; // probe before joining: the TV's RTSP window is short
    if let Some(note) = &enc.note {
        say(note);
    }
    conf.insert("ENCODER".into(), enc.name.clone());
    say(&format!("encoder: {}", enc.describe()));
    stop::check()?;
    let router = Router::new(&conf["AUDIO"], &ctx.env)?; // a bad AUDIO= fails here, before joining
    match audio::recover(&ctx.env) {
        Ok(true) => say("audio: put back the sound routing a previous session left behind"),
        Ok(false) => {}
        Err(e) => say(&format!("audio: the sound routing a previous session left behind was not put back: {e}")),
    }
    let fitter = Fitter::new(&conf["FIT"], &conf["DISPLAY"], &ctx.env)?; // so does a bad FIT=
    match fit::recover(&ctx.env) {
        Ok(true) => say("fit: put back the screen mode a previous session left behind"),
        Ok(false) => {}
        Err(e) => say(&format!("fit: the screen mode a previous session left behind was not put back: {e}")),
    }
    if fitter.mode == "match" && mode == "wayland" {
        say("fit: FIT=match works on X11 only; on Wayland the picture keeps black bars");
    }
    capture::parse_fps(&conf["FPS"])?; // a bad FPS= fails before joining too
    conf::check_bitrate(&conf["BITRATE"])?;
    conf::audio_delay(&conf["AUDIO_DELAY"])?;
    conf::skip_first_sound(&conf["SKIP_FIRST_SOUND"])?;
    let extender = Extender::new(&conf["SCREEN"], &conf["EXTEND_SIDE"], &conf["DISPLAY"], &ctx.env)?;
    match extend::recover(&ctx.env) {
        Ok(true) => say("extend: removed the TV screen a previous session left behind"),
        Ok(false) => {}
        Err(e) => say(&format!("extend: the TV screen a previous session left behind was not removed: {e}")),
    }
    // measured only after the recovers above: a screen mode or TV screen a crashed session left behind would
    // otherwise give the wrong size (a cropped picture). Unknown MONITOR fails here, before joining; on Wayland the
    // portal picks
    let geometry = match mode {
        "x11" => capture::monitor_geometry(&capture::x11_monitors(&conf["DISPLAY"], &ctx.env), &conf["MONITOR"])?,
        _ => None,
    };
    let shown = geometry
        .as_ref()
        .map(|g| format!(" monitor {} {}x{}+{}+{}", g.name, g.width, g.height, g.x, g.y))
        .unwrap_or_default();
    say(&format!("capture: {mode}{shown}, name on TV: {}", conf["NAME"]));
    let mut cast = None;
    if mode == "wayland" {
        // the portal may ask the user to pick a screen: do it before joining
        status("sharing", "");
        let mut c = ScreenCast::new()?;
        // SCREEN=extend: a new screen from the compositor (GNOME, KDE), of the TV's likely size
        let want = (extender.screen == "extend").then(|| rokast_core::wayland::virtual_size(&conf["RES"]));
        c.open(&ctx.env, want)?;
        if want.is_some() {
            say(&rokast_core::wayland::extend_note(c.virt));
        }
        say(&format!("pipewire: node {}", c.node));
        if let Some(note) = rokast_core::wayland::no_pw_dump_note(&ctx.env) {
            say(note);
        }
        cast = Some(c);
    }
    if link == "direct" {
        // checked before joining: a dead control socket is not something a second round would fix
        stop::check()?; // before it asks for the password
        let found = ctrl::find(&ctx.env);
        stop::check()?; // while it waited for the password
        *dev = Some(found?.dev);
    }
    let way = match link {
        "lan" => Way::Lan,
        "auto" => Way::Auto,
        _ => Way::Direct,
    };
    stop::check()?;
    let radio = Wpa { env: ctx.env.clone(), root: ctx.root.clone() };
    let mut real = RealLink {
        radio,
        dev,
        way,
        auto: way == Way::Auto,
        told: None,
        unheard: false,
        joins: 0,
        target: target.clone(),
        conf,
        geometry,
        rc: enc.rc,
        vaapi_device: enc.device.clone().unwrap_or_else(|| capture::VAAPI_DEVICE.into()),
        cast: cast.as_ref(),
        own,
        router,
        fitter,
        extender,
        lost: false,
    };
    session::join_and_stream(&mut real, &target.name, &say, 2)
}

pub fn run(ctx: &Ctx, args: &[String]) -> ! {
    let mut conf = ctx.load_conf();
    let (name, flag_mac) = parse_args(args).unwrap_or_else(|e| die(&format!("error: {e}")));
    let name = if name.is_empty() { conf["TARGET"].clone() } else { name };
    let mac_first = flag_mac.is_some();
    let mac = flag_mac.unwrap_or_else(|| conf["TV_MAC"].clone());
    if name.is_empty() && mac.trim().is_empty() {
        status("error", "no TV selected");
        die(&format!(
            "no target: `rokast start \"<name>\"`, `rokast start --mac <TV's wireless MAC>`, or set TARGET (or TV_MAC) \
             in {} (see `rokast list`)",
            conf["_file"]
        ));
    }
    let mode = ctx.capture_mode(&conf);
    stop::install();
    let session = update::hold_session(&ctx.env); // `rokast update` refuses while this is held
    match &session {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            // before anything else: steps() would undo the running session's sound and screen as a crashed one's
            let e = "another rokast session is running (or still stopping); stop it first";
            status("error", e);
            die(&format!("error: {e}"));
        }
        Err(e) => say(&format!("could not lock {}, going on without: {e}", update::lock_file(&ctx.env).display())),
        Ok(_) => {}
    }
    log_header(ctx, &conf, mode);
    let mut dev = None;
    let res = steps(ctx, &mut conf, mode, (&name, &mac, mac_first), &mut dev);
    let failed = match res {
        Ok(()) => None,
        Err(Fail::Stop) => {
            say("stopping");
            None
        }
        Err(Fail::Err(e)) => {
            status("error", &e);
            Some(e)
        }
    };
    if let Some(d) = dev {
        stop::clean_up(|| Wpa { env: ctx.env.clone(), root: ctx.root.clone() }.disconnect(&d, None));
    }
    drop(session);
    if let Some(e) = failed {
        die(&format!("error: {e}\n{}", support_hint()));
    }
    status("stopped", "");
    exit(0)
}

/// What the TV's own player says once the picture should be there: a black screen shows up here, over Wi-Fi Direct too.
fn report_player(ip: String, over: Arc<AtomicBool>) {
    if ip.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(playing::WAIT);
        if over.load(Ordering::Relaxed) {
            return;
        }
        sessionlog::line(&match playing::report(&ip) {
            Some(r) => format!("tv: player after {} s: {r}", playing::WAIT.as_secs()),
            None => "tv: player: no clear answer".into(),
        });
    });
}

/// Keep this session's log, and begin it with what a report about it needs.
fn log_header(ctx: &Ctx, conf: &Conf, mode: &str) {
    if let Err(e) = sessionlog::start(&ctx.env) {
        return say(&format!("could not keep a log of this session: {e}"));
    }
    sessionlog::line(&format!("rokast {}, capture {mode}", ctx.version()));
    for (k, v) in conf.iter().filter(|(k, _)| !k.starts_with('_')) {
        sessionlog::line(&format!("setting {k}={v}"));
    }
    // it asks lspci and ffmpeg: never make the start, or a stop, wait for that
    let env = ctx.env.clone();
    std::thread::spawn(move || {
        for (k, v) in rokast_core::selftest::system_info(&env) {
            sessionlog::line(&format!("{k}: {v}"));
        }
    });
}

/// What to do when a start fails and the message alone does not explain it.
fn support_hint() -> &'static str {
    "still stuck? run `rokast doctor --report` and attach what it prints to a new issue (the \"Hardware report\" form): \
     https://github.com/papacasper/rokast/issues/new/choose"
}

#[cfg(test)]
mod tests {
    use super::{parse_args, support_hint};

    #[test]
    fn test_failure_hint_names_the_report_command_and_the_issue_form() {
        assert!(support_hint().contains("rokast doctor --report"));
        assert!(support_hint().contains("github.com/papacasper/rokast/issues"));
    }

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_parse_args_name_and_mac() {
        assert_eq!(parse_args(&a(&["start"])).unwrap(), (String::new(), None));
        assert_eq!(parse_args(&a(&["start", "Den"])).unwrap(), ("Den".into(), None));
        let both = ("TV".to_string(), Some("4c:50:dd:21:8b:c4".to_string()));
        assert_eq!(parse_args(&a(&["start", "TV", "--mac", "4c:50:dd:21:8b:c4"])).unwrap(), both);
        assert_eq!(parse_args(&a(&["start", "--mac=4c:50:dd:21:8b:c4", "TV"])).unwrap(), both);
        assert!(parse_args(&a(&["start", "--mac"])).is_err());
        assert!(parse_args(&a(&["start", "a", "b"])).is_err());
    }
}
