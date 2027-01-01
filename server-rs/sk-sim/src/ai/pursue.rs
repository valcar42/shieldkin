//! KeepAnEyeOn's trigger and the `Pursue` procedure it starts (docs/re/AI.md 1.7 and 10). SkyrimVR.exe 1.4.15:
//! - `BGSProcedureKeepAnEyeOn::sub_140414330` 0x140423E80 (SE 28071): when a target starts a pursuit.
//! - 0x1405E5540 (SE 36421) + 0x14044C5A0 (SE 28867): the temporary package (`Pursue`, inputs 0 target, 1 the
//!   ObservationArea, 2 the EndPursuitArea, 3 a Bool written false).
//! - `BGSProcedurePursue` Func9 0x14042ABE0 (init) and Func12 0x14042AE10 (update), which run
//!   `BGSProcedureFollowExecState::FollowWrapper` 0x14041D720 -> `FollowOrchestrator` 0x14041DEC0 (SE 27911).
//!
//! The decision level: when Pursue ends, fails, waits or moves, and with what arrival radius. The follower-line offset
//! for several followers of one target (`Character::sub_1403BCC70`) and the mover itself are not ported here.

/// fFollowSlowdownZoneWidth (150), fFollowMatchSpeedZoneWidth (128), fFollowStartSprintDistance (500),
/// fAIPursueDistanceLineOfSight (2500): exe values, no master overrides them.
pub const SLOWDOWN_ZONE: f32 = 150.0;
pub const MATCH_SPEED_ZONE: f32 = 128.0;
pub const START_SPRINT_DISTANCE: f32 = 500.0;
pub const PURSUE_LOS_DISTANCE: f32 = 2500.0;
/// Seconds without line of sight (beyond PURSUE_LOS_DISTANCE) before a follow with the LOS flag fails.
pub const LOS_TIMEOUT: f32 = 30.0;

/// What KeepAnEyeOn's test reads of a candidate target T for the observing actor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Watched {
    pub is_self: bool,
    /// `Actor` vfunc +0x4D0 (IsDead(false)).
    pub dead: bool,
    /// (+0xC0 & 0x1E00000) is 0x200000 or 0x600000 (two life states), or `Character::sub_1405E31B0`, or +0xE0 < 0.
    pub excluded_state: bool,
    pub in_observation_area: bool,
    pub in_end_pursuit_area: bool,
    /// The observer's detection record of T (`Character::sub_1405FC770(observer, T, 3)`): its level (+0x28) and the
    /// "lost" flag (+0x15). None = no record.
    pub detection: Option<(f32, bool)>,
}

/// 0x140423E80: does T start a pursuit now? (T inside the ObservationArea, outside the EndPursuitArea, detected.)
pub fn keep_an_eye_on_fires(t: &Watched) -> bool {
    if t.is_self || t.dead || t.excluded_state || !t.in_observation_area || t.in_end_pursuit_area {
        return false;
    }
    matches!(t.detection, Some((level, lost)) if 0.0 < level && !lost)
}

/// The Follow exec state's settings as Pursue's init sets them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FollowParams {
    /// +0x10: an area the follower being inside ends the follow (none for Pursue).
    pub own_area: bool,
    /// +0x18 (Pursue input 2, KeepAnEyeOn's EndPursuitArea) and +0x20 (input 1, the ObservationArea).
    pub end_area: bool,
    pub observe_area: bool,
    /// +0x3C: fail after LOS_TIMEOUT without line of sight beyond PURSUE_LOS_DISTANCE (not set by Pursue's init).
    pub los_timeout: bool,
    /// +0x3E: follow only while the target is detected (Pursue sets it).
    pub need_detection: bool,
    /// +0x3F: Pursue input 3 (false from KeepAnEyeOn): end when the target leaves the follower's cell (one with cell
    /// flag 0x200), and the greeting roll on arrival.
    pub flag3: bool,
}

