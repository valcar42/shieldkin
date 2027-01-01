//! The story's flyers (mq-run round 50): a dragon that a running quest's alias holds and puts on a Patrol, flown by the server as a
//! straight 3D line from where it is when the story enables it through its patrol's markers (the package's target, then that marker's
//! linked references), at the flying race's speed, so the story's trigger volumes test the server's own pose of it (storytrig.rs
//! `npc_pose`, main.rs `tick_npc_triggers`).
//!
//! MQ101 99: defaultSetStageTRIGSpecificActor on 0010660B (TriggerActor 00032B94, Alduin's base; a box at (22474, -83662, 11894)) sets it
//! when Alduin flies into the box. Alduin (00032DB7, placed initially disabled at (22508, -85386, 12037)) is MQ101's alias 30, whose stack
//! has MQ101AlduinApproachPatrol 000D07F4 (Patrol, GetStage MQ101 < 130, target the marker 000D07F0 at (22597, -83942, 12671) inside
//! the box, linked on to 000D07F3). Each game's engine flies him there; before this round the server tested only the owner game's
//! reported pose of him (round 45's owner triggers), so 99 waited on a game's engine and its report.
//!
//! A stand-in, not the engine's flight: the engine's flying Patrol steers a banking path (the Dragon_Flying_MT turn rate) and lands or
//! orbits by its own procedures; this is the straight line at the cruise speed. The tenet gap stays: every game still flies its own
//! Alduin (his pose is each game's engine), so the dragon on each screen is the same only as far as the engines agree. A true server
//! puppet needs the flying procedures on the server (the Patrol / Orbit / Perch / Land packages' flight paths, decompiled), his pose
//! streamed to every game as the server's horses are (kNpcBatch), and the games' own flight of him turned off (a puppet flyer: no
//! flying AI, the animation graph's fly states driven from the stream).

use std::collections::BTreeMap;

/// RACE DATA flag "Flies" (DragonRace and AlduinRace: flags 01158D80, races.txt).
pub const RACE_FLIES: u32 = 0x80;
/// Dragon_Flying_MT 0001BCFA (the fly= movement type of DragonRace and AlduinRace, movement.txt RM lines): SPED forward walk 2000 units/s,
/// the pace a Patrol flies (its run, 7400, is the dive).
pub const FLY_SPEED: f32 = 2000.0;
/// (mq-run round 304) The flying turn rate, rad/s: Dragon_Flying_MT 0001BCFA SPED rotate-in-place walk/run 1.5708 (movement.txt), the same
/// as the game setting fFlyingActorDefaultTurningSpeed 1.5708 (combat.json gmst; string at 0x14162D698 in the VR executable). An orbit at
/// FLY_SPEED turns FLY_SPEED / radius rad/s: a radius under FLY_SPEED / FLY_TURN (1273) is tighter than a dragon turns.
pub const FLY_TURN: f32 = 1.5708;
/// At most this many markers along a route (a looped route is cut at its first repeat).
pub const MAX_ROUTE: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub struct Flight {
    pub pkg: u32,
    pub space: u32,
    /// where it starts, then each marker
    pub path: Vec<[f32; 3]>,
    pub t0: f64,
    /// (mq-run round 142) past its last marker: its End has been told (`take_package_events`), once
    pub ended: bool,
}

#[derive(Default)]
pub struct Flyers {
    pub flights: BTreeMap<u32, Flight>,
    /// (mq-run round 142) a flight left for another Patrol before it got to its end: (actor, the old package), its Change to tell
    changed: Vec<(u32, u32)>,
}

