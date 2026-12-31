use super::*;
use std::process::Command;

/// (pid, starts a PES or section, continuity counter, the adaptation field, the payload) of each packet.
type Packet = (u16, bool, u8, Vec<u8>, Vec<u8>);

fn split(ts: &[u8]) -> Vec<Packet> {
    assert_eq!(ts.len() % PACKET, 0);
    ts.chunks(PACKET)
        .map(|p| {
            assert_eq!(p[0], 0x47);
            let (mut at, mut field) = (4, Vec::new());
            if p[3] & 0x20 != 0 {
                field = p[5..5 + p[4] as usize].to_vec();
                at = 5 + p[4] as usize;
            }
            let payload = if p[3] & 0x10 != 0 { p[at..].to_vec() } else { Vec::new() };
            (u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]), p[1] & 0x40 != 0, p[3] & 0x0F, field, payload)
        })
        .collect()
}

/// The PES packets of one PID, checking that no packet is missing.
fn pes(ts: &[u8], want: u16) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut last = None;
    for (pid, start, cc, _, payload) in split(ts) {
        if pid != want || payload.is_empty() {
            continue;
        }
        assert!(last.is_none_or(|l| cc == (l + 1) % 16), "continuity on {pid:#x}");
        last = Some(cc);
        if start {
            out.push(payload);
        } else {
            out.last_mut().unwrap().extend(payload);
        }
    }
    out
}

#[test]
fn every_length_of_access_unit_comes_out_as_it_went_in() {
    let mut mux = Muxer::new(None);
    let mut out = Vec::new();
    let sent: Vec<Vec<u8>> = (1..600).map(|n| [&AUD[..], &vec![n as u8; n]].concat()).collect();
    for (i, au) in sent.iter().enumerate() {
        let t = i as u64 * 3000;
        mux.video(au, t, i == 0, t, &mut out);
    }
    let got: Vec<Vec<u8>> = pes(&out, VIDEO_PID).iter().map(|p| p[14..].to_vec()).collect();
    assert_eq!(got, sent);
}

#[test]
fn the_tables_name_the_wifi_display_pids_and_their_crc_holds() {
    for (audio, entry) in
        [(Audio::Aac, vec![0x0F, 0xF1, 0x00, 0xF0, 0]), (Audio::Lpcm, vec![0x83, 0xF1, 0x00, 0xF0, 4])]
    {
        let mut out = Vec::new();
        Muxer::new(Some(audio)).video(&[0, 0, 1, 0x65], 0, true, 0, &mut out);
        let packets = split(&out);
        let (pat, pmt) = (&packets[0], &packets[1]);
        assert_eq!((pat.0, pmt.0), (0, PMT_PID));
        for p in [pat, pmt] {
            let s = &p.4[1..]; // after the pointer
            let n = 3 + (usize::from(s[1] & 0x0F) << 8 | usize::from(s[2]));
            assert_eq!(crc32(&s[..n]), 0, "a section with its own CRC leaves nothing");
        }
        assert_eq!(pat.4[4..6], [0x4B, 0x47]);
        assert!(pmt.4.windows(entry.len()).any(|w| w == entry), "{:x?}", pmt.4);
        assert_eq!(pmt.4[9..11], [0xF0, 0x00], "the clock's PID");
    }
    assert_eq!(crc32(b"123456789"), 0x0376_E6E7); // CRC-32/MPEG-2 check value
}

#[test]
fn the_clock_is_never_more_than_fifty_ms_apart_and_the_tables_come_back() {
    let mut mux = Muxer::new(Some(Audio::Aac));
    let mut out = Vec::new();
    mux.video(&[0, 0, 1, 0x65], 0, true, 0, &mut out);
    for i in 1..100u64 {
        mux.audio(&[0xFF; 100], i * 900, i * 900, &mut out); // no picture at all for a second
    }
    let clocks: Vec<u64> = split(&out)
        .iter()
        .filter(|p| p.3.first().is_some_and(|f| f & 0x10 != 0))
        .map(|p| p.3[1..6].iter().fold(0u64, |v, &b| v << 8 | u64::from(b)) >> 7)
        .collect();
    assert!(clocks.windows(2).all(|w| w[1] - w[0] <= 4500), "{clocks:?}");
    assert!(clocks.len() > 20);
    assert!(split(&out).iter().filter(|p| p.0 == 0).count() >= 9);
    assert!(split(&out)
        .iter()
        .filter(|p| !p.3.is_empty() && p.3[0] & 0x10 != 0)
        .all(|p| p.0 == PCR_PID && p.4.is_empty()));
    assert!(split(&out).iter().any(|p| p.0 == VIDEO_PID && p.3.first() == Some(&0x40)), "the keyframe is marked");
}

