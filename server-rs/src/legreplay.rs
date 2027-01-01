//! A gym leg replayed headless against the server's story (mq-run round 26: the accelerator the user asked for). The inputs are
//! what the run recorded: each player's pose track and doors (the gym replay, `gym-replays/<sha>/<scene>.json.gz`, its `ents` and
//! `events`), the cells the runner saw them in (runner.log's `+N s at [...]` lines), and from the server's log the inputs that are not
//! poses: the lines said in conversations (`dlg: line`), deaths (`state: set ... death F 1`), fights started (`fights: F starts its
//! fight`), and every game's stage report (`story-authority: Q S first reached by #N's report`). The poses run through the server's
//! own trigger volumes, location events and cell loads (storytrig.rs, cellload.rs, as main.rs does); the story ticks with the inn's
//! region driving scene packages (SceneHost), as main.rs `tick_story`.
//!
//! What it reports: every stage a game's report set before the server's own rule did (the run's `client authority` list, redone on
//! this code), and every stage the run's server set itself that this replay's server did not by then (a stage behind the run: the
//! replay itself is coarser than a live run, and that list says where). Times: the server's log has no clock, so a line's time is
//! the count of the `stats:` lines before it (one per 10 s, main.rs) placed on the recording's clock by the runner's `+N s server Q S`
//! lines (median offset).

use crate::cellload::Loaded;
use crate::story::SeatBy;
use crate::papyrus::model::PLAYER_REF;
use crate::simhost::{Region, SceneHost};
use crate::story::Story;
use crate::storytrig::Triggers;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// One input of the replay, on the recording's clock.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// a player's pose (1 host, 2 Bjorn, 3 Freya: the server's ids in these runs)
    Pose { who: u32, pos: [f32; 3] },
    /// a player went into a cell (a door, or the runner's look): its space follows
    Cell { who: u32, cell: u32 },
    /// a door shown opened or closed (the recorder's door events): the ledger's door, which the story's GetOpenState reads
    Door { door: u32, open: bool },
    /// a line said in a server conversation: its begin fragment now, its end at the next line of that conversation or its end
    Line { conv: u32, speaker: u32, info: u32 },
    ConvEnd { conv: u32 },
    Died { form: u32 },
    Fight { form: u32 },
    /// a game's stage report the run's server did not have (its `first reached by` verdict, a grace after the report)
    Report { quest: u32, stage: u16, by: u32 },
    /// a stage the run's server set itself (`story: Q S set by`)
    ServerSet { quest: u32, stage: u16 },
    /// (mq-run round 92) a server shout's cone struck a placed reference (voice.rs: a player's Clear Skies on a fog wall): OnHit with the
    /// word's spell as the source (`Story::struck`)
    Struck { target: u32, spell: u32 },
    /// (round 92) a player's blow the server accepted on `target` (main.rs `on_hit`: `Story::party_blow`)
    Blow { target: u32 },
    /// (round 92) the server's fight has `form` at this fraction of its health (fights.rs, main.rs `tick_fights`: `Story::set_health_fraction`)
    Health { form: u32, frac: f32 },
    /// (round 92) a player activated `target` (main.rs: `Story::activated`)
    Activate { target: u32 },
    /// (mq-run round 144) a player put on (`on`) or took off the base object `form` (a shout, a spell, an item): the equip report the
    /// server takes through playerin.rs (main.rs: `Story::object_equipped`, OnObjectEquipped on the player's alias scripts)
    Equip { form: u32, on: bool },
    /// (mq-run round 270) a member put `form` on (`on`) or took it off in `hand` (hands.rs), as a game's equip report with the hand: checked,
    /// the member's hands kept, the player's hands on the story's model while OnObjectEquipped runs (main.rs `on_player_input`)
    EquipHand { who: u32, form: u32, on: bool, hand: crate::hands::Hand, slots: u32 },
    /// a player's own seat (`shieldkin.seat sit`/`stand`: furn 0 got up), with the arbitration's holder of its `furn` lease (the
    /// activation race's winner) when there is one: the story's record (story.rs `player_sits`)
    Seat { who: u32, furn: u32, lease: Option<u32> },
    /// (mq-run round 99) a player's shout (`shieldkin.voice shout`: the SHOU, its word 0..2) aimed at the story actor `at` where the story
    /// has it: the server's voice decides what it reaches (main.rs `on_voice`: voice.rs `targets`, the hits' effects to the story)
    /// (round 95) the accepted word's scripted magic effects also start on the server (voice.rs `word_effects`, `Story::effects_start`)
    Shout { who: u32, shout: u32, level: u8, at: u32 },
    /// (mq-run round 99) the server's fight struck the kept story actor down (fights.rs `keep_down`, main.rs `tick_fights`): its bleedout
    Downed { form: u32 },
    /// (mq-run round 103) a player's blow the server accepted on `target` for `dmg` (the attacker's engine computes the damage; main.rs
    /// `on_hit` after hits.rs: fights.rs `blow`): with the replay's fights on (`with_fights`), off the server's health of a foe it fights
    Strike { who: u32, target: u32, dmg: f32 },
    /// (mq-run round 131) a player's game went through the load door `door` (`shieldkin.world Follow`): a story's door is the party's
    /// crossing, every member moved by the server (`Story::party_crossing`)
    Follow { who: u32, door: u32 },
    /// (r467) a game reports `form` (its owner's engine runs it) at (space, position): the replay's `owned`, so the server judges it as
    /// main.rs does an owner-reported actor (simhost `away_packages`: its alias package's Location reached -> its End) and walks it not
    Owned { form: u32, space: u32, pos: [f32; 3] },
    /// (mq-run round 173) a party member looted `base` out of `container` (a body's inventory), the arbitration's grant (main.rs
    /// `created_item_takes`: `Story::created_item_looted`): the server's created item's take, its OnContainerChanged
    Loot { container: u32, base: u32 },
    /// (build 420) a gym scene's or leg's own set-up line the server ran (gymfixture.rs `enable F` / `moveto F T`, a leg's seed_kit
    /// `server enable F` / `server moveto F T`: main.rs `server_place`, `Story::place`): the story's own Enable / MoveTo of a story NPC.
    /// A replay that leaves a leg's set-up out is not that leg (leg 14's trapped Odahviing, batch-1211-2105/dfb22ef0-1)
    /// (r668) `enable` false and no `to`: the kit's `server disable F` (`Story::unplace`)
    Place { form: u32, enable: bool, to: Option<u32> },
}

/// (round 436, foecount.rs) A recorded run's fight starts by who began them, from its server log (`fights: F starts its fight
/// (why)` and the ally's and NPC fight's lines): the in-game truth a leg was recorded with. A replay has no game's engine, so a
/// game-begun start is seen headless only here, as the recording's.
pub fn run_starts(server_log: &str) -> crate::foecount::Starts {
    let mut s = crate::foecount::Starts::default();
    for l in server_log.lines() {
        if let Some((form, origin)) = crate::foecount::Origin::of_log_line(l) {
            s.note(form, origin, l.split_once(" starts its fight (").and_then(|x| x.1.split(')').next()).unwrap_or(""));
        }
    }
    s
}

/// (round 436) A recorded run's `npc census:` lines read as the foe census: (the lines, the mean game-run foes a line by reason).
/// Only the classes the census names as a foe's: "a foe of the players" (exterior_foe) and "its interior's region has not taken it"
/// (the hand-over refused; the recording's lines do not say which of those are foes, nor the sub-reason: all under interior_other).
pub fn run_foe_census(server_log: &str) -> (usize, f64, f64) {
    let (mut lines, mut ext, mut int) = (0usize, 0usize, 0usize);
    for l in server_log.lines().filter(|l| l.starts_with("npc census: ")) {
        lines += 1;
        for part in l.split_once("not the server's: ").map_or("", |x| x.1).split(" | ") {
            let n: usize = part.split(" x ").next().and_then(|n| n.trim().parse().ok()).unwrap_or(0);
            if part.contains("a foe of the players") {
                ext += n;
            } else if part.contains("its interior's region has not taken it") {
                int += n;
            }
        }
    }
    let d = lines.max(1) as f64;
    (lines, ext as f64 / d, int as f64 / d)
}

#[derive(Default)]
pub struct Leg {
    pub inputs: Vec<(f64, Input)>,
    pub duration: f64,
    pub seed: Vec<(u32, u16)>,
    /// the run's own list: stages first set by a game's report
    pub run_by_report: Vec<(u32, u16)>,
    /// (a new game) how far the run's server ran before the recording's 0, s: every input is moved on by it (`new_game_lead`)
    pub lead: f64,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s.trim_matches(|c: char| !c.is_ascii_hexdigit()), 16).ok()
}

/// The catalogue's quests (quests.txt `Q <form> ... <edid>`) by editor id, lower case.
pub fn quest_ids(text: &str) -> BTreeMap<String, u32> {
    text.lines()
        .filter(|l| l.starts_with("Q "))
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            Some((t.last()?.to_ascii_lowercase(), hex(t.get(1)?)?))
        })
        .collect()
}

/// The catalogue's quests by editor id as written (`WE`/`WI` are upper case only: strict.rs).
pub fn quest_ids_cased(text: &str) -> Vec<(String, u32)> {
    text.lines()
        .filter(|l| l.starts_with("Q "))
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            Some((t.last()?.to_string(), hex(t.get(1)?)?))
        })
        .collect()
}

fn who_of(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "host" | "clara" => Some(1),
        "bjorn" => Some(2),
        "freya" => Some(3),
        _ => None,
    }
}

/// The server log's lines with their times on the server's clock (seconds since the main loop started: a `stats:` line each 10 s).
fn timed(log: &str) -> Vec<(f64, &str)> {
    let lines: Vec<&str> = log.lines().collect();
    let stats: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.starts_with("stats: ")).map(|(i, _)| i).collect();
    let mut out = Vec::with_capacity(lines.len());
    let mut k = 0usize; // stats lines before i
    for (i, l) in lines.iter().enumerate() {
        while k < stats.len() && stats[k] < i {
            k += 1;
        }
        // between the k-th stats line (at 10 k s) and the next, by line count
        let (a, b) = (if k == 0 { 0 } else { stats[k - 1] }, stats.get(k).copied().unwrap_or(lines.len()));
        let frac = if b > a { (i - a) as f64 / (b - a) as f64 } else { 0.0 };
        out.push((10.0 * (k as f64 + frac), *l));
    }
    out
}

impl Leg {
    /// `replay`: the gym replay's inputs (tools/linux/gym/leg_inputs.py: `D`, `P`, `C` lines); `server_log`: this leg's part of server.log; `runner`: runner.log's lines for this leg;
    /// `ledger`: the seed's campaign ledger (camp.pristine*/ledger.txt).
    pub fn parse(replay: &str, server_log: &str, runner: &str, ledger: &str, quests: &BTreeMap<String, u32>) -> Result<Leg, String> {
        let mut leg = Leg::default();
        for l in replay.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            let f = |i: usize| w.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
            match (w.first().copied(), w.get(2).and_then(|n| who_of(n))) {
                (Some("D"), _) => leg.duration = f(1),
                (Some("P"), Some(who)) if w.len() >= 6 => leg.inputs.push((f(1), Input::Pose { who, pos: [f(3) as f32, f(4) as f32, f(5) as f32] })),
                (Some("O"), _) => {
                    if let Some(door) = w.get(2).and_then(|c| hex(c)) {
                        leg.inputs.push((f(1), Input::Door { door, open: w.get(3) == Some(&"1") }));
                    }
                }
                (Some("C"), Some(who)) => {
                    if let Some(cell) = w.get(3).and_then(|c| hex(c)) {
                        leg.inputs.push((f(1), Input::Cell { who, cell }));
                    }
                }
                _ => {}
            }
        }
        let qid = |name: &str| quests.get(&name.to_ascii_lowercase()).copied();
        // runner.log: `+N s at [...]; host cell X pos [...]` (the cells each minute) and `+N s server Q S` (the clock's anchors)
        let mut anchors: Vec<(f64, u32, u16)> = Vec::new();
        for l in runner.lines() {
            let Some(rest) = l.split_once("mqrun: +").map(|x| x.1) else { continue };
            let Some((secs, rest)) = rest.split_once(" s ") else { continue };
            let Ok(secs) = secs.parse::<f64>() else { continue };
            if let Some(r) = rest.strip_prefix("server ") {
                let t: Vec<&str> = r.split(|c| c == ' ' || c == ';').filter(|x| !x.is_empty()).collect();
                if let (Some(q), Some(s)) = (t.first().and_then(|q| qid(q)), t.get(1).and_then(|s| s.parse().ok())) {
                    anchors.push((secs, q, s));
                }
            } else if rest.starts_with("at ") {
                for part in rest.split("; ") {
                    let w: Vec<&str> = part.split_whitespace().collect();
                    if let Some(i) = w.iter().position(|x| *x == "cell") {
                        let name = if i >= 1 { w[i - 1] } else { continue };
                        if let (Some(who), Some(cell)) = (who_of(name), w.get(i + 1).and_then(|c| hex(c))) {
                            leg.inputs.push((secs, Input::Cell { who, cell }));
                        }
                    }
                }
            }
        }
        // the server's log on its own clock, then moved onto the recording's by the anchors (the stage's `set by` / verdict line)
        let lines = timed(server_log);
        let mut offsets = Vec::new();
        for &(secs, q, s) in &anchors {
            let name = quests.iter().find(|(_, &f)| f == q).map(|(n, _)| n.clone()).unwrap_or_default();
            let want_a = format!("story: {} {s} set by", name);
            let want_b = format!("story-authority: {} {s} first reached", name);
            if let Some(&(t, _)) = lines.iter().find(|(_, l)| {
                let ll = l.to_ascii_lowercase();
                ll.starts_with(&want_a) || ll.starts_with(&want_b)
            }) {
                offsets.push(secs - t);
            }
        }
        offsets.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let offset = offsets.get(offsets.len() / 2).copied().unwrap_or(0.0);
        let mut joins: Vec<(f64, u32)> = Vec::new();
        for (t, l) in lines {
            let t = t + offset;
            let w: Vec<&str> = l.split_whitespace().collect();
            if l.starts_with("+ ") && l.contains(") joined;") {
                if let Some(who) = w.get(1).and_then(|n| who_of(n)) {
                    joins.push((t, who));
                }
            } else if l.starts_with("dlg: line ") && w.len() >= 7 {
                if let (Ok(conv), Some(speaker), Some(info)) = (w[2].parse::<u32>(), hex(w[4]), hex(w[6])) {
                    leg.inputs.push((t, Input::Line { conv, speaker, info }));
                }
            } else if l.starts_with("dlg: end ") && w.len() >= 3 {
                if let Ok(conv) = w[2].parse::<u32>() {
                    leg.inputs.push((t, Input::ConvEnd { conv }));
                }
            } else if l.starts_with("state: set ") && l.contains(" death ") {
                let i = w.iter().position(|x| *x == "death").unwrap_or(0);
                if let (Some(form), Some(&"1")) = (w.get(i + 1).and_then(|f| hex(f)), w.get(i + 2)) {
                    // defers-to-game: legreplay::apply::died-input
                    leg.inputs.push((t, Input::Died { form }));
                }
            } else if l.starts_with("fights: ") && l.contains(" starts its fight") {
                if let Some(form) = w.get(1).and_then(|f| hex(f)) {
                    leg.inputs.push((t, Input::Fight { form }));
                }
            } else if l.starts_with("story-authority: ") && l.contains(" first reached by #") {
                let (Some(q), Some(s)) = (w.get(1).and_then(|q| qid(q)), w.get(2).and_then(|s| s.parse::<u16>().ok())) else { continue };
                let by = l.split_once(" first reached by #").and_then(|x| x.1.split('\'').next()).and_then(|n| n.parse().ok()).unwrap_or(0);
                leg.run_by_report.push((q, s));
                leg.inputs.push((t - 3.0, Input::Report { quest: q, stage: s, by }));
            } else if l.starts_with("story: ")
                && w.len() >= 4
                && (l.contains(" set by ") || (w[3] == "ran:" && !matches!((qid(w[1]), w[2].parse::<u16>().ok()), (Some(q), Some(s)) if leg.run_by_report.contains(&(q, s)))))
            {
                // (`ran:` a stage the server ran when asked: a party vote's decision stage, MQ101 210 Hadvar's path, has no `set by`
                // line; one a game's report asked for is that report's, not the run's server's)
                if let (Some(q), Some(s)) = (qid(w[1]), w[2].parse::<u16>().ok()) {
                    leg.inputs.push((t, Input::ServerSet { quest: q, stage: s }));
                }
            }
        }
        leg.inputs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        leg.seed = ledger
            .lines()
            .filter_map(|l| {
                let t: Vec<&str> = l.split_whitespace().collect();
                (t.len() >= 4 && t[0] == "quest" && t[2] == "stage").then(|| Some((hex(t[1])?, t[3].parse().ok()?))).flatten()
            })
            .collect();
        if leg.seed.is_empty() && std::env::var("SK_LEG_NO_LEAD").is_err() {
            leg.new_game_lead(&joins);
        }
        Ok(leg)
    }

    /// A new game's lead (mq-run round 58). The recording's poses start at its 0, when the runner began watching; the run's server had
    /// the party from each join on, up to a minute before (bfe45c7b leg 0: Clara -57 s, Bjorn -47 s, Freya -17 s), and its new game,
    /// MQ101 0/10/12/15 and the ride's start all came before the recording's 0. The anchors put those reports at negative times, which
    /// the replay ran all at its first step, so its ride started ~45 s behind the run's and every ride stage (20, 22, 30) came 45 s late
    /// (MQ101 30 `the server's ride set it, 45 s after the run's report`): the run's reports of the end (52) closed the ride before the
    /// replay's MQ101Scene1 reached its end, and MQ101 35 was never the replay's. Now each player is placed at its join (its first
    /// recorded cell and pose, at the join's time) and every input moved on by the earliest one's lead, so the replay starts where the
    /// run's server did. (The joins' cell loads then come before MQ101 10 fills the lead horses' aliases: `Replay::rearm_new_game`.)
    /// SK_LEG_NO_LEAD: off.
    fn new_game_lead(&mut self, joins: &[(f64, u32)]) {
        let mut add = Vec::new();
        for &(tj, who) in joins {
            let first = |want_pose: bool| {
                self.inputs.iter().find(|(_, i)| match i {
                    Input::Pose { who: w, .. } => want_pose && *w == who,
                    Input::Cell { who: w, .. } => !want_pose && *w == who,
                    _ => false,
                })
            };
            if let (Some((tc, c)), Some((tp, p))) = (first(false), first(true)) {
                if tj < *tp {
                    add.push((tj, c.clone()));
                    add.push((tj, p.clone()));
                }
                let _ = tc;
            }
        }
        self.inputs.extend(add);
        let earliest = self.inputs.iter().map(|x| x.0).fold(0.0f64, f64::min);
        if earliest < 0.0 {
            self.lead = -earliest + 0.2;
            for x in &mut self.inputs {
                x.0 += self.lead;
            }
            self.duration += self.lead;
        }
        self.inputs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    }
}

/// What the replay found.
#[derive(Default, Debug)]
pub struct Report {
    /// (mq-run round 196) the server's forced greetings (forcegreet.rs `Pass::greets`, main.rs's pass): (time, NPC, package, player)
    pub greets: Vec<(f64, u32, u32, u16)>,
    /// (round 82) games' reports refused: (time, quest, stage)
    pub refused: Vec<(f64, u32, u16)>,
    /// (strict.rs guard 1's exceptions table) (t, quest, stage) of every game's report of a listed stage, still accepted
    pub excepted: Vec<(f64, u32, u16)>,
    /// stages a game's report set before the server's own rule (quest, stage, the reporter)
    pub by_report: Vec<(u32, u16, u32)>,
    /// (round 500) what this replay adopted from the run's games, per class (adopted.rs `Class::ALL` order; `adopted::summary`)
    pub adopted: [u64; crate::adopted::N],
    /// stages the run's server set itself that this replay's had not a grace later (set then, as a report would)
    pub behind_run: Vec<(u32, u16)>,
    /// stages the run had by report that the replay's server set itself first
    pub now_server: Vec<(u32, u16)>,
    /// every stage the replay's server set, in order, with its time
    pub set: Vec<(f64, u32, u16)>,
    /// scene (form) -> how many times it started (a scene started and stopped each tick shows here)
    pub scene_starts: BTreeMap<u32, usize>,
    /// (SK_LEG_SCENE_FRAGS: `[Experimental] SceneFragsServer` on) the run's reports of stages a scene's fragment sets, which no game
    /// sends with the flag: (the report's time, quest, stage), held back
    pub scene_held: Vec<(f64, u32, u16)>,
    /// the run's reports of a stage only a fragment of a scene the replay's server plays sets, refused (main.rs `stage_verdict`):
    /// (the time, quest, stage)
    pub scene_refused: Vec<(f64, u32, u16)>,
    /// (round 81) the run's reports of a stage a quest script's OnAnimationEvent sets on an event the server watches for, refused
    pub anim_refused: Vec<(f64, u32, u16)>,
    /// (round 137) the run's reports of a stage a story NPC's idle Hello sets, refused (main.rs `stage_verdict`): (the time, quest, stage)
    pub hello_refused: Vec<(f64, u32, u16)>,
    /// (round 137) the story Hellos the replay's server said (hello.rs): (the time, NPC, info, the players it went to)
    pub hellos: Vec<(f64, u32, u32, usize)>,
    /// the NPC census (main.rs `npc census:`), replayed: each actor a running quest's alias holds, alive, placed within
    /// storyactors::NEAR of a player in its space, that no server driver holds (the story actors, the inn's sim): a game's engine
    /// would run it in a live run. form -> (first time, last time, the quest and stage then, inside a story-actors scope)
    pub game_run: BTreeMap<u32, (f64, f64, u32, u16, bool)>,
    /// (mq-run round 260) the inventory: every running quest's alias actor near the party (held or not) -> the procedure of the
    /// package the engine runs for it when last seen (simhost `procedure_of`; "undecided: <why>" when the server's data cannot say)
    pub procedures: BTreeMap<u32, String>,
    /// the story actors' log lines (storyactors.rs), with their times
    pub actors_log: Vec<String>,
    /// (r768) every story trigger crossing a body the server moves made (the story's actors, a region's NPCs, a fight's foes, a flown
    /// dragon, the ride): (time, volume, body, enter)
    pub npc_crossings: Vec<(f64, u32, u32, bool)>,
    /// (r936) each flight state change of a dragon the server fights: (time, the dragon, its state from then on; -1: no longer fought)
    pub flights: Vec<(f64, u32, i32)>,
    /// (mq-run round 261) the census of class (a) by schedule: each actor one of whose packages has its place in an exterior cell of a
    /// party member's loaded grid (5 x 5) that the server's schedule (schedule.rs) could not place at that hour: form -> (first time, why).
    /// None: the schedule was off or had no data (not counted).
    pub unscheduled: Option<BTreeMap<u32, (f64, String)>>,
    /// (mq-run round 273, `SK_INTERIOR_REGIONS=1`) who drove each running quest's alias actor near the party when last seen: "story hold",
    /// "region" (an interior region, or the inn's sim) or "no driver: <why>". Empty with the switch off.
    pub drivers: BTreeMap<u32, String>,
    /// (r731) who drove each running quest's alias actor offered from beyond NEAR (in a party member's interior) when last offered there:
    /// as `drivers`, kept apart (the drivers' pin counts NEAR's actors only)
    pub far_drivers: BTreeMap<u32, String>,
    /// (r731) the census's catch-all as a live server has it (main.rs `npc_run_class`: "a running quest's alias (the story's scenes drive
    /// it; the owner's engine runs its packages)"): each running quest's alias actor, alive and enabled, in a party member's interior but
    /// beyond every member's NEAR, that no server driver holds. Every game in that interior loads it (an interior loads whole) and reports
    /// it, and its first report claims it. form -> (first time, last time). (Since r731 the region is offered them, so the count falls to
    /// what no region takes); not pinned. Not `game_run` (the pinned census, NEAR's only).
    pub far_in_cell: BTreeMap<u32, (f64, f64)>,
    /// (r607) the story's take-backs of a scoped alias actor from the interior region that adopted it (main.rs `tick_story_actors`'s
    /// "given up by its exterior's region"; interiors.rs `story_takes_back`), per actor: each one a give-up / adopt pair. 0 with
    /// `SK_INTERIOR_KEEPS_ALIAS` on.
    pub give_ups: BTreeMap<u32, u32>,
    /// (r607) the tracked story actors' puppet poses, each tick: (time, space, position)
    pub tracks: BTreeMap<u32, Vec<(f64, u32, [f32; 3])>>,
}

