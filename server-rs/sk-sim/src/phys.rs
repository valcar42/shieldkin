//! Model physics on one cell (replication.md §1b): Rapier with enhanced-determinism over the cell's exported
//! collision. Characters move with Rapier's KinematicCharacterController (body.py's capsule: radius 22, height 128,
//! step 34, slopes 45 degrees, snap 30, gravity 690, measured against the game by body_parity.py); line of sight is a
//! ray against the LOS layers; loose items (flag DYNAMIC) are rigid bodies stepped once per tick.
//!
//! Purity (what makes rewinds exact): the static world never changes after `new`. Each tick's dynamic step clones the
//! statics-only world, inserts that tick's bodies from the sim state in id order, steps once and writes the result
//! back, then drops the copy. So the physics result is a function of (cell, state) alone, never of the history of
//! inserts and removals, and the sim state stays the only thing to hash, snapshot and rewind.
//! Its price: no warm-starting between ticks (stacks are a little softer).
//!
//! Ragdolls take the same path (the ragdoll step's decision, 2026-11-03): every bone's body is sim state
//! (`State::ragdolls`, metres), and each tick inserts the awake ragdolls' bodies and joints after the items, steps once
//! and writes the bodies back. No Rapier sets in the snapshot, no hidden solver state: the joints are rebuilt each tick
//! (their warm start is lost, so ragdolls run 16 solver iterations: ragdoll::tune). A ragdoll whose bones all stay
//! below the rest speeds for half a second rests: frozen in the state, not stepped, costing nothing, until something
//! moving (an item, a character, another ragdoll) reaches its box. The cell's statics are the shared cache's
//! (`Statics`, built once per cell): ragdolls take the colliders near them from it like items do, never a clone.

use crate::npz::CellCollision;
use crate::ragdoll::Skeletons;
use crate::ragdoll_rules::{self, Cause};
use crate::state::{flag, Bone, EntityId, Kind, State, Vec3};
use crate::world::World;
use crate::charproxy::{self, CdPoint, Collision, Support, PROXY};
use rapier3d::math::{Pose, Rotation, Vector};
use rapier3d::prelude::*;
use std::collections::BTreeMap;

/// Game units per Havok metre (tools/nav/geometry.py HAVOK).
pub const UNITS_PER_M: f32 = 69.991_24;
/// body.py
pub const BODY_R: f32 = 22.0;
pub const BODY_H: f32 = 128.0;
pub const STEP: f32 = 34.0;
pub const SNAP: f32 = 30.0;
pub const GRAVITY: f32 = 690.0;
pub const MAX_SLOPE_DEG: f32 = 45.0;
/// a loose item's box until each item's own bhk shape is imported (half extents, game units)
pub const ITEM_HALF: [f32; 3] = [12.0, 12.0, 20.0];
/// A rolling prop's angular damping (1/s; ours: a barrel on flagstones rolls ~10 m from 3 m/s)
pub const PROP_ROLL_DAMPING: f32 = 0.5;
/// A ragdoll rests when every bone is slower than these (metres per second, radians per second) for REST_TICKS ticks.
/// Our model's thresholds (Rapier's own sleep needs history the per-tick world doesn't keep), not the engine's.
pub const REST_LIN: f32 = 0.1;
pub const REST_ANG: f32 = 1.5;
pub const REST_TICKS: u16 = 27;
/// A ragdoll still moving after this long is put to rest where it is (a bounded cost; nothing in the tests gets near it).
pub const MAX_AWAKE_TICKS: u64 = 20 * 54;
/// ... or when, over JITTER_WINDOW ticks, its bones' centroid moves less than JITTER_TRAVEL (metres) and no bone is as
/// fast as JITTER_LIN (metres per second): a ragdoll buzzing in place against a wall or a table's edge (the per-tick
/// world has no contact warm start to settle it, measured in the inn) rests where it is.
pub const JITTER_WINDOW: u64 = 54;
pub const JITTER_TRAVEL: f32 = 0.03;
pub const JITTER_LIN: f32 = 1.0;
/// Rapier steps per tick while a ragdoll is awake (phys.rs post_step). 4 (was 2, 2026-11-21): under a dragon's tail
/// (9 m/s) a 2-substep tick let the joints part up to 15 cm (the gauntlet's limb stretch: 19 cases; 4 leaves 2). 3 left
/// 3, but a corpse with a tossed item on it then never rested (ragdoll_sim). An awake ragdoll's step costs 2x what it
/// did (a resting one costs nothing).
pub const RAGDOLL_SUBSTEPS: usize = 4;

/// The least time a knocked-down man lies before he gets up (ours, round 7; the impact model's, off with
/// --sim-engine-push): `DOWN_BASE_S` + `DOWN_PER_MS` x the blow's change in his centre's speed, within `DOWN_MIN_S`..
/// `DOWN_MAX_S`. The engine's rule alone (up the moment the head and the first body are still) had him up 0.85-1.3 s
/// after a PushActorAway 5 that threw him 2 m (review-ragdoll-knock, 8523ff97), which read as weightless. Now a shield
/// bash (dv 1.45 m/s) keeps him down 1.7 s, PushActorAway 5 or a troll (3.7-3.8) 2.7 s, a giant's club (6.5) 3.9 s,
/// PushActorAway 15 the cap, 5 s. A floor only: a man still rolling or sliding gets up later, as before.
pub const DOWN_BASE_S: f32 = 1.0;
pub const DOWN_PER_MS: f32 = 0.45;
pub const DOWN_MIN_S: f32 = 1.5;
pub const DOWN_MAX_S: f32 = 5.0;

pub fn min_down_secs(dv: f32) -> f32 {
    (DOWN_BASE_S + DOWN_PER_MS * dv.max(0.0)).clamp(DOWN_MIN_S, DOWN_MAX_S)
}

/// The floor in ticks for a body whose bones carry the blow's velocities now (the mass-weighted centre's speed).
fn down_min_ticks(def: &crate::ragdoll::RagdollDef, bones: &[crate::state::Bone]) -> u16 {
    let (mut kg, mut v) = (0.0f64, [0.0f64; 3]);
    for (d, b) in def.bodies.iter().zip(bones) {
        kg += d.mass;
        for k in 0..3 {
            v[k] += d.mass * b.vel[k] as f64;
        }
    }
    if kg <= 0.0 {
        return 0;
    }
    // (bones are in metres: m/s)
    let dv = crate::dmath::sqrt(((v[0] * v[0] + v[1] * v[1] + v[2] * v[2]) / (kg * kg)) as f32);
    (min_down_secs(dv) / crate::sim::DT).round() as u16
}
/// A loose item slower than these (units per second, radians per second) before and after its step holds still: the
/// bounds an item stops counting as a mover at (ragdolls_to_step). Round 5.
pub const ITEM_CALM_LIN: f32 = 1.0;
pub const ITEM_CALM_ANG: f32 = 0.1;
/// a loose item's corner from its centre (units: ITEM_HALF's diagonal)
pub const ITEM_REACH: f32 = 26.0;
/// How far around a resting ragdoll's bones something moving wakes it (metres).
pub const WAKE_MARGIN: f32 = 0.3;
/// An actor wakes a resting ragdoll only when it moved at least this far in the tick (game units; ~0.4 m/s): a player
/// standing over a corpse at their feet (a kill by the impact model drops it where it stood) sways in VR without
/// re-waking it forever (ours).
pub const WAKE_MOVE: f32 = 0.5;
/// A character's capsule wakes a resting ragdoll when it comes within this of one of its bodies (metres, plus the
/// capsule's own move this tick): real contact, not a box near it (ours).
pub const WAKE_CONTACT: f32 = 0.02;

/// The flat floor at z = 0 (a box 100 m across) for the drop tests and the golden ragdoll line.
pub fn floor_collider() -> Collider {
    ColliderBuilder::cuboid(50.0, 50.0, 1.0).translation(Vector::new(0.0, 0.0, -1.0)).collision_groups(InteractionGroups::new(membership(layer::STATIC), Group::ALL, InteractionTestMode::And)).friction(0.7).build()
}
/// The flat floor's identity (an arbitrary constant: no cell file behind it)
pub const FLAT_IDENTITY: u64 = 0xF1A7_F100_0000_0001;

/// Havok layers (SKYL): which block characters and which block sight.
pub mod layer {
    pub const STATIC: u8 = 1;
    pub const ANIMSTATIC: u8 = 2;
    pub const TRANSPARENT: u8 = 3;
    pub const CLUTTER: u8 = 4;
    pub const TREES: u8 = 9;
    pub const PROPS: u8 = 10;
    pub const TRIGGER: u8 = 12;
    pub const TERRAIN: u8 = 13;
    pub const NONCOLLIDABLE: u8 = 15;
    pub const INVISIBLE_WALL: u8 = 27;
    /// a character's capsule is stopped by these (clutter is pushed in the game, so it doesn't block here)
    pub fn blocks_char(l: u8) -> bool {
        matches!(l, STATIC | ANIMSTATIC | TRANSPARENT | TREES | PROPS | TERRAIN | INVISIBLE_WALL)
    }
    /// the game's LOS layer collides with these
    pub fn blocks_sight(l: u8) -> bool {
        matches!(l, STATIC | ANIMSTATIC | TREES | PROPS | TERRAIN)
    }
    /// loose items land on everything solid
    pub fn blocks_items(l: u8) -> bool {
        blocks_char(l) || l == CLUTTER
    }
}

pub const G_CHAR: Group = Group::GROUP_1;
pub const G_SIGHT: Group = Group::GROUP_2;
pub const G_ITEMS: Group = Group::GROUP_3;
pub const G_DYN: Group = Group::GROUP_4;
pub const G_MOVER: Group = Group::GROUP_5;

/// Which of the sim's collision groups a Havok layer's shapes belong to (empty: not simulated).
pub fn membership(l: u8) -> Group {
    let mut mem = Group::empty();
    if layer::blocks_char(l) {
        mem |= G_CHAR;
    }
    if layer::blocks_sight(l) {
        mem |= G_SIGHT;
    }
    if layer::blocks_items(l) {
        mem |= G_ITEMS;
    }
    mem
}

fn m(v: Vec3) -> Vector {
    Vector::new(v.x / UNITS_PER_M, v.y / UNITS_PER_M, v.z / UNITS_PER_M)
}
fn u(v: Vector) -> Vec3 {
    Vec3::new(v.x * UNITS_PER_M, v.y * UNITS_PER_M, v.z * UNITS_PER_M)
}

/// What the statics cache is keyed by: the content hash of the collision a world is made of. Not a world's identity (below): that one also
/// says what else was installed (ragdoll skeletons ...), and a lookup with it would find nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CollisionKey(pub u64);

/// What logs, replays and SIM_HASH checks call a world: never a cache key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldIdentity(pub u64);

/// Why a world could not be made. A world is never silently empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldError {
    /// no statics are cached under this key (they were never built here, or have been evicted): build them from the collision
    CacheMiss(CollisionKey),
    /// the collision has no colliders at all
    Empty(CollisionKey),
}

/// A cell's static world, built once per collision file and shared (immutable) by every CellWorld in the process: the
/// server's region, each predictor, every model-gym run. Immutable, so sharing it can't change a result.
pub struct Statics {
    pw: PhysicsWorld,
    /// every static collider with its world AABB (metres), in insertion order: each tick's rigid-body world takes the
    /// ones near the moving bodies, in this order
    aabbs: Vec<(ColliderHandle, Vector, Vector)>,
    pub colliders: usize,
    pub triangles: usize,
    /// REFR form id -> the `user_data` its colliders carry: a hinged door's panels (a door without a swing stops blocking while open)
    door_user: BTreeMap<u32, u128>,
    /// REFR form id -> the swing of a hinged door that has an animation, and the handles of its panels (closed pose here; a CellWorld
    /// whose door is open moves its own copy of them)
    swing: BTreeMap<u32, Swing>,
    /// collider (by its raw handle) -> per triangle of its mesh, whether the triangle's material is a stairs material (the
    /// character controller's step test: CHARCTL.md); only meshes with stairs are listed
    stairs: BTreeMap<(u32, u32), Vec<bool>>,
}

/// The Havok material ids of the MATT records flagged "Stair Material" (Skyrim.esm: MaterialStairsStone, StairsWood,
/// StairsSnow, StairsBrokenStone, StoneAsStairs, WoodAsStairs; GlassStairs has no Havok id in the cell caches).
pub const STAIRS_MATERIALS: [u32; 6] = [899_511_101, 1_461_712_277, 1_560_365_355, 2_892_392_795, 1_886_078_335, 1_803_571_212];

#[derive(Clone)]
struct Swing {
    anim: crate::nif::DoorAnim,
    /// the hinge, game units
    hinge: [f32; 2],
    panels: Vec<ColliderHandle>,
}

/// Which static colliders block this tick: everything, except the panels of a door with no swing data that is open. `cur` is sorted by the
/// door's `user_data`; the entry's presence means "open, gone".
fn door_pass(cur: &[u128], ud: u128) -> bool {
    ud == 0 || cur.binary_search(&ud).is_err()
}

/// A rotation of `angle` about the vertical axis through (hx, hy) game units, as a pose in metres: what an open door's panels are turned by.
fn turn_pose(angle: f32, hx: f32, hy: f32) -> Pose {
    let (s, c) = crate::dmath::sin_cos(angle * 0.5);
    let rot = Rotation::from_xyzw(0.0, 0.0, s, c);
    let h = Vector::new(hx / UNITS_PER_M, hy / UNITS_PER_M, 0.0);
    Pose::from_parts(h - rot * h, rot)
}

impl Statics {
    /// Insert the colliders in order, build the broad phase once, note each collider's AABB.
    fn build(cols: Vec<Collider>, triangles: usize, stairs: Vec<Option<Vec<bool>>>) -> Statics {
        let _w = crate::worklog::span("statics built", String::new); // (r990: a measure)
        crate::worklog::work(triangles as u64);
        let mut pw = PhysicsWorld::new();
        pw.gravity = Vector::new(0.0, 0.0, -GRAVITY / UNITS_PER_M);
        pw.integration_parameters.dt = crate::sim::DT;
        let colliders = cols.len();
        let mut stairs_by = BTreeMap::new();
        for (k, c) in cols.into_iter().enumerate() {
            let h = pw.insert_collider(c, None);
            if let Some(Some(st)) = stairs.get(k) {
                stairs_by.insert(h.into_raw_parts(), st.clone());
            }
        }
        pw.step();
        let aabbs = pw
            .colliders
            .iter()
            .map(|(h, c)| {
                let b = c.compute_aabb();
                (h, b.mins, b.maxs)
            })
            .collect();
        Statics { pw, aabbs, colliders, triangles, door_user: BTreeMap::new(), swing: BTreeMap::new(), stairs: stairs_by }
    }
}

/// The statics built so far, by identity, at most `STATICS_KEPT` of them (the least recently used goes first): a streaming server builds
/// many worlds over its life and a world is large. A world dropped from here is rebuilt identically on demand.
const STATICS_KEPT: usize = 12;

#[derive(Default)]
struct StaticsCache {
    map: BTreeMap<u64, (std::sync::Arc<Statics>, u64)>,
    tick: u64,
}

fn statics_cache() -> &'static std::sync::Mutex<StaticsCache> {
    static C: std::sync::OnceLock<std::sync::Mutex<StaticsCache>> = std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(StaticsCache::default()))
}

fn cache_get(identity: u64) -> Option<std::sync::Arc<Statics>> {
    let mut c = statics_cache().lock().unwrap();
    c.tick += 1;
    let t = c.tick;
    c.map.get_mut(&identity).map(|e| {
        e.1 = t;
        e.0.clone()
    })
}

fn cache_put(identity: u64, s: std::sync::Arc<Statics>) -> std::sync::Arc<Statics> {
    let mut c = statics_cache().lock().unwrap();
    c.tick += 1;
    let t = c.tick;
    let kept = c.map.entry(identity).or_insert((s, t)).0.clone();
    while c.map.len() > STATICS_KEPT {
        let old = c.map.iter().min_by_key(|(k, v)| (v.1, **k)).map(|(k, _)| *k).unwrap();
        c.map.remove(&old);
    }
    kept
}

/// (r763, tests) Forget every statics kept: the next world of any collision is built from its triangles again, as in a new process (a
/// test that compares one build's cost in two arms of one process starts each arm cold with this). The server never calls it.
pub fn forget_statics() {
    statics_cache().lock().unwrap().map.clear();
}

pub struct CellWorld {
    /// the impact model (impact.rs: PushActorAway level and by mass, strikes by strength and mass); false: the
    /// engine's KnockExplosion as decompiled (every body's velocity +partMult x force from the pusher's feet). A server
    /// flag's emergency off switch (--sim-engine-push); default on
    pub impact_model: bool,
    // Only worlds driven by explicit player jump input opt in. Server simulation keeps its existing support rule.
    player_jumps: bool,
    /// impact::gate bits (server flags, default 0): combat strikes, rolling props, grips
    pub gates: u32,
    identity: u64,
    statics: std::sync::Arc<Statics>,
    /// the skeletons its ragdolls are built from, and the races (mass, flags, skeleton) (both part of its identity)
    skeletons: std::sync::Arc<Skeletons>,
    races: std::sync::Arc<crate::races::Races>,
    /// clip lengths (anims.txt): the get-up's (part of its identity too)
    anims: std::sync::Arc<crate::races::Anims>,
    /// the character controller's shape (bhkCharControllerShape, the proxy's hull: `proxy_hull`)
    hull: SharedShape,
    /// this tick's moves computed ahead in parallel (`prefetch_moves`): id -> (pos, vel, dt bits, result); cleared by `sync`
    pre: BTreeMap<EntityId, ([u32; 8], Moved, bool)>,
    /// (r534) the characters held over a void (`VOID_DEPTH`), each once: the held set and the ones not yet asked for (`void_holds`)
    void_held: std::collections::BTreeSet<EntityId>,
    /// (r945) this tick's NPCs, moved by an NPC's contact rules (`charproxy::npc_controller_on`; empty with it off)
    npcs: std::collections::BTreeSet<EntityId>,
    void_news: Vec<(EntityId, Vec3)>,
    capsule: SharedShape,
    /// the capsule centre above the feet (game units)
    centre: f32,
    /// characters' positions at the start of this tick (sync), to sweep their kinematic bodies through the step
    start: BTreeMap<EntityId, Vec3>,
    /// `user_data` of the open doors that have no swing data (`sync`), sorted: their panels do not block
    open: Vec<u128>,
    /// (r489, `World::set_sight_open`) `REACH_MARK | form` of the two-state activators the server holds open (a raised portcullis), sorted:
    /// they do not block a line of sight or a projectile (the sight layer only: their character collision stays, see `set_sight_open`)
    sight_open: Vec<u128>,
    /// (r489) of those, the ones held open against their placed state (placed shut): `sync` adds them to `open`, so nothing collides with them
    held_open: Vec<u128>,
    /// the boxes (metres, grown by the hull's reach) of the colliders whose blocking changed with the last sync: bodies at rest inside one wake (World::wakes)
    wake: Vec<(Vector, Vector)>,
    /// a private copy of the statics with the swinging doors' panels moved to their current angle; None while every door is closed
    own: Option<PhysicsWorld>,
    /// the angle each swinging door's panels are at in `own` (radians from closed)
    door_angle: BTreeMap<u32, f32>,
    /// `own` was updated in place and its broad phase is looser than a fresh build's: rebuild it once the doors stop moving
    own_loose: bool,
    /// An exterior world's loaded cells, `(x, y)` on the cell grid: nothing walks into a cell that is not in it (`hold`). None for interiors and for worlds that are not cell-based.
    extent: Option<std::sync::Arc<std::collections::BTreeSet<(i32, i32)>>>,
    /// (r630) The navmesh's floor where this world's collision has none (`with_nav_floor`); None: the collision's rule alone
    nav_floor: Option<std::sync::Arc<NavFloor>>,
    /// (r1125) where a walk may step off deeper than `DROP_LIMIT` (`World::set_drop_links`); empty: nowhere
    drop_links: Vec<crate::nav::drops::DropLink>,
    /// (r815, 12-17, `SK_STUCK_MOVE_MEMO`) bumped by `sync` whenever what a character move collides with changed (a door panel's swing, a
    /// door or a held-open activator opened or shut, a disabled static): a move remembered under an older count is not reused
    coll_rev: u64,
    /// (r815) each body's last computed move: its inputs (`move_key`), `coll_rev` then, the result and its void hold
    memo: BTreeMap<EntityId, ([u32; 8], u64, Moved, bool)>,
    pub colliders: usize,
    pub triangles: usize,
}

