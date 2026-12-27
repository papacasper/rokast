//! Where the rokast CLI lives, how to run it, its config file, and the UI's remembered choices.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Prefs {
    pub target: String,
    pub res: u32,
    /// Position in the app's bitrate list (main.rs BITRATES); which list it counts in is `rates`.
    pub bitrate: u32,
    /// 0: saved by an app whose list was 4/8/12/20 Mbit/s; 1: 2/3/4/8/12/20 (2 and 3 added for weak Wi-Fi);
    /// 2: 2/3/4/5/6/8/12/20 (5 and 6 added for Wi-Fi where 4 is soft and 8 stutters, #19).
    #[serde(default)]
    pub rates: u32,
    pub audio: bool,
    /// AUDIO value (tv, both, off, app:<x>, device:<sink>); empty in pre-0.6 prefs: `audio` decides.
    #[serde(default)]
    pub sound: String,
    #[serde(default)]
    pub name: String,
    /// The TV's Wi-Fi MAC as typed, for a TV that is not on this network (TV_MAC); empty: the TV is on the network.
    #[serde(default)]
    pub tv_mac: String,
    #[serde(default)]
    pub monitor: String,
    /// FIT=match ("Fill the TV")
    #[serde(default)]
    pub fill: bool,
    /// SCREEN=extend ("TV as a second screen")
    #[serde(default)]
    pub extend: bool,
    /// FPS=60 ("Smooth motion")
    #[serde(default)]
    pub smooth: bool,
    /// AUDIO_DELAY in ms ("Sound timing"); None until the slider is moved (rokast.conf's value applies).
    #[serde(default)]
    pub audio_delay: Option<i32>,
    /// Window size and the Details pane, as the user left them (0 = default size).
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    #[serde(default)]
    pub details: bool,
    /// The choices remembered before rokast.conf was shared have been carried into it (shared.rs `adopt`).
    #[serde(default)]
    pub shared: bool,
    /// A BITRATE or RES from rokast.conf that the dropdown's own entries don't cover (shared.rs).
    #[serde(skip)]
    pub custom_rate: String,
    #[serde(skip)]
    pub custom_res: String,
}

pub fn rokast_script() -> PathBuf {
    if let Ok(p) = std::env::var("ROKAST") {
        return p.into();
    }
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_default();
    exe.ancestors()
        .map(|d| d.join("scripts/rokast"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| "rokast".into())
}

pub fn rokast_cmd(args: &[&str]) -> Command {
    let script = rokast_script();
    let mut c = Command::new(&script);
    c.args(args).stdin(Stdio::null());
    // No terminal to type a password into. Polkit asks once per mirror when it can; this is the
    // sudo fallback (a no-op when the rokast group is allowed through sudoers).
    if std::env::var_os("SUDO_ASKPASS").is_none() {
        if let Some(askpass) = script.parent().map(|d| d.join("askpass")).filter(|p| p.is_file()) {
            c.env("SUDO_ASKPASS", askpass);
        }
    }
    c
}

pub fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
}

pub fn prefs_path() -> PathBuf {
    config_home().join("rokast/ui.json")
}

/// The app's choices with what rokast.conf sets on top (shared.rs): what the window shows.
pub fn load_prefs() -> Prefs {
    let mut p = load_ui();
    let mut conf = crate::shared::read();
    if let (false, Ok(text)) = (p.shared, &conf) {
        if crate::shared::save(&crate::shared::adopt(&p, text)).is_ok() {
            p.shared = true;
            update_prefs(|u| u.shared = true);
            conf = crate::shared::read();
        }
    }
    crate::shared::overlay(&mut p, &conf.unwrap_or_default());
    p
}

/// ui.json alone.
fn load_ui() -> Prefs {
    std::fs::read_to_string(prefs_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .map(migrate)
        .unwrap_or(Prefs { bitrate: 5, rates: 2, audio: true, ..Default::default() })
}

/// A saved bitrate position from an older list points at the same rate in the current one.
fn migrate(mut p: Prefs) -> Prefs {
    if p.rates == 0 {
        p.bitrate += 2; // 4/8/12/20 -> 2/3/4/8/12/20: 2 entries in front
        p.rates = 1;
    }
    if p.rates == 1 {
        if p.bitrate >= 3 {
            p.bitrate += 2; // 8/12/20 move behind the new 5 and 6
        }
        p.rates = 2;
    }
    p
}

pub fn save_prefs(p: &Prefs) {
    let path = prefs_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(s) = serde_json::to_string_pretty(p) {
        let _ = std::fs::write(path, s);
    }
}

/// Change some remembered choices, keeping the rest.
pub fn update_prefs(f: impl FnOnce(&mut Prefs)) {
    let mut p = load_ui();
    f(&mut p);
    save_prefs(&p);
}

/// rokast.conf as the CLI finds it: $ROKAST_CONFIG, else ~/.config/rokast/rokast.conf,
/// else the pre-0.2 in-tree config/rokast.conf (the CLI migrates it on its next run).
pub fn conf_file() -> PathBuf {
    if let Some(p) = std::env::var_os("ROKAST_CONFIG") {
        return p.into();
    }
    let p = config_home().join("rokast/rokast.conf");
    if p.exists() {
        return p;
    }
    rokast_script().parent().map(|d| d.join("../config/rokast.conf")).unwrap_or(p)
}

/// A KEY=value from rokast.conf (the last one wins; `#` starts a comment), empty when unset.
pub fn conf_value(key: &str) -> String {
    let conf = conf_file();
    crate::shared::lookup(&std::fs::read_to_string(conf).unwrap_or_default(), key).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_bitrate_choice_keeps_its_rate() {
        let old: Prefs = serde_json::from_str(r#"{"target":"Living Room","res":0,"bitrate":1,"audio":true}"#).unwrap();
        let p = migrate(old);
        assert_eq!((p.bitrate, p.rates), (5, 2)); // 8M in 4/8/12/20 is 8M in 2/3/4/5/6/8/12/20
        let again = migrate(p);
        assert_eq!(again.bitrate, 5, "migrates once");
    }

    #[test]
    fn six_entry_bitrate_choice_keeps_its_rate() {
        let at = |bitrate| migrate(Prefs { bitrate, rates: 1, ..Default::default() }).bitrate;
        // 2/3/4/8/12/20 -> 2/3/4/5/6/8/12/20
        assert_eq!([at(0), at(1), at(2), at(3), at(4), at(5)], [0, 1, 2, 5, 6, 7]);
    }
}