impl Report {
    /// (mq-run round 258) The replayed census of class (c): how many running quests' alias actors came near the party that no server
    /// driver held (a live server would leave each to a game's engine), and the line naming them by quest (`name`) and stage.
    /// (mq-run round 261) The replayed census of class (a): how many actors whose packages place them in the party's loaded exterior
    /// cells the server's schedule could not place (a live server leaves each to a game's engine), and the line naming them with why.
    /// None: not counted (the schedule off or no data).
    pub fn census_sched(&self) -> Option<(usize, String)> {
        let u = self.unscheduled.as_ref()?;
        let mut by: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for (&f, (_, why)) in u {
            by.entry(why.chars().take(70).collect()).or_default().push(f);
        }
        let rows: Vec<String> = by.iter().map(|(w, fs)| format!("{} x {w} [{}]", fs.len(), fs.iter().take(6).map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" "))).collect();
        Some((u.len(), rows.join(" | ")))
    }

    pub fn census(&self, name: impl Fn(u32) -> String) -> (usize, String) {
        let mut by: BTreeMap<(u32, u16), Vec<u32>> = BTreeMap::new();
        for (&f, &(_, _, q, s, _)) in &self.game_run {
            by.entry((q, s)).or_default().push(f);
        }
        let rows: Vec<String> = by.iter().map(|(&(q, s), fs)| format!("{} {s} x{} [{}]", name(q), fs.len(), fs.iter().map(|f| format!("{f:08X}")).collect::<Vec<_>>().join(" "))).collect();
        (self.game_run.len(), rows.join(" | "))
    }

    /// (mq-run round 264) The undecided actors' reasons, each (condition function: what the server lacked) counted once per actor that
    /// read it (an actor may read several), most first; "no package fits" and the selection's own errors as they are.
    pub fn undecided_reasons(&self) -> Vec<(String, usize)> {
        let mut by: BTreeMap<String, usize> = BTreeMap::new();
        for p in self.procedures.values() {
            let Some(why) = p.strip_prefix("undecided: ") else { continue };
            match why.split_once("doesn't know: ") {
                Some((_, list)) => {
                    for r in list.split(", ") {
                        *by.entry(r.to_string()).or_default() += 1;
                    }
                }
                None => *by.entry(why.chars().take(110).collect()).or_default() += 1,
            }
        }
        let mut v: Vec<(String, usize)> = by.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    /// (mq-run round 273) The alias actors near the party by who drove them when last seen: (story hold, region, game-run, the game-run
    /// ones' reasons with their counts, most first). All zero with `SK_INTERIOR_REGIONS` off.
    pub fn driver_counts(&self) -> (usize, usize, usize, Vec<(String, usize)>) {
        let (mut h, mut r, mut g) = (0, 0, 0);
        let mut why: BTreeMap<String, usize> = BTreeMap::new();
        for v in self.drivers.values() {
            match v.strip_prefix("no driver: ") {
                Some(w) => {
                    g += 1;
                    *why.entry(w.chars().take(90).collect()).or_default() += 1;
                }
                None if v == "region" => r += 1,
                None => h += 1,
            }
        }
        let mut why: Vec<(String, usize)> = why.into_iter().collect();
        why.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        (h, r, g, why)
    }

    /// (mq-run round 260) The inventory counted per procedure ("undecided" for every undecidable one): (procedure, actors), most first.
    pub fn procedure_counts(&self) -> Vec<(String, usize)> {
        let mut by: BTreeMap<String, usize> = BTreeMap::new();
        for p in self.procedures.values() {
            // (an undecided one by the first thing its conditions read that the server lacks)
            *by.entry(if p.starts_with("undecided") { p.split(',').next().unwrap_or(p).chars().take(110).collect() } else { p.clone() }).or_default() += 1;
        }
        let mut v: Vec<(String, usize)> = by.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }
}

/// The replay's server: the story with the inn region, the trigger volumes and the cell loads, ticked on the recording's clock.
pub struct Replay {
    /// (strict.rs guard 1) quests whose stages a game's report never sets
    pub strict_story: BTreeSet<u32>,
    /// (strict.rs guard 1's exceptions table) listed (quest, stage) -> the EXCEPTION line's why: still accepted through the grace
    pub strict_except: BTreeMap<(u32, u16), String>,
    /// (strict.rs) the guards' refusals, counted
    pub strict: crate::strict::Refusals,
    pub story: Story,
    /// the server's `--no-story-shout-effects` off: a shout word's scripted effects do not run (mq-run round 95)
    pub shout_effects: bool,
    /// (round 98) the story dragons the server flies after a scene's flight (flyers.rs `Aloft`; SK_STORY_FLIGHT=0 off)
    aloft: crate::flyers::Aloft,
    /// (round 299) the story-held flyers the server flies by their Orbit / Hover package (flyers.rs `Held`; SK_STORY_HELD_FLIGHT=0 off)
    held_flight: crate::flyers::Held,
    /// (round 163) the story dragons' Patrol flights (flyers.rs `Flyers`, main.rs `story_flyers`): their package ends run their
    /// fragments (MQ206AlduinEscape's End: MQ206 240; MQ106AlduinEscape's: MQ106 120). SK_LEG_FLYERS=0: off (as before)
    flyers: Option<crate::flyers::Flyers>,
    region: Option<Region>,
    trig: Triggers,
    cells: Loaded,
    spaces: BTreeMap<u32, u32>,
    poses: BTreeMap<u32, [f32; 3]>,
    loc: BTreeMap<u32, (Option<(u32, i32, i32)>, u32)>,
    lines: BTreeMap<u32, (u32, u32)>, // conversation -> its line still being said (speaker, info)
    /// (mq-run round 203) conversation -> the NPC it is with (its last named NPC speaker; a conversation whose lines name speaker 0
    /// is with the NPC the server's greet pass greeted last): its end is `Story::conversation_ended` for that NPC
    conv_npc: BTreeMap<u32, u32>,
    pub t: f64,
    pub report: Report,
    pub log: Vec<String>,
    seen: BTreeSet<String>,
    /// (mq-run round 261) the server's schedule for the census of class (a) (`Report::unscheduled`); (round 267) its key in the
    /// per-process cache (`Schedules::with_cached`): built once per test process, not once per replay
    sched: Option<u64>,
    /// the story's followers placed with the party (forcegreet.rs, main.rs tick_forcegreet), every 0.5 s
    greets: Option<crate::forcegreet::ForceGreets>,
    /// (round 137, main.rs `tick_hellos`) story NPCs' idle Hellos with the server's own conversations (SK_LEG_HELLOS=0: off)
    hellos: Option<(crate::hello::Hellos, crate::talk::TalkServer)>,
    ticks: u64,
    /// MQ101's ride on the server (carts.rs, main.rs `tick_ride`), made once below stage 45
    ride: Option<crate::carts::Ride>,
    ride_tried: bool,
    ride_at: f64,
    packages: Option<String>,
    /// the ride stages a game reported while the server's ride ran: stage -> when first refused (main.rs refuses them)
    ride_held: BTreeMap<u16, f64>,
    /// what a stage's lever pull drives (storyact.rs, main.rs `pull_levers`): the server's act2 facts, read by the scripts as isOpen
    acts: crate::storyact::Rules,
    /// `[Experimental] SceneFragsServer` (SK_LEG_SCENE_FRAGS): the stages a scene's fragments set, whose game reports are held back
    scene_frags: Option<BTreeSet<(u32, u16)>>,
    /// the story's fights on a quest's created actor (main.rs `story_foe`: the server's spawn and fight): the replay has no fights, so
    /// each such foe dies `FOE_FIGHT_SECS` x its order after the StartCombat (a deterministic stand-in for the fight; SK_LEG_NO_FOES
    /// turns it off, SK_LEG_FOE_SECS sets the time): (when it dies, the created actor). The run's players struck their own engine copies,
    /// whose deaths never reached the run's ledger.
    foe_deaths: Vec<(f64, u32)>,
    foes_seen: BTreeSet<u32>,
    /// the story's paired kill moves (killmoves.rs, main.rs `tick_kill_moves`): each target dies on the server after the stand-in.
    /// SK_LEG_NO_KILL_MOVES: off (main.rs `--no-kill-moves`).
    kill_moves: crate::killmoves::KillMoves,
    /// the scenes' landing attacks (blows.rs, main.rs `tick_scene_blows`): a target left at one hit dies on the server.
    blows: crate::blows::Blows,
    /// the server's voice (voice.rs; main.rs `on_voice`): the replay's shouts (`Input::Shout`)
    voice: crate::voice::Voice,
    /// (round 155, voice::sprint_on) each player's Whirlwind Sprint under way: where it began, the dash, when (the server moves the
    /// player along it; a pose of its own meanwhile is the dash's)
    dashes: BTreeMap<u32, ([f32; 3], crate::voice::Dash, f64)>,
    /// (round 159) MQ105's push trial phantoms, as main.rs runs them (phantoms.rs `summon` / `hit`, the one shared rule): the story's
    /// summoning packages make them, the replay's shouts reach them. SK_LEG_PHANTOMS=0: off (main.rs `--no-server-phantoms`).
    pub phantoms: crate::phantoms::Trial,
    phantoms_on: bool,
    /// the replay's NetIds for its phantoms when it runs no fights (fights.rs `spawn_passive` gives them otherwise)
    phantom_ids: u32,
    /// (r779, main.rs `player_locks`) the party's story locks as the server keeps them (playerlock.rs, a fact): every call of the story's
    /// noted as it goes out, each change logged (`player locks: <native> ...`), so a test reads what the games were told
    pub player_locks: crate::playerlock::Locks,
    /// (main.rs `away_packages`, once a sim second) the story actors' alias Travels walked by the server (simhost `alias_walks`): in a
    /// replay no game reports any NPC, so every story actor outside the inn's sim is the server's knowledge alone. SK_LEG_NO_ALIAS_WALKS:
    /// off.
    alias_walk_at: f64,
    /// (mq-run round 154, `SK_LEG_INN_DOORS`, default on; 0 off) the inn's sim is the server's: main.rs's door set (simhost
    /// INN_DELPHINE_DOORS) and the cell's collision (`inn_full`'s cell export), its doors' lock and open facts as main.rs's ledger has
    /// them (the done stages' fragments, `seed_fragment_doors`; the story's Lock / SetOpen since), followed once a sim second
    /// (`tick_sim_doors`), and the NPCs' keys from the story's inventory (`sync_keys`, SK_NPC_KEYS=0 off). door -> (open, locked).
    door_facts: Option<BTreeMap<u32, (Option<bool>, Option<bool>)>>,
    doors_at: f64,
    /// (mq-run round 157, SK_LEG_WATCH=<hex>[,<hex>..]) when the watched references were last logged (every 10 s: their place, the party's,
    /// and whether a party member is near: `Model::party_near`)
    watch_at: f64,
    /// the story's alias-held actors as the server's puppets (storyactors.rs, main.rs `tick_story_actors`; `set_story_actors`)
    pub actors: crate::storyactors::StoryActors,
    /// (round 260) the alias actors' package procedures (storyactors `Procedures`)
    pub procs: crate::storyactors::Procedures,
    /// (mq-run round 273, `SK_INTERIOR_REGIONS=1`) the party's interior regions, as a live server has them (interiors.rs), built from
    /// `procs`' world index when first needed; the alias actors near the party handed to them by capability
    pub interiors: Option<crate::interiors::Interiors>,
    /// (r607) the story actors whose puppet poses the replay records each tick (`Report::tracks`; a test's, empty by default)
    pub track: std::collections::BTreeSet<u32>,
    /// (r977) A test's stop: no run of this replay goes on past it, whatever its leg's length (None: the leg's end, GRACE and a second).
    pub stop_at: Option<f64>,
    /// (mq-run round 90) NPCs a game owns in this replay and its owner's report of each (space, position), fed to the story each tick as
    /// main.rs `tick_story` did before r883 (row 34: the live server takes no such report now); an owned actor is no far walk's
    pub owned: BTreeMap<u32, (u32, [f32; 3])>,
    /// (r467) every alias actor on a package with fragments that the server neither holds nor its region drives is reported by a game,
    /// where the story has it (refreshed once a second into `owned`): the live run's owner path (main.rs `away_packages`) instead of the
    /// server's own walk. (r847: on with SK_NO_GAME_RUN=0.) Off (the default): only `owned` / `Input::Owned`. Leg 03's 000D5328 passed headless and stalled live (r467).
    pub owners_report_aliases: bool,
    /// the furniture each actor sits in, as the server's state ledger would have it (no game reports any here: a test sets it)
    pub seats: BTreeMap<u32, u32>,
    /// (main.rs `held_seats`) the seats the server holds now: NPC -> furniture (`tick_seats`)
    pub held_seats: BTreeMap<u32, u32>,
    /// (r651) the ledger's `furn` facts the server itself wrote (the inn's sim and the interior regions' seats, the seats it holds), the
    /// latest per actor: main.rs `tick_story_actors` reads them back (`SK_REPLAY_REGION_FURN=0`: the regions' left out, as before)
    pub furn_ledger: BTreeMap<u32, u32>,
    /// a new game's leg: the held cells' loads are heard again once, when MQ101 10 is set (`rearm_new_game`); SK_LEG_NO_REARM: off
    new_game_rearm: bool,
    /// (mq-run round 103) the server's fights (fights.rs), as main.rs runs them for the story (`with_fights`): the story's enables and
    /// StartCombat take foes, the players' accepted blows (`Input::Strike`) land, a kept story actor's fall is its bleedout. None: no
    /// fights (the replay's stand-ins: `foe_deaths`, `Input::Downed`)
    pub fights: Option<crate::fights::Fights>,
    /// players' blows (`Input::Strike`) on an actor the server does not fight
    pub strikes_refused: u32,
    /// (round 270) the members' hands (hands.rs), as main.rs keeps them
    pub hands: crate::hands::Hands,
    /// (r476, createdfoes.rs; main.rs `tick_created_foes`) a quest's created actor that is a foe of the players on sight is the
    /// server's: its fight starts on the server's detection of a player (SK_CREATED_FOE_DETECT, default on; 0 off)
    pub created_foes: bool,
    /// (r609, serverfoes.rs; main.rs `tick_server_foes`) an NPC the server runs that attacks the players on sight starts its fight on
    /// the server's detection (default on since r613; SK_SERVER_FOE_DETECT=0: off), and those it started (once each)
    pub server_foes: bool,
    pub server_foes_seen: std::collections::BTreeSet<u32>,
    /// the hostility data for `created_foes` when the replay runs no fights (assault.txt), loaded when first needed
    foe_data: Option<crate::fights::Data>,
    /// (r476) the created foes' line of sight (createdfoes.rs `Sight`), as main.rs keeps it
    foe_sight: crate::createdfoes::Sight,
    /// (r1004) serverfoes.rs `Radii`, as main.rs's
    aggro: crate::serverfoes::Radii,
    joins_at: f64, // (r1027) the last pass of fightjoins.rs
    /// (r723; main.rs `tick_story`) the story's created quest items in actors said in the replay's log (bodyloot.rs `Tracker`)
    body_items: crate::bodyloot::Tracker,
}

/// The replay's stand-in for a story fight's length (`Replay::foe_deaths`): each foe of one StartCombat batch dies this long after the
/// one before. Not the engine's fight time (that is the players' and the foes' blows); a fixed number keeps the replay deterministic.
const FOE_FIGHT_SECS: f64 = 8.0;

const GRACE: f64 = 3.0;
const STEP: f64 = 0.1;
const STORY_EVERY: usize = 2; // story ticks at 5 Hz (main.rs ticks the story once a pump; poses at 10 Hz here)

impl Replay {
    /// (mq-run round 144) Whether the server walks `form` on its alias package (simhost `alias_walks`): its End is the server's.
    pub fn walks_alias(&self, form: u32) -> bool {
        self.region.as_ref().is_some_and(|r| r.moves_alias(form))
    }

    pub fn new(mut story: Story, seed: &[(u32, u16)], packages: Option<&str>, world_txt: Option<&str>) -> Replay {
        // (r1122, SK_REPORT_PREP) as the server's start does (main.rs `prepare_start`)
        if crate::owncarts::report_prep_on() {
            story.prepare_reports();
        }
        story.restore(seed);
        if std::env::var("SK_STORY_NO_FRAGMENT_STOPS").map_or(true, |v| v != "1") {
            story.restore_fragment_stops(seed); // (main.rs, mq-run round 108)
        }
        story.set_game_clock(crate::papyrus::vm::GameClock { days: 1.0, at: 0.0, scale: 20.0 });
        let trig = Triggers::new(&story.trigger_volumes());
        // (mq-run round 187; main.rs `Voice::new`) the shout walls a word's cone strikes (MQ204's fog: MQ204ShoutTrigger, base 0009700F):
        // the replay's voice had none, so Clear Skies cleared nothing and MQ204 90 came by report. SK_LEG_VOICE_WALLS=0: none, as before
        let walls = if voice_walls_on() { crate::voice::walls_of(&story, crate::voice::gales_on()) } else { Vec::new() };
        let acts = story.activation_rules();
        // (main.rs `seed_story_acts`: the campaign's done stages' pulls)
        for (&(q, st), effects) in acts.at_restore() {
            if story.is_done(q, st) {
                for e in effects {
                    story.set_two_state(e.subject, e.value != 0);
                }
            }
        }
        let stages: BTreeMap<u32, u16> = seed.iter().copied().collect();
        let scene_frags = std::env::var("SK_LEG_SCENE_FRAGS").is_ok().then(|| story.scene_fragment_stages());
        let inn_doors = std::env::var("SK_LEG_INN_DOORS").map_or(true, |v| v != "0");
        let door_facts = (inn_doors && packages.is_some()).then(|| {
            let mut f: BTreeMap<u32, (Option<bool>, Option<bool>)> = BTreeMap::new();
            for (cls, subject, value) in story.done_stage_doors() {
                let e = f.entry(subject).or_default();
                match cls {
                    "door" => e.0 = Some(value != 0),
                    "lock" => e.1 = Some(value != 0),
                    _ => {}
                }
            }
            f
        });
        let region = packages.map(|pk| {
            let mut r = if inn_doors {
                Region::inn_full(&crate::simhost::INN_DELPHINE_DOORS, None, Some(pk), world_txt, &stages, false)
            } else {
                Region::inn_full(&[], Some("/nonexistent"), Some(pk), world_txt, &stages, false)
            }
            .with_nav(sk_sim::nav::sknav::find("riverwood.sknav").as_deref());
            r.far_walks = std::env::var("SK_LEG_NO_FAR_WALKS").is_err(); // (the server's --no-far-walks)
            r
        });
        // (strict.rs guard 1) the strict story quests from the catalogue's quests.txt (SK_STRICT_STORY=0: none)
        let strict_story: BTreeSet<u32> = if crate::strict::on("STORY") {
            let qt = std::env::var("SK_CATALOG").ok().map(|d| std::path::Path::new(&d).join("quests.txt")).filter(|p| p.exists()).or_else(|| crate::simhost::find_catalog("quests.txt"));
            let text = qt.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
            quest_ids_cased(&text).into_iter().filter(|(e, _)| crate::strict::strict_story_edid(e)).map(|(_, q)| q).collect()
        } else {
            BTreeSet::new()
        };
        let strict_except: BTreeMap<(u32, u16), String> = if strict_story.is_empty() {
            BTreeMap::new()
        } else {
            let qt = std::env::var("SK_CATALOG").ok().map(|d| std::path::Path::new(&d).join("quests.txt")).filter(|p| p.exists()).or_else(|| crate::simhost::find_catalog("quests.txt"));
            let ids: BTreeMap<String, u32> = quest_ids_cased(&qt.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()).into_iter().collect();
            crate::strict::story_exceptions_by_form(|e| ids.get(e).copied()).into_iter().map(|(k, e)| (k, e.why())).collect()
        };
        let mut rp = Replay {
            strict_story,
            strict_except,
            strict: crate::strict::Refusals::default(),
            story,
            region,
            trig,
            cells: Loaded::default(),
            spaces: BTreeMap::new(),
            poses: BTreeMap::new(),
            loc: BTreeMap::new(),
            lines: BTreeMap::new(),
            conv_npc: BTreeMap::new(),
            t: 0.0,
            report: Report { unscheduled: (sched_census() && packages.is_some() && world_txt.is_some()).then(BTreeMap::new), ..Report::default() },
            log: Vec::new(),
            seen: BTreeSet::new(),
            sched: match (packages, world_txt) {
                (Some(pk), Some(wt)) if sched_census() => {
                    let world = crate::simhost::find_catalog("world.txt");
                    let dir = world.as_deref().and_then(|p| p.parent());
                    let key = crate::schedule::Schedules::key_of(wt, pk, dir);
                    crate::schedule::Schedules::with_cached(key, || crate::schedule::Schedules::build(wt, pk, dir), |_| ());
                    crate::leveledpick::note_all_once(wt); // (r849) the live server has rolled who is near: each runs its pick's packages
                    Some(key)
                }
                _ => None,
            },
            greets: packages.map(|pk| crate::forcegreet::ForceGreets::new(Some(pk.to_string()))),
            hellos: (std::env::var("SK_LEG_HELLOS").as_deref() != Ok("0")).then(|| (crate::hello::Hellos::new(), crate::talk::TalkServer::new(None, 7))),
            ticks: 0,
            ride: None,
            ride_tried: std::env::var("SK_LEG_NO_RIDE").is_ok(),
            ride_at: 0.0,
            packages: packages.map(str::to_string),
            ride_held: BTreeMap::new(),
            acts,
            scene_frags,
            shout_effects: true,
            aloft: Default::default(),
            held_flight: Default::default(),
            flyers: (std::env::var("SK_LEG_FLYERS").as_deref() != Ok("0")).then(Default::default),
            foe_deaths: Vec::new(),
            foes_seen: BTreeSet::new(),
            kill_moves: crate::killmoves::KillMoves::default(),
            blows: crate::blows::Blows::default(),
            voice: crate::voice::Voice::new(walls),
            dashes: BTreeMap::new(),
            phantoms: Default::default(),
            phantoms_on: std::env::var("SK_LEG_PHANTOMS").map_or(true, |v| v != "0"),
            phantom_ids: 0,
            player_locks: Default::default(),
            alias_walk_at: 0.0,
            door_facts,
            doors_at: 0.0,
            watch_at: -1e9,
            actors: crate::storyactors::StoryActors::default().with_scenes(scene_actors_default()),
            procs: crate::storyactors::Procedures::new(packages.map(|p| std::rc::Rc::new(p.to_string())), world_txt.map(|w| std::rc::Rc::new(w.to_string()))),
            seats: BTreeMap::new(),
            held_seats: BTreeMap::new(),
            furn_ledger: BTreeMap::new(),
            interiors: None,
            track: Default::default(),
            stop_at: None,
            new_game_rearm: false,
            owned: BTreeMap::new(),
            owners_report_aliases: false, // (r847; r883: SK_NO_GAME_RUN gone) no game runs these
            fights: None,
            strikes_refused: 0,
            hands: crate::hands::Hands::default(),
            created_foes: crate::createdfoes::on(),
            server_foes: crate::serverfoes::on(),
            server_foes_seen: Default::default(),
            foe_data: None,
            foe_sight: Default::default(),
            joins_at: f64::NEG_INFINITY,
            aggro: Default::default(),
            body_items: crate::bodyloot::Tracker::new(),
        };
        // (r471, main.rs `restore_story_foes`) the fights a restored stage started that still stand are the server's again
        let restored: Vec<u32> = rp.story.restored_foes().to_vec();
        rp.note_story_foe_refs(&restored, "a restored stage's StartCombat");
        rp
    }

