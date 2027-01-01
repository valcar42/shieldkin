//! Game data extraction for the server (PLAN 6.36): what the quest catalogue, the Papyrus runtime and
//! the world model need, read from the operator's own copy of the game. Bethesda's data is never
//! shipped; each server extracts it locally. A port of tools/re (Python), which stays the reference:
//! the outputs are checked byte for byte against it (`shieldkin-gamedata` + tools/re/parity.sh).

pub mod bsa;
pub mod catalog;
pub mod esm;
pub mod navmesh;
pub mod pyfmt;
pub mod world;

/// The masters the game loads implicitly, in order (SkyrimVR.esm only exists in the VR build; it
/// overrides quests such as MQ101). plugins.txt never lists these.
pub const DEFAULT_PLUGINS: [&str; 6] = ["Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm", "SkyrimVR.esm"];

/// Header flags of a plugin file (TES4 record): 0x1 master, 0x200 light (ESL).
fn header_flags(path: &Path) -> u32 {
    let mut b = [0u8; 12];
    match std::fs::File::open(path).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)) {
        Ok(()) if &b[..4] == b"TES4" => u32::from_le_bytes(b[8..12].try_into().unwrap()),
        _ => 0,
    }
}

/// The game's load order: the implicit masters, then the plugins enabled in plugins.txt ("*Name.esp";
/// a file without any "*" lists only enabled plugins), keeping only files that exist (a missing master
/// must not shift later plugins' form ids), masters before regular plugins (as the engine loads them).
/// Light plugins (ESL) use a different form-id scheme the extractors don't handle yet: skipped, with a
/// warning. Returns (order, warnings).
pub fn load_order(data: &Path, plugins_txt: Option<&Path>) -> Result<(Vec<String>, Vec<String>), String> {
    let mut names: Vec<String> = DEFAULT_PLUGINS.iter().map(|s| s.to_string()).collect();
    if let Some(txt) = plugins_txt {
        let text = std::fs::read_to_string(txt).map_err(|e| format!("{}: {e}", txt.display()))?;
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        let starred = lines.iter().any(|l| l.starts_with('*'));
        for l in lines {
            let enabled = !starred || l.starts_with('*');
            let name = l.trim_start_matches('*').to_string();
            if enabled && !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                names.push(name);
            }
        }
    }
    let (mut masters, mut others, mut warnings) = (Vec::new(), Vec::new(), Vec::new());
    for name in names {
        let path = data.join(&name);
        if !path.exists() {
            if !DEFAULT_PLUGINS.contains(&name.as_str()) {
                warnings.push(format!("{name}: enabled in plugins.txt but not in the Data folder; skipped"));
            }
            continue;
        }
        let flags = header_flags(&path);
        let ext = Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "esl" || flags & 0x200 != 0 {
            warnings.push(format!("{name}: light plugin (ESL) not supported by the extractors yet; skipped"));
        } else if ext == "esm" || flags & 0x1 != 0 {
            masters.push(name);
        } else {
            others.push(name);
        }
    }
    masters.extend(others);
    Ok((masters, warnings))
}

use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

/// Bumped whenever an extractor's output changes, so old caches are rebuilt.
const FORMAT: u32 = 7; // 2: navmesh.bin; 3: stages.txt; 4: loadorder.txt; 5: condition variable names; 6: start-up stages (stages.txt U lines); 7: activate parents (world.txt XA lines)

/// Extracts every compiled script (.pex) from the game's archives into `out/scripts/`. Archives are
/// read in name order, so a script in several archives always comes from the same one: the last
/// ("Skyrim_VR - Main.bsa" after "Skyrim - Misc.bsa", the VR build's own versions win).
pub fn extract_scripts(data: &Path, out: &Path) -> Result<usize, String> {
    extract_files(data, ".pex", out)
}

