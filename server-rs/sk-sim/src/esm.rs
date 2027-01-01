//! Bethesda plugins (TES5 format) read for the cell bank: the placed references of a site, its landscape heights and the base records the references name.
//! A port of the reading half of tools/nav/geometry.py (`Plugin`, `read_plugins`, `_walk_world`, `_walk_interior`, `_ref`): same walk, same overrides (a later
//! plugin's record replaces an earlier one's whole, a deleted record drops out), same filters, so the bank built here is byte-identical to the PC pipeline's.
use std::collections::BTreeMap;
use std::path::Path;

pub const PLUGINS: [&str; 6] = ["Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm", "SkyrimVR.esm"];

/// Base record types that have a model (geometry.py `MODEL_TYPES`).
const MODEL_TYPES: [&[u8; 4]; 33] = [
    b"STAT", b"MSTT", b"ACTI", b"TACT", b"DOOR", b"FURN", b"CONT", b"TREE", b"FLOR", b"MISC", b"LIGH", b"SCOL", b"BOOK", b"WEAP", b"ARMO", b"ALCH", b"INGR", b"KEYM", b"SLGM", b"AMMO", b"APPA", b"IDLM", b"HAZD", b"ADDN",
    b"EXPL", b"GRAS", b"TXST", b"SOUN", b"NPC_", b"LVLN", b"ARMA", b"SCRL", b"LVLI",
];

#[derive(Clone, Debug, Default)]
pub struct Base {
    pub kind: String,
    pub edid: String,
    pub model: String,
}

#[derive(Clone, Debug, Default)]
pub struct Ref {
    pub form: u32,
    pub kind: String,
    pub base: u32,
    pub pos: [f64; 3],
    pub rot: [f64; 3],
    pub scale: f64,
    pub disabled: bool,
    pub persistent: bool,
    pub parent: u32,
    pub opposite: bool,
    pub primitive: Option<([f64; 3], u32)>,
    /// XLOC: (level, key, flags)
    pub lock: Option<(u8, u32, u8)>,
    /// XTEL: this is a load door
    pub teleport: bool,
    pub flags: u32,
    pub far: bool,
}

/// One LAND record's heightmap: the cell's grid and its first 4 + 33 * 33 VHGT bytes.
#[derive(Clone, Debug)]
pub struct Land {
    pub grid: (i32, i32),
    pub vhgt: Vec<u8>,
}

fn u32at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn i32at(b: &[u8], o: usize) -> i32 {
    u32at(b, o) as i32
}
fn f32at(b: &[u8], o: usize) -> f32 {
    f32::from_bits(u32at(b, o))
}

/// (type, data) of each subrecord, with the XXXX big-size escape.
fn subrecords(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let (mut out, mut p, mut big) = (Vec::new(), 0usize, None::<usize>);
    while p + 6 <= data.len() {
        let st = [data[p], data[p + 1], data[p + 2], data[p + 3]];
        let mut sl = u16::from_le_bytes([data[p + 4], data[p + 5]]) as usize;
        if &st == b"XXXX" {
            if p + 10 <= data.len() {
                big = Some(u32at(data, p + 6) as usize);
            }
            p += 6 + sl;
            continue;
        }
        if let Some(b) = big.take() {
            sl = b;
        }
        let end = (p + 6 + sl).min(data.len());
        out.push((st, &data[(p + 6).min(end)..end]));
        p += 6 + sl;
    }
    out
}

fn zstr(d: &[u8]) -> String {
    let e = d.iter().position(|&c| c == 0).unwrap_or(d.len());
    // cp1252 as latin-1 (the plugins' names are ASCII in practice)
    d[..e].iter().map(|&c| c as char).collect()
}

/// What a site is (tools/train/sites.py `site_for`): a block of exterior cells, or interior cells.
#[derive(Clone, Debug)]
pub struct SiteDef {
    pub world: u32,
    /// interior cells (form ids); None for an exterior block
    pub cells: Option<Vec<u32>>,
    /// x0, y0, x1, y1 in game units (exterior)
    pub bounds: [f64; 4],
    pub margin: f64,
}

pub struct Scene {
    pub bases: BTreeMap<u32, Base>,
    /// sorted by form id
    pub refs: Vec<Ref>,
    /// the landscape records of the site's cells, in the order met
    pub land: Vec<Land>,
}

