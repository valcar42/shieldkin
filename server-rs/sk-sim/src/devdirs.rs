//! (r922) The developers' data folders under HOME (`~/.cache/sk-allq/...`, `~/sk-allq/...`, `~/skyrimvr/agent/catalog`), which the
//! data finders search after their own variable. `SK_DATA_ONLY=1` (the server sets it for `--data <folder>`) switches that search
//! off: a host's server reads the one folder it was given and nothing else, and a file missing there is missing, not quietly taken
//! from a developer's catalogue (or, on a stranger's machine, quietly absent). (r1064: packages.rs, races.rs and npz.rs ask here too;
//! until then they read HOME themselves and searched on under --data.)

pub const ONLY: &str = "SK_DATA_ONLY";

/// (r922, 12-21) Is the search of the developers' folders off?
pub fn only() -> bool {
    std::env::var(ONLY).is_ok_and(|v| v == "1")
}

/// HOME, for the finders' developer folders. None under `SK_DATA_ONLY=1`, and where HOME is not set (Windows).
pub fn home() -> Option<String> {
    if only() {
        return None;
    }
    std::env::var("HOME").ok()
}
