//! A clean-room reader for the parts of a Skyrim SE NIF (20.2.0.7, Bethesda stream 100) the physics needs: the node
//! tree with its transforms, and the Havok blocks (`bhk*`) hanging off it: collision shapes as *primitives* (box,
//! sphere, capsule, convex hull, triangle mesh), rigid bodies with their mass data, and the ragdoll constraints.
//! Written from the documented NIF format and checked block by block against tools/nav/geometry.py's decoder, which
//! it must agree with (tests/import.rs). Only the game's own data is read, at run time; none of it is shipped.
//!
//! Every length is bounds-checked: a truncated or hostile file is an `Err`, never a panic. All arithmetic is
//! + - * / sqrt in f64 (and dmath for the rare trigonometric call), so the import is bit-identical on any machine.
//!
//! Units: shapes are read in Havok units (1 = about 70 game units, [`HAVOK`]); a placed shape's [`Xf`] carries the
//! scale, so `xf.apply(p)` takes a point in the shape's own units to the model's game units.

use std::collections::BTreeSet;

/// Game units per Havok unit (tools/nav/geometry.py HAVOK).
pub const HAVOK: f64 = 69.99124;

#[derive(Debug, Clone, PartialEq)]
pub struct NifError(pub String);
type R<T> = Result<T, NifError>;
fn err<T>(m: impl Into<String>) -> R<T> {
    Err(NifError(m.into()))
}

pub type V3 = [f64; 3];

/// A rigid transform with optional scale: `p' = m p + t` (m row-major, acting on column vectors).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xf {
    pub m: [[f64; 3]; 3],
    pub t: V3,
}

impl Xf {
    pub const IDENT: Xf = Xf { m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], t: [0.0; 3] };
    pub fn apply(&self, p: V3) -> V3 {
        let m = &self.m;
        [m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + self.t[0], m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + self.t[1], m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + self.t[2]]
    }
    pub fn apply_vec(&self, p: V3) -> V3 {
        let m = &self.m;
        [m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2], m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2], m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2]]
    }
    /// `self` after `o`: (self ∘ o)(p) = self(o(p)).
    pub fn then(&self, o: &Xf) -> Xf {
        let mut m = [[0.0; 3]; 3];
        for (i, row) in m.iter_mut().enumerate() {
            for (j, c) in row.iter_mut().enumerate() {
                *c = self.m[i][0] * o.m[0][j] + self.m[i][1] * o.m[1][j] + self.m[i][2] * o.m[2][j];
            }
        }
        Xf { m, t: self.apply(o.t) }
    }
    pub fn scaled(&self, s: f64) -> Xf {
        let mut m = self.m;
        for r in m.iter_mut() {
            for c in r.iter_mut() {
                *c *= s;
            }
        }
        Xf { m, t: self.t }
    }
    /// (uniform scale, pure rotation) if `m` is a uniformly scaled rotation to within `tol`; None otherwise (shear,
    /// non-uniform scale or a mirror).
    pub fn decompose(&self, tol: f64) -> Option<(f64, [[f64; 3]; 3])> {
        let col = |j: usize| [self.m[0][j], self.m[1][j], self.m[2][j]];
        let (c0, c1, c2) = (col(0), col(1), col(2));
        let n0 = dot(c0, c0).sqrt();
        if n0 < 1e-12 {
            return None;
        }
        for (a, b) in [(c0, c1), (c0, c2), (c1, c2)] {
            if dot(a, b).abs() > tol * n0 * n0 {
                return None;
            }
        }
        for c in [c1, c2] {
            if (dot(c, c).sqrt() - n0).abs() > tol * n0 {
                return None;
            }
        }
        let det = dot(cross(c0, c1), c2);
        if det <= 0.0 {
            return None;
        }
        let mut r = self.m;
        for row in r.iter_mut() {
            for c in row.iter_mut() {
                *c /= n0;
            }
        }
        Some((n0, r))
    }
}

pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// A unit quaternion (x, y, z, w) as a rotation matrix (geometry.py `_quat`).
pub fn quat_matrix(q: [f64; 4]) -> [[f64; 3]; 3] {
    let [x, y, z, w] = q;
    [[1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)], [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)], [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)]]
}

/// A rotation matrix as a unit quaternion (x, y, z, w), Shepperd's method.
pub fn matrix_quat(r: &[[f64; 3]; 3]) -> [f64; 4] {
    let tr = r[0][0] + r[1][1] + r[2][2];
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(r[2][1] - r[1][2]) / s, (r[0][2] - r[2][0]) / s, (r[1][0] - r[0][1]) / s, 0.25 * s]
    } else if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
        let s = (1.0 + r[0][0] - r[1][1] - r[2][2]).sqrt() * 2.0;
        [0.25 * s, (r[0][1] + r[1][0]) / s, (r[0][2] + r[2][0]) / s, (r[2][1] - r[1][2]) / s]
    } else if r[1][1] > r[2][2] {
        let s = (1.0 + r[1][1] - r[0][0] - r[2][2]).sqrt() * 2.0;
        [(r[0][1] + r[1][0]) / s, 0.25 * s, (r[1][2] + r[2][1]) / s, (r[0][2] - r[2][0]) / s]
    } else {
        let s = (1.0 + r[2][2] - r[0][0] - r[1][1]).sqrt() * 2.0;
        [(r[0][2] + r[2][0]) / s, (r[1][2] + r[2][1]) / s, 0.25 * s, (r[1][0] - r[0][1]) / s]
    };
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

/// One Havok collision shape, in its own units and frame.
#[derive(Clone, Debug, PartialEq)]
pub enum Geo {
    Box { half: V3 },
    Sphere { r: f64 },
    Capsule { a: V3, ra: f64, b: V3, rb: f64 },
    Hull { pts: Vec<V3> },
    Mesh { verts: Vec<V3>, tris: Vec<[u32; 3]> },
}

/// A shape placed in its model: `xf` takes the shape's units to the model's game units.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub geo: Geo,
    pub xf: Xf,
    /// Havok layer (SKYL), the low 7 bits of the collision filter
    pub layer: u8,
    pub material: u32,
}

