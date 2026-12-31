use super::*;

fn tv() -> (UdpSocket, SocketAddr) {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let at = s.local_addr().unwrap();
    (s, at)
}

fn take(s: &UdpSocket) -> (Vec<u8>, SocketAddr) {
    let mut buf = [0; 2048];
    let (n, from) = s.recv_from(&mut buf).unwrap();
    (buf[..n].to_vec(), from)
}

fn packet(kind: u8, count: u8, words: &[u32]) -> Vec<u8> {
    let mut p = vec![0x80 | count, kind, 0, words.len() as u8];
    p.extend(words.iter().flat_map(|w| w.to_be_bytes()));
    p
}

#[test]
fn seven_packets_to_a_datagram_and_a_lost_one_is_sent_again_unchanged() {
    let (tv, at) = tv();
    let mut sender = Sender::new(0, at, 0x1234_5678).unwrap();
    let stream: Vec<u8> = (0..16 * ts::PACKET).map(|i| (i / ts::PACKET) as u8).collect();
    sender.send(&stream, 90_000).unwrap();
    let got: Vec<Vec<u8>> = (0..3).map(|_| take(&tv).0).collect();
    assert_eq!(got.iter().map(Vec::len).collect::<Vec<_>>(), [12 + PAYLOAD, 12 + PAYLOAD, 12 + 2 * ts::PACKET]);
    assert_eq!(got.iter().flat_map(|p| p[12..].to_vec()).collect::<Vec<_>>(), stream);
    let seq = |p: &[u8]| u16::from_be_bytes([p[2], p[3]]);
    assert!(got.iter().all(|p| p[0] == 0x80 && p[1] == 33 && p[8..12] == [0x12, 0x34, 0x56, 0x78]));
    assert_eq!(seq(&got[2]), seq(&got[0]).wrapping_add(2));
    assert_eq!(sender.highest() as u16, seq(&got[2]));

    // the first and the third are asked for again (the first, and as a bit the one two after it)
    let nack = packet(205, 1, &[1, 0x1234_5678, u32::from(seq(&got[0])) << 16 | 0b10]);
    let from = SocketAddr::from(([127, 0, 0, 1], sender.rtp.local_addr().unwrap().port()));
    tv.send_to(&nack, from).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(sender.poll(), [Event::Resent(2)]);
    assert_eq!(take(&tv).0, got[0]);
    assert_eq!(take(&tv).0, got[2]);
}

#[test]
fn nothing_is_taken_from_another_address_or_about_another_stream() {
    let report = packet(201, 1, &[9, 7, 0x00FF_FFFF, 70_000, 0, 0, 0]);
    let (mut events, mut wanted) = (Vec::new(), Vec::new());
    read(&report, 7, &mut events, &mut wanted);
    assert_eq!(events, [Event::Report { highest: 70_000, lost: -1 }]);
    events.clear();
    for p in [
        report.clone(),
        packet(205, 1, &[9, 7, 0x0001_0000]),
        packet(206, 1, &[9, 7]),
        packet(206, 4, &[9, 0, 7, 0x0100_0000]),
    ] {
        read(&p, 8, &mut events, &mut wanted);
        read(&p[..p.len() - 1], 7, &mut events, &mut wanted); // cut short
    }
    read(b"not RTCP at all", 7, &mut events, &mut wanted);
    assert_eq!((events.len(), wanted.len()), (0, 0));
    let both = [packet(206, 1, &[9, 7]), packet(206, 4, &[9, 0, 7, 0x0100_0000])].concat();
    read(&both, 7, &mut events, &mut wanted);
    assert_eq!(events, [Event::Keyframe, Event::Keyframe]);
}

#[test]
fn a_tv_that_is_not_listening_does_not_stop_the_stream() {
    let (gone, at) = tv();
    drop(gone);
    let mut sender = Sender::new(0, at, 0).unwrap();
    for i in 0..5 {
        sender.send(&[0x47; ts::PACKET], i * 3000).unwrap();
    }
    assert!(sender.poll().is_empty());
}

#[test]
fn after_the_sequence_numbers_go_round_the_newest_packet_is_the_one_sent_again() {
    let (_tv, at) = tv();
    let mut sender = Sender::new(0, at, 1).unwrap();
    let now = Instant::now();
    sender.history = (0..70_000u32).map(|i| (i as u16, now, i.to_be_bytes().to_vec())).collect();
    assert_eq!(sender.kept(5), Some(&65_541u32.to_be_bytes()[..]));
    assert_eq!(sender.kept(60_000), Some(&60_000u32.to_be_bytes()[..]));
    sender.history.truncate(10);
    assert_eq!(sender.kept(10), None);
}
