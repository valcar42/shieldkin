//! (r922) The one data layout a host's server runs on, and the check that refuses to start on an incomplete one.
//!
//! The layout is the folder `tools/install/prepare_data.py` makes, given whole as `--data <folder>`:
//!   catalog/   every text file (world.txt, bindings.txt, quests.txt, activate_parents.txt, ...), each prepared interior's
//!              `i-<cell>-refs.json` and `-doors.json`, and `regions.txt`
//!   nav/       all.sknav, riverwood.sknav
//!   bank2/     one `.skc` per cell (walls, floors, terrain)
//!   meshes/    the furniture's models (each seat's and bed's markers)
//! `layout` names each reader's own variable for it; with `--data` the server sets them and `SK_DATA_ONLY=1` (sk-sim devdirs.rs), so
//! no developer folder is searched.
//!
//! The fault this closes (r917, r919): an interior's region reads `i-<cell>-refs.json` from the folder world.txt is in, and its
//! furniture's markers from the models. With neither, the server started and said nothing, and every interior ran no residents and
//! no seats. `regions.txt` (written by prepare_data.py's collision step) lists what the regions need; `check` refuses a start
//! with any of it missing, each file by name.
use std::path::{Path, PathBuf};

pub const REGIONS: &str = "regions.txt";
/// (r922, 12-21) `SK_DATA_CHECK=0`: start anyway (the missing regions run nobody; said at start). Anything else: the check is on.
pub const SWITCH: &str = "SK_DATA_CHECK";

pub fn on() -> bool {
    std::env::var(SWITCH).map_or(true, |v| v != "0")
}

/// The readers' variables for a `--data` folder.
pub fn layout(root: &Path) -> Vec<(&'static str, PathBuf)> {
    let cat = root.join("catalog");
    vec![
        ("SK_CELL_CACHE", cat.clone()),
        ("SK_ACTIVATE_PARENTS", cat.join("activate_parents.txt")),
        ("SK_NAV_CACHE", root.join("nav")),
        ("SK_BANK", root.join("bank2")),
        ("SK_MESH_DIR", root.join("meshes")),
    ]
}

/// (r1064) A developer's variables that name data outside the layout: a `--data` server drops them, so that one left in the
/// environment is not read either (story.rs `load_placed_doors`: SK_CATALOG; interiors.rs, schedule.rs: SK_PATROL_IDLE).
pub const DROPPED: [&str; 2] = ["SK_CATALOG", "SK_PATROL_IDLE"];

/// (r1064) Every file of the layout the server opens by name, and what it is to a host. world.txt and regions.txt's own files are
/// `verdict`'s. Four of them (furn_mnam.txt, starts_dead.txt, the two .sknav) are outside the start-up fingerprint: a server without
/// one said nothing.
pub const FILES: [(&str, &str); 26] = [
    ("catalog/bindings.txt", "the scripts bound to every quest and object"),
    ("catalog/stages.txt", "the quests' stages"),
    ("catalog/dialogue.txt", "every conversation"),
    ("catalog/npc_ai.txt", "how each character fights"),
    ("catalog/navmesh.bin", "where characters can walk, for the story"),
    ("catalog/loadorder.txt", "the game's plugins"),
    ("catalog/scripts", "the game's compiled scripts"),
    ("catalog/scenes.txt", "the scripted scenes"),
    ("catalog/load_doors.txt", "the doors between places"),
    ("catalog/line_secs.txt", "how long each spoken line lasts"),
    ("catalog/startup.txt", "each quest's start-up stages"),
    ("catalog/packages.txt", "what every character does and when"),
    ("catalog/detection.txt", "what sneaking and detection read"),
    ("catalog/loadout.txt", "what each character carries"),
    ("catalog/assault.txt", "who is hostile to whom"),
    ("catalog/races.txt", "each race's body"),
    ("catalog/anims.txt", "how long each animation lasts"),
    ("catalog/idles.txt", "the idle animations"),
    ("catalog/quests.txt", "the quest list"),
    ("catalog/activate_parents.txt", "which objects switch others"),
    ("catalog/furn_mnam.txt", "which seats and beds each piece of furniture offers"),
    ("catalog/starts_dead.txt", "which characters start the game dead"),
    ("nav/all.sknav", "where characters can walk, in the whole game"),
    ("nav/riverwood.sknav", "where characters can walk, in Riverwood"),
    ("bank2", "every cell's walls and floor"),
    ("meshes", "the furniture's models"),
];

