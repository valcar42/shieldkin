//! The state-change pipeline's server side (docs/design/state-pipeline.md; the client's half and the wire are
//! net/include/sk/net/StatePipe.h). Every world state change any game reports goes through here: the attribution is
//! checked (the game that simulates the causer reports it; a replica never does), the class's merge rule decides
//! (latest with a cause hold, monotonic, or grant), the winner gets one server sequence number, the ledger keeps it,
//! and every game is told in that order (the sender too: its own change is settled by the echo). A change that loses
//! is denied to its sender with the ledger's value, so the sender's game ends where everyone's does.
//!
//! Told is not shown: a fact is a value, not a step. A game shows the latest it may: a set that comes while its own change of the subject is
//! in flight (another game's, or an older echo of its own behind its newer one) is acked but not shown again (net/include/sk/net/StatePipe.h
//! Mirror::OnSet; docs/design/state-pipeline.md section 3). (r644, dest-web-race on build 417: the striker's blows took a web to stage 1 and
//! 2 32 ms apart; its echo of 1 came behind its own 2, so its game logged the server's word on 2 only, while its screen showed 1 and 2 by its
//! own blows.) No game may need every step told to it: a class whose steps matter carries their count in the value (a trap's springings, a
//! destructible's stage), and the per-step scripts (a web's OnDestructionStageChanged) are the server's own, run here once per step.
//!
//! The ledger is the truth (ledger > the story authority's live state > a game's save): it is replayed to every game
//! that joins or comes back, persisted with the campaign (`state.txt`, an append log compacted on open), survives a
//! restart, and is bounded (a cap, and in a realm an expiry). Keys are (scope, class, subject): scope 0 is the shared
//! world; other scopes are a character's or a home instance's own copy (not used yet: docs/design/housing.md).
//!
//! Gated by `--state-pipe` (main.rs); cell resets retract only with `--state-resets` (otherwise a game's engine reset
//! is corrected back to the ledger).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.state";
/// The most facts kept; past it the oldest (by sequence) goes, counted.
pub const CAP: usize = 262_144;
/// A game's own change it never had answered is undone after this on its side (StatePipe.h kTimeout); kept here for docs.
pub const CLIENT_TIMEOUT: f64 = 3.0;
/// Re-send on approach (`near`): a game that told us it attached a cell is sent the ledger's facts for that cell again, so a game's own holder
/// expiring (a death held 30 min, an order 10 min) never loses state: the server re-tells it when the subject comes near. Bounded: the same
/// (player, cell) at most once per `NEAR_EVERY` s; per tick at most `NEAR_PER_PLAYER` sets to one game and `NEAR_PER_TICK` in all (a Realm's
/// hundreds of players crossing cells cost a fixed amount per tick; the rest waits for the next).
pub const NEAR_EVERY: f64 = 30.0;
pub const NEAR_PER_PLAYER: usize = 32;
pub const NEAR_PER_TICK: usize = 512;
/// The most facts waiting to be re-sent to one game (past it the oldest asks are dropped, counted: the game's own mirror still has them).
pub const NEAR_QUEUE_CAP: usize = 4096;
/// Every game witnesses (2026-11-07, the user: "Aren't they ALL guests to the server?"): a causer-less change (a script, a trigger,
/// physics, a cell's reset: cause `s`/`r`) is reported by every game that sees it, and no game owns a cell. The first report of a new value
/// is taken at once as a provisional witness (applied and told to everyone: with one player there is nobody to wait for). It is
/// *consistent* while, for `WITNESS_WINDOW` s, no other game reports a different value of the subject; it is *confirmed* when a second game
/// reports the same value, or when the window closes with no game disagreeing. A different value from another game within the window is a
/// split: logged (`SPLIT`, the subject, its class, each game's value and when) as a likely bug, and the provisional value stands however
/// many games report the other one: agreement between games is a diagnosis, never a vote (the user, 2026-11-07). The disagreeing game is
/// told the ledger's value (its `deny`). A game changing its own word with nobody else behind the first value is a new change, not a split.
pub const WITNESS_WINDOW: f64 = 2.0;
/// --state-resets: a cell's reset retracts its facts only once every game in its space has reported the reset within this window.
pub const RESET_WINDOW: f64 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Merge {
    /// The later wins, but a lower-ranked cause cannot undo a higher one's change within `hold` seconds.
    Latest { hold: f64 },
    /// 0 -> 1 by any reporter; 1 -> 0 (a retraction) only by a script, a reset or the authority.
    Monotonic,
    /// Items and the story: through arbitration (arbitration.rs), not here.
    Grant,
    /// A trap's springings (class `trap`, docs/design/traps.md): the value counts the springings of the trap since its cell was fresh. A
    /// report names the springing it saw (its mirror's count + 1); the first report of springing n+1 is taken once (exactly once), and a
    /// report of a count the ledger already has (a second game's word on the same springing, the race's loser, a repeat) is a duplicate.
    /// Another game's report within `SPRING_RACE` s of the last springing is that same springing (two bots on two plates of one trap
    /// together: one springing). Not a witness window: a causer-less springing seen by every game is deduplicated by its count.
    Spring,
    /// (mq-run round 247) A destructible reference's destruction stage (class `dest`): it only goes forward. A report of a stage above the
    /// ledger's is taken (a heavy blow may skip stages); one at or below it is a duplicate (a second game's word on the same blow, the race's
    /// loser, a resend), and a stage back to 0 is a reset's or the authority's alone. Not a witness window: only a player's (or an owned NPC's)
    /// blow moves it, and the stage count deduplicates.
    Forward,
}

/// Another game's report of a trap within this long of its last springing is that springing, not a new one (two triggers of one trap set
/// off at one moment by two players; the second game's mirror may already hold the first springing when it reports).
pub const SPRING_RACE: f64 = 0.5;

/// A crime-faction NPC's `hostile` from a game is a crime's when that game's player raised a bounty, or struck the NPC, within this long
/// before (`Ctx::unbacked_crime`): the theft path sends the bounty before the witnesses' anger, a blow precedes the victim's turn.
pub const CRIME_WINDOW: f64 = 10.0;

/// (name, merge). The same table as StatePipe.h kClasses.
pub const CLASSES: &[(&str, Merge)] = &[
    ("door", Merge::Latest { hold: 20.0 }),
    ("lock", Merge::Latest { hold: 20.0 }),
    ("death", Merge::Monotonic),
    ("enable", Merge::Latest { hold: 0.0 }),
    ("act2", Merge::Latest { hold: 20.0 }),
    ("cont", Merge::Grant),
    ("item", Merge::Grant),
    ("furn", Merge::Latest { hold: 0.0 }),
    ("equip", Merge::Latest { hold: 0.0 }),
    ("rotor", Merge::Latest { hold: 20.0 }),
    ("solved", Merge::Monotonic),
    ("hostile", Merge::Latest { hold: 0.0 }),
    ("target", Merge::Latest { hold: 0.0 }),
    ("bounty", Merge::Latest { hold: 0.0 }),
    ("trap", Merge::Spring),
    // (mq-run round 130) a placed leveled actor's pick: the NPC_ the server rolled for it (leveledpick.rs); the server's word only
    ("lvl", Merge::Latest { hold: 0.0 }),
    // (mq-run round 247) a destructible's destruction stage (Merge::Forward; StatePipe.h kDest)
    ("dest", Merge::Forward),
    // (mq-run round 270) an actor's head off (1): the server's decapitation (a clip's `Decapitate`, killmoves.rs / execution.rs); the
    // server's word only (AUTHORITY_ONLY); every game applies it by the engine's `Actor::Decapitate` (StatePipe.h kHead)
    ("head", Merge::Monotonic),
    // (mq-run round 276) a map marker the party discovered (1: on every member's map, can fast travel): subject the marker reference.
    // Only grows: a game reports its own player's discovery (cause p), main.rs checks it (travel.rs `mark_check`: a real marker, the
    // player near it); the seed and the story's AddToMap(true) are the server's own (`set_authority`). StatePipe.h kMark.
    ("mark", Merge::Monotonic),
    // (mq-run round 292) a party member used this activator (1): subject an activator whose script acts only for the local player
    // (tools/linux/use_facts.json, `USE_TABLE`). Only grows: a game reports its own player's activation (cause p), main.rs checks it
    // (`use_check`: in the table, placed in the world data, the player near it); every other game activates it as its own player once
    // (client ActivatorFacts). StatePipe.h kUse.
    ("use", Merge::Monotonic),
    // (mq-run round 392) a player's seat on MQ101's cart ride (rideseats.rs): subject `CHARACTER | session id`, value its party slot
    // (1-based) while it rides, 0 when not; the server's word only (AUTHORITY_ONLY). State class 20 (StatePipe.h kRide).
    ("ride", Merge::Latest { hold: 0.0 }),
    // (r565) the open/close state a server script left on an object by animation alone (storyfacts.rs `anim_state`: PlayAnimation /
    // PlayAnimationAndWait / PlayGamebryoAnimation of an open/close event pair on a placed reference that is no door, actor or two-state
    // activator: Ustengrav's sprint gates, dunUstenPuzGateSCRIPT). Value `pair << 1 | open` (storyfacts.rs ANIM_PAIRS); the server's word
    // only (AUTHORITY_ONLY). State class 21 (StatePipe.h kAnim: proposed, out/reports/r565/proposed-client.diff).
    ("anim", Merge::Latest { hold: 0.0 }),
    // (r1032) which marker of its furniture an actor is on (seatmarkers.rs `encode`: the furniture and the marker in one value, 0 none),
    // beside its `furn` fact; the server's word only (AUTHORITY_ONLY). State class 22 (StatePipe.h kSeatMk).
    ("seatmk", Merge::Latest { hold: 0.0 }),
];

/// (mq-run round 292) `SK_USE_FACTS` (default on): the server ledgers a party member's use of a table activator (class `use`); 0: every
/// report denied (each game keeps its own, as before).
pub fn use_facts_on() -> bool {
    std::env::var("SK_USE_FACTS").map_or(true, |v| v != "0")
}

/// (mq-run round 292) The activators whose script acts only for the local player (`akActivator == Game.GetPlayer()`), so one player's use
/// changes only that player's game: tools/linux/use_facts.json (round 289's scanner, server-rs/sk-papyrus/examples/useonly.rs, then a
/// person's review), built into the server. The table alone decides which references get the `use` fact.
const USE_TABLE_JSON: &str = include_str!("../../tools/linux/use_facts.json");

/// The reference is in the `use` table.
pub fn use_table(subject: u32) -> bool {
    static TABLE: std::sync::OnceLock<BTreeSet<u32>> = std::sync::OnceLock::new();
    TABLE
        .get_or_init(|| {
            USE_TABLE_JSON
                .lines()
                .filter_map(|l| u32::from_str_radix(l.split_once(':')?.0.trim().trim_matches('"'), 16).ok())
                .collect()
        })
        .contains(&subject)
}

/// (mq-run round 292) How near the reporter's player must be to an activator it says it used, by the server's own place data. A use is
/// at arm's reach (the engine's activate distance is about 150-180 units; a VR hand reaches a little farther), unlike a blow (`DEST_NEAR`:
/// an arrow): 1024 leaves room for the position stream's lag and the pilot's approach, and still refuses a report from another room.
pub const USE_NEAR: f32 = 1024.0;

/// (mq-run round 292) Main.rs's check of a game's `use` report (`Ctx::use_refuse`), `dest_check`'s shape with `USE_NEAR` and no skips:
/// `placed` the story's world model's answer (None: no world data on this server: refused, the reference cannot be checked), `me` the
/// reporter's player (space 0: unknown, refused), `space` the space the report names.
pub fn use_check(subject: u32, placed: Option<Option<(u32, [f32; 3])>>, me: Option<(u32, [f32; 3])>, space: u32) -> Option<&'static str> {
    if !use_table(subject) {
        return Some("not an activator in the use table (tools/linux/use_facts.json)");
    }
    near_check(placed, me, space)
}

/// (r558) `use_check` without the use table: a placed reference, in the space the report names, the player in that space within
/// `USE_NEAR` (playeruse.rs: a player's press on any activator).
pub fn near_check(placed: Option<Option<(u32, [f32; 3])>>, me: Option<(u32, [f32; 3])>, space: u32) -> Option<&'static str> {
    let Some(placed) = placed else { return Some("no world data on this server") };
    let Some((rspace, rpos)) = placed else { return Some("not a placed reference in the world data") };
    if space != 0 && space != rspace {
        return Some("the report names another space than the reference's");
    }
    let Some((pspace, ppos)) = me.filter(|m| m.0 != 0) else { return Some("the reporter's player is nowhere the server knows") };
    if pspace != rspace {
        return Some("the reporter's player is in another space");
    }
    let d2: f32 = (0..3).map(|i| (ppos[i] - rpos[i]).powi(2)).sum();
    if d2 > USE_NEAR * USE_NEAR {
        return Some("the reporter's player is not near it");
    }
    None
}

/// (mq-run round 270) `SK_HEAD_FACTS` (default on): the server ledgers a decapitation as the actor's `head` fact; 0: not (the head stays
/// on every screen, as before).
pub fn head_facts_on() -> bool {
    std::env::var("SK_HEAD_FACTS").map_or(true, |v| v != "0")
}

/// (mq-run round 247) A `dest` report is taken only from a player in the reference's space within this distance of it (game units): the
/// reach of a bow shot across a loaded interior cell (a blow, a spell or an arrow broke it). Farther, or in another space, it is refused.
pub const DEST_NEAR: f32 = 4096.0;

/// (mq-run round 271) The at-load guard (`Pipe::load_guard`, `SK_LOAD_GUARD`). A game that has just arrived in a space shows its own save's
/// state there until its puppet code puts the ledger's on, and its scans may read that state back as a causer-less change. A causer-less
/// report of one of these classes that contradicts a fact the ledger had already when the reporter arrived (the fact's sequence number at or
/// below the ledger's then: the game was told it, or will be, before it got here), sent within `LOAD_WINDOW` s of arriving, is that save's,
/// not news: refused (`load`) and the reporter told the ledger's. The window is the client's own at-load reach: kLoadSettle 3 s (StatePipe.h)
/// + the puzzle scan's gap 2.5 s + its period 1 s (StatePipe.cpp kPuzzleGap, kScanEvery). Acks cannot replace it: the away game of
/// sc-act2-script-away (batch-1202-1432) had acked the gate's fact while away, and its engine still loaded the save's closed gate.
pub const LOAD_GUARD_CLASSES: [&str; 4] = ["door", "lock", "act2", "enable"];
pub const LOAD_WINDOW: f64 = 6.5;

/// (mq-run round 286) A two-state activator's settle time: how long its animation runs from the moment its state is set (Karthspire's
/// drawbridge 0004EFBA lowers for 11.333 s; Nordic and Dwemer retractable bridges 3.333 s). While it moves, a game's reading of it is
/// mid-animation (default2StateActivator flips `isOpen` only when its animation ends), never news: batch-1202-1033 2bfe5bbf, Bjorn's game
/// opened the bridge at 11:31:45.283 and its door sink told "shut" 6.3 s later, and the three games relayed open/shut ten times in 0.3 s.
/// A causer-less (`s`/`r`) report that reverses an act2 fact within this long of the fact being set is refused (`settle`), the reporter told
/// the ledger's; one that restates it is the usual duplicate. The per-reference times are tools/linux/activator_settle.json (round 283,
/// read from each base's model: 82 refs), built into the server; a reference not in it gets `ACT2_SETTLE_DEFAULT` (the common 3.0-3.333 s
/// bridges and gates). Each table time gets `ACT2_SETTLE_MARGIN` (the pilot's own margin, round 283). `SK_ACT2_SETTLE=0` turns it off.
pub const ACT2_SETTLE_DEFAULT: f64 = 3.5;
pub const ACT2_SETTLE_MARGIN: f64 = 0.7;
const ACT2_SETTLE_TABLE: &str = include_str!("../../tools/linux/activator_settle.json");

/// (round 508) The classes of shared world state a game may change only as its own player's (or its own NPC's) act: `Pipe::world_strict`.
pub const WORLD_CLASSES: &[&str] = &["door", "lock", "enable", "act2"];

/// (round 508) `SK_WORLD_STRICT` (default on): `Pipe::world_strict`; 0 the old rules.
pub fn world_strict_on() -> bool {
    std::env::var("SK_WORLD_STRICT").map_or(true, |v| v != "0")
}

/// (r970, item N4) `SK_NPC_EQUIP_REFUSED` (default on; 0: an NPC's weapon from a game is taken unless the server runs it now, as before):
/// `Pipe::equip_refused`. What an NPC holds in its right hand is the server's (its sim's `equip` fact, else the loadout the server's own
/// fights give it: `Ctx::placed`), whoever is said to run it: a game's word that its engine, a script or a cell's reset put something else
/// there is refused and that game put back. A player's own act on it (cause p: a disarm) is the player's, as at a door.
pub fn npc_equip_refused_on() -> bool {
    std::env::var("SK_NPC_EQUIP_REFUSED").map_or(true, |v| v != "0") // (r970, 12-23) default on; `0`: a game's engine arms an NPC for everyone
}

/// (r909, 12-21) `SK_REFUSAL_PUTS_BACK` (default on; 0: off): `Pipe::put_back`. A refused claim about shared state is always answered
/// with the server's value, also where the ledger holds no fact for it (r906's open gap, r882's default path: a game's `target` on an
/// NPC the server fights nobody with was refused with a bare `deny`, so the claiming game kept its own claim while the others never saw
/// it: a split).
pub fn refusal_puts_back_on() -> bool {
    std::env::var("SK_REFUSAL_PUTS_BACK").map_or(true, |v| v.trim() != "0") // (r909, 12-21)
}

/// (r1119) `SK_SEED_TOLD` (default on since 2026-12-29; =0 is the old recipient, the claimant alone): `Pipe::seed_told`. A refused causer-less claim on a door, lock, enable
/// or two-state activator the ledger has no fact of makes the data's placed state a fact (rule 1-world). That fact was told to the claimant
/// alone ("the others show it already"), yet every game with the cell owes it (desync.rs `on_change`), and a game never told it neither
/// holds it, nor acks it, nor sends a digest for it: it is found right only at its next periodic digest, up to 1.5 s later. Build 475e,
/// section 00-mq101-368-380: doors 00091583/87 (seq 1189, 1190) at 18.55, #2's ack still 1188 at 20.074, `SHOWN #2 .. after 1.52 s`.
pub fn seed_told_on() -> bool {
    std::env::var("SK_SEED_TOLD").map_or(true, |v| v.trim() != "0") // (r1119, 12-29) default on; `0`: told to the claimant alone
}

/// (r1126, 12-29) `SK_OWED_TOLD` (default on; 0: off): `Pipe::untold`. Every ledger change is owed by every game that has its cell
/// (desync.rs `on_change`), so every change goes to every game, in the pass that made it, whichever site made it. r1119 closed one site
/// that told the claimant alone; rule 0a (an NPC's weapon, r970) still made its fact and dropped the `set`.
pub fn owed_told_on() -> bool {
    std::env::var("SK_OWED_TOLD").map_or(true, |v| v.trim() != "0") // (r1126, 12-29)
}

/// (r918, 12-21) `SK_REFUSAL_ANSWERED_ONCE` (default on; 0: off): `Pipe::once`. A refused claim is answered ONCE: the verdict (`deny`)
/// and the server's fact (`set`) go to the claimant for each distinct claim (game, class, subject, value, on the fact the ledger holds
/// then); the game holds that fact from then on (its mirror, the delivery layer's replay at a resume and a load). The same claim made
/// again is counted; the fact is not sent again before `REFUSAL_REANSWER` s have passed (the rate limit: a game that lost it is put
/// right once a minute, never per claim), the verdict only while its bucket has a token (`VERDICT_BURST`, `VERDICT_PER_S`: a real
/// game's change in flight is undone by its verdict, a flood is not answered line for line), and nothing is logged per claim. A
/// causer-less or NPC-caused claim (the game's engine, not its player's act) made `REFUSAL_DIVERGES` times after its answer is a
/// divergence, reported once with the evidence. A game's load (`Pipe::loaded`) and its leaving forget what it was told.
/// The fault (r915, tools/test/save_truth_wire.py --strict): `deny` sent the ledger's `set` beside EVERY refusal, with no memory of
/// what the claimant already held, so a modified game that wrote its save back every 2 s was told the server's seat 30 times in 60 s
/// (r909's put-back made sure the ledger always has a fact to say, so every refused class did this). Off: that.
pub fn refusal_once_on() -> bool {
    std::env::var("SK_REFUSAL_ANSWERED_ONCE").map_or(true, |v| v.trim() != "0") // (r918, 12-21)
}

/// (r918, `Pipe::once`) the fact is sent again to a game that keeps making an answered claim at most once in this many seconds
pub const REFUSAL_REANSWER: f64 = 60.0;
/// (r918) an answered claim (not the player's own act) made again this many times is a divergence: reported once
pub const REFUSAL_DIVERGES: u32 = 3;
/// (r918) distinct claimed values remembered per game and subject; one past these is treated as a repeat (a game cycling values)
pub const REFUSAL_VALUES: usize = 4;
/// (r918) the verdict bucket of one game's repeats on one subject: this many at once, refilled at `VERDICT_PER_S`
pub const VERDICT_BURST: f64 = 6.0;
pub const VERDICT_PER_S: f64 = 2.0;
/// (r918) what the server remembers of its answers, in all: past this the stale ones go (a game whose claim was forgotten is answered again)
pub const REFUSAL_MEMORY: usize = 16384;

/// (r918, `Pipe::once`) What one game was answered about one subject.
#[derive(Clone, Debug)]
struct Answered {
    /// the ledger fact the answer carried (its sequence number; 0: the server had no value to say)
    seq: u64,
    /// the claimed values answered since
    values: Vec<i32>,
    /// when the fact was last sent to this game for this subject
    at: f64,
    /// claims made again after their answer, the first and the last of them
    repeats: u32,
    since: f64,
    last: f64,
    /// the divergence was reported
    said: bool,
    tokens: f64,
    token_at: f64,
}

/// (r909, `Pipe::put_back`) The server's own value of a subject the ledger holds no fact for, by class. `target`, `hostile`, `furn`:
/// 0, since every target, anger and seat the server decides is ledgered when it is decided (`set_authority`: its fights, its crime
/// rule, its sim's and its story's seats), so no fact is "none". A door's, a lock's, an enable's and a two-state activator's: the
/// data's placed state (`placed`, main.rs from the story's model: `placed_open`, `placed_locked`, `ref_enabled`), None where the data
/// has none. Every other class: None (a death, a use, a discovery, a springing and a destruction stage are one-way in the engine: a
/// value does not undo them; the rest are the server's word only). (r970) `equip`: what the server's loadout puts in its right hand.
pub fn server_default(cls: &str, placed: Option<i32>) -> Option<i32> {
    match cls {
        "target" | "hostile" | "furn" => Some(0),
        c if WORLD_CLASSES.contains(&c) || c == "equip" => placed,
        _ => None,
    }
}

/// (r513) the caps' base words: with `world_strict` when strict, so a game stops sending causer-less world reports (the server refuses
/// them) and takes a granted lever's children from the act2 facts only (client PuppetRules.h `kWorldStrictCap`).
pub fn caps_base(strict: bool) -> &'static str {
    if strict { "facts resume time world_strict" } else { "facts resume time" }
}

/// (round 508) A legacy `SetOpen` refused by `Pipe::unprompted_set_open`: what to log, and what to send its reporter (once).
#[derive(Debug, Clone)]
pub struct Unprompted {
    pub form: u32,
    pub reported: i32,
    /// the server's value (the ledger's act2, else the world store's accepted state, else the data's placed one), None: it has none
    pub server: Option<i32>,
    /// the server's `SetOpen` for the reporter alone; None when it was put back to this value already (no loop) or there is none
    pub send: Option<Vec<u8>>,
    pub why: String,
    /// (round 508b) the report says what the server already holds (a game whose engine moved it as the server did): a no-op, not a
    /// refusal; the caller logs nothing and relays nothing
    pub agrees: bool,
}

/// The settle time of two-state activator `subject` (the server's form id), seconds.
pub fn act2_settle(subject: u32) -> f64 {
    static TABLE: std::sync::OnceLock<BTreeMap<u32, f64>> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        ACT2_SETTLE_TABLE
            .lines()
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                let k = u32::from_str_radix(k.trim().trim_matches('"'), 16).ok()?;
                let v: f64 = v.trim().trim_end_matches(',').trim().parse().ok()?;
                Some((k, v))
            })
            .collect()
    });
    t.get(&subject).map_or(ACT2_SETTLE_DEFAULT, |s| s + ACT2_SETTLE_MARGIN)
}

/// (mq-run round 247) Main.rs's check of a game's `dest` report (`Ctx::dest_refuse`). `placed`: the story's world model's answer for the
/// subject (None: no world model loaded on this server, the check of the reference is skipped; Some(None): not a placed reference; Some((space,
/// pos))): where it is). `me`: the reporter's player (its space, 0 unknown, and position). `space`: the space the report names.
/// OPEN: the catalogue export has no DEST records, so "is it destructible" and "how many stages" are not checked yet (docs/design/shared-world.md).
pub fn dest_check(placed: Option<Option<(u32, [f32; 3])>>, me: Option<(u32, [f32; 3])>, space: u32) -> Option<&'static str> {
    let Some(placed) = placed else { return None };
    let Some((rspace, rpos)) = placed else { return Some("not a placed reference in the catalogue") };
    if space != 0 && space != rspace {
        return Some("the report names another space than the reference's");
    }
    let Some((pspace, ppos)) = me else { return Some("no player of the reporter's") };
    if pspace != 0 && pspace != rspace {
        return Some("the reporter's player is in another space");
    }
    let d2: f32 = (0..3).map(|i| (ppos[i] - rpos[i]).powi(2)).sum();
    if pspace != 0 && d2 > DEST_NEAR * DEST_NEAR {
        return Some("the reporter's player is not near it");
    }
    None
}

/// Classes only the server ever sets: a game's report of one is refused whatever its cause (leveledpick.rs: a game's own roll is
/// exactly what the fact replaces).
pub const AUTHORITY_ONLY: &[&str] = &["lvl", "head", "ride", "anim", "seatmk"];

pub fn merge_of(cls: &str) -> Option<Merge> {
    CLASSES.iter().find(|c| c.0 == cls).map(|c| c.1)
}

/// A cause's rank: an NPC's doing never undoes a player's (or a script's) within the hold.
pub fn rank(cause: char) -> u8 {
    match cause {
        'a' => 3,
        'p' | 's' | 'r' => 2,
        _ => 1,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub cls: String,
    pub subject: u32,
    pub value: i32,
    pub cause: char,
    pub causer: u32,
    pub space: u32,
    pub cell: u32,
    pub oseq: u32,
    pub scope: u32,
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

pub fn parse_change(payload: &str) -> Option<Change> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    if t.len() != 8 && t.len() != 9 {
        return None;
    }
    merge_of(t[0])?;
    let cause = t[3].chars().next().filter(|c| t[3].len() == 1 && "pnsra".contains(*c))?;
    let c = Change {
        cls: t[0].to_string(),
        subject: hex(t[1]).filter(|&s| s != 0)?,
        value: t[2].parse().ok()?,
        cause,
        causer: hex(t[4])?,
        space: hex(t[5])?,
        cell: hex(t[6])?,
        oseq: t[7].parse().ok()?,
        scope: if t.len() == 9 { hex(t[8])? } else { 0 },
    };
    Some(c)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub value: i32,
    pub cause: char,
    pub causer: u32,
    pub by: u16,
    pub oseq: u32,
    pub sseq: u64,
    pub at: f64,
    pub cell: u32,
    pub space: u32,
}

/// What the server knows about the reporter's right to report this change (main.rs fills it from its own tables). No game is
/// preferred: there is no host and no cell owner here (every game is a guest of the server).
#[derive(Debug, Default, Clone, Copy)]
pub struct Ctx {
    /// cause 'n': the causer NPC's current owner, if the server has one that is reporting it.
    pub causer_owner: Option<u16>,
    /// the subject is an NPC the server simulates (simhost.rs's driven set): its actor classes (`SERVER_CLASSES`) are the
    /// server's own facts (`set_authority`); every game is a puppet of them and never reports them
    pub server_sim: bool,
    /// cause 'n': the causer is an NPC the server simulates: what it did is the server's to say (its sim's events), never a game's
    pub causer_server_sim: bool,
    /// the games in the subject's space now, the reporter's included (a reset retracts once all of them saw it)
    pub in_space: u16,
    /// class `hostile`: the subject has a crime faction (a villager, a guard, a soldier) and the server knows no crime of the reporter's
    /// player a moment ago (a bounty it raised, a blow it struck on the subject): the anger is that game's own (a save's angry flag, its
    /// engine's own fight), not a crime of the party's, and is refused. batch-1120-0542 / -0655 / -1115 leg 1, Riverwood.
    pub unbacked_crime: bool,
    /// class `death`: the subject is a story NPC the party must never lose (never-remove-story-npcs): a running quest's alias holds it
    /// (story.rs `holds`), it has a crime faction (a villager, a guard, a merchant: its fight with the party is a crime's, never a quest's
    /// foe), the server does not fight the party with it, and its killer is a player, a player's body or another crime-faction NPC (a
    /// town fight), not the world's (a dragon, a wolf, a bandit: the story kills its own). Its death is refused: every game puts it back
    /// up (the Guardian, client Story.cpp), and no game shows it dead. batch-1120-1949 leg 1: Gerdur killed in the host's crime fight
    /// stayed dead as "a foe of the party".
    pub story_keeps: bool,
    /// class `death` (mq-run round 401, `story_death`): the subject is an actor a running quest's alias holds and the report is a
    /// game's: the server did not cause this death (its own fights' and scripts' deaths are `set_authority`'s, never a report). Refused
    /// like `story_keeps`: no ledger fact, so no OnDeath on the story and no kill-set stage on a game's word.
    pub story_death: bool,
    /// class `furn`: the game that owns the subject NPC now (its engine runs it), with `--owner-seats`: a game-owned NPC's seat is its
    /// owner's to report. Another game's causer-less word on it is its replica's (a puppet that never sits), refused. mq-run round 54:
    /// 3d6ee449 leg 0, Bjorn's and Freya's `furn 000654ED=0` (s) witnessed over the host's seat on the headsman's block 1 s after it.
    pub subject_owner: Option<u16>,
    /// class `dest` (mq-run round 247): why main.rs's check of the report refuses it (the reference is not placed in the catalogue, its
    /// reporter's player is in another space or farther than `DEST_NEAR`, the stage past the reference's last), or None (taken by the rule)
    pub dest_refuse: Option<&'static str>,
    /// class `mark` (mq-run round 276): why main.rs's check refuses a game's discovery (travel.rs `mark_check`), or None
    pub mark_refuse: Option<&'static str>,
    /// class `use` (mq-run round 292): why main.rs's check refuses a game's use (`use_check`), or None
    pub use_refuse: Option<&'static str>,
    /// (mq-run round 271) the reporter's arrival in the change's space: (when, on this call's clock; the ledger's sequence number then).
    /// None: unknown, or the report names another space than the one it is in (the at-load guard does not apply)
    pub arrived: Option<(f64, u64)>,
    /// (round 508) the data's placed value of the subject where the ledger has none (main.rs: `enable` from the story's
    /// `ref_enabled`, the scripts' or the plugin's), the server's value a refused causer-less report is put back to. None: the data has none.
    pub placed: Option<i32>,
}

/// `Ctx::story_keeps`: a death the server refuses. `crime`: the subject has a crime faction; `world_killer`: an NPC with none killed it
/// (a dragon, a wolf, a bandit: the story's or the world's kill, as Helgen's dragon's); `server_fights`: the server fights the party with
/// it (a foe by the server's own rule); `story_holds`: a running quest's alias holds it. A player, a player's body, a town fight's NPC or
/// an unknown killer: kept.
pub fn story_keeps(c: &Change, crime: bool, world_killer: bool, server_fights: bool, story_holds: bool) -> bool {
    c.cls == "death" && c.value != 0 && crime && !world_killer && !server_fights && story_holds
}

/// `Ctx::story_death` (mq-run round 401): a game's report of the death of an actor a running quest's alias holds (`story_holds`), with
/// the rule on (`strict`: story.rs `story_death_strict_on`, and the server fights: without `--server-combat` the games' engines are the
/// only fights there are). Whatever the cause in that game (an NPC's kill, a fall, a script, a blow the server never took): the server
/// kills a story actor itself (fights.rs, blows.rs, the story's Kill) and ledgers it as the authority. Leg 6, batch-1206-1539: a raised
/// Sahloknir (MQ106 alias 47, no crime faction) in the host's engine; his reported death would have run OnDeath and set MQ106 150.
pub fn story_death(c: &Change, story_holds: bool, strict: bool) -> bool {
    c.cls == "death" && c.value != 0 && story_holds && strict
}

/// (strict.rs guard 2; r939) How a game says an NPC the server has alive died: every path is refused, the path only names what the server
/// would have to decide itself for that death to happen (the refusal's log line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeathPath {
    /// another NPC killed it (cause `n`), or a fall / trap the engine credits to an actor
    ByNpc,
    /// a script in the reporter's Papyrus VM (cause `s`)
    ByScript,
    /// a player's blow (cause `p`)
    ByPlayer,
    /// no cause (a fall, a causer-less engine death)
    Other,
}

