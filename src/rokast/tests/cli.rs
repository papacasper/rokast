//! The `rokast` binary as a black box: a fake GitHub on localhost counts requests.
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Answers every request with a release tagged v9.9.9; returns its URL and the request counter.
fn fake_github() -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/repos/x/releases/latest", l.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let mut req = [0u8; 2048];
            let _ = c.read(&mut req);
            h.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"tag_name": "v9.9.9", "html_url": "https://example.invalid/rel"}"#;
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, hits)
}

fn rokast(home: &Path, url: &str, args: &[&str], envs: &[(&str, &str)]) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new(env!("CARGO_BIN_EXE_rokast"))
        .args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("ROKAST_ROOT", root)
        .env("ROKAST_CONFIG", home.join("rokast.conf"))
        .env("ROKAST_UPDATE_URL", url)
        .envs(envs.iter().copied())
        .output()
        .unwrap();
    assert!(out.status.success(), "rokast {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn test_newer_tag_shows_notice_once_a_day() {
    let t = tempfile::tempdir().unwrap();
    let (url, hits) = fake_github();
    let out = rokast(t.path(), &url, &["version", "--check"], &[]);
    assert!(out.contains("rokast 9.9.9 is available: https://example.invalid/rel"), "{out}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    rokast(t.path(), &url, &["version", "--check"], &[]); // same day: answered from the cache
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let d: serde_json::Value =
        serde_json::from_str(&rokast(t.path(), &url, &["version", "--check", "--json"], &[])).unwrap();
    assert_eq!(d["newer"], true);
    assert_eq!((d["latest"].as_str(), d["checked"].as_bool()), (Some("9.9.9"), Some(false)));
}

#[test]
fn test_check_updates_0_makes_no_request_from_the_binary() {
    let t = tempfile::tempdir().unwrap();
    let (url, hits) = fake_github();
    let out = rokast(t.path(), &url, &["version", "--check"], &[("CHECK_UPDATES", "0")]);
    assert!(out.contains("update check is off"), "{out}");
    std::fs::write(t.path().join("rokast.conf"), "CHECK_UPDATES=0\n").unwrap();
    rokast(t.path(), &url, &["version", "--check", "--json"], &[]);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[test]
fn programs_are_looked_up_in_sbin_too() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    // a normal user's PATH on Debian; the xrandr in it writes down the PATH that rokast's programs get
    let xrandr = t.path().join("xrandr");
    std::fs::write(&xrandr, "#!/bin/sh\necho \"$PATH\" > \"$HOME/path\"\n").unwrap();
    std::fs::set_permissions(&xrandr, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/local/bin:/usr/bin:/bin", t.path().display());
    rokast(t.path(), "", &["monitors"], &[("PATH", &path), ("CAPTURE", "x11")]);
    let got = std::fs::read_to_string(t.path().join("path")).unwrap();
    assert_eq!(got.trim(), format!("{path}:/usr/sbin:/sbin"));
    // already there: PATH stays as it is
    let path = format!("{}:/sbin:/usr/sbin:/usr/bin:/bin", t.path().display());
    rokast(t.path(), "", &["monitors"], &[("PATH", &path), ("CAPTURE", "x11")]);
    assert_eq!(std::fs::read_to_string(t.path().join("path")).unwrap().trim(), path);
}

/// `rokast start` with the reader of its output gone, as when its terminal is closed, then a SIGHUP; its exit code.
fn hang_up(ignored: bool) -> Option<i32> {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    // the search for the TV waits in this `iw` until the signal has been sent
    let iw = t.path().join("iw");
    std::fs::write(&iw, "#!/bin/sh\n: > \"$HOME/asked\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.05; done\n").unwrap();
    std::fs::set_permissions(&iw, std::fs::Permissions::from_mode(0o755)).unwrap();
    let trap = if ignored { "trap '' HUP; " } else { "" }; // what nohup does
    let mut p = Command::new("/bin/sh")
        .args(["-c", &format!("{trap}exec \"$0\" \"$@\""), env!("CARGO_BIN_EXE_rokast")])
        .args(["start", "--mac", "02:00:00:00:00:01"])
        .env_clear()
        .env("PATH", format!("{}:{}", t.path().display(), std::env::var("PATH").unwrap_or_default()))
        .env("HOME", t.path())
        .env("XDG_RUNTIME_DIR", t.path())
        .env("ROKAST_CONFIG", t.path().join("rokast.conf"))
        .env("ROKAST_HELPER", "none") // no password prompt, no root
        .env("ENCODER", "none") // a start that goes on ends here, before it changes anything
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    while !t.path().join("asked").exists() {
        assert!(p.try_wait().unwrap().is_none(), "ended before the search");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(p.stdout.take());
    assert!(Command::new("kill").args(["-HUP", &p.id().to_string()]).status().unwrap().success());
    std::fs::write(t.path().join("go"), "").unwrap();
    p.wait().unwrap().code()
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "waits in `iw`, which the search does not ask there")]
fn a_closed_terminal_stops_the_session_like_ctrl_c() {
    assert_eq!(hang_up(false), Some(0)); // None: killed by the signal; 101: a panic on the closed output
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "waits in `iw`, which the search does not ask there")]
fn nohup_still_keeps_the_session_running() {
    assert_eq!(hang_up(true), Some(1)); // it went on, to the ENCODER error
}

/// `rokast start` in an empty home, with nothing in PATH.
fn start(home: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rokast"))
        .args(["start", "--mac", "02:00:00:00:00:01"])
        .env_clear()
        .env("PATH", home)
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", home)
        .env("ROKAST_CONFIG", home.join("rokast.conf"))
        .env("ROKAST_HELPER", "none") // no password prompt, no root
        .env("ENCODER", "libx264")
        .output()
        .unwrap()
}

/// The way over the home network is not encrypted, so nothing goes there before LINK says so. The search alone would take
/// seconds.
#[test]
#[cfg(target_os = "freebsd")]
fn nothing_goes_over_the_home_network_unasked() {
    let t = tempfile::tempdir().unwrap();
    for conf in ["", "LINK=\n", "LINK=direct\n"] {
        std::fs::write(t.path().join("rokast.conf"), conf).unwrap();
        let t0 = std::time::Instant::now();
        let out = start(t.path());
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{conf:?}: {said}");
        assert!(said.contains("status: error") && said.contains("set LINK=lan"), "{conf:?}: {said}");
        assert!(!said.contains("status: scanning"), "{conf:?}: {said}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(3), "{conf:?} took {:?}", t0.elapsed());
    }
}

#[test]
fn a_second_start_leaves_the_running_session_alone() {
    let t = tempfile::tempdir().unwrap();
    // the running session: its lock, and what it saved to put the sound back later
    let env = [("XDG_RUNTIME_DIR".to_string(), t.path().display().to_string())].into();
    let _running = rokast_core::update::hold_session(&env).unwrap();
    let saved = rokast_core::audio::state_file(&env);
    std::fs::write(&saved, r#"{"default": null, "module": null, "moved": {}}"#).unwrap();
    let out = start(t.path());
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1));
    assert!(said.starts_with("status: error another rokast session is running"), "{said}");
    assert!(saved.exists());
}

#[test]
fn a_start_that_cannot_lock_says_so_and_goes_on() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("rokast"), "").unwrap(); // a file where the lock's folder should be
    let out = start(t.path());
    let said = String::from_utf8_lossy(&out.stdout);
    let lock = t.path().join("rokast/session.lock");
    assert!(said.starts_with(&format!("could not lock {}, going on without: ", lock.display())), "{said}");
    // it ends later, at the TV or ffmpeg it can't find; on FreeBSD at the missing LINK=lan
    let next = if cfg!(target_os = "freebsd") { "\nstatus: error Wi-Fi Direct" } else { "\nstatus: scanning" };
    assert!(said.contains(next), "{said}");
    assert!(!said.contains("another rokast session"), "{said}");
}

