//! (r934) A dragon's flying fight, decided by the server: the engine's combat tree "Flight" (docs/re/AI.md section 31, 0x14082C680), in place
//! of the landing at once (fights.rs `engage_landing_flyers`). Design: docs/design/dragon-air-fight.md. fights.rs runs one [`Air`] per
//! dragon on the foe's own body, so arrows, health and death stay the fight's; flystate.rs tells every game the state.
//!
//! He orbits his target, draws an attack by his combat style's weights, flies it, and orbits again; hurt under his race's Injured Health
//! Pct, or held down by the story, he lands and fights on the ground until he dies.
//!
//! Stand-ins, named (AI.md 31 "OPEN"): the pace (Dragon_Flying_MT's walk, `FLY_SPEED`), straight landings and climbs, the range at the
//! setting's floor (`RANGE`), the orbit's height (`CLIMB`: the Orbit procedure's own default Height), a pass's height (`PASS_UP`: the
//! race's Flight Radius), the landing spot (on his own side of the target). No perch list yet: a perch attack is refused, as the engine
//! refuses it with no perch loaded.

use crate::flyers::{orbit_clockwise, orbit_step_dir, toward, FLY_SPEED};

/// (r934, docs/design/hardening-exit.md 4.3) `SK_DRAGON_AIR_FIGHT`: the server flies a dragon's fight (default on; 0: he lands at once).
pub fn on() -> bool {
    std::env::var("SK_DRAGON_AIR_FIGHT").map_or(true, |v| v != "0")
}

/// (r1149, 12-30, `SK_DRAGON_TAKES_OFF`, default on; 0: as before) A dragon whose fight begins on the ground takes off. The engine's tree "Flight"
/// begins with Takeoff, run when he may fly and his flying state is 0 (0x14082D210, docs/re/AI.md section 31); only then the orbit and the
/// attacks. The server gave its flying fight only to a dragon taken over 1500 above the ground. Sahloknir (leg 06, MQ106, batch-1230-0132)
/// stands on his mound when the story turns him: he had no flight at all, `fly 00032D9F 0` to his death 30 s later.
pub fn takes_off_on() -> bool {
    std::env::var("SK_DRAGON_TAKES_OFF").map_or(true, |v| v.trim() != "0") // (r1149, 12-30)
}

/// fCombatOrbitDistance (Skyrim.esm; the exe's is 6000).
pub const ORBIT: f32 = 4000.0;
/// fCombatFlightMinimumRange: the effective range in the air is never less (0x140871260).
pub const RANGE: f32 = 1536.0;
/// fCombatLandingZoneDistance and fCombatLandingSearchDistance.
pub const LAND_WITHIN: f32 = 6000.0;
/// RACE DATA+76, Injured Health Pct (DragonRace, AlduinRace): under it he may not fly (0x14062B550, 0x1405D90B0).
pub const INJURED: f32 = 0.35;
/// fCombatFlyingAttackTargetDistanceThreshold, looked at every 0.5 s (0x14082BEB0).
pub const TARGET_MOVED: f32 = 256.0;
/// BGSProcedureOrbit's Height for an absent input (0x140426090): the combat orbit's height is OPEN.
pub const CLIMB: f32 = 1000.0;
/// DragonRace's Flight Radius: how high over its target a pass goes (OPEN).
pub const PASS_UP: f32 = 400.0;

/// (min, max) of each time, seconds: fCombat{Orbit,GroundAttack,Hover}Time{Min,Max}.
const ORBIT_TIME: (f32, f32) = (3.0, 12.0);
const GROUND_TIME: (f32, f32) = (8.0, 17.0);
const HOVER_TIME: (f32, f32) = (5.5, 15.0);

/// The combat style's part (CSTY: the offensive mult, then CSFL).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub offensive: f32,
    pub hover: f32,
    pub dive: f32,
    pub ground: f32,
    pub hover_time: f32,
    pub ground_time: f32,
    pub perch: f32,
    pub flying: f32,
}

