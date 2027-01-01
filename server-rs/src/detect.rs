//! (r890, `SK_SERVER_DETECTION`) The server's detection: for each player and each NPC the server places in that player's interior
//! cell, the engine's `Actor::CalculateDetection` (docs/re/CRIME.md 1, AI.md 11; sk-sim `ai::detection`) with the server's own
//! inputs, refreshed on the server's tick at priority 3's cadence (refresh 1 s, at most 2 s old: AI.md 11.4). No game's stealth
//! meter, sneak flag or alarm is read: a game reports its player's state (`pstate`: sneaking, running, Sneak, armour weight, level,
//! race), the server places both actors and judges.
//!
//! Inputs, each from the server's data or named as missing (the pair is then not judged, counted; never guessed):
//! - the NPC: its place (the story's model: where the server has it, else where it was placed), its heading (the placed angle,
//!   the server's own puppet pose), its Sneak (world.txt NS lines, or the auto-calc from detection.txt at the party's level,
//!   coop-combat.md 4b), its body (NB / RH lines);
//! - the player: its place (the server's), moving (its place changed since the last refresh), its `pstate`;
//! - the room: the interior cell's lights (world.txt LG / XR / XL and the cell's placed lights), its ambient and imagespace
//!   (detection.txt CX / IM), LOS on the cell's collision (`i-<cell>-col.npz`, the pick ray on the server's statics).
//!
//! Not ported (said in CRIME.md 4): exteriors (the sky's light), perks, action noise, magic effects (invisibility, blindness,
//! muffle), sound events and projectiles (they make "noticed", 0, never "detected").
use std::collections::{BTreeMap, BTreeSet};

use sk_sim::ai::detection::{self as det, Body, LightInputs, RayHit, ScoreInputs, Situation};
use sk_sim::state::Vec3;
use sk_sim::worlddata::WorldData;

/// `SK_SERVER_DETECTION` (r890, 2026-12-20; default ON, `=0` off): the server judges each NPC's detection of each player
/// (this module) and a player's blow is a sneak attack only when the server's level is below 1 (r887's stand-in, "sneaking and
/// the foe not fighting them", is the `=0` path).
pub fn on() -> bool {
    std::env::var("SK_SERVER_DETECTION").map_or(true, |v| v != "0")
}

/// Priority 3's (refresh, max age) in seconds (the table at 0x141EB09D0, AI.md 11.4): StealAlarm and the sneak attack ask at 3.
pub const REFRESH: f64 = 1.0;
pub const MAX_AGE: f64 = 2.0;
/// The player's base record (its bounds) and the playable races' size (Medium, RACE DATA +64).
pub const PLAYER_BASE: u32 = 0x7;

/// A game's `pstate <sneaking> <running> <Sneak> <equipped weight> <level> <race> <female>` (simhost `player_state`'s format).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PState {
    pub sneaking: bool,
    pub running: bool,
    pub sneak: f32,
    pub weight: f32,
    pub level: u16,
    pub race: u32,
    pub female: bool,
}

impl PState {
    pub fn parse(payload: &str) -> Option<PState> {
        let v: Vec<&str> = payload.split_whitespace().collect();
        if v.len() < 7 {
            return None;
        }
        let f = |s: &str| s.parse::<f32>().ok().filter(|x| x.is_finite());
        Some(PState { sneaking: v[0] == "1", running: v[1] == "1", sneak: f(v[2])?, weight: f(v[3])?, level: v[4].parse().ok()?, race: u32::from_str_radix(v[5], 16).ok()?, female: v[6] == "1" })
    }
}

/// A player as the server has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thief {
    pub conn: u16,
    pub space: u32,
    pub pos: [f32; 3],
    pub state: Option<PState>,
}

/// An NPC as the server has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seer {
    pub npc: u32,
    pub base: u32,
    pub space: u32,
    pub pos: [f32; 3],
    pub heading: f32,
}

/// One interior cell's detection data: its lights, lighting, imagespace, collision and the actors placed in it.
pub struct Room {
    pub cell: u32,
    pub wd: WorldData,
    lighting: Option<sk_sim::ai::lighting::CellLighting>,
    hdr: Option<sk_sim::ai::lighting::Hdr>,
    world: Option<sk_sim::phys::CellWorld>,
    /// auto-calc NPCs' data (detection.txt NS / CL / RS), by base
    autocalc: BTreeMap<u32, (sk_sim::ai::autocalc::Acbs, Option<sk_sim::ai::autocalc::Class>, Option<sk_sim::ai::autocalc::Race>)>,
    pub notes: Vec<String>,
    /// (r952, `SK_PLACE_LOOKUPS`) what the cell's records place, worked out once: the room's world data never changes after its build
    placed: std::sync::OnceLock<Vec<(u32, u32, [f32; 3], f32)>>,
    lit: std::sync::OnceLock<Lit>,
    /// (r948) The work of the light, counted (a test's measure; nothing reads it to decide): how many times the light at an eye was
    /// worked out (`light_at`), and how many shadow lights' rays that cast into the cell's collision.
    pub lights_worked: u64,
    pub light_rays: u64,
}

/// A cell's lights (each: does it cast shadows) and its directional light (`WorldData::cell_lights`).
type Lit = (Vec<(sk_sim::ai::detection::Light, bool)>, Option<sk_sim::ai::detection::Directional>);

/// (r952) `SK_PLACE_LOOKUPS` (default on; `0`: off): a question about one thing reads that thing. The detection asked every world reference
/// (33,000) which are placed in the room, twice a judging, for a list that never changes (35 ms of a pass inside Bleak Falls Barrow, and again
/// every second); the story's turned actors were each looked for in a fresh list of every driven NPC (45 ms of Whiterun's first pass).
pub fn place_lookups_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_PLACE_LOOKUPS").map_or(true, |v| v.trim() != "0"))
}

