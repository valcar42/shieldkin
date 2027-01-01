//! The NPC combat runtime: the server's side of an NPC in a fight. Every AI tick it runs the decompiled pieces in ai/
//! (the melee and block behaviour trees and their chances, the attack pick, `attack_can_start`; docs/re/AI.md 12,
//! COMBAT.md 7) against the sim's state and returns the inputs a player's game would send for that body: `Move`,
//! `Attack`, `Block`. The host stamps them as server inputs (client SERVER) for the tick `effect_tick` names (the reaction
//! lead ahead, `set_lead`; round 451) and relays them at once, so every game applies
//! them and every sim resolves the same hits (combat.rs). Games never run this.
//!
//! Its own state (the target, the trees' clocks, each attack's last use) is the server's, like the brain's sandbox
//! state; `hash()` digests it for the server's replay checks.
//!
//! NOT decompiled, marked rather than guessed beyond the minimum a fight needs:
//! - how a fight starts: `engage` (the host's StartCombat, or the assault response below) and target selection
//!   (ai::combat::select exists; the group bookkeeping that feeds it is not wired: one target, kept until it dies);
//! - the assault response: an NPC with a loadout that is hit engages whoever hit it (the alarm's aggression and
//!   confidence rules, fleeing and yielding are not ported);
//! - combat movement: the close-movement tree is ported (ai::closemove, docs/re/AI.md 20: Advance with the approach
//!   speed controller, the target-location sectors, Reposition, Fallback, Circle, Backoff, the MOVT speeds and turning);
//!   NOT ported: Surround, Circle Distant, Fallback To Ranged (needs ranged items), flanking and the combat path's own
//!   navmesh location search (CombatTargetLocationSearch: the sector is taken where the actor stands or arrives);
//!   an archer runs the ranged movement tree (ai::rangedmove, docs/re/AI.md 20c: Maintain Optimal Range, Strafe, Circle);
//!   NOT ported there: Use Cover, Find Attack Location, and a caster's ranged movement (casters stand and face);
//! - the special attack (SpecialAttack passes its chance node, then idles: its behaviour is not decompiled);
//! - the attacks' animation data (movement, strike point: the HKX annotations are not exported): `attack_can_start`
//!   gets move_dist -1 (the engine's own "unknown, use the speed" branch) and the attacker's position as the strike
//!   point; magic and ranged attacks (the casters' choice is not decompiled: ai::magic).
use super::assault;
use super::closemove::{self as cm, Location, MoveType, Sectors};
use super::rangedmove as rm;
use super::combat::{self as cai, AttackMove, AttackOption, AttackSituation, AttackStartState, AttackWorld, BashTarget, BlockAttackInputs, BlockChoice, GuardInputs, MeleeChoice};
use crate::combat::{self, Kind, Stats};
use crate::dmath;
use crate::features::combat::{ev, op};
use crate::input::{Event, InputKind};
use crate::nav::sknav::NavData;
use crate::rng::Rolls;
use crate::sim::{AI_EVERY, TICK_HZ};
use crate::state::{flag, EntityId, State, Tick, Vec3};
use crate::world::World;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// The runtime's own random stream (never the sim's counters).
pub const FIGHT_STREAM: u32 = crate::rng::stream::FIGHT;
/// The trees' idle node (Attack Idle, Block Idle): a chance node is rolled about this often.
pub const IDLE: f32 = cai::IDLE_TIME;
/// fCombatAnticipateTime.
pub const ANTICIPATE: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guard {
    /// Block Attack: held until CheckStopBlocking or its time
    Attack,
    /// Block: the guard, held for its time
    Guard,
}

#[derive(Clone, Debug, PartialEq)]
struct Fight {
    target: EntityId,
    next_melee: f32,
    next_block: f32,
    guard: Option<(Guard, f32)>,
    /// each attack kind's last use (seconds)
    used: [f32; 4],
    /// the close-movement tree's running behaviour (ai::closemove)
    moving: Moving,
    /// the ranged and magic trees' clocks, and the drawn bow's hold (until when)
    next_ranged: f32,
    hold_until: Option<f32>,
    /// the combat state the flee rules read (ai::assault): None without AI data (an actor that never flees)
    state: Option<assault::CombatState>,
    /// (r489, `Runtime::clear_advance`) since when the line from this actor to its target (eye +100 to +100, the attack's clear test)
    /// has been blocked while it stood within the advance radius; None while clear or not in range
    blocked_since: Option<f32>,
    /// (r1125, `npc_swing`) its last attack's clip holds it until then (seconds); 0: nothing does
    swing_end: f32,
}

/// (r489) STAND-IN, not the engine's rule: how long an actor within the advance radius may have no clear line to its target before it
/// is not counted as arrived (`Runtime::clear_advance`), seconds (fCombatAdvancePathRetryTime's 1 s, borrowed).
pub const CLEAR_ADVANCE_WAIT: f32 = 1.0;

/// The close-movement behaviour running (CombatBehaviorTreeCloseMovement; ai::closemove).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Moving {
    /// the selector runs again from this time (the idle node, or a behaviour that ended)
    Idle { until: f32 },
    /// Advance (and Reposition's fallback): path toward the target to within R; the speed controller's next update
    Advance { r1: f32, r2: f32, speed: f32, next_speed: f32, slowing: bool },
    /// Circle, Fallback, Backoff: a straight path to `dest` at speed type 1 in `dir`, facing the target; Fallback then
    /// waits `wait` once there
    To { dest: Vec3, dir: cm::Dir, wait: f32, arrived_at: Option<f32> },
    /// the ranged tree's Maintain Optimal Range (ai::rangedmove): a straight path to `dest` at speed type 1 in `dir`,
    /// its line checked from `next_check` (0.5 s after it starts, then every 0.1 s)
    Maintain { dest: Vec3, dir: cm::Dir, next_check: f32 },
}

impl Default for Moving {
    fn default() -> Moving {
        Moving::Idle { until: 0.0 }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Runtime {
    seed: u64,
    fights: BTreeMap<EntityId, Fight>,
    /// the target locations: each attacker's sector around its target (CombatTargetLocation)
    sectors: Sectors,
    /// when each actor was last damaged (seconds): the advance radii read it
    damaged: BTreeMap<EntityId, f32>,
    /// the NPCs' path objects when the navmesh is loaded
    movers: BTreeMap<EntityId, crate::nav::mover::Mover>,
    /// the actors' AI data and factions (assault.txt), when loaded: the assault, help and flee rules read them
    assault: Option<std::sync::Arc<assault::Catalog>>,
    assault_settings: assault::Settings,
    /// each victim's recent hits by a friend (ExtraFriendHits)
    friend_hits: BTreeMap<EntityId, assault::FriendHits>,
    /// the NPCs the server's AI drives in combat (the host enlists those with a loadout)
    enlisted: std::collections::BTreeSet<EntityId>,
    /// each placed NPC's base (reference form -> NPC_ form): the assault catalog's AI data and factions are the base's
    bases: BTreeMap<u32, u32>,
    /// the fighters that fly (a dragon): their strike point needs no navmesh (`flyer`)
    flyers: std::collections::BTreeSet<EntityId>,
    /// (r936) those of them in the air now (the server's air fight, airfight.rs): only their facing is this runtime's
    aloft: std::collections::BTreeSet<EntityId>,
    /// (round 451) the reaction lead, ticks: the host stamps every decision this many ticks after the AI tick it was made on
    /// (`set_lead`; 0: the next tick, as before)
    lead: Tick,
    /// (round 451) an NPC whose action (a guard, an attack, a bash, a cast) is decided and not yet in the sim: until that tick it
    /// only moves, so it never decides against a state its own decision is about to change (an attack sent while its guard
    /// is still coming up would be a bash; a guard lowered twice)
    committed: BTreeMap<EntityId, Tick>,
    /// (r489, `set_clear_advance`; off by default: the engine's tree) STAND-IN. An actor within the advance radius R whose line to its
    /// target (the attack-start check's clear test: eye +100 to +100 through the sight layer) has been blocked for CLEAR_ADVANCE_WAIT
    /// is not arrived: it Advances on along the navmesh path until the line is clear. docs/re/AI.md 20: CheckShouldStop (0x1408013E0)
    /// reads no line, and what the engine's combat path does at a corner it cannot strike round (the path's own arrival, the
    /// CombatTargetLocationSearch goal policy) is not decompiled; the engine's attack-start check alone (13.2, its pick ray) is what
    /// refuses the swing. Without this, an actor in reach round a wall corner stands forever (r489 leg 00k: FE000001 168 from the host
    /// round the wall 00090A07 past Helgen keep's gate).
    clear_advance: bool,
    /// (r775, `set_path_probe`; off by default) the combat paths get the arena's collision as their close-point probe (World::probe): a
    /// start or goal off the navmesh is the engine's close-point search (FUN_14114FF60 / FUN_141150170 -> FUN_141150480, ported as
    /// nav::probe and already given to the Travel procedure's paths, simhost's `travel_tick`), not a failed path. Off: `waypoint`
    /// asks with no probe, so no path from or to a point off the navmesh, and the actor steers the straight line instead
    /// (section-00-mq101-460-470 on 441: 0004D368 walked it into a ledge's lip 16 off the navmesh, 99 above the party, and stood 4 min:
    /// no path from there, no strike point on the navmesh, no attack).
    path_probe: bool,
}

/// AttackWorld over the sim: the cell's collision for the eye-line check, the navmesh (when loaded) for the strike
/// point and the move, the bodies' velocities for the predictions.
pub struct SimAttackWorld<'a> {
    pub state: &'a State,
    pub world: RefCell<&'a mut dyn World>,
    pub nav: Option<&'a NavData>,
    /// the navmesh space (cell form, or the worldspace's persistent cell) the fight is in
    pub space: u32,
    pub attacker: EntityId,
    pub target: EntityId,
}

fn arr(v: Vec3) -> [f32; 3] {
    [v.x, v.y, v.z]
}
fn v3(a: [f32; 3]) -> Vec3 {
    Vec3::new(a[0], a[1], a[2])
}

impl SimAttackWorld<'_> {
    fn on_mesh(&self, p: [f32; 3]) -> bool {
        match self.nav {
            None => true,
            Some(n) => {
                let c = crate::nav::route::candidates(n, self.space, p);
                c.is_empty() || crate::nav::path::resolve(&n.set, &c, p).is_some()
            }
        }
    }
    fn predict(&self, id: EntityId, t: f32) -> [f32; 3] {
        self.state.entities.get(&id).map_or([0.0; 3], |e| arr(e.pos.add(e.vel.scale(t))))
    }
}

impl AttackWorld for SimAttackWorld<'_> {
    fn strike_point_ok(&self, p: [f32; 3]) -> bool {
        self.on_mesh(p)
    }
    /// Both ends on the navmesh (the engine asks its mover; the sim's mover is not consulted here).
    fn nav_ok(&self, from: [f32; 3], to: [f32; 3], _speed: f32, _distance: f32) -> bool {
        self.on_mesh(from) && self.on_mesh(to)
    }
    fn predict_attacker(&self, t: f32) -> [f32; 3] {
        self.predict(self.attacker, t)
    }
    fn predict_target(&self, t: f32) -> [f32; 3] {
        self.predict(self.target, t)
    }
    fn clear(&self, from: [f32; 3], to: [f32; 3]) -> bool {
        let eye = Vec3::new(0.0, 0.0, 100.0);
        self.world.borrow_mut().line_of_sight(v3(from).add(eye), v3(to).add(eye))
    }
}

const DEG_: f32 = 0.017_453_292;

