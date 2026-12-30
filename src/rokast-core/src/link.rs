//! Joining the TV's Wi-Fi Direct group: the part that talks to the two supplicants, iw, ip
//! and dhcpcd (see p2p.rs for the allowlist and playbooks/mirror-laptop-to-roku.md for why each step exists):
//!   1. NetworkManager's wpa_supplicant (p2p-dev-<wifi>, else <wifi>: ctrl.rs) finds the TV and sends a PBC provision discovery, which
//!      opens a WPS push-button window on the TV's always-on group.
//!   2. Our patched wpa_supplicant (scripts/build-supplicant) on our own P2P-client iface joins that group by WPS,
//!      with a phone-like P2P IE + WFD IE in the assoc request; the Roku only opens RTSP to sources joining so.
//!   3. dhcpcd on the group iface; the TV then connects to our :7236 within ~0.5 s.
//!
//! `Radio`'s provided methods are the real steps; tests override them.
use crate::joinlog::{JoinLog, KEEP};
use crate::p2p::{assoc_ies, iface_mac, parse_peer, Roku, CTRL, DEVICE_TYPE, OWN, WFD_SOURCE_IE};
use crate::stop::{self, Fail};
use crate::{ctrl, lan, paths, Env};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub type Peer = BTreeMap<String, String>;

const SH: Duration = Duration::from_secs(30);
const PEER_TIMEOUT: u64 = 30;
/// At most this many peers walked when looking one up by `P2P_PEER FIRST/NEXT-` (a busy building has dozens).
const PEER_WALK: usize = 64;
/// While the target's details are refused, `p2p_find` is restarted at most this often.
const REFIND: Duration = Duration::from_secs(5);
/// While the target is not listed, `p2p_find` is repeated this long after the last one, at most RESCAN_MAX times.
/// One `p2p_find` scans every channel once (about 3 s) and then only the social channels (1, 6, 11), so a TV whose
/// group is on another channel (5180 MHz, for example) and is missed by that one scan is never seen by it again.
const RESCAN: Duration = Duration::from_secs(8);
const RESCAN_MAX: u32 = 3;
/// How long a join gets before its log is read for scans the radio refused.
const SCAN_CHECK: Duration = Duration::from_secs(6);
/// What our supplicant logs when the driver is too busy to scan (issue #74: ath12k, the whole first attempt).
const SCAN_BUSY: &str = "Scan trigger failed: ret=-16";
/// Extra time for a join caught mid-way (2026-10-14: Living Room's WPS was ready only on the 2nd scan, ~15 s after
/// the push, and the 4-way handshake finished 0.2 s after the old deadline, on every attempt).
const JOIN_GRACE: Duration = Duration::from_secs(10);

/// wpa_supplicant states between "found the TV's group" and COMPLETED (connected).
pub fn joining(state: &str) -> bool {
    matches!(state, "AUTHENTICATING" | "ASSOCIATING" | "ASSOCIATED" | "4WAY_HANDSHAKE" | "GROUP_HANDSHAKE")
}

/// A found peer we can join: it has a group (interface) address, or at least names its group. The peer is picked by
/// its P2P address, which comes from the TV's own Wi-Fi MAC, so that is the identity; its Wi-Fi Direct name can differ
/// from its LAN name (2026-10-15: `43" onn. Roku TV` calls itself "onn Roku TV - SAL"), so the name is not checked.
/// GitHub issue #2 (Roku 55R6DX, Qualcomm ath11k): `interface_addr` stays 00:00:00:00:00:00 for the whole scan while
/// `oper_ssid` is known; the join then goes by that SSID (see `attempt`).
/// Roku Express 4K+ (2026-12-09, MediaTek MT7921): the group BSSID is the P2P device address itself, and
/// wpa_supplicant only records `interface_addr` when the two differ (p2p.c `p2p_add_device`), so it stays all zeros;
/// `oper_ssid` was missing too. The peer still says it is GO (`group_capab` bit 0), so that counts as ready and the
/// join goes by the device address (see `attempt`).
pub fn peer_ready(info: &Peer) -> bool {
    group_bssid(info).is_some() || peer_ssid(info).is_some() || is_group_owner(info)
}

