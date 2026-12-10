//! When a list that is read in the background (the App Manager's running apps) is shown,
//! refreshed, called old, and when its "Updating..." sign appears. No platform code and no
//! clock of its own: callers pass the time in milliseconds from any steady starting point.
//!
//! The rules:
//!
//! - One read at a time. A new one is refused while the last one runs (the caller skips
//!   that tick), unless it has run for [`STUCK`], when it is given up on.
//! - An answer counts if it belongs to the read that is running. It is thrown away only
//!   when that read was given up on, never because of what the
//!   panel was doing (shown, hidden, zero-sized) when it arrived.
//! - The last answer stays on screen while the next one is read.
//! - The sign shows at once when there is nothing to show yet (after a short moment, so a
//!   fast read never blinks it), and for data that is old only when the read is slow too.
//!   Once up, it stays up for a moment, so it does not flicker.
//! - "No apps" is said only after a finished read found none.

/// A read running for this long (ms) is given up on, and the next may start.
pub const STUCK: u64 = 20_000;
/// Data older than this (ms) counts as old: a slow read then shows the sign.
pub const OLD: u64 = 2_000;
/// With nothing to show yet, the sign waits this long (ms) for a read that is about to end.
pub const FIRST_DELAY: u64 = 150;
/// With old data on screen, the sign waits this long (ms) after the read started.
pub const REFRESH_DELAY: u64 = 400;
/// Once shown, the sign stays at least this long (ms).
pub const HOLD: u64 = 600;
/// What is costly to keep (icons, row views) is let go after this long (ms) out of sight.
pub const KEEP_HIDDEN: u64 = 60_000;

/// What the list is doing, for the sign and the empty message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Nothing read yet, nothing running.
    Empty,
    /// Nothing to show yet; the first read is running.
    Loading,
    /// There is an answer and no read running.
    Showing,
    /// There is an answer on screen and a read is running.
    Refreshing,
}

#[derive(Debug, Clone, Copy)]
struct Read {
    generation: u64,
    started: u64,
}

#[derive(Debug, Default)]
pub struct ListState {
    generation: u64,
    running: Option<Read>,
    /// When the answer on screen was read, and how many apps it held.
    answer: Option<(u64, usize)>,
    /// When the sign came up, while it is up.
    sign: Option<u64>,
    hidden: Option<u64>,
}

impl ListState {
    /// Tries to start a read. `Some(number)` if one may start now: pass the number back to
    /// [`finish`](Self::finish) with its answer. `None` if the last read still runs.
    pub fn begin(&mut self, now: u64) -> Option<u64> {
        if self.running.is_some_and(|r| now.saturating_sub(r.started) < STUCK) {
            return None;
        }
        self.generation += 1;
        self.running = Some(Read { generation: self.generation, started: now });
        Some(self.generation)
    }

    /// An answer with `count` apps has come in. True if it is the answer to the running
    /// read and has been taken; false if it is out of date and must be ignored.
    pub fn finish(&mut self, generation: u64, now: u64, count: usize) -> bool {
        if self.running.is_none_or(|r| r.generation != generation) {
            return false;
        }
        self.running = None;
        self.answer = Some((now, count));
        true
    }

    pub fn phase(&self) -> Phase {
        match (self.answer, self.running) {
            (None, None) => Phase::Empty,
            (None, Some(_)) => Phase::Loading,
            (Some(_), None) => Phase::Showing,
            (Some(_), Some(_)) => Phase::Refreshing,
        }
    }

    /// Whether there is anything read to show.
    pub fn has_answer(&self) -> bool {
        self.answer.is_some()
    }

    /// Whether to say that no apps are open: only after a read that finished and found none.
    pub fn says_empty(&self) -> bool {
        self.answer.is_some_and(|(_, count)| count == 0)
    }

    /// How old the answer is (ms); `None` before the first one.
    pub fn age(&self, now: u64) -> Option<u64> {
        self.answer.map(|(at, _)| now.saturating_sub(at))
    }

    /// Whether the answer is old enough that a new read should not wait for the next tick.
    pub fn is_old(&self, now: u64) -> bool {
        self.age(now).is_none_or(|age| age >= OLD)
    }

    fn wanted(&self, now: u64) -> bool {
        let Some(read) = self.running else { return false };
        let running = now.saturating_sub(read.started);
        match self.answer {
            None => running >= FIRST_DELAY,
            Some((at, _)) => now.saturating_sub(at) >= OLD && running >= REFRESH_DELAY,
        }
    }

    /// Whether the sign is up now. Call it after every change and at the time
    /// [`next_check`](Self::next_check) gave.
    pub fn sign(&mut self, now: u64) -> bool {
        if self.wanted(now) {
            self.sign.get_or_insert(now);
            return true;
        }
        match self.sign {
            Some(since) if now.saturating_sub(since) < HOLD => true,
            Some(_) => {
                self.sign = None;
                false
            }
            None => false,
        }
    }

    /// In how many ms [`sign`](Self::sign) may change its answer on its own; `None` if it
    /// cannot before something else happens.
    pub fn next_check(&self, now: u64) -> Option<u64> {
        if let Some(since) = self.sign
            && self.running.is_none()
        {
            return Some((since + HOLD).saturating_sub(now).max(1));
        }
        let read = self.running?;
        if self.sign.is_some() {
            // Up, and it stays up while the read runs.
            return None;
        }
        let due = match self.answer {
            None => read.started + FIRST_DELAY,
            Some((at, _)) => (read.started + REFRESH_DELAY).max(at + OLD),
        };
        Some(due.saturating_sub(now).max(1))
    }

    /// The page went out of sight.
    pub fn hide(&mut self, now: u64) {
        self.hidden = Some(now);
    }

