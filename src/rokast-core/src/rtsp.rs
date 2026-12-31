//! Wi-Fi Display RTSP *source*, M1..M7 + keepalive (+ fork: the TEARDOWN trigger when we end it), on blocking sockets.
//!
//! The SOURCE (us) listens on TCP 7236 (advertised in our WFD IE); the sink (TV) connects in. We send M1, answer the
//! sink's M2, query its capabilities (M3), pick a format (M4), trigger SETUP (M5), answer SETUP/PLAY (M6/M7), then
//! the caller streams RTP/MPEG-TS to the negotiated port. A reader thread turns the socket into messages; this
//! thread does the protocol and answers the sink's requests whenever they come, also while waiting for a reply.
use crate::capture::RTP_PAYLOAD;
use crate::pyfmt::repr;
use crate::stop::Fail;
use crate::wfd::{format_video_param, level_name, parse_params, Msg, Negotiated, Video};
use crate::wfd::{select_audio, select_video, SAFE};
use crate::wfd::{CRLF, PUBLIC};
use std::cell::Cell;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TICK: Duration = Duration::from_millis(100);
const REPLY: Duration = Duration::from_secs(10);
/// Our keepalive (M16): the first one this long after PLAY, then one every `KEEPALIVE`. Both are under the 60 s a
/// session without `timeout=` lives.
const FIRST_KEEPALIVE: Duration = Duration::from_secs(55);
const KEEPALIVE: Duration = Duration::from_secs(50);
/// Fork: how long a session we end waits for the sink's TEARDOWN (M8) after our TEARDOWN trigger.
const BYE: Duration = Duration::from_secs(2);
/// How long a write may wait for the sink. It only waits when the sink has left thousands of our messages unread.
const SEND: Duration = Duration::from_secs(5);
/// Messages of the sink that wait for us; with more than that, the sink waits.
const QUEUE: usize = 8;
/// Connections we listen to at once until one of them speaks RTSP.
const CALLERS: usize = 8;
/// Opt-in diagnostic (`ROKAST_WFD_PROBE=1`): the extension parameters of [MS-WFDPE], the section after each.
/// Left out: intel_sink_manufacturer_logo (2.1.1.3; up to 76800 characters, more than the largest message we read),
/// wfdx_video_formats (2.7.1.1; a sink that answers it may not be sent wfd_video_formats, which is what we use) and
/// microsoft_teardown_reason (2.2.1.2; something a source sends, not a capability).
pub(crate) const PROBE: [&str; 16] = [
    "intel_friendly_name",                     // 2.1.1.1
    "intel_sink_device_URL",                   // 2.1.1.2
    "intel_sink_manufacturer_name",            // 2.1.1.4
    "intel_sink_model_name",                   // 2.1.1.5
    "intel_sink_version",                      // 2.1.1.6
    "microsoft_diagnostics_capability",        // 2.2.1.1
    "microsoft_format_change_capability",      // 2.3.1.1
    "microsoft_latency_management_capability", // 2.4.1.1
    "wfd_idr_request_capability",              // 2.6.1.1
    "microsoft_video_formats",                 // 2.7.1.2
    "microsoft_custom_video_formats",          // 2.7.1.3
    "microsoft_rtcp_capability",               // 2.8.1.1
    "microsoft_color_space_conversion",        // 2.9.1.1
    "microsoft_max_bitrate",                   // 2.10.1.1
    "microsoft_multiscreen_projection",        // 2.11.1.1
    "microsoft_audio_mute",                    // 2.12.1.1
];
/// Unanswered questions after which the probe gives up: together they stay under the sink's session timeout (30 s).
const PROBE_SILENCES: u32 = 2;

/// `ROKAST_WFD_PROBE=1` (also `true`, `yes`, `on`). Anything else, including unset, is off.
pub fn probe_enabled(env: &crate::Env) -> bool {
    crate::timing::switched_on(env, "ROKAST_WFD_PROBE")
}

