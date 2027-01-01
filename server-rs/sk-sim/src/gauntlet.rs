//! The ragdoll gauntlet (docs/design/ragdoll.md "Gauntlet"): a deterministic sweep of nudges, shoves, kicks, punches,
//! sweeps, grabs, drags, lifts, weapons, arrows, rolled barrels, shouts, trolls, giants and dragons against humans,
//! draugr, trolls, giants and a child-sized human, standing, walking or already down, on open floor or with a wall, a
//! table, a ledge or a doorway in the fall line. Each case runs on the server's own ragdoll path (phys.rs: the state,
//! stepped by `sim::step` on a CellWorld) and is scored by physics bands, not by eye.
//!
//! The push always travels +Y; "around the clock" turns the target instead (its yaw against the push), so the
//! surroundings are laid out once. Game data (the skeletons) is needed: without it there are no cases.

use crate::dmath;
use crate::impact::{self, strikes, Strike};
use crate::phys::{layer, membership, CellWorld, UNITS_PER_M};
use crate::ragdoll::{joint_angles, overshoot, RagdollDef, Skeletons};
use crate::ragdoll_rules::Cause;
use crate::sim::{step, NoBrain, DT};
use crate::state::{flag, Entity, Kind, State, Vec3};
use crate::world::World;
use rapier3d::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Strike(Strike),
    /// Papyrus PushActorAway(force) from a pusher 100 units away (on the floor, or `above` 3 m up)
    Push { force: f32, above: bool },
    DragArm,
    DragLeg,
    Lift,
    /// a hand on the ankle, yanked out from under him
    LegPull,
    /// a killing blow of `damage` points (melee, or `ranged`): the corpse's fall (impact::death_strike)
    Death { damage: f32, ranged: bool },
    /// a combat hit through the server's path (impact::combat_strike): hit `kind` (0 light, 1 power, 2 bash, 5 arrow),
    /// weapon `class` (combat::Class) and `weight` (lb), `blocked` by a guard
    Hit { kind: u8, class: u8, weight: f32, blocked: bool },
    /// a prop of `form` (impact::PROPS) rolled at the target at `speed` m/s from 1.2 m (the server's rigid body:
    /// gate ROLLING_PROPS, through the Toss input)
    Roll { form: u32, speed: f32 },
    /// a VR hand's grip through the Grip input (28, gate GRIP): `kind` 0 drag (2 s at 0.6 m/s), 1 lift (1 m in 1 s),
    /// 2 yank (a standing target's limb pulled at 3 m/s)
    Grip { kind: u8 },
}

