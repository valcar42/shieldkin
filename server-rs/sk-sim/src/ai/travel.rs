//! The Travel procedure at the decision level (docs/re/AI.md 7): `BGSProcedureTravelExecState` update 0x140436830
//! (SE 28446) of SkyrimVR.exe 1.4.15, with the mover's path state (`PathState`) read from
//! `MovementPathManagerArbiter`'s `IMovementQueryPathingState` (docs/re/AI.md 7.1), and the full run (7.2): the
//! Location as Travel sees it (`BGSAIWorldLocationRefRadius` / `PointRadius` / `InteriorCell`), the movement goal the
//! update hands the mover (`Actor::sub_1406006D0`, SE 36804), the speed (0x140437BD0 -> SE 38378) and what arriving
//! does. Pathfinding itself is the navigation layer's (`Mover`).
use super::sandbox::{Location, RefId, Space};
use super::settings::Settings;
use crate::state::Vec3;

/// fAIMoveDistanceToRecalcTravelPath (300) and fAIMoveDistanceToRecalcTravelToActor (100): exe values, no master
/// overrides them.
pub const RECALC_TRAVEL_PATH: f32 = 300.0;
pub const RECALC_TRAVEL_TO_ACTOR: f32 = 100.0;

/// The path manager's state (arbiter +0x48; the actor queries need a path object as well):
/// 0 cancelled or failed (`Actor::sub_140600D20`, SE 36815), 1 being computed (`Character::sub_140600CA0`, SE 36811),
/// 2 being followed (`Character::sub_140600C60`, SE 36809), 3 arrived (`Actor::sub_140600C80`, SE 36810).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathState {
    Failed,
    Computing,
    Following,
    Arrived,
}

/// What Travel asks for on an update.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// The leaf succeeds (0x1404440E0); the tree moves on.
    Done,
    /// The actor is in furniture: get up (vfunc +0x700, `Actor::InitiateGetUpPackage`). This is how an NPC asleep
    /// under Sleep wakes when the next package begins with Travel.
    GetUp,
    /// Request a path to the Location's centre with the Location's radius as the arrival radius (0x140437BD0 sets it
    /// up, `Actor::sub_1406006D0` submits it).
    PathTo { centre: Vec3, arrive_radius: f32 },
    /// The path failed: drop it (`Character::sub_1405DC760`); the next update requests a new one.
    DropPath,
    Walking,
}

/// Travel's own memory (+0x23: the last update ended at the destination).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TravelState {
    pub arrived: bool,
}

/// One update. `path` = the state of the actor's current path if it is Travel's own (None: no path, or another one);
/// `path_dest` = where it leads; `inside` = the Location's "is inside" for the actor (vfunc +0x28); `target_is_actor`
/// = the Location's reference is an actor (the tighter re-path distance).
pub fn step(st: &mut TravelState, loc: &Location, path: Option<PathState>, path_dest: Option<Vec3>, inside: bool, in_furniture: bool, target_is_actor: bool) -> Step {
    if st.arrived && inside {
        return Step::Done;
    }
    st.arrived = false;
    match path {
        Some(PathState::Arrived) => {
            st.arrived = true;
            Step::Done
        }
        Some(PathState::Failed) => Step::DropPath,
        Some(s) => {
            // computing or following: re-path only while following, when the destination has moved
            if s == PathState::Following && !in_furniture {
                if let Some(d) = path_dest {
                    let lim = if target_is_actor { RECALC_TRAVEL_TO_ACTOR } else { RECALC_TRAVEL_PATH };
                    let (dx, dy, dz) = (d.x - loc.centre.x, d.y - loc.centre.y, d.z - loc.centre.z);
                    if lim * lim < dy * dy + dx * dx + dz * dz {
                        return Step::PathTo { centre: loc.centre, arrive_radius: loc.radius };
                    }
                }
            }
            if in_furniture {
                Step::GetUp
            } else {
                Step::Walking
            }
        }
        None => {
            if in_furniture {
                Step::GetUp
            } else {
                Step::PathTo { centre: loc.centre, arrive_radius: loc.radius }
            }
        }
    }
}

