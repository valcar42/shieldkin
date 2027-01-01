//! The server's NPC brain: the decompiled package procedures (ai/, docs/re/AI.md) run against the sim's state, with
//! their decisions handed to the sim as server inputs (`InputKind::Activity`). Games never run this: they receive the
//! inputs, so their sims stay the server's without any AI data (replication.md: decisions are the server's).
//!
//! What runs (AI.md's High-confidence pieces only): the Sandbox procedure's decisions (candidates, weights, roll,
//! durations, slots, "pick again") over the region's furniture and idle markers. What the sim's motion layer does with a
//! decision: walk to the target and, for furniture, take it (flag SEATED; every game's engine then plays that furniture's
//! own animation through the NPC batch's furniture field). What is NOT done, marked rather than invented:
//! - Wander (the WanderExecState is motion, not decompiled): the NPC stays where it is;
//! - Eat's fake food and idle animations (the Eat exec state, not decompiled): no motion change;
//! - the mover's arrival test and path (Travel is Medium): straight lines with sim::ARRIVE;
//! - KeepAnEyeOn's Pursue package (not decompiled).
//!
//! The brain's own state (each NPC's Sandbox exec state and the marker reservations) is server-side; `hash()` digests it
//! for the server's replay checks. The sim's state hash (what games compare) covers what the decisions did.

use crate::ai::location::{self, ActorAt};
use crate::ai::sandbox::{self, Action, Activity, Location, Path, Place, Registry, RefId, Sandbox, SandboxEnv, ScanKind, ScanRef, Space};
use crate::ai::settings::{Settings, ENGINE};
use crate::input::InputKind;
use crate::packages::SandboxInputs;
use crate::rng::Rolls;
use crate::sim::{mode, ARRIVE};
use crate::state::{flag, EntityId, State, Vec3};
use std::collections::{BTreeMap, BTreeSet};

/// The brain's own random stream (never the sim's counters).
pub const BRAIN_STREAM: u32 = crate::rng::stream::BRAIN;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ObjKind {
    /// FURN: MNAM as stored and the NIF's marker count
    Furniture { mnam: u32, markers: u32 },
    /// IDLM; (r891) `base`: the reference's IDLM record (idles.txt `M`, its idle list; 0: not known), for UseIdleMarker's idles
    IdleMarker { base: u32 },
    /// an XMarker or other reference used only as a package location's centre
    Marker,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Object {
    pub pos: Vec3,
    /// XOWN: 0 nobody, an NPC base form, or a faction
    pub owner: u32,
    pub kind: ObjKind,
    /// (r1007) a furniture's interaction keyword (its base's KNAM): only an actor that has it may use it (0: anyone). `Region::may_use`
    pub keyword: u32,
    /// (r1126) the item every idle that enters this furniture asks its user to hold (0: none). `Region::refuses`
    pub asks_item: u32,
}

/// A region's references as the sandbox sees them, in ascending form order (the scan order: the engine's registry order
/// is a hash order and only matters through the roll's limit; AI.md 1.4).
#[derive(Clone, Debug, Default)]
pub struct Region {
    pub space: Space,
    pub objects: BTreeMap<RefId, Object>,
    /// furniture reference -> its markers in the world (position, heading), by marker index (the model's
    /// BSFurnitureMarkerNode placed by the reference), where the server has the model
    pub markers: BTreeMap<RefId, Vec<(Vec3, f32)>>,
    /// (r716) references this region does not simulate that its packages name (a Location's reference, a Flee's threat), where the
    /// server has each now (its space and position: the story's place, renewed as it moves): the runner follows them
    pub placed: BTreeMap<RefId, (Space, Vec3)>,
    /// (r757, the server's SK_ESCORT_LEAF) the party's players where the server has them (space in this region's naming, position),
    /// for a region that simulates no player bodies (the interiors' regions): the player a package names (`tgt=0,14`) is every one of
    /// them (an Escort's followers, its GetWithinDistance on the player). Empty: none told (the region's own player bodies, if any)
    pub party: Vec<(Space, Vec3)>,
    /// (r852) an interior's doors that have a lock (runner_lock.rs)
    pub own_doors: Vec<runner::OwnDoor>,
    /// (r851) what an "object id" target (PTDA type 1) of a running package is here: the form -> the actors in that faction, else the
    /// references whose base it is (0x140416A20). The server renews it with its facts; a form not in it: the server cannot tell
    pub of_id: BTreeMap<u32, BTreeSet<RefId>>,
    /// (r854) the load doors the story has locked now: the way through one costs the engine's extra (AI.md 7.2, `LOCKED_DOOR_COST`)
    pub locked_doors: std::sync::Arc<std::collections::BTreeSet<u32>>,
    /// (r970) the characters whose race has "Can't Open Doors": the door probe opens nothing for them
    pub no_doors: BTreeSet<EntityId>,
    /// (r1007, the server's SK_FURN_KEYWORD) character (its reference) -> the furniture keywords it does NOT have, of those any furniture
    /// asks for: set as the server takes it. One not in it is barred from nothing (switch off, no keywords in the data, no race known)
    pub barred: BTreeMap<RefId, BTreeSet<u32>>,
    /// (r1126, the server's SK_SEAT_ITEM) (character, item): known to hold none, of the items the furniture here asks for
    pub lacks: BTreeSet<(RefId, u32)>,
}

/// The game clock as the brain reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clock {
    /// GameHour, 0..24
    pub hour: f32,
    /// the calendar's day counter
    pub day: u32,
    /// real seconds (the engine's real-time accumulator)
    pub real: f32,
}

/// KeepAnEyeOn (template SandboxAndKeepEyeOn, docs/re/AI.md 1.7): whom it watches and its two areas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyeOn {
    /// TargetToObserve is the player (a specific reference 0x14): every player in the region
    pub observation: Location,
    pub end_pursuit: Location,
}

