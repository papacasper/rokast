//! Wi-Fi Direct link to a Roku, the pure parts: addresses, the allowlist pick, peer parsing and the assoc-request
//! IEs. Talking to the supplicants is link.rs.
//!
//! Safety: a P2P peer is only connectable if a Roku on *our own LAN* (ECP :8060) reports the same name AND a wifi
//! MAC matching the peer's P2P address (first octet | 0x02). Neighbours' TVs merely in radio range never qualify.
use crate::known::{self, KnownTv};
use crate::paths::hex;
use crate::pyfmt::{repr, repr_list};
use std::collections::BTreeMap;

pub const CTRL: &str = "/run/wpa_supplicant"; // NetworkManager's wpa_supplicant
pub const OWN: &str = "/run/rokast"; // our patched instance (root-owned)
/// WPS primary device type: smartphone, what the Roku accepts as a source.
pub const DEVICE_TYPE: &str = "10-0050F204-5";
/// WFD dev-info: source, session available, RTSP 7236, 50 Mbps (as AOSP phones send).
pub const WFD_SOURCE_IE: &str = "000601101c440032";
/// Vendor IEs a Samsung phone sends in its assoc request; kept verbatim (the TV accepts the join with them).
pub const EXTRA_IES: &str = "dd0b0000f022000104000000eddd0b506f9a23000104010f010f";

/// A Roku found on the LAN over ECP.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Roku {
    pub ip: String,
    pub name: String,
    pub model: String,
    pub wifi_mac: String,
    pub p2p_mac: String,
}

fn mac_bytes(mac: &str) -> Option<Vec<u8>> {
    let b: Vec<u8> = mac.split(':').map(|x| u8::from_str_radix(x, 16)).collect::<Result<_, _>>().ok()?;
    (b.len() == 6).then_some(b)
}

fn mac_str(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(":")
}

pub fn p2p_mac_of(wifi_mac: &str) -> Option<String> {
    let mut b = mac_bytes(wifi_mac)?;
    b[0] |= 0x02;
    Some(mac_str(&b))
}

/// Stable locally-administered address for our group iface, derived from the P2P device address.
pub fn iface_mac(dev_addr: &str) -> Option<String> {
    let mut b = mac_bytes(dev_addr)?;
    b[0] |= 0x02;
    b[4] ^= 0x80;
    Some(mac_str(&b))
}

/// The one LAN Roku called `name` (case-insensitive); refuses none or several.
pub fn pick<'a>(rokus: &'a [Roku], name: &str) -> Result<&'a Roku, String> {
    let want = name.to_lowercase();
    let hits: Vec<&Roku> = rokus.iter().filter(|r| r.name.to_lowercase() == want).collect();
    if hits.len() != 1 {
        let names: Vec<&str> = rokus.iter().map(|r| r.name.as_str()).collect();
        return Err(format!("target {} matched {} LAN Rokus; have: {}", repr(name), hits.len(), repr_list(&names)));
    }
    Ok(hits[0])
}

/// A MAC as typed (a Roku shows it under Settings > Network > About, "Wireless MAC address"): `:` or `-` between
/// the bytes, any case -> `aa:bb:cc:dd:ee:ff`.
/// Refuses what no device has: all zeros, and a group address (low bit of the first byte set).
pub fn normalize_mac(mac: &str) -> Option<String> {
    let b = mac_bytes(&mac.trim().replace('-', ":"))?;
    (b.iter().any(|x| *x != 0) && b[0] & 1 == 0).then(|| mac_str(&b))
}

/// A TV known only by its Wi-Fi MAC (TV_MAC= or `--mac`), for a TV that is not on our LAN. Typing the MAC is the
/// allowlist here: only that TV's P2P address is ever joined, so a neighbour's TV still never qualifies. Its P2P
/// address may be given instead (setting the bit again changes nothing). No IP: the ECP status checks are skipped.
pub fn by_mac(mac: &str, name: &str) -> Result<Roku, String> {
    let wifi = normalize_mac(mac)
        .ok_or_else(|| format!("TV_MAC {} is not a MAC address (like 4c:50:dd:21:8b:c4)", repr(mac.trim())))?;
    let p2p_mac = p2p_mac_of(&wifi).expect("normalized");
    let name = match name.trim() {
        "" => format!("Roku {wifi}"),
        n => n.to_string(),
    };
    Ok(Roku { ip: String::new(), name, model: String::new(), wifi_mac: wifi, p2p_mac })
}

