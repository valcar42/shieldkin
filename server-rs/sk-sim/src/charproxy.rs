//! The engine's character controller: Havok 2010's hkpCharacterProxy (a shape phantom moved by linear casts, a contact
//! manifold, a simplex solver over the contact planes) as SkyrimVR.exe 1.4.15 runs it under bhkCharProxyController, with
//! Skyrim's own per-contact rules and its on-ground / in-air velocity. Decompiled: docs/re/CHARCTL.md has the addresses and
//! the pseudocode; each function here names the one it ports.
//!
//! Everything is in game units (Havok metres x 69.99125) and f32 + - * / sqrt only (sk-sim's determinism rules). The
//! collision queries (start points and cast hits, per triangle as Havok's collectors report per shape key) are the
//! `Collision` trait, implemented over the cell's Rapier statics in phys.rs.
//!
//! Deviations, said plainly:
//! - The manifold is not carried between ticks (the sim's world keeps no state outside the hashed state): each step starts
//!   from every start point within the tolerance, merged as updateManifold merges (Havok keeps last frame's points and adds
//!   only the closest new ones; in steady contact the two agree).
//! - The exe's inverse square roots are SSE estimates refined by one Newton step; here they are exact.
//! - The character and clutter layers' rules of Skyrim's callback are left out (characters don't collide with each other
//!   in the sim, and clutter is not in the characters' collision).

use crate::dmath;
use crate::state::Vec3;

/// The hkpCharacterProxyCinfo the game builds (0x140E90030 and 0x140E90260), in game units.
#[derive(Clone, Copy, Debug)]
pub struct ProxyParams {
    pub up: Vec3,
    pub dynamic_friction: f32,
    pub static_friction: f32,
    pub extra_up_static_friction: f32,
    pub extra_down_static_friction: f32,
    pub keep_distance: f32,
    pub keep_contact_tolerance: f32,
    pub contact_angle_sensitivity: f32,
    pub max_character_speed_for_solver: f32,
    /// cos(maxSlope): Havok's own max-slope plane, off at pi/2 (cos 0); Skyrim's 47 degree rule is `WALKABLE_COS`
    pub max_slope_cos: f32,
    pub penetration_recovery_speed: f32,
    pub max_cast_iterations: u32,
}

/// Havok metres to game units (tools/nav/geometry.py HAVOK).
pub const U: f32 = 69.991_24;

pub const PROXY: ProxyParams = ProxyParams {
    up: Vec3::new(0.0, 0.0, 1.0),
    dynamic_friction: 1.0,
    static_friction: 0.0,
    extra_up_static_friction: 0.0,
    extra_down_static_friction: 0.0,
    keep_distance: 0.05 * U,
    keep_contact_tolerance: 0.1 * U,
    contact_angle_sensitivity: 10.0,
    max_character_speed_for_solver: 10.0 * U,
    max_slope_cos: 0.0,
    penetration_recovery_speed: 1.0, // (per second: a plane d units deep pushes out at d units/s)
    max_cast_iterations: 10,
};

/// The walkable slope: 47 degrees (a constant at 0x141EC84B4; bhkCharacterController's ctor 0x140E13140 keeps its
/// cosine at +0x300): cos(47 degrees).
pub const WALKABLE_COS: f32 = 0.681_998_4;
/// Skyrim sets a walkable ground plane's extra down static friction to this (0x40B8A3D8 in 0x140E44090).
pub const GROUND_EXTRA_DOWN_FRICTION: f32 = 5.77;

/// A contact (Havok's hkpRootCdPoint): where, the normal pointing out of the surface toward the character, the distance
/// (negative: penetrating).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CdPoint {
    pub pos: Vec3,
    pub normal: Vec3,
    pub dist: f32,
    /// a cast hit's fraction of the way (0 for a start point)
    pub frac: f32,
    /// the surface it is a point of (hkpCdPoint's body and shape key)
    pub part: Part,
}

/// One surface of the world: its collider and the triangle (of a mesh) or part (of a reference's several shapes) in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub col: (u32, u32),
    pub sub: u32,
}

/// The cell's collision as the proxy queries it. The character's shape is the world's; `pos` is its feet.
pub trait Collision {
    /// Every surface (triangle or convex part) within `tol` of the shape at `pos` (hkpAllCdPointCollector of getClosestPoints).
    fn start_points(&self, pos: Vec3, tol: f32) -> Vec<CdPoint>;
    /// Every surface the shape meets moving from `from` to `to`, with `frac` the fraction of the way (hkpLinearCast's cast
    /// collector; `dist` is filled in by the caller).
    fn cast(&self, from: Vec3, to: Vec3) -> Vec<CdPoint>;
    /// The step test's ray against the characters' collision: clear, or what it hits first.
    fn step_ray(&self, from: Vec3, to: Vec3) -> StepRay;
    /// `part`'s material is a stairs material.
    fn own_stairs(&self, part: Part) -> bool;
    /// Does the capsule `a`-`b` of radius `r` touch `part`'s triangle? None: `part` is no mesh's triangle.
    fn own_triangle(&self, part: Part, a: Vec3, b: Vec3, r: f32) -> Option<bool>;
    /// The step test's ray against `part`'s whole collider alone.
    fn own_ray(&self, part: Part, from: Vec3, to: Vec3) -> StepRay;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepRay {
    Clear,
    /// a triangle whose material is a stairs material (the MATT record's "Stair Material" flag)
    Stairs,
    Wall,
}

// ---- the simplex solver (hkSimplexSolverSolve 0x140B8B2D0) ----------------------------------------------------------

/// hkSurfaceConstraintInfo
#[derive(Clone, Copy, Debug, Default)]
pub struct Plane {
    pub n: Vec3,
    pub d: f32,
    /// the surface's velocity
    pub u: Vec3,
    pub static_friction: f32,
    pub extra_up: f32,
    pub extra_down: f32,
    pub dynamic_friction: f32,
    pub priority: i32,
}

/// hkSurfaceConstraintInteraction
#[derive(Clone, Copy, Debug, Default)]
pub struct Interaction {
    pub touched: bool,
    pub time: f32,
    /// the extra distance a plane gets each time it is added to the active set (doubled + 2.4e-7)
    skin: f32,
    /// 0 free; 1 or 2: dropped by the three-plane or two-plane fallback, no longer searched
    pub status: i32,
}

pub struct SolverIn<'a> {
    pub pos: Vec3,
    pub vel: Vec3,
    pub max_surface_vel: Vec3,
    pub up: Vec3,
    pub dt: f32,
    pub min_dt: f32,
    pub planes: &'a [Plane],
}

#[derive(Clone, Debug, Default)]
pub struct SolverOut {
    pub pos: Vec3,
    pub vel: Vec3,
    pub dt: f32,
    pub inter: Vec<Interaction>,
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a.z * b.z + a.y * b.y + a.x * b.x
}
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)
}
fn len2(a: Vec3) -> f32 {
    dot(a, a)
}
fn madd(a: Vec3, s: f32, b: Vec3) -> Vec3 {
    Vec3::new(s * b.x + a.x, s * b.y + a.y, s * b.z + a.z)
}

