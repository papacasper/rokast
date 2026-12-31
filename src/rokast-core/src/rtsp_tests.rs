//! WFD source vs a fake Roku sink: full M1..M7 handshake, no radio, no TV.
use super::*;
use std::cell::RefCell;
use std::os::fd::AsRawFd;

const CAPS: &str = "wfd_video_formats: 00 00 03 10 0001ffff 1fffffff 00000fff 00 0000 0000 11 none none\r\n\
                    wfd_audio_codecs: LPCM 00000003 00, AAC 0000000f 00\r\n\
                    wfd_client_rtp_ports: RTP/AVP/UDP;unicast 19000 0 mode=play\r\n";

#[derive(Default)]
struct Seen {
    get: Vec<String>,
    set: Vec<String>,
    setup_resp: Msg,
    play_resp: Msg,
}

/// Behaves like a Roku: connects to the source, answers M1, sends M2, answers M3/M4/M5, then M6 SETUP, M7 PLAY.
fn fake_sink(port: u16) -> Seen {
    let (seen, _r, _w) = handshake(port);
    std::thread::sleep(Duration::from_millis(100));
    seen // the sink closes the connection
}

/// The handshake up to PLAY; returns the connection so a test can go on with it.
fn handshake(port: u16) -> (Seen, BufReader<TcpStream>, TcpStream) {
    let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut w = s;
    let mut send = |t: &str| w.write_all(t.as_bytes()).unwrap();
    let mut read = || Msg::read(&mut r).unwrap();
    let mut seen = Seen::default();
    let m1 = read(); // source opens with M1
    assert!(m1.method() == "OPTIONS" && m1.headers["require"].contains("org.wfa.wfd1.0"));
    send(&format!(
        "RTSP/1.0 200 OK\r\nCSeq: {}\r\nPublic: org.wfa.wfd1.0, SETUP, PLAY, TEARDOWN, GET_PARAMETER, SET_PARAMETER\r\n\r\n",
        m1.cseq()
    ));
    send("OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n"); // M2
    let r2 = read();
    assert!(r2.start.starts_with("RTSP/1.0 200") && r2.headers["public"].contains("org.wfa.wfd1.0"));
    loop {
        let m = read();
        match m.method() {
            "GET_PARAMETER" => {
                seen.get.push(m.body.clone());
                send(&format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{CAPS}",
                    m.cseq(),
                    CAPS.len()
                ))
            }
            "SET_PARAMETER" => {
                seen.set.push(m.body.clone());
                send(&format!("RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\n", m.cseq()));
                if m.body.contains("wfd_trigger_method") {
                    break;
                }
            }
            _ => {}
        }
    }
    send("SETUP rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/UDP;unicast;client_port=19000\r\n\r\n");
    seen.setup_resp = read();
    let session = seen.setup_resp.headers["session"].split(';').next().unwrap().to_string();
    send(&format!("PLAY rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\n\r\n"));
    seen.play_resp = read();
    (seen, r, w)
}

#[test]
fn test_full_handshake_and_play() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || fake_sink(port));
    let logs = RefCell::new(vec![]);
    let log = |m: &str| logs.borrow_mut().push(m.to_string());
    let played = RefCell::new(None);
    let mut src = Source::new(vec!["1080p30".into()], &log);
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(10) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    let mut on_play = |n: &Negotiated, ip: &str, sp: u16| {
        *played.borrow_mut() = Some((n.clone(), ip.to_string(), sp));
        Ok(())
    };
    assert_eq!(src.serve(&l, &mut poll, &mut on_play), Ok(())); // ends when the sink closes
    let seen = sink.join().unwrap();
    let (n, ip, sp) = played.into_inner().expect("PLAY reached on_play");
    assert_eq!((n.width, n.height, n.fps), (1920, 1080, 30));
    assert_eq!(n.profile, "high"); // sink offers both -> Constrained High
    assert_eq!(n.audio, "AAC");
    assert_eq!(n.rtp_port, 19000);
    assert_eq!((ip.as_str(), sp), ("127.0.0.1", src.server_port));
    let m4 = &seen.set[0];
    assert!(m4.contains("wfd_presentation_URL: rtsp://127.0.0.1/wfd1.0/streamid=0 none"), "{m4}");
    assert!(m4.contains("wfd_video_formats: 00 00 02 04 00000080"), "{m4}"); // CHP, L4.0, only bit7 (1080p30)
    assert!(seen.setup_resp.headers["transport"].contains(&format!("server_port={}", src.server_port)));
    assert!(seen.play_resp.start.starts_with("RTSP/1.0 200"));
    let logs = logs.into_inner();
    assert_eq!(logs[0], "wfd: sink 127.0.0.1 connected");
    assert!(logs[1].starts_with("wfd: sink caps {'wfd_video_formats': '00 00 03 10"), "{}", logs[1]);
    assert_eq!(logs[2], "wfd: negotiated 1920x1080@30 high L4.0 AAC");
    assert_eq!(logs.last().unwrap(), "wfd: sink closed the connection");
}

