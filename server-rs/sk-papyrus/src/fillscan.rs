//! (r958, 2026-12-22) The search of a "find matching reference" alias fill: the first candidate, in the candidates' order, that
//! passes the alias's conditions, `find_matching`'s loop without asking every condition of every candidate.
//!
//! Why: WIDragonKilled starts in Whiterun (MQ104) and ten of its aliases each asked 16 conditions of all 12,840 placed actors: 70 ms
//! an alias, 630-660 ms in one pass of the main loop, during which nothing moves on any screen. Nine in ten of the answers did not
//! depend on the candidate or came after one that had already refused it.
//!
//! The same outcomes, exactly. The first candidate is asked the old way (`evaluate`: every fill a condition needs is made there, in
//! the old order). From then on a condition's answer is a function of the candidate alone, so: a condition that does not read the
//! candidate is asked once, and a candidate an OR group has refused is not asked the rest, except for what asking leaves behind (the
//! `conditions_unknown` count, the reference's state entry `GetDead` / `GetInFaction` make: the save writes a row for each).
//! `SK_FILL_LEAN=0`: the old loop. Under debug assertions (the replay profile: every leg replay) and SK_PASS_VERIFY=1 each lean search
//! is followed by the old loop, and the reference, the counts and the state entries must be the same.

use super::*;
use std::rc::Weak;

/// What a condition reads of a placed actor that no script changes. Kept for all of them (`Model::actor_facts`).
#[derive(Clone, Copy)]
struct Facts {
    base: u32,
    npc: Option<Npc>,
    traits: Option<Npc>,
    pos: Option<[f32; 3]>,
}

/// The `actors`' facts, in their order, while `world.refs` is the map they were read from (`Rc::make_mut` on it moves it: the weak
/// link is then dead). The loaders that write `world.npcs` drop them.
#[derive(Clone)]
pub(super) struct ActorFacts {
    of: Weak<BTreeMap<u32, Ref>>,
    all: Rc<Vec<Facts>>,
}

/// How a condition is answered for a candidate after the first.
enum Term<'c> {
    /// It does not read the candidate: its verdict, and whether each asking counts as unknown.
    Fixed { pass: bool, unknown: bool },
    /// `p1`: its first parameter, an alias's reference where it names one.
    Each { c: &'c Condition, p1: u32 },
}

enum Quick {
    Value(f32),
    Unknown,
    Ask, // `condition_value`
}

/// `SK_FILL_LEAN` (r958; default on, `0`: the old loop): read when a model is made (`Model::fill_lean`).
pub(super) fn lean() -> bool {
    std::env::var("SK_FILL_LEAN").map_or(true, |v| v.trim() != "0")
}

/// The functions whose answer does not depend on the subject.
fn subject_free(func: u16) -> bool {
    matches!(func, 18 | 56 | 58 | 59 | 66 | 74 | 84 | 289 | 555 | 576 | 590 | 629)
}

/// The functions `condition_value` always knows, whatever the subject: leaving one out leaves no count out.
fn always_known(func: u16) -> bool {
    matches!(
        func,
        1 | 46 | 47 | 67 | 69 | 70 | 71 | 72 | 80 | 136 | 180 | 181 | 300 | 310 | 353 | 354 | 359 | 360 | 403 | 444 | 476 | 560 | 561 | 562 | 563 | 565 | 566 | 567 | 641 | 650 | 651
    )
}

fn compare(op: u8, v: f32, want: f32) -> bool {
    match op {
        0 => v == want,
        1 => v != want,
        2 => v > want,
        3 => v >= want,
        4 => v < want,
        5 => v <= want,
        _ => true,
    }
}