/// (r1064) What a `--data` folder lacks of `FILES`, one line each: absent, or empty (a file of no bytes, a folder with nothing in it).
pub fn missing_files(root: &Path) -> Vec<String> {
    let there = |p: &Path| match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_some()),
        Ok(m) => m.len() > 0,
        Err(_) => false,
    };
    FILES.iter().map(|(f, what)| (f.split('/').fold(root.to_path_buf(), |p, w| p.join(w)), what)).filter(|(p, _)| !there(p)).map(|(p, what)| format!("{}: {what}", p.display())).collect()
}

/// (r1064) The start's verdict for a `--data` folder: the folder itself, then every file of `FILES`, then the regions' files (`verdict`).
/// Everything missing is named in one refusal.
pub fn data_verdict(root: &Path, bank: Option<&Path>, meshes: &[PathBuf]) -> Result<String, String> {
    if !root.is_dir() {
        return Err(format!("REFUSING TO START: --data {}: there is no such folder. Give the folder prepare_data.py made.", root.display()));
    }
    let cat = root.join("catalog");
    let regions = verdict(cat.join("world.txt").is_file().then_some(cat.as_path()), Some(root), bank, meshes);
    let gone = missing_files(root);
    if gone.is_empty() {
        return regions.map(|l| format!("{l}; every other file of {} is there too", root.display()));
    }
    let mut s = format!("REFUSING TO START: {} is not complete: {} of the files the server reads are not there\n", root.display(), gone.len());
    for l in &gone {
        s.push_str(&format!("  missing: {l}\n"));
    }
    s.push_str(&regions.err().map_or_else(again, |e| e.trim_start_matches("REFUSING TO START: ").to_string()));
    Err(s)
}

/// What to do about it, the last lines of every refusal.
fn again() -> String {
    let python = if cfg!(windows) { "python" } else { "python3" };
    format!("Make the data again: {python} tools/install/prepare_data.py <Skyrim VR folder> <new folder> --server <shieldkin-server> --skcells <skcells>\n\
             and start the server with --data <that folder>. (SK_DATA_CHECK=0 starts anyway: the regions named above then run no resident and no seat.)")
}

#[derive(Debug, Default, PartialEq)]
pub struct Checked {
    pub interiors: usize,
    pub bank_cells: usize,
    pub models: usize,
    /// (r1176) the interiors the list has no bank cell for: no walls there on this server
    pub no_walls: Vec<String>,
}