    /// (mq-run round 103) The server's fights on, as the gym's server runs them (`--server-combat`), from the world's placed actors
    /// (`world_txt`); `take_placed` false is the server's --no-story-placed-foes.
    pub fn with_fights(&mut self, world_txt: Option<&str>, take_placed: bool) {
        let mut f = crate::fights::Fights::new(true, crate::fights::Data::installed(world_txt));
        f.joins_on = crate::fightjoins::on();
        f.take_placed = take_placed;
        // (round 172, main.rs --no-story-fight-hold) SK_STORY_FIGHT_HOLD=0: a story-started fight is handed back calm, as before
        f.story_hold = !std::env::var("SK_STORY_FIGHT_HOLD").is_ok_and(|v| v == "0");
        self.fights = Some(f);
    }

    /// main.rs `story_outcome_run`'s fights part: the story's enables (`story_enabled`, at the forced landing marker it set in the same
    /// outcome), its StartCombat on a placed actor (`story_combat`), its landing markers (`note_landing`).
    fn outcome_fights(&mut self, out: &crate::story::Outcome) {
        let Some(f) = self.fights.as_mut() else { return };
        let (starts, lands) = crate::fights::story_combat_calls(&out.calls);
        let t = self.t;
        for (a, m) in &lands {
            f.note_landing(*a, *m);
        }
        for r in starts {
            f.story_combat(r, t);
        }
        // (round 163, main.rs's StopCombat rule) the story's StopCombat or StopCombatAlarm on a foe the server fights ends that fight
        // (MQ206 230's Fragment_57: Alduin's StopCombatAlarm as he escapes)
        if std::env::var("SK_STORY_NO_STOP_FIGHT").is_err() {
            let stops: Vec<(u32, String)> = out.calls.iter().filter(|c| (c.native.eq_ignore_ascii_case("Actor.StopCombat") || c.native.eq_ignore_ascii_case("Actor.StopCombatAlarm")) && f.drives(c.target)).map(|c| (c.target, c.native.clone())).collect();
            for (r, n) in stops {
                f.stop(r, t, "the story's StopCombat");
                self.log.push(format!("{t:7.1} fights: {r:08X} stops (the story's {n})"));
            }
        }
        for c in out.calls.iter().filter(|c| c.target != 0 && c.target < 0xFF00_0000) {
            if c.native.eq_ignore_ascii_case("objectreference.enable") {
                let land = lands.iter().find(|l| l.0 == c.target).map(|l| l.1);
                let at = land.and_then(|m| self.story.ref_place(m)).or_else(|| self.story.ref_place(c.target));
                let outs = f.story_enabled(c.target, at, t);
                if !outs.is_empty() {
                    self.log.push(format!("{t:7.1} fights: {:08X} the server's from its enable", c.target));
                }
            } else if c.native.eq_ignore_ascii_case("objectreference.disable") {
                f.story_disabled(c.target);
            }
        }
    }

    /// main.rs `tick_fights`: the placed foes taken, the kept story actors, the arenas run to now, the foes' health to the story, and a
    /// kept actor's fall as its bleedout (round 99's `downed`).
    fn tick_fights(&mut self) {
        let Some(f) = self.fights.as_mut() else { return };
        let t = self.t;
        // (r742, main.rs `tick_fights`; SK_HELD_DRAGON_STANDS productionized by r760) the puppets the story raised from its restraint, no
        // server flight flies
        {
            let raised = &self.actors.raised;
            let ground: Vec<u32> = self.actors.foe_bodies().into_iter().map(|b| b.0).filter(|r| raised.contains(r)).collect();
            f.set_held_ground(ground);
        }
        let st = &self.story;
        let aloft = &self.held_flight;
        let mut outs = f.take_story_combat(t, &|r| st.ref_place(r), &|r| st.grounded_since(r).is_some() && !aloft.aloft(r));
        for o in &outs {
            if let crate::fights::Out::Combat { form, fighting: true } = o {
                self.log.push(format!("{t:7.1} fights: {form:08X} starts its fight on the server (the story's StartCombat)"));
            }
        }
        // (round 166, main.rs `tick_fights`) a story flyer with a landing marker engages the party on its own detection
        f.note_grounded(&|r| st.grounded_since(r).is_some());
        // (r1124, main.rs) those the server flies in meet the party in flight
        if let Some(fl) = self.flyers.as_ref().filter(|_| crate::fights::met_in_flight_on()) {
            let may = crate::flyers::server_flyers(st, &sk_sim::races::Races::installed());
            let flying: Vec<u32> = may.iter().copied().filter(|&a| crate::flyers::in_flight(fl, &self.held_flight, a)).collect();
            f.set_server_flown(may, flying);
        }
        let engaged = f.engage_landing_flyers(t, &|r| st.ref_place(r), &|r| st.ref_enabled(r));
        for o in &engaged {
            if let crate::fights::Out::Combat { form, fighting: true } = o {
                self.log.push(format!("{t:7.1} fights: {form:08X} engages the party on the server (its own detection; down at its landing marker)"));
            }
        }
        outs.extend(engaged);
        let bleed = crate::papyrus::model::Model::bleedout_switch();
        let foes = f.foe_forms();
        f.kept = foes.iter().copied().filter(|&r| st.holds(r) && (f.crime_faction_of(r) != 0 || (bleed && st.keeps_alive(r)))).collect();
        outs.extend(f.advance(t));
        let health: Vec<(u32, f32)> = foes.iter().filter_map(|&r| f.health_fraction(r).map(|h| (r, h))).collect();
        let downed = std::mem::take(&mut f.downed);
        let flights = f.dragon_flights();
        let was = |r: u32| self.report.flights.iter().rev().find(|x| x.1 == r).map(|x| x.2);
        let mut new: Vec<(f64, u32, i32)> = flights.iter().filter(|x| was(x.0) != Some(x.1)).map(|x| (t, x.0, x.1)).collect();
        new.extend(self.report.flights.iter().map(|x| x.1).collect::<BTreeSet<u32>>().into_iter().filter(|r| was(*r) != Some(-1) && !flights.iter().any(|x| x.0 == *r)).map(|r| (t, r, -1)));
        self.report.flights.extend(new);
        self.story.set_fight_flights(&flights);
        for (r, h) in health {
            self.story.set_health_fraction(r, h);
        }
        for r in downed {
            if bleed && self.story.bled_out(r, t) {
                self.log.push(format!("{t:7.1} story: {r:08X} is in its bleedout (the server's fight struck it down)"));
            }
        }
        self.fight_outs(outs);
    }

    /// (round 166) main.rs `send_fights`'s story part: the server's fight's combat changes and deaths are the story's (the foe's
    /// OnCombatStateChanged: MQ104 65; its OnDeath: MQ104 80), run once here, never left to a game's engine. `SK_LEG_FIGHT_STORY=0`: the
    /// old replay, which dropped them (only the bleedout reached the story).
    fn fight_outs(&mut self, outs: Vec<crate::fights::Out>) {
        if std::env::var("SK_LEG_FIGHT_STORY").is_ok_and(|v| v == "0") {
            return;
        }
        let t = self.t;
        for o in outs {
            match o {
                crate::fights::Out::Combat { form, fighting } => {
                    let out = self.story.combat_changed(form, fighting, t);
                    self.outcome(out, &format!("{form:08X} {} combat (the server's fight)", if fighting { "in" } else { "out of" }));
                }
                crate::fights::Out::CombatWith { form, with } => {
                    let out = self.story.combat_with(form, with, t); // (r1027: as main.rs)
                    self.outcome(out, &format!("{form:08X} in combat with {with:08X} (the server's fight)"));
                }
                crate::fights::Out::Turned { form } => {
                    let out = self.story.combat_turned(form, t); // (r1021)
                    self.outcome(out, &format!("{form:08X} takes the party on (the server's fight)"));
                }
                crate::fights::Out::Fact(cls, form, 1, _) if cls == "death" => {
                    let by_player = self.fights.as_ref().is_some_and(|f| f.killer_of(form) != 0);
                    let at = self.fights.as_ref().and_then(|f| f.pos_of(form)); // (r1124, as main.rs)
                    let out = self.story.died_at(form, by_player, t, at);
                    self.outcome(out, &format!("{form:08X} died (the server's fight)"));
                }
                _ => {}
            }
        }
    }

    /// A new game's lead (mq-run round 58): the replay's poses start at the recording's 0 and load the cells round the cart at once, while
    /// the run's MQ101 start comes as its report ~60 s on, so the lead horses' aliases (MQ101StartingCellLoadRegisterScript, filled at
    /// MQ101 10) were empty when the load was heard and past `cellload::RACE_S` when they filled: MQ101 12 never came, Scene1 waited in
    /// its "wait for the cell" phase and MQ101 35 never. In the engine the new game starts MQ101 before the world loads; in the run the
    /// load came within `RACE_S` of the start (main.rs `rehear_cell_loads`). So once MQ101 10 is set the held cells' loads are heard
    /// again for `RACE_S` by the references that did not hear them (cellload.rs `rearm`), once per leg.
    fn rearm_new_game(&mut self) {
        if !self.new_game_rearm || self.story.stage_of(crate::carts::MQ101).is_none_or(|s| s < 10) {
            return;
        }
        self.new_game_rearm = false;
        let n = self.cells.rearm(self.t);
        self.log.push(format!("{:7.1} the new game: MQ101 10 set, {n} held cells' loads heard again (the replay's lead)", self.t));
    }

