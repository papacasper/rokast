//! The vkms side of SCREEN=extend (see `extend`): the kernel's virtual display driver as a second screen. The
//! module is loaded once and stays; its screen is plugged in and unplugged through the connector's `status` file.
use crate::extend::xrandr;
use crate::{lan, link, proc, Env};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const SYSFS: &str = "/sys/class/drm";

/// Whether this sysfs connector belongs to vkms (.../platform/vkms/... or .../faux/vkms/...).
pub fn is_vkms(connector: &Path) -> bool {
    fs::canonicalize(connector).is_ok_and(|p| p.components().any(|c| c.as_os_str() == "vkms"))
}

/// The vkms connector, when the module is loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct Connector {
    pub dir: PathBuf,
    pub id: Option<u32>,
    pub connected: bool,
}

pub fn connector(sysfs: &Path) -> Option<Connector> {
    let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    fs::read_dir(sysfs)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().contains("-Virtual-")) && is_vkms(p))
        .map(|dir| Connector {
            id: read(dir.join("connector_id")).parse().ok(),
            connected: read(dir.join("status")) == "connected",
            dir,
        })
}

/// vkms is loaded already, or modprobe could load it. Never on FreeBSD: its kernel has no vkms.
pub fn available() -> bool {
    if cfg!(target_os = "freebsd") {
        return false;
    }
    connector(Path::new(SYSFS)).is_some()
        || ["modinfo", "/usr/sbin/modinfo", "/sbin/modinfo"]
            .iter()
            .any(|m| proc::run(&[m, "vkms"], &[], Duration::from_secs(5)).is_some_and(|o| o.ok()))
}

/// Load vkms if needed and plug its screen in.
pub(crate) fn plug(env: &Env) -> Result<(), String> {
    if connector(Path::new(SYSFS)).is_none() {
        lan::sh(&["sudo", "modprobe", "vkms"], true, env)?;
    }
    let c = connector(Path::new(SYSFS)).ok_or("vkms loaded but shows no connector")?;
    link::sudo_write(&c.dir.join("status").to_string_lossy(), "detect", env)
}

/// Unplug its screen. Nothing to do when the module is not loaded, or when the screen is unplugged already, as after a
/// `plug` that was refused: then nobody has to ask for the password.
pub(crate) fn unplug(env: &Env) -> Result<(), String> {
    unplug_in(Path::new(SYSFS), |status| link::sudo_write(&status.to_string_lossy(), "off", env))
}

/// Only "disconnected" is unplugged. X would find an "unknown" screen (loaded, not looked at yet) connected.
fn unplug_in(sysfs: &Path, off: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    match connector(sysfs).map(|c| c.dir.join("status")) {
        Some(s) if !fs::read_to_string(&s).is_ok_and(|t| t.trim() == "disconnected") => off(&s),
        _ => Ok(()),
    }
}

/// From `xrandr --prop`: the connected output with this connector id that is not one of `before`.
pub fn output_for(prop: &str, id: u32, before: &[String]) -> Option<String> {
    let mut current = None;
    for line in prop.lines() {
        if !line.starts_with([' ', '\t']) {
            let mut words = line.split_whitespace();
            let name = words.next();
            current = name.filter(|_| words.next() == Some("connected"));
        } else if let Some(v) = line.trim().strip_prefix("CONNECTOR_ID:") {
            if v.trim().parse() == Ok(id) {
                if let Some(n) = current.filter(|n| n.starts_with("Virtual") && !before.iter().any(|b| b == n)) {
                    return Some(n.to_string());
                }
            }
        }
    }
    None
}

/// From `xrandr --listproviders`: (the provider that renders, the providers that could show its picture).
pub fn providers(list: &str) -> (Option<String>, Vec<String>) {
    let id = |l: &str| l.split("id: ").nth(1)?.split_whitespace().next().map(str::to_string);
    let source = list.lines().find(|l| l.contains("Source Output")).and_then(id);
    let sinks = list
        .lines()
        .filter(|l| l.contains("Sink Output"))
        .filter_map(id)
        .filter(|s| Some(s) != source.as_ref())
        .collect();
    (source, sinks)
}

