//! Dialogue decisions, decompiled from SkyrimVR.exe 1.4.15 (docs/re/AI.md section 14): which info a topic gives
//! (`TESTopic::sub_14038FB30`, SE 25017), which greeting an NPC says (SE 19117, the blocking branch SE 34459, the
//! Story Manager's Hello pick SE 31725), the player's topic menu (`MenuTopicManager::RefreshBranches`, SE 34450, and
//! the choices of `SelectNextTopicInfo`, SE 34460), what saying a line records (SE 25075: said, said recently, the
//! TopicInfo event that runs the info's fragments), when said-recently entries expire (SE 39609), and when an NPC
//! greets the player or makes idle chatter (SE 38601).
//!
//! The data is tools/re/dialogue_export.py's `dialogue.txt`. Conditions run through `conditions::list_true` with the
//! speaker as subject and the player as target, like the engine (`ConditionCheckParams(speaker, player, quest)`).
use super::conditions::{list_true, CondEnv, FormId, Item, Solution, Unsupported};
use super::engine_rng::{mt_below, mt_range, mt_u32};
use super::sandbox::RefId;
use crate::rng::Rolls;
use std::collections::{BTreeMap, BTreeSet};

/// INFO ENAM flags (TESTopicInfo +0x3C, u16).
pub mod info_flag {
    pub const GOODBYE: u16 = 0x0001;
    pub const RANDOM: u16 = 0x0002;
    pub const SAY_ONCE: u16 = 0x0004;
    /// Saying the info does not set its "said" byte (+0x3A) (SE 25075 tests bit 4; xEdit leaves it unnamed).
    pub const NOT_MARKED_SAID: u16 = 0x0010;
    pub const RANDOM_END: u16 = 0x0020;
    pub const INVISIBLE_CONTINUE: u16 = 0x0040;
    pub const WALK_AWAY: u16 = 0x0080;
    pub const WALK_AWAY_INVISIBLE_IN_MENU: u16 = 0x0100;
    pub const FORCE_SUBTITLE: u16 = 0x0200;
    pub const CAN_MOVE_WHILE_GREETING: u16 = 0x0400;
    pub const AUDIO_OUTPUT_OVERRIDE: u16 = 0x2000;
}

/// DIAL DATA byte 0 (TESTopic +0x30): the topic's random infos are all used before any repeats.
pub const DO_ALL_BEFORE_REPEATING: u8 = 0x01;
/// DLBR DNAM (BGSDialogueBranch +0x20).
pub mod branch_flag {
    pub const TOP_LEVEL: u32 = 0x1;
    pub const BLOCKING: u32 = 0x2;
    pub const EXCLUSIVE: u32 = 0x4;
}
/// Topic categories (the engine's subtype table 0x141E93B18).
pub const CAT_TOPIC: u8 = 0;
pub const CAT_FAVOR: u8 = 1;
pub const CAT_MISC: u8 = 7;
/// Subtypes (index into 0x141E93B18).
pub const SUB_RUMORS: u16 = 2;
pub const SUB_GOODBYE: u16 = 78;
pub const SUB_HELLO: u16 = 79;
/// SE 38606 case 0xE says (7, 0x59) to the reference it is pursuing.
pub const SUB_PURSUE: u16 = 89;
pub const SUB_IDLE: u16 = 94;
/// Branch category (DLBR TNAM, +0x38): 0 player dialogue, 1 command.
pub const BRANCH_PLAYER: u32 = 0;
pub const BRANCH_COMMAND: u32 = 1;

#[derive(Clone, Debug, Default)]
pub struct Quest {
    pub edid: String,
    /// QUST DNAM flags (TESQuest +0xDC as loaded).
    pub flags: u16,
    /// TESQuest +0xDE: the Story Manager's running-quest list is sorted by it (descending).
    pub priority: u8,
    /// The dialogue conditions (TESQuest +0x108).
    pub conds: Vec<Item>,
}

#[derive(Clone, Debug, Default)]
pub struct Branch {
    pub edid: String,
    pub quest: FormId,
    pub category: u32,
    pub flags: u32,
    pub start: FormId,
}

