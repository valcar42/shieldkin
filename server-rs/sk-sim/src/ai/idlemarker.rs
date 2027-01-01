//! UseIdleMarker: `BGSProcedureUseIdleMarker` and its exec state (docs/re/AI.md 15.4), SkyrimVR.exe 1.4.15. Also what
//! the sandbox's idle-marker activity runs (1.6).
//!
//! - Func9 0x14043B220 (start): the marker from parameter 0 into +0x0C; none: the leaf fails. Func12 0x14043B340.
//! - The on-foot update 0x14043BA40 (SE 28564): not an idle marker (form type 0x2F): fail; the process' furniture
//!   target is set to it; a path that failed: fail; no path yet: walk there (0x14043BEF0); walking: pick the speed
//!   (0x14043C190); arrived: play its idles (0x14043C2A0).
use super::engine_rng::crt_rand;
use super::settings::Settings;
use super::travel::{Goal, Speed};
use crate::rng::Rolls;
use crate::state::Vec3;

/// fIdleMarkerAngleTolerance (degrees): exe value, no master overrides it.
pub const IDLE_MARKER_ANGLE_TOLERANCE: f32 = 1.0;

/// The approach (0x14043BEF0): to the marker's position, radius fAIMarkerDestinationRadius, precise, facing the
/// marker's z angle within fIdleMarkerAngleTolerance. In furniture: get up first (vfunc +0x700).
pub fn approach(marker: Vec3, angle_z: f32, space: u32, speed: Speed, s: &Settings) -> Goal {
    Goal {
        centre: marker,
        space,
        radius: s.ai_marker_destination_radius,
        heading: Some((angle_z, IDLE_MARKER_ANGLE_TOLERANCE * 0.017453292)),
        precise: true,
        prefer_preferred_path: false,
        speed,
    }
}

/// The speed while walking there (0x14043C190): within 128 units (16384 = 128^2) walk; farther, SE 38378 by distance
/// with hysteresis on the current gait: a walker runs beyond 2 x fAIMarkerDestinationRadius, a runner walks again inside
/// fAIMarkerDestinationRadius. (Combat, a package speed and forceRun come first, as for Travel: travel::speed.)
pub fn walking_speed(dist_sq: f32, running_now: bool, s: &Settings) -> Speed {
    if dist_sq <= 16384.0 {
        return Speed::Walk;
    }
    let r2 = s.ai_marker_destination_radius * s.ai_marker_destination_radius;
    let run = if running_now { r2 <= dist_sq } else { 4.0 * r2 < dist_sq };
    if run {
        Speed::Run
    } else {
        Speed::Walk
    }
}

/// The marker as the idle step reads it (IDLM).
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    /// IDLF bit 0: run the idles in sequence (else at random)
    pub in_sequence: bool,
    /// IDLF bit 2: do once (after one idle the leaf has succeeded and stops playing)
    pub do_once: bool,
    /// The idles whose conditions pass for this actor now (`BGSIdleCollection::sub_140187BC0`), in order; the marker's
    /// own count (+0x61) is `has_idles`.
    pub idles: Vec<u32>,
    pub has_idles: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IdleState {
    /// +0x10: the idle playing (None: none chosen)
    pub idle: Option<u32>,
    /// +0x18: its index (-1 none)
    pub index: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IdleAction {
    /// Not facing the marker yet (head direction outside the tolerance), the idle still plays, or nothing to do.
    Wait,
    /// Something else plays (SE 38496): stop it (`AIProcess::StopCurrentIdle`).
    StopOther,
    /// Play `idle` (`AIProcess::SetupSpecialIdle` with action 0x40); None = the default idle (a marker without idles).
    /// `timer` = SE 38374's argument: 0.8 for a random pick, -1 in sequence (none for the default idle).
    Play { idle: Option<u32>, timer: Option<f32> },
}

/// One update at the marker: the leaf succeeds when an idle has ended (`succeeded`), and in the same update the next
/// idle may be set up (not after a do-once marker's).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IdleStep {
    pub succeeded: bool,
    pub action: IdleAction,
}