// ------------------------------------------------------------------------------------------------ plugins on disk, with an index

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::sync::Mutex;

/// Where a cell's children group (a type 6 group, header included) is, and which cell it is.
#[derive(Clone, Debug, PartialEq)]
struct CellEntry {
    /// the cell's grid (an exterior cell in a block); None for the world's persistent cell
    grid: Option<(i32, i32)>,
    start: u64,
    end: u64,
}

/// What one plugin file holds that a bake looks for: its base records (offsets), the children groups of the world's cells, the interiors' groups. Built once by a
/// streaming pass over the file and cached on disk (`EsmSet::open`).
#[derive(Clone, Debug, Default, PartialEq)]
struct PluginIdx {
    /// (form with load order, record offset, deleted), in file order
    bases: Vec<(u32, u64, bool)>,
    /// world form -> its cells' groups in file order
    worlds: BTreeMap<u32, Vec<CellEntry>>,
    /// interior cell form -> its children group
    interiors: BTreeMap<u32, (u64, u64)>,
}

struct Plugin {
    name: String,
    masters: Vec<String>,
    file: Mutex<File>,
    len: u64,
    idx: PluginIdx,
}

struct Rec {
    typ: [u8; 4],
    data: Vec<u8>,
}

fn rid_of(fid: u32, masters: &[String], name: &str, order: &[String]) -> u32 {
    let idx = (fid >> 24) as usize;
    let owner = if idx < masters.len() { masters[idx].as_str() } else { name };
    match order.iter().position(|p| p == owner) {
        Some(i) => (i as u32) << 24 | (fid & 0xFF_FFFF),
        None => fid,
    }
}

fn inflate(raw: &[u8], flags: u32) -> Vec<u8> {
    if flags & 0x40000 != 0 && raw.len() >= 4 {
        miniz_oxide::inflate::decompress_to_vec_zlib(&raw[4..]).unwrap_or_default()
    } else {
        raw.to_vec()
    }
}

/// Sequential reader for the index pass (never holds the file).
struct Rd {
    r: BufReader<File>,
    pos: u64,
}

impl Rd {
    fn seek(&mut self, to: u64) {
        if to != self.pos {
            let _ = self.r.seek_relative(to as i64 - self.pos as i64);
            self.pos = to;
        }
    }
    fn header(&mut self, at: u64) -> Option<[u8; 24]> {
        self.seek(at);
        let mut h = [0u8; 24];
        self.r.read_exact(&mut h).ok()?;
        self.pos += 24;
        Some(h)
    }
    fn bytes(&mut self, at: u64, n: usize) -> Option<Vec<u8>> {
        self.seek(at);
        let mut v = vec![0u8; n];
        self.r.read_exact(&mut v).ok()?;
        self.pos += n as u64;
        Some(v)
    }
}