#[test]
fn lpcm_goes_out_in_ten_ms_packets_big_endian() {
    let mut mux = Muxer::new(Some(Audio::Lpcm));
    let mut out = Vec::new();
    let pcm: Vec<u8> = (0..2 * LPCM_BYTES + 100).map(|i| i as u8).collect();
    for part in pcm.chunks(700) {
        mux.audio(part, 90_000, 90_000, &mut out);
    }
    let got = pes(&out, AUDIO_PID);
    assert_eq!(got.len(), 2);
    for (i, p) in got.iter().enumerate() {
        assert_eq!(p[3], 0xBD);
        assert_eq!(usize::from(u16::from_be_bytes([p[4], p[5]])), p.len() - 6);
        assert_eq!((p[8], &p[14..16]), (7, &[0xFF, 0xFF][..]));
        assert_eq!(p[16..20], LPCM_HEADER);
        assert_eq!(p.len() - 20, LPCM_BYTES);
        let pts = u64::from(p[9] & 0x0E) << 29
            | u64::from(p[10]) << 22
            | u64::from(p[11] & 0xFE) << 14
            | u64::from(p[12]) << 7
            | u64::from(p[13]) >> 1;
        assert_eq!(pts, 90_000 + CLOCK_LEAD + 900 * i as u64);
    }
    assert_eq!(got[0][20..24], [1, 0, 3, 2]);
}

/// ffmpeg reads what the muxer writes: real H.264 and AAC, muxed here, decoded without a complaint.
#[test]
fn ffmpeg_decodes_what_the_muxer_writes() {
    let dir = tempfile::tempdir().unwrap();
    let file = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    let ran = |args: &[&str]| Command::new("ffmpeg").args(["-v", "error", "-nostdin", "-y"]).args(args).output();
    let video = ran(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=320x240:r=30",
        "-t",
        "1",
        "-c:v",
        "libx264",
        "-bf",
        "0",
        "-x264-params",
        "aud=1",
        "-f",
        "h264",
        &file("v.h264"),
    ]);
    let audio = ran(&["-f", "lavfi", "-i", "sine=r=48000", "-t", "1", "-ac", "2", "-c:a", "aac", &file("a.aac")]);
    if !matches!((&video, &audio), (Ok(v), Ok(a)) if v.status.success() && a.status.success()) {
        eprintln!("skipped: no ffmpeg with libx264 and aac");
        return;
    }
    let (video, audio) = (std::fs::read(file("v.h264")).unwrap(), std::fs::read(file("a.aac")).unwrap());
    let starts: Vec<usize> = video.windows(5).enumerate().filter(|(_, w)| *w == &AUD[..5]).map(|(i, _)| i).collect();
    let mut frames = Vec::new();
    for (i, &at) in starts.iter().enumerate() {
        frames.push(&video[at..*starts.get(i + 1).unwrap_or(&video.len())]);
    }
    assert_eq!(frames.len(), 30);
    let mut aac = Vec::new(); // one ADTS frame each
    let mut at = 0;
    while at + 7 <= audio.len() {
        let n =
            usize::from(audio[at + 3] & 3) << 11 | usize::from(audio[at + 4]) << 3 | usize::from(audio[at + 5] >> 5);
        aac.push(&audio[at..at + n]);
        at += n;
    }
    let mut mux = Muxer::new(Some(Audio::Aac));
    let mut out = Vec::new();
    let mut next = 0;
    for (i, frame) in frames.iter().enumerate() {
        let t = i as u64 * 3000;
        while next < aac.len() && next as u64 * 1920 <= t {
            mux.audio(aac[next], next as u64 * 1920, t, &mut out);
            next += 1;
        }
        mux.video(frame, t, i == 0, t, &mut out);
    }
    std::fs::write(file("out.ts"), &out).unwrap();
    let decoded = ran(&["-xerror", "-i", &file("out.ts"), "-f", "null", "-"]).unwrap();
    assert!(decoded.status.success() && decoded.stderr.is_empty(), "{}", String::from_utf8_lossy(&decoded.stderr));
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=codec_name,id,nb_read_packets",
            "-of",
            "csv=p=0",
        ])
        .arg(file("out.ts"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&probe.stdout);
    assert!(said.contains("h264,0x1011,30"), "{said}");
    assert!(said.contains(&format!("aac,0x1100,{next}")), "{said}");
}

#[test]
fn a_video_pes_says_its_length_until_it_is_large_and_the_clock_goes_on_alone() {
    let mut mux = Muxer::new(None);
    let mut out = Vec::new();
    mux.idle(0, &mut out);
    assert!(out.is_empty(), "no clock before the first picture");
    mux.video(&[&AUD[..], &[1; 100]].concat(), 0, true, 0, &mut out);
    mux.video(&[&AUD[..], &vec![1; OPEN_LENGTH]].concat(), 3000, false, 3000, &mut out);
    let got = pes(&out, VIDEO_PID);
    assert_eq!(usize::from(u16::from_be_bytes([got[0][4], got[0][5]])), got[0].len() - 6);
    assert_eq!(got[1][4..6], [0, 0]);
    out.clear();
    mux.idle(3000 + PCR_IDLE - 1, &mut out);
    assert!(out.is_empty());
    mux.idle(3000 + PCR_IDLE, &mut out);
    assert_eq!((out.len(), split(&out)[0].0), (PACKET, PCR_PID));
}
