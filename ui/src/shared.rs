//! The settings the app and `rokast start` share: rokast.conf (GitHub issue #19). A value set in rokast.conf is what
//! the app shows; on Start the app writes back what you changed, keeping every other line and comment. ui.json only
//! keeps what rokast.conf does not set, and the app's own window choices.

use crate::config::{config_home, conf_file, Prefs};
use crate::{fit, sound};
use std::path::PathBuf;

pub const BITRATES: [&str; 8] = ["2M", "3M", "4M", "5M", "6M", "8M", "12M", "20M"]; // order: config.rs Prefs.rates
const RES_DEFAULT: &str = "1080p30,720p60,720p30"; // the CLI's own default (conf.rs)
/// The "Quality" entries and the RES each one stands for.
pub const RES: [(&str, &str); 4] = [
    ("Best available", RES_DEFAULT),
    ("1080p 30 fps", RES_DEFAULT),
    ("720p 60 fps", "720p60,720p30"),
    ("720p 30 fps", "720p30"),
];

/// A KEY=value from rokast.conf as the CLI reads it (`#` starts a comment, the last one wins); None when unset or
/// empty.
pub fn lookup(conf: &str, key: &str) -> Option<String> {
    conf.lines()
        .filter_map(|l| l.split('#').next()?.split_once('='))
        .rfind(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// What the file sets replaces the app's remembered choice. A RES or BITRATE the lists don't have gets its own entry
/// (custom_res, custom_rate) after them, so it is shown and left alone.
pub fn overlay(p: &mut Prefs, conf: &str) {
    p.bitrate = if (p.bitrate as usize) < BITRATES.len() { p.bitrate } else { 6 };
    p.res = if (p.res as usize) < RES.len() { p.res } else { 0 };
    for (key, field) in [("TARGET", &mut p.target), ("TV_MAC", &mut p.tv_mac), ("NAME", &mut p.name), ("MONITOR", &mut p.monitor)] {
        if let Some(v) = lookup(conf, key) {
            *field = v;
        }
    }
    if let Some(v) = lookup(conf, "BITRATE") {
        match BITRATES.iter().position(|b| *b == v) {
            Some(i) => p.bitrate = i as u32,
            None => (p.bitrate, p.custom_rate) = (BITRATES.len() as u32, v),
        }
    }
    if let Some(v) = lookup(conf, "RES") {
        if RES[p.res as usize].1 != v {
            match RES.iter().position(|r| r.1 == v) {
                Some(i) => p.res = i as u32,
                None => (p.res, p.custom_res) = (RES.len() as u32, v),
            }
        }
    }
    p.sound = sound::from_prefs(&p.sound, p.audio);
    if let Some(v) = lookup(conf, "AUDIO") {
        // the CLI also takes 1/0 and any case
        p.sound = match v.to_lowercase().as_str() {
            "1" | "tv" => "tv".into(),
            "0" | "off" => "off".into(),
            "both" => "both".into(),
            _ => v,
        };
    }
    p.audio = p.sound != "off";
    if let Some(v) = lookup(conf, "FIT") {
        p.fill = v == fit::value(true);
    }
    if let Some(v) = lookup(conf, "SCREEN") {
        p.extend = v == fit::screen(true);
    }
    if let Some(v) = lookup(conf, "FPS") {
        p.smooth = v == fit::fps(true);
    }
    if lookup(conf, "AUDIO_DELAY").is_some() {
        p.audio_delay = None; // the slider starts from the file's value
    }
}

/// Each shared setting as rokast.conf writes it, with the CLI's default; None: the app has no say (slider not moved).
fn values(p: &Prefs) -> [(&'static str, Option<String>, &'static str); 11] {
    let rate = BITRATES.get(p.bitrate as usize).map_or_else(|| p.custom_rate.clone(), |b| b.to_string());
    let res = RES.get(p.res as usize).map_or_else(|| p.custom_res.clone(), |r| r.1.to_string());
    [
        ("TARGET", Some(p.target.clone()), ""),
        ("TV_MAC", Some(p.tv_mac.clone()), ""),
        ("NAME", Some(p.name.clone()), ""),
        ("MONITOR", Some(p.monitor.clone()), ""),
        ("BITRATE", Some(rate), "12M"),
        ("RES", Some(res), RES_DEFAULT),
        ("AUDIO", Some(p.sound.clone()), "tv"),
        ("FIT", Some(fit::value(p.fill).into()), "bars"),
        ("SCREEN", Some(fit::screen(p.extend).into()), "mirror"),
        ("FPS", Some(fit::fps(p.smooth).into()), "tv"),
        ("AUDIO_DELAY", p.audio_delay.map(|ms| ms.to_string()), "0"),
    ]
}

/// Once, on the first run that shares the file: a copy of the example sets most keys to their defaults, so there a
/// remembered choice still counts. A line with any other value was edited, and wins.
pub fn adopt(remembered: &Prefs, conf: &str) -> Vec<(&'static str, String)> {
    let mut p = remembered.clone();
    overlay(&mut p, ""); // an older ui.json's values as the current lists count them
    values(&p)
        .into_iter()
        .filter_map(|(key, value, default)| {
            value.filter(|v| !v.is_empty() && v != default && lookup(conf, key).as_deref() == Some(default)).map(|v| (key, v))
        })
        .collect()
}

/// The lines to change: what was changed in the app (`loaded`: what it showed before), and remembered choices the file
/// does not set yet. A value edited in the file while the app was open is left alone.
pub fn changes(loaded: &Prefs, now: &Prefs, conf: &str) -> Vec<(&'static str, String)> {
    values(loaded)
        .into_iter()
        .zip(values(now))
        .filter_map(|((_, before, _), (key, after, default))| {
            let after = after?;
            let set = lookup(conf, key);
            let changed = before.as_ref() != Some(&after) && after != set.as_deref().unwrap_or(default);
            (changed || (set.is_none() && after != default)).then_some((key, after))
        })
        .collect()
}

/// The file's text with those values: the line that counts is replaced (its comment stays), else one is added. A value
/// the file format cannot hold (`#`, a line break) is left to the environment.
pub fn edit(conf: &str, changes: &[(&str, String)]) -> String {
    let mut lines: Vec<String> = conf.lines().map(String::from).collect();
    for (key, value) in changes.iter().filter(|(_, v)| !v.contains(['#', '\n', '\r'])) {
        let found = lines
            .iter()
            .rposition(|l| l.split('#').next().and_then(|l| l.split_once('=')).is_some_and(|(k, _)| k.trim() == *key));
        match found {
            Some(i) => {
                let comment = lines[i].find('#').map(|at| {
                    let gap = lines[i][..at].len() - lines[i][..at].trim_end().len();
                    format!("{}{}", " ".repeat(gap.max(1)), &lines[i][at..])
                });
                lines[i] = format!("{key}={value}{}", comment.unwrap_or_default());
            }
            None => lines.push(format!("{key}={value}")),
        }
    }
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// rokast.conf's text, "" when there is none yet.
pub fn read() -> std::io::Result<String> {
    match std::fs::read_to_string(conf_file()) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        r => r,
    }
}

/// Write the changes to the user's rokast.conf (through a symlink, keeping its permissions). A file that cannot be
/// read is never overwritten.
pub fn save(changes: &[(&str, String)]) -> std::io::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let user = std::env::var_os("ROKAST_CONFIG").map_or_else(|| config_home().join("rokast/rokast.conf"), PathBuf::from);
    let path = user.canonicalize().unwrap_or(user);
    let text = edit(&read()?, changes);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("conf.new");
    std::fs::write(&tmp, text)?;
    if let Ok(meta) = std::fs::metadata(&path) {
        std::fs::set_permissions(&tmp, meta.permissions())?;
    }
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "# mine\nBITRATE=5M   # for this Wi-Fi\nAUDIO=tv\nNAME=my-laptop\nTARGET=\n";

    fn app() -> Prefs {
        Prefs { bitrate: 2, rates: 2, audio: true, sound: "both".into(), name: "laptop-app".into(), ..Default::default() }
    }

    fn shown(conf: &str) -> Prefs {
        let mut p = app();
        overlay(&mut p, conf);
        p
    }

    #[test]
    fn the_file_beats_the_remembered_choice() {
        let p = shown(CONF);
        assert_eq!((p.bitrate, p.sound.as_str(), p.name.as_str()), (3, "tv", "my-laptop"));
        assert_eq!(changes(&p, &p, CONF), [], "nothing changed in the app: nothing written");
    }

    #[test]
    fn a_remembered_choice_replaces_only_a_default_line_the_first_time() {
        // AUDIO=tv is the example's line; BITRATE=5M and NAME were edited
        assert_eq!(adopt(&app(), CONF), [("AUDIO", "both".to_string())]);
        assert_eq!(adopt(&app(), ""), [], "nothing set: changes() fills it on Start");
    }

    #[test]
    fn a_change_in_the_app_is_written_and_comments_stay() {
        let loaded = shown(CONF);
        let now = Prefs { bitrate: 5, target: "Living Room".into(), ..loaded.clone() };
        let c = changes(&loaded, &now, CONF);
        assert_eq!(c, [("TARGET", "Living Room".to_string()), ("BITRATE", "8M".to_string())]);
        assert_eq!(edit(CONF, &c), "# mine\nBITRATE=8M   # for this Wi-Fi\nAUDIO=tv\nNAME=my-laptop\nTARGET=Living Room\n");
    }

    #[test]
    fn remembered_choices_fill_a_file_that_does_not_set_them() {
        let p = shown("");
        let c = changes(&p, &p, "");
        assert_eq!(c, [("NAME", "laptop-app".into()), ("BITRATE", "4M".into()), ("AUDIO", "both".into())]);
        assert_eq!(edit("", &c), "NAME=laptop-app\nBITRATE=4M\nAUDIO=both\n");
    }

    #[test]
    fn values_the_lists_do_not_have_are_kept() {
        let conf = "BITRATE=7M\nRES=1080p30\nAUDIO_DELAY=-800\n";
        let p = shown(conf);
        assert_eq!((p.bitrate as usize, p.res as usize), (BITRATES.len(), RES.len()));
        assert!(changes(&p, &p, conf).iter().all(|(k, _)| !["BITRATE", "RES", "AUDIO_DELAY"].contains(k)));
        let now = Prefs { bitrate: 0, audio_delay: Some(-500), ..p.clone() };
        let c = changes(&p, &now, conf);
        assert!(c.contains(&("BITRATE", "2M".into())) && c.contains(&("AUDIO_DELAY", "-500".into())));
    }

    #[test]
    fn an_edit_made_while_the_app_was_open_stays() {
        let loaded = shown(CONF);
        assert_eq!(changes(&loaded, &loaded, "BITRATE=12M\nAUDIO=off\nNAME=den\n"), []);
    }

    #[test]
    fn a_setting_the_app_does_not_show_stays() {
        let conf = "LINK=lan   # by cable\nBITRATE=5M\n";
        let loaded = shown(conf);
        let c = changes(&loaded, &Prefs { bitrate: 5, ..loaded.clone() }, conf);
        assert!(!c.iter().any(|(k, _)| *k == "LINK"));
        assert!(edit(conf, &c).starts_with("LINK=lan   # by cable\nBITRATE=8M\n"));
    }

    #[test]
    fn a_value_the_file_cannot_hold_is_not_written() {
        assert_eq!(edit("NAME=a\n", &[("NAME", "PC #2".into())]), "NAME=a\n");
    }
}
