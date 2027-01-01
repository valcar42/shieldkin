//! The headless dialogue lab: every talkable line of the catalogue walked through the server's own dialogue path (talk.rs
//! `TalkServer` over the story's model and Papyrus VM, the same `flush_as` + fragment hook main.rs runs), with the side effects mocked.
//!
//! - **State from the conditions.** Each target's state is derived from the conditions themselves (sk-sim ai/dialogue_state.rs: the
//!   quest's dialogue conditions and every info on the path to the line), applied to the model, and the conversation opened with a
//!   speaker that satisfies the line (GetIsID's NPC, an alias's fill).
//! - **Mocked side effects.** A line's fragment runs in the VM at the moment its event happens (as on the server) and what it did is
//!   recorded (stages set, items, spawns, moves: the runtime's timeline), then the model's quest, reference, global and variable state
//!   is put back, so no fragment derails the walk. What the game data says the fragment does (dialogue.txt `IX ... setstage`) is
//!   compared with what it did.
//! - **Coverage.** Lines: every talkable info said at least once. Edges: every choice -> response (info W offers topic T, T answers
//!   with info Y). Conditions both ways: each condition group of a line true (the line valid) and false with the rest true (not valid,
//!   and the topic does not say it).
//! - **Party.** For a sample (the main quest's speakers): every order of the three talkers (one conversation, the others busy with the
//!   same holder), and a party vote on a consequential line decided once, the line said once to every game.
//!
//! Talkable: infos of topics a Talk can reach (top-level branch starts, the Hello greetings, blocking branch starts, and every topic
//! a reachable info offers as a choice). The rest (scene lines, combat and idle barks, follower commands) is outside a Talk and is
//! reported as such.
use crate::papyrus::model::{Model, ModelEnv, PlayerFacts, QuestState, RefState, PLAYER_REF};
use crate::story::{topic_info_parts, Outcome, Story};
use crate::talk::{self, TalkServer};
use sk_sim::ai::conditions::Item;
use sk_sim::ai::dialogue::{self, Dialogue, GameDate, State};
use sk_sim::ai::dialogue_state::{derive, fact, groups, negate, Fact, Holder, Place, Trait, Want};
use sk_sim::rng::Rolls;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// The model's state a fragment can change and the lab puts back (the mock): quests, references, globals, script variables.
#[derive(Clone)]
pub struct Snap {
    quests: BTreeMap<u32, QuestState>,
    refs: BTreeMap<u32, RefState>,
    globals: BTreeMap<u32, f32>,
    quest_vars: BTreeMap<(u32, String), f32>,
    persuaded: BTreeSet<u32>,
    timers: usize,
}

/// (r941, 22 Dec) Does the `dlglab` fixture put the playing scenes back as well as the model (`SK_DLGLAB_SCENES_BACK`, default on; =0 off)?
pub fn scenes_back_on() -> bool {
    !matches!(std::env::var("SK_DLGLAB_SCENES_BACK").ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no"))
}

impl Snap {
    pub fn take(m: &Model) -> Snap {
        Snap { quests: m.quests.clone(), refs: m.refs.clone(), globals: m.globals.clone(), quest_vars: m.quest_vars.clone(), persuaded: m.persuaded.clone(), timers: m.timers.len() }
    }
    pub fn restore(&self, m: &mut Model) {
        m.quests = self.quests.clone();
        m.refs = self.refs.clone();
        m.touch_live();
        m.globals = self.globals.clone();
        m.quest_vars = self.quest_vars.clone();
        m.persuaded = self.persuaded.clone();
        m.timers.truncate(self.timers);
        m.commands.clear();
        m.events.clear();
    }
}

/// A line said in a walk, with what its fragment did.
#[derive(Clone, Debug, Default)]
pub struct Said {
    pub topic: u32,
    pub info: u32,
}

#[derive(Clone, Debug, Default)]
pub struct FragRun {
    pub info: u32,
    pub end: bool,
    pub stages: Vec<(u32, u16)>,
    pub events: Vec<String>,
    pub errors: Vec<String>,
    pub unbound: u64,
    /// the stage dialogue.txt says it sets was already done before it ran (a SetStage of a done stage does nothing)
    pub already: bool,
}

/// What one conversation did.
#[derive(Clone, Debug, Default)]
pub struct Walk {
    pub said: Vec<Said>,
    /// the menus offered, in order (topic, info)
    pub menus: Vec<Vec<(u32, u32)>>,
    pub refused: Option<String>,
    pub frags: Vec<FragRun>,
    pub ended: bool,
    /// the step the walk could not take: (topic wanted, why)
    pub stuck: Option<(u32, String)>,
    /// fragments that ran in a pump whose request was then refused (unsupported condition after the line was said)
    pub frag_then_refused: Vec<u32>,
    /// topics and candidates the server left out for an unserved condition: (function, the record that held it)
    pub dropped: Vec<(u16, u32)>,
    /// what the talker did at each menu, in order: a topic chosen (hex) or `bye` (the networked lab's netbot replays them: `--dlg-plan`)
    pub picks: Vec<String>,
}

/// One conversation of the networked lab (`Lab::net_plan`): the line, the condition group made false (a negative), the speaker, the
/// talker's pick at each menu, the lines the headless walk said, the stages its fragments set, and how many of its choices were
/// consequential (a party vote each on the real server).
#[derive(Clone, Debug)]
pub struct NetPlan {
    pub info: u32,
    pub neg: Option<usize>,
    pub speaker: u32,
    pub picks: Vec<String>,
    pub said: Vec<u32>,
    pub stages: Vec<(u32, u16)>,
    pub votes: usize,
    pub quest: String,
}

impl NetPlan {
    pub fn json(&self) -> String {
        let hx = |v: &[u32]| v.iter().map(|x| format!("\"{x:08X}\"")).collect::<Vec<_>>().join(",");
        format!(
            "{{\"info\":\"{:08X}\",\"neg\":{},\"speaker\":\"{:08X}\",\"quest\":\"{}\",\"picks\":[{}],\"said\":[{}],\"stages\":[{}],\"votes\":{}}}",
            self.info,
            self.neg.map_or("null".to_string(), |g| g.to_string()),
            self.speaker,
            self.quest,
            self.picks.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join(","),
            hx(&self.said),
            self.stages.iter().map(|(q, s)| format!("[\"{q:08X}\",{s}]")).collect::<Vec<_>>().join(","),
            self.votes
        )
    }
}

/// One isolated failure: what was asked, what happened, and the command that re-runs it alone.
#[derive(Clone, Debug)]
pub struct Failure {
    pub kind: String,
    pub info: u32,
    pub quest: String,
    pub detail: String,
    pub repro: String,
}

#[derive(Default, Debug, Clone)]
pub struct Coverage {
    pub lines: usize,
    pub lines_said: usize,
    pub edges: usize,
    pub edges_taken: usize,
    /// condition groups (of talkable lines)
    pub conds: usize,
    pub conds_pos: usize,
    pub conds_neg: usize,
    pub conds_both: usize,
    pub out_of_talk: usize,
    pub uncovered_why: BTreeMap<String, usize>,
    /// condition groups not exercised both ways, by reason
    pub cond_why: BTreeMap<String, usize>,
    /// a few lines of each reason (their `--info` repro shows the groups)
    pub cond_examples: BTreeMap<String, Vec<u32>>,
    /// edges not taken: (the answering line is never said, it is said but not after this line, the two lines' conditions contradict)
    pub edges_missed: (usize, usize, usize),
}

impl Coverage {
    pub fn pct(a: usize, b: usize) -> f64 {
        if b == 0 {
            100.0
        } else {
            100.0 * a as f64 / b as f64
        }
    }
    pub fn line(&self, label: &str) -> String {
        format!(
            "{label}: lines {}/{} ({:.1}%), edges {}/{} ({:.1}%), conditions both ways {}/{} ({:.1}%; +{} {:.1}%, -{} {:.1}%); {} lines outside a Talk",
            self.lines_said,
            self.lines,
            Self::pct(self.lines_said, self.lines),
            self.edges_taken,
            self.edges,
            Self::pct(self.edges_taken, self.edges),
            self.conds_both,
            self.conds,
            Self::pct(self.conds_both, self.conds),
            self.conds_pos,
            Self::pct(self.conds_pos, self.conds),
            self.conds_neg,
            Self::pct(self.conds_neg, self.conds),
            self.out_of_talk
        )
    }
}

pub struct Lab<'a> {
    pub story: &'a mut Story,
    pub d: Dialogue,
    base: Snap,
    /// NPC base -> a placed reference of it (the first in form order)
    ref_of_base: BTreeMap<u32, u32>,
    /// the world's NPC bases
    npcs: BTreeSet<u32>,
    /// (info, end) -> the stage dialogue.txt's IX line says its fragment sets
    ix: BTreeMap<(u32, bool), (u32, u16)>,
    /// topic -> the path of (topic, info) said before it can be chosen (empty: a root)
    pub paths: BTreeMap<u32, Vec<(u32, u32)>>,
    pub greeting_topics: BTreeSet<u32>,
    pub seed: u64,
    pub said: BTreeSet<u32>,
    pub edges_taken: BTreeSet<(u32, u32, u32)>,
    pub failures: Vec<Failure>,
    pub uncovered: BTreeMap<u32, String>,
    pub cond_pos: BTreeSet<(u32, usize)>,
    pub cond_neg: BTreeSet<(u32, usize)>,
    pub cond_why: BTreeMap<(u32, usize), String>,
    pub repro_bin: String,
    /// the walks of the last `walk_to` (the repro prints them)
    pub last_walk: Vec<Walk>,
    /// leave the speaker's running package unknown (as on a live server that has no report for the NPC): `--unknown-packages`
    pub unknown_packages: bool,
    /// each game's player as the last `apply` set it (lab_player_facts with the want's player facts)
    pub pfacts: PlayerFacts,
    /// Say Once lines marked said before a conversation (a line that shadows the one walked to and is said only once)
    pub pre_said: BTreeSet<u32>,
    /// topic -> the lines that offer it as a choice, with their topics (for another path when the first one's state contradicts)
    preds: BTreeMap<u32, Vec<(u32, u32)>>,
}

