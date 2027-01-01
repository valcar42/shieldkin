//! The game's half of the sim protocol (server-rs/src/simhost.rs has the server's). One implementation for the
//! plugin (through the C ABI in ffi.rs) and for headless bot games (shieldkin-simbot), so what the tests prove is
//! what the game runs.
//!
//! - `hello()` gives the `hello <SIM_HASH>` payload; the server answers `ok`, then `snap` (the region's state), or
//!   `refused` on a different sim.
//! - The local player's door activation and melee swing are predicted: applied to the local sim at once, at the tick
//!   the input is sampled for (the server's tick plus RTT/2 plus a jitter margin), so the effect shows this frame.
//!   The input goes to the server (`in`), which stamps it and relays it to every game (`relay`).
//! - Every relayed input is applied (others' land in the past and the 2 s history re-simulates), so the local sim
//!   converges on the server's; `hash` lines are compared with the local state at that tick (the desync detector).
//! - The view follows the local sim: `effects()` says which doors to show open or shut and which swings, hits and
//!   misses to play. A predicted door the server gave to someone else snaps back (a rollback effect).

use crate::features::combat::ev;
use crate::input::{Event, EventKind, Input, InputKind};
use crate::predict::Predictor;
use crate::state::{flag, EntityId, Kind, State, Tick};
use crate::world::{Open, World};
use std::collections::{BTreeMap, BTreeSet};

pub const NS: &str = "shieldkin.sim";
use crate::predict::LOCAL_SEQ_BASE;

/// What the game should show.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// show this door open or shut; `rollback` when it undoes this game's own prediction
    Door { form: u32, open: bool, rollback: bool },
    /// the local player's swing started (predicted)
    Swing { target: u32 },
    /// a swing landed or missed (`by` and `target` are forms; 0x14 = a player)
    Hit { by: u32, target: u32, health: f32 },
    Miss { by: u32, target: u32 },
    /// a shout fired (the server's Shout accepted): `by` the shouter's form, `shout` the SHOU, `level` the word (0..2),
    /// `recovery_s` its voice's recovery; `mine` when it is this game's player (its game sets its voice recovery)
    Shout { by: u32, shout: u32, level: u8, recovery_s: f32, mine: bool },
    /// a spell or shout struck a reference (the server ran its OnHit)
    Struck { by: u32, target: u32 },
    /// a combat outcome, shown once its tick is settled (the server's word: past the window a late input could still
    /// change, so the same on every screen); forms as above
    Combat(Combat),
    /// one of our own swing's outcomes, shown by the prediction or settled after it was (see `Own`)
    Own(Combat, Own),
}

/// How an outcome of our own swing is shown. Each blow is shown once, by its identity (who, whom, which blow): the
/// prediction plays it at once (the player's own feel), and once its tick settles every game, ours included, says the
/// server's numbers for it in the same words; ours does not play it again, it only takes the server's numbers (a
/// re-run that changed the damage, 30.8 -> 30.9, is a correction of the shown blow, not a second blow).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Own {
    /// shown ahead of the server from this game's prediction: play it
    Predicted,
    /// the server's settled outcome of a blow the prediction already played: its line and numbers, not its effect
    Settled,
}

/// In a combat effect, another player (not ours, which is 0x14): this bit with its client id.
pub const PLAYER_FORM: u32 = 0x8000_0000;

/// What every game renders of the server's combat (sim.rs / combat.rs events), forms not entities.
#[derive(Clone, Debug, PartialEq)]
pub enum Combat {
    /// a melee or spell hit landed: `health` is the target's after it; `kind` 0 light, 1 power, 2 bash, 3 power bash,
    /// 4 a spell; `stagger` the hit's stagger magnitude (0: none)
    Hit { by: u32, target: u32, damage: f32, health: f32, kind: u8, blocked: bool, stagger: f32 },
    Miss { by: u32, target: u32 },
    Stagger { entity: u32, by: u32, magnitude: f32 },
    /// its blocked swing recoils (`large`: a bash met its wind-up)
    Recoil { entity: u32, large: bool },
    Block { entity: u32, on: bool },
    Death { entity: u32, by: u32 },
    /// a predicted outcome of our own swing the server didn't confirm: show `target` as it is (`health`, the local
    /// sim's now) instead of what the prediction showed
    Undo { target: u32, health: f32 },
    /// a blow that left `entity` standing (the ragdoll feature's Rock event, impact::rock): the one source of every
    /// game's flinch and stagger. `bearing` the lurch's travel (radians, Skyrim's heading), `point_dv` the struck
    /// body's level speed change (m/s: the upper body's rock), `dv` the centre of mass's, `step` metres of recovery
    /// step over `secs` (the server moved an NPC's feet already; its stream carries them)
    Rock { entity: u32, by: u32, body: u8, dv: f32, point_dv: f32, bearing: f32, step: f32, secs: f32 },
}

#[derive(Clone, Debug, Default)]
pub struct Action {
    pub local: u64,
    /// the door it activated (its entity), for ending the door's prediction once the server has spoken
    pub door: Option<EntityId>,
    pub sampled_s: f64,
    pub predicted_tick: Tick,
    pub predicted: String,
    pub feel_s: Option<f64>,
    pub confirmed_tick: Option<Tick>,
    /// the seq the server gave it: a refusal names its input by it (round 399)
    pub confirmed_seq: Option<u64>,
    pub confirmed_s: Option<f64>,
    pub outcome: String,
    pub corrected: bool,
    /// sent without a local prediction (the game follows the server: its world isn't the server's)
    pub followed: bool,
    /// the outcome the latest re-simulation of its tick gave, final once the server is past that tick
    pub tentative: String,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub hash_checks: u64,
    pub hash_mismatches: u64,
    pub relays: u64,
    pub corrections: u64,
    pub rtt_s: f64,
    /// seconds connected while predicting / while following (the local world isn't the server's: no prediction, no
    /// hash checks), so how much play goes unpredicted shows
    pub predicting_s: f64,
    pub following_s: f64,
    /// the last tick whose hash matched the server's, and every actor's health (form -> health) there: the state this game
    /// has settled on, the server's own (what a test compares, rather than effects that may be ahead of the server)
    pub last_match: Option<(Tick, BTreeMap<u32, f32>)>,
    /// re-syncs this game asked for: a relayed input it could not place (older than its history), so its sim would part
    /// from the server's for good (mq-run round 30: the host's sim-ragdoll-knock, every hash check mismatched)
    pub resyncs: u64,
}

/// Seconds between pings (the round trip estimate the input stamping and the hash checks read).
pub const PING_EVERY_S: f64 = 2.0;

pub struct SimClient {
    world: Option<Box<dyn World>>,
    pub p: Option<Predictor>,
    pub entity: EntityId,
    pub player: u16,
    hello_sent_s: Option<f64>,
    /// the next ping: the round trip is measured all the time, not only at hello (a game that said hello while loading
    /// measured 900 ms and kept it: the 2026-11-04 UF turn)
    next_ping_s: f64,
    /// (server tick, local time) at `ok`, and the round trip measured hello -> ok
    anchor: Option<(Tick, f64)>,
    /// the server's world rate since the anchor (1; a slow vote hold's factor: `rate`, server-rs pause.rs; r645: times a FAST RUN's time
    /// scale, up to 8)
    rate: f64,
    pub stats: Stats,
    pending: BTreeMap<u64, (Tick, u64)>,
    pub actions: Vec<Action>,
    next_local: u64,
    hashes: BTreeMap<Tick, u64>,
    /// the latest tick the server's hash said it had reached: every input stamped before it has been relayed to us
    /// (the hash follows them on the reliable, ordered channel), so outcomes at earlier ticks are final
    settled: Tick,
    outgoing: Vec<(String, String)>,
    effects: Vec<Effect>,
    shown_doors: BTreeMap<EntityId, bool>,
    /// doors this game predicted, with the state it predicted (for telling a rollback from a remote change)
    predicted_doors: BTreeMap<EntityId, bool>,
    played: BTreeSet<(Tick, u8, EntityId, EntityId)>,
    /// combat outcomes by tick, held until the tick is settled (a re-simulation replaces its ticks')
    combat: BTreeMap<Tick, Vec<Combat>>,
    /// our own swings' outcomes (Hit, Miss, Stagger by us) already shown from the prediction, by tick: the settled ones
    /// that match aren't shown again, a differing one is, and a predicted one the server didn't confirm is undone
    shown_own: BTreeMap<Tick, Vec<Combat>>,
    /// the combat outcomes shown as their tick settled, by tick (a re-run of a settled tick shows none of them again)
    flushed: BTreeMap<Tick, Vec<Combat>>,
    pub refused: Option<String>,
    /// the server's world id (from `ok`) differs from this game's: no prediction (it would disagree with the server)
    pub world_mismatch: bool,
    /// the server's space and cells (`cells`): what this game would need to build to predict there
    pub server_cells: Vec<String>,
    last_update_s: Option<f64>,
    server_world: u64,
    /// the forms the server drives (`driven`): only these are predicted and shown through the sim
    pub driven: BTreeSet<u32>,
    /// relays that arrived before the snapshot (applied after it, those at or after its tick)
    early: Vec<Input>,
    /// extra lead in seconds beyond RTT/2 (jitter margin)
    pub margin_s: f64,
    /// the tick of the snapshot the local sim started from: an input stamped before it is in it already
    snap_tick: Tick,
    /// when this game asked the server for a re-sync (`resync`) and has had no snapshot since: hashes wait for it
    resync_asked_s: Option<f64>,
}

/// A game's jitter margin (`margin_s`): its inputs are sampled this far beyond RTT/2 ahead of the server.
pub const MARGIN_S: f64 = 0.03;

/// (round 451) How far after the server's tick a server decision must be stamped for a game with round trip `rtt_s` to have it
/// before its own sim reaches that tick: the game's sim runs at `sample_tick`, RTT/2 plus the margin plus a tick ahead of the
/// server, and the relay takes RTT/2 more (given the same jitter margin). The server stamps its NPCs' combat decisions this far
/// ahead for the slowest game in the region (simhost.rs `react_lead`), so no game's prediction plays a tick without them.
pub fn relay_lead_ticks(rtt_s: f64, margin_s: f64) -> Tick {
    ((rtt_s.max(0.0) + 2.0 * margin_s) * crate::sim::TICK_HZ as f64).ceil() as Tick + 1
}