/// What a reference Location's base is, for its radius floors and heading (the RefRadius constructor 0x1403F63D0,
/// SE 26659, and its "has heading" vfunc +0x60, 0x1403F6030).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefBase {
    /// STAT 0x3B (the hardcoded form at DAT_142FC4700)
    XMarker,
    /// STAT 0x34 (DAT_142FC4708)
    XMarkerHeading,
    /// IDLM (form type 0x2F): a heading, the plain floor
    IdleMarker,
    /// a furniture reference (`TESObjectREFR::sub_1402A5CB0`, SE 19771)
    Furniture,
    Other,
}

/// The Location's class, as Travel calls it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// `BGSAIWorldLocationRefRadius`: horizontal `radius`, vertical `height`; `heading` = (the reference's z angle,
    /// its tolerance in radians) for an XMarkerHeading or an idle marker.
    Ref { reference: RefId, heading: Option<(f32, f32)>, height: f32 },
    /// `BGSAIWorldLocationPointRadius` (package start, editor location): the radius both ways, no heading.
    Point,
    /// `BGSAIWorldLocationInteriorCell`: inside = in the cell.
    Cell,
}

/// The Location Travel walks to (the exec state's +0x10, made from parameter 0 at the start, Func9 0x140435F20).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TravelLocation {
    pub shape: Shape,
    pub centre: Vec3,
    pub space: Space,
    /// vfunc +0x50: the arrival radius handed to the mover (RefRadius +0xC, PointRadius +0x28, a cell 2.2e9)
    pub radius: f32,
    /// vfunc +0x68 (RefRadius +0x18, PointRadius +0x31, a cell true): the written radius is at or under its floor. The
    /// path's flags then say 1 (else 2) in their two low bits (+0x83).
    pub precise: bool,
}

/// InteriorCell's radius (vfunc +0x50, 0x1403F71F0 returns 0x4F032156).
pub const CELL_RADIUS: f32 = 2.2e9;

/// The Travel Location of a package Location (`location::allocate`'s result). `base` = what the reference is (ignored
/// for a point or a cell), `angle_z` its z rotation (radians).
pub fn travel_location(loc: &Location, base: RefBase, angle_z: f32, s: &Settings) -> TravelLocation {
    if !loc.is_point {
        return TravelLocation { shape: Shape::Cell, centre: loc.centre, space: loc.space, radius: CELL_RADIUS, precise: true };
    }
    if loc.reference == 0 {
        // PointRadius (0x1403F69B0): the radius as allocated (already at least fAIDistanceRadiusMinLocation)
        let precise = loc.radius <= s.ai_distance_radius_min_location;
        return TravelLocation { shape: Shape::Point, centre: loc.centre, space: loc.space, radius: loc.radius, precise };
    }
    let r = loc.radius;
    let (floor, tolerance_deg) = match base {
        RefBase::XMarker | RefBase::XMarkerHeading => (s.ai_marker_destination_radius, s.heading_marker_angle_tolerance),
        RefBase::Furniture => (s.ai_furniture_destination_radius, s.furniture_marker_angle_tolerance),
        RefBase::IdleMarker | RefBase::Other => (s.ai_distance_radius_min_location, s.default_angle_tolerance),
    };
    let radius = if floor < r { r } else { floor };
    let height = if s.ai_min_location_height < r { r } else { s.ai_min_location_height };
    let heading = matches!(base, RefBase::XMarkerHeading | RefBase::IdleMarker).then_some((angle_z, tolerance_deg * 0.017453292));
    TravelLocation { shape: Shape::Ref { reference: loc.reference, heading, height }, centre: loc.centre, space: loc.space, radius, precise: r <= floor }
}

/// vfunc +0x28, "is the actor inside": RefRadius 0x1403F5CD0 (same space, |dz| <= height, horizontal distance <=
/// radius), PointRadius 0x1403F6790 (same space, |dz| and the horizontal distance both <= radius), InteriorCell
/// 0x1403F6D70 (the actor's cell is the Location's).
pub fn inside(loc: &TravelLocation, actor: Vec3, actor_space: Space) -> bool {
    if actor_space != loc.space {
        return false;
    }
    let (dx, dy, dz) = (actor.x - loc.centre.x, actor.y - loc.centre.y, actor.z - loc.centre.z);
    let vertical = match loc.shape {
        Shape::Cell => return true,
        Shape::Ref { height, .. } => height,
        Shape::Point => loc.radius,
    };
    dz.abs() <= vertical && dy * dy + dx * dx <= loc.radius * loc.radius
}