impl DeathPath {
    pub fn of(cause: char) -> DeathPath {
        match cause {
            'p' => DeathPath::ByPlayer,
            'n' => DeathPath::ByNpc,
            's' => DeathPath::ByScript,
            _ => DeathPath::Other,
        }
    }

    pub fn why(self) -> &'static str {
        match self {
            DeathPath::ByPlayer => "a player's kill the server's health for it does not have (fights.rs, npchealth.rs)",
            DeathPath::ByNpc => "an NPC's kill in that game: NPCs fight on the server only",
            DeathPath::ByScript => "a script in that game's VM: the server's scripts decide",
            DeathPath::Other => "a causer-less death in that game (a fall, a trap): the server has no such death",
        }
    }
}

/// The actor classes a server-simulated NPC's own state lives in: written only by the server's sim (`set_authority`): its seat, its right
/// hand, its life (the sim's combat decides it) and whom it fights (the sim's combat AI).
pub const SERVER_CLASSES: &[&str] = &["furn", "equip", "death", "target"];

/// The class's index in `CLASSES` (StatePipe.h's Cls): the bit of a digest's class mask.
pub fn class_index(cls: &str) -> Option<usize> {
    CLASSES.iter().position(|c| c.0 == cls)
}

/// FNV-1a 64: the digest's hash (StatePipe.h Digest, the same bytes on both sides).
pub fn fnv1a(h: u64, bytes: &[u8]) -> u64 {
    let mut h = h;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
pub const FNV_OFFSET: u64 = 0xcbf29ce484222325;

/// One fact's line in a digest, in canonical order (class name, then subject): `<class> <SUBJECT> <value>\n`.
pub fn digest_line(cls: &str, subject: u32, value: i32) -> String {
    format!("{cls} {subject:08X} {value}\n")
}

/// A provisional witness of a causer-less change (`WITNESS_WINDOW`).
#[derive(Debug, Clone)]
struct Witness {
    value: i32,
    at: f64,
    /// each game's latest word in the window: (value, when)
    votes: BTreeMap<u16, (i32, f64)>,
    split: bool,
}

/// A message to send: (to whom, name, payload). `None`: every joined game (the sender too).
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: Option<u16>,
    pub name: &'static str,
    pub payload: String,
}

type Key = (u32, String, u32); // (scope, class, subject)

#[derive(Default)]
pub struct Stats {
    pub accepted: u64,
    pub duplicates: u64,
    pub held: u64,
    pub not_reporter: u64,
    pub monotonic: u64,
    pub grant: u64,
    pub malformed: u64,
    pub unset: u64,
    pub resets_ignored: u64,
    pub evicted: u64,
    pub expired: u64,
    pub replayed: u64,
    pub asks: u64,
    pub near_asks: u64,
    pub near_sent: u64,
    pub near_skipped: u64,
    /// causer-less changes: confirmed by a second game, confirmed by nobody disagreeing (alone in the window), splits (the first witness
    /// stands), a late witness of a value the ledger has already moved on from
    pub confirmed_peer: u64,
    pub confirmed_alone: u64,
    pub splits: u64,
    pub stale_witness: u64,
    /// trap springings taken, and reports that were another game's word on a springing just taken (SPRING_RACE)
    pub springs: u64,
    pub spring_races: u64,
    /// destruction stage advances taken (`dest`), and reports refused by main.rs's check (`Ctx::dest_refuse`), the switch or the forward rule
    pub dest_advances: u64,
    pub dest_refused: u64,
    /// (mq-run round 271) causer-less reports refused by the at-load guard (a just-arrived game's save, LOAD_WINDOW)
    pub at_load_refused: u64,
    /// (round 508) causer-less world reports refused (`world_strict`)
    pub unprompted_refused: u64,
    /// (r909, `put_back`) refusals with no ledger fact answered with the server's own value (ledgered then, told to every game)
    pub put_back: u64,
    /// (r909) ... and refusals of a world class the server has no value for at all (none in the ledger, none in its data): not answered
    pub put_back_none: u64,
    /// (mq-run round 286) causer-less act2 reversals refused while the object still moves (act2_settle)
    pub settle_refused: u64,
    /// (r918, `once`) answered claims made again; of those, the ones whose fact was not sent again, the ones whose verdict was not
    /// sent either (the bucket), and the claims reported as a divergence (once each)
    pub refusal_repeats: u64,
    pub refusal_facts_held: u64,
    pub refusal_verdicts_held: u64,
    pub refusal_divergences: u64,
}

pub struct Pipe {
    ledger: BTreeMap<Key, Entry>,
    by_seq: BTreeMap<u64, Key>,
    /// cell -> the shared facts whose subject is in it (re-send on approach)
    by_cell: BTreeMap<u32, BTreeSet<Key>>,
    /// per game: facts to re-send (drained a bounded few per tick), and when each (game, cell) was last asked for
    near_queue: BTreeMap<u16, VecDeque<Key>>,
    near_last: BTreeMap<(u16, u32), f64>,
    /// causer-less changes still in their witness window
    witnesses: BTreeMap<Key, Witness>,
    /// --state-resets: per cell, who reported its reset lately
    reset_votes: BTreeMap<u32, BTreeMap<u16, f64>>,
    /// per (cell, class mask): the ledger's digest of that cell (count, hash), dropped when one of its facts changes
    digests: BTreeMap<(u32, u32), (u32, u64)>,
    /// ledger changes since the last `take_changes` (class, subject, cell, when): the desync tracker's "every game must show this now"
    changes: Vec<(String, u32, u32, f64)>,
    /// (r1126, `SK_OWED_TOLD`) the shared facts told to every game since the last `untold`: (class, subject) -> the sequence number told
    told: BTreeMap<(String, u32), u64>,
    /// (r1096) what `refile` moved since the last `take_moves`
    moves: Vec<(String, u32, u32, u32)>,
    /// standing facts: restored from the campaign's file or seeded from its done stages at start (`seed_authority`). They are the world as
    /// the run found it, not a change made in this run, so a merge rule's `hold` does not keep a lower-ranked change off them. Without it the
    /// campaign's seeded Helgen Keep gate (MQ101's lever, cause `a`, stamped at the server's start) refused every game's script for 20 s:
    /// batch-1118-0048 sc-act2-script-*, the scene's SetOpen false 16.5 s after a fresh server start was held, each game showed its own
    /// value and the gate flipped between them. Any later put of the key is a change of this run and leaves the set.
    standing: BTreeSet<Key>,
    // Placed corpses are world defaults, never 1000+ synthetic kills replayed on join.
    starts_dead: BTreeSet<u32>,
    /// (mq-run round 324, `SK_ACT2_VM_OWNS`) the two-state activators whose `act2` state the server's VM set by a script's Activate
    /// (`set_vm_owned`: the pillar puzzle's gate): the scripts on the server decide it, so a game's report with no player's use behind
    /// it (any cause but `p`) of another value is that game's own engine out of step, corrected to that game alone whenever it comes
    /// (`vm_refusal`, `authority_over`), not only within the class's hold. A player's own use is arbitrated as before.
    vm_owned: BTreeSet<u32>,
    /// (mq-run round 402, `SK_TRIGGER_ENABLE_FACTS`) the references whose `enable` state a trigger's script on the server switched
    /// (`set_vm_enable`: Helgen's attack markers under dunCGEnableDisableScript's boxes, what a set-stage trigger's fragment switches):
    /// the server's scripts decide it from the players' poses, so a game's own word of another value (its engine fired a box the
    /// server did not, or not yet) is refused whatever its cause, the reporter alone put back (`vm_refusal`). There is no player's
    /// use of an enable state to arbitrate.
    vm_enable: BTreeSet<u32>,
    /// ... and the (reference, refused value) pairs already logged: one line each
    vm_corrected: BTreeSet<(u32, i32)>,
    sseq: u64,
    pub epoch: u32,
    path: Option<PathBuf>,
    log: Option<std::fs::File>,
    /// a realm forgets a fact this long after it was set (its cells reset with nobody in them); a campaign keeps them
    pub ttl: Option<f64>,
    /// --state-resets: a cell reset reported by its cell owner retracts that cell's facts (otherwise the ledger is put back)
    pub resets: bool,
    /// (mq-run round 111) puzzle pillars the server holds by their script's rule (puzzles.rs): a `rotor` report is a press request.
    /// None (SK_SERVER_PUZZLES=0, or no story): Merge::Latest as before.
    pub puzzles: Option<crate::puzzles::Puzzles>,
    /// (r586) presses are the server's input (playeruse.rs, SK_PLAYER_USE_INPUT): a game's `rotor` report on a held pillar is never a
    /// press request (its player's press already reached the VM by `shieldkin.use`); refused, the game told the server's face.
    pub rotor_input: bool,
    /// the matrix's baseline: no attribution check, no merge rule, no deny (relay everything in arrival order)
    pub permissive: bool,
    /// the server decides traps (class `trap`, Merge::Spring); off (--no-state-traps): every trap report is denied
    pub traps: bool,
    /// (mq-run round 247, `SK_DEST_FACTS`, default on) the server holds destructibles' stages (class `dest`, Merge::Forward); off: every
    /// `dest` report is denied (each game keeps its own, as before)
    pub dest: bool,
    /// (mq-run round 271, `SK_LOAD_GUARD`, default on) the at-load guard (LOAD_WINDOW); off: such a report is taken as before
    pub load_guard: bool,
    /// (round 508, `SK_WORLD_STRICT`, default on: `world_strict_on`) a game changes shared world state (`WORLD_CLASSES`) only as its
    /// own player's act (cause p) or its own NPC's (cause n, the causer's owner: the server does not run every NPC yet). A causer-less
    /// report (s: a script's, a trigger's, a save's load; r: a cell's reset) is never ledgered from a game: refused, the reporter put back
    /// to the server's value (the ledger's, else the data's placed state, `Ctx::placed`). Off: the old rules (witness, hold, at-load).
    pub world_strict: bool,
    /// (r970, `SK_NPC_EQUIP_REFUSED`, default on: `npc_equip_refused_on`) no game says what an NPC holds
    pub equip_refused: bool,
    /// (r909, `SK_REFUSAL_PUTS_BACK`, default on: `refusal_puts_back_on`) a refusal always answers: where the ledger has no fact for the
    /// refused key, the server's own value (`server_default`) is ledgered as the server's (a standing fact, `seed_authority`) and told to
    /// every game, the claimant with them (`answer_refused`). Off: a bare `deny` (the claimant keeps its claim on its own screen).
    pub put_back: bool,
    /// (r1119, `SK_SEED_TOLD`, default on: `seed_told_on`) the placed state a refused world claim makes a fact is told to every game, as
    /// every other fact is. Off: to the claimant alone.
    pub seed_told: bool,
    /// (r918, `SK_REFUSAL_ANSWERED_ONCE`, default on: `refusal_once_on`) a refusal is answered once per distinct claim, repeats are
    /// counted and rate-limited, a game that keeps disagreeing is reported once (`answered_once`). Off: every refusal answers in full.
    pub once: bool,
    /// (r918, `once`) what each game was answered, per subject: forgotten at its load and when it leaves
    answered: BTreeMap<(u16, Key), Answered>,
    /// (mq-run round 286, `SK_ACT2_SETTLE`, default on) the act2 settle rule (act2_settle); off: such a reversal is taken as before
    pub act2_settle: bool,
    /// (mq-run round 276, `SK_PARTY_MARKS` with party travel) the party's discovered map markers (class `mark`); off: every report denied
    pub marks: bool,
    /// (mq-run round 292, `SK_USE_FACTS`, default on; off in a realm) a party member's use of a table activator (class `use`); off:
    /// every report denied
    pub uses: bool,
    pub stats: Stats,
}

fn set_payload(k: &Key, e: &Entry, epoch: u32) -> String {
    let mut p = format!("{} {:08X} {} {} {:08X} {} {} {} {:08X}", k.1, k.2, e.value, e.cause, e.causer, e.by, e.oseq, e.sseq, epoch);
    if k.0 != 0 {
        p += &format!(" {:08X}", k.0);
    }
    p
}

