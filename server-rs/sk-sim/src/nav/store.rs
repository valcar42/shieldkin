//! The navmesh of a whole game, streamed: an index of every mesh in a `.sknav` (built by one pass over the file), the infos, the load
//! doors and the world table in memory (the NAVI graph is small), and the meshes themselves read from disk on demand into a
//! bounded cache. A path request loads only the meshes of the route its high-level search chose (`nav::infos`), so a trip from Riverwood
//! to Whiterun touches a few dozen of the 15,966 meshes however large the file is. The engine does the same on its side: it streams
//! cells in and builds the detailed path only over the navmeshes that are loaded (`FUN_14114DD90`, `FUN_141152D00`, docs/re/AI.md 7.3.2).
use super::mesh::*;
use super::sknav::{parse_mesh, parse_tail, parse_worlds, Info, LoadDoor, R};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, RwLock};

/// (r948, 12-22) `SK_READY_OFF_TICK` (default on; 0: off): the navmesh's work is made ready off the tick or done once. The first adoption of
/// Helgen's alias actors held the game PC's tick 234-262 ms of CPU (tests/r809_start_stalls.rs): parsing the 6,414 meshes of their
/// window (113 ms with the reads), 18 door-chain searches each passing over every load door for each space (78 ms), and a scan of the
/// whole cache for the oldest mesh at every read past its 512 (34 ms). On: an exterior region's build thread parses its worldspace's
/// meshes (`Store::keep_world`), a search looks up a space's doors (route.rs `door_chain_in`), the oldest mesh is found by order. A mesh
/// is the parse of the same record, a chain and an evicted mesh are the same ones: no result changes, only when the work is done.
/// The same switch: packages.txt's names not copied for every actor first seen (packages.rs `add_to`), the first look's seats from its one
/// parse (seatdata.rs), and the light at a player's eye once a judging (detect.rs `tick_with`).
pub fn ready_off_tick_on() -> bool {
    match READY_OFF_TICK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => *READY_OFF_TICK_ENV.get_or_init(|| std::env::var("SK_READY_OFF_TICK").map_or(true, |v| v != "0")), // (r948) SK_READY_OFF_TICK: default on, =0 off
    }
}
static READY_OFF_TICK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static READY_OFF_TICK_ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
/// (tests) force `ready_off_tick_on` (None: the environment's).
pub fn set_ready_off_tick(v: Option<bool>) {
    READY_OFF_TICK.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug)]
pub struct MeshLoc {
    off: u64,
    len: u32,
    pub world: u32,
    pub cell: u32,
    pub grid: (i16, i16),
}

#[derive(Default)]
struct Cache {
    map: BTreeMap<u32, (Arc<NavMesh>, u64)>,
    /// (r948) the same meshes by (last use, form): the first is the one to go
    order: BTreeSet<(u64, u32)>,
    tick: u64,
    cap: usize,
    /// meshes read from disk since opening (a mesh evicted and wanted again counts again)
    reads: u64,
    /// the most meshes held at once
    peak: usize,
}

pub struct Store {
    file: Mutex<std::fs::File>,
    locs: BTreeMap<u32, MeshLoc>,
    pub infos: BTreeMap<u32, Info>,
    pub doors: BTreeMap<u32, LoadDoor>,
    pub worlds: BTreeMap<u32, u32>,
    by_grid: BTreeMap<(u32, i16, i16), Vec<u32>>,
    by_cell: BTreeMap<u32, Vec<u32>>,
    cache: Mutex<Cache>,
    /// (r948) the worldspaces whose meshes are all parsed (`keep_world`): (form -> mesh), never evicted
    kept: RwLock<BTreeMap<u32, BTreeMap<u32, Arc<NavMesh>>>>,
}