/// Seeds tried for a line a Random topic's roll passes over (the chance a line of n equal ones is never picked in 24 rolls: (1-1/n)^24,
/// under 1% for n <= 5)
const REROLLS: u64 = 24;

/// Conversations tried for one line: the first, then one per shadowing line made false.
const SHADOW_TRIES: usize = 6;

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

/// The IX lines of dialogue.txt (Dialogue::parse skips them): what a fragment that is only a SetStage sets.
pub fn parse_ix(text: &str) -> BTreeMap<(u32, bool), (u32, u16)> {
    let mut m = BTreeMap::new();
    for l in text.lines().filter(|l| l.starts_with("IX ")) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if let [_, info, ev, "setstage", q, s, ..] = f.as_slice() {
            if let (Some(i), Some(q), Ok(s)) = (hex(info), hex(q), s.parse()) {
                m.insert((i, *ev == "end"), (q, s));
            }
        }
    }
    m
}

/// Each game's player as its game reports it (simhost.rs `player_state`): weapons sheathed, not arrested, no disease, no magic effects,
/// worn keywords or selected spells, no gold, no bounty, no perks, never jailed; its current location not reported.
fn lab_player_facts() -> PlayerFacts {
    PlayerFacts {
        arrested: Some(false),
        weapon_state: Some(0),
        effect_keywords: Some(Vec::new()),
        spell_keywords: Some(Default::default()),
        worn_keywords: Some(Vec::new()),
        disease: Some(false),
        gold: Some(0),
        crime_gold: Some(Default::default()),
        effects: Some(Vec::new()),
        hands: Some((false, false)),
        days_in_jail: Some(0),
        location: None,
        perks: Some(Vec::new()),
        body: None,
        // no map marker shown, no weather (the line's conditions set them: `Lab::apply`)
        map_markers: Some(BTreeMap::new()),
        sky: Some(Default::default()),
        // (round 217) no level or skills reported: the lab's own (`player_skills`, the env's level)
        level: None,
        skills: None,
        // (round 415) nothing worn or held
        worn: Some(Vec::new()),
    }
}

/// A stand-in weather for a line that asks only whether the weather is pleasant (Skyrim.esm's SkyrimClear, 0x0000081A).
const LAB_WEATHER: u32 = 0x0000_081A;

/// A cell of the world data where every place fact holds (a named cell first; else the first in form order), None when none does.
fn cell_meeting(m: &Model, reqs: &[(Place, bool)]) -> Option<u32> {
    let ok = |id: u32, c: &crate::papyrus::model::CellData| {
        reqs.iter().all(|&(p, is)| {
            let holds = match p {
                Place::Cell(x) => id == x,
                Place::Worldspace(ws) => !c.interior && (c.world == ws || m.world.lists.get(&ws).is_some_and(|l| l.contains(&c.world))),
                Place::Interior => c.interior,
                Place::Location(l) => c.location != 0 && m.in_location(c.location, l),
            };
            holds == is
        })
    };
    if let Some(&(Place::Cell(x), true)) = reqs.iter().find(|r| matches!(r, (Place::Cell(_), true))) {
        return m.world.cells.get(&x).filter(|c| ok(x, c)).map(|_| x);
    }
    m.world.cells.iter().find(|(&id, c)| ok(id, c)).map(|(&id, _)| id)
}

/// A condition group no state makes true: each of its items reads a form parameter the record leaves empty (a quest, a reference) and
/// the function answers 0 then (GetStageDone, GetStage, GetQuestRunning, GetQuestCompleted, GetIsID, GetRelationshipRank: the handlers
/// test the parameter first), and 0 fails its comparison.
pub fn dead_group(items: &[Item]) -> Option<u16> {
    groups(items).into_iter().find_map(|g| {
        let dead = g.iter().all(|&k| {
            let c = &items[k];
            matches!(c.func, 56 | 58 | 59 | 72 | 403 | 543) && c.p1 == 0 && c.op_flags & (sk_sim::ai::conditions::flag::GLOBAL | sk_sim::ai::conditions::flag::ALIASES) == 0 && !sk_sim::ai::conditions::compare(c.op(), 0.0, f32::from_bits(c.value_bits))
        });
        dead.then(|| items[g[0]].func)
    })
}

pub fn is_main_quest(edid: &str) -> bool {
    crate::dialogueaudit::is_main_quest(edid)
}

