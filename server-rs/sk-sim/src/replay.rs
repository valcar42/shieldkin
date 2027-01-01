//! The sequencer, the input log and replay.
//!
//! The log (initial state + every stamped input) is the whole truth: replaying it gives the same per-tick hashes,
//! bit for bit, on any machine. A bug report or a gym scene is its log, and becomes an exact regression test.

use crate::codec::{DecodeError, R, W};
use crate::input::{Event, Input, InputKind};
use crate::sim::{step, Brain};
use crate::state::{State, Tick};
use crate::world::World;

/// Stamps arriving inputs with the tick they apply at and a global sequence number.
#[derive(Clone, Debug, Default)]
pub struct Sequencer {
    pub next_seq: u64,
}

impl Sequencer {
    /// `now` is the next tick the server will simulate. An input applies at its client's stamped tick if that is
    /// still ahead (the client runs ahead by RTT/2 for prediction), else at `now`: the client's tick is advice for
    /// prediction, never order.
    pub fn stamp(&mut self, now: Tick, client_tick: Option<Tick>, client: u32, kind: InputKind) -> Input {
        let tick = client_tick.map_or(now, |t| t.max(now));
        let seq = self.next_seq;
        self.next_seq += 1;
        Input { tick, seq, client, kind }
    }
}

const LOG_MAGIC: u32 = 0x4c53_4b53; // "SKSL"
const LOG_VERSION: u16 = 1;

#[derive(Clone, PartialEq, Debug)]
pub struct Log {
    /// the static world the log was recorded in (World::identity)
    pub world_id: u64,
    pub initial: State,
    /// sorted by (tick, seq)
    pub inputs: Vec<Input>,
    /// how many ticks to simulate from the initial state
    pub ticks: Tick,
}

impl Log {
    pub fn new(initial: State, world_id: u64) -> Self {
        Log { world_id, initial, inputs: Vec::new(), ticks: 0 }
    }

    pub fn sort(&mut self) {
        self.inputs.sort_by_key(|i| (i.tick, i.seq));
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        w.u32(LOG_MAGIC);
        w.u16(LOG_VERSION);
        w.u64(self.world_id);
        w.u64(self.ticks);
        w.bytes(&self.initial.encode());
        w.u32(self.inputs.len() as u32);
        for i in &self.inputs {
            i.encode(&mut w);
        }
        w.b
    }

    pub fn decode(b: &[u8]) -> Result<Log, DecodeError> {
        let mut r = R::new(b);
        if r.u32()? != LOG_MAGIC {
            return Err(DecodeError("not a sim log"));
        }
        if r.u16()? != LOG_VERSION {
            return Err(DecodeError("log version"));
        }
        let world_id = r.u64()?;
        let ticks = r.u64()?;
        let initial = State::decode(r.bytes()?)?;
        let n = r.u32()?;
        let mut inputs = Vec::with_capacity(n as usize);
        for _ in 0..n {
            inputs.push(Input::decode(&mut r)?);
        }
        if !r.done() {
            return Err(DecodeError("trailing bytes"));
        }
        let mut log = Log { world_id, initial, inputs, ticks };
        log.sort();
        Ok(log)
    }
}

/// Replay `log` from its initial state. Returns the per-tick hash trail: trail[k] is the state's hash after
/// simulating tick initial.tick + k. `each` sees every tick's state and events (for dumps and checks).
pub fn replay_with(log: &Log, world: &mut dyn World, brain: &mut dyn Brain, mut each: impl FnMut(&State, &[Event])) -> Vec<u64> {
    assert_eq!(world.identity(), log.world_id, "replay in a different world than the log was recorded in");
    let mut state = log.initial.clone();
    let mut trail = Vec::with_capacity(log.ticks as usize);
    let mut at = log.inputs.partition_point(|i| i.tick < state.tick);
    let mut events = Vec::new();
    for _ in 0..log.ticks {
        let start = at;
        while at < log.inputs.len() && log.inputs[at].tick == state.tick {
            at += 1;
        }
        events.clear();
        step(&mut state, world, brain, &log.inputs[start..at], &mut events);
        trail.push(state.hash());
        each(&state, &events);
    }
    trail
}

pub fn replay(log: &Log, world: &mut dyn World, brain: &mut dyn Brain) -> Vec<u64> {
    replay_with(log, world, brain, |_, _| {})
}

/// The state after simulating up to (not including) `tick`.
pub fn state_at(log: &Log, world: &mut dyn World, brain: &mut dyn Brain, tick: Tick) -> State {
    let mut short = log.clone();
    short.ticks = tick.saturating_sub(log.initial.tick).min(log.ticks);
    let mut last = log.initial.clone();
    replay_with(&short, world, brain, |s, _| last = s.clone());
    last
}

/// One digest for a whole trail (for golden files and quick cross-machine comparison).
pub fn trail_digest(trail: &[u64]) -> u64 {
    let mut b = Vec::with_capacity(trail.len() * 8);
    for h in trail {
        b.extend_from_slice(&h.to_le_bytes());
    }
    xxhash_rust::xxh3::xxh3_64(&b)
}

/// Index of the first tick where two trails differ (or where one ends early).
pub fn first_mismatch(a: &[u64], b: &[u64]) -> Option<usize> {
    let n = a.len().min(b.len());
    (0..n).find(|&i| a[i] != b[i]).or(if a.len() != b.len() { Some(n) } else { None })
}

pub fn trail_text(trail: &[u64], start_tick: Tick) -> String {
    let mut s = String::with_capacity(trail.len() * 24);
    for (i, h) in trail.iter().enumerate() {
        s.push_str(&format!("{} {:016x}\n", start_tick + 1 + i as u64, h));
    }
    s
}

pub fn parse_trail(text: &str) -> Vec<u64> {
    text.lines().filter_map(|l| l.split_whitespace().nth(1)).filter_map(|h| u64::from_str_radix(h, 16).ok()).collect()
}
