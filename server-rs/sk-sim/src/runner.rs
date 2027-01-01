//! Packages run as their template's procedure tree (docs/re/AI.md 4.3, ai/tree.rs): the tree decides which procedure
//! runs; each procedure (a leaf) is the decompiled one where it is wired here, its decisions server inputs like the
//! Sandbox's and Travel's. Wired: Travel (over the nav Mover), Find (AI.md 2.2), Sit and Sleep (2.3, 15.1), Wait (17.1, mq-run
//! round 278: stands where it is, its time counted down; `ai/wait.rs`), Patrol, Guard, Flee (r716, AI.md 25.3, `ai/flee.rs`), Escort (r757,
//! AI.md 17.7 / 25.1, `ai/escort.rs`, with the server's SK_ESCORT_LEAF). A leaf that isn't wired yet keeps running and is noted (the NPC
//! stands): nothing is invented.
use super::*;
use crate::ai::find::{find, FindRef};
use crate::ai::sitsleep::{self, Enter, SitEnv, SitStep};
use crate::ai::travel::TravelLocation;
use crate::ai::tree::{Leaves, Node, Report, Tree, TreeState};
use std::sync::Arc;

// (r850) one module a leaf: `run` keeps only its hook
#[path = "runner_activate.rs"]
mod activate_leaf;
#[path = "runner_follow.rs"]
mod follow_leaf;
#[path = "runner_lock.rs"]
mod lock;
#[path = "runner_hunt.rs"]
pub mod hunt;
#[path = "runner_useweapon.rs"]
mod useweapon_leaf;

pub use lock::OwnDoor;

/// (r716) fAIMoveDistanceToRecalcTravelToActor (no master overrides it): a Travel to an actor's Location re-paths once the actor is this
/// far from where the path was aimed (AI.md 7; simhost `retravel` keeps the same rule for scenes' alias walks).
const RECALC_TO_ACTOR: f32 = 100.0;

/// What the server resolved of a package for its tree: the template's tree and the package's inputs by id.
#[derive(Clone, Default)]
pub struct PackageSpec {
    pub package: u32,
    pub tree: Tree,
    /// Location inputs (by input id): the allocated Location and Travel's view of it
    pub locations: BTreeMap<u8, (Location, TravelLocation)>,
    /// TargetSelector inputs: (kind, value) as PTDA has them (2 = an object type)
    pub selectors: BTreeMap<u8, (i32, u32)>,
    /// (mq-run round 278) Float and Bool inputs (by input id): Wait's time (parameter 0) and "Stop Movement Flag" (parameter 1)
    pub floats: BTreeMap<u8, f32>,
    pub bools: BTreeMap<u8, bool>,
    /// (round 278) the Wait leaf is run (the server's `SK_WAIT_LEAF`, default on); off: Wait is unwired as before
    pub wait: bool,
    /// (r849) the Eat leaf runs (SK_EAT_LEAF)
    pub eat: bool,
    /// (mq-run round 369) a Patrol package's route (AI.md 17.4), resolved by the server; None: not a Patrol, or a node it cannot place
    /// (r850: by the input its start is, the leaf's parameter 0: a tree may have several Patrol leaves)
    pub patrol: BTreeMap<u8, PatrolSpec>,
    /// (r636) the Guard leaf is run (the server's `SK_GUARD_LEAF`, default on); off: Guard is unwired as before
    pub guard: bool,
    /// (r716) SingleRef inputs (by input id) the server resolved to a reference (a specific reference, or a quest alias's fill):
    /// SitTarget's Sit target, a Flee's threat
    pub refs: BTreeMap<u8, RefId>,
    /// (r716) Location inputs near a reference (by input id): the reference and the written radius. The runner follows the reference
    /// where it is now (`Ctx::ref_pos`): a Travel to it re-paths once it has moved fAIMoveDistanceToRecalcTravelToActor (AI.md 7), and
    /// GetWithinPackageLocation is judged against it (`live`)
    pub location_refs: BTreeMap<u8, (RefId, f32)>,
    /// (r716) nodes whose conditions are all GetWithinPackageLocation (325): judged as the runner runs (`Ctx::applies`), from where
    /// the actor and the Location's reference are now; `node_conditions` has no verdict for them
    pub live: BTreeMap<usize, Vec<crate::ai::conditions::Item>>,
    /// (r716) the region is an interior cell (a Flee's default distances)
    pub interior: bool,
    /// (r757) the Escort leaf is run (the server's `SK_ESCORT_LEAF`, default off); off: Escort is unwired as before
    pub escort: bool,
    /// (r850) the Follow, FollowTo, Activate and UseIdleMarker leaves are run (the server's `SK_STORY_LEAVES`, default on); off: unwired
    pub story_leaves: bool,
    /// (r852) the LockDoors / UnlockDoors leaf (runner_lock.rs; the server's `SK_LOCK_LEAF`) and the HoldPosition leaf (AI.md 17.8;
    /// `SK_HOLD_LEAF`) are run; off: unwired as before
    pub lock: bool,
    pub hold: bool,
    /// (r869) the UseWeapon leaf (AI.md 17.9, `ai/useweapon.rs`; the server's `SK_USEWEAPON_LEAF`, default on); off: unwired as before
    pub use_weapon: bool,
    /// (r852) whose doors are its own: its base, then its factions
    pub door_owners: Vec<u32>,
    /// (r898, the server's `SK_UNLOCK_AT_START`) PKDT flag 0x40: when the package is set its owner unlocks its doors within 5000
    /// (0x1405E38D0, runner_lock.rs `unlock_at_start`)
    pub unlock_at_start: bool,
    /// per node: its conditions' verdict (Err: they read what the server doesn't know); a node without conditions is absent
    pub node_conditions: BTreeMap<usize, Result<bool, String>>,
    /// the NPC's reference and the owners it counts as (its base, its factions)
    pub form: RefId,
    pub owners: Vec<u32>,
    /// its own path request (Req::for_actor)
    pub req: crate::nav::cost::Req,
    /// (r849) the tree's Sandbox nodes the host resolved: their parameters and Location (a node absent: Unwired, as before)
    pub sandboxes: BTreeMap<usize, (crate::ai::sandbox::Params, Location)>,
    /// (r983, the server's `SK_SANDBOX_NODE_DOOR`) the tree's Sandbox nodes whose Location is in another space: the way there. The engine's
    /// Sandbox walks its actor to its Location first (AI.md 1.1); the region behind the door runs the Sandbox itself.
    pub sandbox_ways: BTreeMap<usize, (Location, crate::ai::travel::TravelLocation)>,
}

/// (mq-run round 369) A patrol node: the reference, where it is, what it is, and its patrol idle time (XPRD; None: the export
/// does not carry it).
#[derive(Clone, Debug)]
pub struct PatrolNode {
    pub id: RefId,
    pub pos: Vec3,
    pub kind: crate::ai::patrol::NodeKind,
    pub idle: Option<f32>,
}

/// (round 369) A Patrol package's inputs as the server resolved them: the route (`ai::patrol::build` over the linked references),
/// its nodes in the route's order, parameter 1 "Patrol Radius", 2 "Repeatable?", 3 "Start At Nearest?".
#[derive(Clone, Debug)]
pub struct PatrolSpec {
    pub route: crate::ai::patrol::Route,
    pub nodes: Vec<PatrolNode>,
    pub radius: f32,
    pub repeatable: bool,
    pub nearest: bool,
}

/// (round 369) A Patrol leaf's run: the route's state, the walk to its current node, when it stopped there, the seat it holds.
#[derive(Clone, Debug)]
struct PatrolRun {
    route: crate::ai::patrol::Route,
    walk: Option<Box<TravelNpc>>,
    stopped: Option<crate::state::Tick>,
    seat: Option<(RefId, u8)>,
}

#[derive(Clone, Debug)]
enum Leaf {
    Travel(Box<TravelNpc>),
    /// the next scan's tick (the rescan timer while the list is empty)
    Find { next_scan: crate::state::Tick },
    /// the furniture it is going into, and the walk there (a precise path to it: sitsleep::approach)
    SitSleep { entering: Option<RefId>, walk: Option<Box<TravelNpc>> },
    /// (round 278) Wait (AI.md 17.1): the seconds left, and the tick of its last update
    Wait { st: crate::ai::wait::WaitState, last: crate::state::Tick },
    /// (round 369) Patrol (AI.md 17.4)
    Patrol(Box<PatrolRun>),
    /// (r636) Guard (AI.md 17.3): the actor it last could not judge (said once per actor)
    Guard { undecided: Option<RefId> },
    /// (r716) Flee (AI.md 25.3, `ai/flee.rs`): the flee-from state, the tick of its last update, its own path, whether it asked one,
    /// and the waypoint last sent
    Flee { st: crate::ai::flee::State, last: crate::state::Tick, mover: Box<crate::nav::mover::Mover>, asked: bool, sent: Option<[f32; 3]> },
    /// (r757) Escort (AI.md 17.7 / 25.1, `ai/escort.rs`)
    Escort(Box<EscortRun>),
    /// (r849) Eat (AI.md 15.2): it never ends by itself; beside its Sit the actor eats as long as the package holds
    Eat,
    /// (r849) Sandbox inside a tree: the brain runs it (the same exec state as a whole Sandbox package's) while the leaf runs
    Sandbox,
    /// (r850) Follow / FollowTo (AI.md 10.3 / 25.2, `ai/follow.rs`)
    Follow(Box<follow_leaf::FollowRun>),
    /// (r850) Activate on a reference that is no furniture (AI.md 17.6, `ai/activate.rs`): how many activations are left, the walk there
    Activate { left: i32, walk: Option<Box<TravelNpc>> },
    /// (r850) UseIdleMarker (AI.md 15.4): the walk to the marker; None: at it. (r891) The marker reference and its idles' clock
    /// (runner_activate.rs `MarkerIdles`)
    IdleMarker { walk: Option<Box<TravelNpc>>, idles: Box<activate_leaf::MarkerIdles> },
    /// (r852) LockDoors / UnlockDoors (AI.md 17.2)
    Lock(lock::LockRun),
    /// (r852) HoldPosition (AI.md 17.8): it stands where it is and never ends; its Location is its combat's tether
    Hold,
    /// (r869) UseWeapon (AI.md 17.9)
    UseWeapon(Box<useweapon_leaf::UseWeaponRun>),
    Unwired,
}

/// (r757) An Escort leaf's run: the procedure's exec state (`ai::escort::State`), the walk to the Destination while it walks (None:
/// standing: waiting for the party, or not set off yet), the tick of its last update, and the last thing it said (said once).
#[derive(Clone, Debug)]
struct EscortRun {
    st: crate::ai::escort::State,
    walk: Option<Box<TravelNpc>>,
    last: crate::state::Tick,
    said: String,
}

#[derive(Clone)]
pub(super) struct Run {
    spec: Arc<PackageSpec>,
    tree: TreeState,
    leaves: BTreeMap<usize, Leaf>,
    /// ObjectList inputs filled by Find (by input id)
    lists: BTreeMap<u8, Vec<RefId>>,
    /// (r851) the lists whose Find the server could not judge: not empty, unknown
    unknown: std::collections::BTreeSet<u8>,
    started: bool,
    next_full: crate::state::Tick,
    /// the package completed (a leaf with FNAM bit 0 succeeded): nothing more runs, the NPC stays as it is
    pub(super) complete: bool,
    /// (r898) the package-start unlock (PKDT 0x40) is still to run
    unlock_pending: bool,
    /// (r850) its own activations left it carrying (the graph variable "isCarryItem" of a carry pile's script; not at a package's start)
    carrying: bool,
}