const EPS: f32 = 1.192_092_9e-7;

struct Solver<'a> {
    input: &'a SolverIn<'a>,
    /// the active set: plane indices, at most 4
    active: Vec<usize>,
}

impl Solver<'_> {
    fn plane(&self, i: usize) -> &Plane {
        &self.input.planes[i]
    }

    /// 0x140B8C4D0: the velocity goes into the plane (relative to it) by more than 0.001.
    fn penetrates(&self, p: usize, v: Vec3) -> bool {
        let pl = self.plane(p);
        dot(v.sub(pl.u), pl.n) < -0.001 * U
    }

    /// 0x140B8BB40: the velocity against one plane, with its static and dynamic friction.
    fn one(&self, p: usize, v: Vec3) -> Vec3 {
        let pl = *self.plane(p);
        let up = self.input.up;
        let mut rel = v.sub(pl.u);
        let along = dot(pl.n, rel);
        let rel_len2 = len2(rel);
        let along2 = along * along;
        rel = Vec3::new(rel.x - pl.n.x * along, rel.y - pl.n.y * along, rel.z - pl.n.z * along); // the tangential part
        let extra = if dot(up, rel) <= 0.0 { pl.extra_down } else { pl.extra_up };
        let stat = pl.static_friction;
        if extra <= 0.0 {
            if rel_len2 <= (stat * stat + 1.0) * along2 {
                return pl.u; // held by static friction
            }
        } else {
            // the sideways direction on the plane (0x140B8BB40: n x up's components; the sign doesn't matter below)
            let s = Vec3::new(up.y * pl.n.z - up.z * pl.n.y, up.z * pl.n.x - up.x * pl.n.z, up.x * pl.n.y - up.y * pl.n.x);
            let sl2 = len2(s);
            let mut sideways = 0.0;
            let mut sdir = Vec3::ZERO;
            if EPS < sl2 {
                let inv = 1.0 / dmath::sqrt(sl2);
                sdir = Vec3::new(s.x * inv, s.y * inv, s.z * inv);
                let sp = dot(sdir, rel);
                sideways = sp;
                if sp * sp <= stat * stat * along2 {
                    sideways = 0.0;
                    rel = Vec3::new(rel.x - sp * sdir.x, rel.y - sp * sdir.y, rel.z - sp * sdir.z);
                }
            }
            if (rel_len2 - sideways * sideways) - along2 <= (extra + stat) * (extra + stat) * along2 {
                if sideways == 0.0 {
                    return pl.u;
                }
                rel = Vec3::new(sideways * sdir.x, sideways * sdir.y, sideways * sdir.z);
            }
        }
        let dynf = pl.dynamic_friction;
        if dynf < 1.0 {
            let t2 = len2(rel);
            if EPS <= t2 && rel_len2 * 0.001 < t2 {
                let k = dmath::sqrt(rel_len2 / t2) * (1.0 - dynf) + dynf;
                let a = dot(pl.n, rel) * k;
                rel = Vec3::new(rel.x * k - a * pl.n.x, rel.y * k - a * pl.n.y, rel.z * k - a * pl.n.z);
            }
        }
        pl.u.add(rel)
    }

    fn within_max(&self, w: Vec3) -> bool {
        let m = self.input.max_surface_vel;
        !(m.x < w.x.abs() || m.y < w.y.abs() || m.z < w.z.abs())
    }

    /// 0x140B8BE30: the velocity along the crease of two planes; falls back to the planes one by one.
    fn two(&self, a: usize, b: usize, v: Vec3, inter: &mut [Interaction]) -> Vec3 {
        let (pa, pb) = (*self.plane(a), *self.plane(b));
        let c = cross(pa.n, pb.n);
        let cl2 = len2(c);
        if EPS < cl2 {
            let inv = 1.0 / dmath::sqrt(cl2);
            let axis = Vec3::new(c.x * inv, c.y * inv, c.z * inv);
            let vb = dot(pb.n, pb.u);
            let va = dot(pa.n, pa.u);
            let mid = dot(pa.u.add(pb.u), axis) * 0.5;
            let w = Vec3::new(
                (va * (pb.n.y * axis.z - pb.n.z * axis.y) + mid * c.x + vb * (pa.n.z * axis.y - pa.n.y * axis.z)) * inv,
                (va * (pb.n.z * axis.x - pb.n.x * axis.z) + mid * c.y + vb * (pa.n.x * axis.z - pa.n.z * axis.x)) * inv,
                (va * (pb.n.x * axis.y - pb.n.y * axis.x) + mid * c.z + vb * (pa.n.y * axis.x - pa.n.x * axis.y)) * inv,
            );
            if self.within_max(w) {
                let rel = v.sub(w);
                let rel_len2 = len2(rel);
                let up_dot = dot(self.input.up, axis);
                let mut along = dot(rel, axis);
                let extra = if along * up_dot <= 0.0 { pa.extra_down + pb.extra_down } else { pa.extra_up + pb.extra_up };
                let along2 = along * along;
                let dynf = (pa.dynamic_friction + pb.dynamic_friction) * 0.5;
                let stat = (pa.static_friction + pb.static_friction + extra * up_dot) * 0.5;
                if along2 <= stat * stat * (rel_len2 - along2) {
                    return w;
                }
                if dynf < 1.0 && rel_len2 * 0.001 < along2 {
                    along = ((1.0 / along).abs() * dmath::sqrt(rel_len2) * (1.0 - dynf) + dynf) * along;
                }
                return madd(w, along, axis);
            }
        }
        inter[a].status = 2;
        inter[b].status = 2;
        // the higher-priority plane first, then the other on its result
        let (first, second) = if pb.priority < pa.priority { (b, a) } else { (a, b) };
        let v1 = self.one(first, v);
        self.one(second, v1)
    }

    /// 0x140B8C1F0: the velocity that satisfies three planes; falls back to pairs.
    fn three(&mut self, a: usize, b: usize, c: usize, sort: bool, v: Vec3, inter: &mut [Interaction]) -> Vec3 {
        let (pa, pb, pc) = (*self.plane(a), *self.plane(b), *self.plane(c));
        let bc = cross(pb.n, pc.n);
        let det = dot(pa.n, bc);
        if EPS <= det.abs() {
            let (da, db, dc) = (dot(pa.u, pa.n), dot(pb.u, pb.n), dot(pc.u, pc.n));
            let inv = 1.0 / det;
            let ca = cross(pc.n, pa.n);
            let ab = cross(pa.n, pb.n);
            let w = Vec3::new((da * bc.x + db * ca.x + dc * ab.x) * inv, (da * bc.y + db * ca.y + dc * ab.y) * inv, (da * bc.z + db * ca.z + dc * ab.z) * inv);
            if self.within_max(w) {
                return w;
            }
        }
        let (mut a, mut b, mut c) = (a, b, c);
        if sort {
            self.sort();
            a = self.active[0];
            b = self.active[1];
            c = self.active[2];
        }
        inter[a].status = 1;
        inter[b].status = 1;
        inter[c].status = 1;
        let n = self.active.len();
        let mut out = self.two(a, b, v, inter);
        if n == self.active.len() {
            out = self.two(a, c, out, inter);
            if n == self.active.len() {
                out = self.two(b, c, out, inter);
            }
        }
        out
    }

    /// 0x140B8C510: by priority (low first), then by the surface's speed (slow first).
    fn sort(&mut self) {
        let n = self.active.len();
        for i in 0..n.saturating_sub(1) {
            for j in i + 1..n {
                let (pi, pj) = (*self.plane(self.active[i]), *self.plane(self.active[j]));
                if pj.priority <= pi.priority && (pi.priority != pj.priority || len2(pj.u) <= len2(pi.u)) {
                    self.active.swap(i, j);
                }
            }
        }
    }

    /// 0x140B8B6B0: the new velocity from the active planes, dropping the ones it leaves.
    fn examine(&mut self, inter: &mut [Interaction]) -> Vec3 {
        let v_in = self.input.vel;
        loop {
            match self.active.len() {
                1 => return self.one(self.active[0], v_in),
                2 => {
                    let t = self.one(self.active[1], v_in);
                    if !self.penetrates(self.active[0], t) {
                        self.active = vec![self.active[1]];
                        return t;
                    }
                    let (a, b) = (self.active[0], self.active[1]);
                    return self.two(a, b, v_in, inter);
                }
                3 => {
                    let t = self.one(self.active[2], v_in);
                    if !self.penetrates(self.active[0], t) && !self.penetrates(self.active[1], t) {
                        self.active = vec![self.active[2]];
                        continue;
                    }
                    let mut kept = None;
                    for k in 0..2 {
                        let t2 = self.two(self.active[k], self.active[2], v_in, inter);
                        if !self.penetrates(self.active[1 - k], t2) {
                            kept = Some(k);
                            break;
                        }
                    }
                    match kept {
                        Some(k) => {
                            self.active = vec![self.active[k], self.active[2]];
                            continue;
                        }
                        None => {
                            let (a, b, c) = (self.active[0], self.active[1], self.active[2]);
                            return self.three(a, b, c, true, v_in, inter);
                        }
                    }
                }
                4 => {
                    self.sort();
                    let mut dropped = false;
                    for k in 0..3 {
                        let (p, q) = (self.active[(k + 1) % 3], self.active[(k + 2) % 3]);
                        let r = self.active[3];
                        let t = self.three(p, q, r, false, v_in, inter);
                        if !self.penetrates(self.active[k], t) {
                            // the plane left out is dropped; the newest takes the third place
                            self.active[k] = self.active[2];
                            self.active[2] = self.active[3];
                            self.active.truncate(3);
                            dropped = true;
                            break;
                        }
                    }
                    if dropped {
                        continue;
                    }
                    let (a, b, c, d) = (self.active[0], self.active[1], self.active[2], self.active[3]);
                    let n = self.active.len();
                    let mut v = v_in;
                    v = self.three(a, b, c, false, v, inter);
                    if n == self.active.len() {
                        v = self.three(a, b, d, false, v, inter);
                        if n == self.active.len() {
                            v = self.three(a, c, d, false, v, inter);
                            if n == self.active.len() {
                                v = self.three(b, c, d, false, v, inter);
                            }
                        }
                    }
                    // drop the first plane of the highest priority (the newest takes its place)
                    let maxp = self.active.iter().map(|&i| self.plane(i).priority).fold(0, i32::max);
                    if let Some(k) = (0..4).find(|&k| self.plane(self.active[k]).priority == maxp) {
                        self.active[k] = self.active[3];
                    }
                    self.active.truncate(3);
                    for k in 0..3 {
                        inter[self.active[k]].status = 0;
                    }
                    let _ = v;
                    continue;
                }
                _ => return v_in,
            }
        }
    }
}

