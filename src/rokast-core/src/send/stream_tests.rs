use super::*;
use std::cell::RefCell;
use std::net::UdpSocket;
use std::rc::Rc;
use std::time::Duration;

/// When, what, and the value.
type Asked = Rc<RefCell<Vec<(u64, &'static str, u64)>>>;

/// A picture every 33 ms of its own clock; notes what it is asked to do.
struct Fake {
    now: u64,
    asked: Asked,
}

impl Encoder for Fake {
    fn clock(&self) -> u64 {
        self.now
    }
    fn pull(&mut self) -> Result<Option<Item>, String> {
        self.now += 3000;
        Ok(Some(Item { video: true, data: vec![0, 0, 0, 1, 0x41, 1, 2, 3], pts: self.now, key: false }))
    }
    fn keyframe(&mut self) {
        self.asked.borrow_mut().push((self.now, "key", 0));
    }
    fn set_bitrate(&mut self, bitrate: u64) {
        self.asked.borrow_mut().push((self.now, "bitrate", bitrate));
    }
}

#[test]
fn a_second_keyframe_requests_at_most_every_half_second_and_reports_move_the_bitrate() {
    let tv = UdpSocket::bind("127.0.0.1:0").unwrap();
    tv.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let asked = Asked::default();
    let sender = Sender::new(0, tv.local_addr().unwrap(), 0x42).unwrap();
    let mut stream = Stream::new(Fake { now: 0, asked: asked.clone() }, Muxer::new(None), sender, 12_000_000, 0);
    let quiet = |_: String| {};
    for _ in 0..30 {
        stream.step(&quiet).unwrap();
    }
    assert_eq!(*asked.borrow(), [(3000 + SECOND_KEY, "key", 0)], "without the TV saying anything");

    asked.borrow_mut().clear();
    stream.request_key();
    stream.step(&quiet).unwrap();
    stream.request_key(); // too soon: kept until the half second is over
    for _ in 0..30 {
        stream.step(&quiet).unwrap();
    }
    let times: Vec<u64> = asked.borrow().iter().map(|a| a.0).collect();
    assert_eq!(times.len(), 2, "{times:?}");
    assert!(times[1] - times[0] >= KEY_EVERY && times[1] - times[0] < KEY_EVERY + 3000);

    // the TV reports loss, and asks for a picture (quick sends then take the bitrate back up: rate.rs)
    asked.borrow_mut().clear();
    let mut buf = [0; 2048];
    let (_, from) = tv.recv_from(&mut buf).unwrap();
    let words = |w: &[u32]| w.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
    let report = [vec![0x81, 201, 0, 7], words(&[9, 0x42, 50, 0, 0, 0, 0])].concat();
    let picture = [vec![0x81, 206, 0, 2], words(&[9, 0x42])].concat();
    tv.send_to(&[report, picture].concat(), from).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    for _ in 0..30 {
        stream.step(&quiet).unwrap();
    }
    let what: Vec<_> = asked.borrow().iter().map(|a| (a.1, a.2)).collect();
    assert_eq!(what[..2], [("bitrate", 11_000_000), ("key", 0)], "{what:?}");
}
