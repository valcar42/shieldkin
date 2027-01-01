//! Sit and Sleep: `BGSProcedureSitSleepExecState` (docs/re/AI.md 15.1), SkyrimVR.exe 1.4.15.
//!
//! - Sit (`BGSProcedureSit`, Func9 0x140433BB0 start, Func12 0x1404343C0 update) and Sleep (`BGSProcedureSleep`, Func9
//!   0x140434310, Func12 0x140433DA0) share the exec state; the only difference is its +0x20 flag (Sleep's start sets
//!   it, Sit's clears it).
//! - The on-foot update 0x140434B30 (SE 28398): the decision below.
//! - Getting in, 0x140435370 (SE 28400): an Activate exec state on the chosen furniture (`BGSProcedureActivateExecState`
//!   0x14040DB00): walk to its reserved marker, then `TESObjectREFR::ActivateRef` (the engine's furniture entry plays
//!   from there and sets the sit state).
use super::sandbox::RefId;
use super::settings::Settings;
use super::travel::{Goal, Speed};
use crate::state::Vec3;

/// ActorState sitSleepState (+0xC0 bits 14-17): 3 sitting, 7 sleeping (CommonLib's SIT_SLEEP_STATE).
pub const SITTING: u8 = 3;
pub const SLEEPING: u8 = 7;

