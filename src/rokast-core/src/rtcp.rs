//! Opt-in (`ROKAST_RTCP_LOG=1`): log what the TV sends back to the stream's UDP ports (RTCP, RFC 3550 and 4585).
//! rokast does not act on any of it; one run with a TV shows whether it reports loss or asks for packets again.
//!
//! ffmpeg holds those ports and never reads them. Each look borrows its sockets (`pidfd_getfd`, allowed for its
//! parent), takes what is waiting and gives them back at once, so that they are free for the next ffmpeg. Nothing
//! is sent and no socket option is changed.

use crate::Env;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// How often to look; the socket keeps what arrives in between.
const EVERY: Duration = Duration::from_millis(500);
/// After this long with nothing from the TV, say so (once). RTCP is due every few seconds.
const QUIET: Duration = Duration::from_secs(20);
/// Most datagrams logged per look; the rest are only counted.
const LINES: usize = 4;

/// `ROKAST_RTCP_LOG=1` (also `true`, `yes`, `on`). Anything else, including unset, is off.
pub fn enabled(env: &Env) -> bool {
    matches!(
        env.get("ROKAST_RTCP_LOG").map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

pub struct Watch {
    tv: IpAddr,
    port: u16, // ffmpeg's RTP port; its RTCP port is the next one
    started: Instant,
    next: Instant,
    heard: u64,
    said_quiet: bool,
    said_failed: bool,
}

impl Watch {
    pub fn new(tv: IpAddr, port: u16) -> Self {
        let now = Instant::now();
        Watch { tv, port, started: now, next: now, heard: 0, said_quiet: false, said_failed: false }
    }

    /// Call often while `pid` (ffmpeg) streams.
    pub fn poll(&mut self, pid: u32, log: &dyn Fn(&str)) {
        let now = Instant::now();
        if now < self.next {
            return;
        }
        self.next = now + EVERY;
        match sockets(pid, self.port) {
            Ok(found) => self.drain(&found, log),
            Err(e) if !self.said_failed => {
                self.said_failed = true;
                log(&format!("rtcp: cannot read ffmpeg's sockets, so nothing the TV sends is logged: {e}"));
            }
            Err(_) => {}
        }
        if self.heard == 0 && !self.said_quiet && !self.said_failed && now - self.started >= QUIET {
            self.said_quiet = true;
            let (s, rtp, rtcp) = (QUIET.as_secs(), self.port, self.port.wrapping_add(1));
            log(&format!("rtcp: nothing from the TV on UDP ports {rtp} and {rtcp} in {s} s"));
        }
    }

    fn drain(&mut self, sockets: &[(UdpSocket, u16)], log: &dyn Fn(&str)) {
        let (mut lines, mut more) = (0, 0u32);
        let mut buf = [0u8; 2048];
        for (socket, local) in sockets {
            // bounded: a flood must not hold up the session
            for _ in 0..256 {
                let Some((n, from)) = receive(socket, &mut buf) else { break };
                if from.ip().to_canonical() != self.tv.to_canonical() {
                    continue;
                }
                self.heard += 1;
                if lines < LINES {
                    lines += 1;
                    let what = describe(&buf[..n]);
                    log(&format!("rtcp: from the TV, port {} to {local}: {what}", from.port()));
                } else {
                    more += 1;
                }
            }
        }
        if more > 0 {
            log(&format!("rtcp: {more} more from the TV, not shown"));
        }
    }
}

/// FreeBSD has no `pidfd_getfd`, which is what borrows them.
#[cfg(target_os = "freebsd")]
fn sockets(_pid: u32, _port: u16) -> std::io::Result<Vec<(UdpSocket, u16)>> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "FreeBSD has no way to borrow them"))
}

/// The UDP sockets of `pid` bound to `port` or `port + 1`, borrowed.
#[cfg(not(target_os = "freebsd"))]
fn sockets(pid: u32, port: u16) -> std::io::Result<Vec<(UdpSocket, u16)>> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let owned = |r: libc::c_long| {
        if r < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so r is a new descriptor that only this owns
        Ok(unsafe { OwnedFd::from_raw_fd(r as i32) })
    };
    // SAFETY: plain system calls with integer arguments
    let process = owned(unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) })?;
    let mut found = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd"))?.flatten() {
        let is_socket = std::fs::read_link(entry.path()).is_ok_and(|l| l.to_string_lossy().starts_with("socket:"));
        let Some(fd) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()).filter(|_| is_socket) else {
            continue;
        };
        // SAFETY: as above
        let copy = owned(unsafe { libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), fd, 0) })?;
        let socket = UdpSocket::from(copy);
        // not an internet socket (PulseAudio's): no address
        let Ok(local) = socket.local_addr() else { continue };
        if local.port() == port || Some(local.port()) == port.checked_add(1) {
            found.push((socket, local.port()));
        }
    }
    Ok(found)
}

