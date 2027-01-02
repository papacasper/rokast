//! The log of each mirror, kept on disk: $XDG_CACHE_HOME/rokast/sessions/<UTC time>.log (the newest KEEP), so that a
//! report still has it after the terminal or the app is closed, or the computer was switched off on a black screen.
//! Every line has the seconds since the start. `rokast doctor --report` prints them all, masked by `shareable`.
use crate::joinlog::{now_secs, utc};
use crate::{paths, Env};
use std::fs;
use std::io::{BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

pub const KEEP: usize = 5;
/// A session that runs for days, or an ffmpeg that complains about every frame, must not fill the disk.
const MAX_BYTES: usize = 1 << 20;

struct Log {
    file: fs::File,
    start: Instant,
    written: usize,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

fn dir(env: &Env) -> PathBuf {
    paths::cache_dir(env).join("sessions")
}

/// Saved logs, oldest first (names are UTC times, so they sort).
fn saved(env: &Env) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir(env)) else {
        return vec![];
    };
    let mut v: Vec<PathBuf> =
        rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
    v.sort();
    v
}

/// A new file for this session; the oldest beyond KEEP are removed.
fn create(env: &Env) -> std::io::Result<fs::File> {
    let dir = dir(env);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let (y, mo, d, h, mi, s) = utc(now_secs());
    let path = dir.join(format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{}.log", std::process::id()));
    let file = fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path)?;
    let old = saved(env);
    for p in &old[..old.len().saturating_sub(KEEP)] {
        let _ = fs::remove_file(p);
    }
    Ok(file)
}

/// Start keeping the log. Without one (a full or read-only disk) the session goes on as before.
pub fn start(env: &Env) -> std::io::Result<()> {
    let file = create(env)?;
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(Log { file, start: Instant::now(), written: 0 });
    Ok(())
}

/// Add a line, if a log was started.
pub fn line(m: &str) {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(log) = log.as_mut() else { return };
    if log.written >= MAX_BYTES {
        return;
    }
    let mut text = format!("+{:.1}s {m}\n", log.start.elapsed().as_secs_f64());
    log.written += text.len();
    if log.written >= MAX_BYTES {
        text.push_str("(the log is full: nothing more is kept)\n");
    }
    let _ = log.file.write_all(text.as_bytes());
}

/// Pass a child's stderr on to ours and keep its lines. Progress lines (`frame=`) are not kept. It is read to its end
/// also when ours is closed, so that the child never stalls on a full pipe.
pub fn follow(name: &'static str, from: impl std::io::Read + Send + 'static) {
    std::thread::spawn(move || {
        let mut from = std::io::BufReader::new(from);
        let mut part = Vec::new();
        while matches!(from.read_until(b'\n', &mut part), Ok(1..)) {
            let _ = std::io::stderr().write_all(&part);
            for l in String::from_utf8_lossy(&part).split(['\r', '\n']).map(str::trim_end) {
                if !l.is_empty() && !l.starts_with("frame=") {
                    line(&format!("{name}: {l}"));
                }
            }
            part.clear();
        }
    });
}

/// A log as `doctor --report` prints it: reports are pasted into public issues, so hardware addresses and the home
/// folder are masked.
pub fn shareable(text: &str, env: &Env) -> String {
    let home = env.get("HOME").map(String::as_str).unwrap_or_default();
    let text = if home.len() > 1 { text.replace(home, "~") } else { text.to_string() };
    hide_usb_serials(&hide_macs(&text))
}

