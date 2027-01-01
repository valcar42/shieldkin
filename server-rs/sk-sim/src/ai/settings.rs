//! The game settings the package procedures read: SkyrimVR.exe 1.4.15's `Setting` objects, overridden by the GMSTs of
//! the six masters where they have one (read 2026-11-03 from Skyrim.esm; Update, Dawnguard, HearthFires, Dragonborn and
//! SkyrimVR.esm override none of these). docs/re/AI.md 1.10 has the table with both values.
//!
//! A server with a modded load order should build its `Settings` from that load order's GMSTs; `ENGINE` is vanilla.

/// Index = the sandbox activity type (sandbox::Activity as usize).
pub const ACTIVITY_TYPES: usize = 7;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// fSandBoxSearchRadius: the scan radius when the Location's radius is <= 0.
    pub sandbox_search_radius: f32,
    /// fSandboxCylinderTop / fSandboxCylinderBottom: the vertical window (z - centre.z) of a candidate and of "inside".
    pub sandbox_cylinder_top: f32,
    pub sandbox_cylinder_bottom: f32,
    /// fSandBoxRadiusHysteresis: a walk-home path ending further than radius + this from the centre is replaced.
    pub sandbox_radius_hysteresis: f32,
    /// fSandBoxInterMarkerMinDist: from an idle marker, another idle marker must be at least this far from the actor.
    pub sandbox_inter_marker_min_dist: f32,
    /// fMinSandboxRescanSeconds / fMaxSandboxRescanSeconds (real seconds).
    pub sandbox_rescan_min: f32,
    pub sandbox_rescan_max: f32,
    /// fSandBoxDelayEvalSeconds: cap on the delay passed to the process when an activity begins.
    pub sandbox_delay_eval: f32,
    /// Slot i (0 sleep, 1 breakfast, 2 lunch, 3 dinner): start drawn in [min, max] (wrapping 24 h), length in [min, max].
    /// Tables 0x141E97D70.. (stride 0x20: start min, start max, length min, length max).
    pub slot_start: [[f32; 2]; 4],
    pub slot_length: [[f32; 2]; 4],
    /// fSandboxDurationBase, fSandboxDurationRangeMult, fSandboxEnergyMult.
    pub sandbox_duration_base: f32,
    pub sandbox_duration_range_mult: f32,
    pub sandbox_energy_mult: f32,
    /// fSandboxDurationMult<Type> (table 0x141E97D00) and fSandboxEnergyMult<Type> (0x141E97D38), by activity type:
    /// Sitting, Sleeping, EatStanding, EatSitting, Wandering, IdleMarker, Furniture.
    pub sandbox_duration_mult: [f32; ACTIVITY_TYPES],
    pub sandbox_energy_mult_type: [f32; ACTIVITY_TYPES],
    /// fAIWanderDefaultMinDist.
    pub ai_wander_default_min_dist: f32,
    /// fAIDistanceRadiusMinLocation: the "inside the Location" radius when it is ~0, and the floor of point locations.
    pub ai_distance_radius_min_location: f32,
    /// fAIMarkerDestinationRadius (exe 25, Skyrim.esm 50).
    pub ai_marker_destination_radius: f32,
    /// fEvaluatePackageTimer (real seconds) and fEvaluateProcedureTimer.
    /// fAIFurnitureDestinationRadius: a Travel Location on furniture arrives within max(radius, this).
    pub ai_furniture_destination_radius: f32,
    /// fAIMinLocationHeight: a reference Location's vertical reach is max(radius, this).
    pub ai_min_location_height: f32,
    /// fHeadingMarkerAngleTolerance, fFurnitureMarkerAngleTolerance, fDefaultAngleTolerance (degrees): how closely an
    /// arriving actor turns to a Location's heading.
    pub heading_marker_angle_tolerance: f32,
    pub furniture_marker_angle_tolerance: f32,
    pub default_angle_tolerance: f32,
    pub evaluate_package_timer: f32,
    pub evaluate_procedure_timer: f32,
    /// The TimeScale global (game seconds per real second).
    pub time_scale: f32,
}

/// Vanilla SkyrimVR: exe values with Skyrim.esm's overrides applied (marked `esm`).
pub const ENGINE: Settings = Settings {
    sandbox_search_radius: 6000.0,
    sandbox_cylinder_top: 150.0,
    sandbox_cylinder_bottom: -100.0, // esm (exe -50)
    sandbox_radius_hysteresis: 50.0, // esm (exe 10)
    sandbox_inter_marker_min_dist: 100.0,
    sandbox_rescan_min: 3.0,
    sandbox_rescan_max: 6.0,
    sandbox_delay_eval: 5.0,
    slot_start: [[19.0, 1.0], [6.0, 9.0], [11.5, 12.5], [18.0, 19.0]],
    slot_length: [[6.0, 10.0], [0.1, 0.25], [0.1, 0.25], [0.1, 0.25]],
    sandbox_duration_base: 0.2, // esm (exe 0.02)
    sandbox_duration_range_mult: 0.25,
    sandbox_energy_mult: 0.05,
    //                     Sit  Sleep EatStand EatSit Wander Idle Furniture
    sandbox_duration_mult: [2.0, 2.0, 1.5, 1.5, 0.5, 1.5, 3.0], // esm: EatStanding, EatSitting, IdleMarker 1.5; Furniture 3 (exe 0.75, 0.75, 1, 2)
    sandbox_energy_mult_type: [-0.1, -0.1, -0.05, -0.05, 0.2, -0.05, -0.1], // esm: IdleMarker -0.05 (exe 0.05)
    ai_wander_default_min_dist: 200.0,
    ai_distance_radius_min_location: 100.0,
    ai_marker_destination_radius: 50.0, // esm (exe 25)
    ai_furniture_destination_radius: 150.0, // esm (exe 25)
    ai_min_location_height: 100.0,
    heading_marker_angle_tolerance: 5.0,
    furniture_marker_angle_tolerance: 10.0, // esm (exe 1)
    default_angle_tolerance: 5.0,
    evaluate_package_timer: 15.0,
    evaluate_procedure_timer: 3.0,
    time_scale: 20.0,
};
