//! Join-failure evidence: what `connect` keeps, where, and how many.
use super::*;
use crate::joinlog::{latest, summary_of};
use std::cell::RefCell;

/// Stands in for both supplicants: each attempt 'joins' only if its number is in `joins_on`.
struct FakeRadio {
    env: Env,
    joins_on: Vec<u32>,
    peer_error: Option<String>,
    attempt: u32,
    own_calls: RefCell<Vec<Vec<String>>>,
    power_on: bool,
    no_bssid: bool,
    sh_calls: Vec<String>,
    refuses_power_save: bool,
    scan_busy: bool,
    stop_finds: u32,
}

impl FakeRadio {
    fn new(cache: &std::path::Path, joins_on: &[u32], peer_error: Option<&str>) -> Self {
        let env: Env = [("XDG_CACHE_HOME".to_string(), cache.to_string_lossy().into_owned())].into();
        FakeRadio {
            env,
            joins_on: joins_on.to_vec(),
            peer_error: peer_error.map(String::from),
            attempt: 0,
            own_calls: RefCell::new(vec![]),
            power_on: false,
            no_bssid: false,
            sh_calls: vec![],
            refuses_power_save: false,
            scan_busy: false,
            stop_finds: 0,
        }
    }
}

impl Radio for FakeRadio {
    fn env(&self) -> &Env {
        &self.env
    }
    fn root(&self) -> PathBuf {
        PathBuf::new()
    }
    fn sh(&mut self, argv: &[&str], _: bool, _: Duration) -> Result<String, String> {
        self.sh_calls.push(argv.join(" "));
        if self.refuses_power_save && argv.contains(&"power_save") {
            return Err("command failed: Operation not supported (-95)".into());
        }
        if self.scan_busy && argv.contains(&"cat") {
            return Ok("nl80211: Scan trigger failed: ret=-16 (Device or resource busy)".into());
        }
        Ok(format!("supplicant log {}", self.attempt))
    }
    fn wpa(&mut self, _: &str, args: &[&str], _: bool) -> Result<String, String> {
        self.stop_finds += u32::from(args[0] == "p2p_stop_find");
        Ok(if args[0] == "status" { "p2p_device_address=11:22:33:44:55:66\nwpa_state=DISCONNECTED" } else { "age=3" }
            .into())
    }
    fn own(&mut self, _: &str, args: &[&str], _: bool) -> Result<String, String> {
        self.own_calls.borrow_mut().push(args.iter().map(|s| s.to_string()).collect());
        Ok(match args[0] {
            "list_networks" => "network id / ssid / bssid / flags\n0\tany\taa:bb:cc:dd:ee:fe\t[CURRENT]",
            "status" => "wpa_state=SCANNING",
            _ => "OK",
        }
        .into())
    }
    fn group_iface(&mut self, _: &str) -> Result<String, String> {
        Ok("p2p-wlo1-mir".into())
    }
    fn tv_state(&mut self, _: &str) -> Map<String, Value> {
        let mode = if self.power_on { "PowerOn" } else { "DisplayOff" };
        json!({"power_mode": mode}).as_object().cloned().unwrap()
    }
    fn set_wfd(&mut self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn find_peer(&mut self, _: &str, _: &Roku) -> Result<Peer, Fail> {
        self.attempt += 1;
        if let Some(e) = &self.peer_error {
            return Err(e.clone().into());
        }
        let addr = if self.no_bssid { "00:00:00:00:00:00" } else { "aa:bb:cc:dd:ee:fe" };
        let p = [("interface_addr", addr), ("listen_freq", "2437"), ("oper_ssid", "DIRECT-roku-XGF-A0FA2A")];
        Ok(p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }
    fn start_own(&mut self, _: &str, _: &str, _: &str) -> Result<(), Fail> {
        Ok(())
    }
    fn wait_state(&mut self, _: &str, _: &str, _: Duration) -> Result<bool, Fail> {
        Ok(self.joins_on.contains(&self.attempt))
    }
    fn disconnect(&mut self, _: &str, _: Option<&str>) {}
}

fn target() -> Roku {
    Roku {
        name: "Living Room".into(),
        ip: "192.0.2.9".into(),
        model: "R".into(),
        wifi_mac: String::new(),
        p2p_mac: "aa:bb:cc:dd:ee:ff".into(),
    }
}

/// (iface, what it said, error)
fn run(r: &mut FakeRadio) -> (Option<String>, String, Option<String>) {
    let out = RefCell::new(String::new());
    let say = |m: &str| out.borrow_mut().push_str(&format!("{m}\n"));
    let res = connect(r, "p2p-dev-wlo1", &target(), "Laptop", 4, Duration::from_secs(15), &say);
    let out = out.into_inner();
    match res {
        Ok(i) => (Some(i), out, None),
        Err(Fail::Err(e)) => (None, out, Some(e)),
        Err(Fail::Stop) => panic!("not stopped"),
    }
}

#[test]
fn test_all_attempts_fail_keeps_every_attempt() {
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[], None);
    let (iface, _, err) = run(&mut r);
    assert_eq!(iface, None);
    let d = latest(&r.env).unwrap();
    assert!(err.unwrap().contains(&format!("(details: {})", d.display())));
    let s = summary_of(&d).unwrap();
    assert_eq!(s["result"], "failed");
    let n: Vec<i64> = s["attempts"].as_array().unwrap().iter().map(|a| a["attempt"].as_i64().unwrap()).collect();
    assert_eq!(n, [1, 2, 3, 4]);
    assert_eq!(s["attempts"][0]["own_status"], json!({"wpa_state": "SCANNING"}));
    assert_eq!(s["attempts"][0]["peer"]["listen_freq"], "2437");
    assert_eq!(s["tv"], json!({"before": {"power_mode": "DisplayOff"}, "after": {"power_mode": "DisplayOff"}}));
    assert_eq!(s["target"]["name"], "Living Room");
    for n in 1..=4 {
        // each attempt's own log, not the last one four times
        assert_eq!(std::fs::read_to_string(d.join(format!("attempt-{n}.log"))).unwrap(), format!("supplicant log {n}"));
    }
}

#[test]
fn test_join_after_a_retry_is_kept_too() {
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[2], None);
    let (iface, out, _) = run(&mut r);
    assert_eq!(iface.as_deref(), Some("p2p-wlo1-mir"));
    let d = latest(&r.env).unwrap();
    assert!(out.contains(&format!("p2p: joined on attempt 2/4 (failed attempts: {})", d.display())), "{out}");
    let s = summary_of(&d).unwrap();
    assert_eq!(s["result"], "joined on attempt 2");
    let failed: Vec<bool> = s["attempts"].as_array().unwrap().iter().map(|a| a.get("failed_at").is_some()).collect();
    assert_eq!(failed, [true, false]); // the join is kept to compare
    let mut files: Vec<String> =
        std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    files.sort();
    assert_eq!(files, ["attempt-1.log", "attempt-2.log", "summary.json"]);
}

