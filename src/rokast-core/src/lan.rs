//! Finding Rokus on our own LAN over ECP (:8060), and the shell helpers the p2p side uses.
use crate::known::KnownTv;
use crate::p2p::{p2p_mac_of, Roku};
use crate::{proc, Env};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ECP_TIMEOUT: Duration = Duration::from_millis(1500);
/// The longest we read one answer and the most we take of it: any device on the network can be the one that answers,
/// and the scan waits for all of them. A TV's device-info is a few KB, at once.
const ECP_TOTAL: Duration = Duration::from_millis(4500);
const ECP_MAX: usize = 256 << 10;

/// Run a command (at most 30 s); stdout trimmed. A `sudo …` is not run as its own sudo: it goes to the
/// one privileged helper for this process (privops), so the password is asked at most once.
pub fn sh(argv: &[&str], check: bool, env: &Env) -> Result<String, String> {
    sh_t(argv, check, Duration::from_secs(30), env)
}

/// `sh` with its own time limit.
pub fn sh_t(argv: &[&str], check: bool, timeout: Duration, env: &Env) -> Result<String, String> {
    if argv.first() == Some(&"sudo") {
        return crate::privops::run_sudo(argv, check, timeout, env);
    }
    let argv: Vec<&str> = argv.to_vec();
    let cmd = argv.join(" ");
    let out = proc::run(&argv, &[], timeout)
        .ok_or_else(|| format!("{cmd}: did not start or ran over {} s", timeout.as_secs()))?;
    let stdout = out.stdout.trim().to_string();
    if check && !out.ok() {
        let err = out.stderr.trim();
        return Err(format!(
            "{cmd} -> {}: {}",
            proc::returncode(&out.status),
            if err.is_empty() { &stdout } else { err }
        ));
    }
    Ok(stdout)
}

/// The networks (as `prefix_of`) this computer is in, from `ip -o link show up` and `ip -4 -o addr show`: of every
/// interface with a cable or a Wi-Fi connection and an address. Not of a VPN (no broadcast), nor the loopback.
#[cfg(any(not(target_os = "freebsd"), test))]
fn networks_of(links: &str, addrs: &str) -> Vec<String> {
    let up: Vec<&str> = links
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace().skip(1);
            let (name, flags) = (w.next()?.trim_end_matches(':'), w.next()?.trim_matches(['<', '>']));
            let has = |f: &str| flags.split(',').any(|x| x == f);
            (has("BROADCAST") && has("LOWER_UP")).then(|| name.split('@').next().unwrap_or(name))
        })
        .collect();
    let mut nets: Vec<String> = vec![];
    for l in addrs.lines() {
        let on = l.split_whitespace().nth(1).is_some_and(|dev| up.contains(&dev));
        if let Some(p) = prefix_of(l).filter(|p| on && !l.contains("/32 ") && !nets.contains(p)) {
            nets.push(p);
        }
    }
    nets
}

/// Where to look for the TV: the Wi-Fi interface's network. With LINK=lan or auto every network this computer is in, also
/// by cable, and without the control socket, which takes root to find.
#[cfg(not(target_os = "freebsd"))]
fn home_nets(link: &str, env: &Env) -> Result<Vec<String>, String> {
    if link == "direct" {
        let wifi = wifi_iface(env).or_else(|e| managed_iface(&sh(&["iw", "dev"], false, env)?).ok_or(e))?;
        let out = sh(&["ip", "-4", "-o", "addr", "show", "dev", &wifi], true, env)?;
        return Ok(vec![prefix_of(&out).ok_or_else(|| format!("no IPv4 address on {wifi}"))?]);
    }
    let links = sh(&["ip", "-o", "link", "show", "up"], true, env)?;
    let nets = networks_of(&links, &sh(&["ip", "-4", "-o", "addr", "show"], true, env)?);
    if nets.is_empty() {
        return Err("this computer is in no network (no interface that is up has an IPv4 address)".into());
    }
    Ok(nets)
}

