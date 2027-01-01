//! The procedure tree of a template package (package_export.py's `T` lines): docs/re/AI.md 4.3.
//!
//! SkyrimVR.exe 1.4.15: `BGSProcedureTreeSequence` update 0x140439080 (SE 28502), `BGSProcedureTreeSimultaneous`
//! update 0x140439750 (SE 28510), node succeed 0x1404440E0 (SE 28726: done + success, and the package completes when
//! the node's "completes" flag is set), node fail 0x140444100 (SE 28727: done only), a leaf's FNAM bit 0 (0x14040B290).
//! `BGSProcedureTreeStacked` update 0x140439430 (SE 28506), `BGSProcedureTreeRandom` update 0x14043A0B0 (SE 28520) with
//! its exec state's shuffle 0x14043A390 (SE 28522; docs/re/AI.md 4.3).

/// A node, as the export's `T` line gives it.
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// PRCB flags bit 0: repeat from the first child after the last.
    Sequence { repeat: bool, children: Vec<usize> },
    /// PRCB flags bit 1: end when every running child is done (else when the first is).
    Simultaneous { wait_all: bool, children: Vec<usize> },
    /// PRCB flags bit 0 "repeat": the first child (in order) whose conditions pass runs; a child that applies earlier
    /// in the list takes over at a full evaluation. Without repeat the node ends with its child; with it, it goes on.
    Stacked { repeat: bool, children: Vec<usize> },
    /// The children in a shuffled order, each run once in turn (one that does not apply is skipped). Without repeat
    /// the node ends when its first child ends; with it, when the last has, and the order is shuffled again.
    Random { repeat: bool, children: Vec<usize> },
    /// A procedure; FNAM bit 0: its success completes the package. `params` = its PKC2 input ids (0xFF unused),
    /// `conditions` its CTDA items as exported (hex), in order.
    Procedure { name: String, completes_package: bool, params: Vec<u8>, conditions: Vec<String> },
}

/// A node's report for this update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Running,
    Succeeded,
    Failed,
}

impl Report {
    fn done(self) -> bool {
        self != Report::Running
    }
}

/// The procedures (leaves), run by the caller.
pub trait Leaves {
    /// The engine's bounded MT draw (SE 67018: `u32 % n`; engine_rng::mt_below) for a Random node's shuffle. The
    /// engine's generator there is a global one seeded from the wall clock on first use; the server's stream stands in.
    fn mt_below(&mut self, n: u32) -> u32;
    /// The node may run now: the procedure's own applicability (vfunc +0x50) and its CITC conditions.
    fn applies(&mut self, node: usize) -> bool;
    /// One update of a leaf's exec state (`fresh` = just created).
    fn run(&mut self, node: usize, fresh: bool) -> Report;
    /// Destroy the leaf's exec state (and its children's).
    fn reset(&mut self, node: usize);
}

/// Per-node run state (the branch exec states).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreeState {
    /// Sequence: the current child position; Some = its exec state exists.
    pub seq: Vec<(usize, bool)>,
    /// Simultaneous: the running child positions, ascending.
    pub sim: Vec<Vec<usize>>,
    /// Random: (position, the shuffled child order, the current child's exec state exists). An empty order = the
    /// node's exec state is new (shuffled on its first update).
    pub rnd: Vec<(usize, Vec<u32>, bool)>,
    /// The package-level "complete" flag (package context +0x20).
    pub package_complete: bool,
}

/// The shuffle of a Random node's exec state (0x14043A390): the identity, then from the last position down to 1 each
/// is swapped with a position drawn below it (`mt % i`: never itself, so every child moves; Sattolo's form).
pub fn shuffle(count: usize, leaves: &mut dyn Leaves) -> Vec<u32> {
    let mut v: Vec<u32> = (0..count as u32).collect();
    let mut i = count as u32;
    if i > 1 {
        i -= 1;
        while i != 0 {
            let j = leaves.mt_below(i);
            v.swap(i as usize, j as usize);
            i -= 1;
        }
    }
    v
}

#[derive(Clone, Debug, Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    /// (r852) a branch node's own CTDA items (CITC after its PRCB), by node: the engine asks them of every child alike, procedure or
    /// branch (the child's +8 list, 0x140454340, in each branch's update: Sequence 0x140439080), so a branch whose conditions are false
    /// is skipped with all under it. Read through `conditions`.
    pub branch_conditions: BTreeMap<usize, Vec<String>>,
}

