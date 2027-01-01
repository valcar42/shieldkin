//! The server's region follows the players (docs/design/world-stream.md): the cells within interest range of any player are loaded from the
//! cell bank into one physics world per space; the others are unloaded, and the entities that live in them (doors, loose items, NPCs the
//! caller names) are parked with their state and put back, unchanged, when the cell loads again. The first time a cell loads, its doors become
//! Door entities.
//!
//! Everything here is a pure function of (bank, interests, parked store): the same players in the same places give the same cells, the same
//! world and the same entities on any machine, and the order interests are given in does not matter.
//!
//! Wiring (simhost): each tick, or when a player crosses a cell edge, call `update(space, &interests, &mut state, &parkable)`; run the sim step against
//! `world(space)`. `Change` says what to tell the games (cells that went away and came: their entities arrive in the ordinary spawn/despawn events
//! the host already makes by diffing state). Persist `encode_parked()` with the save and `Streamer::decode_parked` on start.
use crate::cellbank::{Bank, CellData, CellKey};
use crate::codec::{R, W};
use crate::phys::{CellWorld, WorldError, WorldIdentity};
use crate::state::{flag, Entity, EntityId, Kind, State};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// A physics space: a worldspace's exterior, or one interior cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Space {
    Exterior(u32),
    Interior(u32),
}

/// How far from a player cells are wanted, in grid cells (Chebyshev): `load` brings them in, `keep` (>= load) is how far a loaded cell stays.
/// The gap is the hysteresis that stops a player on a cell edge from loading and unloading the same cells every tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cfg {
    pub load: i32,
    pub keep: i32,
    /// the phase of the world the cells are built in (`cellbank::PHASE_*`): Helgen before or after the attack
    pub phase: u8,
}

impl Default for Cfg {
    fn default() -> Cfg {
        Cfg { load: 2, keep: 3, phase: crate::cellbank::PHASE_START }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub load: Vec<CellKey>,
    pub unload: Vec<CellKey>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub loaded: Vec<CellKey>,
    pub unloaded: Vec<CellKey>,
    /// wanted but not in the bank (an ocean cell, a place never exported)
    pub missing: Vec<CellKey>,
    /// entities removed from the state into the parked store / put back from it
    pub parked: usize,
    pub restored: usize,
    /// Door entities made for cells loading for the first time
    pub doors: Vec<EntityId>,
    /// the space's world was rebuilt (a different set of cells)
    pub rebuilt: bool,
    /// the loaded cells have no collision (the space then has no world: never an empty one)
    pub error: Option<WorldError>,
    /// cells loaded for the first time (their placed entities are new: the caller adds what it places there, e.g. the cell's actors)
    pub first: Vec<CellKey>,
    /// cells wanted and in the bank but not loaded by this call (`update_bounded`'s budget ran out): they load on the next calls, and the
    /// space's world is rebuilt once none is left
    pub pending: usize,
    /// (r763) with deferred worlds (`set_deferred_worlds`): the space's world is due (its cells are all in and changed since its world, or it
    /// has none) and was not built here: the caller builds it from `world_cells` off its thread and puts it in with `install_world`
    pub world_due: bool,
}

struct Loaded {
    cells: BTreeMap<CellKey, Arc<CellData>>,
    world: Option<CellWorld>,
    /// the cells changed since the world was built
    dirty: bool,
    /// (r763) how many times the cells changed: a deferred world is put in only for the cells it was built from
    gen: u64,
}

pub struct Streamer {
    bank: Arc<Bank>,
    cfg: Cfg,
    spaces: BTreeMap<Space, Loaded>,
    parked: BTreeMap<CellKey, Vec<Entity>>,
    /// cells that have been loaded once (their doors exist as entities, parked or live)
    seen: BTreeSet<CellKey>,
    /// (r763) worlds are built by the caller (`set_deferred_worlds`)
    defer: bool,
}

fn space_key(space: Space, k: &CellKey) -> bool {
    match space {
        Space::Exterior(w) => k.world == w,
        Space::Interior(c) => k.is_interior() && k.x as u32 == c,
    }
}

impl Streamer {
    pub fn new(bank: Arc<Bank>, cfg: Cfg) -> Streamer {
        Streamer { bank, cfg, spaces: BTreeMap::new(), parked: BTreeMap::new(), seen: BTreeSet::new(), defer: false }
    }

