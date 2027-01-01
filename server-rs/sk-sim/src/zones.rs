//! Cells, load doors and trigger volumes: the world's places as deterministic sim state, so the server, the model gym and
//! the training sim run the same code (docs/design/interaction-gym.md "The model gym").
//!
//! - **Cells.** Which cell each entity is in (`cells`). A cell is a game form id; exteriors and interiors alike.
//! - **Load doors.** A door with a destination (`gates`: the ExtraTeleport of the placed door: the linked door's cell, the
//!   position and the heading the player is put at). `TESObjectDOOR::Activate` (docs/re/INTERACTION.md section 5): "else (a
//!   load door): the player is moved to the linked door's teleport marker (ExtraTeleport's position and rotation) with the
//!   load fade". No toggle, no animation window: a load door is not shared state, so two players through it at once both
//!   go through, each by their own activation. Decompiled; the rule is `gate_through`.
//! - **Trigger volumes.** An oriented box (`volumes`: half extents and the placed reference's Euler rotation), who is
//!   inside it (`inside`) and the reports not yet made (`pending`). The sim reports them as events (`Trigger { volume,
//!   who, enter }`); the host turns them into the scripts' OnTriggerEnter / OnTriggerLeave. The overlap rule is the
//!   engine's (docs/re/AI.md section 18, SkyrimVR.exe 1.4.15): the actor's character controller shape (`Controller`)
//!   against the primitive's Havok phantom (`overlaps`), and the trap listener's bookkeeping after each physics step
//!   (`update`).
//!
//! The data is static per region (set up by `Zone` inputs, like `Spawn`, or in the initial state); only `cells`,
//! `inside` and `pending` change, and all are in the state hash.

use crate::codec::{DecodeError, R, W};
use crate::dmath;
use crate::state::{flag, EntityId, Kind, State, Vec3};
use std::collections::{BTreeMap, BTreeSet};

/// A load door's destination: ExtraTeleport (the linked door's cell, where to put the traveller and which way it faces).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Gate {
    pub cell: u32,
    pub pos: Vec3,
    pub yaw: f32,
}

/// A trigger volume: half extents in the box's own frame and the placed reference's rotation (radians about x, y, z; the
/// engine's matrix is Rx(-x) * Ry(-y) * Rz(-z): clockwise about z first, then y, then x; `matrix`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Volume {
    pub half: Vec3,
    pub rot: Vec3,
    /// An XPRM type 2 primitive: a sphere of radius `half.x` (the shape phantom holds an hkpSphereShape, docs/re/AI.md 18)
    pub sphere: bool,
    /// the volume detects loose items and only them (the weapon racks' triggers: a weapon laid on the rack enters it, a person walking past does not); a
    /// quest trigger detects people and not items. The layer the engine's phantom filters on (ExtraCollisionData) is not in the export, so the scene or
    /// the host says which
    pub items: bool,
}

/// Havok's metre in game units is 1 / 0.0142875 (the exe's scale both ways).
const HK: f32 = 0.014_287_5;
/// The convex radius every convex shape gets (DAT_1431881AC, set at start-up from 0.05): the trigger's box and the
/// controller's hull both carry it.
pub const CONVEX_RADIUS: f32 = 0.05 / HK;
/// bhkWorld's collision tolerance (the world cinfo +0x54, 0.1).
pub const COLLISION_TOLERANCE: f32 = 0.1 / HK;
/// The proxy controller's keep distance (bhkCharProxyControllerCinfo +0x110, 0.05): it lifts the player's shape.
pub const KEEP_DISTANCE: f32 = 0.05 / HK;
/// The controller cinfo's step height before scaling (+0x50 = 0x3EE2C56D, 0.4429 = 31.0 units).
pub const STEP_HEIGHT: f32 = 0.442_871_3 / HK;
/// The human skeleton's BSBound "BBX" (meshes/actors/character/character assets/skeleton.nif): centre and half extents.
pub const HUMAN_BBX: (Vec3, Vec3) = (Vec3 { x: 0.0, y: 0.0, z: 64.0 }, Vec3 { x: 22.0, y: 14.0, z: 64.0 });

/// The 8 ring directions of the controller hull (DAT_141EC84C8 / DAT_141EC84E8).
const RING: [(f32, f32); 8] = [(1.0, 0.0), (0.707_106_77, 0.707_106_77), (0.0, 1.0), (-0.707_106_77, 0.707_106_77), (-1.0, 0.0), (-0.707_106_77, -0.707_106_77), (0.0, -1.0), (0.707_106_77, -0.707_106_77)];

