//! Capture and encode with GStreamer, in this process, so a keyframe can be forced and the bitrate changed while it
//! runs. Which encoder: NVIDIA's, then VA (Intel, AMD), then software.

use super::stream::{Encoder, Item};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

/// H.264 encoders, best first, with the `ENCODER` setting that names each.
const ENCODERS: [(&str, &str); 5] = [
    ("nvh264enc", "h264_nvenc"),
    ("vah264enc", "h264_vaapi"),
    ("vah264lpenc", "h264_vaapi"),
    ("x264enc", "libx264"),
    ("openh264enc", "libopenh264"),
];
/// AAC encoders; the second value: whether an `aacparse` must add the ADTS headers.
const AAC: [(&str, bool); 3] = [("fdkaacenc", false), ("voaacenc", false), ("avenc_aac", true)];
const AAC_BITRATE: u32 = 128_000;

pub struct Plan {
    /// The source elements, in gst-launch words.
    pub video: String,
    pub audio: Option<String>,
    /// AAC, else 16-bit PCM for LPCM.
    pub aac: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub high: bool,
    /// The H.264 level negotiated, as "3.1" or "4.0".
    pub level: String,
    pub bitrate: u64,
}

pub fn have(element: &str) -> bool {
    gst::ElementFactory::find(element).is_some()
}

fn aac_encoder() -> Option<(&'static str, bool)> {
    AAC.into_iter().find(|(name, parse)| have(name) && (!parse || have("aacparse")))
}

pub fn has_aac() -> bool {
    gst::init().is_ok() && aac_encoder().is_some()
}

/// The bitrate, no higher than the level allows (H.264 table A-1, the baseline figures). An encoder left to pick the
/// level itself (nvh264enc ignores the one in the caps) then stays at or under the negotiated one.
pub fn within_level(level: &str, bitrate: u64) -> u64 {
    bitrate.min(match level {
        "3.1" => 14_000_000,
        "3.2" | "4.0" => 20_000_000,
        _ => 50_000_000,
    })
}

/// The encoder's settings: low delay, no B-frames, constant bitrate, a keyframe a second.
fn settings(name: &str, fps: u32, bitrate: u64) -> String {
    let (kbit, gop) = (bitrate / 1000, fps);
    match name {
        "nvh264enc" => format!(
            "bitrate={kbit} gop-size={gop} bframes=0 zerolatency=true rc-mode=cbr tune=ultra-low-latency preset=p4 aud=true"
        ),
        "x264enc" => format!("bitrate={kbit} key-int-max={gop} bframes=0 tune=zerolatency speed-preset=veryfast aud=true"),
        // without skipping frames it does not hold the bitrate: a busy picture came out at seven times it
        "openh264enc" => format!("bitrate={bitrate} gop-size={gop} rate-control=bitrate enable-frame-skip=true"),
        _ => format!("bitrate={kbit} key-int-max={gop} b-frames=0 rate-control=cbr aud=true"),
    }
}

/// An encoder that can be used: the one `wanted` names (an `ENCODER` value), or with "auto" the first that turns out a
/// test picture here.
pub fn pick_encoder(wanted: &str) -> Result<&'static str, String> {
    gst::init().map_err(|e| format!("GStreamer: {e}"))?;
    let named = |setting: &str| wanted == "auto" || wanted == setting;
    ENCODERS
        .into_iter()
        .filter(|(name, setting)| named(setting) && have(name))
        .map(|(name, _)| name)
        .find(|name| works(name))
        .ok_or_else(|| format!("no GStreamer H.264 encoder works for ENCODER={wanted}"))
}

fn works(encoder: &str) -> bool {
    let line =
        format!("videotestsrc num-buffers=3 ! videoconvert ! video/x-raw,width=640,height=480 ! {encoder} ! fakesink");
    let Ok(pipeline) = gst::parse::launch(&line) else { return false };
    let Some(bus) = pipeline.bus() else { return false };
    let done = pipeline.set_state(gst::State::Playing).is_ok()
        && bus
            .timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error])
            .is_some_and(|m| m.type_() == gst::MessageType::Eos);
    let _ = pipeline.set_state(gst::State::Null);
    done
}