/// (r852) `SK_TREE_BRANCH_CONDS` (default on; 0: a branch node's conditions are dropped, as before: CWPatrolAndGuardContestedHold
/// 000587DC ran the seven contested holds' Guards at once, Eat 00019714 its Find whatever "already has the food" said).
pub fn branch_conditions_on() -> bool {
    match BRANCH_CONDS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ENV.get_or_init(|| std::env::var("SK_TREE_BRANCH_CONDS").map_or(true, |v| v != "0"))   // (r852, 12-18)
        }
    }
}
static BRANCH_CONDS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (r852) Tests: `SK_TREE_BRANCH_CONDS` for this process (None: the environment's).
pub fn set_branch_conditions(v: Option<bool>) {
    BRANCH_CONDS.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

impl Tree {
    /// (r852) Node `n`'s own conditions (a procedure's, or a branch's with `SK_TREE_BRANCH_CONDS`), as exported; empty: none.
    ///
    /// `items` gives them parsed.
    pub fn conditions(&self, n: usize) -> &[String] {
        match self.nodes.get(n) {
            Some(Node::Procedure { conditions, .. }) => conditions,
            Some(_) if branch_conditions_on() => self.branch_conditions.get(&n).map_or(&[], |v| v.as_slice()),
            _ => &[],
        }
    }

    /// (r852) `conditions(n)` parsed, its text parameters with it; shorter than `conditions(n)`: one the export's format does not carry.
    pub fn items(&self, n: usize) -> Vec<crate::ai::conditions::Item> {
        self.conditions(n).iter().filter_map(|c| crate::ai::conditions::Item::from_export(&c.split(' ').collect::<Vec<_>>())).collect()
    }

    /// A template's tree from package_export.py's lines for it: `T <form> <idx> <parent> <Kind> <count> <flags>` for a
    /// branch (PRCB), `T <form> <idx> <parent> Procedure <name> <fnam> p=<ids>` for a leaf, `TC <form> <idx> <ctda>` for
    /// a node's conditions. Nodes are numbered in file order (the root is 0) and children in the order they appear.
    pub fn parse(form: u32, text: &str) -> Option<Tree> {
        let key = format!("{form:08X}");
        let mut nodes: Vec<Node> = Vec::new();
        let mut parents: Vec<i64> = Vec::new();
        let mut branch_conditions: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for line in text.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.as_slice() {
                ["T", f, idx, parent, kind, rest @ ..] if *f == key => {
                    let idx: usize = idx.parse().ok()?;
                    if idx != nodes.len() {
                        return None;
                    }
                    parents.push(parent.parse().ok()?);
                    let flags = |i: usize| rest.get(i).and_then(|x| x.parse::<u32>().ok());
                    nodes.push(match *kind {
                        "Sequence" => Node::Sequence { repeat: flags(1)? & 1 != 0, children: vec![] },
                        "Simultaneous" => Node::Simultaneous { wait_all: flags(1)? & 2 != 0, children: vec![] },
                        "Stacked" => Node::Stacked { repeat: flags(1)? & 1 != 0, children: vec![] },
                        "Random" => Node::Random { repeat: flags(1)? & 1 != 0, children: vec![] },
                        "Procedure" => {
                            let name = rest.first()?.to_string();
                            let fnam: u32 = rest.get(1)?.parse().ok()?;
                            let params = rest
                                .iter()
                                .find_map(|x| x.strip_prefix("p="))
                                .map(|p| p.split(',').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect())
                                .unwrap_or_default();
                            Node::Procedure { name, completes_package: fnam & 1 != 0, params, conditions: vec![] }
                        }
                        _ => return None,
                    });
                }
                // (r852) `<ctda> [s1=.. s2=..]`: a condition naming a script variable carries its name after it (CW's ::contestedHold_var);
                // those lines were not read before, so the node ran as if the condition were not there
                ["TC", f, idx, c @ ..] if *f == key && !c.is_empty() && (c.len() == 1 || branch_conditions_on()) => {
                    let idx: usize = idx.parse().ok()?;
                    let c = c.join(" ");
                    match nodes.get_mut(idx) {
                        Some(Node::Procedure { conditions, .. }) => conditions.push(c),
                        Some(_) => branch_conditions.entry(idx).or_default().push(c),
                        None => {}
                    }
                }
                _ => {}
            }
        }
        if nodes.is_empty() {
            return None;
        }
        for (i, &p) in parents.iter().enumerate() {
            if p >= 0 {
                match nodes.get_mut(p as usize)? {
                    Node::Sequence { children, .. } | Node::Simultaneous { children, .. } | Node::Stacked { children, .. } | Node::Random { children, .. } => children.push(i),
                    Node::Procedure { .. } => return None,
                }
            }
        }
        Some(Tree { nodes, branch_conditions })
    }

    /// (r640) The leaves `run` may reach from the root, judged before the package is taken (the region hand-over: the server never
    /// takes an actor it cannot run). It walks the tree as `run` chooses: a child whose conditions are false is skipped (as
    /// `applies`); a Stacked runs its first applying child only; a Sequence, a Random and a Simultaneous may run every applying child.
    /// `conditions(node)`: None (no conditions) or Some(Ok(true)) applies, Some(Ok(false)) is skipped, Some(Err(why)): the server
    /// can't decide whether the engine runs it -- a refusal (`run` would skip it where the engine may run it). `leaf(node, name)`:
    /// Err(why) when the runner has no leaf for that procedure (it would stand). Ok: the leaves reached, in tree order. Err: the first
    /// node that refuses, and why. (r852) A branch's own conditions are asked as a leaf's are.
    /// A Sequence's children after a reached leaf whose success completes the package (FNAM bit 0: `run` sets `package_complete` and
    /// nothing more runs) are not reached, nor anything after that Sequence: the walk takes the completing leaf to succeed (its
    /// failure path, which `run` would follow to the next child, is not judged: a stated assumption, r640).
    pub fn reach(
        &self,
        conditions: &dyn Fn(usize) -> Option<Result<bool, String>>,
        leaf: &dyn Fn(usize, &str) -> Result<(), String>,
    ) -> Result<Vec<usize>, (usize, String)> {
        self.reach_live(conditions, &|_| false, leaf)
    }

    /// (r716) `reach` with `live(node)`: conditions the runner judges as it runs (the region's GetWithinPackageLocation, from where the
    /// actor and the Location's reference are then), so either way may come: such a child is walked as one that may run and as one that
    /// may not (a Stacked goes on to its later children; a completing leaf under it does not end its Sequence's walk). TravelToRadius
    /// (000F1A3F, Stacked [Travel, Travel, Flee] by GetWithinPackageLocation) reaches all three.
    pub fn reach_live(
        &self,
        conditions: &dyn Fn(usize) -> Option<Result<bool, String>>,
        live: &dyn Fn(usize) -> bool,
        leaf: &dyn Fn(usize, &str) -> Result<(), String>,
    ) -> Result<Vec<usize>, (usize, String)> {
        let mut out = Vec::new();
        self.reach_node(0, conditions, live, leaf, &mut out)?;
        Ok(out)
    }

    fn reach_node(
        &self,
        n: usize,
        conditions: &dyn Fn(usize) -> Option<Result<bool, String>>,
        live: &dyn Fn(usize) -> bool,
        leaf: &dyn Fn(usize, &str) -> Result<(), String>,
        out: &mut Vec<usize>,
    ) -> Result<bool, (usize, String)> {
        match &self.nodes[n] {
            Node::Procedure { name, completes_package, .. } => {
                leaf(n, name).map_err(|why| (n, why))?;
                out.push(n);
                Ok(*completes_package)
            }
            Node::Sequence { children, .. } | Node::Simultaneous { children, .. } | Node::Random { children, .. } | Node::Stacked { children, .. } => {
                let first_only = matches!(self.nodes[n], Node::Stacked { .. });
                let sequence = matches!(self.nodes[n], Node::Sequence { .. });
                for &c in children {
                    if live(c) {
                        self.reach_node(c, conditions, live, leaf, out)?; // (r716: may run or not; the walk goes on either way)
                        continue;
                    }
                    match conditions(c) {
                        Some(Ok(false)) => continue,
                        Some(Err(why)) => return Err((c, format!("its conditions read what the server doesn't know ({why})"))),
                        None | Some(Ok(true)) => {
                            let completes = self.reach_node(c, conditions, live, leaf, out)?;
                            if sequence && completes {
                                return Ok(true); // the package completes here: nothing after it runs
                            }
                            if first_only {
                                break;
                            }
                        }
                    }
                }
                Ok(false)
            }
        }
    }

    pub fn new_state(&self) -> TreeState {
        let n = self.nodes.len();
        TreeState { seq: vec![(0, false); n], sim: vec![Vec::new(); n], rnd: vec![(0, Vec::new(), false); n], package_complete: false }
    }

    fn reset(&self, st: &mut TreeState, n: usize, leaves: &mut dyn Leaves) {
        match &self.nodes[n] {
            Node::Procedure { .. } => leaves.reset(n),
            Node::Sequence { children, .. } | Node::Stacked { children, .. } => {
                let (i, live) = st.seq[n];
                if live {
                    self.reset(st, children[i], leaves);
                }
                st.seq[n] = (0, false);
            }
            Node::Random { children, .. } => {
                let (pos, order, live) = st.rnd[n].clone();
                if live {
                    self.reset(st, children[order[pos] as usize], leaves);
                }
                st.rnd[n] = (0, Vec::new(), false);
            }
            Node::Simultaneous { children, .. } => {
                for &i in &st.sim[n].clone() {
                    self.reset(st, children[i], leaves);
                }
                st.sim[n].clear();
            }
        }
    }

    /// One update of node `n`. `full` = the full evaluation (every fEvaluateProcedureTimer), when branches re-check
    /// their children's conditions.
    pub fn run(&self, st: &mut TreeState, n: usize, full: bool, fresh: bool, leaves: &mut dyn Leaves) -> Report {
        match &self.nodes[n] {
            Node::Procedure { completes_package, .. } => {
                let r = leaves.run(n, fresh);
                if r == Report::Succeeded && *completes_package {
                    st.package_complete = true;
                }
                r
            }
            Node::Sequence { repeat, children } => {
                let count = children.len();
                let (mut idx, mut live) = st.seq[n];
                let mut current = None;
                if !live || full {
                    let mut left = count;
                    while left != 0 {
                        if leaves.applies(children[idx]) {
                            current = Some(idx);
                            break;
                        }
                        if live {
                            self.reset(st, children[idx], leaves);
                            live = false;
                        }
                        idx += 1;
                        left -= 1;
                        if count <= idx {
                            if !repeat {
                                break;
                            }
                            idx = 0;
                        }
                    }
                } else {
                    current = Some(idx);
                }
                let Some(i) = current else {
                    st.seq[n] = (0, false);
                    return if *repeat { Report::Running } else { Report::Failed };
                };
                if st.seq[n].1 && st.seq[n].0 != i {
                    let old = children[st.seq[n].0];
                    self.reset(st, old, leaves);
                    live = false;
                }
                let fresh_child = !live;
                st.seq[n] = (i, true);
                let r = self.run(st, children[i], full, fresh_child, leaves);
                if st.package_complete || !r.done() {
                    return Report::Running;
                }
                let mut next = i + 1;
                self.reset(st, children[i], leaves);
                if count <= next {
                    next = 0;
                    if !repeat {
                        st.seq[n] = (0, false);
                        return Report::Succeeded;
                    }
                }
                st.seq[n] = (next, false);
                Report::Running
            }
            Node::Stacked { repeat, children } => {
                // 0x140439430: at a full evaluation (or with no child running) the first child in order that applies is
                // chosen; a different one than the running child (or none) ends the running child
                let (before, mut live) = st.seq[n];
                let mut chosen = if live { Some(before) } else { None };
                if !live || full {
                    chosen = children.iter().position(|&c| leaves.applies(c));
                    if let Some(i) = chosen {
                        st.seq[n].0 = i;
                    }
                    if live && chosen != Some(before) {
                        self.reset(st, children[before], leaves);
                        live = false;
                    }
                }
                let Some(i) = chosen else {
                    st.seq[n].1 = false;
                    return if *repeat { Report::Running } else { Report::Failed };
                };
                st.seq[n] = (i, true);
                let r = self.run(st, children[i], full, !live, leaves);
                if st.package_complete || !r.done() {
                    return Report::Running;
                }
                if !*repeat {
                    return Report::Succeeded;
                }
                self.reset(st, children[i], leaves);
                st.seq[n] = (0, false);
                Report::Running
            }
            Node::Random { repeat, children } => {
                // 0x14043A0B0 with the exec state's order (0x14043A320 creates it shuffled)
                let count = children.len();
                if st.rnd[n].1.len() != count {
                    st.rnd[n] = (0, shuffle(count, leaves), false);
                }
                let (mut pos, order, mut live) = st.rnd[n].clone();
                let mut chosen = None;
                if !live || full {
                    let mut advanced = false;
                    while pos < count {
                        let c = order[pos] as usize;
                        if leaves.applies(children[c]) {
                            chosen = Some(c);
                            break;
                        }
                        pos += 1;
                        advanced = true;
                    }
                    if (chosen.is_none() || advanced) && live {
                        // the running child no longer applies (or none does): it ends
                        let old = order[st.rnd[n].0] as usize;
                        self.reset(st, children[old], leaves);
                        live = false;
                    }
                } else {
                    chosen = Some(order[pos] as usize);
                }
                let Some(c) = chosen else {
                    st.rnd[n] = if *repeat { (0, shuffle(count, leaves), false) } else { (pos, order, false) };
                    return Report::Failed;
                };
                st.rnd[n] = (pos, order, true);
                let r = self.run(st, children[c], full, !live, leaves);
                if st.package_complete || !r.done() {
                    return Report::Running;
                }
                let mut finish = false;
                if !*repeat {
                    finish = true;
                } else {
                    self.reset(st, children[c], leaves);
                    st.rnd[n].2 = false;
                    st.rnd[n].0 += 1; // (+0x30 is 1 from the constructor 0x1404080A0: the next in order, no reshuffle)
                }
                if count <= st.rnd[n].0 || finish {
                    if *repeat {
                        st.rnd[n] = (0, shuffle(count, leaves), false);
                    }
                    return Report::Succeeded;
                }
                Report::Running
            }
            Node::Simultaneous { wait_all, children } => {
                if st.sim[n].is_empty() || full {
                    for (i, &c) in children.iter().enumerate() {
                        let has = st.sim[n].binary_search(&i);
                        if leaves.applies(c) {
                            if let Err(at) = has {
                                st.sim[n].insert(at, i);
                            }
                        } else if let Ok(at) = has {
                            st.sim[n].remove(at);
                            self.reset(st, c, leaves);
                        }
                    }
                }
                let active = st.sim[n].clone();
                let mut remaining = if *wait_all { active.len() as i32 } else { (!active.is_empty()) as i32 };
                for &i in &active {
                    if remaining < 1 {
                        break;
                    }
                    if self.run(st, children[i], full, fresh, leaves).done() {
                        remaining -= 1;
                    }
                    if st.package_complete {
                        return Report::Running;
                    }
                }
                if remaining < 1 {
                    self.reset(st, n, leaves);
                    return Report::Succeeded;
                }
                Report::Running
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Leaves with scripted reports: `done_after[n]` updates until done (u32::MAX never), `ok[n]` applies.
    struct Script {
        ticks: Vec<u32>,
        done_after: Vec<u32>,
        ok: Vec<bool>,
        log: Vec<usize>,
        draws: Vec<u32>,
        rolls: crate::rng::Rolls,
    }
    impl Leaves for Script {
        fn mt_below(&mut self, n: u32) -> u32 {
            self.draws.push(n);
            crate::ai::engine_rng::mt_below(&mut self.rolls, n)
        }
        fn applies(&mut self, n: usize) -> bool {
            self.ok[n]
        }
        fn run(&mut self, n: usize, _: bool) -> Report {
            self.log.push(n);
            self.ticks[n] += 1;
            if self.ticks[n] >= self.done_after[n] {
                Report::Succeeded
            } else {
                Report::Running
            }
        }
        fn reset(&mut self, n: usize) {
            self.ticks[n] = 0;
        }
    }

    fn leaf(name: &str, completes: bool) -> Node {
        Node::Procedure { name: name.into(), completes_package: completes, params: vec![], conditions: vec![] }
    }

    /// The Sleep template: Sequence[ Travel, LockDoors(cond), Simultaneous(flags 0)[ Find, Sandbox ], Sleep (completes) ]
    fn sleep_tree() -> Tree {
        Tree {
            branch_conditions: Default::default(),
            nodes: vec![
                Node::Sequence { repeat: false, children: vec![1, 2, 3, 6] },
                leaf("Travel", false),
                leaf("LockDoors", false),
                Node::Simultaneous { wait_all: false, children: vec![4, 5] },
                leaf("Find", false),
                leaf("Sandbox", false),
                leaf("Sleep", true),
            ],
        }
    }

    #[test]
    fn sleep_runs_travel_find_then_sleep_and_completes() {
        let t = sleep_tree();
        let mut st = t.new_state();
        // Travel done after 3, LockDoors does not apply, Find after 2, Sandbox never, Sleep after 4
        let mut s = Script { ticks: vec![0; 7], done_after: vec![0, 3, 1, 0, 2, 0, 4], ok: vec![true, true, false, true, true, true, true], log: vec![], draws: vec![], rolls: crate::rng::Rolls { seed: 7, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 } };
        s.done_after[5] = u32::MAX;
        for _ in 0..20 {
            t.run(&mut st, 0, false, false, &mut s);
            if st.package_complete {
                break;
            }
        }
        assert!(st.package_complete);
        let order: Vec<usize> = s.log.iter().copied().fold(vec![], |mut v, x| {
            if v.last() != Some(&x) {
                v.push(x)
            }
            v
        });
        // Travel, then Find and Sandbox side by side until Find is done, then Sleep
        assert_eq!(order, vec![1, 4, 5, 4, 6]);
    }

    #[test]
    fn eat_sequence_repeats() {
        // Sequence(repeat)[ A, B ]: A B A B ...
        let t = Tree { nodes: vec![Node::Sequence { repeat: true, children: vec![1, 2] }, leaf("A", false), leaf("B", false)], branch_conditions: Default::default() };
        let mut st = t.new_state();
        let mut s = Script { ticks: vec![0; 3], done_after: vec![0, 1, 1], ok: vec![true; 3], log: vec![], draws: vec![], rolls: crate::rng::Rolls { seed: 7, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 } };
        for _ in 0..6 {
            assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Running);
        }
        assert_eq!(s.log, vec![1, 2, 1, 2, 1, 2]);
    }

    #[test]
    fn simultaneous_wait_all() {
        let t = Tree { nodes: vec![Node::Simultaneous { wait_all: true, children: vec![1, 2] }, leaf("Eat", false), leaf("Sit", false)], branch_conditions: Default::default() };
        let mut st = t.new_state();
        let mut s = Script { ticks: vec![0; 3], done_after: vec![0, 1, 3], ok: vec![true; 3], log: vec![], draws: vec![], rolls: crate::rng::Rolls { seed: 7, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 } };
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Running);
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Running);
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Succeeded, "both report done on the third update");
    }

    #[test]
    fn sequence_without_applicable_child_fails() {
        let t = Tree { nodes: vec![Node::Sequence { repeat: false, children: vec![1] }, leaf("A", false)], branch_conditions: Default::default() };
        let mut st = t.new_state();
        let mut s = Script { ticks: vec![0; 2], done_after: vec![0, 1], ok: vec![true, false], log: vec![], draws: vec![], rolls: crate::rng::Rolls { seed: 7, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 } };
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Failed);
    }

    fn script(n: usize, done_after: Vec<u32>, ok: Vec<bool>) -> Script {
        Script { ticks: vec![0; n], done_after, ok, log: vec![], draws: vec![], rolls: crate::rng::Rolls { seed: 7, entity: 1, stream: crate::rng::stream::AI, tick: 0, n: 0 } }
    }

    #[test]
    fn shuffle_draws_below_each_position_and_moves_every_child() {
        let mut s = script(1, vec![0], vec![true]);
        for _ in 0..50 {
            s.draws.clear();
            let v = shuffle(5, &mut s);
            assert_eq!(s.draws, vec![4, 3, 2, 1], "positions 4..1, each drawn below itself");
            let mut sorted = v.clone();
            sorted.sort();
            assert_eq!(sorted, vec![0, 1, 2, 3, 4]);
            assert!(v.iter().enumerate().all(|(i, &x)| i as u32 != x), "Sattolo: no child keeps its place: {v:?}");
        }
        assert_eq!(shuffle(1, &mut s), vec![0]);
        assert!(shuffle(0, &mut s).is_empty());
    }

    #[test]
    fn stacked_runs_the_first_applicable_and_a_higher_one_takes_over_at_a_full_evaluation() {
        // Stacked(no repeat)[ Combat (applies later), Sandbox ]
        let t = Tree { nodes: vec![Node::Stacked { repeat: false, children: vec![1, 2] }, leaf("Guard", false), leaf("Sandbox", false)], branch_conditions: Default::default() };
        let mut st = t.new_state();
        let mut s = script(3, vec![0, 2, u32::MAX], vec![true, false, true]);
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Running);
        s.ok[1] = true;
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Running, "a partial update keeps the running child");
        assert_eq!(*s.log.last().unwrap(), 2);
        assert_eq!(t.run(&mut st, 0, true, false, &mut s), Report::Running, "the full evaluation switches to the first that applies");
        assert_eq!(*s.log.last().unwrap(), 1);
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Succeeded, "without repeat the node ends with its child");
        s.ok = vec![true, false, false];
        let mut st = t.new_state();
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Failed, "nothing applies: fail");
        let t = Tree { nodes: vec![Node::Stacked { repeat: true, children: vec![1] }, leaf("A", false)], branch_conditions: Default::default() };
        let mut st = t.new_state();
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Running, "with repeat nothing applying is not a failure");
    }

    #[test]
    fn random_runs_its_children_in_the_shuffled_order() {
        let t = Tree { nodes: vec![Node::Random { repeat: true, children: vec![1, 2, 3] }, leaf("A", false), leaf("B", false), leaf("C", false)], branch_conditions: Default::default() };
        let mut st = t.new_state();
        let mut s = script(4, vec![0, 1, 1, 1], vec![true; 4]);
        let mut results = vec![];
        for _ in 0..3 {
            results.push(t.run(&mut st, 0, false, false, &mut s));
        }
        assert_eq!(results, vec![Report::Running, Report::Running, Report::Succeeded], "repeat: done after the last child");
        let mut ran = s.log.clone();
        ran.sort();
        assert_eq!(ran, vec![1, 2, 3], "each child once");
        assert!(st.rnd[0].0 == 0 && st.rnd[0].1.len() == 3, "reshuffled for the next round");
        // without repeat: the first child ends the node; a child that does not apply is skipped
        let t = Tree { nodes: vec![Node::Random { repeat: false, children: vec![1, 2] }, leaf("A", false), leaf("B", false)], branch_conditions: Default::default() };
        let mut st = t.new_state();
        let mut s = script(3, vec![0, 1, 1], vec![true, false, true]);
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Succeeded);
        assert_eq!(s.log, vec![2]);
        let mut s = script(3, vec![0, 1, 1], vec![true, false, false]);
        let mut st = t.new_state();
        assert_eq!(t.run(&mut st, 0, false, false, &mut s), Report::Failed);
    }

    /// The real templates (packages.txt from tools/re/package_export.py; never committed): every tree parses, and the
    /// node kinds are the ones run here. Skipped when the export is not on this machine.
    #[test]
    fn every_exported_template_tree_parses() {
        let Some(text) = crate::ai::test_data("packages.txt") else { return };
        let forms: std::collections::BTreeSet<u32> =
            text.lines().filter_map(|l| l.strip_prefix("T ")).filter_map(|l| u32::from_str_radix(l.split(' ').next()?, 16).ok()).collect();
        assert!(forms.len() > 100, "{} templates", forms.len());
        let (mut stacked, mut random) = (0, 0);
        for f in &forms {
            let t = Tree::parse(*f, &text).unwrap_or_else(|| panic!("template {f:08X} does not parse"));
            for n in &t.nodes {
                match n {
                    Node::Stacked { .. } => stacked += 1,
                    Node::Random { .. } => random += 1,
                    _ => {}
                }
            }
        }
        assert!(stacked > 100 && random > 0, "stacked {stacked}, random {random}");
        // the Eat template (0x19714): Sequence(repeat)[ Travel, UnlockDoors(cond), Simultaneous[Find, Sandbox], Acquire(cond),
        // Sequence[ Simultaneous[Find, Sandbox], Sit ], Simultaneous(all)[ Eat, Sit ] ]
        let eat = Tree::parse(0x19714, &text).unwrap();
        assert_eq!(eat.nodes[0], Node::Sequence { repeat: true, children: vec![1, 2, 3, 6, 7, 12] });
        assert_eq!(eat.nodes[12], Node::Simultaneous { wait_all: true, children: vec![13, 14] });
        assert!(matches!(&eat.nodes[2], Node::Procedure { name, conditions, .. } if name == "UnlockDoors" && conditions.len() == 1));
        assert!(matches!(&eat.nodes[1], Node::Procedure { params, .. } if params == &vec![0x00, 0x10, 0xFF]));
    }

    /// (r640) The hand-over's walk: the leaves the runner may reach, a leaf it lacks or a condition it can't decide refusing, named.
    #[test]
    fn r640_reach_judges_the_tree_not_the_first_name() {
        // the CW guards' shape (template 000587DC): Simultaneous[ Guard, Simultaneous[ Guard(cond) ], Patrol ]
        let t = Tree {
            branch_conditions: Default::default(),
            nodes: vec![
                Node::Simultaneous { wait_all: false, children: vec![1, 2, 4] },
                leaf("Guard", false),
                Node::Simultaneous { wait_all: false, children: vec![3] },
                leaf("Guard", false),
                leaf("Patrol", false),
            ],
        };
        fn has(names: &'static [&'static str]) -> impl Fn(usize, &str) -> Result<(), String> {
            move |_: usize, n: &str| if names.contains(&n) { Ok(()) } else { Err(format!("no {n} leaf")) }
        }
        let undecidable = |n: usize| (n == 3).then(|| Err("Unsupported { func: 203, run_on: 6 }".to_string()));
        assert_eq!(t.reach(&undecidable, &has(&["Guard", "Patrol"])), Err((3, "its conditions read what the server doesn't know (Unsupported { func: 203, run_on: 6 })".into())));
        let decided_false = |n: usize| (n == 3).then_some(Ok(false));
        assert_eq!(t.reach(&decided_false, &has(&["Guard", "Patrol"])), Ok(vec![1, 4]), "a node whose conditions are false is skipped");
        assert_eq!(t.reach(&decided_false, &has(&["Guard"])), Err((4, "no Patrol leaf".into())), "a reached leaf the runner lacks refuses");
        // a Stacked runs its first applying child only: what comes after it is never reached
        let s = Tree { nodes: vec![Node::Stacked { repeat: true, children: vec![1, 2, 3] }, leaf("Wait", false), leaf("Travel", false), leaf("Flee", false)], branch_conditions: Default::default() };
        let first_false = |n: usize| (n == 1).then_some(Ok(false));
        assert_eq!(s.reach(&first_false, &has(&["Travel", "Wait"])), Ok(vec![2]));
        let first_undecided = |n: usize| (n == 1).then(|| Err("GetIsID".to_string()));
        assert!(s.reach(&first_undecided, &has(&["Travel", "Wait"])).is_err(), "the choice depends on an undecidable child");
        // (r640, the strict run: template 00019715) a Sequence after a leaf whose success completes the package is not reached:
        // Sequence[ Simultaneous[ Find, Sequence[ Travel (completes), Wander ] ], Sit ]: Wander never runs once Travel succeeds
        let c = Tree {
            branch_conditions: Default::default(),
            nodes: vec![
                Node::Sequence { repeat: false, children: vec![1, 5] },
                Node::Simultaneous { wait_all: false, children: vec![2, 3] },
                leaf("Find", false),
                Node::Sequence { repeat: false, children: vec![4, 6] },
                leaf("Travel", true),
                leaf("Sit", true),
                leaf("Wander", false),
            ],
        };
        assert_eq!(c.reach(&|_| None, &has(&["Find", "Travel", "Sit"])), Ok(vec![2, 4, 5]));
        // every leaf runs: taken (the Sleep template)
        let all = has(&["Travel", "LockDoors", "Find", "Sandbox", "Sleep"]);
        assert_eq!(sleep_tree().reach(&|_| None, &all), Ok(vec![1, 2, 4, 5, 6]));
    }

    /// (r716) TravelToRadius 000F1A3F: Stacked[ Travel (not within Max), Travel (within Max, not within Min), Flee ], its conditions
    /// GetWithinPackageLocation, which the runner judges as it runs: every leaf may come, so every one must be the runner's.
    #[test]
    fn r716_reach_live_walks_every_child_a_runner_judged_condition_may_run() {
        let t = Tree { nodes: vec![Node::Stacked { repeat: false, children: vec![1, 2, 3] }, leaf("Travel", false), leaf("Travel", false), leaf("Flee", false)], branch_conditions: Default::default() };
        fn has(names: &'static [&'static str]) -> impl Fn(usize, &str) -> Result<(), String> {
            move |_: usize, n: &str| if names.contains(&n) { Ok(()) } else { Err(format!("no {n} leaf")) }
        }
        let live = |n: usize| n == 1 || n == 2;
        assert_eq!(t.reach_live(&|_| None, &live, &has(&["Travel", "Flee"])), Ok(vec![1, 2, 3]), "all three may run");
        assert_eq!(t.reach_live(&|_| None, &live, &has(&["Travel"])), Err((3, "no Flee leaf".into())), "a Flee the runner lacks refuses");
        // decided statically instead (the old walk), node 1 true: the Stacked takes it and nothing after
        assert_eq!(t.reach(&|n| (n == 1).then_some(Ok(true)), &has(&["Travel"])), Ok(vec![1]));
    }

    /// (r852) A branch's own conditions (and a condition naming a script variable) are read and gate it: CWPatrolAndGuardContestedHold
    /// 000587DC's contested holds (node 7: GetIsEditorLocation and CW's ::contestedHold_var). Off: as before, both dropped.
    #[test]
    fn r852_a_branchs_conditions_gate_the_branch() {
        let text = "T 000587DC 0 -1 Simultaneous 2 0\nT 000587DC 1 0 Simultaneous 1 0\nT 000587DC 2 1 Procedure Guard 0 p=11\nT 000587DC 3 0 Procedure Patrol 0 p=0C\n\
TC 000587DC 1 001292100000803f3502000069670100000000000000000000000000ffffffff\n\
TC 000587DC 1 001292100000004075020000539e010098941c2c0000000000000000ffffffff s2=::contestedHold_var\n";
        set_branch_conditions(Some(false));
        let t = Tree::parse(0x587DC, text).unwrap();
        assert!(t.conditions(1).is_empty() && t.branch_conditions[&1].len() == 1, "off: dropped, as before");
        set_branch_conditions(Some(true));
        let t = Tree::parse(0x587DC, text).unwrap();
        let items = t.items(1);
        assert_eq!(items.iter().map(|i| i.func).collect::<Vec<_>>(), [565, 629]);
        assert_eq!(items[1].text.as_str(), "::contestedHold_var");
        assert!(t.conditions(0).is_empty() && t.conditions(3).is_empty());
        let runs = |_: usize, _: &str| Ok(());
        let verdict = |b: bool| move |n: usize| (n == 1).then_some(Ok(b));
        assert_eq!(t.reach(&verdict(false), &runs), Ok(vec![3]), "the hold is not contested: its Guards never run");
        assert_eq!(t.reach(&verdict(true), &runs), Ok(vec![2, 3]));
        set_branch_conditions(None);
    }
}