/// Plays, then the poll stops the session (like Ctrl+C or the launcher's stop) once `stop_after` has passed.
fn stop_while_playing(
    sink: impl FnOnce(u16) -> Vec<String> + Send + 'static,
    stop_after: Duration,
) -> (Result<(), Fail>, Vec<String>, Vec<String>, Duration) {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || sink(port));
    let logs = RefCell::new(vec![]);
    let log = |m: &str| logs.borrow_mut().push(m.to_string());
    let mut src = Source::new(vec!["1080p30".into()], &log);
    let mut since: Option<Instant> = None;
    let mut poll = |playing: bool| {
        let t = *since.get_or_insert_with(Instant::now);
        if !playing {
            since = None;
        }
        if playing && t.elapsed() > stop_after {
            Err(Fail::Stop)
        } else {
            Ok(())
        }
    };
    let res = src.serve(&l, &mut poll, &mut |_, _, _| Ok(()));
    let stopped = Instant::now();
    let got = sink.join().unwrap();
    (res, logs.into_inner(), got, stopped.elapsed())
}

/// After PLAY: wait for our request(s), answer them; on the TEARDOWN trigger send M8 TEARDOWN if `m8` and read our
/// reply to it. Returns what it saw, one line each.
fn sink_after_play(port: u16, m8: bool) -> Vec<String> {
    let (_, mut r, mut w) = handshake(port);
    let mut got = vec![];
    while let Ok(m) = Msg::read(&mut r) {
        if !m.is_request() {
            got.push(format!("reply {}", m.start));
            if got.last().unwrap().contains("200") && got.iter().any(|g| g.starts_with("sent M8")) {
                break;
            }
            continue;
        }
        got.push(format!("{} {}", m.method(), m.body.trim()));
        w.write_all(format!("RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\n", m.cseq()).as_bytes()).unwrap();
        if m.body.contains("wfd_trigger_method: TEARDOWN") {
            if !m8 {
                std::thread::sleep(Duration::from_secs(3)); // never answers; the source must not wait for it
                break;
            }
            w.write_all(b"TEARDOWN rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 4\r\n\r\n").unwrap();
            got.push("sent M8".into());
        }
    }
    got
}

#[test]
fn a_stop_asks_the_sink_to_tear_down_first() {
    let (res, logs, got, _) = stop_while_playing(|p| sink_after_play(p, true), Duration::from_millis(300));
    assert_eq!(res, Err(Fail::Stop)); // still a stop for the caller
    assert_eq!(got[0], "SET_PARAMETER wfd_trigger_method: TEARDOWN", "{got:?}");
    assert_eq!(got[1], "sent M8");
    assert!(got[2].starts_with("reply RTSP/1.0 200"), "{got:?}"); // we answered the sink's M8
    assert_eq!(logs.last().unwrap(), "wfd: the sink tore the session down");
}

#[test]
fn a_sink_that_ignores_the_trigger_holds_the_stop_up_at_most_bye() {
    let t0 = Instant::now();
    let (res, logs, got, _) = stop_while_playing(|p| sink_after_play(p, false), Duration::from_millis(300));
    assert_eq!(res, Err(Fail::Stop));
    assert_eq!(got, vec!["SET_PARAMETER wfd_trigger_method: TEARDOWN"]);
    assert_eq!(logs.last().unwrap(), "wfd: the sink did not tear down within 2 s");
    assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed()); // handshake + 0.3 s + BYE + the sink's 3 s
}

#[test]
fn an_error_that_ends_the_session_also_sends_the_trigger() {
    // e.g. ffmpeg stopped: the caller joins again, and the TV must be free for it
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || sink_after_play(port, true));
    let log = |_: &str| {};
    let mut src = Source::new(vec!["1080p30".into()], &log);
    let mut poll = |playing: bool| if playing { Err(Fail::Err("ffmpeg stopped".into())) } else { Ok(()) };
    let res = src.serve(&l, &mut poll, &mut |_, _, _| Ok(()));
    assert_eq!(res, Err(Fail::Err("ffmpeg stopped".into())));
    assert_eq!(sink.join().unwrap()[0], "SET_PARAMETER wfd_trigger_method: TEARDOWN");
}