thread_local! {
    /// (r763) How many collision worlds the calling thread has made (`from_statics`: every way to one, its statics new or shared) and given a navmesh floor (`with_nav_floor`).
    static MADE_HERE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// (r763) The collision worlds the calling thread has made and the navmesh floors it has worked out, counted since its start (a test's
/// measure of whose work a build is: the server's tick thread makes none of a region built off it; nothing reads it to decide).
pub fn worlds_made_here() -> (u64, u64) {
    MADE_HERE.with(|c| c.get())
}

thread_local! {
    /// (r763) How many times the calling thread has waited for a build that was not done (`join_build`).
    static WAITED_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// (r763) The calling thread's blocking waits on a build, counted since its start: each `join_build` of a job that had not finished (a
/// test's measure, as `worlds_made_here`: the server's tick thread takes a build only once it is done, so it reads 0 there; nothing reads
/// it to decide).
pub fn build_waits_here() -> u64 {
    WAITED_HERE.with(|c| c.get())
}

/// (r763) `job.join()`, counted in `build_waits_here` when the job has not finished (the caller will block on it). The interior and
/// exterior regions' passes and the stream's update take their builds through this (interiors.rs, worldstream.rs).
pub fn join_build<T>(job: std::thread::JoinHandle<T>) -> std::thread::Result<T> {
    if !job.is_finished() {
        WAITED_HERE.with(|c| c.set(c.get() + 1));
    }
    job.join()
}

impl CellWorld {
    /// The cell's world; its statics are built on the first call for this collision and shared after.
    pub fn new(cell: &CellCollision) -> CellWorld {
        let identity = cell.identity();
        if let Some(s) = cache_get(identity) {
            return Self::from_statics(identity, s);
        }
        // one trimesh per (reference, membership), inserted in ascending (ref, membership) order
        let mut groups: BTreeMap<(i32, u32), Vec<[[f32; 3]; 3]>> = BTreeMap::new();
        let mut group_stairs: BTreeMap<(i32, u32), Vec<bool>> = BTreeMap::new();
        for (k, ((t, &l), &r)) in cell.tris.iter().zip(&cell.layer).zip(&cell.refidx).enumerate() {
            let mem = membership(l);
            if mem.is_empty() {
                continue;
            }
            groups.entry((r, mem.bits())).or_default().push(*t);
            group_stairs.entry((r, mem.bits())).or_default().push(cell.material.get(k).is_some_and(|m| STAIRS_MATERIALS.contains(m)));
        }
        let mut triangles = 0;
        let mut cols = Vec::new();
        let mut stairs: Vec<Option<Vec<bool>>> = Vec::new();
        for ((r, bits), tris) in &groups {
            let mut verts = Vec::with_capacity(tris.len() * 3);
            let mut idx = Vec::with_capacity(tris.len());
            for t in tris {
                let base = verts.len() as u32;
                for v in t {
                    verts.push(Vector::new(v[0] / UNITS_PER_M, v[1] / UNITS_PER_M, v[2] / UNITS_PER_M));
                }
                idx.push([base, base + 1, base + 2]);
            }
            let Ok(b) = ColliderBuilder::trimesh_with_flags(verts, idx, TriMeshFlags::MERGE_DUPLICATE_VERTICES | TriMeshFlags::DELETE_DEGENERATE_TRIANGLES) else { continue };
            let groups = InteractionGroups::new(Group::from_bits_truncate(*bits), Group::ALL, InteractionTestMode::And);
            let col = b.collision_groups(groups).friction(0.7).user_data(if *r >= 0 { (*r + 1) as u128 } else { 0 }).build();
            stairs.push(mesh_stairs(&col, tris, &group_stairs[&(*r, *bits)]));
            cols.push(col);
            triangles += tris.len();
        }
        // a hinged door with an animation: its panels turn about the hinge when it opens (CellWorld::sync)
        let mut swing: BTreeMap<u32, Swing> = BTreeMap::new();
        for (&form, &r) in &cell.door_refs {
            if let Some(sw) = cell.door_swing.get(&r) {
                swing.insert(form, Swing { anim: sw.anim.clone(), hinge: sw.hinge, panels: Vec::new() });
            }
        }
        let door_user: BTreeMap<u32, u128> = cell.door_refs.iter().map(|(f, r)| (*f, (*r + 1) as u128)).collect();
        Self::from_colliders_doors(identity, cols, triangles, door_user, swing, stairs)
    }

    /// A cell from ready-made static colliders (the importer's primitives: colimport.rs), inserted in the given order.
    /// `triangles` is only reported in the `triangles` field. Shared by identity like `new` (the first build wins).
    pub fn from_colliders(identity: u64, cols: Vec<Collider>, triangles: usize) -> CellWorld {
        Self::from_colliders_doors(identity, cols, triangles, BTreeMap::new(), BTreeMap::new(), Vec::new())
    }

    /// A world over ready colliders whose hinged doors carry `user_data = form` (cellworld.rs): `doors` lists each door form with its swing
    /// (animation and hinge; None: it stops blocking while open). `key` is the collision's content hash; no colliders is an error.
    pub(crate) fn build_keyed(key: CollisionKey, cols: Vec<Collider>, triangles: usize, doors: &[(u32, Option<(crate::nif::DoorAnim, [f32; 2])>)], stairs: Vec<Option<Vec<bool>>>) -> Result<CellWorld, WorldError> {
        if cols.is_empty() {
            return Err(WorldError::Empty(key));
        }
        let door_user: BTreeMap<u32, u128> = doors.iter().map(|(f, _)| (*f, *f as u128)).collect();
        let swing: BTreeMap<u32, Swing> = doors.iter().filter_map(|(f, a)| a.as_ref().map(|(anim, hinge)| (*f, Swing { anim: anim.clone(), hinge: *hinge, panels: Vec::new() }))).collect();
        Ok(Self::from_colliders_doors(key.0, cols, triangles, door_user, swing, stairs))
    }

    /// The world of statics built earlier under this key; a miss is an error, never an empty world.
    pub fn cached(key: CollisionKey) -> Result<CellWorld, WorldError> {
        cache_get(key.0).map(|s| Self::from_statics(key.0, s)).ok_or(WorldError::CacheMiss(key))
    }

    fn from_colliders_doors(identity: u64, cols: Vec<Collider>, triangles: usize, door_user: BTreeMap<u32, u128>, swing: BTreeMap<u32, Swing>, stairs: Vec<Option<Vec<bool>>>) -> CellWorld {
        let cached = cache_get(identity);
        let statics = match cached {
            Some(s) => s,
            None => {
                let mut st = Statics::build(cols, triangles, stairs);
                st.door_user = door_user;
                st.swing = swing;
                // the handles of each swinging door's panels
                let ud_form: BTreeMap<u128, u32> = st.door_user.iter().filter(|(f, _)| st.swing.contains_key(f)).map(|(f, u)| (*u, *f)).collect();
                let found: Vec<(u32, ColliderHandle)> = st.pw.colliders.iter().filter_map(|(h, c)| ud_form.get(&c.user_data).map(|f| (*f, h))).collect();
                for (f, h) in found {
                    st.swing.get_mut(&f).unwrap().panels.push(h);
                }
                let s = std::sync::Arc::new(st);
                cache_put(identity, s)
            }
        };
        Self::from_statics(identity, statics)
    }

    fn from_statics(identity: u64, statics: std::sync::Arc<Statics>) -> CellWorld {
        MADE_HERE.with(|c| c.set((c.get().0 + 1, c.get().1)));
        let half = (BODY_H - 2.0 * BODY_R) * 0.5;
        let (colliders, triangles) = (statics.colliders, statics.triangles);
        CellWorld { identity, statics, player_jumps: false, skeletons: Skeletons::installed(), races: crate::races::Races::installed(), anims: crate::races::Anims::installed(), hull: proxy_hull(), pre: BTreeMap::new(), void_held: Default::default(), npcs: Default::default(), void_news: Vec::new(), capsule: SharedShape::capsule_z(half / UNITS_PER_M, BODY_R / UNITS_PER_M), centre: half + BODY_R, start: BTreeMap::new(), open: Vec::new(), sight_open: Vec::new(), held_open: Vec::new(), wake: Vec::new(), own: None, door_angle: BTreeMap::new(), own_loose: false, extent: None, nav_floor: None, drop_links: Vec::new(), coll_rev: 0, memo: BTreeMap::new(), colliders, triangles, impact_model: crate::impact::model_on(), gates: crate::impact::gates() }
    }

    /// The key the statics are cached under (never a world's identity: that mixes in what else is installed).
    pub fn collision_key(&self) -> CollisionKey {
        CollisionKey(self.identity)
    }

    /// What logs and hash checks call this world.
    pub fn world_identity(&self) -> WorldIdentity {
        WorldIdentity(crate::world::World::identity(self))
    }

    /// The world queries run against: the private copy while a door is open, else the shared statics.
    fn pw(&self) -> &PhysicsWorld {
        self.own.as_ref().unwrap_or(&self.statics.pw)
    }

    /// The flat floor (shared like any cell's statics).
    pub fn flat() -> CellWorld {
        Self::from_colliders(FLAT_IDENTITY, vec![floor_collider()], 0)
    }

    /// The knock-down push of `cause` on `bones` (a ragdoll of `def`, its feet at `feet_z` metres): a Knock by the
    /// impact model (level, by mass) or the engine's KnockExplosion; an Impact as given.
    fn knock_push(&self, def: &crate::ragdoll::RagdollDef, bones: &mut [Bone], parts: &[u8], feet_z: f32, cause: &Cause) {
        match *cause {
            // (an area knock from the target's own spot, a giant's slam: the engine's push, up from its feet; the
            // model has no attacker for it yet: docs/design/ragdoll.md "Gauntlet", what remains)
            Cause::Knock { from, magnitude } if self.impact_model && {
                let root = &bones[def.root()];
                let h = ragdoll_rules::HAVOK_SCALE;
                let (dx, dy) = (from.x * h - root.pos[0], from.y * h - root.pos[1]);
                dx * dx + dy * dy >= 0.3 * 0.3
            } => {
                let h = ragdoll_rules::HAVOK_SCALE;
                crate::impact::push_away(def, bones, parts, [from.x * h, from.y * h, from.z * h], feet_z, magnitude)
            }
            Cause::Knock { .. } => ragdoll_rules::knock_push(bones, parts, cause),
            Cause::Impact { j, body, local } => {
                // (its upward part capped: impact::launch_capped, round 7)
                let kg: f64 = def.bodies.iter().map(|b| b.mass).sum();
                let j = if self.impact_model { crate::impact::launch_capped([j.x as f64, j.y as f64, j.z as f64], kg) } else { [j.x as f64, j.y as f64, j.z as f64] };
                crate::impact::apply(def, bones, body.map(|b| b as usize), j, local);
            }
            Cause::Death { .. } => {}
        }
    }

    /// An actor's body mass (kg, impact.rs): its race's skeleton's bodies summed when that skeleton is here (never the
    /// human's stand-in for another race's), else impact::side_mass_kg by the race; 80 for an actor with no race.
    pub fn actor_kg(&self, state: &State, id: EntityId) -> f32 {
        let Some(race) = state.ext.races.get(&id).and_then(|r| self.races.get(*r)) else { return 80.0 };
        let sid = crate::ragdoll::skel_id(&race.skel);
        match self.skeletons.get(sid) {
            // (the actor's scale: its ragdoll's mass follows it, ragdoll::MASS_SCALE_POW)
            Some(sk) if !race.skel.is_empty() => sk.def_at(state.ext.races.scale(id)).bodies.iter().map(|b| b.mass as f32).sum(),
            _ => crate::impact::side_mass_kg(&race.edid, race.mass),
        }
    }

    /// The killing blow under the impact model (impact::death_strike): a strike by mass, not the engine's uncapped push.
    fn death_strike(def: &crate::ragdoll::RagdollDef, bones: &mut [Bone], cause: &Cause) {
        let Cause::Death { hit_pos, hit_dir, damage, mult, ranged, .. } = *cause else { return };
        let h = ragdoll_rules::HAVOK_SCALE;
        let (j, body, local) = crate::impact::death_strike(def, bones, [hit_pos.x * h, hit_pos.y * h, hit_pos.z * h], hit_dir, damage, mult, ranged);
        crate::impact::apply(def, bones, body, j, local);
    }

    /// (r630) The navmesh's floor under this world: `tris`, the navmesh triangles of its cells (the engine bakes a navmesh on the
    /// game's real floor, so a triangle is evidence of a floor). Kept: the ones where this world's collision has no surface near the
    /// triangle's height (`NavFloor::build`), the stale-export holes; a cell whose collision agrees with its navmesh keeps none and
    /// is unchanged (its identity too). Where one is kept, a character's ground is the navmesh's height (`move_checked`,
    /// `ground_within`), never a fall through it.
    pub fn with_nav_floor(mut self, tris: &[[[f32; 3]; 3]]) -> CellWorld {
        MADE_HERE.with(|c| c.set((c.get().0, c.get().1 + 1)));
        let f = NavFloor::build(tris, |x, y, h| self.collision_near(x, y, h));
        self.nav_floor = (!f.tris.is_empty()).then(|| std::sync::Arc::new(f));
        self
    }

    /// (r630) How many navmesh triangles stand in for missing collision (0: none, the collision's rule alone).
    pub fn nav_floor_tris(&self) -> usize {
        self.nav_floor.as_ref().map_or(0, |f| f.tris.len())
    }

    /// (r630) Has the collision a surface at (x, y) near the height `h` (from `VOID_LIFT` over it to `NAV_FLOOR_REACH` under it)?
    fn collision_near(&self, x: f32, y: f32, h: f32) -> bool {
        self.ground_z(x, y, h + VOID_LIFT).is_some_and(|z| z >= h - NAV_FLOOR_REACH)
    }

    /// (r630) The navmesh's floor under (x, y) at or below `top` where the collision has none near it: the highest such height.
    pub fn nav_floor_at(&self, x: f32, y: f32, top: f32) -> Option<f32> {
        let h = self.nav_floor.as_ref()?.height(x, y, top)?;
        (!self.collision_near(x, y, h)).then_some(h)
    }

    /// The same cell with these gates (impact::gate bits; tests, the gauntlet).
    pub fn with_gates(mut self, gates: u32) -> CellWorld {
        self.gates = gates;
        self
    }

    /// The same cell pushing as the engine does (KnockExplosion, no impact model): tests timed on the engine's push.
    pub fn with_engine_push(mut self) -> CellWorld {
        self.impact_model = false;
        self
    }

    /// The same cell with other skeletons (tests; the golden ragdoll line uses only the synthetic human).
    pub fn with_skeletons(mut self, s: std::sync::Arc<Skeletons>) -> CellWorld {
        self.skeletons = s;
        self
    }

    /// The same cell with another race table and no clip table (tests; the golden ragdoll line uses neither).
    pub fn with_races(mut self, r: std::sync::Arc<crate::races::Races>) -> CellWorld {
        self.races = r;
        self.anims = std::sync::Arc::new(crate::races::Anims::default());
        self
    }

    /// The same cell with another clip table (tests).
    pub fn with_anims(mut self, a: std::sync::Arc<crate::races::Anims>) -> CellWorld {
        self.anims = a;
        self
    }

    pub fn skeletons(&self) -> &Skeletons {
        &self.skeletons
    }

    /// The cell's static colliders. Shared and immutable.
    pub fn statics(&self) -> &PhysicsWorld {
        &self.statics.pw
    }

    /// Is there a static (the character layer: walls, tables, the floor) on the segment from `a` to `b` (units)?
    pub fn solid_between(&self, a: Vec3, b: Vec3) -> bool {
        let d = b.sub(a);
        let len = d.len();
        if len <= 1e-3 {
            return false;
        }
        let ray = Ray::new(m(a), Vector::new(d.x / len, d.y / len, d.z / len));
        let open = &self.open;
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_CHAR, G_CHAR, InteractionTestMode::And)).predicate(&pred);
        self.pw().cast_ray(&ray, len / UNITS_PER_M, true, filter).is_some()
    }

    /// Diagnosis: the first sight-layer collider on the segment from `a` to `b` (units), as (distance from `a` in units, its
    /// `user_data`: `REACH_MARK | form` of a placed reference, a door's form, 0 for the landscape, the hit's normal).
    pub fn sight_blocker(&self, a: Vec3, b: Vec3) -> Option<(f32, u128, [f32; 3])> {
        let d = b.sub(a);
        let len = d.len();
        if len <= 0.0 {
            return None;
        }
        let ray = Ray::new(m(a), Vector::new(d.x / len, d.y / len, d.z / len));
        let (open, sight_open) = (&self.open, &self.sight_open);
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data) && door_pass(sight_open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_SIGHT, G_SIGHT, InteractionTestMode::And)).predicate(&pred);
        let pw = self.pw();
        pw.cast_ray_and_get_normal(&ray, len / UNITS_PER_M, true, filter).map(|(h, i)| {
            let ud = pw.colliders.get(h).map_or(0, |c| c.user_data);
            (i.time_of_impact * UNITS_PER_M, ud, [i.normal.x, i.normal.y, i.normal.z])
        })
    }

    /// The ground height under (x, y) from a downward ray (for placing spawns), if any.
    pub fn ground_z(&self, x: f32, y: f32, from_z: f32) -> Option<f32> {
        let ray = Ray::new(m(Vec3::new(x, y, from_z)), Vector::new(0.0, 0.0, -1.0));
        let open = &self.open;
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_CHAR, G_CHAR, InteractionTestMode::And)).predicate(&pred);
        self.pw().cast_ray(&ray, 4000.0 / UNITS_PER_M, true, filter).map(|(_, toi)| from_z - toi * UNITS_PER_M)
    }
}

impl CellWorld {
    /// The character controller's step (charproxy.rs, docs/re/CHARCTL.md): Skyrim's support test, its on-ground or
    /// in-air velocity, then the proxy's integrate. `vel` is the desired horizontal velocity and the body's vertical
    /// speed (z). A pure function of its inputs and the last `sync` (the door poses).
    /// Bound the world to its loaded cells. The engine never simulates an unloaded cell: an actor at the edge of the loaded grid waits there (the cell
    /// loads, or it does not move on). A cell with no collision is a hole in the data, and walking into it would be a fall: the move is refused instead
    /// (sliding along the border), and an actor already outside is held where it is, not dropped.
    pub fn with_extent(mut self, cells: std::collections::BTreeSet<(i32, i32)>) -> CellWorld {
        self.extent = Some(std::sync::Arc::new(cells));
        self
    }

    pub fn extent(&self) -> Option<&std::collections::BTreeSet<(i32, i32)>> {
        self.extent.as_deref()
    }

    /// The velocity to move with: `vel` where it stays inside the loaded cells, its x or y part alone where only that slides along the border, none
    /// where neither does. None: the actor is outside the loaded cells already (held, not moved).
    fn hold(&self, pos: Vec3, vel: Vec3, dt: f32) -> Option<Vec3> {
        let Some(ext) = &self.extent else { return Some(vel) };
        let cell = |x: f32, y: f32| ((x / crate::cellbank::CELL).floor() as i32, (y / crate::cellbank::CELL).floor() as i32);
        // the target is looked at a unit past where the move ends (the controller's skin), so a move that ends on the border does not end over it
        let ahead = |v: f32| if v > 0.0 { 1.0 } else if v < 0.0 { -1.0 } else { 0.0 };
        let inside = ext.contains(&cell(pos.x, pos.y));
        // distance in the units to the nearest loaded cell (zero inside): outside, a move is free when it does not take the actor further from them
        let away = |x: f32, y: f32| -> f32 {
            ext.iter()
                .map(|&(cx, cy)| {
                    let (lx, ly) = (cx as f32 * crate::cellbank::CELL, cy as f32 * crate::cellbank::CELL);
                    let dx = (lx - x).max(x - (lx + crate::cellbank::CELL)).max(0.0);
                    let dy = (ly - y).max(y - (ly + crate::cellbank::CELL)).max(0.0);
                    dx.max(dy)
                })
                .fold(f32::MAX, f32::min)
        };
        let here = if inside { 0.0 } else { away(pos.x, pos.y) };
        let ok = |dx: f32, dy: f32| {
            let (tx, ty) = (pos.x + dx * dt + ahead(dx), pos.y + dy * dt + ahead(dy));
            ext.contains(&cell(tx, ty)) || (!inside && away(tx, ty) <= here)
        };
        let still = Vec3::new(0.0, 0.0, if inside { vel.z } else { 0.0 });
        // outside the loaded cells already (pushed over the border by a contact, say): free to move back in, to nothing else, and never to fall
        Some(if ok(vel.x, vel.y) {
            if inside { vel } else { Vec3::new(vel.x, vel.y, 0.0) }
        } else if ok(vel.x, 0.0) {
            Vec3::new(vel.x, 0.0, still.z)
        } else if ok(0.0, vel.y) {
            Vec3::new(0.0, vel.y, still.z)
        } else {
            still
        })
    }

    /// The controller's step inside the loaded cells (`hold` first: the velocity is trimmed so a move never enters a cell with no collision, an actor already
    /// outside is kept where it is, with no gravity), and a contact's push that would carry the body over the border is dropped.
    fn move_pure(&self, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Vec3, Vec3, bool) {
        self.move_checked(pos, vel, ground, dt).0
    }

    /// (r534) The step with the world's one ground rule: a character never moves to a place with nothing under it. A move that ends in
    /// the air with no collision within `VOID_DEPTH` below its end is refused: the character stays where it was, with no velocity and
    /// the ground state (a void is a hole in the data, never a fall: no gravity there). Over real ground a step off an edge, a jump or a
    /// fall is the controller's as before (it lands). `true`: the move was refused for a void (the caller names and counts it).
    /// High Hrothgar's region (build 404, leg 10) walked Wulfgar off a hole in its stale collision export and his z ran to -27976.
    /// A grounded character's walk (no upward speed: not a jump) that would leave it in the air with no ground within `DROP_LIMIT`
    /// under its end is refused the same way: it stays on its last grounded step. A mirrored floor 450 units under the hall (the stale
    /// High Hrothgar export) is no void, but it is no step a walk takes either; before, the body dropped onto it (z about -1302..-1440).
    /// (r630) Where the collision has no floor but the navmesh has (`with_nav_floor`), the navmesh's height is the ground: a move
    /// ending under a navmesh triangle the character was on or over ends on it, grounded (build 416, stall-mq105-220-horn: a fresh
    /// body over High Hrothgar's stale export fell from the hall's floor at -990 to -1175 before its package's hold froze it).
    fn move_checked(&self, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Moved, bool) {
        let (new, out, g) = self.move_bounded(pos, vel, ground, dt);
        if let Some(h) = self.nav_floor.as_ref().and_then(|_| self.nav_floor_at(new.x, new.y, pos.z.max(new.z) + VOID_LIFT)) {
            if new.z <= h {
                return ((Vec3::new(new.x, new.y, h), Vec3::new(out.x, out.y, out.z.max(0.0)), true), false);
            }
        }
        if g {
            return ((new, out, g), false);
        }
        let walk_off = ground && vel.z <= 0.0;
        let ok = if walk_off {
            // (12-14, Codex) A jump can graze a sloped bridge edge and report support for one frame.
            // Already over a drop at both ends: continue falling to known collision, never stand in midair.
            World::ground_within(self, new, DROP_LIMIT) == Some(true)
                || (self.player_jumps && World::ground_within(self, pos, DROP_LIMIT) == Some(false) && self.has_ground(new))
                || self.drop_link_under(new)
        } else {
            self.has_ground(new)
        };
        if ok {
            return ((new, out, g), false);
        }
        if !self.has_ground(pos) {
            // (build 405's push: world_stream's border test) A body that already stands over nothing (placed outside the loaded cells) is not
            // pinned there: its step across is taken at its own height, never a fall, so it can walk back onto a floor.
            return ((Vec3::new(new.x, new.y, pos.z), Vec3::new(out.x, out.y, 0.0), true), false);
        }
        ((pos, Vec3::ZERO, true), true)
    }