impl Leaf {
    /// (r993) `Brain::rename_spaces` for the leaf's walk. Every kind of leaf is named, so a new one that keeps a space is not forgotten.
    fn rename_spaces(&mut self, name: &dyn Fn(u32) -> u32) {
        let walk = match self {
            Leaf::Travel(t) => return t.rename_spaces(name),
            Leaf::Flee { mover, .. } => return mover.rename_spaces(name),
            Leaf::SitSleep { walk, .. } | Leaf::Activate { walk, .. } | Leaf::IdleMarker { walk, .. } => walk,
            Leaf::Patrol(p) => &mut p.walk,
            Leaf::Escort(e) => &mut e.walk,
            Leaf::Follow(f) => &mut f.walk,
            Leaf::UseWeapon(u) => &mut u.walk,
            Leaf::Find { .. } | Leaf::Wait { .. } | Leaf::Guard { .. } | Leaf::Eat | Leaf::Sandbox | Leaf::Lock(_) | Leaf::Hold | Leaf::Unwired => return,
        };
        if let Some(t) = walk {
            t.rename_spaces(name);
        }
    }
}

impl Run {
    /// (r1137) `Brain::travels_alone`.
    pub(super) fn on_travel_alone(&self) -> bool {
        self.leaves.values().any(|l| matches!(l, Leaf::Travel(_))) && !self.leaves.values().any(|l| matches!(l, Leaf::Escort(_)))
    }
    pub(super) fn form(&self) -> RefId {
        self.spec.form
    }
    /// (r993) `Brain::rename_spaces`: the package's resolved Locations and what its leaves walk to.
    pub(super) fn rename_spaces(&mut self, name: &dyn Fn(u32) -> u32) {
        let s = Arc::make_mut(&mut self.spec);
        for (loc, tloc) in s.locations.values_mut().chain(s.sandbox_ways.values_mut()) {
            (loc.space, tloc.space) = (name(loc.space), name(tloc.space));
        }
        for (_, loc) in s.sandboxes.values_mut() {
            loc.space = name(loc.space);
        }
        for l in self.leaves.values_mut() {
            l.rename_spaces(name);
        }
    }
}

impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Run {{ package: {:08X}, tree: {:?}, leaves: {:?}, lists: {:?}, complete: {} }}", self.spec.package, self.tree, self.leaves, self.lists, self.complete)
    }
}

impl Brain {
    /// (r849) What the server has `id` doing right now, for a check that it does its package: the words, and whether it is something (false:
    /// the NPC stands because nothing runs: no driver entry, a leaf the runner lacks, a Patrol with no route here, a Sandbox that found
    /// nothing to do).
    pub fn doing(&self, id: EntityId) -> (String, bool) {
        if let Some(r) = self.runs.get(&id) {
            let mut all = Vec::new();
            for l in r.leaves.values() {
                all.push(match l {
                    Leaf::Travel(t) if t.done => ("Travel: there", true),
                    Leaf::Travel(_) => ("Travel", true),
                    Leaf::Find { .. } => ("Find", false),
                    Leaf::SitSleep { .. } => ("Sit/Sleep", true),
                    Leaf::Wait { .. } => ("Wait", true),
                    Leaf::Patrol(_) => ("Patrol", true),
                    Leaf::Guard { .. } => ("Guard", true),
                    Leaf::Flee { .. } => ("Flee", true),
                    Leaf::Escort(_) => ("Escort", true),
                    Leaf::Lock(_) => ("LockDoors/UnlockDoors", true),
                    Leaf::Hold => ("HoldPosition", true),
                    Leaf::UseWeapon(_) => ("UseWeapon", true),
                    Leaf::Eat => ("Eat", true),
                    Leaf::Follow(_) => ("Follow", true),
                    Leaf::Activate { .. } => ("Activate", true),
                    Leaf::IdleMarker { .. } => ("UseIdleMarker", true),
                    Leaf::Sandbox => continue,
                    Leaf::Unwired => ("a leaf that cannot run", false),
                });
            }
            let sandbox = self.npcs.get(&id).map(|n| self.sandbox_doing(id, n));
            if r.complete {
                all.push(("its package completed", true));
            }
            let words = all.iter().map(|x| x.0.to_string()).chain(sandbox.iter().map(|x| x.0.clone())).collect::<Vec<_>>().join(" + ");
            let some = all.iter().any(|x| x.1) || sandbox.is_some_and(|x| x.1);
            return (if words.is_empty() { "its tree runs no leaf".into() } else { words }, some);
        }
        if let Some(n) = self.npcs.get(&id) {
            return self.sandbox_doing(id, n);
        }
        match self.travels.get(&id) {
            Some(t) => (if t.done { "Travel: there" } else { "Travel" }.into(), true),
            None => ("no package runs".into(), false),
        }
    }

    /// (r989) Whether `id`'s package tree runs a Sandbox now (its conditions hold and nothing before it took the turn). None: no tree.
    pub fn tree_sandboxes_now(&self, id: EntityId) -> Option<bool> {
        self.runs.get(&id).map(|r| r.leaves.values().any(|l| matches!(l, Leaf::Sandbox)))
    }

    /// (r989, tests) What `id`'s Sandbox may do and where it looks for it: its allow flags, its Location, the candidates its last rescan
    /// kept that carry a reference, and whether it has an activity. None: it runs no Sandbox.
    pub fn sandbox_state(&self, id: EntityId) -> Option<(u32, sandbox::Location, Vec<RefId>, bool)> {
        let s = &self.npcs.get(&id)?.sandbox;
        Some((s.allow, s.location, s.candidates.iter().map(|c| c.target).filter(|&r| r != 0).collect(), s.kind.is_some()))
    }

    /// (r989, tests) Who holds `r`'s markers (a seat in use or walked to: AI.md 1.6), by reference.
    pub fn marker_users(&self, r: RefId) -> Vec<RefId> {
        self.markers.range((r, 0)..=(r, u8::MAX)).map(|(_, &u)| u).collect()
    }

    fn sandbox_doing(&self, id: EntityId, n: &Npc) -> (String, bool) {
        match n.sandbox.kind {
            Some(Activity::Wander) => ("Sandbox: Wander".into(), self.roams.contains_key(&id)),
            Some(k) => (format!("Sandbox: {k:?}"), true),
            None => (format!("Sandbox: nothing (allow {:X})", n.sandbox.allow), false),
        }
    }
}

struct Ctx<'a> {
    run: &'a mut Run,
    id: EntityId,
    state: &'a State,
    region: &'a Region,
    nav: Option<&'a crate::nav::sknav::NavData>,
    probe: Option<&'a dyn crate::nav::probe::Probe>,
    notes: &'a mut BTreeMap<EntityId, String>,
    inputs: &'a mut Vec<InputKind>,
    markers: &'a mut BTreeMap<(RefId, u8), RefId>,
    activations: &'a mut Vec<(RefId, RefId, i32)>,
    /// (r855) who a Guard confronts this update: (the guard, the actor)
    hunts: &'a mut Vec<(RefId, RefId)>,
    rolls: Rolls,
    /// (r852) the doors this update locks (true) or unlocks: `Brain::take_locks`
    locks: &'a mut Vec<(RefId, bool)>,
    /// (r871) what this update shows the games (present.rs; `Brain::take_shows`)
    shows: &'a mut Vec<crate::present::Show>,
}