#[derive(Clone, Debug, Default)]
pub struct Topic {
    pub edid: String,
    pub quest: FormId,
    pub branch: FormId,
    pub category: u8,
    pub subtype: u16,
    pub flags: u8,
    /// The menu priority byte (TESTopic +0x37), from PNAM by `priority_byte`.
    pub priority: u8,
    /// The infos in the topic's runtime order (TESTopic +0x48), an info twice where the loader put it twice.
    pub infos: Vec<FormId>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fragment {
    pub script: String,
    pub begin: Option<String>,
    pub end: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub topic: FormId,
    pub flags: u16,
    /// ENAM reset hours as stored: hours = reset / 65535 * 24.
    pub reset: u16,
    pub shared: FormId,
    pub choices: Vec<FormId>,
    pub conds: Vec<Item>,
    pub deleted: bool,
    /// The responses the engine reads for it (the shared-info chain's end's TRDTs).
    pub responses: u32,
    pub fragment: Option<Fragment>,
}

#[derive(Clone, Debug, Default)]
pub struct Dialogue {
    pub quests: BTreeMap<FormId, Quest>,
    pub branches: BTreeMap<FormId, Branch>,
    pub topics: BTreeMap<FormId, Topic>,
    pub infos: BTreeMap<FormId, Info>,
    /// Each quest's topics in load order (the quest's per-category arrays, TESQuest +0x120.. / +0x178.., filled as the
    /// topics initialise).
    pub quest_topics: BTreeMap<FormId, Vec<FormId>>,
    /// Each quest's branches in load order.
    pub quest_branches: BTreeMap<FormId, Vec<FormId>>,
}

/// The DIAL loader's PNAM rule (SE 24996): above 100 -> 255, 1..=100 -> truncated, below 1 -> 0.
pub fn priority_byte(p: f32) -> u8 {
    if p > 100.0 {
        255
    } else if p >= 1.0 {
        p as i32 as u8
    } else {
        0
    }
}

fn hex(s: &str) -> Result<u32, String> {
    u32::from_str_radix(s, 16).map_err(|_| format!("bad hex {s:?}"))
}

impl Dialogue {
    /// dialogue_export.py's text (unknown lines are skipped, so a newer export still loads).
    pub fn parse(text: &str) -> Result<Dialogue, String> {
        let mut d = Dialogue::default();
        let mut cur_info: Option<FormId> = None;
        let mut seen_info: BTreeSet<FormId> = BTreeSet::new();
        for line in text.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 2 {
                continue;
            }
            let field = |k: &str| f.iter().find_map(|x| x.strip_prefix(k));
            let hf = |k: &str| field(k).map(hex).transpose().map(|v| v.unwrap_or(0));
            match f[0] {
                "Q" => {
                    let q = d.quests.entry(hex(f[1])?).or_default();
                    q.edid = f.get(2).unwrap_or(&"-").to_string();
                    q.flags = hf("flags=")? as u16;
                    q.priority = field("priority=").and_then(|v| v.parse().ok()).unwrap_or(0);
                }
                "QC" => {
                    let it = Item::from_export(&f[2..]).ok_or_else(|| format!("bad condition: {line}"))?;
                    d.quests.entry(hex(f[1])?).or_default().conds.push(it);
                }
                "B" => {
                    let id = hex(f[1])?;
                    let b = Branch {
                        edid: f.get(2).unwrap_or(&"-").to_string(),
                        quest: hf("quest=")?,
                        category: field("cat=").and_then(|v| v.parse().ok()).unwrap_or(0),
                        flags: hf("flags=")?,
                        start: hf("start=")?,
                    };
                    d.quest_branches.entry(b.quest).or_default().push(id);
                    d.branches.insert(id, b);
                }
                "D" => {
                    let id = hex(f[1])?;
                    let t = Topic {
                        edid: f.get(2).unwrap_or(&"-").to_string(),
                        quest: hf("quest=")?,
                        branch: hf("branch=")?,
                        category: field("cat=").and_then(|v| v.parse().ok()).unwrap_or(0),
                        subtype: field("subtype=").and_then(|v| v.parse().ok()).unwrap_or(0),
                        flags: hf("flags=")? as u8,
                        priority: priority_byte(field("priority=").and_then(|v| v.parse().ok()).unwrap_or(0.0)),
                        infos: Vec::new(),
                    };
                    d.quest_topics.entry(t.quest).or_default().push(id);
                    d.topics.insert(id, t);
                }
                "I" => {
                    let id = hex(f[1])?;
                    let topic = hex(f.get(2).ok_or("I: no topic")?)?;
                    d.topics.entry(topic).or_default().infos.push(id);
                    cur_info = Some(id);
                    if !seen_info.insert(id) {
                        cur_info = None; // a second place: its lines were with the first
                        continue;
                    }
                    let choices = match field("choices=") {
                        Some("-") | None => Vec::new(),
                        Some(v) => v.split(',').map(hex).collect::<Result<_, _>>()?,
                    };
                    d.infos.insert(
                        id,
                        Info {
                            topic,
                            flags: hf("flags=")? as u16,
                            reset: field("reset=").and_then(|v| v.parse().ok()).unwrap_or(0),
                            shared: hf("shared=")?,
                            choices,
                            conds: Vec::new(),
                            deleted: field("deleted=") == Some("1"),
                            responses: field("responses=").and_then(|v| v.parse().ok()).unwrap_or(0),
                            fragment: None,
                        },
                    );
                }
                "IC" => {
                    let id = hex(f[1])?;
                    if cur_info == Some(id) {
                        let it = Item::from_export(&f[2..]).ok_or_else(|| format!("bad condition: {line}"))?;
                        d.infos.get_mut(&id).unwrap().conds.push(it);
                    }
                }
                "IF" => {
                    let id = hex(f[1])?;
                    let opt = |k: &str| field(k).filter(|v| *v != "-").map(String::from);
                    if let Some(inf) = d.infos.get_mut(&id) {
                        inf.fragment = Some(Fragment { script: f.get(2).unwrap_or(&"").to_string(), begin: opt("begin="), end: opt("end=") });
                    }
                }
                _ => {}
            }
        }
        Ok(d)
    }

    pub fn topic_by_edid(&self, edid: &str) -> Option<FormId> {
        self.topics.iter().find(|(_, t)| t.edid == edid).map(|(&k, _)| k)
    }
}