/// CombatController::CheckStraightPath (0x14050FF30) as the movement behaviours ask it: at least `min` to go, then the
/// actor's straight-path test (0x1407E84A0 -> 0x1407E8970), which is a test ON THE NAVMESH, not a line through the world's
/// collision: from the actor's navmesh location, three rays are cast across the navmesh toward the destination pushed on by
/// the actor's radius, one down the middle and one at the side offset to each side; each must get at least radius + `min`
/// along (2D), and the destination is pulled back to `radius` short of where the shortest one stopped (a ray that reaches
/// its end does not limit it). No navmesh location under the actor: the test passes (0x1407E8970 returns 1 when it finds
/// none). Returns the destination to go to (pulled back or not), or None.
///
/// (Before 11-18 the port asked a clear line at knee height through the collision and the whole way: out on hills that
/// line is in the ground, so the grudge-ambush archer never took Maintain Optimal Range and stood while the party walked
/// off (batch-1118-0922): the engine's test is the navmesh's.) No navmesh at all (--no-fight-nav, or no all.sknav on the
/// machine: fights.rs `Data::nav`) is the engine's no-location case: it passes. Not ported: 0x1407E84A0's sweep of the other actors moving into
/// the line (one that does clips or fails it), and the side offset's own multiplier (DAT_1415ADFE0, unread: the pathing
/// straight-line check's 0.9 of the radius, nav::ray, is used).
/// The race flags a humanoid fighter's path requests carry (RACE DATA: Swims 0x40, Walks 0x100; nav::cost::Req::for_actor turns
/// them into the request's flag bits 5 and 4). Without Walks the request's side walker keeps to water triangles only (ray.rs
/// `Rules::from_req`: bit 4 clear = only 0x200), so every straight path on land stopped at its first edge.
pub const HUMANOID_RACE_FLAGS: u32 = 0x140;

pub(crate) fn straight_path(_world: &mut dyn World, nav: Option<&NavData>, space: u32, from: Vec3, dest: Vec3, min: f32, radius: f32) -> Option<Vec3> {
    let d = dest.sub(from);
    let d2 = d.x * d.x + d.y * d.y;
    if d2 < min * min {
        return None;
    }
    let Some(n) = nav else { return Some(dest) };
    let c = crate::nav::route::candidates(n, space, arr(from));
    let Some(start) = crate::nav::path::resolve(&n.set, &c, arr(from)) else { return Some(dest) };
    let l = dmath::sqrt(d2);
    let (ux, uy) = if l <= 1e-3 { (0.0, 0.0) } else { (d.x / l, d.y / l) };
    let end = [dest.x + ux * radius, dest.y + uy * radius, dest.z];
    let req = crate::nav::cost::Req::for_actor([-22.0, -14.0, 0.0], [22.0, 14.0, 128.0], 1.0, HUMANOID_RACE_FLAGS);
    let rules = crate::nav::ray::Rules::from_req(&req, false);
    let at0 = crate::nav::ray::At { mesh: start.mesh, tri: start.tri, entered: u32::MAX, pos: arr(from) };
    let side = radius * 0.9;
    // (the side offset: the right-hand perpendicular of the 2D direction, as dir x Z)
    let (px, py) = (uy * side, -ux * side);
    let need = (radius + min) * (radius + min);
    let mut shortest = f32::INFINITY;
    for k in [0.0f32, 1.0, -1.0] {
        let s0 = [from.x + px * k, from.y + py * k, from.z];
        let e0 = [end[0] + px * k, end[1] + py * k, end[2]];
        let first = if k == 0.0 { Ok(at0) } else { crate::nav::ray::walk(&n.set, at0, s0, &rules) };
        let reach = match first {
            Err(_) => 0.0,
            Ok(a) => match crate::nav::ray::walk(&n.set, a, e0, &rules) {
                Ok(_) => f32::INFINITY,
                Err(stop) => (stop.pos[0] - s0[0]) * (stop.pos[0] - s0[0]) + (stop.pos[1] - s0[1]) * (stop.pos[1] - s0[1]),
            },
        };
        if reach < need {
            return None;
        }
        shortest = shortest.min(reach);
    }
    if shortest.is_finite() {
        let go = dmath::sqrt(shortest) - radius;
        let f = (go / l).clamp(0.0, 1.0);
        return Some(Vec3::new(from.x + ux * go, from.y + uy * go, from.z + d.z * f));
    }
    Some(dest)
}

fn stats(state: &State, id: EntityId) -> Stats {
    state.ext.combat.fighters.get(&id).map_or(Stats::unarmed_nord(), |f| f.stats)
}

impl Runtime {
    pub fn new(seed: u64) -> Runtime {
        Runtime { seed, assault_settings: assault::Settings::ENGINE, ..Default::default() }
    }

    /// The actors' AI data and factions (assault.txt: ai::assault::Catalog): with it, a hit runs the engine's assault
    /// response (friend hits, the alarm and who helps) and a fighter flees by its confidence; without it, an enlisted NPC
    /// that is hit engages its attacker and never flees.
    pub fn with_assault(mut self, cat: std::sync::Arc<assault::Catalog>) -> Runtime {
        self.assault_settings = assault::Settings::from_catalog(&cat);
        self.assault = Some(cat);
        self
    }

    /// The placed NPCs' bases (reference form -> NPC_ form): an entity's form is its reference, and the assault
    /// catalog's AI data and factions are keyed by the base (without it every NPC reads the defaults: confidence 0, so
    /// it flees).
    pub fn with_bases(mut self, bases: BTreeMap<u32, u32>) -> Runtime {
        self.bases = bases;
        self
    }

    /// `npc` flies (a dragon, server rule: the server's fights have no flight model): its melee's strike point and move are not held
    /// to the navmesh (SimAttackWorld's `on_mesh` passes), as a flyer's attack is not. stall-mq104-70-kill (batch-1125-2132): the party
    /// stood at the Western Watchtower's foot off the navmesh, and Mirmulnir, 150 from Freya, never struck: every strike point was off
    /// the mesh. A walker keeps the engine's test.
    pub fn flyer(&mut self, npc: EntityId) {
        self.flyers.insert(npc);
    }

    /// (r936) `npc` is in the air (`on`): its flight moves it and its attacks from the air are the server's (airfight.rs), so neither the
    /// close-movement nor the melee and block trees run. Leg 04: Mirmulnir bit a player from a hover 1100 over the ground.
    pub fn set_aloft(&mut self, npc: EntityId, on: bool) {
        if on {
            self.aloft.insert(npc);
        } else {
            self.aloft.remove(&npc);
        }
    }

    /// Let the runtime drive `npc` when it is attacked (the assault response); `engage` enlists too.
    pub fn enlist(&mut self, npc: EntityId) {
        self.enlisted.insert(npc);
    }

    /// Start (or retarget) `npc`'s fight with `target` (the host's StartCombat).
    pub fn engage(&mut self, npc: EntityId, target: EntityId) {
        self.enlisted.insert(npc);
        let f = self.fights.entry(npc).or_insert(Fight { target, next_melee: 0.0, next_block: 0.0, guard: None, used: [f32::MIN; 4], moving: Moving::default(), next_ranged: 0.0, hold_until: None, state: None, blocked_since: None, swing_end: 0.0 });
        f.target = target;
    }

    /// End `npc`'s fight (StopCombat). Its guard is released on the next decision.
    pub fn disengage(&mut self, npc: EntityId) {
        self.fights.remove(&npc);
        self.sectors.release(npc);
        self.movers.remove(&npc);
    }

    /// (round 451, the tenet) Every decision takes effect `ticks` after the AI tick that made it: the host stamps it there and
    /// relays it at once. A game's own sim runs ahead of the server by its prediction lead (client.rs `sample_tick`), and a
    /// server input reaches it half a round trip later still; a decision stamped at least that far ahead (client.rs
    /// `relay_lead_ticks`) is in every game before its sim reaches the tick, so a player's predicted blow already meets the
    /// guard the NPC raised inside its wind-up, instead of being played unblocked and corrected (simfight round 449).
    /// (r489) The stand-in `clear_advance` on or off (the server's fights: SK_FIGHT_CLEAR_ADVANCE, default on).
    pub fn set_clear_advance(&mut self, on: bool) {
        self.clear_advance = on;
    }

    /// (r775) The combat paths' close-point probe on or off (`path_probe`; the server's fights: SK_FIGHT_PATH_PROBE, default off).
    pub fn set_path_probe(&mut self, on: bool) {
        self.path_probe = on;
    }

    pub fn set_lead(&mut self, ticks: Tick) {
        self.lead = ticks;
    }

    /// The tick a decision made now is stamped for.
    pub fn effect_tick(&self, now: Tick) -> Tick {
        now + self.lead
    }

    pub fn target(&self, npc: EntityId) -> Option<EntityId> {
        self.fights.get(&npc).map(|f| f.target)
    }
    /// Is the NPC fleeing its fight (its combat state's flee check, docs/re/AI.md 19)?
    pub fn fleeing(&self, npc: EntityId) -> bool {
        self.fights.get(&npc).and_then(|f| f.state.as_ref()).is_some_and(|c| c.fleeing)
    }

    /// The assault response (provisional, see the module comment): an enlisted NPC that is hit, and is not fighting,
    /// engages whoever hit it.
    pub fn on_events(&mut self, state: &State, events: &[Event]) {
        for e in events {
            if let Some(&ev::Hit { target, damage, .. }) = e.kind.get::<ev::Hit>() {
                if 0.0 < damage {
                    self.damaged.insert(target, e.tick as f32 / TICK_HZ as f32);
                }
            }
            if let Some(&ev::Hit { by, target, .. }) = e.kind.get::<ev::Hit>() {
                let is_npc = state.entities.get(&target).is_some_and(|t| t.kind == crate::state::Kind::Npc && !t.has(flag::DEAD));
                if !(is_npc && self.enlisted.contains(&target) && by != target) {
                    continue;
                }
                let now = e.tick as f32 / TICK_HZ as f32;
                if let Some(f) = self.fights.get_mut(&target).and_then(|f| f.state.as_mut()) {
                    f.attacked(now);
                }
                if self.fights.contains_key(&target) {
                    continue;
                }
                if self.react_to_hit(state, target, by, now) {
                    self.engage(target, by);
                    self.alarm(state, target, by);
                }
            }
        }
    }

    /// The form the assault catalog knows an actor by: the player 0x14, an NPC its base (its reference's when unknown).
    fn form(&self, state: &State, id: EntityId) -> u32 {
        state.entities.get(&id).map_or(0, |e| if e.kind == crate::state::Kind::Player { 0x14 } else { self.bases.get(&e.form).copied().unwrap_or(e.form) })
    }

    /// Hostile on sight, for the lead to call once per AI decision (after the detection's Detect inputs were applied):
    /// every enlisted NPC that is alive and not fighting looks at each living actor it detects (a pair the server's
    /// detection stamped at level 1 or more: `Combat::detect`; an unstamped pair is not a sighting here) and engages the
    /// first, by entity id, it attacks on sight (`assault::hostile_on_sight`, `Character +0x5EFD30`, in its cached mode:
    /// its AIDT aggression and the reaction between them from the assault catalog). Returns the engagements made. Without
    /// the catalog nothing is decided. Not known to the sim, so false: teammates and commanded actors (masters), guards'
    /// bounties and the crime factions (`me_attacks_player_on_sight`, `me_hostile_to_player_faction`: ai/crime is
    /// pending), the player's process flags, frenzy, and perk entry point 7.
    pub fn engage_on_sight(&mut self, state: &State) -> Vec<(EntityId, EntityId)> {
        let Some(cat) = self.assault.clone() else { return Vec::new() };
        let s = self.assault_settings.clone();
        let mut out = Vec::new();
        let ids: Vec<EntityId> = self.enlisted.iter().copied().filter(|a| !self.fights.contains_key(a)).collect();
        for a in ids {
            if !state.entities.get(&a).is_some_and(|e| e.kind == crate::state::Kind::Npc && !e.has(flag::DEAD)) {
                continue;
            }
            let aform = self.form(state, a);
            let Some(ai) = cat.ai_data(aform) else { continue };
            let seen: Vec<EntityId> = state.ext.combat.detect.range((a, 0)..=(a, EntityId::MAX)).filter(|(_, l)| **l >= 1).map(|((_, b), _)| *b).collect();
            for b in seen {
                let Some(be) = state.entities.get(&b).filter(|e| matches!(e.kind, crate::state::Kind::Player | crate::state::Kind::Npc) && !e.has(flag::DEAD)) else { continue };
                let target_is_player = be.kind == crate::state::Kind::Player;
                let bform = self.form(state, b);
                let i = assault::OnSight {
                    aggression: ai.aggression as i32,
                    mode: assault::SightMode::Cached,
                    same_actor: a == b,
                    has_master: false,
                    target_in_combat: self.fights.contains_key(&b),
                    target_is_child: false,
                    target_fights_master_or_me: self.fights.get(&b).is_some_and(|f| f.target == a),
                    target_has_master: false,
                    target_is_player,
                    me_teammate: false,
                    me_guard: false,
                    me_hit_by_player_flag: false,
                    me_flags_10800: false,
                    me_attacks_player_on_sight: false,
                    me_hostile_to_player_faction: false,
                    player_flag_13a: false,
                    player_flag_25a_bit6: false,
                    target_flag_bit15: false,
                    reaction: cat.npc_reaction(aform, bform, &s),
                    target_attacking_me: self.fights.get(&b).is_some_and(|f| f.target == a),
                    target_aggression: if target_is_player { 0 } else { cat.ai_data(bform).map_or(0, |d| d.aggression as i32) },
                };
                if assault::hostile_on_sight(&i, None) {
                    self.engage(a, b);
                    out.push((a, b));
                    break;
                }
            }
        }
        out
    }