/// hkSimplexSolverSolve: move from `pos` at `vel` for `dt` against the planes; the first plane met becomes active and the
/// velocity is solved again, until no plane is met in the time left or `min_dt` has passed.
pub fn simplex_solve(input: &SolverIn) -> SolverOut {
    let n = input.planes.len();
    let mut out = SolverOut { pos: input.pos, vel: input.vel, dt: 0.0, inter: vec![Interaction::default(); n] };
    let mut s = Solver { input, active: Vec::with_capacity(4) };
    let mut total = 0.0f32;
    let mut remaining = input.dt;
    if !(0.0 <= remaining) {
        return out;
    }
    loop {
        let mut best: Option<usize> = None;
        let mut best_t = remaining;
        for i in 0..n {
            if s.active.contains(&i) || out.inter[i].status != 0 {
                continue;
            }
            let p = &input.planes[i];
            let closing = -dot(out.vel.sub(p.u), p.n);
            if 0.0 < closing {
                let at = madd(out.pos, -total, p.u);
                let mut dist = dot(at, p.n) + p.d;
                if dist <= EPS {
                    dist = 0.0;
                }
                dist += out.inter[i].skin;
                if dist < closing * best_t {
                    best_t = dist / closing;
                    best = Some(i);
                }
            }
        }
        if 0.0001 < best_t {
            total += best_t;
            remaining -= best_t;
            out.pos = madd(out.pos, best_t, out.vel);
            for &k in &s.active {
                out.inter[k].time += best_t;
                out.inter[k].touched = true;
            }
            out.dt = total;
            if input.min_dt < total {
                return out;
            }
        }
        let Some(b) = best else { break };
        s.active.push(b);
        out.inter[b].skin = out.inter[b].skin * 2.0 + 2.384_185_8e-7;
        let mut inter = std::mem::take(&mut out.inter);
        out.vel = s.examine(&mut inter);
        out.inter = inter;
        if remaining < 0.0 {
            return out;
        }
    }
    out.dt = input.dt;
    out
}

// ---- the proxy -------------------------------------------------------------------------------------------------------

/// surfaceDistance 0x140AFDD00 (static surfaces: no velocity term).
fn surface_distance(p: &ProxyParams, a: &CdPoint, b: &CdPoint) -> f32 {
    // (Havok's metres: the distances are converted back before they are squared)
    let s = p.contact_angle_sensitivity;
    let dd = (a.dist - b.dist) / U;
    s * s * (1.0 - dot(a.normal, b.normal)) * 10.0 + dd * dd
}

/// findSurface 0x140AFCAB0: the manifold point nearest `c` by surfaceDistance, if under 0.1.
fn find_surface(p: &ProxyParams, manifold: &[CdPoint], c: &CdPoint) -> Option<usize> {
    let mut best = None;
    let mut bd = 0.1;
    for (k, m) in manifold.iter().enumerate() {
        let d = surface_distance(p, c, m);
        if d < bd {
            bd = d;
            best = Some(k);
        }
    }
    best
}

