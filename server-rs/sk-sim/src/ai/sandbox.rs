//! The Sandbox procedure (templates Sandbox 0x1C254, SandboxWorking 0x604EE, SandboxAndKeepEyeOn 0x6C872): how an NPC
//! picks what to do inside its Location. `BGSProcedureSandboxExecState` (vtable 0x141687BF8) of SkyrimVR.exe 1.4.15,
//! decompiled in docs/re/AI.md section 1. Field comments give the exec state offset; function comments the address.
//!
//! The decision level only: what the actor does next and when. Walking, sitting, sleeping and idle animations are the
//! sim's (or the game's) motion layer, driven by the `Action`s returned here and reported back through `SandboxEnv`.
//!
//! Determinism: every random draw comes from the caller's `Rolls` (engine_rng maps the CRT `rand()` and the game's MT);
//! candidate lists are Vecs in the order the environment's scan returns them; no hashing, no clocks.
use super::engine_rng::{crt_rand, mt_unit};
use super::settings::Settings;
use crate::rng::Rolls;
use crate::state::Vec3;

/// A placed reference's form id (0 = none).
pub type RefId = u32;
/// Which space a position is in: an interior cell's form id, or an exterior worldspace's (the engine compares the
/// interior cell, else the worldspace).
pub type Space = u32;

/// The activity types (exec state +0x3C; the index of every per-type table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Activity {
    Sit = 0,
    Sleep = 1,
    /// Eat standing, or the eating phase after SitToEat (fake food).
    Eat = 2,
    SitToEat = 3,
    Wander = 4,
    IdleMarker = 5,
    /// Furniture with MNAM bit 0x20000000 ("B"): none in the vanilla masters.
    Special = 6,
}

impl Activity {
    pub const ALL: [Activity; 7] = [Activity::Sit, Activity::Sleep, Activity::Eat, Activity::SitToEat, Activity::Wander, Activity::IdleMarker, Activity::Special];
    pub fn index(self) -> usize {
        self as usize
    }
}

/// The allow flags (exec state +0x38), from the package's Sandbox parameters.
pub mod allow {
    pub const EAT: u32 = 0x01;
    pub const SLEEP: u32 = 0x02;
    pub const IDLE_MARKERS: u32 = 0x08;
    pub const SIT: u32 = 0x10;
    pub const WANDER: u32 = 0x20;
    pub const SPECIAL_FURNITURE: u32 = 0x40;
}

/// FURN MNAM bits the candidate test reads (TESFurniture SE 17013 / 17016).
pub mod mnam {
    pub const CAN_SLEEP: u32 = 0x8000_0000;
    pub const SPECIAL: u32 = 0x2000_0000;
}

/// One candidate (16-byte records at exec state +0x10): `{handle, type, weight, weighted}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub target: RefId,
    pub kind: Activity,
    /// Base weight: 1 when added; 0 after the activity on that target failed (0x14042DE40).
    pub weight: i32,
    /// This roll's weight (0x14042E490).
    pub weighted: i32,
}

/// The registries the rescan walks (DAT_142F8AB40: the map at +0x208, SE 17928, then +0x1C8, SE 17929).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registry {
    IdleMarkers,
    Furniture,
}

/// What the per-reference test (0x14042EEB0) reads of a reference, for this actor. The environment fills it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanRef {
    pub id: RefId,
    pub pos: Vec3,
    /// R.flags & 0x4820 (deleted, disabled, ...).
    pub flagged: bool,
    /// A child actor and the base lacks "Child Can Use" (0x1406030D0); false for adults.
    pub child_blocked: bool,
    /// The reference's ignored-by-sandbox answer (REFR vtable +0x110).
    pub ignored_by_sandbox: bool,
    /// `IsAnOwner(actor, useFaction = true, requiresOwner = false)` (0x1402B8650).
    pub owner_ok: bool,
    pub kind: ScanKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScanKind {
    Furniture {
        /// MNAM as stored (the in-memory +0xE4).
        mnam: u32,
        /// Markers in the NIF's BSFurnitureMarkerNode (0 or no 3D: not a candidate).
        markers: u32,
        /// The base has no interaction keyword, or the actor has it (0x140235830).
        conditions_pass: bool,
    },
    IdleMarker {
        /// The idle collection offers at least one idle the actor can use whose conditions pass (0x140197800).
        usable_idle: bool,
    },
}

