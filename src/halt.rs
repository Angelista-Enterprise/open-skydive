//! The hard stop. After it nothing is pressed, typed or opened until the owner allows it again with their finger, also after a
//! new start of this app. Any program may stop. Only Gnomon's own app may free, after the finger on its card, and it says so on
//! the signed connection of the bridge: no file is asked, for any program of this user can write or put back a file.
//!
//! Gnomon and this app remember for each other. `n` goes up at each stop and each free, so an old “free” is worth nothing after
//! a newer stop. When both are gone at the same time nobody knows it, and both begin as stopped. On a Mac with no Gnomon the
//! stop lives here alone, and the owner's finger in this app ends it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Off in the owner's app until Gnomon's side of it is installed: an older Gnomon says nothing of this, and then this app would
/// be stopped for ever.
pub const ON: bool = cfg!(feature = "bench");
/// Gnomon repeats its state each 2 seconds. After so long a silence a “free” counts no more.
const FRESH: Duration = Duration::from_secs(6);
/// So much longer than this app the other one must have run, to know the state from before: at a start of the Mac it can be some
/// seconds older, and knows nothing either.
const OLDER: Duration = Duration::from_secs(60);
/// What a task and the hands are told.
pub const STOPPED: &str = "stopped by the owner: nothing runs until they allow it again";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Free {
    /// Gnomon said so, last at that moment.
    Gnomon(Instant),
    /// The owner's finger in this app.
    Own,
}

/// One line of Gnomon about the stop.
#[derive(Debug, Clone, Copy)]
pub struct Said {
    pub n: u64,
    pub free: bool,
    /// The owner's finger on its card, just now.
    pub finger: bool,
    /// It came from its own app, and not from its service.
    pub app: bool,
    /// How long that program runs.
    pub runs: Duration,
}

#[derive(Debug)]
pub struct Halt {
    /// The highest number that was seen.
    n: u64,
    free: Option<Free>,
    /// Somebody stopped it: only a finger ends that. Else it only does not know yet.
    hard: bool,
    began: Instant,
    /// The last line of Gnomon's own app, whatever it said: while it is there the owner is asked on its card.
    heard: Option<Instant>,
    /// Who stopped it in the last minute.
    by: VecDeque<(Instant, String)>,
}

impl Halt {
    /// `stopped`: a stop from before the last start of this app, which Gnomon may not have heard of.
    /// `gnomon`: there is one on this Mac, or was once. Without its word nothing is free then.
    pub fn new(gnomon: bool, stopped: bool) -> Self {
        Halt { n: 0, free: (!gnomon && !stopped).then_some(Free::Own), hard: stopped, began: Instant::now(), heard: None, by: VecDeque::new() }
    }

    pub fn stopped(&self) -> bool {
        self.stopped_at(Instant::now())
    }

    fn stopped_at(&self, now: Instant) -> bool {
        match self.free {
            Some(Free::Own) => false,
            Some(Free::Gnomon(said)) => now.saturating_duration_since(said) > FRESH,
            None => true,
        }
    }

    pub fn n(&self) -> u64 {
        self.n
    }

    /// How long this app runs.
    pub fn runs(&self) -> Duration {
        self.began.elapsed()
    }

    /// Whether the owner's finger in this app may free it: Gnomon is not there to ask it.
    pub fn is_ours(&self) -> bool {
        self.heard.is_none_or(|t| t.elapsed() > FRESH)
    }

    /// Anybody may do this, and it always counts. The new number.
    pub fn stop(&mut self, by: &str) -> u64 {
        (self.n, self.free, self.hard) = (self.n + 1, None, true);
        self.by.push_back((Instant::now(), by.into()));
        self.by.retain(|(at, _)| at.elapsed() < Duration::from_secs(60));
        self.n
    }

    /// Who stopped it last, and how often that was done in the last minute.
    pub fn by(&self) -> Option<(&str, usize)> {
        let last = &self.by.back()?.1;
        Some((last, self.by.iter().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)).count()))
    }

    /// The owner's finger in this app, asked when the number was `n`. False: somebody stopped it again since then.
    pub fn own_finger(&mut self, n: u64) -> bool {
        if self.n != n {
            return false;
        }
        (self.n, self.free, self.hard) = (self.n + 1, Some(Free::Own), false);
        true
    }

    /// Gnomon's word. Err: it does not count, and why. A stop always counts.
    pub fn said(&mut self, s: Said) -> Result<(), &'static str> {
        if s.app {
            self.heard = Some(Instant::now());
        }
        if !s.free {
            // Its app is closed, the owner allowed it here, and its service says again what was before that. The app itself can
            // have begun to count again: its stop counts.
            if !s.app && self.free == Some(Free::Own) && s.n < self.n {
                return Err("old");
            }
            // The same number with another state: the safe one.
            self.hard |= s.n > self.n || self.free.is_some();
            (self.n, self.free) = (self.n.max(s.n), None);
            return Ok(());
        }
        if s.n < self.n {
            return Err("old");
        }
        let now = Instant::now();
        let same = s.n == self.n && matches!(self.free, Some(Free::Gnomon(_)));
        let fingered = s.finger && s.app && s.n > self.n;
        let knows = !self.hard && self.free.is_none() && s.runs >= self.began.elapsed() + OLDER;
        // It is back: what the owner allowed here while it was away ends, and it takes this number for its own.
        if self.free == Some(Free::Own) && !fingered {
            (self.free, self.hard) = (None, false);
            return Err("finger");
        }
        if !same && !fingered && !knows {
            return Err("finger");
        }
        (self.n, self.free, self.hard) = (s.n, Some(Free::Gnomon(now)), false);
        Ok(())
    }
}