    /// (r1125) Is `p` at the lip of a navmesh link that leads down, with ground no deeper than that link's lower side?
    fn drop_link_under(&self, p: Vec3) -> bool {
        self.drop_links.iter().filter_map(|l| l.depth_at([p.x, p.y, p.z])).any(|d| World::ground_within(self, p, d.min(VOID_DEPTH)) == Some(true))
    }

    /// (r534) Is there character-layer collision within `VOID_DEPTH` under `p` (from a little above it: a body resting on a floor)?
    pub fn has_ground(&self, p: Vec3) -> bool {
        World::ground_within(self, p, VOID_DEPTH) == Some(true)
    }

    fn move_bounded(&self, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Vec3, Vec3, bool) {
        let Some(v) = self.hold(pos, vel, dt) else { return (pos, Vec3::ZERO, true) };
        if self.extent.is_some() && v.x == 0.0 && v.y == 0.0 && v.z == 0.0 && vel.z != 0.0 && !self.in_extent(pos) {
            return (pos, Vec3::ZERO, true);
        }
        let (mut new, mut out, g) = self.move_free(pos, v, ground, dt);
        if let Some(ext) = &self.extent {
            let cell = |x: f32, y: f32| ((x / crate::cellbank::CELL).floor() as i32, (y / crate::cellbank::CELL).floor() as i32);
            if ext.contains(&cell(pos.x, pos.y)) && !ext.contains(&cell(new.x, new.y)) {
                if ext.contains(&cell(new.x, pos.y)) {
                    new.y = pos.y;
                    out.y = 0.0;
                } else if ext.contains(&cell(pos.x, new.y)) {
                    new.x = pos.x;
                    out.x = 0.0;
                } else {
                    new.x = pos.x;
                    new.y = pos.y;
                    out.x = 0.0;
                    out.y = 0.0;
                }
            }
        }
        (new, out, g)
    }

    fn in_extent(&self, p: Vec3) -> bool {
        self.extent.as_ref().map_or(true, |e| e.contains(&((p.x / crate::cellbank::CELL).floor() as i32, (p.y / crate::cellbank::CELL).floor() as i32)))
    }

    /// Allow a player leaving support to use airborne motion from the first rising frame.
    pub fn with_player_jumps(mut self) -> Self {
        self.player_jumps = true;
        self
    }

    /// One controller step: Skyrim's state (bhkCharacterStateOnGround 0x140E72C30 / InAir 0x140E725C0) picks the velocity,
    /// the proxy integrates it. On the ground and unsupported (a step's edge on the way down), the character stays on the
    /// ground while a ray from its position finds something within fUnsupportCastLength (1 m) below, with gravity times
    /// fUnsupportedGravMult (4) (bUseUnsupportedCast); else it is in the air. In the air it lands when supported.
    fn move_free(&self, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Vec3, Vec3, bool) {
        let q = ProxyQuery { w: self };
        let (support, normal, walkable) = charproxy::check_support(&PROXY, &q, pos);
        let want = Vec3::new(vel.x, vel.y, 0.0);
        // The first sample after a jump still touches the floor. Ground projection
        // discards the upward impulse. Keep the normal proxy sweep, including ceilings.
        let state = if self.player_jumps && !ground && vel.z > GRAVITY * dt {
            None
        } else if support != Support::Unsupported && walkable {
            Some((normal, 1.0))
        } else if ground && charproxy::USE_UNSUPPORTED_CAST {
            q.down_ray(pos, charproxy::UNSUPPORTED_CAST_LENGTH).map(|n| (n, charproxy::UNSUPPORTED_GRAVITY_MULT))
        } else {
            None
        };
        let v = match state {
            Some((n, mult)) => charproxy::on_ground_velocity(want, n, vel.z, GRAVITY * mult, dt),
            None => charproxy::in_air_velocity(want, vel.z, GRAVITY, dt),
        };
        let (new, out) = charproxy::for_step(want != Vec3::ZERO, || charproxy::integrate(&PROXY, &q, pos, v, dt));
        (new, out, state.is_some())
    }
}

impl CellWorld {
    /// The controller's contacts at `pos` (the proxy's start points within its tolerance): for tests and debugging.
    pub fn proxy_contacts(&self, pos: Vec3) -> Vec<CdPoint> {
        let q = ProxyQuery { w: self };
        q.start_points(pos, PROXY.keep_distance + PROXY.keep_contact_tolerance)
    }

    /// The colliders (user data: a placed reference's REACH_MARK | form, 0 for the cell's own mesh) the proxy's hull touches within
    /// `tol` at `pos`, and the ones it meets moving to `to` (fraction of the way): which collider holds a character, for tests and debugging.
    pub fn proxy_touching(&self, pos: Vec3, to: Vec3, tol: f32) -> Vec<(u128, f32, f32, Vec3)> {
        let start = Pose::from_translation(m(pos));
        let vel = m(to.sub(pos));
        let aabb = self.hull.compute_aabb(&start).merged(&self.hull.compute_aabb(&Pose::from_translation(m(to)))).loosened(tol / UNITS_PER_M);
        let open = &self.open;
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_CHAR, G_CHAR, InteractionTestMode::And)).predicate(&pred);
        let qp = self.pw().query_pipeline_with_filter(filter);
        let opts = rapier3d::parry::query::details::ShapeCastOptions { max_time_of_impact: 1.0, target_distance: 0.0, stop_at_penetration: false, compute_impact_geometry_on_penetration: true };
        let mut out = Vec::new();
        for (_, col) in qp.intersect_aabb_conservative(aabb) {
            let cpos = col.position();
            let d = rapier3d::parry::query::contact(&start, &*self.hull, cpos, col.shape(), tol / UNITS_PER_M).ok().flatten().map_or(f32::MAX, |c| c.dist * UNITS_PER_M);
            let hit = rapier3d::parry::query::cast_shapes(&start, vel, &*self.hull, cpos, Vector::ZERO, col.shape(), opts).ok().flatten();
            if d <= tol || hit.is_some() {
                let n = hit.map(|h| cpos.rotation * h.normal2).unwrap_or(Vector::ZERO);
                out.push((col.user_data, d, hit.map_or(f32::NAN, |h| h.time_of_impact), Vec3::new(n.x, n.y, n.z)));
            }
        }
        out
    }
}

/// The proxy's hull (AI.md section 18, the player's: `bhkCharacterControllerCinfo` 0x140E12230 and 0x140E19DD0 with the
/// human BBX, radius 18): a bottom point 7 above the feet, a ring of 8 at radius 18 at 45 (a step height of 31 plus 0.1 m
/// above the bottom point), a ring of 8 at radius 18 at 126, a top point at 135, rounded by Havok's convex radius 0.05 m
/// (3.5). Its skin's bottom is 3.5 above the feet, and the proxy keeps 3.5 (keepDistance) off the floor: the feet stand on it.
pub fn proxy_hull() -> SharedShape {
    let mut pts = vec![Vector::new(0.0, 0.0, 7.0 / UNITS_PER_M)];
    for (z, r) in [(45.0f32, 18.0f32), (126.0, 18.0)] {
        for k in 0..8 {
            let a = k as f32 * (crate::dmath::PI / 4.0);
            let (s, c) = crate::dmath::sin_cos(a);
            pts.push(Vector::new(c * r / UNITS_PER_M, s * r / UNITS_PER_M, z / UNITS_PER_M));
        }
    }
    pts.push(Vector::new(0.0, 0.0, 135.0 / UNITS_PER_M));
    SharedShape::round_convex_hull(&pts, 3.5 / UNITS_PER_M).expect("the proxy's hull is convex")
}

/// The proxy's view of the cell: the statics on the characters' layers in this tick's door poses, queried per triangle (Havok's
/// collectors report a point per shape key).
struct ProxyQuery<'a> {
    w: &'a CellWorld,
}

impl ProxyQuery<'_> {
    /// Each static part (a triangle of a mesh, or a whole primitive) whose box meets `aabb` (world, metres), in collider order.
    fn parts(&self, aabb: Aabb, mut f: impl FnMut(&Pose, &dyn Shape, charproxy::Part)) {
        let open = &self.w.open;
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_CHAR, G_CHAR, InteractionTestMode::And)).predicate(&pred);
        let qp = self.w.pw().query_pipeline_with_filter(filter);
        for (h, col) in qp.intersect_aabb_conservative(aabb) {
            let cpos = col.position();
            let part = |sub: u32| charproxy::Part { col: h.into_raw_parts(), sub };
            match col.shape().as_trimesh() {
                Some(tm) => {
                    let local = aabb.transform_by(&cpos.inverse());
                    let mut tris: Vec<u32> = tm.bvh().intersect_aabb(&local).collect();
                    tris.sort_unstable();
                    for t in tris {
                        f(cpos, &tm.triangle(t), part(t));
                    }
                }
                None => match col.shape().as_compound() {
                    // a reference's several shapes (colimport.rs): each a part, like a mesh's triangles
                    Some(cp) => {
                        let local = aabb.transform_by(&cpos.inverse());
                        let mut parts: Vec<u32> = cp.bvh().intersect_aabb(&local).collect();
                        parts.sort_unstable();
                        for k in parts {
                            let (ppos, shape) = &cp.shapes()[k as usize];
                            f(&(*cpos * *ppos), &**shape, part(k));
                        }
                    }
                    None => f(cpos, col.shape(), part(0)),
                },
            }
        }
    }
}

impl Collision for ProxyQuery<'_> {
    fn start_points(&self, pos: Vec3, tol: f32) -> Vec<CdPoint> {
        let pose = Pose::from_translation(m(pos));
        let tol_m = tol / UNITS_PER_M;
        let aabb = self.w.hull.compute_aabb(&pose).loosened(tol_m);
        let mut out = Vec::new();
        self.parts(aabb, |cpos, shape, part| {
            if let Ok(Some(c)) = rapier3d::parry::query::contact(&pose, &*self.w.hull, cpos, shape, tol_m) {
                if c.dist <= tol_m {
                    out.push(CdPoint { pos: u(c.point2), normal: Vec3::new(c.normal2.x, c.normal2.y, c.normal2.z), dist: c.dist * UNITS_PER_M, frac: 0.0, part });
                }
            }
        });
        out
    }

    fn cast(&self, from: Vec3, to: Vec3) -> Vec<CdPoint> {
        let pose = Pose::from_translation(m(from));
        let vel = m(to.sub(from));
        let a = self.w.hull.compute_aabb(&pose);
        let aabb = a.merged(&self.w.hull.compute_aabb(&Pose::from_translation(m(to)))).loosened(0.01);
        let opts = rapier3d::parry::query::details::ShapeCastOptions { max_time_of_impact: 1.0, target_distance: 0.0, stop_at_penetration: false, compute_impact_geometry_on_penetration: true };
        let mut out = Vec::new();
        self.parts(aabb, |cpos, shape, part| {
            if let Ok(Some(h)) = rapier3d::parry::query::cast_shapes(&pose, vel, &*self.w.hull, cpos, Vector::ZERO, shape, opts) {
                let n = cpos.rotation * h.normal2;
                let p = cpos.transform_point(h.witness2);
                out.push(CdPoint { pos: u(p), normal: Vec3::new(n.x, n.y, n.z), dist: 0.0, frac: h.time_of_impact, part });
            }
        });
        out
    }

    fn step_ray(&self, from: Vec3, to: Vec3) -> charproxy::StepRay {
        self.step_ray_impl(from, to)
    }

    fn own_stairs(&self, part: charproxy::Part) -> bool {
        self.w.statics.stairs.get(&part.col).is_some_and(|st| st.get(part.sub as usize).copied().unwrap_or(false))
    }

    fn own_triangle(&self, part: charproxy::Part, a: Vec3, b: Vec3, r: f32) -> Option<bool> {
        let col = self.w.pw().colliders.get(ColliderHandle::from_raw_parts(part.col.0, part.col.1))?;
        let tm = col.shape().as_trimesh()?;
        let seg = rapier3d::parry::shape::Segment::new(m(a), m(b));
        let d = rapier3d::parry::query::distance(&Pose::IDENTITY, &seg, col.position(), &tm.triangle(part.sub)).ok()?;
        Some(d.distance < r / UNITS_PER_M)
    }

    fn own_ray(&self, part: charproxy::Part, from: Vec3, to: Vec3) -> charproxy::StepRay {
        let d = to.sub(from);
        let len = d.len();
        let Some(col) = self.w.pw().colliders.get(ColliderHandle::from_raw_parts(part.col.0, part.col.1)).filter(|_| len > 0.0) else {
            return charproxy::StepRay::Clear;
        };
        let ray = Ray::new(m(from), Vector::new(d.x / len, d.y / len, d.z / len));
        match col.shape().cast_ray_and_get_normal(col.position(), &ray, len / UNITS_PER_M, true) {
            None => charproxy::StepRay::Clear,
            Some(hit) if self.own_stairs(charproxy::Part { sub: hit.subshape, ..part }) => charproxy::StepRay::Stairs,
            Some(_) => charproxy::StepRay::Wall,
        }
    }
}

impl ProxyQuery<'_> {
    /// The normal of what a ray from `from` straight down finds within `len` (game units), if anything.
    fn down_ray(&self, from: Vec3, len: f32) -> Option<Vec3> {
        let ray = Ray::new(m(from), Vector::new(0.0, 0.0, -1.0));
        let open = &self.w.open;
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_CHAR, G_CHAR, InteractionTestMode::And)).predicate(&pred);
        self.w.pw().cast_ray_and_get_normal(&ray, len / UNITS_PER_M, true, filter).map(|(_, hit)| {
            let n = hit.normal;
            if n.z > 0.0 {
                Vec3::new(n.x, n.y, n.z)
            } else {
                Vec3::new(0.0, 0.0, 1.0)
            }
        })
    }

    fn step_ray_impl(&self, from: Vec3, to: Vec3) -> charproxy::StepRay {
        let d = to.sub(from);
        let len = d.len();
        if len <= 0.0 {
            return charproxy::StepRay::Clear;
        }
        let ray = Ray::new(m(from), Vector::new(d.x / len, d.y / len, d.z / len));
        let open = &self.w.open;
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_CHAR, G_CHAR, InteractionTestMode::And)).predicate(&pred);
        match self.w.pw().cast_ray_and_get_normal(&ray, len / UNITS_PER_M, true, filter) {
            None => charproxy::StepRay::Clear,
            Some((h, hit)) => {
                // (the hit triangle is the intersection's sub-shape; its `feature` is the triangle's own face)
                let stairs = self.w.statics.stairs.get(&h.into_raw_parts()).is_some_and(|st| st.get(hit.subshape as usize).copied().unwrap_or(false));
                if stairs {
                    charproxy::StepRay::Stairs
                } else {
                    charproxy::StepRay::Wall
                }
            }
        }
    }
}

/// Which of a built mesh collider's triangles are stairs: its triangles after Rapier's merge of duplicate vertices and its
/// removal of degenerate triangles, matched back to the source triangles by their vertices. None when none is.
pub(crate) fn mesh_stairs(col: &Collider, tris: &[[[f32; 3]; 3]], stairs: &[bool]) -> Option<Vec<bool>> {
    let m: Vec<[Vector; 3]> = tris.iter().map(|t| t.map(|p| Vector::new(p[0] / UNITS_PER_M, p[1] / UNITS_PER_M, p[2] / UNITS_PER_M))).collect();
    mesh_stairs_m(col, &m, stairs)
}

/// As `mesh_stairs` with the source triangles already in the collider's own metres (cellworld.rs builds its trimeshes from them).
pub(crate) fn mesh_stairs_m(col: &Collider, tris: &[[Vector; 3]], stairs: &[bool]) -> Option<Vec<bool>> {
    if !stairs.iter().any(|&s| s) {
        return None;
    }
    let key = |v: [Vector; 3]| {
        let mut k: Vec<[u32; 3]> = v.iter().map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()]).collect();
        k.sort_unstable();
        k
    };
    let mut src: BTreeMap<Vec<[u32; 3]>, bool> = BTreeMap::new();
    for (v, &s) in tris.iter().zip(stairs) {
        let e = src.entry(key(*v)).or_insert(false);
        *e |= s;
    }
    let tm = col.shape().as_trimesh()?;
    let (vs, ids) = (tm.vertices(), tm.indices());
    Some(ids.iter().map(|i| src.get(&key([vs[i[0] as usize], vs[i[1] as usize], vs[i[2] as usize]])).copied().unwrap_or(false)).collect())
}

/// A controller move's result: the new position, the velocity, grounded.
type Moved = (Vec3, Vec3, bool);

/// (r534) How far under a character's place the world looks for ground (units) before it calls the place a void (`move_checked`):
/// `ground_z`'s own reach. A drop deeper than this is no fall the game has (a lethal fall is a few hundred units); nothing under it
/// at all is a hole in the collision data.
pub const VOID_DEPTH: f32 = 4000.0;
/// (r534) The deepest drop a grounded character's walk steps off (units; `move_checked`): deeper, it stays on its last grounded step.
/// A walk follows the navmesh, whose edges never drop this far but at a type-2 link (r1125, `drop_link_under`); a jump (upward speed) and a fall already in the air
/// keep `VOID_DEPTH`.
pub const DROP_LIMIT: f32 = 300.0;
/// (r534) The ground ray starts this far above the character's place (a body resting on a floor, or a hair into it).
const VOID_LIFT: f32 = 50.0;
/// (r630) A collision surface this close under a navmesh triangle's height (units) is the triangle's floor (`NavFloor::build`,
/// `CellWorld::nav_floor_at`): a navmesh lies a little over the mesh it was baked on; a stale export's missing floor has nothing
/// within it (High Hrothgar's west hall: the navmesh at -986, the export's surfaces at -1440 and -1600).
pub const NAV_FLOOR_REACH: f32 = 60.0;
/// (r630) The navmesh floor's lookup buckets (units on x and y).
const NAV_FLOOR_BUCKET: f32 = 256.0;

/// (r630) The navmesh triangles that stand in for missing collision (`CellWorld::with_nav_floor`), bucketed on x and y.
pub struct NavFloor {
    tris: Vec<[[f32; 3]; 3]>,
    buckets: BTreeMap<(i32, i32), Vec<u32>>,
    digest: u64,
}

impl NavFloor {
    /// The triangles of `tris` with no collision near their height at their centre or at any corner pulled a quarter of the way in
    /// (`covered(x, y, h)`: the collision has a surface near `h` there): a triangle the collision floors everywhere is dropped.
    pub fn build(tris: &[[[f32; 3]; 3]], covered: impl Fn(f32, f32, f32) -> bool) -> NavFloor {
        let mut kept = Vec::new();
        for t in tris {
            let c = [(t[0][0] + t[1][0] + t[2][0]) / 3.0, (t[0][1] + t[1][1] + t[2][1]) / 3.0, (t[0][2] + t[1][2] + t[2][2]) / 3.0];
            let probes = [c, lerp3(t[0], c, 0.25), lerp3(t[1], c, 0.25), lerp3(t[2], c, 0.25)];
            if probes.iter().any(|p| !covered(p[0], p[1], p[2])) {
                kept.push(*t);
            }
        }
        let mut buckets: BTreeMap<(i32, i32), Vec<u32>> = BTreeMap::new();
        let mut bytes = Vec::with_capacity(kept.len() * 36);
        for (i, t) in kept.iter().enumerate() {
            let lo = |k: usize| t.iter().map(|v| v[k]).fold(f32::MAX, f32::min);
            let hi = |k: usize| t.iter().map(|v| v[k]).fold(f32::MIN, f32::max);
            let b = |v: f32| (v / NAV_FLOOR_BUCKET).floor() as i32;
            for bx in b(lo(0))..=b(hi(0)) {
                for by in b(lo(1))..=b(hi(1)) {
                    buckets.entry((bx, by)).or_default().push(i as u32);
                }
            }
            for v in t {
                for k in v {
                    bytes.extend_from_slice(&k.to_bits().to_le_bytes());
                }
            }
        }
        NavFloor { digest: xxhash_rust::xxh3::xxh3_64(&bytes), tris: kept, buckets }
    }

    /// The highest triangle's height under (x, y) at or below `top` (edges inclusive).
    pub fn height(&self, x: f32, y: f32, top: f32) -> Option<f32> {
        let b = ((x / NAV_FLOOR_BUCKET).floor() as i32, (y / NAV_FLOOR_BUCKET).floor() as i32);
        let mut best: Option<f32> = None;
        for &i in self.buckets.get(&b)? {
            let t = &self.tris[i as usize];
            if let Some(h) = tri_height(t, x, y).filter(|h| *h <= top) {
                best = Some(best.map_or(h, |b: f32| b.max(h)));
            }
        }
        best
    }
}

fn lerp3(a: [f32; 3], b: [f32; 3], f: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
}

