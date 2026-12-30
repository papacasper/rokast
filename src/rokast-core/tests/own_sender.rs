//! The own sender with this machine's encoder: a test picture and tone over loopback, decoded by ffmpeg. A test binary
//! of its own, so that the encoding does not slow the unit tests that keep time.
#![cfg(feature = "own-sender")]

use rokast_core::send::gst::{has_aac, pick_encoder, Capture, Plan};
use rokast_core::send::own::{record, Ready, Screen, Setup};
use rokast_core::send::rtp::Sender;
use rokast_core::send::stream::{Encoder, Stream};
use rokast_core::send::ts::{Audio, Muxer};
use rokast_core::wfd::Negotiated;
use std::net::UdpSocket;
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::time::{Duration, Instant};

/// Every H.264 encoder that works here, so that the software ones are exercised beside a GPU's.
fn encoders() -> Vec<&'static str> {
    let found: Vec<_> = ["h264_nvenc", "h264_vaapi", "libx264", "libopenh264"]
        .iter()
        .filter_map(|wanted| pick_encoder(wanted).ok())
        .collect();
    eprintln!("encoders tested: {found:?}");
    found
}

#[test]
fn a_test_picture_is_encoded_sent_and_decodes_with_keyframes_on_request() {
    encoders().into_iter().for_each(picture_and_tone);
}

fn picture_and_tone(encoder: &'static str) {
    for (high, aac) in [(true, false), (false, has_aac())] {
        let plan = Plan {
            video: "videotestsrc is-live=true pattern=ball".into(),
            audio: Some("audiotestsrc is-live=true".into()),
            aac,
            width: 640,
            height: 480,
            fps: 30,
            high,
            level: "3.1".into(),
            bitrate: 4_000_000,
        };
        let tv = UdpSocket::bind("127.0.0.1:0").unwrap();
        tv.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let at = tv.local_addr().unwrap();
        let receiver = std::thread::spawn(move || {
            let (mut got, mut buf) = (Vec::new(), [0; 2048]);
            while let Ok((n, _)) = tv.recv_from(&mut buf) {
                got.extend_from_slice(&buf[12..n]);
            }
            got
        });
        let audio = if aac { Audio::Aac } else { Audio::Lpcm };
        let capture = Capture::start(&plan, encoder).unwrap();
        let mux = Muxer::new(Some(audio));
        let mut stream = Stream::new(capture, mux, Sender::new(0, at, 0).unwrap(), plan.bitrate, 0);
        let t0 = Instant::now();
        let mut asked = false;
        while t0.elapsed() < Duration::from_millis(2700) {
            if !asked && t0.elapsed() > Duration::from_millis(2100) {
                asked = true;
                stream.request_key();
                stream.encoder_mut().set_bitrate(2_000_000);
            }
            stream.step(&|_| {}).unwrap();
        }
        drop(stream);
        let ts = receiver.join().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("out.ts");
        std::fs::write(&file, &ts).unwrap();
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v", "-show_entries", "frame=key_frame,pts_time:stream=profile"])
            .args(["-of", "csv=p=0"])
            .arg(&file)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&probe.stdout);
        assert!(probe.stderr.is_empty(), "{}", String::from_utf8_lossy(&probe.stderr));
        let frames: Vec<(bool, f64)> = said
            .lines()
            .filter_map(|l| l.split_once(','))
            .filter_map(|(k, t)| Some((k == "1", t.trim_end_matches(',').parse().ok()?)))
            .collect();
        assert!(frames.len() > 60, "{} frames", frames.len());
        let first = frames[0].1;
        let keys: Vec<f64> = frames.iter().filter(|f| f.0).map(|f| f.1 - first).collect();
        eprintln!("{encoder} high={high} aac={aac}: {} frames, keyframes at {keys:.2?}", frames.len());
        eprintln!("{}", said.lines().last().unwrap_or(""));
        // the first, the second at half a second, then the encoder's own about 1.6: asked for at 2.1 is off its grid
        assert!(keys.iter().any(|k| (0.4..0.75).contains(k)), "{keys:?}");
        assert!(keys.iter().any(|k| (1.75..2.4).contains(k)), "{keys:?}");
        let whole = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_name,profile,id", "-of", "csv=p=0"])
            .arg(&file)
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&whole.stdout));
    }
}

/// What comes out for `ms` after `skip`, in bits per second, and the level written into the stream.
fn measure(capture: &mut Capture, skip: u64, ms: u64) -> (u64, u8) {
    let (t0, mut bytes, mut level) = (Instant::now(), 0, 0);
    while t0.elapsed() < Duration::from_millis(skip + ms) {
        let Some(item) = capture.pull().unwrap() else { continue };
        // level_idc: the fourth byte of the sequence parameter set
        if let Some(sps) = item.data.windows(7).find(|w| w[..3] == [0, 0, 1] && w[3] & 0x1F == 7) {
            level = sps[6];
        }
        if t0.elapsed() >= Duration::from_millis(skip) {
            bytes += item.data.len() as u64;
        }
    }
    (bytes * 8 * 1000 / ms, level)
}

