//! The data fingerprint (mq-run round 410): one startup line naming every extracted game-data file this server reads, with its
//! size and a CRC-32 (zlib's), so a run's log says WHICH data it ran on. The gym runner and the headless proofs hold that line to
//! one checked-in manifest (tools/linux/gym/catalog_manifest.py, catalog_manifest.json). Round 410 found the gym's server reading
//! a world.txt of Oct 24 (no D, NX, NS, FV, RS lines, no npc_ai.txt) while the proofs read the Nov 4 one: "passes headless" did
//! not predict "passes in game". The names are roles, not paths, so the PC's and the Mac's lines compare:
//!   story/<name>  the --story folder's own file (Story::load, runtime.rs)
//!   cell/<name>   the per-build export, resolved as the loaders do (SK_CELL_CACHE, else the story folder, else `find_catalog`)
//!   sim/<name>    what the sim's `find_catalog` gives (NOT the --story folder: SK_CELL_CACHE, ~/.cache/sk-allq, ~/sk-allq, the agent's)
//!   quests, activate-parents   the two files given by path
//! A file that is not there reads `MISSING`. `SK_DATA_FINGERPRINT=0` prints nothing.
use std::path::{Path, PathBuf};

pub const STORY: [&str; 7] = ["bindings.txt", "world.txt", "stages.txt", "dialogue.txt", "npc_ai.txt", "navmesh.bin", "loadorder.txt"];
pub const CELL: [&str; 5] = ["scenes.txt", "load_doors.txt", "line_secs.txt", "startup.txt", "packages.txt"];
pub const SIM: [&str; 7] = ["world.txt", "detection.txt", "loadout.txt", "assault.txt", "races.txt", "anims.txt", "idles.txt"];

/// zlib's CRC-32 (IEEE 802.3, reflected, poly EDB88320): Python's `zlib.crc32` gives the same number.
pub fn crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            c
        })
    });
    crc = !crc;
    for &b in bytes {
        crc = t[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// `<bytes>:<crc32, 8 hex>` of a file, or `MISSING`.
pub fn file_print(p: Option<&Path>) -> String {
    use std::io::Read;
    let Some(mut f) = p.and_then(|p| std::fs::File::open(p).ok()) else { return "MISSING".into() };
    let (mut crc, mut n, mut buf) = (0u32, 0u64, vec![0u8; 1 << 20]);
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(k) => {
                crc = crc32(crc, &buf[..k]);
                n += k as u64;
            }
            Err(_) => return "MISSING".into(),
        }
    }
    format!("{n}:{crc:08x}")
}

/// `<count>f:<total bytes>:<crc32 of the sorted "name:size\n" lines>` of a folder's .pex files (names and sizes, not contents:
/// 13,507 files), or `MISSING`.
pub fn scripts_print(dir: &Path) -> String {
    let Ok(rd) = std::fs::read_dir(dir) else { return "MISSING".into() };
    let mut v: Vec<(Vec<u8>, u64)> = rd
        .flatten()
        .filter_map(|e| {
            // (r908) a name's bytes as the file system has them; off unix (the Windows build) as UTF-8: the game's scripts are ASCII names
            #[cfg(unix)]
            let name = std::os::unix::ffi::OsStrExt::as_bytes(e.file_name().as_os_str()).to_vec();
            #[cfg(not(unix))]
            let name = e.file_name().to_string_lossy().into_owned().into_bytes();
            (name.ends_with(b".pex") && !name.starts_with(b"._")).then(|| (name, std::fs::metadata(e.path()).map(|m| m.len()).unwrap_or(0)))
        })
        .collect();
    v.sort();
    let (mut crc, mut total) = (0u32, 0u64);
    for (name, size) in &v {
        crc = crc32(crc, name);
        crc = crc32(crc, format!(":{size}\n").as_bytes());
        total += size;
    }
    format!("{}f:{total}:{crc:08x}", v.len())
}

/// The fingerprint line. `cell_cache`: SK_CELL_CACHE; `find`: the sim's catalogue search (simhost `find_catalog`).
pub fn line(story: &Path, quests: &str, activate_parents: &str, cell_cache: Option<&Path>, find: &dyn Fn(&str) -> Option<PathBuf>) -> String {
    let mut seen: std::collections::BTreeMap<PathBuf, String> = Default::default();
    let mut print = |p: Option<PathBuf>| -> String {
        let Some(p) = p else { return "MISSING".into() };
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        seen.entry(key).or_insert_with(|| file_print(Some(&p))).clone()
    };
    let there = |p: PathBuf| Some(p).filter(|p| p.exists());
    let per_build = |n: &str| cell_cache.and_then(|d| there(d.join(n)));
    let mut out = vec!["data: fingerprint v1".to_string()];
    for n in STORY {
        out.push(format!("story/{n}={}", print(Some(story.join(n)))));
    }
    out.push(format!("story/scripts={}", scripts_print(&story.join("scripts"))));
    for n in CELL {
        // (story.rs `Story::load` and main.rs's packages.txt readers: the per-build export first, the story folder, the search)
        let p = match n {
            "line_secs.txt" | "startup.txt" => per_build(n).or_else(|| find(n)),
            "packages.txt" => there(story.join(n)).or_else(|| find(n)),
            _ => per_build(n).or_else(|| there(story.join(n))).or_else(|| find(n)),
        };
        out.push(format!("cell/{n}={}", print(p)));
    }
    for n in SIM {
        out.push(format!("sim/{n}={}", print(find(n))));
    }
    out.push(format!("quests={}", print((!quests.is_empty()).then(|| quests.into()))));
    out.push(format!("activate-parents={}", print((!activate_parents.is_empty()).then(|| activate_parents.into()))));
    out.join(" ")
}

