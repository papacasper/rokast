//! Finding Rokus on our own LAN over ECP (:8060), and the shell helpers the p2p side uses.
use crate::known::KnownTv;
use crate::p2p::{p2p_mac_of, Roku, CTRL};
use crate::{proc, Env};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const ECP_TIMEOUT: Duration = Duration::from_millis(1500);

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

pub fn p2p_dev_iface(env: &Env) -> Result<String, String> {
    p2p_dev_of(&sh(&["sudo", "ls", CTRL], true, env)?)
}

/// `p2p_dev_iface`, checked: the socket has to answer too. A file left behind by a dead wpa_supplicant is listed
/// like a live one (GitHub issue #26). Errors say what is wrong with the socket instead of quoting wpa_cli.
pub fn nm_p2p_dev(env: &Env) -> Result<String, String> {
    let listing = sh(&["sudo", "ls", CTRL], true, env).map_err(explain_ctrl)?;
    if listing.trim().is_empty() {
        return Err(no_ctrl_socket());
    }
    let dev = p2p_dev_of(&listing)?;
    sh(&["sudo", "wpa_cli", "-p", CTRL, "-i", &dev, "status"], true, env).map_err(explain_ctrl)?;
    Ok(dev)
}

fn no_ctrl_socket() -> String {
    format!(
        "no wpa_supplicant control socket in {CTRL}: Wi-Fi is off or NetworkManager doesn't manage it (nmcli radio \
         wifi; nmcli device status), wpa_supplicant isn't running (NetworkManager has to use it, not iwd), or it was \
         started without a socket. For the last, add -O DIR={CTRL} to its ExecStart (sudo systemctl edit \
         wpa_supplicant), then reboot"
    )
}

/// A failed `ls` or `wpa_cli` on NetworkManager's control dir, in words; other errors as they are.
pub fn explain_ctrl(e: String) -> String {
    let wpa_cli = e.contains("ctrl_ifname");
    if wpa_cli && e.contains("Connection refused") {
        return format!(
            "stale wpa_supplicant control socket in {CTRL}: the file is there but no process answers on it. Reboot \
             to clear it; if rokast then finds no control socket, add -O DIR={CTRL} to wpa_supplicant's ExecStart \
             (sudo systemctl edit wpa_supplicant)"
        );
    }
    if e.contains("No such file or directory") && (wpa_cli || e.contains(&format!("ls {CTRL} ->"))) {
        return no_ctrl_socket();
    }
    e
}

/// The `p2p-dev-*` entry of a listing of NetworkManager's control dir.
pub fn p2p_dev_of(listing: &str) -> Result<String, String> {
    listing
        .split_whitespace()
        .find(|n| n.starts_with("p2p-dev-"))
        .map(String::from)
        .ok_or_else(|| "no p2p-dev-* interface (is Wi-Fi P2P enabled in NetworkManager/wpa_supplicant?)".into())
}

/// The Wi-Fi interface behind `dev`. Interface names stop at 15 characters, so `p2p-dev-wlp0s20f3` is listed as
/// `p2p-dev-wlp0s20` (GitHub issue #3, Ubuntu 24.04 + Intel): the real name is the one other entry of the same
/// listing that starts with what is left. Ambiguous or absent: what is left.
pub fn wifi_of(listing: &str, dev: &str) -> String {
    let cut = dev.trim_start_matches("p2p-dev-");
    let names: Vec<&str> = listing.split_whitespace().filter(|n| !n.starts_with("p2p-")).collect();
    if names.contains(&cut) {
        return cut.to_string();
    }
    match names.iter().filter(|n| n.starts_with(cut)).collect::<Vec<_>>()[..] {
        [one] => one.to_string(),
        _ => cut.to_string(),
    }
}

