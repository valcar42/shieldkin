//! UseWeapon: `BGSProcedureUseWeapon` (docs/re/AI.md 17.9, r869), SkyrimVR.exe 1.4.15. Registered by 0x14043F1F0 ("UseWeapon",
//! factory 0x14168AA70 -> 0x140441C30: a 0x38-byte procedure, vtable 0x14168A7A8). Start 0x14043EF00; update 0x14043F180, by the
//! actor's process level (0x1406119A0): levels 0-1 the full update 0x14043F360, levels 2-3 0x140440F40 (only the Location and the walk
//! to it). End: done without success 0x140444100, success 0x1404440E0.
//!
//! Its positional parameters (template UseWeapon 0001C338's node 9, `p=03,01,04,05,09,0A,08,06,07,0C,0D,0B,0E,0F,20,22,23,24`):
//! 0 Use Weapon Location, 1 Weapon Type, 2 Target to Attack, 3 Always Hit, 4 Never End, 5 Pause between Barrages, 6 Crouch to Reload,
//! 7 Do No Damage, 8 Hold when Blocked, 9 / 10 Min / Max Pause, 11 End after this many Barrages, 12 / 13 Min / Max Attacks per Barrage,
//! 14 Allow Combat Start on hit, 15 Aim Only, 16 Always Power Attack, 17 Headtrack.
//!
//! The exec state (+0x08 the Location, +0x18 a Travel sub-procedure, +0x20 / +0x28 the weapon found / its type, +0x2C the target's
//! handle, +0x30 the state, +0x34 the attacks this barrage, +0x36 the attacks made in it, +0x38 the barrages, +0x3C the pause / the
//! attack's timeout). Ported here (the server's part, no animation graph):
//! - **The Location** (vfunc +0x28, "contains the actor"): outside it the update makes a Travel procedure (the registry's DAT_142FD21B0)
//!   to it and runs that (state 1); the low update does the same and nothing else.
//! - **The target** (parameter 2): none resolved (the selector's every candidate tried): done without success.
//! - **A barrage** (+0x34 below 1): 1 attack; with "Pause between Barrages" `lo + rand(hi - lo)` attacks, lo / hi the two counts sorted,
//!   each at least 1 (SE 67018: `u32 % n`, so hi itself is never drawn; 0 when they are equal). When the attacks made reach it, a barrage
//!   is counted and, with the pause on, the pause is uniform(Min Pause, Max Pause) (SE 25867).
//! - **The end**: with the pause run out, "Never End" off and the barrages at or past "End after this many Barrages": success. Else the
//!   actor aims: off by more than fAIUseWeaponToleranceDegrees (10) it turns (state 5), then it attacks (state 0x11, timed out after
//!   fAIUseWeaponAnimationTimeoutSeconds 10 s) and the attack counts when the attack state returns to idle (0x12 -> 10, +0x36 + 1).
//!
//! OPEN (stand-ins, said): the attack's own length is the animation graph's (the bow's draw and release, the attack state at the actor's
//! +0xC0 >> 0x1C); the server has no graph for a region's NPC, so an attack lasts `ATTACK_S` (blows.rs' LEAD_S + RELOAD_S, its scene
//! archers' stand-ins), never past the timeout. The weapon's search (parameters 1 and 15's inventory), Hold when Blocked's scan of the
//! actors in the line (state 7), the crouch, power attacks and the projectile are not run: a region's NPC has no wire for a shot, so the
//! attack is not shown (with "Do No Damage" on, as the Helgen tower's archer has it, it hurts no one in the engine either).

/// The aim tolerance (fAIUseWeaponToleranceDegrees, DAT_141E972E8: 10).
pub const AIM_TOLERANCE_DEG: f32 = 10.0;
/// An attack's timeout (fAIUseWeaponAnimationTimeoutSeconds, DAT_141E972B8: 10).
pub const ATTACK_TIMEOUT_S: f32 = 10.0;
/// (stand-in, not decompiled: the attack's animation) one attack's length, blows.rs' LEAD_S 1.0 + RELOAD_S 1.0.
pub const ATTACK_S: f32 = 2.0;

/// The parameters the server reads (positional, above).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Params {
    pub never_end: bool,
    pub pause_between: bool,
    pub min_pause: f32,
    pub max_pause: f32,
    pub end_after: i32,
    pub min_attacks: i32,
    pub max_attacks: i32,
    pub aim_only: bool,
}

/// The exec state's counters.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    /// +0x34: the attacks this barrage (below 1: not set yet)
    pub per_barrage: i32,
    /// +0x36: the attacks made in this barrage
    pub made: i32,
    /// +0x38: the barrages done
    pub barrages: i32,
    /// +0x3C: the pause left
    pub pause: f32,
    /// an attack under way: its seconds so far (states 0x11 / 0x12)
    pub attacking: Option<f32>,
    /// every attack made (the server's count, for its log and tests)
    pub attacks: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// outside the Location: walk to it (the Travel sub-procedure)
    Travel,
    /// aiming: turn to the target (state 5)
    Turn,
    /// an attack began this update
    Attack,
    Running,
    /// success (0x1404440E0)
    Done,
}

