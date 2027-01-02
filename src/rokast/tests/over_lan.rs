//! `rokast start` with LINK=lan and auto as a black box, against a pretend Roku on the loopback network: no TV, no
//! radio, no root. Stand-ins on PATH: an `ip` that calls 127.0.0.x the home network, an ffmpeg that sends nothing, and a
//! `sudo` that writes down each call (nothing privileged works). rokast is 127.0.0.5, the TV 127.0.0.1.
#![cfg(not(target_os = "freebsd"))] // the stand-in for `ip`: nothing asks it there
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const IP: &str = r#"#!/bin/sh
case "$*" in
*"link show up") echo '2: eth0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500' ;;
*"addr show"*) echo '2: eth0    inet 127.0.0.5/24 brd 127.0.0.255 scope global eth0' ;;
*"route get 127.0.0."[12]) echo '127.0.0.x dev eth0 src 127.0.0.5 uid 1000' ;;
*) exit 1 ;;
esac
"#;
/// The privileged helper: finds a Wi-Fi Direct control socket, and nothing after that works.
const SUDO: &str = r#"#!/bin/sh
echo "$*" >> "$HOME/sudo.log"
echo '{"ready":true}'
id=0
while read -r op; do
    id=$((id + 1)) ok=true code=0 out=
    case "$op" in
    *ls_ctrl*) out='eth0\np2p-dev-eth0' ;;
    *p2p-dev-eth0*status*) out=p2p_device_address=02:00:00:00:00:02 ;;
    *) ok=false code=1 ;;
    esac
    printf '%s\n' "{\"id\":$id,\"ok\":$ok,\"code\":$code,\"stdout\":\"$out\",\"stderr\":\"\",\"error\":\"\"}"
done
"#;
/// The same where the Wi-Fi Direct join works at once.
const JOINS: &str = r#"#!/bin/sh
echo '{"ready":true}'
id=0
while read -r op; do
    id=$((id + 1)) out=OK
    case "$op" in
    *ls_ctrl*) out='eth0\np2p-dev-eth0' ;;
    *'"status"'*) out='p2p_device_address=02:00:00:00:00:02\nwpa_state=COMPLETED' ;;
    *p2p_peers*) out=02:00:00:00:00:01 ;;
    *list_networks*) out=0 ;;
    *'"p2p_peer"'*) out='interface_addr=02:00:00:00:00:03\noper_ssid=DIRECT-roku-1' ;;
    esac
    printf '%s\n' "{\"id\":$id,\"ok\":true,\"code\":0,\"stdout\":\"$out\",\"stderr\":\"\",\"error\":\"\"}"
done
"#;
const NO_WIFI: &str = "#!/bin/sh\nexit 1\n";
const OPEN_WIFI: &str =
    "#!/bin/sh\nprintf 'BSS 02:00:00:00:00:77(on eth0) -- associated\\n\\tcapability: ESS (0x0401)\\n'\n";

/// Noted among the commands when rokast's port still lets somebody in while the TV plays.
const STILL_OPEN: u8 = 0xff;
/// Noted there when rokast connects to port 7250 and closes it without a message.
const WORDLESS: u8 = 0xfe;

/// What this TV does when it is told on port 7250.
#[derive(Clone, Copy, PartialEq)]
enum Told {
    NotListening,
    Plays,
    Refuses,
    /// Plays, and then ends the mirroring on port 7250.
    PlaysAndEnds,
    /// Plays until rokast is gone.
    PlaysOn,
    /// Plays for longer than the "keep this screen?" countdown.
    PlaysLong,
    /// Plays, pauses, plays on, and then ends the mirroring.
    PausesOnce,
    /// This TV is 127.0.0.2, and another computer (127.0.0.1) comes in its place; then it refuses.
    AnotherComes,
    /// Takes the stream, and its player stays at 0; asked again it plays.
    BlackOnce,
    /// Its player says "buffer" for good.
    Black,
    /// The same, after a PAUSE and a PLAY in one go, three times.
    PausesThenBlack,
    /// The same, after it refused once.
    RefusesThenBlack,
}

struct Tv {
    over: Arc<AtomicBool>,
    heard: Arc<Mutex<Vec<u8>>>, // the commands that came on port 7250
    asked: Arc<AtomicUsize>,    // how often its player was asked what it does
    threads: Vec<std::thread::JoinHandle<()>>,
    _alone: (MutexGuard<'static, ()>, TcpListener), // the ports are fixed: one TV at a time
}

/// Waits until no other run of these tests on this computer has a TV up. That run holds the listener that this one gets
/// afterwards: rokast's own address at port 7250, where nobody ever calls. The kernel frees it with the process.
fn alone_on_this_computer() -> TcpListener {
    let until = Instant::now() + Duration::from_secs(300);
    loop {
        match TcpListener::bind(("127.0.0.5", 7250)) {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20))
            }
            l => return l.expect("another run of these tests holds 127.0.0.5:7250"),
        }
    }
}

