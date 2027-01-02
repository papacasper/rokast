//! Does the TV play the stream it took? Its own media player says so (ECP, port 8060). Now and then a Roku accepts the
//! stream and stays black: its player then says "buffer", or "play" at a position that never moves.
use crate::lan::{ecp_get, tag};
use std::time::{Duration, Instant};

/// How long the TV gets. Starts that showed a picture had a moving position within 4 s on the TV this was measured on.
pub const WAIT: Duration = Duration::from_secs(12);

/// A TV answers within 0.1 s, also when it stays black. On a link that is full it takes longer, and there a stream may
/// just need its time.
pub const QUICK: Duration = Duration::from_millis(250);

/// From here on a position has moved, also when it is the first one we see.
const MOVED_MS: u64 = 500;

/// What the TV's player says; no `position` when the report has none that can be read.
pub struct Report {
    state: String,
    position: Option<u64>,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.position {
            Some(ms) => write!(f, "{}, position {ms} ms", self.state),
            None => write!(f, "{}, no position", self.state),
        }
    }
}

/// None also for half a report, and for one in which the player has an error.
fn parse(xml: &str) -> Option<Report> {
    let (player, inside) = xml.split_once("<player ")?.1.split_once("</player>")?.0.split_once('>')?;
    let says = |what: &str| Some(player.split_once(&format!("{what}=\""))?.1.split_once('"')?.0);
    if says("error").is_some_and(|e| e != "false") {
        return None;
    }
    let state = says("state")?.to_string();
    Some(Report { state, position: tag(inside, "position").trim_end_matches("ms").trim().parse().ok() })
}

pub fn report(ip: &str) -> Option<Report> {
    parse(&ecp_get(ip, "media-player")?)
}

/// Asks for `wait` whether the TV plays. Some(what it says) only when it surely does not: for at least the last half of
/// that time each answer came within `quick` and said "buffer" or a position that stood still. None when it plays, and
/// whenever it is not clear: no answer, a late one, no player, no position, another state. Stops asking once it is not
/// `needed` any more.
pub fn stands_still(
    mut ask: impl FnMut() -> Option<Report>,
    needed: impl Fn() -> bool,
    wait: Duration,
    every: Duration,
    quick: Duration,
) -> Option<String> {
    let start = Instant::now();
    let (mut since, mut lowest) = (None, u64::MAX);
    loop {
        std::thread::sleep(every);
        if !needed() {
            return None;
        }
        let asked = Instant::now();
        let report = ask().filter(|_| asked.elapsed() <= quick);
        let position = report.as_ref().and_then(|r| r.position);
        let state = report.as_ref().map(|r| r.state.as_str());
        // while it says "buffer" it is at the start: a position after that has moved
        if let Some(ms) = position.or((state == Some("buffer")).then_some(0)) {
            lowest = lowest.min(ms);
            if ms >= MOVED_MS || ms > lowest {
                return None; // it plays
            }
        }
        let said = match state {
            Some("buffer") => Some("buffer".to_string()),
            Some("play") => position.map(|ms| format!("play, position {ms} ms")),
            _ => None,
        };
        match &said {
            Some(_) => _ = since.get_or_insert(asked),
            None => since = None,
        }
        if start.elapsed() >= wait {
            return said.filter(|_| since.is_some_and(|t| t.elapsed() >= wait / 2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_millis(20);

    /// The TV gives these answers in turn, the last one for good; asked for 600 ms. "play 271": state and position,
    /// "": no answer, "late ...": it comes after 200 ms.
    fn says(answers: &[&str]) -> Option<String> {
        let mut n = 0;
        let ask = || {
            let mut a = answers[n.min(answers.len() - 1)];
            n += 1;
            if let Some(rest) = a.strip_prefix("late ") {
                std::thread::sleep(Duration::from_millis(200));
                a = rest;
            }
            let (state, at) = a.split_once(' ').unwrap_or((a, ""));
            let at = if at.is_empty() { String::new() } else { format!("<position>{at} ms</position>") };
            parse(&format!("<player error=\"false\" state=\"{state}\"><format/>{at}</player>"))
                .filter(|_| !a.is_empty())
        };
        stands_still(ask, || true, Duration::from_millis(600), EVERY, Duration::from_millis(80))
    }

    #[test]
    fn nobody_asks_once_it_is_not_needed() {
        let asked = std::cell::Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            parse("<player error=\"false\" state=\"buffer\"></player>")
        };
        assert!(stands_still(ask, || asked.get() < 3, EVERY * 10, EVERY, WAIT).is_none());
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn a_player_that_never_moves_is_noticed() {
        assert_eq!(says(&["close", "buffer"]).as_deref(), Some("buffer"));
        assert_eq!(says(&["buffer", "play 0"]).as_deref(), Some("play, position 0 ms"));
        assert_eq!(says(&["play 271"]).as_deref(), Some("play, position 271 ms"));
        assert_eq!(says(&["", "play 0"]).as_deref(), Some("play, position 0 ms")); // one lost answer at the beginning
        assert!(says(&["buffer", "play 0"].repeat(100)).is_some());
    }

    #[test]
    fn a_player_that_moves_is_left_alone() {
        assert_eq!(says(&["play 12000"]), None);
        assert_eq!(says(&["buffer", "play 0", "play 271"]), None);
        assert_eq!(says(&["play 0", "play 600", "buffer"]), None); // it played once, whatever comes later
        let late = [vec!["buffer"; 12], vec!["play 0"; 8], vec!["play 510"]].concat(); // after about 420 of 600 ms
        assert_eq!(says(&late), None);
        let last = [vec!["buffer"; 26], vec!["play 271"]].concat(); // it begins just before the time is up
        assert_eq!(says(&last), None);
        assert_eq!(says(&["play 271", "play 0", "play 0", "play 200"]), None); // from the start once more
    }

    #[test]
    fn when_it_is_not_clear_nothing_is_said() {
        for unclear in ["", "close", "pause 0", "play", "play n/a", "late play 0", "late buffer"] {
            assert_eq!(says(&[unclear]), None, "{unclear:?}");
            assert_eq!(says(&["play 0", "play 0", unclear]), None, "{unclear:?}");
            assert_eq!(says(&["play 0", "play 0", "play 0", unclear].repeat(50)), None, "{unclear:?}");
        }
        // an error, half an answer, and what is no player report at all
        let whole = "<player error=\"false\" state=\"buffer\"><format/></player>";
        assert!(parse(whole).is_some());
        for bad in ["", "<html>", "<player>", "<player></player>", "<players state=\"buffer\"></players>"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        assert!(parse(&whole.replace("false", "true")).is_none());
        assert!((0..whole.len()).all(|n| parse(&whole[..n]).is_none()));
    }
}
