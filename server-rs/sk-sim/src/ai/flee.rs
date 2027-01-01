//! Flee: `BGSProcedureFlee` (the package procedure, not combat flee), docs/re/AI.md 25.3, SkyrimVR.exe 1.4.15. Func12 0x1404177B0
//! (SE 27804) runs the set-up 0x1404179E0 (SE 27806) every update, then 0x140417D00 (SE 27807): flee-to (input 2 false, with a valid
//! Location that does not hold the actor yet) is a Travel to that Location at a run; anything else is flee-from, 0x1404181D0 (SE 27811).
//! r716 read the rest: the threat choice 0x140419930 (SE 27821), the avoid list 0x140419D20 (SE 27827) and the flee path 0x14041A510
//! (SE 27831), whose search is nav/flee.rs (AI.md 7.3.6). The fleeing actor always runs (0x140659580(process, actor, 0x80, 1)).
//!
//! Not modelled (said where they would act): the overencumbered stand (an NPC the server drives carries nothing it weighs), the cower
//! idle (default object 0x40: the actor stands), the 20 s process timer and the flee-to reference it re-chooses (only a flee-to
//! reference, +0x64, or the second handle, +0x60, read it: a package's flee-from has neither), and the path-progress re-flee (the path's
//! progress under a quarter of the largest seen: what the progress counts was not read).
use crate::nav::flee::Avoid;
use crate::state::Vec3;

/// The calm timer's end (exec +0x34, 0x1404181D0's literal 5.0): this long with no threat and the procedure is done with success.
pub const CALM_SECS: f32 = 5.0;
/// fAIDistanceRadiusMinLocation (0x141E96F10): the set-up's floor for input 3, and the bar input 5 must clear to be used.
pub const MIN_LOCATION: f32 = 100.0;
/// fFleeDistanceExterior / fFleeDistanceInterior as Skyrim.esm sets them (GMST; the exe's 2000 / 300 at 0x141E9C950 / 0x141E9C968):
/// D, within which a threat makes the actor flee again, when input 5 is not above `MIN_LOCATION`.
pub const FLEE_DISTANCE_EXTERIOR: f32 = 5000.0;
pub const FLEE_DISTANCE_INTERIOR: f32 = 3000.0;
/// fFleeDoneDistanceExterior / fFleeDoneDistanceInterior (0x141E9C980 / 0x141E9C998, no master overrides them): the flee path's
/// distance (request +0x100) when input 5 is not above `MIN_LOCATION`.
pub const FLEE_DONE_EXTERIOR: f32 = 2500.0;
pub const FLEE_DONE_INTERIOR: f32 = 600.0;

/// The inputs the set-up 0x1404179E0 reads, by the procedure's own input numbers (a template's `p=` list maps them to its data).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inputs {
    /// input 2 "Flee From?" (+0x69); false: flee to input 1's Location
    pub flee_from: bool,
    /// input 3 "Avoid-node Radius" (+0x30, at least `MIN_LOCATION`): the flee request's +0x8C
    pub avoid_radius: f32,
    /// input 4 (+0x38): each threat's avoid sphere (0x140419D20)
    pub threat_radius: f32,
    /// input 5 "Distance to Flee" (+0x2C)
    pub distance: f32,
    /// input 7 "Forget dead threats" (+0x6C)
    pub forget_dead: bool,
}

impl Inputs {
    /// The set-up: +0x69 = input 2 (absent: false), +0x30 = input 3 at least `MIN_LOCATION`, +0x38 = input 4, +0x2C = input 5, +0x6C =
    /// input 7. Absent numbers read 0.
    pub fn new(flee_from: Option<bool>, avoid: Option<f32>, threat_radius: Option<f32>, distance: Option<f32>, forget_dead: Option<bool>) -> Inputs {
        Inputs {
            flee_from: flee_from.unwrap_or(false),
            avoid_radius: avoid.unwrap_or(0.0).max(MIN_LOCATION),
            threat_radius: threat_radius.unwrap_or(0.0),
            distance: distance.unwrap_or(0.0),
            forget_dead: forget_dead.unwrap_or(false),
        }
    }
}

