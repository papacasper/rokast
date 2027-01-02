//! `rokast doctor [--report] [--fix]`: checks everything `start` needs. --report: plus
//! system info, the last join failure and a selftest, for a hardware report issue. --fix: put back the sound routing
//! and screen mode a crashed session left behind.
use crate::Ctx;
use rokast_core::privops::Installed;
use rokast_core::pyfmt::repr;
use rokast_core::WIFI_DIRECT;
use rokast_core::{
    audio, capture, conf, ctrl, extend, firewall, fit, joinlog, lan, oss, over_lan, paths, proc, selftest, update,
    wayland,
};
use std::path::Path;
use std::time::Duration;

struct Checks {
    ok: bool,
}

impl Checks {
    fn chk(&mut self, label: &str, cond: bool, extra: &str) {
        let more = if !extra.is_empty() && !cond { format!("  ({extra})") } else { String::new() };
        println!("{}{label}{more}", if cond { "ok    " } else { "FAIL  " });
        self.ok &= cond;
    }

    /// An installed file; one this user can't read is noted, not failed.
    fn file(&mut self, label: &str, state: Installed, extra: &str) {
        match state {
            Installed::Unreadable => println!("note  {label}: can't check (only root can read where it is installed)"),
            _ => self.chk(label, state == Installed::Yes, extra),
        }
    }
}

/// No sound is a note, not a failure: the picture goes to the TV without it.
fn sound_on_freebsd(c: &mut Checks, setting: &str) {
    let Ok((kind, arg)) = audio::parse_mode(setting) else { return };
    if kind == "off" {
        return;
    }
    let dev = match audio::oss_source(kind, &arg) {
        Ok(dev) => dev,
        Err(e) => return c.chk("AUDIO setting", false, &e),
    };
    match oss::listen(&dev) {
        Ok(()) => c.chk(&format!("sound: recorded from {dev}"), true, ""),
        Err(lack) => {
            println!("note  the TV gets no sound: {}", lack.why(&dev));
            for step in lack.fix(&dev, &oss::Here::look()) {
                println!("note  to change that, as root: {step}");
            }
        }
    }
}

