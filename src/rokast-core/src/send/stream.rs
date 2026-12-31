//! The running stream: encoded pictures and sound in, RTP out, and the TV's answers back to the encoder (a keyframe,
//! a new bitrate) without stopping anything.

use super::rate::Controller;
use super::rtp::{Event, Sender};
use super::ts::Muxer;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;

/// At most one forced keyframe in this long; a request inside it waits for its end.
const KEY_EVERY: u64 = 45_000; // 500 ms at 90 kHz
/// A keyframe is forced this long after the stream starts, for a TV that was not ready for the first.
const SECOND_KEY: u64 = 45_000;

/// An encoded picture (one H.264 access unit) or piece of sound.
pub struct Item {
    pub video: bool,
    pub data: Vec<u8>,
    /// When it was captured, 90 kHz, on the same clock as `Encoder::clock`.
    pub pts: u64,
    pub key: bool,
}

/// What captures and encodes.
pub trait Encoder {
    fn clock(&self) -> u64;
    /// The next item, waiting a few milliseconds at most.
    fn pull(&mut self) -> Result<Option<Item>, String>;
    fn keyframe(&mut self);
    /// Video bits per second from here on.
    fn set_bitrate(&mut self, bitrate: u64);
}

pub struct Stream<E> {
    encoder: E,
    mux: Muxer,
    sender: Sender,
    rate: Controller,
    started: Option<u64>,
    second_key: bool,
    want_key: bool,
    last_key: Option<u64>,
    /// Added to the sound's time stamps (AUDIO_DELAY).
    audio_delay: i64,
    packets: Vec<u8>,
    /// Log each receiver report (ROKAST_RTCP_LOG).
    pub log_reports: bool,
    /// The bitrate the Wi-Fi link is good for (`rate::for_link`), kept up to date from outside; 0: not known.
    pub link: Arc<AtomicU64>,
}

impl<E: Encoder> Stream<E> {
    pub fn new(encoder: E, mux: Muxer, sender: Sender, bitrate: u64, audio_delay_ms: i64) -> Self {
        Stream {
            encoder,
            mux,
            sender,
            rate: Controller::new(bitrate),
            started: None,
            second_key: false,
            want_key: false,
            last_key: None,
            audio_delay: audio_delay_ms * 90,
            packets: Vec::new(),
            log_reports: false,
            link: Arc::default(),
        }
    }

    pub fn encoder_mut(&mut self) -> &mut E {
        &mut self.encoder
    }

    /// Ask for a keyframe (the TV did).
    pub fn request_key(&mut self) {
        self.want_key = true;
    }

    /// Move what is ready, and act on what the TV sent.
    pub fn step(&mut self, log: &dyn Fn(String)) -> Result<(), String> {
        let item = self.encoder.pull()?;
        let clock = self.encoder.clock();
        let mut slowest = None;
        if item.is_none() {
            self.packets.clear();
            self.mux.idle(clock, &mut self.packets);
            if !self.packets.is_empty() {
                self.sender.send(&self.packets, clock).map_err(|e| format!("send to the TV: {e}"))?;
            }
        }
        if let Some(item) = item {
            self.started.get_or_insert(clock);
            self.packets.clear();
            if item.video {
                self.mux.video(&item.data, item.pts, item.key, clock, &mut self.packets);
            } else {
                let pts = item.pts.saturating_add_signed(self.audio_delay);
                self.mux.audio(&item.data, pts, clock, &mut self.packets);
            }
            if !self.packets.is_empty() {
                slowest = Some(self.sender.send(&self.packets, clock).map_err(|e| format!("send to the TV: {e}"))?);
            }
        }
        let mut new = slowest.and_then(|took| self.rate.sent(took));
        for event in self.sender.poll() {
            match event {
                Event::Keyframe => {
                    if self.log_reports {
                        log("rtcp: the TV asks for a keyframe".into());
                    }
                    self.want_key = true;
                }
                Event::Report { highest, lost } => {
                    if self.log_reports {
                        log(format!(
                            "rtcp: the TV reports: received up to {highest}, sent {}, lost {lost}",
                            self.sender.highest()
                        ));
                    }
                    new = self.rate.report(self.sender.highest(), highest, lost).or(new);
                }
                Event::Resent(n) => log(format!("send: {n} packets sent again")),
            }
        }
        let link = self.link.load(Ordering::Relaxed);
        if link > 0 {
            new = self.rate.link(link).or(new);
        }
        if let Some(bitrate) = new {
            self.encoder.set_bitrate(bitrate);
            log(format!("send: bitrate now {} kbit/s", bitrate / 1000));
        }
        if !self.second_key && self.started.is_some_and(|t| clock >= t + SECOND_KEY) {
            (self.second_key, self.want_key) = (true, true);
        }
        if self.want_key && self.last_key.is_none_or(|t| clock >= t + KEY_EVERY) {
            (self.want_key, self.last_key) = (false, Some(clock));
            self.encoder.keyframe();
        }
        Ok(())
    }
}

/// A stream on its own thread. Dropping it stops it.
pub struct Running {
    stop: Arc<AtomicBool>,
    said: Receiver<String>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Running {
    /// `key`: set it to have a keyframe made.
    pub fn start<E: Encoder + Send + 'static>(mut stream: Stream<E>, key: Arc<AtomicBool>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, said) = channel();
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                if key.swap(false, Ordering::Relaxed) {
                    stream.request_key();
                }
                stream.step(&|line| {
                    let _ = tx.send(line);
                })?;
            }
            Ok(())
        });
        Running { stop, said, thread: Some(thread) }
    }

    /// Call often: passes on what there is to log, and fails once the stream has.
    pub fn check(&mut self, log: &dyn Fn(&str)) -> Result<(), String> {
        self.said.try_iter().for_each(|line| log(&line));
        if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            let ended = self.thread.take().map(JoinHandle::join);
            return Err(match ended {
                Some(Ok(Err(why))) => why,
                _ => "the stream stopped".into(),
            });
        }
        Ok(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