/// Where a reference is, as the weighting reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub pos: Vec3,
    pub space: Space,
    /// Base form type is FURN (0x28) (TESObjectREFR SE 19771).
    pub is_furniture: bool,
}

/// The package's resolved Location (exec state +0x28 / +0x6C), see location.rs for how PLDT maps here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Location {
    /// The location's reference (RefRadius), 0 for a point or a cell.
    pub reference: RefId,
    pub centre: Vec3,
    pub space: Space,
    pub radius: f32,
    /// vfunc +0x80: true for RefRadius and PointRadius, false for InteriorCell (no vertical test then).
    pub is_point: bool,
}

/// The actor's world, as the sandbox reads it. One per actor and update.
pub trait SandboxEnv {
    fn actor(&self) -> RefId;
    fn actor_pos(&self) -> Vec3;
    /// GameHour (0..24) and the calendar's integer day counter (Calendar +0x38).
    fn game_hour(&self) -> f32;
    fn day(&self) -> u32;
    /// The real-time accumulator (DAT_142FFF43C), seconds.
    fn real_seconds(&self) -> f32;
    /// (actor +0xC0 >> 14) & 0xF: 0 none, 3 sitting, 7 sleeping; 1, 2, 4..6, 8.. the transitions.
    fn sit_state(&self) -> u8;
    /// `Character::sub_1405E8030` (SE 36539): 12 or 13 = about to start or end a sit.
    fn sit_transition(&self) -> i32;
    /// The actor is in furniture (`Character::sub_1405D5F80`, SE 36339).
    fn in_furniture(&self) -> bool;
    /// The actor arrived at the idle marker (`Actor::sub_140600C80`, SE 36810: the path manager's state is 3, arrived).
    fn arrived(&self) -> bool;
    /// The per-frame AI budget (DAT_142FCCCC0) allows this update's work. The engine refuses on busy frames; a server
    /// with bounded per-tick work answers true.
    fn budget(&self) -> bool {
        true
    }
    fn place(&self, r: RefId) -> Option<Place>;
    /// The lowest free marker of `r` for this actor (`TESObjectREFR::sub_1402A5910`, 0x1402B7080), None = -1.
    fn free_marker(&self, r: RefId) -> Option<u8>;
    /// Who uses or reserves marker `m` of `r` (0 = nobody) (SE 19763 + handle lookup).
    fn marker_user(&self, r: RefId, m: u8) -> RefId;
    /// The actor's squared distance to `r` as `TESObjectREFR::sub_140299B40(actor, r, 0, 0)` computes it: f32::MAX when
    /// `r` is flagged or not reachable from the actor's cell.
    fn distance_sq(&self, r: RefId) -> f32;
    /// `u` is an actor whose sit state is 3 (sitting) or 7 (sleeping).
    fn seated(&self, u: RefId) -> bool;
    /// Reserve (`reserve` = true) or release marker `m` of `r` for the actor (`TESObjectREFR::sub_1402A5700`).
    fn mark(&mut self, r: RefId, m: u8, reserve: bool);
    /// The registry's references within the sphere of `radius` around `centre` in `space`, in registry order.
    fn scan(&self, registry: Registry, centre: Vec3, space: Space, radius: f32) -> Vec<ScanRef>;
}

/// What the sim must do for the actor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Begin this activity (creates the type's exec state: SitSleep for Sit/SitToEat/Special and Sleep, Eat with fake
    /// food, Wander around the Location, UseIdleMarker). The activity's exec state reserves the marker.
    Start { kind: Activity, target: RefId, marker: u8 },
    /// Stop the current activity (`Character::sub_140600FC0`, SE 36823).
    Stop,
    /// Walk back into the Location: a path to the centre with this arrival radius.
    ReturnToCentre { arrive_radius: f32 },
    /// Stop the current idle and get up from furniture (vfunc +0x700, `Actor::InitiateGetUpPackage`).
    GetUp,
    /// `Actor::StopInteractingQuick`: out of the furniture at once (somebody else sits on our target).
    StopInteractingQuick,
    /// The current path has finished: drop it (`Character::sub_1405DC760`, SE 36416).
    PathDone,
}

