//! One privileged process for a whole mirror, instead of a `sudo` per command.
//!
//! `rokast start` used to run about twenty separate `sudo`s (`iw`, `ip`, `wpa_cli`, `dhcpcd`, `tee`, …).
//! The desktop app sets `SUDO_ASKPASS`, so each of those was its own password dialog (sudo's timestamp does not
//! always cover them: two overlap before the ticket is written, and a later cleanup is a new ticket). The
//! password is never stored. The unprivileged process starts `rokast-helper` once:
//!
//!   * `pkexec`, with the shipped policy (`auth_admin_keep`: one prompt, remembered for the polkit session)
//!     and a rule that lets the `rokast` group through with no prompt;
//!   * if polkit cannot ask (not installed, no agent), one `sudo` of that same binary. `/etc/sudoers.d/rokast`
//!     is `NOPASSWD` for the group and names only this binary, with no arguments.
//!
//! The helper then reads allow-listed requests on stdin until the mirror exits. It rebuilds every command
//! itself (no shell, no caller-supplied argv) and refuses anything that is not a Wi-Fi Direct step rokast
//! already performs: interface names, a MAC, the fixed `/run/rokast` files, a checked supplicant binary, and
//! for `SCREEN=extend` the two debugfs files, `modprobe vkms`, and the on/off switch of the vkms screen.

use crate::paths;
use crate::proc;
use crate::stop;
use crate::{p2p, Env};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, ErrorKind, IsTerminal, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const PACKAGED_HELPER: &str = "/usr/lib/rokast/rokast-helper";
const POLICY_PATH: &str = "/usr/share/polkit-1/actions/io.github.papacasper.rokast.policy";
const RULES_PATH: &str = "/usr/share/polkit-1/rules.d/io.github.papacasper.rokast.rules";
const PKLA_PATH: &str = "/var/lib/polkit-1/localauthority/10-vendor.d/io.github.papacasper.rokast.pkla";
const SUDOERS_PATH: &str = "/etc/sudoers.d/rokast";
const ACTION_ID: &str = "io.github.papacasper.rokast.helper";
const SECURE_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
/// Polkit's text agent must not run: the helper's stdin is the request pipe, and pkexec would read the
/// password from it. The desktop agent (or, if there is none, one `sudo`) asks instead.
const PKEXEC_AGENT_OFF: &str = "--disable-internal-agent";
const MAX_LINE: usize = 64 * 1024;
const MAX_CAPTURE: usize = 2 * 1024 * 1024;
/// The longest response line the client accepts: stdout and stderr of up to MAX_CAPTURE each, JSON-escaped (a
/// control byte becomes 6), plus the fields. It was MAX_LINE, smaller than the supplicant log the helper sends
/// after a few failed joins, and the cut-off reply then broke every later call (#16).
const MAX_RESPONSE: usize = 2 * 6 * MAX_CAPTURE + MAX_LINE;

/// The supplicant config `start_own` writes. Kept here so the helper and the caller cannot drift.
pub fn own_wpa_conf() -> String {
    format!("ctrl_interface={}/ctrl\nupdate_config=0\np2p_disabled=1\n", p2p::OWN)
}

fn own_file(name: &str) -> String {
    format!("{}/{name}", p2p::OWN)
}

/// A request the helper will consider. Every path it acts on is rebuilt from these fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Op {
    LsCtrl,
    Wpa {
        own: bool,
        iface: String,
        args: Vec<String>,
    },
    ReadLog,
    ReadPid,
    WriteConf {
        text: String,
    },
    WriteForce {
        card: u32,
        connector: String,
        text: String,
    },
    WriteEdid {
        card: u32,
        connector: String,
        hex: String,
    },
    DebugfsExists {
        card: u32,
        connector: String,
    },
    LoadVkms,
    /// `/sys/class/drm/card{card}-Virtual-{n}/status`, only when that connector is vkms's
    VkmsStatus {
        card: u32,
        n: u32,
        on: bool,
    },
    IwAdd {
        wifi: String,
        iface: String,
    },
    IwType {
        iface: String,
    },
    IwDel {
        iface: String,
    },
    IwPowerSaveOff {
        iface: String,
    },
    IpAddr {
        iface: String,
        mac: String,
    },
    IpUp {
        iface: String,
    },
    IpFlush {
        iface: String,
    },
    RmOwn,
    MkdirOwn,
    StartSupplicant {
        bin: String,
        iface: String,
    },
    KillOwn,
    DhcpcdStop {
        iface: String,
    },
    DhcpcdLease {
        iface: String,
        timeout: u64,
    },
}

#[derive(Serialize, Deserialize)]
struct Request {
    id: u64,
    timeout_ms: u64,
    op: Op,
}

#[derive(Serialize, Deserialize)]
struct Response {
    id: u64,
    ok: bool,
    code: i32,
    stdout: String,
    stderr: String,
    error: String,
}

#[derive(Debug)]
struct CmdResult {
    code: i32,
    stdout: String,
    stderr: String,
}

/// `IFNAMSIZ` is 16 including the trailing NUL, so 15 characters. No path separators, so a name cannot
/// escape into another sysfs entry.
fn iface_ok(name: &str) -> bool {
    (1..=15).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
        && name != "."
        && name != ".."
        && !name.contains("..")
}

fn mac_ok(mac: &str) -> bool {
    let mut parts = mac.split(':');
    (0..6).all(|_| parts.next().is_some_and(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit())))
        && parts.next().is_none()
}

/// The interface rokast created (`p2p-<wifi>-…`), never the real wifi and never NetworkManager's `p2p-dev-*`.
fn group_iface(name: &str) -> Result<(), String> {
    if iface_ok(name) && name.starts_with("p2p-") && !name.starts_with("p2p-dev-") {
        Ok(())
    } else {
        Err("rejected: interface is not a rokast group iface".into())
    }
}

/// `wpa_cli -i` on our own supplicant: the group iface only.
fn p2p_ctl_iface(name: &str) -> Result<(), String> {
    if iface_ok(name) && name.starts_with("p2p-") {
        Ok(())
    } else {
        Err("rejected: interface is not a P2P iface".into())
    }
}

/// The real wifi `iw … interface add` hangs the new iface off.
fn phy_iface(name: &str) -> Result<(), String> {
    if iface_ok(name) && !name.starts_with("p2p-") {
        Ok(())
    } else {
        Err("rejected: not a physical wifi interface".into())
    }
}

fn device_name_ok(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.chars().all(|c| c == ' ' || (!c.is_control() && c != '/' && c != '\\'))
}

fn hex_ok(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn unhex(s: &str) -> Result<Vec<u8>, String> {
    if !hex_ok(s, 4096) {
        return Err("rejected: not hex".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "rejected: not hex".into()))
        .collect()
}

fn connector_ok(name: &str) -> bool {
    let Some(rest) =
        ["HDMI-A-", "HDMI-", "DP-", "DVI-I-", "DVI-D-", "DVI-A-", "DVI-"].iter().find_map(|p| name.strip_prefix(p))
    else {
        return false;
    };
    (1..=2).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_digit())
}

fn debugfs_ids(card: u32, connector: &str) -> Result<(), String> {
    if card > 63 || !connector_ok(connector) {
        Err("rejected: debugfs path".into())
    } else {
        Ok(())
    }
}

fn debugfs_path(card: u32, connector: &str, file: &str) -> Result<PathBuf, String> {
    debugfs_ids(card, connector)?;
    if file != "force" && file != "edid_override" {
        return Err("rejected: debugfs file".into());
    }
    Ok(PathBuf::from(format!("/sys/kernel/debug/dri/{card}/{connector}/{file}")))
}

/// EDID 1.3 (128 bytes, header, checksum) or the literal `reset` that clears an override.
fn edid_ok(data: &[u8]) -> bool {
    data == b"reset"
        || (data.len() == 128
            && data[..8] == [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]
            && data.iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0)
}

/// Absolute path of a patched wpa_supplicant rokast itself would run. The trust walk (owner, mode) is separate:
/// a matching suffix under `/tmp` must still be refused.
fn supplicant_shape(path: &str) -> bool {
    let p = Path::new(path);
    if !p.is_absolute() || path.chars().any(|c| c.is_control()) {
        return false;
    }
    if p.components().any(|c| !matches!(c, Component::RootDir | Component::Normal(_))) {
        return false;
    }
    let s = path.trim_end_matches('/');
    s == paths::PACKAGED_SUPPLICANT
        || s.ends_with("/rokast/supplicant/wpa_supplicant")
        || s.ends_with("/vendor/hostap-src/wpa_supplicant/wpa_supplicant")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    File,
    Dir,
}

/// One path component of a binary we are about to exec as root.
/// World-writable is always refused (someone else could swap the file). A directory the invoking user owns
/// may be group-writable (home directories often are); a root-owned directory and the binary itself may not.
#[cfg(test)]
fn node_ok(uid: u32, mode: u32, kind: NodeKind, invoker: u32) -> bool {
    node_problem(uid, mode, kind, invoker).is_none()
}

/// Why `node_ok` refuses this component, as "reason" and the command that fixes it (issue #10: a bare
/// "untrusted path ~/.local" left the user stuck). `None` when the component is fine.
fn node_problem(uid: u32, mode: u32, kind: NodeKind, invoker: u32) -> Option<(String, String)> {
    let m = mode & 0o7777;
    if mode & 0o002 != 0 {
        return Some((format!("writable by every user (mode {m:o})"), "chmod o-w".into()));
    }
    let foreign = uid != 0 && uid != invoker;
    match kind {
        NodeKind::File => {
            if foreign {
                Some((format!("owned by uid {uid}, not you (uid {invoker})"), format!("sudo chown {invoker}")))
            } else if mode & 0o020 != 0 {
                Some((format!("group-writable (mode {m:o})"), "chmod g-w".into()))
            } else if mode & 0o111 == 0 {
                Some((format!("not executable (mode {m:o})"), "chmod 755".into()))
            } else {
                None
            }
        }
        NodeKind::Dir => {
            if uid == invoker {
                None
            } else if foreign {
                Some((format!("owned by uid {uid}, not you (uid {invoker})"), format!("sudo chown {invoker}")))
            } else if mode & 0o020 != 0 {
                Some((format!("owned by root and group-writable (mode {m:o})"), "sudo chmod g-w".into()))
            } else {
                None
            }
        }
    }
}