/// D (0x1404181D0): input 5 when above `MIN_LOCATION`, else the interior or exterior flee distance.
pub fn flee_distance(distance: f32, interior: bool) -> f32 {
    if distance > MIN_LOCATION {
        distance
    } else if interior {
        FLEE_DISTANCE_INTERIOR
    } else {
        FLEE_DISTANCE_EXTERIOR
    }
}

/// The flee path's distance (0x14041A510): input 5 when above `MIN_LOCATION`, else the interior or exterior done distance.
pub fn done_distance(distance: f32, interior: bool) -> f32 {
    if distance > MIN_LOCATION {
        distance
    } else if interior {
        FLEE_DONE_INTERIOR
    } else {
        FLEE_DONE_EXTERIOR
    }
}

/// A threat as the routines read it: where it is, dead, disabled (TESForm flag bit 11).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Threat {
    pub pos: Vec3,
    pub dead: bool,
    pub disabled: bool,
}

fn usable(t: &Threat, forget_dead: bool) -> bool {
    !t.disabled && !(forget_dead && t.dead)
}

/// The threat (0x140419930, flee-from only): the nearest of the list (squared 3D distance) that is enabled and, with dead threats
/// forgotten, alive. None: no such threat (the calm timer runs).
pub fn choose(threats: &[Threat], actor: Vec3, forget_dead: bool) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, t) in threats.iter().enumerate() {
        if !usable(t, forget_dead) {
            continue;
        }
        let d = t.pos.sub(actor);
        let d2 = d.dot(d);
        if best.is_none_or(|(_, b)| d2 < b) {
            best = Some((i, d2));
        }
    }
    best.map(|b| b.0)
}

/// The avoid list (0x140419D20): a sphere (kind 0) at each usable threat, radius input 4, weight radius squared and at least 100.
pub fn avoid_list(threats: &[Threat], radius: f32, forget_dead: bool) -> Vec<Avoid> {
    let weight = (radius * radius).max(100.0);
    threats
        .iter()
        .filter(|t| usable(t, forget_dead))
        .map(|t| Avoid { a: [t.pos.x, t.pos.y, t.pos.z], b: [0.0; 3], radius, weight, kind: 0 })
        .collect()
}

/// The flee-from routine's own state: exec +0x34 the calm timer, +0x68 cowering.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub calm: f32,
    pub cowering: bool,
}

/// Where this procedure's own path is (the actor's current path is this procedure's, exec +0x18).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathNow {
    /// no path of this procedure
    None,
    Following,
    /// at its end (SE 36810)
    Finished,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// make the flee path now (0x14041A510) and walk it, at a run
    Path,
    /// go on along the path
    Walk,
    /// stand (the cower idle), the calm timer running
    Cower,
    /// no threat for `CALM_SECS`: the procedure is done with success
    Done,
}