#[test]
fn test_first_try_join_keeps_nothing() {
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[1], None);
    let (iface, out, _) = run(&mut r);
    assert_eq!(iface.as_deref(), Some("p2p-wlo1-mir"));
    assert!(out.contains("p2p: joined on attempt 1/4\n"));
    assert_eq!(latest(&r.env), None);
}

#[test]
fn test_tv_not_visible_is_kept_with_its_error() {
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[], Some("Living Room not visible over Wi-Fi Direct in 30s"));
    let (_, _, err) = run(&mut r);
    let d = latest(&r.env).unwrap();
    assert_eq!(err.unwrap(), format!("Living Room not visible over Wi-Fi Direct in 30s (details: {})", d.display()));
    let s = summary_of(&d).unwrap();
    assert_eq!(s["result"], "error on attempt 1: Living Room not visible over Wi-Fi Direct in 30s");
}

#[test]
fn test_tv_not_visible_but_powered_on_hints_at_a_restart() {
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[], Some("Living Room not visible over Wi-Fi Direct in 30s"));
    r.power_on = true;
    let (_, _, err) = run(&mut r);
    let d = latest(&r.env).unwrap();
    assert_eq!(
        err.unwrap(),
        format!(
            "Living Room is on and reachable, but its Wi-Fi Direct isn't advertising — this needs a TV restart \
             (Settings > System > Power > System restart, or unplug 30s), not a retry (details: {})",
            d.display()
        )
    );
    // the raw diagnostic is still what's kept on disk, for comparing against future occurrences
    let s = summary_of(&d).unwrap();
    assert_eq!(s["result"], "error on attempt 1: Living Room not visible over Wi-Fi Direct in 30s");
}

