//! The straight-line check the engine tries before any search (`bUseStraightLineCheckFirst`): a ray walked from triangle to
//! triangle across the navmesh, once down the middle and once down each side at 0.9 of the actor's radius. docs/re/AI.md 7.2.
//!
//! `FUN_1411523C0` builds the filter, `FUN_14110A0B0` the rays, `FUN_141153DA0` the three casts, `FUN_14110E2F0` is the centre
//! walker and `FUN_1411553B0` the side walker (the same walk with fewer stops); `FUN_14112EDF0` picks the edge the ray leaves
//! a triangle by (`FUN_141144900`, tolerance 1.0), `FUN_141129A00` the triangle across it and the edge it enters by.
use super::cost::{settings::PATHING_LARGE_ACTOR_RADIUS, Req};
use super::mesh::NavSet;

const NONE: u32 = 0xFFFF_FFFF;
/// Edge-crossing tolerance (FUN_14112EDF0 passes 0x3F800000).
const TOL: f32 = 1.0;
/// A walk gives up after this many triangles (0x14110E2F0: `uVar13 < 1000`).
const MAX_STEPS: u32 = 1000;

/// Where a ray is: a triangle, the edge it entered by (`NONE` at the start) and a point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct At {
    pub mesh: usize,
    pub tri: u16,
    pub entered: u32,
    pub pos: [f32; 3],
}

/// What the walk stops for.
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    /// the centre walker also stops at water triangles and at any link that is not type 0, and runs the filter below
    pub centre: bool,
    /// request radius >= fPathingLargeActorRadius: no triangle with flag bit 4
    pub large: bool,
    /// request flag bit 5 / bit 4 (side walker): without bit 5 no water (0x200) triangle; without bit 4 only water
    pub bit5: bool,
    pub bit4: bool,
    /// the straight-line filter (FUN_1411531F0): the entered triangle must have all of `required` and none of `forbidden`
    pub required: u32,
    pub forbidden: u32,
    /// the section walker (`FUN_14110EAD0`) goes through links of every type; the side walker stops at type 1
    pub any_link: bool,
}

impl Rules {
    pub fn from_req(req: &Req, centre: bool) -> Rules {
        let need = req.flags >> 4 & 1 == 0;
        let ban = req.flags >> 5 & 1 == 0 && req.flags >> 6 & 1 == 0;
        let large = PATHING_LARGE_ACTOR_RADIUS <= req.radius;
        // FUN_1411523C0: required = 0x200 if bit 4 is clear; forbidden = 0x200 if bits 5 and 6 are clear, |= 0x10 if radius > 80
        let mut forbidden = if ban { 0x200 } else { 0 };
        if PATHING_LARGE_ACTOR_RADIUS < req.radius {
            forbidden |= 0x10;
        }
        Rules { centre, large, bit5: req.flags >> 5 & 1 != 0, bit4: req.flags >> 4 & 1 != 0, required: if need { 0x200 } else { 0 }, forbidden, any_link: false }
    }
}

fn centroid_nudge(set: &NavSet, mesh: usize, tri: u16, p: [f32; 3]) -> [f32; 3] {
    let c = set.meshes[mesh].centroid(tri);
    [p[0] + (c[0] - p[0]) * 0.01, p[1] + (c[1] - p[1]) * 0.01, p[2] + (c[2] - p[2]) * 0.01]
}

/// `FUN_141144900`: does the segment a-b cross the edge c-d? Returns the hit point and the two "on the edge" flags.
fn seg_cross(a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3], tol: f32) -> Option<([f32; 3], bool, bool)> {
    let f10 = (a[0] - d[0]) * (b[1] - d[1]) - (b[0] - d[0]) * (a[1] - d[1]);
    let f8 = (a[0] - c[0]) * (b[1] - c[1]) - (a[1] - c[1]) * (b[0] - c[0]);
    let f11 = (c[0] - a[0]) * (d[1] - a[1]) - (c[1] - a[1]) * (d[0] - a[0]);
    let f9 = f8 * f10;
    let neg = -(tol * tol);
    let f10b = (f11 + f8) - f10;
    let hit = |r: f32| [(b[0] - a[0]) * r + a[0], (b[1] - a[1]) * r + a[1], (b[2] - a[2]) * r + a[2]];
    if neg <= f9 || neg <= f10b * f11 {
        if f9 < tol * tol {
            let fa = f11.abs() < tol;
            let fb = f10b.abs() < tol;
            if fb || fa {
                return Some((hit(f11 / (f11 - f10b)), fa, fb));
            }
        }
        None
    } else {
        Some((hit(f11 / (f11 - f10b)), false, false))
    }
}

