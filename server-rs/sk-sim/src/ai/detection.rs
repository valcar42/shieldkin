//! Detection: docs/re/AI.md section 11. SkyrimVR.exe 1.4.15:
//! - `Actor::CalculateDetection` 0x140606080 (SE 36758): range, view, light, the score, sound events and projectiles.
//! - the score 0x1403CC260 (SE 25812), the event score 0x1403CC750 (SE 25813), the range 0x1403CC200 (SE 25811), the
//!   bearing 0x140605FD0 (SE 36757).
//! - the light value: `AIProcess` CalculateLightValue 0x1406892E0 (SE 38900), `BSLight::GetLuminance` 0x141363250,
//!   `ShadowSceneNode::GetLuminanceAtPoint` 0x1412F9C10, the shadow-light test 0x140744B30.
//! - the cadence: `Actor::RequestDetectionLevel` 0x140605190 -> `ActorKnowledge::sub_1407186C0` 0x140743060 with the
//!   priority table at 0x141EB09D0; the queue 0x140744330 (SE 41659); `DetectionState::Set` 0x1407456D0.
//!
//! Inputs the renderer owns in the game are named as such (`LightInputs`): the server supplies them from its data
//! model (LIGH refs, cell lighting), and docs/re/AI.md 11.4 says exactly where that model is the engine's and where not.
// The comparisons are written as the exe's branches (a NaN falls the way the compiled code does), so clippy's
// rewrites (`!(a < b)` -> `a >= b`, manual clamps -> `clamp`) are declined here.
#![allow(clippy::neg_cmp_op_on_partial_ord, clippy::manual_clamp)]
use crate::state::Vec3;

/// The settings detection reads: exe defaults with Skyrim.esm's overrides (marked `esm`).
#[derive(Clone, Debug, PartialEq)]
pub struct DetectionSettings {
    pub sneak_base_value: f32,               // esm -15 (exe -25)
    pub player_detection_sneak_mult: f32,    // esm 0.4 (exe 1)
    pub player_detection_sneak_base: f32,    // esm 10 (exe 0)
    pub sneak_ambush_target_mod: f32,        // 2.5
    pub sneak_ambush_non_target_mod: f32,    // esm 0 (exe -0.25)
    pub sneak_alert_mod: f32,                // esm 0 (exe 0.2)
    pub sneak_combat_mod: f32,               // -0.4
    pub sneak_sleep_mod: f32,                // esm 0 (exe -0.2)
    pub sneak_perception_skill_max: f32,     // esm 100 (exe 90)
    pub sneak_perception_skill_min: f32,     // esm 0 (exe 10)
    pub sneak_max_distance: f32,             // esm 2500 (exe 1500)
    pub sneak_exterior_distance_mult: f32,   // esm 2.1 (exe 2)
    pub sneak_flying_distance_mult: f32,     // esm 3 (exe 2)
    pub sneak_distance_attenuation_exponent: f32, // 2
    pub sneak_sound_los_mult: f32,           // esm 0.3 (exe 0.25)
    pub sneak_sleep_bonus: f32,              // esm -0 (exe -0.5)
    pub sneak_running_mult: f32,             // 2
    pub sneak_action_mult: f32,              // esm 2 (exe 1)
    pub sneak_equipped_weight_mult: f32,     // 0.5
    pub sneak_equipped_weight_base: f32,     // 12
    pub sneak_sounds_mult: f32,              // esm 1 (exe 1.6)
    pub sneak_light_run_mult: f32,           // 0.2
    pub sneak_light_move_mult: f32,          // 0.01
    pub sneak_light_mult: f32,               // esm 0.33 (exe 1.4)
    pub sneak_light_exterior_mult: f32,      // esm 0.5 (exe 1)
    pub detection_sneak_light_mod: f32,      // esm 15 (exe 0)
    pub sneak_detection_size: [f32; 4],      // small 0.5, normal 1, large 1.5, very large 2
    pub detection_large_actor_size_mult: f32, // 1
    pub sneak_skill_mult: f32,               // 0.5
    pub detection_view_cone_deg: f32,        // 190
    pub detection_los_distance_angle_deg: f32, // 60
    pub detection_los_distance_mult_interior: f32, // 0.75
    pub detection_los_distance_mult_exterior: f32, // 0.5
    pub detection_combat_non_target_distance_mult: f32, // 0.75
    pub detection_night_eye_bonus: f32,      // 3
    pub light_level_exterior_mod: i32,       // 0
    pub light_level_interior_mod: i32,       // esm 25 (exe 50)
    pub light_level_max: i32,                // esm 300 (exe 100)
    pub detect_event_light_level_interior: i32, // 225
    pub detect_event_light_level_exterior: i32, // 75
    pub detect_event_distance_player: f32,   // 1536
    pub detect_event_distance_npc: f32,      // 512
    pub detect_event_distance_very_loud_mult: f32, // 2
    pub sound_level_very_loud: i32,          // 200
    pub detect_event_sneak_distance_very_loud: f32, // 3072
    pub detect_projectile_distance_player: f32, // 1024
    pub detect_projectile_distance_npc: f32, // 512
    pub light_recalc_timer: f32,             // 2
    pub light_recalc_timer_player: f32,      // 0.5
}

pub const ENGINE: DetectionSettings = DetectionSettings {
    sneak_base_value: -15.0,
    player_detection_sneak_mult: 0.4,
    player_detection_sneak_base: 10.0,
    sneak_ambush_target_mod: 2.5,
    sneak_ambush_non_target_mod: 0.0,
    sneak_alert_mod: 0.0,
    sneak_combat_mod: -0.4,
    sneak_sleep_mod: 0.0,
    sneak_perception_skill_max: 100.0,
    sneak_perception_skill_min: 0.0,
    sneak_max_distance: 2500.0,
    sneak_exterior_distance_mult: 2.1,
    sneak_flying_distance_mult: 3.0,
    sneak_distance_attenuation_exponent: 2.0,
    sneak_sound_los_mult: 0.3,
    sneak_sleep_bonus: -0.0,
    sneak_running_mult: 2.0,
    sneak_action_mult: 2.0,
    sneak_equipped_weight_mult: 0.5,
    sneak_equipped_weight_base: 12.0,
    sneak_sounds_mult: 1.0,
    sneak_light_run_mult: 0.2,
    sneak_light_move_mult: 0.01,
    sneak_light_mult: 0.33,
    sneak_light_exterior_mult: 0.5,
    detection_sneak_light_mod: 15.0,
    sneak_detection_size: [0.5, 1.0, 1.5, 2.0],
    detection_large_actor_size_mult: 1.0,
    sneak_skill_mult: 0.5,
    detection_view_cone_deg: 190.0,
    detection_los_distance_angle_deg: 60.0,
    detection_los_distance_mult_interior: 0.75,
    detection_los_distance_mult_exterior: 0.5,
    detection_combat_non_target_distance_mult: 0.75,
    detection_night_eye_bonus: 3.0,
    light_level_exterior_mod: 0,
    light_level_interior_mod: 25,
    light_level_max: 300,
    detect_event_light_level_interior: 225,
    detect_event_light_level_exterior: 75,
    detect_event_distance_player: 1536.0,
    detect_event_distance_npc: 512.0,
    detect_event_distance_very_loud_mult: 2.0,
    sound_level_very_loud: 200,
    detect_event_sneak_distance_very_loud: 3072.0,
    detect_projectile_distance_player: 1024.0,
    detect_projectile_distance_npc: 512.0,
    light_recalc_timer: 2.0,
    light_recalc_timer_player: 0.5,
};