impl Model {
    /// The first of `candidates` not `taken` that passes `conds`, 0: none.
    pub(super) fn first_match(&mut self, quest: u32, conds: &[Condition], candidates: &[u32], taken: &BTreeSet<u32>) -> u32 {
        if !self.fill_lean {
            return self.first_match_all(quest, conds, candidates, taken);
        }
        let Some(first) = candidates.iter().position(|r| !taken.contains(r)) else { return 0 };
        if self.evaluate(quest, conds, candidates[first]) {
            return candidates[first];
        }
        let from = first + 1;
        if !candidates[from..].iter().any(|r| !taken.contains(r)) {
            return 0;
        }
        let verify = cfg!(debug_assertions) || crate::vm::verify_var_marks();
        let before = verify.then(|| self.conditions_unknown.clone());
        let r = self.first_match_lean(quest, conds, candidates, from, taken);
        if let Some(before) = before {
            let counted = std::mem::replace(&mut self.conditions_unknown, before);
            let left = (self.refs.len(), self.globals.len(), self.world.lists.len());
            let old = self.first_match_all(quest, conds, &candidates[from..], taken);
            assert_eq!(r, old, "SK_FILL_LEAN: a fill of quest {quest:08X} finds the reference the old scan finds");
            assert_eq!(counted, self.conditions_unknown, "SK_FILL_LEAN: a fill of quest {quest:08X} counts the same unknown conditions");
            assert_eq!(left, (self.refs.len(), self.globals.len(), self.world.lists.len()), "SK_FILL_LEAN: a fill of quest {quest:08X} leaves the same entries");
        }
        r
    }

    fn first_match_all(&mut self, quest: u32, conds: &[Condition], candidates: &[u32], taken: &BTreeSet<u32>) -> u32 {
        candidates.iter().copied().find(|r| !taken.contains(r) && self.evaluate(quest, conds, *r)).unwrap_or(0)
    }

    /// The search from candidate `from` on, the one before it asked and refused.
    fn first_match_lean(&mut self, quest: u32, conds: &[Condition], candidates: &[u32], from: usize, taken: &BTreeSet<u32>) -> u32 {
        let terms: Vec<Term> = conds.iter().map(|c| self.term(quest, c, candidates[from - 1])).collect();
        // an OR group nobody passes: every term of it fixed, and refusing
        let mut hopeless = false;
        let mut open = false; // the group has a pass, or a term that reads the candidate
        for (k, t) in terms.iter().enumerate() {
            open |= !matches!(t, Term::Fixed { pass: false, .. });
            if !conds[k].or_next || k + 1 == conds.len() {
                hopeless |= !open;
                open = false;
            }
        }
        let facts = (candidates.len() == self.actors.len() && candidates == self.actors.as_slice()).then(|| self.actor_facts());
        let mut hit = 0;
        let mut tried = 0u64;
        let mut end = candidates.len();
        // (nobody can pass, and no term could be unknown: nothing to ask of anybody)
        if hopeless && !terms.iter().any(|t| matches!(t, Term::Each { c, .. } if !always_known(c.func))) {
            tried = candidates[from..].iter().filter(|r| !taken.contains(r)).count() as u64;
        } else {
            for (i, &r) in candidates.iter().enumerate().skip(from) {
                if taken.contains(&r) {
                    continue;
                }
                tried += 1;
                let f = facts.as_ref().map_or_else(|| self.facts_of(r), |f| f[i]);
                if self.passes(quest, conds, &terms, hopeless, r, &f) {
                    (hit, end) = (r, i + 1);
                    break;
                }
            }
        }
        // what asking every one of them leaves behind
        for (k, t) in terms.iter().enumerate() {
            if tried > 0 && matches!(t, Term::Fixed { unknown: true, .. }) {
                *self.conditions_unknown.entry(conds[k].func).or_insert(0) += tried;
            }
        }
        if terms.iter().any(|t| matches!(t, Term::Each { c, .. } if matches!(c.func, 46 | 71))) {
            self.touch(&candidates[from..end], taken);
        }
        hit
    }