    /// (mq-run round 227) MQ101's carts on the server's ride now (carts.rs): each cart's place, for a driver that seats the party on one.
    /// (round 436, foecount.rs) The leg's two numbers, as lines: the fight starts this replay's server made, by who began them (a
    /// replay has no game's engine: every one is the server's), and the foe census: each alias actor near the party that fights
    /// the players (`Fights::hostile_now`, or its record) and that no server driver took (`Report::drivers`' "no driver"), by reason.
    /// Such a foe's fight a live server could only learn of from a game's report.
    pub fn foe_numbers(&self) -> (String, String) {
        let starts = self.fights.as_ref().map(|f| f.starts.clone()).unwrap_or_default();
        let mut c = crate::foecount::FoeCensus::default();
        let foes: Vec<(u32, &'static str)> = self
            .report
            .drivers
            .iter()
            .filter_map(|(&f, v)| {
                let why = v.strip_prefix("no driver: ")?;
                let fi = self.fights.as_ref()?;
                if !(fi.hostile_now(f) || fi.hostile(fi.base_of_form(f))) {
                    return None;
                }
                let class = if why.contains("no interior region") { "an exterior alias actor" } else { "its interior's region has not taken it" };
                crate::foecount::foe_reason(class, Some(why)).map(|r| (f, r))
            })
            .collect();
        (starts.line(), c.pass(&foes))
    }

    pub fn ride_carts(&self) -> Vec<[f32; 3]> {
        self.ride.as_ref().map(|r| r.units.iter().map(|u| u.cart.cart_pos()).collect()).unwrap_or_default()
    }

    /// (r674) The server's own place for an NPC as the Talk reach check measures it (main.rs `npc_server_place`), with the parts a
    /// replay has: the story's puppet, the server's fight, the region's sim, the interior and exterior alias regions, else the seat the
    /// server holds for it (`held_seats`).
    /// (r712) The regions are main.rs's `npcs.pos_of` (streamnpcs.rs: the streamed exteriors' regions, then `Interiors::place_of`); the
    /// replay has no streamed exteriors, but its `interiors` holds r628's exterior alias regions too. Without them a replay had no place
    /// of the server's for an actor such a region drives, and the Talk reach was not measured at all, where the live server measured
    /// it at the region's place: leg 14's gatekeeper on MQ301's travel at his creation marker, `far` in every gym run since r628.
    pub fn npc_server_place(&self, npc: u32) -> Option<(u32, [f32; 3])> {
        self.actors
            .pose_of(npc)
            .or_else(|| self.fights.as_ref().and_then(|f| f.pos_of(npc)))
            .or_else(|| self.region.as_ref().and_then(|r| r.driven_positions().into_iter().find(|(f, _)| *f == npc).map(|(_, p)| (r.cell, p))))
            .or_else(|| self.interiors.as_ref().and_then(|i| i.place_of(npc)))
            .or_else(|| self.held_seats.get(&npc).and_then(|&seat| self.story.ref_place(seat)))
    }

    /// (mq-run round 150) Where the server tells the games it has its NPCs (main.rs `tick_away_places`, simhost `server_places`).
    pub fn server_places(&self) -> Vec<(u32, u32, [f32; 3])> {
        // (as main.rs `tick_away_places`: the region's NPCs, then the story actors' puppets -- round 151: one the sim handed over)
        let mut v = self.region.as_ref().map(|r| crate::simhost::server_places(r, &self.story)).unwrap_or_default();
        v.extend(self.actors.sent_forms().into_iter().filter_map(|f| self.actors.pose_of(f).map(|(s, p)| (f, s, p))));
        v
    }

    /// The sim's region (the scenes' package host), for a test's switches.
    pub fn region_mut(&mut self) -> Option<&mut Region> {
        self.region.as_mut()
    }

    /// (round 169) The story and the sim's region at once, for a test that calls the movers itself.
    pub fn story_and_region(&mut self) -> (&mut Story, Option<&mut Region>) {
        (&mut self.story, self.region.as_mut())
    }

    /// The story actors' scopes (`Q:FROM[-TO],..` with editor ids resolved by `edid`; `off`: none).
    /// (mq-run round 308) The server's runtime record as main.rs `save_runtime` writes it: the story's (`Story::runtime_record_with`,
    /// with the story actors' bodies) and the flight keepers' legs at the replay's clock (flyers.rs `record`).
    pub fn runtime_record(&self) -> String {
        let mut extra = crate::flyers::record(&self.aloft, &self.held_flight, self.flyers.as_ref(), self.t);
        // (r789, 12-17, SK_TRIG_RECORD_INSIDE) the NPC bodies' trigger occupancy, as main.rs `save_runtime` writes it
        if crate::storytrig::record_inside_on() {
            extra.extend(self.trig.npc_record());
        }
        self.story.runtime_record_with(&extra)
    }

    /// (mq-run round 308) A runtime record restored as main.rs does on a resume: all or nothing (`Story::restore_runtime_with`, the
    /// flyers' lines read first by flyers.rs `check_record` at the replay's clock).
    pub fn restore_runtime(&mut self, text: &str) -> Result<String, String> {
        let now = self.t;
        let (mut fr, mut inside) = (None, Vec::new());
        let s = self.story.restore_runtime_with(text, |x| {
            // (round 323: a live server's record carries the party's lock fact too, `plock`: the replay sends no game anything, read and left)
            // (r789, 12-17: and the NPC bodies' trigger occupancy, `trigin`, read here and put back below with SK_TRIG_RECORD_INSIDE)
            let (trigin, x): (Vec<String>, Vec<String>) = x.iter().cloned().partition(|l| l.split(' ').next() == Some(crate::storytrig::RECORD_TAG));
            inside = crate::storytrig::read_record(&trigin)?;
            let (locks, flights): (Vec<String>, Vec<String>) = x.into_iter().partition(|l| l.split(' ').next() == Some(crate::playerlock::RECORD_TAG));
            crate::playerlock::check_record(&locks)?;
            fr = Some(crate::flyers::check_record(&flights, now)?);
            Ok(())
        })?;
        if let Some(fr) = fr {
            crate::flyers::apply_record(fr, &mut self.aloft, &mut self.held_flight, self.flyers.as_mut());
        }
        if crate::storytrig::record_inside_on() {
            if inside.is_empty() {
                // (r796, 12-17) a record with no `trigin` lines: its NPC bodies' occupancy from their recorded places (main.rs's rule)
                let st = &self.story;
                self.trig.seed_npcs_at(&st.record_npc_bodies(), |v| st.ref_enabled(v));
            } else {
                self.trig.restore_npcs(&inside);
            }
        }
        Ok(s)
    }

    pub fn set_story_actors(&mut self, spec: &str, edid: impl Fn(&str) -> Option<u32>) {
        if spec.eq_ignore_ascii_case("off") {
            self.actors = crate::storyactors::StoryActors::default();
            return;
        }
        let (scope, bad) = crate::storyactors::parse_scope(spec, edid);
        for b in bad {
            self.log.push(format!("story actors: can't read scope item {b:?}"));
        }
        let scenes = self.actors.scenes;
        self.actors = crate::storyactors::StoryActors::new(!scope.is_empty(), scope).with_scenes(scenes);
    }

    /// (r625) The restraint quests (main.rs `--story-restraint`), and the restraints the story's restore found standing with them
    /// (main.rs does the same after its restore).
    pub fn set_restraint_quests(&mut self, quests: Vec<u32>) {
        self.actors.set_restraint_quests(quests);
        let t = self.t;
        for l in self.actors.restore_restraints(&self.story.restored_restraints().to_vec(), t) {
            self.report.actors_log.push(format!("{t:7.1} {l}"));
        }
    }

    /// (mq-run round 113) The scene rule (main.rs `--no-scene-actors`; storyactors.rs `scenes`, Model::scene_actors) on or off.
    pub fn set_scene_actors(&mut self, on: bool) {
        self.actors.scenes = on;
        self.story.set_scene_actors(on);
    }

    /// (main.rs's forced-greet pass, the seats only) The packages that seat an actor the server runs (no game owns it) hold that seat on
    /// the server and send the seat's anim object event once (main.rs `story_seated`, host.rs `seated`): MQ203 48 on Esbern's
    /// AnimObjectUnequip. An actor a game owns is seated on its owner's word, which a replay has none of (round 53). The seat must be in
    /// the actor's space (main.rs `seat_hold`).
    fn tick_seats(&mut self) {
        let Some(g) = self.greets.as_mut() else { return };
        let npcs = self.story.package_actors();
        // (mq-run round 196) the party as main.rs's candidates (each player's pose and space), its clock, the quests' packages: the
        // greets are recorded (`Report::greets`); a replay's conversations come from its inputs
        g.quests = self.story.package_quests();
        g.clock = self.t;
        g.walk = true;
        // (r1129, main.rs the same) the greeters whose puppet follows the story's place
        let walked: BTreeSet<u32> = self.region.as_ref().map(|r| r.alias_walks_now(self.t).into_iter().map(|w| w.0).collect()).unwrap_or_default();
        g.movable = npcs.iter().map(|n| n.0).filter(|&f| self.actors.holds(f) && !walked.contains(&f) && !self.held_seats.contains_key(&f)).collect();
        g.world_clock = true; // (r876, SK_GREET_PASS_HOURS: the replay's story clock stands for the server's world clock, on since r874)
        let cands: Vec<crate::forcegreet::Candidate> = self
            .poses
            .iter()
            .filter_map(|(&who, &pos)| self.spaces.get(&who).map(|&space| crate::forcegreet::Candidate { conn: who as u16, pos, space, sneaking: false }))
            .collect();
        let pass = {
            let (model, _, _) = self.story.parts();
            let mut env = crate::papyrus::model::ModelEnv::new(model);
            g.pass(&mut env, &npcs, &BTreeMap::new(), &cands, &BTreeSet::new(), self.ticks)
        };
        for l in &pass.log {
            self.log.push(format!("{:7.1} {l}", self.t));
        }
        for gr in &pass.greets {
            self.log.push(format!("{:7.1} forcegreet: {:08X} greets player #{} ({:08X})", self.t, gr.npc, gr.conn, gr.package));
            self.report.greets.push((self.t, gr.npc, gr.package, gr.conn));
        }
        let (owned, actors, st, region) = (&self.owned, &self.actors, &self.story, self.region.as_ref());
        let ints = self.interiors.as_ref().filter(|_| replay_seat_regions_on());
        let seats: BTreeMap<u32, u32> = pass
            .seats
            .into_iter()
            .filter(|(n, _)| !region.is_some_and(|r| r.driven(*n))) // (the inn's sim seats its own: simhost's furn fact)
            // (r859, main.rs `!self.npcs.driven(n)`: the interior regions seat their own too) Before, the replay held the seat of an actor an
            // interior region ran: the hold made it a story hold, the region let it go, and the census counted it game-run until the story
            // actors took it (leg 07 and 13: Elisif 000198C1 on MS06JarlPrequestStay's 000CBFE1, as the party came into the Blue Palace)
            .filter(|(n, _)| !ints.is_some_and(|i| i.driver(*n).is_some()))
            .filter(|(n, _)| !owned.contains_key(n) || actors.holds(*n))
            // (mq-run round 246) main.rs's rule (forcegreet.rs `seat_hold`; `replay_seat_ok`)
            .filter(|&(n, seat)| replay_seat_ok(replay_seat_rule_on(), st.place_of(seat).1, st.place_of(n).1, st.ref_enabled(n)))
            .collect();
        let seats = self.story.seats_spanned(&self.held_seats, seats); // (r1032)
        let t = self.t;
        for (&npc, &seat) in &seats {
            if self.held_seats.get(&npc) == Some(&seat) {
                continue;
            }
            self.log.push(format!("{t:7.1} seats: {npc:08X}: its package seats it on {seat:08X}: the server holds that seat"));
            self.furn_ledger.insert(npc, seat); // (main.rs writes the hold into the ledger: `set_authority("furn", npc, seat)`)
            let o = self.story.seated(npc, t);
            self.outcome(o, "seated");
            // (round 242; r1028: main.rs's one funnel, story.rs `seat_word`)
            self.furniture_hears(npc, seat, SeatBy::Held, None, t);
        }
        // (r850) a seat no package of the NPC's holds any more is let go in the replay's ledger too, as main.rs does (round 359,
        // `release_seat`): leg 00's whole run kept Hadvar's cart seat 000654E6 from Helgen, and at the keep's cave mouth (3639 s) the story
        // put him back in it: he never escorted the party
        for (npc, seat) in crate::forcegreet::seats_released(&self.held_seats, &seats) {
            if self.furn_ledger.get(&npc) == Some(&seat) {
                self.furn_ledger.remove(&npc);
            }
            if !self.interiors.as_ref().is_some_and(|i| i.driver(npc).is_some()) {
                self.furniture_hears(npc, 0, SeatBy::Held, None, t);
            }
        }
        self.held_seats = seats;
        for (npc, seat) in self.story.seats_unheard(&self.held_seats) {
            self.furniture_hears(npc, seat, SeatBy::Held, None, t);
        }
    }

    /// (r1028) main.rs `furniture_hears`: the furniture's OnActivate, once for the arrival, whoever the seater.
    fn furniture_hears(&mut self, npc: u32, seat: u32, by: SeatBy, ledger: Option<u32>, t: f64) {
        if let Some(o) = self.story.seat_word(npc, seat, by, ledger, t) {
            self.outcome(o, &format!("{npc:08X} sat on {seat:08X} ({by:?}: its OnActivate)"));
        }
    }

    /// (mq-run round 273) The interior regions a live server would have for the party (interiors.rs `sync`), and each running quest's
    /// alias actor near the party decided between the story's hold, a region and a game's engine (`Report::drivers`).
    fn tick_interiors(&mut self, party: &[(u32, [f32; 3])], t: f64) {
        if self.interiors.is_none() {
            let t0 = std::time::Instant::now();
            let Some((wd, pk)) = self.procs.index() else { return };
            let wd = std::sync::Arc::new(wd.clone());
            let nav = sk_sim::nav::sknav::find("all.sknav").and_then(|p| sk_sim::nav::store::Store::open(&p, 512).ok()).map(std::sync::Arc::new);
            self.interiors = Some(crate::interiors::Interiors::new(pk, Some(wd), nav));
            self.report.actors_log.push(format!("{t:7.1} interiors: the world index shared in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0));
        }
        let st = &self.story;
        let stages: BTreeMap<u32, u16> = st.running_quests().into_iter().filter_map(|q| st.stage_of(q).map(|x| (q, x))).collect();
        let hour = self.region.as_ref().map_or(10.0 + t * 20.0 / 3600.0, |r| r.game_hour() as f64);
        let scenes = crate::simhost::held_by_scenes(self.region.as_ref(), st);
        // (r731) an actor in a party member's interior beyond NEAR is offered too (interiors.rs `alias_reach`); only those within NEAR are
        // counted by who drives them (`Report::drivers`, the pinned count), as before
        let no_driver_off = crate::norun::disabled_no_driver_on();
        let mut near: Vec<(u32, bool)> = Vec::new();
        let mut counted: BTreeSet<u32> = BTreeSet::new();
        let mut points: BTreeMap<u32, (u32, [f32; 3])> = BTreeMap::new();
        for q in st.running_quests() {
            for (_, r) in st.alias_holders(q) {
                if st.is_dead(r) || near.iter().any(|n| n.0 == r) || no_driver_off && !st.ref_enabled(r) {
                    continue; // (r1002, SK_DISABLED_NO_DRIVER: as main.rs `tick_interiors_live`)
                }
                if self.ride.as_ref().is_some_and(|x| x.keeps(r)) {
                    // (r845, SK_RIDE_OWNS_BODIES) the ride's alone, as main.rs `tick_interiors_live`: not offered to a region
                    if self.report.drivers.get(&r).is_none_or(|v| v != "the ride") {
                        self.report.actors_log.push(format!("{t:7.1} interiors: {r:08X}: the ride"));
                        self.report.drivers.insert(r, "the ride".into());
                    }
                    continue;
                }
                if self.flyers.as_ref().is_some_and(|f| crate::flyers::owns_body(f, &self.held_flight, &self.aloft, r)) {
                    // (r989, SK_FLYER_OWNS_BODY) the flight's alone, as main.rs `tick_interiors_live`: not offered to a region
                    // (build 461's proof) and said so, as the ride is: before, the actor's driver row kept what the last offer before
                    // the flight had said (Alduin 0004E9BD: "no driver: ... Orbit", asked between two flights), for the rest of the run
                    if self.report.drivers.get(&r).is_none_or(|v| v != "the flight") {
                        self.report.actors_log.push(format!("{t:7.1} interiors: {r:08X}: the flight"));
                        self.report.drivers.insert(r, "the flight".into());
                    }
                    continue;
                }
                let Some((space, pos)) = st.ref_place(r) else { continue };
                // (r869, SK_EXT_LOADED_CELLS) outside, in a member's loaded cell too (interiors.rs `offer_reach`), as main.rs
                match crate::interiors::offer_reach(party, space, pos, !st.space_is_exterior(space)) {
                    crate::interiors::AliasReach::Away => continue,
                    crate::interiors::AliasReach::Near => {
                        counted.insert(r);
                    }
                    crate::interiors::AliasReach::InCell => {}
                }
                // (round 313) a foe the server's fight has is a server hold too: the story actors leave it to the fight (`taken`)
                // (r1009, main.rs `alias_held`) a body held only between a flight and its next driver is free for a region to take
                let held = self.actors.holds_firmly(r) || scenes.contains(&r) || self.held_seats.contains_key(&r) || self.fights.as_ref().is_some_and(|x| x.drives(r))
                    || self.region.as_ref().is_some_and(|x| x.walk_gave_up(r));
                // (bench irileth-walk-end, SK_WALK_BY_BODY) taken where the story's walk has it, not at its start (main.rs the same)
                if let Some(p) = (!held && self.interiors.as_ref().is_some_and(|i| i.driver(r).is_none())).then(|| self.region.as_ref()?.walk_point_now(st, r, t)).flatten() {
                    if crate::interiors::offer_reach(party, p.0, p.1, !st.space_is_exterior(p.0)) == crate::interiors::AliasReach::Away {
                        continue;
                    }
                    points.insert(r, p);
                }
                near.push((r, held));
            }
        }
        let ints = self.interiors.as_mut().unwrap();
        let spaces: Vec<u32> = party.iter().map(|p| p.0).collect();
        let _w_sync = sk_sim::worklog::span("interiors sync", || format!("{spaces:08X?}"));
        let lines = ints.sync(&spaces, &stages, true, Some(hour));
        drop(_w_sync);
        for l in lines {
            self.report.actors_log.push(format!("{t:7.1} {l}"));
        }
        let _w_hand = sk_sim::worklog::span("interiors hand story", String::new);
        // (round 526) the story's facts for the regions' package conditions (GetInFaction on the offered actors, GetOpenState, ...)
        let offered: Vec<(u32, Option<(u32, [f32; 3])>)> = near.iter().map(|&(r, _)| (r, self.story.ref_place(r))).collect();
        ints.hand_story(&self.story, &offered);
        // (r757, SK_ESCORT_LEAF) the party for the runners' player (an Escort's followers), as main.rs `tick_interiors_live` tells them
        if crate::interiors::escort_leaf_on() || crate::interiors::story_leaves_on() {
            ints.set_party(party);
        }
        drop(_w_hand);
        // (r628) an exterior region lets go of the actors not offered now (`Interiors::release_unoffered_exterior`)
        let offered: BTreeSet<u32> = near.iter().map(|n| n.0).collect();
        let _ = ints.release_unoffered_exterior(&offered);
        if no_driver_off {
            for (f, c, _) in ints.release_disabled(&|f| self.story.ref_enabled(f), &|f| self.story.ref_place(f)) {
                self.report.actors_log.push(format!("{t:7.1} interiors: {f:08X} is disabled by the story: {c:08X}'s region lets it go"));
            }
        }
        for (r, held) in near {
            let inn = self.region.as_ref().is_some_and(|x| x.driven(r));
            let d = if inn {
                crate::interiors::Driver::Region(self.region.as_ref().map_or(0, |x| x.cell))
            } else {
                let proc = self.procs.for_handover(&self.story, r); // (round 527: decided at first sight, as live)
                let _w = sk_sim::worklog::span("interiors drive", || format!("{r:08X}"));
                ints.drive(r, self.story.base_of(r), points.get(&r).copied().or_else(|| self.story.ref_place(r)), held, &proc)
            };
            let v = match d {
                // (r1009) no region runs it: its flight's hold keeps it (flyers.rs `Held::settle`, the story actors' puppet), the region's
                // reason said with it: a package nobody runs must stay visible
                crate::interiors::Driver::Nobody(why) if self.held_flight.between(r) && self.actors.holds(r) => format!("the hold after its flight (its region: {why})"),
                crate::interiors::Driver::Nobody(why) => format!("no driver: {why}"),
                d => d.class().to_string(),
            };
            // (r716) a disabled one is not counted by who drives it: no game's engine runs a disabled reference (the census's rule below)
            if crate::interiors::skips_disabled_alias(self.story.is_enabled(r)) {
                continue;
            }
            // (r731) one offered from beyond NEAR is said once a driver, not counted (the drivers' pin is NEAR's)
            if !counted.contains(&r) {
                if self.report.far_drivers.get(&r) != Some(&v) {
                    self.report.actors_log.push(format!("{t:7.1} interiors: {r:08X}: {v} (in the party's interior beyond NEAR, r731)"));
                    self.report.far_drivers.insert(r, v);
                }
                continue;
            }
            if self.report.drivers.get(&r) != Some(&v) {
                self.report.actors_log.push(format!("{t:7.1} interiors: {r:08X}: {v}"));
                self.report.drivers.insert(r, v);
            }
        }
        // (r1009, main.rs the same) one a region has now is the region's alone
        for l in self.actors.let_go_between(&|f| ints.driver(f).is_some()) {
            self.report.actors_log.push(format!("{t:7.1} {l}"));
        }
        let mut activated: Vec<(u32, u32, i32)> = Vec::new();
        // (the replay has no games to tell; r651: the regions' seat facts go into the replay's ledger, as main.rs's `send_fights` puts
        // them in the live server's: `furn_ledger`)
        let _w_adv = sk_sim::worklog::span("regions advance", || format!("{:08X?}", ints.regions.keys().collect::<Vec<_>>()));
        let outs = ints.advance(t);
        drop(_w_adv);
        let mut seated: Vec<(u32, u32, Option<u32>)> = Vec::new();
        for o in outs {
            if let crate::fights::Out::Fact(cls, form, v, _) = o {
                if cls == "furn" {
                    seated.push((form, v as u32, self.furn_ledger.get(&form).copied())); // (r1028)
                    if replay_region_furn_on() {
                        self.furn_ledger.insert(form, v as u32);
                    }
                }
            }
        }
        let loaded = std::mem::take(&mut ints.seats_loaded);
        // (r850) what its actors' Activate procedures activated, on the story (main.rs the same)
        for (by, target, n) in ints.take_activations() {
            self.report.actors_log.push(format!("{t:7.1} interiors: {by:08X} activates {target:08X} ({n}; its package's Activate)"));
            activated.push((by, target, n));
        }
        // (r628b) an actor a region took through a load door: the story's place follows (main.rs the same)
        for (f, sp, p) in ints.take_crossed() {
            self.story.server_moved(f, sp, p);
            self.report.actors_log.push(format!("{t:7.1} interiors: {f:08X} through a load door to {sp:08X} at ({:.0}, {:.0}, {:.0})", p[0], p[1], p[2]));
        }
        // (r757, SK_ESCORT_LEAF) one writer: an escort a region runs is where the region has it, for the story too (main.rs the same)
        for (f, sp, p) in ints.escorting() {
            if self.story.ref_place(f).is_none_or(|(s0, p0)| s0 != sp || (p0[0] - p[0]).hypot(p0[1] - p[1]) > 1.0) {
                self.story.server_moved(f, sp, p);
            }
        }
        // (bench irileth-walk-end, SK_WALK_BY_BODY) and a story walk's body (main.rs the same)
        if let Some(r) = self.region.as_mut() {
            for l in r.sync_walk_bodies(&mut self.story, |f| ints.place_of(f)) {
                self.report.actors_log.push(format!("{t:7.1} {l}"));
            }
            if r.any_let_go() {
                // (r1101, main.rs the same) let go in the look that makes its walk again, before the story actors' next turn (and before its
                // region's next step, once in five of these): the region has it until then, never nobody
                self.alias_walk_at = f64::NEG_INFINITY;
            }
        }
        for (form, seat, was) in seated {
            // (r1028, main.rs `send_fights`: a region's seat facts through the one funnel)
            self.furniture_hears(form, seat, if loaded.contains(&(form, seat)) { SeatBy::Loaded } else { SeatBy::Region }, was, t);
        }
        for (by, target, n) in activated {
            let o = self.story.activated_by(target, by, n, t);
            self.outcome(o, &format!("{by:08X} activated {target:08X} (its package)"));
        }
    }

    /// (r607) main.rs `tick_story_actors`'s first step: a scoped quest's alias actor a region adopted is given up to the story unless the
    /// rule lets the region keep it (interiors.rs `story_takes_back`; the replay has the interior regions only). Each one counted.
    fn story_takes_back(&mut self, t: f64) {
        let Some(ints) = self.interiors.as_ref() else { return };
        let st = &self.story;
        let scoped: Vec<u32> = crate::storyactors::scoped_quests(&self.actors.scope, st).into_iter().flat_map(|q| st.alias_holders(q)).map(|h| h.1).collect();
        let mine: Vec<u32> = scoped.into_iter().filter(|&f| ints.driver(f).is_some()).collect();
        if mine.is_empty() {
            return;
        }
        // (main.rs `alias_region_ok`: the exterior's rule, furniture false; empty with SK_EXTERIOR_HANDOVER off)
        let scenes = crate::simhost::held_by_scenes(self.region.as_ref(), st);
        let mut give = Vec::new();
        for f in mine {
            let ok = crate::interiors::exterior_handover_on() && {
                let held = self.actors.holds_firmly(f) || scenes.contains(&f) || self.held_seats.contains_key(&f) || self.fights.as_ref().is_some_and(|x| x.drives(f));
                let proc = self.procs.for_handover(&self.story, f);
                crate::interiors::region_takes_alias(held, &proc, false).is_ok()
            };
            if crate::interiors::story_takes_back(ok, false, true) {
                give.push(f);
            }
        }
        let ints = self.interiors.as_mut().unwrap();
        for f in give {
            if ints.take(f).is_some() {
                *self.report.give_ups.entry(f).or_default() += 1;
                self.report.actors_log.push(format!("{t:7.1} story actors: {f:08X} given up by its exterior's region (adopted before its quest ran): the story's from now"));
            }
        }
    }

    /// (r655) The alias walks the server runs now (simhost `alias_walks_now`): (actor, where it began, destination, fraction).
    pub fn alias_walks_now(&self) -> Vec<(u32, (u32, [f32; 3]), u32, f32)> {
        self.region.as_ref().map(|r| r.alias_walks_now(self.t)).unwrap_or_default()
    }

    /// The story actors' step (main.rs `tick_story_actors`) and the replayed census (`Report::game_run`).
    fn tick_story_actors(&mut self) {
        let t = self.t;
        {
            let _w = sk_sim::worklog::span("story takes back", String::new);
            self.story_takes_back(t);
        }
        let _w_wide = sk_sim::worklog::span("story actors wide candidates", String::new);
        let party: Vec<(u32, [f32; 3])> = self.poses.iter().filter_map(|(w, p)| self.spaces.get(w).map(|&s| (s, *p))).collect();
        // (round 260) the procedures of the actors the wide scope alone would take: a puppet takes those it runs
        let mut runs_of: BTreeMap<u32, Result<(), String>> = BTreeMap::new();
        if self.ticks % 5 == 0 || !self.actors.puppets.is_empty() {
            for (f, q, s) in self.actors.wide_candidates(&self.story, &party) {
                if let Some(v) = self.procs.of(&self.story, f, q, s) {
                    runs_of.insert(f, crate::storyactors::puppet_runs(&v, self.seats.get(&f).is_some_and(|&x| x != 0)));
                }
            }
        }
        drop(_w_wide);
        let runs = |f: u32| runs_of.get(&f).cloned();
        let walks = self.region.as_ref().map(|r| r.alias_walks_now(t)).unwrap_or_default();
        let region = self.region.as_ref();
        // (mq-run round 313, main.rs's `taken`) a foe the server's fight has is the fight's: its one writer and its one body (the
        // triggers, the cones, the strikes and the stream all read the fight's pose); the story actors hold no copy of it. Before, the
        // replay left the fight out, so a flyer the stream held (round 307) kept a second body at its flight's last pose, which the
        // triggers tested first (leg 04: Mirmulnir never entered 000ABD26).
        let fights = self.fights.as_ref();
        // (r607) and an interior region's actor, as main.rs's `taken` has it (`npcs.driven`: the interiors' too): before, the replay's
        // story actors kept a puppet the keep's region drove, where the live server let it go (build 412: 0005CEED / 0005CEEF). With
        // SK_INTERIOR_KEEPS_ALIAS=0 the replay as before (the take-back gives such an actor up at once anyway). Not one a scene the
        // server plays holds: the region yields that one to the story (its `drive`'s hold), so the story takes it now, with no tick
        // where neither has it (`interiors::story_leaves_to_interior`)
        let ints = self.interiors.as_ref().filter(|_| crate::interiors::interior_keeps_alias_on());
        let scene_held = crate::simhost::held_by_scenes(region, &self.story);
        let ride = self.ride.as_ref(); // (r845)
        let no_driver_off = crate::norun::disabled_no_driver_on();
        let taken = |f: u32| region.is_some_and(|r| r.driven(f)) || fights.is_some_and(|x| x.drives(f)) || crate::interiors::story_leaves_to_interior(ints.is_some_and(|i| i.driver(f).is_some()), scene_held.contains(&f)) || ride.is_some_and(|r| r.keeps(f))
            || no_driver_off && !self.story.ref_enabled(f); // (r1002, SK_DISABLED_NO_DRIVER: as main.rs's `taken`)
        // (build 420) the ledger's `furn` fact as a live server has it: a test's own (`seats`), else the seat the server holds for the
        // actor (`held_seats`: main.rs's forced-greet pass writes that hold into the ledger itself, `set_authority("furn", npc, seat)`,
        // and main.rs `tick_story_actors` reads the fact back). Before, a replay's puppets never had the seats the server held for
        // them, so no replay could show a held puppet in (or out of) its furniture as the games were told
        // (r651) and the regions' own seat facts (`furn_ledger`: the inn's sim and the interior regions write the live ledger's `furn`
        // too, and a fact they wrote stays there once the story takes the actor): the latest write, as the live ledger has it
        let (seats, held, led) = (&self.seats, &self.held_seats, &self.furn_ledger);
        let furn_of = |f: u32| seats.get(&f).copied().filter(|&x| x != 0).or_else(|| led.get(&f).copied()).or_else(|| held.get(&f).copied()).unwrap_or(0);
        let owned = &self.owned;
        let reported = |f: u32| owned.get(&f).copied();
        let w = crate::storyactors::World { party: &party, taken: &taken, reported: &reported, alias_walks: &walks, nav: self.story.navmesh(), furn_of: &furn_of, runs: &runs };
        self.actors.set_handed(region.map(crate::simhost::handed_forms).unwrap_or_default());
        self.actors.set_seated(&self.held_seats); // (r840, SK_SEAT_HOLDS_BODY)
        let no_region: BTreeSet<u32> = scene_held.iter().copied().chain(region.iter().flat_map(|r| r.gave_up_walkers())).collect(); // (r1101, main.rs the same)
        self.actors.set_scene_held(&no_region); // (r850, SK_SCENE_HOLDS_BODY)
        // (r742, main.rs `tick_story_actors`; SK_HELD_DRAGON_STANDS productionized by r760) a raised dragon the story turned on the players
        // stays held
        if let Some(f) = fights {
            let st = &self.story;
            self.actors.raised_held = self.actors.raised.iter().copied().filter(|&r| f.held_foe_flyer(r, &st.live_of_ref(r))).collect();
        }
        let _w_up = sk_sim::worklog::span("story actors update", String::new);
        let mut lines = self.actors.update(&self.story, &w, t);
        lines.extend(self.story.hear_walks(&self.actors.walk_lag)); // (r1158, main.rs the same)
        self.story.hear_walk_bodies(self.actors.walk_bodies()); // (r1190, main.rs the same)
        drop(_w_up);
        // (r1032, main.rs `settle_seat_marks`)
        let (given, marks) = self.story.settle_seats(&self.actors.seat_wants, &self.actors.seat_off);
        for (n, f, m) in given {
            if m.is_some() && self.story.seats.unheard.contains(&n) {
                self.furniture_hears(n, f, SeatBy::Held, None, t);
            }
        }
        let lines: Vec<String> = lines.into_iter().chain(marks).collect();
        for l in lines {
            self.report.actors_log.push(format!("{t:7.1} {l}"));
        }
        for &f in &self.track {
            if let Some((s, p)) = self.actors.pose_of(f) {
                self.report.tracks.entry(f).or_default().push((t, s, p));
            }
        }
        // (mq-run round 273, `SK_INTERIOR_REGIONS=1`) the party's interior regions, and each alias actor near the party handed to one by
        // capability (interiors.rs `drive`): a story hold wins (a puppet, a scene's cast, a seat the server holds); else the region takes
        // it when it runs its procedure; else a game's engine, said why
        if crate::interiors::interior_regions_on() && self.ticks % 5 == 0 {
            let _w = sk_sim::worklog::span("interiors", String::new);
            self.tick_interiors(&party, t);
        }
        let _w_census = sk_sim::worklog::span("census", String::new);
        // the census (once a second): every running quest's alias actor near the party that no server driver holds
        let ints = self.interiors.as_ref();
        let inn = self.region.as_ref();
        let fought = self.fights.as_ref();
        let ride = self.ride.as_ref();
        // (build 461's proof) and the server's flights: with SK_FLYER_OWNS_BODY (r989) no region holds a body the server flies, and the
        // census then counted a flown dragon passing near the party as a game's for that second (Alduin 00032DB7 over Helgen's exit on
        // leg 00, MQ206's two dragons on leg 11). The flight streams its pose to every game (main.rs `flown_poses`): the server's.
        let (flyers, held_flight, aloft) = (self.flyers.as_ref(), &self.held_flight, &self.aloft);
        let taken = |f: u32| inn.is_some_and(|r| r.driven(f)) || ints.is_some_and(|i| i.driver(f).is_some()) || fought.is_some_and(|x| x.drives(f)) // (round 313: the fight's too)
            || ride.is_some_and(|r| r.moved().contains(&f)) // (r845) the ride streams its horses and no game's report of one counts (main.rs)
            || flyers.is_some_and(|x| crate::flyers::owns_body(x, held_flight, aloft, f));
        let st = &self.story;
        for q in st.running_quests().into_iter().filter(|_| self.ticks % 5 == 0) {
            let stage = st.stage_of(q).unwrap_or(0);
            let scoped = self.actors.scope.iter().any(|s| s.covers(q, stage));
            for (_, r) in st.alias_holders(q) {
                // (r716) a disabled one: no game's engine would run it (the live census counts only actors a game reports, and a game
                // reports only a loaded, enabled one); before, Helgen's disabled villagers 000AAF97/98/99/9B counted on leg 00b
                if st.is_dead(r) || crate::interiors::skips_disabled_alias(st.is_enabled(r)) {
                    continue;
                }
                let Some((space, pos)) = st.ref_place(r) else { continue };
                let near = party.iter().any(|&(ps, pp)| ps == space && ((pp[0] - pos[0]).powi(2) + (pp[1] - pos[1]).powi(2)).sqrt() <= crate::storyactors::NEAR);
                if !near {
                    // (r731) in a member's interior beyond NEAR, no server driver: the live census's catch-all (`Report::far_in_cell`)
                    if crate::interiors::alias_reach(&party, space, pos, !st.space_is_exterior(space)) == crate::interiors::AliasReach::InCell && !self.actors.holds(r) && !taken(r) {
                        self.report.far_in_cell.entry(r).or_insert((t, t)).1 = t;
                    }
                    continue;
                }
                // (round 260) the inventory: its package's procedure, asked again when its quest's stage moves
                if let Some(v) = self.procs.of(st, r, q, stage) {
                    self.report.procedures.insert(r, v.unwrap_or_else(|why| format!("undecided: {why}")));
                }
                if self.actors.holds(r) || taken(r) {
                    continue;
                }
                let e = self.report.game_run.entry(r).or_insert((t, t, q, stage, scoped));
                e.1 = t;
                if scoped {
                    (e.2, e.3, e.4) = (q, stage, true);
                }
            }
        }
        // (round 261) the census of class (a) by schedule (once a second): the actors whose packages place them in a party member's loaded
        // exterior grid that the schedule cannot place now
        if let (Some(key), Some(u), true) = (self.sched, self.report.unscheduled.as_mut(), self.ticks % 5 == 0) {
            // (round 267) the per-process schedule (built at `new`; the fallback build never runs)
            crate::schedule::Schedules::with_cached(key, || crate::schedule::Schedules::build("", "", None), |s| {
                let stages: BTreeMap<u32, u16> = st.running_quests().into_iter().filter_map(|q| st.stage_of(q).map(|x| (q, x))).collect();
                let hour = self.region.as_ref().map_or(10.0 + t as f32 * 20.0 / 3600.0, |r| r.game_hour());
                // (r618) the story's facts for each actor's conditions (its script variables, globals, actor values) and the stages done
                let done = st.stages_done();
                let completed = Some(st.completed_quests()); // (r875, SK_FACTS_QUEST_COMPLETED)
                // (r621) and the actors a player has talked to (the replay's conversation lines' speakers: `line`)
                let talked = crate::talk::talked_fact_on().then(|| st.talked());
                for &(space, pos) in &party {
                    let c = sk_sim::cellbank::CellKey::at(space, pos);
                    for (k, fs) in s.by_cell.range(sk_sim::cellbank::CellKey { world: space, x: c.x - 2, y: i32::MIN }..=sk_sim::cellbank::CellKey { world: space, x: c.x + 2, y: i32::MAX }) {
                        if (k.y - c.y).abs() > 2 {
                            continue;
                        }
                        for &f in fs {
                            if u.contains_key(&f) || st.is_dead(f) {
                                continue;
                            }
                            let facts = sk_sim::worlddata::StoryFacts { vm_vars: st.vm_vars(&s.wants_of(f)), stages_done: done.clone(), talked: talked.clone(), completed: completed.clone() };
                            if let Err(why) = s.spot_with(f, &stages, Some(&facts), hour) {
                                u.insert(f, (t, why));
                            }
                        }
                    }
                }
            });
        }
        // the puppets cross the story's trigger volumes as any body the server moves (main.rs: the ride's)
        let mut bodies = self.actors.bodies();
        // (main.rs `tick_npc_triggers`: the NPCs the inn's sim drives, where it has them: MQ106IntroScene's Delphine into 000B3A3F)
        if let Some(r) = self.region.as_ref() {
            let cell = r.cell;
            bodies.extend(r.driven_positions().into_iter().filter(|(f, _)| !bodies.iter().any(|b| b.0 == *f)).map(|(f, p)| (f, cell, p)).collect::<Vec<_>>());
        }
        // (round 166, main.rs) the foes the server's fights move, where the fight has them (MQ104's Mirmulnir into 000ABD26: 70)
        if let Some(f) = self.fights.as_ref() {
            let fought: Vec<(u32, u32, [f32; 3])> = f.puppets().into_iter().filter_map(|x| f.pos_of(x).map(|(s, p)| (x, s, p))).collect();
            bodies.extend(fought.into_iter().filter(|b| !bodies.iter().any(|x| x.0 == b.0)).collect::<Vec<_>>());
        }
        // (round 98) the story dragons the server flies (flyers.rs `Aloft`): Odahviing into the trap's mouth 00048BB4 (MQ301 180)
        let flown = crate::flyers::Aloft::bodies(&self.story);
        bodies.extend(flown.into_iter().filter(|b| !bodies.iter().any(|x| x.0 == b.0)).collect::<Vec<_>>());
        let mut crossings = Vec::new();
        let st = &self.story;
        for &(f, space, p) in &bodies {
            // (r768, SK_TRIG_LOADED_ONLY) only in a cell a player's game has loaded: the engine has no trigger and no actor body elsewhere
            let (c, line) = self.trig.npc_pose_loaded(f, space, p, st.model().trig_tests_body(space, p), |v| st.ref_enabled(v));
            if let Some(l) = line {
                self.log.push(format!("{t:7.1} {l}"));
            }
            crossings.extend(c.into_iter().map(|c| (f, c)));
        }
        for (who, c) in crossings {
            self.report.npc_crossings.push((t, c.volume, who, c.enter));
            let out = self.story.trigger_by(c.volume, who, c.enter, c.count, t);
            self.outcome(out, &format!("trigger {:08X} {} by the story actor {who:08X}", c.volume, if c.enter { "entered" } else { "left" }));
        }
    }

    /// A stage set now pulls its lever (main.rs `pull_levers`): what it drives is open (or shut) on the server, and the story's
    /// scripts read that as the reference's isOpen (story.rs `set_two_state`).
    fn pull_levers(&mut self, quest: u32, stage: u16) {
        for e in self.acts.of(quest, stage).to_vec() {
            if self.story.set_two_state(e.subject, e.value != 0) {
                self.log.push(format!("{:7.1} {:08X} isOpen {} (stage {quest:08X} {stage} pulls {:08X})", self.t, e.subject, e.value, e.lever));
            }
        }
    }

    /// The leg's start saves' quests (a directory of the seed's `*.ess`, as main.rs's `--seed-saves`), after the ledger's restore in
    /// `new` (`seed`: the same ledger history, which wins). Returns the log lines.
    pub fn seed_saves(&mut self, dir: &Path, seed: &[(u32, u16)]) -> Vec<String> {
        let (quests, mut log) = crate::savefile::quests_from_dir(dir);
        let n = self.story.seed_quests(&quests, seed);
        log.push(format!("seed: the story has {n} quests as the saves have them"));
        let gaps = self.story.seed_ledger_gaps(&quests, seed);
        log.push(format!("seed: {} stages the saves have done and the ledger lacks, below its current stage: done [{}]", gaps.len(),
            gaps.iter().map(|&(q, s)| format!("{q:08X} {s}")).collect::<Vec<_>>().join(", ")));
        let stops = self.story.seed_ledger_stops(&quests, seed);
        log.push(format!("seed: {} quests the saves have stopped and the ledger left running: stopped [{}]", stops.len(),
            stops.iter().map(|q| format!("{q:08X}")).collect::<Vec<_>>().join(", ")));
        // (round 223) the saves' location keyword data, as main.rs's seeded start takes it (SK_SEED_LOCATION_DATA)
        if crate::savefile::seed_location_data_on() {
            let (data, l) = crate::savefile::location_data_from_dir(dir);
            log.extend(l);
            log.push(format!("seed: {} location keyword values from the saves", self.story.seed_location_data(&data)));
        }
        // (round 226) the saves' globals, quest script variables and player factions, as main.rs's seeded start takes them
        log.extend(self.story.seed_campaign_state(dir));
        log
    }

    /// A story StartCombat on the player whose target is a quest's created actor is the server's fight (main.rs `story_foe`): here its
    /// foe dies after the stand-in time (`foe_deaths`), once per actor.
    fn note_story_foes(&mut self, out: &crate::story::Outcome, why: &str) {
        let foes: Vec<u32> = out
            .calls
            .iter()
            .filter(|c| c.native.eq_ignore_ascii_case("Actor.StartCombat") && c.target >= 0xFD00_0000 && matches!(c.args.first(), Some(crate::net::CmdArg::Form(PLAYER_REF, _))))
            .map(|c| c.target)
            .collect();
        self.note_story_foe_refs(&foes, why);
    }

    /// `note_story_foes`' rule on the actors themselves (the restore's `Story::restored_foes` too).
    fn note_story_foe_refs(&mut self, foes: &[u32], why: &str) {
        if std::env::var("SK_LEG_NO_FOES").is_ok() {
            return;
        }
        let secs = std::env::var("SK_LEG_FOE_SECS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(FOE_FIGHT_SECS);
        let mut k = 0.0;
        for &r in foes {
            let Some((quest, alias, base)) = self.story.model().created_actor(r) else { continue };
            if !self.foes_seen.insert(r) {
                continue;
            }
            k += 1.0;
            let at = self.t + secs * k;
            self.log.push(format!("{:7.1} story: {r:08X} ({quest:08X} alias {alias}, base {base:08X}) is the server's fight ({why}): it dies at {at:.1} (the replay's stand-in)", self.t));
            self.foe_deaths.push((at, r));
        }
    }

    /// A script's paired kill move (main.rs `story_outcome_run`): its target's death is owed (killmoves.rs).
    fn note_kill_moves(&mut self, out: &crate::story::Outcome) {
        if std::env::var("SK_LEG_NO_KILL_MOVES").is_ok() {
            return;
        }
        for c in out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("Actor.PlayIdleWithTarget") && c.alias < 0) {
            let (Some(crate::net::CmdArg::Form(idle, _)), Some(crate::net::CmdArg::Form(target, _))) = (c.args.first(), c.args.get(1)) else { continue };
            let event = sk_sim::idles::Idles::installed().idles.get(idle).map(|i| i.event.clone()).unwrap_or_default();
            if self.kill_moves.note(c.target, *idle, *target, &event, self.t) {
                self.log.push(format!("{:7.1} killmove: {:08X} plays {idle:08X} ({event}) on {target:08X}", self.t, c.target));
            }
        }
        // (round 242, 251, main.rs: an actor's own idle: its clip's graph events at their times, KillActor its death)
        if crate::killmoves::idle_kills_on() {
            let all = crate::killmoves::clip_events_on();
            for c in out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("Actor.PlayIdle") && c.alias < 0) {
                let Some(crate::net::CmdArg::Form(idle, _)) = c.args.first() else { continue };
                if let Some(g) = self.kill_moves.note_idle(c.target, *idle, self.t, all) {
                    let at: Vec<String> = g.at.iter().map(|(t, e)| format!("{e} {t:.3}")).collect();
                    self.log.push(format!("{:7.1} killmove: {:08X} plays {idle:08X} ({}): its clip sends {} s", self.t, c.target, g.event, at.join(", ")));
                }
            }
        }
    }

    /// The kill moves whose time has come: the target dies on the server (main.rs `tick_kill_moves`: the `death` fact, `Story::died`).
    fn kill_moves_due(&mut self) {
        let now = self.t;
        let story = &self.story;
        let due = self.kill_moves.due(now, |r| story.is_dead(r));
        // (round 466) a seated actor's clip events reach its furniture's graph (killmoves.rs `due_events_seated`; main.rs's rule)
        let (furn, held) = (crate::killmoves::furn_graph_events_on(), &self.held_seats);
        let seat = |r: u32| if furn { held.get(&r).map(|&f| (f, story.base_of(f))) } else { None };
        let events = self.kill_moves.due_events_seated(now, |r| story.is_dead(r) || !story.is_enabled(r), seat);
        for (actor, name) in events {
            let out = self.story.anim_event(actor, &name, now);
            self.outcome(out, &format!("{actor:08X}'s clip sent {name}"));
        }
        for k in due {
            let out = self.story.died(k.target, false, now);
            self.outcome(out, &format!("{:08X} died (a kill move by {:08X})", k.target, k.killer));
        }
    }

    /// The running scenes' landing attacks (blows.rs): a target left one blow from death dies on the server (main.rs
    /// `tick_scene_blows`: the `death` fact, `Story::died`).
    fn scene_blows_due(&mut self) {
        if std::env::var("SK_LEG_NO_SCENE_BLOWS").is_ok() {
            return;
        }
        let Some(pk) = self.packages.as_deref() else { return };
        let rows = self.story.scene_attack_rows();
        if rows.is_empty() && self.blows.running() == 0 {
            return;
        }
        let now = self.t;
        let story = &self.story;
        // (mq-run round 227) a repeat-firing archer's shots (blows.rs `Shots::of`; the replay's party is level 1)
        let cat = crate::blows::loadout();
        let aim = |a: u32, r: u32| cat.and_then(|c| crate::blows::Shots::of(c, (a, story.base_of(a)), (r, story.base_of(r)), 1, None));
        for b in self.blows.look(pk, &rows, |q, a| story.start_fill(q, a), aim, now) {
            self.log.push(format!("{:7.1} blows: {:08X} attacks {:08X} ({:08X}, always hits): the blow lands at {:.1}; shots {:?}", now, b.attacker, b.target, b.package, b.due, b.shots));
        }
        let story = &self.story;
        let due = self.blows.due(now, |r, repeat| story.one_blow_kills(r) || (repeat && story.repeat_kills(r)), |r| story.model().scripted_av(r, "health"));
        for b in due {
            let out = self.story.died(b.target, false, now);
            self.outcome(out, &format!("{:08X} died (the blow of {:08X}'s {:08X})", b.target, b.attacker, b.package));
        }
    }

    /// (r476) Whether the server's story fight has `r` (a StartCombat's foe or one its detection started: `note_story_foe_refs`), and
    /// when the replay's stand-in fight kills it (None: dead already or not the server's).
    pub fn story_foe(&self, r: u32) -> (bool, Option<f64>) {
        (self.foes_seen.contains(&r), self.foe_deaths.iter().find(|d| d.1 == r).map(|d| d.0))
    }

    /// (r476, createdfoes.rs; main.rs `tick_created_foes`) A quest's created actor that is a foe of the players on sight starts its fight
    /// on the server's detection of a player: its scripts hear OnCombatStateChanged(player, 1) (`Story::combat_changed`), and it dies
    /// after the replay's stand-in fight time (`note_story_foe_refs`: `foe_deaths`, its OnDeath on the server). Once per actor.
    fn created_foes_due(&mut self) {
        if !self.created_foes || std::env::var("SK_LEG_NO_FOES").is_ok() {
            return;
        }
        let standing: Vec<crate::createdfoes::Standing> = self.story.created_standing().into_iter().filter(|s| !self.foes_seen.contains(&s.r)).collect();
        if standing.is_empty() {
            return;
        }
        let players: Vec<(u16, u32, [f32; 3])> = self.poses.iter().filter_map(|(&who, &p)| self.spaces.get(&who).map(|&sp| (who as u16, sp, p))).collect();
        if players.is_empty() {
            return;
        }
        let m = self.story.model();
        let stands = |f: u32| crate::createdfoes::stands(m, f);
        let sight = &mut self.foe_sight;
        let seen = match self.fights.as_ref() {
            Some(f) => crate::createdfoes::seen(&standing, &players, |b, l| f.hostile_with(b, l), |s, p| sight.sees(f.bank(), s, p, &stands)),
            None => {
                let d = self.foe_data.get_or_insert_with(|| crate::fights::Data::installed(None));
                let d = &*d;
                crate::createdfoes::seen(&standing, &players, |b, l| d.hostile_live(b, l), |s, p| sight.sees(d.bank.as_deref(), s, p, &stands))
            }
        };
        let t = self.t;
        for s in seen {
            self.log.push(format!("{t:7.1} {}", crate::createdfoes::line(&s)));
            let out = self.story.combat_changed(s.foe.r, true, t);
            self.outcome(out, &format!("{:08X} in combat (the server's detection)", s.foe.r));
            self.note_story_foe_refs(&[s.foe.r], "the server's detection");
        }
    }

    /// (r613) The placed leveled actors of `cell` rolled at the party `level` with the campaign `seed` (leveledpick.rs `roll`, the rule
    /// main.rs runs when a game attaches the cell: `tick_leveled` / the attach's `due_in_cell`) and handed to the fights as their picks
    /// (main.rs `picked_to_fights`). The replay rolls none by itself (its legs keep their counts); a test that needs the picks calls
    /// this. Returns (reference, pick) in reference order.
    pub fn roll_leveled_in(&mut self, world_txt: &str, cell: u32, level: u32, seed: u64) -> Vec<(u32, u32)> {
        let Some(f) = self.fights.as_mut() else { return Vec::new() };
        let Some(cat) = f.loadout() else { return Vec::new() };
        let placed = crate::leveledpick::placed_from_world(world_txt, |b| cat.leveled_template(b));
        let mut out = Vec::new();
        for (r, p) in placed.iter().filter(|(_, p)| p.cell == cell) {
            if let Some(pick) = crate::leveledpick::roll(cat, p, *r, level, seed) {
                f.picked.insert(*r, pick);
                out.push((*r, pick));
            }
        }
        out
    }

    /// (r609, serverfoes.rs; main.rs `tick_server_foes`) An NPC the server runs (an interior region's actor, a story puppet) that attacks
    /// the players on sight starts its fight on the server's detection of a player: with the replay's fights on, the server's fight
    /// (`Fights::start`, its OnCombatStateChanged through `fight_outs`); without them, its scripts hear OnCombatStateChanged(player, 1)
    /// (`Story::combat_changed`) and its death stays the driver's (a kill row). Once per actor.
    fn server_foes_due(&mut self) {
        if !self.server_foes || std::env::var("SK_LEG_NO_FOES").is_ok() {
            return;
        }
        let players: Vec<(u16, u32, [f32; 3])> = self.poses.iter().filter_map(|(&who, &p)| self.spaces.get(&who).map(|&sp| (who as u16, sp, p))).collect();
        if players.is_empty() {
            return;
        }
        let mut actors: Vec<(u32, u32, [f32; 3])> = self.interiors.as_ref().map(|i| i.positions()).unwrap_or_default();
        let bodies = self.actors.foe_bodies(); // (build 420, as main.rs: not a flyer the server flies now)
        actors.extend(bodies.iter().copied());
        // (r613) the placed NPCs of the party's interiors no region drives (serverfoes.rs `residents_of`, as main.rs)
        if let Some(i) = self.interiors.as_ref() {
            let cells: Vec<u32> = players.iter().map(|p| p.1).filter(|&c| !self.story.space_is_exterior(c)).collect();
            actors.extend(crate::serverfoes::residents_of(&self.story, i, &cells));
        }
        let fights = self.fights.as_ref();
        let seen_before = &self.server_foes_seen;
        let skip = |f: u32| seen_before.contains(&f) || fights.is_some_and(|x| x.drives(f));
        let standing = crate::serverfoes::standing(&self.story, &actors, &skip);
        if standing.is_empty() {
            return;
        }
        let m = self.story.model();
        let stands = |f: u32| crate::createdfoes::stands(m, f);
        let sight = &mut self.foe_sight;
        let t = self.t;
        // (r1004, SK_AGGRO_RADIUS) as main.rs `tick_server_foes`
        let radii_on = crate::serverfoes::aggro_radius_on();
        let warn_out = crate::serverfoes::aggro_warn_out_on();
        let ints = self.interiors.as_ref();
        let package = |f: u32| ints.and_then(|i| i.package_flags_now(f));
        let seen = match self.fights.as_ref() {
            Some(f) => {
                let (standing, rest): (Vec<_>, Vec<_>) = standing.into_iter().partition(|s| if radii_on { f.starts_on_sight_of(s.r, s.base, &s.live) } else { f.attacks_on_sight_known_of(s.r, s.base, &s.live) });
                let watchers: Vec<_> = rest.into_iter().filter(|_| radii_on).filter_map(|s| f.aggro_radii_of(s.r, s.base, &s.live).map(|ai| (s, ai))).collect();
                let mut seen = crate::createdfoes::seen(&standing, &players, |_, _| true, |s, p| sight.sees(f.bank(), s, p, &stands));
                seen.extend(self.aggro.step(&watchers, &players, t, f.warning_interval(), warn_out, package, |s, p| sight.sees(f.bank(), s, p, &stands)));
                seen
            }
            None => {
                let d = self.foe_data.get_or_insert_with(|| crate::fights::Data::installed(None));
                let d = &*d;
                let (standing, rest): (Vec<_>, Vec<_>) = standing.into_iter().partition(|s| if radii_on { d.starts_on_sight(s.base, None, &s.live) } else { d.attacks_on_sight_known(s.base, &s.live) });
                let watchers: Vec<_> = rest.into_iter().filter(|_| radii_on).filter_map(|s| d.aggro_radii(s.base, None, &s.live).map(|ai| (s, ai))).collect();
                let mut seen = crate::createdfoes::seen(&standing, &players, |_, _| true, |s, p| sight.sees(d.bank.as_deref(), s, p, &stands));
                seen.extend(self.aggro.step(&watchers, &players, t, 5.0, warn_out, package, |s, p| sight.sees(d.bank.as_deref(), s, p, &stands)));
                seen
            }
        };
        for s in seen {
            let r = s.foe.r;
            let driver = if self.interiors.as_ref().is_some_and(|i| i.driver(r).is_some()) { "an interior region's" } else if bodies.iter().any(|b| b.0 == r) { "the story's puppet" } else { "a resident no region drives" };
            self.log.push(format!("{t:7.1} {}", crate::serverfoes::line(&s, driver)));
            self.server_foes_seen.insert(r);
            if let Some(i) = self.interiors.as_mut() {
                i.take(r);
            }
            match self.fights.as_mut() {
                Some(f) => {
                    let outs = f.start(r, s.foe.base, Some((s.foe.space, s.foe.pos)), Some(s.player), t, &format!("the server's detection of #{} (serverfoes.rs)", s.player));
                    self.fight_outs(outs);
                }
                None => {
                    let out = self.story.combat_changed(r, true, t);
                    self.outcome(out, &format!("{r:08X} in combat (the server's detection)"));
                }
            }
        }
    }

    /// (r1027, SK_FIGHT_JOINS; main.rs `tick_fight_joins`) The placed characters the server runs that join one of its fights, with the
    /// replay's fights on. A created one does not here: the replay gives those no body (`story_foe`).
    fn fight_joins_due(&mut self) {
        let t = self.t;
        let Some(f) = self.fights.as_ref().filter(|f| f.joins_on && t - self.joins_at >= crate::fightjoins::EVERY) else { return };
        self.joins_at = t;
        let mut actors: Vec<(u32, u32, [f32; 3])> = self.interiors.as_ref().map(|i| i.positions()).unwrap_or_default();
        actors.extend(self.actors.foe_bodies());
        if let Some(i) = self.interiors.as_ref() {
            let cells: Vec<u32> = f.player_poses().iter().map(|p| p.1).filter(|&c| !self.story.space_is_exterior(c)).collect();
            actors.extend(crate::serverfoes::residents_of(&self.story, i, &cells));
        }
        let calm = f.joined_calm();
        actors.retain(|a| !calm.iter().any(|c| c.0 == a.0));
        actors.extend(calm);
        let busy = crate::fightjoins::busy(&self.story, &self.actors.restrained);
        let cands = crate::serverfoes::standing(&self.story, &actors, &|r| busy.contains(&r) || !f.may_join(r));
        let (st, sight) = (&self.story, &mut self.foe_sight);
        let stands = |r: u32| crate::createdfoes::stands(st.model(), r);
        let joins = crate::fightjoins::joins(f, &cands, &|r| st.live_of_ref(r), &|_, _| false, |s, p| sight.sees(f.bank(), s, p, &stands));
        for j in joins {
            let r = j.who.r;
            self.log.push(format!("{t:7.1} fights: {r:08X} joins the server's fight ({}): {:?}", j.why, j.side));
            if let Some(i) = self.interiors.as_mut() {
                i.take(r);
            }
            let mortal = !self.story.keeps_alive(r);
            let outs = self.fights.as_mut().map(|f| f.join(r, j.who.base, (j.who.space, j.who.pos), &j.side, mortal, t, &j.why)).unwrap_or_default();
            self.fight_outs(outs);
        }
    }

    /// The story fights' foes whose stand-in time is over die on the server (main.rs `send_fights`: `Story::died`, by a player).
    fn foe_deaths_due(&mut self) {
        let now = self.t;
        let (due, rest): (Vec<_>, Vec<_>) = self.foe_deaths.drain(..).partition(|d| d.0 <= now);
        self.foe_deaths = rest;
        for (_, r) in due {
            let out = self.story.died(r, true, now);
            self.outcome(out, &format!("{r:08X} died (the server's story fight)"));
        }
    }

    fn space_of_cell(&self, cell: u32) -> u32 {
        match self.story.model().world.cells.get(&cell) {
            Some(c) if !(c.interior || c.world == 0) => c.world,
            Some(_) => cell,
            None => cell,
        }
    }

    fn outcome(&mut self, mut out: crate::story::Outcome, why: &str) {
        let _w = sk_sim::worklog::span("story outcome", String::new);
        self.story.play_scenes(&mut out);
        // (r779, main.rs `story_outcome_run`'s `player_locks.note`) the party's story locks, a fact the games are told again on a join
        for c in &out.calls {
            if self.player_locks.note(true, &c.native, c.target, &c.args, None) {
                let s = &self.player_locks.party;
                self.log.push(format!("{:7.1} player locks: {} (the party): restrained {:?}, controls off {:?} ({why})", self.t, c.native, s.restrained(), s.controls_off()));
            }
        }
        // (round 352, main.rs `story_outcome`) a script's SetVoiceRecoveryTime on the player is the server's voice's too
        if let Some(secs) = crate::voice::recovery_set(&out.calls) {
            let cut = self.voice.set_recovery(secs, self.t);
            self.log.push(format!("{:7.1} the story set the player's voice recovery to {secs:.1} s: {cut} voice(s) freed", self.t));
        }
        // (round 237, main.rs `act2_flips`) the server's own activations' two-state children: the story has them already
        for (subject, open, parent) in self.story.take_act2_flips() {
            if self.story.model().act2_vm_driven.contains(&subject) {
                // (round 324, SK_ACT2_VM_OWNS) a script's own Activate flipped it on the server's VM
                self.log.push(format!("{:7.1} {subject:08X} isOpen {} (a script's Activate by {parent:08X}: the server's VM)", self.t, open as i32));
                continue;
            }
            self.log.push(format!("{:7.1} {subject:08X} isOpen {} (the server's activation of its activate parent {parent:08X})", self.t, open as i32));
        }
        self.summon_phantoms(&out);
        // (round 182, SK_LEG_ERRORS=1: the story's script errors, logged; a reading aid)
        if std::env::var("SK_LEG_ERRORS").is_ok() {
            for e in &out.errors {
                self.log.push(format!("{:7.1} vm error {e} ({why})", self.t));
            }
        }
        // (r633, main.rs `reward_grants`) what the story gives "the player" (a word, a shout, an item ...): a grant of the campaign
        // ledger, every member's (grants.rs `story_grant` on the calls routed to every game), logged so a test reads it
        for c in out.calls.iter().filter(|c| matches!(c.route, crate::story::Route::Everyone)) {
            if let Some((kind, args)) = crate::grants::story_grant(&c.native, c.target, &c.args) {
                self.log.push(format!("{:7.1} story grant {kind} {args} (every member; {why})", self.t));
            }
        }
        // (SK_LEG_CALLS=<hex form>: the story's engine calls on that reference, logged; a reading aid)
        if let Some(f) = std::env::var("SK_LEG_CALLS").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()) {
            for c in out.calls.iter().filter(|c| c.target == f) {
                self.log.push(format!("{:7.1} call {} on {f:08X} {:?} ({why})", self.t, c.native, c.args));
            }
        }
        // (round 114: a word of power the story teaches or unlocks, as every game is told it: main.rs story_outcome sends the call)
        for c in out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("Game.TeachWord") || c.native.eq_ignore_ascii_case("Game.UnlockWord")) {
            let w = match c.args.first() {
                Some(crate::net::CmdArg::Form(f, _)) => *f,
                _ => 0,
            };
            self.log.push(format!("{:7.1} word call {} {w:08X} to {:?} ({why})", self.t, c.native, c.route));
        }
        // (round 128: a script's move or mount of "the player", as each game is told it (story.rs `personalize`: every party slot its
        // own); a test reads whether the whole party went, not only the host)
        for c in out.calls.iter().filter(|c| {
            let n = c.native.to_ascii_lowercase();
            let player = c.target == crate::papyrus::model::PLAYER_REF || c.target == 0;
            player && matches!(n.as_str(), "objectreference.moveto" | "game.playermovetofacing" | "game.playerdelayedmoveto" | "game.playerattachtoactor")
        }) {
            self.log.push(format!("{:7.1} player call {} {:?} to {:?} ({why})", self.t, c.native, c.args, c.route));
        }
        // (round 131: the story's AddItem / RemoveItem on the player, which main.rs `story_quest_items` turns into the party's quest items:
        // `item call <native> <form hex8>`)
        for c in out.calls.iter().filter(|c| c.target == crate::papyrus::model::PLAYER_REF && matches!(c.native.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str(), "additem" | "removeitem")) {
            if let Some(crate::net::CmdArg::Form(f, _)) = c.args.first() {
                self.log.push(format!("{:7.1} item call {} {f:08X} to {:?} ({why})", self.t, c.native, c.route));
            }
        }
        self.note_story_foes(&out, why);
        self.outcome_fights(&out);
        // (round 154) the story's Lock / SetOpen on a reference: the ledger's fact main.rs's sim doors follow
        if let Some(f) = self.door_facts.as_mut() {
            for c in out.calls.iter().filter(|c| c.target != 0 && c.alias < 0) {
                let m = c.native.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
                let on = !matches!(c.args.first(), Some(crate::net::CmdArg::Bool(false)));
                match m.as_str() {
                    "lock" => f.entry(c.target).or_default().1 = Some(on),
                    "setopen" => f.entry(c.target).or_default().0 = Some(on),
                    _ => {}
                }
            }
        }
        self.note_kill_moves(&out);
        // (round 82: a story restraint makes the actor the server's while it stands, main.rs story_outcome)
        for c in &out.calls {
            if let Some(l) = self.actors.note_call(&c.native, c.target, &c.args, self.t) {
                self.report.actors_log.push(format!("{:7.1} {l}", self.t));
            }
        }
        // (the story seats a rider on one of the ride's carts: it keeps that seat on the server's cart, main.rs story_outcome)
        if let Some(r) = self.ride.as_mut() {
            for c in out.calls.iter().filter(|c| c.native.eq_ignore_ascii_case("Actor.SetVehicle")) {
                if let Some(crate::net::CmdArg::Form(v, _)) = c.args.first() {
                    r.seat(c.target, *v);
                }
            }
        }
        for e in &out.events {
            if let Some(rest) = e.strip_prefix("stage ") {
                self.log.push(format!("{:7.1} stage {rest} ({why})", self.t));
            } else if e.starts_with("load ") || e.starts_with("anim ") || e.starts_with("enable ") || e.starts_with("disable ") {
                // (mq-run round 157) the model's enables, the OnLoads it sent (SK_ENABLE_LOADS) and the graph ends (SK_GRAPH_END)
                self.log.push(format!("{:7.1} {e} ({why})", self.t));
            } else if e.starts_with("start ") || e.starts_with("stop ") {
                // (a quest started or stopped: once per quest and kind, a loop would flood the log)
                if self.seen.insert(e.clone()) {
                    self.log.push(format!("{:7.1} {e} ({why})", self.t));
                }
            }
        }
        for &(q, s) in &out.stages {
            self.report.set.push((self.t, q, s));
            self.pull_levers(q, s);
        }
        self.rearm_new_game();
    }