impl Ctx<'_> {
    fn me(&self) -> &crate::state::Entity {
        &self.state.entities[&self.id]
    }
    fn proc(&self, node: usize) -> (&str, &[u8]) {
        match &self.run.spec.tree.nodes[node] {
            Node::Procedure { name, params, .. } => (name.as_str(), params.as_slice()),
            _ => ("", &[]),
        }
    }
    fn note(&mut self, s: String) {
        self.notes.insert(self.id, s);
    }

    /// (r716) Where reference `r` is now in this region's space, and whether it is dead: a body this region simulates (an NPC or a
    /// player), else where the server has placed it (`Region::placed`: the story's place), else a placed object. None: elsewhere or
    /// not known.
    fn ref_pos(&self, r: RefId) -> Option<(Vec3, bool)> {
        use crate::state::Kind;
        if r == 0x14 {
            // (r850) the player a package names: the nearest party member here (ai/escort.rs' co-op rule)
            let me = self.me().pos;
            return self.players_here().into_iter().min_by(|a, b| a.sub(me).len().total_cmp(&b.sub(me).len())).map(|p| (p, false));
        }
        if let Some(e) = self.state.entities.values().find(|e| e.form == r && matches!(e.kind, Kind::Npc | Kind::Player)) {
            return Some((e.pos, e.has(flag::DEAD)));
        }
        if let Some(&(space, p)) = self.region.placed.get(&r) {
            return (space == self.region.space).then_some((p, false));
        }
        self.region.objects.get(&r).map(|o| (o.pos, false))
    }

    /// (r757) Where the player a package names (`tgt=0,14`) is: every party member in this region's space, as the server has them (the
    /// region's own player bodies, and the party it was told, `Region::party`). The engine has one player; the server's co-op rule
    /// makes each member that player (ai/escort.rs).
    fn players_here(&self) -> Vec<Vec3> {
        use crate::state::Kind;
        let mut v: Vec<Vec3> = self.state.entities.values().filter(|e| e.kind == Kind::Player && !e.has(flag::DEAD)).map(|e| e.pos).collect();
        v.extend(self.region.party.iter().filter(|p| p.0 == self.region.space).map(|p| p.1));
        v
    }

    /// (r757) Every party member wherever it is (this region's naming of its space), for a follower in another space (behind a door).
    fn party_count(&self) -> usize {
        use crate::state::Kind;
        self.state.entities.values().filter(|e| e.kind == Kind::Player && !e.has(flag::DEAD)).count() + self.region.party.len()
    }

    /// (r716) A live node's conditions (all GetWithinPackageLocation, 0x1402F1E30): each item compares 1 or 0 for "the actor is within
    /// the package's Location input `p1`" (`location::within_ref`, 0x1403F7320, the subject an actor: the floor
    /// fAIDistanceRadiusMinLocation) where its reference is now; combined as the engine's list (`list_true_with`). A Location the
    /// server has no reference or place for: the node does not run, said.
    fn live_true(&mut self, node: usize, items: &[crate::ai::conditions::Item]) -> bool {
        let me = self.me().pos;
        let spec = self.run.spec.clone();
        let mut missing: Option<u8> = None;
        let players = self.players_here();
        let carrying = self.run.carrying;
        let r = crate::ai::conditions::list_true_with(items, &mut |it| {
            // (r757) GetWithinDistance (639, 0x1402E5CF0) with its parameters from the package data (flag 0x08): the subject within input
            // p2's distance (an integer read as a float) of input p1's reference. The player (`tgt=0,14`): every party member here, the
            // nearest one decides (ai/escort.rs's co-op rule; the alias escort walk's "Travel if player is outside this radius")
            // (r850) GetGraphVariableInt "isCarryItem": whether it carries, as its own activations left it
            if it.func == 675 {
                let value = if it.op_flags & 0x04 != 0 { f32::NAN } else { f32::from_bits(it.value_bits) };
                return Ok(crate::ai::conditions::compare(it.op(), carrying as i32 as f32, value));
            }
            if it.func == 639 {
                let d = spec.floats.get(&(it.p2 as u8)).map(|&f| f as i64 as f32).or_else(|| spec.refs.get(&(it.p2 as u8)).map(|_| 0.0));
                let target: Option<Vec<Vec3>> = match spec.refs.get(&(it.p1 as u8)) {
                    Some(&0x14) => Some(players.clone()),
                    Some(&r) => self.ref_pos(r).map(|p| vec![p.0]),
                    None => None,
                };
                let (Some(d), Some(target)) = (d, target) else {
                    missing.get_or_insert(it.p1 as u8);
                    return Err(crate::ai::conditions::Unsupported { func: it.func, run_on: it.run_on, form: spec.package });
                };
                let within = target.iter().any(|p| {
                    let v = p.sub(me);
                    v.dot(v) < d * d
                });
                let value = if it.op_flags & 0x04 != 0 { f32::NAN } else { f32::from_bits(it.value_bits) };
                return Ok(crate::ai::conditions::compare(it.op(), if within { 1.0 } else { 0.0 }, value));
            }
            // (r851) a Find's list (an ObjectList input): IsNullPackageData (611, 0x1402F1C60: 1 when nothing in the list is a reference,
            // 0x1403FF480) and GetDead (46) on its first object (0x1403FF6E0; none: no subject, so the item is false)
            if it.func == crate::ai::conditions::FIXED {
                return Ok(it.p1 != 0);
            }
            if it.func == 611 || it.func == 46 {
                let id = if it.func == 611 { it.p1 } else { it.p3 as u32 } as u8;
                let first = self.run.lists.get(&id).and_then(|l| l.first().copied()).or_else(|| spec.refs.get(&id).copied()).filter(|&r| r != 0);
                if self.run.unknown.contains(&id) {
                    missing.get_or_insert(id);
                    return Err(crate::ai::conditions::Unsupported { func: it.func, run_on: it.run_on, form: spec.package });
                }
                let v = match (it.func, first) {
                    (611, r) => r.is_none() as u8 as f32,
                    (_, None) => return Ok(false),
                    // (an object that is no actor is never dead: 0x1402E6DD0)
                    (_, Some(r)) => match (self.state.entities.values().find(|e| e.form == r), self.region.objects.contains_key(&r)) {
                        (Some(e), _) => e.has(flag::DEAD) as u8 as f32,
                        (None, true) => 0.0,
                        (None, false) => {
                            missing.get_or_insert(id);
                            return Err(crate::ai::conditions::Unsupported { func: it.func, run_on: it.run_on, form: spec.package });
                        }
                    },
                };
                let value = if it.op_flags & 0x04 != 0 { f32::NAN } else { f32::from_bits(it.value_bits) };
                return Ok(crate::ai::conditions::compare(it.op(), v, value));
            }
            let id = it.p1 as u8;
            // (r852) the Location is a cell: within it is in that cell
            if let Some((loc, _)) = spec.locations.get(&id).filter(|l| !l.0.is_point) {
                let value = if it.op_flags & 0x04 != 0 { f32::NAN } else { f32::from_bits(it.value_bits) };
                return Ok(crate::ai::conditions::compare(it.op(), (loc.space == self.region.space) as u8 as f32, value));
            }
            let at = spec.location_refs.get(&id).and_then(|&(r, radius)| self.ref_pos(r).map(|p| (p.0, radius)));
            let Some((at, radius)) = at else {
                missing.get_or_insert(id);
                return Err(crate::ai::conditions::Unsupported { func: it.func, run_on: it.run_on, form: spec.package });
            };
            let within = crate::ai::location::within_ref(me, at, radius, ENGINE.ai_distance_radius_min_location, &ENGINE);
            let value = if it.op_flags & 0x04 != 0 { f32::NAN } else { f32::from_bits(it.value_bits) };
            Ok(crate::ai::conditions::compare(it.op(), if within { 1.0 } else { 0.0 }, value))
        });
        match r {
            Ok(b) => b,
            Err(_) => {
                let s = format!("package {:08X}: node {node}'s GetWithinPackageLocation / GetWithinDistance / Find list: input {:02X} has no reference the server places: it doesn't run", spec.package, missing.unwrap_or(0xFF));
                self.note(s);
                false
            }
        }
    }

    /// The walk into furniture `r` (SitSleep's, and a Patrol's furniture node): its first free marker reserved (None: none is free),
    /// and a point Location at that marker (its place from the model's BSFurnitureMarkerNode; the furniture's position where the
    /// server lacks the model) within fAIMarkerDestinationRadius, precise (sitsleep::approach).
    fn furniture_walk(&mut self, r: RefId) -> (Option<u8>, Box<TravelNpc>) {
        let me = self.run.spec.form;
        let n = match self.region.objects.get(&r).map(|o| o.kind) {
            Some(ObjKind::Furniture { markers, .. }) => markers,
            _ => 1,
        };
        let chosen = (0..n.min(255) as u8).find(|m| self.markers.get(&(r, *m)).is_none_or(|u| *u == me));
        if let Some(m) = chosen {
            self.markers.insert((r, m), me);
        }
        let fpos = self.region.objects[&r].pos;
        let marker = chosen.and_then(|m| self.region.markers.get(&r)?.get(m as usize)).map_or(fpos, |&(p, _)| p);
        let pos = Vec3::new(marker.x, marker.y, fpos.z);
        let loc = Location { reference: 0, centre: pos, space: self.region.space, radius: ENGINE.ai_marker_destination_radius, is_point: true };
        let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
        let run = crate::ai::travel::start(None);
        (chosen, Box::new(TravelNpc { package: self.run.spec.package, loc, tloc, run, mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req: self.run.spec.req, furniture: Some(marker) }))
    }

    /// (mq-run round 369) One update of a Patrol (AI.md 17.4). Decompiled: the route and its order (`ai::patrol` `build`, `advance`),
    /// the arrival radius at a node (`node_radius`), passing a marker node within radius + fAIPatrolHysteresisWidth (`passes_through`,
    /// `at_node`), a furniture node used as Sit / Sleep uses furniture, the leaf succeeding when a route that does not repeat ends.
    /// (r927) and the stay at a node it stops at: its patrol idle time (XPRD; 0x140428730, `ai::patrol::at_stop`), then on to the next
    /// node no other actor's seat fills; none in the export: no wait. Not modelled: the idle played at a node, the package
    /// holding the actor (+0x48 data +9: read as not held), the gait (the walk is Travel's), mounted and flying patrols.
    fn patrol_step(&mut self, pr: &mut PatrolRun, ps: &PatrolSpec) -> Report {
        use crate::ai::patrol::{self, NodeKind, NodeStep, StopStep};
        let (tick, pkg, me) = (self.state.tick, self.run.spec.package, self.run.spec.form);
        let e = self.me().clone();
        let Some(n) = ps.nodes.get(pr.route.at) else { return Report::Failed };
        if let Some(since) = pr.stopped {
            let waited = tick.saturating_sub(since) as f32 / crate::sim::TICK_HZ as f32;
            // the next node's seats all another actor's (SE 11769: here a furniture node with no free marker)
            let (region, markers) = (self.region, &*self.markers);
            let full = |i: usize| {
                let next = &ps.nodes[i];
                match region.objects.get(&next.id).map(|o| o.kind) {
                    // (r854) a furniture with no markers known is no one's to hold: never full (Dragonsreach's patrol furniture 000BFB04 made
                    // every next node full, and the guard went round to his first node for good)
                    Some(ObjKind::Furniture { markers: k, .. }) if next.kind == NodeKind::Furniture => k > 0 && !(0..k.min(255) as u8).any(|m| markers.get(&(next.id, m)).is_none_or(|u| *u == me)),
                    _ => false,
                }
            };
            let here = pr.route.at;
            let step = patrol::at_stop(&mut pr.route, ps.repeatable, n.idle, waited, &full);
            if step == StopStep::Next && pr.route.at == here && n.kind == NodeKind::Furniture && patrol::one_node_stays_on() {
                pr.stopped = Some(tick); // (r963) its next node is the seat it is in: it stays seated, its time there starts again
                return Report::Running;
            }
            if step == StopStep::Stay {
                return Report::Running;
            }
            if let Some((r, m)) = pr.seat.take() {
                self.inputs.push(InputKind::Activity { entity: self.id, kind: 255, target: 0, pos: e.pos, furniture: false });
                if self.markers.get(&(r, m)) == Some(&me) {
                    self.markers.remove(&(r, m));
                }
            }
            pr.stopped = None;
            pr.walk = None;
            if step == StopStep::Done {
                self.note(format!("package {pkg:08X}: Patrol's route ended at {:08X}", n.id));
                return Report::Succeeded;
            }
            return Report::Running;
        }
        if n.kind == NodeKind::Furniture && self.region.objects.contains_key(&n.id) {
            if pr.walk.is_none() {
                let (m, w) = self.furniture_walk(n.id);
                pr.seat = m.map(|m| (n.id, m));
                pr.walk = Some(w);
            }
            let w = pr.walk.as_mut().unwrap();
            if travel_step(w, self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs) == Some(Report::Succeeded) {
                let pos = w.loc.centre;
                pr.walk = None;
                pr.stopped = Some(tick);
                self.inputs.push(InputKind::Activity { entity: self.id, kind: crate::sim::ENTER_FURNITURE, target: n.id, pos, furniture: true });
            }
            return Report::Running;
        }
        let radius = patrol::node_radius(ps.radius, n.kind);
        let (dx, dy) = (e.pos.x - n.pos.x, e.pos.y - n.pos.y);
        // (r854) a node placed in another space (a wall guard's post outside the gate): reached through the load doors, never near here
        let space = self.region.placed.get(&n.id).map_or(self.region.space, |x| x.0);
        let d = if space == self.region.space { (dx * dx + dy * dy).sqrt() } else { f32::INFINITY };
        // (a node with no idle time in the export is one with none: `at_stop`'s rule)
        let passing = patrol::passes_through(n.kind, n.idle.unwrap_or(0.0), false, ps.nodes.len(), d <= 2.0 * (radius + patrol::PATROL_HYSTERESIS));
        if pr.walk.is_none() {
            let loc = Location { reference: 0, centre: n.pos, space, radius, is_point: true };
            let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
            let tloc = crate::ai::travel::TravelLocation { radius, ..tloc };
            let run = crate::ai::travel::start(None);
            pr.walk = Some(Box::new(TravelNpc { package: pkg, loc, tloc, run, mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req: self.run.spec.req, furniture: None }));
        }
        let within = d.is_finite() && patrol::within_node((dx, dy, e.pos.z - n.pos.z), radius, patrol::pass_height_on());
        let arrived = (!passing || !within) && travel_step(pr.walk.as_mut().unwrap(), self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs) == Some(Report::Succeeded);
        match patrol::at_node(&mut pr.route, ps.repeatable, passing, arrived, within) {
            NodeStep::Walk => Report::Running,
            NodeStep::Arrive => {
                pr.walk = None;
                pr.stopped = Some(tick);
                Report::Running
            }
            NodeStep::Next => {
                pr.walk = None;
                Report::Running
            }
            NodeStep::Done => Report::Succeeded,
        }
    }

    /// (r716) One update of a Flee leaf (AI.md 25.3, `ai/flee.rs`) whose procedure inputs are `params` (its `p=` list): input 0 the threats
    /// (a SingleRef's reference, or an ObjectList Find filled), 2 flee from, 3 the avoid radius, 4 each threat's avoid sphere, 5 the
    /// distance, 7 forget dead threats. Flee-from only: a flee to a Location (input 2 false) is noted and stands (no main-quest package
    /// flees to a place). The path is the flee search's (`Mover::request_flee`), walked by the sim's travel activity (its one gait: the
    /// engine's flee always runs, 0x140659580 with 0x80, which the sim's walk does not model).
    #[allow(clippy::too_many_arguments)]
    fn flee_step(&mut self, params: &[u8], st: &mut crate::ai::flee::State, last: &mut crate::state::Tick, mover: &mut crate::nav::mover::Mover, asked: &mut bool, sent: &mut Option<[f32; 3]>) -> Report {
        use crate::ai::flee::{self, PathNow, Step, Threat};
        use crate::ai::travel::PathState;
        let p = |i: usize| params.get(i).copied().unwrap_or(0xFF);
        let tick = self.state.tick;
        let dt = tick.saturating_sub(*last) as f32 / crate::sim::TICK_HZ as f32;
        *last = tick;
        let spec = self.run.spec.clone();
        let pkg = spec.package;
        let inputs = flee::Inputs::new(spec.bools.get(&p(2)).copied(), spec.floats.get(&p(3)).copied(), spec.floats.get(&p(4)).copied(), spec.floats.get(&p(5)).copied(), spec.bools.get(&p(7)).copied());
        if !inputs.flee_from {
            self.note(format!("package {pkg:08X}: Flee to a Location (input 2 false) isn't run by the server yet: the NPC stands"));
            return Report::Running;
        }
        let ids: Vec<RefId> = self.run.lists.get(&p(0)).cloned().or_else(|| spec.refs.get(&p(0)).map(|&r| vec![r])).unwrap_or_default();
        let threats: Vec<Threat> = ids.iter().filter_map(|&r| self.ref_pos(r).map(|(pos, dead)| Threat { pos, dead, disabled: false })).collect();
        let me = self.me().pos;
        let d = flee::flee_distance(inputs.distance, spec.interior);
        let d2 = flee::choose(&threats, me, inputs.forget_dead).map(|i| {
            let v = threats[i].pos.sub(me);
            v.dot(v)
        });
        let path = match (*asked, mover.state(tick)) {
            (false, _) | (true, None) => PathNow::None,
            (true, Some(PathState::Failed)) => PathNow::Failed,
            (true, Some(PathState::Arrived)) => PathNow::Finished,
            (true, Some(_)) => PathNow::Following,
        };
        match flee::update(st, d2, d, path, dt) {
            Step::Done => Report::Succeeded,
            Step::Cower => {
                if sent.take().is_some() {
                    // off the flee path: it stands (the cower idle is each game's to play)
                    self.inputs.push(InputKind::Activity { entity: self.id, kind: 255, target: 0, pos: me, furniture: false });
                }
                Report::Running
            }
            Step::Path => {
                let Some(nav) = self.nav else {
                    self.note(format!("package {pkg:08X}: Flee can't ask for a flee path: no navmesh loaded"));
                    return Report::Running;
                };
                // the request (0x14041A510): the done distance, the avoid list, +0x8C = input 3, the best node when none qualifies, no point
                // to flee toward, door triangles by +0xD0 bits 0xC (0xC: the actor's +0x1F0 object's flag, not read, taken clear)
                let fr = crate::nav::flee::FleeReq {
                    start: [me.x, me.y, me.z],
                    distance: flee::done_distance(inputs.distance, spec.interior),
                    avoid: Some(flee::avoid_list(&threats, inputs.threat_radius, inputs.forget_dead)),
                    toward: None,
                    allow_best: true,
                };
                let mut req = spec.req;
                req.arrive = inputs.avoid_radius;
                req.flags = (req.flags & !0xC) | 0xC;
                mover.set_space(self.region.space);
                mover.request_flee(nav, &req, tick, &fr);
                *asked = true;
                *sent = None;
                if mover.state(tick) == Some(PathState::Failed) {
                    self.note(format!("package {pkg:08X}: Flee: the flee search found no path from ({:.0}, {:.0}, {:.0})", me.x, me.y, me.z));
                }
                Report::Running
            }
            Step::Walk => {
                mover.update(tick, me, NODE_REACH);
                if let Some(w) = mover.aim(me, spec.req.radius, NODE_REACH) {
                    if *sent != Some(w) {
                        *sent = Some(w);
                        self.inputs.push(InputKind::Activity { entity: self.id, kind: KIND_TRAVEL, target: 0, pos: Vec3::new(w[0], w[1], w[2]), furniture: false });
                    }
                }
                Report::Running
            }
        }
    }

    /// (r757) One update of an Escort leaf (AI.md 17.7 / 25.1, `ai/escort.rs`) whose procedure inputs are `params` (its `p=` list): input
    /// 0 the escortee (the player: every party member, the co-op rule; another reference: that one, measured only), 2 the Destination
    /// (a resolved Location), 3 the wait distance, 8 Run If Behind Distance. The decision is `escort::update`'s, at most once a second;
    /// between decisions the escorter goes on as it is (its path followed, or standing). Walking is Travel's walk to the Destination's
    /// centre within its radius (`travel_step`: the Mover, the door probe); waiting drops that walk and stands (the turn to face the first
    /// follower is not modelled); done when the escorter is inside the Destination and no follower holds it. Path lengths: the straight
    /// lines to the Destination's centre (escort.rs says why).
    fn escort_step(&mut self, params: &[u8], er: &mut EscortRun) -> Report {
        use crate::ai::escort::{self, Follower, Step};
        let p = |i: usize| params.get(i).copied().unwrap_or(0xFF);
        let tick = self.state.tick;
        let dt = tick.saturating_sub(er.last) as f32 / crate::sim::TICK_HZ as f32;
        er.last = tick;
        let spec = self.run.spec.clone();
        let pkg = spec.package;
        let me = self.me().pos;
        let dest = spec.locations.get(&p(2)).copied();
        let escortee = spec.refs.get(&p(0)).copied();
        let player = escortee == Some(0x14);
        let goal = dest.map_or(me, |(_, t)| t.centre);
        let line = |a: Vec3| a.sub(goal).len();
        let mut followers: Vec<Follower> = Vec::new();
        match escortee {
            Some(0x14) => {
                let here = self.players_here();
                followers.extend(here.iter().map(|&q| Follower { dist: q.sub(me).len(), len: line(q) }));
                // (a member in another space: behind its door, out of reach)
                let away = self.party_count().saturating_sub(here.len());
                followers.extend((0..away).map(|_| Follower { dist: f32::INFINITY, len: f32::INFINITY }));
            }
            Some(r) => {
                if let Some((q, false)) = self.ref_pos(r) {
                    followers.push(Follower { dist: q.sub(me).len(), len: line(q) });
                }
            }
            None => {}
        }
        let inside = dest.is_some_and(|(_, t)| crate::ai::travel::inside(&t, me, self.region.space));
        // `Actor::IsPathing`: its own walk, or a walk the actor is still on (a sibling leaf's, a Travel the Stacked node switched from)
        let moving = {
            let e = self.me();
            e.ai.mode == mode::ACTIVITY && !e.has(flag::SEATED) && e.ai.goal.sub(e.pos).len_xy() > ARRIVE
        };
        let pathing = er.walk.is_some() || moving;
        let w = escort::wait_distance(spec.floats.get(&p(3)).copied().unwrap_or(0.0), player, spec.interior);
        let run_if = spec.floats.get(&p(8)).copied().unwrap_or(escort::RUN_IF_BEHIND_DEFAULT);
        let step = escort::update(&mut er.st, dt, dest.is_some(), &followers, line(me), inside, pathing, w, run_if, player);
        let say = |c: &mut Ctx, er: &mut EscortRun, s: String| {
            if er.said != s {
                er.said = s.clone();
                c.note(format!("package {pkg:08X}: Escort {s}"));
            }
        };
        // (StopMoving(1.0): the walk dropped and the actor held where it is)
        let stand = |c: &mut Ctx, er: &mut EscortRun| {
            if er.walk.take().is_some() || moving {
                c.inputs.push(InputKind::Activity { entity: c.id, kind: 255, target: 0, pos: me, furniture: false });
            }
        };
        match step {
            Step::Fail => {
                stand(self, er);
                let why = if dest.is_none() { "its Destination isn't resolved by the server" } else { "no follower (the escortee isn't here)" };
                say(self, er, format!("is done without success: {why}"));
                return Report::Failed;
            }
            Step::Done => {
                stand(self, er);
                say(self, er, "arrived inside its Destination, no follower holding it: done".into());
                return Report::Succeeded;
            }
            Step::Wait => {
                stand(self, er);
                let near = followers.iter().map(|f| f.dist).fold(f32::INFINITY, f32::min);
                say(self, er, format!("waits for the party (the nearest {near:.0} off, behind it; the wait distance {w:.0})"));
                return Report::Running;
            }
            Step::Hold => {
                say(self, er, "is inside its Destination and waits there for the party".into());
            }
            Step::Walk(speed) => {
                if er.walk.is_none() {
                    let (loc, tloc) = dest.expect("a walk has a Destination");
                    let run = crate::ai::travel::start(None);
                    er.walk = Some(Box::new(TravelNpc { package: pkg, loc, tloc, run, mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req: spec.req, furniture: None }));
                }
                // (the speed is decided; the sim's travel activity walks at its one gait: not modelled)
                say(self, er, format!("walks to {:08X} ({speed:?})", dest.map_or(0, |d| d.0.reference)));
            }
            Step::Keep => {}
        }
        // between decisions (and while walking) the path is followed; at the Destination the walk ends there (the escort's own arrival is
        // its next decision's)
        // (a load door on the way: Travel's step hands the door to the host and fails; the walk is asked again at the next decision)
        if let Some(wk) = er.walk.as_mut() {
            if matches!(travel_step(wk, self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs), Some(Report::Succeeded | Report::Failed)) {
                er.walk = None;
            }
        }
        Report::Running
    }

    /// Find (AI.md 2.2, Find(Location, criteria, output)): the references within the Location's radius of its centre that the selector matches, owned
    /// by the actor or nobody (a furniture someone else owns isn't added), with a marker; sorted by (class, distance).
    fn find(&mut self, loc_id: u8, sel_id: u8) -> Result<Vec<RefId>, String> {
        let (loc, _) = *self.run.spec.locations.get(&loc_id).ok_or("Find's Location isn't resolved")?;
        let (kind, value) = *self.run.spec.selectors.get(&sel_id).ok_or("Find's criteria isn't in the export")?;
        if kind == 1 {
            // (r851) an object id: the actors in it, when it is a faction, else the references whose base it is (0x140416A20)
            let Some(ids) = self.region.of_id.get(&value) else { return Err(format!("Find's object {value:08X}: the server cannot tell what it is here")) };
            let me = self.me().pos;
            let near = |p: Vec3| p.sub(loc.centre).dot(p.sub(loc.centre)) <= loc.radius * loc.radius;
            let owners = |o: u32| o == 0 || self.run.spec.owners.contains(&o) || o == self.run.spec.form;
            let refs: Vec<FindRef> = ids
                .iter()
                .filter(|&&id| id != self.run.spec.form)
                .filter_map(|&id| match (self.ref_pos(id), self.region.objects.get(&id)) {
                    (Some((pos, _)), o) if near(pos) => {
                        let seat = o.and_then(|o| if let ObjKind::Furniture { markers, .. } = o.kind { Some(markers > 0 && self.region.may_use(self.run.spec.form, o)) } else { None });
                        Some(FindRef { id, usable: true, matches: true, is_furniture: seat.is_some(), furniture_ok: seat.unwrap_or(false), owner_ok: owners(o.map_or(0, |o| o.owner)), distance: pos.sub(me).len() })
                    }
                    _ => None,
                })
                .collect();
            return Ok(find(&refs).into_iter().map(|f| f.id).collect());
        }
        if kind != 2 {
            return Err(format!("Find by target kind {kind} isn't wired (only object ids and types)"));
        }
        // TESBoundObject::sub_14043B280: 0x0A any furniture, 0x1A can sleep (MNAM 0x80000000), 0x1B can sit (0x40000000)
        let want = match value {
            0x0A => 0,
            0x1A => 0x8000_0000,
            0x1B => 0x4000_0000,
            v => return Err(format!("Find's object type {v:#X} isn't wired")),
        };
        let me = self.me().pos;
        let mut refs = Vec::new();
        for (&id, o) in &self.region.objects {
            let d = o.pos.sub(loc.centre);
            // (r852) a cell (PLDT 1, InteriorCell's "is inside"): everything in it, and nothing while the actor is still elsewhere
            if if loc.is_point { d.dot(d) > loc.radius * loc.radius } else { loc.space != self.region.space } {
                continue;
            }
            let ObjKind::Furniture { mnam, markers } = o.kind else { continue };
            refs.push(FindRef {
                id,
                usable: true,
                matches: want == 0 || mnam & want != 0,
                is_furniture: true,
                furniture_ok: markers > 0 && self.region.may_use(self.run.spec.form, o),
                owner_ok: o.owner == 0 || self.run.spec.owners.contains(&o.owner) || o.owner == self.run.spec.form,
                distance: o.pos.sub(me).len(),
            });
        }
        Ok(find(&refs).into_iter().map(|f| f.id).collect())
    }
}

