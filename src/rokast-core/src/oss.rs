//! This computer's sound on FreeBSD, whose sound system is OSS. An OSS device gives no copy of what programs play.
//! `virtual_oss` (in FreeBSD's base since 15.0, a port before) does: it makes /dev/dsp, which the programs play to, and
//! a second device, the loopback, from which ffmpeg records it (`-f oss`).
//!
//! Only used on FreeBSD (`is_device`). It is built everywhere, so that its tests run everywhere.
//!
//! A `virtual_oss` whose sound card is missing keeps its devices and gives nothing at all, and ffmpeg would wait in its
//! read for good, and the picture with it. So the device is listened to before it is recorded (`listen`).
use std::ffi::{CStr, CString};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

/// Where `virtual_oss` gives what the programs play. The start script of FreeBSD 15.2 makes it without being told to.
pub const LOOPBACK: &str = "/dev/dsp.loop";

/// How long a device may give nothing before it counts as stuck. A working one gives sound every 8 ms, or silence.
const PATIENCE: Duration = Duration::from_secs(1);

/// The `virtual_oss_dsp` of rc.conf with a loopback, for a playback device: /dev/null = no sound card, nothing is heard
/// here and everything goes to the loopback.
fn setup(plays_to: &str) -> String {
    format!(
        "sysrc virtual_oss_dsp=\"-S -C 2 -c 2 -r 48000 -b 24 -s 8ms -i 8 -f {plays_to} -d dsp -l dsp.loop -t vdsp.ctl\""
    )
}

/// Is this sound source an OSS device? Never on Linux, where every source is a name of the sound server.
pub fn is_device(source: &str) -> bool {
    cfg!(target_os = "freebsd") && source.starts_with("/dev/")
}

/// ffmpeg's input options for the device: the form every client of `virtual_oss` can have.
pub fn input(dev: &str) -> [&str; 8] {
    ["-f", "oss", "-sample_rate", "48000", "-channels", "2", "-i", dev]
}

/// Why a device gives no sound.
#[derive(Debug, Clone, PartialEq)]
pub enum Lack {
    Missing,
    /// This process may not read it. The device's group, and whether that group has this user already (then the user has
    /// only not logged in again since).
    Denied {
        group: String,
        member: bool,
    },
    /// It is there and gives nothing, not even silence.
    Stuck,
    Other(String),
}

impl Lack {
    /// One line: what is wrong with `dev`.
    pub fn why(&self, dev: &str) -> String {
        match self {
            Lack::Missing if dev == LOOPBACK => format!("there is no {dev}: virtual_oss, which makes it, does not run"),
            Lack::Missing => format!("there is no {dev}"),
            Lack::Denied { group, member: false } => {
                format!("this user may not read {dev} (its group is {group}, and the user is not in it)")
            }
            Lack::Denied { group, member: true } => {
                format!("this login may not read {dev} yet (the user was put into its group {group} later)")
            }
            Lack::Stuck => format!("{dev} gives no sound, not even silence: virtual_oss has no working sound card"),
            Lack::Other(e) => format!("{dev}: {e}"),
        }
    }

    /// What to do about it, one step a line.
    pub fn fix(&self, dev: &str, here: &Here) -> Vec<String> {
        match self {
            Lack::Missing if dev == LOOPBACK => {
                let mut steps = vec![];
                if !here.installed {
                    steps.push("pkg install virtual_oss".into());
                }
                steps.push("sysrc virtual_oss_enable=YES".into());
                if !here.card {
                    steps.push(format!("{}   (this computer has no sound card)", setup("/dev/null")));
                } else if !here.loopback {
                    steps.push(format!("{}   (its own setup makes no loopback)", setup("/dev/dsp0")));
                }
                steps.push("service virtual_oss restart   (then start the programs that play again)".into());
                steps
            }
            Lack::Denied { group, member: false } => {
                vec![format!("pw groupmod {group} -m {}   (then log out and in again)", here.user)]
            }
            Lack::Denied { member: true, .. } => vec!["log out and in again".into()],
            Lack::Stuck => vec![
                "with a sound card: plug it in, or name it in virtual_oss_dsp in /etc/rc.conf (-f /dev/dspN)".into(),
                format!("without one: {}", setup("/dev/null")),
                "service virtual_oss restart".into(),
            ],
            _ => vec![],
        }
    }
}

/// What the advice depends on.
pub struct Here {
    /// `virtual_oss` has its start script
    pub installed: bool,
    /// and this script makes the loopback by itself: on 15.2, not the one of the port for FreeBSD 14
    pub loopback: bool,
    pub card: bool,
    pub user: String,
}

impl Here {
    pub fn look() -> Here {
        #[cfg(target_os = "freebsd")]
        let card = crate::freebsd::sound_card();
        #[cfg(not(target_os = "freebsd"))]
        let card = true;
        let scripts = ["/etc/rc.d/virtual_oss", "/usr/local/etc/rc.d/virtual_oss"];
        let user = std::env::var("USER").ok().filter(|u| !u.is_empty()).unwrap_or("USER".into());
        let script = scripts.iter().find_map(|s| std::fs::read_to_string(s).ok());
        Here { installed: script.is_some(), loopback: script.is_some_and(|s| s.contains("dsp.loop")), card, user }
    }
}

