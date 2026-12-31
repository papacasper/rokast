//! The size of the shared window is read with `pw-dump` while the session runs. One that is slow, or never answers, must
//! not hold up the session loop (the TV's requests, Stop), against a fake pw-dump.
//! One test only: it sets PATH for the whole test program.
use rokast_core::capture::Capture;
use rokast_core::Env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_millis(700);

fn pw_dump(bin: &Path, script: &str) {
    let new = bin.join("new");
    fs::write(&new, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(new, bin.join("pw-dump")).unwrap();
}

/// Calls `check` as the session loop does, until it starts the capture again or `time` is over. No call may take long.
fn watch(c: &mut Capture, time: Duration) -> Option<String> {
    let end = Instant::now() + time;
    while Instant::now() < end {
        let t0 = Instant::now();
        let why = c.check().unwrap();
        assert!(t0.elapsed() < LIMIT, "check took {:?}", t0.elapsed());
        if why.is_some() {
            return why;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

#[test]
fn a_slow_pw_dump_does_not_hold_up_the_session() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().display();
    std::env::set_var("PATH", format!("{dir}:/usr/bin:/bin"));
    let sh = |c: &str| vec!["sh".to_string(), "-c".into(), c.into()];
    let answer = |w: u32| {
        let size = format!(r#"{{"width":{w},"height":450}}"#);
        format!(r#"echo '[{{"info":{{"params":{{"Format":[{{"size":{size}}}]}}}}}}]'; echo >> {dir}/{w}"#)
    };

    // it answers after a second: a new size is still seen
    pw_dump(t.path(), &format!("sleep 1; {}", answer(1280)));
    let mut c = Capture::start(sh("cat"), ":0", &Env::new(), Some((sh("exec sleep 60"), -1)), Some(1)).unwrap();
    let lines = |file: &str| fs::read_to_string(t.path().join(file)).unwrap_or_default().lines().count();
    let end = Instant::now() + Duration::from_secs(30);
    while lines("1280") < 2 && Instant::now() < end {
        assert_eq!(watch(&mut c, Duration::from_millis(100)), None);
    }
    pw_dump(t.path(), &format!("sleep 1; {}", answer(800)));
    assert_eq!(watch(&mut c, Duration::from_secs(30)).as_deref(), Some("the shared window is now 800x450"));

    // a script whose own program never answers and holds the output open: ended with it, also at Stop
    pw_dump(t.path(), &format!("sleep 10 & echo $! >> {dir}/left; wait"));
    let end = Instant::now() + Duration::from_secs(30);
    while lines("left") < 2 && Instant::now() < end {
        assert_eq!(watch(&mut c, Duration::from_millis(100)), None);
    }
    let t0 = Instant::now();
    drop(c);
    assert!(t0.elapsed() < LIMIT, "stopping took {:?}", t0.elapsed());
    std::thread::sleep(Duration::from_millis(500));
    for pid in fs::read_to_string(t.path().join("left")).unwrap().lines() {
        // gone, or ended and not yet reaped
        let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        assert!(line.is_empty(), "still running: {}", String::from_utf8_lossy(&line));
    }
}
