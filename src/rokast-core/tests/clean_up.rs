//! Who may ask for the password after a stop. A program of its own, because the stop is one flag for the whole program.
use rokast_core::stop;

#[test]
fn only_the_clean_up_may_ask_after_a_stop_and_only_while_it_runs() {
    stop::install();
    assert!(!stop::no_question());
    // SAFETY: a signal to ourselves, and its handler was just installed.
    unsafe { libc::raise(libc::SIGTERM) };
    assert!(stop::no_question(), "before the clean-up");
    let answer = stop::clean_up(|| {
        assert!(!stop::no_question(), "in the clean-up");
        stop::clean_up(|| assert!(!stop::no_question(), "in one inside it"));
        assert!(!stop::no_question(), "still in the outer one");
        7
    });
    assert_eq!(answer, 7);
    assert!(stop::no_question(), "after the clean-up");
}
