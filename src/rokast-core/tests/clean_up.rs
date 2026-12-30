//! Who may ask for the password after a stop. A program of its own, because the stop is one flag for the whole program.
use rokast_core::{p2p::CTRL, privops::run_sudo, stop};
use std::{os::unix::fs::PermissionsExt, time::Duration};

#[test]
fn only_the_clean_up_may_ask_after_a_stop_and_only_while_it_runs() {
    stop::install();
    assert!(!stop::no_question());
    // SAFETY: a signal to ourselves, and its handler was just installed.
    unsafe { libc::raise(libc::SIGTERM) };
    assert!(stop::no_question(), "before the clean-up");
    // as root the helper is started without sudo, so it is the same program
    let t = tempfile::tempdir().unwrap();
    let sudo = t.path().join("sudo");
    std::fs::write(&sudo, "#!/bin/sh\necho asked >> \"${0%/*}/asked\"\nexit 1\n").unwrap();
    std::fs::set_permissions(&sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", t.path().display()));
    let env = [("PATH", t.path()), ("ROKAST_HELPER", &sudo)].map(|(k, v)| (k.to_string(), v.display().to_string()));
    let ask = || run_sudo(&["sudo", "ls", CTRL], true, Duration::from_secs(1), &env.clone().into()).unwrap_err();
    let asked = || std::fs::read_to_string(t.path().join("asked")).unwrap_or_default().lines().count();
    assert!(ask().contains("stopped before asking for the password"));
    assert_eq!(asked(), 0, "sudo isn't even started");
    stop::clean_up(ask);
    assert_eq!(asked(), 1, "what the stop kept back is not a refusal");
    stop::clean_up(ask);
    assert_eq!(asked(), 1, "a refusal is one, in the clean-up too");
    let answer = stop::clean_up(|| {
        assert!(!stop::no_question(), "in the clean-up");
        stop::clean_up(|| assert!(!stop::no_question(), "in one inside it"));
        assert!(!stop::no_question(), "still in the outer one");
        7
    });
    assert_eq!(answer, 7);
    assert!(stop::no_question(), "after the clean-up");
}