pub fn run(ctx: &Ctx, args: &[String]) -> ! {
    let report = args[1..].iter().any(|a| a == "--report");
    let fix = args[1..].iter().any(|a| a == "--fix");
    let conf = ctx.load_conf();
    let mode = ctx.capture_mode(&conf);
    let env = &ctx.env;
    if report {
        println!("rokast {}", ctx.version());
        for (k, v) in selftest::system_info(env) {
            println!("{:<13}{v}", format!("{k}:"));
        }
    }
    let mut c = Checks { ok: true };
    let link = over_lan::parse_link(&conf["LINK"]).unwrap_or_else(|e| {
        c.chk("LINK setting", false, &e);
        "direct"
    });
    // LINK=lan needs nothing of Wi-Fi Direct: its checks are left out
    let direct = link != "lan" && WIFI_DIRECT;
    let tools: &[&str] = match direct {
        true => &["ffmpeg", "wpa_cli", "dhcpcd", "iw"],
        false if cfg!(target_os = "freebsd") => &["ffmpeg"],
        false => &["ffmpeg", "ip"],
    };
    for t in tools {
        c.chk(&format!("{t} installed"), proc::which(t, env).is_some(), "");
    }
    c.chk(&format!("capture: {mode}"), true, "");
    if mode == "wayland" {
        c.chk("gst-launch-1.0 installed", proc::which("gst-launch-1.0", env).is_some(), "install gstreamer");
        let gst = proc::run(&["gst-inspect-1.0", "pipewiresrc"], &[], Duration::from_secs(30));
        c.chk(
            "GStreamer pipewiresrc",
            gst.is_some_and(|o| o.ok()),
            "install gst-plugin-pipewire / gstreamer1.0-pipewire",
        );
        if !capture::has_fps_mode() {
            println!("note  ffmpeg is older than 5.1: capture uses -vsync, which works the same");
        }
        if !wayland::has_videoconvertscale() {
            println!(
                "note  GStreamer is older than 1.22: capture converts and scales in two steps (a little more CPU)"
            );
        }
        let backend = wayland::ScreenCast::new().and_then(|s| s.backend());
        let muffin = backend.as_ref().is_ok_and(|b| b.contains("Muffin"));
        match backend {
            Ok(b) => c.chk(&b, true, ""),
            Err(e) => c.chk("screen-sharing portal", false, &e),
        }
        if conf["SCREEN"] == "extend" && muffin {
            println!("note  extend: Cinnamon's screen cast mirrors the primary monitor (no virtual screen)");
        } else if conf["SCREEN"] == "extend" {
            let types = wayland::ScreenCast::new().and_then(|s| s.prop("AvailableSourceTypes")).unwrap_or(0);
            if wayland::source_type(true, types) == 1 {
                println!("note  extend: this desktop's portal can't add a screen (GNOME and KDE can); mirroring");
            } else {
                c.chk("extend: the desktop adds a virtual screen", true, "");
            }
        }
    }
    let file = &conf["_file"];
    let note = if Path::new(file).exists() { "" } else { " (not created yet: defaults)" };
    println!("config: {file}{note}");
    println!("name on TV: {}", conf["NAME"]);
    if mode == "x11" {
        match capture::monitor_geometry(&capture::x11_monitors(&conf["DISPLAY"], env), &conf["MONITOR"]) {
            Ok(Some(g)) => c.chk(&format!("monitor {} {}x{}", g.name, g.width, g.height), true, ""),
            Ok(None) => c.chk("monitor: whole screen (xrandr found none)", true, ""),
            Err(e) => c.chk("monitor", false, &e),
        }
    }
    if direct {
        let sup = paths::find_supplicant(env, &ctx.root, paths::is_executable);
        let state = paths::supplicant_state(sup.as_deref(), &ctx.root);
        let at = sup.as_ref().map(|s| format!(": {}", s.display())).unwrap_or_default();
        let why = if state == "outdated" { " (the patch changed since it was built)" } else { "" };
        let usable = matches!(state, "ok" | "external" | "legacy");
        c.chk(&format!("patched wpa_supplicant {state}{at}"), usable, &format!("run scripts/build-supplicant{why}"));
        if let (true, Some(s)) = (usable, sup.as_deref()) {
            // The helper refuses to run a supplicant others could swap; say so here, not at the first mirror.
            if let Err(e) = rokast_core::privops::check_supplicant_trust(s) {
                c.chk("supplicant path safe to run as root", false, e.trim_start_matches("rejected: "));
            }
        }
        if state == "legacy" {
            println!(
                "note  patched wpa_supplicant is in the old in-tree location; run scripts/build-supplicant to move it"
            );
        }
    }
    match capture::pick_encoder(&conf["ENCODER"], &conf["VAAPI_DEVICE"]) {
        Ok(enc) => {
            if let Some(note) = &enc.note {
                println!("note  {note}");
            }
            c.chk(&format!("encoder {} (ENCODER={})", enc.describe(), conf["ENCODER"]), true, "");
            if enc.name == "libopenh264" {
                println!("note  {}", capture::BETTER_ENCODER);
            }
        }
        Err(e) => c.chk("H.264 encoder", false, &e),
    }
    if let Err(e) = audio::parse_mode(&conf["AUDIO"]) {
        c.chk("AUDIO setting", false, &e);
    }
    if cfg!(target_os = "freebsd") {
        sound_on_freebsd(&mut c, &conf["AUDIO"]);
    }
    // a running session has a state file too; only a leftover one is a problem
    if audio::state_file(env).exists() && !update::mirroring(env) {
        match fix.then(|| audio::recover(env)) {
            Some(Ok(true)) => c.chk("sound routing a crashed session left behind: put back", true, ""),
            Some(Err(e)) => {
                c.chk("sound routing", false, &format!("a crashed session's change could not be undone: {e}"))
            }
            _ => c.chk("sound routing", false, "a crashed session left the sound on rokast: run rokast doctor --fix"),
        }
    }
    if let Err(e) = capture::parse_fps(&conf["FPS"]) {
        c.chk("FPS setting", false, &e);
    }
    if let Err(e) = conf::check_bitrate(&conf["BITRATE"]) {
        c.chk("BITRATE setting", false, &e);
    }
    if let Err(e) = conf::audio_delay(&conf["AUDIO_DELAY"]) {
        c.chk("AUDIO_DELAY setting", false, &e);
    }
    if let Err(e) = conf::skip_first_sound(&conf["SKIP_FIRST_SOUND"]) {
        c.chk("SKIP_FIRST_SOUND setting", false, &e);
    }
    if let Err(e) = fit::parse_mode(&conf["FIT"]) {
        c.chk("FIT setting", false, &e);
    }
    if fit::state_file(env).exists() && !update::mirroring(env) {
        match fix.then(|| fit::recover(env)) {
            Some(Ok(true)) => c.chk("screen mode a crashed session left behind: put back", true, ""),
            Some(Err(e)) => {
                c.chk("screen mode", false, &format!("a crashed session's change could not be undone: {e}"))
            }
            _ => c.chk(
                "screen mode",
                false,
                "a crashed session left the screen at the TV's size: run rokast doctor --fix",
            ),
        }
    }
    match (extend::parse_screen(&conf["SCREEN"]), extend::parse_side(&conf["EXTEND_SIDE"])) {
        (Err(e), _) | (_, Err(e)) => c.chk("SCREEN setting", false, &e),
        (Ok("extend"), _) if mode == "x11" => match extend::probe(&conf["DISPLAY"], env) {
            Ok(how) => c.chk(&format!("extend: full, {how}"), true, ""),
            Err(e) => {
                c.chk(&format!("extend: basic (windows are dragged over by hand): {e}"), true, "");
                if extend::forced_port_on(env) && extend::lockdown().is_some() {
                    println!("note  extend: {}", extend::LOCKDOWN_WAY_OUT);
                }
            }
        },
        _ => {}
    }
    if extend::state_file(env).exists() && !update::mirroring(env) {
        match fix.then(|| extend::recover(env)) {
            Some(Ok(true)) => c.chk("TV screen a crashed session left behind: removed", true, ""),
            Some(Err(e)) => c.chk("TV screen", false, &format!("a crashed session's change could not be undone: {e}")),
            _ => c.chk("TV screen", false, "a crashed session left the TV screen in place: run rokast doctor --fix"),
        }
    }
    if report && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        println!("note  the next checks need the admin password: answer the dialog on the desktop (waits 3 minutes)");
    }
    // FreeBSD has only the second screen that xrandr makes, without the helper
    if direct || (conf["SCREEN"] == "extend" && !cfg!(target_os = "freebsd")) {
        let privs = rokast_core::privops::install_status(env);
        match &privs.helper {
            Some(p) => c.chk(&format!("privileged helper: {}", p.display()), true, ""),
            None => c.chk("privileged helper", false, "rokast-helper is missing; rebuild or reinstall rokast"),
        }
        // A package (or scripts/install-priv) ships the policy. A git checkout that has not installed it still
        // works: one sudo of the helper. Don't fail doctor for that. A file we can't read is no sign of an install.
        let yes = |i: Installed| i == Installed::Yes;
        let skips = yes(privs.rules) || yes(privs.pkla) || yes(privs.sudoers);
        let installed = privs.packaged || yes(privs.policy) || skips;
        if installed {
            let policy_bad = "reinstall rokast (the polkit policy is missing or not auth_admin_keep)";
            c.file("polkit policy", privs.policy, policy_bad);
            let rule_bad = "reinstall rokast (polkit rule for the rokast group)";
            c.file("rokast group rule", privs.rules.and(privs.pkla), rule_bad);
            c.file("sudoers fallback", privs.sudoers, "reinstall rokast (/etc/sudoers.d/rokast)");
        } else {
            println!(
                "note  one password prompt per mirror; scripts/install-priv installs polkit and lets the rokast group skip it"
            );
        }
        if privs.in_group && skips {
            println!("note  rokast group: this account can skip the admin password");
        } else if skips {
            let user = env.get("USER").map(String::as_str).filter(|s| !s.is_empty()).unwrap_or("USER");
            println!("note  skip the password: sudo usermod -aG rokast {user}   (then log out and back in)");
        }
    }
    if direct {
        match ctrl::find(env) {
            Ok(ctl) => {
                c.chk(&format!("Wi-Fi Direct control socket ({})", ctl.dev), true, "");
                if let Some(f) = firewall::active() {
                    let iface = rokast_core::link::group_iface_of(&ctl.wifi);
                    let from = firewall::From::Iface(&iface);
                    let (note, rule) = (f.note(from), f.rule(from));
                    println!(
                        "note  {} is on: if the TV joins but never connects, let it in with{note}: {rule}",
                        f.name()
                    );
                }
            }
            Err(e) => c.chk("Wi-Fi Direct control socket", false, &e),
        }
    }
    if link != "direct" {
        println!("note  LINK={link}: over the home network, {}", over_lan::UNENCRYPTED);
        println!(
            "note  LINK={link}: the TV connects to TCP port 7236 here; a firewall has to let it in (docs/usage.md)"
        );
    }
    let mac = conf["TV_MAC"].trim();
    if !mac.is_empty() {
        // a TV joined by its MAC needs no LAN: finding none there is not a failure
        match rokast_core::p2p::by_mac(mac, &conf["TARGET"]) {
            Ok(t) => c.chk(&format!("TV_MAC {} (Wi-Fi Direct {})", t.wifi_mac, t.p2p_mac), true, ""),
            Err(e) => c.chk("TV_MAC", false, &e),
        }
    }
    let known = rokast_core::known::load(&rokast_core::known::path_beside(&conf["_file"]));
    for k in known.iter().filter(|_| direct) {
        println!("info  remembered TV: {} ({}), mirrors without being on the LAN", k.name, k.wifi_mac);
    }
    let off_lan = direct && !(mac.is_empty() && known.is_empty());
    // where only the home network is left, nothing asks there before LINK does
    let found = match WIFI_DIRECT || link != "direct" {
        true => lan::lan_rokus(link, env),
        false => Err("not searched before LINK is set".into()),
    };
    let rokus = match found {
        Ok(r) if r.is_empty() && off_lan => {
            println!("info  Rokus on LAN: none (fine with TV_MAC or a remembered TV)");
            r
        }
        Ok(r) => {
            let none =
                if direct { "TV not on this network? set TV_MAC" } else { "LINK=lan needs the TV on this network" };
            c.chk("Rokus on LAN", !r.is_empty(), &format!("none answered ECP :8060 ({none})"));
            r
        }
        Err(e) if off_lan => {
            println!("info  Rokus on LAN: not searched ({e}; fine with TV_MAC or a remembered TV)");
            vec![]
        }
        Err(e) => {
            c.chk("Rokus on LAN", false, &e); // no Wi-Fi interface to find the LAN from
            vec![]
        }
    };
    let target = &conf["TARGET"];
    if !target.is_empty() && mac.is_empty() {
        let same = |n: &str| n.to_lowercase() == target.to_lowercase();
        if direct && known.iter().any(|k| same(&k.name)) && !rokus.iter().any(|r| same(&r.name)) {
            println!("info  target {} is a remembered TV, not on the LAN now (fine)", repr(target));
        } else {
            c.chk(&format!("target {} on LAN", repr(target)), rokus.iter().any(|r| same(&r.name)), "");
        }
    }
    if direct {
        wifi_channels(env, target, &known, &rokus);
    }
    if report {
        let last = joinlog::latest(env);
        println!("last join failure: {}", last.as_ref().map(|p| p.display().to_string()).unwrap_or("none kept".into()));
        if let Some(dir) = last {
            let summary = std::fs::read_to_string(dir.join("summary.json")).unwrap_or_default();
            // the reason first, on its own line: the JSON below is long and the reason is what a report needs
            if let Some(why) = joinlog::headline(&summary) {
                println!("last join error: {why}");
            }
            println!("{}", joinlog::shareable(&summary));
        }
        let logs = rokast_core::sessionlog::reports(env);
        if logs.is_empty() {
            println!("mirror logs: none kept");
        }
        for (i, (path, text)) in logs.iter().enumerate() {
            let path = rokast_core::sessionlog::shareable(&path.display().to_string(), env);
            println!("--- mirror log {} of {}, newest first ({path}) ---\n{}", i + 1, logs.len(), text.trim_end());
        }
        if !logs.is_empty() {
            println!("--- end of the mirror logs ---");
        }
        let log = |m: &str| println!("{m}");
        match selftest::run(&conf, mode, 5, None, env, &log) {
            Ok(ok) => c.chk("selftest", ok, ""),
            Err(e) => c.chk("selftest", false, &e),
        }
    }
    std::process::exit(if c.ok { 0 } else { 1 })
}

