//! (round 500) Everything the server ADOPTS from a game, logged in one shape and counted per class, so the pass bar can count it.
//!
//! Round 496 listed every place the server defers to a game (`data/game-deference.txt`, the deference markers in the source). Runs kept
//! passing because a game quietly did the server's job: a gate unlocked because the host's engine ran a fragment, a fight "won" through
//! a death report. Today a gym leg fails only when a quest stage was first set by a game's report. This module makes every adoption
//! visible the same way, one line per adoption:
//!
//! ```text
//! adopted: <class> <what> from #<player>: <why>
//! ```
//!
//! and one counter per class, printed in the server's periodic stats line (`adopted: stage=.. world=.. ...`). The harness
//! (`tools/linux/gym/adoptions.py`) parses both; `adoption_allowed.txt` holds each leg's ceilings. Behaviour-neutral: logging only.
//!
//! The counters are thread-local: the server's loop runs on one thread, and each leg replay (one test thread) reads its own deltas
//! with [`snapshot`]. High-volume classes ([`Class::Place`]) print one line per subject per [`THROTTLE_SECS`] but count every one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

/// How many classes (`Class::ALL`).
pub const N: usize = 8;

/// What kind of the server's job a game did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    /// a quest stage (or objective, or a quest's start) taken from a game's report
    Stage,
    /// a world state (lock, open, enable, an item planted) taken from a game
    World,
    /// a death taken from a game's report
    Death,
    /// a fight started or ended from an engine's report
    Fight,
    /// an actor's place taken from its owner game
    Place,
    /// an actor's seat taken from its owner game
    Seat,
    /// a scene's or package's fragment effect done by a game's engine (or reported by it)
    Scene,
    /// (r604) a story command of the server's VM sent ONLY to its target actor's owner game (a game-run actor): once per command,
    /// whoever the world host is (story.rs `owner_adoptions`)
    Owner,
}

impl Class {
    pub const ALL: [Class; N] = [Class::Stage, Class::World, Class::Death, Class::Fight, Class::Place, Class::Seat, Class::Scene, Class::Owner];

    pub fn name(self) -> &'static str {
        match self {
            Class::Stage => "stage",
            Class::World => "world",
            Class::Death => "death",
            Class::Fight => "fight",
            Class::Place => "place",
            Class::Seat => "seat",
            Class::Scene => "scene",
            Class::Owner => "owner",
        }
    }

    pub fn parse(s: &str) -> Option<Class> {
        Class::ALL.iter().copied().find(|c| c.name() == s)
    }

    fn throttled(self) -> bool {
        matches!(self, Class::Place)
    }
}

/// A throttled class prints one line per subject (`what`) per this many seconds; every one is counted.
pub const THROTTLE_SECS: f64 = 10.0;

/// The one line: `adopted: <class> <what> from #<player>: <why>` (`what` with no spaces: the harness reads it as one token).
pub fn line(class: Class, what: &str, player: u32, why: &str) -> String {
    let what = if what.is_empty() { "-".to_string() } else { what.replace(char::is_whitespace, "_") };
    format!("adopted: {} {} from #{}: {}", class.name(), what, player, why)
}

/// The per-class counts and the throttle's memory.
#[derive(Default)]
pub struct Adoptions {
    counts: [u64; N],
    last: HashMap<(Class, String), f64>,
}

impl Adoptions {
    /// Count one adoption at `now` (seconds); the line to print, or None when a throttled class printed this subject lately.
    pub fn note_at(&mut self, now: f64, class: Class, what: &str, player: u32, why: &str) -> Option<String> {
        self.counts[class as usize] += 1;
        if class.throttled() {
            let k = (class, what.to_string());
            if let Some(&t) = self.last.get(&k) {
                if now - t < THROTTLE_SECS {
                    return None;
                }
            }
            self.last.insert(k, now);
        }
        Some(line(class, what, player, why))
    }

    pub fn count(&self, class: Class) -> u64 {
        self.counts[class as usize]
    }

    pub fn counts(&self) -> [u64; N] {
        self.counts
    }
}

/// `adopted: stage=0 world=2 death=0 fight=1 place=40 seat=0 scene=0` (the stats line; also a leg replay's summary).
pub fn summary(counts: &[u64; N]) -> String {
    let parts: Vec<String> = Class::ALL.iter().map(|c| format!("{}={}", c.name(), counts[*c as usize])).collect();
    format!("adopted: {}", parts.join(" "))
}