pub fn wifi_iface(env: &Env) -> Result<String, String> {
    let listing = sh(&["sudo", "ls", CTRL], true, env)?;
    Ok(wifi_of(&listing, &p2p_dev_of(&listing)?))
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

/// A device-info answer -> the Roku, if it reports a wifi MAC.
pub fn parse_device_info(ip: &str, xml: &str) -> Option<Roku> {
    let mac = tag(xml, "wifi-mac").to_lowercase();
    let p2p_mac = p2p_mac_of(&mac)?;
    let name = match tag(xml, "user-device-name") {
        n if n.is_empty() => tag(xml, "friendly-device-name"),
        n => n,
    };
    Some(Roku { ip: ip.into(), name, model: tag(xml, "model-name"), wifi_mac: mac, p2p_mac })
}

/// GET http://ip:8060/query/<what>; the body, or None on any failure.
pub fn ecp_get(ip: &str, what: &str) -> Option<String> {
    http_get(format!("{ip}:8060").parse().ok()?, &format!("/query/{what}"))
}

fn http_get(addr: SocketAddr, path: &str) -> Option<String> {
    let mut s = TcpStream::connect_timeout(&addr, ECP_TIMEOUT).ok()?;
    s.set_read_timeout(Some(ECP_TIMEOUT)).ok()?;
    s.set_write_timeout(Some(ECP_TIMEOUT)).ok()?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).ok()?; // one write: some embedded HTTP servers read only the first segment
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf); // a read timeout after the body still leaves the body in buf
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n")?;
    head.split_whitespace().nth(1).filter(|c| *c == "200")?;
    Some(body.to_string())
}

/// Scan the Wi-Fi interface's /24 for Rokus answering ECP, sorted by name. Uses the Wi-Fi iface address, NOT the
/// default route: a VPN may own the default route.
pub fn lan_rokus(prefix: Option<&str>, env: &Env) -> Result<Vec<Roku>, String> {
    let prefix = match prefix {
        Some(p) => p.to_string(),
        None => {
            let wifi = wifi_iface(env).or_else(|e| managed_iface(&sh(&["iw", "dev"], false, env)?).ok_or(e))?;
            let out = sh(&["ip", "-4", "-o", "addr", "show", "dev", &wifi], true, env)?;
            prefix_of(&out).ok_or_else(|| format!("no IPv4 address on {wifi}"))?
        }
    };
    let next = AtomicUsize::new(1);
    let found = Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..64 {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i > 254 {
                    break;
                }
                let ip = format!("{prefix}{i}");
                if let Some(r) = ecp_get(&ip, "device-info").and_then(|x| parse_device_info(&ip, &x)) {
                    found.lock().unwrap().push((i, r));
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|(i, _)| *i); // address order first, as Python's map(), then a stable sort by name
    let mut rokus: Vec<Roku> = found.into_iter().map(|(_, r)| r).collect();
    rokus.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(rokus)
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
    fn a_dead_or_missing_control_socket_is_explained() {
        let refused = "sudo wpa_cli -p /run/wpa_supplicant -i p2p-dev-wlo1 status -> 255: Failed to connect to \
                       non-global ctrl_ifname: p2p-dev-wlo1  error: Connection refused";
        assert!(explain_ctrl(refused.into()).starts_with("stale wpa_supplicant control socket"));
        let gone = "sudo ls /run/wpa_supplicant -> 2: No such file or directory (os error 2)";
        assert!(explain_ctrl(gone.into()).starts_with("no wpa_supplicant control socket"));
        let other = "sudo wpa_cli: a password is required";
        assert_eq!(explain_ctrl(other.into()), other);
    }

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

    #[test]
    fn the_lan_search_finds_the_station_iface_without_a_p2p_dev() {
        let iw = "phy#0\n\tUnnamed/non-netdev interface\n\t\ttype P2P-device\n\tInterface p2p-wlp3s0-mir\n\
                  \t\ttype P2P-client\n\tInterface wlp3s0\n\t\tifindex 3\n\t\ttype managed\n";
        assert_eq!(managed_iface(iw).as_deref(), Some("wlp3s0"));
        assert_eq!(managed_iface("phy#0\n\tInterface mon0\n\t\ttype monitor\n"), None);
    }

    #[test]
    fn test_wifi_of_a_cut_p2p_dev_name() {
        // GitHub issue #3: /run/wpa_supplicant on Ubuntu 24.04 with an Intel card
        let listing = "p2p-dev-wlp0s20  wlp0s20f3";
        assert_eq!(p2p_dev_of(listing).unwrap(), "p2p-dev-wlp0s20");
        assert_eq!(wifi_of(listing, "p2p-dev-wlp0s20"), "wlp0s20f3");
        assert_eq!(wifi_of("p2p-dev-wlo1 wlo1", "p2p-dev-wlo1"), "wlo1");
        assert_eq!(wifi_of("p2p-dev-wlp0s20 wlp0s20f3 wlp0s20f4", "p2p-dev-wlp0s20"), "wlp0s20"); // ambiguous
        assert!(p2p_dev_of("wlo1").is_err());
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
}
