//! The races the sim's actors are (tools/re/race_export.py writes `races.txt` into the data catalog from the game's own
//! plugins): each race's skeleton, base mass (the Mass actor value's base, which the death push divides by) and flags
//! (immobile, no knock-downs), and each NPC base's race. An actor's race is sim state (`State::races`); this table is
//! world data, loaded once per process and part of the world's identity (phys.rs), like the skeletons it names.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct RaceInfo {
    pub edid: String,
    pub mass: f32,
    pub flags: u32,
    /// the skeleton model, lower case with forward slashes ("actors/character/character assets/skeleton.nif")
    pub skel: String,
}

#[derive(Clone, Debug, Default)]
pub struct Races {
    pub races: BTreeMap<u32, RaceInfo>,
    /// NPC base -> race
    pub npcs: BTreeMap<u32, u32>,
    /// xxh3 over the race lines (0 = no table)
    pub digest: u64,
}

/// The data catalog's directories (SK_CELL_CACHE, the training sim's catalog under HOME, the same under Proton's
/// WINEHOMEDIR for the plugin).
pub fn catalog_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("SK_CELL_CACHE") {
        dirs.push(d.into());
    }
    let mut homes: Vec<String> = crate::devdirs::home().into_iter().collect();
    if let Some(w) = std::env::var("WINEHOMEDIR").ok().filter(|_| !crate::devdirs::only()) {
        homes.push(w.trim_start_matches("\\??\\").to_string());
    }
    for h in homes {
        dirs.push(Path::new(&h).join(".cache/sk-allq/catalog"));
        dirs.push(Path::new(&h).join("sk-allq/catalog"));
    }
    dirs
}

impl Races {
    pub fn parse(text: &str) -> Races {
        let mut r = Races::default();
        let mut h = Vec::new();
        for line in text.lines() {
            let w: Vec<&str> = line.split(' ').collect();
            match w.first() {
                Some(&"R") if w.len() >= 6 => {
                    let Ok(form) = u32::from_str_radix(w[1], 16) else { continue };
                    let field = |k: &str| w.iter().find_map(|x| x.strip_prefix(k));
                    // the skeleton path has spaces: everything after "skel="
                    let skel = line.split_once(" skel=").map_or("-", |x| x.1).to_string();
                    let info = RaceInfo {
                        edid: w[2].to_string(),
                        mass: field("mass=").and_then(|v| v.parse().ok()).unwrap_or(1.0),
                        flags: field("flags=").and_then(|v| u32::from_str_radix(v, 16).ok()).unwrap_or(0),
                        skel: if skel == "-" { String::new() } else { skel },
                    };
                    h.extend_from_slice(line.as_bytes());
                    r.races.insert(form, info);
                }
                Some(&"N") if w.len() >= 3 => {
                    if let (Ok(n), Ok(race)) = (u32::from_str_radix(w[1], 16), u32::from_str_radix(w[2], 16)) {
                        r.npcs.insert(n, race);
                    }
                }
                _ => {}
            }
        }
        r.digest = if h.is_empty() { 0 } else { xxhash_rust::xxh3::xxh3_64(&h) };
        r
    }

    /// races.txt from this machine's catalog, once (an empty table where there is none).
    pub fn installed() -> std::sync::Arc<Races> {
        static R: std::sync::OnceLock<std::sync::Arc<Races>> = std::sync::OnceLock::new();
        R.get_or_init(|| {
            let text = catalog_dirs().into_iter().find_map(|d| std::fs::read_to_string(d.join("races.txt")).ok());
            std::sync::Arc::new(text.map(|t| Races::parse(&t)).unwrap_or_default())
        })
        .clone()
    }

    pub fn get(&self, race: u32) -> Option<&RaceInfo> {
        self.races.get(&race)
    }
}

/// Clip lengths from the game's HKX (tools/re/anim_export.py writes `anims.txt`): what the sim needs of the behaviour
/// graph's clips, by path. Part of the world's identity like the race table.
#[derive(Clone, Debug, Default)]
pub struct Anims {
    pub clips: BTreeMap<String, f32>,
    pub digest: u64,
}

impl Anims {
    pub fn parse(text: &str) -> Anims {
        let mut a = Anims::default();
        let mut h = Vec::new();
        for line in text.lines() {
            let Some(rest) = line.strip_prefix("A ") else { continue };
            let Some((path, tail)) = rest.split_once(" duration=") else { continue };
            let Some(d) = tail.split_whitespace().next().and_then(|v| v.parse::<f32>().ok()) else { continue };
            h.extend_from_slice(line.as_bytes());
            a.clips.insert(path.to_string(), d);
        }
        a.digest = if h.is_empty() { 0 } else { xxhash_rust::xxh3::xxh3_64(&h) };
        a
    }

    /// anims.txt from this machine's catalog, once (empty where there is none).
    pub fn installed() -> std::sync::Arc<Anims> {
        static A: std::sync::OnceLock<std::sync::Arc<Anims>> = std::sync::OnceLock::new();
        A.get_or_init(|| {
            let text = catalog_dirs().into_iter().find_map(|d| std::fs::read_to_string(d.join("anims.txt")).ok());
            std::sync::Arc::new(text.map(|t| Anims::parse(&t)).unwrap_or_default())
        })
        .clone()
    }

    /// The get-up clip's length for a skeleton (its actor folder's animations) lying on its back or its front. The clip
    /// is found by its name ("back" / "faceup" / "getupb" for the back, "front" / "facedown" / "getupf" for the front,
    /// else the folder's single get-up); the behaviour graph that picks it is not parsed. None where none is known.
    pub fn getup_secs(&self, skel_path: &str, on_back: bool) -> Option<f32> {
        let dir = skel_path.split("/character assets").next()?;
        let prefix = format!("meshes/{dir}/animations/");
        let clips: Vec<(&str, f32)> = self.clips.iter().filter_map(|(p, d)| p.strip_prefix(&prefix).map(|n| (n, *d))).filter(|(n, _)| n.contains("getup") && !n.contains("bleedout") && !n.contains("swim") && !n.contains("idle") && !n.contains("ambush")).collect();
        let back = |n: &str| n.contains("back") || n.contains("faceup") || n.ends_with("getupb.hkx");
        let front = |n: &str| n.contains("front") || n.contains("facedown") || n.contains("face.") || n.ends_with("getupf.hkx");
        let pick = clips.iter().find(|(n, _)| if on_back { back(n) } else { front(n) }).or_else(|| clips.first());
        pick.map(|(_, d)| *d)
    }
}