/// The manifold from this step's start points (the module notes): every point within the tolerance, a later point
/// merged into an earlier one when their surfaceDistance is under 0.1 (updateManifold's last pass, 0x140AFBB30).
fn manifold_from(p: &ProxyParams, pts: Vec<CdPoint>) -> Vec<CdPoint> {
    let mut m: Vec<CdPoint> = Vec::with_capacity(pts.len());
    for c in pts {
        if find_surface(p, &m, &c).is_none() {
            m.push(c);
        }
    }
    m
}

/// extractSurfaceConstraintInfo 0x140AFC8E0 for a static surface.
fn surface_plane(p: &ProxyParams, c: &CdPoint) -> Plane {
    let mut pl = Plane {
        n: c.normal,
        d: c.dist - p.keep_distance,
        u: Vec3::ZERO,
        static_friction: p.static_friction,
        extra_up: p.extra_up_static_friction,
        extra_down: p.extra_down_static_friction,
        dynamic_friction: p.dynamic_friction,
        priority: 0,
    };
    if pl.d < -EPS {
        // penetrating: the plane pushes out at the recovery speed
        let k = -(pl.d * p.penetration_recovery_speed);
        pl.u = madd(pl.u, k, c.normal);
        pl.d = 0.0;
    }
    pl
}

/// addMaxSlopePlane 0x140AFDBA0: a plane steeper than maxSlope (and not near-vertical) gets a vertical twin.
fn add_max_slope_plane(max_slope_cos: f32, up: Vec3, planes: &mut Vec<Plane>, i: usize) {
    let pl = planes[i];
    let nu = dot(pl.n, up);
    if nu <= 0.01 || max_slope_cos <= nu {
        return;
    }
    let n = madd(pl.n, -nu, up);
    let inv = 1.0 / dmath::sqrt(len2(n));
    let mut v = pl;
    v.n = Vec3::new(n.x * inv, n.y * inv, n.z * inv);
    v.d = pl.d * inv; // (the exe scales the plane's w by the same factor; d - nu * up.w = d with up.w = 0)
    planes.push(v);
}

/// The controller's step height (the cinfo's +0x50, 0.4429 m: 31 units for a human) and the step test's reach beyond
/// the body, read as step / tan(47 degrees) (`OWN_STEP_REACH` is what the ctor 0x140E13140 computes); the body's radius (18).
pub const STEP_HEIGHT: f32 = 31.0;
pub const STEP_REACH: f32 = 31.0 * WALKABLE_COS / 0.731_353_7;
pub const BODY_RADIUS: f32 = 18.0;
/// The reach as the ctor computes it: step / sinf(x) * x with x = cosf(47 degrees), the sine of the COSINE (0x140E133DA to 0x140E1340C: sinf is
/// called on cosf's result), 0.630346 for 0.681998: 33.5 units, not step / tan(47 degrees).
pub const OWN_STEP_REACH: f32 = 31.0 * WALKABLE_COS / 0.630_345_6;
/// The capsule's radius against a mesh's triangle (0x140E17C10: 0x3D4CCCCD, 0.05 m).
const STEP_CAPSULE_R: f32 = 0.05 * U;