impl Room {
    /// Built from world.txt (`world_txt`: the cell's references kept), detection.txt and the cell's collision export (`col`, None:
    /// no LOS: said in `notes`). Slow (a pass over world.txt): built off the tick thread.
    pub fn build(cell: u32, world_txt: &str, detection_txt: &str, col: Option<&std::path::Path>) -> Room {
        use sk_sim::ai::lighting::{interior_imagespace, parse_cell, parse_imagespace};
        let wd = WorldData::parse_with(world_txt, &BTreeSet::new(), &[cell].into_iter().collect());
        let lighting = parse_cell(detection_txt, cell);
        let hdr = lighting.as_ref().and_then(|c| interior_imagespace(None, c)).and_then(|i| parse_imagespace(detection_txt, i));
        let mut notes = Vec::new();
        let world = match col.map(sk_sim::npz::CellCollision::load) {
            Some(Ok(c)) => Some(sk_sim::phys::CellWorld::new(&c)),
            Some(Err(e)) => {
                notes.push(format!("i-{cell:08X}-col.npz didn't load ({e:?}): no LOS"));
                None
            }
            None => {
                notes.push(format!("no i-{cell:08X}-col.npz: no LOS"));
                None
            }
        };
        let bases: BTreeSet<u32> = wd.refs_in(cell).into_iter().filter_map(|r| wd.ref_base.get(&r).copied()).filter(|b| wd.npc_flags.contains_key(b)).collect();
        let autocalc = bases.iter().filter_map(|&b| sk_sim::ai::autocalc::parse_npc(detection_txt, b).map(|d| (b, d))).collect();
        let room = Room { cell, wd, lighting, hdr, world, autocalc, notes, placed: Default::default(), lit: Default::default(), lights_worked: 0, light_rays: 0 };
        if place_lookups_on() {
            room.placed.get_or_init(|| room.placed_scan()); // (here, off the tick thread)
            room.lit.get_or_init(|| room.wd.cell_lights(cell));
        }
        room
    }

    /// (r922) The room's line of sight from the cell bank's own cell file (`i-<cell>.skc`), for a room built with no collision export.
    pub fn with_bank_cell(mut self, skc: &std::path::Path) -> Room {
        let cell = std::fs::read(skc).ok().and_then(|b| sk_sim::cellbank::CellData::decode(&b).ok()).map(std::sync::Arc::new);
        match cell.and_then(|c| sk_sim::phys::CellWorld::from_cells_phase(&[c], sk_sim::cellbank::PHASE_START).ok()) {
            Some(w) => {
                self.world = Some(w);
                self.notes.retain(|n| !n.ends_with("no LOS"));
                self.notes.push(format!("i-{:08X}: no col.npz: line of sight on the cell bank's cell (SK_INTERIOR_BANK_WALLS)", self.cell));
            }
            None => self.notes.push(format!("{} didn't load: no LOS", skc.display())),
        }
        self
    }

    /// (r922) Has the room a collision world for its line of sight?
    pub fn has_los(&self) -> bool {
        self.world.is_some()
    }

    /// The NPCs placed in this cell (actor references whose base is an NPC record), ascending: (reference, base, position, heading).
    pub fn placed_actors(&self) -> Vec<(u32, u32, [f32; 3], f32)> {
        if place_lookups_on() { self.placed.get_or_init(|| self.placed_scan()).clone() } else { self.placed_scan() }
    }

    fn placed_scan(&self) -> Vec<(u32, u32, [f32; 3], f32)> {
        self.wd
            .refs_in(self.cell)
            .into_iter()
            .filter_map(|r| {
                let b = *self.wd.ref_base.get(&r)?;
                self.wd.npc_flags.contains_key(&b).then(|| {
                    let p = self.wd.ref_pos[&r];
                    (r, b, [p.x, p.y, p.z], self.wd.ref_angle.get(&r).copied().unwrap_or(0.0))
                })
            })
            .collect()
    }

    fn los(&mut self, a: Vec3, b: Vec3) -> Option<bool> {
        use sk_sim::world::World as _;
        self.world.as_mut().map(|w| w.line_of_sight(a, b))
    }

    /// An NPC's Sneak: as written (NS), or auto-calculated at the party's effective level (`party`: the players' levels).
    pub fn npc_sneak(&self, base: u32, party: &[u16]) -> Result<f32, String> {
        npc_sneak(&self.wd, &self.autocalc, base, party)
    }

    /// The player's light level at its eye (AI.md 11.3, as simhost `detect` for the inn): the cell's non-shadow lights, the shadow
    /// lights that reach it (in radius, LOS from the light), the directional light; minus the interior's ambient.
    fn light_at(&mut self, eye: Vec3) -> Result<i32, String> {
        self.lights_worked += 1;
        let cell = self.lighting.clone().ok_or_else(|| format!("{:08X}'s lighting (detection.txt CX line)", self.cell))?;
        let factor = self.hdr.map(|h| h.directional_factor()).ok_or_else(|| format!("{:08X}'s imagespace (detection.txt IM line)", self.cell))?;
        let ambient = sk_sim::ai::lighting::interior_ambient(None, None, &cell);
        let (lights, dir) = if place_lookups_on() { self.lit.get_or_init(|| self.wd.cell_lights(self.cell)).clone() } else { self.wd.cell_lights(self.cell) };
        let mut li = LightInputs { lights: Vec::new(), shadow_lights: Vec::new(), directional: dir, directional_reaches: false, directional_factor: factor, interior: true };
        for (l, shadow) in lights {
            if shadow {
                let near = l.pos.sub(eye).len() < l.radius;
                self.light_rays += near as u64;
                let reaches = near && self.los(l.pos, eye).ok_or("the cell's collision (a shadow light's ray)")?;
                li.shadow_lights.push((l, reaches));
            } else {
                li.lights.push(l);
            }
        }
        let value = det::light_value(true, eye, &li);
        Ok(det::light_level(value, false, false, ambient, &det::ENGINE))
    }

    /// `CalculateDetection(seer, thief)`: the level, or what the server lacks.
    pub fn level(&mut self, s: &Seer, t: &Thief, moving: bool, party: &[u16]) -> Result<i32, String> {
        let light = self.light_on(t);
        self.level_in(s, t, moving, party, light)
    }