/// Seconds before a re-sync asked for and not answered is asked again.
pub const RESYNC_AGAIN_S: f64 = 2.0;

fn outcome_of(events: &[Event], tick: Tick, client: u32, entity: u32, seq: u64) -> Option<String> {
    for e in events.iter().filter(|e| e.tick == tick) {
        match &e.kind {
            EventKind::Door { open, by, .. } if *by == entity => return Some(format!("door {}", if *open { "open" } else { "closed" })),
            k if k.get::<ev::Swing>().is_some_and(|s| s.by == entity) => return Some("swing".into()),
            EventKind::Refused { client: c, input_seq, why } if *c == client && *input_seq == seq => return Some(format!("refused {why:?}")),
            _ => {}
        }
    }
    None
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

impl SimClient {
    /// `world`: the region's collision (the same cell cache the server loads), or None for the Open world.
    pub fn new(world: Option<Box<dyn World>>) -> SimClient {
        SimClient {
            world,
            p: None,
            entity: 0,
            player: 0,
            hello_sent_s: None,
            next_ping_s: 0.0,
            anchor: None,
            rate: 1.0,
            stats: Stats::default(),
            pending: BTreeMap::new(),
            actions: Vec::new(),
            next_local: 1,
            hashes: BTreeMap::new(),
            settled: 0,
            outgoing: Vec::new(),
            effects: Vec::new(),
            shown_doors: BTreeMap::new(),
            predicted_doors: BTreeMap::new(),
            played: BTreeSet::new(),
            combat: BTreeMap::new(),
            shown_own: BTreeMap::new(),
            flushed: BTreeMap::new(),
            refused: None,
            early: Vec::new(),
            driven: BTreeSet::new(),
            world_mismatch: false,
            server_cells: Vec::new(),
            last_update_s: None,
            server_world: 0,
            margin_s: MARGIN_S,
            snap_tick: 0,
            resync_asked_s: None,
        }
    }

    /// The `hello` payload; call when connected (after Welcome).
    pub fn hello(&mut self, now_s: f64) -> String {
        self.hello_sent_s = Some(now_s);
        crate::sim_hash_hex()
    }

    /// Predicting: connected and the local world is the server's.
    pub fn ready(&self) -> bool {
        self.connected() && !self.world_mismatch
    }

    /// Connected to the server's sim (ok and snap received): following it, predicting or not.
    pub fn connected(&self) -> bool {
        self.p.is_some() && self.anchor.is_some()
    }

    /// The server's tick now (estimated from `ok` and the round trip).
    pub fn server_tick(&self, now_s: f64) -> Option<Tick> {
        let (t, at) = self.anchor?;
        Some(t + (((now_s - at) * self.rate + self.stats.rtt_s * 0.5) * crate::sim::TICK_HZ as f64) as Tick)
    }

    /// The tick a local input is sampled for: the server's tick plus RTT/2 plus the margin, so it arrives in time.
    pub fn sample_tick(&self, now_s: f64) -> Option<Tick> {
        let st = self.server_tick(now_s)?;
        Some(st + ((self.stats.rtt_s * 0.5 + self.margin_s) * crate::sim::TICK_HZ as f64).ceil() as Tick + 1)
    }

    /// A ModEvent from the server in `shieldkin.sim`.
    pub fn on_event(&mut self, name: &str, payload: &str, now_s: f64) {
        match name {
            "ok" => {
                let mut it = payload.split_whitespace();
                self.entity = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let tick: Tick = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                self.server_world = it.next().and_then(|v| u64::from_str_radix(v, 16).ok()).unwrap_or(0);
                self.player = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                // the server's impact gates (hex; absent from an older server: none): this game's world steps the same
                // rules, so its identity is the server's and it predicts (round 10: a --sim-combat-strikes server's games
                // followed with no world of theirs matching, made no Rock and checked no hash)
                let gates = it.next().and_then(|v| u32::from_str_radix(v, 16).ok()).unwrap_or(0);
                if let Some(p) = self.p.as_mut() {
                    p.world.set_gates(gates);
                }
                if let Some(w) = self.world.as_mut() {
                    w.set_gates(gates);
                }
                // the round trip from the first hello; a re-sync (`ok` again on entering the region) keeps it
                if self.anchor.is_none() {
                    self.stats.rtt_s = self.hello_sent_s.map_or(0.1, |t| (now_s - t).max(0.0));
                }
                self.anchor = Some((tick, now_s));
            }
            "snap" => {
                let Some(st) = unhex(payload.trim()).and_then(|b| State::decode(&b).ok()) else { return };
                // the region's world: a re-sync reuses the one the old local sim had
                let world = self.p.take().map(|p| p.world).or_else(|| self.world.take()).unwrap_or_else(|| Box::new(Open));
                self.world_mismatch = world.identity() != self.server_world;
                let mut p = Predictor::with_world(st, world);
                for (id, e) in &p.state.entities {
                    if e.kind == Kind::Door {
                        self.shown_doors.insert(*id, e.has(flag::OPEN));
                    }
                }
                // a re-sync abandons the local run: our own outcomes it showed from inputs the server never confirmed (still pending)
                // are not the server's. Undone now, and their held copies never settle as the server's (mq-run round 188: a dropped
                // swing's predicted hit was said as `combat: player#1 hit ...` in the swinger's game alone, after the snapshot)
                let hold = self.pending.values().map(|(t, _)| *t).min().unwrap_or(Tick::MAX);
                let abandoned: Vec<Tick> = self.shown_own.range(hold..).map(|(t, _)| *t).collect();
                for t in abandoned {
                    for c in self.shown_own.remove(&t).unwrap_or_default() {
                        if let Some(i) = self.combat.get(&t).and_then(|v| v.iter().position(|x| *x == c)) {
                            self.combat.get_mut(&t).unwrap().remove(i);
                        }
                        match c {
                            Combat::Hit { target, .. } => {
                                let health = p.state.entities.values().find(|e| e.form == target).map_or(0.0, |e| e.health);
                                self.effects.push(Effect::Combat(Combat::Undo { target, health }));
                            }
                            Combat::Block { entity, .. } => {
                                let on = p.state.ext.combat.fighters.get(&self.entity).is_some_and(|f| f.blocking);
                                self.effects.push(Effect::Combat(Combat::Block { entity, on }));
                            }
                            _ => {}
                        }
                    }
                }
                // a re-sync: what was pending or hashed before this snapshot is stale
                let at = p.state.tick;
                self.hashes.retain(|t, _| *t >= at);
                self.pending.clear();
                self.snap_tick = at;
                self.resync_asked_s = None;
                for i in std::mem::take(&mut self.early) {
                    if i.tick >= p.state.tick {
                        p.apply(i);
                    }
                }
                self.p = Some(p);
            }
            "refused" => self.refused = Some(payload.to_string()),
            "driven" => self.driven = payload.split_whitespace().filter_map(|f| u32::from_str_radix(f, 16).ok()).collect(),
            "relay" => self.on_relay(payload, now_s),
            "drop" => self.on_drop(payload, now_s),
            "pong" => {
                // the round trip of a ping: smoothed (a quarter of each new sample), a sample below the estimate taken at once
                if let Some(t) = payload.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                    let rtt = (now_s - t).max(0.0);
                    self.stats.rtt_s = if rtt < self.stats.rtt_s { rtt } else { self.stats.rtt_s * 0.75 + rtt * 0.25 };
                }
            }
            // the server's world for the region: its identity, the space and the cells it was built from. A game whose
            // world has that identity predicts; else it follows (the cell builder in the plugin makes the same world:
            // docs/design/world-stream.md)
            "cells" => {
                let mut it = payload.split_whitespace();
                if let Some(id) = it.next().and_then(|v| u64::from_str_radix(v, 16).ok()) {
                    self.server_world = id;
                    self.server_cells = it.map(String::from).collect();
                    let local = self.p.as_ref().map(|p| p.world.identity()).or_else(|| self.world.as_ref().map(|w| w.identity()));
                    self.world_mismatch = local != Some(id);
                }
            }
            "rate" => {
                // the server's world runs at this rate from this tick (a slow vote hold, server-rs pause.rs): stamp inputs at it, so
                // they are not stamped ever further ahead of a slowed sim (the ramp between is what the next hash re-anchors)
                let mut it = payload.split_whitespace();
                if let (Some(r), Some(t)) = (it.next().and_then(|v| v.parse::<f64>().ok()), it.next().and_then(|v| v.parse::<Tick>().ok())) {
                    self.rate = r.clamp(0.0, 8.0); // (r645: above 1 in a gym FAST RUN, server-rs tickclock.rs SCALE_MAX)
                    if self.anchor.is_some() {
                        self.anchor = Some((t, now_s)); // (only once following: `ok` anchors first)
                    }
                }
            }
            "hash" => {
                let mut it = payload.split_whitespace();
                if let (Some(t), Some(h)) = (it.next().and_then(|v| v.parse::<Tick>().ok()), it.next().and_then(|v| u64::from_str_radix(v, 16).ok())) {
                    self.hashes.insert(t, h);
                    self.settled = self.settled.max(t);
                    // the server sent this as it reached tick t: re-anchor the tick estimate when it has drifted more than
                    // two ticks (a server that fell behind the wall clock, a clock step), so inputs are stamped right
                    let est = self.server_tick(now_s).unwrap_or(t);
                    if est.abs_diff(t + (self.stats.rtt_s * 0.5 * crate::sim::TICK_HZ as f64) as Tick) > 2 {
                        self.anchor = Some((t, now_s)); // server_tick() adds the half round trip itself
                    }
                }
            }
            _ => {}
        }
    }

    fn on_relay(&mut self, payload: &str, now_s: f64) {
        let mut it = payload.split_whitespace();
        let (Some(h), Some(from), Some(local)) = (it.next(), it.next().and_then(|v| v.parse::<u16>().ok()), it.next().and_then(|v| v.parse::<u64>().ok())) else { return };
        let Some(bytes) = unhex(h) else { return };
        let mut r = crate::codec::R::new(&bytes);
        let Ok(inp) = Input::decode(&mut r) else { return };
        let Some(p) = self.p.as_mut() else {
            self.early.push(inp);
            return;
        };
        self.stats.relays += 1;
        if from != 0 && from == self.player {
            if let Some((pt, ps)) = self.pending.remove(&local) {
                // swap the predicted copy for the server's; the outcome is final (inputs before it at its tick are here)
                let (t, sq) = (inp.tick, inp.seq);
                if !(p.retract(pt, ps) && p.apply(inp)) {
                    self.ask_resync(now_s);
                }
                if let Some(a) = self.actions.iter_mut().find(|a| a.local == local) {
                    a.confirmed_tick = Some(t);
                    a.confirmed_s = Some(now_s);
                    a.confirmed_seq = Some(sq);
                }
                self.refresh(now_s);
                return;
            }
        }
        // an input stamped before the snapshot is in it already; one after it the local sim must take, at its tick. One older than
        // the local history (this game ran far ahead of the server: a round trip measured while the server was busy, 3 s at the
        // round-29 host's hello, put its sim 160 ticks ahead, and the server's Joins for the next two games fell behind its 108
        // ticks of history) can't be placed: dropping it parted this sim from the server's for good. Ask for the region again.
        if inp.tick >= self.snap_tick && !p.apply(inp) {
            self.ask_resync(now_s);
        }
        self.refresh(now_s);
    }

    /// `drop <local>`: the server dropped this game's own input and no game's sim has it (a held swing its engine never struck:
    /// server-rs simhost.rs `blow_dropped`). Its predicted copy comes out of the local sim; the re-run takes back what the
    /// prediction showed (a shown hit is undone when its tick settles without it). Only when the copy is older than the local
    /// history is the region asked for again.
    fn on_drop(&mut self, payload: &str, now_s: f64) {
        let Some(local) = payload.trim().parse::<u64>().ok() else { return };
        let Some((pt, ps)) = self.pending.remove(&local) else { return }; // (a re-sync since, or a duplicate)
        let Some(p) = self.p.as_mut() else { return };
        if !p.retract(pt, ps) {
            self.ask_resync(now_s);
        }
        if let Some(a) = self.actions.iter_mut().find(|a| a.local == local) {
            a.outcome = "dropped".into();
            a.confirmed_s = Some(now_s);
            if a.predicted.is_empty() {
                a.predicted = if a.followed { "followed".into() } else { "nothing".into() };
            }
            a.corrected = !a.followed;
            if a.corrected {
                self.stats.corrections += 1;
            }
        }
        self.refresh(now_s);
    }

    /// The local sim missed an input it can't place: ask the server for the region's state again (`resync`; server-rs main.rs
    /// answers with `ok`, `snap` and the pending inputs, as on entering the region). Until the snapshot comes, no hash is judged
    /// (the local run is known to be wrong); asked again after RESYNC_AGAIN_S if no answer came.
    fn ask_resync(&mut self, now_s: f64) {
        if self.resync_asked_s.is_some_and(|t| now_s - t < RESYNC_AGAIN_S) {
            return;
        }
        self.resync_asked_s = Some(now_s);
        self.stats.resyncs += 1;
        self.outgoing.push(("resync".into(), format!("{}", self.p.as_ref().map_or(0, |p| p.state.tick))));
    }

    /// Asked the server for a re-sync and waiting for its snapshot.
    pub fn resyncing(&self) -> bool {
        self.resync_asked_s.is_some()
    }

    /// Send an own input; predict it (apply it locally at once) when the local world is the server's. A game that can't
    /// predict still sends it and shows the server's outcome when it comes back (following).
    fn predict(&mut self, kind: InputKind, now_s: f64) -> bool {
        if !self.connected() {
            return false;
        }
        let predicting = self.ready();
        let Some(t) = self.sample_tick(now_s) else { return false };
        let Some(p) = self.p.as_mut() else { return false };
        let t = t.max(p.state.tick);
        let local = self.next_local;
        self.next_local += 1;
        let lseq = LOCAL_SEQ_BASE + local;
        let inp = Input { tick: t, seq: lseq, client: self.player as u32, kind };
        let mut w = crate::codec::W::default();
        inp.encode(&mut w);
        self.outgoing.push(("in".into(), format!("{} {local}", hex(&w.b))));
        self.pending.insert(local, (t, lseq));
        self.actions.push(Action { local, sampled_s: now_s, predicted_tick: t, followed: !predicting, ..Default::default() });
        if !predicting {
            return true; // sent; the server's word shows when it comes back
        }
        p.apply(inp);
        // show it now: simulate up to the input's tick
        while self.p.as_ref().unwrap().state.tick <= t {
            self.p.as_mut().unwrap().step(1);
        }
        self.refresh(now_s);
        true
    }

    /// The local player activated a door (by its form). False if the sim isn't ready or the door isn't in it.
    pub fn activate(&mut self, door_form: u32, now_s: f64) -> bool {
        if !self.driven.contains(&door_form) {
            return false; // a legacy door: the state pipeline has it
        }
        let Some(target) = self.p.as_ref().and_then(|p| p.state.entities.values().find(|e| e.form == door_form && e.kind == Kind::Door).map(|e| e.id)) else { return false };
        let open_now = self.p.as_ref().unwrap().state.entities[&target].has(flag::OPEN);
        if self.ready() {
            self.predicted_doors.insert(target, !open_now);
        }
        let ok = self.predict(InputKind::Activate { entity: self.entity, target }, now_s);
        if let Some(a) = self.actions.last_mut() {
            a.door = Some(target);
        }
        ok
    }

    /// The local player attacked an actor (by its form): Attack (input 16), `kind` 0 light, 1 power, 2 bash, 3 power
    /// bash, `left` the left hand. The target is the client's pick (the hand's sweep); the server decides hit or miss at
    /// the hit frame (combat.rs). Sent whether or not this game predicts.
    pub fn attack(&mut self, target_form: u32, kind: u8, left: bool, now_s: f64) -> bool {
        if kind > 3 {
            return false;
        }
        let Some(target) = self.p.as_ref().and_then(|p| p.state.entities.values().find(|e| e.form == target_form && matches!(e.kind, Kind::Npc | Kind::Player)).map(|e| e.id)) else { return false };
        self.predict(crate::features::combat::op::Attack { entity: self.entity, target, kind, left }.into(), now_s)
    }

    /// The local player raised (`on`) or lowered its block: Block (input 17), predicted.
    pub fn block(&mut self, on: bool, now_s: f64) -> bool {
        self.predict(crate::features::combat::op::Block { entity: self.entity, on }.into(), now_s)
    }

    /// The local player swung at an actor (by its form).
    pub fn swing(&mut self, target_form: u32, now_s: f64) -> bool {
        if !self.driven.contains(&target_form) {
            return false;
        }
        let Some(target) = self.p.as_ref().and_then(|p| p.state.entities.values().find(|e| e.form == target_form && e.kind != Kind::Door).map(|e| e.id)) else { return false };
        self.predict(crate::features::combat::op::Swing { entity: self.entity, target }.into(), now_s)
    }

    /// The local player's shout fired in its game (combat/shouts.rs): the SHOU form, the hold the word it fired is (0 for
    /// the first word, 200..899 ms for the second, 900 for every usable word), the aim. Sent; predicted when ready.
    pub fn shout(&mut self, shout: u32, held_ms: u32, yaw: f32, pitch: f32, now_s: f64) -> bool {
        self.predict(crate::features::combat::op::Shout { entity: self.entity, shout, held_ms, yaw, pitch }.into(), now_s)
    }

    /// The words of `shout` the server says this game's player can use (its Fighter's known words in the local sim); 0
    /// when it set none: the game then shouts as vanilla. Also 0 for a shout the sim doesn't port (combat::shout refuses it, BadValue):
    /// a game that held it back for the server would lose it (Whirlwind Sprint, MQ105's sprint trial), so the game fires its own.
    pub fn shout_words(&self, shout: u32) -> u8 {
        if crate::combat::shouts::def(shout).is_none() {
            return 0;
        }
        self.p.as_ref().and_then(|p| p.state.ext.combat.fighters.get(&self.entity)).map_or(0, |f| f.stats.shouts.words(shout))
    }

    /// Every frame: simulate up to the sampling tick, check the server's hashes, produce effects.
    pub fn update(&mut self, now_s: f64) {
        if let Some(t0) = self.last_update_s.replace(now_s) {
            let dt = (now_s - t0).clamp(0.0, 1.0);
            if self.ready() {
                self.stats.predicting_s += dt;
            } else if self.connected() {
                self.stats.following_s += dt;
            }
        }
        if self.connected() && now_s >= self.next_ping_s {
            self.next_ping_s = now_s + PING_EVERY_S;
            self.outgoing.push(("ping".into(), format!("{now_s:.4}")));
        }
        // (bosgame wallclock-tests, `SK_LATE_WORD_RESYNC`) the server answers one ask a second per game and says nothing to another: ask again
        // until the snapshot comes, or this run stays wrong with its hash checks held for good
        if self.resync_asked_s.is_some() && crate::predict::late_word_resync_on() {
            self.ask_resync(now_s);
        }
        let Some(target) = self.sample_tick(now_s) else { return };
        let settled = self.server_tick(now_s).unwrap_or(0).saturating_sub(((self.stats.rtt_s * 2.0 + 0.1) * crate::sim::TICK_HZ as f64) as Tick);
        let Some(p) = self.p.as_mut() else { return };
        let mut n = 0;
        while p.state.tick < target && n < 108 {
            p.step(1);
            n += 1;
        }
        // the desync detector: a hash once every input for that tick can have arrived (2 RTT plus margin), and not while
        // one of this game's own inputs at or before that tick is unconfirmed: the server re-stamps a late one to a later
        // tick and the relay moves the local copy there, so until it comes back the local state may differ by exactly that
        // (a misprediction it corrects, not a desync). Such a hash waits; once the tick has left the history it's dropped.
        let oldest_own = self.pending.values().map(|(t, _)| *t).min();
        let ticks: Vec<Tick> = self.hashes.range(..=settled).map(|(t, _)| *t).collect();
        for t in ticks {
            if oldest_own.is_some_and(|o| o <= t) && p.state_at(t).is_some() {
                continue;
            }
            if self.resync_asked_s.is_some() {
                break; // a re-sync is on its way: this run is known to have missed an input (its snapshot drops these hashes)
            }
            let h = self.hashes.remove(&t).unwrap();
            if self.world_mismatch {
                continue; // following on another world: its physics isn't the server's, so neither is its hash
            }
            if let Some(local) = p.hash_at(t) {
                self.stats.hash_checks += 1;
                if local != h {
                    self.stats.hash_mismatches += 1;
                } else if let Some(st) = p.state_at(t) {
                    let hp = st.entities.values().filter(|e| matches!(e.kind, Kind::Npc | Kind::Player)).map(|e| (if e.kind == Kind::Player { PLAYER_FORM | e.client as u32 } else { e.form }, e.health)).collect();
                    self.stats.last_match = Some((t, hp));
                }
            }
        }
        self.refresh(now_s);
    }

    /// Look at the local sim's new events and state: action outcomes, feel, and what to show.
    fn refresh(&mut self, now_s: f64) {
        let predicting = self.ready();
        let me_e = self.entity;
        let Some(p) = self.p.as_mut() else { return };
        // a re-simulation from r: the pending outcomes from r on are the re-run's. Ours already shown stay shown at their
        // ticks until the re-run's own outcomes claim them (the server moved our input to a later tick: the same hit, not a
        // new one) or the tick settles without them (then they are undone, below). Not undone at once when a re-run lacks
        // one: a retracted input and its re-stamped relay are two re-runs, and the outcome is missing from the first only
        // (undone then, it showed again from the second: the guard raised three or four times in every game's log).
        if let Some(r) = p.take_resim() {
            self.combat.retain(|t, _| *t < r);
        }
        let same = |a: &Combat, b: &Combat| match (a, b) {
            (Combat::Hit { by: x, target: y, kind: k, .. }, Combat::Hit { by: x2, target: y2, kind: k2, .. }) => x == x2 && y == y2 && k == k2,
            (Combat::Miss { by: x, target: y }, Combat::Miss { by: x2, target: y2 }) => x == x2 && y == y2,
            (Combat::Stagger { entity: x, by: y, .. }, Combat::Stagger { entity: x2, by: y2, .. }) => x == x2 && y == y2,
            (Combat::Block { entity: x, on: o }, Combat::Block { entity: x2, on: o2 }) => x == x2 && o == o2,
            _ => false,
        };
        // a shown outcome of ours undone: a hit's target back to its health, a block back to the fighter's own state
        let undo = |c: Combat, p: &Predictor| -> Option<Combat> {
            match c {
                Combat::Hit { target, .. } => Some(Combat::Undo { target, health: p.state.entities.values().find(|e| e.form == target).map_or(0.0, |e| e.health) }),
                Combat::Block { entity, .. } => Some(Combat::Block { entity, on: p.state.ext.combat.fighters.get(&me_e).is_some_and(|f| f.blocking) }),
                _ => None,
            }
        };
        let events = p.drain_events();
        let (me, client) = (self.entity, self.player as u32);
        for a in self.actions.iter_mut() {
            let (tick, seq) = match (self.pending.get(&a.local), a.confirmed_tick) {
                (Some(&(t, s)), _) => (t, s),
                _ => continue,
            };
            if a.feel_s.is_none() {
                if let Some(o) = outcome_of(&events, tick, client, me, seq) {
                    a.feel_s = Some(now_s - a.sampled_s);
                    a.predicted = o;
                }
            }
        }
        // confirmed actions: their outcome in the re-simulated events (by the server's seq, found by tick and entity)
        let mut settled_doors: Vec<EntityId> = Vec::new();
        // an outcome is final once the server is past its tick (an input another game stamped for an earlier tick may still
        // be on its way until then: deciding sooner read a contested door's loser as a winner, the 2026-11-04 flake)
        let settled = self.settled;
        for a in self.actions.iter_mut().filter(|a| a.confirmed_tick.is_some() && a.outcome.is_empty()) {
            let t = a.confirmed_tick.unwrap();
            // a re-simulation of its tick: what it gave now (a later one, after an earlier input came, replaces it)
            if events.iter().any(|e| e.tick == t) {
                // its own refusal first, by the server's seq (round 399: a late door use and a swing of this game stamped on one tick, the
                // use refused Busy and the swing taken: the swing read the use's refusal, "refused Busy", and counted a correction)
                let on_tick = || events.iter().filter(|e| e.tick == t);
                let refused = on_tick().find_map(|e| match &e.kind {
                    EventKind::Refused { client: c, input_seq, why } if *c == client && Some(*input_seq) == a.confirmed_seq => Some(format!("refused {why:?}")),
                    _ => None,
                });
                a.tentative = refused
                    .or_else(|| {
                        on_tick().find_map(|e| match &e.kind {
                            // by the action's kind: two of this game's inputs can land on one tick (a late door use and a swing)
                            EventKind::Door { door, open, by } if *by == me && a.door == Some(*door) => Some(format!("door {}", if *open { "open" } else { "closed" })),
                            k if a.door.is_none() && k.get::<ev::Swing>().is_some_and(|s| s.by == me) => Some("swing".into()),
                            _ => None,
                        })
                    })
                    .unwrap_or_default();
            }
            if t < settled && !a.tentative.is_empty() {
                a.outcome = std::mem::take(&mut a.tentative);
                if a.predicted.is_empty() {
                    a.predicted = if a.followed { "followed".into() } else { "nothing".into() };
                }
                a.corrected = !a.followed && (a.outcome != a.predicted || a.confirmed_tick != Some(a.predicted_tick));
                if a.corrected {
                    self.stats.corrections += 1;
                }
                settled_doors.extend(a.door);
            }
        }
        // what to show: doors follow the local sim
        let forms: BTreeMap<EntityId, u32> = p.state.entities.iter().map(|(id, e)| (*id, e.form)).collect();
        for (id, e) in &p.state.entities {
            if e.kind != Kind::Door || !self.driven.contains(&e.form) {
                continue;
            }
            let open = e.has(flag::OPEN);
            if self.shown_doors.get(id) != Some(&open) {
                let rollback = self.predicted_doors.get(id).is_some_and(|&pred| pred != open);
                self.shown_doors.insert(*id, open);
                if rollback {
                    self.predicted_doors.remove(id);
                }
                self.effects.push(Effect::Door { form: e.form, open, rollback });
            }
        }
        // the server has spoken on these: later changes are other players', not rollbacks of ours
        for d in settled_doors {
            self.predicted_doors.remove(&d);
        }
        for e in &events {
            let key = |k: u8, a: EntityId, b: EntityId| (e.tick, k, a, b);
            let f = |id: &EntityId| forms.get(id).copied().unwrap_or(0);
            if let Some(&ev::Swing { by, target, .. }) = e.kind.get::<ev::Swing>() {
                if by == me && self.played.insert(key(1, by, target)) {
                    self.effects.push(Effect::Swing { target: f(&target) });
                }
            } else if let Some(&ev::Hit { by, target, health, .. }) = e.kind.get::<ev::Hit>() {
                if self.played.insert(key(2, by, target)) {
                    self.effects.push(Effect::Hit { by: f(&by), target: f(&target), health });
                }
            } else if let Some(&ev::Miss { by, target }) = e.kind.get::<ev::Miss>() {
                if self.played.insert(key(3, by, target)) {
                    self.effects.push(Effect::Miss { by: f(&by), target: f(&target) });
                }
            } else if let Some(&ev::Struck { target, by, .. }) = e.kind.get::<ev::Struck>() {
                if self.played.insert(key(5, by, target)) {
                    self.effects.push(Effect::Struck { by: f(&by), target: f(&target) });
                }
            }
        }
        // shouts fired: a cone launched (the voice state has it from its start tick until it is spent)
        let hz = crate::sim::TICK_HZ as f32;
        for f in &p.state.ext.combat.voice.flights {
            if self.played.insert((f.start, 6, f.caster, f.shout)) {
                let until = p.state.ext.combat.voice.until.get(&f.caster).copied().unwrap_or(f.start);
                self.effects.push(Effect::Shout { by: forms.get(&f.caster).copied().unwrap_or(0), shout: f.shout, level: f.level, recovery_s: until.saturating_sub(f.start) as f32 / hz, mine: f.caster == me });
            }
        }
        // combat outcomes: held by tick until settled, then shown in tick order; our own swing's hit, miss and stagger
        // are shown at once from the prediction (the player's own feel), and checked against the settled outcome then
        // in the combat effects a player is named apart: ours 0x14, another 0x80000000 | its client id (the game draws
        // that player's avatar)
        let cforms: BTreeMap<EntityId, u32> = p.state.entities.iter().map(|(id, e)| (*id, if e.kind == Kind::Player { if *id == me { 0x14 } else { PLAYER_FORM | e.client as u32 } } else { e.form })).collect();
        for e in &events {
            let f = |id: &EntityId| cforms.get(id).copied().unwrap_or(0);
            let own = predicting
                && e.tick > settled
                && (e.kind.get::<ev::Hit>().is_some_and(|h| h.by == me) || e.kind.get::<ev::Miss>().is_some_and(|m| m.by == me) || e.kind.get::<ev::Stagger>().is_some_and(|s| s.by == me) || e.kind.get::<ev::Block>().is_some_and(|b| b.entity == me));
            let k = &e.kind;
            let c = if let Some(&ev::Hit { by, target, damage, health, kind, blocked, stagger }) = k.get::<ev::Hit>() {
                Some(Combat::Hit { by: f(&by), target: f(&target), damage, health, kind, blocked, stagger })
            } else if let Some(&ev::Miss { by, target }) = k.get::<ev::Miss>() {
                Some(Combat::Miss { by: f(&by), target: f(&target) })
            } else if let Some(&ev::Stagger { entity, by, magnitude }) = k.get::<ev::Stagger>() {
                Some(Combat::Stagger { entity: f(&entity), by: f(&by), magnitude })
            } else if let Some(&ev::Recoil { entity, large }) = k.get::<ev::Recoil>() {
                Some(Combat::Recoil { entity: f(&entity), large })
            } else if let Some(&ev::Block { entity, on }) = k.get::<ev::Block>() {
                Some(Combat::Block { entity: f(&entity), on })
            } else if let Some(&ev::Death { entity, by }) = k.get::<ev::Death>() {
                Some(Combat::Death { entity: f(&entity), by: f(&by) })
            } else if let Some(r) = k.get::<crate::features::ragdoll::ev::Rock>() {
                Some(Combat::Rock { entity: f(&r.entity), by: f(&r.by), body: r.body, dv: r.dv, point_dv: r.point_dv, bearing: r.bearing, step: r.step, secs: r.secs })
            } else {
                None
            };
            if let Some(c) = c {
                if own {
                    if !self.shown_own.get(&e.tick).is_some_and(|v| v.contains(&c)) {
                        // shown before at another tick (the re-run moved it): the nearest such one is this, not a new one
                        // (a changed health is shown as the correction)
                        let near = self
                            .shown_own
                            .iter()
                            .flat_map(|(t, v)| v.iter().enumerate().map(move |(i, x)| (*t, i, x)))
                            .filter(|(_, _, x)| same(x, &c))
                            .min_by_key(|(t, _, _)| t.abs_diff(e.tick))
                            .map(|(t, i, _)| (t, i));
                        // (the re-run's numbers, if they differ, are not shown now: the blow was played once, and the
                        // server's numbers come with its settle, below, as a correction of it)
                        if let Some((t0, i)) = near {
                            self.shown_own.get_mut(&t0).unwrap().remove(i);
                            if self.shown_own.get(&t0).is_some_and(|v| v.is_empty()) {
                                self.shown_own.remove(&t0);
                            }
                        } else {
                            self.effects.push(Effect::Own(c.clone(), Own::Predicted));
                        }
                        self.shown_own.entry(e.tick).or_default().push(c.clone());
                    }
                }
                self.combat.entry(e.tick).or_default().push(c);
            }
        }
        // (not from the tick of our oldest unconfirmed input on: the server may re-stamp it to a later tick, and the re-run then
        // changes everything after it: a hit of Delphine's the block we raised would have blunted is shown only once it is final)
        let hold = self.pending.values().map(|(t, _)| *t).min().unwrap_or(Tick::MAX);
        while let Some((&t, _)) = self.combat.first_key_value() {
            if t > settled || t >= hold {
                break;
            }
            let (_, cs) = self.combat.pop_first().unwrap();
            let mut shown = self.shown_own.remove(&t).unwrap_or_default();
            // a tick can settle more than once: a late input stamped before it (a server-driven NPC's decision relayed after
            // the settle point) re-runs it, and its outcomes come out again: what was shown at an earlier settle is not again
            let mut before = self.flushed.get(&t).cloned().unwrap_or_default();
            for c in cs {
                if let Some(i) = before.iter().position(|x| *x == c) {
                    before.remove(i);
                    continue;
                }
                self.flushed.entry(t).or_default().push(c.clone());
                // the same blow shown already by our prediction (by its identity, whatever its numbers): the server's
                // numbers for it, said once, not played again
                if let Some(i) = shown.iter().position(|x| *x == c).or_else(|| shown.iter().position(|x| same(x, &c))) {
                    shown.remove(i);
                    self.effects.push(Effect::Own(c, Own::Settled));
                } else {
                    self.effects.push(Effect::Combat(c));
                }
            }
            // predicted and shown, but not what the server's run did: put the target back as it is
            for c in shown {
                if let Some(u) = undo(c, p) {
                    self.effects.push(Effect::Combat(u));
                }
            }
        }
        // our own shown outcomes at settled ticks the pass didn't meet (a re-simulation took the tick's outcome away
        // altogether): never confirmed, undone
        let stale: Vec<Tick> = self.shown_own.range(..=settled.min(hold.saturating_sub(1))).map(|(t, _)| *t).collect();
        for t in stale {
            for c in self.shown_own.remove(&t).unwrap_or_default() {
                if let Some(u) = undo(c, p) {
                    self.effects.push(Effect::Combat(u));
                }
            }
        }
        // forget played keys older than the history
        let floor = p.state.tick.saturating_sub(crate::predict::HISTORY_TICKS as Tick);
        // (a shout's key lives as long as its flight: Unrelenting Force's third word flies 10000 units at 1536/s, 6.5 s, past
        // the 2 s history, and a key forgotten while the flight was still in the voice state played it again on every update
        // until it landed: ragdoll-shout-knock's ~2000 "shouted ... word 3" lines a game for 8 shouts, a different count in
        // every game, batch-1124-2042)
        let flights = &p.state.ext.combat.voice.flights;
        self.played.retain(|k| k.0 >= floor || (k.1 == 6 && flights.iter().any(|f| (f.start, f.caster, f.shout) == (k.0, k.2, k.3))));
        self.flushed.retain(|t, _| *t >= floor);
    }

    pub fn take_outgoing(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.outgoing)
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::SERVER;
    use crate::sim::{step, NoBrain};
    use crate::state::{Entity, Vec3};

    const DOOR_FORM: u32 = 0xE3A7B;

    fn server_state() -> State {
        let mut st = State::new(1);
        let mut p = Entity::new(1, Kind::Player, 0x14, Vec3::new(0.0, 0.0, 0.0), 0.0);
        p.set(flag::GROUNDED, true);
        p.client = 1;
        st.insert(p);
        st.insert(Entity::new(3, Kind::Door, DOOR_FORM, Vec3::new(0.0, 60.0, 0.0), 0.0));
        st
    }

    /// The server's states from tick 0 with `inputs`: hashes[t] is the state's at the start of tick t.
    fn server_hashes(inputs: &[Input], ticks: Tick) -> Vec<u64> {
        let mut st = server_state();
        let (mut hs, mut ev) = (Vec::new(), Vec::new());
        for t in 0..ticks {
            hs.push(st.hash());
            let these: Vec<Input> = inputs.iter().filter(|i| i.tick == t).cloned().collect();
            step(&mut st, &mut Open, &mut NoBrain, &these, &mut ev);
        }
        hs
    }

    fn joined() -> SimClient {
        let mut c = SimClient::new(None);
        let _ = c.hello(0.0);
        c.on_event("ok", "1 0 0 1", 0.0);
        c.on_event("snap", &hex(&server_state().encode()), 0.0);
        c.on_event("driven", &format!("{DOOR_FORM:X}"), 0.0);
        c
    }

    #[test]
    fn a_gated_servers_ok_gives_the_game_its_gates_and_the_game_predicts() {
        // round 10 (sim-ragdoll-stagger): a --sim-combat-strikes server's world identity has its gates mixed in; a game told
        // them in `ok` steps the same rules and predicts; told nothing (an older server), it follows as before
        let server = crate::phys::CellWorld::flat().with_gates(crate::impact::gate::COMBAT_STRIKES);
        let id = crate::world::World::identity(&server);
        for (ok, predicts) in [(format!("1 0 {id:016x} 1 1"), true), (format!("1 0 {id:016x} 1"), false)] {
            let mut c = SimClient::new(Some(Box::new(crate::phys::CellWorld::flat())));
            let _ = c.hello(0.0);
            c.on_event("ok", &ok, 0.0);
            c.on_event("snap", &hex(&server_state().encode()), 0.0);
            assert_eq!(c.ready(), predicts, "{ok}");
        }
        // an ungated server's `ok` (gates 0) leaves an ungated world's identity as it was
        let flat = crate::world::World::identity(&crate::phys::CellWorld::flat());
        let mut c = SimClient::new(Some(Box::new(crate::phys::CellWorld::flat())));
        c.on_event("ok", &format!("1 0 {flat:016x} 1 0"), 0.0);
        c.on_event("snap", &hex(&server_state().encode()), 0.0);
        assert!(c.ready());
    }

    #[test]
    fn a_slowed_world_rate_stamps_inputs_at_the_servers_pace() {
        // the slow vote hold (server-rs pause.rs): `rate 0.1 <tick>` from the server re-anchors there and runs the estimate at 0.1
        let mut c = joined();
        assert_eq!(c.server_tick(0.0), Some(0));
        c.on_event("rate", "0.100 54", 1.0);
        assert_eq!(c.server_tick(1.0), Some(54));
        assert_eq!(c.server_tick(11.0), Some(54 + 54), "10 s at 0.1 is 1 s of the world");
        c.on_event("rate", "1.000 108", 11.0);
        assert_eq!(c.server_tick(12.0), Some(162));
        // before `ok` it changes the rate only: not following yet
        let mut fresh = SimClient::new(None);
        fresh.on_event("rate", "0.1 5", 0.0);
        assert!(!fresh.connected() && fresh.server_tick(1.0).is_none());
    }

    #[test]
    fn a_time_scaled_world_rate_above_one_stamps_inputs_at_the_servers_pace() {
        // (r645) a gym run at time scale N: the server's world runs N ticks a real tick (`rate N <tick>` at join, `N x factor` in a slow
        // vote hold); the estimate and the input's lead follow it, not the real clock
        let mut c = joined();
        c.on_event("rate", "2.000 54", 1.0);
        assert_eq!(c.server_tick(2.0), Some(54 + 108), "1 real s at N=2 is 2 s of the world");
        c.on_event("rate", "0.300 162", 2.0);
        assert_eq!(c.server_tick(12.0), Some(162 + 162), "a slow hold's 0.1 under N=3: 10 real s is 3 s of the world");
        c.on_event("rate", "9.0 324", 12.0);
        assert_eq!(c.server_tick(13.0), Some(324 + 432), "clamped to the server's bound, 8");
    }

    #[test]
    fn an_own_input_the_server_restamped_later_is_not_a_desync_before_its_relay_comes_back() {
        let mut c = joined();
        assert!(c.activate(DOOR_FORM, 1.0));
        let (_, msg) = c.take_outgoing().into_iter().find(|(n, _)| n == "in").expect("the input went out");
        let mut it = msg.split_whitespace();
        let (h, local) = (it.next().unwrap(), it.next().unwrap());
        let mine = Input::decode(&mut crate::codec::R::new(&unhex(h).unwrap())).unwrap();
        // it reached the server late: stamped 13 ticks after the tick it was predicted for
        let late = Input { tick: mine.tick + 13, seq: 1, client: 1, kind: mine.kind.clone() };
        let hs = server_hashes(&[late.clone()], 200);
        // the server's hashes for ticks after the predicted one arrive before the relay does
        let at = |t: Tick| t as f64 / 54.0;
        for t in [mine.tick + 3, mine.tick + 9, mine.tick + 15] {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        c.update(at(mine.tick + 25));
        assert!(c.p.as_ref().unwrap().hash_at(mine.tick + 9) != Some(hs[(mine.tick + 9) as usize]), "the local run differs until the relay");
        assert_eq!(c.stats.hash_mismatches, 0, "a pending own input: not judged yet");
        // the relay: the local copy moves to the server's tick, and those hashes now match
        let mut w = crate::codec::W::default();
        late.encode(&mut w);
        c.on_event("relay", &format!("{} 1 {local}", hex(&w.b)), at(mine.tick + 26));
        for t in [mine.tick + 30, mine.tick + 40] {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        c.update(at(mine.tick + 60));
        assert_eq!(c.stats.hash_mismatches, 0);
        assert_eq!(c.stats.hash_checks, 5, "every hash checked once the input was confirmed");
        // a real divergence with nothing pending is still caught
        let t = mine.tick + 50;
        c.on_event("hash", &format!("{t} {:016x}", hs[t as usize] ^ 1), at(t));
        c.update(at(t + 30));
        assert_eq!(c.stats.hash_mismatches, 1);
        let _ = SERVER;
    }

    const NPC: u32 = 0x13486;

    fn fight_state() -> State {
        fight_state_as("player-iron-sword")
    }

    fn fight_state_as(player: &str) -> State {
        let mut st = server_state();
        let mut n = Entity::new(4, Kind::Npc, NPC, Vec3::new(0.0, 60.0, 0.0), 3.14159);
        n.set(flag::GROUNDED, true);
        n.health = 100.0;
        st.insert(n);
        st.entities.get_mut(&1).unwrap().health = 100.0;
        st.ext.combat.fighters.insert(1, crate::combat::Fighter::new(crate::combat::presets::preset(player).unwrap()));
        st.ext.combat.fighters.insert(4, crate::combat::Fighter::new(crate::combat::presets::preset("bandit-l1-mace").unwrap()));
        st
    }

    fn fight_client() -> SimClient {
        let mut c = SimClient::new(None);
        let _ = c.hello(0.0);
        c.on_event("ok", "1 0 0 1", 0.0);
        c.on_event("snap", &hex(&fight_state().encode()), 0.0);
        c
    }

    /// The server's run of `inputs` (with their own ticks): the hash at the start of every tick, and its events.
    fn fight_server(inputs: &[Input], ticks: Tick) -> (Vec<u64>, Vec<Event>) {
        let mut st = fight_state();
        let (mut hs, mut ev) = (Vec::new(), Vec::new());
        for t in 0..ticks {
            hs.push(st.hash());
            let these: Vec<Input> = inputs.iter().filter(|i| i.tick == t).cloned().collect();
            step(&mut st, &mut Open, &mut NoBrain, &these, &mut ev);
        }
        (hs, ev)
    }

    fn our_attack(c: &mut SimClient, at_s: f64) -> (Input, String) {
        assert!(c.attack(NPC, 0, false, at_s), "the attack goes out");
        let (_, msg) = c.take_outgoing().into_iter().find(|(n, _)| n == "in").expect("an input");
        let mut it = msg.split_whitespace();
        let (h, local) = (it.next().unwrap(), it.next().unwrap());
        let mine = Input::decode(&mut crate::codec::R::new(&unhex(h).unwrap())).unwrap();
        assert!(matches!(mine.kind.get::<crate::features::combat::op::Attack>(), Some(crate::features::combat::op::Attack { kind: 0, left: false, .. })));
        (mine, local.to_string())
    }

    fn relay(c: &mut SimClient, inp: &Input, local: &str, at_s: f64) {
        let mut w = crate::codec::W::default();
        inp.encode(&mut w);
        c.on_event("relay", &format!("{} 1 {local}", hex(&w.b)), at_s);
    }

    /// A combat outcome the game plays: the server's settled one, or ours from the prediction (not the settled line of a
    /// blow our prediction already played: that one is said, not played).
    fn played(e: &Effect) -> Option<&Combat> {
        match e {
            Effect::Combat(c) | Effect::Own(c, Own::Predicted) => Some(c),
            _ => None,
        }
    }

    fn hits(c: &SimClient) -> usize {
        c.effects.iter().filter(|e| matches!(played(e), Some(Combat::Hit { target: NPC, .. }))).count()
    }

    #[test]
    fn our_own_hit_shows_at_once_and_once_and_the_settled_outcome_doesnt_repeat_it() {
        let mut c = fight_client();
        let (mine, local) = our_attack(&mut c, 0.5);
        let at = |t: Tick| t as f64 / 54.0;
        // the predicted hit, before any word from the server
        for t in (mine.tick..mine.tick + 60).step_by(3) {
            c.update(at(t));
        }
        assert_eq!(hits(&c), 1, "the prediction shows our hit at once");
        // the server takes it on its tick: the settled outcome is the same, not shown again
        let srv = Input { client: 1, ..mine.clone() };
        let (hs, ev) = fight_server(&[srv.clone()], 400);
        assert!(ev.iter().any(|e| matches!(e.kind.get::<crate::features::combat::ev::Hit>(), Some(crate::features::combat::ev::Hit { .. }))));
        relay(&mut c, &srv, &local, at(mine.tick + 60));
        for t in (mine.tick + 60..mine.tick + 300).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        assert_eq!(hits(&c), 1, "once");
        assert!(!c.effects.iter().any(|e| matches!(played(e), Some(Combat::Undo { .. }))));
        assert_eq!(c.stats.hash_mismatches, 0);
    }

    /// mq-run round 188 (melee-orgnar): our predicted hit from an input the server never took is never said as the server's,
    /// whether the server says `drop` (the input is taken out, the re-run undoes the hit) or sends the region again (a snapshot
    /// without it: the abandoned run's held hit is undone, not flushed as settled).
    #[test]
    fn a_predicted_hit_the_server_never_took_is_undone_never_settled() {
        let settled_hits = |c: &SimClient| c.effects.iter().filter(|e| matches!(e, Effect::Combat(Combat::Hit { target: NPC, .. }) | Effect::Own(Combat::Hit { target: NPC, .. }, Own::Settled))).count();
        let undos = |c: &SimClient| c.effects.iter().filter(|e| matches!(e, Effect::Combat(Combat::Undo { target: NPC, .. }))).count();
        for via_snap in [false, true] {
            let mut c = fight_client();
            let (mine, local) = our_attack(&mut c, 0.5);
            let at = |t: Tick| t as f64 / 54.0;
            for t in (mine.tick..mine.tick + 60).step_by(3) {
                c.update(at(t));
            }
            assert_eq!(hits(&c), 1, "the prediction shows our hit at once");
            // the server's run, without the input: its hashes, and (via_snap) its state at mine.tick + 60
            let (hs, _) = fight_server(&[], 400);
            if via_snap {
                let mut st = fight_state();
                let mut ev = Vec::new();
                while st.tick < mine.tick + 60 {
                    step(&mut st, &mut Open, &mut NoBrain, &[], &mut ev);
                }
                c.on_event("ok", &format!("1 {} 0 1", st.tick), at(mine.tick + 60));
                c.on_event("snap", &hex(&st.encode()), at(mine.tick + 60));
            } else {
                c.on_event("drop", &local, at(mine.tick + 60));
            }
            for t in (mine.tick + 60..mine.tick + 300).step_by(3) {
                c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
                c.update(at(t));
            }
            assert_eq!(settled_hits(&c), 0, "via_snap {via_snap}: no hit said as the server's: {:?}", c.effects);
            assert_eq!(undos(&c), 1, "via_snap {via_snap}: the shown hit is undone once");
            assert_eq!(c.stats.hash_mismatches, 0, "via_snap {via_snap}");
        }
    }

    #[test]
    fn our_shouts_stagger_shows_at_once_and_once() {
        // Unrelenting Force's first word at the NPC ahead (+y): its stagger (and hit) are ours, shown at once from the
        // prediction and not again when settled (melee's settled stagger, effect 12, is the shout's only stagger)
        let mut c = SimClient::new(None);
        let _ = c.hello(0.0);
        c.on_event("ok", "1 0 0 1", 0.0);
        c.on_event("snap", &hex(&fight_state_as("player-dragonborn").encode()), 0.0);
        let at = |t: Tick| t as f64 / 54.0;
        for t in 0..10 {
            c.update(at(t));
        }
        assert!(c.shout(0x13E07, 0, 0.0, 0.0, at(10)), "the shout goes out");
        let (_, msg) = c.take_outgoing().into_iter().find(|(n, _)| n == "in").expect("an input");
        let mut it = msg.split_whitespace();
        let (h, local) = (it.next().unwrap(), it.next().unwrap().to_string());
        let mine = Input::decode(&mut crate::codec::R::new(&unhex(h).unwrap())).unwrap();
        let staggers = |c: &SimClient| c.effects.iter().filter(|e| matches!(played(e), Some(Combat::Stagger { entity: NPC, by: 0x14, .. }))).count();
        for t in (mine.tick..mine.tick + 60).step_by(3) {
            c.update(at(t));
        }
        assert_eq!(staggers(&c), 1, "the prediction shows the shout's stagger at once: {:?}", c.effects);
        let srv = Input { client: 1, ..mine.clone() };
        let mut st = fight_state_as("player-dragonborn");
        let (mut hs, mut ev) = (Vec::new(), Vec::new());
        for t in 0..400 {
            hs.push(st.hash());
            let these: Vec<Input> = if t == srv.tick { vec![srv.clone()] } else { vec![] };
            step(&mut st, &mut Open, &mut NoBrain, &these, &mut ev);
        }
        assert!(ev.iter().any(|e| e.kind.get::<crate::features::combat::ev::Stagger>().is_some()), "the server's shout staggers the NPC");
        relay(&mut c, &srv, &local, at(mine.tick + 60));
        for t in (mine.tick + 60..mine.tick + 300).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        assert_eq!(staggers(&c), 1, "once");
        assert_eq!(hits(&c), 1, "its hit once");
        assert!(c.effects.iter().any(|e| matches!(e, Effect::Shout { .. })), "the shout effect (5) stays");
        assert_eq!(c.stats.hash_mismatches, 0);
    }

    #[test]
    fn a_long_flying_shout_is_shown_once() {
        // Unrelenting Force's third word flies 10000 units at 1536/s (6.5 s, past the 2 s history): its shout effect (5) is
        // shown once for its whole flight, not again on every update once its key left the history (ragdoll-shout-knock,
        // batch-1124-2042: ~2000 "shouted ... word 3" lines a game for 8 shouts)
        let mut c = SimClient::new(None);
        let _ = c.hello(0.0);
        c.on_event("ok", "1 0 0 1", 0.0);
        let mut st0 = fight_state_as("player-dragonborn");
        if let Some(f) = st0.ext.combat.fighters.get_mut(&1) {
            f.stats.shouts.set(0x13E07, 3);
        }
        c.on_event("snap", &hex(&st0.encode()), 0.0);
        let at = |t: Tick| t as f64 / 54.0;
        for t in 0..10 {
            c.update(at(t));
        }
        assert_eq!(c.shout_words(0x13E07), 3);
        assert!(c.shout(0x13E07, 3000, 0.0, 0.0, at(10)), "the shout goes out");
        let (_, msg) = c.take_outgoing().into_iter().find(|(n, _)| n == "in").expect("an input");
        let mut it = msg.split_whitespace();
        let (h, local) = (it.next().unwrap(), it.next().unwrap().to_string());
        let mine = Input::decode(&mut crate::codec::R::new(&unhex(h).unwrap())).unwrap();
        let srv = Input { client: 1, ..mine.clone() };
        let mut st = st0.clone();
        let (mut hs, mut ev) = (Vec::new(), Vec::new());
        for t in 0..900 {
            hs.push(st.hash());
            let these: Vec<Input> = if t == srv.tick { vec![srv.clone()] } else { vec![] };
            step(&mut st, &mut Open, &mut NoBrain, &these, &mut ev);
        }
        for t in (mine.tick..mine.tick + 30).step_by(3) {
            c.update(at(t));
        }
        relay(&mut c, &srv, &local, at(mine.tick + 30));
        for t in (mine.tick + 30..mine.tick + 800).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        let shouts: Vec<&Effect> = c.effects.iter().filter(|e| matches!(e, Effect::Shout { .. })).collect();
        assert_eq!(shouts.len(), 1, "{shouts:?}");
        assert!(matches!(shouts[0], Effect::Shout { level: 2, mine: true, .. }), "word 3, ours: {shouts:?}");
        assert_eq!(c.stats.hash_mismatches, 0);
    }

    #[test]
    fn a_shout_the_sim_does_not_port_is_left_to_the_game() {
        // the player's fighter knows Whirlwind Sprint too (its game's spell list: MQ105's sprint trial teaches it), which the sim
        // refuses (combat::shout, BadValue): held back for the server it would be lost, so the game fires its own
        let mut st = fight_state_as("player-dragonborn");
        for f in st.ext.combat.fighters.values_mut() {
            f.stats.shouts.set(0x2F7BA, 1);
        }
        let mut c = SimClient::new(None);
        let _ = c.hello(0.0);
        c.on_event("ok", "1 0 0 1", 0.0);
        c.on_event("snap", &hex(&st.encode()), 0.0);
        for t in 0..10 {
            c.update(t as f64 / 54.0);
        }
        assert!(c.shout_words(0x13E07) > 0, "Unrelenting Force, which the sim fires: held back for the server");
        assert_eq!(c.shout_words(0x2F7BA), 0, "Whirlwind Sprint: the game's own");
    }

    /// (bosgame wallclock-tests) The server's word on our swing (`drop`, or its relay at a later tick) comes `late` ticks after the
    /// swing, given by hand: no wait and no clock. Returns whether this game asked for the region again, and its hash checks and
    /// mismatches after (a region asked for is answered, as on entering it).
    fn swing_judged_late(dropped: bool, late: Tick) -> (bool, u64, u64) {
        let at = |t: Tick| t as f64 / 54.0;
        let mut c = fight_client();
        let (mine, local) = our_attack(&mut c, 0.5);
        for t in (mine.tick..mine.tick + late).step_by(3) {
            c.update(at(t));
        }
        let _ = c.take_outgoing();
        assert_eq!(hits(&c), 1, "the prediction shows our hit");
        let now = mine.tick + late;
        let taken = Input { client: 1, tick: now, ..mine.clone() }; // (its relay: the server took it at its own tick)
        let inputs = if dropped { vec![] } else { vec![taken.clone()] };
        let (hs, _) = fight_server(&inputs, 500);
        if dropped {
            c.on_event("drop", &local, at(now));
        } else {
            relay(&mut c, &taken, &local, at(now));
        }
        let asked = c.take_outgoing().iter().any(|(n, _)| n == "resync");
        if asked {
            let mut st = fight_state();
            let mut ev = Vec::new();
            while st.tick < now + 6 {
                let these: Vec<Input> = inputs.iter().filter(|i| i.tick == st.tick).cloned().collect();
                step(&mut st, &mut Open, &mut NoBrain, &these, &mut ev);
            }
            c.on_event("ok", &format!("1 {} 0 1", st.tick), at(st.tick));
            c.on_event("snap", &hex(&st.encode()), at(st.tick));
        }
        for t in (now + 6..now + 200).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        (asked, c.stats.hash_checks as u64, c.stats.hash_mismatches as u64)
    }

    /// (bosgame wallclock-tests) A swing judged after it left the 108 ticks of history (a server or a link that stood still for two
    /// seconds) can't be taken out of the local run, and its hit is in every state since: the region is asked for again, and only then.
    #[test]
    fn our_swing_judged_after_it_left_the_history_asks_for_the_region_again() {
        crate::predict::set_late_word_resync(Some(true));
        for dropped in [true, false] {
            for late in [60, 160] {
                let (asked, checks, bad) = swing_judged_late(dropped, late);
                assert_eq!(asked, late > crate::predict::HISTORY_TICKS as Tick, "dropped {dropped}, {late} ticks late: asked only when the copy is out of reach");
                assert!(checks > 20, "judged: {checks}");
                assert_eq!(bad, 0, "dropped {dropped}, {late} ticks late: this game's sim is the server's");
            }
        }
        // `SK_LATE_WORD_RESYNC=0`: nothing is asked and this game's sim stays apart from the server's
        crate::predict::set_late_word_resync(Some(false));
        for dropped in [true, false] {
            let (asked, checks, bad) = swing_judged_late(dropped, 160);
            assert!(!asked && checks > 20 && bad > 20, "off, dropped {dropped}: asked {asked}, {bad} of {checks} checks bad");
        }
        crate::predict::set_late_word_resync(None);
    }

    /// (bosgame wallclock-tests) An ask the server did not answer (it answers one a second) is made again every RESYNC_AGAIN_S until the
    /// snapshot comes, and not after. Off (`SK_LATE_WORD_RESYNC=0`): never by itself, as before.
    #[test]
    fn an_unanswered_ask_for_the_region_is_made_again() {
        for on in [true, false] {
            crate::predict::set_late_word_resync(Some(on));
            let mut c = fight_client();
            let t0 = c.p.as_ref().unwrap().state.tick as f64 / 54.0;
            let _ = c.take_outgoing();
            let mut asks = |c: &mut SimClient, from: f64, to: f64| {
                let mut n = 0;
                for k in 0..((to - from) * 20.0) as u32 {
                    c.update(from + k as f64 * 0.05);
                    n += c.take_outgoing().iter().filter(|(e, _)| e == "resync").count();
                }
                n
            };
            c.ask_resync(t0);
            assert_eq!(asks(&mut c, t0, t0 + 5.0), if on { 3 } else { 1 }, "on {on}: the first, and one every {RESYNC_AGAIN_S} s with no answer");
            let st = fight_state();
            c.on_event("ok", &format!("1 {} 0 1", st.tick), t0 + 5.0);
            c.on_event("snap", &hex(&st.encode()), t0 + 5.0);
            assert_eq!(asks(&mut c, t0 + 5.0, t0 + 10.0), 0, "on {on}: answered");
        }
        crate::predict::set_late_word_resync(None);
    }

    /// (bosgame wallclock-tests) A game that only follows (its world is not the server's) holds no copy of its own swing: a late word asks for nothing.
    #[test]
    fn a_late_word_on_a_swing_never_predicted_asks_for_nothing() {
        crate::predict::set_late_word_resync(Some(true));
        let mut p = crate::predict::Predictor::new(fight_state());
        p.step(300);
        assert!(p.retract(10, LOCAL_SEQ_BASE + 1), "never predicted: nothing to take back");
        crate::predict::set_late_word_resync(None);
    }

    #[test]
    fn our_hit_the_server_takes_later_moves_without_showing_twice() {
        // the server stamps our attack 9 ticks later: the re-run's hit claims the shown one
        let mut c = fight_client();
        let (mine, local) = our_attack(&mut c, 0.5);
        let at = |t: Tick| t as f64 / 54.0;
        for t in (mine.tick..mine.tick + 60).step_by(3) {
            c.update(at(t));
        }
        assert_eq!(hits(&c), 1);
        let srv = Input { client: 1, tick: mine.tick + 9, ..mine.clone() };
        let (hs, _) = fight_server(&[srv.clone()], 400);
        relay(&mut c, &srv, &local, at(mine.tick + 60));
        for t in (mine.tick + 60..mine.tick + 300).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        assert_eq!(hits(&c), 1, "the same hit, moved: shown once");
        assert!(!c.effects.iter().any(|e| matches!(played(e), Some(Combat::Undo { .. }))));
    }

    #[test]
    fn our_hit_a_late_input_changes_is_played_once_and_corrected_by_the_server_s_numbers() {
        // sim-ragdoll-flinch (round 14's gate): the striker's game said `hit 00013486 for 30.8 -> health 18.8` from its
        // prediction, then `for 30.9` again 76 ms later when a re-run changed the numbers; the other games said only the
        // server's. Here the NPC's guard, relayed late but stamped before our blow, changes the blow's numbers: the blow is
        // played once (the prediction), and the server's numbers for it come once, as the settled line, not played again.
        let mut c = fight_client();
        let (mine, local) = our_attack(&mut c, 0.5);
        let at = |t: Tick| t as f64 / 54.0;
        for t in (mine.tick..mine.tick + 30).step_by(3) {
            c.update(at(t));
        }
        assert_eq!(hits(&c), 1, "the prediction plays our hit at once");
        let predicted = c.effects.iter().find_map(|e| if let Some(Combat::Hit { damage, blocked, .. }) = played(e) { Some((*damage, *blocked)) } else { None }).expect("predicted");
        let guard = Input { tick: mine.tick.saturating_sub(3), seq: 7, client: SERVER, kind: crate::features::combat::op::Block { entity: 4, on: true }.into() };
        let srv = Input { client: 1, ..mine.clone() };
        let (hs, ev) = fight_server(&[guard.clone(), srv.clone()], 400);
        let server_hit = ev.iter().find_map(|e| e.kind.get::<crate::features::combat::ev::Hit>().filter(|h| h.by == 1).map(|h| (h.damage, h.blocked))).expect("the server's hit");
        assert_ne!(server_hit, predicted, "the late guard changes the blow's numbers");
        relay(&mut c, &guard, "0", at(mine.tick + 30));
        relay(&mut c, &srv, &local, at(mine.tick + 32));
        for t in (mine.tick + 32..mine.tick + 300).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        assert_eq!(hits(&c), 1, "played once: {:?}", c.effects);
        let settled: Vec<(f32, bool)> = c.effects.iter().filter_map(|e| if let Effect::Own(Combat::Hit { damage, blocked, .. }, Own::Settled) = e { Some((*damage, *blocked)) } else { None }).collect();
        assert_eq!(settled, vec![server_hit], "the server's numbers once, as the settled line of the same blow");
        assert!(!c.effects.iter().any(|e| matches!(e, Effect::Combat(Combat::Undo { .. }))), "a corrected blow, not an undone one");
        assert_eq!(c.stats.hash_mismatches, 0);
    }

    #[test]
    fn an_npcs_hit_on_the_player_shows_only_when_settled() {
        let mut c = fight_client();
        let at = |t: Tick| t as f64 / 54.0;
        let theirs = Input { tick: 30, seq: 5, client: SERVER, kind: crate::features::combat::op::Attack { entity: 4, target: 1, kind: 0, left: false }.into() };
        let (hs, ev) = fight_server(&[theirs.clone()], 400);
        let hit_tick = ev.iter().find(|e| matches!(e.kind.get::<crate::features::combat::ev::Hit>(), Some(crate::features::combat::ev::Hit { by: 4, .. }))).map(|e| e.tick).expect("the NPC hits");
        relay(&mut c, &theirs, "0", at(10));
        let mut first = None;
        for t in (10..360).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
            if first.is_none() && c.effects.iter().any(|e| matches!(played(e), Some(Combat::Hit { by: NPC, target: 0x14, .. }))) {
                first = Some(t);
            }
        }
        let first = first.expect("shown");
        // (no prediction of another's outcome: shown once the server's word has passed its tick; the window is the RTT
        // estimate's, 0 here, so this is at the server's tick itself)
        assert!(first > hit_tick, "settled first: shown at server tick {first}, the hit's {hit_tick}");
        assert_eq!(c.effects.iter().filter(|e| matches!(played(e), Some(Combat::Hit { by: NPC, .. }))).count(), 1);
    }

    #[test]
    fn our_block_the_server_refuses_is_undone() {
        // the server stamps our attack later, so at our block's tick it is still swinging: the block is refused (Busy)
        // there, though our prediction (the attack long over) took it and showed it
        let at = |t: Tick| t as f64 / 54.0;
        // how long a light attack keeps the player busy
        let busy = {
            let mut st = fight_state();
            let mut ev = Vec::new();
            let a = Input { tick: 0, seq: 1, client: 1, kind: crate::features::combat::op::Attack { entity: 1, target: 4, kind: 0, left: false }.into() };
            let mut n = 0;
            for t in 0..400 {
                let these: Vec<Input> = if t == 0 { vec![a.clone()] } else { vec![] };
                step(&mut st, &mut Open, &mut NoBrain, &these, &mut ev);
                if t > 0 && !st.ext.combat.fighters[&1].attacking(st.tick) {
                    n = t;
                    break;
                }
            }
            n
        };
        assert!(busy > 5);
        let mut c = fight_client();
        let (atk, atk_local) = our_attack(&mut c, at(10));
        let b_at = atk.tick + busy + 10;
        for t in (atk.tick..b_at).step_by(3) {
            c.update(at(t));
        }
        assert!(c.block(true, at(b_at)));
        let (_, msg) = c.take_outgoing().into_iter().find(|(n, _)| n == "in").expect("the block went out");
        let mut it = msg.split_whitespace();
        let (h, blk_local) = (it.next().unwrap(), it.next().unwrap().to_string());
        let blk = Input::decode(&mut crate::codec::R::new(&unhex(h).unwrap())).unwrap();
        for t in (b_at..b_at + 20).step_by(3) {
            c.update(at(t));
        }
        assert!(c.effects.iter().any(|e| matches!(played(e), Some(Combat::Block { entity: 0x14, on: true }))), "the block shows at once");
        // the server's run: the attack 15 ticks before the block, the block on its own tick
        let srv_atk = Input { client: 1, tick: blk.tick - 15, ..atk.clone() };
        let srv_blk = Input { client: 1, ..blk.clone() };
        let (hs, ev) = fight_server(&[srv_atk.clone(), srv_blk.clone()], 600);
        assert!(ev.iter().any(|e| e.tick == blk.tick && matches!(e.kind, EventKind::Refused { .. })), "the server refuses the block");
        relay(&mut c, &srv_atk, &atk_local, at(b_at + 20));
        relay(&mut c, &srv_blk, &blk_local, at(b_at + 21));
        for t in (b_at + 21..b_at + 300).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        let last_block = c.effects.iter().rev().find_map(|e| if let Some(Combat::Block { entity: 0x14, on }) = played(e) { Some(*on) } else { None });
        assert_eq!(last_block, Some(false), "undone: the player isn't blocking, as on the server");
        assert_eq!(c.stats.hash_mismatches, 0);
    }

    #[test]
    fn a_swing_on_the_tick_of_our_own_refused_door_use_is_a_swing() {
        // round 399 (the game PC's pre-push, the suites on 4 CPUs beside a game): a's door use and its swing reached the server late,
        // together, and were stamped on one tick, inside the busy window of the door another game had opened. The server refused the
        // door use (Busy) and took the swing; the game read its swing's outcome off the first refusal of its tick: "refused Busy".
        let at = |t: Tick| t as f64 / 54.0;
        let mut c = fight_client();
        c.on_event("driven", &format!("{DOOR_FORM:X} {NPC:X}"), 0.0);
        fn sent(c: &mut SimClient) -> (Input, String) {
            let (_, msg) = c.take_outgoing().into_iter().find(|(n, _)| n == "in").expect("the input went out");
            let mut it = msg.split_whitespace();
            let (h, local) = (it.next().unwrap(), it.next().unwrap());
            (Input::decode(&mut crate::codec::R::new(&unhex(h).unwrap())).unwrap(), local.to_string())
        }
        assert!(c.activate(DOOR_FORM, at(10)));
        let (open, open_l) = sent(&mut c);
        assert!(c.activate(DOOR_FORM, at(20)));
        let (again, again_l) = sent(&mut c);
        assert!(c.swing(NPC, at(30)));
        let (sw, sw_l) = sent(&mut c);
        // the server's run: the first use on its tick; the second use and the swing 13 ticks late, on one tick
        let late = sw.tick + 13;
        let s_open = Input { client: 1, seq: 1, ..open.clone() };
        let s_again = Input { client: 1, seq: 2, tick: late, ..again.clone() };
        let s_sw = Input { client: 1, seq: 3, tick: late, ..sw.clone() };
        let (hs, ev) = fight_server(&[s_open.clone(), s_again.clone(), s_sw.clone()], 600);
        let on_late: Vec<&Event> = ev.iter().filter(|e| e.tick == late).collect();
        assert!(on_late.iter().any(|e| matches!(e.kind, EventKind::Refused { input_seq: 2, why, .. } if why == crate::input::Why::Busy)), "the server refuses the door use: {on_late:?}");
        assert!(!on_late.iter().any(|e| matches!(e.kind, EventKind::Refused { input_seq: 3, .. })), "and not the swing");
        assert!(on_late.iter().any(|e| e.kind.get::<ev::Swing>().is_some_and(|s| s.by == 1)), "the server takes the swing");
        relay(&mut c, &s_open, &open_l, at(late + 4));
        relay(&mut c, &s_again, &again_l, at(late + 5));
        relay(&mut c, &s_sw, &sw_l, at(late + 5));
        for t in (late + 6..late + 200).step_by(3) {
            c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
            c.update(at(t));
        }
        let outcomes: Vec<&str> = c.actions.iter().map(|a| a.outcome.as_str()).collect();
        assert_eq!(outcomes, ["door open", "refused Busy", "swing"], "each action's outcome is its own input's");
        assert_eq!(c.stats.hash_mismatches, 0);
    }

    #[test]
    fn our_accepted_block_is_shown_once_whenever_the_server_stamps_it() {
        let at = |t: Tick| t as f64 / 54.0;
        for shift in [0u64, 4, 11] {
            let mut c = fight_client();
            assert!(c.block(true, at(40)));
            let (_, msg) = c.take_outgoing().into_iter().find(|(n, _)| n == "in").expect("the block went out");
            let mut it = msg.split_whitespace();
            let (h, local) = (it.next().unwrap(), it.next().unwrap().to_string());
            let blk = Input::decode(&mut crate::codec::R::new(&unhex(h).unwrap())).unwrap();
            for t in (40..60).step_by(3) {
                c.update(at(t));
            }
            let srv = Input { client: 1, tick: blk.tick + shift, ..blk.clone() };
            let (hs, _) = fight_server(&[srv.clone()], 600);
            relay(&mut c, &srv, &local, at(62));
            for t in (62..400).step_by(3) {
                c.on_event("hash", &format!("{t} {:016x}", hs[t as usize]), at(t));
                c.update(at(t));
            }
            let ons = c.effects.iter().filter(|e| matches!(played(e), Some(Combat::Block { entity: 0x14, on: true }))).count();
            assert_eq!(ons, 1, "shift {shift}: the guard shows raised once: {:?}", c.effects);
        }
    }
}