fn invoker_uid() -> u32 {
    for key in ["PKEXEC_UID", "SUDO_UID"] {
        if let Some(id) = std::env::var(key).ok().and_then(|s| s.parse().ok()) {
            return id;
        }
    }
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

/// Canonicalize `path` and refuse it unless every component is a real directory the invoker (or root) owns,
/// and the file itself is the patched supplicant, executable, and not writable by anyone else.
fn trust_supplicant(path: &Path, invoker: u32) -> Result<PathBuf, String> {
    let text = path.to_string_lossy();
    if !supplicant_shape(&text) {
        return Err("rejected: supplicant path".into());
    }
    let canon = path.canonicalize().map_err(|_| "rejected: supplicant is not executable".to_string())?;
    if !supplicant_shape(&canon.to_string_lossy()) {
        return Err("rejected: supplicant path escapes the allowlist".into());
    }
    let mut acc = PathBuf::from("/");
    let mut bad = Vec::new();
    let comps: Vec<_> = canon.components().collect();
    for (i, c) in comps.iter().enumerate() {
        let Component::Normal(name) = c else {
            if matches!(c, Component::RootDir) {
                continue;
            }
            return Err("rejected: supplicant path".into());
        };
        acc.push(name);
        let meta = fs::symlink_metadata(&acc).map_err(|e| format!("rejected: supplicant path: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err("rejected: symlink in supplicant path".into());
        }
        let last = i + 1 == comps.len();
        if last && !meta.is_file() {
            return Err("rejected: supplicant is not a file".into());
        }
        let kind = if last { NodeKind::File } else { NodeKind::Dir };
        if let Some((why, fix)) = node_problem(meta.uid(), meta.mode(), kind, invoker) {
            // Keep walking: list every bad component at once, not one per failed mirror.
            bad.push(format!("{} is {why}; fix: {fix} {}", acc.display(), shell_quote(&acc.to_string_lossy())));
        }
    }
    if !bad.is_empty() {
        return Err(format!("rejected: untrusted path: {}", bad.join("; ")));
    }
    Ok(canon)
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The helper's own trust check on the supplicant it would be asked to run, for `rokast doctor` (run as the user,
/// so the invoker is this process). Before this, doctor said "ok" and the first mirror failed (issue #10).
pub fn check_supplicant_trust(path: &Path) -> Result<(), String> {
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    trust_supplicant(path, me).map(|_| ())
}

fn wpa_ok(own: bool, iface: &str, args: &[String]) -> Result<(), String> {
    // NetworkManager's supplicant is driven through `p2p-dev-*`, or the station iface when there is none (ctrl.rs);
    // what may be asked of either is limited to `nm_cmd`
    if own {
        p2p_ctl_iface(iface)?;
    } else if !iface_ok(iface) {
        return Err("rejected: bad interface name".into());
    }
    if args.len() > 6 {
        return Err("rejected: wpa_cli command not allowed".into());
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    if own {
        own_cmd(&a)
    } else {
        nm_cmd(&a)
    }
}

fn nm_cmd(a: &[&str]) -> Result<(), String> {
    let ok = match a {
        ["status"] | ["p2p_find"] | ["p2p_peers"] | ["p2p_stop_find"] => true,
        // FIRST / NEXT-<mac>: walking the peer table when a direct p2p_peer is refused (link.rs, issue #2)
        ["p2p_peer", peer] => mac_ok(peer) || *peer == "FIRST" || peer.strip_prefix("NEXT-").is_some_and(mac_ok),
        ["set", "device_name", name] => device_name_ok(name),
        ["set", "wifi_display", "1"] => true,
        ["set", "device_type", "10-0050F204-5"] => true,
        ["wfd_subelem_set", "0", ie] => *ie == p2p::WFD_SOURCE_IE,
        ["p2p_prov_disc", mac, "pbc", "join"] => mac_ok(mac),
        ["p2p_group_remove", iface] => group_iface(iface).is_ok(),
        _ => false,
    };
    ok.then_some(()).ok_or_else(|| "rejected: wpa_cli command not allowed".into())
}

fn own_cmd(a: &[&str]) -> Result<(), String> {
    let ok = match a {
        ["status"] | ["terminate"] | ["list_networks"] => true,
        ["set_network", id, "ssid", hex] => id_ok(id) && hex_ok(hex, 64),
        ["set_network", id, "scan_ssid", "1"] => id_ok(id),
        ["vendor_elem_add", "13", hex] => hex_ok(hex, 512),
        ["wps_pbc", "any"] => true,
        ["wps_pbc", mac] => mac_ok(mac),
        _ => false,
    };
    ok.then_some(()).ok_or_else(|| "rejected: wpa_cli command not allowed".into())
}

fn id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 3
        && id.bytes().all(|b| b.is_ascii_digit())
        && id.parse::<u32>().ok().is_some_and(|n| n <= 32)
}

/// Argument rules only. The supplicant binary's ownership is checked in `vetted` (it needs the filesystem).
fn shape_ok(op: &Op) -> Result<(), String> {
    match op {
        Op::LsCtrl | Op::ReadLog | Op::ReadPid | Op::RmOwn | Op::MkdirOwn | Op::KillOwn => Ok(()),
        Op::Wpa { own, iface, args } => wpa_ok(*own, iface, args),
        Op::WriteConf { text } => {
            if text == &own_wpa_conf() {
                Ok(())
            } else {
                Err("rejected: wpa.conf contents".into())
            }
        }
        Op::WriteForce { card, connector, text } => {
            debugfs_ids(*card, connector)?;
            if text == "on" || text == "unspecified" {
                Ok(())
            } else {
                Err("rejected: force value".into())
            }
        }
        Op::WriteEdid { card, connector, hex } => {
            debugfs_ids(*card, connector)?;
            let data = unhex(hex)?;
            if edid_ok(&data) {
                Ok(())
            } else {
                Err("rejected: edid".into())
            }
        }
        Op::DebugfsExists { card, connector } => debugfs_ids(*card, connector),
        Op::LoadVkms => Ok(()),
        Op::VkmsStatus { card, n, .. } => {
            if *card <= 63 && *n <= 99 {
                Ok(())
            } else {
                Err("rejected: vkms connector".into())
            }
        }
        Op::IwAdd { wifi, iface } => {
            phy_iface(wifi)?;
            group_iface(iface)
        }
        Op::IwType { iface }
        | Op::IwDel { iface }
        | Op::IwPowerSaveOff { iface }
        | Op::IpUp { iface }
        | Op::IpFlush { iface }
        | Op::DhcpcdStop { iface } => group_iface(iface),
        Op::IpAddr { iface, mac } => {
            group_iface(iface)?;
            if mac_ok(mac) {
                Ok(())
            } else {
                Err("rejected: mac".into())
            }
        }
        Op::StartSupplicant { bin, iface } => {
            group_iface(iface)?;
            if supplicant_shape(bin) {
                Ok(())
            } else {
                Err("rejected: supplicant path".into())
            }
        }
        Op::DhcpcdLease { iface, timeout } => {
            group_iface(iface)?;
            if (1..=120).contains(timeout) {
                Ok(())
            } else {
                Err("rejected: dhcp timeout".into())
            }
        }
    }
}

fn vetted(op: &Op) -> Result<(), String> {
    shape_ok(op)?;
    if let Op::StartSupplicant { bin, .. } = op {
        trust_supplicant(Path::new(bin), invoker_uid())?;
    }
    Ok(())
}

fn after_sudo<'a>(argv: &'a [&str]) -> Result<&'a [&'a str], String> {
    match argv {
        ["sudo", "-A", rest @ ..] if !rest.is_empty() => Ok(rest),
        ["sudo", rest @ ..] if !rest.is_empty() => Ok(rest),
        _ => Err("rejected: command is not allowed".into()),
    }
}

fn parse_debugfs(path: &str) -> Result<(u32, String, String), String> {
    let Some(rest) = path.strip_prefix("/sys/kernel/debug/dri/") else {
        return Err("rejected: debugfs path".into());
    };
    let mut parts = rest.split('/');
    let (Some(card), Some(conn), Some(file), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err("rejected: debugfs path".into());
    };
    let card: u32 = card.parse().map_err(|_| "rejected: debugfs path".to_string())?;
    debugfs_ids(card, conn)?;
    if file != "force" && file != "edid_override" {
        return Err("rejected: debugfs file".into());
    }
    Ok((card, conn.to_string(), file.to_string()))
}

/// `sudo …` as rokast builds it today, or an error if it is not one of those commands.
fn parse_sudo(argv: &[&str]) -> Result<Op, String> {
    let op = parse_inner(argv)?;
    shape_ok(&op)?;
    Ok(op)
}

fn parse_inner(argv: &[&str]) -> Result<Op, String> {
    let a = after_sudo(argv)?;
    if let ["ls", ctrl] = a {
        return if *ctrl == p2p::CTRL { Ok(Op::LsCtrl) } else { Err("rejected: command is not allowed".into()) };
    }
    if let ["cat", path] = a {
        return if *path == own_file("supplicant.log") {
            Ok(Op::ReadLog)
        } else if *path == own_file("pid") {
            Ok(Op::ReadPid)
        } else {
            Err("rejected: command is not allowed".into())
        };
    }
    if let ["rm", "-rf", path] = a {
        return if *path == p2p::OWN { Ok(Op::RmOwn) } else { Err("rejected: command is not allowed".into()) };
    }
    if let ["mkdir", "-p", "-m", "0700", path] = a {
        return if *path == p2p::OWN { Ok(Op::MkdirOwn) } else { Err("rejected: command is not allowed".into()) };
    }
    if let ["kill", pid] = a {
        return if !pid.is_empty() && pid.len() <= 10 && pid.bytes().all(|b| b.is_ascii_digit()) {
            Ok(Op::KillOwn) // the number is ignored: only the pid file's wpa_supplicant is signalled
        } else {
            Err("rejected: command is not allowed".into())
        };
    }
    if let ["test", "-e", path] = a {
        let (card, connector, file) = parse_debugfs(path)?;
        return if file == "edid_override" {
            Ok(Op::DebugfsExists { card, connector })
        } else {
            Err("rejected: debugfs file".into())
        };
    }
    if let ["modprobe", "vkms"] = a {
        return Ok(Op::LoadVkms);
    }
    if let ["iw", "dev", wifi, "interface", "add", iface, "type", "__p2pcl"] = a {
        return Ok(Op::IwAdd { wifi: (*wifi).into(), iface: (*iface).into() });
    }
    if let ["iw", "dev", iface, "set", "type", "__p2pcl"] = a {
        return Ok(Op::IwType { iface: (*iface).into() });
    }
    if let ["iw", "dev", iface, "del"] = a {
        return Ok(Op::IwDel { iface: (*iface).into() });
    }
    if let ["iw", "dev", iface, "set", "power_save", "off"] = a {
        return Ok(Op::IwPowerSaveOff { iface: (*iface).into() });
    }
    if let ["ip", "link", "set", iface, "address", mac] = a {
        return Ok(Op::IpAddr { iface: (*iface).into(), mac: (*mac).into() });
    }
    if let ["ip", "link", "set", iface, "up"] = a {
        return Ok(Op::IpUp { iface: (*iface).into() });
    }
    if let ["ip", "addr", "flush", "dev", iface] = a {
        return Ok(Op::IpFlush { iface: (*iface).into() });
    }
    if let ["dhcpcd", "-x", iface] = a {
        return Ok(Op::DhcpcdStop { iface: (*iface).into() });
    }
    if let ["dhcpcd", "-4", "-1", "-t", t, "--nogateway", "--noipv4ll", "--nohook", "resolv.conf", iface] = a {
        let timeout: u64 = t.parse().map_err(|_| "rejected: dhcp timeout".to_string())?;
        return Ok(Op::DhcpcdLease { iface: (*iface).into(), timeout });
    }
    if let ["wpa_cli", "-p", ctrl, "-i", iface, args @ ..] = a {
        let own = if *ctrl == p2p::CTRL {
            false
        } else if *ctrl == own_file("ctrl") {
            true
        } else {
            return Err("rejected: wpa_cli control socket".into());
        };
        return Ok(Op::Wpa { own, iface: (*iface).into(), args: args.iter().map(|s| (*s).to_string()).collect() });
    }
    if let ["env", "WPA_FORCE_P2P_GROUP=1", bin, "-B", "-K", "-d", "-t", "-D", "nl80211", "-i", iface, "-c", conf, "-f", log, "-P", pid] =
        a
    {
        if *conf != own_file("wpa.conf") || *log != own_file("supplicant.log") || *pid != own_file("pid") {
            return Err("rejected: supplicant arguments".into());
        }
        return Ok(Op::StartSupplicant { bin: (*bin).into(), iface: (*iface).into() });
    }
    Err("rejected: command is not allowed".into())
}

/// `/sys/class/drm/card0-Virtual-1/status` -> (0, 1)
fn vkms_status_ids(path: &str) -> Option<(u32, u32)> {
    let name = path.strip_prefix("/sys/class/drm/card")?.strip_suffix("/status")?;
    let (card, n) = name.split_once("-Virtual-")?;
    let num = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten();
    Some((num(card)?, num(n)?))
}

/// `sudo tee PATH` as `sudo_write` builds it: only our conf, the two debugfs files and the vkms screen's switch.
fn parse_write(path: &str, data: &[u8]) -> Result<Op, String> {
    if data.len() > 4096 {
        return Err("rejected: write is too large".into());
    }
    let op = if path == own_file("wpa.conf") {
        let text = std::str::from_utf8(data).map_err(|_| "rejected: wpa.conf contents".to_string())?;
        Op::WriteConf { text: text.to_string() }
    } else if let Some((card, n)) = vkms_status_ids(path) {
        match data {
            b"detect" => Op::VkmsStatus { card, n, on: true },
            b"off" => Op::VkmsStatus { card, n, on: false },
            _ => return Err("rejected: vkms status value".into()),
        }
    } else {
        let (card, connector, file) = parse_debugfs(path)?;
        match file.as_str() {
            "force" => {
                let text = std::str::from_utf8(data).map_err(|_| "rejected: force value".to_string())?;
                Op::WriteForce { card, connector, text: text.to_string() }
            }
            "edid_override" => Op::WriteEdid { card, connector, hex: paths::hex(data) },
            _ => return Err("rejected: debugfs file".into()),
        }
    };
    shape_ok(&op)?;
    Ok(op)
}

fn tool(name: &str) -> Result<PathBuf, String> {
    SECURE_PATH
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| paths::is_executable(p))
        .ok_or_else(|| format!("{name} not found"))
}