fn build_index(path: &Path, masters: &[String], name: &str, order: &[String], start: u64, len: u64) -> Result<PluginIdx, String> {
    let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut rd = Rd { r: BufReader::with_capacity(1 << 20, f), pos: 0 };
    let mut idx = PluginIdx::default();
    let rid = |f: u32| rid_of(f, masters, name, order);
    let mut off = start;
    while off + 24 <= len {
        let Some(h) = rd.header(off) else { break };
        let size = u32at(&h, 4) as u64;
        let label = [h[8], h[9], h[10], h[11]];
        let end = off + size;
        if MODEL_TYPES.iter().any(|t| **t == label) {
            let mut p = off + 24;
            while p + 24 <= end {
                let Some(r) = rd.header(p) else { break };
                if &r[0..4] == b"GRUP" {
                    p += 24 + u32at(&r, 4) as u64;
                    continue;
                }
                let flags = u32at(&r, 8);
                idx.bases.push((rid(u32at(&r, 12)), p, flags & 0x20 != 0));
                p += 24 + u32at(&r, 4) as u64;
            }
        } else if &label == b"WRLD" {
            // WRLD records, each followed by its children group (1): the persistent cell, then the blocks (4, 5) of cells
            fn walk(rd: &mut Rd, idx: &mut PluginIdx, st: &mut WorldState, mut p: u64, end: u64, rid: &dyn Fn(u32) -> u32) {
                while p + 24 <= end {
                    let Some(h) = rd.header(p) else { return };
                    let size = u32at(&h, 4) as u64;
                    if &h[0..4] == b"GRUP" {
                        let label = u32at(&h, 8);
                        match i32at(&h, 12) {
                            1 => {
                                st.world = Some(rid(label));
                                st.blocks = false;
                                walk(rd, idx, st, p + 24, p + size, rid);
                            }
                            4 | 5 => {
                                st.blocks = true;
                                walk(rd, idx, st, p + 24, p + size, rid);
                            }
                            6 => {
                                if let (Some(w), Some((form, grid))) = (st.world, st.cell) {
                                    if rid(label) == form {
                                        idx.worlds.entry(w).or_default().push(CellEntry { grid, start: p, end: p + size });
                                    }
                                }
                            }
                            _ => {}
                        }
                        p += size;
                        continue;
                    }
                    let typ = [h[0], h[1], h[2], h[3]];
                    if &typ == b"WRLD" {
                        st.world = None;
                        st.blocks = false;
                    } else if &typ == b"CELL" {
                        let flags = u32at(&h, 8);
                        let form = rid(u32at(&h, 12));
                        let mut grid = None;
                        if st.blocks {
                            if let Some(raw) = rd.bytes(p + 24, size as usize) {
                                for (stt, d) in subrecords(&inflate(&raw, flags)) {
                                    if &stt == b"XCLC" && d.len() >= 8 {
                                        grid = Some((i32at(d, 0), i32at(d, 4)));
                                    }
                                }
                            }
                        }
                        st.cell = Some((form, grid));
                    }
                    p += 24 + size;
                }
            }
            let mut st = WorldState::default();
            walk(&mut rd, &mut idx, &mut st, off + 24, end, &rid);
        } else if &label == b"CELL" {
            // interior blocks (2), sub-blocks (3), each CELL then its children group (6, label = the cell)
            fn walk(rd: &mut Rd, idx: &mut PluginIdx, mut p: u64, end: u64, rid: &dyn Fn(u32) -> u32) {
                while p + 24 <= end {
                    let Some(h) = rd.header(p) else { return };
                    let size = u32at(&h, 4) as u64;
                    if &h[0..4] == b"GRUP" {
                        match i32at(&h, 12) {
                            2 | 3 => walk(rd, idx, p + 24, p + size, rid),
                            6 => {
                                idx.interiors.insert(rid(u32at(&h, 8)), (p, p + size));
                            }
                            _ => {}
                        }
                        p += size;
                        continue;
                    }
                    p += 24 + size;
                }
            }
            walk(&mut rd, &mut idx, off + 24, end, &rid);
        }
        off = end;
    }
    Ok(idx)
}

#[derive(Default)]
struct WorldState {
    world: Option<u32>,
    blocks: bool,
    cell: Option<(u32, Option<(i32, i32)>)>,
}

// the on-disk index: little-endian, versioned
const INDEX_MAGIC: &[u8; 8] = b"SKESMIX2";

fn put32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_le_bytes());
}
fn put64(o: &mut Vec<u8>, v: u64) {
    o.extend_from_slice(&v.to_le_bytes());
}

impl PluginIdx {
    fn encode(&self) -> Vec<u8> {
        let mut o = INDEX_MAGIC.to_vec();
        put32(&mut o, self.bases.len() as u32);
        for &(f, off, del) in &self.bases {
            put32(&mut o, f);
            put64(&mut o, off);
            o.push(del as u8);
        }
        put32(&mut o, self.worlds.len() as u32);
        for (w, cells) in &self.worlds {
            put32(&mut o, *w);
            put32(&mut o, cells.len() as u32);
            for c in cells {
                match c.grid {
                    Some((x, y)) => {
                        o.push(1);
                        put32(&mut o, x as u32);
                        put32(&mut o, y as u32);
                    }
                    None => o.push(0),
                }
                put64(&mut o, c.start);
                put64(&mut o, c.end);
            }
        }
        put32(&mut o, self.interiors.len() as u32);
        for (c, (a, b)) in &self.interiors {
            put32(&mut o, *c);
            put64(&mut o, *a);
            put64(&mut o, *b);
        }
        o
    }