impl<'a> Lab<'a> {
    /// A lab whose mock puts the model back to `base` (the server's `dlglab` fixture keeps the model as the first line found it).
    pub fn with_base(story: &'a mut Story, base: &Snap) -> Lab<'a> {
        let mut lab = Lab::new(story, BTreeMap::new());
        lab.base = base.clone();
        lab
    }

    pub fn new(story: &'a mut Story, ix: BTreeMap<(u32, bool), (u32, u16)>) -> Lab<'a> {
        let d = story.dialogue.clone().expect("the story has dialogue.txt");
        // the player's base skills as the lead's game reports them (a new character's 15s): GetBaseActorValue (277) on the player reads
        // them; a live server with no report refuses the conversation (`--unknown-packages` keeps them unknown)
        story.model_mut().player_skills.get_or_insert([15; 18]);
        let base = Snap::take(story.model_mut());
        let mut ref_of_base = BTreeMap::new();
        for (&r, x) in story.model_mut().world.refs.iter() {
            ref_of_base.entry(x.base).or_insert(r);
        }
        let npcs = story.model_mut().world.npcs.keys().copied().collect();
        let mut lab = Lab {
            story,
            d,
            base,
            ref_of_base,
            npcs,
            ix,
            paths: BTreeMap::new(),
            greeting_topics: BTreeSet::new(),
            seed: 7,
            said: BTreeSet::new(),
            edges_taken: BTreeSet::new(),
            failures: Vec::new(),
            uncovered: BTreeMap::new(),
            cond_pos: BTreeSet::new(),
            cond_neg: BTreeSet::new(),
            cond_why: BTreeMap::new(),
            repro_bin: "server-rs/target/release/shieldkin-dialogue-lab".into(),
            last_walk: Vec::new(),
            unknown_packages: false,
            pfacts: lab_player_facts(),
            pre_said: BTreeSet::new(),
            preds: BTreeMap::new(),
        };
        lab.paths = lab.reach();
        for (&i, inf) in lab.d.infos.iter().filter(|(_, x)| !x.deleted) {
            for &c in &inf.choices {
                lab.preds.entry(c).or_default().push((inf.topic, i));
            }
        }
        lab
    }

    pub fn quest_edid(&self, info: u32) -> String {
        crate::dialogueaudit::info_quest(&self.d, info).1
    }

    /// The topics a Talk reaches (dialogueaudit::talk_reach).
    fn reach(&mut self) -> BTreeMap<u32, Vec<(u32, u32)>> {
        let (paths, greetings) = crate::dialogueaudit::talk_reach(&self.d);
        self.greeting_topics = greetings;
        paths
    }

    /// Talkable infos (not deleted, in a reachable topic), in form order.
    pub fn talkable(&self) -> Vec<u32> {
        self.d.infos.iter().filter(|(_, i)| !i.deleted && self.paths.contains_key(&i.topic)).map(|(&k, _)| k).collect()
    }

    fn conds_of(&self, info: u32) -> (Vec<Item>, u32) {
        let Some(inf) = self.d.infos.get(&info) else { return (Vec::new(), 0) };
        let q = self.d.topics.get(&inf.topic).map_or(0, |t| t.quest);
        (inf.conds.clone(), q)
    }

    /// The want of one line: its quest running, the quest's dialogue conditions and its own.
    pub fn want_of(&self, info: u32) -> Want {
        let (conds, q) = self.conds_of(info);
        let mut w = Want::default();
        if q != 0 {
            w.running.insert(q, true);
            if let Some(dq) = self.d.quests.get(&q) {
                w.merge(&derive(&dq.conds, q));
            }
        }
        w.merge(&derive(&conds, q));
        w
    }

    /// The want of a path's lines and the target's.
    pub fn want_path(&self, path: &[(u32, u32)], info: u32) -> Want {
        let mut w = Want::default();
        for &(_, i) in path {
            w.merge(&self.want_of(i));
        }
        w.merge(&self.want_of(info));
        w
    }

    /// The speaker reference a want names (GetIsID's NPC, an alias's fill); `fallback` when it names none.
    pub fn speaker_for(&mut self, w: &Want, fallback: u32) -> Option<u32> {
        if let Some(b) = w.speaker {
            return self.ref_of_base.get(&b).copied();
        }
        if let Some((q, a)) = w.alias_speaker {
            let m = self.story.model_mut();
            let r = m.fill_pub(q, a as i32);
            // (r949) an optional alias (the fresh catalogue's `AL` lines, round 186) is empty until the quest puts its actor there (MQ303's
            // Gatekeeper, alias 2, no fill type): the line is said when it has, so the lab puts an NPC there that is what the line asks, below
            // (`apply` forces it into the alias)
            // ... and so it does when the alias's own pick is an NPC the line excludes (MQ201Party 62 picks Proventus, 0006A7A8 is for another)
            let excluded = r != 0 && w.not_speakers.contains(&m.base_of(r));
            if !excluded && (r != 0 || !m.empty_when_unfilled(q, a as i32)) {
                return (r != 0).then_some(r);
            }
        }
        if w.speaker_traits.is_empty() && w.not_speakers.is_empty() && w.not_alias.is_empty() {
            return Some(fallback);
        }
        // a placed NPC that is what the line asks (its voice, race, sex) and none it excludes: the fallback when it is, else the first
        let fills: BTreeSet<u32> = w.not_alias.iter().map(|&(q, a)| self.story.model_mut().fill_pub(q, a as i32)).collect();
        let cands: Vec<(u32, u32)> = std::iter::once((self.story.model_mut().base_of(fallback), fallback)).chain(self.ref_of_base.iter().filter(|(b, _)| self.npcs.contains(b)).map(|(&b, &r)| (b, r))).collect();
        let env = ModelEnv::new(self.story.model_mut());
        use sk_sim::ai::conditions::CondEnv;
        let has = |r: u32, t: &Trait| match *t {
            Trait::Voice(v) => {
                let vt = env.voice_type(r);
                vt != 0 && (vt == v || env.list_contains(v, vt))
            }
            Trait::Race(x) => env.race(r) == x,
            Trait::Female(f) => env.sex(r) == Some(f as i32),
        };
        let fits = |&(b, r): &(u32, u32)| !w.not_speakers.contains(&b) && !fills.contains(&r) && w.speaker_traits.iter().all(|(t, &is)| has(r, t) == is);
        // (r941) one the player can talk to when any fits: the first by number (00000EA7) cannot be, by its race, and since the talk gate
        // (3f539d45, 30 Nov, SK_TALK_RACE_GATE) the server refuses its Talk: 19 lines were never asked for, 1163 said of the baseline's 1182
        let fit: Vec<(u32, u32)> = cands.into_iter().filter(fits).collect();
        fit.iter().find(|&&(_, r)| env.talks_to_player(r) != Some(false)).or(fit.first()).map(|&(_, r)| r)
    }

    /// The model put back to the campaign's start, then the want applied.
    pub fn apply(&mut self, w: &Want, speaker: u32) {
        let m = self.story.model_mut();
        self.base.restore(m);
        // the speaker stands idle, running no package (the live server knows it from the sim or the asking game's report; with nothing
        // known GetAllowWorldInteractions (503) is refused and so is the whole conversation: `refused-503` in the report)
        m.running_packages.clear();
        if !self.unknown_packages {
            m.running_packages.insert(speaker, None);
        }
        for (&q, &on) in &w.running {
            m.quests.entry(q).or_default().running = on;
        }
        for (&q, r) in &w.stages {
            let s = m.quests.entry(q).or_default();
            s.stage = r.pick() as i32;
            s.done.insert(s.stage);
            if !w.running.contains_key(&q) {
                s.running = true;
            }
        }
        for (&(q, st), &done) in &w.done {
            let s = m.quests.entry(q).or_default();
            if done {
                s.done.insert(st as i32);
            } else {
                s.done.remove(&(st as i32));
            }
        }
        for (&q, &on) in &w.completed {
            m.quests.entry(q).or_default().completed = on;
        }
        for (&g, r) in &w.globals {
            m.globals.insert(g, r.pick() as f32);
        }
        let who = |h: &Holder| match h {
            Holder::Speaker => speaker,
            Holder::Player => PLAYER_REF,
            Holder::Ref(r) => *r,
        };
        for ((h, item), r) in &w.items {
            m.refs.entry(who(h)).or_default().items.insert(*item, r.pick() as i32);
        }
        for ((h, f), r) in &w.factions {
            m.refs.entry(who(h)).or_default().factions.insert(*f, r.pick() as i32);
        }
        m.touch_live();
        for ((q, n), r) in &w.quest_vars {
            m.quest_vars.insert((*q, n.clone()), r.pick() as f32);
        }
        if let Some((q, a)) = w.alias_speaker {
            m.quests.entry(q).or_default().fills.insert(a as i32, speaker);
        }
        // where the speaker (and any named reference) is: a cell of the world data that meets every place fact
        m.ref_cell.clear();
        let mut by_holder: BTreeMap<u32, Vec<(Place, bool)>> = BTreeMap::new();
        for (&(h, p), &is) in &w.places {
            by_holder.entry(who(&h)).or_default().push((p, is));
        }
        for (r, reqs) in by_holder {
            if let Some(c) = cell_meeting(m, &reqs) {
                m.ref_cell.insert(r, c);
            }
        }
        // the player: its body, its map's markers, its sky
        let mut f = lab_player_facts();
        if w.pc_female.is_some() || w.pc_race.is_some() || !w.pc_not_races.is_empty() {
            let (race0, fem0) = {
                let env = ModelEnv::new(&mut *m);
                use sk_sim::ai::conditions::CondEnv;
                (env.race(PLAYER_REF), env.sex(PLAYER_REF) == Some(1))
            };
            let race = w.pc_race.unwrap_or_else(|| {
                if !w.pc_not_races.contains(&race0) {
                    race0
                } else {
                    // a playable race (DATA flag 0x1) not excluded
                    m.world.race_flags.iter().find(|(r, fl)| *fl & 1 != 0 && !w.pc_not_races.contains(r)).map_or(0, |(r, _)| *r)
                }
            });
            f.body = Some((race, w.pc_female.unwrap_or(fem0)));
        }
        let mut mk = BTreeMap::new();
        for (&r, range) in &w.markers {
            let v = range.pick().clamp(0.0, 2.0) as u8;
            mk.insert(r, [0u8, 1, 3][v as usize]);
        }
        f.map_markers = Some(mk);
        let mut sky = sk_sim::ai::conditions::SkyState::default();
        if let Some((form, true)) = w.weather {
            // a FLST names the weathers it holds: its first
            sky.current = m.world.lists.get(&form).and_then(|l| l.first().copied()).unwrap_or(form);
            sky.pct = 1.0;
        }
        if let Some(r) = w.pleasant {
            let v = r.pick().clamp(0.0, 1.0) as f32;
            if sky.current == 0 {
                sky.current = LAB_WEATHER;
            }
            sky.current_flags = if v > 0.0 { 1 } else { 0 };
            sky.pct = if v > 0.0 { v } else { 1.0 };
        }
        f.sky = Some(sky);
        self.pfacts = f;
    }

    /// One pump of the server's dialogue path (main.rs `flush_talk`), fragments mocked.
    fn flush(&mut self, t: &mut TalkServer, walk: &mut Walk) -> Vec<talk::Out> {
        let ix = &self.ix;
        let st = &mut *self.story;
        let d = st.dialogue.take().expect("dialogue");
        let running = st.running_quests();
        let date = GameDate::from_days((201, 7, 17), 0.0);
        let ran: RefCell<Vec<(talk::Frag, Outcome, bool)>> = Default::default();
        let outs = {
            let (model, vm, forms) = st.parts();
            let vm = RefCell::new(vm);
            let mut env = ModelEnv::new(model);
            // each game's player as its game reports it (simhost.rs `player_state`): weapons sheathed, not arrested, no disease, no
            // magic effects or worn keywords. A live server without a report refuses what reads them (IsWeaponMagicOut 101 and the like)
            if !self.unknown_packages {
                for c in 1..=3u16 {
                    env.player_facts.insert(c, self.pfacts.clone());
                }
            }
            let env = env;
            let asker = |c: u16| env.asker.set(c);
            let hook = |f: talk::Frag| {
                let o = env.with_model(|m| {
                    let s = Snap::take(m);
                    let already = ix.get(&(f.info, f.end)).is_some_and(|&(q, st)| m.quests.get(&q).is_some_and(|x| x.done.contains(&(st as i32))));
                    let o = topic_info_parts(m, &mut vm.borrow_mut(), forms, f.info, f.speaker, f.end, 0.0);
                    s.restore(m);
                    (o, already)
                });
                ran.borrow_mut().push((f, o.0, o.1));
            };
            t.flush_as(&d, &running, &env, date, Some(&hook), Some(&asker)).1
        };
        walk.dropped.extend(t.dropped_last.iter().copied());
        st.dialogue = Some(d);
        let ran = ran.into_inner();
        if !ran.is_empty() && outs.iter().any(|o| o.name == "refused" && o.payload.contains("unsupported-")) {
            // a request refused after its line's fragment already ran: the effect happened, the games were told nothing
            walk.frag_then_refused.extend(ran.iter().map(|(f, _, _)| f.info));
        }
        for (f, o, already) in ran {
            walk.frags.push(FragRun { info: f.info, end: f.end, stages: o.stages.clone(), events: o.events.clone(), errors: o.errors.clone(), unbound: o.unbound, already });
        }
        outs
    }

    fn read(outs: &[talk::Out], walk: &mut Walk) -> Option<u32> {
        let mut conv = None;
        for o in outs {
            let f: Vec<&str> = o.payload.split_whitespace().collect();
            match o.name {
                "talking" => conv = f.get(1).and_then(|c| c.parse().ok()),
                "line" => {
                    if let (Some(t), Some(i)) = (f.get(3).and_then(|x| hex(x)), f.get(4).and_then(|x| hex(x))) {
                        walk.said.push(Said { topic: t, info: i });
                    }
                }
                "menu" => walk.menus.push(f.iter().skip(2).filter_map(|x| {
                    let mut p = x.split(':');
                    Some((hex(p.next()?)?, hex(p.next()?)?))
                }).collect()),
                "refused" => walk.refused = Some(f.get(1).unwrap_or(&"?").to_string()),
                "end" => walk.ended = true,
                _ => {}
            }
        }
        conv
    }

    /// A conversation: talk to `speaker`, then choose `steps` (topics) in turn while the menu offers them.
    pub fn converse(&mut self, speaker: u32, steps: &[u32]) -> Walk {
        let mut walk = Walk::default();
        let mut t = TalkServer::new(None, self.seed);
        t.party_talk = false;
        t.dialogue_state_mut().said.extend(self.pre_said.iter().copied());
        t.on_event(1, "talk", &format!("lab 1 {speaker:08X}"));
        let outs = self.flush(&mut t, &mut walk);
        let Some(conv) = Self::read(&outs, &mut walk) else {
            if walk.refused.is_none() {
                walk.refused = Some("no conversation".into());
            }
            return walk;
        };
        // the lines said since the last choice: a topic on the path said there by itself (an Invisible Continue, a line that goes
        // straight on to the next) is not chosen again
        let mut since = 0;
        for (k, &topic) in steps.iter().enumerate() {
            if let Some(p) = walk.said[since..].iter().position(|s| s.topic == topic) {
                since += p + 1;
                continue;
            }
            if walk.refused.is_some() || walk.ended {
                walk.stuck = Some((topic, if walk.ended { "the conversation ended".into() } else { "refused".into() }));
                break;
            }
            if !walk.menus.last().is_some_and(|m| m.iter().any(|&(tp, _)| tp == topic)) {
                walk.stuck = Some((topic, "not in the menu".into()));
                break;
            }
            t.on_event(1, "choose", &format!("lab {} {conv} {topic:08X}", k + 2));
            walk.picks.push(format!("{topic:08X}"));
            since = walk.said.len();
            let outs = self.flush(&mut t, &mut walk);
            Self::read(&outs, &mut walk);
        }
        if !walk.ended && walk.refused.is_none() {
            walk.picks.push("bye".into());
            t.on_event(1, "bye", &format!("lab 999 {conv}"));
            let outs = self.flush(&mut t, &mut walk);
            Self::read(&outs, &mut walk);
        }
        walk
    }

    /// Whether `info` is valid now for `speaker` (the engine's info test), and what its topic says (the picker).
    fn valid_and_pick(&mut self, info: u32, speaker: u32) -> (Result<bool, u16>, Option<u32>) {
        let topic = self.d.infos.get(&info).map_or(0, |i| i.topic);
        let d = self.story.dialogue.take().expect("dialogue");
        let unknown = self.unknown_packages;
        let mut env = ModelEnv::new(self.story.model_mut());
        if !unknown {
            env.player_facts.insert(0, self.pfacts.clone());
        }
        let mut rolls = Rolls { seed: self.seed, entity: 0x0D1A_0000, stream: sk_sim::rng::stream::AI, tick: 1, n: 0 };
        let st = State::default();
        let v = dialogue::info_valid(&d, info, speaker, PLAYER_REF, &env, &st, &mut rolls).map_err(|u| u.func);
        let mut st2 = State::default();
        let p = dialogue::pick_info(&d, topic, speaker, PLAYER_REF, &env, &mut st2, &mut rolls).ok().flatten();
        drop(env);
        self.story.dialogue = Some(d);
        (v, p)
    }

    fn fail(&mut self, kind: &str, info: u32, detail: String, repro: String) {
        let quest = self.quest_edid(info);
        self.failures.push(Failure { kind: kind.into(), info, quest, detail, repro });
    }

    fn check_frags(&mut self, walk: &Walk, repro: &str) {
        for f in &walk.frags {
            if let Some(&(q, s)) = self.ix.get(&(f.info, f.end)).filter(|_| !f.already) {
                if !f.stages.iter().any(|&x| x == (q, s)) && !f.events.iter().any(|e| e.strip_prefix("stage ").and_then(|r| r.split(' ').nth(1)) == Some(s.to_string().as_str())) {
                    let detail = format!("{} fragment: the data says SetStage {q:08X} {s}; it set {:?} ({} events, errors {:?})", if f.end { "end" } else { "begin" }, f.stages, f.events.len(), f.errors.first());
                    self.fail("fragment-effect", f.info, detail, repro.to_string());
                }
            }
            if let Some(e) = f.errors.first() {
                let detail = format!("{} fragment script error: {e}", if f.end { "end" } else { "begin" });
                if !self.failures.iter().any(|x| x.kind == "fragment-error" && x.info == f.info) {
                    self.fail("fragment-error", f.info, detail, repro.to_string());
                }
            }
        }
    }

    /// Records the lines and edges a walk took.
    fn credit(&mut self, walk: &Walk) {
        let mut prev: Option<u32> = None;
        for s in &walk.said {
            self.said.insert(s.info);
            if let Some(w) = prev {
                if self.d.infos.get(&w).is_some_and(|i| i.choices.contains(&s.topic)) {
                    self.edges_taken.insert((w, s.topic, s.info));
                }
            }
            prev = Some(s.info);
        }
    }

    /// A path to `topic` from a root or a greeting whose lines' conditions agree with `want` (the target's, and what follows on the
    /// path): back through the lines that offer each topic, at most `depth` steps and `budget` lines tried.
    fn find_path(&self, topic: u32, want: &Want, depth: usize, seen: &mut BTreeSet<u32>, budget: &mut usize) -> Option<Vec<(u32, u32)>> {
        if self.paths.get(&topic).is_some_and(|p| p.is_empty()) {
            return Some(Vec::new());
        }
        if depth == 0 {
            return None;
        }
        for &(wt, wi) in self.preds.get(&topic).map(|v| v.as_slice()).unwrap_or(&[]) {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            if seen.contains(&wt) || !self.paths.contains_key(&wt) {
                continue;
            }
            let mut w2 = want.clone();
            w2.merge(&self.want_of(wi));
            if !w2.conflicts.is_empty() {
                continue;
            }
            seen.insert(wt);
            if let Some(mut p) = self.find_path(wt, &w2, depth - 1, seen, budget) {
                p.push((wt, wi));
                return Some(p);
            }
            seen.remove(&wt);
        }
        None
    }

    /// Walks to `info` along `path` (and, for an edge, says `via` first): derive, apply, talk, choose; returns whether it was said.
    pub fn walk_to(&mut self, path: &[(u32, u32)], info: u32, repro: String) -> bool {
        if let Some(f) = self.d.infos.get(&info).and_then(|x| dead_group(&x.conds)) {
            self.uncovered.entry(info).or_insert_with(|| format!("dead: a condition on an empty parameter (function {f})"));
            return false;
        }
        let mut w = self.want_path(path, info);
        let mut alt = Vec::new();
        let path = if w.conflicts.is_empty() || path.is_empty() {
            path
        } else {
            // the first path's lines ask for state the target contradicts: another path to the last step's topic (an edge keeps its last line)
            let (head, tail) = path.split_at(path.len() - 1);
            let _ = head;
            let mut base = self.want_of(info);
            base.merge(&self.want_of(tail[0].1));
            let mut seen = BTreeSet::from([tail[0].0]);
            let mut budget = 4000;
            if let Some(p) = self.find_path(tail[0].0, &base, 12, &mut seen, &mut budget) {
                alt = p;
                alt.push(tail[0]);
                w = self.want_path(&alt, info);
                &alt[..]
            } else {
                path
            }
        };
        let fallback = self.default_speaker(path, info);
        if !w.conflicts.is_empty() {
            self.uncovered.entry(info).or_insert_with(|| format!("conflict: {}", w.conflicts[0]));
            return false;
        }
        let Some(mut speaker) = self.speaker_for(&w, fallback) else {
            self.uncovered.entry(info).or_insert_with(|| "no placed speaker".into());
            return false;
        };
        let topic = self.d.infos.get(&info).map_or(0, |i| i.topic);
        let mut steps: Vec<u32> = path.iter().map(|&(t, _)| t).collect();
        // a Hello or a blocking branch's start is said on the Talk itself, never chosen from a menu
        let said_on_talk = |t: u32| {
            self.greeting_topics.contains(&t)
                || self.d.topics.get(&t).and_then(|x| self.d.branches.get(&x.branch)).is_some_and(|b| b.start == t && b.flags & sk_sim::ai::dialogue::branch_flag::BLOCKING != 0)
        };
        steps.push(topic);
        if said_on_talk(steps[0]) {
            steps.remove(0);
        }
        self.last_walk.clear();
        self.pre_said.clear();
        for attempt in 0..SHADOW_TRIES {
            self.apply(&w, speaker);
            let walk = self.converse(speaker, &steps);
            self.last_walk.push(walk.clone());
            self.credit(&walk);
            self.check_frags(&walk, &repro);
            for &fi in &walk.frag_then_refused {
                if !self.failures.iter().any(|x| x.kind == "fragment-then-refused" && x.info == fi) {
                    let detail = format!("line {fi:08X} was said and its fragment ran, then the request was refused ({:?}): the effect happened, no game was told, the conversation is dropped without an end", walk.refused);
                    self.fail("fragment-then-refused", fi, detail, repro.clone());
                }
            }
            if walk.said.iter().any(|s| s.info == info) {
                return true;
            }
            if let Some(r) = &walk.refused {
                if let Some(func) = r.strip_prefix("unsupported-") {
                    self.uncovered.entry(info).or_insert_with(|| format!("refused: unsupported condition {func}"));
                    let f = func.to_string();
                    if !self.failures.iter().any(|x| x.kind == "refused" && x.info == info) {
                        self.fail("refused", info, format!("the conversation was refused: condition function {f} is not served (speaker {speaker:08X})"), repro.clone());
                    }
                    return false;
                }
            }
            // shadowed: another line of the topic said first; make it false and try again
            let on_path: BTreeSet<u32> = path.iter().map(|p| p.1).collect();
            let shadow = walk.said.iter().rev().find(|s| s.info != info && !on_path.contains(&s.info)).map(|s| s.info);
            match shadow {
                Some(o) if attempt + 1 < SHADOW_TRIES => {
                    let (oc, oq) = self.conds_of(o);
                    // one of the shadowing line's condition groups made false (each of its items), without contradicting this line's
                    // state; a "not this NPC" only where this line names no speaker (another speaker is then picked)
                    let mut blocked: BTreeSet<String> = BTreeSet::new();
                    let mut trial = None;
                    for g in groups(&oc) {
                        let facts: Option<Vec<Fact>> = g.iter().map(|&k| fact(&oc[k], oq, false)).collect();
                        let Some(facts) = facts else {
                            blocked.extend(g.iter().filter(|&&k| fact(&oc[k], oq, false).is_none()).map(|&k| oc[k].func.to_string()));
                            continue;
                        };
                        let mut t = w.clone();
                        for f in &facts {
                            t.add(f);
                        }
                        if !t.conflicts.is_empty() {
                            blocked.insert("conflict".into());
                            continue;
                        }
                        if !t.alias_speaker.is_some_and(|a| t.not_alias.contains(&a)) {
                            match self.speaker_for(&t, fallback) {
                                Some(sp) => {
                                    trial = Some((t, sp));
                                    break;
                                }
                                None => {
                                    blocked.insert("no other speaker".into());
                                }
                            }
                        } else {
                            blocked.insert("speaker named".into());
                        }
                    }
                    match trial {
                        Some((t, sp)) => {
                            w = t;
                            speaker = sp;
                            continue;
                        }
                        // a Say Once line: once said it is never valid again (SE 25017's said test)
                        None if self.d.infos.get(&o).is_some_and(|x| x.flags & sk_sim::ai::dialogue::info_flag::SAY_ONCE != 0) && self.pre_said.insert(o) => continue,
                        None => {
                            // a Random topic's lines that cannot be told apart by state: the engine's roll picks one; other seeds
                            let rolled = |i: u32| self.d.infos.get(&i).is_some_and(|x| x.flags & sk_sim::ai::dialogue::info_flag::RANDOM != 0 || x.conds.iter().any(|c| c.func == 77));
                            if (rolled(info) || rolled(o)) && self.reroll(&w, speaker, &steps, info, &repro) {
                                return true;
                            }
                            let b: Vec<String> = blocked.into_iter().collect();
                            let why = if b.iter().all(|x| x == "conflict") {
                                // every way to make the earlier line false contradicts this one's conditions: the engine's order picks it whenever this one holds
                                format!("unreachable: {o:08X} is said instead (an earlier line of the topic, or the greeting) whenever this line and its path hold")
                            } else {
                                format!("shadowed by {o:08X} (cannot be made false: {})", b.join(","))
                            };
                            self.uncovered.entry(info).or_insert(why);
                            return false;
                        }
                    }
                }
                _ => {}
            }
            let (valid, pick) = self.valid_and_pick(info, speaker);
            // the server left the line's topic out for an unserved condition (its own, its quest's, or a sibling's it picks before it)
            let left_out = walk.dropped.iter().find(|&&(_, f)| f == info || self.d.infos.get(&f).is_some_and(|i| i.topic == topic) || self.d.topics.get(&topic).is_some_and(|t| t.quest == f));
            let why = match (&walk.stuck, valid) {
                _ if left_out.is_some() => format!("left out: condition {}", left_out.unwrap().0),
                (_, Err(func)) => format!("unknown: condition {func}"),
                (_, Ok(false)) => {
                    let u: Vec<String> = w.unsettable.iter().take(3).map(|(f, r)| format!("{f}@{r}")).collect();
                    if u.is_empty() { "not valid with the derived state".to_string() } else { format!("unsettable {}", u.join(",")) }
                }
                (Some((t, why)), Ok(true)) => format!("valid, but topic {t:08X} {why} (picked {:?})", pick.map(|p| format!("{p:08X}"))),
                (None, Ok(true)) => format!("valid, not said (picked {:?})", pick.map(|p| format!("{p:08X}"))),
            };
            self.uncovered.entry(info).or_insert(why);
            return false;
        }
        false
    }

    /// The same conversation under other seeds (the engine's random pick among a Random topic's valid lines: SE 25017's roll), until
    /// `info` is said; the lab's seed is put back.
    fn reroll(&mut self, w: &Want, speaker: u32, steps: &[u32], info: u32, repro: &str) -> bool {
        let seed = self.seed;
        let mut hit = false;
        for k in 1..=REROLLS {
            self.seed = seed.wrapping_add(k * 0x9E37_79B9);
            self.apply(w, speaker);
            let walk = self.converse(speaker, steps);
            self.credit(&walk);
            self.check_frags(&walk, repro);
            if walk.said.iter().any(|s| s.info == info) {
                self.last_walk.push(walk);
                hit = true;
                break;
            }
        }
        self.seed = seed;
        hit
    }

    /// The state and speaker the lab walks `info` with (its path's and its own conditions; `neg`: condition group `neg` made false, the
    /// rest true), applied to the model; None when it cannot be set (a conflict, no speaker, an unsettable group). The headless lab's
    /// networked plans and the server's `dlglab` fixture (gymfixture.rs) both go through here, so both see the same world.
    pub fn prepare(&mut self, info: u32, neg: Option<usize>) -> Option<(u32, Vec<u32>)> {
        let topic = self.d.infos.get(&info)?.topic;
        let path = self.paths.get(&topic).cloned()?;
        let fallback = self.default_speaker(&path, info);
        let (w, speaker) = match neg {
            None => {
                let w = self.want_path(&path, info);
                if !w.conflicts.is_empty() {
                    return None;
                }
                let sp = self.speaker_for(&w, fallback)?;
                (w, sp)
            }
            Some(g) => {
                let (conds, q) = self.conds_of(info);
                let mut n = negate(&conds, q, g)?;
                for &(_, i) in &path {
                    n.merge(&self.want_of(i));
                }
                if q != 0 {
                    n.running.entry(q).or_insert(true);
                    if let Some(dq) = self.d.quests.get(&q) {
                        n.merge(&derive(&dq.conds, q));
                    }
                }
                if !n.conflicts.is_empty() || !n.unsettable.is_empty() {
                    return None;
                }
                let sp = self.speaker_for(&n, fallback)?;
                (n, sp)
            }
        };
        self.apply(&w, speaker);
        let mut steps: Vec<u32> = path.iter().map(|&(t, _)| t).collect();
        steps.push(topic);
        let said_on_talk = |t: u32| {
            self.greeting_topics.contains(&t)
                || self.d.topics.get(&t).and_then(|x| self.d.branches.get(&x.branch)).is_some_and(|b| b.start == t && b.flags & sk_sim::ai::dialogue::branch_flag::BLOCKING != 0)
        };
        if said_on_talk(steps[0]) {
            steps.remove(0);
        }
        Some((speaker, steps))
    }

    /// One conversation of the networked lab: the state applied (`prepare`), the conversation walked headless, and what the netbot replays
    /// and every game must then see. None when the line cannot be set up, or the headless walk does not say it (a positive) or shows it
    /// (a negative).
    pub fn net_plan(&mut self, info: u32, neg: Option<usize>) -> Option<NetPlan> {
        self.pre_said.clear();
        let (speaker, steps) = self.prepare(info, neg)?;
        let walk = self.converse(speaker, &steps);
        let said = walk.said.iter().any(|s| s.info == info);
        let shown = walk.menus.iter().any(|m| m.iter().any(|&(_, i)| i == info));
        if walk.refused.is_some() || (neg.is_none() && !said) || (neg.is_some() && (said || shown)) {
            return None;
        }
        let stages: Vec<(u32, u16)> = walk.frags.iter().flat_map(|f| f.stages.iter().copied()).collect();
        let votes = walk.said.iter().filter(|s| walk.picks.contains(&format!("{:08X}", s.topic)) && talk::consequential(&self.d, s.info)).count();
        Some(NetPlan { info, neg, speaker, picks: walk.picks.clone(), said: walk.said.iter().map(|s| s.info).collect(), stages, votes, quest: self.quest_edid(info) })
    }

    /// A speaker for a line that names none: the speaker of a line on its path, else one of its topic's lines', else a generic NPC.
    fn default_speaker(&self, path: &[(u32, u32)], info: u32) -> u32 {
        let named = |i: u32| self.want_of(i).speaker.and_then(|b| self.ref_of_base.get(&b).copied());
        for &(_, i) in path {
            if let Some(r) = named(i) {
                return r;
            }
        }
        if let Some(t) = self.d.infos.get(&info).and_then(|x| self.d.topics.get(&x.topic)) {
            for &i in &t.infos {
                if let Some(r) = named(i) {
                    return r;
                }
            }
        }
        // Hadvar's reference in Skyrim.esm when present, else the first placed NPC
        self.ref_of_base.get(&0x0002BF9F).copied().or_else(|| self.story_first_npc()).unwrap_or(0)
    }

    fn story_first_npc(&self) -> Option<u32> {
        self.ref_of_base.iter().find(|(b, _)| self.npcs.contains(b)).map(|(_, &r)| r)
    }

    /// The conditions-both-ways test of one line: each group true with the rest (positive), each false with the rest true (negative).
    pub fn test_conditions(&mut self, info: u32) {
        let (conds, q) = self.conds_of(info);
        let gs = groups(&conds);
        let fallback = self.default_speaker(&[], info);
        let pos = self.want_of(info);
        if let Some(f) = dead_group(&conds) {
            for g in 0..gs.len() {
                self.cond_why.entry((info, g)).or_insert_with(|| format!("positive: dead (function {f} on an empty parameter)"));
            }
        } else if pos.conflicts.is_empty() {
            if let Some(sp) = self.speaker_for(&pos, fallback) {
                self.apply(&pos, sp);
                match self.valid_and_pick(info, sp).0 {
                    Ok(true) => {
                        for g in 0..gs.len() {
                            self.cond_pos.insert((info, g));
                        }
                    }
                    Ok(false) => {
                        for g in 0..gs.len() {
                            self.cond_why.entry((info, g)).or_insert_with(|| "positive: not valid with the derived state".into());
                        }
                    }
                    Err(f) => {
                        for g in 0..gs.len() {
                            self.cond_why.entry((info, g)).or_insert_with(|| format!("unknown: condition {f}"));
                        }
                    }
                }
            }
        }
        for g in 0..gs.len() {
            let Some(mut n) = negate(&conds, q, g) else {
                self.cond_why.entry((info, g)).or_insert_with(|| format!("negative: group unsettable ({})", gs[g].iter().map(|&k| conds[k].func.to_string()).collect::<Vec<_>>().join(",")));
                continue;
            };
            if q != 0 {
                n.running.entry(q).or_insert(true);
                if let Some(dq) = self.d.quests.get(&q) {
                    n.merge(&derive(&dq.conds, q));
                }
            }
            // a speaker group's negation: any other placed NPC
            let sp = match (n.speaker, n.not_speakers.iter().next()) {
                (Some(b), _) => self.ref_of_base.get(&b).copied(),
                (None, Some(&nb)) => self.ref_of_base.iter().find(|(&b, _)| b != nb && self.story_is_npc(b)).map(|(_, &r)| r),
                _ => self.speaker_for(&n, fallback),
            };
            let Some(mut sp) = sp else { continue };
            // an alias group's negation: a speaker that does not fill the alias
            if !n.not_alias.is_empty() {
                let fills: BTreeSet<u32> = n.not_alias.iter().map(|&(q, a)| self.story.model_mut().fill_pub(q, a as i32)).collect();
                if fills.contains(&sp) {
                    match self.ref_of_base.iter().find(|(&b, r)| self.story_is_npc(b) && !fills.contains(r)).map(|(_, &r)| r) {
                        Some(o) => sp = o,
                        None => continue,
                    }
                }
            }
            if !n.conflicts.is_empty() {
                continue;
            }
            self.apply(&n, sp);
            let (v, pick) = self.valid_and_pick(info, sp);
            match v {
                Ok(false) if pick != Some(info) => {
                    self.cond_neg.insert((info, g));
                }
                Ok(true) => {
                    // the line stays valid with one of its condition groups made false: the engine's list would not
                    let u = n.unsettable.is_empty();
                    if u {
                        self.cond_why.entry((info, g)).or_insert_with(|| "negative: still valid".into());
                    }
                }
                _ => {}
            }
        }
    }

    fn story_is_npc(&self, base: u32) -> bool {
        self.npcs.contains(&base)
    }

    /// The party sample (the main quest's speakers, or `pick`'s): for each speaker, every order of three talkers in one pump (one
    /// conversation; the same holder whatever the order; the others told busy with that holder) and in successive pumps (the first
    /// talker holds it); and a party vote on one of its consequential root lines decided once and said once to every game.
    pub fn party_sample(&mut self, pick: &dyn Fn(&str) -> bool) -> String {
        let talk: Vec<u32> = self.talkable().into_iter().filter(|&i| pick(&self.quest_edid(i))).collect();
        // speaker base -> (a line of theirs, a consequential root line of theirs the lab said)
        let mut by: BTreeMap<u32, (u32, Option<u32>)> = BTreeMap::new();
        for &i in &talk {
            let w = self.want_of(i);
            let Some(b) = w.speaker.filter(|b| self.ref_of_base.contains_key(b)) else { continue };
            let root = self.paths.get(&self.d.infos[&i].topic).is_some_and(|p| p.is_empty()) && !self.greeting_topics.contains(&self.d.infos[&i].topic);
            let e = by.entry(b).or_insert((i, None));
            if e.1.is_none() && root && self.said.contains(&i) && talk::consequential(&self.d, i) {
                e.1 = Some(i);
            }
        }
        let perms: [[u16; 3]; 6] = [[1, 2, 3], [1, 3, 2], [2, 1, 3], [2, 3, 1], [3, 1, 2], [3, 2, 1]];
        let (mut orders_ok, mut orders, mut votes_ok, mut votes) = (0, 0, 0, 0);
        let bin = self.repro_bin.clone();
        let mut fails = Vec::new();
        for (&base, &(line, vote_line)) in &by {
            let sp = self.ref_of_base[&base];
            let w = self.want_of(line);
            // one pump, every order
            let mut holders = BTreeSet::new();
            let mut ok = true;
            for p in perms {
                self.apply(&w, sp);
                let mut t = TalkServer::new(None, self.seed);
                t.party_talk = true;
                t.nearby.insert(sp, [1u16, 2, 3].into_iter().collect());
                for &c in &p {
                    t.on_event(c, "talk", &format!("bot{c} 1 {sp:08X}"));
                }
                let mut walk = Walk::default();
                let outs = self.flush(&mut t, &mut walk);
                let opened: Vec<u16> = outs.iter().filter(|o| o.name == "talking").filter_map(|o| o.payload.split_whitespace().nth(2)?.parse().ok()).collect();
                let busy: Vec<(Option<u16>, u16)> = outs.iter().filter(|o| o.name == "busy").filter_map(|o| Some((o.to, o.payload.split_whitespace().nth(2)?.parse().ok()?))).collect();
                let refused = outs.iter().any(|o| o.name == "refused");
                if refused {
                    ok = false;
                    break;
                }
                let h = opened.first().copied();
                let _ = busy;
                // in the order told: never two conversations with the NPC at once, a busy names the one holding it (a greeting said
                // without a menu ends its conversation at once; the next talker then opens their own)
                let mut cur: Option<u16> = None;
                for o in &outs {
                    let f: Vec<&str> = o.payload.split_whitespace().collect();
                    match o.name {
                        "talking" => {
                            if cur.is_some() {
                                ok = false;
                            }
                            cur = f.get(2).and_then(|x| x.parse().ok());
                        }
                        "end" => cur = None,
                        "busy" => {
                            let hh: Option<u16> = f.get(2).and_then(|x| x.parse().ok());
                            if hh.is_none() || hh != cur || o.to == cur {
                                ok = false;
                            }
                        }
                        _ => {}
                    }
                }
                holders.insert(h);
            }
            // successive pumps: the first talker holds it
            let mut seq_ok = true;
            for p in perms {
                self.apply(&w, sp);
                let mut t = TalkServer::new(None, self.seed);
                t.party_talk = true;
                t.nearby.insert(sp, [1u16, 2, 3].into_iter().collect());
                t.on_event(p[0], "talk", &format!("bot{} 1 {sp:08X}", p[0]));
                let mut walk = Walk::default();
                let first = self.flush(&mut t, &mut walk);
                let ended = first.iter().any(|o| o.name == "end");
                t.on_event(p[1], "talk", &format!("bot{} 1 {sp:08X}", p[1]));
                t.on_event(p[2], "talk", &format!("bot{} 1 {sp:08X}", p[2]));
                let second = self.flush(&mut t, &mut walk);
                let busy_to_first = second.iter().filter(|o| o.name == "busy").all(|o| o.payload.split_whitespace().nth(2) == Some(&p[0].to_string()));
                if !ended && !(busy_to_first && second.iter().filter(|o| o.name == "busy").count() == 2) {
                    seq_ok = false;
                }
            }
            orders += 1;
            if ok && seq_ok && holders.len() == 1 {
                orders_ok += 1;
            } else {
                fails.push(format!("talker orders at {base:08X} (ref {sp:08X}): one pump {} (holders {:?}), successive {}", ok, holders, seq_ok));
                self.fail("party-order", line, format!("three talkers at speaker {base:08X}: one-pump ok {ok}, holders {holders:?}, successive ok {seq_ok}"), format!("{bin} --party --scope {}", self.quest_edid(line)));
            }
            // the party vote
            let Some(v) = vote_line else { continue };
            votes += 1;
            let topic = self.d.infos[&v].topic;
            let wv = self.want_of(v);
            self.apply(&wv, sp);
            let mut t = TalkServer::new(None, self.seed);
            t.party_talk = true;
            t.nearby.insert(sp, [1u16, 2, 3].into_iter().collect());
            let mut walk = Walk::default();
            t.on_event(1, "talk", &format!("bot1 1 {sp:08X}"));
            let outs = self.flush(&mut t, &mut walk);
            let conv = Self::read(&outs, &mut walk);
            let mut verdict = String::new();
            // the menu's own line for a topic is what the vote is about: choose a consequential one (the root line asked for, else any)
            let menu = walk.menus.last().cloned().unwrap_or_default();
            let choice = menu.iter().find(|&&(tp, i)| tp == topic && talk::consequential(&self.d, i)).or_else(|| menu.iter().find(|&&(_, i)| talk::consequential(&self.d, i))).copied();
            let (topic, v) = match choice {
                Some(c) => c,
                None => {
                    votes -= 1; // nothing consequential on offer with this state: not a vote case
                    continue;
                }
            };
            if let (Some(conv), false) = (conv, walk.ended) {
                t.on_event(1, "choose", &format!("bot1 2 {conv} {topic:08X}"));
                let outs = self.flush(&mut t, &mut walk);
                let id: Option<u32> = outs.iter().find(|o| o.name == "voting").and_then(|o| o.payload.split_whitespace().nth(2)?.parse().ok());
                match id {
                    Some(id) => {
                        let frags_before = walk.frags.len();
                        t.ballot(id, 1, &[0], true);
                        t.ballot(id, 2, &[0], true);
                        t.ballot(id, 3, &[0], true);
                        t.tick_votes(t.clock + 1.0, &|_, _| true);
                        let outs = self.flush(&mut t, &mut walk);
                        let said: Vec<&talk::Out> = outs.iter().filter(|o| o.name == "line" && o.payload.ends_with(&format!(" v{id}"))).collect();
                        let to_all = said.iter().all(|o| o.to.is_none());
                        let ran = walk.frags[frags_before..].iter().filter(|f| f.info == v && !f.end).count();
                        let has_begin = self.d.infos[&v].fragment.as_ref().is_some_and(|f| f.begin.is_some());
                        if said.len() == 1 && to_all && said[0].payload.contains(&format!("{v:08X}")) && (!has_begin || ran == 1) {
                            votes_ok += 1;
                        } else {
                            verdict = format!("decided: {} lines marked v{id} (to all {to_all}), begin fragment ran {ran}x", said.len());
                        }
                    }
                    None => verdict = format!("no vote opened for consequential line {v:08X} (menu {:?})", walk.menus.last()),
                }
            } else {
                verdict = format!("no conversation held (said {:?}, refused {:?})", walk.said.len(), walk.refused);
            }
            if !verdict.is_empty() {
                fails.push(format!("vote at {base:08X}: {verdict}"));
                self.fail("party-vote", v, verdict, format!("{bin} --party --scope {}", self.quest_edid(v)));
            }
        }
        format!(
            "party sample: {} speakers; talker orders (6 in one pump, 6 in successive pumps) {orders_ok}/{orders}; party votes decided once and said once to all {votes_ok}/{votes}{}",
            by.len(),
            if fails.is_empty() { String::new() } else { format!("\n  {}", fails.iter().take(10).cloned().collect::<Vec<_>>().join("\n  ")) }
        )
    }

    /// Runs the lab over the infos `pick` selects: every line, every choice edge, every condition both ways.
    pub fn run(&mut self, pick: &dyn Fn(&str) -> bool) -> Coverage {
        let talk: Vec<u32> = self.talkable().into_iter().filter(|&i| pick(&self.quest_edid(i))).collect();
        let all: usize = self.d.infos.iter().filter(|(&k, i)| !i.deleted && pick(&self.quest_edid(k))).count();
        let bin = self.repro_bin.clone();
        for &i in &talk {
            if self.said.contains(&i) {
                continue;
            }
            let topic = self.d.infos[&i].topic;
            let path = self.paths.get(&topic).cloned().unwrap_or_default();
            self.walk_to(&path, i, format!("{bin} --info {i:08X}"));
        }
        // edges: W offers T, T answers Y
        let mut edges = Vec::new();
        for &w in &talk {
            for &t in &self.d.infos[&w].choices {
                for &y in self.d.topics.get(&t).map(|x| x.infos.as_slice()).unwrap_or(&[]) {
                    if self.d.infos.get(&y).is_some_and(|x| !x.deleted) {
                        edges.push((w, t, y));
                    }
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        for &(w, t, y) in &edges {
            if self.edges_taken.contains(&(w, t, y)) {
                continue;
            }
            let wt = self.d.infos[&w].topic;
            let mut path = self.paths.get(&wt).cloned().unwrap_or_default();
            path.push((wt, w));
            let _ = t;
            self.walk_to(&path, y, format!("{bin} --edge {w:08X}:{y:08X}"));
        }
        // conditions both ways
        let mut nconds = 0;
        for &i in &talk {
            let n = groups(&self.d.infos[&i].conds).len();
            nconds += n;
            if n > 0 {
                self.test_conditions(i);
            }
        }
        let tset: BTreeSet<u32> = talk.iter().copied().collect();
        let mut c = Coverage {
            lines: talk.len(),
            lines_said: talk.iter().filter(|i| self.said.contains(i)).count(),
            edges: edges.len(),
            edges_taken: edges.iter().filter(|e| self.edges_taken.contains(e)).count(),
            conds: nconds,
            conds_pos: self.cond_pos.iter().filter(|(i, _)| tset.contains(i)).count(),
            conds_neg: self.cond_neg.iter().filter(|(i, _)| tset.contains(i)).count(),
            conds_both: self.cond_pos.iter().filter(|k| tset.contains(&k.0) && self.cond_neg.contains(k)).count(),
            out_of_talk: all - talk.len(),
            uncovered_why: BTreeMap::new(),
            cond_why: BTreeMap::new(),
            cond_examples: BTreeMap::new(),
            edges_missed: (0, 0, 0),
        };
        for &(w, _, y) in &edges {
            if self.edges_taken.contains(&(w, 0, 0)) || self.edges_taken.iter().any(|e| e.0 == w && e.2 == y) {
                continue;
            }
            let mut both = self.want_of(w);
            both.merge(&self.want_of(y));
            if !both.conflicts.is_empty() {
                c.edges_missed.2 += 1;
            } else if !self.said.contains(&y) {
                c.edges_missed.0 += 1;
            } else {
                c.edges_missed.1 += 1;
            }
        }
        for &i in &talk {
            for g in 0..groups(&self.d.infos[&i].conds).len() {
                let (p, n) = (self.cond_pos.contains(&(i, g)), self.cond_neg.contains(&(i, g)));
                if p && n {
                    continue;
                }
                let why = self.cond_why.get(&(i, g)).cloned().unwrap_or_else(|| format!("{} untested", if p { "negative" } else { "positive" }));
                // an unsettable group keeps its functions (what the derivation lacks)
                let key = if why.contains("unsettable") { why.clone() } else { why.split(" (").next().unwrap_or(&why).to_string() };
                let ex = c.cond_examples.entry(key.clone()).or_default();
                if ex.len() < 4 && !ex.contains(&i) {
                    ex.push(i);
                }
                *c.cond_why.entry(key).or_insert(0) += 1;
            }
        }
        for (i, why) in &self.uncovered {
            if tset.contains(i) && !self.said.contains(i) {
                let key = why.split(" (").next().unwrap_or(why).split(':').take(2).collect::<Vec<_>>().join(":");
                let key = if key.starts_with("shadowed by") {
                    "shadowed".to_string()
                } else if key.starts_with("unreachable") {
                    "unreachable (another line is said instead whenever it holds)".to_string()
                } else if key.starts_with("conflict") {
                    "conflict (its own conditions and its path's contradict)".to_string()
                } else {
                    key
                };
                *c.uncovered_why.entry(key).or_insert(0) += 1;
            }
        }
        c
    }
}