    fn pose(&mut self, who: u32, pos: [f32; 3]) {
        self.poses.insert(who, pos);
        let Some(&space) = self.spaces.get(&who) else { return };
        if let Some(f) = self.fights.as_mut() {
            f.pose(who as u16, space, pos); // (main.rs: each player's pose to the fights)
        }
        // location events (main.rs location_of_player)
        let key = (space, (pos[0] / 4096.0).floor() as i32, (pos[1] / 4096.0).floor() as i32);
        let (old_key, old) = self.loc.get(&who).copied().unwrap_or((None, 0));
        if old_key != Some(key) {
            self.story.player_place(space, pos); // (main.rs location_of_player: the story's player's cell)
            let new = self.story.location_at(space, pos);
            self.loc.insert(who, (Some(key), new));
            if old_key.is_none() {
                self.story.first_place(new);
            } else if new != old {
                let _w = sk_sim::worklog::span("location change", || format!("{old:08X} -> {new:08X}"));
                let out = self.story.location_change(old, new, self.t);
                self.outcome(out, &format!("location {old:08X} -> {new:08X}"));
            }
        }
        // cell loads (main.rs cells_of_player)
        let interior = self.story.is_interior(space);
        for (s, grid) in self.cells.update(who, space, pos, interior) {
            let _w = sk_sim::worklog::span("cell loaded", || format!("{s:08X} {grid:?}"));
            let heard = self.cells.heard((s, grid), self.t, true);
            let out = self.story.cell_loaded(s, grid, heard, self.t);
            self.outcome(out, &format!("cell {s:08X} {grid:?} loaded"));
        }
        for (s, grid) in self.cells.take_unloaded() {
            let _w = sk_sim::worklog::span("cell unloaded", || format!("{s:08X} {grid:?}"));
            let out = self.story.cell_unloaded(s, grid, self.t);
            self.outcome(out, &format!("cell {s:08X} {grid:?} unloaded"));
        }
        // trigger volumes (main.rs triggers_of_player)
        let _w = sk_sim::worklog::span("triggers", String::new);
        let st = &self.story;
        let crossings = self.trig.pose(who, space, pos, |f| st.ref_enabled(f));
        for c in crossings {
            let out = self.story.trigger_by(c.volume, PLAYER_REF, c.enter, c.count, self.t);
            self.outcome(out, &format!("trigger {:08X} {}", c.volume, if c.enter { "entered" } else { "left" }));
        }
    }

