//! The smoother's helper nodes near a start or goal that is close to a boundary edge: `FUN_141180060` (SE n/a) with the boundary
//! query `FUN_141105770` / `FUN_141110430`, the free-direction finder `FUN_141184070` and its pieces (`FUN_141145530`,
//! `FUN_1411452D0`, the interval sort `FUN_1411826C0` / `FUN_1411827B0` with comparator `FUN_141182450`, `FUN_141184BB0`,
//! `FUN_141183FD0`). docs/re/AI.md 7.2.
//!
//! The boundary edges within the circle round the point (radius = actor radius + 5, heights -64..+180) each block an arc of
//! directions; the arcs are merged, and the middle of the widest free gap is the direction in which the actor can step away from
//! the walls. Three decoy nodes (kind 8 for the start, 9 for the goal) go along it at a third of the radius each, and two nodes
//! (kind 6 / 7) go to either side of the nearest boundary point.
use super::mesh::NavSet;
use super::smooth::keep_turning_pub as keep_turning;

pub struct Boundary {
    pub mesh: usize,
    pub tri: u16,
    pub edge: u32,
    pub cp: [f32; 3],
}

/// `FUN_141105770`: the boundary edges (edge value -1) of `mesh` within `r` (2D, to the closest point on the edge) of `p`, with the
/// closest point between `down` below and `up` above `p`, nearest first (equal distances: the engine's binary-search position).
pub fn boundary_edges(set: &NavSet, mesh: usize, p: [f32; 3], r: f32, down: f32, up: f32) -> Vec<Boundary> {
    let m = &set.meshes[mesh];
    let g = &m.grid;
    let mut tris: Vec<u16> = Vec::new();
    if g.divisor > 0 && !g.cells.is_empty() {
        let r2 = r * 1.4142135;
        let (lo, hi) = ([p[0] - r2, p[1] - r2], [p[0] + r2, p[1] + r2]);
        let idx = |v: f32, mn: f32, cell: f32| -> i32 { ((v - mn) * (1.0 / cell)).floor() as i32 };
        let div = g.divisor as i32;
        let clamp = |i: i32| i.max(0).min(div - 1);
        let (x0, y0) = (clamp(idx(lo[0], g.min[0], g.cell[0])), clamp(idx(lo[1], g.min[1], g.cell[1])));
        let (x1, y1) = (clamp(((1.0 / g.cell[0]) * (hi[0] - g.min[0])).floor() as i32), clamp(((1.0 / g.cell[1]) * (hi[1] - g.min[1])).floor() as i32));
        for iy in y0..=y1 {
            for ix in x0..=x1 {
                tris.extend_from_slice(&g.cells[(div * iy + ix) as usize]);
            }
        }
        tris.sort_unstable();
        tris.dedup();
    }
    let mut out: Vec<(f32, Boundary)> = Vec::new();
    for t in tris {
        let Some(tri) = m.tris.get(t as usize) else { continue };
        for k in 0..3usize {
            if tri.e[k] != -1 {
                continue;
            }
            let a = m.verts[tri.v[k] as usize];
            let b = m.verts[tri.v[(k + 1) % 3] as usize];
            let (f5, f6) = (b[1] - a[1], b[2] - a[2]);
            let f4 = b[0] - a[0];
            let dot = (p[1] - a[1]) * f5 + (p[0] - a[0]) * f4 + (p[2] - a[2]) * f6;
            let cp = if dot <= 0.0 {
                a
            } else {
                let len2 = f4 * f4 + f5 * f5 + f6 * f6;
                if len2 <= dot { b } else { let u = dot / len2; [f4 * u + a[0], f5 * u + a[1], f6 * u + a[2]] }
            };
            let d2 = (cp[1] - p[1]) * (cp[1] - p[1]) + (cp[0] - p[0]) * (cp[0] - p[0]);
            if d2 <= r * r && -down < cp[2] - p[2] && cp[2] - p[2] < up {
                // FUN_14110F580: binary search for the position
                let (mut lo, mut hi) = (0i32, out.len() as i32 - 1);
                let mut found: Option<usize> = None;
                while lo <= hi && found.is_none() {
                    let mid = ((hi - lo) >> 1) + lo;
                    let v = out[mid as usize].0;
                    if v < d2 { lo = mid + 1 } else if d2 < v { hi = mid - 1 } else { found = Some(mid as usize) }
                }
                let at = found.unwrap_or(lo as usize);
                out.insert(at, (d2, Boundary { mesh, tri: t, edge: k as u32, cp }));
            }
        }
    }
    out.into_iter().map(|(_, b)| b).collect()
}