#[test]
fn no_trigger_when_the_sink_tore_down_itself() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (_, mut r, mut w) = handshake(port);
        w.write_all(b"TEARDOWN rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 4\r\n\r\n").unwrap();
        let mut got = vec![];
        while let Ok(m) = Msg::read(&mut r) {
            got.push(if m.is_request() { m.method().to_string() } else { m.start.clone() });
        }
        got // until the source closes
    });
    let log = |_: &str| {};
    let mut src = Source::new(vec!["1080p30".into()], &log);
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(10) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    assert_eq!(src.serve(&l, &mut poll, &mut |_, _, _| Ok(())), Ok(()));
    let got = sink.join().unwrap();
    assert_eq!(got.len(), 1, "{got:?}"); // only our 200 to its TEARDOWN, no trigger
    assert!(got[0].starts_with("RTSP/1.0 200"));
}

#[test]
fn a_second_play_keeps_the_running_stream() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (_, mut r, mut w) = handshake(port);
        w.write_all(b"PLAY rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 4\r\n\r\n").unwrap();
        Msg::read(&mut r).unwrap() // then the sink closes the connection
    });
    let log = |_: &str| {};
    let mut src = Source::new(vec![], &log);
    let (t0, mut plays) = (Instant::now(), 0);
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(10) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    let mut on_play = |_: &Negotiated, _: &str, _: u16| {
        plays += 1;
        Ok(())
    };
    assert_eq!(src.serve(&l, &mut poll, &mut on_play), Ok(()));
    assert!(sink.join().unwrap().start.starts_with("RTSP/1.0 200")); // still answered
    assert_eq!(plays, 1); // but nothing is started a second time
}

#[test]
fn a_play_before_the_format_does_not_count_as_playing() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let mut w = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut r = BufReader::new(w.try_clone().unwrap());
        w.write_all(b"PLAY rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 1\r\n\r\n").unwrap();
        while Msg::read(&mut r).is_ok() {} // our M1 and the reply
    });
    let log = |_: &str| {};
    let mut src = Source::new(vec![], &log);
    let (t0, mut plays) = (Instant::now(), 0);
    let mut poll = |playing: bool| {
        assert!(!playing, "nothing was started");
        if t0.elapsed() > Duration::from_secs(1) {
            Err(Fail::Err("no picture in time".into()))
        } else {
            Ok(())
        }
    };
    let mut on_play = |_: &Negotiated, _: &str, _: u16| {
        plays += 1;
        Ok(())
    };
    assert_eq!(src.serve(&l, &mut poll, &mut on_play), Err("no picture in time".into()));
    assert_eq!(plays, 0);
    sink.join().unwrap();
}

#[test]
fn the_poll_ends_a_wait_for_the_sink() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let log = |_: &str| {};
    let mut src = Source::new(vec![], &log);
    let mut n = 0;
    let mut poll = |playing: bool| {
        assert!(!playing);
        n += 1;
        if n > 3 {
            Err(Fail::Err("the TV joined but never opened RTSP to us".into()))
        } else {
            Ok(())
        }
    };
    let res = src.serve(&l, &mut poll, &mut |_, _, _| Ok(()));
    assert_eq!(res, Err(Fail::Err("the TV joined but never opened RTSP to us".into())));
}

#[test]
fn only_the_tv_gets_in_where_others_reach_the_port() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let at = l.local_addr().unwrap();
    let said = RefCell::new(vec![]);
    let log = |m: &str| said.borrow_mut().push(m.to_string());
    let mut src = Source::new(vec!["1080p30".into()], &log);
    let came = Cell::new(false);
    let mut others = [TcpStream::connect(at).unwrap(), TcpStream::connect(at).unwrap()];
    let mut polls = 0;
    let mut poll = |playing: bool| {
        polls += 1;
        assert!(!playing);
        if polls > 4 {
            return Err(Fail::Stop);
        }
        Ok(())
    };
    assert_eq!(src.accept(&l, Some("127.0.0.2"), &came, &mut poll).err(), Some(Fail::Stop));
    assert_eq!(*said.borrow(), ["wfd: 127.0.0.1 is not the TV, refused"], "said once");
    for other in &mut others {
        assert_eq!(std::io::Read::read(other, &mut [0; 9]).unwrap(), 0, "closed without a word");
    }
    assert!(!came.get());
    let mut tv = TcpStream::connect(at).unwrap();
    std::io::Write::write_all(&mut tv, b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n").unwrap();
    let (c, ip) = src.accept(&l, Some("127.0.0.1"), &came, &mut |_| Ok(())).unwrap();
    assert_eq!((c.w.peer_addr().unwrap(), ip.as_str()), (tv.local_addr().unwrap(), "127.0.0.1"));
    assert!(came.get());
}