#[derive(Clone, Debug)]
struct Npc {
    form: RefId,
    /// who the actor is for ownership: its base, its reference, its factions
    owners: Vec<u32>,
    package: u32,
    sandbox: Sandbox,
    eye_on: Option<EyeOn>,
    /// (r849) the package's minimum wander distance, its own path request, and the tree leaf that runs this Sandbox (runner.rs; None: the
    /// whole package is the Sandbox)
    wander_min: Option<f32>,
    req: crate::nav::cost::Req,
    leaf: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Brain {
    npcs: BTreeMap<EntityId, Npc>,
    /// (reference, marker) -> the NPC (form) using or reserving it
    markers: BTreeMap<(RefId, u8), RefId>,
    /// per NPC: the latest thing worth logging once (a KeepAnEyeOn that can't be evaluated, a pursuit it would start)
    notes: BTreeMap<EntityId, String>,
    noted: BTreeMap<EntityId, String>,
    /// (r852) runner_lock.rs: `take_locks`
    locks: Vec<(RefId, bool)>,
    /// NPCs on a Travel package (docs/re/AI.md 7): the decompiled update over the nav layer's Mover
    travels: BTreeMap<EntityId, TravelNpc>,
    /// (r1122) those whose path is still searched for, the first asked first (nav/slice.rs)
    searching: Vec<EntityId>,
    /// NPCs whose package runs as its template's procedure tree (runner.rs)
    runs: BTreeMap<EntityId, runner::Run>,
    /// the doors NPCs opened on their walks, shut again behind them (nav::follow::DoorsBehind; not decompiled, observed)
    behind: crate::nav::follow::DoorsBehind,
    /// (r850) the activations NPCs' Activate procedures made (the actor's form, the target, how many): the host's to carry out
    activations: Vec<(RefId, RefId, i32)>,
    /// (r855) runner_hunt.rs: `take_hunts`
    hunts: Vec<(RefId, RefId)>,
    /// (r871) present.rs: `take_shows`
    shows: Vec<crate::present::Show>,
    /// the server's switch SK_SIM_DOOR_SHUT=0: doors NPCs open stay open (the rule before round 341b)
    door_shut_off: bool,
    /// (r849, roam.rs) the Sandbox NPCs' walks; on: (the Wander activity, the way to a target by the navmesh)
    roams: BTreeMap<EntityId, roam::Roam>,
    roam: (bool, bool),
}

/// Activity kind of a Travel waypoint (the sim walks to it like any activity target).
pub const KIND_TRAVEL: u8 = 253;
/// (r850) The same, at a run (a Follow behind its target): the sim sets the actor's RUN flag.
pub const KIND_TRAVEL_RUN: u8 = 252;
/// (bosgame irileth-walk-end) The same, at the package's own speed (PKDT flag 0x2000, byte 6; ai/travel.rs `speed`): a jog, a fast walk, a walk.
pub const KIND_TRAVEL_JOG: u8 = 251;
pub const KIND_TRAVEL_FAST_WALK: u8 = 250;
pub const KIND_TRAVEL_WALK: u8 = 249;
/// (bosgame irileth-walk-end) and a run. Not KIND_TRAVEL_RUN: that number is sim.rs `ENTER_FURNITURE`'s too, which is read first, so a body sent one
/// is put at its waypoint, seated (a Follow behind its target has this since r850; reported, not changed here).
pub const KIND_TRAVEL_OWN_RUN: u8 = 248;

/// (bosgame irileth-walk-end) A Travel's step at its package's own speed byte: 1 jog, 2 run, 3 fast walk, else walk (0x140645290). Any other
/// kind stays (a Follow behind its target keeps its run).
pub fn travel_kind_at(kind: u8, speed: u8) -> u8 {
    match (kind, speed) {
        (KIND_TRAVEL, 1) => KIND_TRAVEL_JOG,
        (KIND_TRAVEL, 2) => KIND_TRAVEL_OWN_RUN,
        (KIND_TRAVEL, 3) => KIND_TRAVEL_FAST_WALK,
        (KIND_TRAVEL, _) => KIND_TRAVEL_WALK,
        (k, _) => k,
    }
}
/// How near a path node counts as reached for the Mover (`update`'s reach): the engine's follower steering
/// (MovementPathFollower) isn't decompiled; the sim's motion layer stops within ARRIVE, so a node within twice that is
/// passed.
const NODE_REACH: f32 = 2.0 * ARRIVE;

#[derive(Clone, Debug)]
struct TravelNpc {
    package: u32,
    loc: Location,
    tloc: crate::ai::travel::TravelLocation,
    run: crate::ai::travel::TravelRun,
    mover: crate::nav::mover::Mover,
    /// the waypoint last handed to the sim
    sent: Option<[f32; 3]>,
    done: bool,
    /// where it was at the last update, and for how many updates it hasn't moved while walking
    last: Vec3,
    still: u32,
    /// the engine follower's door probe (nav::follow::NpcDoorProbe, AI.md 7.3)
    doors: crate::nav::follow::NpcDoorProbe,
    /// the NPC's own path request (Req::for_actor: its OBND, scale and race flags; the default radius 35 is wrong for
    /// most actors and made the cellar fail)
    req: crate::nav::cost::Req,
    /// a walk into furniture: the marker (the path goes to its entry point, Mover::request_furniture)
    furniture: Option<Vec3>,
}

impl TravelNpc {
    /// (r993) `Brain::rename_spaces`.
    fn rename_spaces(&mut self, name: &dyn Fn(Space) -> Space) {
        self.loc.space = name(self.loc.space);
        self.tloc.space = name(self.tloc.space);
        self.mover.rename_spaces(name);
    }
}

/// Updates (18 Hz) a walking Travel NPC may stand still before it's noted as stalled (3 s).
const STALL_UPDATES: u32 = 54;

struct Env<'a> {
    state: &'a State,
    region: &'a Region,
    clock: Clock,
    entity: EntityId,
    form: RefId,
    owners: &'a [u32],
    markers: &'a mut BTreeMap<(RefId, u8), RefId>,
    /// (r849) on its way by the navmesh (roam.rs): the body's goal is a waypoint, not the target
    walking: bool,
}

impl Env<'_> {
    fn me(&self) -> &crate::state::Entity {
        &self.state.entities[&self.entity]
    }
}

