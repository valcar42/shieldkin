//! (r850) The runner's Activate (docs/re/AI.md 17.6, `ai/activate.rs`) and UseIdleMarker (15.4) leaves.
use super::*;

impl Ctx<'_> {
    /// (r850) This actor activated `target` `n` times: the host carries it out, and at a carry pile (CarryFurnitureScript, a furniture) one
    /// activation picks the thing up and the next puts it down. The engine keeps that in the actor's animation graph, "isCarryItem" (read
    /// by GetGraphVariableInt, 0x1402F38B0; the script waits for the graph's AddToInventory / RemoveFromInventory events); the server runs
    /// no graph, so its own activations are the state (`live_true` reads it).
    pub(super) fn activated(&mut self, target: RefId, n: i32) {
        self.activations.push((self.run.spec.form, target, n));
        self.run.carrying ^= n % 2 != 0;
    }

    /// (r850) One update of an Activate on a reference that is no furniture (`ai/activate.rs`): the walk into its reach, then the
    /// activation, the host's to carry out (`Brain::take_activations`: the story's ActivateRef).
    pub(super) fn activate_step(&mut self, target: Option<RefId>, input: u8, left: &mut i32, walk: &mut Option<Box<TravelNpc>>) -> Report {
        use crate::ai::activate::{self, ActivateStep};
        let pkg = self.run.spec.package;
        let at = target.and_then(|r| self.ref_pos(r).map(|p| (r, p.0)));
        let me = self.me().clone();
        let reach = activate::reach(0.0);
        // its target stands in another space (Hod's log pile outside his house): the walk there, through the load doors, as a Travel's
        if let (None, Some(&(loc, tloc))) = (at, self.run.spec.locations.get(&input)) {
            if tloc.space != self.region.space {
                if walk.as_ref().is_none_or(|w| w.tloc.space != tloc.space) {
                    *walk = Some(self.point_walk(loc.centre, tloc.space, reach.0 * 0.9));
                }
                return match travel_step(walk.as_mut().unwrap(), self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs) {
                    Some(Report::Failed) => Report::Failed,
                    _ => Report::Running,
                };
            }
        }
        let there = at.is_some_and(|(_, q)| q.sub(me.pos).len_xy() <= reach.0 && (q.z - me.pos.z).abs() <= reach.1);
        match activate::update(left, at.is_some(), me.has(flag::SEATED), there, None) {
            ActivateStep::Done => Report::Succeeded,
            ActivateStep::Fail => {
                self.note(format!("package {pkg:08X}: Activate's target isn't here for the server: it fails"));
                Report::Failed
            }
            ActivateStep::GetUp => {
                self.inputs.push(InputKind::Activity { entity: self.id, kind: 255, target: 0, pos: me.pos, furniture: false });
                Report::Running
            }
            ActivateStep::Walk => {
                if walk.is_none() {
                    *walk = Some(self.point_walk(at.unwrap().1, self.region.space, reach.0 * 0.9));
                }
                if travel_step(walk.as_mut().unwrap(), self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs) == Some(Report::Failed) {
                    *walk = None;
                }
                Report::Running
            }
            ActivateStep::Activate { n } => {
                if walk.take().is_some() {
                    self.inputs.push(InputKind::Activity { entity: self.id, kind: 255, target: 0, pos: me.pos, furniture: false });
                }
                self.activated(at.unwrap().0, n);
                Report::Running
            }
        }
    }

    /// (r850) The walk to a UseIdleMarker's marker (input `input`): where it is in this region, else through the load doors to its space.
    pub(super) fn marker_walk(&self, input: u8) -> Option<Box<TravelNpc>> {
        let radius = ENGINE.ai_marker_destination_radius;
        match self.run.spec.refs.get(&input).and_then(|&r| self.ref_pos(r)) {
            Some((at, _)) => Some(self.point_walk(at, self.region.space, radius)),
            None => self.run.spec.locations.get(&input).map(|(loc, tloc)| self.point_walk(loc.centre, tloc.space, radius)),
        }
    }

    /// (r850) One update of a UseIdleMarker: the walk to the marker, then it stays. (r891) At the marker the server runs its idles
    /// (`MarkerIdles::at_marker`): each idle it picks is shown on every game (present.rs `Show::Anim`, its event). The leaf still does not
    /// end by an idle (the engine's success after one idle, ai/idlemarker.rs `at_marker`, is not taken: a package's flow is unchanged).
    pub(super) fn idle_marker_step(&mut self, walk: &mut Option<Box<TravelNpc>>, idles: &mut MarkerIdles) -> Report {
        if let Some(w) = walk.as_mut() {
            match travel_step(w, self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs) {
                Some(Report::Succeeded) => *walk = None,
                Some(Report::Failed) => return Report::Failed,
                _ => {}
            }
        }
        if walk.is_none() {
            self.marker_idles(idles);
        }
        Report::Running
    }

    /// (r891) The marker's idles, at it: when the idle playing has ended (its clip, idles.txt `clip=`; `IDLE_STAND_IN_S` for an idle
    /// whose clip is not known) the next is picked by the engine's rule (ai/idlemarker.rs `at_marker`: random or in sequence, do once)
    /// among the marker's IDLA idles whose conditions pass (idles.rs `eligible`, judged by `marker_cond`), and its event is shown.
    fn marker_idles(&mut self, mi: &mut MarkerIdles) {
        let tick = self.state.tick;
        if tick < mi.until {
            return;
        }
        let base = match self.region.objects.get(&mi.marker).map(|o| o.kind) {
            Some(crate::brain::ObjKind::IdleMarker { base }) if base != 0 => base,
            _ => {
                if !mi.said {
                    mi.said = true;
                    self.note(format!("UseIdleMarker: marker {:08X}'s IDLM record is not known here: no idles shown", mi.marker));
                }
                return;
            }
        };
        let data = crate::idles::Idles::for_sim();
        if !data.markers.contains_key(&base) {
            if !mi.said {
                mi.said = true;
                self.note(format!("UseIdleMarker: IDLM {base:08X} is not in idles.txt: no idles shown"));
            }
            return;
        }
        if let Some(ev) = mi.next(tick, base, &data, &mut self.rolls) {
            self.shows.push(crate::present::Show::Anim { actor: self.run.spec.form, event: ev });
        }
    }
}