/// Pursue as KeepAnEyeOn makes it.
pub const KEEP_AN_EYE_ON: FollowParams = FollowParams { own_area: false, end_area: true, observe_area: true, los_timeout: false, need_detection: true, flag3: false };

/// The state of one update.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FollowInputs {
    pub target_disabled: bool,
    pub target_dead: bool,
    pub follower_in_furniture: bool,
    /// The follower's detection record of the target: Some(lost).
    pub detection: Option<bool>,
    pub follower_in_own_area: bool,
    pub target_in_end_area: bool,
    pub target_in_observe_area: bool,
    /// Squared distance follower -> target (`sub_140299B40(follower, target, 0, 0)`).
    pub dist_sq: f32,
    /// The follower-line offset (`Character::sub_1403BCC70`): 0 when the target has at most one follower.
    pub line_offset: f32,
    pub moving: bool,
    pub has_los: bool,
    /// The target is the player, and is sprinting (ActorState flag 0x100).
    pub target_is_player: bool,
    pub target_sprinting: bool,
    /// With flag3: the target's cell is missing, lacks cell flag 0x200, or is not the follower's cell.
    pub target_left_flagged_cell: bool,
    /// Seconds since the last update.
    pub dt: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FollowStep {
    /// The leaf succeeds (0x1404440E0): the pursuit is over; the follower stops moving.
    Succeed,
    /// The leaf fails (0x140444100).
    Fail,
    /// The target is dead: the package is marked complete (context +0x20), and with areas the leaf fails.
    TargetDead,
    GetUp,
    StopMoving,
    /// Walk toward the target, arriving within `arrive_radius`. `sprint_allowed`: the target is the player and sprints or
    /// is more than START_SPRINT_DISTANCE away; the engine then sprints if its speed decision (SE 36596, not decoded)
    /// also runs.
    MoveTo { arrive_radius: f32, sprint_allowed: bool },
    Wait,
}

/// Per-follow state (+0x30: seconds without line of sight).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FollowState {
    pub no_los: f32,
}