/// The actor's current path as the update reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Path {
    pub dest: Vec3,
    pub dest_space: Space,
    /// `Actor::sub_140600D20` (SE 36815): the path manager's state is 0, the path was cancelled or failed
    /// (travel.rs `PathState`); the update drops it.
    pub done: bool,
}

/// One of the four daily slots (exec state +0x8C day, +0x90 start, +0x94 length, +0xA0 index; -1 none).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub day: u32,
    pub start: f32,
    pub length: f32,
    pub index: i32,
}

/// The type each slot forces (0x141EA8300).
pub const SLOT_TYPE: [Activity; 4] = [Activity::Sleep, Activity::SitToEat, Activity::SitToEat, Activity::SitToEat];

/// `BGSProcedureSandboxExecState`.
#[derive(Clone, Debug, PartialEq)]
pub struct Sandbox {
    /// +0x08: 0 init, 1 moving, 2 at it, 3 doing it.
    pub state: u8,
    /// +0x10 / +0x20
    pub candidates: Vec<Candidate>,
    pub location: Location,
    /// +0x38
    pub allow: u32,
    /// +0x3C (None = -1)
    pub kind: Option<Activity>,
    /// +0x68, game hours
    pub duration: f32,
    /// +0x70, game hour the timer started
    pub timer_start: f32,
    /// +0x78, real seconds of the next rescan
    pub rescan_at: f32,
    /// +0x80 / +0x84 (0xFF none)
    pub target: RefId,
    pub marker: u8,
    /// +0x88
    pub prev_target: RefId,
    pub slot: Slot,
    /// +0x98
    pub energy: f32,
    /// +0x9C
    pub wander_min_dist: f32,
    /// +0xA4..+0xAA, one per type (+0xA5, Sleep's, is never read by the roll)
    pub recency: [u8; 7],
    /// +0xAB
    pub scanned: bool,
    /// +0xAC
    pub needs_pick: bool,
    /// +0xAD / +0xAE
    pub sit_found: bool,
    pub sleep_found: bool,
    /// +0xAF
    pub preferred_path_only: bool,
    /// +0xB1
    pub target_taken: bool,
}

/// The Sandbox procedure's parameters (docs/re/AI.md 1.1; parameter k = the k-th PKC2 id of the template's leaf).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub allow: u32,
    pub preferred_path_only: bool,
    /// Parameter 8 (Energy) if the package has it, else the actor's AI data energy.
    pub energy: f32,
    /// Parameter 10 (MinWanderDistance) if present, else fAIWanderDefaultMinDist.
    pub wander_min_dist: Option<f32>,
}

impl Sandbox {
    /// 0x14042BD50 + `Func9` 0x14042B590 (init).
    pub fn new(p: &Params, location: Location, s: &Settings) -> Sandbox {
        Sandbox {
            state: 1,
            candidates: Vec::new(),
            location,
            allow: p.allow,
            kind: None,
            duration: 0.0,
            timer_start: 0.0,
            rescan_at: f32::MIN,
            target: 0,
            marker: 0xFF,
            prev_target: 0,
            slot: Slot { day: 0, start: 0.0, length: 0.0, index: -1 },
            energy: p.energy,
            wander_min_dist: p.wander_min_dist.unwrap_or(s.ai_wander_default_min_dist),
            recency: [0x80; 7],
            scanned: false,
            needs_pick: true,
            sit_found: false,
            sleep_found: false,
            preferred_path_only: p.preferred_path_only,
            target_taken: false,
        }
    }

    /// The Location's reference position when it has one, else its own centre.
    pub fn centre(&self, env: &dyn SandboxEnv) -> (Vec3, Space) {
        match (self.location.reference != 0).then(|| env.place(self.location.reference)).flatten() {
            Some(p) => (p.pos, p.space),
            None => (self.location.centre, self.location.space),
        }
    }

    fn scan_radius(&self, s: &Settings) -> f32 {
        if self.location.radius <= 0.0 {
            s.sandbox_search_radius
        } else {
            self.location.radius
        }
    }