/// The peer's group SSID, if it reported one. A hidden one can show as zero bytes, which wpa_supplicant prints as
/// `\x00` text; that names nothing (issue #27).
pub fn peer_ssid(info: &Peer) -> Option<&str> {
    info.get("oper_ssid").map(String::as_str).filter(|s| !s.replace("\\x00", "").trim().is_empty())
}

/// The peer reports itself as group owner (P2P Group Capability bit 0).
pub fn is_group_owner(info: &Peer) -> bool {
    info.get("group_capab")
        .and_then(|c| u8::from_str_radix(c.trim().trim_start_matches("0x"), 16).ok())
        .is_some_and(|c| c & 0x01 != 0)
}

/// The BSSID to run WPS against: the reported group address; else, for a GO that named neither address nor SSID,
/// its device address (the group BSSID equals it then); else `any`, narrowed by the SSID (issue #2).
pub fn wps_bssid(info: &Peer, p2p_mac: &str) -> String {
    match group_bssid(info) {
        Some(b) => b.to_string(),
        None if peer_ssid(info).is_none() && is_group_owner(info) => p2p_mac.trim().to_lowercase(),
        None => "any".into(),
    }
}

/// The peer's group BSSID, if it reported one.
pub fn group_bssid(info: &Peer) -> Option<&str> {
    info.get("interface_addr").map(String::as_str).filter(|a| !a.is_empty() && *a != "00:00:00:00:00:00")
}

/// A supplicant answer that is a refusal (FAIL, FAIL-<reason>, UNKNOWN COMMAND), not data.
pub fn refused(out: &str) -> bool {
    let t = out.trim();
    t == "FAIL" || t.starts_with("FAIL-") || t == "UNKNOWN COMMAND"
}

/// Most Roku devices named in the "not visible" error; the strongest signal first, since the user's own TV is usually
/// the nearest. Only Roku devices are named: the list is for spotting this TV under another address, and it ends up
/// in reports people paste publicly, so neighbours' other devices are only counted.
pub const SEEN_MAX: usize = 8;

/// A Roku by maker, or by name (some Roku sticks leave the manufacturer blank).
fn is_roku(p: &Peer) -> bool {
    ["manufacturer", "device_name"].iter().any(|k| p.get(*k).is_some_and(|v| v.to_lowercase().contains("roku")))
}

/// `aa:bb:..:ff 'Name', ... (+N more Roku devices; M other devices not listed)` from the peers a scan saw, or `none`.
pub fn seen_rokus(peers: &[(String, Option<Peer>)]) -> String {
    let level = |p: &Peer| p.get("level").and_then(|l| l.trim().parse::<i32>().ok()).unwrap_or(i32::MIN);
    let mut rokus: Vec<&(String, Option<Peer>)> =
        peers.iter().filter(|(_, p)| p.as_ref().is_some_and(is_roku)).collect();
    rokus.sort_by_key(|(_, p)| std::cmp::Reverse(p.as_ref().map_or(i32::MIN, level)));
    let others = peers.len() - rokus.len();
    let named: Vec<String> = rokus
        .iter()
        .take(SEEN_MAX)
        .map(|(a, p)| match p.as_ref().and_then(|p| p.get("device_name")) {
            Some(n) => format!("{a} {}", crate::pyfmt::repr(n)),
            None => a.clone(),
        })
        .collect();
    let mut notes = Vec::new();
    if rokus.len() > SEEN_MAX {
        notes.push(format!("+{} more Roku devices", rokus.len() - SEEN_MAX));
    }
    if others > 0 {
        notes.push(format!("{others} other devices not listed"));
    }
    match (named.is_empty(), notes.is_empty()) {
        (true, true) => "none".into(),
        (true, false) => format!("no Roku devices ({})", notes.join("; ")),
        (false, true) => named.join(", "),
        (false, false) => format!("{} ({})", named.join(", "), notes.join("; ")),
    }
}

