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

/// The zone that the firewalld rule makes. Not `rokast`: the rule of 0.10.1-alpha.7 left an empty zone of that name behind.
/// Older versions of firewalld take 17 characters at most.
const ZONE: &str = "rokast-mirror";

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
            // a rich rule can't name an interface, so the interface gets a zone of its own. It has to be a new one: in a
            // zone that is there already, the port would open for everything else in it too. firewall-cmd takes one kind
            // of --add- option per call.
            (Firewall::Firewalld, From::Iface(i)) => format!(
                "sudo firewall-cmd --permanent --new-zone={ZONE} && \
                 sudo firewall-cmd --permanent --zone={ZONE} --add-interface={i} && \
                 sudo firewall-cmd --permanent --zone={ZONE} --add-port=7236/tcp && \
                 sudo firewall-cmd --reload"
            ),
            (Firewall::Firewalld, From::Tv(ip)) => format!(
                "sudo firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address={ip} port port=7236 \
                 protocol=tcp accept' && sudo firewall-cmd --reload"
            ),
        }
    }

    /// What to know before running `rule`, to be printed in front of it.
    pub fn note(self, from: From) -> String {
        match (self, from) {
            (Firewall::Firewalld, From::Iface(_)) => format!(
                " (NAME_CONFLICT means that the zone {ZONE} is there already and nothing was changed. If it holds only what \
                 this command put there, delete it with `sudo firewall-cmd --permanent --delete-zone={ZONE}` and run this \
                 again. Otherwise leave it alone and put another name in, at all three places)"
            ),
            _ => String::new(),
        }
    }
}

