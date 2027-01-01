//! (r850) The runner's Follow and FollowTo leaf (docs/re/AI.md 10.3 / 25.2; the decisions are `ai/follow.rs`).
use super::*;

/// (r850) A Follow's run: the walk to the target while it walks, whether at a run, where the target was at the last update (its speed),
/// the tick of that update, and the last thing said.
#[derive(Clone, Debug)]
pub(super) struct FollowRun {
    pub(super) walk: Option<Box<TravelNpc>>,
    run: bool,
    target: Option<Vec3>,
    target_speed: f32,
    last: crate::state::Tick,
    said: String,
}

impl FollowRun {
    pub(super) fn new(now: crate::state::Tick) -> FollowRun {
        FollowRun { walk: None, run: false, target: None, target_speed: 0.0, last: now, said: String::new() }
    }
}

impl Ctx<'_> {
    /// (r850) A walk of this package to a point, ending within `radius` of it.
    pub(super) fn point_walk(&self, centre: Vec3, space: crate::ai::sandbox::Space, radius: f32) -> Box<TravelNpc> {
        let loc = Location { reference: 0, centre, space, radius, is_point: true };
        let tloc = crate::ai::travel::TravelLocation { radius, ..crate::ai::travel::travel_location(&loc, crate::ai::travel::RefBase::Other, 0.0, &ENGINE) };
        let run = crate::ai::travel::start(None);
        Box::new(TravelNpc { package: self.run.spec.package, loc, tloc, run, mover: crate::nav::mover::Mover::new(tloc.space), sent: None, done: false, last: Vec3::ZERO, still: 0, doors: Default::default(), req: self.run.spec.req, furniture: None })
    }

    /// (r850) One update of a Follow / FollowTo (`ai/follow.rs`). `to`: FollowTo (input 1 its Destination, the radii after it).
    pub(super) fn follow_step(&mut self, params: &[u8], fr: &mut FollowRun, to: bool) -> Report {
        use crate::ai::follow::{self, Step};
        let p = |i: usize| params.get(i).copied().unwrap_or(0xFF);
        let tick = self.state.tick;
        let dt = tick.saturating_sub(fr.last) as f32 / crate::sim::TICK_HZ as f32;
        fr.last = tick;
        let spec = self.run.spec.clone();
        let pkg = spec.package;
        let me = self.me().pos;
        let Some(&who) = spec.refs.get(&p(0)) else {
            self.note(format!("package {pkg:08X}: Follow's target isn't resolved by the server: it is done without success"));
            return Report::Failed;
        };
        let here = self.ref_pos(who);
        // the player behind a load door (no member here): the walk to where one is, through the door (a Travel's own crossing)
        let away = match (who, here) {
            (0x14, None) => self.region.party.iter().find(|x| x.0 != self.region.space).copied(),
            _ => self.region.placed.get(&who).copied().filter(|x| here.is_none() && x.0 != self.region.space),
        };
        let z = follow::zones(spec.floats.get(&p(if to { 2 } else { 1 })).copied(), spec.floats.get(&p(if to { 3 } else { 2 })).copied(), 0.0);
        let inside = to && spec.locations.get(&p(1)).is_some_and(|(_, t)| crate::ai::travel::inside(t, me, self.region.space));
        let target = here.map(|(q, dead)| (q.sub(me).len(), dead)).or(away.map(|_| (f32::INFINITY, false)));
        let step = follow::update(target, fr.walk.is_some(), inside, z);
        if let Some((q, _)) = here {
            if let (Some(was), true) = (fr.target, dt > 0.0) {
                fr.target_speed += (q.sub(was).len_xy() / dt - fr.target_speed) * dt.min(0.5) * 2.0;
            }
            fr.target = Some(q);
        }
        if step != Step::Walk {
            if fr.walk.take().is_some() {
                self.inputs.push(InputKind::Activity { entity: self.id, kind: 255, target: 0, pos: me, furniture: false });
            }
        }
        match step {
            Step::Arrived => return Report::Succeeded,
            Step::TargetDead => {
                self.run.tree.package_complete = true;
                self.note(format!("package {pkg:08X}: Follow's target {who:08X} is dead: the package is complete"));
                return Report::Running;
            }
            Step::Stand => return Report::Running,
            Step::Walk => {}
        }
        let (goal, space) = here.map(|(q, _)| (q, self.region.space)).or(away.map(|(s, q)| (q, s))).unwrap();
        let d = goal.sub(me).len();
        if fr.walk.is_none() {
            fr.walk = Some(self.point_walk(goal, space, z.0));
        }
        let w = fr.walk.as_mut().unwrap();
        // the path is re-made when its end is more than min(300, (distance - inner) / 2) off the target
        if w.tloc.space != space || w.loc.centre.sub(goal).len() > ((d - z.0) / 2.0).clamp(RECALC_TO_ACTOR, 300.0) {
            (w.loc.centre, w.tloc.centre, w.loc.space, w.tloc.space) = (goal, goal, space, space);
            w.mover.cancel();
        }
        let v = if fr.run { crate::sim::NPC_RUN } else { crate::sim::WALK };
        let run = here.is_none() || who == 0x14 && d > follow::START_SPRINT_DISTANCE || follow::speed(v, fr.target_speed, d, z, fr.run) > crate::sim::WALK * 1.05 && fr.target_speed > crate::sim::WALK * 1.05;
        if run != fr.run {
            fr.run = run;
            w.sent = None;
        }
        let from = self.inputs.len();
        let r = travel_step(w, self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs);
        for i in self.inputs[from..].iter_mut().filter(|_| run) {
            if let InputKind::Activity { kind, .. } = i {
                if *kind == KIND_TRAVEL {
                    *kind = KIND_TRAVEL_RUN;
                }
            }
        }
        if matches!(r, Some(Report::Succeeded | Report::Failed)) {
            fr.walk = None; // (there, or through a load door: judged again at the next update)
        }
        let s = format!("follows {who:08X}");
        if fr.said != s {
            fr.said = s.clone();
            self.note(format!("package {pkg:08X}: {s} (within {:.0})", z.0));
        }
        Report::Running
    }
}