/// The name of a group, and whether its list has this process's user.
fn group(gid: u32) -> (String, bool) {
    let (mut buf, mut g) = (vec![0 as libc::c_char; 1 << 16], std::mem::MaybeUninit::<libc::group>::uninit());
    let mut found: *mut libc::group = std::ptr::null_mut();
    // SAFETY: getgrgid_r fills `g`, whose pointers go into `buf`; both live to the end of this function, and they are
    // read only when it says that it found the group. The member list ends with a null pointer.
    unsafe {
        if libc::getgrgid_r(gid, g.as_mut_ptr(), buf.as_mut_ptr(), buf.len(), &mut found) != 0 || found.is_null() {
            return (gid.to_string(), false);
        }
        let g = g.assume_init();
        let me = std::env::var("USER").ok().and_then(|u| CString::new(u).ok());
        let (mut at, mut member) = (g.gr_mem, false);
        while !(*at).is_null() {
            member |= me.as_deref() == Some(CStr::from_ptr(*at));
            at = at.add(1);
        }
        (CStr::from_ptr(g.gr_name).to_string_lossy().into_owned(), member)
    }
}

/// Does `dev` give sound (silence too)? Answers within `PATIENCE`, whatever the device does.
pub fn listen(dev: &str) -> Result<(), Lack> {
    // never waits: a device that is stuck would keep a normal read for good
    let mut f: File = match OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(dev) {
        Ok(f) => f,
        Err(e) => {
            return match (e.kind(), e.raw_os_error()) {
                (_, Some(libc::EBUSY)) => Ok(()), // a real sound card that lets one program in: ours has it
                (ErrorKind::NotFound, _) => Err(Lack::Missing),
                (ErrorKind::PermissionDenied, _) => {
                    let (group, member) = std::fs::metadata(dev).map(|m| group(m.gid())).unwrap_or_default();
                    Err(Lack::Denied { group, member })
                }
                _ => Err(Lack::Other(e.to_string())),
            };
        }
    };
    let (end, mut buf) = (Instant::now() + PATIENCE, [0u8; 4096]);
    loop {
        match f.read(&mut buf) {
            Ok(n) if n > 0 => return Ok(()),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(_) if !Path::new(dev).exists() => return Err(Lack::Missing),
            Err(e) => return Err(Lack::Other(e.to_string())),
        }
        if Instant::now() >= end {
            return Err(Lack::Stuck);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn here(installed: bool, card: bool) -> Here {
        Here { installed, loopback: true, card, user: "ann".into() }
    }

    fn fifo(path: &Path) {
        let p = CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a path ended by 0.
        assert_eq!(unsafe { libc::mkfifo(p.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn a_source_is_a_device_on_freebsd_only() {
        assert_eq!(is_device(LOOPBACK), cfg!(target_os = "freebsd"));
        assert!(!is_device("rokast.monitor"));
    }

    #[test]
    fn a_stuck_device_is_not_waited_for() {
        let t = tempfile::tempdir().unwrap();
        let dev = t.path().join("dsp");
        let d = dev.to_str().unwrap();
        assert_eq!(listen(d), Err(Lack::Missing));
        fifo(&dev);
        // a pipe somebody holds open and writes nothing to, like virtual_oss without its card
        let mut w = OpenOptions::new().read(true).write(true).open(&dev).unwrap();
        let start = Instant::now();
        assert_eq!(listen(d), Err(Lack::Stuck));
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        std::io::Write::write_all(&mut w, &[0; 64]).unwrap(); // silence is sound
        assert_eq!(listen(d), Ok(()));
    }

    #[test]
    fn a_device_this_user_may_not_read() {
        // SAFETY: geteuid has no failure and touches no memory.
        if unsafe { libc::geteuid() } == 0 {
            return; // root may read everything
        }
        let t = tempfile::NamedTempFile::new().unwrap();
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let why = listen(t.path().to_str().unwrap()).unwrap_err();
        assert!(matches!(&why, Lack::Denied { group, .. } if !group.is_empty()), "{why:?}");
    }

    #[test]
    fn the_advice_fits_the_computer() {
        let all = |l: Lack, h: &Here| l.fix(LOOPBACK, h).join("\n");
        let s = all(Lack::Missing, &here(true, true));
        assert!(s.contains("virtual_oss_enable=YES") && s.contains("service virtual_oss restart"), "{s}");
        assert!(!s.contains("pkg install") && !s.contains("/dev/null"), "{s}");
        let s = all(Lack::Missing, &here(false, false));
        assert!(
            s.contains("pkg install virtual_oss") && s.contains("-f /dev/null") && s.contains("-l dsp.loop"),
            "{s}"
        );
        // FreeBSD 14: the port's own setup plays to the card and makes no loopback
        let s = all(Lack::Missing, &Here { loopback: false, ..here(true, true) });
        assert!(s.contains("-f /dev/dsp0") && s.contains("-l dsp.loop") && !s.contains("/dev/null"), "{s}");
        let s = all(Lack::Missing, &Here { loopback: false, ..here(false, false) });
        assert!(s.contains("-f /dev/null") && !s.contains("/dev/dsp0"), "{s}");
        let denied = |member| Lack::Denied { group: "audio".into(), member };
        assert!(all(denied(false), &here(true, true)).contains("pw groupmod audio -m ann"));
        assert_eq!(all(denied(true), &here(true, true)), "log out and in again");
        assert!(all(Lack::Stuck, &here(true, true)).contains("-f /dev/null"));
        assert!(Lack::Missing.fix("/dev/dsp7", &here(true, true)).is_empty()); // virtual_oss does not make that one
    }
}