/// An actor's character controller shape, its 18 hull points relative to the feet (plus `CONVEX_RADIUS` around them).
///
/// `bhkCharacterControllerCinfo::sub_140DBD2B0` (0x140E12230) from the skeleton's BBX bound, the reference's scale and
/// the controller kind (`Character::sub_1405CD010`: the player, or any actor while bUseCharacterRB:HAVOK is 0, gets the
/// proxy controller; everyone else the rigid-body one), for an upright bound (its half height not below either half
/// width): radius r = scale (hx + hy) / 2; a vertical segment of half length scale hz - r about the centre (scale cx,
/// scale cy, scale hz + 2 x the cinfo's vfunc +0x10: the keep distance for the proxy, 0 for the rigid body); the step
/// height max(scale x `STEP_HEIGHT`, 0.75 r). The default shape (cinfo +0x58 = 1) is the hull `0x140E19DD0` builds from
/// that segment, not the capsule: a bottom point r' below the segment's bottom, a ring of 8 at radius r' a step height
/// plus 0.1 m above it, a ring of 8 at radius r' r/2 above the segment's top and a top point r above it; for the rigid body
/// (the cinfo's +0xA5, set by its constructor) r' = r - CONVEX_RADIUS / 2 and the segment's bottom is raised by
/// CONVEX_RADIUS, for the proxy r' = r. A human at scale 1 spans the feet to 128 units up, as `!pick` measured.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Controller {
    pub points: [Vec3; 18],
}

impl Controller {
    /// None for a bound wider than it is tall (quadrupeds: three capsules, not ported).
    pub fn new(bbx: (Vec3, Vec3), scale: f32, proxy: bool) -> Option<Controller> {
        let (c, h) = bbx;
        let (hx, hy, hz) = (h.x * scale, h.y * scale, h.z * scale);
        if hz < hx || hz < hy {
            return None;
        }
        let r = (hx + hy) * 0.5;
        let half = hz - r;
        let lift = if proxy { 2.0 * KEEP_DISTANCE } else { 0.0 };
        let (cx, cy, cz) = (c.x * scale, c.y * scale, hz + lift);
        let step = (STEP_HEIGHT * scale).max(0.75 * r);
        let (ring_r, bottom) = if proxy { (r, cz - half) } else { (r - CONVEX_RADIUS * 0.5, cz - half + CONVEX_RADIUS) };
        let top = cz + half;
        let tip = bottom - ring_r;
        let low = tip + step + 0.1 / HK;
        let high = top + r * 0.5;
        let mut points = [Vec3::new(cx, cy, tip); 18];
        for (i, (dx, dy)) in RING.iter().enumerate() {
            points[1 + i] = Vec3::new(cx + ring_r * dx, cy + ring_r * dy, low);
            points[9 + i] = Vec3::new(cx + ring_r * dx, cy + ring_r * dy, high);
        }
        points[17] = Vec3::new(cx, cy, top + r);
        Some(Controller { points })
    }