struct Sit<'a, 'b> {
    c: &'a Ctx<'b>,
    list: &'a [RefId],
}

impl SitEnv for Sit<'_, '_> {
    fn sit_state(&self) -> u8 {
        // the sim's SEATED is in the furniture (the engine in each game plays sitting or lying by the furniture)
        if self.c.me().has(flag::SEATED) {
            sitsleep::SITTING
        } else {
            0
        }
    }
    fn occupied(&self) -> Option<RefId> {
        let e = self.c.me();
        (e.has(flag::FURN_TARGET) && e.ai.target != 0).then_some(e.ai.target)
    }
    fn candidates(&self) -> Vec<RefId> {
        self.list.to_vec()
    }
    fn matches(&self, r: RefId) -> bool {
        self.list.contains(&r)
    }
    fn is_furniture(&self, r: RefId) -> bool {
        matches!(self.c.region.objects.get(&r).map(|o| o.kind), Some(ObjKind::Furniture { .. }))
    }
    fn free_marker(&self, r: RefId) -> Option<u8> {
        let n = match self.c.region.objects.get(&r)?.kind {
            ObjKind::Furniture { markers, .. } => markers,
            _ => return None,
        };
        let me = self.c.run.spec.form;
        (0..n.min(255) as u8).find(|m| self.c.markers.get(&(r, *m)).is_none_or(|u| *u == me))
    }
}

