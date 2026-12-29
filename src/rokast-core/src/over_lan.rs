//! Mirroring over the home network, without Wi-Fi Direct (LINK=lan or auto in rokast.conf).
//!
//! "Miracast over Infrastructure" (Microsoft's open specification MS-MICE): the computer says on the TV's TCP port
//! 7250 who it is and on which port it waits; the TV connects back, and from there on the session is the same as after
//! a Wi-Fi Direct join. Nothing here needs root. Wi-Fi Direct encrypts its own link, this way encrypts nothing
//! (MS-MICE has an optional encryption, which rokast does not do).
use crate::lan::sh;
use crate::{rtsp, Env};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

/// Said each time a session goes this way.
pub const UNENCRYPTED: &str = "picture and sound cross your home network unencrypted";

/// Where a TV that knows this way listens.
pub const PORT: u16 = 7250;
const SOURCE_READY: u8 = 1;
const STOP_PROJECTION: u8 = 2;
/// The name's limit in the specification: 520 bytes of UTF-16.
const NAME_UNITS: usize = 260;

/// One field: type (1 byte), length (2 bytes, big-endian), value.
fn field(kind: u8, value: &[u8]) -> Vec<u8> {
    let mut f = vec![kind];
    f.extend((value.len() as u16).to_be_bytes());
    f.extend(value);
    f
}

/// Who we are: the name the TV shows (UTF-16LE) and a random id of this session; in SOURCE_READY also the port the TV
/// connects back to (no part of STOP_PROJECTION in the specification).
fn identity(name: &str, port: Option<u16>, id: &[u8; 16]) -> Vec<u8> {
    let utf16: Vec<u8> = name.encode_utf16().take(NAME_UNITS).flat_map(u16::to_le_bytes).collect();
    let port = port.map_or(vec![], |p| field(2, &p.to_be_bytes()));
    [field(0, &utf16), port, field(3, id)].concat()
}

/// A message: its whole size (2 bytes, big-endian), version 1, the command, the fields.
fn message(command: u8, fields: &[u8]) -> Vec<u8> {
    let mut m = ((4 + fields.len()) as u16).to_be_bytes().to_vec();
    m.extend([1, command]);
    m.extend(fields);
    m
}

/// The id must not be the same for two sessions: no id is an error, not zeros.
fn random_id() -> Result<[u8; 16], String> {
    let mut id = [0; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut id))
        .map_err(|e| format!("no random id for the TV: /dev/urandom: {e}"))?;
    Ok(id)
}

fn dial(tv: &str, port: u16) -> Result<TcpStream, String> {
    let ip: IpAddr = tv.parse().map_err(|_| format!("{tv:?} is no address of a TV"))?;
    TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_secs(3)).map_err(|e| e.to_string())
}

/// Our side of the session, ready before the TV hears of it: the port it connects back to.
pub struct Door {
    /// The interface towards the TV, and this computer's address there.
    pub iface: String,
    pub ours: String,
    pub listener: TcpListener,
    port: u16,
    id: [u8; 16],
}

/// Everything on our side that can fail, before the TV is told: a connection to its port 7250 that closes without a word
/// can upset the TV's next session (seen on a TCL 75R635), so none is made that is not a session's own.
pub fn open_door((iface, ours): (String, String), port: u16) -> Result<Door, String> {
    let id = random_id()?;
    // by our address, not by the interface: with two cards in one network the TV's packets for this address may come in
    // on the other one (both answer for it, Linux's default). Only the TV is let in either way
    let listener = rtsp::listen(port, None, &ours).map_err(|e| format!("wfd: listen on {iface}:{port}: {e}"))?;
    Ok(Door { iface, ours, listener, port, id })
}

/// The announced session. Dropping it tells the TV that the mirroring is over.
pub struct Announced {
    tcp: TcpStream,
    fields: Vec<u8>, // of STOP_PROJECTION
    heard: Vec<u8>,  // of a message that is not complete yet
    deaf: bool,      // closed, or not in this language: nothing more is read
}

/// What the TV said on the connection of the announcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    Nothing,
    /// STOP_PROJECTION: it refuses, or ends the mirroring.
    Stop,
    /// Said once.
    Closed,
}