/// (mq-run round 142, `SK_FLIGHT_PACKAGE_ENDS`, default on; 0: off, the flights' packages never end on the server as before) a flight
/// the server flies is the package's run: at its last marker the Patrol completes (End), and one left for another Patrol before that
/// changed (Change), so the package's fragments run in the story's VM (Story::package_event) as the engine runs them where its AI
/// flies the dragon. Leg 6 (batch-1130-1418/285677df-1): MQ106 120 is set only by Alduin's MQ106AlduinEscape 0003581D (`PF 0003581D
/// end ... Fragment_0`, `change ... Fragment_1`, both SetStage(120)); the server flew it at MQ106 100 with Alduin the story's puppet in
/// every game, and the stage never came (7 minutes at 110).
pub fn package_ends_on() -> bool {
    std::env::var("SK_FLIGHT_PACKAGE_ENDS").map_or(true, |v| v != "0")
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// The point `d` units along `path` (None past its end, or for an empty path).
pub fn along(path: &[[f32; 3]], d: f32) -> Option<[f32; 3]> {
    let mut left = d.max(0.0);
    if path.len() == 1 {
        return (left == 0.0).then_some(path[0]);
    }
    for w in path.windows(2) {
        let seg = dist(w[0], w[1]);
        if left <= seg {
            let f = if seg > 0.0 { left / seg } else { 0.0 };
            return Some([w[0][0] + (w[1][0] - w[0][0]) * f, w[0][1] + (w[1][1] - w[0][1]) * f, w[0][2] + (w[1][2] - w[0][2]) * f]);
        }
        left -= seg;
    }
    None
}

impl Flyers {
    /// `actor` is on the flying Patrol `pkg` now: a new flight from `from` through `route` (true), or the one it flies already (false).
    pub fn want(&mut self, actor: u32, pkg: u32, space: u32, from: [f32; 3], route: &[[f32; 3]], now: f64) -> bool {
        if self.flights.get(&actor).is_some_and(|f| f.pkg == pkg) {
            return false;
        }
        if let Some(old) = self.flights.get(&actor).filter(|f| !f.ended) {
            self.changed.push((actor, old.pkg));
        }
        let mut path = vec![from];
        path.extend(route.iter().copied().take(MAX_ROUTE));
        self.flights.insert(actor, Flight { pkg, space, path, t0: now, ended: false });
        true
    }

    /// `actor` is not on a flying Patrol (disabled, another package, the quest's alias let it go): its flight ends.
    pub fn stop(&mut self, actor: u32) -> bool {
        self.flights.remove(&actor).is_some()
    }

    /// (round 142) The flights' package events since the last call, in order: each one left for another Patrol before its end (Change),
    /// then each one past its last marker at `now`, once (End). The caller runs their fragments (Story::package_event).
    pub fn take_package_events(&mut self, now: f64) -> Vec<(u32, u32, crate::papyrus::model::PackageWhen)> {
        use crate::papyrus::model::PackageWhen;
        let mut out: Vec<(u32, u32, PackageWhen)> = self.changed.drain(..).map(|(a, p)| (a, p, PackageWhen::Change)).collect();
        for (&a, f) in self.flights.iter_mut().filter(|(_, f)| !f.ended) {
            if along(&f.path, ((now - f.t0) as f32) * FLY_SPEED).is_none() {
                f.ended = true;
                out.push((a, f.pkg, PackageWhen::End));
            }
        }
        out
    }

    /// (round 505) Every running flight's pose put in the story's model (`Model::fly_to`), as Held and Aloft put theirs: the story's place
    /// is where the flight has the flyer. A flight at its end leaves it at its last point, written once (the step `take_package_events`
    /// marks it ended; an ended flight writes nothing more, so a later MoveTo stands). Call before `take_package_events`. The lines to log.
    pub fn place(&self, st: &mut crate::story::Story, now: f64) -> Vec<String> {
        let mut log = Vec::new();
        for (&a, f) in self.flights.iter().filter(|(_, f)| !f.ended) {
            let pose = along(&f.path, ((now - f.t0) as f32) * FLY_SPEED);
            let Some(p) = pose.or_else(|| f.path.last().copied()) else { continue };
            st.model_mut().fly_to(a, f.space, p);
            if pose.is_none() {
                log.push(format!("flyers: {a:08X}'s Patrol {:08X} ends at ({:.0}, {:.0}, {:.0}) in {:08X}: its place in the story from now", f.pkg, p[0], p[1], p[2], f.space));
            }
        }
        log
    }

    /// Every flight's pose now: (actor, space, position); a flight past its last marker has none (the next package is the engine's).
    pub fn poses(&self, now: f64) -> Vec<(u32, u32, [f32; 3])> {
        self.flights.iter().filter(|(_, f)| !(f.ended && lands_on_perch_on())).filter_map(|(&a, f)| along(&f.path, ((now - f.t0) as f32) * FLY_SPEED).map(|p| (a, f.space, p))).collect()
    }
}

/// A patrol's markers from its first: each marker's first linked reference without a keyword, until the chain ends or comes back.
pub fn route(first: u32, mut next: impl FnMut(u32) -> Option<(u32, [f32; 3], u32)>) -> Vec<(u32, [f32; 3])> {
    let mut out: Vec<(u32, [f32; 3])> = Vec::new();
    let mut at = first;
    let mut space0 = None;
    while at != 0 && out.len() < MAX_ROUTE {
        let Some((space, pos, link)) = next(at) else { break };
        if *space0.get_or_insert(space) != space || out.iter().any(|&(_, p)| p == pos) {
            break; // (another space, or a loop: the route is cut there)
        }
        out.push((space, pos));
        at = link;
    }
    out
}

/// One wanted flight: (actor, its Patrol package, the space, where it is, the route's markers).
pub type Want = (u32, u32, u32, [f32; 3], Vec<[f32; 3]>);

/// (r989, 12-24; r1009) `SK_FLYER_OWNS_BODY` (default on; `0`: off): a body the server flies has one writer from take-off to its next driver.
/// - In flight (a Patrol's flight, a story-held flight, a flight after its scene: `owns_body`) it is the flight's alone: no region is
///   offered it, and one that has it lets it go in the pass that flies it. Before, Alduin (00032DB7) at Helgen's exit was flown (Patrol
///   0003CCFA) and walked by the exterior's alias region at once for some 5 s: two writers of one body.
/// - (r1009) A flight that ends leaves it to the next flight, and where none has it the server holds it at the flight's end
///   (`Held::settle`, a puppet on every screen) until a region, a fight or a flight has it. Build 461 had the switch off for want of
///   this: Alduin 0004E9BD between two of MQ304's flights (stage 90) was nobody's once the story actors' let-go time was over.
/// OPEN, a stand-in: in the engine he flies on, on his Orbit (MQ304AlduinHideInMist2 000E9978, docs/re/AI.md 24.2). It is in his base's own
/// package list, and `Held` flies an alias stack's Orbits only; until it reads the base's list too, he is held where the flight ended.
pub fn flyer_owns_body_on() -> bool {
    match FLYER_OWNS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_FLYER_OWNS_BODY").map_or(true, |v| v.trim() != "0"), // (r989, 12-24; off in build 461 only, on again since r1009)
    }
}
static FLYER_OWNS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r989, tests) force `flyer_owns_body_on` (None: the environment's).
pub fn set_flyer_owns_body(v: Option<bool>) {
    FLYER_OWNS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// (r989) Does one of the server's flights have `actor`'s body now? (Not a dragon that only may fly: a perched or landed one with no
/// flight, or one at its Patrol's end, is a region's to run.)
pub fn owns_body(flyers: &Flyers, held: &Held, aloft: &Aloft, actor: u32) -> bool {
    flyer_owns_body_on() && (flyers.flights.get(&actor).is_some_and(|f| !f.ended) || held.flown().contains(&actor) || aloft.legs.contains_key(&actor))
}

/// (r1124) Is `actor` on a flight of the server's now, out of combat: a Patrol's, or an Orbit / Hover (`Held`)?
pub fn in_flight(flyers: &Flyers, held: &Held, actor: u32) -> bool {
    flyers.flights.get(&actor).is_some_and(|f| !f.ended) || held.flown().contains(&actor)
}

/// The story's flyers now: each actor a running quest's alias holds that the story has enabled, whose race flies (races.txt), and whose
/// selected alias package is a Patrol to a marker in its own space.
pub fn wanted(st: &mut crate::story::Story, greets: &mut crate::forcegreet::ForceGreets, races: &sk_sim::races::Races, tick: u64) -> Vec<Want> {
    let mut out = Vec::new();
    for (actor, stack) in st.alias_actors() {
        let flies = races.npcs.get(&st.base_of(actor)).and_then(|r| races.get(*r)).is_some_and(|r| r.flags & RACE_FLIES != 0);
        if !flies || !st.ref_enabled(actor) {
            continue;
        }
        // (mq-run round 99) a dragon the story grounded (a script's SetAllowFlying(false), or Dragonrend's Prevent Flying, story.rs
        // `effects_applied`) is not flown: its flight ends where it is, the forced landing (SK_STORY_DRAGONREND=0: flown as before)
        if crate::voice::dragonrend_on() && st.grounded_since(actor).is_some() {
            continue;
        }
        let Some((space, from)) = st.ref_place(actor) else { continue };
        let links = st.ref_links(actor);
        let sel = {
            let (model, _, _) = st.parts();
            let mut env = crate::papyrus::model::ModelEnv::new(model);
            greets.patrol(&mut env, actor, &stack, &links, tick)
        };
        let Some((pkg, first)) = sel else { continue };
        let markers: Vec<[f32; 3]> = route(first, |r| st.ref_link(r)).into_iter().filter(|&(s, _)| s == space).map(|(_, p)| p).collect();
        if !markers.is_empty() {
            out.push((actor, pkg, space, from, markers));
        }
    }
    out
}

impl Flyers {
    /// The wanted flights (`wanted`) applied: a new one starts at `now`, one no longer wanted ends. The lines to log.
    pub fn apply(&mut self, wants: Vec<Want>, now: f64) -> Vec<String> {
        let mut log = Vec::new();
        let keep: std::collections::BTreeSet<u32> = wants.iter().map(|w| w.0).collect();
        for (actor, pkg, space, from, route) in wants {
            if self.want(actor, pkg, space, from, &route, now) {
                let last = route.last().copied().unwrap_or(from);
                log.push(format!(
                    "flyers: {actor:08X} flies its Patrol {pkg:08X} on the server: from ({:.0}, {:.0}, {:.0}) through {} marker(s) to ({:.0}, {:.0}, {:.0}) at {FLY_SPEED} units/s",
                    from[0], from[1], from[2], route.len(), last[0], last[1], last[2]
                ));
            }
        }
        let gone: Vec<u32> = self.flights.keys().copied().filter(|a| !keep.contains(a)).collect();
        for a in gone {
            self.stop(a);
            log.push(format!("flyers: {a:08X}: its flight ends (no flying Patrol now)"));
        }
        log
    }
}

// ---- (mq-run round 98) a story dragon after its scene flight: the combat orbit, the landing, the ground fight -------------------------
//
// MQ301's trap (MQ301DragonAttackScene 00046EF5): Odahviing flies his MQ301DragonInitialApproach flight grab on the server (scenes.rs
// `fly`, simhost `flight_grab_route`); its end is phase 4's, whose Fragment_3 is AdvanceDragonAttackScene(3) (StartCombat). The quest's
// OnUpdate (every 5 s from stage 120) then waits for GetFlyingState 0 (landed) or bleeding out: AdvanceDragonAttackScene(4), whose
// SetAllowFlying(false) keeps him down; his ground fight brings him to the party at the porch's back, across the trap's mouth (trigger
// 00048BB4, TriggerActor Odahviing, stage 5, GetFlyingState 0): AdvanceDragonAttackScene(5), MQ301 180.
//
// What the engine does between the flight grab and the landing is its dragon combat (flying attacks, the decision to land), not
// decompiled. The stand-in, stated: he flies one lap of his alias's Orbit package (MQ301DragonOrbitDragonsreach 00048BB1: around
// WhiterunDragonsreachLandingMarker 000485CE at its InnerRadius 3000, Height 2000 above it) at the flying pace, then lands on the
// orbit's centre in LAND_SECS (GetFlyingState 4 landing, then 0), then walks at Dragon_Default_MT's pace (384 units/s, movement.txt)
// straight to the nearest party member in his space and stops at GROUND_REACH, until StopCombat / StopCombatAlarm (stage 180's
// fragment). The flight states are the server's own (GetFlyingState's writers were not found, docs/re/AI.md 2250).

/// Dragon_Default_MT 0001BCF9 (DragonRace's ground movement type, movement.txt): forward walk and run 384 units/s.
pub const DRAGON_WALK: f32 = 384.0;
/// The landing's length (a stand-in: the engine's landing is an animation-driven state, not decompiled).
pub const LAND_SECS: f64 = 3.0;
/// The ground fight stops this far from its target (a stand-in for the dragon's melee reach; DragonRace's bite reach is not exported).
pub const GROUND_REACH: f32 = 350.0;
/// Points on an orbit's lap.
const ORBIT_POINTS: usize = 16;

#[derive(Clone, Debug, PartialEq)]
enum Leg {
    Orbit { space: u32, path: Vec<[f32; 3]>, centre: [f32; 3], t0: f64 },
    Land { space: u32, from: [f32; 3], to: [f32; 3], t0: f64 },
    Ground,
}

/// The story dragons the server flies after their scene flight (`Model::flying`, not `scene`): `step` each story tick.
#[derive(Default)]
pub struct Aloft {
    legs: BTreeMap<u32, Leg>,
    said: std::collections::BTreeSet<(u32, String)>,
    last: Option<f64>,
}

/// An orbit's lap: from `from` to the circle's nearest point, once round (ORBIT_POINTS), back to that point.
pub fn orbit_lap(from: [f32; 3], centre: [f32; 3], radius: f32, height: f32) -> Vec<[f32; 3]> {
    let a0 = (from[1] - centre[1]).atan2(from[0] - centre[0]);
    let z = centre[2] + height;
    let mut path = vec![from];
    for k in 0..=ORBIT_POINTS {
        let a = a0 + std::f32::consts::TAU * k as f32 / ORBIT_POINTS as f32;
        path.push([centre[0] + radius * a.cos(), centre[1] + radius * a.sin(), z]);
    }
    path
}

impl Aloft {
    /// One step at `now` (seconds): each flown dragon's leg, its pose put in the story's model (`Model::fly_to`). The lines to log.
    pub fn step(&mut self, st: &mut crate::story::Story, greets: &mut crate::forcegreet::ForceGreets, now: f64, tick: u64) -> Vec<String> {
        let mut log = Vec::new();
        let dt = (now - self.last.unwrap_or(now)).clamp(0.0, 1.0) as f32;
        self.last = Some(now);
        if !st.model().flight_on {
            return log;
        }
        let actors: Vec<u32> = st.model().flying.iter().filter(|(_, f)| !f.scene).map(|(&a, _)| a).collect();
        self.legs.retain(|a, _| actors.contains(a));
        for actor in actors {
            let Some(f) = st.model().flying.get(&actor).cloned() else { continue };
            if !st.ref_enabled(actor) || st.is_dead(actor) {
                self.legs.remove(&actor);
                continue;
            }
            let Some((space, at)) = st.ref_place(actor) else { continue };
            let leg = self.legs.get(&actor).cloned();
            match leg {
                None if (1..=4).contains(&f.state) => {
                    let stack = st.alias_packages(actor);
                    let orbit = {
                        let (model, _, _) = st.parts();
                        let mut env = crate::papyrus::model::ModelEnv::new(model);
                        greets.orbit(&mut env, actor, &stack, tick)
                    };
                    let centre = orbit.and_then(|(pkg, loc, r, h, refused)| st.ref_place(loc).filter(|&(s, _)| s == space).map(|(_, c)| (pkg, loc, c, r, h, refused)));
                    let Some((pkg, loc, c, r, h, refused)) = centre else {
                        if self.said.insert((actor, "no orbit".into())) {
                            log.push(format!("flyers: {actor:08X} is aloft with no Orbit package in its alias stack: it stays where it is"));
                        }
                        continue;
                    };
                    let path = if f.allow { orbit_lap(at, c, r, h) } else { vec![at] };
                    log.push(format!(
                        "flyers: {actor:08X} orbits {loc:08X} on its {pkg:08X} (radius {r:.0}, {h:.0} up; one lap, then it lands there: the combat flight's stand-in{})",
                        if refused { "; the package's conditions were refused, taken as its" } else { "" }
                    ));
                    self.legs.insert(actor, Leg::Orbit { space, path, centre: c, t0: now });
                }
                None => {}
                Some(Leg::Orbit { space: sp, path, centre, t0 }) => {
                    let (p, end) = crate::papyrus::model::along_path(&path, ((now - t0) as f32) * FLY_SPEED).unwrap_or((at, true));
                    st.model_mut().fly_to(actor, sp, p);
                    if end || !f.allow {
                        if let Some(m) = st.model_mut().flying.get_mut(&actor) {
                            m.state = 4;
                        }
                        log.push(format!("flyers: {actor:08X} lands at ({:.0}, {:.0}, {:.0})", centre[0], centre[1], centre[2]));
                        self.legs.insert(actor, Leg::Land { space: sp, from: p, to: centre, t0: now });
                    }
                }
                Some(Leg::Land { space: sp, from, to, t0 }) => {
                    let k = (((now - t0) / LAND_SECS) as f32).clamp(0.0, 1.0);
                    let p = [from[0] + (to[0] - from[0]) * k, from[1] + (to[1] - from[1]) * k, from[2] + (to[2] - from[2]) * k];
                    st.model_mut().fly_to(actor, sp, p);
                    if k >= 1.0 {
                        if let Some(m) = st.model_mut().flying.get_mut(&actor) {
                            m.state = 0;
                        }
                        log.push(format!("flyers: {actor:08X} is down (GetFlyingState 0); its ground fight runs"));
                        self.legs.insert(actor, Leg::Ground);
                    }
                }
                Some(Leg::Ground) => {
                    if !f.fight || f.state != 0 {
                        continue;
                    }
                    let d2 = |p: &[f32; 3]| (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2);
                    let near = st.model().party.iter().filter(|(s, _)| *s == space).map(|(_, p)| *p).min_by(|a, b| d2(a).total_cmp(&d2(b)));
                    let Some(goal) = near else { continue };
                    let d = d2(&goal).sqrt();
                    if d <= GROUND_REACH {
                        continue;
                    }
                    let step = (DRAGON_WALK * dt).min(d - GROUND_REACH);
                    let p = [at[0] + (goal[0] - at[0]) / d * step, at[1] + (goal[1] - at[1]) / d * step, at[2]];
                    st.model_mut().fly_to(actor, space, p);
                }
            }
        }
        log
    }

    /// The dragons the server flies (scene flights and `step`'s): where it has them, as trigger bodies.
    pub fn bodies(st: &crate::story::Story) -> Vec<(u32, u32, [f32; 3])> {
        if !st.model().flight_on {
            return Vec::new();
        }
        st.model().flying.iter().filter(|(_, f)| f.state != 0 || f.scene || f.path.len() > 1).filter_map(|(&a, _)| st.ref_place(a).map(|(s, p)| (a, s, p))).collect()
    }
}

// ---- (mq-run round 299) a story-held flyer: the server flies it by its current package, one pose on every screen -------------------
//
// Round 295's finding B (stall-mq206-140-dragonrend): the server held Alduin 0004424B as a story puppet at his placement (56540, -41687,
// 37962) -- the story's place, with no flight -- 6178-6967 units from the players at the summit, beyond the client's write reach
// (PuppetRules.h PlaceRule: a jump over kStepMax 1024 to a place over kLoadedReach 6144 from our player is held), so no game wrote him
// and each engine flew its own copy (2053 -> 40304 units from the server's place over 40 s), and the Dragonrend cone was tested at the
// placement: struck [] on all 24 casts. The server had one writer (the place never moved; Freya's gap stayed 7043 for a minute): what
// moved was each game's own copy. Now the server flies him: his package from the data (packages.txt):
// - MQ206AlduinApproach 0004424F (MQ206PresentDayScene 0004496D's action, phases 0-1): Hover template 000C895C, Hover Location 0004424C
//   (56513, -44696, 37962), Height 0: he holds that point;
// - MQ206AlduinOrbit 00017101 (alias 61's package after): Orbit template 00015B84, TargetLocation 00043785 (the summit, (56044, -47760,
//   36166)), InnerRadius 3000, OuterRadius 8000, Height 3000: he circles the summit 3000 out, 3000 up.
// The pose is put in the story's model (`Model::fly_to`: ref_place, so the story actors' stream, the trigger bodies and the shout cone
// read this one pose); storyactors.rs `set_flown` streams it as is (no navmesh catch-up).
// Grounded (Dragonrend's Prevent Flying or a script's SetAllowFlying(false): Story::grounded_since): he comes down in LAND_SECS to the
// story's forced landing marker when it set one, else straight below his flight's centre (a stand-in, named), GetFlyingState 4 then 0;
// the pending fight (fights.rs `take_story_combat`) takes him once he is down (`aloft`).
// **Stand-ins, named (not decompiled, docs/re/AI.md "Not decompiled": Orbit, Hover, FlightGrab):** the orbit at its InnerRadius at the
// cruise pace FLY_SPEED (which radius between Inner and Outer the engine flies is OPEN), joined by the straight line; the hover holds its
// point; the landing is a straight descent in LAND_SECS (the engine's landing is animation-driven; its spot choice with no forced
// marker is OPEN).
// (round 304, docs/re/AI.md 24.1) Found: the pace FLY_SPEED and the turn rate FLY_TURN are Dragon_Flying_MT's (an orbit at Inner 3000
// turns 0.67 rad/s, inside 1.5708). Still OPEN, stand-ins kept: the radius (InnerRadius here; BGSProcedureOrbitExecState's update
// 0x140426D70 only starts the actor's movement, FUN_1406070A0(actor, 2), the circle is in the movement code, not read), Hover's Height
// reference (taken as above its location), the landing's spot with no forced marker (below the flight's centre) and LAND_SECS.
// (round 305, docs/re/AI.md 24.2; SK_FLIGHT_ENGINE_RULES) Found and applied: the Orbit procedure's update 0x140426090 flies one lap per
// PathingRequestFlyOrbit at a radius drawn uniformly in [Inner, Outer] (`orbit_radius`, the server's roll), TargetLocation.z + Height
// (Hover too, 0x140422EE0: above its location), the code's defaults Inner 3000 / Outer 3500 / Height 1000 for absent inputs; the lap's
// sense from the start point's side of his facing (`orbit_clockwise`, 0x1404A9600). Still OPEN, stand-ins kept: the lap as a circle
// (the engine flies a polygon of max(3, ceil(R / s)) / 2 points, s = the race's Flight Radius, not exported), its start's 3 s skip and
// ground clearance, his facing before his first step (toward the centre), the hover's own motion, the landing's spot with no forced
// marker (below the flight's centre) and LAND_SECS (the landing is the combat flight tree's, 0x14082C680, not read).

/// (mq-run round 299) `SK_STORY_HELD_FLIGHT`: the server flies a story-held flyer by its Orbit / Hover package (default on; 0: off, it
/// stands at the story's place as before).
pub fn held_flight_on() -> bool {
    std::env::var("SK_STORY_HELD_FLIGHT").map_or(true, |v| v != "0")
}

/// (r581) `SK_SERVER_FLIGHT`: the server flies every enabled flying alias actor out of combat from its enable, not only the story
/// actors' puppets (`server_flyers`, added to Held's list), and a flight package's target may be the actor's linked reference by
/// keyword (a Patrol's SingleRef PTDA 3, an Orbit's / Hover's Location PLDT 6: MQ104's Mirmulnir, r580). 0: off, as before r581.
pub fn server_flight_on() -> bool {
    std::env::var("SK_SERVER_FLIGHT").map_or(true, |v| v != "0")
}

/// (r581) The flyers the server owns out of combat (`SK_SERVER_FLIGHT`): every actor a running quest's alias holds with packages,
/// enabled, alive, whose race flies. Held flies the ones on an Orbit / Hover (a Patrol is Flyers'; a fight's are the fight's).
pub fn server_flyers(st: &crate::story::Story, races: &sk_sim::races::Races) -> Vec<u32> {
    if !server_flight_on() {
        return Vec::new();
    }
    st.alias_actors()
        .into_iter()
        .map(|(a, _)| a)
        .filter(|&a| st.ref_enabled(a) && !st.is_dead(a))
        .filter(|&a| races.npcs.get(&st.base_of(a)).and_then(|r| races.get(*r)).is_some_and(|r| r.flags & RACE_FLIES != 0))
        .collect()
}

/// One step of an orbit at the cruise pace: from `at`, along the circle (centre, radius, height above it), anticlockwise seen from above.
/// Off the circle it flies straight at its point a step ahead (joining it); on it, the arc's step. `step` units this frame.
pub fn orbit_step(at: [f32; 3], centre: [f32; 3], radius: f32, height: f32, step: f32) -> [f32; 3] {
    let a0 = (at[1] - centre[1]).atan2(at[0] - centre[0]);
    let a = a0 + if radius > 1.0 { step / radius } else { 0.0 };
    let goal = [centre[0] + radius * a.cos(), centre[1] + radius * a.sin(), centre[2] + height];
    toward(at, goal, step)
}

/// (mq-run round 305) `SK_FLIGHT_ENGINE_RULES`: the held Orbit flies the engine's decompiled rules (docs/re/AI.md 24.2) instead of
/// round 299's stand-ins: the radius drawn per lap in [Inner, Outer], the lap's sense from the start point's side, the procedure's own
/// input defaults (default OFF, round 305: on, leg11_mq206's schedule census went 7 -> 8 above its pin, cause not proven; 1: on).
pub fn flight_engine_rules_on() -> bool {
    std::env::var("SK_FLIGHT_ENGINE_RULES").is_ok_and(|v| v == "1")
}

/// (round 305, found) The Orbit's radius for one lap: FUN_140196550 called by the Orbit procedure's update 0x140426090,
/// lo + (hi - lo) * u32 * 2^-32 with (lo, hi) = (min, max) of (InnerRadius, OuterRadius), drawn once per PathingRequestFlyOrbit (one
/// lap). The engine's u32 is its own generator's; here it is the server's deterministic roll (actor, lap), so every game sees one flight.
pub fn orbit_radius(actor: u32, lap: u32, inner: f32, outer: f32) -> f32 {
    let (lo, hi) = if outer < inner { (outer, inner) } else { (inner, outer) };
    let u = (sk_sim::rng::roll(0x6f72_6269, actor, sk_sim::rng::stream::AI, lap as u64, 0) >> 32) as u32;
    u as f32 * 2.328_306_4e-10 * (hi - lo) + lo
}

/// A horizontal heading as the engine measures it (FUN_141157240: atan2(x, y), clockwise from +y seen from above).
fn heading(v: [f32; 2]) -> f32 {
    v[0].atan2(v[1])
}

/// (round 305, found: PathBuilderFlyOrbitPath 0x1404A9600) The lap's sense: true = clockwise seen from above. The lap's points go
/// round the centre; the start is the nearest point when he is farther than the radius from the centre, else the point most ahead
/// of his `facing` (smallest |bearing|); the sense is clockwise when that point's bearing from his facing is >= 0 (to his right),
/// counter-clockwise when < 0. Stand-ins, OPEN: the engine's point count is max(3, ceil(R / s)) (every other one kept) and it skips
/// points nearer than 3 s, with s the race's Flight Radius x scale (not exported yet): ORBIT_POINTS here, only the point he is on skipped.
pub fn orbit_clockwise(at: [f32; 3], facing: [f32; 2], centre: [f32; 3], radius: f32) -> bool {
    let far = ((at[0] - centre[0]).powi(2) + (at[1] - centre[1]).powi(2)).sqrt() > radius;
    let h0 = heading(facing);
    let bearing = |p: [f32; 2]| {
        let mut b = heading([p[0] - at[0], p[1] - at[1]]) - h0;
        if b < -std::f32::consts::PI {
            b += std::f32::consts::TAU;
        }
        if b > std::f32::consts::PI {
            b -= std::f32::consts::TAU;
        }
        b
    };
    let pts = (0..ORBIT_POINTS).map(|i| {
        let a = std::f32::consts::TAU * i as f32 / ORBIT_POINTS as f32;
        [centre[0] + radius * a.cos(), centre[1] + radius * a.sin()]
    });
    let key = |p: &[f32; 2]| if far { (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) } else { bearing(*p).abs() };
    // the engine skips points nearer than 3 s (s unknown here): only the point he is on (under 1 unit) is skipped, a stand-in
    let start = pts.filter(|p| (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) >= 1.0).min_by(|a, b| key(a).total_cmp(&key(b))).unwrap_or([centre[0], centre[1]]);
    bearing(start) >= 0.0
}

/// One step of an orbit like `orbit_step`, in the given sense (`cw`: clockwise seen from above).
pub fn orbit_step_dir(at: [f32; 3], centre: [f32; 3], radius: f32, height: f32, step: f32, cw: bool) -> [f32; 3] {
    let a0 = (at[1] - centre[1]).atan2(at[0] - centre[0]);
    let da = if radius > 1.0 { step / radius } else { 0.0 };
    let a = if cw { a0 - da } else { a0 + da };
    let goal = [centre[0] + radius * a.cos(), centre[1] + radius * a.sin(), centre[2] + height];
    toward(at, goal, step)
}

/// `at` moved toward `goal` by at most `step`.
pub fn toward(at: [f32; 3], goal: [f32; 3], step: f32) -> [f32; 3] {
    let d = dist(at, goal);
    if d <= step || d < 1e-3 {
        return goal;
    }
    let k = step / d;
    [at[0] + (goal[0] - at[0]) * k, at[1] + (goal[1] - at[1]) * k, at[2] + (goal[2] - at[2]) * k]
}

#[derive(Clone, Debug, PartialEq)]
enum HeldLeg {
    /// flying its package: (package, orbit or hover, centre); (round 305, SK_FLIGHT_ENGINE_RULES) the orbit's lap: its drawn radius,
    /// its sense (clockwise), the lap's number, the angle swept round the centre this lap
    Fly { pkg: u32, orbit: bool, centre: [f32; 3], r: f32, cw: bool, lap: u32, swept: f32 },
    Land { from: [f32; 3], to: [f32; 3], t0: f64 },
    Down,
}

/// The story-held flyers the server flies (`step` each story tick).
#[derive(Default)]
pub struct Held {
    legs: BTreeMap<u32, (u32, HeldLeg)>,
    last: Option<f64>,
    /// (round 305) each flown actor's facing: its last step's horizontal direction (the orbit's start point and sense read it)
    facing: BTreeMap<u32, [f32; 2]>,
    /// (r1009, SK_FLYER_OWNS_BODY) the bodies a flight left and no driver has taken yet (`settle`)
    between: BTreeMap<u32, Between>,
    /// (r1009) every body a flight of the server's had at the last `settle`, with its flight state then
    had: BTreeMap<u32, i32>,
    /// (r1029, SK_FLYER_LANDS_ON_PERCH) the bodies landing on the perch their package seats them on, or down on it (`perch_step`)
    perches: BTreeMap<u32, Perch>,
    /// (r1029, SK_FLIGHT_EVENTS) each flown body's flight state at the last `graph_events` (5: on a perch)
    graph: BTreeMap<u32, i32>,
    /// (r1029) the touch-downs' events whose time has come, for the next `graph_events`
    owed: Vec<(u32, String)>,
}

/// (r1029) A flyer's landing on a perch: the straight line to it at the flying pace, its last part the approach clip, then the touch-down
/// clip in place. `said`: how many of the touch-down's events were sent.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Perch {
    space: u32,
    seat: u32,
    base: u32,
    from: [f32; 3],
    to: [f32; 3],
    t0: f64,
    said: usize,
    down: bool,
}

/// (r1029, 12-25) `SK_FLYER_LANDS_ON_PERCH` (default on; `0`: off): a body the server flies whose package seats it on a perch flies to it and
/// lands there. Before, only the `furn` fact had him there: Alduin (00032DB7) at Helgen was seated on the tower's perch 000AA7DE by his
/// scene's MQ101AlduinPerch1 while his Patrol flew him on to a point 4700 units off, and was held in the air there.
pub fn lands_on_perch_on() -> bool {
    std::env::var("SK_FLYER_LANDS_ON_PERCH").map_or(true, |v| v.trim() != "0") // (r1029, 12-25)
}

/// (r1029, 12-25) `SK_FLIGHT_EVENTS` (default on; `0`: off): the server's flight sends the flight graph's events (`Held::graph_events`).
pub fn flight_events_on() -> bool {
    std::env::var("SK_FLIGHT_EVENTS").map_or(true, |v| v.trim() != "0") // (r1029, 12-25)
}

/// (r1029) A perch's landing: the approach clip's and the touch-down clip's seconds, and the touch-down's events (data/flight-events.txt).
#[derive(Clone, Debug, PartialEq)]
pub struct PerchLanding {
    pub approach: f64,
    pub touchdown: f64,
    pub events: Vec<(String, f64)>,
}

/// (r1029) The landing on a perch of furniture `base` (its own line, else `*`'s).
pub fn perch_landing(base: u32) -> &'static PerchLanding {
    static T: std::sync::OnceLock<BTreeMap<u32, PerchLanding>> = std::sync::OnceLock::new();
    let t = T.get_or_init(|| {
        let mut m = BTreeMap::new();
        for l in include_str!("../data/flight-events.txt").lines().filter(|l| l.starts_with("PERCH ")) {
            let w: Vec<&str> = l.split_whitespace().collect();
            let form = if w[1] == "*" { 0 } else { u32::from_str_radix(w[1], 16).expect("flight-events.txt: a form") };
            let n = |x: &str| x.parse::<f64>().expect("flight-events.txt: seconds");
            let events = w[4..].iter().map(|e| e.split_once('@').map(|(a, b)| (a.to_string(), n(b))).expect("flight-events.txt: event@s")).collect();
            m.insert(form, PerchLanding { approach: n(w[2]), touchdown: n(w[3]), events });
        }
        m
    });
    t.get(&base).unwrap_or_else(|| &t[&0])
}

