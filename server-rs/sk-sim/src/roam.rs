//! (r849) What a Sandbox's exec state walks: the Wander activity (docs/re/AI.md 15.3: ai/wander.rs's decision, nav/wander.rs's search) and, on
//! a navmesh, the way to the activity's target and back to the Location's centre. Before, a wandering NPC stood where it was ("the
//! WanderExecState isn't decompiled": it is, since AI.md 7.3.5) and one walking to a marker went in a straight line.
//! A child module of brain.rs (as runner.rs). `Brain::roam` turns it on (the server: simhost `sandbox_anywhere_on`); off, nothing here runs.
use super::*;
use crate::ai::wander::{self, WanderEnv, WanderState, WanderStep};

/// One Sandbox NPC's walk.
#[derive(Clone, Debug)]
pub(super) struct Roam {
    /// the Wander exec state and the tick of its last update (None: the walk of another activity)
    wander: Option<(WanderState, crate::state::Tick)>,
    walk: Option<Box<TravelNpc>>,
    /// the activity started at the walk's end: (kind, target, its place, furniture)
    then: Option<(u8, RefId, Vec3, bool)>,
    /// where the last wander walk ended
    ended: Option<Vec3>,
}

impl Roam {
    /// Walking (or about to ask for its path) to something the sandbox chose: its path is not done and it has not arrived.
    pub(super) fn walking(&self) -> bool {
        self.wander.is_none()
    }
    /// (r993) `Brain::rename_spaces`.
    pub(super) fn rename_spaces(&mut self, name: &dyn Fn(u32) -> u32) {
        if let Some(w) = &mut self.walk {
            w.rename_spaces(name);
        }
    }
    pub(super) fn walk_end(&self) -> Option<Vec3> {
        self.walk.as_ref().map(|w| w.loc.centre)
    }
    pub(super) fn digest(&self) -> impl std::fmt::Debug + '_ {
        (&self.wander, self.walk.as_ref().map(|w| (w.run, w.mover.dest(), w.sent)), self.then)
    }
}

struct Env {
    seated: bool,
    ended: Option<Vec3>,
    radius: f32,
    energy: u8,
}

impl WanderEnv for Env {
    fn in_furniture(&self) -> bool {
        self.seated
    }
    fn on_other_path(&self) -> bool {
        false // (the sandbox's one walk is this one)
    }
    fn in_location_space(&self) -> bool {
        true // (the region runs only the actors of its space)
    }
    fn wander_end(&self) -> Option<Vec3> {
        self.ended
    }
    fn swimming(&self) -> bool {
        false // (the sim has no water)
    }
    fn bound_radius(&self) -> f32 {
        self.radius
    }
    fn energy(&self) -> u8 {
        self.energy
    }
}