impl Leaves for Ctx<'_> {
    fn mt_below(&mut self, n: u32) -> u32 {
        crate::ai::engine_rng::mt_below(&mut self.rolls, n)
    }

    fn applies(&mut self, node: usize) -> bool {
        if let Some(items) = self.run.spec.live.get(&node).cloned() {
            return self.live_true(node, &items);
        }
        match self.run.spec.node_conditions.get(&node) {
            None => true,
            Some(Ok(b)) => *b,
            Some(Err(why)) => {
                let name = match self.proc(node).0 {
                    "" => format!("branch {node}"), // (r852)
                    n => n.to_string(),
                };
                let s = format!("package {:08X}: {name}'s conditions read what the server doesn't know ({why}): it doesn't run", self.run.spec.package);
                self.note(s);
                false
            }
        }
    }

    fn run(&mut self, node: usize, fresh: bool) -> Report {
        let (name, params) = self.proc(node);
        let (name, params) = (name.to_string(), params.to_vec());
        let p = |i: usize| params.get(i).copied().unwrap_or(0xFF);
        let pkg = self.run.spec.package;
        if fresh || !self.run.leaves.contains_key(&node) {
            let leaf = match name.as_str() {
                "Travel" => match self.run.spec.locations.get(&p(0)).copied().or_else(|| {
                    // (r855) the Location is a Find's list: the predator's way to its prey
                    self.listed_location(p(0)).map(|(_, l)| (l, crate::ai::travel::travel_location(&l, crate::ai::travel::RefBase::Other, 0.0, &ENGINE)))
                }) {
                    Some((loc, tloc)) => {
                        let run = crate::ai::travel::start(None);
                        Leaf::Travel(Box::new(TravelNpc { package: pkg, loc, tloc, run, mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req: self.run.spec.req, furniture: None }))
                    }
                    None => {
                        self.note(format!("package {pkg:08X}: Travel's Location isn't resolved by the server: it fails"));
                        return Report::Failed;
                    }
                },
                "Find" => Leaf::Find { next_scan: 0 },
                "Sit" | "Sleep" => Leaf::SitSleep { entering: None, walk: None },
                "Wait" if self.run.spec.wait => Leaf::Wait { st: Default::default(), last: self.state.tick },
                "Patrol" if self.run.spec.patrol.contains_key(&p(0)) => {
                    let ps = &self.run.spec.patrol[&p(0)];
                    let mut route = ps.route.clone();
                    if ps.nearest {
                        // "Start At Nearest?" (SE 41533): the nearest node
                        let at = self.me().pos;
                        let d2 = |n: &PatrolNode| {
                            let (x, y, z) = (n.pos.x - at.x, n.pos.y - at.y, n.pos.z - at.z);
                            x * x + y * y + z * z
                        };
                        route.at = (0..ps.nodes.len()).min_by(|a, b| d2(&ps.nodes[*a]).total_cmp(&d2(&ps.nodes[*b]))).unwrap_or(0);
                    }
                    Leaf::Patrol(Box::new(PatrolRun { route, walk: None, stopped: None, seat: None }))
                }
                "Guard" if self.run.spec.guard => Leaf::Guard { undecided: None },
                "Flee" => Leaf::Flee { st: Default::default(), last: self.state.tick, mover: Box::new(crate::nav::mover::Mover::new(self.region.space)), asked: false, sent: None },
                "Escort" if self.run.spec.escort => Leaf::Escort(Box::new(EscortRun { st: Default::default(), walk: None, last: self.state.tick, said: String::new() })),
                "Eat" if self.run.spec.eat => Leaf::Eat,
                "Sandbox" if self.run.spec.sandbox_ways.contains_key(&node) => {
                    let (loc, tloc) = self.run.spec.sandbox_ways[&node]; // (r983)
                    self.note(format!("package {pkg:08X}: its Sandbox is in {:08X}: he walks there (SK_SANDBOX_NODE_DOOR)", tloc.space));
                    Leaf::Travel(Box::new(TravelNpc { package: pkg, loc, tloc, run: crate::ai::travel::start(None), mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req: self.run.spec.req, furniture: None }))
                }
                "Sandbox" if self.run.spec.sandboxes.contains_key(&node) => Leaf::Sandbox,
                "Follow" | "FollowTo" if self.run.spec.story_leaves => Leaf::Follow(Box::new(follow_leaf::FollowRun::new(self.state.tick))),
                // (AI.md 17.6: an Activate on a furniture is getting into it, the SitSleep approach)
                "Activate" if self.run.spec.story_leaves && self.run.spec.refs.get(&p(0)).is_some_and(|r| matches!(self.region.objects.get(r).map(|o| o.kind), Some(ObjKind::Furniture { .. }))) => {
                    Leaf::SitSleep { entering: None, walk: None }
                }
                "Activate" if self.run.spec.story_leaves => Leaf::Activate { left: crate::ai::activate::count(self.run.spec.floats.get(&p(1)).map(|&n| n as i32)), walk: None },
                "UseIdleMarker" if self.run.spec.story_leaves => match self.marker_walk(p(0)) {
                    Some(w) => Leaf::IdleMarker { walk: Some(w), idles: Box::new(activate_leaf::MarkerIdles::new(self.run.spec.refs.get(&p(0)).copied().unwrap_or(0))) },
                    None => {
                        self.note(format!("package {pkg:08X}: UseIdleMarker's marker isn't placed by the server: it fails"));
                        return Report::Failed;
                    }
                },
                "LockDoors" if self.run.spec.lock => Leaf::Lock(lock::LockRun::start(true, self.run.spec.bools.get(&p(1)).copied())),
                "UnlockDoors" if self.run.spec.lock => Leaf::Lock(lock::LockRun::start(false, None)),
                "HoldPosition" if self.run.spec.hold => Leaf::Hold,
                "UseWeapon" if self.run.spec.use_weapon => Leaf::UseWeapon(Box::new(useweapon_leaf::UseWeaponRun::new(self.state.tick))),
                _ => Leaf::Unwired,
            };
            self.run.leaves.insert(node, leaf);
        }
        let tick = self.state.tick;
        let mut leaf = self.run.leaves.remove(&node).unwrap();
        let r = match &mut leaf {
            Leaf::Travel(t) => {
                // (r716) a Location near a reference that moves (an actor): the engine re-paths a Travel to an actor once the actor is
                // fAIMoveDistanceToRecalcTravelToActor (100) from where the path was aimed (AI.md 7; simhost `retravel` for scenes)
                if let Some(r) = self.run.spec.location_refs.get(&p(0)).map(|l| l.0).or_else(|| self.listed_location(p(0)).map(|l| l.0)) {
                    if let Some((now, _)) = self.ref_pos(r) {
                        if now.sub(t.loc.centre).len() > RECALC_TO_ACTOR {
                            t.loc.centre = now;
                            t.tloc.centre = now;
                            t.mover.cancel();
                        }
                    }
                }
                let r = travel_step(t, self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs).unwrap_or(Report::Running);
                // (r983) a Sandbox's way to its Location is no end of the Sandbox
                if name == "Sandbox" && r == Report::Succeeded { Report::Running } else { r }
            }
            Leaf::Find { next_scan } => {
                if tick < *next_scan {
                    Report::Running
                } else {
                    match self.find(p(0), p(1)) {
                        Ok(list) if !list.is_empty() => {
                            self.run.lists.insert(p(2), list);
                            Report::Succeeded
                        }
                        Ok(_) => {
                            // empty: a rescan in 3 to 5 real seconds (FUN_140196550(3.0, 5.0), one MT draw)
                            let u = crate::ai::engine_rng::mt_below(&mut self.rolls, 1 << 16) as f32 / 65536.0;
                            *next_scan = tick + ((3.0 + 2.0 * u) * crate::sim::TICK_HZ as f32) as crate::state::Tick;
                            Report::Running
                        }
                        Err(why) => {
                            self.run.unknown.insert(p(2));
                            self.note(format!("package {pkg:08X}: {why}"));
                            Report::Failed
                        }
                    }
                }
            }
            Leaf::SitSleep { entering, walk } => {
                let sleep = name == "Sleep";
                // (r716) the furniture list is Find's (an ObjectList input), else a SingleRef input's one reference (SitTarget's Target)
                let list = self.run.lists.get(&p(0)).cloned().or_else(|| self.run.spec.refs.get(&p(0)).map(|&r| vec![r])).unwrap_or_default();
                let step = sitsleep::update(sleep, &Sit { c: self, list: &list });
                let e = self.me().clone();
                let go = |c: &mut Ctx, r: RefId, entering: &mut Option<RefId>, walk: &mut Option<Box<TravelNpc>>| {
                    if *entering == Some(r) {
                        // walking there (a precise path to the furniture), then into it
                        if let Some(w) = walk.as_mut() {
                            if travel_step(w, c.id, c.state, c.region, c.nav, c.probe, c.notes, c.inputs) == Some(Report::Succeeded) {
                                let pos = w.loc.centre;
                                *walk = None;
                                // at the entry point: into the furniture (sim ENTER_FURNITURE: onto the marker, seated)
                                c.inputs.push(InputKind::Activity { entity: c.id, kind: crate::sim::ENTER_FURNITURE, target: r, pos, furniture: true });
                            }
                        }
                        return;
                    }
                    *entering = Some(r);
                    let (_, w) = c.furniture_walk(r);
                    // (r868, SK_SEAT_IN_PLACE) already at its marker (placed there: a ceiling spider in its ambush): into it at once, no walk
                    let me = c.me().pos;
                    if crate::nav::furniture::seat_in_place_on() && w.furniture.is_some_and(|m| crate::nav::furniture::in_place([me.x, me.y, me.z], [m.x, m.y, m.z], ENGINE.ai_marker_destination_radius)) {
                        let pos = w.loc.centre;
                        c.inputs.push(InputKind::Activity { entity: c.id, kind: crate::sim::ENTER_FURNITURE, target: r, pos, furniture: true });
                        return;
                    }
                    *walk = Some(w);
                };
                match step {
                    SitStep::Succeed { .. } => {
                        // (r850) into the furniture of an Activate is ActivateRef on it: its OnActivate is the story's (a pile's script)
                        if name == "Activate" && entering.take().is_some() {
                            if let Some(&f) = list.first() {
                                self.activated(f, 1);
                            }
                        }
                        Report::Succeeded
                    }
                    SitStep::Fail | SitStep::Clear { then: Enter::Nothing, .. } => {
                        self.note(format!("package {pkg:08X}: {name} has no usable furniture: it fails"));
                        Report::Failed
                    }
                    SitStep::GetUp => {
                        self.inputs.push(InputKind::Activity { entity: self.id, kind: 255, target: 0, pos: e.pos, furniture: false });
                        *entering = None;
                        Report::Running
                    }
                    SitStep::Clear { then: Enter::Furniture(r), .. } | SitStep::Enter(Enter::Furniture(r)) => {
                        go(self, r, entering, walk);
                        Report::Running
                    }
                    SitStep::Enter(Enter::Nothing) => Report::Failed,
                }
            }
            Leaf::Wait { st, last } => {
                // the engine's update: the time falls by the update's seconds, the leaf succeeds at 0 (a time of exactly 0 never
                // ends); the runner moves no one while it waits, so "Stop Movement" has nothing to stop
                let dt = tick.saturating_sub(*last) as f32 / crate::sim::TICK_HZ as f32;
                *last = tick;
                let stop = self.run.spec.bools.get(&p(1)).copied().unwrap_or(false);
                match crate::ai::wait::update(st, self.run.spec.floats.get(&p(0)).copied(), stop, false, dt) {
                    crate::ai::wait::WaitStep::Done => Report::Succeeded,
                    _ => Report::Running,
                }
            }
            Leaf::Patrol(pr) => {
                let spec = self.run.spec.clone();
                self.patrol_step(pr, &spec.patrol[&p(0)])
            }
            Leaf::Guard { undecided } => {
                // BGSProcedureGuard's update (AI.md 17.3, ai/guard.rs) moves no one and never ends: it holds, and confronts the first
                // intruder. The area: the Location's centre, radius max(parameter 2 or the Location's, the Location's, parameter 3).
                match self.run.spec.locations.get(&p(0)).map(|l| l.0) {
                    // (r852) a Location with no reference (CWPatrolAndGuard's six keyword links none of Act 1's guards has): the engine's
                    // update returns at once (the Location's vfunc +0x18, 0x140421220), no area and no intruder
                    None => *undecided = None,
                    Some(loc) => {
                        let f = |i: usize| self.run.spec.floats.get(&p(i)).copied();
                        let area = crate::ai::guard::Area { centre: loc.centre, radius: crate::ai::guard::area_radius(loc.radius, f(2), f(3)), marker: None, owned: false };
                        let me = self.id;
                        let others: Vec<(RefId, Vec3, bool)> = self.state.entities.values().filter(|e| e.id != me && matches!(e.kind, crate::state::Kind::Player | crate::state::Kind::Npc)).map(|e| (e.form, e.pos, e.has(crate::state::flag::DEAD))).collect();
                        // (r855) its selector names who it guards against: the others are no intruders; a match inside the area is confronted. Whether
                        // the guard would attack it (0x1405EFCD0) is the fight's to say, by the same on-sight rule (the host: `take_hunts`)
                        let others = match self.guard_targets(p(1)) {
                            Some(who) => {
                                let near = |p: Vec3| p.sub(self.me().pos).len();
                                let quarry = others.iter().filter(|o| who.contains(&o.0) && !o.2 && crate::ai::guard::inside(&area, o.1).is_some()).min_by(|a, b| near(a.1).total_cmp(&near(b.1)));
                                if let Some(q) = quarry {
                                    let pair = (self.run.spec.form, q.0);
                                    if !self.hunts.contains(&pair) {
                                        self.hunts.push(pair);
                                    }
                                }
                                Vec::new()
                            }
                            None => others,
                        };
                        match crate::ai::guard::server_update(&area, &others) {
                            crate::ai::guard::ServerGuard::Hold => *undecided = None,
                            crate::ai::guard::ServerGuard::Undecided { actor } => {
                                if *undecided != Some(actor) {
                                    *undecided = Some(actor);
                                    self.note(format!("package {pkg:08X}: Guard: {actor:08X} is inside the guarded area (radius {:.0}): whether it is an intruder needs the guard's detection of it and the protected target's match (AI.md 17.4a OPEN); the guard holds, no confront", area.radius));
                                }
                            }
                        }
                    }
                }
                Report::Running
            }
            Leaf::Flee { st, last, mover, asked, sent } => self.flee_step(&params, st, last, mover, asked, sent),
            Leaf::Escort(er) => self.escort_step(&params, er),
            Leaf::Eat => {
                // (AI.md 15.2) parameter 1 "fake food": the food is the engine's default list's, the inventory is not asked (every Eat package
                // of the export has it true). Real food would be found and acquired first: not run, said.
                if self.run.spec.bools.get(&p(1)) == Some(&false) {
                    self.note(format!("package {pkg:08X}: Eat with real food isn't run by the server: he sits without it"));
                }
                Report::Running
            }
            Leaf::Sandbox => Report::Running, // (it never ends by itself; `run_packages` gives it to the brain)
            Leaf::Follow(fr) => self.follow_step(&params, fr, name == "FollowTo"),
            Leaf::Activate { left, walk } => {
                let target = self.run.spec.refs.get(&p(0)).copied();
                self.activate_step(target, p(0), left, walk)
            }
            Leaf::IdleMarker { walk, idles } => self.idle_marker_step(walk, idles),
            Leaf::Lock(l) => self.lock_step(l),
            Leaf::Hold => Report::Running,
            Leaf::UseWeapon(u) => self.use_weapon_step(&params, u),
            Leaf::Unwired => {
                self.note(format!("package {pkg:08X}: its {name} procedure isn't run by the server yet: the NPC stands"));
                Report::Running
            }
        };
        self.run.leaves.insert(node, leaf);
        r
    }

    fn reset(&mut self, node: usize) {
        self.run.leaves.remove(&node);
    }
}

