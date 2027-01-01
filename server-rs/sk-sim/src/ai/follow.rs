//! (r850) Follow and FollowTo: `BGSProcedureFollow` / `BGSProcedureFollowTo` over `BGSProcedureFollowExecState` (docs/re/AI.md 10.3 and
//! 25.2; SkyrimVR.exe 1.4.15: FollowWrapper 0x14041D720 -> FollowOrchestrator 0x14041DEC0, the speed 0x1405F5F80). Pursue (ai/pursue.rs)
//! is the same orchestrator with two areas and a detection test; this is its plain form: no areas (Follow), or the follower's own stop
//! Location (FollowTo).
//!
//! - inner = the line offset + `Min Radius`, outer = the line offset + the second radius (swapped if smaller): a follower standing sets
//!   off beyond `outer`, a moving one walks on until it is within `inner`.
//! - Follow never succeeds on its own: a dead target completes the package, a disabled one leaves it standing. FollowTo succeeds once
//!   the follower is inside its Destination.
//! Co-op (the escort's rule, ai/escort.rs): every party member is "the player"; the nearest one is followed.

/// fFollowSlowdownZoneWidth and fFollowMatchSpeedZoneWidth (exe values): the two radii without inputs.
pub use super::pursue::{MATCH_SPEED_ZONE, SLOWDOWN_ZONE, START_SPRINT_DISTANCE};
/// fFollowSpaceBetweenFollowers (Skyrim.esm): between two followers of one target, along the line.
pub const SPACE_BETWEEN: f32 = 192.0;

/// (inner, outer) of an update: inputs 1 and 2 with the settings' defaults, swapped when reversed, the line offset added.
pub fn zones(min: Option<f32>, max: Option<f32>, line_offset: f32) -> (f32, f32) {
    let (a, b) = (min.unwrap_or(SLOWDOWN_ZONE), max.unwrap_or(MATCH_SPEED_ZONE));
    (line_offset + a.min(b), line_offset + a.max(b))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// FollowTo, inside its Destination: success, stop
    Arrived,
    /// the target is dead: the package is complete
    TargetDead,
    /// no target here to walk to, or near enough: stand
    Stand,
    /// walk to the target, arriving within `inner`
    Walk,
}

/// One update. `target`: (distance, dead), None: the target is disabled or nowhere the server knows.
pub fn update(target: Option<(f32, bool)>, moving: bool, inside_destination: bool, zones: (f32, f32)) -> Step {
    match target {
        None => Step::Stand,
        Some((_, true)) => Step::TargetDead,
        _ if inside_destination => Step::Arrived,
        Some((d, _)) if d > zones.1 || moving && d > zones.0 => Step::Walk,
        _ => Step::Stand,
    }
}

/// The follower's speed (0x1405F5F80): `v` its speed now, `target` the target's, `d` their distance, `run` whether it runs now.
pub fn speed(v: f32, target: f32, d: f32, zones: (f32, f32), run: bool) -> f32 {
    let (inner, outer) = zones;
    let vt = target.max(v);
    let hi = vt * if run { 1.25 } else { 1.5 };
    let lo = vt * if run { 0.9 } else { 0.75 };
    let mid = (inner + outer) / 2.0;
    let out = if d >= mid {
        if d >= outer && run {
            1.25 * vt
        } else if outer > mid {
            vt * (1.0 + 0.2 * (d - mid) / (outer - mid))
        } else {
            vt
        }
    } else if mid > inner {
        (d - inner).max(0.0) / (mid - inner) * vt.min(v)
    } else {
        lo
    };
    out.clamp(lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_follow_sets_off_past_its_radius_and_never_ends_by_itself() {
        let z = zones(Some(300.0), Some(300.0), 0.0);
        assert_eq!(update(Some((250.0, false)), false, false, z), Step::Stand);
        assert_eq!(update(Some((301.0, false)), false, false, z), Step::Walk);
        assert_eq!(update(Some((90000.0, false)), true, false, z), Step::Walk);
        assert_eq!(update(Some((10.0, true)), true, false, z), Step::TargetDead);
        assert_eq!(update(None, true, false, z), Step::Stand);
        assert_eq!(update(Some((900.0, false)), true, true, z), Step::Arrived, "FollowTo, inside its Destination");
        assert_eq!(zones(Some(256.0), Some(128.0), 192.0), (320.0, 448.0), "swapped, behind one other follower");
        assert_eq!(zones(None, None, 0.0), (128.0, 150.0));
    }

    #[test]
    fn a_follower_behind_runs_up_and_slows_inside() {
        let z = (128.0, 256.0);
        assert!(speed(220.0, 370.0, 400.0, z, true) > 370.0, "behind: faster than its target");
        assert!(speed(370.0, 370.0, 130.0, z, true) < 370.0, "close: slower");
    }
}