/// (r1009) A body between two drivers: the flight state its flight left it in, and when.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Between {
    state: i32,
    t0: f64,
}

/// (r1009) A body left in the air is shown cruising (its last state) for this long, a region's pass (once a second) included, and
/// hovering in place after it. A stand-in: the engine has no such gap, its next package runs at once.
const HOVER_AFTER: f64 = 1.0;

impl Held {
    /// (r1029, SK_FLYER_LANDS_ON_PERCH) After the Patrols' `apply` and before their `place`: each actor `seats` has on a furniture (the
    /// server's held seats) while one of the server's flights has it in the air, or left it there, flies on to that perch: its old flight
    /// is over, the last `approach` seconds of the way are the graph's ST_Land (flyState 4), then the touch-down on the perch. The straight
    /// line at FLY_SPEED is the flights' stand-in for the engine's path. `fought`: a fight has it (no landing here). The lines to log.
    pub fn perch_step(&mut self, st: &mut crate::story::Story, flyers: &mut Flyers, races: &sk_sim::races::Races, seats: &BTreeMap<u32, u32>, fought: &dyn Fn(u32) -> bool, now: f64) -> Vec<String> {
        let mut log = Vec::new();
        if !lands_on_perch_on() {
            self.perches.clear();
            return log;
        }
        for (&a, &seat) in seats {
            let flies = races.npcs.get(&st.base_of(a)).and_then(|r| races.get(*r)).is_some_and(|r| r.flags & RACE_FLIES != 0);
            if !flies || self.perches.contains_key(&a) || !st.ref_enabled(a) || st.is_dead(a) || fought(a) {
                continue;
            }
            let aloft = flyers.flights.contains_key(&a)
                || matches!(self.legs.get(&a), Some((_, HeldLeg::Fly { .. })))
                || self.between.get(&a).is_some_and(|b| matches!(b.state, 1..=3));
            let (Some((space, from)), Some((s, to))) = (st.ref_place(a), st.ref_place(seat)) else { continue };
            if !aloft || s != space {
                continue;
            }
            if let Some(f) = flyers.flights.get_mut(&a).filter(|f| !f.ended) {
                f.ended = true; // (kept, ended: the same Patrol, still in his quest's stack, does not start again)
                flyers.changed.push((a, f.pkg));
            }
            self.legs.remove(&a);
            let base = st.base_of(seat);
            log.push(format!(
                "flyers: {a:08X} flies to its perch {seat:08X} ({base:08X}) on the server: from ({:.0}, {:.0}, {:.0}) to ({:.0}, {:.0}, {:.0}) (SK_FLYER_LANDS_ON_PERCH)",
                from[0], from[1], from[2], to[0], to[1], to[2]
            ));
            self.perches.insert(a, Perch { space, seat, base, from, to, t0: now, said: 0, down: false });
        }
        let (legs, owed) = (&self.legs, &mut self.owed);
        self.perches.retain(|&a, p| {
            let flown = legs.contains_key(&a) || flyers.flights.get(&a).is_some_and(|f| !f.ended) || st.model().flying.contains_key(&a);
            let moved = p.down && st.ref_place(a).is_none_or(|(s, at)| s != p.space || dist(at, p.to) > crate::storyactors::SEAT_AGREES);
            if flown || moved || fought(a) || st.is_dead(a) || !st.ref_enabled(a) {
                return false;
            }
            if p.down {
                return true;
            }
            let l = perch_landing(p.base);
            let way = ((dist(p.from, p.to) / FLY_SPEED) as f64).max(l.approach);
            let k = (((now - p.t0) / way) as f32).clamp(0.0, 1.0);
            let at = [p.from[0] + (p.to[0] - p.from[0]) * k, p.from[1] + (p.to[1] - p.from[1]) * k, p.from[2] + (p.to[2] - p.from[2]) * k];
            st.model_mut().fly_to(a, p.space, at);
            let touch = now - p.t0 - way;
            while let Some((e, _)) = l.events.get(p.said).filter(|e| e.1 <= touch) {
                owed.push((a, e.clone()));
                p.said += 1;
            }
            if p.said == l.events.len() && touch >= 0.0 {
                p.down = true;
                log.push(format!("flyers: {a:08X} is down on its perch {:08X} at ({:.0}, {:.0}, {:.0})", p.seat, p.to[0], p.to[1], p.to[2]));
            }
            true
        });
        log
    }