    /// A player's shout (main.rs `on_voice` outside the sim): the word aimed from the player's pose at where the story has `at`, the
    /// server's voice deciding what it reaches among `voice::targets` (no game reports here: the story's alias actors), each hit's effects
    /// to the story (OnMagicEffectApply; Dragonrend's landing, story.rs `effects_applied`).
    fn shout(&mut self, who: u32, shout: u32, level: u8, at: u32) {
        let t = self.t;
        let (Some(&space), Some(&me)) = (self.spaces.get(&who), self.poses.get(&who)) else {
            self.log.push(format!("{t:7.1} voice: #{who} shout {shout:08X}: the player is nowhere yet"));
            return;
        };
        // (round 159) `at` may be a trial phantom's NetId: aimed at its chest, as the pilot aims (phantoms.rs's pitch test)
        let to = match self.phantoms.live.get(&at) {
            Some(p) => [p.pos[0], p.pos[1], p.pos[2] + 100.0],
            None => self.story.ref_place(at).map_or(me, |p| p.1),
        };
        let (dx, dy, dz) = (to[0] - me[0], to[1] - me[1], to[2] - (me[2] + sk_sim::combat::shouts::VOICE_HEIGHT));
        let (yaw, pitch) = (sk_sim::dmath::atan2(dx, dy), -sk_sim::dmath::atan2(dz, (dx * dx + dy * dy).sqrt()));
        let actors = crate::voice::targets(space, &[], &self.phantoms.actors(space), &self.story.alias_places());
        let story = &self.story;
        let enabled = |f: u32| story.ref_enabled(f);
        let payload = format!("{shout:08X} {level} {yaw:.4} {pitch:.4}");
        let shot = match self.voice.shout(who as u16, &payload, space, me, &actors, &enabled, t) {
            Ok(s) => s,
            Err(why) => {
                self.log.push(format!("{t:7.1} voice: #{who} shout {payload} REFUSED: {why}"));
                return;
            }
        };
        // (round 95; main.rs `word_cast`) the accepted word's scripted magic effects start on the server: Call Dragon -> MQCallDragon
        let fx = crate::voice::word_effects(shout, level);
        if self.shout_effects && !fx.is_empty() {
            let out = self.story.effects_start(fx, t);
            self.outcome(out, &format!("shout {shout:08X} word {}", level + 1));
        }
        let hits: Vec<String> = shot.hits.iter().map(|h| format!("{:08X}", h.target)).chain(shot.struck.iter().map(|(f, _)| format!("{f:08X} (wall)"))).collect();
        let theirs: Vec<String> = actors.iter().filter(|a| a.form == at).map(|a| format!("({:.0},{:.0},{:.0})", a.pos[0], a.pos[1], a.pos[2])).collect();
        self.log.push(format!(
            "{t:7.1} voice: #{who} shouted {shout:08X} word {} at {at:08X}: hit [{}] (from ({:.0},{:.0},{:.0}) yaw {yaw:.3} pitch {pitch:.3}; aimed at ({:.0},{:.0},{:.0}); the voice has it at [{}])",
            level + 1,
            hits.join(", "),
            me[0], me[1], me[2], to[0], to[1], to[2],
            theirs.join(" ")
        ));
        // (round 155) Whirlwind Sprint: the server moves the shouter along the aim (`dash_tick`); its self-delivered effect reaches the
        // shouter's own scripts (the player's alias: OnMagicEffectApply)
        if let Some(d) = shot.dash {
            self.dashes.insert(who, (me, d, t));
            let o = self.story.effects_applied(0x14, &[d.word.mgef], t);
            self.outcome(o, &format!("player #{who} reached by {:08X}", d.word.mgef));
        }
        // (round 187; main.rs `on_voice`) the walls the cone struck hear OnHit (the player, the word's aimed spell)
        for &(target, source) in &shot.struck {
            let o = self.story.struck(target, source, t);
            self.outcome(o, &format!("{target:08X} struck by {shout:08X} ({source:08X})"));
        }
        for h in &shot.hits {
            if self.phantoms.live.contains_key(&h.target) {
                match crate::phantoms::hit(&mut self.phantoms, &mut self.story, h.target, who as u16, &h.effects, t) {
                    Ok(x) => {
                        self.log.push(format!("{t:7.1} phantoms: #{who}'s shout reached {:08X} ({:08X}): {}", h.target, x.story_ref, if x.fell { "it falls" } else { "it stands" }));
                        self.outcome(x.outcome, &format!("phantom {:08X} reached by {shout:08X}", h.target));
                    }
                    Err(why) => self.log.push(format!("{t:7.1} phantoms: #{who}'s hit counts nothing: {why}")),
                }
                continue;
            }
            let o = self.story.effects_applied(h.target, &h.effects, t);
            self.outcome(o, &format!("{:08X} reached by {shout:08X}", h.target));
        }
    }

    /// (round 159; main.rs `summon_phantoms`) a push trial package the outcome started summons its phantom: the server's spawn.
    fn summon_phantoms(&mut self, out: &crate::story::Outcome) {
        if !self.phantoms_on {
            return;
        }
        let (fights, ids) = (&mut self.fights, &mut self.phantom_ids);
        let (made, why) = crate::phantoms::summon(&mut self.phantoms, &mut self.story, &out.events, |space, pos, pkg| match fights.as_mut() {
            Some(f) => f.spawn_passive(crate::phantoms::PHANTOM, space, pos, &format!("MQ105's package {pkg:08X} summons a phantom")).0,
            None => {
                *ids += 1;
                0xFF80_0000 | *ids
            }
        });
        let t = self.t;
        for w in why {
            self.log.push(format!("{t:7.1} {w}"));
        }
        for s in made {
            self.log.push(format!("{t:7.1} phantoms: {:08X} summons {:08X} as the server's {:08X} at ({:.0},{:.0},{:.0}) in {:08X}", s.pkg, s.story_ref, s.net, s.pos[0], s.pos[1], s.pos[2], s.space));
        }
    }

    /// (round 159) The trial's phantoms standing now: (NetId, space, position), for a driver that shouts at them as a player would.
    pub fn live_phantoms(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.phantoms.live.iter().filter(|(_, p)| !p.dead).map(|(&n, p)| (n, p.space, p.pos)).collect()
    }

    /// (round 155) Where the server has player `who` now (its last pose, or where a dash carried it).
    pub fn pose_of(&self, who: u32) -> Option<[f32; 3]> {
        self.poses.get(&who).copied()
    }

    /// (round 155) Each Whirlwind Sprint under way moves its shouter one step along the dash (the server's pose of it, so its trigger
    /// boxes, location and fights see the body where the dash has it); at the dash's end the player stands there.
    fn dash_tick(&mut self) {
        if self.dashes.is_empty() {
            return;
        }
        let t = self.t;
        let now: Vec<(u32, [f32; 3], bool)> = self.dashes.iter().map(|(&w, (from, d, t0))| (w, d.at(*from, (t - t0) as f32), t - t0 >= d.secs() as f64)).collect();
        for (who, pos, end) in now {
            self.pose(who, pos);
            if end {
                self.dashes.remove(&who);
                self.log.push(format!("{t:7.1} voice: #{who}'s Whirlwind Sprint ended at ({:.0}, {:.0}, {:.0})", pos[0], pos[1], pos[2]));
            }
        }
    }

    /// (mq-run round 137, main.rs `tick_hellos` + `flush_talk`) every 0.5 s: the story NPCs' greeting clocks against the players' poses;
    /// a story Hello said to every game, its fragments run here.
    fn tick_hellos(&mut self) {
        if self.ticks % 5 != 0 {
            return;
        }
        let Some((h, talk)) = self.hellos.as_mut() else { return };
        let players: Vec<crate::hello::Player> = self
            .poses
            .iter()
            .filter_map(|(&w, &pos)| self.spaces.get(&w).map(|&space| crate::hello::Player { conn: w as u16, pid: format!("p{w}"), space, pos, detected: None, sneaking: false }))
            .collect();
        if players.is_empty() {
            return;
        }
        let t = self.t;
        let (outs, ran) = crate::hello::pass_story(h, talk, &mut self.story, &players, (STEP * 5.0) as f32, t);
        for o in outs.iter().filter(|o| o.name == "line") {
            let w: Vec<&str> = o.payload.split_whitespace().collect();
            let hex = |i: usize| w.get(i).and_then(|x| u32::from_str_radix(x, 16).ok()).unwrap_or(0);
            self.report.hellos.push((t, hex(2), hex(4), players.len()));
            self.log.push(format!("{t:7.1} hello: {:08X} says {:08X} to every game ({} players)", hex(2), hex(4), players.len()));
        }
        for (f, o) in ran {
            self.outcome(o, &format!("hello {:08X} {}", f.info, if f.end { "end" } else { "begin" }));
        }
    }