/// (r972, 22 Dec 2026, `SK_STEP_OWN_SHAPE`, 1: on; DEFAULT OFF: `is_step`'s ray meets every collision, as before) The step test asks the
/// contact's OWN shape, as the game does (`is_own_step`). Origin: MQ305's Tsun 0004F829 stood ~36 s in Sovngarde at (63602, 83147, 7884), at a lip 14.5
/// over his feet on rock 000EAF2B: the ray at the step height met the ground that rises behind the rock, so the lip was a wall. OFF until the
/// landscape's Havok shape type is known (`is_own_step` takes its triangles as a mesh's): on, Whiterun's guard 00037056 hangs on the land's
/// edge at (25570, -8192), 34 over his feet, and never gets home (tests/r852_a_day.rs `r852_a_night_guards_whole_day`).
pub fn step_own_shape_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    STEP_OWN_SHAPE.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_STEP_OWN_SHAPE").is_ok_and(|v| v == "1")))
}
/// (r972) Tests: `SK_STEP_OWN_SHAPE` for this thread alone (None: the environment's).
pub fn set_step_own_shape(v: Option<bool>) {
    STEP_OWN_SHAPE.set(v);
}
thread_local! {
    static STEP_OWN_SHAPE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The step test 0x140E17C10 as decompiled, for the static world:
/// - a contact on stairs material is a step;
/// - a surface that faces away is none, for the player's proxy alone (an NPC's collidable is a rigid body's: the test is skipped);
/// - a contact over the step height by more than a third of it is a ledge (the game asks a listener; a wall here);
/// - a mesh's triangle: a step unless a capsule of 0.05 m at the step height, from over the contact on for the reach, touches THAT triangle
///   (0x140BF3990; the mesh's own convex radius is not in the bank and is left out);
/// - any other shape: a step unless a ray at the step height, from the feet for the body's radius and the reach, meets that shape on
///   something other than stairs.
/// Not settled: the landscape's Havok shape type (its triangles are taken as a mesh's here).
fn is_own_step(c: &dyn Collision, feet: Vec3, pt: &CdPoint) -> bool {
    if c.own_stairs(pt.part) {
        return true;
    }
    let d = Vec3::new(feet.x - pt.pos.x, feet.y - pt.pos.y, 0.0);
    let l2 = len2(d);
    let inv = if l2 == 0.0 { 0.0 } else { 1.0 / dmath::sqrt(l2) };
    let d = Vec3::new(d.x * inv, d.y * inv, 0.0);
    if !NPC_BODY.get() && pt.normal.x * d.x + pt.normal.y * d.y < 0.0 {
        return false;
    }
    let z = feet.z + STEP_HEIGHT;
    if STEP_HEIGHT * 0.333_333_34 < pt.pos.z - z {
        return false;
    }
    let on = |p: Vec3, l: f32| Vec3::new(p.x - d.x * l, p.y - d.y * l, z);
    match c.own_triangle(pt.part, on(pt.pos, 0.0), on(pt.pos, OWN_STEP_REACH), STEP_CAPSULE_R) {
        Some(touches) => !touches,
        None => c.own_ray(pt.part, on(feet, 0.0), on(feet, BODY_RADIUS + OWN_STEP_REACH)) != StepRay::Wall,
    }
}

/// The step test (0x140E17C10): `is_own_step`, the game's. With `SK_STEP_OWN_SHAPE` 0 the older reading of it: a ray at the step height from
/// the feet for the body's radius plus the reach, against the whole characters' collision (the game asks the contact's own shape alone).
fn is_step(c: &dyn Collision, feet: Vec3, pt: &CdPoint) -> bool {
    if step_own_shape_on() {
        return is_own_step(c, feet, pt);
    }
    let d = Vec3::new(feet.x - pt.pos.x, feet.y - pt.pos.y, 0.0);
    let l2 = len2(d);
    if l2 == 0.0 {
        return false;
    }
    let inv = 1.0 / dmath::sqrt(l2);
    let d = Vec3::new(d.x * inv, d.y * inv, 0.0);
    if pt.normal.x * d.x + pt.normal.y * d.y < 0.0 {
        return false; // the surface faces away
    }
    let z = feet.z + STEP_HEIGHT;
    if STEP_HEIGHT * 0.333_333_34 < pt.pos.z - z {
        return false; // far above a step: a ledge (the game asks a listener; walls here)
    }
    let from = Vec3::new(feet.x, feet.y, z);
    let reach = BODY_RADIUS + STEP_REACH;
    let to = Vec3::new(feet.x - d.x * reach, feet.y - d.y * reach, z);
    c.step_ray(from, to) != StepRay::Wall
}

/// (r945, r959, `SK_NPC_CONTROLLER`, default on since 22 Dec 2026; 0: the player's rule for every body, as before) An NPC's contact with a
/// steep facet is its own controller's: the game gives the player a bhkCharProxyController and an NPC a bhkCharRigidBodyController
/// (docs/re/CHARCTL.md). Its contact rule 0x140E466A0 has the same walkable cosine and step test; the vertical twin plane is added by
/// 0x140E46BE0, only for an up component under its body's own max slope (`NPC_MAX_SLOPE_COS`: 60 degrees, the player's is 47).
/// Origin: 000D8C56 (the tundra) and Whiterun's guards 0001B5C2, 0001B5DF, 0001B5E3, held on their paths by a rock's facet of 53 degrees.
/// r945 had read no twin at all: foes climbed any ledge (fights.rs `a_spawned_foe_stands_where_it_can_reach_the_party`).
/// Stand-ins that stay: the body is moved by the proxy's solver, not Havok's rigid-body solver, and the engine gives a contact on stairs
/// material no twin (here a stair's riser passes the step test).
pub fn npc_controller_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NPC_CONTROLLER.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_NPC_CONTROLLER").map_or(true, |v| v != "0")))
}
/// cos of hkpCharacterRigidBodyCinfo's maxSlope as Skyrim makes it (0x140E462E0, +0x110: 0x3F860A92 = pi / 3; nothing sets it after).
pub const NPC_MAX_SLOPE_COS: f32 = 0.5;
/// 0x140E46BE0: an up component not over this is a wall already.
const NPC_MIN_SLOPE_COS: f32 = 0.01;
/// (r945) Tests: `SK_NPC_CONTROLLER` for this thread alone (None: the environment's).
pub fn set_npc_controller(v: Option<bool>) {
    NPC_CONTROLLER.set(v);
}
thread_local! {
    static NPC_CONTROLLER: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static NPC_BODY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// (r959, 22 Dec 2026, `SK_NPC_NO_HOLD`, 1: on; DEFAULT OFF: the player's hold for every body, as before) The ground friction that holds a
/// slow walk (extraDownStaticFriction 5.77) is set by the player's proxy alone (0x140E44090); an NPC's contact rule (0x140E466A0) sets none
/// and its body's friction is 0 (cinfo 0x140E462E0 +0xF4). Origin: 00072A8D on Ivarstead's steps, sliding along the edge of 000BB409 at
/// under 74 units a second and held there for good. A stand-in stays: a body that asks for no motion is still held (how the engine keeps
/// a standing NPC on a slope is not decompiled). OFF until fights.rs `mirmulnir_fights_from_the_air_and_is_grounded_when_hurt` is settled:
/// on, he stands elsewhere and breathes once from the ground, and the test counts every burn as one from the air.
pub fn npc_no_hold_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NPC_NO_HOLD.get().unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("SK_NPC_NO_HOLD").is_ok_and(|v| v == "1")))
}
/// (r959) Tests: `SK_NPC_NO_HOLD` for this thread alone (None: the environment's).
pub fn set_npc_no_hold(v: Option<bool>) {
    NPC_NO_HOLD.set(v);
}
thread_local! {
    static NPC_NO_HOLD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static UNHELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// (r959) `f`, one controller step of a body that asks to move (`moves`): an NPC's is not held by the ground's friction.
pub fn for_step<R>(moves: bool, f: impl FnOnce() -> R) -> R {
    let was = UNHELD.replace(moves && NPC_BODY.get() && npc_no_hold_on());
    let r = f();
    UNHELD.set(was);
    r
}
/// (r945) `f`, a body's move, by an NPC's contact rules (`npc`) or the player's.
pub fn for_body<R>(npc: bool, f: impl FnOnce() -> R) -> R {
    let was = NPC_BODY.replace(npc);
    let r = f();
    NPC_BODY.set(was);
    r
}

/// Skyrim's per-contact rules (bhkCharProxyController 0x140E44090), the static-world part, for the manifold points the
/// planes came from (`pts[i]` made `planes[i]`):
/// - a walkable plane (up component at least cos 47 degrees) gets the ground's extra down friction (it holds the
///   character on a slope);
/// - a steeper one that faces up is a step when the step test passes: its normal is tilted up to (nx, ny, 1)
///   normalised (no steeper than 45 degrees, so the solver lifts the character over it) with no dynamic friction;
/// - otherwise it gets a vertical twin (at most 4 added) so the character can't climb it: the player's controller
///   for any of these; an NPC's (0x140E46BE0, `SK_NPC_CONTROLLER`) only for one steeper than 60 degrees.
/// Returns whether any plane was walkable ground or a step.
fn skyrim_planes(c: &dyn Collision, feet: Vec3, pts: &[CdPoint], planes: &mut Vec<Plane>) -> bool {
    let mut added = 0;
    let mut ground = false;
    for i in 0..pts.len() {
        let nz = planes[i].n.z;
        if nz < 0.0 {
            continue;
        }
        if WALKABLE_COS <= nz {
            planes[i].extra_down = if UNHELD.get() { 0.0 } else { GROUND_EXTRA_DOWN_FRICTION };
            ground = true;
        } else if is_step(c, feet, &pts[i]) {
            let n = Vec3::new(planes[i].n.x, planes[i].n.y, 1.0);
            let inv = 1.0 / dmath::sqrt(len2(n));
            planes[i].n = Vec3::new(n.x * inv, n.y * inv, inv);
            planes[i].d *= inv;
            planes[i].dynamic_friction = 0.0;
            ground = true; // (the game marks the controller supported on a step: flags 0x4 and 0x400)
        } else if added < 4 && (!NPC_BODY.get() || (NPC_MIN_SLOPE_COS < nz && nz < NPC_MAX_SLOPE_COS)) {
            let mut v = planes[i];
            v.u = Vec3::ZERO;
            v.n.z = 0.0;
            let l2 = len2(v.n);
            if 0.0 < l2 {
                let inv = 1.0 / dmath::sqrt(l2);
                v.n = Vec3::new(v.n.x * inv, v.n.y * inv, 0.0);
                v.d *= inv;
                planes.push(v);
                added += 1;
            }
        }
    }
    ground
}

fn planes_of(p: &ProxyParams, c: &dyn Collision, feet: Vec3, manifold: &[CdPoint]) -> (Vec<Plane>, bool) {
    let mut planes: Vec<Plane> = manifold.iter().map(|m| surface_plane(p, m)).collect();
    for i in 0..manifold.len() {
        add_max_slope_plane(p.max_slope_cos, p.up, &mut planes, i);
    }
    let ground = skyrim_planes(c, feet, manifold, &mut planes);
    (planes, ground)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Unsupported,
    Sliding,
    Supported,
}

/// checkSupport 0x140AF9750: would the character, pushed straight down for a step, be held? The planes' velocities are
/// set aside; the solver runs with the down direction for 1/60 s. Returns the support, the touched planes' average
/// normal, and whether a walkable plane (Skyrim's 47 degrees) is among the contacts.
pub fn check_support(p: &ProxyParams, c: &dyn Collision, pos: Vec3) -> (Support, Vec3, bool) {
    let manifold = manifold_from(p, c.start_points(pos, p.keep_distance + p.keep_contact_tolerance));
    let (mut planes, ground) = planes_of(p, c, pos, &manifold);
    for pl in &mut planes {
        pl.u = Vec3::ZERO;
    }
    // straight down at 1 m/s (the exe's direction is a unit vector in metres)
    let down = Vec3::new(-p.up.x * U, -p.up.y * U, -p.up.z * U);
    let m = p.max_character_speed_for_solver;
    let input = SolverIn { pos: Vec3::ZERO, vel: down, max_surface_vel: Vec3::new(m, m, m), up: p.up, dt: 1.0 / 60.0, min_dt: 1.0 / 60.0, planes: &planes };
    let out = simplex_solve(&input);
    let v = out.vel;
    let tolv = 0.001 * U;
    if (v.x - down.x).abs() <= tolv && (v.y - down.y).abs() <= tolv && (v.z - down.z).abs() <= tolv {
        return (Support::Unsupported, Vec3::ZERO, ground);
    }
    let state = if 0.001 * U * U <= len2(v) {
        let inv = 1.0 / dmath::sqrt(len2(v));
        let vn = Vec3::new(v.x * inv, v.y * inv, v.z * inv);
        let d = dot(Vec3::new(-p.up.x, -p.up.y, -p.up.z), vn);
        if p.max_slope_cos * p.max_slope_cos <= 1.0 - d * d {
            Support::Supported
        } else {
            Support::Sliding
        }
    } else {
        Support::Supported
    };
    let mut normal = Vec3::ZERO;
    let mut k = 0;
    for (i, pl) in planes.iter().enumerate() {
        if out.inter[i].touched && -dot(p.up, pl.n) < -0.08 {
            normal = normal.add(pl.n);
            k += 1;
        }
    }
    if k == 0 {
        return (Support::Unsupported, Vec3::ZERO, ground);
    }
    let inv = 1.0 / dmath::sqrt(len2(normal));
    (state, Vec3::new(normal.x * inv, normal.y * inv, normal.z * inv), ground)
}

/// The cast hits sorted by fraction, each with its distance along the displacement (convertFractionToDistance).
fn cast_hits(c: &dyn Collision, from: Vec3, disp: Vec3) -> Vec<CdPoint> {
    let mut hits = c.cast(from, from.add(disp));
    hits.sort_by(|a, b| a.frac.total_cmp(&b.frac));
    for h in &mut hits {
        h.dist = -(dot(disp, h.normal) * h.frac);
    }
    hits
}

/// integrateWithCollectors 0x140AFA8F0: one step of `dt` at `vel` from `pos`. Returns the new position and the solver's
/// velocity (the proxy's velocity after the step).
pub fn integrate(p: &ProxyParams, c: &dyn Collision, pos: Vec3, vel: Vec3, dt: f32) -> (Vec3, Vec3) {
    let tol = p.keep_distance + p.keep_contact_tolerance;
    let mut position = pos;
    let mut remaining = dt;
    let mut old_disp = Vec3::ZERO;
    let mut out_vel = vel;
    let m = p.max_character_speed_for_solver;
    let speed = dmath::sqrt(len2(vel));
    let min_dt = if speed == 0.0 { 0.0 } else { p.keep_distance / speed * 0.5 };
    let mut iter = 0;
    while EPS < remaining && iter < p.max_cast_iterations {
        iter += 1;
        // the manifold where the character stands, and the first thing the last displacement runs into (updateManifold
        // 0x140AFBB30 adds only the cast collector's first hit, when it is new)
        let mut manifold = manifold_from(p, c.start_points(position, tol));
        if let Some(h) = cast_hits(c, position, old_disp).first() {
            if find_surface(p, &manifold, h).is_none() {
                manifold.push(*h);
            }
        }
        let (planes, _) = planes_of(p, c, position, &manifold);
        // the proxy's velocity is the step's input in every iteration (m_velocity is written only at the end)
        let input = SolverIn { pos: Vec3::ZERO, vel, max_surface_vel: Vec3::new(m, m, m), up: p.up, dt: remaining, min_dt, planes: &planes };
        let out = simplex_solve(&input);
        out_vel = out.vel;
        let disp = out.pos;
        let tol_same = 0.001 * U;
        let same = (old_disp.x - disp.x).abs() <= tol_same && (old_disp.y - disp.y).abs() <= tol_same && (old_disp.z - disp.z).abs() <= tol_same;
        let used;
        let to = position.add(disp);
        // the second cast: the first hit along the solved displacement not already in the manifold (the CastMove loop)
        let new_hit = if same { None } else { cast_hits(c, position, disp).into_iter().find(|h| find_surface(p, &manifold, h).is_none()) };
        match new_hit {
            Some(h) => {
                // moveToLinearCastHitPosition 0x140AFCEF0: stop keepDistance short of the surface along the cast
                let inv = 1.0 / dmath::sqrt(len2(disp));
                let along = dot(h.normal, disp) * inv;
                let f = h.frac - (-1.0 / along) * p.keep_distance * inv;
                let f = if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 };
                position = Vec3::new((1.0 - f) * position.x + to.x * f, (1.0 - f) * position.y + to.y * f, (1.0 - f) * position.z + to.z * f);
                used = f * out.dt;
            }
            None => {
                position = to;
                used = out.dt;
            }
        }
        remaining -= used;
        old_disp = disp;
    }
    (position, out_vel)
}

