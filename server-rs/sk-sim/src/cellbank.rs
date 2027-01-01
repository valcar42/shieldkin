//! The collision of a whole game, one cell at a time: a compact on-disk form of what the importer (`colimport`, `nif`) makes of a cell
//! (docs/design/world-stream.md), loaded on demand into a bounded cache, so the server can hold the cells near its players and nothing
//! else. A cell is an exterior grid cell (4096 units) or an interior cell. The files are generated from the operator's own game
//! data (`sksim cells build`) and never shipped.
//!
//! What a file holds: the models its references use (their Havok parts once, in model space), the references (form id, model, placement
//! transform, a placed primitive box), the hinged doors with their swing (hinge and Open/Close keys from the model's NIF), and the landscape
//! triangles. The numbers are stored exactly as the importer computed them (f64 for transforms and shapes, f32 for triangles), so a cell
//! read back is bit-identical to a cell imported fresh, on any machine.
use crate::colimport::{is_marker_model, load_model, ref_xf, CellImport, Placement};
use crate::nif::{AngleKey, DoorAnim, Geo, Part, Xf};
use crate::npz::{CellCollision, DoorSwing};
use miniz_oxide::deflate::compress_to_vec;
use miniz_oxide::inflate::decompress_to_vec;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MAGIC: &[u8; 8] = b"SKCEL2\0\0";
/// The phases of the world a reference can be on in (`Placed::on`): as the game starts, in Helgen's attack, after it.
pub const PHASE_START: u8 = 1;
pub const PHASE_ATTACK: u8 = 2;
pub const PHASE_AFTER: u8 = 4;
/// An exterior grid cell's side, game units.
pub const CELL: f32 = 4096.0;

/// Which cell: an exterior grid cell of a worldspace, or an interior cell (`world == 0`, `x` = the cell's form id).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellKey {
    pub world: u32,
    pub x: i32,
    pub y: i32,
}

impl CellKey {
    pub fn exterior(world: u32, x: i32, y: i32) -> CellKey {
        CellKey { world, x, y }
    }
    pub fn interior(cell: u32) -> CellKey {
        CellKey { world: 0, x: cell as i32, y: 0 }
    }
    pub fn is_interior(&self) -> bool {
        self.world == 0
    }
    /// The grid cell holding a point of a worldspace.
    pub fn at(world: u32, p: [f32; 3]) -> CellKey {
        CellKey::exterior(world, (p[0] / CELL).floor() as i32, (p[1] / CELL).floor() as i32)
    }
    /// The file stem: `i-<cell>` or `x-<world>-<x>_<y>`.
    pub fn name(&self) -> String {
        if self.is_interior() {
            format!("i-{:08X}", self.x as u32)
        } else {
            format!("x-{:08X}-{}_{}", self.world, self.x, self.y)
        }
    }
    pub fn parse(name: &str) -> Option<CellKey> {
        if let Some(h) = name.strip_prefix("i-") {
            return u32::from_str_radix(h, 16).ok().map(CellKey::interior);
        }
        let rest = name.strip_prefix("x-")?;
        let (w, xy) = rest.split_once('-')?;
        let (x, y) = xy.split_once('_')?;
        Some(CellKey::exterior(u32::from_str_radix(w, 16).ok()?, x.parse().ok()?, y.parse().ok()?))
    }
    /// Does a point of the cell's space lie in it (exterior only; an interior contains everything of its own space)?
    pub fn contains(&self, p: [f32; 3]) -> bool {
        self.is_interior() || (CellKey::at(self.world, p) == *self)
    }
    /// The centre of an exterior cell.
    pub fn centre(&self) -> [f32; 2] {
        [(self.x as f32 + 0.5) * CELL, (self.y as f32 + 0.5) * CELL]
    }
}

/// A model's collision parts, once (in the model's own frame).
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub key: String,
    pub parts: Vec<Part>,
}

/// One placed reference.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub form: u32,
    /// index into `CellData::models`
    pub model: Option<u32>,
    /// the reference's transform (position, rotation, scale)
    pub xf: Xf,
    /// a placed box (an invisible wall, a trigger volume): its Havok layer and half extents
    pub prim: Option<(u8, [f64; 3])>,
    /// the phases it is enabled in (bit set of PHASE_*)
    pub on: u8,
}