/// Takes the first whole message off `heard`: its command. Err: this is no message.
fn take_message(heard: &mut Vec<u8>) -> Result<Option<u8>, ()> {
    let Some(size) = heard.get(..2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return Ok(None) };
    if size < 4 {
        return Err(());
    }
    if heard.len() < size {
        return Ok(None);
    }
    let command = heard[3];
    heard.drain(..size);
    Ok(Some(command))
}

impl Announced {
    fn new(tcp: TcpStream, fields: Vec<u8>) -> Self {
        let deaf = tcp.set_nonblocking(true).is_err(); // `look` must never wait
        Announced { tcp, fields, heard: vec![], deaf }
    }

    /// What came since the last look; does not wait.
    pub fn look(&mut self) -> Heard {
        use std::io::ErrorKind::{Interrupted, WouldBlock};
        let mut part = [0; 1024];
        // a TV that sends without end gets its next look at the next tick
        for _ in 0..8 {
            if self.deaf {
                break;
            }
            loop {
                match take_message(&mut self.heard) {
                    Ok(Some(STOP_PROJECTION)) => return Heard::Stop,
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(()) => {
                        self.deaf = true;
                        return Heard::Nothing;
                    }
                }
            }
            match self.tcp.read(&mut part) {
                Ok(n) if n > 0 => self.heard.extend(&part[..n]),
                Err(e) if e.kind() == WouldBlock => break,
                Err(e) if e.kind() == Interrupted => {}
                _ => {
                    self.deaf = true;
                    return Heard::Closed;
                }
            }
        }
        Heard::Nothing
    }
}

impl Door {
    /// Tell the TV that `name` waits for it here. An error: the TV does not offer this way (LINK=auto goes on from there).
    pub fn announce(&self, tv: &str, name: &str) -> Result<Announced, String> {
        self.announce_at(tv, PORT, name)
    }

    fn announce_at(&self, tv: &str, at: u16, name: &str) -> Result<Announced, String> {
        let mut tcp = dial_or_explain(tv, at)?;
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(3)));
        tcp.write_all(&message(SOURCE_READY, &identity(name, Some(self.port), &self.id)))
            .map_err(|e| format!("telling the TV about this computer: {e}"))?;
        Ok(Announced::new(tcp, identity(name, None, &self.id)))
    }
}

fn dial_or_explain(tv: &str, at: u16) -> Result<TcpStream, String> {
    dial(tv, at).map_err(|e| {
        format!(
            "the TV {tv} did not answer on port {at} ({e}): it does not take mirroring over the home network, or is still \
             starting"
        )
    })
}

impl Drop for Announced {
    fn drop(&mut self) {
        let _ = self.tcp.write_all(&message(STOP_PROJECTION, &self.fields));
    }
}

/// `ip route get`: the interface towards the TV, and this computer's address there.
fn parse_route(out: &str) -> Option<(String, String)> {
    let w: Vec<&str> = out.split_whitespace().collect();
    let after = |k: &str| w.iter().position(|x| *x == k).and_then(|i| w.get(i + 1)).map(|x| x.to_string());
    Some((after("dev")?, after("src")?))
}

/// The interface towards the TV, and this computer's address there.
pub fn route(tv: &str, env: &Env) -> Result<(String, String), String> {
    if tv.is_empty() {
        return Err("the TV was not found on the home network".into());
    }
    #[cfg(target_os = "freebsd")] // it has no `ip`
    if let Ok(tv) = tv.parse() {
        return crate::freebsd::route(tv);
    }
    let out = sh(&["ip", "-4", "-o", "route", "get", tv], true, env)?;
    parse_route(&out).ok_or_else(|| format!("no route to the TV {tv}"))
}

/// Whether `iw dev IFACE scan dump` has us in a Wi-Fi without encryption.
fn parse_open(dump: &str) -> bool {
    dump.split("\nBSS ").find(|b| b.lines().next().is_some_and(|l| l.contains("-- associated"))).is_some_and(|ours| {
        let line = ours.lines().map(str::trim).find(|l| l.starts_with("capability:"));
        line.is_some_and(|l| !l.contains("Privacy")) && !ours.lines().any(|l| l.trim().starts_with("RSN:"))
    })
}