/// Why the target never became joinable within `t` seconds, from what the scan saw last.
/// Only the "not listed" case says "not visible over Wi-Fi Direct" (`stuck_wfd_hint` keys on it): in the other two
/// the TV is advertising, so a TV restart is not the answer.
pub fn not_found(name: &str, mac: &str, t: u64, refusal: Option<&str>, unready: Option<&Peer>, seen: &str) -> String {
    if let Some(e) = refusal.filter(|_| unready.is_none()) {
        return format!(
            "{name} is listed as a Wi-Fi Direct peer, but wpa_supplicant refused its details for {t}s: {e} \
             (run `rokast doctor --report` and add it to GitHub issue #2)"
        );
    }
    if let Some(p) = unready {
        let addr = p.get("interface_addr").map_or("none", String::as_str);
        return format!(
            "{name} found over Wi-Fi Direct ({mac}) but it named no group to join in {t}s \
             (interface_addr={addr}, no oper_ssid): is screen mirroring enabled on the TV?"
        );
    }
    format!(
        "{name} not visible over Wi-Fi Direct in {t}s (looked for {mac}; peers seen: {seen}; \
         if one of them is this TV under another address, set that address as TV_MAC)"
    )
}

/// Our group iface: `p2p-<wifi>-mir`, cut to the 15-character netdev limit.
pub fn group_iface_of(wifi: &str) -> String {
    format!("p2p-{wifi}-mir").chars().take(15).collect()
}

/// The TV's power mode and foreground app over ECP, for join-failure evidence ({} if it does not answer).
pub fn tv_state(ip: &str) -> Map<String, Value> {
    let mut st = Map::new();
    if let Some(t) = lan::ecp_get(ip, "device-info") {
        let v = lan::tag(&t, "power-mode");
        st.insert("power_mode".into(), json!(if t.contains("<power-mode>") { v } else { "?".into() }));
    }
    if let Some(t) = lan::ecp_get(ip, "active-app") {
        let app = t.find("<app").and_then(|i| {
            let rest = &t[i..];
            let body = &rest[rest.find('>')? + 1..];
            Some(body[..body.find("</app>")?].to_string())
        });
        st.insert("app".into(), json!(app.unwrap_or_else(|| "?".into())));
    }
    st
}

/// Write `data` to `path` as root (our supplicant's config, or a debugfs EDID file). One helper process
/// serves every write in the session; see privops.
pub fn sudo_write(path: &str, data: impl AsRef<[u8]>, env: &Env) -> Result<(), String> {
    crate::privops::run_write(path, data.as_ref(), env)
}

pub trait Radio {
    fn env(&self) -> &Env;
    fn root(&self) -> PathBuf;

    fn sh(&mut self, argv: &[&str], check: bool, timeout: Duration) -> Result<String, String> {
        lan::sh_t(argv, check, timeout, self.env())
    }

    /// wpa_cli on NetworkManager's supplicant.
    fn wpa(&mut self, dev: &str, args: &[&str], check: bool) -> Result<String, String> {
        let mut a = vec!["sudo", "wpa_cli", "-p", CTRL, "-i", dev];
        a.extend(args);
        self.sh(&a, check, SH)
    }

    /// wpa_cli on our patched supplicant.
    fn own(&mut self, iface: &str, args: &[&str], check: bool) -> Result<String, String> {
        let ctrl = format!("{OWN}/ctrl");
        let mut a = vec!["sudo", "wpa_cli", "-p", &ctrl, "-i", iface];
        a.extend(args);
        self.sh(&a, check, SH)
    }

    fn own_log(&mut self) -> String {
        self.sh(&["sudo", "cat", &format!("{OWN}/supplicant.log")], false, SH).unwrap_or_default()
    }

    fn group_iface(&mut self, dev: &str) -> Result<String, String> {
        Ok(group_iface_of(&ctrl::wifi_behind(self.env(), dev)?))
    }

    fn tv_state(&mut self, ip: &str) -> Map<String, Value> {
        tv_state(ip)
    }

