//! (r970, 12-23, `SK_FIGHT_DOORS`) The doors of the fights' arenas (fights.rs): the travellers' rule (regiondoors.rs) for a fighting NPC.
//!
//! An arena's collision is the bank's, every swinging door shut in it, and it had no Door entity: a foe chasing a player stopped at a shut
//! door for good (no server character walks through one), and at a door every game showed open too, since the arena never heard of it.
//! Now the arena holds a Door entity for each swinging door of its cells, handed the server's truth once a second (`Doors::hand`), and a
//! fighter whose Move goes at a shut one opens it as a traveller does: the engine follower's probe
//! (`nav::follow::NpcDoorProbe`, docs/re/AI.md 7.3, the same path follower under a fight's movement as under a package's), the door's own
//! Activate, its key if it is locked, none for a race that "Can't Open Doors". Every opening is a server `door` fact.
//! **Shut behind** by `nav::follow::DoorsBehind`, whose "when" is observed on walkers, not decompiled: a STAND-IN here (whether a
//! fighting NPC shuts a door behind it is not known).
use crate::regiondoors::{Doors, Truth};
use sk_sim::input::InputKind;
use sk_sim::nav::follow::{probe_box, DoorsBehind, NpcDoorProbe};
use sk_sim::state::{flag, EntityId, State};
use std::collections::{BTreeMap, BTreeSet};

/// The door probe's own stream of the fighter's rolls (a rng stream no feature uses).
const DOOR_STREAM: u32 = 0x970;

static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// `SK_FIGHT_DOORS` (default on; 0: no door in an arena, as before).
pub fn fight_doors_on() -> bool {
    match ON.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r970, 12-23) default on; `0`: a fighting NPC stops at every door, open ones too
        _ => std::env::var("SK_FIGHT_DOORS").map_or(true, |v| v != "0"),
    }
}

/// (tests) force `fight_doors_on` (None: the environment's).
pub fn set_fight_doors(v: Option<bool>) {
    ON.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// One arena's doors and its fighters' probes.
#[derive(Default)]
pub struct FightDoors {
    pub doors: Doors,
    probes: BTreeMap<EntityId, NpcDoorProbe>,
    behind: DoorsBehind,
    no_doors: BTreeSet<EntityId>,
}

impl FightDoors {
    /// The truth of each door, and what the arena's NPCs (`who`: entity, form) can do with one: `holds(actor, key)`, `opens(actor)`.
    pub fn hand(&mut self, state: &mut State, who: &[(EntityId, u32)], truth: &dyn Fn(u32) -> Truth, holds: &dyn Fn(u32, u32) -> bool, opens: &dyn Fn(u32) -> bool) {
        if self.doors.is_empty() {
            return;
        }
        let keys: BTreeSet<u32> = state.ext.items.keys.values().copied().collect();
        for &(id, form) in who {
            for &key in &keys {
                let (want, have) = (holds(form, key), state.ext.items.count(id, key) > 0);
                if want && !have {
                    state.ext.items.add(id, key, 1);
                } else if have && !want {
                    if let Some(b) = state.ext.items.bags.get_mut(&id) {
                        b.remove(&key);
                    }
                }
            }
        }
        self.no_doors = who.iter().filter(|w| !opens(w.1)).map(|w| w.0).collect();
        self.doors.hand(state, truth);
    }

    /// The presses this decision's moves ask for: a shut door ahead opened, a door gone through shut again.
    pub fn presses(&mut self, state: &State, decided: &[InputKind]) -> Vec<InputKind> {
        if self.doors.is_empty() {
            return Vec::new();
        }
        self.probes.retain(|id, _| state.entities.contains_key(id));
        let half = probe_box(2.0 * sk_sim::phys::BODY_R, 2.0 * sk_sim::phys::BODY_R, sk_sim::phys::BODY_H, 1.0);
        let mut out = Vec::new();
        for k in decided {
            let &InputKind::Move { entity, fwd, strafe, yaw, .. } = k else { continue };
            let l = fwd.hypot(strafe);
            if l < 0.1 || self.no_doors.contains(&entity) || state.entities.get(&entity).is_none_or(|e| e.has(flag::DEAD)) {
                continue;
            }
            // the way the Move goes (sim.rs: forward (sin, cos), strafe to its right (cos, -sin))
            let (s, c) = (sk_sim::dmath::sin(yaw), sk_sim::dmath::cos(yaw));
            let heading = [(s * fwd + c * strafe) / l, (c * fwd - s * strafe) / l];
            let draw = sk_sim::rng::Rolls { seed: state.seed, entity, stream: DOOR_STREAM, tick: state.tick, n: 0 }.next_f32();
            if let Some(door) = self.probes.entry(entity).or_default().door_to_open(state, entity, heading, half, draw) {
                out.push(InputKind::Activate { entity, target: door });
            }
        }
        self.behind.tick(state, &mut out);
        out
    }
}