/// Called every tick with "is the stream playing": an Err ends the session (stop, DHCP failed, no PLAY in time).
pub type Poll<'a> = dyn FnMut(bool) -> Result<(), Fail> + 'a;
/// Called on PLAY with what was negotiated, the sink's address and our RTP port.
pub type OnPlay<'a> = dyn FnMut(&Negotiated, &str, u16) -> Result<(), String> + 'a;

/// The sink's connection and its address.
pub type Sink = (Conn, String);

fn random_in(lo: u64, hi: u64) -> u64 {
    lo + RandomState::new().build_hasher().finish() % (hi - lo)
}

/// Listen on :port of `device` (SO_BINDTODEVICE, so the listener can be up before DHCP finishes without being
/// reachable from the LAN; the Roku connects ~0.5 s after its lease and gives up after ~4 s), or of `ip`.
pub fn listen(port: u16, device: Option<&str>, ip: &str) -> std::io::Result<TcpListener> {
    let Some(dev) = device else { return TcpListener::bind((ip, port)) };
    #[cfg(target_os = "freebsd")] // it has no SO_BINDTODEVICE, and no Wi-Fi Direct, which is what asks for it
    return Err(std::io::Error::other(format!("cannot listen on {dev} alone on FreeBSD")));
    #[cfg(not(target_os = "freebsd"))]
    // SAFETY: plain socket calls on a descriptor we create; on any failure it is closed before returning.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fail = |fd| {
            let e = std::io::Error::last_os_error();
            libc::close(fd);
            Err(e)
        };
        let one: libc::c_int = 1;
        let sz = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        if libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, &one as *const _ as *const libc::c_void, sz) < 0
            || libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_BINDTODEVICE,
                dev.as_ptr() as *const libc::c_void,
                dev.len() as libc::socklen_t,
            ) < 0
        {
            return fail(fd);
        }
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        let alen = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        if libc::bind(fd, &addr as *const _ as *const libc::sockaddr, alen) < 0 || libc::listen(fd, 8) < 0 {
            return fail(fd);
        }
        Ok(std::os::fd::FromRawFd::from_raw_fd(fd))
    }
}

/// The connection to the sink while a session runs.
pub struct Conn {
    w: TcpStream,
    rx: Receiver<std::io::Result<Msg>>, // an Err is the last one
    first: Option<Msg>,                 // what showed that this is the sink
    m2_seen: bool,
    playing: bool,
    paused: bool, // PAUSE stopped the stream; the session goes on
    teardown: bool,
    set_up: bool,  // SETUP was answered: the session id exists
    closed: bool,  // the sink closed the connection
    aborted: bool, // the poll ended it, or we did
}

impl Drop for Conn {
    fn drop(&mut self) {
        let _ = self.w.shutdown(std::net::Shutdown::Both); // also ends its reader thread
    }
}

pub struct Source<'a> {
    prefs: Vec<String>,
    log: &'a dyn Fn(&str),
    cseq: i64,
    session: String,
    ssrc: u32,
    pub server_port: u16,
    pub local_ip: String,
    pub negotiated: Option<Negotiated>,
    /// Log the TV's keyframe requests (ROKAST_RTCP_LOG); they are answered the same either way.
    pub log_requests: bool,
    /// Set when the TV asks for a keyframe, for a sender that can make one.
    pub idr: Arc<AtomicBool>,
    /// Whether there is an AAC encoder; without one a sink that offers LPCM gets LPCM.
    pub aac: bool,
    keepalive: (Duration, Duration), // the first, then each next (tests shorten them)
    pub probe: bool,                 // ask for the extension parameters once the picture plays, and log the answers
    reply_wait: Duration,
}

impl<'a> Source<'a> {
    pub fn new(prefs: Vec<String>, log: &'a dyn Fn(&str)) -> Self {
        Source {
            prefs,
            log,
            cseq: 0,
            session: random_in(10_000_000, 100_000_000).to_string(),
            ssrc: random_in(1, u64::from(u32::MAX)) as u32,
            server_port: random_in(20000, 30000) as u16,
            local_ip: String::new(),
            negotiated: None,
            log_requests: false,
            idr: Arc::default(),
            aac: true,
            keepalive: (FIRST_KEEPALIVE, KEEPALIVE),
            probe: false,
            reply_wait: REPLY,
        }
    }