    /// `c`, now that every fill it needs is made (`subject`: a candidate already asked).
    fn term<'c>(&mut self, quest: u32, c: &'c Condition, subject: u32) -> Term<'c> {
        let p1 = if c.use_aliases && c.run_on == 0 { self.fill(quest, c.p1 as i32) } else { c.p1 };
        // (a distance to a reference the world has not placed, the player or a stand-in, is far for everybody)
        let far = c.func == 1 && !self.world.refs.contains_key(&p1);
        if c.run_on == 0 && !subject_free(c.func) && !far {
            return Term::Each { c, p1 };
        }
        let before = self.conditions_unknown.get(&c.func).copied();
        let pass = self.evaluate(quest, std::slice::from_ref(c), subject);
        let unknown = self.conditions_unknown.get(&c.func).copied() != before;
        if unknown {
            match before {
                Some(n) => self.conditions_unknown.insert(c.func, n),
                None => self.conditions_unknown.remove(&c.func),
            };
        }
        Term::Fixed { pass, unknown }
    }

    /// `evaluate` for one candidate, asking no more than the verdict and the counts need.
    fn passes(&mut self, quest: u32, conds: &[Condition], terms: &[Term], hopeless: bool, r: u32, f: &Facts) -> bool {
        let (mut all, mut any) = (!hopeless, false);
        for (k, t) in terms.iter().enumerate() {
            match t {
                Term::Fixed { pass, .. } => any |= pass,
                Term::Each { c, p1 } => {
                    let decided = !all || any;
                    if !decided || !always_known(c.func) {
                        let v = match self.quick(c, *p1, r, f) {
                            Quick::Value(v) => Some(v),
                            Quick::Unknown => {
                                *self.conditions_unknown.entry(c.func).or_insert(0) += 1;
                                None
                            }
                            Quick::Ask => self.condition_value(quest, c, r),
                        };
                        any |= match v {
                            Some(v) => {
                                let want = if c.global != 0 { *self.globals.entry(c.global).or_insert(0.0) } else { c.value };
                                compare(c.op, v, want)
                            }
                            None => true,
                        };
                    }
                }
            }
            if !conds[k].or_next || k + 1 == terms.len() {
                all = all && any;
                any = false;
            }
        }
        all
    }

    /// `condition_value`'s answer for the functions that need no more than the candidate's facts (the same rules, line for line).
    fn quick(&self, c: &Condition, p1: u32, r: u32, f: &Facts) -> Quick {
        let b = |v: bool| Quick::Value(if v { 1.0 } else { 0.0 });
        match c.func {
            1 => match (f.pos, self.world.refs.get(&p1)) {
                (Some(p), Some(o)) => {
                    let (dx, dy, dz) = (p[0] - o.pos[0], p[1] - o.pos[1], p[2] - o.pos[2]);
                    Quick::Value(dz.mul_add(dz, dx.mul_add(dx, dy * dy)).sqrt())
                }
                _ => Quick::Value(1e9),
            },
            46 => b(self.refs.get(&r).is_some_and(|st| st.dead)),
            69 => b(f.traits.is_some_and(|t| t.race == p1)),
            70 => b(f.traits.is_some_and(|t| (t.flags & 0x1) == p1)),
            71 => b(self.refs.get(&r).is_some_and(|st| st.factions.contains_key(&p1))
                || self.world.npc_factions.get(&f.base).is_some_and(|fs| fs.iter().any(|&(fa, rank)| fa == p1 && rank >= 0))
                || self.in_alias_faction(r, p1)),
            72 => b(f.base == p1 || r == p1),
            80 => Quick::Value(f.npc.map_or(1, |n| n.level.max(1)) as f32),
            136 => b(r == p1),
            426 => match f.traits {
                Some(t) if self.voices => match self.world.lists.get(&p1) {
                    Some(l) => b(t.voice != 0 && (t.voice == p1 || l.contains(&t.voice))),
                    None => Quick::Ask, // (asked of the first with a voice, it makes the list's entry)
                },
                _ => Quick::Unknown,
            },
            503 if f.npc.is_none() => Quick::Value(1.0),
            503 => match self.running_packages.get(&r) {
                Some(Some(p)) => b(p.interrupt_flags & 0x200 != 0),
                Some(None) => Quick::Value(1.0),
                None => Quick::Unknown,
            },
            560 => b(self.has_keyword(r, p1) || self.has_keyword(f.base, p1)),
            641 => b(f.npc.is_some_and(|n| n.flags & 0x20 != 0)),
            _ => Quick::Ask,
        }
    }

    /// The state entry `GetDead` and `GetInFaction` make for each reference they are asked of.
    fn touch(&mut self, asked: &[u32], taken: &BTreeSet<u32>) {
        let mut missing = Vec::new();
        if asked.len() > 64 && asked.windows(2).all(|w| w[0] < w[1]) {
            // (ascending: one walk beside the entries)
            let mut have = self.refs.range(asked[0]..).map(|(&k, _)| k).peekable();
            for &r in asked {
                while have.next_if(|&k| k < r).is_some() {}
                if have.peek() != Some(&r) && !taken.contains(&r) {
                    missing.push(r);
                }
            }
        } else {
            missing.extend(asked.iter().copied().filter(|r| !taken.contains(r)));
        }
        for r in missing {
            self.refs.entry(r).or_default();
        }
    }

    fn facts_of(&self, r: u32) -> Facts {
        let base = self.base_of(r);
        Facts { base, npc: self.world.npcs.get(&base).copied(), traits: self.traits(base), pos: self.world.refs.get(&r).map(|x| x.pos) }
    }

    fn actor_facts(&mut self) -> Rc<Vec<Facts>> {
        if let Some(k) = &self.actor_facts {
            if k.all.len() == self.actors.len() && std::ptr::eq(k.of.as_ptr(), Rc::as_ptr(&self.world.refs)) {
                return k.all.clone();
            }
        }
        let all = Rc::new(self.actors.iter().map(|&r| self.facts_of(r)).collect::<Vec<_>>());
        self.actor_facts = Some(ActorFacts { of: Rc::downgrade(&self.world.refs), all: all.clone() });
        all
    }

    /// Reads the placed actors' facts now (the server's start: the first search then does not pay for it in a pass).
    pub fn warm_fills(&mut self) {
        if self.fill_lean {
            self.actor_facts();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q: u32 = 0x999;
    const FUNCS: [u16; 47] = [
        1, 18, 46, 47, 56, 58, 59, 66, 67, 69, 70, 71, 72, 74, 80, 84, 136, 180, 181, 258, 259, 261, 300, 310, 353, 354, 359, 360, 365, 403, 426, 444, 449, 476, 503, 555, 560, 561, 562, 563, 565, 566,
        567, 576, 580, 641, 9999,
    ];

    struct Lcg(u64);
    impl Lcg {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % n
        }
        fn one(&mut self, v: &[u32]) -> u32 {
            v[self.below(v.len())]
        }
    }

    fn world(g: &mut Lcg) -> Model {
        let mut m = Model::default();
        let n = 90;
        for i in 0..n {
            let (r, base) = (0x1000 + i, 0x2000 + g.below(40) as u32);
            Rc::make_mut(&mut m.world.types).insert(r, "ACHR".into());
            Rc::make_mut(&mut m.world.refs).insert(r, Ref { base, cell: 0x300 + g.below(4) as u32, pos: [g.below(9000) as f32, g.below(9000) as f32, 0.0], ..Default::default() });
            m.refs_by_base.entry(base).or_default().push(r);
            m.actors.push(r);
            match g.below(6) {
                0 => m.refs.entry(r).or_default().dead = true,
                1 => _ = m.refs.entry(r).or_default().factions.insert(0x500 + g.below(4) as u32, 0),
                2 => _ = m.running_packages.insert(r, None),
                _ => {}
            }
        }
        for b in 0..36 {
            let base = 0x2000 + b; // (the last four are no NPC)
            m.world.npcs.insert(base, Npc { level: g.below(4) as i32, race: 0x600 + g.below(3) as u32, flags: g.below(64) as u32, voice: 0x700 * g.below(2) as u32, tmpl: 0x2000 + g.below(40) as u32, tmpl_flags: (g.below(4) == 0) as u32, ..Default::default() });
            m.world.npc_factions.insert(base, vec![(0x500 + g.below(4) as u32, g.below(3) as i32 - 1)]);
            m.world.keywords.insert(base, vec![0x800 + g.below(3) as u32]);
        }
        for c in 0..4 {
            Rc::make_mut(&mut m.world.cells).insert(0x300 + c, CellData { location: 0x900 + c, interior: c % 2 == 0, world: 0x3C, ..Default::default() });
            Rc::make_mut(&mut m.world.types).insert(0x900 + c, "LCTN".into());
            m.world.keywords.insert(0x900 + c, vec![0x800 + c % 3]);
        }
        m.voices = g.below(5) != 0;
        m.placeholder_fills = g.below(2) == 0;
        if g.below(2) == 0 {
            m.event = Some(StoryEvent { ty: "KILL".into(), forms: (0..3).map(|k| (member(k), 0x1000 + k * 7)).collect(), ..Default::default() });
        }
        m
    }

    fn conditions(g: &mut Lcg) -> Vec<Condition> {
        (0..1 + g.below(7))
            .map(|_| {
                let ids = [0x500, 0x501, 0x600, 0x601, 0x700, 0x800, 0x801, 0x900, 0x901, 0x300, 0x3C, 0, 1, 0x14, 0x1000, 0x1010, 0x2003, 0x2004];
                Condition {
                    func: FUNCS[g.below(FUNCS.len())],
                    op: g.below(6) as u8,
                    or_next: g.below(3) == 0,
                    use_aliases: g.below(8) == 0,
                    value: [0.0, 1.0, 1.0, 3000.0][g.below(4)],
                    global: if g.below(12) == 0 { 0xA00 + g.below(3) as u32 } else { 0 },
                    p1: if g.below(4) == 0 { g.below(5) as u32 } else { g.one(&ids) },
                    p2: g.one(&ids),
                    run_on: [0, 0, 0, 0, 0, 0, 1, 2, 5, 7][g.below(10)],
                    reference: 0x1000 + g.below(90) as u32,
                    p3: g.below(5) as i32,
                    ..Default::default()
                }
            })
            .collect()
    }

    #[test]
    fn r958_the_lean_search_is_the_old_scan_whatever_the_conditions() {
        let mut g = Lcg(958);
        let mut hits = 0;
        for round in 0..3000 {
            let mut lean = world(&mut g);
            // five aliases, so that a condition's alias (its parameter, or its run-on) is filled while another is searched
            for a in 0..5 {
                let c = conditions(&mut g);
                lean.bindings.entry(Q).or_default().conditions.insert(a, c);
            }
            let mut old = lean.clone();
            (lean.fill_lean, old.fill_lean) = (true, false);
            for a in 0..5 {
                assert_eq!(lean.fill(Q, a), old.fill(Q, a), "round {round}, alias {a}");
            }
            assert_eq!(lean.quests[&Q].fills, old.quests[&Q].fills, "round {round}");
            assert_eq!(lean.conditions_unknown, old.conditions_unknown, "round {round}");
            assert_eq!(lean.failed_by, old.failed_by, "round {round}");
            assert_eq!(lean.globals, old.globals, "round {round}");
            assert!(lean.refs.keys().eq(old.refs.keys()), "round {round}: the state entries");
            hits += old.fills_by_kind.get("conditions").copied().unwrap_or(0);
        }
        assert!(hits > 1000, "the searches find something: {hits}");
    }

    #[test]
    fn r958_the_actors_facts_follow_the_world() {
        let mut g = Lcg(1);
        let mut m = world(&mut g);
        m.warm_fills();
        let c = |x: f32| vec![Condition { func: 1, op: 4, p1: 0x1000, value: x, ..Default::default() }, Condition { func: 353, value: 1.0, ..Default::default() }];
        for r in 0x1001..0x1000 + 90 {
            Rc::make_mut(&mut m.world.refs).get_mut(&r).unwrap().pos = [1e6, 0.0, 0.0];
        }
        m.bindings.entry(Q).or_default().conditions.insert(1, c(10.0));
        m.quests.entry(Q).or_default().fills.insert(0, 0x1000);
        assert_eq!(m.first_match(Q, &c(10.0), &m.actors.clone(), &BTreeSet::from([0x1000])), 0, "nobody is near once they are moved");
        let there = m.world.refs[&0x1000].pos;
        Rc::make_mut(&mut m.world.refs).get_mut(&0x1030).unwrap().pos = there;
        assert_eq!(m.first_match(Q, &c(10.0), &m.actors.clone(), &BTreeSet::from([0x1000])), 0x1030, "but the one put beside it");
    }
}
