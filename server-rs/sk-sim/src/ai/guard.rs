//! Guard: `BGSProcedureGuard` (docs/re/AI.md 17.3), SkyrimVR.exe 1.4.15.
//!
//! - Func9 0x140420EF0: the Location from parameter 0. Func12 0x140420F10: nothing while the global DAT_142FEB76C is
//!   set; re-start when the Location is no longer valid; only at process levels 0-1 it runs 0x140421220 (SE 27987).
//! - 0x140421220, on foot and in the Location's space (vfunc +0x18): the protected target is parameter 1 (a target:
//!   a reference, an object, an object type or the linked reference), the guarded reference is the Location's
//!   reference (or its linked one, SE 11573); the area (SE 26619) is the Location's centre with radius
//!   max(parameter 2 or the Location's radius, the Location's radius, parameter 3), owned when the guarded reference has
//!   an owner. The guard walks the actors its process tracks (SE 27995 -> SE 26620) for the first intruder; found, it
//!   stops, turns to it and takes a temporary package (procedure 0xE, type 0x27: `Character::sub_1405DBE60`) on it.
//!   The process is flagged (SE 38888) when the player matches the protected target.
use super::sandbox::RefId;
use crate::state::Vec3;

/// The guarded area (SE 26619's struct): centre, radius (+0x40, squared at +0x44), the marker and its squared distance
/// to the centre (+0x20, +0x48), owned (+0x30).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub centre: Vec3,
    pub radius: f32,
    pub marker: Option<Vec3>,
    pub owned: bool,
}

/// The area's radius: max(parameter 2 (the Location's radius without it), the Location's radius, parameter 3 (0 without
/// it)).
pub fn area_radius(location_radius: f32, param2: Option<f32>, param3: Option<f32>) -> f32 {
    let p2 = param2.unwrap_or(location_radius);
    let mut r = if p2 < location_radius { location_radius } else { p2 };
    let p3 = param3.unwrap_or(0.0);
    if r <= p3 {
        r = p3;
    }
    r
}

/// What the intruder test (SE 26620) reads of a candidate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub actor: RefId,
    pub pos: Vec3,
    /// dead, or lifeState 1 / 3 (the ActorState words 0x200000 and 0x600000), or excluded by 0x1405EB850:
    /// never an intruder
    pub out: bool,
    /// matches the protected target (SE 26621: the target's reference, a form it is, the linked reference, an alias'
    /// reference), true when the area has no target
    pub matches_target: bool,
    /// the guard's detection of it (0x140743060): its level (+0x10), and the seconds since it was last detected (+0x28)
    pub detected: Option<(i32, f32)>,
    /// an owner of the guarded reference (IsAnOwner, by faction)
    pub owner: bool,
    /// 0x1405EFCD0 (guard, candidate, true): the guard may act on it
    pub actionable: bool,
}

/// SE 26620: is `c` an intruder in `area`?
pub fn intruder(area: &Area, c: &Candidate) -> bool {
    if c.out || !c.matches_target {
        return false;
    }
    match c.detected {
        None => return false,
        Some((level, since)) => {
            if level <= 0 && 5.0 <= since {
                return false;
            }
        }
    }
    let Some(d2) = inside(area, c.pos) else { return false };
    if let Some(m) = area.marker {
        let (mx, my) = (m.x - area.centre.x, m.y - area.centre.y);
        if my * my + mx * mx <= d2 {
            return false;
        }
    }
    if area.owned && c.owner {
        return false;
    }
    c.actionable
}

/// SE 26620's place test: within the radius vertically and horizontally of the centre; the horizontal squared distance when
/// inside (the marker test reads it).
pub fn inside(area: &Area, pos: Vec3) -> Option<f32> {
    let d = Vec3::new(pos.x - area.centre.x, pos.y - area.centre.y, pos.z - area.centre.z);
    if area.radius < d.z.abs() {
        return None;
    }
    let d2 = d.y * d.y + d.x * d.x;
    if area.radius * area.radius < d2 {
        return None;
    }
    Some(d2)
}

/// (r636) What the server can say of one update (0x140421220) without the guard's detection of the others and without matching
/// them against the protected target (parameter 1): SE 26620 rejects a dead actor and one outside the area whatever its detection,
/// so with no living actor inside the area the engine's answer is `GuardStep::Hold` (the guard stands; BGSProcedureGuard moves no
/// one). A living actor inside it leaves the answer to the parts the server does not have (AI.md 17.4a OPEN): `Undecided`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ServerGuard {
    Hold,
    Undecided { actor: RefId },
}