/// `FUN_1411452D0` + `FUN_141145530`: how the segment a-b meets the circle (x, y, _, r): the type (0 none, 1 only b's side
/// enters, 2 only a's, 4 both, 5 the segment is inside) and the two intersection directions with their parameters.
struct Clip {
    ty: i32,
    p1: [f32; 2],
    p2: [f32; 2],
}

fn clip(c: [f32; 4], a: [f32; 3], b: [f32; 3]) -> Clip {
    let none = Clip { ty: 0, p1: [0.0; 2], p2: [0.0; 2] };
    if !(0.001 <= c[3]) {
        return none;
    }
    let inv = 1.0 / c[3];
    let mut f8 = (a[0] - c[0]) * inv;
    let f6 = (a[1] - c[1]) * inv;
    let f9 = (b[0] - c[0]) * inv - f8;
    let f10 = (b[1] - c[1]) * inv - f6;
    let swapped = f9.abs() < f10.abs();
    let (mut f4, f3, f12);
    if swapped {
        f4 = f8;
        f8 = f6;
        f3 = f10;
        f12 = f9;
    } else {
        f4 = f6;
        f3 = f9;
        f12 = f10;
    }
    let f5 = 1.0 / f3;
    let f12 = f5 * f12;
    f4 -= f8 * f12;
    let f6b = f12 * f12 + 1.0;
    let f11 = f6b - f4 * f4;
    let mut ty = 0;
    let (mut p1, mut p2) = ([0.0f32; 2], [0.0f32; 2]);
    let (mut t1, mut t2) = (0.0f32, 0.0f32);
    let mut circ = false;
    if -0.001 <= f11 {
        circ = true;
        let f6i = 1.0 / f6b;
        if 0.001 <= f11 {
            ty = 4;
            let s = f11.sqrt();
            let f7 = (f4 - s * f12) * f6i;
            let f14 = (s - f4 * f12) * f6i;
            let f13 = (s * f12 + f4) * f6i;
            let f6c = (-(f4 * f12) - s) * f6i;
            if 0.0 <= f3 {
                p1 = [f6c, f7];
                p2 = [f14, f13];
            } else {
                p1 = [f14, f13];
                p2 = [f6c, f7];
            }
            t1 = (p1[0] - f8) * f5;
            t2 = (p2[0] - f8) * f5;
        } else {
            ty = 3;
            let f3b = -(f4 * f12 * f6i);
            p1 = [f3b, f6i * f4];
            t1 = (f3b - f8) * f5;
        }
    }
    if swapped {
        p1.swap(0, 1);
        p2.swap(0, 1);
    }
    if !circ {
        return none;
    }
    // FUN_141145530
    let ok = |t: f32| !(t < -0.001 || 1.001 < t);
    if ty == 3 {
        return if ok(t1) { Clip { ty: 3, p1, p2 } } else { none };
    }
    let (b2, b3) = (ok(t1), ok(t2));
    if b2 || b3 {
        if b2 {
            return Clip { ty: if b3 { 4 } else { 2 }, p1, p2 };
        }
        return Clip { ty: 1, p1: p2, p2 };
    }
    let inside = (a[0] + -c[0]) * (a[0] + -c[0]) + (a[1] + -c[1]) * (a[1] + -c[1]) < c[3] * c[3];
    Clip { ty: if inside { 5 } else { 0 }, p1, p2 }
}

fn unit(x: f32, y: f32) -> [f32; 2] {
    let l = (x * x + y * y).sqrt();
    if l <= 1e-6 { [0.0, 0.0] } else { let i = 1.0 / l; [x * i, y * i] }
}

/// The angular sector code the engine uses: 0..3 by quadrant of (x, y).
fn code(x: f32, y: f32) -> u32 {
    let mut c = 0;
    if y < 0.0 {
        c = 3;
    }
    if x < 0.0 {
        c ^= 1;
    }
    c
}

