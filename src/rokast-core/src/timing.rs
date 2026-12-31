//! Opt-in stage timing (`ROKAST_TIMING=1`).
//!
//! The mirror delay is capture, then encode, then the send, then whatever the TV buffers. This logs the first
//! three once a second so a hardware report can say which one is large. It reads GStreamer's latency tracer
//! (Wayland) and ffmpeg's `-debug_ts` lines, and the bytes waiting in the pipe between them. Nothing here is on
//! unless the variable is set: the logs are noisy and the tracer is not free.
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::time::{Duration, Instant};

use crate::Env;

const SUMMARY_EVERY: Duration = Duration::from_secs(1);
const MAX_PENDING: usize = 90; // a few seconds of video pts waiting to be matched; then the oldest is dropped

/// `ROKAST_TIMING=1` (also `true`, `yes`, `on`). Anything else, including unset, is off.
pub fn enabled(env: &Env) -> bool {
    switched_on(env, "ROKAST_TIMING")
}

/// The same test for any opt-in switch.
pub fn switched_on(env: &Env, name: &str) -> bool {
    matches!(
        env.get(name).map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

/// Environment for the GStreamer capture process. The latency tracer prints how long a buffer sat in an element
/// (a queue's number is how long the frame waited there) and across the whole chain.
pub fn gst_env() -> [(&'static str, &'static str); 2] {
    [("GST_TRACERS", "latency(flags=pipeline+element)"), ("GST_DEBUG", "GST_TRACER:7")]
}

/// One parsed ffmpeg `-debug_ts` video line. `stage` is `demux` (frame read), `encode` (packet out of the encoder)
/// or `send` (packet handed to the muxer, which writes the UDP datagram).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsMark {
    pub stage: &'static str,
    pub pts: String,
    pub pts_time: String,
}

/// `pkt_pts:` / `pkt_pts_time:` value, up to the next space.
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.split_once(key)?.1;
    Some(rest.split_whitespace().next().unwrap_or(""))
}

/// A video `-debug_ts` line, if this is one. Audio and the `encoder <-` frame line are ignored: the encode stamp
/// is `encoder ->` (packet produced) and the send stamp is `muxer <-`.
pub fn parse_debug_ts(line: &str) -> Option<TsMark> {
    if field(line, "type:")? != "video" {
        return None;
    }
    let stage = if line.contains("muxer <-") {
        "send"
    } else if line.contains("encoder ->") {
        "encode"
    } else if line.contains("demuxer+ffmpeg ->") || line.contains("demuxer ->") {
        "demux"
    } else {
        return None;
    };
    Some(TsMark {
        stage,
        pts: field(line, "pkt_pts:")?.to_string(),
        pts_time: field(line, "pkt_pts_time:")?.to_string(),
    })
}

/// ffmpeg's own per-frame latency (ffmpeg 7.1+): `muxer <-` lines end in `latency(total:72.3ms, encode 70.2ms/97%)`,
/// listing the slowest stages. Only video (`vost#`). Its frame numbering differs per stage, so this is the only
/// reliable per-frame figure on new ffmpeg; older ffmpeg has no `latency(` and falls back to [`parse_debug_ts`].
#[derive(Debug, Clone, PartialEq)]
pub struct MuxLatency {
    pub total_ms: f64,
    /// The slowest stage named, and its milliseconds (`encode`, `demux-decode`, `filter-encode`, ...).
    pub slowest: Option<(String, f64)>,
}

pub fn parse_mux_latency(line: &str) -> Option<MuxLatency> {
    if !line.contains("muxer <-") || !line.contains("vost#") {
        return None;
    }
    let inner = line.split_once("latency(")?.1.split(')').next()?;
    let mut parts = inner.split(", ");
    let total_ms: f64 = parts.next()?.strip_prefix("total:")?.strip_suffix("ms")?.parse().ok()?;
    let slowest = parts
        .filter_map(|p| {
            let (name, rest) = p.rsplit_once(' ')?;
            let ms: f64 = rest.split("ms").next()?.parse().ok()?;
            Some((name.trim_end_matches(':').to_string(), ms))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1));
    Some(MuxLatency { total_ms, slowest })
}

/// Any `-debug_ts` stage line (video or audio, every stage): folded or dropped, never forwarded line by line.
fn is_debug_ts(line: &str) -> bool {
    line.contains("pts_time:") && (line.contains(" -> ") || line.contains(" <- "))
}

