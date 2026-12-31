//! MPEG-TS over RTP (RFC 3550, RFC 2250) with what the TV may send back: lost packets to send again (generic NACK,
//! RFC 4585), a keyframe to make (PLI, FIR) and receiver reports. A TV that sends none of it costs nothing.

use super::ts;
use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// Seven transport stream packets to a datagram.
pub const PAYLOAD: usize = 7 * ts::PACKET;
const HEADER: usize = 12;
const PAYLOAD_TYPE: u8 = 33;
/// How long a sent packet is kept for a TV that asks for it again, as Windows does.
const KEPT: Duration = Duration::from_secs(20);
/// Most packets sent again per look, so that a broken or hostile report cannot fill the link.
const RESENDS: usize = 128;
/// A sender report this often.
const REPORT_EVERY: Duration = Duration::from_secs(5);
/// DSCP AF41, which Wi-Fi sends in the video queue.
const TOS: libc::c_int = 0x88;

/// What the TV said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A receiver report about this stream: the highest sequence number it has (counting wraps) and how many packets
    /// it has lost in all.
    Report {
        highest: u32,
        lost: i32,
    },
    /// This many packets were sent again.
    Resent(usize),
    Keyframe,
}

pub struct Sender {
    rtp: UdpSocket,
    rtcp: Option<UdpSocket>,
    to: SocketAddr,
    ssrc: u32,
    seq: u32, // the next one, counting wraps
    offset: u32,
    history: VecDeque<(u16, Instant, Vec<u8>)>,
    packets: u32,
    octets: u32,
    reported: Instant,
    last_time: u32,
}

fn random() -> u32 {
    RandomState::new().hash_one(Instant::now()) as u32
}

impl Sender {
    /// From UDP `port` (and `port + 1` for RTCP, if free) to the TV's `to`. `ssrc` 0: pick one.
    pub fn new(port: u16, to: SocketAddr, ssrc: u32) -> std::io::Result<Self> {
        let any: IpAddr =
            if to.is_ipv4() { std::net::Ipv4Addr::UNSPECIFIED.into() } else { std::net::Ipv6Addr::UNSPECIFIED.into() };
        let rtp = UdpSocket::bind((any, port))?;
        mark(&rtp);
        let rtcp = port.checked_add(1).filter(|_| port != 0).and_then(|p| UdpSocket::bind((any, p)).ok());
        if let Some(s) = &rtcp {
            s.set_nonblocking(true)?;
        }
        let first = random() & 0xFFFF;
        let ssrc = if ssrc == 0 { random() } else { ssrc };
        let (history, reported) = (VecDeque::new(), Instant::now());
        Ok(Sender {
            rtp,
            rtcp,
            to,
            ssrc,
            seq: first,
            offset: random(),
            history,
            packets: 0,
            octets: 0,
            reported,
            last_time: 0,
        })
    }

    /// The sequence number of the last packet sent, counting wraps.
    pub fn highest(&self) -> u32 {
        self.seq.wrapping_sub(1)
    }

    /// Send transport stream packets at `clock` (90 kHz). Returns the longest a single send took.
    pub fn send(&mut self, stream: &[u8], clock: u64) -> std::io::Result<Duration> {
        let mut slowest = Duration::ZERO;
        self.last_time = (clock as u32).wrapping_add(self.offset);
        for payload in stream.chunks(PAYLOAD) {
            let mut packet = Vec::with_capacity(HEADER + payload.len());
            packet.extend([0x80, PAYLOAD_TYPE]);
            packet.extend((self.seq as u16).to_be_bytes());
            packet.extend(self.last_time.to_be_bytes());
            packet.extend(self.ssrc.to_be_bytes());
            packet.extend_from_slice(payload);
            let now = Instant::now();
            while self.history.front().is_some_and(|(_, at, _)| now - *at > KEPT) {
                self.history.pop_front();
            }
            self.history.push_back((self.seq as u16, now, packet));
            self.seq = self.seq.wrapping_add(1);
            let sent = self.rtp.send_to(&self.history[self.history.len() - 1].2, self.to);
            slowest = slowest.max(now.elapsed());
            match sent {
                Ok(_) => {
                    self.packets = self.packets.wrapping_add(1);
                    self.octets = self.octets.wrapping_add(payload.len() as u32);
                }
                // the TV is not listening yet or any more; the RTSP session says which
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => {}
                Err(e) => return Err(e),
            }
        }
        Ok(slowest)
    }