/// The new screen's name in X. Desktops usually attach it themselves; after 2 s rokast does.
pub(crate) fn wait_for_output(display: &str, env: &Env, before: &[String]) -> Result<String, String> {
    let id = connector(Path::new(SYSFS)).and_then(|c| c.id).ok_or("vkms connector has no id (kernel too old)")?;
    let find = || Ok::<_, String>(output_for(&xrandr(display, env, &["--prop"])?, id, before));
    let start = Instant::now();
    let mut attached = false;
    loop {
        if let Some(name) = find()? {
            return Ok(name);
        }
        if !attached && start.elapsed() >= Duration::from_secs(2) {
            attached = true;
            let (source, sinks) = providers(&xrandr(display, env, &["--listproviders"])?);
            for sink in source.iter().flat_map(|_| &sinks) {
                let src = source.as_deref().unwrap_or_default();
                let _ = xrandr(display, env, &["--setprovideroutputsource", sink, src]);
            }
        }
        if start.elapsed() >= Duration::from_secs(6) {
            return Err("X did not show the vkms screen".into());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // the VM that broke the first version: the desktop's own GPU has a disconnected Virtual-2 with vkms's id
    const PROP: &str = "Screen 0: minimum 320 x 200, current 1280 x 800, maximum 8192 x 8192\n\
Virtual-1 connected primary 1280x800+0+0 (normal) 0mm x 0mm\n\tCONNECTOR_ID: 35 \n\t\tsupported: 35\n\
Virtual-2 disconnected (normal)\n\tCONNECTOR_ID: 52 \n\
Virtual-1-9 connected (normal)\n\tCONNECTOR_ID: 52 \n\t\tsupported: 52\n";

    #[test]
    fn finds_the_new_connected_output_only() {
        let before = ["Virtual-1".to_string()];
        assert_eq!(output_for(PROP, 52, &before), Some("Virtual-1-9".into()));
        assert_eq!(output_for(PROP, 35, &before), None, "there before");
        assert_eq!(output_for(PROP, 99, &before), None);
    }

    #[test]
    fn reads_providers() {
        let list = "Providers: number : 2\n\
Provider 0: id: 0x4e cap: 0x9, Source Output, Sink Offload crtcs: 8 outputs: 8 name:modesetting\n\
Provider 1: id: 0x357 cap: 0x2, Sink Output crtcs: 1 outputs: 1 name:modesetting\n";
        assert_eq!(providers(list), (Some("0x4e".into()), vec!["0x357".into()]));
        assert_eq!(providers(""), (None, vec![]));
    }

    #[test]
    fn only_vkms_connectors_count() {
        let t = tempfile::tempdir().unwrap();
        let sys = t.path().join("class");
        fs::create_dir_all(&sys).unwrap();
        let add = |parent: &str, name: &str, status: &str| {
            let real = t.path().join("devices").join(parent).join(name);
            fs::create_dir_all(&real).unwrap();
            fs::write(real.join("status"), status).unwrap();
            fs::write(real.join("connector_id"), "52\n").unwrap();
            std::os::unix::fs::symlink(&real, sys.join(name)).unwrap();
        };
        add("pci0000:00/vmwgfx", "card1-Virtual-1", "connected\n");
        assert_eq!(connector(&sys), None, "a VM's own screen is Virtual-N too");
        add("faux/vkms/drm", "card0-Virtual-9", "disconnected\n");
        let c = connector(&sys).unwrap();
        assert_eq!((c.id, c.connected), (Some(52), false));
        assert!(c.dir.ends_with("card0-Virtual-9"));

        // the undo asks for the password only when there is a screen to unplug
        let refuse = |_: &Path| Err("refused".to_string());
        assert_eq!(unplug_in(&sys, refuse), Ok(()), "unplugged already");
        for status in ["connected\n", "unknown\n"] {
            fs::write(c.dir.join("status"), status).unwrap();
            assert_eq!(unplug_in(&sys, refuse), Err("refused".into()), "{status}");
        }
        assert_eq!(unplug_in(t.path(), refuse), Ok(()), "not loaded");
    }
}