/// Warn when this computer's Wi-Fi channel and the TV's Wi-Fi Direct group channel differ. One card hops between
/// them while streaming (missed beacons, extra delay). Quiet when either channel is unknown: a cold peer cache
/// is not a failure, and a laptop that is not on Wi-Fi is not hopping.
fn wifi_channels(
    env: &rokast_core::Env,
    target: &str,
    known: &[rokast_core::known::KnownTv],
    rokus: &[rokast_core::p2p::Roku],
) {
    let Ok(ctrl::Ctl { dev, wifi }) = ctrl::find(env) else { return };
    let link = lan::sh(&["iw", "dev", &wifi, "link"], false, env).unwrap_or_default();
    let Some(home) = lan::parse_link_freq(&link) else { return };
    let targets = lan::channel_targets(target, known, rokus);
    if targets.is_empty() {
        return;
    }
    let tvs: Vec<(String, Option<u32>)> = targets
        .into_iter()
        .map(|(name, mac)| {
            let text =
                lan::sh(&["sudo", "wpa_cli", "-p", rokast_core::p2p::CTRL, "-i", &dev, "p2p_peer", &mac], false, env)
                    .unwrap_or_default();
            (name, lan::peer_freq(&rokast_core::p2p::parse_peer(&text)))
        })
        .collect();
    for line in lan::channel_lines(home, &tvs) {
        match line {
            lan::ChannelLine::Ok(s) => println!("ok    {s}"),
            lan::ChannelLine::Note(s) => println!("note  {s}"),
        }
    }
}