/// The same without `ip`: every network this computer is in, whatever LINK says.
#[cfg(target_os = "freebsd")]
fn home_nets(_: &str, _: &Env) -> Result<Vec<String>, String> {
    let mut nets: Vec<String> = vec![];
    for i in crate::freebsd::interfaces().map_err(|e| format!("the interfaces: {e}"))?.iter().filter(|i| i.home) {
        nets.extend(prefix_of(&format!("inet {}/{}", i.addr, i.prefix)).filter(|p| !nets.contains(p)));
    }
    if nets.is_empty() {
        return Err("this computer is in no network (no interface that is up has an IPv4 address)".into());
    }
    Ok(nets)
}

/// The Wi-Fi interface Wi-Fi Direct goes through (see ctrl.rs).
pub fn wifi_iface(env: &Env) -> Result<String, String> {
    Ok(crate::ctrl::find(env)?.wifi)
}

/// The first station interface `iw dev` lists. Not every card gets a `p2p-dev-*` (the stock rtw89 driver, GitHub
/// issue #27), and the LAN search needs only the Wi-Fi interface.
pub fn managed_iface(iw_dev: &str) -> Option<String> {
    let mut name = None;
    for line in iw_dev.lines().map(str::trim) {
        if let Some(n) = line.strip_prefix("Interface ") {
            name = Some(n);
        } else if line == "type managed" && name.is_some() {
            return name.map(String::from);
        }
    }
    None
}

/// `ip -4 -o addr show dev X` -> "192.168.0." (the first address's /24).
pub fn prefix_of(ip_addr_output: &str) -> Option<String> {
    let rest = &ip_addr_output[ip_addr_output.find("inet ")? + 5..];
    let addr = &rest[..rest.find('/')?];
    let parts: Vec<&str> = addr.split('.').collect();
    let ok = parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| format!("{}.{}.{}.", parts[0], parts[1], parts[2]))
}

/// First `<k>...</k>` in an ECP XML answer ("" if absent).
pub fn tag(xml: &str, k: &str) -> String {
    let open = format!("<{k}>");
    let Some(i) = xml.find(&open) else { return String::new() };
    let rest = &xml[i + open.len()..];
    rest.find(&format!("</{k}>")).map(|j| rest[..j].to_string()).unwrap_or_default()
}

/// A name another device gave us, fit for the terminal and the log: no control characters, at most 100 characters.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(100).collect()
}

/// A device-info answer -> the Roku, if it reports a wifi MAC.
pub fn parse_device_info(ip: &str, xml: &str) -> Option<Roku> {
    any_roku(ip, xml).filter(|r| !r.p2p_mac.is_empty())
}

/// The same, also for a Roku without a wifi MAC (both addresses are then ""): over the home network it needs none.
fn any_roku(ip: &str, xml: &str) -> Option<Roku> {
    if !xml.contains("<device-info>") {
        return None;
    }
    let mac = tag(xml, "wifi-mac").to_lowercase();
    let (wifi_mac, p2p_mac) = p2p_mac_of(&mac).map(|p2p| (mac, p2p)).unwrap_or_default();
    let name = match tag(xml, "user-device-name") {
        n if n.is_empty() => tag(xml, "friendly-device-name"),
        n => n,
    };
    let model = clean(&tag(xml, "model-name"));
    Some(Roku { ip: ip.into(), name: clean(&name), model, wifi_mac, p2p_mac })
}

/// GET http://ip:8060/query/<what>; the body, or None on any failure.
pub fn ecp_get(ip: &str, what: &str) -> Option<String> {
    http_get(format!("{ip}:8060").parse().ok()?, &format!("/query/{what}"))
}