    /// The light level at `t`'s eye (`light_at`): the same for every NPC that looks at it.
    fn light_on(&mut self, t: &Thief) -> Result<i32, String> {
        self.light_at(Vec3::new(t.pos[0], t.pos[1], t.pos[2]).add(Vec3::new(0.0, 0.0, EYE)))
    }

    /// `level` with the light at the player's eye known.
    fn level_in(&mut self, s: &Seer, t: &Thief, moving: bool, party: &[u16], light: Result<i32, String>) -> Result<i32, String> {
        let missing = if self.world.is_none() { Some(format!("{:08X}'s collision (LOS)", self.cell)) } else { None };
        judge(&self.wd, &self.autocalc, s, t, moving, party, light, self.world.as_mut(), missing, false)
    }
}

/// The player's eye above its feet for the light value (`Actor::GetEyePos(3)`, as simhost `detect`).
const EYE: f32 = 120.0;

type AutoCalc = BTreeMap<u32, (sk_sim::ai::autocalc::Acbs, Option<sk_sim::ai::autocalc::Class>, Option<sk_sim::ai::autocalc::Race>)>;

/// An NPC's Sneak: as written (NS), or auto-calculated at the party's effective level (`party`: the players' levels).
fn npc_sneak(wd: &WorldData, autocalc: &AutoCalc, base: u32, party: &[u16]) -> Result<f32, String> {
    if wd.npc_flags.get(&base).is_some_and(|f| f & 0x10 != 0) {
        let (acbs, class, race) = autocalc.get(&base).ok_or_else(|| format!("{base:08X}'s auto-calc data (detection.txt NS/CL/RS lines)"))?;
        let l = sk_sim::party::effective_level(party).ok_or("the party's level (no game has reported pstate)")?;
        let s = sk_sim::ai::autocalc::auto_calc(acbs, class.as_ref(), race.as_ref(), sk_sim::ai::autocalc::level(acbs, l), false, &sk_sim::ai::autocalc::ENGINE);
        return Ok(s.skill(sk_sim::ai::autocalc::SNEAK) as f32);
    }
    wd.npc_sneak(base)
}

/// (r894) An NPC's skill `av` (6..23): as written (NS), or auto-calculated at the party's effective level (the pickpocket's target's
/// Pickpocket, 0xD).
pub fn npc_skill(wd: &WorldData, autocalc: &AutoCalc, base: u32, party: &[u16], av: u8) -> Result<f32, String> {
    if wd.npc_flags.get(&base).is_some_and(|f| f & 0x10 != 0) {
        let (acbs, class, race) = autocalc.get(&base).ok_or_else(|| format!("{base:08X}'s auto-calc data (detection.txt NS/CL/RS lines)"))?;
        let l = sk_sim::party::effective_level(party).ok_or("the party's level (no game has reported pstate)")?;
        let s = sk_sim::ai::autocalc::auto_calc(acbs, class.as_ref(), race.as_ref(), sk_sim::ai::autocalc::level(acbs, l), false, &sk_sim::ai::autocalc::ENGINE);
        return Ok(s.skill(av) as f32);
    }
    wd.npc_skill(base, av)
}

impl Watch {
    /// (r894) An NPC's skill `av` from the records the server built for `space` (the room's, else the outdoors' records); Err: named.
    pub fn npc_skill(&self, space: u32, base: u32, party: &[u16], av: u8) -> Result<f32, String> {
        if let Some(r) = self.rooms.get(&space) {
            return npc_skill(&r.wd, &r.autocalc, base, party, av);
        }
        if let Some(o) = self.outdoors.as_ref() {
            return npc_skill(&o.wd, &o.autocalc, base, party, av);
        }
        Err(format!("no records built for {space:08X} (its room or the outdoors')"))
    }
}

/// `CalculateDetection(seer, thief)` on the inputs the caller has: the records (`wd`, `autocalc`), the player's light level (`light`),
/// the collision for LOS (`world`); `missing`: an input the caller lacks. Indoors or out (`exterior`: fSneakMaxDistance x 2.1, the
/// view cone's outdoor scale, the light's x 0.5). Err: every input missing, named.
#[allow(clippy::too_many_arguments)]
fn judge(wd: &WorldData, autocalc: &AutoCalc, s: &Seer, t: &Thief, moving: bool, party: &[u16], light: Result<i32, String>, world: Option<&mut sk_sim::phys::CellWorld>, missing: Option<String>, exterior: bool) -> Result<i32, String> {
    let ps = t.state.ok_or("the player's state (its game hasn't sent pstate)")?;
    let mut miss: Vec<String> = missing.into_iter().collect();
    let sneak = npc_sneak(wd, autocalc, s.base, party).map_err(|e| miss.push(e)).unwrap_or(0.0);
    let nb = wd.actor_body(s.base, Some(s.npc));
    let pb = wd.npc_bounds.get(&PLAYER_BASE).zip(wd.race_height.get(&ps.race)).map(|(&(lo, hi, nam6), &(m, f))| (lo[2], hi[2], if ps.female { f } else { m } * nam6));
    if nb.is_none() {
        miss.push(format!("{:08X}'s bounds and race height (NB/RH)", s.base));
    }
    if pb.is_none() {
        miss.push(format!("the player's body (0x7's bounds, race {:08X}'s height)", ps.race));
    }
    let light = light.map_err(|e| miss.push(e)).unwrap_or(0);
    let Some(world) = world.filter(|_| miss.is_empty()) else {
        return Err(miss.join("; "));
    };
    let ((nlo, nhi, nscale), (plo, phi, pscale)) = (nb.unwrap(), pb.unwrap());
    let tp = Vec3::new(t.pos[0], t.pos[1], t.pos[2]);
    let sp = Vec3::new(s.pos[0], s.pos[1], s.pos[2]);
    let detb = Body { pos: sp, scale: nscale, bound_min_z: nlo, bound_max_z: nhi, sneaking: false, head_node: None, torso_node: None, character: true, is_player: false };
    let tgtb = Body { pos: tp, scale: pscale, bound_min_z: plo, bound_max_z: phi, sneaking: ps.sneaking, head_node: None, torso_node: None, character: true, is_player: true };
    let los = {
        use sk_sim::world::World as _;
        det::request_los(&detb, s.heading, &tgtb, true, 2.0 * sk_sim::dmath::PI, det::DEFAULT_EYE_HEIGHT_VR, &mut |a, b| if world.line_of_sight(a, b) { RayHit::Nothing } else { RayHit::Other }) != 0
    };
    let si = ScoreInputs {
        detector_is_player: false,
        target_is_player: true,
        detector_sneak: sneak,
        target_sneak: ps.sneak,
        target_size: 1,
        los,
        in_view: false,
        distance: 0.0,
        light,
        detector_blindness: 0,
        target_invisible: false,
        target_equipped_weight: ps.weight,
        target_moving: moving,
        target_sneaking: ps.sneaking,
        target_noise_mult: 1.0,
        target_running: ps.running,
        detector_sleeping: false,
        detector_in_combat: false,
        target_action_noise: 0,
        exterior,
        either_flying: false,
        detector_busy_in_combat: false,
        ambush: 0,
    };
    let sit = Situation { detector_pos: sp, target_pos: tp, detector_heading: s.heading, los, ignores_events: true, event: None, projectiles: [None; 4] };
    Ok(det::calculate(&sit, &si, &det::ENGINE).level)
}

