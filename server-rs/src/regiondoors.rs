//! (r964, 12-22, `SK_SERVER_DOORS`) The doors of the server's own regions: the streamed exteriors' (streamnpcs.rs), the interiors' and the
//! exterior alias regions' (interiors.rs). Before, only the inn's sim had doors (simhost.rs `inn_doors`): anywhere else a server-run
//! character whose way crosses a shut gate stopped at its collision (guard 0001B5BE at gate 000A8987, docs/design/hardening-exit.md 2.D1).
//!
//! **Who opens it.** The region's state holds a Door entity for each swinging door (no teleport) of its cells. The walkers' own probe
//! (sk-sim nav::follow::NpcDoorProbe, docs/re/AI.md 7.3: the engine's MovementPathManagerAgentAvoidBox asks for a shut `PathingDoor` with no
//! teleport in a box ahead and sends MovementMessageActivateDoor, whose handler is `TESObjectREFR::Activate(door, actor)`) presses Activate
//! on it, sk-sim turns its panels, and what happened is the server's `door` fact (main.rs, `set_by_server_npc`), so every game shows it.
//! **Who shuts it.** nav::follow::DoorsBehind: the one who opened it, once clear of it. The engine's call is not decompiled: the rule is what
//! three games' engines were seen to do (mq-run round 341b).
//! **Standing open** its panel stops nobody (sk-sim `open_passes`; the conservative side, not decompiled); while it swings it is solid.
//! **A locked door** opens to who carries its lock's key and to nobody else (TESObjectDOOR::Activate, docs/re/INTERACTION.md 5: unlocked, then
//! activated again; it stays unlocked): the story's items of the actor, else its base record's own (inventories.rs; a key only a leveled list
//! could give is not counted). An owner's UnlockDoors leaf unlocks its own.
//! **A door nobody may press** (a script's BlockActivation, or one worked by a lever: it has an activate parent) stays shut too. The export has
//! no "Parent Activate Only" flag (INTERACTION.md 3.1), so every door with a parent counts: conservative.
use crate::simhost::{Out, Region};
use sk_sim::cellbank::DoorEntry;
use sk_sim::state::{flag, Entity, EntityId, Kind, State, Vec3};
use std::collections::{BTreeMap, BTreeSet};

static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// `SK_SERVER_DOORS` (default on; 0: no door in a region, as before).
pub fn server_doors_on() -> bool {
    match ON.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r964, 12-22) the server opens the doors its own characters walk through; 0: they stop at a shut one
        _ => std::env::var("SK_SERVER_DOORS").map_or(true, |v| v != "0"),
    }
}

/// (tests) force `server_doors_on` (None: the environment's).
pub fn set_server_doors(v: Option<bool>) {
    ON.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

/// What the server knows of a door now: the ledger's fact, else its placed state (`truth`). None: not known.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Truth {
    pub open: Option<bool>,
    pub locked: Option<bool>,
    /// no actor's Activate moves it (blocked by a script, or a lever's)
    pub blocked: bool,
    pub disabled: bool,
}

/// `Truth` of `door`: the ledger's `open` and `locked` (None: it has none), else what the story and the cell data say.
pub fn truth(st: &crate::story::Story, door: u32, open: Option<bool>, locked: Option<bool>) -> Truth {
    let m = st.model();
    Truth {
        open: open.or_else(|| st.placed_open(door).map(|o| o != 0)),
        locked: locked.or_else(|| m.refs.get(&door).filter(|r| r.locked).map(|_| true)).or_else(|| st.placed_locked(door)),
        blocked: m.activation_is_blocked(door) || m.world.activate_parents.get(&door).is_some_and(|p| !p.is_empty()),
        disabled: !st.ref_enabled(door),
    }
}

/// Whether `actor` carries `key` (`TESObjectREFR` +0x5EFA40's question): what scripts gave it, else its base record's inventory.
pub fn holds(st: &crate::story::Story, actor: u32, key: u32) -> bool {
    st.holds_item(actor, key) || crate::inventories::Inventories::global().of_base(st.base_of(actor)).iter().any(|i| i.0 == key && i.1 > 0)
}