/// The dialogue state the engine keeps: TESTopicInfo +0x3A ("said"), the runtime 0x8000 info flag ("used" in a topic
/// that does all before repeating), and the player's said-recently map (PlayerCharacter +0xBC0: info -> when).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub said: BTreeSet<FormId>,
    pub used: BTreeSet<FormId>,
    pub recent: BTreeMap<FormId, Stamp>,
    /// (r621) The actors a player has talked to: the engine's form flag 0x40 of each (GetTalkedToPC, docs/re/AI.md 2173: the reader,
    /// 0x1402E7670). The server sets it when it grants a conversation with the actor (sk-sim talk.rs `Talks::talk`, after the greeting
    /// is decided): one set for the campaign, so any party member's talk sets it for every player, the same on every screen.
    pub talked: BTreeSet<FormId>,
    /// Not the engine's: the topics and candidates the last decision left out because their pick reads a condition the
    /// server does not serve (`drop_unknown`), for the caller to log and drain (`take_dropped`). Never saved.
    pub dropped: Vec<Unsupported>,
}

/// The most drop records a `State` holds between drains (a caller that never drains does not grow it without bound).
const MAX_DROPPED: usize = 64;

impl State {
    /// The drop records since the last call.
    pub fn take_dropped(&mut self) -> Vec<Unsupported> {
        std::mem::take(&mut self.dropped)
    }
    /// The engine's state alone (`said`, `used`, `recent`, `talked`), for comparing and saving.
    pub fn same_engine_state(&self, o: &State) -> bool {
        self.said == o.said && self.used == o.used && self.recent == o.recent && self.talked == o.talked
    }
}

/// "Never guess", kept narrow: a topic (or a Story Manager candidate) whose pick reads a condition the server does not serve is
/// left out of this decision and recorded (`State::dropped`), instead of refusing the whole conversation. Where the engine's
/// choice of other entries hangs on it (a Blocking topic hides the top level, a Rumors topic hides the other Rumors, a Hello
/// candidate that may stop the Story Manager's search), the callers hide those too, so what is shown is always a subset of
/// what the engine shows: no line whose conditions are unknown is ever said, and none the engine would hide is shown.
fn drop_unknown(st: &mut State, u: Unsupported) {
    if st.dropped.len() < MAX_DROPPED {
        st.dropped.push(u);
    }
}

/// When an info was said: the packed date `((year << 4 | month) << 9) | day` and the hour (SE 39606).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    pub date: u32,
    pub hour: f32,
}

/// The calendar as SE 40300 caches it each frame (0x142FFF2C8..): GameYear, GameMonth, GameDay (a byte), GameHour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameDate {
    pub year: i32,
    pub month: i32,
    pub day: i8,
    pub hour: f32,
}

impl GameDate {
    /// The calendar `days` game days after midnight of (`year`, `month` 0-based, `day`): the engine's month lengths
    /// (Calendar, 31 28 31 30 31 30 31 31 30 31 30 31).
    pub fn from_days(start: (i32, i32, i8), days: f64) -> GameDate {
        const LEN: [i32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let (mut y, mut m, mut d) = (start.0, start.1, start.2 as i32);
        let whole = days.max(0.0).floor() as i64;
        for _ in 0..whole {
            d += 1;
            if d > LEN[m as usize % 12] {
                d = 1;
                m += 1;
                if m > 11 {
                    m = 0;
                    y += 1;
                }
            }
        }
        GameDate { year: y, month: m, day: d as i8, hour: ((days.max(0.0) - whole as f64) * 24.0) as f32 }
    }

    fn packed(&self) -> u32 {
        (((self.year << 4) | self.month) << 9 | self.day as i32) as u32
    }
}

/// The TopicInfo event the engine sends (ScriptEventSourceHolder +0xEC8, SE 25138): 0 when the line starts (Say,
/// SetRootTopicInfo), 1 when it ends (the sound's callback, AdvanceCurrentResponse, EndDialogue). The Papyrus VM runs
/// the info's Begin / End fragment for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopicInfoEvent {
    Begin,
    End,
}

fn solution(topic: &Topic, speaker: RefId, player: RefId) -> Solution {
    Solution { subject: speaker, target: player, quest: topic.quest, package: 0 }
}

/// `TESTopicInfo::sub_140392D90` (SE 25074): not deleted; not (say once and said); the quest's dialogue conditions
/// (again: the picker checked them once already, and GetRandomPercent draws twice); the info's own conditions.
#[allow(clippy::too_many_arguments)]
pub fn info_valid(d: &Dialogue, info: FormId, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &State, rolls: &mut Rolls) -> Result<bool, Unsupported> {
    let Some(inf) = d.infos.get(&info) else { return Ok(false) };
    if inf.deleted || (inf.flags & info_flag::SAY_ONCE != 0 && st.said.contains(&info)) {
        return Ok(false);
    }
    let Some(topic) = d.topics.get(&inf.topic) else { return Ok(false) };
    let sol = solution(topic, speaker, player);
    if topic.quest != 0 {
        let qc = d.quests.get(&topic.quest).map(|q| q.conds.as_slice()).unwrap_or(&[]);
        if !list_true(qc, &sol, env, rolls).map_err(|u| u.at(topic.quest))? {
            return Ok(false);
        }
    }
    list_true(&inf.conds, &sol, env, rolls).map_err(|u| u.at(info))
}