// ---- the velocity Skyrim gives the proxy (bhkCharacterState*) --------------------------------------------------------

/// bhkCharacterStateOnGround 0x140E72C30: the desired horizontal motion laid onto the ground plane (hkpCharacterMovementUtil
/// with gain 1: the same speed along the surface), gravity added for the step, and a velocity that then points up out of the
/// ground turned horizontal with its length kept over the ground's up component. The floor's plane takes the gravity out
/// again in the solver: a grounded character presses on the floor and slides along it.
pub fn on_ground_velocity(want: Vec3, normal: Vec3, vz: f32, gravity: f32, dt: f32) -> Vec3 {
    let up = Vec3::new(0.0, 0.0, 1.0);
    let speed = dmath::sqrt(len2(want));
    let mut v = Vec3::ZERO;
    if 0.0 < speed && 0.0 < normal.z {
        // the horizontal direction lifted onto the plane, at the same speed along it
        let lifted = Vec3::new(want.x, want.y, -(want.x * normal.x + want.y * normal.y) / normal.z);
        let k = speed / dmath::sqrt(len2(lifted));
        v = Vec3::new(lifted.x * k, lifted.y * k, lifted.z * k);
    } else if 0.0 < speed {
        v = want;
    }
    // the vertical is the body's own (bit 11 clear: the movement utility steers only along the surface; 0x140E72C30 puts
    // the old z back), then gravity: on a floor the solver takes it out again, off a step's edge it accumulates
    v.z = vz - gravity * dt;
    if 0.001 * U < dot(up, v) && 0.0 < normal.z {
        let l2 = len2(v);
        let inv = 1.0 / dmath::sqrt(l2);
        let vn = Vec3::new(v.x * inv, v.y * inv, v.z * inv);
        let c = cross(normal, vn);
        let k = (l2 * inv) / dot(normal, up);
        let w = cross(c, up);
        v = Vec3::new(w.x * k, w.y * k, w.z * k);
    }
    v
}