#[test]
fn power_saving_is_turned_off_after_the_join() {
    const OFF: &str = "sudo iw dev p2p-wlo1-mir set power_save off";
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[1], None);
    let (_, out, _) = run(&mut r);
    assert_eq!(r.sh_calls.iter().filter(|c| *c == OFF).count(), 1);
    assert!(out.contains("p2p: Wi-Fi power saving off on p2p-wlo1-mir\n"), "{out}");
    // a driver that refuses: said, and the join stands
    let mut r = FakeRadio::new(t.path(), &[1], None);
    r.refuses_power_save = true;
    let (iface, out, err) = run(&mut r);
    assert_eq!((iface.as_deref(), err), (Some("p2p-wlo1-mir"), None));
    assert!(out.contains("note: could not turn off Wi-Fi power saving"), "{out}");
    // no join: nothing to set
    let mut r = FakeRadio::new(t.path(), &[], None);
    run(&mut r);
    assert!(!r.sh_calls.iter().any(|c| c == OFF));
}

#[test]
fn test_probes_for_the_tv_by_name() {
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[1], None);
    run(&mut r);
    let calls = r.own_calls.into_inner();
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let ssid = crate::paths::hex(b"DIRECT-roku-XGF-A0FA2A");
    let i = |a: &[&str]| calls.iter().position(|c| *c == v(a)).unwrap_or_else(|| panic!("no {a:?} in {calls:?}"));
    i(&["set_network", "0", "ssid", &ssid]);
    assert!(i(&["wps_pbc", "aa:bb:cc:dd:ee:fe"]) < i(&["set_network", "0", "scan_ssid", "1"]));
}

#[test]
fn group_iface_name_fits_a_netdev() {
    assert_eq!(group_iface_of("wlo1"), "p2p-wlo1-mir");
    assert_eq!(group_iface_of("wlp0s20f3"), "p2p-wlp0s20f3-m");
    // driven through the station socket: the control name is the Wi-Fi name, no listing needed (issue #27)
    let mut r = Wpa { env: Env::new(), root: PathBuf::new() };
    assert_eq!(r.group_iface("wlp3s0").unwrap(), "p2p-wlp3s0-mir");
}

#[test]
fn mid_join_states_get_grace() {
    for s in ["AUTHENTICATING", "ASSOCIATING", "ASSOCIATED", "4WAY_HANDSHAKE", "GROUP_HANDSHAKE"] {
        assert!(joining(s), "{s}");
    }
    for s in ["SCANNING", "DISCONNECTED", "INACTIVE", "COMPLETED", ""] {
        assert!(!joining(s), "{s}");
    }
}

#[test]
fn peer_ready_needs_a_group_address_not_the_lan_name() {
    let tv = parse_peer("4e:50:dd:21:8b:c4\ndevice_name=onn Roku TV - SAL\ninterface_addr=46:50:dd:21:8b:c4\n");
    assert!(peer_ready(&tv)); // LAN name: 43" onn. Roku TV
    let no_group = parse_peer("4e:50:dd:21:8b:c4\ndevice_name=x\ninterface_addr=00:00:00:00:00:00\n");
    assert!(!peer_ready(&no_group));
    assert!(!peer_ready(&parse_peer("4e:50:dd:21:8b:c4\n")));
}

