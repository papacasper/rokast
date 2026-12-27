//! Update channels: which releases `rokast update` and the update notice look at (UPDATE_CHANNEL, default stable).
//! stable is GitHub's "latest" release; beta adds -beta.N and -rc.N pre-releases; alpha takes everything. Never a
//! downgrade: the caller still only installs what update::is_newer() says is newer.
use crate::update;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub const LIST_URL: &str = "https://api.github.com/repos/papacasper/rokast/releases?per_page=30";

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Channel {
    #[default]
    Stable,
    Beta,
    Alpha,
}

impl Channel {
    pub fn parse(s: &str) -> Result<Channel, String> {
        match s.trim() {
            "" | "stable" => Ok(Channel::Stable),
            "beta" => Ok(Channel::Beta),
            "alpha" => Ok(Channel::Alpha),
            other => Err(format!("the update channel must be stable, beta or alpha (got {other})")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
            Channel::Alpha => "alpha",
        }
    }

    pub fn url(self) -> &'static str {
        if self == Channel::Stable {
            update::URL
        } else {
            LIST_URL
        }
    }

    fn takes(self, tag: &str) -> bool {
        let pre = tag.split_once('-').map(|(_, p)| p);
        match (self, pre) {
            (_, None) | (Channel::Alpha, _) => true,
            (Channel::Beta, Some(p)) => p.starts_with("beta.") || p.starts_with("rc."),
            (Channel::Stable, Some(_)) => false,
        }
    }

    /// The release this channel offers, from what url() answered: the object itself for stable, else the newest
    /// published one of the list that the channel takes (returned as a normal release for the parser).
    pub fn select(self, d: Value) -> Result<Value, String> {
        if self == Channel::Stable {
            return Ok(d);
        }
        let tag = |r: &Value| r["tag_name"].as_str().unwrap_or("").to_string();
        let mut best: Option<&Value> = None;
        for r in d.as_array().map(Vec::as_slice).unwrap_or_default() {
            let t = tag(r);
            let published = r["draft"].as_bool() != Some(true) && !update::parse_version(&t).is_empty();
            if published && self.takes(&t) && best.is_none_or(|b| update::is_newer(&t, &tag(b))) {
                best = Some(r);
            }
        }
        let mut r = best.cloned().ok_or_else(|| format!("no release found on the {} channel", self.name()))?;
        r["prerelease"] = Value::Bool(false);
        Ok(r)
    }
}

/// The channel to use: `--channel NAME` (which is remembered in rokast.conf), else UPDATE_CHANNEL.
pub fn setting(args: &[String], conf: &BTreeMap<String, String>) -> Result<Channel, String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let value = match a.as_str() {
            "--channel" => it.next().map(String::as_str),
            _ => a.strip_prefix("--channel="),
        };
        if a == "--channel" || value.is_some() {
            let c = Channel::parse(value.filter(|v| !v.is_empty()).ok_or("--channel needs stable, beta or alpha")?)?;
            let file = conf.get("_file").ok_or("no rokast.conf path")?;
            save(Path::new(file), c).map_err(|e| format!("could not save the channel in {file}: {e}"))?;
            println!("update: log channel {} saved in {file}", c.name());
            return Ok(c);
        }
    }
    Channel::parse(conf.get("UPDATE_CHANNEL").map(String::as_str).unwrap_or(""))
}

/// Write UPDATE_CHANNEL into rokast.conf, keeping every other line.
pub fn save(conf_file: &Path, channel: Channel) -> std::io::Result<()> {
    let old = match std::fs::read_to_string(conf_file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let ours = |l: &str| l.split_once('=').is_some_and(|(k, _)| k.trim() == "UPDATE_CHANNEL");
    let mut out: String = old.lines().filter(|l| !ours(l)).map(|l| format!("{l}\n")).collect();
    out.push_str(&format!("UPDATE_CHANNEL={}\n", channel.name()));
    if let Some(dir) = conf_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(conf_file, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn releases() -> Value {
        json!([
            {"tag_name": "v0.9.2-alpha.3", "prerelease": true},
            {"tag_name": "v0.9.1", "prerelease": false},
            {"tag_name": "v0.9.2-beta.1", "prerelease": true},
            {"tag_name": "v9.0.0", "draft": true},
            {"tag_name": "v0.9.2-alpha.10", "prerelease": true},
        ])
    }

    #[test]
    fn each_channel_picks_its_newest_release() {
        let pick = |c: Channel| c.select(releases()).unwrap()["tag_name"].as_str().unwrap().to_string();
        assert_eq!(pick(Channel::Beta), "v0.9.2-beta.1");
        assert_eq!(pick(Channel::Alpha), "v0.9.2-beta.1"); // beta sorts after alpha
        let alphas = json!([{"tag_name": "v0.9.2-alpha.3"}, {"tag_name": "v0.9.2-alpha.10"}, {"tag_name": "v0.9.1"}]);
        assert_eq!(Channel::Alpha.select(alphas.clone()).unwrap()["tag_name"], "v0.9.2-alpha.10");
        assert_eq!(Channel::Beta.select(alphas).unwrap()["tag_name"], "v0.9.1");
        assert!(Channel::Beta.select(json!([])).is_err());
        assert_eq!(Channel::Stable.select(json!({"tag_name": "v1.0.0"})).unwrap()["tag_name"], "v1.0.0");
    }

    #[test]
    fn channel_names() {
        assert_eq!(Channel::parse(""), Ok(Channel::Stable));
        assert_eq!(Channel::parse(" alpha "), Ok(Channel::Alpha));
        assert!(Channel::parse("nightly").is_err());
    }

    #[test]
    fn saving_keeps_the_other_settings() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("rokast/rokast.conf");
        save(&f, Channel::Beta).unwrap();
        std::fs::write(&f, "# mine\nTARGET=Den\nUPDATE_CHANNEL = beta\n").unwrap();
        save(&f, Channel::Alpha).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "# mine\nTARGET=Den\nUPDATE_CHANNEL=alpha\n");
    }
}