impl SandboxEnv for Env<'_> {
    fn actor(&self) -> RefId {
        self.form
    }
    fn actor_pos(&self) -> Vec3 {
        self.me().pos
    }
    fn game_hour(&self) -> f32 {
        self.clock.hour
    }
    fn day(&self) -> u32 {
        self.clock.day
    }
    fn real_seconds(&self) -> f32 {
        self.clock.real
    }
    fn sit_state(&self) -> u8 {
        if self.me().has(flag::SEATED) {
            3
        } else {
            0
        }
    }
    fn sit_transition(&self) -> i32 {
        0 // the sim's sit is immediate on arrival: no transition frames
    }
    fn in_furniture(&self) -> bool {
        self.me().has(flag::SEATED)
    }
    fn arrived(&self) -> bool {
        let e = self.me();
        !self.walking && e.ai.mode == mode::ACTIVITY && !e.has(flag::FURN_TARGET) && e.ai.goal.sub(e.pos).len_xy() <= ARRIVE
    }
    fn place(&self, r: RefId) -> Option<Place> {
        self.region.objects.get(&r).map(|o| Place { pos: o.pos, space: self.region.space, is_furniture: matches!(o.kind, ObjKind::Furniture { .. }) })
    }
    fn free_marker(&self, r: RefId) -> Option<u8> {
        let n = match self.region.objects.get(&r)?.kind {
            ObjKind::Furniture { markers, .. } => markers,
            _ => 1,
        };
        (0..n.min(255) as u8).find(|m| self.markers.get(&(r, *m)).is_none_or(|u| *u == self.form))
    }
    fn marker_user(&self, r: RefId, m: u8) -> RefId {
        self.markers.get(&(r, m)).copied().unwrap_or(0)
    }
    fn distance_sq(&self, r: RefId) -> f32 {
        match self.region.objects.get(&r) {
            Some(o) => {
                let d = o.pos.sub(self.me().pos);
                d.dot(d)
            }
            None => f32::MAX,
        }
    }
    fn seated(&self, u: RefId) -> bool {
        self.state.entities.values().any(|e| e.form == u && e.has(flag::SEATED))
    }
    fn mark(&mut self, r: RefId, m: u8, reserve: bool) {
        if reserve {
            self.markers.insert((r, m), self.form);
        } else if self.markers.get(&(r, m)) == Some(&self.form) {
            self.markers.remove(&(r, m));
        }
    }
    fn scan(&self, registry: Registry, centre: Vec3, space: Space, radius: f32) -> Vec<ScanRef> {
        if space != self.region.space {
            return Vec::new();
        }
        self.region
            .objects
            .iter()
            .filter(|(_, o)| {
                let d = o.pos.sub(centre);
                d.dot(d) <= radius * radius
            })
            .filter_map(|(&id, o)| {
                let kind = match (registry, o.kind) {
                    (Registry::Furniture, ObjKind::Furniture { mnam, markers }) => ScanKind::Furniture { mnam, markers, conditions_pass: self.region.may_use(self.form, o) },
                    (Registry::IdleMarkers, ObjKind::IdleMarker { .. }) => ScanKind::IdleMarker { usable_idle: true },
                    _ => return None,
                };
                let owner_ok = o.owner == 0 || self.owners.contains(&o.owner);
                Some(ScanRef { id, pos: o.pos, flagged: false, child_blocked: false, ignored_by_sandbox: false, owner_ok, kind })
            })
            .collect()
    }
}

/// (r662) A Sandbox package's Location as `Brain::add_sandbox` resolves it in `region` (near a reference of the region, or its cell);
/// Err: why the brain cannot (the NPC would hold its placed pose). The adoption asks this first (simhost `runs_package`).
pub fn sandbox_location(inputs: &SandboxInputs, region: &Region) -> Result<location::Resolved, String> {
    let (kind, value, _) = inputs.location;
    match kind {
        location::pldt::NEAR_REFERENCE => {
            let o = region.objects.get(&value).ok_or_else(|| format!("location reference {value:08X} is not in the region"))?;
            Ok(location::Resolved::Reference { id: value, pos: o.pos, space: region.space })
        }
        location::pldt::IN_CELL => Ok(location::Resolved::Cell { space: region.space }),
        k => Err(format!("location type {k} isn't resolved by the server yet")),
    }
}

impl Brain {
    /// Put the NPC (sim entity `entity`, reference `form`) on a Sandbox package. `owners`: the NPC's base form and its
    /// factions (for XOWN). Err when the package's Location can't be resolved in the region.
    pub fn add_sandbox(&mut self, entity: EntityId, form: RefId, owners: &[u32], package: u32, inputs: &SandboxInputs, region: &Region) -> Result<(), String> {
        let s: &Settings = &ENGINE;
        let (kind, _, radius) = inputs.location;
        let resolved = sandbox_location(inputs, region)?;
        let loc = location::allocate(kind, radius, resolved, s).ok_or("the location doesn't allocate")?;
        let p = sandbox::Params { allow: inputs.allow, preferred_path_only: inputs.preferred_path_only, energy: inputs.energy.unwrap_or(0.0), wander_min_dist: inputs.wander_min_dist };
        let mut ids = vec![form];
        ids.extend_from_slice(owners);
        self.npcs.insert(entity, Npc { form, owners: ids, package, sandbox: Sandbox::new(&p, loc, s), eye_on: None, wander_min: inputs.wander_min_dist, req: Default::default(), leaf: None });
        Ok(())
    }

    /// (r849) `add_sandbox` with the Location as the host resolved it for this actor (its editor location, its linked reference, a
    /// reference outside the region's own lists ...) and the actor's own path request. `leaf`: the tree leaf that runs it.
    #[allow(clippy::too_many_arguments)]
    pub fn add_sandbox_at(&mut self, entity: EntityId, form: RefId, owners: &[u32], package: u32, p: &sandbox::Params, loc: Location, req: crate::nav::cost::Req, leaf: Option<usize>) {
        let mut ids = vec![form];
        ids.extend_from_slice(owners);
        self.roams.remove(&entity);
        self.npcs.insert(entity, Npc { form, owners: ids, package, sandbox: Sandbox::new(p, loc, &ENGINE), eye_on: None, wander_min: p.wander_min_dist, req, leaf });
    }

    /// (r849) The Sandbox a tree's leaf runs, taken off `entity` when the leaf stops: its walk and its target's reservation go.
    fn drop_leaf_sandbox(&mut self, entity: EntityId, state: &State, inputs: &mut Vec<InputKind>) {
        if self.npcs.get(&entity).is_none_or(|n| n.leaf.is_none()) {
            return;
        }
        let n = self.npcs.remove(&entity).unwrap();
        self.roams.remove(&entity);
        if self.markers.get(&(n.sandbox.target, n.sandbox.marker)) == Some(&n.form) {
            self.markers.remove(&(n.sandbox.target, n.sandbox.marker));
        }
        if let Some(e) = state.entities.get(&entity).filter(|e| e.ai.mode == mode::ACTIVITY) {
            inputs.push(InputKind::Activity { entity, kind: 255, target: 0, pos: e.pos, furniture: false });
        }
    }