/// The counts since `before` (a [`snapshot`]): a replay's own.
pub fn since(before: &[u64; N], now: &[u64; N]) -> [u64; N] {
    let mut d = [0u64; N];
    for i in 0..N {
        d[i] = now[i].saturating_sub(before[i]);
    }
    d
}

thread_local! {
    static HERE: RefCell<Adoptions> = RefCell::new(Adoptions::default());
    static REFUSED: RefCell<[u64; N]> = const { RefCell::new([0; N]) };
    static T0: Instant = Instant::now();
}

/// Count one adoption on this thread and print its line (throttled for [`Class::Place`]).
pub fn note(class: Class, what: &str, player: impl Into<u32>, why: &str) {
    let player: u32 = player.into();
    let now = T0.with(|t| t.elapsed().as_secs_f64());
    if let Some(l) = HERE.with(|h| h.borrow_mut().note_at(now, class, what, player, why)) {
        println!("{}", l);
    }
}

/// (round 508) A game's report the server REFUSED instead of adopting (the rule says the change is not the game's to make): counted per
/// class and printed `refused: <class> <what> from #<player>: <why>` (the same shape as `line`).
pub fn refuse(class: Class, what: &str, player: impl Into<u32>, why: &str) {
    count_refused(class);
    let what = if what.is_empty() { "-".to_string() } else { what.replace(char::is_whitespace, "_") };
    println!("refused: {} {} from #{}: {}", class.name(), what, player.into(), why);
}

/// (round 508) Count one refusal whose line was printed elsewhere.
pub fn count_refused(class: Class) {
    REFUSED.with(|r| r.borrow_mut()[class as usize] += 1);
}

/// (round 508) This thread's refusal counts (`Class::ALL` order).
pub fn refused_snapshot() -> [u64; N] {
    REFUSED.with(|r| *r.borrow())
}

/// `refused: stage=0 world=1 ...` (the stats line, beside `summary`).
pub fn refused_summary(counts: &[u64; N]) -> String {
    let parts: Vec<String> = Class::ALL.iter().map(|c| format!("{}={}", c.name(), counts[*c as usize])).collect();
    format!("refused: {}", parts.join(" "))
}

/// This thread's counts so far.
pub fn snapshot() -> [u64; N] {
    HERE.with(|h| h.borrow().counts())
}

/// A form id as the logs write it.
pub fn form(f: u32) -> String {
    format!("{:08X}", f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_is_one_shape() {
        assert_eq!(line(Class::Stage, "MQ101 30", 2, "accepted after the grace"), "adopted: stage MQ101_30 from #2: accepted after the grace");
        assert_eq!(line(Class::Death, "", 1, "x"), "adopted: death - from #1: x");
        for c in Class::ALL {
            assert_eq!(Class::parse(c.name()), Some(c));
        }
        assert_eq!(Class::parse("legit"), None);
    }

    #[test]
    fn place_is_throttled_per_subject_but_every_one_is_counted() {
        let mut a = Adoptions::default();
        assert!(a.note_at(0.0, Class::Place, "0001A2B3", 1, "owner").is_some());
        assert!(a.note_at(1.0, Class::Place, "0001A2B3", 1, "owner").is_none());
        assert!(a.note_at(1.0, Class::Place, "0001A2B4", 1, "owner").is_some(), "another actor prints");
        assert!(a.note_at(10.5, Class::Place, "0001A2B3", 1, "owner").is_some(), "after the window it prints again");
        assert_eq!(a.count(Class::Place), 4);
        // the other classes print every one
        assert!(a.note_at(0.0, Class::Death, "X", 1, "r").is_some());
        assert!(a.note_at(0.0, Class::Death, "X", 1, "r").is_some());
        assert_eq!(a.count(Class::Death), 2);
        assert_eq!(summary(&a.counts()), "adopted: stage=0 world=0 death=2 fight=0 place=4 seat=0 scene=0 owner=0");
    }

    #[test]
    fn a_thread_reads_its_own_counts() {
        let before = snapshot();
        note(Class::Fight, "0001", 3u32, "owner's engine put it in combat");
        note(Class::Fight, "0002", 3u16, "owner's engine put it in combat");
        let d = since(&before, &snapshot());
        assert_eq!(d[Class::Fight as usize], 2);
        assert_eq!(d.iter().sum::<u64>(), 2);
    }
}