/// bUseUnsupportedCast (0x141EC90A0, true): on the ground and unsupported, cast down before going into the air.
pub const USE_UNSUPPORTED_CAST: bool = true;
/// fUnsupportCastLength (0x141EC90D0): 1 m.
pub const UNSUPPORTED_CAST_LENGTH: f32 = 1.0 * U;
/// fUnsupportedGravMult (0x141EC90B8): gravity times 4 while the cast holds the character on the ground.
pub const UNSUPPORTED_GRAVITY_MULT: f32 = 4.0;

/// fInAirFallingCharGravityMult (0x141EC9088): falling, gravity is 1.35 times; rising, 1.
pub const IN_AIR_FALLING_GRAVITY_MULT: f32 = 1.35;

/// bhkCharacterStateInAir 0x140E725C0: gravity on the vertical speed (1.35 times while falling); the horizontal is the
/// desired one (the air control's gain is not ported: the sim has no jumps, so in the air means stepping off an edge).
pub fn in_air_velocity(want: Vec3, vz: f32, gravity: f32, dt: f32) -> Vec3 {
    let mult = if vz <= 0.0 { IN_AIR_FALLING_GRAVITY_MULT } else { 1.0 };
    Vec3::new(want.x, want.y, vz - gravity * dt * mult)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(n: Vec3, d: f32) -> Plane {
        Plane { n, d, dynamic_friction: 1.0, ..Plane::default() }
    }

    fn solve(vel: Vec3, planes: &[Plane]) -> SolverOut {
        let m = 700.0;
        simplex_solve(&SolverIn { pos: Vec3::ZERO, vel, max_surface_vel: Vec3::new(m, m, m), up: Vec3::new(0.0, 0.0, 1.0), dt: 1.0 / 54.0, min_dt: 1.0 / 54.0, planes })
    }

    /// (r959) A steep facet beside a body, by each controller's rule: the player's gets a vertical twin over 47 degrees, an NPC's only over 60
    /// (0x140E46BE0, maxSlope pi / 3); a walkable floor holds a slow walk of the player's, not of an NPC that asks to move.
    #[test]
    fn an_npc_has_its_own_max_slope_and_no_ground_hold() {
        struct Wall;
        impl Collision for Wall {
            fn start_points(&self, _: Vec3, _: f32) -> Vec<CdPoint> {
                Vec::new()
            }
            fn cast(&self, _: Vec3, _: Vec3) -> Vec<CdPoint> {
                Vec::new()
            }
            fn step_ray(&self, _: Vec3, _: Vec3) -> StepRay {
                StepRay::Wall
            }
            fn own_stairs(&self, _: Part) -> bool {
                false
            }
            fn own_triangle(&self, _: Part, _: Vec3, _: Vec3, _: f32) -> Option<bool> {
                Some(true)
            }
            fn own_ray(&self, _: Part, _: Vec3, _: Vec3) -> StepRay {
                StepRay::Wall
            }
        }
        let at = |deg: f32, npc: bool| {
            let (s, c) = dmath::sin_cos(deg * dmath::PI / 180.0);
            let pt = CdPoint { pos: Vec3::new(18.0, 0.0, 20.0), normal: Vec3::new(-s, 0.0, c), dist: 0.0, frac: 0.0, part: Part::default() };
            let mut planes = vec![plane(pt.normal, 0.0)];
            for_body(npc, || for_step(true, || skyrim_planes(&Wall, Vec3::ZERO, &[pt], &mut planes)));
            (planes.len(), planes[0].extra_down)
        };
        set_npc_controller(Some(true));
        set_npc_no_hold(Some(true));
        let got: Vec<_> = [(53.0, false), (53.0, true), (59.0, true), (61.0, true), (80.0, true)].map(|(d, n)| at(d, n).0).into();
        assert_eq!(got, [2, 1, 1, 2, 2]);
        assert_eq!((at(10.0, false).1, at(10.0, true).1), (GROUND_EXTRA_DOWN_FRICTION, 0.0));
        set_npc_no_hold(None);
        set_npc_controller(None);
    }

    #[test]
    fn a_floor_takes_out_the_downward_part_and_keeps_the_slide() {
        let out = solve(Vec3::new(100.0, 0.0, -50.0), &[plane(Vec3::new(0.0, 0.0, 1.0), 0.0)]);
        assert!((out.vel.x - 100.0).abs() < 1e-3 && out.vel.z.abs() < 1e-3, "{:?}", out.vel);
        assert!(out.inter[0].touched || out.dt > 0.0);
    }

    #[test]
    fn two_walls_leave_the_crease_and_three_stop_it() {
        let walls = [plane(Vec3::new(-1.0, 0.0, 0.0), 0.0), plane(Vec3::new(0.0, -1.0, 0.0), 0.0)];
        let out = solve(Vec3::new(100.0, 100.0, -20.0), &walls);
        assert!(out.vel.x.abs() < 1e-3 && out.vel.y.abs() < 1e-3 && (out.vel.z + 20.0).abs() < 1e-3, "crease: {:?}", out.vel);
        let box3 = [walls[0], walls[1], plane(Vec3::new(0.0, 0.0, 1.0), 0.0)];
        let out = solve(Vec3::new(100.0, 100.0, -20.0), &box3);
        assert!(len2(out.vel) < 1e-6, "corner: {:?}", out.vel);
    }

    #[test]
    fn a_plane_ahead_is_reached_then_followed() {
        // a wall 10 ahead, moving at 1000 for 1/54 s (18.5): free for 10, then along the wall
        let out = solve(Vec3::new(1000.0, 200.0, 0.0), &[plane(Vec3::new(-1.0, 0.0, 0.0), 10.0)]);
        assert!((out.pos.x - 10.0).abs() < 0.01, "stops at the wall: {:?}", out.pos);
        assert!(out.vel.x.abs() < 1e-3 && (out.vel.y - 200.0).abs() < 1e-3, "{:?} {:?}", out.pos, out.vel);
    }

    #[test]
    fn the_on_ground_velocity_follows_the_slope_at_the_asked_speed() {
        let n = Vec3::new(0.0, -0.5, 0.866_025_4); // a 30 degree slope rising to +y
        // from rest: the lifted motion's horizontal part, the vertical the body's own (0) plus gravity: the solver lifts it
        let v = on_ground_velocity(Vec3::new(0.0, 220.0, 0.0), n, 0.0, 690.0, 1.0 / 54.0);
        assert!((v.y - 220.0 * 0.866_025_4).abs() < 0.1 && (v.z + 690.0 / 54.0).abs() < 1e-3, "{v:?}");
        // already going up the slope: the velocity points up out of the ground, so it is turned horizontal (its length over
        // the ground's up component): the solver's plane lifts it again
        let up = on_ground_velocity(Vec3::new(0.0, 220.0, 0.0), n, 80.0, 690.0, 1.0 / 54.0);
        assert!(up.z.abs() < 1e-3 && up.y > 190.0, "{up:?}");
        let flat = on_ground_velocity(Vec3::new(220.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0), 0.0, 690.0, 1.0 / 54.0);
        assert!((flat.x - 220.0).abs() < 1e-3 && (flat.z + 690.0 / 54.0).abs() < 1e-3, "{flat:?}");
    }
}

