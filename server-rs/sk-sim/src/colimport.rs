//! Skyrim's collision into Rapier, faithfully: a cell's placed references (`<site>-refs.json`) plus their models'
//! NIFs (read by nif.rs) become Rapier cuboids, balls, capsules, convex hulls, compounds and triangle meshes with the
//! right transforms and collision groups, instead of the triangle soup of the geometry.py cache (npz.rs). Havok's
//! own distinctions survive: a crate stays a box, a barrel a hull, a wall a mesh.
//!
//! Placement, filtering and layers follow tools/nav/geometry.py `build` (which the tests compare against, volume by
//! surface): a reference's rotation is applied clockwise about Z, then Y, then X; editor markers, actors and
//! non-model bases carry no collision; placed primitive boxes are invisible walls (layer 27) or trigger volumes (12).
//! The landscape is not in any NIF: it is taken from the npz's ref = -1 triangles when one is given.
//!
//! Known gaps (documented in docs/design/sim-import.md): Havok's convex radius is not added to hulls and boxes (the
//! geometry.py cache doesn't either); per-shape material, friction and restitution are not imported (every static
//! uses friction 0.7); MOPP trees are dropped (Rapier builds its own BVH).

use crate::dmath::{cos64, sin64};
use crate::nif::{matrix_quat, Geo, Nif, Part, Xf, HAVOK, V3};
use crate::npz::CellCollision;
use crate::phys::{membership, UNITS_PER_M};
use rapier3d::math::{Pose, Rotation, Vector};
use rapier3d::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- a minimal JSON reader (refs.json)

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, k: &str) -> Option<&Json> {
        match self {
            Json::Obj(o) => o.iter().find(|(n, _)| n == k).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn num(&self) -> Option<f64> {
        if let Json::Num(n) = self {
            Some(*n)
        } else {
            None
        }
    }
    pub fn str(&self) -> Option<&str> {
        if let Json::Str(s) = self {
            Some(s)
        } else {
            None
        }
    }
    pub fn obj(&self) -> Option<&[(String, Json)]> {
        if let Json::Obj(o) = self {
            Some(o)
        } else {
            None
        }
    }
    pub fn arr(&self) -> Option<&[Json]> {
        if let Json::Arr(a) = self {
            Some(a)
        } else {
            None
        }
    }
}

pub fn parse_json(s: &str) -> Result<Json, String> {
    parse_json_with(s, None)
}

/// (r1039) `parse_json` for a reader that asks for a few keys: a value under any other key is read past (the same text is refused with
/// the same error) and left out, not built.
pub fn parse_json_keys(s: &str, keep: &[&str]) -> Result<Json, String> {
    parse_json_with(s, Some(keep))
}

fn parse_json_with(s: &str, keep: Option<&[&str]>) -> Result<Json, String> {
    struct P<'a> {
        keep: Option<&'a [&'a str]>,
        b: &'a [u8],
        i: usize,
    }
    impl P<'_> {
        fn ws(&mut self) {
            while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
        }
        /// `past`: read past it, building nothing (a string comes back empty, an array or object without its values).
        fn val(&mut self, depth: u32, past: bool) -> Result<Json, String> {
            if depth > 64 {
                return Err("too deep".into());
            }
            self.ws();
            let Some(&c) = self.b.get(self.i) else { return Err("eof".into()) };
            match c {
                b'{' => {
                    self.i += 1;
                    let mut o = vec![];
                    loop {
                        self.ws();
                        if self.b.get(self.i) == Some(&b'}') {
                            self.i += 1;
                            return Ok(Json::Obj(o));
                        }
                        let Json::Str(k) = self.val(depth + 1, past)? else { return Err("key".into()) };
                        self.ws();
                        if self.b.get(self.i) != Some(&b':') {
                            return Err("colon".into());
                        }
                        self.i += 1;
                        if past || self.keep.is_some_and(|ks| !ks.contains(&k.as_str())) {
                            self.val(depth + 1, true)?;
                        } else {
                            let v = self.val(depth + 1, false)?;
                            o.push((k, v));
                        }
                        self.ws();
                        if self.b.get(self.i) == Some(&b',') {
                            self.i += 1;
                        }
                    }
                }
                b'[' => {
                    self.i += 1;
                    let mut a = vec![];
                    loop {
                        self.ws();
                        if self.b.get(self.i) == Some(&b']') {
                            self.i += 1;
                            return Ok(Json::Arr(a));
                        }
                        let v = self.val(depth + 1, past)?;
                        if !past {
                            a.push(v);
                        }
                        self.ws();
                        if self.b.get(self.i) == Some(&b',') {
                            self.i += 1;
                        }
                    }
                }
                b'"' => {
                    self.i += 1;
                    let mut out = Vec::new();
                    while let Some(&c) = self.b.get(self.i) {
                        self.i += 1;
                        match c {
                            b'"' => return Ok(Json::Str(String::from_utf8_lossy(&out).into_owned())),
                            b'\\' => {
                                let e = *self.b.get(self.i).ok_or("eof")?;
                                self.i += 1;
                                match e {
                                    b'n' => out.push(b'\n'),
                                    b't' => out.push(b'\t'),
                                    b'r' => out.push(b'\r'),
                                    b'u' => {
                                        let h = std::str::from_utf8(self.b.get(self.i..self.i + 4).ok_or("eof")?).map_err(|_| "u")?;
                                        let cp = u32::from_str_radix(h, 16).map_err(|_| "u")?;
                                        self.i += 4;
                                        let mut buf = [0u8; 4];
                                        out.extend_from_slice(char::from_u32(cp).unwrap_or('?').encode_utf8(&mut buf).as_bytes());
                                    }
                                    o => out.push(o),
                                }
                            }
                            c if !past => out.push(c),
                            _ => {}
                        }
                    }
                    Err("eof in string".into())
                }
                b't' | b'f' | b'n' => {
                    let rest = &self.b[self.i..];
                    for (w, v) in [(&b"true"[..], Json::Bool(true)), (&b"false"[..], Json::Bool(false)), (&b"null"[..], Json::Null)] {
                        if rest.starts_with(w) {
                            self.i += w.len();
                            return Ok(v);
                        }
                    }
                    Err("literal".into())
                }
                _ => {
                    let st = self.i;
                    while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                        self.i += 1;
                    }
                    std::str::from_utf8(&self.b[st..self.i]).ok().and_then(|t| t.parse::<f64>().ok()).map(Json::Num).ok_or_else(|| format!("number at {st}"))
                }
            }
        }
    }
    let mut p = P { keep, b: s.as_bytes(), i: 0 };
    p.val(0, false)
}