    /// The victim's turn after a hit (ai::assault::on_hit, 0x140631470): a friend within its allowance only comments;
    /// otherwise it reacts (fights or, by its data, flees).
    fn react_to_hit(&mut self, state: &State, victim: EntityId, by: EntityId, now: f32) -> bool {
        let Some(cat) = self.assault.clone() else { return true };
        let s = &self.assault_settings;
        let x_player = state.entities.get(&by).is_some_and(|e| e.kind == crate::state::Kind::Player);
        let (vf, xf) = (self.form(state, victim), self.form(state, by));
        let i = assault::HitIn {
            ignored: false,
            x_is_player: x_player,
            v_has_controller: false,
            x_is_v_target: false,
            reaction_to_player: if x_player { cat.npc_reaction(vf, 0x14, s) } else { assault::Reaction::Neutral },
            v_follows_player: false,
            v_form_flag_100000: false,
            can_comment: true,
            v_owned: false,
            already_known_offender: false,
            v_guard: false,
            x_guard: false,
            x_in_combat: self.fights.contains_key(&by),
            v_in_combat: false,
            v_fleeing: false,
            v_is_player: false,
            v_can_attack_x: true,
            x_doing_favor: false,
            v_flag_14: false,
        };
        let _ = xf;
        let o = assault::on_hit(&i, self.friend_hits.entry(victim).or_default(), now, s);
        o.react
    }

    /// Who else joins (ai::assault::should_help and joins_fight, 0x1405F0290 / 0x1407D16C0): every other enlisted NPC
    /// within the crime area's radius that helps the victim (by its assistance and the reaction between them) and is not
    /// already fighting, engages the attacker. (The guards' crime response and the alarm package are not ported.)
    fn alarm(&mut self, state: &State, victim: EntityId, by: EntityId) {
        let Some(cat) = self.assault.clone() else { return };
        let s = self.assault_settings.clone();
        let Some(v) = state.entities.get(&victim) else { return };
        let vform = self.form(state, victim);
        let b_aggr = cat.ai_data(vform).map_or(0, |a| a.aggression as i32);
        let ids: Vec<EntityId> = self.enlisted.iter().copied().filter(|&a| a != victim && a != by && !self.fights.contains_key(&a)).collect();
        for a in ids {
            let Some(ae) = state.entities.get(&a).filter(|e| !e.has(flag::DEAD)) else { continue };
            if ae.pos.sub(v.pos).len() > s.crime_alarm_rec_distance as f32 {
                continue;
            }
            let aform = self.form(state, a);
            let ai = cat.ai_data(aform).unwrap_or_default();
            let help = assault::Help {
                same_actor: false,
                assistance: ai.assistance as i32,
                morality: ai.morality as i32,
                b_wanted: false,
                b_is_teammate: false,
                b_aggression: b_aggr,
                reaction: cat.npc_reaction(aform, vform, &s),
                a_teammate: false,
                b_is_player: false,
                a_attacks_player_on_sight: false,
            };
            let helps_target = cat.npc_reaction(aform, self.form(state, by), &s).is_friendly() && ai.assistance > 0;
            if assault::joins_fight(assault::should_help(&help), helps_target, false) {
                self.engage(a, by);
            }
        }
    }

    /// A digest of the runtime's state (the server's replay checks).
    pub fn hash(&self) -> u64 {
        let mut w = crate::codec::W::default();
        w.u64(self.seed);
        for (id, f) in &self.fights {
            w.u32(*id);
            w.u32(f.target);
            w.u8(self.enlisted.contains(id) as u8);
            w.f32(f.next_melee);
            w.f32(f.next_block);
            match f.guard {
                None => w.u8(0),
                Some((g, t)) => {
                    w.u8(1 + g as u8);
                    w.f32(t);
                }
            }
            for u in f.used {
                w.f32(u);
            }
            if f.swing_end > 0.0 {
                w.f32(f.swing_end);
            }
            match f.moving {
                Moving::Idle { until } => {
                    w.u8(0);
                    w.f32(until);
                }
                Moving::Advance { r1, r2, speed, next_speed, slowing } => {
                    w.u8(1);
                    for v in [r1, r2, speed, next_speed] {
                        w.f32(v);
                    }
                    w.u8(slowing as u8);
                }
                Moving::To { dest, dir, wait, arrived_at } => {
                    w.u8(2);
                    for v in [dest.x, dest.y, dest.z, wait, arrived_at.unwrap_or(-1.0)] {
                        w.f32(v);
                    }
                    w.u8(dir as u8);
                }
                Moving::Maintain { dest, dir, next_check } => {
                    w.u8(3);
                    for v in [dest.x, dest.y, dest.z, next_check] {
                        w.f32(v);
                    }
                    w.u8(dir as u8);
                }
            }
        }
        // (round 451: empty with no lead, so the digest of a lead-0 runtime is the old one)
        for (id, t) in &self.committed {
            w.u32(*id);
            w.u64(*t);
        }
        for (t, m) in &self.sectors.taken {
            w.u32(*t);
            for (h, l) in m {
                w.u32(*h);
                w.f32(l.center);
                w.f32(l.width);
            }
        }
        xxhash_rust::xxh3::xxh3_64(&w.b)
    }

    /// Every fighting NPC's decision on an AI tick (tick % AI_EVERY == 0; others return nothing), in ascending id: the
    /// inputs to stamp for `effect_tick` (this tick plus the reaction lead).
    pub fn decide_all(&mut self, state: &State, world: &mut dyn World, nav: Option<&NavData>) -> Vec<InputKind> {
        self.decide_all_in(state, world, nav, None)
    }

    /// `decide_all` with every fighter in `space` (the server's fight arenas: one space each, their bodies in no zone cell), else
    /// each in its own zone cell.
    pub fn decide_all_in(&mut self, state: &State, world: &mut dyn World, nav: Option<&NavData>, space: Option<u32>) -> Vec<InputKind> {
        if !state.tick.is_multiple_of(AI_EVERY) {
            return Vec::new();
        }
        let now = state.tick;
        let fights = &self.fights;
        self.committed.retain(|id, t| *t > now && fights.contains_key(id));
        let ids: Vec<EntityId> = self.fights.keys().copied().collect();
        let mut out = Vec::new();
        for id in ids {
            let space = space.unwrap_or_else(|| state.ext.zones.cell_of(id));
            let d = self.decide(state, world, nav, space, id);
            if self.lead > 0 && d.iter().any(|k| !matches!(k, InputKind::Move { .. })) {
                self.committed.insert(id, now + self.lead);
            }
            out.extend(d);
        }
        out
    }

    /// The navmesh the movers path over changed (an arena's set rebuilt for more cells): every fighter's path is asked again.
    pub fn forget_paths(&mut self) {
        self.movers.clear();
    }

    /// The close-movement tree for one NPC (ai::closemove; docs/re/AI.md 20): run or pick the behaviour, then the Move
    /// that carries it out (facing the target, as the aim controller turns it, at the MOVT's turning speed).
    #[allow(clippy::too_many_arguments)]
    fn movement(&mut self, state: &State, world: &mut dyn World, nav: Option<&NavData>, space: u32, id: EntityId, target: EntityId, ms: &Stats, ts: &Stats, now: f32, since_damaged: f32, mt: &MoveType, rolls: &mut Rolls) -> Option<InputKind> {
        let me = &state.entities[&id];
        let tgt = &state.entities[&target];
        let tf = state.ext.combat.fighters.get(&target);
        let radii = ms.radius + ts.radius;
        let ranges = cm::melee_ranges(radii, combat::reach(ms, Kind::Light));
        let t_reach = combat::reach(ts, Kind::Light) + radii;
        let t_staggered = tf.is_some_and(|f| f.staggered(state.tick) || f.recoiling(state.tick));
        let (inner, outer) = cm::advance_radii(ms.style.offensive, ms.style.defensive, t_staggered, ranges.max, t_reach, since_damaged);
        let (h_me, h_t) = (128.0 * ms.scale, 128.0 * ts.scale);
        let dist2 = |a: Vec3, b: Vec3| cai::actor_dist_sq(arr(a), h_me, arr(b), h_t);
        let me_ahead = me.pos.add(me.vel.scale(cm::ANTICIPATE));
        let t_ahead = tgt.pos.add(tgt.vel.scale(cm::ANTICIPATE));
        let dist_now2 = dist2(me.pos, tgt.pos);
        let bearing = cm::polar(tgt.pos, me.pos);
        let bound = ms.radius;
        let here = Location { center: bearing, width: cm::location_width(bound, dmath::sqrt(dist_now2)) };
        let target_away = |p: Vec3| tgt.vel.x * (p.x - tgt.pos.x) + tgt.vel.y * (p.y - tgt.pos.y) < 0.0 && 1e-8 < tgt.vel.x * tgt.vel.x + tgt.vel.y * tgt.vel.y;
        let r = inner + ranges.max;
        let mut moving = self.fights[&id].moving;
        // (r489, `clear_advance`: a STAND-IN, see the field) within R with no clear line for CLEAR_ADVANCE_WAIT: not arrived
        let blocked_long = if self.clear_advance && dist_now2 < r * r {
            let eye = Vec3::new(0.0, 0.0, 100.0);
            let clear = world.line_of_sight(me.pos.add(eye), tgt.pos.add(eye));
            let f = self.fights.get_mut(&id).unwrap();
            f.blocked_since = if clear { None } else { Some(f.blocked_since.unwrap_or(now)) };
            f.blocked_since.is_some_and(|t| now - t >= CLEAR_ADVANCE_WAIT)
        } else {
            if let Some(f) = self.fights.get_mut(&id) {
                f.blocked_since = None;
            }
            false
        };

        // the running behaviour
        match moving {
            Moving::Advance { .. } => {
                // CheckShouldStop (0x1408013E0): the target stands within R and the actor holds (or now reserves) a
                // location there; the combat path itself ends within R of the target's predicted position
                let target_moving = 1e-6 < tgt.vel.dot(tgt.vel);
                let mut stop = false;
                if !target_moving && dist_now2 < r * r {
                    let holds = self.sectors.of(target, id).is_some_and(|l| l.holds(bearing, cm::LOCATION_REPOSITION_ANGLE_MULT));
                    stop = holds || self.sectors.reserve(target, id, here);
                }
                if (stop || dist2(me.pos, t_ahead) <= r * r) && !blocked_long {
                    moving = Moving::Idle { until: now };
                }
            }
            Moving::To { dest, dir, wait, arrived_at } => {
                let d = dest.sub(me.pos);
                if arrived_at.is_some() || d.x * d.x + d.y * d.y <= crate::sim::ARRIVE * crate::sim::ARRIVE {
                    let at = arrived_at.unwrap_or(now);
                    moving = if now >= at + wait { Moving::Idle { until: now } } else { Moving::To { dest, dir, wait, arrived_at: Some(at) } };
                }
            }
            // a behaviour of the ranged tree (the kit changed): the tree starts over
            Moving::Maintain { .. } => moving = Moving::Idle { until: now },
            Moving::Idle { .. } => {}
        }

        // the selector
        if let Moving::Idle { until } = moving {
            if now >= until {
                let loc = self.sectors.of(target, id);
                let holding = loc.is_some_and(|l| l.holds(bearing, 1.0));
                if blocked_long || cm::out_of_range(dist2(me_ahead, t_ahead), dist_now2, ranges.optimal, inner, holding) {
                    // Fallback To Ranged needs a ranged item (none in a melee loadout); Advance
                    moving = Moving::Advance { r1: inner + ranges.max, r2: outer + ranges.max, speed: 0.0, next_speed: now, slowing: false };
                } else if loc.is_none_or(|l| !l.holds(bearing, cm::LOCATION_REPOSITION_ANGLE_MULT)) {
                    // Reposition (0x140802080): a location here, else Advance to find one
                    moving = if self.sectors.reserve(target, id, here) { Moving::Idle { until: now } } else { Moving::Advance { r1: inner + ranges.max, r2: outer + ranges.max, speed: 0.0, next_speed: now, slowing: false } };
                } else {
                    let mine_sees = cm::in_view(me.pos, me.yaw, tgt.pos, 60.0 * DEG_);
                    let straight = |world: &mut dyn World, dest: Vec3, min: f32| -> Option<Vec3> { straight_path(world, nav, space, me.pos, dest, min, bound) };
                    let mut chosen = None;
                    // Fallback/Circle Selector: Fallback (chance), then Circle (chance)
                    if cai::roll(cm::lerp(ms.style.fallback_mult, 0.0, 0.5), rolls) && cm::in_view(tgt.pos, tgt.yaw, me.pos, 120.0 * DEG_) && !target_away(me.pos) && mine_sees {
                        if let Some(dest) = cm::fallback_point(me.pos, tgt.pos, cm::fallback_distance(ms.style.fallback_mult, bound), ranges.max) {
                            if let Some(dest) = straight(world, dest, bound.max(cm::MIN_MOVEMENT)) {
                                chosen = Some(Moving::To { dest, dir: cm::Dir::Back, wait: cm::lerp(ms.style.fallback_mult, cm::FALLBACK_WAIT.0, cm::FALLBACK_WAIT.1), arrived_at: None });
                            }
                        }
                    }
                    if chosen.is_none() && cai::roll(cm::lerp(ms.style.circle_mult, 0.0, 0.75), rolls) && mine_sees {
                        chosen = self.circle(state, world, nav, space, id, target, ms, ranges.max, dmath::sqrt(dist_now2), rolls);
                    }
                    if chosen.is_none() && cai::roll(cm::BACKOFF_CHANCE, rolls) && !target_away(me.pos) && mine_sees {
                        if let Some(dest) = cm::backoff_point(me.pos, tgt.pos, r) {
                            if let Some(dest) = straight(world, dest, cm::MIN_MOVEMENT) {
                                chosen = Some(Moving::To { dest, dir: cm::Dir::Back, wait: 0.0, arrived_at: None });
                            }
                        }
                    }
                    moving = chosen.unwrap_or(Moving::Idle { until: now + cm::IDLE });
                }
            }
        }

        // the speed and the point to steer to
        let (goal, speed) = match &mut moving {
            Moving::Advance { r1, r2, speed, next_speed, slowing } => {
                if now >= *next_speed {
                    let away = {
                        let dn = t_ahead.sub(me.pos);
                        let l = dn.len().max(1e-3);
                        (tgt.vel.dot(dn) / l).max(0.0)
                    };
                    let a = cm::Approach {
                        dist_sq: dist_now2,
                        r1: *r1,
                        r2: *r2,
                        target_staggered: t_staggered,
                        target_away_speed: away,
                        heading_off: if 1e-8 < me.vel.dot(me.vel) { dmath::wrap_pi(combat::bearing(Vec3::ZERO, me.vel) - combat::bearing(me.pos, tgt.pos)) } else { -f32::MAX },
                        path_type: 4,
                        ctrl_type: 4,
                    };
                    let (v, sl) = cm::approach_speed(mt, &a);
                    *speed = v;
                    *slowing = sl;
                    *next_speed = now + if sl { cm::APPROACH_UPDATE.1 } else { cm::APPROACH_UPDATE.0 };
                }
                (Some(t_ahead), *speed)
            }
            Moving::To { dest, dir, arrived_at, .. } => (if arrived_at.is_some() { None } else { Some(*dest) }, mt.speed(1, *dir)),
            Moving::Maintain { dest, dir, .. } => (Some(*dest), mt.speed(1, *dir)),
            Moving::Idle { .. } => (None, 0.0),
        };
        self.fights.get_mut(&id).unwrap().moving = moving;
        // (r775, `path_probe`) the arena's collision for the combat path's close-point search
        let probe = if self.path_probe { world.probe() } else { None };
        self.steer(state, nav, space, id, target, goal, speed, matches!(moving, Moving::Advance { .. }), now, mt, probe)
    }

