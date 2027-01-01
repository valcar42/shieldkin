//! The real-data tests' inputs (the catalogue SK_CATALOG, the gym's story-data SK_CELL_CACHE, the enable parents SK_ACTIVATE_PARENTS,
//! the meshes SK_MESH_DIR, the navmesh SK_NAVMESH): a test that cannot find one says "not checked" and passes, which a proof run must
//! not take for a pass. `SK_REQUIRE_INPUTS=1` turns every such "not checked" into a failure that names each variable and its path
//! (mq-run round 343). Without the switch nothing changes: the line is printed and the test goes on to return. Test support only: the
//! server never calls it.

/// Whether a missing input fails the test (`SK_REQUIRE_INPUTS` set to anything but empty or `0`).
pub fn required() -> bool {
    std::env::var("SK_REQUIRE_INPUTS").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// The `SK_*` variables a message names, in order, once each.
fn vars_named(why: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in why.split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')) {
        if w.starts_with("SK_") && w.len() > 3 && !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// One variable as this process has it: unset, or its path and whether that path is there.
fn state_of(var: &str) -> String {
    match std::env::var(var) {
        Err(_) => format!("{var} is unset"),
        Ok(p) if std::path::Path::new(&p).exists() => format!("{var}={p} (exists)"),
        Ok(p) => format!("{var}={p} (no such path)"),
    }
}

/// What `not_checked` fails with under SK_REQUIRE_INPUTS: the reason, then each variable the reason names with its path.
pub fn failure(why: &str) -> String {
    let states: Vec<String> = vars_named(why).iter().map(|v| state_of(v)).collect();
    format!("SK_REQUIRE_INPUTS: a missing input, not checked: {why} [{}]", if states.is_empty() { "no variable named".to_string() } else { states.join("; ") })
}

/// A test's "this machine lacks the input" exit: prints `not checked: <why>` (tools/test/cargo_all.sh counts the lines) and returns
/// for the test to return, or with SK_REQUIRE_INPUTS panics with `failure(why)`. Name the variables (`SK_...`) in `why`.
#[track_caller]
pub fn not_checked(why: &str) {
    if required() {
        panic!("{}", failure(why));
    }
    println!("not checked: {why}");
}

/// Whether the caller said a missing input may be skipped: `SK_ALLOW_MISSING_INPUTS=1`, and SK_REQUIRE_INPUTS (a proof run) is not set.
pub fn missing_allowed() -> bool {
    allows(std::env::var("SK_ALLOW_MISSING_INPUTS").ok().as_deref(), required())
}

fn allows(allow: Option<&str>, required: bool) -> bool {
    allow == Some("1") && !required
}

/// What `must_have` fails with: the missing input, each variable's state, and the command that sets them.
pub fn missing(why: &str) -> String {
    let states: Vec<String> = vars_named(why).iter().map(|v| state_of(v)).collect();
    format!("MISSING INPUT, nothing was tested: {why} [{}]. Set the inputs: eval \"$(bash tools/test/proof_env.sh)\" (SK_ALLOW_MISSING_INPUTS=1 skips instead, and says so)", states.join("; "))
}

/// (r847) The leg replays' inputs: a missing one FAILS by default, with no switch set. They passed in 0.04 s having tested nothing. Only
/// SK_ALLOW_MISSING_INPUTS=1 skips, printing the "not checked" line the suite runner counts as SKIPPED.
#[track_caller]
pub fn must_have<T>(found: Option<T>, why: &str) -> Option<T> {
    if found.is_none() {
        if !missing_allowed() {
            panic!("{}", missing(why));
        }
        not_checked(why);
    }
    found
}

/// The meshes the interiors' collision is completed from (19 Dec, r851): SK_MESH_DIR itself must name a folder. Without it the code falls
/// back to ~/.cache/sk-allq/meshes, which lacks 171 of the proof folder's 208 models, so a replay ran with part of the collision
/// missing and said nothing (leg 13: Tullius, Rikke and Esbern without a driver).
#[track_caller]
pub fn meshes() -> Option<()> {
    let dir = std::env::var("SK_MESH_DIR").ok().filter(|d| std::path::Path::new(d).is_dir());
    must_have(dir.map(|_| ()), "no meshes: SK_MESH_DIR=<sk-proof-inputs/meshes> (the fallback folder lacks most of them)")
}

/// An input a test looked for: `found` as it is, with "not checked" (or the SK_REQUIRE_INPUTS failure) when it is None.
#[track_caller]
pub fn or_not_checked<T>(found: Option<T>, why: &str) -> Option<T> {
    if found.is_none() {
        not_checked(why);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_replay_input_fails_unless_the_caller_allows_it() {
        assert!(!allows(None, false) && !allows(Some("0"), false) && !allows(Some(""), false));
        assert!(allows(Some("1"), false));
        assert!(!allows(Some("1"), true), "a proof run (SK_REQUIRE_INPUTS) is never excused");
        let m = missing("SK_PROOFINPUTS_TEST_NEVER_SET=<a file>");
        assert!(m.contains("SK_PROOFINPUTS_TEST_NEVER_SET is unset") && m.contains("eval \"$(bash tools/test/proof_env.sh)\""), "{m}");
        assert_eq!(must_have(Some(3), "x"), Some(3));
    }

    /// The failure names each variable of the reason once, with its path and whether it is there; an unset one is said to be unset.
    #[test]
    fn the_failure_names_the_variable_and_its_path() {
        assert_eq!(vars_named("SK_CELL_CACHE=<the gym's story-data> SK_ACTIVATE_PARENTS=<file> (SK_CELL_CACHE)"), ["SK_CELL_CACHE", "SK_ACTIVATE_PARENTS"]);
        assert!(vars_named("no place for 0001A2B3").is_empty());
        // (variables no other test reads, so setting them here races nothing)
        std::env::set_var("SK_PROOFINPUTS_TEST_GONE", "/nonexistent/sk-proofinputs");
        std::env::set_var("SK_PROOFINPUTS_TEST_HERE", env!("CARGO_MANIFEST_DIR"));
        let f = failure("needs SK_PROOFINPUTS_TEST_GONE, SK_PROOFINPUTS_TEST_HERE and SK_PROOFINPUTS_TEST_UNSET");
        assert!(f.contains("SK_PROOFINPUTS_TEST_GONE=/nonexistent/sk-proofinputs (no such path)"), "{f}");
        assert!(f.contains(&format!("SK_PROOFINPUTS_TEST_HERE={} (exists)", env!("CARGO_MANIFEST_DIR"))), "{f}");
        assert!(f.contains("SK_PROOFINPUTS_TEST_UNSET is unset"), "{f}");
    }
}