fn walk_to(package: u32, space: u32, pos: Vec3, radius: f32, req: crate::nav::cost::Req) -> Box<TravelNpc> {
    let loc = Location { reference: 0, centre: pos, space, radius, is_point: true };
    let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
    Box::new(TravelNpc { package, loc, tloc, run: crate::ai::travel::start(None), mover: crate::nav::mover::Mover::new(space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req, furniture: None })
}

impl Brain {
    /// Turn the walks on: `wander` the Wander activity, `legs` the way to a target by the navmesh.
    pub fn set_roam(&mut self, wander: bool, legs: bool) {
        self.roam = (wander, legs);
    }

    /// The Wander activity starts for `id`.
    pub(super) fn start_wander(&mut self, id: EntityId, tick: crate::state::Tick) {
        if let Some(n) = self.npcs.get(&id).filter(|_| self.roam.0) {
            let st = wander::start(Some(false), n.wander_min, &ENGINE);
            self.roams.insert(id, Roam { wander: Some((st, tick)), walk: None, then: None, ended: None });
        }
    }

    /// The walk of `id` to `pos` (then the activity `then`), by the navmesh. False: not on (the caller sends the straight walk).
    pub(super) fn start_leg(&mut self, id: EntityId, pos: Vec3, radius: f32, then: Option<(u8, RefId, Vec3, bool)>) -> bool {
        let Some(n) = self.npcs.get(&id).filter(|_| self.roam.1) else { return false };
        let space = n.sandbox.location.space;
        self.roams.insert(id, Roam { wander: None, walk: Some(walk_to(n.package, space, pos, radius, n.req)), then, ended: None });
        true
    }

    /// One update of every Sandbox NPC's walk (the brain's cadence, after the sandboxes decided).
    pub(super) fn roam_tick(&mut self, state: &State, region: &Region, nav: Option<&crate::nav::sknav::NavData>, probe: Option<&dyn crate::nav::probe::Probe>) -> Vec<InputKind> {
        let mut inputs = Vec::new();
        for id in self.roams.keys().copied().collect::<Vec<_>>() {
            let (Some(e), Some(n)) = (state.entities.get(&id), self.npcs.get(&id)) else {
                self.roams.remove(&id);
                continue;
            };
            if e.has(flag::DEAD) || e.has(flag::RAGDOLL) {
                continue;
            }
            let r = self.roams.get_mut(&id).unwrap();
            if let Some(w) = r.walk.as_mut() {
                let end = match nav {
                    None => Some(crate::ai::tree::Report::Failed),
                    Some(_) => travel_step(w, id, state, region, nav, probe, &mut self.notes, &mut inputs),
                };
                if matches!(end, Some(crate::ai::tree::Report::Running) | None) {
                    continue;
                }
                r.ended = Some(e.pos);
                r.walk = None;
                if r.wander.is_none() {
                    // at the target (or no way there by the mesh: the straight walk, as before): the activity itself
                    if let Some((kind, target, pos, furniture)) = r.then.take() {
                        // (r1126: asked again here: what it holds may have come from the story while it walked)
                        let furniture = furniture && !region.refuses(n.form, target);
                        inputs.push(InputKind::Activity { entity: id, kind, target, pos, furniture });
                    }
                    self.roams.remove(&id);
                    continue;
                }
            }
            let Some((st, last)) = r.wander.as_mut() else {
                self.roams.remove(&id);
                continue;
            };
            let Some(d) = nav else { continue };
            let _w = crate::worklog::span("wander", || format!("{:08X}", e.form)); // (r988: a measure)
            let dt = state.tick.saturating_sub(*last) as f32 / crate::sim::TICK_HZ as f32;
            *last = state.tick;
            let mut loc = n.sandbox.location;
            if !loc.is_point {
                loc.centre = e.pos; // (a whole cell has no centre: the search starts where the actor is)
            }
            let tloc = crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE);
            let env = Env { seated: e.has(flag::SEATED), ended: r.ended.take(), radius: n.req.radius, energy: n.sandbox.energy.clamp(0.0, 100.0) as u8 };
            let mut rolls = Rolls { seed: state.seed, entity: id, stream: BRAIN_STREAM, tick: state.tick, n: 400 };
            match wander::update(st, &tloc, dt, &env, &mut rolls, &ENGINE) {
                WanderStep::GetUp => inputs.push(InputKind::Activity { entity: id, kind: 255, target: 0, pos: e.pos, furniture: false }),
                WanderStep::Wander { centre, radius, min_dist, .. } => {
                    let place = |p: Vec3| {
                        let a = [p.x, p.y, p.z];
                        crate::nav::path::resolve(&d.set, &crate::nav::route::candidates(d, region.space, a), a)
                    };
                    // the centre's triangle, else (a centre off the mesh) the actor's own
                    let start = place(centre).or_else(|| place(e.pos));
                    let w = crate::nav::wander::Wander { centre: [centre.x, centre.y, centre.z], actor: [e.pos.x, e.pos.y, e.pos.z], min: min_dist, max: radius, preferred_only: n.sandbox.preferred_path_only, ignore_actor: false };
                    let mut draw = || crate::ai::engine_rng::mt_u32(&mut rolls);
                    match start.and_then(|s| crate::nav::wander::pick(&d.set, &n.req, &w, s, &mut draw)) {
                        Some(spot) => {
                            let p = spot.place.pos;
                            r.walk = Some(walk_to(n.package, region.space, Vec3::new(p[0], p[1], p[2]), ENGINE.ai_marker_destination_radius, n.req));
                        }
                        None => {
                            // no place found (no mesh there, no room): asked again after the wander delay
                            st.path = None;
                            st.delay = wander::wander_delay(env.energy, &mut rolls).max(1.0);
                            self.notes.insert(id, format!("wander: no place round ({:.0}, {:.0}, {:.0}) within {radius:.0}", centre.x, centre.y, centre.z));
                        }
                    }
                }
                // the end: it waits there (turning to the Location isn't modelled: the sim's bodies turn as they walk)
                WanderStep::Settle { .. } | WanderStep::Wait | WanderStep::WalkAndWait | WanderStep::PathToLocation { .. } => {}
            }
        }
        inputs
    }
}