    /// A human at scale 1: the player (proxy) or an NPC (rigid body).
    pub fn human(player: bool) -> Controller {
        Controller::new(HUMAN_BBX, 1.0, player).expect("the human bound is upright")
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Zones {
    pub cells: BTreeMap<EntityId, u32>,
    pub gates: BTreeMap<EntityId, Gate>,
    pub volumes: BTreeMap<EntityId, Volume>,
    pub inside: BTreeMap<EntityId, BTreeSet<EntityId>>,
    /// The reports queued and not yet made, oldest first (the TriggerEntry's event queue at +0x40): (who, enter).
    pub pending: BTreeMap<EntityId, Vec<(EntityId, bool)>>,
}

impl Zones {
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty() && self.gates.is_empty() && self.volumes.is_empty() && self.inside.is_empty() && self.pending.is_empty()
    }

    pub fn cell_of(&self, e: EntityId) -> u32 {
        self.cells.get(&e).copied().unwrap_or(0)
    }

    /// A body leaves the world: it is in no cell and inside no volume.
    pub fn forget(&mut self, e: EntityId) {
        self.cells.remove(&e);
        for set in self.inside.values_mut() {
            set.remove(&e);
        }
        self.inside.retain(|_, s| !s.is_empty());
        for q in self.pending.values_mut() {
            q.retain(|&(who, _)| who != e);
        }
        self.pending.retain(|_, q| !q.is_empty());
    }

    pub fn encode(&self, w: &mut W) {
        w.u32(self.cells.len() as u32);
        for (e, c) in &self.cells {
            w.u32(*e);
            w.u32(*c);
        }
        w.u32(self.gates.len() as u32);
        for (e, g) in &self.gates {
            w.u32(*e);
            w.u32(g.cell);
            w.f32(g.pos.x);
            w.f32(g.pos.y);
            w.f32(g.pos.z);
            w.f32(g.yaw);
        }
        w.u32(self.volumes.len() as u32);
        for (e, v) in &self.volumes {
            w.u32(*e);
            for f in [v.half.x, v.half.y, v.half.z, v.rot.x, v.rot.y, v.rot.z] {
                w.f32(f);
            }
            w.u8(v.sphere as u8 | (v.items as u8) << 1);
        }
        w.u32(self.inside.len() as u32);
        for (e, set) in &self.inside {
            w.u32(*e);
            w.u32(set.len() as u32);
            for who in set {
                w.u32(*who);
            }
        }
        w.u32(self.pending.len() as u32);
        for (e, q) in &self.pending {
            w.u32(*e);
            w.u32(q.len() as u32);
            for (who, enter) in q {
                w.u32(*who);
                w.u8(*enter as u8);
            }
        }
    }

    pub fn decode(r: &mut R) -> Result<Zones, DecodeError> {
        let mut z = Zones::default();
        for _ in 0..r.u32()? {
            z.cells.insert(r.u32()?, r.u32()?);
        }
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            z.gates.insert(e, Gate { cell: r.u32()?, pos: Vec3::new(r.f32()?, r.f32()?, r.f32()?), yaw: r.f32()? });
        }
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            let f: Vec<f32> = (0..6).map(|_| r.f32()).collect::<Result<_, _>>()?;
            let b = r.u8()?;
            z.volumes.insert(e, Volume { half: Vec3::new(f[0], f[1], f[2]), rot: Vec3::new(f[3], f[4], f[5]), sphere: b & 1 != 0, items: b & 2 != 0 });
        }
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            let mut set = BTreeSet::new();
            for _ in 0..r.u32()? {
                set.insert(r.u32()?);
            }
            z.inside.insert(e, set);
        }
        for _ in 0..r.u32()? {
            let e = r.u32()?;
            let mut q = Vec::new();
            for _ in 0..r.u32()? {
                q.push((r.u32()?, r.u8()? != 0));
            }
            z.pending.insert(e, q);
        }
        Ok(z)
    }
}

/// What an input defines (server only; static per region).
#[derive(Clone, PartialEq, Debug)]
pub enum Zone {
    Gate(Gate),
    Volume(Volume),
}

/// Does a sphere at `p` of radius `r` touch `vol` (its box with the convex radius around it, or its sphere) centred at
/// `centre`? The volume's point nearest `p`, in the world, when it does (a cone projectile's phantom against a placed
/// reference's collision: combat/shouts.rs).
pub fn sphere_touch(vol: &Volume, centre: Vec3, p: Vec3, r: f32) -> Option<Vec3> {
    let local = unrotate(vol.rot, p.sub(centre));
    if vol.sphere {
        let d = local.len();
        if d > vol.half.x + r {
            return None;
        }
        return Some(if d > vol.half.x { centre.add(p.sub(centre).scale(vol.half.x / d)) } else { p });
    }
    let q = Vec3::new(local.x.clamp(-vol.half.x, vol.half.x), local.y.clamp(-vol.half.y, vol.half.y), local.z.clamp(-vol.half.z, vol.half.z));
    if local.sub(q).len() > r + CONVEX_RADIUS {
        return None;
    }
    Some(centre.add(rotate(vol.rot, q)))
}

/// A trigger report: `who` crossed into / out of `volume`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Crossing {
    pub volume: EntityId,
    pub who: EntityId,
    pub enter: bool,
}

/// The placed reference's rotation matrix, row by row: the engine's `NiMatrix3::SetEulerAnglesXYZ` (the 3D root's local
/// rotation, which the trigger's shape phantom takes), Rx(-x) * Ry(-y) * Rz(-z) on a column vector: clockwise about z
/// first, then y, then x. The same matrix places the statics the navmeshes lie on (tools/nav/geometry.py `ref_matrix`).
fn matrix(rot: Vec3) -> [Vec3; 3] {
    let (sx, cx) = dmath::sin_cos(rot.x);
    let (sy, cy) = dmath::sin_cos(rot.y);
    let (sz, cz) = dmath::sin_cos(rot.z);
    [
        Vec3::new(cy * cz, cy * sz, -sy),
        Vec3::new(sx * sy * cz - cx * sz, sx * sy * sz + cx * cz, sx * cy),
        Vec3::new(cx * sy * cz + sx * sz, cx * sy * sz - sx * cz, cx * cy),
    ]
}

/// Rotates `v` by the reference's matrix: the box's frame to the world.
pub fn rotate(rot: Vec3, v: Vec3) -> Vec3 {
    let m = matrix(rot);
    Vec3::new(dot(m[0], v), dot(m[1], v), dot(m[2], v))
}