    /// The page came into sight again.
    pub fn show(&mut self) {
        self.hidden = None;
    }

    /// In how many ms the costly parts should be let go; `None` if the page is in sight.
    pub fn release_in(&self, now: u64) -> Option<u64> {
        self.hidden.map(|at| (at + KEEP_HIDDEN).saturating_sub(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_read_at_a_time() {
        let mut s = ListState::default();
        assert_eq!(s.phase(), Phase::Empty);
        let first = s.begin(0).unwrap();
        assert_eq!(s.phase(), Phase::Loading);
        assert_eq!(s.begin(100), None);
        assert!(s.finish(first, 120, 3));
        assert_eq!(s.phase(), Phase::Showing);
        let second = s.begin(3_000).unwrap();
        assert_ne!(first, second);
        assert_eq!(s.phase(), Phase::Refreshing);
    }

    #[test]
    fn a_stuck_read_is_given_up_and_its_answer_ignored() {
        let mut s = ListState::default();
        let slow = s.begin(0).unwrap();
        assert_eq!(s.begin(STUCK - 1), None);
        let next = s.begin(STUCK).unwrap();
        assert!(!s.finish(slow, STUCK + 5, 9), "the old read is out of date");
        assert_eq!(s.phase(), Phase::Loading);
        assert!(s.finish(next, STUCK + 10, 2));
        assert!(!s.finish(next, STUCK + 11, 2), "an answer counts once");
    }

    #[test]
    fn an_answer_is_taken_whatever_the_page_is_doing() {
        // The state knows nothing about visibility: hiding does not make an answer stale.
        let mut s = ListState::default();
        let read = s.begin(0).unwrap();
        s.hide(10);
        assert!(s.finish(read, 50, 4));
        assert_eq!(s.age(60), Some(10));
    }

    #[test]
    fn first_read_shows_the_sign_only_if_it_is_slow() {
        let mut s = ListState::default();
        let read = s.begin(0).unwrap();
        assert!(!s.sign(FIRST_DELAY - 1));
        assert_eq!(s.next_check(0), Some(FIRST_DELAY));
        assert!(s.sign(FIRST_DELAY));
        assert!(s.finish(read, FIRST_DELAY + 10, 5));
        // Held for a moment even though the read is over.
        assert!(s.sign(FIRST_DELAY + 20));
        assert_eq!(s.next_check(FIRST_DELAY + 20), Some(HOLD - 20));
        assert!(!s.sign(FIRST_DELAY + HOLD));
        assert_eq!(s.next_check(FIRST_DELAY + HOLD), None);
    }

    #[test]
    fn a_fast_read_never_shows_the_sign() {
        let mut s = ListState::default();
        let read = s.begin(0).unwrap();
        assert!(!s.sign(5));
        assert!(s.finish(read, 8, 5));
        assert!(!s.sign(9));
        // And again with data that is a few seconds old: still quick, still no sign.
        let read = s.begin(3_000).unwrap();
        assert!(!s.sign(3_000));
        assert!(!s.sign(3_050));
        assert!(s.finish(read, 3_060, 5));
        assert!(!s.sign(3_061));
    }

    #[test]
    fn fresh_data_never_shows_the_sign_even_if_the_read_is_slow() {
        let mut s = ListState::default();
        let read = s.begin(0).unwrap();
        assert!(s.finish(read, 10, 5));
        // A read one second later that runs long: the data is only a second old.
        s.begin(1_000).unwrap();
        assert!(!s.sign(1_500));
        assert!(!s.sign(1_900));
        // At two seconds of age it counts as old.
        assert!(s.sign(2_010));
    }

    #[test]
    fn old_data_with_a_slow_read_shows_the_sign() {
        let mut s = ListState::default();
        let read = s.begin(0).unwrap();
        assert!(s.finish(read, 10, 5));
        let read = s.begin(10_000).unwrap();
        assert!(!s.sign(10_000));
        assert_eq!(s.next_check(10_000), Some(REFRESH_DELAY));
        assert!(s.sign(10_000 + REFRESH_DELAY));
        // Stays up while the read runs, however long.
        assert!(s.sign(15_000));
        assert_eq!(s.next_check(15_000), None);
        assert!(s.finish(read, 15_100, 5));
        // It has been up longer than the hold already, so it goes with the read.
        assert!(!s.sign(15_100));
    }

    #[test]
    fn the_empty_message_needs_a_finished_read() {
        let mut s = ListState::default();
        assert!(!s.says_empty());
        let read = s.begin(0).unwrap();
        assert!(!s.says_empty(), "still loading");
        assert!(s.finish(read, 5, 0));
        assert!(s.says_empty());
        // A later read that finds apps takes it away; one that is running does not.
        let read = s.begin(3_000).unwrap();
        assert!(s.says_empty());
        assert!(s.finish(read, 3_005, 2));
        assert!(!s.says_empty());
    }

    #[test]
    fn the_last_answer_stays_while_the_next_is_read() {
        let mut s = ListState::default();
        let read = s.begin(0).unwrap();
        assert!(s.finish(read, 5, 7));
        s.begin(3_000).unwrap();
        assert!(s.has_answer());
        assert_eq!(s.age(3_100), Some(3_095));
        assert!(s.is_old(3_100));
        assert!(!s.is_old(1_000));
    }

    #[test]
    fn costly_parts_are_released_after_a_minute_out_of_sight() {
        let mut s = ListState::default();
        assert_eq!(s.release_in(0), None, "in sight: nothing to release");
        s.hide(1_000);
        assert_eq!(s.release_in(1_000), Some(KEEP_HIDDEN));
        assert_eq!(s.release_in(1_000 + KEEP_HIDDEN + 5), Some(0));
        s.show();
        assert_eq!(s.release_in(1_000 + KEEP_HIDDEN), None);
    }
}