/// A walking speed the engine asks the mover for (SE 38378's result: 0x41 walk, 0x81 run; a package's own speed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Walk,
    Run,
    /// The package's speed byte (PKDT +0x2B) through `ActorState::sub_14063C220` (SE 38024), when its flag 0x2000 is set.
    Package(u8),
    /// No movement (unconscious or restrained).
    Stop,
    /// A flying actor keeps its own speed (the current one with 0x800).
    Keep,
}

/// The actor's state as SE 38378 reads it (ActorState at +0xB8: lifeState +0xC0 bits 21-24, flyState bits 18-20,
/// forceRun +0xC4 bit 1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mobility {
    pub life_state: u8,
    pub fly_state: u8,
    pub force_run: bool,
    pub in_combat: bool,
}

/// Travel's speed (0x140437BD0 -> SE 38378 with "keep the movement type" set, so the distance never matters): a
/// package with the "use its speed" flag (PKDT flags 0x2000) runs at its speed; otherwise walk, run when in combat or
/// forced to run.
pub fn speed(m: Mobility, package_speed: Option<u8>) -> Speed {
    if m.life_state == 3 || m.life_state == 6 {
        return Speed::Stop;
    }
    if m.in_combat {
        return Speed::Run;
    }
    if let Some(p) = package_speed {
        return Speed::Package(p);
    }
    if m.force_run {
        return Speed::Run;
    }
    if m.fly_state == 0 || m.fly_state == 5 {
        Speed::Walk
    } else {
        Speed::Keep
    }
}

/// The movement goal of a `Step::PathTo` (SE 36804 with the Location's centre, cell and worldspace and its radius;
/// the path's +0x48/+0x54 heading and tolerance when the Location has one; +0x83 bits; +0xBA bit 3 = prefer the
/// preferred path).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Goal {
    pub centre: Vec3,
    pub space: Space,
    pub radius: f32,
    pub heading: Option<(f32, f32)>,
    pub precise: bool,
    pub prefer_preferred_path: bool,
    pub speed: Speed,
}

pub fn goal(loc: &TravelLocation, prefer_preferred_path: bool, speed: Speed) -> Goal {
    let heading = match loc.shape {
        Shape::Ref { heading, .. } => heading,
        _ => None,
    };
    Goal { centre: loc.centre, space: loc.space, radius: loc.radius, heading, precise: loc.precise, prefer_preferred_path, speed }
}

/// What arriving does before the leaf succeeds (0x140436830's arrival branch).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Arrival {
    /// Turn to (angle, tolerance) (`Character::sub_140600070`): a Location with a heading, the actor standing
    /// (sitSleepState 0) and not already turning.
    pub turn_to: Option<(f32, f32)>,
    /// The package has PKDT flag 0x200000 ("weapons unequipped"): put both hands' weapons and the ammo away (once per
    /// run of the leaf: the exec state's +0x21).
    pub unequip_weapons: bool,
}

pub fn arrival(loc: &TravelLocation, standing: bool, package_unequips: bool, st: &mut TravelRun) -> Arrival {
    let turn_to = match loc.shape {
        Shape::Ref { heading: Some(h), .. } if standing => Some(h),
        _ => None,
    };
    let unequip = package_unequips && !st.unequipped;
    if unequip {
        st.unequipped = true;
    }
    Arrival { turn_to, unequip_weapons: unequip }
}

/// The leaf's exec state beyond `TravelState`: +0x21 (weapons put away) and +0x22 (prefer the preferred path: the
/// template's third parameter, true when the package has none).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TravelRun {
    pub travel: TravelState,
    pub unequipped: bool,
    pub prefer_preferred_path: bool,
}

/// Func9 (0x140435F20): the start.
pub fn start(prefer_preferred_path: Option<bool>) -> TravelRun {
    TravelRun { travel: TravelState::default(), unequipped: false, prefer_preferred_path: prefer_preferred_path.unwrap_or(true) }
}