fn run_cmd(bin: &[PathBuf], args: &[&str], timeout: Duration, env: &[(&str, &str)]) -> CmdResult {
    let mut cmd = Command::new(&bin[0]);
    cmd.args(args).env_clear().env("PATH", SECURE_PATH).envs(env.iter().copied());
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return CmdResult { code: 127, stdout: String::new(), stderr: e.to_string() },
    };
    // Read concurrently: a full pipe would stall the child, and wait_for would then kill it.
    let stdout = read_pipe(child.stdout.take(), MAX_CAPTURE);
    let stderr = read_pipe(child.stderr.take(), 64 * 1024);
    let status = proc::wait_for(&mut child, timeout);
    let code = status.as_ref().map(proc::returncode).unwrap_or(-1);
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    CmdResult { code, stdout: stdout.join().unwrap_or_default(), stderr: stderr.join().unwrap_or_default() }
}

fn read_pipe(pipe: Option<impl Read + Send + 'static>, cap: usize) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(r) = pipe {
            let _ = r.take(cap as u64).read_to_end(&mut b);
        }
        String::from_utf8_lossy(&b).into_owned()
    })
}

fn write_vkms_status(card: u32, n: u32, on: bool) -> Result<(), String> {
    let dir = PathBuf::from(format!("/sys/class/drm/card{card}-Virtual-{n}"));
    // VirtualBox and other drivers name their screens Virtual-N too: only vkms's may be switched
    if !crate::virt::is_vkms(&dir) {
        return Err("rejected: not a vkms connector".into());
    }
    fs::write(dir.join("status"), if on { "detect" } else { "off" }).map_err(|e| e.to_string())
}

fn execute(op: &Op, timeout: Duration) -> Result<CmdResult, String> {
    // Re-check here: the process on the other end of the pipe is not trusted just because it authenticated.
    vetted(op)?;
    match op {
        Op::LsCtrl => Ok(ls_ctrl()),
        Op::ReadLog => read_own_cmd("supplicant.log"),
        Op::ReadPid => read_own_cmd("pid"),
        Op::WriteConf { text } => write_own("wpa.conf", text.as_bytes(), 0o600).map(|()| ok_empty()),
        Op::WriteForce { card, connector, text } => {
            write_debugfs(*card, connector, "force", text.as_bytes()).map(|()| ok_empty())
        }
        Op::WriteEdid { card, connector, hex } => {
            let data = unhex(hex)?;
            write_debugfs(*card, connector, "edid_override", &data).map(|()| ok_empty())
        }
        Op::DebugfsExists { card, connector } => Ok(debugfs_exists(*card, connector)),
        Op::LoadVkms => Ok(run_cmd(&[tool("modprobe")?], &["vkms"], timeout, &[])),
        Op::VkmsStatus { card, n, on } => write_vkms_status(*card, *n, *on).map(|()| ok_empty()),
        Op::IwAdd { wifi, iface } => {
            let iw = tool("iw")?;
            Ok(run_cmd(&[iw], &["dev", wifi, "interface", "add", iface, "type", "__p2pcl"], timeout, &[]))
        }
        Op::IwType { iface } => {
            let iw = tool("iw")?;
            Ok(run_cmd(&[iw], &["dev", iface, "set", "type", "__p2pcl"], timeout, &[]))
        }
        Op::IwDel { iface } => {
            let iw = tool("iw")?;
            Ok(run_cmd(&[iw], &["dev", iface, "del"], timeout, &[]))
        }
        Op::IwPowerSaveOff { iface } => {
            let iw = tool("iw")?;
            Ok(run_cmd(&[iw], &["dev", iface, "set", "power_save", "off"], timeout, &[]))
        }
        Op::IpAddr { iface, mac } => {
            let ip = tool("ip")?;
            Ok(run_cmd(&[ip], &["link", "set", iface, "address", mac], timeout, &[]))
        }
        Op::IpUp { iface } => {
            let ip = tool("ip")?;
            Ok(run_cmd(&[ip], &["link", "set", iface, "up"], timeout, &[]))
        }
        Op::IpFlush { iface } => {
            let ip = tool("ip")?;
            Ok(run_cmd(&[ip], &["addr", "flush", "dev", iface], timeout, &[]))
        }
        Op::RmOwn => rm_own(),
        Op::MkdirOwn => mkdir_own(),
        Op::StartSupplicant { bin, iface } => {
            let bin = trust_supplicant(Path::new(bin), invoker_uid())?;
            Ok(run_cmd(
                &[bin],
                &[
                    "-B",
                    "-K",
                    "-d",
                    "-t",
                    "-D",
                    "nl80211",
                    "-i",
                    iface,
                    "-c",
                    &own_file("wpa.conf"),
                    "-f",
                    &own_file("supplicant.log"),
                    "-P",
                    &own_file("pid"),
                ],
                timeout,
                &[("WPA_FORCE_P2P_GROUP", "1")],
            ))
        }
        Op::KillOwn => kill_own(),
        Op::DhcpcdStop { iface } => {
            let dhcpcd = tool("dhcpcd")?;
            Ok(run_cmd(&[dhcpcd], &["-x", iface], timeout, &[]))
        }
        Op::DhcpcdLease { iface, timeout: lease } => {
            let dhcpcd = tool("dhcpcd")?;
            let t = lease.to_string();
            Ok(run_cmd(
                &[dhcpcd],
                &["-4", "-1", "-t", &t, "--nogateway", "--noipv4ll", "--nohook", "resolv.conf", iface],
                timeout,
                &[],
            ))
        }
        Op::Wpa { own, iface, args } => {
            let wpa = tool("wpa_cli")?;
            let ctrl = if *own { own_file("ctrl") } else { p2p::CTRL.to_string() };
            let mut a = vec!["-p", ctrl.as_str(), "-i", iface.as_str()];
            a.extend(args.iter().map(String::as_str));
            Ok(run_cmd(&[wpa], &a, timeout, &[]))
        }
    }
}

