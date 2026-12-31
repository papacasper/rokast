//! Stopping `rokast start`: SIGTERM/SIGINT/SIGHUP set a flag that every wait polls (Python turns SIGTERM into
//! KeyboardInterrupt). The teardown that follows runs whatever the flag says.
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);

thread_local! {
    static CLEANING_UP: Cell<bool> = const { Cell::new(false) };
}

/// Why a step of `start` ended early: stopped by the user (not an error), or an error to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    Stop,
    Err(String),
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail::Err(e)
    }
}

impl From<&str> for Fail {
    fn from(e: &str) -> Self {
        Fail::Err(e.into())
    }
}

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// SIGTERM, SIGINT and SIGHUP (the terminal was closed) set the flag instead of killing the process. Under `nohup`
/// SIGHUP stays ignored.
pub fn install() {
    let keep = on_keep as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an atomic. Without it SIGUSR1 would end the process.
    unsafe {
        libc::signal(libc::SIGUSR1, keep);
    }
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
        if libc::signal(libc::SIGHUP, handler) == libc::SIG_IGN {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
        }
    }
}

/// SIGUSR1: the app's "Keep this screen" button.
static KEEP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_keep(_: libc::c_int) {
    KEEP.store(true, Ordering::SeqCst);
}

/// Whether SIGUSR1 came since the last call.
pub fn take_keep() -> bool {
    KEEP.swap(false, Ordering::SeqCst)
}

pub fn stopped() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Run a session's clean-up: it may ask for the password after a stop, too, and a stop doesn't end that question.
pub fn clean_up<T>(f: impl FnOnce() -> T) -> T {
    let before = CLEANING_UP.replace(true);
    let res = f();
    CLEANING_UP.set(before);
    res
}

/// A stop was asked for, and this is not the clean-up: nothing may ask for the password now.
pub fn no_question() -> bool {
    stopped() && !CLEANING_UP.get()
}

/// Err(Stop) once a stop was asked for.
pub fn check() -> Result<(), Fail> {
    if stopped() {
        Err(Fail::Stop)
    } else {
        Ok(())
    }
}

/// Sleep `d`, waking early (Err(Stop)) when a stop is asked for.
pub fn sleep(d: Duration) -> Result<(), Fail> {
    let end = Instant::now() + d;
    loop {
        check()?;
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}
