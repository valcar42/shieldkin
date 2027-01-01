//! Server-decided dialogue (docs/re/AI.md section 14; the rules: sk-sim ai/dialogue.rs and ai/talk.rs). A player's Talk
//! is a request; the server picks the greeting, the topic menu and the line the chosen topic says, runs the line's
//! fragments in its Papyrus VM (which is how a conversation advances a quest), and tells every game what to show. No game
//! decides a line.
//!
//! - **Races.** The requests of one server pump are a tie, resolved in the order of a hash of (NPC, pid) whatever order
//!   they arrived in (the arbiter's rule, arbitration.rs); across pumps, receive order. One conversation per NPC: the
//!   others are refused `busy` and every game is told who holds it (`talking`), so the NPC is busy on every screen.
//! - **Exactly once.** Requests carry the player's pid and its own sequence number; a repeat (a duplicate, a lost reply,
//!   a resend after a reconnect) is answered with its first answer and changes nothing, so a line's fragment runs once.
//!   A Talk from the holder with a new number (a reconnected game) gets where the conversation stands, without fragments.
//! - **Leaving.** A dropped player keeps its conversation through the reconnect grace; a player who leaves for good ends
//!   it (`end`, the line's End fragment), once an open party vote on it is decided.
//! - **Persistence.** The engine's dialogue state (lines said, do-all marks, said-recently) is the campaign's: kept in
//!   `<campaign>/dialogue_state.txt`, restored on start, so a Say Once line stays said across a restart.
//!
//! - **Party conversations** (`--party-talk`; docs/design/single-player-set-pieces.md P7). The players within
//!   `PARTY_RADIUS` of the NPC when a conversation opens are its participants, and so is a player who walks up to it while it
//!   lasts (`join`: the gym's batch-1107-2338 Bjorn was 750 away when the host began, still walking over, and saw nothing of it).
//!   **The read-along** (design, 2026-11-07): every participant is sent the server's live menu for the whole conversation, each
//!   step, not only a ballot; the talker alone picks (small talk is read-only on the others' screens) and the consequential lines
//!   are marked (`:v`) so the vote is expected. A consequential line (`consequential`: a fragment, a Say Once line, a line that
//!   opens a branch of choices) chosen by the holder while the vote would have more than one voter goes to a party vote (vote.rs,
//!   ranked choice, a window that scales with what there is to read (`VoteWindow`, 12-45 s), its tie-break, then the dice) instead
//!   of being said: the menu's lines are the ballot, the
//!   proposer's first. The voters are the participants; with the campaign's vote pause `all` (pause.rs, the default) every player
//!   in the campaign (`everyone`): they are all paused for it. The NPC says the winner once on every screen and its fragment runs
//!   once (the decision is a server request of its own, run once). Small talk is said at once (no vote, no wait), and so is
//!   everything when the player is alone. A participant who walks out of `PARTY_LEAVE` mid-vote keeps their ranking (vote.rs
//!   `leave`) and is no longer waited for. **A goodbye mid-vote** (design, 11-16): a decision is always made. The holder's goodbye,
//!   or their leaving the game for good, takes them out of the vote (their ranking counts) and waits (`Leaving`, answered
//!   `voting`): the others decide, the line is said once on every screen, then the conversation ends. A read-along participant's
//!   goodbye takes them out of the party and the vote at once. The last voter leaving resolves the vote by the rankings cast (no
//!   ranking at all: the dice), never cancels it.
//!
//! ModEvents in `shieldkin.dlg`, answered here and never relayed:
//!   game -> server  talk "<pid> <seq> <npc ref>"  |  choose "<pid> <seq> <conv> <topic>"  |  bye "<pid> <seq> <conv>"
//!                   open "<pid> <conv>"   (the holder's game shows the conversation, its menu up; idempotent, no answer. A granted
//!                                          conversation shown by no open, choice or goodbye in UNOPENED_SECS is ended: `tick_unopened`)
//!   server -> games ready ""                                      (to a joining game: this server decides conversations)
//!                   talking "<npc> <conv> <holder id>"            (to all: the NPC is in this conversation)
//!                   line "<conv> <step> <npc> <topic> <info>[ v<vote>]" (to all: the NPC says this line; v: the party voted it)
//!                   menu "<conv> <step> <topic>:<info>[:h][:v] ..." (to the talker, and a party conversation's participants: the
//!                                                                  read-along; :h = shown invisibly, :v = choosing it opens a party vote)
//!                   voting "<seq> <conv> <vote id>"               (to the chooser: put to the party's vote, nothing said yet; to
//!                                                                  a holder's goodbye mid-vote: it waits for the decision)
//!                   end "<conv> <npc>"                             (to all: over; the NPC is free)
//!                   busy "<seq> <npc> <holder id>" | refused "<seq> <why>"   (to the asker)

use sk_sim::ai::conditions::{CondEnv, Unsupported};
use crate::vote::{Step, Vote};
use sk_sim::ai::dialogue::{info_flag, Dialogue, GameDate, Stamp, State, Teller, TopicInfoEvent};
use sk_sim::ai::talk::{Ctx, Out as TOut, Talks, Who};
use sk_sim::rng::{stream, Rolls};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub const NS: &str = "shieldkin.dlg";

/// (r621) `SK_TALKED_FACT` (default on; 0: off, GetTalkedToPC reads what the server doesn't know as before): the campaign's talked-to
/// set (`State::talked`, set when the server grants a conversation) is handed to the conditions (the story's ModelEnv, the schedule's).
pub fn talked_fact_on() -> bool {
    match TALKED_FACT.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => std::env::var("SK_TALKED_FACT").map_or(true, |v| v != "0"),
    }
}
static TALKED_FACT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// (tests) force `talked_fact_on` (None: the environment's).
pub fn set_talked_fact(v: Option<bool>) {
    TALKED_FACT.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}
/// fAIInDialogueModeWithPlayerDistance (Skyrim.esm 500; docs/re/INTERACTION.md 4): beyond it the engine takes a speaker out
/// of dialogue mode with the player, so a Talk from farther than that (both positions known, the same space) is no
/// conversation the game could hold: refused `far` (a modified client's reach).
pub const DIALOGUE_DISTANCE: f32 = 500.0;

pub fn too_far(player: [f32; 3], npc: [f32; 3]) -> bool {
    beyond(player, npc, DIALOGUE_DISTANCE)
}

/// `SK_TALK_KEPT_PLACE` (default on; 0: off). An NPC no server driver has is measured, for a Talk's reach and for who is in its
/// conversation, where the server keeps it (norun.rs `Kept`), which is what every game is shown. Off: the server has no place for it and
/// the reach is not checked. A game's report is never asked, on or off (r928: deference row main::talk::owner-place removed; before,
/// rounds 224 and 256 fell back to the reporting game's place).
pub fn kept_place_on() -> bool {
    std::env::var("SK_TALK_KEPT_PLACE").map_or(true, |v| v.trim() != "0") // (r928, 12-21)
}

/// (r1129, 12-29) `SK_TALK_OWN_PLACE` (default on; `0` off: as before, the talker's place stands in for the speaker's when the two
/// disagree): a conversation is where the server has its speaker. Leg 06 (batch-1229-1635): Iddra in the inn, her greet held by a player
/// outside: the talk was "outside", and the two players beside her were no part of it.
pub fn own_place_on() -> bool {
    std::env::var("SK_TALK_OWN_PLACE").map_or(true, |v| v.trim() != "0") // (r1129, 12-29) default on; 0: off
}
/// (r1129, 12-29) `SK_TALK_LEFT_ENDS` (default on; `0` off): a conversation whose holder is in another space than its speaker ends after
/// LEFT_SECS, as the engine closes the menu of a player who loads elsewhere. Before, the holder never left it by the server's rules.
pub fn left_ends_on() -> bool {
    std::env::var("SK_TALK_LEFT_ENDS").map_or(true, |v| v.trim() != "0") // (r1129, 12-29) default on; 0: off
}
/// (r1129, 12-29) `SK_TALK_IDLE_ENDS` (default on; `0` off): a conversation that has not moved on for IDLE_SECS while another player stands
/// at the speaker waiting ends, so that the next player can talk. A CO-OP RULE, not the engine's (it has one player).
pub fn idle_ends_on() -> bool {
    std::env::var("SK_TALK_IDLE_ENDS").map_or(true, |v| v.trim() != "0") // (r1129, 12-29) default on; 0: off
}
/// (r1148, 12-29) `SK_VOTE_ENDS_FOR_ALL` (default on; `0` off: as before, a voter out of the vote with no ballot cast is told nothing more):
/// whoever was sent a party vote is told how it goes on and ends, wherever they stand by then. Suite dialoguenet, 0003F880: the server
/// got a body for Arngeir while the party voted, the two mates were out of the vote before they had ranked, and their boxes stayed open.
pub fn vote_ends_for_all_on() -> bool {
    std::env::var("SK_VOTE_ENDS_FOR_ALL").map_or(true, |v| v.trim() != "0") // (r1148, 12-29) default on; 0: off
}
/// (r1129) A holder this long in another space than the speaker has left (a cell load's report can lag the speaker's own move).
pub const LEFT_SECS: f64 = 5.0;
/// (r1129) No choice and no new line this long, a mate at the speaker all the while. Longer than the longest line said.
pub const IDLE_SECS: f64 = 90.0;
/// (r1129) How near a waiting mate stands to the speaker (the talk reach, ~200).
pub const IDLE_NEAR: f32 = 200.0;

/// (r1129) Where a conversation's speaker is, for a decision. `on` (`own_place_on`): the server's own place (`server`), and the talker's only
/// when the server has none at all. Off: `known` (the regions' and the kept place), replaced by the talker's where they disagree.
pub fn speaker_place(on: bool, server: Option<(u32, [f32; 3])>, known: Option<(u32, [f32; 3])>, talker: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
    if on {
        return server.or(talker);
    }
    match (known, talker) {
        (Some((ks, kp)), Some((ts, tp))) if (ks != 0 && ts != 0 && ks != ts) || beyond(kp, tp, PARTY_LEAVE) => talker,
        (Some(k), _) => Some(k),
        (None, t) => t,
    }
}

/// (r1129) Is a player at `p` by the speaker at `at`, within `r`? In one space: `on`, a space not known (0) is not the speaker's.
pub fn by_speaker(on: bool, p: (u32, [f32; 3]), at: (u32, [f32; 3]), r: f32) -> bool {
    (p.0 == at.0 || (!on && (p.0 == 0 || at.0 == 0))) && !beyond(p.1, at.1, r)
}

pub fn beyond(a: [f32; 3], b: [f32; 3], r: f32) -> bool {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > r * r
}

/// mq-run round 127 (the talk gate by the server's word): the engine talks to no one "hostile and fighting" (TESNPC::Activate,
/// docs/re/INTERACTION.md 4). The server's word for that is its own fight (fights.rs): a live foe it fights in a group that holds
/// the asker. Only the asker's: a foe of a mate is not a foe of ours (the thief-only rule: an NPC is angry at the player who did the
/// deed). A game's own hostility is not asked (client Talk.cpp's `[Experimental] TalkPartyWord`). `SK_TALK_FOE_WORD=0`: not refused.
pub fn foe_of_asker(fights_party: bool, group: &[u16], asker: u16) -> bool {
    fights_party && group.contains(&asker)
}

/// A party conversation's participants: the players this near the NPC when it opens. The engine's own dialogue distance
/// (fAIInDialogueModeWithPlayerDistance): a player farther away could not be in the conversation in their own game either.
pub const PARTY_RADIUS: f32 = DIALOGUE_DISTANCE;
/// A participant this far from the NPC has left the conversation (half again the radius: a step back is not leaving).
pub const PARTY_LEAVE: f32 = DIALOGUE_DISTANCE * 1.5;
/// A dialogue vote's shortest window (the fixed 12 s it had until 11-16): a one-line ballot after a one-response line. Longer
/// ballots get more (`VoteWindow`). Everyone locking in ends it at once, whatever its length.
pub const PARTY_VOTE_SECONDS: f64 = 12.0;
/// Its tie-breaker round's shortest window: only the tied lines are left, so less to read.
pub const PARTY_TIEBREAK_SECONDS: f64 = 8.0;

/// How long a party conversation's vote stays open: long enough to read what has to be read (design, 11-16: "I worry 12 seconds isn't
/// enough if there's multiple lines of dialog to read or options"). The server decides it and sends it to every game with the ballot
/// (kVoteOpen's seconds; a late joiner gets the time left), so every screen counts down the same window.
///
///   window = base + per_option x options + words / words_per_second, then clamped to [floor, cap]
///
/// - `options`: the story's lines on the ballot (not "Roll the dice", which is always there and two words).
/// - `words`: the options' text plus the NPC's line just said (the context the choice answers). The catalogue carries no text yet
///   (dialogue.txt has each info's response count, not its words), so each option counts `OPTION_WORDS` (Skyrim's player prompts run
///   4-12 words) and each response of the NPC's line `RESPONSE_WORDS` (one subtitle) until it does.
/// - `words_per_second` 3.0 (180 wpm): an unhurried reader (adult silent reading is 200-250 wpm), slower for a VR headset's
///   subtitles and a second language. `per_option` 1.5 s: weighing a choice and ranking it on the wand. `base` 4 s: the ballot box
///   opening and being found.
/// - floor 12 s (the old fixed window: a short ballot is no slower than before), cap 45 s (the whole campaign is paused for it: a
///   story choice's long vote is 60 s, and a menu should never freeze longer than most of that).
///
/// Examples (the default numbers): one line after a one-response line 4 + 1.5 + 20/3 = 12.2 s; three lines after
/// a one-response line 4 + 4.5 + 36/3 = 20.5 s (MQ202 Brynjolf's branch follows a two-response line: 24.5 s); six lines after a three-response line 4 + 9 + 84/3 = 41 s. The tie-breaker
/// re-reads only the tied lines (no NPC line), with the floor `PARTY_TIEBREAK_SECONDS`.
/// Flags: `--party-vote-floor S`, `--party-vote-cap S`, `--party-vote-wpm N` (main.rs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoteWindow {
    pub base: f64,
    pub per_option: f64,
    pub words_per_second: f64,
    pub floor: f64,
    pub tiebreak_floor: f64,
    pub cap: f64,
}

pub const OPTION_WORDS: usize = 8;
pub const RESPONSE_WORDS: usize = 12;

impl Default for VoteWindow {
    fn default() -> Self {
        VoteWindow { base: 4.0, per_option: 1.5, words_per_second: 3.0, floor: PARTY_VOTE_SECONDS, tiebreak_floor: PARTY_TIEBREAK_SECONDS, cap: 45.0 }
    }
}

impl VoteWindow {
    fn raw(&self, options: usize, words: usize) -> f64 {
        self.base + self.per_option * options as f64 + words as f64 / self.words_per_second.max(0.1)
    }
    /// A vote's window: `options` lines on the ballot (the dice not counted), `words` to read (theirs and the NPC's line).
    pub fn seconds(&self, options: usize, words: usize) -> f64 {
        self.raw(options, words).clamp(self.floor, self.cap.max(self.floor))
    }
    /// The tie-breaker's: only the tied lines to re-read.
    pub fn tiebreak(&self, options: usize, words: usize) -> f64 {
        self.raw(options, words).clamp(self.tiebreak_floor, self.cap.max(self.tiebreak_floor))
    }
}