    /// (r993) The region calls the spaces by other names from now (its first navmesh with the worlds' table: Tamriel 0000003C is 00000D74 there;
    /// simhost `set_nav_window`): every place an NPC was given before keeps up with them. One left under the old name is in another space
    /// than the actor for good: no chain of load doors leads to it, and its path fails each time it is asked.
    pub fn rename_spaces(&mut self, name: &dyn Fn(Space) -> Space) {
        for n in self.npcs.values_mut() {
            n.sandbox.location.space = name(n.sandbox.location.space);
            if let Some(e) = &mut n.eye_on {
                e.observation.space = name(e.observation.space);
                e.end_pursuit.space = name(e.end_pursuit.space);
            }
        }
        for t in self.travels.values_mut() {
            t.rename_spaces(name);
        }
        for r in self.roams.values_mut() {
            r.rename_spaces(name);
        }
        for r in self.runs.values_mut() {
            r.rename_spaces(name);
        }
    }

    /// Give a Sandbox NPC its KeepAnEyeOn: the package's observation and end-pursuit areas (resolved by the caller).
    pub fn set_eye_on(&mut self, entity: EntityId, eye: EyeOn) -> bool {
        match self.npcs.get_mut(&entity) {
            Some(n) => {
                n.eye_on = Some(eye);
                true
            }
            None => false,
        }
    }

    /// Put an NPC on a Travel package: `loc` is the package's allocated Location, `tloc` Travel's view of it
    /// (`travel::travel_location`), `prefer_preferred_path` the template's third parameter.
    pub fn add_travel(&mut self, entity: EntityId, package: u32, loc: Location, tloc: crate::ai::travel::TravelLocation, prefer_preferred_path: Option<bool>, req: crate::nav::cost::Req) {
        let run = crate::ai::travel::start(prefer_preferred_path);
        self.travels.insert(entity, TravelNpc { package, loc, tloc, run, mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req, furniture: None });
    }

    /// Travel's progress for a snapshot: (NPC, package, the leaf's run, done). The path itself isn't kept: after a restore
    /// Travel's next update asks for a new one from where the NPC stands (as the engine re-paths after a load).
    pub fn travel_runs(&self) -> Vec<(EntityId, u32, crate::ai::travel::TravelRun, bool)> {
        self.travels.iter().map(|(id, t)| (*id, t.package, t.run, t.done)).collect()
    }

    /// Put back a snapshot's Travel (the Location rebuilt by the caller from the package).
    pub fn restore_travel(&mut self, entity: EntityId, package: u32, loc: Location, tloc: crate::ai::travel::TravelLocation, run: crate::ai::travel::TravelRun, done: bool, req: crate::nav::cost::Req) {
        self.travels.insert(entity, TravelNpc { package, loc, tloc, run, mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done, last: Vec3::ZERO, still: 0, doors: Default::default(), req, furniture: None });
    }

    /// One Travel update for every Travel NPC (the brain's cadence): the decompiled step over the Mover. `nav` is the
    /// navmesh (None: no path can be asked for, said so), `probe` the collision the close-point search uses.
    pub fn travel_tick(&mut self, state: &State, region: &Region, nav: Option<&crate::nav::sknav::NavData>, probe: Option<&dyn crate::nav::probe::Probe>) -> Vec<InputKind> {
        let mut inputs = Vec::new();
        let ids: Vec<EntityId> = self.travels.keys().copied().collect();
        crate::nav::slice::begin(self.searching.first().copied()); // (r1122: the search that was asked for first goes on)
        for id in ids {
            let t = self.travels.get_mut(&id).unwrap();
            if t.done {
                continue;
            }
            crate::worklog::set_actor(state.entities.get(&id).map_or(0, |e| e.form)); // (bosgame tick-cost: a measure)
            let r = travel_step(t, id, state, region, nav, probe, &mut self.notes, &mut inputs);
            crate::worklog::set_actor(0);
            if let Some(r) = r {
                if r != crate::ai::tree::Report::Running {
                    t.done = true;
                }
            }
        }
        // package trees (Sleep, Sit, ...): docs/re/AI.md 4.3
        {
            let _w = crate::worklog::span("package trees", String::new); // (r988: a measure)
            inputs.extend(self.run_packages(state, region, nav, probe));
        }
        inputs.extend(self.roam_tick(state, region, nav, probe)); // (r849)
        let waits = crate::nav::slice::end();
        self.searching.retain(|id| waits.contains(id));
        for id in waits {
            if !self.searching.contains(&id) {
                self.searching.push(id);
            }
        }
        if !self.door_shut_off {
            self.behind.tick(state, &mut inputs);
        }
        inputs
    }

    /// The server's switch for the doors NPCs shut behind them (SK_SIM_DOOR_SHUT, on by default).
    pub fn set_door_shut(&mut self, on: bool) {
        self.door_shut_off = !on;
        if !on {
            self.behind = Default::default();
        }
    }

    /// New notes since the last call (each different note once per NPC).
    pub fn take_notes(&mut self) -> Vec<(EntityId, String)> {
        let out: Vec<(EntityId, String)> = std::mem::take(&mut self.notes).into_iter().filter(|(e, n)| self.noted.get(e) != Some(n)).collect();
        for (e, n) in &out {
            self.noted.insert(*e, n.clone());
        }
        out
    }

    /// Take the NPC off its Sandbox (its package changed to one the brain doesn't run); its marker reservations go.
    pub fn remove(&mut self, entity: EntityId) -> bool {
        self.roams.remove(&entity); // (r849)
        if self.travels.remove(&entity).is_some() {
            return true;
        }
        if let Some(r) = self.runs.remove(&entity) {
            self.markers.retain(|_, u| *u != r.form());
            self.npcs.remove(&entity); // (r849: the Sandbox its tree's leaf ran)
            return true;
        }
        match self.npcs.remove(&entity) {
            Some(n) => {
                self.markers.retain(|_, u| *u != n.form);
                true
            }
            None => false,
        }
    }

    /// Who holds marker `m` of furniture `r` (a reference form), if anyone.
    pub fn marker_holder(&self, r: RefId, m: u8) -> Option<RefId> {
        self.markers.get(&(r, m)).copied()
    }

    /// (r915, the server's `SK_TAKEOVER_STATE`: simhost `Region::adopt`) An actor taken over IN furniture `r` (of `n` enabled markers)
    /// holds the first marker free for it, as its walk into it would have reserved (runner.rs `furniture_walk`'s rule). None: every
    /// marker is another actor's. Bookkeeping only: no entity changes here.
    pub fn hold_marker(&mut self, r: RefId, n: u32, form: RefId) -> Option<u8> {
        let m = (0..n.min(255) as u8).find(|m| self.markers.get(&(r, *m)).is_none_or(|u| *u == form))?;
        self.markers.insert((r, m), form);
        Some(m)
    }