    /// Accept the sink's connection and run the session until it ends (Ok) or the poll ends it (its Err).
    pub fn serve(&mut self, l: &TcpListener, poll: &mut Poll, on_play: &mut OnPlay) -> Result<(), Fail> {
        let sink = self.accept(l, None, &Cell::new(false), poll)?;
        self.run(sink, poll, on_play)
    }

    /// Wait for the sink. With `only` set, whoever else connects is refused: over the home network (LINK=lan) others can
    /// reach the port too, and only the TV gets the picture. `came` is set at its first connection, before it speaks.
    pub fn accept(
        &mut self,
        l: &TcpListener,
        only: Option<&str>,
        came: &Cell<bool>,
        poll: &mut Poll,
    ) -> Result<Sink, Fail> {
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        self.cseq += 1; // of M1, which everybody who connects gets
        self.first_to_speak(l, only, came, poll)
    }

    /// The session with the sink that `accept` gave.
    pub fn run(&mut self, (mut c, sink_ip): Sink, poll: &mut Poll, on_play: &mut OnPlay) -> Result<(), Fail> {
        self.local_ip = c.w.local_addr().map(|a| a.ip().to_string()).unwrap_or_default();
        let res = self.session(&mut c, &sink_ip, poll, on_play);
        if c.m2_seen && !c.teardown && !c.closed {
            self.goodbye(&mut c);
        }
        res
    }

    /// The first connection that says something in RTSP is the sink. One that is silent, says something else or hangs
    /// up doesn't keep the TV out.
    fn first_to_speak(
        &self,
        l: &TcpListener,
        only: Option<&str>,
        came: &Cell<bool>,
        poll: &mut Poll,
    ) -> Result<Sink, Fail> {
        let mut callers: Vec<Sink> = vec![];
        let mut refused = false;
        loop {
            let mut pause = Duration::from_millis(50);
            match l.accept() {
                Ok((_, peer)) if only.is_some_and(|tv| tv != peer.ip().to_string()) => {
                    if !std::mem::replace(&mut refused, true) {
                        (self.log)(&format!("wfd: {} is not the TV, refused", peer.ip()));
                        // once, or it fills the log
                    }
                    pause = Duration::ZERO; // many of them don't hold the TV up
                }
                Ok((s, peer)) => {
                    came.set(true);
                    if callers.len() == CALLERS {
                        callers.remove(0);
                    }
                    let ip = peer.ip().to_string();
                    (self.log)(&format!("wfd: sink {ip} connected"));
                    callers.push((self.open(s)?, ip));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(format!("wfd: accept: {e}").into()),
            }
            poll(false)?;
            std::thread::sleep(pause);
            let mut i = 0;
            while i < callers.len() {
                match callers[i].0.rx.try_recv() {
                    Ok(Ok(m)) if m.start.contains("RTSP/") => {
                        let (mut c, ip) = callers.swap_remove(i);
                        c.first = Some(m);
                        return Ok((c, ip));
                    }
                    Ok(Ok(_)) | Err(TryRecvError::Empty) => i += 1,
                    Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                        let (_, ip) = callers.remove(i);
                        (self.log)(&format!("wfd: {ip} hung up, or sent something that isn't RTSP"));
                    }
                }
            }
        }
    }

    /// Start reading from a new connection, and send it M1.
    fn open(&self, s: TcpStream) -> Result<Conn, Fail> {
        s.set_nonblocking(false).and_then(|()| s.set_write_timeout(Some(SEND))).map_err(|e| e.to_string())?;
        let r = s.try_clone().map_err(|e| e.to_string())?;
        let (tx, rx) = sync_channel(QUEUE);
        std::thread::spawn(move || {
            let mut r = BufReader::new(r);
            loop {
                let m = Msg::read(&mut r);
                let last = m.is_err();
                if tx.send(m).is_err() || last {
                    break;
                }
            }
        });
        let mut c = Conn {
            w: s,
            rx,
            first: None,
            m2_seen: false,
            playing: false,
            paused: false,
            teardown: false,
            set_up: false,
            closed: false,
            aborted: false,
        };
        let m1 = [("CSeq", self.cseq.to_string()), ("Require", "org.wfa.wfd1.0".into())];
        let _ = self.send(&mut c, &Self::head("OPTIONS * RTSP/1.0", &m1, "")); // gone already: its reader says so
        Ok(c)
    }

