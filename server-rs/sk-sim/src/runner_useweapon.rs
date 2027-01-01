//! (r869) The runner's UseWeapon leaf (docs/re/AI.md 17.9, `ai/useweapon.rs`): the walk into its Location, the aim at its target, the
//! barrages and the procedure's end, the server's (the server's `SK_USEWEAPON_LEAF`, default on).
use super::*;
use crate::ai::useweapon::{self, Params, Step};
use crate::present::Show;

/// (r871, stand-in, not decompiled: the bow's graph) the loose this far into an attack: blows.rs' LEAD_S, the draw of the stand-in's
/// ATTACK_S 2 s. The arrow's speed is sent as 0: the ammo's own projectile speed, in the game (the Launch's `speed`, present.rs).
pub(super) const LOOSE_S: f32 = 1.0;

/// A UseWeapon leaf's run: the procedure's exec state, the walk to its Location (the Travel sub-procedure), the tick of its last update,
/// and what it last said (said once).
#[derive(Clone, Debug)]
pub(super) struct UseWeaponRun {
    st: useweapon::State,
    pub(super) walk: Option<Box<TravelNpc>>,
    last: crate::state::Tick,
    said: bool,
    /// (r871) this attack's loose shown (present.rs: the release and the arrow, once each attack)
    loosed: bool,
}

impl UseWeaponRun {
    pub(super) fn new(tick: crate::state::Tick) -> Self {
        UseWeaponRun { st: Default::default(), walk: None, last: tick, said: false, loosed: false }
    }
}

impl Ctx<'_> {
    /// One update of a UseWeapon (`params`: its node's inputs by position, above).
    pub(super) fn use_weapon_step(&mut self, params: &[u8], run: &mut UseWeaponRun) -> Report {
        let p = |i: usize| params.get(i).copied().unwrap_or(0xFF);
        let pkg = self.run.spec.package;
        let tick = self.state.tick;
        let dt = tick.saturating_sub(run.last) as f32 / crate::sim::TICK_HZ as f32;
        run.last = tick;
        // the target (parameter 2): none: done without success (0x14043F360's selector loop, 0x140444100)
        let Some(target) = self.run.spec.refs.get(&p(2)).copied().and_then(|r| self.ref_pos(r).map(|q| (r, q))) else {
            self.note(format!("package {pkg:08X}: UseWeapon's target isn't here for the server: it fails"));
            return Report::Failed;
        };
        let (target, (at, _)) = target;
        // the Location (parameter 0); none: done without success (the start's FUN_14040A190 left no valid Location)
        let Some(&(loc, tloc)) = self.run.spec.locations.get(&p(0)) else {
            self.note(format!("package {pkg:08X}: UseWeapon's Location isn't resolved by the server: it fails"));
            return Report::Failed;
        };
        let me = self.me().clone();
        let inside = crate::ai::travel::inside(&tloc, me.pos, self.region.space);
        let want = crate::combat::bearing(me.pos, at);
        let off = crate::dmath::wrap_pi(want - me.yaw).abs();
        let aimed = off <= useweapon::AIM_TOLERANCE_DEG.to_radians();
        let b = |i: usize| self.run.spec.bools.get(&p(i)).copied().unwrap_or(false);
        let f = |i: usize| self.run.spec.floats.get(&p(i)).copied().unwrap_or(0.0);
        let prm = Params { never_end: b(4), pause_between: b(5), min_pause: f(9), max_pause: f(10), end_after: f(11) as i32, min_attacks: f(12) as i32, max_attacks: f(13) as i32, aim_only: b(15) };
        let step = useweapon::update(&mut run.st, &prm, inside, aimed, dt, &mut self.rolls);
        // (r871) the loose: LOOSE_S into the attack (the stand-in's draw, blows.rs' LEAD_S), the release and the arrow along the aim,
        // once each attack, shown on every game (present.rs); its hits are the server's (with Do No Damage, as the Helgen archer has it,
        // none). Its line: from 100 units up to the target's point 100 units up (combat.rs `launch`'s rule).
        if step == Step::Running && !run.loosed && run.st.attacking.is_some_and(|t| t >= LOOSE_S) {
            run.loosed = true;
            let up = crate::state::Vec3::new(0.0, 0.0, 100.0);
            let (from, to) = (me.pos.add(up), at.add(up));
            let d = to.sub(from);
            let l = d.len();
            let dir = if l > 1e-4 { d.scale(1.0 / l) } else { crate::state::Vec3::new(crate::dmath::sin(want), crate::dmath::cos(want), 0.0) }; // (r876: dmath, the determinism lint)
            self.shows.push(Show::Attack { actor: self.run.spec.form, target, release: true });
            self.shows.push(Show::Launch { by: self.run.spec.form, target, from, dir, speed: 0.0, hand: crate::combat::ARROW, item: 0 });
        }
        if step != Step::Travel && run.walk.take().is_some() {
            self.inputs.push(InputKind::Activity { entity: self.id, kind: 255, target: 0, pos: me.pos, furniture: false });
        }
        match step {
            Step::Travel => {
                if run.walk.is_none() {
                    run.walk = Some(self.point_walk(loc.centre, tloc.space, tloc.radius));
                }
                if travel_step(run.walk.as_mut().unwrap(), self.id, self.state, self.region, self.nav, self.probe, self.notes, self.inputs) == Some(Report::Failed) {
                    run.walk = None;
                    return Report::Failed;
                }
                Report::Running
            }
            Step::Turn => {
                // state 5: it turns to its target (FUN_1406636F0 with fAIUseWeaponToleranceDegrees); the server sets the heading
                self.inputs.push(InputKind::Place { entity: self.id, pos: me.pos, yaw: want });
                Report::Running
            }
            Step::Attack => {
                // (r871) the draw, shown on every game (present.rs `Show::Attack`; the release and the arrow follow at LOOSE_S)
                run.loosed = false;
                self.shows.push(Show::Attack { actor: self.run.spec.form, target, release: false });
                if !run.said {
                    run.said = true;
                    self.note(format!("package {pkg:08X}: UseWeapon: attacks at {target:08X} (barrage {}); shown to the games (r871 ShieldKin.Show)", run.st.barrages + 1));
                }
                Report::Running
            }
            Step::Running => Report::Running,
            Step::Done => Report::Succeeded,
        }
    }
}