    /// CombatBehaviorCircle::Enter (0x140803550; ai::closemove), shared by the close and the ranged trees: the circling
    /// angle and the two side points (offset lengthened to `max`, the controller's +0x1A0), each taken when it is in the
    /// target's view, a straight path reaches it and a location there can be reserved. Speed type 1 sideways.
    #[allow(clippy::too_many_arguments)]
    fn circle(&mut self, state: &State, world: &mut dyn World, nav: Option<&NavData>, space: u32, id: EntityId, target: EntityId, ms: &Stats, max: f32, dist: f32, rolls: &mut Rolls) -> Option<Moving> {
        let (me, tgt) = (&state.entities[&id], &state.entities[&target]);
        let bound = ms.radius;
        let side = super::engine_rng::mt_unit(rolls);
        let u = super::engine_rng::mt_unit(rolls);
        let angle = cm::circle_angle(ms.style.circle_mult, u, tgt.kind == crate::state::Kind::Player, bound, dist);
        if angle > cm::CIRCLE_ANGLE.1 {
            return None;
        }
        for (dest, neg) in cm::circle_points(me.pos, tgt.pos, max, angle, side) {
            if !cm::in_view(tgt.pos, tgt.yaw, dest, cm::CIRCLE_VIEW_CONE * DEG_) {
                continue;
            }
            let Some(dest) = straight_path(world, nav, space, me.pos, dest, bound.max(cm::MIN_MOVEMENT), bound) else { continue };
            let at = Location { center: cm::polar(tgt.pos, dest), width: cm::location_width(bound, dest.sub(tgt.pos).len()) };
            if self.sectors.reserve(target, id, at) {
                return Some(Moving::To { dest, dir: if neg { cm::Dir::Left } else { cm::Dir::Right }, wait: 0.0, arrived_at: None });
            }
        }
        None
    }

    /// The ranged movement tree for one NPC (ai::rangedmove, CombatBehaviorTreeRangedMovement 0x140844090; docs/re/AI.md
    /// 20c): run or pick the behaviour, then the Move that carries it out (facing the target, as the aim controller turns
    /// it). Use Cover and Find Attack Location (the first two children of both selectors) are not ported: they are
    /// skipped as if they failed.
    #[allow(clippy::too_many_arguments)]
    fn ranged_movement(&mut self, state: &State, world: &mut dyn World, nav: Option<&NavData>, space: u32, id: EntityId, target: EntityId, ms: &Stats, r: &rm::Ranges, now: f32, mt: &MoveType, rolls: &mut Rolls) -> Option<InputKind> {
        let me = &state.entities[&id];
        let tgt = &state.entities[&target];
        let bound = ms.radius;
        let mut moving = self.fights[&id].moving;

        // the running behaviour
        match moving {
            Moving::Maintain { dest, dir, next_check } => {
                // CombatBehaviorMaintainOptimalRange::Update (0x140843D80): the path ends (Ascend) at its end; from its
                // check time, a destination off the line (SE 46075) stops it, and the next check is 0.1 s on
                let d = dest.sub(me.pos);
                if d.x * d.x + d.y * d.y <= crate::sim::ARRIVE * crate::sim::ARRIVE {
                    moving = Moving::Idle { until: now };
                } else if now >= next_check {
                    moving = if rm::maintain_keeps(me.pos, dest, tgt.pos) { Moving::Maintain { dest, dir, next_check: now + rm::MAINTAIN_CHECK.1 } } else { Moving::Idle { until: now } };
                }
            }
            Moving::To { dest, .. } => {
                // Strafe (0x1408456B0) and Circle: the path to its end
                let d = dest.sub(me.pos);
                if d.x * d.x + d.y * d.y <= crate::sim::ARRIVE * crate::sim::ARRIVE {
                    moving = Moving::Idle { until: now };
                }
            }
            // a behaviour of the close tree (the kit changed): the tree starts over
            Moving::Advance { .. } => moving = Moving::Idle { until: now },
            Moving::Idle { .. } => {}
        }

        // the selector
        if let Moving::Idle { until } = moving {
            if now >= until {
                let (h_me, h_t) = (128.0 * ms.scale, 128.0 * stats(state, target).scale);
                let me_ahead = me.pos.add(me.vel.scale(ANTICIPATE));
                let t_ahead = tgt.pos.add(tgt.vel.scale(ANTICIPATE));
                let dist_ahead = dmath::sqrt(cai::actor_dist_sq(arr(me_ahead), h_me, arr(t_ahead), h_t));
                let mut chosen = None;
                if rm::out_of_range(dist_ahead, r) {
                    // Maintain Optimal Range (0x1408439E0): a straight path to the band's edge on the line from the target
                    if let Some((dest, dir)) = rm::maintain_point(me.pos, tgt.pos, r) {
                        if let Some(dest) = straight_path(world, nav, space, me.pos, dest, rm::maintain_min_move(bound), bound) {
                            chosen = Some(Moving::Maintain { dest, dir, next_check: now + rm::MAINTAIN_CHECK.0 });
                        }
                    }
                }
                // the Strafe Selector (both selectors): RandomNode, then [ Strafe if the movement type can, Circle ]
                if chosen.is_none() && cai::roll(rm::strafe_chance(ms.style.strafe_mult), rolls) {
                    if rm::can_strafe(mt) && cm::in_view(me.pos, me.yaw, tgt.pos, rm::STRAFE_VIEW_CONE) {
                        // CombatBehaviorStrafe::Enter (0x140843460): the side draw, then the distance draw
                        let side = super::engine_rng::mt_unit(rolls);
                        let dist = rm::strafe_distance(super::engine_rng::mt_unit(rolls), bound);
                        for (dest, dir) in rm::strafe_points(me.pos, tgt.pos, dist, side) {
                            if let Some(dest) = straight_path(world, nav, space, me.pos, dest, rm::strafe_min_move(bound), bound) {
                                chosen = Some(Moving::To { dest, dir, wait: 0.0, arrived_at: None });
                                break;
                            }
                        }
                    }
                    if chosen.is_none() && cm::in_view(me.pos, me.yaw, tgt.pos, 60.0 * DEG_) {
                        let dist = dmath::sqrt(cai::actor_dist_sq(arr(me.pos), h_me, arr(tgt.pos), h_t));
                        chosen = self.circle(state, world, nav, space, id, target, ms, r.low, dist, rolls);
                    }
                }
                moving = chosen.unwrap_or(Moving::Idle { until: now + rm::IDLE });
            }
        }

        let (goal, speed) = match &moving {
            Moving::Maintain { dest, dir, .. } | Moving::To { dest, dir, .. } => (Some(*dest), mt.speed(1, *dir)),
            _ => (None, 0.0),
        };
        self.fights.get_mut(&id).unwrap().moving = moving;
        let probe = if self.path_probe { world.probe() } else { None };
        self.steer(state, nav, space, id, target, goal, speed, false, now, mt, probe)
    }

    /// The Move that carries out a behaviour: toward `goal` (through the navmesh path's next node when it is loaded) at
    /// `speed`, facing the target as the aim controller turns the actor, at the movement type's turning speed.
    #[allow(clippy::too_many_arguments)]
    fn steer(&mut self, state: &State, nav: Option<&NavData>, space: u32, id: EntityId, target: EntityId, goal: Option<Vec3>, speed: f32, advancing: bool, now: f32, mt: &MoveType, probe: Option<&dyn crate::nav::probe::Probe>) -> Option<InputKind> {
        let me = &state.entities[&id];
        let tgt = &state.entities[&target];
        let goal = goal.map(|g| self.waypoint(state, nav, space, id, g, advancing, now, probe));

        // facing the target (the aim controller), at the movement type's turning speed
        let want = combat::bearing(me.pos, tgt.pos);
        let step = mt.turn_rate() * AI_EVERY as f32 / TICK_HZ as f32;
        let mut dy = dmath::wrap_pi(want - me.yaw).clamp(-step, step);
        if dy.abs() < 1e-3 {
            dy = 0.0;
        }
        let yaw = dmath::wrap_pi(me.yaw + dy);
        let (fwd, strafe) = match goal {
            Some(g) if 0.0 < speed => {
                let d = g.sub(me.pos);
                let l = (d.x * d.x + d.y * d.y).max(1e-6);
                let l = dmath::sqrt(l);
                let k = (speed / crate::sim::NPC_RUN).min(1.0) / l;
                let (vx, vy) = (d.x * k, d.y * k);
                let (s, c) = dmath::sin_cos(yaw);
                ((vx * s + vy * c).clamp(-1.0, 1.0), (vx * c - vy * s).clamp(-1.0, 1.0))
            }
            _ => (0.0, 0.0),
        };
        let i = me.intent;
        let same = me.ai.mode == crate::sim::mode::FIGHT && (i.fwd - fwd).abs() < 1e-3 && (i.strafe - strafe).abs() < 1e-3 && dy == 0.0;
        (!same).then_some(InputKind::Move { entity: id, fwd, strafe, yaw, run: true })
    }