/// The words a ballot's lines and the NPC's line just said ask a player to read (estimated: `VoteWindow`).
pub fn ballot_words(d: &Dialogue, options: usize, said: Option<u32>) -> usize {
    options * OPTION_WORDS + said.and_then(|i| d.infos.get(&i)).map_or(0, |i| i.responses as usize * RESPONSE_WORDS)
}
/// Party vote ids start here (main.rs numbers its own story votes from 1).
pub const VOTE_ID_BASE: u32 = 0x4000_0000;
/// The sequence numbers of a vote's decision (the server's own request in the holder's name; games count from far lower).
const DECIDED_SEQ: u32 = 0xF000_0000;
/// The sequence numbers of the goodbye the server says for a holder who left the game mid-vote (after the decision).
const GONE_SEQ: u32 = 0xE000_0000;
/// The sequence numbers of the goodbye the server says for a granted conversation its holder never opened (`tick_unopened`).
const UNOPENED_SEQ: u32 = 0xD000_0000;
/// The sequence numbers of the conversations the server starts itself: an NPC's forced greet (forcegreet.rs), in the greeted player's name.
const GREET_SEQ: u32 = 0xC000_0000;
/// (r1129) the sequence numbers of the goodbye the server says for a holder who left or stands idle (`tick_stuck`)
const STUCK_SEQ: u32 = 0x9000_0000;
/// (round 137) the sequence numbers of the server's idle Hellos (hello.rs): never a game's
const HELLO_SEQ: u32 = 0xB000_0000;
/// (r899) the sequence numbers of the server's barks (barks.rs): never a game's
const BARK_SEQ: u32 = 0xA000_0000;
/// A granted conversation whose holder's game has not shown it (no `open`, no choice, no goodbye) this long is ended by the server.
/// The talker's own game says bye after its 5 s grant bound (client/src/PuppetRules.h kGrantedCap) or its 6 s menu wait; this is the
/// backstop for a game that lost track of it (batch-1117-0543: Freya's game held Orgnar unopened for the whole scene).
pub const UNOPENED_SECS: f64 = 20.0;
/// A vote result naming no option (the conversation ended first): the games show its summary instead.
pub const NO_OPTION: usize = 255;

/// A line the party decides together: it runs a fragment (how a line sets a stage or changes the world), it is Say Once (used up
/// for the whole party: the dialogue state is the campaign's), or it opens a branch of choices (the menu that follows replaces
/// the one the party sees). Anything else is small talk: repeatable and changing nothing, the asker's alone.
pub fn consequential(d: &Dialogue, info: u32) -> bool {
    let Some(i) = d.infos.get(&info) else { return false };
    i.fragment.as_ref().is_some_and(|f| f.begin.is_some() || f.end.is_some()) || i.flags & info_flag::SAY_ONCE != 0 || !i.choices.is_empty()
}

/// (mq-run round 137) The idle Hellos the server says itself: an info that carries a Begin or End fragment (a story greeting: how a
/// Hello sets a stage, MQ102A 60). Ambient hellos (no fragment) stay each game's own engine's.
pub fn hello_in_scope(d: &Dialogue, info: u32) -> bool {
    d.infos.get(&info).is_some_and(|i| i.fragment.as_ref().is_some_and(|f| f.begin.is_some() || f.end.is_some()))
}

/// What main.rs sends for a party conversation's vote (encoded there as the story votes' kVoteOpen / kVoteStatus / kVoteResult).
#[derive(Debug, Clone, PartialEq)]
pub enum VoteNote {
    Open { to: Vec<u16>, id: u32, question: String, options: Vec<String>, candidates: Vec<usize>, seconds: f32, tiebreak: bool },
    Status { to: Vec<u16>, id: u32, seconds: f32, locked: Vec<u16>, voters: u16 },
    Result { to: Vec<u16>, id: u32, option: usize, by_dice: bool, summary: String },
}

#[derive(Debug, Clone)]
struct TalkVote {
    vote: Vote,
    /// option k -> the topic it says (the dice, last, has none)
    topics: Vec<u32>,
    last_status: f64,
    /// (r1148) everyone who was sent this vote (`SK_VOTE_ENDS_FOR_ALL`; empty when off)
    told: BTreeSet<u16>,
}

/// The holder's goodbye (or their leaving the game for good) while the party votes: it waits for the decision. The holder is out of
/// the vote (their ranking counts, as a walk-away's), the party's line is said once, then the conversation ends as the goodbye would
/// have ended it (design, 11-16: "a goodbye should remove them from the voting sequence. A decision always needs to be made in a
/// conversation. The vote should continue as planned.").
#[derive(Debug, Clone)]
struct Leaving {
    pid: String,
    seq: u32,
}

/// The NPC a `talk` payload names (to check the reach before it is queued).
/// (mq-run round 217) The topics whose success line pays the speaker from the player's gold (its fragment calls
/// FavorDialogueScript.Bribe: GetBribeAmount, then the player's RemoveItem(Gold001) and the speaker's AddItem). Riften's north gate
/// guard's "bribe" choice, DialogueRiftenGateNorthBranchTopic04 000E66B5 (info 000E66CB, TIF__000E66CB Fragment_1: Bribe, then
/// SetStage(DialogueRiftenGateGuards, 30)). The server's VM reads the gold from its own model (none: Bribe does nothing) and a story
/// RemoveItem from the player is dropped (story.rs `route_of`), so the gate would open for free and no game would pay: refused
/// until a payment path takes it once from the one who pays. SK_BRIBE_REFUSED=0: served as before.
pub const BRIBE_TOPICS: &[u32] = &[0x000E_66B5];

pub fn unpaid_bribe(topic: u32) -> bool {
    BRIBE_TOPICS.contains(&topic) && std::env::var("SK_BRIBE_REFUSED").map_or(true, |v| v != "0")
}

pub fn talk_target(name: &str, payload: &str) -> Option<(u32, String)> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    match (name, t.as_slice()) {
        ("talk", [_, seq, npc, ..]) => Some((hex(npc)?, seq.to_string())),
        _ => None,
    }
}

/// (mq-run round 149) A Talk with a person the story made at run time (a quest alias's actor: MQ303's gatekeeper, alias 2, seated by
/// the lever). Every game's engine made its own copy under its own FF id, which the server does not know, so the game names it by the
/// running quests' aliases that hold it, `alias=QQQQQQQQ.N[,QQQQQQQQ.N...]` (server quest ids), in the game's order. -> those (quest,
/// alias) pairs (at most 8); empty for any other request.
pub fn talk_aliases(name: &str, payload: &str) -> Vec<(u32, i32)> {
    if name != "talk" {
        return Vec::new();
    }
    let Some(list) = payload.split_whitespace().find_map(|x| x.strip_prefix("alias=")) else { return Vec::new() };
    list.split(',')
        .filter_map(|qa| {
            let (q, a) = qa.split_once('.')?;
            Some((hex(q)?, a.parse::<i32>().ok().filter(|&a| a >= 0)?))
        })
        .take(8)
        .collect()
}

/// The Talk request with its person named by the server's own reference (the third word); the rest as it came.
pub fn with_npc(payload: &str, npc: u32) -> String {
    payload
        .split_whitespace()
        .enumerate()
        .map(|(i, w)| if i == 2 { format!("{npc:08X}") } else { w.to_string() })
        .collect::<Vec<_>>()
        .join(" ")
}
const MAX_PID: usize = 64;

/// An answer for the games: `to` None = every game.
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: Option<u16>,
    pub name: &'static str,
    pub payload: String,
}

/// A fragment the server's VM must run (in this order, before the answers are sent).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frag {
    pub info: u32,
    pub speaker: u32,
    pub end: bool,
}

#[derive(Debug, Clone)]
enum Kind {
    Talk { npc: u32 },
    Choose { conv: u32, topic: u32 },
    Bye { conv: u32 },
    /// A party vote's decision: the holder's conversation says `topic` (the server's own request, run once).
    Decide { conv: u32, topic: u32, vote: u32 },
    /// (mq-run round 137) `npc`'s idle Hello to the player on the request's connection (hello.rs decided the NPC greets now)
    Hello { npc: u32 },
    /// (r899) `npc`'s bark of (category, subtype) (barks.rs decided it may speak now), its conditions read with the request's player
    Bark { npc: u32, category: u8, subtype: u16 },
}

#[derive(Debug, Clone)]
struct Req {
    conn: u16,
    pid: String,
    seq: u32,
    kind: Kind,
}

#[derive(Default)]
pub struct TalkServer {
    talks: Talks,
    teller: Teller,
    batch: Vec<Req>,
    /// connection -> pid (the last request from it)
    pids: BTreeMap<u16, String>,
    state_file: Option<PathBuf>,
    rolls_n: u64,
    pub seed: u64,
    pub requests: u64,
    pub lines: u64,
    pub busy: u64,
    pub repeats: u64,
    pub unsupported: BTreeMap<u16, u64>,
    /// Condition function -> how often a topic or greeting candidate was left out because its pick reads it (sk-sim talk.rs
    /// `Out::Dropped`); the conversation went on with what is known.
    pub dropped: BTreeMap<u16, u64>,
    /// The left-out records of the last flush, (function, the record that held it): the lab reads them.
    pub dropped_last: Vec<(u16, u32)>,
    /// NPC reference -> the package it runs in the game that asked to talk to it (a talk's `pkg=`; 0 none)
    pub reported_packages: BTreeMap<u32, u32>,
    /// (round 149) the server's reference of a person the story made at run time -> the (quest, alias) a game named it by (a talk's
    /// `alias=`): each `talking` about it carries `@QQQQQQQQ.N`, so every game shows the conversation on its own copy.
    pub alias_named: BTreeMap<u32, (u32, i32)>,
    /// Party conversations (`--party-talk`).
    pub party_talk: bool,
    /// NPC -> the players within PARTY_RADIUS of it now (main.rs sets it before a flush): a conversation that opens takes them.
    pub nearby: BTreeMap<u32, BTreeSet<u16>>,
    /// Every player in the campaign, when its vote pause is `all` (pause.rs): a party vote is theirs, not only the participants'.
    pub everyone: Option<BTreeSet<u16>>,
    /// The server's clock (seconds) for the votes (main.rs keeps it current).
    pub clock: f64,
    /// (round 210) Log, when a player talks to an NPC, each story line that NPC speaks (a running quest's info with a fragment) whose
    /// conditions are false now, with every condition's seen and needed value (`SK_DLG_WHY=0` off). Rate-limited per (NPC, info).
    pub why_lines: bool,
    why_at: BTreeMap<(u32, u32), std::time::Instant>,
    /// conversation -> its participants (the holder among them)
    parties: BTreeMap<u32, BTreeSet<u16>>,
    /// conversation -> its open vote
    votes: BTreeMap<u32, TalkVote>,
    /// conversation -> the holder's goodbye that waits for its vote's decision
    leaving: BTreeMap<u32, Leaving>,
    /// How long a vote stays open (`VoteWindow`; main.rs sets it from the flags).
    pub window: VoteWindow,
    votes_run: u32,
    /// (pid, seq) -> the answer a choice put to the vote had (a repeat gets it again)
    vote_seen: BTreeMap<(String, u32), Vec<Out>>,
    notes: Vec<VoteNote>,
    pub votes_opened: u64,
    pub votes_decided: u64,
    /// conversation -> when the server first saw it granted and not yet shown in its holder's game (`tick_unopened`)
    unopened: BTreeMap<u32, f64>,
    /// conversations shown in their holder's game (`open`, or a choice or goodbye in it), or already released unopened
    shown: BTreeSet<u32>,
    /// (mq-run round 294) conversations in which a player's line was picked (a choice said, or the party's decision)
    picked: BTreeSet<u32>,
    /// (mq-run round 294) conversations that ended with no player line picked (`TOut::End` with no `picked`), read once by the
    /// caller (`take_silent_end`): a forced greet's conversation that ends so greets again (main.rs, `SK_GREET_SILENT_END`)
    silent_ends: BTreeSet<u32>,
    /// (mq-run round 301, `SK_BYE_WHY`) why the holder's game ended a conversation (`byewhy <pid> <conv> <why>`, sent before its
    /// `bye`), read once by the caller after the `end` (`take_end_why`)
    bye_why: BTreeMap<u32, ByeWhy>,
    pub released_unopened: u64,
    /// (r1129) conversation -> since when its holder has been in another space than the speaker (`tick_stuck`)
    left_since: BTreeMap<u32, f64>,
    /// (r1129) conversations whose holder was seen in the speaker's space, and the greets the server started (NPC -> the player greeted):
    /// only of these can a holder have left. A player's own Talk with someone the server has elsewhere is a disagreement on a place, and
    /// ending it would lose the talk
    together: BTreeSet<u32>,
    greeted: BTreeMap<u32, u16>,
    /// (r1129) conversation -> (its step, since when it stands there with a mate waiting at the speaker)
    idle_since: BTreeMap<u32, (u32, f64)>,
    pub ended_stuck: u64,
    /// forced greets started (forcegreet.rs), the sequence numbers' counter
    pub greets: u32,
    /// mq-run round 127: a Talk with an actor that cannot talk to the player (CondEnv::talks_to_player false: a chicken) is
    /// refused `no-dialogue`, as the engine has no conversation with it. True (`SK_TALK_RACE_GATE=0`): asked as before.
    pub talk_any_race: bool,
    /// Talks refused because the actor cannot talk (`talk_any_race` off)
    /// (round 217) bribe choices refused (`unpaid_bribe`)
    pub bribes_refused: u64,
    pub no_dialogue: u64,
    /// (round 137) idle Hellos asked (hello.rs), and what each did at the last flushes: (NPC, the outcome), taken by hello.rs
    pub hellos: u32,
    pub hello_results: Vec<(u32, sk_sim::ai::talk::Hello)>,
    /// story Hellos the server said
    pub hellos_said: u64,
    /// (r898, SK_SERVER_BARKS) of those, ambient Hellos (no fragment) the server said for every game
    pub barks_said: u64,
    /// (r899) barks asked (barks.rs) and what each did at the last flushes, taken by main.rs: (NPC, category, subtype, the line said
    /// as (topic, info); None: no info passed, or a condition the server does not serve: not said)
    pub bark_asks: u32,
    pub bark_results: Vec<(u32, u8, u16, Option<(u32, u32)>)>,
    /// (r899) barks not decided because a condition reads what the server cannot judge (counted, never guessed)
    pub barks_undecided: u64,
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

impl TalkServer {
    /// The engine's dialogue state the conversations read (said, used, said recently): the dialogue lab marks a Say Once line said.
    pub fn dialogue_state_mut(&mut self) -> &mut sk_sim::ai::dialogue::State {
        &mut self.talks.st
    }
}

/// (mq-run round 301) Why a holder's game ended its conversation (`byewhy`): the player chose to (a goodbye, a line, a button), the
/// engine closed the menu by itself (no topic, no input: batch-1203-1207's greet at MQ302 120 found no line on the host's 110), or
/// the game lost the NPC (unloaded, disabled).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByeWhy {
    Goodbye,
    Engine,
    Lost,
}

impl ByeWhy {
    pub fn parse(s: &str) -> Option<ByeWhy> {
        match s {
            "goodbye" => Some(ByeWhy::Goodbye),
            "engine" => Some(ByeWhy::Engine),
            "lost" => Some(ByeWhy::Lost),
            _ => None,
        }
    }
}

impl TalkServer {
    /// (mq-run round 301) Why conversation `conv`'s holder ended it (its game's `byewhy`), asked once after its `end` went out.
    pub fn take_end_why(&mut self, conv: u32) -> Option<ByeWhy> {
        self.bye_why.remove(&conv)
    }

    /// (mq-run round 294) Whether conversation `conv` ended with no player line picked in it (asked once, after its `end` went out).
    pub fn take_silent_end(&mut self, conv: u32) -> bool {
        self.silent_ends.remove(&conv)
    }