/// A hinged door of the cell: which placed reference, and how it swings.
#[derive(Clone, Debug, PartialEq)]
pub struct DoorEntry {
    pub placed: u32,
    pub form: u32,
    /// where the door stands (the reference's position)
    pub pos: [f32; 3],
    /// locked as the plugin has it, and the key that opens it (0 none)
    pub locked: bool,
    pub key: u32,
    pub swing: Option<DoorSwing>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CellData {
    pub key: CellKey,
    pub models: Vec<Model>,
    pub placed: Vec<Placed>,
    pub doors: Vec<DoorEntry>,
    pub land: Vec<[[f32; 3]; 3]>,
    pub land_layer: Vec<u8>,
    ident: Memo,
}

/// `identity()` is a hash of the whole encoded cell: computed once.
#[derive(Clone, Debug, Default)]
struct Memo(std::sync::OnceLock<u64>);
impl PartialEq for Memo {
    fn eq(&self, _: &Memo) -> bool {
        true
    }
}

// ------------------------------------------------------------------------------------------------ encoding

struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    fn v3(&mut self, v: [f64; 3]) {
        v.iter().for_each(|&x| self.f64(x));
    }
    fn xf(&mut self, x: &Xf) {
        x.m.iter().flatten().for_each(|&c| self.f64(c));
        self.v3(x.t);
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.as_bytes());
    }
}

struct Rd<'a> {
    b: &'a [u8],
    o: usize,
}
type RR<T> = Result<T, String>;
impl Rd<'_> {
    fn take(&mut self, n: usize) -> RR<&[u8]> {
        let s = self.b.get(self.o..self.o + n).ok_or("truncated cell file")?;
        self.o += n;
        Ok(s)
    }
    fn u8(&mut self) -> RR<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> RR<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> RR<i32> {
        Ok(self.u32()? as i32)
    }
    fn f32(&mut self) -> RR<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn f64(&mut self) -> RR<f64> {
        Ok(f64::from_bits(u64::from_le_bytes(self.take(8)?.try_into().unwrap())))
    }
    fn v3(&mut self) -> RR<[f64; 3]> {
        Ok([self.f64()?, self.f64()?, self.f64()?])
    }
    fn xf(&mut self) -> RR<Xf> {
        let mut m = [[0.0; 3]; 3];
        for r in m.iter_mut() {
            for c in r.iter_mut() {
                *c = self.f64()?;
            }
        }
        Ok(Xf { m, t: self.v3()? })
    }
    fn str(&mut self) -> RR<String> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    /// a count that must fit in what is left (each item at least `each` bytes)
    fn count(&mut self, each: usize) -> RR<usize> {
        let n = self.u32()? as usize;
        if n.checked_mul(each).map_or(true, |x| x > self.b.len() - self.o) {
            return Err(format!("count {n} overruns the file"));
        }
        Ok(n)
    }
}

fn put_geo(w: &mut W, g: &Geo) {
    match g {
        Geo::Box { half } => {
            w.u8(0);
            w.v3(*half);
        }
        Geo::Sphere { r } => {
            w.u8(1);
            w.f64(*r);
        }
        Geo::Capsule { a, ra, b, rb } => {
            w.u8(2);
            w.v3(*a);
            w.f64(*ra);
            w.v3(*b);
            w.f64(*rb);
        }
        Geo::Hull { pts } => {
            w.u8(3);
            w.u32(pts.len() as u32);
            pts.iter().for_each(|&p| w.v3(p));
        }
        Geo::Mesh { verts, tris } => {
            w.u8(4);
            w.u32(verts.len() as u32);
            verts.iter().for_each(|&p| w.v3(p));
            w.u32(tris.len() as u32);
            tris.iter().for_each(|t| t.iter().for_each(|&i| w.u32(i)));
        }
    }
}

fn get_geo(r: &mut Rd) -> RR<Geo> {
    Ok(match r.u8()? {
        0 => Geo::Box { half: r.v3()? },
        1 => Geo::Sphere { r: r.f64()? },
        2 => Geo::Capsule { a: r.v3()?, ra: r.f64()?, b: r.v3()?, rb: r.f64()? },
        3 => {
            let n = r.count(24)?;
            Geo::Hull { pts: (0..n).map(|_| r.v3()).collect::<RR<_>>()? }
        }
        4 => {
            let nv = r.count(24)?;
            let verts = (0..nv).map(|_| r.v3()).collect::<RR<Vec<_>>>()?;
            let nt = r.count(12)?;
            let mut tris = Vec::with_capacity(nt);
            for _ in 0..nt {
                tris.push([r.u32()?, r.u32()?, r.u32()?]);
            }
            Geo::Mesh { verts, tris }
        }
        t => return Err(format!("geometry tag {t}")),
    })
}

