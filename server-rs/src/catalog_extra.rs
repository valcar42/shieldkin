//! The catalogue's add-on folder (r603; the python side is tools/linux/catalog_extra.py, the same rule).
//!
//! The shared catalogue has per-cell files (`i-<cell>-…`, `x-<world>-<x0>_<y0>_<x1>_<y1>-…`: refs.json, doors.json, col.npz,
//! attack.json) only for the cells a training checkpoint stood in. The add-on is the fixed sibling folder `catalog-extra` beside the
//! catalogue in use (tools/linux/gym/catalog_extra_build.sh builds it with the project's own extractor), never a path from the
//! environment. The switch `SK_CATALOG_EXTRA=1` (0/1 only; default 0): off, nothing reads the add-on; on, a per-cell file the
//! catalogue lacks is taken from it and the catalogue's own file always wins (add-only by construction).
use std::path::{Path, PathBuf};

pub const ENV: &str = "SK_CATALOG_EXTRA";
pub const NAME: &str = "catalog-extra";

/// The switch: "1" on; "0", unset or empty off; anything else is refused (said once on stderr) and counts as off.
pub fn enabled() -> bool {
    match std::env::var(ENV).as_deref().map(str::trim) {
        Ok("1") => true,
        Ok("0") | Ok("") | Err(_) => false,
        Ok(v) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| eprintln!("{ENV} must be 0 or 1, not {v:?}: the catalogue's add-on stays off"));
            false
        }
    }
}

/// The add-on folder of a catalogue: its sibling `catalog-extra` (whether or not it exists).
pub fn extra_dir(cat: &Path) -> PathBuf {
    let cat = if cat.file_name().is_none() { cat.parent().unwrap_or(cat) } else { cat };
    cat.parent().unwrap_or(Path::new("")).join(NAME)
}

/// The folders to read per-cell files from, in order: the catalogue, then (when `on` and it exists) its add-on.
pub fn dirs_with(cat: &Path, on: bool) -> Vec<PathBuf> {
    let x = extra_dir(cat);
    if on && x.is_dir() {
        vec![cat.to_path_buf(), x]
    } else {
        vec![cat.to_path_buf()]
    }
}

/// The file `name` of the catalogue, or (when `on`) the add-on's when the catalogue has none; else the catalogue's path (absent).
pub fn file_with(cat: &Path, name: &str, on: bool) -> PathBuf {
    let p = cat.join(name);
    if p.exists() {
        return p;
    }
    dirs_with(cat, on).into_iter().skip(1).map(|d| d.join(name)).find(|q| q.exists()).unwrap_or(p)
}

/// (name, full path) of the catalogue's files, plus (when `on`) the add-on's whose name the catalogue lacks; sorted by name.
pub fn list_with(cat: &Path, on: bool) -> Vec<(String, PathBuf)> {
    let mut out: std::collections::BTreeMap<String, PathBuf> = std::collections::BTreeMap::new();
    for d in dirs_with(cat, on) {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            out.entry(e.file_name().to_string_lossy().into_owned()).or_insert_with(|| e.path());
        }
    }
    out.into_iter().collect()
}

pub fn dirs(cat: &Path) -> Vec<PathBuf> {
    dirs_with(cat, enabled())
}

pub fn file(cat: &Path, name: &str) -> PathBuf {
    file_with(cat, name, enabled())
}

pub fn list(cat: &Path) -> Vec<(String, PathBuf)> {
    list_with(cat, enabled())
}