    fn tick(&mut self) {
        let party: Vec<(u32, [f32; 3])> = self.poses.iter().filter_map(|(w, p)| self.spaces.get(w).map(|&s| (s, *p))).collect();
        let ids: Vec<u32> = self.poses.keys().filter(|w| self.spaces.contains_key(w)).copied().collect();
        self.story.set_party(party.clone());
        self.story.set_party_ids(ids); // (r669: main.rs `tick_story`)
        // (r851) the sky over the first member outdoors (main.rs `Clock::party_sky`)
        if let Some(&(sp, p)) = party.iter().find(|(s, _)| crate::weather::on() && crate::weather::data().sky(*s, 0, 0.0, &|_| None).is_some()).or(Some(&(0x3C, [0.0; 3]))) {
            let d = crate::weather::data();
            self.story.set_sky(d.sky(sp, d.region(sp, p[0], p[1]), self.story.game_days(self.t) * 24.0, &|_| None).filter(|_| crate::weather::on()));
        }
        // (r669) the scenes' party waits, as main.rs `send_party_waits` tells them
        for n in self.story.take_party_wait_notices(self.t, crate::partygate::RESEND_S) {
            self.log.push(format!("{:7.1} scene party wait: told gate {}", self.t, n.payload()));
        }
        self.ticks += 1;
        if let (Some(g), true, false) = (self.greets.as_mut(), self.ticks % 3 == 0, party.is_empty()) {
            // (main.rs places them each forced-greet pass; no owners' poses in a replay)
            let npcs = self.story.alias_actors();
            let followers = {
                let (model, _, _) = self.story.parts();
                let mut env = crate::papyrus::model::ModelEnv::new(model);
                g.followers(&mut env, &npcs, self.ticks)
            };
            let t = self.t;
            let mut escorting = self.region.as_ref().map(|r| r.not_followed()).unwrap_or_default();
            // (r757, SK_ESCORT_LEAF) and an escort a region runs: the region's place is its one place (main.rs the same)
            escorting.extend(self.interiors.as_ref().map(|i| i.escorting()).unwrap_or_default().into_iter().map(|e| e.0));
            for l in crate::forcegreet::place_followers(&mut self.story, g, &followers, &BTreeMap::new(), &party, &escorting) {
                if std::env::var("SK_LEG_FOLLOW").is_ok() {
                    self.log.push(format!("{t:7.1} {l}"));
                }
            }
        }
        let t = self.t;
        if t - self.watch_at >= 10.0 {
            if let Ok(w) = std::env::var("SK_LEG_WATCH") {
                self.watch_at = t;
                let m = self.story.model();
                for r in w.split(',').filter_map(|x| u32::from_str_radix(x.trim(), 16).ok()) {
                    self.log.push(format!(
                        "{t:7.1} watch {r:08X}: at {:?} enabled {} near {} (party {:?})",
                        m.ref_place(r).map(|(s, p)| (format!("{s:08X}"), p.map(|x| x as i32))),
                        m.is_enabled(r),
                        m.party_near(r),
                        party.iter().map(|(s, p)| (format!("{s:08X}"), p.map(|x| x as i32))).collect::<Vec<_>>()
                    ));
                }
            }
        }
        // (r661) the server's bounded slice of the recent loads (main.rs `rehear_cell_loads`, cellload.rs `due`)
        for (s, grid) in self.cells.due(t, crate::cellload::rehear_per_pass()) {
            let _w = sk_sim::worklog::span("cell heard late", || format!("{s:08X} {grid:?}"));
            let heard = self.cells.heard((s, grid), t, false);
            let out = self.story.cell_loaded(s, grid, heard, t);
            self.outcome(out, "cell heard late");
        }
        {
            let _w = sk_sim::worklog::span("ride", String::new);
            self.tick_ride();
        }
        {
            let _w = sk_sim::worklog::span("hellos", String::new);
            self.tick_hellos();
        }
        if !self.owned.is_empty() {
            // (main.rs `tick_story`: an actor the server holds as a puppet is reported by no game, round 113's scene cast among them)
            let actors = &self.actors;
            let live: Vec<(u32, u32, [f32; 3])> = self.owned.iter().filter(|(f, _)| !actors.holds(**f)).map(|(&f, &(s, p))| (f, s, p)).collect();
            // defers-to-game: legreplay::live::owner-place
            self.story.set_server_bodies(&live);
        }
        if self.ticks % 3 == 0 && std::env::var("SK_LEG_NO_SEATS").is_err() {
            let _w = sk_sim::worklog::span("seats", String::new);
            self.tick_seats();
            drop(_w);
        }
        let _w_walks = sk_sim::worklog::span("alias walks", String::new);
        if t - self.alias_walk_at >= 1.0 && std::env::var("SK_LEG_NO_ALIAS_WALKS").is_err() {
            self.alias_walk_at = t;
            if self.owners_report_aliases {
                let use_pkg = |p: u32| [crate::papyrus::model::PackageWhen::Begin, crate::papyrus::model::PackageWhen::End, crate::papyrus::model::PackageWhen::Change].into_iter().any(|w| self.story.package_has(p, w));
                let fresh: Vec<(u32, (u32, [f32; 3]))> = self.story.alias_actors().into_iter()
                    .filter(|(f, stack)| !self.actors.holds(*f) && !self.region.as_ref().is_some_and(|r| r.driven(*f)) && stack.iter().any(|&p| use_pkg(p)))
                    .filter_map(|(f, _)| self.story.ref_place(f).map(|p| (f, p)))
                    .collect();
                for (f, p) in fresh {
                    self.owned.entry(f).or_insert(p);
                }
            }
            // (r757, SK_ALIAS_COND_FORMS) the inn's region takes its later packages' condition forms from the whole world index (main.rs
            // `away_packages` the same), the interiors' once built, else the procedures' (cloned once)
            if crate::interiors::alias_cond_forms_on() && self.region.as_ref().is_some_and(|r| !r.has_cond_index()) {
                let ix = self.interiors.as_ref().and_then(|i| i.world_arc()).or_else(|| self.procs.index().map(|(w, _)| std::sync::Arc::new(w.clone())));
                if let (Some(r), Some(ix)) = (self.region.as_mut(), ix) {
                    r.set_cond_index(ix);
                }
            }
            if let Some(r) = self.region.as_mut() {
                let story = &self.story;
                r.away_facts(story, || story.running_quests().into_iter().filter_map(|q| story.stage_of(q).map(|s| (q, s))).collect()); // (r1137, main.rs the same)
                let (owned, actors) = (&self.owned, &self.actors);
                // (r467) main.rs `away_packages`: an actor a game reports is judged on its alias package from that report (its
                // Location reached -> its End on the server), as the live server judges it; the replay before fed no reports here
                if !owned.is_empty() && std::env::var("SK_LEG_NO_OWNER_PACKAGES").is_err() {
                    let _w = sk_sim::worklog::span("away packages", String::new);
                    for l in crate::simhost::away_packages(r, &self.story, |f| owned.get(&f).copied().filter(|_| !actors.holds(f))) {
                        self.log.push(format!("{t:7.1} {l}"));
                    }
                }
                // (r757, SK_ESCORT_LEAF) an escort a region runs is the region's: the alias walk leaves it (one writer)
                let escorts: BTreeSet<u32> = self.interiors.as_ref().map(|i| i.escorting().into_iter().map(|e| e.0).collect()).unwrap_or_default();
                let _w = sk_sim::worklog::span("alias walks made", String::new);
                // (bench irileth-walk-end, SK_WALK_BY_BODY) the regions' bodies of the story's walkers (main.rs the same)
                r.escort_bodies = self.interiors.as_ref().map(|i| i.escorting().into_iter().map(|e| (e.0, (e.1, e.2))).collect()).unwrap_or_default(); // (r1137)
                r.walk_bodies = self.interiors.as_ref().map(|i| i.walk_bodies(&r.walkers())).unwrap_or_default();
                let lines = crate::simhost::alias_walks(r, &mut self.story, t, |f| (owned.contains_key(&f) && !actors.holds(f)) || escorts.contains(&f));
                drop(_w);
                for l in lines {
                    self.log.push(format!("{t:7.1} {l}"));
                }
                if let Some(i) = self.interiors.as_mut() {
                    for f in r.take_let_go() {
                        i.let_go_moved(f); // (bench irileth-walk-end, main.rs the same)
                    }
                }
                let _w = sk_sim::worklog::span("alias follows", String::new);
                for l in crate::simhost::alias_follows(r, &mut self.story, |f| owned.contains_key(&f) && !actors.holds(f)) {
                    self.log.push(format!("{t:7.1} {l}"));
                }
            }
        }
        drop(_w_walks);
        if t - self.doors_at >= 1.0 {
            self.doors_at = t;
            if let (Some(r), Some(f)) = (self.region.as_mut(), self.door_facts.as_ref()) {
                let mut sim_out = Vec::new();
                let mut lines = r.follow_door_facts(|d| f.get(&d).copied().unwrap_or((None, None)), &mut sim_out);
                if std::env::var("SK_NPC_KEYS").map_or(true, |v| v != "0") {
                    let st = &self.story;
                    lines.extend(r.sync_keys(|a, k| st.holds_item(a, k)));
                }
                for l in lines {
                    self.log.push(format!("{t:7.1} {l}"));
                }
            }
        }
        let before: BTreeSet<u32> = self.story.model().scenes_playing.clone();
        let out = match self.region.as_mut() {
            Some(r) => {
                let mut sim_out = Vec::new();
                r.stages = self.story.running_quests().into_iter().filter_map(|q| self.story.stage_of(q).map(|s| (q, s))).collect();
                r.alias_packages = r.driven_npcs().into_iter().map(|f| (f, self.story.alias_packages(f))).filter(|(_, v)| !v.is_empty()).collect();
                let st = &self.story;
                r.set_completed(|| st.completed_quests()); // (r900, SK_REGION_QUEST_COMPLETED)
                r.set_vm_vars(false, |w| st.vm_vars(w), || st.stages_done());
                {
                    let _w = sk_sim::worklog::span("region advance", || format!("{:08X} (the inn's)", r.cell));
                    r.advance(t, &mut sim_out);
                }
                // (r651) the inn's sim's seat facts in the replay's ledger, as main.rs's `simhost::Out::Fact` puts them in the live one's
                if replay_region_furn_on() {
                    for o in &sim_out {
                        if let crate::simhost::Out::Fact(cls, form, v) = o {
                            if *cls == "furn" {
                                self.furn_ledger.insert(*form, *v as u32);
                            }
                        }
                    }
                }
                for (actor, pkg, when) in r.take_package_events() {
                    let o = self.story.package_event(actor, pkg, when, t);
                    self.outcome_pending(o);
                }
                let r = self.region.as_mut().unwrap();
                let _w = sk_sim::worklog::span("story tick", String::new);
                self.story.tick_with(t, Some(&mut SceneHost { region: r, out: &mut sim_out, walks: true }))
            }
            None => {
                let _w = sk_sim::worklog::span("story tick", String::new);
                self.story.tick(t)
            }
        };
        {
            let _w = sk_sim::worklog::span("story outcome", String::new);
            self.outcome(out, "tick");
        }
        let _w_fly = sk_sim::worklog::span("flyers", String::new);
        // (r723; main.rs `tick_story`) the story's created quest items in actors, in the replay's log
        for l in self.body_items.report(&mut self.story, t) {
            self.log.push(format!("{t:7.1} {l}"));
        }
        // (round 163) Dragonrend's grounding lapses (story.rs `rend_lapses`) unless the server's ground fight has the dragon
        let held: BTreeSet<u32> = self.fights.as_ref().map(|f| f.foe_forms().into_iter().filter(|&r| f.fights_party(r)).collect()).unwrap_or_default();
        for a in self.story.rend_lapses(t, |a| held.contains(&a)) {
            self.log.push(format!("{t:7.1} story: {a:08X}'s Dragonrend has lapsed: it may fly again"));
        }
        // (round 163) the story dragons' Patrol flights (main.rs `story_flyers`), their package ends the story's
        if let (Some(fl), Some(g)) = (self.flyers.as_mut(), self.greets.as_mut()) {
            let races = sk_sim::races::Races::installed();
            let _w = sk_sim::worklog::span("flyers wanted", String::new);
            let wants = crate::flyers::wanted(&mut self.story, g, &races, self.ticks);
            drop(_w);
            for l in fl.apply(wants, t) {
                self.log.push(format!("{t:7.1} {l}"));
            }
            // (r1029, main.rs) one its package seats on a perch flies there and lands
            let fights = self.fights.as_ref();
            let fought = |a: u32| fights.is_some_and(|f| f.pos_of(a).is_some());
            for l in self.held_flight.perch_step(&mut self.story, fl, &races, &self.held_seats, &fought, t) {
                self.log.push(format!("{t:7.1} {l}"));
            }
            // (round 505, main.rs) the flights' poses are the story's places; a flight's end is where it leaves the flyer
            for l in fl.place(&mut self.story, t) {
                self.log.push(format!("{t:7.1} {l}"));
            }
            let pevs = fl.take_package_events(t);
            if crate::flyers::package_ends_on() {
                for (actor, pkg, when) in pevs {
                    self.log.push(format!("{t:7.1} flyers: {actor:08X}'s Patrol {pkg:08X}: {} (the server's flight)", when.name()));
                    let o = self.story.package_event(actor, pkg, when, t);
                    self.outcome(o, &format!("flight {pkg:08X} {} for {actor:08X}", when.name()));
                }
            }
        }
        if let Some(g) = self.greets.as_mut() {
            let _w = sk_sim::worklog::span("flyers aloft", String::new);
            let lines = self.aloft.step(&mut self.story, g, t, self.ticks);
            drop(_w);
            for l in lines {
                self.log.push(format!("{t:7.1} {l}"));
            }
            // (round 299) the story-held flyers (main.rs: after Aloft)
            let races = sk_sim::races::Races::installed();
            // (r581, SK_SERVER_FLIGHT) and every enabled flying alias actor: the server flies it out of combat from its enable
            let mut held = self.actors.forms();
            let _w = sk_sim::worklog::span("flyers server flyers", String::new);
            let server = crate::flyers::server_flyers(&self.story, &races);
            drop(_w);
            for a in server {
                if !held.contains(&a) {
                    held.push(a);
                }
            }
            let (flights, fights) = (self.flyers.as_ref(), self.fights.as_ref());
            let other = |a: u32| flights.is_some_and(|f| f.flights.contains_key(&a)) || fights.is_some_and(|f| f.pos_of(a).is_some());
            let landing_of = |a: u32| fights.and_then(|f| f.landing_marker(a));
            let _w = sk_sim::worklog::span("flyers held flight", String::new);
            let lines = self.held_flight.step(&mut self.story, g, &races, &held, &other, &landing_of, t, self.ticks);
            drop(_w);
            for l in lines {
                self.log.push(format!("{t:7.1} {l}"));
            }
            // (r1009, SK_FLYER_OWNS_BODY; main.rs the same) a region gives up a body a flight flies now, and one a flight left is held
            // until another driver has it
            let no_flyers = crate::flyers::Flyers::default();
            let fl = self.flyers.as_ref().unwrap_or(&no_flyers);
            if let Some(i) = self.interiors.as_mut() {
                let regions: Vec<u32> = i.driven_forms().into_iter().filter(|&a| crate::flyers::owns_body(fl, &self.held_flight, &self.aloft, a)).collect();
                for a in regions {
                    if i.take(a).is_some() {
                        self.log.push(format!("{t:7.1} flyers: {a:08X} given up by its region: the flight's from now (SK_FLYER_OWNS_BODY)"));
                    }
                }
            }
            let (inn, ints, fights, ride) = (self.region.as_ref(), self.interiors.as_ref(), self.fights.as_ref(), self.ride.as_ref());
            let driven = |a: u32| inn.is_some_and(|r| r.driven(a)) || ints.is_some_and(|i| i.driver(a).is_some()) || fights.is_some_and(|f| f.drives(a)) || ride.is_some_and(|r| r.keeps(a));
            for l in self.held_flight.settle(&self.story, fl, &self.aloft, &driven, t) {
                self.log.push(format!("{t:7.1} {l}"));
            }
            let _w = sk_sim::worklog::span("flyers states", String::new);
            // (round 307) every flyer the server flies, whichever writer (main.rs: flyers.rs `fly_states` -> storyactors `flown_poses`)
            let no_flyers = crate::flyers::Flyers::default();
            let fl = self.flyers.as_ref().unwrap_or(&no_flyers);
            let hops = self.fights.as_ref().map(|f| f.dragon_flights()).unwrap_or_default();
            let states = crate::flyers::fly_states(&self.story, &self.held_flight, &self.aloft, fl, &hops, t);
            let st = &self.story;
            let flown = crate::storyactors::flown_poses(&states, &self.held_flight.flown(), &fl.poses(t), |a| st.ref_place(a));
            self.actors.set_flights(flown, &self.held_flight);
            // (r1029, main.rs) the flight graph's events, the server's own: a leg's inputs carry no animation event, so none comes twice
            for (a, name) in self.held_flight.graph_events(&states) {
                let o = self.story.anim_event(a, &name, t);
                if !o.events.is_empty() {
                    for c in &o.calls {
                        self.log.push(format!("{t:7.1} {name}: {} on {:08X} (the script's answer)", c.native, c.target));
                    }
                    self.outcome(o, &format!("{a:08X}'s flight sent {name}"));
                }
            }
        }
        // (r850) SK_TIME_ACTORS=<from>,<to> (seconds): each story actors' step's cost there, with how many it holds
        let timed = std::env::var("SK_TIME_ACTORS").ok().and_then(|v| v.split_once(',').and_then(|(a, b)| Some((a.parse::<f64>().ok()?, b.parse::<f64>().ok()?))));
        drop(_w_fly);
        let t0 = std::time::Instant::now();
        let _w = sk_sim::worklog::span("story actors", String::new);
        self.tick_story_actors();
        if timed.is_some_and(|(a, b)| self.t >= a && self.t < b) {
            println!("actors-step t {:.2} held {} us {}", self.t, self.actors.puppets.len(), t0.elapsed().as_micros());
        }
        for s in self.story.model().scenes_playing.difference(&before).copied().collect::<Vec<_>>() {
            *self.report.scene_starts.entry(s).or_default() += 1;
        }
    }

    /// MQ101's ride on the server (main.rs `tick_ride`, `--server-carts`, on by default): made when MQ101 runs below 45, stepped each
    /// story tick until 50; its package ends run their fragments, its bodies are where the story reads them and cross the story's
    /// trigger boxes (the horses' defaultSetStageTRIGSpecificActor: MQ101 20-40).
    fn tick_ride(&mut self) {
        let Some(stage) = self.story.stage_of(crate::carts::MQ101) else { return };
        let t = self.t;
        if !self.ride_tried {
            if stage >= 45 {
                return;
            }
            self.ride_tried = true;
            if let Some((p, n)) = crate::carts::heal_links(&mut self.story) {
                self.log.push(format!("{t:7.1} carts: {n} references' links from {}", p.display()));
            }
            self.ride = self.packages.as_deref().and_then(|pk| crate::carts::Ride::new(&self.story, pk));
            self.ride_at = t;
            self.log.push(format!("{t:7.1} carts: MQ101's ride on the server from stage {stage}: {}", self.ride.as_ref().map_or("not made".into(), |r| format!("{} horses", r.units.len()))));
        }
        if stage >= 50 {
            if self.ride.take().is_some() {
                self.log.push(format!("{t:7.1} carts: the ride is over at MQ101 {stage}"));
            }
            return;
        }
        let dt = (t - self.ride_at).clamp(0.0, 0.5) as f32;
        self.ride_at = t;
        let Some(rt) = self.ride.as_mut().map(|r| r.tick(&self.story, dt)) else { return };
        if std::env::var("SK_LEG_RIDE").is_ok() {
            self.log.extend(rt.lines.iter().map(|l| format!("{t:7.1} {l}")));
        }
        for (actor, pkg) in rt.ended {
            let out = self.story.package_event(actor, pkg, crate::papyrus::model::PackageWhen::End, t);
            self.outcome(out, &format!("ride package {pkg:08X} end for {actor:08X}"));
        }
        let bodies = self.ride.as_ref().map(|r| r.bodies()).unwrap_or_default();
        self.story.set_server_bodies(&bodies); // (the ride's own: the server moves them)
        let mut crossings = Vec::new();
        let st = &self.story;
        for &(f, space, p) in &bodies {
            // (r768, SK_TRIG_LOADED_ONLY) only in a cell a player's game has loaded (`tick_story_actors`'s rule)
            let (c, line) = self.trig.npc_pose_loaded(f, space, p, st.model().trig_tests_body(space, p), |v| st.ref_enabled(v));
            if let Some(l) = line {
                self.log.push(format!("{t:7.1} {l}"));
            }
            crossings.extend(c.into_iter().map(|c| (f, c)));
        }
        for (who, c) in crossings {
            self.report.npc_crossings.push((t, c.volume, who, c.enter));
            let out = self.story.trigger_by(c.volume, who, c.enter, c.count, t);
            self.outcome(out, &format!("trigger {:08X} {} by the ride's {who:08X}", c.volume, if c.enter { "entered" } else { "left" }));
        }
    }

    fn outcome_pending(&mut self, o: crate::story::Outcome) {
        self.outcome(o, "package");
    }

    fn line(&mut self, conv: u32, speaker: u32, info: u32) {
        if let Some((sp, prev)) = self.lines.remove(&conv) {
            let out = self.story.topic_info(prev, sp, true, self.t);
            self.outcome(out, &format!("line {prev:08X} end"));
        }
        let out = self.story.topic_info(info, speaker, false, self.t);
        self.outcome(out, &format!("line {info:08X} begin"));
        // (r621) the line stands for the server's conversation with its speaker: he has talked to the player (GetTalkedToPC)
        if crate::talk::talked_fact_on() {
            self.story.mark_talked(speaker);
        }
        self.lines.insert(conv, (speaker, info));
        if speaker != 0 && speaker != 0x14 && !self.spaces.contains_key(&speaker) {
            self.conv_npc.insert(conv, speaker);
        } else if let Some(g) = self.report.greets.last().filter(|_| speaker == 0 && !self.conv_npc.contains_key(&conv)) {
            self.conv_npc.insert(conv, g.1);
        }
    }

    /// (r641) The story's trigger volumes a body walking `pts` (space, feet) enters on the way, by the server's own rule (a fresh
    /// `Triggers`, storytrig.rs `pose`, the volumes the scripts leave enabled now): (volume, the index of the first point inside it).
    /// A probe only: the replay's own volumes and story are not touched. The volumes the first point is already in are not entries.
    pub fn boxes_on(&self, pts: &[(u32, [f32; 3])]) -> Vec<(u32, usize)> {
        let mut t = Triggers::new(&self.story.trigger_volumes());
        let st = &self.story;
        let mut out = Vec::new();
        for (i, &(space, p)) in pts.iter().enumerate() {
            for c in t.pose(1, space, p, |f| st.ref_enabled(f)) {
                if c.enter && i > 0 && !out.iter().any(|&(v, _)| v == c.volume) {
                    out.push((c.volume, i));
                }
            }
        }
        out
    }

    /// Plays the leg: each input at its time, the story's ticks between; the report at the end.
    /// A party trip's clock jump of `hours` at the replay's timescale (main.rs after travel.rs grants a trip): the server's walks for
    /// actors no game reports move on by it (simhost `far_walks_jump`). Returns the log lines (also kept in `log`).
    pub fn clock_jump(&mut self, hours: f64) -> Vec<String> {
        let t = self.t;
        let mut lines = self.region.as_mut().map(|r| crate::simhost::far_walks_jump(r, hours, 20.0)).unwrap_or_default();
        lines.extend(self.story.scene_walks_jump(hours * 3600.0 / 20.0)); // (round 160: the scenes' walks too)
        self.log.extend(lines.iter().map(|l| format!("{t:7.1} {l}")));
        lines
    }

    /// (mq-run round 179) A party wait of `hours` the server granted (docs/design/world-clock.md "Wait, sleep and fast travel": the
    /// party together, nobody refusing; clock.rs `rest`: the shared clock moves once by the hours, 1..24): the story's clock jumps
    /// (its game-time timers and waits that the jump passes are due at its next tick), and the server's walks move on as for a trip.
    pub fn party_wait(&mut self, hours: f64) -> Vec<String> {
        let hours = hours.clamp(1.0, crate::clock::MAX_REST_HOURS);
        let c = self.story.game_clock();
        let days = c.days_at(self.t) + hours / 24.0;
        self.story.set_game_clock(crate::papyrus::vm::GameClock { days, at: self.t, scale: c.scale });
        let t = self.t;
        self.log.push(format!("{t:7.1} the party waits {hours:.0} game hours (the clock now game day {days:.3})"));
        self.clock_jump(hours)
    }