    /// (r1029) The flight state of a landing on a perch: cruising, then landing for the approach and the touch-down; None once down.
    fn perch_state(&self, actor: u32, now: f64) -> Option<FlyState> {
        let p = self.perches.get(&actor).filter(|p| !p.down)?;
        let l = perch_landing(p.base);
        let way = ((dist(p.from, p.to) / FLY_SPEED) as f64).max(l.approach);
        Some(FlyState { state: if now - p.t0 >= way - l.approach { 4 } else { 2 }, target: Some(p.to) })
    }

    /// (r1029, SK_FLIGHT_EVENTS) After every flight's step: the events the flight graph sends on each flown body since the last call
    /// (docs/re/AI.md 35: each state's own on entry; a flight from the ground or a perch leaves by ST_TakeOff; the landing's end on the
    /// ground is FlightLanded, on a perch FlightPerching), and the touch-downs' (data/flight-events.txt). Each once per change of state; a
    /// body seen for the first time sends none (a restored server's landing under way was told). The caller gives each to `Story::anim_event`.
    pub fn graph_events(&mut self, states: &BTreeMap<u32, FlyState>) -> Vec<(u32, String)> {
        let owed = std::mem::take(&mut self.owed);
        if !flight_events_on() {
            self.graph.clear();
            return Vec::new();
        }
        let mut out: Vec<(u32, String)> = Vec::new();
        for (&a, s) in states.iter().filter(|(a, _)| !self.between.contains_key(a)) {
            let was = self.graph.insert(a, s.state);
            let Some(was) = was.filter(|&w| w != s.state) else { continue };
            let mut say = |e: &str| out.push((a, e.to_string()));
            if matches!(was, 0 | 5) && matches!(s.state, 2 | 3 | 6) {
                say("FlightTakeOff");
            }
            match s.state {
                0 => say("FlightLanded"),
                1 => say("FlightTakeOff"),
                2 => say("FlightCruising"),
                3 => say("FlightHovering"),
                4 => say("FlightLanding"),
                _ => {} // (6, a pass: FlightAction, its clip's own trigger and not a state's entry)
            }
        }
        out.extend(owed);
        for (&a, _) in self.perches.iter().filter(|(_, p)| p.down) {
            if self.graph.insert(a, 5) != Some(5) {
                out.push((a, "FlightPerching".to_string()));
            }
        }
        out
    }

