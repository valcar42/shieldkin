//! Sections (docs/re/AI.md 7.3.2): where the triangle path crosses a type-2 link or changes between water and land, the smoother
//! (`FUN_14110A7F0`) does not smooth through it. At each such edge (`FUN_14110C070`) it finds a point on the edge on each side that
//! a body of the request's radius can stand on (`FUN_14110B0C0`, accepted by `FUN_141112E00`), ends the section there and starts the next
//! at the point across, smooths each section by itself and joins the results. When no valid point is found the edge is NOT a break and the
//! path is smoothed through it.
use super::mesh::NavSet;
use super::ray::{across, walk, At, Rules};

const NONE: u32 = 0xFFFF_FFFF;

/// A section break: the end of the section before (on this side of the edge) and the start of the one after (across it).
#[derive(Clone, Copy, Debug)]
pub struct Break {
    pub a: At,
    pub b: At,
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn edge_verts(set: &NavSet, mesh: usize, tri: u16, k: u32) -> ([f32; 3], [f32; 3]) {
    let m = &set.meshes[mesh];
    let t = &m.tris[tri as usize];
    (m.verts[t.v[k as usize % 3] as usize], m.verts[t.v[(k as usize + 1) % 3] as usize])
}

/// `FUN_14112C080`: the unit normal of a triangle (zero for a degenerate one), in the engine's component order.
fn normal(set: &NavSet, mesh: usize, tri: u16) -> [f32; 3] {
    let m = &set.meshes[mesh];
    let t = &m.tris[tri as usize];
    let (v0, v1, v2) = (m.verts[t.v[0] as usize], m.verts[t.v[1] as usize], m.verts[t.v[2] as usize]);
    let (f7, f11, f6, f8, f10, f9) = (v1[2] - v0[2], v2[1] - v0[1], v2[2] - v0[2], v2[0] - v0[0], v1[0] - v0[0], v1[1] - v0[1]);
    let f12 = f8 * f7 - f6 * f10;
    let f13 = f6 * f9 - f11 * f7;
    let f7b = f11 * f10 - f8 * f9;
    let l = (f12 * f12 + f13 * f13 + f7b * f7b).sqrt();
    if l <= 1e-6 {
        [0.0; 3]
    } else {
        let i = 1.0 / l;
        [i * f13, f12 * i, f7b * i]
    }
}

/// `FUN_141144020` with the caller's default: where along the edge a-b the line c1-c2 crosses it, 0.5 when it is parallel or crosses outside.
fn cross_t(a: [f32; 3], b: [f32; 3], c1: [f32; 3], c2: [f32; 3]) -> f32 {
    let den = (b[1] - a[1]) * (c2[0] - c1[0]) - (b[0] - a[0]) * (c2[1] - c1[1]);
    if den != 0.0 {
        let t = ((a[0] - c1[0]) * (c2[1] - c1[1]) - (a[1] - c1[1]) * (c2[0] - c1[0])) / den;
        if (0.0..=1.0).contains(&t) {
            return t;
        }
    }
    0.5
}

/// `FUN_14110EAD0`: walk from a place straight to a point, through every kind of link, to the place it ends on.
fn walk_free(set: &NavSet, start: At, to: [f32; 3]) -> Option<At> {
    let r = Rules { centre: false, large: false, bit5: true, bit4: true, required: 0, forbidden: 0, any_link: true };
    walk(set, start, to, &r).ok()
}

/// `FUN_141112E00`: can a body of this clearance stand at the candidate? Six walks: out to either side across the edge (the second from
/// where the first ended), and along the edge both ways with a side leg of 1.5 clearances from each end. The place the first one ended on is
/// the result.
fn stands_at(set: &NavSet, c: At, dir: [f32; 3], lat: [f32; 3], clear: f32) -> Option<At> {
    let p = c.pos;
    let q1 = [lat[0] * clear + p[0], lat[1] * clear + p[1], lat[2] * clear + p[2]];
    let o1 = walk_free(set, c, q1)?;
    let q2 = [lat[0] * clear + q1[0], lat[1] * clear + q1[1], lat[2] * clear + q1[2]];
    walk_free(set, o1, q2)?;
    let d = [dir[0] * clear, dir[1] * clear, dir[2] * clear];
    let p3 = [p[0] - d[0], p[1] - d[1], p[2] - d[2]];
    let p4 = [p[0] + d[0], p[1] + d[1], p[2] + d[2]];
    let o3 = walk_free(set, c, p3)?;
    let o4 = walk_free(set, c, p4)?;
    let k = clear * 1.5;
    let a = [lat[0] * k + p3[0], lat[1] * k + p3[1], lat[2] * k + p3[2]];
    let b = [lat[0] * k + p4[0], lat[1] * k + p4[1], lat[2] * k + p4[2]];
    walk_free(set, o3, a)?;
    walk_free(set, o4, b)?;
    Some(o1)
}

/// `FUN_14110B0C0`: a standing point on edge `k` of the triangle, as near fraction `t` as there is one: the point itself first, then
/// points `clear / length` apart toward the start and toward the end alternately, each nudged 0.1% toward the triangle's centre.
pub fn edge_point(set: &NavSet, mesh: usize, tri: u16, k: u32, t: f32, clear: f32) -> Option<At> {
    let (a, b) = edge_verts(set, mesh, tri, k);
    let d = sub(b, a);
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if !(0.1 < len) {
        return None;
    }
    let inv = 1.0 / len;
    let dir = [d[0] * inv, d[1] * inv, d[2] * inv];
    let n = normal(set, mesh, tri);
    // normal x direction, stored (x, y, z) as the engine does
    let lat = [n[1] * dir[2] - n[2] * dir[1], n[2] * dir[0] - n[0] * dir[2], n[0] * dir[1] - n[1] * dir[0]];
    let c = set.meshes[mesh].centroid(tri);
    let at = |f: f32| [d[0] * f + a[0], d[1] * f + a[1], d[2] * f + a[2]];
    let nudge = |p: [f32; 3]| [(c[0] - p[0]) * 0.001 + p[0], (c[1] - p[1]) * 0.001 + p[1], (c[2] - p[2]) * 0.001 + p[2]];
    let mut toward_start = Vec::new();
    let mut f = t;
    loop {
        f -= clear / len;
        if !(0.0 <= f) {
            break;
        }
        toward_start.push(at(f));
    }
    let mut toward_end = Vec::new();
    let mut g = t;
    loop {
        g = clear / len + g;
        if !(g <= 1.0) {
            break;
        }
        toward_end.push(at(g));
    }
    let mut cands = vec![nudge(at(t))];
    let both = toward_start.len().min(toward_end.len());
    for i in 0..both {
        cands.push(nudge(toward_start[i]));
        cands.push(nudge(toward_end[i]));
    }
    for p in toward_start.iter().skip(both).chain(toward_end.iter().skip(both)) {
        cands.push(nudge(*p));
    }
    cands.into_iter().find_map(|p| stands_at(set, At { mesh, tri, entered: k, pos: p }, dir, lat, clear))
}

/// `FUN_14110C070`: is the crossing from triangle `a` to triangle `b` by edge `k` of `a` a section break, and where are its two points?
pub fn section_break(set: &NavSet, a: (usize, u16), k: u32, b: (usize, u16), clear: f32) -> Option<Break> {
    let (am, at) = (&set.meshes[a.0], a.1);
    let tri = am.tris.get(at as usize)?;
    let link = if k < 3 && tri.flags >> k & 1 != 0 { am.links.get(tri.e[k as usize] as usize) } else { None };
    let type2 = link.map_or(false, |l| l.kind == 2);
    let water = (set.meshes[a.0].tris[a.1 as usize].bits() ^ set.meshes[b.0].tris[b.1 as usize].bits()) >> 9 & 1 != 0;
    if !(type2 || water) {
        return None;
    }
    let (va, vb) = edge_verts(set, a.0, a.1, k);
    let (c1, c2) = (am.centroid(at), set.meshes[b.0].centroid(b.1));
    let t1 = cross_t(va, vb, c1, c2);
    let (nm, nt, ne) = across(set, a.0, a.1, k as usize)?;
    let (fa, fb) = edge_verts(set, nm, nt, ne);
    let t2 = cross_t(fa, fb, c1, c2);
    let pa = edge_point(set, a.0, a.1, k, t1, clear)?;
    let pb = edge_point(set, nm, nt, ne, t2, clear)?;
    Some(Break { a: At { entered: NONE, ..pa }, b: At { entered: NONE, ..pb } })
}