    fn add(&mut self, target: RefId, kind: Activity) {
        if !self.candidates.iter().any(|c| c.target == target && c.kind == kind) {
            self.candidates.push(Candidate { target, kind, weight: 1, weighted: 1 });
        }
    }

    /// The per-reference test 0x14042EEB0: adds 0, 1 or 2 candidates for `r`.
    pub fn consider(&mut self, r: &ScanRef, s: &Settings) {
        if r.flagged || r.child_blocked || r.ignored_by_sandbox {
            return;
        }
        if self.location.is_point {
            let dz = r.pos.z - self.location.centre.z;
            if !(dz <= s.sandbox_cylinder_top && s.sandbox_cylinder_bottom <= dz) {
                return;
            }
        }
        match r.kind {
            ScanKind::Furniture { mnam: m, markers, conditions_pass } => {
                if markers == 0 || !conditions_pass || !r.owner_ok {
                    return;
                }
                if m & mnam::CAN_SLEEP != 0 {
                    if self.allow & allow::SLEEP != 0 {
                        self.add(r.id, Activity::Sleep);
                        self.sleep_found = true;
                    }
                } else if m & mnam::SPECIAL != 0 {
                    if self.allow & allow::SPECIAL_FURNITURE != 0 {
                        self.add(r.id, Activity::Special);
                    }
                } else {
                    if self.allow & allow::SIT != 0 {
                        self.add(r.id, Activity::Sit);
                        self.sit_found = true;
                    }
                    if self.allow & allow::EAT != 0 {
                        self.add(r.id, Activity::SitToEat);
                        self.sit_found = true;
                    }
                }
            }
            ScanKind::IdleMarker { usable_idle } => {
                if self.allow & allow::IDLE_MARKERS != 0 && r.owner_ok && usable_idle {
                    self.add(r.id, Activity::IdleMarker);
                }
            }
        }
    }

    /// The rescan 0x140430340. The registries (idle markers, then furniture) and the rescan timer only when forced or
    /// the budget allows; the list is cleared either way, then the virtual Eat and Wander candidates are added.
    pub fn rescan(&mut self, env: &dyn SandboxEnv, rolls: &mut Rolls, s: &Settings, forced: bool) {
        self.candidates.clear();
        self.sit_found = false;
        self.sleep_found = false;
        let (centre, space) = self.centre(env);
        let radius = self.scan_radius(s);
        if forced || env.budget() {
            self.rescan_at = (s.sandbox_rescan_max - s.sandbox_rescan_min) * mt_unit(rolls) + s.sandbox_rescan_min + env.real_seconds();
            if self.allow & allow::IDLE_MARKERS != 0 {
                for r in env.scan(Registry::IdleMarkers, centre, space, radius) {
                    self.consider(&r, s);
                }
            }
            if self.allow & (allow::SLEEP | allow::SIT | allow::SPECIAL_FURNITURE) != 0 {
                for r in env.scan(Registry::Furniture, centre, space, radius) {
                    self.consider(&r, s);
                }
            }
        }
        if self.allow & allow::EAT != 0 {
            self.add(0, Activity::Eat);
        }
        if self.allow & allow::WANDER != 0 {
            self.add(0, Activity::Wander);
        }
    }

    /// 0x14042D760: is the game time inside the planned slot? (true when no slot is planned, as coded; callers check
    /// the slot index after.)
    pub fn in_slot(&self, day: u32, hour: f32) -> bool {
        if self.slot.index == -1 {
            return true;
        }
        let (end, end_day) = self.slot_end();
        !(day < self.slot.day || end_day < day || (day == self.slot.day && hour < self.slot.start) || (day == end_day && end <= hour))
    }

    fn slot_end(&self) -> (f32, u32) {
        let mut end = self.slot.start + self.slot.length;
        let mut end_day = self.slot.day;
        while 24.0 <= end {
            end -= 24.0;
            end_day += 1;
        }
        (end, end_day)
    }

    /// 0x14042D6A0: has the planned slot ended? Some(ended_today) when it has (or none is planned: Some(false)).
    pub fn slot_ended(&self, day: u32, hour: f32) -> Option<bool> {
        if self.slot.index == -1 {
            return Some(false);
        }
        let (end, end_day) = self.slot_end();
        if day == end_day {
            if hour < end {
                return None;
            }
            Some(true)
        } else if day < end_day {
            None
        } else {
            Some(false)
        }
    }

