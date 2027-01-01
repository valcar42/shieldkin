//! Package locations (PLDT) and the sandbox's "is the actor inside?" test.
//!
//! SkyrimVR.exe 1.4.15: `PackageLocation::AllocateLocation` 0x140451730 (SE 29012); the sandbox's inside test
//! 0x14042DA20 (SE 28269); `Actor::IsAtPoint` 0x1405FEFF0 (SE 36652, Character vtable +0x7D0). docs/re/AI.md 1.8.
use super::sandbox::{Location, RefId, Space};
use super::settings::Settings;
use crate::state::Vec3;

/// PLDT location types.
pub mod pldt {
    pub const NEAR_REFERENCE: i32 = 0;
    pub const IN_CELL: i32 = 1;
    pub const NEAR_PACKAGE_START: i32 = 2;
    pub const NEAR_EDITOR_LOCATION: i32 = 3;
    pub const NEAR_LINKED_REFERENCE: i32 = 6;
    pub const ALIAS_REFERENCE: i32 = 8;
    pub const ALIAS_LOCATION: i32 = 9;
}

/// What a PLDT resolves against for this actor (the caller looks the references up).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Resolved {
    /// Types 0, 6, 8, 9: the reference and where it is.
    Reference { id: RefId, pos: Vec3, space: Space },
    /// Type 1: the cell.
    Cell { space: Space },
    /// Types 2 and 3: the actor's package-start position or editor location (Actor vfunc +0x1E8 reads actor +0x120
    /// position and +0x130 cell/worldspace).
    Point { pos: Vec3, space: Space },
}

/// AllocateLocation: the Location of a PLDT with written radius `radius` (u32 in the record). The radius is the written
/// one for every type but 1; point locations (2, 3) take `max(radius, fAIDistanceRadiusMinLocation)`.
pub fn allocate(kind: i32, radius: u32, r: Resolved, s: &Settings) -> Option<Location> {
    let written = if (kind + 1) & !2 != 0 { radius as f32 } else { 0.0 };
    match (kind, r) {
        (pldt::NEAR_REFERENCE | pldt::NEAR_LINKED_REFERENCE | pldt::ALIAS_REFERENCE | pldt::ALIAS_LOCATION, Resolved::Reference { id, pos, space }) => {
            Some(Location { reference: id, centre: pos, space, radius: written, is_point: true })
        }
        (pldt::IN_CELL, Resolved::Cell { space }) => Some(Location { reference: 0, centre: Vec3::ZERO, space, radius: 0.0, is_point: false }),
        (pldt::NEAR_PACKAGE_START | pldt::NEAR_EDITOR_LOCATION, Resolved::Point { pos, space }) => {
            let r = if written <= s.ai_distance_radius_min_location { s.ai_distance_radius_min_location } else { written };
            Some(Location { reference: 0, centre: pos, space, radius: r, is_point: true })
        }
        _ => None,
    }
}

/// `Actor::IsAtPoint(point, radius, add_support = true, ignore_controller = true)`: 3D distance with dz zeroed when
/// the point's z is within (actor.z - 30, actor.z + height + 30) (height 128 when the actor reports 0); the radius
/// grows by `support` = max(32, the controller's support mass x 69.99125, x2 with its flag), 32 with no controller.
pub fn is_at_point(actor: Vec3, actor_height: f32, point: Vec3, radius: f32, support: f32) -> bool {
    let h = if actor_height == 0.0 { 128.0 } else { actor_height };
    let dx = actor.x - point.x;
    let dy = actor.y - point.y;
    let mut dz = actor.z - point.z;
    if actor.z - 30.0 < point.z && point.z < actor.z + h + 30.0 {
        dz = 0.0;
    }
    let r = radius + support.max(32.0);
    dy * dy + dx * dx + dz * dz <= r * r
}

/// (r716) `0x1403F7320`: is `subject` within a reference-type package Location (PLDT 0, 6, 8, 9, 11, 12) of written radius `radius`
/// round its reference at `at`, both in the same space (0x140294E40, the caller's): GetWithinPackageLocation 0x1402F1E30 -> the
/// package data's location handle (vfunc +0x18, 0x1403FB5A0) -> PackageLocation vfunc +0x18 0x140451D20 -> this. The height test is
/// |dz| at most max(fAIMinLocationHeight, radius); the horizontal one the radius, at least `floor`: fAIMarkerDestinationRadius for an
/// XMarker subject, fAIFurnitureDestinationRadius for a furniture one, fAIDistanceRadiusMinLocation for anything else (an actor).
pub fn within_ref(subject: Vec3, at: Vec3, radius: f32, floor: f32, s: &Settings) -> bool {
    let height = if s.ai_min_location_height < radius { radius } else { s.ai_min_location_height };
    let r = if radius <= floor { floor } else { radius };
    if (at.z - subject.z).abs() > height {
        return false;
    }
    let (dx, dy) = (at.x - subject.x, at.y - subject.y);
    dx * dx + dy * dy <= r * r
}