/// A program with a process group of its own. All of it is ended on every way out of the test.
struct Group(std::process::Child);

impl Drop for Group {
    fn drop(&mut self) {
        let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", self.0.id())]).output();
        let _ = self.0.wait();
    }
}

/// Does `test` come true within 10 s?
fn soon(mut test: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !test() {
        if std::time::Instant::now() >= end {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

/// When the stop comes: while sudo asks, or asks again (the first helper has died), just before that (while pkexec finds no
/// agent), or before the second question, after the first helper died. Undo: before the second question too, but that one is
/// for the TV screen an earlier session left behind, and no check of the stop lies between the two.
#[derive(PartialEq)]
enum StopComes {
    Asked,
    Again,
    Before,
    Between,
    Undo,
}

/// `rokast start` with `args` and this LINK, told to stop around the password question, must end as stopped.
fn stop_at_the_password(link: &str, args: &[&str], when: StopComes) {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    let t = tempfile::tempdir().unwrap();
    let asked = matches!(when, StopComes::Asked | StopComes::Again);
    let between = matches!(when, StopComes::Between | StopComes::Undo);
    let programs = [
        // the password never comes. Like the real one while it checks a password, it passes over the first SIGTERM, and it
        // puts the terminal right at the next, not at SIGKILL
        (
            "sudo",
            r#"[ -n "$FIRST_DIES" ] && [ ! -e "$HOME/first" ] && { : > "$HOME/first"; echo '{"ready":true}'; exit; }
trap 'trap ": > \"$HOME/echo-on\"; exit 1" TERM' TERM
: > "$HOME/asked"
sleep 20 >/dev/null 2>&1 &
wait
wait"#,
        ),
        ("pkexec", if when == StopComes::Before { "kill -TERM $PPID; exit 127" } else { "exit 127" }),
        ("ip", "exit 1"), // in no network: nothing is searched
        ("iw", "exit 1"),
        ("ffmpeg", "exit 0"),
        ("xrandr", "[ -z \"$STOP_BETWEEN\" ] || kill -TERM $PPID; echo ' 0: +*eDP-1 1920/344x1080/194+0+0  eDP-1'"),
    ];
    for (name, text) in programs {
        let path = t.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let conf = format!("LINK={link}\nCAPTURE=x11\nDISPLAY=:0\nENCODER=libx264\nAUDIO=off\n");
    std::fs::write(t.path().join("rokast.conf"), conf).unwrap();
    if when == StopComes::Undo {
        std::fs::create_dir(t.path().join("rokast")).unwrap();
        let left = r#"{"display":":0","output":"HDMI-2","debugfs":"/sys/kernel/debug/dri/1/HDMI-A-2","positions":[],
            "fb":[1920,1080],"notify":null}"#;
        std::fs::write(t.path().join("rokast/extend.json"), left).unwrap();
    }
    let printed = t.path().join("printed"); // a file: reading a pipe could block
    let p = Command::new(env!("CARGO_BIN_EXE_rokast"))
        .arg("start")
        .args(args)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", t.path().display()))
        .env("HOME", t.path())
        .env("XDG_RUNTIME_DIR", t.path())
        .env("ROKAST_CONFIG", t.path().join("rokast.conf"))
        .env("ROKAST_HELPER", "/bin/true") // never reached
        .env("STOP_BETWEEN", if between { "1" } else { "" })
        .env("FIRST_DIES", if between || when == StopComes::Again { "1" } else { "" })
        .stdout(std::fs::File::create(&printed).unwrap())
        .process_group(0)
        .spawn()
        .unwrap();
    let mut p = Group(p);
    assert!(!asked || soon(|| t.path().join("asked").exists()), "it did not ask");
    assert!(!asked || Command::new("kill").args(["-TERM", &p.0.id().to_string()]).status().unwrap().success());
    assert!(soon(|| p.0.try_wait().unwrap().is_some()), "the stop did not end it");
    let said = std::fs::read_to_string(&printed).unwrap();
    assert_eq!(p.0.wait().unwrap().code(), Some(0), "{said}");
    assert!(said.ends_with("\nstopping\nstatus: stopped\n"), "{said}");
    assert!(!said.contains("\nerror: "), "{said}");
    assert!(!asked || t.path().join("echo-on").exists(), "sudo had no chance to switch the terminal's echo on again");
    assert!(asked || !t.path().join("asked").exists(), "it asked for the password after the stop");
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_while_sudo_asks_for_the_password_ends_it() {
    stop_at_the_password("direct", &["--mac", "02:00:00:00:00:01"], StopComes::Asked);
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_at_the_password_of_the_search_is_no_error() {
    stop_at_the_password("direct", &["Some TV"], StopComes::Asked);
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_at_the_password_after_the_home_network_does_not_ask_again() {
    stop_at_the_password("auto", &["--mac", "02:00:00:00:00:01"], StopComes::Asked);
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_at_the_second_password_question_ends_it() {
    stop_at_the_password("direct", &["--mac", "02:00:00:00:00:01"], StopComes::Again);
    stop_at_the_password("auto", &["--mac", "02:00:00:00:00:01"], StopComes::Again);
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_just_before_the_password_is_asked_for_ends_it() {
    stop_at_the_password("direct", &["--mac", "02:00:00:00:00:01"], StopComes::Before);
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_before_the_second_password_question_ends_it() {
    stop_at_the_password("direct", &["--mac", "02:00:00:00:00:01"], StopComes::Between);
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_before_a_question_with_no_check_in_between_ends_it() {
    stop_at_the_password("direct", &["--mac", "02:00:00:00:00:01"], StopComes::Undo);
}

/// `rokast start`, whose helper dies at the request `at`. The stop comes `when`: "with" that, or while the start has "asked"
/// for the password again, or after its answer, before the "next" round. It must end as stopped, and clean up. What it said.
fn stop_after_the_helper_died(at: &str, when: &str) -> String {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    let t = tempfile::tempdir().unwrap();
    // sudo is the helper as well: it says yes to everything, and one text fits every question. The first one dies. The
    // second one gets its password at once, or after 1 s if no SIGTERM comes first (with), or never (asked).
    let sudo = r#"n=1
while [ -e "$HOME/sudo$n" ]; do n=$((n + 1)); done
[ $n$WHEN != 2with ] || trap ': > "$HOME/cut-short"; exit 1' TERM
[ $n$WHEN != 2asked ] || trap 'exit 1' TERM
: > "$HOME/sudo$n"
[ $n$WHEN != 2with ] || sleep 1
[ $n$WHEN != 2asked ] || { sleep 20 >/dev/null 2>&1 & wait; }
echo '{"ready":true}'
id=0
while read -r op; do
    id=$((id + 1))
    case "$n$op" in 1*"\"$AT\""*) [ $WHEN != with ] || kill -TERM $PPID; exit ;; esac
    if [ $WHEN = next ] && [ ! -e "$HOME/stopped" ] && grep -q '^status: retrying' "$HOME/printed"; then
        : > "$HOME/stopped"
        kill -TERM $PPID
    fi
    [ $n = 1 ] || echo "$op" >> "$HOME/cleaned"
    printf '%s\n' '{"id":'$id',"ok":true,"code":0,"stdout":"p2p-dev-wlan0 wlan0\n02:00:00:00:00:01\np2p_device_address=02:00:00:00:00:99","stderr":"","error":""}'
done"#;
    let programs = [
        ("sudo", sudo),
        ("pkexec", "exit 127"),
        ("ip", "exit 1"),
        ("iw", "exit 1"),
        ("nmcli", "exit 1"),
        ("ffmpeg", "exit 0"),
        ("xrandr", "echo ' 0: +*eDP-1 1920/344x1080/194+0+0  eDP-1'"),
    ];
    for (name, text) in programs {
        let path = t.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let conf = "LINK=direct\nCAPTURE=x11\nDISPLAY=:0\nENCODER=libx264\nAUDIO=off\n";
    std::fs::write(t.path().join("rokast.conf"), conf).unwrap();
    let printed = t.path().join("printed");
    let p = Command::new(env!("CARGO_BIN_EXE_rokast"))
        .args(["start", "--mac", "02:00:00:00:00:01"])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", t.path().display()))
        .env("HOME", t.path())
        .env("XDG_RUNTIME_DIR", t.path())
        .env("ROKAST_CONFIG", t.path().join("rokast.conf"))
        .env("ROKAST_HELPER", "/bin/true")
        .env("AT", at)
        .env("WHEN", when)
        .stdout(std::fs::File::create(&printed).unwrap())
        .process_group(0)
        .spawn()
        .unwrap();
    let mut p = Group(p);
    assert!(soon(|| t.path().join("sudo2").exists()), "it did not ask again");
    if when == "asked" {
        assert!(Command::new("kill").args(["-TERM", &p.0.id().to_string()]).status().unwrap().success());
    }
    assert!(soon(|| p.0.try_wait().unwrap().is_some()), "it did not end");
    let said = std::fs::read_to_string(&printed).unwrap();
    assert_eq!(p.0.wait().unwrap().code(), Some(0), "{said}");
    assert!(said.ends_with("\nstopping\nstatus: stopped\n"), "{said}");
    assert_eq!(said.matches("\nstatus: joining").count(), 1, "it joined again after the stop: {said}");
    assert!(!t.path().join("cut-short").exists(), "the stop before it ended the question of the clean-up");
    let cleaned = std::fs::read_to_string(t.path().join("cleaned")).unwrap_or_default();
    assert!(cleaned.contains("terminate"), "our supplicant was not ended: {cleaned}");
    said
}

/// The clean-up asks for the password once more, and gets its answer.
#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn the_clean_up_after_a_stop_may_ask_for_the_password() {
    stop_after_the_helper_died("p2p_peers", "with");
}

/// The search ends with an error, and the question comes after it. The error is said, but nothing is tried again.
#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_at_a_question_after_an_error_ends_it_and_the_error_is_said() {
    let said = stop_after_the_helper_died("p2p_peers", "asked");
    assert!(said.contains("\nerror: sudo wpa_cli") && said.contains("p2p_peers: helper exited"), "{said}");
    assert!(!said.contains("status: retrying"), "{said}");
}

/// The search goes on without this answer, so the question comes in the middle of it.
#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_at_a_question_in_the_middle_of_a_join_ends_it() {
    let said = stop_after_the_helper_died("p2p_peer", "asked");
    assert!(!said.contains("status: retrying") && !said.contains("status: error"), "{said}");
}

#[test]
#[cfg_attr(target_os = "freebsd", ignore = "the password is asked for only with Wi-Fi Direct")]
fn a_stop_between_two_rounds_does_not_join_again() {
    let said = stop_after_the_helper_died("p2p_peers", "next");
    assert!(said.contains("\nstatus: retrying"), "{said}");
}