/// The inverse rotation (the matrix's transpose): world to the box's frame.
fn unrotate(rot: Vec3, v: Vec3) -> Vec3 {
    let m = matrix(rot);
    Vec3::new(m[0].x * v.x + m[1].x * v.y + m[2].x * v.z, m[0].y * v.x + m[1].y * v.y + m[2].y * v.z, m[0].z * v.x + m[1].z * v.y + m[2].z * v.z)
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

/// The point of the affine hull of `w` nearest the origin, with its barycentric weights (None when degenerate).
fn affine_nearest(w: &[Vec3]) -> Option<(Vec3, [f32; 4])> {
    let p0 = w[0];
    let e: Vec<Vec3> = w[1..].iter().map(|p| p.sub(p0)).collect();
    let k = e.len();
    let mut g = [[0.0f32; 3]; 3];
    let mut rhs = [0.0f32; 3];
    for i in 0..k {
        for j in 0..k {
            g[i][j] = dot(e[i], e[j]);
        }
        rhs[i] = -dot(e[i], p0);
    }
    let mu: [f32; 3] = match k {
        0 => [0.0; 3],
        1 => {
            if g[0][0] <= 1e-12 {
                return None;
            }
            [rhs[0] / g[0][0], 0.0, 0.0]
        }
        2 => {
            let det = g[0][0] * g[1][1] - g[0][1] * g[1][0];
            if det.abs() <= 1e-9 * (g[0][0] * g[1][1]).max(1e-12) {
                return None;
            }
            [(rhs[0] * g[1][1] - g[0][1] * rhs[1]) / det, (g[0][0] * rhs[1] - rhs[0] * g[1][0]) / det, 0.0]
        }
        _ => {
            let det3 = |m: [[f32; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
            let det = det3(g);
            if det.abs() <= 1e-9 * (g[0][0] * g[1][1] * g[2][2]).max(1e-12) {
                return None;
            }
            let mut mu = [0.0; 3];
            for (c, m) in mu.iter_mut().enumerate() {
                let mut gc = g;
                for (row, r) in gc.iter_mut().zip(rhs) {
                    row[c] = r;
                }
                *m = det3(gc) / det;
            }
            mu
        }
    };
    let mut p = p0;
    let mut lam = [0.0f32; 4];
    lam[0] = 1.0;
    for i in 0..k {
        p = p.add(e[i].scale(mu[i]));
        lam[i + 1] = mu[i];
        lam[0] -= mu[i];
    }
    Some((p, lam))
}

/// The point of the simplex `w` (1 to 4 points) nearest the origin, and the smallest sub-simplex holding it: every face
/// whose affine nearest point lies inside it (all weights >= 0), the nearest of those.
fn simplex_nearest(w: &[Vec3]) -> (Vec3, Vec<Vec3>) {
    let n = w.len();
    let mut best: Option<(f32, Vec3, Vec<Vec3>)> = None;
    for mask in 1u32..(1 << n) {
        let sub: Vec<Vec3> = (0..n).filter(|i| mask & (1 << i) != 0).map(|i| w[i]).collect();
        let Some((p, lam)) = affine_nearest(&sub) else { continue };
        if lam[..sub.len()].iter().any(|&l| l < 0.0) {
            continue;
        }
        let d = dot(p, p);
        if best.as_ref().is_none_or(|b| d < b.0) {
            best = Some((d, p, sub));
        }
    }
    let (_, p, sub) = best.expect("a single point is always a face");
    (p, sub)
}

/// The squared distance between the convex hull of `a` and the box of half extents `half` at the origin (GJK on the
/// Minkowski difference, at most 64 iterations; 0 when they meet).
fn hull_box_dist_sq(a: &[Vec3], half: Vec3) -> f32 {
    let support = |d: Vec3| {
        let mut best = a[0];
        let mut bd = dot(best, d);
        for &p in &a[1..] {
            let v = dot(p, d);
            if v > bd {
                bd = v;
                best = p;
            }
        }
        // B's support along -d, subtracted
        let off = Vec3::new(if d.x > 0.0 { half.x } else { -half.x }, if d.y > 0.0 { half.y } else { -half.y }, if d.z > 0.0 { half.z } else { -half.z });
        best.add(off)
    };
    let mut v = support(Vec3::new(1.0, 0.0, 0.0));
    let mut w: Vec<Vec3> = vec![v];
    for _ in 0..64 {
        let vv = dot(v, v);
        if vv <= 1e-10 {
            return 0.0;
        }
        let p = support(v.scale(-1.0));
        if vv - dot(v, p) <= 1e-6 * vv || w.contains(&p) {
            break;
        }
        w.push(p);
        let (nv, nw) = simplex_nearest(&w);
        v = nv;
        w = nw;
        if w.len() == 4 {
            return 0.0;
        }
    }
    dot(v, v)
}

/// Does the controller of an actor standing at `feet` overlap the trigger volume centred at `centre`?
///
/// `TESObjectREFR::sub_140293540` (0x1402A38F0) gives a box primitive (collision layer from ExtraCollisionData,
/// L_ACTORZONE 22 without it) an hkpAabbPhantom over its world box (centre +- half extents) when the reference is
/// unrotated (an exact identity matrix) and its layer is not L_PROJECTILEZONE (23); otherwise an hkpSimpleShapePhantom
/// holding an hkpBoxShape of those half extents and `CONVEX_RADIUS`. The trap listener (TriggerEntry::sub_1403A6D20,
/// 0x1403B6890) reads the AABB phantom's overlapping collidables, and asks the shape phantom for its penetrations
/// (`getPenetrations` with an all-pairs collector). So:
/// - unrotated: the box against the controller's broadphase AABB: its hull's box grown by `CONVEX_RADIUS` and by half the
///   world's `COLLISION_TOLERANCE` (Havok's broadphase margin);
/// - rotated: the two convex shapes, each with its convex radius, interpenetrating (their cores closer than the sum).
pub fn overlaps(v: &Volume, centre: Vec3, feet: Vec3, body: &Controller) -> bool {
    if v.sphere {
        // an hkpSimpleShapePhantom holding an hkpSphereShape: the sphere's radius is its own convex radius (Havok's), so the
        // hull's core must come within the radius plus the hull's convex radius of the centre
        let pts: Vec<Vec3> = body.points.iter().map(|p| feet.add(*p).sub(centre)).collect();
        let reach = v.half.x + CONVEX_RADIUS;
        return hull_box_dist_sq(&pts, Vec3::ZERO) < reach * reach;
    }
    if v.rot == Vec3::ZERO {
        let grow = CONVEX_RADIUS + COLLISION_TOLERANCE * 0.5;
        let (mut lo, mut hi) = (body.points[0], body.points[0]);
        for p in &body.points[1..] {
            lo = Vec3::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z));
            hi = Vec3::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z));
        }
        let rel = feet.sub(centre);
        let axis = |l: f32, h: f32, f: f32, half: f32| f + l - grow <= half && -half <= f + h + grow;
        return axis(lo.x, hi.x, rel.x, v.half.x) && axis(lo.y, hi.y, rel.y, v.half.y) && axis(lo.z, hi.z, rel.z, v.half.z);
    }
    let pts: Vec<Vec3> = body.points.iter().map(|p| unrotate(v.rot, feet.add(*p).sub(centre))).collect();
    let reach = 2.0 * CONVEX_RADIUS;
    hull_box_dist_sq(&pts, v.half) < reach * reach
}

