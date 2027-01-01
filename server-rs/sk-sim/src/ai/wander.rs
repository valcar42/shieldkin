//! Wander: `BGSProcedureWander` and its exec state (docs/re/AI.md 15.3), SkyrimVR.exe 1.4.15.
//!
//! - Func9 0x140442650 (start): the Location from parameter 0 (+0x08), parameter 1 to +0x20 (handed to the wander
//!   path: keep to the Location), parameter 3 or fAIWanderDefaultMinDist (200) to +0x14 (the wander path's minimum
//!   distance); Func12 0x1404424F0 (update) passes parameter 2 on and runs 0x140442DF0 for a high-process actor.
//! - 0x140442DF0 (SE 28697): the decision below. Where a wander goes is the navigation layer's wander search
//!   (`Pathing::sub_140473300` from the Location's centre, the BSPathingRequest built by SE 30329 with the radius, the
//!   minimum distance and the +0x20 flag): not decided here.
use super::engine_rng::{mt_u32, INV_2_32};
use super::settings::Settings;
use super::travel::{Goal, Speed, TravelLocation};
use crate::rng::Rolls;
use crate::state::Vec3;

/// fAIMaxWanderTime, fAIEngergyLevelMult (sic), fAIEnergyLevelBase: exe values, no master overrides them.
pub const MAX_WANDER_TIME: f32 = 100.0;
pub const ENERGY_LEVEL_MULT: f32 = 1.0;
pub const ENERGY_LEVEL_BASE: f32 = 0.0;

