//! The privileged helper process: it must refuse anything that is not an allow-listed operation,
//! and it must do that without being root (validation happens before any command is spawned).
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn helper() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rokast-helper"))
}

#[test]
fn arguments_are_refused() {
    let out = helper().arg("--evil").output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).is_empty());
}

#[test]
fn bad_requests_are_rejected_and_a_shell_is_not_an_operation() {
    let mut child = helper().stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut ready = String::new();
        let _ = output.read_line(&mut ready);
        let requests = [
            r#"{"id":1,"timeout_ms":1000,"op":{"op":"exec","cmd":"bash"}}"#,
            r#"{"id":2,"timeout_ms":1000,"op":{"op":"wpa","own":false,"iface":"wlan0","args":["reconfigure"]}}"#,
            r#"{"id":3,"timeout_ms":1000,"op":{"op":"iw_del","iface":"wlan0"}}"#,
            r#"{"id":4,"timeout_ms":0,"op":{"op":"ls_ctrl"}}"#,
        ];
        let mut lines = Vec::new();
        for req in requests {
            if writeln!(input, "{req}").is_err() {
                break;
            }
            let mut line = String::new();
            if output.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            lines.push(line);
        }
        drop(input);
        tx.send((ready, lines)).ok();
    });
    let (ready, lines) = rx.recv_timeout(Duration::from_secs(3)).expect("helper hung");
    let _ = child.kill();
    let _ = child.wait();
    assert!(ready.contains(r#""ready":true"#), "{ready}");
    assert_eq!(lines.len(), 4, "{lines:?}");
    for line in &lines {
        assert!(line.contains(r#""ok":false"#), "{line}");
        assert!(line.contains("rejected:"), "{line}");
        assert!(!line.contains(r#""ok":true"#), "{line}");
    }
    assert!(lines[0].contains("bad request"), "{}", lines[0]);
    assert!(lines[1].contains("rejected:"), "{}", lines[1]);
    assert!(lines[2].contains("group iface"), "{}", lines[2]);
    assert!(lines[3].contains("bad timeout"), "{}", lines[3]);
}

#[test]
fn ctrl_c_and_a_closed_terminal_leave_the_helper_for_the_teardown() {
    for signal in ["-INT", "-HUP"] {
        let mut child = helper().stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert!(line.contains(r#""ready":true"#), "{line}");
        assert!(Command::new("kill").args([signal, &child.id().to_string()]).status().unwrap().success());
        std::thread::sleep(Duration::from_millis(200));
        line.clear();
        let sent = writeln!(input, r#"{{"id":1,"timeout_ms":1000,"op":{{"op":"iw_del","iface":"wlan0"}}}}"#);
        let _ = output.read_line(&mut line);
        drop(input); // this still ends it
        let status = child.wait().unwrap();
        assert!(sent.is_ok() && line.contains("rejected:") && status.success(), "{signal}: {sent:?} {line:?} {status}");
    }
}