/// Why `info_valid` is what it is: the quest's dialogue conditions (prefixed "quest") and the info's own, each item with
/// what it saw (`conditions::explain`), plus the said-once / deleted gates. Draws nothing from `rolls`.
pub fn info_explain(d: &Dialogue, info: FormId, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &State, rolls: &Rolls) -> Vec<String> {
    let Some(inf) = d.infos.get(&info) else { return vec![format!("info {info:08X} not in the dialogue")] };
    let mut out = Vec::new();
    if inf.deleted {
        out.push("FALSE deleted".to_string());
    }
    if inf.flags & info_flag::SAY_ONCE != 0 && st.said.contains(&info) {
        out.push("FALSE say-once and said".to_string());
    }
    let Some(topic) = d.topics.get(&inf.topic) else { return out };
    let sol = solution(topic, speaker, player);
    if topic.quest != 0 {
        let qc = d.quests.get(&topic.quest).map(|q| q.conds.as_slice()).unwrap_or(&[]);
        out.extend(super::conditions::explain(qc, &sol, env, rolls).into_iter().map(|l| format!("quest {l}")));
    }
    out.extend(super::conditions::explain(&inf.conds, &sol, env, rolls));
    out
}

/// The reset-hours gate of both pickers: `(float)reset * (1/65535) <= 0` or not said recently (SE 39608).
fn not_recent(inf: &Info, info: FormId, st: &State) -> bool {
    inf.reset as f32 * f32::from_bits(0x3780_0080) <= 0.0 || !st.recent.contains_key(&info)
}