/// One full (high process) update. `inside`: the Location holds the actor; `aimed`: it faces the target within the tolerance; `rolls`:
/// the engine's generator (its bounded draw SE 67018, its uniform float SE 25867: `engine_rng`).
pub fn update(st: &mut State, p: &Params, inside: bool, aimed: bool, dt: f32, rolls: &mut crate::rng::Rolls) -> Step {
    use crate::ai::engine_rng::{mt_below, mt_range};
    if !inside {
        return Step::Travel;
    }
    // an attack under way: it counts when it ends (0x12 -> 10), and an attack that never shows ends at the timeout (0x11 -> 0xB)
    if let Some(t) = st.attacking.as_mut() {
        *t += dt;
        if *t < ATTACK_S.min(ATTACK_TIMEOUT_S) {
            return Step::Running;
        }
        st.attacking = None;
        st.made += 1;
        st.attacks += 1;
    }
    if st.per_barrage < 1 {
        st.per_barrage = 1;
        if p.pause_between {
            let (a, b) = (p.min_attacks, p.max_attacks);
            let (lo, hi) = if a > b { (b.max(1), a.max(1)) } else { (a.max(1), b.max(1)) };
            let n = mt_below(rolls, (hi - lo) as u32) as i32 + lo;
            if n > 0 {
                st.per_barrage = n;
            }
        }
    }
    if 0 < st.per_barrage && st.per_barrage <= st.made {
        st.barrages += 1;
        st.per_barrage = -1;
        st.made = 0;
        if p.pause_between {
            st.pause = mt_range(rolls, p.min_pause, p.max_pause);
        }
    }
    if st.pause > 0.0 {
        st.pause -= dt;
        return if aimed { Step::Running } else { Step::Turn };
    }
    if !p.never_end && p.end_after <= st.barrages {
        return Step::Done;
    }
    if !aimed {
        return Step::Turn;
    }
    if p.aim_only {
        return Step::Running;
    }
    st.attacking = Some(0.0);
    Step::Attack
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rolls() -> crate::rng::Rolls {
        crate::rng::Rolls { seed: 7, entity: 1, stream: 0, tick: 0, n: 0 }
    }

    fn run(p: &Params, n: usize, dt: f32) -> (State, Vec<Step>) {
        let mut st = State::default();
        let mut steps = Vec::new();
        let mut rolls = rolls();
        for _ in 0..n {
            let s = update(&mut st, p, true, true, dt, &mut rolls);
            steps.push(s);
            if s == Step::Done {
                break;
            }
        }
        (st, steps)
    }

    #[test]
    fn the_helgen_archer_never_ends() {
        // dunCGUseWeaponArcher 000E4918: Never End on, no pause, 1 attack a barrage, End after 0
        let p = Params { never_end: true, pause_between: false, min_pause: 3.0, max_pause: 5.0, end_after: 0, min_attacks: 1, max_attacks: 1, aim_only: false };
        let (st, steps) = run(&p, 600, 0.1);
        assert!(!steps.contains(&Step::Done), "Never End: it never succeeds");
        assert!((28..=30).contains(&st.attacks), "an attack each ATTACK_S, back to back (60 s): {}", st.attacks);
        assert_eq!(st.barrages as u32, st.attacks, "1 attack a barrage");
    }

    #[test]
    fn end_after_barrages_with_a_pause() {
        let p = Params { never_end: false, pause_between: true, min_pause: 1.0, max_pause: 3.0, end_after: 2, min_attacks: 2, max_attacks: 4, aim_only: false };
        let (st, steps) = run(&p, 1000, 0.1);
        assert_eq!(steps.last(), Some(&Step::Done));
        // lo 2 + draw(2): 2 or 3 attacks a barrage (hi 4 itself never drawn), a pause in [1, 3] s after each
        assert_eq!(st.barrages, 2);
        assert!((4..=6).contains(&st.attacks), "{} attacks", st.attacks);
        assert!(st.pause <= 0.0 && steps.len() < 250, "{} updates", steps.len());
    }

    #[test]
    fn end_after_zero_succeeds_at_once_and_outside_it_walks() {
        let p = Params { never_end: false, end_after: 0, ..Default::default() };
        let (st, steps) = run(&p, 5, 0.1);
        assert_eq!((steps, st.attacks), (vec![Step::Done], 0));
        let mut st = State::default();
        let p = Params { never_end: true, ..Default::default() };
        assert_eq!(update(&mut st, &p, false, true, 0.1, &mut rolls()), Step::Travel);
        assert_eq!(update(&mut st, &p, true, false, 0.1, &mut rolls()), Step::Turn, "aims before it attacks");
        assert_eq!(update(&mut st, &p, true, true, 0.1, &mut rolls()), Step::Attack);
    }
}