    /// The point to steer to on the way to `goal`: the navmesh path's next node when the region's navmesh is loaded
    /// (re-asked every fCombatAdvancePathRetryTime 1 s while advancing on a moving target), else the goal itself. `probe` (r775,
    /// `path_probe`): the collision a start or goal off the navmesh is searched from (nav::probe); None: such a path fails.
    #[allow(clippy::too_many_arguments)]
    fn waypoint(&mut self, state: &State, nav: Option<&NavData>, space: u32, id: EntityId, goal: Vec3, advancing: bool, now: f32, probe: Option<&dyn crate::nav::probe::Probe>) -> Vec3 {
        let Some(n) = nav else { return goal };
        let me = state.entities[&id].pos;
        let m = self.movers.entry(id).or_insert_with(|| crate::nav::mover::Mover::new(space));
        let stale = m.dest().is_none_or(|d| d.sub(goal).len() > crate::sim::ARRIVE || (advancing && now.is_finite() && state.tick.is_multiple_of(TICK_HZ as u64)));
        if stale {
            m.set_space(space);
            // Req::for_actor (nav/cost.rs, FUN_14060A360): the actor's radius from its bound and scale; the sim's fighters
            // are humanoids, so the human OBND (-22, -14, 0)..(22, 14, 128) at their scale (race flags: none)
            let sc = state.ext.combat.fighters.get(&id).map_or(1.0, |f| f.stats.scale);
            let mut req = crate::nav::cost::Req::for_actor([-22.0, -14.0, 0.0], [22.0, 14.0, 128.0], sc, HUMANOID_RACE_FLAGS);
            req.arrive = crate::sim::ARRIVE;
            req.goal_cell = crate::nav::route::goal_cell_on();
            m.request_with(n, &req, state.tick, me, goal, space, &|_| false, probe);
        }
        m.update(state.tick, me, crate::sim::ARRIVE);
        m.waypoint().map_or(goal, |(p, _)| v3(p))
    }

    /// The flee rule for one fighter (ai::assault, docs/re/AI.md 19): with AI data, its combat state's ratio (its side's
    /// strength over its enemies', every fCombatThreatRatioUpdateTime, within 120 s of the last hit on it) against its
    /// confidence's threshold. The flee itself runs straight away from the target (CombatBehaviorFlee's path is not ported).
    fn flees(&mut self, state: &State, id: EntityId, target: EntityId, ms: &Stats, now: f32, rolls: &mut Rolls) -> bool {
        let Some(cat) = self.assault.clone() else { return false };
        let s = self.assault_settings.clone();
        let ai = cat.ai_data(self.form(state, id)).unwrap_or_default();
        let strength = |id: EntityId, st: &Stats| {
            let h = state.entities.get(&id).map_or(0.0, |e| e.health);
            assault::strength(h, st.armor_rating, 0.0, combat::attack_damage(st, Kind::Light, false), &s)
        };
        // my side: me and the others fighting my target; the enemies: my target and whoever fights me
        let mine = strength(id, ms);
        let allies: Vec<assault::Side> = self.fights.iter().filter(|(o, f)| **o != id && f.target == target).map(|(o, f)| assault::Side { strength: strength(*o, &stats(state, *o)), fleeing: f.state.as_ref().is_some_and(|c| c.fleeing) }).collect();
        let mut enemies = vec![assault::Side { strength: strength(target, &stats(state, target)), fleeing: false }];
        for (o, f) in &self.fights {
            if f.target == id && *o != target {
                enemies.push(assault::Side { strength: strength(*o, &stats(state, *o)), fleeing: f.state.as_ref().is_some_and(|c| c.fleeing) });
            }
        }
        let damaged = self.damaged.get(&id).copied();
        let f = self.fights.get_mut(&id).unwrap();
        let cs = f.state.get_or_insert_with(|| {
            let m = assault::confidence_modifier(rolls, &s);
            let mut c = assault::CombatState::new(ai.confidence, m, now);
            if let Some(t) = damaged {
                c.attacked(t);
            }
            c
        });
        if cs.ratio_due(now, &s) {
            cs.update_ratio(now, ai.aggression as i32, false, assault::ally_strength(mine, &allies), assault::enemy_strength(&enemies));
        }
        let flee = cs.check_should_flee(false, false, &s);
        if flee && !cs.fleeing {
            cs.begin_flee();
        } else if !flee {
            cs.fleeing = false;
        }
        cs.fleeing
    }

    /// Turn toward the target at the movement type's speed, standing.
    fn face(&self, me: &crate::state::Entity, tgt: &crate::state::Entity, mt: &MoveType) -> Option<InputKind> {
        let want = combat::bearing(me.pos, tgt.pos);
        let step = mt.turn_rate() * AI_EVERY as f32 / TICK_HZ as f32;
        let dy = dmath::wrap_pi(want - me.yaw).clamp(-step, step);
        let moving = me.intent.fwd != 0.0 || me.intent.strafe != 0.0 || me.ai.mode != crate::sim::mode::FIGHT;
        (1e-3 <= dy.abs() || moving).then(|| InputKind::Move { entity: me.id, fwd: 0.0, strafe: 0.0, yaw: dmath::wrap_pi(me.yaw + if dy.abs() < 1e-3 { 0.0 } else { dy }), run: true })
    }

    /// The ranged tree (CombatBehaviorTreeRanged 0x14050B3B0: Ranged Attack (chance 0x140871830), Idle 0.25 s) with the
    /// ranged attack behaviour (0x14050AFF0): draw, hold the drawn bow (0x1408718C0: uniform(fCombatRangedAttackHoldTimeAbsoluteMin
    /// 0.1, lerp(offensive (1 within the radii + fCombatRangedAttackHoldTimeMinDistance 256), Max 1.5, Min 0.25)) s), then
    /// release when the line is clear (re-checked every 0.25 s; at most fCombatRangedAttackMaximumHoldTime 10 s). The
    /// magic tree's offensive caster for a spell (ai::magic: cast chance lerp(offensive, 0.05, 0.75) for fire and forget,
    /// one draw each 0.25 s idle).
    #[allow(clippy::too_many_arguments)]
    fn ranged(&mut self, state: &State, world: &mut dyn World, id: EntityId, target: EntityId, ms: &Stats, ts: &Stats, now: f32, spell: Option<u8>, rolls: &mut Rolls) -> Vec<InputKind> {
        let mut out = Vec::new();
        let (me, tgt) = (&state.entities[&id], &state.entities[&target]);
        let mf = state.ext.combat.fighters.get(&id).copied();
        let now_t = state.tick;
        if mf.is_some_and(|f| f.staggered(now_t) || f.recoiling(now_t)) {
            return out;
        }
        let eye = Vec3::new(0.0, 0.0, 100.0);
        let clear = world.line_of_sight(me.pos.add(eye), tgt.pos.add(eye));
        let f = self.fights.get_mut(&id).unwrap();
        let offensive = ms.style.offensive;
        if ms.weapon.class == combat::Class::Bow {
            if let Some((t0, _)) = mf.and_then(|m| m.draw) {
                let held = (now_t - t0) as f32 / TICK_HZ as f32;
                let full = combat::ARROW_BOW_MIN_TIME + (combat::BOW_DRAW_TIME - combat::ARROW_BOW_MIN_TIME) / ms.weapon.speed.max(1e-3);
                if held < full {
                    return out;
                }
                let until = *f.hold_until.get_or_insert_with(|| {
                    let r = ms.radius + ts.radius + 256.0;
                    let off = if tgt.pos.sub(me.pos).dot(tgt.pos.sub(me.pos)) < r * r { 1.0 } else { offensive };
                    let hi = cm::lerp(off, 1.5, 0.25);
                    now + super::engine_rng::mt_unit(rolls) * (hi - 0.1) + 0.1
                });
                if now >= until && (clear || 10.0 < held) {
                    f.hold_until = None;
                    out.push(op::Attack { entity: id, target, kind: combat::KIND_RELEASE, left: false }.into());
                } else if now >= until {
                    f.hold_until = Some(now + 0.25);
                }
                return out;
            }
            if mf.is_none_or(|m| m.free(now_t) && m.arrow.is_none()) && now >= f.next_ranged {
                f.next_ranged = now + IDLE;
                let since = mf.map_or(10.0, |m| (now_t.saturating_sub(m.last_attack)) as f32 / TICK_HZ as f32).min(10.0);
                let base = cm::lerp(offensive, 0.05, 1.0);
                let chance = base + cai::map(since, 0.0, 10.0, 0.0, 0.5 * base);
                if cai::roll(chance, rolls) && clear {
                    out.push(op::Attack { entity: id, target, kind: combat::KIND_DRAW, left: false }.into());
                }
            }
            return out;
        }
        if let Some(h) = spell {
            let sp = ms.spells[h as usize];
            if mf.is_none_or(|m| m.free(now_t)) && now >= f.next_ranged {
                f.next_ranged = now + IDLE;
                let afford = super::magic::can_afford(combat::spell_cost(&sp, false), mf.map_or(ms.magicka, |m| m.magicka));
                let chance = super::magic::cast_chance(super::magic::Caster::Offensive, super::magic::CastingType::FireAndForget, offensive);
                if afford && clear && super::magic::magic_choice(chance, 0.0, rolls) == super::magic::MagicChoice::Cast {
                    out.push(op::Cast { entity: id, spell: sp.form, target, hand: h }.into());
                }
            }
        }
        out
    }