/// `FUN_141182450`: order two arcs by their start direction.
fn cmp(x: &[f32; 5], y: &[f32; 5]) -> i32 {
    let (cx, cy) = (code(x[0], x[1]), code(y[0], y[1]));
    if cx < cy {
        return 1;
    }
    if cx > cy {
        return -1;
    }
    if cx == 0 || cx == 3 {
        if x[1] < y[1] { return 1 }
        if x[1] > y[1] { return -1 }
    } else {
        if x[1] > y[1] { return 1 }
        if x[1] < y[1] { return -1 }
    }
    0
}

/// `FUN_1411826C0`: the partition of the engine's quicksort (pivot at `lo`, returns the pivot's final index).
fn partition(a: &mut [[f32; 5]], lo: usize, mut hi: usize) -> usize {
    let mut i = lo;
    let pivot = a[lo];
    if lo < hi {
        'outer: loop {
            while cmp(&a[hi], &pivot) < 1 {
                while cmp(&a[i], &pivot) < 1 {
                    i += 1;
                    if hi <= i {
                        break 'outer;
                    }
                }
                a.swap(i, hi);
            }
            hi -= 1;
            if i >= hi {
                break;
            }
        }
    }
    a.swap(lo, hi);
    hi
}

/// `FUN_1411827B0`.
fn qsort(a: &mut [[f32; 5]], mut lo: usize, hi: usize) {
    loop {
        if hi <= lo {
            return;
        }
        let p = partition(a, lo, hi);
        if p != 0 {
            qsort(a, lo, p - 1);
        }
        if a.len() - 1 <= p {
            break;
        }
        lo = p + 1;
    }
}

/// `FUN_141183FD0`: normalise (x + 1, y) with the engine's reciprocal square root (bit trick plus one Newton step).
fn half_angle(v: [f32; 2]) -> [f32; 2] {
    let (x, y) = (v[0] + 1.0, v[1]);
    let s = y * y + x * x;
    let i = 0x5f37_59dfu32.wrapping_sub(((s.to_bits() as i32) >> 1) as u32);
    let f = f32::from_bits(i);
    let f = (1.5 - s * 0.5 * f * f) * f;
    if 0.0001 <= f { [f * x, f * y] } else { [0.0, 1.0] }
}

/// `FUN_141184BB0`: the direction in the middle of the free gap from arc end `g[2..4]`... (g = a.x, a.y, b.x, b.y, flag).
fn gap_middle(g: &[f32; 5]) -> [f32; 2] {
    let (ax, ay, bx, by) = (g[0], g[1], g[2], g[3]);
    let mut o = [by * ay + bx * ax, by * ax - bx * ay];
    let u = code(o[0], o[1]);
    o = half_angle(o);
    // flag != 0: rotate half a turn when the gap is under 180 degrees (sector code <= 1)
    let rotate = if g[4] == 0.0 { 1 < u } else { !(1 < u) };
    if rotate {
        let t = o[0];
        o = [-1.0 * t - 0.0 * o[1], -1.0 * o[1] + 0.0 * t];
    }
    let t = o[0];
    [t * ax - o[1] * ay, t * ay + o[1] * ax]
}