fn put_keys(w: &mut W, ks: &[AngleKey]) {
    w.u32(ks.len() as u32);
    for k in ks {
        w.f32(k.t);
        w.f32(k.v);
        w.f32(k.fwd);
        w.f32(k.bwd);
    }
}

fn get_keys(r: &mut Rd) -> RR<Vec<AngleKey>> {
    let n = r.count(16)?;
    (0..n).map(|_| Ok(AngleKey { t: r.f32()?, v: r.f32()?, fwd: r.f32()?, bwd: r.f32()? })).collect()
}

impl CellData {
    pub fn new(key: CellKey, models: Vec<Model>, placed: Vec<Placed>, doors: Vec<DoorEntry>, land: Vec<[[f32; 3]; 3]>, land_layer: Vec<u8>) -> CellData {
        CellData { key, models, placed, doors, land, land_layer, ident: Memo::default() }
    }

    /// The file's bytes: magic, the raw length, then the body deflated (miniz_oxide: the same bytes on any machine).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        w.u32(self.key.world);
        w.i32(self.key.x);
        w.i32(self.key.y);
        w.u32(self.models.len() as u32);
        for m in &self.models {
            w.str(&m.key);
            w.u32(m.parts.len() as u32);
            for p in &m.parts {
                put_geo(&mut w, &p.geo);
                w.xf(&p.xf);
                w.u8(p.layer);
                w.u32(p.material);
            }
        }
        w.u32(self.placed.len() as u32);
        for p in &self.placed {
            w.u32(p.form);
            w.i32(p.model.map_or(-1, |m| m as i32));
            w.xf(&p.xf);
            match p.prim {
                Some((l, h)) => {
                    w.u8(1);
                    w.u8(l);
                    w.v3(h);
                }
                None => w.u8(0),
            }
            w.u8(p.on);
        }
        w.u32(self.doors.len() as u32);
        for d in &self.doors {
            w.u32(d.placed);
            w.u32(d.form);
            d.pos.iter().for_each(|&x| w.f32(x));
            w.u8(d.locked as u8);
            w.u32(d.key);
            match &d.swing {
                Some(s) => {
                    w.u8(1);
                    w.f32(s.hinge[0]);
                    w.f32(s.hinge[1]);
                    put_keys(&mut w, &s.anim.open);
                    put_keys(&mut w, &s.anim.close);
                }
                None => w.u8(0),
            }
        }
        w.u32(self.land.len() as u32);
        for t in &self.land {
            t.iter().flatten().for_each(|&x| w.f32(x));
        }
        self.land_layer.iter().for_each(|&l| w.u8(l));
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(w.0.len() as u32).to_le_bytes());
        out.extend(compress_to_vec(&w.0, 6));
        out
    }

    pub fn decode(b: &[u8]) -> Result<CellData, String> {
        if b.get(..8) != Some(MAGIC) {
            return Err("not a cell file".into());
        }
        let raw_len = u32::from_le_bytes(b.get(8..12).ok_or("truncated")?.try_into().unwrap()) as usize;
        let body = decompress_to_vec(&b[12..]).map_err(|e| format!("inflate {e:?}"))?;
        if body.len() != raw_len {
            return Err("length mismatch".into());
        }
        let mut r = Rd { b: &body, o: 0 };
        let key = CellKey { world: r.u32()?, x: r.i32()?, y: r.i32()? };
        let nm = r.count(8)?;
        let mut models = Vec::with_capacity(nm);
        for _ in 0..nm {
            let k = r.str()?;
            let np = r.count(8)?;
            let mut parts = Vec::with_capacity(np);
            for _ in 0..np {
                let geo = get_geo(&mut r)?;
                let xf = r.xf()?;
                parts.push(Part { geo, xf, layer: r.u8()?, material: r.u32()? });
            }
            models.push(Model { key: k, parts });
        }
        let np = r.count(8)?;
        let mut placed = Vec::with_capacity(np);
        for _ in 0..np {
            let form = r.u32()?;
            let m = r.i32()?;
            let xf = r.xf()?;
            let prim = if r.u8()? == 1 { Some((r.u8()?, r.v3()?)) } else { None };
            placed.push(Placed { form, model: (m >= 0).then_some(m as u32), xf, prim, on: r.u8()? });
        }
        let nd = r.count(26)?;
        let mut doors = Vec::with_capacity(nd);
        for _ in 0..nd {
            let (pl, form) = (r.u32()?, r.u32()?);
            let pos = [r.f32()?, r.f32()?, r.f32()?];
            let locked = r.u8()? == 1;
            let key = r.u32()?;
            let swing = if r.u8()? == 1 {
                let hinge = [r.f32()?, r.f32()?];
                Some(DoorSwing { hinge, anim: DoorAnim { open: get_keys(&mut r)?, close: get_keys(&mut r)? } })
            } else {
                None
            };
            doors.push(DoorEntry { placed: pl, form, pos, locked, key, swing });
        }
        let nl = r.count(37)?;
        let mut land = Vec::with_capacity(nl);
        for _ in 0..nl {
            let mut t = [[0.0f32; 3]; 3];
            for v in t.iter_mut() {
                for c in v.iter_mut() {
                    *c = r.f32()?;
                }
            }
            land.push(t);
        }
        let land_layer = r.take(nl)?.to_vec();
        let c = CellData::new(key, models, placed, doors, land, land_layer);
        // the encoding is canonical, so the identity of a cell read from bytes is the hash of those bytes (no need to encode it again)
        let _ = c.ident.0.set(Self::hash_of(key, b));
        Ok(c)
    }

    /// A hash of the cell's content (what the world identity of a loaded set is made of).
    pub fn identity(&self) -> u64 {
        *self.ident.0.get_or_init(|| self.compute_identity())
    }

    fn compute_identity(&self) -> u64 {
        Self::hash_of(self.key, &self.encode())
    }

    fn hash_of(key: CellKey, bytes: &[u8]) -> u64 {
        let mut w = W(Vec::new());
        w.u32(key.world);
        w.i32(key.x);
        w.i32(key.y);
        w.0.extend_from_slice(bytes);
        xxhash_rust::xxh3::xxh3_64(&w.0)
    }

    /// The cell as the importer's flat list: every placed part in the cell's frame (ref index = position in `placed`), the landscape.
    pub fn import(&self) -> CellImport {
        self.import_phase(PHASE_START)
    }

    /// As `import`, with the references enabled in `phase` (a PHASE_* bit). Reference indices stay the cell's own.
    pub fn import_phase(&self, phase: u8) -> CellImport {
        let mut out = CellImport::default();
        for (i, p) in self.placed.iter().enumerate() {
            if p.on & phase == 0 {
                continue;
            }
            if let Some((layer, half)) = p.prim {
                out.parts.push((i as i32, Part { geo: Geo::Box { half }, xf: p.xf, layer, material: 0 }));
            }
            if let Some(m) = p.model {
                for q in &self.models[m as usize].parts {
                    out.parts.push((i as i32, Part { geo: q.geo.clone(), xf: p.xf.then(&q.xf), layer: q.layer, material: q.material }));
                }
            }
        }
        out.land = self.land.clone();
        out.land_layer = self.land_layer.clone();
        out
    }
}