/// The actor, for the inside test.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActorAt {
    pub pos: Vec3,
    pub space: Space,
    pub height: f32,
    /// The controller term of `is_at_point` (32 = none or small).
    pub support: f32,
    /// The furniture the actor is sitting or lying in, if any, and its position.
    pub furniture: Option<Vec3>,
}

/// 0x14042DA20 for a Location with a reference or a point (an InteriorCell location is "inside" when the actor is in
/// the cell: the caller tests that). `radius_default` = what the engine uses for a radius of ~0 (20 for markers, the
/// reference's bound + 20 for objects, 90 for a sitting actor reference): pass None for the plain
/// fAIDistanceRadiusMinLocation fallback.
pub fn inside(loc: &Location, a: &ActorAt, radius_default: Option<f32>, s: &Settings) -> bool {
    if a.space != loc.space {
        return false;
    }
    let mut r = loc.radius;
    if r.abs() <= 0.0001 {
        r = radius_default.unwrap_or(0.0);
    }
    if r.abs() <= 0.0001 {
        r = s.ai_distance_radius_min_location;
    }
    // furniture in use within the radius (horizontally) counts as inside
    let furn_in = a.furniture.is_some_and(|f| {
        let (dx, dy) = (f.x - loc.centre.x, f.y - loc.centre.y);
        dx * dx + dy * dy < r * r
    });
    if !furn_in && !is_at_point(a.pos, a.height, loc.centre, r, a.support) {
        return false;
    }
    let dz = a.pos.z - loc.centre.z;
    if dz <= s.sandbox_cylinder_top && s.sandbox_cylinder_bottom <= dz {
        return true;
    }
    match a.furniture {
        Some(f) if furn_in => {
            let fz = f.z - loc.centre.z;
            fz <= s.sandbox_cylinder_top && s.sandbox_cylinder_bottom <= fz
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::settings::ENGINE;

    #[test]
    fn radius_rules() {
        let at = Resolved::Point { pos: Vec3::new(-495.0, 155.0, 0.0), space: 0x133C6 };
        assert_eq!(allocate(pldt::NEAR_EDITOR_LOCATION, 0, at, &ENGINE).unwrap().radius, 100.0);
        assert_eq!(allocate(pldt::NEAR_EDITOR_LOCATION, 500, at, &ENGINE).unwrap().radius, 500.0);
        let r = Resolved::Reference { id: 0xBD056, pos: Vec3::new(-1262.0, 21.0, 0.0), space: 0x133C6 };
        assert_eq!(allocate(pldt::NEAR_REFERENCE, 256, r, &ENGINE).unwrap().radius, 256.0);
        assert_eq!(allocate(pldt::NEAR_REFERENCE, 0, r, &ENGINE).unwrap().radius, 0.0, "no floor for references");
        assert!(allocate(pldt::IN_CELL, 0, Resolved::Cell { space: 1 }, &ENGINE).is_some_and(|l| !l.is_point));
    }

    #[test]
    fn within_a_reference_location_0x1403f7320() {
        // (r716) Tsun on the ground under Alduin, MQ305ToAlduin's Max Radius 1000: the height test is max(fAIMinLocationHeight, 1000)
        let floor = ENGINE.ai_distance_radius_min_location;
        let alduin = Vec3::new(0.0, 0.0, 1552.0);
        assert!(!within_ref(Vec3::ZERO, alduin, 1000.0, floor, &ENGINE), "1552 under him: outside the height");
        assert!(within_ref(Vec3::new(990.0, 0.0, 600.0), alduin, 1000.0, floor, &ENGINE));
        assert!(!within_ref(Vec3::new(1001.0, 0.0, 1552.0), alduin, 1000.0, floor, &ENGINE), "the horizontal radius");
        assert!(within_ref(Vec3::new(99.0, 0.0, 0.0), Vec3::ZERO, 0.0, floor, &ENGINE), "a radius 0 takes the floor");
        assert!(within_ref(Vec3::new(0.0, 0.0, 100.0), Vec3::ZERO, 0.0, floor, &ENGINE), "and fAIMinLocationHeight");
        assert!(!within_ref(Vec3::new(0.0, 0.0, 100.5), Vec3::ZERO, 0.0, floor, &ENGINE));
    }

    #[test]
    fn inside_orgnars_location() {
        let loc = allocate(pldt::NEAR_REFERENCE, 256, Resolved::Reference { id: 0xBD056, pos: Vec3::new(-1262.0, 21.0, 0.0), space: 0x133C6 }, &ENGINE).unwrap();
        let at = |x: f32, z: f32| ActorAt { pos: Vec3::new(x, 21.0, z), space: 0x133C6, height: 128.0, support: 32.0, furniture: None };
        assert!(inside(&loc, &at(-1262.0 + 280.0, 0.0), None, &ENGINE), "radius + 32");
        assert!(!inside(&loc, &at(-1262.0 + 290.0, 0.0), None, &ENGINE));
        assert!(!inside(&loc, &at(-1262.0, 200.0), None, &ENGINE), "above the cylinder");
        assert!(!inside(&loc, &ActorAt { space: 1, ..at(-1262.0, 0.0) }, None, &ENGINE));
    }
}