    /// (r1009) Is `actor` held between two drivers: the server's, where its flight left it, and free for a region to take?
    pub fn between(&self, actor: u32) -> bool {
        self.between.contains_key(&actor)
    }

    /// (r1009) `between`, and left on the ground (its flight had landed): the server's own detection may start its fight.
    pub fn between_down(&self, actor: u32) -> bool {
        self.between.get(&actor).is_some_and(|b| b.state == 0)
    }

    /// (r1009, SK_FLYER_OWNS_BODY) After every flight's step: a body a flight had at the last call and none has now is held where the
    /// story has it, until `taken` (a region, a fight, the ride, the inn's sim) or a flight has it, it dies, is disabled, or no running
    /// quest's alias holds it. Writes no place: the hold is the story's own place, streamed by the story actors (`set_flights`). The
    /// lines to log (any: the held set changed).
    pub fn settle(&mut self, st: &crate::story::Story, flyers: &Flyers, aloft: &Aloft, taken: &dyn Fn(u32) -> bool, now: f64) -> Vec<String> {
        let mut log = Vec::new();
        if !flyer_owns_body_on() {
            self.between.clear();
            self.had.clear();
            return log;
        }
        let own: BTreeMap<u32, i32> = flown_states(st, self, aloft, flyers, &[], now).into_iter().map(|(a, s)| (a, s.state)).collect();
        for (&a, &state) in self.had.iter().filter(|(a, _)| !own.contains_key(*a)) {
            // (r1029) down on a perch: 5, the graph's ST_Perch (streamed as on the ground, and no fight of the detection's own)
            let state = if self.perches.get(&a).is_some_and(|p| p.down) { 5 } else { state };
            self.between.entry(a).or_insert(Between { state, t0: now });
        }
        self.between.retain(|&a, b| {
            let why = if own.contains_key(&a) {
                "flown again"
            } else if taken(a) {
                "another driver has it"
            } else if st.is_dead(a) || !st.ref_enabled(a) || !st.in_alias(a) || st.ref_place(a).is_none() {
                "dead, disabled or let go by its quest"
            } else {
                if b.t0 == now {
                    log.push(format!("flyers: {a:08X}'s flight is over and no other driver has it: the server holds it where it is (SK_FLYER_OWNS_BODY)"));
                }
                return true;
            };
            if b.t0 != now {
                log.push(format!("flyers: {a:08X}: the hold after its flight ends ({why})"));
            }
            false
        });
        self.had = own;
        log
    }
}

impl Held {
    /// The actors this flies now (aloft or landing): their pose is the server's flight, streamed as is (storyactors.rs `set_flown`).
    pub fn flown(&self) -> std::collections::BTreeSet<u32> {
        self.legs.keys().copied().chain(self.perches.iter().filter(|(_, p)| !p.down).map(|(&a, _)| a)).collect()
    }

    /// Whether `actor` is still in the air here (flying or landing): a fight waits for its landing (fights.rs `take_story_combat`).
    pub fn aloft(&self, actor: u32) -> bool {
        self.legs.get(&actor).is_some_and(|(_, l)| !matches!(l, HeldLeg::Down))
    }

    /// The flight state GetFlyingState would read for it here (2 cruising, 3 hovering, 4 landing, 0 down; None: not flown here).
    pub fn state(&self, actor: u32) -> Option<i32> {
        self.legs.get(&actor).map(|(_, l)| match l {
            HeldLeg::Fly { orbit: true, .. } => 2,
            HeldLeg::Fly { orbit: false, .. } => 3,
            HeldLeg::Land { .. } => 4,
            HeldLeg::Down => 0,
        })
    }

    /// One step at `now`: each `held` actor (the story actors' puppets) whose race flies, enabled and alive, not flown by another of
    /// the server's flights (a scene's flight grab / Aloft: `Model::flying`; a Patrol: `Flyers`), by its package stack (scene action
    /// first: Story::package_actors) when that is an Orbit or a Hover; `landing_of`: the story's forced landing marker for it.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        st: &mut crate::story::Story,
        greets: &mut crate::forcegreet::ForceGreets,
        races: &sk_sim::races::Races,
        held: &[u32],
        other: &dyn Fn(u32) -> bool,
        landing_of: &dyn Fn(u32) -> Option<u32>,
        now: f64,
        tick: u64,
    ) -> Vec<String> {
        let mut log = Vec::new();
        let dt = (now - self.last.unwrap_or(now)).clamp(0.0, 1.0) as f32;
        self.last = Some(now);
        if !held_flight_on() {
            self.legs.clear();
            self.facing.clear();
            return log;
        }
        let stacks: BTreeMap<u32, Vec<u32>> = st.package_actors().into_iter().collect();
        let mut keep = std::collections::BTreeSet::new();
        for &actor in held {
            let flies = races.npcs.get(&st.base_of(actor)).and_then(|r| races.get(*r)).is_some_and(|r| r.flags & RACE_FLIES != 0);
            let landing = self.perches.get(&actor).is_some_and(|p| !p.down); // (r1029, `perch_step`)
            if !flies || landing || !st.ref_enabled(actor) || st.is_dead(actor) || other(actor) || st.model().flying.contains_key(&actor) {
                continue;
            }
            let Some((space, at)) = st.ref_place(actor) else { continue };
            let grounded = st.grounded_since(actor).is_some();
            let cur = self.legs.get(&actor).cloned();
            let next = match cur {
                Some((_, HeldLeg::Down)) if grounded => Some(HeldLeg::Down),
                Some((_, HeldLeg::Land { from, to, t0 })) => {
                    let k = (((now - t0) / LAND_SECS) as f32).clamp(0.0, 1.0);
                    let p = [from[0] + (to[0] - from[0]) * k, from[1] + (to[1] - from[1]) * k, from[2] + (to[2] - from[2]) * k];
                    st.model_mut().fly_to(actor, space, p);
                    if k >= 1.0 {
                        log.push(format!("flyers: {actor:08X} is down at ({:.0}, {:.0}, {:.0}) (GetFlyingState 0): its pending fight may take it", to[0], to[1], to[2]));
                        Some(HeldLeg::Down)
                    } else {
                        Some(HeldLeg::Land { from, to, t0 })
                    }
                }
                Some((_, HeldLeg::Fly { centre, .. })) if grounded => {
                    let to = landing_of(actor).and_then(|m| st.ref_place(m)).filter(|(s, _)| *s == space).map(|(_, p)| p).unwrap_or(centre);
                    log.push(format!(
                        "flyers: {actor:08X} is grounded (the story's Prevent Flying): lands from ({:.0}, {:.0}, {:.0}) at ({:.0}, {:.0}, {:.0}) in {LAND_SECS} s",
                        at[0], at[1], at[2], to[0], to[1], to[2]
                    ));
                    Some(HeldLeg::Land { from: at, to, t0: now })
                }
                _ if grounded => None,
                _ => {
                    let stack = stacks.get(&actor).cloned().unwrap_or_else(|| st.alias_packages(actor));
                    let links = st.ref_links(actor);
                    let sel = {
                        let (model, _, _) = st.parts();
                        let mut env = crate::papyrus::model::ModelEnv::new(model);
                        greets.flight_package(&mut env, actor, &stack, &links, tick)
                    };
                    // (r850) round a place in another worldspace (MQ102AlduinEscapeToSkuldafn 000BECCF, Alduin after Helgen): no flight of this
                    // one leads there; he stays the server's, in the air where his last flight left him, until the story disables or moves
                    // him (a stand-in: what the engine's failed flight path does there is not decompiled). Before, no server part had him.
                    let away = |s: u32| s != space && st.space_is_exterior(s) && st.space_is_exterior(space);
                    let c = sel.and_then(|(pkg, orbit, loc, r, ro, h)| match st.ref_place(loc)? {
                        (s, c) if s == space => Some((pkg, orbit, loc, c, r, ro, h)),
                        (s, _) if away(s) => Some((pkg, false, loc, at, 0.0, 0.0, 0.0)),
                        _ => None,
                    });
                    match c {
                        Some((pkg, orbit, loc, c, inner, outer, h)) => {
                            let step = FLY_SPEED * dt;
                            // (round 305) the engine's lap (SK_FLIGHT_ENGINE_RULES): a radius drawn per lap, the sense from the start
                            // point's side of his facing (his last step's direction; none yet: toward the centre, a stand-in, OPEN)
                            let engine = orbit && flight_engine_rules_on();
                            let (mut r, mut cw, mut lap, mut swept) = match &cur {
                                Some((_, HeldLeg::Fly { pkg: q, r, cw, lap, swept, .. })) if *q == pkg && engine => (*r, *cw, *lap, *swept),
                                _ => (inner, false, 0, 0.0),
                            };
                            let new_lap = engine && (!matches!(&cur, Some((_, HeldLeg::Fly { pkg: q, .. })) if *q == pkg) || swept.abs() >= std::f32::consts::TAU);
                            if new_lap {
                                lap = if swept.abs() >= std::f32::consts::TAU { lap + 1 } else { 0 };
                                swept = 0.0;
                                r = orbit_radius(actor, lap, inner, outer);
                                let facing = self.facing.get(&actor).copied().unwrap_or([c[0] - at[0], c[1] - at[1]]);
                                cw = orbit_clockwise(at, facing, [c[0], c[1], c[2] + h], r);
                            }
                            let p = if !orbit {
                                toward(at, [c[0], c[1], c[2] + h], step)
                            } else if engine {
                                orbit_step_dir(at, c, r, h, step, cw)
                            } else {
                                orbit_step(at, c, inner, h, step)
                            };
                            if engine {
                                let a0 = (at[1] - c[1]).atan2(at[0] - c[0]);
                                let mut d = (p[1] - c[1]).atan2(p[0] - c[0]) - a0;
                                if d < -std::f32::consts::PI {
                                    d += std::f32::consts::TAU;
                                }
                                if d > std::f32::consts::PI {
                                    d -= std::f32::consts::TAU;
                                }
                                swept += d;
                            }
                            if (p[0] - at[0]).abs() + (p[1] - at[1]).abs() > 1e-3 {
                                self.facing.insert(actor, [p[0] - at[0], p[1] - at[1]]);
                            }
                            st.model_mut().fly_to(actor, space, p);
                            if !matches!(&cur, Some((_, HeldLeg::Fly { pkg: q, .. })) if *q == pkg) {
                                log.push(format!(
                                    "flyers: {actor:08X} (the story holds it) flies its {} {pkg:08X} on the server: {} {loc:08X} at ({:.0}, {:.0}, {:.0}){}",
                                    if orbit { "Orbit" } else { "Hover" },
                                    if orbit { "around" } else { "at" },
                                    c[0], c[1], c[2],
                                    if orbit { format!(", radius {r:.0}{}, {h:.0} up", if engine { format!(" (lap {lap} in [{inner:.0}, {outer:.0}], {})", if cw { "clockwise" } else { "anticlockwise" }) } else { String::new() }) } else { format!(", {h:.0} up") }
                                ));
                            }
                            Some(HeldLeg::Fly { pkg, orbit, centre: c, r, cw, lap, swept })
                        }
                        None => None,
                    }
                }
            };
            if let Some(leg) = next {
                self.legs.insert(actor, (space, leg));
                keep.insert(actor);
            }
        }
        let gone: Vec<u32> = self.legs.keys().copied().filter(|a| !keep.contains(a)).collect();
        for a in gone {
            self.legs.remove(&a);
            self.facing.remove(&a);
        }
        log
    }
}

