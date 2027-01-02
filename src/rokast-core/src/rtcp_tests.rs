use super::*;
use std::cell::RefCell;
use std::process::{Command, Stdio};

/// A receiver report about one source: 3/256 lost lately, -1 in all, highest sequence 0x1234, jitter 77.
fn report() -> Vec<u8> {
    let mut p = vec![0x81, 201, 0, 7];
    p.extend(1u32.to_be_bytes());
    p.extend(2u32.to_be_bytes());
    p.extend([3, 0xff, 0xff, 0xff]);
    p.extend(0x0001_1234u32.to_be_bytes());
    p.extend(77u32.to_be_bytes());
    p.extend([0; 8]);
    p
}

#[test]
fn reads_reports_and_requests() {
    let said = ": lost 3/256 since the last, -1 in all, highest seq 4660, jitter 77 (90 kHz)";
    assert_eq!(describe(&report()), format!("receiver report{said}"));
    let mut compound = report();
    compound.extend([0x81, 205, 0, 3, 0, 0, 0, 1, 0, 0, 0, 2, 0, 100, 0, 5]); // NACK
    compound.extend([0x81, 206, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2]); // PLI
    let words = describe(&compound);
    assert!(words.ends_with("NACK, asks again for packets 100+0005; picture loss indication (asks for a keyframe)"));
    // cut short, not RTCP, empty
    assert!(describe(&report()[..12]).starts_with("12 bytes that are no RTCP, starting 81c90007"));
    assert!(describe(b"hello").starts_with("5 bytes that are no RTCP"));
    assert_eq!(describe(&[]), "an empty datagram");
}

#[test]
fn the_switch_is_off_unless_asked_for() {
    let env = |v: &str| Env::from([("ROKAST_RTCP_LOG".to_string(), v.to_string())]);
    assert!(!enabled(&Env::new()) && !enabled(&env("0")) && !enabled(&env("")));
    assert!(enabled(&env("1")) && enabled(&env("on")));
}

/// A real ffmpeg as our child, sending to a pretend TV on this computer, which answers it.
#[test]
#[cfg_attr(target_os = "freebsd", ignore = "borrows the sockets with pidfd_getfd, which is not there")]
fn logs_what_comes_back_to_ffmpegs_ports() {
    let tv = UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = tv.local_addr().unwrap().port();
    let port = 30_000 + (std::process::id() % 10_000) as u16 * 2;
    let url = format!("rtp://127.0.0.1:{to}?localport={port}");
    let spawned = Command::new("ffmpeg")
        .args(["-v", "quiet", "-nostdin", "-re", "-f", "lavfi", "-i", "testsrc=size=64x64:rate=10", "-t", "20"])
        .args(["-c:v", "mpeg2video", "-f", "rtp_mpegts", &url])
        .stdin(Stdio::null())
        .spawn();
    let Ok(mut ffmpeg) = spawned else { return }; // no ffmpeg here: nothing to borrow from
    tv.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut buf = [0; 2048];
    tv.recv_from(&mut buf).expect("the stream");
    let lines = RefCell::new(Vec::new());
    let log = |m: &str| lines.borrow_mut().push(m.to_string());
    let mut watch = Watch::new("127.0.0.1".parse().unwrap(), port);
    let mut other = Watch::new("192.0.2.1".parse().unwrap(), port);
    tv.send_to(&report(), ("127.0.0.1", port + 1)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    watch.poll(ffmpeg.id(), &log);
    let first = lines.borrow().clone();
    // from another address: not the TV's, not logged
    tv.send_to(&report(), ("127.0.0.1", port + 1)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    other.poll(ffmpeg.id(), &log);
    let after = lines.borrow().len();
    ffmpeg.kill().unwrap();
    ffmpeg.wait().unwrap();
    if first.iter().any(|l| l.starts_with("rtcp: cannot read")) {
        return; // a sandbox without pidfd_getfd
    }
    // nothing of ffmpeg's is kept: the next one can have the ports
    UdpSocket::bind(("0.0.0.0", port)).expect("RTP port free again");
    UdpSocket::bind(("0.0.0.0", port + 1)).expect("RTCP port free again");
    assert_eq!(first.len(), 1, "{first:?}");
    let want = format!("rtcp: from the TV, port {to} to {}: receiver report: lost 3/256", port + 1);
    assert!(first[0].starts_with(&want), "{}", first[0]);
    assert_eq!(after, 1, "{:?}", lines.borrow());
}