fn http_get(addr: SocketAddr, path: &str) -> Option<String> {
    let mut s = TcpStream::connect_timeout(&addr, ECP_TIMEOUT).ok()?;
    s.set_write_timeout(Some(ECP_TIMEOUT)).ok()?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).ok()?; // one write: some embedded HTTP servers read only the first segment
    let end = Instant::now() + ECP_TOTAL;
    let (mut buf, mut part) = (Vec::new(), [0; 8192]);
    while buf.len() < ECP_MAX {
        let left = end.saturating_duration_since(Instant::now()).min(ECP_TIMEOUT);
        if left.is_zero() || s.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match s.read(&mut part) {
            Ok(n @ 1..) => buf.extend_from_slice(&part[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            _ => break, // the end, or a read timeout: what came before it is in buf
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n")?;
    head.split_whitespace().nth(1).filter(|c| *c == "200")?;
    Some(body.to_string())
}

/// One probe's thread needs little; the default stack would reserve far more address space than 254 of them use.
const SWEEP_STACK: usize = 256 << 10;

/// `probe` for every host 1..=254 at once, in address order. A search is almost all waiting on addresses that never
/// answer, so asking them together takes one timeout instead of one per batch. If the system refuses a thread (a task
/// limit), the threads already started do the rest; with none at all, this thread does them one by one.
/// `may_spawn(n)` says whether to try for thread n, so a test can play the system refusing.
fn sweep<T: Send>(probe: impl Fn(usize) -> Option<T> + Sync, may_spawn: impl Fn(usize) -> bool) -> Vec<T> {
    let next = AtomicUsize::new(1);
    let found = Mutex::new(Vec::new());
    let work = || loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        if i > 254 {
            break;
        }
        if let Some(r) = probe(i) {
            found.lock().unwrap().push((i, r));
        }
    };
    let spawned = std::thread::scope(|sc| {
        let mut n = 0;
        while n < 254 && may_spawn(n) {
            if std::thread::Builder::new().stack_size(SWEEP_STACK).spawn_scoped(sc, work).is_err() {
                break;
            }
            n += 1;
        }
        n
    });
    if spawned == 0 {
        work();
    }
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|(i, _)| *i);
    found.into_iter().map(|(_, r)| r).collect()
}

/// Scan the Wi-Fi interface's /24 for Rokus answering ECP, sorted by name. Uses the Wi-Fi iface address, NOT the
/// default route: a VPN may own the default route. `link` is the LINK setting: see `home_nets`.
pub fn lan_rokus(link: &str, env: &Env) -> Result<Vec<Roku>, String> {
    let parse = if link == "direct" { parse_device_info } else { any_roku };
    let mut rokus: Vec<Roku> = vec![]; // address order, as Python's map(), then a stable sort by name
    for prefix in home_nets(link, env)? {
        let found = sweep(
            |i| {
                let ip = format!("{prefix}{i}");
                ecp_get(&ip, "device-info").and_then(|x| parse(&ip, &x))
            },
            |_| true,
        );
        add_new(&mut rokus, found);
    }
    rokus.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(rokus)
}

/// A TV that is in two of the networks is one TV.
fn add_new(rokus: &mut Vec<Roku>, found: Vec<Roku>) {
    let seen: Vec<String> = rokus.iter().map(|r| r.wifi_mac.clone()).filter(|m| !m.is_empty()).collect();
    rokus.extend(found.into_iter().filter(|r| !seen.contains(&r.wifi_mac)));
}

/// MHz the interface is associated on, from `iw dev IFACE link` (`freq: 2437`). None when it is not connected.
pub fn parse_link_freq(text: &str) -> Option<u32> {
    text.lines().find_map(|ln| {
        let rest = ln.trim().strip_prefix("freq:")?;
        rest.trim().parse().ok()
    })
}

/// The channel of an interface from `iw dev <iface> info` (`channel 44 (5220 MHz), width: ...`).
pub fn parse_info_freq(text: &str) -> Option<u32> {
    text.lines().find_map(|ln| {
        let rest = ln.trim().strip_prefix("channel ")?;
        let mhz = rest.split_once('(')?.1.split_once(" MHz")?.0;
        mhz.trim().parse().ok()
    })
}

/// The `note:` printed once streaming, when this computer's Wi-Fi and the TV's Wi-Fi Direct group are on different
/// channels (the TV picks the group channel each time). One card then switches between them many times a second,
/// which adds delay. None when they match or either is unknown (not on Wi-Fi: nothing to switch).
pub fn channel_mismatch(home_mhz: Option<u32>, group_mhz: Option<u32>) -> Option<String> {
    let (home, group) = (home_mhz?, group_mhz?);
    (home != group).then(|| {
        format!(
            "channel: this computer's Wi-Fi is on {} but the TV picked {} for mirroring. The Wi-Fi card switches \
             between them, which adds delay. Disconnect this computer from its Wi-Fi network (or use a cable) \
             while mirroring.",
            freq_label(home),
            freq_label(group)
        )
    })
}

/// The TV's group channel from `p2p_peer`. `oper_freq` is the group when it is up; otherwise the listen channel,
/// which on these TVs is the channel the group uses. Zero means "not set".
pub fn peer_freq(peer: &BTreeMap<String, String>) -> Option<u32> {
    let num = |k: &str| peer.get(k).and_then(|s| s.parse::<u32>().ok()).filter(|n| *n > 0);
    num("oper_freq").or_else(|| num("listen_freq"))
}

/// 2.4 GHz and 5 GHz channel number for a centre frequency, when it lands on a standard channel.
pub fn mhz_to_channel(mhz: u32) -> Option<u32> {
    if (2412..=2472).contains(&mhz) && (mhz - 2412).is_multiple_of(5) {
        return Some((mhz - 2412) / 5 + 1);
    }
    if mhz == 2484 {
        return Some(14);
    }
    if (5000..=5885).contains(&mhz) && mhz.is_multiple_of(5) {
        return Some((mhz - 5000) / 5);
    }
    None
}

pub fn freq_label(mhz: u32) -> String {
    match mhz_to_channel(mhz) {
        Some(ch) => format!("{mhz} MHz (channel {ch})"),
        None => format!("{mhz} MHz"),
    }
}

/// (name, p2p MAC) to compare against the home channel. A TARGET limits the list to that TV.
pub fn channel_targets(target: &str, known: &[KnownTv], rokus: &[Roku]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<(String, String)>, name: &str, mac: &str| {
        if mac.is_empty() || out.iter().any(|(_, m)| m == mac) {
            return;
        }
        out.push((name.to_string(), mac.to_string()));
    };
    let want = |n: &str| target.is_empty() || n.eq_ignore_ascii_case(target);
    for r in rokus.iter().filter(|r| want(&r.name)) {
        push(&mut out, &r.name, &r.p2p_mac);
    }
    for k in known.iter().filter(|k| want(&k.name)) {
        if let Some(mac) = p2p_mac_of(&k.wifi_mac) {
            push(&mut out, &k.name, &mac);
        }
    }
    out
}

/// One doctor line about the home channel versus the TVs whose group channel we could read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelLine {
    Ok(String),
    Note(String),
}