// ---------------------------------------------------------------- references

/// A placed reference, as `<site>-refs.json` lists it (index = ref id in the npz).
#[derive(Clone, Debug)]
pub struct Placement {
    /// the reference's form id (0 when the list has none)
    pub form: u32,
    pub model: String,
    pub pos: V3,
    pub rot: V3,
    pub scale: f64,
    pub base_type: String,
    pub kind: String,
    pub edid: String,
    /// a placed primitive box: (type, half extents)
    pub primitive: Option<(i64, V3)>,
    /// in which phases of the world the reference is enabled (`on` in the list: bit 0 start, bit 1 attack, bit 2 after; all when the list does not say): a barricade
    /// that only the Civil War siege enables, Helgen's gate that the dragon opens, are not all there at once
    pub on: u8,
    /// stored in the worldspace's persistent cell (placed by its position all the same)
    pub persistent: bool,
}

pub fn read_refs(text: &str) -> Result<Vec<Placement>, String> {
    let j = parse_json(text)?;
    let refs = j.get("refs").and_then(Json::arr).ok_or("no refs")?;
    let v3 = |j: Option<&Json>| -> V3 {
        let a = j.and_then(Json::arr).unwrap_or(&[]);
        let g = |i: usize| a.get(i).and_then(Json::num).unwrap_or(0.0);
        [g(0), g(1), g(2)]
    };
    Ok(refs
        .iter()
        .map(|r| Placement {
            form: r.get("form").and_then(Json::str).and_then(|f| u32::from_str_radix(f, 16).ok()).unwrap_or(0),
            model: r.get("model").and_then(Json::str).unwrap_or("").to_string(),
            pos: v3(r.get("pos")),
            rot: v3(r.get("rot")),
            scale: r.get("scale").and_then(Json::num).unwrap_or(1.0),
            base_type: r.get("type").and_then(Json::str).unwrap_or("").to_string(),
            kind: r.get("kind").and_then(Json::str).unwrap_or("").to_string(),
            edid: r.get("edid").and_then(Json::str).unwrap_or("").to_string(),
            on: r.get("on").map_or(7, |o| {
                let bit = |k: &str, v: u8| if matches!(o.get(k), Some(Json::Bool(false))) { 0 } else { v };
                bit("start", 1) | bit("attack", 2) | bit("after", 4)
            }),
            persistent: matches!(r.get("persistent"), Some(Json::Bool(true))),
            primitive: r.get("primitive").and_then(|p| Some((p.get("type")?.num()? as i64, v3(p.get("bounds"))))),
        })
        .collect())
}