/// (r893) `SK_EXTERIOR_DETECTION` (2026-12-20; default ON, `=0` off): the server judges detection outdoors too: the sky's light by its
/// clock and weather (weather.rs `exterior_sky`, sk_sim `exterior_sky`: the sun's colour and direction, the weather's ambient and
/// imagespace; docs/re/CRIME.md 1b), the sun's ray and LOS on the cell bank's collision, each player against the NPCs the streamed
/// exteriors' regions drive. Off: a pair outdoors is not judged (r890).
pub fn exterior_on() -> bool {
    std::env::var("SK_EXTERIOR_DETECTION").map_or(true, |v| v != "0")
}

/// The records detection reads outdoors (every NPC's Sneak, bounds and race height; the auto-calc data): world.txt without its
/// references, detection.txt's NS/CL/RS lines. Built once, off the tick thread.
pub struct Outdoors {
    pub wd: WorldData,
    autocalc: AutoCalc,
    /// the collision round each player's cell: (world, cell x, cell y) -> 5 x 5 cells of the bank (None: the bank lacks them)
    areas: BTreeMap<(u32, i32, i32), Option<sk_sim::phys::CellWorld>>,
    /// (r990, SK_GROUND_OFF_TICK) the live server's builds of them
    pub grounds: crate::groundbuilds::Grounds,
}

impl Outdoors {
    pub fn build(world_txt: &str, detection_txt: &str) -> Outdoors {
        let wd = WorldData::parse_with(world_txt, &BTreeSet::new(), &BTreeSet::new());
        let ix = sk_sim::ai::autocalc::Index::new(detection_txt);
        let autocalc = wd.npc_flags.iter().filter(|(_, f)| *f & 0x10 != 0).filter_map(|(&b, _)| sk_sim::ai::autocalc::parse_npc_in(&ix, b).map(|d| (b, d))).collect();
        Outdoors { wd, autocalc, areas: BTreeMap::new(), grounds: Default::default() }
    }

    /// Only the areas players stand in now stay built.
    fn keep(&mut self, keys: &BTreeSet<(u32, i32, i32)>) {
        self.areas.retain(|k, _| keys.contains(k));
    }

    /// `CalculateDetection(seer, thief)` outdoors: the sky's light at the player's eye (the sun's diffuse when its ray reaches the eye on
    /// the collision), LOS on the same collision.
    pub fn level(&mut self, bank: Option<&sk_sim::cellbank::Bank>, sky: Result<det::ExteriorSky, String>, s: &Seer, t: &Thief, moving: bool, party: &[u16]) -> Result<i32, String> {
        let eye = Vec3::new(t.pos[0], t.pos[1], t.pos[2] + EYE);
        let (wd, autocalc) = (&self.wd, &self.autocalc);
        let mut missing = None;
        if !area_ready(&mut self.areas, &mut self.grounds, t.space, t.pos) {
            return Err(BEING_BUILT.into());
        }
        let world = match area(&mut self.areas, bank, t.space, t.pos) {
            Ok(w) => Some(w),
            Err(e) => {
                missing = Some(e);
                None
            }
        };
        let (light, world) = match (sky, world) {
            (Ok(sky), Some(w)) => {
                use sk_sim::world::World as _;
                let reaches = w.line_of_sight(det::sun_ray_origin(eye, &sky), eye);
                (Ok(det::exterior_light_level(eye, &sky, reaches, &[], &det::ENGINE)), Some(w))
            }
            (Err(e), w) => (Err(e), w),
            (Ok(_), None) => (Ok(0), None),
        };
        judge(wd, autocalc, s, t, moving, party, light, world, missing, true)
    }
}

/// (r990) `Outdoors::level`'s answer while the collision round the player is built on its thread: the pair keeps its last level.
const BEING_BUILT: &str = "the collision round it is being built";

/// (r990, SK_GROUND_OFF_TICK) Is the collision round `pos` there (true too where `area` builds in place: not live)?
fn area_ready(areas: &mut BTreeMap<(u32, i32, i32), Option<sk_sim::phys::CellWorld>>, grounds: &mut crate::groundbuilds::Grounds, world: u32, pos: [f32; 3]) -> bool {
    use sk_sim::cellbank::CellKey;
    let c = CellKey::at(world, pos);
    if !grounds.live() || areas.contains_key(&(world, c.x, c.y)) {
        return true;
    }
    let keys: Vec<_> = (-2..=2).flat_map(|dx| (-2..=2).map(move |dy| CellKey::exterior(world, c.x + dx, c.y + dy))).collect();
    let Some(g) = grounds.ask("detect", &keys) else { return false };
    areas.insert((world, c.x, c.y), g.world.ok());
    true
}