/// The height of triangle `t` over (x, y), if (x, y) is inside it on the plane (edges inclusive).
fn tri_height(t: &[[f32; 3]; 3], x: f32, y: f32) -> Option<f32> {
    let (a, b, c) = (t[0], t[1], t[2]);
    let (v0x, v0y, v1x, v1y) = (b[0] - a[0], b[1] - a[1], c[0] - a[0], c[1] - a[1]);
    let den = v0x * v1y - v1x * v0y;
    if den.abs() < 1e-6 {
        return None;
    }
    let (wx, wy) = (x - a[0], y - a[1]);
    let u = (wx * v1y - v1x * wy) / den;
    let v = (v0x * wy - wx * v0y) / den;
    const E: f32 = 1e-4;
    (u >= -E && v >= -E && u + v <= 1.0 + E).then(|| a[2] + u * (b[2] - a[2]) + v * (c[2] - a[2]))
}

/// (r534) Moves refused over a void, every world, since the process started (census: a replay pins it at 0).
pub static VOID_HOLDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A move's inputs as bits: a prefetched result is used only for exactly the same inputs.
fn move_key(pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> [u32; 8] {
    [pos.x.to_bits(), pos.y.to_bits(), pos.z.to_bits(), vel.x.to_bits(), vel.y.to_bits(), vel.z.to_bits(), ground as u32, dt.to_bits()]
}

/// Prefetched moves used and missed (inputs changed before the move), for the bench and the tests.
static PREFETCH: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// (r815, 12-17, `SK_STUCK_MOVE_MEMO`, default off; 1: on) Does a body's character move reuse its last result when its inputs are bit for bit
/// the last move's and nothing it collides with changed since (`CellWorld::coll_rev`)? The move is a pure function of those (the prefetch's
/// premise above), so the result is the one the sweep would give. Helgen Keep's pool room (section-00-mq101-160-180): two soldiers on
/// MQ101PoolRoomPatrol (0003EB62) stall against each other's way at (-3445, -5497, -1227) and push into it every tick, the same blocked
/// sweep with the same answer (they stay put, velocity zero), 108 times a pass while a new region catches up (simhost `advance`).
pub fn stuck_move_memo_on() -> bool {
    match STUCK_MOVE_MEMO.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var("SK_STUCK_MOVE_MEMO").is_ok_and(|v| v == "1"); // (r815, 12-17) SK_STUCK_MOVE_MEMO: default off
            STUCK_MOVE_MEMO.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
            on
        }
    }
}
static STUCK_MOVE_MEMO: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// (r815) Tests: the switch for this process (None: the environment's again).
pub fn set_stuck_move_memo(on: Option<bool>) {
    STUCK_MOVE_MEMO.store(on.map_or(0, |o| if o { 2 } else { 1 }), std::sync::atomic::Ordering::Relaxed);
}

/// (r815) Character moves swept (`move_checked` for a body's move) and reused (`SK_STUCK_MOVE_MEMO`), for the tests.
static MOVES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub fn move_counts() -> (u64, u64) {
    (MOVES[0].load(std::sync::atomic::Ordering::Relaxed), MOVES[1].load(std::sync::atomic::Ordering::Relaxed))
}

pub fn prefetch_stats() -> (u64, u64) {
    (PREFETCH[0].load(std::sync::atomic::Ordering::Relaxed), PREFETCH[1].load(std::sync::atomic::Ordering::Relaxed))
}

static MOVE_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// How many threads a cell world may use to compute a tick's character moves ahead (`World::prefetch_moves`). 1 (the
/// default, and the plugin's) computes every move in place, in entity order. Any count gives the same results: each move
/// is a pure function of its inputs and the tick's static world (tests/par_moves.rs proves it against the trails).
pub fn set_move_threads(n: usize) {
    MOVE_THREADS.store(n.max(1), std::sync::atomic::Ordering::Relaxed);
}

pub fn move_threads() -> usize {
    MOVE_THREADS.load(std::sync::atomic::Ordering::Relaxed)
}

impl CellWorld {
    /// (r815, `SK_STUCK_MOVE_MEMO`) The body's last move again when this one's inputs are its inputs bit for bit and nothing it collides
    /// with changed since (`coll_rev`); None otherwise.
    fn memo_of(&self, id: EntityId, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> Option<(Moved, bool)> {
        let (key, rev, r, v) = self.memo.get(&id)?;
        (*rev == self.coll_rev && *key == move_key(pos, vel, ground, dt)).then_some((*r, *v))
    }

    /// (r815) A body's move: the memo's answer (`SK_STUCK_MOVE_MEMO`) or the sweep (`move_checked`), remembered.
    fn move_memo(&mut self, id: EntityId, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Moved, bool) {
        if !stuck_move_memo_on() {
            MOVES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return charproxy::for_body(self.npcs.contains(&id), || self.move_checked(pos, vel, ground, dt));
        }
        if let Some(hit) = self.memo_of(id, pos, vel, ground, dt) {
            MOVES[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return hit;
        }
        MOVES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (r, v) = charproxy::for_body(self.npcs.contains(&id), || self.move_checked(pos, vel, ground, dt));
        self.memo.insert(id, (move_key(pos, vel, ground, dt), self.coll_rev, r, v));
        (r, v)
    }

    /// The colliders whose blocking changed since `before` (their `user_data` entered or left `open`) wake the bodies at rest around them: a
    /// box grown by the hull's radius and a step, so a body standing on top or beside is inside it. One that lost its floor then falls, one a wall
    /// came up around is pushed out at penetrationRecoverySpeed (CHARCTL.md: a plane closer than -epsilon gets velocity normal * -distance).
    fn wake_around_changes(&mut self, before: &[u128]) {
        self.wake.clear();
        if before == self.open.as_slice() {
            return;
        }
        let changed: Vec<u128> = before.iter().filter(|u| !self.open.contains(u)).chain(self.open.iter().filter(|u| !before.contains(u))).copied().collect();
        let grow = 40.0 / UNITS_PER_M;
        for (h, lo, hi) in &self.statics.aabbs {
            if self.statics.pw.colliders.get(*h).is_some_and(|c| changed.contains(&c.user_data)) {
                self.wake.push((Vector::new(lo.x - grow, lo.y - grow, lo.z - grow), Vector::new(hi.x + grow, hi.y + grow, hi.z + grow)));
            }
        }
    }

    /// A static placed reference a script disabled leaves the collision world: its colliders carry `REACH_MARK | form` (cellworld.rs) and a
    /// disabled `Prop` entity of that form (not a loose item) puts the mark in `open`, the list of what does not block this tick, like an open
    /// door's panels. Enable clears the flag and the colliders are back. A function of the entities' flags, so it is in the state hash.
    fn add_disabled_statics(&mut self, state: &State) {
        for e in state.entities.values() {
            if e.kind == Kind::Prop && e.has(flag::DISABLED) && !e.has(flag::DYNAMIC) {
                self.open.push(crate::cellworld::REACH_MARK | e.form as u128);
            }
        }
    }
}

impl crate::nav::probe::Probe for CellWorld {
    /// A ray against what stops a walking character: the fraction of the first hit along a-b.
    fn ray(&self, a: [f32; 3], b: [f32; 3]) -> Option<f32> {
        let d = Vec3::new(b[0] - a[0], b[1] - a[1], b[2] - a[2]);
        let len = d.len();
        if len <= 0.0 {
            return None;
        }
        let ray = Ray::new(m(Vec3::new(a[0], a[1], a[2])), Vector::new(d.x / len, d.y / len, d.z / len));
        let open = &self.open;
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_CHAR, G_CHAR, InteractionTestMode::And)).predicate(&pred);
        self.pw().cast_ray(&ray, len / UNITS_PER_M, true, filter).map(|(_, toi)| toi * UNITS_PER_M / len)
    }
}

impl CellWorld {
    /// Round 31 (docs/design/ragdoll.md "Round 31"): the try a knock-down begins with. A grown human (the reaction clips) on his feet
    /// whose bodies `bones` carry the blow: if one step cannot reach his capture point (active::falls), he tries anyway, for
    /// recover::try_len of how far past it the blow put him: his body driven toward the stagger clip, the step, the arms, the
    /// assist weak (recover::assist_shares), then the knock-down's reflexes from where it left him (phys.rs, the lost path). None
    /// without both gates (active, recover), without the impact model, or when he would keep his feet (a recovery is strike_actor's).
    fn plan_try(&self, sk: &crate::ragdoll::Skeleton, def: &crate::ragdoll::RagdollDef, bones: &[Bone], heading: f32, own: [f32; 2], scale: f32, tick: crate::state::Tick) -> Option<crate::recover::Recover> {
        if !(self.impact_model && crate::active::active() && crate::recover::recover() && sk.path.starts_with("actors/character/") && !sk.reacts.is_empty()) {
            return None;
        }
        let (mut kg, mut v, mut cz, mut low) = (0.0f32, [0.0f32; 2], 0.0f32, f32::INFINITY);
        let coms = crate::impact::body_coms(def, bones);
        for ((d, b), c) in def.bodies.iter().zip(bones).zip(&coms) {
            let m = d.mass as f32;
            kg += m;
            v[0] += m * b.vel[0];
            v[1] += m * b.vel[1];
            cz += m * c[2] as f32;
            low = low.min(b.pos[2]);
        }
        if kg <= 0.0 {
            return None;
        }
        // (his centre's level velocity as it is, his own included: a man walking into the blow whose gait all but cancels it is not
        // carried anywhere, he is tipped over it, and a try would only walk him on upright, 0.5 m further in the gauntlet's doorway
        // cases; the fall itself is strike_actor's decision, by active::perturbed)
        let _ = own;
        let (mut v, h) = ([v[0] / kg, v[1] / kg], cz / kg - low);
        let mut catch_leg: Option<u8> = None;
        if !crate::active::falls(v, h, heading, scale.max(0.1)) {
            // Round 33 (docs/design/ragdoll.md "Round 33"): his centre is not carried past a step, yet strike_actor floored him: a
            // leg swept from under him, or his gait cancelled the push (walking into the blow) and the blow tips him over it. He
            // still tries, toward where he tips (his upper body's level velocity against his feet's), stepping with the leg that
            // still has the floor (the slower foot): the hop or catch step. None when nothing tips him (an untouched man).
            let (tip, slow) = crate::recover::tip_of(def, bones, &coms, cz / kg)?;
            v = tip;
            catch_leg = Some(slow);
        }
        let s = crate::dmath::sqrt(v[0] * v[0] + v[1] * v[1]);
        let fwd = [crate::dmath::sin(heading), crate::dmath::cos(heading)];
        let len = match catch_leg {
            Some(_) => crate::recover::TIP_TRY_S,
            None => crate::recover::try_len(crate::active::capture(v, h), crate::active::reach([v[0] / s, v[1] / s], fwd, scale.max(0.1)))?,
        };
        let ground = |x: f32, y: f32, z: f32| self.ground_z(x * UNITS_PER_M, y * UNITS_PER_M, z * UNITS_PER_M).map(|g| g / UNITS_PER_M);
        let mut p = crate::recover::plan(def, &sk.reacts, bones, v, -heading, scale, tick, &ground)?;
        p.until = tick + (len / crate::sim::DT).round().max(1.0) as crate::state::Tick;
        p.tries = true;
        if let Some(l) = catch_leg {
            p.leg = l;
            p.step = p.step.min(crate::recover::TIP_STEP_M * scale);
        }
        Some(p)
    }
}

impl World for CellWorld {
    fn set_drop_links(&mut self, links: Vec<crate::nav::drops::DropLink>) {
        self.drop_links = links;
        self.coll_rev += 1; // (r815) what a move may do changed
    }
    fn set_held_open(&mut self, forms: &[(u32, bool)]) {
        let mark = |f: u32| crate::cellworld::REACH_MARK | f as u128;
        let mut v: Vec<u128> = forms.iter().map(|&(f, _)| mark(f)).collect();
        v.sort_unstable();
        v.dedup();
        self.sight_open = v;
        let mut h: Vec<u128> = forms.iter().filter(|x| x.1).map(|&(f, _)| mark(f)).collect();
        h.sort_unstable();
        h.dedup();
        self.held_open = h;
    }
    fn impact_model(&self) -> bool {
        self.impact_model
    }

    fn actor_kg(&self, state: &State, id: EntityId) -> f32 {
        CellWorld::actor_kg(self, state, id)
    }

    fn gates(&self) -> u32 {
        self.gates
    }

    fn set_gates(&mut self, gates: u32) {
        self.gates = gates;
        crate::impact::follow_ragdoll_gates(gates);
    }

    fn strike_actor(&mut self, state: &mut State, id: EntityId, j: Vec3, contact: &str, local: f32) -> crate::world::Struck {
        use crate::world::Struck;
        let Some(e) = state.entities.get(&id) else { return Struck::None };
        if e.has(flag::DEAD) && !state.ext.ragdolls.contains_key(&id) {
            return Struck::None;
        }
        let (kind, pos, yaw, vel, dead) = (e.kind, e.pos, e.yaw, e.vel, e.has(flag::DEAD));
        let race = state.ext.races.get(&id).and_then(|r| self.races.get(*r));
        let skel = match state.ext.ragdolls.get(&id) {
            Some(r) => r.skel,
            None => self.skeletons.for_race(race.map(|r| r.skel.as_str())),
        };
        let Some(sk) = self.skeletons.get(skel) else { return Struck::None };
        let scale = state.ext.races.scale(id);
        let def = sk.def_at(scale);
        let human = sk.path.starts_with("actors/character/") && !sk.reacts.is_empty();
        // "#n": body n by index (a grip names the body it holds)
        let body = match contact.strip_prefix('#') {
            Some(n) => n.parse::<usize>().ok().filter(|&b| b < def.bodies.len()),
            None => crate::ragdoll::find_body(&def, contact),
        };
        let cause = Cause::Impact { j, body: body.map(|b| b as u8), local };
        if let Some(rs) = state.ext.ragdolls.get(&id) {
            // round 25 (recover.rs): a blow on a man still recovering from the last one. If he can step it out too (the capture
            // point on his bodies as they move now), the push goes on and a new recovery starts from here; else he falls.
            if let Some(rc) = rs.recover.clone().filter(|rc| !rc.tries) {
                let r = crate::impact::response(&def, &rs.bones, body, [j.x as f64, j.y as f64, j.z as f64]);
                let leg = body.is_some_and(|b| ["Thigh", "Calf", "Foot"].iter().any(|k| def.bodies[b].name.contains(k)));
                let keeps = !crate::active::knocks_down(&def, &rs.bones, &r, leg, yaw, scale);
                let rock = crate::impact::rock(&r);
                let feet = rs.bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
                let tick = state.tick;
                let rs = state.ext.ragdolls.get_mut(&id).unwrap();
                if keeps {
                    self.knock_push(&def, &mut rs.bones, &sk.parts, feet, &cause);
                    let (mut kg, mut v) = (0.0f32, [0.0f32; 2]);
                    for (d, b) in def.bodies.iter().zip(&rs.bones) {
                        kg += d.mass as f32;
                        v[0] += d.mass as f32 * b.vel[0];
                        v[1] += d.mass as f32 * b.vel[1];
                    }
                    let v = [v[0] / kg.max(1e-3), v[1] / kg.max(1e-3)];
                    let ground = |x: f32, y: f32, z: f32| self.ground_z(x * UNITS_PER_M, y * UNITS_PER_M, z * UNITS_PER_M).map(|g| g / UNITS_PER_M);
                    if let Some(p) = crate::recover::plan(&def, &sk.reacts, &rs.bones, v, rc.yaw, scale, tick, &ground) {
                        rs.recover = Some(p);
                        rs.since = tick;
                        // (round 28: the server's body is the whole motion, its own steps included: the Rock goes out with no step,
                        // so no game plays the engine's stagger clip under it, which outlasted the recovery and was what the
                        // hand-back blended into, mid-stagger, instead of his idle)
                        return Struck::Rock(crate::impact::Rock { step: 0.0, ..rock }, body.map_or(255, |b| b as u8));
                    }
                }
                // (lost: an ordinary knock-down from where he is)
                rs.recover = None;
                let down = self.start_ragdoll(state, id, &cause);
                if let Some(rs) = state.ext.ragdolls.get_mut(&id) {
                    rs.down_from = 0;
                }
                return if down { Struck::Down } else { Struck::None };
            }
            // already limp (down or dead): pushed (a corpse is pushed only by the gate's strikes, never knocked "up"). (Round 31: a man
            // struck again while he tries has lost it: the knock-down's reflexes from here.)
            if let Some(rs) = state.ext.ragdolls.get_mut(&id) {
                if rs.recover.as_ref().is_some_and(|rc| rc.tries) {
                    rs.recover = None;
                }
            }
            return if self.start_ragdoll(state, id, &cause) { Struck::Down } else { Struck::None };
        }
        let bones = if self.impact_model { sk.start_bones_anim(&def, scale, pos, -yaw, vel, anim_of(state, id)) } else { sk.start_bones(&def, scale, pos, -yaw, vel, false, false) };
        let r = crate::impact::response(&def, &bones, body, [j.x as f64, j.y as f64, j.z as f64]);
        let leg = body.is_some_and(|b| ["Thigh", "Calf", "Foot"].iter().any(|k| def.bodies[b].name.contains(k)));
        if kind == Kind::Npc && crate::active::knocks_down(&def, &bones, &r, leg, yaw, scale) && self.start_ragdoll(state, id, &cause) {
            return Struck::Down;
        }
        let rock = crate::impact::rock(&r);
        // round 25 (recover.rs, gate active::RECOVER): a living human he keeps his feet through a blow over recover::MIN_DV, and the
        // server's body draws it: a ragdoll from his animation pose driven toward the engine's stagger clip, the blow applied, a
        // step to his capture point; handed back at its `until` where the step put him. The Rock event still goes out (the flinch,
        // and the engine's clip under the drawn bones in every game).
        if kind == Kind::Npc && crate::recover::recover() && human && rock.dv >= crate::recover::MIN_DV && !dead && self.impact_model {
            let own = [vel.x / UNITS_PER_M, vel.y / UNITS_PER_M];
            let pv = crate::active::perturbed(own, [r.dv_com[0], r.dv_com[1]]);
            if self.start_ragdoll(state, id, &cause) {
                let tick = state.tick;
                let sk = self.skeletons.get(skel).expect("the struck actor's skeleton");
                let def = sk.def_at(scale);
                let ground = |x: f32, y: f32, z: f32| self.ground_z(x * UNITS_PER_M, y * UNITS_PER_M, z * UNITS_PER_M).map(|g| g / UNITS_PER_M);
                let rs = state.ext.ragdolls.get_mut(&id).unwrap();
                match crate::recover::plan(&def, &sk.reacts, &rs.bones, pv, -yaw, scale, tick, &ground) {
                    Some(mut p) => {
                        // (round 37: where it landed: the reaction follows the blow's height)
                        p.high = body.filter(|&b| b < def.bodies.len()).map_or(crate::recover::HIGH_TORSO, |b| crate::recover::high_of(&def.bodies[b].name));
                        // round 29: his body stays in the pose his animation had (start_bones_anim: what every game drew until the
                        // blow), the blow in its velocities; the targets go from his standing pose into the clip over ENTER_S. (Laid on
                        // the clip's first frame at once, the 1hm stagger's weapon stance, it was 21-46 units from an idle man's arms
                        // in game: the entry pop.)
                        rs.recover = Some(p);
                        rs.down_min = 0;
                        // (round 28: the server's body is the whole motion, its own steps included: the Rock goes out with no step,
                        // so no game plays the engine's stagger clip under it, which outlasted the recovery and was what the
                        // hand-back blended into, mid-stagger, instead of his idle)
                        return Struck::Rock(crate::impact::Rock { step: 0.0, ..rock }, body.map_or(255, |b| b as u8));
                    }
                    None => {
                        // (no plan: he stands as before, the ragdoll undone)
                        state.ext.ragdolls.remove(&id);
                        if let Some(e) = state.entities.get_mut(&id) {
                            e.set(flag::RAGDOLL, false);
                            e.vel = vel;
                        }
                    }
                }
            }
        }
        // the recovery step: an NPC's feet carried `step` along the lurch by its own character controller (walls stop
        // it); a player's body is its own game's (VR: never move a player's head), the numbers go out in the event
        if kind == Kind::Npc && rock.step > 0.0 {
            let d = Vec3::new(crate::dmath::sin(rock.bearing), crate::dmath::cos(rock.bearing), 0.0).scale(rock.step * UNITS_PER_M / rock.secs);
            // one sweep of its controller over the whole step (walls and furniture stop it; the puppets ease it over
            // `secs`, the Rock event's)
            let np = self.move_pure(pos, d.scale(rock.secs / crate::sim::DT), true, crate::sim::DT).0;
            if let Some(e) = state.entities.get_mut(&id) {
                e.pos = np;
            }
        }
        Struck::Rock(rock, body.map_or(255, |b| b as u8))
    }

