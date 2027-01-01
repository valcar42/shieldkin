//! Puzzle pillars as the server's (mq-run round 111): a pillar's face is a `rotor` fact the server decides by the pillar script's own
//! rule, not the latest game's word. Before, each game ran the pillar scripts on its own copy and the pipe took any game's face
//! (Merge::Latest): two players turning one pillar in two games, or a press in a game whose copy was solved, gave each screen its own
//! puzzle (and Karthspire's bridge, `drawBridge.Activate` in each game's own rotatePillar, its own state).
//!
//! The rule, read from the script itself (its pex: `rotor_rule`), the same for every pillar of the family (dunKarthspirePillarPuzzle,
//! BFBPuzzle01Pillar, defaultPuzzlePillarScript and kin: Doors.cpp kRotors): in state `positionNN` an activation turns the pillar and
//! GotoState's `positionMM` (01 -> 02 -> 03 -> 01); in state `busy` (rotatePillar's own, for its PlayAnimationAndWait) OnActivate is
//! empty: a press is refused. So a game's `rotor` report is a press request: accepted when it names the next face of the ledger's (or
//! the placed start's) and the pillar is not turning; a second game's report of the same face at the same moment is the same press
//! (the pipe's `dup`, counted once); a press while it turns, or one naming another face, is refused and that game is told the
//! server's face (its Doors.cpp `WantPuzzle` activates its copy until it matches).
//!
//! A solve (SOLVES: read from the script's code, not guessed) drives an activator once: dunKarthspirePillarPuzzle.rotatePillar sets
//! pillarSolved and `drawBridge.Activate` when pillarAState, pillarBState and pillarCState are all 2, and every OnActivate is a no-op
//! once pillarSolved holds. The server then sets the bridge's `act2` fact (the opposite of its placed `isOpen`) itself, once; a puzzle
//! whose driven activator's fact is already at that value is solved (the campaign's ledger: also round 109's SOLVED_BY seed), and its
//! pillars refuse every press. The other pillar scripts (Bleak Falls Barrow's, the default family) are solved by a lever reading the
//! faces, not by the pillars: for them only the press rule is the server's.
//!
//! The turn's time is a **stand-in** (TURN_SECS): PlayAnimationAndWait(Trigger0N, Turned0N) waits for the behaviour graph's event, whose
//! time is in the pillar's animation (not exported). SK_SERVER_PUZZLES=0 (the server's `--no-server-puzzles`): off, Merge::Latest as
//! before.

use crate::papyrus::model::Model;
use crate::papyrus::pex::{Arg, Op, Script};
use std::collections::BTreeMap;

/// Stand-in for a pillar's turn (rotatePillar's PlayAnimationAndWait): a press within this of an accepted one is refused (`busy`).
pub const TURN_SECS: f64 = 2.0;

/// Puzzles solved by their pillars: (the pillar script, the face every pillar of the puzzle must show, the script's property naming the
/// activator it drives once). dunKarthspirePillarPuzzle.rotatePillar: `pillarAState == 2 && pillarBState == 2 && pillarCState == 2` ->
/// `pillarSolved = True; drawBridge.Activate(controllerScript)` (pex, round 109's read).
pub const SOLVES: [(&str, i32, &str); 1] = [("dunkarthspirepillarpuzzle", 2, "drawbridge")];

