//! A cell's collision cache, as tools/nav/geometry.py writes it (`<site>-col.npz`, np.savez_compressed): `tris`
//! (N,3,3) float32 in game units (Z up, the cell's own frame), `layer` (N,) uint8 Havok layer, `ref` (N,) int32 (the
//! placed reference in `<site>-refs.json`, -1 landscape). Decoded from the NIFs' bhk blocks by geometry.py (box,
//! sphere, capsule and convex shapes as triangulated hulls; compressed meshes and strips as triangles). Only the
//! reader lives here: the data is generated from the operator's own game files and never shipped.

use miniz_oxide::inflate::decompress_to_vec;

#[derive(Debug)]
pub struct NpzError(pub String);

fn err<T>(m: impl Into<String>) -> Result<T, NpzError> {
    Err(NpzError(m.into()))
}

fn u16le(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes([b[at], b[at + 1]]) as usize
}
fn u32le(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
}

/// The members of a zip archive (stored or deflated), by name, in archive order.
pub fn unzip(b: &[u8]) -> Result<Vec<(String, Vec<u8>)>, NpzError> {
    // the end-of-central-directory record: the last "PK\x05\x06"
    let eocd = (0..b.len().saturating_sub(21)).rev().find(|&i| b[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]).ok_or(NpzError("not a zip".into()))?;
    let n = u16le(b, eocd + 10);
    let mut at = u32le(b, eocd + 16);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        if at + 46 > b.len() || b[at..at + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return err("bad central directory");
        }
        let method = u16le(b, at + 10);
        let csize = u32le(b, at + 20);
        let (nlen, xlen, clen) = (u16le(b, at + 28), u16le(b, at + 30), u16le(b, at + 32));
        let local = u32le(b, at + 42);
        let name = String::from_utf8_lossy(&b[at + 46..at + 46 + nlen]).into_owned();
        at += 46 + nlen + xlen + clen;
        if local + 30 > b.len() {
            return err("bad local header");
        }
        let data_at = local + 30 + u16le(b, local + 26) + u16le(b, local + 28);
        let raw = b.get(data_at..data_at + csize).ok_or(NpzError("truncated member".into()))?;
        let data = match method {
            0 => raw.to_vec(),
            8 => decompress_to_vec(raw).map_err(|e| NpzError(format!("{name}: inflate {e:?}")))?,
            m => return err(format!("{name}: compression {m}")),
        };
        out.push((name, data));
    }
    Ok(out)
}

/// One .npy array: its dtype descriptor, shape and raw little-endian data.
pub struct Npy {
    pub descr: String,
    pub shape: Vec<usize>,
    pub data: Vec<u8>,
}

pub fn parse_npy(b: &[u8]) -> Result<Npy, NpzError> {
    if b.len() < 10 || &b[..6] != b"\x93NUMPY" {
        return err("not npy");
    }
    let (hlen, hat) = if b[6] == 1 { (u16le(b, 8), 10) } else { (u32le(b, 8), 12) };
    let header = std::str::from_utf8(&b[hat..hat + hlen]).map_err(|_| NpzError("npy header".into()))?;
    let field = |k: &str| -> Option<&str> {
        let i = header.find(&format!("'{k}':"))? + k.len() + 3;
        Some(header[i..].trim_start())
    };
    let descr = field("descr").and_then(|s| s.strip_prefix('\'')).and_then(|s| s.split('\'').next()).ok_or(NpzError("descr".into()))?.to_string();
    if field("fortran_order").is_some_and(|s| s.starts_with("True")) {
        return err("fortran order");
    }
    let sh = field("shape").and_then(|s| s.strip_prefix('(')).and_then(|s| s.split(')').next()).ok_or(NpzError("shape".into()))?;
    let shape: Vec<usize> = sh.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| s.parse().unwrap_or(0)).collect();
    Ok(Npy { descr, shape, data: b[hat + hlen..].to_vec() })
}

/// One hinged door's swing: where the hinge is and how the door model animates.
#[derive(Clone, Debug, PartialEq)]
pub struct DoorSwing {
    pub hinge: [f32; 2],
    pub anim: crate::nif::DoorAnim,
}

