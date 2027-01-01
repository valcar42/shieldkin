//! A robust 3D convex hull in f64 (incremental, with a scale-relative tolerance). Rapier's own hull builder works in
//! f32 with absolute tolerances: on Skyrim's rock and debris hulls (100+ nearly coplanar points) its surface area
//! swings by 3-20% with the units the points happen to be in. The importer builds the hull here and hands Rapier the
//! finished triangles (`SharedShape::convex_mesh`), so a hull is the hull Havok's data describes.
//! Only + - * / and sqrt, in a fixed order: identical on every machine.

use crate::nif::{cross, dot, V3};
use std::collections::BTreeMap;

#[allow(dead_code)]
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

type I3 = [i128; 3];

fn isub(a: I3, b: I3) -> I3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn icross(a: I3, b: I3) -> I3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn idot(a: I3, b: I3) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
/// > 0 when d is on the side of triangle (a, b, c) its counter-clockwise normal points to. Exact.
fn orient(a: I3, b: I3, c: I3, d: I3) -> i128 {
    idot(icross(isub(b, a), isub(c, a)), isub(d, a))
}

/// The hull's vertices (a subset of `pts`) and outward-wound triangles (counter-clockwise seen from outside); None
/// for fewer than 4 points or a flat set. The points are snapped to a 2^-24 grid of their own extent (a relative
/// error of 6e-8, below f32's own) so that every orientation test is exact in i128: no tolerance, no folded faces.
pub fn convex_hull(pts: &[V3]) -> Option<(Vec<V3>, Vec<[u32; 3]>)> {
    if pts.len() < 4 || pts.iter().flatten().any(|c| !c.is_finite()) {
        return None;
    }
    let (mut lo, mut hi) = (pts[0], pts[0]);
    for p in pts {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let size = (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f64::max);
    if size <= 0.0 {
        return None;
    }
    let scale = 16_777_216.0 / size;
    // snapped points, first of each distinct grid point (input order)
    let mut seen = std::collections::BTreeSet::new();
    let mut ip: Vec<I3> = vec![];
    let mut orig: Vec<V3> = vec![];
    for p in pts {
        let q = [((p[0] - lo[0]) * scale).round() as i128, ((p[1] - lo[1]) * scale).round() as i128, ((p[2] - lo[2]) * scale).round() as i128];
        if seen.insert(q) {
            ip.push(q);
            orig.push(*p);
        }
    }
    if ip.len() < 4 {
        return None;
    }
    // the initial tetrahedron
    let i0 = (0..ip.len()).min_by_key(|&i| (ip[i][0], ip[i][1], ip[i][2])).unwrap();
    let i1 = (0..ip.len()).max_by_key(|&i| (idot(isub(ip[i], ip[i0]), isub(ip[i], ip[i0])), std::cmp::Reverse(i))).unwrap();
    let c2 = |i: usize| {
        let c = icross(isub(ip[i1], ip[i0]), isub(ip[i], ip[i0]));
        idot(c, c)
    };
    let i2 = (0..ip.len()).max_by_key(|&i| (c2(i), std::cmp::Reverse(i))).unwrap();
    if c2(i2) == 0 {
        return None;
    }
    let o3 = |i: usize| orient(ip[i0], ip[i1], ip[i2], ip[i]).abs();
    let i3 = (0..ip.len()).max_by_key(|&i| (o3(i), std::cmp::Reverse(i))).unwrap();
    if o3(i3) == 0 {
        return None;
    }
    let mut faces: Vec<[usize; 3]> = vec![];
    // (outward = away from the fourth vertex)
    for (a, b, c, d) in [(i0, i1, i2, i3), (i0, i1, i3, i2), (i0, i2, i3, i1), (i1, i2, i3, i0)] {
        if orient(ip[a], ip[b], ip[c], ip[d]) > 0 {
            faces.push([a, c, b]);
        } else {
            faces.push([a, b, c]);
        }
    }
    for p in 0..ip.len() {
        if [i0, i1, i2, i3].contains(&p) {
            continue;
        }
        let visible: Vec<bool> = faces.iter().map(|f| orient(ip[f[0]], ip[f[1]], ip[f[2]], ip[p]) > 0).collect();
        if !visible.iter().any(|&v| v) {
            continue;
        }
        // the horizon: edges of visible faces whose reverse belongs to a hidden face
        let mut edges: BTreeMap<(usize, usize), bool> = BTreeMap::new();
        for (f, &vis) in faces.iter().zip(&visible) {
            for e in 0..3 {
                edges.insert((f[e], f[(e + 1) % 3]), vis);
            }
        }
        let mut next: Vec<[usize; 3]> = faces.iter().zip(&visible).filter(|(_, &v)| !v).map(|(f, _)| *f).collect();
        for (&(a, b), &vis) in &edges {
            if vis && edges.get(&(b, a)) == Some(&false) {
                next.push([a, b, p]);
            }
        }
        faces = next;
    }
    // compact the vertices in first-use order
    let mut map: BTreeMap<usize, u32> = BTreeMap::new();
    let mut verts = vec![];
    let mut tris = vec![];
    for f in &faces {
        let mut t = [0u32; 3];
        for (k, &i) in f.iter().enumerate() {
            t[k] = *map.entry(i).or_insert_with(|| {
                verts.push(orig[i]);
                (verts.len() - 1) as u32
            });
        }
        tris.push(t);
    }
    Some((verts, tris))
}

pub fn area_volume(verts: &[V3], tris: &[[u32; 3]]) -> (f64, f64) {
    let (mut a, mut v) = (0.0, 0.0);
    for t in tris {
        let (p, q, r) = (verts[t[0] as usize], verts[t[1] as usize], verts[t[2] as usize]);
        let c = cross(sub(q, p), sub(r, p));
        a += 0.5 * dot(c, c).sqrt();
        v += dot(p, cross(q, r)) / 6.0;
    }
    (a, v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(k: f64) -> Vec<V3> {
        let mut c = vec![];
        for x in [0.0, k] {
            for y in [0.0, k] {
                for z in [0.0, k] {
                    c.push([x, y, z]);
                }
            }
        }
        c
    }

    #[test]
    fn cube_has_exact_area_and_volume_at_any_scale() {
        for k in [1e-3, 1.0, 70.0, 1e4] {
            let mut pts = cube(k);
            pts.push([k * 0.5, k * 0.5, k * 0.5]); // inside
            pts.push([k * 0.5, k * 0.5, 0.0]); // on a face
            let (v, t) = convex_hull(&pts).unwrap();
            let (a, vol) = area_volume(&v, &t);
            assert!((a - 6.0 * k * k).abs() < 1e-9 * k * k, "k={k} area {a}");
            assert!((vol - k * k * k).abs() < 1e-9 * k * k * k, "k={k} volume {vol}");
        }
    }

    #[test]
    fn near_coplanar_cloud_is_scale_free() {
        // a flattened, jittered sphere-ish cloud: the area must not depend on the units
        let mut pts = vec![];
        let mut s = 12345u64;
        let mut r = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 33) as f64) / (1u64 << 31) as f64 - 0.5
        };
        for _ in 0..160 {
            let (x, y, z) = (r(), r(), r());
            let l = (x * x + y * y + z * z).sqrt().max(1e-6);
            pts.push([x / l, y / l, z / l * 0.3 + 1e-4 * r()]);
        }
        let (v0, t0) = convex_hull(&pts).unwrap();
        let (a0, w0) = area_volume(&v0, &t0);
        for k in [0.01, 70.0, 1000.0] {
            let sc: Vec<V3> = pts.iter().map(|p| [p[0] * k, p[1] * k, p[2] * k]).collect();
            let (v, t) = convex_hull(&sc).unwrap();
            let (a, w) = area_volume(&v, &t);
            assert!((a / (k * k) - a0).abs() < 1e-9 * a0, "k={k}: {} vs {a0}", a / (k * k));
            assert!((w / (k * k * k) - w0).abs() < 1e-9 * w0);
        }
        // every input point is inside or on the hull
        for p in &pts {
            for t in &t0 {
                let (a, b, c) = (v0[t[0] as usize], v0[t[1] as usize], v0[t[2] as usize]);
                let n = cross(sub(b, a), sub(c, a));
                assert!(dot(n, sub(*p, a)) <= 1e-7 * dot(n, n).sqrt());
            }
        }
    }

    #[test]
    fn flat_or_tiny_sets_are_none() {
        assert!(convex_hull(&[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]]).is_none());
        assert!(convex_hull(&[[0.0; 3]; 5]).is_none());
        assert!(convex_hull(&cube(1.0)[..3]).is_none());
    }
}
