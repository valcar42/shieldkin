//! skcells: the cell bank (docs/design/world-stream.md).
//!
//!   skcells build --catalog DIR --out DIR [--only TEXT] [--skip-existing]   cells from the catalog's sites (`<site>-col.npz` + `-refs.json`): one file per cell
//!                                                         (--skip-existing: cells already in DIR are left as they are, so sites can be added to a bank)
//!   skcells bake --data DATA --out DIR (--cell KEY... | --cells-file FILE | --cells-from BANK) [--compare BANK] [--cache DIR]   bake the sites of the named cells (`x-<world>-<x>_<y>`, `i-<cell>`) from the game install (the plugins and
//!                                                         archives in DATA, no catalog); with --compare, each baked cell's identity against the same cell in BANK
//!   skcells info DIR                                      the bank: cells, bytes, per-world counts
//!   skcells bench DIR [--world W]                         read every cell (of a world) back: load time and sizes
use sk_sim::cellbank::{build_site, read_locks, Bank, CellKey, SiteSource};
use sk_sim::colimport::{mesh_dirs, read_refs};
use sk_sim::npz::CellCollision;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// `i-<cell>` or `x-<world>-<x0>_<y0>_<x1>_<y1>` (inclusive grid cells).
enum Site {
    Interior(u32),
    Block { world: u32, x0: i32, y0: i32, x1: i32, y1: i32 },
}

fn parse_site(name: &str) -> Option<Site> {
    if let Some(h) = name.strip_prefix("i-") {
        return u32::from_str_radix(h, 16).ok().map(Site::Interior);
    }
    let rest = name.strip_prefix("x-")?;
    let (w, xy) = rest.split_once('-')?;
    let v: Vec<i32> = xy.split('_').filter_map(|p| p.parse().ok()).collect();
    if v.len() != 4 {
        return None;
    }
    Some(Site::Block { world: u32::from_str_radix(w, 16).ok()?, x0: v[0], y0: v[1], x1: v[2], y1: v[3] })
}