    fn wakes(&self, pos: Vec3) -> bool {
        let p = m(pos);
        self.wake.iter().any(|(lo, hi)| p.x >= lo.x && p.x <= hi.x && p.y >= lo.y && p.y <= hi.y && p.z >= lo.z && p.z <= hi.z)
    }
    fn door_distance(&self, a: Vec3, b: Vec3, form: u32) -> Option<f32> {
        let ud = self.statics.door_user.get(&form).copied().unwrap_or(crate::cellworld::REACH_MARK | form as u128);
        // the segment sampled every 8 units; the nearest point of any of the door's panels (in this tick's pose) to any sample
        let n = ((b.sub(a).len() / 8.0).ceil() as usize).max(1);
        let mut best: Option<f32> = None;
        for (_, c) in self.pw().colliders.iter() {
            if c.user_data != ud {
                continue;
            }
            for k in 0..=n {
                let t = k as f32 / n as f32;
                let p = m(Vec3::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t, a.z + (b.z - a.z) * t));
                let proj = c.shape().project_point(c.position(), p, false);
                let d = (proj.point - p).length() * UNITS_PER_M;
                best = Some(best.map_or(d, |x| x.min(d)));
            }
        }
        best
    }
    fn probe(&self) -> Option<&dyn crate::nav::probe::Probe> {
        Some(self)
    }
    /// The cell's identity, mixed with the imported skeletons' digest when there are any (a world without them, the
    /// synthetic human only, keeps the cell's own identity).
    fn identity(&self) -> u64 {
        if self.skeletons.digest == 0 && self.races.digest == 0 && self.anims.digest == 0 && self.gates == 0 && self.nav_floor.is_none() && self.drop_links.is_empty() {
            return self.identity;
        }
        let mut b = self.identity.to_le_bytes().to_vec();
        b.extend_from_slice(&self.skeletons.digest.to_le_bytes());
        b.extend_from_slice(&self.races.digest.to_le_bytes());
        b.extend_from_slice(&self.anims.digest.to_le_bytes());
        // the impact gates (server flags, impact::gate): a game's sim never has them set, so a server with
        // --sim-combat-strikes stepped other rules and every game's predicted hash mismatched (sim-ragdoll-stagger,
        // batch-1122-1707: 294 of 408 checks). With them in the identity such a game follows the server instead of
        // predicting. (Mixed in only when set: an ungated world keeps its identity.)
        if self.gates != 0 {
            b.extend_from_slice(&self.gates.to_le_bytes());
        }
        // (r630) the navmesh's floor under missing collision steps other moves than a game's sim (which has none): such a game
        // follows the server there instead of predicting. (Mixed in only when kept: a world whose collision agrees is unchanged.)
        if let Some(f) = &self.nav_floor {
            b.extend_from_slice(&f.digest.to_le_bytes());
        }
        // (r1125) the same for its ways down
        for l in &self.drop_links {
            for v in l.a.iter().chain(&l.b).chain([&l.low]) {
                b.extend_from_slice(&v.to_bits().to_le_bytes());
            }
        }
        xxhash_rust::xxh3::xxh3_64(&b)
    }

    fn push_ragdoll_body(&mut self, state: &mut State, id: EntityId, bone: usize, lin: Vec3, ang: Vec3) -> bool {
        let tick = state.tick;
        let Some(r) = state.ext.ragdolls.get_mut(&id) else { return false };
        let Some(sk) = self.skeletons.get(r.skel) else { return false };
        let def = sk.def_at(r.scale());
        let (Some(d), Some(b)) = (def.bodies.get(bone), r.bones.get_mut(bone)) else { return false };
        let f = |v: [f64; 3]| [v[0] as f32, v[1] as f32, v[2] as f32];
        let fr = d.inertia_frame;
        ragdoll_rules::apply_impulse(b, d.mass as f32, f(d.inertia), [fr[0] as f32, fr[1] as f32, fr[2] as f32, fr[3] as f32], [lin.x, lin.y, lin.z], [ang.x, ang.y, ang.z]);
        if r.rest {
            r.rest = false;
            r.still = 0;
            r.since = tick;
            r.mark = crate::state::RagdollState::centroid(&r.bones);
            r.mark_at = tick;
        }
        true
    }

    fn start_ragdoll(&mut self, state: &mut State, id: EntityId, cause: &Cause) -> bool {
        let Some(e) = state.entities.get(&id) else { return false };
        let race = state.ext.races.get(&id).and_then(|r| self.races.get(*r));
        let (mass, flags) = race.map_or((1.0, 0), |r| (r.mass, r.flags));
        let knock = matches!(cause, Cause::Knock { .. } | Cause::Impact { .. });
        if knock && !ragdoll_rules::can_knock(flags, e.has(flag::DEAD)) {
            return false;
        }
        let (heading, move_vel) = (e.yaw, e.vel);
        let tick = state.tick;
        if let Some(r) = state.ext.ragdolls.get_mut(&id) {
            // already limp: the push goes on the moving ragdoll and wakes it; a death makes it a corpse; a second
            // knock-down restarts the down time (the knock state's lead-in again)
            let Some(sk) = self.skeletons.get(r.skel) else { return false };
            let feet = r.bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
            let def = sk.def_at(r.scale());
            match cause {
                Cause::Knock { .. } | Cause::Impact { .. } => {
                    self.knock_push(&def, &mut r.bones, &sk.parts, feet, cause);
                    if self.impact_model && r.knocked {
                        // (a second blow: its own floor from now, never less than what was left of the first's)
                        let left = (r.since + r.down_min as u64).saturating_sub(tick);
                        r.down_min = down_min_ticks(&def, &r.bones).max(left.min(u16::MAX as u64) as u16);
                    }
                }
                Cause::Death { .. } if self.impact_model => Self::death_strike(&def, &mut r.bones, cause),
                Cause::Death { .. } => ragdoll_rules::death_push(&mut r.bones, &sk.parts, cause, mass),
            }
            // (round 20) a blow on a man already down (not getting up) continues his knock-down: its start is kept, and the down
            // time ends by CHAIN_DOWN_MAX from it, as the engine's own timer does; a knock in the get-up (or from standing) starts one
            if knock && r.knocked && r.getup_until == 0 && !r.rest {
                if r.down_from == 0 {
                    r.down_from = r.since.max(1); // (0 is "none": a knock-down at tick 0 counts from tick 1)
                }
            } else {
                r.down_from = 0;
            }
            if r.rest || knock {
                r.mark = crate::state::RagdollState::centroid(&r.bones);
                r.mark_at = tick;
                r.since = tick;
            }
            r.down_min = ragdoll_rules::chain_floor(r.down_min, r.since, r.down_from, crate::sim::DT);
            r.rest = false;
            r.still = 0;
            r.knocked &= knock;
            r.getup_until = 0; // (knocked or killed again while getting up: limp again)
            return true;
        }
        let skel = self.skeletons.for_race(race.map(|r| r.skel.as_str()));
        let Some(sk) = self.skeletons.get(skel) else { return false };
        // the bind pose where the actor stands, facing its heading (Skyrim's heading turns clockwise: -yaw about Z),
        // moving with the actor, then the engine's push for the cause (docs/re/RAGDOLL.md)
        // at the actor's scale (its 3D root's: the bones hang from it), the skeleton's lengths times it
        let scale = state.ext.races.scale(id);
        let def = sk.def_at(scale);
        // with the impact model: the race's standing pose (its idle clip's first frame, ragdoll.md "Start pose"), its
        // lowest collider on the floor; without: the bind pose (arms out), lifted out of the floor (Skeleton::lift)
        let mut bones = if self.impact_model { sk.start_bones_anim(&def, scale, e.pos, -e.yaw, e.vel, anim_of(state, id)) } else { sk.start_bones(&def, scale, e.pos, -e.yaw, e.vel, false, false) };
        match cause {
            Cause::Knock { .. } | Cause::Impact { .. } => {
                // (the feet as a ragdoll already down measures them: its lowest body, so a push is the same either way)
                let feet = bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
                self.knock_push(&def, &mut bones, &sk.parts, feet, cause);
                // (a man on his feet pivots about them: impact::pin_feet, once all of this tick's blows are in: post_step)
            }
            Cause::Death { hit_dir, .. } => {
                // Actor::Kill's push goes along the actor's heading when it stands still; under the impact model a
                // standing actor's heading is taken from the killing blow (ours: a man facing his killer otherwise
                // slumps onto him, now that the blow itself is a strike by mass and no longer the engine's 16 m/s)
                let heading = if self.impact_model && hit_dir.x * hit_dir.x + hit_dir.y * hit_dir.y > 1e-6 { crate::dmath::atan2(hit_dir.x, hit_dir.y) } else { heading };
                ragdoll_rules::kill_push(&mut bones, move_vel, heading);
                if self.impact_model {
                    Self::death_strike(&def, &mut bones, cause);
                } else {
                    ragdoll_rules::death_push(&mut bones, &sk.parts, cause, mass);
                }
            }
        }
        let floor = if knock && self.impact_model { down_min_ticks(&def, &bones) } else { 0 };
        // round 31 (ragdoll.md "Round 31"; gates active + recover): a living man knocked off his feet first tries to keep them
        let tried = if knock && e.kind == Kind::Npc && !e.has(flag::DEAD) { self.plan_try(sk, &def, &bones, heading, [move_vel.x / UNITS_PER_M, move_vel.y / UNITS_PER_M], scale, tick) } else { None };
        let mut rs = crate::state::RagdollState::new(skel, tick, knock, bones);
        rs.scale = scale;
        rs.down_min = floor;
        rs.recover = tried;
        state.ext.ragdolls.insert(id, rs);
        let e = state.entities.get_mut(&id).unwrap();
        e.set(flag::RAGDOLL, true);
        // out of its furniture: KnockExplosion's StopInteractingQuick (+0x637260) on an actor in a sit state (the knock path,
        // docs/re/RAGDOLL.md 2); every game's puppet follows the flag (none re-seats a ragdoll)
        e.set(flag::SEATED, false);
        e.vel = Vec3::ZERO;
        true
    }

    fn sync(&mut self, state: &State) {
        self.start.clear();
        self.pre.clear();
        self.npcs = state.entities.iter().filter(|(_, e)| e.kind == Kind::Npc && charproxy::npc_controller_on()).map(|(&id, _)| id).collect();
        // A hinged door blocks where its model's own Open/Close animation has put it (NIF keyframes, Hermite between keys, one second long, the
        // same length as the sim's door busy time): its panels are turned about the hinge to that angle. A door with no animation data stops
        // blocking while open. Both are functions of the door entity (OPEN, last toggle) alone, so they are in the state hash already.
        let before = std::mem::take(&mut self.open);
        let mut want: BTreeMap<u32, f32> = BTreeMap::new();
        for e in state.entities.values() {
            if e.kind != Kind::Door {
                continue;
            }
            let Some(&u) = self.statics.door_user.get(&e.form) else { continue };
            if e.has(flag::DISABLED) {
                self.open.push(u); // (r970) a door a script took away blocks nobody (`add_disabled_statics`' rule for the rest)
                continue;
            }
            match self.statics.swing.get(&e.form).filter(|_| !crate::sim::open_passes(e, state.tick)) {
                Some(sw) => {
                    let start = e.ai.until.saturating_sub(crate::sim::DOOR_BUSY_TICKS);
                    let secs = if e.ai.until == 0 { 1.0e9 } else { state.tick.saturating_sub(start) as f32 * crate::sim::DT };
                    let ang = sw.anim.angle(e.has(flag::OPEN), secs);
                    if ang != 0.0 {
                        want.insert(e.form, ang);
                    }
                }
                None if e.has(flag::OPEN) => self.open.push(u),
                None => {}
            }
        }
        self.add_disabled_statics(state);
        self.open.extend(self.held_open.iter().copied());
        self.open.sort_unstable();
        if self.open != before {
            self.coll_rev += 1; // (r815) what a move collides with changed
        }
        self.wake_around_changes(&before);
        if want != self.door_angle {
            self.coll_rev += 1; // (r815) a door panel turned
            if want.is_empty() {
                self.own = None;
            } else {
                let statics = &self.statics;
                let own = self.own.get_or_insert_with(|| {
                    let mut w = PhysicsWorld::new();
                    w.gravity = statics.pw.gravity;
                    w.integration_parameters = statics.pw.integration_parameters;
                    w.colliders = statics.pw.colliders.clone();
                    w.broad_phase = statics.pw.broad_phase.clone();
                    w
                });
                // every swinging door the private copy has or needs: moved to its angle, or back to closed
                let forms: std::collections::BTreeSet<u32> = want.keys().chain(self.door_angle.keys()).copied().collect();
                for f in forms {
                    if want.get(&f) == self.door_angle.get(&f) {
                        continue;
                    }
                    let sw = &statics.swing[&f];
                    let turn = turn_pose(want.get(&f).copied().unwrap_or(0.0), sw.hinge[0], sw.hinge[1]);
                    for &h in &sw.panels {
                        let base = statics.pw.colliders[h].position().to_owned();
                        own.colliders[h].set_position(turn * base);
                    }
                }
                own.step();
                self.own_loose = true;
            }
            self.door_angle = want;
        } else if self.own_loose {
            // the doors have stopped: a fresh build of the same world (a tighter broad phase than the in-place moves left)
            let statics = &self.statics;
            let mut w = PhysicsWorld::new();
            w.gravity = statics.pw.gravity;
            w.integration_parameters = statics.pw.integration_parameters;
            let mut turned: BTreeMap<(u32, u32), Pose> = BTreeMap::new();
            for (f, a) in &self.door_angle {
                let sw = &statics.swing[f];
                let turn = turn_pose(*a, sw.hinge[0], sw.hinge[1]);
                for &h in &sw.panels {
                    turned.insert(h.into_raw_parts(), turn * statics.pw.colliders[h].position().to_owned());
                }
            }
            for (h, c) in statics.pw.colliders.iter() {
                let mut c = c.clone();
                if let Some(p) = turned.get(&h.into_raw_parts()) {
                    c.set_position(*p);
                }
                w.insert_collider(c, None);
            }
            w.step();
            self.own = Some(w);
            self.own_loose = false;
            self.coll_rev += 1; // (r815) a fresh build: its broad phase is not the in-place one's
        }
        for e in state.entities.values() {
            if matches!(e.kind, Kind::Player | Kind::Npc) && !e.has(flag::DEAD) && !e.has(flag::RAGDOLL) {
                self.start.insert(e.id, e.pos);
            }
        }
    }

    fn move_character(&mut self, id: EntityId, pos: Vec3, vel: Vec3, ground: bool, dt: f32) -> (Vec3, Vec3, bool) {
        // computed ahead this tick with exactly these inputs (the function is pure given the tick's `sync`): the same result
        let (r, void) = match self.pre.get(&id) {
            Some((key, r, v)) if *key == move_key(pos, vel, ground, dt) => {
                PREFETCH[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (*r, *v)
            }
            pre => {
                if pre.is_some() {
                    PREFETCH[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                self.move_memo(id, pos, vel, ground, dt)
            }
        };
        if void {
            VOID_HOLDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.void_held.insert(id) {
                self.void_news.push((id, pos));
            }
        }
        r
    }

    fn void_holds(&mut self) -> Vec<(EntityId, Vec3)> {
        std::mem::take(&mut self.void_news)
    }

    fn ground_within(&self, p: Vec3, depth: f32) -> Option<bool> {
        let from = p.z + VOID_LIFT;
        // (r630) the navmesh's floor where the collision has none (`with_nav_floor`) is ground too
        Some(self.ground_z(p.x, p.y, from).is_some_and(|z| from - z <= depth + VOID_LIFT) || self.nav_floor_at(p.x, p.y, from).is_some_and(|h| from - h <= depth + VOID_LIFT))
    }

    fn floor_under(&self, p: Vec3, lift: f32, depth: f32) -> Option<f32> {
        self.ground_z(p.x, p.y, p.z + lift).filter(|z| p.z - z <= depth)
    }

    fn covers(&self, p: Vec3) -> bool {
        self.in_extent(p)
    }

    fn prefetch_moves(&mut self, reqs: &[crate::world::MoveReq]) {
        let threads = move_threads();
        if threads <= 1 || reqs.len() < 2 {
            return;
        }
        // (r815, SK_STUCK_MOVE_MEMO) a move the memo answers is not swept again on a thread
        let kept: Vec<crate::world::MoveReq>;
        let reqs = if stuck_move_memo_on() {
            kept = reqs.iter().filter(|&&(id, pos, vel, ground, dt)| self.memo_of(id, pos, vel, ground, dt).is_none()).copied().collect();
            if kept.len() < 2 {
                return;
            }
            &kept[..]
        } else {
            reqs
        };
        // every move against the static world and this tick's door poses only (characters don't collide with each other
        // here), so each is a pure function of its own inputs: computing them on several threads can't change a result.
        // each thread takes the next move off a shared counter: a move against a wall costs ten of one in the open
        let next = std::sync::atomic::AtomicUsize::new(0);
        let this = &*self;
        let done: Vec<Vec<(EntityId, [u32; 8], Moved, bool)>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..threads.min(reqs.len()))
                .map(|_| {
                    sc.spawn(|| {
                        let mut out = Vec::new();
                        loop {
                            let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(&(id, pos, vel, ground, dt)) = reqs.get(k) else { break };
                            let (r, v) = charproxy::for_body(this.npcs.contains(&id), || this.move_checked(pos, vel, ground, dt));
                            MOVES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            out.push((id, move_key(pos, vel, ground, dt), r, v));
                        }
                        out
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let memo = stuck_move_memo_on();
        for (id, key, r, v) in done.into_iter().flatten() {
            if memo {
                self.memo.insert(id, (key, self.coll_rev, r, v)); // (r815)
            }
            self.pre.insert(id, (key, r, v));
        }
    }

    fn ray_hit(&mut self, a: Vec3, b: Vec3) -> Option<f32> {
        let d = b.sub(a);
        let len = d.len();
        if len <= 0.0 {
            return None;
        }
        let ray = Ray::new(m(a), Vector::new(d.x / len, d.y / len, d.z / len));
        let (open, sight_open) = (&self.open, &self.sight_open);
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data) && door_pass(sight_open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_SIGHT, G_SIGHT, InteractionTestMode::And)).predicate(&pred);
        self.pw().cast_ray(&ray, len / UNITS_PER_M, true, filter).map(|(_, toi)| toi * UNITS_PER_M / len)
    }

    fn line_of_sight(&mut self, a: Vec3, b: Vec3) -> bool {
        let d = b.sub(a);
        let len = d.len();
        if len <= 0.0 {
            return true;
        }
        let ray = Ray::new(m(a), Vector::new(d.x / len, d.y / len, d.z / len));
        let (open, sight_open) = (&self.open, &self.sight_open);
        let pred = |_h: ColliderHandle, c: &Collider| door_pass(open, c.user_data) && door_pass(sight_open, c.user_data);
        let filter = QueryFilter::default().groups(InteractionGroups::new(G_SIGHT, G_SIGHT, InteractionTestMode::And)).predicate(&pred);
        self.pw().cast_ray(&ray, len / UNITS_PER_M, true, filter).is_none()
    }

    fn post_step(&mut self, state: &mut State) {
        let items: Vec<EntityId> = state.entities.values().filter(|e| e.has(flag::DYNAMIC)).map(|e| e.id).collect();
        self.finish_getups(state);
        self.apply_grips(state);
        let dolls = self.ragdolls_to_step(state, &items);
        if items.is_empty() && dolls.is_empty() {
            return;
        }
        // this tick's world, built fresh from the state: the static colliders near the moving bodies (in the statics'
        // order), then this tick's bodies in id order (items, then ragdolls). A function of (cell, state) alone, so
        // rewinds stay exact.
        let mut w = PhysicsWorld::new();
        w.gravity = self.statics.pw.gravity;
        w.integration_parameters = self.statics.pw.integration_parameters;
        let mut sub = 1;
        if !dolls.is_empty() {
            // ragdolls: 16 solver iterations and two half steps per tick (the second half step keeps the first's
            // contact warm start; measured in tests/ragdoll.rs against one step: smaller transients past the limits and
            // fewer limbs left pinned past a limit at rest)
            crate::ragdoll::tune(&mut w.integration_parameters);
            sub = RAGDOLL_SUBSTEPS;
            w.integration_parameters.dt = crate::sim::DT / RAGDOLL_SUBSTEPS as f32;
        }
        let (mut lo, mut hi) = (Vector::splat(f32::INFINITY), Vector::splat(f32::NEG_INFINITY));
        let mut grow = |p: Vec3, r: f32| {
            let c = m(p);
            let r = r / UNITS_PER_M;
            lo = lo.min(c - Vector::splat(r));
            hi = hi.max(c + Vector::splat(r));
        };
        for &id in &items {
            let e = &state.entities[&id];
            grow(e.pos, 64.0 + e.vel.len() * crate::sim::DT * 2.0);
        }
        for (&id, &from) in &self.start {
            if let Some(e) = state.entities.get(&id) {
                grow(from, BODY_H);
                grow(e.pos, BODY_H);
            }
        }
        for &id in &dolls {
            for b in &state.ext.ragdolls[&id].bones {
                let v = crate::dmath::sqrt(b.vel[0] * b.vel[0] + b.vel[1] * b.vel[1] + b.vel[2] * b.vel[2]);
                grow(u(Vector::new(b.pos[0], b.pos[1], b.pos[2])), 35.0 + v * UNITS_PER_M * crate::sim::DT * 2.0);
            }
        }
        for (h, a, b) in &self.statics.aabbs {
            if a.x <= hi.x && b.x >= lo.x && a.y <= hi.y && b.y >= lo.y && a.z <= hi.z && b.z >= lo.z {
                w.insert_collider(self.statics.pw.colliders[*h].clone(), None);
            }
        }
        let mut bodies: Vec<(EntityId, RigidBodyHandle)> = Vec::with_capacity(items.len());
        for &id in &items {
            let e = &state.entities[&id];
            let rot = Rotation::from_xyzw(e.rot[0], e.rot[1], e.rot[2], e.rot[3]);
            let rb = RigidBodyBuilder::dynamic().pose(Pose::from_parts(m(e.pos), rot)).linvel(m(e.vel)).angvel(Vector::new(e.angvel.x, e.angvel.y, e.angvel.z)).build();
            let h = w.insert_body(rb);
            let half = Vector::new(ITEM_HALF[0] / UNITS_PER_M, ITEM_HALF[1] / UNITS_PER_M, ITEM_HALF[2] / UNITS_PER_M);
            let groups = InteractionGroups::new(G_DYN, G_ITEMS | G_DYN | G_MOVER, InteractionTestMode::And);
            match crate::impact::prop_shape(e.form).filter(|_| self.gates & crate::impact::gate::ROLLING_PROPS != 0) {
                // a rolling prop (gated): a cylinder (Rapier's axis: the body's Y) of its own mass; staves on stone roll
                // with friction 0.5 and a little rolling resistance (ours)
                Some(sh) => {
                    let vol = core::f32::consts::PI * sh.radius * sh.radius * 2.0 * sh.half_h;
                    w.insert_collider(ColliderBuilder::cylinder(sh.half_h, sh.radius).density(sh.kg / vol).friction(0.5).restitution(crate::impact::PROP_E).collision_groups(groups).build(), Some(h));
                    w.bodies[h].set_angular_damping(PROP_ROLL_DAMPING);
                }
                None => {
                    w.insert_collider(ColliderBuilder::cuboid(half.x, half.y, half.z).density(400.0).friction(0.6).restitution(0.1).collision_groups(groups).build(), Some(h));
                }
            }
            bodies.push((id, h));
        }
        // a man knocked off his feet this tick pivots about them (impact::pin_feet, round 8): the floor stops his feet as
        // far as its friction holds them, once every blow of the tick is in (the blows add; the floor's answer is not
        // linear, so it is taken once, on their sum: the same bones in any order). Upright: his head as high over his
        // lowest body as in the standing pose's 3/4 (a man already down and struck again slides, nothing pins him).
        if self.impact_model {
            for &id in &dolls {
                let tick = state.tick;
                let r = state.ext.ragdolls.get_mut(&id).unwrap();
                if !r.knocked || r.since != tick {
                    continue;
                }
                let Some(sk) = self.skeletons.get(r.skel) else { continue };
                let def = sk.def_at(r.scale());
                let low = r.bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
                let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                let tall = stand.iter().map(|b| b.pos[2]).fold(f32::NEG_INFINITY, f32::max) - stand.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
                let high = r.bones.iter().map(|b| b.pos[2]).fold(f32::NEG_INFINITY, f32::max);
                if high - low >= 0.75 * tall {
                    crate::impact::pin_feet(&def, &mut r.bones, low);
                }
            }
        }
        let mut limp: Vec<(EntityId, crate::ragdoll::Ragdoll)> = Vec::with_capacity(dolls.len());
        for &id in &dolls {
            let r = &state.ext.ragdolls[&id];
            let sk = self.skeletons.get(r.skel).expect("a ragdoll's skeleton is in its world (ragdolls_to_step)");
            limp.push((id, sk.def_at(r.scale()).insert(&mut w, &r.bones, &sk.near)));
        }
        // resting ragdolls in this tick's region stay as fixed shapes: an item lying on or against a corpse keeps its
        // support (it lost it the tick the corpse rested, moved, and woke it: the inn corpse woke every 28 ticks)
        for r in state.ext.ragdolls.values() {
            if !r.rest {
                continue;
            }
            let Some(sk) = self.skeletons.get(r.skel) else { continue };
            let near = r.bones.iter().any(|b| {
                let p = Vector::new(b.pos[0], b.pos[1], b.pos[2]);
                p.x >= lo.x - 0.5 && p.x <= hi.x + 0.5 && p.y >= lo.y - 0.5 && p.y <= hi.y + 0.5 && p.z >= lo.z - 0.5 && p.z <= hi.z + 0.5
            });
            if near {
                sk.def_at(r.scale()).insert_fixed(&mut w, &r.bones);
                if sub == 1 {
                    // the same contact handling as when the corpse is awake (an item lying on it is pushed out of its
                    // shapes the same way whether it rests or not: with the default step it was nudged > ITEM_CALM_LIN
                    // each time the corpse rested, and woke it)
                    crate::ragdoll::tune(&mut w.integration_parameters);
                    sub = RAGDOLL_SUBSTEPS;
                    w.integration_parameters.dt = crate::sim::DT / RAGDOLL_SUBSTEPS as f32;
                }
            }
        }
        // characters sweep through the step as kinematic capsules, from where they started this tick to where they are
        for (&id, &from) in &self.start {
            // (round 21: an actor that went limp this tick, after the sync saw him standing (a combat kill or knock-down, a
            // feature's: not an input's), is no capsule any more. His own capsule swept inside his new ragdoll in its first step
            // and threw his feet 0.48 -> 1.39 m apart and his hands out to 1.37 m in 0.15 s: the kill's arms-out, legs-split start)
            if state.ext.ragdolls.contains_key(&id) {
                continue;
            }
            let Some(e) = state.entities.get(&id) else { continue };
            let h = w.insert_body(RigidBodyBuilder::kinematic_position_based().pose(Pose::from_translation(m(Vec3::new(from.x, from.y, from.z + self.centre)))).build());
            let groups = InteractionGroups::new(G_MOVER, G_DYN, InteractionTestMode::And);
            w.insert_collider(ColliderBuilder::new(self.capsule.clone()).collision_groups(groups).build(), Some(h));
            w.bodies[h].set_next_kinematic_translation(m(Vec3::new(e.pos.x, e.pos.y, e.pos.z + self.centre)));
        }
        // muscle tone (tone.rs, the impact model's): a knocked-down man braces for TONE_FADE_S after the blow, his joints
        // sprung toward the pose he stood in, before each substep from that substep's bodies
        // (the third field: the get-up blend's held body, the pelvis: see below)
        let mut tones: Vec<(usize, crate::tone::ToneDef, f32, Option<usize>)> = vec![];
        // the legs give (tone::buckle, round 7): (limp index, the legs, the head, the body's kg, the share)
        let mut buckles: Vec<(usize, [usize; 5], usize, f32, f32)> = vec![];
        // the active layer's (limp index, rig, seconds since the blow, the standing head's height over the lowest body)
        let mut actives: Vec<(usize, crate::active::Rig, f32, f32)> = vec![];
        // round 35: the lying layer's (limp index, rig, seconds since the blow, seconds left before the lay-in) and the corpses settling
        // out of a heap (limp index, rig)
        let mut lifes: Vec<(usize, crate::active::Rig, f32, f32)> = vec![];
        let mut settles: Vec<(usize, crate::active::Rig)> = vec![];
        // round 25, recover.rs: the recovering bodies (limp index, rig, the recovery, seconds since the blow, the clip's pose now)
        let mut recovers: Vec<(usize, crate::active::Rig, crate::recover::Recover, (f32, f32), Vec<Bone>, Option<[[f32; 2]; 2]>, Vec<Bone>)> = vec![];
        let mut lost: Vec<EntityId> = vec![];
        if self.impact_model {
            for (li, (id, _)) in limp.iter().enumerate() {
                let r = &state.ext.ragdolls[id];
                if let Some(rc) = &r.recover {
                    let sk = self.skeletons.get(r.skel).expect("a stepped ragdoll's skeleton");
                    let def = sk.def_at(r.scale());
                    let secs = state.tick.saturating_sub(r.since) as f32 * crate::sim::DT;
                    let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                    let pos: Vec<[f32; 3]> = r.bones.iter().map(|b| b.pos).collect();
                    // (round 30: a fighter's stance, his combat idle, is the pose he enters from and is handed back in)
                    let stance = sk.stance(stance_of(state, *id));
                    match (sk.reacts.get(crate::recover::CLIPS[rc.clip as usize]), crate::active::Rig::new(&def, &stand)) {
                        (Some(samples), Some(rig)) => {
                            let tg = crate::recover::targets(&def, samples, stance, rc, secs, r.scale());
                            // (round 31: a try is lost at its end, or sooner when it is lost as a recovery is)
                            if (rc.tries && state.tick >= rc.until) || crate::recover::lost(&rig, rc, secs, &pos, &tg, r.scale()) {
                                lost.push(*id);
                            } else {
                                let total = rc.until.saturating_sub(r.since) as f32 * crate::sim::DT;
                                let feet0 = crate::recover::feet_at_start(&def, samples, stance, rc, r.scale());
                                // (round 29: the pose he is handed back in: where the steps land, the planted feet's turn)
                                let end_tg = crate::recover::targets(&def, samples, stance, rc, total, r.scale());
                                recovers.push((li, rig, rc.clone(), (secs, total), tg, feet0, end_tg));
                            }
                        }
                        _ => lost.push(*id),
                    }
                    continue;
                }
                let secs = state.tick.saturating_sub(r.since) as f32 * crate::sim::DT;
                let b = crate::tone::buckle(secs);
                // (round 23: a living man's legs are the active layer's, active.rs; a corpse keeps the buckle)
                let reflexes = r.knocked && crate::active::active() && self.skeletons.get(r.skel).is_some_and(|s| s.path.starts_with("actors/character/"));
                if b > 0.0 && (r.knocked || crate::tone::BUCKLE_CORPSE) && r.getup_until == 0 && !reflexes {
                    let sk = self.skeletons.get(r.skel).expect("a stepped ragdoll's skeleton");
                    let def = sk.def_at(r.scale());
                    let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                    // only while he is still up: his head over his calves by 0.6 of his standing pose's and his trunk
                    // within 45 deg of upright (a man struck where he lies, on the level or across a ledge, has no legs
                    // under him to give; a corpse has no muscles)
                    let tall = |b: &[crate::state::Bone], l: &[usize; 5]| b[sk.head].pos[2] - b[l[2]].pos[2].min(b[l[4]].pos[2]);
                    let trunk_up = |b: &[crate::state::Bone]| {
                        let d = [b[sk.head].pos[0] - b[sk.root].pos[0], b[sk.head].pos[1] - b[sk.root].pos[1], b[sk.head].pos[2] - b[sk.root].pos[2]];
                        d[2] >= 0.7071 * crate::dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2])
                    };
                    // (the human skeleton's: a troll's knees, across a ledge, were driven into their stops)
                    let human = sk.path.starts_with("actors/character/");
                    if let Some(legs) = crate::tone::buckle_legs(&def, sk.root).filter(|l| human && trunk_up(&r.bones) && tall(&r.bones, l) >= 0.6 * tall(&stand, l)) {
                        let kg: f32 = def.bodies.iter().map(|b| b.mass as f32).sum();
                        buckles.push((li, legs, sk.head, kg, if r.knocked { b } else { b * crate::tone::BUCKLE_CORPSE_SHARE }));
                    }
                }
                if !r.knocked || r.down_min == 0 {
                    // round 35 (active::corpse_settle): a corpse left in a heap (the seat up over a trunk that is down) lets go flat
                    if !r.knocked && crate::active::settle_on() && secs > 1.0 && secs < crate::active::CORPSE_SETTLE_MAX_S {
                        if let Some(sk) = self.skeletons.get(r.skel).filter(|s| s.path.starts_with("actors/character/")) {
                            let def = sk.def_at(r.scale());
                            let pos: Vec<[f32; 3]> = r.bones.iter().map(|b| b.pos).collect();
                            let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                            if let Some(rig) = crate::active::Rig::new(&def, &stand).filter(|g| crate::active::heap(g, &pos, r.scale())) {
                                settles.push((li, rig));
                            }
                        }
                    }
                    continue;
                }
                let sk = self.skeletons.get(r.skel).expect("a stepped ragdoll's skeleton");
                let def = sk.def_at(r.scale());
                // the get-up blend (tone::getup_tone): lying, in the last GETUP_BLEND_S of his time down, his joints are drawn
                // into the get-up clip's first frame (the side he lies on), so the engine's get-up starts where the stream
                // leaves him, on every screen
                let down = state.tick.saturating_sub(r.since);
                let g = crate::tone::getup_tone(down, r.down_min);
                if g > 0.0 {
                    let back = ragdoll_rules::on_back(&r.bones, sk.spine);
                    if let Some(pose) = sk.getup_bones(&def, r.scale(), back) {
                        let span = |b: &[crate::state::Bone]| b.iter().map(|x| x.pos[2]).fold(f32::NEG_INFINITY, f32::max) - b.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min);
                        let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                        let lying = 1.0 - crate::tone::upright(span(&r.bones) / span(&stand).max(1e-3));
                        if lying > 0.0 {
                            tones.push((li, crate::tone::tone_def(&def, &pose), g * lying, Some(sk.root)));
                            continue;
                        }
                    }
                }
                // the active layer (round 23, active.rs): a living human catches his balance, then protects himself, then lets go;
                // it replaces the brace and the buckle for him (a beast keeps them)
                // round 25 (active layer): once he is down, a slow settle toward the get-up clip's first frame for the side he lies on (the
                // engine's own lying pose: limbs down, not the reflexes' last aims left in the air), at LYING_SETTLE of the get-up blend's
                // strength, the pelvis held where it lies (no crawl)
                if crate::active::active() && r.getup_until == 0 && sk.path.starts_with("actors/character/") {
                    let span = |b: &[crate::state::Bone]| b.iter().map(|x| x.pos[2]).fold(f32::NEG_INFINITY, f32::max) - b.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min);
                    let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                    let lying = 1.0 - crate::tone::upright(span(&r.bones) / span(&stand).max(1e-3));
                    let secs = down as f32 * crate::sim::DT;
                    if lying > 0.8 && secs > crate::active::LYING_SETTLE_FROM_S {
                        let back = ragdoll_rules::on_back(&r.bones, sk.spine);
                        if let Some(pose) = sk.getup_bones(&def, r.scale(), back) {
                            let ramp = ((secs - crate::active::LYING_SETTLE_FROM_S) / crate::active::LYING_SETTLE_RAMP_S).clamp(0.0, 1.0);
                            tones.push((li, crate::tone::tone_def(&def, &pose), crate::active::LYING_SETTLE * lying * ramp, Some(sk.root)));
                            // round 35 (active::lying_life): and on top of the settle, a live man lying: the roll off a heap, the
                            // knee drawn, the arm in, the head lifted, until the get-up's lay-in (its lead before his floor)
                            if let Some(rig) = crate::active::Rig::new(&def, &stand).filter(|_| crate::active::life()) {
                                let lead = if crate::tone::lays_in(r.scale()) { crate::tone::GETUP_LAY_IN_S.max(crate::tone::GETUP_BLEND_S) } else { crate::tone::GETUP_BLEND_S };
                                let left = r.down_min as f32 * crate::sim::DT - lead - secs;
                                lifes.push((li, rig, secs, left));
                            }
                            continue;
                        }
                    }
                }
                if crate::active::active() && r.getup_until == 0 && sk.path.starts_with("actors/character/") {
                    let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                    if let Some(rig) = crate::active::Rig::new(&def, &stand) {
                        let head0 = stand[rig.head].pos[2] - stand.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min);
                        actives.push((li, rig, down as f32 * crate::sim::DT, head0));
                        continue;
                    }
                }
                let s = crate::tone::tone(crate::tone::dv_of_floor(r.down_min), down as f32 * crate::sim::DT);
                if s <= 0.0 {
                    continue;
                }
                let stand = sk.start_bones(&def, r.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                // only while he is still up (tone::upright: a man struck where he lies does not stiffen into his standing
                // shape; the tone goes as he comes down)
                let span = |b: &[crate::state::Bone]| b.iter().map(|x| x.pos[2]).fold(f32::NEG_INFINITY, f32::max) - b.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min);
                let s = s * crate::tone::upright(span(&r.bones) / span(&stand).max(1e-3));
                if s <= 0.0 {
                    continue;
                }
                let mut td = crate::tone::tone_def(&def, &stand);
                // (the knees and hips let go first: tone::LEG_TONE_FADE_S)
                if let Some(legs) = crate::tone::buckle_legs(&def, sk.root).filter(|_| crate::tone::BUCKLE && sk.path.starts_with("actors/character/")) {
                    let f = (1.0 - down as f32 * crate::sim::DT / crate::tone::LEG_TONE_FADE_S).clamp(0.0, 1.0);
                    for (ji, j) in def.joints.iter().enumerate() {
                        if crate::tone::is_leg_joint(j, &legs) {
                            td.k[ji] *= f;
                            td.c[ji] *= f;
                        }
                    }
                }
                tones.push((li, td, s, None));
            }
        }
        // a lost recovery (past 45 deg, or left behind by the step) is a knock-down from here: the blow's floor from his bodies now
        for id in &lost {
            let Some(r) = state.ext.ragdolls.get_mut(id) else { continue };
            // (round 31: a try was a knock-down from its first tick, its floor the blow's: kept, at least LOST_DOWN_S)
            if r.recover.take().is_some_and(|rc| rc.tries) {
                r.down_min = r.down_min.max((crate::recover::LOST_DOWN_S / crate::sim::DT) as u16);
                continue;
            }
            if let Some(sk) = self.skeletons.get(r.skel) {
                let def = sk.def_at(r.scale());
                r.down_min = down_min_ticks(&def, &r.bones).max((crate::recover::LOST_DOWN_S / crate::sim::DT) as u16);
            }
        }
        for _ in 0..sub {
            let mut done: Vec<usize> = Vec::with_capacity(tones.len() + buckles.len());
            for (li, td, s, hold) in &tones {
                let (id, rd) = &limp[*li];
                let r = &state.ext.ragdolls[id];
                let sk = self.skeletons.get(r.skel).expect("a stepped ragdoll's skeleton");
                let def = sk.def_at(r.scale());
                let rot: Vec<[f32; 4]> = rd.bodies.iter().map(|&h| {
                    let q = w.bodies[h].rotation();
                    [q.x, q.y, q.z, q.w]
                }).collect();
                let av: Vec<[f32; 3]> = rd.bodies.iter().map(|&h| {
                    let a = w.bodies[h].angvel();
                    [a.x, a.y, a.z]
                }).collect();
                let mut t = crate::tone::torques(&def, td, *s, &rot, &av);
                if let Some(&(_, legs, head, kg, bs)) = buckles.iter().find(|x| x.0 == *li) {
                    let com: Vec<[f32; 3]> = rd.bodies.iter().map(|&h| {
                        let c = w.bodies[h].center_of_mass();
                        [c.x, c.y, c.z]
                    }).collect();
                    crate::tone::buckle_torques(&legs, head, &com, kg, bs, &mut t);
                }
                done.push(*li);
                for (&h, tq) in rd.bodies.iter().zip(&t) {
                    let b = &mut w.bodies[h];
                    b.reset_torques(false);
                    b.add_torque(Vector::new(tq[0], tq[1], tq[2]), false);
                }
                // the get-up blend moves his limbs, not him: the floor holds his pelvis where it lies (its level speed and
                // its turn about the vertical zeroed before each substep; it may still settle or lift with the limbs).
                // Without the hold the limbs' sweep against the floor's friction crawled a lying man 0.1-0.9 m.
                if let Some(root) = *hold {
                    if let Some(&h) = rd.bodies.get(root) {
                        let b = &mut w.bodies[h];
                        let v = b.linvel();
                        b.set_linvel(Vector::new(0.0, 0.0, v.z), false);
                        let a = b.angvel();
                        b.set_angvel(Vector::new(a.x, a.y, 0.0), false);
                    }
                }
            }
            // round 35: the lying man's life and the corpse's settle, added to the tone's torques set above
            for (li, rig, secs, left) in &lifes {
                let rd = &limp[*li].1;
                let get = |f: &dyn Fn(&RigidBody) -> [f32; 3]| -> Vec<[f32; 3]> { rd.bodies.iter().map(|&h| f(&w.bodies[h])).collect() };
                let pos = get(&|b| [b.translation().x, b.translation().y, b.translation().z]);
                let com = get(&|b| [b.center_of_mass().x, b.center_of_mass().y, b.center_of_mass().z]);
                let vel = get(&|b| [b.linvel().x, b.linvel().y, b.linvel().z]);
                let av = get(&|b| [b.angvel().x, b.angvel().y, b.angvel().z]);
                let now = crate::active::Now { pos: &pos, com: &com, vel: &vel, angvel: &av, rot: None };
                let (t, _) = crate::active::lying_life(rig, *secs, *left, &now);
                for (&h, tq) in rd.bodies.iter().zip(&t) {
                    w.bodies[h].add_torque(Vector::new(tq[0], tq[1], tq[2]), true);
                }
            }
            for (li, rig) in &settles {
                let rd = &limp[*li].1;
                let get = |f: &dyn Fn(&RigidBody) -> [f32; 3]| -> Vec<[f32; 3]> { rd.bodies.iter().map(|&h| f(&w.bodies[h])).collect() };
                let pos = get(&|b| [b.translation().x, b.translation().y, b.translation().z]);
                let com = get(&|b| [b.center_of_mass().x, b.center_of_mass().y, b.center_of_mass().z]);
                let vel = get(&|b| [b.linvel().x, b.linvel().y, b.linvel().z]);
                let av = get(&|b| [b.angvel().x, b.angvel().y, b.angvel().z]);
                let now = crate::active::Now { pos: &pos, com: &com, vel: &vel, angvel: &av, rot: None };
                let t = crate::active::corpse_settle(rig, &now, crate::active::CORPSE_SETTLE);
                for (&h, tq) in rd.bodies.iter().zip(&t) {
                    let b = &mut w.bodies[h];
                    if !done.contains(li) {
                        b.reset_torques(false);
                    }
                    b.add_torque(Vector::new(tq[0], tq[1], tq[2]), true);
                }
            }
            for (li, rig, rc, secs, tg, feet0, end_tg) in &recovers {
                let (id, rd) = &limp[*li];
                let r = &state.ext.ragdolls[id];
                let sk = self.skeletons.get(r.skel).expect("a stepped ragdoll's skeleton");
                let def = sk.def_at(r.scale());
                let get = |f: &dyn Fn(&RigidBody) -> [f32; 3]| -> Vec<[f32; 3]> { rd.bodies.iter().map(|&h| f(&w.bodies[h])).collect() };
                let pos = get(&|b| [b.translation().x, b.translation().y, b.translation().z]);
                let com = get(&|b| [b.center_of_mass().x, b.center_of_mass().y, b.center_of_mass().z]);
                let vel = get(&|b| [b.linvel().x, b.linvel().y, b.linvel().z]);
                let av = get(&|b| [b.angvel().x, b.angvel().y, b.angvel().z]);
                let rot: Vec<[f32; 4]> = rd.bodies.iter().map(|&h| {
                    let q = w.bodies[h].rotation();
                    [q.x, q.y, q.z, q.w]
                }).collect();
                let now = crate::active::Now { pos: &pos, com: &com, vel: &vel, angvel: &av, rot: Some(&rot) };
                let o = crate::recover::control(&def, rig, rc, secs.0, secs.1, tg, &now, r.scale(), *feet0, Some(end_tg));
                crate::recover::account(&o, &vel, &av, crate::sim::DT / sub as f32);
                for (k, &h) in rd.bodies.iter().enumerate() {
                    let b = &mut w.bodies[h];
                    b.reset_torques(false);
                    b.add_torque(Vector::new(o.torque[k][0], o.torque[k][1], o.torque[k][2]), false);
                    b.reset_forces(false);
                    if o.force[k] != [0.0; 3] {
                        b.add_force(Vector::new(o.force[k][0], o.force[k][1], o.force[k][2]), true);
                    }
                }
            }
            for (li, rig, secs, head0) in &actives {
                let (id, rd) = &limp[*li];
                let r = &state.ext.ragdolls[id];
                let sk = self.skeletons.get(r.skel).expect("a stepped ragdoll's skeleton");
                let def = sk.def_at(r.scale());
                let get = |f: &dyn Fn(&RigidBody) -> [f32; 3]| -> Vec<[f32; 3]> { rd.bodies.iter().map(|&h| f(&w.bodies[h])).collect() };
                let pos = get(&|b| [b.translation().x, b.translation().y, b.translation().z]);
                let com = get(&|b| [b.center_of_mass().x, b.center_of_mass().y, b.center_of_mass().z]);
                let vel = get(&|b| [b.linvel().x, b.linvel().y, b.linvel().z]);
                let av = get(&|b| [b.angvel().x, b.angvel().y, b.angvel().z]);
                let now = crate::active::Now { pos: &pos, com: &com, vel: &vel, angvel: &av, rot: None };
                let (t, _) = crate::active::torques(&def, rig, *secs, &now, *head0);
                for (&h, tq) in rd.bodies.iter().zip(&t) {
                    let b = &mut w.bodies[h];
                    b.reset_torques(false);
                    b.add_torque(Vector::new(tq[0], tq[1], tq[2]), false);
                }
            }
            // the legs give where no tone runs (a big blow, a corpse)
            for &(li, legs, head, kg, bs) in &buckles {
                if done.contains(&li) {
                    continue;
                }
                let rd = &limp[li].1;
                let com: Vec<[f32; 3]> = rd.bodies.iter().map(|&h| {
                    let c = w.bodies[h].center_of_mass();
                    [c.x, c.y, c.z]
                }).collect();
                let mut t = vec![[0.0f32; 3]; com.len()];
                crate::tone::buckle_torques(&legs, head, &com, kg, bs, &mut t);
                for (&h, tq) in rd.bodies.iter().zip(&t) {
                    let b = &mut w.bodies[h];
                    b.reset_torques(false);
                    b.add_torque(Vector::new(tq[0], tq[1], tq[2]), false);
                }
            }
            w.step();
        }
        for (id, h) in bodies {
            let b = &w.bodies[h];
            let e = state.entities.get_mut(&id).unwrap();
            // an item calm before the step and after it is supported and still: it holds its pose (vel 0). The per-tick
            // world has no friction anchors across ticks, so a still item crept ~0.2 cm/s down any slope (an item on a
            // corpse slid off it in 6 s and woke it). Calm is the mover rule's own bound (ragdolls_to_step): a falling
            // item gains 12.7 units/s a tick, so nothing in flight is calm across a step.
            let calm = |v: Vec3, w: Vec3| v.len() <= ITEM_CALM_LIN && w.len() <= ITEM_CALM_ANG;
            if calm(e.vel, e.angvel) && calm(u(b.linvel()), Vec3::new(b.angvel().x, b.angvel().y, b.angvel().z)) {
                e.vel = Vec3::ZERO;
                e.angvel = Vec3::ZERO;
                continue;
            }
            e.pos = u(b.translation());
            let q = b.rotation();
            e.rot = [q.x, q.y, q.z, q.w];
            e.vel = u(b.linvel());
            let av = b.angvel();
            e.angvel = Vec3::new(av.x, av.y, av.z);
        }
        let tick = state.tick;
        let mut handed: Vec<EntityId> = vec![];
        // (round 35) the corpses still in a heap this tick: not put to rest until they have settled out of it
        let heaped: Vec<EntityId> = settles.iter().map(|(li, _)| limp[*li].0).collect();
        for (id, r) in limp {
            let sk = self.skeletons.get(state.ext.ragdolls[&id].skel);
            let (root, head, spine) = sk.map_or((0, 0, None), |s| (s.root, s.head, s.spine));
            let stance = stance_of(state, id);
            let rs = state.ext.ragdolls.get_mut(&id).unwrap();
            let mut calm = true;
            for (bone, &h) in rs.bones.iter_mut().zip(&r.bodies) {
                let b = &w.bodies[h];
                let (t, q, v, a) = (b.translation(), b.rotation(), b.linvel(), b.angvel());
                *bone = Bone { pos: [t.x, t.y, t.z], rot: [q.x, q.y, q.z, q.w], vel: [v.x, v.y, v.z], angvel: [a.x, a.y, a.z] };
                calm &= v.length() < REST_LIN && a.length() < REST_ANG;
            }
            // round 25: a recovering body is handed back at its `until` (below), standing where the step put him; until then
            // the actor's place follows the pelvis over the floor, and none of the knock-down's rules apply
            if let Some(rc) = rs.recover.as_ref().filter(|rc| !rc.tries) {
                if tick + 1 >= rc.until {
                    handed.push(id);
                }
                let mut rp = rs.bones[root].pos;
                // (round 29: less his standing pose's pelvis offset from his feet at his heading: the place his animation is laid at
                // then puts its pelvis on the body's. The pelvis itself was 2-3 units off his feet: the place jumped that far on the
                // recovery's first tick, the actor with it on every screen, and the hand-back's idle was laid that far off)
                if let Some(s) = sk {
                    let def = s.def_at(rs.scale());
                    // (round 30: a fighter's laid at his combat stance's pelvis)
                    let st = match stance.filter(|k| s.clips.contains_key(*k)) {
                        Some(k) => s.start_bones_anim(&def, rs.scale(), Vec3::ZERO, rc.yaw, Vec3::ZERO, Some((k, 0.0))),
                        None => s.start_bones(&def, rs.scale(), Vec3::ZERO, rc.yaw, Vec3::ZERO, true, true),
                    };
                    rp[0] -= st[root].pos[0];
                    rp[1] -= st[root].pos[1];
                }
                let low = rs.bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
                if let Some(e) = state.entities.get_mut(&id) {
                    e.pos = Vec3::new(rp[0] * UNITS_PER_M, rp[1] * UNITS_PER_M, low.min(rc.floor.max(rc.origin[2])) * UNITS_PER_M);
                    e.vel = Vec3::ZERO;
                }
                continue;
            }
            // a knocked-down actor follows the engine's knock state (docs/re/RAGDOLL.md 3): it gets up when its head's
            // body and its first body are still, or when it has been down KNOCK_DOWN_TIME; it never rests as a corpse does
            let mut getup = None;
            // (round 19: the get-up waits until he is down, tone::waited_floor: the floor is pushed out while he still comes down)
            if rs.knocked && rs.down_min > 0 && rs.getup_until == 0 && crate::tone::GETUP_WAITS_DOWN {
                if let Some(s) = sk {
                    let down_ticks = tick.saturating_sub(rs.since);
                    let lead = if crate::tone::lays_in(rs.scale()) && s.path.starts_with("actors/character/") { crate::tone::GETUP_LAY_IN_S.max(crate::tone::GETUP_BLEND_S) } else { crate::tone::GETUP_BLEND_S };
                    if down_ticks + 2 + ((lead + if crate::tone::LIE_FROM_LANDING { crate::tone::LIE_MIN_S } else { 0.0 }) / crate::sim::DT).ceil() as u64 > rs.down_min as u64
                        || (crate::tone::LIE_FROM_LANDING && down_ticks as f32 * crate::sim::DT > crate::tone::FALL_REF_S)
                    {
                        let def = s.def_at(rs.scale());
                        let stand = s.start_bones(&def, rs.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
                        let tall = |b: &[Bone]| b[head].pos[2] - b.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min);
                        let (mut kg, mut vz, mut vx, mut vy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                        for (d, b) in def.bodies.iter().zip(rs.bones.iter()) {
                            kg += d.mass as f32;
                            vz += d.mass as f32 * b.vel[2];
                            vx += d.mass as f32 * b.vel[0];
                            vy += d.mass as f32 * b.vel[1];
                        }
                        let k = 1.0 / kg.max(1e-3);
                        let travelling = (vx * vx + vy * vy + vz * vz) * k * k > crate::tone::TRAVEL_MPS * crate::tone::TRAVEL_MPS;
                        let share = tall(&rs.bones) / tall(&stand).max(1e-3);
                        let down = crate::tone::is_down(share, if kg > 0.0 { vz / kg } else { 0.0 });
                        rs.down_min = ragdoll_rules::chain_floor(crate::tone::waited_floor(down_ticks, rs.down_min, lead, down, travelling), rs.since, rs.down_from, crate::sim::DT);
                    }
                }
            }
            if rs.knocked && crate::tone::GETUP_LAY_IN {
                if let Some(s) = sk {
                    lay_in_getup(rs, s, tick, root, head, spine, &|x, y, z| self.ground_z(x, y, z), &|a, b| self.solid_between(a, b));
                }
            }
            if rs.knocked {
                let down = tick.saturating_sub(rs.since) as f32 * crate::sim::DT;
                // (and never before the blow's floor: a man thrown 2 m does not bounce up the moment he is still)
                let floor_ok = tick.saturating_sub(rs.since) >= rs.down_min as u64;
                // (round 20) and by CHAIN_DOWN_MAX from the knock-down's first blow, however often he was struck while down
                let chain = rs.down_from != 0 && tick.saturating_sub(rs.down_from) as f32 * crate::sim::DT >= ragdoll_rules::CHAIN_DOWN_MAX;
                if floor_ok && (ragdoll_rules::still_for_getup(&rs.bones, head, 0) || down >= ragdoll_rules::KNOCK_DOWN_TIME || chain) {
                    getup = Some(ragdoll_rules::getup_heading(&rs.bones, head, 0, spine));
                }
            } else {
                rs.still = if calm { rs.still.saturating_add(1) } else { 0 };
                // in place: a second on, the bones' centroid has not moved JITTER_TRAVEL and nothing is fast
                let mut jitter = false;
                if tick >= rs.mark_at + JITTER_WINDOW {
                    let c = crate::state::RagdollState::centroid(&rs.bones);
                    let d = [c[0] - rs.mark[0], c[1] - rs.mark[1], c[2] - rs.mark[2]];
                    let fast = rs.bones.iter().any(|b| crate::dmath::sqrt(b.vel[0] * b.vel[0] + b.vel[1] * b.vel[1] + b.vel[2] * b.vel[2]) >= JITTER_LIN);
                    jitter = crate::dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) < JITTER_TRAVEL && !fast;
                    rs.mark = c;
                    rs.mark_at = tick;
                }
                if heaped.contains(&id) {
                    rs.still = 0;
                    jitter = false;
                }
                if rs.still >= REST_TICKS || jitter || tick >= rs.since + MAX_AWAKE_TICKS {
                    rs.rest = true;
                    for b in rs.bones.iter_mut() {
                        b.vel = [0.0; 3];
                        b.angvel = [0.0; 3];
                    }
                }
            }
            // the actor's place follows the root bone: over it, at the lowest bone's height (a corpse's loot is where
            // its ragdoll lies)
            let rp = rs.bones[root].pos;
            let low = rs.bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
            let mut place = Vec3::new(rp[0] * UNITS_PER_M, rp[1] * UNITS_PER_M, low * UNITS_PER_M);
            if getup.is_some() {
                // the get-up clip plays for its length (anims.txt: the skeleton's get-up from its back or its front);
                // the bones freeze, the actor holds; unknown clip: up at once
                let back = ragdoll_rules::on_back(&rs.bones, spine);
                // where he stands: the engine starts the clip with its first frame's root body laid on the ragdoll's, so
                // the actor stands that frame's root offset (model space, turned to the get-up heading) back from where
                // the body lies, and stays there for the clip (ragdoll.md "Blend and sync, round 3": every game's actor
                // was 34 units from the server's place after a fall on his back, and the puppet warped him there). From
                // his back only: from his front the engine stood him 5-6 units from the body, and the front clip's first
                // frame (7.5 units) misses that by 9 (the behaviour graph's own alignment, not parsed): the body's place kept
                // Round 4 (bug B): the heading too is the clip's frame 0 laid on the ragdoll (root and head), on either side
                // (`getup_align`; the old heading left the back falls 37 deg and 23 units off every game)
                let side = if back { 0 } else { 1 };
                let frame0 = sk.and_then(|s| s.getup[side].as_ref().and_then(|f| Some((f.get(root)?.0, f.get(head)?.0))));
                if let (true, true, Some((cr, ch)), Some(Some(_))) = (ragdoll_rules::GETUP_ALIGN, ragdoll_rules::GETUP_HEAD_ALIGN, frame0, getup) {
                    let (rb, hb) = (rs.bones[root].pos, rs.bones[head].pos);
                    if let Some((p, yaw)) = ragdoll_rules::getup_align(place, rb, hb, [cr[0] as f32, cr[1] as f32], [ch[0] as f32, ch[1] as f32], rs.scale(), back) {
                        place = p;
                        getup = Some(Some(yaw));
                    }
                } else if let (true, true, Some(s), Some(Some(h))) = (ragdoll_rules::GETUP_ALIGN, back, sk, getup) {
                    if let Some(off) = s.getup[0].as_ref().and_then(|f| f.get(root)).map(|b| b.0) {
                        place = ragdoll_rules::getup_place(place, [off[0] as f32, off[1] as f32], rs.scale(), h);
                    }
                }
                let secs = sk.and_then(|s| self.anims.getup_secs(&s.path, back)).unwrap_or(0.0);
                rs.getup_until = tick + 1 + (secs / crate::sim::DT) as u64;
                rs.rest = true;
                for b in rs.bones.iter_mut() {
                    b.vel = [0.0; 3];
                    b.angvel = [0.0; 3];
                }
            }
            if let Some(e) = state.entities.get_mut(&id) {
                e.pos = place;
                e.vel = Vec3::ZERO;
                if let Some(Some(h)) = getup {
                    e.yaw = h;
                    e.intent.yaw = h;
                }
            }
        }
        // round 25: the recoveries that ended: the ragdoll goes and the character controller takes him where he stands (the
        // body stream's `end` hands him back to every game's animation)
        for id in handed {
            state.ext.ragdolls.remove(&id);
            if let Some(e) = state.entities.get_mut(&id) {
                e.set(flag::RAGDOLL, false);
                e.set(flag::GROUNDED, false);
                e.vel = Vec3::ZERO;
            }
        }
    }
}