#[cfg(test)]
mod slow_walk {
    //! Round 501: a body asked to walk slowly on a flat floor gets zero velocity from the solver. Not a crease: the floor
    //! alone holds it. The ground plane carries extraDownStaticFriction 5.77 (skyrim_planes); on a floor whose normal is
    //! exactly up, `one` (0x140B8BB40) finds no sideways direction (n x up = 0), so the whole horizontal motion is tested as
    //! up/down motion, and `dot(up, tangential) <= 0` (exactly 0 on a flat floor) picks the down friction: held while
    //! speed <= 5.77 x g x dt (73.7 units/s at the sim's 1/54 s, 207 at 1/20).
    //! Round 501b decompiled both open points (docs/re/CHARCTL.md): the exe does exactly this. 0x140B8BBEF: COMISS
    //! dot(up, tangential), 0; JBE -> extraDown (+0x28), so 0 takes the DOWN friction; the tangential (not the raw
    //! relative velocity) is tested; with |n x up|^2 <= 1.1920929e-07 the sideways split is skipped. 0x140E4482E: the 5.77
    //! is skipped only when bit 3 of the controller's flags (+0x228) is set, and no instruction in the exe sets that bit.
    //! So this pin is the ENGINE's rule for these inputs, not a porting error. Round 501c decompiled the inputs too: the
    //! press is exactly g dt (0x140E72C30, as `on_ground_velocity`), and dt is the rendered frame's Havok step
    //! (FUN_140E145B0 / FUN_140DFB3C0): the game holds the same walk at 54 or 60 frames a second and lets it go at 90.
    //! The sim's one step per 54 Hz tick is the only difference (docs/re/CHARCTL.md "The press into the floor and the
    //! step time").
    use super::*;

    fn ground(n: Vec3, d: f32) -> Plane {
        let l = dmath::sqrt(len2(n));
        Plane { n: Vec3::new(n.x / l, n.y / l, n.z / l), d, extra_down: GROUND_EXTRA_DOWN_FRICTION, dynamic_friction: 1.0, ..Plane::default() }
    }

    fn solve(vel: Vec3, planes: &[Plane], dt: f32) -> SolverOut {
        let m = 700.0;
        simplex_solve(&SolverIn { pos: Vec3::ZERO, vel, max_surface_vel: Vec3::new(m, m, m), up: Vec3::new(0.0, 0.0, 1.0), dt, min_dt: dt, planes })
    }

    const G: f32 = 690.0; // phys::GRAVITY

    /// The engine's rule (0x140B8BB40 + 0x140E44090, decompiled round 501b), pinned: the threshold is 5.77 g dt.
    #[test]
    fn a_flat_floor_holds_a_walk_slower_than_the_ground_friction_times_the_gravity_press() {
        let dt = 1.0 / 54.0;
        let floor = ground(Vec3::new(0.0, 0.0, 1.0), 0.0);
        let edge = ground(Vec3::new(0.16, 0.0, 0.99), 0.08); // the keep slab's west edge, 9 degrees off
        for (sp, held) in [(62.0f32, true), (70.0, true), (80.0, false), (150.0, false)] {
            let v = on_ground_velocity(Vec3::new(sp, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0), 0.0, G, dt);
            for planes in [&[floor][..], &[floor, edge][..]] {
                let out = solve(v, planes, dt).vel;
                assert_eq!(len2(out) == 0.0, held, "{sp} on {} planes: {out:?}", planes.len());
            }
        }
    }

    /// Round 501c (was the round 501 DEBT test, whose expectation at dt 1/54 was not the engine's): the engine steps the
    /// controller once per rendered frame with the frame time (FUN_140E145B0 writes +0x88 from DAT_141EC8278, FUN_140DFB3C0),
    /// and the on-ground press is exactly g dt (0x140E72C30). So the same 62 units/s ask is held at a 54 or 60 Hz frame and
    /// keeps its speed at a VR client's 90 Hz frame (threshold 5.77 g / 90 = 44).
    #[test]
    fn a_slow_walk_on_a_flat_floor_depends_on_the_frame_step() {
        let floor = ground(Vec3::new(0.0, 0.0, 1.0), 0.0);
        let edge = ground(Vec3::new(0.16, 0.0, 0.99), 0.08);
        for (hz, walks) in [(54.0f32, false), (60.0, false), (90.0, true), (120.0, true)] {
            let dt = 1.0 / hz;
            let v = on_ground_velocity(Vec3::new(62.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0), 0.0, G, dt);
            assert!((-v.z - G * dt).abs() < 1e-4, "the press is g dt: {v:?}");
            for planes in [&[floor][..], &[floor, edge][..]] {
                let out = solve(v, planes, dt).vel;
                if walks {
                    assert!((out.x - 62.0).abs() < 1e-3 && out.z.abs() < 1e-3, "{hz} Hz: {out:?}");
                } else {
                    assert_eq!(len2(out), 0.0, "{hz} Hz: {out:?}");
                }
            }
        }
    }
}