fn ok_empty() -> CmdResult {
    CmdResult { code: 0, stdout: String::new(), stderr: String::new() }
}

fn ls_ctrl() -> CmdResult {
    match fs::read_dir(p2p::CTRL) {
        Ok(rd) => {
            let mut names: Vec<_> =
                rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            CmdResult { code: 0, stdout: names.join("\n"), stderr: String::new() }
        }
        Err(e) => CmdResult { code: 2, stdout: String::new(), stderr: e.to_string() },
    }
}

fn read_own(name: &str) -> Result<String, String> {
    if name.contains('/') || name.contains('\0') {
        return Err("rejected: bad name".into());
    }
    let path = Path::new(p2p::OWN).join(name);
    let canon = path.canonicalize().map_err(|e| e.to_string())?;
    if canon.parent() != Some(Path::new(p2p::OWN)) || canon.file_name().and_then(|s| s.to_str()) != Some(name) {
        return Err("rejected: path escapes /run/rokast".into());
    }
    let data = fs::read(&canon).map_err(|e| e.to_string())?;
    if data.len() > MAX_CAPTURE {
        return Err("rejected: file is too large".into());
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn read_own_cmd(name: &str) -> Result<CmdResult, String> {
    match read_own(name) {
        Ok(stdout) => Ok(CmdResult { code: 0, stdout, stderr: String::new() }),
        Err(e) if e.starts_with("rejected:") => Err(e),
        Err(e) => Ok(CmdResult { code: 1, stdout: String::new(), stderr: e }),
    }
}

fn dir_is_own_runtime(meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink()
}

fn write_own(name: &str, data: &[u8], mode: u32) -> Result<(), String> {
    if name.contains('/') || name.contains('\0') || name == "." || name == ".." {
        return Err("rejected: bad name".into());
    }
    let dir = Path::new(p2p::OWN);
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("{dir}: {e}", dir = p2p::OWN))?;
    if !dir_is_own_runtime(&meta) {
        return Err("rejected: /run/rokast is not a directory".into());
    }
    let path = dir.join(name);
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("rejected: refusing to follow a symlink".into());
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| e.to_string())?;
    Ok(())
}

fn write_debugfs(card: u32, connector: &str, file: &str, data: &[u8]) -> Result<(), String> {
    let path = debugfs_path(card, connector, file)?;
    match fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_symlink() => return Err("rejected: refusing to follow a symlink".into()),
        Ok(_) => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    // O_TRUNC matches `tee`. O_NOFOLLOW: a symlink planted in debugfs is not a file we follow.
    let mut f = OpenOptions::new()
        .write(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| e.to_string())?;
    Ok(())
}

fn debugfs_exists(card: u32, connector: &str) -> CmdResult {
    match debugfs_path(card, connector, "edid_override").and_then(|p| {
        fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        Ok(())
    }) {
        Ok(()) => ok_empty(),
        Err(e) => CmdResult { code: 1, stdout: String::new(), stderr: e },
    }
}

fn rm_own() -> Result<CmdResult, String> {
    let p = Path::new(p2p::OWN);
    match fs::symlink_metadata(p) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(ok_empty()),
        Err(e) => Ok(CmdResult { code: 1, stdout: String::new(), stderr: e.to_string() }),
        Ok(m) if m.file_type().is_symlink() => Err("rejected: /run/rokast is a symlink".into()),
        Ok(_) => {
            fs::remove_dir_all(p).map_err(|e| e.to_string())?;
            Ok(ok_empty())
        }
    }
}

fn mkdir_own() -> Result<CmdResult, String> {
    let p = Path::new(p2p::OWN);
    if let Ok(m) = fs::symlink_metadata(p) {
        if m.file_type().is_symlink() {
            return Err("rejected: /run/rokast is a symlink".into());
        }
        if !m.is_dir() {
            return Err("rejected: /run/rokast is not a directory".into());
        }
    }
    fs::create_dir_all(p).map_err(|e| e.to_string())?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    Ok(ok_empty())
}

/// Signal only the pid recorded for our supplicant, and only if that process is wpa_supplicant.
/// The pid in the request is ignored, so this cannot be pointed at pid 1 or an unrelated process.
fn kill_own() -> Result<CmdResult, String> {
    let text = match read_own("pid") {
        Ok(t) => t,
        Err(e) if e.starts_with("rejected:") => return Err(e),
        Err(e) => return Ok(CmdResult { code: 1, stdout: String::new(), stderr: e }),
    };
    let pid: i32 = match text.trim().parse() {
        Ok(p) if p > 1 => p,
        _ => return Err("rejected: pid file is not a supplicant pid".into()),
    };
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    if comm.trim() != "wpa_supplicant" {
        return Err("rejected: pid is not wpa_supplicant".into());
    }
    // SAFETY: pid was read from our own pid file and its comm is wpa_supplicant; SIGTERM only.
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    if rc == 0 {
        Ok(ok_empty())
    } else {
        Ok(CmdResult { code: 1, stdout: String::new(), stderr: io::Error::last_os_error().to_string() })
    }
}

fn respond(id: u64, result: Result<CmdResult, String>) -> String {
    let (code, stdout, stderr, error) = match result {
        Ok(r) => (r.code, r.stdout, r.stderr, String::new()),
        Err(e) => (1, String::new(), String::new(), e),
    };
    serde_json::to_string(&Response { id, ok: error.is_empty() && code == 0, code, stdout, stderr, error })
        .unwrap_or_default()
}

/// Helper entry point. Prints one ready line, then answers JSON requests until stdin closes.
/// Dies with the parent so a killed `rokast start` does not leave a root process behind.
pub fn serve() -> ! {
    die_with_parent();
    outlive_the_terminal();
    let mut out = io::stdout();
    let _ = writeln!(out, r#"{{"ready":true}}"#);
    let _ = out.flush();
    let stdin = io::stdin();
    let mut stdin = stdin.lock();
    loop {
        let mut line = String::new();
        match stdin.read_line(&mut line) {
            Ok(0) => std::process::exit(0),
            Ok(_) if line.len() > MAX_LINE => {
                let _ = writeln!(out, "{}", respond(0, Err("rejected: request is too large".into())));
                let _ = out.flush();
                std::process::exit(1);
            }
            Ok(_) => {
                let line = line.trim_end_matches(['\n', '\r']);
                if line.is_empty() {
                    continue;
                }
                let (id, result) = match serde_json::from_str::<Request>(line) {
                    Ok(req) if (1..=180_000).contains(&req.timeout_ms) => {
                        (req.id, execute(&req.op, Duration::from_millis(req.timeout_ms)))
                    }
                    Ok(req) => (req.id, Err("rejected: bad timeout".into())),
                    Err(_) => (0, Err("rejected: bad request".into())),
                };
                if writeln!(out, "{}", respond(id, result)).is_err() || out.flush().is_err() {
                    std::process::exit(0);
                }
            }
            Err(_) => std::process::exit(0),
        }
    }
}

fn die_with_parent() {
    // SAFETY: both calls take a signal number and only affect this process.
    unsafe {
        #[cfg(target_os = "freebsd")]
        {
            let mut sig: libc::c_int = libc::SIGTERM;
            libc::procctl(libc::P_PID, 0, libc::PROC_PDEATHSIG_CTL, &mut sig as *mut _ as *mut libc::c_void);
        }
        #[cfg(not(target_os = "freebsd"))]
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong);
        if libc::getppid() == 1 {
            libc::exit(0);
        }
    }
}

extern "C" fn stay(_: libc::c_int) {}

/// Ctrl+C in the terminal, and closing it, signal every process there, so also this one. rokast still needs it for the
/// teardown: without it our wpa_supplicant went on running. The helper ends when rokast closes its stdin, or with
/// rokast. A handler, not SIG_IGN: the programs started here would inherit that.
fn outlive_the_terminal() {
    let handler = stay as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler does nothing, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGHUP, handler);
    }
}

// --- client: one helper for this process -----------------------------------

struct Session {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    pending: Vec<u8>,
    stderr: Arc<Mutex<String>>,
    stderr_done: Arc<Mutex<bool>>,
    next_id: u64,
    /// The request/response stream is out of step (a reply cut off, unreadable, late or for another request):
    /// this helper must not be used again; `with_session` starts a new one.
    broken: bool,
}

fn set_nonblock(fd: i32, on: bool) {
    // SAFETY: fd is the stdout pipe of a child we spawned; F_GETFL/F_SETFL only change its flags.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let flags = if on { flags | libc::O_NONBLOCK } else { flags & !libc::O_NONBLOCK };
            libc::fcntl(fd, libc::F_SETFL, flags);
        }
    }
}