    fn decode(b: &[u8]) -> Option<PluginIdx> {
        if b.len() < 8 || &b[0..8] != INDEX_MAGIC {
            return None;
        }
        let mut p = 8usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let s = b.get(p..p + n)?;
            p += n;
            Some(s)
        };
        let u32r = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let u64r = |s: &[u8]| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
        let mut idx = PluginIdx::default();
        let n = u32r(take(4)?) as usize;
        for _ in 0..n {
            let f = u32r(take(4)?);
            let off = u64r(take(8)?);
            let del = take(1)?[0] != 0;
            idx.bases.push((f, off, del));
        }
        let nw = u32r(take(4)?) as usize;
        for _ in 0..nw {
            let w = u32r(take(4)?);
            let nc = u32r(take(4)?) as usize;
            let mut v = Vec::with_capacity(nc);
            for _ in 0..nc {
                let grid = if take(1)?[0] == 1 {
                    let x = u32r(take(4)?) as i32;
                    let y = u32r(take(4)?) as i32;
                    Some((x, y))
                } else {
                    None
                };
                let start = u64r(take(8)?);
                let end = u64r(take(8)?);
                v.push(CellEntry { grid, start, end });
            }
            idx.worlds.insert(w, v);
        }
        let ni = u32r(take(4)?) as usize;
        for _ in 0..ni {
            let c = u32r(take(4)?);
            let a = u64r(take(8)?);
            let e = u64r(take(8)?);
            idx.interiors.insert(c, (a, e));
        }
        Some(idx)
    }
}

impl Plugin {
    fn open(path: &Path, order: &[String], cache: Option<&Path>) -> Result<Plugin, String> {
        let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let meta = f.metadata().map_err(|e| e.to_string())?;
        let len = meta.len();
        let mut head = [0u8; 24];
        f.read_exact(&mut head).map_err(|e| format!("{}: {e}", path.display()))?;
        if &head[0..4] != b"TES4" {
            return Err(format!("{}: not a plugin", path.display()));
        }
        let hsize = u32at(&head, 4) as usize;
        let mut hb = vec![0u8; hsize];
        f.read_exact(&mut hb).map_err(|e| e.to_string())?;
        let mut masters = Vec::new();
        for (st, d) in subrecords(&hb) {
            if &st == b"MAST" {
                masters.push(zstr(d));
            }
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let start = 24 + hsize as u64;
        // the cached index is keyed by the file's name, size and modification time and by the load order
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let key = xxhash_rust::xxh3::xxh3_64(format!("{name}|{len}|{mtime}|{}", order.join(",")).as_bytes());
        let cfile = cache.map(|c| c.join(format!("esm-{name}-{key:016x}.idx")));
        let idx = match cfile.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| PluginIdx::decode(&b)) {
            Some(i) => i,
            None => {
                let i = build_index(path, &masters, &name, order, start, len)?;
                if let Some(p) = &cfile {
                    let _ = std::fs::create_dir_all(p.parent().unwrap());
                    let tmp = p.with_extension("tmp");
                    if std::fs::write(&tmp, i.encode()).is_ok() {
                        let _ = std::fs::rename(&tmp, p);
                    }
                }
                i
            }
        };
        Ok(Plugin { name, masters, file: Mutex::new(f), len, idx })
    }

    fn rid(&self, fid: u32, order: &[String]) -> u32 {
        rid_of(fid, &self.masters, &self.name, order)
    }

    fn read_range(&self, a: u64, b: u64) -> Vec<u8> {
        let mut f = self.file.lock().unwrap();
        let mut v = vec![0u8; (b.min(self.len) - a.min(b)) as usize];
        if f.seek(SeekFrom::Start(a)).is_ok() {
            let _ = f.read_exact(&mut v);
        }
        v
    }

    /// The record at an offset (header and inflated data).
    fn record_at(&self, off: u64) -> Option<Rec> {
        let h = self.read_range(off, off + 24);
        if h.len() < 24 {
            return None;
        }
        let size = u32at(&h, 4) as u64;
        let raw = self.read_range(off + 24, off + 24 + size);
        let flags = u32at(&h, 8);
        Some(Rec { typ: [h[0], h[1], h[2], h[3]], data: inflate(&raw, flags) })
    }
}