/// The ragdoll constraint kinds (tools: nif.xml bhkRagdollConstraint, bhkLimitedHingeConstraint, bhkHingeConstraint,
/// bhkBallAndSocketConstraint, and the bhkMalleableConstraint that wraps any of them). Frames are in each body's own
/// frame, in Havok units; angles in radians.
#[derive(Clone, Debug, PartialEq)]
pub enum Joint {
    Ragdoll { twist_a: V3, plane_a: V3, motor_a: V3, pivot_a: V3, twist_b: V3, plane_b: V3, motor_b: V3, pivot_b: V3, cone: f64, plane_min: f64, plane_max: f64, twist_min: f64, twist_max: f64, friction: f64 },
    LimitedHinge { axis_a: V3, perp1_a: V3, perp2_a: V3, pivot_a: V3, axis_b: V3, perp1_b: V3, perp2_b: V3, pivot_b: V3, min: f64, max: f64, friction: f64 },
    Hinge { axis_a: V3, perp1_a: V3, perp2_a: V3, pivot_a: V3, axis_b: V3, perp1_b: V3, perp2_b: V3, pivot_b: V3 },
    Ball { pivot_a: V3, pivot_b: V3 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Constraint {
    /// rigid-body block indices
    pub a: usize,
    pub b: usize,
    pub joint: Joint,
    /// a bhkMalleableConstraint's strength (None for a plain constraint)
    pub strength: Option<f64>,
}

/// A bhkRigidBody and the node it hangs from.
#[derive(Clone, Debug)]
pub struct Body {
    pub block: usize,
    pub node: String,
    /// the node's world transform (rotation, translation in game units, scale)
    pub node_world: (Xf, f64),
    /// bhkRigidBodyT's own pose relative to the node (Havok units), if any
    pub offset: Option<Xf>,
    pub parts: Vec<Part>,
    pub layer: u8,
    /// the biped part number (the filter's `flagsAndPartNumber & 0x1F`): the death push and knock-downs scale by it
    /// (docs/re/RAGDOLL.md 1)
    pub part: u8,
    pub mass: f64,
    /// Havok's inertia tensor, 3 rows
    pub inertia: [[f64; 3]; 3],
    pub centre: V3,
    pub lin_damp: f64,
    pub ang_damp: f64,
    pub friction: f64,
    pub restitution: f64,
    pub max_lin: f64,
    pub max_ang: f64,
    pub motion: u8,
}

/// The node classes whose children are walked (geometry.py NODES).
const NODES: &[&str] = &["NiNode", "BSFadeNode", "BSLeafAnimNode", "BSMultiBoundNode", "BSOrderedNode", "BSTreeNode", "BSValueNode", "NiBillboardNode", "NiSwitchNode", "BSBlastNode", "BSDamageStage", "BSDebrisNode", "BSMasterParticleSystem", "NiLODNode", "BSRangeNode"];
const TRISHAPES: &[&str] = &["BSTriShape", "BSMeshLODTriShape", "BSLODTriShape"];

pub struct Nif<'a> {
    b: &'a [u8],
    types: Vec<String>,
    off: Vec<usize>,
    size: Vec<usize>,
    strings: Vec<String>,
    pub bsver: u32,
    /// shape or collision block kinds met and not understood
    pub skipped: BTreeSet<String>,
}

struct Walk {
    name: String,
    world: (Xf, f64),
    coll: i64,
}

impl<'a> Nif<'a> {
    fn u32(&self, o: usize) -> R<u32> {
        match self.b.get(o..o + 4) {
            Some(s) => Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]])),
            None => err(format!("read past end at {o}")),
        }
    }
    fn i32(&self, o: usize) -> R<i32> {
        Ok(self.u32(o)? as i32)
    }
    fn u16(&self, o: usize) -> R<u16> {
        match self.b.get(o..o + 2) {
            Some(s) => Ok(u16::from_le_bytes([s[0], s[1]])),
            None => err(format!("read past end at {o}")),
        }
    }
    fn u8(&self, o: usize) -> R<u8> {
        self.b.get(o).copied().ok_or(NifError(format!("read past end at {o}")))
    }
    fn f(&self, o: usize) -> R<f64> {
        Ok(f32::from_bits(self.u32(o)?) as f64)
    }
    fn v3(&self, o: usize) -> R<V3> {
        Ok([self.f(o)?, self.f(o + 4)?, self.f(o + 8)?])
    }
    fn count(&self, o: usize, each: usize) -> R<usize> {
        let n = self.u32(o)? as usize;
        if n.checked_mul(each).is_none_or(|x| o + 4 + x > self.b.len()) {
            return err(format!("count {n} at {o} overruns the file"));
        }
        Ok(n)
    }

    pub fn parse(b: &'a [u8]) -> R<Nif<'a>> {
        let Some(nl) = b.iter().position(|&c| c == b'\n') else { return err("no header line") };
        let mut me = Nif { b, types: vec![], off: vec![], size: vec![], strings: vec![], bsver: 0, skipped: BTreeSet::new() };
        let mut p = nl + 1;
        let ver = me.u32(p)?;
        if ver != 0x1402_0007 {
            return err(format!("NIF version {ver:x}"));
        }
        let n = me.u32(p + 9)? as usize;
        me.bsver = me.u32(p + 13)?;
        if n > b.len() {
            return err("block count");
        }
        p += 17;
        for _ in 0..3 {
            p += 1 + me.u8(p)? as usize;
        }
        let nt = me.u16(p)? as usize;
        p += 2;
        let mut types = Vec::with_capacity(nt);
        for _ in 0..nt {
            let k = me.count(p, 1)?;
            types.push(String::from_utf8_lossy(&b[p + 4..p + 4 + k]).into_owned());
            p += 4 + k;
        }
        let mut idx = Vec::with_capacity(n);
        for i in 0..n {
            idx.push(me.u16(p + 2 * i)? as usize);
        }
        p += 2 * n;
        let mut sizes = Vec::with_capacity(n);
        for i in 0..n {
            sizes.push(me.u32(p + 4 * i)? as usize);
        }
        p += 4 * n;
        let ns = me.u32(p)? as usize;
        p += 8;
        if ns > b.len() {
            return err("string count");
        }
        for _ in 0..ns {
            let k = me.count(p, 1)?;
            me.strings.push(String::from_utf8_lossy(&b[p + 4..p + 4 + k]).into_owned());
            p += 4 + k;
        }
        let ng = me.count(p, 4)?;
        p += 4 + 4 * ng;
        for i in 0..n {
            let t = types.get(idx[i] & 0x7FFF).ok_or(NifError("type index".into()))?;
            me.types.push(t.clone());
            me.off.push(p);
            me.size.push(sizes[i]);
            p += sizes[i];
        }
        if p > b.len() {
            return err("blocks overrun the file");
        }
        Ok(me)
    }

    pub fn blocks(&self) -> usize {
        self.types.len()
    }
    pub fn block_type(&self, k: usize) -> &str {
        &self.types[k]
    }

    fn ok(&self, k: i64) -> Option<usize> {
        if k >= 0 && (k as usize) < self.types.len() {
            Some(k as usize)
        } else {
            None
        }
    }

    /// NiAVObject fields of block k: name, flags, local (R, t, s), collision ref, end offset.
    fn av(&self, k: usize) -> R<(String, u32, [[f64; 3]; 3], V3, f64, i64, usize)> {
        let mut o = self.off[k];
        let name = self.i32(o)?;
        o += 4;
        o += 4 + 4 * self.count(o, 4)?;
        o += 4; // controller
        let flags = self.u32(o)?;
        let t = self.v3(o + 4)?;
        let mut r = [[0.0; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, c) in row.iter_mut().enumerate() {
                *c = self.f(o + 16 + 4 * (3 * i + j))?;
            }
        }
        let s = self.f(o + 52)?;
        let coll = self.i32(o + 56)? as i64;
        let nm = if name >= 0 { self.strings.get(name as usize).cloned().unwrap_or_default() } else { String::new() };
        Ok((nm, flags, r, t, s, coll, o + 60))
    }

    /// Every node with its world transform, in depth-first order. `ignore_root`: the game puts a reference's 3D root
    /// where the reference says, replacing the root node's own transform (geometry.py ROOT_LOCAL_IGNORED).
    fn walk(&self, ignore_root: bool) -> R<Vec<Walk>> {
        let mut out = vec![];
        let mut seen = BTreeSet::new();
        if self.types.is_empty() {
            return Ok(out);
        }
        self.walk_node(0, (Xf::IDENT, 1.0), ignore_root, &mut seen, &mut out)?;
        Ok(out)
    }

    fn walk_node(&self, k: usize, parent: (Xf, f64), ignore_root: bool, seen: &mut BTreeSet<usize>, out: &mut Vec<Walk>) -> R<()> {
        if !seen.insert(k) {
            return Ok(());
        }
        let t = self.types[k].as_str();
        let is_node = NODES.contains(&t);
        if !is_node && !TRISHAPES.contains(&t) {
            return Ok(());
        }
        let (name, _flags, mut r, mut tl, mut s, coll, o) = self.av(k)?;
        if k == 0 && ignore_root {
            r = Xf::IDENT.m;
            tl = [0.0; 3];
            s = 1.0;
        }
        let (pxf, sp) = parent;
        // NIF rotations act on column vectors: v_parent = R v s + t
        let rot = pxf.then(&Xf { m: r, t: [0.0; 3] });
        let moved = pxf.apply_vec([tl[0] * sp, tl[1] * sp, tl[2] * sp]);
        let world_xf = Xf { m: rot.m, t: [moved[0] + pxf.t[0], moved[1] + pxf.t[1], moved[2] + pxf.t[2]] };
        let world = (world_xf, sp * s);
        out.push(Walk { name, world, coll });
        if !is_node {
            return Ok(());
        }
        let n = self.count(o, 4)?;
        let mut kids = Vec::with_capacity(n);
        for i in 0..n {
            kids.push(self.i32(o + 4 + 4 * i)? as i64);
        }
        if t == "NiSwitchNode" {
            let mut e = o + 4 + 4 * n;
            e += 4 + 4 * self.count(e, 4)?;
            let active = self.u32(e + 2)? as usize;
            kids = kids.into_iter().enumerate().filter(|(j, _)| *j == active).map(|(_, c)| c).collect();
        }
        for c in kids {
            if let Some(c) = self.ok(c) {
                self.walk_node(c, world, ignore_root, seen, out)?;
            }
        }
        Ok(())
    }

    /// The model's collision as placed parts, in game units (geometry.py `Nif.parse().col`, but with the primitives
    /// kept): every collision object's rigid body, through its node's transform.
    pub fn collision(&mut self) -> R<Vec<Part>> {
        let walk = self.walk(true)?;
        let mut parts = vec![];
        for w in walk {
            let Some(c) = self.ok(w.coll) else { continue };
            if !matches!(self.types[c].as_str(), "bhkCollisionObject" | "bhkSPCollisionObject" | "bhkBlendCollisionObject") {
                continue;
            }
            let body = self.i32(self.off[c] + 6)? as i64;
            let Some(body) = self.ok(body) else { continue };
            if !self.types[body].starts_with("bhkRigidBody") {
                continue;
            }
            let o = self.off[body];
            let shape = self.i32(o)? as i64;
            let filt = self.u32(o + 4)?;
            // havok units -> nif units (collision ignores node scale)
            let mut t = w.world.0.scaled(HAVOK);
            if self.types[body] == "bhkRigidBodyT" {
                let tr = self.v3(o + 52)?;
                let q = [self.f(o + 68)?, self.f(o + 72)?, self.f(o + 76)?, self.f(o + 80)?];
                t = t.then(&Xf { m: quat_matrix(q), t: tr });
            }
            self.shape(shape, &t, (filt & 0x7F) as u8, 0, 0, &mut parts)?;
        }
        Ok(parts)
    }

    fn shape(&mut self, k: i64, t: &Xf, layer: u8, material: u32, depth: u32, out: &mut Vec<Part>) -> R<()> {
        let Some(k) = self.ok(k) else { return Ok(()) };
        if depth > 16 {
            return Ok(());
        }
        let o = self.off[k];
        let ty = self.types[k].clone();
        match ty.as_str() {
            "bhkMoppBvTreeShape" => {
                let c = self.i32(o)? as i64;
                self.shape(c, t, layer, material, depth + 1, out)?;
            }
            "bhkListShape" | "bhkConvexListShape" => {
                let n = self.count(o, 4)?;
                for i in 0..n {
                    let c = self.i32(o + 4 + 4 * i)? as i64;
                    self.shape(c, t, layer, material, depth + 1, out)?;
                }
            }
            "bhkTransformShape" | "bhkConvexTransformShape" => {
                // a column-major hkTransform: rotation rows then the translation row
                let mut d = [[0.0; 4]; 4];
                for (i, row) in d.iter_mut().enumerate() {
                    for (j, c) in row.iter_mut().enumerate() {
                        *c = self.f(o + 20 + 4 * (4 * i + j))?;
                    }
                }
                let m = Xf { m: [[d[0][0], d[1][0], d[2][0]], [d[0][1], d[1][1], d[2][1]], [d[0][2], d[1][2], d[2][2]]], t: [d[3][0], d[3][1], d[3][2]] };
                let c = self.i32(o)? as i64;
                let mat = self.u32(o + 4)?;
                self.shape(c, &t.then(&m), layer, mat, depth + 1, out)?;
            }
            "bhkConvexVerticesShape" => {
                let n = self.count(o + 32, 16)?;
                let mut pts = Vec::with_capacity(n);
                for i in 0..n {
                    pts.push(self.v3(o + 36 + 16 * i)?);
                }
                out.push(Part { geo: Geo::Hull { pts }, xf: *t, layer, material: self.u32(o)? });
            }
            "bhkBoxShape" => out.push(Part { geo: Geo::Box { half: self.v3(o + 16)? }, xf: *t, layer, material: self.u32(o)? }),
            "bhkSphereShape" => out.push(Part { geo: Geo::Sphere { r: self.f(o + 4)? }, xf: *t, layer, material: self.u32(o)? }),
            "bhkCapsuleShape" => out.push(Part { geo: Geo::Capsule { a: self.v3(o + 16)?, ra: self.f(o + 28)?, b: self.v3(o + 32)?, rb: self.f(o + 44)? }, xf: *t, layer, material: self.u32(o)? }),
            "bhkCompressedMeshShape" => {
                let d = self.i32(o + 52)? as i64;
                self.cms(d, t, layer, out)?;
            }
            "bhkNiTriStripsShape" => {
                // old-style mesh collision: NiTriStripsData, whose vertices are in NIF units, not Havok's
                let n = self.count(o + 48, 4)?;
                let nl = self.count(o + 52 + 4 * n, 4).unwrap_or(0);
                let mat = self.u32(o)?;
                for j in 0..n {
                    let d = self.i32(o + 52 + 4 * j)? as i64;
                    let Some(d) = self.ok(d) else { continue };
                    if self.types[d] != "NiTriStripsData" {
                        continue;
                    }
                    let lay = if j < nl { self.u8(o + 56 + 4 * n + 4 * j)? } else { 0 };
                    let (verts, tris) = self.strips(d)?;
                    out.push(Part { geo: Geo::Mesh { verts, tris }, xf: t.scaled(1.0 / HAVOK), layer: if lay != 0 { lay } else { layer }, material: mat });
                }
            }
            other => {
                self.skipped.insert(other.to_string());
            }
        }
        Ok(())
    }

    /// NiTriStripsData (20.2.0.7, Bethesda): vertices and triangles.
    fn strips(&self, k: usize) -> R<(Vec<V3>, Vec<[u32; 3]>)> {
        let o = self.off[k];
        let nv = self.u16(o + 4)? as usize;
        let has_v = self.u8(o + 8)? != 0;
        let mut p = o + 9;
        let mut verts = vec![];
        if has_v {
            for i in 0..nv {
                verts.push(self.v3(p + 12 * i)?);
            }
            p += 12 * nv;
        }
        let vf = self.u16(p)? as usize;
        p += 2 + 4;
        if self.u8(p)? != 0 {
            p += 12 * nv * if vf & 0x1000 != 0 { 3 } else { 1 };
        }
        p += 1 + 16;
        if self.u8(p)? != 0 {
            p += 16 * nv;
        }
        p += 1 + 8 * nv * (vf & 0x3F) + 2 + 4;
        let ns = self.u16(p + 2)? as usize;
        let mut lens = Vec::with_capacity(ns);
        for i in 0..ns {
            lens.push(self.u16(p + 4 + 2 * i)? as usize);
        }
        p += 4 + 2 * ns;
        let mut tris = vec![];
        if self.u8(p)? != 0 {
            p += 1;
            for sl in lens {
                let mut idx = Vec::with_capacity(sl);
                for i in 0..sl {
                    idx.push(self.u16(p + 2 * i)? as u32);
                }
                p += 2 * sl;
                for j in 0..sl.saturating_sub(2) {
                    let q = [idx[j], idx[j + 1], idx[j + 2]];
                    if q[0] != q[1] && q[1] != q[2] && q[0] != q[2] && q.iter().all(|&x| (x as usize) < nv) {
                        tris.push(q);
                    }
                }
            }
        }
        Ok((verts, tris))
    }

    /// bhkCompressedMeshShapeData: chunks of quantized triangle strips and lists, plus the "big" triangles.
    fn cms(&self, k: i64, t: &Xf, layer: u8, out: &mut Vec<Part>) -> R<()> {
        let Some(k) = self.ok(k) else { return Ok(()) };
        let mut o = self.off[k] + 4 * 5 + 32 + 2; // bit widths, error, AABB, welding/material type
        for _ in 0..3 {
            o += 4 + 4 * self.count(o, 4)?; // materials 32/16/8
        }
        let n = self.count(o, 8)?;
        let mut mats = Vec::with_capacity(n); // (material, havok filter)
        for j in 0..n {
            mats.push((self.u32(o + 4 + 8 * j)?, self.u32(o + 8 + 8 * j)?));
        }
        o += 4 + 8 * n;
        o += 4; // named materials
        let n = self.count(o, 32)?;
        let mut xforms = Vec::with_capacity(n);
        for j in 0..n {
            let b = o + 4 + 32 * j;
            xforms.push((self.v3(b)?, quat_matrix([self.f(b + 16)?, self.f(b + 20)?, self.f(b + 24)?, self.f(b + 28)?])));
        }
        o += 4 + 32 * n;
        let n = self.count(o, 16)?;
        let mut big_v = Vec::with_capacity(n);
        for j in 0..n {
            big_v.push(self.v3(o + 4 + 16 * j)?);
        }
        o += 4 + 16 * n;
        let n = self.count(o, 12)?;
        let mut big = Vec::with_capacity(n);
        for j in 0..n {
            let b = o + 4 + 12 * j;
            big.push((self.u16(b)? as usize, self.u16(b + 2)? as usize, self.u16(b + 4)? as usize, self.u32(b + 6)? as usize));
        }
        o += 4 + 12 * n;
        let pick = |m: usize| -> (u32, u8) {
            match mats.get(m) {
                Some(&(mat, f)) => (mat, if (f & 0x7F) != 0 { (f & 0x7F) as u8 } else { layer }),
                None => (0, layer),
            }
        };
        // big triangles: one part each would be wasteful; group by material index
        let mut groups: std::collections::BTreeMap<usize, Vec<[V3; 3]>> = Default::default();
        for (a, b, c, m) in big {
            if a < big_v.len() && b < big_v.len() && c < big_v.len() {
                groups.entry(m).or_default().push([big_v[a], big_v[b], big_v[c]]);
            }
        }
        for (m, tris) in groups {
            let (mat, lay) = pick(m);
            out.push(mesh_part(tris, t, lay, mat));
        }
        let n = self.count(o, 24)?;
        o += 4;
        for _ in 0..n {
            let tr = self.v3(o)?;
            let mi = self.u32(o + 16)? as usize;
            let xi = self.u16(o + 22)? as usize;
            o += 24;
            let nv = self.count(o, 2)?;
            let mut v: Vec<V3> = Vec::with_capacity(nv / 3);
            for j in 0..nv / 3 {
                let q = |i: usize| -> R<f64> { Ok(self.u16(o + 4 + 2 * (3 * j + i))? as f64 / 1000.0) };
                v.push([q(0)? + tr[0], q(1)? + tr[1], q(2)? + tr[2]]);
            }
            o += 4 + 2 * nv;
            let ni = self.count(o, 2)?;
            let mut idx = Vec::with_capacity(ni);
            for j in 0..ni {
                idx.push(self.u16(o + 4 + 2 * j)? as usize);
            }
            o += 4 + 2 * ni;
            let ns = self.count(o, 2)?;
            let mut strips = Vec::with_capacity(ns);
            for j in 0..ns {
                strips.push(self.u16(o + 4 + 2 * j)? as usize);
            }
            o += 4 + 2 * ns;
            o += 4 + 2 * self.count(o, 2)?; // welding
            if let Some((xt, xr)) = xforms.get(xi) {
                let x = Xf { m: *xr, t: *xt };
                for p in v.iter_mut() {
                    *p = x.apply(*p);
                }
            }
            let mut tris = vec![];
            let mut push = |a: usize, b: usize, c: usize| {
                if a != b && b != c && a != c && a < v.len() && b < v.len() && c < v.len() {
                    tris.push([v[a], v[b], v[c]]);
                }
            };
            let mut p = 0;
            for sl in strips {
                for j in 0..sl.saturating_sub(2) {
                    if p + j + 2 < idx.len() {
                        push(idx[p + j], idx[p + j + 1], idx[p + j + 2]);
                    }
                }
                p += sl;
            }
            let mut j = p;
            while j + 2 < ni {
                push(idx[j], idx[j + 1], idx[j + 2]);
                j += 3;
            }
            let (mat, lay) = pick(mi);
            out.push(mesh_part(tris, t, lay, mat));
        }
        Ok(())
    }

    // ---- skeletons and ragdolls

    /// Every rigid body on a node (a skeleton's bones), with the node's world transform and the body's mass data.
    pub fn bodies(&mut self) -> R<Vec<Body>> {
        let walk = self.walk(false)?;
        let mut bodies = vec![];
        for w in walk {
            let Some(c) = self.ok(w.coll) else { continue };
            if !matches!(self.types[c].as_str(), "bhkCollisionObject" | "bhkSPCollisionObject" | "bhkBlendCollisionObject") {
                continue;
            }
            let body = self.i32(self.off[c] + 6)? as i64;
            let Some(block) = self.ok(body) else { continue };
            if !self.types[block].starts_with("bhkRigidBody") {
                continue;
            }
            let o = self.off[block];
            let filt = self.u32(o + 4)?;
            let mut inertia = [[0.0; 3]; 3];
            for (i, row) in inertia.iter_mut().enumerate() {
                for (j, c) in row.iter_mut().enumerate() {
                    *c = self.f(o + 116 + 16 * i + 4 * j)?;
                }
            }
            let is_t = self.types[block] == "bhkRigidBodyT";
            let offset = if is_t { Some(Xf { m: quat_matrix([self.f(o + 68)?, self.f(o + 72)?, self.f(o + 76)?, self.f(o + 80)?]), t: self.v3(o + 52)? }) } else { None };
            let shape = self.i32(o)? as i64;
            let mut parts = vec![];
            // the shapes in the body's own frame and Havok units (the body's offset is the body's pose, not the shape's)
            self.shape(shape, &Xf::IDENT, (filt & 0x7F) as u8, 0, 0, &mut parts)?;
            bodies.push(Body {
                block,
                node: w.name,
                node_world: w.world,
                offset,
                parts,
                layer: (filt & 0x7F) as u8,
                part: ((filt >> 8) & 0x1F) as u8,
                mass: self.f(o + 180)?,
                inertia,
                centre: self.v3(o + 164)?,
                lin_damp: self.f(o + 184)?,
                ang_damp: self.f(o + 188)?,
                friction: self.f(o + 200)?,
                restitution: self.f(o + 208)?,
                max_lin: self.f(o + 212)?,
                max_ang: self.f(o + 216)?,
                motion: self.u8(o + 224)?,
            });
        }
        Ok(bodies)
    }

    /// All the ragdoll constraints in the file (plain and malleable), by rigid-body block index.
    pub fn constraints(&self) -> R<Vec<Constraint>> {
        let mut out = vec![];
        for k in 0..self.types.len() {
            let t = self.types[k].as_str();
            if !t.starts_with("bhk") || !t.ends_with("Constraint") {
                continue;
            }
            let o = self.off[k];
            if t == "bhkMalleableConstraint" {
                let ty = self.u32(o)?;
                let (a, b) = (self.i32(o + 8)?, self.i32(o + 12)?);
                let joint = match ty {
                    0 => self.ball(o + 20)?,
                    1 => self.hinge(o + 20)?,
                    2 => self.limited_hinge(o + 20)?,
                    7 => self.ragdoll(o + 20)?,
                    _ => continue,
                };
                let strength = self.f(o + self.size[k] - 4)?;
                out.push(Constraint { a: a as usize, b: b as usize, joint, strength: Some(strength) });
                continue;
            }
            let (a, b) = (self.i32(o + 4)?, self.i32(o + 8)?);
            let joint = match t {
                "bhkRagdollConstraint" => self.ragdoll(o + 16)?,
                "bhkLimitedHingeConstraint" => self.limited_hinge(o + 16)?,
                "bhkHingeConstraint" => self.hinge(o + 16)?,
                "bhkBallAndSocketConstraint" => self.ball(o + 16)?,
                _ => continue,
            };
            if a < 0 || b < 0 {
                continue;
            }
            out.push(Constraint { a: a as usize, b: b as usize, joint, strength: None });
        }
        Ok(out)
    }

    fn ball(&self, o: usize) -> R<Joint> {
        Ok(Joint::Ball { pivot_a: self.v3(o)?, pivot_b: self.v3(o + 16)? })
    }
    /// 8 vec4s: Axis A, Perp1 A, Perp2 A, Pivot A, Axis B, Perp1 B, Perp2 B, Pivot B
    fn hinge(&self, o: usize) -> R<Joint> {
        let v = |i: usize| self.v3(o + 16 * i);
        Ok(Joint::Hinge { axis_a: v(0)?, perp1_a: v(1)?, perp2_a: v(2)?, pivot_a: v(3)?, axis_b: v(4)?, perp1_b: v(5)?, perp2_b: v(6)?, pivot_b: v(7)? })
    }
    fn limited_hinge(&self, o: usize) -> R<Joint> {
        let v = |i: usize| self.v3(o + 16 * i);
        Ok(Joint::LimitedHinge { axis_a: v(0)?, perp1_a: v(1)?, perp2_a: v(2)?, pivot_a: v(3)?, axis_b: v(4)?, perp1_b: v(5)?, perp2_b: v(6)?, pivot_b: v(7)?, min: self.f(o + 128)?, max: self.f(o + 132)?, friction: self.f(o + 136)? })
    }
    /// 8 vec4s: Twist A, Plane A, Motor A, Pivot A, Twist B, Plane B, Motor B, Pivot B; then cone, plane min/max,
    /// twist min/max, max friction
    fn ragdoll(&self, o: usize) -> R<Joint> {
        let v = |i: usize| self.v3(o + 16 * i);
        let f = |i: usize| self.f(o + 128 + 4 * i);
        Ok(Joint::Ragdoll { twist_a: v(0)?, plane_a: v(1)?, motor_a: v(2)?, pivot_a: v(3)?, twist_b: v(4)?, plane_b: v(5)?, motor_b: v(6)?, pivot_b: v(7)?, cone: f(0)?, plane_min: f(1)?, plane_max: f(2)?, twist_min: f(3)?, twist_max: f(4)?, friction: f(5)? })
    }
}

