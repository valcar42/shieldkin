//! Party votes on story choices (fix pattern P7, docs/design/single-player-set-pieces.md): every member
//! ranks the options and locks in; a short decision gets 30 s, a long one 60 s, and when time runs out
//! whatever each player has ranked is locked in for them. The count is instant runoff (ranked choice):
//! first preferences, and while nothing has a majority the last-placed option is eliminated and its
//! ballots pass to their next choice. A tie at the end opens a 30 s tie-breaker round between the tied
//! options; if that ties too, a dice roll everyone sees decides (so a vote always ends). "Roll the dice" is
//! also on every ballot as an option of its own: if it wins, the dice pick one of the real options.

use std::collections::{BTreeMap, BTreeSet};

pub const SHORT_SECONDS: f64 = 30.0;
pub const LONG_SECONDS: f64 = 60.0;
pub const TIEBREAK_SECONDS: f64 = 30.0;
pub const DICE: &str = "Roll the dice";

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Winner { option: usize, rounds: Vec<Vec<(usize, usize)>> }, // each round's (option, votes)
    Tie(Vec<usize>),                                            // the options left level at the end
}

/// Instant-runoff count over `options` candidates. A ballot is a ranking (option indices, best first);
/// options it leaves out it ranks below all the ones it names. Empty ballots don't count.
pub fn count(options: usize, ballots: &[Vec<usize>]) -> Outcome {
    let ballots: Vec<&Vec<usize>> = ballots.iter().filter(|b| !b.is_empty()).collect();
    let mut alive: BTreeSet<usize> = (0..options).collect();
    let mut rounds = Vec::new();
    if ballots.is_empty() {
        return Outcome::Tie(alive.into_iter().collect());
    }
    loop {
        let mut tally: BTreeMap<usize, usize> = alive.iter().map(|&o| (o, 0)).collect();
        let mut active = 0;
        for b in &ballots {
            if let Some(&top) = b.iter().find(|o| alive.contains(o)) {
                *tally.get_mut(&top).unwrap() += 1;
                active += 1;
            }
        }
        rounds.push(tally.iter().map(|(&o, &n)| (o, n)).collect::<Vec<_>>());
        let best = *tally.values().max().unwrap_or(&0);
        if active > 0 && best * 2 > active {
            let option = *tally.iter().find(|(_, &n)| n == best).unwrap().0;
            return Outcome::Winner { option, rounds };
        }
        let worst = *tally.values().min().unwrap_or(&0);
        if worst == best {
            return Outcome::Tie(alive.into_iter().collect()); // everyone left is level
        }
        // Eliminate the last-placed; among several, the one ranked lowest overall (Borda) goes first,
        // and if they're level on that too they all go (never everyone: `worst < best`).
        let last: Vec<usize> = tally.iter().filter(|(_, &n)| n == worst).map(|(&o, _)| o).collect();
        let left = alive.clone();
        let borda = |o: usize| -> usize {
            ballots.iter().map(|b| b.iter().filter(|x| left.contains(x)).position(|&x| x == o).map_or(0, |p| left.len() - p)).sum()
        };
        let low = last.iter().map(|&o| borda(o)).min().unwrap();
        for o in last.into_iter().filter(|&o| borda(o) == low) {
            alive.remove(&o);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Ballot {
    pub ranking: Vec<usize>,
    pub locked: bool,
}

/// One vote in progress. The server owns it; players send rankings and lock in.
#[derive(Clone, Debug)]
pub struct Vote {
    pub id: u32,
    pub question: String,
    pub options: Vec<String>,
    pub candidates: Vec<usize>, // the options in this round (a tie-breaker narrows them)
    pub voters: BTreeSet<u16>,  // player ids
    pub ballots: BTreeMap<u16, Ballot>,
    pub ends_at: f64,
    pub tiebreak: bool,
    /// the tie-breaker round's length (TIEBREAK_SECONDS; a dialogue vote's is its own short window)
    pub tiebreak_seconds: f64,
    pub seed: u32,
    pub history: Vec<String>, // the count so far, for everyone to see ("Round 1: Hadvar 1, Ralof 2")
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Open,                                       // still collecting
    Tiebreak(Vec<usize>),                       // a tie: a new round between these options
    Decided { option: usize, by_dice: bool },   // done
}

impl Vote {
    /// The options are the story's; "Roll the dice" is added as the last one.
    pub fn new(id: u32, question: &str, options: Vec<String>, voters: BTreeSet<u16>, now: f64, long: bool) -> Vote {
        Vote::with_window(id, question, options, voters, now, if long { LONG_SECONDS } else { SHORT_SECONDS }, TIEBREAK_SECONDS)
    }

    /// A vote with its own window and tie-breaker window (a party conversation's line: talk.rs VoteWindow).
    pub fn with_window(id: u32, question: &str, mut options: Vec<String>, voters: BTreeSet<u16>, now: f64, seconds: f64, tiebreak_seconds: f64) -> Vote {
        options.push(DICE.into());
        let n = options.len();
        Vote {
            id,
            question: question.into(),
            options,
            candidates: (0..n).collect(),
            voters,
            ballots: BTreeMap::new(),
            ends_at: now + seconds,
            tiebreak: false,
            tiebreak_seconds,
            seed: id.wrapping_mul(2654435761) ^ (now as u32),
            history: Vec::new(),
        }
    }

    /// A player's ranking (only this round's candidates count, each once); `lock` makes it final.
    /// Rankings from players who aren't voters, or after they locked, are ignored.
    pub fn ballot(&mut self, player: u16, ranking: &[usize], lock: bool) -> bool {
        if !self.voters.contains(&player) || self.ballots.get(&player).is_some_and(|b| b.locked) {
            return false;
        }
        let mut seen = BTreeSet::new();
        let ranking: Vec<usize> = ranking.iter().copied().filter(|o| self.candidates.contains(o) && seen.insert(*o)).collect();
        self.ballots.insert(player, Ballot { ranking, locked: lock });
        true
    }

    /// A voter left: their ballot still counts if they ranked anything; they no longer hold the vote open.
    pub fn leave(&mut self, player: u16) {
        self.voters.remove(&player);
        if let Some(b) = self.ballots.get_mut(&player) {
            b.locked = true;
        }
    }

    pub fn remaining(&self, now: f64) -> f64 {
        (self.ends_at - now).max(0.0)
    }

    fn all_locked(&self) -> bool {
        self.voters.iter().all(|v| self.ballots.get(v).is_some_and(|b| b.locked))
    }

    pub fn dice(&self) -> usize {
        self.options.len() - 1
    }

    /// The dice option decides by rolling among the story's options.
    fn decided(&self, option: usize, by_dice: bool) -> Step {
        if option == self.dice() {
            let real = self.dice();
            return Step::Decided { option: (self.seed.rotate_left(13) as usize) % real, by_dice: true };
        }
        Step::Decided { option, by_dice }
    }

    /// Advances the vote: when everyone has locked in or time is up, counts it.
    pub fn step(&mut self, now: f64) -> Step {
        if !self.all_locked() && now < self.ends_at {
            return Step::Open;
        }
        let ballots: Vec<Vec<usize>> = self.ballots.values().map(|b| b.ranking.iter().map(|&o| self.candidates.iter().position(|&c| c == o).unwrap()).collect()).collect();
        let outcome = count(self.candidates.len(), &ballots);
        let rounds = match &outcome {
            Outcome::Winner { rounds, .. } => rounds.clone(),
            Outcome::Tie(_) => Vec::new(),
        };
        for r in rounds {
            let line: Vec<String> = r.iter().map(|&(k, n)| format!("{} {n}", self.options[self.candidates[k]])).collect();
            self.history.push(format!("{}round {}: {}", if self.tiebreak { "tie-breaker " } else { "" }, self.history.len() + 1, line.join(", ")));
        }
        let tied = match outcome {
            Outcome::Winner { option, .. } => return self.decided(self.candidates[option], false),
            Outcome::Tie(t) => t.into_iter().map(|k| self.candidates[k]).collect::<Vec<_>>(),
        };
        let names: Vec<&str> = tied.iter().map(|&k| self.options[k].as_str()).collect();
        self.history.push(format!("tie: {}", names.join(", ")));
        if self.tiebreak || tied.len() < 2 {
            let k = (self.seed as usize) % tied.len();
            return self.decided(tied[k], true);
        }
        self.tiebreak = true;
        self.candidates = tied.clone();
        self.ballots.clear();
        self.ends_at = now + self.tiebreak_seconds;
        Step::Tiebreak(tied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voters(n: u16) -> BTreeSet<u16> {
        (1..=n).collect()
    }

    #[test]
    fn instant_runoff() {
        // A majority of first preferences wins at once.
        assert!(matches!(count(2, &[vec![0], vec![0], vec![1]]), Outcome::Winner { option: 0, .. }));
        // No majority: the last-placed option (2) is eliminated and its ballot passes to its second choice.
        let r = count(3, &[vec![0, 1], vec![0, 2], vec![1, 0], vec![1, 0], vec![2, 0]]);
        assert!(matches!(r, Outcome::Winner { option: 0, .. }), "{r:?}");
        // 2-2 between two options: a tie.
        assert_eq!(count(2, &[vec![0, 1], vec![0, 1], vec![1, 0], vec![1, 0]]), Outcome::Tie(vec![0, 1]));
        // Nobody voted: everything is level.
        assert_eq!(count(2, &[vec![], vec![]]), Outcome::Tie(vec![0, 1]));
    }

    #[test]
    fn locks_timer_tiebreak_and_dice() {
        let opts = || vec!["Hadvar".to_string(), "Ralof".to_string()];
        // Everyone locked in: decided before the timer.
        let mut v = Vote::new(1, "Who do you follow?", opts(), voters(3), 0.0, false);
        v.ballot(1, &[1, 0], true);
        v.ballot(2, &[1], true);
        assert_eq!(v.step(5.0), Step::Open, "player 3 hasn't locked in");
        v.ballot(3, &[0, 1], true);
        assert_eq!(v.step(6.0), Step::Decided { option: 1, by_dice: false });
        // Time up: unlocked rankings count as they stand; nobody can change a locked ballot.
        let mut v = Vote::new(2, "q", opts(), voters(3), 0.0, false);
        v.ballot(1, &[0], true);
        assert!(!v.ballot(1, &[1], true), "locked ballots are final");
        v.ballot(2, &[0], false);
        assert_eq!(v.step(29.0), Step::Open);
        assert_eq!(v.step(30.0), Step::Decided { option: 0, by_dice: false });
        // A 2-2 tie: a 30 s tie-breaker between the tied options, then the dice if it ties again.
        let mut v = Vote::new(3, "q", vec!["A".into(), "B".into(), "C".into()], voters(4), 0.0, true);
        assert_eq!(v.ends_at, LONG_SECONDS);
        for (p, r) in [(1, [0, 2]), (2, [0, 2]), (3, [1, 2]), (4, [1, 2])] {
            v.ballot(p, &r, true);
        }
        assert_eq!(v.step(1.0), Step::Tiebreak(vec![0, 1]));
        assert_eq!(v.ends_at, 1.0 + TIEBREAK_SECONDS);
        assert!(v.ballot(1, &[2, 1, 0], false) && v.ballots[&1].ranking == vec![1, 0], "only the tied options count in the tie-breaker");
        for (p, r) in [(1, [0]), (2, [0]), (3, [1]), (4, [1])] {
            v.tiebreak = true;
            v.ballots.insert(p, Ballot { ranking: r.to_vec(), locked: true });
        }
        assert!(matches!(v.step(2.0), Step::Decided { by_dice: true, .. }));
        // "Roll the dice" is on every ballot; when it wins, one of the story's options is picked.
        let mut v = Vote::new(5, "q", opts(), voters(3), 0.0, false);
        assert_eq!(v.options.last().map(String::as_str), Some(DICE));
        for p in 1..=3 {
            v.ballot(p, &[v.dice()], true);
        }
        assert!(matches!(v.step(1.0), Step::Decided { option: 0 | 1, by_dice: true }));
        // A voter who leaves doesn't hold the vote open.
        let mut v = Vote::new(4, "q", opts(), voters(2), 0.0, false);
        v.ballot(1, &[0], true);
        v.leave(2);
        assert_eq!(v.step(1.0), Step::Decided { option: 0, by_dice: false });
        // Everyone leaves before ranking anything: never cancelled; it resolves by its own rule (a tie of everything, the
        // tie-breaker with nobody to wait for, then the dice), at once.
        let mut v = Vote::new(6, "q", opts(), voters(2), 0.0, false);
        v.leave(1);
        v.leave(2);
        assert!(matches!(v.step(0.5), Step::Tiebreak(_)));
        assert!(matches!(v.step(0.5), Step::Decided { option: 0 | 1, by_dice: true }));
    }
}