fn build(args: &[String]) {
    let cat = PathBuf::from(opt(args, "--catalog").expect("--catalog DIR"));
    let out = PathBuf::from(opt(args, "--out").expect("--out DIR"));
    let only = opt(args, "--only");
    std::fs::create_dir_all(&out).unwrap();
    let dirs = mesh_dirs();
    eprintln!("mesh dirs: {dirs:?}");
    let mut names: Vec<String> = std::fs::read_dir(&cat)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix("-col.npz").map(String::from))
        .filter(|n| only.as_ref().map_or(true, |o| n.contains(o.as_str())))
        .collect();
    names.sort();
    let mut models = BTreeMap::new();
    let mut done: BTreeSet<CellKey> = BTreeSet::new();
    if args.iter().any(|a| a == "--skip-existing") {
        if let Ok(b) = Bank::open(&out, 1) {
            done.extend(b.keys().copied());
        }
    }
    let (mut written, mut bytes) = (0usize, 0u64);
    let t = Instant::now();
    for name in names {
        let Some(site) = parse_site(&name) else { continue };
        let (Ok(refs_text), true) = (std::fs::read_to_string(cat.join(format!("{name}-refs.json"))), true) else { continue };
        let Ok(refs) = read_refs(&refs_text) else { continue };
        let col = match CellCollision::load(&cat.join(format!("{name}-col.npz"))) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{name}: {e:?}");
                continue;
            }
        };
        let locks = std::fs::read_to_string(cat.join(format!("{name}-doors.json"))).map(|t| read_locks(&t)).unwrap_or_default();
        let have = done.clone();
        let (world, interior, pred): (u32, Option<u32>, Box<dyn Fn(&CellKey) -> bool>) = match site {
            Site::Interior(c) => (0, Some(c), Box::new(move |k: &CellKey| !have.contains(k) && *k == CellKey::interior(c))),
            Site::Block { world, x0, y0, x1, y1 } => (world, None, Box::new(move |k: &CellKey| k.world == world && (x0..=x1).contains(&k.x) && (y0..=y1).contains(&k.y) && !have.contains(k))),
        };
        let cells = build_site(&SiteSource { refs: &refs, col: &col, cells: &*pred, world, interior, locks: &locks }, &dirs, &mut models);
        // persistent references (stored in the worldspace's persistent cell) are placed by position like the rest; PERSISTENT.txt says what became of each
        // one in this site's cells: placed (it collides), door (a door with no collision of its own: a load door's marker), or none (nothing collides)
        let mut per = String::new();
        for r in refs.iter().filter(|r| r.persistent && r.on != 0) {
            let k = match site {
                Site::Interior(c) => CellKey::interior(c),
                Site::Block { world, .. } => CellKey::at(world, [r.pos[0] as f32, r.pos[1] as f32, r.pos[2] as f32]),
            };
            if !(*pred)(&k) {
                continue;
            }
            let how = if cells.get(&k).map_or(false, |c| c.placed.iter().any(|p| p.form == r.form)) { "placed" } else if r.base_type == "DOOR" { "door" } else { "none" };
            per.push_str(&format!("{:08X} {} {how}\n", r.form, k.name()));
        }
        if !per.is_empty() {
            use std::io::Write;
            std::fs::OpenOptions::new().create(true).append(true).open(out.join("PERSISTENT.txt")).unwrap().write_all(per.as_bytes()).unwrap();
        }
        let mut n = 0;
        for (k, cell) in cells {
            let b = cell.encode();
            std::fs::write(Bank::path_of(&out, &k), &b).unwrap();
            bytes += b.len() as u64;
            written += 1;
            n += 1;
            done.insert(k);
        }
        eprintln!("{name}: {n} cells ({} models cached) {:.1}s", models.len(), t.elapsed().as_secs_f32());
    }
    println!("{written} cells, {:.1} MB, {:.1}s", bytes as f64 / 1e6, t.elapsed().as_secs_f32());
}

fn info(dir: &Path) {
    let bank = Bank::open(dir, 4).unwrap();
    let mut per: BTreeMap<u32, (usize, u64)> = BTreeMap::new();
    for k in bank.keys() {
        let sz = std::fs::metadata(Bank::path_of(dir, k)).map(|m| m.len()).unwrap_or(0);
        let e = per.entry(k.world).or_default();
        e.0 += 1;
        e.1 += sz;
    }
    for (w, (n, b)) in per {
        println!("world {w:08X}: {n} cells, {:.1} MB", b as f64 / 1e6);
    }
}

fn bench(dir: &Path, world: Option<u32>) {
    let bank = Bank::open(dir, 1).unwrap();
    let keys: Vec<CellKey> = bank.keys().copied().filter(|k| world.map_or(true, |w| k.world == w)).collect();
    let t = Instant::now();
    let (mut parts, mut tris, mut bytes) = (0usize, 0usize, 0usize);
    for k in &keys {
        let c = bank.get(k).unwrap();
        parts += c.placed.len();
        tris += c.land.len();
        bytes += c.encode().len();
    }
    let el = t.elapsed();
    println!("{} cells read back in {:?} ({:.2} ms each): {parts} placed references, {tris} landscape triangles, {:.1} MB", keys.len(), el, el.as_secs_f64() * 1000.0 / keys.len().max(1) as f64, bytes as f64 / 1e6);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("build") => build(&args),
        Some("bake") => bake(&args),
        Some("digest") => println!("{:016x}", Bank::open(Path::new(args.get(1).expect("DIR")), 1).unwrap().digest().unwrap()),
        Some("info") => info(Path::new(args.get(1).expect("DIR"))),
        Some("bench") => bench(Path::new(args.get(1).expect("DIR")), opt(&args, "--world").and_then(|w| u32::from_str_radix(&w, 16).ok())),
        _ => eprintln!("skcells build|info|bench (see the file header)"),
    }
}

