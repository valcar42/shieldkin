//! Where an actor walks to get into furniture (docs/re/AI.md 15.1, 7.3.3). The engine does not walk to the marker: the SitSleep exec state's
//! Activate state (`0x14040DB00`) walks to a *point Location* the furniture's entry builds (`FUN_140688470` = SE 38882 stores it in the actor's
//! process at +0xD4 with the heading at +0x294; `FUN_1406883A0` / `FUN_1406883F0` read them back), arrival radius `fAIMarkerDestinationRadius`
//! (50), the path "precise". The point is one of the furniture's marker candidates (`FUN_140697C20`: for each enabled marker, the marker
//! transformed by the furniture reference and the entry animation's own start offset, `FUN_140369C40` / `FUN_140369220`), and the nearest to the
//! actor wins (`FUN_140609BA0`). The entry animations' start offsets are in the behaviour graph's animation data (HKX), which the sim does not read; so:
//! **the sim's stand-in for the entry point is the walkable point nearest the marker** - the same closest-edge fix-up the engine applies to any goal
//! off the navmesh (`FUN_141150170`), searched out to `fAIFurnitureDestinationRadius` (150) instead of the arrival radius. For a bed that is the side
//! of the bed (the Sleeping Giant's 0x93BDC: marker (-1023, 833), 52 units from the navmesh edge on either side) where an actor really does walk up to.
//! **The entry animations' start offsets are now decoded** (tools/re/spline_anim.py: Havok spline-compressed animation, checked against the skeleton's
//! bind pose; docs/re/AI.md 15.1): the engine's lookup (`FUN_140369220` -> `FUN_1404f5d70` -> `FUN_1404edb90`, the clip's motion keys sampled at its duration,
//! weighted, X negated for a mirrored clip, times the actor's scale) is the clip's Root-track translation at its end. For every bed, bedroll, crafting and
//! stool entry it is under 1 unit (so the marker itself is the entry point and the nearest-point fix-up above is what the engine does too); the exceptions
//! are the female chair front entry (-25.8 along the actor's X) and the vertical coffin (6.2, -6.2). `ClipRoot` carries them (`catalog/anim_root.txt`).
//! Not decoded: which side the entry animation uses (the marker's entry-property flags front/back/left/right pick it) - the nearest wins here.
use super::path::{closest_edges, resolve};
use super::route::candidates;
use super::sknav::NavData;

/// `fAIFurnitureDestinationRadius` (Skyrim.esm; 0 in the exe): how far from the marker an entry point is looked for.
pub const ENTRY_SEARCH: f32 = 150.0;
/// `fAIMarkerDestinationRadius` (Skyrim.esm; 25 in the exe): the arrival radius at the entry point.
pub const ENTRY_ARRIVE: f32 = 50.0;

/// The point on the navmesh of `space` to walk to for furniture whose marker is at `marker`: the marker itself when it is on the mesh, else the first of the
/// closest boundary points within `ENTRY_SEARCH` in the plan view and -64..180 above/below it. None when there is none.
pub fn entry_point(d: &NavData, space: u32, marker: [f32; 3]) -> Option<[f32; 3]> {
    let cands = candidates(d, space, marker);
    if resolve(&d.set, &cands, marker).is_some() {
        return Some(marker);
    }
    for (pl, _, _) in closest_edges(&d.set, &cands, marker, 10) {
        let (dx, dy, dz) = (marker[0] - pl.pos[0], marker[1] - pl.pos[1], marker[2] - pl.pos[2]);
        if dx * dx + dy * dy < ENTRY_SEARCH * ENTRY_SEARCH && -64.0 < dz && dz < 180.0 {
            return Some(pl.pos);
        }
    }
    None
}

/// (r727) Why the runner's walk into furniture is never done (`walk_end`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WalkEnd {
    /// No entry point within `ENTRY_SEARCH` and the -64..180 band: the path is Failed (`Mover::request_furniture`).
    NoEntryPoint,
    /// The entry point is this far above (or below) the navmesh under it: the walk ends on the mesh beneath it, never within `mover::ARRIVE_DZ`.
    OffTheMesh(f32),
}

/// (r868, 12-20) `SK_SEAT_IN_PLACE` (default on; 0: off): the procedures' slot 11 (BGSProcedureSleep 0x140434080, BGSProcedureSit 0x140433910;
/// docs/re/AI.md 4.3.2 "Into furniture with no walk"): an actor already at its Sit / Sleep furniture's marker gets the furniture and the
/// sit state at once, with no walk (0x1406878D0). MQ101's frostbite spiders 0009165B / 00091657 are placed in their FrostSpiderAmbush
/// furniture on the keep cave's ceiling, ~1,150 above the navmesh: the walk into it never ends (`walk_end` OffTheMesh), so before, no
/// region took them and they were KEPT with no server driver (build 456, section 460-470).
pub fn seat_in_place_on() -> bool {
    std::env::var("SK_SEAT_IN_PLACE").map_or(true, |v| v.trim() != "0") // (r868, 12-20)
}

/// (r868, `seat_in_place_on`) Whether an actor at `actor` is already at a furniture marker at `marker`: the walk's own arrival test
/// (`FUN_141153240`): within `radius` (fAIMarkerDestinationRadius, 50) in plan and under `mover::ARRIVE_DZ` (180) in height.
pub fn in_place(actor: [f32; 3], marker: [f32; 3], radius: f32) -> bool {
    // squared compare: `hypot` is a libm call the sim's determinism lint bans; + and * are exactly rounded on every platform
    let (dx, dy) = (actor[0] - marker[0], actor[1] - marker[1]);
    dx * dx + dy * dy <= radius * radius && (actor[2] - marker[2]).abs() < super::mover::ARRIVE_DZ
}