/// The collision round `pos` (the bank's 5 x 5 cells round its cell, as createdfoes.rs `Sight`); kept while players stand there.
fn area<'a>(areas: &'a mut BTreeMap<(u32, i32, i32), Option<sk_sim::phys::CellWorld>>, bank: Option<&sk_sim::cellbank::Bank>, world: u32, pos: [f32; 3]) -> Result<&'a mut sk_sim::phys::CellWorld, String> {
    use sk_sim::cellbank::CellKey;
    let c = CellKey::at(world, pos);
    let key = (world, c.x, c.y);
    if !areas.contains_key(&key) {
        let bank = bank.ok_or("the cell bank (the exterior's collision)")?;
        let cells: Vec<_> = (-2..=2).flat_map(|dx| (-2..=2).map(move |dy| CellKey::exterior(world, c.x + dx, c.y + dy))).filter_map(|k| bank.get(&k)).collect();
        areas.insert(key, if cells.is_empty() { None } else { sk_sim::phys::CellWorld::from_cells(&cells).ok() });
    }
    areas.get_mut(&key).and_then(|w| w.as_mut()).ok_or_else(|| format!("the bank's collision round {world:08X} ({}, {})", c.x, c.y))
}

/// Outdoors, beyond this a pair is not asked (fSneakMaxDistance 2500 x fSneakExteriorDistanceMult 2.1 = 5250: out of range, -1000).
pub const EXTERIOR_REACH: f32 = 5250.0;

/// The server's detection levels, refreshed on its tick.
#[derive(Default)]
pub struct Watch {
    /// (NPC reference, player) -> (level, when judged)
    levels: BTreeMap<(u32, u16), (i32, f64)>,
    /// each player's place at the last refresh (moving = it changed)
    last_pos: BTreeMap<u16, [f32; 3]>,
    pub rooms: BTreeMap<u32, Room>,
    at: f64,
    pub judged: u64,
    pub unjudged: u64,
    /// the last reason a pair was not judged (logged once each)
    pub why: BTreeMap<(u32, u16), String>,
    /// (r893, SK_EXTERIOR_DETECTION) the records and collision for players outdoors (None: not built yet, or the switch off)
    pub outdoors: Option<Outdoors>,
    /// (r893) pairs judged outdoors
    pub judged_outdoors: u64,
}

/// (r893) What the tick needs for players outdoors: the sky over a player (`sky`: the server's clock and weather; Err when it has none,
/// e.g. an interior's space) and the cell bank's collision.
pub struct Sky<'a> {
    pub sky: &'a dyn Fn(&Thief) -> Result<det::ExteriorSky, String>,
    pub bank: Option<&'a sk_sim::cellbank::Bank>,
}

impl Watch {
    /// One refresh (every `REFRESH` s; `force` for a test): every player in a built room against every NPC `seers` places in it.
    /// Returns the new "not judged" reasons (to log).
    pub fn tick(&mut self, now: f64, thieves: &[Thief], seers: &[Seer], force: bool) -> Vec<String> {
        self.tick_with(now, thieves, seers, force, None)
    }

    /// As `tick`, and (r893) a player outside every built room, in a space the sky lights (`out`), against the NPCs `seers` has
    /// within EXTERIOR_REACH of it in its space (the streamed exteriors' regions' NPCs where they are now).
    pub fn tick_with(&mut self, now: f64, thieves: &[Thief], seers: &[Seer], force: bool, out: Option<&Sky>) -> Vec<String> {
        if !force && now - self.at < REFRESH {
            return Vec::new();
        }
        self.at = now;
        let party: Vec<u16> = thieves.iter().filter_map(|t| t.state.map(|s| s.level)).collect();
        let mut log = Vec::new();
        for t in thieves {
            let moving = self.last_pos.get(&t.conn).is_some_and(|p| *p != t.pos);
            self.last_pos.insert(t.conn, t.pos);
            if !self.rooms.contains_key(&t.space) {
                let mut taken = self.outdoors.take();
                if let (Some(o), Some(sky)) = (taken.as_mut(), out) {
                    let lit = (sky.sky)(t);
                    if lit.is_err() && seers.iter().all(|s| s.space != t.space) {
                        self.outdoors = taken;
                        continue; // (an interior without a room, nobody there)
                    }
                    let d2 = |a: [f32; 3]| (a[0] - t.pos[0]).powi(2) + (a[1] - t.pos[1]).powi(2) + (a[2] - t.pos[2]).powi(2);
                    for s in seers.iter().filter(|s| s.space == t.space && d2(s.pos) < EXTERIOR_REACH * EXTERIOR_REACH) {
                        let r = o.level(sky.bank, lit.clone(), s, t, moving, &party);
                        if r.as_ref().is_err_and(|e| e == BEING_BUILT) {
                            continue; // (r990: its last level stands, as long as MAX_AGE lets it)
                        }
                        if r.is_ok() {
                            self.judged_outdoors += 1;
                        }
                        self.record(now, s.npc, t.conn, r, &mut log);
                    }
                }
                self.outdoors = taken;
                continue;
            }
            let room = self.rooms.get_mut(&t.space).expect("checked");
            // (r948, 12-22, SK_READY_OFF_TICK) the light at the player's eye worked out once for all who look at it, not once each: every
            // light of the cell and a ray from each shadow light was 2.0-2.8 s of one tick, every second, in Bleak Falls Barrow (the
            // game PC, 3 players)
            let mut light: Option<Result<i32, String>> = None;
            for s in seers.iter().filter(|s| s.space == t.space) {
                let lit = if sk_sim::nav::store::ready_off_tick_on() { light.get_or_insert_with(|| room.light_on(t)).clone() } else { room.light_on(t) };
                match room.level_in(s, t, moving, &party, lit) {
                    Ok(l) => {
                        self.judged += 1;
                        self.levels.insert((s.npc, t.conn), (l, now));
                    }
                    Err(e) => {
                        self.unjudged += 1;
                        self.levels.remove(&(s.npc, t.conn));
                        if self.why.get(&(s.npc, t.conn)) != Some(&e) {
                            log.push(format!("detection: {:08X} of #{}: not judged ({e})", s.npc, t.conn));
                            self.why.insert((s.npc, t.conn), e);
                        }
                    }
                }
            }
        }
        if let Some(o) = self.outdoors.as_mut() {
            let keys = thieves.iter().filter(|t| !self.rooms.contains_key(&t.space)).map(|t| {
                let c = sk_sim::cellbank::CellKey::at(t.space, t.pos);
                (t.space, c.x, c.y)
            });
            o.keep(&keys.collect());
        }
        log
    }