/// The TV to join. Without a MAC: the one LAN Roku called `name` (`pick`). With one: a LAN Roku called `name` still
/// wins (the app may list LAN TVs next to the TV_MAC one), unless the MAC was asked for explicitly (`--mac`);
/// otherwise the LAN Roku with that address if there is one (it has an IP for status checks), else the TV by MAC.
///
/// A TV that mirrored before (`known`, see known.rs) is found by name when no LAN Roku has that name, so it works
/// without being on the LAN and without its MAC typed again.
pub fn resolve(rokus: &[Roku], known: &[KnownTv], name: &str, mac: &str, mac_first: bool) -> Result<Roku, String> {
    let remembered = || {
        let on_lan = rokus.iter().any(|r| r.name.to_lowercase() == name.trim().to_lowercase());
        (!on_lan).then(|| known::find(known, name)).flatten()
    };
    if mac.trim().is_empty() {
        return pick(rokus, name).cloned().or_else(|e| remembered().ok_or(e));
    }
    if !mac_first && !name.trim().is_empty() {
        if let Ok(r) = pick(rokus, name) {
            return Ok(r.clone());
        }
        if let Some(t) = remembered() {
            return Ok(t);
        }
    }
    let t = by_mac(mac, name)?;
    Ok(rokus.iter().find(|r| r.p2p_mac == t.p2p_mac).cloned().unwrap_or(t))
}

/// `rokast list`: the LAN Rokus, plus the TV_MAC one (named TARGET) and the remembered ones, each when no LAN Roku
/// has that address.
pub fn listed(mut rokus: Vec<Roku>, known: &[KnownTv], mac: &str, target: &str) -> Vec<Roku> {
    let extra =
        by_mac(mac, target).ok().into_iter().chain(known.iter().filter_map(|k| by_mac(&k.wifi_mac, &k.name).ok()));
    for t in extra {
        if !rokus.iter().any(|r| r.p2p_mac == t.p2p_mac) {
            rokus.push(t);
        }
    }
    rokus
}

/// `key=value` lines of `p2p_peer` output.
pub fn parse_peer(text: &str) -> BTreeMap<String, String> {
    text.lines().filter_map(|ln| ln.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("constant hex")).collect()
}