/// The get-up clip's first frame laid on these bodies as the engine lays it (ragdoll.md "Blend and sync, round 15"; the same
/// rule `lay_in_getup` lays him into: `getup_align`'s heading, the clip's root body on his, the lowest body at his lowest): the
/// pose every game's get-up starts from. The gauntlet's get-up snap is the bodies' largest distance from it at the get-up (m).
/// None for a skeleton with no get-up clip pose.
pub fn getup_frame0(bones: &[Bone], sk: &crate::ragdoll::Skeleton, scale: f32) -> Option<Vec<Bone>> {
    let (root, head) = (sk.root, sk.head);
    if bones.len() <= root.max(head) {
        return None;
    }
    let back = ragdoll_rules::on_back(bones, sk.spine);
    let side = if back { 0 } else { 1 };
    let (cr, ch) = sk.getup[side].as_ref().and_then(|f| Some((f.get(root)?.0, f.get(head)?.0)))?;
    let (rb, hb) = (bones[root].pos, bones[head].pos);
    let low = bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
    let place = Vec3::new(rb[0] * UNITS_PER_M, rb[1] * UNITS_PER_M, low * UNITS_PER_M);
    let (_, yaw) = ragdoll_rules::getup_align(place, rb, hb, [cr[0] as f32, cr[1] as f32], [ch[0] as f32, ch[1] as f32], scale, back)?;
    let p = ragdoll_rules::getup_place(place, [cr[0] as f32, cr[1] as f32], scale, yaw);
    let def = sk.def_at(scale);
    let mut target = sk.getup_bones_at(&def, scale, back, Vec3::new(p.x, p.y, 0.0), -yaw)?;
    if target.len() != bones.len() {
        return None;
    }
    let tlow = target.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
    for b in target.iter_mut() {
        b.pos[2] += low - tlow;
    }
    Some(target)
}

