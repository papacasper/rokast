//! WFD source vs a fake Roku sink: full M1..M7 handshake, no radio, no TV.
use super::*;
use std::cell::RefCell;

const CAPS: &str = "wfd_video_formats: 00 00 03 10 0001ffff 1fffffff 00000fff 00 0000 0000 11 none none\r\n\
                    wfd_audio_codecs: LPCM 00000003 00, AAC 0000000f 00\r\n\
                    wfd_client_rtp_ports: RTP/AVP/UDP;unicast 19000 0 mode=play\r\n";

#[derive(Default)]
struct Seen {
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
            "GET_PARAMETER" => send(&format!(
                "RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{CAPS}",
                m.cseq(),
                CAPS.len()
            )),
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
    assert_eq!(n.profile, "baseline"); // sink offers CBP -> most compatible
    assert_eq!(n.audio, "AAC");
    assert_eq!(n.rtp_port, 19000);
    assert_eq!((ip.as_str(), sp), ("127.0.0.1", src.server_port));
    let m4 = &seen.set[0];
    assert!(m4.contains("wfd_presentation_URL: rtsp://127.0.0.1/wfd1.0/streamid=0 none"), "{m4}");
    assert!(m4.contains("wfd_video_formats: 00 00 01 04 00000080"), "{m4}"); // CBP, L4.0, only bit7 (1080p30)
    assert!(seen.setup_resp.headers["transport"].contains(&format!("server_port={}", src.server_port)));
    assert!(seen.play_resp.start.starts_with("RTSP/1.0 200"));
    let logs = logs.into_inner();
    assert_eq!(logs[0], "wfd: sink 127.0.0.1 connected");
    assert!(logs[1].starts_with("wfd: sink caps {'wfd_video_formats': '00 00 03 10"), "{}", logs[1]);
    assert_eq!(logs[2], "wfd: negotiated 1920x1080@30 baseline L4.0 AAC");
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