    /// (r915) The markers `form` holds are free again (an actor released before the brain ran it: `remove` knows only those it runs).
    pub fn free_markers(&mut self, form: RefId) {
        self.markers.retain(|_, u| *u != form);
    }

    /// Whether the NPC's current package has completed: Some(true) for a Travel that arrived or a tree whose
    /// completing leaf succeeded, Some(false) while running, None for a package that never completes on its own
    /// (a Sandbox) or no package here.
    pub fn package_done(&self, entity: EntityId) -> Option<bool> {
        if let Some(t) = self.travels.get(&entity) {
            return Some(t.done);
        }
        self.runs.get(&entity).map(|r| r.complete)
    }

    /// (r1137) Is `entity` walking on a Travel of its package's tree now, and on no Escort: EscortPlayerWhenNear's second branch, which it is on
    /// while no player is within the first one's radius?
    pub fn travels_alone(&self, entity: EntityId) -> bool {
        self.runs.get(&entity).is_some_and(|r| r.on_travel_alone())
    }

    pub fn has_travel(&self, entity: EntityId) -> bool {
        self.travels.contains_key(&entity)
    }

    pub fn has(&self, entity: EntityId) -> bool {
        self.npcs.contains_key(&entity)
    }

    /// The Sandbox package the NPC runs here, if it runs one (server round 464: a re-put on it keeps the NPC's activity).
    pub fn sandbox_package(&self, entity: EntityId) -> Option<u32> {
        self.npcs.get(&entity).filter(|n| n.leaf.is_none()).map(|n| n.package)
    }

    /// One AI update without detection (KeepAnEyeOn is not evaluated).
    pub fn tick(&mut self, state: &State, region: &Region, clock: Clock) -> Vec<InputKind> {
        self.tick_with(state, region, clock, &mut |_, _| Err("no detection on this brain".into()))
    }

    /// One AI update (every third tick, 18 Hz): each NPC's sandbox decides; its actions become server inputs.
    /// `detect(npc, player)` is the NPC's detection of the player (ai/detection.rs): (level, lost) or why it can't be
    /// computed; KeepAnEyeOn fires only on a computed detection.
    pub fn tick_with(&mut self, state: &State, region: &Region, clock: Clock, detect: &mut dyn FnMut(EntityId, EntityId) -> Result<(i32, bool), String>) -> Vec<InputKind> {
        let s: &Settings = &ENGINE;
        let mut inputs = Vec::new();
        let ids: Vec<EntityId> = self.npcs.keys().copied().collect();
        for id in ids {
            let Some(e) = state.entities.get(&id) else { continue };
            if e.has(flag::DEAD) {
                continue;
            }
            let npc = self.npcs.get_mut(&id).unwrap();
            let loc: Location = npc.sandbox.location;
            let furniture = e.has(flag::SEATED).then(|| region.objects.get(&e.ai.target).map(|o| o.pos)).flatten();
            let inside = location::inside(&loc, &ActorAt { pos: e.pos, space: region.space, height: 128.0, support: 32.0, furniture }, None, s);
            // (r849) a walk by the navmesh is one path to its end; a wander's own path is the Wander's to finish
            let roam = self.roams.get(&id).map(|r| (r.walking(), r.walk_end()));
            let path = if let Some((walking, end)) = roam { end.filter(|_| walking).map(|dest| Path { dest, dest_space: region.space, done: false }) } else { (e.ai.mode == mode::ACTIVITY && !e.has(flag::SEATED)).then(|| Path { dest: e.ai.goal, dest_space: region.space, done: e.ai.goal.sub(e.pos).len_xy() <= ARRIVE }) };
            let mut rolls = Rolls { seed: state.seed, entity: id, stream: BRAIN_STREAM, tick: state.tick, n: 0 };
            let mut out = Vec::new();
            {
                let mut env = Env { state, region, clock, entity: id, form: npc.form, owners: &npc.owners, markers: &mut self.markers, walking: roam.is_some_and(|r| r.0) };
                // (r1126) at a furniture that refuses it: the engine stands it up off its marker and rolls again at once (0x14042EB70), and may
                // roll the same seat. Ours differs on purpose: the seat is left out until it has gone to something else, so one with no other
                // choice stands there instead of being sent to it at every update
                let t = npc.sandbox.target;
                if matches!(npc.sandbox.kind, Some(Activity::Sit | Activity::SitToEat | Activity::Special)) && region.refuses(npc.form, t) && e.ai.target == t && env.arrived() {
                    npc.sandbox.activity_failed(&mut env, &mut rolls, s, &mut out);
                } else {
                    npc.sandbox.update(&mut env, &mut rolls, s, inside, path, &mut out);
                }
            }
            for a in out {
                match a {
                    Action::Start { kind, target, marker } => {
                        // The activity's exec state reserves the target's marker (SitSleep, UseIdleMarker; AI.md 1.6): the
                        // picker's "somebody else took my target" test (pick_again) wants the actor as the marker's user,
                        // and "nobody" counts as taken. Without the reservation every Sandbox NPC re-picked on every
                        // update (18 Hz) and walked a new target each time: Delphine thrashing in the inn's hall on
                        // DelphineInnServices6x18 (sc-door-server-npc-*, batch-1124-2042: anim fidelity 0.0, the walk
                        // speed different in every game). A marker another actor holds stays theirs.
                        if target != 0 && marker != 0xFF && self.markers.get(&(target, marker)).is_none_or(|u| *u == self.npcs[&id].form) {
                            self.markers.insert((target, marker), self.npcs[&id].form);
                        }
                        self.roams.remove(&id); // (r849) whatever it walked to is no longer its target
                        if kind == Activity::Wander {
                            self.start_wander(id, state.tick); // (r849, roam.rs; nothing when it is off: the NPC stays put, as before)
                        }
                        // Eat on the seat it's in (after SitToEat), or the virtual eat: fake food and idles aren't decompiled
                        if kind == Activity::Eat || kind == Activity::Wander || target == 0 {
                            continue;
                        }
                        if let Some(o) = region.objects.get(&target) {
                            // (r1126: into one that refuses it, it walks but is never seated)
                            let furniture = matches!(o.kind, ObjKind::Furniture { .. }) && !region.refuses(self.npcs[&id].form, target);
                            if self.start_leg(id, o.pos, ENGINE.ai_marker_destination_radius, Some((kind as u8, target, o.pos, furniture))) {
                                continue; // (r849) there by the navmesh, then the activity
                            }
                            inputs.push(InputKind::Activity { entity: id, kind: kind as u8, target, pos: o.pos, furniture });
                        }
                    }
                    Action::Stop | Action::GetUp | Action::StopInteractingQuick => {
                        if matches!(a, Action::Stop) {
                            self.roams.remove(&id); // (r849)
                        }
                        if e.ai.mode == mode::ACTIVITY {
                            inputs.push(InputKind::Activity { entity: id, kind: 255, target: 0, pos: e.pos, furniture: false });
                        }
                    }
                    Action::ReturnToCentre { .. } => {
                        let (c, _) = (loc.centre, loc.space);
                        if self.start_leg(id, c, loc.radius.max(35.0), None) {
                            continue; // (r849)
                        }
                        inputs.push(InputKind::Activity { entity: id, kind: 254, target: 0, pos: c, furniture: false });
                    }
                    Action::PathDone => {}
                }
            }
            // KeepAnEyeOn (0x140423E80): a player inside the observation area, outside the end-pursuit area, detected
            let Some(eye) = self.npcs[&id].eye_on else { continue };
            for p in state.entities.values().filter(|p| p.kind == crate::state::Kind::Player) {
                let at = ActorAt { pos: p.pos, space: region.space, height: 128.0, support: 32.0, furniture: None };
                let in_obs = location::inside(&eye.observation, &at, None, s);
                let in_end = location::inside(&eye.end_pursuit, &at, None, s);
                if !in_obs || in_end {
                    continue;
                }
                let w = crate::ai::pursue::Watched {
                    is_self: false,
                    dead: p.has(flag::DEAD),
                    excluded_state: false,
                    in_observation_area: in_obs,
                    in_end_pursuit_area: in_end,
                    detection: match detect(id, p.id) {
                        Ok(d) => Some((d.0 as f32, d.1)),
                        Err(why) => {
                            self.notes.insert(id, format!("KeepAnEyeOn can't see player {}: {why}", p.id));
                            continue;
                        }
                    },
                };
                if crate::ai::pursue::keep_an_eye_on_fires(&w) {
                    // the Pursue package and its follow mover aren't wired yet: noted, the NPC carries on
                    self.notes.insert(id, format!("KeepAnEyeOn fires on player {} (Pursue isn't run yet: its follow mover isn't wired)", p.id));
                }
            }
        }
        inputs
    }