/// The get-up lay-in (tone::GETUP_LAY_IN, ragdoll.md "Blend and sync, round 5"): in the last GETUP_LAY_IN_S of his floor
/// and on until he is up), lying, a knocked-down man's bodies are laid into the get-up clip's first frame as the engine will lay it
/// (`getup_align`: its root body on his, its head toward his head; the side he lies on), each tick a share of the way
/// (along a smoothstep over `GETUP_LAY_IN_S` to the floor), so the stream's last pose is the clip's frame 0 and the engine's clip starts with no jump on any
/// screen (round 4: 16-34 units in one 0.05 s sample at every get-up start: the blend's muscles, capped, never reached it).
/// The lowest body keeps its height (the floor under him). After the step, on the state's bones: the next tick's bodies
/// are built from them, so the physics carries on from the laid pose.
fn lay_in_getup(rs: &mut crate::state::RagdollState, sk: &crate::ragdoll::Skeleton, tick: u64, root: usize, head: usize, spine: Option<usize>, ground: &dyn Fn(f32, f32, f32) -> Option<f32>, solid: &dyn Fn(Vec3, Vec3) -> bool) {
    // (the window: the last GETUP_LAY_IN_S of his floor, and on until he is up; none without a floor)
    let t = (tick.saturating_sub(rs.since) as f32 * crate::sim::DT - (rs.down_min as f32 * crate::sim::DT - crate::tone::GETUP_LAY_IN_S)) / crate::tone::GETUP_LAY_IN_S;
    if rs.down_min == 0 || t <= 0.0 || rs.bones.len() <= root.max(head) {
        return;
    }
    // (the human's get-up only: its alignment was measured in game (getup_align); a troll's clip frame 0 lies 10 deg past
    // its own ragdoll's limits. And only lying on the level: across a ledge, propped on a wall or a table the flat clip
    // pose would be laid into the statics (the gauntlet's down-ledge / down-wall cases, 595 of 1021 failures with it there))
    if !sk.path.starts_with("actors/character/") || !crate::tone::lays_in(rs.scale()) {
        return;
    }
    let low0 = rs.bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
    let high0 = rs.bones.iter().map(|b| b.pos[2]).fold(f32::NEG_INFINITY, f32::max);
    if high0 - low0 > crate::tone::GETUP_LAY_IN_LEVEL_M * rs.scale().max(0.1) {
        return;
    }
    let def = sk.def_at(rs.scale());
    let span = |b: &[Bone]| b.iter().map(|x| x.pos[2]).fold(f32::NEG_INFINITY, f32::max) - b.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min);
    let stand = sk.start_bones(&def, rs.scale(), Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
    let lying = 1.0 - crate::tone::upright(span(&rs.bones) / span(&stand).max(1e-3));
    if lying <= 0.0 {
        return;
    }
    let back = ragdoll_rules::on_back(&rs.bones, spine);
    let side = if back { 0 } else { 1 };
    let Some((cr, ch)) = sk.getup[side].as_ref().and_then(|f| Some((f.get(root)?.0, f.get(head)?.0))) else { return };
    let (rb, hb) = (rs.bones[root].pos, rs.bones[head].pos);
    let low = rs.bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
    let place = Vec3::new(rb[0] * UNITS_PER_M, rb[1] * UNITS_PER_M, low * UNITS_PER_M);
    let Some((_, yaw)) = ragdoll_rules::getup_align(place, rb, hb, [cr[0] as f32, cr[1] as f32], [ch[0] as f32, ch[1] as f32], rs.scale(), back) else { return };
    // (the clip's root body on his: the place without the front fall's FRONT_RESIDUAL, which is where the engine then stands
    // the actor, not where it lays the clip's bodies)
    let p = ragdoll_rules::getup_place(place, [cr[0] as f32, cr[1] as f32], rs.scale(), yaw);
    // (getup_align's heading is the actor's, clockwise; the bodies are laid counter-clockwise, as start_bones takes -yaw)
    let Some(mut target) = sk.getup_bones_at(&def, rs.scale(), back, Vec3::new(p.x, p.y, 0.0), -yaw) else { return };
    if target.len() != rs.bones.len() {
        return;
    }
    let tlow = target.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
    for b in target.iter_mut() {
        b.pos[2] += low - tlow;
    }
    // (not into the statics: every laid body over the floor he lies on, none inside a table or a step, none over a drop; the
    // ground under each from a ray down from a metre over it, units)
    let floor = ground(rb[0] * UNITS_PER_M, rb[1] * UNITS_PER_M, (rb[2] + 1.0) * UNITS_PER_M);
    for b in &target {
        let (x, y, z) = (b.pos[0] * UNITS_PER_M, b.pos[1] * UNITS_PER_M, b.pos[2] * UNITS_PER_M);
        let (Some(f), Some(g)) = (floor, ground(x, y, z + UNITS_PER_M)) else { return };
        if g > z || (g - f).abs() > crate::tone::GETUP_LAY_IN_STEP_U {
            return;
        }
    }
    // (and no wall, table leg or bar between where a body lies and where it would be laid, nor between his root and it: the
    // ground rays see no wall beside him, and a body laid through one was pulled out by the joints, 0.05-0.075 m of limb
    // stretch on a man fallen by a wall, round 6; the ends a little over the floor, so the floor itself is no hit)
    let lift = Vec3::new(0.0, 0.0, 3.0);
    let at = |p: [f32; 3]| Vec3::new(p[0] * UNITS_PER_M, p[1] * UNITS_PER_M, p[2] * UNITS_PER_M).add(lift);
    let root_at = at(rs.bones[root].pos);
    for (b, t) in rs.bones.iter().zip(&target) {
        if solid(at(b.pos), at(t.pos)) || solid(root_at, at(t.pos)) {
            return;
        }
    }
    // a share of the way each tick, rising (smoothstep) to all of it at the floor (the blend window's GETUP_BLEND_S): the
    // physics pushes back each tick (the floor, the limits), so a fixed share left him 13 units off; from the floor on he
    // lies in the clip's frame 0 (still: the get-up follows at once)
    // (each tick the share that keeps him on the smoothstep from where the window found him to the frame 0: w(t) - w(t-dt)
    // of what is left, 1 - w(t-dt); the physics' own motion in between is carried along. A fixed share moved a limb 8 units
    // in one tick at the window's start)
    let ss = |t: f32| {
        let u = t.clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    let (w1, w0) = (ss(t), ss(t - crate::sim::DT / crate::tone::GETUP_LAY_IN_S));
    let a = if w0 >= 1.0 { 1.0 } else { ((w1 - w0) / (1.0 - w0)).clamp(0.0, 1.0) };
    let a = if lying >= 1.0 { a } else { a * lying };
    for (b, t) in rs.bones.iter_mut().zip(&target) {
        for k in 0..3 {
            b.pos[k] += (t.pos[k] - b.pos[k]) * a;
            b.vel[k] *= 1.0 - a;
            b.angvel[k] *= 1.0 - a;
        }
        let d = b.rot[0] * t.rot[0] + b.rot[1] * t.rot[1] + b.rot[2] * t.rot[2] + b.rot[3] * t.rot[3];
        let sgn = if d < 0.0 { -1.0 } else { 1.0 };
        let mut q = [0.0f32; 4];
        for k in 0..4 {
            q[k] = b.rot[k] + (sgn * t.rot[k] - b.rot[k]) * a;
        }
        let n = crate::dmath::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).max(1e-9);
        b.rot = [q[0] / n, q[1] / n, q[2] / n, q[3] / n];
    }
}

