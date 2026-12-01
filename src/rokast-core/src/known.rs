//! TVs that have mirrored before: name and Wi-Fi MAC, kept next to rokast.conf in `known-tvs.json`.
//!
//! The MAC is what finds a TV over Wi-Fi Direct (`p2p::by_mac`), so a remembered TV can be mirrored to without being
//! on the LAN, and without typing its MAC again. Only a TV that actually played our stream is written here, so a
//! neighbour's TV never gets in by accident. A broken or missing file is an empty list: it is only a convenience.

use crate::p2p::{self, Roku};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KnownTv {
    pub name: String,
    pub wifi_mac: String,
}

/// `known-tvs.json` in the directory of the config file `conf_file`.
pub fn path_beside(conf_file: &str) -> PathBuf {
    Path::new(conf_file).parent().unwrap_or_else(|| Path::new(".")).join("known-tvs.json")
}

pub fn load(path: &Path) -> Vec<KnownTv> {
    let all: Vec<KnownTv> =
        std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    // an edited file may hold a mistyped MAC: drop those instead of failing later
    all.into_iter().filter(|k| p2p::normalize_mac(&k.wifi_mac).is_some() && !k.name.trim().is_empty()).collect()
}

/// Add `tv` (or update its name: a TV is the same TV when its MAC is). Returns whether the file changed.
pub fn remember(path: &Path, tv: &Roku) -> std::io::Result<bool> {
    let Some(mac) = p2p::normalize_mac(&tv.wifi_mac) else { return Ok(false) };
    let mut all = load(path);
    let now = KnownTv { name: tv.name.trim().to_string(), wifi_mac: mac };
    match all.iter_mut().find(|k| p2p::normalize_mac(&k.wifi_mac).as_deref() == Some(now.wifi_mac.as_str())) {
        Some(k) if *k == now => return Ok(false),
        Some(k) => *k = now,
        None => all.push(now),
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&all).expect("serialises") + "\n")?;
    std::fs::rename(tmp, path)?;
    Ok(true)
}

/// The remembered TV called `name` (case-insensitive), as a TV known only by MAC.
pub fn find(known: &[KnownTv], name: &str) -> Option<Roku> {
    let want = name.trim().to_lowercase();
    let hits: Vec<&KnownTv> = known.iter().filter(|k| k.name.to_lowercase() == want).collect();
    // two TVs with one name: ambiguous, so none (the user picks by MAC)
    let [k] = hits.as_slice() else { return None };
    p2p::by_mac(&k.wifi_mac, &k.name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tv(name: &str, mac: &str) -> Roku {
        p2p::by_mac(mac, name).unwrap()
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rokast-known-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("known-tvs.json")
    }

    #[test]
    fn test_remember_adds_updates_and_skips_repeats() {
        let p = tmp("remember");
        assert!(load(&p).is_empty(), "no file is an empty list");
        assert!(remember(&p, &tv("Living Room", "4c:50:dd:21:8b:c4")).unwrap());
        assert!(!remember(&p, &tv("Living Room", "4C-50-DD-21-8B-C4")).unwrap(), "same TV, same name: no write");
        assert!(remember(&p, &tv("Den", "4c:50:dd:21:8b:c4")).unwrap(), "renamed on the TV: the entry follows");
        assert!(remember(&p, &tv("Bedroom", "10:59:32:aa:bb:cc")).unwrap());
        let all = load(&p);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "Den");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn test_broken_file_is_empty_and_bad_entries_are_dropped() {
        let p = tmp("broken");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "not json").unwrap();
        assert!(load(&p).is_empty());
        std::fs::write(&p, r#"[{"name":"A","wifi_mac":"nope"},{"name":"","wifi_mac":"4c:50:dd:21:8b:c4"},{"name":"B","wifi_mac":"4c:50:dd:21:8b:c4"}]"#)
            .unwrap();
        assert_eq!(load(&p).iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["B"]);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn test_find_by_name_refuses_two_of_one_name() {
        let k = |n: &str, m: &str| KnownTv { name: n.into(), wifi_mac: m.into() };
        let one = [k("Living Room", "4c:50:dd:21:8b:c4")];
        let t = find(&one, "living room").expect("case-insensitive");
        assert_eq!((t.name.as_str(), t.p2p_mac.as_str()), ("Living Room", "4e:50:dd:21:8b:c4"));
        assert!(find(&one, "Den").is_none());
        let two = [k("TV", "4c:50:dd:21:8b:c4"), k("tv", "10:59:32:aa:bb:cc")];
        assert!(find(&two, "TV").is_none());
    }

    #[test]
    fn test_path_sits_beside_the_config_file() {
        assert_eq!(
            path_beside("/home/u/.config/rokast/rokast.conf"),
            Path::new("/home/u/.config/rokast/known-tvs.json")
        );
    }
}