/// A cell's collision triangles.
#[derive(Clone, Default)]
pub struct CellCollision {
    /// per triangle: three vertices (x, y, z) in game units
    pub tris: Vec<[[f32; 3]; 3]>,
    pub layer: Vec<u8>,
    pub refidx: Vec<i32>,
    /// per triangle: its Havok material id (0 when the cache has none); the character controller asks for the stairs ones
    pub material: Vec<u32>,
    /// The cell's hinged doors (type DOOR, no load): REFR form id -> its index in `refidx`, from the sibling `<site>-refs.json` and
    /// `<site>-doors.json` when they exist. Not part of `identity()`: it only says which colliders an open door removes.
    pub door_refs: std::collections::BTreeMap<u32, i32>,
    /// A hinged door's swing, by its index in `refidx`: the hinge (the reference's origin, game units) and the model's `Open`/`Close`
    /// animation, read from the door's NIF. A door with no animation found has no entry and simply stops blocking while open.
    /// Part of `identity()` (it adds the door's swing poses to the statics).
    pub door_swing: std::collections::BTreeMap<i32, DoorSwing>,
    /// identity(), computed once (the triangles never change after load)
    id: std::sync::OnceLock<u64>,
}

impl CellCollision {
    pub fn load(path: &std::path::Path) -> Result<CellCollision, NpzError> {
        let b = std::fs::read(path).map_err(|e| NpzError(format!("{}: {e}", path.display())))?;
        let mut c = Self::from_npz(&b)?;
        c.door_refs = read_door_refs(path);
        c.door_swing = read_door_swing(path, &c.door_refs);
        Ok(c)
    }

    pub fn from_npz(b: &[u8]) -> Result<CellCollision, NpzError> {
        let mut c = CellCollision::default();
        let (mut tris, mut layer, mut refidx, mut material) = (None, None, None, None);
        for (name, data) in unzip(b)? {
            let a = parse_npy(&data)?;
            match name.trim_end_matches(".npy") {
                "tris" => tris = Some(a),
                "layer" => layer = Some(a),
                "ref" => refidx = Some(a),
                "material" => material = Some(a),
                _ => {}
            }
        }
        let tris = tris.ok_or(NpzError("no tris".into()))?;
        if tris.descr != "<f4" || tris.shape.len() != 3 || tris.shape[1] != 3 || tris.shape[2] != 3 {
            return err(format!("tris {} {:?}", tris.descr, tris.shape));
        }
        let n = tris.shape[0];
        let f = |i: usize| f32::from_le_bytes(tris.data[i * 4..i * 4 + 4].try_into().unwrap());
        c.tris = (0..n).map(|t| [[f(t * 9), f(t * 9 + 1), f(t * 9 + 2)], [f(t * 9 + 3), f(t * 9 + 4), f(t * 9 + 5)], [f(t * 9 + 6), f(t * 9 + 7), f(t * 9 + 8)]]).collect();
        c.layer = match layer {
            Some(l) if l.descr == "|u1" && l.data.len() >= n => l.data[..n].to_vec(),
            _ => vec![1; n],
        };
        c.refidx = match refidx {
            Some(r) if r.descr == "<i4" && r.data.len() >= n * 4 => (0..n).map(|i| i32::from_le_bytes(r.data[i * 4..i * 4 + 4].try_into().unwrap())).collect(),
            _ => vec![-1; n],
        };
        c.material = match material {
            Some(m) if m.descr == "<u4" && m.data.len() >= n * 4 => (0..n).map(|i| u32::from_le_bytes(m.data[i * 4..i * 4 + 4].try_into().unwrap())).collect(),
            _ => vec![0; n],
        };
        Ok(c)
    }

    /// A content hash of the triangles, layers and refs (independent of the file's compression).
    pub fn identity(&self) -> u64 {
        *self.id.get_or_init(|| self.compute_identity())
    }

    fn compute_identity(&self) -> u64 {
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        for (t, (l, r)) in self.tris.iter().zip(self.layer.iter().zip(&self.refidx)) {
            for v in t {
                for x in v {
                    h.update(&x.to_bits().to_le_bytes());
                }
            }
            h.update(&[*l]);
            h.update(&r.to_le_bytes());
        }
        for (r, d) in &self.door_swing {
            h.update(&r.to_le_bytes());
            for v in d.hinge {
                h.update(&v.to_bits().to_le_bytes());
            }
            for k in d.anim.open.iter().chain(&d.anim.close) {
                for v in [k.t, k.v, k.fwd, k.bwd] {
                    h.update(&v.to_bits().to_le_bytes());
                }
            }
        }
        h.digest()
    }
}