/// `FUN_14112EDF0`: the edge of the triangle the segment p-e leaves by, other than the one it came in by.
fn exit_edge(set: &NavSet, mesh: usize, tri: u16, entered: u32, p: [f32; 3], e: [f32; 3]) -> (Option<usize>, [f32; 3], bool, bool) {
    let m = &set.meshes[mesh];
    let t = &m.tris[tri as usize];
    let v = [m.verts[t.v[0] as usize], m.verts[t.v[1] as usize], m.verts[t.v[2] as usize]];
    let mut hit = [0.0f32; 3];
    let (mut fa, mut fb) = (false, false);
    for i in 0..3usize {
        if i as u32 != entered {
            if let Some((h, a, b)) = seg_cross(p, e, v[i], v[(i + 1) % 3], TOL) {
                hit = h;
                fa = a;
                fb = b;
                return (Some(i), hit, fa, fb);
            }
        }
    }
    (None, hit, fa, fb)
}

/// `FUN_141129A00`: the triangle across edge `k` of triangle `t` and the edge of it that leads back.
pub fn across(set: &NavSet, mesh: usize, t: u16, k: usize) -> Option<(usize, u16, u32)> {
    let m = &set.meshes[mesh];
    let tri = m.tris.get(t as usize)?;
    let e = tri.e[k];
    if e == -1 {
        return None;
    }
    if tri.flags >> k & 1 == 0 {
        let nt = e as u16;
        let n = m.tris.get(nt as usize)?;
        for j in 0..3usize {
            if n.flags >> j & 1 == 0 && n.e[j] == t as i16 {
                return Some((mesh, nt, j as u32));
            }
        }
        None
    } else {
        let link = m.links.get(e as usize)?;
        if link.mesh == 0 {
            return None;
        }
        let ni = set.index(link.mesh)?;
        let n = set.meshes[ni].tris.get(link.tri as usize)?;
        for j in 0..3usize {
            if n.flags >> j & 1 != 0 {
                if let Some(l2) = set.meshes[ni].links.get(n.e[j] as usize) {
                    if l2.mesh == m.form && l2.tri == t {
                        return Some((ni, link.tri, j as u32));
                    }
                }
            }
        }
        None
    }
}

/// `FUN_141144020`: where along the segment c-d (0..1) the line p-e crosses it; None when parallel.
fn seg_param(c: [f32; 3], d: [f32; 3], p: [f32; 3], e: [f32; 3]) -> Option<f32> {
    let den = (d[1] - c[1]) * (e[0] - p[0]) - (d[0] - c[0]) * (e[1] - p[1]);
    if den != 0.0 {
        Some(((c[0] - p[0]) * (e[1] - p[1]) - (c[1] - p[1]) * (e[0] - p[0])) / den)
    } else {
        None
    }
}

/// `FUN_14112D6B0`: the z of the triangle's plane at (x, y); None for a (nearly) vertical triangle.
fn plane_z(set: &NavSet, mesh: usize, tri: u16, x: f32, y: f32) -> Option<f32> {
    let m = &set.meshes[mesh];
    let t = &m.tris[tri as usize];
    let (a, b, c) = (m.verts[t.v[0] as usize], m.verts[t.v[1] as usize], m.verts[t.v[2] as usize]);
    let f12 = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
    if f12.abs() <= 0.01 {
        return None;
    }
    let (f14, f15, f13, f16) = (b[0] - x, c[0] - x, c[1] - y, b[1] - y);
    let inv = 1.0 / f12;
    Some(((a[1] - y) * f15 - (a[0] - x) * f13) * inv * b[2] + (f13 * f14 - f16 * f15) * inv * a[2] + ((a[0] - x) * f16 - (a[1] - y) * f14) * inv * c[2])
}

/// The cost the smoother's centre cast accumulates (`FUN_1411544E0` = the side walker plus this): the segment from the cast's
/// start to the point where the preferred-triangle state (flag 0x40) flips, weighted by 1.0 outside and `factor` inside.
#[derive(Clone, Copy, Debug)]
pub struct Track {
    pub from: [f32; 3],
    pub acc: f32,
    pub factor: f32,
    pub state: bool,
}

pub fn walk(set: &NavSet, start: At, end: [f32; 3], r: &Rules) -> Result<At, At> {
    walk_tracked(set, start, end, r, None)
}