#[test]
fn session_ids_and_ports_are_in_range() {
    let log = |_: &str| {};
    let src = Source::new(vec![], &log);
    assert_eq!(src.session.len(), 8);
    assert!((20000..30000).contains(&src.server_port));
}

#[test]
fn a_pause_stops_the_stream_and_the_next_play_starts_it_again() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (_, mut r, mut w) = handshake(port);
        w.write_all(b"PAUSE rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 4\r\n\r\n").unwrap();
        let pause = Msg::read(&mut r).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        w.write_all(b"PLAY rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 5\r\n\r\n").unwrap();
        let play = Msg::read(&mut r).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        (pause.start, play.start)
    });
    let log = |_: &str| {};
    let mut src = Source::new(vec![], &log);
    let seen = RefCell::new(Vec::new()); // "is it playing", each time that changes
    let t0 = Instant::now();
    let mut poll = |playing: bool| {
        if seen.borrow().last() != Some(&playing) {
            seen.borrow_mut().push(playing);
        }
        if t0.elapsed() > Duration::from_secs(10) {
            Err(Fail::Err("timeout".into()))
        } else {
            Ok(())
        }
    };
    let mut plays = 0;
    let mut on_play = |_: &Negotiated, _: &str, _: u16| {
        plays += 1;
        Ok(())
    };
    assert_eq!(src.serve(&l, &mut poll, &mut on_play), Ok(()));
    let (pause, play) = sink.join().unwrap();
    assert!(pause.starts_with("RTSP/1.0 200") && play.starts_with("RTSP/1.0 200"));
    assert_eq!(plays, 2);
    assert_eq!(seen.into_inner(), vec![false, true, false, true]);
}

#[test]
fn a_setup_for_port_0_keeps_the_port_from_the_capabilities() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (_, mut r, mut w) = handshake(port);
        let setup = b"SETUP rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 4\r\n\
                      Transport: RTP/AVP/UDP;unicast;client_port=0\r\n\r\n";
        w.write_all(setup).unwrap();
        Msg::read(&mut r).unwrap()
    });
    let logs = RefCell::new(vec![]);
    let log = |m: &str| logs.borrow_mut().push(m.to_string());
    let mut src = Source::new(vec![], &log);
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(10) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    assert_eq!(src.serve(&l, &mut poll, &mut |_, _, _| Ok(())), Ok(()));
    let answer = sink.join().unwrap();
    assert!(answer.headers["transport"].contains("client_port=19000;"), "{answer:?}");
    assert_eq!(src.negotiated.as_ref().unwrap().rtp_port, 19000);
    assert!(logs.borrow().iter().any(|l| l.contains("RTP port 0")));
}

#[test]
fn lines_may_end_in_a_bare_lf() {
    let text = "\r\nRTSP/1.0 200 OK\nCSeq: 1\nContent-Length: 4\n\nbodyOPTIONS * RTSP/1.0\nCSeq: 2\n\n";
    let mut r = BufReader::new(text.as_bytes());
    let answer = Msg::read(&mut r).unwrap();
    assert_eq!((answer.start.as_str(), answer.cseq(), answer.body.as_str()), ("RTSP/1.0 200 OK", 1, "body"));
    let next = Msg::read(&mut r).unwrap();
    assert_eq!((next.method(), next.cseq()), ("OPTIONS", 2));
    assert!(Msg::read(&mut r).is_err());
}

/// Runs a session with `sink` on the other side, for at most 10 s: how it ended, the log, how often it played.
fn serve_to(sink: impl FnOnce(u16) + Send + 'static) -> (Result<(), Fail>, Vec<String>, u32) {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || sink(port));
    let logs = RefCell::new(vec![]);
    let log = |m: &str| logs.borrow_mut().push(m.to_string());
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(10) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    let mut plays = 0;
    let res = Source::new(vec!["1080p30".into()], &log).serve(&l, &mut poll, &mut |_, _, _| {
        plays += 1;
        Ok(())
    });
    drop(l);
    let _ = sink.join(); // it may have failed: then so did the session
    (res, logs.into_inner(), plays)
}

#[test]
fn other_connections_do_not_keep_the_tv_out() {
    let (res, logs, plays) = serve_to(|port| {
        let connect = || TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _silent = connect();
        let mut web = connect();
        web.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        drop(connect());
        fake_sink(port);
    });
    assert_eq!((res, plays), (Ok(()), 1), "{logs:?}");
}

#[test]
fn only_so_many_silent_connections_are_kept() {
    let (res, logs, plays) = serve_to(|port| {
        let all: Vec<_> = (0..=CALLERS).map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap()).collect();
        all[0].set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut first = BufReader::new(&all[0]);
        assert_eq!(Msg::read(&mut first).unwrap().method(), "OPTIONS");
        assert_eq!(Msg::read(&mut first).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof); // we hung up
        fake_sink(port);
    });
    assert_eq!((res, plays), (Ok(()), 1), "{logs:?}");
}