/// A reference's placement: its rotation (radians) turns the model clockwise about Z, then Y, then X
/// (world = Rx(-rx) Ry(-ry) Rz(-rz) local * scale + pos; geometry.py `ref_matrix`).
pub fn ref_xf(pos: V3, rot: V3, scale: f64) -> Xf {
    let [rx, ry, rz] = rot;
    let (sx, cx) = (sin64(rx), cos64(rx));
    let (sy, cy) = (sin64(ry), cos64(ry));
    let (sz, cz) = (sin64(rz), cos64(rz));
    let rxm = Xf { m: [[1.0, 0.0, 0.0], [0.0, cx, sx], [0.0, -sx, cx]], t: [0.0; 3] };
    let rym = Xf { m: [[cy, 0.0, -sy], [0.0, 1.0, 0.0], [sy, 0.0, cy]], t: [0.0; 3] };
    let rzm = Xf { m: [[cz, sz, 0.0], [-sz, cz, 0.0], [0.0, 0.0, 1.0]], t: [0.0; 3] };
    let mut x = rxm.then(&rym).then(&rzm).scaled(scale);
    x.t = pos;
    x
}

// ---------------------------------------------------------------- model files

/// Where the extracted meshes are (SK_MESH_DIR overrides): the geometry pool the training sim built from the game's
/// own archives.
pub fn mesh_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("SK_MESH_DIR") {
        dirs.push(d.into());
    }
    let mut homes: Vec<String> = crate::devdirs::home().into_iter().collect();
    // the plugin under Proton: WINEHOMEDIR is the Unix home as an NT path (\??\Z:\home\<user>); HOME may not be passed
    // through (client/src/Sim.cpp finds the cell cache the same way)
    if let Some(w) = std::env::var("WINEHOMEDIR").ok().filter(|_| !crate::devdirs::only()) {
        homes.push(w.trim_start_matches("\\??\\").to_string());
    }
    for h in homes {
        dirs.push(Path::new(&h).join(".cache/sk-allq/meshes"));
        dirs.push(Path::new(&h).join("sk-allq/catalog/geo-pool/meshes"));
    }
    dirs.into_iter().filter(|d| d.is_dir()).collect()
}

/// Where models come from when not (only) the extracted mesh folders: the game's own archives (`bake`). Set once by the process that bakes.
pub static MODEL_SOURCE: std::sync::OnceLock<Box<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>> = std::sync::OnceLock::new();

pub fn read_model(dirs: &[PathBuf], model: &str) -> Option<Vec<u8>> {
    if let Some(src) = MODEL_SOURCE.get() {
        // the model as the game names it: under `meshes\`
        return src(&format!("meshes\\{}", model.to_lowercase().replace('/', "\\")));
    }
    let rel = model.to_lowercase().replace('\\', "/");
    dirs.iter().find_map(|d| std::fs::read(d.join(&rel)).ok())
}

// ---------------------------------------------------------------- the import

/// A cell's collision as placed primitives: (ref index, part in cell game units), plus the landscape triangles.
#[derive(Default)]
pub struct CellImport {
    pub parts: Vec<(i32, Part)>,
    pub land: Vec<[[f32; 3]; 3]>,
    pub land_layer: Vec<u8>,
    /// models named by a reference and not found / not parsed
    pub missing: Vec<String>,
    pub unparsed: Vec<String>,
    /// block kinds met and not understood
    pub skipped: Vec<String>,
}

pub fn is_marker_model(model: &str) -> bool {
    is_marker(model)
}