/// For the error when the TV never connected ("" with no known firewall on).
pub fn hint(from: From) -> String {
    active().map_or_else(String::new, |f| {
        format!("; {} is on here and may keep the TV out. To let it in{}: {}", f.name(), f.note(from), f.rule(from))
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
        assert!(zone.contains("--zone=rokast-mirror --add-interface=p2p-wlp1s0-mir"), "{zone}");
        assert!(zone.contains("--zone=rokast-mirror --add-port=7236/tcp"), "{zone}");
        assert!(Firewall::Firewalld.rule(From::Tv("192.0.2.10")).contains("source address=192.0.2.10 port port=7236"));
    }

    /// Runs `line` with a stand-in for `sudo firewall-cmd` that keeps each permanent zone as a file in `zones`, and what
    /// the last reload took over in `live`. It has firewalld's rules and exit codes: one kind of --add- option per call
    /// (2), no zone twice (26), no zone that is not there (112), no interface in two zones (18). `broken` is the exit
    /// code of --new-zone when it fails for another reason. Returns the exit code.
    fn firewalld(dir: &std::path::Path, line: &str, broken: u8) -> i32 {
        let fake = r#"sudo() {
            for a; do case $a in --*zone=*) z=zones/${a#*=} ;; --add-*) add=${a#--add-} ;; esac; done
            case "$*" in
                *--add-*--add-*) return 2 ;;
                *--reload) rm -rf live; cp -r zones live ;;
                *--new-zone=*) [ $broken = 0 ] || return $broken; [ ! -e $z ] || return 26; : > $z ;;
                *--delete-zone=*) rm $z ;;
                *) [ -e $z ] || return 112
                   if grep -qx "$add" $z; then return 0; fi
                   case $add in interface=*) if grep -rqx "$add" zones; then return 18; fi ;; esac
                   echo "$add" >> $z ;;
            esac
        }"#;
        let zones = dir.join("zones");
        std::fs::create_dir_all(zones).unwrap();
        let script = format!("cd '{}' || exit 99\nbroken={broken}\n{fake}\n{line}", dir.display());
        proc::returncode(&proc::run(&["sh", "-c", &script], &[], Duration::from_secs(10)).unwrap().status)
    }

    const OURS: &str = "interface=p2p-wlp1s0-mir\nport=7236/tcp\n";

    #[test]
    fn the_firewalld_zone_line_opens_the_port_once_and_can_start_over() {
        let t = tempfile::tempdir().unwrap();
        let (d, from) = (t.path(), From::Iface("p2p-wlp1s0-mir"));
        let live = || std::fs::read_to_string(d.join("live/rokast-mirror")).unwrap_or_default();
        let rule = Firewall::Firewalld.rule(from);
        // alpha.7's own command: it stops after its first step
        let old = "sudo firewall-cmd --permanent --new-zone=rokast && sudo firewall-cmd --permanent --zone=rokast \
                   --add-interface=p2p-wlp1s0-mir --add-port=7236/tcp && sudo firewall-cmd --reload";
        assert_eq!(firewalld(d, old, 0), 2);
        assert_eq!((firewalld(d, &rule, 0), live().as_str()), (0, OURS));
        assert_eq!((firewalld(d, &rule, 0), live().as_str()), (26, OURS));
        // the note names the line that starts over, here after a run that was stopped half way
        let note = Firewall::Firewalld.note(from);
        let delete = note.split('`').nth(1).unwrap();
        assert_eq!(firewalld(d, &format!("{delete} && sudo firewall-cmd --reload"), 0), 0);
        assert_eq!(live(), "");
        assert_eq!(firewalld(d, rule.split(" && ").next().unwrap(), 0), 0);
        assert_eq!((firewalld(d, &rule, 0), live().as_str()), (26, ""));
        assert_eq!(firewalld(d, delete, 0), 0);
        assert_eq!((firewalld(d, &rule, 0), live().as_str()), (0, OURS));
        // the other rules make no zone
        assert_eq!(Firewall::Firewalld.note(From::Tv("192.0.2.10")), "");
        assert_eq!(Firewall::Ufw.note(from), "");
    }

    #[test]
    fn the_firewalld_zone_line_changes_nothing_in_a_zone_that_is_there() {
        let rule = Firewall::Firewalld.rule(From::Iface("p2p-wlp1s0-mir"));
        for zone in ["", "interface=eth0\n", "source=10.0.0.0/8\n", "port=7236/tcp\nsource=10.0.0.0/8\n", OURS] {
            let t = tempfile::tempdir().unwrap();
            let file = t.path().join("zones/rokast-mirror");
            std::fs::create_dir(t.path().join("zones")).unwrap();
            std::fs::write(&file, zone).unwrap();
            assert_eq!(firewalld(t.path(), &rule, 0), 26, "{zone}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), zone);
            assert!(!t.path().join("live").exists(), "reloaded, zone: {zone}");
        }
        // --new-zone fails for another reason, and the interface is in another zone: nothing is opened
        let t = tempfile::tempdir().unwrap();
        assert_eq!(firewalld(t.path(), &rule, 252), 252);
        assert!(!t.path().join("zones/rokast-mirror").exists());
        std::fs::write(t.path().join("zones/home"), "interface=p2p-wlp1s0-mir\n").unwrap();
        assert_eq!(firewalld(t.path(), &rule, 0), 18);
        assert!(!t.path().join("live").exists());
    }

    #[test]
    fn the_note_spares_a_zone_with_other_settings() {
        let from = From::Iface("p2p-wlp1s0-mir");
        let (note, rule) = (Firewall::Firewalld.note(from), Firewall::Firewalld.rule(from));
        assert!(note.contains("If it holds only what this command put there, delete it"), "{note}");
        assert!(note.contains("Otherwise leave it alone and put another name in, at all three places"), "{note}");
        assert_eq!(rule.matches(ZONE).count(), 3);
        // with another name in, the rule works beside the zone that is there
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("zones")).unwrap();
        std::fs::write(t.path().join("zones").join(ZONE), "interface=eth0\n").unwrap();
        assert_eq!(firewalld(t.path(), &rule.replace(ZONE, "tv"), 0), 0);
        assert_eq!(std::fs::read_to_string(t.path().join("live").join(ZONE)).unwrap(), "interface=eth0\n");
        assert_eq!(std::fs::read_to_string(t.path().join("live/tv")).unwrap(), OURS);
    }
}
