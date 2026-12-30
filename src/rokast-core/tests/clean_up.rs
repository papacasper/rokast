//! Who may ask for the password after a stop. A program of its own, because the stop is one flag for the whole program.
use rokast_core::{p2p::CTRL, privops::run_sudo, stop};
use std::time::Duration;

#[test]
fn only_the_clean_up_may_ask_after_a_stop_and_only_while_it_runs() {
    stop::install();
    assert!(!stop::no_question());
    // SAFETY: a signal to ourselves, and its handler was just installed.
    unsafe { libc::raise(libc::SIGTERM) };
    assert!(stop::no_question(), "before the clean-up");
    // sudo isn't even started: there is none in this PATH
    let env = [("PATH", "/nonexistent"), ("ROKAST_HELPER", "/bin/true")].map(|(k, v)| (k.to_string(), v.to_string()));
    let refused = run_sudo(&["sudo", "ls", CTRL], true, Duration::from_secs(1), &env.into()).unwrap_err();
    assert!(refused.contains("stopped before asking for the password"), "{refused}");
    let answer = stop::clean_up(|| {
        assert!(!stop::no_question(), "in the clean-up");
        stop::clean_up(|| assert!(!stop::no_question(), "in one inside it"));
        assert!(!stop::no_question(), "still in the outer one");
        7
    });
    assert_eq!(answer, 7);
    assert!(stop::no_question(), "after the clean-up");
}