/// The walk (`FUN_14110E2F0` for the centre ray, `FUN_1411553B0` for the sides). `Err` carries the point where it stopped.
pub fn walk_tracked(set: &NavSet, start: At, end: [f32; 3], r: &Rules, mut track: Option<&mut Track>) -> Result<At, At> {
    let mut p = start.pos;
    let mut e = end;
    let (mut mesh, mut tri, mut entered) = (start.mesh, start.tri, start.entered);
    let mut last_hit = start.pos;
    let mut steps = 0u32;
    let mut ok = true;
    loop {
        let (mut ex, hit, fa, mut fb) = exit_edge(set, mesh, tri, entered, p, e);
        if ex.is_some() {
            last_hit = hit;
        }
        if fa {
            // the ray starts on an edge: nudge the start toward the centroid and look again (FUN_14110E2F0)
            p = centroid_nudge(set, mesh, tri, p);
            let r2 = exit_edge(set, mesh, tri, entered, p, e);
            ex = r2.0;
            fb = r2.3;
            if ex.is_some() {
                last_hit = r2.1;
            }
        }
        let ex = match ex {
            Some(x) => x,
            None => break,
        };
        steps += 1;
        if steps >= MAX_STEPS {
            ok = false;
            break;
        }
        let m = &set.meshes[mesh];
        let cur = m.tris[tri as usize];
        let link = if cur.flags >> ex & 1 != 0 { m.links.get(cur.e[ex] as usize).copied() } else { None };
        let (nm, nt, ne) = match across(set, mesh, tri, ex) {
            Some(x) => x,
            None => {
                ok = false;
                break;
            }
        };
        let nb = set.meshes[nm].tris[nt as usize].bits();
        let cb = cur.bits();
        let stop = if r.centre {
            cb >> 9 & 1 != 0
                || nb >> 9 & 1 != 0
                || link.map_or(false, |l| l.kind != 0)
                || (r.large && nb >> 4 & 1 != 0)
                // FUN_141186A70 only records the crossing; FUN_1411531F0 is the request's flag filter
                || nb & r.forbidden != 0
                || nb & r.required != r.required
        } else {
            (!r.any_link && link.map_or(false, |l| l.kind == 1)) || (r.large && nb >> 4 & 1 != 0) || (!r.bit5 && nb >> 9 & 1 != 0) || (!r.bit4 && nb >> 9 & 1 == 0)
        };
        if stop {
            ok = false;
            break;
        }
        if let Some(t) = track.as_deref_mut() {
            let b6 = nb >> 6 & 1 != 0;
            if b6 != t.state {
                let f = if t.state { t.factor } else { 1.0 };
                let (dy, dx, dz) = (last_hit[1] - t.from[1], last_hit[0] - t.from[0], last_hit[2] - t.from[2]);
                t.acc = f * (dy * dy + dx * dx + dz * dz).sqrt() + t.acc;
                t.state = b6;
            }
        }
        if link.is_some() {
            let nm_ = &set.meshes[nm];
            let nt_ = &nm_.tris[nt as usize];
            let c0 = nm_.verts[nt_.v[ne as usize] as usize];
            let d0 = nm_.verts[nt_.v[(ne as usize + 1) % 3] as usize];
            let t = seg_param(c0, d0, p, e).unwrap_or(0.5);
            let t = if t <= 1.0 { if t < 0.0 { 0.0 } else { t } } else { 1.0 };
            p = [(d0[0] - c0[0]) * t + c0[0], (d0[1] - c0[1]) * t + c0[1], (d0[2] - c0[2]) * t + c0[2]];
            p = centroid_nudge(set, nm, nt, p);
            if (d0[0] - c0[0]) * (e[1] - p[1]) - (d0[1] - c0[1]) * (e[0] - p[0]) <= 0.0 {
                e = p;
            }
        }
        if fb {
            e = centroid_nudge(set, nm, nt, e);
        }
        mesh = nm;
        tri = nt;
        entered = ne;
    }
    if ok {
        let z = plane_z(set, mesh, tri, e[0], e[1]).unwrap_or(e[2]);
        Ok(At { mesh, tri, entered: NONE, pos: [e[0], e[1], z] })
    } else {
        Err(At { mesh, tri, entered, pos: last_hit })
    }
}

/// What the thick cast's centre ray is: the strict walker of the straight-line check (`FUN_141110B30` = `FUN_14110E2F0`), or the
/// smoother's cost-accumulating one (`FUN_141153840` -> `FUN_141156410` -> `FUN_1411544E0`, with `fDefaultPreferredFactor`).
#[derive(Clone, Copy, Debug)]
pub enum Centre {
    Strict(Rules),
    Costed { rules: Rules, factor: f32 },
}