/// The game's plugins in load order, indexed. Nothing but the indexes is held in memory: records are read from the files as a site needs them.
pub struct EsmSet {
    pub order: Vec<String>,
    plugins: Vec<Plugin>,
    /// base form -> (plugin, record offset): the winners after overrides and deletions
    bases: BTreeMap<u32, (usize, u64)>,
}

impl EsmSet {
    /// `cache`: a folder to keep the plugin indexes in (built by one streaming pass over each plugin, then reused); None builds them every time.
    pub fn open(data: &Path, cache: Option<&Path>) -> Result<EsmSet, String> {
        let order: Vec<String> = PLUGINS.iter().filter(|p| data.join(p).exists()).map(|s| s.to_string()).collect();
        if !order.contains(&PLUGINS[0].to_string()) {
            return Err(format!("{}: no {} here (not a Skyrim Data folder)", data.display(), PLUGINS[0]));
        }
        let mut plugins = Vec::new();
        for n in &order {
            plugins.push(Plugin::open(&data.join(n), &order, cache)?);
        }
        let mut bases: BTreeMap<u32, (usize, u64)> = BTreeMap::new();
        for (i, pl) in plugins.iter().enumerate() {
            for &(form, off, del) in &pl.idx.bases {
                if del {
                    bases.remove(&form);
                } else {
                    bases.insert(form, (i, off));
                }
            }
        }
        Ok(EsmSet { order, plugins, bases })
    }

    fn base(&self, form: u32) -> Option<Base> {
        let &(i, off) = self.bases.get(&form)?;
        let r = self.plugins[i].record_at(off)?;
        let mut b = Base { kind: String::from_utf8_lossy(&r.typ).to_string(), ..Default::default() };
        for (st, d) in subrecords(&r.data) {
            match &st {
                b"EDID" => b.edid = zstr(d),
                b"MODL" if b.model.is_empty() => b.model = zstr(d),
                _ => {}
            }
        }
        Some(b)
    }

    /// geometry.py `read_plugins` + the sorted refs and enable parents of `extract`, for one site.
    pub fn scene(&self, site: &SiteDef) -> Scene {
        let mut refs: BTreeMap<u32, Ref> = BTreeMap::new();
        let mut persistent: BTreeMap<u32, Ref> = BTreeMap::new();
        let mut land: Vec<(u32, Land)> = Vec::new();
        let interior = site.cells.is_some();
        let grid = if interior {
            (1, 1, 0, 0)
        } else {
            let [x0, y0, x1, y1] = site.bounds;
            let m = site.margin;
            let f = |v: f64| (v / 4096.0).floor() as i32;
            (f(x0 - m), f(y0 - m), f(x1 + m), f(y1 + m))
        };
        // (an interior site still walks Tamriel, for its persistent references: enable parents there are added as far references; geometry.py does the same)
        let tamriel = SiteDef { world: 0x3C, cells: None, bounds: [13000.0, -85500.0, 18500.0, -77500.0], margin: 1500.0 };
        let wsite = if interior { &tamriel } else { site };
        for pl in &self.plugins {
            if let Some(cells) = pl.idx.worlds.get(&wsite.world) {
                for c in cells {
                    let (gx0, gy0, gx1, gy1) = grid;
                    if let Some(g) = c.grid {
                        if !(gx0 <= g.0 && g.0 <= gx1 && gy0 <= g.1 && g.1 <= gy1) {
                            continue;
                        }
                    }
                    let w = pl.read_range(c.start, c.end);
                    self.cell_group(pl, &w, c.grid, &mut refs, &mut persistent, &mut land, grid, wsite);
                }
            }
            if let Some(want) = &site.cells {
                for cell in want {
                    if let Some(&(a, b)) = pl.idx.interiors.get(cell) {
                        let w = pl.read_range(a, b);
                        self.interior_group(pl, &w, &mut refs, *cell);
                    }
                }
            }
        }
        // enable parents placed elsewhere in the world's persistent cell
        let forms: Vec<u32> = refs.keys().copied().collect();
        for f in forms {
            let p = refs[&f].parent;
            if p != 0 && !refs.contains_key(&p) {
                if let Some(r) = persistent.get(&p) {
                    let mut r = r.clone();
                    r.far = true;
                    refs.insert(p, r);
                }
            }
        }
        let refs: Vec<Ref> = refs.into_values().collect();
        let used: std::collections::BTreeSet<u32> = refs.iter().map(|r| r.base).collect();
        let bases = used.iter().filter_map(|f| self.base(*f).map(|b| (*f, b))).collect();
        // (a later plugin's LAND for a cell replaces the earlier one in place)
        let mut order: Vec<u32> = Vec::new();
        let mut by: BTreeMap<u32, Land> = BTreeMap::new();
        for (c, l) in land {
            if !by.contains_key(&c) {
                order.push(c);
            }
            by.insert(c, l);
        }
        Scene { bases, refs, land: order.into_iter().map(|c| by.remove(&c).unwrap()).collect() }
    }