#[test]
fn an_older_sessions_supplicant_log_is_not_kept() {
    let old = "1791944034.094705: wpa_supplicant v2.11\n".to_string();
    assert!(fresh(old.clone(), 1792000000.0).starts_with("(no supplicant log"));
    assert_eq!(fresh(old.clone(), 1791944030.0), old);
    assert_eq!(fresh("supplicant log 1".into(), 1792000000.0), "supplicant log 1");
    // no time: kept
}

#[test]
fn test_peer_without_a_group_address_is_joined_by_its_ssid() {
    // GitHub issue #2 (Roku 55R6DX, Qualcomm ath11k): interface_addr stays all zeros, oper_ssid is known
    let t = tempfile::tempdir().unwrap();
    let mut r = FakeRadio::new(t.path(), &[1], None);
    r.no_bssid = true;
    let (iface, _, err) = run(&mut r);
    assert_eq!((iface.as_deref(), err), (Some("p2p-wlo1-mir"), None));
    let calls = r.own_calls.borrow();
    assert!(calls.contains(&vec!["wps_pbc".to_string(), "any".to_string()]), "{calls:?}");
    let ssid = crate::paths::hex(b"DIRECT-roku-XGF-A0FA2A");
    assert!(calls.contains(&vec!["set_network".into(), "0".into(), "ssid".into(), ssid]), "{calls:?}");
    assert!(calls.contains(&vec!["set_network".into(), "0".into(), "scan_ssid".into(), "1".into()]), "{calls:?}");
}