impl Act {
    pub fn name(&self) -> String {
        match self {
            Act::Strike(s) => s.name.to_string(),
            Act::Push { force, above } => format!("push-{force:.0}{}", if *above { "-above" } else { "" }),
            Act::DragArm => "drag-arm".into(),
            Act::DragLeg => "drag-leg".into(),
            Act::Lift => "lift".into(),
            Act::LegPull => "leg-pull".into(),
            Act::Death { damage, ranged } => format!("death-{}{damage:.0}", if *ranged { "arrow-" } else { "" }),
            Act::Hit { kind, class, weight, blocked } => {
                let w = match (class, *weight as u32) {
                    (0, _) => "unarmed",
                    (2, _) => "dagger",
                    (4, _) => "bow",
                    (3, w) if w >= 24 => "warhammer",
                    (3, _) => "greatsword",
                    (_, w) if w >= 13 => "mace",
                    _ => "sword",
                };
                let k = ["light", "power", "bash", "power-bash", "spell", "arrow"].get(*kind as usize).copied().unwrap_or("?");
                format!("hit-{w}-{k}{}", if *blocked { "-blocked" } else { "" })
            }
            Act::Roll { form, speed } => {
                let n = match *form {
                    impact::PROP_KEG => "keg",
                    impact::PROP_BARREL => "barrel",
                    impact::PROP_CASK => "cask",
                    _ => "prop",
                };
                format!("roll-{n}-{speed:.0}")
            }
            Act::Grip { kind } => ["grip-drag", "grip-lift", "grip-yank"].get(*kind as usize).copied().unwrap_or("grip").into(),
        }
    }
    /// The strike this act is (a Strike, or a combat hit by an attacker of `attacker_kg`).
    pub fn as_strike(&self, attacker_kg: f32) -> Option<Strike> {
        match *self {
            Act::Strike(s) => Some(s),
            Act::Hit { kind, class, weight, blocked } => impact::combat_strike(kind, class, weight, false, attacker_kg, blocked),
            _ => None,
        }
    }
    fn grab(&self) -> bool {
        matches!(self, Act::DragArm | Act::DragLeg | Act::Lift)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Attacker {
    /// a human of this strength (impact::strength_of)
    Human(f32),
    Troll,
    Giant,
    Dragon,
    /// no body behind it (an arrow, a barrel, a shout): the object's own mass and speed
    Object,
}

impl Attacker {
    pub fn name(&self) -> String {
        match self {
            Attacker::Human(s) => format!("human-x{s:.1}"),
            Attacker::Troll => "troll".into(),
            Attacker::Giant => "giant".into(),
            Attacker::Dragon => "dragon".into(),
            Attacker::Object => "object".into(),
        }
    }
    /// body mass (kg; the skeletons' own, the dragon's side value) and strength
    pub fn kg_strength(&self) -> (f32, f32) {
        match *self {
            Attacker::Human(s) => (80.0, s),
            Attacker::Troll => (450.0, 1.0),
            Attacker::Giant => (510.0, 1.0),
            Attacker::Dragon => (impact::side_mass_kg("DragonRace", 4.0), 1.0),
            Attacker::Object => (0.0, 1.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Human,
    Child,
    Draugr,
    Troll,
    Giant,
    /// a human at scale 1.287 (gym/ragdoll-8's scaled stretch: not in ALL, its cases are appended at the end)
    Big,
}

impl Target {
    pub const ALL: [Target; 5] = [Target::Human, Target::Child, Target::Draugr, Target::Troll, Target::Giant];
    pub fn name(&self) -> &'static str {
        match self {
            Target::Human => "human",
            Target::Child => "child-0.7",
            Target::Draugr => "draugr",
            Target::Troll => "troll",
            Target::Giant => "giant",
            Target::Big => "human-1.287",
        }
    }
    /// the race (races.txt) and the actor's scale
    pub fn race_scale(&self) -> (u32, f32) {
        match self {
            Target::Human => (0x13746, 1.0),
            Target::Child => (0x13746, 0.7),
            Target::Draugr => (0xD53, 1.0),
            Target::Troll => (0x13205, 1.0),
            Target::Giant => (0x131F9, 1.0),
            Target::Big => (0x13746, 1.287),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stance {
    Standing,
    Walking,
    Down,
}

impl Stance {
    pub const ALL: [Stance; 3] = [Stance::Standing, Stance::Walking, Stance::Down];
    pub fn name(&self) -> &'static str {
        match self {
            Stance::Standing => "standing",
            Stance::Walking => "walking",
            Stance::Down => "down",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Open,
    Wall,
    Table,
    Ledge,
    Doorway,
}

impl Place {
    pub const ALL: [Place; 5] = [Place::Open, Place::Wall, Place::Table, Place::Ledge, Place::Doorway];
    pub fn name(&self) -> &'static str {
        match self {
            Place::Open => "open",
            Place::Wall => "wall",
            Place::Table => "table",
            Place::Ledge => "ledge",
            Place::Doorway => "doorway",
        }
    }
    /// the boxes (centre, half extents; metres) besides the floor, along the push (+Y)
    pub fn boxes(&self) -> Vec<([f32; 3], [f32; 3])> {
        match self {
            Place::Open | Place::Ledge => vec![],
            Place::Wall => vec![([0.0, 1.3, 1.5], [4.0, 0.15, 1.5])],
            Place::Table => vec![([0.0, 1.4, 0.375], [0.9, 0.4, 0.375])],
            Place::Doorway => vec![([-2.55, 1.6, 1.5], [2.0, 0.15, 1.5]), ([2.55, 1.6, 1.5], [2.0, 0.15, 1.5])],
        }
    }
    /// the floor's height (metres) under (x, y)
    pub fn floor_at(&self, y: f32) -> f32 {
        if *self == Place::Ledge && y > LEDGE_Y {
            -LEDGE_DROP
        } else {
            0.0
        }
    }
    fn identity(&self) -> u64 {
        0x6A47_7000_0000_0000 + *self as u64
    }
    pub fn world(&self) -> CellWorld {
        let groups = InteractionGroups::new(membership(layer::STATIC), Group::ALL, InteractionTestMode::And);
        let mut cols = vec![];
        if *self == Place::Ledge {
            // the floor ends LEDGE_Y ahead; a lower floor LEDGE_DROP down beyond
            cols.push(ColliderBuilder::cuboid(50.0, 25.0, 1.0).translation(rapier3d::math::Vector::new(0.0, LEDGE_Y - 25.0, -1.0)).collision_groups(groups).friction(0.7).build());
            cols.push(ColliderBuilder::cuboid(50.0, 25.0, 1.0).translation(rapier3d::math::Vector::new(0.0, LEDGE_Y + 25.0, -1.0 - LEDGE_DROP)).collision_groups(groups).friction(0.7).build());
        } else {
            cols.push(crate::phys::floor_collider());
        }
        for (c, h) in self.boxes() {
            cols.push(ColliderBuilder::cuboid(h[0], h[1], h[2]).translation(rapier3d::math::Vector::new(c[0], c[1], c[2])).collision_groups(groups).friction(0.6).build());
        }
        CellWorld::from_colliders(self.identity(), cols, 0)
    }
}

pub const LEDGE_Y: f32 = 1.2;
/// the table's top over the floor (Place::Table's box) and a walking target's speed (m, m/s)
pub const TABLE_TOP_M: f32 = 0.75;
/// the table's near edge ahead of the target (Place::Table's box: centre 1.4 m, half depth 0.4 m)
pub const TABLE_NEAR_M: f32 = 1.0;
pub const WALK_MS: f32 = 1.3;
pub const LEDGE_DROP: f32 = 1.0;

/// One gauntlet case.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Case {
    pub id: u32,
    pub act: Act,
    pub attacker: Attacker,
    /// the struck (or grabbed) body: a key in the skeleton's body names ("Head", "Spine2", "Pelvis", "L UpperArm", ...)
    pub contact: &'static str,
    /// the target's facing against the push (degrees: 0 pushed in the back, 180 in the face)
    pub facing: u16,
    pub target: Target,
    pub stance: Stance,
    pub place: Place,
}

impl Case {
    pub fn label(&self) -> String {
        format!("#{} {} by {} at {} facing {} on {} {} {}", self.id, self.act.name(), self.attacker.name(), self.contact, self.facing, self.target.name(), self.stance.name(), self.place.name())
    }
}

const FACINGS: [u16; 8] = [0, 45, 90, 135, 180, 225, 270, 315];

/// Every case, in a fixed order (the id is the index).
pub fn cases() -> Vec<Case> {
    use Attacker::*;
    let strengths = [Human(0.6), Human(1.0), Human(1.8)];
    let mut acts: Vec<(Act, Vec<Attacker>, Vec<&'static str>)> = vec![
        (Act::Strike(strikes::NUDGE), strengths.to_vec(), vec!["Spine2"]),
        (Act::Strike(strikes::SHOVE), strengths.to_vec(), vec!["Spine2", "Spine1"]),
        (Act::Strike(strikes::KICK), strengths.to_vec(), vec!["Spine1", "Pelvis", "R Thigh"]),
        (Act::Strike(strikes::PUNCH), strengths.to_vec(), vec!["Head", "Spine2"]),
        (Act::Strike(strikes::BODY_BLOW), strengths.to_vec(), vec!["Spine1"]),
        (Act::Strike(strikes::LEG_SWEEP), strengths.to_vec(), vec!["L Calf", "R Calf"]),
        (Act::Strike(strikes::SWORD), strengths.to_vec(), vec!["Head", "Spine2", "L UpperArm", "R Thigh"]),
        (Act::Strike(strikes::MACE), strengths.to_vec(), vec!["Head", "Spine2", "Pelvis"]),
        (Act::Strike(strikes::WARHAMMER), strengths.to_vec(), vec!["Spine2", "Pelvis"]),
        (Act::Strike(strikes::SHIELD_BASH), strengths.to_vec(), vec!["Spine2"]),
        (Act::Strike(strikes::ARROW), vec![Object], vec!["Head", "Spine2", "Pelvis", "L UpperArm", "R Thigh", "L Calf"]),
        (Act::Strike(strikes::BARREL), vec![Object], vec!["L Calf", "R Thigh"]),
        (Act::Strike(strikes::TROLL_SWIPE), vec![Troll], vec!["Spine2", "Head"]),
        (Act::Strike(strikes::GIANT_CLUB), vec![Giant], vec!["Spine2", "Pelvis"]),
        (Act::Strike(strikes::DRAGON_TAIL), vec![Dragon], vec!["Spine1", "L Calf"]),
        (Act::Strike(strikes::DRAGON_BITE), vec![Dragon], vec!["Spine2"]),
        (Act::Push { force: 5.0, above: false }, vec![Object], vec!["-"]),
        (Act::Push { force: 15.0, above: false }, vec![Object], vec!["-"]),
        (Act::Push { force: 15.0, above: true }, vec![Object], vec!["-"]),
        (Act::LegPull, strengths.to_vec(), vec!["L Calf"]),
        (Act::DragArm, strengths.to_vec(), vec!["R Hand", "L Forearm"]),
        (Act::DragLeg, strengths.to_vec(), vec!["L Calf"]),
        (Act::Lift, strengths.to_vec(), vec!["Spine2"]),
    ];
    let mut out = vec![];
    for (act, attackers, contacts) in acts.drain(..) {
        for attacker in &attackers {
            for contact in &contacts {
                for (ti, target) in Target::ALL.iter().enumerate() {
                    for (fi, &facing) in FACINGS.iter().enumerate() {
                        // stance and place turn with the facing and the target so every pairing is met
                        let stance = if act.grab() { Stance::Down } else { Stance::ALL[(fi + ti) % 3] };
                        let place = Place::ALL[(fi + 2 * ti) % 5];
                        out.push(Case { id: out.len() as u32, act, attacker: *attacker, contact, facing, target: *target, stance, place });
                    }
                }
            }
        }
    }
    // appended after the first 3840 (their ids stay put: the in-game scenes name them): killing blows, and a scaled human
    let deaths = [Act::Death { damage: 15.0, ranged: false }, Act::Death { damage: 40.0, ranged: false }, Act::Death { damage: 150.0, ranged: false }, Act::Death { damage: 20.0, ranged: true }];
    for act in deaths {
        for (ti, target) in [Target::Human, Target::Big, Target::Draugr, Target::Troll].iter().enumerate() {
            for (fi, &facing) in FACINGS.iter().enumerate() {
                let stance = [Stance::Standing, Stance::Walking][(fi + ti) % 2];
                let place = Place::ALL[(fi + 2 * ti) % 5];
                out.push(Case { id: out.len() as u32, act, attacker: Object, contact: "Spine2", facing, target: *target, stance, place });
            }
        }
    }
    let big: [(Act, Attacker, &'static str); 6] = [
        (Act::Strike(strikes::SHOVE), Human(1.8), "Spine2"),
        (Act::Strike(strikes::KICK), Human(1.0), "R Thigh"),
        (Act::Strike(strikes::WARHAMMER), Human(1.8), "Spine2"),
        (Act::Strike(strikes::GIANT_CLUB), Giant, "Spine2"),
        (Act::Push { force: 5.0, above: false }, Object, "-"),
        (Act::LegPull, Human(1.0), "L Calf"),
    ];
    for (act, attacker, contact) in big {
        for (fi, &facing) in FACINGS.iter().enumerate() {
            out.push(Case { id: out.len() as u32, act, attacker, contact, facing, target: Target::Big, stance: Stance::ALL[fi % 3], place: Place::ALL[fi % 5] });
        }
    }
    round4(&mut out);
    out
}

/// Round 4's cases (ids 4016 on; ragdoll.md "Gauntlet round 4"): combat hits by weapon, power and guard through the
/// server's own path; smacks and pushes from every height and angle; thrown objects of different masses; props
/// rolled as rigid bodies; grips through the Grip input. Every target, around the clock, every surrounding.
fn round4(out: &mut Vec<Case>) {
    use Attacker::*;
    let add = |out: &mut Vec<Case>, act: Act, attackers: &[Attacker], contacts: &[&'static str], facings: &[u16], stances: &[Stance]| {
        for attacker in attackers {
            for contact in contacts {
                for (ti, target) in Target::ALL.iter().enumerate() {
                    for (fi, &facing) in facings.iter().enumerate() {
                        let stance = stances[(fi + ti) % stances.len()];
                        let place = Place::ALL[(fi + 2 * ti) % 5];
                        out.push(Case { id: out.len() as u32, act, attacker: *attacker, contact, facing, target: *target, stance, place });
                    }
                }
            }
        }
    };
    let men = [Human(1.0), Human(1.8)];
    // weapons by type, light and power, open and blocked: (class, weight lb)
    let weapons: [(u8, f32); 6] = [(2, 2.5), (1, 9.0), (1, 13.0), (1, 16.0), (3, 18.0), (3, 26.0)];
    for (class, weight) in weapons {
        for kind in [0u8, 1] {
            for blocked in [false, true] {
                add(out, Act::Hit { kind, class, weight, blocked }, &men, &["Spine2", "Head"], &FACINGS, &Stance::ALL);
            }
        }
    }
    add(out, Act::Hit { kind: 2, class: 1, weight: 9.0, blocked: false }, &men, &["Spine2"], &FACINGS, &Stance::ALL);
    add(out, Act::Hit { kind: 5, class: 4, weight: 0.0, blocked: false }, &[Human(1.0)], &["Head", "Spine2", "Pelvis", "L Calf"], &FACINGS, &Stance::ALL);
    add(out, Act::Hit { kind: 0, class: 0, weight: 0.0, blocked: false }, &[Troll, Giant], &["Spine2", "Head"], &FACINGS, &Stance::ALL);
    add(out, Act::Hit { kind: 1, class: 0, weight: 0.0, blocked: true }, &[Troll], &["Spine2"], &FACINGS, &Stance::ALL);
    // a smack to the face; pushes at every height and from above and below
    let strengths = [Human(0.6), Human(1.0), Human(1.8)];
    add(out, Act::Strike(strikes::SLAP), &strengths, &["Head"], &FACINGS, &Stance::ALL);
    add(out, Act::Strike(strikes::SHOVE), &strengths, &["Head", "Pelvis", "R Thigh", "L UpperArm"], &FACINGS, &Stance::ALL);
    add(out, Act::Strike(strikes::SHOVE_DOWN), &strengths, &["Spine2"], &FACINGS, &Stance::ALL);
    add(out, Act::Strike(strikes::SHOVE_UP), &strengths, &["Spine2"], &FACINGS, &Stance::ALL);
    // thrown objects of different masses
    for s in [strikes::MUG, strikes::BUCKET, strikes::ROCK, strikes::CHAIR] {
        add(out, Act::Strike(s), &[Object], &["Head", "Spine2"], &FACINGS, &Stance::ALL);
    }
    // props rolled as rigid bodies (the target standing or walking: a body on the floor is rolled over, not struck)
    for form in [impact::PROP_KEG, impact::PROP_BARREL, impact::PROP_CASK] {
        for speed in [1.0f32, 2.0, 4.0, 6.0] {
            add(out, Act::Roll { form, speed }, &[Object], &["-"], &FACINGS, &[Stance::Standing, Stance::Walking]);
        }
    }
    // grips: drags by an arm and a leg, a lift, a leg yanked from under a standing target
    let four = [0u16, 90, 180, 270];
    add(out, Act::Grip { kind: 0 }, &strengths, &["R Hand", "L Calf"], &four, &[Stance::Down]);
    add(out, Act::Grip { kind: 1 }, &strengths, &["Spine2"], &four, &[Stance::Down]);
    add(out, Act::Grip { kind: 2 }, &strengths, &["L Calf"], &four, &[Stance::Standing]);
}

/// What a case did and how it scored.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub label: String,
    pub knocked: bool,
    pub supported: bool,
    /// the model's impulse (N s) and the centre of mass's velocity change (m/s, horizontal and up)
    pub impulse: f32,
    pub dv_h: f32,
    pub dv_up: f32,
    /// launch elevation of the centre of mass's velocity just after (degrees)
    pub launch_deg: f32,
    /// the centre of mass's highest rise over its start (m)
    pub peak_rise: f32,
    /// horizontal travel of the centre of mass (m), and along the push (+Y)
    pub travel: f32,
    pub along: f32,
    /// seconds from the push to the get-up (the still test) or the end
    pub down_secs: f32,
    pub energy_gain_j: f32,
    /// the centre of mass's height over the floor at the push (m): a body this tall topples this far
    pub com_height: f32,
    pub penetration_m: f32,
    pub stretch_m: f32,
    pub over_final_deg: f32,
    pub over_peak_deg: f32,
    pub head_accel: f32,
    /// Realism (ragdoll.md "Blend and sync, round 4"; a standing or walking man knocked down, first 1.5 s): the largest
    /// one-tick move of any body (m: a teleport reads here, a throw at 10 m/s is 0.17), the first time the head's centre is
    /// under 35 % of its start height over the floor (s: "flat in one frame"), the highest foot over the pelvis (m: legs
    /// flung up), and the knees' largest bend while the head is still over half its height (deg: a plank keeps them straight)
    pub max_step_m: f32,
    pub flat_secs: f32,
    pub feet_over_pelvis_m: f32,
    pub knee_bend_deg: f32,
    /// (round 7, the plank) how long a foot is 0.2 m over the pelvis in the first 1.5 s (s: legs flung up), and the body's
    /// largest fold at the hips while the head is over half its height (deg: the angle between the line from the calves'
    /// mean to the pelvis and the line from the pelvis to the head; a plank keeps it near 0)
    pub feet_up_secs: f32,
    pub fold_deg: f32,
    /// the joints (moving body's name) behind the worst limit overshoot and the worst stretch
    pub over_joint: String,
    pub stretch_joint: String,
    pub finite: bool,
    pub settled: bool,
    pub hash: u64,
    /// (round 15, ragdoll.md "Blend and sync, round 15") the centre of mass's largest upward speed after the push (m/s, mass-weighted
    /// body velocities): a level push must not launch him up
    pub peak_up_v: f32,
    /// (round 17, ragdoll.md "Blend and sync, round 17") how far the feet's and the hands' level spread grows over its start in the
    /// first 0.35 s (m): the reviewer's "arms locked straight out, legs in a side split" at a corpse's start
    pub splay_m: f32,
    pub arms_out_m: f32,
    /// (round 18, ragdoll.md "Blend and sync, round 18") the entry's "pop" and "feet off the floor": once the pelvis has come down
    /// within REBOUND_FROM_M of the floor, how far it rises again over the lowest it reached (m: a body landing on its seat does not
    /// bounce), and how far a foot rises over its own start height over the floor (m: a man sitting back does not fling his feet up),
    /// both in the first 2 s
    pub rebound_m: f32,
    pub feet_rise_m: f32,
    /// (round 15) at the get-up, the bodies' largest distance from the get-up clip's frame 0 laid as every game's engine lays it
    /// (phys.rs getup_frame0, m): the snap each screen sees when the clip takes over. -1: no get-up in the run
    pub getup_snap_m: f32,
    /// (round 35, active::lying_life) a knocked-down man lying, from active::LIFE_FROM_S after the blow until the lay-in begins: the
    /// most a knee (the calf's origin), a hand and the head moved from where they lay at its start, measured from the pelvis (m),
    /// and the window's length (s; 0: no window). The lying statue's measure: all three near 0 is a statue.
    pub lying_knee_m: f32,
    pub lying_hand_m: f32,
    pub lying_head_m: f32,
    pub lying_s: f32,
    /// (round 35) the centre's level travel when he first lay (the lying window's start; the run's travel when he never lay): the
    /// blow's throw, before the lying layer's knee, arm and roll move his centre on the floor
    pub travel_landed: f32,
    /// (round 35) through the fall (the first 1.0 s while his head is over half its standing height): the hands' widest spread (m)
    /// and the arms' asymmetry at that moment (the two hands' heights apart, m): a T is wide and level
    pub hand_spread_m: f32,
    pub hand_level_m: f32,
    /// (round 36) the reviewer's T ("both arms rise to shoulder height at once, then he tips"): through the same window, the time (s)
    /// both hands are at once no lower than 0.1 m under their own shoulders
    pub arms_up_s: f32,
    /// (round 23, ragdoll.md "Active reactions") a human knocked down, the first 2.5 s: when a hand first comes within 0.12 m of the
    /// floor and when the head or the upper trunk first comes within 0.22 m (s from the blow; -1: never), the head's downward speed
    /// then (m/s), and how far a foot travels level from its start while the head is still over half its height (m: a step)
    pub hand_floor_s: f32,
    pub trunk_floor_s: f32,
    pub head_impact_v: f32,
    pub step_m: f32,
    /// (round 31, ragdoll.md "Round 31") the knock-down's first half second: when the line from the pelvis to the head first leans
    /// 45 deg and 80 deg from upright (s from the blow; 0: never in the first 2.5 s), and its lean at 0.2 s (deg): "horizontal within
    /// 0.2 s, no step first" reads here
    pub tilt45_s: f32,
    pub tilt80_s: f32,
    pub tilt_at_02_deg: f32,
    /// the failed checks, each with by how much
    pub fails: Vec<String>,
    /// the worst normalised violation (0: clean)
    pub badness: f32,
}

fn find_body(def: &RagdollDef, key: &str) -> Option<usize> {
    if key == "-" {
        return None;
    }
    def.bodies.iter().position(|b| b.name.contains(&format!("{key} ")) || b.name.contains(&format!("{key} [")) || b.name.ends_with(key)).or_else(|| def.bodies.iter().position(|b| b.name.contains(key)))
}

fn is_leg(def: &RagdollDef, b: Option<usize>) -> bool {
    b.is_some_and(|b| ["Thigh", "Calf", "Foot"].iter().any(|k| def.bodies[b].name.contains(k)))
}

fn energy(def: &RagdollDef, bones: &[crate::state::Bone], floor: f32) -> f64 {
    let g = (crate::phys::GRAVITY / UNITS_PER_M) as f64;
    let cs = impact::body_coms(def, bones);
    let mut e = 0.0;
    for ((d, b), c) in def.bodies.iter().zip(bones).zip(&cs) {
        let v2 = b.vel.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>();
        // rotational: the body's principal inertia (as built), its angular velocity in that frame
        let q = rot_mul([b.rot[0] as f64, b.rot[1] as f64, b.rot[2] as f64, b.rot[3] as f64], d.inertia_frame);
        let wl = rot_inv(q, [b.angvel[0] as f64, b.angvel[1] as f64, b.angvel[2] as f64]);
        let er = 0.5 * (d.inertia[0] * wl[0] * wl[0] + d.inertia[1] * wl[1] * wl[1] + d.inertia[2] * wl[2] * wl[2]);
        e += 0.5 * d.mass * v2 + er + d.mass * g * (c[2] - floor as f64);
    }
    e
}

fn rot_mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let (x1, y1, z1, w1) = (a[0], a[1], a[2], a[3]);
    let (x2, y2, z2, w2) = (b[0], b[1], b[2], b[3]);
    [w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2, w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2, w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2, w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2]
}

fn rot_inv(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let c = [-q[0], -q[1], -q[2], q[3]];
    let p = rot_mul(rot_mul(c, [v[0], v[1], v[2], 0.0]), q);
    [p[0], p[1], p[2]]
}

/// Pass bands (docs/design/ragdoll.md "Gauntlet": each from physics or the model's table).
pub mod band {
    /// a level push's launch: the centre of mass leaves no more than this above the strike's own elevation (degrees)
    pub const LAUNCH_DEG: f32 = 12.0;
    /// a level push's rise of the centre of mass (m): a body tipping over may lift a little, never a hop
    pub const RISE_LEVEL_M: f32 = 0.15;
    /// energy may not grow after the impulse by more than this (J) plus 2 %
    pub const ENERGY_J: f32 = 5.0;
    /// a body's centre of mass may be this far under the floor or inside furniture (m): its shape is through it
    pub const PENETRATION_M: f32 = 0.03;
    /// a joint's pivots may part this far at worst (m): a limb never stretches
    pub const STRETCH_M: f32 = 0.05;
    /// joint limits: past them at rest, at worst (degrees)
    pub const OVER_FINAL_DEG: f32 = 10.0;
    pub const OVER_PEAK_DEG: f32 = 35.0;
    /// the head's deceleration after the push (m/s^2: 100 g; a fall on a floor stays well under)
    pub const HEAD_ACCEL: f32 = 1000.0;
    /// a knocked-down body is still (the get-up) within this (s)
    pub const DOWN_SECS: f32 = 8.0;
    /// Realism guards (ragdoll.md "Blend and sync, round 4"; a man up when struck, knocked down; the first 1.5 s): set at
    /// the round-4 baseline's worst (every 7th case: 0.63 m, 0.28 s, 1.14 m) so they cannot get worse while the fixes land;
    /// tighten as they do. A body moves at most MAX_STEP_M in one tick (38 m/s: the engine's PushActorAway 15 on a child),
    /// the head is not under 35 % of its height sooner than FLAT_MIN_S, no foot rises over the pelvis by more than
    /// FEET_OVER_PELVIS_M
    pub const MAX_STEP_M: f32 = 0.65;
    pub const FLAT_MIN_S: f32 = 0.25;
    pub const FEET_OVER_PELVIS_M: f32 = 1.25;
    /// The plank guards (blend and sync round 7, ragdoll.md "The plank"): a human (the character skeleton: a man, a child,
    /// the scaled man) struck or pushed off his feet bends his knees at least KNEE_MIN_DEG (a straight leg reads 9-14 deg
    /// on this measure: thigh, calf and foot centres) and folds at the hips at least FOLD_MIN_DEG while his head is still
    /// over half its height; off a table, a wall or a ledge (no ricochet, no drop) his centre rises at most APEX_M and a
    /// foot is 0.2 m over his pelvis at most FEET_UP_S of the first 1.5 s
    pub const KNEE_MIN_DEG: f32 = 15.0;
    pub const FOLD_MIN_DEG: f32 = 10.0;
    pub const APEX_M: f32 = 0.4;
    pub const FEET_UP_S: f32 = 1.0;
    /// (round 18) the entry's rebound and feet-up, a human knocked down in the open (Outcome::rebound_m, feet_rise_m): the bar a seat
    /// landing should meet (a few centimetres of flesh given back, REBOUND_M) and a man folding down or toppling back (his feet no higher
    /// than about his shin over the floor, FEET_RISE_M); measured from the pelvis's first time within REBOUND_FROM_M of the floor. Not
    /// yet met: tests/ragdoll_round18.rs holds the distribution at round 18's baseline so it cannot get worse (ragdoll.md round 18)
    pub const REBOUND_M: f32 = 0.06;
    pub const REBOUND_FROM_M: f32 = 0.35;
    pub const FEET_RISE_M: f32 = 0.40;
}

/// What a case does to its target at the moment of contact.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Push {
    /// a standing target the blow does not unbalance: a stagger (impact::rock; the in-game scenes send `j` as the
    /// server's Strike, which the sim turns into the Rock event and the recovery step). `j` zero: no blow at all
    StaysUp { j: Vec3, body: Option<u8>, local: f32, impulse: f32, dv_h: f32, dv_up: f32 },
    /// a strike (ragdoll::op::Strike, Cause::Impact)
    Strike { j: Vec3, body: Option<u8>, local: f32, impulse: f32, dv_h: f32, dv_up: f32 },
    /// PushActorAway from `from` (game units, relative to the target's feet)
    Knock { from: Vec3, magnitude: f32 },
    /// a grab (held and pulled each tick: the gauntlet's harness only)
    Grab,
    /// a killing blow: the corpse's fall (Cause::Death; `dir` the blow's travel, game units' axes)
    Death { dir: Vec3, damage: f32, ranged: bool },
}

/// Turn `v` (the push's frame: +Y along the push) to travel at `bearing` (radians, Skyrim's heading: 0 north, clockwise).
pub fn turned(v: Vec3, bearing: f32) -> Vec3 {
    if bearing == 0.0 {
        return v;
    }
    let (sb, cb) = (dmath::sin(bearing), dmath::cos(bearing));
    Vec3::new(v.y * sb + v.x * cb, v.y * cb - v.x * sb, v.z)
}

/// The push of `case` on a target of ragdoll `def` posed as `bones` (`lying`: already down), travelling at `bearing`, the target facing
/// the case's facing against it.
pub fn push_of(case: &Case, def: &RagdollDef, bones: &[crate::state::Bone], lying: bool, bearing: f32) -> Push {
    push_facing(case, def, bones, lying, bearing, (case.facing as f32).to_radians() + bearing)
}

/// Round 40 (docs/design/ragdoll.md "Round 40"): `push_of` for a target whose heading is `yaw` (Skyrim's: 0 north, clockwise), the
/// one strike_actor judges the blow with. The server's `--sim-strike` with a bearing of its own (the review scenes' cameras ring one
/// fall line) judged the balance as if he faced the case's way against it: the entry scene's warhammer 2320 at bearing 180 on a man
/// facing north (from the front) was forecast "stays up" as from behind, and the sim, judging his real heading, had him try and
/// fall 0.44 s after the blow (the caption said he kept his feet).
pub fn push_facing(case: &Case, def: &RagdollDef, bones: &[crate::state::Bone], lying: bool, bearing: f32, yaw: f32) -> Push {
    let body = find_body(def, case.contact);
    let target_kg: f32 = def.bodies.iter().map(|b| b.mass as f32).sum();
    let (akg, strength) = case.attacker.kg_strength();
    let strike = |j: Vec3, local: f32, impulse: f32| {
        // (the sim caps the blow's upward part: impact::launch_capped; the response read here is the one applied)
        let jc = impact::launch_capped([j.x as f64, j.y as f64, j.z as f64], target_kg as f64);
        let r = impact::response(def, bones, body, jc);
        (r, Push::Strike { j, body: body.map(|b| b as u8), local, impulse, dv_h: r.com_horizontal(), dv_up: r.dv_com[2] })
    };
    match case.act {
        Act::Strike(_) | Act::Hit { .. } => {
            let Some(s) = case.act.as_strike(akg) else { return Push::StaysUp { j: Vec3::new(0.0, 0.0, 0.0), body: None, local: 0.0, impulse: 0.0, dv_h: 0.0, dv_up: 0.0 } };
            let j = impact::strike_impulse(&s, akg, strength, target_kg);
            let jv = turned(impact::strike_dir(&s, 0.0), bearing).scale(j);
            let (r, p) = strike(jv, s.local, j);
            // (round 23: the capture point, active::knocks_down; the case's facing is its yaw against a push along +Y)
            if lying || crate::active::knocks_down(def, bones, &r, is_leg(def, body), yaw, case.target.race_scale().1) {
                p
            } else {
                Push::StaysUp { j: jv, body: body.map(|b| b as u8), local: s.local, impulse: j, dv_h: r.com_horizontal(), dv_up: r.dv_com[2] }
            }
        }
        Act::Push { force, above } => Push::Knock { from: turned(Vec3::new(0.0, -100.0, if above { 3.0 * UNITS_PER_M } else { 0.0 }), bearing), magnitude: force },
        Act::LegPull => {
            // the grip's pull for a quarter second, along the push and 20 degrees up (the foot comes off the floor)
            let j = impact::GRIP_N * strength * 0.25;
            let (c, sn) = (dmath::cos(20f32.to_radians()), dmath::sin(20f32.to_radians()));
            strike(turned(Vec3::new(0.0, c * j, sn * j), bearing), 0.7, j).1
        }
        Act::DragArm | Act::DragLeg | Act::Lift | Act::Grip { .. } | Act::Roll { .. } => Push::Grab,
        Act::Death { damage, ranged } => Push::Death { dir: turned(Vec3::new(0.0, 1.0, 0.0), bearing), damage, ranged },
    }
}

/// Run one case. `skeletons` must hold the target's skeleton (the installed set).
pub fn run(case: &Case, skeletons: &std::sync::Arc<Skeletons>) -> Outcome {
    if matches!(case.act, Act::Roll { .. } | Act::Grip { .. }) {
        return crate::gauntlet::inputs::run(case, skeletons);
    }
    let mut o = Outcome { label: case.label(), finite: true, supported: true, getup_snap_m: -1.0, hand_floor_s: -1.0, trunk_floor_s: -1.0, ..Default::default() };
    let mut w = case.place.world().with_skeletons(skeletons.clone());
    let (race, scale) = case.target.race_scale();
    let mut st = State::new(case.id as u64 + 1);
    let yaw = (case.facing as f32).to_radians();
    let mut e = Entity::new(1, Kind::Npc, 0x13486, Vec3::ZERO, yaw);
    e.set(flag::GROUNDED, true);
    if case.stance == Stance::Walking {
        // walking 1.3 m/s the way it faces (Skyrim's heading: 0 north (+Y), clockwise)
        e.vel = Vec3::new(dmath::sin(yaw), dmath::cos(yaw), 0.0).scale(WALK_MS * UNITS_PER_M);
    }
    st.insert(e);
    st.ext.races.0.insert(1, race);
    if scale != 1.0 {
        st.ext.races.set_scale(1, scale);
    }
    let skel = skeletons.for_race(crate::races::Races::installed().races.get(&race).map(|r| r.skel.as_str()));
    let Some(sk) = skeletons.get(skel) else {
        o.supported = false;
        o.fails.push("no skeleton".into());
        return o;
    };
    let def = sk.def_at(scale).into_owned();
    let mut ev = vec![];
    if case.stance == Stance::Down {
        // down already: a small push and lying still (the get-up's frozen pose), then struck again
        w.start_ragdoll(&mut st, 1, &Cause::Impact { j: Vec3::new(0.0, 40.0, 0.0), body: None, local: 0.0 });
        for _ in 0..(6.0 / DT) as usize {
            step(&mut st, &mut w, &mut NoBrain, &[], &mut ev);
            if st.ext.ragdolls.get(&1).is_some_and(|r| r.getup_until > 0) {
                break;
            }
        }
    }
    let body = find_body(&def, case.contact);
    let target_kg: f32 = def.bodies.iter().map(|b| b.mass as f32).sum();
    let strength = case.attacker.kg_strength().1;
    // the push this case makes: a cause (or none: stays up)
    let lying = st.ext.ragdolls.contains_key(&1);
    let bones_now = if lying { st.ext.ragdolls[&1].bones.clone() } else { sk.start_bones(&def, scale, st.entities[&1].pos, -yaw, st.entities[&1].vel, w.impact_model, w.impact_model) };
    let cause = match push_of(case, &def, &bones_now, lying, 0.0) {
        Push::StaysUp { impulse, dv_h, dv_up, .. } => {
            o.impulse = impulse;
            o.dv_h = dv_h;
            o.dv_up = dv_up;
            // the stagger's recovery step (impact::rock): its travel
            o.travel = impact::rock(&impact::Response { dv_com: [dv_h, 0.0, dv_up], ..Default::default() }).step;
            o.along = o.travel;
            None
        }
        Push::Strike { j, body, local, impulse, dv_h, dv_up } => {
            o.impulse = impulse;
            o.dv_h = dv_h;
            o.dv_up = dv_up;
            Some(Cause::Impact { j, body, local })
        }
        Push::Knock { from, magnitude } => {
            o.impulse = impact::PUSH_REF_KG * magnitude;
            Some(Cause::Knock { from: st.entities[&1].pos.add(from), magnitude })
        }
        Push::Grab => Some(Cause::Impact { j: Vec3::ZERO, body: None, local: 0.0 }),
        Push::Death { dir, damage, ranged } => {
            // the blow lands on the case's body (its centre, game units), travelling `dir`
            let c = body.and_then(|b| impact::body_coms(&def, &bones_now).get(b).copied()).unwrap_or([0.0, 0.0, 1.0]);
            let hit_pos = Vec3::new((c[0] * UNITS_PER_M as f64) as f32, (c[1] * UNITS_PER_M as f64) as f32, (c[2] * UNITS_PER_M as f64) as f32);
            Some(Cause::Death { hit_pos, hit_dir: dir.scale(UNITS_PER_M), damage, mult: 1.0, ranged, attacker: true })
        }
    };
    let Some(cause) = cause else {
        // stays up: nothing moved in the sim (a stagger, not modelled); the model's numbers are the outcome
        o.settled = true;
        o.hash = st.hash();
        score(case, &mut o);
        return o;
    };
    if !w.start_ragdoll(&mut st, 1, &cause) {
        o.supported = false;
        o.fails.push("the sim refused the knock-down (race gate)".into());
        return o;
    }
    o.knocked = true;
    let m0 = impact::mass(&def, &st.ext.ragdolls[&1].bones);
    let v0 = {
        let b = &st.ext.ragdolls[&1].bones;
        let mut v = [0.0f64; 3];
        for (d, b) in def.bodies.iter().zip(b) {
            for k in 0..3 {
                v[k] += d.mass * b.vel[k] as f64;
            }
        }
        v.map(|x| x / m0.kg)
    };
    // (a strike's and a leg pull's dv are the model's rigid response, set above: not the centre's speed after, which
    // holds a walking target's own 1.3 m/s, so a stronger pull against his walk read as a smaller dv)
    if !matches!(case.act, Act::Strike(_) | Act::Hit { .. } | Act::LegPull) {
        o.dv_h = (v0[0] * v0[0] + v0[1] * v0[1]).sqrt() as f32;
        o.dv_up = v0[2] as f32;
    }
    let vh = (v0[0] * v0[0] + v0[1] * v0[1]).sqrt();
    o.launch_deg = if vh + v0[2].abs() > 0.05 { dmath::atan2(v0[2] as f32, vh as f32).to_degrees() } else { 0.0 };
    let start = m0.com;
    let floor0 = case.place.floor_at(start[1] as f32);
    o.com_height = (start[2] as f32 - floor0).max(0.0);
    let mut e_ref = energy(&def, &st.ext.ragdolls[&1].bones, floor0);
    let head = def.bodies.iter().position(|b| b.name.contains("Head"));
    let mut prev_head: Option<[f32; 3]> = None;
    // (realism: each leg's thigh, calf and foot bodies; the head's centre's start height over the floor)
    let find_side = |side: &str, part: &str| def.bodies.iter().position(|b| b.name.contains(side) && b.name.contains(part));
    let legs: Vec<(usize, usize, usize)> = [" L ", " R "].iter().filter_map(|s| Some((find_side(s, "Thigh")?, find_side(s, "Calf")?, find_side(s, "Foot")?))).collect();
    let head0 = head.map(|h| (impact::body_coms(&def, &st.ext.ragdolls[&1].bones)[h][2] - floor0 as f64) as f32);
    let mut prev_pos: Option<Vec<[f64; 3]>> = None;
    // (round 17, the kill's start: the feet's and the hands' level spread at the start, Outcome::splay_m)
    let hands: Vec<usize> = [" L ", " R "].iter().filter_map(|s| find_side(s, "Hand")).collect();
    let spread = |cs: &[[f64; 3]], a: usize, b: usize| {
        let (dx, dy) = ((cs[a][0] - cs[b][0]) as f32, (cs[a][1] - cs[b][1]) as f32);
        dmath::sqrt(dx * dx + dy * dy)
    };
    let mut spread0: Option<(f32, f32)> = None;
    // (round 18: the pelvis's lowest over the floor since it came down, and the feet's start heights over the floor)
    let mut pel_low: Option<f32> = None;
    let mut feet0: Option<Vec<f32>> = None;
    let mut foot0: Option<Vec<[f64; 2]>> = None;
    let grab_ticks = if case.act.grab() { (2.5 / DT) as usize } else { 0 };
    // (round 35) the lying window's rig and its first positions
    let stand0 = sk.start_bones(&def, scale, Vec3::ZERO, 0.0, Vec3::ZERO, true, true);
    let lying_rig = crate::active::Rig::new(&def, &stand0);
    let stand_span = stand0.iter().map(|b| b.pos[2]).fold(f32::NEG_INFINITY, f32::max) - stand0.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
    let mut lying0: Option<Vec<[f32; 3]>> = None;
    let mut landed: Option<f32> = None;
    let total = grab_ticks + (10.0 / DT) as usize;
    let grab_body = body.unwrap_or(0);
    let grab_from = impact::body_coms(&def, &st.ext.ragdolls[&1].bones)[grab_body];
    let grab_kg = def.bodies[grab_body].mass as f32;
    for t in 0..total {
        if t < grab_ticks {
            // held: limp (no get-up while held), pulled toward the hand's path
            w.start_ragdoll(&mut st, 1, &Cause::Impact { j: Vec3::ZERO, body: None, local: 0.0 });
            let secs = t as f32 * DT;
            let r = &st.ext.ragdolls[&1];
            let at = impact::body_coms(&def, &r.bones)[grab_body];
            let vel = r.bones[grab_body].vel;
            let (goal, goal_vel) = match case.act {
                Act::Lift => ([grab_from[0] as f32, grab_from[1] as f32, (grab_from[2] as f32 + 1.2 * (secs / 1.0).min(1.0)).min(1.4)], [0.0, 0.0, if secs < 1.0 { 1.2 } else { 0.0 }]),
                _ => ([grab_from[0] as f32, grab_from[1] as f32 + 1.2 * secs, 0.6], [0.0, 1.2, 0.0]),
            };
            let at32 = [at[0] as f32, at[1] as f32, at[2] as f32];
            // the grip's hold, plus the held body's weight share it carries
            let jg = impact::grab_impulse(at32, vel, goal, goal_vel, grab_kg.max(target_kg * 0.25), impact::GRIP_N * strength, DT);
            w.push_ragdoll_body(&mut st, 1, grab_body, Vec3::new(jg[0], jg[1], jg[2]), Vec3::ZERO);
        }
        step(&mut st, &mut w, &mut NoBrain, &[], &mut ev);
        let Some(r) = st.ext.ragdolls.get(&1) else { break };
        let bones = &r.bones;
        if bones.iter().any(|b| b.pos.iter().chain(&b.vel).chain(&b.angvel).any(|x| !x.is_finite())) {
            o.finite = false;
            break;
        }
        let m = impact::mass(&def, bones);
        let c = m.com;
        if t >= grab_ticks {
            let mut vz = 0.0f64;
            for (d, b) in def.bodies.iter().zip(bones) {
                vz += d.mass * b.vel[2] as f64 / m.kg;
            }
            o.peak_up_v = o.peak_up_v.max(vz as f32);
        }
        if trace_case() == Some(case.id as usize) && t % std::env::var("SK_GAUNTLET_TRACE_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(6usize).max(1) == 0 {
            // SK_GAUNTLET_TRACE=<id>: the centre of mass every 6 ticks (the drawn fall's timing, docs/design/ragdoll.md round 7)
            let mut v = [0.0f64; 3];
            for (d, b) in def.bodies.iter().zip(bones) {
                for k in 0..3 {
                    v[k] += d.mass * b.vel[k] as f64 / m.kg;
                }
            }
            // (the body's shape: the head's and the feet's height over the floor, the trunk's lean from upright, pelvis to head)
            let cs = impact::body_coms(&def, bones);
            let find = |k: &str| def.bodies.iter().position(|b| b.name.contains(k));
            let z = |i: Option<usize>| i.map_or(-1.0, |i| cs[i][2] - floor0 as f64);
            let feet = def.bodies.iter().enumerate().filter(|(_, b)| b.name.contains("Foot") || b.name.contains("Calf")).map(|(i, _)| cs[i][2] - floor0 as f64).fold(0.0f64, f64::max);
            let lean = match (Some(def.root()), find("Head")) {
                (Some(p), Some(h)) => {
                    let d = [cs[h][0] - cs[p][0], cs[h][1] - cs[p][1], cs[h][2] - cs[p][2]];
                    crate::dmath::acos((d[2] / (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-9)).clamp(-1.0, 1.0) as f32).to_degrees() as f64
                }
                _ => -1.0,
            };
            if std::env::var("SK_GAUNTLET_TRACE_BODIES").is_ok() {
                let names: Vec<String> = def.bodies.iter().zip(&cs).map(|(b, p)| format!("{}={:.2}", b.name.replace("NPC ", ""), p[2] - floor0 as f64)).collect();
                eprintln!("bodies #{} t {:.2}: {}", case.id, (t + 1) as f32 * DT, names.join(" "));
                let poses: Vec<([f64; 3], [f64; 4])> = bones.iter().map(|b| ([b.pos[0] as f64, b.pos[1] as f64, b.pos[2] as f64], [b.rot[0] as f64, b.rot[1] as f64, b.rot[2] as f64, b.rot[3] as f64])).collect();
                let ang = crate::ragdoll::joint_angles(&def, &poses);
                for (j, a) in def.joints.iter().zip(&ang) {
                    let n = &def.bodies[j.a].name;
                    if n.contains("Calf") || n.contains("Thigh") || n.contains("Foot") {
                        eprintln!("  joint {} -> {}: {:?} hinge {:.0} cone {:.0} plane {:.0} twist {:.0} az {:.0}", n, def.bodies[j.b].name, j.limits, a.hinge.to_degrees(), a.cone.to_degrees(), a.plane.to_degrees(), a.twist.to_degrees(), a.azimuth.to_degrees());
                    }
                }
            }
            eprintln!(
                "trace #{} t {:.2} s com ({:.2}, {:.2}, {:.2}) m over start, level speed {:.2} m/s, up {:.2}, head {:.2} m, pelvis {:.3} m up {:.2} m/s, highest calf/foot {:.2} m, lean {:.0} deg, getup {} (floor {} ticks, blend {:.2})",
                case.id,
                (t + 1) as f32 * DT,
                c[0] - start[0],
                c[1] - start[1],
                c[2] - floor0 as f64,
                (v[0] * v[0] + v[1] * v[1]).sqrt(),
                v[2],
                z(find("Head")),
                z(Some(def.root())),
                bones[def.root()].vel[2],
                feet,
                lean,
                r.getup_until, r.down_min, crate::tone::getup_tone(st.tick.saturating_sub(r.since), r.down_min)
            );
        }
        o.peak_rise = o.peak_rise.max((c[2] - start[2]) as f32);
        // energy: never more than after the push (grabs do work while held: from their release on)
        if t + 1 == grab_ticks {
            e_ref = energy(&def, bones, floor0);
        }
        // (the get-up blend, tone::getup_tone, does work on purpose: his muscles draw him into the get-up's first frame)
        let down = st.tick.saturating_sub(r.since);
        // (and the get-up lay-in, phys.rs lay_in_getup: the last GETUP_LAY_IN_S of his floor lays him into that frame)
        let laying = crate::tone::GETUP_LAY_IN && r.down_min > 0 && down as f32 * crate::sim::DT >= r.down_min as f32 * crate::sim::DT - crate::tone::GETUP_LAY_IN_S;
        let blending = (r.knocked && crate::tone::getup_tone(down, r.down_min) > 0.0) || (laying && crate::tone::lays_in(r.scale()));
        if t >= grab_ticks && r.getup_until == 0 && !blending {
            let e = energy(&def, bones, floor0);
            o.energy_gain_j = o.energy_gain_j.max((e - e_ref - 0.02 * e_ref.abs()) as f32);
        }
        // penetration: any body's centre below the floor under it, or inside a box (shrunk by its margin)
        let cs = impact::body_coms(&def, bones);
        for p in &cs {
            let f = case.place.floor_at(p[1] as f32);
            o.penetration_m = o.penetration_m.max(f - p[2] as f32);
            for (bc, bh) in case.place.boxes() {
                let d = [0, 1, 2].map(|k| bh[k] - (p[k] as f32 - bc[k]).abs());
                if d.iter().all(|x| *x > 0.0) {
                    o.penetration_m = o.penetration_m.max(d.iter().cloned().fold(f32::INFINITY, f32::min));
                }
            }
        }
        // stretch and limits
        let poses: Vec<([f64; 3], [f64; 4])> = bones.iter().map(|b| ([b.pos[0] as f64, b.pos[1] as f64, b.pos[2] as f64], [b.rot[0] as f64, b.rot[1] as f64, b.rot[2] as f64, b.rot[3] as f64])).collect();
        let ang = joint_angles(&def, &poses);
        let mut over = (0f64, 0usize);
        for (k, (j, a)) in def.joints.iter().zip(&ang).enumerate() {
            if a.pivot_gap as f32 > o.stretch_m {
                o.stretch_m = a.pivot_gap as f32;
                o.stretch_joint = def.bodies[j.a].name.clone();
            }
            let x = overshoot(j, a);
            if x > over.0 {
                over = (x, k);
            }
        }
        if over.0.to_degrees() as f32 > o.over_peak_deg {
            o.over_peak_deg = over.0.to_degrees() as f32;
            let (j, a) = (&def.joints[over.1], &ang[over.1]);
            let part = match &j.limits {
                crate::ragdoll::Limits::Cone { cone, plane, twist } => {
                    let parts = [("cone", a.cone - cone), ("plane-", plane[0] - a.plane), ("plane+", a.plane - plane[1]), ("twist-", twist[0] - a.twist), ("twist+", a.twist - twist[1])];
                    parts.iter().fold(("", f64::MIN), |m, p| if p.1 > m.1 { *p } else { m }).0
                }
                _ => "hinge",
            };
            o.over_joint = format!("{} {part}", def.bodies[j.a].name);
        }
        let over = over.0;
        o.over_final_deg = over.to_degrees() as f32;
        if let Some(h) = head {
            let v = bones[h].vel;
            if let Some(p) = prev_head.filter(|_| t >= 2 && t >= grab_ticks) {
                let d = [v[0] - p[0], v[1] - p[1], v[2] - p[2]];
                let dv = dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
                o.head_accel = o.head_accel.max(dv / DT);
            }
            prev_head = Some(v);
        }
        // (round 17) the start's splay: the feet's and the hands' level spread grown over their start in the first 0.35 s
        if t >= grab_ticks && ((t - grab_ticks) as f32) * DT < 0.35 && legs.len() == 2 && hands.len() == 2 {
            let now = (spread(&cs, legs[0].2, legs[1].2), spread(&cs, hands[0], hands[1]));
            let s0 = *spread0.get_or_insert(now);
            o.splay_m = o.splay_m.max(now.0 - s0.0);
            o.arms_out_m = o.arms_out_m.max(now.1 - s0.1);
        }
        // (round 23) the reactions: hands before the head, the head's landing speed, a step
        if t >= grab_ticks && ((t - grab_ticks) as f32) * DT < 2.5 && r.knocked && legs.len() == 2 && hands.len() == 2 && r.getup_until == 0 {
            let secs = (t + 1 - grab_ticks) as f32 * DT;
            let fl = |p: &[f64; 3]| (p[2] as f32) - case.place.floor_at(p[1] as f32);
            let s = scale.max(0.1);
            if let Some(h) = head {
                let r0 = def.root();
                let d = [(cs[h][0] - cs[r0][0]) as f32, (cs[h][1] - cs[r0][1]) as f32, (cs[h][2] - cs[r0][2]) as f32];
                let tilt = dmath::atan2(dmath::sqrt(d[0] * d[0] + d[1] * d[1]), d[2]).to_degrees();
                if o.tilt45_s == 0.0 && tilt >= 45.0 {
                    o.tilt45_s = secs;
                }
                if o.tilt80_s == 0.0 && tilt >= 80.0 {
                    o.tilt80_s = secs;
                }
                if secs <= 0.2 + 0.5 * DT {
                    o.tilt_at_02_deg = tilt;
                }
            }
            if o.hand_floor_s < 0.0 && hands.iter().any(|&h| fl(&cs[h]) < 0.12 * s) {
                o.hand_floor_s = secs;
            }
            let upper = def.bodies.iter().position(|b| b.name.contains("Spine2"));
            if o.trunk_floor_s < 0.0 && (head.is_some_and(|h| fl(&cs[h]) < 0.22 * s) || upper.is_some_and(|u| fl(&cs[u]) < 0.22 * s)) {
                o.trunk_floor_s = secs;
                o.head_impact_v = head.map_or(0.0, |h| -bones[h].vel[2]).max(0.0);
            }
            let f0 = foot0.get_or_insert_with(|| legs.iter().map(|l| [cs[l.2][0], cs[l.2][1]]).collect()).clone();
            if let (Some(h), Some(h0)) = (head, head0) {
                if fl(&cs[h]) > 0.5 * h0 {
                    for (l, p0) in legs.iter().zip(&f0) {
                        let (dx, dy) = ((cs[l.2][0] - p0[0]) as f32, (cs[l.2][1] - p0[1]) as f32);
                        o.step_m = o.step_m.max(dmath::sqrt(dx * dx + dy * dy));
                    }
                }
            }
        }
        if let Some(dir) = dump_dir().filter(|_| t >= grab_ticks && t % 2 == 0 && ((t - grab_ticks) as f32) * DT < 3.0) {
            dump_frame(&dir, case.id, (t + 1 - grab_ticks) as f32 * DT, &def, bones, case.place.floor_at(cs[def.root()][1] as f32), t == grab_ticks);
        }
        if let (true, Some(rig)) = (t >= grab_ticks && r.knocked && ((t + 1 - grab_ticks) as f32 * DT) < 1.0, lying_rig.as_ref()) {
            let (a, b) = (bones[rig.arms[0][2]].pos, bones[rig.arms[1][2]].pos);
            let low = bones.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min);
            let head_up = bones[rig.head].pos[2] - low > 0.5 * (stand0[rig.head].pos[2] - stand0.iter().map(|x| x.pos[2]).fold(f32::INFINITY, f32::min));
            let sp = dmath::sqrt((0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum::<f32>());
            let (sa, sb) = (bones[rig.arms[0][0]].pos[2], bones[rig.arms[1][0]].pos[2]);
            if head_up && a[2] >= sa - 0.1 * scale && b[2] >= sb - 0.1 * scale {
                o.arms_up_s += DT;
            }
            if head_up && sp > o.hand_spread_m {
                o.hand_spread_m = sp;
                o.hand_level_m = (a[2] - b[2]).abs();
            }
        }
        // (round 35) the lying window's motion, relative to the pelvis
        if t >= grab_ticks && r.knocked && r.getup_until == 0 && r.down_min > 0 && r.recover.is_none() {
            let secs = (t + 1 - grab_ticks) as f32 * DT;
            let lead = if crate::tone::lays_in(scale) { crate::tone::GETUP_LAY_IN_S.max(crate::tone::GETUP_BLEND_S) } else { crate::tone::GETUP_BLEND_S };
            let end = r.down_min as f32 * DT - lead;
            let span = bones.iter().map(|b| b.pos[2]).fold(f32::NEG_INFINITY, f32::max) - bones.iter().map(|b| b.pos[2]).fold(f32::INFINITY, f32::min);
            let down = lying0.is_some() || crate::tone::upright(span / stand_span.max(1e-3)) < 0.2;
            if let (true, Some(rig)) = (down && secs >= crate::active::LIFE_FROM_S && secs < end, lying_rig.as_ref()) {
                let rel = |b: usize| -> [f32; 3] { let (p, q) = (bones[b].pos, bones[rig.pelvis].pos); [p[0] - q[0], p[1] - q[1], p[2] - q[2]] };
                let now: Vec<[f32; 3]> = [rig.legs[0][1], rig.legs[1][1], rig.arms[0][2], rig.arms[1][2], rig.head].iter().map(|&b| rel(b)).collect();
                if lying0.is_none() {
                    let (dx, dy) = ((c[0] - start[0]) as f32, (c[1] - start[1]) as f32);
                    landed = Some(dmath::sqrt(dx * dx + dy * dy));
                }
                let at0 = lying0.get_or_insert_with(|| now.clone()).clone();
                let d = |k: usize| dmath::sqrt((0..3).map(|i| (now[k][i] - at0[k][i]) * (now[k][i] - at0[k][i])).sum::<f32>());
                o.lying_knee_m = o.lying_knee_m.max(d(0)).max(d(1));
                o.lying_hand_m = o.lying_hand_m.max(d(2)).max(d(3));
                o.lying_head_m = o.lying_head_m.max(d(4));
                o.lying_s += DT;
            }
        }
        // (round 18) the entry's rebound and feet-up: the first 2 s of a knock-down
        if t >= grab_ticks && ((t - grab_ticks) as f32) * DT < 2.0 && r.knocked && legs.len() == 2 && r.getup_until == 0 {
            let fl = |p: &[f64; 3]| (p[2] as f32) - case.place.floor_at(p[1] as f32);
            let pel = fl(&cs[def.root()]);
            match pel_low {
                None if pel < band::REBOUND_FROM_M => pel_low = Some(pel),
                Some(lo) if pel < lo => pel_low = Some(pel),
                Some(lo) => o.rebound_m = o.rebound_m.max(pel - lo),
                None => {}
            }
            let f0 = feet0.get_or_insert_with(|| legs.iter().map(|l| fl(&cs[l.2])).collect()).clone();
            for (l, z0) in legs.iter().zip(&f0) {
                o.feet_rise_m = o.feet_rise_m.max(fl(&cs[l.2]) - z0);
            }
        }
        // realism (Outcome::max_step_m ..): the fall's first 1.5 s
        if t >= grab_ticks && ((t - grab_ticks) as f32) * DT < 1.5 && r.knocked {
            if let Some(p) = &prev_pos {
                for (a, b) in p.iter().zip(&cs) {
                    let e = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
                    let d = dmath::sqrt((e[0] * e[0] + e[1] * e[1] + e[2] * e[2]) as f32);
                    o.max_step_m = o.max_step_m.max(d);
                }
            }
            if let (Some(h), Some(h0)) = (head, head0) {
                let hz = (cs[h][2] - floor0 as f64) as f32;
                if o.flat_secs == 0.0 && hz < 0.35 * h0 {
                    o.flat_secs = (t + 1 - grab_ticks) as f32 * DT;
                }
                let pel = cs[def.root()][2];
                for &(_, _, f) in &legs {
                    o.feet_over_pelvis_m = o.feet_over_pelvis_m.max((cs[f][2] - pel) as f32);
                }
                if legs.iter().any(|&(_, _, f)| cs[f][2] > pel + 0.2) {
                    o.feet_up_secs += DT;
                }
                if hz > 0.5 * h0 && !legs.is_empty() {
                    let n = legs.len() as f64;
                    let r0 = def.root();
                    let calf = [0, 1, 2].map(|k| legs.iter().map(|&(_, c, _)| cs[c][k]).sum::<f64>() / n);
                    let u = [cs[r0][0] - calf[0], cs[r0][1] - calf[1], cs[r0][2] - calf[2]];
                    let v = [cs[h][0] - cs[r0][0], cs[h][1] - cs[r0][1], cs[h][2] - cs[r0][2]];
                    let l = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt() * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                    if l > 1e-9 {
                        let dot = u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
                        o.fold_deg = o.fold_deg.max(dmath::acos((dot / l).clamp(-1.0, 1.0) as f32).to_degrees());
                    }
                }
                if hz > 0.5 * h0 {
                    for &(th, ca, f) in &legs {
                        let u = [cs[ca][0] - cs[th][0], cs[ca][1] - cs[th][1], cs[ca][2] - cs[th][2]];
                        let v = [cs[f][0] - cs[ca][0], cs[f][1] - cs[ca][1], cs[f][2] - cs[ca][2]];
                        let dot = u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
                        let l = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt() * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                        if l > 1e-9 {
                            o.knee_bend_deg = o.knee_bend_deg.max(dmath::acos((dot / l).clamp(-1.0, 1.0) as f32).to_degrees());
                        }
                    }
                }
            }
        }
        prev_pos = Some(cs.clone());
        if t >= grab_ticks && r.getup_until > 0 && r.knocked {
            // (the get-up snap: the frozen last pose against the clip's frame 0 as every game's engine lays it)
            if let Some(f0) = crate::phys::getup_frame0(bones, sk, r.scale()) {
                o.getup_snap_m = bones.iter().zip(&f0).map(|(a, b)| dmath::sqrt((0..3).map(|k| (a.pos[k] - b.pos[k]) * (a.pos[k] - b.pos[k])).sum::<f32>())).fold(0.0f32, f32::max);
            }
        }
        if t >= grab_ticks && (r.getup_until > 0 || r.rest) {
            o.settled = true;
            o.down_secs = (t + 1 - grab_ticks) as f32 * DT;
            break;
        }
    }
    if let Some(r) = st.ext.ragdolls.get(&1) {
        let c = impact::mass(&def, &r.bones).com;
        let (dx, dy) = ((c[0] - start[0]) as f32, (c[1] - start[1]) as f32);
        o.travel = dmath::sqrt(dx * dx + dy * dy);
        o.travel_landed = landed.unwrap_or(o.travel);
        o.along = (c[1] - start[1]) as f32;
    }
    if !o.settled {
        o.down_secs = 10.0;
    }
    o.hash = st.hash();
    score(case, &mut o);
    o
}

/// SK_GAUNTLET_DUMP=<dir>: each knocked case's bodies every 2 ticks for 3 s, one CSV per case (<dir>/<id>.csv: a header of the joints
/// as body index pairs, then per frame the seconds, the floor's height and each body's origin, metres), for
/// tools/ragdoll/render_falls.py (round 23)
fn dump_dir() -> Option<String> {
    std::env::var("SK_GAUNTLET_DUMP").ok()
}

pub fn dump_frame(dir: &str, id: u32, secs: f32, def: &RagdollDef, bones: &[crate::state::Bone], floor: f32, first: bool) {
    use std::io::Write as _;
    let path = format!("{dir}/{id}.csv");
    let mut f = std::fs::OpenOptions::new().create(true).append(!first).write(true).truncate(first).open(&path).expect("the dump file");
    if first {
        let names: Vec<String> = def.bodies.iter().map(|b| b.name.replace("NPC ", "").replace(',', "")).collect();
        let joints: Vec<String> = def.joints.iter().map(|j| format!("{}-{}", j.a, j.b)).collect();
        writeln!(f, "# bodies,{}", names.join(",")).unwrap();
        writeln!(f, "# joints,{}", joints.join(",")).unwrap();
    }
    // each body's centre of mass, then each joint's pivot (on its reference body), metres
    let cs = impact::body_coms(def, bones);
    let mut xs: Vec<String> = cs.iter().map(|c| format!("{:.4} {:.4} {:.4}", c[0], c[1], c[2])).collect();
    for j in &def.joints {
        let b = &bones[j.b];
        let q = [b.rot[0] as f64, b.rot[1] as f64, b.rot[2] as f64, b.rot[3] as f64];
        let p = impact::qrot(q, j.fb.pos);
        xs.push(format!("{:.4} {:.4} {:.4}", b.pos[0] as f64 + p[0], b.pos[1] as f64 + p[1], b.pos[2] as f64 + p[2]));
    }
    writeln!(f, "{secs:.4},{floor:.4},{}", xs.join(",")).unwrap();
}

fn trace_case() -> Option<usize> {
    std::env::var("SK_GAUNTLET_TRACE").ok().and_then(|v| v.parse().ok())
}

/// The checks (band::*), each failure noted with its size; `badness` the worst ratio over its band.
fn score(case: &Case, o: &mut Outcome) {
    let fail = |o: &mut Outcome, what: String, ratio: f32| {
        o.fails.push(what);
        o.badness = o.badness.max(ratio);
    };
    if !o.finite {
        fail(o, "NaN".into(), 100.0);
        return;
    }
    let elev = match case.act {
        Act::Strike(s) => s.elevation,
        Act::Hit { .. } => case.act.as_strike(case.attacker.kg_strength().0).map_or(0.0, |s| s.elevation),
        Act::Push { above: true, .. } => -90.0,
        Act::LegPull => 20.0,
        _ => 0.0,
    };
    // the body's level speed just after the push: the push's dv along +Y plus a walking target's own 1.3 m/s along its
    // facing (a vector sum: walking into the push adds, across it barely; a strike's and a leg pull's dv are the model's
    // change alone, a knock's and a death's are measured after it and already hold the walk)
    let g = crate::phys::GRAVITY / UNITS_PER_M;
    let walk = if case.stance == Stance::Walking && matches!(case.act, Act::Strike(_) | Act::Hit { .. } | Act::LegPull) {
        let yaw = (case.facing as f32).to_radians();
        (WALK_MS * dmath::sin(yaw), WALK_MS * dmath::cos(yaw))
    } else {
        (0.0, 0.0)
    };
    let v_level = dmath::sqrt(walk.0 * walk.0 + (o.dv_h + walk.1) * (o.dv_h + walk.1));
    // a body thrown against the table may come to lie on its top (its centre then the top plus a body's half thickness,
    // 0.1 m, over where it stood) only when the push gave it the energy to climb that high, (v_level^2 + up^2) / 2 >=
    // g x the climb, and it went the table's way (its centre ended at least at the table's near edge, 1.0 m ahead, less a
    // body's half length); else a rise is a blow-up (round 5: no blanket allowance; #7663 rises 0.01 m on its own)
    let onto = match case.place {
        Place::Table => {
            let climb = (TABLE_TOP_M + 0.1 - o.com_height).max(0.0);
            let up = o.dv_up.max(0.0);
            let enough = 0.5 * (v_level * v_level + up * up) >= g * climb;
            // the table's way: the push (and walk) carries the centre along +Y to the table's near edge, less a body's
            // half length (flight from its height plus a slide at friction 0.3, as the travel band)
            let vy = (o.dv_h + walk.1).max(0.0);
            let h = if o.com_height > 0.05 { o.com_height } else { 1.2 };
            let reach = vy * (2.0 * up / g + dmath::sqrt(2.0 * h / g)) + vy * vy / (2.0 * 0.3 * g);
            if climb > 0.0 && enough && reach >= TABLE_NEAR_M - 0.3 { climb } else { 0.0 }
        }
        _ => 0.0,
    };
    expect(case, o, &fail);
    // (a rolled prop's or a grip's knock-down is measured a step late, through the contact that made it: its launch
    // angle includes that contact's push; its rise, the visible part, is checked below as for every strike)
    let late = matches!(case.act, Act::Grip { .. } | Act::Roll { .. });
    if o.knocked && !case.act.grab() && case.stance != Stance::Down && elev <= 0.0 && !late && o.launch_deg > band::LAUNCH_DEG.max(elev + band::LAUNCH_DEG) {
        let x = o.launch_deg;
        fail(o, format!("launched up {x:.0} deg"), x / band::LAUNCH_DEG);
    }
    if o.knocked && !case.act.grab() && case.stance != Stance::Down && elev <= 0.0 && !matches!(case.act, Act::Grip { .. }) {
        let bound = band::RISE_LEVEL_M + onto;
        if o.peak_rise > bound {
            let x = o.peak_rise;
            fail(o, format!("rose {x:.2} m"), x / bound);
        }
    }
    if o.knocked && elev > 0.0 && !case.act.grab() {
        // ballistic bound for an upward strike: v_up^2 / 2g plus the tip-over allowance
        let g = crate::phys::GRAVITY / UNITS_PER_M;
        let up = o.dv_up.max(0.0);
        let bound = up * up / (2.0 * g) + band::RISE_LEVEL_M + 0.1 + onto;
        if o.peak_rise > bound {
            let x = o.peak_rise;
            fail(o, format!("rose {x:.2} m over the ballistic {bound:.2}"), x / bound);
        }
    }
    if o.energy_gain_j > band::ENERGY_J {
        let x = o.energy_gain_j;
        fail(o, format!("energy +{x:.1} J"), x / band::ENERGY_J);
    }
    if o.penetration_m > band::PENETRATION_M {
        let x = o.penetration_m;
        fail(o, format!("penetration {x:.2} m"), x / band::PENETRATION_M);
    }
    if o.stretch_m > band::STRETCH_M {
        let x = o.stretch_m;
        let n = o.stretch_joint.clone();
        fail(o, format!("limb stretch {x:.3} m ({n})"), x / band::STRETCH_M);
    }
    if o.over_final_deg > band::OVER_FINAL_DEG {
        let x = o.over_final_deg;
        fail(o, format!("joint past its limit at rest {x:.0} deg"), x / band::OVER_FINAL_DEG);
    }
    if o.over_peak_deg > band::OVER_PEAK_DEG {
        let x = o.over_peak_deg;
        let n = o.over_joint.clone();
        fail(o, format!("joint past its limit {x:.0} deg ({n})"), x / band::OVER_PEAK_DEG);
    }
    if o.knocked && case.stance != Stance::Down && !case.act.grab() {
        if o.max_step_m > band::MAX_STEP_M {
            let x = o.max_step_m;
            fail(o, format!("a body moved {x:.2} m in one tick"), x / band::MAX_STEP_M);
        }
        if o.flat_secs > 0.0 && o.flat_secs < band::FLAT_MIN_S {
            let x = o.flat_secs;
            fail(o, format!("flat in {x:.2} s"), band::FLAT_MIN_S / x.max(0.01));
        }
        if o.feet_over_pelvis_m > band::FEET_OVER_PELVIS_M {
            let x = o.feet_over_pelvis_m;
            fail(o, format!("a foot {x:.2} m over the pelvis"), x / band::FEET_OVER_PELVIS_M);
        }
        let human = matches!(case.target, Target::Human | Target::Child | Target::Big);
        let blow = matches!(case.act, Act::Strike(_) | Act::Hit { .. } | Act::Push { .. } | Act::LegPull);
        if human && blow {
            if o.knee_bend_deg < band::KNEE_MIN_DEG {
                let x = o.knee_bend_deg;
                fail(o, format!("knees straight in the fall ({x:.0} deg)"), band::KNEE_MIN_DEG / x.max(1.0));
            }
            if o.fold_deg < band::FOLD_MIN_DEG {
                let x = o.fold_deg;
                fail(o, format!("fell as a plank (hips {x:.0} deg)"), band::FOLD_MIN_DEG / x.max(1.0));
            }
            if matches!(case.place, Place::Open | Place::Doorway) {
                if o.peak_rise > band::APEX_M {
                    let x = o.peak_rise;
                    fail(o, format!("launched {x:.2} m up"), x / band::APEX_M);
                }
                if o.feet_up_secs > band::FEET_UP_S {
                    let x = o.feet_up_secs;
                    fail(o, format!("feet over the pelvis {x:.2} s"), x / band::FEET_UP_S);
                }
            }
        }
    }
    if o.head_accel > band::HEAD_ACCEL {
        let x = o.head_accel;
        fail(o, format!("head accel {x:.0} m/s2"), x / band::HEAD_ACCEL);
    }
    if o.knocked && (!o.settled || o.down_secs > band::DOWN_SECS) {
        let x = o.down_secs;
        fail(o, format!("not still after {x:.1} s"), x / band::DOWN_SECS);
    }
    // travel: within what the push can carry (flight from the centre's height plus a slide at friction 0.3, plus the
    // topple: a body falling over moves its centre about its own height, at least a metre of tumbling), and never back
    // toward the pusher for a push at or above the centre
    if o.knocked && !case.act.grab() {
        let up = o.dv_up.max(0.0);
        // (a man on his feet also takes the floor's push at his feet, impact::pin_feet: a blow above his centre of
        // percussion gains level speed from it, at most its friction's FOOT_FRICTION g FOOT_HOLD_SECS)
        let floor_dv = if case.stance == Stance::Down { 0.0 } else { impact::FOOT_FRICTION * g * impact::FOOT_HOLD_SECS };
        let dv_h = v_level + floor_dv;
        let v = dmath::sqrt(dv_h * dv_h + up * up);
        let h = if o.com_height > 0.05 { o.com_height } else { 1.2 };
        let t_air = 2.0 * o.dv_up.max(0.0) / g + dmath::sqrt(2.0 * h / g);
        let ledge = if case.place == Place::Ledge { 1.0 } else { 0.0 };
        // a grip has no push of its own: the hand carries the body along the hand's path (0.6 m/s for 2 s in a drag,
        // 3 m/s for 0.5 s in a yank; a lift is straight up), the body's centre trailing the held point by up to an arm
        // (0.5 m) for one already down; a yanked man also topples over his own height. The hand's path replaces the push's
        // carry (a yank's measured dv is the hand's own: counting both counted it twice)
        let bound = match case.act {
            Act::Grip { kind } => {
                let hand = match kind {
                    0 => 1.2,
                    2 => 1.5,
                    _ => 0.0,
                };
                // (a lift hoists the body 1 m by its chest and lets go: it falls over its own length, as a topple)
                hand + if case.stance == Stance::Down && kind != 1 { 0.5 } else { h.max(1.0) } + ledge
            }
            _ => dv_h * t_air + v * v / (2.0 * 0.3 * g) + h.max(1.0) + ledge,
        };
        if o.travel > bound {
            let x = o.travel;
            fail(o, format!("thrown {x:.2} m, more than the {bound:.2} it can carry"), x / bound);
        }
    }
}

/// What a normal-weight viewer expects of the appended acts (ours, stated: ragdoll.md "Gauntlet round 4"): a light one-handed
/// sword cut or an arrow never fells a man; a troll's or a giant's blow always fells one; a man cannot pull a troll's or
/// a giant's leg out from under it, nor lift one; a strong man drags a downed man; a full barrel at a run fells a man.
fn expect(case: &Case, o: &mut Outcome, fail: &dyn Fn(&mut Outcome, String, f32)) {
    let standing = case.stance != Stance::Down;
    let small = matches!(case.target, Target::Human | Target::Child | Target::Draugr | Target::Big);
    let big = matches!(case.target, Target::Troll | Target::Giant);
    let human = |s: f32| matches!(case.attacker, Attacker::Human(x) if x <= s);
    match case.act {
        // (the child-size target, 27 kg by MASS_SCALE_POW, a third of a man: a light sword cut (dv 0.8-1.1 m/s) or a dagger's
        // or an arrow still leaves it standing; a light 13-16 lb war axe or mace swing (55-81 N s, dv 2.0-2.9 m/s) fells it,
        // as it would a real child)
        Act::Hit { kind: 0 | 5, class, weight, .. } if standing && small && !(case.target == Target::Child && weight >= 13.0) && !matches!(class, 0 | 3) && human(1.8) && o.knocked => fail(o, "a light cut or an arrow felled a man".into(), 2.0),
        Act::Hit { .. } if standing && small && matches!(case.attacker, Attacker::Troll | Attacker::Giant) && !o.knocked => fail(o, "a creature's blow left a man standing".into(), 2.0),
        // (any man: the floor holds a troll's or a giant's planted foot against a man's pull, impact::yank_held)
        Act::Grip { kind: 2 } if standing && big && matches!(case.attacker, Attacker::Human(_)) && o.knocked => fail(o, "a man pulled a giant's leg out".into(), 2.0),
        Act::Grip { kind: 2 } if standing && small && case.target != Target::Draugr && !human(0.6) && !o.knocked => fail(o, "a leg yanked at 3 m/s left a man standing".into(), 2.0),
        Act::Grip { kind: 1 } if big && human(1.8) && o.peak_rise > 0.5 => {
            let x = o.peak_rise;
            fail(o, format!("a man lifted a giant's body {x:.2} m"), x / 0.5)
        }
        Act::Grip { kind: 0 } if small && !human(1.0) && o.along < 0.4 => {
            let x = o.along;
            fail(o, format!("a strong man dragged a downed man only {x:.2} m"), 0.4 / x.max(0.01))
        }
        Act::Roll { form: impact::PROP_BARREL | impact::PROP_CASK, speed } if speed >= 4.0 && standing && small && case.target != Target::Child && !o.knocked => fail(o, "a heavy barrel at a run left a man standing".into(), 2.0),
        _ => {}
    }
}

/// The digest of a run's outcomes (determinism across processes: the same on every run of the same build).
pub fn digest(outs: &[Outcome]) -> u64 {
    let mut h = Vec::with_capacity(outs.len() * 8);
    for o in outs {
        h.extend_from_slice(&o.hash.to_le_bytes());
    }
    xxhash_rust::xxh3::xxh3_64(&h)
}

/// Settle once and stay asleep (round 5): corpses beside furniture and bystanders, items on them.
pub mod rest;

/// The acts played through the server's inputs (Toss for a rolled prop, Grip for a hand) rather than a cause: the
/// world with their gates on, the target as `run` sets it up, a player (entity 2, client 5) for a grip.
mod inputs {
    use super::*;
    use crate::features::ragdoll::op;
    use crate::impact::gate;
    use crate::input::{Input, InputKind, SERVER};

    fn inp(tick: u64, seq: u64, client: u32, kind: impl Into<InputKind>) -> Input {
        Input { tick, seq, client, kind: kind.into() }
    }

    pub fn run(case: &Case, skeletons: &std::sync::Arc<Skeletons>) -> Outcome {
        let mut o = Outcome { label: case.label(), finite: true, supported: true, ..Default::default() };
        let mut w = case.place.world().with_skeletons(skeletons.clone()).with_gates(gate::ROLLING_PROPS | gate::GRIP);
        let (race, scale) = case.target.race_scale();
        let mut st = State::new(case.id as u64 + 1);
        let yaw = (case.facing as f32).to_radians();
        let mut e = Entity::new(1, Kind::Npc, 0x13486, Vec3::new(0.0, 0.0, 0.5), yaw);
        e.set(flag::GROUNDED, true);
        if case.stance == Stance::Walking {
            e.vel = Vec3::new(dmath::sin(yaw), dmath::cos(yaw), 0.0).scale(1.3 * UNITS_PER_M);
        }
        st.insert(e);
        st.ext.races.0.insert(1, race);
        if scale != 1.0 {
            st.ext.races.set_scale(1, scale);
        }
        let skel = skeletons.for_race(crate::races::Races::installed().races.get(&race).map(|r| r.skel.as_str()));
        let Some(sk) = skeletons.get(skel) else {
            o.supported = false;
            o.fails.push("no skeleton".into());
            return o;
        };
        let def = sk.def_at(scale).into_owned();
        let mut ev = vec![];
        let (_, strength) = case.attacker.kg_strength();
        let body = find_body(&def, case.contact);
        if case.stance == Stance::Down {
            w.start_ragdoll(&mut st, 1, &Cause::Impact { j: Vec3::new(0.0, 40.0, 0.0), body: None, local: 0.0 });
            for _ in 0..(6.0 / DT) as usize {
                step(&mut st, &mut w, &mut NoBrain, &[], &mut ev);
                if st.ext.ragdolls.get(&1).is_some_and(|r| r.getup_until > 0) {
                    break;
                }
            }
        }
        // the start: the target's centre (ragdoll or standing) and its held body's point
        let start_bones = match st.ext.ragdolls.get(&1) {
            Some(r) => r.bones.clone(),
            None => sk.start_bones(&def, scale, st.entities[&1].pos, -yaw, st.entities[&1].vel, true, true),
        };
        let start = impact::mass(&def, &start_bones).com;
        let floor0 = case.place.floor_at(start[1] as f32);
        o.com_height = (start[2] as f32 - floor0).max(0.0);
        let held0 = body.map(|b| impact::body_coms(&def, &start_bones)[b]).unwrap_or(start);
        let u = UNITS_PER_M;
        let mut seq = 1u64;
        let mut first: Vec<Input> = vec![];
        match case.act {
            Act::Roll { form, speed } => {
                let r = impact::prop_shape(form).map_or(0.2, |p| p.radius);
                let toss = op::Toss { entity: 50, form, pos: Vec3::new(start[0] as f32 * u, (start[1] as f32 - 1.2) * u, (floor0 + r) * u + 1.0), vel: Vec3::new(0.0, speed * u, 0.0) };
                first.push(inp(st.tick, seq, SERVER, toss));
            }
            Act::Grip { .. } => {
                let mut p = Entity::new(2, Kind::Player, 7, Vec3::new(held0[0] as f32 * u, (held0[1] as f32 - 0.6) * u, floor0 * u + 0.5), 0.0);
                p.client = 5;
                st.insert(p);
                let mut stats = crate::combat::Stats::unarmed_nord();
                stats.health = 200.0 * strength - stats.stamina;
                st.ext.combat.fighters.insert(2, crate::combat::Fighter::new(stats));
                let b = body.unwrap_or(0) as u8;
                let hand = Vec3::new(held0[0] as f32 * u, held0[1] as f32 * u, held0[2] as f32 * u);
                // a yank: the hand at the ankle pulled back and up at 3 m/s; else held still at the body
                let vel = if matches!(case.act, Act::Grip { kind: 2 }) { Vec3::new(0.0, -3.0 * u, 1.2 * u) } else { Vec3::ZERO };
                first.push(inp(st.tick, seq, 5, op::Grip { entity: 2, hand: 1, kind: op::GRAB, target: 1, body: b, point: Vec3::ZERO, pos: hand, vel }));
            }
            _ => unreachable!(),
        }
        let head = def.bodies.iter().position(|b| b.name.contains("Head"));
        let mut prev_head: Option<[f32; 3]> = None;
        let total = (12.0 / DT) as usize;
        let hold_ticks = match case.act {
            Act::Grip { kind: 0 } => (2.0 / DT) as usize,
            Act::Grip { kind: 1 } => (1.5 / DT) as usize,
            Act::Grip { .. } => (0.5 / DT) as usize,
            _ => 0,
        };
        let mut down_at: Option<usize> = None;
        for t in 0..total {
            let mut now = std::mem::take(&mut first);
            if t > 0 && t < hold_ticks && t % 3 == 0 {
                // the hand's path (18 Hz holds): a drag along +Y at 0.6 m/s at knee height, a lift 1 m up in 1 s
                let secs = t as f32 * DT;
                let (goal, gv) = match case.act {
                    Act::Grip { kind: 0 } => ([held0[0] as f32, held0[1] as f32 + 0.6 * secs, floor0 + 0.5], [0.0, 0.6, 0.0]),
                    Act::Grip { kind: 1 } => ([held0[0] as f32, held0[1] as f32, held0[2] as f32 + secs.min(1.0)], [0.0, 0.0, if secs < 1.0 { 1.0 } else { 0.0 }]),
                    _ => ([held0[0] as f32, held0[1] as f32 - 0.3, held0[2] as f32 + 0.2], [0.0; 3]),
                };
                // the player walks with the hand
                if let Some(p) = st.entities.get_mut(&2) {
                    p.pos = Vec3::new(goal[0] * u, (goal[1] - 0.6) * u, floor0 * u + 0.5);
                }
                seq += 1;
                now.push(inp(st.tick, seq, 5, op::Grip { entity: 2, hand: 1, kind: op::HOLD, target: 1, body: 0, point: Vec3::ZERO, pos: Vec3::new(goal[0] * u, goal[1] * u, goal[2] * u), vel: Vec3::new(gv[0] * u, gv[1] * u, gv[2] * u) }));
            }
            if hold_ticks > 0 && t == hold_ticks {
                seq += 1;
                now.push(inp(st.tick, seq, 5, op::Grip { entity: 2, hand: 1, kind: op::RELEASE, target: 1, body: 0, point: Vec3::ZERO, pos: Vec3::ZERO, vel: Vec3::ZERO }));
            }
            let before = ev.len();
            step(&mut st, &mut w, &mut NoBrain, &now, &mut ev);
            if ev[before..].iter().any(|e| e.kind.get::<crate::features::ragdoll::ev::Ragdoll>().is_some_and(|r| r.entity == 1)) && down_at.is_none() && case.stance != Stance::Down {
                down_at = Some(t);
                o.knocked = true;
                let b = &st.ext.ragdolls[&1].bones;
                let m0 = impact::mass(&def, b);
                let mut v = [0.0f64; 3];
                for (d, b) in def.bodies.iter().zip(b) {
                    for k in 0..3 {
                        v[k] += d.mass * b.vel[k] as f64;
                    }
                }
                let v = v.map(|x| x / m0.kg);
                o.dv_h = (v[0] * v[0] + v[1] * v[1]).sqrt() as f32;
                o.dv_up = v[2] as f32;
                o.launch_deg = if o.dv_h + o.dv_up.abs() > 0.05 { dmath::atan2(o.dv_up, o.dv_h).to_degrees() } else { 0.0 };
            }
            if case.stance == Stance::Down {
                o.knocked = true;
            }
            let Some(r) = st.ext.ragdolls.get(&1) else {
                // standing: a stagger's step is the travel; done when the prop has passed or stopped
                let p = st.entities[&1].pos;
                let (sx, sy) = (p.x / u - start[0] as f32, p.y / u - start[1] as f32);
                o.travel = dmath::sqrt(sx * sx + sy * sy);
                let prop_done = st.entities.get(&50).is_none_or(|b| b.vel.len() < 0.1 * u);
                if t > (3.0 / DT) as usize && (prop_done || !matches!(case.act, Act::Roll { .. })) {
                    o.settled = true;
                    break;
                }
                continue;
            };
            let bones = &r.bones;
            if bones.iter().any(|b| b.pos.iter().chain(&b.vel).chain(&b.angvel).any(|x| !x.is_finite())) {
                o.finite = false;
                break;
            }
            let c = impact::mass(&def, bones).com;
            o.peak_rise = o.peak_rise.max((c[2] - start[2]) as f32);
            for p in impact::body_coms(&def, bones) {
                let f = case.place.floor_at(p[1] as f32);
                o.penetration_m = o.penetration_m.max(f - p[2] as f32);
            }
            let poses: Vec<([f64; 3], [f64; 4])> = bones.iter().map(|b| ([b.pos[0] as f64, b.pos[1] as f64, b.pos[2] as f64], [b.rot[0] as f64, b.rot[1] as f64, b.rot[2] as f64, b.rot[3] as f64])).collect();
            let ang = joint_angles(&def, &poses);
            let mut over = 0f64;
            for (j, a) in def.joints.iter().zip(&ang) {
                o.stretch_m = o.stretch_m.max(a.pivot_gap as f32);
                over = over.max(overshoot(j, a));
            }
            o.over_peak_deg = o.over_peak_deg.max(over.to_degrees() as f32);
            o.over_final_deg = over.to_degrees() as f32;
            if let Some(h) = head {
                let v = bones[h].vel;
                if let Some(p) = prev_head.filter(|_| t > hold_ticks + 2) {
                    let d = [v[0] - p[0], v[1] - p[1], v[2] - p[2]];
                    o.head_accel = o.head_accel.max(dmath::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) / DT);
                }
                prev_head = Some(v);
            }
            let (dx, dy) = ((c[0] - start[0]) as f32, (c[1] - start[1]) as f32);
            o.travel = dmath::sqrt(dx * dx + dy * dy);
            o.along = dy;
            if t > hold_ticks && r.grips.is_empty() && (r.getup_until > 0 || r.rest) {
                o.settled = true;
                o.down_secs = (t - down_at.unwrap_or(hold_ticks)) as f32 * DT;
                break;
            }
        }
        if !o.settled {
            o.down_secs = 12.0;
        }
        o.hash = st.hash();
        score(case, &mut o);
        o
    }
}
