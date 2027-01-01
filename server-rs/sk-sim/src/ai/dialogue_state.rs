//! The state a dialogue line needs, derived from its own conditions (the quest's dialogue conditions and the info's): which quest
//! stages, done stages, running and completed quests, globals, items, factions and quest variables make the line's conditions true
//! (`derive`), and which make one condition group false while the rest hold (`negate`). Pure data: the dialogue lab
//! (server-rs/src/dialoguelab.rs) applies it to the server's model headless; a later in-game run applies the same `Want` to jump the
//! bots to each conversation's place and state.
//!
//! The condition list is the engine's (conditions.rs `list_true`): runs of OR items close with the next item into one group, the groups
//! are ANDed. To make a list true, each group needs one true item: the first item of the group that the lab can set (`settable`). To
//! make a group false, every item of it must be false. What the lab cannot set (the time of day, the weather, a random roll, the
//! player's race) is left as the world has it and listed (`Want::unsettable`), so a line that stays unreachable says why.
use super::conditions::{FormId, Item};
use std::collections::{BTreeMap, BTreeSet};

/// The player's reference.
pub const PLAYER: FormId = 0x14;

/// Who a condition reads, as the dialogue rules call it: the speaker is the subject, the player the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    Speaker,
    Player,
    Ref(FormId),
}

/// A numeric constraint the comparison puts on a function's value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub lo: f64,
    pub hi: f64,
}

impl Range {
    pub const ANY: Range = Range { lo: f64::NEG_INFINITY, hi: f64::INFINITY };
    fn and(self, o: Range) -> Range {
        Range { lo: self.lo.max(o.lo), hi: self.hi.min(o.hi) }
    }
    pub fn empty(&self) -> bool {
        self.lo > self.hi
    }
    /// The value to set: the smallest whole number in range (stages, counts and ranks are whole), else its low end.
    pub fn pick(&self) -> f64 {
        if self.lo == f64::NEG_INFINITY {
            return if self.hi >= 0.0 { 0.0 } else { self.hi.floor() };
        }
        let c = self.lo.ceil();
        if c <= self.hi {
            c
        } else {
            self.lo
        }
    }
}

/// The op that is true exactly where `op` is false.
fn negated(op: u8) -> Option<u8> {
    Some(match op {
        0 => 1,
        1 => 0,
        2 => 5,
        3 => 4,
        4 => 3,
        5 => 2,
        _ => return None,
    })
}

/// `compare`'s op as the range of values for which it is true (`want` true) or false. Whole-valued functions use steps of 1.
fn range_of(op: u8, v: f64, want: bool) -> Option<Range> {
    let op = if want { op } else { negated(op)? };
    Some(match op {
        0 => Range { lo: v, hi: v },
        1 => {
            // != v: one step above (below for the largest)
            Range { lo: v + 1.0, hi: f64::INFINITY }
        }
        2 => Range { lo: v + 1.0, hi: f64::INFINITY },
        3 => Range { lo: v, hi: f64::INFINITY },
        4 => Range { lo: f64::NEG_INFINITY, hi: v - 1.0 },
        5 => Range { lo: f64::NEG_INFINITY, hi: v },
        _ => return None,
    })
}

/// What one condition item asks of the world.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// GetIsID (72) on the speaker: the speaker's base is (or is not) this NPC
    Speaker { base: FormId, is: bool },
    /// GetIsAliasRef (566) on the speaker: the speaker fills (or does not fill) the alias of the line's quest
    AliasSpeaker { quest: FormId, alias: u32, is: bool },
    /// GetStage (58)
    Stage { quest: FormId, range: Range },
    /// GetStageDone (59)
    StageDone { quest: FormId, stage: u16, done: bool },
    /// GetQuestRunning (56)
    Running { quest: FormId, on: bool },
    /// GetQuestCompleted (543)
    Completed { quest: FormId, on: bool },
    /// GetGlobalValue (74)
    Global { global: FormId, range: Range },
    /// GetItemCount (47)
    Items { holder: Holder, item: FormId, range: Range },
    /// GetInFaction (71): rank >= 0, or not in it (-1); GetFactionRank (73): the rank
    Faction { holder: Holder, faction: FormId, range: Range },
    /// GetVMQuestVariable (629): a quest script's variable
    QuestVar { quest: FormId, name: String, range: Range },
    /// Where a reference is: GetInCell (67), GetInWorldspace (310), IsInInterior (300), GetInCurrentLoc (359). The lab picks a cell
    /// of the world data that meets every place fact of the holder.
    Place { holder: Holder, place: Place, is: bool },
    /// GetPCIsSex (131): the player's sex (0 male, 1 female)
    PcSex { female: bool },
    /// What the speaker is, where the line names no speaker: GetIsVoiceType (426), GetIsRace (69), GetIsSex (70) on the speaker. The
    /// lab picks a placed NPC that has (or has not) it.
    SpeakerIs { what: Trait, is: bool },
    /// GetMapMarkerVisible (491) on a named marker reference: 0 hidden, 1 visible, 2 visible and travel (the player's map)
    Marker { marker: FormId, range: Range },
    /// GetIsCurrentWeather (149): the sky's current weather is (or is not) this WTHR / in this FLST
    Weather { form: FormId, is: bool },
    /// IsPleasant (266): the sky's pleasant share
    Pleasant { range: Range },
    /// GetPCIsRace (130), GetIsRace (69) on the player: the player's race is (or is not) this one
    PcRace { race: FormId, is: bool },
}