fn mesh_part(tris: Vec<[V3; 3]>, t: &Xf, layer: u8, material: u32) -> Part {
    let mut verts = Vec::with_capacity(tris.len() * 3);
    let mut idx = Vec::with_capacity(tris.len());
    for tr in &tris {
        let base = verts.len() as u32;
        verts.extend_from_slice(tr);
        idx.push([base, base + 1, base + 2]);
    }
    Part { geo: Geo::Mesh { verts, tris: idx }, xf: *t, layer, material }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32s(v: &mut Vec<u8>, xs: &[f32]) {
        for x in xs {
            v.extend_from_slice(&x.to_le_bytes());
        }
    }

    /// A NIF built by hand: a root node at (10, 20, 30) turned a quarter about Z (its own transform, which collision
    /// ignores for the root) holding a node at (1, 2, 3) with a collision object -> bhkRigidBody -> bhkBoxShape, plus
    /// two rigid bodies joined by a malleable ragdoll constraint.
    fn build() -> Vec<u8> {
        let node = |name: i32, t: [f32; 3], r: [f32; 9], coll: i32, kids: &[i32]| {
            let mut b = vec![];
            b.extend_from_slice(&name.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes()); // extra data
            b.extend_from_slice(&(-1i32).to_le_bytes()); // controller
            b.extend_from_slice(&0u32.to_le_bytes()); // flags
            f32s(&mut b, &t);
            f32s(&mut b, &r);
            f32s(&mut b, &[1.0]);
            b.extend_from_slice(&0u32.to_le_bytes()); // properties? (collision ref comes at +56 from the flags)
            let at = b.len() - 4;
            b[at..at + 4].copy_from_slice(&coll.to_le_bytes());
            b.extend_from_slice(&(kids.len() as u32).to_le_bytes());
            for k in kids {
                b.extend_from_slice(&k.to_le_bytes());
            }
            b
        };
        let ident = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let quarter = [0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let mut blocks: Vec<(&str, Vec<u8>)> = vec![];
        blocks.push(("NiNode", node(-1, [10.0, 20.0, 30.0], quarter, -1, &[1])));
        blocks.push(("NiNode", node(-1, [1.0, 2.0, 3.0], ident, 2, &[])));
        let mut co = vec![];
        co.extend_from_slice(&1i32.to_le_bytes());
        co.extend_from_slice(&0u16.to_le_bytes());
        co.extend_from_slice(&3i32.to_le_bytes());
        blocks.push(("bhkCollisionObject", co));
        let rigid = |shape: i32, filt: u32, mass: f32| {
            let mut b = vec![0u8; 232];
            b[0..4].copy_from_slice(&shape.to_le_bytes());
            b[4..8].copy_from_slice(&filt.to_le_bytes());
            b[180..184].copy_from_slice(&mass.to_le_bytes());
            b
        };
        blocks.push(("bhkRigidBody", rigid(4, 0x0001_0201, 5.0)));
        let mut bx = vec![0u8; 32];
        bx[4..8].copy_from_slice(&0.1f32.to_le_bytes());
        for (i, x) in [0.5f32, 0.25, 1.0].iter().enumerate() {
            bx[16 + 4 * i..20 + 4 * i].copy_from_slice(&x.to_le_bytes());
        }
        blocks.push(("bhkBoxShape", bx));
        blocks.push(("bhkRigidBody", rigid(-1, 0, 7.0)));
        // bhkMalleableConstraint: type 7 (ragdoll), 2 entities (blocks 3 and 5), priority, then the descriptor, strength
        let mut mc = vec![];
        mc.extend_from_slice(&7u32.to_le_bytes());
        mc.extend_from_slice(&2u32.to_le_bytes());
        mc.extend_from_slice(&3i32.to_le_bytes());
        mc.extend_from_slice(&5i32.to_le_bytes());
        mc.extend_from_slice(&1u32.to_le_bytes());
        // twist A, plane A, motor A, pivot A, twist B, plane B, motor B, pivot B
        for v in [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.1, 0.2, 0.3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.4, 0.5, 0.6]] {
            f32s(&mut mc, &[v[0], v[1], v[2], 0.0]);
        }
        f32s(&mut mc, &[0.5, -0.25, 0.25, -0.1, 0.1, 10.0]);
        mc.push(0); // motor: none
        f32s(&mut mc, &[0.75]); // strength
        blocks.push(("bhkMalleableConstraint", mc));

        let mut types: Vec<&str> = vec![];
        for (t, _) in &blocks {
            if !types.contains(t) {
                types.push(t);
            }
        }
        let mut b = b"Gamebryo File Format, Version 20.2.0.7\n".to_vec();
        b.extend_from_slice(&0x1402_0007u32.to_le_bytes());
        b.push(1);
        b.extend_from_slice(&12u32.to_le_bytes());
        b.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
        b.extend_from_slice(&100u32.to_le_bytes());
        for _ in 0..3 {
            b.push(0);
        }
        b.extend_from_slice(&(types.len() as u16).to_le_bytes());
        for t in &types {
            b.extend_from_slice(&(t.len() as u32).to_le_bytes());
            b.extend_from_slice(t.as_bytes());
        }
        for (t, _) in &blocks {
            b.extend_from_slice(&(types.iter().position(|x| x == t).unwrap() as u16).to_le_bytes());
        }
        for (_, d) in &blocks {
            b.extend_from_slice(&(d.len() as u32).to_le_bytes());
        }
        b.extend_from_slice(&0u32.to_le_bytes()); // strings
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // groups
        for (_, d) in &blocks {
            b.extend_from_slice(d);
        }
        b
    }

    #[test]
    fn a_box_on_a_node_is_a_cuboid_placed_through_its_node() {
        let bytes = build();
        let mut n = Nif::parse(&bytes).unwrap();
        let parts = n.collision().unwrap();
        assert_eq!(parts.len(), 1, "{:?}", n.skipped);
        let p = &parts[0];
        assert_eq!(p.geo, Geo::Box { half: [0.5, 0.25, 1.0] });
        assert_eq!(p.layer, 1);
        // the root's own transform is ignored (the reference places it); the child node's translation counts
        assert!((p.xf.t[0] - 1.0).abs() < 1e-9 && (p.xf.t[1] - 2.0).abs() < 1e-9 && (p.xf.t[2] - 3.0).abs() < 1e-9, "{:?}", p.xf.t);
        assert!((p.xf.m[0][0] - HAVOK).abs() < 1e-9 && (p.xf.m[2][2] - HAVOK).abs() < 1e-9);
        // a corner of the box in the model's game units
        let c = p.xf.apply([0.5, 0.25, 1.0]);
        assert!((c[0] - (1.0 + 0.5 * HAVOK)).abs() < 1e-6 && (c[2] - (3.0 + HAVOK)).abs() < 1e-6);
    }

    #[test]
    fn a_malleable_ragdoll_constraint_keeps_its_wrapped_limits_and_strength() {
        let bytes = build();
        let n = Nif::parse(&bytes).unwrap();
        let cs = n.constraints().unwrap();
        assert_eq!(cs.len(), 1);
        assert_eq!((cs[0].a, cs[0].b), (3, 5));
        assert_eq!(cs[0].strength, Some(0.75));
        match &cs[0].joint {
            Joint::Ragdoll { pivot_a, pivot_b, cone, plane_min, plane_max, twist_min, twist_max, .. } => {
                assert!((pivot_a[1] - 0.2).abs() < 1e-6 && (pivot_b[2] - 0.6).abs() < 1e-6);
                assert_eq!((*cone, *plane_min, *plane_max, *twist_min, *twist_max), (0.5, -0.25, 0.25, -(0.1f32 as f64), 0.1f32 as f64));
            }
            j => panic!("{j:?}"),
        }
    }

    #[test]
    fn bodies_carry_their_mass_data() {
        let bytes = build();
        let mut n = Nif::parse(&bytes).unwrap();
        let bodies = n.bodies().unwrap();
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0].mass, 5.0);
        assert_eq!(bodies[0].parts.len(), 1);
    }

    #[test]
    fn truncated_and_corrupted_files_are_errors_not_panics() {
        let bytes = build();
        for cut in (0..bytes.len()).step_by(3) {
            if let Ok(mut n) = Nif::parse(&bytes[..cut]) {
                let _ = n.collision();
                let _ = n.bodies();
                let _ = n.constraints();
            }
        }
        // flip every byte in turn
        for i in 0..bytes.len() {
            let mut b = bytes.clone();
            b[i] ^= 0xFF;
            if let Ok(mut n) = Nif::parse(&b) {
                let _ = n.collision();
                let _ = n.bodies();
                let _ = n.constraints();
            }
        }
    }

    #[test]
    fn placements_compose_and_decompose() {
        let a = Xf { m: quat_matrix([0.0, 0.0, 0.7071067811865476, 0.7071067811865476]), t: [1.0, 2.0, 3.0] }.scaled(2.0);
        let (s, r) = a.decompose(1e-6).unwrap();
        assert!((s - 2.0).abs() < 1e-9);
        let q = matrix_quat(&r);
        assert!((q[2] - 0.7071067811865476).abs() < 1e-9);
        let mirrored = Xf { m: [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], t: [0.0; 3] };
        assert!(mirrored.decompose(1e-6).is_none());
        let stretched = Xf { m: [[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], t: [0.0; 3] };
        assert!(stretched.decompose(1e-6).is_none());
    }
}