/// A GStreamer latency-tracer record: nanoseconds a buffer took, and the element names at each end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GstLatency {
    pub src: String,
    pub sink: String,
    pub time_ns: u64,
}

/// `key=(string)value` — `src-element-id` must not match a search for `src-element`.
fn gst_name<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.split_once(&format!("{key}=(string)"))?.1;
    Some(rest.split([',', ' ', ';']).next().unwrap_or(""))
}

fn gst_u64(line: &str, key: &str) -> Option<u64> {
    let rest = line.split_once(&format!("{key}=(guint64)"))?.1;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// The latency tracer's record. Other stderr (errors, negotiation) returns None so the caller can pass it on.
pub fn parse_gst_latency(line: &str) -> Option<GstLatency> {
    if !line.contains("time=(guint64)") {
        return None;
    }
    Some(GstLatency {
        src: gst_name(line, "src-element")?.to_string(),
        sink: gst_name(line, "sink-element")?.to_string(),
        time_ns: gst_u64(line, "time")?,
    })
}

#[derive(Default)]
struct Pending {
    demux_ms: Option<u128>,
    encode_ms: Option<u128>,
    pts_time: String,
}

/// What the once-a-second lines are built from. Kept here so the parsing can be tested without a process.
#[derive(Default)]
pub struct Timing {
    pending: HashMap<String, Pending>,
    order: VecDeque<String>,
    pub capture_ns: Option<u64>,
    pub qcap_ns: Option<u64>,
    pub qout_ns: Option<u64>,
    pub encode_ms: Option<u128>,
    pub mux_ms: Option<u128>,
    pub send_gap_ms: Option<u128>,
    pub video_frames: u64,
    pub last_pts_time: String,
    pub t_capture_in_ms: Option<u128>,
    pub t_encode_out_ms: Option<u128>,
    pub t_send_ms: Option<u128>,
    /// ffmpeg's own capture-to-send figure for the last video frame (new ffmpeg only).
    pub ffmpeg_ms: Option<f64>,
    pub slowest: Option<(String, f64)>,
    last_send_ms: Option<u128>,
}

impl Timing {
    fn remember(&mut self, pts: &str) -> &mut Pending {
        if !self.pending.contains_key(pts) {
            self.order.push_back(pts.to_string());
            self.pending.insert(pts.to_string(), Pending::default());
            while self.order.len() > MAX_PENDING {
                if let Some(old) = self.order.pop_front() {
                    self.pending.remove(&old);
                }
            }
        }
        self.pending.get_mut(pts).expect("just inserted")
    }

    /// Fold one ffmpeg debug line, stamped with milliseconds since the watch started.
    pub fn on_ffmpeg(&mut self, line: &str, at_ms: u128) {
        if let Some(lat) = parse_mux_latency(line) {
            self.video_frames += 1;
            self.ffmpeg_ms = Some(lat.total_ms);
            self.slowest = lat.slowest;
            self.t_send_ms = Some(at_ms);
            if let Some(prev) = self.last_send_ms {
                self.send_gap_ms = Some(at_ms.saturating_sub(prev));
            }
            self.last_send_ms = Some(at_ms);
            return;
        }
        let Some(mark) = parse_debug_ts(line) else { return };
        let slot = self.remember(&mark.pts);
        if slot.pts_time.is_empty() {
            slot.pts_time = mark.pts_time.clone();
        }
        match mark.stage {
            "demux" if slot.demux_ms.is_none() => slot.demux_ms = Some(at_ms),
            "encode" if slot.encode_ms.is_none() => slot.encode_ms = Some(at_ms),
            "send" => {
                let demux = slot.demux_ms;
                let encode = slot.encode_ms;
                let pts_time = slot.pts_time.clone();
                self.pending.remove(&mark.pts);
                self.order.retain(|p| p != &mark.pts);
                self.video_frames += 1;
                self.last_pts_time = pts_time;
                self.t_capture_in_ms = demux;
                self.t_encode_out_ms = encode;
                self.t_send_ms = Some(at_ms);
                if let Some(d) = demux {
                    self.mux_ms = Some(at_ms.saturating_sub(d));
                    if let Some(e) = encode {
                        self.encode_ms = Some(e.saturating_sub(d));
                    }
                }
                if let Some(prev) = self.last_send_ms {
                    self.send_gap_ms = Some(at_ms.saturating_sub(prev));
                }
                self.last_send_ms = Some(at_ms);
            }
            _ => {}
        }
    }

    /// Fold one GStreamer tracer line. Element records (same element both ends) for `qcap` / `qout` are how long
    /// the frame waited in that queue; pipewiresrc → fdsink is the whole capture chain.
    pub fn on_gst(&mut self, line: &str) {
        let Some(lat) = parse_gst_latency(line) else { return };
        if lat.src == lat.sink {
            if lat.src == "qcap" {
                self.qcap_ns = Some(lat.time_ns);
            } else if lat.src == "qout" {
                self.qout_ns = Some(lat.time_ns);
            }
        } else if lat.src.contains("pipewire") && lat.sink.contains("fdsink") {
            self.capture_ns = Some(lat.time_ns);
        }
    }

    /// The two lines printed once a second. `pipe_bytes` is None on the x11 path (no pipe).
    pub fn lines(&self, pipe_bytes: Option<i32>) -> [String; 2] {
        let ms = |ns: Option<u64>| ns.map(|n| format!("{}", n / 1_000_000)).unwrap_or_else(|| "na".into());
        let dur = |v: Option<u128>| v.map(|n| n.to_string()).unwrap_or_else(|| "na".into());
        let bytes = pipe_bytes.map(|n| n.to_string()).unwrap_or_else(|| "na".into());
        let summary = format!(
            "timing: summary capture_ms={} qcap_ms={} qout_ms={} pipe_bytes={} encode_ms={} mux_ms={} ffmpeg_ms={} slowest={} send_gap_ms={} video_frames={}",
            ms(self.capture_ns),
            ms(self.qcap_ns),
            ms(self.qout_ns),
            bytes,
            dur(self.encode_ms),
            dur(self.mux_ms),
            self.ffmpeg_ms.map(|v| format!("{v:.0}")).unwrap_or_else(|| "na".into()),
            self.slowest.as_ref().map(|(n, v)| format!("{n}:{v:.0}")).unwrap_or_else(|| "na".into()),
            dur(self.send_gap_ms),
            self.video_frames
        );
        let frame = format!(
            "timing: frame pts_time={} t_capture_in_ms={} t_encode_out_ms={} t_send_ms={}",
            if self.last_pts_time.is_empty() { "na" } else { &self.last_pts_time },
            dur(self.t_capture_in_ms),
            dur(self.t_encode_out_ms),
            dur(self.t_send_ms)
        );
        [summary, frame]
    }
}

fn pipe_bytes(fd: i32) -> Option<i32> {
    if fd < 0 {
        return None;
    }
    let mut n: libc::c_int = 0;
    // SAFETY: FIONREAD on a pipe fd this process owns; it only reads the buffer length.
    let rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) };
    (rc == 0).then_some(n)
}