/// The caster (`FUN_141153DA0`'s first argument): the flags the side walkers use, and the radius the side rays sit at.
#[derive(Clone, Copy, Debug)]
pub struct Caster {
    pub side: Rules,
    pub radius: f32,
    pub centre: Centre,
}

/// `FUN_141153DA0`: the centre ray, then (unless skipped) a left and a right side ray at 0.9 of the radius. `fwd` and `back`
/// shift the side rays' start forward and end back by half of r4. Returns the centre ray's end place and its cost.
pub fn thick(set: &NavSet, c: &Caster, start: At, end: [f32; 3], fwd: bool, back: bool, skip_left: bool, skip_right: bool) -> Option<(At, f32)> {
    let (out, cost) = match c.centre {
        Centre::Strict(rules) => (walk(set, start, end, &rules).ok()?, 0.0),
        Centre::Costed { rules, factor } => {
            let sm = set.meshes[start.mesh].tris.get(start.tri as usize).map(|t| t.bits() >> 6 & 1 != 0);
            let mut tr = Track { from: start.pos, acc: 0.0, factor, state: sm.unwrap_or(false) };
            let o = walk_tracked(set, start, end, &rules, Some(&mut tr)).ok()?;
            let (dy, dx, dz) = (o.pos[1] - start.pos[1], o.pos[0] - start.pos[0], o.pos[2] - start.pos[2]);
            let len = (dy * dy + dx * dx + dz * dz).sqrt();
            (o, tr.acc + if tr.state { tr.factor * len } else { 1.0 * len })
        }
    };
    let s = start.pos;
    let (dx0, dy0, dz0) = (end[0] - s[0], end[1] - s[1], end[2] - s[2]);
    let len = (dy0 * dy0 + dx0 * dx0 + dz0 * dz0).sqrt();
    let (dx, dy, dz, l) = if len <= 1e-6 { (0.0, 0.0, 0.0, 0.0) } else {
        let inv = 1.0 / len;
        (dx0 * inv, dy0 * inv, dz0 * inv, len)
    };
    let radius = c.radius;
    let r9 = radius * 0.9;
    let r4 = if l < radius { len * 0.9 } else { r9 };
    let (ux, uy, uz) = (0.0f32, 0.0f32, 1.0f32);
    let px = dz * uy - dy * uz;
    let pz = dy * ux - dx * uy;
    let py = dx * uz - dz * ux;
    let (nx, ny, nz) = (-px, -py, -pz);
    let (lx, ly, lz) = (px * r9, py * r9, pz * r9);
    let (rx, ry, rz) = (nx * r9, ny * r9, nz * r9);
    let (fx, fy, fz) = (dx * r4 * 0.5, dy * r4 * 0.5, dz * r4 * 0.5);
    let (mut ls, mut rs, mut le, mut re) = ([lx, ly, lz], [rx, ry, rz], [lx, ly, lz], [rx, ry, rz]);
    if fwd {
        ls = [lx + fx, ly + fy, lz + fz];
        rs = [rx + fx, ry + fy, rz + fz];
    }
    if back {
        le = [lx - fx, ly - fy, lz - fz];
        re = [rx - fx, ry - fy, rz - fz];
    }
    let go = |off_s: [f32; 3], off_e: [f32; 3]| -> bool {
        let to = [s[0] + off_s[0], s[1] + off_s[1], s[2] + off_s[2]];
        let first = match walk(set, start, to, &c.side) {
            Ok(a) => a,
            Err(_) => return false,
        };
        let to2 = [off_e[0] + end[0], off_e[1] + end[1], off_e[2] + end[2]];
        walk(set, first, to2, &c.side).is_ok()
    };
    if !skip_left && !go(ls, le) {
        return None;
    }
    if skip_right {
        return Some((out, cost));
    }
    go(rs, re).then_some((out, cost))
}

/// `FUN_14110A0B0`: the straight-line check: the thick ray from `start` to `goal`, whose centre ray must end in the goal triangle.
pub fn straight_line(set: &NavSet, req: &Req, start: At, goal: At) -> bool {
    let c = Caster { side: Rules::from_req(req, false), radius: req.radius, centre: Centre::Strict(Rules::from_req(req, true)) };
    matches!(thick(set, &c, start, goal.pos, true, true, false, false), Some((at, _)) if at.mesh == goal.mesh && at.tri == goal.tri)
}