/// The files `catalog`/regions.txt lists, each looked for: `I <cell>` an interior's `i-<cell>-refs.json` beside it, `B <file>` a
/// cell of the bank, `M <path>` a furniture model under one of `meshes`. Ok(None): the folder has no regions.txt (the developers'
/// catalogue: nothing to check against). Err: what is missing, one line each, with what the server loses without it.
pub fn check(catalog: &Path, bank: Option<&Path>, meshes: &[PathBuf]) -> Result<Option<Checked>, Vec<String>> {
    let Ok(text) = std::fs::read_to_string(catalog.join(REGIONS)) else { return Ok(None) };
    let (mut n, mut missing, mut no_bank) = (Checked::default(), Vec::new(), false);
    let mut no_walls = std::collections::BTreeSet::new(); // (r1176: the I lines come first)
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (kind, rest) = line.split_once(' ').map_or((line, ""), |(k, r)| (k, r.trim()));
        match kind {
            "I" => {
                n.interiors += 1;
                let p = catalog.join(format!("i-{rest}-refs.json"));
                if std::fs::metadata(&p).map_or(true, |m| m.len() == 0) {
                    missing.push(format!("{}: who is placed in interior {rest} and where (without it the region runs no resident)", p.display()));
                }
                // (r1176) and its doors, which the same step writes: without them a story door there is not the server's
                let d = catalog.join(format!("i-{rest}-doors.json"));
                if std::fs::metadata(&d).map_or(true, |m| m.len() == 0) {
                    missing.push(format!("{}: the doors of interior {rest} and their locks", d.display()));
                }
                no_walls.insert(rest.to_string());
            }
            "B" => {
                n.bank_cells += 1;
                no_walls.remove(rest.trim_start_matches("i-").trim_end_matches(".skc"));
                match bank {
                    Some(b) if b.join(rest).is_file() => {}
                    Some(b) => missing.push(format!("{}: the cell's walls and floor", b.join(rest).display())),
                    None if !no_bank => {
                        no_bank = true;
                        missing.push("the cell bank (the bank2 folder; SK_BANK): every cell's walls, floors and line of sight".into());
                    }
                    None => {}
                }
            }
            "M" => {
                n.models += 1;
                if !meshes.iter().any(|d| d.join(rest).is_file()) {
                    let at = meshes.first().map_or("no meshes folder is named (SK_MESH_DIR)".to_string(), |d| d.join(rest).display().to_string());
                    missing.push(format!("{at}: a furniture model, its seats' and beds' markers (without it no one sits or sleeps on it)"));
                }
            }
            _ => missing.push(format!("{}: a line this server does not know: {line:?}", catalog.join(REGIONS).display())),
        }
    }
    if n == Checked::default() && missing.is_empty() {
        missing.push(format!("{}: it lists no region", catalog.join(REGIONS).display()));
    }
    n.no_walls = no_walls.into_iter().collect();
    if missing.is_empty() { Ok(Some(n)) } else { Err(missing) }
}

/// The start's verdict. `catalog`: the folder world.txt was found in (None: not found anywhere). `data`: the `--data` folder, if
/// one was given. Ok: the line to print. Err: the refusal, whole (the caller prints it and exits).
pub fn verdict(catalog: Option<&Path>, data: Option<&Path>, bank: Option<&Path>, meshes: &[PathBuf]) -> Result<String, String> {
    let refuse = |what: String, lines: &[String]| {
        let mut s = format!("REFUSING TO START: the game data is incomplete: {what}\n");
        for l in lines {
            s.push_str(&format!("  missing: {l}\n"));
        }
        s.push_str(&again());
        s
    };
    let Some(cat) = catalog else {
        return match data {
            Some(d) => Err(refuse(format!("no world.txt in {}", d.join("catalog").display()), &[])),
            None => Ok("data check: no world.txt found: no region data to check".into()),
        };
    };
    match check(cat, bank, meshes) {
        Ok(Some(n)) => Ok(format!("data check: {} interiors' references, {} bank cells and {} furniture models of {} are all there{}", n.interiors, n.bank_cells, n.models, cat.join(REGIONS).display(), if n.no_walls.is_empty() { String::new() } else { format!(" (NO WALLS in {}: the data step found no collision for them)", n.no_walls.join(", ")) })),
        Ok(None) if data.is_some() => Err(refuse(format!("{} has no {REGIONS} (prepare_data.py --skcells writes it: the list of what the interior regions need)", cat.display()), &[])),
        Ok(None) => Ok(format!("data check: {} has no {REGIONS}: the interior regions' files are NOT checked (the developers' catalogue; a host's data comes with one)", cat.display())),
        Err(m) => Err(refuse(format!("{} of the files {} lists are not there", m.len(), cat.join(REGIONS).display()), &m)),
    }
}