    /// A digest of the brain's own state (each NPC's Sandbox exec state, the marker reservations): the server's replay
    /// check compares it alongside the sim's state hash.
    pub fn hash(&self) -> u64 {
        let travels: Vec<_> = self.travels.iter().map(|(id, t)| (id, t.package, t.run, t.mover.dest(), t.sent, t.done)).collect();
        let mut text = format!("{:?}|{:?}|{:?}|{:?}", self.npcs.iter().map(|(id, n)| (id, n.package, &n.sandbox)).collect::<Vec<_>>(), self.markers, travels, self.runs);
        if !self.roams.is_empty() {
            text.push_str(&format!("|{:?}", self.roams.iter().map(|(id, r)| (id, r.digest())).collect::<Vec<_>>())); // (r849)
        }
        // (only when there is one: the digest of a brain with no door to shut is what it was)
        if !self.behind.is_empty() {
            text.push_str(&format!("|{:?}", self.behind));
        }
        xxhash_rust::xxh3::xxh3_64(text.as_bytes())
    }

    /// For logs: what each NPC is doing (activity, target, duration in game hours).
    pub fn describe(&self) -> Vec<String> {
        self.npcs.iter().map(|(_, n)| format!("{:08X}: {:?} on {:08X} for {:.3} h", n.form, n.sandbox.kind, n.sandbox.target, n.sandbox.duration)).collect()
    }
}

/// The Sleeping Giant Inn's sandbox references (cell 0x133C6): positions from the cell's exported refs, owners from XOWN,
/// MNAM from the FURN records and marker counts from the NIFs, as docs/re/AI.md 1.11 reads them (tests/ai_sandbox.rs uses
/// the same table). To come from an export (refs with XOWN, FURN MNAM, NIF marker counts) for other regions.
pub fn inn_region() -> Region {
    const ORGNAR: u32 = 0x13479;
    const DELPHINE: u32 = 0x13478;
    const INN_FACTION: u32 = 0x35D44;
    let mut objects = BTreeMap::new();
    let furn = |x: f32, y: f32, z: f32, owner: u32, mnam: u32, markers: u32| Object { pos: Vec3::new(x, y, z), owner, kind: ObjKind::Furniture { mnam, markers }, keyword: 0, asks_item: 0 };
    objects.insert(0xBD056, Object { pos: Vec3::new(-1262.0, 21.0, 0.0), owner: 0, kind: ObjKind::Marker, keyword: 0, asks_item: 0 }); // Orgnar's package centre
    objects.insert(0x98E60, Object { pos: Vec3::new(-1017.0, 10.0, 0.0), owner: 0, kind: ObjKind::Marker, keyword: 0, asks_item: 0 }); // OrderDrinksMarker
    objects.insert(0xADE0B, Object { pos: Vec3::new(-1004.0, 640.0, 0.0), owner: 0, kind: ObjKind::Marker, keyword: 0, asks_item: 0 }); // OrgnarKeepEyeonMarker
    objects.insert(0x2C745, furn(-1214.0, -33.0, 0.0, DELPHINE, 0x4000_0001, 1));
    objects.insert(0x6DEB4, furn(-1213.0, 79.0, 0.0, ORGNAR, 0x4000_0001, 1));
    objects.insert(0x26D7B, furn(-802.0, 295.0, -3.0, 0, 0x4000_0001, 1));
    for (id, x, y) in [(0x1341E, 2.0, -356.0), (0x5ED98, -508.0, -353.0), (0x5ED9A, -513.0, 357.0), (0x9DCE5, -258.0, 357.0), (0x600A8, 1.0, 357.0)] {
        objects.insert(id, furn(x, y, 0.0, 0, 0x4000_0003, 2));
    }
    for (id, x, y) in [(0x36341, -855.0, -816.0), (0x539E0, -936.0, -818.0), (0x9DCF8, -38.0, -138.0), (0x9DCF9, -63.0, 168.0), (0x9DCFA, 55.0, -1.0)] {
        objects.insert(id, furn(x, y, 0.0, 0, 0x4000_0001, 1));
    }
    objects.insert(0x539DB, furn(-1092.0, -829.0, 0.0, INN_FACTION, 0x8800_0001, 1));
    objects.insert(0x5EDA7, furn(-700.0, -829.0, 0.0, INN_FACTION, 0x8800_0001, 1));
    objects.insert(0x93BDC, furn(-1023.0, 818.0, 0.0, DELPHINE, 0x8800_0001, 1));
    for (id, x, y) in [(0x6410D, -875.0, -4.0), (0x6410E, -360.0, 159.0), (0x6410F, -788.0, 198.0), (0x64110, -773.0, -205.0), (0x64111, -216.0, -82.0), (0x64112, 97.0, -164.0)] {
        objects.insert(id, Object { pos: Vec3::new(x, y, 0.0), owner: INN_FACTION, kind: ObjKind::IdleMarker { base: 0 }, keyword: 0, asks_item: 0 });
    }
    Region { space: 0x133C6, objects, markers: BTreeMap::new(), placed: BTreeMap::new(), party: Vec::new(), own_doors: Vec::new(), of_id: BTreeMap::new(), locked_doors: Default::default(), no_doors: Default::default(), barred: Default::default(), lacks: Default::default() }
}