    /// 0x14042D810: when the planned slot has ended, draw all four slots again (two MT draws each, in order, stopping at
    /// the first already on) and keep the nearest that is not over.
    pub fn plan_slot(&mut self, env: &dyn SandboxEnv, rolls: &mut Rolls, s: &Settings) {
        let Some(ended_today) = self.slot_ended(env.day(), env.game_hour()) else { return };
        let today = env.day();
        let now = env.game_hour();
        let mut best = f32::MAX;
        let mut found: Option<Slot> = None;
        for i in 0..4usize {
            // 0x1403CCFA0: the start (0x1403CC180, wraps 24 h), then the length
            let start = draw_hour(s.slot_start[i][0], s.slot_start[i][1], rolls);
            let [lmin, lmax] = s.slot_length[i];
            let length = mt_unit(rolls) * (lmax - lmin) + lmin;
            let over = length + start <= now;
            let cand_start = if over {
                start + 24.0
            } else if ended_today && i as i32 == self.slot.index {
                continue;
            } else {
                start
            };
            let d = cand_start - now;
            if d <= 0.0 || d < best {
                best = d;
                found = Some(Slot { day: if over { today + 1 } else { today }, start, length, index: i as i32 });
                if d <= 0.0 {
                    break;
                }
            }
        }
        if let Some(f) = found {
            self.slot = f;
        }
    }

    /// The slot forces a type now: in the slot, and its furniture was found by the last scan.
    fn forced_slot(&self, env: &dyn SandboxEnv) -> Option<Activity> {
        if !self.in_slot(env.day(), env.game_hour()) {
            return None;
        }
        match self.slot.index {
            0 if self.sleep_found => Some(SLOT_TYPE[0]),
            1..=3 if self.sit_found => Some(SLOT_TYPE[self.slot.index as usize]),
            _ => None,
        }
    }

    /// The type weights the roll uses: the recency counters (Sleep's is 0), or in a forced slot 1 everywhere except the
    /// slot's type = 100000 (and Eat = 100 in a meal slot).
    pub fn type_weights(&self, env: &dyn SandboxEnv) -> [i32; 7] {
        if let Some(t) = self.forced_slot(env) {
            let mut w = [1; 7];
            w[t.index()] = 100_000;
            if t == Activity::SitToEat {
                w[Activity::Eat.index()] = 100;
            }
            return w;
        }
        let r = &self.recency;
        [r[0] as i32, 0, r[2] as i32, r[3] as i32, r[4] as i32, r[5] as i32, r[6] as i32]
    }

    /// The weighting and roll 0x14042E490. Returns the chosen candidate's index.
    pub fn roll(&mut self, env: &dyn SandboxEnv, rolls: &mut Rolls, s: &Settings) -> Option<usize> {
        let tw = self.type_weights(env);
        for c in self.candidates.iter_mut() {
            c.weighted = c.weight;
        }
        let (centre, cspace) = self.centre(env);
        let radius = self.scan_radius(s);
        let min_d2 = s.sandbox_inter_marker_min_dist * s.sandbox_inter_marker_min_dist;
        let cur_target = self.target;
        let cur_place = if cur_target != 0 { env.place(cur_target) } else { None };
        let mut total: i32 = 0;
        for i in 0..self.candidates.len() {
            let c = self.candidates[i];
            let w = (tw[c.kind.index()].wrapping_mul(c.weight)).max(0);
            if c.kind == Activity::Eat {
                // standing eat only at the current target when it is not furniture and nobody else holds its marker
                let ok = match cur_place {
                    Some(p) if !p.is_furniture => {
                        let u = env.marker_user(cur_target, self.marker);
                        u == 0 || u == env.actor()
                    }
                    _ => false,
                };
                if !ok {
                    self.candidates[i].weighted = 0;
                    continue;
                }
            }
            if c.target == 0 {
                self.candidates[i].weighted = w;
                total += w;
                continue;
            }
            if c.target == cur_target && c.kind != Activity::SitToEat {
                self.candidates[i].weighted = 0;
                continue;
            }
            let Some(p) = env.place(c.target) else {
                self.candidates[i].weighted = 0;
                continue;
            };
            if p.space != cspace {
                // as coded: the weighted value keeps the base weight and is not counted in the total
                continue;
            }
            let (dx, dy, dz) = (p.pos.x - centre.x, p.pos.y - centre.y, p.pos.z - centre.z);
            let inside = dx * dx + dy * dy + dz * dz <= radius * radius;
            let spaced = !(self.kind == Some(Activity::IdleMarker) && c.kind == Activity::IdleMarker) || min_d2 <= env.distance_sq(c.target);
            let free = c.target == cur_target || env.free_marker(c.target).is_some();
            if inside && spaced && free {
                self.candidates[i].weighted = w;
                total += w;
            } else {
                self.candidates[i].weighted = 0;
            }
        }
        if total < 1 {
            return None;
        }
        let mut r = crt_rand(rolls) % total;
        for (i, c) in self.candidates.iter().enumerate() {
            r -= c.weighted;
            if r < 0 {
                return Some(i);
            }
        }
        None
    }