/// A speaker trait.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Trait {
    /// a VTYP, or a FLST of them
    Voice(FormId),
    Race(FormId),
    Female(bool),
}

/// A place fact's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    Cell(FormId),
    Worldspace(FormId),
    Interior,
    Location(FormId),
}

/// The holder a condition item reads (`item_true`'s run-on): None when it is not a reference the lab can set.
fn holder(it: &Item) -> Option<Holder> {
    let swap = it.op_flags & super::conditions::flag::SWAP != 0;
    let h = match it.run_on {
        0 => Holder::Speaker,
        1 => Holder::Player,
        2 if it.reference == PLAYER => Holder::Player,
        2 if it.reference != 0 => Holder::Ref(it.reference),
        _ => return None,
    };
    Some(match (swap, h) {
        (true, Holder::Speaker) => Holder::Player,
        (true, Holder::Player) => Holder::Speaker,
        (_, h) => h,
    })
}

/// The fact that makes `it` true (`want`) or false, for the line of quest `quest`; None: the lab cannot set it (the world decides).
pub fn fact(it: &Item, quest: FormId, want: bool) -> Option<Fact> {
    use super::conditions::flag;
    if it.op_flags & (flag::GLOBAL | flag::ALIASES | flag::PACKAGE_DATA) != 0 {
        return None; // compared with a global's value, or a parameter resolved through an alias / package: not derived yet
    }
    let v = f32::from_bits(it.value_bits) as f64;
    let r = range_of(it.op(), v, want)?;
    // a boolean function compared with a number: the truth value (1 or 0) the comparison wants (`compare` on each; both: true)
    let opx = if want { it.op() } else { negated(it.op())? };
    let truth = |_: Range| -> Option<bool> {
        let (t, f) = (super::conditions::compare(opx, 1.0, v as f32), super::conditions::compare(opx, 0.0, v as f32));
        match (t, f) {
            (true, _) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    };
    match it.func {
        72 if holder(it) == Some(Holder::Speaker) => Some(Fact::Speaker { base: it.p1, is: truth(r)? }),
        566 if holder(it) == Some(Holder::Speaker) && quest != 0 => Some(Fact::AliasSpeaker { quest, alias: it.p1, is: truth(r)? }),
        58 => Some(Fact::Stage { quest: it.p1, range: Range { lo: r.lo.max(0.0), hi: r.hi } }).filter(|f| !matches!(f, Fact::Stage { range, .. } if range.empty())),
        59 => Some(Fact::StageDone { quest: it.p1, stage: it.p2 as u16, done: truth(r)? }),
        56 => Some(Fact::Running { quest: it.p1, on: truth(r)? }),
        543 => Some(Fact::Completed { quest: it.p1, on: truth(r)? }),
        74 => Some(Fact::Global { global: it.p1, range: r }),
        47 => Some(Fact::Items { holder: holder(it)?, item: it.p1, range: Range { lo: r.lo.max(0.0), hi: r.hi } }),
        71 => {
            let on = truth(r)?;
            Some(Fact::Faction { holder: holder(it)?, faction: it.p1, range: if on { Range { lo: 0.0, hi: f64::INFINITY } } else { Range { lo: -1.0, hi: -1.0 } } })
        }
        73 => Some(Fact::Faction { holder: holder(it)?, faction: it.p1, range: r }),
        // GetVMQuestVariable (629) and GetVMScriptVariable (630, a reference's script): the form's variable by name
        629 | 630 if !it.text.is_empty() => Some(Fact::QuestVar { quest: it.p1, name: it.text.as_str().to_ascii_lowercase(), range: r }),
        // the place facts: a reference other than the player (whose place is its game's)
        67 | 310 | 300 | 359 => {
            let h = holder(it).filter(|h| *h != Holder::Player)?;
            let place = match it.func {
                67 if it.p2 == 0 => Place::Cell(it.p1),
                310 => Place::Worldspace(it.p1),
                300 => Place::Interior,
                359 => Place::Location(it.p1),
                _ => return None,
            };
            Some(Fact::Place { holder: h, place, is: truth(r)? })
        }
        131 => {
            let t = truth(r)?;
            Some(Fact::PcSex { female: (it.p1 == 1) == t })
        }
        130 => Some(Fact::PcRace { race: it.p1, is: truth(r)? }),
        426 if holder(it) == Some(Holder::Speaker) => Some(Fact::SpeakerIs { what: Trait::Voice(it.p1), is: truth(r)? }),
        69 if holder(it) == Some(Holder::Speaker) => Some(Fact::SpeakerIs { what: Trait::Race(it.p1), is: truth(r)? }),
        70 if holder(it) == Some(Holder::Speaker) => Some(Fact::SpeakerIs { what: Trait::Female(it.p1 == 1), is: truth(r)? }),
        491 => match holder(it)? {
            Holder::Ref(m) => Some(Fact::Marker { marker: m, range: r }),
            _ => None,
        },
        149 => Some(Fact::Weather { form: it.p1, is: truth(r)? }),
        266 => Some(Fact::Pleasant { range: r }),
        69 if holder(it) == Some(Holder::Player) => Some(Fact::PcRace { race: it.p1, is: truth(r)? }),
        _ => None,
    }
}

/// Whether the lab can set what `it` reads.
pub fn settable(it: &Item, quest: FormId) -> bool {
    fact(it, quest, true).is_some() && fact(it, quest, false).is_some()
}

/// The list's OR groups (each a run of OR items closed by the next item), as item indices.
pub fn groups(items: &[Item]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for (k, it) in items.iter().enumerate() {
        cur.push(k);
        if !it.is_or() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The state a set of facts asks for, merged: ranges intersected; a contradiction is recorded, never silently dropped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Want {
    pub speaker: Option<FormId>,
    pub not_speakers: BTreeSet<FormId>,
    pub alias_speaker: Option<(FormId, u32)>,
    pub not_alias: BTreeSet<(FormId, u32)>,
    pub stages: BTreeMap<FormId, Range>,
    pub done: BTreeMap<(FormId, u16), bool>,
    pub running: BTreeMap<FormId, bool>,
    pub completed: BTreeMap<FormId, bool>,
    pub globals: BTreeMap<FormId, Range>,
    pub items: BTreeMap<(Holder, FormId), Range>,
    pub factions: BTreeMap<(Holder, FormId), Range>,
    pub quest_vars: BTreeMap<(FormId, String), Range>,
    /// where each holder must (true) or must not (false) be
    pub places: BTreeMap<(Holder, Place), bool>,
    pub pc_female: Option<bool>,
    pub pc_race: Option<FormId>,
    pub pc_not_races: BTreeSet<FormId>,
    pub markers: BTreeMap<FormId, Range>,
    /// what the speaker must (true) or must not (false) be, where no speaker is named
    pub speaker_traits: BTreeMap<Trait, bool>,
    pub weather: Option<(FormId, bool)>,
    pub pleasant: Option<Range>,
    /// condition functions the lab cannot set, left as the world has them: (func, run-on)
    pub unsettable: BTreeSet<(u16, u32)>,
    /// facts that contradict each other (the line cannot be reached with these conditions as derived)
    pub conflicts: Vec<String>,
}

/// A range narrowed by another; an empty intersection is a conflict (kept, the range unchanged).
fn narrow<K: Ord>(m: &mut BTreeMap<K, Range>, k: K, r: Range, what: String, conflicts: &mut Vec<String>) {
    let e = m.entry(k).or_insert(Range::ANY);
    let n = e.and(r);
    if n.empty() {
        conflicts.push(what);
    } else {
        *e = n;
    }
}

impl Want {
    pub fn add(&mut self, f: &Fact) {
        match f {
            Fact::Speaker { base, is: true } => {
                if self.speaker.is_some_and(|s| s != *base) || self.not_speakers.contains(base) {
                    self.conflicts.push(format!("speaker {base:08X}"));
                } else {
                    self.speaker = Some(*base);
                }
            }
            Fact::Speaker { base, is: false } => {
                if self.speaker == Some(*base) {
                    self.conflicts.push(format!("not speaker {base:08X}"));
                } else {
                    self.not_speakers.insert(*base);
                }
            }
            Fact::AliasSpeaker { quest, alias, is: true } => {
                if self.alias_speaker.is_some_and(|a| a != (*quest, *alias)) || self.not_alias.contains(&(*quest, *alias)) {
                    self.conflicts.push(format!("alias speaker {quest:08X}:{alias}"));
                } else {
                    self.alias_speaker = Some((*quest, *alias));
                }
            }
            Fact::AliasSpeaker { quest, alias, is: false } => {
                self.not_alias.insert((*quest, *alias));
            }
            Fact::Stage { quest, range: r } => narrow(&mut self.stages, *quest, *r, format!("stage {quest:08X}"), &mut self.conflicts),
            Fact::StageDone { quest, stage, done } => {
                if self.done.insert((*quest, *stage), *done).is_some_and(|d| d != *done) {
                    self.conflicts.push(format!("stage done {quest:08X} {stage}"));
                }
            }
            Fact::Running { quest, on } => {
                if self.running.insert(*quest, *on).is_some_and(|d| d != *on) {
                    self.conflicts.push(format!("running {quest:08X}"));
                }
            }
            Fact::Completed { quest, on } => {
                if self.completed.insert(*quest, *on).is_some_and(|d| d != *on) {
                    self.conflicts.push(format!("completed {quest:08X}"));
                }
            }
            Fact::Global { global, range: r } => narrow(&mut self.globals, *global, *r, format!("global {global:08X}"), &mut self.conflicts),
            Fact::Items { holder, item, range: r } => narrow(&mut self.items, (*holder, *item), *r, format!("items {item:08X}"), &mut self.conflicts),
            Fact::Faction { holder, faction, range: r } => narrow(&mut self.factions, (*holder, *faction), *r, format!("faction {faction:08X}"), &mut self.conflicts),
            Fact::QuestVar { quest, name, range: r } => narrow(&mut self.quest_vars, (*quest, name.clone()), *r, format!("var {quest:08X} {name}"), &mut self.conflicts),
            Fact::Place { holder, place, is } => {
                if self.places.insert((*holder, *place), *is).is_some_and(|d| d != *is) {
                    self.conflicts.push(format!("place {place:?}"));
                }
            }
            Fact::SpeakerIs { what, is } => {
                if self.speaker_traits.insert(*what, *is).is_some_and(|d| d != *is) {
                    self.conflicts.push(format!("speaker {what:?}"));
                }
            }
            Fact::Marker { marker, range: r } => narrow(&mut self.markers, *marker, *r, format!("marker {marker:08X}"), &mut self.conflicts),
            Fact::Weather { form, is } => match (self.weather, *is) {
                (Some((f, true)), true) if f != *form => self.conflicts.push(format!("weather {form:08X}")),
                (Some((f, true)), false) if f == *form => self.conflicts.push(format!("not weather {form:08X}")),
                (Some((_, true)), false) => {}
                (Some((f, false)), true) if f == *form => self.conflicts.push(format!("weather {form:08X}")),
                _ => self.weather = Some((*form, *is)),
            },
            Fact::Pleasant { range: r } => {
                let n = self.pleasant.unwrap_or(Range::ANY).and(*r);
                if n.empty() {
                    self.conflicts.push("pleasant".into());
                } else {
                    self.pleasant = Some(n);
                }
            }
            Fact::PcSex { female } => {
                if self.pc_female.replace(*female).is_some_and(|d| d != *female) {
                    self.conflicts.push("player sex".into());
                }
            }
            Fact::PcRace { race, is: true } => {
                if self.pc_race.is_some_and(|r| r != *race) || self.pc_not_races.contains(race) {
                    self.conflicts.push(format!("player race {race:08X}"));
                } else {
                    self.pc_race = Some(*race);
                }
            }
            Fact::PcRace { race, is: false } => {
                if self.pc_race == Some(*race) {
                    self.conflicts.push(format!("player not race {race:08X}"));
                } else {
                    self.pc_not_races.insert(*race);
                }
            }
        }
    }

    /// Another want on top of this one (a path's lines, a quest's conditions and its line's).
    pub fn merge(&mut self, o: &Want) {
        for f in o.facts() {
            self.add(&f);
        }
        self.unsettable.extend(o.unsettable.iter().copied());
        self.conflicts.extend(o.conflicts.iter().cloned());
    }

    /// The facts back (for `merge` and the plan's JSON).
    pub fn facts(&self) -> Vec<Fact> {
        let mut v = Vec::new();
        if let Some(b) = self.speaker {
            v.push(Fact::Speaker { base: b, is: true });
        }
        v.extend(self.not_speakers.iter().map(|&b| Fact::Speaker { base: b, is: false }));
        if let Some((q, a)) = self.alias_speaker {
            v.push(Fact::AliasSpeaker { quest: q, alias: a, is: true });
        }
        v.extend(self.not_alias.iter().map(|&(q, a)| Fact::AliasSpeaker { quest: q, alias: a, is: false }));
        v.extend(self.stages.iter().map(|(&q, &r)| Fact::Stage { quest: q, range: r }));
        v.extend(self.done.iter().map(|(&(q, s), &d)| Fact::StageDone { quest: q, stage: s, done: d }));
        v.extend(self.running.iter().map(|(&q, &on)| Fact::Running { quest: q, on }));
        v.extend(self.completed.iter().map(|(&q, &on)| Fact::Completed { quest: q, on }));
        v.extend(self.globals.iter().map(|(&g, &r)| Fact::Global { global: g, range: r }));
        v.extend(self.items.iter().map(|(&(h, i), &r)| Fact::Items { holder: h, item: i, range: r }));
        v.extend(self.factions.iter().map(|(&(h, f), &r)| Fact::Faction { holder: h, faction: f, range: r }));
        v.extend(self.quest_vars.iter().map(|((q, n), &r)| Fact::QuestVar { quest: *q, name: n.clone(), range: r }));
        v.extend(self.places.iter().map(|(&(h, p), &is)| Fact::Place { holder: h, place: p, is }));
        v.extend(self.pc_female.map(|f| Fact::PcSex { female: f }));
        v.extend(self.markers.iter().map(|(&m, &r)| Fact::Marker { marker: m, range: r }));
        v.extend(self.speaker_traits.iter().map(|(&t, &is)| Fact::SpeakerIs { what: t, is }));
        v.extend(self.weather.map(|(f, is)| Fact::Weather { form: f, is }));
        v.extend(self.pleasant.map(|r| Fact::Pleasant { range: r }));
        v.extend(self.pc_race.map(|r| Fact::PcRace { race: r, is: true }));
        v.extend(self.pc_not_races.iter().map(|&r| Fact::PcRace { race: r, is: false }));
        v
    }

    /// One line of JSON (the plan file a later in-game run reads).
    pub fn json(&self) -> String {
        let num = |r: &Range| format!("{}", r.pick());
        let mut p = Vec::new();
        if let Some(b) = self.speaker {
            p.push(format!("\"speaker\":\"{b:08X}\""));
        }
        if let Some((q, a)) = self.alias_speaker {
            p.push(format!("\"alias_speaker\":[\"{q:08X}\",{a}]"));
        }
        let m = |it: Vec<String>| it.join(",");
        p.push(format!("\"stages\":{{{}}}", m(self.stages.iter().map(|(q, r)| format!("\"{q:08X}\":{}", num(r))).collect())));
        // the ranges themselves (`stages` is one value the lab sets in each: GetStage >= 20 reads 20 there, and a live run at 25 holds it)
        let bound = |v: f64| if v.is_finite() { format!("{v}") } else { "null".to_string() };
        p.push(format!("\"stage_ranges\":{{{}}}", m(self.stages.iter().map(|(q, r)| format!("\"{q:08X}\":[{},{}]", bound(r.lo), bound(r.hi))).collect())));
        p.push(format!("\"done\":[{}]", m(self.done.iter().map(|((q, s), d)| format!("[\"{q:08X}\",{s},{d}]")).collect())));
        p.push(format!("\"running\":{{{}}}", m(self.running.iter().map(|(q, on)| format!("\"{q:08X}\":{on}")).collect())));
        p.push(format!("\"completed\":{{{}}}", m(self.completed.iter().map(|(q, on)| format!("\"{q:08X}\":{on}")).collect())));
        p.push(format!("\"globals\":{{{}}}", m(self.globals.iter().map(|(g, r)| format!("\"{g:08X}\":{}", num(r))).collect())));
        let h = |h: &Holder| match h {
            Holder::Speaker => "speaker".to_string(),
            Holder::Player => "player".to_string(),
            Holder::Ref(r) => format!("{r:08X}"),
        };
        p.push(format!("\"items\":[{}]", m(self.items.iter().map(|((who, i), r)| format!("[\"{}\",\"{i:08X}\",{}]", h(who), num(r))).collect())));
        p.push(format!("\"factions\":[{}]", m(self.factions.iter().map(|((who, f), r)| format!("[\"{}\",\"{f:08X}\",{}]", h(who), num(r))).collect())));
        p.push(format!("\"quest_vars\":[{}]", m(self.quest_vars.iter().map(|((q, n), r)| format!("[\"{q:08X}\",\"{n}\",{}]", num(r))).collect())));
        let pl = |p: &Place| match p {
            Place::Cell(c) => format!("[\"cell\",\"{c:08X}\"]"),
            Place::Worldspace(w) => format!("[\"worldspace\",\"{w:08X}\"]"),
            Place::Interior => "[\"interior\"]".to_string(),
            Place::Location(l) => format!("[\"location\",\"{l:08X}\"]"),
        };
        p.push(format!("\"places\":[{}]", m(self.places.iter().map(|((who, place), is)| format!("[\"{}\",{},{is}]", h(who), pl(place))).collect())));
        if let Some(f) = self.pc_female {
            p.push(format!("\"player_female\":{f}"));
        }
        p.push(format!("\"speaker_traits\":[{}]", m(self.speaker_traits.iter().map(|(t, is)| format!("[\"{t:?}\",{is}]")).collect())));
        p.push(format!("\"markers\":{{{}}}", m(self.markers.iter().map(|(k, r)| format!("\"{k:08X}\":{}", num(r))).collect())));
        if let Some((f, is)) = self.weather {
            p.push(format!("\"weather\":[\"{f:08X}\",{is}]"));
        }
        if let Some(r) = self.pleasant {
            p.push(format!("\"pleasant\":{}", r.pick().clamp(0.0, 1.0)));
        }
        if let Some(r) = self.pc_race {
            p.push(format!("\"player_race\":\"{r:08X}\""));
        }
        p.push(format!("\"unsettable\":[{}]", m(self.unsettable.iter().map(|(f, r)| format!("[{f},{r}]")).collect())));
        p.push(format!("\"conflicts\":{}", self.conflicts.len()));
        format!("{{{}}}", p.join(","))
    }
}

/// The state that makes the whole list true: each group's first settable item set true (a group with none: left to the world,
/// its functions listed as unsettable).
pub fn derive(items: &[Item], quest: FormId) -> Want {
    let mut w = Want::default();
    for g in groups(items) {
        match g.iter().find_map(|&k| fact(&items[k], quest, true)) {
            Some(f) => w.add(&f),
            None => {
                for &k in &g {
                    w.unsettable.insert((items[k].func, items[k].run_on));
                }
            }
        }
    }
    w
}

/// The state that makes group `group` false and every other group true: the negative test of that condition. None: some item of
/// the group cannot be set false by the lab.
pub fn negate(items: &[Item], quest: FormId, group: usize) -> Option<Want> {
    let gs = groups(items);
    let mut w = Want::default();
    for (k, g) in gs.iter().enumerate() {
        if k == group {
            for &i in g {
                w.add(&fact(&items[i], quest, false)?);
            }
        } else {
            match g.iter().find_map(|&i| fact(&items[i], quest, true)) {
                Some(f) => w.add(&f),
                None => {
                    for &i in g {
                        w.unsettable.insert((items[i].func, items[i].run_on));
                    }
                }
            }
        }
    }
    Some(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(func: u16, op: u8, v: f32, p1: u32, p2: u32, run_on: u32, or: bool) -> Item {
        Item { op_flags: (op << 5) | or as u8, value_bits: v.to_bits(), func, p1, p2, run_on, reference: 0, p3: -1, text: Default::default() }
    }

    #[test]
    fn a_line_s_conditions_derive_its_state() {
        // GetIsID(Hadvar) == 1 AND GetStage(MQ101) >= 10 AND GetStage(MQ101) < 30 AND (GetStageDone(MQ102,5) == 1 OR GetRandomPercent < 50)
        let c = [it(72, 0, 1.0, 0x2BF9F, 0, 0, false), it(58, 3, 10.0, 0x3372B, 0, 0, false), it(58, 4, 30.0, 0x3372B, 0, 0, false),
                 it(59, 0, 1.0, 0x3B681, 5, 0, true), it(77, 4, 50.0, 0, 0, 0, false)];
        let w = derive(&c, 0x3372B);
        assert_eq!(w.speaker, Some(0x2BF9F));
        assert_eq!(w.stages[&0x3372B].pick(), 10.0);
        assert_eq!(w.done[&(0x3B681, 5)], true);
        assert!(w.conflicts.is_empty() && w.unsettable.is_empty());
        assert_eq!(groups(&c), vec![vec![0], vec![1], vec![2], vec![3, 4]]);
        // the negative test of the stage's lower bound: the stage below 10, the rest true
        let n = negate(&c, 0x3372B, 1).unwrap();
        assert_eq!(n.stages[&0x3372B].pick(), 0.0);
        // the OR group's negation needs GetRandomPercent false too: the lab cannot set it
        assert!(negate(&c, 0x3372B, 3).is_none());
        // a contradiction is kept, not dropped
        let mut x = derive(&c, 0x3372B);
        x.add(&Fact::Stage { quest: 0x3372B, range: Range { lo: 40.0, hi: 40.0 } });
        assert_eq!(x.conflicts.len(), 1);
        assert!(w.json().contains("\"speaker\":\"0002BF9F\""));
    }

    #[test]
    fn places_the_player_s_body_markers_the_sky_and_speaker_traits_derive() {
        // GetInWorldspace(Tamriel) == 1 on the speaker, GetPCIsSex(female) == 1, GetMapMarkerVisible < 2 on a marker, GetIsVoiceType(X) == 1
        let mut marker = it(491, 4, 2.0, 0, 0, 2, false);
        marker.reference = 0x162CE;
        let c = [it(310, 0, 1.0, 0x3C, 0, 0, false), it(131, 0, 1.0, 1, 0, 0, false), marker, it(426, 0, 1.0, 0x13AE6, 0, 0, false), it(149, 0, 1.0, 0x81A, 0, 0, false)];
        let w = derive(&c, 0);
        assert!(w.unsettable.is_empty() && w.conflicts.is_empty(), "{w:?}");
        assert_eq!(w.places.get(&(Holder::Speaker, Place::Worldspace(0x3C))), Some(&true));
        assert_eq!(w.pc_female, Some(true));
        assert_eq!(w.markers[&0x162CE].pick(), 0.0);
        assert_eq!(w.speaker_traits.get(&Trait::Voice(0x13AE6)), Some(&true));
        assert_eq!(w.weather, Some((0x81A, true)));
        // each group's negative: the opposite
        assert_eq!(negate(&c, 0, 0).unwrap().places.get(&(Holder::Speaker, Place::Worldspace(0x3C))), Some(&false));
        assert_eq!(negate(&c, 0, 1).unwrap().pc_female, Some(false));
        assert_eq!(negate(&c, 0, 2).unwrap().markers[&0x162CE].pick(), 2.0);
        assert_eq!(negate(&c, 0, 4).unwrap().weather, Some((0x81A, false)));
        // a boolean compared with != 1 is false, not unsettable (GetIsID != 1: any other speaker)
        assert_eq!(fact(&it(72, 1, 1.0, 0x2BF9F, 0, 0, false), 0, true), Some(Fact::Speaker { base: 0x2BF9F, is: false }));
        // GetVMScriptVariable (630) on a reference is set like a quest's
        let mut v = it(630, 0, 1.0, 0xB3A3F, 0, 0, false);
        v.text = super::super::conditions::Text::new("::bAllTargetsInTrigger_var").unwrap();
        assert!(matches!(fact(&v, 0, true), Some(Fact::QuestVar { quest: 0xB3A3F, .. })));
    }
}