    /// One NPC's decision.
    pub fn decide(&mut self, state: &State, world: &mut dyn World, nav: Option<&NavData>, space: u32, id: EntityId) -> Vec<InputKind> {
        let mut out = Vec::new();
        let now_t = state.tick;
        let now = now_t as f32 / TICK_HZ as f32;
        let Some(me) = state.entities.get(&id) else {
            self.disengage(id);
            return out;
        };
        if me.has(flag::DEAD) {
            self.disengage(id);
            return out;
        }
        let blocking = state.ext.combat.fighters.get(&id).is_some_and(|f| f.blocking);
        // (round 451) an action of its own still on its way into the sim (the reaction lead): it only moves until it lands
        let reacting = self.committed.get(&id).is_some_and(|&t| now_t < t);
        let Some(fight) = self.fights.get(&id).cloned() else { return out };
        let tgt = state.entities.get(&fight.target).filter(|t| !t.has(flag::DEAD));
        let Some(tgt) = tgt else {
            // the target is gone or dead: the fight ends (stop, lower the guard)
            self.disengage(id);
            out.push(InputKind::Move { entity: id, fwd: 0.0, strafe: 0.0, yaw: me.yaw, run: false });
            if blocking {
                out.push(op::Block { entity: id, on: false }.into());
            }
            return out;
        };
        let (ms, ts) = (stats(state, id), stats(state, fight.target));
        let mf = state.ext.combat.fighters.get(&id).copied();
        let tf = state.ext.combat.fighters.get(&fight.target).copied();
        let d = tgt.pos.sub(me.pos);
        let edge = d.len() - (ms.radius + ts.radius);
        let reach = combat::reach(&ms, Kind::Light);

        let mut rolls = Rolls { seed: self.seed, entity: id, stream: FIGHT_STREAM, tick: now_t, n: 0 };
        let mt = cm::NPC_DEFAULT_MT;
        if self.aloft.contains(&id) {
            out.extend(self.face(me, tgt, &mt));
            return out;
        }
        // flee (ai::assault: the combat state's strength ratio against the confidence's threshold)
        if self.flees(state, id, fight.target, &ms, now, &mut rolls) {
            let away = me.pos.sub(tgt.pos);
            let l = away.len_xy().max(1e-3);
            let yaw = dmath::atan2(away.x / l, away.y / l);
            if blocking && !reacting {
                out.push(op::Block { entity: id, on: false }.into());
            }
            out.push(InputKind::Move { entity: id, fwd: 1.0, strafe: 0.0, yaw, run: true });
            return out;
        }
        // a bow or a spell in an empty hand: the ranged or the magic tree (one kit: CombatInventory's choice between
        // kits is not ported). A bow's movement is the ranged movement tree when its range is beyond
        // fCombatRangedDistance (the master tree's switch, ai::rangedmove; an arrow's always is), else the close tree.
        // A caster stands and faces: its spell's range needs the PROJ range, which the sim does not carry.
        let spell = (0..2u8).find(|&h| ms.spells[h as usize].form != 0);
        if ms.weapon.class == combat::Class::Bow {
            let radii = ms.radius + ts.radius;
            let r = rm::bow_ranges(radii, ms.weapon.speed, ms.ammo_speed, combat::ARROW_PROJ_GRAVITY, ms.style.offensive, ms.style.defensive);
            let mv = if rm::uses_ranged_movement(&r, radii) {
                self.ranged_movement(state, world, nav, space, id, fight.target, &ms, &r, now, &mt, &mut rolls)
            } else {
                let since_damaged = now - self.damaged.get(&id).copied().unwrap_or(f32::MIN / 2.0);
                self.movement(state, world, nav, space, id, fight.target, &ms, &ts, now, since_damaged, &mt, &mut rolls)
            };
            out.extend(mv);
            if !reacting {
                out.extend(self.ranged(state, world, id, fight.target, &ms, &ts, now, spell, &mut rolls));
            }
            return out;
        }
        if ms.weapon.class == combat::Class::Unarmed && spell.is_some() {
            if let Some(mv) = self.face(me, tgt, &mt) {
                out.push(mv);
            }
            if !reacting {
                out.extend(self.ranged(state, world, id, fight.target, &ms, &ts, now, spell, &mut rolls));
            }
            return out;
        }
        // the close-movement tree (ai::closemove): where to go, at what speed, always facing the target
        let since_damaged = now - self.damaged.get(&id).copied().unwrap_or(f32::MIN / 2.0);
        if let Some(mv) = self.movement(state, world, nav, space, id, fight.target, &ms, &ts, now, since_damaged, &mt, &mut rolls) {
            out.push(mv);
        }
        let _ = edge;
        let _ = reach;

        let staggered = mf.is_some_and(|f| f.staggered(now_t) || f.recoiling(now_t));
        if staggered {
            self.fights.entry(id).and_modify(|f| f.swing_end = 0.0); // (r1125: a stagger ends the attack)
        }
        let free = mf.is_none_or(|f| f.free(now_t)) && self.fights.get(&id).is_none_or(|f| now >= f.swing_end);
        let t_attacking = tf.is_some_and(|f| f.attacking(now_t));
        let t_staggered = tf.is_some_and(|f| f.staggered(now_t) || f.recoiling(now_t));
        let t_blocking = tf.is_some_and(|f| f.blocking);
        let t_kind = tf.and_then(|f| f.swing).map_or(Kind::Light, |s| s.kind);
        // inside the target's strike angle x fCombatBlockAttackStrikeAngleMult 1.25
        let t_atk = &ts.attacks[t_kind as usize];
        let inside = combat::off_axis(tgt.yaw, t_atk.attack_angle, tgt.pos, me.pos) <= t_atk.strike_angle * 1.25;
        let f = self.fights.get_mut(&id).unwrap();
        if staggered || reacting {
            return out;
        }

        // the block tree
        let mut acted = false;
        if blocking {
            let stop = match f.guard {
                Some((Guard::Attack, until)) => cai::check_stop_blocking(false, t_attacking, inside) || now >= until,
                Some((Guard::Guard, until)) => now >= until,
                None => true,
            };
            if stop {
                f.guard = None;
                out.push(op::Block { entity: id, on: false }.into());
                acted = true;
            }
        } else if free && now >= f.next_block {
            f.next_block = now + IDLE;
            let dist_sq = d.dot(d);
            let ahead = v3([tgt.pos.x + tgt.vel.x * ANTICIPATE, tgt.pos.y + tgt.vel.y * ANTICIPATE, tgt.pos.z + tgt.vel.z * ANTICIPATE]).sub(me.pos.add(me.vel.scale(ANTICIPATE)));
            let dist_sq_ahead = ahead.dot(ahead);
            let t_reach = combat::reach(&ts, t_kind);
            let ba = cai::block_attack_chance(&ms.style);
            let bt = BashTarget { recoiling: tf.is_some_and(|f| f.recoiling(now_t)), power_attacking: t_attacking && t_kind.power(), attacking: t_attacking, blocking_facing: t_blocking && combat::block_facing(&combat::Side { pos: tgt.pos, yaw: tgt.yaw, player: false, running: false }, me.pos) };
            let ob = cai::offensive_bash_chance(&ms.style, &bt);
            let bc = cai::block_chance(&ms.style, ms.shield > 0.0);
            // whether each behaviour would enter (its own conditions; Block Attack draws its time only when chosen)
            let ba_in = t_attacking && inside && {
                let r = ms.radius + t_reach * 1.5;
                dist_sq < r * r || dist_sq_ahead < r * r
            };
            let closing = -(tgt.vel.dot(d) / d.len().max(1e-3));
            let me_in_front = combat::off_axis(tgt.yaw, 0.0, tgt.pos, me.pos) <= 90.0;
            let gi = GuardInputs { target_ok: !t_blocking && ts.weapon.class != combat::Class::Bow && me_in_front, target_closing_speed: closing, dist_sq_ahead, radii: ms.radius + ts.radius, target_reach: t_reach, target_has_magic: false };
            let guard_time = cai::guard_enter(&ms.style, &gi);
            // (r1139) a body whose graph has no guard cannot raise one: the engine's behaviour fails to enter and the selector goes on
            let can_guard = super::guard_body::can(state.ext.races.get(&id).copied());
            let (ba_in, guard_time) = (ba_in && can_guard, guard_time.filter(|_| can_guard));
            match cai::block_choice((ba, ba_in), (ob, true), (bc, guard_time.is_some()), &mut rolls) {
                BlockChoice::BlockAttack => {
                    let bi = BlockAttackInputs { target_drawing: t_attacking, inside_strike_angle: inside, combat_radius: ms.radius, target_reach: t_reach, dist_sq_now: dist_sq, dist_sq_ahead };
                    if let Some(t) = cai::block_attack_enter(&bi, &mut rolls) {
                        f.guard = Some((Guard::Attack, now + t));
                        out.push(op::Block { entity: id, on: true }.into());
                        acted = true;
                    }
                }
                BlockChoice::OffensiveBash => {
                    if edge <= combat::reach(&ms, Kind::Bash) {
                        out.push(op::Attack { entity: id, target: fight.target, kind: Kind::Bash as u8, left: false }.into());
                        f.used[Kind::Bash as usize] = now;
                        acted = true;
                    }
                }
                BlockChoice::Block => {
                    f.guard = Some((Guard::Guard, now + guard_time.unwrap()));
                    out.push(op::Block { entity: id, on: true }.into());
                    acted = true;
                }
                BlockChoice::Idle => {}
            }
        }

        // the melee tree
        if !acted && free && now >= f.next_melee {
            f.next_melee = now + IDLE;
            let since = mf.map(|m| (now_t.saturating_sub(m.last_attack)) as f32 / TICK_HZ as f32);
            let sit = AttackSituation { target_staggered: t_staggered, attacker_blocking: blocking, target_drawing_or_swinging: t_attacking, target_has_magic: false, since_last_attack: since };
            let chance = cai::attack_chance(&ms.style, &sit);
            if cai::melee_choice(cai::special_attack_chance(&ms.style), chance, &mut rolls) == MeleeChoice::Attack {
                let stamina = mf.map_or(ms.stamina, |m| m.stamina);
                let aw = SimAttackWorld { state, world: RefCell::new(world), nav: if self.flyers.contains(&id) { None } else { nav }, space, attacker: id, target: fight.target };
                let kinds = [Kind::Light, Kind::Power];
                let opts: Vec<AttackOption> = kinds
                    .iter()
                    .map(|&k| {
                        let a = &ms.attacks[k as usize];
                        let (hit, _) = combat::timing(&ms, k, me.vel.len_xy());
                        let st = AttackStartState {
                            pos: arr(me.pos),
                            rot: rot_z(me.yaw),
                            heading: me.yaw,
                            height: 128.0 * ms.scale,
                            target_pos: arr(tgt.pos),
                            target_height: 128.0 * ts.scale,
                            speed: me.vel.len_xy(),
                            target_speed: tgt.vel.len_xy(),
                            reach: combat::reach(&ms, k),
                            time_mult: 1.0,
                            radius: ms.radius + ts.radius,
                            target_is_player_not_retreating: tgt.kind == crate::state::Kind::Player && tgt.vel.dot(d) <= 0.0,
                            target_dead: false,
                        };
                        let mv = AttackMove { move_dist: -1.0, duration: hit as f32 / TICK_HZ as f32, movement: [0.0; 3], strike: [0.0; 3], attack_angle: a.attack_angle, strike_angle: a.strike_angle };
                        AttackOption {
                            chance: a.chance,
                            power: k.power(),
                            cost: combat::stamina_cost(&ms, k),
                            last_used: f.used[k as usize],
                            recovery: a.recovery,
                            angle_ok: combat::off_axis(me.yaw, a.attack_angle, me.pos, tgt.pos) <= a.strike_angle * 0.67,
                            starts: cai::attack_can_start(&st, &mv, &aw),
                        }
                    })
                    .collect();
                if let Some(k) = cai::pick_attack(&ms.style, &opts, stamina, t_staggered, t_blocking, now, &mut rolls) {
                    if blocking {
                        out.push(op::Block { entity: id, on: false }.into()); // an attack sent while blocking would be a bash
                        f.guard = None;
                    }
                    out.push(op::Attack { entity: id, target: fight.target, kind: kinds[k] as u8, left: false }.into());
                    f.used[kinds[k] as usize] = now;
                    if super::npc_swing::on() {
                        f.swing_end = now + state.ext.races.get(&id).map_or(0.0, |&r| super::npc_swing::hold(r, &ms.weapon, kinds[k]));
                    }
                }
            }
        }
        out
    }
}