/// Hardware addresses, written `aa:bb:cc:dd:ee:ff`, with `_` or `-` between the pairs (Bluetooth sound device names),
/// or as part of a USB network adapter's interface name (`wlx0013ef112233`).
fn hide_macs(text: &str) -> String {
    let mut out = text.as_bytes().to_vec();
    let hex = |w: &[u8]| w.iter().all(u8::is_ascii_hexdigit);
    let pairs = |w: &[u8]| {
        let sep = w[2];
        b":_-".contains(&sep) && w.iter().enumerate().all(|(i, c)| if i % 3 == 2 { *c == sep } else { hex(&[*c]) })
    };
    let mut i = 0;
    while i < out.len() {
        if out.get(i..i + 17).is_some_and(pairs) {
            for j in (i..i + 17).filter(|j| (j - i) % 3 != 2) {
                out[j] = b'x';
            }
            i += 17;
        } else if out.get(i..i + 15).is_some_and(|w| (w.starts_with(b"wlx") || w.starts_with(b"enx")) && hex(&w[3..])) {
            out[i + 3..i + 15].fill(b'x');
            i += 15;
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).expect("only ASCII was replaced")
}

/// A USB sound device is named `alsa_output.usb-Maker_Model_SERIAL-00.profile`: the last part before the number, where
/// the serial number is, is masked.
fn hide_usb_serials(text: &str) -> String {
    let mut parts = text.split(".usb-");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str(".usb-");
        let name = &part[..part.find(|c: char| c == '.' || c.is_whitespace()).unwrap_or(part.len())];
        match name.rsplit_once('-').and_then(|(id, n)| id.rsplit_once('_').map(|(model, _)| (model, n))) {
            Some((model, n)) => out.push_str(&format!("{model}_xx-{n}{}", &part[name.len()..])),
            None => out.push_str(part),
        }
    }
    out
}

/// What one log may take of a report: all of them have to fit in a GitHub issue (65536 characters).
const SHARE_BYTES: usize = 8 * 1024;

/// The start of a long log (settings, TV) and its end (what went wrong).
fn trim(text: &str) -> String {
    if text.len() <= SHARE_BYTES {
        return text.to_string();
    }
    let cut = |mut i: usize| {
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let (head, tail) = (cut(SHARE_BYTES / 2), cut(text.len() - SHARE_BYTES / 2));
    format!("{}\n[... left out ...]\n{}", &text[..head], &text[tail..])
}

/// Every kept log, newest first, ready to share.
pub fn reports(env: &Env) -> Vec<(PathBuf, String)> {
    let read_one = |p: PathBuf| read(&p).map(|t| (p, trim(&shareable(&t, env))));
    saved(env).into_iter().rev().filter_map(read_one).collect()
}

fn read(path: &Path) -> Option<String> {
    Some(String::from_utf8_lossy(&fs::read(path).ok()?).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> Env {
        let d = std::env::temp_dir().join(format!("rokast-sessionlog-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        Env::from([("HOME".into(), d.to_string_lossy().into_owned())])
    }

    #[test]
    fn only_the_newest_are_kept() {
        let env = scratch("keep");
        fs::create_dir_all(dir(&env)).unwrap();
        for i in 0..KEEP + 2 {
            fs::write(dir(&env).join(format!("20000101-00000{i}-1.log")), format!("old {i}")).unwrap();
        }
        create(&env).unwrap();
        let names: Vec<_> = saved(&env).iter().map(|p| read(p).unwrap()).collect();
        assert_eq!(names, ["old 3", "old 4", "old 5", "old 6", ""]);
    }

    #[test]
    fn a_long_log_keeps_its_start_and_end() {
        let text = format!("first\n{}last\n", "é middle\n".repeat(3000));
        let t = trim(&text);
        assert!(t.len() < SHARE_BYTES + 40);
        assert!(t.starts_with("first\n") && t.ends_with("last\n") && t.contains("left out"));
    }

    #[test]
    fn a_shared_log_has_no_macs_or_home_folder() {
        let env = Env::from([("HOME".into(), "/home/ann".into())]);
        assert_eq!(shareable("é /home/ann/x p2p 02:00:00:aa:bb:cc", &env), "é ~/x p2p xx:xx:xx:xx:xx:xx");
        assert_eq!(shareable("short aa:bb", &env), "short aa:bb");
        assert_eq!(
            shareable("bluez_output.02_00_00_AA_BB_CC.1 wlx020000aabbcc 02-00-00-aa-bb-cc", &env),
            "bluez_output.xx_xx_xx_xx_xx_xx.1 wlxxxxxxxxxxxxx xx-xx-xx-xx-xx-xx"
        );
        assert_eq!(
            shareable("-i alsa_output.usb-Acme_DAC_0123ABC-00.analog-stereo.monitor -f", &env),
            "-i alsa_output.usb-Acme_DAC_xx-00.analog-stereo.monitor -f"
        );
    }
}