    fn record(&mut self, now: f64, npc: u32, conn: u16, r: Result<i32, String>, log: &mut Vec<String>) {
        match r {
            Ok(l) => {
                self.judged += 1;
                self.levels.insert((npc, conn), (l, now));
            }
            Err(e) => {
                self.unjudged += 1;
                self.levels.remove(&(npc, conn));
                if self.why.get(&(npc, conn)) != Some(&e) {
                    log.push(format!("detection: {npc:08X} of #{conn}: not judged ({e})"));
                    self.why.insert((npc, conn), e);
                }
            }
        }
    }

    /// `RequestDetectionLevel(npc, player, 3)`: the server's level when it judged the pair within `MAX_AGE`; None: not judged.
    pub fn level_of(&self, npc: u32, conn: u16, now: f64) -> Option<i32> {
        self.levels.get(&(npc, conn)).filter(|(_, at)| now - at <= MAX_AGE).map(|(l, _)| *l)
    }

    /// A player left: its levels go.
    pub fn forget(&mut self, conn: u16) {
        self.levels.retain(|(_, c), _| *c != conn);
        self.last_pos.remove(&conn);
    }
}

/// The server's live detection: the watch, the rooms being built off the tick thread, the players' reported state.
#[derive(Default)]
pub struct Live {
    pub watch: Watch,
    building: BTreeMap<u32, std::thread::JoinHandle<Room>>,
    tried: BTreeSet<u32>,
    /// (r1167) when a player was last in each room's space
    last_in: BTreeMap<u32, f64>,
    pub pstates: BTreeMap<u16, PState>,
    /// (r893) the outdoor records being read off the tick thread (once)
    outdoors: Option<std::thread::JoinHandle<Outdoors>>,
    outdoors_tried: bool,
    /// (r990, SK_GROUND_OFF_TICK) the bank the outdoor collision is built from on threads (None: in place)
    pub ground_bank: Option<std::sync::Arc<sk_sim::cellbank::Bank>>,
}

/// (r1167) Seconds a room is kept with no player in it: a party that goes out and in again finds it.
pub const ROOM_KEPT: f64 = 120.0;

impl Live {
    /// (r1167, createdfoes.rs `SK_PLACES_LET_GO`) The rooms nobody has been in for `ROOM_KEPT` go; the next player in one has it built again,
    /// off the tick thread, as the first did. `spaces`: where the players are.
    pub fn let_go(&mut self, now: f64, spaces: &BTreeSet<u32>) -> Vec<String> {
        for &s in spaces {
            self.last_in.insert(s, now);
        }
        let gone: Vec<u32> = self.watch.rooms.keys().copied().filter(|r| now - *self.last_in.entry(*r).or_insert(now) > ROOM_KEPT).collect();
        let mut log = Vec::new();
        for c in gone {
            if let Some(room) = self.watch.rooms.remove(&c) {
                crate::interiors::free_off_tick(room);
            }
            self.tried.remove(&c);
            log.push(format!("detection: room {c:08X}: nobody in it for {ROOM_KEPT:.0} s: let go ({} held)", self.watch.rooms.len()));
        }
        self.last_in.retain(|s, t| self.watch.rooms.contains_key(s) || now - *t <= ROOM_KEPT);
        log
    }

    /// A player is in `space`: build its room when the catalogue has the interior's collision export (an exterior's worldspace has
    /// none: not judged there, CRIME.md 4). Once per space.
    pub fn want(&mut self, space: u32) {
        if space == 0 || !self.tried.insert(space) {
            return;
        }
        let Some(wt) = crate::simhost::find_catalog("world.txt") else { return };
        let Some(dir) = wt.parent().map(|d| d.to_path_buf()) else { return };
        let col = crate::catalog_extra::file(&dir, &format!("i-{space:08X}-col.npz"));
        // (r922, SK_INTERIOR_BANK_WALLS) no export: the room's line of sight is the cell bank's cell, where the bank has it. Before,
        // a catalogue without the npz (every host's: prepare_data.py does not make it) had no room at all: no one judged indoors.
        // (r959, SK_INTERIOR_BANK_FIRST) nor where the export has walls the game starts without: judged on the build's thread
        let first = crate::interiors::bank_first_on();
        let bank = ((!col.exists() || first) && crate::interiors::bank_walls_on())
            .then(|| sk_sim::cellbank::find_bank().map(|d| sk_sim::cellbank::Bank::path_of(&d, &sk_sim::cellbank::CellKey::interior(space))).filter(|p| p.is_file()))
            .flatten();
        if !col.exists() && bank.is_none() {
            return;
        }
        let dt = crate::simhost::find_catalog("detection.txt");
        self.building.insert(
            space,
            std::thread::spawn(move || {
                let w = std::fs::read_to_string(&wt).unwrap_or_default();
                let d = dt.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
                match bank.filter(|_| !col.exists() || crate::interiors::export_has_absent_walls(&col)) {
                    Some(b) => Room::build(space, &w, &d, None).with_bank_cell(&b),
                    None => Room::build(space, &w, &d, Some(&col)),
                }
            }),
        );
    }

    /// (r893, SK_EXTERIOR_DETECTION) A player is in `space`, a worldspace with a sky (weather.rs): read the outdoor records once, off
    /// the tick thread.
    pub fn want_outdoors(&mut self, space: u32) {
        if self.outdoors_tried || !exterior_on() || !crate::weather::data().has_sky(space) {
            return;
        }
        self.outdoors_tried = true;
        let (Some(wt), dt) = (crate::simhost::find_catalog("world.txt"), crate::simhost::find_catalog("detection.txt")) else { return };
        self.outdoors = Some(std::thread::spawn(move || {
            let w = std::fs::read_to_string(&wt).unwrap_or_default();
            let d = dt.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
            Outdoors::build(&w, &d)
        }));
    }