const DEG: f32 = 0.017_453_292;
const PI: f32 = std::f32::consts::PI; // 0x40490FDB, the exe's constant

/// `powf(f, exponent)` as the engine calls it. For the vanilla exponent 2 the CRT's correctly rounded result is the f32
/// product; another exponent goes through dmath::pow, which is deterministic but not bit-identical to the CRT.
fn attenuation(f: f32, e: f32) -> f32 {
    if e == 2.0 {
        f * f
    } else {
        crate::dmath::pow(f, e)
    }
}

/// The detection level rule: the integer part, except that 0 < x < 1 counts as 1.
fn level_of(x: f32) -> i32 {
    if 1.0 <= x || x <= 0.0 {
        x as i32
    } else {
        1
    }
}

/// 0x1403CC200: the sneak range.
pub fn max_distance(exterior: bool, either_flying: bool, s: &DetectionSettings) -> f32 {
    let mut d = if exterior { s.sneak_exterior_distance_mult * s.sneak_max_distance } else { s.sneak_max_distance };
    if either_flying {
        d *= s.sneak_flying_distance_mult;
    }
    d
}

/// Everything the score 0x1403CC260 takes (its 22 arguments, named; CalculateDetection fills them).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScoreInputs {
    pub detector_is_player: bool,
    pub target_is_player: bool,
    /// Sneak skill (actor value 0x0F, clamped) of the detector and of the target.
    pub detector_sneak: f32,
    pub target_sneak: f32,
    /// The target's size class (race +0x128 via +0x1F0; 1 when none): 0 small .. 3 very large.
    pub target_size: i32,
    pub los: bool,
    pub in_view: bool,
    pub distance: f32,
    /// The light level after the ambient and the clamp (`light_level`).
    pub light: i32,
    /// The detector's Blindness (actor value 0x54), as an int.
    pub detector_blindness: i32,
    /// The target is invisible (actor value 0x36 > 0): no sight.
    pub target_invisible: bool,
    /// `Character::sub_1406195D0(target)`: the equipped armour weight the noise uses.
    pub target_equipped_weight: f32,
    pub target_moving: bool,
    pub target_sneaking: bool,
    /// The target's movement noise mult (actor value 0x5C).
    pub target_noise_mult: f32,
    pub target_running: bool,
    /// The detector is asleep (sit state 7).
    pub detector_sleeping: bool,
    /// Actor vfunc +0x728 of the detector (`fSneakAlertMod`; probably IsInCombat: the Follow code calls it on the
    /// player before a combat-group check). With Skyrim.esm's fSneakAlertMod 0 it only gates the range cut below.
    pub detector_in_combat: bool,
    /// The target's action noise (+0x114).
    pub target_action_noise: i32,
    pub exterior: bool,
    pub either_flying: bool,
    /// The detector is in combat with somebody other than the target.
    pub detector_busy_in_combat: bool,
    /// 1: the detector runs an ambush package and the target is its target; 2: an ambush package, another target; 0: none.
    pub ambush: i32,
}

/// The score 0x1403CC260 -> (level, sound, sight, skill). Perk entries 0x39 (the target's sneak) and 0x30 (the light
/// movement factor) are not applied: no perks on NPCs in the inn slice (docs/re/AI.md 11.5).
pub fn score(i: &ScoreInputs, s: &DetectionSettings) -> (i32, f32, f32, f32) {
    let mut det_sneak = i.detector_sneak;
    if i.detector_is_player {
        det_sneak = s.player_detection_sneak_mult * det_sneak + s.player_detection_sneak_base;
    }
    let mut tgt_sneak = i.target_sneak;
    if i.target_is_player {
        tgt_sneak = s.player_detection_sneak_mult * tgt_sneak + s.player_detection_sneak_base;
    }
    let ambush = match i.ambush {
        1 => s.sneak_ambush_target_mod,
        2 => s.sneak_ambush_non_target_mod,
        _ => 0.0,
    };
    let in_view = if i.target_invisible { 0 } else { i.in_view as i32 };
    let alert = (i.detector_in_combat as i32) as f32 * s.sneak_alert_mod;
    let combat = (i.detector_busy_in_combat as i32) as f32 * s.sneak_combat_mod;
    let sleep = (i.detector_sleeping as i32) as f32 * s.sneak_sleep_mod;
    let perception = (s.sneak_perception_skill_max - s.sneak_perception_skill_min) * det_sneak * 0.01 + s.sneak_perception_skill_min;
    let max_d = max_distance(i.exterior, i.either_flying, s);
    let mut f = (max_d - i.distance) / max_d;
    if f <= 0.0 {
        f = 0.0;
    }
    let f2 = attenuation(f, s.sneak_distance_attenuation_exponent);
    let sound_f = if !i.los && i.ambush != 1 { s.sneak_sound_los_mult * f2 } else { f2 };
    let noise = if i.target_noise_mult < 0.0 { 0.0 } else { i.target_noise_mult };
    let sleep_bonus = if i.detector_sleeping { s.sneak_sleep_bonus } else { 0.0 };
    let run = if i.target_running { s.sneak_running_mult } else { 1.0 };
    let mut sound = (((s.sneak_action_mult as i32) * i.target_action_noise) as f32
        + run * (s.sneak_equipped_weight_mult * i.target_equipped_weight + s.sneak_equipped_weight_base) * (i.target_moving as i32) as f32 * noise)
        * s.sneak_sounds_mult
        * sound_f
        * (sleep_bonus + 1.0);
    if sound <= 0.0 {
        sound = 0.0;
    }
    let light_move = (i.target_running as i32) as f32 * s.sneak_light_run_mult + (i.target_moving as i32) as f32 * s.sneak_light_move_mult + 1.0;
    let light_mult = if i.exterior { s.sneak_light_exterior_mult } else { s.sneak_light_mult };
    let blind = if i.detector_sleeping { 0.0 } else { (100.0 - i.detector_blindness as f32) * 0.01 };
    let size = match i.target_size {
        0 => s.sneak_detection_size[0],
        1 => s.sneak_detection_size[1],
        2 => s.sneak_detection_size[2],
        3 => s.sneak_detection_size[3],
        _ => 1.0,
    };
    let mut sight = in_view as f32 * f2 * light_move * (i.light as f32 * light_mult + s.detection_sneak_light_mod) * blind * s.detection_large_actor_size_mult * size;
    if sight <= 0.0 {
        sight = 0.0;
    }
    let skill = (f2 * (alert + 1.0 + sleep + combat + ambush) * perception - (i.target_sneaking as i32) as f32 * tgt_sneak) * s.sneak_skill_mult;
    let total = sound + s.sneak_base_value + sight + skill;
    (level_of(total), sound, sight, skill)
}

/// The light level CalculateDetection uses (0x140606080, its light block): the target's light value (the integer part
/// of process +0x3A8), x3 when the detector has Night Eye, minus the ambient (outdoors iLightLevelExteriorMod; indoors
/// the smaller of iLightLevelInteriorMod and (int)(100 x the largest of Sky +0xCC/+0xD0/+0xD4)), clamped to
/// 0..iLightLevelMax. Perk entry 0x2F (detection light) is not applied.
pub fn light_level(target_light_value: f32, detector_night_eye: bool, exterior: bool, sky_ambient: [f32; 3], s: &DetectionSettings) -> i32 {
    let mut l = target_light_value as i32;
    if detector_night_eye {
        l *= s.detection_night_eye_bonus as i32;
    }
    let ambient = if exterior {
        s.light_level_exterior_mod
    } else {
        let a = sky_ambient[1].max(sky_ambient[2]).max(sky_ambient[0]);
        let v = (a * 100.0) as i32;
        if v < s.light_level_interior_mod {
            v
        } else {
            s.light_level_interior_mod
        }
    };
    (l - ambient).max(0).min(s.light_level_max)
}

