//! The own sender as `rokast start` and `selftest` use it (SENDER=own). Built without the `own-sender` feature, it
//! says so and ffmpeg sends.

use super::stream::Running;
use crate::capture::Monitor;
use crate::wfd::Negotiated;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone)]
pub enum Screen {
    X11 {
        display: String,
        monitor: Option<Monitor>,
    },
    Wayland {
        fd: i32,
        node: u32,
        virt: Option<(u32, u32)>,
    },
    /// Any other source, in gst-launch words (the tests' test picture).
    Source(String),
}

#[derive(Clone)]
pub struct Setup {
    pub screen: Screen,
    /// The PulseAudio source to record; None: no sound.
    pub sound: Option<String>,
    pub audio_delay_ms: i32,
    /// Video bits per second (BITRATE).
    pub bitrate: u64,
    /// Send from this UDP port (and the next one for RTCP).
    pub port: u16,
    pub tv: SocketAddr,
    /// Log the TV's receiver reports (ROKAST_RTCP_LOG).
    pub log_reports: bool,
    /// Set when the TV asks for a keyframe.
    pub key: Arc<AtomicBool>,
    /// The Wi-Fi Direct group's interface, to follow its speed, and whether the card is also on another channel.
    pub link: Option<(String, bool)>,
}

/// What `check` found on this computer.
#[derive(Clone, Copy)]
pub struct Ready {
    pub encoder: &'static str,
    pub aac: bool,
}

/// `SENDER`: true for rokast's own sender.
pub fn chosen(value: &str) -> Result<bool, String> {
    match value {
        "" | "ffmpeg" => Ok(false),
        "own" => Ok(true),
        other => Err(format!("SENDER must be ffmpeg or own (got {})", crate::pyfmt::repr(other))),
    }
}

#[cfg(not(feature = "own-sender"))]
const NOT_BUILT: &str = "this rokast is built without its own sender (cargo feature own-sender)";

/// Whether the own sender can run here, with the `ENCODER` setting `wanted`.
#[cfg(not(feature = "own-sender"))]
pub fn check(_wanted: &str, _wayland: bool) -> Result<Ready, String> {
    Err(NOT_BUILT.into())
}

#[cfg(not(feature = "own-sender"))]
pub fn start(_ready: Ready, _setup: &Setup, _n: &Negotiated) -> Result<Running, String> {
    Err(NOT_BUILT.into())
}

#[cfg(feature = "own-sender")]
pub use built::{check, start};

#[cfg(feature = "own-sender")]
mod built {
    use super::*;
    use crate::send::gst::{self, Capture, Plan};
    use crate::send::rate::{for_link, tx_bitrate};
    use crate::send::rtp::Sender;
    use crate::send::stream::Stream;
    use crate::send::ts::{Audio, Muxer};
    use std::sync::atomic::AtomicU64;
    use std::sync::Weak;
    use std::time::Duration;

    /// Whether the own sender can run here, with the `ENCODER` setting `wanted`.
    pub fn check(wanted: &str, wayland: bool) -> Result<Ready, String> {
        let encoder = gst::pick_encoder(wanted)?;
        let source = if wayland { "pipewiresrc" } else { "ximagesrc" };
        let needed =
            [source, "videorate", "videoconvert", "videoscale", "h264parse", "appsink", "pulsesrc", "audioresample"];
        let missing: Vec<&str> = needed.into_iter().filter(|e| !gst::have(e)).collect();
        if !missing.is_empty() {
            return Err(format!("GStreamer elements missing: {}", missing.join(", ")));
        }
        Ok(Ready { encoder, aac: gst::has_aac() })
    }

    fn screen(screen: &Screen, fps: u32) -> String {
        match screen {
            Screen::X11 { display, monitor } => {
                let area = monitor.as_ref().map_or(String::new(), |m| {
                    let (right, bottom) = (m.x + m.width as i32 - 1, m.y + m.height as i32 - 1);
                    format!(" startx={} starty={} endx={right} endy={bottom}", m.x, m.y)
                });
                format!(
                    "ximagesrc display-name=\"{display}\" use-damage=false show-pointer=true{area} \
                     ! video/x-raw,framerate={fps}/1"
                )
            }
            Screen::Wayland { fd, node, virt } => crate::wayland::source_words(*fd, *node, fps, *virt),
            Screen::Source(words) => words.clone(),
        }
    }