/// What the update reads of the actor and its target.
pub trait SitEnv {
    /// sitSleepState
    fn sit_state(&self) -> u8;
    /// The furniture the process holds (SE 38875), if any.
    fn occupied(&self) -> Option<RefId>;
    /// The target's references in its order (the package data's vfuncs +0x20 / +0x40 / +0x48: a single reference, or
    /// a list).
    fn candidates(&self) -> Vec<RefId>;
    /// The target accepts this reference (vfunc +0x38).
    fn matches(&self, r: RefId) -> bool;
    /// `TESObjectREFR::sub_1402A5CB0` (SE 19771): a furniture reference.
    fn is_furniture(&self, r: RefId) -> bool;
    /// The lowest marker of `r` free for this actor (`TESObjectREFR::sub_1402A5910`, SE 19767), None = -1.
    fn free_marker(&self, r: RefId) -> Option<u8>;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SitStep {
    /// The leaf fails (0x140444100).
    Fail,
    /// In the target, sitting or lying: the leaf succeeds (0x1404440E0). `close_eyes`: Sleep closes the face's eyes
    /// (`BSFaceGenAnimationData::sub_1403C3B10`).
    Succeed { close_eyes: bool },
    /// In other furniture: get up (vfunc +0x700, `InitiateGetUpPackage`).
    GetUp,
    /// The process holds no furniture: stop interacting (`Actor::StopInteractingQuick`, when the sit state is not 0) and
    /// clear the furniture (`AIProcess::ClearFurniture`); then the `then` step.
    Clear { stop_interacting: bool, then: Enter },
    /// Go into `furniture` (SE 38179 sets it as the process' furniture target; then 0x140435370).
    Enter(Enter),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Enter {
    Furniture(RefId),
    /// No candidate is a furniture with a free marker: fail.
    Nothing,
}

/// 0x140434B30. `sleep` = the exec state's +0x20.
pub fn update(sleep: bool, env: &dyn SitEnv) -> SitStep {
    let state = env.sit_state();
    let occupied = env.occupied();
    let matches = occupied.is_some_and(|o| env.matches(o));
    if occupied.is_some() && !matches {
        return SitStep::GetUp;
    }
    if (state == SITTING || state == SLEEPING) && matches {
        return SitStep::Succeed { close_eyes: sleep };
    }
    let mut enter = Enter::Nothing;
    for c in env.candidates() {
        if (Some(c) == occupied || env.free_marker(c).is_some()) && env.is_furniture(c) {
            enter = Enter::Furniture(c);
            break;
        }
    }
    if occupied.is_none() {
        return SitStep::Clear { stop_interacting: state != 0, then: enter };
    }
    match enter {
        Enter::Nothing => SitStep::Fail,
        e => SitStep::Enter(e),
    }
}

/// Where getting in walks to (0x140435370 and the Activate exec state 0x14040DB00): with a marker reserved (SE 38882),
/// a point Location at the marker (SE 38876) facing its heading (SE 38878) within fFurnitureMarkerAngleTolerance; without
/// one, the furniture itself (a reference Location). The radius is fAIMarkerDestinationRadius (x10 for a flying actor:
/// flyState neither 0 nor 5); the path is precise (+0x83 low bits 1). Arriving activates the furniture.
pub fn approach(furniture: Vec3, space: u32, marker: Option<(Vec3, f32)>, flying: bool, speed: Speed, s: &Settings) -> Goal {
    let radius = if flying { s.ai_marker_destination_radius * 10.0 } else { s.ai_marker_destination_radius };
    let tolerance = s.furniture_marker_angle_tolerance * 0.017453292;
    match marker {
        Some((pos, heading)) => Goal { centre: pos, space, radius, heading: Some((heading, tolerance)), precise: true, prefer_preferred_path: false, speed },
        None => Goal { centre: furniture, space, radius, heading: None, precise: true, prefer_preferred_path: false, speed },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::settings::ENGINE;

    struct Env {
        state: u8,
        occupied: Option<RefId>,
        candidates: Vec<RefId>,
        free: Vec<RefId>,
        furniture: Vec<RefId>,
    }
    impl SitEnv for Env {
        fn sit_state(&self) -> u8 {
            self.state
        }
        fn occupied(&self) -> Option<RefId> {
            self.occupied
        }
        fn candidates(&self) -> Vec<RefId> {
            self.candidates.clone()
        }
        fn matches(&self, r: RefId) -> bool {
            self.candidates.contains(&r)
        }
        fn is_furniture(&self, r: RefId) -> bool {
            self.furniture.contains(&r)
        }
        fn free_marker(&self, r: RefId) -> Option<u8> {
            self.free.contains(&r).then_some(0)
        }
    }

    #[test]
    fn delphine_sleeps_in_her_bed() {
        // DelphineSleep: the Sleep leaf's target is her bed 0x93BDC (found by Find)
        let bed = 0x93BDC;
        let mut e = Env { state: 0, occupied: None, candidates: vec![bed], free: vec![bed], furniture: vec![bed] };
        assert_eq!(update(true, &e), SitStep::Clear { stop_interacting: false, then: Enter::Furniture(bed) });
        e.occupied = Some(bed);
        e.state = 6; // waiting for the sleep animation
        assert_eq!(update(true, &e), SitStep::Enter(Enter::Furniture(bed)), "the furniture is hers but she is not lying yet");
        e.state = SLEEPING;
        assert_eq!(update(true, &e), SitStep::Succeed { close_eyes: true });
        e.state = SITTING;
        assert_eq!(update(false, &e), SitStep::Succeed { close_eyes: false }, "either state completes either leaf");
    }

    #[test]
    fn other_furniture_or_no_free_marker() {
        let (bench, chair) = (0x5ED9A, 0x9DCF9);
        let e = Env { state: SITTING, occupied: Some(chair), candidates: vec![bench], free: vec![bench], furniture: vec![bench, chair] };
        assert_eq!(update(false, &e), SitStep::GetUp, "seated elsewhere: get up first");
        let e = Env { state: 0, occupied: None, candidates: vec![bench], free: vec![], furniture: vec![bench] };
        assert_eq!(update(false, &e), SitStep::Clear { stop_interacting: false, then: Enter::Nothing }, "every marker taken: nothing (the leaf fails)");
        let e = Env { state: 0, occupied: None, candidates: vec![0x13486, bench], free: vec![0x13486, bench], furniture: vec![bench] };
        assert_eq!(update(false, &e), SitStep::Clear { stop_interacting: false, then: Enter::Furniture(bench) }, "the first that is furniture");
    }

    #[test]
    fn approach_goal() {
        let g = approach(Vec3::new(-512.9, 357.3, 0.0), 0x133C6, Some((Vec3::new(-512.9, 300.0, 0.0), 3.0)), false, Speed::Walk, &ENGINE);
        assert_eq!((g.radius, g.heading, g.precise), (50.0, Some((3.0, 10.0 * 0.017453292)), true));
        let g = approach(Vec3::ZERO, 1, None, true, Speed::Walk, &ENGINE);
        assert_eq!((g.radius, g.heading), (500.0, None));
    }
}