    /// Advertise as a WFD source on NM's supplicant (carried in our provision discovery request).
    fn set_wfd(&mut self, dev: &str, name: &str) -> Result<(), String> {
        self.wpa(dev, &["set", "device_name", name], true)?;
        self.wpa(dev, &["set", "wifi_display", "1"], true)?;
        self.wpa(dev, &["wfd_subelem_set", "0", WFD_SOURCE_IE], true)?;
        self.wpa(dev, &["set", "device_type", DEVICE_TYPE], true)?;
        Ok(())
    }

    /// How long `find_peer` scans for the target (tests shorten it).
    fn peer_timeout(&self) -> Duration {
        Duration::from_secs(PEER_TIMEOUT)
    }

    /// How long one `p2p_find` gets to list the target before the next one (tests shorten it).
    fn rescan_after(&self) -> Duration {
        RESCAN
    }

    /// The supplicant's `p2p_peer` details for `mac`. wpa_cli prints the supplicant's answer and exits 0 even when
    /// it is FAIL (wpa_cli.c `_wpa_ctrl_command`), so a refusal is caught from the text, not the exit code
    /// (GitHub issue #2 follow-up: FAIL read as "no details" and the join timed out as "not visible").
    /// When asking by address is refused, the peer is looked up the way `p2p_peers` lists it (`P2P_PEER FIRST`,
    /// then `NEXT-<addr>`), which is the walk that just showed it. Err names the command, interface and answer.
    fn peer_info(&mut self, dev: &str, mac: &str) -> Result<Peer, String> {
        let out = self.wpa(dev, &["p2p_peer", mac], true)?;
        if !refused(&out) {
            return Ok(parse_peer(&out));
        }
        let mut cursor = "FIRST".to_string();
        for _ in 0..PEER_WALK {
            let next = self.wpa(dev, &["p2p_peer", &cursor], false).unwrap_or_default();
            let addr = next.lines().next().unwrap_or_default().trim().to_lowercase();
            if refused(&next) || addr.is_empty() {
                break;
            }
            if addr == mac {
                return Ok(parse_peer(&next));
            }
            cursor = format!("NEXT-{addr}");
        }
        Err(format!("wpa_cli -p {CTRL} -i {dev} p2p_peer {mac} -> {}", out.trim()))
    }

    /// Wait until the allowlisted target is visible as a P2P peer with a group address; its peer info.
    /// On timeout the error says which step never got there: not listed, listed but its details refused, or found
    /// without a group.
    /// While the target is not listed the full scan is repeated (see RESCAN), within the same timeout.
    fn find_peer(&mut self, dev: &str, target: &Roku) -> Result<Peer, Fail> {
        let mac = target.p2p_mac.trim().to_lowercase(); // p2p_peers prints lowercase
        self.wpa(dev, &["p2p_find"], true)?;
        let (t0, limit) = (Instant::now(), self.peer_timeout());
        let (rescan, mut rescans) = (self.rescan_after(), 0);
        let (mut refusal, mut unready, mut seen) = (None::<String>, None::<Peer>, Vec::<String>::new());
        let mut refind = t0;
        // Ok(None): timed out, explained below from what was seen
        let mut look = || -> Result<Option<Peer>, Fail> {
            loop {
                let peers = self.wpa(dev, &["p2p_peers"], false)?.to_lowercase(); // empty list -> rc 255
                seen = peers.split_whitespace().filter(|p| !refused(p)).map(String::from).collect();
                if seen.contains(&mac) {
                    match self.peer_info(dev, &mac) {
                        Ok(info) if peer_ready(&info) => return Ok(Some(info)),
                        Ok(info) => unready = Some(info),
                        Err(e) => {
                            refusal = Some(e);
                            if refind.elapsed() >= REFIND {
                                let _ = self.wpa(dev, &["p2p_find"], false); // the entry may have aged out
                                refind = Instant::now();
                            }
                        }
                    }
                }
                if t0.elapsed() >= limit {
                    return Ok(None);
                }
                if !seen.contains(&mac) && rescans < RESCAN_MAX && refind.elapsed() >= rescan {
                    rescans += 1;
                    // not eprintln!, which panics on a closed terminal: that would skip the teardown
                    let _ = writeln!(
                        std::io::stderr(),
                        "p2p: {} not listed after {}s, full scan again ({rescans}/{RESCAN_MAX})",
                        target.name,
                        t0.elapsed().as_secs()
                    );
                    let _ = self.wpa(dev, &["p2p_find"], false);
                    refind = Instant::now();
                }
                stop::sleep(Duration::from_secs(1))?;
            }
        };
        let res = look();
        let res = match res {
            Ok(Some(info)) => Ok(info),
            Ok(None) => {
                let info: Vec<(String, Option<Peer>)> =
                    seen.iter().take(PEER_WALK).map(|p| (p.clone(), self.peer_details(dev, p))).collect();
                let rokus = seen_rokus(&info);
                Err(not_found(&target.name, &mac, limit.as_secs(), refusal.as_deref(), unready.as_ref(), &rokus).into())
            }
            Err(e) => Err(e),
        };
        let _ = self.wpa(dev, &["p2p_stop_find"], false);
        res
    }

