//! shieldkin-papyrus-rs: runs Skyrim's original quest scripts on the server-side runtime, without the game
//! (the Rust port of tools/papyrus, same options and output).
//!   --coverage            run every stage fragment of every quest; report how many run cleanly and
//!                         which natives/errors block the rest (the porting scoreboard)
//!   --quest <EDID|hex>    cold run: start the quest and set its stages in order; print the timeline
//!   --placeholders        also list every placeholder alias fill ("placeholder <quest> <alias>")
//!   --errors              with --coverage: list every fragment's script errors ("error <quest> <stage> <message>")
//!   --cpp-compat          behave exactly like the frozen C++ reference (for the parity oracle): conditions it
//!                         never implemented (GetVMQuestVariable) evaluate as it did
//!   --trace <file>        with --coverage: one line per fragment, the differential oracle against the C++ tool:
//!                         "<quest> <stage> <script>.<function> | <hash of its events and counts> | <error kinds> |
//!                         <unbound natives>"
//!   shieldkin-papyrus-rs --scripts <dir of .pex> --bindings <bindings.txt> [--world world.txt] (--coverage | --quest MS13)

use shieldkin_server::papyrus::model::Model;
use shieldkin_server::papyrus::vm::{Handle, Vm};
use shieldkin_server::papyrus::{lower, sort, to_bytes};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

