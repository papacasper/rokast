//! rokast-core: everything `rokast` does that isn't the command line. Ported module by module from the Python
//! version (docs/plan-rust.md); tests/parity holds its answers.
pub mod audio;
pub mod capture;
pub mod channel;
pub mod conf;
pub mod ctrl;
pub mod edid;
pub mod extend;
pub mod firewall;
pub mod fit;
#[cfg(target_os = "freebsd")]
pub mod freebsd;
pub mod joinlog;
pub mod known;
pub mod lan;
pub mod link;
pub mod oss;
pub mod over_lan;
pub mod p2p;
pub mod paths;
pub mod playing;
pub mod privops;
pub mod proc;
pub mod pyfmt;
pub mod rtcp;
pub mod rtsp;
pub mod selftest;
pub mod selfupdate;
pub mod send;
pub mod session;
pub mod sessionlog;
pub mod stop;
pub mod timing;
pub mod update;
mod virt;
pub mod wayland;
pub mod wfd;

use std::collections::BTreeMap;

/// The environment as a map, so everything that reads it is testable without touching the real one.
pub type Env = BTreeMap<String, String>;

/// Whether this system can do Wi-Fi Direct at all: FreeBSD's Wi-Fi has no P2P mode.
pub const WIFI_DIRECT: bool = !cfg!(target_os = "freebsd");

/// The process environment.
pub fn env() -> Env {
    std::env::vars().collect()
}
