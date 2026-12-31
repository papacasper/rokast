//! Wi-Fi Display (Miracast) negotiation, the pure parts: format parsing, the format choice, RTSP message parsing.
//! The RTSP source itself (M1..M7, keepalive) is rtsp.rs.
use crate::pyfmt::repr;
use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, Read};

pub const CRLF: &str = "\r\n";
/// The most we take in one message, its lines and its body; a TV sends a few hundred bytes.
const MAX_HEAD: u64 = 16 << 10;
const MAX_BODY: usize = 64 << 10;
pub const PUBLIC: &str = "org.wfa.wfd1.0, SETUP, TEARDOWN, PLAY, PAUSE, GET_PARAMETER, SET_PARAMETER";
pub const DEFAULT_PREF: [&str; 4] = ["1080p30", "720p60", "720p30", "480p60"];

pub type Res = (u32, u32, u32);
/// A CEA bit, its size and rate, the profile bit and the level bit.
pub type Video = (u32, Res, u32, u32);

/// CEA resolution bit -> (w, h, fps)   (Wi-Fi Display spec table 5-10)
pub fn cea(bit: u32) -> Option<Res> {
    Some(match bit {
        0 => (640, 480, 60),
        1 => (720, 480, 60),
        3 => (720, 576, 50),
        5 => (1280, 720, 30),
        6 => (1280, 720, 60),
        7 => (1920, 1080, 30),
        8 => (1920, 1080, 60),
        10 => (1280, 720, 25),
        11 => (1280, 720, 50),
        12 => (1920, 1080, 25),
        13 => (1920, 1080, 50),
        15 => (1280, 720, 24),
        16 => (1920, 1080, 24),
        _ => return None,
    })
}

pub fn pref_bit(p: &str) -> Option<u32> {
    Some(match p {
        "1080p60" => 8,
        "1080p30" => 7,
        "720p60" => 6,
        "720p30" => 5,
        "480p60" => 0,
        _ => return None,
    })
}

/// 0x04 = L4.0 is enough for everything but 1080p at 50/60 (0x10 = L4.2).
fn level_for(res: Res) -> u32 {
    match res {
        (1920, 1080, 60) | (1920, 1080, 50) => 0x10,
        _ => 0x04,
    }
}