/// A door a character opened while the server had it locked was unlocked with its key: the lock goes too, for every game.
pub fn unlocks(open: bool, t: Truth) -> bool {
    open && t.locked == Some(true) && !t.blocked
}

/// The region's own word on a door stands this long (ticks) while it goes through the ledger and comes back as the truth.
const OWN_WORD: u64 = 108;

/// A region's doors: what `Region::seat_doors` put in its state.
#[derive(Default)]
pub struct Doors {
    seated: BTreeSet<u32>,
    /// locked as the plugin has it (`DoorEntry::locked`)
    placed_lock: BTreeSet<u32>,
    /// the tick the region's own characters last moved each
    moved: BTreeMap<u32, u64>,
}

/// A door one of the region's characters moved: (form, open).
pub fn moved(o: &Out) -> Option<(u32, i32)> {
    let Out::Relay(n, p) = o else { return None };
    if n != "door" || !server_doors_on() {
        return None;
    }
    let mut it = p.split_whitespace();
    Some((u32::from_str_radix(it.next()?, 16).ok()?, it.next()?.parse().ok()?))
}

/// The swinging doors of an interior: its `i-<cell>-doors.json`, else (a catalogue with none: prepare_data.py's) its cell in the bank.
pub fn interior_doors(cell: u32) -> Vec<DoorEntry> {
    use sk_sim::colimport::{parse_json, Json};
    let hex = |j: Option<&Json>| j.and_then(Json::str).and_then(|k| u32::from_str_radix(k, 16).ok());
    let file = crate::simhost::find_catalog("world.txt").and_then(|p| p.parent().map(|d| crate::catalog_extra::file(d, &format!("i-{cell:08X}-doors.json"))));
    if let Some(j) = file.and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| parse_json(&t).ok()) {
        let mut out = Vec::new();
        if let Some(Json::Obj(m)) = j.get("doors") {
            for (form, d) in m {
                let Ok(form) = u32::from_str_radix(form, 16) else { continue };
                if matches!(d.get("load"), Some(Json::Bool(true))) || hex(d.get("teleport")).is_some() {
                    continue;
                }
                let at = |i: usize| d.get("pos").and_then(Json::arr).and_then(|a| a.get(i)).and_then(Json::num).unwrap_or(0.0) as f32;
                out.push(DoorEntry { placed: 0, form, pos: [at(0), at(1), at(2)], locked: matches!(d.get("locked"), Some(Json::Bool(true))), key: hex(d.get("lock").and_then(|l| l.get("key"))).unwrap_or(0), swing: None });
            }
        }
        return out;
    }
    let bank = sk_sim::cellbank::find_bank().and_then(|dir| std::fs::read(sk_sim::cellbank::Bank::path_of(&dir, &sk_sim::cellbank::CellKey::interior(cell))).ok());
    bank.and_then(|b| sk_sim::cellbank::CellData::decode(&b).ok()).map_or(Vec::new(), |c| c.doors)
}