// ---- (mq-run round 303) the flight state of every flyer the server flies: one source for the games' `shieldkin.npc fly` stream ----
//
// Five writers fly a dragon on the server; each gives its state here, and `fly_states` is the one place that reads them (flystate.rs
// streams it): Held (round 299: a story-held flyer's Orbit / Hover, landing, down), Aloft (round 98: after a scene's flight grab, its
// orbit lap, landing and ground fight: `Model::flying`'s state), a scene's flight grab itself (`Model::flying` with `scene`: its state,
// 2), a Patrol (Flyers: 2 until its last marker) and a fight's hop (fights.rs `dragon_flights`: 2 in the hop, 0 on the ground). States
// are GetFlyingState's: 0 ground, 2 cruising, 3 hovering, 4 landing; the target is where the flight is headed (an orbit's or hover's
// centre, a landing's spot, a route's last marker), None on the ground.

/// (round 303) One flyer's flight state as the server flies it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlyState {
    pub state: i32,
    pub target: Option<[f32; 3]>,
}

impl Held {
    /// (round 303) Where its flight is headed: the orbit's or hover's centre, the landing's spot; None once down.
    pub fn target(&self, actor: u32) -> Option<[f32; 3]> {
        self.legs.get(&actor).and_then(|(_, l)| match l {
            HeldLeg::Fly { centre, .. } => Some(*centre),
            HeldLeg::Land { to, .. } => Some(*to),
            HeldLeg::Down => None,
        })
    }
}

impl Aloft {
    /// (round 303) Whether this flies `actor` now (a leg), and where to: the orbit's centre (its landing spot), the landing's spot; None
    /// on the ground (its ground fight walks it).
    pub fn leg_target(&self, actor: u32) -> Option<Option<[f32; 3]>> {
        self.legs.get(&actor).map(|l| match l {
            Leg::Orbit { centre, .. } => Some(*centre),
            Leg::Land { to, .. } => Some(*to),
            Leg::Ground => None,
        })
    }
}

/// (round 303) Every flyer the server flies now, by actor (later writers win: a fight's hop, a Patrol, a scene flight / Aloft, Held).
/// (r1009) And the bodies between two drivers, where their flight left them (`Held::settle`).
pub fn fly_states(st: &crate::story::Story, held: &Held, aloft: &Aloft, flyers: &Flyers, fight: &[(u32, i32, Option<[f32; 3]>)], now: f64) -> BTreeMap<u32, FlyState> {
    let mut out = flown_states(st, held, aloft, flyers, fight, now);
    for (&a, b) in &held.between {
        let state = match b.state {
            1 | 2 if now - b.t0 >= HOVER_AFTER => 3,
            5 => 0, // (r1029) on its perch
            s => s,
        };
        out.entry(a).or_insert_with(|| FlyState { state, target: st.ref_place(a).map(|p| p.1).filter(|_| state != 0) });
    }
    out
}

/// (r1009) `fly_states` of the flights alone: every body one of the server's flights has now.
fn flown_states(st: &crate::story::Story, held: &Held, aloft: &Aloft, flyers: &Flyers, fight: &[(u32, i32, Option<[f32; 3]>)], now: f64) -> BTreeMap<u32, FlyState> {
    let mut out = BTreeMap::new();
    for &(a, state, target) in fight {
        out.insert(a, FlyState { state, target });
    }
    // (r934: a dragon in the server's fight is the fight's, whatever Patrol he was on when it took him)
    for (&a, f) in flyers.flights.iter().filter(|(a, f)| !f.ended && !(crate::airfight::on() && fight.iter().any(|x| x.0 == **a))) {
        if along(&f.path, ((now - f.t0) as f32) * FLY_SPEED).is_some() {
            out.insert(a, FlyState { state: 2, target: f.path.last().copied() });
        }
    }
    if st.model().flight_on {
        for (&a, f) in &st.model().flying {
            if f.scene {
                out.insert(a, FlyState { state: f.state, target: f.path.last().copied() });
            } else if let Some(t) = aloft.leg_target(a) {
                out.insert(a, FlyState { state: f.state, target: t });
            }
        }
    }
    for a in held.flown() {
        if let Some(s) = held.state(a) {
            out.insert(a, FlyState { state: s, target: held.target(a) });
        } else if let Some(s) = held.perch_state(a, now) {
            out.insert(a, s); // (r1029)
        }
    }
    out
}

// ---- (mq-run round 308) the runtime record: the flights' legs in a campaign's runtime.txt (story.rs `runtime_record_with`) -------------
// One line per flown actor (`aloft`, `held`, `pflight`, `pchanged`), floats as their bits (exact), times as their age at `now` (the
// caller's clock: a restored server's clock starts again, so a leg's time base is kept as its age). `check_record` reads every line
// and changes nothing (the record's all-or-nothing rule); `apply_record` puts a checked record in.

/// The tags of the flyers' lines in the runtime record.
pub const RECORD_TAGS: [&str; 6] = ["aloft", "held", "pflight", "pchanged", "between", "perch"];

fn rec_f(x: f32) -> String {
    format!("{:08X}", x.to_bits())
}
fn rec_age(now: f64, t0: f64) -> String {
    format!("{:016X}", (now - t0).to_bits())
}
fn rec_pt(p: [f32; 3]) -> String {
    format!("{}:{}:{}", rec_f(p[0]), rec_f(p[1]), rec_f(p[2]))
}
fn rec_path(v: &[[f32; 3]]) -> String {
    if v.is_empty() {
        "-".into()
    } else {
        v.iter().map(|&p| rec_pt(p)).collect::<Vec<_>>().join(",")
    }
}
fn rd_hex(t: &str) -> Result<u32, String> {
    u32::from_str_radix(t, 16).map_err(|_| format!("not hex: {t}"))
}
fn rd_age(now: f64, t: &str) -> Result<f64, String> {
    let a = u64::from_str_radix(t, 16).map(f64::from_bits).map_err(|_| format!("not a time: {t}"))?;
    a.is_finite().then_some(now - a).ok_or(format!("not a time: {t}"))
}
fn rd_pt(t: &str) -> Result<[f32; 3], String> {
    let v: Vec<&str> = t.split(':').collect();
    let [x, y, z] = v[..] else { return Err(format!("not a point: {t}")) };
    let p = [f32::from_bits(rd_hex(x)?), f32::from_bits(rd_hex(y)?), f32::from_bits(rd_hex(z)?)];
    p.iter().all(|c| c.is_finite()).then_some(p).ok_or(format!("not a point: {t}"))
}
fn rd_path(t: &str) -> Result<Vec<[f32; 3]>, String> {
    if t == "-" {
        return Ok(Vec::new());
    }
    t.split(',').map(rd_pt).collect()
}

/// The flights of a runtime record, read (`check_record`) and not yet applied (`apply_record`).
#[derive(Default)]
pub struct FlyersRecord {
    aloft: BTreeMap<u32, Leg>,
    held: BTreeMap<u32, (u32, HeldLeg)>,
    flights: BTreeMap<u32, Flight>,
    changed: Vec<(u32, u32)>,
    between: BTreeMap<u32, Between>, // (r1009)
    perches: BTreeMap<u32, Perch>,   // (r1029)
}

/// Reads the flyers' lines of a runtime record (`aloft`/`held`/`pflight`/`pchanged`; any other line is an error) at the caller's
/// clock `now`. Nothing changes.
pub fn check_record(lines: &[String], now: f64) -> Result<FlyersRecord, String> {
    let mut r = FlyersRecord::default();
    for l in lines {
        let t: Vec<&str> = l.split(' ').collect();
        let bad = || format!("bad flyers line `{l}`");
        match (t[0], t.len()) {
            ("aloft", 3..) => {
                let a = rd_hex(t[1])?;
                let leg = match (t[2], t.len()) {
                    ("orbit", 7) => Leg::Orbit { space: rd_hex(t[3])?, path: rd_path(t[4])?, centre: rd_pt(t[5])?, t0: rd_age(now, t[6])? },
                    ("land", 7) => Leg::Land { space: rd_hex(t[3])?, from: rd_pt(t[4])?, to: rd_pt(t[5])?, t0: rd_age(now, t[6])? },
                    ("ground", 3) => Leg::Ground,
                    _ => return Err(bad()),
                };
                r.aloft.insert(a, leg);
            }
            ("held", 4..) => {
                let (a, space) = (rd_hex(t[1])?, rd_hex(t[2])?);
                let leg = match (t[3], t.len()) {
                    // (round 305's lap: radius, sense, lap number, angle swept; a round 308 file without them restores a fresh lap)
                    ("fly", 7) if matches!(t[5], "0" | "1") => HeldLeg::Fly { pkg: rd_hex(t[4])?, orbit: t[5] == "1", centre: rd_pt(t[6])?, r: 0.0, cw: true, lap: 0, swept: 0.0 },
                    ("fly", 9) if matches!(t[5], "0" | "1") && matches!(t[8], "0" | "1") => {
                        let lap = rd_pt(t[7])?;
                        HeldLeg::Fly { pkg: rd_hex(t[4])?, orbit: t[5] == "1", centre: rd_pt(t[6])?, r: lap[0], cw: t[8] == "1", lap: lap[1].to_bits(), swept: lap[2] }
                    }
                    ("land", 7) => HeldLeg::Land { from: rd_pt(t[4])?, to: rd_pt(t[5])?, t0: rd_age(now, t[6])? },
                    ("down", 4) => HeldLeg::Down,
                    _ => return Err(bad()),
                };
                r.held.insert(a, (space, leg));
            }
            ("pflight", 7) if matches!(t[6], "0" | "1") => {
                let a = rd_hex(t[1])?;
                r.flights.insert(a, Flight { pkg: rd_hex(t[2])?, space: rd_hex(t[3])?, path: rd_path(t[4])?, t0: rd_age(now, t[5])?, ended: t[6] == "1" });
            }
            ("pchanged", 3) => r.changed.push((rd_hex(t[1])?, rd_hex(t[2])?)),
            ("between", 4) => {
                r.between.insert(rd_hex(t[1])?, Between { state: rd_hex(t[2])? as i32, t0: rd_age(now, t[3])? });
            }
            ("perch", 10) => {
                let p = Perch {
                    space: rd_hex(t[2])?,
                    seat: rd_hex(t[3])?,
                    base: rd_hex(t[4])?,
                    from: rd_pt(t[5])?,
                    to: rd_pt(t[6])?,
                    t0: rd_age(now, t[7])?,
                    said: rd_hex(t[8])? as usize,
                    down: t[9] == "1",
                };
                r.perches.insert(rd_hex(t[1])?, p);
            }
            _ => return Err(bad()),
        }
    }
    Ok(r)
}