/// `TESTopic::sub_14038FB30` (SE 25017) as the greeting, Say and the menu call it: the topic's info for the speaker.
///
/// The quest must be running (its +0xDC bit 0 set, bit 7 clear, +0x248 empty: `CondEnv::quest_running`) and pass its
/// dialogue conditions. Then the infos in order: the first valid non-random info is the answer unless a random one came
/// before it; random infos collect (a topic that does all before repeating sets aside the used ones) until a non-random
/// info or one flagged Random End; the answer is one of the collected at `u32 % n` (no draw for one). When all of a
/// do-all topic's random infos are used, their marks clear and they all collect again.
pub fn pick_info(d: &Dialogue, topic_id: FormId, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<Option<FormId>, Unsupported> {
    let Some(topic) = d.topics.get(&topic_id) else { return Ok(None) };
    let do_all = topic.flags & DO_ALL_BEFORE_REPEATING != 0;
    let mut fresh: Vec<FormId> = Vec::new();
    let mut used: Vec<FormId> = Vec::new();
    let quest_ok = topic.quest != 0 && env.quest_running(topic.quest) && {
        let qc = d.quests.get(&topic.quest).map(|q| q.conds.as_slice()).unwrap_or(&[]);
        list_true(qc, &solution(topic, speaker, player), env, rolls).map_err(|u| u.at(topic.quest))?
    };
    if quest_ok {
        for &info in &topic.infos {
            let Some(inf) = d.infos.get(&info) else { continue };
            if !(not_recent(inf, info, st) && info_valid(d, info, speaker, player, env, st, rolls)?) {
                continue;
            }
            let stop = inf.flags & info_flag::RANDOM_END != 0;
            if inf.flags & info_flag::RANDOM == 0 {
                if fresh.is_empty() {
                    return Ok(Some(info));
                }
                break;
            }
            if !do_all || !st.used.contains(&info) {
                fresh.push(info);
            } else {
                used.push(info);
            }
            if stop {
                break;
            }
        }
    }
    if fresh.is_empty() && do_all && !used.is_empty() {
        for &u in &used {
            st.used.remove(&u);
        }
        fresh = used;
    }
    if fresh.is_empty() {
        return Ok(None);
    }
    let k = if fresh.len() < 2 { 0 } else { mt_below(rolls, fresh.len() as u32) as usize };
    Ok(Some(fresh[k]))
}

/// `TESTopic::sub_140390000` (SE 25018), the Story Manager's per-topic collector: valid infos join the shared list
/// (the first of any kind; after that only Random or Random End ones); a non-random or Random End info stops the
/// search. The quest's running state is not checked here (the Story Manager only walks running quests); its dialogue
/// conditions are. Returns whether to stop.
#[allow(clippy::too_many_arguments)]
fn collect(d: &Dialogue, topic_id: FormId, list: &mut Vec<FormId>, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<bool, Unsupported> {
    let Some(topic) = d.topics.get(&topic_id) else { return Ok(false) };
    let do_all = topic.flags & DO_ALL_BEFORE_REPEATING != 0;
    let mut used: Vec<FormId> = Vec::new();
    let mut stop = false;
    let qc = d.quests.get(&topic.quest).map(|q| q.conds.as_slice()).unwrap_or(&[]);
    // an unknown (the quest's dialogue conditions or an info's) may be a line that stops the search: the search stops there,
    // keeping what was collected before it (a subset of the engine's list either way; `drop_unknown`)
    let quest_ok = match list_true(qc, &solution(topic, speaker, player), env, rolls) {
        Ok(v) => v,
        Err(u) => {
            drop_unknown(st, u.at(topic.quest));
            return Ok(true);
        }
    };
    if quest_ok {
        for &info in &topic.infos {
            let Some(inf) = d.infos.get(&info) else { continue };
            let valid = match not_recent(inf, info, st).then(|| info_valid(d, info, speaker, player, env, st, rolls)) {
                None | Some(Ok(false)) => false,
                Some(Ok(true)) => true,
                Some(Err(u)) => {
                    drop_unknown(st, u);
                    return Ok(true);
                }
            };
            if !valid {
                continue;
            }
            if !do_all || !st.used.contains(&info) {
                if list.is_empty() || inf.flags & (info_flag::RANDOM | info_flag::RANDOM_END) != 0 {
                    list.push(info);
                }
                if inf.flags & info_flag::RANDOM == 0 || inf.flags & info_flag::RANDOM_END != 0 {
                    stop = true;
                }
            } else {
                used.push(info);
            }
            if stop {
                break;
            }
        }
    }
    if do_all && list.is_empty() && !used.is_empty() {
        for &u in &used {
            st.used.remove(&u);
            list.push(u);
        }
    }
    Ok(stop)
}

/// `BGSStoryTeller::sub_1404D9300` (SE 31725): a (category, subtype) line from every running quest in the Story
/// Manager's order (`Teller`): each quest's topics of that kind (in load order) collect until one stops the search;
/// then one of the collected at `u32 % n` (the draw happens even for one). The pick of a do-all topic is marked used.
#[allow(clippy::too_many_arguments)]
pub fn story_pick(d: &Dialogue, teller: &Teller, category: u8, subtype: u16, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<Option<FormId>, Unsupported> {
    let mut list = Vec::new();
    'quests: for &q in &teller.running {
        for &t in d.quest_topics.get(&q).map(|v| v.as_slice()).unwrap_or(&[]) {
            let topic = &d.topics[&t];
            if topic.category != category || topic.subtype != subtype {
                continue;
            }
            if collect(d, t, &mut list, speaker, player, env, st, rolls)? {
                break 'quests;
            }
        }
    }
    if list.is_empty() {
        return Ok(None);
    }
    let k = (mt_u32(rolls) as u64 % list.len() as u64) as usize;
    let info = list[k];
    if d.topics.get(&d.infos[&info].topic).is_some_and(|t| t.flags & DO_ALL_BEFORE_REPEATING != 0) {
        st.used.insert(info);
    }
    Ok(Some(info))
}

/// `MenuTopicManager::sub_14056FF20` (SE 34459): a Blocking branch that has something to say. Over the running quests
/// in order, each quest's branches: Blocking, with a starting topic, of category Player, or Command while no Command
/// one was found yet; the first Player one whose starting topic gives an info wins, else the first such Command one.
/// (Within a quest the engine walks its branches in a hash table keyed by address; here they go in load order.)
pub fn blocking_branch(d: &Dialogue, teller: &Teller, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<Option<FormId>, Unsupported> {
    let mut command: Option<FormId> = None;
    for &q in &teller.running {
        for &b in d.quest_branches.get(&q).map(|v| v.as_slice()).unwrap_or(&[]) {
            let br = &d.branches[&b];
            if br.flags & branch_flag::BLOCKING == 0 || br.start == 0 {
                continue;
            }
            if !(br.category == BRANCH_PLAYER || (command.is_none() && br.category == BRANCH_COMMAND)) {
                continue;
            }
            // a branch whose starting topic reads an unknown is passed over (`drop_unknown`)
            let picked = match pick_info(d, br.start, speaker, player, env, st, rolls) {
                Ok(p) => p,
                Err(u) => {
                    drop_unknown(st, u);
                    None
                }
            };
            if picked.is_some() {
                if br.category == BRANCH_PLAYER {
                    return Ok(Some(b));
                }
                command = Some(b);
            }
        }
    }
    Ok(command)
}

/// `Character::sub_1402865B0` (SE 19117): the greeting. The speaker's own branch (Actor vfunc +0x268, e.g. a Dialogue
/// package's) if it has one, else a Blocking branch; its starting topic's info. With neither, the Story Manager's
/// Hello (7, 79).
#[allow(clippy::too_many_arguments)]
pub fn greeting(d: &Dialogue, teller: &Teller, speaker_branch: Option<FormId>, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<Option<FormId>, Unsupported> {
    let branch = match speaker_branch {
        Some(b) => Some(b),
        None => blocking_branch(d, teller, speaker, player, env, st, rolls)?,
    };
    match branch {
        None => story_pick(d, teller, CAT_MISC, SUB_HELLO, speaker, player, env, st, rolls),
        Some(b) => match d.branches.get(&b).map(|br| br.start).filter(|&s| s != 0) {
            Some(start) => match pick_info(d, start, speaker, player, env, st, rolls) {
                Ok(p) => Ok(p),
                Err(u) => {
                    // the branch's line reads an unknown: no greeting from it (`drop_unknown`)
                    drop_unknown(st, u);
                    Ok(None)
                }
            },
            None => Ok(None),
        },
    }
}

/// TESNPC::Activate (SE 24211): a greeting that is a Goodbye with a single response is just said, without opening the
/// dialogue menu.
pub fn greets_without_menu(d: &Dialogue, info: FormId) -> bool {
    d.infos.get(&info).is_some_and(|i| i.flags & info_flag::GOODBYE != 0 && i.responses == 1)
}

/// A menu entry: the topic and the info it will say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub topic: FormId,
    pub info: FormId,
    /// The choice is the info's walk-away topic shown invisibly (SelectNextTopicInfo sets item +0x4A).
    pub hidden: bool,
}

/// `MenuTopicManager::StartGreeting` (SE 34476) as an "add this topic": its info for the speaker; a topic whose info
/// has no responses is dropped. Favor-category topics and choices go to the end, others to the front.
#[allow(clippy::too_many_arguments)]
fn add_topic(d: &Dialogue, items: &mut Vec<MenuItem>, topic: FormId, to_end: bool, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<Option<MenuItem>, Unsupported> {
    let Some(info) = pick_info(d, topic, speaker, player, env, st, rolls)? else { return Ok(None) };
    add_info(d, items, topic, info, to_end)
}

/// `add_topic`'s second half: the topic's picked info joins the menu (unless it has no responses).
fn add_info(d: &Dialogue, items: &mut Vec<MenuItem>, topic: FormId, info: FormId, to_end: bool) -> Result<Option<MenuItem>, Unsupported> {
    if d.infos.get(&info).map_or(0, |i| i.responses) == 0 {
        return Ok(None);
    }
    let item = MenuItem { topic, info, hidden: false };
    if to_end || d.topics[&topic].category == CAT_FAVOR {
        items.push(item);
    } else {
        items.insert(0, item);
    }
    Ok(Some(item))
}

/// `MenuTopicManager::RefreshBranches` (SE 34450): the player's top-level menu with the speaker. The Story Manager
/// registers each running quest's Player branches (SE 31740: Top-level ones in one list, Blocking non-top-level ones
/// in another); the Blocking list's starting topics are added first, and the top-level list only if none of those was
/// a Blocking branch's topic. Only one Rumors (subtype 2) topic is added. With two or more entries the menu is sorted
/// by the topics' priority byte, highest first (the engine's Shell sort, SE 34500, comparator 0x1405757A0).
pub fn menu(d: &Dialogue, teller: &Teller, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<Vec<MenuItem>, Unsupported> {
    let mut blocking = Vec::new();
    let mut top = Vec::new();
    for &q in &teller.running {
        for &b in d.quest_branches.get(&q).map(|v| v.as_slice()).unwrap_or(&[]) {
            let br = &d.branches[&b];
            if br.category != BRANCH_PLAYER {
                continue;
            }
            if br.flags & branch_flag::TOP_LEVEL != 0 {
                top.push(b);
            } else if br.flags & branch_flag::BLOCKING != 0 {
                blocking.push(b);
            }
        }
    }
    let mut items = Vec::new();
    let mut rumors = false;
    let mut blocked = false;
    let mut add_branches = |list: &[FormId], items: &mut Vec<MenuItem>, st: &mut State, rolls: &mut Rolls, blocked: &mut bool| -> Result<(), Unsupported> {
        for &b in list {
            let start = d.branches[&b].start;
            let Some(t) = d.topics.get(&start) else { continue };
            if t.subtype == SUB_RUMORS && rumors {
                continue;
            }
            let added = match pick_info(d, start, speaker, player, env, st, rolls) {
                Ok(Some(info)) => add_info(d, items, start, info, false)?.is_some(),
                Ok(None) => false,
                Err(u) => {
                    // left out (`drop_unknown`); had it been shown it would hide the top level (a Blocking branch's topic) or the
                    // other Rumors: those are hidden too
                    drop_unknown(st, u);
                    true
                }
            };
            if added {
                if d.branches.get(&t.branch).is_some_and(|tb| tb.flags & branch_flag::BLOCKING != 0) {
                    *blocked = true;
                }
                if t.subtype == SUB_RUMORS {
                    rumors = true;
                }
            }
        }
        Ok(())
    };
    add_branches(&blocking, &mut items, st, rolls, &mut blocked)?;
    if !blocked {
        add_branches(&top, &mut items, st, rolls, &mut blocked)?;
    }
    if items.len() > 1 {
        shell_sort(&mut items, |a, b| {
            let (pa, pb) = (d.topics[&a.topic].priority, d.topics[&b.topic].priority);
            if pa > pb {
                -1
            } else {
                (pa < pb) as i32
            }
        });
    }
    Ok(items)
}

/// SE 34500: Shell sort with Knuth's gaps (h = 3h + 1 while h <= (n - 1) / 9), moving an entry down while the
/// comparator says it goes first (< 0).
fn shell_sort<T: Copy>(v: &mut [T], cmp: impl Fn(&T, &T) -> i32) {
    let last = v.len() as i32 - 1;
    let mut h = 1;
    if last / 9 > 0 {
        while h <= last / 9 {
            h = h * 3 + 1;
        }
    }
    while h >= 1 {
        let mut i = h;
        while i <= last {
            let x = v[i as usize];
            let mut j = i;
            while j >= h && cmp(&x, &v[(j - h) as usize]) < 0 {
                v[j as usize] = v[(j - h) as usize];
                j -= h;
            }
            v[j as usize] = x;
            i += 1;
        }
        h /= 3;
    }
}

/// What follows a said info in the menu (`SelectNextTopicInfo`, SE 34460): its choices (TCLT) in order, each added
/// if it gives an info (appended, not sorted); an empty list means the top-level menu again (or the speaker's own
/// branch). `walk_away` is the info's walk-away topic (TWAT), hidden when the info has flag 0x100.
#[allow(clippy::too_many_arguments)]
pub fn choices(d: &Dialogue, info: FormId, walk_away: FormId, speaker: RefId, player: RefId, env: &dyn CondEnv, st: &mut State, rolls: &mut Rolls) -> Result<Vec<MenuItem>, Unsupported> {
    let Some(inf) = d.infos.get(&info) else { return Ok(Vec::new()) };
    let hide = inf.flags & info_flag::WALK_AWAY_INVISIBLE_IN_MENU != 0;
    let mut items = Vec::new();
    for &t in &inf.choices {
        // a choice whose pick reads an unknown is left out (appended in order: the others do not depend on it)
        let picked = match add_topic(d, &mut items, t, true, speaker, player, env, st, rolls) {
            Ok(p) => p,
            Err(u) => {
                drop_unknown(st, u);
                None
            }
        };
        if let Some(mut it) = picked {
            if t == walk_away && hide {
                it.hidden = true;
                if let Some(last) = items.last_mut() {
                    *last = it;
                }
            }
        }
    }
    Ok(items)
}

/// After an info's last response (`AdvanceToNextLine`, SE 34458).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// Invisible Continue: the next menu is built and its first entry said without the player choosing.
    Continue,
    /// The root info (or this one) is a Goodbye: the conversation ends.
    End,
    /// The player picks from the next menu (`choices`, or the top-level `menu`).
    Choose,
}

pub fn after_line(d: &Dialogue, info: FormId, root_goodbye: bool) -> After {
    let flags = d.infos.get(&info).map_or(0, |i| i.flags);
    if flags & info_flag::INVISIBLE_CONTINUE != 0 {
        After::Continue
    } else if root_goodbye || flags & info_flag::GOODBYE != 0 {
        After::End
    } else {
        After::Choose
    }
}

/// `TESTopicInfo::sub_140392E40` (SE 25075), on both the Begin and the End event: the info is marked said (+0x3A)
/// unless it has flag 0x10, and if it has reset hours the player's said-recently map records when (SE 39606).
/// Returns the event for the Papyrus VM (the info's Begin / End fragment).
pub fn said(d: &Dialogue, st: &mut State, info: FormId, event: TopicInfoEvent, now: &GameDate) -> TopicInfoEvent {
    if let Some(inf) = d.infos.get(&info) {
        if inf.flags & info_flag::NOT_MARKED_SAID == 0 {
            st.said.insert(info);
        }
        if inf.reset as f32 * f32::from_bits(0x3780_0080) != 0.0 {
            st.recent.insert(info, Stamp { date: now.packed(), hour: now.hour });
        }
    }
    event
}

/// `MenuTopicManager::SetRootTopicInfo` (SE 34456): the chosen (or greeting) info of a do-all topic is marked used,
/// then it is said (Begin).
pub fn set_root(d: &Dialogue, st: &mut State, info: FormId, now: &GameDate) -> TopicInfoEvent {
    if d.infos.get(&info).and_then(|i| d.topics.get(&i.topic)).is_some_and(|t| t.flags & DO_ALL_BEFORE_REPEATING != 0) {
        st.used.insert(info);
    }
    said(d, st, info, TopicInfoEvent::Begin, now)
}

/// `PlayerCharacter::sub_1406B4C00` (SE 39609), every player update: said-recently entries expire. With
/// t = said hour + reset / 65535 * 24 (f32): if t > 23 the entry goes once the hour reaches t - 23 on a later date;
/// otherwise on the same date once the hour reaches t, and on a later date while the hour is at or below t. ("Later"
/// is any of day, month or year greater, compared separately.) An info that no longer exists is dropped.
#[allow(clippy::neg_cmp_op_on_partial_ord)] // the COMISS branches as compiled (a NaN hour falls the same way)
pub fn expire(d: &Dialogue, st: &mut State, now: &GameDate) {
    let one = f32::from_bits(0x3780_0080);
    st.recent.retain(|info, s| {
        let Some(inf) = d.infos.get(info) else { return false };
        let t = s.hour + inf.reset as f32 * one * 24.0;
        let (day, month, year) = ((s.date & 0x1FF) as i32, ((s.date >> 9) & 0xF) as i32, ((s.date >> 13) & 0x3FFF) as i32);
        let later = (now.day as i32) > day || now.month > month || now.year > year;
        let erase = if t > 23.0 {
            !(now.hour < t + -23.0) && later
        } else if later {
            !(now.hour > t)
        } else {
            !(now.hour < t)
        };
        !erase
    });
}

/// The Story Manager's running-quest list (BGSStoryTeller +0x58), in its order: started quests are appended, a stopped
/// quest is swap-removed (the last moves into its slot), and after an update that started or dropped one the list is
/// heap-sorted by priority, highest first (SE 31719 with SE 31735 and comparator 0x1404E9BC0). Equal priorities keep
/// whatever order that heap sort leaves, which this reproduces.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Teller {
    pub running: Vec<FormId>,
}

impl Teller {
    /// One update (SE 31719): drop the quests that stopped (swap-remove), append the ones whose start-up finished, in
    /// order, and re-sort if anything changed.
    pub fn update(&mut self, d: &Dialogue, stopped: &[FormId], started: &[FormId]) {
        let mut changed = false;
        let mut k = 0;
        while k < self.running.len() {
            if stopped.contains(&self.running[k]) {
                self.running.swap_remove(k);
                changed = true;
            } else {
                k += 1;
            }
        }
        for &q in started {
            self.running.push(q);
            changed = true;
        }
        if changed {
            self.sort(d);
        }
    }

    /// BeginShutDownQuest (SE 31718): swap-remove without a sort.
    pub fn shut_down(&mut self, q: FormId) {
        if let Some(k) = self.running.iter().position(|&x| x == q) {
            self.running.swap_remove(k);
        }
    }

    fn sort(&mut self, d: &Dialogue) {
        let pri = |q: FormId| d.quests.get(&q).map_or(0, |x| x.priority);
        // comparator: -1 if a's priority is higher, 1 if lower, 0 equal
        let cmp = |a: FormId, b: FormId| -> i32 {
            let (pa, pb) = (pri(a), pri(b));
            if pa > pb {
                -1
            } else {
                (pa < pb) as i32
            }
        };
        let v = &mut self.running;
        let n = v.len();
        if n < 2 {
            return;
        }
        let sift = |v: &mut Vec<FormId>, mut i: usize, end: usize| {
            let x = v[i];
            loop {
                let mut c = 2 * i + 1;
                if c >= end {
                    break;
                }
                if c + 1 < end && cmp(v[c], v[c + 1]) < 0 {
                    c += 1;
                }
                if cmp(v[c], x) < 0 {
                    break;
                }
                v[i] = v[c];
                i = c;
            }
            v[i] = x;
        };
        let mut i = (n / 2) as i32 - 1;
        while i >= 0 {
            sift(v, i as usize, n);
            i -= 1;
        }
        let mut end = n - 1;
        while end > 0 {
            v.swap(0, end);
            sift(v, 0, end);
            end -= 1;
        }
    }
}

/// Greeting and idle chatter (SE 38601, from the high-process update SE 38606), with the GMSTs of the masters:
/// fAIMinGreetingDistance 150 (exe), fAIGreetingTimer 5, fAIExclusiveGreetingTimer 2.5, fIdleChatterCommentTimer 10,
/// fIdleChatterCommentTimerMax 20 (Skyrim.esm).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GreetSettings {
    pub min_greeting_distance: f32,
    pub greeting_timer: f32,
    pub exclusive_greeting_timer: f32,
    pub idle_chatter_min: f32,
    pub idle_chatter_max: f32,
}

pub const GREET: GreetSettings = GreetSettings { min_greeting_distance: 150.0, greeting_timer: 5.0, exclusive_greeting_timer: 2.5, idle_chatter_min: 10.0, idle_chatter_max: 20.0 };

/// The process timers: the greeting timer (process +0x314), the exclusive one (+0x318), the idle chatter timer (+0x298).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GreetClock {
    pub greeting: f32,
    pub exclusive: f32,
    pub chatter: f32,
}

/// What the actor's process sees this update (the gates SE 38601 reads; the server answers them from its model).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GreetView {
    /// The early outs: dead, unconscious, in dialogue, the player in a menu or scene, the actor's voice playing, ...
    pub blocked: bool,
    /// `RequestDetectionLevel(actor, player, 3) > 0`.
    pub detects_player: bool,
    /// The remaining greet gates: Character::sub_1405FC8E0 (can see), no sitting / sleeping state, the player not
    /// flagged, the dialogue target is not the player (or SE 36618), SE 38482.
    pub may_greet: bool,
    /// The package forbids it: interrupt flag 0x1 (Hellos to player) clear, or the actor is doing a favor (SE 36262 0).
    pub hellos_off: bool,
    /// Interrupt flag 0x80 (idle chatter) clear, or doing a favor (SE 36262 7); 0x142FEB76C set.
    pub chatter_off: bool,
    /// The idle chatter gates: no running package procedure override (SE 38818), not SE 36426, and the package is
    /// none or of type 0x12.
    pub may_chatter: bool,
    /// The actor's current dialogue target is the player.
    pub talking_to_player: bool,
    /// Squared distance to the player (`TESObjectREFR::sub_140299B40`).
    pub dist_sq: f32,
}

