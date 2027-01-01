//! Activate: `BGSProcedureActivate` and `BGSProcedureActivateExecState` beyond getting into furniture (that part is
//! ai::sitsleep::approach) (docs/re/AI.md 17.6), SkyrimVR.exe 1.4.15.
//!
//! - Start (Func9 0x14040D130): the target (parameter 0) and the object it names (+0x10); the reach (0x14040F490, SE
//!   27597): a reference Location on the target with radius fAIActivateReach (300) + the target's bound radius
//!   (SE 19778) and height fAIActivateHeight (200) + the same; the count (+0x28) from parameter 1 "Number to Activate"
//!   (1 without it). Update (Func12 0x14040D290 -> 0x14040D600): mounted 0x14040F120 (not ported), on foot 0x14040DB00.
//! - 0x14040DB00, not furniture: the count used up: succeed; the target missing, deleted (+0x10 bit 5) or disabled
//!   (bit 11): fail; in other furniture: get up; otherwise walk (below) and, there, `TESObjectREFR::ActivateRef(target,
//!   actor, 1, object, count)` taking the count down by what was activated (a container gives at most what it holds).
//!   ActivateRef does the rest: a door opens and teleports, a container gives its items, an activator runs its
//!   activation. (The door a path follower meets on its way is the navigation layer's, not this.)
use super::settings::Settings;
use super::travel::{Goal, Speed};
use crate::state::Vec3;

/// fAIActivateReach and fAIActivateHeight (exe 300 and 200; no master overrides them).
pub const ACTIVATE_REACH: f32 = 300.0;
pub const ACTIVATE_HEIGHT: f32 = 200.0;

/// The reach Location's (radius, height) for a target of bound radius `bound` (SE 26660 with SE 19778).
pub fn reach(bound: f32) -> (f32, f32) {
    (ACTIVATE_REACH + bound, ACTIVATE_HEIGHT + bound)
}

/// The count: parameter 1, 1 without it.
pub fn count(param: Option<i32>) -> i32 {
    param.unwrap_or(1)
}

/// Where the actor walks to activate a target that is not furniture (0x14040DB00):
/// - an actor sitting (sit state 3) with no reserved marker: the actor itself (`Character::sub_1405FFB90`, `reach_radius`);
///   with one: the marker (radius fAIMarkerDestinationRadius, facing it within fFurnitureMarkerAngleTolerance);
/// - a reference whose 3D has an "INT" node (DAT_14317CBE8): the node's world position, facing its heading within
///   fIdleMarkerAngleTolerance (1), radius `reach_radius`;
/// - else the reference, facing it within fDefaultAngleTolerance, radius `reach_radius`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Approach {
    SittingActor { pos: Vec3, marker: Option<(Vec3, f32)> },
    InteractionNode { pos: Vec3, heading: f32 },
    Reference { pos: Vec3 },
}

pub fn goal(a: Approach, space: u32, reach_radius: f32, speed: Speed, s: &Settings) -> Goal {
    let deg = 0.017453292;
    match a {
        Approach::SittingActor { marker: Some((pos, h)), .. } => {
            Goal { centre: pos, space, radius: s.ai_marker_destination_radius, heading: Some((h, s.furniture_marker_angle_tolerance * deg)), precise: true, prefer_preferred_path: false, speed }
        }
        Approach::SittingActor { pos, marker: None } => Goal { centre: pos, space, radius: reach_radius, heading: None, precise: true, prefer_preferred_path: false, speed },
        Approach::InteractionNode { pos, heading } => {
            Goal { centre: pos, space, radius: reach_radius, heading: Some((heading, super::idlemarker::IDLE_MARKER_ANGLE_TOLERANCE * deg)), precise: true, prefer_preferred_path: false, speed }
        }
        Approach::Reference { pos } => Goal { centre: pos, space, radius: reach_radius, heading: None, precise: true, prefer_preferred_path: false, speed },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivateStep {
    Done,
    Fail,
    GetUp,
    Walk,
    /// `ActivateRef(target, actor, 1, object, n)`
    Activate { n: i32 },
}

/// One update. `left` = +0x28; `target_ok` = present, not deleted, not disabled; `held` = what the target holds of the
/// object (a container), None for anything else.
pub fn update(left: &mut i32, target_ok: bool, in_other_furniture: bool, there: bool, held: Option<i32>) -> ActivateStep {
    if *left < 1 {
        return ActivateStep::Done;
    }
    if !target_ok {
        return ActivateStep::Fail;
    }
    if in_other_furniture {
        return ActivateStep::GetUp;
    }
    if !there {
        return ActivateStep::Walk;
    }
    let n = match held {
        Some(h) if h < *left => h,
        _ => *left,
    };
    *left -= n;
    ActivateStep::Activate { n }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::settings::ENGINE;

    #[test]
    fn reach_count_and_steps() {
        assert_eq!(reach(20.0), (320.0, 220.0));
        assert_eq!(count(None), 1);
        let mut left = count(Some(3));
        assert_eq!(update(&mut left, true, false, false, None), ActivateStep::Walk);
        assert_eq!(update(&mut left, true, true, true, None), ActivateStep::GetUp);
        assert_eq!(update(&mut left, true, false, true, Some(2)), ActivateStep::Activate { n: 2 }, "a container gives what it holds");
        assert_eq!(update(&mut left, true, false, true, None), ActivateStep::Activate { n: 1 });
        assert_eq!(update(&mut left, true, false, true, None), ActivateStep::Done);
        let mut left = 1;
        assert_eq!(update(&mut left, false, false, true, None), ActivateStep::Fail);
        let g = goal(Approach::InteractionNode { pos: Vec3::new(1.0, 2.0, 3.0), heading: 0.5 }, 9, 320.0, Speed::Walk, &ENGINE);
        assert_eq!((g.radius, g.heading), (320.0, Some((0.5, 0.017453292))));
    }
}