    /// A seen peer's details for the "not visible" error; None if the supplicant refuses them.
    fn peer_details(&mut self, dev: &str, addr: &str) -> Option<Peer> {
        let out = self.wpa(dev, &["p2p_peer", addr], false).ok()?;
        (!refused(&out)).then(|| parse_peer(&out))
    }

    /// Our P2P-client iface and the patched supplicant on it.
    fn start_own(&mut self, dev: &str, iface: &str, mac: &str) -> Result<(), Fail> {
        let sup = paths::find_supplicant(self.env(), &self.root(), paths::is_executable)
            .ok_or("patched wpa_supplicant missing: run scripts/build-supplicant")?;
        let wifi = ctrl::wifi_behind(self.env(), dev)?;
        self.sh(&["sudo", "iw", "dev", &wifi, "interface", "add", iface, "type", "__p2pcl"], true, SH)?;
        self.sh(&["sudo", "iw", "dev", iface, "set", "type", "__p2pcl"], true, SH)?; // `interface add` alone: managed
        self.sh(&["sudo", "ip", "link", "set", iface, "address", mac], true, SH)?;
        self.sh(&["nmcli", "device", "set", iface, "managed", "no"], false, SH)?;
        self.sh(&["sudo", "ip", "link", "set", iface, "up"], true, SH)?;
        self.sh(&["sudo", "rm", "-rf", OWN], true, SH)?;
        self.sh(&["sudo", "mkdir", "-p", "-m", "0700", OWN], true, SH)?;
        let conf = format!("{OWN}/wpa.conf");
        sudo_write(&conf, crate::privops::own_wpa_conf(), self.env())?;
        let (log, pid, sup) =
            (format!("{OWN}/supplicant.log"), format!("{OWN}/pid"), sup.to_string_lossy().into_owned());
        // WPA_FORCE_P2P_GROUP: patched behaviour, keep the iface in P2P-client mode at association
        let argv = ["sudo", "env", "WPA_FORCE_P2P_GROUP=1", &sup, "-B", "-K", "-d", "-t", "-D", "nl80211", "-i", iface];
        let mut argv = argv.to_vec();
        argv.extend(["-c", &conf, "-f", &log, "-P", &pid]);
        self.sh(&argv, true, SH)?;
        let t0 = Instant::now();
        while !self.own(iface, &["status"], false)?.contains("wpa_state") {
            if t0.elapsed() > Duration::from_secs(5) {
                return Err(format!("patched wpa_supplicant did not start (log: sudo cat {log})").into());
            }
            stop::sleep(Duration::from_millis(200))?;
        }
        Ok(())
    }