/// (r636) `others`: (actor, position, dead) in the order the caller tracks them, the guard itself left out.
pub fn server_update(area: &Area, others: &[(RefId, Vec3, bool)]) -> ServerGuard {
    match others.iter().find(|(_, pos, dead)| !dead && inside(area, *pos).is_some()) {
        Some(&(actor, _, _)) => ServerGuard::Undecided { actor },
        None => ServerGuard::Hold,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GuardStep {
    /// Not running this update (the global flag, a low process, mounted, out of the Location's space).
    Idle,
    /// Hold the post.
    Hold,
    /// An intruder: stop, face it, take the temporary package on it.
    Confront { intruder: RefId },
}

/// One update of 0x140421220 over the candidates in the process' order (the first intruder wins).
pub fn update(running: bool, area: &Area, candidates: &[Candidate]) -> GuardStep {
    if !running {
        return GuardStep::Idle;
    }
    match candidates.iter().find(|c| intruder(area, c)) {
        Some(c) => GuardStep::Confront { intruder: c.actor },
        None => GuardStep::Hold,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(x: f32) -> Candidate {
        Candidate { actor: 0x14, pos: Vec3::new(x, 0.0, 0.0), out: false, matches_target: true, detected: Some((1, 0.0)), owner: false, actionable: true }
    }

    #[test]
    fn radius_and_intruders() {
        assert_eq!(area_radius(256.0, None, None), 256.0);
        assert_eq!(area_radius(100.0, Some(300.0), Some(200.0)), 300.0);
        assert_eq!(area_radius(100.0, Some(50.0), Some(400.0)), 400.0);
        let a = Area { centre: Vec3::ZERO, radius: 300.0, marker: None, owned: true };
        assert!(intruder(&a, &cand(200.0)));
        assert!(!intruder(&a, &cand(301.0)), "outside");
        assert!(!intruder(&a, &Candidate { pos: Vec3::new(0.0, 0.0, 301.0), ..cand(0.0) }), "above");
        assert!(!intruder(&a, &Candidate { detected: Some((0, 5.0)), ..cand(10.0) }), "not detected for 5 s");
        assert!(intruder(&a, &Candidate { detected: Some((0, 4.9)), ..cand(10.0) }), "lost under 5 s ago");
        assert!(!intruder(&a, &Candidate { owner: true, ..cand(10.0) }), "an owner of an owned area");
        let m = Area { marker: Some(Vec3::new(100.0, 0.0, 0.0)), ..a };
        assert!(!intruder(&m, &cand(150.0)), "farther from the centre than the marker is");
        assert_eq!(update(true, &a, &[cand(400.0), Candidate { actor: 7, ..cand(50.0) }]), GuardStep::Confront { intruder: 7 });
        assert_eq!(update(true, &a, &[cand(400.0)]), GuardStep::Hold);
    }

    /// (r636) The server's side of the update: with no actor inside the area the engine's answer (Hold) needs no detection;
    /// an actor inside it leaves the answer to its detection and the protected target's match, which the server does not have.
    #[test]
    fn r636_the_servers_update_holds_unless_an_actor_is_inside() {
        let a = Area { centre: Vec3::new(1000.0, 0.0, 0.0), radius: 300.0, marker: None, owned: false };
        let at = |x: f32, z: f32| Vec3::new(1000.0 + x, 0.0, z);
        assert_eq!(server_update(&a, &[]), ServerGuard::Hold, "no one near");
        assert_eq!(server_update(&a, &[(7, at(301.0, 0.0), false)]), ServerGuard::Hold, "just outside the radius");
        assert_eq!(server_update(&a, &[(7, at(0.0, 301.0), false)]), ServerGuard::Hold, "above it");
        assert_eq!(server_update(&a, &[(7, at(299.0, 0.0), true)]), ServerGuard::Hold, "dead inside it: never an intruder");
        assert_eq!(server_update(&a, &[(9, at(500.0, 0.0), false), (7, at(299.0, 0.0), false), (8, at(10.0, 0.0), false)]), ServerGuard::Undecided { actor: 7 }, "the first inside, in the given order");
        let zero = Area { radius: 0.0, ..a };
        assert_eq!(server_update(&zero, &[(7, at(1.0, 0.0), false)]), ServerGuard::Hold, "a radius of 0 holds no one");
        assert_eq!(server_update(&zero, &[(7, at(0.0, 0.0), false)]), ServerGuard::Undecided { actor: 7 }, "on the centre itself (the engine's tests are strict: <)");
    }
}