/// A rotor script's press rule from its code: face -> the next face (an OnActivate in state `positionNN` whose GotoState names
/// `positionMM`). None: not a rotor (no such state).
pub fn rotor_rule(s: &Script) -> Option<BTreeMap<i32, i32>> {
    let face = |name: &str| name.to_ascii_lowercase().strip_prefix("position").and_then(|n| n.parse::<i32>().ok());
    let mut next = BTreeMap::new();
    for (state, fns) in &s.states {
        let Some(from) = face(state) else { continue };
        let Some(f) = fns.iter().find(|(n, _)| n.eq_ignore_ascii_case("onactivate")).map(|(_, f)| f) else { continue };
        let to = f.code.iter().find_map(|ins| {
            let is_goto = ins.op == Op::CallMethod && ins.args.first().is_some_and(|a| a.s().eq_ignore_ascii_case("gotostate"));
            let target = ins.args.get(3).and_then(|a| if let Arg::Str(t) = a { face(t) } else { None });
            target.filter(|_| is_goto)
        });
        if let Some(to) = to {
            next.insert(from, to);
        }
    }
    (!next.is_empty()).then_some(next)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pillar {
    /// the script's press rule (shared by its family)
    pub next: BTreeMap<i32, i32>,
    /// the placed start face (initialState, the reference's own else its base's)
    pub start: i32,
    /// the puzzle it is part of (its controller's form: Karthspire's `controllerScript`; 0: none, solved elsewhere)
    pub puzzle: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Puzzle {
    pub pillars: Vec<u32>,
    /// every pillar at this face solves it
    pub solve: i32,
    /// the activator a solve drives, and the `act2` value it is then left at (the opposite of its placed start)
    pub drives: (u32, i32),
}

/// Puzzles solved by an act on the thing every rotor links to, once each shows its own face (mq-run round 138): Bleak Falls Barrow's
/// gate (defaultPillarPuzzleLever: each pillar's linkedRef is the lever; the pull activates `refActOnSuccess01` when numPillarsSolved ==
/// pillarCount, else the darts) and the claw doors (HallofStoriesKeyholeScript: each ring's linkedRef is the keyhole; a use with
/// `myMiscObject`, the claw, opens the door when every ring is solved). Each rotor's own `solveState` is its face (not one face for all).
/// (the controller's script, its property naming what a solve opens: none for a keyhole, whose door is its own)
///
/// (mq-run round 364) Skuldafn's North Tower (cell 000A0877, lever 000AB22B, dunSkuldafnPuzzleControlSCRIPT; read from its pex): the
/// pull's `doorOrDarts` activates `refActOnSuccess01` (the gate 000AB231, the way on to door 000A73F7) when `puzzleSolved &&
/// numPillarsSolved == 2`. The two side pillars (dunSkuldafnPuzzlePillar01SCRIPT) count numPillarsSolved at their own `solveState`; the
/// centre one (dunSkuldafnPuzzlePillarTwoStage, no `solveState`) sets `puzzleSolved` on its turn to face 2, its `solveState1` (its turn
/// to face 1, `solveState2`, sets `altSolution`: the pull then opens `refActOnSuccess02`, the side room 000AB234, not the way on). So a
/// rotor with no `solveState` joins with its `solveState1` (SOLVE_FACES). Before, the set was in no table: the pilots stood at the shut
/// gate for a whole scene (batch-1205-1321/23c61a1d-2, `(-337,8803,1039) is the only way on`).
///
/// (r724) The furnished lever's twins with no furniture: defaultPillarPuzzleLeverNoFurn and defaultPillarPuzzlePullBarNoFurn (their pex:
/// the same properties and the same doorOrDarts, `numPillarsSolved == pillarCount` -> `refActOnSuccess01.Activate(puzzleDoorActivator)`,
/// else the darts; their pillars, defaultPuzzlePillarNoFurn / ...PullBarNoFurn, count numPillarsSolved on the linked lever at their own
/// `solveState`). Skuldafn's North Tower has the main quest's one: lever 000F13B2, pillars 000A7593 / 000A7596 / 000A7597 to 1 / 3 / 2,
/// lowering drawbridge 000A751D (placed raised, isOpen 1) on the way to door 000A73F7. Leg 14 on build 427 (gym batch-1213-0938/ec3eaa15)
/// stood at MQ303 120 for 1500 s: no row in the pilots' table, no pillar pressed, Bjorn nine times into the raised bridge's gap. The
/// server's own part was already right (its VM runs the scripts on a player's press: tests/tower_bridge_puzzle.rs); this reading is the
/// pilots' table only (`acts` decides nothing on the server), and each act row names its controller's `script`, so the pilots take the
/// new families behind their own switch (PILOT_PILLAR_NOFURN, gym/skill_pillar.py). DLC2dunKolbjornPillarPuzzleLever reads its pillars
/// another way (LinkCustom keywords, `pillarState`) and is not one of these.
pub const ACTS: [(&str, &str); 5] = [
    ("defaultpillarpuzzlelever", "refactonsuccess01"),
    ("hallofstorieskeyholescript", "refactonsuccess"),
    ("dunskuldafnpuzzlecontrolscript", "refactonsuccess01"),
    ("defaultpillarpuzzlelevernofurn", "refactonsuccess01"),
    ("defaultpillarpuzzlepullbarnofurn", "refactonsuccess01"),
];

/// A rotor's property naming the face it must show for its controller's `refActOnSuccess01`, in the order read.
pub const SOLVE_FACES: [&str; 2] = ["solvestate", "solvestate1"];

/// A rotor family besides the pillars: the claw doors' rings (HallofStoriesDiskScript, the same positionNN cycle; client Doors.cpp kRotors).
pub const RINGS: &str = "hallofstoriesdiskscript";

#[derive(Debug, Clone, PartialEq)]
pub struct Act {
    /// rotor -> the face it must show (its solveState)
    pub pillars: BTreeMap<u32, i32>,
    /// what the act opens on a solve, and its isOpen then (the opposite of its placed one); None: the controller's own door (a keyhole)
    pub drives: Option<(u32, i32)>,
    /// the item the act needs (the keyhole's myMiscObject: the claw); 0 none
    pub needs: u32,
    /// the controller's cell (an interior's id: the pilot matches a gate only in its own space, interiors sharing one frame)
    pub cell: u32,
    /// (r724) the controller's script, as ACTS names it (lowercase): the pilots' table carries it (`script`)
    pub script: String,
}

/// What a press does.
#[derive(Debug, Clone, PartialEq)]
pub enum Press {
    /// not a pillar the server holds: the pipe's own rule
    NotOurs,
    /// taken: the pillar shows `face`; `solved`: the activator and value the solve drives (once)
    Step { face: i32, solved: Option<(u32, i32)> },
    /// refused (why: "busy", "rule", "solved"); the game is told the server's face
    Refused(&'static str),
}

#[derive(Debug, Default, Clone)]
pub struct Puzzles {
    pub pillars: BTreeMap<u32, Pillar>,
    pub puzzles: BTreeMap<u32, Puzzle>,
    /// the act-solved puzzles, by the controller every rotor links to (the lever, the keyhole)
    pub acts: BTreeMap<u32, Act>,
    /// pillar -> when its accepted turn ends
    busy: BTreeMap<u32, f64>,
}

impl Puzzles {
    /// From the world export (scripts and properties) and a loader of the scripts' code.
    pub fn from_model(m: &Model, script: &mut dyn FnMut(&str) -> Option<std::rc::Rc<Script>>) -> Puzzles {
        let w = &m.world;
        let mut rules: BTreeMap<String, Option<BTreeMap<i32, i32>>> = BTreeMap::new();
        let mut p = Puzzles::default();
        for (&f, ss) in &w.scripts {
            if !w.refs.contains_key(&f) {
                continue; // (a base's script: its references are the pillars)
            }
            let base = w.refs.get(&f).map_or(0, |x| x.base);
            let mut names: Vec<String> = ss.iter().map(|s| s.to_ascii_lowercase()).collect();
            names.extend(w.scripts.get(&base).map(Vec::as_slice).unwrap_or(&[]).iter().map(|s| s.to_ascii_lowercase()));
            for s in names {
                if !s.contains("pillar") && s != RINGS {
                    continue; // (the rotor family: the pillars, and the claw rings (round 138), which turn for the player only: Doors.cpp kRotors)
                }
                let rule = rules.entry(s.clone()).or_insert_with(|| script(&s).and_then(|x| rotor_rule(&x))).clone();
                let Some(next) = rule else { continue };
                let prop = |name: &str| [f, base].iter().find_map(|g| w.props.get(g).and_then(|p| p.get(&s)).and_then(|p| p.get(name)).cloned());
                let start = prop("initialstate").map_or(1, |v| v.as_int());
                let mut puzzle = 0;
                if let Some(&(_, solve, drive)) = SOLVES.iter().find(|x| x.0 == s) {
                    let controller = prop("controllerscript").map_or(0, |v| v.h.form);
                    let driven = prop(drive).map_or(0, |v| v.h.form);
                    let open = w.props.get(&driven).and_then(|p| p.values().find_map(|q| q.get("isopen"))).map(|v| v.truthy());
                    if controller != 0 && driven != 0 {
                        if let Some(open) = open {
                            puzzle = controller;
                            let e = p.puzzles.entry(controller).or_insert(Puzzle { pillars: Vec::new(), solve, drives: (driven, (!open) as i32) });
                            e.pillars.push(f);
                        }
                    }
                }
                if puzzle == 0 {
                    p.add_act(w, f, &s);
                }
                p.pillars.insert(f, Pillar { next, start, puzzle });
                break;
            }
        }
        p
    }

    /// A rotor `f` (script `s`) whose linkedRef is an ACTS controller joins that controller's puzzle with its own solveState.
    fn add_act(&mut self, w: &crate::papyrus::model::WorldData, f: u32, s: &str) {
        let base = |r: u32| w.refs.get(&r).map_or(0, |x| x.base);
        let prop = |forms: [u32; 2], script: &str, name: &str| {
            forms.iter().find_map(|g| w.props.get(g).and_then(|p| p.get(script)).and_then(|p| p.get(name)).cloned())
        };
        let Some(solve) = SOLVE_FACES.iter().find_map(|n| prop([f, base(f)], s, n)).map(|v| v.as_int()) else { return };
        let links = w.refs.get(&f).map(|r| r.links.clone()).unwrap_or_default();
        for (kw, t) in links {
            if kw != 0 {
                continue;
            }
            let mut names: Vec<String> = w.scripts.get(&t).map(Vec::as_slice).unwrap_or(&[]).iter().map(|x| x.to_ascii_lowercase()).collect();
            names.extend(w.scripts.get(&base(t)).map(Vec::as_slice).unwrap_or(&[]).iter().map(|x| x.to_ascii_lowercase()));
            let Some(&(cs, drive)) = ACTS.iter().find(|a| names.iter().any(|n| n == a.0)) else { continue };
            let forms = [t, base(t)];
            let driven = prop(forms, cs, drive).map_or(0, |v| v.h.form);
            // (a default2StateActivator's isOpen is false unless the reference sets it: BFB's gate 0003B9F1 has no property)
            let drives = (driven != 0).then(|| {
                let open = w.props.get(&driven).and_then(|p| p.values().find_map(|q| q.get("isopen"))).is_some_and(|v| v.truthy());
                (driven, (!open) as i32)
            });
            let needs = prop(forms, cs, "mymiscobject").map_or(0, |v| v.h.form);
            let cell = w.refs.get(&t).map_or(0, |r| r.cell);
            let e = self.acts.entry(t).or_insert(Act { pillars: BTreeMap::new(), drives, needs, cell, script: cs.to_string() });
            e.pillars.insert(f, solve);
            return;
        }
    }

    pub fn len(&self) -> usize {
        self.pillars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pillars.is_empty()
    }

    /// The face the server has for `pillar`: the ledger's, else its placed start.
    pub fn face(&self, pillar: u32, ledger: &dyn Fn(u32) -> Option<i32>) -> Option<i32> {
        self.pillars.get(&pillar).map(|p| ledger(pillar).unwrap_or(p.start))
    }

    /// Whether `puzzle` is solved by the ledger: its driven activator already at the solve's value.
    pub fn solved(&self, puzzle: u32, act2: &dyn Fn(u32) -> Option<i32>) -> bool {
        self.puzzles.get(&puzzle).is_some_and(|z| act2(z.drives.0) == Some(z.drives.1))
    }

    /// A game's report that `pillar` shows `face` (its player's press, by its own copy's script), with the ledger's faces (`rotor`) and
    /// activators (`act2`). A same-face report (another game's same press) is the pipe's `dup` before this is asked.
    pub fn press(&mut self, pillar: u32, face: i32, now: f64, rotor: &dyn Fn(u32) -> Option<i32>, act2: &dyn Fn(u32) -> Option<i32>) -> Press {
        let Some(p) = self.pillars.get(&pillar) else { return Press::NotOurs };
        if p.puzzle != 0 && self.solved(p.puzzle, act2) {
            return Press::Refused("solved"); // (every OnActivate checks pillarSolved first)
        }
        if self.busy.get(&pillar).is_some_and(|&t| now < t) {
            return Press::Refused("busy"); // (state busy: OnActivate is empty)
        }
        let cur = rotor(pillar).unwrap_or(p.start);
        if p.next.get(&cur) != Some(&face) {
            return Press::Refused("rule");
        }
        self.busy.insert(pillar, now + TURN_SECS);
        let mut solved = None;
        if let Some(z) = self.puzzles.get(&p.puzzle) {
            let at = |q: u32| if q == pillar { Some(face) } else { self.face(q, rotor) };
            if z.pillars.iter().all(|&q| at(q) == Some(z.solve)) {
                solved = Some(z.drives);
            }
        }
        Press::Step { face, solved }
    }
}

impl Puzzles {
    /// The pilot's pillar table (mq-run round 116, tools/linux/pillar_puzzles.json, read by tools/linux/gym/skill_pillar.py): every
    /// puzzle a solve drives, with its solve face, the activator and the value the solve leaves it at, and each pillar's placed start,
    /// press rule and position. The same reading the server decides presses by (from_model), so the bots press by the server's rule and
    /// target, not a copy of it typed by hand. Keys sorted, so the file is stable.
    pub fn pilot_json(&self, pos: &dyn Fn(u32) -> Option<[f32; 3]>) -> String {
        let mut out = String::from("{\n  \"note\": \"written by server-rs puzzles.rs pilot_json (SK_WRITE_PILLARS=1 cargo test the_catalogues_pillars); do not edit\",\n  \"puzzles\": {");
        for (i, (c, z)) in self.puzzles.iter().enumerate() {
            let mut ps: Vec<u32> = z.pillars.clone();
            ps.sort();
            out += &format!("{}\n    \"{c:08X}\": {{\"solve\": {}, \"drives\": [\"{:08X}\", {}], \"pillars\": {{", if i > 0 { "," } else { "" }, z.solve, z.drives.0, z.drives.1);
            for (j, f) in ps.iter().enumerate() {
                let p = &self.pillars[f];
                let next: Vec<String> = p.next.iter().map(|(a, b)| format!("\"{a}\": {b}")).collect();
                let at = pos(*f).map_or("null".to_string(), |v| format!("[{:.1}, {:.1}, {:.1}]", v[0], v[1], v[2]));
                out += &format!("{}\n      \"{f:08X}\": {{\"start\": {}, \"next\": {{{}}}, \"pos\": {at}}}", if j > 0 { "," } else { "" }, p.start, next.join(", "));
            }
            out += "\n    }}";
        }
        // (round 138) the act-solved puzzles, by their controller: `solve` 0 (each pillar has its own), the controller to use once every
        // pillar shows its face (`act`, its place), what that opens (`drives`, null: the keyhole's own door, read as its face 1) and the item it needs;
        // (r724) and the controller's script (`script`), by which the pilots take the families added in r724 behind PILOT_PILLAR_NOFURN
        let hex = |f: u32| if f == 0 { "null".to_string() } else { format!("\"{f:08X}\"") };
        let at = |f: u32| pos(f).map_or("null".to_string(), |v| format!("[{:.1}, {:.1}, {:.1}]", v[0], v[1], v[2]));
        for (i, (c, z)) in self.acts.iter().enumerate() {
            let drives = z.drives.map_or("null".to_string(), |(d, v)| format!("[\"{d:08X}\", {v}]"));
            out += &format!("{}\n    \"{c:08X}\": {{\"solve\": 0, \"act\": \"{c:08X}\", \"act_pos\": {}, \"drives\": {drives}, \"drives_pos\": {}, \"needs\": {}, \"cell\": {}, \"script\": \"{}\", \"pillars\": {{",
                if i > 0 || !self.puzzles.is_empty() { "," } else { "" }, at(*c), z.drives.map_or("null".to_string(), |(d, _)| at(d)), hex(z.needs), hex(z.cell), z.script);
            for (j, (f, solve)) in z.pillars.iter().enumerate() {
                let p = &self.pillars[f];
                let next: Vec<String> = p.next.iter().map(|(a, b)| format!("\"{a}\": {b}")).collect();
                out += &format!("{}\n      \"{f:08X}\": {{\"start\": {}, \"solve\": {solve}, \"next\": {{{}}}, \"pos\": {}}}", if j > 0 { "," } else { "" }, p.start, next.join(", "), at(*f));
            }
            out += "\n    }}";
        }
        out += "\n  }\n}\n";
        out
    }
}

/// Whether the server holds the pillars (SK_SERVER_PUZZLES=0: off).
pub fn on_by_env() -> bool {
    std::env::var("SK_SERVER_PUZZLES").map_or(true, |v| v != "0")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::papyrus::pex::{Function, Instruction};
    use std::rc::Rc;

    const A: u32 = 0x8E900;
    const B: u32 = 0x8E901;
    const C: u32 = 0x8E902;
    const CONTROLLER: u32 = 0x50FAF;
    const BRIDGE: u32 = 0x4EFBA;

    fn goto(to: &str) -> Instruction {
        Instruction { op: Op::CallMethod, args: vec![Arg::Ident("GotoState".into()), Arg::Ident("self".into()), Arg::Ident("::nonevar".into()), Arg::Str(to.into())] }
    }

    /// dunKarthspirePillarPuzzle's states as its pex has them (round 109's read): 01 -> 02, 02 -> 03, 03 -> 01, busy empty.
    fn karthspire_script() -> Script {
        let mut s = Script::default();
        let f = |code: Vec<Instruction>| Rc::new(Function { name: "onActivate".into(), code, ..Default::default() });
        for (st, to) in [("position01", "position02"), ("position02", "position03"), ("position03", "position01")] {
            s.states.entry(st.into()).or_default().insert("onActivate".into(), f(vec![goto(to)]));
        }
        s.states.entry("busy".into()).or_default().insert("onActivate".into(), f(vec![]));
        s
    }

    fn karthspire() -> Puzzles {
        let next = rotor_rule(&karthspire_script()).expect("a rotor");
        let mut p = Puzzles::default();
        for (f, start) in [(A, 1), (B, 3), (C, 2)] {
            p.pillars.insert(f, Pillar { next: next.clone(), start, puzzle: CONTROLLER });
        }
        p.puzzles.insert(CONTROLLER, Puzzle { pillars: vec![A, B, C], solve: 2, drives: (BRIDGE, 0) });
        p
    }

    #[test]
    fn the_rule_is_the_scripts_own_cycle() {
        let next = rotor_rule(&karthspire_script()).unwrap();
        assert_eq!(next, BTreeMap::from([(1, 2), (2, 3), (3, 1)]));
        assert_eq!(rotor_rule(&Script::default()), None, "no positionNN state: not a rotor");
    }

    #[test]
    fn karthspire_solves_with_a_once_and_b_twice_and_lowers_the_bridge_once() {
        let mut p = karthspire();
        let mut ledger: BTreeMap<u32, i32> = BTreeMap::new();
        let mut bridge: Option<i32> = None;
        let mut t = 0.0;
        let mut press = |p: &mut Puzzles, ledger: &mut BTreeMap<u32, i32>, bridge: &mut Option<i32>, f: u32, face: i32, t: f64| {
            let l = ledger.clone();
            let b = *bridge;
            let r = p.press(f, face, t, &|q| l.get(&q).copied(), &|q| (q == BRIDGE).then_some(b).flatten());
            if let Press::Step { face, solved } = &r {
                ledger.insert(f, *face);
                if let Some((_, v)) = solved {
                    *bridge = Some(*v);
                }
            }
            r
        };
        assert_eq!(press(&mut p, &mut ledger, &mut bridge, A, 2, t), Press::Step { face: 2, solved: None });
        t += 0.5;
        assert_eq!(press(&mut p, &mut ledger, &mut bridge, A, 3, t), Press::Refused("busy"), "a press while it turns");
        assert_eq!(press(&mut p, &mut ledger, &mut bridge, B, 2, t), Press::Refused("rule"), "B at 3 turns to 1, not 2");
        assert_eq!(press(&mut p, &mut ledger, &mut bridge, B, 1, t), Press::Step { face: 1, solved: None });
        t += TURN_SECS;
        assert_eq!(press(&mut p, &mut ledger, &mut bridge, B, 2, t), Press::Step { face: 2, solved: Some((BRIDGE, 0)) }, "A 2, B 2, C 2: solved");
        assert_eq!(bridge, Some(0), "the bridge lowered (placed isOpen 1)");
        t += TURN_SECS;
        assert_eq!(press(&mut p, &mut ledger, &mut bridge, C, 3, t), Press::Refused("solved"), "solved stays solved");
        assert_eq!(press(&mut p, &mut ledger, &mut bridge, A, 3, t + 10.0), Press::Refused("solved"));
        assert_eq!(ledger, BTreeMap::from([(A, 2), (B, 2)]));
    }

    #[test]
    fn a_press_on_c_breaks_the_solve_and_the_cycle_comes_round() {
        let mut p = karthspire();
        let none = |_: u32| None;
        assert_eq!(p.press(C, 3, 0.0, &none, &none), Press::Step { face: 3, solved: None });
        let c3 = |q: u32| (q == C).then_some(3);
        assert_eq!(p.press(C, 1, 5.0, &c3, &none), Press::Step { face: 1, solved: None });
        let c1 = |q: u32| (q == C).then_some(1);
        assert_eq!(p.press(C, 2, 10.0, &c1, &none), Press::Step { face: 2, solved: None }, "A still at 1: not solved");
    }

    #[test]
    fn a_campaign_with_the_bridge_down_is_solved_and_refuses_every_press() {
        let mut p = karthspire();
        let down = |q: u32| (q == BRIDGE).then_some(0);
        assert!(p.solved(CONTROLLER, &down));
        assert_eq!(p.press(A, 2, 0.0, &|_| None, &down), Press::Refused("solved"));
        assert_eq!(p.press(0x1234, 2, 0.0, &|_| None, &down), Press::NotOurs);
    }

    /// Three games through the state pipe: the solve (A once, B twice), a same-moment double press counted once, a press while it turns
    /// refused with the server's face, the bridge's act2 set once, a rejoin's replay carrying every face, and solved staying solved.
    #[test]
    fn three_games_turn_karthspires_pillars_through_the_pipe() {
        use crate::statepipe::{Ctx, Pipe};
        let chg = |subj: u32, v: i32, oseq: u32| format!("rotor {subj:08X} {v} p 00000014 0000003C 000356A6 {oseq}");
        let mut p = Pipe::open(None, 7);
        p.puzzles = Some(karthspire());
        let sets = |o: &[crate::statepipe::Out], cls: &str, subj: u32| o.iter().filter(|x| x.name == "set" && x.payload.starts_with(&format!("{cls} {subj:08X} "))).count();
        // #1 and #2 press A at one moment: both games' copies turned it 1 -> 2; one press
        let (o, l) = p.on_change(1, &chg(A, 2, 1), 1.0, Ctx::default());
        assert_eq!(sets(&o, "rotor", A), 1, "{l}");
        let (o, l) = p.on_change(2, &chg(A, 2, 1), 1.05, Ctx::default());
        assert!(o.iter().all(|x| x.name != "set" || x.to.is_some()), "the second report of the same face is the same press: {l}");
        assert!(l.starts_with("dup"), "{l}");
        // #3 presses A while it turns (its copy at 2 -> 3): refused, told 2
        let (o, l) = p.on_change(3, &chg(A, 3, 1), 1.5, Ctx::default());
        assert!(l.contains("busy"), "{l}");
        assert!(o.iter().any(|x| x.name == "set" && x.to == Some(3) && x.payload.starts_with(&format!("rotor {A:08X} 2 "))), "{o:?}");
        // a press on C from its placed 2 names 3: not refused by the rule, but here #3 names a face C cannot turn to (1)
        let (_, l) = p.on_change(3, &chg(C, 1, 2), 2.0, Ctx::default());
        assert!(l.contains("rule"), "{l}");
        assert_eq!(p.get(0, "rotor", C).map(|e| e.value), Some(2), "the refusal ledgered C's placed face for every game");
        // #2 turns B twice: 3 -> 1, then (past the turn) 1 -> 2, which solves it: the bridge lowered once
        let (_, l) = p.on_change(2, &chg(B, 1, 2), 3.0, Ctx::default());
        assert!(l.starts_with("set"), "{l}");
        let (o, l) = p.on_change(2, &chg(B, 2, 3), 3.0 + TURN_SECS, Ctx::default());
        assert_eq!(sets(&o, "act2", BRIDGE), 1, "the solve drives the bridge: {l}");
        assert_eq!(p.get(0, "act2", BRIDGE).map(|e| e.value), Some(0));
        // solved stays solved: any press refused, and the bridge is not driven again
        let (o, l) = p.on_change(1, &chg(C, 3, 2), 20.0, Ctx::default());
        assert!(l.contains("solved") && sets(&o, "act2", BRIDGE) == 0, "{l}");
        // a rejoin: the replay carries every face and the bridge
        let r = p.replay();
        for (f, v) in [(A, 2), (B, 2), (C, 2)] {
            assert!(r.iter().any(|x| x.payload.starts_with(&format!("rotor {f:08X} {v} "))), "{f:08X} at {v} in the replay");
        }
        assert!(r.iter().any(|x| x.payload.starts_with(&format!("act2 {BRIDGE:08X} 0 "))));
        // SK_SERVER_PUZZLES=0 (no puzzles): the pipe's Latest as before, any face taken
        let mut q = Pipe::open(None, 7);
        let (_, l) = q.on_change(1, &chg(B, 2, 1), 1.0, Ctx::default());
        assert!(l.starts_with("set"), "{l}");
    }

    /// The real data: every pillar the world export has with a pillar script whose pex is a rotor, Karthspire's three in one puzzle
    /// driving 0004EFBA to 0, and Bleak Falls Barrow's pillars (BFBPuzzle01Pillar) held by the same rule with no solve of their own.
    #[test]
    fn the_catalogues_pillars() {
        let Some(home) = std::env::var("HOME").ok() else { return };
        let dir = std::path::PathBuf::from(home).join(".cache/sk-allq/catalog");
        if !dir.join("world.txt").exists() || !dir.join("scripts").is_dir() {
            crate::proofinputs::not_checked("no catalogue (SK_CATALOG, else ~/.cache/sk-allq/catalog)");
            return;
        }
        let mut story = crate::story::Story::load(&dir).expect("the story loads");
        let p = story.puzzles();
        println!("{} pillars, {} puzzles", p.len(), p.puzzles.len());
        let z = p.puzzles.get(&CONTROLLER).expect("Karthspire's puzzle");
        let mut pillars = z.pillars.clone();
        pillars.sort();
        assert_eq!(pillars, vec![A, B, C]);
        assert_eq!((z.solve, z.drives), (2, (BRIDGE, 0)));
        assert_eq!([A, B, C].map(|f| p.pillars[&f].start), [1, 3, 2]);
        assert_eq!(p.pillars[&A].next, BTreeMap::from([(1, 2), (2, 3), (3, 1)]));
        assert!(p.pillars.values().filter(|x| x.puzzle == 0).count() > 0, "the lever-solved pillars (Bleak Falls Barrow's) are held too");
        // (round 138) Bleak Falls Barrow's gate: the three pillars link to lever 000AA8C3, each with its own solveState; the pull opens
        // portcullis 0003B9F1 (placed shut). The claw door's rings link to keyhole 0004E2B9, which needs the golden claw 00039647
        let bfb = p.acts.get(&0xAA8C3).expect("Bleak Falls Barrow's lever puzzle");
        assert_eq!(bfb.pillars, BTreeMap::from([(0xAA8CB, 3), (0xAA8CC, 2), (0xAA8CD, 2)]));
        assert_eq!((bfb.drives, bfb.needs, bfb.cell), (Some((0x3B9F1, 1)), 0, 0x371DE));
        let claw = p.acts.get(&0x4E2B9).expect("Bleak Falls Barrow's claw door");
        assert_eq!(claw.pillars, BTreeMap::from([(0x4E2BA, 2), (0x4E2BB, 3), (0x4E2BC, 1)]));
        assert_eq!((claw.drives, claw.needs), (None, 0x39647));
        assert_eq!(p.pillars[&0x4E2BA].next, BTreeMap::from([(1, 2), (2, 3), (3, 1)]), "the rings turn by the same cycle, held by the server");
        assert_eq!([0x4E2BA, 0x4E2BB, 0x4E2BC].map(|f| p.pillars[&f].start), [3, 1, 2]);
        // (round 364) Skuldafn's North Tower: the side pillars' own faces and the centre's first solve (face 2: `puzzleSolved`), the
        // lever 000AB22B, the gate 000AB231 on the way to door 000A73F7 (placed shut)
        let tower = p.acts.get(&0xAB22B).expect("Skuldafn's North Tower puzzle");
        assert_eq!(tower.pillars, BTreeMap::from([(0xAB223, 2), (0xAB228, 3), (0xAB229, 2)]));
        assert_eq!((tower.drives, tower.needs, tower.cell), (Some((0xAB231, 1)), 0, 0xA0877));
        assert_eq!([0xAB223, 0xAB228, 0xAB229].map(|f| p.pillars[&f].start), [3, 1, 3]);
        assert_eq!(p.pillars[&0xAB223].next, BTreeMap::from([(1, 2), (2, 3), (3, 1)]), "the two-stage pillar turns by the same cycle");
        assert_eq!(tower.script, "dunskuldafnpuzzlecontrolscript");
        // (r724) the North Tower's second puzzle, past the first: lever 000F13B2 (defaultPillarPuzzleLeverNoFurn), its pillars
        // (defaultPuzzlePillarNoFurn) to 1 / 3 / 2 from 2 / 1 / 1, lowering drawbridge 000A751D (placed raised, isOpen 1) before door 000A73F7
        let bridge = p.acts.get(&0xF13B2).expect("Skuldafn's North Tower's second puzzle (r724)");
        assert_eq!(bridge.pillars, BTreeMap::from([(0xA7593, 1), (0xA7596, 3), (0xA7597, 2)]));
        assert_eq!((bridge.drives, bridge.needs, bridge.cell), (Some((0xA751D, 0)), 0, 0xA0877));
        assert_eq!([0xA7593, 0xA7596, 0xA7597].map(|f| p.pillars[&f].start), [2, 1, 1]);
        assert_eq!(bridge.script, "defaultpillarpuzzlelevernofurn");
        assert_eq!(p.acts.get(&0xAA8C3).map(|a| a.script.as_str()), Some("defaultpillarpuzzlelever"), "BFB's lever keeps its family");
        // the families r724 added: every controller of theirs the world export places with pillars linked to it
        let added: Vec<u32> = p.acts.iter().filter(|(_, a)| a.script.ends_with("nofurn")).map(|(c, _)| *c).collect();
        assert!(added.contains(&0xF13B2) && added.contains(&0x85F8C) && added.len() >= 6, "the NoFurn lever and pull-bar puzzles: {added:08X?}");
        // (round 116) the pilot's table is this reading: SK_WRITE_PILLARS=1 writes it, else it must match the checked-in file
        let json = p.pilot_json(&|f| story.ref_pos(f));
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tools/linux/pillar_puzzles.json");
        if std::env::var("SK_WRITE_PILLARS").is_ok_and(|v| v == "1") {
            std::fs::write(&file, &json).expect("write the pilot's pillar table");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap_or_default(), json, "tools/linux/pillar_puzzles.json is stale: SK_WRITE_PILLARS=1 cargo test the_catalogues_pillars");
    }

    #[test]
    fn the_pilots_table_names_each_pillars_start_rule_and_place() {
        let z = karthspire();
        let j = z.pilot_json(&|f| (f == A).then_some([1.0, 2.0, 3.0]));
        assert!(j.contains("\"00050FAF\": {\"solve\": 2, \"drives\": [\"0004EFBA\", 0]"), "{j}");
        assert!(j.contains("\"0008E900\": {\"start\": 1, \"next\": {\"1\": 2, \"2\": 3, \"3\": 1}, \"pos\": [1.0, 2.0, 3.0]}"), "{j}");
        assert!(j.contains("\"0008E901\": {\"start\": 3,") && j.contains("\"pos\": null"), "{j}");
    }

    /// (round 138) an act-solved puzzle in the pilot's table: each pillar's own face, the controller to use, what it opens, the item.
    #[test]
    fn the_pilots_table_names_a_levers_faces_and_what_it_opens() {
        let mut z = karthspire();
        let (lever, gate, p1) = (0xAA8C3, 0x3B9F1, 0xAA8CB);
        z.pillars.insert(p1, Pillar { next: BTreeMap::from([(1, 2), (2, 3), (3, 1)]), start: 1, puzzle: 0 });
        z.acts.insert(lever, Act { pillars: BTreeMap::from([(p1, 3)]), drives: Some((gate, 1)), needs: 0, cell: 0x371DE, script: "defaultpillarpuzzlelever".into() });
        let j = z.pilot_json(&|f| (f == lever).then_some([5002.0, -903.0, -754.0]));
        assert!(j.contains("\"000AA8C3\": {\"solve\": 0, \"act\": \"000AA8C3\", \"act_pos\": [5002.0, -903.0, -754.0], \"drives\": [\"0003B9F1\", 1], \"drives_pos\": null, \"needs\": null, \"cell\": \"000371DE\", \"script\": \"defaultpillarpuzzlelever\""), "{j}");
        assert!(j.contains("\"000AA8CB\": {\"start\": 1, \"solve\": 3, \"next\": {\"1\": 2, \"2\": 3, \"3\": 1}, \"pos\": null}"), "{j}");
        assert!(j.contains("\"00050FAF\": {\"solve\": 2,") && j.contains("}},\n    \"000AA8C3\""), "the act follows the pillar puzzles, comma-joined: {j}");
    }
}