/// (r727) Whether the walk into furniture whose marker is at `marker` is ever done, judged the way the walk is (docs/re/AI.md 15.1): the path goes
/// to `entry_point`, and the follower is done only with the actor within `ENTRY_ARRIVE` of it in plan and under `mover::ARRIVE_DZ` (180) in height
/// (`FUN_141153240`, `Mover::update`). The Activate exec state (`0x14040DB00`) enters the furniture (SE 38832) only on its path's "finished, not
/// failed" (the movement controller's SE 36815 / 36810), never on its Location's own inside test. The actor walks on the navmesh, so at the entry
/// point's x, y it stands on the mesh `path::resolve` puts the entry point on: Ok(the entry point) when the entry point is within `ARRIVE_DZ` of
/// that mesh, else why not. A point high above every triangle still resolves (`resolve`'s last step), and the walk then ends beneath it. An
/// entry point from the boundary search is on the mesh already (one `resolve` does not place counts as on it).
pub fn walk_end(d: &NavData, space: u32, marker: [f32; 3]) -> Result<[f32; 3], WalkEnd> {
    let e = entry_point(d, space, marker).ok_or(WalkEnd::NoEntryPoint)?;
    let dz = resolve(&d.set, &candidates(d, space, e), e).and_then(|p| super::locate::find_tri(&d.set.meshes[p.mesh], e)).map_or(0.0, |(_, dz)| dz);
    if dz < super::mover::ARRIVE_DZ {
        Ok(e)
    } else {
        Err(WalkEnd::OffTheMesh(dz))
    }
}

/// The Root-track offset of each furniture entry clip (`catalog/anim_root.txt`, tools/re/spline_anim.py root-motion): clip path (lower case, forward slashes) -> (x, y, z)
/// in the actor's frame at the end of the clip.
#[derive(Default)]
pub struct ClipRoot(std::collections::BTreeMap<String, [f32; 3]>);

impl ClipRoot {
    pub fn parse(text: &str) -> ClipRoot {
        let mut m = std::collections::BTreeMap::new();
        for l in text.lines().filter(|l| l.starts_with("R ")) {
            let mut f = l.split_whitespace().skip(1);
            let (Some(path), Some(off)) = (f.next(), f.next().and_then(|o| o.strip_prefix("offset="))) else { continue };
            let v: Vec<f32> = off.split(',').filter_map(|x| x.parse().ok()).collect();
            if v.len() == 3 {
                m.insert(path.to_ascii_lowercase(), [v[0], v[1], v[2]]);
            }
        }
        ClipRoot(m)
    }

    pub fn load(path: &std::path::Path) -> Option<ClipRoot> {
        std::fs::read_to_string(path).ok().map(|t| ClipRoot::parse(&t))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Where the actor stands when the clip starts, relative to where the marker puts it: the clip's end offset (X negated when `mirror`), times the actor's scale,
    /// turned by the marker's heading (radians, Skyrim's clockwise-positive heading). A clip not in the table has no offset.
    pub fn start_offset(&self, clip: &str, heading: f32, mirror: bool, scale: f32) -> [f32; 2] {
        let Some(o) = self.0.get(&clip.to_ascii_lowercase().replace('\\', "/")) else { return [0.0, 0.0] };
        let (x, y) = (if mirror { -o[0] } else { o[0] } * scale, o[1] * scale);
        let (s, c) = (crate::dmath::sin(heading), crate::dmath::cos(heading));
        // a heading h turns the actor clockwise about +Z: local (x, y) -> world (x cos h + y sin h, -x sin h + y cos h)
        [x * c + y * s, -x * s + y * c]
    }
}

/// The candidate entry point for a marker: the marker's own position plus the entry clip's start offset (`ClipRoot::start_offset`).
pub fn marker_target(marker: [f32; 3], offset: [f32; 2]) -> [f32; 3] {
    [marker[0] + offset[0], marker[1] + offset[1], marker[2]]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offsets_turn_with_the_heading_and_mirror() {
        let t = ClipRoot::parse("R meshes/actors/character/animations/female/chair_frontentervar1.hkx offset=-25.797,-0.000,0.000 duration=3.8 extracted=no\nR meshes/actors/character/animations/bed_rightenter.hkx offset=0.000,0.000,0.000 duration=6 extracted=no\n");
        assert_eq!(t.len(), 2);
        let c = "meshes/actors/character/animations/female/chair_frontentervar1.hkx";
        let o = t.start_offset(c, 0.0, false, 1.0);
        assert!((o[0] + 25.797).abs() < 1e-3 && o[1].abs() < 1e-3);
        let m = t.start_offset(c, 0.0, true, 1.0);
        assert!((m[0] - 25.797).abs() < 1e-3);
        // facing a quarter turn clockwise (+X becomes -Y): the local -25.8 along X goes to +Y
        let q = t.start_offset(c, core::f32::consts::FRAC_PI_2, false, 1.0);
        assert!(q[0].abs() < 1e-2 && (q[1] - 25.797).abs() < 1e-2, "{q:?}");
        assert_eq!(t.start_offset("meshes/actors/character/animations/bed_rightenter.hkx", 1.0, false, 1.0), [0.0, 0.0]);
        assert_eq!(t.start_offset("nothing.hkx", 1.0, false, 1.0), [0.0, 0.0]);
    }
}
