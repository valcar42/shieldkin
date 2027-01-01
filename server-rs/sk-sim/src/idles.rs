//! The game's idles as data (tools/re/idle_export.py writes `idles.txt` into the catalog; format and the engine's rules:
//! docs/re/IDLES.md): the IDLE tree with each idle's conditions, the IDLM idle markers, and Eat's default-food list.
//! For the Eat and UseIdleMarker procedures. World data: loaded once per process; `digest` belongs in the identity of
//! whatever world uses it.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Cond {
    pub op: u8,
    /// the comparison value: a float, or a global's form when `op & 0x04`
    pub value: f32,
    pub value_form: u32,
    pub func: u16,
    pub p1: u32,
    pub p2: u32,
    pub run: u32,
    pub reference: u32,
    pub p3: i32,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Idle {
    pub form: u32,
    pub edid: String,
    /// the tree: the parent idle and the previous sibling (0 = none); selection walks children in sibling order
    pub parent: u32,
    pub prev: u32,
    /// IDLE DATA flags (raw; IDLES.md: the community names, not decompiled)
    pub flags: u8,
    pub loop_min: u8,
    pub loop_max: u8,
    pub group: u8,
    pub delay: u16,
    /// the behaviour graph file and the animation event the idle sends
    pub graph: String,
    pub event: String,
    /// the length of the clip the idle's event starts (the behaviour graph's join, IDLES.md "Event to clip"; None where
    /// the event has no transition in any graph: code-driven), the clip, and how it was found (graph / actor / name)
    pub clip_secs: Option<f32>,
    pub clip_file: String,
    pub via: String,
    pub conds: Vec<Cond>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Marker {
    pub form: u32,
    pub edid: String,
    /// IDLF: 0x01 run in sequence (else random), 0x04 do once: the bits the picker reads (IDLES.md); the rest are kept
    pub flags: u8,
    pub timer: f32,
    pub idles: Vec<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct Idles {
    pub idles: BTreeMap<u32, Idle>,
    pub markers: BTreeMap<u32, Marker>,
    /// DOBJ: every default object by its key (EPDF = Eat's default food list)
    pub defaults: BTreeMap<String, u32>,
    /// form list -> its entries in order, with each entry's record type ("ALCH", "INGR" ...)
    pub lists: BTreeMap<u32, Vec<(u32, String)>>,
    pub digest: u64,
}

thread_local! {
    static TEST_IDLES: std::cell::RefCell<Option<std::sync::Arc<Idles>>> = const { std::cell::RefCell::new(None) };
}

fn hex(v: &str) -> u32 {
    u32::from_str_radix(v, 16).unwrap_or(0)
}

impl Idles {
    pub fn parse(text: &str) -> Idles {
        let mut r = Idles::default();
        for line in text.lines() {
            let w: Vec<&str> = line.split(' ').collect();
            let kv = |k: &str| w.iter().find_map(|x| x.strip_prefix(k)).unwrap_or("");
            match w.first().copied() {
                Some("I") if w.len() >= 3 => {
                    let (lo, hi) = kv("loop=").split_once(',').unwrap_or(("0", "0"));
                    let i = Idle {
                        form: hex(w[1]),
                        edid: w[2].to_string(),
                        parent: hex(kv("parent=")),
                        prev: hex(kv("prev=")),
                        flags: u8::from_str_radix(kv("flags="), 16).unwrap_or(0),
                        loop_min: lo.parse().unwrap_or(0),
                        loop_max: hi.parse().unwrap_or(0),
                        group: kv("group=").parse().unwrap_or(0),
                        delay: kv("delay=").parse().unwrap_or(0),
                        graph: kv("graph=").to_string(),
                        event: kv("event=").to_string(),
                        clip_secs: kv("clip=").parse().ok(),
                        clip_file: kv("clipfile=").to_string(),
                        via: kv("via=").to_string(),
                        conds: Vec::new(),
                    };
                    r.idles.insert(i.form, i);
                }
                Some("C") if w.len() >= 3 => {
                    let v = kv("value=");
                    let op = u8::from_str_radix(kv("op="), 16).unwrap_or(0);
                    let c = Cond {
                        op,
                        value: if op & 4 != 0 { 0.0 } else { v.parse().unwrap_or(0.0) },
                        value_form: if op & 4 != 0 { hex(v) } else { 0 },
                        func: kv("func=").parse().unwrap_or(0),
                        p1: hex(kv("p1=")),
                        p2: hex(kv("p2=")),
                        run: kv("run=").parse().unwrap_or(0),
                        reference: hex(kv("ref=")),
                        p3: kv("p3=").parse().unwrap_or(0),
                    };
                    if let Some(i) = r.idles.get_mut(&hex(w[1])) {
                        i.conds.push(c);
                    }
                }
                Some("M") if w.len() >= 3 => {
                    let m = Marker { form: hex(w[1]), edid: w[2].to_string(), flags: u8::from_str_radix(kv("flags="), 16).unwrap_or(0), timer: kv("timer=").parse().unwrap_or(0.0), idles: kv("idles=").split(',').filter(|x| !x.is_empty()).map(hex).collect() };
                    r.markers.insert(m.form, m);
                }
                Some("D") if w.len() >= 3 => {
                    r.defaults.insert(w[1].to_string(), hex(w[2]));
                }
                Some("F") if w.len() >= 5 => {
                    r.lists.entry(hex(w[1])).or_default().push((hex(w[3]), w[4].to_string()));
                }
                _ => {}
            }
        }
        r.digest = xxhash_rust::xxh3::xxh3_64(text.as_bytes());
        r
    }

    /// (r891) The idles the sim's procedures read: this thread's test data (`set_for_test`), else `installed()`.
    pub fn for_sim() -> std::sync::Arc<Idles> {
        TEST_IDLES.with(|t| t.borrow().clone()).unwrap_or_else(Idles::installed)
    }

    /// (r891) A test's own idles on this thread (None: the catalog's again).
    pub fn set_for_test(i: Option<Idles>) {
        TEST_IDLES.with(|t| *t.borrow_mut() = i.map(std::sync::Arc::new));
    }

    /// idles.txt from this machine's catalog, once (empty where there is none).
    pub fn installed() -> std::sync::Arc<Idles> {
        static I: std::sync::OnceLock<std::sync::Arc<Idles>> = std::sync::OnceLock::new();
        I.get_or_init(|| {
            let text = crate::races::catalog_dirs().into_iter().find_map(|d| std::fs::read_to_string(d.join("idles.txt")).ok());
            std::sync::Arc::new(text.map(|t| Idles::parse(&t)).unwrap_or_default())
        })
        .clone()
    }

    /// An idle's children in the order idle selection walks them (the sibling chain: the child whose `prev` is 0
    /// first, then the one whose `prev` is it, and so on).
    pub fn children(&self, parent: u32) -> Vec<u32> {
        let kids: Vec<&Idle> = self.idles.values().filter(|i| i.parent == parent).collect();
        let mut out = Vec::with_capacity(kids.len());
        let mut prev = 0u32;
        while let Some(k) = kids.iter().find(|i| i.prev == prev && !out.contains(&i.form)) {
            out.push(k.form);
            prev = k.form;
        }
        // (any left out of the chain, by form id, after it)
        out.extend(kids.iter().map(|i| i.form).filter(|f| !out.contains(f)).collect::<Vec<_>>());
        out
    }

    /// (r891) The idles of `list` (an IDLM's IDLA, in order) whose own conditions and their parents' pass (`BGSIdleCollection`
    /// `+0x1978F0`, IDLES.md "UseIdleMarker"), each condition judged by `judge` (None: a function the caller cannot judge, which makes
    /// the idle not eligible: the server never plays an idle it could not have chosen). Each list combines as the engine's
    /// `TESCondition::IsTrue` (a run of OR items closes with the next item into a group; the groups are ANDed).
    pub fn eligible(&self, list: &[u32], judge: &mut dyn FnMut(&Cond) -> Option<bool>) -> Vec<u32> {
        let mut out = Vec::new();
        'idle: for &f in list {
            let mut at = f;
            for _ in 0..32 {
                let Some(i) = self.idles.get(&at) else {
                    if at == f {
                        continue 'idle; // (not in the data)
                    }
                    break;
                };
                if cond_list_true(&i.conds, judge) != Some(true) {
                    continue 'idle;
                }
                if i.parent == 0 || i.parent == at {
                    break;
                }
                at = i.parent;
            }
            out.push(f);
        }
        out
    }

    /// Eat's default food list (DOBJ EPDF: DefaultObjectManager +0xB0, kEatPackageDefaultFood) with each entry's type.
    pub fn eat_foods(&self) -> &[(u32, String)] {
        self.defaults.get("EPDF").and_then(|f| self.lists.get(f)).map_or(&[], |v| v.as_slice())
    }
}

/// (r891) A condition list as `TESCondition::IsTrue` combines it (`ai::conditions::list_true_with`'s rule): None when the result hangs
/// on an item `judge` cannot judge.
pub fn cond_list_true(conds: &[Cond], judge: &mut dyn FnMut(&Cond) -> Option<bool>) -> Option<bool> {
    let (mut group, mut unknown) = (Some(false), false);
    for c in conds {
        if group != Some(true) {
            match judge(c) {
                Some(true) => group = Some(true),
                Some(false) => {}
                None => {
                    if group == Some(false) {
                        group = None;
                    }
                }
            }
        }
        if c.op & 0x01 != 0 {
            continue; // (OR: the group stays open)
        }
        match std::mem::replace(&mut group, Some(false)) {
            Some(false) => return Some(false),
            Some(true) => {}
            None => unknown = true,
        }
    }
    if unknown {
        None
    } else {
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_tree_markers_and_the_food_list() {
        let t = "I 000640FF EatingRoot parent=0010DE0F prev=000F5077 flags=00 loop=0,0 group=9 delay=0 graph=actors/character/behaviors/0_master.hkx event=- clip=-\n\
I 00064100 idleEatingStandingStart parent=000640FF prev=02011E20 flags=00 loop=0,0 group=0 delay=0 graph=g event=idleEatingStandingStart clip=-\n\
I 02011E20 idleEatingStandingStart_VampireMeat parent=000640FF prev=00000000 flags=00 loop=0,0 group=114 delay=0 graph=g event=e clip=2.5 clipfile=meshes/actors/character/animations/a.hkx via=graph\n\
C 02011E20 0 op=00 value=1 func=72 p1=00012345 p2=00000000 run=1 ref=00000000 p3=-1\n\
M 000173B7 TG00IdleSellMarker flags=18 timer=0 idles=00089974\n\
D EPDF 00024048\nF 00024048 EatPackageDefaultFood 00064B3D ALCH\nF 00024048 EatPackageDefaultFood 00064B42 ALCH\n";
        let i = Idles::parse(t);
        assert_eq!(i.children(0x640FF), vec![0x2011E20, 0x64100]);
        assert_eq!(i.idles[&0x2011E20].conds[0].func, 72);
        assert_eq!(i.idles[&0x2011E20].clip_secs, Some(2.5));
        assert_eq!((i.idles[&0x2011E20].clip_file.as_str(), i.idles[&0x2011E20].via.as_str()), ("meshes/actors/character/animations/a.hkx", "graph"));
        assert_eq!(i.idles[&0x64100].clip_secs, None);
        assert_eq!(i.markers[&0x173B7].idles, vec![0x89974]);
        assert_eq!(i.eat_foods(), &[(0x64B3D, "ALCH".to_string()), (0x64B42, "ALCH".to_string())]);
    }

    #[test]
    fn r891_eligible_idles_judge_their_own_and_their_parents_conditions() {
        let t = "I 00000010 Root parent=00000000 prev=00000000 flags=00 loop=0,0 group=0 delay=0 graph=g event=- clip=-\n\
I 00000011 A parent=00000010 prev=00000000 flags=00 loop=0,0 group=0 delay=0 graph=g event=idleA clip=3\n\
I 00000012 B parent=00000010 prev=00000011 flags=00 loop=0,0 group=0 delay=0 graph=g event=idleB clip=-\n\
I 00000013 C parent=00000010 prev=00000012 flags=00 loop=0,0 group=0 delay=0 graph=g event=idleC clip=-\n\
C 00000011 0 op=00 value=0 func=102 p1=00000000 p2=00000000 run=0 ref=00000000 p3=-1\n\
C 00000012 0 op=01 value=1 func=102 p1=00000000 p2=00000000 run=0 ref=00000000 p3=-1\n\
C 00000012 1 op=00 value=1 func=103 p1=00000000 p2=00000000 run=0 ref=00000000 p3=-1\n\
C 00000013 0 op=00 value=1 func=365 p1=00000000 p2=00000000 run=0 ref=00000000 p3=-1\n";
        let i = Idles::parse(t);
        // IsTorchOut / IsShieldOut are 0 here; IsChild (365) is not judged
        let mut judge = |c: &Cond| match c.func {
            102 | 103 => Some(crate::ai::conditions::compare((c.op & 0xE0) >> 5, 0.0, c.value)),
            _ => None,
        };
        assert_eq!(i.eligible(&[0x11, 0x12, 0x13, 0x99], &mut judge), vec![0x11], "A passes; B's OR group is false; C hangs on IsChild; 0x99 is unknown");
        let mut root_false = |c: &Cond| Some(c.func != 102);
        assert!(i.eligible(&[0x11], &mut root_false).is_empty());
    }
}