fn is_marker(model: &str) -> bool {
    let m = model.to_lowercase().replace('/', "\\");
    m.rsplit('\\').next().is_some_and(|f| f.starts_with("marker") || f.starts_with("autoloadmarker")) || m.starts_with("markers\\")
}

/// Read and parse a model's collision parts once (None if absent or unparsed, noted in `out`).
pub fn load_model(models: &mut BTreeMap<String, Option<Vec<Part>>>, out: &mut CellImport, skipped: &mut std::collections::BTreeSet<String>, dirs: &[PathBuf], key: &str) {
    if models.contains_key(key) {
        return;
    }
    let parts = match read_model(dirs, key) {
        None => {
            out.missing.push(key.to_string());
            None
        }
        Some(bytes) => match Nif::parse(&bytes).and_then(|mut n| {
            let p = n.collision();
            skipped.extend(std::mem::take(&mut n.skipped));
            p
        }) {
            Ok(p) => Some(p),
            Err(e) => {
                out.unparsed.push(format!("{key}: {}", e.0));
                None
            }
        },
    };
    models.insert(key.to_string(), parts);
}

/// Place every reference's collision (geometry.py `build`'s rules). `land`: a cell npz, whose ref = -1 triangles are
/// the landscape.
pub fn import_cell(refs: &[Placement], dirs: &[PathBuf], land: Option<&CellCollision>) -> CellImport {
    let mut out = CellImport::default();
    let mut models: BTreeMap<String, Option<Vec<Part>>> = BTreeMap::new();
    let mut skipped = std::collections::BTreeSet::new();
    for (i, r) in refs.iter().enumerate() {
        let i = i as i32;
        let xf = ref_xf(r.pos, r.rot, r.scale);
        if let Some((ty, half)) = r.primitive {
            if ty == 1 && matches!(r.base_type.as_str(), "STAT" | "ACTI") && !matches!(r.edid.as_str(), "PlaneMarker" | "RoomMarker" | "PortalMarker") {
                // a placed box: invisible walls (CollisionMarker) and trigger volumes (activators)
                out.parts.push((i, Part { geo: Geo::Box { half }, xf, layer: if r.base_type == "ACTI" { 12 } else { 27 }, material: 0 }));
            }
        }
        if r.kind == "ACHR" || r.model.is_empty() || is_marker(&r.model) || matches!(r.base_type.as_str(), "NPC_" | "LVLN" | "SOUN" | "TXST") {
            continue;
        }
        let key = r.model.to_lowercase().replace('\\', "/");
        load_model(&mut models, &mut out, &mut skipped, dirs, &key);
        if let Some(Some(parts)) = models.get(&key) {
            for p in parts {
                out.parts.push((i, Part { geo: p.geo.clone(), xf: xf.then(&p.xf), layer: p.layer, material: p.material }));
            }
        }
    }
    out.skipped = skipped.into_iter().collect();
    if let Some(c) = land {
        for ((t, &l), &r) in c.tris.iter().zip(&c.layer).zip(&c.refidx) {
            if r < 0 {
                out.land.push(*t);
                out.land_layer.push(l);
            }
        }
    }
    out
}

impl CellImport {
    /// A content hash of the placed parts and the landscape (the world identity the replay logs carry).
    pub fn identity(&self) -> u64 {
        let mut buf: Vec<u8> = vec![];
        let f = |buf: &mut Vec<u8>, x: f64| buf.extend_from_slice(&(x as f32).to_bits().to_le_bytes());
        for (r, p) in &self.parts {
            buf.extend_from_slice(&r.to_le_bytes());
            buf.push(p.layer);
            for row in p.xf.m {
                for x in row {
                    f(&mut buf, x);
                }
            }
            for x in p.xf.t {
                f(&mut buf, x);
            }
            match &p.geo {
                Geo::Box { half } => half.iter().for_each(|&x| f(&mut buf, x)),
                Geo::Sphere { r } => f(&mut buf, *r),
                Geo::Capsule { a, ra, b, rb } => {
                    a.iter().chain(b).for_each(|&x| f(&mut buf, x));
                    f(&mut buf, *ra);
                    f(&mut buf, *rb);
                }
                Geo::Hull { pts } => pts.iter().flatten().for_each(|&x| f(&mut buf, x)),
                Geo::Mesh { verts, tris } => {
                    verts.iter().flatten().for_each(|&x| f(&mut buf, x));
                    tris.iter().flatten().for_each(|&x| buf.extend_from_slice(&x.to_le_bytes()));
                }
            }
        }
        for (t, l) in self.land.iter().zip(&self.land_layer) {
            t.iter().flatten().for_each(|&x| buf.extend_from_slice(&x.to_bits().to_le_bytes()));
            buf.push(*l);
        }
        xxhash_rust::xxh3::xxh3_64(&buf)
    }
}