/// `tvs` is (name, group MHz or None when the peer cache has no frequency). No lines when nothing could be compared.
pub fn channel_lines(home_mhz: u32, tvs: &[(String, Option<u32>)]) -> Vec<ChannelLine> {
    let mut differ = Vec::new();
    let mut matched = false;
    for (name, freq) in tvs {
        let Some(tv) = freq else { continue };
        if *tv == home_mhz {
            matched = true;
        } else {
            differ.push((name.clone(), *tv));
        }
    }
    if !differ.is_empty() {
        return differ
            .into_iter()
            .map(|(name, tv)| {
                ChannelLine::Note(format!(
                    "Wi-Fi channel: this computer is on {} but {name}'s Wi-Fi Direct group is on {}. \
                     One Wi-Fi card has to hop between them while streaming (missed beacons, extra delay). \
                     Put this computer on the same channel as the TV.",
                    freq_label(home_mhz),
                    freq_label(tv)
                ))
            })
            .collect();
    }
    if matched {
        vec![ChannelLine::Ok(format!("Wi-Fi channel {} matches the TV's Wi-Fi Direct group", freq_label(home_mhz)))]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "<device-info>\n<udn>x</udn>\n<model-name>Roku TV</model-name>\n\
                        <wifi-mac>4C:50:DD:21:8B:C4</wifi-mac>\n<friendly-device-name>TCL</friendly-device-name>\n\
                        <user-device-name>Living Room</user-device-name>\n</device-info>";

    #[test]
    fn channel_mismatch_note() {
        let wlo1 =
            "Interface wlo1\n\tifindex 3\n\ttype managed\n\tchannel 44 (5220 MHz), width: 80 MHz, center1: 5210 MHz";
        let group =
            "Interface p2p-wlo1-mir\n\ttype P2P-client\n\tchannel 1 (2412 MHz), width: 20 MHz, center1: 2412 MHz";
        assert_eq!(parse_info_freq(wlo1), Some(5220));
        assert_eq!(parse_info_freq(group), Some(2412));
        let n = channel_mismatch(Some(5220), Some(2412)).unwrap();
        assert!(n.starts_with("channel: ") && n.contains("(channel 44)") && n.contains("(channel 1)"), "{n}");
        assert_eq!(channel_mismatch(Some(5220), Some(5220)), None);
        assert_eq!(channel_mismatch(None, Some(2412)), None);
    }

    #[test]
    fn the_home_networks_of_a_computer_on_a_cable() {
        let links = "1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 qdisc noqueue\n\
                     2: enp4s0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc fq_codel\n\
                     3: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc noqueue\n\
                     4: wg0: <POINTOPOINT,NOARP,UP,LOWER_UP> mtu 1420 qdisc noqueue\n\
                     5: docker0: <NO-CARRIER,BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue\n\
                     6: veth1@if5: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 qdisc noqueue";
        let addrs = "1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever\n\
                     2: enp4s0    inet 192.0.2.5/24 brd 192.0.2.255 scope global dynamic enp4s0\\       valid_lft\n\
                     2: enp4s0    inet 198.51.100.5/32 scope global enp4s0\\       valid_lft forever\n\
                     3: wlan0    inet 192.0.2.6/24 brd 192.0.2.255 scope global dynamic wlan0\\       valid_lft\n\
                     4: wg0    inet 10.0.0.2/24 scope global wg0\\       valid_lft forever\n\
                     5: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0\\       valid_lft\n\
                     6: veth1    inet 203.0.113.5/24 scope global veth1\\       valid_lft forever";
        assert_eq!(networks_of(links, addrs), ["192.0.2.", "203.0.113."]); // cable and Wi-Fi in one network: once
        assert!(networks_of("", addrs).is_empty());
    }

    #[test]
    fn a_roku_without_a_wifi_mac_is_found_for_the_home_network_only() {
        let wired = INFO.replace("<wifi-mac>4C:50:DD:21:8B:C4</wifi-mac>", "");
        let r = any_roku("192.0.2.9", &wired).unwrap();
        assert_eq!((r.name.as_str(), r.wifi_mac.as_str(), r.p2p_mac.as_str()), ("Living Room", "", ""));
        assert!(parse_device_info("192.0.2.9", &wired).is_none(), "Wi-Fi Direct needs the address");
        assert_eq!(any_roku("x", INFO), parse_device_info("x", INFO));
        assert!(any_roku("x", "<html>").is_none());
        // in two networks: listed once, unless nothing says that it is the same one
        let mut all = vec![any_roku("192.0.2.9", INFO).unwrap(), r.clone()];
        add_new(&mut all, vec![any_roku("203.0.113.9", INFO).unwrap(), r]);
        assert_eq!(all.iter().map(|r| r.ip.as_str()).collect::<Vec<_>>(), ["192.0.2.9"; 3]);
        assert_eq!(all.iter().filter(|r| !r.wifi_mac.is_empty()).count(), 1);
    }

    #[test]
    fn test_parse_device_info() {
        let r = parse_device_info("192.168.0.63", INFO).unwrap();
        assert_eq!((r.name.as_str(), r.model.as_str()), ("Living Room", "Roku TV"));
        assert_eq!((r.wifi_mac.as_str(), r.p2p_mac.as_str()), ("4c:50:dd:21:8b:c4", "4e:50:dd:21:8b:c4"));
        let unnamed = INFO.replace("<user-device-name>Living Room</user-device-name>", "");
        assert_eq!(parse_device_info("x", &unnamed).unwrap().name, "TCL");
        assert!(parse_device_info("x", "<device-info></device-info>").is_none());
        // wired-only: no wifi MAC
    }

    #[test]
    fn test_prefix_of() {
        let out = "3: wlo1    inet 192.168.0.42/24 brd 192.168.0.255 scope global dynamic wlo1\\       valid_lft";
        assert_eq!(prefix_of(out).as_deref(), Some("192.168.0."));
        assert_eq!(prefix_of(""), None);
    }

    fn serve(answer: &'static str) -> SocketAddr {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut req = [0u8; 512];
            let n = c.read(&mut req).unwrap();
            assert!(req[..n].starts_with(b"GET /query/device-info HTTP/1.1\r\n"));
            let _ = c.write_all(answer.as_bytes());
        });
        addr
    }

    #[test]
    fn test_http_get() {
        let ok = serve("HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\n\r\n<device-info><wifi-mac>4c:50:dd:21:8b:c4</wifi-mac></device-info>");
        let body = http_get(ok, "/query/device-info").unwrap();
        assert_eq!(parse_device_info("127.0.0.1", &body).unwrap().p2p_mac, "4e:50:dd:21:8b:c4");
        let missing = serve("HTTP/1.1 404 Not Found\r\n\r\nnope");
        assert_eq!(http_get(missing, "/query/device-info"), None);
        assert_eq!(ecp_get("not an ip", "device-info"), None);
    }

    /// A server that answers with `part` again and again, `pause` between them, for at most 10 s or 64 MB.
    fn serve_on(part: &'static [u8], pause: Duration) -> SocketAddr {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let _ = c.read(&mut [0; 512]);
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
            let (t0, mut sent) = (Instant::now(), 0);
            while t0.elapsed() < Duration::from_secs(10) && sent < 64 << 20 && c.write_all(part).is_ok() {
                sent += part.len();
                std::thread::sleep(pause);
            }
        });
        addr
    }

    #[test]
    fn an_answer_has_a_largest_size() {
        let body = http_get(serve_on(&[b'x'; 65536], Duration::ZERO), "/query/device-info").unwrap();
        assert!(body.len() < ECP_MAX + 8192, "{} bytes", body.len());
    }

    #[test]
    fn an_answer_has_a_longest_time() {
        let t0 = Instant::now();
        // what came until then still counts
        assert!(http_get(serve_on(b"x", Duration::from_millis(200)), "/query/device-info").unwrap().len() > 5);
        assert!(t0.elapsed() < Duration::from_secs(7), "{:?}", t0.elapsed());
    }

    #[test]
    fn names_without_control_characters() {
        let xml =
            INFO.replace("Living Room", "\x1b]0;x\x07T\u{e9}l\u{e9} \u{9b}2J\n1").replace("Roku TV", "\x1b[31mRoku");
        let r = parse_device_info("x", &xml).unwrap();
        assert_eq!((r.name.as_str(), r.model.as_str()), ("]0;xT\u{e9}l\u{e9} 2J1", "[31mRoku"));
        let long = parse_device_info("x", &INFO.replace("Living Room", &"\u{e9}".repeat(9000))).unwrap();
        assert_eq!(long.name.chars().count(), 100);
    }

    #[test]
    fn the_lan_search_finds_the_station_iface_without_a_p2p_dev() {
        let iw = "phy#0\n\tUnnamed/non-netdev interface\n\t\ttype P2P-device\n\tInterface p2p-wlp3s0-mir\n\
                  \t\ttype P2P-client\n\tInterface wlp3s0\n\t\tifindex 3\n\t\ttype managed\n";
        assert_eq!(managed_iface(iw).as_deref(), Some("wlp3s0"));
        assert_eq!(managed_iface("phy#0\n\tInterface mon0\n\t\ttype monitor\n"), None);
    }

    #[test]
    fn wifi_channel_differs_from_the_tv_group() {
        let link = "Connected to aa:bb:cc:dd:ee:ff (on wlp2s0)\n\tSSID: home\n\tfreq: 5220\n\tsignal: -40 dBm\n";
        assert_eq!(parse_link_freq(link), Some(5220));
        assert_eq!(parse_link_freq("Not connected.\n"), None);
        let mut peer = BTreeMap::new();
        peer.insert("oper_freq".into(), "0".into());
        peer.insert("listen_freq".into(), "2437".into());
        assert_eq!(peer_freq(&peer), Some(2437));
        peer.insert("oper_freq".into(), "2437".into());
        assert_eq!(peer_freq(&peer), Some(2437));
        assert_eq!(mhz_to_channel(5220), Some(44));
        assert_eq!(mhz_to_channel(2437), Some(6));
        assert_eq!(mhz_to_channel(2484), Some(14));
        let lines = channel_lines(5220, &[("Living Room".into(), Some(2437))]);
        match &lines[..] {
            [ChannelLine::Note(s)] => {
                assert!(s.contains("channel 44") && s.contains("channel 6"), "{s}");
                assert!(s.contains("Wi-Fi Direct"), "{s}");
            }
            other => panic!("expected one warning, got {other:?}"),
        }
        assert!(matches!(channel_lines(2437, &[("TV".into(), Some(2437))])[..], [ChannelLine::Ok(_)]));
        assert!(channel_lines(2437, &[("TV".into(), None)]).is_empty());
        let known = [KnownTv { name: "Den".into(), wifi_mac: "4c:50:dd:21:8b:c4".into() }];
        let roku = Roku {
            ip: String::new(),
            name: "Den".into(),
            model: String::new(),
            wifi_mac: "4c:50:dd:21:8b:c4".into(),
            p2p_mac: "4e:50:dd:21:8b:c4".into(),
        };
        assert_eq!(channel_targets("den", &known, std::slice::from_ref(&roku)).len(), 1); // same MAC once
        assert!(channel_targets("Other", &known, std::slice::from_ref(&roku)).is_empty());
    }

    #[test]
    fn the_search_asks_every_address_at_once() {
        // each probe waits until all 254 are under way, which fewer threads than that cannot reach
        let (started, t0) = (AtomicUsize::new(0), Instant::now());
        let found = sweep(
            |i| {
                started.fetch_add(1, Ordering::SeqCst);
                while started.load(Ordering::SeqCst) < 254 && t0.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                (started.load(Ordering::SeqCst) == 254).then_some(i)
            },
            |_| true,
        );
        assert_eq!(found, (1..=254).collect::<Vec<_>>());
    }

    #[test]
    fn the_search_covers_every_address_with_the_threads_it_gets() {
        for threads in [0, 1, 3] {
            let found = sweep(Some, |n| n < threads);
            assert_eq!(found, (1..=254).collect::<Vec<_>>(), "{threads} threads");
        }
    }
}