impl Leaf {
    /// (r871) The procedure this leaf runs, as present.rs' `LEAVES` names its row: an exhaustive match, so a new leaf does not compile
    /// until it says how it shows (docs/design/visible-effects.md; the guard `r871_every_leaf_has_a_presentation_row`).
    #[cfg_attr(not(test), allow(dead_code))]
    fn presentation_row(&self) -> &'static str {
        match self {
            Leaf::Travel(_) => "Travel",
            Leaf::Find { .. } => "Find",
            Leaf::SitSleep { .. } => "Sit",
            Leaf::Wait { .. } => "Wait",
            Leaf::Patrol(_) => "Patrol",
            Leaf::Guard { .. } => "Guard",
            Leaf::Flee { .. } => "Flee",
            Leaf::Escort(_) => "Escort",
            Leaf::Lock(_) => "LockDoors",
            Leaf::Hold => "HoldPosition",
            Leaf::UseWeapon(_) => "UseWeapon",
            Leaf::Eat => "Eat",
            Leaf::Follow(_) => "Follow",
            Leaf::Activate { .. } => "Activate",
            Leaf::IdleMarker { .. } => "UseIdleMarker",
            Leaf::Sandbox => "Sandbox",
            Leaf::Unwired => "",
        }
    }
}

impl Brain {
    /// Put the NPC on a package run as its template's procedure tree.
    pub fn add_package(&mut self, entity: EntityId, spec: PackageSpec) {
        let tree = spec.tree.new_state();
        let unlock_pending = spec.unlock_at_start;
        self.runs.insert(entity, Run { spec: Arc::new(spec), tree, leaves: BTreeMap::new(), lists: BTreeMap::new(), unknown: Default::default(), started: false, next_full: 0, complete: false, carrying: false, unlock_pending });
    }

    /// (r850) The activations the NPCs' Activate procedures made since the last call: (the actor, the target, how many).
    pub fn take_activations(&mut self) -> Vec<(RefId, RefId, i32)> {
        std::mem::take(&mut self.activations)
    }

    /// (mq-run round 369) The node a patrolling NPC is at or walking to, and whether it has stopped there.
    pub fn patrol_node(&self, entity: EntityId) -> Option<(RefId, bool)> {
        let run = self.runs.get(&entity)?;
        run.leaves.values().find_map(|l| match l {
            Leaf::Patrol(pr) => Some((*pr.route.nodes.get(pr.route.at)?, pr.stopped.is_some())),
            _ => None,
        })
    }

    /// (r945) The walk a patrolling NPC is on (`Mover::describe`), for a diagnosis.
    pub fn patrol_walk(&self, entity: EntityId, tick: u64) -> Option<String> {
        self.runs.get(&entity)?.leaves.values().find_map(|l| match l {
            Leaf::Patrol(pr) => Some(pr.walk.as_ref().map_or("no walk".into(), |w| w.mover.describe(tick))),
            _ => None,
        })
    }

    /// (r636) A guarding NPC's Guard leaves: Some(the actor inside its area it could not judge, if any) while one runs.
    pub fn guard_undecided(&self, entity: EntityId) -> Option<Option<RefId>> {
        let run = self.runs.get(&entity)?;
        let mut guards = run.leaves.values().filter_map(|l| match l {
            Leaf::Guard { undecided } => Some(*undecided),
            _ => None,
        });
        let first = guards.next()?;
        Some(guards.fold(first, |a, b| a.or(b)))
    }

    /// (r855) The actors the NPCs' Guards confront since the last call: (the guard, the actor). The host's fights decide (on sight).
    pub fn take_hunts(&mut self) -> Vec<(RefId, RefId)> {
        std::mem::take(&mut self.hunts)
    }

    /// (r852) The doors the NPCs' LockDoors / UnlockDoors locked (true) or unlocked since the last call, in order.
    pub fn take_locks(&mut self) -> Vec<(RefId, bool)> {
        std::mem::take(&mut self.locks)
    }

    /// (r871) What the NPCs' procedures showed since the last call, in order (present.rs: the server's one presentation channel).
    pub fn take_shows(&mut self) -> Vec<crate::present::Show> {
        std::mem::take(&mut self.shows)
    }

    pub fn has_package(&self, entity: EntityId) -> bool {
        self.runs.contains_key(&entity)
    }