/// 0x14043C2A0 at the marker. `facing` = the head-direction test passed (or not required), `idle_done` = the playing
/// idle has ended (SE 38294), `other_idle` = another idle plays.
pub fn at_marker(st: &mut IdleState, m: &Marker, facing: bool, idle_done: bool, other_idle: bool, rolls: &mut Rolls) -> IdleStep {
    let wait = IdleStep { succeeded: false, action: IdleAction::Wait };
    if !facing || (st.idle.is_some() && !idle_done) {
        return wait;
    }
    let succeeded = st.idle.is_some();
    let again = !(succeeded && m.do_once);
    let action = if other_idle {
        IdleAction::StopOther
    } else if !again {
        IdleAction::Wait
    } else if !m.has_idles {
        st.idle = None;
        IdleAction::Play { idle: None, timer: None }
    } else if m.idles.is_empty() {
        IdleAction::Wait
    } else if !m.in_sequence {
        let n = m.idles.len() as u32;
        let i = (crt_rand(rolls) as u32 % n) as usize;
        st.idle = Some(m.idles[i]);
        st.index = i as i32;
        IdleAction::Play { idle: st.idle, timer: Some(0.8) }
    } else {
        let next = st.index + 1;
        st.index = if st.index == -1 || m.idles.len() as i32 <= next { 0 } else { next };
        st.idle = Some(m.idles[st.index as usize]);
        IdleAction::Play { idle: st.idle, timer: Some(-1.0) }
    };
    IdleStep { succeeded, action }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::settings::ENGINE;

    fn rolls() -> Rolls {
        Rolls { seed: 5, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 }
    }

    #[test]
    fn approach_and_speed() {
        let g = approach(Vec3::new(1.0, 2.0, 0.0), 1.25, 7, Speed::Walk, &ENGINE);
        assert_eq!((g.radius, g.heading, g.precise), (50.0, Some((1.25, 0.017453292)), true));
        assert_eq!(walking_speed(127.0 * 127.0, true, &ENGINE), Speed::Walk);
        assert_eq!(walking_speed(129.0 * 129.0, false, &ENGINE), Speed::Run, "a walker runs beyond 100");
        assert_eq!(walking_speed(129.0 * 129.0, true, &ENGINE), Speed::Run);
    }

    #[test]
    fn idles_random_sequence_and_do_once() {
        let play = |idle, timer| IdleStep { succeeded: false, action: IdleAction::Play { idle, timer } };
        let mut st = IdleState { idle: None, index: -1 };
        let m = Marker { in_sequence: true, do_once: false, idles: vec![10, 11, 12], has_idles: true };
        assert_eq!(at_marker(&mut st, &m, false, false, false, &mut rolls()).action, IdleAction::Wait, "turn to the marker first");
        assert_eq!(at_marker(&mut st, &m, true, false, false, &mut rolls()), play(Some(10), Some(-1.0)));
        assert_eq!(at_marker(&mut st, &m, true, false, false, &mut rolls()).action, IdleAction::Wait, "the idle plays");
        assert_eq!(at_marker(&mut st, &m, true, true, false, &mut rolls()), IdleStep { succeeded: true, action: IdleAction::Play { idle: Some(11), timer: Some(-1.0) } }, "done, and the next set up");
        let once = Marker { do_once: true, ..m.clone() };
        assert_eq!(at_marker(&mut st, &once, true, true, false, &mut rolls()), IdleStep { succeeded: true, action: IdleAction::Wait });
        assert_eq!(at_marker(&mut st, &m, true, true, true, &mut rolls()), IdleStep { succeeded: true, action: IdleAction::StopOther });
        let rnd = Marker { in_sequence: false, ..m.clone() };
        let mut st = IdleState { idle: None, index: -1 };
        let IdleStep { action: IdleAction::Play { idle: Some(i), timer }, .. } = at_marker(&mut st, &rnd, true, false, false, &mut rolls()) else { panic!() };
        assert!(rnd.idles.contains(&i) && timer == Some(0.8));
        let none = Marker { in_sequence: false, do_once: false, idles: vec![], has_idles: false };
        let mut st = IdleState { idle: None, index: -1 };
        assert_eq!(at_marker(&mut st, &none, true, false, false, &mut rolls()), play(None, None), "the default idle");
    }
}