    /// Once a second, what the link to the TV is good for; ends with the stream.
    fn follow(iface: String, shared: bool, to: Weak<AtomicU64>) {
        std::thread::spawn(move || {
            while let Some(to) = to.upgrade() {
                let argv = ["iw", "dev", &iface, "station", "dump"];
                let said = crate::proc::run(&argv, &[], Duration::from_secs(5));
                if let Some(tx) = said.and_then(|out| tx_bitrate(&out.stdout)) {
                    to.store(for_link(tx, shared), Ordering::Relaxed);
                }
                drop(to);
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    pub fn start(ready: Ready, setup: &Setup, n: &Negotiated) -> Result<Running, String> {
        let aac = n.audio == "AAC";
        let plan = Plan {
            video: screen(&setup.screen, n.fps),
            audio: setup.sound.as_ref().map(|source| {
                format!("pulsesrc device=\"{source}\" buffer-time=40000 latency-time=10000 provide-clock=false")
            }),
            aac,
            width: n.width,
            height: n.height,
            fps: n.fps,
            high: n.profile != "baseline",
            level: n.level.clone(),
            bitrate: setup.bitrate,
        };
        let sender = Sender::new(setup.port, setup.tv, n.ssrc).map_err(|e| format!("send to the TV: {e}"))?;
        let mux = Muxer::new(setup.sound.is_some().then_some(if aac { Audio::Aac } else { Audio::Lpcm }));
        let capture = Capture::start(&plan, ready.encoder)?;
        let bitrate = gst::within_level(&n.level, setup.bitrate);
        let mut stream = Stream::new(capture, mux, sender, bitrate, setup.audio_delay_ms.into());
        stream.log_reports = setup.log_reports;
        if let Some((iface, shared)) = setup.link.clone() {
            follow(iface, shared, Arc::downgrade(&stream.link));
        }
        Ok(Running::start(stream, setup.key.clone()))
    }
}

/// `seconds` of the stream as a TV on this computer would get it: the transport stream, RTP headers taken off.
pub fn record(ready: Ready, setup: &Setup, n: &Negotiated, seconds: u32) -> Result<Vec<u8>, String> {
    use std::time::{Duration, Instant};
    let said = |e: std::io::Error| format!("loopback: {e}");
    let tv = std::net::UdpSocket::bind("127.0.0.1:0").map_err(said)?;
    tv.set_read_timeout(Some(Duration::from_millis(500))).map_err(said)?;
    let setup = Setup { tv: tv.local_addr().map_err(said)?, port: 0, ..setup.clone() };
    // until the stream has ended and nothing more comes: a PipeWire source may take a while to give its first frame
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let ended = done.clone();
    let receiver = std::thread::spawn(move || {
        let (mut got, mut buf) = (Vec::new(), [0; 2048]);
        loop {
            match tv.recv_from(&mut buf) {
                Ok((len, _)) => got.extend_from_slice(buf.get(12..len).unwrap_or(&[])),
                Err(_) if ended.load(Ordering::Relaxed) => return got,
                Err(_) => {}
            }
        }
    });
    let started = start(ready, &setup, n);
    let mut running = match started {
        Ok(running) => running,
        Err(why) => {
            done.store(true, Ordering::Relaxed);
            return Err(why);
        }
    };
    let t0 = Instant::now();
    let failed = loop {
        if let Err(e) = running.check(&|_| {}) {
            break Some(e);
        }
        if t0.elapsed() >= Duration::from_secs(seconds.into()) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(running);
    done.store(true, Ordering::Relaxed);
    let got = receiver.join().map_err(|_| "loopback: the receiver stopped")?;
    failed.map_or(Ok(got), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sender_is_ffmpeg_unless_own_is_asked_for() {
        assert_eq!(chosen("ffmpeg"), Ok(false));
        assert_eq!(chosen(""), Ok(false));
        assert_eq!(chosen("own"), Ok(true));
        assert_eq!(chosen("Own"), Err("SENDER must be ffmpeg or own (got 'Own')".into()));
    }
}