    /// One update of every package tree (the brain's cadence). A full evaluation (branches re-check their children's
    /// conditions) every fEvaluateProcedureTimer.
    pub(super) fn run_packages(&mut self, state: &State, region: &Region, nav: Option<&crate::nav::sknav::NavData>, probe: Option<&dyn crate::nav::probe::Probe>) -> Vec<InputKind> {
        let mut inputs = Vec::new();
        let ids: Vec<EntityId> = self.runs.keys().copied().collect();
        for id in ids {
            if !state.entities.contains_key(&id) {
                continue;
            }
            let mut run = self.runs.remove(&id).unwrap();
            if !run.complete {
                let tick = state.tick;
                let full = tick >= run.next_full;
                if full {
                    run.next_full = tick + (ENGINE.evaluate_procedure_timer * crate::sim::TICK_HZ as f32) as crate::state::Tick;
                }
                let fresh = !run.started;
                run.started = true;
                let spec = run.spec.clone();
                let rolls = Rolls { seed: state.seed, entity: id, stream: BRAIN_STREAM, tick, n: 100 };
                let mut c = Ctx { run: &mut run, id, state, region, nav, probe, notes: &mut self.notes, inputs: &mut inputs, markers: &mut self.markers, activations: &mut self.activations, hunts: &mut self.hunts, rolls, locks: &mut self.locks, shows: &mut self.shows };
                if std::mem::take(&mut c.run.unlock_pending) {
                    c.unlock_at_start(); // (r898) 0x1405E38D0: once, when the package is set, before its tree runs
                }
                let mut tstate = std::mem::take(&mut c.run.tree);
                let r = spec.tree.run(&mut tstate, 0, full, fresh, &mut c);
                run.tree = tstate;
                if run.tree.package_complete {
                    run.complete = true;
                    self.notes.insert(id, format!("package {:08X} completed: the NPC stays as it is", spec.package));
                } else if r != Report::Running {
                    // the root ended without completing the package: the engine starts it again at the next evaluation
                    run.tree = spec.tree.new_state();
                    run.leaves.clear();
                    run.started = false;
                    if r == Report::Failed {
                        self.notes.insert(id, format!("package {:08X}: its tree failed; it starts again", spec.package));
                    }
                }
            }
            // (r849) the Sandbox leaf that runs now is the brain's Sandbox NPC; one that stopped is taken off
            let leaf = run.leaves.iter().find_map(|(n, l)| matches!(l, Leaf::Sandbox).then_some(*n)).filter(|_| !run.complete);
            if self.npcs.get(&id).and_then(|n| n.leaf) != leaf || (leaf.is_some() && !self.npcs.contains_key(&id)) {
                self.drop_leaf_sandbox(id, state, &mut inputs);
                if let Some((n, (p, loc))) = leaf.and_then(|n| Some((n, run.spec.sandboxes.get(&n)?))) {
                    let spec = run.spec.clone();
                    self.add_sandbox_at(id, spec.form, &spec.owners, spec.package, p, *loc, spec.req, Some(n));
                }
            }
            self.runs.insert(id, run);
        }
        inputs
    }
}

#[cfg(test)]
mod r851_tests {
    use super::*;
    use crate::ai::conditions::{Item, FIXED};
    use crate::state::{Entity, Kind, State};

    /// The wolves' own Find (00095F46 node 2: Location 10 round itself, criteria 15 = object id 0002E894, PreyFaction, list 12) through the
    /// runner, with the nodes beside it: nothing near, it seeks; a rabbit walks in, the rescan (3 to 5 s) finds it and it hunts; a wolf is
    /// not in the faction, and it never finds itself.
    #[test]
    fn r851_a_wolf_finds_the_prey_that_walks_in() {
        const PREY: u32 = 0x0002_E894;
        let item = |func: u16, value: f32, run_on: u32| Item { op_flags: 0, value_bits: value.to_bits(), func, p1: if func == 611 { 0x12 } else { 0 }, p2: 0, run_on, reference: 0, p3: 0x12, text: Default::default() };
        let node = |name: &str, params: Vec<u8>, c: bool| Node::Procedure { name: name.into(), completes_package: false, params, conditions: if c { vec!["x".into()] } else { vec![] } };
        let (wolf, rabbit, mate) = (0x100u32, 0x200u32, 0x300u32);
        let mut state = State::new(1);
        state.insert(Entity::new(1, Kind::Npc, wolf, Vec3::ZERO, 0.0));
        state.insert(Entity::new(2, Kind::Npc, rabbit, Vec3::new(9000.0, 0.0, 0.0), 0.0));
        state.insert(Entity::new(3, Kind::Npc, mate, Vec3::new(60.0, 0.0, 0.0), 0.0));
        let mut region = Region { of_id: [(PREY, [wolf, rabbit].into_iter().collect())].into_iter().collect(), ..Default::default() };
        let loc = Location { reference: 0, centre: Vec3::ZERO, space: region.space, radius: 3000.0, is_point: true };
        let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
        let spec = || PackageSpec {
            package: 0x6C989,
            tree: Tree { nodes: vec![Node::Simultaneous { wait_all: true, children: vec![1, 2, 3] }, node("Find", vec![0x10, 0x15, 0x12, 0x07], false), node("Seek", vec![], true), node("Hunt", vec![], true)], branch_conditions: Default::default() },
            locations: [(0x10, (loc, tloc))].into_iter().collect(),
            selectors: [(0x15, (1, PREY))].into_iter().collect(),
            floats: Default::default(),
            bools: Default::default(),
            wait: true,
            eat: false,
            patrol: Default::default(),
            guard: true,
            refs: Default::default(),
            location_refs: Default::default(),
            live: [(2, vec![item(611, 1.0, 0)]), (3, vec![item(611, 0.0, 0), item(46, 0.0, 6)])].into_iter().collect(),
            interior: false,
            escort: false,
            story_leaves: false,
            lock: false,
            hold: false,
            use_weapon: false,
            door_owners: vec![],
            unlock_at_start: false,
            node_conditions: Default::default(),
            form: wolf,
            owners: vec![],
            req: Default::default(),
            sandboxes: Default::default(), sandbox_ways: Default::default(),
        };
        let mut b = Brain::default();
        b.add_package(1, spec());
        let mut secs = |b: &mut Brain, state: &mut State, region: &Region, n: u64| {
            for _ in 0..n * crate::sim::TICK_HZ as u64 {
                state.tick += 1;
                b.run_packages(state, region, None, None);
            }
            (b.runs[&1].lists.get(&0x12).cloned().unwrap_or_default(), b.runs[&1].leaves.keys().copied().collect::<Vec<_>>())
        };
        let (list, leaves) = secs(&mut b, &mut state, &region, 8);
        assert!(list.is_empty() && leaves.contains(&2) && !leaves.contains(&3), "nothing near: {list:X?} {leaves:?}");
        state.entities.get_mut(&2).unwrap().pos = Vec3::new(500.0, 0.0, 0.0);
        let (list, leaves) = secs(&mut b, &mut state, &region, 9);
        assert!(list == [rabbit] && leaves.contains(&3), "the rabbit: {list:X?} {leaves:?}");
        // an object the server cannot tell: the Find fails and says so, it never reads as "nothing there"
        region.of_id.clear();
        let mut b = Brain::default();
        b.add_package(1, spec());
        let (list, leaves) = secs(&mut b, &mut state, &region, 8);
        assert!(b.runs[&1].unknown.contains(&0x12) && list.is_empty() && !leaves.contains(&2) && !leaves.contains(&3), "{leaves:?} {:?}", b.notes);
    }

    /// (r855) The predator's real parts (00095F46): the Find's list is the Travel's Location (input 12), and follows the prey as it moves; the
    /// Guard beside it (selector 0C) confronts the prey inside its area, not the packmate.
    #[test]
    fn r855_the_predator_travels_to_its_prey_and_confronts_it() {
        const PREY: u32 = 0x0002_E894;
        let node = |name: &str, params: Vec<u8>| Node::Procedure { name: name.into(), completes_package: false, params, conditions: vec![] };
        let (wolf, rabbit, mate) = (0x100u32, 0x200u32, 0x300u32);
        let mut state = State::new(1);
        state.insert(Entity::new(1, Kind::Npc, wolf, Vec3::ZERO, 0.0));
        state.insert(Entity::new(2, Kind::Npc, rabbit, Vec3::new(9000.0, 0.0, 0.0), 0.0));
        state.insert(Entity::new(3, Kind::Npc, mate, Vec3::new(60.0, 0.0, 0.0), 0.0));
        let region = Region { of_id: [(PREY, [rabbit].into_iter().collect())].into_iter().collect(), ..Default::default() };
        let loc = Location { reference: 0, centre: Vec3::ZERO, space: region.space, radius: 3000.0, is_point: true };
        let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
        let guard = || node("Guard", vec![0x10, 0x15, 0x40, 0x3E]);
        let spec = PackageSpec {
            package: 0x6C989,
            tree: Tree {
                nodes: vec![
                    Node::Sequence { repeat: false, children: vec![1, 4] },
                    Node::Simultaneous { wait_all: false, children: vec![2, 3] },
                    node("Find", vec![0x10, 0x15, 0x12, 0x07]),
                    guard(),
                    Node::Simultaneous { wait_all: false, children: vec![5, 6] },
                    node("Travel", vec![0x12, 0x07, 0x07]),
                    guard(),
                ],
                branch_conditions: Default::default(),
            },
            locations: [(0x10, (loc, tloc))].into_iter().collect(),
            selectors: [(0x15, (1, PREY))].into_iter().collect(),
            floats: [(0x40, 0.0), (0x3E, 3000.0)].into_iter().collect(),
            guard: true,
            form: wolf,
            ..Default::default()
        };
        let mut b = Brain::default();
        b.add_package(1, spec);
        let secs = |b: &mut Brain, state: &mut State, n: u64| {
            for _ in 0..n * crate::sim::TICK_HZ as u64 {
                state.tick += 1;
                b.run_packages(state, &region, None, None);
            }
        };
        secs(&mut b, &mut state, 8);
        assert!(b.take_hunts().is_empty(), "the packmate is no prey");
        state.entities.get_mut(&2).unwrap().pos = Vec3::new(1500.0, 0.0, 0.0);
        secs(&mut b, &mut state, 6);
        assert_eq!(b.take_hunts(), [(wolf, rabbit)], "its Guard confronts the prey");
        let aim = |b: &Brain| b.runs[&1].leaves.values().find_map(|l| if let Leaf::Travel(t) = l { Some(t.loc.centre.x) } else { None });
        assert_eq!(aim(&b), Some(1500.0), "it goes for the prey: {:?}", b.notes);
        state.entities.get_mut(&2).unwrap().pos = Vec3::new(2000.0, 0.0, 0.0);
        secs(&mut b, &mut state, 1);
        assert_eq!(aim(&b), Some(2000.0), "and after it as it runs");
    }

    /// (r1007) Find leaves out a furniture whose interaction keyword the actor lacks (0x140416A20 asks 0x140235830), by type and by object;
    /// barred from nothing (SK_FURN_KEYWORD=0) it takes the nearest, whoever may use it.
    #[test]
    fn r1007_a_find_leaves_out_furniture_that_asks_for_a_keyword_it_lacks() {
        let (wolf, miner, plain) = (0x100u32, 0x200u32, 0x300u32);
        let furn = |x: f32, keyword: u32| Object { pos: Vec3::new(x, 0.0, 0.0), owner: 0, kind: ObjKind::Furniture { mnam: 0x4000_0001, markers: 1 }, keyword, asks_item: 0 };
        let mut state = State::new(1);
        state.insert(Entity::new(1, Kind::Npc, wolf, Vec3::ZERO, 0.0));
        let mut region = Region { objects: [(miner, furn(50.0, 0x13794)), (plain, furn(90.0, 0))].into_iter().collect(), of_id: [(0xF0, [miner, plain].into_iter().collect())].into_iter().collect(), ..Default::default() };
        let loc = Location { reference: 0, centre: Vec3::ZERO, space: region.space, radius: 1000.0, is_point: true };
        let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
        let found = |region: &Region, selector: (i32, u32)| {
            let mut b = Brain::default();
            b.add_package(1, PackageSpec {
                package: 0x1,
                tree: Tree { nodes: vec![Node::Procedure { name: "Find".into(), completes_package: false, params: vec![0x10, 0x15, 0x12, 0x07], conditions: vec![] }], branch_conditions: Default::default() },
                locations: [(0x10, (loc, tloc))].into_iter().collect(),
                selectors: [(0x15, selector)].into_iter().collect(),
                floats: Default::default(), bools: Default::default(), wait: true, eat: false, patrol: Default::default(), guard: true,
                refs: Default::default(), location_refs: Default::default(), live: Default::default(), interior: false, escort: false,
                story_leaves: false, lock: false, hold: false, use_weapon: false, door_owners: vec![], unlock_at_start: false,
                node_conditions: Default::default(), form: wolf, owners: vec![], req: Default::default(),
                sandboxes: Default::default(), sandbox_ways: Default::default(),
            });
            b.run_packages(&state, region, None, None);
            b.runs[&1].lists.get(&0x12).cloned().unwrap_or_default()
        };
        assert_eq!(found(&region, (2, 0x1B)), [miner, plain], "off: the fault");
        assert_eq!(found(&region, (1, 0xF0)), [miner, plain], "off, by object");
        region.barred.insert(wolf, [0x13794].into_iter().collect());
        assert_eq!(found(&region, (2, 0x1B)), [plain], "on");
        assert_eq!(found(&region, (1, 0xF0)), [plain], "on, by object");
    }