#[test]
fn unread_messages_wait_at_the_sink() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let mut sink = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let _c = Source::new(vec![], &|_| ()).open(l.accept().unwrap().0).unwrap(); // and nobody takes its messages
    let mut m = b"RTSP/1.0 200 OK\r\nContent-Length: 65536\r\n\r\n".to_vec();
    m.extend([b'x'; 65536]);
    sink.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut sent = 0;
    while sent < 64 << 20 && sink.write_all(&m).is_ok() {
        sent += m.len();
    }
    assert!(sent < 16 << 20, "{sent} bytes taken"); // some MB are in the system's own buffers
}

const IDR: &str = "SET_PARAMETER rtsp://x/wfd1.0 RTSP/1.0\r\nCSeq: 9\r\n\r\n";

#[test]
fn a_sink_that_stops_reading_does_not_hold_us_up() {
    let (res, logs, plays) = serve_to(|port| {
        let (_, _r, mut w) = handshake(port);
        w.set_write_timeout(Some(Duration::from_secs(12))).unwrap();
        while w.write_all(IDR.repeat(1000).as_bytes()).is_ok() {}
    });
    assert_eq!((res, plays), (Err("the TV stopped reading what we send".into()), 1), "{logs:?}");
}

#[test]
fn a_sink_that_stops_reading_before_the_picture_is_an_error_too() {
    let (res, logs, plays) = serve_to(|port| {
        let mut w = TcpStream::connect(("127.0.0.1", port)).unwrap();
        w.set_write_timeout(Some(Duration::from_secs(12))).unwrap();
        while w.write_all(IDR.repeat(1000).as_bytes()).is_ok() {} // and reads neither M1 nor our answers
    });
    assert_eq!((res, plays), (Err("the TV stopped reading what we send".into()), 0), "{logs:?}");
}

#[test]
fn a_sink_that_only_asks_does_not_hold_up_a_stop() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let sink = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let mut src = Source::new(vec![], &|_| ());
    let mut c = src.open(l.accept().unwrap().0).unwrap();
    // it has asked many times and reads no answer: with small buffers most of ours wait until the write timeout
    let (tx, rx) = sync_channel(10_000);
    (0..10_000).for_each(|_| tx.send(Msg::read(&mut IDR.as_bytes())).unwrap());
    c.rx = rx;
    for (s, buf) in [(&c.w, libc::SO_SNDBUF), (&sink, libc::SO_RCVBUF)] {
        let small: libc::c_int = 4096;
        let len = std::mem::size_of_val(&small) as libc::socklen_t;
        let p = &small as *const _ as *const libc::c_void;
        assert_eq!(unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, buf, p, len) }, 0);
    }
    c.w.set_write_timeout(Some(Duration::from_millis(10))).unwrap();
    let t0 = Instant::now();
    src.goodbye(&mut c);
    assert!(t0.elapsed() < 2 * BYE, "{:?}", t0.elapsed());
}

#[test]
fn a_message_that_is_too_large_ends_the_session() {
    let (res, logs, plays) = serve_to(|port| {
        let (_, _r, mut w) = handshake(port);
        while w.write_all(&[b'a'; 65536]).is_ok() {}
    });
    assert_eq!((res, plays), (Err("the TV sent a message that is too large".into()), 1), "{logs:?}");
}

#[test]
fn what_the_sink_says_is_logged_without_control_characters() {
    let (_, logs, _) = serve_to(|port| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let no = format!("RTSP/1.0 400 \x1b[2J\u{9b}2JNo{}\r\nCSeq: 1\r\n\r\n", "o".repeat(5000));
        s.write_all(no.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(500));
    });
    let said = logs.iter().find(|l| l.contains("negotiation failed")).unwrap();
    assert!(said.contains("OPTIONS -> RTSP/1.0 400 [2J2JNoooo") && said.len() < 200, "{said}");
    assert!(!said.contains(char::is_control), "{said:?}");
}