/// A sound event the detector may hear: its loudness and where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoundEvent {
    pub loudness: i32,
    pub pos: Vec3,
    /// `Actor::CalculateLOS` from the detector to the point: nothing hit, or the hit within 5 units of it.
    pub visible: bool,
}

/// What CalculateDetection reads besides the score's inputs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Situation {
    pub detector_pos: Vec3,
    pub target_pos: Vec3,
    /// The detector's heading (`PlayerCharacter::sub_140607AB0`, angle.z): bearings are 0 = +Y, clockwise.
    pub detector_heading: f32,
    /// `Actor::RequestLOS(target, 2 pi)`: any of the target's three eye points visible.
    pub los: bool,
    /// The faction reaction of the detector to the target is 2 or 3 (ally/friend), or neither has a process
    /// and the target is not a hostile player: sound events and projectiles are ignored.
    pub ignores_events: bool,
    pub event: Option<SoundEvent>,
    /// Projectiles near the target (within fDetectProjectileDistance of it: 1024 for the player, 512 for an NPC), each
    /// with whether the detector sees it (`Character::sub_1405FCB90`); they count as sound events of loudness 50.
    pub projectiles: [Option<(Vec3, bool)>; 4],
}

/// CalculateDetection's result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detection {
    /// -1000 out of range; -1 not detected; 0 heard a sound event or a projectile (not detected); > 0 detected.
    pub level: i32,
    pub in_view: bool,
    pub los: bool,
    /// Where the detector thinks the target (or the noise) is.
    pub pos: Vec3,
}

fn dist_sq(a: Vec3, b: Vec3) -> f32 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// The event score 0x1403CC750 (sound events and projectiles): sound by loudness, and sight at a fixed light level.
pub fn event_score(loudness: i32, los: bool, distance: f32, in_view: bool, detector_sleeping: bool, exterior: bool, s: &DetectionSettings) -> i32 {
    let mut max_d = if s.sound_level_very_loud <= loudness { s.detect_event_sneak_distance_very_loud } else { s.sneak_max_distance };
    if exterior {
        max_d *= s.sneak_exterior_distance_mult;
    }
    let mut f = (max_d - distance) / max_d;
    if f <= 0.0 {
        f = 0.0;
    }
    let f2 = attenuation(f, s.sneak_distance_attenuation_exponent);
    let sound_f = if !los { s.sneak_sound_los_mult * f2 } else { f2 };
    let mut sound = ((s.sneak_action_mult as i32 * loudness) as f32) * s.sneak_sounds_mult * sound_f;
    if sound <= 0.0 {
        sound = 0.0;
    }
    let light = if exterior { s.detect_event_light_level_exterior } else { s.detect_event_light_level_interior };
    let light_mult = if exterior { s.sneak_light_exterior_mult } else { s.sneak_light_mult };
    let blind = if detector_sleeping { 0.0 } else { (100.0 - 0.0) * 0.01 };
    let mut sight = (in_view as i32) as f32 * f2 * (light as f32 * light_mult + s.detection_sneak_light_mod) * blind;
    if sight <= 0.0 {
        sight = 0.0;
    }
    level_of(sound + s.sneak_base_value + sight)
}

/// `Actor::CalculateDetection` 0x140606080 for one detector and target. `score_in` carries the target/detector state
/// (its `los`, `in_view` and `distance` are filled here).
pub fn calculate(sit: &Situation, score_in: &ScoreInputs, s: &DetectionSettings) -> Detection {
    let mut out = Detection { level: -1000, in_view: false, los: false, pos: sit.target_pos };
    let d2 = dist_sq(sit.detector_pos, sit.target_pos);
    let angle_to_target = angle_to(sit, sit.target_pos);
    let mut max_d = max_distance(score_in.exterior, score_in.either_flying, s);
    if !score_in.target_is_player && score_in.detector_in_combat && score_in.detector_busy_in_combat {
        max_d *= s.detection_combat_non_target_distance_mult;
    }
    if d2 < max_d * max_d {
        let cone = s.detection_los_distance_angle_deg * DEG;
        if cone < angle_to_target {
            let m = if score_in.exterior { s.detection_los_distance_mult_exterior } else { s.detection_los_distance_mult_interior };
            max_d *= ((angle_to_target - cone) / (PI - cone)) * (m - 1.0) + 1.0;
        }
        if d2 < max_d * max_d {
            out.los = sit.los;
            if out.los {
                out.in_view = angle_to_target < s.detection_view_cone_deg * DEG * 0.5;
            }
        }
        let mut si = *score_in;
        si.los = out.los;
        si.in_view = out.in_view;
        si.distance = crate::dmath::sqrt(d2);
        let (lvl, ..) = score(&si, s);
        out.level = if lvl == 0 { -1 } else { lvl };
        if 0 < out.level {
            return out;
        }
    }
    if sit.ignores_events {
        return out;
    }
    if let Some(ev) = sit.event {
        let mut lim = if score_in.target_is_player { s.detect_event_distance_player } else { s.detect_event_distance_npc };
        if s.sound_level_very_loud <= ev.loudness {
            lim *= s.detect_event_distance_very_loud_mult;
        }
        let e2 = dist_sq(ev.pos, sit.detector_pos);
        if e2 < lim * lim {
            let ang = angle_to(sit, ev.pos);
            let in_view = ev.visible && ang < s.detection_view_cone_deg * 0.5 * DEG;
            if 0 < event_score(ev.loudness, ev.visible, crate::dmath::sqrt(e2), in_view, score_in.detector_sleeping, score_in.exterior, s) {
                out.level = 0;
                out.pos = ev.pos;
                return out;
            }
        }
    }
    for p in sit.projectiles.iter().flatten() {
        let (pos, los) = *p;
        let dist = crate::dmath::sqrt(dist_sq(sit.detector_pos, pos));
        let ang = angle_to(sit, pos);
        let in_view = los && ang < s.detection_view_cone_deg * 0.5 * DEG;
        if 0 < event_score(50, los, dist, in_view, score_in.detector_sleeping, score_in.exterior, s) {
            out.level = 0;
            out.pos = pos;
            return out;
        }
    }
    out
}

/// 0x140605FD0: |bearing from the detector to `p` - its heading|, wrapped to [0, pi].
fn angle_to(sit: &Situation, p: Vec3) -> f32 {
    let b = crate::dmath::atan2(p.x - sit.detector_pos.x, p.y - sit.detector_pos.y);
    crate::dmath::wrap_pi(b - sit.detector_heading).abs()
}

// ---- the light value (what the renderer computes in the game) ----

/// A light as `BSLight::GetLuminance` reads its NiLight: world position (+0xA0), diffuse colour (+0x144..+0x14C),
/// radius (+0x150), dimmer (+0x15C), and whether it attenuates (+0x44 of the BSLight: point lights).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub pos: Vec3,
    pub diffuse: [f32; 3],
    pub radius: f32,
    pub dimmer: f32,
    pub point: bool,
}