// ---------------------------------------------------------------- triangulation (the comparison with geometry.py)

fn ball_points(c: V3, r: f64) -> Vec<V3> {
    // geometry.py `_ball`: the poles and three rings of 8
    let mut pts = vec![[c[0], c[1], c[2] + r], [c[0], c[1], c[2] - r]];
    let pi = crate::dmath::PI as f64;
    for el in [-pi / 4.0, 0.0, pi / 4.0] {
        for k in 0..8 {
            let t = 2.0 * pi * k as f64 / 8.0;
            pts.push([c[0] + r * cos64(el) * cos64(t), c[1] + r * cos64(el) * sin64(t), c[2] + r * sin64(el)]);
        }
    }
    pts
}

/// The hull of points as triangles (hull.rs), `[]` for fewer than 4 points or a flat set.
pub fn hull_triangles(pts: &[V3]) -> Vec<[V3; 3]> {
    match crate::hull::convex_hull(pts) {
        Some((vs, ts)) => ts.iter().map(|t| t.map(|i| vs[i as usize])).collect(),
        None => vec![],
    }
}

/// A Rapier convex shape from points, built through hull.rs. `k` scales the points (shape units to metres).
fn hull_shape(pts: &[V3], k: f64) -> Option<SharedShape> {
    let (vs, ts) = crate::hull::convex_hull(pts)?;
    SharedShape::convex_mesh(vs.iter().map(|q| Vector::new((q[0] * k) as f32, (q[1] * k) as f32, (q[2] * k) as f32)).collect(), &ts)
}

/// A part's surface as triangles in the cell's game units, the way geometry.py triangulates it (balls and capsules
/// as the same 8-sided polyhedra, boxes and hulls as their exact hulls, meshes as they are).
pub fn part_triangles(p: &Part) -> Vec<[V3; 3]> {
    let tri = |pts: &[V3]| hull_triangles(pts);
    let local: Vec<[V3; 3]> = match &p.geo {
        Geo::Box { half: [hx, hy, hz] } => {
            let mut c = vec![];
            for x in [-hx, *hx] {
                for y in [-hy, *hy] {
                    for z in [-hz, *hz] {
                        c.push([x, y, z]);
                    }
                }
            }
            tri(&c)
        }
        Geo::Sphere { r } => tri(&ball_points([0.0; 3], *r)),
        Geo::Capsule { a, ra, b, rb } => {
            let mut pts = ball_points(*a, *ra);
            pts.extend(ball_points(*b, *rb));
            tri(&pts)
        }
        Geo::Hull { pts } => tri(pts),
        Geo::Mesh { verts, tris } => tris.iter().map(|t| t.map(|i| verts[i as usize])).collect(),
    };
    local.into_iter().map(|t| t.map(|q| p.xf.apply(q))).collect()
}

// ---------------------------------------------------------------- Rapier colliders

pub(crate) fn metres(p: V3) -> Vector {
    Vector::new((p[0] / HAVOK) as f32, (p[1] / HAVOK) as f32, (p[2] / HAVOK) as f32)
}

/// One placed part's Rapier shape and pose (metres), or its triangles in game units when it is a mesh.
pub(crate) enum Built {
    Shape(SharedShape, Pose),
    Mesh(Vec<[V3; 3]>),
}

/// The Rapier shape and pose (metres) of a non-mesh placed part, `xf` taking its units to game units.
pub fn shape_of(p: &Part) -> Option<(SharedShape, Pose)> {
    match build(p)? {
        Built::Shape(s, pose) => Some((s, pose)),
        Built::Mesh(_) => None,
    }
}