/// What the update does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Greet {
    Nothing,
    /// Say the greeting (`greeting`), then `started_greeting` the clock if a line began.
    Hello,
    /// Say a (7, 94) Idle line through the Story Manager (SE 38350).
    IdleChatter,
}

impl GreetClock {
    /// SE 38606: the greeting timers run down only while the actor detects the player and is not in dialogue.
    pub fn tick(&mut self, dt: f32, detects_player: bool, in_dialogue: bool) {
        if !in_dialogue && detects_player {
            self.greeting -= dt;
            self.exclusive -= dt;
        }
    }

    /// SE 38601's decision.
    pub fn update(&mut self, s: &GreetSettings, v: &GreetView, dt: f32, rolls: &mut Rolls) -> Greet {
        if v.blocked {
            return Greet::Nothing;
        }
        let near = v.dist_sq <= s.min_greeting_distance * s.min_greeting_distance;
        if v.detects_player && v.may_greet {
            if near {
                if !v.hellos_off && !v.talking_to_player && self.greeting <= 0.0 {
                    return Greet::Hello;
                }
                return Greet::Nothing;
            }
        } else if near {
            return Greet::Nothing;
        }
        let mut out = Greet::Nothing;
        if !v.chatter_off {
            if self.chatter <= 0.0 && v.may_chatter {
                out = Greet::IdleChatter;
                self.chatter = mt_range(rolls, s.idle_chatter_min, s.idle_chatter_max);
            }
            self.chatter -= dt;
        }
        out
    }

    /// SE 36376 once the greeting line has begun: the exclusive and the greeting timers restart.
    pub fn started_greeting(&mut self, s: &GreetSettings) {
        self.exclusive = s.exclusive_greeting_timer;
        self.greeting = s.greeting_timer;
    }
}