#[test]
fn date_header() {
    assert_eq!(http_date(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
}

#[test]
fn replies_carry_what_the_windows_sender_puts_in_them() {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (seen, mut r, mut w) = handshake(port);
        let mut ask = |t: &str| {
            w.write_all(t.as_bytes()).unwrap();
            Msg::read(&mut r).unwrap()
        };
        let wrong = ask("TEARDOWN rtsp://x RTSP/1.0\r\nCSeq: 4\r\nSession: 1\r\n\r\n");
        let unknown = ask("OPTIONS * RTSP/1.0\r\nCSeq: 5\r\nRequire: org.wfa.wfd1.0, com.example.x\r\n\r\n");
        let keep = ask("GET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 6\r\n\r\n");
        (seen, wrong, unknown, keep)
    });
    let log = |_: &str| {};
    let mut src = Source::new(vec!["1080p30".into()], &log);
    let mut ssrc = 0;
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(10) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    let mut on_play = |n: &Negotiated, _: &str, _: u16| {
        ssrc = n.ssrc;
        Ok(())
    };
    assert_eq!(src.serve(&l, &mut poll, &mut on_play), Ok(()));
    let (seen, wrong, unknown, keep) = sink.join().unwrap();
    let setup = &seen.setup_resp.headers;
    assert!(!setup["session"].contains(';'), "{}", setup["session"]);
    assert_eq!(setup["blocksize"], "1316");
    assert!(setup["transport"].starts_with("RTP/AVP/UDP;unicast;client_port=19000;server_port="));
    assert!(ssrc != 0 && setup["transport"].ends_with(&format!(";ssrc={ssrc:08x}")), "{}", setup["transport"]);
    assert!(setup["date"].ends_with(" GMT"));
    assert!(wrong.start.starts_with("RTSP/1.0 454"), "{}", wrong.start);
    assert!(unknown.start.starts_with("RTSP/1.0 551"), "{}", unknown.start);
    assert_eq!(unknown.headers["unsupported"], "com.example.x");
    assert_eq!(keep.headers["session"], setup["session"]);
}

#[test]
fn the_sinks_rtp_profile_is_echoed() {
    assert_eq!(rtp_profile("RTP/AVPF/UDP;unicast 19000 0 mode=play"), "RTP/AVPF/UDP");
    assert_eq!(rtp_profile("RTP/AVP/UDP;unicast;client_port=19000"), "RTP/AVP/UDP");
    assert_eq!(rtp_profile(""), "RTP/AVP/UDP");
}

#[test]
fn the_first_keepalive_and_the_ones_after_it() {
    assert_eq!((FIRST_KEEPALIVE.as_secs(), KEEPALIVE.as_secs()), (55, 50));
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (_, mut r, mut w) = handshake(port);
        let t0 = Instant::now();
        let mut at = vec![];
        while at.len() < 3 {
            let m = Msg::read(&mut r).unwrap();
            assert!(m.method() == "GET_PARAMETER" && m.body.is_empty(), "{}", m.start);
            at.push(t0.elapsed());
            w.write_all(format!("RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\n", m.cseq()).as_bytes()).unwrap();
        }
        at
    });
    let log = |_: &str| {};
    let mut src = Source::new(vec!["1080p30".into()], &log);
    src.keepalive = (Duration::from_millis(900), Duration::from_millis(300));
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(10) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    assert_eq!(src.serve(&l, &mut poll, &mut |_, _, _| Ok(())), Ok(()));
    let at = sink.join().unwrap();
    assert!(at[0] >= Duration::from_millis(700) && at[1] - at[0] < Duration::from_millis(800), "{at:?}");
}

#[test]
fn the_extra_capabilities_are_asked_only_for_the_log() {
    for on in [false, true] {
        let l = listen(0, None, "127.0.0.1").unwrap();
        let port = l.local_addr().unwrap().port();
        let sink = std::thread::spawn(move || {
            let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut w = s;
            let m1 = Msg::read(&mut r).unwrap();
            write!(w, "RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n", m1.cseq()).unwrap();
            loop {
                let m = Msg::read(&mut r).unwrap();
                if m.method() == "GET_PARAMETER" {
                    let body = format!("{CAPS}wfd_idr_request_capability: 1\r\n");
                    let head = format!("RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Length: {}", m.cseq(), body.len());
                    write!(w, "{head}\r\n\r\n{body}").unwrap();
                    return m.body; // then the sink goes away
                }
            }
        });
        let logs = RefCell::new(vec![]);
        let log = |m: &str| logs.borrow_mut().push(m.to_string());
        let mut src = Source::new(vec!["1080p30".into()], &log);
        src.log_requests = on;
        let t0 = Instant::now();
        let mut poll =
            |_: bool| if t0.elapsed() > Duration::from_secs(5) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
        let _ = src.serve(&l, &mut poll, &mut |_: &Negotiated, _: &str, _: u16| Ok(()));
        let asked = sink.join().unwrap();
        assert_eq!(asked.contains("wfd_idr_request_capability"), on, "{asked}");
        assert_eq!(asked.contains("wfd_uibc_capability"), on, "{asked}");
        let said = logs.borrow().join("\n");
        assert_eq!(said.contains("wfd: the TV says wfd_idr_request_capability: '1'"), on, "{said}");
        assert_eq!(said.contains("wfd: the TV says wfd_uibc_capability: nothing (not answered)"), on, "{said}");
    }
}