    /// DefaultPredator 00095F46's shape: beside its Find, one node runs while the list is empty (611 == 1 and a condition fixed at the
    /// hand-over), another once it has something that is not dead (611 == 0, GetDead on the list == 0). What ran is read from the notes.
    #[test]
    fn r851_the_nodes_after_a_find_follow_its_list() {
        let item = |func: u16, value: f32, p1: u32, run_on: u32, p3: i32| Item { op_flags: 0, value_bits: value.to_bits(), func, p1, p2: 0, run_on, reference: 0, p3, text: Default::default() };
        let node = |name: &str| Node::Procedure { name: name.into(), completes_package: false, params: vec![], conditions: vec!["x".into()] };
        let run = |list: Option<RefId>, dead: bool, fixed: bool| {
            let mut state = State::new(1);
            state.insert(Entity::new(1, Kind::Npc, 0x100, Vec3::ZERO, 0.0));
            let mut prey = Entity::new(2, Kind::Npc, 0x200, Vec3::new(50.0, 0.0, 0.0), 0.0);
            prey.set(flag::DEAD, dead);
            state.insert(prey);
            let mut ran = Vec::new();
            for (name, items) in [("Seek", vec![item(611, 1.0, 0x12, 0, 0x12), item(FIXED, 1.0, fixed as u32, 0, 0)]), ("Hunt", vec![item(611, 0.0, 0x12, 0, 0x12), item(46, 0.0, 0, 6, 0x12)])] {
                let spec = PackageSpec {
                    package: 0x95F46,
                    tree: Tree { nodes: vec![Node::Simultaneous { wait_all: true, children: vec![1] }, node(name)], branch_conditions: Default::default() },
                    locations: Default::default(),
                    selectors: Default::default(),
                    floats: Default::default(),
                    bools: Default::default(),
                    wait: true,
                    eat: false,
                    patrol: Default::default(),
                    guard: true,
                    refs: Default::default(),
                    location_refs: Default::default(),
                    live: [(1, items)].into_iter().collect(),
                    interior: false,
                    escort: false,
                    story_leaves: false,
                    lock: false,
                    hold: false,
                    use_weapon: false,
                    door_owners: vec![],
                    unlock_at_start: false,
                    node_conditions: Default::default(),
                    form: 0x100,
                    owners: vec![],
                    req: Default::default(),
                    sandboxes: Default::default(), sandbox_ways: Default::default(),
                };
                let mut b = Brain::default();
                b.add_package(1, spec);
                if let Some(r) = list {
                    b.runs.get_mut(&1).unwrap().lists.insert(0x12, vec![r]); // what the Find leaf leaves there
                }
                b.run_packages(&state, &Region::default(), None, None);
                if b.notes.get(&1).is_some_and(|n| n.contains(&format!("its {name} procedure"))) {
                    ran.push(name);
                }
            }
            ran
        };
        assert_eq!(run(None, false, true), ["Seek"], "nothing found yet");
        assert!(run(None, false, false).is_empty(), "the other condition is false");
        assert_eq!(run(Some(0x200), false, true), ["Hunt"], "found, alive");
        assert!(run(Some(0x200), true, true).is_empty(), "found, dead");
        assert!(run(Some(0x300), false, true).is_empty(), "found, but the server does not know it: the node does not run");
    }
}

#[cfg(test)]
mod r871_present_tests {
    use super::*;

    /// (r871) The Helgen tower archer's UseWeapon (dunCGUseWeaponArcher: Never End, 1 attack a barrage) through the runner: each attack
    /// shows its draw, then at LOOSE_S its release and the arrow, from 100 up along the line to the target's point 100 up, once each.
    #[test]
    fn r871_use_weapon_shows_the_draw_the_release_and_the_arrow() {
        use crate::present::Show;
        use crate::state::{Entity, Kind};
        let (archer, target) = (0xD56D7u32, 0x500u32);
        let mut state = State::new(1);
        state.insert(Entity::new(1, Kind::Npc, archer, Vec3::ZERO, 0.0));
        state.insert(Entity::new(2, Kind::Npc, target, Vec3::new(0.0, 2000.0, 0.0), 0.0));
        let region = Region::default();
        let loc = Location { reference: 0, centre: Vec3::ZERO, space: region.space, radius: 500.0, is_point: true };
        let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
        let mut spec = PackageSpec {
            package: 0xE4918,
            tree: Tree { nodes: vec![Node::Procedure { name: "UseWeapon".into(), completes_package: false, params: (0..18).collect(), conditions: vec![] }], branch_conditions: Default::default() },
            locations: [(0, (loc, tloc))].into_iter().collect(),
            selectors: Default::default(),
            floats: Default::default(),
            bools: [(4u8, true)].into_iter().collect(),
            wait: false,
            eat: false,
            patrol: Default::default(),
            guard: false,
            refs: [(2u8, target)].into_iter().collect(),
            location_refs: Default::default(),
            live: Default::default(),
            interior: false,
            escort: false,
            story_leaves: false,
            lock: false,
            hold: false,
            use_weapon: true,
            door_owners: vec![],
            unlock_at_start: false,
            node_conditions: Default::default(),
            form: archer,
            owners: vec![],
            req: Default::default(),
            sandboxes: Default::default(), sandbox_ways: Default::default(),
        };
        spec.floats.insert(11, 0.0);
        let mut b = Brain::default();
        b.add_package(1, spec);
        let mut shows = Vec::new();
        for _ in 0..(5 * crate::sim::TICK_HZ as u64) {
            state.tick += 1;
            let _ = b.run_packages(&state, &region, None, None);
            shows.extend(b.take_shows());
        }
        let draws = shows.iter().filter(|s| matches!(s, Show::Attack { release: false, .. })).count();
        let looses = shows.iter().filter(|s| matches!(s, Show::Attack { release: true, .. })).count();
        let arrows: Vec<_> = shows.iter().filter_map(|s| if let Show::Launch { by, target: t, from, dir, .. } = s { Some((*by, *t, *from, *dir)) } else { None }).collect();
        assert!(draws >= 2, "an attack every ATTACK_S, each drawn: {shows:?} {:?}", b.notes);
        assert_eq!(looses, arrows.len(), "each loose has its arrow");
        assert!(arrows.len() >= draws - 1 && arrows.len() <= draws, "one arrow per attack: {draws} draws, {} arrows", arrows.len());
        let (by, t, from, dir) = arrows[0];
        assert_eq!((by, t), (archer, target));
        assert!((from.z - 100.0).abs() < 1e-3 && (dir.y - 1.0).abs() < 1e-4, "{from:?} {dir:?}");
        assert!(shows.iter().all(|s| s.actor() == archer), "every show is about the archer");
    }

    /// (r891) A UseIdleMarker at its marker plays the marker's idles (its IDLM's IDLA list, idles.txt) and shows each one's event: an idle
    /// whose conditions the server cannot judge is never played, the next comes after the clip (the stand-in without one), the
    /// sequence flag is kept; the same seed picks the same idles (the random marker).
    #[test]
    fn r891_use_idle_marker_picks_the_markers_idles() {
        let data = crate::idles::Idles::parse(
            "I 00000011 A parent=00000000 prev=00000000 flags=00 loop=0,0 group=0 delay=0 graph=g event=idle_A_leg_shift clip=2\n\
I 00000012 B parent=00000000 prev=00000011 flags=00 loop=0,0 group=0 delay=0 graph=g event=idle_A_sigh clip=-\n\
I 00000013 C parent=00000000 prev=00000012 flags=00 loop=0,0 group=0 delay=0 graph=g event=idle_child clip=1\n\
C 00000012 0 op=00 value=0 func=102 p1=00000000 p2=00000000 run=0 ref=00000000 p3=-1\n\
C 00000013 0 op=00 value=1 func=365 p1=00000000 p2=00000000 run=0 ref=00000000 p3=-1\n\
M 000140BD Seq flags=01 timer=0 idles=00000011,00000012,00000013\n\
M 000140BE Rand flags=00 timer=0 idles=00000011,00000012,00000013\n",
        );
        let run = |base: u32, seed: u64| {
            let mut rolls = Rolls { seed, entity: 1, stream: BRAIN_STREAM, tick: 0, n: 0 };
            let mut mi = activate_leaf::MarkerIdles::new(0x6410D);
            let mut out = Vec::new();
            for tick in 0..(30 * crate::sim::TICK_HZ as u64) {
                if let Some(ev) = mi.next(tick, base, &data, &mut rolls) {
                    out.push((tick, ev));
                }
            }
            out
        };
        let seq = run(0x140BD, 1);
        let names: Vec<&str> = seq.iter().map(|(_, e)| e.as_str()).collect();
        assert_eq!(&names[..4], &["idle_A_leg_shift", "idle_A_sigh", "idle_A_leg_shift", "idle_A_sigh"], "in sequence; IsChild's idle never");
        let hz = crate::sim::TICK_HZ as u64;
        assert_eq!((seq[1].0 - seq[0].0, seq[2].0 - seq[1].0), (2 * hz, (activate_leaf::IDLE_STAND_IN_S * hz as f32) as u64), "A's 2 s clip, then B's stand-in");
        let rand = run(0x140BE, 7);
        assert!(rand.len() >= 4 && rand.iter().all(|(_, e)| e != "idle_child"));
        assert_eq!(rand, run(0x140BE, 7), "the server's seeded rolls: the same on a replay");
        assert!(run(0x99999, 1).is_empty(), "an IDLM not in the data shows nothing");
    }

    #[test]
    fn r871_every_leaf_has_a_presentation_row() {
        let leaves = [Leaf::Find { next_scan: 0 }, Leaf::SitSleep { entering: None, walk: None }, Leaf::Guard { undecided: None }, Leaf::Hold, Leaf::Eat, Leaf::Sandbox, Leaf::Activate { left: 1, walk: None }, Leaf::IdleMarker { walk: None, idles: Box::new(activate_leaf::MarkerIdles::new(0)) }, Leaf::UseWeapon(Box::new(useweapon_leaf::UseWeaponRun::new(0)))];
        for l in &leaves {
            let row = l.presentation_row();
            assert!(crate::present::leaf_shown(row).is_some(), "leaf {row} has no row in present::LEAVES");
        }
        assert_eq!(Leaf::Unwired.presentation_row(), "", "an unwired leaf runs nothing");
    }
}
