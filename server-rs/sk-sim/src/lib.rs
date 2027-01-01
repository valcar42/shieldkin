//! sk-sim: ShieldKin's deterministic world simulation (docs/design/replication.md).
//!
//! One crate, three uses: the game server (the only authority), the SKSE plugin's local prediction of the local
//! player's own actions (a Windows static library behind the C ABI in ffi.rs), and the training sim and model gym
//! (headless). The same initial state plus the same input log gives the same state, bit for bit, on any machine:
//! - a fixed 54 Hz tick; inputs ordered by (tick, seq); entities in ascending id order (BTreeMap, never HashMap);
//! - every random roll from the counter generator keyed by (seed, entity, stream, tick, n) (rng.rs);
//! - f32 math from + - * / sqrt only, with our own transcendentals (dmath.rs), never libm or FMA;
//! - a per-tick xxh3 hash over the canonical encoding of the state (state.rs, codec.rs).
//!
//! tests/lint.rs enforces the bans; tests/determinism.rs checks replay, cross-process and the golden trail that the
//! Mac (arm64) and the game PC (x86_64) must both reproduce.
//!
//! NPC behaviour on the server is only what Skyrim itself does (packages, the vanilla combat AI, detection,
//! dialogue conditions) from exported data and decompiled rules. Trained policies never run in this crate: they
//! drive bot *players*, which send input like a human.

pub mod active;
pub mod recover;
pub mod ai;
pub mod bake;
pub mod devdirs;
pub mod bakeffi;
pub mod bodies;
pub mod brain;
pub mod bsa;
pub mod cellbank;
pub mod cellworld;
pub mod charproxy;
pub mod client;
pub mod codec;
pub mod colimport;
pub mod combat;
pub mod dmath;
pub mod feature;
pub mod features;
pub mod esm;
pub mod ffi;
pub mod gauntlet;
pub mod golden;
pub mod hull;
pub mod idles;
pub mod impact;
pub mod input;
pub mod items;
pub mod lockpick;
pub mod netsim;
pub mod nav;
pub mod nif;
pub mod npz;
pub mod packages;
pub mod party;
pub mod phys;
pub mod predict;
pub mod present;
pub mod races;
pub mod ragdoll;
pub mod ragdoll_rules;
pub mod replay;
pub mod rng;
pub mod scenario;
pub mod sim;
pub mod state;
pub mod tone;
pub mod stream;
pub mod world;
pub mod worklog;
pub mod worlddata;
pub mod zones;

pub use input::{Event, EventKind, Input, InputKind, Why};
pub use replay::{replay, Log, Sequencer};
pub use sim::{step, Brain, NoBrain, DT, TICK_HZ};
pub use state::{Entity, EntityId, Kind, State, Tick, Vec3};
pub use world::{Open, World};

/// A hash of this crate's source, Cargo.toml, the workspace Cargo.lock and the compiler version (build.rs). The
/// plugin sends it on connect and the server refuses a mismatch: the DLL's prediction must be the server's sim.
pub const SIM_HASH: u64 = include!(concat!(env!("OUT_DIR"), "/sim_hash.rs"));
/// The same as text, for logs and the connect refusal ("update the plugin").
pub fn sim_hash_hex() -> String {
    format!("{SIM_HASH:016x}")
}