/// The record's lines for the server's three flight keepers at `now` (the clock their `step` is given).
pub fn record(aloft: &Aloft, held: &Held, flyers: Option<&Flyers>, now: f64) -> Vec<String> {
    let mut out = Vec::new();
    for (a, leg) in &aloft.legs {
        out.push(match leg {
            Leg::Orbit { space, path, centre, t0 } => format!("aloft {a:08X} orbit {space:08X} {} {} {}", rec_path(path), rec_pt(*centre), rec_age(now, *t0)),
            Leg::Land { space, from, to, t0 } => format!("aloft {a:08X} land {space:08X} {} {} {}", rec_pt(*from), rec_pt(*to), rec_age(now, *t0)),
            Leg::Ground => format!("aloft {a:08X} ground"),
        });
    }
    for (a, (space, leg)) in &held.legs {
        out.push(match leg {
            HeldLeg::Fly { pkg, orbit, centre, r, cw, lap, swept } => {
                format!("held {a:08X} {space:08X} fly {pkg:08X} {} {} {} {}", *orbit as u8, rec_pt(*centre), rec_pt([*r, f32::from_bits(*lap), *swept]), *cw as u8)
            }
            HeldLeg::Land { from, to, t0 } => format!("held {a:08X} {space:08X} land {} {} {}", rec_pt(*from), rec_pt(*to), rec_age(now, *t0)),
            HeldLeg::Down => format!("held {a:08X} {space:08X} down"),
        });
    }
    for (a, b) in &held.between {
        out.push(format!("between {a:08X} {:X} {}", b.state, rec_age(now, b.t0)));
    }
    for (a, p) in &held.perches {
        let (from, to) = (rec_pt(p.from), rec_pt(p.to));
        out.push(format!("perch {a:08X} {:08X} {:08X} {:08X} {from} {to} {} {:X} {}", p.space, p.seat, p.base, rec_age(now, p.t0), p.said, p.down as u8));
    }
    if let Some(f) = flyers {
        for (a, x) in &f.flights {
            out.push(format!("pflight {a:08X} {:08X} {:08X} {} {} {}", x.pkg, x.space, rec_path(&x.path), rec_age(now, x.t0), x.ended as u8));
        }
        for (a, p) in &f.changed {
            out.push(format!("pchanged {a:08X} {p:08X}"));
        }
    }
    out
}