/// 0x141363250: `(r + g + b) * dimmer / 3`, times `1 - clamp(d / radius, 0, 1)^2` for a point light.
pub fn luminance(l: &Light, at: Vec3) -> f32 {
    let mut att = 1.0;
    if l.point {
        let d = crate::dmath::sqrt(dist_sq(at, l.pos));
        let mut t = d * (1.0 / l.radius);
        if !(0.0 <= t) {
            t = 0.0;
        } else if 1.0 < t {
            t = 1.0;
        }
        att = 1.0 - t * t;
    }
    (l.diffuse[1] * l.dimmer + l.diffuse[0] * l.dimmer + l.diffuse[2] * l.dimmer) * att * 0.333_333_34
}

/// The scene's directional light (ShadowSceneNode +0x228): ambient (+0x138..), diffuse (+0x144..), dimmer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Directional {
    pub ambient: [f32; 3],
    pub diffuse: [f32; 3],
    pub dimmer: f32,
}

/// The renderer-side inputs of the light value.
#[derive(Clone, Debug, PartialEq)]
pub struct LightInputs {
    /// An NPC: the lights attached to its geometry by the renderer. The player: the scene's non-shadow lights.
    pub lights: Vec<Light>,
    /// The player only: the scene's shadow-casting lights with whether each reaches the player (0x140744B30: within
    /// the light's radius and a layer-0x29 ray from the light to the eye point hits nothing but the player).
    pub shadow_lights: Vec<(Light, bool)>,
    pub directional: Option<Directional>,
    /// The player only: the directional light reaches the player (exterior, by the same ray test).
    pub directional_reaches: bool,
    /// DAT_1434234C0 +0xF0: the current imagespace's Sunlight Scale (ai::lighting::Hdr::directional_factor; AI.md 11.8).
    pub directional_factor: f32,
    pub interior: bool,
}

/// 0x1406892E0: the light value at the actor's eye point (`Actor::GetEyePos` type 3), x100.
pub fn light_value(is_player: bool, eye: Vec3, li: &LightInputs) -> f32 {
    let avg = |c: [f32; 3]| (c[1] + c[0] + c[2]) * 0.333_333_34;
    if is_player {
        let mut sum = 0.0;
        for l in &li.lights {
            sum += luminance(l, eye);
        }
        for (l, reaches) in &li.shadow_lights {
            if *reaches {
                sum += luminance(l, eye);
            }
        }
        let (amb, dif) = match li.directional {
            Some(d) => (avg(d.ambient), (d.diffuse[1] * d.dimmer + d.diffuse[0] * d.dimmer + d.diffuse[2] * d.dimmer) * 0.333_333_34),
            None => (0.0, 0.0),
        };
        let sun = li.directional.is_some() && li.directional_reaches;
        let extra = if li.interior || sun { li.directional_factor * dif + amb } else { amb };
        (sum + extra) * 100.0
    } else {
        let mut sum = 0.0;
        for l in &li.lights {
            sum += luminance(l, eye);
        }
        let extra = match li.directional {
            // the NPC path reads the directional light's diffuse without its dimmer
            Some(d) => li.directional_factor * avg(d.diffuse) + avg(d.ambient),
            None => 0.0,
        };
        (sum + extra) * 100.0
    }
}

// ---- the light values from data (docs/re/AI.md 11.6) ----

/// A LIGH record's fields the light reads (TESObjectLIGH +0xE4 radius, +0xE8 colour bytes, +0xEC flags, +0x108 fade).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LighRecord {
    pub radius: u32,
    pub color: [u8; 3],
    pub flags: u32,
    pub fade: f32,
}

/// `TESObjectLIGH::GenDynamic` 0x1402308A0 for a placed light: diffuse = colour / 255 (negated for a negative light,
/// flag 4), radius = the record's + XRDS (`TESObjectREFR::sub_1402A6040`; <= 0 becomes 0.1), dimmer = the record's fade +
/// XLIG's fade offset (extra 0x91 +0x14), or 0 while the extra's +0x20 byte is set (`xlig.1`: not XLIG data but the
/// "fading in" flag ObjectReference.Enable(abFadeIn = true) sets and the enable functor clears, SE 56038 / SE 17222). `pos` is the light node's world
/// position: the reference's, or its mesh's AttachLight node (not read here). Flicker (flag 8) and pulse (0x180) then
/// vary the dimmer every frame (`LightREFRData::UpdateLight_Game` 0x140230F50, not ported).
pub fn light_from_record(l: &LighRecord, xrds: f32, xlig: Option<(f32, bool)>, pos: Vec3) -> Light {
    let k = 0.003_921_569_f32;
    let mut c = [l.color[0] as f32 * k, l.color[1] as f32 * k, l.color[2] as f32 * k];
    if l.flags & 4 != 0 {
        c = [-c[0], -c[1], -c[2]];
    }
    let mut radius = l.radius as f32 + xrds;
    if radius <= 0.0 {
        radius = 0.1;
    }
    let dimmer = match xlig {
        Some((_, true)) => 0.0,
        Some((delta, false)) => delta + l.fade,
        None => l.fade,
    };
    Light { pos, diffuse: c, radius, dimmer, point: true }
}

/// A climate's TNAM times (bytes, 10-minute units): sunrise begin, sunrise end, sunset begin, sunset end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClimateTimes(pub [u8; 4]);

/// fDaytimeColorExtension (0.5, not overridden by the masters).
pub const DAYTIME_COLOR_EXTENSION: f32 = 0.5;

/// `Sky::FillColorBlend` 0x1403C5B40: (time 1, time 2, weight of time 1) for the hour; times 0 sunrise, 1 day,
/// 2 sunset, 3 night.
pub fn color_times(hour: f32, c: &ClimateTimes) -> (usize, usize, f32) {
    let sixth = 0.166_666_67_f32;
    let mut rise_begin = c.0[0] as f32 * sixth - DAYTIME_COLOR_EXTENSION;
    if rise_begin < 0.0 {
        rise_begin = 0.0;
    }
    let rise_end = c.0[1] as f32 * sixth;
    let set_begin = c.0[2] as f32 * sixth;
    let mut set_end = DAYTIME_COLOR_EXTENSION + c.0[3] as f32 * sixth;
    if 23.99 < set_end {
        set_end = 23.99;
    }
    if rise_begin < hour && hour < rise_end {
        let half = (rise_end - rise_begin) * 0.5;
        let mid = half + rise_begin;
        return if mid <= hour { (0, 1, 1.0 - (hour - mid) / half) } else { (0, 3, 1.0 - (mid - hour) / half) };
    }
    if hour < rise_end || set_begin < hour {
        if hour <= set_begin {
            if hour < set_end && rise_begin < hour {
                return (1, 1, 1.0);
            }
        } else if hour < set_end {
            let half = (set_end - set_begin) * 0.5;
            let mid = half + set_begin;
            return if mid <= hour { (2, 3, 1.0 - (hour - mid) / half) } else { (2, 1, 1.0 - (mid - hour) / half) };
        }
        return (3, 3, 1.0);
    }
    (1, 1, 1.0)
}

/// A weather's NAM0 colours: [colour type][time of day] RGBA bytes (TESWeather +0x698). Type 3 is Ambient, 4 Sunlight.
pub type WeatherColors = [[[u8; 4]; 4]; 17];