    /// (r763) Deferred worlds: `update_bounded` never builds a space's world (a 49-cell exterior is hundreds of ms); it says one is due
    /// (`Change::world_due`) and the caller builds it from `world_cells` (on a thread) and puts it in (`install_world`). The space keeps the
    /// world it had until then, as it does while its cells load. An empty space still has its world dropped at once.
    pub fn set_deferred_worlds(&mut self, on: bool) {
        self.defer = on;
    }

    /// (r763) The cells a space's due world is built from, with their generation and the world's phase: `CellWorld::from_cells_phase`
    /// over them is the world `update_bounded` would have built. None: no cells loaded.
    pub fn world_cells(&self, space: Space) -> Option<(u64, Vec<Arc<CellData>>, u8)> {
        let l = self.spaces.get(&space).filter(|l| !l.cells.is_empty())?;
        Some((l.gen, l.cells.values().cloned().collect(), self.cfg.phase))
    }

    /// (r763) Put in a space's world built from `world_cells` of generation `gen`: taken only while the space's cells are still those
    /// (Some: the result, a build error leaving the space with no world, as `update_bounded`'s own build does); None: the cells changed
    /// since (the build is thrown away; the next update says a world is due again).
    pub fn install_world(&mut self, space: Space, gen: u64, world: Result<CellWorld, WorldError>) -> Option<Result<(), WorldError>> {
        let l = self.spaces.get_mut(&space).filter(|l| l.gen == gen && !l.cells.is_empty())?;
        l.dirty = false;
        match world {
            Ok(w) => {
                l.world = Some(w);
                Some(Ok(()))
            }
            Err(e) => {
                l.world = None;
                Some(Err(e))
            }
        }
    }

    pub fn bank(&self) -> &Bank {
        &self.bank
    }

    /// (r763) The bank itself, shared (its cells' cache with it): the server's exterior alias regions read their collision from it.
    pub fn bank_arc(&self) -> Arc<Bank> {
        self.bank.clone()
    }

    /// The cells of a space that are loaded, ascending.
    pub fn loaded(&self, space: Space) -> Vec<CellKey> {
        self.spaces.get(&space).map(|l| l.cells.keys().copied().collect()).unwrap_or_default()
    }

    /// What `update` would do for these interests (positions in the space), without doing it.
    pub fn plan(&self, space: Space, interests: &[[f32; 3]]) -> Plan {
        let have: BTreeSet<CellKey> = self.spaces.get(&space).map(|l| l.cells.keys().copied().collect()).unwrap_or_default();
        let mut want: BTreeSet<CellKey> = BTreeSet::new();
        let mut keep: BTreeSet<CellKey> = BTreeSet::new();
        match space {
            Space::Interior(c) => {
                if !interests.is_empty() {
                    let k = CellKey::interior(c);
                    want.insert(k);
                    keep.insert(k);
                }
            }
            Space::Exterior(w) => {
                for p in interests {
                    let c = CellKey::at(w, *p);
                    for dx in -self.cfg.keep..=self.cfg.keep {
                        for dy in -self.cfg.keep..=self.cfg.keep {
                            let k = CellKey::exterior(w, c.x + dx, c.y + dy);
                            keep.insert(k);
                            if dx.abs() <= self.cfg.load && dy.abs() <= self.cfg.load {
                                want.insert(k);
                            }
                        }
                    }
                }
            }
        }
        Plan { load: want.iter().filter(|k| !have.contains(k)).copied().collect(), unload: have.iter().filter(|k| !keep.contains(k)).copied().collect() }
    }

    /// Bring the space's loaded cells in line with the interests. `parkable` says which entities leave the state with their cell (doors and loose
    /// items, usually; players never).
    pub fn update(&mut self, space: Space, interests: &[[f32; 3]], state: &mut State, parkable: &dyn Fn(&Entity) -> bool) -> Change {
        self.update_bounded(space, interests, state, parkable, usize::MAX)
    }

