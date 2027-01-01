//! Which triangle a point is on: `FUN_14112cb90` (SE n/a, 0x14112CB90) over the mesh's grid, with the point-in-triangle test
//! `FUN_141143300` and the grid cell lookup `FUN_1411270c0`. docs/re/AI.md 7.2.
use super::mesh::{Grid, NavMesh};

/// A triangle within this vertical distance of the point ends the scan (0x14112CB90: `local_res8 < 40.0`).
pub const SNAP_Z: f32 = 40.0;
/// Triangles with flag bit 5 are never a start or goal triangle (0x14112CB90: `>> 5 & 1 == 0`).
pub const NOT_A_ENDPOINT: u32 = 1 << 5;

/// `FUN_1411270c0`: the triangles in the grid cell the point falls in, or none outside the grid box.
pub fn cell_tris<'a>(g: &'a Grid, x: f32, y: f32) -> &'a [u16] {
    if g.divisor == 0 || g.cells.is_empty() {
        return &[];
    }
    if !(g.min[0] <= x && x <= g.max[0]) || !(g.min[1] <= y && y <= g.max[1]) {
        return &[];
    }
    let div = g.divisor;
    let tx = (x - g.min[0]) / g.cell[0];
    let ty = (y - g.min[1]) / g.cell[1];
    let mut ix = tx.floor() as i64 as u32;
    let mut iy = ty.floor() as i64 as u32;
    if div <= ix {
        ix = div - 1;
    }
    if div <= iy {
        iy = div - 1;
    }
    g.cells.get((div * iy + ix) as usize).map(|c| c.as_slice()).unwrap_or(&[])
}

/// `FUN_141143300`: is (x, y) inside the triangle (2D barycentric, edges inclusive); the interpolated z minus the
/// point's z. The operation order is the engine's.
pub fn point_in_tri(a: [f32; 3], b: [f32; 3], c: [f32; 3], p: [f32; 3]) -> Option<f32> {
    let d = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
    if d == 0.0 {
        return None;
    }
    let f7 = b[1] - p[1];
    let f9 = c[1] - p[1];
    let f6 = b[0] - p[0];
    let f8 = c[0] - p[0];
    let inv = 1.0 / d;
    let wa = (f9 * f6 - f7 * f8) * inv;
    if !(0.0 <= wa) {
        return None;
    }
    let wb = ((a[1] - p[1]) * f8 - (a[0] - p[0]) * f9) * inv;
    if !(0.0 <= wb) {
        return None;
    }
    let wc = ((a[0] - p[0]) * f7 - (a[1] - p[1]) * f6) * inv;
    if !(0.0 <= wc) {
        return None;
    }
    let dz = (wb * b[2] + wa * a[2] + wc * c[2]) - p[2];
    (dz <= f32::MAX && -f32::MAX <= dz).then_some(dz)
}

/// `FUN_14112cb90`: the triangle of `m` under `p` with the smallest |dz|, scanning the grid cell's list in order and
/// stopping at the first within `SNAP_Z`. Returns (triangle, |dz|).
pub fn find_tri(m: &NavMesh, p: [f32; 3]) -> Option<(u16, f32)> {
    let mut best = f32::MAX;
    let mut at: Option<u16> = None;
    for &t in cell_tris(&m.grid, p[0], p[1]) {
        let tri = match m.tris.get(t as usize) {
            Some(t) => t,
            None => continue,
        };
        if tri.bits() & NOT_A_ENDPOINT != 0 {
            continue;
        }
        let v = |i: usize| m.verts[tri.v[i] as usize];
        if let Some(dz) = point_in_tri(v(0), v(1), v(2), p) {
            let dz = dz.abs();
            if dz < best {
                best = dz;
                at = Some(t);
                if dz < SNAP_Z {
                    break;
                }
            }
        }
    }
    at.map(|t| (t, best))
}

/// Squared distance from `p` to the closest point of triangle `abc` (3D; the regions-of-the-plane method, f32).
pub fn tri_dist2(a: [f32; 3], b: [f32; 3], c: [f32; 3], p: [f32; 3]) -> f32 {
    let sub = |u: [f32; 3], v: [f32; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
    let dot = |u: [f32; 3], v: [f32; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let at = |o: [f32; 3], d: [f32; 3], s: f32| [o[0] + d[0] * s, o[1] + d[1] * s, o[2] + d[2] * s];
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    let q = if d1 <= 0.0 && d2 <= 0.0 {
        a
    } else {
        let bp = sub(p, b);
        let (d3, d4) = (dot(ab, bp), dot(ac, bp));
        if d3 >= 0.0 && d4 <= d3 {
            b
        } else if d1 * d4 - d3 * d2 <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            at(a, ab, d1 / (d1 - d3))
        } else {
            let cp = sub(p, c);
            let (d5, d6) = (dot(ab, cp), dot(ac, cp));
            if d6 >= 0.0 && d5 <= d6 {
                c
            } else if d5 * d2 - d1 * d6 <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
                at(a, ac, d2 / (d2 - d6))
            } else if d3 * d6 - d5 * d4 <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
                at(b, sub(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6)))
            } else {
                let va = d3 * d6 - d5 * d4;
                let vb = d5 * d2 - d1 * d6;
                let vc = d1 * d4 - d3 * d2;
                let den = 1.0 / (va + vb + vc);
                let (v, w) = (vb * den, vc * den);
                [a[0] + ab[0] * v + ac[0] * w, a[1] + ab[1] * v + ac[1] * w, a[2] + ab[2] * v + ac[2] * w]
            }
        }
    };
    let d = sub(p, q);
    dot(d, d)
}

/// The step of `FUN_141102C20` that takes the nearest mesh: the triangle of `m` closest to `p` in 3D (not flag-bit-5 ones) and its squared distance
/// (`FUN_141136130`).
pub fn nearest_tri(m: &NavMesh, p: [f32; 3]) -> Option<(u16, f32)> {
    let mut best: Option<(u16, f32)> = None;
    for (t, tri) in m.tris.iter().enumerate() {
        if tri.bits() & NOT_A_ENDPOINT != 0 {
            continue;
        }
        let v = |i: usize| m.verts[tri.v[i] as usize];
        let d2 = tri_dist2(v(0), v(1), v(2), p);
        if best.map_or(true, |b| d2 < b.1) {
            best = Some((t as u16, d2));
        }
    }
    best
}