/// The Rapier form of a placed part. A uniformly scaled rigid placement keeps the primitive exactly (a cuboid, ball,
/// capsule or hull in its own frame, posed); anything else (a non-uniform scale, a mirror) is baked into points.
pub(crate) fn build(p: &Part) -> Option<Built> {
    if let Geo::Mesh { verts, tris } = &p.geo {
        return Some(Built::Mesh(tris.iter().map(|t| t.map(|i| p.xf.apply(verts[i as usize]))).collect()));
    }
    if let Some((s, rot)) = p.xf.decompose(1e-4) {
        let k = s / UNITS_PER_M as f64; // shape units -> metres
        let q = matrix_quat(&rot);
        let pose = Pose::from_parts(metres(p.xf.t), Rotation::from_xyzw(q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32));
        let sc = |a: V3| Vector::new((a[0] * k) as f32, (a[1] * k) as f32, (a[2] * k) as f32);
        let shape = match &p.geo {
            Geo::Box { half } => SharedShape::cuboid((half[0] * k) as f32, (half[1] * k) as f32, (half[2] * k) as f32),
            Geo::Sphere { r } => SharedShape::ball((r * k) as f32),
            Geo::Capsule { a, ra, b, rb } => {
                if (ra - rb).abs() <= 1e-4 * ra.abs().max(1e-9) {
                    SharedShape::capsule(sc(*a), sc(*b), (ra * k) as f32)
                } else {
                    // a tapered capsule: the hull of its two balls
                    let mut pts = ball_points(*a, *ra);
                    pts.extend(ball_points(*b, *rb));
                    hull_shape(&pts, k)?
                }
            }
            Geo::Hull { pts } => hull_shape(pts, k)?,
            Geo::Mesh { .. } => unreachable!(),
        };
        return Some(Built::Shape(shape, pose));
    }
    // sheared or mirrored: bake the world-space points
    let pts: Vec<V3> = match &p.geo {
        Geo::Box { half: [hx, hy, hz] } => {
            let mut c = vec![];
            for x in [-hx, *hx] {
                for y in [-hy, *hy] {
                    for z in [-hz, *hz] {
                        c.push([x, y, z]);
                    }
                }
            }
            c
        }
        Geo::Sphere { r } => ball_points([0.0; 3], *r),
        Geo::Capsule { a, ra, b, rb } => {
            let mut pts = ball_points(*a, *ra);
            pts.extend(ball_points(*b, *rb));
            pts
        }
        Geo::Hull { pts } => pts.clone(),
        Geo::Mesh { .. } => unreachable!(),
    };
    let w: Vec<V3> = pts.iter().map(|&q| p.xf.apply(q)).collect();
    Some(Built::Shape(hull_shape(&w, 1.0 / UNITS_PER_M as f64)?, Pose::IDENTITY))
}

/// What the importer made: counts for the reports and tests.
#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub colliders: usize,
    pub boxes: usize,
    pub balls: usize,
    pub capsules: usize,
    pub hulls: usize,
    pub meshes: usize,
    pub mesh_triangles: usize,
}

fn count(sh: &SharedShape, st: &mut Stats) {
    match sh.shape_type() {
        ShapeType::Cuboid => st.boxes += 1,
        ShapeType::Ball => st.balls += 1,
        ShapeType::Capsule => st.capsules += 1,
        ShapeType::ConvexPolyhedron => st.hulls += 1,
        _ => {}
    }
}