/// The same from FreeBSD's `ifconfig IFACE`: "status: associated" and "authmode OPEN privacy OFF".
fn ifconfig_open(out: &str) -> bool {
    out.lines().any(|l| l.trim() == "status: associated") && out.contains(" privacy OFF")
}

/// Whether this interface is in a Wi-Fi without encryption, where anybody near could watch the picture. Asked without
/// sudo; no `iw`, a cable, or an answer we cannot read: no.
pub fn open_wifi(iface: &str, env: &Env) -> bool {
    if cfg!(target_os = "freebsd") {
        return sh(&["ifconfig", iface], false, env).is_ok_and(|out| ifconfig_open(&out));
    }
    sh(&["iw", "dev", iface, "scan", "dump"], false, env).is_ok_and(|out| parse_open(&out))
}

/// LINK where rokast.conf does not set it, also where the system has no Wi-Fi Direct: going over the home network is not
/// encrypted, so somebody has to ask for it.
pub const LINK_DEFAULT: &str = "direct";

/// LINK: `direct` (Wi-Fi Direct), `lan` (the home network) or `auto` (the home network where the TV offers it, else Wi-Fi
/// Direct).
pub fn parse_link(value: &str) -> Result<&'static str, String> {
    match value.trim() {
        "" | "direct" if !crate::WIFI_DIRECT => {
            let how = "set LINK=lan in rokast.conf to mirror over the home network";
            Err(format!("Wi-Fi Direct is not available on FreeBSD; {how} ({UNENCRYPTED})"))
        }
        "" | "direct" => Ok("direct"),
        "lan" => Ok("lan"),
        "auto" => Ok("auto"),
        other => Err(format!("LINK must be direct, lan or auto (got {})", crate::pyfmt::repr(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_message_byte_by_byte() {
        let m = message(SOURCE_READY, &identity("Pi", Some(7236), &[7; 16]));
        let mut want = vec![0, 35, 1, 1]; // 4 + (3+4) + (3+2) + (3+16)
        want.extend([0, 0, 4, b'P', 0, b'i', 0]);
        want.extend([2, 0, 2, 0x1c, 0x44]);
        want.extend([3, 0, 16]);
        want.extend([7; 16]);
        assert_eq!(m, want);
        assert!(identity(&"x".repeat(1000), Some(1), &[0; 16]).len() == 3 + 520 + 5 + 19);
    }

    fn door() -> Door {
        let listener = rtsp::listen(0, None, "127.0.0.1").unwrap();
        Door { iface: "lo".into(), ours: "127.0.0.1".into(), listener, port: 7236, id: random_id().unwrap() }
    }

    #[test]
    fn a_taken_port_is_an_error_before_the_tv_hears_of_it() {
        // port 7236 is taken by another program
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = other.local_addr().unwrap().port();
        let e = open_door(("lo".into(), "127.0.0.1".into()), port).err().unwrap();
        assert!(e.contains(&format!("lo:{port}")), "{e}");
    }

    #[test]
    fn the_tv_is_told_and_told_again_when_it_is_over() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().port();
        let tv = std::thread::spawn(move || {
            let mut got = Vec::new();
            l.accept().unwrap().0.read_to_end(&mut got).unwrap();
            got
        });
        let door = door();
        drop(door.announce_at("127.0.0.1", at, "Pi").unwrap()); // this TV takes only one connection
        let got = tv.join().unwrap();
        assert_eq!((got.len(), got[3], got[35 + 3]), (65, SOURCE_READY, STOP_PROJECTION));
        assert_eq!((&got[4..11], &got[16..35]), (&got[39..46], &got[46..])); // the same name and id both times
        assert_ne!(random_id().unwrap(), random_id().unwrap());
    }

    #[test]
    fn an_open_wifi_is_recognised() {
        // iw 5.19 on a Raspberry Pi, shortened
        let wpa = "BSS 4c:11:ae:00:00:01(on wlan0) -- associated\n\tcapability: ESS Privacy ShortSlotTime (0x0411)\n\t\
                   SSID: home\n\tRSN:\t * Version: 1\nBSS 4c:11:ae:00:00:02(on wlan0)\n\tcapability: ESS (0x0401)\n";
        assert!(!parse_open(wpa)); // the open one is a neighbour's
        let open = wpa.replace(" -- associated", "").replace("02(on wlan0)", "02(on wlan0) -- associated");
        assert!(parse_open(&open));
        assert!(!parse_open("") && !parse_open("BSS 4c:11:ae:00:00:01(on wlan0) -- associated\n\tSSID: x\n"));
    }

    #[test]
    fn what_the_tv_says_on_port_7250() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().port();
        let session = || {
            let a = door().announce_at("127.0.0.1", at, "Pi").unwrap();
            (a, l.accept().unwrap().0)
        };
        let until = |a: &mut Announced| {
            (0..200).find_map(|_| {
                std::thread::sleep(Duration::from_millis(5));
                Some(a.look()).filter(|h| *h != Heard::Nothing)
            })
        };
        let (mut a, mut tv) = session();
        assert_eq!(a.look(), Heard::Nothing); // at once
        let stop = message(STOP_PROJECTION, &field(3, &[7; 16]));
        tv.write_all(&message(9, b"what we do not know")).unwrap();
        tv.write_all(&stop[..5]).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(a.look(), Heard::Nothing); // half of it
        tv.write_all(&stop[5..]).unwrap();
        assert_eq!(until(&mut a), Some(Heard::Stop));
        drop(tv);
        assert_eq!(until(&mut a), Some(Heard::Closed));
        assert_eq!(a.look(), Heard::Nothing); // said once
        let (mut a, mut tv) = session();
        tv.write_all(&[0, 1, 2, 3, 0, 4, 1, 2]).unwrap(); // no message: what follows is not read as one
        assert_eq!(until(&mut a), None);
    }

    #[test]
    fn a_tv_that_does_not_offer_it() {
        // held on 127.0.0.1, so free on 127.0.0.2. A port just closed can still answer: a process that another test starts
        // at that moment keeps a copy of the socket until its exec
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let e = dial_or_explain("127.0.0.2", taken.local_addr().unwrap().port()).err().unwrap();
        assert!(e.contains("did not answer on port"), "{e}");
        assert!(dial("", PORT).is_err());
    }

    #[test]
    fn the_route_and_the_setting() {
        let out = "192.0.2.9 dev wlan0 src 192.0.2.5 uid 1000 \\    cache \n";
        assert_eq!(parse_route(out), Some(("wlan0".into(), "192.0.2.5".into())));
        assert_eq!(parse_route("unreachable"), None);
        assert!(route("", &Env::new()).unwrap_err().contains("not found"));
        assert_eq!(["lan", " auto"].map(|l| parse_link(l).unwrap()), ["lan", "auto"]);
        assert!(parse_link("wifi").unwrap_err().contains("'wifi'"));
    }

    #[test]
    fn the_home_network_is_never_the_default() {
        let conf = crate::conf::parse(None, &Env::new());
        assert_eq!(conf["LINK"], "direct");
        for unset in ["", " ", "direct"] {
            if cfg!(target_os = "freebsd") {
                let e = parse_link(unset).unwrap_err();
                assert!(e.contains("LINK=lan") && e.contains(UNENCRYPTED), "{e}");
            } else {
                assert_eq!(parse_link(unset), Ok("direct"));
            }
        }
    }

    #[test]
    fn an_open_wifi_on_freebsd() {
        // put together from ifconfig(8) and its source, not taken from a computer
        let at = |auth: &str, status: &str| {
            format!("wlan0: flags=8843<UP> metric 0 mtu 1500\n\tssid Cafe channel 6\n\tauthmode {auth} txpower 30\n\tstatus: {status}\n")
        };
        assert!(ifconfig_open(&at("OPEN privacy OFF", "associated")));
        assert!(!ifconfig_open(&at("WPA2/802.11i privacy ON", "associated")));
        assert!(!ifconfig_open(&at("OPEN privacy OFF", "no carrier")));
        assert!(!ifconfig_open("em0: flags=8843<UP> metric 0 mtu 1500\n\tstatus: active\n"));
    }
}