/// The rotation matrix of a reference turned `yaw` about z (TESObjectREFR::GetRotationMatrix for angle (0, 0, yaw)):
/// rows such that the forward axis (0, 1, 0) maps to (sin yaw, cos yaw, 0).
fn rot_z(yaw: f32) -> [[f32; 3]; 3] {
    let (s, c) = dmath::sin_cos(yaw);
    [[c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combat::{Class, Weapon};
    use crate::input::{Input, SERVER};
    use crate::state::{Entity, Kind as EKind};
    use crate::world::Open;

    fn bandit() -> Stats {
        // csHumanMeleeLvl1 (combat.json 0003BE1B) with an Iron Sword
        let style = cai::Style {
            offensive: 0.32,
            defensive: 0.11,
            attack_staggered_mult: 0.38,
            power_attack_staggered_mult: 0.0,
            bash_mult: 0.76,
            bash_recoil_mult: 0.76,
            bash_attack_mult: 0.76,
            bash_power_attack_mult: 0.76,
            circle_mult: 0.73,
            fallback_mult: 0.42,
            power_attack_blocking_mult: 0.76,
            special_attack_mult: 0.1,
            strafe_mult: 0.5,
        };
        Stats { health: 75.0, weapon: Weapon { form: 0x12EB7, class: Class::OneHand, damage: 7.0, reach: 1.0, speed: 1.0, stagger: 0.75, weight: 9.0, skill: 24.0 }, style, ..Stats::unarmed_nord() }
    }

    #[test]
    fn rot_z_turns_forward_to_the_heading() {
        let r = rot_z(0.5);
        let f = [r[0][1], r[1][1], r[2][1]];
        let (s, c) = dmath::sin_cos(0.5);
        assert!((f[0] - s).abs() < 1e-6 && (f[1] - c).abs() < 1e-6);
    }

    /// The NPC closes on a player standing 400 away and attacks it, through inputs only.
    #[test]
    fn an_engaged_npc_closes_and_attacks() {
        let mut s = State::new(11);
        let mut p = Entity::new(1000, EKind::Player, 0x14, Vec3::new(0.0, 400.0, 0.0), 0.0);
        p.client = 1;
        s.insert(p);
        s.insert(Entity::new(2000, EKind::Npc, 0x13479, Vec3::ZERO, 1.0));
        s.ext.combat.fighters.insert(2000, crate::combat::Fighter::new(bandit()));
        let mut rt = Runtime::new(5);
        rt.enlist(2000);
        rt.engage(2000, 1000);
        let mut ev = Vec::new();
        let mut world = Open;
        let mut pending: Vec<InputKind> = Vec::new();
        let mut seq = 1;
        for _ in 0..54 * 8 {
            let tick = s.tick;
            let ins: Vec<Input> = pending.drain(..).map(|k| {
                seq += 1;
                Input { tick, seq, client: SERVER, kind: k }
            }).collect();
            let n = ev.len();
            crate::sim::step(&mut s, &mut world, &mut crate::sim::NoBrain, &ins, &mut ev);
            assert!(!ev[n..].iter().any(|e| matches!(e.kind, crate::input::EventKind::Refused { .. })), "{:?}", &ev[n..]);
            rt.on_events(&s, &ev[n..]);
            pending = rt.decide_all(&s, &mut world, None);
        }
        let hits = ev.iter().filter(|e| matches!(e.kind.get::<ev::Hit>(), Some(ev::Hit { by: 2000, .. }))).count();
        assert!(hits >= 2, "{hits} hits in 8 s");
        let d = s.entities[&1000].pos.sub(s.entities[&2000].pos).len();
        assert!(d < 200.0, "it closed in: {d}");
    }

    /// Two NPCs on one target take separate sectors around it (CombatTargetLocation): they spread out instead of
    /// standing in one spot.
    #[test]
    fn two_attackers_take_separate_locations() {
        let mut s = State::new(3);
        let mut p = Entity::new(1000, EKind::Player, 0x14, Vec3::new(0.0, 0.0, 0.0), 0.0);
        p.client = 1;
        s.insert(p);
        s.ext.combat.fighters.insert(1000, crate::combat::Fighter::new(Stats { health: 100000.0, ..Stats::unarmed_nord() }));
        s.entities.get_mut(&1000).unwrap().health = 100000.0;
        let mut rt = Runtime::new(7);
        for (id, x) in [(2000u32, -400.0f32), (2001, -380.0)] {
            s.insert(Entity::new(id, EKind::Npc, 0x13479, Vec3::new(x, -300.0, 0.0), 0.0));
            s.ext.combat.fighters.insert(id, crate::combat::Fighter::new(bandit()));
            rt.engage(id, 1000);
        }
        let mut ev = Vec::new();
        let mut world = Open;
        let mut pending: Vec<InputKind> = Vec::new();
        let mut seq = 1;
        for _ in 0..54 * 10 {
            let tick = s.tick;
            let ins: Vec<Input> = pending
                .drain(..)
                .map(|k| {
                    seq += 1;
                    Input { tick, seq, client: SERVER, kind: k }
                })
                .collect();
            let n = ev.len();
            crate::sim::step(&mut s, &mut world, &mut crate::sim::NoBrain, &ins, &mut ev);
            rt.on_events(&s, &ev[n..]);
            pending = rt.decide_all(&s, &mut world, None);
        }
        let (a, b) = (rt.sectors.of(1000, 2000), rt.sectors.of(1000, 2001));
        let (a, b) = (a.expect("2000 holds a location"), b.expect("2001 holds a location"));
        assert!((a.width + b.width) * 0.5 <= cm_ang(a.center, b.center) + 1e-4, "{a:?} {b:?}");
        assert!(ev.iter().any(|e| matches!(e.kind.get::<ev::Hit>(), Some(ev::Hit { by: 2000, .. }))) && ev.iter().any(|e| matches!(e.kind.get::<ev::Hit>(), Some(ev::Hit { by: 2001, .. }))));
    }

    /// csHumanMeleeLvl1's numbers with a Long Bow (speed 1) and iron arrows (the default ammo, 3600).
    fn archer() -> Stats {
        let b = bandit();
        Stats { weapon: Weapon { form: 0x3B562, class: Class::Bow, damage: 6.0, reach: 1.0, speed: 1.0, stagger: 0.0, weight: 5.0, skill: 24.0 }, ..b }
    }

    /// A fight of an archer (2000) and a player (1000, health that does not run out) for `secs`: `walk(t)` is the
    /// player's stick (forward, along +Y, heading 0) at time t. Returns the positions each second.
    fn archer_fight(archer_at: Vec3, secs: u32, walk: impl Fn(f32) -> f32) -> (Vec<(Vec3, Vec3)>, Runtime, Vec<crate::input::Event>) {
        archer_fight_in(&mut Open, archer_at, secs, walk)
    }

    /// `archer_fight` in a given world (collision and lines of sight), with no navmesh (--no-fight-nav).
    fn archer_fight_in(world: &mut dyn World, archer_at: Vec3, secs: u32, walk: impl Fn(f32) -> f32) -> (Vec<(Vec3, Vec3)>, Runtime, Vec<crate::input::Event>) {
        let mut s = State::new(13);
        let mut p = Entity::new(1000, EKind::Player, 0x14, Vec3::ZERO, 0.0);
        p.client = 1;
        s.insert(p);
        s.ext.combat.fighters.insert(1000, crate::combat::Fighter::new(Stats { health: 1.0e6, ..Stats::unarmed_nord() }));
        s.entities.get_mut(&1000).unwrap().health = 1.0e6;
        s.insert(Entity::new(2000, EKind::Npc, 0x13479, archer_at, 0.0));
        s.ext.combat.fighters.insert(2000, crate::combat::Fighter::new(archer()));
        let mut rt = Runtime::new(9);
        rt.engage(2000, 1000);
        let (mut ev, mut pending, mut seq) = (Vec::new(), Vec::<InputKind>::new(), 1u64);
        let mut track = Vec::new();
        let mut stick = f32::NAN;
        for i in 0..TICK_HZ as u32 * secs {
            let t = i as f32 / TICK_HZ as f32;
            let w = walk(t);
            let mut ins: Vec<Input> = Vec::new();
            if w != stick {
                stick = w;
                seq += 1;
                ins.push(Input { tick: s.tick, seq, client: 1, kind: InputKind::Move { entity: 1000, fwd: w, strafe: 0.0, yaw: 0.0, run: false } });
            }
            for k in pending.drain(..) {
                seq += 1;
                ins.push(Input { tick: s.tick, seq, client: SERVER, kind: k });
            }
            let n = ev.len();
            crate::sim::step(&mut s, world, &mut crate::sim::NoBrain, &ins, &mut ev);
            rt.on_events(&s, &ev[n..]);
            pending = rt.decide_all(&s, world, None);
            if i % TICK_HZ as u32 == 0 {
                track.push((s.entities[&2000].pos, s.entities[&1000].pos));
            }
        }
        (track, rt, ev)
    }

    fn band() -> (f32, f32) {
        let a = archer();
        let r = rm::bow_ranges(a.radius + Stats::unarmed_nord().radius, 1.0, a.ammo_speed, combat::ARROW_PROJ_GRAVITY, a.style.offensive, a.style.defensive);
        rm::optimal_band(&r)
    }

    /// The ranged movement tree (CombatBehaviorTreeRangedMovement): the archer follows a target that walks away (Maintain
    /// Optimal Range forward, speed type 1: slower than a walking player) and is back inside its band once the target
    /// stops; meanwhile it keeps shooting.
    #[test]
    fn an_archer_follows_a_target_that_walks_away() {
        let (lo, hi) = band();
        // the player walks off along +Y for 15 s (220 u/s: 3300), then stands
        let (track, _, ev) = archer_fight(Vec3::new(0.0, -1300.0, 0.0), 45, |t| if t < 15.0 { 1.0 } else { 0.0 });
        let (a0, _) = track[0];
        let (a, p) = *track.last().unwrap();
        let d = a.sub(p).len();
        assert!(p.y > 3000.0, "the player walked away: {p:?}");
        assert!(a.sub(a0).len() > 2500.0, "the archer followed: {a0:?} -> {a:?}");
        assert!(lo - 1.0 <= d && d <= hi + 1.0, "back in its band [{lo}, {hi}]: {d}");
        let mid = track[15].0.sub(track[15].1).len();
        assert!(mid > hi, "the walk outran it (type 1 forward is 176 u/s): {mid}");
        assert!(ev.iter().any(|e| matches!(e.kind.get::<ev::Hit>(), Some(ev::Hit { by: 2000, .. }))), "it shot");
    }

    /// From far away (3500) the archer closes to its band and holds there (In Range: strafe, circle or idle, never
    /// Maintain); too close (300) it backs off to its band (Maintain backward).
    #[test]
    fn an_archer_closes_from_afar_and_backs_off_when_too_close() {
        let (lo, hi) = band();
        let (track, _, _) = archer_fight(Vec3::new(0.0, -3500.0, 0.0), 25, |_| 0.0);
        let d = track.last().map(|(a, p)| a.sub(*p).len()).unwrap();
        assert!(lo - 1.0 <= d && d <= hi + 1.0, "closed to its band [{lo}, {hi}]: {d}");
        let (track, rt, _) = archer_fight(Vec3::new(0.0, -300.0, 0.0), 12, |_| 0.0);
        let d = track.last().map(|(a, p)| a.sub(*p).len()).unwrap();
        assert!(lo - 1.0 <= d && d <= hi + 1.0, "backed off to its band [{lo}, {hi}]: {d}");
        assert!(!matches!(rt.fights[&2000].moving, Moving::Advance { .. }), "the close tree never ran");
    }

    /// Rolling ground: every line longer than 200 is in the hill between (the knee-height line through the collision that
    /// the port's straight-path test used to ask).
    struct Hills;
    impl World for Hills {
        fn identity(&self) -> u64 {
            0x4811
        }
        fn move_character(&mut self, _id: EntityId, pos: Vec3, vel: Vec3, _ground: bool, dt: f32) -> (Vec3, Vec3, bool) {
            (pos.add(vel.scale(dt)), vel, true)
        }
        fn line_of_sight(&mut self, a: Vec3, b: Vec3) -> bool {
            b.sub(a).len() < 200.0
        }
    }

    /// The grudge-ambush archer (batch-1118-0922): out on hills, with no navmesh in the server's arena, it shot once and then
    /// never closed on the party walking away; the port's straight-path test asked a clear knee-height line through the
    /// collision, which the ground between always blocks. The engine's test (0x1407E8970) is cast on the navmesh and passes
    /// with no navmesh location: the archer follows the party over the hill (Maintain Optimal Range) as on flat ground.
    #[test]
    fn an_archer_follows_over_hills_with_no_navmesh() {
        let (lo, hi) = band();
        let (track, _, _) = archer_fight_in(&mut Hills, Vec3::new(0.0, -1300.0, 0.0), 45, |t| if t < 15.0 { 1.0 } else { 0.0 });
        let (a0, _) = track[0];
        let (a, p) = *track.last().unwrap();
        assert!(a.sub(a0).len() > 2500.0, "the archer followed over the hill: {a0:?} -> {a:?}");
        let d = a.sub(p).len();
        assert!(lo - 1.0 <= d && d <= hi + 1.0, "back in its band [{lo}, {hi}]: {d}");
    }

    /// The navmesh test itself (0x1407E8970) on the Sleeping Giant's navmesh: toward a point 3000 off through its walls the
    /// rays stop at the mesh's edge and the destination is pulled back to the radius short of the shortest; a short step
    /// across the open floor is taken as asked; a destination nearer than `min` is no path. (Skips without the .sknav cache.)
    #[test]
    fn the_straight_path_is_cast_on_the_navmesh_and_pulled_back_at_its_edge() {
        let Some(d) = crate::nav::sknav::find("riverwood.sknav").and_then(|p| crate::nav::sknav::load(&p).ok()) else { return };
        let inn = 0x133C6;
        let from = Vec3::new(-1262.0, 21.0, 0.0);
        let c = crate::nav::route::candidates(&d, inn, arr(from));
        let Some(pl) = crate::nav::path::resolve(&d.set, &c, arr(from)) else { panic!("Orgnar's wander centre is on the inn's mesh") };
        let from = v3(pl.pos);
        let far = from.add(Vec3::new(3000.0, 0.0, 0.0));
        match straight_path(&mut Hills, Some(&d), inn, from, far, 64.0, 22.0) {
            Some(to) => {
                let go = to.sub(from).len_xy();
                assert!(go < 2900.0 && go >= 64.0, "pulled back short of the walls but at least min along: {go}");
            }
            None => {} // (a wall within radius + min that way: no straight path, also the engine's answer)
        }
        let near = from.add(Vec3::new(30.0, 0.0, 0.0));
        assert!(straight_path(&mut Hills, Some(&d), inn, from, near, 64.0, 22.0).is_none(), "nearer than min: no path");
        assert_eq!(straight_path(&mut Hills, None, inn, from, far, 64.0, 22.0), Some(far), "no navmesh: passes, the collision is not asked");
    }

    fn cm_ang(a: f32, b: f32) -> f32 {
        let d = (a - b).abs() % (2.0 * std::f32::consts::PI);
        d.min(2.0 * std::f32::consts::PI - d)
    }

    /// With the AI data (assault.txt), a cowardly NPC (AIDT confidence 0: threshold 1000) runs once its ratio is
    /// computed; a foolhardy one (Delphine 00013478, confidence 4) never does.
    #[test]
    fn a_cowardly_npc_flees_and_a_foolhardy_one_fights_on() {
        let Some(text) = crate::ai::test_data("assault.txt") else { return };
        let cat = std::sync::Arc::new(assault::Catalog::parse(&text));
        let run = |form: u32, bases: BTreeMap<u32, u32>| -> (bool, f32) {
            let mut s = State::new(3);
            let mut p = Entity::new(1000, EKind::Player, 0x14, Vec3::new(0.0, 160.0, 0.0), std::f32::consts::PI);
            p.client = 1;
            s.insert(p);
            s.ext.combat.fighters.insert(1000, crate::combat::Fighter::new(Stats { health: 100000.0, ..Stats::unarmed_nord() }));
            s.entities.get_mut(&1000).unwrap().health = 100000.0;
            s.insert(Entity::new(2000, EKind::Npc, form, Vec3::ZERO, 0.0));
            s.ext.combat.fighters.insert(2000, crate::combat::Fighter::new(bandit()));
            let mut rt = Runtime::new(7).with_assault(cat.clone()).with_bases(bases);
            rt.engage(2000, 1000);
            rt.damaged.insert(2000, 0.0);
            let mut world = Open;
            let mut pending: Vec<InputKind> = Vec::new();
            let mut seq = 1;
            let mut ev = Vec::new();
            for _ in 0..54 * 8 {
                let tick = s.tick;
                let ins: Vec<Input> = pending
                    .drain(..)
                    .map(|k| {
                        seq += 1;
                        Input { tick, seq, client: SERVER, kind: k }
                    })
                    .collect();
                crate::sim::step(&mut s, &mut world, &mut crate::sim::NoBrain, &ins, &mut ev);
                pending = rt.decide_all(&s, &mut world, None);
            }
            let fled = rt.fights.get(&2000).and_then(|f| f.state.as_ref()).is_some_and(|c| c.fleeing);
            (fled, s.entities[&2000].pos.sub(s.entities[&1000].pos).len())
        };
        let (fled, d) = run(0x00000EB3, BTreeMap::new());
        assert!(fled && d > 600.0, "cowardly: {fled} {d}");
        let (fled, d) = run(0x00013478, BTreeMap::new());
        assert!(!fled && d < 300.0, "foolhardy: {fled} {d}");
        // a placed NPC is its reference (Delphine in the inn, 00013485): its AI data is its base's
        let (fled, d) = run(0x00013485, BTreeMap::from([(0x00013485, 0x00013478)]));
        assert!(!fled && d < 300.0, "foolhardy by her base: {fled} {d}");
    }

    /// Hostile on sight (engage_on_sight): a bandit (EncBandit01Melee1HNordF 00039CF5: aggression 1, the bandit faction an
    /// enemy of the player's) that detects the player engages; Orgnar (aggression 0) does not; an unstamped pair is no
    /// sighting.
    #[test]
    fn a_bandit_attacks_the_player_on_sight_orgnar_does_not() {
        let Some(text) = crate::ai::test_data("assault.txt") else { return };
        let cat = std::sync::Arc::new(assault::Catalog::parse(&text));
        let sees = |form: u32, stamp: Option<i8>| -> Vec<(EntityId, EntityId)> {
            let mut s = State::new(3);
            let mut p = Entity::new(1000, EKind::Player, 0x14, Vec3::new(0.0, 1500.0, 0.0), 0.0);
            p.client = 1;
            s.insert(p);
            s.insert(Entity::new(2000, EKind::Npc, form, Vec3::ZERO, 0.0));
            if let Some(l) = stamp {
                s.ext.combat.detect.insert((2000, 1000), l);
            }
            let mut rt = Runtime::new(7).with_assault(cat.clone());
            rt.enlist(2000);
            let out = rt.engage_on_sight(&s);
            assert_eq!(rt.target(2000), out.first().map(|e| e.1));
            out
        };
        assert_eq!(sees(0x39CF5, Some(1)), vec![(2000, 1000)]);
        assert!(sees(0x39CF5, Some(0)).is_empty());
        assert!(sees(0x39CF5, None).is_empty());
        assert!(sees(0x13479, Some(3)).is_empty());
    }

    /// (round 451) A duel on the server: the player (1000, client 1) swings at the bandit (2000) every `every` ticks from
    /// `first`, the runtime's decisions stamped `lead` ahead (as simhost.rs does). Returns the server's inputs (the tick it
    /// decided, the tick it takes effect, the input), the player's inputs, and the player's hits on her (tick, health, blocked).
    #[allow(clippy::type_complexity)]
    fn duel(seed: u64, lead: Tick, first: Tick, every: Tick) -> (Vec<(Tick, Input)>, Vec<Input>, Vec<(Tick, f32, bool)>) {
        let mut s = State::new(seed);
        let mut p = Entity::new(1000, EKind::Player, 0x14, Vec3::new(0.0, 110.0, 0.0), std::f32::consts::PI);
        p.client = 1;
        s.insert(p);
        s.insert(Entity::new(2000, EKind::Npc, 0x13479, Vec3::ZERO, 0.0));
        s.ext.combat.fighters.insert(1000, crate::combat::Fighter::new(bandit()));
        s.ext.combat.fighters.insert(2000, crate::combat::Fighter::new(bandit()));
        let mut rt = Runtime::new(seed);
        rt.enlist(2000);
        rt.engage(2000, 1000);
        rt.set_lead(lead);
        let (mut world, mut ev, mut seq) = (Open, Vec::new(), 1u64);
        let mut pending: BTreeMap<(Tick, u64), Input> = BTreeMap::new();
        let (mut server, mut player) = (Vec::new(), Vec::new());
        for _ in 0..54 * 12 {
            let t = s.tick;
            if t >= first && (t - first) % every == 0 {
                seq += 1;
                let i = Input { tick: t, seq, client: 1, kind: op::Attack { entity: 1000, target: 2000, kind: Kind::Light as u8, left: false }.into() };
                player.push(i.clone());
                pending.insert((t, seq), i);
            }
            for k in rt.decide_all(&s, &mut world, None) {
                seq += 1;
                let i = Input { tick: rt.effect_tick(t), seq, client: SERVER, kind: k };
                server.push((t, i.clone()));
                pending.insert((i.tick, i.seq), i);
            }
            let ins: Vec<Input> = pending.range((t, 0)..(t + 1, 0)).map(|(_, i)| i.clone()).collect();
            pending.retain(|&(it, _), _| it > t);
            let n = ev.len();
            crate::sim::step(&mut s, &mut world, &mut crate::sim::NoBrain, &ins, &mut ev);
            rt.on_events(&s, &ev[n..]);
        }
        let hits = ev.iter().filter_map(|e| e.kind.get::<ev::Hit>().filter(|h| h.by == 1000).map(|h| (e.tick, h.health, h.blocked))).collect();
        (server, player, hits)
    }

    /// What the striker's game shows of its own hits the first time its sim runs their ticks: its own inputs at once (its
    /// prediction), a server input only once it has arrived. The game's sim runs `client.rs sample_tick` ahead of the server and
    /// a relay takes half a round trip, so a server input decided at T is in it from its local tick T + `relay_lead_ticks`.
    fn striker_sees(server: &[(Tick, Input)], player: &[Input], known_after: Tick, until: Tick) -> (Vec<(Tick, f32, bool)>, Vec<InputKind>) {
        let mut s = State::new(0);
        let mut p = Entity::new(1000, EKind::Player, 0x14, Vec3::new(0.0, 110.0, 0.0), std::f32::consts::PI);
        p.client = 1;
        s.insert(p);
        s.insert(Entity::new(2000, EKind::Npc, 0x13479, Vec3::ZERO, 0.0));
        s.ext.combat.fighters.insert(1000, crate::combat::Fighter::new(bandit()));
        s.ext.combat.fighters.insert(2000, crate::combat::Fighter::new(bandit()));
        let (mut world, mut ev, mut late) = (Open, Vec::new(), Vec::new());
        for _ in 0..until {
            let x = s.tick;
            let mut ins: Vec<Input> = player.iter().filter(|i| i.tick == x).cloned().collect();
            for (decided, i) in server.iter().filter(|(_, i)| i.tick == x) {
                if decided + known_after <= x {
                    ins.push(i.clone());
                } else {
                    late.push(i.kind.clone()); // played without it: the game finds out after it showed this tick
                }
            }
            ins.sort_by_key(|i| (i.tick, i.seq));
            crate::sim::step(&mut s, &mut world, &mut crate::sim::NoBrain, &ins, &mut ev);
        }
        let hits = ev.iter().filter_map(|e| e.kind.get::<ev::Hit>().filter(|h| h.by == 1000).map(|h| (e.tick, h.health, h.blocked))).collect();
        (hits, late)
    }

    /// (round 451, the tenet: right first time) The race of simfight round 449 without the network: the bandit's guard (and any
    /// of her decisions) stamped for the tick after it was made reaches the striker's game after its sim has run that tick, so
    /// the striker shows a blow the server blocked as unblocked (or a reach the server's move changed) until the settle corrects
    /// it. Stamped the games' relay lead ahead (Runtime::set_lead), every decision is in the striker's sim before its tick and
    /// its first showing of every blow is the server's. The runtime also never decides an action while its last is in flight.
    #[test]
    fn decisions_stamped_the_relay_lead_ahead_reach_the_striker_in_time() {
        let known_after = crate::client::relay_lead_ticks(0.15, crate::client::MARGIN_S); // simfight's 150 ms round trip
        let (mut raced, mut blocked_any) = (0, 0);
        let mut late_kinds = std::collections::BTreeSet::new();
        for seed in 1..=12u64 {
            for lead in [0, known_after] {
                let (server, player, hits) = duel(seed, lead, 60, 47);
                let until = 54 * 12;
                let (shown, late) = striker_sees(&server, &player, known_after, until);
                blocked_any += hits.iter().filter(|h| h.2).count();
                if lead == 0 {
                    if shown != hits {
                        raced += 1;
                        late_kinds.extend(late.iter().map(|k| format!("{k:?}").split([' ', '(', '{']).next().unwrap_or("").to_string()));
                    }
                } else {
                    assert!(late.is_empty(), "seed {seed}: {} server inputs reached the striker after its sim ran their tick", late.len());
                    assert_eq!(shown, hits, "seed {seed}: the striker's first showing of its blows is the server's");
                    // never a second action decided while one is on its way into the sim (one decision may hold two: a guard lowered, an attack)
                    let acts: Vec<(Tick, Tick)> = server.iter().filter(|(_, i)| !matches!(i.kind, InputKind::Move { .. })).map(|(d, i)| (*d, i.tick)).collect();
                    for w in acts.windows(2) {
                        assert!(w[1].0 == w[0].0 || w[1].0 >= w[0].1, "seed {seed}: an action decided at {} while the one decided at {} lands at {}", w[1].0, w[0].0, w[0].1);
                    }
                    // the same inputs, the same run (determinism)
                    assert_eq!(duel(seed, lead, 60, 47).2, hits);
                }
            }
        }
        eprintln!("lead 0: {raced} of 12 duels showed the striker a blow the server changed; the late inputs were {late_kinds:?}; blocked hits {blocked_any}");
        assert!(raced > 0, "the race is not reproduced: no duel's first showing differed with no lead");
    }
}