// ------------------------------------------------------------------------------------------------ building

/// What `build` needs of a site (a block of exterior cells, or one interior cell): its references and its triangle cache.
pub struct SiteSource<'a> {
    pub refs: &'a [Placement],
    /// the site's `<site>-col.npz` (landscape, hinged doors); its door table is `door_refs`, swings read from the models
    pub col: &'a CellCollision,
    /// the cells this site provides (the rest of its references belong to another site)
    pub cells: &'a dyn Fn(&CellKey) -> bool,
    pub world: u32,
    /// for an interior site: its cell
    pub interior: Option<u32>,
    /// door form -> (locked, key) from the site's `-doors.json`
    pub locks: &'a BTreeMap<u32, (bool, u32)>,
}

/// Build the cells of one site. `models` is shared across sites so a model is read and parsed once.
pub fn build_site(src: &SiteSource, dirs: &[PathBuf], models: &mut BTreeMap<String, Option<Vec<Part>>>) -> BTreeMap<CellKey, CellData> {
    let mut sink = CellImport::default();
    let mut skipped = std::collections::BTreeSet::new();
    let key_of = |p: [f64; 3]| match src.interior {
        Some(c) => CellKey::interior(c),
        None => CellKey::at(src.world, [p[0] as f32, p[1] as f32, p[2] as f32]),
    };
    let mut cells: BTreeMap<CellKey, CellData> = BTreeMap::new();
    let mut model_ix: BTreeMap<(CellKey, String), u32> = BTreeMap::new();
    let mut ref_to_placed: BTreeMap<i32, (CellKey, u32)> = BTreeMap::new();
    let blank = |k: CellKey| CellData::new(k, vec![], vec![], vec![], vec![], vec![]);
    for (i, r) in src.refs.iter().enumerate() {
        let k = key_of(r.pos);
        if !(src.cells)(&k) || r.on == 0 {
            continue;
        }
        let prim = match r.primitive {
            Some((ty, half)) if ty == 1 && matches!(r.base_type.as_str(), "STAT" | "ACTI") && !matches!(r.edid.as_str(), "PlaneMarker" | "RoomMarker" | "PortalMarker") => Some((if r.base_type == "ACTI" { 12u8 } else { 27u8 }, half)),
            _ => None,
        };
        let model_key = if r.kind == "ACHR" || r.model.is_empty() || is_marker_model(&r.model) || matches!(r.base_type.as_str(), "NPC_" | "LVLN" | "SOUN" | "TXST") {
            None
        } else {
            let key = r.model.to_lowercase().replace('\\', "/");
            load_model(models, &mut sink, &mut skipped, dirs, &key);
            models.get(&key).and_then(|m| m.as_ref()).map(|_| key)
        };
        if prim.is_none() && model_key.is_none() {
            continue; // nothing collides: the reference is not in the file
        }
        let cell = cells.entry(k).or_insert_with(|| blank(k));
        let model = model_key.map(|mk| {
            *model_ix.entry((k, mk.clone())).or_insert_with(|| {
                cell.models.push(Model { key: mk.clone(), parts: models[&mk].clone().unwrap() });
                (cell.models.len() - 1) as u32
            })
        });
        cell.placed.push(Placed { form: r.form, model, xf: ref_xf(r.pos, r.rot, r.scale), prim, on: r.on });
        ref_to_placed.insert(i as i32, (k, (cell.placed.len() - 1) as u32));
    }
    // hinged doors, with their swing (read from each door's model)
    let swings = crate::npz::read_door_swing_for(src.col, src.refs);
    for (&form, &ri) in &src.col.door_refs {
        if let Some(&(k, pi)) = ref_to_placed.get(&ri) {
            let (locked, key) = src.locks.get(&form).copied().unwrap_or((false, 0));
            let pos = src.refs.get(ri as usize).map_or([0.0; 3], |r| [r.pos[0] as f32, r.pos[1] as f32, r.pos[2] as f32]);
            cells.get_mut(&k).unwrap().doors.push(DoorEntry { placed: pi, form, pos, locked, key, swing: swings.get(&ri).cloned() });
        }
    }
    // the landscape, by the triangle's centre
    for ((t, &l), &r) in src.col.tris.iter().zip(&src.col.layer).zip(&src.col.refidx) {
        if r >= 0 {
            continue;
        }
        let c = [(t[0][0] + t[1][0] + t[2][0]) / 3.0, (t[0][1] + t[1][1] + t[2][1]) / 3.0, (t[0][2] + t[1][2] + t[2][2]) / 3.0];
        let k = match src.interior {
            Some(ci) => CellKey::interior(ci),
            None => CellKey::at(src.world, c),
        };
        if !(src.cells)(&k) {
            continue;
        }
        let cell = cells.entry(k).or_insert_with(|| blank(k));
        cell.land.push(*t);
        cell.land_layer.push(l);
    }
    cells
}

