//! Which firewall is on here, and the narrow rule that lets the TV reach TCP port 7236. rokast only prints the rule;
//! it never changes a firewall. Nothing here needs root.
use crate::proc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firewall {
    Ufw,
    Firewalld,
}

/// Where the TV comes in from.
#[derive(Debug, Clone, Copy)]
pub enum From<'a> {
    /// Wi-Fi Direct: the group's interface
    Iface(&'a str),
    /// the home network: the TV's address
    Tv(&'a str),
}

/// ufw's own on/off switch. `ufw status` needs root; /etc/ufw/ufw.conf can be read by anyone.
fn ufw_enabled(conf: &str) -> bool {
    conf.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"))
}

/// The firewall that is on. None: neither, or it can't be told (plain nftables rules, no systemd).
pub fn active() -> Option<Firewall> {
    if cfg!(target_os = "freebsd") {
        return None; // pf and ipfw: only root can ask whether they are on
    }
    if ufw_enabled(&std::fs::read_to_string("/etc/ufw/ufw.conf").unwrap_or_default()) {
        return Some(Firewall::Ufw);
    }
    // not firewall-cmd: that can ask for a password
    proc::run(&["systemctl", "is-active", "--quiet", "firewalld"], &[], Duration::from_secs(5))
        .is_some_and(|o| o.ok())
        .then_some(Firewall::Firewalld)
}

impl Firewall {
    pub fn name(self) -> &'static str {
        match self {
            Firewall::Ufw => "ufw",
            Firewall::Firewalld => "firewalld",
        }
    }

    /// The command that lets in the TV's connection, and nothing else.
    pub fn rule(self, from: From) -> String {
        match (self, from) {
            (Firewall::Ufw, From::Iface(i)) => format!("sudo ufw allow in on {i} to any port 7236 proto tcp"),
            (Firewall::Ufw, From::Tv(ip)) => format!("sudo ufw allow proto tcp from {ip} to any port 7236"),
            // a rich rule can't name an interface, so the interface gets a zone of its own
            (Firewall::Firewalld, From::Iface(i)) => format!(
                "sudo firewall-cmd --permanent --new-zone=rokast && \
                 sudo firewall-cmd --permanent --zone=rokast --add-interface={i} --add-port=7236/tcp && \
                 sudo firewall-cmd --reload"
            ),
            (Firewall::Firewalld, From::Tv(ip)) => format!(
                "sudo firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address={ip} port port=7236 \
                 protocol=tcp accept' && sudo firewall-cmd --reload"
            ),
        }
    }
}

/// For the error when the TV never connected ("" with no known firewall on).
pub fn hint(from: From) -> String {
    active().map_or_else(String::new, |f| {
        format!("; {} is on here and may keep the TV out. To let it in: {}", f.name(), f.rule(from))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ufws_switch() {
        assert!(ufw_enabled("# /etc/ufw/ufw.conf\n\nENABLED=yes\nLOGLEVEL=low\n"));
        assert!(!ufw_enabled("# Set to yes to start on boot. ENABLED=yes\nENABLED=no\nLOGLEVEL=low\n"));
        assert!(!ufw_enabled(""));
    }

    #[test]
    fn rules_name_only_the_tv_and_the_port() {
        assert_eq!(
            Firewall::Ufw.rule(From::Iface("p2p-wlp1s0-mir")),
            "sudo ufw allow in on p2p-wlp1s0-mir to any port 7236 proto tcp"
        );
        assert_eq!(
            Firewall::Ufw.rule(From::Tv("192.0.2.10")),
            "sudo ufw allow proto tcp from 192.0.2.10 to any port 7236"
        );
        let zone = Firewall::Firewalld.rule(From::Iface("p2p-wlp1s0-mir"));
        assert!(zone.contains("--zone=rokast --add-interface=p2p-wlp1s0-mir --add-port=7236/tcp"), "{zone}");
        assert!(Firewall::Firewalld.rule(From::Tv("192.0.2.10")).contains("source address=192.0.2.10 port port=7236"));
    }
}