/// csDragon 00048C83 (Mirmulnir's and the world dragons').
pub const CS_DRAGON: Style = Style { offensive: 1.0, hover: 0.52, dive: 0.36, ground: 0.85, hover_time: 0.42, ground_time: 1.0, perch: 0.5, flying: 0.75 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attack {
    Ground,
    Hover,
    Dive,
    Perch,
    Flying,
}

fn lerp(w: f32, min: f32, max: f32) -> f32 {
    (max - min) * w + min
}

/// A time uniform in [min, lerp(w)]; the orbit's lerp runs from Max to Min (0x1408706D0).
pub fn orbit_time(s: &Style, u: f32) -> f32 {
    u * (lerp(s.offensive, ORBIT_TIME.1, ORBIT_TIME.0) - ORBIT_TIME.0) + ORBIT_TIME.0
}
pub fn ground_time(s: &Style, u: f32) -> f32 {
    u * (lerp(s.ground_time, GROUND_TIME.0, GROUND_TIME.1) - GROUND_TIME.0) + GROUND_TIME.0
}
pub fn hover_time(s: &Style, u: f32) -> f32 {
    u * (lerp(s.hover_time, HOVER_TIME.0, HOVER_TIME.1) - HOVER_TIME.0) + HOVER_TIME.0
}

/// The weighted draw 0x1407EF040 among the attacks not `tried`: `u` in [0, 1). None: every one was tried.
pub fn draw(s: &Style, tried: &[Attack], u: f32) -> Option<Attack> {
    let w = [(Attack::Ground, s.ground), (Attack::Hover, s.hover), (Attack::Dive, s.dive), (Attack::Perch, s.perch), (Attack::Flying, s.flying)];
    let left = || w.iter().filter(|(a, _)| !tried.contains(a));
    let mut x = u * left().map(|(_, w)| w).sum::<f32>();
    for (a, w) in left() {
        x -= w;
        if x < 0.0 {
            return Some(*a);
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Orbit { until: f64, cw: Option<bool> },
    /// a ground attack's landing, or (`stay`) the grounded dragon's
    Land { to: [f32; 3], stay: bool },
    /// on the ground, the fight's own; `until`: his take-off
    Ground { until: f64 },
    TakeOff { to: [f32; 3] },
    HoverGo { to: [f32; 3] },
    Hover { until: f64 },
    /// a pass to `to`; `at`: where the target stood (a flying attack), looked at again at `check`
    Pass { to: [f32; 3], at: Option<[f32; 3]>, check: f64 },
}

/// What one step reads.
pub struct See<'a> {
    pub now: f64,
    pub dt: f32,
    pub me: [f32; 3],
    pub target: Option<[f32; 3]>,
    /// in a swing: neither the orbit nor the ground time ends (0x140630450)
    pub busy: bool,
    pub may_fly: bool,
    /// the story's forced landing marker
    pub marker: Option<[f32; 3]>,
    pub ground: &'a mut dyn FnMut([f32; 3]) -> Option<[f32; 3]>,
}

#[derive(Clone, Debug)]
pub struct Air {
    form: u32,
    style: Style,
    phase: Phase,
    rolls: u32,
    facing: [f32; 2],
    /// where the flight has him: his body's own walk (the ground fight's) never moves him in the air
    pos: Option<[f32; 3]>,
}

fn d3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// `r` from `c` toward `me`, level.
pub fn beside(c: [f32; 3], me: [f32; 3], r: f32) -> [f32; 3] {
    let d = ((me[0] - c[0]).powi(2) + (me[1] - c[1]).powi(2)).sqrt();
    let (x, y) = if d > 1.0 { ((me[0] - c[0]) / d, (me[1] - c[1]) / d) } else { (0.0, 1.0) };
    [c[0] + x * r, c[1] + y * r, c[2]]
}

impl Air {
    pub fn new(form: u32, style: Style, now: f64) -> Air {
        let mut a = Air { form, style, phase: Phase::Ground { until: now }, rolls: 0, facing: [0.0, 1.0], pos: None };
        a.phase = a.orbit(now);
        a
    }

    /// (r1149) One whose fight begins with him on the ground: his first step in it is the Takeoff (`takes_off_on`). Two arena ticks later, so
    /// that the pass after it has the story's word on his flight first (`Fights::note_grounded`: a SetAllowFlying(false)).
    pub fn standing(form: u32, style: Style, now: f64) -> Air {
        Air { form, style, phase: Phase::Ground { until: now + 0.1 }, rolls: 0, facing: [0.0, 1.0], pos: None }
    }

    fn u(&mut self) -> f32 {
        self.rolls += 1;
        let r = (sk_sim::rng::roll(0x6169_7266, self.form, sk_sim::rng::stream::AI, self.rolls as u64, 0) >> 32) as u32;
        (r as f64 / 4_294_967_296.0) as f32
    }

    /// (r936) His heading, the sim's yaw (atan2(x, y)), along the way he last flew; None before he moved.
    pub fn heading(&self) -> Option<f32> {
        let l = (self.facing[0].powi(2) + self.facing[1].powi(2)).sqrt();
        (l > 1e-3).then(|| sk_sim::dmath::atan2(self.facing[0] / l, self.facing[1] / l))
    }

    /// (`cw`, the lap's sense, is set by its first step, from where he is then and his facing: AI.md 24.2)
    fn orbit(&mut self, now: f64) -> Phase {
        let u = self.u();
        Phase::Orbit { until: now + orbit_time(&self.style, u) as f64, cw: None }
    }

    /// GetFlyingState's number for the `fly` line: 0 ground, 1 take-off, 2 cruising, 3 hovering, 4 landing, 6 a pass.
    pub fn state(&self) -> i32 {
        match self.phase {
            Phase::Ground { .. } => 0,
            Phase::TakeOff { .. } => 1,
            Phase::Orbit { .. } | Phase::HoverGo { .. } => 2,
            Phase::Hover { .. } => 3,
            Phase::Land { .. } => 4,
            Phase::Pass { .. } => 6,
        }
    }

    /// Where the flight is headed (None: on the ground, or round his target).
    pub fn goal(&self) -> Option<[f32; 3]> {
        match self.phase {
            Phase::Land { to, .. } | Phase::TakeOff { to } | Phase::HoverGo { to } | Phase::Pass { to, .. } => Some(to),
            _ => None,
        }
    }

    pub fn airborne(&self) -> bool {
        self.state() != 0
    }

    /// The attack `a` begun from `s.me`, or None: refused (another is drawn).
    fn begin(&mut self, a: Attack, s: &mut See, t: [f32; 3]) -> Option<Phase> {
        match a {
            Attack::Ground => (s.ground)(beside(t, s.me, RANGE)).map(|to| Phase::Land { to, stay: false }),
            Attack::Hover => {
                let up = RANGE * (self.u() * 20.0).to_radians().tan(); // (fCombatHoverAngleMin 0, Max 20)
                let p = beside(t, s.me, RANGE);
                Some(Phase::HoverGo { to: [p[0], p[1], p[2] + up] })
            }
            Attack::Dive => {
                let p = beside(t, s.me, RANGE * 0.9); // (fCombatDiveBombOffsetPercent 0.1)
                Some(Phase::Pass { to: [p[0], p[1], p[2] + PASS_UP], at: None, check: f64::MAX })
            }
            Attack::Flying => Some(Phase::Pass { to: [t[0], t[1], t[2] + PASS_UP], at: Some(t), check: s.now + 0.5 }),
            Attack::Perch => None,
        }
    }

    /// The Land Selector for a dragon that may not fly: his forced marker within 6000 of the player, else the ground beside the player,
    /// else the marker at any distance, else the ground under him.
    fn down(&self, s: &mut See) -> Option<Phase> {
        let c = s.target.unwrap_or(s.me);
        let near = s.marker.filter(|m| ((m[0] - c[0]).powi(2) + (m[1] - c[1]).powi(2)).sqrt() < LAND_WITHIN);
        let to = near.or_else(|| (s.ground)(beside(c, s.me, RANGE))).or(s.marker).or_else(|| (s.ground)(s.me))?;
        Some(Phase::Land { to, stay: true })
    }

    /// One step: where the flight puts him, or None while the ground fight moves him.
    pub fn step(&mut self, mut s: See) -> Option<[f32; 3]> {
        let step = FLY_SPEED * s.dt;
        if self.airborne() {
            s.me = self.pos.unwrap_or(s.me);
        }
        if !s.may_fly && self.airborne() && !matches!(self.phase, Phase::Land { .. }) {
            if let Some(p) = self.down(&mut s) {
                self.phase = p;
            }
        }
        let (at, next) = match self.phase {
            Phase::Orbit { until, cw } => {
                let Some(t) = s.target else { return Some(s.me) };
                let cw = cw.unwrap_or_else(|| orbit_clockwise(s.me, self.facing, t, ORBIT));
                self.phase = Phase::Orbit { until, cw: Some(cw) };
                let p = orbit_step_dir(s.me, t, ORBIT, CLIMB, step, cw);
                let mut next = None;
                if s.now >= until && !s.busy && s.may_fly {
                    let mut tried = Vec::new();
                    while let Some(a) = { let u = self.u(); draw(&self.style, &tried, u) } {
                        next = self.begin(a, &mut s, t);
                        if next.is_some() {
                            break;
                        }
                        if a == Attack::Ground {
                            println!("airfight: {:08X}: no ground to land on beside his target: another attack", self.form);
                        }
                        tried.push(a);
                    }
                    next = next.or_else(|| Some(self.orbit(s.now)));
                }
                (p, next)
            }
            Phase::Land { to, stay } => {
                let p = toward(s.me, to, step);
                let u = self.u();
                let until = if stay { f64::MAX } else { s.now + ground_time(&self.style, u) as f64 };
                (p, (d3(p, to) < 1.0).then_some(Phase::Ground { until }))
            }
            Phase::Ground { until } => {
                // (r1149: no target, no combat, and the tree is the combat's: he stays down)
                if s.now < until || s.busy || !s.may_fly || (s.target.is_none() && takes_off_on()) {
                    return None;
                }
                self.pos = Some(s.me);
                self.phase = Phase::TakeOff { to: [s.me[0], s.me[1], s.target.map_or(s.me[2], |t| t[2]).max(s.me[2]) + CLIMB] };
                return Some(s.me);
            }
            Phase::TakeOff { to } => {
                let p = toward(s.me, to, step);
                (p, (d3(p, to) < 1.0).then(|| self.orbit(s.now)))
            }
            Phase::HoverGo { to } => {
                let p = toward(s.me, to, step);
                let u = self.u();
                (p, (d3(p, to) < 1.0).then(|| Phase::Hover { until: s.now + hover_time(&self.style, u) as f64 }))
            }
            Phase::Hover { until } => (s.me, (s.now >= until && !s.busy).then(|| self.orbit(s.now))),
            Phase::Pass { to, at, check } => {
                let p = toward(s.me, to, step);
                let moved = s.now >= check && at.zip(s.target).is_none_or(|(a, t)| d3(a, t) > TARGET_MOVED);
                if s.now >= check {
                    self.phase = Phase::Pass { to, at, check: s.now + 0.5 };
                }
                (p, (moved || d3(p, to) < 1.0).then(|| self.orbit(s.now)))
            }
        };
        if (at[0] - s.me[0]).abs() + (at[1] - s.me[1]).abs() > 1e-3 {
            self.facing = [at[0] - s.me[0], at[1] - s.me[1]];
        }
        if let Some(n) = next {
            self.phase = n;
        }
        self.pos = self.airborne().then_some(at);
        Some(at)
    }
}

// ---- (r936) the breath: the engine's combat tree "Shout" (docs/re/AI.md section 32, 0x140850860), run beside the flight ----------------

/// (r936, docs/design/dragon-air-fight.md) `SK_DRAGON_BREATH`: the server's dragon breathes at the party from the air (default on; 0: he
/// deals nothing from the air, as r934 left it). Only with SK_DRAGON_AIR_FIGHT.
pub fn breath_on() -> bool {
    std::env::var("SK_DRAGON_BREATH").map_or(true, |v| v != "0")
}

/// A dragon's breath shout (Skyrim.esm and the DLCs): each word is the same spell, a concentration voice spell held `secs`, its flame a
/// FlameProjectile (DragonFireProjectile02 000252C6 / DragonFrostProjectile01 00016CD1), `rate` its magnitude, points of Health a second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Breath {
    pub shout: u32,
    pub spell: u32,
    pub rate: f32,
    pub secs: f32,
}
const fn b(shout: u32, spell: u32, rate: f32, secs: f32) -> Breath {
    Breath { shout, spell, rate, secs }
}
#[rustfmt::skip]
pub const BREATHS: &[Breath] = &[
    b(0x0200_843B, 0x0200_8435, 100.0, 2.4), // DLC1DragonFireBreathShout06
    b(0x0200_C5FA, 0x0200_C5F6, 125.0, 2.4), // DLC1DragonFireBreathShout07
    b(0x0200_843C, 0x0200_8437, 125.0, 2.3), // DLC1DragonFrostBreathShout06
    b(0x0200_C5FB, 0x0200_C5F8, 150.0, 2.3), // DLC1DragonFrostBreathShout07
    b(0x0403_6131, 0x0403_612F, 125.0, 2.4), // DLC2DragonFireBreathShout06
    b(0x0403_612B, 0x0403_612A, 125.0, 2.3), // DLC2DragonFrostBreathShout06
    b(0x0002_52C0, 0x0002_52C2, 20.0, 2.4), // DragonFireBreathShout01
    b(0x000F_80F8, 0x000F_80F3, 30.0, 2.4), // DragonFireBreathShout02
    b(0x000F_EA9D, 0x000F_EA9E, 40.0, 2.4), // DragonFireBreathShout03
    b(0x000F_8109, 0x000F_8104, 60.0, 2.4), // DragonFireBreathShout04
    b(0x0010_C4E0, 0x0010_C4DB, 100.0, 2.4), // DragonFireBreathShout05
    b(0x000F_80FB, 0x000F_80F4, 20.0, 2.3), // DragonFrostBreathShout01
    b(0x0005_49B2, 0x0005_49B3, 30.0, 2.3), // DragonFrostBreathShout02
    b(0x000F_8100, 0x000F_80FE, 50.0, 2.3), // DragonFrostBreathShout03
    b(0x000F_810A, 0x000F_8106, 60.0, 2.3), // DragonFrostBreathShout04
    b(0x0010_C4E1, 0x0010_C4DC, 100.0, 2.3), // DragonFrostBreathShout05
];
/// The flame's speed, range and collision radius (both projectiles').
pub const FLAME_SPEED: f32 = 1000.0;
pub const FLAME_RANGE: f32 = 2000.0;
pub const FLAME_R: f32 = 10.0;
/// He shouts within the shout's combat range (0x1407E9EE0): the projectile's range x fCombatProjectileMaxRangeMult 0.9, at most
/// fCombatMaximumProjectileRange 4096; plus both combat radii (0x140834030).
pub const BREATH_REACH: f32 = FLAME_RANGE * 0.9;
/// ... and within fCombatMagicProjectileFiringArc 30 degrees of where he faces (0x1408505E0; the wider head-tracking arc is OPEN).
pub const BREATH_ARC: f32 = 30.0;
/// From the shout's start to its fire: an NPC's shout has every word, so it waits for fShoutTime2 (COMBAT.md, Shouts).
pub const SHOUT_CHARGE: f64 = 0.9;
/// The word's recovery (every breath shout's SNAM), from the fire.
pub const BREATH_RECOVERY: f64 = 5.0;
/// Cast Shout Wait after the shout is over, and Cast Shout Idle while it may not start.
const SHOUT_WAIT: f64 = 1.0;
const SHOUT_IDLE: f64 = 0.25;

/// The breath among a dragon's shouts and spells. The engine takes the best score (0x1407AC8F0: magnitude x time, a concentration
/// spell's time 3 s), and at every level the breath scores over the ball of the same dragon.
pub fn breath_of(spells: &[u32]) -> Option<&'static Breath> {
    BREATHS.iter().filter(|b| spells.contains(&b.shout)).max_by(|a, b| a.rate.total_cmp(&b.rate))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Voice {
    /// may shout from `next` on
    Idle { next: f64 },
    Charge { fire: f64 },
    Flame { from: f64 },
}

/// One dragon's voice.
#[derive(Clone, Debug)]
pub struct Shouter {
    pub breath: &'static Breath,
    voice: Voice,
    recovered: f64,
}

/// What a step of the voice says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Said {
    Nothing,
    /// the flame begins (every game draws it)
    Fire,
    /// the flame reaches this far along his aim
    Flame(f32),
}