// ------------------------------------------------------------------------------------------------ the bank

/// A directory of cell files and a bounded cache of the cells read from it.
pub struct Bank {
    dir: PathBuf,
    have: std::collections::BTreeSet<CellKey>,
    cache: Mutex<BankCache>,
}

#[derive(Default)]
struct BankCache {
    map: BTreeMap<CellKey, (Arc<CellData>, u64)>,
    tick: u64,
    cap: usize,
    reads: u64,
    bytes_read: u64,
    peak: usize,
}

impl Bank {
    pub fn open(dir: &Path, cap: usize) -> Result<Bank, String> {
        let mut have = std::collections::BTreeSet::new();
        for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let e = e.map_err(|e| e.to_string())?;
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(k) = name.strip_suffix(".skc").and_then(CellKey::parse) {
                have.insert(k);
            }
        }
        Ok(Bank { dir: dir.to_path_buf(), have, cache: Mutex::new(BankCache { cap: cap.max(1), ..Default::default() }) })
    }

    pub fn path_of(dir: &Path, k: &CellKey) -> PathBuf {
        dir.join(format!("{}.skc", k.name()))
    }

    pub fn has(&self, k: &CellKey) -> bool {
        self.have.contains(k)
    }
    pub fn keys(&self) -> impl Iterator<Item = &CellKey> {
        self.have.iter()
    }
    /// The bank's content digest: xxh3 over every cell's name and the hash of its file's bytes, in key order. Two machines whose banks have the same digest hold
    /// the same collision, so a golden taken on one can be compared on the other (and a build that is not deterministic shows up here).
    pub fn digest(&self) -> std::io::Result<u64> {
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        for k in &self.have {
            h.update(k.name().as_bytes());
            h.update(&xxhash_rust::xxh3::xxh3_64(&std::fs::read(Self::path_of(&self.dir, k))?).to_le_bytes());
        }
        Ok(h.digest())
    }

    /// (cells read from disk, bytes read, most cells held at once)
    pub fn stats(&self) -> (u64, u64, usize) {
        let c = self.cache.lock().unwrap();
        (c.reads, c.bytes_read, c.peak)
    }

    pub fn get(&self, k: &CellKey) -> Option<Arc<CellData>> {
        if !self.have.contains(k) {
            return None;
        }
        {
            let mut c = self.cache.lock().unwrap();
            c.tick += 1;
            let t = c.tick;
            if let Some(e) = c.map.get_mut(k) {
                e.1 = t;
                return Some(e.0.clone());
            }
        }
        let bytes = std::fs::read(Self::path_of(&self.dir, k)).ok()?;
        let cell = Arc::new(CellData::decode(&bytes).ok()?);
        let mut c = self.cache.lock().unwrap();
        c.reads += 1;
        c.bytes_read += bytes.len() as u64;
        c.tick += 1;
        let t = c.tick;
        c.map.insert(*k, (cell.clone(), t));
        while c.map.len() > c.cap {
            let old = c.map.iter().min_by_key(|(k, v)| (v.1, **k)).map(|(k, _)| *k).unwrap();
            c.map.remove(&old);
        }
        let n = c.map.len();
        c.peak = c.peak.max(n);
        Some(cell)
    }
}