/// `Sky::SetColor` 0x1403C4050 (without lightning): a sky colour outdoors, blending the current weather (weight
/// `pct`, Sky +0x1B8) with the last one across the two times of `color_times`, clamped to at most 1.
pub fn sky_color(kind: usize, hour: f32, climate: &ClimateTimes, current: &WeatherColors, last: Option<&WeatherColors>, pct: f32) -> [f32; 3] {
    let (t1, t2, w) = color_times(hour, climate);
    let (w1, w2) = (w * pct, pct * (1.0 - w));
    let (w3, w4) = ((1.0 - pct) * w, (1.0 - pct) * (1.0 - w));
    let mut out = [0.0f32; 3];
    for (ch, o) in out.iter_mut().enumerate() {
        let (a, b) = (current[kind][t1][ch] as f32, current[kind][t2][ch] as f32);
        let (c, d) = match last {
            Some(l) => (l[kind][t1][ch] as f32, l[kind][t2][ch] as f32),
            None => (0.0, 0.0),
        };
        let mut v = (a * w1 + b * w2 + c * w3 + d * w4) * 0.003_921_569;
        if 1.0 < v {
            v = 1.0;
        }
        *o = v;
    }
    out
}

// ---- the exterior's light (r893, docs/re/CRIME.md 1b) ----

/// The sun's settings (`Sun::Update` 0x1403CB230 reads them; SkyrimVR.exe defaults, no master overrides them):
/// fSunAlphaTransTime, fSunXExtreme, fSunYExtreme, fSunZExtreme, fSunDirXExtreme.
pub const SUN_ALPHA_TRANS_TIME: f32 = 2.0;
pub const SUN_X_EXTREME: f32 = 400.0;
pub const SUN_Y_EXTREME: f32 = 25.0;
pub const SUN_Z_EXTREME: f32 = -100.0;
pub const SUN_DIR_X_EXTREME: f32 = 400.0;
/// The default imagespace (0x167) Sky falls back to for a weather without one.
pub const DEFAULT_IMAGESPACE: u32 = 0x167;

/// `Sun::Update` 0x1403CB230 in Sky mode 3 (a full sky: outdoors): the direction of the sun's NiDirectionalLight (Sun +0x38, its
/// rotation's first column, which `0x140744B30`'s "reaches" ray reads), unit length. The sun's x runs linearly from +fSunXExtreme at
/// (sunrise middle - fSunAlphaTransTime / 2) to -fSunXExtreme at (sunset middle + fSunAlphaTransTime / 2), and back through the night;
/// the direction is normalize(-fSunDirXExtreme / fSunXExtreme x (x, fSunYExtreme), fSunZExtreme). The climate's times are its TNAM
/// bytes / 6 (no fDaytimeColorExtension here, unlike the colours).
pub fn sun_direction(hour: f32, c: &ClimateTimes) -> Vec3 {
    let sixth = 0.166_666_67_f32;
    let rise_mid = c.0[1] as f32 * sixth * 0.5 + c.0[0] as f32 * sixth * 0.5;
    let set_mid = c.0[3] as f32 * sixth * 0.5 + c.0[2] as f32 * sixth * 0.5;
    let half = SUN_ALPHA_TRANS_TIME * 0.5;
    let (a, b) = (rise_mid - half, half + set_mid);
    let night = |h: f32| (h / (24.0 - (b - a))) * 2.0 - 1.0;
    let x = if hour <= a {
        if b <= hour {
            night(hour - b)
        } else {
            night((24.0 - b) + hour)
        }
    } else if b <= hour {
        night(hour - b)
    } else {
        1.0 - ((hour - a) / (b - a)) * 2.0
    } * SUN_X_EXTREME;
    let k = (-1.0 / SUN_X_EXTREME) * SUN_DIR_X_EXTREME;
    let v = [k * x, SUN_Y_EXTREME * k, SUN_Z_EXTREME];
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if n > 1e-6 {
        Vec3::new(v[0] / n, v[1] / n, v[2] / n)
    } else {
        Vec3::ZERO
    }
}

/// One weather as the exterior light reads it: its NAM0 colours (only types 3 Ambient and 4 Sunlight are read) and the Sunlight Scale
/// of its IMSP imagespace at each time of day (sunrise, day, sunset, night; a missing one is the default imagespace's).
#[derive(Clone, Debug, PartialEq)]
pub struct WeatherLight {
    pub colors: WeatherColors,
    pub sunlight_scale: [f32; 4],
}

/// What the sky gives detection outdoors: the scene's directional light (the sun's: ambient = Sky colour 3, diffuse = Sky colour 4,
/// dimmer 1, the NiLight default that no Sky update writes) and the current imagespace's Sunlight Scale, and the light's direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExteriorSky {
    pub directional: Directional,
    pub factor: f32,
    pub sun_dir: Vec3,
}

/// The sky outdoors at `hour`: `Sky::SetColor` for colours 3 and 4 (`sky_color`), `Sky` 0x1403C4C50's imagespace blend (the current
/// weather's two times weighted w x pct and (1 - w) x pct, the last weather's (1 - pct) x w and (1 - pct) x (1 - w) while it lasts:
/// the same times and weight as the colours, `color_times`), and `sun_direction`.
pub fn exterior_sky(hour: f32, c: &ClimateTimes, current: &WeatherLight, last: Option<&WeatherLight>, pct: f32) -> ExteriorSky {
    let ambient = sky_color(3, hour, c, &current.colors, last.map(|l| &l.colors), pct);
    let diffuse = sky_color(4, hour, c, &current.colors, last.map(|l| &l.colors), pct);
    let (t1, t2, w) = color_times(hour, c);
    let mut factor = current.sunlight_scale[t1] * (w * pct) + current.sunlight_scale[t2] * ((1.0 - w) * pct);
    if let Some(l) = last.filter(|_| pct < 1.0) {
        factor += l.sunlight_scale[t1] * ((1.0 - pct) * w) + l.sunlight_scale[t2] * ((1.0 - pct) * (1.0 - w));
    }
    ExteriorSky { directional: Directional { ambient, diffuse, dimmer: 1.0 }, factor, sun_dir: sun_direction(hour, c) }
}

/// The player's light level outdoors (AI.md 11.3, CalculateDetection's light term): the light value at its eye from the sun (its
/// diffuse only when the sun's ray reaches the eye: `sun_reaches`) and the placed lights that reach it, minus iLightLevelExteriorMod.
pub fn exterior_light_level(eye: Vec3, sky: &ExteriorSky, sun_reaches: bool, lights: &[Light], s: &DetectionSettings) -> i32 {
    let li = LightInputs { lights: lights.to_vec(), shadow_lights: Vec::new(), directional: Some(sky.directional), directional_reaches: sun_reaches, directional_factor: sky.factor, interior: false };
    light_level(light_value(true, eye, &li), false, true, [0.0; 3], s)
}

/// Where the sun's "reaches" ray starts (0x140744B30): 4096 units back along the light's direction from the eye.
pub fn sun_ray_origin(eye: Vec3, sky: &ExteriorSky) -> Vec3 {
    Vec3::new(eye.x - sky.sun_dir.x * 4096.0, eye.y - sky.sun_dir.y * 4096.0, eye.z - sky.sun_dir.z * 4096.0)
}

// ---- the cadence ----

/// The priority table 0x141EB09D0: (refresh, max age) in real seconds, by RequestDetectionLevel's priority.
pub const PRIORITY: [(f32, f32); 6] = [(0.0, 0.0), (2.0, 4.0), (1.5, 3.0), (1.0, 2.0), (0.5, 1.0), (0.25, 1.0)];