impl Pipe {
    /// Kept in `path` (the campaign's state.txt) and restored from it. `epoch` names this run of the server (a restarted
    /// server's sequence numbers are not compared with the last one's by the games).
    pub fn open(path: Option<PathBuf>, epoch: u32) -> Pipe {
        let mut p = Pipe { ledger: BTreeMap::new(), by_seq: BTreeMap::new(), by_cell: BTreeMap::new(), near_queue: BTreeMap::new(), near_last: BTreeMap::new(), witnesses: BTreeMap::new(), reset_votes: BTreeMap::new(), digests: BTreeMap::new(), changes: Vec::new(), told: BTreeMap::new(), moves: Vec::new(), starts_dead: BTreeSet::new(), standing: BTreeSet::new(), vm_owned: BTreeSet::new(), vm_enable: BTreeSet::new(), vm_corrected: BTreeSet::new(), sseq: 0, epoch, path, log: None, ttl: None, resets: false, permissive: false, traps: true, dest: true, act2_settle: true, load_guard: true, world_strict: world_strict_on(), equip_refused: npc_equip_refused_on(), put_back: refusal_puts_back_on(), seed_told: seed_told_on(), once: refusal_once_on(), answered: BTreeMap::new(), marks: false, uses: false, puzzles: None, rotor_input: false, stats: Stats::default() };
        if let Some(text) = p.path.as_ref().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines() {
                p.restore_line(line);
            }
            p.compact();
        }
        if let Some(f) = p.path.as_ref() {
            p.log = std::fs::OpenOptions::new().create(true).append(true).open(f).ok();
        }
        p
    }

    fn restore_line(&mut self, line: &str) {
        // S <sseq> <scope> <class> <subject> <value> <cause> <causer> <by> <oseq> <at> <cell> <space> | U <sseq> <scope> <class> <subject>
        let t: Vec<&str> = line.split_whitespace().collect();
        let Some(sseq) = t.get(1).and_then(|s| s.parse::<u64>().ok()) else { return };
        self.sseq = self.sseq.max(sseq);
        match (t.first().copied(), t.len()) {
            (Some("S"), 13) => {
                let (Some(scope), Some(subject), Some(value), Some(cause), Some(causer), Some(by), Some(oseq), Some(at), Some(cell), Some(space)) = (
                    hex(t[2]),
                    hex(t[4]),
                    t[5].parse().ok(),
                    t[6].chars().next(),
                    hex(t[7]),
                    t[8].parse().ok(),
                    t[9].parse().ok(),
                    t[10].parse().ok(),
                    hex(t[11]),
                    hex(t[12]),
                ) else {
                    return;
                };
                let k = (scope, t[3].to_string(), subject);
                self.put(k.clone(), Entry { value, cause, causer, by, oseq, sseq, at, cell, space });
                self.standing.insert(k);   // (its `at` is the last run's clock: a standing fact, not a change of this run)
            }
            (Some("U"), 5) => {
                if let (Some(scope), Some(subject)) = (hex(t[2]), hex(t[4])) {
                    self.remove(&(scope, t[3].to_string(), subject));
                }
            }
            _ => {}
        }
    }

    fn line_of(k: &Key, e: &Entry) -> String {
        format!("S {} {:08X} {} {:08X} {} {} {:08X} {} {} {:.3} {:08X} {:08X}", e.sseq, k.0, k.1, k.2, e.value, e.cause, e.causer, e.by, e.oseq, e.at, e.cell, e.space)
    }

    /// Rewrite the log as the ledger (one line per fact), atomically.
    fn compact(&mut self) {
        let Some(p) = self.path.clone() else { return };
        let mut text = String::new();
        for k in self.by_seq.values() {
            if let Some(e) = self.ledger.get(k) {
                text += &Self::line_of(k, e);
                text.push('\n');
            }
        }
        let tmp = p.with_extension("txt.new");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
        self.log = std::fs::OpenOptions::new().create(true).append(true).open(&p).ok();
    }

    fn append(&mut self, line: String) {
        if let Some(f) = self.log.as_mut() {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }

    fn put(&mut self, k: Key, e: Entry) {
        self.standing.remove(&k);
        if let Some(old) = self.ledger.insert(k.clone(), e.clone()) {
            self.by_seq.remove(&old.sseq);
            self.uncell(&k, old.cell);
        }
        self.by_seq.insert(e.sseq, k.clone());
        if e.cell != 0 && k.0 == 0 {
            self.digests.retain(|d, _| d.0 != e.cell);
            self.by_cell.entry(e.cell).or_default().insert(k);
        }
        while self.ledger.len() > CAP {
            let Some((_, oldest)) = self.by_seq.pop_first() else { break };
            if let Some(o) = self.ledger.remove(&oldest) {
                self.uncell(&oldest, o.cell);
            }
            self.stats.evicted += 1;
        }
    }

    fn uncell(&mut self, k: &Key, cell: u32) {
        self.digests.retain(|d, _| d.0 != cell);
        if let Some(set) = self.by_cell.get_mut(&cell) {
            set.remove(k);
            if set.is_empty() {
                self.by_cell.remove(&cell);
            }
        }
    }

    fn remove(&mut self, k: &Key) -> Option<Entry> {
        let e = self.ledger.remove(k)?;
        self.by_seq.remove(&e.sseq);
        self.uncell(k, e.cell);
        Some(e)
    }

    /// (r836, SK_FACT_GRID_CELL) The shared facts `cell_of(class, subject, cell)` files elsewhere (a fact a ledger written before the switch
    /// kept under its worldspace's persistent cell, which no game lists): moved to that cell's index (re-send on approach, the digest).
    /// Only where it is filed changes: its value, sequence and stamp stay, nothing is told (no wire message carries the cell; every game's
    /// mirror already has it), and the log keeps its line until the next compaction writes the new cell. How many moved.
    pub fn recell(&mut self, mut cell_of: impl FnMut(&str, u32, u32) -> Option<u32>) -> usize {
        let moves: Vec<(Key, u32)> = self.ledger.iter().filter(|(k, e)| k.0 == 0 && e.cell != 0).filter_map(|(k, e)| cell_of(&k.1, k.2, e.cell).filter(|&c| c != 0 && c != e.cell).map(|c| (k.clone(), c))).collect();
        for (k, cell) in &moves {
            let Some(old) = self.ledger.get_mut(k).map(|e| std::mem::replace(&mut e.cell, *cell)) else { continue };
            self.uncell(k, old);
            self.digests.retain(|d, _| d.0 != *cell);
            self.by_cell.entry(*cell).or_default().insert(k.clone());
        }
        moves.len()
    }

    /// (r1023) The characters a quest created (FD......) the ledger holds a shared fact of, of any class.
    pub fn made_subjects(&self) -> BTreeSet<u32> {
        CLASSES.iter().flat_map(|c| self.ledger.range((0, c.0.to_string(), 0xFD00_0000)..(0, c.0.to_string(), 0xFE00_0000)).map(|(k, _)| k.2)).collect()
    }

    /// (r1037) Every fact, of any class and scope, on the subjects `of` names: the class names by the subject.
    pub fn facts_on(&self, of: impl Fn(u32) -> bool) -> BTreeMap<u32, Vec<String>> {
        let mut out: BTreeMap<u32, Vec<String>> = BTreeMap::new();
        for k in self.ledger.keys().filter(|k| of(k.2)) {
            out.entry(k.2).or_default().push(k.1.clone());
        }
        out
    }

    /// (r1023) Whether a change not yet taken (`take_changes`) is about such a character.
    pub fn made_changed(&self) -> bool {
        self.changes.iter().any(|c| crate::story::is_story_made(c.1))
    }

    /// (r1023) Every shared fact on `subject` filed under `cell` (0: nowhere, no game is asked), as `recell` does and with the same bounds: the
    /// value, sequence and stamp stay and nothing is told. A change of it not yet taken is owed in that cell. How many moved.
    pub fn refile(&mut self, subject: u32, cell: u32, space: u32) -> usize {
        let keys: Vec<Key> = CLASSES.iter().map(|c| (0, c.0.to_string(), subject)).filter(|k| self.ledger.get(k).is_some_and(|e| e.cell != cell)).collect();
        for k in &keys {
            let Some(e) = self.ledger.get_mut(k) else { continue };
            let old = std::mem::replace(&mut e.cell, cell);
            e.space = space;
            self.uncell(k, old);
            if self.moves.len() < 4096 {
                self.moves.push((k.1.clone(), subject, old, cell)); // (bounded: main.rs takes them every tick)
            }
            if cell != 0 {
                self.digests.retain(|d, _| d.0 != cell);
                self.by_cell.entry(cell).or_default().insert(k.clone());
            }
        }
        if !keys.is_empty() {
            self.changes.iter_mut().filter(|c| c.1 == subject).for_each(|c| c.2 = cell);
        }
        keys.len()
    }

    /// (r1096) What `refile` moved since the last call: (class, subject, from, to), for the desync tracker (`Tracker::on_moves`).
    pub fn take_moves(&mut self) -> Vec<(String, u32, u32, u32)> {
        std::mem::take(&mut self.moves)
    }

    /// A game's `near "<cell> <space>"`: it just attached that cell (its references loaded). The ledger's shared facts in that cell are queued
    /// to be told to it again (`set`, the same sseq: its mirror applies an equal one, so whatever its own holder dropped is held again). The
    /// same (game, cell) once per NEAR_EVERY s. Returns a log line (empty: nothing to do).
    pub fn on_near(&mut self, from: u16, payload: &str, now: f64) -> String {
        let Some(cell) = payload.split_whitespace().next().and_then(hex).filter(|&c| c != 0) else { return String::new() };
        self.stats.near_asks += 1;
        if self.near_last.get(&(from, cell)).is_some_and(|&t| now - t < NEAR_EVERY) {
            return String::new();
        }
        if self.near_last.len() > 65_536 {
            self.near_last.retain(|_, t| now - *t < NEAR_EVERY); // (bounded)
        }
        self.near_last.insert((from, cell), now);
        let Some(keys) = self.by_cell.get(&cell) else { return String::new() };
        let q = self.near_queue.entry(from).or_default();
        let mut added = 0;
        for k in keys {
            if !q.contains(k) {
                q.push_back(k.clone());
                added += 1;
            }
        }
        while q.len() > NEAR_QUEUE_CAP {
            q.pop_front();
            self.stats.near_skipped += 1;
        }
        format!("near #{from} cell {cell:08X}: {added} facts to tell it again")
    }

    /// The re-sends due this tick: at most NEAR_PER_PLAYER to a game and NEAR_PER_TICK in all, each the ledger's latest (a fact retracted since
    /// is skipped: its `unset` already went to everyone).
    pub fn drain_near(&mut self) -> Vec<Out> {
        let mut out = Vec::new();
        let ids: Vec<u16> = self.near_queue.keys().copied().collect();
        for id in ids {
            if out.len() >= NEAR_PER_TICK {
                break;
            }
            let Some(q) = self.near_queue.get_mut(&id) else { continue };
            let mut n = 0;
            while n < NEAR_PER_PLAYER && out.len() < NEAR_PER_TICK {
                let Some(k) = q.pop_front() else { break };
                if let Some(e) = self.ledger.get(&k) {
                    out.push(Out { to: Some(id), name: "set", payload: set_payload(&k, e, self.epoch) });
                    n += 1;
                }
            }
            if q.is_empty() {
                self.near_queue.remove(&id);
            }
        }
        self.stats.near_sent += out.len() as u64;
        out
    }

    /// A game left for good: nothing more is queued for it.
    pub fn forget_player(&mut self, id: u16) {
        self.near_queue.remove(&id);
        self.near_last.retain(|k, _| k.0 != id);
        self.answered.retain(|k, _| k.0 != id); // (r918)
    }

    /// (r918, `once`) The game loaded a save: the save may have put every value back, so each claim is owed its answer once more.
    pub fn loaded(&mut self, id: u16) {
        self.answered.retain(|k, _| k.0 != id);
    }

    pub fn len(&self) -> usize {
        self.ledger.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ledger.is_empty()
    }

    /// Whether the ledger has the subject dead (a `death` entry with a value, in any scope).
    pub fn dead(&self, subject: u32) -> bool {
        if self.starts_dead.contains(&subject) {
            return true;
        }
        // (r1039) one look-up a scope (one in co-op), not a walk of the whole ledger for each actor asked
        let mut k: Key = (0, "death".into(), subject);
        loop {
            if self.ledger.get(&k).is_some_and(|e| e.value != 0) {
                return true;
            }
            use std::ops::Bound::{Excluded, Unbounded};
            let Some(((scope, _, _), _)) = self.ledger.range((Excluded((k.0, char::MAX.to_string(), u32::MAX)), Unbounded)).next() else { return false };
            k.0 = *scope;
        }
    }

    /// A game's legacy world event (world.rs `SetOpen`, Quests.cpp's activation watch: game to game, outside this pipeline) against the
    /// server's own fact for the same reference: the value the reporter must be put back to, or None (relay it). The server's fact
    /// (`set_authority`: a stage's lever pull, a scene's SetOpen) is never undone by an NPC's doing in one game (that game's engine ran the
    /// NPC's lever pull the server already applied: batch-1124-1157 leg 0, Hadvar's chain 00090A06 in the host's game toggled gate
    /// 00090A05 shut 6 s after MQ101 265's pull opened it on the server; every game took the host's word, and the gate stood between the
    /// party and 267's trigger for 600 s), and not by any other report within the class's hold (`rank`). A standing fact (the campaign's
    /// start) may be changed at once, as in `on_change`. `cause`: 'n' an NPC's activation, 'p' the player's, anything else unknown.
    pub fn authority_over(&self, cls: &str, subject: u32, value: i32, cause: char, now: f64) -> Option<i32> {
        let k: Key = (0, cls.to_string(), subject);
        if cls == "act2" && cause != 'p' && self.vm_owned.contains(&subject) {
            // (round 324) the VM's own: a report with no player's use behind it never changes it, whenever it comes
            if let Some(e) = self.ledger.get(&k).filter(|e| e.value != value) {
                return Some(e.value);
            }
        }
        let e = self.ledger.get(&k).filter(|e| e.cause == 'a' && e.value != value && !self.standing.contains(&k))?;
        let hold = match merge_of(cls)? {
            Merge::Latest { hold } => hold,
            _ => return None,
        };
        (cause == 'n' || now - e.at < hold).then_some(e.value)
    }

    pub fn get(&self, scope: u32, cls: &str, subject: u32) -> Option<&Entry> {
        self.ledger.get(&(scope, cls.to_string(), subject))
    }

    pub fn place_dead(&mut self, form: u32) {
        if self.get(0, "death", form).is_none() {
            self.starts_dead.insert(form);
        }
    }

    /// The script VM owns the transition. Don't wait for a game to report a change
    /// before allowing a once-dead placement to participate in a fight.
    pub fn resurrect_placed(&mut self, event: &str) -> Option<u32> {
        let f = u32::from_str_radix(event.strip_prefix("resurrect ")?, 16).ok()?;
        self.starts_dead.remove(&f).then_some(f)
    }

    pub fn placed_death(&self, c: &Change) -> bool {
        c.scope == 0 && c.cls == "death" && c.value == 1 && self.starts_dead.contains(&c.subject)
    }

    /// Recovery for a pre-state.txt gym checkpoint only. Use the server's own
    /// snapshot, never the games' saves. Confirm that the restored story accepted
    /// each death and never synthesize a kill event, loot, credit or a stage.
    pub fn recover_world_deaths(&mut self, world: &crate::savefile::ServerWorld, confirmed: impl Fn(u32) -> bool) -> usize {
        let mut taken = 0;
        for (&form, actor) in &world.actors {
            if form != 0 && form < 0xFD00_0000 && actor.dead && !self.starts_dead.contains(&form) && confirmed(form) && self.get(0, "death", form).is_none() {
                self.set_authority("death", form, 1, 0.0, 0, actor.place.space);
                taken += 1;
            }
        }
        taken
    }

    /// Whether the server's ledger has `subject` dead (its own sim's kill, or a death the pipeline accepted). A game never tells an
    /// NPC's death as fact (mq-run round 34, the world host list): a death relayed game to game (DeathRelay's `shieldkin.death dead`)
    /// or the dead flag on a game's NPC stream stands only when this holds. Round 33's wolf 0009B0DB: a game's stale death from the
    /// scene before reached the next scene's fresh server, which had the wolf alive in its own fight, and two games killed it.
    pub fn has_death(&self, subject: u32) -> bool {
        self.starts_dead.contains(&subject) || self.get(0, "death", subject).is_some_and(|e| e.value != 0)
    }

    fn deny(&self, to: u16, c: &Change, why: &str, k: &Key) -> Vec<Out> {
        let mut v = vec![Out { to: Some(to), name: "deny", payload: format!("{} {:08X} {} {}", c.cls, c.subject, c.oseq, why) }];
        if let Some(e) = self.ledger.get(k) {
            v.push(Out { to: Some(to), name: "set", payload: set_payload(k, e, self.epoch) });
        }
        v
    }

    /// (mq-run round 257, crime.rs) A game's `chg` the server does not apply (a bounty report that is only evidence): the reporter is
    /// told `deny` and the ledger's value, as for any refused change.
    /// (r909) ... and where the ledger has none, the server's own (`answer_refused`; `now`, `placed` as `on_change`'s). The second
    /// value: the put-back's log line, empty when the deny carried the ledger's value or nothing differed.
    pub fn deny_change(&mut self, from: u16, payload: &str, why: &str, now: f64, placed: Option<i32>) -> (Vec<Out>, String) {
        let Some(c) = parse_change(payload) else { return (Vec::new(), String::new()) };
        self.stats.not_reporter += 1;
        let k: Key = (c.scope, c.cls.clone(), c.subject);
        let mut outs = self.deny(from, &c, why, &k);
        let mut line = self.answer_refused(from, &c, now, placed, &mut outs).unwrap_or_default();
        if let Some(l) = self.answered_once(from, &c, now, &mut outs) {
            line = l; // (r918) a repeat: nothing per claim, the divergence once
        }
        (outs, line)
    }

    /// (r918, `once`) The class rule on every refusal's answer: `outs` is what a refusal of `c` sends (a `deny` to the claimant, the
    /// ledger's `set` beside it, a put-back's `set` to every game). The first refusal of a distinct claim leaves it whole. The same
    /// claim again: the `set` is taken out unless `REFUSAL_REANSWER` s have passed since this game was last sent the fact, the `deny`
    /// unless the verdict bucket has a token. Returns the line to log in place of the refusal's own: None for a first answer (the
    /// caller's line stands), empty for a repeat, the divergence's evidence the once it is reported.
    fn answered_once(&mut self, from: u16, c: &Change, now: f64, outs: &mut Vec<Out>) -> Option<String> {
        if !self.once || !outs.iter().any(|o| o.name == "deny" && o.to == Some(from)) {
            return None;
        }
        let k: Key = (c.scope, c.cls.clone(), c.subject);
        let fact = self.ledger.get(&k).map(|e| (e.sseq, e.value));
        let seq = fact.map_or(0, |f| f.0);
        if self.answered.len() >= REFUSAL_MEMORY {
            self.answered.retain(|_, a| now - a.last.max(a.at) < REFUSAL_REANSWER);
            if self.answered.len() >= REFUSAL_MEMORY {
                self.answered.clear();
            }
        }
        let first = Answered { seq, values: vec![c.value], at: now, repeats: 0, since: now, last: now, said: false, tokens: VERDICT_BURST, token_at: now };
        let a = match self.answered.entry((from, k.clone())) {
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(first);
                return None;
            }
            std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
        };
        if a.seq != seq {
            *a = first; // the fact changed since (every game was told it then): a claim on the new one is a new claim
            return None;
        }
        if !a.values.contains(&c.value) && a.values.len() < REFUSAL_VALUES {
            a.values.push(c.value); // a distinct claim: its one answer
            a.at = now;
            return None;
        }
        if a.repeats == 0 {
            a.since = now;
        }
        a.repeats += 1;
        a.last = now;
        self.stats.refusal_repeats += 1;
        let mine = |o: &Out, name: &str| o.name == name && o.to == Some(from);
        if now - a.at >= REFUSAL_REANSWER {
            a.at = now;
        } else if outs.iter().any(|o| mine(o, "set")) {
            outs.retain(|o| !mine(o, "set"));
            self.stats.refusal_facts_held += 1;
        }
        a.tokens = (a.tokens + (now - a.token_at).max(0.0) * VERDICT_PER_S).min(VERDICT_BURST);
        a.token_at = now;
        if a.tokens >= 1.0 {
            a.tokens -= 1.0;
        } else {
            outs.retain(|o| !mine(o, "deny"));
            self.stats.refusal_verdicts_held += 1;
        }
        // a player's own act made again is the player trying again (input); a game's engine saying it again is its world disagreeing
        let disagrees = fact.map_or(true, |f| f.1 != c.value);
        if disagrees && c.cause != 'p' && a.repeats >= REFUSAL_DIVERGES && !a.said {
            a.said = true;
            self.stats.refusal_divergences += 1;
            let server = fact.map_or("no value of its own".to_string(), |f| format!("{} (fact {})", f.1, f.0));
            return Some(format!(
                "divergence: #{from} keeps claiming {} {:08X}={} ({}) after the server's answer: {} more claim(s) in {:.1} s since it was answered, the server's is {server}: evidence, never applied; answered once, the fact sent again at most every {REFUSAL_REANSWER:.0} s (SK_REFUSAL_ANSWERED_ONCE)",
                c.cls, c.subject, c.value, c.cause, a.repeats, now - a.since
            ));
        }
        Some(String::new())
    }

    /// (r909, `put_back`) The class rule behind every refusal: `outs` is what a refusal of `c` sends. A `deny` to the claimant with
    /// no `set` beside it is a refusal the ledger had no fact to answer with: the server's own value (`server_default`) is ledgered
    /// as a standing fact of the server's and told to every game (the claimant is put back; a game that shows it already applies
    /// nothing). Nothing where the claim is that value already, in a character's scope (a bounty is put back by crime.rs's own fact),
    /// or for a class with no default. Returns the log line.
    fn answer_refused(&mut self, from: u16, c: &Change, now: f64, placed: Option<i32>, outs: &mut Vec<Out>) -> Option<String> {
        if !self.put_back || c.scope != 0 || !outs.iter().any(|o| o.name == "deny" && o.to == Some(from)) || outs.iter().any(|o| o.name == "set") {
            return None;
        }
        if self.ledger.contains_key(&(0, c.cls.clone(), c.subject)) {
            return None;
        }
        let Some(v) = server_default(&c.cls, placed) else {
            if !WORLD_CLASSES.contains(&c.cls.as_str()) && c.cls != "equip" {
                return None;
            }
            self.stats.put_back_none += 1;
            return Some(format!("put back: NOT ANSWERED: #{from}'s refused {} {:08X}={}: the server has no value for it (no ledger fact, no placed state in its data)", c.cls, c.subject, c.value));
        };
        if v == c.value {
            return None;
        }
        let (o, _) = self.seed_authority(&c.cls, c.subject, v, now, c.cell, c.space);
        if o.is_empty() {
            return None;
        }
        self.stats.put_back += 1;
        outs.extend(o);
        Some(format!("put back: #{from}'s refused {} {:08X}={}: the ledger had no fact; the server's own {v} is ledgered and told to every game (SK_REFUSAL_PUTS_BACK)", c.cls, c.subject, c.value))
    }

    /// (mq-run round 271) The at-load guard (LOAD_WINDOW): why a causer-less report from a game that arrived in its space at `arrived` (when,
    /// the ledger's sequence number then) is its save's, or None. Only a contradiction of a fact the ledger had when it arrived; a fact made
    /// after it arrived, a player's or an NPC's change, and anything past the window go to the usual rules.
    fn at_load(&self, c: &Change, k: &Key, now: f64, arrived: Option<(f64, u64)>) -> Option<String> {
        let (at, seq_then) = arrived?;
        if !self.load_guard || !matches!(c.cause, 's' | 'r') || !LOAD_GUARD_CLASSES.contains(&c.cls.as_str()) || now - at >= LOAD_WINDOW {
            return None;
        }
        let e = self.ledger.get(k).filter(|e| e.value != c.value && e.sseq <= seq_then)?;
        Some(format!("the save's, not news: it arrived {:.1} s ago and the ledger's {} (#{} seq {}) predates that", now - at, e.value, e.by, e.sseq))
    }

    /// (mq-run round 341b) Why a `lock <door> 0` told as the player's (`p`) by a game that arrived in its space less than `LOAD_WINDOW` ago
    /// is that game's own apply of the ledger, or None. batch-1205-0009 lock-on-load: the ledger held the inn door 000E3A79 open and locked;
    /// a game back from a reload applied `door = 1`, its apply unlocked the door first (StatePipe.cpp: "a door the ledger has open cannot be
    /// locked shut") and that unlock was told as its player's act (`set #1 lock 000E3A79 0 p`): the lock was lost for everyone. The wire has
    /// no mark of an apply, so the signs are the at-load guard's own: the reporter has just arrived, and both facts (open, locked) predate
    /// its arrival. Past the window a player's unlock is taken as ever (the engine lets a key holder unlock an open locked door).
    fn apply_unlock(&self, c: &Change, now: f64, arrived: Option<(f64, u64)>) -> Option<String> {
        let (at, seq_then) = arrived?;
        if !self.load_guard || c.cls != "lock" || c.value != 0 || c.cause != 'p' || now - at >= LOAD_WINDOW {
            return None;
        }
        let lock = self.ledger.get(&(c.scope, "lock".to_string(), c.subject)).filter(|e| e.value != 0 && e.sseq <= seq_then)?;
        let door = self.ledger.get(&(c.scope, "door".to_string(), c.subject)).filter(|e| e.value == 1 && e.sseq <= seq_then)?;
        Some(format!("its own apply of the ledger's open door (seq {}), not its player's key: it arrived {:.1} s ago and the lock (#{} seq {}) predates that", door.sseq, now - at, lock.by, lock.sseq))
    }

    /// (mq-run round 286) The settle rule (act2_settle): why a causer-less act2 report that reverses the ledger's fact, set less than the
    /// object's settle time ago in this run, is a reading taken mid-animation, or None. A restored (standing) fact has no time in this run.
    fn settling(&self, c: &Change, k: &Key, now: f64) -> Option<String> {
        if !self.act2_settle || c.cls != "act2" || !matches!(c.cause, 's' | 'r') || self.standing.contains(k) {
            return None;
        }
        let e = self.ledger.get(k).filter(|e| e.value != c.value)?;
        let (ago, settle) = (now - e.at, act2_settle(c.subject));
        (0.0..settle).contains(&ago).then(|| {
            format!("reverses #{}'s {} (seq {}) {ago:.1} s after it was set, within its {settle:.1} s settle: a reading taken while it still moves", e.by, e.value, e.sseq)
        })
    }

    /// A game's `chg`. Returns what to send, and a line for the server log.
    /// (r909) Every refusal among the rules (`on_change_ruled`) is answered with the server's value (`answer_refused`).
    pub fn on_change(&mut self, from: u16, payload: &str, now: f64, ctx: Ctx) -> (Vec<Out>, String) {
        let (mut outs, mut line) = self.on_change_ruled(from, payload, now, ctx);
        if let Some(l) = parse_change(payload).and_then(|c| self.answer_refused(from, &c, now, ctx.placed, &mut outs)) {
            line = if line.is_empty() { l } else { format!("{line}; {l}") };
        }
        if let Some(l) = parse_change(payload).and_then(|c| self.answered_once(from, &c, now, &mut outs)) {
            line = l; // (r918) a repeat: nothing per claim, the divergence once
        }
        (outs, line)
    }

    fn on_change_ruled(&mut self, from: u16, payload: &str, now: f64, ctx: Ctx) -> (Vec<Out>, String) {
        let Some(mut c) = parse_change(payload) else {
            self.stats.malformed += 1;
            return (Vec::new(), format!("malformed chg from #{from}: {payload}"));
        };
        let k: Key = (c.scope, c.cls.clone(), c.subject);
        if self.placed_death(&c) {
            self.stats.duplicates += 1;
            return (self.deny(from, &c, "dup", &k), format!("dup #{from} death {:08X} (starts dead)", c.subject));
        }
        // A local keyhole prediction (or reset) cannot overrule the VM's completed press.
        if AUTHORITY_ONLY.contains(&c.cls.as_str()) || (c.cls == "solved" && self.rotor_input && crate::playeruse::keyhole_solved_on()) {
            self.stats.not_reporter += 1;
            return (self.deny(from, &c, "server", &k), format!("deny #{from} {} {:08X}={} ({}): only the server sets it", c.cls, c.subject, c.value, c.cause));
        }
        let merge = merge_of(&c.cls).unwrap_or(Merge::Grant);
        let mut drive = None; // (round 111) a pillar press that solves its puzzle: the activator and value it drives, once
        if !self.permissive {
            // 0. a server-simulated NPC's own state is the server's: a game's engine showing otherwise is a puppet's drift (the
            // 2026-11-07 gym: one game's engine flickered Orgnar's seat to 0, the ledger took it, and the others put that 0 back over
            // the server's seat: he never showed seated there). So is what such an NPC did: its sim's events say it, not a game's copy.
            if ctx.server_sim && SERVER_CLASSES.contains(&c.cls.as_str()) {
                self.stats.not_reporter += 1;
                return (self.deny(from, &c, "server", &k), format!("deny #{from} {} {:08X}={} ({}): the server simulates it", c.cls, c.subject, c.value, c.cause));
            }
            // 0a. (r970, N4) nor any NPC's weapon, whoever runs it: the ledger's value, else the server's loadout's (`answer_refused`)
            if self.equip_refused && c.cls == "equip" && matches!(c.cause, 'n' | 's' | 'r') && self.ledger.get(&k).map(|e| e.value).or(ctx.placed) != Some(c.value) {
                self.stats.not_reporter += 1;
                if let Some(v) = ctx.placed.filter(|_| c.scope == 0 && !self.ledger.contains_key(&k)) {
                    let _ = self.seed_authority(&c.cls, c.subject, v, now, c.cell, c.space); // (as 1-world below: the server's own, from now on)
                }
                let server = self.ledger.get(&k).map_or("none (no loadout for it: nothing put back)".to_string(), |e| format!("{} (#{} {} seq {})", e.value, e.by, e.cause, e.sseq));
                let line = format!("refused: world equip:{:08X}={} from #{from}: not its player's doing (cause {}); what an NPC holds is the server's: {server}", c.subject, c.value, c.cause);
                return (self.deny(from, &c, "unprompted", &k), line);
            }
            // 0b. a crime-faction NPC's anger at a player is a crime's, and a crime is the server's to know: a game's word alone (one
            // save's angry flag, one engine's own fight) is refused, and every game keeps the peace (sk::net::coop::PartyFoe)
            if c.cls == "hostile" && c.value != 0 && c.cause == 'p' && ctx.unbacked_crime {
                self.stats.not_reporter += 1;
                return (self.deny(from, &c, "crime", &k), format!("deny #{from} hostile {:08X}={} ({}): no crime of #{from}'s the server knows", c.subject, c.value, c.cause));
            }
            // 0c. a story NPC is never lost (Ctx::story_keeps): its death is refused, and the games put it back up
            if c.cls == "death" && c.value != 0 && ctx.story_keeps {
                self.stats.not_reporter += 1;
                return (self.deny(from, &c, "story", &k), format!("deny #{from} death {:08X} ({} {:08X}): a story NPC, never lost: put back up", c.subject, c.cause, c.causer));
            }
            // 0d. (round 401) a story alias actor's death is the server's to cause (Ctx::story_death): a game's word is refused
            if c.cls == "death" && c.value != 0 && ctx.story_death {
                self.stats.not_reporter += 1;
                return (self.deny(from, &c, "story", &k), format!("deny #{from} death {:08X} ({} {:08X}): a story alias actor's death is the server's to cause, not a game's (SK_STORY_DEATH_STRICT=0 accepts)", c.subject, c.cause, c.causer));
            }
            if c.cause == 'n' && ctx.causer_server_sim {
                self.stats.not_reporter += 1;
                return (self.deny(from, &c, "server", &k), format!("deny #{from} {} {:08X}={} (n): its causer {:08X} is the server's NPC", c.cls, c.subject, c.value, c.causer));
            }
            // 1. attribution: the game that simulates the causer reports it; a replica never does. A causer-less change is every game's
            // to witness: there is no cell owner.
            let wrong = match c.cause {
                'n' => ctx.causer_owner.filter(|&o| o != from).map(|o| format!("the causer {:08X} is #{o}'s NPC, not #{from}'s", c.causer)),
                'a' => Some("only the server or the story speaks as the authority".to_string()),
                _ => None,
            };
            if let Some(why) = wrong {
                self.stats.not_reporter += 1;
                return (self.deny(from, &c, "reporter", &k), format!("deny #{from} {} {:08X}={} ({}): {why}", c.cls, c.subject, c.value, c.cause));
            }
            // 1-vm. (round 324) a VM-driven two-state activator: a report with no player's use behind it of another value is this
            // game's engine out of step with the server's scripts: refused, the reporter alone told the ledger's, logged once
            if let Some((held, first)) = self.vm_refusal(&c, &k) {
                self.stats.not_reporter += 1;
                let line = if first { format!("deny #{from} {} {:08X}={} ({}): the server's scripts set it {held} (VM-driven): #{from} is put back, nobody else told (logged once for this value)", c.cls, c.subject, c.value, c.cause) } else { String::new() };
                return (self.deny(from, &c, "server", &k), line);
            }
            // (r964; r984: always) nor is one an NPC did there (n): the server runs every NPC, its doors are `set_by_server_npc`.
            // 1-world. (round 508, `world_strict`) a door, lock, enable or two-state change the reporter's player did not cause (s: a
            // script's, a trigger's, its save's load; r: a cell's reset) is never the ledger's from a game: refused, the reporter alone put
            // back to the server's value (the ledger's; else the data's placed state, ledgered now as the server's own). Leg 08, builds 394
            // and 399: Bjorn's game loaded the Ratway portcullis 000A1CB3 shut from its save after the story opened it, told it, and the
            // server took it for every game.
            if (self.world_strict || c.cause == 'n') && WORLD_CLASSES.contains(&c.cls.as_str()) && matches!(c.cause, 's' | 'r' | 'n') && self.ledger.get(&k).map_or(true, |e| e.value != c.value) {
                // (the ledger's own value again: the duplicate below, no refusal)
                self.stats.unprompted_refused += 1;
                let mut seeded = Vec::new();
                if self.ledger.get(&k).is_none() {
                    if let Some(v) = ctx.placed.filter(|_| c.scope == 0) {
                        seeded = self.seed_authority(&c.cls, c.subject, v, now, c.cell, c.space).0;
                    }
                }
                let server = self.ledger.get(&k).map_or("none (the data has no placed state: nothing put back)".to_string(), |e| format!("{} (#{} {} seq {})", e.value, e.by, e.cause, e.sseq));
                let line = format!("refused: world {}:{:08X}={} from #{from}: not its player's doing (cause {}); the server's value stands: {server}", c.cls, c.subject, c.value, c.cause);
                let mut outs = self.deny(from, &c, "unprompted", &k);
                if self.seed_told && !seeded.is_empty() {
                    outs.retain(|o| o.name != "set"); // (r1119: the new fact goes to every game, the claimant with them)
                    outs.extend(seeded);
                }
                return (outs, line);
            }
            // 1a. a game-owned NPC's seat: its owner's word, never a replica's
            if c.cls == "furn" && matches!(c.cause, 's' | 'r') {
                if let Some(o) = ctx.subject_owner.filter(|&o| o != from) {
                    self.stats.not_reporter += 1;
                    return (self.deny(from, &c, "reporter", &k), format!("deny #{from} furn {:08X}={} ({}): #{o}'s NPC, its seat is its owner's", c.subject, c.value, c.cause));
                }
            }
            // 1b. a causer-less change: one witness among the games (WITNESS_WINDOW)
            if !self.traps && merge == Merge::Spring {
                self.stats.not_reporter += 1;
                return (self.deny(from, &c, "off", &k), format!("deny #{from} {} {:08X}: the server's trap authority is off (--no-state-traps)", c.cls, c.subject));
            }
            // 1b'. a destructible's stage (round 247): the server's switch, main.rs's check (placed, near, within its stages), and
            // only a blow's: a player's or an NPC's (an owned NPC's, checked above); a script's or a reset's word on it is not a blow
            if merge == Merge::Forward {
                let why = if !self.dest {
                    Some(("off", "the server's destructible facts are off (SK_DEST_FACTS=0)".to_string()))
                } else if let Some(w) = ctx.dest_refuse {
                    Some(("check", w.to_string()))
                } else if !matches!(c.cause, 'p' | 'n') {
                    Some(("reporter", format!("a stage moves on a blow (cause p or n), not {}", c.cause)))
                } else {
                    None
                };
                if let Some((tag, why)) = why {
                    self.stats.dest_refused += 1;
                    return (self.deny(from, &c, tag, &k), format!("deny #{from} dest {:08X}={} ({}): {why}", c.subject, c.value, c.cause));
                }
            }
            // 1b-mark. (round 276) a discovered map marker: only grows, only a player's own discovery near it (main.rs's check), the
            // server's switch (SK_PARTY_MARKS)
            if c.cls == "mark" {
                let why = if !self.marks {
                    Some(("off", "the party's map is off (SK_PARTY_MARKS=0, or no party travel)".to_string()))
                } else if c.value != 1 {
                    Some(("monotonic", "a discovery is never lost (only 1)".to_string()))
                } else if c.cause != 'p' {
                    Some(("reporter", format!("a discovery is a player's (cause p), not {}", c.cause)))
                } else {
                    ctx.mark_refuse.map(|w| ("check", w.to_string()))
                };
                if let Some((tag, why)) = why {
                    self.stats.not_reporter += 1;
                    return (self.deny(from, &c, tag, &k), format!("deny #{from} mark {:08X}={} ({}): {why}", c.subject, c.value, c.cause));
                }
            }
            // 1b-use. (round 292) a party member used a table activator: only grows, only a player's own use near it (main.rs's
            // `use_check`), the server's switch (SK_USE_FACTS). A second game's use, or a resend, is the duplicate below: the same fact.
            if c.cls == "use" {
                let why = if !self.uses {
                    Some(("off", "the party's activator uses are off (SK_USE_FACTS=0, or a realm)".to_string()))
                } else if c.value != 1 {
                    Some(("monotonic", "a use is never undone (only 1)".to_string()))
                } else if c.cause != 'p' {
                    Some(("reporter", format!("a use is a player's (cause p), not {}", c.cause)))
                } else {
                    ctx.use_refuse.map(|w| ("check", w.to_string()))
                };
                if let Some((tag, why)) = why {
                    self.stats.not_reporter += 1;
                    return (self.deny(from, &c, tag, &k), format!("deny #{from} use {:08X}={} ({}): {why}", c.subject, c.value, c.cause));
                }
            }
            // 1b'. (round 341b) a just-arrived game's unlock of a door the ledger has open and locked is its own apply's, not its player's
            if let Some(why) = self.apply_unlock(&c, now, ctx.arrived) {
                self.stats.at_load_refused += 1;
                return (self.deny(from, &c, "load", &k), format!("deny #{from} {} {:08X}={} ({}): {why}", c.cls, c.subject, c.value, c.cause));
            }
            // 1b''. (round 271) the at-load guard: a just-arrived game's causer-less word against a fact older than its arrival is its save's
            if let Some(why) = self.at_load(&c, &k, now, ctx.arrived) {
                self.stats.at_load_refused += 1;
                return (self.deny(from, &c, "load", &k), format!("deny #{from} {} {:08X}={} ({}): {why}", c.cls, c.subject, c.value, c.cause));
            }
            // 1b-settle. (round 286) a causer-less reversal of a two-state activator still moving to its fact is a mid-animation read
            if let Some(why) = self.settling(&c, &k, now) {
                self.stats.settle_refused += 1;
                return (self.deny(from, &c, "settle", &k), format!("deny #{from} {} {:08X}={} ({}): {why}", c.cls, c.subject, c.value, c.cause));
            }
            if matches!(c.cause, 's' | 'r') && merge != Merge::Grant && merge != Merge::Spring && merge != Merge::Forward {
                if let Some(r) = self.witness(from, &c, &k, now) {
                    return r;
                }
            }
            // 1c. (round 111) a puzzle pillar the server holds: the report is a press, taken by its script's rule (puzzles.rs); the same
            // face as the ledger's is another game's same press (the `dup` below, counted once)
            if c.cls == "rotor" && self.ledger.get(&k).map(|e| e.value) != Some(c.value) {
                match self.press(from, &c, &k, now) {
                    Err(r) => return r,
                    Ok(d) => drive = d,
                }
            }
            // 2. the class's rule
            let cur = self.ledger.get(&k);
            match merge {
                Merge::Grant => {
                    self.stats.grant += 1;
                    return (self.deny(from, &c, "grant", &k), format!("deny #{from} {} {:08X}: a grant class goes through arbitration", c.cls, c.subject));
                }
                Merge::Latest { hold } => {
                    if let Some(e) = cur {
                        if e.value == c.value {
                            self.stats.duplicates += 1;
                            return (self.deny(from, &c, "dup", &k), format!("dup #{from} {} {:08X}={} (the ledger has it since #{} seq {})", c.cls, c.subject, c.value, e.by, e.sseq));
                        }
                        if rank(c.cause) < rank(e.cause) && e.by != from && now - e.at < hold && !self.standing.contains(&k) {
                            self.stats.held += 1;
                            return (
                                self.deny(from, &c, "hold", &k),
                                format!("hold #{from} {} {:08X}={} ({}): #{}'s {} change {:.1}s ago outranks it", c.cls, c.subject, c.value, c.cause, e.by, e.cause, now - e.at),
                            );
                        }
                    }
                }
                Merge::Spring => {
                    let n = cur.map_or(0, |e| e.value);
                    if c.value <= n {
                        self.stats.duplicates += 1;
                        let by = cur.map_or(0, |e| e.by);
                        return (self.deny(from, &c, "dup", &k), format!("dup #{from} {} {:08X}={}: springing {n} is the ledger's already (#{by})", c.cls, c.subject, c.value));
                    }
                    if let Some((by, ago)) = cur.filter(|e| e.by != from && now - e.at < SPRING_RACE && !self.standing.contains(&k)).map(|e| (e.by, now - e.at)) {
                        self.stats.duplicates += 1;
                        self.stats.spring_races += 1;
                        return (
                            self.deny(from, &c, "race", &k),
                            format!("race #{from} {} {:08X}={}: #{by}'s springing {n} {ago:.2}s ago is this one (one springing)", c.cls, c.subject, c.value),
                        );
                    }
                    c.value = n + 1; // (exactly one springing per accepted report, whatever count a stale mirror named)
                    self.stats.springs += 1;
                }
                Merge::Forward => {
                    let n = cur.map_or(0, |e| e.value);
                    if c.value <= n {
                        self.stats.duplicates += 1;
                        let by = cur.map_or(0, |e| e.by);
                        return (self.deny(from, &c, "dup", &k), format!("dup #{from} dest {:08X}={}: the ledger's stage is {n} already (#{by}); only forward", c.subject, c.value));
                    }
                    self.stats.dest_advances += 1;
                }
                Merge::Monotonic => {
                    let set = cur.is_some_and(|e| e.value != 0);
                    if c.value != 0 && set {
                        self.stats.duplicates += 1;
                        return (self.deny(from, &c, "dup", &k), format!("dup #{from} {} {:08X} (already)", c.cls, c.subject));
                    }
                    if c.value == 0 {
                        if !"sra".contains(c.cause) {
                            self.stats.monotonic += 1;
                            return (self.deny(from, &c, "monotonic", &k), format!("deny #{from} {} {:08X}=0 ({}): only a script, a reset or the story undoes it", c.cls, c.subject, c.cause));
                        }
                        if !set {
                            self.stats.duplicates += 1;
                            return (self.deny(from, &c, "dup", &k), format!("dup #{from} {} {:08X}=0 (not in the ledger)", c.cls, c.subject));
                        }
                        return (self.retract(&k, "retracted"), format!("unset #{from} {} {:08X} ({})", c.cls, c.subject, c.cause));
                    }
                }
            }
        }
        // 3. accepted: one sequence number, the ledger, everyone told in order
        self.sseq += 1;
        let e = Entry { value: c.value, cause: c.cause, causer: c.causer, by: from, oseq: c.oseq, sseq: self.sseq, at: now, cell: c.cell, space: c.space };
        let line = Self::line_of(&k, &e);
        self.put(k.clone(), e.clone());
        self.append(line);
        self.stats.accepted += 1;
        self.changes.push((k.1.clone(), k.2, e.cell, now));
        if matches!(c.cause, 's' | 'r') && !self.permissive {
            // (a causer-less change reaches here only with no window open, or after its one witness changed its own word: a new window)
            self.witnesses.insert(k.clone(), Witness { value: c.value, at: now, votes: BTreeMap::from([(from, (c.value, now))]), split: false });
        }
        let p = set_payload(&k, &e, self.epoch);
        let mut outs = vec![Out { to: None, name: "set", payload: p.clone() }];
        let mut line = format!("set #{from} {p}");
        if let Some((subject, value)) = drive {
            let (o2, l2) = self.set_authority("act2", subject, value, now, c.cell, c.space);
            outs.extend(o2);
            line = format!("{line}; the puzzle is solved (its script's rule): {l2}");
        }
        (outs, line)
    }

    /// A `rotor` report on a pillar the server holds (`puzzles`): Err: refused, the game told the server's face (ledgered first, as a
    /// standing fact, when the ledger had none); Ok: the pipe's own rule goes on (not a held pillar, or a press the rule takes), with
    /// the activator a solve drives.
    fn press(&mut self, from: u16, c: &Change, k: &Key, now: f64) -> Result<Option<(u32, i32)>, (Vec<Out>, String)> {
        let scope = k.0;
        let input = self.rotor_input;
        let Pipe { puzzles, ledger, .. } = self;
        let Some(z) = puzzles.as_mut() else { return Ok(None) };
        let rotor = |q: u32| ledger.get(&(scope, "rotor".to_string(), q)).map(|e| e.value);
        let act2 = |q: u32| ledger.get(&(0, "act2".to_string(), q)).or_else(|| ledger.get(&(scope, "act2".to_string(), q))).map(|e| e.value);
        let r = if input && z.face(c.subject, &rotor).is_some() {
            crate::puzzles::Press::Refused("input: the press is its player's input (shieldkin.use); the server's VM holds the face")
        } else {
            z.press(c.subject, c.value, now, &rotor, &act2)
        };
        let face = z.face(c.subject, &rotor);
        match r {
            crate::puzzles::Press::NotOurs => Ok(None),
            crate::puzzles::Press::Step { solved, .. } => Ok(solved),
            crate::puzzles::Press::Refused(why) => {
                self.stats.not_reporter += 1;
                let mut outs = Vec::new();
                if self.ledger.get(k).is_none() {
                    if let Some(f) = face {
                        outs.extend(self.seed_authority("rotor", c.subject, f, now, c.cell, c.space).0);
                    }
                }
                outs.extend(self.deny(from, c, why, k));
                Err((outs, format!("deny #{from} rotor {:08X}={} ({}): the pillar's rule: {why} (the server's face {})", c.subject, c.value, c.cause, face.unwrap_or(0))))
            }
        }
    }

    /// A causer-less report while its subject's witness window is open: another game's word on the same change. `None`: go on with the
    /// class's rule (no window open, or a new change by the only game behind the provisional value). A different value from another game
    /// is a split: logged, refused, and the provisional value stands, however many games back the other (no vote).
    fn witness(&mut self, from: u16, c: &Change, k: &Key, now: f64) -> Option<(Vec<Out>, String)> {
        let ledger = self.ledger.get(k).map(|e| e.value);
        let w = self.witnesses.get_mut(k).filter(|w| now - w.at <= WITNESS_WINDOW)?;
        let others_back = w.votes.iter().any(|(&g, v)| g != from && v.0 == w.value);
        let was = w.votes.insert(from, (c.value, now));
        if c.value == w.value {
            if ledger != Some(w.value) {
                // it witnesses a change the ledger has since moved on from (a player shut the door the script opened): late, not news
                self.stats.stale_witness += 1;
                return Some((self.deny(from, c, "stale", k), format!("stale #{from} {} {:08X}={}: a late witness of a change already superseded", c.cls, c.subject, c.value)));
            }
            let n = w.votes.values().filter(|v| v.0 == w.value).count();
            if n == 2 && was.is_none() {
                self.stats.confirmed_peer += 1;
            }
            self.stats.duplicates += 1;
            return Some((self.deny(from, c, "dup", k), format!("witness #{from} {} {:08X}={}: confirmed ({n} games saw it)", c.cls, c.subject, c.value)));
        }
        if !others_back {
            self.witnesses.remove(k); // (the only game behind the provisional value changed its word: a new change with its own window)
            return None;
        }
        w.split = true;
        self.stats.splits += 1;
        let votes: Vec<String> = w.votes.iter().map(|(g, (v, t))| format!("#{g}={v} (+{:.2} s)", t - w.at)).collect();
        let line = format!("SPLIT {} {:08X}: {} (a likely bug: the games disagree on a causer-less change)", c.cls, c.subject, votes.join(" "));
        let stands = w.value;
        Some((self.deny(from, c, "split", k), format!("{line}; the first witness's {stands} stands (games agreeing is a diagnosis, not a vote)")))
    }

    /// Witness windows past `WITNESS_WINDOW`: closed (confirmed by a second game, or by nobody disagreeing). Called once a tick.
    pub fn close_witnesses(&mut self, now: f64) {
        let Pipe { witnesses, stats, .. } = self;
        witnesses.retain(|_, w| {
            if now - w.at <= WITNESS_WINDOW {
                return true;
            }
            if !w.split && w.votes.values().filter(|v| v.0 == w.value).count() < 2 {
                stats.confirmed_alone += 1;
            }
            false
        });
    }

    /// The ledger changes since the last call (class, subject, cell, when; a retraction has cell 0): every game with that cell must show them.
    pub fn take_changes(&mut self) -> Vec<(String, u32, u32, f64)> {
        std::mem::take(&mut self.changes)
    }

    /// (r1126, `SK_OWED_TOLD`) What main.rs `send_state` sends: a `set` to every game is noted for `untold`.
    pub fn note_told(&mut self, o: &Out) {
        if o.to.is_some() || o.name != "set" {
            return;
        }
        let t: Vec<&str> = o.payload.split_whitespace().collect();
        // (`set_payload`: a tenth word is a scope: not the shared world's)
        if let (9, Some(subject), Some(sseq)) = (t.len(), t.get(1).and_then(|s| hex(s)), t.get(7).and_then(|s| s.parse().ok())) {
            self.told.insert((t[0].to_string(), subject), sseq);
        }
    }

    /// (r1126, `SK_OWED_TOLD`) Of the changes just taken (`take_changes`): the shared facts whose present value no `set` to every game has
    /// carried since the last call, as that `set`. Empty when every site told what it made.
    pub fn untold(&mut self, changes: &[(String, u32, u32, f64)]) -> Vec<Out> {
        let told = std::mem::take(&mut self.told);
        let owed: BTreeSet<Key> = changes.iter().map(|c| (0, c.0.clone(), c.1)).collect();
        owed.into_iter()
            .filter_map(|k| {
                let e = self.ledger.get(&k)?;
                let known = told.get(&(k.1.clone(), k.2)).is_some_and(|&s| s >= e.sseq);
                (!known).then(|| Out { to: None, name: "set", payload: set_payload(&k, e, self.epoch) })
            })
            .collect()
    }

    /// The ledger's digest of a cell for the classes in `mask` (bit i: CLASSES[i]): (facts, FNV-1a 64 of their canonical lines). The
    /// shared world's facts only; cached until one of the cell's facts changes.
    pub fn cell_digest(&mut self, cell: u32, mask: u32) -> (u32, u64) {
        if let Some(d) = self.digests.get(&(cell, mask)) {
            return *d;
        }
        let mut n = 0u32;
        let mut h = FNV_OFFSET;
        for (cls, subject, value, _) in self.cell_facts(cell, mask) {
            n += 1;
            h = fnv1a(h, digest_line(&cls, subject, value).as_bytes());
        }
        if self.digests.len() > 65_536 {
            self.digests.clear(); // (bounded)
        }
        self.digests.insert((cell, mask), (n, h));
        (n, h)
    }

    /// The cell's shared facts of the classes in `mask`, in canonical order (class name, then subject): (class, subject, value, sseq).
    pub fn cell_facts(&self, cell: u32, mask: u32) -> Vec<(String, u32, i32, u64)> {
        let Some(keys) = self.by_cell.get(&cell) else { return Vec::new() };
        // (the set is ordered by (scope, class, subject): already canonical)
        keys.iter()
            .filter(|k| k.0 == 0 && class_index(&k.1).is_some_and(|i| i < 32 && mask & (1 << i) != 0))
            .filter_map(|k| self.ledger.get(k).map(|e| (k.1.clone(), k.2, e.value, e.sseq)))
            .collect()
    }

    /// Every shared fact of class `cls`: (subject, value). The story's door states at start (main.rs `seed_story_doors`).
    pub fn facts_of(&self, cls: &str) -> Vec<(u32, i32)> {
        self.ledger.iter().filter(|(k, _)| k.0 == 0 && k.1 == cls).map(|(k, e)| (k.2, e.value)).collect()
    }

    /// (r1019) Every shared fact of class `cls` that is the server's own word (cause `a`): (subject, value).
    pub fn server_facts(&self, cls: &str) -> Vec<(u32, i32)> {
        self.ledger.range((0, cls.to_string(), 0)..=(0, cls.to_string(), u32::MAX)).filter(|(_, e)| e.cause == 'a').map(|(k, e)| (k.2, e.value)).collect()
    }

    /// (r1019) Whether anybody took the placed item `r` (an `item` fact, the party's or one player's own).
    pub fn taken(&self, r: u32) -> bool {
        self.ledger.iter().any(|(k, e)| k.2 == r && k.1 == "item" && e.value != 0)
    }

    /// The ledger's value of a shared fact and its sequence number.
    /// (r883) Every subject the ledger holds a campaign-wide fact of in class `cls` (savetruth.rs's kinds digest asks a loaded game them).
    pub fn subjects(&self, cls: &str) -> Vec<u32> {
        self.ledger.keys().filter(|k| k.0 == 0 && k.1 == cls).map(|k| k.2).collect()
    }

    pub fn fact(&self, cls: &str, subject: u32) -> Option<(i32, u64)> {
        self.ledger.get(&(0, cls.to_string(), subject)).map(|e| (e.value, e.sseq))
    }

    /// (r1160) Everyone the shared ledger has dead.
    pub fn deaths(&self) -> Vec<u32> {
        self.ledger.range((0, "death".to_string(), 0)..=(0, "death".to_string(), u32::MAX)).filter(|(_, e)| e.value != 0).map(|(k, _)| k.2).collect()
    }

    /// The cell a shared fact is filed under (0: nowhere).
    pub fn fact_cell(&self, cls: &str, subject: u32) -> Option<u32> {
        self.ledger.get(&(0, cls.to_string(), subject)).map(|e| e.cell)
    }

    /// When the oldest fact still in the ledger above `sseq` was set: how long a game that has acked `sseq` has been behind.
    pub fn unacked_since(&self, sseq: u64) -> Option<f64> {
        self.by_seq.range(sseq + 1..).next().and_then(|(_, k)| self.ledger.get(k)).map(|e| e.at)
    }

    pub fn seq(&self) -> u64 {
        self.sseq
    }

    /// (mq-run round 390, docs/design/bot-barriers.md) The pilots' live feed: every shared enable and open fact of the ledger as one
    /// small JSON line, `{"seq":N,"enable":{"000D74C0":1,..},"open":{..}}` (`open`: the `door`, `act2` and (r565) `anim` classes). The ledger holds a
    /// fact only for a reference something changed, so this is "what differs from the start state" by construction.
    pub fn live_facts(&self) -> String {
        // (r565) an `anim` fact's open bit is bit 0 (storyfacts.rs `anim_state`): its pair index above it is no "open"
        let obj = |classes: &[&str]| -> String {
            let mut v: Vec<(u32, i32)> = classes.iter().flat_map(|c| self.facts_of(c).into_iter().map(move |(s, x)| (s, if *c == "anim" { x & 1 } else { x }))).collect();
            v.sort();
            v.iter().map(|(s, x)| format!("\"{s:08X}\":{}", (*x != 0) as u8)).collect::<Vec<_>>().join(",")
        };
        format!("{{\"seq\":{},\"enable\":{{{}}},\"open\":{{{}}}}}\n", self.sseq, obj(&["enable"]), obj(&["door", "act2", "anim"]))
    }

    /// `live_facts` written whole (a temporary file, then a rename) to `<dir>/world-facts.json` when the ledger moved since the last
    /// write. `dir` is the pilots' party folder (`PILOT_PARTY_DIR`, which the gym's shell exports to the server and the bots alike):
    /// the bots read the authority's word there instead of asking a game. Nothing is written without that folder, or with
    /// `SK_WORLD_FACTS=0`. True when a file was written.
    pub fn write_live(&self, dir: Option<&std::path::Path>) -> bool {
        use std::sync::atomic::{AtomicU64, Ordering};
        static WRITTEN: AtomicU64 = AtomicU64::new(u64::MAX);
        let Some(dir) = dir.filter(|_| std::env::var("SK_WORLD_FACTS").map_or(true, |v| v != "0")) else { return false };
        let path = dir.join("world-facts.json");
        if WRITTEN.load(Ordering::Relaxed) == self.sseq && path.exists() {
            return false;
        }
        let tmp = dir.join("world-facts.json.tmp");
        let _ = std::fs::create_dir_all(dir);
        if std::fs::write(&tmp, self.live_facts()).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
            return false;
        }
        WRITTEN.store(self.sseq, Ordering::Relaxed);
        true
    }

    fn retract(&mut self, k: &Key, why: &str) -> Vec<Out> {
        let Some(gone) = self.remove(k) else { return Vec::new() };
        self.sseq += 1;
        let line = format!("U {} {:08X} {} {:08X}", self.sseq, k.0, k.1, k.2);
        self.append(line);
        self.stats.unset += 1;
        self.changes.push((k.1.clone(), k.2, gone.cell, gone.at.max(0.0)));
        vec![Out { to: None, name: "unset", payload: format!("{} {:08X} {} {:08X} {why}", k.1, k.2, self.sseq, self.epoch) }]
    }

    /// A shared fact retracted by the server itself (StatePipeCombat: an NPC's combat target when its AI stops running anywhere: its owner
    /// unloaded it with nobody near to take it, or left). Nothing if there was none.
    pub fn retract_fact(&mut self, cls: &str, subject: u32, why: &str) -> Vec<Out> {
        self.retract(&(0, cls.to_string(), subject), why)
    }

    /// A game's `reset "<cell> <space>"`: the engine reset that cell there. Every game that sees its cell reset says so (no cell owner).
    /// With `resets`, the cell's shared facts are retracted (the engine's defaults stand everywhere) once every game in its space has
    /// reported the reset within RESET_WINDOW (one player: at once); until then, and without `resets`, the reporter is sent the ledger
    /// again (its reset is a load: the ledger is put back over it).
    pub fn on_reset(&mut self, from: u16, payload: &str, now: f64, ctx: Ctx) -> (Vec<Out>, String) {
        let Some(cell) = payload.split_whitespace().next().and_then(hex).filter(|&c| c != 0) else { return (Vec::new(), String::new()) };
        let keys: Vec<Key> = self.ledger.iter().filter(|(k, e)| k.0 == 0 && e.cell == cell).map(|(k, _)| k.clone()).collect();
        if self.resets {
            let votes = self.reset_votes.entry(cell).or_default();
            votes.retain(|_, t| now - *t <= RESET_WINDOW);
            votes.insert(from, now);
            let (n, need) = (votes.len(), ctx.in_space.max(1) as usize);
            if n >= need {
                self.reset_votes.remove(&cell);
                let mut out = Vec::new();
                for k in &keys {
                    out.extend(self.retract(k, "reset"));
                }
                return (out, format!("reset #{from} cell {cell:08X}: all {n} games there saw it: {} facts retracted", keys.len()));
            }
            if self.reset_votes.len() > 4096 {
                self.reset_votes.retain(|_, v| v.values().any(|t| now - *t <= RESET_WINDOW)); // (bounded)
            }
            let out = keys.iter().filter_map(|k| self.ledger.get(k).map(|e| Out { to: Some(from), name: "set", payload: set_payload(k, e, self.epoch) })).collect();
            return (out, format!("reset #{from} cell {cell:08X}: {n} of {need} games there saw it: the ledger stands until all do"));
        }
        self.stats.resets_ignored += 1;
        let out = keys.iter().filter_map(|k| self.ledger.get(k).map(|e| Out { to: Some(from), name: "set", payload: set_payload(k, e, self.epoch) })).collect();
        (out, format!("reset #{from} cell {cell:08X}: ignored (the ledger stands): its {} facts told to #{from} again", keys.len()))
    }

    /// Arbitration's grant feeds the ledger (interaction-arbitration.md: the server decided; nothing to check here). A `taken` of
    /// a one-shot item (`take`, `quest`, `drop` on `item:<ref>`) is the fact `item <ref> = 1`; a quest item leaving a shared container
    /// (`cont` with a `<form>:-n q` delta) is the fact `cont <quest item form> = <container>`: "that quest item is gone from that
    /// container", idempotent where a delta is not (a rejoiner whose save already lacks it removes nothing more). Personal loot is
    /// never shared (loot.md). Returns the sets to tell everyone.
    pub fn on_grant(&mut self, winner: u16, key: &str, class: &str, detail: &str, now: f64) -> (Vec<Out>, Vec<String>) {
        let mut out = Vec::new();
        let mut lines = Vec::new();
        let subject = key.split(':').nth(1).and_then(|h| hex(&h[..h.len().min(8)])).filter(|&s| s != 0);
        let mut facts: Vec<(&str, u32, i32)> = Vec::new();
        match class {
            "take" | "quest" | "drop" if key.starts_with("item:") => facts.extend(subject.map(|s| ("item", s, 1))),
            "cont" => {
                for tok in detail.split_whitespace() {
                    let Some(q) = tok.strip_suffix('q') else { continue };
                    let mut it = q.split(':');
                    let (Some(form), Some(n)) = (it.next().and_then(hex), it.next().and_then(|n| n.parse::<i32>().ok())) else { continue };
                    if n < 0 {
                        if let Some(c) = subject {
                            facts.push(("cont", form, c as i32));
                        }
                    }
                }
            }
            _ => {}
        }
        for (cls, subj, value) in facts {
            let k: Key = (0, cls.to_string(), subj);
            if self.ledger.get(&k).is_some_and(|e| e.value == value) {
                continue;
            }
            self.sseq += 1;
            let e = Entry { value, cause: 'a', causer: 0, by: winner, oseq: 0, sseq: self.sseq, at: now, cell: 0, space: 0 };
            let line = Self::line_of(&k, &e);
            self.put(k.clone(), e.clone());
            self.append(line);
            self.stats.accepted += 1;
            let p = set_payload(&k, &e, self.epoch);
            lines.push(format!("grant #{winner} {key} -> set {p}"));
            out.push(Out { to: None, name: "set", payload: p });
        }
        (out, lines)
    }

    /// The server's own sim changed a server-simulated NPC's state (simhost.rs `Out::Fact`: its furniture, its right hand): a
    /// fact with the authority's cause, ledgered, replayed to joiners and re-applied on load like any other. Nothing if the
    /// ledger already has it from the server. Returns the sets to tell everyone and a line for the log.
    pub fn set_authority(&mut self, cls: &str, subject: u32, value: i32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        self.set_by_server(cls, subject, value, 'a', 0, now, cell, space)
    }

    /// (r882) `set_authority` with a causer: the server's crime fight's `hostile` fact names the thief (a player id) its anger is at,
    /// as the thief's own game once did (client StatePipe.cpp's hostile apply reads the causer).
    #[allow(clippy::too_many_arguments)]
    pub fn set_authority_by(&mut self, cls: &str, subject: u32, value: i32, causer: u32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        self.set_by_server(cls, subject, value, 'a', causer, now, cell, space)
    }

    /// (mq-run round 359) The server stops holding `seat` for `npc` (main.rs `tick_seats`: no package of its seats it now, or the story
    /// moved it to another space than the seat's, forcegreet.rs `seat_hold`): the server's own `furn` fact is retracted, a new fact of
    /// value 0 as the sim's stand-up is (`set_authority`), told to every game, ledgered, replayed to a joiner. The engine's rule
    /// (docs/re/FURNITURE.md: the furniture exit is the sit state back at 0, AIProcess +0x6878D0; docs/re/AI.md 3: a package that no
    /// longer seats the actor calls `InitiateGetUpPackage`; a MoveTo to another cell takes it out of its furniture). Nothing when the
    /// ledger's seat is another one or not the server's own word (cause `a`): a game-owned NPC's seat is its owner's to report.
    /// 23c61a1d leg 0: Hadvar's 000654E6 (Helgen's street) stood in the ledger for the whole leg after his package ended at MQ101 80;
    /// every game showed him out of it (divergence on all three) and the story actors' puppet was put back in it after every MoveTo.
    pub fn release_seat(&mut self, npc: u32, seat: u32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        match self.ledger.get(&(0, "furn".to_string(), npc)) {
            Some(e) if seat != 0 && e.value as u32 == seat && e.cause == 'a' => self.set_authority("furn", npc, 0, now, cell, space),
            _ => (Vec::new(), String::new()),
        }
    }

    /// (mq-run round 324) The server's VM flipped a two-state activator by a script's Activate (sk-papyrus `act2_flips`): the server's
    /// own `act2` fact as `set_authority`'s (told to every game, ledgered, replayed on join), and the reference is VM-driven from now on
    /// (`vm_owned`).
    pub fn set_vm_owned(&mut self, subject: u32, value: i32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        if subject != 0 {
            self.vm_owned.insert(subject);
        }
        self.set_authority("act2", subject, value, now, cell, space)
    }

    /// (mq-run round 402, `SK_TRIGGER_ENABLE_FACTS`) The server's VM switched a placed reference on or off from a trigger crossing
    /// (storytrig.rs `ledger_switches`: a box's script run from a player's server-side pose, or a later script on a reference a box
    /// already switched): the server's own `enable` fact as `set_authority`'s (told to every game, ledgered, replayed on join, in
    /// `write_live`'s feed), and the reference is VM-switched from now on (`vm_enable`).
    pub fn set_vm_enable(&mut self, subject: u32, value: i32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        if subject != 0 {
            self.vm_enable.insert(subject);
        }
        self.set_authority("enable", subject, value, now, cell, space)
    }

    /// Whether the server's scripts switch `subject`'s enable state (`vm_enable`).
    pub fn vm_switches(&self, subject: u32) -> bool {
        self.vm_enable.contains(&subject)
    }

    /// Whether the VM drives `subject`'s act2 state (`vm_owned`).
    pub fn vm_owns(&self, subject: u32) -> bool {
        self.vm_owned.contains(&subject)
    }

    /// (round 324) Whether a game's `chg` is a report, with no player's use behind it, of another value than the ledger's for a
    /// VM-driven two-state activator; `first`: this (reference, value) is refused for the first time (the one log line).
    fn vm_refusal(&mut self, c: &Change, k: &Key) -> Option<(i32, bool)> {
        let owned = match c.cls.as_str() {
            "act2" => c.cause != 'p' && self.vm_owned.contains(&c.subject),
            "enable" => self.vm_enable.contains(&c.subject), // (round 402: no cause of a game's is a player's use of it)
            _ => false,
        };
        if c.scope != 0 || !owned {
            return None;
        }
        let held = self.ledger.get(k).filter(|e| e.value != c.value)?.value;
        Some((held, self.vm_corrected.insert((c.subject, c.value))))
    }

    /// The campaign's standing state at the server's start (its done stages' lever pulls): ledgered and told like `set_authority`, but a
    /// standing fact (`standing`): a script or a player changing it a moment later is not held off by the authority's rank.
    pub fn seed_authority(&mut self, cls: &str, subject: u32, value: i32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        let r = self.set_by_server(cls, subject, value, 'a', 0, now, cell, space);
        if self.ledger.get(&(0, cls.to_string(), subject)).is_some_and(|e| e.value == value && e.cause == 'a') {
            self.standing.insert((0, cls.to_string(), subject));
        }
        r
    }

    /// What a server-simulated NPC did to the world (its sim's event: a door it opened): a fact with the NPC's cause (`n`, ranked as any
    /// NPC's doing: a player may undo it at once), ledgered like any other. No game reports it (`causer_server_sim`).
    pub fn set_by_server_npc(&mut self, cls: &str, subject: u32, value: i32, npc: u32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        // (round 341b) a door the server's NPC opens is never left open and locked in the ledger: the sim's NPC opens a locked door only
        // with its key, and that Activate unlocks it (sk-sim sim.rs, INTERACTION.md 5): the ledger's lock goes with it, the same moment
        let mut unlocked = (Vec::new(), String::new());
        if cls == "door" && value == 1 && self.ledger.get(&(0, "lock".to_string(), subject)).is_some_and(|e| e.value != 0) {
            unlocked = self.set_by_server("lock", subject, 0, 'n', npc, now, cell, space);
        }
        let (o, l) = self.set_by_server(cls, subject, value, 'n', npc, now, cell, space);
        unlocked.0.extend(o);
        (unlocked.0, if unlocked.1.is_empty() { l } else { format!("{}; {l}", unlocked.1) })
    }

    /// (mq-run round 257, crime.rs) The server's own decision about one character's fact (its bounty from an assault the server judged):
    /// ledgered in that character's scope (`char_scope`), replayed to its game only (`set_for`) on join and after a restart.
    pub fn set_char_authority(&mut self, scope: u32, cls: &str, subject: u32, value: i32, now: f64) -> (Vec<Out>, String) {
        if !is_char_scope(scope) {
            return (Vec::new(), String::new());
        }
        self.set_by_server_in(scope, cls, subject, value, 'a', 0, now, 0, 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_by_server(&mut self, cls: &str, subject: u32, value: i32, cause: char, causer: u32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        self.set_by_server_in(0, cls, subject, value, cause, causer, now, cell, space)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_by_server_in(&mut self, scope: u32, cls: &str, subject: u32, value: i32, cause: char, causer: u32, now: f64, cell: u32, space: u32) -> (Vec<Out>, String) {
        let k: Key = (scope, cls.to_string(), subject);
        let Some(merge) = merge_of(cls) else { return (Vec::new(), String::new()) };
        if subject == 0 || self.ledger.get(&k).is_some_and(|e| e.value == value && e.cause == cause) {
            return (Vec::new(), String::new());
        }
        if scope == 0 && cls == "death" && self.starts_dead.contains(&subject) {
            if value != 0 { return (Vec::new(), String::new()); }
            self.starts_dead.remove(&subject);
            self.changes.push((cls.to_owned(), subject, cell, now));
        }
        if merge == Merge::Monotonic && value == 0 {
            // (alive again in the sim: the death is retracted; nothing if there was none)
            let o = self.retract(&k, "server");
            let line = if o.is_empty() { String::new() } else { format!("unset (the server's sim) {cls} {subject:08X}") };
            return (o, line);
        }
        self.sseq += 1;
        let e = Entry { value, cause, causer, by: 0, oseq: 0, sseq: self.sseq, at: now, cell, space };
        let line = Self::line_of(&k, &e);
        self.put(k.clone(), e.clone());
        self.append(line);
        self.stats.accepted += 1;
        self.changes.push((k.1.clone(), k.2, cell, now));
        let p = set_payload(&k, &e, self.epoch);
        (vec![Out { to: None, name: "set", payload: p.clone() }], format!("set (the server's sim) {p}"))
    }

    /// A game's `ask "<class> <subject> <space>"` (an older game's drift: a causer-less change it did not report). If the ledger has the
    /// subject, the asker is told it again; otherwise nothing: no game is asked for "the authority's state" (there is no cell owner; every
    /// game witnesses a causer-less change it sees, `WITNESS_WINDOW`).
    pub fn on_ask(&mut self, from: u16, payload: &str) -> (Vec<Out>, String) {
        let t: Vec<&str> = payload.split_whitespace().collect();
        let (Some(cls), Some(subject)) = (t.first().filter(|c| merge_of(c).is_some()), t.get(1).and_then(|s| hex(s))) else { return (Vec::new(), String::new()) };
        let k: Key = (0, cls.to_string(), subject);
        self.stats.asks += 1;
        if let Some(e) = self.ledger.get(&k) {
            return (vec![Out { to: Some(from), name: "set", payload: set_payload(&k, e, self.epoch) }], format!("ask #{from} {cls} {subject:08X}: told the ledger's {}", e.value));
        }
        (Vec::new(), format!("ask #{from} {cls} {subject:08X}: no fact (its own state stands)"))
    }

    /// Facts past `ttl` (a realm's): retracted.
    pub fn expire(&mut self, now: f64) -> Vec<Out> {
        let Some(ttl) = self.ttl else { return Vec::new() };
        let old: Vec<Key> = self.ledger.iter().filter(|(_, e)| now - e.at > ttl).map(|(k, _)| k.clone()).collect();
        let mut out = Vec::new();
        for k in old {
            self.stats.expired += 1;
            out.extend(self.retract(&k, "expired"));
        }
        out
    }

    /// (r1017) The `cls` facts on the subjects `of` names are dropped, with no word to the games: at the server's start, before any joins.
    /// Returns how many.
    pub fn forget_facts(&mut self, cls: &str, of: impl Fn(u32) -> bool) -> usize {
        let keys: Vec<Key> = self.ledger.keys().filter(|k| k.0 == 0 && k.1 == cls && of(k.2)).cloned().collect();
        for k in &keys {
            self.remove(k);
            self.sseq += 1;
            let line = format!("U {} {:08X} {} {:08X}", self.sseq, k.0, k.1, k.2);
            self.append(line);
        }
        keys.len()
    }

    /// A runtime-spawned subject is gone for good: its facts go with it (no broadcast: the despawn says it).
    pub fn forget_subject(&mut self, subject: u32) {
        let keys: Vec<Key> = self.ledger.keys().filter(|k| k.2 == subject).cloned().collect();
        for k in keys {
            self.remove(&k);
            self.sseq += 1;
            let line = format!("U {} {:08X} {} {:08X}", self.sseq, k.0, k.1, k.2);
            self.append(line);
        }
    }

    /// (round 508) A game's legacy world `SetOpen` (world.rs; Quests.cpp's activation watch) under `world_strict`: refused when its
    /// player did not cause it (third token not `p`, or an NPC's: third token `n` or fourth `n`), with what to send back; None: go on.
    pub fn unprompted_set_open(&mut self, shared: &mut crate::world::Shared, bytes: &[u8], placed: Option<i32>) -> Option<Unprompted> {
        let e = crate::world::decode(bytes).filter(|e| e.ns == crate::world::NS && e.name == "SetOpen")?;
        let t: Vec<&str> = e.payload.split_whitespace().collect();
        let form = t.first().and_then(|f| u32::from_str_radix(f, 16).ok())?;
        let reported = t.get(1).and_then(|v| v.parse::<i32>().ok())?;
        let npc = t.get(2).copied() == Some("n") || t.get(3).copied() == Some("n");
        if !npc && (!self.world_strict || t.get(2).copied() == Some("p")) {
            return None; // (its player's own use: the usual rules; an NPC's never, r964)
        }
        // (r883, SK_PLACED_OPEN_ANSWERED) a door's own ledger fact (`door`) is the server's too, not only a two-state activator's (`act2`)
        let fact = self.fact("act2", form).or_else(|| crate::savetruth::placed_open_on().then(|| self.fact("door", form)).flatten());
        let (server, source) = match (fact, shared.held_open(form)) {
            (Some((v, _)), _) => (Some(v), "the ledger's"),
            (None, Some(v)) => (Some(v), "the world store's accepted"),
            (None, None) => (placed, "the data's placed"),
        };
        if server == Some(reported) {
            self.stats.duplicates += 1;
            return Some(Unprompted { form, reported, server, send: None, why: format!("agrees with {source} {reported}: a no-op"), agrees: true });
        }
        self.stats.unprompted_refused += 1;
        let send = server.filter(|&v| v != reported && shared.put_back_once(e.sender, form, v)).map(|v| crate::world::encode(0, "SetOpen", &format!("{form:08X} {v}")));
        let why = match server {
            Some(v) => format!("not its player's doing (no cause); {source} {v} stands{}", if send.is_some() { ", put back" } else { "" }),
            None => "not its player's doing (no cause); the server has no value for it (none in the data): not ledgered, not relayed".to_string(),
        };
        Some(Unprompted { form, reported, server, send, why, agrees: false })
    }

    /// What a joining (or returning) game is told: every fact in sequence order, then `ready`.
    pub fn replay(&mut self) -> Vec<Out> {
        let mut out: Vec<Out> = self
            .by_seq
            .values()
            .filter_map(|k| self.ledger.get(k).map(|e| Out { to: None, name: "set", payload: set_payload(k, e, self.epoch) }))
            .collect();
        self.stats.replayed += out.len() as u64;
        out.push(Out { to: None, name: "ready", payload: format!("{:08X} {}", self.epoch, self.sseq) });
        out
    }

    pub fn summary(&self) -> String {
        let s = &self.stats;
        format!(
            "state: {} facts (seq {}); {} accepted, {} duplicates, {} held by a higher cause, {} not the reporter, {} monotonic refused, {} grant-class, {} malformed, {} retracted, {} resets ignored, {} evicted, {} expired, {} replayed; near: {} asks, {} re-sent, {} dropped; causer-less witnesses: {} confirmed by a second game, {} by nobody disagreeing, {} splits, {} stale; traps: {} springings, {} race reports folded",
            self.ledger.len(),
            self.sseq,
            s.accepted,
            s.duplicates,
            s.held,
            s.not_reporter,
            s.monotonic,
            s.grant,
            s.malformed,
            s.unset,
            s.resets_ignored,
            s.evicted,
            s.expired,
            s.replayed,
            s.near_asks,
            s.near_sent,
            s.near_skipped,
            s.confirmed_peer,
            s.confirmed_alone,
            s.splits,
            s.stale_witness,
            s.springs,
            s.spring_races
        )
    }
}

/// A character's own scope (StatePipe.h `kCharacter`): facts that travel with one character, whoever's game it is in this run (its
/// bounties: docs/design/mq-run.md, the bounty fact). A game names its own as `kCharacter | its session id` (all it knows); the session
/// id is the join order of this run of the server, so the ledger keys the fact by the character instead: `kCharacter | a hash of the
/// player's name` (the name the game joins with: the same character after a relaunch, a rejoin, a server restart). Told back to that
/// character's game only, in its session id's form.
pub const CHARACTER: u32 = 0x4000_0000;
const SCOPE_KIND: u32 = 0xE000_0000; // (kInstance | kCharacter | kParty)

/// The ledger's scope for the character a player plays (FNV-1a of the lower-cased name, 29 bits, never 0).
pub fn char_scope(name: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in name.trim().to_lowercase().bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    CHARACTER | ((h & !SCOPE_KIND).max(1))
}

pub fn is_char_scope(scope: u32) -> bool {
    scope & SCOPE_KIND == CHARACTER
}

/// A game's `chg` (or `reset`) in a character scope: its own (`kCharacter | its session id`) becomes its character's stable scope; another's
/// is refused (None: no game writes another character's state). Any other payload is returned unchanged.
pub fn inbound_scope(payload: &str, me_id: u16, name: &str) -> Option<String> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    let Some(scope) = (if t.len() == 9 { hex(t[8]) } else { None }) else { return Some(payload.to_string()) };
    if !is_char_scope(scope) {
        return Some(payload.to_string());
    }
    if scope != CHARACTER | me_id as u32 {
        return None;
    }
    Some(format!("{} {:08X}", t[..8].join(" "), char_scope(name)))
}

/// A `set` as one game is told it: a character's fact only to the game playing that character, its scope in that game's session-id form
/// (None: not this game's to know); any other `set` unchanged.
pub fn set_for(payload: &str, id: u16, name: &str) -> Option<String> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    let Some(scope) = (if t.len() == 10 { hex(t[9]) } else { None }).filter(|&s| is_char_scope(s)) else { return Some(payload.to_string()) };
    (char_scope(name) == scope).then(|| format!("{} {:08X}", t[..9].join(" "), CHARACTER | id as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chg(cls: &str, subj: u32, v: i32, cause: char, oseq: u32) -> String {
        format!("{cls} {subj:08X} {v} {cause} 0001A66B 0000003C 000133C6 {oseq}")
    }
    fn names(o: &[Out]) -> Vec<(&'static str, Option<u16>)> {
        o.iter().map(|x| (x.name, x.to)).collect()
    }

    /// (r1039) `dead` asks each scope for the subject: the answer of the walk of the whole ledger, in any scope, a value 0 is not dead.
    #[test]
    fn r1039_dead_is_the_whole_ledgers_answer_in_any_scope() {
        let mut p = Pipe::open(None, 1);
        for (f, v) in [(0x10u32, 1), (0x11, 0), (0x12, 1), (0x13, 1)] {
            let _ = p.set_authority("death", f, v, 1.0, 0, 0);
        }
        let _ = p.set_authority("enable", 0x14, 1, 1.0, 0, 0);
        for (scope, f) in [(7u32, 0x12u32), (u32::MAX, 0x13)] {
            let e = p.ledger.remove(&(0, "death".to_string(), f)).unwrap();
            p.ledger.insert((scope, "death".to_string(), f), e);
        }
        for f in 0x0F..0x16u32 {
            let walk = p.ledger.iter().any(|((_, cls, subj), e)| *subj == f && cls == "death" && e.value != 0);
            assert_eq!(p.dead(f), walk, "{f:X}");
            assert_eq!(walk, [0x10, 0x12, 0x13].contains(&f), "{f:X}");
        }
    }

    /// (r909, SK_REFUSAL_PUTS_BACK) the put-back class: a refusal always answers. Off (`put_back` false): r906's gap, a bare deny.
    #[test]
    fn r912_a_games_seat_word_is_refused_at_the_intake_and_answered_with_the_servers_seat() {
        // Bleak Falls' draugr 000380B3: no server driver runs it; the server's first look has ledgered its data's seat (the
        // sarcophagus 0003809A, seatdata.rs). A game then claims it sits on a chair.
        let (npc, coffin, chair) = (0x380B3, 0x3809A, 0x654ED);
        let intake = |cls: &str| Ctx { server_sim: crate::strict::server_owns(cls, false), ..Ctx::default() };
        let mut p = Pipe::open(None, 1);
        let _ = p.set_authority("furn", npc, coffin, 1.0, 0, 0x371DE);
        let (o, l) = p.on_change(2, &chg("furn", npc, chair, 's', 1), 2.0, intake("furn"));
        assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "refused, and the claimant answered with the server's seat: {l}");
        assert!(o[1].payload.starts_with(&format!("furn {npc:08X} {coffin} a ")), "{}", o[1].payload);
        assert_eq!(p.fact("furn", npc).map(|f| f.0), Some(coffin), "the ledger keeps the server's seat");
        // the NPC's own cause (a game that thinks it runs it) and a claim of "none" are refused the same way
        let (o, _) = p.on_change(3, &chg("furn", npc, 0, 'n', 1), 3.0, intake("furn"));
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))]);
        assert_eq!(p.fact("furn", npc).map(|f| f.0), Some(coffin));
        // an NPC the data seats nowhere (no ledger fact): refused, and the server's own "none" ledgered and told (r909's put-back)
        let (o, _) = p.on_change(2, &chg("furn", 0x35534, chair, 's', 2), 4.0, intake("furn"));
        assert_eq!(names(&o), vec![("deny", Some(2)), ("set", None)]);
        assert_eq!(p.fact("furn", 0x35534).map(|f| f.0), Some(0));
        // THE FAULT (the removed row main::on_state::seat-owners-word): the intake before r912 passed `server_sim: false` for an NPC
        // no driver ran, and the pipe then took the game's word and told it to every game
        let mut old = Pipe::open(None, 1);
        let _ = old.set_authority("furn", npc, coffin, 1.0, 0, 0x371DE);
        let (o, _) = old.on_change(2, &chg("furn", npc, chair, 'n', 1), 2.0, Ctx { server_sim: false, ..Ctx::default() });
        assert!(!o.iter().any(|x| x.name == "deny") && old.fact("furn", npc).map(|f| f.0) == Some(chair), "before: adopted ({:?})", names(&o));
        // (r939) its death too; another actor class on an undriven NPC is not this rule's: the intake bit stays off for it
        assert!(!intake("equip").server_sim && intake("death").server_sim);
    }

    /// (r918, SK_REFUSAL_ANSWERED_ONCE) THE ANSWER FLOOD (r915: save_truth_wire.py's stubborn game, told the server's seat 30 times
    /// in 60 s). One answer per distinct claim; the same claim again is counted, its fact not sent again inside `REFUSAL_REANSWER`,
    /// its verdict only while the bucket lasts, the divergence reported once; a load owes the answer again. Every refused class goes
    /// through the one gate: a seat (`server`), a target (`server-combat`, with r909's put-back), a causer-less door (`unprompted`).
    /// Off (`once` false): the fault, 30 answers for 30 claims.
    #[test]
    fn r918_a_refused_claim_is_answered_once_then_counted_and_its_divergence_reported_once() {
        let (npc, coffin, chair, other) = (0x380B3, 0x3809A, 0x654ED, 0x654EE);
        let intake = |cls: &str| Ctx { server_sim: crate::strict::server_owns(cls, false), ..Ctx::default() };
        for on in [true, false] {
            let mut p = Pipe::open(None, 1);
            p.once = on;
            let _ = p.set_authority("furn", npc, coffin, 1.0, 0, 0x371DE);
            // the stubborn game #3: its save's seat again every 2 s, 30 times in a minute
            let (mut sets, mut denies, mut lines, mut diverged) = (0, 0, 0, Vec::new());
            for i in 0..30u32 {
                let (o, l) = p.on_change(3, &chg("furn", npc, chair, 's', i + 1), 2.0 + 2.0 * i as f64, intake("furn"));
                sets += o.iter().filter(|x| x.name == "set" && x.to == Some(3)).count();
                denies += o.iter().filter(|x| x.name == "deny" && x.to == Some(3)).count();
                lines += !l.is_empty() as u32;
                if l.starts_with("divergence: ") {
                    diverged.push(l);
                }
                assert!(o.iter().all(|x| x.to == Some(3)), "a refusal is the claimant's alone: {:?}", names(&o));
            }
            assert_eq!(p.fact("furn", npc).map(|f| f.0), Some(coffin), "never applied");
            if !on {
                assert_eq!((sets, denies, lines, diverged.len()), (30, 30, 30, 0), "off: the flood, the server's seat said for every claim");
                continue;
            }
            assert_eq!(sets, 1, "the server's seat is said once (the last claim is 58 s after it: inside REFUSAL_REANSWER)");
            assert_eq!(denies, 30, "each claim has its verdict at this pace (a real game's change in flight is undone by it)");
            assert_eq!(diverged.len(), 1, "the divergence is reported once: {diverged:?}");
            assert!(diverged[0].contains(&format!("#3 keeps claiming furn {npc:08X}={chair} (s)")) && diverged[0].contains(&format!("the server's is {coffin} (fact ")), "{}", diverged[0]);
            assert_eq!(lines, 2, "the first refusal's line and the divergence: nothing per claim");
            assert_eq!((p.stats.refusal_repeats, p.stats.refusal_facts_held, p.stats.refusal_verdicts_held, p.stats.refusal_divergences), (29, 29, 0, 1));
            // the rate limit: a minute after the fact was last sent it is sent once more, and no sooner again
            let (o, l) = p.on_change(3, &chg("furn", npc, chair, 's', 40), 62.5, intake("furn"));
            assert_eq!((names(&o), l.as_str()), (vec![("deny", Some(3)), ("set", Some(3))], ""));
            let (o, _) = p.on_change(3, &chg("furn", npc, chair, 's', 41), 64.5, intake("furn"));
            assert_eq!(names(&o), vec![("deny", Some(3))]);
            // a flood (200 claims in one second): the verdict bucket, then silence; counted
            let before = p.stats.refusal_verdicts_held;
            let sent: usize = (0..200u32).map(|i| p.on_change(3, &chg("furn", npc, chair, 's', 50 + i), 70.0 + i as f64 * 0.005, intake("furn")).0.len()).sum();
            assert!(sent <= VERDICT_BURST as usize + 2, "{sent} messages for 200 claims in a second");
            assert_eq!(p.stats.refusal_verdicts_held - before, 200 - sent as u64);
            // a distinct claim (another furniture) has its own one answer; another game its own
            let (o, _) = p.on_change(3, &chg("furn", npc, other, 's', 300), 80.0, intake("furn"));
            assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "a distinct claim");
            let (o, _) = p.on_change(2, &chg("furn", npc, chair, 's', 1), 81.0, intake("furn"));
            assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "each game is answered");
            // a game cycling values is not answered per value for ever
            let cyc: usize = (0..40u32).map(|i| p.on_change(2, &chg("furn", npc, 0x700 + (i % 8) as i32, 's', 2 + i), 82.0 + i as f64, intake("furn")).0.iter().filter(|x| x.name == "set").count()).sum();
            assert!(cyc <= REFUSAL_VALUES, "{cyc} answers to a game cycling 8 values");
            // its load: the save may have put the value back, so the answer is owed once more
            p.loaded(3);
            let (o, l) = p.on_change(3, &chg("furn", npc, chair, 's', 400), 130.0, intake("furn"));
            assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
            // the server's fact changes (every game is told then): a claim on the new fact is a new claim
            let (o, _) = p.on_change(3, &chg("furn", npc, chair, 's', 401), 131.0, intake("furn"));
            assert_eq!(names(&o), vec![("deny", Some(3))]);
            let _ = p.set_authority("furn", npc, 0, 132.0, 0, 0x371DE);
            let (o, _) = p.on_change(3, &chg("furn", npc, chair, 's', 402), 133.0, intake("furn"));
            assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))]);
            // THE CLASS, not the seat: a refused target (main.rs's `deny_change`, r909's put-back) ...
            let foe = 0x7F00_0001u32 as i32;
            let (o, _) = p.deny_change(2, &chg("target", npc, foe, 's', 1), "server-combat", 140.0, None);
            assert_eq!(names(&o), vec![("deny", Some(2)), ("set", None)], "the put-back, to every game, once");
            let t: Vec<_> = (0..6u32).map(|i| p.deny_change(2, &chg("target", npc, foe, 's', 2 + i), "server-combat", 141.0 + i as f64, None)).collect();
            assert!(t.iter().all(|(o, _)| names(o) == vec![("deny", Some(2))]), "its repeats: the verdict alone");
            assert_eq!(t.iter().filter(|(_, l)| l.starts_with("divergence: ")).count(), 1);
            // ... and a causer-less door (`unprompted`, world strict): the player's own act made again is input, never a divergence
            let door = 0x10757B;
            let _ = p.set_authority("door", door, 0, 150.0, 0, 0x3C);
            let d: Vec<_> = (0..6u32).map(|i| p.on_change(2, &chg("door", door, 1, 's', 20 + i), 151.0 + i as f64, Ctx::default())).collect();
            assert_eq!(d.iter().map(|(o, _)| o.iter().filter(|x| x.name == "set").count()).sum::<usize>(), 1, "the door's state said once");
            assert_eq!(d.iter().filter(|(_, l)| l.starts_with("divergence: ")).count(), 1);
            assert_eq!(p.fact("door", door).map(|f| f.0), Some(0));
        }
    }

    /// (r1119, SK_SEED_TOLD) the fact a refused world claim makes is told to every game, once; a second claim makes no new fact.
    #[test]
    fn r1119_the_placed_state_a_refused_world_claim_makes_a_fact_is_told_to_every_game() {
        for cls in ["door", "lock", "enable", "act2"] {
            for on in [false, true] {
                let mut p = Pipe::open(None, 1);
                p.seed_told = on;
                let ctx = || Ctx { placed: Some(0), ..Ctx::default() };
                for (i, v) in [(1, 0), (2, 1)] {
                    // (the claim that is the placed state already, the run's; and one that is not)
                    let subject = 0x91583 + i;
                    let (o, l) = p.on_change(1, &chg(cls, subject, v, 's', i), 1.0, ctx());
                    let to = if on { None } else { Some(1) };
                    assert_eq!(names(&o), vec![("deny", Some(1)), ("set", to)], "{cls} on {on}: {l}");
                    assert!(o[1].payload.starts_with(&format!("{cls} {subject:08X} 0 a ")), "{}", o[1].payload);
                    assert!(l.starts_with("refused: world "), "{l}");
                    assert_eq!(p.fact(cls, subject).map(|f| f.0), Some(0));
                    let seq = p.seq();
                    let (o, _) = p.on_change(3, &chg(cls, subject, 1, 's', 9), 2.0, ctx());
                    assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "a fact that stands: only the claimant is told it");
                    assert_eq!(p.seq(), seq);
                }
                // (no placed state in the data: no fact, nothing told)
                let (o, _) = p.on_change(1, &chg(cls, 0x99, 1, 's', 20), 3.0, Ctx::default());
                assert_eq!(names(&o), vec![("deny", Some(1))]);
            }
        }
    }

    /// (r1126, SK_OWED_TOLD) whatever site makes a fact, what no `set` to every game carried is found in the same pass, once.
    #[test]
    fn r1126_a_change_every_game_owes_is_told_to_every_game_whichever_site_made_it() {
        // one pass of main.rs: what the site returned is sent, then `flush_state` takes the changes
        let pass = |p: &mut Pipe, sent: &[Out]| {
            sent.iter().for_each(|o| p.note_told(o));
            let c = p.take_changes();
            let u = p.untold(&c);
            u.iter().for_each(|o| p.note_told(o));
            u.into_iter().map(|o| (o.to, o.payload.split(' ').take(3).collect::<Vec<_>>().join(" "))).collect::<Vec<_>>()
        };
        // rule 0a: an NPC's weapon from a game, the server's loadout made the fact: the claimant alone was sent it
        let mut p = Pipe::open(None, 1);
        p.equip_refused = true;
        let (o, l) = p.on_change(1, &chg("equip", 0x1A677, 0x12EB7, 's', 1), 1.0, Ctx { placed: Some(0x13135), ..Ctx::default() });
        assert!(l.starts_with("refused: world equip"), "{l}");
        assert!(o.iter().all(|x| x.to == Some(1)), "the site itself tells the claimant alone: {o:?}");
        assert_eq!(pass(&mut p, &o), vec![(None, format!("equip 0001A677 {}", 0x13135))]);
        // r1119's site with its own switch off: found all the same
        let mut p = Pipe::open(None, 1);
        (p.world_strict, p.seed_told) = (true, false);
        let (o, _) = p.on_change(1, &chg("door", 0x91583, 0, 's', 1), 1.0, Ctx { placed: Some(0), ..Ctx::default() });
        assert_eq!(pass(&mut p, &o), vec![(None, "door 00091583 0".to_string())]);
        // a site that drops what it is given back
        let _ = p.set_authority("lock", 0x77, 1, 2.0, 0x10, 0x10);
        assert_eq!(pass(&mut p, &[]), vec![(None, "lock 00000077 1".to_string())]);
        // the sites that tell every game: nothing more is sent
        let (o, _) = p.set_authority("enable", 0x78, 0, 3.0, 0x10, 0x10);
        assert!(pass(&mut p, &o).is_empty());
        let (mut o, _) = p.set_by_server_npc("door", 0x91583, 1, 9, 4.0, 0x10, 0x10);
        o.extend(p.set_by_server_npc("door", 0x91583, 0, 9, 4.0, 0x10, 0x10).0);
        assert!(pass(&mut p, &o).is_empty(), "opened and shut in one pass, both told");
        let o = p.retract_fact("enable", 0x78, "test");
        assert!(pass(&mut p, &o).is_empty(), "a retraction is its own word");
        assert!(pass(&mut p, &[]).is_empty(), "said once");
    }

    #[test]
    fn r909_a_refusal_with_no_ledger_fact_is_answered_with_the_servers_own_value() {
        let npc = 0x10DE2A;
        let claim = 0x7F00_0001u32 as i32;
        for on in [false, true] {
            let mut p = Pipe::open(None, 1);
            p.put_back = on;
            // a game's `target` on an NPC the server fights nobody with (main.rs's combat refusal): no ledger fact
            let (o, l) = p.deny_change(2, &chg("target", npc, claim, 's', 1), "server-combat", 1.0, None);
            // a game's seat on an NPC the server runs (rule 0, `server_sim`), which stands: no ledger fact
            let (o2, l2) = p.on_change(2, &chg("furn", npc, 0x654ED, 's', 2), 2.0, Ctx { server_sim: true, ..Ctx::default() });
            if !on {
                assert_eq!(names(&o), vec![("deny", Some(2))], "off: the old bare deny (the claimant keeps its claim)");
                assert_eq!(names(&o2), vec![("deny", Some(2))]);
                assert!(p.fact("target", npc).is_none() && p.fact("furn", npc).is_none() && l.is_empty());
                continue;
            }
            assert_eq!(names(&o), vec![("deny", Some(2)), ("set", None)], "the server's own value is told, the claimant with the others: {l}");
            assert!(o[1].payload.starts_with(&format!("target {npc:08X} 0 a ")), "{}", o[1].payload);
            assert_eq!(p.fact("target", npc).map(|f| f.0), Some(0), "ledgered as the server's (a joiner and a digest see it)");
            assert_eq!(names(&o2), vec![("deny", Some(2)), ("set", None)], "{l2}");
            assert!(o2[1].payload.starts_with(&format!("furn {npc:08X} 0 a ")) && l2.contains("put back"), "{} / {l2}", o2[1].payload);
            assert_eq!(p.stats.put_back, 2);
            // the same claim again: nothing new is ledgered, and (r918, SK_REFUSAL_ANSWERED_ONCE) the fact is not said again: the
            // claimant was told it with the put-back and holds it (before r918: the deny's own `set` beside every refusal)
            let seq = p.seq();
            let (o, _) = p.deny_change(2, &chg("target", npc, claim, 's', 3), "server-combat", 3.0, None);
            assert_eq!(names(&o), vec![("deny", Some(2))]);
            assert_eq!((p.seq(), p.stats.put_back), (seq, 2));
            // a claim that IS the server's value (none) is refused and nothing is ledgered or told for it
            let (o, _) = p.deny_change(3, &chg("hostile", npc, 0, 's', 1), "server-combat", 4.0, None);
            assert_eq!(names(&o), vec![("deny", Some(3))]);
            assert!(p.fact("hostile", npc).is_none());
            // a door nothing has moved, told open with no player's use: put back to the data's placed state (rule 1-world's own seed),
            // which is a new fact: told to every game (r1119, SK_SEED_TOLD); off, to the claimant alone
            for (door, seed_told, to) in [(0x10757A, false, Some(2)), (0x10757B, true, None)] {
                p.seed_told = seed_told;
                let (o, l) = p.on_change(2, &chg("door", door, 1, 's', 4), 5.0, Ctx { placed: Some(0), ..Ctx::default() });
                assert_eq!(names(&o), vec![("deny", Some(2)), ("set", to)], "seed_told {seed_told}: {l}");
                assert_eq!(p.fact("door", door).map(|f| f.0), Some(0));
                // ... and a later refusal, of a fact that stands, answers only its claimant either way
                let (o, l) = p.on_change(3, &chg("door", door, 1, 's', 4), 5.5, Ctx { placed: Some(0), ..Ctx::default() });
                assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "seed_told {seed_told}: {l}");
            }
            // ... and an NPC's open of it by a game that does not run the NPC (attribution): the placed state again, by the class rule
            let (o, l) = p.on_change(2, &chg("door", 0x10757C, 1, 'n', 5), 6.0, Ctx { causer_owner: Some(1), placed: Some(0), ..Ctx::default() });
            assert_eq!(names(&o), vec![("deny", Some(2)), ("set", None)], "{l}");
            assert_eq!(p.fact("door", 0x10757C).map(|f| f.0), Some(0));
            // a door the data does not place: refused, counted as NOT answered (the server has no value to give), never adopted
            let (o, l) = p.on_change(2, &chg("door", 0x10757D, 1, 's', 6), 7.0, Ctx::default());
            assert_eq!(names(&o), vec![("deny", Some(2))]);
            assert!(p.fact("door", 0x10757D).is_none() && l.contains("NOT ANSWERED"), "{l}");
            assert_eq!(p.stats.put_back_none, 1);
            // a death has no value that undoes it: no fact of 0 is made (the client's Guardian and the server's stream put it back)
            let (o, _) = p.deny_change(2, &chg("death", npc, 1, 'p', 7), "strict", 8.0, None);
            assert_eq!(names(&o), vec![("deny", Some(2))]);
        }
    }

    /// (round 390) the pilots' live feed: the ledger's enable and open facts, the file rewritten only when the ledger moved
    #[test]
    fn r939_a_games_death_word_is_refused_at_the_intake_whatever_caused_it() {
        for cause in ['p', 'n', 's', 'r'] {
            let mut p = Pipe::open(None, 7);
            let owned = crate::strict::server_owns("death", false);
            let (o, l) = p.on_change(2, &chg("death", 0x13489, 1, cause, 1), 1.0, Ctx { server_sim: owned, ..Ctx::default() });
            assert_eq!(names(&o), vec![("deny", Some(2))], "{cause}: {l}");
            assert!(p.get(0, "death", 0x13489).is_none(), "{cause}: never ledgered from a game");
            // the server's own death: once, to every game; a second telling is nothing
            assert_eq!(names(&p.set_authority("death", 0x13489, 1, 2.0, 0x133C6, 0x3C).0), vec![("set", None)]);
            assert!(p.set_authority("death", 0x13489, 1, 3.0, 0x133C6, 0x3C).0.is_empty());
        }
        assert_eq!(DeathPath::of('p'), DeathPath::ByPlayer);
    }

    #[test]
    fn live_facts_feed_the_pilots() {
        let mut p = Pipe::open(None, 7);
        assert_eq!(p.live_facts(), "{\"seq\":0,\"enable\":{},\"open\":{}}\n");
        p.set_authority("enable", 0xD74C0, 1, 1.0, 0x133C6, 0x3C);
        p.set_authority("enable", 0xAA7C8, 0, 1.0, 0x133C6, 0x3C);
        p.set_authority("door", 0x2AD21, 1, 1.0, 0x133C6, 0x3C);
        let s = p.live_facts();
        assert!(s.contains("\"enable\":{\"000AA7C8\":0,\"000D74C0\":1}"), "{s}");
        assert!(s.contains("\"open\":{\"0002AD21\":1}"), "{s}");
        let dir = std::env::temp_dir().join(format!("sk-statepipe-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!p.write_live(None));
        assert!(p.write_live(Some(&dir)));
        assert_eq!(std::fs::read_to_string(dir.join("world-facts.json")).unwrap(), s);
        assert!(!p.write_live(Some(&dir)), "unchanged ledger: no rewrite");
        p.set_authority("enable", 0xD74C0, 0, 2.0, 0x133C6, 0x3C);
        assert!(p.write_live(Some(&dir)));
        assert!(std::fs::read_to_string(dir.join("world-facts.json")).unwrap().contains("\"000D74C0\":0"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_the_wire_and_refuses_junk() {
        let c = parse_change("door 000E3A79 1 n 0001A66B 0000003C 000133C6 42").unwrap();
        assert_eq!((c.cls.as_str(), c.subject, c.value, c.cause, c.oseq, c.scope), ("door", 0xE3A79, 1, 'n', 42, 0));
        assert_eq!(parse_change("door 000E3A79 1 n 0001A66B 0000003C 000133C6 42 80000002").unwrap().scope, 0x8000_0002);
        assert!(parse_change("door 00000000 1 n 0 0 0 1").is_none());
        assert!(parse_change("dor 1 1 n 0 0 0 1").is_none());
        assert!(parse_change("door 1 1 x 0 0 0 1").is_none());
        assert!(parse_change("door 1 1 n").is_none());
    }

    #[test]
    fn a_change_is_ordered_ledgered_and_told_to_everyone() {
        let mut p = Pipe::open(None, 7);
        let (o, _) = p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        assert_eq!(o[0].payload, "door 00000D00 1 p 0001A66B 2 1 1 00000007");
        assert_eq!(p.get(0, "door", 0xD00).unwrap().value, 1);
    }

    // ---- traps (Merge::Spring, docs/design/traps.md) ----
    const LINKER: u32 = 0x000D_D819;

    #[test]
    fn a_trap_springs_once_on_the_first_report_and_every_game_is_told() {
        let mut p = Pipe::open(None, 7);
        let (o, l) = p.on_change(2, &chg("trap", LINKER, 1, 'p', 1), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert_eq!(o[0].payload, "trap 000DD819 1 p 0001A66B 2 1 1 00000007");
        // the same springing told again by the same game (a resend) or by another game later: a duplicate, never a second springing
        let (o, l) = p.on_change(2, &chg("trap", LINKER, 1, 'p', 1), 1.2, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "{l}");
        let (o, l) = p.on_change(3, &chg("trap", LINKER, 1, 'p', 4), 3.0, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
        assert!(o[0].payload.ends_with(" 4 dup"), "{}", o[0].payload);
        assert_eq!((p.stats.springs, p.get(0, "trap", LINKER).unwrap().value, p.seq()), (1, 1, 1));
    }

    #[test]
    fn two_games_on_two_triggers_of_one_trap_at_once_are_one_springing() {
        let mut p = Pipe::open(None, 7);
        p.on_change(2, &chg("trap", LINKER, 1, 'p', 1), 10.0, Ctx::default());
        // the other game's mirror already held springing 1 when its player stepped on the second plate: it names 2, inside the race window
        let (o, l) = p.on_change(3, &chg("trap", LINKER, 2, 'p', 1), 10.3, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
        assert!(o[0].payload.ends_with(" race"), "{}", o[0].payload);
        assert_eq!((p.stats.springs, p.stats.spring_races, p.get(0, "trap", LINKER).unwrap().value), (1, 1, 1));
        // past the window it is a springing of its own (the trap re-armed and was stepped on again)
        let (o, l) = p.on_change(3, &chg("trap", LINKER, 2, 'p', 2), 12.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert_eq!(p.get(0, "trap", LINKER).unwrap().value, 2);
    }

    #[test]
    fn a_re_arming_trap_springs_once_per_step_as_the_game_does_and_every_game_hears_each_once() {
        // The game's rule (docs/design/traps.md "Re-arming"): a pressure plate goes Inactive when nothing is on it and fires again on the next
        // step (PressurePlate.pex OnTriggerLeave -> GotoState Inactive), and a swinging wall whose `fireOnlyOnce` is false (wall 0008B4CB's:
        // its reference sets only `rotation`) re-arms after each swing (TrapSwingingWall.pex). batch-1119-1500 trap-sprung-same: the host
        // stepped on plate 0008B4CC at 31.7 s, the wall's push-back carried it 330 off, it walked back on at 78.1 s: two true springings
        // (`sprang 0008B4CB #2` in every game), not a duplicate. trap-sprung-race: Bjorn stepped on the other plate 10 s after the host: a
        // springing of its own, outside SPRING_RACE.
        let mut p = Pipe::open(None, 7);
        let (o, _) = p.on_change(1, &chg("trap", LINKER, 1, 'p', 1), 31.7, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        // the other two games' word on springing 1 (a resend, a mirror that saw it): no second springing
        for g in [2, 3] {
            let (o, l) = p.on_change(g, &chg("trap", LINKER, 1, 'p', 1), 32.0, Ctx::default());
            assert_eq!(names(&o), vec![("deny", Some(g)), ("set", Some(g))], "{l}");
        }
        // the host's own step back on 46 s later: springing 2, told to every game once
        let (o, l) = p.on_change(1, &chg("trap", LINKER, 2, 'p', 2), 78.1, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert!(o[0].payload.starts_with("trap 000DD819 2 p "), "{}", o[0].payload);
        // its resend: a duplicate
        let (o, _) = p.on_change(1, &chg("trap", LINKER, 2, 'p', 2), 78.3, Ctx::default());
        assert_eq!(o[0].name, "deny");
        // Bjorn on the other plate 10 s on: springing 3
        let (o, _) = p.on_change(2, &chg("trap", LINKER, 3, 'p', 2), 88.1, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        assert_eq!((p.stats.springs, p.stats.spring_races, p.get(0, "trap", LINKER).unwrap().value), (3, 0, 3));
    }

    #[test]
    fn a_trap_game_naming_a_count_ahead_of_the_ledger_springs_it_exactly_once() {
        // (a game whose mirror missed a set, or counted its own unanswered reports, names a later count: still one springing, n + 1)
        let mut p = Pipe::open(None, 7);
        let (o, _) = p.on_change(2, &chg("trap", LINKER, 5, 'p', 1), 1.0, Ctx::default());
        assert_eq!(o[0].payload, "trap 000DD819 1 p 0001A66B 2 1 1 00000007");
        // the same game's own second springing (its player stepped off and the plate fired again): its own, no race fold
        let (o, l) = p.on_change(2, &chg("trap", LINKER, 2, 'p', 2), 1.1, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert_eq!(p.get(0, "trap", LINKER).unwrap().value, 2);
    }

    #[test]
    fn a_causer_less_springing_seen_by_every_game_is_one_springing_and_no_split() {
        // a trigger set off by no actor (a thrown object, a timer: cause `s`) is reported by every game that saw it; its count dedups them,
        // not a witness window (a second springing 1 s later is not a SPLIT of the first)
        let mut p = Pipe::open(None, 7);
        let (o, _) = p.on_change(1, &chg("trap", LINKER, 1, 's', 1), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        for g in [2, 3] {
            let (o, l) = p.on_change(g, &chg("trap", LINKER, 1, 's', 1), 1.05, Ctx::default());
            assert_eq!(o[0].name, "deny", "{l}");
        }
        let (o, l) = p.on_change(1, &chg("trap", LINKER, 2, 's', 2), 2.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert_eq!((p.stats.splits, p.stats.springs), (0, 2));
    }

    // ---- (mq-run round 276) a discovered map marker: class `mark`, only grows, a player's own discovery near it ----
    #[test]
    fn r276_a_map_marker_discovery_is_one_party_fact_and_never_lost() {
        const MK: u32 = 0x000E_C195; // Riften Military Camp's marker (batch-1203-0647 leg 08)
        let mut p = Pipe::open(None, 1);
        p.once = false; // (r918) this test makes one claim again under each rule in turn: the answered-once gate is not its subject
        let (o, l) = p.on_change(1, &chg("mark", MK, 1, 'p', 1), 1.0, Ctx::default());
        assert_eq!(o[0].name, "deny", "off by default (no party travel): {l}");
        p.marks = true;
        let far = Ctx { mark_refuse: Some("the reporter's player is not near it"), ..Ctx::default() };
        let (o, l) = p.on_change(1, &chg("mark", MK, 1, 'p', 1), 1.0, far);
        assert!(o[0].name == "deny" && l.contains("not near"), "{l}");
        for cause in ['s', 'n', 'a'] {
            let (o, _) = p.on_change(1, &chg("mark", MK, 1, cause, 2), 1.0, Ctx::default());
            assert_eq!(o[0].name, "deny", "cause {cause}");
        }
        // two games discover it in one tick: exactly one fact, every game told it once
        let (o, _) = p.on_change(1, &chg("mark", MK, 1, 'p', 3), 2.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        let (o, _) = p.on_change(2, &chg("mark", MK, 1, 'p', 1), 2.0, Ctx::default());
        assert_eq!(o[0].name, "deny");
        // never lost: no game, script or reset takes it off
        for cause in ['p', 's', 'r'] {
            let (o, _) = p.on_change(3, &chg("mark", MK, 0, cause, 1), 3.0, Ctx::default());
            assert_eq!(o[0].name, "deny", "cause {cause}");
        }
        assert_eq!(p.fact("mark", MK).map(|f| f.0), Some(1));
        // the server's own (the seed, AddToMap(true)) for another marker
        let (o, _) = p.set_authority("mark", 0x162CE, 1, 4.0, 0, 0x3C);
        assert_eq!(names(&o), vec![("set", None)]);
        assert_eq!(class_index("mark"), Some(18), "state class 18 (StatePipe.h kMark)");
    }

    /// (mq-run round 287) run.py travel case 8's first run: Bob (the lossy link) was "told 3 times". The server makes one fact; a
    /// game whose own report (and its resend) comes after it is answered `deny .. dup` with the ledger's `set` again, the SAME fact
    /// (same sequence number). A game is told one fact per distinct sequence number, however many times it hears it.
    #[test]
    fn r287_a_late_duplicate_discovery_is_answered_with_the_same_fact_not_a_new_one() {
        const MK: u32 = 0xE5;
        let mut p = Pipe::open(None, 1);
        p.marks = true;
        let seq = |o: &[Out]| o.iter().filter(|x| x.name == "set").map(|x| x.payload.split(' ').nth(7).unwrap().to_string()).collect::<Vec<_>>();
        let (o, _) = p.on_change(1, &chg("mark", MK, 1, 'p', 1), 3.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "Ann's: the fact, to every game");
        let first = seq(&o);
        for at in [3.05, 3.1] {
            // Bob's report and its resend (the same oseq), after Ann's fact
            let (o, l) = p.on_change(2, &chg("mark", MK, 1, 'p', 1), at, Ctx::default());
            // (r918, SK_REFUSAL_ANSWERED_ONCE) the fact beside the first verdict; the resend's verdict alone (Bob holds the fact)
            assert_eq!(names(&o), if at < 3.1 { vec![("deny", Some(2)), ("set", Some(2))] } else { vec![("deny", Some(2))] }, "{l}");
            assert!(o[0].payload.ends_with(" dup"), "{:?}", o[0].payload);
            assert!(seq(&o).is_empty() || seq(&o) == first, "the ledger's one fact again, not a new one");
        }
        assert_eq!(p.seq(), first[0].parse::<u64>().unwrap(), "one fact in the ledger");
    }

    // ---- (mq-run round 292) a party member used an activator whose script acts only for the local player: class `use` ----
    const CHAIN: u32 = 0x0005_11A4; // Karthspire's plate-puzzle chain (dunKarthspirePlatePuzzleLeverSCRIPT)
    const KARTH: u32 = 0x0003_5699; // its space: the Karthspire worldspace (world.txt R 000511A4 in exterior cell 000356AB)
    const CHAIN_AT: [f32; 3] = [131886.0, -3476.0, 2698.9];

    #[test]
    fn r292_use_check_needs_the_table_the_world_data_and_the_player_near_it() {
        let placed = Some(Some((KARTH, CHAIN_AT)));
        let near = Some((KARTH, [131886.0 + 300.0, -3476.0, 2698.9]));
        assert!(use_table(CHAIN), "tools/linux/use_facts.json holds the chain");
        assert_eq!(use_check(CHAIN, placed, near, KARTH), None);
        assert_eq!(use_check(CHAIN, placed, near, 0), None, "a report naming no space");
        assert!(use_check(0x0001_BA5B, Some(Some((KARTH, CHAIN_AT))), near, KARTH).unwrap().contains("use table"), "not in the table");
        assert!(use_check(CHAIN, None, near, KARTH).unwrap().contains("no world data"));
        assert!(use_check(CHAIN, Some(None), near, KARTH).unwrap().contains("not a placed"));
        assert!(use_check(CHAIN, placed, near, 0x3C).unwrap().contains("another space than"));
        assert!(use_check(CHAIN, placed, None, KARTH).unwrap().contains("nowhere"));
        assert!(use_check(CHAIN, placed, Some((0, CHAIN_AT)), KARTH).unwrap().contains("nowhere"), "space unknown: refused, not skipped");
        assert!(use_check(CHAIN, placed, Some((0x3C, CHAIN_AT)), KARTH).unwrap().contains("in another space"));
        let far = Some((KARTH, [131886.0 + USE_NEAR + 1.0, -3476.0, 2698.9]));
        assert!(use_check(CHAIN, placed, far, KARTH).unwrap().contains("not near"));
    }

    #[test]
    fn r292_a_use_is_one_party_fact_made_once_by_a_players_pull_and_never_undone() {
        let mut p = Pipe::open(None, 1);
        p.once = false; // (r918) this test makes one claim again under each rule in turn: the answered-once gate is not its subject
        let (o, l) = p.on_change(1, &chg("use", CHAIN, 1, 'p', 1), 1.0, Ctx::default());
        assert!(o[0].name == "deny" && l.contains("SK_USE_FACTS"), "off (the Pipe's default; main.rs turns it on): {l}");
        assert!(p.fact("use", CHAIN).is_none());
        p.uses = true;
        let refused = Ctx { use_refuse: Some("the reporter's player is not near it"), ..Ctx::default() };
        let (o, l) = p.on_change(1, &chg("use", CHAIN, 1, 'p', 1), 1.0, refused);
        assert!(o[0].name == "deny" && l.contains("not near"), "{l}");
        for cause in ['s', 'r', 'n', 'a'] {
            let (o, l) = p.on_change(1, &chg("use", CHAIN, 1, cause, 2), 1.0, Ctx::default());
            assert_eq!(o[0].name, "deny", "cause {cause}: only a player's own use: {l}");
        }
        assert!(p.fact("use", CHAIN).is_none(), "nothing ledgered from a refused report");
        // two players pull it in one tick: exactly one fact; the second (and a resend) is answered with the same fact
        let seq = |o: &[Out]| o.iter().filter(|x| x.name == "set").map(|x| x.payload.split(' ').nth(7).unwrap().to_string()).collect::<Vec<_>>();
        let (o, _) = p.on_change(1, &chg("use", CHAIN, 1, 'p', 3), 2.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "the fact, to every game");
        let first = seq(&o);
        for (from, oseq) in [(2u16, 1u32), (2, 1), (1, 3)] {
            let (o, l) = p.on_change(from, &chg("use", CHAIN, 1, 'p', oseq), 2.0, Ctx::default());
            assert_eq!(names(&o), vec![("deny", Some(from)), ("set", Some(from))], "{l}");
            assert_eq!(seq(&o), first, "the same fact again, not a new one");
        }
        assert_eq!(p.seq(), first[0].parse::<u64>().unwrap(), "one fact in the ledger");
        // never undone: a 0 from anyone, any cause
        for cause in ['p', 's', 'r', 'n'] {
            let (o, _) = p.on_change(3, &chg("use", CHAIN, 0, cause, 4), 3.0, Ctx::default());
            assert_eq!(o[0].name, "deny", "cause {cause}");
        }
        assert_eq!(p.fact("use", CHAIN).map(|f| f.0), Some(1));
        assert_eq!(class_index("use"), Some(19), "state class 19 (StatePipe.h kUse)");
        assert!(!AUTHORITY_ONLY.contains(&"use"), "a player's own use makes it");
    }

    #[test]
    fn r292_a_use_is_replayed_to_a_late_joiner_and_kept_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("sk-statepipe-use-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("state.txt");
        let _ = std::fs::remove_file(&path);
        {
            let mut p = Pipe::open(Some(path.clone()), 1);
            p.uses = true;
            let (o, _) = p.on_change(1, &chg("use", CHAIN, 1, 'p', 1), 1.0, Ctx::default());
            assert_eq!(names(&o), vec![("set", None)]);
            let r = p.replay();
            assert_eq!(r.iter().filter(|x| x.name == "set" && x.payload.starts_with("use 000511A4 1 p ")).count(), 1, "a late joiner is told it once: {r:?}");
        }
        let mut p = Pipe::open(Some(path.clone()), 2);
        p.uses = true;
        let r = p.replay();
        assert_eq!(r.iter().filter(|x| x.name == "set" && x.payload.starts_with("use 000511A4 1 p ")).count(), 1, "kept across a restart: {r:?}");
        let (o, _) = p.on_change(2, &chg("use", CHAIN, 0, 'p', 1), 1.0, Ctx::default());
        assert_eq!(o[0].name, "deny", "never reverts after a restart either");
        let (o, _) = p.on_change(3, &chg("use", CHAIN, 1, 'p', 1), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "a pull after the restart is the same fact");
        // off after a restart: still replayed (the fact stands), a new report denied
        let mut q = Pipe::open(Some(path.clone()), 3);
        assert!(q.replay().iter().any(|x| x.payload.starts_with("use 000511A4 1 ")));
        let (o, l) = q.on_change(1, &chg("use", 0x0005_11A5, 1, 'p', 1), 1.0, Ctx::default());
        assert!(o[0].name == "deny" && l.contains("off"), "{l}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- (mq-run round 247) a destructible's stage: class `dest`, Merge::Forward ----
    const WEB: u32 = 0xAA83F; // Bleak Falls Barrow's spider-room web (FXspiderWebKitDestructible)

    #[test]
    fn r247_a_blow_takes_the_web_forward_once_and_every_game_is_told() {
        let mut p = Pipe::open(None, 1);
        let (o, l) = p.on_change(1, &chg("dest", WEB, 1, 'p', 1), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert!(o[0].payload.starts_with("dest 000AA83F 1 p "), "{}", o[0].payload);
        // a resend of the same stage, and a stale report of an earlier one: duplicates, the sender told the ledger's stage
        let (o, l) = p.on_change(1, &chg("dest", WEB, 1, 'p', 1), 1.1, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(1)), ("set", Some(1))], "{l}");
        let (o, _) = p.on_change(2, &chg("dest", WEB, 0, 'p', 1), 1.2, Ctx::default());
        assert_eq!(o[0].name, "deny", "never backwards");
        // a heavy blow that skips a stage: taken as named; then nothing lower
        let (o, _) = p.on_change(2, &chg("dest", WEB, 3, 'p', 2), 2.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        let (o, _) = p.on_change(3, &chg("dest", WEB, 2, 'p', 1), 2.1, Ctx::default());
        assert_eq!(o[0].name, "deny");
        assert_eq!(p.get(0, "dest", WEB).unwrap().value, 3);
        assert_eq!((p.stats.dest_advances, p.stats.duplicates), (2, 3));
    }

    #[test]
    fn r247_three_games_striking_at_once_are_one_stage_sequence() {
        // every order of the three games' reports of the same blow-stage: one `set` per stage, one winner, the same sequence everywhere
        for order in [[1u16, 2, 3], [1, 3, 2], [2, 1, 3], [2, 3, 1], [3, 1, 2], [3, 2, 1]] {
            let mut p = Pipe::open(None, 1);
            let mut sets = Vec::new();
            for (i, g) in order.iter().enumerate() {
                let (o, _) = p.on_change(*g, &chg("dest", WEB, 1, 'p', 1), 5.0 + i as f64 * 0.01, Ctx::default());
                sets.extend(o.into_iter().filter(|x| x.name == "set" && x.to.is_none()).map(|x| x.payload));
            }
            assert_eq!(sets.len(), 1, "{order:?}: {sets:?}");
            assert_eq!(p.get(0, "dest", WEB).unwrap().by, order[0], "the first report wins");
            assert_eq!(p.stats.dest_advances, 1);
        }
    }

    #[test]
    fn r247_a_dest_report_is_validated_and_the_switch_turns_it_off() {
        let mut p = Pipe::open(None, 1);
        // main.rs's check refuses (not placed / far / another space): denied, nothing ledgered
        let far = Ctx { dest_refuse: Some("the reporter's player is not near it"), ..Ctx::default() };
        let (o, l) = p.on_change(1, &chg("dest", WEB, 1, 'p', 1), 1.0, far);
        assert_eq!(names(&o), vec![("deny", Some(1))], "{l}");
        assert!(l.contains("not near"), "{l}");
        // a script's, a reset's or an authority's word is no blow
        for cause in ['s', 'r', 'a'] {
            let (o, _) = p.on_change(1, &chg("dest", WEB, 1, cause, 2), 1.0, Ctx::default());
            assert_eq!(o[0].name, "deny", "{cause}");
        }
        assert!(p.get(0, "dest", WEB).is_none());
        assert_eq!(p.stats.dest_refused, 3, "the reset and authority words are refused (the authority one by attribution)");
        // off (SK_DEST_FACTS=0): every report denied
        let mut q = Pipe::open(None, 1);
        q.dest = false;
        let (o, l) = q.on_change(1, &chg("dest", WEB, 1, 'p', 1), 1.0, Ctx::default());
        assert_eq!(o[0].name, "deny", "{l}");
        assert!(q.get(0, "dest", WEB).is_none());
    }

    #[test]
    fn r247_dest_check_reads_the_reference_and_the_reporters_place() {
        let web = Some(Some((0x1F87Cu32, [2302.0f32, -2775.0, -1777.0])));
        assert_eq!(dest_check(web, Some((0x1F87C, [2400.0, -2700.0, -1792.0])), 0x1F87C), None, "beside it");
        assert!(dest_check(web, Some((0x1F87C, [2302.0 + DEST_NEAR + 10.0, -2775.0, -1777.0])), 0x1F87C).is_some(), "too far");
        assert!(dest_check(web, Some((0x3C, [2302.0, -2775.0, -1777.0])), 0x1F87C).is_some(), "another space");
        assert!(dest_check(web, Some((0x1F87C, [0.0; 3])), 0x3C).is_some(), "the report names another space");
        assert!(dest_check(Some(None), Some((0x1F87C, [0.0; 3])), 0x1F87C).is_some(), "not placed");
        assert!(dest_check(web, None, 0x1F87C).is_some(), "no player");
        assert_eq!(dest_check(None, None, 0), None, "no world model on this server: unchecked");
        assert_eq!(dest_check(web, Some((0, [9e6, 0.0, 0.0])), 0), None, "the player's place unknown yet: not refused");
    }

    #[test]
    fn r247_a_webs_stage_is_replayed_to_a_joiner_and_kept_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("sk-statepipe-dest-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        let _ = std::fs::remove_file(&f);
        {
            let mut p = Pipe::open(Some(f.clone()), 7);
            p.on_change(2, &chg("dest", WEB, 1, 'p', 1), 1.0, Ctx::default());
            p.on_change(3, &chg("dest", WEB, 2, 'p', 1), 2.0, Ctx::default());
            let r = p.replay();
            assert!(r.iter().any(|o| o.name == "set" && o.payload.starts_with("dest 000AA83F 2 p ")), "{r:?}");
        }
        let mut p = Pipe::open(Some(f.clone()), 8);
        let r = p.replay();
        assert!(r.iter().any(|o| o.payload.starts_with("dest 000AA83F 2 p ")), "{r:?}");
        let (o, _) = p.on_change(1, &chg("dest", WEB, 2, 'p', 1), 1.0, Ctx::default());
        assert_eq!(o[0].name, "deny", "a game that saw stage 2 before the restart: no new advance");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (mq-run round 284; round 270 owed it) the decapitation is the server's fact: told to every game, replayed to a late joiner (the
    /// join replay) and after a restart (the campaign's state.txt); a game's report of it, either way, is denied (AUTHORITY_ONLY), so no
    /// game's word puts the head back or takes another's off; a second decapitation is a duplicate (nothing new is told).
    #[test]
    fn r284_the_head_fact_is_the_servers_replayed_to_a_late_joiner_and_kept_across_a_restart() {
        const PRISONER: u32 = 0x0006_54ED;
        let dir = std::env::temp_dir().join(format!("sk-statepipe-head-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        let _ = std::fs::remove_file(&f);
        {
            let mut p = Pipe::open(Some(f.clone()), 7);
            let (o, _) = p.on_change(2, &chg("head", PRISONER, 1, 'p', 1), 1.0, Ctx::default());
            assert_eq!(o.first().map(|x| x.name), Some("deny"), "a game's report of a head off is not the server's: {o:?}");
            assert!(o[0].payload.contains("server"), "{o:?}");
            assert!(!p.replay().iter().any(|x| x.payload.starts_with("head ")), "nothing ledgered from a game's word");
            let (o, line) = p.set_authority("head", PRISONER, 1, 2.0, 0x0000_3C, 0x0000_3C);
            assert_eq!(names(&o), vec![("set", None)], "the server's decapitation: told to every game");
            assert!(o[0].payload.starts_with("head 000654ED 1 a "), "{o:?} {line}");
            let (again, _) = p.set_authority("head", PRISONER, 1, 3.0, 0x0000_3C, 0x0000_3C);
            assert!(again.is_empty(), "a second decapitation of the same actor tells nothing new");
            let r = p.replay();
            assert!(r.iter().any(|x| x.name == "set" && x.payload.starts_with("head 000654ED 1 a ")), "the late joiner's replay: {r:?}");
            let (o, _) = p.on_change(3, &chg("head", PRISONER, 0, 'p', 2), 4.0, Ctx::default());
            assert_eq!(o.first().map(|x| x.name), Some("deny"), "a game's engine showing the head back on is denied: {o:?}");
            assert_eq!(p.fact("head", PRISONER).map(|(v, _)| v), Some(1), "never reverts");
        }
        let mut p = Pipe::open(Some(f.clone()), 8);
        let r = p.replay();
        assert!(r.iter().any(|x| x.name == "set" && x.payload.starts_with("head 000654ED 1 a ")), "kept across a restart: {r:?}");
        let (o, _) = p.on_change(1, &chg("head", PRISONER, 0, 'p', 1), 1.0, Ctx::default());
        assert_eq!(o.first().map(|x| x.name), Some("deny"), "after the restart too: {o:?}");
        assert_eq!(p.fact("head", PRISONER).map(|(v, _)| v), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trap_springing_is_replayed_to_a_joiner_with_its_count_and_kept_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("sk-statepipe-trap-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        let _ = std::fs::remove_file(&f);
        {
            let mut p = Pipe::open(Some(f.clone()), 7);
            p.on_change(2, &chg("trap", LINKER, 1, 'p', 1), 1.0, Ctx::default());
            p.on_change(2, &chg("trap", LINKER, 2, 'p', 2), 5.0, Ctx::default());
            let r = p.replay();
            assert_eq!(r.iter().filter(|o| o.name == "set").count(), 1);
            assert!(r[0].payload.starts_with("trap 000DD819 2 p "), "{}", r[0].payload);
        }
        let mut p = Pipe::open(Some(f.clone()), 8);
        let r = p.replay();
        assert!(r.iter().any(|o| o.payload.starts_with("trap 000DD819 2 p ")), "{r:?}");
        // a report of springing 2 after the restart (a game that saw it before) is no new springing; 3 is
        let (o, _) = p.on_change(3, &chg("trap", LINKER, 2, 'p', 1), 1.0, Ctx::default());
        assert_eq!(o[0].name, "deny");
        let (o, _) = p.on_change(3, &chg("trap", LINKER, 3, 'p', 2), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trap_springing_by_an_npc_is_only_its_owners_to_tell_and_off_denies_all() {
        let mut p = Pipe::open(None, 7);
        let ctx = Ctx { causer_owner: Some(2), ..Ctx::default() };
        let (o, l) = p.on_change(3, &chg("trap", LINKER, 1, 'n', 1), 1.0, ctx);
        assert_eq!(o[0].name, "deny", "{l}");
        let (o, _) = p.on_change(2, &chg("trap", LINKER, 1, 'n', 1), 1.0, ctx);
        assert_eq!(names(&o), vec![("set", None)]);
        let mut q = Pipe::open(None, 7);
        q.traps = false;
        let (o, l) = q.on_change(2, &chg("trap", LINKER, 1, 'p', 1), 1.0, Ctx::default());
        assert!(o[0].payload.ends_with(" off"), "{l}");
        assert_eq!(q.stats.springs, 0);
    }

    #[test]
    fn duplicates_from_a_race_are_one_change() {
        let mut p = Pipe::open(None, 7);
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        let (o, l) = p.on_change(3, &chg("door", 0xD00, 1, 'p', 9), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
        assert!(o[0].payload.ends_with(" 9 dup"));
        assert_eq!(p.stats.accepted, 1);
        assert_eq!(p.stats.duplicates, 1);
    }

    #[test]
    fn opposite_values_at_once_end_with_the_later_everywhere() {
        let mut p = Pipe::open(None, 7);
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        let (o, _) = p.on_change(3, &chg("door", 0xD00, 0, 'p', 1), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        assert_eq!(p.get(0, "door", 0xD00).unwrap().value, 0);
        assert_eq!(p.get(0, "door", 0xD00).unwrap().sseq, 2);
    }

    /// (r964, row 16) A game's word that an NPC opened, shut, locked, unlocked or enabled something is refused and the game put back to the
    /// server's value, whoever is said to run the NPC; the server's own NPC's door is the fact, and a player's use stays the player's.
    #[test]
    fn r964_no_game_says_what_an_npc_did_to_a_door() {
        for (k, cls) in WORLD_CLASSES.iter().enumerate() {
            let f = 0xD00 + k as u32;
            for owner in [None, Some(2)] {
                let ctx = Ctx { causer_owner: owner, placed: Some(0), ..Ctx::default() };
                // (r1119, SK_SEED_TOLD=0: the placed state, a fact from now on, was told to the claimant alone)
                let mut alone = Pipe::open(None, 7);
                alone.seed_told = false;
                let (o, l) = alone.on_change(2, &chg(cls, f, 1, 'n', 1), 1.0, ctx);
                assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "{cls}: {l}");
                assert_eq!(alone.fact(cls, f).map(|x| x.0), Some(0), "{cls}: the data's placed state stands");
                let mut p = Pipe::open(None, 7);
                p.seed_told = true;
                let (o, l) = p.on_change(2, &chg(cls, f, 1, 'n', 1), 1.0, ctx);
                assert_eq!(names(&o), vec![("deny", Some(2)), ("set", None)], "{cls}: {l}");
                let (o, l) = p.on_change(3, &chg(cls, f, 1, 'n', 1), 1.5, ctx);
                assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{cls}, a fact that stands: its claimant alone: {l}");
                assert_eq!(p.fact(cls, f).map(|x| x.0), Some(0), "{cls}: the data's placed state stands");
                let mut old = Pipe::open(None, 7);
                old.world_strict = false;
                old.on_change(2, &chg(cls, f, 1, 'n', 1), 1.0, ctx);
                assert_eq!(old.fact(cls, f).map(|x| x.0), Some(0), "{cls}: (r984) nor with SK_WORLD_STRICT=0");
            }
        }
        let mut p = Pipe::open(None, 7);
        p.set_by_server_npc("door", 0xD00, 1, 0, 1.0, 0, 0);
        assert_eq!(p.fact("door", 0xD00).map(|x| x.0), Some(1), "the server's own NPC");
        p.on_change(2, &chg("door", 0xD00, 0, 'n', 1), 40.0, Ctx::default());
        assert_eq!(p.fact("door", 0xD00).map(|x| x.0), Some(1), "a game's NPC shuts nothing");
        p.on_change(2, &chg("door", 0xD00, 0, 'p', 2), 41.0, Ctx::default());
        assert_eq!(p.fact("door", 0xD00).map(|x| x.0), Some(0), "a player shuts it at once");
        // the old relay, both spellings
        for w in ["00000D01 1 n", "00000D01 1 0 n"] {
            let mut s = crate::world::Shared::default();
            let b = crate::coop::encode_ns(crate::world::NS, "SetOpen", w);
            assert!(p.unprompted_set_open(&mut s, &b, Some(0)).is_some(), "{w}: refused");
        }
    }

    /// (r970, N4) What an NPC holds is the server's, whoever is said to run it: a game's engine, script or reset arming it is refused and that
    /// game told the server's own (the ledger's fact, else the loadout's); a claim of just that is no quarrel; a player's act stands.
    #[test]
    fn r970_no_game_arms_an_npc() {
        const SWORD: i32 = 0x12EB7;
        const DAGGER: i32 = 0x1397E;
        for cause in ['n', 's', 'r'] {
            for owner in [None, Some(2)] {
                let ctx = Ctx { subject_owner: owner, causer_owner: owner, placed: Some(SWORD), ..Ctx::default() };
                let mut p = Pipe::open(None, 7);
                let (o, l) = p.on_change(2, &chg("equip", 0xA1, DAGGER, cause, 1), 1.0, ctx);
                assert!(names(&o).contains(&("deny", Some(2))) && o.iter().any(|x| x.name == "set" && x.to.is_none_or(|t| t == 2)), "{cause}: {l} {o:?}");
                assert_eq!(p.fact("equip", 0xA1).map(|x| x.0), Some(SWORD), "{cause}: the server's loadout stands");
                p.on_change(3, &chg("equip", 0xA1, 0, cause, 1), 2.0, ctx);
                assert_eq!(p.fact("equip", 0xA1).map(|x| x.0), Some(SWORD), "{cause}: nor does another game empty its hand");
                let mut old = Pipe::open(None, 7);
                old.equip_refused = false;
                old.on_change(2, &chg("equip", 0xA1, DAGGER, cause, 1), 1.0, ctx);
                assert_eq!(old.fact("equip", 0xA1).map(|x| x.0), Some(DAGGER), "{cause}: off, the first game's word was the fact");
            }
        }
        let ctx = Ctx { placed: Some(SWORD), ..Ctx::default() };
        let mut p = Pipe::open(None, 7);
        let (o, _) = p.on_change(2, &chg("equip", 0xA1, SWORD, 'n', 1), 1.0, ctx);
        assert!(!names(&o).iter().any(|n| n.0 == "deny"), "the server's own value from a game is no quarrel: {o:?}");
        p.on_change(2, &chg("equip", 0xA1, 0, 'p', 2), 2.0, ctx);
        assert_eq!(p.fact("equip", 0xA1).map(|x| x.0), Some(0), "a player's disarm stands");
    }

    #[test]
    fn a_games_word_on_an_npc_undoes_no_players_act_ever() {
        // (r984; until then "within the hold", the rank rule with SK_NPC_WORLD_REFUSED=0)
        let mut p = Pipe::open(None, 7);
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        let ctx = Ctx { causer_owner: Some(3), ..Ctx::default() };
        for (n, t) in [(1, 10.0), (2, 22.0), (3, 2000.0)] {
            let (o, l) = p.on_change(3, &chg("door", 0xD00, 0, 'n', n), t, ctx);
            assert_eq!(names(&o)[0], ("deny", Some(3)), "{l}");
            // (r918: the same claim again soon is denied without the value beside it)
            assert_eq!(names(&o).contains(&("set", Some(3))), n != 2, "{l}");
            assert_eq!(p.fact("door", 0xD00).map(|x| x.0), Some(1), "the player's open stands: {l}");
        }
        let (o, _) = p.on_change(3, &chg("door", 0xD00, 0, 'p', 4), 2001.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "a player shuts it");
    }

    #[test]
    fn a_gym_door_pre_state_overrides_the_campaigns_standing_open_and_a_player_opens_it_at_once() {
        // round 268, door-open (batch-1202-0351 PRE-SATISFIED): the pristine campaign's ledger had the inn door open (a player's, standing);
        // a game's console SetOpen lost to it. The gym's `door <ref> 0` (gymfixture.rs) seeds the closed door as the server's standing fact,
        // told to every game, and the bot's open a moment later is taken at once (not held off by the authority's rank)
        let mut p = Pipe::open(None, 7);
        p.on_change(2, &chg("door", 0xE3A79, 1, 'p', 1), 1.0, Ctx::default());
        let (o, l) = p.seed_authority("door", 0xE3A79, 0, 2.0, 0x133C6, 0x133C6);
        assert_eq!(names(&o), vec![("set", None)], "the closed door is told to every game: {l}");
        assert_eq!(p.get(0, "door", 0xE3A79).unwrap().value, 0);
        let (o, l) = p.on_change(3, &chg("door", 0xE3A79, 1, 'p', 1), 3.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "a player opens the seeded door at once: {l}");
        assert_eq!(p.get(0, "door", 0xE3A79).unwrap().value, 1);
        // the lock the same way
        let (o, _) = p.seed_authority("lock", 0xE3A79, 0, 4.0, 0x133C6, 0x133C6);
        assert_eq!(names(&o), vec![("set", None)]);
        assert_eq!(p.get(0, "lock", 0xE3A79).unwrap().value, 0);
    }

    #[test]
    fn a_standing_fact_holds_nothing_off_but_a_change_of_this_run_does() {
        // batch-1118-0048 sc-act2-script-*: the campaign's done MQ101 stage seeds Helgen Keep's gate open (cause `a`) at the server's start;
        // the scene's script shut it 16.5 s later and was held for 20 s, every game showing its own value
        let mut p = Pipe::open(None, 7);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        p.seed_authority("act2", 0xF823B, 1, 0.5, 0x5DE24, 0x5DE24);
        let (o, l) = p.on_change(3, &chg("act2", 0xF823B, 0, 's', 1), 17.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "a script shuts the seeded gate at once: {l}");
        assert_eq!(p.get(0, "act2", 0xF823B).unwrap().value, 0);
        // the authority's change made in this run still outranks a script within its hold
        p.set_authority("act2", 0xF823B, 1, 30.0, 0x5DE24, 0x5DE24);
        let (o, l) = p.on_change(3, &chg("act2", 0xF823B, 0, 's', 2), 35.0, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
        assert!(l.contains("outranks"));
        // a fact restored from the campaign's file is standing too (its `at` is the last run's clock)
        let dir = std::env::temp_dir().join(format!("sk-standing-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        {
            let mut q = Pipe::open(Some(f.clone()), 1);
            q.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
            q.set_authority("act2", 0xF823B, 1, 900.0, 0x5DE24, 0x5DE24);
        }
        let mut q = Pipe::open(Some(f), 2);
        q.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        let (o, l) = q.on_change(3, &chg("act2", 0xF823B, 0, 's', 1), 5.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "a restored fact holds nothing off: {l}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_games_legacy_setopen_never_undoes_the_servers_lever_pull_by_an_npc() {
        // batch-1124-1157 leg 0: MQ101 265 pulls Hadvar's chain 00090A06 on the server (gate 00090A05 open, cause `a`); 6 s later the host's
        // engine ran Hadvar's own pull of the chain, which toggled the gate shut there, and its Quests.cpp watch told every game "shut"
        let mut p = Pipe::open(None, 7);
        p.set_authority("act2", 0x90A05, 1, 1342.0, 0x5DE24, 0x5DE24);
        assert_eq!(p.authority_over("act2", 0x90A05, 0, 'n', 1348.0), Some(1), "an NPC's pull in one game: put back");
        assert_eq!(p.authority_over("act2", 0x90A05, 0, 'n', 2000.0), Some(1), "an NPC's doing never undoes the server's");
        assert_eq!(p.authority_over("act2", 0x90A05, 0, '?', 1348.0), Some(1), "an unknown causer within the hold: put back");
        assert_eq!(p.authority_over("act2", 0x90A05, 0, 'p', 1370.0), None, "a player's use after the hold: relayed");
        assert_eq!(p.authority_over("act2", 0x90A05, 1, 'n', 1348.0), None, "the same value: relayed");
        assert_eq!(p.authority_over("act2", 0x12345, 0, 'n', 1348.0), None, "no fact: relayed");
        // a standing fact (the campaign's start) is no hold
        p.seed_authority("act2", 0xF823B, 1, 0.5, 0x5DE24, 0x5DE24);
        assert_eq!(p.authority_over("act2", 0xF823B, 0, 'n', 1.0), None);
        // a game's own fact is not the server's
        let (_, _) = p.on_change(3, &chg("act2", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        assert_eq!(p.authority_over("act2", 0xD00, 0, 'n', 2.0), None);
    }

    #[test]
    fn a_replica_is_not_the_reporter_and_every_game_may_witness_a_causer_less_change() {
        let mut p = Pipe::open(None, 7);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        let (o, l) = p.on_change(2, &chg("door", 0xD00, 1, 'n', 1), 1.0, Ctx { causer_owner: Some(3), ..Ctx::default() });
        assert_eq!(names(&o), vec![("deny", Some(2))], "{l}");
        // no cell owner: not the lowest id, not the "host", nobody is preferred: game #2's script is a witness like any other
        let (o, _) = p.on_change(2, &chg("door", 0xD00, 1, 's', 2), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        let (o, _) = p.on_change(2, &chg("door", 0xD00, 0, 'a', 3), 1.0, Ctx::default());
        assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))]);
        // a door the server's NPC opened is the server's to say
        let (o, l) = p.on_change(1, &chg("door", 0xD01, 1, 'n', 4), 1.0, Ctx { causer_server_sim: true, ..Ctx::default() });
        assert!(o[0].payload.ends_with(" server"), "{l}");
        assert_eq!(p.stats.not_reporter, 3);
    }

    #[test]
    fn a_crime_faction_npcs_anger_with_no_crime_the_server_knows_is_refused() {
        // batch-1120-1115 leg 1: Alvor angry at the host's player in the host's save only; with no crime of #1's, the anger is refused and
        // no game is told it (every game keeps the peace); a crime the server knows (Ctx::unbacked_crime false) is ledgered as before
        let mut p = Pipe::open(None, 1);
        let (o, l) = p.on_change(1, &chg("hostile", 0x13482, 1, 'p', 1), 1.0, Ctx { unbacked_crime: true, ..Ctx::default() });
        // (r909, SK_REFUSAL_PUTS_BACK) ... and the server's own value, not angry, is its fact from then on, told to every game: the
        // claiming game is put back with the rest (before: a bare deny, the anger left to that game's own TownCalm)
        assert_eq!(names(&o), vec![("deny", Some(1)), ("set", None)], "{l}");
        assert!(o[0].payload.ends_with(" crime"), "{}", o[0].payload);
        assert_eq!(p.fact("hostile", 0x13482).map(|f| f.0), Some(0), "never the game's 1");
        let mut off = Pipe::open(None, 1);
        off.put_back = false;
        let (o, _) = off.on_change(1, &chg("hostile", 0x13482, 1, 'p', 1), 1.0, Ctx { unbacked_crime: true, ..Ctx::default() });
        assert_eq!(names(&o), vec![("deny", Some(1))], "the switch off: the old bare deny");
        assert!(off.fact("hostile", 0x13482).is_none());
        let (o, _) = p.on_change(1, &chg("hostile", 0x13482, 0, 'p', 1), 2.0, Ctx { unbacked_crime: true, ..Ctx::default() });
        assert!(o.iter().all(|x| x.name != "deny" || x.payload.ends_with(" dup")), "calm is never refused (r909: it is the server's own 0 already, a duplicate): {o:?}");
        let (o, _) = p.on_change(1, &chg("hostile", 0x13483, 1, 'p', 1), 3.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
        assert_eq!(p.fact("hostile", 0x13483).map(|f| f.0), Some(1));
    }

    #[test]
    fn d6ee449_leg0_a_replicas_word_on_an_owned_npcs_seat_is_refused() {
        // 3d6ee449 leg 0 (batch-1127-0128): the host (#1, the prisoner's owner) sat him on the block; Bjorn's and Freya's replicas, which
        // never sit, witnessed `furn 000654ED=0` (s) over it and the ledger had him standing (DIVERGED server=none host=000AA7CC)
        let mut p = Pipe::open(None, 1);
        let owned = Ctx { subject_owner: Some(1), ..Ctx::default() };
        let (o, l) = p.on_change(1, &format!("furn 000654ED {} n 000654ED 0000003C 000133C6 1", 0xAA7CC), 1.0, Ctx { causer_owner: Some(1), ..owned });
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        for (from, t) in [(2u16, 1.2), (3, 1.3)] {
            let (o, l) = p.on_change(from, &chg("furn", 0x654ED, 0, 's', 1), t, owned);
            // (refused, and that game told the ledger's seat back)
            assert_eq!(names(&o), vec![("deny", Some(from)), ("set", Some(from))], "{l}");
            assert!(l.contains("its seat is its owner's"), "{l}");
        }
        assert_eq!(p.fact("furn", 0x654ED).map(|f| f.0), Some(0xAA7CC));
        // the owner's own word stands up; and with no owner (nobody near it) every game witnesses it as before
        let (o, _) = p.on_change(1, &chg("furn", 0x654ED, 0, 's', 2), 5.0, owned);
        assert_eq!(names(&o), vec![("set", None)]);
        let (o, _) = p.on_change(2, &chg("furn", 0x654EE, 0x5, 's', 2), 6.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
    }

    #[test]
    fn a_causer_less_change_is_witnessed_by_every_game_and_a_split_is_logged() {
        let mut p = Pipe::open(None, 7);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        let c = Ctx::default();
        // one game alone: taken at once (provisional), confirmed when the window closes with nobody disagreeing
        assert_eq!(names(&p.on_change(1, &chg("enable", 0xE1, 0, 's', 1), 10.0, c).0), vec![("set", None)]);
        p.close_witnesses(10.0 + WITNESS_WINDOW + 0.1);
        assert_eq!(p.stats.confirmed_alone, 1);
        // three games run the same script: the first is the fact, the others confirm it (one change, no split)
        p.on_change(1, &chg("door", 0xD0, 1, 's', 2), 20.0, c);
        let (o, l) = p.on_change(2, &chg("door", 0xD0, 1, 's', 1), 20.3, c);
        assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "{l}");
        assert!(l.contains("confirmed (2 games"), "{l}");
        p.on_change(3, &chg("door", 0xD0, 1, 's', 1), 20.4, c);
        assert_eq!((p.stats.confirmed_peer, p.stats.splits, p.get(0, "door", 0xD0).unwrap().sseq), (1, 0, 2));
        // a split: #1 and #2 saw it open, #3's engine shut it within the window: logged with each game's value and time; the two stand
        p.on_change(1, &chg("door", 0xD1, 1, 's', 3), 30.0, c);
        p.on_change(2, &chg("door", 0xD1, 1, 's', 2), 30.2, c);
        let (o, l) = p.on_change(3, &chg("door", 0xD1, 0, 's', 2), 30.5, c);
        assert!(l.starts_with("SPLIT door 000000D1: #1=1 (+0.00 s) #2=1 (+0.20 s) #3=0 (+0.50 s)"), "{l}");
        assert!(o[0].payload.ends_with(" split"));
        assert_eq!((p.stats.splits, p.get(0, "door", 0xD1).unwrap().value), (1, 1));
        // ... and when more games saw the other value, the provisional one still stands: agreement is a diagnosis, never a vote
        p.on_change(1, &chg("door", 0xD2, 1, 's', 4), 40.0, c);
        p.on_change(2, &chg("door", 0xD2, 0, 's', 3), 40.1, c);
        assert_eq!(p.get(0, "door", 0xD2).unwrap().value, 1);
        let (o, l) = p.on_change(3, &chg("door", 0xD2, 0, 's', 3), 40.2, c);
        assert!(l.starts_with("SPLIT door 000000D2: #1=1 (+0.00 s) #2=0 (+0.10 s) #3=0 (+0.20 s)"), "{l}");
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
        assert_eq!((p.stats.splits, p.get(0, "door", 0xD2).unwrap().value), (3, 1)); // (#2 and #3 each split)
        // the one game behind a value changes its own word (a script opened, then shut it): a new change, not a split
        p.on_change(1, &chg("door", 0xD3, 1, 's', 5), 50.0, c);
        assert_eq!(names(&p.on_change(1, &chg("door", 0xD3, 0, 's', 6), 50.5, c).0), vec![("set", None)]);
        assert_eq!(p.stats.splits, 3);
        // a late witness of a change a player has since undone is stale, not news
        p.on_change(1, &chg("door", 0xD4, 1, 's', 7), 60.0, c);
        p.on_change(2, &chg("door", 0xD4, 0, 'p', 4), 60.2, c);
        let (o, l) = p.on_change(3, &chg("door", 0xD4, 1, 's', 4), 60.4, c);
        assert!(o[0].payload.ends_with(" stale"), "{l}");
        assert_eq!(p.get(0, "door", 0xD4).unwrap().value, 0);
        // after the window, any game may change it again (a script that runs later)
        assert_eq!(names(&p.on_change(3, &chg("door", 0xD1, 0, 's', 9), 40.0, c).0), vec![("set", None)]);
    }

    #[test]
    fn the_digest_is_the_canonical_hash_of_a_cells_facts() {
        let mut p = Pipe::open(None, 7);
        let c = Ctx::default();
        let mask = (1 << class_index("door").unwrap()) | (1 << class_index("death").unwrap());
        assert_eq!(p.cell_digest(0x133C6, mask), (0, FNV_OFFSET));
        p.on_change(1, &chg("door", 0xE3A79, 1, 'p', 1), 0.0, c);
        p.on_change(1, &chg("death", 0xF8245, 1, 'p', 2), 0.0, c);
        p.on_change(1, &chg("lock", 0xE3A79, 1, 'p', 3), 0.0, c); // (not in the mask)
        let want = fnv1a(fnv1a(FNV_OFFSET, b"death 000F8245 1\n"), b"door 000E3A79 1\n");
        assert_eq!(p.cell_digest(0x133C6, mask), (2, want));
        // (StatePipe.h's Digest gives the same: net/tests/statepipe_test.cpp checks this number)
        assert_eq!(format!("{want:016X}"), "D6EE61C6F74F8AE1");
        p.on_change(2, &chg("door", 0xE3A79, 0, 'p', 1), 1.0, c);
        assert_ne!(p.cell_digest(0x133C6, mask).1, want, "a change drops the cached digest");
        let ch = p.take_changes();
        assert_eq!(ch.len(), 4);
        assert_eq!((ch[3].0.as_str(), ch[3].1, ch[3].2), ("door", 0xE3A79, 0x133C6));
        assert!(p.take_changes().is_empty());
    }

    #[test]
    fn a_reset_retracts_only_once_every_game_in_its_space_saw_it() {
        let mut p = Pipe::open(None, 7);
        p.resets = true;
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        let three = Ctx { in_space: 3, ..Ctx::default() };
        let (o, l) = p.on_reset(1, "000133C6 0000003C", 2.0, three);
        assert_eq!(names(&o), vec![("set", Some(1))], "{l}");
        p.on_reset(3, "000133C6 0000003C", 3.0, three);
        assert_eq!(p.len(), 1, "two of three: the ledger stands");
        let (o, _) = p.on_reset(2, "000133C6 0000003C", 4.0, three);
        assert_eq!(names(&o), vec![("unset", None)]);
        // alone in the space: at once
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 2), 5.0, Ctx::default());
        assert_eq!(names(&p.on_reset(2, "000133C6 0000003C", 6.0, Ctx { in_space: 1, ..Ctx::default() }).0), vec![("unset", None)]);
    }

    #[test]
    fn the_servers_npc_and_its_death_are_its_facts() {
        let mut p = Pipe::open(None, 7);
        let (o, _) = p.set_by_server_npc("door", 0xE3A7B, 1, 0x13486, 1.0, 0x133C6, 0x133C6);
        assert!(o[0].payload.starts_with("door 000E3A7B 1 n 00013486 0 "), "{}", o[0].payload);
        // a player may shut it at once (an NPC's doing never outranks a player's)
        assert_eq!(names(&p.on_change(2, &chg("door", 0xE3A7B, 0, 'p', 1), 1.5, Ctx::default()).0), vec![("set", None)]);
        // its death: the sim's; a game's report of it is refused; alive again in the sim: retracted
        assert_eq!(p.set_authority("death", 0x13486, 1, 2.0, 0x133C6, 0x133C6).0.len(), 1);
        assert!(p.on_change(1, &chg("death", 0x13486, 1, 'n', 2), 2.1, Ctx { server_sim: true, ..Ctx::default() }).0[0].payload.ends_with(" server"));
        assert_eq!(names(&p.set_authority("death", 0x13486, 0, 3.0, 0x133C6, 0x133C6).0), vec![("unset", None)]);
        assert!(p.set_authority("death", 0x13486, 0, 3.1, 0x133C6, 0x133C6).0.is_empty(), "alive and no fact: nothing");
    }

    #[test]
    fn a_story_npc_killed_in_a_crime_fight_is_never_dead() {
        // batch-1120-1949 leg 1: Gerdur (a running quest's alias, CrimeFactionWhiterun) killed by the host in the fight its bounty began
        let gerdur = |cause, causer| Change { cls: "death".into(), subject: 0x13489, value: 1, cause, causer, space: 0, cell: 0, oseq: 1, scope: 0 };
        assert!(story_keeps(&gerdur('p', 0x14), true, false, false, true), "a player's kill");
        assert!(story_keeps(&gerdur('n', 0x2BFA2), true, false, false, true), "Hadvar's, in a town fight");
        assert!(!story_keeps(&gerdur('n', 0x5A6CA), true, true, false, true), "a dragon's: the story kills its own");
        assert!(!story_keeps(&gerdur('p', 0x14), false, false, false, true), "no crime faction: a quest's foe (MQ103's boss) is the quest's to kill");
        assert!(!story_keeps(&gerdur('p', 0x14), true, false, true, true), "the server fights the party with it");
        assert!(!story_keeps(&gerdur('p', 0x14), true, false, false, false), "no running quest holds it: not the story's");
        assert!(!story_keeps(&Change { value: 0, ..gerdur('p', 0x14) }, true, false, false, true), "alive: nothing to refuse");
        // the pipe: refused with `story`, never ledgered, never told; the same death unkept is a fact
        let mut p = Pipe::open(None, 7);
        let (o, l) = p.on_change(1, &chg("death", 0x13489, 1, 'p', 1), 1.0, Ctx { story_keeps: true, ..Ctx::default() });
        assert_eq!(names(&o), vec![("deny", Some(1))], "{l}");
        assert!(o[0].payload.ends_with(" story"), "{}", o[0].payload);
        assert!(p.get(0, "death", 0x13489).is_none());
        let (o, _) = p.on_change(1, &chg("death", 0x13489, 1, 'p', 2), 2.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)]);
    }


    /// mq-run round 401: a raised dragon a game's engine runs (Sahloknir 00032D9F, MQ106's alias 47; no crime faction) "dies" there
    /// with no blow of the party's relayed (an NPC's kill in that engine, a fall, a script): the server caused no such death, and the
    /// story's OnDeath would set MQ106 150 on that game's word. Main.rs's context for it, as it computes it today.
    #[test]
    fn a_story_alias_actors_death_from_a_game_is_refused() {
        let c = Change { cls: "death".into(), subject: 0x32D9F, value: 1, cause: 'n', causer: 0x1A6A4, space: 0, cell: 0, oseq: 1, scope: 0 };
        // (crime faction none, an NPC killer with none, the server not fighting him, a running quest's alias holds him)
        let ctx = |strict| Ctx { story_keeps: story_keeps(&c, false, true, false, true), story_death: story_death(&c, true, strict), ..Ctx::default() };
        let mut p = Pipe::open(None, 7);
        let before = p.stats.not_reporter;
        let (o, l) = p.on_change(1, &chg("death", 0x32D9F, 1, 'n', 1), 1.0, ctx(true));
        assert_eq!(names(&o), vec![("deny", Some(1))], "{l}");
        assert!(o[0].payload.ends_with(" story"), "{}", o[0].payload);
        assert!(p.get(0, "death", 0x32D9F).is_none(), "not ledgered: {l}");
        assert_eq!(p.stats.not_reporter, before + 1, "counted with the pipeline's refusals");
        // a player's kill in that game, the same; an actor no quest holds, or alive, is not this rule's
        assert!(story_death(&Change { cause: 'p', causer: 0x14, ..c.clone() }, true, true));
        assert!(!story_death(&c, false, true) && !story_death(&Change { value: 0, ..c.clone() }, true, true));
        // the server's own death of his is the authority's fact, and a game's word after it changes nothing
        assert_eq!(names(&p.set_authority("death", 0x32D9F, 1, 2.0, 0x3C, 0x133C6).0), vec![("set", None)]);
        assert!(p.get(0, "death", 0x32D9F).is_some_and(|e| e.value == 1));
        // the A/B (SK_STORY_DEATH_STRICT=0, or no server combat): the old rule, the game's death is ledgered
        let mut p = Pipe::open(None, 7);
        let (o, l) = p.on_change(1, &chg("death", 0x32D9F, 1, 'n', 1), 1.0, ctx(false));
        assert_eq!(names(&o), vec![("set", None)], "{l}");
    }
    #[test]
    fn a_legacy_server_snapshot_restores_only_confirmed_deaths_once() {
        let w = crate::savefile::ServerWorld::parse(concat!("v 1\n",
            "A 00032D9F 0000003C 144885.4 12837.806 -8307.965 - 1 1\n",
            "A 00013485 0000003C 144091 11710 -8369 - 1 0\n",
            "A 00013486 000133C6 0 0 0 - 1 1\n",
            "A FF001111 000133C6 0 0 0 - 1 1\n")).unwrap();
        let mut p = Pipe::open(None, 7);
        for n in [1, 0] {
            assert_eq!(p.recover_world_deaths(&w, |f| f != 0x13486), n);
        }
        assert_eq!(p.facts_of("death"), [(0x32D9F, 1)]);
        for _ in 0..3 {
            assert_eq!(p.replay().iter().filter(|o| o.payload.starts_with("death 00032D9F 1 a ")).count(), 1);
        }
    }

    #[test]
    fn starts_dead_without_a_kill_or_a_replay_and_can_be_resurrected() {
        let f = 0x5329D;
        let mut p = Pipe::open(None, 7);
        p.place_dead(f);
        assert!(p.has_death(f) && p.dead(f));
        for player in 1..=3 {
            let (out, msg) = p.on_change(player, &chg("death", f, 1, 'n', 1), 1., Ctx::default());
            assert!(msg.starts_with("dup "), "{msg}");
            assert_eq!(names(&out), vec![("deny", Some(player))]);
        }
        assert_eq!(names(&p.replay()), vec![("ready", None)]);
        assert!(p.take_changes().is_empty());
        p.place_dead(0x5329E);
        assert_eq!(p.resurrect_placed("kill 0005329E"), None);
        assert_eq!(p.resurrect_placed("resurrect 0005329E"), Some(0x5329E));
        assert_eq!(p.resurrect_placed("resurrect 0005329E"), None);
        assert!(!p.dead(0x5329E));
        let w = crate::savefile::ServerWorld::parse("v 1\nA 0005329D 000152AA 0 0 0 - 1 1\n").unwrap();
        assert_eq!(p.recover_world_deaths(&w, |_| true), 0);
        p.set_authority("death", f, 0, 2., 0x152AA, 0x152AA);
        assert!(!p.dead(f) && !p.has_death(f));
        assert_eq!(p.take_changes().len(), 1);
        assert_eq!(p.set_authority("death", f, 1, 3., 0, 0x152AA).0.len(), 1);
        assert!(p.has_death(f));
    }

    #[test]
    fn deaths_are_monotonic() {
        let mut p = Pipe::open(None, 7);
        p.on_change(3, &chg("death", 0xA1, 1, 'n', 1), 1.0, Ctx::default());
        assert_eq!(p.on_change(2, &chg("death", 0xA1, 1, 'n', 1), 1.1, Ctx::default()).0[0].name, "deny");
        let (o, _) = p.on_change(3, &chg("death", 0xA1, 0, 'n', 2), 2.0, Ctx::default());
        assert_eq!(o[0].name, "deny", "an NPC's 'alive' does not undo a death");
        let (o, _) = p.on_change(1, &chg("death", 0xA1, 0, 's', 1), 3.0, Ctx::default());
        assert_eq!(names(&o), vec![("unset", None)]);
        assert!(p.get(0, "death", 0xA1).is_none());
    }

    #[test]
    fn grant_classes_go_through_arbitration() {
        let mut p = Pipe::open(None, 7);
        assert_eq!(p.on_change(2, &chg("cont", 0xC1, 1, 'p', 1), 1.0, Ctx::default()).0[0].name, "deny");
        assert_eq!(p.stats.grant, 1);
    }

    #[test]
    fn the_baseline_relays_everything() {
        let mut p = Pipe::open(None, 7);
        p.permissive = true;
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        let (o, _) = p.on_change(2, &chg("door", 0xD00, 1, 'n', 2), 1.0, Ctx { causer_owner: Some(3), ..Ctx::default() });
        assert_eq!(names(&o), vec![("set", None)]);
    }

    #[test]
    fn a_joiner_gets_the_ledger_in_order_then_ready() {
        let mut p = Pipe::open(None, 7);
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        p.on_change(2, &chg("death", 0xA1, 1, 'n', 2), 1.0, Ctx::default());
        p.on_change(2, &chg("door", 0xD00, 0, 'p', 3), 2.0, Ctx::default());
        let r = p.replay();
        let got: Vec<String> = r.iter().map(|o| format!("{} {}", o.name, o.payload)).collect();
        assert_eq!(got, vec!["set death 000000A1 1 n 0001A66B 2 2 2 00000007", "set door 00000D00 0 p 0001A66B 2 3 3 00000007", "ready 00000007 3"]);
    }

    #[test]
    fn the_ledger_survives_a_restart_and_keeps_counting() {
        let dir = std::env::temp_dir().join(format!("sk-state-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.txt");
        let _ = std::fs::remove_file(&path);
        {
            let mut p = Pipe::open(Some(path.clone()), 7);
            p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
            p.on_change(2, &chg("death", 0xA1, 1, 'n', 2), 1.0, Ctx::default());
            p.on_change(1, &chg("death", 0xA1, 0, 's', 3), 1.0, Ctx::default()); // retracted: not restored
            p.on_change(3, &chg("door", 0xD00, 0, 'p', 1), 2.0, Ctx::default());
        }
        let mut p = Pipe::open(Some(path.clone()), 8);
        assert_eq!(p.len(), 1);
        assert_eq!(p.get(0, "door", 0xD00).unwrap().value, 0);
        let (o, _) = p.on_change(2, &chg("door", 0xD00, 1, 'p', 5), 3.0, Ctx::default());
        assert!(o[0].payload.contains(" 5 5 00000008"), "{}", o[0].payload); // the sequence goes on from the file
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2, "compacted on open, then one append");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cell_reset_is_corrected_back_unless_resets_are_on() {
        let mut p = Pipe::open(None, 7);
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 1.0, Ctx::default());
        let two = Ctx { in_space: 2, ..Ctx::default() };
        let (o, l) = p.on_reset(1, "000133C6 0000003C", 2.0, two);
        assert_eq!(names(&o), vec![("set", Some(1))], "{l}");
        p.resets = true;
        let (o, _) = p.on_reset(2, "000133C6 0000003C", 3.0, two);
        assert_eq!(names(&o), vec![("set", Some(2))], "one of two games: the ledger stands");
        let (o, _) = p.on_reset(1, "000133C6 0000003C", 4.0, two);
        assert_eq!(names(&o), vec![("unset", None)]);
        assert!(p.is_empty());
    }

    #[test]
    fn a_realm_forgets_and_the_ledger_is_bounded() {
        let mut p = Pipe::open(None, 7);
        p.ttl = Some(600.0);
        p.on_change(2, &chg("door", 0xD00, 1, 'p', 1), 10.0, Ctx::default());
        p.on_change(2, &chg("door", 0xD01, 1, 'p', 2), 500.0, Ctx::default());
        assert_eq!(names(&p.expire(700.0)), vec![("unset", None)]);
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn an_npcs_target_is_retracted_when_its_ai_stops_running_anywhere() {
        let mut p = Pipe::open(None, 7);
        p.on_change(1, &chg("target", 0x13486, 0x7F00_0002, 'n', 1), 1.0, Ctx::default());
        assert_eq!(p.get(0, "target", 0x13486).unwrap().value, 0x7F00_0002);
        let o = p.retract_fact("target", 0x13486, "unloaded");
        assert_eq!(names(&o), vec![("unset", None)]);
        assert!(p.get(0, "target", 0x13486).is_none());
        assert!(p.retract_fact("target", 0x13486, "unloaded").is_empty(), "nothing twice");
        let r: Vec<String> = p.replay().iter().map(|o| o.name.to_string()).collect();
        assert_eq!(r, vec!["ready"], "a joiner is not told a stale target");
    }

    #[test]
    fn arbitration_grants_feed_the_ledger_and_reach_joiners() {
        let mut p = Pipe::open(None, 7);
        let (o, _) = p.on_grant(2, "item:0001348A", "take", "", 1.0);
        assert_eq!(o.len(), 1);
        assert!(o[0].payload.starts_with("item 0001348A 1 a 00000000 2 0 1 "), "{}", o[0].payload);
        assert!(p.on_grant(2, "item:0001348A", "take", "", 1.0).0.is_empty(), "once");
        let (o, _) = p.on_grant(3, "cont:000ABCDE", "cont", "0001348A:-3 0002AAAA:-1q 0003BBBB:1q", 2.0);
        assert_eq!(o.len(), 1, "only a quest item that left the container: {o:?}");
        assert_eq!(p.get(0, "cont", 0x2AAAA).unwrap().value, 0xABCDE);
        assert!(p.on_grant(3, "item:0001348B", "own", "", 2.0).0.is_empty(), "personal loot is not shared");
        let r: Vec<String> = p.replay().iter().map(|o| o.name.to_string()).collect();
        assert_eq!(r, vec!["set", "set", "ready"]);
    }

    #[test]
    fn a_one_of_a_kind_take_beside_personal_loot_is_one_fact_through_a_restart_and_a_late_join() {
        // (the gym's sc-item-*: the inn's mead standing in for a quest item; the same loose ref taken `own` by another character first)
        let dir = std::env::temp_dir().join(format!("sk-state-quest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.txt");
        let _ = std::fs::remove_file(&path);
        {
            let mut p = Pipe::open(Some(path.clone()), 7);
            assert!(p.on_grant(1, "item:000600DD", "own", "", 1.0).0.is_empty(), "personal: no fact");
            let (o, _) = p.on_grant(2, "item:000600DD", "quest", "", 2.0);
            assert_eq!(o.len(), 1, "the one-of-a-kind take is told to everyone: {o:?}");
            assert!(p.on_grant(2, "item:000600DD", "quest", "", 3.0).0.is_empty(), "exactly once");
        }
        let mut p = Pipe::open(Some(path.clone()), 8);
        assert_eq!(p.get(0, "item", 0x600DD).map(|f| f.value), Some(1), "the restarted server still has it gone");
        let r: Vec<String> = p.replay().iter().filter(|o| o.name == "set").map(|o| o.payload.clone()).collect();
        assert!(r.len() == 1 && r[0].starts_with("item 000600DD 1 "), "a late joiner is told it: {r:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_that_comes_near_a_cell_is_told_its_facts_again_bounded() {
        let mut p = Pipe::open(None, 7);
        let ctx = Ctx::default();
        p.on_change(1, &chg("door", 0xE3A79, 1, 'p', 1), 0.0, ctx);
        p.on_change(1, &chg("death", 0xF8245, 1, 'p', 2), 0.0, ctx);
        p.on_change(1, &format!("door 0000AAAA 1 p 0001A66B 0000003C 0000BEEF 3"), 0.0, ctx); // (another cell)
        assert!(p.drain_near().is_empty(), "nothing asked: nothing re-sent");
        assert!(p.on_near(2, "000133C6 0000003C", 10.0).contains("2 facts"));
        let o = p.drain_near();
        assert_eq!(names(&o), vec![("set", Some(2)), ("set", Some(2))], "only the asker, only that cell's facts");
        assert!(o.iter().all(|x| x.payload.contains(" 00000007")), "the same sseq and epoch as the ledger's: an equal set is applied again");
        // the same game, the same cell, within NEAR_EVERY: nothing more; after it, again
        p.on_near(2, "000133C6 0000003C", 20.0);
        assert!(p.drain_near().is_empty());
        p.on_near(2, "000133C6 0000003C", 10.0 + NEAR_EVERY + 1.0);
        assert_eq!(p.drain_near().len(), 2);
        // a fact retracted while queued is not re-sent; the index follows retractions and a new value's cell
        p.on_near(3, "000133C6 0000003C", 50.0);
        p.retract_fact("door", 0xE3A79, "test");
        assert_eq!(p.drain_near().len(), 1);
        assert!(p.by_cell.get(&0x133C6).is_some_and(|s| s.len() == 1));
        // bounded per tick: a cell with many facts goes out NEAR_PER_PLAYER at a time
        for i in 0..100u32 {
            p.on_change(1, &format!("door {:08X} 1 p 0001A66B 0000003C 0000CAFE {}", 0x100000 + i, 10 + i), 60.0, ctx);
        }
        p.on_near(4, "0000CAFE 0000003C", 60.0);
        assert_eq!(p.drain_near().len(), NEAR_PER_PLAYER);
        let mut rest = 0;
        loop {
            let n = p.drain_near().len();
            if n == 0 {
                break;
            }
            rest += n;
        }
        assert_eq!(rest, 100 - NEAR_PER_PLAYER);
        assert!(p.summary().contains("near:"));
        p.on_near(5, "0000CAFE 0000003C", 61.0);
        p.forget_player(5);
        assert!(p.drain_near().is_empty(), "a game gone: nothing owed to it");
    }

    #[test]
    fn an_older_games_ask_is_told_the_ledger_and_nobody_is_asked_for_theirs() {
        let mut p = Pipe::open(None, 7);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        let (o, l) = p.on_ask(3, "enable 000B39C1 0000003C");
        assert!(o.is_empty() && l.contains("no fact"), "{l}");
        p.on_change(1, &chg("enable", 0xB39C1, 0, 's', 1), 1.0, Ctx::default());
        assert_eq!(names(&p.on_ask(3, "enable 000B39C1 0000003C").0), vec![("set", Some(3))]);
    }

    /// (mq-run round 359, 23c61a1d leg 0) Hadvar sits on 000654E6 on Helgen's street by his package (the server's `furn` fact); the
    /// story's MoveTo puts him in Helgen Keep: the seat is no longer held (`seat_hold`, `seats_released`) and the fact is retracted for
    /// every game, in the ledger and for a joiner.
    #[test]
    fn a_held_seat_the_story_moves_its_actor_off_is_retracted() {
        use crate::forcegreet::{seat_hold, seats_released};
        const HADVAR: u32 = 0x2BFA2;
        const SEAT: u32 = 0x654E6;
        const STREET: u32 = 0x3C;
        const KEEP: u32 = 0x5DE24;
        let mut p = Pipe::open(None, 7);
        let held: BTreeMap<u32, u32> = [(HADVAR, SEAT)].into();
        p.set_authority("furn", HADVAR, SEAT as i32, 281.0, STREET, STREET);
        assert_eq!(p.fact("furn", HADVAR).map(|f| f.0), Some(SEAT as i32));
        // the story's MoveTo: he is in the keep, his package's seat is on the street: not held
        let now: BTreeMap<u32, u32> = held.iter().filter(|&(_, &s)| seat_hold(s, STREET, KEEP, None, true).is_ok()).map(|(&n, &s)| (n, s)).collect();
        let gone = seats_released(&held, &now);
        assert_eq!(gone, vec![(HADVAR, SEAT)]);
        let (o, l) = p.release_seat(HADVAR, SEAT, 585.7, STREET, STREET);
        assert_eq!(names(&o), vec![("set", None)], "told to every game: {l}");
        assert!(o[0].payload.starts_with("furn 0002BFA2 0 a "), "{}", o[0].payload);
        assert_eq!(p.fact("furn", HADVAR).map(|f| f.0), Some(0), "the ledger has him in no furniture");
        let r: Vec<String> = p.replay().iter().map(|o| o.payload.clone()).filter(|x| x.starts_with("furn 0002BFA2 ")).collect();
        assert!(r.len() == 1 && r[0].starts_with("furn 0002BFA2 0 "), "a joiner's snapshot seats him nowhere: {r:?}");
        assert!(p.release_seat(HADVAR, SEAT, 586.0, STREET, STREET).0.is_empty(), "once");
        // a package that no longer seats him (the same space: MQ101 80 on the street) releases it too
        assert_eq!(seats_released(&held, &BTreeMap::new()), vec![(HADVAR, SEAT)]);
    }

    /// An actor still sitting keeps its fact; a seat the ledger has by another word (its owner's report, another seat) is not the
    /// server's to retract.
    #[test]
    fn a_seat_still_held_or_not_the_servers_word_is_kept() {
        use crate::forcegreet::{seat_hold, seats_released};
        const HADVAR: u32 = 0x2BFA2;
        const SEAT: u32 = 0x654E6;
        const STREET: u32 = 0x3C;
        let mut p = Pipe::open(None, 7);
        let held: BTreeMap<u32, u32> = [(HADVAR, SEAT)].into();
        p.set_authority("furn", HADVAR, SEAT as i32, 281.0, STREET, STREET);
        // still on the street, his package still seats him: held, nothing released, the fact stands
        let now: BTreeMap<u32, u32> = held.iter().filter(|&(_, &s)| seat_hold(s, STREET, STREET, None, true).is_ok()).map(|(&n, &s)| (n, s)).collect();
        assert!(seats_released(&held, &now).is_empty());
        assert_eq!(p.fact("furn", HADVAR).map(|f| f.0), Some(SEAT as i32));
        assert!(p.replay().iter().any(|o| o.payload.starts_with("furn 0002BFA2 414950 ")), "a joiner sees him seated");
        // his package seats him on another seat: that one is set by the hold, not a release
        assert!(seats_released(&held, &[(HADVAR, 0x654E7)].into()).is_empty());
        // the ledger's seat is another one than the one let go: kept
        assert!(p.release_seat(HADVAR, 0x654E7, 300.0, STREET, STREET).0.is_empty());
        assert_eq!(p.fact("furn", HADVAR).map(|f| f.0), Some(SEAT as i32));
        // an owner's own word (a game-owned NPC on its seat): its owner reports the exit, the server retracts nothing
        const OWNED: u32 = 0x13486;
        let (o, l) = p.on_change(1, &chg("furn", OWNED, 0x6DEB4, 's', 1), 301.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert!(p.release_seat(OWNED, 0x6DEB4, 302.0, STREET, STREET).0.is_empty());
        assert_eq!(p.fact("furn", OWNED).map(|f| f.0), Some(0x6DEB4));
    }

    #[test]
    fn a_server_simulated_npcs_seat_and_hand_are_the_servers_facts() {
        let mut p = Pipe::open(None, 7);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        // the sim seats Orgnar and gives him an iron sword: authority facts, told to everyone once
        let (o, l) = p.set_authority("furn", 0x13486, 0x6DEB4, 1.0, 0x133C6, 0x133C6);
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert!(o[0].payload.starts_with("furn 00013486 450228 a 00000000 0 0 1 "), "{}", o[0].payload);
        assert!(p.set_authority("furn", 0x13486, 0x6DEB4, 1.1, 0x133C6, 0x133C6).0.is_empty(), "not news");
        p.set_authority("equip", 0x13486, 0x12EB7, 1.0, 0x133C6, 0x133C6);
        // the cell owner's engine flickers the seat to 0: refused, told the server's seat back
        let sim = Ctx { server_sim: true, ..Ctx::default() };
        let (o, l) = p.on_change(1, &chg("furn", 0x13486, 0, 's', 4), 2.0, sim);
        assert_eq!(names(&o), vec![("deny", Some(1)), ("set", Some(1))], "{l}");
        assert!(o[0].payload.ends_with(" server"), "{}", o[0].payload);
        assert_eq!(p.get(0, "furn", 0x13486).unwrap().value, 0x6DEB4);
        assert!(p.on_change(2, &chg("equip", 0x13486, 0, 's', 5), 2.0, sim).0[0].payload.ends_with(" server"));
        // its other classes (a door it opens) still go through the usual rules
        assert_eq!(names(&p.on_change(1, &chg("door", 0xD00, 1, 's', 6), 2.0, sim).0), vec![("set", None)]);
        // the sim stands him up: a new fact; a joiner gets both facts
        assert_eq!(p.set_authority("furn", 0x13486, 0, 3.0, 0x133C6, 0x133C6).0.len(), 1);
        let r: Vec<String> = p.replay().iter().map(|o| o.payload.split(' ').take(3).collect::<Vec<_>>().join(" ")).collect();
        assert!(r.contains(&"equip 00013486 77495".to_string()) && r.contains(&"furn 00013486 0".to_string()), "{r:?}");
    }

    #[test]
    fn round257_the_servers_judged_bounty_is_the_characters_through_a_restart_and_a_games_report_is_denied() {
        // (crime.rs) the server judged Bjorn's assault on a Riften guard: the Rift 0002816B, 40 violent, player-enemy, his scope only
        let dir = std::env::temp_dir().join(format!("sk-crime257-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        let _ = std::fs::remove_file(&f);
        let ch = char_scope("Bjorn");
        let v = 40 << 15 | 1 << 30;
        {
            let mut p = Pipe::open(Some(f.clone()), 1);
            let (o, l) = p.set_char_authority(ch, "bounty", 0x2816B, v, 1.0);
            assert_eq!(names(&o), vec![("set", None)], "{l}");
            assert_eq!(set_for(&o[0].payload, 2, "Bjorn").unwrap().split(' ').nth(9), Some("40000002"));
            assert_eq!(set_for(&o[0].payload, 3, "Freya"), None, "never another player's");
            assert!(p.set_char_authority(ch, "bounty", 0x2816B, v, 2.0).0.is_empty(), "the same decision again: nothing (once)");
            assert!(p.set_char_authority(0, "bounty", 0x2816B, v, 2.0).0.is_empty(), "never the world's scope");
        }
        // a server restart: the ledger has it, a late joiner (Bjorn now #3) is told it, Freya is not
        let mut p = Pipe::open(Some(f.clone()), 2);
        assert_eq!(p.get(ch, "bounty", 0x2816B).map(|e| e.value), Some(v));
        let replay = p.replay();
        let sets: Vec<&Out> = replay.iter().filter(|o| o.name == "set").collect();
        assert_eq!(sets.len(), 1);
        assert!(set_for(&sets[0].payload, 3, "Bjorn").is_some_and(|q| q.starts_with(&format!("bounty 0002816B {v} a "))));
        assert_eq!(set_for(&sets[0].payload, 2, "Freya"), None);
        // his game reports no bounty (a modified client): denied, told the ledger's value back
        let report = inbound_scope(&format!("{} {:08X}", chg("bounty", 0x2816B, 0, 'p', 4), CHARACTER | 3), 3, "Bjorn").unwrap();
        let (o, _) = p.deny_change(3, &report, "crime", 0.0, None);
        assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))]);
        assert_eq!(p.get(ch, "bounty", 0x2816B).map(|e| e.value), Some(v));
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn a_bounty_is_the_characters_through_a_relaunch_and_never_another_players() {
        // The campaign's bounty fact (docs/design/mq-run.md, the bounty fact): Bjorn (session #2) assaults Hod in Riverwood: Riverwood's crime
        // faction 000267EA gets his bounty in his own character scope. The server keys it by his character; it is told to his game only.
        let dir = std::env::temp_dir().join(format!("sk-bounty-relaunch-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        let _ = std::fs::remove_file(&f);
        let bounty = |v: i32, oseq: u32, id: u16| format!("{} {:08X}", chg("bounty", 0x267EA, v, 'p', oseq), CHARACTER | id as u32);
        {
            let mut p = Pipe::open(Some(f.clone()), 1);
            let mine = inbound_scope(&bounty(40 << 15 | 1 << 30, 1, 2), 2, "Bjorn").unwrap();
            assert!(mine.ends_with(&format!(" {:08X}", char_scope("Bjorn"))), "{mine}");
            let (o, l) = p.on_change(2, &mine, 1.0, Ctx::default());
            assert_eq!(names(&o), vec![("set", None)], "{l}");
            // the echo: Bjorn's game (#2) is told it in its session's form; clara (#1) and Freya (#3) are not told it at all
            assert_eq!(set_for(&o[0].payload, 2, "Bjorn").unwrap().split(' ').nth(9), Some("40000002"));
            assert_eq!(set_for(&o[0].payload, 1, "clara"), None);
            assert_eq!(set_for(&o[0].payload, 3, "Freya"), None);
            // Freya's game writing Bjorn's scope (a modified client, or a stale id): refused, never ledgered
            assert_eq!(inbound_scope(&bounty(0, 1, 2), 3, "Freya"), None);
            // the shared world is untouched by any of this
            assert_eq!(inbound_scope(&chg("door", 0xE3A79, 1, 'p', 2), 3, "Freya").as_deref(), Some(chg("door", 0xE3A79, 1, 'p', 2).as_str()));
            assert!(set_for("door 000E3A79 1 p 0001A66B 3 2 2 00000001", 1, "clara").is_some());
        }
        // The relaunch: a new run of the server, the campaign's state.txt reopened; this time Freya joins second (#2) and Bjorn third (#3)
        let mut p = Pipe::open(Some(f.clone()), 2);
        assert_eq!(p.get(char_scope("Bjorn"), "bounty", 0x267EA).map(|e| e.value), Some(40 << 15 | 1 << 30));
        let replay = p.replay();
        let sets: Vec<&Out> = replay.iter().filter(|o| o.name == "set").collect();
        assert_eq!(sets.len(), 1);
        assert_eq!(set_for(&sets[0].payload, 2, "Freya"), None, "Freya, now #2, is never told Bjorn's bounty");
        let to_bjorn = set_for(&sets[0].payload, 3, "Bjorn").expect("Bjorn's game is told his bounty");
        assert!(to_bjorn.starts_with("bounty 000267EA 1075052544 p ") && to_bjorn.ends_with(" 40000003"), "{to_bjorn}");
        // Bjorn pays the fine (his game's crime gold back to 0): the same fact, his character's, now none
        let (o, l) = p.on_change(3, &inbound_scope(&bounty(0, 1, 3), 3, "Bjorn").unwrap(), 5.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        assert_eq!(p.get(char_scope("Bjorn"), "bounty", 0x267EA).map(|e| e.value), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_character_scope_is_stable_and_never_another_kind_of_scope() {
        assert_eq!(char_scope("Bjorn"), char_scope("bjorn "));
        assert_ne!(char_scope("Bjorn"), char_scope("Freya"));
        for n in ["clara", "Bjorn", "Freya", "", "a"] {
            assert!(is_char_scope(char_scope(n)) && char_scope(n) != CHARACTER, "{n}");
        }
        assert!(!is_char_scope(0) && !is_char_scope(0x8000_0002) && !is_char_scope(0x2000_0001));
    }

    // (mq-run round 271) the at-load guard: sc-act2-script-away, batch-1202-1432. The host raised the keep gate (set #2 act2 000F823B 1); a
    // game came back from away and 3 s later its scan of its own reloaded save told `act2 000F823B=0` (no causer); the server took it 23 s
    // after the host's and closed the gate for everyone.
    const GATE: u32 = 0xF823B;
    fn arrived(at: f64, seq: u64) -> Ctx {
        Ctx { arrived: Some((at, seq)), ..Ctx::default() }
    }

    // (mq-run round 341b) lock-on-load, batch-1205-0009: the ledger held the inn door open (the server NPC's) and locked (the host's);
    // a game back from its reload applied the open door, unlocked it to do so and told the unlock as its player's.
    #[test]
    fn r341_a_just_arrived_games_apply_never_unlocks_the_door_for_everyone() {
        for guard in [true, false] {
            let mut p = Pipe::open(None, 1);
            p.load_guard = guard;
            p.on_change(2, &chg("door", 0xE3A79, 1, 'p', 1), 5.0, Ctx::default());
            p.on_change(1, &chg("lock", 0xE3A79, 1, 'p', 1), 10.0, Ctx::default());
            let seq = p.seq();
            let (o, l) = p.on_change(3, &chg("lock", 0xE3A79, 0, 'p', 1), 33.0, arrived(30.0, seq));
            if guard {
                assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
                assert!(o[0].payload.ends_with(" load"), "{}", o[0].payload);
                assert_eq!(p.get(0, "lock", 0xE3A79).unwrap().value, 1, "the lock stays for everyone");
            } else {
                assert_eq!(p.get(0, "lock", 0xE3A79).unwrap().value, 0, "off: the old fault: {l}");
            }
        }
    }

    #[test]
    fn r341_a_players_own_unlock_is_taken() {
        // a shut locked door, unlocked by a just-arrived player's key: not an apply (the ledger has no open door)
        let mut p = Pipe::open(None, 1);
        p.on_change(1, &chg("lock", 0xE3A79, 1, 'p', 1), 10.0, Ctx::default());
        let seq = p.seq();
        p.on_change(3, &chg("lock", 0xE3A79, 0, 'p', 1), 33.0, arrived(30.0, seq));
        assert_eq!(p.get(0, "lock", 0xE3A79).unwrap().value, 0);
        // an open locked door, unlocked past the window (a key holder may: INTERACTION.md 5)
        let mut p = Pipe::open(None, 1);
        p.on_change(2, &chg("door", 0xE3A79, 1, 'p', 1), 5.0, Ctx::default());
        p.on_change(1, &chg("lock", 0xE3A79, 1, 'p', 1), 10.0, Ctx::default());
        let seq = p.seq();
        p.on_change(3, &chg("lock", 0xE3A79, 0, 'p', 1), 40.0, arrived(30.0, seq));
        assert_eq!(p.get(0, "lock", 0xE3A79).unwrap().value, 0);
    }

    #[test]
    fn r341_the_servers_npc_never_leaves_a_door_open_and_locked() {
        let mut p = Pipe::open(None, 1);
        p.on_change(1, &chg("lock", 0xE3A79, 1, 'p', 1), 10.0, Ctx::default());
        // its key holder opens it: unlocked and open, in that order, every game told both
        let (o, l) = p.set_by_server_npc("door", 0xE3A79, 1, 0, 20.0, 0x133C6, 0x133C6);
        assert_eq!(names(&o), vec![("set", None), ("set", None)], "{l}");
        assert!(o[0].payload.starts_with("lock 000E3A79 0 n") && o[1].payload.starts_with("door 000E3A79 1 n"), "{l}");
        assert_eq!((p.get(0, "lock", 0xE3A79).unwrap().value, p.get(0, "door", 0xE3A79).unwrap().value), (0, 1));
        // and shut behind it (the sim's rule, SK_SIM_DOOR_SHUT): the ledger ends shut
        let (o, _) = p.set_by_server_npc("door", 0xE3A79, 0, 0, 23.0, 0x133C6, 0x133C6);
        assert_eq!(names(&o), vec![("set", None)]);
        assert_eq!(p.get(0, "door", 0xE3A79).unwrap().value, 0);
    }

    #[test]
    fn r271_a_just_arrived_games_stale_save_never_overrides_the_partys_fact() {
        for guard in [true, false] {
            let mut p = Pipe::open(None, 1);
            p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
            p.load_guard = guard;
            let (o, _) = p.on_change(1, &chg("act2", GATE, 1, 'p', 1), 10.0, Ctx::default());
            assert_eq!(names(&o), vec![("set", None)]);
            let seq = p.seq(); // (game #3 comes back into the space at t=30: the ledger at this number)
            let (o, l) = p.on_change(3, &chg("act2", GATE, 0, 's', 1), 33.0, arrived(30.0, seq));
            if guard {
                assert_eq!(names(&o), vec![("deny", Some(3)), ("set", Some(3))], "{l}");
                assert!(o[0].payload.ends_with(" load"), "{}", o[0].payload);
                assert!(o[1].payload.starts_with("act2 000F823B 1 "), "told the ledger's: {}", o[1].payload);
                assert_eq!(p.get(0, "act2", GATE).unwrap().value, 1, "the gate stays up for everyone");
                assert_eq!(p.stats.at_load_refused, 1);
            } else {
                assert_eq!(names(&o), vec![("set", None)], "off: the old fault (the save's closed gate taken for everyone): {l}");
                assert_eq!(p.get(0, "act2", GATE).unwrap().value, 0);
            }
        }
    }

    #[test]
    fn r271_after_arriving_a_players_change_a_newer_fact_and_a_late_script_are_taken() {
        let mut p = Pipe::open(None, 1);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        p.on_change(1, &chg("act2", GATE, 1, 'p', 1), 10.0, Ctx::default());
        let seq = p.seq();
        // a real player closing the gate one second after arriving: a player's change, never the save's
        let (o, l) = p.on_change(3, &chg("act2", GATE, 0, 'p', 1), 31.0, arrived(30.0, seq));
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        // a fact made after it arrived (the host opens it again) is not the guard's: its contradiction goes to the usual rules
        p.on_change(1, &chg("act2", GATE, 1, 'p', 2), 32.0, Ctx::default());
        let (_, l) = p.on_change(3, &chg("act2", GATE, 0, 's', 2), 33.0, arrived(30.0, seq));
        assert!(!l.contains("the save's, not news"), "{l}");
        // a script in that game past the window: news, taken by the usual rules
        let mut q = Pipe::open(None, 1);
        q.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        q.on_change(1, &chg("door", 0xE3A79, 1, 'p', 1), 10.0, Ctx::default());
        let seq = q.seq();
        let (o, l) = q.on_change(3, &chg("door", 0xE3A79, 0, 's', 1), 30.0 + LOAD_WINDOW + 0.1, arrived(30.0, seq));
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        // the same value as the ledger's is a duplicate as before; a class the guard does not cover is untouched
        let (o, _) = q.on_change(3, &chg("door", 0xE3A79, 0, 's', 2), 31.0, arrived(30.0, seq));
        assert_eq!(o[0].payload.split(' ').last(), Some("dup"));
        assert_eq!(q.stats.at_load_refused, 0);
        let (o, l) = q.on_change(3, &chg("furn", 0x1A66B, 0, 's', 3), 31.0, arrived(30.0, q.seq()));
        assert!(!l.contains("the save's"), "{l} {:?}", names(&o));
    }

    #[test]
    fn r271_a_late_joiner_a_reconnect_and_a_restarted_server_are_guarded_the_same() {
        let dir = std::env::temp_dir().join(format!("sk-statepipe-r271-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        let _ = std::fs::remove_file(&f);
        {
            let mut p = Pipe::open(Some(f.clone()), 1);
            p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
            p.on_change(1, &chg("act2", GATE, 1, 'p', 1), 10.0, Ctx::default());
            p.on_change(1, &chg("lock", 0x1F1E5, 0, 'p', 2), 11.0, Ctx::default());
            // a late joiner: its first space is its arrival; its save's locked door and closed gate are refused
            let seq = p.seq();
            let (o, _) = p.on_change(4, &chg("lock", 0x1F1E5, 1, 's', 1), 52.0, arrived(50.0, seq));
            assert_eq!(o[0].payload.split(' ').last(), Some("load"));
            // a reconnect: arriving again starts a new window (its save may have been reloaded); the first one's has passed
            let (o, l) = p.on_change(4, &chg("act2", GATE, 0, 's', 2), 50.0 + LOAD_WINDOW + 30.0, arrived(50.0, seq));
            assert_eq!(names(&o), vec![("set", None)], "past the first window: news: {l}");
            p.on_change(1, &chg("act2", GATE, 1, 'p', 3), 90.0, Ctx::default());
            let seq = p.seq();
            let (o, _) = p.on_change(4, &chg("act2", GATE, 0, 's', 3), 102.0, arrived(100.0, seq));
            assert_eq!(o[0].payload.split(' ').last(), Some("load"), "the reconnect's own window");
        }
        // a restarted server: the restored facts predate every game's arrival (its clock starts over; the sequence numbers go on)
        let mut p = Pipe::open(Some(f.clone()), 2);
        p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
        let seq = p.seq();
        assert!(seq >= 3, "restored sequence {seq}");
        let (o, l) = p.on_change(2, &chg("act2", GATE, 0, 's', 1), 4.0, arrived(1.5, seq));
        assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "{l}");
        assert_eq!(p.get(0, "act2", GATE).unwrap().value, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // (mq-run round 286) the settle rule: batch-1202-1033 2bfe5bbf, Karthspire's drawbridge 0004EFBA (11.333 s to lower). Bjorn's game
    // opened it, then 6.3 s later its door sink read it mid-animation and told it shut (no causer); the games relayed it back and forth.
    const BRIDGE: u32 = 0x4EFBA;

    #[test]
    fn r286_the_settle_table_is_built_in_and_a_ref_not_in_it_gets_the_class_default() {
        assert!((act2_settle(BRIDGE) - (11.333 + ACT2_SETTLE_MARGIN)).abs() < 1e-9);
        assert!((act2_settle(0x945B8) - (3.333 + ACT2_SETTLE_MARGIN)).abs() < 1e-9, "Helgen's bridge");
        assert_eq!(act2_settle(0xF823B), ACT2_SETTLE_DEFAULT, "not in the table");
    }

    #[test]
    fn r286_a_slow_two_state_object_is_one_fact_while_it_moves_on_and_off() {
        for on in [true, false] {
            let mut p = Pipe::open(None, 1);
            p.world_strict = false; // (r508: the pre-strict rules for causer-less world reports, SK_WORLD_STRICT=0)
            p.act2_settle = on;
            let (o, _) = p.on_change(2, &chg("act2", BRIDGE, 1, 's', 1), 45.283, Ctx::default());
            assert_eq!(names(&o), vec![("set", None)]);
            // the others' games read it open as told: duplicates
            for g in [1u16, 3] {
                let (o, _) = p.on_change(g, &chg("act2", BRIDGE, 1, 's', 1), 45.4, Ctx::default());
                assert_eq!(o[0].payload.split(' ').last(), Some("dup"));
            }
            // the opener's mid-animation read, 6.3 s later
            let (o, l) = p.on_change(2, &chg("act2", BRIDGE, 0, 's', 2), 51.599, Ctx::default());
            if on {
                assert_eq!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "{l}");
                assert!(o[0].payload.ends_with(" settle"), "{}", o[0].payload);
                assert!(o[1].payload.starts_with("act2 0004EFBA 1 "), "told the ledger's: {}", o[1].payload);
                assert_eq!(p.get(0, "act2", BRIDGE).unwrap().value, 1);
                assert_eq!(p.stats.settle_refused, 1);
                assert_eq!(p.stats.accepted, 1, "exactly one fact");
            } else {
                assert_ne!(names(&o), vec![("deny", Some(2)), ("set", Some(2))], "off: the old rule takes or witnesses the flap: {l}");
            }
        }
    }

    #[test]
    fn r286_a_player_a_settled_object_a_restart_and_a_late_joiner_go_to_the_usual_rules() {
        let mut p = Pipe::open(None, 1);
        p.on_change(2, &chg("act2", BRIDGE, 1, 's', 1), 10.0, Ctx::default());
        // a player's own pull is never a mid-animation read
        let (o, l) = p.on_change(1, &chg("act2", BRIDGE, 0, 'p', 1), 12.0, Ctx::default());
        assert_eq!(names(&o), vec![("set", None)], "{l}");
        // past its settle time a causer-less change is news again (to the witness rule)
        let mut q = Pipe::open(None, 1);
        q.on_change(2, &chg("act2", 0x945B8, 1, 'p', 1), 10.0, Ctx::default());
        let (_, l) = q.on_change(3, &chg("act2", 0x945B8, 0, 's', 1), 10.0 + act2_settle(0x945B8) + 0.1, Ctx::default());
        assert!(!l.contains("settle"), "{l}");
        assert_eq!(q.stats.settle_refused, 0);
        // a restarted server: the restored fact has no time in this run; a late joiner is the at-load guard's, not this rule's
        let dir = std::env::temp_dir().join(format!("sk-statepipe-r286-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("state.txt");
        let _ = std::fs::remove_file(&f);
        {
            let mut a = Pipe::open(Some(f.clone()), 1);
            a.on_change(2, &chg("act2", BRIDGE, 1, 'p', 1), 500.0, Ctx::default());
        }
        let mut b = Pipe::open(Some(f.clone()), 2);
        let (_, l) = b.on_change(3, &chg("act2", BRIDGE, 0, 's', 1), 2.0, Ctx::default());
        assert!(!l.contains("within its"), "{l}");
        assert_eq!(b.stats.settle_refused, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod act2_vm_tests {
    //! mq-run round 324 (`SK_ACT2_VM_OWNS`): a two-state activator the server's VM set (`Pipe::set_vm_owned`).
    use super::*;

    const GATE: u32 = 0x0003B9F1;

    fn chg(v: i32, cause: char, oseq: u32) -> String {
        format!("act2 {GATE:08X} {v} {cause} 00000000 000371DE 000371DE {oseq}")
    }

    #[test]
    fn a_report_with_no_players_use_never_changes_a_vm_driven_activator() {
        let mut p = Pipe::open(None, 1);
        p.once = false; // (r918) this test makes one claim again under each rule in turn: the answered-once gate is not its subject
        let (o, l) = p.set_vm_owned(GATE, 1, 10.0, 0x371DE, 0x371DE);
        assert!(o.len() == 1 && o[0].to.is_none() && o[0].name == "set" && o[0].payload.starts_with(&format!("act2 {GATE:08X} 1 a ")), "{o:?}");
        assert!(!l.is_empty() && p.vm_owns(GATE));
        // well past the class's hold (20 s) and any settle time: a scan's reading, a script's, an NPC's
        for (k, cause) in ['s', 'r', 'n'].into_iter().enumerate() {
            let (o, l) = p.on_change(2, &chg(0, cause, k as u32 + 1), 500.0 + k as f64, Ctx::default());
            assert!(o.iter().all(|x| x.to == Some(2)) && o.iter().any(|x| x.name == "deny"), "({cause}) to the reporter alone: {o:?}");
            assert!(o.iter().any(|x| x.name == "set" && x.payload.starts_with(&format!("act2 {GATE:08X} 1 "))), "({cause}) told the server's: {o:?}");
            assert_eq!(l.is_empty(), k > 0, "logged once for this value: {l}");
            assert_eq!(p.get(0, "act2", GATE).unwrap().value, 1);
        }
        assert_eq!(p.authority_over("act2", GATE, 0, '0', 5000.0), Some(1));
        assert_eq!(p.authority_over("act2", GATE, 0, 'p', 5000.0), None);
        // the same value is no refusal; a player's own use after the hold is taken as any other
        let (o, _) = p.on_change(3, &chg(1, 's', 1), 510.0, Ctx::default());
        assert!(o.iter().any(|x| x.name == "deny" && x.payload.ends_with(" dup")) && !o.iter().any(|x| x.payload.ends_with(" server")), "the pipe's duplicate, as for any fact: {o:?}");
        let (o, l) = p.on_change(3, &chg(0, 'p', 2), 520.0, Ctx::default());
        assert_eq!(p.get(0, "act2", GATE).unwrap().value, 0, "a player's use: {o:?} {l}");
        // a joining game is told the ledger's state
        assert!(p.replay().iter().any(|x| x.payload.starts_with(&format!("act2 {GATE:08X} 0 "))));
        // an activator the VM never set: (r508, world_strict) a causer-less change is never taken from a game; off, as before
        p.on_change(2, "act2 000945B8 1 s 00000000 000371DE 000371DE 1", 530.0, Ctx::default());
        assert_eq!(p.get(0, "act2", 0x945B8).map(|e| e.value), if p.world_strict { None } else { Some(1) });
    }
}