/// A stop is kept for the next start too: Gnomon hears of it 2 seconds later, and this app can end before that. The file only
/// stops: with a Gnomon nothing is free because it is not there.
fn kept() -> std::path::PathBuf {
    crate::config::Config::data_dir().join("stopped")
}

/// There was a Gnomon here once.
fn met() -> std::path::PathBuf {
    crate::config::Config::data_dir().join("gnomon")
}

pub fn meets() {
    if !cfg!(test) && !met().exists() {
        let _ = std::fs::write(met(), "");
    }
}

/// Call it with the lock on the [`Halt`] held: of two at once the last one is in the file.
pub fn keep(stopped: bool) {
    if cfg!(test) || !stopped && !kept().exists() {
        return;
    }
    let done = if stopped { std::fs::write(kept(), "") } else { std::fs::remove_file(kept()) };
    if let Err(e) = done.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
        log::warn!("hard stop: {e}");
    }
}

/// How this app starts.
pub fn at_start() -> Option<Halt> {
    if !ON {
        return None;
    }
    // Any sign of one: at worst the owner gives one finger too many.
    let folder = dirs::data_dir().is_some_and(|d| d.join("sundial-rust").exists());
    let gnomon = folder || met().exists() || crate::apps::installed().iter().any(|a| a.eq_ignore_ascii_case("Gnomon"));
    Some(Halt::new(gnomon, kept().exists()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(3600);

    fn free(n: u64) -> Said {
        Said { n, free: true, finger: false, app: true, runs: LONG }
    }
    fn finger(n: u64) -> Said {
        Said { finger: true, runs: Duration::ZERO, ..free(n) }
    }
    /// Freed by the finger as number 12.
    fn freed() -> Halt {
        let mut h = Halt::new(true, false);
        h.said(finger(12)).unwrap();
        h
    }

    #[test]
    fn with_a_gnomon_nothing_runs_before_its_word() {
        let mut h = Halt::new(true, false);
        assert!(h.stopped());
        // It ran on while this app started again: it knows.
        assert!(h.said(free(12)).is_ok() && !h.stopped() && h.n() == 12);
        // Both started a moment ago, at a start of the Mac.
        let mut h = Halt::new(true, false);
        assert_eq!(h.said(Said { runs: Duration::from_secs(3), ..free(12) }), Err("finger"));
        assert!(h.stopped() && h.said(finger(13)).is_ok() && !h.stopped());
    }

    #[test]
    fn a_stop_counts_from_anybody_and_only_a_new_finger_ends_it() {
        let mut h = freed();
        assert_eq!(h.stop("another program"), 13);
        for old in [free(12), free(13), free(14), finger(12), finger(13), Said { app: false, ..finger(14) }] {
            assert!(h.said(old).is_err() && h.stopped(), "{old:?}");
        }
        assert!(h.said(finger(14)).is_ok() && !h.stopped());
        // An old “free” that is said again.
        h.stop("x");
        assert!(h.said(finger(14)).is_err() && h.said(free(14)).is_err() && h.stopped());
        assert_eq!(h.by(), Some(("x", 2)));
        // Gnomon's own stop, also with the number that is free here.
        for n in [15, 14, 3] {
            let mut h = freed();
            h.said(finger(14)).unwrap();
            assert!(h.said(Said { free: false, ..free(n) }).is_ok() && h.stopped() && h.said(free(20)).is_err(), "{n}");
        }
    }

    #[test]
    fn a_free_lasts_as_long_as_it_is_said() {
        let mut h = freed();
        let later = |s: u64| Instant::now() + Duration::from_secs(s);
        assert!(!h.stopped_at(later(5)) && h.stopped_at(later(7)));
        // The service repeats it, and can not raise it.
        let service = |n: u64| Said { app: false, ..free(n) };
        assert!(h.said(service(12)).is_ok() && h.said(service(13)).is_err());
    }

    #[test]
    fn without_a_gnomon_the_stop_is_this_app_s_own() {
        let mut h = Halt::new(false, false);
        assert!(!h.stopped() && h.is_ours());
        h.stop("the owner");
        assert!(h.stopped());
        // After a new start too, and then an old “free” of Gnomon is not enough: it may not have heard of the stop.
        for gnomon in [false, true] {
            let mut h = Halt::new(gnomon, true);
            assert!(h.stopped() && h.said(free(12)).is_err() && h.stopped() && h.said(finger(13)).is_ok());
        }
        // Stopped again while the window for the finger was open.
        let n = h.n();
        h.stop("x");
        assert!(!h.own_finger(n) && h.stopped());
        assert!(h.own_finger(h.n()) && !h.stopped());
        // Gnomon's app is closed: its service says again what was before, and takes nothing back.
        let service = |n: u64, free: bool| Said { n, free, finger: false, app: false, runs: LONG };
        assert!(h.said(service(1, false)).is_err() && !h.stopped() && h.is_ours());
        assert!(h.said(service(h.n() + 1, false)).is_ok() && h.stopped() && h.is_ours(), "a newer stop counts, and the finger here ends it");
        assert!(h.own_finger(h.n()));
        // Its app counts from 1 again, and the owner stops there.
        assert!(h.said(Said { app: true, ..service(1, false) }).is_ok() && h.stopped() && h.own_finger(h.n()));
        // Gnomon comes back: what was allowed here ends, and its finger is asked.
        let n = h.n();
        assert!(h.said(free(40)).is_err() && h.stopped() && h.n() == n);
        assert!(h.said(finger(41)).is_ok() && !h.stopped());
    }
}