impl Region {
    /// (r1007) May `actor` use `o`: the engine's 0x140235830 (docs/re/AI.md 1.3), which the Sandbox's and Find's candidate tests ask: the
    /// base has no interaction keyword, or the actor has it (`Actor::HasKeyword`: its base's or its race's).
    pub fn may_use(&self, actor: RefId, o: &Object) -> bool {
        o.keyword == 0 || !self.barred.get(&actor).is_some_and(|b| b.contains(&o.keyword))
    }

    /// (r1126) Is `actor`'s entry into `r` refused: it asks for an item the actor does not hold? Not the candidate test's question (0x14042EEB0 has
    /// none for it): the engine picks the furniture, walks there, and the entry fails.
    pub fn refuses(&self, actor: RefId, r: RefId) -> bool {
        self.objects.get(&r).is_some_and(|o| o.asks_item != 0 && self.lacks.contains(&(actor, o.asks_item)))
    }

    /// A cell's region from the world export (`parse_with` keeping the cell): its furniture (MNAM from FM lines, the
    /// marker count from MNAM's marker bits), idle markers and every other placed reference as a plain marker (a
    /// package location's centre), with their owners (OW). `markers` = the furniture models' markers in the world.
    pub fn from_world(wd: &crate::worlddata::WorldData, cell: u32, markers: BTreeMap<RefId, Vec<(Vec3, f32)>>) -> Region {
        use crate::worlddata::BaseKind;
        let mut objects = BTreeMap::new();
        for r in wd.refs_in(cell) {
            let (Some(&pos), Some(&base)) = (wd.ref_pos.get(&r), wd.ref_base.get(&r)) else { continue };
            let kind = match wd.base_kind.get(&base) {
                Some(BaseKind::Furniture) => {
                    let mnam = wd.furn_mnam.get(&base).copied().unwrap_or(0);
                    ObjKind::Furniture { mnam, markers: (mnam & 0x00FF_FFFF).count_ones() }
                }
                Some(BaseKind::IdleMarker) => ObjKind::IdleMarker { base },
                Some(BaseKind::Npc) => continue,
                None => ObjKind::Marker,
            };
            objects.insert(r, Object { pos, owner: wd.owner.get(&r).copied().unwrap_or(0), kind, keyword: wd.users.keyword(base), asks_item: crate::worlddata::entry_item(base) });
        }
        Region { space: cell, objects, markers, placed: BTreeMap::new(), party: Vec::new(), own_doors: Vec::new(), of_id: BTreeMap::new(), locked_doors: Default::default(), no_doors: Default::default(), barred: Default::default(), lacks: Default::default() }
    }
}

/// The inn faction both innkeepers belong to (the XOWN of the inn's beds and idle markers).
pub const INN_FACTION: u32 = 0x35D44;