/// A sink that declares `caps` and refuses the first `refuse` M4s; returns the M4s it got and what was settled on.
fn settle(caps: &'static str, refuse: usize, aac: bool) -> (Vec<String>, Option<Negotiated>) {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut w = s;
        let m1 = Msg::read(&mut r).unwrap();
        write!(w, "RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n", m1.cseq()).unwrap();
        let mut offered = Vec::new();
        while let Ok(m) = Msg::read(&mut r) {
            let (mut status, mut body) = ("200 OK", "");
            match m.method() {
                "GET_PARAMETER" => body = caps,
                "SET_PARAMETER" if m.body.contains("wfd_trigger_method") => break,
                "SET_PARAMETER" => {
                    offered.push(m.body.clone());
                    if offered.len() <= refuse {
                        status = "303 See Other";
                    }
                }
                _ => continue,
            }
            let head = format!("RTSP/1.0 {status}\r\nCSeq: {}\r\nContent-Length: {}", m.cseq(), body.len());
            write!(w, "{head}\r\n\r\n{body}").unwrap();
        }
        offered
    });
    let log = |_: &str| {};
    let mut src = Source::new(vec!["1080p30".into()], &log);
    src.aac = aac;
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(5) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    let _ = src.serve(&l, &mut poll, &mut |_: &Negotiated, _: &str, _: u16| Ok(()));
    (sink.join().unwrap(), src.negotiated)
}

#[test]
fn a_sink_that_declares_next_to_nothing_gets_what_every_sink_must_take() {
    let (offered, n) = settle("wfd_client_rtp_ports: RTP/AVP/UDP;unicast 19000 0 mode=play\r\n", 0, true);
    let n = n.unwrap();
    assert_eq!((n.width, n.height, n.fps, n.profile.as_str(), n.audio.as_str()), (640, 480, 60, "baseline", "LPCM"));
    assert!(offered[0].contains("wfd_video_formats: 00 00 01 01 00000001 "), "{}", offered[0]);
    assert!(offered[0].contains("wfd_audio_codecs: LPCM 00000002 00"), "{}", offered[0]);
}

#[test]
fn a_refused_choice_is_followed_by_the_safe_one_once() {
    let caps = "wfd_video_formats: 00 00 02 10 0001ffff 00000000 00000000 00 0000 0000 00 none none\r\n\
                wfd_audio_codecs: LPCM 00000002 00, AAC 00000001 00\r\n";
    let (offered, n) = settle(caps, 1, true);
    let n = n.unwrap();
    assert_eq!((offered.len(), n.width, n.profile.as_str(), n.audio.as_str()), (2, 640, "baseline", "LPCM"));
    assert!(offered[0].contains("AAC 00000001 00"), "{}", offered[0]);
    let (offered, _) = settle(caps, 9, true);
    assert_eq!(offered.len(), 2, "no third try");
}

#[test]
fn a_high_profile_60_fps_sink_and_one_with_lpcm_only() {
    let caps = "wfd_video_formats: 00 00 02 10 00000100 00000000 00000000 00 0000 0000 00 none none\r\n\
                wfd_audio_codecs: LPCM 00000002 00\r\n";
    let n = settle(caps, 0, true).1.unwrap();
    assert_eq!(
        (n.width, n.fps, n.profile.as_str(), n.level.as_str(), n.audio.as_str()),
        (1920, 60, "high", "4.2", "LPCM")
    );
}

/// Handshake to PLAY, then answer each later request with what `answer` makes of its body: Some((status, body)),
/// None for silence; hang up after `most` requests or 4 s of nothing. Returns the handshake and those requests.
fn probed_sink(port: u16, most: usize, answer: fn(&str) -> Option<(&'static str, &'static str)>) -> (Seen, Vec<Msg>) {
    let (seen, mut r, mut w) = handshake(port);
    w.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let mut got: Vec<Msg> = vec![];
    while got.len() < most {
        let Ok(m) = Msg::read(&mut r) else { break };
        if let Some((status, body)) = answer(m.body.trim()) {
            let head = format!("RTSP/1.0 {status}\r\nCSeq: {}\r\nContent-Length: {}\r\n\r\n", m.cseq(), body.len());
            w.write_all(format!("{head}{body}").as_bytes()).unwrap();
        }
        got.push(m);
    }
    (seen, got)
}