/// The wait between wanders (SE 25823): `(fAIMaxWanderTime - (energy * fAIEngergyLevelMult + fAIEnergyLevelBase)) * u
/// * 0.5` seconds, u one MT draw scaled by 2^-32; `energy` = the NPC's AI data energy (0..100).
pub fn wander_delay(energy: u8, rolls: &mut Rolls) -> f32 {
    let span = MAX_WANDER_TIME - (energy as f32 * ENERGY_LEVEL_MULT + ENERGY_LEVEL_BASE);
    mt_u32(rolls) as f32 * INV_2_32 * span * 0.5
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WanderState {
    /// +0x10: seconds to wait before the next wander
    pub delay: f32,
    /// +0x14
    pub min_dist: f32,
    /// +0x20
    pub keep_inside: bool,
    /// +0x18 holds a wander path (+0x13A: it has reached its end)
    pub path: Option<bool>,
}

pub fn start(keep_inside: Option<bool>, min_dist: Option<f32>, s: &Settings) -> WanderState {
    WanderState { delay: 0.0, min_dist: min_dist.unwrap_or(s.ai_wander_default_min_dist), keep_inside: keep_inside.unwrap_or(false), path: None }
}

pub trait WanderEnv {
    /// In furniture (`Character::sub_1405D5F80`)
    fn in_furniture(&self) -> bool;
    /// Walking a path that is not this wander's (then it only slows to a walk and waits)
    fn on_other_path(&self) -> bool;
    /// The Location's space test (vfunc +0x18, 0x1403F5610: same cell indoors, same worldspace outdoors)
    fn in_location_space(&self) -> bool;
    /// The wander path's end, when it has reached it; and whether the actor swims (`Character::sub_1405D09E0` with its
    /// height under the water)
    fn wander_end(&self) -> Option<Vec3>;
    fn swimming(&self) -> bool;
    /// `Actor::GetBoundRadius`
    fn bound_radius(&self) -> f32;
    /// the NPC's AI data energy
    fn energy(&self) -> u8;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WanderStep {
    GetUp,
    /// Someone else's path runs: set the speed to walk (0x41) and wait.
    WalkAndWait,
    /// Out of the Location's space: a path to the Location (its centre and radius, path flags 2), then wait `delay`.
    PathToLocation { goal: Goal },
    Wait,
    /// Ask the navigation layer for a wander path: around `centre` within `radius` (max(Location radius,
    /// fAIDistanceRadiusMinLocation)), at least `min_dist` away, `keep_inside` = +0x20.
    Wander { centre: Vec3, radius: f32, min_dist: f32, keep_inside: bool },
    /// The wander path has ended: walk its last stretch to `end` (arrival radius bound radius x 2.5, precise), facing
    /// `face` (within fDefaultAngleTolerance); then wait `delay`.
    Settle { end: Vec3, radius: f32, face: Vec3 },
}

/// 0x140442DF0. `dt` = the update's elapsed seconds (the package context's +0x30).
pub fn update(st: &mut WanderState, loc: &TravelLocation, dt: f32, env: &dyn WanderEnv, rolls: &mut Rolls, s: &Settings) -> WanderStep {
    let radius = if loc.radius <= s.ai_distance_radius_min_location { s.ai_distance_radius_min_location } else { loc.radius };
    if env.in_furniture() {
        return WanderStep::GetUp;
    }
    if env.on_other_path() {
        return WanderStep::WalkAndWait;
    }
    if !env.in_location_space() {
        st.path = None;
        st.delay = wander_delay(env.energy(), rolls);
        let goal = Goal { centre: loc.centre, space: loc.space, radius: loc.radius, heading: None, precise: false, prefer_preferred_path: false, speed: Speed::Walk };
        return WanderStep::PathToLocation { goal };
    }
    if 0.0 < st.delay {
        st.delay -= dt;
        return WanderStep::Wait;
    }
    match st.path {
        None => {
            st.path = Some(false);
            WanderStep::Wander { centre: loc.centre, radius, min_dist: st.min_dist, keep_inside: st.keep_inside }
        }
        Some(_) => {
            // (the end's z is raised to the water level when the actor swims: the caller's wander_end gives it so)
            let Some(end) = env.wander_end() else { return WanderStep::Wait };
            st.path = None;
            // face a point on the Location's circle: the direction from the end to the centre turned by s * pi/4
            // (s uniform in [-1, 1)), scaled by t * radius (t uniform in [0, 1])
            let (mut dx, mut dy) = (loc.centre.x - end.x, loc.centre.y - end.y);
            let len = (dx * dx + dy * dy).sqrt();
            if len > 0.0 {
                dx /= len;
                dy /= len;
            }
            let a = (mt_u32(rolls) as f32 * 4.656613e-10 - 1.0) * 0.25 * std::f32::consts::PI;
            let t = mt_u32(rolls) as f32 * INV_2_32;
            let (sn, cs) = crate::dmath::sin_cos(a); // (the engine calls the CRT sinf/cosf; the sim's are platform-independent)
            let face = Vec3::new((cs * dx + sn * dy) * t * radius + loc.centre.x, (cs * dy + sn * -dx) * t * radius + loc.centre.y, loc.centre.z);
            st.delay = if env.swimming() { 1.0 } else { wander_delay(env.energy(), rolls) };
            WanderStep::Settle { end, radius: env.bound_radius() * 1.25 * 2.0, face }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::sandbox::Location;
    use crate::ai::settings::ENGINE;
    use crate::ai::travel::{travel_location, RefBase};

    struct Env {
        space: bool,
        end: Option<Vec3>,
    }
    impl WanderEnv for Env {
        fn in_furniture(&self) -> bool {
            false
        }
        fn on_other_path(&self) -> bool {
            false
        }
        fn in_location_space(&self) -> bool {
            self.space
        }
        fn wander_end(&self) -> Option<Vec3> {
            self.end
        }
        fn swimming(&self) -> bool {
            false
        }
        fn bound_radius(&self) -> f32 {
            20.0
        }
        fn energy(&self) -> u8 {
            50
        }
    }

    #[test]
    fn delay_bounds() {
        let mut r = Rolls { seed: 1, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 };
        for _ in 0..200 {
            let d = wander_delay(50, &mut r);
            assert!((0.0..=25.0).contains(&d), "{d}: (100 - 50) * u * 0.5");
        }
        assert_eq!(wander_delay(100, &mut r), 0.0);
    }

    #[test]
    fn wander_cycle() {
        // the Sit template's Wander (p=00,06,08,FF): around the sit location, radius 0 -> 100
        let loc = travel_location(&Location { reference: 0, centre: Vec3::new(-495.0, 155.0, 0.0), space: 0x133C6, radius: 100.0, is_point: true }, RefBase::Other, 0.0, &ENGINE);
        let mut st = start(None, None, &ENGINE);
        assert_eq!(st.min_dist, 200.0);
        let mut r = Rolls { seed: 2, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 };
        let mut e = Env { space: true, end: None };
        assert_eq!(update(&mut st, &loc, 0.1, &e, &mut r, &ENGINE), WanderStep::Wander { centre: loc.centre, radius: 100.0, min_dist: 200.0, keep_inside: false });
        assert_eq!(update(&mut st, &loc, 0.1, &e, &mut r, &ENGINE), WanderStep::Wait, "walking the wander path");
        e.end = Some(Vec3::new(-395.0, 155.0, 0.0));
        let WanderStep::Settle { radius, face, .. } = update(&mut st, &loc, 0.1, &e, &mut r, &ENGINE) else { panic!() };
        assert_eq!(radius, 50.0);
        let d = ((face.x - loc.centre.x).powi(2) + (face.y - loc.centre.y).powi(2)).sqrt();
        assert!(d <= 100.0 + 1e-3, "the facing point is within the radius of the centre: {d}");
        assert!(st.delay > 0.0 && st.delay <= 25.0);
        e.end = None;
        assert_eq!(update(&mut st, &loc, 0.1, &e, &mut r, &ENGINE), WanderStep::Wait, "then the wait");
    }
}