    fn session(&mut self, c: &mut Conn, sink_ip: &str, poll: &mut Poll, on_play: &mut OnPlay) -> Result<(), Fail> {
        if let Err(e) = self.negotiate(c, sink_ip, poll, on_play) {
            if e == Fail::Stop || c.aborted {
                return Err(e);
            }
            if c.closed {
                (self.log)("wfd: sink closed the connection");
                return Ok(());
            }
            (self.log)(&format!("wfd: negotiation failed: {}", msg(&e))); // the sink may still go on; else poll ends it
        }
        let mut keepalive = Instant::now() + self.keepalive.0;
        let mut probe = self.probe;
        while !c.teardown {
            if probe && c.playing {
                probe = false;
                self.probe_extensions(c, sink_ip, poll, on_play)?;
                continue; // it may have ended the session
            }
            if (c.playing || c.paused) && Instant::now() >= keepalive {
                if let Err(e) =
                    self.request(c, "GET_PARAMETER", "rtsp://localhost/wfd1.0", &[], "", sink_ip, poll, on_play)
                {
                    if e == Fail::Stop || c.aborted {
                        return Err(e);
                    }
                    let why = if c.closed {
                        "sink closed the connection".into()
                    } else {
                        format!("keepalive failed: {}", msg(&e))
                    };
                    (self.log)(&format!("wfd: {why}"));
                    return Ok(());
                }
                keepalive = Instant::now() + self.keepalive.1;
            }
            match self.next(c, TICK, poll) {
                Ok(Some(m)) if m.is_request() => {
                    let was_playing = c.playing;
                    self.handle(c, &m, sink_ip, on_play)?;
                    if c.playing && !was_playing {
                        keepalive = Instant::now() + self.keepalive.0;
                    }
                }
                Ok(_) => {} // a late reply, or nothing this tick
                Err(e) if e == Fail::Stop || c.aborted => return Err(e),
                Err(_) => {
                    (self.log)("wfd: sink closed the connection");
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Fork: end a session from our side the way Android does: M5 with `wfd_trigger_method: TEARDOWN`, then answer
    /// the sink's M8 TEARDOWN, for at most `BYE`. Without it some Roku TVs refuse the next session (DHCP times out,
    /// Wi-Fi Direct stops advertising) until they are restarted (upstream issue #18). Not polled: the stop flag or
    /// the error that ended the session is already set, and the P2P group is removed only after this returns.
    fn goodbye(&mut self, c: &mut Conn) {
        self.cseq += 1;
        let h = [("CSeq", self.cseq.to_string())];
        let req = Self::head("SET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0", &h, "wfd_trigger_method: TEARDOWN\r\n");
        if self.send(c, &req).is_err() {
            return;
        }
        let end = Instant::now() + BYE;
        while !c.teardown {
            let left = end.saturating_duration_since(Instant::now());
            // no time left: also when there is always one more message
            let got = if left.is_zero() { Err(RecvTimeoutError::Timeout) } else { c.rx.recv_timeout(left) };
            match got {
                Ok(Ok(m)) if m.method() == "TEARDOWN" => {
                    let _ = self.respond(c, &m, &[("Session", self.session.clone())]);
                    c.teardown = true;
                }
                Ok(Ok(m)) if m.is_request() => {
                    let _ = self.respond(c, &m, &[]); // a keepalive or IDR request in between; no new SETUP/PLAY
                }
                Ok(Ok(_)) => {} // the reply to our trigger
                Err(RecvTimeoutError::Timeout) => {
                    (self.log)(&format!("wfd: the sink did not tear down within {} s", BYE.as_secs()));
                    return;
                }
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                    (self.log)("wfd: the sink closed the connection on our TEARDOWN trigger");
                    return;
                }
            }
        }
        (self.log)("wfd: the sink tore the session down");
    }

    /// The next message within `wait` (None if none came); polls every tick.
    fn next(&self, c: &mut Conn, wait: Duration, poll: &mut Poll) -> Result<Option<Msg>, Fail> {
        let end = Instant::now() + wait;
        loop {
            if let Err(e) = poll(c.playing) {
                c.aborted = true;
                return Err(e);
            }
            if let Some(m) = c.first.take() {
                return Ok(Some(m));
            }
            let left = end.saturating_duration_since(Instant::now());
            match c.rx.recv_timeout(left.min(TICK)) {
                Ok(Ok(m)) => return Ok(Some(m)),
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
                    c.aborted = true;
                    return Err("the TV sent a message that is too large".into());
                }
                Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                    c.closed = true;
                    return Err("the sink closed the connection".into());
                }
                Err(RecvTimeoutError::Timeout) if left <= TICK => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn send(&self, c: &mut Conn, text: &str) -> Result<(), Fail> {
        c.w.write_all(text.as_bytes()).map_err(|e| {
            c.closed = true;
            if e.kind() == std::io::ErrorKind::WouldBlock {
                c.aborted = true;
                return "the TV stopped reading what we send".into();
            }
            Fail::Err(format!("wfd: send: {e}"))
        })
    }

    fn head(first: &str, h: &[(&str, String)], body: &str) -> String {
        let mut h = h.to_vec();
        if !body.is_empty() {
            h.push(("Content-Type", "text/parameters".into()));
            h.push(("Content-Length", body.len().to_string()));
        }
        let lines: String = h.iter().map(|(k, v)| format!("{k}: {v}{CRLF}")).collect();
        format!("{first}{CRLF}{lines}{CRLF}{body}")
    }

    fn respond(&self, c: &mut Conn, req: &Msg, headers: &[(&str, String)]) -> Result<(), Fail> {
        self.answer(c, req, "200 OK", headers)
    }

    fn answer(&self, c: &mut Conn, req: &Msg, status: &str, headers: &[(&str, String)]) -> Result<(), Fail> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut h = vec![("CSeq", req.cseq().to_string()), ("Date", http_date(now))];
        h.extend_from_slice(headers);
        self.send(c, &Self::head(&format!("RTSP/1.0 {status}"), &h, ""))
    }

    /// Send a request and wait for its reply.
    #[allow(clippy::too_many_arguments)]
    fn request(
        &mut self,
        c: &mut Conn,
        method: &str,
        uri: &str,
        headers: &[(&str, String)],
        body: &str,
        sink_ip: &str,
        poll: &mut Poll,
        on_play: &mut OnPlay,
    ) -> Result<Msg, Fail> {
        self.cseq += 1;
        let mut h = vec![("CSeq", self.cseq.to_string())];
        h.extend_from_slice(headers);
        self.send(c, &Self::head(&format!("{method} {uri} RTSP/1.0"), &h, body))?;
        self.reply(c, method, sink_ip, poll, on_play)
    }

    /// Wait for the reply to our last request, answering the sink's own requests meanwhile.
    fn reply(
        &mut self,
        c: &mut Conn,
        method: &str,
        sink_ip: &str,
        poll: &mut Poll,
        on_play: &mut OnPlay,
    ) -> Result<Msg, Fail> {
        let end = Instant::now() + self.reply_wait;
        while Instant::now() < end {
            match self.next(c, TICK, poll)? {
                Some(m) if !m.is_request() && m.cseq() == self.cseq => {
                    if m.start.split_whitespace().nth(1) != Some("200") {
                        // the sink's words go to the log and the terminal: no control characters, not too many
                        let said: String = m.start.chars().filter(|c| !c.is_control()).take(100).collect();
                        return Err(format!("{method} -> {said}").into());
                    }
                    return Ok(m);
                }
                Some(m) if m.is_request() => {
                    self.handle(c, &m, sink_ip, on_play)?;
                    if c.teardown {
                        return Err(format!("{method}: the sink tore the session down").into());
                    }
                }
                _ => {}
            }
        }
        Err(format!("{method}: no reply in {} s", self.reply_wait.as_secs()).into())
    }

    /// Ask the sink for each of `PROBE`, one GET_PARAMETER each, so a name it can't cope with is the one in the log.
    /// Only after PLAY: the format is settled and the answers are only logged, never used.
    fn probe_extensions(
        &mut self,
        c: &mut Conn,
        sink_ip: &str,
        poll: &mut Poll,
        on_play: &mut OnPlay,
    ) -> Result<(), Fail> {
        // the sink's words go to the log and the terminal: escaped, not too many
        let short = |s: &str| repr(&s.chars().take(200).collect::<String>());
        (self.log)(&format!("wfd probe: asking the TV about {} extension parameters", PROBE.len()));
        let mut silences = 0;
        for name in PROBE {
            let ask = format!("{name}{CRLF}");
            let uri = "rtsp://localhost/wfd1.0";
            let said = match self.request(c, "GET_PARAMETER", uri, &[], &ask, sink_ip, poll, on_play) {
                Ok(resp) => match parse_params(&resp.body).get(name) {
                    Some(v) => short(v),
                    None if resp.body.trim().is_empty() => "not in its answer (200, empty)".into(),
                    None => format!("not in its answer (200): {}", short(resp.body.trim())),
                },
                Err(e) if e == Fail::Stop || c.aborted => {
                    (self.log)(&format!("wfd probe: ended while asking {name}"));
                    return Err(e);
                }
                Err(_) if c.closed || c.teardown => {
                    (self.log)(&format!(
                        "wfd probe: the TV ended the session while asked {name}; unset ROKAST_WFD_PROBE if it repeats"
                    ));
                    return Ok(());
                }
                Err(Fail::Err(e)) if e.starts_with("GET_PARAMETER -> ") => format!("refused: {e}"),
                Err(Fail::Err(e)) if e.starts_with("GET_PARAMETER: no reply") => {
                    silences += 1;
                    e
                }
                Err(e) => return Err(e), // not about the question: a SETUP or PLAY in between failed
            };
            (self.log)(&format!("wfd probe: {name}: {said}"));
            if silences == PROBE_SILENCES {
                (self.log)("wfd probe: the TV does not answer; not asking the rest");
                return Ok(());
            }
        }
        (self.log)("wfd probe: done");
        Ok(())
    }

    /// Answer one request from the sink.
    fn handle(&mut self, c: &mut Conn, m: &Msg, sink_ip: &str, on_play: &mut OnPlay) -> Result<(), Fail> {
        // a request for a session other than ours (an id may come with parameters after a ";")
        let named = m.headers.get("session").map(|s| s.split(';').next().unwrap_or("").trim());
        if named.is_some_and(|id| id != self.session) {
            return self.answer(c, m, "454 Session Not Found", &[]);
        }
        match m.method() {
            "OPTIONS" => {
                // M2 (sink -> source)
                let required = m.headers.get("require").map(String::as_str).unwrap_or("");
                let unknown: Vec<&str> =
                    required.split(',').map(str::trim).filter(|r| !r.is_empty() && *r != "org.wfa.wfd1.0").collect();
                if !unknown.is_empty() {
                    let unsupported = [("Unsupported", unknown.join(", "))];
                    return self.answer(c, m, "551 Option not supported", &unsupported);
                }
                self.respond(c, m, &[("Public", PUBLIC.into())])?;
                c.m2_seen = true;
            }
            "SETUP" => {
                // M6
                let t = m.headers.get("transport").map(String::as_str).unwrap_or("");
                let port = t
                    .split("client_port=")
                    .nth(1)
                    .and_then(|p| p.split(|ch: char| !ch.is_ascii_digit()).next().and_then(|d| d.parse::<u16>().ok()));
                if port == Some(0) {
                    (self.log)("wfd: the sink's SETUP asks for RTP port 0, which nothing can be sent to; ignoring it");
                }
                let port = port.filter(|p| *p != 0); // as if it had named none: the port from its capabilities
                let rtp = match (&mut self.negotiated, port) {
                    (Some(n), Some(p)) => {
                        n.rtp_port = p;
                        p
                    }
                    (Some(n), None) => n.rtp_port,
                    (None, p) => p.unwrap_or(0),
                };
                let profile = rtp_profile(t);
                let transport = format!(
                    "{profile};unicast;client_port={rtp};server_port={};ssrc={:08x}",
                    self.server_port, self.ssrc
                );
                let headers = [
                    ("Session", self.session.clone()), // no timeout=: the default of 60 s
                    ("Blocksize", RTP_PAYLOAD.to_string()),
                    ("Transport", transport),
                ];
                self.respond(c, m, &headers)?;
                c.set_up = true;
            }
            "PLAY" => {
                // M7
                self.respond(c, m, &[("Session", self.session.clone())])?;
                if c.playing {
                    return Ok(()); // sent again: the stream is already running
                }
                let n = self.negotiated.clone().ok_or("PLAY before the format was negotiated")?;
                (c.playing, c.paused) = (true, false);
                on_play(&n, sink_ip, self.server_port)?;
            }
            "PAUSE" => {
                // the poll sees "not playing" and stops the stream; the next PLAY starts it again
                self.respond(c, m, &[("Session", self.session.clone())])?;
                if c.playing {
                    (c.playing, c.paused) = (false, true);
                }
            }
            "TEARDOWN" => {
                self.respond(c, m, &[("Session", self.session.clone())])?;
                c.teardown = true;
            }
            _ => {
                // GET/SET_PARAMETER (keepalive, IDR request)
                if m.body.contains("wfd_idr_request") {
                    self.idr.store(true, Ordering::Relaxed);
                }
                if self.log_requests && m.body.contains("wfd_idr_request") {
                    (self.log)("wfd: the TV asks for a keyframe (wfd_idr_request)");
                }
                let session = [("Session", self.session.clone())];
                self.respond(c, m, if c.set_up { &session } else { &[] })?
            }
        }
        Ok(())
    }

    fn negotiate(&mut self, c: &mut Conn, sink_ip: &str, poll: &mut Poll, on_play: &mut OnPlay) -> Result<(), Fail> {
        let wfd1 = "rtsp://localhost/wfd1.0";
        self.reply(c, "OPTIONS", sink_ip, poll, on_play)?; // to M1, sent when it connected
        let end = Instant::now() + REPLY; // M2 from the sink
        while !c.m2_seen {
            if Instant::now() >= end {
                return Err("no OPTIONS (M2) from the sink in 10 s".into());
            }
            if let Some(m) = self.next(c, TICK, poll)? {
                if m.is_request() {
                    self.handle(c, &m, sink_ip, on_play)?;
                }
            }
        }
        let mut ask = "wfd_video_formats\r\nwfd_audio_codecs\r\nwfd_client_rtp_ports\r\n".to_string();
        if self.log_requests {
            ask.extend(ASKED_FOR_THE_LOG.map(|name| format!("{name}\r\n")));
        }
        let resp = self.request(c, "GET_PARAMETER", wfd1, &[], &ask, sink_ip, poll, on_play)?; // M3
        let caps = parse_params(&resp.body);
        let shown: Vec<String> = (resp.body.lines().filter_map(|l| l.split_once(':')))
            .filter(|(k, _)| caps.contains_key(k.trim()))
            .map(|(k, _)| format!("{}: {}", repr(k.trim()), repr(&caps[k.trim()]))) // in the sink's order, like a dict
            .collect();
        (self.log)(&format!("wfd: sink caps {{{}}}", shown.join(", ")));
        if self.log_requests {
            for name in ASKED_FOR_THE_LOG {
                let said = caps.get(name).map_or("nothing (not answered)".to_string(), |v| repr(v));
                (self.log)(&format!("wfd: the TV says {name}: {said}"));
            }
        }
        let formats = caps.get("wfd_video_formats").map(String::as_str).unwrap_or("");
        let (video, guessed) = select_video(formats, &self.prefs).map_err(|e| e.0)?;
        if guessed {
            (self.log)("wfd: the TV names no video format we can read; sending the one every TV must take");
        }
        let codecs = caps.get("wfd_audio_codecs").map(String::as_str).unwrap_or("");
        let audio = select_audio(codecs, self.aac);
        let ports = caps.get("wfd_client_rtp_ports").map(String::as_str).unwrap_or("");
        let port = ports
            .split_whitespace()
            .collect::<Vec<_>>()
            .windows(2)
            .find_map(|p| p[0].parse::<u16>().ok().filter(|n| *n != 0 && p[1].parse::<u32>().is_ok()))
            .unwrap_or(1028);
        let profile = rtp_profile(ports);
        let mut said = self.offer(c, video, audio, port, profile, sink_ip, poll, on_play); // M4
        let safe = (SAFE, "LPCM");
        if matches!(&said, Err(Fail::Err(e)) if e.starts_with("SET_PARAMETER ->")) && (video, audio) != safe {
            (self.log)("wfd: the TV refused that; offering what every TV must take");
            let audio = select_audio(codecs, false);
            said = self.offer(c, SAFE, audio, port, profile, sink_ip, poll, on_play);
        }
        let said = said?;
        let trigger = "wfd_trigger_method: SETUP\r\n";
        self.request(c, "SET_PARAMETER", wfd1, &[], trigger, sink_ip, poll, on_play)?; // M5
        (self.log)(&said);
        Ok(())
    }

    /// M4: tell the sink what it is getting. The line to log once it has been told to set up.
    #[allow(clippy::too_many_arguments)]
    fn offer(
        &mut self,
        c: &mut Conn,
        (bit, (w, h, fps), prof, level): Video,
        audio: &str,
        port: u16,
        profile: &str,
        sink_ip: &str,
        poll: &mut Poll,
        on_play: &mut OnPlay,
    ) -> Result<String, Fail> {
        let audio_param = if audio == "AAC" { "AAC 00000001 00" } else { "LPCM 00000002 00" };
        let vp = format_video_param(bit, prof, level);
        let kind = if prof == 1 { "baseline" } else { "high" };
        let mut n = Negotiated::new(w, h, fps, kind, level_name(level).unwrap_or("4.0"), audio, port);
        n.video_param = vp.clone();
        n.ssrc = self.ssrc;
        let body = format!(
            "wfd_video_formats: {vp}\r\nwfd_audio_codecs: {audio_param}\r\n\
             wfd_presentation_URL: rtsp://{}/wfd1.0/streamid=0 none\r\n\
             wfd_client_rtp_ports: {profile};unicast {port} 0 mode=play\r\n",
            self.local_ip
        );
        let said = format!("wfd: negotiated {w}x{h}@{fps} {} L{} {audio}", n.profile, n.level);
        self.negotiated = Some(n);
        self.request(c, "SET_PARAMETER", "rtsp://localhost/wfd1.0", &[], &body, sink_ip, poll, on_play)?;
        Ok(said)
    }
}

/// Extensions rokast does not use, asked in M3 only with ROKAST_RTCP_LOG on, to learn whether a TV declares them.
const ASKED_FOR_THE_LOG: [&str; 2] = ["wfd_idr_request_capability", "wfd_uibc_capability"];

/// The sink's RTP profile, from its Transport header or wfd_client_rtp_ports.
fn rtp_profile(said: &str) -> &'static str {
    if said.trim_start().starts_with("RTP/AVPF") {
        "RTP/AVPF/UDP"
    } else {
        "RTP/AVP/UDP"
    }
}

/// An RTSP Date header (RFC 1123, GMT) for a time in seconds since 1970.
fn http_date(secs: u64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let t = secs as libc::time_t;
    // SAFETY: gmtime_r only reads `t` and fills `tm`, both ours; all zeroes is a valid tm.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&t, &mut tm);
        tm
    };
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        DAYS[tm.tm_wday as usize % 7],
        tm.tm_mday,
        MONTHS[tm.tm_mon as usize % 12],
        tm.tm_year + 1900,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn msg(f: &Fail) -> String {
    match f {
        Fail::Stop => "stopped".into(),
        Fail::Err(e) => e.clone(),
    }
}

#[cfg(test)]
#[path = "rtsp_tests.rs"]
mod tests;