/// The Rapier colliders of an import: one per (reference, membership), in ascending (ref, membership) order (the
/// handle order Rapier's determinism needs), a compound where a reference has several shapes. Landscape triangles
/// become one trimesh per membership at ref -1.
pub fn colliders(imp: &CellImport) -> (Vec<Collider>, Stats) {
    let mut st = Stats::default();
    type Group3 = (Vec<Vector>, Vec<[u32; 3]>);
    let mut groups: BTreeMap<(i32, u32), (Vec<(Pose, SharedShape)>, Group3)> = BTreeMap::new();
    for (r, p) in &imp.parts {
        let mem = membership(p.layer);
        if mem.is_empty() {
            continue;
        }
        let Some(b) = build(p) else { continue };
        let g = groups.entry((*r, mem.bits())).or_default();
        match b {
            Built::Shape(s, pose) => {
                count(&s, &mut st);
                g.0.push((pose, s));
            }
            Built::Mesh(tris) => {
                for t in tris {
                    let base = g.1 .0.len() as u32;
                    g.1 .0.extend(t.iter().map(|&q| metres(q)));
                    g.1 .1.push([base, base + 1, base + 2]);
                }
            }
        }
    }
    let mut land: BTreeMap<u32, Group3> = BTreeMap::new();
    for (t, &l) in imp.land.iter().zip(&imp.land_layer) {
        let mem = membership(l);
        if mem.is_empty() {
            continue;
        }
        let g = land.entry(mem.bits()).or_default();
        let base = g.0.len() as u32;
        g.0.extend(t.iter().map(|q| Vector::new(q[0] / UNITS_PER_M, q[1] / UNITS_PER_M, q[2] / UNITS_PER_M)));
        g.1.push([base, base + 1, base + 2]);
    }
    let mut out = vec![];
    let finish = |bits: u32, shape: SharedShape, pose: Pose| -> Collider {
        let ig = InteractionGroups::new(Group::from_bits_truncate(bits), Group::ALL, InteractionTestMode::And);
        ColliderBuilder::new(shape).position(pose).collision_groups(ig).friction(0.7).build()
    };
    let flags = TriMeshFlags::MERGE_DUPLICATE_VERTICES | TriMeshFlags::DELETE_DEGENERATE_TRIANGLES;
    for ((_, bits), (mut shapes, (mv, mi))) in groups {
        let ntri = mi.len();
        // (a trimesh is itself a composite: Rapier won't nest it in a compound, so it is its own collider)
        if !mi.is_empty() {
            if let Ok(tm) = SharedShape::trimesh_with_flags(mv, mi, flags) {
                st.meshes += 1;
                st.mesh_triangles += ntri;
                out.push(finish(bits, tm, Pose::IDENTITY));
            }
        }
        match shapes.len() {
            0 => {}
            1 => {
                let (pose, s) = shapes.pop().unwrap();
                out.push(finish(bits, s, pose));
            }
            _ => out.push(finish(bits, SharedShape::compound(shapes), Pose::IDENTITY)),
        }
    }
    for (bits, (mv, mi)) in land {
        let ntri = mi.len();
        if let Ok(tm) = SharedShape::trimesh_with_flags(mv, mi, flags) {
            st.meshes += 1;
            st.mesh_triangles += ntri;
            out.push(finish(bits, tm, Pose::IDENTITY));
        }
    }
    st.colliders = out.len();
    (out, st)
}

impl crate::phys::CellWorld {
    /// A cell world from the importer's primitives (the faithful path); `new` keeps the triangle-soup cache.
    pub fn from_import(imp: &CellImport) -> (crate::phys::CellWorld, Stats) {
        let (cols, st) = colliders(imp);
        let tris = st.mesh_triangles;
        (crate::phys::CellWorld::from_colliders(imp.identity(), cols, tris), st)
    }
}


#[cfg(test)]
mod r1039_keys_tests {
    use super::*;

    /// (r1039) `parse_json_keys` has what `parse_json` has under the keys kept, and refuses the same texts.
    #[test]
    fn the_kept_keys_read_as_the_whole_document_does() {
        fn cut(j: Json, keep: &[&str]) -> Json {
            match j {
                Json::Obj(o) => Json::Obj(o.into_iter().filter(|(k, _)| keep.contains(&k.as_str())).map(|(k, v)| (k, cut(v, keep))).collect()),
                Json::Arr(a) => Json::Arr(a.into_iter().map(|v| cut(v, keep)).collect()),
                x => x,
            }
        }
        let keep = ["refs", "kind", "form", "on", "start", "disabled"];
        let doc = r#"{"site":{"refs":[1]},"refs":[{"form":"0001A2","kind":"ACHR","pos":[1.5,-2e3,3],"on":{"start":false,"x":[{}]},"edid":"a\"b\u00e9]}"},{"kind":"ST\tAT","rot":[[],{"form":"9"}],"disabled":true,"n":null}],"z":[true,"x"]}"#;
        assert_eq!(format!("{:?}", parse_json_keys(doc, &keep).unwrap()), format!("{:?}", cut(parse_json(doc).unwrap(), &keep)));
        for i in 0..doc.len() {
            let mut b = doc.as_bytes().to_vec();
            b[i] = b'!';
            for t in [&doc[..i], std::str::from_utf8(&b).unwrap()] {
                assert_eq!(parse_json_keys(t, &keep).err(), parse_json(t).err(), "{t}");
            }
        }
    }
}
