//! The bitrate, from what the TV reports and from how long sends take. It only goes below what was set (BITRATE) and
//! back up to it. Without reports, slow sends and the Wi-Fi link's speed move it.

use std::time::Duration;

/// One step, in bits per second.
pub const STEP: u64 = 1_000_000;
/// The controller does not go below this (or below BITRATE, if that is lower).
pub const FLOOR: u64 = 2_000_000;
/// A step down when this much is still on its way, or more than this many packets were newly lost.
const TRANSIT: Duration = Duration::from_millis(100);
const LOST: i32 = 5;
/// The size of a packet in the estimate of what is on its way.
const PACKET_BITS: u64 = 1450 * 8;
/// A send this slow is a step down; this many faster than `FAST` in a row, or clean reports in a row, a step up.
const SLOW: Duration = Duration::from_millis(10);
const FAST: Duration = Duration::from_millis(5);
const IN_A_ROW: u32 = 10;

/// The video bitrate Windows recommends for a link: 6/10 of what the Wi-Fi card sends at, or 6/20 when the same card is
/// also in another network on another channel.
pub fn for_link(tx: u64, shared: bool) -> u64 {
    tx.saturating_mul(6) / if shared { 20 } else { 10 }
}

/// The speed the card sends to the TV at, bits per second, from `iw dev <group> station dump`.
pub fn tx_bitrate(dump: &str) -> Option<u64> {
    let line = dump.lines().find_map(|l| l.trim().strip_prefix("tx bitrate:"))?;
    let (mbit, unit) = line.trim().split_once(' ')?;
    let mbit: f64 = mbit.parse().ok()?;
    (unit.starts_with("MBit/s") && mbit > 0.0).then_some((mbit * 1e6) as u64)
}

pub struct Controller {
    set: u64,
    max: u64,
    now: u64,
    lost: i32,
    clean: u32,
    quick: u32,
}

impl Controller {
    pub fn new(set: u64) -> Self {
        Controller { set, max: set, now: set, lost: 0, clean: 0, quick: 0 }
    }

    pub fn bitrate(&self) -> u64 {
        self.now
    }

    fn step(&mut self, up: bool) -> Option<u64> {
        let to =
            if up { (self.now + STEP).min(self.max) } else { self.now.saturating_sub(STEP).max(FLOOR.min(self.max)) };
        (to != self.now).then(|| {
            self.now = to;
            to
        })
    }

    /// What the link is good for now: the ceiling until it says otherwise, never above what was set. The new bitrate,
    /// if this brought it down; going up again is by the steps.
    pub fn link(&mut self, recommended: u64) -> Option<u64> {
        self.max = recommended.max(FLOOR).min(self.set);
        (self.now > self.max).then(|| {
            self.now = self.max;
            self.now
        })
    }

    /// A receiver report: `sent` and `highest` are sequence numbers, `lost` the TV's total. The new bitrate, if any.
    pub fn report(&mut self, sent: u32, highest: u32, lost: i32) -> Option<u64> {
        let newly = lost.saturating_sub(self.lost);
        self.lost = lost;
        // only the low 16 bits of the TV's count of wraps need to agree with ours
        let on_the_way = u64::from((sent as u16).wrapping_sub(highest as u16));
        let transit = Duration::from_micros(on_the_way * PACKET_BITS * 1_000_000 / self.now.max(1));
        if transit > TRANSIT || newly > LOST {
            self.clean = 0;
            return self.step(false);
        }
        self.clean = if newly <= 0 && transit < TRANSIT { self.clean + 1 } else { 0 };
        if self.clean < IN_A_ROW {
            return None;
        }
        self.clean = 0;
        self.step(true)
    }

    /// How long the slowest send of a batch took. The new bitrate, if any.
    pub fn sent(&mut self, took: Duration) -> Option<u64> {
        if took > SLOW {
            (self.clean, self.quick) = (0, 0);
            return self.step(false);
        }
        self.quick = if took < FAST { self.quick + 1 } else { 0 };
        if self.quick < IN_A_ROW {
            return None;
        }
        self.quick = 0;
        self.step(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn down_on_loss_or_a_queue_and_back_after_ten_clean_reports() {
        let mut c = Controller::new(12_000_000);
        assert_eq!(c.report(100, 100, 6), Some(11_000_000)); // lost
        assert_eq!(c.report(400, 100, 6), Some(10_000_000)); // 300 packets on the way: 348 ms
        for i in 0..9 {
            assert_eq!(c.report(500 + i, 500 + i, 6), None);
        }
        assert_eq!(c.report(600, 600, 8), None); // a little loss: no step, and the count starts again
        for i in 0..9 {
            assert_eq!(c.report(700 + i, 700 + i, 8), None);
        }
        assert_eq!(c.report(800, 800, 8), Some(11_000_000));
        assert_eq!(c.report(3, 0x0001_FFFF, 8), None); // across a wrap: 4 on the way
    }

    #[test]
    fn slow_sends_bring_it_down_to_the_floor_and_never_above_what_was_set() {
        let mut c = Controller::new(4_000_000);
        assert_eq!(c.sent(11 * MS), Some(3_000_000));
        assert_eq!(c.sent(30 * MS), Some(FLOOR));
        assert_eq!(c.sent(30 * MS), None);
        let up: Vec<u64> = (0..100).filter_map(|_| c.sent(MS)).collect();
        assert_eq!(up, [3_000_000, 4_000_000]);
        assert_eq!(Controller::new(1_000_000).sent(30 * MS), None);
    }

    #[test]
    fn a_slow_link_lowers_the_ceiling_and_a_fast_one_gives_it_back() {
        let dump =
            "Station 00:11:22:33:44:55 (on p2p-wlan0-0)\n\trx bitrate:\t6.0 MBit/s\n\ttx bitrate:\t14.4 MBit/s MCS 1\n";
        let tx = tx_bitrate(dump).unwrap();
        assert_eq!(tx, 14_400_000);
        assert_eq!(tx_bitrate("Station x\n"), None);
        let mut c = Controller::new(12_000_000);
        assert_eq!(c.link(for_link(72_000_000, false)), None);
        assert_eq!(c.link(for_link(tx, false)), Some(8_640_000));
        assert_eq!((0..50).filter_map(|_| c.sent(MS)).count(), 0);
        assert_eq!(c.link(for_link(tx, true)), Some(4_320_000));
        assert_eq!(c.link(for_link(72_000_000, false)), None);
        assert_eq!((0..10).filter_map(|_| c.sent(MS)).next(), Some(5_320_000));
        assert_eq!(c.link(1), Some(FLOOR));
    }
}
