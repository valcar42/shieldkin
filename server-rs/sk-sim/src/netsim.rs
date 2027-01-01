//! A deterministic network simulation of the prediction protocol (replication.md §1e, "Netsim (headless)"): one server
//! sim and N client predictors connected by links with latency, jitter and loss, all in virtual time. It measures what
//! the plugin will feel: input-to-local-effect time (`feel`), corrections, the rollback time of a lost race, and
//! whether every client's sim converges on the server's, tick for tick.
//!
//! The protocol it exercises:
//! - A client runs ahead of the server by RTT/2 plus a jitter buffer. It stamps each own input with the tick it was
//!   sampled for and applies it to its predictor at once (the effect shows in the same frame).
//! - The server stamps each arriving input (Sequencer: the client's tick if still ahead, else now; a global seq) and
//!   relays the stamped input to every client. Inputs are tiny, so every client gets all of them, and since the sim
//!   is deterministic, each client's sim converges on the server's exactly (late inputs are placed in the past and
//!   re-simulated from the 2 s history).
//! - A client replaces its predicted copy of an own input with the server's stamped copy; when that changes the
//!   outcome (another input won a race, or the input landed on a later tick), that's a correction.
//! - The server also sends its state hash for each tick; a client compares it with its own state at that tick (the
//!   desync detector). A mismatch would be answered with a snapshot; with a deterministic sim it doesn't happen.

use crate::input::{EventKind, Input, InputKind};
use crate::predict::Predictor;
use crate::replay::Sequencer;
use crate::rng::{roll, stream};
use crate::sim::{step, Brain, TICK_HZ};
use crate::state::{State, Tick};
use crate::world::World;
use std::collections::BTreeMap;

pub const NETSIM_STREAM: u32 = stream::SCENARIO + 7;

#[derive(Clone, Copy, Debug)]
pub struct Link {
    /// round trip in ms (each direction half of it)
    pub rtt_ms: f64,
    /// uniform jitter added to each one-way delivery, in ms (0..jitter)
    pub jitter_ms: f64,
    /// chance a message is lost; a lost reliable message is resent after one RTT
    pub loss: f64,
}

impl Link {
    pub const LAN: Link = Link { rtt_ms: 2.0, jitter_ms: 0.5, loss: 0.0 };
    /// the slice's pass condition: 150 ms with jitter and loss
    pub const SLOW: Link = Link { rtt_ms: 150.0, jitter_ms: 20.0, loss: 0.02 };
}

/// A scripted player action at a time (virtual ms since start).
#[derive(Clone, Debug)]
pub struct Action {
    pub at_ms: f64,
    pub client: u32,
    pub kind: InputKind,
}

#[derive(Clone, Debug)]
enum Msg {
    /// client -> server: an input stamped with the client's sampled tick and its own local id
    Up { client: u32, local: u64, input: Input },
    /// server -> client: a stamped input (any client's), with the sender's local id
    Relay { input: Input, from: u32, local: u64 },
    /// server -> client: the server's state hash after simulating `tick`
    Hash { tick: Tick, hash: u64 },
}

/// What happened to one predicted action.
#[derive(Clone, Debug, Default)]
pub struct Predicted {
    pub client: u32,
    pub entity: u32,
    pub sampled_ms: f64,
    pub predicted_tick: Tick,
    /// ms from the input to its first local effect (an event of this action in the predictor)
    pub feel_ms: Option<f64>,
    /// the server's tick for it, and when the client learned it
    pub confirmed_tick: Option<Tick>,
    pub confirmed_ms: Option<f64>,
    /// the local outcome changed when the server's copy replaced the prediction
    pub corrected: bool,
    /// the predicted outcome and the final one (a short label: "door open by 1001", "refused busy", "hit", "miss")
    pub predicted: String,
    pub outcome: String,
}

pub struct Report {
    pub actions: Vec<Predicted>,
    /// per client: ticks compared against the server's hash, and mismatches
    pub hash_checks: Vec<(u64, u64)>,
    /// the server's trail (hash after each tick)
    pub server_trail: Vec<u64>,
    pub final_agree: bool,
}

struct Client {
    id: u32,
    p: Predictor,
    /// own predicted inputs not yet confirmed: local id -> (predicted tick, local seq)
    pending: BTreeMap<u64, (Tick, u64)>,
    next_local: u64,
    hashes: BTreeMap<Tick, u64>,
    checks: u64,
    mismatches: u64,
}

const LOCAL_SEQ_BASE: u64 = 1 << 62;

fn entity_of(k: &InputKind) -> u32 {
    k.entity()
}