/// One key of a keyframed angle (radians) with its Hermite tangents (NIF quadratic interpolation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AngleKey {
    pub t: f32,
    pub v: f32,
    pub fwd: f32,
    pub bwd: f32,
}

/// A hinged door's two animations (the NIF's `Open` and `Close` controller sequences): the Z-rotation keys of the door node.
#[derive(Clone, Debug, PartialEq)]
pub struct DoorAnim {
    pub open: Vec<AngleKey>,
    pub close: Vec<AngleKey>,
}

impl DoorAnim {
    /// The key value at time `t` seconds (clamped to the sequence): quadratic (Hermite) between keys, linear when no tangents.
    fn at(keys: &[AngleKey], t: f32) -> f32 {
        let (first, last) = (keys[0], keys[keys.len() - 1]);
        if t <= first.t {
            return first.v;
        }
        if t >= last.t {
            return last.v;
        }
        let mut i = 0;
        while keys[i + 1].t < t {
            i += 1;
        }
        let (a, b) = (keys[i], keys[i + 1]);
        let dt = b.t - a.t;
        let s = (t - a.t) / dt;
        let (s2, s3) = (s * s, s * s * s);
        (2.0 * s3 - 3.0 * s2 + 1.0) * a.v + (s3 - 2.0 * s2 + s) * dt * a.fwd + (-2.0 * s3 + 3.0 * s2) * b.v + (s3 - s2) * dt * b.bwd
    }