impl Doors {
    /// `Region::seat_doors`, on any state (fightdoors.rs has the fights' arenas).
    pub fn seat<'a>(&mut self, state: &mut State, doors: impl IntoIterator<Item = &'a DoorEntry>, load: impl Fn(u32) -> bool) {
        let mut now = BTreeSet::new();
        for d in doors {
            if load(d.form) || !now.insert(d.form) || self.seated.contains(&d.form) || state.entities.contains_key(&(d.form as EntityId)) {
                continue;
            }
            let mut e = Entity::new(d.form as EntityId, Kind::Door, d.form, Vec3::new(d.pos[0], d.pos[1], d.pos[2]), 0.0);
            e.set(flag::LOCKED, d.locked);
            e.ai.mode = sk_sim::sim::DOOR_OPEN_PASSES;
            if d.locked {
                self.placed_lock.insert(d.form);
            }
            if d.key != 0 {
                state.ext.items.keys.insert(e.id, d.key);
            }
            state.insert(e);
            self.seated.insert(d.form);
        }
        let went: Vec<u32> = self.seated.iter().copied().filter(|f| !now.contains(f)).collect();
        for f in went {
            state.entities.remove(&(f as EntityId));
            state.ext.items.keys.remove(&(f as EntityId));
            self.seated.remove(&f);
            self.placed_lock.remove(&f);
            self.moved.remove(&f);
        }
    }

    /// `Region::hand_doors`, on any state (the keys its characters carry are the caller's).
    pub fn hand(&mut self, state: &mut State, truth: &dyn Fn(u32) -> Truth) {
        let tick = state.tick;
        for &f in &self.seated {
            let t = truth(f);
            let Some(e) = state.entities.get_mut(&(f as EntityId)) else { continue };
            let own = self.moved.get(&f).is_some_and(|&at| tick < at + OWN_WORD);
            let locked = t.blocked || t.locked.unwrap_or(self.placed_lock.contains(&f));
            if e.has(flag::LOCKED) != locked && !own {
                e.set(flag::LOCKED, locked);
            }
            if t.blocked {
                state.ext.items.keys.remove(&(f as EntityId)); // (nor to a key)
            }
            if e.has(flag::DISABLED) != t.disabled {
                e.set(flag::DISABLED, t.disabled);
            }
            if let Some(open) = t.open.filter(|&o| o != e.has(flag::OPEN) && !own) {
                e.set(flag::OPEN, open);
                e.ai.until = tick + sk_sim::sim::DOOR_BUSY_TICKS; // (its panels swing, as every game shows it)
            }
        }
    }

    /// One of the state's characters moved `door` at `tick`.
    pub(crate) fn note_moved(&mut self, door: u32, tick: u64) {
        if self.seated.contains(&door) {
            self.moved.insert(door, tick);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.seated.is_empty()
    }
}

impl Region {
    /// The region's swinging doors are these now (its cells came or went): the new ones shut and locked as placed until `hand_doors` says
    /// what the server knows; the ones whose cell went are gone from its state (their facts stay the ledger's). `load`: a load door's form.
    pub fn seat_doors<'a>(&mut self, doors: impl IntoIterator<Item = &'a DoorEntry>, load: impl Fn(u32) -> bool) {
        if !server_doors_on() {
            return;
        }
        self.doors.seat(&mut self.state, doors, load);
    }

    /// The doors as the server has them now: a player's, a script's or a lever's change reaches the region's characters. A door the region
    /// moved itself a moment ago is left (its word is on its way to the ledger). `holds(actor, key)`: who carries the locked ones' keys.
    pub fn hand_doors(&mut self, truth: &dyn Fn(u32) -> Truth, holds: &dyn Fn(u32, u32) -> bool) {
        if !self.state.ext.items.keys.is_empty() {
            for l in self.sync_keys(holds) {
                println!("{l}");
            }
        }
        self.doors.hand(&mut self.state, truth);
    }

    /// (r970) Which of the region's characters can open a door at all (the race's "Can't Open Doors": sk-papyrus `Model::opens_doors`).
    pub fn hand_who_opens(&mut self, opens: &dyn Fn(u32) -> bool) {
        self.region.no_doors = self.driven.iter().filter(|(&f, _)| !opens(f)).map(|(_, &id)| id).collect();
    }

    /// The region's characters moved `door` this tick (simhost.rs `tick`, beside the event it says).
    pub(crate) fn door_moved(&mut self, door: u32) {
        self.doors.note_moved(door, self.state.tick);
    }

    /// Whether `door` is one of the region's, and open.
    pub fn door_open(&self, door: u32) -> Option<bool> {
        self.doors.seated.contains(&door).then(|| self.state.entities.get(&(door as EntityId)).is_some_and(|e| e.has(flag::OPEN)))
    }

    /// The region's shut doors: (form, place, locked) (the census of who stops at one).
    pub fn shut_doors(&self) -> Vec<(u32, [f32; 3], bool)> {
        self.doors.seated.iter().filter_map(|&f| self.state.entities.get(&(f as EntityId))).filter(|e| !e.has(flag::OPEN)).map(|e| (e.form, [e.pos.x, e.pos.y, e.pos.z], e.has(flag::LOCKED))).collect()
    }
}