/// Hex of the vendor IEs for our assoc request: P2P IE (capability + device info), WFD IE, extras.
pub fn assoc_ies(dev_addr: &str, name: &str) -> Option<String> {
    let nm = &name.as_bytes()[..name.len().min(32)];
    let mut info = mac_bytes(dev_addr)?;
    info.extend(unhex("0188")); // config methods
    info.extend(unhex("000a0050f2040005")); // 10-0050F204-5
    info.push(0); // no secondary types
    info.extend(unhex("1011")); // WPS device name attr
    info.extend((nm.len() as u16).to_be_bytes());
    info.extend(nm);
    let mut p2p = unhex("506f9a09");
    p2p.extend(unhex("0202002700")); // P2P capability: device 0x27, group 0x00
    p2p.push(0x0d);
    p2p.extend((info.len() as u16).to_le_bytes());
    p2p.extend(info);
    let mut wfd = unhex("506f9a0a00"); // subelement 0 (dev info); value is len+data
    wfd.extend(unhex(WFD_SOURCE_IE));
    let ies: String = [p2p, wfd].iter().map(|e| format!("dd{:02x}{}", e.len(), hex(e))).collect();
    Some(ies + EXTRA_IES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roku(name: &str) -> Roku {
        Roku {
            ip: String::new(),
            name: name.into(),
            model: String::new(),
            wifi_mac: String::new(),
            p2p_mac: String::new(),
        }
    }

    #[test]
    fn test_p2p_mac_matches_observed_roku() {
        assert_eq!(p2p_mac_of("4c:50:dd:21:8b:c4").unwrap(), "4e:50:dd:21:8b:c4");
        assert_eq!(p2p_mac_of("a8:16:9d:d4:b8:c5").unwrap(), "aa:16:9d:d4:b8:c5");
        assert_eq!(p2p_mac_of("nonsense"), None);
    }

    #[test]
    fn test_pick_refuses_unknown_and_ambiguous() {
        let rokus = [roku("A"), roku("B"), roku("B")];
        assert_eq!(pick(&rokus, "a").unwrap().name, "A");
        let err = pick(&rokus, "JERICAS TV").unwrap_err(); // neighbour's TV: not on our LAN
        assert_eq!(err, "target 'JERICAS TV' matched 0 LAN Rokus; have: ['A', 'B', 'B']");
        assert!(pick(&rokus, "B").is_err());
    }

    #[test]
    fn test_assoc_ies_byte_identical_to_working_phone() {
        // Same layout as the assoc-request vendor IEs of an Android phone the Roku accepts (monitor capture),
        // with the phone's address and name replaced.
        let phone = concat!(
            "dd26",
            "506f9a09",   // P2P IE
            "0202002700", // P2P capability: device 0x27, group 0x00
            "0d1a00",
            "021122334455", // device info (len 26), P2P device address
            "0188",
            "000a0050f2040005",
            "00", // config methods, type 10-0050F204-5, no secondary types
            "10110005",
            "50686f6e65", // WPS device name "Phone"
            "dd0d",
            "506f9a0a",
            "00000601101c440032", // WFD IE: dev info = source, RTSP 7236, 50 Mbps
            "dd0b0000f022000104000000ed",
            "dd0b506f9a23000104010f010f", // extra vendor IEs, verbatim
        );
        assert_eq!(assoc_ies("02:11:22:33:44:55", "Phone").unwrap(), phone);
    }

    #[test]
    fn test_iface_mac_is_local_and_distinct() {
        assert_eq!(iface_mac("00:11:22:33:c4:55").unwrap(), "02:11:22:33:44:55");
    }

    #[test]
    fn test_parse_peer() {
        let info = parse_peer("4e:11:22:33:44:55\ndevice_name=Living Room\ninterface_addr=46:11:22:33:44:55\n");
        assert_eq!(
            (info["device_name"].as_str(), info["interface_addr"].as_str()),
            ("Living Room", "46:11:22:33:44:55")
        );
    }

    fn lan() -> Vec<Roku> {
        let r = |name: &str, wifi: &str| Roku {
            ip: "192.0.2.9".into(),
            name: name.into(),
            model: "R".into(),
            wifi_mac: wifi.into(),
            p2p_mac: p2p_mac_of(wifi).unwrap(),
        };
        vec![r("Living Room", "4c:50:dd:21:8b:c4"), r("Den", "a8:16:9d:d4:b8:c5")]
    }

    #[test]
    fn test_by_mac_takes_what_the_tv_shows() {
        let t = by_mac(" 4C-50-DD-21-8B-C4 ", "").unwrap();
        assert_eq!((t.wifi_mac.as_str(), t.p2p_mac.as_str()), ("4c:50:dd:21:8b:c4", "4e:50:dd:21:8b:c4"));
        assert_eq!((t.name.as_str(), t.ip.as_str()), ("Roku 4c:50:dd:21:8b:c4", ""));
        assert_eq!(by_mac("4e:50:dd:21:8b:c4", "TV").unwrap().p2p_mac, "4e:50:dd:21:8b:c4"); // P2P address given
        assert_eq!(by_mac("4c:50:dd:21:8b:c4", "TV").unwrap().name, "TV");
        assert_eq!(
            by_mac("TV.roku", "").unwrap_err(),
            "TV_MAC 'TV.roku' is not a MAC address (like 4c:50:dd:21:8b:c4)"
        );
    }

    #[test]
    fn test_resolve_off_the_lan_by_mac() {
        // the email of 2026-11-30: the TV is not on the LAN at all
        let t = resolve(&[], &[], "TV.roku", "00:11:22:33:44:55", false).unwrap();
        assert_eq!((t.name.as_str(), t.p2p_mac.as_str()), ("TV.roku", "02:11:22:33:44:55"));
        assert_eq!(
            resolve(&[], &[], "TV.roku", "", false).unwrap_err(),
            "target 'TV.roku' matched 0 LAN Rokus; have: []"
        );
        // a LAN TV picked by name wins over TV_MAC, but not over --mac
        assert_eq!(resolve(&lan(), &[], "Den", "00:11:22:33:44:55", false).unwrap().name, "Den");
        assert_eq!(resolve(&lan(), &[], "Den", "00:11:22:33:44:55", true).unwrap().p2p_mac, "02:11:22:33:44:55");
        // a MAC that is on the LAN after all: that Roku, with its IP
        let t = resolve(&lan(), &[], "", "4c:50:dd:21:8b:c4", true).unwrap();
        assert_eq!((t.name.as_str(), t.ip.as_str()), ("Living Room", "192.0.2.9"));
        assert!(resolve(&lan(), &[], "Den", "nonsense", true).is_err());
    }

    #[test]
    fn test_remembered_tv_is_found_by_name_off_the_lan() {
        let known = [KnownTv { name: "Bedroom".into(), wifi_mac: "10:59:32:aa:bb:cc".into() }];
        let t = resolve(&[], &known, "bedroom", "", false).unwrap();
        assert_eq!((t.ip.as_str(), t.p2p_mac.as_str()), ("", "12:59:32:aa:bb:cc"));
        // on the LAN under that name: the LAN Roku, not the remembered address
        let mut l = lan();
        l[1].name = "Bedroom".into();
        assert_eq!(resolve(&l, &known, "Bedroom", "", false).unwrap().ip, "192.0.2.9");
        // with TV_MAC set, a remembered name still means that TV
        let t = resolve(&[], &known, "Bedroom", "00:11:22:33:44:55", false).unwrap();
        assert_eq!(t.p2p_mac, "12:59:32:aa:bb:cc");
        // --mac asked for explicitly wins
        assert_eq!(resolve(&[], &known, "Bedroom", "00:11:22:33:44:55", true).unwrap().p2p_mac, "02:11:22:33:44:55");
        // unknown names still fail as before
        assert!(resolve(&[], &known, "Den", "", false).is_err());
    }

    #[test]
    fn test_listed_includes_remembered_tvs_not_on_the_lan() {
        let known = [
            KnownTv { name: "Bedroom".into(), wifi_mac: "10:59:32:aa:bb:cc".into() },
            KnownTv { name: "Living Room".into(), wifi_mac: "4c:50:dd:21:8b:c4".into() }, // on the LAN: not twice
        ];
        let l = listed(lan(), &known, "", "");
        assert_eq!(l.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Living Room", "Den", "Bedroom"]);
    }

    #[test]
    fn test_macs_no_device_has_are_refused() {
        assert_eq!(normalize_mac("4c:50:dd:21:8b:c4").as_deref(), Some("4c:50:dd:21:8b:c4"));
        assert_eq!(normalize_mac("00:00:00:00:00:00"), None);
        assert_eq!(normalize_mac("ff:ff:ff:ff:ff:ff"), None);
        assert_eq!(normalize_mac("4d:50:dd:21:8b:c4"), None, "group address");
        assert_eq!(normalize_mac("4c:50:dd:21:8b"), None);
        assert_eq!(normalize_mac("4c:50:dd:21:8b:zz"), None);
    }

    #[test]
    fn test_listed_adds_the_tv_mac_tv_once() {
        assert_eq!(listed(lan(), &[], "", "").len(), 2);
        assert_eq!(listed(lan(), &[], "nonsense", "").len(), 2);
        assert_eq!(listed(lan(), &[], "4C:50:DD:21:8B:C4", "x").len(), 2); // already on the LAN
        let l = listed(vec![], &[], "00:11:22:33:44:55", "Bedroom");
        assert_eq!((l.len(), l[0].name.as_str()), (1, "Bedroom"));
    }
}