    /// The door's swing angle (radians, from closed) `secs` after it started opening (`opening`) or closing.
    pub fn angle(&self, opening: bool, secs: f32) -> f32 {
        if opening {
            Self::at(&self.open, secs) - self.open[0].v
        } else {
            Self::at(&self.close, secs) - self.close[self.close.len() - 1].v
        }
    }

    /// The largest angle the open animation reaches (signed).
    pub fn peak(&self) -> f32 {
        let mut best = 0.0f32;
        for k in &self.open {
            let a = k.v - self.open[0].v;
            if a.abs() > best.abs() {
                best = a;
            }
        }
        best
    }
}

impl<'a> Nif<'a> {
    /// A door model's `Open` / `Close` animations: the Z-rotation keys in each sequence's NiTransformData (XYZ euler keys, the
    /// other two axes constant at zero). None when the model has no two such sequences.
    /// A furniture model's markers (BSFurnitureMarkerNode, SSE layout): per marker its offset in the model, its heading
    /// (radians), animation type (1 sit, 2 sleep, 4 lean) and entry points, in the block's order (the marker index).
    pub fn furniture_markers(&self) -> Vec<(V3, f32, u16, u16)> {
        let mut out = Vec::new();
        for k in 0..self.blocks() {
            if self.block_type(k) != "BSFurnitureMarkerNode" {
                continue;
            }
            let o = self.off[k] + 4; // the extra data's name (a string index)
            let Ok(n) = self.count(o, 20) else { continue };
            for i in 0..n {
                let e = o + 4 + 20 * i;
                if let (Ok(v), Ok(h), Ok(a), Ok(p)) = (self.v3(e), self.f(e + 12), self.u16(e + 16), self.u16(e + 18)) {
                    out.push((v, h as f32, a, p));
                }
            }
        }
        out
    }