    pub fn run(&mut self, leg: &Leg, names: impl Fn(u32) -> String) -> &Report {
        let mut due: Vec<(f64, u32, u16, Option<u32>)> = Vec::new(); // (when, quest, stage, Some(reporter) | None: the run's server)
        let mut k = 0usize;
        let mut n = 0usize;
        let end = leg.duration.max(leg.inputs.last().map_or(0.0, |x| x.0)) + GRACE + 1.0;
        // (SK_LEG_UNTIL=<s>: the replay stops there, a look at the leg's start without its whole length)
        let end = std::env::var("SK_LEG_UNTIL").ok().and_then(|v| v.parse::<f64>().ok()).map_or(end, |u| end.min(u));
        let end = self.stop_at.map_or(end, |u| end.min(u));
        let adopted_before = crate::adopted::snapshot(); // (round 500)
        while self.t < end {
            self.t += STEP;
            crate::passcost::begin(); // (bench tick-cost: a measure, off unless a test turns it on)
            while k < leg.inputs.len() && leg.inputs[k].0 <= self.t {
                if k == 0 && leg.seed.is_empty() && std::env::var("SK_LEG_NO_NEW_GAME").is_err() {
                    self.new_game_rearm = std::env::var("SK_LEG_NO_REARM").is_err();
                    if leg.lead > 0.0 {
                        self.log.push(format!("{:7.1} the new game: the run's server ran {:.1} s before the recording's 0; every time here is the recording's + that", self.t, leg.lead));
                    }
                    // (a leg with no seed is a new game: the gym server's --new-game starts its Start Game Enabled quests at the first join)
                    let out = self.story.start_new_game(self.t);
                    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
                    for c in &out.calls {
                        *by.entry(c.native.as_str()).or_default() += 1;
                    }
                    self.log.push(format!("{:7.1} the new game's engine commands: {by:?}", self.t));
                    self.outcome(out, "the new game");
                }
                let inp = leg.inputs[k].1.clone();
                k += 1;
                match inp {
                    Input::Pose { who, pos } if !self.dashes.contains_key(&who) => self.pose(who, pos),
                    Input::Pose { .. } => {} // (round 155) the dash carries the body meanwhile
                    Input::Owned { form, space, pos } => {
                        if self.actors.walk_holds(form) {
                            // (r655, main.rs's NPC batch) a game's claim of an actor the server holds for its alias walk is refused
                            self.log.push(format!("{:7.1} npc {form:08X}: a game may not own it: the server walks it on its alias Travel (its puppet for the walk)", self.t));
                        }
                        crate::adopted::note(crate::adopted::Class::Place, &crate::adopted::form(form), 0u32, "a recorded owner report taken as the actor's place");
                        self.owned.insert(form, (space, pos));
                    }
                    Input::Cell { who, cell } => {
                        let s = self.space_of_cell(cell);
                        if self.spaces.insert(who, s) != Some(s) {
                            // (mq-run round 140) main.rs `location_of_player` keeps a player's location across a change of space: the
                            // first pose in the new space is a location change (old -> new: OnLocationChange, MQ102PlayerScript's 55),
                            // not a first place. The replay dropped it and no change into or out of an interior ever fired.
                            // SK_LEG_CELL_FIRST_PLACE=1: the old drop.
                            if std::env::var("SK_LEG_CELL_FIRST_PLACE").is_ok_and(|v| v == "1") {
                                self.loc.remove(&who);
                            } else if let Some(e) = self.loc.get_mut(&who) {
                                e.0 = Some((0, i32::MIN, i32::MIN)); // (no pose's key: the next pose is a change from e.1)
                            }
                        }
                    }
                    Input::Door { door, open } => {
                        self.log.push(format!("{:7.1} door {door:08X} {}", self.t, if open { "opened" } else { "closed" }));
                        let was_open = matches!(self.story.model().door_state(door), Some(1 | 2));
                        self.story.set_door_open(door, Some(open));
                        // (round 249) a door a player opened (closed -> open): its OnOpen on the server, once, as main.rs runs it when
                        // the state pipeline takes a player's open (MQ101's Alias_LockedCage, defaultSetStageAliasScript: 395).
                        // SK_REPLAY_DOOR_ONOPEN=0: off (the ledger only, as before).
                        if open && !was_open && replay_door_onopen() {
                            let out = self.story.opened(door, self.t);
                            self.outcome(out, &format!("door {door:08X} opened (OnOpen)"));
                        }
                    }
                    Input::Line { conv, speaker, info } => self.line(conv, speaker, info),
                    Input::ConvEnd { conv } => {
                        if let Some((sp, prev)) = self.lines.remove(&conv) {
                            let out = self.story.topic_info(prev, sp, true, self.t);
                            self.outcome(out, &format!("line {prev:08X} end"));
                        }
                        if let Some(npc) = self.conv_npc.remove(&conv) {
                            self.story.conversation_ended(npc);
                        }
                    }
                    // defers-to-game: legreplay::apply::died-input
                    Input::Died { form } => {
                        crate::adopted::note(crate::adopted::Class::Death, &crate::adopted::form(form), 0u32, "a recorded game's death report applied as truth");
                        let out = self.story.died(form, true, self.t);
                        self.outcome(out, &format!("{form:08X} died"));
                    }
                    Input::Loot { container, base } => {
                        if let Some((r, _, out)) = self.story.created_item_looted(container, base, self.t) {
                            self.outcome(out, &format!("{base:08X} ({r:08X}) looted off {container:08X}"));
                        } else if let Some((how, out)) = self.story.container_taken(container, base, self.t) {
                            // (round 252) the holder's starting inventory had it (inventories.rs): main.rs `created_item_takes`
                            self.outcome(out, &format!("{base:08X} taken out of {container:08X} (the server's inventory: {how:?})"));
                        } else {
                            self.log.push(format!("{:7.1} loot {base:08X} off {container:08X}: nothing of the server's", self.t));
                        }
                    }
                    Input::Shout { who, shout, level, at } => self.shout(who, shout, level, at),
                    Input::Downed { form } => {
                        if self.story.bled_out(form, self.t) {
                            self.log.push(format!("{:7.1} story: {form:08X} is in its bleedout (the server's fight struck it down)", self.t));
                        }
                    }
                    Input::Strike { who, target, dmg } => {
                        let t = self.t;
                        match self.fights.as_mut() {
                            Some(f) if f.drives(target) => {
                                let outs = f.blow(who as u16, target, dmg, t);
                                self.fight_outs(outs);
                            }
                            _ => self.strikes_refused += 1, // (no fight of the server's on it: the blow is the attacker's engine's alone)
                        }
                    }
                    Input::Fight { form } => {
                        let out = self.story.combat_changed(form, true, self.t);
                        self.outcome(out, &format!("{form:08X} fights"));
                    }
                    Input::Struck { target, spell } => {
                        let out = self.story.struck(target, spell, self.t);
                        self.outcome(out, &format!("{target:08X} struck by {spell:08X}"));
                    }
                    Input::Blow { target } => {
                        let out = self.story.party_blow(target, true, self.t);
                        self.outcome(out, &format!("a blow on {target:08X}"));
                    }
                    Input::Health { form, frac } => self.story.set_health_fraction(form, frac),
                    Input::Activate { target } => {
                        let out = self.story.activated(target, self.t);
                        self.outcome(out, &format!("{target:08X} activated"));
                    }
                    Input::Follow { who, door } => {
                        // (main.rs: a game's `Follow` through a story's load door is the party's crossing, the server's move of everyone)
                        if let Some(out) = self.story.party_crossing(door) {
                            self.outcome(out, &format!("#{who} through the story's door {door:08X}"));
                        } else {
                            self.log.push(format!("{:7.1} #{who} through {door:08X}: not a story crossing (the games' own party follow)", self.t));
                        }
                    }
                    Input::EquipHand { who, form, on, hand, slots } => {
                        let ty = self.story.model().world.types.get(&form).cloned().unwrap_or_default();
                        let kinds = crate::hands::loadout_kinds();
                        let kind = crate::hands::Kind { ty: &ty, anim: kinds.0.get(&form).copied(), slots: kinds.1.get(&form).copied() };
                        let name = format!("#{who}");
                        match crate::hands::check(kind, hand, slots).and_then(|_| self.hands.apply(&name, form, on, hand, slots)) {
                            Ok(true) => {
                                let s = self.hands.of(&name).cloned().unwrap_or_default();
                                self.story.set_player_hands(Some((s.left, s.right)));
                                let out = self.story.object_equipped(form, on, self.t);
                                self.outcome(out, &format!("#{who} {form:08X} {} in {hand:?}", if on { "equipped" } else { "unequipped" }));
                            }
                            Ok(false) => self.log.push(format!("{:7.1} #{who} {form:08X} {hand:?}: a duplicate (nothing runs)", self.t)),
                            Err(why) => self.log.push(format!("{:7.1} #{who} {form:08X} {hand:?} refused: {why}", self.t)),
                        }
                    }
                    Input::Equip { form, on } => {
                        let out = self.story.object_equipped(form, on, self.t);
                        self.outcome(out, &format!("{form:08X} {}", if on { "equipped" } else { "unequipped" }));
                    }
                    Input::Report { quest, stage, .. } if self.scene_frags.as_ref().is_some_and(|f| f.contains(&(quest, stage))) => {
                        // (SceneFragsServer: no game runs the scene's fragment, so none reports this stage)
                        self.report.scene_held.push((self.t, quest, stage));
                        self.log.push(format!("{:7.1} {} {stage}: the run's report held back (a scene fragment's stage: SceneFragsServer)", self.t, names(quest)));
                    }
                    Input::Report { quest, stage, by } if self.strict_story.contains(&quest) && self.strict_except.contains_key(&(quest, stage)) => {
                        // (strict.rs guard 1's exceptions table) a listed stage the server cannot yet set: still accepted through the
                        // grace (as before the lock-down), logged every time
                        if !self.story.is_done(quest, stage) {
                            let why = self.strict_except[&(quest, stage)].clone();
                            self.strict.except("story", &format!("{} {stage}", names(quest)), by as u16, &why);
                            self.report.excepted.push((self.t, quest, stage));
                        }
                        due.push((self.t + GRACE, quest, stage, Some(by)));
                    }
                    Input::Report { quest, stage, by } if self.strict_story.contains(&quest) => {
                        // (strict.rs guard 1, main.rs `stage_verdict` Verdict::Strict) a main-quest / MS13 / WE / WI stage: a game's
                        // report is refused at once, no grace; the story stays where the server's own rules have it
                        self.report.refused.push((self.t, quest, stage));
                        self.strict.refuse("story", &format!("{} {stage}", names(quest)), by as u16, "a game's report of a strict quest's stage: refused, nothing done");
                        self.log.push(format!("{:7.1} {} {stage}: a game's report refused (strict story: the server's own rule sets it)", self.t, names(quest)));
                    }
                    Input::Report { quest, stage, by } => due.push((self.t + GRACE, quest, stage, Some(by))),
                    Input::ServerSet { quest, stage } => due.push((self.t + GRACE, quest, stage, None)),
                    Input::Seat { who, furn, lease } => {
                        let r = self.story.player_sits(who, furn, lease);
                        self.log.push(format!("{:7.1} #{who} seat {furn:08X}{}", self.t, r.err().map_or(String::new(), |w| format!(" refused: {w}"))));
                    }
                    Input::Place { form, enable, to } => {
                        // (r668) neither an enable nor a target: the fixture's `disable F` (main.rs `Fixture::Disable`: `Story::unplace`)
                        let disable = !enable && to.is_none();
                        let what = if enable { "enable" } else if disable { "disable" } else { "moveto" };
                        self.log.push(format!("{:7.1} gym fixture: {what} {form:08X}{}", self.t, to.map_or(String::new(), |x| format!(" {x:08X}"))));
                        let o = if disable { self.story.unplace(form, self.t) } else { self.story.place(form, enable, to, self.t) };
                        self.outcome(o, "the fixture's placement");
                    }
                }
            }
            n += 1;
            self.dash_tick();
            if n % STORY_EVERY == 0 {
                self.tick();
            }
            {
                let _w = sk_sim::worklog::span("fights", String::new);
                self.tick_fights();
            }
            self.created_foes_due();
            self.server_foes_due();
            self.fight_joins_due();
            self.foe_deaths_due();
            self.kill_moves_due();
            self.scene_blows_due();
            // the reports whose grace is over (storyauth.rs): the server's own rule, or the report sets it
            let now = self.t;
            let (ready, rest): (Vec<_>, Vec<_>) = due.into_iter().partition(|d| d.0 <= now);
            due = rest;
            let mut retry = Vec::new();
            for (_, q, s, by) in ready {
                let was_report = leg.run_by_report.contains(&(q, s));
                if self.story.is_past(q, s) {
                    if let Some(first) = self.ride_held.remove(&s).filter(|_| q == crate::carts::MQ101) {
                        self.log.push(format!("{:7.1} {} {s}: the server's ride set it, {:.0} s after the run's report", self.t, names(q), self.t - first + GRACE));
                    }
                    if was_report && !self.report.now_server.contains(&(q, s)) {
                        self.report.now_server.push((q, s));
                    }
                    continue;
                }
                // (main.rs --server-carts: the ride's stages are refused from a game's report while the server's ride runs: held
                // here until the ride sets it or ends, and the lag behind the run's report logged)
                if q == crate::carts::MQ101 && crate::carts::RIDE_STAGES.contains(&s) && self.ride.is_some() {
                    let first = *self.ride_held.entry(s).or_insert(self.t);
                    if self.t - first < 1.0 {
                        self.log.push(format!("{:7.1} {} {s}: {} refused (the server's ride decides)", self.t, names(q), if by.is_some() { "a game's report" } else { "the run's server's set" }));
                    }
                    retry.push((self.t + 1.0, q, s, by));
                    continue;
                }
                if let Some(first) = self.ride_held.remove(&s).filter(|_| q == crate::carts::MQ101) {
                    self.log.push(format!("{:7.1} {} {s}: the ride ended without setting it, {:.0} s after the report: set by the report", self.t, names(q), self.t - first));
                }
                // (round 82, main.rs stage_verdict) a stage only held actors' own alias scripts set: no game ran their events
                if by.is_some() && std::env::var("SK_STORY_ALIAS_EVENT_REPORTS").is_err() {
                    let actors = self.story.alias_event_setters(q, s);
                    // (round 144) or only their OnLocationChange sets it and no game reports any of them: the server moves them
                    let moved = std::env::var("SK_STORY_NPC_LOCATION_REPORTS").is_err() && !actors.is_empty() && {
                        let loc = self.story.location_setters(q, s);
                        let region = self.region.as_ref();
                        !loc.is_empty() && loc.iter().all(|a| self.actors.holds(*a) || (!self.owned.contains_key(a) && region.is_some_and(|r| r.moves_alias(*a))))
                    };
                    if moved || self.actors.refuses_alias_report(&actors) {
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused: only {actors:08X?}'s own alias script sets it and the server holds it", self.t, names(q)));
                        self.report.refused.push((self.t, q, s));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, mq-run round 144) ... and of a stage only an alias package's fragment sets, every actor on it walked by
                // the server (no game reports it: simhost `alias_walks`) or held as its puppet: the server's walk runs the End
                // (SK_STORY_PACKAGE_REPORTS=1 accepts)
                if by.is_some() && std::env::var("SK_STORY_PACKAGE_REPORTS").is_err() {
                    let actors = self.story.package_setters(q, s);
                    let pkgs = self.story.stage_packages(q, s);
                    let (owned, held, region) = (&self.owned, &self.actors, self.region.as_ref());
                    let walked = |a: &u32| region.and_then(|r| r.walks_alias(*a)).is_some_and(|k| pkgs.contains(&k));
                    if !actors.is_empty() && actors.iter().all(|a| held.holds(*a) || (!owned.contains_key(a) && walked(a))) {
                        self.report.refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused (only {actors:08X?}'s alias package sets it, walked by the server)", self.t, names(q)));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, mq-run round 79) a game's report of a stage only a fragment of a scene the server plays sets
                // is refused: the server's scene sets it (SK_STORY_SCENE_REPORTS=1 accepts)
                if by.is_some() && std::env::var("SK_STORY_SCENE_REPORTS").is_err() {
                    let scenes = self.story.scene_setters(q, s);
                    if !scenes.is_empty() {
                        self.report.scene_refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused (a fragment of the server's scene {:08X?} sets it)", self.t, names(q), scenes));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, round 190) ... and of a stage another stage's own fragment sets, while that stage's report was
                // refused and the server has not reached it: the server's own run of it sets this one (SK_STORY_FOLLOW_REPORTS=1 accepts)
                if by.is_some() && std::env::var("SK_STORY_FOLLOW_REPORTS").is_err() {
                    let rep = &self.report;
                    let refused = |t: u16| [&rep.refused, &rep.scene_refused, &rep.anim_refused, &rep.hello_refused].iter().any(|l| l.iter().any(|x| x.1 == q && x.2 == t));
                    let waits: Vec<u16> = self.story.stage_fragment_setters(q, s).into_iter().filter(|&t| refused(t) && !self.story.is_done(q, t)).collect();
                    if !waits.is_empty() {
                        self.report.refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused (the fragment of {waits:?} sets it, refused and not reached here)", self.t, names(q)));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, round 381) ... and of a stage only a scene of the server's sets, playing or not, or one a
                // not-reached server stage's fragment sets, another quest's too (Story::strict_report_block; SK_REPORT_SCENE_STRICT=0 accepts)
                if by.is_some() {
                    let rep = &self.report;
                    let refused = |oq: u32, t: u16| [&rep.refused, &rep.scene_refused, &rep.anim_refused, &rep.hello_refused].iter().any(|l| l.iter().any(|x| x.1 == oq && x.2 == t));
                    if let Some(why) = self.story.strict_report_block(q, s, &refused) {
                        self.report.scene_refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused ({why})", self.t, names(q)));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, round 401) ... and of a stage only an actor's death sets, while the server has no death of
                // that actor: its own death's OnDeath sets it (Story::kill_report_block; SK_REPORT_KILL_STRICT=0 accepts)
                if by.is_some() {
                    if let Some(why) = self.story.kill_report_block(q, s) {
                        self.report.refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused ({why})", self.t, names(q)));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, round 81) ... and of a stage a quest script's OnAnimationEvent sets on an event the server
                // watches for: the server's stand-in sends it (SK_STORY_ANIM_REPORTS=1 accepts)
                if by.is_some() && std::env::var("SK_STORY_ANIM_REPORTS").is_err() {
                    let watches = self.story.anim_setters(q, s);
                    if !watches.is_empty() {
                        self.report.anim_refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused (an animation event the server watches sets it: {:?})", self.t, names(q), watches));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, round 128) ... and of a stage only a placed reference's activation script sets: a player's pull is
                // the server's grant, an NPC's its scene package on the server (SK_STORY_ACTIVATE_REPORTS=1 accepts)
                if by.is_some() && std::env::var("SK_STORY_ACTIVATE_REPORTS").is_err() {
                    let refs = self.story.activate_setters(q, s);
                    if !refs.is_empty() {
                        self.report.refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused (an activation's stage: {:08X?}'s script)", self.t, names(q), refs));
                        continue;
                    }
                }
                // (main.rs `stage_verdict`, round 137) ... and of a stage a story NPC's idle Hello sets: the server says it (hello.rs)
                // (SK_STORY_HELLO_REPORTS=1 accepts)
                if by.is_some() && self.hellos.is_some() && std::env::var("SK_STORY_HELLO_REPORTS").is_err() {
                    let infos = self.story.hello_setters(q, s);
                    if !infos.is_empty() {
                        self.report.hello_refused.push((self.t, q, s));
                        self.log.push(format!("{:7.1} {} {s}: a game's report refused (a Hello the server says sets it: {:08X?})", self.t, names(q), infos));
                        continue;
                    }
                }
                match by {
                    Some(r) => {
                        crate::adopted::note(crate::adopted::Class::Stage, &format!("{}:{s}", names(q)), r, "set by a game's report");
                        self.report.by_report.push((q, s, r))
                    }
                    None => self.report.behind_run.push((q, s)),
                }
                self.log.push(format!("{:7.1} {} {s}: {}", self.t, names(q), if by.is_some() { "set by a game's report" } else { "the run's server had it: set as a report" }));
                let out = self.story.set_stage(q, s, self.t);
                self.pull_levers(q, s);
                self.outcome(out, "report");
            }
            due.extend(retry);
            crate::passcost::end(self.t);
        }
        self.report.adopted = crate::adopted::since(&adopted_before, &crate::adopted::snapshot());
        &self.report
    }
}

/// The scene export a replay plays (`Story::load`'s choice: SK_CELL_CACHE's scenes.txt, else the catalogue's), checked: an export whose
/// scene actions carry no INAM id (`id=-1` everywhere: the catalogue's copy predates scene_export.py's `id=`) never satisfies
/// IsSceneActionComplete, so every phase that ends on one (MQ101Scene1's 25, MQ101Scene4's, the keep's) waits for good and each
/// SceneFragsServer stage reads NEVER. mq-run round 57: round 56's replay had SK_CELL_CACHE on an empty directory, fell back to the
/// catalogue's scenes.txt (Nov 18, no ids) and read all nine NEVER; with the gym build's story-data (round 55's) eight are the server's
/// again. Err names what to give it.
pub fn story_data_check(cell_cache: Option<&Path>, catalog: &Path) -> Result<String, String> {
    let chosen = match cell_cache {
        Some(d) if d.join("scenes.txt").exists() => d.join("scenes.txt"),
        Some(d) => return Err(format!("SK_CELL_CACHE={} has no scenes.txt: give it the gym build's story-data (scene_export.py's)", d.display())),
        None => catalog.join("scenes.txt"),
    };
    let text = std::fs::read_to_string(&chosen).map_err(|e| format!("{}: {e}", chosen.display()))?;
    let (n, with_id) = scene_action_ids(&text);
    let line = format!("story-data: {}: {n} scene actions, {with_id} with an id", chosen.display());
    if n > 0 && with_id == 0 {
        return Err(format!("{line}: no action ids (an export older than scene_export.py's `id=`): IsSceneActionComplete never holds; give SK_CELL_CACHE the gym build's story-data"));
    }
    Ok(line)
}

/// (scene actions, those with an INAM id) in a scenes.txt: its `SA` lines and their `id=`.
pub fn scene_action_ids(text: &str) -> (usize, usize) {
    let sa: Vec<&str> = text.lines().filter(|l| l.starts_with("SA ")).collect();
    let with_id = sa.iter().filter(|l| l.split_whitespace().any(|w| w.strip_prefix("id=").is_some_and(|v| v.parse::<i32>().is_ok_and(|i| i >= 0)))).count();
    (sa.len(), with_id)
}

/// Loads a leg from a run directory laid out as the gym's (`server.log`, `runner.log`, the replay, the seed's ledger), the leg's slice
/// of the logs picked by its scene id.
pub fn load_leg(dir: &Path, scene: &str, ledger: &Path, quests: &BTreeMap<String, u32>) -> Result<Leg, String> {
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
    let replay = read(&dir.join(format!("{scene}.inputs.txt")))?;
    let runner = read(&dir.join("runner.log"))?;
    let runner_leg: String = {
        let mut on = false;
        let mut s = String::new();
        for l in runner.lines() {
            if l.contains("=== scene ") {
                on = l.contains(&format!("=== scene {scene} "));
            }
            if on {
                s.push_str(l);
                s.push('\n');
            }
        }
        s
    };
    let server = read(&dir.join("server.log"))?;
    // the server's log, by its fresh starts: the leg's part is the one whose verdicts fall in this leg (the n-th fresh server for the
    // n-th scene of the runner)
    let scenes: Vec<&str> = runner.lines().filter_map(|l| l.split_once("=== scene ").map(|x| x.1.split(' ').next().unwrap_or(""))).collect();
    let idx = scenes.iter().position(|s| *s == scene).ok_or("scene not in runner.log")?;
    let parts: Vec<&str> = server.split("=== fresh server").collect();
    let part = parts.get(idx).copied().unwrap_or(parts.last().copied().unwrap_or(""));
    Leg::parse(&replay, part, &runner_leg, &read(ledger)?, quests)
}

/// The scene rule's default (main.rs `--no-scene-actors`; SK_SCENE_ACTORS=0 off, as Model::scene_actors).
fn scene_actors_default() -> bool {
    std::env::var("SK_SCENE_ACTORS").map_or(true, |v| v != "0")
}

/// (mq-run round 187) the replay's voice has the shout walls main.rs's has (`Replay::new`); SK_LEG_VOICE_WALLS=0: none (as before).
pub fn voice_walls_on() -> bool {
    std::env::var("SK_LEG_VOICE_WALLS").map_or(true, |v| v != "0")
}

/// (mq-run round 246) the replay holds a package's seat by main.rs's rule (forcegreet.rs `seat_hold`): no hold in another space
/// than the NPC's, or of a disabled NPC; a space the story does not know (a runtime actor's: the alias-made headsman FD000057,
/// whose MQ101HeadsmanWaitAtChoppingBlock 00025FE3 seats him on the block 000AA7CC) is no refusal, as on the server (fea02b0f:
/// FD00005E held at seq 244). The old replay-only rule wanted both spaces known and equal, so the headsman was never seated in a
/// replay, the block's HeadChopBlockHookupScript never had its executioner, and MQ101 100 came by report.
/// SK_LEG_SEAT_RULE=0: the old rule.
pub fn replay_seat_rule_on() -> bool {
    std::env::var("SK_LEG_SEAT_RULE").map_or(true, |v| v != "0")
}

/// (r859) `SK_LEG_SEAT_REGIONS` (default on; 0: off, the replay as before): the replay's seat holds leave an interior region's actor to
/// its region, as main.rs's forced-greet pass does (`!self.npcs.driven(n)`).
pub fn replay_seat_regions_on() -> bool {
    std::env::var("SK_LEG_SEAT_REGIONS").map_or(true, |v| v != "0")
}

/// (round 249) A player's door open in a replay (`Input::Door`, closed -> open) runs the door's OnOpen on the server, as main.rs
/// does when the state pipeline takes a player's open. SK_REPLAY_DOOR_ONOPEN=0: off (the ledger only, as before).
pub fn replay_door_onopen() -> bool {
    std::env::var("SK_REPLAY_DOOR_ONOPEN").map_or(true, |v| v != "0")
}

/// (r651, `SK_REPLAY_REGION_FURN`, default on; 0: off) The replay's ledger takes the regions' own seat facts (`Replay::furn_ledger`).
pub fn replay_region_furn_on() -> bool {
    std::env::var("SK_REPLAY_REGION_FURN").map_or(true, |v| v != "0")
}

/// `tick_seats`' space rule: `on` main.rs's (`seat_hold`), else the old replay-only one.
pub fn replay_seat_ok(on: bool, seat_space: u32, npc_space: u32, enabled: bool) -> bool {
    match on {
        true => crate::forcegreet::seat_hold(0, seat_space, npc_space, None, enabled).is_ok(),
        false => seat_space != 0 && seat_space == npc_space,
    }
}

/// (r641) A party's walk from `from` to `to` (space, feet), as the points a walking body passes, at most `step` apart: `walk_route`'s
/// legs through the load doors (a door is a step of no length into the next space), each leg on the navmesh where the navmesh has a
/// path (`Model::nav_path`, the scenes' escort walks' planner), else the straight line. Also, per leg: (space, on the navmesh, its
/// length, the index of its first point). None: no way through the doors known.
#[allow(clippy::type_complexity)]
pub fn trip_points(m: &crate::papyrus::model::Model, from: (u32, [f32; 3]), to: (u32, [f32; 3]), step: f32) -> Option<(Vec<(u32, [f32; 3])>, Vec<(u32, bool, f32, usize)>)> {
    let d = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    // (an exterior cell stands for its worldspace, as `Replay::space_of_cell` reads a player's cell)
    let space = |c: u32| match m.world.cells.get(&c) {
        Some(x) if !(x.interior || x.world == 0) => x.world,
        _ => c,
    };
    let (_, legs) = m.walk_route((space(from.0), from.1), (space(to.0), to.1))?;
    let step = step.max(1.0);
    let mut pts: Vec<(u32, [f32; 3])> = Vec::new();
    let mut info = Vec::new();
    for (space, a, b) in legs {
        let interior = m.world.cells.get(&space).is_some_and(|c| c.interior || c.world == 0);
        let (w, c) = if interior { (0, space) } else { (space, 0) };
        let nav = m.nav_path.as_ref().and_then(|f| f(w, c, a, b));
        let on_nav = nav.is_some();
        let mut line = nav.unwrap_or_default();
        if line.first().is_none_or(|&p| d(p, a) > 1.0) {
            line.insert(0, a);
        }
        if line.last().is_none_or(|&p| d(p, b) > 1.0) {
            line.push(b);
        }
        let mut len = 0.0;
        let first = pts.len();
        pts.push((space, line[0]));
        for w2 in line.windows(2) {
            let (p, q) = (w2[0], w2[1]);
            let l = d(p, q);
            len += l;
            let n = (l / step).ceil().max(1.0) as usize;
            for k in 1..=n {
                let f = k as f32 / n as f32;
                pts.push((space, [p[0] + (q[0] - p[0]) * f, p[1] + (q[1] - p[1]) * f, p[2] + (q[2] - p[2]) * f]));
            }
        }
        info.push((space, on_nav, len, first));
    }
    Some((pts, info))
}

#[cfg(test)]
mod seat_rule_tests {
    use super::replay_seat_ok;

    /// (mq-run round 246) Helgen's block 000AA7CC is in Tamriel 0000003C; the headsman FD000057 is alias 47's runtime actor (base
    /// 000AA7D6), whose space the story's placement does not know (0). On: held, as main.rs held FD00005E on fea02b0f; off
    /// (SK_LEG_SEAT_RULE=0): refused, the replay's old rule.
    #[test]
    fn round246_a_runtime_actors_package_seat_is_held_as_on_the_server() {
        const TAMRIEL: u32 = 0x0000_003C;
        const INN: u32 = 0x0001_33C6;
        assert!(replay_seat_ok(true, TAMRIEL, 0, true), "on: the headsman's space unknown: held (main.rs `seat_hold`)");
        assert!(!replay_seat_ok(false, TAMRIEL, 0, true), "off: both spaces must be known and equal (the old replay rule)");
        assert!(replay_seat_ok(true, TAMRIEL, TAMRIEL, true) && replay_seat_ok(false, TAMRIEL, TAMRIEL, true), "same space: held either way");
        assert!(!replay_seat_ok(true, TAMRIEL, INN, true) && !replay_seat_ok(false, TAMRIEL, INN, true), "another space: never held");
        assert!(!replay_seat_ok(true, TAMRIEL, TAMRIEL, false), "on: a disabled NPC sits nowhere (main.rs)");
    }
}

/// (mq-run round 261) The replayed census of class (a) by schedule (`Report::unscheduled`). (round 267) Default ON (`SK_LEG_SCHED_CENSUS=0`
/// turns it off): the world's schedule is built once per test process (`Schedules::with_cached`), and the leg tests pin it per leg. It
/// counts what the schedule cannot place whatever `SK_SCHEDULE` says (the census measures the rule, the flag only its use in a live server).
pub fn sched_census() -> bool {
    std::env::var("SK_LEG_SCHED_CENSUS").map_or(true, |v| v != "0")
}