/// Door locks from a site's `-doors.json`: form -> (locked, key).
pub fn read_locks(text: &str) -> BTreeMap<u32, (bool, u32)> {
    use crate::colimport::{parse_json, Json};
    let mut out = BTreeMap::new();
    let Ok(j) = parse_json(text) else { return out };
    for (form, d) in j.get("doors").and_then(Json::obj).unwrap_or(&[]) {
        let Ok(f) = u32::from_str_radix(form, 16) else { continue };
        let locked = matches!(d.get("locked"), Some(Json::Bool(true)));
        let key = d.get("lock").and_then(|l| l.get("key")).and_then(Json::str).and_then(|k| u32::from_str_radix(k, 16).ok()).unwrap_or(0);
        out.insert(f, (locked, key));
    }
    out
}

/// Where the cell bank is on our machines (SK_BANK overrides): `~/.cache/sk-allq/bank2` on the Mac, `~/sk-allq/bank2` on the game PC (the directory name carries the file format, so branches with another format do not overwrite it).
pub fn find_bank() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("SK_BANK") {
        dirs.push(d.into());
    }
    if let Some(h) = crate::devdirs::home() {
        dirs.push(Path::new(&h).join(".cache/sk-allq/bank2"));
        dirs.push(Path::new(&h).join("sk-allq/bank2"));
    }
    dirs.into_iter().find(|p| p.is_dir())
}