    /// `state_file`: the campaign's dialogue state (restored now if it exists).
    pub fn new(state_file: Option<PathBuf>, seed: u64) -> TalkServer {
        let talk_any_race = std::env::var("SK_TALK_RACE_GATE").is_ok_and(|v| v == "0");
        let why_lines = std::env::var("SK_DLG_WHY").map_or(true, |v| v != "0");
        let mut t = TalkServer { state_file, seed, talk_any_race, why_lines, ..Default::default() };
        if let Some(text) = t.state_file.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            t.talks.st = parse_state(&text);
        }
        t
    }

    pub fn state(&self) -> &State {
        &self.talks.st
    }

    /// A game's event: requests wait for `flush` (a tie in one pump is broken by hash, not arrival).
    pub fn on_event(&mut self, conn: u16, name: &str, payload: &str) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let pid_ok = |p: &str| !p.is_empty() && p.len() <= MAX_PID && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let req = match (name, t.as_slice()) {
            ("talk", [pid, seq, npc, rest @ ..]) if pid_ok(pid) => {
                // `pkg=<form>`: the package the NPC runs in the asking game (an NPC the server doesn't drive runs in the games:
                // what GetAllowWorldInteractions reads); 0 = none
                if let (Some(n), Some(pk)) = (hex(npc), rest.iter().find_map(|x| x.strip_prefix("pkg=")).and_then(hex)) {
                    self.reported_packages.insert(n, pk);
                }
                (pid, seq.parse().ok(), hex(npc).map(|npc| Kind::Talk { npc }))
            }
            ("choose", [pid, seq, conv, topic]) if pid_ok(pid) => (pid, seq.parse().ok(), conv.parse().ok().zip(hex(topic)).map(|(conv, topic)| Kind::Choose { conv, topic })),
            ("bye", [pid, seq, conv]) if pid_ok(pid) => (pid, seq.parse().ok(), conv.parse().ok().map(|conv| Kind::Bye { conv })),
            ("byewhy", [pid, conv, why]) if pid_ok(pid) => {
                // (mq-run round 301) the holder's reason, before its bye (no answer; an older client never sends it: a goodbye)
                if let (Ok(conv), Some(why)) = (conv.parse::<u32>(), ByeWhy::parse(why)) {
                    if self.talks.convs.values().any(|c| c.id == conv && c.who.pid == *pid) {
                        println!("dlg: conversation {conv}: its holder's game ends it: {why:?}");
                        self.bye_why.insert(conv, why);
                    }
                }
                return;
            }
            ("open", [pid, conv]) if pid_ok(pid) => {
                // the holder's game shows the conversation (its menu is up): it is no longer waiting to open (idempotent, no answer)
                if let Ok(conv) = conv.parse::<u32>() {
                    if self.talks.convs.values().any(|c| c.id == conv && c.who.pid == *pid) {
                        self.shown.insert(conv);
                        self.unopened.remove(&conv);
                    }
                }
                return;
            }
            _ => return,
        };
        if let (pid, _, Some(Kind::Choose { conv, .. } | Kind::Bye { conv })) = &req {
            if self.talks.convs.values().any(|c| c.id == *conv && c.who.pid == **pid) {
                self.shown.insert(*conv); // (the holder's choice or goodbye in it: shown, or ending anyway)
                self.unopened.remove(conv);
            }
        }
        if let (pid, Some(seq), Some(kind)) = req {
            self.requests += 1;
            self.pids.insert(conn, pid.to_string());
            self.batch.push(Req { conn, pid: pid.to_string(), seq, kind });
        }
    }

    /// An NPC's forced greet (forcegreet.rs: its ForceGreet package chose this player): the server opens the conversation itself, in the
    /// player's name, as a Talk from it would be (the greeting, its fragments, every game told), decided at the next flush. Nothing when the
    /// NPC is in a conversation or one is asked of it, or the player holds one already: false.
    pub fn force_greet(&mut self, conn: u16, pid: &str, npc: u32) -> bool {
        let busy = self.talks.convs.contains_key(&npc)
            || self.talks.convs.values().any(|c| c.who.pid == pid)
            || self.batch.iter().any(|r| matches!(r.kind, Kind::Talk { npc: n } if n == npc) || r.pid == pid);
        if busy || pid.is_empty() {
            return false;
        }
        self.greets = self.greets.wrapping_add(1);
        self.requests += 1;
        self.pids.insert(conn, pid.to_string());
        self.greeted.insert(npc, conn);
        self.batch.push(Req { conn, pid: pid.to_string(), seq: GREET_SEQ.wrapping_add(self.greets), kind: Kind::Talk { npc } });
        true
    }

    /// (mq-run round 137) An NPC's idle Hello to the player on `conn` (hello.rs: within fAIMinGreetingDistance, its greeting timer run
    /// out): decided at the next flush (`Talks::hello`: the Story Manager's Hello; a story one, with a fragment, is said to every game and
    /// its fragments run here). Nothing when the NPC is in a conversation or one is asked of it: false.
    pub fn hello(&mut self, conn: u16, pid: &str, npc: u32) -> bool {
        let busy = self.talks.convs.contains_key(&npc) || self.batch.iter().any(|r| matches!(r.kind, Kind::Talk { npc: n } | Kind::Hello { npc: n } if n == npc));
        if busy || pid.is_empty() {
            return false;
        }
        self.hellos = self.hellos.wrapping_add(1);
        self.batch.push(Req { conn, pid: pid.to_string(), seq: HELLO_SEQ.wrapping_add(self.hellos), kind: Kind::Hello { npc } });
        true
    }

    /// (r899) `npc` barks a (category, subtype) line near the player on `conn` (barks.rs: its gate passed): decided at the next flush
    /// (`Talks::bark`: the Story Manager's pick, said to every game as a `Show`). Nothing when the NPC is in a conversation or one is
    /// asked of it, or it has a bark asked already: false.
    pub fn bark(&mut self, conn: u16, pid: &str, npc: u32, category: u8, subtype: u16) -> bool {
        let busy = self.talks.convs.contains_key(&npc) || self.batch.iter().any(|r| matches!(r.kind, Kind::Talk { npc: n } | Kind::Hello { npc: n } | Kind::Bark { npc: n, .. } if n == npc));
        if busy || pid.is_empty() {
            return false;
        }
        self.bark_asks = self.bark_asks.wrapping_add(1);
        self.batch.push(Req { conn, pid: pid.to_string(), seq: BARK_SEQ.wrapping_add(self.bark_asks), kind: Kind::Bark { npc, category, subtype } });
        true
    }

    /// Is the player (by pid) in a conversation now, or about to be?
    pub fn holds(&self, pid: &str) -> bool {
        self.talks.convs.values().any(|c| c.who.pid == pid) || self.batch.iter().any(|r| r.pid == pid && matches!(r.kind, Kind::Talk { .. }))
    }

    /// The (connection, NPC) pairs the next flush reads the world for: the pending talks and the open conversations.
    pub fn talk_pairs(&self) -> Vec<(u16, u32)> {
        let mut v: Vec<(u16, u32)> = self.batch.iter().filter_map(|r| if let Kind::Talk { npc } | Kind::Hello { npc } | Kind::Bark { npc, .. } = r.kind { Some((r.conn, npc)) } else { None }).collect();
        v.extend(self.talks.convs.values().map(|c| (c.who.conn, c.npc)));
        v.sort_unstable();
        v.dedup();
        v
    }

    /// (r921) The open conversations: each NPC and the connection (the player id) that holds it. looks.rs: the NPC looks at and turns to
    /// its speaker on every screen.
    pub fn holders(&self) -> BTreeMap<u32, u16> {
        self.talks.convs.values().map(|c| (c.npc, c.who.conn)).collect()
    }

    pub fn pid_of(&self, conn: u16) -> Option<String> {
        self.pids.get(&conn).cloned()
    }

    pub fn pending(&self) -> bool {
        !self.batch.is_empty()
    }

    fn key(r: &Req) -> String {
        match r.kind {
            Kind::Talk { npc } => format!("{npc:08X}\n{}", r.pid),
            Kind::Hello { npc } => format!("hello{npc:08X}\n{}", r.pid),
            Kind::Bark { npc, category, subtype } => format!("bark{npc:08X}.{category}.{subtype}\n{}", r.pid),
            Kind::Choose { conv, .. } | Kind::Bye { conv } | Kind::Decide { conv, .. } => format!("conv{conv}\n{}", r.pid),
        }
    }

    /// Keeps the Story Manager's running list current: quests that stopped leave it, newly running ones join (in form
    /// order: the engine's is start-up completion order, which the server's model does not record).
    fn sync_teller(&mut self, d: &Dialogue, running: &[u32]) {
        let have: BTreeSet<u32> = self.teller.running.iter().copied().collect();
        let now: BTreeSet<u32> = running.iter().copied().collect();
        let stopped: Vec<u32> = have.difference(&now).copied().collect();
        let started: Vec<u32> = running.iter().copied().filter(|q| !have.contains(q)).collect();
        if !stopped.is_empty() || !started.is_empty() {
            self.teller.update(d, &stopped, &started);
        }
    }

    /// Resolves the pump's requests: (fragments to run first, in order; answers to send).
    ///
    /// `on_fragment`: runs a line's fragment at the moment its event happens, as the engine does, so that what follows (an
    /// invisible-Continue chain, the next menu) is decided against the world the fragment left. With it the fragments are
    /// not returned (they have run); without it they are returned to be run after the answers, and a chain is decided
    /// against the world as it was before any of them.
    pub fn flush(&mut self, d: &Dialogue, running: &[u32], env: &dyn CondEnv, now: GameDate, on_fragment: Option<&dyn Fn(Frag)>) -> (Vec<Frag>, Vec<Out>) {
        self.flush_as(d, running, env, now, on_fragment, None)
    }

    /// As `flush`; `asker` is told which game's request is decided next (the player the conditions read is its).
    pub fn flush_as(&mut self, d: &Dialogue, running: &[u32], env: &dyn CondEnv, now: GameDate, on_fragment: Option<&dyn Fn(Frag)>, asker: Option<&dyn Fn(u16)>) -> (Vec<Frag>, Vec<Out>) {
        let mut batch = std::mem::take(&mut self.batch);
        batch.sort_by_key(|r| (fnv(&Self::key(r)), r.conn, r.seq));
        self.sync_teller(d, running);
        let mut frags = Vec::new();
        let mut outs = Vec::new();
        let before = self.talks.st.clone();
        self.dropped_last.clear();
        for r in batch {
            if let Some(a) = asker {
                a(r.conn);
            }
            let who = Who { pid: r.pid.clone(), conn: r.conn, player_ref: crate::papyrus::model::PLAYER_REF };
            self.rolls_n += 1;
            let mut rolls = Rolls { seed: self.seed, entity: 0x0D1A_0000, stream: stream::AI, tick: self.rolls_n, n: 0 };
            let hook = on_fragment.map(|f| move |info: u32, speaker: u32, ev: TopicInfoEvent| f(Frag { info, speaker, end: ev == TopicInfoEvent::End }));
            if let (Kind::Choose { topic, .. } | Kind::Decide { topic, .. }) = r.kind {
                if unpaid_bribe(topic) {
                    // (mq-run round 217) the bribe's gold has no exactly-once path from the one who pays yet: refused, never free
                    self.bribes_refused += 1;
                    println!("dlg: refused: topic {topic:08X} is a bribe (FavorDialogueScript.Bribe takes the player's gold) and the server has no payment path for it yet (SK_BRIBE_REFUSED): {} seq {}", r.pid, r.seq);
                    outs.push(Out { to: Some(r.conn), name: "refused", payload: format!("{} bribe-unpaid", r.seq) });
                    continue;
                }
            }
            if let Kind::Choose { conv, topic } = r.kind {
                if let Some(answer) = self.put_to_vote(d, &r, conv, topic) {
                    outs.extend(answer);
                    continue;
                }
            }
            if let Kind::Bye { conv } = r.kind {
                if let Some(answer) = self.bye_in_vote(&r, conv) {
                    outs.extend(answer);
                    continue;
                }
            }
            // (mq-run round 294) a player's line picked in this conversation (said now, or the party's decision): its end is not silent
            if let Kind::Choose { conv, .. } | Kind::Decide { conv, .. } = r.kind {
                self.picked.insert(conv);
            }
            if let Kind::Talk { npc } = r.kind {
                // (mq-run round 127, leg 7: six Activate presses on a Chicken 001066DE opened conversation 2 with it.) The engine talks only
                // with an actor whose race allows PC dialogue or that a script allowed (AllowPCDialogue, defaultAllowPCDialogueScript)
                if !self.talk_any_race && env.talks_to_player(npc) == Some(false) {
                    self.no_dialogue += 1;
                    println!("dlg: refused: {npc:08X} cannot talk to the player (its race has no Allow PC Dialogue, no script allows it): {} seq {}", r.pid, r.seq);
                    outs.push(Out { to: Some(r.conn), name: "refused", payload: format!("{} no-dialogue", r.seq) });
                    continue;
                }
            }
            if let (true, &Kind::Talk { npc }) = (self.why_lines, &r.kind) {
                for l in self.why_false(d, running, env, npc, who.player_ref, &rolls) {
                    println!("{l}");
                }
            }
            let cx = Ctx { d, teller: &self.teller, env, now, on_fragment: hook.as_ref().map(|h| h as &dyn Fn(u32, u32, TopicInfoEvent)) };
            let res: Result<Vec<TOut>, Unsupported> = match r.kind {
                Kind::Talk { npc } => {
                    let fresh = !self.talks.convs.contains_key(&npc);
                    let o = self.talks.talk(&cx, &who, r.seq, npc, &mut rolls);
                    if let (true, true, Ok(o)) = (self.party_talk, fresh, o.as_ref()) {
                        // a conversation that opens takes the players near the NPC now as its participants
                        if let Some(TOut::Talking { conv, holder, .. }) = o.iter().find(|x| matches!(x, TOut::Talking { .. })) {
                            let mut p = self.nearby.get(&npc).cloned().unwrap_or_default();
                            p.insert(*holder);
                            println!("dlg: conversation {conv} with {npc:08X} opens: participants {p:?} (within {PARTY_RADIUS} of the NPC)");
                            self.parties.insert(*conv, p);
                        }
                    }
                    o
                }
                Kind::Choose { conv, topic } => self.talks.choose(&cx, &who, r.seq, conv, topic, &mut rolls),
                Kind::Hello { npc } => {
                    let barks = crate::hello::barks_on(); // (r898, SK_SERVER_BARKS: an ambient Hello is the server's too)
                    let story = |info: u32| barks || hello_in_scope(d, info);
                    match self.talks.hello(&cx, npc, who.player_ref, &mut rolls, &story) {
                        Ok((h, o)) => {
                            if let sk_sim::ai::talk::Hello::Story(info) = h {
                                self.hellos_said += 1;
                                if hello_in_scope(d, info) {
                                    println!("dlg: hello: {npc:08X} says its story Hello {info:08X} near #{} (every game hears it; its fragments run here)", r.conn);
                                } else {
                                    self.barks_said += 1;
                                    println!("dlg: bark: {npc:08X} says its Hello {info:08X} near #{} (the server's pick, every game hears it)", r.conn);
                                }
                            }
                            self.hello_results.push((npc, h));
                            Ok(o)
                        }
                        Err(u) => {
                            self.hello_results.push((npc, sk_sim::ai::talk::Hello::Nothing));
                            *self.unsupported.entry(u.func).or_insert(0) += 1;
                            println!("dlg: hello: {npc:08X}'s Hello not decided: condition function {} is not served yet (it gates {:08X})", u.func, u.form);
                            Ok(Vec::new())
                        }
                    }
                }
                Kind::Bark { npc, category, subtype } => match self.talks.bark(&cx, npc, category, subtype, who.player_ref, &mut rolls) {
                    Ok((said, o)) => {
                        match said {
                            Some((_, info)) => println!("dlg: bark: {npc:08X} says ({category}, {subtype}) {info:08X} near #{} (the server's pick, every game hears it)", r.conn),
                            None => println!("dlg: bark: {npc:08X} ({category}, {subtype}): no line passes its conditions (nothing said)"),
                        }
                        self.bark_results.push((npc, category, subtype, said));
                        Ok(o)
                    }
                    Err(u) => {
                        self.barks_undecided += 1;
                        self.bark_results.push((npc, category, subtype, None));
                        *self.unsupported.entry(u.func).or_insert(0) += 1;
                        println!("dlg: bark: {npc:08X}'s ({category}, {subtype}) not decided: condition function {} is not served yet (it gates {:08X})", u.func, u.form);
                        Ok(Vec::new())
                    }
                },
                Kind::Bye { conv } => Ok(self.talks.bye(&cx, &who, r.seq, conv)),
                Kind::Decide { conv, topic, vote } => {
                    // in the holder's name, as its conversation stands now (a reconnect may have moved it to a new connection)
                    match self.talks.convs.values().find(|c| c.id == conv).map(|c| c.who.clone()) {
                        Some(holder) => {
                            println!("dlg: party vote {vote}: conversation {conv} says {topic:08X}");
                            self.talks.choose(&cx, &holder, DECIDED_SEQ.wrapping_add(vote), conv, topic, &mut rolls)
                        }
                        None => Ok(Vec::new()),
                    }
                }
            };
            match res {
                Ok(o) => {
                    let from = outs.len();
                    self.render_in(o, &mut frags, &mut outs, on_fragment.is_some(), Some(d), true);
                    if let Kind::Decide { vote, conv, .. } = r.kind {
                        // the party's line is marked as that (each game logs it: the gym counts it said once on every screen)
                        if let Some(l) = outs[from..].iter_mut().find(|o| o.name == "line") {
                            l.payload += &format!(" v{vote}");
                        }
                        // the holder said goodbye while the party voted: the line said, now the conversation ends
                        if let Some(l) = self.leaving.remove(&conv) {
                            if let Some(who) = self.talks.convs.values().find(|c| c.id == conv).map(|c| c.who.clone()) {
                                println!("dlg: conversation {conv}: the party's line said; the holder's goodbye (seq {}) ends it now", l.seq);
                                let who = Who { pid: l.pid, ..who };
                                let cx = Ctx { d, teller: &self.teller, env, now, on_fragment: hook.as_ref().map(|h| h as &dyn Fn(u32, u32, TopicInfoEvent)) };
                                let o = self.talks.bye(&cx, &who, l.seq, conv);
                                self.render_in(o, &mut frags, &mut outs, on_fragment.is_some(), Some(d), true);
                            }
                        }
                    }
                }
                Err(u) => {
                    // a condition function the server does not run yet: the request is refused, not guessed
                    *self.unsupported.entry(u.func).or_insert(0) += 1;
                    println!(
                        "dlg: refused: condition function {} ({}) is not served yet; it gates {:08X}",
                        u.func,
                        sk_sim::ai::conditions::function_name(u.func).unwrap_or("?"),
                        u.form
                    );
                    outs.push(Out { to: Some(r.conn), name: "refused", payload: format!("{} unsupported-{}", r.seq, u.func) });
                }
            }
        }
        if !self.talks.st.same_engine_state(&before) {
            self.save();
        }
        (frags, outs)
    }

    /// (round 210) The story lines `npc` speaks that are false now, explained: each info of a running quest's topic that has a
    /// fragment (it sets a stage or runs the story) and binds `npc` as its speaker (GetIsID of its base, or the alias that holds
    /// it), whose `info_valid` is false; one log line per info with each condition's run-on, parameters, seen and needed values
    /// (FALSE marked). At most 8 a call and once a minute per (NPC, info), so a player pressing on the NPC does not flood the log.
    pub fn why_false(&mut self, d: &Dialogue, running: &[u32], env: &dyn CondEnv, npc: u32, player: u32, rolls: &Rolls) -> Vec<String> {
        let base = env.base_object(npc);
        let now = std::time::Instant::now();
        let mut out = Vec::new();
        for (&info, inf) in &d.infos {
            if inf.fragment.is_none() || out.len() >= 8 {
                continue;
            }
            let Some(tq) = d.topics.get(&inf.topic).map(|t| t.quest).filter(|q| *q != 0 && running.contains(q)) else { continue };
            let w = sk_sim::ai::dialogue_state::derive(&inf.conds, tq);
            let speaks = w.speaker.is_some_and(|b| b == base && base != 0) || w.alias_speaker.is_some_and(|(q, a)| env.alias_ref(q, a) == npc);
            if !speaks {
                continue;
            }
            let mut r = *rolls;
            if !matches!(sk_sim::ai::dialogue::info_valid(d, info, npc, player, env, &self.talks.st, &mut r), Ok(false)) {
                continue;
            }
            if self.why_at.get(&(npc, info)).is_some_and(|t| now.duration_since(*t).as_secs() < 60) {
                continue;
            }
            self.why_at.insert((npc, info), now);
            let conds = sk_sim::ai::dialogue::info_explain(d, info, npc, player, env, &self.talks.st, rolls);
            out.push(format!(
                "dlg: why: {npc:08X}'s line {info:08X} (topic {:08X}, quest {tq:08X}) is false now: {}",
                inf.topic,
                conds.iter().filter(|l| !l.starts_with("true ")).cloned().collect::<Vec<_>>().join(" | ")
            ));
        }
        out
    }

    fn render(&mut self, o: Vec<TOut>, frags: &mut Vec<Frag>, outs: &mut Vec<Out>, ran: bool) {
        self.render_in(o, frags, outs, ran, None, false)
    }

    /// `d`: the data that marks a party's vote lines in its menu; `live`: a new answer (its menu goes to every participant), not
    /// a repeat or a snapshot.
    fn render_in(&mut self, o: Vec<TOut>, frags: &mut Vec<Frag>, outs: &mut Vec<Out>, ran: bool, d: Option<&Dialogue>, live: bool) {
        for x in o {
            match x {
                TOut::Talking { npc, conv, holder } => {
                    // (round 149) a person the story made at run time: its alias goes with it, so each game finds its own copy
                    let named = self.alias_named.get(&npc).map_or(String::new(), |&(q, a)| format!(" @{q:08X}.{a}"));
                    outs.push(Out { to: None, name: "talking", payload: format!("{npc:08X} {conv} {holder}{named}") })
                }
                TOut::Line { conv, step, npc, topic, info } => {
                    self.lines += 1;
                    outs.push(Out { to: None, name: "line", payload: format!("{conv} {step} {npc:08X} {topic:08X} {info:08X}") })
                }
                TOut::Menu { to, conv, step, items } => {
                    let party = self.parties.get(&conv).filter(|_| self.party_talk).cloned();
                    let votes = self.party_talk && self.voters(conv).len() > 1;
                    let vote = |info: u32| votes && d.is_some_and(|d| consequential(d, info));
                    let list: Vec<String> =
                        items.iter().map(|i| format!("{:08X}:{:08X}{}{}", i.topic, i.info, if i.hidden { ":h" } else { "" }, if vote(i.info) { ":v" } else { "" })).collect();
                    let payload = format!("{conv} {step} {}", list.join(" ")).trim_end().to_string();
                    outs.push(Out { to: Some(to), name: "menu", payload: payload.clone() });
                    if live {
                        // the read-along: every participant sees the same menu, the server's, each step
                        for p in party.unwrap_or_default().into_iter().filter(|&p| p != to) {
                            outs.push(Out { to: Some(p), name: "menu", payload: payload.clone() });
                        }
                    }
                }
                TOut::Busy { to, seq, npc, holder } => {
                    self.busy += 1;
                    outs.push(Out { to: Some(to), name: "busy", payload: format!("{seq} {npc:08X} {holder}") })
                }
                TOut::Refused { to, seq, why } => outs.push(Out { to: Some(to), name: "refused", payload: format!("{seq} {why}") }),
                TOut::End { conv, npc } => {
                    if !self.picked.remove(&conv) {
                        self.silent_ends.insert(conv);
                    }
                    self.parties.remove(&conv);
                    self.leaving.remove(&conv);
                    if let Some(v) = self.votes.remove(&conv) {
                        // (a backstop: a goodbye or a leaving holder waits for the decision, `bye_in_vote` / `gone`) the conversation
                        // ended under the vote by itself: nothing is said; the vote boxes close
                        let id = v.vote.id;
                        println!("dlg: party vote {id}: conversation {conv} ended first: nothing said");
                        let to = v.vote.voters.iter().chain(v.vote.ballots.keys()).chain(v.told.iter()).copied().collect::<BTreeSet<u16>>().into_iter().collect();
                        self.notes.push(VoteNote::Result { to, id, option: NO_OPTION, by_dice: false, summary: "the conversation ended: nothing was said".into() });
                    }
                    outs.push(Out { to: None, name: "end", payload: format!("{conv} {npc:08X}") })
                }
                TOut::Fragment { info, speaker, event } => {
                    if !ran {
                        frags.push(Frag { info, speaker, end: event == TopicInfoEvent::End })
                    }
                }
                TOut::Dropped { func, form } => {
                    *self.dropped.entry(func).or_insert(0) += 1;
                    self.dropped_last.push((func, form));
                    println!(
                        "dlg: left out: condition function {func} ({}) is not served yet; it gates {form:08X} (the conversation goes on without it)",
                        sk_sim::ai::conditions::function_name(func).unwrap_or("?")
                    );
                }
                TOut::Repeat { to, outs: inner, .. } => {
                    self.repeats += 1;
                    let mut sub = Vec::new();
                    let mut none = Vec::new();
                    self.render_in(inner, &mut none, &mut sub, ran, d, false);
                    outs.extend(sub.into_iter().map(|mut s| {
                        s.to = Some(to);
                        s
                    }));
                }
            }
        }
    }

    /// A player is gone for good: its conversations end (the fragments and answers as `flush`'s).
    /// A conversation the party is voting in is not ended now: the player is out of the vote, and the conversation ends once the
    /// party's line is said (`Leaving`).
    pub fn gone(&mut self, d: &Dialogue, env: &dyn CondEnv, now: GameDate, pid: &str) -> (Vec<Frag>, Vec<Out>) {
        let mine: Vec<(u32, Who)> = self.talks.convs.values().filter(|c| c.who.pid == pid).map(|c| (c.id, c.who.clone())).collect();
        let mut held = false;
        for (conv, who) in &mine {
            if let Some(v) = self.votes.get_mut(conv) {
                v.vote.leave(who.conn);
                v.last_status = f64::MIN;
                held = true;
                println!("dlg: party vote {}: the holder #{} left the game: out of the vote; the party decides, then conversation {conv} ends", v.vote.id, who.conn);
                self.leaving.entry(*conv).or_insert(Leaving { pid: pid.to_string(), seq: GONE_SEQ.wrapping_add(*conv) });
            }
        }
        let cx = Ctx { d, teller: &self.teller, env, now, on_fragment: None };
        let o = if !held {
            self.talks.gone(&cx, pid)
        } else {
            let mut o = Vec::new();
            for (conv, who) in mine.into_iter().filter(|(c, _)| !self.votes.contains_key(c)) {
                o.extend(self.talks.bye(&cx, &who, GONE_SEQ.wrapping_add(conv), conv));
            }
            o
        };
        let (mut frags, mut outs) = (Vec::new(), Vec::new());
        self.render(o, &mut frags, &mut outs, false);
        (frags, outs)
    }

    /// For a joining game: who is talking to whom.
    pub fn snapshot(&mut self) -> Vec<Out> {
        let o = self.talks.snapshot();
        let (mut f, mut outs) = (Vec::new(), Vec::new());
        self.render(o, &mut f, &mut outs, false);
        outs
    }

    pub fn conversations(&self) -> usize {
        self.talks.convs.len()
    }

    pub fn talking_npcs(&self) -> BTreeSet<u32> {
        self.talks.convs.keys().copied().collect()
    }

    /// A choice that goes to the party's vote instead of being said: the answer (`voting`, to the chooser), or None to say it as
    /// usual: small talk, a lone participant, a choice not the holder's or not on the menu, a request already answered.
    fn put_to_vote(&mut self, d: &Dialogue, r: &Req, conv: u32, topic: u32) -> Option<Vec<Out>> {
        if !self.party_talk || self.talks.seen.contains_key(&(r.pid.clone(), r.seq)) {
            return None; // (a choice already said: its repeat is the Talks' own)
        }
        if let Some(a) = self.vote_seen.get(&(r.pid.clone(), r.seq)) {
            self.repeats += 1;
            return Some(a.clone());
        }
        let c = self.talks.convs.values().find(|c| c.id == conv && c.who.pid == r.pid)?;
        let voting = |id: u32| vec![Out { to: Some(r.conn), name: "voting", payload: format!("{} {conv} {id}", r.seq) }];
        if let Some(v) = self.votes.get(&conv) {
            let a = voting(v.vote.id); // (the conversation waits for the party: nothing else is said meanwhile)
            self.vote_seen.insert((r.pid.clone(), r.seq), a.clone());
            return Some(a);
        }
        self.parties.get(&conv)?;
        let party = self.voters(conv);
        let item = c.menu.iter().find(|m| m.topic == topic).copied()?;
        if party.len() < 2 || !consequential(d, item.info) {
            return None;
        }
        // the ballot: the menu's lines as the party sees them (hidden ones are not offered), the proposer's first
        let mut topics = vec![item.topic];
        topics.extend(c.menu.iter().filter(|m| !m.hidden && m.topic != item.topic).map(|m| m.topic));
        topics.truncate(15);
        let label = |t: u32| format!("dlg:{t:08X} {}", d.topics.get(&t).map_or("", |x| x.edid.as_str())).trim_end().to_string();
        let options: Vec<String> = topics.iter().map(|&t| label(t)).collect();
        let holder = c.who.conn;
        self.votes_run += 1;
        let id = VOTE_ID_BASE + self.votes_run;
        let words = ballot_words(d, topics.len(), c.line.map(|(info, _)| info));
        let seconds = self.window.seconds(topics.len(), words);
        let mut vote = Vote::with_window(id, "What does the party say?", options, party.clone(), self.clock, seconds, self.window.tiebreak_floor);
        vote.ballot(holder, &[0], false); // the proposer's click is their first preference (they may still rank and lock in)
        println!("dlg: party vote {id}: #{holder} chose {topic:08X} in conversation {conv}: {} lines put to {} participants, {seconds:.1} s (~{words} words to read)", topics.len(), party.len());
        self.votes_opened += 1;
        self.notes.push(VoteNote::Open {
            to: party.iter().copied().collect(),
            id,
            question: vote.question.clone(),
            options: vote.options.clone(),
            candidates: vote.candidates.clone(),
            seconds: seconds as f32,
            tiebreak: false,
        });
        let told = if vote_ends_for_all_on() { party } else { BTreeSet::new() };
        self.votes.insert(conv, TalkVote { vote, topics, last_status: self.clock, told });
        let a = voting(id);
        self.vote_seen.insert((r.pid.clone(), r.seq), a.clone());
        Some(a)
    }

    /// A goodbye while the party votes on the conversation's line: the player is out of the vote and the vote goes on. The holder's
    /// goodbye waits for the decision (`Leaving`; answered `voting`, which the holder's game takes as "the party is deciding"); a
    /// read-along participant's leaves the party there and then. None: an ordinary goodbye (no vote open), for the Talks.
    fn bye_in_vote(&mut self, r: &Req, conv: u32) -> Option<Vec<Out>> {
        if !self.party_talk {
            return None;
        }
        let id = self.votes.get(&conv)?.vote.id;
        let answer = vec![Out { to: Some(r.conn), name: "voting", payload: format!("{} {conv} {id}", r.seq) }];
        if self.leaving.get(&conv).is_some_and(|l| l.pid == r.pid) {
            self.repeats += 1;
            return Some(answer); // (a repeat, or a second goodbye: it already waits)
        }
        let (holder_pid, holder_conn) = self.talks.convs.values().find(|c| c.id == conv).map(|c| (c.who.pid.clone(), c.who.conn))?;
        if holder_pid == r.pid && self.bye_why.get(&conv) == Some(&ByeWhy::Engine) {
            // (mq-run round 301) the holder's menu closed by itself mid-vote: the holder did not leave; the vote stays open with them in
            // it, the party decides, then the conversation ends (its NPC greets again at once: main.rs)
            println!("dlg: party vote {id}: #{}'s menu closed by its engine mid-vote: still in the vote; the party decides, then conversation {conv} ends", r.conn);
            self.leaving.insert(conv, Leaving { pid: r.pid.clone(), seq: r.seq });
            return Some(answer);
        }
        if holder_pid == r.pid {
            let v = self.votes.get_mut(&conv).unwrap();
            v.vote.leave(r.conn);
            v.vote.leave(holder_conn);
            v.last_status = f64::MIN; // (everyone sees one fewer voter at once)
            println!("dlg: party vote {id}: #{} said goodbye mid-vote: out of the vote; the party decides, then conversation {conv} ends", r.conn);
            self.leaving.insert(conv, Leaving { pid: r.pid.clone(), seq: r.seq });
            return Some(answer);
        }
        if self.parties.get_mut(&conv).is_some_and(|p| p.remove(&r.conn)) {
            let v = self.votes.get_mut(&conv).unwrap();
            v.vote.leave(r.conn);
            v.last_status = f64::MIN;
            println!("dlg: party vote {id}: #{} said goodbye to conversation {conv}: out of its party and its vote", r.conn);
            return Some(Vec::new());
        }
        None
    }

    /// A ballot (kVoteBallot) for a party conversation's vote: false when `id` is not one of them (a story vote).
    pub fn ballot(&mut self, id: u32, player: u16, ranking: &[usize], locked: bool) -> bool {
        let Some(v) = self.votes.values_mut().find(|v| v.vote.id == id) else { return false };
        if v.vote.ballot(player, ranking, locked) && locked {
            v.last_status = f64::MIN; // (tell everyone at once)
        }
        true
    }

    /// A player left the game: out of every party; a ballot it cast in an open vote still counts.
    pub fn leave(&mut self, player: u16) {
        for p in self.parties.values_mut() {
            p.remove(&player);
        }
        for v in self.votes.values_mut() {
            v.vote.leave(player);
        }
    }

    /// A conversation's participants.
    pub fn party(&self, conv: u32) -> Option<&BTreeSet<u16>> {
        self.parties.get(&conv)
    }

    /// Who votes on a conversation's consequential line: its participants, and with the vote pause `all` every player in the campaign.
    fn voters(&self, conv: u32) -> BTreeSet<u16> {
        let mut v = self.parties.get(&conv).cloned().unwrap_or_default();
        if let Some(e) = self.everyone.as_ref() {
            v.extend(e.iter().copied());
        }
        v
    }

    /// Players who walked up to an open conversation (within PARTY_RADIUS of its NPC: `near`, NPC -> players) join it: each is sent
    /// where it stands (the read-along menu), and an open vote counts them in (its ballot, the time left). -> the menus to send.
    pub fn join(&mut self, d: Option<&Dialogue>, near: &BTreeMap<u32, BTreeSet<u16>>) -> Vec<Out> {
        let mut outs = Vec::new();
        if !self.party_talk {
            return outs;
        }
        let convs: Vec<(u32, u32, u32, Vec<sk_sim::ai::dialogue::MenuItem>, u16)> =
            self.talks.convs.values().map(|c| (c.id, c.npc, c.step, c.menu.clone(), c.who.conn)).collect();
        for (conv, npc, step, menu, holder) in convs {
            let Some(here) = near.get(&npc) else { continue };
            let Some(p) = self.parties.get_mut(&conv) else { continue };
            let new: Vec<u16> = here.iter().copied().filter(|m| *m != holder && !p.contains(m)).collect();
            for &m in &new {
                p.insert(m);
                println!("dlg: #{m} joined conversation {conv} (walked up to it)");
            }
            if new.is_empty() {
                continue;
            }
            if !menu.is_empty() {
                for &m in &new {
                    let mut sub = Vec::new();
                    self.render_in(vec![TOut::Menu { to: m, conv, step, items: menu.clone() }], &mut Vec::new(), &mut sub, true, d, false);
                    outs.extend(sub);
                }
            }
            if let Some(v) = self.votes.get_mut(&conv) {
                let joined: Vec<u16> = new.iter().copied().filter(|m| v.vote.voters.insert(*m)).collect();
                if !joined.is_empty() {
                    if vote_ends_for_all_on() {
                        v.told.extend(joined.iter().copied());
                    }
                    let now = self.clock;
                    let (id, question, options, candidates, tiebreak) = (v.vote.id, v.vote.question.clone(), v.vote.options.clone(), v.vote.candidates.clone(), v.vote.tiebreak);
                    let seconds = v.vote.remaining(now) as f32;
                    self.notes.push(VoteNote::Open { to: joined, id, question, options, candidates, seconds, tiebreak });
                }
            }
        }
        outs
    }

    pub fn votes_open(&self) -> usize {
        self.votes.len()
    }

    /// Each tick: participants who walked off leave their party (and its vote, their ranking kept); a vote is counted when
    /// everyone has locked in or its time is up, and its decision becomes a request of its own, said at the next flush.
    /// `in_range(player, npc)`: the player is within PARTY_LEAVE of the NPC (true when that can't be told).
    pub fn tick_votes(&mut self, now: f64, in_range: &dyn Fn(u16, u32) -> bool) {
        self.clock = now;
        let holders: BTreeMap<u32, (u16, u32, String)> = self.talks.convs.values().map(|c| (c.id, (c.who.conn, c.npc, c.who.pid.clone()))).collect();
        for (conv, p) in self.parties.iter_mut() {
            let Some(&(holder, npc, _)) = holders.get(conv) else { continue };
            let gone: Vec<u16> = p.iter().copied().filter(|&m| m != holder && !in_range(m, npc)).collect();
            for m in gone {
                p.remove(&m);
                println!("dlg: #{m} walked away from conversation {conv}");
                if let Some(v) = self.votes.get_mut(conv) {
                    v.vote.leave(m); // their ranking still counts; the vote no longer waits for them
                }
            }
        }
        let convs: Vec<u32> = self.votes.keys().copied().collect();
        for conv in convs {
            let v = self.votes.get_mut(&conv).unwrap();
            // the participants, the voters, and whoever voted or was sent the vote and walked off (they still see how it ends)
            let to: Vec<u16> = self.parties.get(&conv).into_iter().flatten().chain(v.vote.voters.iter()).chain(v.vote.ballots.keys()).chain(v.told.iter()).copied().collect::<BTreeSet<u16>>().into_iter().collect();
            match v.vote.step(now) {
                Step::Open => {
                    if now - v.last_status >= 1.0 {
                        v.last_status = now;
                        let locked: Vec<u16> = v.vote.ballots.iter().filter(|(_, b)| b.locked).map(|(&p, _)| p).collect();
                        self.notes.push(VoteNote::Status { to, id: v.vote.id, seconds: v.vote.remaining(now) as f32, locked, voters: v.vote.voters.len() as u16 });
                    }
                }
                Step::Tiebreak(tied) => {
                    v.last_status = now;
                    // only the tied lines to re-read (the dice among them counts as no line)
                    let lines = tied.iter().filter(|&&k| k != v.vote.dice()).count();
                    let seconds = self.window.tiebreak(lines, lines * OPTION_WORDS);
                    v.vote.ends_at = now + seconds;
                    println!("dlg: party vote {}: a tie; tie-breaker round, {seconds:.1} s", v.vote.id);
                    let (id, question, options) = (v.vote.id, v.vote.question.clone(), v.vote.options.clone());
                    self.notes.push(VoteNote::Open { to, id, question, options, candidates: tied, seconds: seconds as f32, tiebreak: true });
                }
                Step::Decided { option, by_dice } => {
                    let v = self.votes.remove(&conv).unwrap();
                    let topic = v.topics[option];
                    let mut summary = v.vote.history.join("; ");
                    summary += &format!("{}{}{}", if summary.is_empty() { "" } else { " -> " }, v.vote.options[option], if by_dice { " (the dice decided)" } else { "" });
                    println!("dlg: party vote {} decided: {topic:08X}{} [{}]", v.vote.id, if by_dice { " by the dice" } else { "" }, v.vote.history.join("; "));
                    self.votes_decided += 1;
                    self.notes.push(VoteNote::Result { to, id: v.vote.id, option, by_dice, summary });
                    if let Some((holder, _, pid)) = holders.get(&conv).cloned() {
                        // said at the next flush, once: the vote is gone, and this request's number is the vote's own
                        self.batch.push(Req { conn: holder, pid, seq: DECIDED_SEQ.wrapping_add(v.vote.id), kind: Kind::Decide { conv, topic, vote: v.vote.id } });
                    }
                }
            }
        }
    }

    /// Each tick: a granted conversation its holder's game never showed (no `open`, choice or goodbye in UNOPENED_SECS) is ended,
    /// as the holder's goodbye would end it (said at the next flush; the NPC free on every screen). Not while a party vote is open
    /// (the vote pause holds every game).
    pub fn tick_unopened(&mut self, now: f64) {
        let live: BTreeSet<u32> = self.talks.convs.values().map(|c| c.id).collect();
        self.unopened.retain(|c, _| live.contains(c));
        self.shown.retain(|c| live.contains(c));
        if !self.votes.is_empty() {
            for t in self.unopened.values_mut() {
                *t = now; // (the pause holds the games: counted again from its end)
            }
            return;
        }
        let mut due = Vec::new();
        for c in self.talks.convs.values() {
            if self.shown.contains(&c.id) || self.leaving.contains_key(&c.id) {
                continue;
            }
            let since = *self.unopened.entry(c.id).or_insert(now);
            if now - since >= UNOPENED_SECS {
                due.push((c.id, c.npc, c.who.clone(), now - since));
            }
        }
        for (conv, npc, who, waited) in due {
            println!("dlg: conversation {conv} with {npc:08X}: granted {waited:.0} s ago and never shown in #{}'s game: ended (the NPC released)", who.conn);
            self.unopened.remove(&conv);
            self.shown.insert(conv);
            self.released_unopened += 1;
            self.batch.push(Req { conn: who.conn, pid: who.pid, seq: UNOPENED_SEQ.wrapping_add(conv), kind: Kind::Bye { conv } });
        }
    }

    /// (r1129) Each tick: a conversation that keeps its speaker from everybody is ended in its holder's name (a goodbye, said at the next
    /// flush: every game is told, no line is said and no stage dropped; the next player who talks, or the speaker's next greet, can still
    /// have it). `left` (SK_TALK_LEFT_ENDS): its holder is in another space than the speaker for LEFT_SECS. `idle` (SK_TALK_IDLE_ENDS): it
    /// has not moved on for IDLE_SECS while another player stood at the speaker. `players`: the ones who can talk (joined, up), where they
    /// are; `speakers`: the server's own places (none known: not judged). Never under a party vote or a goodbye that waits for one.
    pub fn tick_stuck(&mut self, now: f64, left: bool, idle: bool, players: &BTreeMap<u16, (u32, [f32; 3])>, speakers: &BTreeMap<u32, (u32, [f32; 3])>) {
        let live: BTreeSet<u32> = self.talks.convs.values().map(|c| c.id).collect();
        self.left_since.retain(|c, _| live.contains(c));
        self.idle_since.retain(|c, _| live.contains(c));
        self.together.retain(|c| live.contains(c));
        let (convs, batch) = (&self.talks.convs, &self.batch);
        self.greeted.retain(|n, _| convs.contains_key(n) || batch.iter().any(|r| matches!(r.kind, Kind::Talk { npc } if npc == *n)));
        if !self.votes.is_empty() {
            self.left_since.clear();
            self.idle_since.clear();
            return;
        }
        let mut due = Vec::new();
        for c in self.talks.convs.values() {
            let (Some(&at), false) = (speakers.get(&c.npc), self.leaving.contains_key(&c.id)) else {
                self.left_since.remove(&c.id);
                self.idle_since.remove(&c.id);
                continue;
            };
            let away = players.get(&c.who.conn).is_some_and(|p| p.0 != 0 && at.0 != 0 && p.0 != at.0);
            if players.get(&c.who.conn).is_some_and(|p| p.0 != 0 && p.0 == at.0) {
                self.together.insert(c.id);
            }
            if left && away && (self.together.contains(&c.id) || self.greeted.get(&c.npc) == Some(&c.who.conn)) {
                let since = *self.left_since.entry(c.id).or_insert(now);
                if now - since >= LEFT_SECS {
                    due.push((c.id, c.npc, c.who.clone(), format!("its holder #{} is in another space than the speaker ({:08X})", c.who.conn, at.0)));
                    continue;
                }
            } else {
                self.left_since.remove(&c.id);
            }
            let mate = players.iter().find(|(&id, &p)| id != c.who.conn && by_speaker(true, p, at, IDLE_NEAR)).map(|x| *x.0);
            match mate.filter(|_| idle) {
                Some(m) => {
                    let e = self.idle_since.entry(c.id).or_insert((c.step, now));
                    if e.0 != c.step {
                        *e = (c.step, now);
                    }
                    if now - e.1 >= IDLE_SECS {
                        due.push((c.id, c.npc, c.who.clone(), format!("#{} has picked nothing for {:.0} s with #{m} waiting at the speaker", c.who.conn, now - e.1)));
                    }
                }
                None => {
                    self.idle_since.remove(&c.id);
                }
            }
        }
        for (conv, npc, who, why) in due {
            println!("dlg: conversation {conv} with {npc:08X} ended by the server: {why} (the NPC released; nothing said)");
            self.left_since.remove(&conv);
            self.idle_since.remove(&conv);
            self.ended_stuck += 1;
            self.batch.push(Req { conn: who.conn, pid: who.pid, seq: STUCK_SEQ.wrapping_add(conv), kind: Kind::Bye { conv } });
        }
    }

    /// The vote messages to send (drained).
    pub fn take_notes(&mut self) -> Vec<VoteNote> {
        std::mem::take(&mut self.notes)
    }

    fn save(&self) {
        let Some(p) = self.state_file.as_ref() else { return };
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, format_state(&self.talks.st)).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "dialogue: {} requests, {} lines, {} busy, {} repeats, {} conversations open{}{}{}{}",
            self.requests,
            self.lines,
            self.busy,
            self.repeats,
            self.talks.convs.len(),
            if self.party_talk { format!(", party votes {} opened {} decided", self.votes_opened, self.votes_decided) } else { String::new() },
            if self.unsupported.is_empty() { String::new() } else { format!(", unsupported condition functions {:?}", self.unsupported) },
            if self.dropped.is_empty() { String::new() } else { format!(", left out for unserved condition functions {:?}", self.dropped) },
            if self.no_dialogue == 0 { String::new() } else { format!(", {} refused (the actor cannot talk)", self.no_dialogue) }
        )
    }
}