    fn make_ref(&self, pl: &Plugin, rtyp: [u8; 4], flags: u32, form: u32, data: &[u8], cell_grid: Option<(i32, i32)>) -> Option<Ref> {
        if flags & 0x20 != 0 {
            return None;
        }
        let mut r = Ref { form, kind: String::from_utf8_lossy(&rtyp).to_string(), scale: 1.0, disabled: flags & 0x800 != 0, persistent: cell_grid.is_none(), ..Default::default() };
        for (st, d) in subrecords(data) {
            match &st {
                b"NAME" if d.len() >= 4 => r.base = pl.rid(u32at(d, 0), &self.order),
                b"DATA" if d.len() >= 24 => {
                    for k in 0..3 {
                        r.pos[k] = f32at(d, 4 * k) as f64;
                        r.rot[k] = f32at(d, 12 + 4 * k) as f64;
                    }
                }
                b"XSCL" if d.len() >= 4 => r.scale = f32at(d, 0) as f64,
                b"XESP" if d.len() >= 8 => {
                    r.parent = pl.rid(u32at(d, 0), &self.order);
                    r.opposite = u32at(d, 4) & 1 != 0;
                }
                b"XPRM" if d.len() >= 32 => r.primitive = Some(([f32at(d, 0) as f64, f32at(d, 4) as f64, f32at(d, 8) as f64], u32at(d, 28))),
                b"XLOC" if d.len() >= 9 => {
                    let k = u32at(d, 4);
                    r.lock = Some((d[0], if k != 0 { pl.rid(k, &self.order) } else { 0 }, d[8]));
                }
                b"XTEL" if d.len() >= 4 => r.teleport = true,
                _ => {}
            }
        }
        r.flags = flags;
        Some(r)
    }