/// One update of a Travel (leaf or whole package): the decompiled step over the Mover, its decisions as server inputs.
/// Returns the leaf's report (None: the NPC isn't in the state).
#[allow(clippy::too_many_arguments)]
fn travel_step(t: &mut TravelNpc, id: EntityId, state: &State, region: &Region, nav: Option<&crate::nav::sknav::NavData>, probe: Option<&dyn crate::nav::probe::Probe>, notes: &mut BTreeMap<EntityId, String>, inputs: &mut Vec<InputKind>) -> Option<crate::ai::tree::Report> {
    use crate::ai::travel::{arrival, step, Step};
    use crate::ai::tree::Report;
    let e = state.entities.get(&id)?;
    crate::worklog::set_actor(e.form); // (r988: a measure: whose search a span names)
    let tick = state.tick;
    let locked = |form: u32| region.locked_doors.contains(&form) || state.entities.values().any(|d| d.kind == crate::state::Kind::Door && d.form == form && d.has(flag::LOCKED));
    // (r1122) his path is still searched for (nav/slice.rs): he waits, as the engine's actor does while his path is `Computing`
    if let Some(from) = t.mover.searching() {
        let far = crate::nav::mover::OFF_PATH_RADII * t.req.radius;
        if e.pos.sub(Vec3::new(from[0], from[1], from[2])).len() > far {
            t.mover.cancel(); // carried off: asked again from here
        } else {
            if crate::nav::slice::my_turn(id) {
                t.mover.search_on(tick, &locked, probe);
            }
            if t.mover.searching().is_some() {
                crate::nav::slice::waits(id);
            }
            return Some(Report::Running);
        }
    }
    let path = t.mover.state(tick);
    let inside = crate::ai::travel::inside(&t.tloc, e.pos, region.space);
    let as_loc = Location { radius: t.tloc.radius, ..t.loc };
    let mut now = step(&mut t.run.travel, &as_loc, path, t.mover.dest(), inside, e.has(flag::SEATED), false);
    // (r945) carried off its path: asked again from here, to the same goal (the path manager's rule, `nav::mover::path_again_on`)
    if let (true, Some((centre, arrive_radius))) = (now == Step::Walking, t.mover.off_path(e.pos, t.req.radius)) {
        now = Step::PathTo { centre, arrive_radius };
    }
    Some(match now {
        Step::Done => {
            let a = arrival(&t.tloc, !e.has(flag::SEATED), false, &mut t.run);
            inputs.push(InputKind::Activity { entity: id, kind: 255, target: 0, pos: e.pos, furniture: false });
            let turn = a.turn_to.map_or(String::new(), |(h, _)| format!("; it would turn to {h:.2} (turning isn't modelled)"));
            notes.insert(id, format!("Travel ({:08X}) arrived{turn}", t.package));
            Report::Succeeded
        }
        Step::GetUp => {
            inputs.push(InputKind::Activity { entity: id, kind: 255, target: 0, pos: e.pos, furniture: false });
            Report::Running
        }
        Step::PathTo { centre, arrive_radius } => {
            match nav {
                Some(d) => {
                    t.mover.set_space(region.space);
                    match t.furniture {
                        // into furniture: the walkable entry point nearest its marker (nav::furniture), arriving within 50
                        Some(marker) => {
                            if t.mover.request_furniture(d, &t.req, tick, e.pos, marker, t.tloc.space, &locked, probe).is_none() {
                                notes.insert(id, format!("Travel ({:08X}): no walkable entry point near the furniture's marker {marker:?}", t.package));
                            }
                        }
                        None => {
                            let mut req = t.req;
                            // (r852) a cell has no arrival radius (its 2.2e9 would end the leg to the load door where it starts): its goal is
                            // the place the load door comes out, and it is arrived once the actor is in the cell (`travel::inside`)
                            if arrive_radius < crate::ai::travel::CELL_RADIUS {
                                req.arrive = arrive_radius;
                            }
                            t.mover.request_with(d, &req, tick, e.pos, centre, t.tloc.space, &locked, probe);
                        }
                    }
                    if t.mover.searching().is_some() {
                        crate::nav::slice::waits(id);
                        if t.sent.is_some() {
                            inputs.push(InputKind::Activity { entity: id, kind: 255, target: 0, pos: e.pos, furniture: false }); // (not on along the old path)
                        }
                    }
                    t.sent = None;
                }
                None => {
                    notes.insert(id, format!("Travel ({:08X}) can't ask for a path: no navmesh loaded", t.package));
                }
            }
            Report::Running
        }
        Step::DropPath => {
            t.mover.cancel();
            // (r959) got up on a furniture's marker with no path from there: out of it, onto the point it went in from
            if crate::sim::leaves_seat_on() && e.ai.mode == mode::PACKAGE_HOLD && e.has(flag::FURN_TARGET) && !e.has(flag::SEATED) {
                let out = nav.and_then(|d| crate::nav::furniture::entry_point(d, region.space, [e.pos.x, e.pos.y, e.pos.z]));
                if let Some(p) = out.filter(|p| *p != [e.pos.x, e.pos.y, e.pos.z]) {
                    notes.insert(id, format!("Travel ({:08X}): no path from the furniture's marker: out of it at its entry point {p:?}", t.package));
                    inputs.push(InputKind::Place { entity: id, pos: Vec3::new(p[0], p[1], p[2]), yaw: e.yaw });
                    return Some(Report::Running);
                }
            }
            // (r945) held at its placed pose and not on the ground: let down where it is, and asked again from there
            if crate::sim::walker_settles_on() && e.ai.mode == mode::PACKAGE_HOLD && !e.has(flag::GROUNDED) {
                inputs.push(InputKind::Activity { entity: id, kind: KIND_TRAVEL, target: 0, pos: e.pos, furniture: false });
            }
            notes.insert(id, format!("Travel ({:08X}): the path failed; asking again", t.package));
            Report::Running
        }
        Step::Walking => {
            // a closed hinged door in front: opened with the door's own Activate, the NPC as activator (AI.md 7.3; the
            // probe-to-handler link is the one step not proven in the exe). The box is the sim's body (phys BODY_R,
            // BODY_H) sized as the engine sizes it from an actor's bounds.
            let heading = [crate::dmath::sin(e.yaw), crate::dmath::cos(e.yaw)];
            let half = crate::nav::follow::probe_box(2.0 * crate::phys::BODY_R, 2.0 * crate::phys::BODY_R, crate::phys::BODY_H, 1.0);
            let draw = Rolls { seed: state.seed, entity: id, stream: BRAIN_STREAM, tick, n: 7 }.next_f32();
            if let Some(door) = t.doors.door_to_open(state, id, heading, half, draw).filter(|_| !region.no_doors.contains(&id)) {
                inputs.push(InputKind::Activate { entity: id, target: door });
            }
            t.still = if e.pos.sub(t.last).len() < 2.0 { t.still + 1 } else { 0 };
            t.last = e.pos;
            if t.still == STALL_UPDATES {
                notes.insert(id, format!("Travel ({:08X}) stalled at ({:.0}, {:.0}, {:.0}): something in its way (a locked door, a door panel, another actor)", t.package, e.pos.x, e.pos.y, e.pos.z));
            }
            // (r977) a wall the navmesh does not know: round it, looked for at the stall and each half minute he still stands
            if t.still == STALL_UPDATES || t.still > 0 && t.still % (30 * 18) == 0 {
                crate::worklog::set_actor(e.form); // (bosgame tick-cost: a measure: whose search a span names)
                if probe.is_some_and(|p| t.mover.round_wall(p, e.pos)) {
                    t.sent = None;
                    notes.insert(id, format!("Travel ({:08X}) goes round what stands at ({:.0}, {:.0}, {:.0}) (SK_PATH_ROUND_WALLS)", t.package, e.pos.x, e.pos.y, e.pos.z));
                }
            }
            // (r977) and how long it has stood there, each half minute (18 updates a second): tools/test/ground_census.py reads it from a leg's log
            if t.still > 0 && t.still % (30 * 18) == 0 {
                notes.insert(id, format!("Travel ({:08X}) has stood {} s at ({:.0}, {:.0}, {:.0}); {}", t.package, t.still / 18, e.pos.x, e.pos.y, e.pos.z, t.mover.ahead()));
            }
            if let Some(door) = t.mover.update(tick, e.pos, NODE_REACH) {
                notes.insert(id, format!("Travel ({:08X}) reached load door {door:08X}: its host crosses it (a region of the server's interiors), else it waits", t.package));
                // (r628b) the door is the input's target: the host (simhost `take_door_crossings`) takes the actor through it
                inputs.push(InputKind::Activity { entity: id, kind: 255, target: door, pos: e.pos, furniture: false });
                return Some(Report::Failed);
            }
            if let Some(w) = t.mover.aim(e.pos, t.req.radius, NODE_REACH) {
                if t.sent != Some(w) {
                    t.sent = Some(w);
                    inputs.push(InputKind::Activity { entity: id, kind: KIND_TRAVEL, target: 0, pos: Vec3::new(w[0], w[1], w[2]), furniture: false });
                }
            }
            Report::Running
        }
    })
}

#[path = "roam.rs"]
mod roam;
#[path = "runner.rs"]
mod runner;
pub use runner::{OwnDoor, PackageSpec, PatrolNode, PatrolSpec};