fn drain_stderr(mut err: ChildStderr) -> (Arc<Mutex<String>>, Arc<Mutex<bool>>) {
    let text = Arc::new(Mutex::new(String::new()));
    let done = Arc::new(Mutex::new(false));
    let (t, d) = (text.clone(), done.clone());
    std::thread::spawn(move || {
        let mut tmp = [0u8; 1024];
        loop {
            match err.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    let mut g = t.lock().unwrap_or_else(|e| e.into_inner());
                    g.push_str(&String::from_utf8_lossy(&tmp[..n]));
                    if g.len() > 8000 {
                        let keep = g.len() - 8000;
                        g.drain(..keep);
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        *d.lock().unwrap_or_else(|e| e.into_inner()) = true;
    });
    (text, done)
}

struct AuthFail {
    code: Option<i32>,
    message: String,
    elapsed: Duration,
}

impl Session {
    /// With `until_stop` it also gives up when rokast is told to stop (not in the clean-up, see `stop::clean_up`).
    fn read_line(&mut self, deadline: Instant, until_stop: bool) -> Result<String, AuthFail> {
        loop {
            if let Some(i) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=i).collect();
                let line = &line[..line.len() - 1];
                return Ok(String::from_utf8_lossy(line).into_owned());
            }
            if self.pending.len() > MAX_RESPONSE {
                self.broken = true;
                return Err(self.fail("helper: response too large"));
            }
            let mut tmp = [0u8; 8192];
            match self.stdout.read(&mut tmp) {
                Ok(0) => return Err(self.fail_closed()),
                Ok(n) => self.pending.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {
                    let stopped = until_stop && stop::no_question();
                    if stopped || Instant::now() >= deadline {
                        self.end();
                        let why = if stopped { "stopped while" } else { "timed out" };
                        return Err(self.fail(&format!("helper: {why} waiting for authentication")));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(self.fail(&e.to_string())),
            }
        }
    }

    /// End the helper, or the program that still asks for the password. SIGTERM first: sudo switches the terminal's echo
    /// off while it asks, and only on again when it can end by itself. SIGTERM again and again: while sudo checks a
    /// password it only notes one, forgets it, and asks once more. A helper that pkexec has just started is root's: we may
    /// not signal it, and a wait would not end, because it goes on until its stdin closes, which is when this session is
    /// dropped.
    fn end(&mut self) {
        for _ in 0..20 {
            // SAFETY: signalling our own child by its pid; `try_wait` has just said that it is not reaped.
            if !matches!(self.child.try_wait(), Ok(None))
                || unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) } != 0
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        proc::terminate(&mut self.child, Duration::ZERO);
    }

    fn fail(&mut self, message: &str) -> AuthFail {
        let code = self.child.try_wait().ok().flatten().map(|s| proc::returncode(&s));
        AuthFail { code, message: self.decorate(message), elapsed: Duration::ZERO }
    }

    fn fail_closed(&mut self) -> AuthFail {
        let code = self.child.wait().ok().map(|s| proc::returncode(&s));
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && !*self.stderr_done.lock().unwrap_or_else(|e| e.into_inner()) {
            std::thread::sleep(Duration::from_millis(10));
        }
        AuthFail { code, message: self.decorate("helper exited before it was ready"), elapsed: Duration::ZERO }
    }

    fn decorate(&self, message: &str) -> String {
        let err = self.stderr.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let err = err.trim();
        if err.is_empty() {
            message.to_string()
        } else {
            format!("{message}: {err}")
        }
    }

    fn call(&mut self, op: &Op, timeout: Duration) -> Result<CmdResult, String> {
        let id = self.next_id;
        self.next_id += 1;
        let timeout_ms = timeout.as_millis().clamp(1, 180_000) as u64;
        let req = Request { id, timeout_ms, op: op.clone() };
        let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        line.push('\n');
        if let Err(e) = self.stdin.write_all(line.as_bytes()).and_then(|()| self.stdin.flush()) {
            self.broken = true;
            return Err(format!("helper: {e}"));
        }
        let raw = match self.read_line(Instant::now() + timeout + Duration::from_secs(2), false) {
            Ok(raw) => raw,
            Err(e) => {
                self.broken = true; // timed out or cut off: the next line read could be this request's late answer
                return Err(e.message);
            }
        };
        let resp: Response = match serde_json::from_str(&raw) {
            Ok(r) => r,
            Err(e) => {
                self.broken = true;
                return Err(format!("helper: bad response: {e}"));
            }
        };
        if resp.id != id {
            self.broken = true;
            return Err("helper: response did not match the request".into());
        }
        if !resp.error.is_empty() {
            return Err(resp.error);
        }
        Ok(CmdResult { code: resp.code, stdout: resp.stdout, stderr: resp.stderr })
    }
}

fn spawn_session(bin: &Path, prefix: &[String], env: &Env) -> Result<Session, AuthFail> {
    let started = Instant::now();
    if stop::no_question() {
        let message = "helper: stopped before asking for the password".into();
        return Err(AuthFail { code: None, message, elapsed: Duration::ZERO });
    }
    let mut cmd = Command::new(if prefix.is_empty() { bin.as_os_str() } else { std::ffi::OsStr::new(&prefix[0]) });
    if !prefix.is_empty() {
        cmd.args(&prefix[1..]);
        cmd.arg(bin);
    }
    if let Some(ask) = env.get("SUDO_ASKPASS").filter(|v| !v.is_empty()) {
        cmd.env("SUDO_ASKPASS", ask);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Err(AuthFail {
                code: None,
                message: format!("could not start {}: {e}", bin.display()),
                elapsed: started.elapsed(),
            });
        }
    };
    let stdin = child.stdin.take().ok_or_else(|| AuthFail {
        code: None,
        message: "helper: no stdin".into(),
        elapsed: started.elapsed(),
    })?;
    let stdout = child.stdout.take().ok_or_else(|| AuthFail {
        code: None,
        message: "helper: no stdout".into(),
        elapsed: started.elapsed(),
    })?;
    let stderr = child.stderr.take().ok_or_else(|| AuthFail {
        code: None,
        message: "helper: no stderr".into(),
        elapsed: started.elapsed(),
    })?;
    let (stderr, stderr_done) = drain_stderr(stderr);
    // Non-blocking so a password dialog does not stall the read. fd is the stdout pipe just created.
    set_nonblock(stdout.as_raw_fd(), true);
    let mut session =
        Session { child, stdin, stdout, pending: Vec::new(), stderr, stderr_done, next_id: 1, broken: false };
    // The dialog can stay open while the user types. The loop returns as soon as the process exits, so a
    // missing agent does not wait this long.
    match session.read_line(Instant::now() + Duration::from_secs(180), true) {
        Ok(line) if line.contains(r#""ready":true"#) => Ok(session),
        other => {
            session.end();
            Err(match other {
                Ok(_) => session.fail("helper: unexpected greeting"),
                Err(mut e) => {
                    e.elapsed = started.elapsed();
                    e
                }
            })
        }
    }
}

fn executable(p: &Path) -> Option<PathBuf> {
    (p.is_file() && paths::is_executable(p)).then(|| p.to_path_buf())
}

fn sibling_helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    executable(&exe.parent()?.join("rokast-helper"))
}

fn local_helper(env: &Env) -> Option<PathBuf> {
    if let Some(p) = sibling_helper() {
        return Some(p);
    }
    let root = env.get("ROKAST_ROOT").filter(|s| !s.is_empty())?;
    executable(&Path::new(root).join("target/release/rokast-helper"))
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The packaged helper is what polkit and sudoers name. A newer helper built next to this binary wins, so a
/// git checkout does not keep running the copy from the last `scripts/install-priv`.
fn prefer(local: PathBuf, packaged: PathBuf) -> PathBuf {
    match (mtime(&local), mtime(&packaged)) {
        (Some(l), Some(p)) if l > p => local,
        _ => packaged,
    }
}

pub fn find_helper(env: &Env) -> Option<PathBuf> {
    if let Some(p) = env.get("ROKAST_HELPER").filter(|s| !s.is_empty()) {
        return executable(Path::new(p));
    }
    match (local_helper(env), executable(Path::new(PACKAGED_HELPER))) {
        (Some(l), Some(p)) => Some(prefer(l, p)),
        (Some(l), None) => Some(l),
        (None, p) => p,
    }
}

fn sudo_prefix(env: &Env) -> Vec<String> {
    let mut a = vec!["sudo".to_string()];
    if env.get("SUDO_ASKPASS").is_some_and(|v| !v.is_empty()) {
        a.push("-A".into());
    } else if !io::stdin().is_terminal() {
        // No terminal and no askpass (doctor in CI, a cron): fail at once instead of waiting for a password.
        a.push("-n".into());
    }
    a.push("--".into());
    a
}

/// `pkexec` exit 127 within a second means no dialog was shown (no agent, or polkit is down). 126 is the
/// user dismissing a dialog that did appear: do not ask a second time through sudo.
fn pkexec_should_fall_back(err: &AuthFail) -> bool {
    err.code == Some(127) && err.elapsed < Duration::from_secs(1)
}

fn spawn_helper(env: &Env) -> Result<Session, String> {
    let helper = find_helper(env).ok_or("rokast-helper is missing (rebuild or reinstall rokast)")?;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return spawn_session(&helper, &[], env).map_err(|e| e.message);
    }
    if proc::which("pkexec", env).is_some() {
        let prefix = vec!["pkexec".into(), PKEXEC_AGENT_OFF.into()];
        match spawn_session(&helper, &prefix, env) {
            Ok(s) => return Ok(s),
            Err(e) if e.code == Some(126) => return Err(e.message),
            Err(e) if pkexec_should_fall_back(&e) => {}
            Err(e) => return Err(e.message),
        }
    }
    spawn_session(&helper, &sudo_prefix(env), env).map_err(|e| e.message)
}

fn with_session<T>(env: &Env, f: impl FnOnce(&mut Session) -> Result<T, String>) -> Result<T, String> {
    static SESSION: Mutex<Option<Session>> = Mutex::new(None);
    // A prompt nobody answered or somebody refused is not shown again: each wait is up to 3 minutes (issue #74).
    static REFUSED: OnceLock<String> = OnceLock::new();
    let mut guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        if let Some(e) = REFUSED.get() {
            return Err(e.clone());
        }
        *guard = Some(spawn_helper(env).inspect_err(|e| {
            // outside the clean-up, a failure while a stop is pending isn't remembered: the clean-up may ask, once
            if !stop::no_question() {
                let _ = REFUSED.set(e.clone());
            }
        })?);
    }
    let session = guard.as_mut().unwrap();
    match f(session) {
        Ok(v) => Ok(v),
        Err(e) => {
            if session.broken {
                session.end();
                *guard = None; // closes its stdin, which ends one that we may not signal
            } else if session.child.try_wait().ok().flatten().is_some() {
                *guard = None;
            }
            Err(e)
        }
    }
}