    pub fn door_anim(&self) -> Option<DoorAnim> {
        let mut seqs: Vec<Vec<AngleKey>> = Vec::new();
        let mut want = false;
        for k in 0..self.blocks() {
            match self.block_type(k) {
                "NiControllerSequence" => want = true,
                "NiTransformData" if want => {
                    want = false;
                    seqs.push(self.z_keys(self.off[k]).ok()??);
                }
                _ => {}
            }
        }
        if seqs.len() != 2 {
            return None;
        }
        let close = seqs.pop()?;
        let open = seqs.pop()?;
        Some(DoorAnim { open, close })
    }

    /// The hinge of a door model, in model space: the origin of the animated node (the one with the transform controller), i.e. the
    /// point the Open/Close keys turn it about, with the node's own turn at rest being none about Z. The model's root is placed by
    /// the reference, so its own transform is ignored (as `collision` does). None when no node carries a controller or its up axis is not Z.
    pub fn door_hinge(&self) -> Option<V3> {
        let walk = self.walk(true).ok()?;
        // the NiMultiTargetTransformController names the nodes its sequences animate (after the NiTimeController fields: next ref,
        // flags, frequency, phase, start, stop, target; then u16 count and the refs)
        let ctrl = (0..self.blocks()).find(|&k| self.types[k] == "NiMultiTargetTransformController")?;
        let o = self.off[ctrl] + 4 + 2 + 16 + 4;
        let n = self.b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))? as usize;
        if n == 0 {
            return None;
        }
        let k = self.ok(self.i32(o + 2).ok()? as i64)?;
        let (name, ..) = self.av(k).ok()?;
        let w = walk.iter().find(|w| w.name == name)?;
        let up = [w.world.0.m[0][2], w.world.0.m[1][2], w.world.0.m[2][2]];
        if up[0].abs() > 1e-4 || up[1].abs() > 1e-4 || (up[2] - 1.0).abs() > 1e-4 {
            return None;
        }
        Some(w.world.0.t)
    }

    fn z_keys(&self, mut o: usize) -> R<Option<Vec<AngleKey>>> {
        if self.u32(o)? == 0 {
            return Ok(None);
        }
        o += 4;
        if self.u32(o)? != 4 {
            return Ok(None);
        }
        o += 4;
        let mut z = Vec::new();
        for axis in 0..3 {
            let n = self.u32(o)? as usize;
            o += 4;
            if n == 0 {
                return Ok(None);
            }
            let it = self.u32(o)?;
            o += 4;
            let stride = match it {
                1 => 8,
                2 => 16,
                _ => return Ok(None),
            };
            if n > 64 || o + n * stride > self.b.len() {
                return err("rotation keys overrun");
            }
            for j in 0..n {
                let q = o + j * stride;
                let (t, v) = (self.f(q)? as f32, self.f(q + 4)? as f32);
                if axis < 2 {
                    if v != 0.0 {
                        return Ok(None);
                    }
                } else {
                    let (fwd, bwd) = if it == 2 { (self.f(q + 8)? as f32, self.f(q + 12)? as f32) } else { (0.0, 0.0) };
                    z.push(AngleKey { t, v, fwd, bwd });
                }
            }
            o += n * stride;
        }
        Ok(Some(z))
    }
}