/// Every file whose name ends with `suffix` from the game's archives into `out/` (same rules as scripts).
pub fn extract_files(data: &Path, suffix: &str, out: &Path) -> Result<usize, String> {
    let mut archives: Vec<PathBuf> = std::fs::read_dir(data)
        .map_err(|e| format!("{}: {e}", data.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("bsa")))
        .collect();
    archives.sort();
    let mut n = 0;
    for path in archives {
        let archive = bsa::Bsa::open(&path)?;
        for (name, bytes) in archive.files_with_suffix(suffix) {
            let dst = out.join(name.replace('\\', "/"));
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&dst, bytes.map_err(|e| format!("{}: {name}: {e}", path.display()))?).map_err(|e| e.to_string())?;
            n += 1;
        }
    }
    Ok(n)
}

/// The cache key: the extractor format plus every input file's name, size and modification time
/// (FNV-1a), so a game update or a changed load order rebuilds the cache and nothing else does.
fn cache_key(data: &Path, order: &[String]) -> String {
    let mut inputs: Vec<PathBuf> = order.iter().map(|p| data.join(p)).collect();
    if let Ok(dir) = std::fs::read_dir(data) {
        let mut archives: Vec<PathBuf> =
            dir.flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("bsa"))).collect();
        archives.sort();
        inputs.extend(archives);
    }
    let mut h: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
        }
    };
    feed(&FORMAT.to_le_bytes());
    for p in inputs {
        feed(p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().as_bytes());
        if let Ok(m) = std::fs::metadata(&p) {
            feed(&m.len().to_le_bytes());
            let t = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            feed(&t.to_le_bytes());
        }
    }
    format!("{h:016x}")
}

/// What `prepare` produced: the cache folder (quests.txt, bindings.txt, world.txt, navmesh.bin, scripts/).
pub struct Prepared {
    pub dir: PathBuf,
    pub extracted: bool, // false: reused from the cache
    pub seconds: f64,
    pub summary: String,
}

impl Prepared {
    pub fn quests(&self) -> PathBuf {
        self.dir.join("quests.txt")
    }
}

/// Makes sure the server's game data for this game install and load order is in the cache, extracting
/// it on first use (the cache is complete or absent: it's written to a temporary folder, then renamed).
pub fn prepare(data: &Path, order: &[String], cache_root: &Path) -> Result<Prepared, String> {
    if !data.join(order.first().map_or("Skyrim.esm", |s| s.as_str())).exists() {
        return Err(format!("{}: no {} here (point --game at the game's Data folder)", data.display(), order.first().map_or("Skyrim.esm", |s| s)));
    }
    let dir = cache_root.join(cache_key(data, order));
    if dir.join("complete").exists() {
        let summary = std::fs::read_to_string(dir.join("complete")).unwrap_or_default().trim().to_string();
        return Ok(Prepared { dir, extracted: false, seconds: 0.0, summary });
    }
    let started = Instant::now();
    let tmp = cache_root.join(format!(".partial-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let write = |name: &str, text: &str| std::fs::write(tmp.join(name), text).map_err(|e| format!("{name}: {e}"));
    let catalog = catalog::Catalog::extract(data, order)?;
    write("quests.txt", &catalog.server_text())?;
    write("bindings.txt", &catalog.bindings_text())?;
    write("stages.txt", &catalog.stages_text())?;
    let world = world::World::extract(data, order)?;
    write("world.txt", &world.text())?;
    let meshes = navmesh::extract(data, order)?;
    std::fs::write(tmp.join("navmesh.bin"), navmesh::write(&meshes)).map_err(|e| format!("navmesh.bin: {e}"))?;
    let scripts = extract_scripts(data, &tmp)?;
    let summary = format!("{}; {}; {} navmeshes; {scripts} scripts", catalog.summary(), world.summary(), meshes.len());
    write("loadorder.txt", &(order.join("\n") + "\n"))?; // form ids' high byte = the index here (games map by name)
    write("complete", &summary)?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&tmp, &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(Prepared { dir, extracted: true, seconds: started.elapsed().as_secs_f64(), summary })
}