    /// The finished builds become rooms; their notes.
    pub fn collect(&mut self) -> Vec<String> {
        // (r914) a background build's end is an outside reading: through the journal, as interiors.rs' builds, so a replay takes a
        // room and the outdoor records in the pass the record did (tests/one_clock.rs)
        let done: Vec<u32> = self.building.iter().filter(|(c, j)| crate::journal::ready(&format!("detect-room-{c:08X}"), || j.is_finished())).map(|(&c, _)| c).collect();
        let mut log = Vec::new();
        if self.outdoors.as_ref().is_some_and(|j| crate::journal::ready("detect-outdoors", || j.is_finished())) {
            match self.outdoors.take().map(|j| j.join()) {
                Some(Ok(mut o)) => {
                    o.grounds.go_live(self.ground_bank.clone());
                    log.push(format!("detection: outdoors: {} NPC records, {} auto-calculated (SK_EXTERIOR_DETECTION)", o.wd.npc_flags.len(), o.autocalc.len()));
                    self.watch.outdoors = Some(o);
                }
                _ => log.push("detection: outdoors: the records' read failed: not judged outdoors".into()),
            }
        }
        for c in done {
            match self.building.remove(&c).map(|j| j.join()) {
                Some(Ok(r)) => {
                    log.push(format!("detection: room {c:08X} built: {} actors placed{}{}", r.placed_actors().len(), if r.notes.is_empty() { "" } else { "; " }, r.notes.join("; ")));
                    self.watch.rooms.insert(c, r);
                }
                _ => log.push(format!("detection: room {c:08X}: its build failed: not judged there")),
            }
        }
        log
    }

    /// The NPCs placed in the rooms players are in, where the server has them now (`place`: the story model's place; an NPC it has
    /// elsewhere is not in the room). The heading is the placed one (the server's puppet pose).
    pub fn seers(&self, spaces: &BTreeSet<u32>, place: impl Fn(u32) -> Option<(u32, [f32; 3])>) -> Vec<Seer> {
        let mut out = Vec::new();
        for (&cell, room) in self.watch.rooms.iter().filter(|(c, _)| spaces.contains(c)) {
            for (npc, base, pos, heading) in room.placed_actors() {
                let (space, pos) = place(npc).unwrap_or((cell, pos));
                if space == cell {
                    out.push(Seer { npc, base, space, pos, heading });
                }
            }
        }
        out
    }
}

/// (r893) `SK_SNEAK_NO_STANDIN` (2026-12-20; default ON, `=0` off): a blow whose target the server has not judged (no level within
/// priority 3's age) is not a sneak attack; `=0` brings back r887's stand-in ("sneaking and the foe not fighting them") for such a pair.
/// Either way the pair is counted (main.rs `damage:` line, "not judged").
pub fn no_standin() -> bool {
    std::env::var("SK_SNEAK_NO_STANDIN").map_or(true, |v| v != "0")
}