/// The whole pipeline in gst-launch words.
fn line(plan: &Plan, encoder: &str) -> Result<String, String> {
    let Plan { video, width, height, fps, high, level, bitrate, .. } = plan;
    // openh264 has no High profile; a High decoder plays baseline
    let profile = if *high && encoder != "openh264enc" { "{constrained-high,high}" } else { "constrained-baseline" };
    let bitrate = within_level(level, *bitrate);
    let level = level.strip_suffix(".0").unwrap_or(level); // GStreamer writes level 4.0 as "4"
    let mut line = format!(
        "{video} ! videorate ! videoconvert ! videoscale add-borders=true \
         ! video/x-raw,width={width},height={height},framerate={fps}/1,pixel-aspect-ratio=1/1 \
         ! queue max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream \
         ! {encoder} name=enc {} ! video/x-h264,profile=(string){profile},level=(string){level} ! h264parse config-interval=-1 \
         ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=v sync=false max-buffers=60",
        settings(encoder, *fps, bitrate)
    );
    if let Some(audio) = &plan.audio {
        line += &format!(
            " {audio} ! queue ! audioconvert ! audioresample \
             ! audio/x-raw,format=S16LE,rate=48000,channels=2,layout=interleaved"
        );
        if plan.aac {
            let (aac, parse) = aac_encoder().ok_or("no GStreamer AAC encoder")?;
            line += &format!(" ! {aac} bitrate={AAC_BITRATE}{}", if parse { " ! aacparse" } else { "" });
            line += " ! audio/mpeg,stream-format=adts";
        }
        line += " ! appsink name=a sync=false max-buffers=200";
    }
    Ok(line)
}

pub struct Capture {
    pipeline: gst::Pipeline,
    encoder: gst::Element,
    name: &'static str,
    level: String,
    video: gst_app::AppSink,
    audio: Option<gst_app::AppSink>,
}

impl Capture {
    pub fn start(plan: &Plan, encoder: &'static str) -> Result<Self, String> {
        gst::init().map_err(|e| format!("GStreamer: {e}"))?;
        let line = line(plan, encoder)?;
        let pipeline = gst::parse::launch(&line)
            .map_err(|e| format!("GStreamer: {e}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "GStreamer: not a pipeline")?;
        let element = |name: &str| pipeline.by_name(name).ok_or(format!("GStreamer: no element {name}"));
        let sink = |name: &str| element(name)?.downcast::<gst_app::AppSink>().map_err(|_| "not an appsink".to_string());
        let (video, audio) = (sink("v")?, plan.audio.is_some().then(|| sink("a")).transpose()?);
        let level = plan.level.clone();
        let capture = Capture { encoder: element("enc")?, name: encoder, level, video, audio, pipeline };
        capture.pipeline.set_state(gst::State::Playing).map_err(|_| capture.failure("it does not start"))?;
        // a source that cannot be opened says so within this
        capture.pipeline.state(gst::ClockTime::from_seconds(3)).0.map_err(|_| capture.failure("it does not start"))?;
        Ok(capture)
    }

    /// What GStreamer says went wrong, or `else_`.
    fn failure(&self, else_: &str) -> String {
        let error = self.pipeline.bus().and_then(|b| b.pop_filtered(&[gst::MessageType::Error]));
        match error.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::Error(e)) => format!("GStreamer: {}", e.error()),
            _ => format!("GStreamer: {else_}"),
        }
    }

    fn item(sample: &gst::Sample, video: bool) -> Option<Item> {
        let buffer = sample.buffer()?;
        let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
        let at = segment.to_running_time(buffer.pts()?)?;
        let key = video && !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        Some(Item { video, data: buffer.map_readable().ok()?.to_vec(), pts: ticks(at), key })
    }
}

fn ticks(t: gst::ClockTime) -> u64 {
    t.nseconds() / 100_000 * 9 + t.nseconds() % 100_000 * 9 / 100_000
}

impl Encoder for Capture {
    fn clock(&self) -> u64 {
        self.pipeline.current_running_time().map_or(0, ticks)
    }

    fn pull(&mut self) -> Result<Option<Item>, String> {
        // sound first: its pieces are small and often
        if let Some(sample) = self.audio.as_ref().and_then(|a| a.try_pull_sample(gst::ClockTime::ZERO)) {
            return Ok(Self::item(&sample, false));
        }
        if let Some(sample) = self.video.try_pull_sample(gst::ClockTime::from_mseconds(2)) {
            return Ok(Self::item(&sample, true));
        }
        let error = self.pipeline.bus().and_then(|b| b.pop_filtered(&[gst::MessageType::Error]));
        if let Some(gst::MessageView::Error(e)) = error.as_ref().map(|m| m.view()) {
            return Err(format!("GStreamer: {}", e.error()));
        }
        if self.video.is_eos() {
            return Err("GStreamer: the capture ended".into());
        }
        Ok(None)
    }

    fn keyframe(&mut self) {
        let wanted = gst::Structure::builder("GstForceKeyUnit").field("all-headers", true).build();
        self.video.send_event(gst::event::CustomUpstream::new(wanted));
    }

    fn set_bitrate(&mut self, bitrate: u64) {
        let bitrate = within_level(&self.level, bitrate);
        let value = if self.name == "openh264enc" { bitrate } else { bitrate / 1000 };
        self.encoder.set_property_from_str("bitrate", &value.to_string());
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