/// Puts a checked record in: every leg and flight replaced by the record's; the step clocks start again. Returns how many.
pub fn apply_record(r: FlyersRecord, aloft: &mut Aloft, held: &mut Held, flyers: Option<&mut Flyers>) -> usize {
    let n = r.aloft.len() + r.held.len() + r.flights.len() + r.between.len() + r.perches.len();
    // (r1009) what flew at the save, so that a flight ending in the first pass is held too
    held.had = r.flights.iter().filter(|(_, f)| !f.ended).map(|(&a, _)| (a, 2)).chain(r.aloft.keys().chain(r.held.keys()).map(|&a| (a, 2))).collect();
    held.between = r.between;
    // (r1029) a landing under way flew at the save too; the events it had told are not told again
    held.had.extend(r.perches.iter().filter(|(_, p)| !p.down).map(|(&a, _)| (a, 4)));
    held.graph = r.perches.iter().filter(|(_, p)| p.down).map(|(&a, _)| (a, 5)).collect();
    held.perches = r.perches;
    (aloft.legs, aloft.last) = (r.aloft, None);
    (held.legs, held.last) = (r.held, None);
    if let Some(f) = flyers {
        (f.flights, f.changed) = (r.flights, r.changed);
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    // MQ101's own data (world.txt): Alduin's placement, the patrol markers 000D07F0 -> 000D07F3, the trigger 0010660B
    const ALDUIN: [f32; 3] = [22507.9, -85386.3, 12037.4];
    const M0: [f32; 3] = [22596.4, -83941.6, 12671.1];
    const M3: [f32; 3] = [21060.7, -79529.0, 11209.6];

    #[test]
    fn a_flight_runs_the_line_at_fly_speed_and_ends_at_its_last_marker() {
        let mut f = Flyers::default();
        assert!(f.want(0x32DB7, 0xD07F4, 0x3C, ALDUIN, &[M0, M3], 10.0));
        assert!(!f.want(0x32DB7, 0xD07F4, 0x3C, ALDUIN, &[M0, M3], 11.0), "the same package: the flight it flies already");
        let p = f.poses(10.0);
        assert_eq!(p, vec![(0x32DB7, 0x3C, ALDUIN)]);
        let first = dist(ALDUIN, M0);
        let at = f.poses(10.0 + (first / FLY_SPEED) as f64)[0].2;
        assert!(dist(at, M0) < 1.0, "at the first marker when the line's length at fly speed has passed: {at:?}");
        let total = first + dist(M0, M3);
        assert!(f.poses(10.0 + (total / FLY_SPEED) as f64 + 0.1).is_empty(), "past the last marker: no pose (the engine's next package)");
        assert!(f.stop(0x32DB7));
        assert!(f.poses(10.5).is_empty());
    }

    /// (mq-run round 142) MQ106AlduinEscape 0003581D: Alduin's flight from the mound (leg 6's server log) ends once at its marker: End,
    /// once; a flight replaced by another Patrol before its end: Change for the old one; one replaced after its end: nothing more.
    #[test]
    fn a_flight_past_its_last_marker_ends_its_package_once_and_one_left_early_changes() {
        use crate::papyrus::model::PackageWhen;
        const ALDUIN106: u32 = 0x32DA0;
        const ESCAPE: u32 = 0x3581D;
        let from = [147148.0, 12761.0, -6104.0];
        let to = [186152.0, -38379.0, 14192.0];
        let secs = (dist(from, to) / FLY_SPEED) as f64;
        let mut f = Flyers::default();
        assert!(f.want(ALDUIN106, ESCAPE, 0x3C, from, &[to], 100.0));
        assert!(f.take_package_events(100.0).is_empty(), "just begun: nothing");
        assert!(f.take_package_events(100.0 + secs - 0.5).is_empty(), "on the way: nothing");
        assert_eq!(f.take_package_events(100.0 + secs + 0.1), vec![(ALDUIN106, ESCAPE, PackageWhen::End)], "at the marker: End");
        assert!(f.take_package_events(100.0 + secs + 5.0).is_empty(), "End once");
        assert!(!f.want(ALDUIN106, ESCAPE, 0x3C, from, &[to], 200.0), "still wanted: the same flight, not a new one");
        assert!(f.take_package_events(201.0).is_empty(), "and no second End");
        // (after its end another Patrol: no Change for the finished one)
        assert!(f.want(ALDUIN106, 0xFF8D5, 0x3C, to, &[from], 300.0));
        assert!(f.take_package_events(300.0).is_empty());
        // (before its end another Patrol: the old one's Change)
        assert!(f.want(ALDUIN106, ESCAPE, 0x3C, from, &[to], 310.0));
        let ev = f.take_package_events(310.0);
        assert_eq!(ev, vec![(ALDUIN106, 0xFF8D5, PackageWhen::Change)], "0xFF8D5 left 10 s in: its Change");
        assert!(f.take_package_events(311.0).is_empty());
    }

    /// (mq-run round 299) stall-mq206-140-dragonrend (batch-1202-1334): the server held Alduin 0004424B at his placement, 6178-6967 from
    /// the players (beyond the client's write reach), and the cone was tested there: struck [] on 24 casts. Flown by his MQ206AlduinOrbit
    /// 00017101 (around 00043785, InnerRadius 3000, Height 3000), his pose stays on that circle, within the client's write reach of
    /// the host's cast stand (56224, -48054, 36119), and Dragonrend's first word aimed there from that stand reaches him on the server
    /// with Prevent Flying (the grounding); aimed where the bots' marker had him (the summit), it reaches nothing.
    #[test]
    fn a_held_alduin_orbits_the_summit_and_dragonrend_from_the_bots_stand_grounds_him_there() {
        use crate::voice::{Actor, Voice};
        const ALDUIN: u32 = 0x4424B;
        const SUMMIT: [f32; 3] = [56043.6, -47759.6, 36166.1]; // 00043785
        const PLACED: [f32; 3] = [56540.4, -41686.7, 37961.5]; // 0004424B's placement (the old server place)
        const STAND: [f32; 3] = [56224.0, -48054.0, 36119.0];
        let mut at = PLACED;
        let dt = 1.0f32 / 15.0;
        assert!(dist(PLACED, STAND) > 6144.0, "the old place: beyond the client's kLoadedReach, never written");
        for k in 0..60 * 15 {
            let next = orbit_step(at, SUMMIT, 3000.0, 3000.0, FLY_SPEED * dt);
            assert!(dist(at, next) <= FLY_SPEED * dt + 0.5, "never faster than the cruise pace (frame {k})");
            at = next;
        }
        let r = ((at[0] - SUMMIT[0]).powi(2) + (at[1] - SUMMIT[1]).powi(2)).sqrt();
        assert!((r - 3000.0).abs() < 2.0 && (at[2] - (SUMMIT[2] + 3000.0)).abs() < 1.0, "on the orbit: r {r}, z {}", at[2]);
        assert!(dist(at, STAND) < 6144.0, "within the client's write reach of the players: {}", dist(at, STAND));
        let aim = |to: [f32; 3]| {
            let (dx, dy, dz) = (to[0] - STAND[0], to[1] - STAND[1], to[2] - (STAND[2] + sk_sim::combat::shouts::VOICE_HEIGHT));
            (sk_sim::dmath::atan2(dx, dy), -sk_sim::dmath::atan2(dz, (dx * dx + dy * dy).sqrt()))
        };
        let him = [Actor { form: ALDUIN, pos: at }];
        let mut v = Voice::new(Vec::new());
        let (yaw, pitch) = aim(at);
        let shot = v.shout(1, &format!("00044250 0 {yaw} {pitch}"), 0x3C, STAND, &him, &|_| true, 100.0).unwrap();
        let hit = shot.hits.iter().find(|h| h.target == ALDUIN).expect("Dragonrend reaches the server's Alduin");
        assert!(crate::voice::grounds(&hit.effects, 0.0), "its Prevent Flying grounds him: {:?}", hit.effects);
        let (yaw, pitch) = aim(SUMMIT);
        assert!(v.shout(2, &format!("00044250 0 {yaw} {pitch}"), 0x3C, STAND, &him, &|_| true, 100.0).unwrap().hits.is_empty(), "aimed at the marker: nothing");
    }

    #[test]
    fn the_held_orbit_turns_no_faster_than_a_dragon_turns() {
        // (round 304) on MQ206AlduinOrbit's circle (Inner 3000) at FLY_SPEED, 15 Hz: the heading changes by <= FLY_TURN per second
        let c = [56044.0f32, -47760.0, 36166.0];
        let mut at = [c[0] + 3000.0, c[1], c[2] + 3000.0];
        let dt = 1.0 / 15.0;
        let mut prev: Option<f32> = None;
        for _ in 0..300 {
            let nx = orbit_step(at, c, 3000.0, 3000.0, FLY_SPEED * dt);
            let h = (nx[1] - at[1]).atan2(nx[0] - at[0]);
            if let Some(p) = prev {
                let d = (h - p + std::f32::consts::PI).rem_euclid(2.0 * std::f32::consts::PI) - std::f32::consts::PI;
                assert!(d.abs() / dt <= FLY_TURN, "turned {} rad/s", d.abs() / dt);
            }
            prev = Some(h);
            at = nx;
        }
        assert!(FLY_SPEED / FLY_TURN < 3000.0, "the inner radius is flyable at the pace");
    }

    #[test]
    fn the_held_and_aloft_legs_give_the_stream_its_state_and_target() {
        // (round 303) the state source of the `shieldkin.npc fly` stream: Held's and Aloft's legs
        const C: [f32; 3] = [56043.6, -47759.6, 36166.1];
        const TO: [f32; 3] = [1.0, 2.0, 3.0];
        let mut h = Held::default();
        let cases = [
            (HeldLeg::Fly { pkg: 0x17101, orbit: true, centre: C, r: 3000.0, cw: true, lap: 0, swept: 0.0 }, 2, Some(C)),
            (HeldLeg::Fly { pkg: 0x4424F, orbit: false, centre: C, r: 0.0, cw: true, lap: 0, swept: 0.0 }, 3, Some(C)),
            (HeldLeg::Land { from: C, to: TO, t0: 0.0 }, 4, Some(TO)),
            (HeldLeg::Down, 0, None),
        ];
        for (leg, state, target) in cases {
            h.legs.insert(0x4424B, (0x3C, leg));
            assert_eq!((h.state(0x4424B), h.target(0x4424B)), (Some(state), target));
        }
        assert_eq!((h.state(1), h.target(1)), (None, None), "not flown: no state");
        let mut a = Aloft::default();
        assert_eq!(a.leg_target(7), None);
        a.legs.insert(7, Leg::Orbit { space: 0x3C, path: vec![C], centre: C, t0: 0.0 });
        assert_eq!(a.leg_target(7), Some(Some(C)));
        a.legs.insert(7, Leg::Ground);
        assert_eq!(a.leg_target(7), Some(None));
    }

    #[test]
    fn the_engine_orbit_radius_is_drawn_in_inner_outer_per_lap_and_the_same_on_every_draw() {
        // (round 305) 0x140426090 + FUN_140196550: uniform in [min, max] of (Inner, Outer); MQ206AlduinOrbit: 3000..8000
        let rs: Vec<f32> = (0..64).map(|lap| orbit_radius(0x0003_2B94, lap, 3000.0, 8000.0)).collect();
        assert!(rs.iter().all(|r| (3000.0..=8000.0).contains(r)), "{rs:?}");
        assert!(rs.iter().any(|&r| r != rs[0]), "a fresh draw per lap");
        assert_eq!(orbit_radius(0x0003_2B94, 7, 3000.0, 8000.0), rs[7], "deterministic: one flight on every game");
        assert_eq!(orbit_radius(1, 0, 8000.0, 3000.0), orbit_radius(1, 0, 3000.0, 8000.0), "the inputs are ordered (min, max)");
        assert_eq!(orbit_radius(1, 0, 3000.0, 3000.0), 3000.0);
    }

    #[test]
    fn the_engine_orbit_sense_follows_the_start_points_side_of_his_facing() {
        // (round 305, 0x1404A9600) far out east of the centre: the nearest point is due west of him; facing north it lies to his left
        // (bearing -90 deg): counter-clockwise; facing south it is to his right: clockwise
        let c = [0.0, 0.0, 0.0];
        assert!(!orbit_clockwise([10000.0, 0.0, 0.0], [0.0, 1.0], c, 3000.0));
        assert!(orbit_clockwise([10000.0, 0.0, 0.0], [0.0, -1.0], c, 3000.0));
        // on the circle flying a tangent: he keeps the sense he flies (east point, heading south = clockwise seen from above)
        assert!(orbit_clockwise([3000.0, 0.0, 0.0], [0.0, -1.0], c, 3000.0));
        assert!(!orbit_clockwise([3000.0, 0.0, 0.0], [0.0, 1.0], c, 3000.0));
        // the step goes the way it says: clockwise from the east point moves south (y falls)
        let p = orbit_step_dir([3000.0, 0.0, 3000.0], c, 3000.0, 3000.0, 100.0, true);
        assert!(p[1] < 0.0 && (p[2] - 3000.0).abs() < 1e-3, "{p:?}");
        let q = orbit_step_dir([3000.0, 0.0, 3000.0], c, 3000.0, 3000.0, 100.0, false);
        assert!(q[1] > 0.0, "{q:?}");
    }

    #[test]
    fn a_hover_holds_its_point_and_a_join_never_outruns_the_pace() {
        const HOVER: [f32; 3] = [56513.4, -44695.7, 37961.5]; // 0004424C, MQ206AlduinApproach's Hover Location, Height 0
        let mut at = [56540.4, -41686.7, 37961.5];
        for _ in 0..30 {
            at = toward(at, HOVER, FLY_SPEED / 15.0);
        }
        assert_eq!(at, HOVER, "3009 units at 2000/s: there inside 2 s, and held");
        assert_eq!(toward(HOVER, HOVER, 100.0), HOVER);
    }

    #[test]
    fn an_orbit_lap_goes_round_once_at_its_radius_and_height() {
        let c = [31438.6, 5018.0, -208.4]; // 000485CE
        let from = [30825.3, 6854.0, 1233.8]; // 0010FE19
        let lap = orbit_lap(from, c, 3000.0, 2000.0);
        assert_eq!(lap.len(), ORBIT_POINTS + 2);
        assert_eq!(lap[0], from);
        for p in &lap[1..] {
            assert!((((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt() - 3000.0).abs() < 1.0);
            assert!((p[2] - 1791.6).abs() < 0.5);
        }
        assert!(dist(lap[1], lap[ORBIT_POINTS + 1]) < 1.0, "back where it joined the circle");
    }

    #[test]
    fn a_route_follows_the_links_and_stops_at_a_loop_or_another_space() {
        let refs: BTreeMap<u32, (u32, [f32; 3], u32)> =
            [(1, (0x3C, M0, 2)), (2, (0x3C, M3, 3)), (3, (0x3C, ALDUIN, 1)), (4, (0x3C, M0, 5)), (5, (0x99, M3, 0))].into_iter().collect();
        let r = route(1, |f| refs.get(&f).copied());
        assert_eq!(r.len(), 3, "1 -> 2 -> 3, then back to 1: cut");
        assert_eq!(route(4, |f| refs.get(&f).copied()).len(), 1, "5 is in another space");
        assert!(route(9, |f| refs.get(&f).copied()).is_empty());
    }

    /// (r1029) The flight graph's events by state, each once per change: Mirmulnir's landing is told as Alduin's is.
    #[test]
    fn r1029_a_change_of_flight_state_sends_the_graphs_event_once() {
        const MIRMULNIR: u32 = 0x0003_A1D4;
        let mut h = Held::default();
        let mut at = |state: i32| {
            let states: BTreeMap<u32, FlyState> = [(MIRMULNIR, FlyState { state, target: None })].into();
            h.graph_events(&states).into_iter().map(|(_, e)| e).collect::<Vec<_>>()
        };
        assert!(at(2).is_empty(), "first seen in the air: nothing");
        assert!(at(2).is_empty());
        assert_eq!(at(4), ["FlightLanding"]);
        assert!(at(4).is_empty(), "once");
        assert_eq!(at(0), ["FlightLanded"]);
        assert_eq!(at(2), ["FlightTakeOff", "FlightCruising"]);
        assert_eq!(at(3), ["FlightHovering"]);
    }

    #[test]
    fn r1029_a_perch_landing_survives_the_runtime_record() {
        let p = Perch { space: 0x3C, seat: 0xAA7DE, base: 0x1E595, from: [1.0, 2.0, 3.0], to: [4.0, 5.0, 6.0], t0: 7.5, said: 1, down: false };
        let mut h = Held::default();
        h.perches.insert(0x32DB7, p);
        let lines = record(&Aloft::default(), &h, None, 10.0);
        assert!(lines.iter().all(|l| RECORD_TAGS.contains(&l.split(' ').next().unwrap())), "{lines:?}");
        let mut back = Held::default();
        assert_eq!(apply_record(check_record(&lines, 10.0).unwrap(), &mut Aloft::default(), &mut back, None), 1);
        assert_eq!(back.perches[&0x32DB7], p);
    }

    #[test]
    fn r1029_the_perch_table_has_the_towers_impact_and_a_line_for_any_other() {
        let t = perch_landing(0x0001_E595);
        assert_eq!((t.approach, t.touchdown, t.events[0].clone()), (3.33333, 1.33333, ("TowerLandImpact".to_string(), 0.399)));
        assert!(perch_landing(0x1234).events.iter().all(|e| e.0 == "PerchLandEnd"));
    }
}
