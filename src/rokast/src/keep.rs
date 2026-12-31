//! "Keep this screen?" after SCREEN=extend changed the screens (X11). A change of screens can leave all of them black,
//! with no way to see what to click, so it is undone unless the user says to keep it in time, as the display settings
//! of a desktop do. In a terminal: Enter. In the app: its button, which sends SIGUSR1. Nobody to ask (a script, a
//! service): the screen stays, as before.

use rokast_core::{stop, Env};
use std::cell::Cell;
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SECONDS: u64 = 15;

pub const NOT_KEPT: &str = "the second screen was not kept in 15 seconds, so it was removed. Start again and keep it, \
                            or turn \"second screen\" off to mirror";

/// Kept once: a session that joins the TV again does not ask again.
static KEPT: AtomicBool = AtomicBool::new(false);

#[derive(Debug, PartialEq)]
pub enum Look {
    Nothing,
    Kept,
    Expired,
}

#[derive(Default)]
pub struct Keep {
    until: Cell<Option<Instant>>,
    terminal: Cell<bool>,
}

impl Keep {
    /// Start the countdown. The lines to print, or None when there is nothing to ask.
    pub fn ask(&self, env: &Env) -> Option<String> {
        if KEPT.load(Ordering::SeqCst) {
            return None;
        }
        let app = env.get("ROKAST_CONFIRM").is_some_and(|v| v == "app");
        let terminal = !app && std::io::stdin().is_terminal();
        if !app && !terminal {
            return None;
        }
        stop::take_keep(); // nothing said before the question counts
        if terminal {
            // SAFETY: drops what was typed and not yet read, so an earlier Enter can't answer
            unsafe { libc::tcflush(0, libc::TCIFLUSH) };
        }
        self.terminal.set(terminal);
        self.until.set(Some(Instant::now() + Duration::from_secs(SECONDS)));
        Some(if terminal {
            format!("extend: keep this screen? Press Enter within {SECONDS} seconds, or it is removed.")
        } else {
            format!("status: confirm {SECONDS}")
        })
    }

    pub fn look(&self) -> Look {
        let Some(until) = self.until.get() else { return Look::Nothing };
        let answered = stop::take_keep() || (self.terminal.get() && entered());
        let look = judge(until, Instant::now(), answered);
        if look != Look::Nothing {
            self.until.set(None);
        }
        if look == Look::Kept {
            KEPT.store(true, Ordering::SeqCst);
        }
        look
    }
}

fn judge(until: Instant, now: Instant, answered: bool) -> Look {
    match (answered, now >= until) {
        (true, _) => Look::Kept,
        (false, true) => Look::Expired,
        (false, false) => Look::Nothing,
    }
}

/// A line waiting on the terminal, read without waiting for one.
fn entered() -> bool {
    let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd, no wait
    if unsafe { libc::poll(&mut fd, 1, 0) } <= 0 || fd.revents & libc::POLLIN == 0 {
        return false;
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::{judge, Look, NOT_KEPT, SECONDS};
    use std::time::{Duration, Instant};

    #[test]
    fn test_judge() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        assert_eq!(judge(later, now, false), Look::Nothing);
        assert_eq!(judge(later, now, true), Look::Kept);
        assert_eq!(judge(now, later, false), Look::Expired);
        assert_eq!(judge(now, later, true), Look::Kept);
        assert!(NOT_KEPT.contains(&SECONDS.to_string()));
    }
}