    /// 0x1403CD050: one activity's duration in game hours (one MT draw).
    pub fn draw_duration(&self, kind: Activity, rolls: &mut Rolls, s: &Settings) -> f32 {
        duration(self.energy, kind, rolls, s)
    }

    /// 0x14042D180: start `kind` on `target`: the timer, a fresh duration, and the type's exec state.
    fn start(&mut self, env: &dyn SandboxEnv, kind: Activity, target: RefId, rolls: &mut Rolls, s: &Settings) {
        self.kind = Some(kind);
        self.target = target;
        self.timer_start = env.game_hour();
        self.duration = self.draw_duration(kind, rolls, s);
    }

    /// The picker 0x14042DF10: plan the slot, rescan if due, roll, switch (or renew), and the slot/taken bookkeeping.
    pub fn pick(&mut self, env: &mut dyn SandboxEnv, rolls: &mut Rolls, s: &Settings, forced: bool, out: &mut Vec<Action>) {
        self.scanned = true;
        self.needs_pick = false;
        let mut renew = true;
        self.plan_slot(env, rolls, s);
        if self.rescan_at - env.real_seconds() <= 0.0 || forced {
            self.rescan(env, rolls, s, forced);
        }
        match self.roll(env, rolls, s) {
            None => {
                self.needs_pick = true;
                self.kind = None;
            }
            Some(i) => {
                let Candidate { target: r, kind: t, .. } = self.candidates[i];
                let cur = self.kind;
                let tgt = self.target;
                let keep = (cur == Some(t) && r == tgt)
                    || (t == Activity::SitToEat && cur == Some(Activity::Eat) && (r == tgt || tgt == 0))
                    || (t == Activity::Eat && cur == Some(Activity::SitToEat) && (r == tgt || r == 0));
                if !keep {
                    out.push(Action::Stop);
                    renew = false;
                    self.prev_target = tgt;
                    let old_marker = self.marker;
                    if tgt != 0 {
                        env.mark(tgt, old_marker, false);
                    }
                    self.start(env, t, r, rolls, s);
                    for c in self.recency.iter_mut() {
                        *c = c.saturating_add(1);
                    }
                    self.marker = if self.target != 0 { env.free_marker(self.target).unwrap_or(0) } else { 0 };
                    self.recency[t.index()] = 1;
                    if t == Activity::Eat {
                        // standing eat happens at the previous target, if nobody else holds its marker
                        self.kind = None;
                        let prev = self.prev_target;
                        if prev != 0 {
                            let u = env.marker_user(prev, old_marker);
                            if u == 0 || u == env.actor() {
                                env.mark(prev, old_marker, true);
                                self.kind = Some(Activity::Eat);
                                self.target = prev;
                                self.marker = old_marker;
                            }
                        }
                    }
                    self.timer_start = env.game_hour();
                    self.state = 1;
                    if let Some(k) = self.kind {
                        out.push(Action::Start { kind: k, target: self.target, marker: self.marker });
                    }
                }
            }
        }
        if self.kind.is_none() {
            self.needs_pick = true;
        } else if renew {
            self.duration = self.draw_duration(self.kind.unwrap(), rolls, s);
            self.timer_start = env.game_hour();
        }
        // a slot whose type did not win stops forcing
        if self.in_slot(env.day(), env.game_hour()) {
            let i = self.slot.index;
            let found = match i {
                0 => self.sleep_found,
                1..=3 => self.sit_found,
                _ => false,
            };
            if found {
                let st = SLOT_TYPE[i as usize];
                if self.kind != Some(st) && !(self.kind == Some(Activity::Eat) && st == Activity::SitToEat) {
                    if i == 0 {
                        self.sleep_found = false;
                    } else {
                        self.sit_found = false;
                    }
                }
            }
        }
        if self.target_taken {
            self.target_taken = false;
            if renew || self.kind.is_none() {
                self.needs_pick = false;
                self.start(env, Activity::Wander, 0, rolls, s);
                out.push(Action::Start { kind: Activity::Wander, target: 0, marker: 0xFF });
            }
        }
    }