/// One ActorKnowledge's schedule: when its state was last set (+0x38 of its DetectionState) and whether it is queued
/// (+0x44, -FLT_MAX = not).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knowledge {
    pub has_state: bool,
    pub last_update: f32,
    pub queued_at: Option<f32>,
}

/// `ActorKnowledge::sub_1407186C0` (the read behind RequestDetectionLevel): Some(true) = use the stored state,
/// Some(false) = use it and queue a refresh now, None = unknown (-1000) and queue a refresh now.
pub fn request(k: &mut Knowledge, priority: usize, now: f32) -> Option<bool> {
    let (refresh, max_age) = PRIORITY[priority.min(5)];
    if !k.has_state {
        if k.queued_at.is_none() {
            k.queued_at = Some(now);
        }
        return None;
    }
    if k.queued_at.is_some() {
        return Some(true);
    }
    let age = now - k.last_update;
    if max_age <= age && age != max_age {
        k.queued_at = Some(now);
        return None;
    }
    if age <= refresh {
        return Some(true);
    }
    k.queued_at = Some(now);
    Some(false)
}

// ---- RequestLOS's points (docs/re/AI.md 11.9) ----------------------------------------------------------------------------

/// `Actor::GetEyePos`'s kinds (0x140605E00, SE 36755): where on an actor a line of sight is measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EyeKind {
    /// 1: the eyes (the head node, else the eye height)
    Eye = 1,
    /// 2: the head node, else 0.85 x the height
    Head = 2,
    /// 3: the process' second body node (+0x160), else 0.5 x the height
    Torso = 3,
    /// 4: 0.15 x the height (no node)
    Feet = 4,
}

/// What GetEyePos and the eye height read of an actor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Body {
    pub pos: Vec3,
    pub scale: f32,
    /// the bound box's min and max z (vfuncs +0x398 / +0x3A0)
    pub bound_min_z: f32,
    pub bound_max_z: f32,
    /// `Actor::sub_1402A0250`: ActorState flag 0x200 (sneaking) without 0x400 and not mounted
    pub sneaking: bool,
    /// the process' head node (+0x158) and second node (+0x160) world positions, when its 3D is loaded
    pub head_node: Option<Vec3>,
    pub torso_node: Option<Vec3>,
    /// a Character (vfunc +0x640 true): its eye height is the player's x its scale; else 0.75 x its bound height
    pub character: bool,
    /// the player itself (its eye height is the camera's, not modelled: give it as `player_eye_height`)
    pub is_player: bool,
}

/// The player's eye height the NPCs' follows (PlayerCharacter +0xFF8, set to fDefaultEyeHeight:VR 118 by its constructor
/// 0x1406C0850; later writers not traced).
pub const DEFAULT_EYE_HEIGHT_VR: f32 = 118.0;

/// SE 36448: scale x (bound max z - bound min z) (cached in the process).
pub fn body_height(b: &Body) -> f32 {
    b.scale * (b.bound_max_z - b.bound_min_z)
}

/// SE 36478 / SE 36845: the eye height: a Character's is the player's eye height x its scale, anything else's 0.75 x its
/// (unscaled) bound height; sneaking (SE 36449) x 0.57.
pub fn eye_height(b: &Body, player_eye_height: f32) -> f32 {
    let h = if b.is_player {
        player_eye_height
    } else if b.character {
        player_eye_height * b.scale
    } else {
        (b.bound_max_z - b.bound_min_z) * 0.75
    };
    if b.sneaking {
        h * 0.57
    } else {
        h
    }
}

/// `Actor::GetEyePos(kind)`.
pub fn eye_pos(b: &Body, kind: EyeKind, player_eye_height: f32) -> Vec3 {
    let node = match kind {
        EyeKind::Eye | EyeKind::Head => b.head_node,
        EyeKind::Torso => b.torso_node,
        EyeKind::Feet => None,
    };
    if let Some(n) = node {
        return n;
    }
    let sneak = if b.sneaking { 0.57 } else { 1.0 };
    let dz = match kind {
        EyeKind::Eye => eye_height(b, player_eye_height),
        EyeKind::Head => body_height(b) * sneak * 0.85,
        EyeKind::Torso => body_height(b) * sneak * 0.5,
        EyeKind::Feet => body_height(b) * sneak * 0.15,
    };
    Vec3::new(b.pos.x, b.pos.y, b.pos.z + dz)
}

/// The points RequestLOS tries on the target, in order: three (torso, head, feet) when the target is the player, the
/// detector's combat target, or the detector is the player; else the head only.
pub fn los_points(three: bool) -> &'static [EyeKind] {
    if three {
        &[EyeKind::Torso, EyeKind::Head, EyeKind::Feet]
    } else {
        &[EyeKind::Head]
    }
}

/// What a pick ray (layer 0x29, the LOS layer, `TES::Pick`) from the detector's eye to a point found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RayHit {
    Nothing,
    Target,
    Other,
}

