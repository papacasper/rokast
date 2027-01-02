//! Which of NetworkManager's wpa_supplicant control sockets to drive Wi-Fi Direct through.
//!
//! Most cards get a `p2p-dev-<wifi>` entry. A driver without a P2P-device interface gets none, and P2P runs on the
//! Wi-Fi interface's own socket (the stock rtw89 driver, GitHub issue #27). A `p2p-dev-*` file can also be left
//! behind by a dead supplicant (issue #26). So every candidate has to answer `status` with a P2P device address.
use crate::lan::sh;
use crate::p2p::CTRL;
use crate::Env;

#[derive(Debug, PartialEq)]
pub struct Ctl {
    /// The name to give `wpa_cli -i`.
    pub dev: String,
    /// The Wi-Fi interface behind it.
    pub wifi: String,
}

pub fn find(env: &Env) -> Result<Ctl, String> {
    if !crate::WIFI_DIRECT {
        return Err("Wi-Fi Direct is not available on FreeBSD".into());
    }
    let listing = sh(&["sudo", "ls", CTRL], true, env).map_err(explain_ctrl)?;
    pick(&listing, |dev| sh(&["sudo", "wpa_cli", "-p", CTRL, "-i", dev, "status"], true, env))
}

/// The first of `listing` that can do Wi-Fi Direct: the `p2p-dev-*` entries, then the station interfaces.
pub fn pick(listing: &str, mut status: impl FnMut(&str) -> Result<String, String>) -> Result<Ctl, String> {
    let p2p_dev = listing.split_whitespace().filter(|n| n.starts_with("p2p-dev-"));
    let station = listing.split_whitespace().filter(|n| !n.starts_with("p2p-"));
    let (mut failed, mut without_p2p) = (None, None);
    for dev in p2p_dev.chain(station) {
        match status(dev) {
            Ok(s) if s.lines().any(|l| l.starts_with("p2p_device_address=")) => {
                return Ok(Ctl { dev: dev.into(), wifi: wifi_of(listing, dev) });
            }
            Ok(_) => without_p2p = Some(dev),
            Err(e) => failed = failed.or(Some(e)),
        }
    }
    Err(match (failed, without_p2p) {
        (Some(e), _) => explain_ctrl(e),
        (None, Some(dev)) => format!(
            "wpa_supplicant answers on {dev} but offers no Wi-Fi Direct there (no p2p_device_address): it is \
             disabled, or the driver does not support it (`iw list` should show P2P-client)"
        ),
        (None, None) => no_ctrl_socket(),
    })
}

/// The Wi-Fi interface behind the control name `dev`. A station name is its own, so this still works while cleaning
/// up after the supplicant has gone.
pub fn wifi_behind(env: &Env, dev: &str) -> Result<String, String> {
    if !dev.starts_with("p2p-dev-") {
        return Ok(dev.into());
    }
    Ok(wifi_of(&sh(&["sudo", "ls", CTRL], true, env)?, dev))
}

fn no_ctrl_socket() -> String {
    format!(
        "no wpa_supplicant control socket in {CTRL}: Wi-Fi is off or NetworkManager doesn't manage it (nmcli radio \
         wifi; nmcli device status), wpa_supplicant isn't running (NetworkManager has to use it, not iwd), or it was \
         started without a socket. For the last, add -O DIR={CTRL} to its ExecStart (sudo systemctl edit \
         wpa_supplicant), then reboot. On Fedora, instead put \
         OTHER_ARGS=\"-s -O {CTRL}\" in /etc/sysconfig/wpa_supplicant, then: sudo systemctl restart wpa_supplicant \
         NetworkManager"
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

#[cfg(test)]
mod tests {
    use super::*;

    const UP: &str = "wpa_state=COMPLETED\np2p_device_address=aa:bb:cc:dd:ee:ff\n";
    const REFUSED: &str = "sudo wpa_cli -p /run/wpa_supplicant -i p2p-dev-wlo1 status -> 255: Failed to connect to \
                           non-global ctrl_ifname: p2p-dev-wlo1  error: Connection refused";

    /// `pick` against a supplicant where only the names in `up` answer.
    fn with(listing: &str, up: &[&str]) -> Result<Ctl, String> {
        pick(listing, |dev| if up.contains(&dev) { Ok(UP.into()) } else { Err(REFUSED.into()) })
    }

    fn ctl(dev: &str, wifi: &str) -> Result<Ctl, String> {
        Ok(Ctl { dev: dev.into(), wifi: wifi.into() })
    }

    #[test]
    fn the_p2p_dev_socket_is_preferred() {
        assert_eq!(with("p2p-dev-wlo1 wlo1", &["p2p-dev-wlo1", "wlo1"]), ctl("p2p-dev-wlo1", "wlo1"));
        // a name cut at 15 characters (issue #3)
        assert_eq!(with("p2p-dev-wlp0s20 wlp0s20f3", &["p2p-dev-wlp0s20"]), ctl("p2p-dev-wlp0s20", "wlp0s20f3"));
    }

    #[test]
    fn without_a_p2p_dev_the_station_socket_is_used() {
        assert_eq!(with("wlp3s0", &["wlp3s0"]), ctl("wlp3s0", "wlp3s0")); // issue #27
        assert_eq!(with("p2p-wlo1-mir wlo1", &["p2p-wlo1-mir", "wlo1"]), ctl("wlo1", "wlo1"));
    }

    #[test]
    fn a_dead_p2p_dev_falls_back_to_the_station_socket() {
        assert_eq!(with("p2p-dev-wlo1 wlo1", &["wlo1"]), ctl("wlo1", "wlo1")); // issue #26

        // two cards: the Wi-Fi name goes with the socket that answered, not with the first p2p-dev
        assert_eq!(with("p2p-dev-wlo1 wlo1 wlx1", &["wlx1"]), ctl("wlx1", "wlx1"));
    }

    #[test]
    fn nothing_usable_says_why() {
        let err = |r: Result<Ctl, String>| r.unwrap_err();
        assert!(err(with("p2p-dev-wlo1 wlo1", &[])).starts_with("stale wpa_supplicant control socket"));
        assert!(err(with("", &[])).starts_with("no wpa_supplicant control socket"));
        let wired = pick("eth0", |_| Ok("wpa_state=COMPLETED\n".into()));
        assert!(err(wired).contains("offers no Wi-Fi Direct"));
    }

    #[test]
    fn a_dead_or_missing_control_socket_is_explained() {
        assert!(explain_ctrl(REFUSED.into()).starts_with("stale wpa_supplicant control socket"));
        let gone = "sudo ls /run/wpa_supplicant -> 2: No such file or directory (os error 2)";
        assert!(explain_ctrl(gone.into()).starts_with("no wpa_supplicant control socket"));
        let other = "sudo wpa_cli: a password is required";
        assert_eq!(explain_ctrl(other.into()), other);
    }

    #[test]
    fn test_wifi_of_a_cut_p2p_dev_name() {
        assert_eq!(wifi_of("p2p-dev-wlp0s20  wlp0s20f3", "p2p-dev-wlp0s20"), "wlp0s20f3");
        assert_eq!(wifi_of("p2p-dev-wlo1 wlo1", "p2p-dev-wlo1"), "wlo1");
        assert_eq!(wifi_of("p2p-dev-wlp0s20 wlp0s20f3 wlp0s20f4", "p2p-dev-wlp0s20"), "wlp0s20");
    }
}