fn forward_ffmpeg(line: &str) {
    // debug_ts lines are folded into the summary; the progress line is one long \r-updated status
    if is_debug_ts(line) || line.len() > 400 || line.contains("bitrate=") {
        return;
    }
    let line = line.trim();
    if !line.is_empty() {
        eprintln!("ffmpeg: {line}");
    }
}

fn forward_gst(line: &str) {
    if parse_gst_latency(line).is_some() {
        return;
    }
    let line = line.trim();
    if !line.is_empty() {
        eprintln!("gst: {line}");
    }
}

/// Read both stderrs until they close, and print a summary once a second. `pipe_fd` is a dup of the capture pipe
/// (or -1). The thread closes it when it exits.
pub fn spawn_watch(
    gst: Option<impl std::io::Read + Send + 'static>,
    ff: Option<impl std::io::Read + Send + 'static>,
    pipe_fd: i32,
) {
    std::thread::spawn(move || {
        eprintln!("timing: on, one summary a second (ROKAST_TIMING=1)");
        let (tx, rx) = std::sync::mpsc::channel::<Result<(bool, String), ()>>();
        let mut readers = 0;
        for (reader, is_gst) in [
            (gst.map(|r| Box::new(r) as Box<dyn std::io::Read + Send>), true),
            (ff.map(|r| Box::new(r) as Box<dyn std::io::Read + Send>), false),
        ] {
            let Some(reader) = reader else { continue };
            readers += 1;
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(reader).lines() {
                    let Ok(l) = line else { break };
                    if tx.send(Ok((is_gst, l))).is_err() {
                        break;
                    }
                }
                let _ = tx.send(Err(()));
            });
        }
        drop(tx);
        let start = Instant::now();
        let mut timing = Timing::default();
        let mut next = start + SUMMARY_EVERY;
        let mut ended = 0;
        loop {
            let wait = next.saturating_duration_since(Instant::now());
            match rx.recv_timeout(if wait.is_zero() { Duration::from_millis(1) } else { wait }) {
                Ok(Ok((true, line))) => {
                    timing.on_gst(&line);
                    forward_gst(&line);
                }
                Ok(Ok((false, line))) => {
                    timing.on_ffmpeg(&line, start.elapsed().as_millis());
                    forward_ffmpeg(&line);
                }
                Ok(Err(())) => {
                    ended += 1;
                    if ended >= readers {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if Instant::now() >= next {
                for line in timing.lines(pipe_bytes(pipe_fd)) {
                    eprintln!("{line}");
                }
                next += SUMMARY_EVERY;
            }
        }
        // A stream stopped before the first second would otherwise print nothing but the banner.
        for line in timing.lines(pipe_bytes(pipe_fd)) {
            eprintln!("{line}");
        }
        if pipe_fd >= 0 {
            // SAFETY: close of the dup this thread owns; the real pipe stays with ffmpeg.
            unsafe { libc::close(pipe_fd) };
        }
    });
}

/// A copy of `fd` that is not inherited across exec, or -1. For FIONREAD while ffmpeg reads the same pipe.
pub fn dup_cloexec(fd: i32) -> i32 {
    // SAFETY: dup/fcntl on a pipe fd this process owns. CLOEXEC so gst and ffmpeg do not keep the probe open.
    unsafe {
        let probe = libc::dup(fd);
        if probe >= 0 {
            libc::fcntl(probe, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        probe
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(v: &str) -> Env {
        [("ROKAST_TIMING".into(), v.into())].into()
    }

    #[test]
    fn timing_flag() {
        assert!(enabled(&env_of("1")));
        assert!(enabled(&env_of(" Yes ")));
        assert!(enabled(&env_of("on")));
        assert!(!enabled(&env_of("0")));
        assert!(!enabled(&env_of("")));
        assert!(!enabled(&Env::new()));
    }

    #[test]
    fn ffmpeg_debug_ts_video_stages() {
        let demux = "[vist#0:0 @ 0x1] demuxer+ffmpeg -> ist_index:0:0 type:video pkt_pts:1 pkt_pts_time:0.1 pkt_dts:1 pkt_dts_time:0.1 duration:1 duration_time:0.1 off:0 off_time:0";
        let encode = "[vost#0:0 @ 0x1] encoder -> type:video pkt_pts:1 pkt_pts_time:0.1 pkt_dts:1 pkt_dts_time:0.1 duration:1 duration_time:0.1";
        let send = "[vost#0:0 @ 0x1] muxer <- type:video pkt_pts:1 pkt_pts_time:0.1 pkt_dts:1 pkt_dts_time:0.1 duration:1 duration_time:0.1 size:2744";
        let into_enc = "[vost#0:0 @ 0x1] encoder <- type:video frame_pts:1 frame_pts_time:0.1 time_base:1/10";
        assert_eq!(parse_debug_ts(demux).unwrap().stage, "demux");
        assert_eq!(parse_debug_ts(encode).unwrap().pts_time, "0.1");
        assert_eq!(parse_debug_ts(send).unwrap().stage, "send");
        assert!(parse_debug_ts(into_enc).is_none(), "encoder <- has no pkt_pts; encode stamp is encoder ->");
        assert!(parse_debug_ts("demuxer -> ist_index:0 type:audio pkt_pts:1 pkt_pts_time:0 pkt_dts:1").is_none());

        let mut t = Timing::default();
        t.on_ffmpeg(demux, 1000);
        t.on_ffmpeg(encode, 1006);
        t.on_ffmpeg(send, 1008);
        assert_eq!(t.video_frames, 1);
        assert_eq!(t.encode_ms, Some(6));
        assert_eq!(t.mux_ms, Some(8));
        assert_eq!((t.t_capture_in_ms, t.t_encode_out_ms, t.t_send_ms), (Some(1000), Some(1006), Some(1008)));
        let [summary, frame] = t.lines(Some(0));
        assert!(
            summary.contains("encode_ms=6") && summary.contains("mux_ms=8") && summary.contains("pipe_bytes=0"),
            "{summary}"
        );
        assert!(frame.contains("pts_time=0.1") && frame.contains("t_send_ms=1008"), "{frame}");
        let [no_pipe, _] = t.lines(None);
        assert!(no_pipe.contains("pipe_bytes=na"), "{no_pipe}");
    }

    #[test]
    fn gst_latency_queue_and_pipeline() {
        let q = "latency, src-element-id=(string)0x1, src-element=(string)qcap, src=(string)src, sink-element-id=(string)0x1, sink-element=(string)qcap, sink=(string)sink, time=(guint64)4000000, ts=(guint64)0;";
        let chain = "latency, src-element=(string)pipewiresrc0, src=(string)src, sink-element=(string)fdsink0, sink=(string)sink, time=(guint64)12300000, ts=(guint64)1;";
        let mut t = Timing::default();
        t.on_gst(q);
        t.on_gst(chain);
        assert_eq!(t.qcap_ns, Some(4_000_000));
        assert_eq!(t.capture_ns, Some(12_300_000));
        let [summary, _] = t.lines(Some(1382400));
        assert!(
            summary.contains("capture_ms=12")
                && summary.contains("qcap_ms=4")
                && summary.contains("pipe_bytes=1382400"),
            "{summary}"
        );
        assert!(parse_gst_latency("ERROR: pipewiresrc failed").is_none());
    }

    // real ffmpeg 9.0 lines (x11grab -> h264_nvenc), 2026-12-05
    const MUX9: &str = "[vost#0:0/h264_nvenc @ 0x55616ffab240] muxer <- pts:600000 pts_time:6.666667 dts:600000 dts_time:6.666667 duration:3000 duration_time:0.0333333 size:12500 latency(total:72.269ms, encode 70.21ms/97%)";
    const MUX9_TWO: &str = "[vost#0:0/h264_nvenc @ 0x1] muxer <- pts:3000 pts_time:0.0333333 dts:3000 dts_time:0.0333333 duration:3000 duration_time:0.0333333 size:69865 latency(total:134.763ms, filter 25.954ms/19%, filter-encode: 99.717ms/73%)";
    const AUDIO9: &str = "[aost#0:1/aac @ 0x1] muxer <- pts:1292160 pts_time:14.357333 dts:1292160 dts_time:14.357333 duration:1920 duration_time:0.0213333 size:6 latency(total:0.067ms, encode-mux: 0.067ms/100%)";

    #[test]
    fn ffmpeg9_mux_latency() {
        let l = parse_mux_latency(MUX9).unwrap();
        assert!((l.total_ms - 72.269).abs() < 1e-9);
        assert_eq!(l.slowest, Some(("encode".to_string(), 70.21)));
        let two = parse_mux_latency(MUX9_TWO).unwrap();
        assert_eq!(two.slowest.unwrap().0, "filter-encode");
        assert_eq!(parse_mux_latency(AUDIO9), None);
        assert_eq!(parse_mux_latency("[vost#0:0 @ 0x1] muxer <- pts:1 pts_time:0.1"), None);
        // old ffmpeg
    }

    #[test]
    fn ffmpeg9_summary_counts_frames() {
        let mut t = Timing::default();
        t.on_ffmpeg(AUDIO9, 5);
        t.on_ffmpeg(MUX9, 10);
        t.on_ffmpeg(MUX9, 43);
        assert_eq!(t.video_frames, 2);
        assert_eq!(t.send_gap_ms, Some(33));
        let [summary, _] = t.lines(None);
        assert!(summary.contains(" ffmpeg_ms=72 slowest=encode:70 send_gap_ms=33 video_frames=2"), "{summary}");
    }

    #[test]
    fn debug_ts_lines_are_not_forwarded() {
        assert!(is_debug_ts(MUX9) && is_debug_ts(AUDIO9));
        assert!(is_debug_ts("[af#0:1 @ 0x1] filter_raw -> pts:692160 pts_time:14.42 time_base:1/48000"));
        assert!(!is_debug_ts("Stream #0:0 -> #0:0 (rawvideo (native) -> h264 (h264_nvenc))"));
    }
}
