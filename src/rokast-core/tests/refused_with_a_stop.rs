//! A password that is refused in the same moment as a stop. A program of its own, because the stop and the refusal are
//! kept for the whole program.
use rokast_core::{p2p::CTRL, privops::run_sudo, stop};
use std::{os::unix::fs::PermissionsExt, time::Duration};

/// It looks like a question that the stop ended (Ctrl+C ends sudo as well), so the clean-up asks once more.
#[test]
fn a_refusal_together_with_a_stop_leaves_the_clean_up_one_question() {
    stop::install();
    let t = tempfile::tempdir().unwrap();
    // as root the helper is started without sudo, so it is the same program. Its output ends first: that is the refusal
    let sudo = t.path().join("sudo");
    let text = r#"#!/bin/sh
echo asked >> "${0%/*}/asked"
exec >&-
kill -TERM $PPID
sleep 0.1
echo 'sudo: 3 incorrect password attempts' >&2
exit 1
"#;
    std::fs::write(&sudo, text).unwrap();
    std::fs::set_permissions(&sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", t.path().display()));
    let env = [("PATH", t.path()), ("ROKAST_HELPER", &sudo)].map(|(k, v)| (k.to_string(), v.display().to_string()));
    let ask = || run_sudo(&["sudo", "ls", CTRL], true, Duration::from_secs(1), &env.clone().into()).unwrap_err();
    let asked = || std::fs::read_to_string(t.path().join("asked")).unwrap_or_default().lines().count();
    let refused = ask();
    assert!(refused.contains("3 incorrect password attempts") && stop::stopped(), "{refused}");
    ask();
    assert_eq!(asked(), 1, "nothing but the clean-up asks after a stop");
    stop::clean_up(ask);
    assert_eq!(asked(), 2, "the clean-up may ask");
    stop::clean_up(ask);
    assert_eq!(asked(), 2, "but only once");
}