fn rd_u32(f: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    f.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

impl Store {
    /// Index `path`. `cap`: how many parsed meshes the cache keeps (least recently used out first).
    pub fn open(path: &std::path::Path, cap: usize) -> Result<Store, String> {
        let e = |x: std::io::Error| format!("{}: {x}", path.display());
        let mut f = BufReader::with_capacity(1 << 20, std::fs::File::open(path).map_err(e)?);
        let mut head = [0u8; 8];
        f.read_exact(&mut head).map_err(e)?;
        if &head != b"SKNAV1\0\0" {
            return Err("not SKNAV1".into());
        }
        let (nm, ni, nd) = (rd_u32(&mut f).map_err(e)?, rd_u32(&mut f).map_err(e)?, rd_u32(&mut f).map_err(e)?);
        rd_u32(&mut f).map_err(e)?;
        let mut pos: u64 = 24;
        let mut locs = BTreeMap::new();
        let (mut by_grid, mut by_cell): (BTreeMap<(u32, i16, i16), Vec<u32>>, BTreeMap<u32, Vec<u32>>) = Default::default();
        for _ in 0..nm {
            let start = pos;
            let mut h = [0u8; 44];
            f.read_exact(&mut h).map_err(e)?;
            let u = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
            let (form, world, cell) = (u(0), u(4), u(8));
            let gx = i16::from_le_bytes([h[12], h[13]]);
            let gy = i16::from_le_bytes([h[14], h[15]]);
            let (nv, nt, nl, ndt, nc) = (u(16) as u64, u(20) as u64, u(24) as u64, u(28) as u64, u(32) as u64);
            let fixed = 12 * nv + 16 * nt + 12 * nl + 12 * ndt + ((2 * nc + 3) & !3);
            f.seek_relative(fixed as i64).map_err(e)?;
            let divisor = rd_u32(&mut f).map_err(e)? as u64;
            f.seek_relative(32).map_err(e)?;
            let mut grid_bytes = 36u64;
            for _ in 0..divisor * divisor {
                let k = rd_u32(&mut f).map_err(e)? as u64;
                let padded = (2 * k + 3) & !3;
                f.seek_relative(padded as i64).map_err(e)?;
                grid_bytes += 4 + padded;
            }
            pos = start + 44 + fixed + grid_bytes;
            locs.insert(form, MeshLoc { off: start, len: (pos - start) as u32, world, cell, grid: (gx, gy) });
            if world == 0 {
                by_cell.entry(cell).or_default().push(form);
            } else {
                by_grid.entry((world, gx, gy)).or_default().push(form);
            }
        }
        f.seek(SeekFrom::Start(pos)).map_err(e)?;
        let mut rest = Vec::new();
        f.read_to_end(&mut rest).map_err(e)?;
        let mut r = R { b: &rest, o: 0 };
        let (infos, doors) = parse_tail(&mut r, ni, nd)?;
        let worlds = parse_worlds(&mut r);
        let file = Mutex::new(std::fs::File::open(path).map_err(e)?);
        Ok(Store { file, locs, infos, doors, worlds, by_grid, by_cell, cache: Mutex::new(Cache { cap: cap.max(1), ..Default::default() }), kept: Default::default() })
    }

    pub fn mesh_count(&self) -> usize {
        self.locs.len()
    }
    pub fn loc(&self, form: u32) -> Option<&MeshLoc> {
        self.locs.get(&form)
    }
    /// The meshes of an exterior grid cell (forms, ascending).
    /// Every exterior cell grid with the meshes in it (key: worldspace, x, y).
    pub fn grids(&self) -> impl Iterator<Item = (&(u32, i16, i16), &Vec<u32>)> {
        self.by_grid.iter()
    }

    /// (r988) Every navmesh of the file, by form.
    pub fn forms(&self) -> Vec<u32> {
        self.locs.keys().copied().collect()
    }
    pub fn of_grid(&self, world: u32, gx: i16, gy: i16) -> &[u32] {
        self.by_grid.get(&(world, gx, gy)).map_or(&[], |v| v)
    }
    /// The meshes of an interior cell (forms, ascending).
    pub fn of_cell(&self, cell: u32) -> &[u32] {
        self.by_cell.get(&cell).map_or(&[], |v| v)
    }
    /// (meshes read from disk so far, most meshes held at once)
    pub fn stats(&self) -> (u64, usize) {
        let c = self.cache.lock().unwrap();
        (c.reads, c.peak)
    }

    /// (r948, `SK_READY_OFF_TICK`) Parse every mesh of worldspace `world` and keep them (Tamriel's are ~70% of all.sknav): for a build thread,
    /// so no tick reads them. `mesh` answers from here once it is done, and from the cache or the file until then.
    pub fn keep_world(&self, world: u32) -> usize {
        if let Some(k) = self.kept.read().unwrap().get(&world) {
            return k.len();
        }
        let forms: Vec<u32> = self.by_grid.range((world, i16::MIN, i16::MIN)..=(world, i16::MAX, i16::MAX)).flat_map(|(_, v)| v.iter().copied()).collect();
        let all: BTreeMap<u32, Arc<NavMesh>> = forms.into_iter().filter_map(|f| Some((f, Arc::new(self.read(self.locs.get(&f)?)?)))).collect();
        let n = all.len();
        self.kept.write().unwrap().entry(world).or_insert(all);
        n
    }

    /// A mesh's record, read and parsed.
    fn read(&self, loc: &MeshLoc) -> Option<NavMesh> {
        let mut buf = vec![0u8; loc.len as usize];
        {
            let mut f = self.file.lock().unwrap();
            f.seek(SeekFrom::Start(loc.off)).ok()?;
            f.read_exact(&mut buf).ok()?;
        }
        parse_mesh(&mut R { b: &buf, o: 0 }).ok()
    }

    /// One mesh, from the kept worldspaces (r948), the cache or the file.
    pub fn mesh(&self, form: u32) -> Option<Arc<NavMesh>> {
        let loc = *self.locs.get(&form)?;
        if loc.world != 0 {
            if let Some(m) = self.kept.read().unwrap().get(&loc.world).and_then(|k| k.get(&form)) {
                return Some(m.clone());
            }
        }
        {
            let mut c = self.cache.lock().unwrap();
            c.tick += 1;
            let t = c.tick;
            if let Some(e) = c.map.get_mut(&form) {
                let was = std::mem::replace(&mut e.1, t);
                let m = e.0.clone();
                c.order.remove(&(was, form));
                c.order.insert((t, form));
                return Some(m);
            }
        }
        let m = Arc::new(self.read(&loc)?);
        let mut c = self.cache.lock().unwrap();
        c.reads += 1;
        c.tick += 1;
        let t = c.tick;
        if let Some((_, was)) = c.map.insert(form, (m.clone(), t)) {
            c.order.remove(&(was, form)); // (another thread read it meanwhile)
        }
        c.order.insert((t, form));
        while c.map.len() > c.cap {
            // the least recently used goes (ties: the lowest form)
            let old = if ready_off_tick_on() {
                *c.order.first().unwrap()
            } else {
                c.map.iter().map(|(k, v)| (v.1, *k)).min().unwrap()
            };
            c.order.remove(&old);
            c.map.remove(&old.1);
        }
        let n = c.map.len();
        c.peak = c.peak.max(n);
        Some(m)
    }

    /// A `NavSet` over the given meshes (those that exist).
    pub fn set_of(&self, forms: &[u32]) -> NavSet {
        NavSet::from_arcs(forms.iter().filter_map(|&f| self.mesh(f)).collect())
    }
}