/// "Script.Fn: cannot call X() on a None object (origin)" -> "cannot call X() on a None object" (one kind
/// per call); numbers become "#" (the C++ regex `[0-9A-F]{8}|-?[0-9]+`, first alternative first).
fn normalize_error(e: &str) -> String {
    let e = match e.find(": ") {
        Some(p) => &e[p + 2..],
        None => e,
    };
    let e = match e.find(" (") {
        Some(o) => &e[..o],
        None => e,
    };
    let c: Vec<char> = e.chars().collect();
    let hexd = |ch: char| ch.is_ascii_digit() || ('A'..='F').contains(&ch);
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if i + 8 <= c.len() && c[i..i + 8].iter().all(|&ch| hexd(ch)) {
            out.push('#');
            i += 8;
            continue;
        }
        let j = if c[i] == '-' { i + 1 } else { i };
        if j < c.len() && c[j].is_ascii_digit() {
            let mut k = j;
            while k < c.len() && c[k].is_ascii_digit() {
                k += 1;
            }
            out.push('#');
            i = k;
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

fn settle(model: &mut Model, vm: &mut Vm, now: &mut f64, max_seconds: f64) {
    let end = *now + max_seconds;
    while (!vm.idle() || model.has_timers()) && *now < end {
        *now += 1.0;
        vm.tick(model, *now);
        model.tick(vm, *now);
    }
}

/// A fresh world for one quest's run (coverage runs each quest on its own).
fn fresh(model: &mut Model, vm: &mut Vm) {
    model.quests.clear();
    model.refs.clear();
    model.events.clear();
    model.commands.clear();
    model.timers.clear();
    model.los_watches.clear();
    model.globals.clear();
    for (&g, &v) in &model.world.globals {
        model.globals.entry(g).or_insert(v);
    }
    vm.reset();
}

/// Starts a quest the way the game would (through its story event) when the Story Manager tree is
/// loaded and an event reaches it; otherwise cold (event-filled aliases then get placeholders).
fn start_quest(model: &mut Model, vm: &mut Vm, quest: u32) {
    if !model.start_from_story(vm, quest) {
        model.start(vm, quest);
    }
}

fn pct(n: usize, total: usize) -> f64 {
    100.0 * n as f64 / total.max(1) as f64
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let (mut scripts, mut bindings_path, mut quest, mut world_path, mut trace_path) = (String::new(), String::new(), String::new(), String::new(), String::new());
    let (mut coverage, mut list_placeholders, mut list_errors, mut cpp_compat) = (false, false, false, false);
    let mut i = 1;
    while i < argv.len() {
        let has_value = i + 1 < argv.len();
        match argv[i].as_str() {
            "--scripts" if has_value => scripts = argv[i + 1].clone(),
            "--bindings" if has_value => bindings_path = argv[i + 1].clone(),
            "--quest" if has_value => quest = argv[i + 1].clone(),
            "--world" if has_value => world_path = argv[i + 1].clone(),
            "--trace" if has_value => trace_path = argv[i + 1].clone(),
            "--coverage" => coverage = true,
            "--placeholders" => list_placeholders = true,
            "--errors" => list_errors = true,
            "--cpp-compat" => cpp_compat = true,
            _ => {
                i += 1;
                continue;
            }
        }
        i += if matches!(argv[i].as_str(), "--coverage" | "--placeholders" | "--errors" | "--cpp-compat") { 1 } else { 2 };
    }
    if scripts.is_empty() || bindings_path.is_empty() || (!coverage && quest.is_empty()) {
        eprintln!("usage: {} --scripts <dir> --bindings <file> (--coverage | --quest <EDID|hex>)", argv[0]);
        std::process::exit(1);
    }
    let mut model = Model::default();
    model.cpp_compat = cpp_compat;
    if let Err(e) = model.load_bindings(&bindings_path) {
        eprintln!("{e}");
        std::process::exit(1);
    }
    let dir = scripts.clone();
    let mut vm = Vm::new(Box::new(move |n: &str| {
        std::fs::read(shieldkin_server::papyrus::runtime::script_file(std::path::Path::new(&dir), &to_bytes(n))).ok() // script names are bytes
    }));
    if !world_path.is_empty() {
        if let Err(e) = model.load_world(&world_path) {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
    model.bind_natives(&mut vm);
    let mut now = 0.0f64;
    let mut out = String::new();

    if coverage {
        model.run_fragments = false; // each fragment on its own: a failure is attributed to that fragment
        // (bench world-encounters, 12-23; set-up only) the recorded baselines (tools/test/papyrus_baseline.*.txt.gz) are of runs
        // where a created actor is made when a script first asks. SK_SM_CREATED_ACTORS makes some at their quest's start, which moves
        // the run-time reference numbers (FD......) in 810 fragments' events and 31 `create` lines; the oracle keeps its recorded
        // order until the coordinator re-records it (drop this line, SK_BLESS_PAPYRUS=1). The rule has its own tests (sk-papyrus
        // we_*, tests/we_created_actors.rs).
        model.sm_created_actors = false;
        model.created_at_start = false; // (r1025: the reference makes them on first ask)
        let (mut total, mut clean, mut unbound_only, mut with_errors, mut missing, mut quests_clean, mut quests_total) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        let mut blockers: BTreeMap<String, usize> = BTreeMap::new(); // native -> fragments it blocks
        let mut error_kinds: BTreeMap<String, usize> = BTreeMap::new(); // error -> fragments
        let mut error_lines: Vec<String> = Vec::new();
        // With the Story Manager tree, a first pass collects the story events scripts send (with their real
        // data: the Civil War's cities, the radiant quests' targets) so the scored pass can start the quests
        // they start through them.
        let mut trace = String::new();
        let quests: Vec<u32> = model.bindings.keys().copied().collect();
        for pass in (if model.story_nodes.is_empty() { 1 } else { 0 })..2 {
            trace.clear();
            if pass == 1 && !model.story_nodes.is_empty() {
                (total, clean, unbound_only, with_errors, missing, quests_clean, quests_total) = (0, 0, 0, 0, 0, 0, 0);
                blockers.clear();
                error_kinds.clear();
                error_lines.clear();
                model.story_starts = 0;
                model.placeholders = 0;
                model.placeholder_aliases.clear();
                model.fills_by_kind.clear();
                model.conditions_unknown.clear();
                model.failed_by.clear();
                model.fill_no_candidates = 0;
                model.fill_none_matched = 0;
                vm.stats = Default::default();
                vm.errors.clear();
            }
            for &form in &quests {
                let b = model.bindings[&form].clone();
                if b.fragments.is_empty() {
                    continue;
                }
                quests_total += 1;
                fresh(&mut model, &mut vm);
                start_quest(&mut model, &mut vm, form);
                settle(&mut model, &mut vm, &mut now, 30.0);
                let mut quest_clean = true;
                for f in &b.fragments {
                    total += 1;
                    let before = vm.stats.clone();
                    let err_before = vm.errors.len();
                    let events_before = model.events.len();
                    let name = format!("{} {} {}.{}", b.editor_id, f.stage, f.script, f.function);
                    model.set_stage(&mut vm, form, f.stage);
                    if !vm.call(&mut model, Handle::form(form), &f.script, &f.function, Vec::new()) {
                        missing += 1;
                        quest_clean = false;
                        trace += &format!("{name} | missing\n");
                        continue;
                    }
                    settle(&mut model, &mut vm, &mut now, 120.0);
                    let unbound = vm.stats.unbound - before.unbound;
                    let errors = vm.stats.errors - before.errors;
                    let frag_blockers: BTreeSet<String> = vm
                        .stats
                        .unbound_by_name
                        .iter()
                        .filter(|(n, &c)| c > before.unbound_by_name.get(*n).copied().unwrap_or(0))
                        .map(|(n, _)| n.clone())
                        .collect();
                    for n in &frag_blockers {
                        *blockers.entry(n.clone()).or_insert(0) += 1;
                    }
                    let mut kinds: BTreeSet<String> = BTreeSet::new();
                    for e in &vm.errors[err_before..] {
                        kinds.insert(normalize_error(e));
                        if list_errors {
                            error_lines.push(format!("error {} {} {e}", b.editor_id, f.stage));
                        }
                    }
                    for k in &kinds {
                        *error_kinds.entry(k.clone()).or_insert(0) += 1;
                    }
                    if !trace_path.is_empty() {
                        let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a over the fragment's events and counts
                        let mut feed = |s: &str| {
                            for ch in s.chars() {
                                h = (h ^ ch as u64).wrapping_mul(0x0000_0100_0000_01b3);
                            }
                        };
                        for e in &model.events[events_before..] {
                            feed(e);
                            feed("\n");
                        }
                        feed(&format!("ins={} nat={}\n", vm.stats.instructions - before.instructions, vm.stats.native_calls - before.native_calls));
                        let ks: Vec<&str> = kinds.iter().map(|s| s.as_str()).collect();
                        let us: Vec<&str> = frag_blockers.iter().map(|s| s.as_str()).collect();
                        trace += &format!("{name} | {h:016x} | {} | {}\n", ks.join(";"), us.join(","));
                        // SK_TRACE_DUMP=<text>: print the events of every fragment whose name holds it (to diff against the C++ tool's)
                        if std::env::var("SK_TRACE_DUMP").is_ok_and(|d| name.contains(d.as_str())) {
                            eprintln!("== {name} pass {pass}");
                            for e in &model.events[events_before..] {
                                eprintln!("{e}");
                            }
                            eprintln!("ins={} nat={}", vm.stats.instructions - before.instructions, vm.stats.native_calls - before.native_calls);
                        }
                    }
                    vm.errors.truncate(err_before); // the VM keeps only the first 1,000: leave room for every fragment's
                    if unbound == 0 && errors == 0 {
                        clean += 1;
                    } else if errors == 0 {
                        unbound_only += 1;
                    } else {
                        with_errors += 1;
                    }
                    quest_clean = quest_clean && unbound == 0 && errors == 0;
                }
                quests_clean += quest_clean as usize;
                // SK_TRACE_DUMP=*: every quest's whole run (start and fragments), every pass
                if std::env::var("SK_TRACE_DUMP").is_ok_and(|d| d == "*") {
                    eprintln!("== {} pass {pass}", b.editor_id);
                    for e in &model.events {
                        eprintln!("{e}");
                    }
                }
                vm.errors.clear();
            }
        }
        if !trace_path.is_empty() {
            let _ = std::fs::write(&trace_path, to_bytes(&trace));
        }
        out += &format!(
            "fragments: {total}; clean {clean} ({:.1}%), only unbound natives {unbound_only}, script errors {with_errors}, missing {missing}\n",
            pct(clean, total)
        );
        out += &format!(
            "quests with every fragment clean: {quests_clean} of {quests_total} ({:.1}%); {} instructions, {} native calls; {} placeholder alias fills\n",
            pct(quests_clean, quests_total),
            vm.stats.instructions,
            vm.stats.native_calls,
            model.placeholders
        );
        if !model.story_nodes.is_empty() {
            out += &format!(
                "Story Manager: {} nodes, {} story events sent by scripts; {} quests started through their story event\n",
                model.story_nodes.len(),
                model.story_events_sent.len(),
                model.story_starts
            );
        }
        out += "alias fills:";
        for (k, n) in &model.fills_by_kind {
            out += &format!(" {k} {n};");
        }
        out += &format!("\nconditions fills that failed: no candidates {}, none matched {} (first failing:", model.fill_no_candidates, model.fill_none_matched);
        for (f, n) in &model.failed_by {
            out += &format!(" #{f} x{n}");
        }
        out += ")\nconditions not implemented yet (evaluated as true):";
        let mut unk: Vec<(u16, u64)> = model.conditions_unknown.iter().map(|(&k, &v)| (k, v)).collect();
        sort(&mut unk, |a, b| a.1 > b.1);
        for (f, n) in unk.iter().take(12) {
            out += &format!(" #{f} x{n};");
        }
        out += "\n";
        let mut top: Vec<(String, usize)> = blockers.into_iter().collect();
        sort(&mut top, |a, b| a.1 > b.1);
        out += &format!("\nunbound natives by fragments blocked ({} distinct):\n", top.len());
        for (n, c) in top.iter().take(60) {
            out += &format!("  {c:5}  {n}\n");
        }
        let mut errs: Vec<(String, usize)> = error_kinds.into_iter().collect();
        sort(&mut errs, |a, b| a.1 > b.1);
        out += "\nscript errors by fragments affected:\n";
        for (e, c) in errs.iter().take(15) {
            out += &format!("  {c:5}  {e}\n");
        }
        if list_placeholders {
            for (q, a) in &model.placeholder_aliases {
                out += &format!("placeholder {q:08X} {a}\n");
            }
        }
        for e in &error_lines {
            out += &format!("{e}\n");
        }
        let _ = std::io::stdout().write_all(&to_bytes(&out));
        return;
    }

    // Cold run of one quest: start it, then set every stage that has a fragment, in order.
    let mut form = 0u32;
    for (&f, b) in &model.bindings {
        if lower(&b.editor_id) == lower(&quest) {
            form = f;
        }
    }
    if form == 0 {
        form = strtoul_hex(&quest);
    }
    let Some(b) = model.bindings.get(&form) else {
        eprintln!("no scripted quest {quest}");
        std::process::exit(1);
    };
    let stages: BTreeSet<i32> = b.fragments.iter().map(|f| f.stage).collect();
    start_quest(&mut model, &mut vm, form);
    settle(&mut model, &mut vm, &mut now, 30.0);
    for s in stages {
        if !model.quests.entry(form).or_default().done.contains(&s) {
            model.set_stage(&mut vm, form, s);
            settle(&mut model, &mut vm, &mut now, 120.0);
        }
    }
    for e in &model.events {
        out += &format!("{e}\n");
    }
    let st = &vm.stats;
    out += &format!(
        "-- {} events; {} instructions; {} natives ({} unbound); {} script errors; {} placeholder fills\n",
        model.events.len(),
        st.instructions,
        st.native_calls,
        st.unbound,
        st.errors,
        model.placeholders
    );
    for (n, c) in &st.unbound_by_name {
        out += &format!("   unbound {n} x{c}\n");
    }
    for e in vm.errors.iter().take(10) {
        out += &format!("   error {e}\n");
    }
    if list_placeholders {
        for (q, a) in &model.placeholder_aliases {
            out += &format!("placeholder {q:08X} {a}\n");
        }
    }
    let _ = std::io::stdout().write_all(&to_bytes(&out));
}

#[cfg(test)]
mod tests {
    #[test]
    fn errors_normalise_like_the_cpp_regex() {
        let n = super::normalize_error;
        assert_eq!(n("Foo.Fragment_1: cannot call Enable() on a None object (alias 3; self 0001ABCD)"), "cannot call Enable() on a None object");
        assert_eq!(n("Foo.Bar: array index -12 out of range"), "array index # out of range");
        // expected outputs as std::regex_replace gives them (libc++)
        assert_eq!(n("x: 123456789 and 0001ABCD and DEADBEEF1 and a-b"), "## and # and ## and a-b");
        assert_eq!(n("x: --5 -x 1-2 ABCDEF0-12"), "-# -x ## ABCDEF##");
        assert_eq!(n("no colon 42"), "no colon #");
    }
}

/// `strtoul(s, nullptr, 16)`: leading space, an optional "0x", hex digits as far as they go.
fn strtoul_hex(s: &str) -> u32 {
    let t = s.trim_start();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    let end = t.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(t.len());
    u64::from_str_radix(&t[..end], 16).map_or(if end > 0 { u32::MAX } else { 0 }, |v| v as u32) // unsigned long, cast
}
