//! rokast.conf: defaults, the KEY=value file, environment overrides.
//! The app reads and writes the same file (ui/src/shared.rs).
use crate::pyfmt::{is_printable, repr};
use crate::{wayland, Env};
use std::collections::BTreeMap;

pub type Conf = BTreeMap<String, String>;

pub const DEFAULTS: [(&str, &str); 22] = [
    ("TARGET", ""),
    ("TV_MAC", ""),
    ("LINK", "direct"),
    ("BITRATE", "12M"),
    ("SENDER", "ffmpeg"),
    ("ENCODER", "auto"),
    ("VAAPI_DEVICE", "auto"),
    ("AUDIO", "tv"),
    ("DISPLAY", ":0"),
    ("RES", "1080p30,720p60,720p30"),
    ("NAME", ""),
    ("CAPTURE", "auto"),
    ("MONITOR", ""),
    ("FIT", "bars"),
    ("FPS", "tv"),
    ("AUDIO_DELAY", "0"),
    ("SKIP_FIRST_SOUND", "0"),
    ("SCREEN", "mirror"),
    ("EXTEND_SIDE", "right"),
    ("CHECK_UPDATES", "1"),
    ("AUTO_UPDATE", "0"),
    ("UPDATE_CHANNEL", "stable"),
];

/// Defaults, then the file's KEY=value lines (`#` starts a comment), then the environment for known keys. NAME is
/// left as written; the caller fills an empty one with default_name().
pub fn parse(text: Option<&str>, env: &Env) -> Conf {
    let mut conf: Conf = DEFAULTS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    for ln in text.unwrap_or("").lines() {
        let ln = ln.split('#').next().unwrap_or("").trim();
        if let Some((k, v)) = ln.split_once('=') {
            conf.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let known: Vec<String> = conf.keys().cloned().collect();
    for k in known {
        if let Some(v) = env.get(&k) {
            conf.insert(k, v.clone());
        }
    }
    let name = clean_name(&conf["NAME"]);
    conf.insert("NAME".into(), name);
    conf
}

/// Python's str.strip() whitespace set.
fn strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// The name the TV shows: printable, at most 32 bytes (the Wi-Fi Direct device-name limit), never splitting a
/// UTF-8 character.
pub fn clean_name(name: &str) -> String {
    let printable: String = name.chars().filter(|c| is_printable(*c)).collect();
    let mut s = strip(&printable).to_string();
    while s.len() > 32 {
        s.pop();
    }
    strip(&s).to_string()
}

/// "x11" or "wayland" for CAPTURE (auto: from the session).
pub fn capture_mode(conf: &Conf, env: &Env) -> Result<&'static str, String> {
    match conf.get("CAPTURE").map(String::as_str).unwrap_or("auto") {
        "auto" => Ok(if wayland::is_wayland(env) { "wayland" } else { "x11" }),
        "x11" => Ok("x11"),
        "wayland" => Ok("wayland"),
        other => Err(format!("CAPTURE must be auto, x11 or wayland (got {})", repr(other))),
    }
}

/// AUDIO_DELAY: milliseconds the TV's sound is shifted, as in mpv: negative plays it earlier (the TV shows the
/// picture before the sound), positive later. Empty means 0.
pub fn audio_delay(value: &str) -> Result<i32, String> {
    let v = value.trim();
    match v.parse::<i32>() {
        _ if v.is_empty() => Ok(0),
        Ok(ms) if (-2000..=2000).contains(&ms) => Ok(ms),
        _ => Err(format!("AUDIO_DELAY must be milliseconds from -2000 to 2000 (got {})", repr(v))),
    }
}

/// SKIP_FIRST_SOUND: 1 leaves out the first sound of a TV session: the picture gets a chance to start first. Empty means 0.
pub fn skip_first_sound(value: &str) -> Result<bool, String> {
    match value.trim() {
        "" | "0" => Ok(false),
        "1" => Ok(true),
        other => Err(format!("SKIP_FIRST_SOUND must be 0 or 1 (got {})", repr(other))),
    }
}

/// BITRATE as ffmpeg reads it: 8M, 6000k or 8000000, from 100k to 100M. ffmpeg itself takes 0 and 200M, and says no to
/// a word only when the stream starts.
pub fn check_bitrate(value: &str) -> Result<(), String> {
    bitrate(value).map(drop)
}

/// The same, in bits per second.
pub fn bitrate(value: &str) -> Result<u64, String> {
    let v: String = value.split_whitespace().collect(); // ffmpeg reads "8 M" as 8M
    let (number, unit) = match v.strip_suffix(['k', 'K']) {
        Some(n) => (n, 1e3),
        None => v.strip_suffix('M').map_or((v.as_str(), 1.0), |n| (n, 1e6)),
    };
    match number.parse::<f64>().map(|n| n * unit) {
        Ok(bits) if (1e5..=1e8).contains(&bits) => Ok(bits as u64),
        _ => Err(format!("BITRATE must be a rate like 8M or 6000k, from 100k to 100M (got {})", repr(value))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_name_limits_to_32_bytes() {
        assert_eq!(clean_name("  Casper's Laptop\n"), "Casper's Laptop");
        assert_eq!(clean_name(&"é".repeat(40)).len(), 32); // never splits a UTF-8 character
        assert_eq!(clean_name("\x00\x07"), "");
    }

    #[test]
    fn test_load_conf_reads_file_and_env_beats_file() {
        let env: Env = [("BITRATE".to_string(), "4M".to_string()), ("OTHER".to_string(), "x".to_string())].into();
        let c = parse(Some("TARGET = Living Room # the TV\nBITRATE=6M\n# NAME=x\nnot a line\nNAME= Den PC \n"), &env);
        assert_eq!(c["TARGET"], "Living Room");
        assert_eq!(c["BITRATE"], "4M"); // environment wins
        assert_eq!(c["NAME"], "Den PC");
        assert_eq!(c["RES"], "1080p30,720p60,720p30");
        assert!(!c.contains_key("OTHER"));
    }

    #[test]
    fn audio_delays() {
        assert_eq!(audio_delay(""), Ok(0));
        assert_eq!(audio_delay(" -250 "), Ok(-250));
        assert_eq!(audio_delay("2000"), Ok(2000));
        assert_eq!(audio_delay("3000"), Err("AUDIO_DELAY must be milliseconds from -2000 to 2000 (got '3000')".into()));
        assert!(audio_delay("0.2").is_err());
    }

    #[test]
    fn the_first_sound_is_kept_unless_asked() {
        assert_eq!(parse(None, &Env::new())["SKIP_FIRST_SOUND"], "0");
        assert_eq!(["", "0", " 1 "].map(skip_first_sound), [Ok(false), Ok(false), Ok(true)]);
        assert_eq!(skip_first_sound("yes"), Err("SKIP_FIRST_SOUND must be 0 or 1 (got 'yes')".into()));
    }

    #[test]
    fn bitrates() {
        for ok in ["8M", "6000k", "6000K", "7.5M", "8000000", "8e6", " 8 M ", "100k", "100M"] {
            assert_eq!(check_bitrate(ok), Ok(()), "{ok}");
        }
        for bad in ["", "0", "8", "100", "8m", "99k", "200M", "-8M", "abc", "M", "8Mbit", "inf", "nan"] {
            let err = check_bitrate(bad).unwrap_err();
            assert_eq!(err, format!("BITRATE must be a rate like 8M or 6000k, from 100k to 100M (got '{bad}')"));
        }
    }

    #[test]
    fn capture_modes() {
        let wl: Env = [("WAYLAND_DISPLAY".to_string(), "wayland-0".to_string())].into();
        let mut c = parse(None, &Env::new());
        assert_eq!(capture_mode(&c, &wl), Ok("wayland"));
        assert_eq!(capture_mode(&c, &Env::new()), Ok("x11"));
        c.insert("CAPTURE".into(), "x11".into());
        assert_eq!(capture_mode(&c, &wl), Ok("x11"));
        c.insert("CAPTURE".into(), "vnc".into());
        assert_eq!(capture_mode(&c, &wl), Err("CAPTURE must be auto, x11 or wayland (got 'vnc')".into()));
    }
}