/// `SK_DATA_FINGERPRINT=0`: no line.
pub fn on() -> bool {
    std::env::var("SK_DATA_FINGERPRINT").map_or(true, |v| v != "0")
}

/// (r684; r721: always, SK_FAST_START's path) the line made on a thread from the first line of `main` (its CRCs read every extracted
/// file, ~250 MB: 9.5 % of a start's main thread on the Mac), and taken where the line is printed, so the log's order is the same.
pub struct Pending(Option<std::thread::JoinHandle<String>>);

impl Pending {
    pub fn start(story: PathBuf, quests: String, activate_parents: String, cell_cache: Option<PathBuf>, find: fn(&str) -> Option<PathBuf>) -> Pending {
        Pending(Some(std::thread::spawn(move || line(&story, &quests, &activate_parents, cell_cache.as_deref(), &find))))
    }

    /// The line (None: the thread failed; the caller makes it where it is)
    pub fn take(mut self) -> Option<String> {
        self.0.take().and_then(|h| h.join().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (r684) The line made on the thread is the line made in place, byte for byte.
    #[test]
    fn the_pending_line_is_the_line() {
        let d = std::env::temp_dir().join(format!("sk-datafp-pending-{}", std::process::id()));
        let (story, cell) = (d.join("story"), d.join("cell"));
        for p in [&story, &cell] {
            std::fs::create_dir_all(p.join("scripts")).unwrap();
        }
        std::fs::write(story.join("world.txt"), "123456789").unwrap();
        std::fs::write(cell.join("scenes.txt"), "newer").unwrap();
        std::fs::write(story.join("scripts").join("a.pex"), "pex").unwrap();
        std::fs::write(d.join("quests.txt"), "Q 1").unwrap();
        fn find(n: &str) -> Option<PathBuf> {
            Some(std::env::temp_dir().join(format!("sk-datafp-pending-{}", std::process::id())).join("story").join(n)).filter(|p| p.exists())
        }
        let q = d.join("quests.txt").to_string_lossy().into_owned();
        let here = line(&story, &q, "", Some(&cell), &find);
        let there = Pending::start(story.clone(), q.clone(), String::new(), Some(cell.clone()), find).take();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(there.as_deref(), Some(here.as_str()));
    }

    #[test]
    fn crc32_is_zlibs() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926); // the standard check value
        assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xCBF4_3926);
    }

    /// The startup line names every file by role with its size and CRC, says MISSING for one that is not there, takes a per-build
    /// file from the cell cache before the story folder, and the sim's files from the search, not from the story folder.
    #[test]
    fn the_startup_line_fingerprints_every_data_file() {
        let d = std::env::temp_dir().join(format!("sk-datafp-{}", std::process::id()));
        let (story, cell, other) = (d.join("story"), d.join("cell"), d.join("other"));
        for p in [&story, &cell, &other] {
            std::fs::create_dir_all(p.join("scripts")).unwrap();
        }
        std::fs::write(story.join("world.txt"), "123456789").unwrap();
        std::fs::write(story.join("scenes.txt"), "old").unwrap();
        std::fs::write(cell.join("scenes.txt"), "newer").unwrap();
        std::fs::write(other.join("world.txt"), "another world").unwrap();
        std::fs::write(story.join("scripts/b.pex"), "xx").unwrap();
        std::fs::write(story.join("scripts/a.pex"), "y").unwrap();
        std::fs::write(story.join("scripts/._a.pex"), "junk").unwrap();
        std::fs::write(d.join("q.txt"), "q").unwrap();
        let find = |n: &str| Some(other.join(n)).filter(|p| p.exists());
        let l = line(&story, d.join("q.txt").to_str().unwrap(), "", Some(&cell), &find);
        std::fs::remove_dir_all(&d).unwrap();
        assert!(l.starts_with("data: fingerprint v1 story/bindings.txt=MISSING story/world.txt=9:cbf43926 "), "{l}");
        assert!(l.contains(" story/npc_ai.txt=MISSING "), "{l}");
        assert!(l.contains(&format!(" story/scripts=2f:3:{:08x} ", crc32(0, b"a.pex:1\nb.pex:2\n"))), "{l}");
        assert!(l.contains(&format!(" cell/scenes.txt=5:{:08x} ", crc32(0, b"newer"))), "{l}");
        assert!(l.contains(&format!(" sim/world.txt=13:{:08x} ", crc32(0, b"another world"))), "{l}");
        assert!(l.contains(&format!(" quests=1:{:08x} ", crc32(0, b"q"))) && l.ends_with(" activate-parents=MISSING"), "{l}");
        assert!(!l.contains('\n'));
    }
}