/// Func11 (0x140436070): the end. With "ride horse if possible" (parameter 1) set and the actor riding
/// (`Character::sub_1406069C0`), it dismounts (`Actor::sub_140605940`).
pub fn end_dismounts(ride_horse: bool, riding: bool) -> bool {
    ride_horse && riding
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc() -> Location {
        Location { reference: 0x1DC0A, centre: Vec3::new(100.0, 0.0, 0.0), space: 1, radius: 500.0, is_point: true }
    }

    #[test]
    fn travel_rules() {
        let l = loc();
        let go = Step::PathTo { centre: l.centre, arrive_radius: 500.0 };
        let mut s = TravelState::default();
        assert_eq!(step(&mut s, &l, None, None, false, false, false), go, "the first path is requested by the update");
        assert_eq!(step(&mut s, &l, Some(PathState::Computing), Some(l.centre), false, false, false), Step::Walking);
        assert_eq!(step(&mut s, &l, Some(PathState::Following), Some(Vec3::new(350.0, 0.0, 0.0)), false, false, false), Step::Walking);
        assert_eq!(step(&mut s, &l, Some(PathState::Following), Some(Vec3::new(450.0, 0.0, 0.0)), false, false, false), go, "moved 350 > 300");
        assert_eq!(step(&mut s, &l, Some(PathState::Following), Some(Vec3::new(250.0, 0.0, 0.0)), false, false, true), go, "150 > 100 for an actor");
        assert_eq!(step(&mut s, &l, Some(PathState::Failed), None, false, false, false), Step::DropPath);
        assert_eq!(step(&mut s, &l, Some(PathState::Arrived), None, false, false, false), Step::Done);
        assert!(s.arrived);
        assert_eq!(step(&mut s, &l, None, None, true, false, false), Step::Done, "arrived last update and inside");
        let mut s = TravelState::default();
        assert_eq!(step(&mut s, &l, None, None, false, true, false), Step::GetUp, "Delphine in bed at 06:00");
    }

    use crate::ai::settings::ENGINE;

    fn at(reference: u32, centre: Vec3, radius: f32) -> Location {
        Location { reference, centre, space: 0x133C6, radius, is_point: true }
    }

    #[test]
    fn delphine_start_in_room_arrives_within_the_marker_radius() {
        // DelphineStartInRoom (0xBD79D): Travel to 0xADE0B (an XMarker at -1003.7, 640.1, 0), written radius 0
        let room = Vec3::new(-1003.7, 640.1, 0.0);
        let l = travel_location(&at(0xADE0B, room, 0.0), RefBase::XMarker, 1.4562, &ENGINE);
        assert_eq!(l.radius, 50.0, "fAIMarkerDestinationRadius (Skyrim.esm 50)");
        assert!(l.precise);
        assert_eq!(l.shape, Shape::Ref { reference: 0xADE0B, heading: None, height: 100.0 }, "an XMarker has no heading");
        assert!(inside(&l, Vec3::new(-1003.7 + 49.0, 640.1, 90.0), 0x133C6));
        assert!(!inside(&l, Vec3::new(-1003.7 + 51.0, 640.1, 0.0), 0x133C6));
        assert!(!inside(&l, Vec3::new(-1003.7, 640.1, 101.0), 0x133C6), "vertical: fAIMinLocationHeight");
        assert!(!inside(&l, room, 0x3C), "another space");
        let g = goal(&l, true, speed(Mobility::default(), None));
        assert_eq!((g.radius, g.heading, g.speed, g.precise), (50.0, None, Speed::Walk, true));
    }

    #[test]
    fn location_floors_and_headings_by_base() {
        let c = Vec3::new(0.0, 0.0, 0.0);
        let h = travel_location(&at(1, c, 0.0), RefBase::XMarkerHeading, 0.5, &ENGINE);
        assert_eq!(h.shape, Shape::Ref { reference: 1, heading: Some((0.5, 5.0 * 0.017453292)), height: 100.0 });
        let f = travel_location(&at(2, c, 64.0), RefBase::Furniture, 0.0, &ENGINE);
        assert_eq!((f.radius, f.precise), (150.0, true), "fAIFurnitureDestinationRadius (Skyrim.esm 150)");
        let o = travel_location(&at(3, c, 256.0), RefBase::Other, 0.0, &ENGINE);
        assert_eq!((o.radius, o.precise), (256.0, false));
        assert_eq!(o.shape, Shape::Ref { reference: 3, heading: None, height: 256.0 });
        let i = travel_location(&at(4, c, 0.0), RefBase::IdleMarker, 1.0, &ENGINE);
        assert_eq!((i.radius, i.shape), (100.0, Shape::Ref { reference: 4, heading: Some((1.0, 5.0 * 0.017453292)), height: 100.0 }));
        let p = travel_location(&at(0, c, 100.0), RefBase::Other, 0.0, &ENGINE);
        assert_eq!((p.shape, p.precise), (Shape::Point, true));
        assert!(!inside(&p, Vec3::new(0.0, 0.0, 101.0), 0x133C6), "a point's vertical reach is its radius");
        let cell = travel_location(&Location { reference: 0, centre: c, space: 7, radius: 0.0, is_point: false }, RefBase::Other, 0.0, &ENGINE);
        assert!(inside(&cell, Vec3::new(9e6, 0.0, 0.0), 7) && !inside(&cell, c, 8));
    }

    #[test]
    fn speed_and_arrival() {
        assert_eq!(speed(Mobility::default(), None), Speed::Walk);
        assert_eq!(speed(Mobility { force_run: true, ..Default::default() }, None), Speed::Run);
        assert_eq!(speed(Mobility { in_combat: true, ..Default::default() }, Some(1)), Speed::Run, "combat wins over the package");
        assert_eq!(speed(Mobility::default(), Some(2)), Speed::Package(2));
        assert_eq!(speed(Mobility { life_state: 3, ..Default::default() }, None), Speed::Stop);
        assert_eq!(speed(Mobility { fly_state: 2, ..Default::default() }, None), Speed::Keep);
        let l = travel_location(&at(1, Vec3::ZERO, 0.0), RefBase::XMarkerHeading, 0.25, &ENGINE);
        let mut run = start(None);
        assert!(run.prefer_preferred_path, "no parameter: true");
        let a = arrival(&l, true, true, &mut run);
        assert_eq!(a, Arrival { turn_to: Some((0.25, 5.0 * 0.017453292)), unequip_weapons: true });
        assert_eq!(arrival(&l, false, true, &mut run), Arrival { turn_to: None, unequip_weapons: false }, "seated: no turn; the weapons once");
        assert!(end_dismounts(true, true) && !end_dismounts(false, true));
    }

    /// DelphineStartInRoom from the exports (packages.txt and world.txt; skipped where they are not on this machine):
    /// its Location is PLDT type 0 (near a reference) with radius 0 on 0xADE0B, whose base is the hardcoded XMarker 0x3B,
    /// so Travel arrives within fAIMarkerDestinationRadius of the marker.
    #[test]
    fn delphine_start_in_room_from_the_exports() {
        let (Some(packs), Some(world)) = (crate::ai::test_data("packages.txt"), crate::ai::test_data("world.txt")) else { return };
        let p = packs.lines().find(|l| l.starts_with("P 000BD79D ")).expect("DelphineStartInRoom");
        assert!(p.contains(" template=00016FAA "), "the Travel template: {p}");
        let loc = p.split_whitespace().find_map(|w| w.strip_prefix("loc=")).unwrap();
        let v: Vec<&str> = loc.split(',').collect();
        let (kind, reference, radius) = (v[0].parse::<i32>().unwrap(), u32::from_str_radix(v[1], 16).unwrap(), v[2].parse::<u32>().unwrap());
        assert_eq!((kind, reference, radius), (0, 0xADE0B, 0));
        let r: Vec<&str> = world.lines().find(|l| l.starts_with("R 000ADE0B ")).unwrap().split_whitespace().collect();
        let base = u32::from_str_radix(r[2], 16).unwrap();
        let pos = Vec3::new(r[4].parse().unwrap(), r[5].parse().unwrap(), r[6].parse().unwrap());
        let angle: f32 = r[9].parse().unwrap();
        let rb = match base {
            0x3B => RefBase::XMarker,
            0x34 => RefBase::XMarkerHeading,
            _ => RefBase::Other,
        };
        assert_eq!(rb, RefBase::XMarker);
        let resolved = crate::ai::location::Resolved::Reference { id: reference, pos, space: u32::from_str_radix(r[3], 16).unwrap() };
        let l = crate::ai::location::allocate(kind, radius, resolved, &ENGINE).unwrap();
        let t = travel_location(&l, rb, angle, &ENGINE);
        assert_eq!((t.radius, t.precise, t.space), (50.0, true, 0x133C6));
        assert!(inside(&t, Vec3::new(pos.x + 30.0, pos.y - 30.0, pos.z), 0x133C6));
        assert!(!inside(&t, Vec3::new(pos.x + 60.0, pos.y, pos.z), 0x133C6));
    }
}