impl Shouter {
    pub fn new(breath: &'static Breath, now: f64) -> Shouter {
        Shouter { breath, voice: Voice::Idle { next: now }, recovered: now }
    }

    /// Whether a shout is under way (its charge or its flame).
    pub fn shouting(&self) -> bool {
        !matches!(self.voice, Voice::Idle { .. })
    }

    /// One step. `may`: in the air (0x140850410: a flyer in the air always shouts when he can; on the ground a chance, not built), his
    /// target within reach, in his arc and in sight. Judged only when a shout may start.
    pub fn step(&mut self, now: f64, may: impl FnOnce() -> bool) -> Said {
        match self.voice {
            Voice::Idle { next } if now >= next => {
                self.voice = if now >= self.recovered && may() { Voice::Charge { fire: now + SHOUT_CHARGE } } else { Voice::Idle { next: now + SHOUT_IDLE } };
                Said::Nothing
            }
            Voice::Idle { .. } => Said::Nothing,
            Voice::Charge { fire } if now >= fire => {
                self.voice = Voice::Flame { from: now };
                self.recovered = now + BREATH_RECOVERY;
                Said::Fire
            }
            Voice::Charge { .. } => Said::Nothing,
            Voice::Flame { from } if now - from >= self.breath.secs as f64 => {
                self.voice = Voice::Idle { next: now + SHOUT_WAIT };
                Said::Nothing
            }
            Voice::Flame { from } => Said::Flame((((now - from) as f32) * FLAME_SPEED).min(FLAME_RANGE)),
        }
    }
}