/// Where the collision caches are on our machines (SK_CELL_CACHE overrides): the training sim's catalog.
pub fn find_cell(site: &str) -> Option<std::path::PathBuf> {
    let name = format!("{site}-col.npz");
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("SK_CELL_CACHE") {
        dirs.push(d.into());
    }
    if let Some(h) = crate::devdirs::home() {
        dirs.push(std::path::Path::new(&h).join(".cache/sk-allq/catalog"));
        dirs.push(std::path::Path::new(&h).join("sk-allq/catalog"));
    }
    dirs.into_iter().map(|d| d.join(&name)).find(|p| p.exists())
}

/// The Sleeping Giant Inn (Riverwood): interior cell 0x000133C6.
pub const INN_SITE: &str = "i-000133C6";

/// The hinged doors of a cell: `<site>-col.npz` next to `<site>-refs.json` (the placed references in the order `ref` indexes) and
/// `<site>-doors.json` (which doors are load doors).
pub fn read_door_refs(col: &std::path::Path) -> std::collections::BTreeMap<u32, i32> {
    use crate::colimport::{parse_json, Json};
    let mut out = std::collections::BTreeMap::new();
    let name = col.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some(site) = name.strip_suffix("-col.npz") else { return out };
    let dir = col.parent().unwrap_or(std::path::Path::new("."));
    let (Ok(refs), Ok(doors)) = (std::fs::read_to_string(dir.join(format!("{site}-refs.json"))), std::fs::read_to_string(dir.join(format!("{site}-doors.json")))) else { return out };
    let (Ok(refs), Ok(doors)) = (parse_json(&refs), parse_json(&doors)) else { return out };
    let load: std::collections::BTreeSet<String> = doors
        .get("doors")
        .and_then(Json::obj)
        .map(|o| o.iter().filter(|(_, v)| v.get("load").map_or(false, |l| matches!(l, Json::Bool(true)))).map(|(k, _)| k.to_ascii_uppercase()).collect())
        .unwrap_or_default();
    for (i, r) in refs.get("refs").and_then(Json::arr).unwrap_or(&[]).iter().enumerate() {
        if r.get("type").and_then(Json::str) != Some("DOOR") || r.get("kind").and_then(Json::str) != Some("REFR") {
            continue;
        }
        let Some(form) = r.get("form").and_then(Json::str) else { continue };
        if load.contains(&form.to_ascii_uppercase()) {
            continue;
        }
        if let Ok(f) = u32::from_str_radix(form, 16) {
            out.insert(f, i as i32);
        }
    }
    out
}

/// The swing of each hinged door in `door_refs`: its hinge from the reference's placement and its animation from the model's NIF
/// (SK_MESH_DIR / ~/.cache/sk-allq/meshes). Doors whose model is missing, has no Open/Close sequences or is hinged about a tilted
/// axis (a rotation about X or Y) get no entry.
pub fn read_door_swing(col: &std::path::Path, door_refs: &std::collections::BTreeMap<u32, i32>) -> std::collections::BTreeMap<i32, DoorSwing> {
    let _ = door_refs;
    let name = col.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some(site) = name.strip_suffix("-col.npz") else { return Default::default() };
    let dir = col.parent().unwrap_or(std::path::Path::new("."));
    let Ok(text) = std::fs::read_to_string(dir.join(format!("{site}-refs.json"))) else { return Default::default() };
    let Ok(refs) = crate::colimport::read_refs(&text) else { return Default::default() };
    let mut c = CellCollision::default();
    c.door_refs = door_refs.clone();
    read_door_swing_for(&c, &refs)
}

/// The swing of each hinged door of `col.door_refs`, from the references' placements and the models (SK_MESH_DIR / ~/.cache/sk-allq/meshes).
pub fn read_door_swing_for(col: &CellCollision, refs: &[crate::colimport::Placement]) -> std::collections::BTreeMap<i32, DoorSwing> {
    let mut out = std::collections::BTreeMap::new();
    let dirs = crate::colimport::mesh_dirs();
    for &r in col.door_refs.values() {
        let Some(p) = refs.get(r as usize) else { continue };
        if p.rot[0] != 0.0 || p.rot[1] != 0.0 {
            continue;
        }
        let Some(bytes) = crate::colimport::read_model(&dirs, &p.model) else { continue };
        let Ok(nif) = crate::nif::Nif::parse(&bytes) else { continue };
        if let Some(anim) = nif.door_anim() {
            // the hinge is the animated node's origin, not the reference's: the panel hangs off it
            let Some(h) = nif.door_hinge() else { continue };
            let w = crate::colimport::ref_xf(p.pos, p.rot, p.scale).apply(h);
            out.insert(r, DoorSwing { hinge: [w[0] as f32, w[1] as f32], anim });
        }
    }
    out
}