#[test]
fn test_peer_ready_needs_a_group_address_or_ssid() {
    let p = |kv: &[(&str, &str)]| -> Peer { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    let zero = "00:00:00:00:00:00";
    assert!(peer_ready(&p(&[("interface_addr", "aa:bb:cc:dd:ee:fe")])));
    assert!(peer_ready(&p(&[("interface_addr", zero), ("oper_ssid", "DIRECT-roku-XGF-A0FA2A")])));
    assert!(!peer_ready(&p(&[("interface_addr", zero), ("oper_ssid", "")])));
    assert!(!peer_ready(&p(&[("interface_addr", zero)])));
    // issue #27: a hidden SSID, all zero bytes, is no SSID
    assert_eq!(peer_ssid(&p(&[("oper_ssid", &"\\x00".repeat(22))])), None);
    assert_eq!(group_bssid(&p(&[("interface_addr", zero)])), None);
}

// ---- find_peer against wpa_cli answers (GitHub issue #2 follow-up: p2p_peer answering FAIL) ----

/// The real `find_peer`/`peer_info`, with NetworkManager's supplicant scripted: `peers` is what `p2p_peers` lists,
/// `by_addr` answers `p2p_peer <addr>` (None: FAIL), `walk` is the peer table `P2P_PEER FIRST/NEXT-` walks.
struct ScriptRadio {
    env: Env,
    peers: String,
    by_addr: Vec<(String, Option<String>)>,
    walk: Vec<String>,
    wpa_error: Option<String>,
    calls: Vec<String>,
    timeout: Duration,
    listed_from: usize, // `p2p_peers` lists `peers` only once this many `p2p_find` were sent
}

impl ScriptRadio {
    fn new(peers: &str, by_addr: &[(&str, Option<&str>)], walk: &[&str]) -> Self {
        ScriptRadio {
            env: Env::new(),
            peers: peers.into(),
            by_addr: by_addr.iter().map(|(a, t)| (a.to_string(), t.map(String::from))).collect(),
            walk: walk.iter().map(|s| s.to_string()).collect(),
            wpa_error: None,
            calls: vec![],
            timeout: Duration::ZERO, // one pass, no sleeping
            listed_from: 1,
        }
    }

    fn finds(&self) -> usize {
        self.calls.iter().filter(|c| *c == "p2p_find").count()
    }
}

impl Radio for ScriptRadio {
    fn env(&self) -> &Env {
        &self.env
    }
    fn root(&self) -> PathBuf {
        PathBuf::new()
    }
    fn sh(&mut self, _: &[&str], _: bool, _: Duration) -> Result<String, String> {
        Ok(String::new())
    }
    fn peer_timeout(&self) -> Duration {
        self.timeout
    }
    fn rescan_after(&self) -> Duration {
        Duration::ZERO // at every pass
    }
    fn group_iface(&mut self, _: &str) -> Result<String, String> {
        Ok("p2p-wlo1-mir".into())
    }
    fn tv_state(&mut self, _: &str) -> Map<String, Value> {
        json!({"power_mode": "PowerOn"}).as_object().cloned().unwrap()
    }
    fn set_wfd(&mut self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn disconnect(&mut self, _: &str, _: Option<&str>) {}
    fn wpa(&mut self, dev: &str, args: &[&str], _: bool) -> Result<String, String> {
        assert_eq!(dev, "p2p-dev-wlo1");
        self.calls.push(args.join(" "));
        if let (Some(e), "p2p_peers") = (&self.wpa_error, args[0]) {
            return Err(e.clone());
        }
        let fail = || "FAIL\n".to_string(); // what wpa_cli prints, with exit 0, for a refused command
        Ok(match (args[0], args.get(1).copied()) {
            ("p2p_peers", _) if self.finds() < self.listed_from => String::new(),
            ("p2p_peers", _) => self.peers.clone(),
            ("p2p_peer", Some("FIRST")) => self.walk.first().cloned().unwrap_or_else(fail),
            ("p2p_peer", Some(c)) if c.starts_with("NEXT-") => {
                let i = self.walk.iter().position(|p| p.starts_with(&c[5..]));
                i.and_then(|i| self.walk.get(i + 1)).cloned().unwrap_or_else(fail)
            }
            ("p2p_peer", Some(a)) => {
                self.by_addr.iter().find(|(x, _)| x == a).and_then(|(_, t)| t.clone()).unwrap_or_else(fail)
            }
            _ => "OK".into(),
        })
    }
}

const TV: &str = "aa:bb:cc:dd:ee:ff\ndevice_name=Living Room\ninterface_addr=00:00:00:00:00:00\n\
                  oper_ssid=DIRECT-roku-XGF-A0FA2A\nlisten_freq=2452\n";
const OTHER: &str =
    "4e:11:22:33:44:55\ndevice_name=Neighbour TV\nmanufacturer=Roku\ninterface_addr=4e:11:22:33:44:56\n";

fn find(r: &mut ScriptRadio, mac: &str) -> Result<Peer, String> {
    let mut t = target();
    t.p2p_mac = mac.into();
    match r.find_peer("p2p-dev-wlo1", &t) {
        Ok(p) => Ok(p),
        Err(Fail::Err(e)) => Err(e),
        Err(Fail::Stop) => panic!("not stopped"),
    }
}

#[test]
fn refused_answers() {
    assert!(refused("FAIL\n") && refused("FAIL-BUSY") && refused("UNKNOWN COMMAND\n"));
    assert!(!refused("aa:bb:cc:dd:ee:ff\ndevice_name=FAILSAFE") && !refused("OK") && !refused(""));
}

#[test]
fn peer_refused_by_address_is_found_by_the_walk_p2p_peers_uses() {
    let mut r = ScriptRadio::new("4e:11:22:33:44:55\naa:bb:cc:dd:ee:ff", &[("aa:bb:cc:dd:ee:ff", None)], &[OTHER, TV]);
    let p = find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap();
    assert_eq!(p["oper_ssid"], "DIRECT-roku-XGF-A0FA2A");
    assert!(r.calls.contains(&"p2p_peer NEXT-4e:11:22:33:44:55".to_string()));
}

#[test]
fn peer_details_refused_says_so_with_command_interface_and_mac() {
    let mut r = ScriptRadio::new("aa:bb:cc:dd:ee:ff", &[], &[]);
    let e = find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap_err();
    assert!(e.contains("wpa_cli -p /run/wpa_supplicant -i p2p-dev-wlo1 p2p_peer aa:bb:cc:dd:ee:ff -> FAIL"), "{e}");
    assert!(e.contains("refused its details"), "{e}");
    // the TV is advertising: no "restart the TV" hint, which keys on "not visible over Wi-Fi Direct"
    assert!(!e.contains("not visible over Wi-Fi Direct"), "{e}");
    assert!(stuck_wfd_hint("Living Room", &e, &r.tv_state("")).is_none());
}

#[test]
fn target_mac_in_any_case_matches_the_lowercase_peer_list() {
    let mut r = ScriptRadio::new("aa:bb:cc:dd:ee:ff", &[("aa:bb:cc:dd:ee:ff", Some(TV))], &[]);
    assert_eq!(find(&mut r, " AA:BB:CC:DD:EE:FF ").unwrap()["device_name"], "Living Room");
    assert!(r.calls.contains(&"p2p_peer aa:bb:cc:dd:ee:ff".to_string()));
}

/// After its one full scan `p2p_find` only searches the social channels; a TV on 5180 MHz that this
/// scan missed is found by a new `p2p_find`, in the same attempt.
#[test]
fn a_tv_missed_by_the_first_scan_is_found_by_a_repeated_find() {
    let mut r = ScriptRadio::new("aa:bb:cc:dd:ee:ff", &[("aa:bb:cc:dd:ee:ff", Some(TV))], &[]);
    (r.timeout, r.listed_from) = (Duration::from_secs(4), 2);
    assert_eq!(find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap()["device_name"], "Living Room");
    assert_eq!(r.finds(), 2);
    assert_eq!(r.calls.last().unwrap(), "p2p_stop_find");
}

#[test]
fn a_tv_seen_by_the_first_scan_gets_one_find_only() {
    let mut r = ScriptRadio::new("aa:bb:cc:dd:ee:ff", &[("aa:bb:cc:dd:ee:ff", Some(TV))], &[]);
    r.timeout = Duration::from_secs(4);
    find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap();
    assert_eq!(r.calls, ["p2p_find", "p2p_peers", "p2p_peer aa:bb:cc:dd:ee:ff", "p2p_stop_find"]);
}

#[test]
fn a_tv_never_listed_gets_a_bounded_number_of_finds() {
    let mut r = ScriptRadio::new("4e:11:22:33:44:55", &[("4e:11:22:33:44:55", Some(OTHER))], &[]);
    r.timeout = Duration::from_secs(4); // five passes
    let e = find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap_err();
    assert!(e.contains("not visible over Wi-Fi Direct in 4s"), "{e}");
    assert_eq!(r.finds(), 1 + RESCAN_MAX as usize);
}

#[test]
fn not_listed_names_the_peers_that_were_seen() {
    let mut r = ScriptRadio::new("4e:11:22:33:44:55", &[("4e:11:22:33:44:55", Some(OTHER))], &[]);
    let e = find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap_err();
    assert!(e.starts_with("Living Room not visible over Wi-Fi Direct in 0s (looked for aa:bb:cc:dd:ee:ff"), "{e}");
    assert!(e.contains("peers seen: 4e:11:22:33:44:55 'Neighbour TV'"), "{e}");
    let mut empty = ScriptRadio::new("", &[], &[]);
    assert!(find(&mut empty, "aa:bb:cc:dd:ee:ff").unwrap_err().contains("peers seen: none"));
}

#[test]
fn not_listed_names_only_roku_devices_strongest_first() {
    let lg = "a6:ce:da:57:1a:c2\ndevice_name=[LG] webOS TV\nmanufacturer=LGE\nlevel=-40\n";
    let stick = "60:92:d8:16:bc:60\ndevice_name=Roku Streaming S-38U\nmanufacturer=\nlevel=-81\n";
    let near = "4e:50:dd:21:8b:c4\ndevice_name=onn Roku TV - SAL\nmanufacturer=Roku\nlevel=-48\n";
    let peers = "a6:ce:da:57:1a:c2 60:92:d8:16:bc:60 4e:50:dd:21:8b:c4 02:00:00:00:00:09";
    let mut r = ScriptRadio::new(
        peers,
        &[("a6:ce:da:57:1a:c2", Some(lg)), ("60:92:d8:16:bc:60", Some(stick)), ("4e:50:dd:21:8b:c4", Some(near))],
        &[],
    );
    let e = find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap_err();
    // blank manufacturer still counts by name; the LG and the peer with refused details are only counted
    assert!(
        e.contains(
            "peers seen: 4e:50:dd:21:8b:c4 'onn Roku TV - SAL', 60:92:d8:16:bc:60 'Roku Streaming S-38U' \
             (2 other devices not listed)"
        ),
        "{e}"
    );
    assert!(!e.contains("LG"), "{e}");
}

#[test]
fn seen_rokus_caps_the_list_and_says_how_many_more() {
    let peer = |i: i32| {
        let a = format!("02:00:00:00:00:{i:02x}");
        let info = format!("{a}\ndevice_name=Roku {i}\nmanufacturer=Roku\nlevel=-{}\n", 40 + i);
        (a, Some(parse_peer(&info)))
    };
    let all: Vec<_> = (1..=10).map(peer).collect();
    let s = seen_rokus(&all);
    assert!(s.starts_with("02:00:00:00:00:01 'Roku 1', "), "{s}");
    assert!(s.contains("'Roku 8' (+2 more Roku devices)") && !s.contains("'Roku 9'"), "{s}");
    assert_eq!(seen_rokus(&[]), "none");
    assert_eq!(seen_rokus(&[("02:00:00:00:00:01".into(), None)]), "no Roku devices (1 other devices not listed)");
}

#[test]
fn listed_without_a_group_says_so() {
    let bare = "aa:bb:cc:dd:ee:ff\ndevice_name=Living Room\ninterface_addr=00:00:00:00:00:00\n";
    let mut r = ScriptRadio::new("aa:bb:cc:dd:ee:ff", &[("aa:bb:cc:dd:ee:ff", Some(bare))], &[]);
    let e = find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap_err();
    assert!(e.contains("named no group to join") && e.contains("interface_addr=00:00:00:00:00:00"), "{e}");
}

#[test]
fn a_wpa_cli_that_fails_to_run_is_not_reported_as_a_timeout() {
    let mut r = ScriptRadio::new("", &[], &[]);
    r.wpa_error = Some("sudo wpa_cli -p /run/wpa_supplicant -i p2p-dev-wlo1 p2p_peers: did not start".into());
    assert_eq!(find(&mut r, "aa:bb:cc:dd:ee:ff").unwrap_err(), r.wpa_error.unwrap());
}

#[test]
fn refused_details_reach_the_saved_summary() {
    let t = tempfile::tempdir().unwrap();
    let mut r = ScriptRadio::new("aa:bb:cc:dd:ee:ff", &[], &[]);
    r.env.insert("XDG_CACHE_HOME".into(), t.path().to_string_lossy().into_owned());
    let err = match connect(&mut r, "p2p-dev-wlo1", &target(), "Laptop", 2, Duration::from_secs(1), &|_| {}) {
        Err(Fail::Err(e)) => e,
        _ => panic!("should fail"),
    };
    assert!(err.contains("p2p_peer aa:bb:cc:dd:ee:ff -> FAIL"), "{err}");
    let d = latest(&r.env).unwrap();
    let s = summary_of(&d).unwrap();
    assert!(s["result"].as_str().unwrap().contains("refused its details"));
    assert_eq!(s["attempts"][0]["peer_after"], "FAIL"); // kept as the answer, not as {}
    let text = std::fs::read_to_string(d.join("summary.json")).unwrap();
    assert!(crate::joinlog::headline(&text).unwrap().contains("p2p_peer aa:bb:cc:dd:ee:ff -> FAIL"));
}

/// The real `Radio::wpa` -> `lan::sh_t` path against a stand-in wpa_cli that answers like the real one: it prints
/// FAIL and exits 0. Before this fix `check: true` let that through and the join timed out as "not visible".
struct MockCli {
    env: Env,
    cli: String,
}

impl Radio for MockCli {
    fn env(&self) -> &Env {
        &self.env
    }
    fn root(&self) -> PathBuf {
        PathBuf::new()
    }
    fn sh(&mut self, argv: &[&str], check: bool, t: Duration) -> Result<String, String> {
        assert_eq!(&argv[..2], ["sudo", "wpa_cli"]);
        let mut a = vec![self.cli.as_str()];
        a.extend(&argv[2..]);
        lan::sh_t(&a, check, t, &self.env)
    }
    fn peer_timeout(&self) -> Duration {
        Duration::ZERO
    }
}

#[test]
fn mock_wpa_cli_fail_with_exit_0_is_caught() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let cli = t.path().join("wpa_cli");
    // args: -p CTRL -i DEV CMD [ARG]
    std::fs::write(
        &cli,
        "#!/bin/sh\n[ \"$4\" = p2p-dev-wlo1 ] || { echo 'Failed to connect'; exit 255; }\n\
         case \"$5 $6\" in\n  'p2p_peers '*) echo aa:bb:cc:dd:ee:ff ;;\n  *) echo FAIL ;;\nesac\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut r = MockCli { env: Env::new(), cli: cli.to_string_lossy().into_owned() };
    // what the old code did: exit 0, so check=true hands back "FAIL", which parses to no fields
    let raw = r.wpa("p2p-dev-wlo1", &["p2p_peer", "aa:bb:cc:dd:ee:ff"], true).unwrap();
    assert_eq!((raw.as_str(), parse_peer(&raw).is_empty()), ("FAIL", true));
    // now: a clear error naming the command, interface and MAC
    let e = match r.find_peer("p2p-dev-wlo1", &target()) {
        Err(Fail::Err(e)) => e,
        other => panic!("{other:?}"),
    };
    assert!(e.contains("-i p2p-dev-wlo1 p2p_peer aa:bb:cc:dd:ee:ff -> FAIL"), "{e}");
}

#[test]
fn test_go_whose_group_bssid_is_its_device_address_is_ready() {
    // Roku Express 4K+ (MT7921): interface_addr all zeros, no oper_ssid, group_capab says GO
    let p = |kv: &[(&str, &str)]| -> Peer { kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    let zero = "00:00:00:00:00:00";
    let go = p(&[("interface_addr", zero), ("group_capab", "0x3")]);
    assert!(peer_ready(&go));
    assert_eq!(wps_bssid(&go, "22:EF:BD:58:71:11"), "22:ef:bd:58:71:11");
    assert!(!peer_ready(&p(&[("interface_addr", zero), ("group_capab", "0x0")])));
    // issue #2 shape keeps joining by SSID
    let by_ssid = p(&[("interface_addr", zero), ("group_capab", "0x3"), ("oper_ssid", "DIRECT-roku-XGF-A0FA2A")]);
    assert_eq!(wps_bssid(&by_ssid, "22:ef:bd:58:71:11"), "any");
    assert_eq!(wps_bssid(&p(&[("interface_addr", "aa:bb:cc:dd:ee:fe")]), "x"), "aa:bb:cc:dd:ee:fe");
}

#[test]
fn a_radio_too_busy_to_scan_has_discovery_stopped() {
    let t = tempfile::tempdir().unwrap();
    for (busy, stops) in [(false, 0), (true, 1)] {
        let mut r = FakeRadio::new(t.path(), &[], None); // never joins, so the log is read
        r.scan_busy = busy;
        let _ = connect(&mut r, "p2p-dev-wlo1", &target(), "Laptop", 1, Duration::from_millis(10), &|_| {});
        // discovery is stubbed in this fake: the only stop is the one for a busy radio
        assert_eq!(r.stop_finds, stops, "busy={busy}");
    }
}