fn bake(args: &[String]) {
    use sk_sim::bake::{bake_site, site_of, Install};
    let data = PathBuf::from(opt(args, "--data").expect("--data DIR"));
    let out = PathBuf::from(opt(args, "--out").expect("--out DIR"));
    let cmp = opt(args, "--compare").map(PathBuf::from);
    std::fs::create_dir_all(&out).unwrap();
    let mut keys: Vec<CellKey> = args.iter().enumerate().filter(|(i, a)| *a == "--cell" && *i + 1 < args.len()).filter_map(|(i, _)| CellKey::parse(&args[i + 1])).collect();
    if let Some(f) = opt(args, "--cells-file") {
        // (r1064) one key per line: a host's 9,700 cells are 240 KB of arguments, and a Windows command line ends at 32 KB
        let text = std::fs::read_to_string(&f).unwrap_or_else(|e| panic!("--cells-file {f}: {e}"));
        for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            keys.push(CellKey::parse(l).unwrap_or_else(|| panic!("--cells-file {f}: {l:?} is not a cell")));
        }
    }
    if let Some(from) = opt(args, "--cells-from") {
        // every cell of a bank (its names), in key order
        keys.extend(Bank::open(Path::new(&from), 1).expect("the bank").keys().copied());
    }
    let t = Instant::now();
    let cache = opt(args, "--cache").map(PathBuf::from);
    let inst = Install::open(&data, cache.as_deref()).expect("the game install");
    eprintln!("opened {} archives, plugins indexed in {:.2}s{}", inst.archives.archive_count(), t.elapsed().as_secs_f32(), peak_rss());
    let mut models = BTreeMap::new();
    let mut done: BTreeSet<CellKey> = BTreeSet::new();
    let (mut same, mut differ, mut absent) = (0, 0, 0);
    for k in keys {
        if done.contains(&k) {
            continue;
        }
        let t = Instant::now();
        let cells = bake_site(&inst, &site_of(&k), &mut models);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        for (ck, cell) in &cells {
            std::fs::write(Bank::path_of(&out, ck), cell.encode()).unwrap();
            done.insert(*ck);
            if let Some(b) = &cmp {
                match std::fs::read(Bank::path_of(b, ck)).ok().and_then(|x| sk_sim::cellbank::CellData::decode(&x).ok()) {
                    Some(r) if r.identity() == cell.identity() => same += 1,
                    Some(r) => {
                        differ += 1;
                        let pm = |c: &sk_sim::cellbank::CellData| (c.placed.len(), c.models.len(), c.doors.len(), c.land.len());
                        let first = r.placed.iter().zip(&cell.placed).position(|(a, b)| a != b);
                        eprintln!("DIFFERENT {} (bank: placed/models/doors/land {:?}, baked {:?}; first differing placed {:?}{})", ck.name(), pm(&r), pm(cell), first, first.map_or(String::new(), |i| format!(": bank {:?} vs baked {:?}", (r.placed[i].form, r.placed[i].on, r.placed[i].model), (cell.placed[i].form, cell.placed[i].on, cell.placed[i].model))));
                    }
                    None => absent += 1,
                }
            }
        }
        eprintln!("{}: site of {} cells in {ms:.0} ms", k.name(), cells.len());
    }
    eprintln!("done{}", peak_rss());
    if cmp.is_some() {
        println!("compared with the bank: {same} identical, {differ} different, {absent} not in it");
    }
}

/// ", peak memory N MB" from /proc (Linux), else nothing.
fn peak_rss() -> String {
    std::fs::read_to_string("/proc/self/status").ok().and_then(|t| t.lines().find(|l| l.starts_with("VmHWM:")).map(|l| l.split_whitespace().nth(1).unwrap_or("0").parse::<f64>().unwrap_or(0.0))).map_or(String::new(), |kb| format!(", peak memory {:.0} MB", kb / 1024.0))
}