/// (r890) A player's blow is a sneak attack (COMBAT.md 5: `RequestDetectionLevel(target, player, 3) < 1`) by the server's level.
/// `level` None (the pair not judged): no sneak attack, counted by the caller: the server never takes the game's word for it.
pub fn unseen(level: Option<i32>) -> bool {
    level.is_some_and(|l| l < 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRADER: u32 = 0x0001_33C9;
    const LUCAN: u32 = 0x0001_3487;
    const LUCAN_BASE: u32 = 0x0001_347A;

    #[test]
    fn pstate_parses_the_games_format() {
        assert_eq!(PState::parse("1 0 15 12.5 3 00013746 0"), Some(PState { sneaking: true, running: false, sneak: 15.0, weight: 12.5, level: 3, race: 0x13746, female: false }));
        assert_eq!(PState::parse("1 0 nan 0 3 00013746 0"), None);
        assert_eq!(PState::parse("1 0"), None);
        assert!(!unseen(None) && unseen(Some(0)) && unseen(Some(-1000)) && !unseen(Some(1)));
    }

    /// (r890) On the real export: Riverwood Trader (CRIME.md 2), Lucan behind his counter. A player walking in front of him in the
    /// shop's light is detected; the same player sneaking at the back of the shop, behind him, is not. Every input from data.
    pub(crate) fn trader_room() -> Option<Room> {
        let wt = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let dt = crate::simhost::find_catalog("detection.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let dir = crate::simhost::find_catalog("world.txt")?.parent()?.to_path_buf();
        let col = crate::catalog_extra::file(&dir, &format!("i-{TRADER:08X}-col.npz"));
        Some(Room::build(TRADER, &wt, &dt, Some(&col)))
    }

    /// (r893, SK_EXTERIOR_DETECTION) Outdoors on the real export: Hadvar at his placed spot in Helgen (0002BFA2, base 0002BF9F, Tamriel),
    /// the sky by the server's weather data at noon and at midnight, LOS and the sun's ray on the cell bank's collision. A player walking
    /// in front of him at noon is detected; the same player sneaking far behind him at midnight is not; the night's light is below the
    /// day's. Every input from data (none named missing).
    #[test]
    fn hadvar_outdoors_by_the_suns_light_on_the_real_export() {
        let (Some(wt), Some(dt), Some(bank)) = (
            crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()),
            crate::simhost::find_catalog("detection.txt").and_then(|p| std::fs::read_to_string(p).ok()),
            sk_sim::cellbank::find_bank().and_then(|d| sk_sim::cellbank::Bank::open(&d, 64).ok()),
        ) else {
            crate::proofinputs::not_checked("no catalogue world.txt / detection.txt or cell bank for Helgen");
            return;
        };
        let mut o = Outdoors::build(&wt, &dt);
        let (hadvar, pos, heading) = (0x0002_BFA2, [20044.3, -79478.8, 8473.9], 0.49_f32);
        let seer = Seer { npc: hadvar, base: 0x0002_BF9F, space: 0x3C, pos, heading };
        let ps = PState { sneaking: false, running: false, sneak: 15.0, weight: 10.0, level: 1, race: 0x13746, female: false };
        let (sx, cx) = (sk_sim::dmath::sin(heading), sk_sim::dmath::cos(heading));
        let front = Thief { conn: 1, space: 0x3C, pos: [pos[0] + 300.0 * sx, pos[1] + 300.0 * cx, pos[2]], state: Some(ps) };
        let behind = Thief { conn: 2, pos: [pos[0] - 3000.0 * sx, pos[1] - 3000.0 * cx, pos[2]], state: Some(PState { sneaking: true, ..ps }), ..front };
        let d = crate::weather::data();
        let noon = d.exterior_sky(0x3C, pos[0], pos[1], 24.0 * 40.0 + 12.0, None).expect("the sky's data");
        let night = d.exterior_sky(0x3C, pos[0], pos[1], 24.0 * 40.0, None).expect("the sky's data");
        let seen = o.level(Some(&bank), Ok(noon), &seer, &front, true, &[1]).expect("every input known");
        let hidden = o.level(Some(&bank), Ok(night), &seer, &behind, false, &[1]).expect("every input known");
        let eye = Vec3::new(front.pos[0], front.pos[1], front.pos[2] + EYE);
        let w = area(&mut o.areas, Some(&bank), 0x3C, front.pos).expect("the bank has Helgen");
        let reaches = {
            use sk_sim::world::World as _;
            (w.line_of_sight(det::sun_ray_origin(eye, &noon), eye), w.line_of_sight(det::sun_ray_origin(eye, &night), eye))
        };
        let (ld, ln) = (det::exterior_light_level(eye, &noon, reaches.0, &[], &det::ENGINE), det::exterior_light_level(eye, &night, reaches.1, &[], &det::ENGINE));
        println!("Hadvar: in front at noon {seen}, sneaking behind at midnight {hidden}; light noon {ld} (sun reaches {}), midnight {ln} (reaches {})", reaches.0, reaches.1);
        assert!(seen > 0, "walking in front of him at noon: detected ({seen})");
        assert!(hidden < 1, "sneaking far behind him at midnight: hidden ({hidden})");
        assert!(ld > ln, "noon's light above midnight's ({ld} {ln})");
        // the watch judges the pair outdoors with the sky given, and names the sky when it has none
        let mut wch = Watch { outdoors: Some(o), ..Default::default() };
        let sky = move |_: &Thief| Ok(noon);
        let log = wch.tick_with(5.0, &[front], &[seer], true, Some(&Sky { sky: &sky, bank: Some(&bank) }));
        assert!(log.is_empty() && wch.level_of(hadvar, 1, 5.5).is_some_and(|l| l > 0) && wch.judged_outdoors == 1, "{log:?}");
        let none = |_: &Thief| Err("the world clock (not seeded yet)".to_string());
        let log = wch.tick_with(10.0, &[front], &[seer], true, Some(&Sky { sky: &none, bank: Some(&bank) }));
        assert!(log.iter().any(|l| l.contains("world clock")) && wch.level_of(hadvar, 1, 10.0).is_none(), "{log:?}");
    }

    #[test]
    fn lucan_sees_a_walker_in_front_and_not_a_sneaker_behind_on_the_real_export() {
        let Some(mut room) = trader_room() else {
            crate::proofinputs::not_checked("no catalogue world.txt / detection.txt for Riverwood Trader");
            return;
        };
        let lucan = room.placed_actors().into_iter().find(|a| a.0 == LUCAN).expect("Lucan is placed in Riverwood Trader");
        assert_eq!(lucan.1, LUCAN_BASE);
        let seer = Seer { npc: LUCAN, base: LUCAN_BASE, space: TRADER, pos: lucan.2, heading: lucan.3, };
        let ps = PState { sneaking: false, running: false, sneak: 15.0, weight: 10.0, level: 1, race: 0x13746, female: false };
        // in front of him (his heading's bearing: x = sin, y = cos), 150 units
        let (sx, cx) = (sk_sim::dmath::sin(lucan.3), sk_sim::dmath::cos(lucan.3));
        let front = Thief { conn: 1, space: TRADER, pos: [lucan.2[0] + 150.0 * sx, lucan.2[1] + 150.0 * cx, lucan.2[2]], state: Some(ps) };
        let seen = room.level(&seer, &front, false, &[1]).expect("every input known");
        println!("room notes: {:?}; Lucan's Sneak {:?}; in front, walking: level {seen}", room.notes, room.npc_sneak(LUCAN_BASE, &[1]));
        assert!(seen > 0, "walking in front of Lucan: detected ({seen})");
        // behind him, far, sneaking with the shop's Sneak 15 player
        let behind = Thief { pos: [lucan.2[0] - 700.0 * sx, lucan.2[1] - 700.0 * cx, lucan.2[2]], state: Some(PState { sneaking: true, ..ps }), ..front };
        let hidden = room.level(&seer, &behind, false, &[1]).expect("every input known");
        println!("behind, sneaking, 700 away: level {hidden}");
        assert!(hidden < 1, "sneaking behind him, far: hidden ({hidden})");
        // the Watch keeps and ages them
        let mut w = Watch::default();
        w.rooms.insert(TRADER, room);
        assert!(w.tick(10.0, &[front, Thief { conn: 2, ..behind }], &[seer], true).is_empty());
        assert!(w.level_of(LUCAN, 1, 10.5).is_some_and(|l| l > 0) && w.level_of(LUCAN, 2, 10.5).is_some_and(|l| l < 1));
        assert_eq!(w.level_of(LUCAN, 1, 12.5), None, "older than priority 3's 2 s: not an answer");
        // no pstate: not judged, named
        let log = w.tick(20.0, &[Thief { state: None, ..front }], &[seer], true);
        assert!(log.iter().any(|l| l.contains("pstate")) && w.level_of(LUCAN, 1, 20.0).is_none(), "{log:?}");
    }
}