/// `said <info>` / `used <info>` / `recent <info> <packed date> <hour>` / (r621) `talked <actor>` lines.
pub fn format_state(st: &State) -> String {
    let mut s = String::new();
    for i in &st.said {
        s.push_str(&format!("said {i:08X}\n"));
    }
    for i in &st.used {
        s.push_str(&format!("used {i:08X}\n"));
    }
    for (i, r) in &st.recent {
        s.push_str(&format!("recent {i:08X} {} {}\n", r.date, r.hour.to_bits()));
    }
    // (r621) the actors a player has talked to (GetTalkedToPC)
    for a in &st.talked {
        s.push_str(&format!("talked {a:08X}\n"));
    }
    s
}

pub fn parse_state(text: &str) -> State {
    let mut st = State::default();
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        match f.as_slice() {
            ["said", i] => {
                if let Some(i) = hex(i) {
                    st.said.insert(i);
                }
            }
            ["used", i] => {
                if let Some(i) = hex(i) {
                    st.used.insert(i);
                }
            }
            ["talked", a] => {
                if let Some(a) = hex(a) {
                    st.talked.insert(a);
                }
            }
            ["recent", i, d, h] => {
                if let (Some(i), Ok(d), Ok(h)) = (hex(i), d.parse(), h.parse::<u32>()) {
                    st.recent.insert(i, Stamp { date: d, hour: f32::from_bits(h) });
                }
            }
            _ => {}
        }
    }
    st
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_talk_from_beyond_the_dialogue_distance_is_too_far() {
        assert!(!too_far([0.0, 0.0, 0.0], [300.0, 400.0, 0.0]), "500 exactly is within");
        assert!(too_far([0.0, 0.0, 0.0], [300.0, 400.1, 0.0]));
        assert_eq!(talk_target("talk", "pid 7 00013486"), Some((0x13486, "7".into())));
        assert_eq!(talk_target("choose", "pid 7 1 00013486"), None);
    }

    /// (mq-run round 149) A Talk with a person the story made at run time (MQ303's gatekeeper: FF000F81 in one game, another id in the
    /// next) names it by the quest aliases that hold it; the server answers with its own reference, and every `talking` about that
    /// reference carries the alias, so each game shows the conversation on its own copy.
    #[test]
    fn round149_a_talk_with_a_runtime_person_names_it_by_its_quest_alias() {
        let p = "clara 12 00000000 pkg=00000000 alias=00046EF0.2,00044C56.8";
        assert_eq!(talk_aliases("talk", p), vec![(0x46EF0, 2), (0x44C56, 8)]);
        assert!(talk_aliases("talk", "clara 12 00013486 pkg=00000000").is_empty(), "a placed person: no alias");
        assert!(talk_aliases("choose", p).is_empty());
        assert_eq!(talk_aliases("talk", "clara 12 0 alias=zz.2,00046EF0.-1,00046EF0,00046EF0.3"), vec![(0x46EF0, 3)], "malformed pairs skipped");
        let q = with_npc(p, 0xFD00_0000);
        assert_eq!(q, "clara 12 FD000000 pkg=00000000 alias=00046EF0.2,00044C56.8");
        assert_eq!(talk_target("talk", &q), Some((0xFD00_0000, "12".into())));
        // the answer: `talking` names the alias for that reference only
        let mut t = TalkServer::new(None, 1);
        t.alias_named.insert(0xFD00_0000, (0x46EF0, 2));
        let (mut frags, mut outs) = (Vec::new(), Vec::new());
        t.render(vec![TOut::Talking { npc: 0xFD00_0000, conv: 3, holder: 1 }, TOut::Talking { npc: 0x13486, conv: 4, holder: 2 }], &mut frags, &mut outs, false);
        let talking: Vec<&str> = outs.iter().filter(|o| o.name == "talking").map(|o| o.payload.as_str()).collect();
        assert_eq!(talking, vec!["FD000000 3 1 @00046EF0.2", "00013486 4 2"]);
    }

    #[test]
    fn the_state_survives_a_restart_and_bad_requests_are_dropped() {
        let mut st = State::default();
        st.said.insert(0xC65A2);
        st.used.insert(0x1C5CA);
        st.recent.insert(0x39075, Stamp { date: 12345, hour: 9.25 });
        assert_eq!(parse_state(&format_state(&st)), st);
        let mut t = TalkServer::default();
        t.on_event(1, "talk", "pid 1 00013486");
        t.on_event(1, "talk", "bad pid! 1 00013486");
        t.on_event(1, "talk", "pid x 00013486");
        t.on_event(1, "choose", "pid 2 1");
        t.on_event(1, "nonsense", "pid 2 1 2");
        assert_eq!(t.batch.len(), 1);
    }

    // a chain of lines that continue by themselves, each gated by the stage the one before it sets (the shape of MQ201's
    // Malborn greeting). The fragment sets the stage when its line begins; decided before it ran, the chain never ends.
    const CHAIN: &str = "Q 00000001 QA flags=1 priority=0\n\
B 00000010 BR quest=00000001 cat=0 flags=1 start=00000011\n\
D 00000011 T1 quest=00000001 branch=00000010 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
D 00000012 T2 quest=00000001 branch=00000010 cat=0 subtype=0 snam=CUST flags=0 priority=40\n\
I 00000021 00000011 flags=40 reset=0 shared=00000000 choices=00000012 deleted=0 responses=1\n\
IC 00000021 00000000000000003b00000001000000320000000000000000000000ffffffff\n\
I 00000022 00000012 flags=40 reset=0 shared=00000000 choices=00000011 deleted=0 responses=1\n\
IC 00000022 00000000000000003b00000001000000320000000000000000000000ffffffff\n";

    fn chain_lines(hooked: bool) -> usize {
        use sk_papyrus::model::{Model, ModelEnv};
        let d = Dialogue::parse(CHAIN).unwrap();
        let mut model = Model::default();
        model.quests.entry(1).or_default().running = true;
        let env = ModelEnv::new(&mut model);
        let mut t = TalkServer::default();
        let date = GameDate { year: 201, month: 7, day: 17, hour: 12.0 };
        let hook = |f: Frag| {
            if f.info == 0x21 && !f.end {
                env.with_model(|m| m.quests.entry(1).or_default().done.insert(50));
            }
        };
        let hook: &dyn Fn(Frag) = &hook;
        let fl = |t: &mut TalkServer| t.flush(&d, &[1], &env, date, if hooked { Some(hook) } else { None });
        t.on_event(1, "talk", "aaaa 1 00013485");
        let (_, outs) = fl(&mut t);
        let conv = outs.iter().find(|o| o.name == "talking").map(|o| o.payload.split(' ').nth(1).unwrap().to_string()).unwrap();
        t.on_event(1, "choose", &format!("aaaa 2 {conv} 00000011"));
        let (_, outs) = fl(&mut t);
        outs.iter().filter(|o| o.name == "line").count()
    }

    /// (r621) GetTalkedToPC as the server's fact: a party of three; the second player's granted talk with an NPC sets the campaign's
    /// talked-to set (after the greeting was decided), so the condition reads true for every player's ask (the story's ModelEnv with the
    /// set copied in, the schedule's CondWorld with it handed); it is kept in dialogue_state.txt (`format_state`/`parse_state`) across a
    /// restart; another NPC stays unset; with no set handed the schedule's ask is the old miss.
    #[test]
    fn r621_a_granted_talk_sets_talked_to_pc_for_the_whole_party_and_survives_a_restart() {
        use sk_papyrus::model::{Model, ModelEnv};
        use sk_sim::ai::conditions::CondEnv;
        let d = Dialogue::parse(CHAIN).unwrap();
        let (npc, other) = (0x13485u32, 0x13486u32);
        let mut model = Model::default();
        model.quests.entry(1).or_default().running = true;
        let date = GameDate { year: 201, month: 7, day: 17, hour: 12.0 };
        let mut t = TalkServer::default();
        assert!(t.state().talked.is_empty());
        {
            let env = ModelEnv::new(&mut model);
            assert!(!env.talked_to_pc(npc), "nobody has talked to him yet");
            // three players; the second talks
            t.on_event(2, "talk", "bbbb 1 00013485");
            let (_, outs) = t.flush(&d, &[1], &env, date, None);
            assert!(outs.iter().any(|o| o.name == "talking"), "granted: {outs:?}");
        }
        assert_eq!(t.state().talked.iter().copied().collect::<Vec<_>>(), vec![npc], "the grant set the campaign's fact");
        // the server copies the set into the story's model (main.rs, around each flush): every player's condition reads it
        model.talked = t.state().talked.clone();
        let env = ModelEnv::new(&mut model);
        for asker in [1u16, 2, 3] {
            env.asker.set(asker);
            assert!(env.talked_to_pc(npc), "player {asker}'s ask: true (one fact for the party)");
            assert!(!env.talked_to_pc(other), "another NPC: unset");
        }
        // the schedule's conditions: the same set handed in StoryFacts
        let facts = sk_sim::worlddata::StoryFacts { talked: Some(t.state().talked.clone()), ..Default::default() };
        let world = sk_sim::worlddata::WorldData::default();
        let (stages, cells) = (BTreeMap::new(), BTreeMap::new());
        let cw = |f| sk_sim::worlddata::CondWorld { data: &world, stages: &stages, hour: 12.0, day_of_week: None, raining: None, snowing: None, cells: &cells, missing: Default::default(), facts: f };
        let w = cw(Some(&facts));
        assert!(w.talked_to_pc(npc) && !w.talked_to_pc(other));
        assert!(w.missing().is_empty(), "decided, nothing missing: {:?}", w.missing());
        let none = sk_sim::worlddata::StoryFacts::default();
        let w0 = cw(Some(&none));
        assert!(!w0.talked_to_pc(npc) && !w0.missing().is_empty(), "no set handed: the old miss");
        // kept in the campaign's dialogue_state.txt
        let text = format_state(t.state());
        assert!(text.contains("talked 00013485\n"), "{text}");
        let back = parse_state(&text);
        assert_eq!(back.talked, t.state().talked);
        assert!(back.same_engine_state(t.state()));
    }

    // A party's menu: Weather (small talk: no fragment, repeatable), Job (a Begin fragment), Secret (Say Once), Story (opens a
    // branch of choices). Each its own top-level branch, so all four are on the menu.
    const PARTY: &str = "Q 00000001 QA flags=1 priority=0\n\
B 00000010 BW quest=00000001 cat=0 flags=1 start=00000011\n\
B 00000020 BJ quest=00000001 cat=0 flags=1 start=00000012\n\
B 00000030 BS quest=00000001 cat=0 flags=1 start=00000013\n\
B 00000040 BT quest=00000001 cat=0 flags=1 start=00000014\n\
D 00000011 Weather quest=00000001 branch=00000010 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
D 00000012 Job quest=00000001 branch=00000020 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
D 00000013 Secret quest=00000001 branch=00000030 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
D 00000014 Story quest=00000001 branch=00000040 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
D 00000015 More quest=00000001 branch=00000040 cat=0 subtype=0 snam=CUST flags=0 priority=50\n\
I 00000021 00000011 flags=0 reset=0 shared=00000000 choices=- deleted=0 responses=1\n\
I 00000022 00000012 flags=0 reset=0 shared=00000000 choices=- deleted=0 responses=1\n\
IF 00000022 TIF__00000022 begin=Fragment_0 end=-\n\
I 00000023 00000013 flags=4 reset=0 shared=00000000 choices=- deleted=0 responses=1\n\
I 00000024 00000014 flags=0 reset=0 shared=00000000 choices=00000015 deleted=0 responses=1\n\
I 00000025 00000015 flags=0 reset=0 shared=00000000 choices=- deleted=0 responses=1\n";
    const NPC: &str = "00013486";

    #[test]
    fn a_consequential_line_is_one_with_a_fragment_a_say_once_or_a_branch_and_small_talk_is_the_rest() {
        let d = Dialogue::parse(PARTY).unwrap();
        assert!(!consequential(&d, 0x21), "small talk: no fragment, repeatable, no choices");
        assert!(consequential(&d, 0x22), "a fragment (it sets a stage)");
        assert!(consequential(&d, 0x23), "Say Once: used up for the whole party");
        assert!(consequential(&d, 0x24), "opens a branch of choices");
        assert!(!consequential(&d, 0x25), "the branch's own small talk");
        assert!(!consequential(&d, 0x99), "unknown");
        let mut d2 = Dialogue::parse(PARTY).unwrap();
        d2.infos.get_mut(&0x21).unwrap().fragment = Some(sk_sim::ai::dialogue::Fragment { script: "TIF".into(), begin: None, end: None });
        assert!(!consequential(&d2, 0x21), "a fragment record with no Begin or End runs nothing");
    }

    struct Party {
        d: Dialogue,
        model: sk_papyrus::model::Model,
        t: TalkServer,
    }

    impl Party {
        fn new(on: bool, near: &[u16]) -> Party {
            use sk_papyrus::model::Model;
            let mut model = Model::default();
            model.quests.entry(1).or_default().running = true;
            let mut t = TalkServer { party_talk: on, ..Default::default() };
            t.nearby.insert(0x13486, near.iter().copied().collect());
            Party { d: Dialogue::parse(PARTY).unwrap(), model, t }
        }
        /// (fragments that ran, answers)
        fn flush(&mut self) -> (Vec<Frag>, Vec<Out>) {
            let env = sk_papyrus::model::ModelEnv::new(&mut self.model);
            self.t.flush(&self.d, &[1], &env, GameDate { year: 201, month: 7, day: 17, hour: 12.0 }, None)
        }
        fn ev(&mut self, conn: u16, name: &str, payload: &str) -> (Vec<Frag>, Vec<Out>) {
            self.t.on_event(conn, name, payload);
            self.flush()
        }
    }

    fn named<'a>(outs: &'a [Out], name: &str) -> Vec<&'a Out> {
        outs.iter().filter(|o| o.name == name).collect()
    }

    /// A world where 00013486 (the test dialogue's speaker) is a chicken (ChickenRace's flags 00100908: no Allow PC Dialogue), 00013487 a
    /// Nord (50A08943), 00013488 a dragon (01158D80) whose base carries defaultAllowPCDialogueScript (Paarthurnax 0003C57C's case).
    fn creature_world(p: &mut Party, tag: &str) {
        let path = std::env::temp_dir().join(format!("sk-talk-race-{tag}-{}.txt", std::process::id()));
        std::fs::write(
            &path,
            "R 00013486 0000B001 00000001 0 0 0 0 0 0\nR 00013487 0000B002 00000001 0 0 0 0 0 0\nR 00013488 0000B003 00000001 0 0 0 0 0 0\n\
             N 0000B001 1 000A919D 00000000 0 00000000 00000000 0\nN 0000B002 1 00013746 00000000 0 00000000 00000000 0\n\
             N 0000B003 1 00012E82 00000000 0 00000000 00000000 0\nS 0000B003 defaultAllowPCDialogueScript\n\
             RC 000A919D 1050888\nRC 00013746 1352697155\nRC 00012E82 18189696\n",
        )
        .unwrap();
        p.model.load_world(path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_server_s_fight_with_the_asker_refuses_its_talk_and_a_mate_s_foe_is_not_ours() {
        // (round 127, the talk gate by the server's word) only a live foe the server fights in a group that holds the asker
        assert!(foe_of_asker(true, &[1, 2], 1));
        assert!(!foe_of_asker(true, &[2], 1), "a mate's foe (the thief-only rule): we may still talk to it");
        assert!(!foe_of_asker(false, &[1], 1), "no server fight (its game's own hostility is not the word)");
        assert!(!foe_of_asker(true, &[], 1));
    }

    #[test]
    fn a_talk_with_a_creature_that_cannot_talk_is_refused_and_opens_nothing() {
        // mq-run round 127, leg 7: six Activate presses on a Chicken (001066DE) and the server opened conversation 2 with it
        use sk_sim::ai::conditions::CondEnv;
        let mut p = Party::new(false, &[1]);
        creature_world(&mut p, "chicken");
        {
            let env = sk_papyrus::model::ModelEnv::new(&mut p.model);
            assert_eq!(env.talks_to_player(0x13486), Some(false), "ChickenRace: no Allow PC Dialogue");
            assert_eq!(env.talks_to_player(0x13487), Some(true), "NordRace allows it");
            assert_eq!(env.talks_to_player(0x13488), Some(true), "a dragon with defaultAllowPCDialogueScript (Paarthurnax)");
            assert_eq!(env.talks_to_player(0x99999), None, "not in the world data: not known, never refused on it");
        }
        let (frags, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        assert_eq!(named(&outs, "refused").iter().map(|o| (o.to, o.payload.clone())).collect::<Vec<_>>(), vec![(Some(1), "1 no-dialogue".to_string())]);
        assert!(named(&outs, "talking").is_empty() && named(&outs, "menu").is_empty() && named(&outs, "line").is_empty() && frags.is_empty(), "{outs:?}");
        assert_eq!(p.t.conversations(), 0);
        assert_eq!(p.t.no_dialogue, 1);
        // a repeat (the button held: six presses) is refused again, and nothing opens
        let (_, outs) = p.ev(1, "talk", &format!("ann 2 {NPC}"));
        assert_eq!(named(&outs, "refused").len(), 1);
        assert_eq!(p.t.conversations(), 0);
    }

    #[test]
    fn a_script_s_allow_pc_dialogue_decides_over_the_race_and_the_switch_turns_the_gate_off() {
        use sk_sim::ai::conditions::CondEnv;
        let mut p = Party::new(false, &[1]);
        creature_world(&mut p, "script");
        // a script's AllowPCDialogue(true) on the chicken (as a quest might on a creature it makes talk): it talks
        p.model.refs.entry(0x13486).or_default().pc_dialogue = Some(true);
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        assert!(named(&outs, "refused").is_empty() && !named(&outs, "talking").is_empty(), "{outs:?}");
        // and AllowPCDialogue(false) on the Nord: no conversation
        p.model.refs.entry(0x13487).or_default().pc_dialogue = Some(false);
        assert_eq!(sk_papyrus::model::ModelEnv::new(&mut p.model).talks_to_player(0x13487), Some(false));
        // SK_TALK_RACE_GATE=0 (talk_any_race): round 126's behaviour, the chicken's talk opens a conversation
        let mut q = Party::new(false, &[1]);
        creature_world(&mut q, "off");
        q.t.talk_any_race = true;
        let (_, outs) = q.ev(1, "talk", &format!("ann 1 {NPC}"));
        assert!(named(&outs, "refused").is_empty() && !named(&outs, "talking").is_empty(), "{outs:?}");
    }

    #[test]
    fn a_party_votes_on_a_consequential_line_and_the_winner_is_said_once_small_talk_is_not_voted() {
        let mut p = Party::new(true, &[1, 2, 3]);
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        let menus = named(&outs, "menu");
        assert_eq!(menus.iter().map(|o| o.to.unwrap()).collect::<Vec<_>>(), vec![1, 2, 3], "every participant sees the menu: {outs:?}");
        assert!(menus.iter().all(|o| o.payload == menus[0].payload), "the same menu");
        let m = &menus[0].payload;
        assert!(m.contains("00000011:00000021 ") || m.ends_with("00000011:00000021"), "small talk is not marked: {m}");
        assert!(m.contains("00000012:00000022:v") && m.contains("00000013:00000023:v") && m.contains("00000014:00000024:v"), "{m}");
        assert_eq!(p.t.party(1).map(|x| x.len()), Some(3));

        // small talk: said at once, no vote, no wait
        let (frags, outs) = p.ev(1, "choose", "ann 2 1 00000011");
        assert_eq!(named(&outs, "line").len(), 1);
        assert!(named(&outs, "voting").is_empty() && p.t.take_notes().is_empty() && frags.iter().all(|f| f.info == 0x21));

        // a consequential line: put to the vote; nothing said, no fragment
        let (frags, outs) = p.ev(1, "choose", "ann 3 1 00000012");
        assert!(named(&outs, "line").is_empty() && frags.is_empty(), "{outs:?}");
        assert_eq!(named(&outs, "voting").iter().map(|o| (o.to, o.payload.clone())).collect::<Vec<_>>(), vec![(Some(1), format!("3 1 {}", VOTE_ID_BASE + 1))]);
        let notes = p.t.take_notes();
        let VoteNote::Open { to, id, options, seconds, .. } = &notes[0] else { panic!("{notes:?}") };
        let w = VoteWindow::default();
        assert_eq!((to.clone(), *id, *seconds), (vec![1, 2, 3], VOTE_ID_BASE + 1, w.seconds(4, 4 * OPTION_WORDS + RESPONSE_WORDS) as f32), "four lines to read, after the small talk's one response: the window scales");
        assert!(*seconds > PARTY_VOTE_SECONDS as f32, "{seconds}");
        assert_eq!(options[0], "dlg:00000012 Job", "the proposer's line first");
        assert_eq!(options.len(), 5, "the four lines and the dice: {options:?}");
        let secret = options.iter().position(|o| o == "dlg:00000013 Secret").unwrap();
        // the chooser's repeat (a lost answer): the same answer, no second vote; the holder's other choices wait for the party
        let (_, outs) = p.ev(1, "choose", "ann 3 1 00000012");
        assert_eq!(named(&outs, "voting").len(), 1);
        let (_, outs) = p.ev(1, "choose", "ann 4 1 00000011");
        assert!(named(&outs, "line").is_empty() && named(&outs, "voting").len() == 1, "nothing is said while the party votes");
        assert_eq!(p.t.votes_open(), 1);
        // a non-holder's choice in the conversation is refused, as before (they vote instead)
        let (_, outs) = p.ev(2, "choose", "bob 1 1 00000012");
        assert_eq!(named(&outs, "refused").len(), 1);

        // everyone ranks: the party picks Secret (option 2) over the proposer's Job
        assert!(p.t.ballot(VOTE_ID_BASE + 1, 2, &[secret, 0], true));
        assert!(p.t.ballot(VOTE_ID_BASE + 1, 3, &[secret], true));
        assert!(!p.t.ballot(7, 3, &[0], true), "a story vote's id is not ours");
        p.t.tick_votes(1.0, &|_, _| true);
        assert!(p.t.take_notes().iter().all(|n| matches!(n, VoteNote::Status { .. })), "player 1 has not locked in");
        p.t.ballot(VOTE_ID_BASE + 1, 1, &[0], true);
        p.t.tick_votes(2.0, &|_, _| true);
        let notes = p.t.take_notes();
        assert!(notes.iter().any(|n| matches!(n, VoteNote::Result { option, by_dice: false, .. } if *option == secret)), "{notes:?}");
        assert!(p.t.pending(), "the decision is said at the next flush");
        let (frags, outs) = p.flush();
        let lines = named(&outs, "line");
        assert_eq!(lines.len(), 1, "{outs:?}");
        assert!(lines[0].to.is_none() && lines[0].payload.ends_with(&format!("00000013 00000023 v{}", VOTE_ID_BASE + 1)), "the winner, to every game: {}", lines[0].payload);
        assert!(frags.iter().all(|f| f.info != 0x22), "the proposer's line never ran");
        assert!(p.t.state().said.contains(&0x23), "Say Once: used up for the campaign");
        assert_eq!(named(&outs, "menu").len(), 3, "the next menu to every participant");
        // exactly once: nothing more to say, however often it ticks and flushes
        p.t.tick_votes(3.0, &|_, _| true);
        let (frags, outs) = p.flush();
        assert!(frags.is_empty() && outs.is_empty());
        assert_eq!((p.t.votes_opened, p.t.votes_decided), (1, 1));

        // a fragment line decided by the party runs its fragment once
        let (_, outs) = p.ev(1, "choose", "ann 5 1 00000012");
        assert_eq!(named(&outs, "voting").len(), 1);
        for pl in 1..=3 {
            p.t.ballot(VOTE_ID_BASE + 2, pl, &[0], true);
        }
        p.t.tick_votes(4.0, &|_, _| true);
        let (frags, outs) = p.flush();
        assert_eq!(frags.iter().filter(|f| f.info == 0x22 && !f.end).count(), 1, "{frags:?}");
        assert_eq!(named(&outs, "line").len(), 1);
    }

    // The gym's batch-1107-2338 (party-talk, 0/3): Bjorn was 750 units from Orgnar, still walking over, when the host began; he was no
    // participant, so his game got no menu, no ballot and no decision. A player who walks up joins: the read-along menu at once, and
    // an open vote counts them in (its ballot with the time left); the line is still said once.
    #[test]
    fn a_player_who_walks_up_mid_conversation_joins_it_the_menu_and_the_open_vote() {
        let mut p = Party::new(true, &[1, 3]);
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        assert_eq!(named(&outs, "menu").iter().map(|o| o.to.unwrap()).collect::<Vec<_>>(), vec![1, 3], "Bjorn (#2) is far: {outs:?}");
        p.ev(1, "choose", "ann 2 1 00000012");
        let notes = p.t.take_notes();
        assert!(matches!(&notes[..], [VoteNote::Open { to, .. }] if *to == vec![1, 3]), "{notes:?}");
        // Bjorn arrives: within PARTY_RADIUS now
        let near: BTreeMap<u32, BTreeSet<u16>> = [(0x13486u32, [1u16, 2, 3].into_iter().collect())].into_iter().collect();
        p.t.clock = 3.0;
        let d = Dialogue::parse(PARTY).unwrap();
        let outs = p.t.join(Some(&d), &near);
        assert_eq!(named(&outs, "menu").iter().map(|o| o.to.unwrap()).collect::<Vec<_>>(), vec![2], "the read-along menu, to him alone: {outs:?}");
        assert!(outs[0].payload.contains(":v"), "marked: the vote is expected: {}", outs[0].payload);
        assert_eq!(p.t.party(1).map(|x| x.len()), Some(3));
        let notes = p.t.take_notes();
        assert!(matches!(&notes[..], [VoteNote::Open { to, seconds, tiebreak: false, .. }] if *to == vec![2] && (*seconds - (VoteWindow::default().seconds(4, 4 * OPTION_WORDS) as f32 - 3.0)).abs() < 0.01), "his ballot, the time left: {notes:?}");
        assert!(p.t.join(Some(&d), &near).is_empty() && p.t.take_notes().is_empty(), "joined once");
        // all three lock in: decided at once (he is waited for), said once
        for c in [1u16, 2, 3] {
            p.t.ballot(VOTE_ID_BASE + 1, c, &[0], true);
        }
        p.t.tick_votes(4.0, &|_, _| true);
        let notes = p.t.take_notes();
        assert!(notes.iter().any(|n| matches!(n, VoteNote::Result { to, .. } if *to == vec![1, 2, 3])), "{notes:?}");
        let (_, outs) = p.flush();
        assert_eq!(named(&outs, "line").len(), 1);
    }

    // The campaign's vote pause `all` (pause.rs, the default): every player in the campaign is paused for a party vote, so every one
    // votes on it, near or not; the read-along menu is the participants'.
    #[test]
    fn with_the_vote_pause_all_every_player_in_the_campaign_votes() {
        let mut p = Party::new(true, &[1]);
        p.t.everyone = Some([1u16, 2, 3].into_iter().collect());
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        let menus = named(&outs, "menu");
        assert_eq!(menus.iter().map(|o| o.to.unwrap()).collect::<Vec<_>>(), vec![1], "the read-along is the participants'");
        assert!(menus[0].payload.contains("00000012:00000022:v"), "the others are in the campaign: a consequential line is the party's: {}", menus[0].payload);
        p.ev(1, "choose", "ann 2 1 00000012");
        let notes = p.t.take_notes();
        assert!(matches!(&notes[..], [VoteNote::Open { to, .. }] if *to == vec![1, 2, 3]), "{notes:?}");
        // a campaign of one: no vote (solo play is not slowed down)
        let mut q = Party::new(true, &[1]);
        q.t.everyone = Some([1u16].into_iter().collect());
        q.ev(1, "talk", &format!("ann 1 {NPC}"));
        let (_, outs) = q.ev(1, "choose", "ann 2 1 00000012");
        assert_eq!(named(&outs, "line").len(), 1);
        assert!(q.t.take_notes().is_empty());
    }

    #[test]
    fn alone_there_is_no_vote_and_off_there_is_no_party() {
        // one participant: said at once
        let mut p = Party::new(true, &[]);
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        assert!(!named(&outs, "menu")[0].payload.contains(":v"), "a lone player's menu has no votes");
        let (frags, outs) = p.ev(1, "choose", "ann 2 1 00000012");
        assert_eq!(named(&outs, "line").len(), 1);
        assert_eq!(frags.iter().filter(|f| f.info == 0x22).count(), 1);
        assert!(p.t.take_notes().is_empty());
        // the gate off: three players near, the holder's choice is said at once and the menu is the holder's alone
        let mut p = Party::new(false, &[1, 2, 3]);
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        assert_eq!(named(&outs, "menu").len(), 1);
        let (_, outs) = p.ev(1, "choose", "ann 2 1 00000012");
        assert_eq!(named(&outs, "line").len(), 1);
    }

    #[test]
    fn a_voter_who_walks_away_keeps_their_ranking_and_is_not_waited_for() {
        let mut p = Party::new(true, &[1, 2, 3]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        let id = VOTE_ID_BASE + 1;
        let notes = p.t.take_notes();
        let Some(VoteNote::Open { options, .. }) = notes.first() else { panic!() };
        let secret = options.iter().position(|o| o == "dlg:00000013 Secret").unwrap();
        p.t.ballot(id, 3, &[secret], false); // ranked Secret, not locked in, then walked off
        p.t.tick_votes(1.0, &|pl, _| pl != 3);
        assert_eq!(p.t.party(1).map(|x| x.len()), Some(2));
        p.t.ballot(id, 2, &[secret], true);
        p.t.ballot(id, 1, &[0], true);
        p.t.tick_votes(2.0, &|pl, _| pl != 3);
        let notes = p.t.take_notes();
        // Job 1 (the proposer), Secret 2 (player 2, and player 3's ranking): Secret wins, without waiting for player 3
        let r = notes.iter().find_map(|n| if let VoteNote::Result { option, to, .. } = n { Some((*option, to.clone())) } else { None });
        assert_eq!(r, Some((secret, vec![1, 2, 3])), "{notes:?}");
        let (_, outs) = p.flush();
        assert!(named(&outs, "line")[0].payload.contains("00000013 00000023 v"));
    }

    // (r1148) A member beside the speaker has the read-along; one elsewhere has the vote (pause all: the campaign's), not the menu; and a
    // vote's decision reaches all three, also whoever was taken out of it before they ranked anything.
    #[test]
    fn r1148_the_decision_reaches_every_game_that_was_sent_the_vote() {
        let mut p = Party::new(true, &[1, 2]);
        p.t.everyone = Some([1u16, 2, 3].into_iter().collect());
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        let mut to: Vec<u16> = named(&outs, "menu").iter().map(|o| o.to.unwrap()).collect();
        to.sort();
        assert_eq!(to, vec![1, 2], "the menu: the talker and the one beside the speaker");
        p.ev(1, "choose", "ann 2 1 00000012");
        let id = VOTE_ID_BASE + 1;
        assert!(matches!(&p.t.take_notes()[..], [VoteNote::Open { to, .. }] if *to == vec![1, 2, 3]));
        p.t.tick_votes(0.5, &|pl, _| pl != 2); // #2 is out of range before ranking anything
        assert_eq!(p.t.party(1).map(|x| x.len()), Some(1));
        p.t.ballot(id, 1, &[0], true);
        p.t.ballot(id, 3, &[0], true);
        p.t.take_notes();
        p.t.tick_votes(1.0, &|pl, _| pl != 2);
        let r = p.t.take_notes().into_iter().find_map(|n| if let VoteNote::Result { to, option, .. } = n { Some((to, option)) } else { None });
        assert_eq!(r, Some((vec![1, 2, 3], 0)), "not waited for, and told");
    }

    // mq-run round 294 (leg 13, MQ302 120): Ulfric's forced greet opened conversation 27 in the host's game; its menu closed 0.45 s
    // later with no input and the game said goodbye. A conversation that ends with no line picked is a silent end (the caller greets
    // again); one with a pick, or the party's decision after a goodbye mid-vote, is not.
    #[test]
    fn a_conversation_that_ends_with_no_line_picked_is_a_silent_end() {
        // the log's sequence: talk (the greet's conversation), a menu, goodbye with nothing picked
        let mut p = Party::new(false, &[1]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        let (_, outs) = p.ev(1, "bye", "ann 2 1");
        assert_eq!(named(&outs, "end").len(), 1, "{outs:?}");
        assert!(p.t.take_silent_end(1), "nothing picked: silent");
        assert!(!p.t.take_silent_end(1), "asked once");
        // the greet again: a pick, then goodbye -> not silent
        p.ev(1, "talk", &format!("ann 3 {NPC}"));
        p.ev(1, "choose", "ann 4 2 00000012");
        let (_, outs) = p.ev(1, "bye", "ann 5 2");
        assert_eq!(named(&outs, "end").len(), 1, "{outs:?}");
        assert!(!p.t.take_silent_end(2), "a line was picked");
    }

    // mq-run round 301 (batch-1203-1207, the host's log): Ulfric's greet opened conversation 27; the menu closed 0.45 s later with no
    // topic and no input; the game sends `byewhy ... engine` before its bye. The end is silent and its why is the engine's (main.rs greets
    // again at once); `goodbye` keeps today's rules.
    #[test]
    fn an_engine_close_is_told_apart_from_a_goodbye() {
        let mut p = Party::new(false, &[1]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "byewhy", "ann 1 engine");
        let (_, outs) = p.ev(1, "bye", "ann 2 1");
        assert_eq!(named(&outs, "end").len(), 1, "{outs:?}");
        assert!(p.t.take_silent_end(1));
        assert_eq!(p.t.take_end_why(1), Some(ByeWhy::Engine));
        assert_eq!(p.t.take_end_why(1), None, "asked once");
        // greeted again: the line said (a pick), then the player's goodbye: not silent, a goodbye
        p.ev(1, "talk", &format!("ann 3 {NPC}"));
        p.ev(1, "choose", "ann 4 2 00000012");
        p.ev(1, "byewhy", "ann 2 goodbye");
        let (_, outs) = p.ev(1, "bye", "ann 5 2");
        assert_eq!(named(&outs, "end").len(), 1, "{outs:?}");
        assert!(!p.t.take_silent_end(2));
        assert_eq!(p.t.take_end_why(2), Some(ByeWhy::Goodbye));
        // another player's game cannot say why for a conversation it does not hold; an unknown word is ignored
        p.ev(1, "talk", &format!("ann 6 {NPC}"));
        p.ev(2, "byewhy", "bob 3 engine");
        p.ev(1, "byewhy", "ann 3 bored");
        p.ev(1, "bye", "ann 7 3");
        assert_eq!(p.t.take_end_why(3), None);
        // a bye with no byewhy (an older client): as before
        p.ev(1, "talk", &format!("ann 8 {NPC}"));
        p.ev(1, "bye", "ann 9 4");
        assert_eq!(p.t.take_end_why(4), None);
        assert_eq!(ByeWhy::parse("lost"), Some(ByeWhy::Lost));
    }

    #[test]
    fn an_engine_close_mid_vote_keeps_the_holder_in_the_vote() {
        let mut p = Party::new(true, &[1, 2, 3]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        let id = VOTE_ID_BASE + 1;
        let notes = p.t.take_notes();
        let Some(VoteNote::Open { options, .. }) = notes.first() else { panic!("{notes:?}") };
        let secret = options.iter().position(|o| o == "dlg:00000013 Secret").unwrap();
        p.ev(1, "byewhy", "ann 1 engine");
        let (_, outs) = p.ev(1, "bye", "ann 3 1");
        assert!(named(&outs, "voting").len() == 1 && named(&outs, "end").is_empty(), "the party decides first: {outs:?}");
        assert!(p.t.ballot(id, 1, &[secret], true), "the holder still votes");
        for v in 2..=3 {
            p.t.ballot(id, v, &[secret], true);
        }
        p.t.tick_votes(2.0, &|_, _| true);
        let (_, outs) = p.flush();
        assert_eq!(named(&outs, "end").len(), 1, "{outs:?}");
        assert!(!p.t.take_silent_end(1), "the party's decision was said");
    }

    #[test]
    fn a_goodbye_mid_vote_is_not_a_silent_end_the_party_decides() {
        let mut p = Party::new(true, &[1, 2, 3]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        let id = VOTE_ID_BASE + 1;
        let notes = p.t.take_notes();
        let Some(VoteNote::Open { options, .. }) = notes.first() else { panic!("{notes:?}") };
        let secret = options.iter().position(|o| o == "dlg:00000013 Secret").unwrap();
        p.ev(1, "bye", "ann 3 1");
        for v in 1..=3 {
            p.t.ballot(id, v, &[secret], true);
        }
        p.t.tick_votes(2.0, &|_, _| true);
        let (_, outs) = p.flush();
        assert_eq!(named(&outs, "end").len(), 1, "{outs:?}");
        assert!(!p.t.take_silent_end(1), "the party's decision was said: not silent");
    }

    // The ladder gauntlet's stall-mq202-10 (11-16): Brynjolf's conversation ended with nothing said when its holder left mid-vote. Design:
    // "a goodbye should remove them from the voting sequence. A decision always needs to be made in a conversation. The vote should
    // continue as planned." The holder's goodbye waits: they are out of the vote (their ranking counts), the others decide, the line is
    // said once to every game, then the conversation ends.
    #[test]
    fn the_holders_goodbye_mid_vote_takes_them_out_of_it_and_the_party_still_decides() {
        let mut p = Party::new(true, &[1, 2, 3]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        let id = VOTE_ID_BASE + 1;
        let notes = p.t.take_notes();
        let Some(VoteNote::Open { options, .. }) = notes.first() else { panic!("{notes:?}") };
        let secret = options.iter().position(|o| o == "dlg:00000013 Secret").unwrap();
        let (frags, outs) = p.ev(1, "bye", "ann 3 1");
        assert!(named(&outs, "end").is_empty() && named(&outs, "line").is_empty() && frags.is_empty(), "the conversation waits for the party: {outs:?}");
        assert_eq!(named(&outs, "voting").iter().map(|o| (o.to, o.payload.clone())).collect::<Vec<_>>(), vec![(Some(1), format!("3 1 {id}"))]);
        assert_eq!(p.t.votes_open(), 1);
        // a resent goodbye: the same answer, nothing more
        let (_, outs) = p.ev(1, "bye", "ann 3 1");
        assert_eq!(named(&outs, "voting").len(), 1);
        assert!(named(&outs, "end").is_empty());
        // the other two decide without the holder (no longer a voter: a late ballot is ignored): Secret over the holder's Job
        p.t.ballot(id, 2, &[secret], true);
        p.t.ballot(id, 1, &[secret], true);
        p.t.tick_votes(1.0, &|_, _| true);
        assert!(p.t.take_notes().iter().all(|n| !matches!(n, VoteNote::Result { .. })), "player 3 has not locked in");
        p.t.ballot(id, 3, &[secret], true);
        p.t.tick_votes(2.0, &|_, _| true);
        let notes = p.t.take_notes();
        let r = notes.iter().find_map(|n| if let VoteNote::Result { option, to, .. } = n { Some((*option, to.clone())) } else { None });
        assert_eq!(r, Some((secret, vec![1, 2, 3])), "every game, the holder's too, is told the same decision: {notes:?}");
        let (_, outs) = p.flush();
        let lines = named(&outs, "line");
        assert_eq!(lines.len(), 1, "{outs:?}");
        assert!(lines[0].to.is_none() && lines[0].payload.contains("00000013 00000023 v"), "the party's line, to every game: {}", lines[0].payload);
        let end = outs.iter().position(|o| o.name == "end").expect("then the goodbye ends it");
        assert!(end > outs.iter().position(|o| o.name == "line").unwrap() && outs[end].to.is_none());
        assert_eq!((p.t.conversations(), p.t.votes_open()), (0, 0));
        assert!(p.t.state().said.contains(&0x23));
        // exactly once: the goodbye's resend now is the Talks' repeat; nothing is said again
        let (frags, outs) = p.ev(1, "bye", "ann 3 1");
        assert!(named(&outs, "line").is_empty() && frags.is_empty());
        p.t.tick_votes(30.0, &|_, _| true);
        assert!(!p.t.pending());
    }

    // batch-1117-0543: Freya's second conversation with Orgnar was granted and her game never opened it nor said bye: the server held
    // him for the whole scene. A granted conversation its holder's game never shows is ended after UNOPENED_SECS, once, on every screen.
    #[test]
    fn a_granted_conversation_that_never_opens_is_released() {
        let mut p = Party::new(false, &[1]);
        let (_, outs) = p.ev(1, "talk", &format!("ann 1 {NPC}"));
        assert_eq!(named(&outs, "talking").len(), 1, "{outs:?}");
        assert_eq!(p.t.conversations(), 1);
        p.t.tick_unopened(100.0);
        p.t.tick_unopened(100.0 + UNOPENED_SECS - 0.5);
        assert!(!p.t.pending(), "held while within the bound");
        // another player's `open` for it is not the holder's
        p.t.on_event(2, "open", "bob 1");
        p.t.tick_unopened(100.0 + UNOPENED_SECS);
        assert!(p.t.pending(), "past the bound: the server's goodbye waits for the flush");
        let (_, outs) = p.flush();
        let end = named(&outs, "end");
        assert_eq!(end.len(), 1, "{outs:?}");
        assert!(end[0].to.is_none(), "every game is told the NPC is free");
        assert_eq!((p.t.conversations(), p.t.released_unopened), (0, 1));
        // once: nothing more, and the NPC can be talked to again
        p.t.tick_unopened(200.0);
        assert!(!p.t.pending());
        let (_, outs) = p.ev(2, "talk", &format!("bob 1 {NPC}"));
        assert_eq!(named(&outs, "talking").len(), 1, "{outs:?}");
        assert!(named(&outs, "busy").is_empty());
    }

    // (r1129) leg 06, batch-1229-1635: Iddra at her counter in the inn, her greet held by #1 on the road outside, #2 and #3 beside her
    const COUNTER: (u32, [f32; 3]) = (0x13907, [1252.0, -111.0, 1.0]);
    const ROAD: (u32, [f32; 3]) = (0x3C, [135431.0, 12121.0, -12104.0]);
    const BESIDE: [(u32, [f32; 3]); 2] = [(0x13907, [1288.0, -45.0, 2.0]), (0x13907, [1247.0, -421.0, 0.0])];

    #[test]
    fn r1129_a_talk_is_where_the_server_has_its_speaker() {
        let near = |on: bool| {
            let at = speaker_place(on, Some(COUNTER), Some(COUNTER), Some(ROAD)).unwrap();
            [ROAD, BESIDE[0], BESIDE[1]].map(|p| by_speaker(on, p, at, PARTY_RADIUS))
        };
        assert_eq!(near(false), [true, false, false], "off, as in the run: the talk is at the player outside, the two beside her are no part of it");
        assert_eq!(near(true), [false, true, true], "on: at her counter");
        // the talker's place only where the server has none at all
        assert_eq!(speaker_place(true, None, None, Some(ROAD)), Some(ROAD));
        // the same coordinates in another space, or in no known one, are not beside her
        assert!(!by_speaker(true, (0x3C, COUNTER.1), COUNTER, PARTY_RADIUS) && !by_speaker(true, (0, COUNTER.1), COUNTER, PARTY_RADIUS));
    }

    #[test]
    fn r1129_a_holder_who_goes_out_ends_the_talk_and_one_who_was_never_seen_in_does_not() {
        for seen_in in [true, false] {
            let mut p = Party::new(false, &[1]);
            p.ev(1, "talk", &format!("ann 1 {NPC}"));
            p.t.on_event(1, "open", "ann 1");
            let at = BTreeMap::from([(0x13486, COUNTER)]);
            if seen_in {
                p.t.tick_stuck(1.0, true, true, &BTreeMap::from([(1, BESIDE[0])]), &at);
            }
            let out = BTreeMap::from([(1, ROAD)]);
            p.t.tick_stuck(10.0, true, true, &out, &at);
            p.t.tick_stuck(10.0 + LEFT_SECS - 0.1, true, true, &out, &at);
            assert!(!p.t.pending(), "a load's worth of time first");
            p.t.tick_stuck(10.0 + LEFT_SECS, true, true, &out, &at);
            assert_eq!(p.t.pending(), seen_in, "their own talk with someone the server has elsewhere is not cut");
        }
    }

    #[test]
    fn r1129_an_idle_talk_ends_only_while_a_mate_waits_at_the_speaker() {
        let at = BTreeMap::from([(0x13486, COUNTER)]);
        let run = |idle: bool, mate: bool, picks: bool| {
            let mut p = Party::new(false, &[1]);
            p.ev(1, "talk", &format!("ann 1 {NPC}"));
            p.t.on_event(1, "open", "ann 1");
            let mut here = BTreeMap::from([(1, BESIDE[0])]);
            if mate {
                here.insert(2, (COUNTER.0, [1200.0, -111.0, 1.0]));
            }
            for k in 0..(IDLE_SECS as u32 + 5) {
                if picks && k == 60 {
                    p.t.talks.convs.values_mut().for_each(|c| c.step += 1); // (a choice was said)
                }
                p.t.tick_stuck(k as f64, true, idle, &here, &at);
            }
            let ended = p.t.pending();
            let (_, outs) = p.flush();
            assert_eq!(!named(&outs, "end").is_empty(), ended);
            if ended {
                assert!(!named(&p.ev(2, "talk", &format!("bob 1 {NPC}")).1, "talking").is_empty(), "the next player has her");
            }
            ended
        };
        assert!(!run(false, true, false), "off: held for good");
        assert!(run(true, true, false), "on: #2 has waited at her long enough");
        assert!(!run(true, false, false), "nobody waits: a player reads as long as they like");
        assert!(!run(true, true, true), "it moves on: counted anew");
    }

    #[test]
    fn a_conversation_shown_in_its_holders_game_is_never_released_by_the_bound() {
        // `open` (the menu is up), or a choice in it: held as long as the player reads
        for confirm in ["open", "choose"] {
            let mut p = Party::new(false, &[1]);
            p.ev(1, "talk", &format!("ann 1 {NPC}"));
            p.t.tick_unopened(0.0);
            if confirm == "open" {
                p.t.on_event(1, "open", "ann 1");
            } else {
                p.ev(1, "choose", "ann 2 1 00000012");
            }
            p.t.tick_unopened(10.0 * UNOPENED_SECS);
            assert!(!p.t.pending(), "{confirm}: shown, not released");
            if p.t.conversations() == 1 {
                assert_eq!(p.t.released_unopened, 0);
            }
        }
    }

    // The last voter leaving: the vote still resolves by its own rule (the rankings cast; here the holder's click), never cancels.
    #[test]
    fn when_everyone_leaves_the_vote_resolves_by_the_rankings_cast() {
        let mut p = Party::new(true, &[1, 2]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        p.t.take_notes();
        let (_, outs) = p.ev(2, "bye", "bob 1 1");
        assert!(outs.is_empty() && p.t.party(1).is_some_and(|x| !x.contains(&2)), "a read-along participant's goodbye: out of the party: {outs:?}");
        p.ev(1, "bye", "ann 3 1");
        p.t.tick_votes(0.5, &|_, _| true);
        let notes = p.t.take_notes();
        assert!(notes.iter().any(|n| matches!(n, VoteNote::Result { option: 0, by_dice: false, .. })), "nobody left to wait for: the proposer's line: {notes:?}");
        let (frags, outs) = p.flush();
        assert!(named(&outs, "line")[0].payload.contains("00000012 00000022 v"));
        assert_eq!(frags.iter().filter(|f| f.info == 0x22 && !f.end).count(), 1, "its fragment once");
        assert_eq!(named(&outs, "end").len(), 1);
    }

    // The holder leaving the game for good mid-vote (talk_gone: no reconnect): the same, the conversation ends after the party's line.
    #[test]
    fn the_holder_leaving_the_game_mid_vote_still_gets_the_party_its_line() {
        use sk_papyrus::model::ModelEnv;
        let mut p = Party::new(true, &[1, 2, 3]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        p.t.take_notes();
        let id = VOTE_ID_BASE + 1;
        p.t.leave(1);
        let (frags, outs) = {
            let env = ModelEnv::new(&mut p.model);
            p.t.gone(&p.d, &env, GameDate { year: 201, month: 7, day: 17, hour: 12.0 }, "ann")
        };
        assert!(outs.is_empty() && frags.is_empty(), "not ended now: {outs:?}");
        p.t.ballot(id, 2, &[0], true);
        p.t.ballot(id, 3, &[0], true);
        p.t.tick_votes(1.0, &|pl, _| pl != 1);
        assert!(p.t.take_notes().iter().any(|n| matches!(n, VoteNote::Result { option: 0, .. })));
        let (_, outs) = p.flush();
        assert_eq!(named(&outs, "line").len(), 1);
        assert_eq!(named(&outs, "end").len(), 1, "{outs:?}");
        assert_eq!(p.t.conversations(), 0);
    }

    #[test]
    fn the_vote_window_scales_with_what_there_is_to_read() {
        let w = VoteWindow::default();
        let d = Dialogue::parse(PARTY).unwrap();
        // one line after a one-response line: the floor, as before (12.2 s raw)
        assert!((w.seconds(1, ballot_words(&d, 1, Some(0x21))) - (4.0 + 1.5 + 20.0 / 3.0)).abs() < 1e-9);
        assert_eq!(w.seconds(1, 0), PARTY_VOTE_SECONDS);
        // three lines after a one-response line: 4 + 4.5 + 36 / 3
        assert!((w.seconds(3, 3 * OPTION_WORDS + RESPONSE_WORDS) - 20.5).abs() < 1e-9);
        // more lines, more time; never past the cap
        assert!(w.seconds(6, 6 * OPTION_WORDS + 3 * RESPONSE_WORDS) > w.seconds(3, 3 * OPTION_WORDS + RESPONSE_WORDS));
        assert_eq!(w.seconds(15, 15 * OPTION_WORDS + 8 * RESPONSE_WORDS), w.cap);
        // the tie-breaker: its own floor
        assert_eq!(w.tiebreak(1, 0), PARTY_TIEBREAK_SECONDS);
        // configured (the flags): a slower reader gets more
        let slow = VoteWindow { words_per_second: 2.0, ..w };
        assert!(slow.seconds(3, 36) > w.seconds(3, 36));
        // the server's window is the one every game is sent, and it holds for that long
        let mut p = Party::new(true, &[1, 2]);
        p.t.window = VoteWindow { floor: 25.0, ..w };
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        let notes = p.t.take_notes();
        assert!(matches!(&notes[..], [VoteNote::Open { seconds, .. }] if *seconds == 25.0), "{notes:?}");
        p.t.tick_votes(24.5, &|_, _| true);
        assert!(!p.t.pending(), "still open");
        p.t.tick_votes(25.0, &|_, _| true);
        assert!(p.t.pending(), "decided at its window");
    }

    #[test]
    fn a_tie_goes_to_a_short_tie_breaker_then_the_dice() {
        let mut p = Party::new(true, &[1, 2]);
        p.ev(1, "talk", &format!("ann 1 {NPC}"));
        p.ev(1, "choose", "ann 2 1 00000012");
        p.t.take_notes();
        let id = VOTE_ID_BASE + 1;
        p.t.ballot(id, 1, &[0], true);
        p.t.ballot(id, 2, &[1], true);
        p.t.tick_votes(1.0, &|_, _| true);
        let notes = p.t.take_notes();
        let tb = VoteWindow::default().tiebreak(2, 2 * OPTION_WORDS);
        assert!(matches!(&notes[..], [VoteNote::Open { tiebreak: true, seconds, .. }] if *seconds == tb as f32), "{notes:?}");
        p.t.tick_votes(1.0 + tb - 0.1, &|_, _| true);
        assert!(!p.t.pending(), "the tie-breaker's own (scaled) window");
        p.t.tick_votes(1.0 + tb, &|_, _| true); // nobody voted again: the dice
        let notes = p.t.take_notes();
        assert!(notes.iter().any(|n| matches!(n, VoteNote::Result { by_dice: true, option: 0 | 1, .. })), "{notes:?}");
        let (_, outs) = p.flush();
        assert_eq!(named(&outs, "line").len(), 1);
    }

    #[test]
    fn fragments_run_at_their_event_so_a_chain_gated_by_the_stage_they_set_ends() {
        // with the hook the first line's fragment sets the stage, its successor and itself are no longer valid, and the
        // conversation ends after one line; without it the chain is decided against the old world and only the cap stops it
        assert_eq!(chain_lines(true), 1);
        assert!(chain_lines(false) > 20, "{}", chain_lines(false));
    }
}