impl CellWorld {
    /// The hands holding ragdolls (op::Grip), before the step: each hand's spring on its held point (impact::grab_impulse,
    /// capped by the holder's strength; the hand's place carried on by its velocity since its last hold), in (holder,
    /// hand) order. A grip lapses with no hold for GRIP_LAPSE_SECS or its holder gone, and slips when the hand has
    /// been GRIP_SLIP_M past the point for GRIP_SLIP_SECS (a pull the grip cannot hold).
    fn apply_grips(&self, state: &mut State) {
        use crate::impact::{GRIP_LAPSE_SECS, GRIP_N, GRIP_SLIP_M, GRIP_SLIP_SECS};
        let tick = state.tick;
        let live: Vec<EntityId> = state.ext.ragdolls.iter().filter(|(_, r)| !r.grips.is_empty()).map(|(id, _)| *id).collect();
        for id in live {
            let r = state.ext.ragdolls.get_mut(&id).unwrap();
            let gone = |h: &crate::state::Held| !state.entities.get(&h.holder).is_some_and(|e| !e.has(flag::DEAD)) || tick.saturating_sub(h.at) as f32 * crate::sim::DT > GRIP_LAPSE_SECS;
            r.grips.retain(|h| !gone(h));
            let Some(sk) = self.skeletons.get(r.skel) else { continue };
            let def = sk.def_at(r.scale());
            let whole: f32 = def.bodies.iter().map(|b| b.mass as f32).sum();
            let mut slipped = vec![];
            for (i, h) in r.grips.iter_mut().enumerate() {
                let bi = h.body as usize;
                let (Some(d), Some(b)) = (def.bodies.get(bi), r.bones.get(bi)) else { continue };
                let q = [b.rot[0] as f64, b.rot[1] as f64, b.rot[2] as f64, b.rot[3] as f64];
                let off = crate::impact::qrot(q, [h.point[0] as f64, h.point[1] as f64, h.point[2] as f64]);
                let at = [b.pos[0] + off[0] as f32, b.pos[1] + off[1] as f32, b.pos[2] + off[2] as f32];
                let w = [b.angvel[0], b.angvel[1], b.angvel[2]];
                let o = [off[0] as f32, off[1] as f32, off[2] as f32];
                let vel = [b.vel[0] + w[1] * o[2] - w[2] * o[1], b.vel[1] + w[2] * o[0] - w[0] * o[2], b.vel[2] + w[0] * o[1] - w[1] * o[0]];
                let age = (tick.saturating_sub(h.at) as f32 * crate::sim::DT).min(0.25);
                let goal = [0, 1, 2].map(|k| h.hand_pos[k] + h.hand_vel[k] * age);
                let gap = crate::dmath::sqrt((0..3).map(|k| (goal[k] - at[k]) * (goal[k] - at[k])).sum::<f32>());
                h.slip = if gap > GRIP_SLIP_M { h.slip.saturating_add(1) } else { 0 };
                if h.slip as f32 * crate::sim::DT >= GRIP_SLIP_SECS {
                    slipped.push(i);
                    continue;
                }
                // the held body and the weight share it carries (a quarter of the whole: an arm drags its man)
                let kg = (d.mass as f32).max(whole * 0.25);
                let j = crate::impact::grab_impulse(at, vel, goal, h.hand_vel, kg, GRIP_N * h.strength, crate::sim::DT);
                let ang = [o[1] * j[2] - o[2] * j[1], o[2] * j[0] - o[0] * j[2], o[0] * j[1] - o[1] * j[0]];
                let fr = d.inertia_frame;
                let bm = &mut r.bones[bi];
                ragdoll_rules::apply_impulse(bm, d.mass as f32, [d.inertia[0] as f32, d.inertia[1] as f32, d.inertia[2] as f32], [fr[0] as f32, fr[1] as f32, fr[2] as f32, fr[3] as f32], j, ang);
            }
            for i in slipped.into_iter().rev() {
                r.grips.remove(i);
            }
            if !r.grips.is_empty() {
                r.rest = false;
                r.still = 0;
                r.since = tick;
                r.getup_until = 0;
            }
        }
    }

    /// Actors whose get-up clip has played out stand: the ragdoll goes, the character controller takes them again.
    fn finish_getups(&self, state: &mut State) {
        let tick = state.tick;
        let done: Vec<EntityId> = state.ext.ragdolls.iter().filter(|(_, r)| r.getup_until > 0 && tick >= r.getup_until).map(|(id, _)| *id).collect();
        for id in done {
            state.ext.ragdolls.remove(&id);
            if let Some(e) = state.entities.get_mut(&id) {
                e.set(flag::RAGDOLL, false);
                e.set(flag::GROUNDED, false);
            }
        }
    }

    /// The ragdolls this tick steps, ascending: every awake one, and every resting one that something moving this tick
    /// reaches (an item, a character's sweep, an awake ragdoll: their boxes against its bones' box plus WAKE_MARGIN),
    /// which wakes it. A ragdoll whose skeleton this world lacks is left as it is (not stepped: frozen).
    fn ragdolls_to_step(&self, state: &mut State, items: &[EntityId]) -> Vec<EntityId> {
        if state.ext.ragdolls.is_empty() {
            return Vec::new();
        }
        let bbox = |bones: &[Bone], pad: f32| {
            let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
            for b in bones {
                for k in 0..3 {
                    lo[k] = lo[k].min(b.pos[k] - pad);
                    hi[k] = hi[k].max(b.pos[k] + pad);
                }
            }
            (lo, hi)
        };
        let mut movers: Vec<([f32; 3], [f32; 3])> = Vec::new();
        // characters' sweeps: (their box, the capsule's centre at the tick's end in metres, how far it moved in metres)
        let mut sweeps: Vec<(([f32; 3], [f32; 3]), Vector, f32)> = Vec::new();
        let around = |p: Vec3, r: f32| {
            let c = m(p);
            let r = r / UNITS_PER_M;
            ([c.x - r, c.y - r, c.z - r], [c.x + r, c.y + r, c.z + r])
        };
        for id in items {
            let e = &state.entities[id];
            // an item wakes a resting ragdoll only moving faster than the ragdoll's own bones count as still
            // (REST_LIN, REST_ANG at its corners): slower, it cannot set a bone moving past rest (round 5: an item
            // easing onto a corpse at 1-3 units/s woke it over and over)
            if e.vel.len() + e.angvel.len() * ITEM_REACH > REST_LIN * UNITS_PER_M || e.angvel.len() > REST_ANG {
                movers.push(around(e.pos, 30.0 + e.vel.len() * crate::sim::DT * 2.0));
            }
        }
        for (id, from) in &self.start {
            // (a ragdolled actor is no capsule: its place follows its own bones, or a hold puts it back each tick;
            // as a mover it re-woke its own corpse every tick once the impact model dropped the corpse in place)
            if state.ext.ragdolls.contains_key(id) {
                continue;
            }
            if let Some(e) = state.entities.get(id) {
                // the capsule's own box (its radius across, half its height up and down), swept from where it was
                let capsule = |p: Vec3| {
                    let c = m(p);
                    let (r, h) = (BODY_R / UNITS_PER_M, BODY_H * 0.5 / UNITS_PER_M);
                    ([c.x - r, c.y - r, c.z - h], [c.x + r, c.y + r, c.z + h])
                };
                let (a, b) = (capsule(from.add(Vec3::new(0.0, 0.0, self.centre))), capsule(e.pos.add(Vec3::new(0.0, 0.0, self.centre))));
                let moved = from.sub(e.pos).len();
                if moved > WAKE_MOVE {
                    let bx = ([a.0[0].min(b.0[0]), a.0[1].min(b.0[1]), a.0[2].min(b.0[2])], [a.1[0].max(b.1[0]), a.1[1].max(b.1[1]), a.1[2].max(b.1[2])]);
                    sweeps.push((bx, m(e.pos.add(Vec3::new(0.0, 0.0, self.centre))), moved / UNITS_PER_M));
                }
            }
        }
        for r in state.ext.ragdolls.values().filter(|r| !r.rest) {
            movers.push(bbox(&r.bones, 0.1));
        }
        let overlaps = |a: &([f32; 3], [f32; 3]), b: &([f32; 3], [f32; 3])| (0..3).all(|k| a.0[k] <= b.1[k] && a.1[k] >= b.0[k]);
        let tick = state.tick;
        let mut out = Vec::new();
        for (&id, r) in state.ext.ragdolls.iter_mut() {
            if self.skeletons.get(r.skel).is_none() || r.getup_until > 0 {
                continue; // (getting up: the clip, not the physics)
            }
            if r.rest {
                let me = bbox(&r.bones, WAKE_MARGIN);
                // an item or an awake ragdoll near it (their boxes: both are bodies the step's contacts resolve), or a
                // character's capsule that touches one of its bodies (within its move this tick plus WAKE_CONTACT): a
                // player walking past a corpse, or standing over it, leaves it at rest
                let touched = || {
                    let near: Vec<&(([f32; 3], [f32; 3]), Vector, f32)> = sweeps.iter().filter(|(bx, _, _)| overlaps(bx, &me)).collect();
                    if near.is_empty() {
                        return false;
                    }
                    let Some(sk) = self.skeletons.get(r.skel) else { return false };
                    let def = sk.def_at(r.scale());
                    def.bodies.iter().zip(&r.bones).any(|(b, bone)| {
                        let shape = crate::ragdoll::RagdollDef::body_shape(b);
                        let at = Pose::from_parts(Vector::new(bone.pos[0], bone.pos[1], bone.pos[2]), Rotation::from_xyzw(bone.rot[0], bone.rot[1], bone.rot[2], bone.rot[3]));
                        near.iter().any(|(_, c, moved)| {
                            let d = rapier3d::parry::query::distance(&Pose::from_translation(*c), self.capsule.as_ref(), &at, shape.as_ref()).map_or(0.0, |d| d.distance);
                            d <= moved + WAKE_CONTACT
                        })
                    })
                };
                if !movers.iter().any(|mv| overlaps(mv, &me)) && !touched() {
                    continue;
                }
                r.rest = false;
                r.still = 0;
                r.since = tick; // (the awake budget counts from the wake)
                r.mark = crate::state::RagdollState::centroid(&r.bones);
                r.mark_at = tick;
            }
            out.push(id);
        }
        out
    }
}

/// The clip and phase a standing actor's own state implies at this tick (the server drives it; ragdoll.md "Start pose from
/// the animation"): swinging (its swing's start to its next-attack window), its guard up, running (the RUN flag or
/// over `RUN_FROM` units/s), walking (over `WALK_FROM`), else None (the standing idle). A loop's phase is the tick's
/// place in the clip's length: deterministic, the same on every machine; the games blend from what they drew.
pub fn anim_of(state: &State, id: EntityId) -> Option<(&'static str, f32)> {
    const WALK_FROM: f32 = 20.0;
    const RUN_FROM: f32 = 250.0;
    const WALK_S: f32 = 1.1333;
    const RUN_S: f32 = 0.6333;
    if !crate::ragdoll::CLIP_START {
        return None;
    }
    let e = state.entities.get(&id)?;
    if let Some(f) = state.ext.combat.fighters.get(&id) {
        if let Some(sw) = f.swing.filter(|sw| state.tick >= sw.start && state.tick < sw.win.max(sw.hit + 1)) {
            let span = sw.win.max(sw.hit + 1).saturating_sub(sw.start).max(1);
            return Some(("attack", (state.tick - sw.start) as f32 / span as f32));
        }
        if f.blocking {
            return Some(("block", 0.0));
        }
    }
    let speed = (e.vel.x * e.vel.x + e.vel.y * e.vel.y).sqrt();
    let t = state.tick as f32 * crate::sim::DT;
    if e.has(flag::RUN) && speed > WALK_FROM || speed > RUN_FROM {
        return Some(("run", (t / RUN_S).fract()));
    }
    if speed > WALK_FROM {
        return Some(("walk", (t / WALK_S).fract()));
    }
    stance_of(state, id).map(|s| (s, 0.0))
}

/// Round 30: the combat stance a fighter stands in (clip_poses.txt, tools/re/stand_pose.py --clips: the engine's 1hm/2hm/h2h idle),
/// by his weapon in hand; None for a man who is not fighting or fights unarmed (his standing idle). A fighter in the server's combat has his weapon out in
/// every game, crouched in that stance: the knock-down and the recovery start from it, and the recovery hands him back into it
/// (round 29's model limit: from the peaceful idle, a melee entry was 11+ units off his crouch, and the hand-back stood him up).
pub fn stance_of(state: &State, id: EntityId) -> Option<&'static str> {
    use crate::combat::Class;
    let f = state.ext.combat.fighters.get(&id)?;
    match f.stats.weapon.class {
        Class::OneHand | Class::Dagger => Some("combat_1h"),
        Class::TwoHand => Some("combat_2h"),
        // (not Unarmed: combat.rs `fighter` gives anyone struck an unarmed entry, a bystander included, who stands at his idle)
        Class::Unarmed | Class::Bow | Class::Staff => None,
    }
}

#[cfg(test)]
mod nav_floor_tests {
    use super::*;
    use crate::world::World as _;

    /// Two squares of navmesh, as two triangles each: corner (x0, y0), side `s`, height `z`.
    fn square(x0: f32, y0: f32, s: f32, z: f32) -> Vec<[[f32; 3]; 3]> {
        vec![[[x0, y0, z], [x0 + s, y0, z], [x0 + s, y0 + s, z]], [[x0, y0, z], [x0 + s, y0 + s, z], [x0, y0 + s, z]]]
    }

    fn rest(w: &mut CellWorld, at: Vec3, secs: f32) -> (Vec3, bool) {
        let (mut p, mut v, mut g) = (at, Vec3::ZERO, false);
        for _ in 0..(secs * 54.0) as usize {
            (p, v, g) = w.move_character(1, p, Vec3::new(0.0, 0.0, v.z), g, 1.0 / 54.0);
        }
        (p, g)
    }

    #[test]
    fn stale_support_after_a_player_jump_does_not_freeze_the_fall() {
        let start = Vec3::new(100., 100., 350.);
        let dt = 1. / 45.;
        let (held, _, _) = CellWorld::flat().move_character(1, start, Vec3::ZERO, true, dt);
        assert_eq!(held.z, start.z, "ordinary server worlds keep the walk-off check");
        let mut w = CellWorld::flat().with_player_jumps();
        let (mut p, mut v, mut g) = (start, Vec3::ZERO, true);
        for i in 0..90 {
            (p, v, g) = w.move_character(1, p, v, g, dt);
            if i == 0 {
                assert!(!g && p.z < start.z && p.z > start.z - 2., "fall under gravity from the current height");
            }
        }
        assert!(g && p.z.abs() < 1., "land on the collision floor: {p:?}");
        let mut ledge = CellWorld::flat().with_nav_floor(&square(1000., 1000., 400., 500.)).with_player_jumps();
        let (mut p, mut v, mut g) = (Vec3::new(1300., 1200., 500.), Vec3::ZERO, true);
        for _ in 0..135 {
            (p, v, g) = ledge.move_character(1, p, Vec3::new(80., 0., v.z), g, dt);
        }
        assert!(p.z > 400., "a supported walk still stops at the drop: {p:?}");
    }

    /// (r1125) A ledge 600 over the flat floor. A walk east off it: held at the edge with no link, with a link along another edge, and with a
    /// link there that leads only 350 down; with a link there that leads to the floor it steps off and lands.
    #[test]
    fn a_walk_steps_off_a_deep_ledge_only_at_a_link_that_leads_down_that_far() {
        use crate::nav::drops::DropLink;
        let walk = |links: Vec<DropLink>| {
            let mut w = CellWorld::flat().with_nav_floor(&square(1000., 1000., 400., 600.));
            w.set_drop_links(links);
            let (mut p, mut v, mut g) = (Vec3::new(1300., 1200., 600.), Vec3::ZERO, true);
            for _ in 0..(54 * 6) {
                (p, v, g) = w.move_character(1, p, Vec3::new(80., 0., v.z), g, 1. / 54.);
            }
            (p, g)
        };
        let east = |low: f32| DropLink { a: [1400., 1100., 600.], b: [1400., 1300., 600.], low };
        let west = DropLink { a: [1000., 1100., 600.], b: [1000., 1300., 600.], low: 0. };
        for (what, links) in [("no link", vec![]), ("a link elsewhere on the ledge", vec![west]), ("a link that ends 250 short", vec![east(250.)])] {
            let (p, _) = walk(links);
            assert!((p.z - 600.).abs() < 2., "{what}: stays up: {p:?}");
        }
        let (p, g) = walk(vec![east(0.)]);
        assert!(g && p.z.abs() < 2. && p.x > 1400., "over its link it lands on the floor: {p:?} {g}");
    }

    /// (r630) The flat floor (z 0) with a navmesh on it and a navmesh square 500 up that the collision lacks (a stale export's
    /// missing floor): only the second is kept; a body over it stands on it (the old rule: it falls to the floor at 0); a body
    /// on the real floor is untouched; the world's identity changes only with a kept floor.
    #[test]
    fn a_navmesh_floor_holds_a_body_only_where_the_collision_has_none() {
        let mut tris = square(0.0, 0.0, 400.0, 0.0);
        tris.extend(square(1000.0, 1000.0, 400.0, 500.0));
        let mut w = CellWorld::flat().with_nav_floor(&tris);
        assert_eq!(w.nav_floor_tris(), 2, "only the square the collision lacks");
        assert_ne!(crate::world::World::identity(&w), crate::world::World::identity(&CellWorld::flat()));
        let none = CellWorld::flat().with_nav_floor(&square(0.0, 0.0, 400.0, 0.0));
        assert_eq!(none.nav_floor_tris(), 0);
        assert_eq!(crate::world::World::identity(&none), crate::world::World::identity(&CellWorld::flat()), "an agreeing navmesh changes nothing");
        let (p, g) = rest(&mut w, Vec3::new(1200.0, 1200.0, 500.0), 2.0);
        assert!((p.z - 500.0).abs() < 1.0 && g, "stands on the navmesh's floor: {p:?} {g}");
        assert_eq!(w.ground_within(Vec3::new(1200.0, 1200.0, 500.0), 200.0), Some(true));
        let (p, _) = rest(&mut CellWorld::flat(), Vec3::new(1200.0, 1200.0, 500.0), 2.0);
        assert!(p.z < 10.0, "the old rule: it falls to the collision's floor {p:?}");
        // under the navmesh square already (a body on the real floor below it): never lifted
        let (p, _) = rest(&mut w, Vec3::new(1200.0, 1200.0, 0.0), 1.0);
        assert!(p.z < 10.0, "a body under the navmesh square stays on the floor: {p:?}");
        // on the real floor with the navmesh agreeing: the same moves as the world without it, bit for bit
        let (a, b) = (rest(&mut w, Vec3::new(200.0, 200.0, 30.0), 1.0), rest(&mut CellWorld::flat(), Vec3::new(200.0, 200.0, 30.0), 1.0));
        assert_eq!((a.0.x.to_bits(), a.0.y.to_bits(), a.0.z.to_bits(), a.1), (b.0.x.to_bits(), b.0.y.to_bits(), b.0.z.to_bits(), b.1));
        // a walk off the navmesh square's edge (nothing under the next step but the floor 500 down): the walk's drop rule holds it
        let (mut p, mut v, mut g) = (Vec3::new(1300.0, 1200.0, 500.0), Vec3::ZERO, true);
        for _ in 0..(54 * 3) {
            (p, v, g) = w.move_character(3, p, Vec3::new(80.0, 0.0, v.z), g, 1.0 / 54.0);
        }
        assert!(p.z > 400.0, "a walk does not step off the navmesh floor into a 500 drop: {p:?}");
    }
}
