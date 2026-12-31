//! MPEG-2 transport stream (ISO 13818-1) as Wi-Fi Display wants it: one program with H.264 and AAC or LPCM audio.
//! Times are in ticks of 90 kHz from any start; audio and video share the clock.

pub const PACKET: usize = 188;
pub const PMT_PID: u16 = 0x0100;
pub const VIDEO_PID: u16 = 0x1011;
pub const AUDIO_PID: u16 = 0x1100;
/// The clock travels alone, in packets with no payload.
pub const PCR_PID: u16 = 0x1000;
const STREAM_ID: u16 = 0x4B47;
/// PAT and PMT again after this long, and before every keyframe.
const PSI_EVERY: u64 = 9_000; // 100 ms
/// A clock packet when this long has passed without one, looked at as each picture or piece of sound is muxed. Windows
/// waits about 50 ms; the standard allows 100.
const PCR_EVERY: u64 = 2_700; // 30 ms
/// How far the time stamps are ahead of the capture time: what there is to encode, send, receive and decode a picture
/// in. Not confirmed on a TV.
pub const CLOCK_LEAD: u64 = 9_000; // 100 ms
/// One LPCM packet: 6 units of 80 sample pairs, 16 bit, 48 kHz stereo: 10 ms.
pub const LPCM_BYTES: usize = 6 * 80 * 4;
const LPCM_HEADER: [u8; 4] = [0xA0, 0x06, 0x00, 0x11];
/// From this size on a video PES leaves its length open, as Windows does.
const OPEN_LENGTH: usize = 65_419;
/// A clock packet after this long with nothing to mux at all.
const PCR_IDLE: u64 = 9_000; // 100 ms
/// Access unit delimiter, which every access unit of H.264 in a transport stream starts with.
const AUD: [u8; 6] = [0, 0, 0, 1, 0x09, 0xF0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audio {
    /// AAC-LC, each access unit with its ADTS header.
    Aac,
    /// 16 bit little-endian stereo in, any amount at a time.
    Lpcm,
}

pub struct Muxer {
    audio: Option<Audio>,
    cc: [u8; 4], // PAT, PMT, video, audio
    last_psi: Option<u64>,
    last_pcr: Option<u64>,
    lpcm: Vec<u8>,
    lpcm_pts: u64, // of the first sample held back
}

impl Muxer {
    pub fn new(audio: Option<Audio>) -> Self {
        Muxer { audio, cc: [0; 4], last_psi: None, last_pcr: None, lpcm: Vec::new(), lpcm_pts: 0 }
    }

    /// Append the packets of one H.264 access unit (Annex B) to `out`. `clock` is the time now; `pts` when it was
    /// captured.
    pub fn video(&mut self, au: &[u8], pts: u64, key: bool, clock: u64, out: &mut Vec<u8>) {
        self.tables(clock, key, out);
        self.clock_due(clock, out);
        let has_aud = au.starts_with(&AUD[..5]) || au.starts_with(&AUD[1..5]);
        let len = au.len() + if has_aud { 0 } else { AUD.len() };
        let mut pes = pes_head(0xE0, pts + CLOCK_LEAD, len);
        if !has_aud {
            pes.extend_from_slice(&AUD);
        }
        pes.extend_from_slice(au);
        self.packets(VIDEO_PID, 2, &pes, key, out);
    }

    /// Append the packets for some audio to `out`; LPCM is kept until there is a packet's worth.
    pub fn audio(&mut self, data: &[u8], pts: u64, clock: u64, out: &mut Vec<u8>) {
        match self.audio {
            None => {}
            Some(Audio::Aac) => self.audio_pes(0xC0, data, data.len(), pts, clock, out),
            Some(Audio::Lpcm) => {
                if self.lpcm.is_empty() {
                    self.lpcm_pts = pts;
                }
                self.lpcm.extend_from_slice(data);
                while self.lpcm.len() >= LPCM_BYTES {
                    let mut payload = LPCM_HEADER.to_vec();
                    payload
                        .extend(self.lpcm.drain(..LPCM_BYTES).collect::<Vec<_>>().chunks(2).flat_map(|s| [s[1], s[0]]));
                    let at = self.lpcm_pts;
                    self.lpcm_pts += 900;
                    self.audio_pes(0xBD, &payload, payload.len(), at, clock, out);
                }
            }
        }
    }

    fn audio_pes(&mut self, id: u8, data: &[u8], len: usize, pts: u64, clock: u64, out: &mut Vec<u8>) {
        self.tables(clock, false, out);
        self.clock_due(clock, out);
        let mut pes = pes_head(id, pts + CLOCK_LEAD, len);
        pes.extend_from_slice(data);
        self.packets(AUDIO_PID, 3, &pes, false, out);
    }

    fn tables(&mut self, clock: u64, key: bool, out: &mut Vec<u8>) {
        if !key && self.last_psi.is_some_and(|t| clock < t + PSI_EVERY) {
            return;
        }
        self.last_psi = Some(clock);
        let [hi, lo] = STREAM_ID.to_be_bytes();
        let pat = section(0x00, [hi, lo], &[0, 1, 0xE0 | (PMT_PID >> 8) as u8, PMT_PID as u8]);
        self.table(0, 0, &pat, out);
        let pid = |p: u16| [0xE0 | (p >> 8) as u8, p as u8];
        let mut body = pid(PCR_PID).to_vec();
        body.extend([0xF0, 0]); // no program descriptors
        body.push(0x1B);
        body.extend(pid(VIDEO_PID));
        body.extend([0xF0, 0]);
        match self.audio {
            Some(Audio::Aac) => {
                body.push(0x0F);
                body.extend(pid(AUDIO_PID));
                body.extend([0xF0, 0]);
            }
            Some(Audio::Lpcm) => {
                body.push(0x83);
                body.extend(pid(AUDIO_PID));
                body.extend([0xF0, 4, 0x83, 0x02, 0x46, 0x3F]); // Wi-Fi Display's LPCM audio stream descriptor
            }
            None => {}
        }
        let pmt = section(0x02, [0, 1], &body);
        self.table(PMT_PID, 1, &pmt, out);
    }

    fn table(&mut self, pid: u16, counter: usize, section: &[u8], out: &mut Vec<u8>) {
        let start = out.len();
        out.extend([0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10 | self.cc[counter], 0]);
        self.cc[counter] = (self.cc[counter] + 1) & 0x0F;
        out.extend_from_slice(section);
        out.resize(start + PACKET, 0xFF);
    }

    /// Call when there is nothing to mux: the clock goes on without pictures or sound.
    pub fn idle(&mut self, clock: u64, out: &mut Vec<u8>) {
        if self.last_pcr.is_some_and(|t| clock >= t + PCR_IDLE) {
            self.clock_due(clock, out);
        }
    }

    fn clock_due(&mut self, clock: u64, out: &mut Vec<u8>) {
        if self.last_pcr.is_some_and(|t| clock < t + PCR_EVERY) {
            return;
        }
        self.last_pcr = Some(clock);
        let start = out.len();
        // no payload, so the continuity counter stays
        out.extend([0x47, (PCR_PID >> 8) as u8, PCR_PID as u8, 0x20, 183, 0x10]);
        out.extend(pcr(clock));
        out.resize(start + PACKET, 0xFF);
    }

    fn packets(&mut self, pid: u16, counter: usize, pes: &[u8], key: bool, out: &mut Vec<u8>) {
        let mut rest = pes;
        let mut first = true;
        while !rest.is_empty() {
            // the adaptation field, without its length byte
            let mut field = Vec::new();
            if first && key {
                field.push(0x40); // random access
            }
            let mut used = if field.is_empty() { 0 } else { field.len() + 1 };
            let room = PACKET - 4 - used;
            let stuffing = room.saturating_sub(rest.len());
            if stuffing > 0 {
                if used == 0 {
                    used = 1; // the length byte, which may be all there is
                    if stuffing > 1 {
                        field.push(0);
                        field.resize(stuffing - 1, 0xFF);
                        used += field.len();
                    }
                } else {
                    field.resize(field.len() + stuffing, 0xFF);
                    used += stuffing;
                }
            }
            let start = if first { 0x40 } else { 0 };
            let control = if used > 0 { 0x30 } else { 0x10 };
            out.extend([0x47, start | (pid >> 8) as u8, pid as u8, control | self.cc[counter]]);
            self.cc[counter] = (self.cc[counter] + 1) & 0x0F;
            if used > 0 {
                out.push(field.len() as u8);
                out.extend_from_slice(&field);
            }
            let n = (PACKET - 4 - used).min(rest.len());
            out.extend_from_slice(&rest[..n]);
            rest = &rest[n..];
            first = false;
        }
    }
}

/// The start of a PES packet with its time stamp. `len`: of the payload.
fn pes_head(id: u8, pts: u64, len: usize) -> Vec<u8> {
    let audio = id != 0xE0;
    // audio has two stuffing bytes after the time stamp, as Windows sends it
    let stuffing: &[u8] = if audio { &[0xFF, 0xFF] } else { &[] };
    let len = len + 8 + stuffing.len();
    let open = len > 0xFFFF || (!audio && len - 8 >= OPEN_LENGTH);
    let len = if open { 0 } else { len as u16 };
    let mut h = vec![0, 0, 1, id];
    h.extend(len.to_be_bytes());
    h.extend([0x84, 0x80, 5 + stuffing.len() as u8]); // data aligned; a PTS (no B-frames, so no DTS)
    let t = pts & 0x1_FFFF_FFFF;
    h.extend([
        0x21 | ((t >> 29) & 0x0E) as u8,
        (t >> 22) as u8,
        0x01 | ((t >> 14) & 0xFE) as u8,
        (t >> 7) as u8,
        0x01 | ((t << 1) & 0xFE) as u8,
    ]);
    h.extend_from_slice(stuffing);
    h
}

fn pcr(clock: u64) -> [u8; 6] {
    let base = clock & 0x1_FFFF_FFFF;
    [(base >> 25) as u8, (base >> 17) as u8, (base >> 9) as u8, (base >> 1) as u8, ((base & 1) << 7) as u8 | 0x7E, 0]
}

/// A PSI section: table id, the id it is about, current and only section, the body and the CRC.
fn section(table: u8, id: [u8; 2], body: &[u8]) -> Vec<u8> {
    let len = (body.len() + 9) as u16;
    let mut s = vec![table, 0xB0 | (len >> 8) as u8, len as u8, id[0], id[1], 0xC1, 0, 0];
    s.extend_from_slice(body);
    s.extend(crc32(&s).to_be_bytes());
    s
}

fn crc32(data: &[u8]) -> u32 {
    data.iter().fold(0xFFFF_FFFF, |crc, &byte| {
        (0..8).fold(crc ^ (u32::from(byte) << 24), |c, _| (c << 1) ^ if c & 0x8000_0000 != 0 { 0x04C1_1DB7 } else { 0 })
    })
}

#[cfg(test)]
#[path = "ts_tests.rs"]
mod tests;