/// (r891, a stand-in, not decompiled) How long an idle whose clip length the data lacks (idles.txt `clip=-`) is taken to play before
/// the next is picked.
pub(super) const IDLE_STAND_IN_S: f32 = 6.0;

/// (r891) A UseIdleMarker's idles at its marker: the marker reference, the picker's state, when the idle playing ends, and whether its
/// missing data was said.
#[derive(Clone, Debug)]
pub(super) struct MarkerIdles {
    marker: RefId,
    st: crate::ai::idlemarker::IdleState,
    until: crate::state::Tick,
    said: bool,
    pub(super) shown: u32,
}

impl MarkerIdles {
    pub(super) fn new(marker: RefId) -> Self {
        MarkerIdles { marker, st: crate::ai::idlemarker::IdleState { idle: None, index: -1 }, until: 0, said: false, shown: 0 }
    }

    /// At tick `tick`, at the marker whose IDLM is `base`: when the idle playing has ended, the next idle's event to show (None: not
    /// yet, the default idle, nothing eligible, or an idle with no event of its own).
    pub(super) fn next(&mut self, tick: crate::state::Tick, base: u32, data: &crate::idles::Idles, rolls: &mut crate::rng::Rolls) -> Option<String> {
        use crate::ai::idlemarker::{at_marker, IdleAction, Marker};
        if tick < self.until {
            return None;
        }
        let m = data.markers.get(&base)?;
        let eligible = data.eligible(&m.idles, &mut |c| marker_cond(c, rolls));
        let marker = Marker { in_sequence: m.flags & 0x01 != 0, do_once: m.flags & 0x04 != 0, idles: eligible, has_idles: !m.idles.is_empty() };
        let step = at_marker(&mut self.st, &marker, true, true, false, rolls);
        let hz = crate::sim::TICK_HZ as f32;
        match step.action {
            IdleAction::Play { idle: Some(i), .. } => {
                let idle = data.idles.get(&i);
                let secs = idle.and_then(|x| x.clip_secs).filter(|s| *s > 0.0).unwrap_or(IDLE_STAND_IN_S);
                self.until = tick + (secs * hz) as u64;
                let ev = idle.map(|x| x.event.clone()).filter(|e| !e.is_empty() && e != "-")?;
                self.shown += 1;
                Some(ev)
            }
            // (the default idle, a marker with no idles, or nothing eligible now: look again in a second, fAIIdleWaitTime)
            _ => {
                self.until = tick + hz as u64;
                None
            }
        }
    }
}

/// (r891) A marker idle's condition as the server judges it for an NPC standing at its marker, at peace: GetRandomPercent (77) from the
/// runner's seeded rolls (the engine's `rand() % 100`), IsTorchOut (102) and IsShieldOut (103) 0 (the server's NPCs hold no torch, and
/// a peaceful one has no shield out), GetSitting (159) 0 (standing at a marker). Anything else: not judged (None), so an idle that hangs
/// on it is not played.
pub(super) fn marker_cond(c: &crate::idles::Cond, rolls: &mut crate::rng::Rolls) -> Option<bool> {
    if c.op & 0x04 != 0 {
        return None; // (compared with a global: not served)
    }
    let v = match c.func {
        77 => (crate::ai::engine_rng::crt_rand(rolls) % 100) as f32,
        102 | 103 | 159 => 0.0,
        _ => return None,
    };
    Some(crate::ai::conditions::compare((c.op & 0xE0) >> 5, v, c.value))
}