pub fn level_name(bit: u32) -> Option<&'static str> {
    Some(match bit {
        0x01 => "3.1",
        0x02 => "3.2",
        0x04 => "4.0",
        0x08 => "4.1",
        0x10 => "4.2",
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Negotiated {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub profile: String, // "baseline" | "high"
    pub level: String,   // e.g. "4.0"
    pub audio: String,   // "AAC" | "LPCM"
    pub rtp_port: u16,
    pub video_param: String, // exact wfd_video_formats string we sent in M4
    #[serde(skip)]
    pub ssrc: u32, // of the RTP stream, as told in the reply to SETUP; 0: the muxer picks
}

impl Negotiated {
    pub fn new(width: u32, height: u32, fps: u32, profile: &str, level: &str, audio: &str, rtp_port: u16) -> Self {
        Negotiated {
            width,
            height,
            fps,
            profile: profile.into(),
            level: level.into(),
            audio: audio.into(),
            rtp_port,
            video_param: String::new(),
            ssrc: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Caps {
    pub profile: u32,
    pub level: u32,
    pub cea: u32,
    pub vesa: u32,
    pub hh: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Parse the sink's wfd_video_formats value into masks.
pub fn parse_video_formats(s: &str) -> Result<Caps, Error> {
    let bad = || Error(format!("unparseable wfd_video_formats: {}", repr(s)));
    let t: Vec<&str> = s.split_whitespace().collect();
    if t.len() < 11 || t[0] == "none" {
        return Err(bad());
    }
    let h = |i: usize| u32::from_str_radix(t[i], 16).map_err(|_| bad());
    Ok(Caps { profile: h(2)?, level: h(3)?, cea: h(4)?, vesa: h(5)?, hh: h(6)? })
}

/// Every H.264 codec entry of the sink's wfd_video_formats: the first as above, then one more after each comma,
/// starting with its profile. An entry that cannot be read is left out.
pub fn parse_codecs(s: &str) -> Result<Vec<Caps>, Error> {
    let mut entries = s.split(',');
    let mut codecs = vec![parse_video_formats(entries.next().unwrap_or(""))?];
    codecs.extend(entries.filter_map(|e| parse_video_formats(&format!("00 00 {}", e.trim())).ok()));
    Ok(codecs)
}

/// The same choice over several codec entries: the size first, then Constrained High over Constrained Baseline, then
/// the higher level.
pub fn choose_codec<S: AsRef<str>>(codecs: &[Caps], prefs: &[S]) -> Result<(u32, Res, u32, u32), Error> {
    let any = codecs.iter().fold(0, |m, c| m | c.cea);
    let all = Caps { cea: any, ..codecs.first().copied().ok_or_else(|| Error("no video codec".into()))? };
    let (bit, ..) = choose_video(&all, prefs)?;
    let best = (codecs.iter().filter(|c| c.cea & (1 << bit) != 0))
        .max_by_key(|c| (c.profile & 0x02, c.level))
        .expect("the bit came from one of them");
    choose_video(&Caps { cea: 1 << bit, ..*best }, prefs)
}

/// Pick (bit, (w,h,fps), profile_bit, level_bit) from sink caps.
pub fn choose_video<S: AsRef<str>>(caps: &Caps, prefs: &[S]) -> Result<(u32, Res, u32, u32), Error> {
    let mut order: Vec<u32> = prefs.iter().filter_map(|p| pref_bit(p.as_ref())).collect();
    if prefs.is_empty() {
        order = DEFAULT_PREF.iter().filter_map(|p| pref_bit(p)).collect();
    }
    // then what is left: the sizes above, then the 50, 25 and 24 Hz modes some TVs have instead
    order.extend([8, 7, 6, 5, 13, 12, 16, 11, 10, 15, 3, 1, 0]);
    for bit in order {
        if caps.cea & (1 << bit) != 0 {
            let res = cea(bit).expect("every bit in the order is in the CEA table");
            let need = level_for(res);
            let lv = caps.level;
            let level = if lv >= need {
                need
            } else if lv != 0 {
                1 << lv.trailing_zeros() // lowest level the sink offers: never exceed what it said
            } else {
                0x01
            };
            // Constrained High if offered (better picture for the same bits), else Constrained Baseline
            let prof = if caps.profile & 0x02 != 0 { 0x02 } else { 0x01 };
            return Ok((bit, res, prof, level));
        }
    }
    Err(Error("sink offers no CEA resolution we can use".into()))
}

/// The mode every Wi-Fi Display sink has to take: 640x480 at 60, Constrained Baseline, level 3.1.
pub const SAFE: Video = (0, (640, 480, 60), 0x01, 0x01);

/// The video to send for what a sink declared: the best of it, or `SAFE` when that cannot be read or has no size we
/// know (the second value says so). A sink that says "none" takes no video.
pub fn select_video<S: AsRef<str>>(formats: &str, prefs: &[S]) -> Result<(Video, bool), Error> {
    if formats.split_whitespace().next() == Some("none") {
        return Err(Error("the sink takes no video".into()));
    }
    let best = parse_codecs(formats).and_then(|c| choose_codec(&c, prefs));
    Ok(best.map_or((SAFE, true), |b| (b, false)))
}

/// "AAC" if the sink offers it and there is an encoder, else LPCM, which every sink has to play.
pub fn select_audio(codecs: &str, aac_encoder: bool) -> &'static str {
    let offers = |name: &str| codecs.split(',').any(|c| c.split_whitespace().next() == Some(name));
    if offers("AAC") && (aac_encoder || !offers("LPCM")) {
        "AAC"
    } else {
        "LPCM"
    }
}

pub fn format_video_param(bit: u32, prof: u32, level: u32) -> String {
    format!("00 00 {prof:02x} {level:02x} {:08x} 00000000 00000000 00 0000 0000 00 none none", 1u32 << bit)
}

/// One RTSP message: start line, lower-cased headers, body.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Msg {
    pub start: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl Msg {
    pub fn is_request(&self) -> bool {
        !self.start.starts_with("RTSP/")
    }

    pub fn method(&self) -> &str {
        self.start.split_whitespace().next().unwrap_or("")
    }

    pub fn cseq(&self) -> i64 {
        self.headers.get("cseq").map(String::as_str).unwrap_or("0").trim().parse().unwrap_or(0)
    }

    /// Parse the head (everything up to and including the blank line); returns the message and its Content-Length
    /// (0: there is none; usize::MAX: it is no number, or one that does not fit).
    pub fn parse_head(head: &[u8]) -> (Msg, usize) {
        let text = String::from_utf8_lossy(head);
        let mut lines = text.lines(); // CRLF, or a bare LF
        let start = lines.next().unwrap_or("").to_string();
        let mut headers = BTreeMap::new();
        for ln in lines {
            if let Some((k, v)) = ln.split_once(':') {
                headers.insert(k.trim().to_lowercase(), v.trim().to_string());
            }
        }
        let n = headers.get("content-length").map_or(0, |v| v.parse().unwrap_or(usize::MAX));
        (Msg { start, headers, body: String::new() }, n)
    }

    /// Read one message from a stream (blocking). InvalidData: it is too large, or its length cannot be read.
    pub fn read(r: &mut impl BufRead) -> std::io::Result<Msg> {
        use std::io::ErrorKind::{InvalidData, UnexpectedEof};
        let mut head = Vec::new();
        let mut lines = r.by_ref().take(MAX_HEAD);
        loop {
            let mut line = Vec::new();
            if lines.read_until(b'\n', &mut line)? == 0 {
                return Err(if lines.limit() == 0 { InvalidData } else { UnexpectedEof }.into());
            }
            // a blank line ends the head; a bare LF counts as a line end too (RFC 2326 section 4)
            let blank = line == b"\r\n" || line == b"\n";
            if blank && head.is_empty() {
                continue; // nothing before it: not a message yet
            }
            head.extend(line);
            if blank {
                break;
            }
        }
        let (mut m, n) = Msg::parse_head(&head);
        if n > MAX_BODY {
            return Err(InvalidData.into());
        }
        if n > 0 {
            let mut body = vec![0; n];
            r.read_exact(&mut body)?;
            m.body = String::from_utf8_lossy(&body).into_owned();
        }
        Ok(m)
    }
}

/// `key: value` lines of a text/parameters body.
pub fn parse_params(body: &str) -> BTreeMap<String, String> {
    body.lines()
        .filter_map(|ln| ln.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROKU: &str = "00 00 03 10 0001ffff 1fffffff 00000fff 00 0000 0000 11 none none";

    #[test]
    fn test_preference_and_fallback() {
        let caps = parse_video_formats(ROKU).unwrap();
        assert_eq!(choose_video(&caps, &["720p60"]).unwrap().1, (1280, 720, 60));
        let only480 = Caps { cea: 0x1, ..caps };
        assert_eq!(choose_video(&only480, &["1080p30"]).unwrap().1, (640, 480, 60));
    }

    #[test]
    fn test_roku_sink_caps_accepts_unknown_levels() {
        let caps = parse_video_formats("00 00 01 02 00000080 00000000 00000000 00 0000 0000 00 none none").unwrap();
        let (_bit, res, prof, level) = choose_video::<&str>(&caps, &[]).unwrap();
        assert_eq!((res, prof), ((1920, 1080, 30), 1));
        assert_eq!(level, 0x02); // sink only does L3.2 -> never exceed what it said
    }

    #[test]
    fn constrained_high_is_preferred_and_the_size_comes_first() {
        let two = "00 00 01 02 000000a0 00000000 00000000 00 0000 0000 00 none none, \
                   02 04 00000020 00000000 00000000 00 0000 0000 00 none none";
        let codecs = parse_codecs(two).unwrap();
        assert_eq!(codecs.len(), 2);
        assert_eq!(choose_codec(&codecs, &["720p30"]).unwrap(), (5, (1280, 720, 30), 2, 4));
        assert_eq!(choose_codec(&codecs, &["1080p30"]).unwrap(), (7, (1920, 1080, 30), 1, 2));
        // only baseline has it
    }

    #[test]
    fn whatever_a_sink_declares_something_it_must_take_is_chosen() {
        let choose = |s: &str| select_video::<&str>(s, &[]).unwrap();
        let one = |profile: &str, level: &str, cea: &str| {
            choose(&format!("00 00 {profile} {level} {cea} 00000000 00000000 00 0000 0000 00 none none"))
        };
        assert_eq!(one("02", "10", "0001ffff"), ((7, (1920, 1080, 30), 2, 4), false));
        assert_eq!(select_video("00 00 02 10 00000140 0 0 00 0 0 00", &["1080p60", "720p60"]).unwrap().0 .0, 8);
        assert_eq!(one("01", "01", "00000021"), ((5, (1280, 720, 30), 1, 1), false)); // baseline only
        assert_eq!(one("02", "04", "00002000"), ((13, (1920, 1080, 50), 2, 4), false)); // only 1080p50, level too low
        assert_eq!(one("01", "01", "00000400"), ((10, (1280, 720, 25), 1, 1), false));
        for odd in [
            "",
            "garbage",
            "00 00 02",
            "00 00 zz 04 00000080 00000000 00000000 00 0000 0000 00 none none",
            "00 00 02 04 00000000 00000000 00000000 00 0000 0000 00 none none",
            "00 00 02 04 80000000 00000000 00000000 00 0000 0000 00 none none",
        ] {
            assert_eq!(choose(odd), (SAFE, true), "{odd}");
        }
        assert!(select_video::<&str>("none", &[]).is_err());
    }

    #[test]
    fn audio_is_aac_when_both_can_and_lpcm_otherwise() {
        let both = "LPCM 00000003 00, AAC 0000000f 00";
        assert_eq!(select_audio(both, true), "AAC");
        assert_eq!(select_audio(both, false), "LPCM");
        assert_eq!(select_audio("LPCM 00000002 00", true), "LPCM");
        assert_eq!(select_audio("AAC 00000001 00", false), "AAC"); // nothing else is offered
        assert_eq!(select_audio("AC3 00000001 00", true), "LPCM");
        assert_eq!(select_audio("", true), "LPCM");
    }

    #[test]
    fn unparseable_and_unusable() {
        assert_eq!(parse_video_formats("none").unwrap_err().0, "unparseable wfd_video_formats: 'none'");
        let caps = Caps { profile: 1, level: 4, cea: 1 << 2, vesa: 0, hh: 0 };
        assert!(choose_video::<&str>(&caps, &[]).is_err());
    }

    #[test]
    fn video_param_and_levels() {
        assert_eq!(format_video_param(7, 1, 4), "00 00 01 04 00000080 00000000 00000000 00 0000 0000 00 none none");
        let caps = parse_video_formats(ROKU).unwrap();
        assert_eq!(choose_video(&caps, &["1080p60"]).unwrap(), (8, (1920, 1080, 60), 2, 0x10));
        assert_eq!(level_name(0x10), Some("4.2"));
    }

    #[test]
    fn message_parsing() {
        let raw = b"SET_PARAMETER rtsp://x RTSP/1.0\r\nCSeq: 4\r\nContent-Length: 27\r\n\r\nwfd_trigger_method: SETUP\r\nrest";
        let m = Msg::read(&mut &raw[..]).unwrap();
        assert!(m.is_request());
        assert_eq!((m.method(), m.cseq()), ("SET_PARAMETER", 4));
        assert_eq!(parse_params(&m.body)["wfd_trigger_method"], "SETUP");
        let r = Msg::read(&mut &b"RTSP/1.0 200 OK\r\ncseq: 9\r\n\r\n"[..]).unwrap();
        assert!(!r.is_request());
        assert_eq!(r.cseq(), 9);
    }

    #[test]
    fn a_message_has_a_largest_size() {
        use std::io::{repeat, BufReader, ErrorKind::InvalidData};
        let read = |head: String, then: u8| {
            let mut r = BufReader::new(head.as_bytes().chain(repeat(then).take(1 << 20)));
            Msg::read(&mut r).map(|m| m.body.len()).map_err(|e| e.kind())
        };
        let lines = |n: usize| "RTSP/1.0 200 OK\r\n".to_string() + &"X-Long: yyyyyyyy\r\n".repeat(n);
        assert_eq!(read(lines(900) + "Content-Length: 65536\r\n\r\n", b'z'), Ok(65536));
        assert_eq!(read(lines(1000) + "\r\n", b'z'), Err(InvalidData));
        assert_eq!(read(lines(1), b'z'), Err(InvalidData)); // a line without an end
        assert_eq!(read(lines(1) + "Content-Length: 65537\r\n\r\n", b'z'), Err(InvalidData));
        assert_eq!(read(lines(1) + "Content-Length: 18446744073709551615\r\n\r\n", b'z'), Err(InvalidData));
        // more than a usize holds, and no number: not a message without a body
        assert_eq!(read(lines(1) + "Content-Length: 18446744073709551616\r\n\r\n", b'z'), Err(InvalidData));
        assert_eq!(read(lines(1) + "Content-Length: many\r\n\r\n", b'z'), Err(InvalidData));
        assert_eq!(read(lines(1) + "\r\n", b'z'), Ok(0));
    }
}