/// `FUN_141184070`: the unit direction away from the walls round `p` (radius `r`), or None when the arcs close the circle or there
/// are none.
pub fn free_direction(set: &NavSet, bound: &[Boundary], p: [f32; 3], r: f32) -> Option<[f32; 2]> {
    let mut arcs: Vec<[f32; 5]> = Vec::new();
    for b in bound {
        let m = &set.meshes[b.mesh];
        let tri = &m.tris[b.tri as usize];
        let a = m.verts[tri.v[b.edge as usize] as usize];
        let bb = m.verts[tri.v[(b.edge as usize + 1) % 3] as usize];
        if !(0.0 < (bb[0] - p[0]) * (bb[1] - a[1]) - (bb[0] - a[0]) * (bb[1] - p[1])) {
            continue;
        }
        let c = clip([p[0], p[1], p[2], r], a, bb);
        let dir_a = unit(a[0] - p[0], a[1] - p[1]);
        let dir_b = unit(bb[0] - p[0], bb[1] - p[1]);
        let e = match c.ty {
            1 => [c.p1[0], c.p1[1], dir_a[0], dir_a[1], 1.0],
            2 => [dir_b[0], dir_b[1], c.p1[0], c.p1[1], 1.0],
            4 => [c.p2[0], c.p2[1], c.p1[0], c.p1[1], 1.0],
            5 => [dir_b[0], dir_b[1], dir_a[0], dir_a[1], 1.0],
            _ => continue,
        };
        arcs.push(e);
    }
    if arcs.is_empty() {
        return None;
    }
    // merge overlapping arcs until nothing changes (FUN_141184070's main loop)
    let mut go = true;
    let mut closed = false;
    while go {
        let mut changed = false;
        let mut i = 0usize;
        while i < arcs.len() && go {
            let mut j = i + 1;
            while j < arcs.len() && go {
                let li = arcs[i];
                let lj = arcs[j];
                let c7 = keep_turning(&li, [lj[0], lj[1]]);
                let c8 = keep_turning(&li, [lj[2], lj[3]]);
                let mut remove = false;
                if !c7 {
                    if c8 {
                        arcs[i][0] = lj[0];
                        arcs[i][1] = lj[1];
                        remove = true;
                    }
                } else if !c8 {
                    arcs[i][2] = lj[2];
                    arcs[i][3] = lj[3];
                    remove = true;
                } else {
                    let (fa, fb) = (li[1], li[0]);
                    let c19 = lj[1] * fb - lj[0] * fa;
                    let c18 = lj[3] * fb - lj[2] * fa;
                    let mut u13: u32 = if c19 < 0.0 { 3 } else { 0 };
                    if lj[0] * fb + lj[1] * fa < 0.0 {
                        u13 ^= 1;
                    }
                    let mut u14: u32 = if c18 < 0.0 { 3 } else { 0 };
                    if lj[2] * fb + lj[3] * fa < 0.0 {
                        u14 ^= 1;
                    }
                    if u13 < u14 || (u13 == u14 && (((u13 == 0 || u13 == 3) && c19 < c18) || (u13.wrapping_sub(1) < 2 && c18 < c19))) {
                        closed = true;
                        go = false;
                        continue;
                    }
                    remove = true;
                }
                if remove {
                    arcs.remove(j);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        if closed {
            return None;
        }
        if !changed {
            break;
        }
    }
    if arcs.len() > 1 {
        let n = arcs.len();
        let p = partition(&mut arcs, 0, n - 1);
        if p != 0 {
            qsort(&mut arcs, 0, p - 1);
        }
        if p < n - 1 {
            qsort(&mut arcs, p + 1, n - 1);
        }
    }
    // the free gaps between consecutive arcs, and the one wrapping round
    let n = arcs.len();
    let mut gaps: Vec<[f32; 5]> = Vec::new();
    for k in 0..n.saturating_sub(1) {
        gaps.push([arcs[k][2], arcs[k][3], arcs[k + 1][0], arcs[k + 1][1], 1.0]);
    }
    gaps.push([arcs[n - 1][2], arcs[n - 1][3], arcs[0][0], arcs[0][1], 1.0]);
    // the widest: by sector, then by cross
    let (mut best_cross, mut best_dot) = (0.0f32, 1.0f32);
    let mut best: Option<usize> = None;
    for (gi, g) in gaps.iter().enumerate() {
        let dot = g[2] * g[0] + g[3] * g[1];
        let cross = g[2] * g[1] - g[3] * g[0];
        let u13 = code2(cross, dot);
        let u14 = code2(best_cross, best_dot);
        if u14 < u13 || (u13 == u14 && (((u13 == 0 || u13 == 3) && best_cross < cross) || (u13.wrapping_sub(1) < 2 && cross < best_cross))) {
            best_cross = cross;
            best_dot = dot;
            best = Some(gi);
        }
    }
    best.map(|gi| gap_middle(&gaps[gi]))
}

fn code2(cross: f32, dot: f32) -> u32 {
    let mut u = if cross < 0.0 { 3 } else { 0 };
    if dot < 0.0 {
        u ^= 1;
    }
    u
}