    /// "Is it time to pick again?" 0x14042EB70.
    pub fn pick_again(&mut self, env: &dyn SandboxEnv, out: &mut Vec<Action>) -> bool {
        let mut changed = false;
        if self.sleep_found && self.allow & allow::SLEEP == 0 {
            self.sleep_found = false;
            changed = true;
        }
        if self.sit_found && self.allow & (allow::EAT | allow::SIT) == 0 {
            self.sit_found = false;
            changed = true;
        }
        if !self.target_taken && self.target != 0 {
            let u = env.marker_user(self.target, self.marker);
            if u == 0 || u != env.actor() {
                self.target_taken = true;
                if u != 0 && env.seated(u) {
                    out.push(Action::StopInteractingQuick);
                }
            }
        }
        if changed || self.target_taken {
            self.prev_target = 0;
            self.target = 0;
            self.marker = 0xFF;
            self.rescan_at = f32::MIN;
            return true;
        }
        if matches!(self.kind, Some(Activity::Sit | Activity::IdleMarker | Activity::Special)) && (12..=13).contains(&env.sit_transition()) {
            return false;
        }
        let day = env.day();
        let hour = env.game_hour();
        if !self.needs_pick && self.kind.is_some() && 0.0 < self.duration && self.scanned && self.slot_ended(day, hour).is_none() {
            if self.in_slot(day, hour) {
                let found = match self.slot.index {
                    0 => Some(self.sleep_found),
                    1..=3 => Some(self.sit_found),
                    _ => None,
                };
                if found == Some(true) {
                    let st = SLOT_TYPE[self.slot.index as usize];
                    let stay = self.kind == Some(st) || (self.kind == Some(Activity::Eat) && st == Activity::SitToEat);
                    return !stay;
                }
            }
            let mut elapsed = hour - self.timer_start;
            if elapsed < 0.0 {
                elapsed += 24.0;
            }
            return self.duration <= elapsed && elapsed != self.duration;
        }
        true
    }

