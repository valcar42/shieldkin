//! The close-point search: a start or goal that is not on the navmesh and not within the arrival radius of one.
//! `FUN_141150480` (SE 89252) tries the closest boundary edges in order (`path::closest_edges`) and keeps the first whose point
//! the actor can walk to: `FUN_141185330` (SE n/a) with `FUN_141185D00` (steps of max(radius, 32) along the line) and
//! `FUN_141185EF0` (one step), which cast two *rays* in the collision world (a `bhkPickData`, filter 0x3002A): level at 32
//! above the step must be clear, then a ray 288 (= 256 + 32) down from the end must hit ground. The collision world is the
//! sim's own (`CellWorld` on Rapier), standing in for Havok's; its layer filter is the character-blocking layers.
use super::astar::Place;
use super::mesh::NavSet;
use super::path::closest_edges;

/// A ray against what blocks a walking character: the fraction (0..1) of the first hit along a-b.
pub trait Probe {
    fn ray(&self, a: [f32; 3], b: [f32; 3]) -> Option<f32>;
}

/// +0xC0 of the search object: how far above the feet the rays run (default 32.0, 0x42000000).
const LIFT: f32 = 32.0;
/// +0xBC: how much further than the lift the ground ray goes down (256.0, 0x43800000).
const DROP: f32 = 256.0;
/// `FUN_141185D00`: the end must be within this of the goal height.
const END_DZ: f32 = 64.0;

/// `FUN_141185EF0`: one step from `a` to `b`; the ground point under `b` if the way is clear.
fn step(p: &dyn Probe, a: [f32; 3], b: [f32; 3]) -> Option<[f32; 3]> {
    let (a1, b1) = ([a[0], a[1], a[2] + LIFT], [b[0], b[1], b[2] + LIFT]);
    if p.ray(a1, b1).is_some() {
        return None;
    }
    let down = [b1[0], b1[1], b1[2] - (DROP + LIFT)];
    let f = p.ray(b1, down)?;
    Some([(down[0] - b1[0]) * f + b1[0], (down[1] - b1[1]) * f + b1[1], (down[2] - b1[2]) * f + b1[2]])
}

/// `FUN_141185D00`: walk from `a` to `b` in steps of `stride`, each following the ground.
pub fn reach(p: &dyn Probe, stride: f32, a: [f32; 3], b: [f32; 3]) -> bool {
    let (mut dx, mut dy) = (b[0] - a[0], b[1] - a[1]);
    let d = (dy * dy + dx * dx + (b[2] - a[2]) * (b[2] - a[2])).sqrt();
    if d <= 1e-6 {
        dx = 0.0;
        dy = 0.0;
    } else {
        dx *= 1.0 / d;
        dy *= 1.0 / d;
    }
    let n = (d / stride) as i32;
    let mut cur = a;
    let mut ok = true;
    let mut i = 0;
    while i < n {
        if !ok {
            break;
        }
        let to = [dx * stride + cur[0], dy * stride + cur[1], cur[2]];
        match step(p, cur, to) {
            Some(o) => {
                ok = true;
                cur = o;
            }
            None => ok = false,
        }
        i += 1;
    }
    if !ok {
        return false;
    }
    match step(p, cur, [b[0], b[1], cur[2]]) {
        Some(o) => (o[2] - b[2]).abs() < END_DZ,
        None => false,
    }
}

/// Which end is off the navmesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// the actor stands off the mesh: walk from it to the candidate
    Start,
    /// the destination is off the mesh: walk from the candidate to it
    Goal,
}

/// `FUN_141150480` / `FUN_141185330`: the first of the closest boundary edges (of `cands`, at most 10) that the point can
/// be walked to or from. The place is the edge point pulled 10% more toward its triangle's centre.
pub fn close_point(set: &NavSet, cands: &[usize], p: &dyn Probe, radius: f32, point: [f32; 3], end: End) -> Option<Place> {
    let stride = radius.max(32.0);
    for (pl, _, _) in closest_edges(set, cands, point, 10) {
        let ok = match end {
            End::Start => reach(p, stride, point, pl.pos),
            End::Goal => reach(p, stride, pl.pos, point),
        };
        if ok {
            let c = set.meshes[pl.mesh].centroid(pl.tri);
            let pos = [pl.pos[0] + (c[0] - pl.pos[0]) * 0.1, pl.pos[1] + (c[1] - pl.pos[1]) * 0.1, pl.pos[2] + (c[2] - pl.pos[2]) * 0.1];
            return Some(Place { mesh: pl.mesh, tri: pl.tri, pos });
        }
    }
    None
}