    /// The records inside a cell's children group (its subgroups 8, 9, 10 flattened) as (type, flags, form, data).
    fn records<'a>(&self, w: &'a [u8], mut f: impl FnMut([u8; 4], u32, u32, Vec<u8>)) {
        let mut p = 0usize;
        while p + 24 <= w.len() {
            let size = u32at(w, p + 4) as usize;
            if &w[p..p + 4] == b"GRUP" {
                p += 24; // (every subgroup of a cell's children is walked)
                continue;
            }
            let flags = u32at(w, p + 8);
            let raw = &w[(p + 24).min(w.len())..(p + 24 + size).min(w.len())];
            f([w[p], w[p + 1], w[p + 2], w[p + 3]], flags, u32at(w, p + 12), inflate(raw, flags));
            p += 24 + size;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cell_group(&self, pl: &Plugin, w: &[u8], cell_grid: Option<(i32, i32)>, refs: &mut BTreeMap<u32, Ref>, persistent: &mut BTreeMap<u32, Ref>, land: &mut Vec<(u32, Land)>, grid: (i32, i32, i32, i32), site: &SiteDef) {
        let (gx0, _gy0, gx1, _gy1) = grid;
        let (margin, bounds) = (site.margin, site.bounds);
        let near = |x: f64, y: f64| bounds[0] - margin <= x && x <= bounds[2] + margin && bounds[1] - margin <= y && y <= bounds[3] + margin;
        // the group header's label is the cell (a form id with load order of this plugin's masters)
        let cell = pl.rid(u32at(w, 8), &self.order);
        self.records(w, |typ, flags, fid, data| {
            let form = pl.rid(fid, &self.order);
            match &typ {
                b"REFR" | b"PGRE" | b"PHZD" | b"ACHR" => {
                    let Some(rf) = self.make_ref(pl, typ, flags, form, &data, cell_grid) else {
                        refs.remove(&form);
                        persistent.remove(&form);
                        return;
                    };
                    if cell_grid.is_none() {
                        persistent.insert(form, rf.clone());
                    }
                    if cell_grid.is_some() && near(rf.pos[0], rf.pos[1]) {
                        refs.insert(form, rf);
                    } else if cell_grid.is_none() && near(rf.pos[0], rf.pos[1]) && gx0 <= gx1 {
                        refs.insert(form, rf);
                    } else {
                        refs.remove(&form);
                    }
                }
                b"LAND" => {
                    for (st, d) in subrecords(&data) {
                        if &st == b"VHGT" && cell_grid.is_some() && d.len() >= 4 + 33 * 33 {
                            land.push((cell, Land { grid: cell_grid.unwrap(), vhgt: d[..4 + 33 * 33].to_vec() }));
                        }
                    }
                }
                _ => {}
            }
        });
    }

    fn interior_group(&self, pl: &Plugin, w: &[u8], refs: &mut BTreeMap<u32, Ref>, _cell: u32) {
        self.records(w, |typ, flags, fid, data| {
            let form = pl.rid(fid, &self.order);
            if matches!(&typ, b"REFR" | b"PGRE" | b"PHZD" | b"ACHR") {
                let Some(mut rf) = self.make_ref(pl, typ, flags, form, &data, Some((0, 0))) else {
                    refs.remove(&form);
                    return;
                };
                rf.persistent = false;
                refs.insert(form, rf);
            }
        });
    }
}

/// geometry.py `enabled_mask`: whether each reference is enabled following its enable parents (no script switches).
pub fn enabled_mask(refs: &[Ref]) -> Vec<bool> {
    let by: BTreeMap<u32, &Ref> = refs.iter().map(|r| (r.form, r)).collect();
    let mut memo: BTreeMap<u32, bool> = BTreeMap::new();
    fn on(f: u32, depth: u32, by: &BTreeMap<u32, &Ref>, memo: &mut BTreeMap<u32, bool>) -> bool {
        if let Some(&v) = memo.get(&f) {
            return v;
        }
        let r = by.get(&f);
        let own = r.map_or(true, |r| !r.disabled);
        let mut v = own;
        if let Some(r) = r {
            if r.parent != 0 && depth < 32 {
                v = own && (on(r.parent, depth + 1, by, memo) != r.opposite);
            }
        }
        memo.insert(f, v);
        v
    }
    refs.iter().map(|r| on(r.form, 0, &by, &mut memo)).collect()
}

/// geometry.py `land_tris`: the heightmaps as triangles (VHGT rows south to north), landscape order.
pub fn land_tris(land: &[Land]) -> Vec<[[f32; 3]; 3]> {
    let mut out: Vec<[[f32; 3]; 3]> = Vec::new();
    for c in land {
        let off = f32::from_bits(u32at(&c.vhgt, 0)) as f64;
        let steps: Vec<f64> = c.vhgt[4..4 + 33 * 33].iter().map(|&b| b as i8 as f64).collect();
        let mut rows = [0.0f64; 33];
        let mut acc = 0.0;
        for i in 0..33 {
            acc += steps[i * 33];
            rows[i] = off + acc;
        }
        let mut h = [[0.0f64; 33]; 33];
        for i in 0..33 {
            let mut cum = 0.0;
            for j in 0..33 {
                if j > 0 {
                    cum += steps[i * 33 + j];
                }
                h[i][j] = (rows[i] + cum) * 8.0;
            }
        }
        let (gx, gy) = c.grid;
        let p = |i: usize, j: usize| [(gx as f64 * 4096.0 + j as f64 * 128.0), (gy as f64 * 4096.0 + i as f64 * 128.0), h[i][j]];
        let cast = |v: [f64; 3]| [v[0] as f32, v[1] as f32, v[2] as f32];
        let mut first = Vec::with_capacity(32 * 32);
        let mut second = Vec::with_capacity(32 * 32);
        for i in 0..32 {
            for j in 0..32 {
                let (a, b2, c2, d2) = (p(i, j), p(i, j + 1), p(i + 1, j), p(i + 1, j + 1));
                first.push([cast(a), cast(b2), cast(d2)]);
                second.push([cast(a), cast(d2), cast(c2)]);
            }
        }
        out.extend(first);
        out.extend(second);
    }
    out
}