/// Accepts on `at` until the test is over.
fn serve(
    at: (&str, u16),
    over: &Arc<AtomicBool>,
    f: impl Fn(TcpStream) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let l = TcpListener::bind(at).unwrap();
    l.set_nonblocking(true).unwrap();
    let over = over.clone();
    std::thread::spawn(move || {
        while !over.load(Ordering::SeqCst) {
            match l.accept() {
                Ok((c, _)) => {
                    c.set_nonblocking(false).unwrap();
                    f(c);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    })
}

fn tv(told: Told, wifi_mac: &str) -> Tv {
    static ALONE: Mutex<()> = Mutex::new(());
    let alone = (ALONE.lock().unwrap_or_else(|e| e.into_inner()), alone_on_this_computer());
    let (over, heard) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(vec![])));
    let info = format!(
        "<device-info><user-device-name>Den</user-device-name><model-name>X</model-name>{wifi_mac}</device-info>"
    );
    let ip = if told == Told::AnotherComes { "127.0.0.2" } else { "127.0.0.1" };
    let (h, asked) = (heard.clone(), Arc::new(AtomicUsize::new(0)));
    let count = asked.clone();
    let mut threads = vec![serve((ip, 8060), &over, move |mut c| {
        let mut q = [0; 2048];
        let n = c.read(&mut q).unwrap_or(0);
        let player = q[..n].starts_with(b"GET /query/media-player ");
        count.fetch_add(player.into(), Ordering::SeqCst);
        let info = match told {
            _ if !player => &info,
            Told::Black | Told::PausesThenBlack | Told::RefusesThenBlack => {
                "<player error=\"false\" state=\"buffer\"></player>"
            }
            Told::BlackOnce if sessions(&h) == 1 => {
                "<player error=\"false\" state=\"play\"><position>0 ms</position></player>"
            }
            _ => "<player error=\"false\" state=\"play\"><position>5000 ms</position></player>",
        };
        let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{info}", info.len());
    })];
    if told != Told::NotListening {
        let h = heard.clone();
        threads.push(serve((ip, 7250), &over, move |c| mice(c, told, &h)));
    }
    Tv { over, heard, asked, threads, _alone: alone }
}

/// How often the TV was asked to show this computer.
fn sessions(heard: &Mutex<Vec<u8>>) -> usize {
    heard.lock().unwrap().iter().filter(|c| **c == 1).count()
}

/// Port 7250 of the TV: reads messages until rokast closes, and connects back when it is told to.
fn mice(mut c: TcpStream, told: Told, heard: &Arc<Mutex<Vec<u8>>>) {
    let (mut size, mut wordless) = ([0; 2], true);
    while c.read_exact(&mut size).is_ok() {
        wordless = false;
        let mut m = vec![0; u16::from_be_bytes(size) as usize - 2];
        c.read_exact(&mut m).unwrap();
        heard.lock().unwrap().push(m[1]);
        if m[1] != 1 {
            continue;
        }
        let stop = [0, 4, 1, 2];
        if told == Told::Refuses || told == Told::RefusesThenBlack && sessions(heard) == 1 {
            c.write_all(&stop).unwrap();
            continue;
        }
        let name = 5 + u16::from_be_bytes([m[3], m[4]]) as usize;
        assert_eq!(&m[name..name + 3], [2, 0, 2], "the port field follows the name");
        let port = u16::from_be_bytes([m[name + 3], m[name + 4]]);
        if told == Told::AnotherComes {
            let mut other = TcpStream::connect(("127.0.0.5", port)).unwrap();
            assert_eq!(other.read(&mut [0; 9]).unwrap(), 0, "closed without a word");
            c.write_all(&stop).unwrap();
            continue;
        }
        let (mut tv, heard) = (c.try_clone().unwrap(), heard.clone());
        std::thread::spawn(move || {
            let playing = play(port);
            if TcpStream::connect(("127.0.0.5", port)).is_ok() {
                heard.lock().unwrap().push(STILL_OPEN);
            }
            if told == Told::PausesThenBlack {
                for cseq in [4, 6, 8] {
                    let ask = |n, what| format!("{what} rtsp://x/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: {n}\r\n\r\n");
                    (&playing).write_all((ask(cseq, "PAUSE") + &ask(cseq + 1, "PLAY")).as_bytes()).unwrap();
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
            if matches!(told, Told::Black | Told::PausesThenBlack | Told::RefusesThenBlack)
                || told == Told::BlackOnce && sessions(&heard) == 1
            {
                // until rokast gives up on it, or for as long as it takes to see that it does not
                playing.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
                while matches!((&playing).read(&mut [0; 2048]), Ok(1..)) {}
                return;
            }
            std::thread::sleep(Duration::from_millis(if told == Told::PlaysLong { 19_000 } else { 500 }));
            if told == Told::PlaysOn {
                std::thread::sleep(Duration::from_secs(30));
            }
            if told == Told::PausesOnce {
                for (cseq, what) in [(4, "PAUSE"), (5, "PLAY")] {
                    let url = "rtsp://x/wfd1.0/streamid=0";
                    write!(&playing, "{what} {url} RTSP/1.0\r\nCSeq: {cseq}\r\n\r\n").unwrap();
                    std::thread::sleep(Duration::from_millis(1000));
                }
            }
            if matches!(told, Told::PlaysAndEnds | Told::PausesOnce) {
                tv.write_all(&stop).unwrap();
                std::thread::sleep(Duration::from_secs(3)); // the picture's own connection stays open
            }
        });
    }
    if wordless {
        heard.lock().unwrap().push(WORDLESS);
    }
}

/// The Miracast sink: M1 to M7. Its connection comes from 127.0.0.1.
fn play(port: u16) -> TcpStream {
    let s = TcpStream::connect(("127.0.0.5", port)).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut w = s.try_clone().unwrap();
    let mut read = || {
        let (mut head, mut len) = (String::new(), 0);
        loop {
            let mut line = String::new();
            assert!(r.read_line(&mut line).unwrap() > 0, "closed after {head}");
            if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                len = n.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
            head += &line;
        }
        let mut body = vec![0; len];
        r.read_exact(&mut body).unwrap();
        (head, String::from_utf8(body).unwrap())
    };
    let cseq = |head: &str| head.lines().find_map(|l| l.strip_prefix("CSeq: ")).unwrap().to_string();
    let mut send = |t: String| w.write_all(t.as_bytes()).unwrap();
    let (m1, _) = read();
    send(format!("RTSP/1.0 200 OK\r\nCSeq: {}\r\nPublic: org.wfa.wfd1.0, SETUP, PLAY\r\n\r\n", cseq(&m1)));
    send("OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n".into());
    let caps = "wfd_video_formats: 00 00 03 10 0001ffff 1fffffff 00000fff 00 0000 0000 11 none none\r\n\
                wfd_audio_codecs: AAC 0000000f 00\r\nwfd_client_rtp_ports: RTP/AVP/UDP;unicast 19000 0 mode=play\r\n";
    loop {
        let (head, body) = read();
        let answer = if head.starts_with("GET_PARAMETER") { caps } else { "" };
        if !head.starts_with("RTSP/") {
            let n = answer.len();
            send(format!("RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Length: {n}\r\n\r\n{answer}", cseq(&head)));
        }
        if body.contains("wfd_trigger_method") {
            break;
        }
    }
    let url = "rtsp://x/wfd1.0/streamid=0 RTSP/1.0";
    send(format!("SETUP {url}\r\nCSeq: 2\r\nTransport: RTP/AVP/UDP;unicast;client_port=19000\r\n\r\n"));
    let (setup, _) = read();
    let session = setup.lines().find_map(|l| l.strip_prefix("Session: ")).unwrap();
    send(format!("PLAY {url}\r\nCSeq: 3\r\nSession: {}\r\n\r\n", session.split(';').next().unwrap()));
    assert!(read().0.starts_with("RTSP/1.0 200"));
    s
}

/// What rokast said, whether it ended well, its calls of sudo, and what the TV heard on port 7250.
struct Ran {
    said: String,
    ok: bool,
    sudo: String,
    heard: Vec<u8>,
    streams: String, // the arguments of each ffmpeg that sent to the TV, a line each
    asked: bool,     // was ffmpeg asked whether it can leave out the first sound?
}

/// Starts rokast, in a home of its own with the stand-ins.
fn begin(args: &[&str], link: &str, iw: &str) -> (Child, tempfile::TempDir) {
    begin_with("AUDIO=off", "an option of the future", args, link, iw)
}

/// With the lines `sound` in rokast.conf, and an ffmpeg that ends with an error when `refused` is among its arguments.
fn begin_with(sound: &str, refused: &str, args: &[&str], link: &str, iw: &str) -> (Child, tempfile::TempDir) {
    let t = tempfile::tempdir().unwrap();
    let sends = "*rtp:*) echo 'a complaint from ffmpeg' >&2; echo $$ > \"$HOME/ffmpeg.pid\"; echo \"$*\" >> \"$HOME/streams\"; exec sleep 60 ;;";
    let asks = "*f=null:bsfs/a*) : > \"$HOME/asked\" ;;";
    let ffmpeg =
        &format!("#!/bin/sh\ncase \"$*\" in {asks} esac\ncase \"$*\" in *'{refused}'*) exit 1 ;; {sends} esac\n");
    let pactl = "#!/bin/sh\necho speaker\n";
    let xrandr = "#!/bin/sh\necho ' 0: +*eDP-1 1920/344x1080/194+0+0  eDP-1'\n";
    for (name, text) in [
        ("ip", IP),
        ("sudo", SUDO),
        ("iw", iw),
        ("nmcli", NO_WIFI),
        ("ffmpeg", ffmpeg),
        ("xrandr", xrandr),
        ("pactl", pactl),
    ] {
        let path = t.path().join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let link = if link == NOT_SET { String::new() } else { format!("LINK={link}\n") };
    let conf = format!("{link}CAPTURE=x11\nDISPLAY=:0\nENCODER=libx264\n{sound}\nNAME=laptop\n");
    std::fs::write(t.path().join("rokast.conf"), conf).unwrap();
    let rokast = command(args, t.path()).spawn().unwrap();
    (rokast, t)
}

/// rokast in the home `begin_with` prepared.
fn command(args: &[&str], home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rokast"));
    c.args(args)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", home)
        .env("ROKAST_ROOT", Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("ROKAST_CONFIG", home.join("rokast.conf"))
        .envs(std::env::vars().filter(|(k, _)| k == "ROKAST_HELPER" || k == "ROKAST_SUPPLICANT"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

/// Runs rokast to its end.
fn rokast(args: &[&str], tv: Tv, link: &str, iw: &str) -> Ran {
    to_its_end(begin(args, link, iw), tv)
}

fn rokast_with(sound: &str, refused: &str, args: &[&str], tv: Tv, link: &str, iw: &str) -> Ran {
    to_its_end(begin_with(sound, refused, args, link, iw), tv)
}

fn to_its_end((mut rokast, t): (Child, tempfile::TempDir), tv: Tv) -> Ran {
    let mut said = String::new();
    rokast.stdout.take().unwrap().read_to_string(&mut said).unwrap();
    rokast.stderr.take().unwrap().read_to_string(&mut said).unwrap();
    let ok = rokast.wait().unwrap().success();
    tv.over.store(true, Ordering::SeqCst);
    for th in tv.threads {
        th.join().unwrap();
    }
    let heard = tv.heard.lock().unwrap().clone();
    let file = |name: &str| std::fs::read_to_string(t.path().join(name)).unwrap_or_default();
    Ran { said, ok, sudo: file("sudo.log"), heard, streams: file("streams"), asked: t.path().join("asked").exists() }
}

const START: [&str; 2] = ["start", "Den"];
const WIFI_MAC: &str = "<wifi-mac>02:00:00:00:00:01</wifi-mac>";
const NOT_SET: &str = "no LINK line";
const UNENCRYPTED: &str = "picture and sound cross your home network unencrypted";

#[test]
fn over_the_home_network_nothing_privileged_is_run_and_it_says_unencrypted() {
    // auto takes the same way where the TV offers it; a TV on a cable may report no Wi-Fi address
    for (link, mac) in [("lan", WIFI_MAC), ("lan", ""), ("auto", WIFI_MAC)] {
        let r = rokast(&START, tv(Told::Plays, mac), link, NO_WIFI);
        assert!(r.ok, "{link}: {}", r.said);
        assert!(
            r.said.contains(&format!("\nlink: over the home network (eth0 127.0.0.5): {UNENCRYPTED}\n")),
            "{}",
            r.said
        );
        assert!(r.said.contains("\nstatus: streaming 1920x1080@30 no audio\n"), "{}", r.said);
        assert!(r.said.contains(&format!("\nnote: unencrypted: {UNENCRYPTED}\n")), "{}", r.said);
        assert!(!r.said.contains("Wi-Fi Direct"), "{}", r.said);
        assert_eq!(r.sudo, "", "{link}: no privileged step");
        assert_eq!(r.heard, [1, 2], "{link}: told once that we wait, and once that it is over");
    }
}

#[test]
fn a_mirror_leaves_a_log_and_report_prints_it() {
    let tv = tv(Told::Plays, WIFI_MAC);
    let (rokast, home) = begin(&START, "lan", NO_WIFI);
    let start = rokast.wait_with_output().unwrap();
    assert!(start.status.success(), "{}", String::from_utf8_lossy(&start.stderr));
    let report = command(&["report"], home.path()).output().unwrap();
    tv.over.store(true, Ordering::SeqCst);
    for th in tv.threads {
        th.join().unwrap();
    }
    let said = String::from_utf8_lossy(&report.stdout);
    let (_, log) = said.split_once("--- mirror log 1 of 1, newest first (").unwrap_or_else(|| panic!("{said}"));
    for line in ["capture x11", "LINK=lan", "tv: ", "ffmpeg: a complaint from ffmpeg", "status: streaming"] {
        assert!(log.contains(line), "no {line:?} in {log}");
    }
    assert!(!log.contains(home.path().to_str().unwrap()), "{log}");
}

#[test]
fn off_by_default_the_tv_is_never_asked() {
    for link in [NOT_SET, "", "direct"] {
        let r = rokast(&START, tv(Told::Plays, WIFI_MAC), link, NO_WIFI);
        // it gets as far as the join: the TV was found, and there was time to ask it
        assert!(r.said.contains("\ntarget: Den (127.0.0.1, p2p 02:00:00:00:00:01)\n"), "{}", r.said);
        assert!(r.said.contains("\njoining the TV's Wi-Fi Direct group...\n"), "{}", r.said);
        assert_eq!(r.heard, [0u8; 0], "{link}: nothing on port 7250");
        assert!(!r.ok && !r.said.contains("home network"), "{}", r.said);
        assert_ne!(r.sudo, "");
    }
    let r = rokast(&START, tv(Told::Plays, WIFI_MAC), "wifi", NO_WIFI);
    assert!(!r.ok && r.said.contains("LINK must be direct, lan or auto (got 'wifi')"), "{}", r.said);
    assert_eq!(r.heard, [0u8; 0]);
}

#[test]
fn a_tv_that_does_not_offer_it() {
    let r = rokast(&START, tv(Told::NotListening, WIFI_MAC), "lan", NO_WIFI);
    assert!(!r.ok && r.said.contains("\nerror: the TV 127.0.0.1 did not answer on port 7250"), "{}", r.said);
    assert!(!r.said.contains("Wi-Fi Direct") && !r.said.contains(UNENCRYPTED), "{}", r.said);
    assert_eq!(r.sudo, "");
    let r = rokast(&START, tv(Told::NotListening, WIFI_MAC), "auto", NO_WIFI);
    assert!(
        r.said.contains("\nlink: Wi-Fi Direct, because the TV 127.0.0.1 did not answer on port 7250"),
        "{}",
        r.said
    );
    assert!(
        r.said.contains("\njoining the TV's Wi-Fi Direct group...\n") && !r.said.contains(UNENCRYPTED),
        "{}",
        r.said
    );
}

#[test]
fn a_tv_that_refuses_or_ends_it() {
    let r = rokast(&START, tv(Told::Refuses, WIFI_MAC), "lan", NO_WIFI);
    assert!(!r.ok && r.said.contains("\nerror: the TV refused the mirroring\n"), "{}", r.said);
    assert_eq!(r.heard, [1, 2, 1, 2]); // like a join: a second round
    let r = rokast(&START, tv(Told::Refuses, WIFI_MAC), "auto", NO_WIFI);
    assert!(r.said.contains("\nlink: Wi-Fi Direct, because the TV did not come over the home network\n"), "{}", r.said);
    assert_eq!(r.heard, [1, 2]);
    let r = rokast(&START, tv(Told::PlaysAndEnds, WIFI_MAC), "lan", NO_WIFI);
    assert!(r.ok && r.said.contains("\nthe TV ended the mirroring\n"), "{}", r.said);
}

/// With `SKIP_FIRST_SOUND=1` the first sound is left out at the start of a session, and not when it plays on. An ffmpeg
/// that can't do it (before 5.0) streams all the same, and rokast says so. Without the setting ffmpeg is not even asked.
#[test]
fn the_first_sound_is_left_out_once_if_asked_and_if_ffmpeg_can() {
    let (able, old, says) =
        ("an option of the future", "bsfs/a", "\naudio: SKIP_FIRST_SOUND=1 does nothing with this ffmpeg");
    for (setting, refused, expected) in [
        ("SKIP_FIRST_SOUND=1", able, [true, false]),
        ("SKIP_FIRST_SOUND=1", old, [false, false]),
        ("SKIP_FIRST_SOUND=0", able, [false, false]),
        ("", able, [false, false]),
    ] {
        let sound = format!("AUDIO=both\n{setting}");
        let r = rokast_with(&sound, refused, &START, tv(Told::PausesOnce, WIFI_MAC), "lan", NO_WIFI);
        assert!(r.ok && r.said.contains("\nwfd: the TV paused"), "{}", r.said);
        let left_out: Vec<bool> =
            r.streams.lines().map(|l| l.contains(":bsfs/a=noise=drop=not(floor(n/9)):")).collect();
        assert_eq!(left_out, expected, "{setting}\n{}\n{}", r.streams, r.said);
        assert_eq!(r.said.contains(says), refused == old, "{setting}\n{}", r.said);
        assert_eq!(r.asked, setting.ends_with('1'), "{setting}: a question costs time");
    }
}

#[test]
fn a_wrong_skip_first_sound_ends_before_the_tv_is_asked() {
    let wrong = "AUDIO=both\nSKIP_FIRST_SOUND=yes";
    let r = rokast_with(wrong, "-", &START, tv(Told::Plays, WIFI_MAC), "lan", NO_WIFI);
    assert!(!r.ok && r.said.contains("SKIP_FIRST_SOUND must be 0 or 1 (got 'yes')"), "{}", r.said);
    assert_eq!(r.heard, [0u8; 0], "nothing on port 7250");
    let r = rokast_with(wrong, "-", &["doctor"], tv(Told::Plays, WIFI_MAC), "lan", NO_WIFI);
    assert!(r.said.contains("\nFAIL  SKIP_FIRST_SOUND setting  (SKIP_FIRST_SOUND must be 0 or 1 "), "{}", r.said);
}

#[test]
fn ffmpeg_ends_with_a_rokast_that_is_killed() {
    let tv = tv(Told::PlaysOn, WIFI_MAC);
    let (mut rokast, home) = begin(&START, "lan", NO_WIFI);
    let within = |limit, done: &dyn Fn() -> bool| {
        let t0 = Instant::now();
        while !done() && t0.elapsed() < Duration::from_secs(limit) {
            std::thread::sleep(Duration::from_millis(10));
        }
        done()
    };
    let pid = || std::fs::read_to_string(home.path().join("ffmpeg.pid")).ok()?.strip_suffix('\n')?.parse::<i32>().ok();
    let started = within(30, &|| pid().is_some());
    let pid = pid().unwrap_or(0);
    // it is gone, or a zombie that nobody has collected yet (Z), or that is being collected (X)
    let stat = || std::fs::read_to_string(format!("/proc/{pid}/stat"));
    let ended = || !stat().is_ok_and(|s| !s.contains(") Z ") && !s.contains(") X "));
    let ran = started && !ended() && rokast.try_wait().unwrap().is_none();
    rokast.kill().unwrap(); // SIGKILL
    rokast.wait().unwrap();
    let ended = within(2, &ended);
    if !ended {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
    tv.over.store(true, Ordering::SeqCst);
    for th in tv.threads {
        th.join().unwrap();
    }
    assert!(ran, "ffmpeg did not start");
    assert!(ended, "ffmpeg was left running");
}

#[test]
fn nobody_but_the_tv_gets_the_picture() {
    let r = rokast(&START, tv(Told::AnotherComes, WIFI_MAC), "lan", NO_WIFI);
    assert!(!r.ok && r.said.contains("\nwfd: 127.0.0.1 is not the TV, refused\n"), "{}", r.said);
    assert!(!r.said.contains("streaming"), "{}", r.said);
    assert_eq!(r.heard, [1, 2, 1, 2]);
}

/// A black start is noticed only when each answer comes within 0.25 s, which a busy computer can miss: up to three runs
/// until rokast says `noticed`.
fn black(told: Told, link: &str, noticed: &str) -> Ran {
    let run = || rokast(&START, tv(told, WIFI_MAC), link, NO_WIFI);
    let r = (0..2).map(|_| run()).find(|r| r.said.contains(noticed)).unwrap_or_else(run);
    assert!(r.ok && r.said.contains(noticed), "{}", r.said);
    r
}

#[test]
fn a_tv_that_takes_the_stream_and_stays_black_is_asked_once_more() {
    let retrying = |said: &str| said.matches("\nstatus: retrying the TV took the stream but does not play it").count();
    let r = black(Told::BlackOnce, "lan", "does not play it (play, position 0 ms)\n");
    assert_eq!((retrying(&r.said), r.said.matches("\nstatus: streaming").count()), (1, 2), "{}", r.said);
    assert!(!r.said.contains("If its screen is black"), "{}", r.said);
    assert_eq!((r.heard, r.sudo.as_str()), (vec![1, 2, 1, 2], ""));
    // the second try is black as well: it says so, and the session goes on until the TV ends it
    let r = black(Told::Black, "auto", "\nnote: the TV does not play the stream (buffer).");
    assert_eq!((retrying(&r.said), r.said.matches("\nstatus: streaming").count()), (1, 2), "{}", r.said);
    assert_eq!((r.heard, r.sudo.as_str()), (vec![1, 2, 1, 2], ""));
}

#[test]
fn a_black_start_after_a_pause_or_a_failed_join_is_not_asked_again() {
    let r = rokast(&START, tv(Told::PausesThenBlack, WIFI_MAC), "lan", NO_WIFI);
    assert!(r.ok && !r.said.contains("retrying") && !r.said.contains("does not play"), "{}", r.said);
    assert_eq!(r.heard, [1, 2]);
    // two tries are all there are, whatever the first one failed of
    let r = black(Told::RefusesThenBlack, "lan", "\nnote: the TV does not play the stream (buffer).");
    assert!(r.said.contains("\nstatus: retrying the TV refused the mirroring\n"), "{}", r.said);
    assert_eq!((r.said.matches("\nstatus: retrying").count(), r.heard), (1, vec![1, 2, 1, 2]), "{}", r.said);
}

#[test]
fn in_an_open_wifi_only_when_told_to() {
    let r = rokast(&START, tv(Told::Plays, WIFI_MAC), "auto", OPEN_WIFI);
    assert!(r.said.contains("\nlink: Wi-Fi Direct, because eth0 is in an open Wi-Fi"), "{}", r.said);
    assert_eq!(r.heard, [0u8; 0]);
    let r = rokast(&START, tv(Told::Plays, WIFI_MAC), "lan", OPEN_WIFI);
    assert!(r.ok && r.said.contains("in an open Wi-Fi: anybody near can watch and listen\n"), "{}", r.said);
}

#[test]
fn list_and_doctor_need_nothing_of_wifi_direct() {
    for mac in [WIFI_MAC, ""] {
        let r = rokast(&["list"], tv(Told::Plays, mac), "lan", NO_WIFI);
        assert!(r.ok && r.said.starts_with("Den ") && r.said.contains("127.0.0.1"), "{}", r.said);
        assert_eq!(r.sudo, "", "no privileged step for: {}", r.said);
    }
    let r = rokast(&["doctor"], tv(Told::Plays, ""), "lan", NO_WIFI);
    assert!(r.said.contains(UNENCRYPTED) && r.said.contains("TCP port 7236"), "{}", r.said);
    assert!(r.said.contains("Rokus on LAN"), "{}", r.said);
    for word in ["wpa_", "Wi-Fi Direct", "dhcpcd", "helper"] {
        assert!(!r.said.contains(word), "{word}: {}", r.said);
    }
    assert_eq!((r.sudo.as_str(), r.heard.len()), ("", 0)); // and port 7250 is left alone
}

/// An X server with one screen, which grows as asked. Every call goes to xrandr.log.
const EXTEND_XRANDR: &str = r#"#!/bin/sh
d=$(dirname "$0")
echo "$*" >> "$d/xrandr.log"
while [ $# -gt 0 ]; do [ "$1" = --fb ] && echo "$2" > "$d/fb"; shift; done
fb=$(cat "$d/fb" 2>/dev/null || echo 1920x1080)
echo "Screen 0: minimum 8 x 8, current ${fb%x*} x ${fb#*x}, maximum 32767 x 32767"
echo ' 0: +*eDP-1 1920/344x1080/194+0+0  eDP-1'
"#;

/// SCREEN=extend as the app starts it, answering the question with its signal or not at all.
fn extend(keep: bool) -> (String, String) {
    let tv = tv(Told::PlaysLong, WIFI_MAC);
    let t = tempfile::tempdir().unwrap();
    let ffmpeg = "#!/bin/sh\ncase \"$*\" in *rtp:*) exec sleep 60 ;; esac\n";
    for (name, text) in [("ip", IP), ("sudo", SUDO), ("iw", NO_WIFI), ("ffmpeg", ffmpeg), ("xrandr", EXTEND_XRANDR)] {
        let path = t.path().join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let conf = "LINK=lan\nCAPTURE=x11\nDISPLAY=:0\nENCODER=libx264\nAUDIO=off\nNAME=laptop\nSCREEN=extend\n";
    std::fs::write(t.path().join("rokast.conf"), conf).unwrap();
    let mut rokast = Command::new(env!("CARGO_BIN_EXE_rokast"))
        .args(START)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", t.path().display()))
        .env("HOME", t.path())
        .env("XDG_RUNTIME_DIR", t.path())
        .env("ROKAST_ROOT", Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("ROKAST_CONFIG", t.path().join("rokast.conf"))
        .env("ROKAST_CONFIRM", "app")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    for line in BufReader::new(rokast.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        if keep && line == "status: confirm 15" {
            let pid = rokast.id().to_string();
            assert!(Command::new("kill").args(["-USR1", &pid]).status().unwrap().success());
        }
        said = said + &line + "\n";
    }
    rokast.wait().unwrap();
    tv.over.store(true, Ordering::SeqCst);
    for th in tv.threads {
        th.join().unwrap();
    }
    (said, std::fs::read_to_string(t.path().join("xrandr.log")).unwrap_or_default())
}

#[test]
fn a_second_screen_nobody_keeps_is_removed() {
    let (said, xrandr) = extend(false);
    assert!(said.contains("\nstatus: confirm 15\n"), "{said}");
    assert!(said.contains("\nstatus: error the second screen was not kept"), "{said}\n{xrandr}");
    assert!(xrandr.contains("--delmonitor"), "{xrandr}");
    assert!(xrandr.contains("--fb 1920x1080"), "{xrandr}");
}

#[test]
fn a_second_screen_that_is_kept_stays_past_the_countdown() {
    let (said, xrandr) = extend(true);
    assert!(said.contains("\nstatus: kept"), "{said}\n{xrandr}");
    assert!(!said.contains("was not kept"), "{said}");
}

/// Over Wi-Fi Direct the TV's player is not asked, also not when LINK=auto came to it from the home network. rokast
/// listens on the interface it joined with, so the test runs itself once more in a network of its own, where the
/// loopback interface has that name. Where the system allows no such network it says so, and nothing is tested.
#[test]
fn after_link_auto_went_to_wifi_direct_the_player_is_not_asked() {
    const NAME: &str = "after_link_auto_went_to_wifi_direct_the_player_is_not_asked";
    if std::env::var_os("ROKAST_TEST_DIRECT").is_none() {
        let t = tempfile::tempdir().unwrap();
        let (helper, supplicant) = (t.path().join("helper"), t.path().join("rokast/supplicant/wpa_supplicant"));
        std::fs::create_dir_all(supplicant.parent().unwrap()).unwrap();
        for path in [&helper, &supplicant] {
            std::fs::write(path, JOINS).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let alone = |program: &Path| {
            let sh = "ip link set lo name p2p-eth0-mir && ip link set p2p-eth0-mir up && exec \"$0\" \"$@\"";
            let mut c = Command::new("unshare");
            c.args(["-rn", "sh", "-c", sh]).arg(program).args(["--exact", NAME, "--nocapture"]);
            c.env("ROKAST_TEST_DIRECT", "1").env("ROKAST_HELPER", &helper).env("ROKAST_SUPPLICANT", &supplicant);
            c.output()
        };
        if !alone(Path::new("true")).is_ok_and(|o| o.status.success()) {
            println!("NOT TESTED: this system allows no network of its own (unshare -rn)");
            return;
        }
        let out = alone(&std::env::current_exe().unwrap()).unwrap();
        let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let tv = tv(Told::NotListening, WIFI_MAC);
    let (mut rokast, _home) = begin(&START, "auto", NO_WIFI);
    let t0 = Instant::now();
    let listens = || TcpStream::connect(("127.0.0.5", 7236)).is_ok();
    while !listens() && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let playing = listens().then(|| play(7236));
    std::thread::sleep(Duration::from_secs(4)); // over the home network it asks after 1 s
    let asked = tv.asked.load(Ordering::SeqCst);
    rokast.kill().unwrap();
    drop(playing);
    let mut said = String::new();
    rokast.stdout.take().unwrap().read_to_string(&mut said).unwrap();
    rokast.stderr.take().unwrap().read_to_string(&mut said).unwrap();
    rokast.wait().unwrap();
    tv.over.store(true, Ordering::SeqCst);
    assert!(said.contains("\nlink: Wi-Fi Direct, because ") && said.contains("\nstatus: streaming "), "{said}");
    assert_eq!(asked, 0, "{said}");
}
