//! scripts/askpass: its window ends together with the sudo that asked. `sh` is the stand-in for sudo, a `zenity` in a
//! folder of its own the one for the window.
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const ASKPASS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/askpass");

/// A program that starts scripts/askpass and waits for it, as sudo does.
fn sudo(dir: &Path, zenity: &str) -> Child {
    let z = dir.join("zenity");
    fs::write(&z, format!("#!/bin/sh\n{zenity}\n")).unwrap();
    fs::set_permissions(&z, fs::Permissions::from_mode(0o755)).unwrap();
    Command::new("sh")
        .args(["-c", "\"$0\"; exit $?", ASKPASS])
        .env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn the_password_window_ends_with_sudo() {
    if !Command::new("setpriv").args(["--pdeathsig", "TERM", "true"]).status().is_ok_and(|s| s.success()) {
        return; // no setpriv here: askpass can't do it either
    }
    let t = tempfile::tempdir().unwrap();
    let mut asks = sudo(t.path(), "echo open; exec sleep 20");
    let mut out = asks.stdout.take().unwrap();
    let mut said = [0; 5];
    out.read_exact(&mut said).unwrap();
    assert_eq!(&said, b"open\n");
    asks.kill().unwrap();
    asks.wait().unwrap();
    // the window has the other end of this pipe: it is closed when the window is gone
    let (tx, gone) = mpsc::channel();
    std::thread::spawn(move || tx.send(out.read_to_end(&mut Vec::new()).is_ok()));
    assert_eq!(gone.recv_timeout(Duration::from_secs(5)), Ok(true), "the window stayed open");
}

#[test]
fn the_password_comes_through() {
    let t = tempfile::tempdir().unwrap();
    let out = sudo(t.path(), "echo made-up").wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"made-up\n");
}