/// The trap listener after each physics step (bhkTrapListener::Func1 0x1403B7A10 -> TriggerEntry::sub_1403A6D20 for
/// every trigger, in the sim once per tick), in ascending volume id:
/// - a reference whose trigger is disabled or deleted (flags 0x820) or has no 3D is skipped whole (here: a disabled
///   volume forgets who was inside and what it had queued, and reports the enters again when enabled);
/// - every overlapping body is looked up in the trigger's list (SE 25501): a new one is added and an enter queued; one
///   already there is marked seen. A living actor counts only through its controller (layer 30) or a non-body
///   collidable; its ragdoll only when it is dead (`Actor` vfunc +0x4D0) or `Character::sub_1405E31B0` (the sim has only
///   the controllers: players and living NPCs);
/// - the sweep (SE 25503) drops whoever was not seen this step and queues their leave;
/// - one queued report is made, oldest first (SE 25502: OnTriggerEnter SE 25571 / OnTriggerLeave SE 25572). The listener
///   drains the whole queue only when its flag +0x28 is set (its setter is not traced); otherwise one per trigger per step.
///
/// Not ported: OnTrigger (SE 25570, while inside, at most every fTriggerEventDelayMS:Havok 500 ms per trigger), other
/// references in a trigger (dropped items, corpses), an activator trigger's conditions, the actors' order (Havok's
/// broadphase order; here ascending id).
pub fn update(state: &mut State) -> Vec<Crossing> {
    let mut out = Vec::new();
    if state.ext.zones.volumes.is_empty() {
        return out;
    }
    let (player, npc) = (Controller::human(true), Controller::human(false));
    // a loose item's body: a 10-unit box on the floor (a weapon lying on a rack: its own collision shape is the model's, not exported)
    let item = Controller::new((Vec3 { x: 0.0, y: 0.0, z: 5.0 }, Vec3 { x: 5.0, y: 5.0, z: 5.0 }), 1.0, false).expect("an upright box");
    let vols: Vec<(EntityId, Volume)> = state.ext.zones.volumes.iter().map(|(&e, v)| (e, *v)).collect();
    for (vid, vol) in vols {
        let Some(ve) = state.entities.get(&vid) else { continue };
        let (centre, vcell, off) = (ve.pos, state.ext.zones.cell_of(vid), ve.has(flag::DISABLED));
        if off {
            state.ext.zones.inside.remove(&vid);
            state.ext.zones.pending.remove(&vid);
            continue;
        }
        let mut now = BTreeSet::new();
        for (&id, e) in &state.entities {
            let loose_item = vol.items && e.kind == Kind::Prop && e.has(flag::DYNAMIC);
            let actor = matches!(e.kind, Kind::Player | Kind::Npc) && !vol.items;
            if !(actor || loose_item) || e.has(flag::DEAD) {
                continue;
            }
            if vcell != 0 && state.ext.zones.cell_of(id) != 0 && state.ext.zones.cell_of(id) != vcell {
                continue; // another cell: not in this volume
            }
            let body = if e.kind == Kind::Player { &player } else if loose_item { &item } else { &npc };
            if overlaps(&vol, centre, e.pos, body) {
                now.insert(id);
            }
        }
        let before = state.ext.zones.inside.get(&vid).cloned().unwrap_or_default();
        let q = state.ext.zones.pending.entry(vid).or_default();
        q.extend(now.difference(&before).map(|&who| (who, true)));
        q.extend(before.difference(&now).map(|&who| (who, false)));
        if !q.is_empty() {
            let (who, enter) = q.remove(0);
            out.push(Crossing { volume: vid, who, enter });
        }
        if q.is_empty() {
            state.ext.zones.pending.remove(&vid);
        }
        if now.is_empty() {
            state.ext.zones.inside.remove(&vid);
        } else {
            state.ext.zones.inside.insert(vid, now);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_round_trips() {
        let r = Vec3::new(0.2376, -0.1827, 0.5761);
        let v = Vec3::new(10.0, -20.0, 30.0);
        let w = unrotate(r, rotate(r, v));
        assert!((w.x - v.x).abs() < 1e-3 && (w.y - v.y).abs() < 1e-3 && (w.z - v.z).abs() < 1e-3, "{w:?}");
    }

    /// The engine's convention (round 354): `NiMatrix3::SetEulerAnglesXYZ`. A heading is clockwise seen from above (a
    /// quarter turn takes the box's own +y, north, to the world's +x, east); about z first, then y, then x.
    #[test]
    fn the_matrix_is_the_engines_clockwise_z_then_y_then_x() {
        let q = dmath::PI / 2.0;
        let near = |a: Vec3, b: Vec3| (a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4 && (a.z - b.z).abs() < 1e-4;
        let (x, y, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        assert!(near(rotate(Vec3::new(0.0, 0.0, q), y), x), "heading east: {:?}", rotate(Vec3::new(0.0, 0.0, q), y));
        assert!(near(rotate(Vec3::new(q, 0.0, 0.0), z), y), "pitched a quarter: up goes north");
        assert!(near(rotate(Vec3::new(0.0, q, 0.0), x), z), "rolled a quarter: east goes up");
        // (x, y) a quarter each: about y first (x -> z, z -> -x), then about x (z -> y): the box's x lies along the world's y,
        // its z along the world's x (x first would stand its z along the world's y)
        let r = Vec3::new(q, q, 0.0);
        assert!(near(rotate(r, x), y) && near(rotate(r, z), Vec3::new(-1.0, 0.0, 0.0)), "{:?} {:?}", rotate(r, x), rotate(r, z));
    }

    fn boxed(half: [f32; 3], rot: [f32; 3]) -> Volume {
        Volume { half: Vec3::new(half[0], half[1], half[2]), rot: Vec3::new(rot[0], rot[1], rot[2]), sphere: false, items: false }
    }

    /// MQ105's 000649BC (defaultSetStageTrigSCRIPT, 5 -> 20) in High Hrothgar, turned (pi/2, pi/2, 0): a band across both
    /// front doors (x -773..377, y -2583..-2207), which the game fired 0.1 s after a player came in by 000877A4. The old
    /// order (x first) stood it as a strip between the doors (x -361..-35) that no body coming in crossed.
    #[test]
    fn high_hrothgars_entry_box_spans_both_front_doors() {
        let v = boxed([187.8, 163.01, 574.92], [1.5708, 1.5708, 0.0]);
        let c = Vec3::new(-198.3, -2395.0, -853.2);
        let p = Controller::human(true);
        // where the two load doors (000877A4, 000877D0) put a player: the outer doors' teleport markers
        assert!(overlaps(&v, c, Vec3::new(-609.339, -2562.655, -992.0), &p), "in by 000877A4");
        assert!(overlaps(&v, c, Vec3::new(272.817, -2575.526, -992.0), &p), "in by 000877D0");
        assert!(overlaps(&v, c, Vec3::new(170.8, -2393.8, -992.0), &p), "a navmesh vertex of the hall's floor");
        // up the hall, inside the old strip (y to -1820) and 250 past the band
        assert!(!overlaps(&v, c, Vec3::new(-198.0, -1950.0, -992.0), &p));
        assert!(!overlaps(&v, c, Vec3::new(-609.0, -2700.0, -992.0), &p), "behind the door");
    }

    /// Other turned story boxes of the catalogue against their cells' navmesh vertices (feet on the floor the game walks):
    /// each point is deep inside the box by the engine's matrix and 120+ outside it by the old one (or the reverse).
    #[test]
    fn turned_catalogue_boxes_lie_on_their_floors() {
        let p = Controller::human(true);
        let at = |half, rot, c: [f32; 3], f: [f32; 3]| overlaps(&boxed(half, rot), Vec3::new(c[0], c[1], c[2]), Vec3::new(f[0], f[1], f[2]), &p);
        // 020143F5 (cell 0200140A), three angles
        assert!(at([208.0, 208.0, 1150.11], [-1.884, 1.267, 4.4508], [-453.7, 354.9, -694.5], [489.9, 767.5, -619.9]));
        // 000F5762 (cell 0002E760), pitch and heading
        assert!(at([348.45, 1062.41, 194.25], [5.6374, 0.0, 2.4832], [-804.3, 1032.3, 311.0], [-208.3, 573.0, -94.8]));
        // 000EB210 (cell 00015251), three angles: one vertex in, one (the old matrix's) out
        assert!(at([143.79, 644.68, 450.77], [-0.2233, 0.1866, 5.3972], [734.6, 4294.0, -574.0], [344.5, 4581.9, -781.6]));
        assert!(!at([143.79, 644.68, 450.77], [-0.2233, 0.1866, 5.3972], [734.6, 4294.0, -574.0], [1086.9, 4693.0, -757.1]));
        // heading only, thin boxes across a passage: 0005A19C (cell 00039850) and 0010F586 (cell 000414DD); the
        // counter-clockwise heading held no navmesh vertex at all
        assert!(at([520.12, 74.21, 191.42], [0.0, 0.0, 3.9028], [3436.8, 9295.3, -382.8], [3235.0, 9472.4, -560.5]));
        assert!(at([261.0, 58.0, 196.0], [0.0, 0.0, 2.3832], [-172.4, -3459.8, 2337.7], [-299.8, -3592.1, 2140.8]));
        // the mirror of that last point across the box's centre line (the old heading's side): out
        assert!(!at([261.0, 58.0, 196.0], [0.0, 0.0, 2.3832], [-172.4, -3459.8, 2337.7], [-45.0, -3592.1, 2140.8]));
    }

    #[test]
    fn the_human_controller_spans_the_feet_to_128_up() {
        let npc = Controller::human(false);
        let player = Controller::human(true);
        let span = |c: &Controller| c.points.iter().fold((f32::MAX, f32::MIN), |(l, h), p| (l.min(p.z), h.max(p.z)));
        let (b, t) = span(&npc);
        assert!((t - 128.0).abs() < 1e-3 && (b - 5.25).abs() < 1e-2, "the rigid body's bottom point is raised: {b} {t}");
        let (b, t) = span(&player);
        assert!((b - 7.0).abs() < 1e-2 && (t - 135.0).abs() < 1e-2, "the proxy rides its keep distance up: {b} {t}");
        assert!((player.points[1].x - 18.0).abs() < 1e-4, "ring radius (22 + 14) / 2");
        assert!((npc.points[1].x - (18.0 - CONVEX_RADIUS * 0.5)).abs() < 1e-4);
        // the lower ring a step (31) + 0.1 m above the bottom point
        assert!((player.points[1].z - (7.0 + 31.0 + 7.0)).abs() < 1e-2, "{}", player.points[1].z);
        let (_, gh) = HUMAN_BBX;
        assert!(Controller::new((Vec3::ZERO, Vec3::new(gh.z, gh.y, gh.x)), 1.0, false).is_none(), "a bound lying down");
    }

    #[test]
    fn an_unrotated_box_uses_the_broadphase_aabb() {
        let v = Volume { half: Vec3::new(100.0, 50.0, 80.0), rot: Vec3::ZERO, sphere: false, items: false };
        let c = Vec3::new(1000.0, 1000.0, 500.0);
        let npc = Controller::human(false);
        let reach = 18.0 - CONVEX_RADIUS * 0.5 + CONVEX_RADIUS + COLLISION_TOLERANCE * 0.5; // the hull's half width + margins
        assert!(overlaps(&v, c, Vec3::new(1000.0, 1000.0, 450.0), &npc), "feet inside");
        assert!(overlaps(&v, c, Vec3::new(1000.0, 1000.0, 300.0), &npc), "head reaches up into the box");
        assert!(!overlaps(&v, c, Vec3::new(1000.0, 1200.0, 450.0), &npc));
        assert!(overlaps(&v, c, Vec3::new(1000.0, 1050.0 + reach - 0.01, 450.0), &npc));
        assert!(!overlaps(&v, c, Vec3::new(1000.0, 1050.0 + reach + 0.01, 450.0), &npc));
        // the AABB's corner: diagonal reach is the box's, not a round one
        assert!(overlaps(&v, c, Vec3::new(1100.0 + reach - 0.01, 1050.0 + reach - 0.01, 450.0), &npc));
    }

    #[test]
    fn a_turned_box_tests_the_shapes_with_their_convex_radii() {
        let v = Volume { half: Vec3::new(200.0, 20.0, 80.0), rot: Vec3::new(0.0, 0.0, dmath::PI / 2.0), sphere: false, items: false };
        let c = Vec3::ZERO;
        let p = Controller::human(true);
        // turned a quarter: its long side (x) now runs along world y
        assert!(overlaps(&v, c, Vec3::new(0.0, 150.0, -60.0), &p));
        assert!(!overlaps(&v, c, Vec3::new(150.0, 0.0, -60.0), &p));
        // its face at world x = 20: the ring's vertex at +x is 18 out, the two convex radii add 7
        let gap = 2.0 * CONVEX_RADIUS;
        assert!(overlaps(&v, c, Vec3::new(-(20.0 + 18.0 + gap - 0.05), 0.0, -60.0), &p));
        assert!(!overlaps(&v, c, Vec3::new(-(20.0 + 18.0 + gap + 0.05), 0.0, -60.0), &p));
        // above the head: the top point (135 for the player) against the box's floor
        let floor = -80.0;
        assert!(overlaps(&v, c, Vec3::new(0.0, 0.0, floor - 135.0 - gap + 0.05), &p));
        assert!(!overlaps(&v, c, Vec3::new(0.0, 0.0, floor - 135.0 - gap - 0.05), &p));
    }

    #[test]
    fn gjk_matches_a_point_against_a_box() {
        let half = Vec3::new(10.0, 20.0, 30.0);
        assert!((hull_box_dist_sq(&[Vec3::new(13.0, 24.0, 0.0)], half) - 25.0).abs() < 1e-3);
        assert_eq!(hull_box_dist_sq(&[Vec3::new(1.0, 2.0, 3.0)], half), 0.0);
        let seg = [Vec3::new(-50.0, 25.0, 0.0), Vec3::new(50.0, 25.0, 0.0)];
        assert!((hull_box_dist_sq(&seg, half) - 25.0).abs() < 1e-3);
        let tet = [Vec3::new(-100.0, -100.0, -100.0), Vec3::new(100.0, -100.0, -100.0), Vec3::new(0.0, 100.0, -100.0), Vec3::new(0.0, 0.0, 100.0)];
        assert_eq!(hull_box_dist_sq(&tet, half), 0.0, "a body around the box");
    }

    #[test]
    fn a_sphere_phantom_reaches_its_radius_plus_the_hulls_skin() {
        let v = Volume { half: Vec3::new(120.0, 120.0, 120.0), rot: Vec3::ZERO, sphere: true, items: false };
        let c = Vec3::new(0.0, 0.0, 100.0);
        let body = Controller::human(true);
        assert!(overlaps(&v, c, Vec3::new(0.0, 0.0, 0.0), &body), "standing in it");
        assert!(overlaps(&v, c, Vec3::new(130.0, 0.0, 0.0), &body), "the hull's ring and skin reach in");
        assert!(!overlaps(&v, c, Vec3::new(300.0, 0.0, 0.0), &body), "well outside");
        assert!(!overlaps(&v, c, Vec3::new(0.0, 0.0, -300.0), &body), "far below it");
    }
}