    /// `update` with at most `max_loads` cells read from the bank in this call (bounded work per tick: a cell is about 8 ms to decode). The
    /// cells nearest an interest load first (Chebyshev distance in cells, then the key), so the player's own cell and its neighbours come before
    /// the ring's corners; unloads are never deferred. The space's world is rebuilt only once every wanted cell is in (`Change::pending` is 0),
    /// so a space entered with 25 cells to load is built once, not once per call; until then the old world (if any) stays.
    pub fn update_bounded(&mut self, space: Space, interests: &[[f32; 3]], state: &mut State, parkable: &dyn Fn(&Entity) -> bool, max_loads: usize) -> Change {
        let mut plan = self.plan(space, interests);
        let mut ch = Change::default();
        // missing cells cost nothing (no file): reported, not counted against the budget
        let (mut have, missing): (Vec<CellKey>, Vec<CellKey>) = plan.load.iter().partition(|k| self.bank.has(k));
        ch.missing = missing;
        if have.len() > max_loads {
            let dist = |k: &CellKey| -> i32 {
                interests
                    .iter()
                    .map(|p| {
                        let c = match space {
                            Space::Exterior(w) => CellKey::at(w, *p),
                            Space::Interior(_) => *k,
                        };
                        (k.x - c.x).abs().max((k.y - c.y).abs())
                    })
                    .min()
                    .unwrap_or(0)
            };
            have.sort_by_key(|k| (dist(k), *k));
            ch.pending = have.len() - max_loads;
            have.truncate(max_loads);
            have.sort();
        }
        plan.load = have;
        let l = self.spaces.entry(space).or_insert_with(|| Loaded { cells: BTreeMap::new(), world: None, dirty: false, gen: 0 });
        // unload: park the cell's entities
        for k in &plan.unload {
            l.cells.remove(k);
            let ids: Vec<EntityId> = state
                .entities
                .values()
                .filter(|e| parkable(e) && match space {
                    Space::Exterior(w) => CellKey::at(w, [e.pos.x, e.pos.y, e.pos.z]) == *k,
                    Space::Interior(_) => true,
                })
                .map(|e| e.id)
                .collect();
            for id in ids {
                if let Some(e) = state.entities.remove(&id) {
                    self.parked.entry(*k).or_default().push(e);
                    ch.parked += 1;
                }
            }
            ch.unloaded.push(*k);
        }
        // load: restore what was parked; make the doors of a first load
        for k in &plan.load {
            let Some(cell) = self.bank.get(k) else {
                ch.missing.push(*k);
                continue;
            };
            if !self.seen.contains(k) {
                ch.first.push(*k);
            }
            if let Some(es) = self.parked.remove(k) {
                for e in es {
                    state.insert(e);
                    ch.restored += 1;
                }
            }
            if self.seen.insert(*k) {
                for d in &cell.doors {
                    if state.entities.contains_key(&d.form) {
                        continue;
                    }
                    let mut e = Entity::new(d.form, Kind::Door, d.form, crate::state::Vec3::new(d.pos[0], d.pos[1], d.pos[2]), 0.0);
                    e.set(flag::LOCKED, d.locked);
                    state.insert(e);
                    ch.doors.push(d.form);
                }
            }
            l.cells.insert(*k, cell);
            ch.loaded.push(*k);
        }
        l.dirty |= !ch.loaded.is_empty() || !ch.unloaded.is_empty();
        if !ch.loaded.is_empty() || !ch.unloaded.is_empty() {
            l.gen += 1;
        }
        if ch.pending == 0 && (l.dirty || l.world.is_none()) {
            // an empty space has no world; a space of cells gets one world over all of them
            if l.cells.is_empty() {
                l.dirty = false;
                l.world = None;
            } else if self.defer {
                // (r763) the caller builds it (`world_cells`, `install_world`)
                ch.world_due = true;
            } else {
                l.dirty = false;
                let cells: Vec<Arc<CellData>> = l.cells.values().cloned().collect();
                match CellWorld::from_cells_phase(&cells, self.cfg.phase) {
                    Ok(w) => {
                        l.world = Some(w);
                        ch.rebuilt = true;
                    }
                    Err(e) => {
                        l.world = None;
                        ch.error = Some(e);
                    }
                }
            }
        }
        ch
    }