/// `Actor::RequestLOS` (0x1406054A0, SE 36752): 0 = no line of sight, else the kind of the first point reached (a ray
/// that hits nothing or the target). With a view cone under 2 pi (fDetectionViewCone x pi/180 when negative), a target
/// outside it is not looked at. Only in a loaded cell (state 7) and with both 3D loaded (the caller's).
pub fn request_los(detector: &Body, heading: f32, target: &Body, three: bool, view_cone: f32, player_eye_height: f32, ray: &mut dyn FnMut(Vec3, Vec3) -> RayHit) -> u8 {
    let cone = if view_cone < 0.0 { 190.0 * 0.017453292 } else { view_cone };
    if cone < 6.2831855 {
        let mut a = crate::dmath::atan2(target.pos.x - detector.pos.x, target.pos.y - detector.pos.y) - heading;
        if a != 0.0 {
            if 0.0 <= a {
                if std::f32::consts::PI < a {
                    a = 6.2831855 - a;
                }
            } else if a <= -std::f32::consts::PI {
                a += 6.2831855;
            }
        }
        if cone * 0.5 <= a.abs() {
            return 0;
        }
    }
    // the detector's eye: its head node, else its position + the eye height
    let from = eye_pos(detector, EyeKind::Eye, player_eye_height);
    for &k in los_points(three) {
        let to = eye_pos(target, k, player_eye_height);
        match ray(from, to) {
            RayHit::Nothing | RayHit::Target => return k as u8,
            RayHit::Other => {}
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> ScoreInputs {
        ScoreInputs {
            detector_is_player: false,
            target_is_player: true,
            detector_sneak: 20.0,
            target_sneak: 15.0,
            target_size: 1,
            los: true,
            in_view: true,
            distance: 500.0,
            light: 50,
            detector_blindness: 0,
            target_invisible: false,
            target_equipped_weight: 20.0,
            target_moving: false,
            target_sneaking: false,
            target_noise_mult: 1.0,
            target_running: false,
            detector_sleeping: false,
            detector_in_combat: false,
            target_action_noise: 0,
            exterior: false,
            either_flying: false,
            detector_busy_in_combat: false,
            ambush: 0,
        }
    }

    #[test]
    fn score_terms_by_hand() {
        // f = (2500 - 500) / 2500 = 0.8, f^2 = 0.64
        let (lvl, sound, sight, skill) = score(&base(), &ENGINE);
        assert_eq!(sound, 0.0, "standing still, no action noise");
        // sight = 1 * 0.64 * 1 * (50 * 0.33 + 15) * 1 * 1 * 1 = 0.64 * 31.5 = 20.16
        assert!((sight - 20.16).abs() < 1e-4, "{sight}");
        // skill = (0.64 * 1 * 20 - 0) * 0.5 = 6.4
        assert!((skill - 6.4).abs() < 1e-4, "{skill}");
        // total = 0 - 15 + 20.16 + 6.4 = 11.56 -> 11
        assert_eq!(lvl, 11);
        // sneaking: - 0.5 * (0.4 * 15 + 10) = -8 -> 3.56 -> 3
        assert_eq!(score(&ScoreInputs { target_sneaking: true, ..base() }, &ENGINE).0, 3);
        // in the dark, sneaking, far: below zero
        let dark = ScoreInputs { target_sneaking: true, light: 0, distance: 1500.0, ..base() };
        assert!(score(&dark, &ENGINE).0 <= 0);
        // 0 < x < 1 counts as 1
        assert_eq!(level_of(0.3), 1);
        assert_eq!(level_of(-0.3), 0);
        assert_eq!(level_of(1.7), 1);
    }

    #[test]
    fn running_in_armour_is_loud() {
        let i = ScoreInputs { target_moving: true, target_running: true, target_equipped_weight: 40.0, in_view: false, los: false, ..base() };
        let (_, sound, sight, _) = score(&i, &ENGINE);
        // (0 + 2 * (0.5 * 40 + 12) * 1 * 1) * 1 * (0.3 * 0.64) * 1 = 64 * 0.192 = 12.288
        assert!((sound - 12.288).abs() < 1e-3, "{sound}");
        assert_eq!(sight, 0.0);
    }

    #[test]
    fn range_and_view() {
        let sit = |heading: f32, d: f32| Situation {
            detector_pos: Vec3::ZERO,
            target_pos: Vec3::new(0.0, d, 0.0),
            detector_heading: heading,
            los: true,
            ignores_events: false,
            event: None,
            projectiles: [None; 4],
        };
        // in front, 500 away: detected, in view
        let r = calculate(&sit(0.0, 500.0), &base(), &ENGINE);
        assert!(r.level > 0 && r.in_view && r.los);
        // behind (180 deg): the range shrinks to 0.75 x 2500 indoors; at 500 still in range but out of the 95 deg half cone
        let r = calculate(&sit(PI, 500.0), &base(), &ENGINE);
        assert!(!r.in_view);
        // beyond the sneak range: out of range
        assert_eq!(calculate(&sit(0.0, 2600.0), &base(), &ENGINE).level, -1000);
        // behind at 2000: 2000 > 0.75 * 2500 = 1875, no LOS test
        let r = calculate(&sit(PI, 2000.0), &base(), &ENGINE);
        assert!(!r.los);
    }

    #[test]
    fn light_levels() {
        // indoors the ambient takes min(25, 100 x sky max)
        assert_eq!(light_level(80.0, false, false, [0.1, 0.4, 0.2], &ENGINE), 55);
        assert_eq!(light_level(80.0, false, false, [0.1, 0.1, 0.2], &ENGINE), 60);
        assert_eq!(light_level(80.0, true, true, [0.0; 3], &ENGINE), 240, "night eye x3, outdoors no ambient");
        assert_eq!(light_level(150.0, true, true, [0.0; 3], &ENGINE), 300, "clamped to iLightLevelMax");
        assert_eq!(light_level(10.0, false, false, [0.5; 3], &ENGINE), 0);
    }

    #[test]
    fn luminance_falls_off_to_zero_at_the_radius() {
        let l = Light { pos: Vec3::ZERO, diffuse: [1.0, 0.8, 0.6], radius: 300.0, dimmer: 1.0, point: true };
        assert!((luminance(&l, Vec3::ZERO) - 0.8).abs() < 1e-6);
        assert!((luminance(&l, Vec3::new(150.0, 0.0, 0.0)) - 0.6).abs() < 1e-6, "1 - 0.25 = 0.75 of 0.8");
        assert_eq!(luminance(&l, Vec3::new(300.0, 0.0, 0.0)), 0.0);
        assert_eq!(luminance(&l, Vec3::new(900.0, 0.0, 0.0)), 0.0);
        let li = LightInputs { lights: vec![l], shadow_lights: vec![], directional: None, directional_reaches: false, directional_factor: 0.0, interior: true };
        assert!((light_value(false, Vec3::ZERO, &li) - 80.0).abs() < 1e-4);
    }

    #[test]
    fn lights_from_records() {
        let l = LighRecord { radius: 300, color: [255, 204, 153], flags: 0, fade: 1.0 };
        let li = light_from_record(&l, 50.0, None, Vec3::ZERO);
        assert_eq!(li.radius, 350.0);
        assert!((li.diffuse[0] - 1.0).abs() < 1e-6 && (li.diffuse[1] - 0.8).abs() < 1e-6 && li.dimmer == 1.0);
        assert_eq!(light_from_record(&l, 0.0, Some((0.5, false)), Vec3::ZERO).dimmer, 1.5);
        assert_eq!(light_from_record(&l, 0.0, Some((0.5, true)), Vec3::ZERO).dimmer, 0.0);
        let neg = light_from_record(&LighRecord { flags: 4, ..l }, -400.0, None, Vec3::ZERO);
        assert!(neg.diffuse[0] < 0.0 && neg.radius == 0.1);
    }

    /// (r893) The sun and the exterior light level by hand from the decompiled Sun::Update / Sky imagespace blend (CRIME.md 1b), on
    /// Skyrim's climate 0000015F (TNAM 33 60 96 123: sunrise 5:30-10:00, sunset 16:00-20:30).
    #[test]
    fn exterior_sky_known_values() {
        let c = ClimateTimes([33, 60, 96, 123]);
        // rise middle 7.75, set middle 18.25, +- 1 h: the sun's x is +400 at 6:75, 0 at 13:00, -400 at 19:25
        let near = |a: Vec3, b: [f32; 3]| (a.x - b[0]).abs() < 1e-4 && (a.y - b[1]).abs() < 1e-4 && (a.z - b[2]).abs() < 1e-4;
        let noon = sun_direction(13.0, &c);
        assert!(near(noon, [0.0, -25.0 / 103.077_64, -100.0 / 103.077_64]), "{noon:?}");
        let dawn = sun_direction(6.75, &c);
        assert!(near(dawn, [-400.0 / 413.067_8, -25.0 / 413.067_8, -100.0 / 413.067_8]), "{dawn:?}");
        // midnight: 4.75 h into the 11.5 h night: x = (4.75 / 11.5) x 2 - 1 = -0.173913, x 400
        let x = -0.173_913_04_f32 * 400.0;
        let n = (x * x + 625.0 + 10000.0).sqrt();
        assert!(near(sun_direction(0.0, &c), [-x / n, -25.0 / n, -100.0 / n]));
        // a weather: day ambient (100,120,140), day sunlight (255,240,200), night sunlight (5,129,228), sunlight scale 1.5 by day, 0.5 at night
        let mut colors: WeatherColors = [[[0; 4]; 4]; 17];
        colors[3][1] = [100, 120, 140, 0];
        colors[4][1] = [255, 240, 200, 0];
        colors[3][3] = [70, 104, 134, 0];
        colors[4][3] = [5, 129, 228, 0];
        let w = WeatherLight { colors, sunlight_scale: [1.0, 1.5, 1.0, 0.5] };
        let sky = exterior_sky(13.0, &c, &w, None, 1.0);
        assert_eq!(sky.factor, 1.5);
        assert!((sky.directional.diffuse[1] - 240.0 / 255.0).abs() < 1e-6 && sky.directional.dimmer == 1.0);
        let eye = Vec3::new(0.0, 0.0, 120.0);
        // sun on the player: 100 x (1.5 x avg(sunlight) + avg(ambient)) = 100 x (1.5 x 0.908497 + 0.470588) = 183
        assert_eq!(exterior_light_level(eye, &sky, true, &[], &ENGINE), 183);
        // in the shade: the ambient alone, 47
        assert_eq!(exterior_light_level(eye, &sky, false, &[], &ENGINE), 47);
        // midnight in the shade: avg(70,104,134)/255 = 0.40261 -> 40; in the moonlight: + 0.5 x avg(5,129,228)/255 = 0.236601 -> 63
        let night = exterior_sky(0.0, &c, &w, None, 1.0);
        assert_eq!(night.factor, 0.5);
        assert_eq!(exterior_light_level(eye, &night, false, &[], &ENGINE), 40);
        assert_eq!(exterior_light_level(eye, &night, true, &[], &ENGINE), 63);
        // the ray starts 4096 back along the light: above the eye
        assert!(sun_ray_origin(eye, &sky).z > 4000.0);
        // half way into a new weather (pct 0.5) from one with scale 1.0 everywhere: 0.75 + 0.5
        let last = WeatherLight { colors: [[[0; 4]; 4]; 17], sunlight_scale: [1.0; 4] };
        assert!((exterior_sky(13.0, &c, &w, Some(&last), 0.5).factor - 1.25).abs() < 1e-6);
    }

    #[test]
    fn weather_colour_times() {
        // a climate of sunrise 5:00-7:00, sunset 18:00-20:00 (bytes x 10 min)
        let c = ClimateTimes([30, 42, 108, 120]);
        // sunrise window 4.5..7: the middle 5.75
        assert_eq!(color_times(5.75, &c), (0, 1, 1.0));
        let (a, b, w) = color_times(5.0, &c);
        assert!(a == 0 && b == 3 && (w - 0.4).abs() < 1e-5, "{w}");
        assert_eq!(color_times(12.0, &c), (1, 1, 1.0));
        let (a, b, w) = color_times(20.0, &c);
        assert!(a == 2 && b == 3 && (w - 0.4).abs() < 1e-5, "{a} {b} {w}");
        assert_eq!(color_times(23.0, &c), (3, 3, 1.0));
        assert_eq!(color_times(2.0, &c), (3, 3, 1.0));
        // the ambient of a weather that is 100/120/140 at day, 40 at night, mid-blend at 5.0
        let mut wc: WeatherColors = [[[0; 4]; 4]; 17];
        wc[3][1] = [100, 120, 140, 0];
        wc[3][3] = [40, 40, 40, 0];
        wc[3][0] = [80, 80, 80, 0];
        let amb = sky_color(3, 12.0, &c, &wc, None, 1.0);
        assert!((amb[0] - 100.0 / 255.0).abs() < 1e-5);
        let amb = sky_color(3, 5.0, &c, &wc, None, 1.0);
        assert!((amb[0] - (80.0 * 0.4 + 40.0 * 0.6) / 255.0).abs() < 1e-4);
    }

    #[test]
    fn cadence() {
        let mut k = Knowledge { has_state: true, last_update: 10.0, queued_at: None };
        assert_eq!(request(&mut k, 3, 10.5), Some(true), "within 1 s at priority 3");
        assert_eq!(request(&mut k, 3, 11.5), Some(false), "stale: use it, refresh queued");
        assert_eq!(k.queued_at, Some(11.5));
        assert_eq!(request(&mut k, 3, 13.0), Some(true), "queued: the stored state");
        let mut k = Knowledge { has_state: true, last_update: 10.0, queued_at: None };
        assert_eq!(request(&mut k, 3, 12.5), None, "older than 2 s: unknown");
        let mut k = Knowledge { has_state: false, last_update: 0.0, queued_at: None };
        assert_eq!(request(&mut k, 3, 1.0), None);
    }

    #[test]
    fn hearing_a_loud_noise() {
        let sit = Situation {
            detector_pos: Vec3::ZERO,
            target_pos: Vec3::new(0.0, 4000.0, 0.0),
            detector_heading: 0.0,
            los: false,
            ignores_events: false,
            event: Some(SoundEvent { loudness: 200, pos: Vec3::new(0.0, 900.0, 0.0), visible: false }),
            projectiles: [None; 4],
        };
        let r = calculate(&sit, &base(), &ENGINE);
        assert_eq!(r.level, 0, "heard: noticed, not detected");
        assert_eq!(r.pos, Vec3::new(0.0, 900.0, 0.0));
        assert_eq!(calculate(&Situation { ignores_events: true, ..sit }, &base(), &ENGINE).level, -1000);
    }

    #[test]
    fn eye_points_and_request_los() {
        let npc = Body { pos: Vec3::new(0.0, 0.0, 0.0), scale: 1.0, bound_min_z: 0.0, bound_max_z: 128.0, sneaking: false, head_node: None, torso_node: None, character: true, is_player: false };
        assert_eq!(eye_height(&npc, DEFAULT_EYE_HEIGHT_VR), 118.0, "a character: the player's eye height x its scale");
        assert_eq!(eye_height(&Body { scale: 1.1, ..npc }, DEFAULT_EYE_HEIGHT_VR), 118.0 * 1.1);
        assert_eq!(eye_height(&Body { character: false, ..npc }, 118.0), 96.0, "0.75 x the bound height");
        assert_eq!(eye_height(&Body { sneaking: true, ..npc }, 118.0), 118.0 * 0.57);
        assert_eq!(eye_pos(&npc, EyeKind::Head, 118.0).z, 128.0 * 0.85);
        assert_eq!(eye_pos(&npc, EyeKind::Torso, 118.0).z, 64.0);
        assert_eq!(eye_pos(&npc, EyeKind::Feet, 118.0).z, 128.0 * 0.15);
        let head = Vec3::new(1.0, 2.0, 120.0);
        assert_eq!(eye_pos(&Body { head_node: Some(head), ..npc }, EyeKind::Head, 118.0), head, "the head node when loaded");
        assert_eq!(los_points(true), &[EyeKind::Torso, EyeKind::Head, EyeKind::Feet]);
        // the target 100 units ahead (+Y); the detector faces +Y (heading 0)
        let target = Body { pos: Vec3::new(0.0, 100.0, 0.0), ..npc };
        let mut tried = vec![];
        let k = request_los(&npc, 0.0, &target, true, 6.2831855, 118.0, &mut |_, to| {
            tried.push(to.z);
            if to.z == 64.0 { RayHit::Other } else { RayHit::Target }
        });
        assert_eq!(k, EyeKind::Head as u8, "the torso is blocked: the head is seen");
        assert_eq!(tried, vec![64.0, 128.0 * 0.85]);
        assert_eq!(request_los(&npc, std::f32::consts::PI, &target, false, -1.0, 118.0, &mut |_, _| RayHit::Nothing), 0, "behind: outside the 190 deg cone");
        assert_eq!(request_los(&npc, 0.0, &target, false, -1.0, 118.0, &mut |_, _| RayHit::Other), 0);
    }
}