    /// The update 0x14042C0E0 for the high process level. (Levels 1..3 run 0x14042CCE0 instead, which only keeps the
    /// actor inside the Location: not decoded further.) `inside` = 0x14042DA20 for the actor (location::inside);
    /// `path` = the actor's current path, whatever it leads to (+0x30).
    pub fn update(&mut self, env: &mut dyn SandboxEnv, rolls: &mut Rolls, s: &Settings, inside: bool, path: Option<Path>, out: &mut Vec<Action>) {
        let go_home = match path {
            None => !inside,
            Some(p) => {
                // a path ending further than radius + fSandBoxRadiusHysteresis from the centre is replaced by one home
                let (centre, space) = self.centre(env);
                let r = self.location.radius;
                p.dest_space == space && 0.0 <= r && {
                    let (dx, dy, dz) = (p.dest.x - centre.x, p.dest.y - centre.y, p.dest.z - centre.z);
                    let lim = s.sandbox_radius_hysteresis + r;
                    lim * lim < dy * dy + dx * dx + dz * dz
                }
            }
        };
        if go_home {
            if env.budget() {
                out.push(Action::ReturnToCentre { arrive_radius: self.location.radius.max(35.0) });
                self.state = 1;
            }
            return;
        }
        if path.is_some_and(|p| p.done) {
            out.push(Action::PathDone);
            return;
        }
        let sit = env.sit_state();
        if self.state == 0 {
            self.state = 1;
        }
        if self.state == 1 {
            self.timer_start = env.game_hour();
            if matches!(self.kind, Some(Activity::Eat | Activity::SitToEat)) && sit == 3 {
                self.state = 3;
            } else if env.in_furniture() {
                out.push(Action::GetUp);
                return;
            } else if sit != 0 || !self.ready(env) {
                return;
            } else {
                self.state = 2;
            }
        }
        if self.state == 2 {
            match self.kind {
                Some(Activity::Sit | Activity::SitToEat | Activity::Special) => {
                    self.timer_start = env.game_hour();
                    if sit == 3 {
                        self.state = 3;
                    }
                }
                Some(Activity::Sleep) => {
                    self.timer_start = env.game_hour();
                    if sit == 7 {
                        self.state = 3;
                    }
                }
                Some(Activity::Eat) => {
                    if (1..=3).contains(&sit) {
                        self.state = 3;
                    }
                }
                Some(Activity::Wander) => self.state = 3,
                Some(Activity::IdleMarker) => {
                    self.timer_start = env.game_hour();
                    if env.arrived() {
                        self.state = 3;
                    }
                }
                None => {}
            }
        }
        if self.kind == Some(Activity::SitToEat) && sit == 3 {
            // seated: eat (fake food) on the same seat, a fresh duration; the recency counters are not touched
            let t = self.target;
            self.start(env, Activity::Eat, t, rolls, s);
            out.push(Action::Start { kind: Activity::Eat, target: t, marker: self.marker });
        } else if env.budget() && self.pick_again(env, out) {
            self.pick(env, rolls, s, false, out);
        }
    }

    /// 0x14042EB20: not about to start or end a sit (only matters for Sit, IdleMarker, Special).
    fn ready(&self, env: &dyn SandboxEnv) -> bool {
        !matches!(self.kind, Some(Activity::Sit | Activity::IdleMarker | Activity::Special)) || !(12..=13).contains(&env.sit_transition())
    }

    /// 0x14042DE40: the activity's exec state failed: its target is worth 0 until the next rescan, and pick again.
    pub fn activity_failed(&mut self, env: &mut dyn SandboxEnv, rolls: &mut Rolls, s: &Settings, out: &mut Vec<Action>) {
        if self.target != 0 {
            let t = self.target;
            for c in self.candidates.iter_mut().filter(|c| c.target == t) {
                c.weight = 0;
            }
        }
        self.pick(env, rolls, s, false, out);
    }
}

/// 0x1403CC180: a game hour uniform in [lo, hi], wrapping midnight (hi < lo means hi + 24).
pub fn draw_hour(lo: f32, mut hi: f32, rolls: &mut Rolls) -> f32 {
    if hi < lo {
        hi += 24.0;
    }
    let mut h = mt_unit(rolls) * (hi - lo) + lo;
    let w = h - 24.0;
    if 0.0 <= w {
        h = w;
    }
    h
}

/// 0x1403CD050, in the engine's float order: `u * ((1 + range) * base - (1 - range) * base) + (1 - range) * base` with
/// `base = (fSandboxEnergyMult * fSandboxEnergyMult<Type> * energy + 1) * fSandboxDurationBase * fSandboxDurationMult<Type>`.
pub fn duration(energy: f32, kind: Activity, rolls: &mut Rolls, s: &Settings) -> f32 {
    let (lo, hi) = duration_range(energy, kind, s);
    mt_unit(rolls) * (hi - lo) + lo
}

/// The bounds of `duration` (u = 0 and u = 1).
pub fn duration_range(energy: f32, kind: Activity, s: &Settings) -> (f32, f32) {
    let k = kind.index();
    let hi_mult = s.sandbox_duration_range_mult + 1.0;
    let base = (s.sandbox_energy_mult * s.sandbox_energy_mult_type[k] * energy + 1.0) * s.sandbox_duration_base * s.sandbox_duration_mult[k];
    let lo = (1.0 - s.sandbox_duration_range_mult) * base;
    (lo, hi_mult * base)
}