    /// The physics world of a space (None until a cell of it has loaded).
    pub fn world(&mut self, space: Space) -> Option<&mut CellWorld> {
        self.spaces.get_mut(&space)?.world.as_mut()
    }

    /// The identity of a space's world, for logs and hash checks (what `World::identity` says of it): a function of the loaded cells and what else is installed.
    pub fn identity(&self, space: Space) -> Option<WorldIdentity> {
        self.spaces.get(&space)?.world.as_ref().map(|w| w.world_identity())
    }

    /// Cells holding parked entities, and how many.
    pub fn parked_count(&self) -> usize {
        self.parked.values().map(Vec::len).sum()
    }

    /// The parked entities and the set of cells already seen, for the save.
    pub fn encode_parked(&self) -> Vec<u8> {
        let mut w = W::default();
        w.u32(self.seen.len() as u32);
        for k in &self.seen {
            w.u32(k.world);
            w.u32(k.x as u32);
            w.u32(k.y as u32);
        }
        w.u32(self.parked.len() as u32);
        for (k, es) in &self.parked {
            w.u32(k.world);
            w.u32(k.x as u32);
            w.u32(k.y as u32);
            w.u32(es.len() as u32);
            for e in es {
                e.encode(&mut w);
            }
        }
        w.b
    }

    pub fn restore_parked(&mut self, b: &[u8]) -> Result<(), String> {
        let mut r = R::new(b);
        let e = |x: crate::codec::DecodeError| format!("{x:?}");
        let n = r.u32().map_err(e)?;
        let mut seen = BTreeSet::new();
        for _ in 0..n {
            seen.insert(CellKey { world: r.u32().map_err(e)?, x: r.u32().map_err(e)? as i32, y: r.u32().map_err(e)? as i32 });
        }
        let n = r.u32().map_err(e)?;
        let mut parked = BTreeMap::new();
        for _ in 0..n {
            let k = CellKey { world: r.u32().map_err(e)?, x: r.u32().map_err(e)? as i32, y: r.u32().map_err(e)? as i32 };
            let m = r.u32().map_err(e)?;
            let mut es = Vec::new();
            for _ in 0..m {
                es.push(Entity::decode(&mut r).map_err(e)?);
            }
            parked.insert(k, es);
        }
        self.seen = seen;
        self.parked = parked;
        let _ = space_key;
        Ok(())
    }
}

/// The world of the cells within `margin` grid cells of any of `points` in `space` (or the interior cell), for a run that does not stream (the model
/// gym's scenes: the start, the goal and the ground between). Cells missing from the bank are left out; none at all is `WorldError::Empty`.
pub fn cells_around(bank: &Bank, space: Space, points: &[[f32; 3]], margin: i32) -> Vec<Arc<CellData>> {
    let mut keys: BTreeSet<CellKey> = BTreeSet::new();
    match space {
        Space::Interior(c) => {
            keys.insert(CellKey::interior(c));
        }
        Space::Exterior(w) => {
            for p in points {
                let c = CellKey::at(w, *p);
                for dx in -margin..=margin {
                    for dy in -margin..=margin {
                        keys.insert(CellKey::exterior(w, c.x + dx, c.y + dy));
                    }
                }
            }
        }
    }
    keys.iter().filter_map(|k| bank.get(k)).collect()
}

pub fn world_around(bank: &Bank, space: Space, points: &[[f32; 3]], margin: i32) -> Result<CellWorld, WorldError> {
    world_around_phase(bank, space, points, margin, crate::cellbank::PHASE_START)
}

/// As `world_around` in a phase of the world.
pub fn world_around_phase(bank: &Bank, space: Space, points: &[[f32; 3]], margin: i32, phase: u8) -> Result<CellWorld, WorldError> {
    CellWorld::from_cells_phase(&cells_around(bank, space, points, margin), phase)
}