/// Whether a flame of `len` from `from` along the unit `dir` touches a body standing at `feet` (radius `r`, height `h`): how far along,
/// or None. The engine casts three rays round the aim, spread by the flame model's own emitter angle (0x140768920, 0x140779420); that
/// angle is the model file's (OPEN), so here the aim's line alone, as thick as the projectile's collision radius.
pub fn flame_touches(from: [f32; 3], dir: [f32; 3], len: f32, feet: [f32; 3], r: f32, h: f32) -> Option<f32> {
    let c = [feet[0], feet[1], feet[2] + h * 0.5];
    let along = (0..3).map(|i| (c[i] - from[i]) * dir[i]).sum::<f32>().clamp(0.0, len);
    let q: [f32; 3] = std::array::from_fn(|i| from[i] + dir[i] * along);
    let side = ((q[0] - c[0]).powi(2) + (q[1] - c[1]).powi(2)).sqrt();
    let up = ((q[2] - c[2]).abs() - (h * 0.5 - r)).max(0.0);
    ((side * side + up * up).sqrt() <= r + FLAME_R).then_some(along)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_times_are_the_engines_for_csdragon() {
        let s = CS_DRAGON;
        assert_eq!((orbit_time(&s, 0.0), orbit_time(&s, 1.0)), (3.0, 3.0), "offence 1: always the minimum");
        assert_eq!(orbit_time(&Style { offensive: 0.0, ..s }, 1.0), 12.0);
        assert_eq!((ground_time(&s, 0.0), ground_time(&s, 1.0)), (8.0, 17.0));
        assert!((hover_time(&s, 0.0) - 5.5).abs() < 1e-4 && (hover_time(&s, 1.0) - 9.49).abs() < 1e-3);
    }

    #[test]
    fn he_shouts_every_five_seconds_while_he_can() {
        let b = breath_of(&[0x57B4B, 0x4DBA5, 0x252C0]).expect("EncDragon01Fire's");
        assert_eq!((b.spell, b.rate, b.secs), (0x252C2, 20.0, 2.4));
        assert!(breath_of(&[0x4DBA5]).is_none());
        let mut s = Shouter::new(b, 0.0);
        let (mut fires, mut flame, mut longest) = (Vec::new(), 0, 0.0f32);
        for k in 0..400 {
            let now = k as f64 * 0.05;
            match s.step(now, || now < 13.0) {
                Said::Fire => fires.push(now),
                Said::Flame(l) => { flame += 1; longest = longest.max(l) }
                Said::Nothing => {}
            }
        }
        // the fire 0.9 s after the start; the next start once the voice has recovered (5 s from the fire), looked at every 0.25 s
        assert_eq!(fires.len(), 3, "{fires:?}");
        assert!((fires[0] - 0.9).abs() < 0.06 && fires.windows(2).all(|w| (5.9..=6.3).contains(&(w[1] - w[0]))), "{fires:?}");
        assert!((45..=48).contains(&(flame / 3)), "2.4 s of flame each: {flame}");
        assert!((longest - 2000.0).abs() < 1.0, "its range");
        let mut s = Shouter::new(b, 0.0);
        assert!((0..400).all(|k| s.step(k as f64 * 0.05, || false) == Said::Nothing), "never out of reach");
    }

    #[test]
    fn the_flame_touches_only_who_stands_in_it() {
        let (f, d) = ([0.0, 0.0, 500.0], { let l = (1000.0f32.powi(2) + 436.0f32.powi(2)).sqrt(); [1000.0 / l, 0.0, -436.0 / l] });
        assert!(flame_touches(f, d, 2000.0, [1000.0, 0.0, 0.0], 22.0, 128.0).is_some());
        assert!(flame_touches(f, d, 900.0, [1000.0, 0.0, 0.0], 22.0, 128.0).is_none(), "not there yet");
        assert!(flame_touches(f, d, 2000.0, [1000.0, 60.0, 0.0], 22.0, 128.0).is_none(), "beside it");
        assert!(flame_touches(f, d, 2000.0, [-200.0, 0.0, 400.0], 22.0, 128.0).is_none(), "behind him");
    }

    #[test]
    fn the_draw_is_by_weight_and_leaves_out_the_refused() {
        let s = CS_DRAGON; // (0.85 | 0.52 | 0.36 | 0.5 | 0.75, sum 2.98)
        for (x, a) in [(0.0, Attack::Ground), (0.84, Attack::Ground), (0.86, Attack::Hover), (1.38, Attack::Dive), (1.74, Attack::Perch), (2.24, Attack::Flying), (2.97, Attack::Flying)] {
            assert_eq!(draw(&s, &[], x / 2.98), Some(a), "{x}");
        }
        assert_eq!(draw(&s, &[Attack::Ground], 0.0), Some(Attack::Hover));
        assert_eq!(draw(&s, &[Attack::Ground, Attack::Hover, Attack::Dive, Attack::Perch, Attack::Flying], 0.5), None);
    }

    /// A minute and a half over flat ground: (time, state) at each change, and every place.
    fn fly(may: impl Fn(f64) -> bool, marker: Option<[f32; 3]>) -> (Vec<(f64, i32)>, Vec<[f32; 3]>) {
        let mut a = Air::new(0x5A6CA, CS_DRAGON, 0.0);
        let (mut me, mut seen, mut path) = ([0.0, 9000.0, 1800.0], vec![(0.0, a.state())], Vec::new());
        for k in 1..=1800 {
            let now = k as f64 * 0.05;
            let p = a.step(See { now, dt: 0.05, me, target: Some([0.0; 3]), busy: false, may_fly: may(now), marker, ground: &mut |p| Some([p[0], p[1], 0.0]) });
            if let Some(p) = p {
                assert!(d3(p, me) <= FLY_SPEED * 0.05 + 1.0, "no jump at {now}");
                me = p;
            }
            if seen.last().unwrap().1 != a.state() {
                seen.push((now, a.state()));
            }
            path.push(me);
        }
        (seen, path)
    }

    #[test]
    fn he_attacks_lands_and_takes_off_again() {
        let (seen, _) = fly(|_| true, None);
        for (i, w) in seen.windows(2).enumerate() {
            match w[0].1 {
                0 => {
                    assert!((8.0..=17.1).contains(&(w[1].0 - w[0].0)), "his ground time {w:?}");
                    assert_eq!(w[1].1, 1, "off the ground by a take-off");
                }
                3 => assert!((5.4..=9.6).contains(&(w[1].0 - w[0].0)), "his hover {w:?}"),
                4 => assert_eq!(w[1].1, 0, "change {i}"),
                _ => {}
            }
        }
        assert!(seen.iter().filter(|s| s.1 == 0).count() >= 1 && seen.iter().any(|s| s.1 == 1), "{seen:?}");
    }

    /// (r1149, SK_DRAGON_TAKES_OFF) His fight begins on the ground: a take-off first, then the orbit; never while he may not fly, has no target or
    /// is mid-swing.
    #[test]
    fn one_on_the_ground_takes_off_first() {
        let run = |may_fly: bool, target: Option<[f32; 3]>, busy: bool| {
            let mut a = Air::standing(0x32D9F, CS_DRAGON, 0.0);
            let (mut me, mut seen) = ([1000.0, 0.0, 0.0], vec![a.state()]);
            for k in 0..60 {
                let p = a.step(See { now: k as f64 * 0.05, dt: 0.05, me, target, busy, may_fly, marker: None, ground: &mut |p| Some([p[0], p[1], 0.0]) });
                me = p.unwrap_or(me);
                if seen.last() != Some(&a.state()) {
                    seen.push(a.state());
                }
            }
            seen
        };
        assert_eq!(run(true, Some([0.0; 3]), false), vec![0, 1, 2]);
        assert_eq!(run(false, Some([0.0; 3]), false), vec![0], "the story keeps him down, or he is hurt");
        assert_eq!(run(true, None, false), vec![0], "no target, no combat");
        assert_eq!(run(true, Some([0.0; 3]), true), vec![0], "not mid-swing");
    }

    /// His body is walked about under him (the ground fight's steps): a hover still holds its point. (r934: the first run at the
    /// watchtower drifted a hover onto a player and bit him from the air.)
    #[test]
    fn the_bodys_walk_does_not_move_him_in_the_air() {
        let mut a = Air::new(0x5A6CA, CS_DRAGON, 0.0);
        a.phase = Phase::Hover { until: 5.0 };
        let mut me = [1536.0, 0.0, 200.0];
        for k in 0..60 {
            let p = a.step(See { now: k as f64 * 0.05, dt: 0.05, me, target: Some([0.0; 3]), busy: false, may_fly: true, marker: None, ground: &mut |p| Some(p) }).unwrap();
            assert_eq!(p, [1536.0, 0.0, 200.0]);
            me = [p[0] - 20.0, p[1], p[2] - 5.0];
        }
    }

    #[test]
    fn hurt_he_lands_at_the_storys_marker_and_stays() {
        let m = [5000.0, 0.0, 0.0];
        let (seen, path) = fly(|t| t < 1.0, Some(m));
        assert_eq!(seen.iter().map(|s| s.1).collect::<Vec<_>>(), vec![2, 4, 0], "{seen:?}");
        assert!(d3(*path.last().unwrap(), m) < 1.5);
        let (_, path) = fly(|t| t < 1.0, Some([9000.0, 0.0, 0.0]));
        assert!(d3(*path.last().unwrap(), [0.0; 3]) <= RANGE + 2.0, "a marker over 6000 from the player: the ground near them");
    }
}