    fn wait_state(&mut self, iface: &str, want: &str, timeout: Duration) -> Result<bool, Fail> {
        let t0 = Instant::now();
        loop {
            let st = parse_peer(&self.own(iface, &["status"], false)?).get("wpa_state").cloned().unwrap_or_default();
            if st == want {
                return Ok(true);
            }
            // past the deadline: a join already associating gets JOIN_GRACE more, not torn down mid-handshake
            let limit = if joining(&st) { timeout + JOIN_GRACE } else { timeout };
            if t0.elapsed() >= limit {
                return Ok(false);
            }
            stop::sleep(Duration::from_millis(500))?;
        }
    }

    /// Stop our supplicant and remove every P2P group netdev. The chip allows ONE P2P-client/GO iface.
    fn disconnect(&mut self, dev: &str, iface: Option<&str>) {
        if let Some(iface) = iface.map(String::from).or_else(|| self.group_iface(dev).ok()) {
            let _ = self.own(&iface, &["terminate"], false);
            let pid = self.sh(&["sudo", "cat", &format!("{OWN}/pid")], false, SH).unwrap_or_default();
            if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) {
                let _ = self.sh(&["sudo", "kill", &pid], false, SH);
            }
            let _ = self.sh(&["sudo", "dhcpcd", "-x", &iface], false, Duration::from_secs(10));
        }
        // the Wi-Fi name, not what is left of `dev`: that may be cut short (issue #3)
        let listing = self.sh(&["sudo", "ls", CTRL], false, SH).unwrap_or_default();
        let prefix = format!("Interface p2p-{}-", ctrl::wifi_of(&listing, dev));
        let listing = self.sh(&["iw", "dev"], false, SH).unwrap_or_default();
        for line in listing.lines().map(str::trim).filter(|l| l.starts_with(&prefix)) {
            let name = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            let _ = self.wpa(dev, &["p2p_group_remove", &name], false);
            let _ = self.sh(&["sudo", "dhcpcd", "-x", &name], false, Duration::from_secs(10));
            let _ = self.sh(&["sudo", "iw", "dev", &name, "del"], false, SH);
        }
    }
}

/// The real radio: wpa_cli, iw, ip, dhcpcd through the privileged helper (one authentication per process).
pub struct Wpa {
    pub env: Env,
    pub root: PathBuf,
}

impl Radio for Wpa {
    fn env(&self) -> &Env {
        &self.env
    }

    fn root(&self) -> PathBuf {
        self.root.clone()
    }
}

/// Make the WPS scan probe for the TV's group by name. Its beacons carry an empty SSID, which wpa_supplicant skips
/// ("SSID not known"); only a probe response names it, and a wildcard probe is not always answered (the cause of the
/// first-join-after-idle failures: link_tests.rs, playbooks/mirror-laptop-to-roku.md).
fn probe_for(r: &mut dyn Radio, iface: &str, ssid: &str) -> Result<(), String> {
    let nets = r.own(iface, &["list_networks"], true)?; // the network wps_pbc just added is the last
    let nid = nets.lines().last().and_then(|l| l.split('\t').next()).unwrap_or("0").to_string();
    r.own(iface, &["set_network", &nid, "ssid", &crate::paths::hex(ssid.as_bytes())], true)?;
    r.own(iface, &["set_network", &nid, "scan_ssid", "1"], true)?;
    Ok(())
}

/// What a failed attempt left behind, read before the next attempt wipes it (see joinlog.rs).
fn evidence(
    r: &mut dyn Radio,
    dev: &str,
    iface: &str,
    target: &Roku,
    a: &mut Map<String, Value>,
    since: f64,
) -> String {
    a.insert("own_status".into(), json!(parse_peer(&r.own(iface, &["status"], false).unwrap_or_default())));
    a.insert("dev_status".into(), json!(parse_peer(&r.wpa(dev, &["status"], false).unwrap_or_default())));
    let after = r.wpa(dev, &["p2p_peer", &target.p2p_mac], false).unwrap_or_default();
    // a refusal is kept as the text itself: {} would read as "answered, no fields"
    a.insert("peer_after".into(), if refused(&after) { json!(after.trim()) } else { json!(parse_peer(&after)) });
    fresh(r.own_log(), since)
}