/// The visible outcome of one input at one tick: a door opening or closing by this entity, a swing starting, or a
/// refusal of this exact input.
fn outcome(events: &[crate::input::Event], tick: Tick, client: u32, entity: u32, seq: u64) -> Option<String> {
    for e in events.iter().filter(|e| e.tick == tick) {
        match &e.kind {
            EventKind::Door { open, by, .. } if *by == entity => return Some(format!("door {}", if *open { "open" } else { "closed" })),
            k if k.get::<crate::features::combat::ev::Swing>().is_some_and(|s| s.by == entity) => return Some("swing".into()),
            EventKind::Refused { client: c, input_seq, why } if *c == client && *input_seq == seq => return Some(format!("refused {why:?}")),
            _ => {}
        }
    }
    None
}

/// Run `script` for `secs` of virtual time. `make_world` builds an identical world for the server and each client;
/// `brain` likewise. Every random choice (jitter, loss) is from the counter generator, so a run is reproducible.
pub fn run(initial: &State, script: &[Action], secs: f64, link: Link, seed: u64, mut make_world: impl FnMut() -> Box<dyn World>, mut make_brain: impl FnMut() -> Box<dyn Brain>) -> Report {
    let tick_ms = 1000.0 / TICK_HZ as f64;
    let frame_ms = 1000.0 / 90.0; // the headset's frame
    let clients_n = script.iter().map(|a| a.client).max().unwrap_or(0);
    // the server
    let mut server = initial.clone();
    let mut sworld = make_world();
    let mut sbrain = make_brain();
    let mut seq = Sequencer { next_seq: 1 };
    let mut sinputs: BTreeMap<(Tick, u64), Input> = BTreeMap::new();
    let mut trail = Vec::new();
    let mut sevents: Vec<crate::input::Event> = Vec::new();
    // per action: the server's stamped (tick, seq)
    let mut stamped_of: BTreeMap<(u32, u64), (Tick, u64)> = BTreeMap::new();
    // clients
    let mut clients: Vec<Client> = (1..=clients_n)
        .map(|id| {
            let mut p = Predictor::with_world(initial.clone(), make_world());
            p.brain = make_brain();
            Client { id, p, pending: BTreeMap::new(), next_local: 0, hashes: BTreeMap::new(), checks: 0, mismatches: 0 }
        })
        .collect();
    // the wire: (deliver at, order) -> (to client or 0 = server, msg)
    let mut wire: BTreeMap<(u64, u64), (u32, Msg)> = BTreeMap::new();
    let mut order = 0u64;
    let mut nrand = 0u32;
    let rand = |nrand: &mut u32| -> f64 {
        *nrand += 1;
        (roll(seed, 0, NETSIM_STREAM, 0, *nrand) >> 11) as f64 / (1u64 << 53) as f64
    };
    let lead_ticks = ((link.rtt_ms * 0.5 + link.jitter_ms) / tick_ms).ceil() as Tick + 1;
    let mut actions: Vec<Predicted> = Vec::new();
    let mut by_local: BTreeMap<(u32, u64), usize> = BTreeMap::new();
    let mut script: Vec<&Action> = script.iter().collect();
    script.sort_by(|a, b| a.at_ms.partial_cmp(&b.at_ms).unwrap().then(a.client.cmp(&b.client)));
    let mut si = 0;
    let end_ms = secs * 1000.0;
    let us = |ms: f64| (ms * 1000.0) as u64;
    let send = |wire: &mut BTreeMap<(u64, u64), (u32, Msg)>, order: &mut u64, nrand: &mut u32, now: f64, to: u32, m: Msg| {
        let mut t = now + link.rtt_ms * 0.5 + link.jitter_ms * rand(nrand);
        while rand(nrand) < link.loss {
            t += link.rtt_ms; // lost: resent after the retransmit timeout
        }
        *order += 1;
        wire.insert((us(t), *order), (to, m));
    };
    let mut next_server_ms = 0.0;
    let mut next_frame_ms = 0.0;
    loop {
        // the next thing to happen: a delivery, a server tick, or a client frame
        let wire_ms = wire.keys().next().map(|k| k.0 as f64 / 1000.0).unwrap_or(f64::INFINITY);
        let now = wire_ms.min(next_server_ms).min(next_frame_ms);
        if now > end_ms {
            break;
        }
        if wire_ms <= now {
            let (k, (to, m)) = wire.pop_first().unwrap();
            let _ = k;
            match m {
                Msg::Up { client, local, input } => {
                    // the server stamps it: the client's tick if still ahead, else the next tick to simulate
                    let stamped = seq.stamp(server.tick, Some(input.tick), client, input.kind.clone());
                    stamped_of.insert((client, local), (stamped.tick, stamped.seq));
                    sinputs.insert((stamped.tick, stamped.seq), stamped.clone());
                    for c in 1..=clients_n {
                        send(&mut wire, &mut order, &mut nrand, now, c, Msg::Relay { input: stamped.clone(), from: client, local });
                    }
                }
                Msg::Relay { input, from, local } => {
                    let c = &mut clients[(to - 1) as usize];
                    if from == c.id {
                        if let Some((pt, ps)) = c.pending.remove(&local) {
                            let ai = by_local[&(c.id, local)];
                            // learn the outcome: swap the predicted copy for the server's and look at the events again
                            c.p.retract(pt, ps);
                            let tick = input.tick;
                            c.p.apply(input);
                            let a = &mut actions[ai];
                            a.confirmed_tick = Some(tick);
                            a.confirmed_ms = Some(now);
                        }
                    } else {
                        c.p.apply(input);
                    }
                }
                Msg::Hash { tick, hash } => {
                    let c = &mut clients[(to - 1) as usize];
                    c.hashes.insert(tick, hash);
                }
            }
            continue;
        }
        if next_server_ms <= now {
            let t = server.tick;
            let these: Vec<Input> = sinputs.range((t, 0)..(t + 1, 0)).map(|(_, i)| i.clone()).collect();
            step(&mut server, sworld.as_mut(), sbrain.as_mut(), &these, &mut sevents);
            let h = server.hash();
            trail.push(h);
            for c in 1..=clients_n {
                send(&mut wire, &mut order, &mut nrand, now, c, Msg::Hash { tick: server.tick, hash: h });
            }
            next_server_ms += tick_ms;
            continue;
        }
        // a client frame: sample scripted inputs, predict, render (look at the local events)
        let server_tick_now = (now / tick_ms) as Tick;
        let target = server_tick_now + lead_ticks;
        while si < script.len() && script[si].at_ms <= now {
            let a = script[si];
            si += 1;
            let c = &mut clients[(a.client - 1) as usize];
            // the input is sampled for the next tick the client simulates
            let ptick = c.p.state.tick.max(target);
            let local = c.next_local;
            c.next_local += 1;
            let lseq = LOCAL_SEQ_BASE + ((c.id as u64) << 32) + local;
            let input = Input { tick: ptick, seq: lseq, client: c.id, kind: a.kind.clone() };
            c.p.apply(input.clone());
            c.pending.insert(local, (ptick, lseq));
            by_local.insert((c.id, local), actions.len());
            actions.push(Predicted { client: c.id, entity: entity_of(&a.kind), sampled_ms: now, predicted_tick: ptick, ..Default::default() });
            send(&mut wire, &mut order, &mut nrand, now, 0, Msg::Up { client: c.id, local, input });
        }
        for c in clients.iter_mut() {
            while c.p.state.tick <= target {
                c.p.step(1);
            }
            let events = c.p.drain_events();
            // the first local effect of each just-sampled action: same frame = feel 0
            for (&(cid, local), &ai) in by_local.iter() {
                if cid != c.id || actions[ai].feel_ms.is_some() {
                    continue;
                }
                let Some(&(pt, ps)) = c.pending.get(&local) else { continue };
                if let Some(o) = outcome(&events, pt, c.id, actions[ai].entity, ps) {
                    actions[ai].feel_ms = Some(now - actions[ai].sampled_ms);
                    actions[ai].predicted = o;
                }
            }
            // the desync detector: compare every tick the server has hashed that is still in our history
            let ticks: Vec<Tick> = c.hashes.keys().copied().collect();
            for t in ticks {
                if let Some(local) = c.p.hash_at(t) {
                    // only once our copy can have every input for t (all inputs reach us within RTT + jitter)
                    if (t as f64) * tick_ms + link.rtt_ms * 2.0 + link.jitter_ms * 2.0 < now {
                        let h = c.hashes.remove(&t).unwrap();
                        c.checks += 1;
                        if local != h {
                            c.mismatches += 1;
                        }
                    }
                } else if c.p.state.tick > t + crate::predict::HISTORY_TICKS as Tick {
                    c.hashes.remove(&t);
                }
            }
        }
        next_frame_ms += frame_ms;
    }
    // the final outcome of each action is the server's; a correction is a predicted outcome the server didn't confirm
    let mut report_actions = actions;
    for (&(cid, local), &ai) in by_local.iter() {
        let a = &mut report_actions[ai];
        if let Some(&(t, sq)) = stamped_of.get(&(cid, local)) {
            a.outcome = outcome(&sevents, t, cid, a.entity, sq).unwrap_or_else(|| "nothing".into());
            if a.predicted.is_empty() {
                a.predicted = "nothing".into();
            }
            a.corrected = a.outcome != a.predicted || a.confirmed_tick.is_some_and(|ct| ct != a.predicted_tick);
        }
    }
    let hash_checks = clients.iter().map(|c| (c.checks, c.mismatches)).collect();
    let final_agree = clients.iter().all(|c| c.p.hash_at(server.tick) == Some(server.hash()));
    Report { actions: report_actions, hash_checks, server_trail: trail, final_agree }
}