/// One update of flee-from (0x1404181D0) for a package with no flee-to reference (+0x64) and no second handle (+0x60): `threat_d2`
/// the squared distance to the chosen threat (None: no usable threat), `d` from `flee_distance`, `path` this procedure's path, `dt` the
/// update's seconds.
/// - no threat: cower; the calm timer grows by `dt` and at `CALM_SECS` the procedure is done;
/// - this procedure's path failed: the flee path again;
/// - the threat within D (squared distance under D squared): the flee path again unless this procedure's path is under way, and the
///   calm timer is reset (+0x6B, the "flee at once" byte the set-up leaves 1, keeps a threat beyond D from re-fleeing);
/// - else at the path's end (or with none): cower, the calm timer growing; with a threat still there it never ends the procedure.
pub fn update(st: &mut State, threat_d2: Option<f32>, d: f32, path: PathNow, dt: f32) -> Step {
    let Some(d2) = threat_d2 else {
        st.cowering = true;
        st.calm += dt;
        return if CALM_SECS <= st.calm { Step::Done } else { Step::Cower };
    };
    if path == PathNow::Failed {
        return Step::Path;
    }
    if d2 < d * d {
        st.cowering = false;
        st.calm = 0.0;
        if path != PathNow::Following {
            return Step::Path;
        }
        return Step::Walk;
    }
    if path == PathNow::Following {
        return Step::Walk;
    }
    st.cowering = true;
    st.calm += dt;
    Step::Cower
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_take_input_5_above_the_floor_else_the_settings() {
        assert_eq!(flee_distance(10000.0, false), 10000.0, "TravelToRadius's GoalRadius 10000");
        assert_eq!(flee_distance(100.0, false), FLEE_DISTANCE_EXTERIOR, "100 is not above the floor");
        assert_eq!(flee_distance(0.0, true), FLEE_DISTANCE_INTERIOR);
        assert_eq!(done_distance(10000.0, true), 10000.0);
        assert_eq!(done_distance(0.0, false), FLEE_DONE_EXTERIOR);
        assert_eq!(done_distance(50.0, true), FLEE_DONE_INTERIOR);
        let i = Inputs::new(Some(true), Some(10.0), Some(10000.0), Some(10000.0), Some(false));
        assert_eq!(i.avoid_radius, MIN_LOCATION, "input 3 at least fAIDistanceRadiusMinLocation");
        assert!(i.flee_from && !i.forget_dead);
    }

    #[test]
    fn the_threat_is_the_nearest_usable_one() {
        let at = |x: f32, dead: bool, disabled: bool| Threat { pos: Vec3::new(x, 0.0, 0.0), dead, disabled };
        let ts = [at(500.0, false, false), at(200.0, true, false), at(100.0, false, true), at(300.0, false, false)];
        assert_eq!(choose(&ts, Vec3::ZERO, false), Some(1), "a dead threat counts unless forgotten");
        assert_eq!(choose(&ts, Vec3::ZERO, true), Some(3), "forgotten dead, disabled never");
        assert_eq!(choose(&[], Vec3::ZERO, true), None);
        let l = avoid_list(&ts, 10.0, true);
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].radius, l[0].weight, l[0].kind), (10.0, 100.0, 0), "weight radius squared, at least 100");
        assert_eq!(avoid_list(&ts[..1], 20.0, true)[0].weight, 400.0);
    }

    #[test]
    fn flees_within_d_cowers_beyond_it_and_ends_calm_with_no_threat() {
        let mut s = State::default();
        assert_eq!(update(&mut s, Some(500.0 * 500.0), 800.0, PathNow::None, 0.1), Step::Path, "within D: a flee path");
        assert_eq!(update(&mut s, Some(600.0 * 600.0), 800.0, PathNow::Following, 0.1), Step::Walk);
        assert_eq!(update(&mut s, Some(700.0 * 700.0), 800.0, PathNow::Finished, 0.1), Step::Path, "still within D at the path's end: again");
        assert_eq!(update(&mut s, Some(900.0 * 900.0), 800.0, PathNow::Following, 0.1), Step::Walk, "beyond D on the path: walks on");
        for _ in 0..100 {
            assert_eq!(update(&mut s, Some(900.0 * 900.0), 800.0, PathNow::Finished, 0.1), Step::Cower, "beyond D at the end: cowers, never done");
        }
        assert!(s.calm > CALM_SECS);
        assert_eq!(update(&mut s, Some(10.0), 800.0, PathNow::Failed, 0.1), Step::Path, "a failed path: again");
        let mut s = State::default();
        for i in 0..49 {
            assert_eq!(update(&mut s, None, 800.0, PathNow::None, 0.1), Step::Cower, "update {i}");
        }
        assert_eq!(update(&mut s, None, 800.0, PathNow::None, 0.1001), Step::Done, "no threat for 5 s: done");
    }
}