fn epoch() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// The supplicant log if this attempt wrote it (its lines start with an epoch time). An attempt that failed before
/// our supplicant started (e.g. the TV was not visible) would otherwise keep an older session's log.
pub fn fresh(log: String, since: f64) -> String {
    let first = log.split(':').next().and_then(|t| t.trim().parse::<f64>().ok());
    match first {
        Some(t) if t < since - 1.0 => {
            "(no supplicant log from this attempt: it failed before our supplicant started)\n".into()
        }
        _ => log,
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    r: &mut dyn Radio,
    dev: &str,
    iface: &str,
    target: &Roku,
    name: &str,
    timeout: Duration,
    log: &JoinLog,
    a: &mut Map<String, Value>,
) -> Result<bool, Fail> {
    r.disconnect(dev, Some(iface));
    r.set_wfd(dev, name)?;
    let peer = r.find_peer(dev, target)?;
    a.insert("peer".into(), json!(peer));
    a.insert("peer_found".into(), json!(log.t()));
    let status = parse_peer(&r.wpa(dev, &["status"], true)?);
    let dev_addr = status.get("p2p_device_address").ok_or("wpa_cli status: no p2p_device_address")?;
    let mac = iface_mac(dev_addr).ok_or_else(|| format!("bad p2p_device_address {dev_addr}"))?;
    r.start_own(dev, iface, &mac)?;
    let ies = assoc_ies(dev_addr, name).ok_or_else(|| format!("bad p2p_device_address {dev_addr}"))?;
    r.own(iface, &["vendor_elem_add", "13", &ies], true)?; // 13 = P2P assoc request
    let _ = r.wpa(dev, &["p2p_prov_disc", &target.p2p_mac, "pbc", "join"], false); // opens the TV's PBC window
                                                                                   // no group address (issue #2): WPS for any BSS, narrowed to the TV's group by its SSID just below
    let bssid = wps_bssid(&peer, &target.p2p_mac);
    a.insert("wps_bssid".into(), json!(bssid));
    r.own(iface, &["wps_pbc", &bssid], true)?;
    if let Some(ssid) = peer_ssid(&peer) {
        probe_for(r, iface, ssid)?;
    }
    a.insert("pbc".into(), json!(log.t()));
    let t0 = Instant::now();
    if r.wait_state(iface, "COMPLETED", timeout.min(SCAN_CHECK))? {
        return Ok(true);
    }
    // only then, so a join that works is left alone: whatever discovery still runs on the P2P device is stopped
    if r.own_log().contains(SCAN_BUSY) {
        let _ = writeln!(std::io::stderr(), "p2p: the radio is too busy to scan, stopping discovery");
        let _ = r.wpa(dev, &["p2p_stop_find"], false);
    }
    r.wait_state(iface, "COMPLETED", timeout.saturating_sub(t0.elapsed()))
}

fn details(label: &str, at: Option<PathBuf>) -> String {
    at.map(|d| format!(" ({label}: {})", d.display())).unwrap_or_default()
}

/// When "not visible over Wi-Fi Direct" happens while the TV answers ECP as PowerOn, its Wi-Fi Direct radio has
/// wedged, not just missed a scan (seen repeatedly: 2026-10-13, 2026-10-15, 2026-10-17 — Living Room, up for days).
/// Standby (ECP power off/on) does not clear it, only a real restart does, so say that instead of "retrying".
fn stuck_wfd_hint(name: &str, err: &str, after: &Map<String, Value>) -> Option<String> {
    if !err.contains("not visible over Wi-Fi Direct") {
        return None;
    }
    if after.get("power_mode").and_then(Value::as_str) != Some("PowerOn") {
        return None;
    }
    Some(format!(
        "{name} is on and reachable, but its Wi-Fi Direct isn't advertising — this needs a TV restart \
         (Settings > System > Power > System restart, or unplug 30s), not a retry"
    ))
}

/// Wi-Fi power saving on the group iface can stall the stream for seconds (GitHub issue #60). The iface is new each
/// session, so it is turned off after each join. A driver that refuses is no reason to stop.
fn power_save_off(r: &mut dyn Radio, iface: &str, say: &dyn Fn(&str)) {
    match r.sh(&["sudo", "iw", "dev", iface, "set", "power_save", "off"], true, SH) {
        Ok(_) => say(&format!("p2p: Wi-Fi power saving off on {iface}")),
        Err(e) => say(&format!("note: could not turn off Wi-Fi power saving on {iface}: {e}")),
    }
}

/// Join the TV's Wi-Fi Direct group with the patched supplicant; the group iface (no IP yet).
///
/// Says "p2p: joined on attempt N/T" (tests/live_join_soak.sh reads it). Any failed attempt is kept as evidence in
/// joinlog::failures_dir(); the error or the join line says where.
#[allow(clippy::too_many_arguments)]
pub fn connect(
    r: &mut dyn Radio,
    dev: &str,
    target: &Roku,
    name: &str,
    tries: u32,
    timeout: Duration,
    say: &dyn Fn(&str),
) -> Result<String, Fail> {
    let iface = r.group_iface(dev)?;
    let env = r.env().clone();
    let tmap = serde_json::to_value(target).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
    let mut log = JoinLog::new(&tmap);
    log.tv.insert("before".into(), json!(r.tv_state(&target.ip)));
    for n in 1..=tries {
        let mut a = Map::new();
        let since = epoch();
        a.insert("start".into(), json!(log.t()));
        match attempt(r, dev, &iface, target, name, timeout, &log, &mut a) {
            Ok(true) => {
                if n > 1 {
                    let l = r.own_log();
                    log.joined(&a, &l);
                }
                let at = log.save(&format!("joined on attempt {n}"), &env, None, KEEP);
                say(&format!("p2p: joined on attempt {n}/{tries}{}", details("failed attempts", at)));
                power_save_off(r, &iface, say);
                return Ok(iface);
            }
            Ok(false) => {}
            Err(Fail::Stop) => return Err(Fail::Stop),
            Err(Fail::Err(e)) => {
                a.insert("error".into(), json!(e));
                let l = evidence(r, dev, &iface, target, &mut a, since);
                log.failed(&a, &l);
                r.disconnect(dev, Some(&iface));
                let after = r.tv_state(&target.ip);
                log.tv.insert("after".into(), json!(after.clone()));
                let at = log.save(&format!("error on attempt {n}: {e}"), &env, None, KEEP);
                let msg = stuck_wfd_hint(&target.name, &e, &after).unwrap_or(e);
                return Err(format!("{msg}{}", details("details", at)).into());
            }
        }
        let l = evidence(r, dev, &iface, target, &mut a, since);
        log.failed(&a, &l);
        say(&format!("p2p: join attempt {n}/{tries} failed, retrying"));
    }
    r.disconnect(dev, Some(&iface));
    log.tv.insert("after".into(), json!(r.tv_state(&target.ip)));
    let at = log.save("failed", &env, None, KEEP);
    let why = "could not join the TV's Wi-Fi Direct group (Settings>System>Screen mirroring = Prompt/Always allow?)";
    Err(format!("{why}{}", details("details", at)).into())
}

/// Get a lease from the TV (GO). No default route, no DNS changes. Our IP.
pub fn dhcp(iface: &str, timeout: u64, env: &Env) -> Result<String, String> {
    lan::sh(&["sudo", "ip", "addr", "flush", "dev", iface], true, env)?;
    let t = timeout.to_string();
    let argv = ["sudo", "dhcpcd", "-4", "-1", "-t", &t, "--nogateway", "--noipv4ll", "--nohook", "resolv.conf", iface];
    lan::sh_t(&argv, true, Duration::from_secs(timeout + 10), env)?;
    let out = lan::sh(&["ip", "-4", "-o", "addr", "show", "dev", iface], true, env)?;
    let addr = out.split_once("inet ").and_then(|(_, r)| r.split_once('/')).map(|(a, _)| a.to_string());
    addr.filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok()).ok_or_else(|| format!("no DHCP lease on {iface}"))
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
