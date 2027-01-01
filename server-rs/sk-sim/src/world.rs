//! The world the bodies move in: collision and queries. `Open` is the empty world (no collision; for unit tests and
//! the coarse sim). The Rapier world over a cell's exported collision lives in phys.rs.
//!
//! A World holds no state of its own that the hash doesn't cover: static colliders are fixed by the cell data (its
//! `identity` hash goes into the log header), and every kinematic body is re-placed from the sim state each tick
//! (`sync`). So rewinding the sim state rewinds the world.

use crate::state::{EntityId, State, Vec3};

/// A character move asked for ahead (`World::prefetch_moves`): `(id, pos, vel, ground, dt)`, `move_character`'s arguments.
pub type MoveReq = (EntityId, Vec3, Vec3, bool, f32);

pub trait World {
    /// A hash of the static world (the cell's colliders): a replay must use the same world.
    fn identity(&self) -> u64;
    /// Re-place every kinematic body from the state (entity ids ascending).
    fn sync(&mut self, _state: &State) {}
    /// Move a character's body by `vel * dt` with collision; `ground`: it was on the ground (the controller's state, its
    /// GROUNDED flag) before this move. Returns (new position, resulting velocity, on the ground after it).
    fn move_character(&mut self, id: EntityId, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Vec3, Vec3, bool);
    /// This tick's character moves, asked for ahead (after `sync`, before any entity is stepped): `(id, pos, vel, ground, dt)` as
    /// `move_character` would be called. A world may compute them now (in parallel) and answer `move_character` from them
    /// when its arguments are bit-identical; a request that turns out different is simply computed again. The default
    /// does nothing.
    fn prefetch_moves(&mut self, _reqs: &[MoveReq]) {}
    /// (r534) The characters a move held over a void since the last call (phys.rs `VOID_DEPTH`: a move whose end had no collision
    /// under it was refused), each once, with the place it was held at. A data hole the world's owner names and counts. The default:
    /// none.
    fn void_holds(&mut self) -> Vec<(EntityId, Vec3)> {
        Vec::new()
    }
    /// (r534) Is there collision within `depth` under `p` (from a little above it)? None: this world cannot say (no static collision).
    fn ground_within(&self, _p: Vec3, _depth: f32) -> Option<bool> {
        None
    }
    /// (r968) The height of the first collision surface down from `lift` over `p`, no deeper than `depth` under it. None: none there, or a
    /// world without static collision.
    fn floor_under(&self, _p: Vec3, _lift: f32, _depth: f32) -> Option<f32> {
        None
    }
    /// (r968) Does this world hold the place `p` (a world bounded to its loaded cells: is `p` in one)? A world with no bounds holds all.
    fn covers(&self, _p: Vec3) -> bool {
        true
    }
    /// (r489) The placed two-state activators (a portcullis, a gate) the server holds open, each with whether that is off its placed
    /// state. The bank's collision is each model's placed pose (a portcullis down): an open one stops blocking a line of sight and a
    /// projectile (the sight layer), and one held open against its placed state (placed shut, now open) stops blocking altogether, as a
    /// door with no swing data does while open. One open as placed keeps its character collision (a drawbridge placed open is a floor);
    /// the extracted data has no open pose (an activator's Open animation is not read). MQ101's KeepGate2 000B35AF, placed shut and
    /// opened at stage 268, held the keep's prisoners at the bars forever without this (leg 00k). The default: nothing to change.
    fn set_held_open(&mut self, _forms: &[(u32, bool)]) {}
    /// (r1125) The navmesh's ways down off a ledge (nav/drops.rs): only there may a walk step off deeper than phys.rs `DROP_LIMIT`.
    /// The default: nothing to change.
    fn set_drop_links(&mut self, _links: Vec<crate::nav::drops::DropLink>) {}
    /// True when nothing static blocks the segment a -> b.
    fn line_of_sight(&mut self, a: Vec3, b: Vec3) -> bool;
    /// The fraction along a -> b of the first static thing a projectile hits (the line-of-sight collision), None when
    /// clear. The default knows only clear or not, and says blocked at the end.
    fn ray_hit(&mut self, a: Vec3, b: Vec3) -> Option<f32> {
        if self.line_of_sight(a, b) {
            None
        } else {
            Some(1.0)
        }
    }
    /// The collision the navigation layer's close-point search probes (None: a world without collision).
    /// The distance from the reaching body, the segment `a`-`b`, to the collision of the placed reference `form` (a hinged door's panels),
    /// game units; None where this world has no collision for it. The activation reach test (docs/re/INTERACTION.md 12).
    fn door_distance(&self, _a: Vec3, _b: Vec3, _form: u32) -> Option<f32> {
        None
    }
    fn probe(&self) -> Option<&dyn crate::nav::probe::Probe> {
        None
    }
    /// A collider next to a body at `pos` changed with the last `sync` (a door opened or shut, a static was disabled or enabled): the body at
    /// rest there is woken and the controller runs for it, as Havok wakes what touches a body that was removed or added (a body whose floor
    /// went falls; one a wall was enabled inside is pushed out: CHARCTL.md penetrationRecoverySpeed). It keeps running while it moves.
    /// The default: nothing changes.
    fn wakes(&self, _pos: Vec3) -> bool {
        false
    }
    /// After every entity has moved: step the rigid bodies (loose items, ragdolls) and write them back.
    fn post_step(&mut self, _state: &mut State) {}
    /// Make actor `id` a ragdoll (its bones into `state.ext.ragdolls`, flag RAGDOLL) with the engine's push for `cause`
    /// (ragdoll_rules.rs). False where this world has no rigid-body physics (the Open world: no ragdolls), no skeleton
    /// for it, or, for a knock-down, the actor can't be knocked down.
    fn start_ragdoll(&mut self, _state: &mut State, _id: EntityId, _cause: &crate::ragdoll_rules::Cause) -> bool {
        false
    }
    /// An impulse on body `bone` of actor `id`'s ragdoll (Havok units, world axes: `lin` kg m/s, `ang` kg m^2/s;
    /// ragdoll_rules::apply_impulse), waking it if it rests. False where this world has no ragdolls or the actor has none.
    fn push_ragdoll_body(&mut self, _state: &mut State, _id: EntityId, _bone: usize, _lin: Vec3, _ang: Vec3) -> bool {
        false
    }
    /// Whether knocks and blows go through the impact model (impact.rs; false: the engine's pushes).
    fn impact_model(&self) -> bool {
        false
    }
    /// Actor `id`'s body mass (kg) for the impact model.
    fn actor_kg(&self, _state: &State, _id: EntityId) -> f32 {
        80.0
    }
    /// The gates this world carries (impact::gate bits; 0: none).
    fn gates(&self) -> u32 {
        0
    }
    /// Take the server's gates (its `ok`: a game's world carries the rules the server steps, so the identities match and
    /// the game predicts; round 10, sim-ragdoll-stagger's 0 hash checks). A world without gated rules ignores them.
    fn set_gates(&mut self, _gates: u32) {}
    /// A strike on standing (or already limp) actor `id`: impulse `j` (N s, world axes) at its body named `contact`
    /// (ragdoll body names: "Spine2", "L Calf", ...; "-" the centre of mass), `local` kept on that body. A standing
    /// NPC the impulse unbalances (impact::knocks_down) falls (a knock-down ragdoll); one it doesn't staggers
    /// (impact::rock, its feet stepped by the world); a ragdoll is pushed. Players never fall here (their body is
    /// their own game's): they get the stagger's numbers only.
    fn strike_actor(&mut self, _state: &mut State, _id: EntityId, _j: Vec3, _contact: &str, _local: f32) -> Struck {
        Struck::None
    }
}

/// What a strike did (World::strike_actor).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Struck {
    /// nothing (no world physics, no body, refused by the race's gate)
    None,
    /// it fell (a knock-down ragdoll started), or a ragdoll already down was pushed
    Down,
    /// it stayed up: the stagger, and the struck body's index (255: none)
    Rock(crate::impact::Rock, u8),
}

/// No collision: bodies go where they're pushed and stay on their own height.
pub struct Open;

impl World for Open {
    fn identity(&self) -> u64 {
        0
    }
    fn move_character(&mut self, _id: EntityId, pos: Vec3, vel: Vec3, _ground: bool, dt: f32) -> (Vec3, Vec3, bool) {
        (pos.add(vel.scale(dt)), vel, true)
    }
    fn line_of_sight(&mut self, _a: Vec3, _b: Vec3) -> bool {
        true
    }
}