    /// Call often: answers what the TV sent and sends the sender report when it is due.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        let mut wanted = Vec::new();
        let mut buf = [0u8; 2048];
        for socket in [Some(&self.rtp), self.rtcp.as_ref()].into_iter().flatten() {
            for _ in 0..64 {
                let Some((n, from)) = receive(socket, &mut buf) else { break };
                if from.ip().to_canonical() == self.to.ip().to_canonical() {
                    read(&buf[..n], self.ssrc, &mut events, &mut wanted);
                }
            }
        }
        wanted.truncate(RESENDS);
        let mut resent = 0;
        for seq in wanted {
            if let Some(packet) = self.kept(seq) {
                resent += usize::from(self.rtp.send_to(packet, self.to).is_ok());
            }
        }
        if resent > 0 {
            events.push(Event::Resent(resent));
        }
        if self.reported.elapsed() >= REPORT_EVERY {
            self.reported = Instant::now();
            self.report();
        }
        events
    }

    /// The packet with this sequence number. The history has consecutive numbers, and at a high bitrate more than one
    /// round of them: then the newest.
    fn kept(&self, seq: u16) -> Option<&[u8]> {
        let mut at = usize::from(seq.wrapping_sub(self.history.front()?.0));
        while at + 0x1_0000 < self.history.len() {
            at += 0x1_0000;
        }
        self.history.get(at).map(|(_, _, packet)| packet.as_slice())
    }

    fn report(&self) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let ntp =
            ((now.as_secs() + 2_208_988_800) as u32, ((u64::from(now.subsec_nanos()) << 32) / 1_000_000_000) as u32);
        let mut p = vec![0x80, 200, 0, 6];
        for word in [self.ssrc, ntp.0, ntp.1, self.last_time, self.packets, self.octets] {
            p.extend(word.to_be_bytes());
        }
        let to = SocketAddr::new(self.to.ip(), self.to.port().wrapping_add(1));
        let _ = self.rtcp.as_ref().unwrap_or(&self.rtp).send_to(&p, to);
    }
}

fn mark(socket: &UdpSocket) {
    use std::os::fd::AsRawFd;
    let tos = TOS;
    // SAFETY: a plain option call with a valid int; a system that refuses only leaves the packets unmarked
    unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_TOS,
            std::ptr::addr_of!(tos).cast(),
            std::mem::size_of_val(&tos) as libc::socklen_t,
        );
    }
}

/// One waiting datagram, without waiting (the RTP socket stays blocking for sends).
fn receive(socket: &UdpSocket, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
    let was = socket.set_nonblocking(true);
    let got = socket.recv_from(buf).ok();
    let _ = was.and(socket.set_nonblocking(false));
    got
}

fn be32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
}

/// Read a compound RTCP datagram, keeping what is about the stream `ssrc`.
pub fn read(data: &[u8], ssrc: u32, events: &mut Vec<Event>, wanted: &mut Vec<u16>) {
    let mut rest = data;
    while rest.len() >= 8 && rest[0] >> 6 == 2 {
        let len = 4 * (1 + usize::from(u16::from_be_bytes([rest[2], rest[3]])));
        let Some(p) = rest.get(..len) else { break };
        rest = &rest[len..];
        let (count, kind) = (p[0] & 0x1F, p[1]);
        match (kind, count) {
            (200 | 201, _) => {
                let blocks = p.get(if kind == 200 { 28 } else { 8 }..).unwrap_or_default();
                for b in blocks.chunks(24).take(count.into()).filter(|b| b.len() == 24 && be32(b, 0) == ssrc) {
                    let lost = ((be32(b, 4) << 8) as i32) >> 8; // 24 bits, signed
                    events.push(Event::Report { highest: be32(b, 8), lost });
                }
            }
            (205, 1) if be32(p, 8) == ssrc => {
                for e in p.get(12..).unwrap_or_default().chunks(4).filter(|e| e.len() == 4) {
                    let (first, more) = (u16::from_be_bytes([e[0], e[1]]), u16::from_be_bytes([e[2], e[3]]));
                    wanted.push(first);
                    let others = (0..16u16).filter(|i| more & (1 << i) != 0);
                    wanted.extend(others.map(|i| first.wrapping_add(i + 1)));
                }
            }
            (206, 1) if be32(p, 8) == ssrc => events.push(Event::Keyframe),
            (206, 4) if be32(p, 12) == ssrc => events.push(Event::Keyframe),
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "rtp_tests.rs"]
mod tests;