/// One update of FollowOrchestrator at the decision level.
pub fn step(p: &FollowParams, st: &mut FollowState, i: &FollowInputs) -> FollowStep {
    let areas = p.own_area || p.end_area || p.observe_area || p.flag3;
    if i.follower_in_furniture {
        return FollowStep::GetUp;
    }
    if i.target_disabled {
        return if areas { FollowStep::Fail } else { FollowStep::Wait };
    }
    if i.target_dead {
        return FollowStep::TargetDead;
    }
    if p.flag3 && i.target_left_flagged_cell {
        return FollowStep::Succeed;
    }
    if p.need_detection {
        match i.detection {
            None => return FollowStep::Wait,
            Some(true) => return if i.moving { FollowStep::StopMoving } else { FollowStep::Wait },
            Some(false) => {}
        }
    }
    let arrive = i.line_offset + SLOWDOWN_ZONE;
    let near = i.line_offset + MATCH_SPEED_ZONE;
    if areas && ((p.own_area && i.follower_in_own_area) || (p.end_area && i.target_in_end_area) || (p.observe_area && !i.target_in_observe_area)) {
        return FollowStep::Succeed;
    }
    if i.moving || near * near < i.dist_sq {
        if p.los_timeout && PURSUE_LOS_DISTANCE * PURSUE_LOS_DISTANCE < i.dist_sq && !i.has_los {
            st.no_los += i.dt;
            if LOS_TIMEOUT <= st.no_los {
                st.no_los = 0.0;
                return FollowStep::Fail;
            }
        } else {
            st.no_los = 0.0;
        }
        let d = crate::dmath::sqrt(i.dist_sq);
        return FollowStep::MoveTo { arrive_radius: arrive, sprint_allowed: i.target_is_player && (i.target_sprinting || START_SPRINT_DISTANCE < d) };
    }
    FollowStep::Wait
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watched() -> Watched {
        Watched { is_self: false, dead: false, excluded_state: false, in_observation_area: true, in_end_pursuit_area: false, detection: Some((40.0, false)) }
    }

    #[test]
    fn keep_an_eye_on_trigger() {
        assert!(keep_an_eye_on_fires(&watched()));
        assert!(!keep_an_eye_on_fires(&Watched { in_observation_area: false, ..watched() }));
        assert!(!keep_an_eye_on_fires(&Watched { in_end_pursuit_area: true, ..watched() }));
        assert!(!keep_an_eye_on_fires(&Watched { detection: Some((40.0, true)), ..watched() }), "lost");
        assert!(!keep_an_eye_on_fires(&Watched { detection: Some((0.0, false)), ..watched() }));
        assert!(!keep_an_eye_on_fires(&Watched { detection: None, ..watched() }));
        assert!(!keep_an_eye_on_fires(&Watched { dead: true, ..watched() }));
    }

    fn inputs() -> FollowInputs {
        FollowInputs {
            target_disabled: false,
            target_dead: false,
            follower_in_furniture: false,
            detection: Some(false),
            follower_in_own_area: false,
            target_in_end_area: false,
            target_in_observe_area: true,
            dist_sq: 400.0 * 400.0,
            line_offset: 0.0,
            moving: false,
            has_los: true,
            target_is_player: true,
            target_sprinting: false,
            target_left_flagged_cell: false,
            dt: 0.1,
        }
    }

    #[test]
    fn pursue_moves_to_150_and_ends_with_the_areas() {
        let p = KEEP_AN_EYE_ON;
        let mut s = FollowState::default();
        assert_eq!(step(&p, &mut s, &inputs()), FollowStep::MoveTo { arrive_radius: 150.0, sprint_allowed: false });
        assert_eq!(step(&p, &mut s, &FollowInputs { dist_sq: 600.0 * 600.0, ..inputs() }), FollowStep::MoveTo { arrive_radius: 150.0, sprint_allowed: true });
        assert_eq!(step(&p, &mut s, &FollowInputs { dist_sq: 100.0 * 100.0, ..inputs() }), FollowStep::Wait, "within 128, standing");
        assert_eq!(step(&p, &mut s, &FollowInputs { target_in_observe_area: false, ..inputs() }), FollowStep::Succeed);
        assert_eq!(step(&p, &mut s, &FollowInputs { target_in_end_area: true, ..inputs() }), FollowStep::Succeed);
        assert_eq!(step(&p, &mut s, &FollowInputs { detection: Some(true), moving: true, ..inputs() }), FollowStep::StopMoving, "lost: stop");
        assert_eq!(step(&p, &mut s, &FollowInputs { target_disabled: true, ..inputs() }), FollowStep::Fail);
        assert_eq!(step(&p, &mut s, &FollowInputs { target_dead: true, ..inputs() }), FollowStep::TargetDead);
        assert_eq!(step(&p, &mut s, &FollowInputs { follower_in_furniture: true, ..inputs() }), FollowStep::GetUp);
    }

    #[test]
    fn los_timeout_when_flagged() {
        let p = FollowParams { los_timeout: true, ..KEEP_AN_EYE_ON };
        let mut s = FollowState::default();
        let far = FollowInputs { dist_sq: 3000.0 * 3000.0, has_los: false, dt: 1.0, ..inputs() };
        for _ in 0..29 {
            assert!(matches!(step(&p, &mut s, &far), FollowStep::MoveTo { .. }));
        }
        assert_eq!(step(&p, &mut s, &far), FollowStep::Fail);
        // KeepAnEyeOn's Pursue does not have the flag
        let mut s2 = FollowState::default();
        for _ in 0..40 {
            assert!(matches!(step(&KEEP_AN_EYE_ON, &mut s2, &far), FollowStep::MoveTo { .. }));
        }
    }
}
