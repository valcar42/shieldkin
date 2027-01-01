//! Local prediction (replication.md §1e): the client runs the same sim for its region from the server's last
//! confirmed state plus its own unconfirmed inputs, so its own actions show in the same frame. When the server's
//! state for tick T differs from the local run's, the predictor rewinds to the server's state at T and replays the
//! unconfirmed inputs from T to now (the same deterministic sim, so it usually converges in one pass). The view
//! blends from the old pose to the new one; that's the plugin's half.
//!
//! The server's own path uses the same `step`; the predictor only adds the input queue, a short history of its own
//! states (2 s) and the rewind.

use crate::input::{Event, Input};
use crate::sim::{step, Brain, NoBrain};
use crate::state::{State, Tick};
use crate::world::{Open, World};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Keep 2 s of local states for rewinds (risk R13: bounded).
pub const HISTORY_TICKS: usize = 108;
/// Seqs from here up are a game's own predicted copies, waiting for the server's word (its own seqs are far below).
pub const LOCAL_SEQ_BASE: u64 = 1 << 62;

/// (bosgame wallclock-tests, 12-26) `SK_LATE_WORD_RESYNC` default on; 0: a predicted copy the server judged after it had left the history
/// stays in the local run unsaid, as before, and this game's sim parts from the server's for good.
/// Ours, not the engine's (it has no server): replication.md's rule that a client which cannot place an input takes the server's state.
pub fn late_word_resync_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // (bosgame wallclock-tests, 12-26) default on; 0: the forgotten copy is not reported
    LATE_WORD.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_LATE_WORD_RESYNC").map_or(true, |v| v.trim() != "0")))
}
thread_local! {
    static LATE_WORD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
/// (bosgame wallclock-tests) Tests: `SK_LATE_WORD_RESYNC` for this thread alone (None: the environment's).
pub fn set_late_word_resync(v: Option<bool>) {
    LATE_WORD.set(v);
}

pub struct Predictor {
    pub state: State,
    pub world: Box<dyn World>,
    pub brain: Box<dyn Brain>,
    /// inputs not yet simulated plus every input still inside the history window, by (tick, seq)
    inputs: BTreeMap<(Tick, u64), Input>,
    /// own predicted copies that left the history before the server's word on them came (`retract` can't take these back)
    forgotten: BTreeSet<(Tick, u64)>,
    /// (tick the state is at, the state) for the last HISTORY_TICKS ticks, oldest first
    history: VecDeque<State>,
    /// events from the ticks simulated since the last drain
    pub events: Vec<Event>,
    /// corrections taken (rewinds that changed the state)
    pub corrections: u64,
    /// the earliest tick re-simulated since the last drain (a late input, a retraction, a correction): the drained events
    /// from it on are the re-run's, which replace whatever was shown for those ticks before
    pub resimmed_from: Option<Tick>,
}

impl Predictor {
    pub fn new(state: State) -> Self {
        Self::with_world(state, Box::new(Open))
    }

    pub fn with_world(state: State, world: Box<dyn World>) -> Self {
        Predictor { state, world, brain: Box::new(NoBrain), inputs: BTreeMap::new(), forgotten: BTreeSet::new(), history: VecDeque::new(), events: Vec::new(), corrections: 0, resimmed_from: None }
    }

    /// Queue an input (the local player's own, or a confirmed one from the server). An input for a tick already
    /// simulated is placed in the past and the sim re-runs from there (if the history still covers it).
    pub fn apply(&mut self, inp: Input) -> bool {
        let t = inp.tick;
        let key = (t, inp.seq);
        if self.inputs.get(&key) == Some(&inp) {
            return true; // idempotent: a duplicate delivery changes nothing
        }
        self.inputs.insert(key, inp);
        if t < self.state.tick {
            return self.resim_from(t);
        }
        true
    }

    /// Drop a predicted input the server didn't take (a lost race is a `refused`; the server's own state follows). False: it was
    /// simulated and is out of the history's reach, so its effect is still in the local state.
    pub fn retract(&mut self, tick: Tick, seq: u64) -> bool {
        if self.forgotten.remove(&(tick, seq)) {
            return !late_word_resync_on();
        }
        if self.inputs.remove(&(tick, seq)).is_some() && tick < self.state.tick {
            return self.resim_from(tick);
        }
        true
    }

    fn snapshot_at(&self, tick: Tick) -> Option<&State> {
        self.history.iter().find(|s| s.tick == tick)
    }

    /// Re-run from the stored state at `tick` up to the present.
    fn resim_from(&mut self, tick: Tick) -> bool {
        let now = self.state.tick;
        let Some(base) = self.snapshot_at(tick).cloned() else { return false };
        self.history.retain(|s| s.tick < tick);
        self.state = base;
        self.mark_resim(tick);
        self.run_to(now);
        true
    }

    fn run_to(&mut self, now: Tick) {
        while self.state.tick < now {
            self.step_one();
        }
    }

    fn step_one(&mut self) {
        let t = self.state.tick;
        self.history.push_back(self.state.clone());
        while self.history.len() > HISTORY_TICKS {
            self.history.pop_front();
        }
        let these: Vec<Input> = self.inputs.range((t, 0)..(t + 1, 0)).map(|(_, i)| i.clone()).collect();
        step(&mut self.state, self.world.as_mut(), self.brain.as_mut(), &these, &mut self.events);
        // forget inputs older than the history window
        let floor = self.history.front().map_or(t, |s| s.tick);
        while let Some((&(it, seq), _)) = self.inputs.first_key_value() {
            if it >= floor {
                break;
            }
            if seq >= LOCAL_SEQ_BASE {
                self.forgotten.insert((it, seq)); // (few: one per own action still unanswered; a snapshot makes a new predictor)
            }
            self.inputs.pop_first();
        }
    }

    /// Simulate n ticks ahead.
    pub fn step(&mut self, n: u32) {
        for _ in 0..n {
            self.step_one();
        }
    }

    /// The local state at the start of `tick`, if still held.
    pub fn state_at(&self, tick: Tick) -> Option<&State> {
        if tick == self.state.tick {
            return Some(&self.state);
        }
        self.snapshot_at(tick)
    }

    /// The local hash of the state at the start of `tick` (for comparing with the server's confirmed hash).
    pub fn hash_at(&self, tick: Tick) -> Option<u64> {
        if tick == self.state.tick {
            return Some(self.state.hash());
        }
        self.snapshot_at(tick).map(|s| s.hash())
    }

    /// The server's authoritative state at its tick T: if the local state at T differs, rewind to it and replay
    /// the local inputs from T to now. Returns true when a correction was taken.
    pub fn rewind(&mut self, server: State) -> bool {
        let t = server.tick;
        let now = self.state.tick.max(t);
        let local = self.hash_at(t);
        if local == Some(server.hash()) {
            return false;
        }
        self.history.retain(|s| s.tick < t);
        self.state = server;
        self.mark_resim(t);
        self.run_to(now);
        self.corrections += 1;
        true
    }

    /// Ticks from `tick` on are about to run again: their undrained events go (the re-run makes them anew).
    fn mark_resim(&mut self, tick: Tick) {
        self.events.retain(|e| e.tick < tick);
        self.resimmed_from = Some(self.resimmed_from.map_or(tick, |r| r.min(tick)));
    }

    /// The earliest tick re-simulated since the last call (see `resimmed_from`), cleared.
    pub fn take_resim(&mut self) -> Option<Tick> {
        self.resimmed_from.take()
    }

    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
}