fn noise(level: &str, bitrate: u64) -> Plan {
    Plan {
        video: "videotestsrc is-live=true pattern=snow".into(), // uses all the bits it is given
        audio: None,
        aac: false,
        width: 1280,
        height: 720,
        fps: 30,
        high: true,
        level: level.into(),
        bitrate,
    }
}

#[test]
fn the_bitrate_changes_while_it_runs_and_the_level_stays_within_the_negotiated_one() {
    encoders().into_iter().for_each(bitrate_and_level);
}

fn bitrate_and_level(encoder: &'static str) {
    let mut capture = Capture::start(&noise("4.0", 8_000_000), encoder).unwrap();
    let (before, level) = measure(&mut capture, 500, 1500);
    capture.set_bitrate(2_000_000);
    let (after, _) = measure(&mut capture, 500, 1500);
    drop(capture);
    eprintln!("{encoder}: {before} then {after} bit/s, level_idc {level}");
    assert!((6_000_000..10_000_000).contains(&before), "{before}");
    assert!((1_000_000..3_000_000).contains(&after), "{after}");
    assert!((1..=40).contains(&level), "{level}");

    // more bits than level 3.1 allows are asked for: the level holds
    let mut capture = Capture::start(&noise("3.1", 40_000_000), encoder).unwrap();
    capture.set_bitrate(40_000_000);
    let (rate, level) = measure(&mut capture, 500, 1500);
    eprintln!("{encoder}: {rate} bit/s, level_idc {level}");
    assert!((1..=31).contains(&level), "{level}");
    assert!(rate < 17_000_000, "{rate}");
}

/// From the negotiated mode to a transport stream, without a screen to capture.
#[test]
fn a_negotiated_mode_is_recorded_over_loopback() {
    encoders().into_iter().for_each(negotiated_mode);
}

fn negotiated_mode(encoder: &'static str) {
    let setup = Setup {
        screen: Screen::Source("videotestsrc is-live=true".into()),
        sound: None,
        audio_delay_ms: 0,
        bitrate: 4_000_000,
        port: 0,
        tv: ([127, 0, 0, 1], 9).into(),
        log_reports: false,
        key: Default::default(),
        link: None,
    };
    let n = Negotiated::new(1280, 720, 30, "high", "3.1", "LPCM", 0);
    let ts = record(Ready { encoder, aac: false }, &setup, &n, 2).unwrap();
    assert!(ts.len() > 100_000, "{}", ts.len());
    assert!(ts.chunks(188).all(|p| p.len() == 188 && p[0] == 0x47));
}

/// A PipeWire stream as the portal hands it over (a connection and a node): run by tests/test_pipewire_capture.sh,
/// which publishes colour bars and names the node here.
#[test]
fn a_pipewire_stream_is_captured() {
    let Some(node) = std::env::var("ROKAST_TEST_PIPEWIRE_NODE").ok().and_then(|n| n.parse().ok()) else {
        eprintln!("skipped: tests/test_pipewire_capture.sh runs this");
        return;
    };
    let socket = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("pipewire-0");
    for encoder in encoders() {
        // the pipeline takes the descriptor over, as it does the portal's
        let fd = UnixStream::connect(&socket).unwrap().into_raw_fd();
        let setup = Setup {
            screen: Screen::Wayland { fd, node, virt: None },
            sound: None,
            audio_delay_ms: 0,
            bitrate: 4_000_000,
            port: 0,
            tv: ([127, 0, 0, 1], 9).into(),
            log_reports: false,
            key: Default::default(),
            link: None,
        };
        let n = Negotiated::new(1280, 720, 30, "high", "3.1", "LPCM", 0);
        let ts = record(Ready { encoder, aac: false }, &setup, &n, 4).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("out.ts");
        std::fs::write(&file, &ts).unwrap();
        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-count_frames", "-show_entries", "stream=nb_read_frames,width,height"])
            .args(["-of", "csv=p=0"])
            .arg(&file)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&probe.stdout);
        eprintln!("{encoder}: {} bytes, {said}{}", ts.len(), String::from_utf8_lossy(&probe.stderr));
        // 30 a second however often the screen changes, less the time it takes to start
        let frames: u32 = said.trim().split(',').filter_map(|v| v.parse().ok()).nth(2).unwrap_or(0);
        assert!(said.starts_with("1280,720,") && frames > 90, "{said}");
        let picture = Command::new("ffmpeg")
            .args(["-v", "error", "-ss", "2", "-i"])
            .arg(&file)
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
            .output()
            .unwrap()
            .stdout;
        let bars: Vec<String> = (0..7)
            .map(|i| {
                let at = (300 * 1280 + (2 * i + 1) * 1280 / 14) * 3;
                picture[at..at + 3].iter().map(|&v| if v > 128 { '1' } else { '0' }).collect()
            })
            .collect();
        assert_eq!(bars, ["111", "110", "011", "010", "101", "100", "001"]);
    }
}