fn probe_run(
    probe: bool,
    most: usize,
    answer: fn(&str) -> Option<(&'static str, &'static str)>,
) -> (Seen, Vec<Msg>, Vec<String>) {
    let l = listen(0, None, "127.0.0.1").unwrap();
    let port = l.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || probed_sink(port, most, answer));
    let logs = RefCell::new(vec![]);
    let log = |m: &str| logs.borrow_mut().push(m.to_string());
    let mut src = Source::new(vec!["1080p30".into()], &log);
    src.probe = probe;
    src.reply_wait = Duration::from_secs(1);
    let t0 = Instant::now();
    let mut poll =
        |_: bool| if t0.elapsed() > Duration::from_secs(20) { Err(Fail::Err("timeout".into())) } else { Ok(()) };
    assert_eq!(src.serve(&l, &mut poll, &mut |_, _, _| Ok(())), Ok(()));
    let (seen, got) = sink.join().unwrap();
    (seen, got, logs.into_inner())
}

const BASIC: &str = "wfd_video_formats\r\nwfd_audio_codecs\r\nwfd_client_rtp_ports\r\n";

#[test]
fn the_probe_is_off_unless_switched_on() {
    let env = |v: &str| crate::Env::from([("ROKAST_WFD_PROBE".to_string(), v.to_string())]);
    assert!(probe_enabled(&env("1")) && probe_enabled(&env(" On ")));
    assert!(!probe_enabled(&env("0")) && !probe_enabled(&env("")) && !probe_enabled(&crate::Env::new()));
    assert!(!Source::new(vec![], &|_| {}).probe);

    let (seen, got, logs) = probe_run(false, 1, |_| None);
    assert_eq!(seen.get, [BASIC]); // M3 as before
    assert!(got.is_empty(), "{:?}", got.iter().map(|m| &m.body).collect::<Vec<_>>());
    assert!(!logs.iter().any(|l| l.contains("probe")), "{logs:?}");
}

#[test]
fn the_probe_asks_after_play_and_only_logs_the_answers() {
    let (seen, got, logs) = probe_run(true, PROBE.len(), |name| {
        Some(match name {
            "microsoft_max_bitrate" => ("200 OK", "microsoft_max_bitrate: 25000000\r\n"),
            "microsoft_rtcp_capability" => ("451 Parameter Not Understood", ""),
            // formats other than the negotiated ones, unasked for: not used
            "microsoft_video_formats" => ("200 OK", "wfd_audio_codecs: LPCM 00000002 00\r\n"),
            "microsoft_audio_mute" => ("200 OK", "microsoft_audio_mute supported\x1b\r\n"),
            _ => ("200 OK", ""),
        })
    });
    assert_eq!(seen.get, [BASIC]);
    assert_eq!(seen.set, probe_run(false, 0, |_| None).0.set); // M4 and M5 as with the probe off
    assert!(got.iter().all(|m| m.method() == "GET_PARAMETER"));
    let asked: Vec<&str> = got.iter().map(|m| m.body.trim()).collect();
    assert_eq!(asked, PROBE);
    let has = |want: &str| assert!(logs.iter().any(|l| l == want), "{want}: {logs:#?}");
    has("wfd probe: microsoft_max_bitrate: '25000000'");
    has("wfd probe: microsoft_rtcp_capability: refused: GET_PARAMETER -> RTSP/1.0 451 Parameter Not Understood");
    has("wfd probe: intel_friendly_name: not in its answer (200, empty)");
    has("wfd probe: microsoft_video_formats: not in its answer (200): 'wfd_audio_codecs: LPCM 00000002 00'");
    has("wfd probe: microsoft_audio_mute: not in its answer (200): 'microsoft_audio_mute supported\\x1b'");
    has("wfd probe: done");
    has("wfd: negotiated 1920x1080@30 high L4.0 AAC");
}

#[test]
fn the_probe_gives_up_on_a_silent_sink_and_the_session_goes_on() {
    let (_, got, logs) = probe_run(true, PROBE.len(), |_| None);
    assert_eq!(got.len(), 2);
    assert!(logs.contains(&"wfd probe: intel_friendly_name: GET_PARAMETER: no reply in 1 s".to_string()), "{logs:#?}");
    assert!(logs.contains(&"wfd probe: the TV does not answer; not asking the rest".to_string()), "{logs:#?}");
    assert_eq!(logs.last().unwrap(), "wfd: sink closed the connection"); // only when the sink hung up
}

#[test]
fn the_probe_names_the_question_a_sink_hung_up_on() {
    let (_, got, logs) = probe_run(true, 1, |_| None);
    assert_eq!(got.len(), 1);
    let want =
        "wfd probe: the TV ended the session while asked intel_friendly_name; unset ROKAST_WFD_PROBE if it repeats";
    assert!(logs.iter().any(|l| l == want), "{logs:#?}");
}