fn finish(shown: &str, check: bool, result: Result<CmdResult, String>) -> Result<String, String> {
    let out = result?;
    let stdout = out.stdout.trim().to_string();
    if check && out.code != 0 {
        let err = out.stderr.trim();
        return Err(format!("{shown} -> {}: {}", out.code, if err.is_empty() { &stdout } else { err }));
    }
    Ok(stdout)
}

/// Run one allow-listed `sudo …` through the session helper. `check` matches `lan::sh`: a non-zero exit is an
/// error only when it is set; the helper's refusal is always an error.
pub fn run_sudo(argv: &[&str], check: bool, timeout: Duration, env: &Env) -> Result<String, String> {
    let shown = argv.join(" ");
    let op = parse_sudo(argv).map_err(|e| format!("{shown}: {e}"))?;
    let result = with_session(env, |s| s.call(&op, timeout)).map_err(|e| format!("{shown}: {e}"));
    finish(&shown, check, result)
}

/// `sudo tee PATH`, for the supplicant conf and the debugfs EDID files.
pub fn run_write(path: &str, data: &[u8], env: &Env) -> Result<(), String> {
    let op = parse_write(path, data).map_err(|e| format!("sudo tee {path}: {e}"))?;
    let out =
        with_session(env, |s| s.call(&op, Duration::from_secs(30))).map_err(|e| format!("sudo tee {path}: {e}"))?;
    if out.code != 0 {
        return Err(format!("sudo tee {path}: {}", out.stderr.trim()));
    }
    Ok(())
}

/// An installed polkit or sudoers file, as far as this user can tell. Several distros keep the directory closed to
/// normal users (/etc/sudoers.d on Fedora, /var/lib/polkit-1 on Fedora, Debian and Ubuntu), so a file there can be
/// neither confirmed nor ruled out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installed {
    Yes,
    /// Missing, or not what rokast ships.
    No,
    Unreadable,
}

impl Installed {
    /// Two files that are both needed: one known to be bad wins over one that can't be read.
    pub fn and(self, other: Installed) -> Installed {
        match (self, other) {
            (Installed::No, _) | (_, Installed::No) => Installed::No,
            (Installed::Unreadable, _) | (_, Installed::Unreadable) => Installed::Unreadable,
            _ => Installed::Yes,
        }
    }
}

pub struct InstallStatus {
    pub helper: Option<PathBuf>,
    pub policy: Installed,
    pub rules: Installed,
    pub pkla: Installed,
    pub sudoers: Installed,
    /// This process's binary lives under `/usr/lib/rokast` (a deb, rpm or AUR install).
    pub packaged: bool,
    pub in_group: bool,
}

fn installed_file(path: &str, ok: impl Fn(&str) -> bool) -> Installed {
    installed_text(fs::read_to_string(path), ok)
}

fn installed_text(read: std::io::Result<String>, ok: impl Fn(&str) -> bool) -> Installed {
    match read {
        Ok(t) if ok(&t) => Installed::Yes,
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Installed::Unreadable,
        _ => Installed::No,
    }
}

fn policy_text_ok(text: &str) -> bool {
    text.contains(ACTION_ID)
        && text.contains("auth_admin_keep")
        && text.contains(PACKAGED_HELPER)
        && !text.contains("auth_admin</allow") // a policy without _keep would ask on every pkexec
}

fn rules_text_ok(text: &str) -> bool {
    text.contains(ACTION_ID) && text.contains("isInGroup(\"rokast\")") && text.contains("polkit.Result.YES")
}

fn pkla_text_ok(text: &str) -> bool {
    text.contains("unix-group:rokast")
        && text.contains(&format!("Action={ACTION_ID}"))
        && text.contains("ResultActive=yes")
}

fn sudoers_text_ok(text: &str) -> bool {
    if text.contains("NOPASSWD: ALL") || text.contains("NOPASSWD:ALL") {
        return false;
    }
    text.lines().any(|l| {
        let t = l.split('#').next().unwrap_or("").trim();
        t.contains("%rokast") && t.contains("NOPASSWD:") && t.contains(PACKAGED_HELPER) && !t.contains('*')
    })
}

fn sudoers_state(mode: std::io::Result<u32>, read: impl FnOnce() -> std::io::Result<String>) -> Installed {
    match mode {
        // 0440 is not world-readable; sudo ignores a looser mode. A user can stat the file and not read it.
        Ok(m) if matches!(m & 0o777, 0o440 | 0o400) => installed_text(read(), sudoers_text_ok),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Installed::Unreadable,
        _ => Installed::No,
    }
}

fn running_packaged() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| fs::canonicalize(p).ok())
        .is_some_and(|p| p.starts_with("/usr/lib/rokast"))
}

fn in_rokast_group() -> bool {
    let Ok(text) = fs::read_to_string("/etc/group") else { return false };
    let gid = text.lines().find_map(|line| {
        let mut p = line.split(':');
        (p.next()? == "rokast").then(|| p.nth(1)?.parse::<libc::gid_t>().ok()).flatten()
    });
    let Some(gid) = gid else { return false };
    // SAFETY: getgid/getgroups read this process's credentials; the buffer is 128 gids.
    unsafe {
        if libc::getgid() == gid || libc::getegid() == gid {
            return true;
        }
        let mut buf = [0 as libc::gid_t; 128];
        let n = libc::getgroups(buf.len() as i32, buf.as_mut_ptr());
        n > 0 && buf[..n as usize].contains(&gid)
    }
}