/// One waiting datagram and its sender, without waiting and without making the shared socket non-blocking.
fn receive(socket: &UdpSocket, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
    // SAFETY: all zeroes is a valid sockaddr_storage
    let mut addr: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&addr) as libc::socklen_t;
    // SAFETY: buf, addr and len are valid for the lengths given
    let n = unsafe {
        libc::recvfrom(
            socket.as_raw_fd(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            libc::MSG_DONTWAIT,
            std::ptr::addr_of_mut!(addr).cast(),
            &mut len,
        )
    };
    let n = usize::try_from(n).ok()?;
    let from = match i32::from(addr.ss_family) {
        libc::AF_INET => {
            // SAFETY: the family says this is a sockaddr_in, which sockaddr_storage is large and aligned enough for
            let a = unsafe { &*std::ptr::addr_of!(addr).cast::<libc::sockaddr_in>() };
            SocketAddr::from((a.sin_addr.s_addr.to_ne_bytes(), u16::from_be(a.sin_port)))
        }
        libc::AF_INET6 => {
            // SAFETY: as above, for sockaddr_in6
            let a = unsafe { &*std::ptr::addr_of!(addr).cast::<libc::sockaddr_in6>() };
            SocketAddr::from((a.sin6_addr.s6_addr, u16::from_be(a.sin6_port)))
        }
        _ => return None,
    };
    Some((n, from))
}

fn be32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
}

/// A compound RTCP datagram in words; anything else as its first bytes.
pub fn describe(data: &[u8]) -> String {
    let mut parts = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 && rest[0] >> 6 == 2 && (192..=223).contains(&rest[1]) {
        let len = 4 * (1 + usize::from(u16::from_be_bytes([rest[2], rest[3]])));
        let Some(packet) = rest.get(..len) else { break };
        parts.push(one(packet));
        rest = &rest[len..];
    }
    if !rest.is_empty() {
        let head: String = rest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        parts.push(format!("{} bytes that are no RTCP, starting {head}", rest.len()));
    }
    if parts.is_empty() {
        return "an empty datagram".into();
    }
    parts.join("; ")
}

fn one(p: &[u8]) -> String {
    let (count, kind) = (p[0] & 0x1f, p[1]);
    match kind {
        200 => format!("sender report{}", blocks(p, 28, count)),
        201 => format!("receiver report{}", blocks(p, 8, count)),
        202 => "source description".into(),
        203 => "goodbye".into(),
        204 => {
            let name = p.get(8..12).map(|n| String::from_utf8_lossy(n).escape_default().to_string());
            format!("application packet '{}', subtype {count}, {} bytes", name.unwrap_or_default(), p.len())
        }
        // generic NACK: each entry names a lost packet and, as bits, which of the next 16 are lost too
        205 if count == 1 => {
            let lost: Vec<String> = p
                .get(12..)
                .unwrap_or_default()
                .chunks(4)
                .filter(|e| e.len() == 4)
                .map(|e| format!("{}+{:04x}", u16::from_be_bytes([e[0], e[1]]), u16::from_be_bytes([e[2], e[3]])))
                .collect();
            format!("NACK, asks again for packets {}", lost.join(" "))
        }
        206 if count == 1 => "picture loss indication (asks for a keyframe)".into(),
        206 if count == 4 => "full intra request (asks for a keyframe)".into(),
        _ => format!("RTCP type {kind}, format {count}, {} bytes", p.len()),
    }
}

/// The 24-byte report blocks of a sender or receiver report, from `at`.
fn blocks(p: &[u8], at: usize, count: u8) -> String {
    let found: String = p
        .get(at..)
        .unwrap_or_default()
        .chunks(24)
        .filter(|b| b.len() == 24)
        .take(count.into())
        .map(|b| {
            let lost = ((be32(b, 4) << 8) as i32) >> 8; // 24 bits, signed
            format!(
                ": lost {}/256 since the last, {lost} in all, highest seq {}, jitter {} (90 kHz)",
                b[4],
                be32(b, 8) & 0xffff,
                be32(b, 12)
            )
        })
        .collect();
    if found.is_empty() {
        " without figures".into()
    } else {
        found
    }
}

#[cfg(test)]
#[path = "rtcp_tests.rs"]
mod tests;