pub fn install_status(env: &Env) -> InstallStatus {
    InstallStatus {
        helper: find_helper(env),
        policy: installed_file(POLICY_PATH, policy_text_ok),
        rules: installed_file(RULES_PATH, rules_text_ok),
        pkla: installed_file(PKLA_PATH, pkla_text_ok),
        sudoers: sudoers_state(fs::metadata(SUDOERS_PATH).map(|m| m.mode()), || fs::read_to_string(SUDOERS_PATH)),
        packaged: running_packaged(),
        in_group: in_rokast_group(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allows(argv: &[&str]) {
        parse_sudo(argv).unwrap_or_else(|e| panic!("{argv:?}: {e}"));
    }

    fn rejects(argv: &[&str]) {
        assert!(parse_sudo(argv).is_err(), "{argv:?} was allowed");
    }

    #[test]
    fn vkms_is_allowed_and_nothing_else_is() {
        allows(&["sudo", "modprobe", "vkms"]);
        rejects(&["sudo", "modprobe", "vkms", "enable_cursor=1"]);
        rejects(&["sudo", "modprobe", "-r", "vkms"]);
        rejects(&["sudo", "modprobe", "evdi"]);
        let on = parse_write("/sys/class/drm/card0-Virtual-9/status", b"detect");
        assert_eq!(on, Ok(Op::VkmsStatus { card: 0, n: 9, on: true }));
        let off = parse_write("/sys/class/drm/card12-Virtual-1/status", b"off");
        assert_eq!(off, Ok(Op::VkmsStatus { card: 12, n: 1, on: false }));
        for (path, data) in [
            ("/sys/class/drm/card0-Virtual-1/status", &b"on"[..]),
            ("/sys/class/drm/card0-HDMI-A-1/status", b"off"),
            ("/sys/class/drm/card0-Virtual-1/../../x/status", b"off"),
            ("/sys/class/drm/card0-Virtual-1/enabled", b"off"),
        ] {
            assert!(parse_write(path, data).is_err(), "{path} was allowed");
        }
    }

    #[test]
    fn every_command_rokast_runs_is_allowed() {
        allows(&["sudo", "ls", "/run/wpa_supplicant"]);
        allows(&["sudo", "-A", "ls", "/run/wpa_supplicant"]);
        allows(&["sudo", "cat", "/run/rokast/supplicant.log"]);
        allows(&["sudo", "cat", "/run/rokast/pid"]);
        allows(&["sudo", "iw", "dev", "wlo1", "interface", "add", "p2p-wlo1-mir", "type", "__p2pcl"]);
        allows(&["sudo", "iw", "dev", "wlp0s20f3", "interface", "add", "p2p-wlp0s20f3x", "type", "__p2pcl"]);
        allows(&["sudo", "iw", "dev", "p2p-wlo1-mir", "set", "type", "__p2pcl"]);
        allows(&["sudo", "iw", "dev", "p2p-wlo1-mir", "set", "power_save", "off"]);
        // only off, and only on rokast's own interface
        for iface in ["wlo1", "p2p-dev-wlo1"] {
            rejects(&["sudo", "iw", "dev", iface, "set", "power_save", "off"]);
        }
        rejects(&["sudo", "iw", "dev", "p2p-wlo1-mir", "set", "power_save", "on"]);
        allows(&["sudo", "ip", "link", "set", "p2p-wlo1-mir", "address", "02:11:22:33:44:55"]);
        allows(&["sudo", "ip", "link", "set", "p2p-wlo1-mir", "up"]);
        allows(&["sudo", "rm", "-rf", "/run/rokast"]);
        allows(&["sudo", "mkdir", "-p", "-m", "0700", "/run/rokast"]);
        allows(&[
            "sudo",
            "env",
            "WPA_FORCE_P2P_GROUP=1",
            "/usr/lib/rokast/wpa_supplicant",
            "-B",
            "-K",
            "-d",
            "-t",
            "-D",
            "nl80211",
            "-i",
            "p2p-wlo1-mir",
            "-c",
            "/run/rokast/wpa.conf",
            "-f",
            "/run/rokast/supplicant.log",
            "-P",
            "/run/rokast/pid",
        ]);
        allows(&["sudo", "kill", "12345"]);
        allows(&["sudo", "dhcpcd", "-x", "p2p-wlo1-mir"]);
        allows(&["sudo", "iw", "dev", "p2p-wlo1-0", "del"]);
        allows(&["sudo", "ip", "addr", "flush", "dev", "p2p-wlo1-mir"]);
        allows(&[
            "sudo",
            "dhcpcd",
            "-4",
            "-1",
            "-t",
            "15",
            "--nogateway",
            "--noipv4ll",
            "--nohook",
            "resolv.conf",
            "p2p-wlo1-mir",
        ]);
        allows(&["sudo", "test", "-e", "/sys/kernel/debug/dri/1/HDMI-A-2/edid_override"]);
        let nm = ["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1"];
        for args in [
            vec!["status"],
            vec!["p2p_find"],
            vec!["p2p_peers"],
            vec!["p2p_stop_find"],
            vec!["p2p_peer", "4e:50:dd:21:8b:c4"],
            vec!["p2p_peer", "FIRST"],
            vec!["p2p_peer", "NEXT-4e:50:dd:21:8b:c4"],
            vec!["set", "device_name", "My Laptop"],
            vec!["set", "wifi_display", "1"],
            vec!["wfd_subelem_set", "0", "000601101c440032"],
            vec!["set", "device_type", "10-0050F204-5"],
            vec!["p2p_prov_disc", "4e:50:dd:21:8b:c4", "pbc", "join"],
            vec!["p2p_group_remove", "p2p-wlo1-0"],
        ] {
            let mut a = nm.to_vec();
            a.extend(args);
            allows(&a);
        }
        // the station socket, for a card with no p2p-dev
        allows(&["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "wlp3s0", "status"]);
        allows(&["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "wlp3s0", "p2p_find"]);
        let own = ["sudo", "wpa_cli", "-p", "/run/rokast/ctrl", "-i", "p2p-wlo1-mir"];
        for args in [
            vec!["status"],
            vec!["terminate"],
            vec!["list_networks"],
            vec!["set_network", "0", "ssid", "616263"],
            vec!["set_network", "0", "scan_ssid", "1"],
            vec!["vendor_elem_add", "13", "aabbcc"],
            vec!["wps_pbc", "any"],
            vec!["wps_pbc", "aa:bb:cc:dd:ee:ff"],
        ] {
            let mut a = own.to_vec();
            a.extend(args);
            allows(&a);
        }
    }

    #[test]
    fn anything_outside_that_list_is_rejected() {
        for argv in [
            vec!["sudo", "bash"],
            vec!["sudo", "-A", "bash", "-c", "id"],
            vec!["sudo", "rm", "-rf", "/"],
            vec!["sudo", "rm", "-rf", "/run/rokast/../../etc"],
            vec!["sudo", "tee", "/etc/shadow"],
            vec!["sudo", "ls", "/etc"],
            vec!["sudo", "cat", "/etc/shadow"],
            vec!["sudo", "cat", "/run/rokast/wpa.conf"],
            vec!["sudo", "kill", "-9"],
            vec!["sudo", "kill", "1;id"],
            vec!["sudo", "iw", "dev", "wlan0", "del"],
            vec!["sudo", "iw", "dev", "wlo1", "del"],
            vec!["sudo", "iw", "dev", "p2p-dev-wlo1", "del"],
            vec!["sudo", "ip", "link", "set", "wlan0", "address", "02:00:00:00:00:01"],
            vec!["sudo", "ip", "link", "set", "p2p-wlo1-mir", "down"],
            vec!["sudo", "ip", "addr", "flush", "dev", "wlan0"],
            vec!["sudo", "dhcpcd", "-x", "wlan0"],
            vec![
                "sudo",
                "dhcpcd",
                "-4",
                "-1",
                "-t",
                "15",
                "--nogateway",
                "--noipv4ll",
                "--nohook",
                "resolv.conf",
                "eth0",
            ],
            vec!["sudo", "mkdir", "-p", "-m", "0777", "/run/rokast"],
            vec!["sudo", "mkdir", "-p", "-m", "0700", "/tmp/rokast"],
            vec!["sudo", "test", "-e", "/etc/passwd"],
            vec!["sudo", "test", "-e", "/sys/kernel/debug/dri/1/HDMI-A-2/force"],
            vec!["sudo", "test", "-e", "/sys/kernel/debug/dri/1/../../etc/passwd"],
            vec!["sudo", "iw", "dev", "wlo1", "interface", "add", "wlan9", "type", "managed"],
            vec!["sudo", "iw", "dev", "wlo1", "interface", "add", "p2p-wlo1-mir", "type", "managed"],
            vec!["sudo", "wpa_cli", "-p", "/tmp/evil", "-i", "p2p-dev-wlo1", "status"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "../wlo1", "status"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "wlo1", "disconnect"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "wlo1", "reconfigure"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "wlo1", "p2p_connect", "aa:bb:cc:dd:ee:ff"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "wlo1", "p2p_group_remove", "wlo1"],
            vec!["sudo", "wpa_cli", "-p", "/run/rokast/ctrl", "-i", "wlo1", "status"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1", "reconfigure"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1", "save_config"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1", "set", "password", "secret"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1", "wps_pbc", "any"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1", "p2p_peer", "NEXT-zz"],
            vec!["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1", "p2p_peer", "LAST"],
            vec!["sudo", "wpa_cli", "-p", "/run/rokast/ctrl", "-i", "p2p-wlo1-mir", "p2p_find"],
            vec!["sudo", "wpa_cli", "-p", "/run/rokast/ctrl", "-i", "p2p-wlo1-mir", "set_network", "0", "ssid", "zz"],
            vec!["sudo", "wpa_cli", "-p", "/run/rokast/ctrl", "-i", "p2p-wlo1-mir", "wps_pbc", "not-a-mac"],
            vec![
                "sudo",
                "dhcpcd",
                "-4",
                "-1",
                "-t",
                "0",
                "--nogateway",
                "--noipv4ll",
                "--nohook",
                "resolv.conf",
                "p2p-wlo1-mir",
            ],
            vec![
                "sudo",
                "dhcpcd",
                "-4",
                "-1",
                "-t",
                "999",
                "--nogateway",
                "--noipv4ll",
                "--nohook",
                "resolv.conf",
                "p2p-wlo1-mir",
            ],
            vec![
                "sudo",
                "env",
                "WPA_FORCE_P2P_GROUP=1",
                "/bin/bash",
                "-B",
                "-K",
                "-d",
                "-t",
                "-D",
                "nl80211",
                "-i",
                "p2p-wlo1-mir",
                "-c",
                "/run/rokast/wpa.conf",
                "-f",
                "/run/rokast/supplicant.log",
                "-P",
                "/run/rokast/pid",
            ],
            vec![
                "sudo",
                "env",
                "WPA_FORCE_P2P_GROUP=1",
                "/usr/lib/rokast/wpa_supplicant",
                "-B",
                "-K",
                "-d",
                "-t",
                "-D",
                "nl80211",
                "-i",
                "wlan0",
                "-c",
                "/run/rokast/wpa.conf",
                "-f",
                "/run/rokast/supplicant.log",
                "-P",
                "/run/rokast/pid",
            ],
            vec![
                "sudo",
                "env",
                "WPA_FORCE_P2P_GROUP=1",
                "/usr/lib/rokast/wpa_supplicant",
                "-B",
                "-K",
                "-d",
                "-t",
                "-D",
                "nl80211",
                "-i",
                "p2p-wlo1-mir",
                "-c",
                "/tmp/wpa.conf",
                "-f",
                "/run/rokast/supplicant.log",
                "-P",
                "/run/rokast/pid",
            ],
            vec!["sudo", "sh", "-c", "id"],
            vec!["sudo"],
        ] {
            rejects(&argv);
        }
        rejects(&[
            "sudo",
            "wpa_cli",
            "-p",
            "/run/wpa_supplicant",
            "-i",
            "p2p-dev-wlo1",
            "set",
            "device_name",
            "bad\nname",
        ]);
        let long = "p".repeat(16);
        rejects(&["sudo", "iw", "dev", &long, "del"]);
    }

    #[test]
    fn kill_request_cannot_name_a_process() {
        // `sudo kill 1` is accepted only as "signal our supplicant". The pid is not part of the operation.
        assert_eq!(parse_sudo(&["sudo", "kill", "1"]).unwrap(), Op::KillOwn);
        assert!(parse_sudo(&["sudo", "kill", "-9", "1"]).is_err());
    }

    #[test]
    fn writes_are_limited_to_conf_force_and_edid() {
        let conf = own_wpa_conf();
        parse_write("/run/rokast/wpa.conf", conf.as_bytes()).unwrap();
        assert!(parse_write("/run/rokast/wpa.conf", b"ctrl_interface=/tmp/x\n").is_err());
        assert!(parse_write("/etc/shadow", b"x").is_err());
        assert!(parse_write("/run/rokast/wpa.conf", b"not the conf").is_err());
        parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/force", b"on").unwrap();
        parse_write("/sys/kernel/debug/dri/0/DP-1/force", b"unspecified").unwrap();
        assert!(parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/force", b"off").is_err());
        assert!(parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/force", b"on\n").is_err());
        assert!(parse_write("/sys/kernel/debug/dri/99/HDMI-A-2/force", b"on").is_err());
        assert!(parse_write("/sys/kernel/debug/dri/1/../../etc/passwd", b"on").is_err());
        assert!(parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/status", b"on").is_err());
        parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/edid_override", b"reset").unwrap();
        let blob = crate::edid::edid(1920, 1080).unwrap();
        parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/edid_override", &blob).unwrap();
        parse_write("/sys/kernel/debug/dri/1/DP-2/edid_override", &crate::edid::edid(1280, 720).unwrap()).unwrap();
        let mut bad = blob;
        bad[10] ^= 0xff;
        assert!(parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/edid_override", &bad).is_err());
        assert!(parse_write("/sys/kernel/debug/dri/1/HDMI-A-2/edid_override", b"hello").is_err());
    }

    #[test]
    fn interface_and_mac_rules() {
        assert!(iface_ok("wlan0") && iface_ok("wlp0s20f3") && iface_ok("p2p-wlo1-mir") && iface_ok("p2p-dev-wlp0s20"));
        assert!(
            !iface_ok("")
                && !iface_ok("wlan0 wlan1")
                && !iface_ok("../x")
                && !iface_ok("a/b")
                && !iface_ok(&"n".repeat(16))
        );
        assert!(mac_ok("4e:50:dd:21:8b:c4") && mac_ok("AA:BB:CC:DD:EE:FF"));
        assert!(!mac_ok("4e-50-dd-21-8b-c4") && !mac_ok("4e:50:dd:21:8b") && !mac_ok("not-a-mac"));
        assert!(connector_ok("HDMI-A-2") && connector_ok("DP-1") && connector_ok("DVI-D-1"));
        assert!(!connector_ok("HDMI-A-2/force") && !connector_ok("..") && !connector_ok("HDMI-A-"));
    }

    #[test]
    fn supplicant_path_shape_and_trust() {
        assert!(supplicant_shape("/usr/lib/rokast/wpa_supplicant"));
        assert!(supplicant_shape("/home/me/.local/share/rokast/supplicant/wpa_supplicant"));
        assert!(supplicant_shape("/src/vendor/hostap-src/wpa_supplicant/wpa_supplicant"));
        assert!(!supplicant_shape("/bin/bash"));
        assert!(!supplicant_shape("wpa_supplicant"));
        assert!(!supplicant_shape("/usr/lib/rokast/wpa_supplicant/../../../bin/bash"));
        assert!(!supplicant_shape("/tmp/rokast/supplicant/wpa_supplicant/../evil"));
        // A matching name under a world-writable directory is still refused.
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("rokast/supplicant/wpa_supplicant");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(supplicant_shape(&p.to_string_lossy()), "shape matches; trust must be what rejects it");
        assert!(trust_supplicant(&p, invoker_uid()).is_err());
    }

    #[test]
    fn trust_nodes() {
        let user = 1000u32;
        assert!(node_ok(0, 0o755, NodeKind::Dir, user));
        assert!(node_ok(0, 0o755, NodeKind::File, user));
        assert!(node_ok(user, 0o755, NodeKind::File, user));
        assert!(node_ok(user, 0o775, NodeKind::Dir, user), "a user's own directory may be group-writable");
        assert!(!node_ok(0, 0o777, NodeKind::Dir, user));
        assert!(!node_ok(user, 0o777, NodeKind::Dir, user), "world-writable is refused even for the owner");
        assert!(!node_ok(0, 0o775, NodeKind::Dir, user), "a root directory must not be group-writable");
        assert!(!node_ok(1001, 0o755, NodeKind::Dir, user));
        assert!(!node_ok(user, 0o775, NodeKind::File, user), "the binary itself must not be group-writable");
        assert!(!node_ok(user, 0o644, NodeKind::File, user), "not executable");
    }

    #[test]
    fn trust_problems_say_why_and_how_to_fix() {
        let user = 1000u32;
        let (why, fix) = node_problem(1001, 0o755, NodeKind::Dir, user).unwrap();
        assert_eq!(why, "owned by uid 1001, not you (uid 1000)");
        assert_eq!(fix, "sudo chown 1000");
        let (why, fix) = node_problem(user, 0o40777, NodeKind::Dir, user).unwrap();
        assert_eq!(why, "writable by every user (mode 777)");
        assert_eq!(fix, "chmod o-w");
        let (why, fix) = node_problem(0, 0o775, NodeKind::Dir, user).unwrap();
        assert_eq!(why, "owned by root and group-writable (mode 775)");
        assert_eq!(fix, "sudo chmod g-w");
        assert_eq!(node_problem(user, 0o664, NodeKind::File, user).unwrap().1, "chmod g-w");
        assert_eq!(node_problem(user, 0o644, NodeKind::File, user).unwrap().1, "chmod 755");
        assert!(node_problem(user, 0o700, NodeKind::Dir, user).is_none());
        assert_eq!(shell_quote("/home/a b/x"), "'/home/a b/x'");
        assert_eq!(shell_quote("/home/me/.local"), "/home/me/.local");
    }

    #[test]
    fn trust_lists_every_bad_component() {
        let t = tempfile::tempdir().unwrap();
        let mid = t.path().join("a");
        let p = mid.join("rokast/supplicant/wpa_supplicant");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o775)).unwrap();
        fs::set_permissions(&mid, fs::Permissions::from_mode(0o777)).unwrap();
        let e = check_supplicant_trust(&p).unwrap_err();
        assert!(e.contains(&format!("{} is writable by every user", mid.display())), "{e}");
        assert!(e.contains("fix: chmod o-w"), "{e}");
        assert!(e.contains("wpa_supplicant is group-writable"), "{e}");
    }

    #[test]
    fn newer_local_helper_beats_the_packaged_one() {
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("local");
        let packaged = t.path().join("packaged");
        fs::write(&local, b"l").unwrap();
        fs::write(&packaged, b"p").unwrap();
        fs::File::open(&local).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(prefer(local.clone(), packaged.clone()), packaged);
        fs::File::open(&local)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();
        assert_eq!(prefer(local.clone(), packaged), local);
    }

    #[test]
    fn shipped_policy_sudoers_and_rules_match_what_doctor_checks() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let policy = fs::read_to_string(root.join("packaging/polkit/io.github.papacasper.rokast.policy")).unwrap();
        let rules = fs::read_to_string(root.join("packaging/polkit/io.github.papacasper.rokast.rules")).unwrap();
        let pkla = fs::read_to_string(root.join("packaging/polkit/io.github.papacasper.rokast.pkla")).unwrap();
        let sudoers = fs::read_to_string(root.join("packaging/sudoers/rokast")).unwrap();
        assert!(policy_text_ok(&policy), "{policy}");
        assert!(rules_text_ok(&rules), "{rules}");
        assert!(pkla_text_ok(&pkla), "{pkla}");
        assert!(sudoers_text_ok(&sudoers), "{sudoers}");
        assert!(!sudoers_text_ok("%rokast ALL=(root) NOPASSWD: ALL\n"));
        assert!(!policy_text_ok("<allow_active>auth_admin</allow_active>"));
    }

    #[test]
    fn a_file_in_a_closed_directory_is_neither_installed_nor_missing() {
        let denied = || Err(std::io::Error::from(ErrorKind::PermissionDenied));
        let missing = || Err(std::io::Error::from(ErrorKind::NotFound));
        assert_eq!(installed_text(denied(), pkla_text_ok), Installed::Unreadable, "#16, #17");
        assert_eq!(installed_text(missing(), pkla_text_ok), Installed::No);
        assert_eq!(installed_text(Ok("[wrong]\n".into()), pkla_text_ok), Installed::No);
        // Fedora: /etc/sudoers.d is 0750, so even stat fails (#26)
        let stat = Err(std::io::Error::from(ErrorKind::PermissionDenied));
        assert_eq!(sudoers_state(stat, denied), Installed::Unreadable);
        assert_eq!(sudoers_state(Err(std::io::Error::from(ErrorKind::NotFound)), missing), Installed::No);
        assert_eq!(sudoers_state(Ok(0o100440), denied), Installed::Unreadable);
        assert_eq!(sudoers_state(Ok(0o100644), denied), Installed::No);
        assert_eq!(Installed::Yes.and(Installed::Unreadable), Installed::Unreadable);
        assert_eq!(Installed::Unreadable.and(Installed::No), Installed::No);
    }

    /// A fake helper (sh): greets, answers request 1 with a 200 KB stdout, then answers request 2 as id 99.
    fn fake_helper() -> Session {
        let script = r#"printf '{"ready":true}\n'
read -r _; printf '{"id":1,"ok":true,"code":0,"stdout":"%s","stderr":"","error":""}\n' "$(head -c 200000 /dev/zero | tr '\0' x)"
read -r _; printf '{"id":99,"ok":true,"code":0,"stdout":"","stderr":"","error":""}\n'
read -r _"#;
        let prefix = ["sh".to_string(), "-c".into(), script.into()];
        spawn_session(Path::new("fake-helper"), &prefix, &Env::new()).unwrap_or_else(|e| panic!("{}", e.message))
    }

    #[test]
    fn a_long_reply_is_read_and_an_out_of_step_session_is_dropped() {
        let mut s = fake_helper();
        // a supplicant log after a few failed joins is far over 64 KB (#16: "helper: response too large")
        let r = s.call(&Op::ReadLog, Duration::from_secs(5)).unwrap();
        assert_eq!(r.stdout.len(), 200_000);
        assert!(!s.broken);
        assert_eq!(
            s.call(&Op::ReadLog, Duration::from_secs(5)).unwrap_err(),
            "helper: response did not match the request"
        );
        assert!(s.broken, "with_session starts a new helper instead of reusing this one");
        let _ = s.child.kill();
        let _ = s.child.wait();
    }

    #[test]
    fn request_roundtrip_rejects_an_unknown_op() {
        let op = parse_sudo(&["sudo", "wpa_cli", "-p", "/run/wpa_supplicant", "-i", "p2p-dev-wlo1", "status"]).unwrap();
        let back: Op = serde_json::from_str(&serde_json::to_string(&op).unwrap()).unwrap();
        assert_eq!(back, op);
        assert!(serde_json::from_str::<Op>(r#"{"op":"exec","cmd":"bash"}"#).is_err());
    }

    #[test]
    fn helper_rejects_a_parsed_but_illegal_request_without_running_it() {
        // `execute` vets before it looks for a binary. `reconfigure` never becomes a process.
        let op = Op::Wpa { own: false, iface: "p2p-dev-wlo1".into(), args: vec!["reconfigure".into()] };
        let err = execute(&op, Duration::from_secs(1)).unwrap_err();
        assert!(err.starts_with("rejected:"), "{err}");
    }
}
