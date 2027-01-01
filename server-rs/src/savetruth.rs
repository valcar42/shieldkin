//! (r879, 12-20) THE RULE for category 1 of docs/ROADMAP.md, "each player's save is its own truth": every game loads its OWN copy of a
//! checkpoint (host.ess, Bjorn.ess, Freya.ess), and those saves disagree (build 456e's canary: Hilde 00035534 in her house in two saves,
//! outside in the host's; r875). Whatever a save carries that the party shares is the SERVER'S, never a save's:
//!
//! 1. At a game's join and after every load (`loaded`), the server's value of every shared kind is told to that game by the existing
//!    pipe for it (`Kind::pipe`): the game is made to match. Nothing is asked of the game first.
//! 2. A game's report that differs from the server's value is answered with the server's value ONCE (per game, per subject, per value
//!    reported, until that game's next load), never adopted, never looped: a modified or confused game that says it again is not told
//!    again and changes nothing (`Answers::answer`).
//! 3. Where the server has no value of its own for a reported subject, the report is still not adopted (`Verdict::NoServerValue`): the
//!    data's placed value is the server's when it has one; a caller with neither logs and drops the report.
//!
//! The seeding side (savefile.rs `Seeds::split`): the subjects the start saves disagree on are known at the seed, and owed to every game
//! at its load without waiting for its report (`Answers::seed_split`, `owed_at_load`). Their value is the server's (the vote, or the
//! checkpoint's server_world.txt), never the loading game's save.
//!
//! This is the one place the rule lives; main.rs calls it for every kind (r875's SK_KEPT_SERVER_PLACE and SK_KEPT_DISABLED_PUSH are now
//! two callers of `answer`). `SK_SAVE_TRUTH=0` turns the rule off (before r879: r875's global once-ever set, the seed's split not owed).
//! Pure logic here; tests/r879_three_saves.rs runs three fake games from three different saves against it until every game matches.
use std::collections::{BTreeMap, BTreeSet};

/// `SK_SAVE_TRUTH` (default on; 0: off). (r879, 12-20)
pub fn on() -> bool {
    std::env::var("SK_SAVE_TRUTH").map_or(true, |v| v.trim() != "0") // (r879, 12-20)
}

/// (r879, 12-20) `SK_SAVE_SPLIT_OWED` (default on; 0: off): an NPC the start saves disagree on (savefile.rs `Seeds::split`) is the
/// server's at its own place from the start: told to every game at its load (the puppet list + `shieldkin.npc place`, while no player's
/// game has that place attached), and a game's report of it in that game's own space never becomes its kept place (the server's place
/// does). Off: r875's answer on a report only, and a report's place kept when it was in the reporter's space (Hilde outside).
pub fn split_owed_on() -> bool {
    std::env::var("SK_SAVE_SPLIT_OWED").map_or(true, |v| v.trim() != "0") // (r879, 12-20)
}

/// (r879, 12-20) `SK_RETELL_ALL_KINDS` (default on; 0: off): a game's `loaded` is answered with every kind's pipe (`Kind::pipe`), not
/// only retell.rs's six: also the state pipe's ledger (doors, locks, enables, items), the facts (deaths), the arbitration's taken
/// items, the clock (time, date, weather) and the server's puppet list and places. Each is idempotent in the game. Off: r670's six,
/// the rest left to the client's own re-apply (which a game that lost it, or a modified one, does not do).
pub fn retell_all_on() -> bool {
    std::env::var("SK_RETELL_ALL_KINDS").map_or(true, |v| v.trim() != "0") // (r879, 12-20)
}

/// (r881, 12-20) `SK_KEPT_PLACED_FIRST` (default on; 0: off): an NPC no server driver runs, reported by a game, is kept at the server's
/// place (the story's, else the world data's, which a seed's vote has already set), never at the reporter's save's place; a game's place
/// is used only for an NPC the data does not place (a runtime spawn). tools/test/save_truth_wire.py: three saves of Hilde, kept at the
/// first reporter's (Bjorn's) spot and told to every game. Off: r879's rule, the server's place first for the seed's split NPCs only.
pub fn placed_first_on() -> bool {
    std::env::var("SK_KEPT_PLACED_FIRST").map_or(true, |v| v.trim() != "0") // (r881, 12-20)
}

/// (r883, 12-20) `SK_PLACED_OPEN_ANSWERED` (default on; 0: off): a door's open state is the server's from its data when nothing has moved
/// it: the ledger's `act2` or `door` fact, the world store's accepted state, a script of the server's, else the door's placed state (the
/// catalogue's `*-doors.json` record flags, sk-papyrus `placed_door_open`). A game's causer-less SetOpen (a save's load) that differs is
/// answered with it once per load (world.rs `put_back_once`, cleared at the game's `loaded`). save_truth_wire.py's `open 0010757B` GAP:
/// the server said "no value for it (none in the data)" and refused Helgen's keep gate without answering. Off: r881's (no placed value).
pub fn placed_open_on() -> bool {
    std::env::var("SK_PLACED_OPEN_ANSWERED").map_or(true, |v| v.trim() != "0") // (r883, 12-20)
}

/// (r883, 12-20) `SK_KINDS_DIGEST` (default on; 0: off): after a game's load the server ASKS it for the subjects it holds a value of
/// that no game reports on the wire (`ask`: each ledger lock, each placed locked door, the clock); the game answers what its engine shows
/// (`have`, client StatePipe.cpp `SaveTruth`, ShieldKin.ini KindsDigest); each answer goes through `Answers::answer` and the differing ones
/// are told back once per load (`tell`; the clock by its own pipe). save_truth_wire.py's `lock` and `clock` GAP lines. Off: the load's
/// re-tell only (a game's own differing lock or clock never seen).
pub fn kinds_digest_on() -> bool {
    std::env::var("SK_KINDS_DIGEST").map_or(true, |v| v.trim() != "0") // (r883, 12-20)
}

/// (r1102, 12-28) `SK_KINDS_DIGEST_DOORS` (default on; 0: off): the kinds digest asks for the swinging doors' open state too. A game says nothing
/// of a door it finds open at a load ("the save's, not told", client StatePipe.cpp), so where the ledger has no fact of it (a start with no
/// state.txt) one game's open door was never compared with the server's placed one. Asked with the locks after a load, and again for the
/// doors of a cell the game comes to (`near`), which were not in its memory then. The client answers `open` since r883.
pub fn digest_doors_on() -> bool {
    std::env::var("SK_KINDS_DIGEST_DOORS").map_or(true, |v| v.trim() != "0") // (r1102, 12-28)
}

/// (r1102) Which doors a game is asked about, and when: all at a load, a cell's as the game comes to it, once per game, cell and load.
#[derive(Debug, Default)]
pub struct DoorAsks {
    /// cell -> its swinging doors
    pub by_cell: BTreeMap<u32, Vec<u32>>,
    asked: BTreeSet<(u16, u32)>,
}

impl DoorAsks {
    /// `doors`: (door, the cell its facts are filed under).
    pub fn new(doors: &[(u32, u32)]) -> DoorAsks {
        let mut by_cell: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for &(d, c) in doors {
            by_cell.entry(c).or_default().push(d);
        }
        DoorAsks { by_cell, asked: BTreeSet::new() }
    }

    /// The game loaded a save: every door is asked of it now, and each cell's again as it comes there.
    pub fn at_load(&mut self, game: u16) -> Vec<u32> {
        self.asked.retain(|a| a.0 != game);
        self.by_cell.values().flatten().copied().collect()
    }

    /// The game attached `cell` (0: none).
    pub fn at_cell(&mut self, game: u16, cell: u32) -> Vec<u32> {
        match self.by_cell.get(&cell) {
            Some(d) if cell != 0 && self.asked.insert((game, cell)) => d.clone(),
            _ => Vec::new(),
        }
    }
}

/// (r883) The kinds digest's namespace: `ask` (server), `have` (game), `tell` (server).
pub const NS: &str = "shieldkin.savetruth";

/// (r883) One subject's line: `<kind> <FORM> <value>` (`clock <value>`), `;`-joined on the wire. The value None: an `ask` line.
pub fn line(kind: Kind, form: u32, v: Option<&Val>) -> String {
    let v = v.map(|v| match v {
        Val::Bool(b) => format!(" {}", *b as u8),
        Val::Int(i) => format!(" {i}"),
        Val::Place(s, p) => format!(" {s:08X} {:.0} {:.0} {:.0}", p[0], p[1], p[2]),
    });
    if kind == Kind::Clock {
        format!("clock{}", v.unwrap_or_default())
    } else {
        format!("{} {form:08X}{}", kind.word(), v.unwrap_or_default())
    }
}

/// (r883) A `have` or `tell` payload's lines, each (kind, subject, value); malformed lines are skipped.
pub fn parse_lines(payload: &str) -> Vec<(Kind, u32, Val)> {
    let mut out = Vec::new();
    for l in payload.split(';') {
        let w: Vec<&str> = l.split_whitespace().collect();
        let Some(k) = w.first().and_then(|k| Kind::parse(k)) else { continue };
        let (f, rest) = if k == Kind::Clock { (Some(0), w.get(1..).unwrap_or(&[])) } else { (w.get(1).and_then(|f| u32::from_str_radix(f, 16).ok()), w.get(2..).unwrap_or(&[])) };
        if let (Some(f), Some(v)) = (f, Val::parse(k, rest)) {
            out.push((k, f, v));
        }
    }
    out
}

/// Every shared kind a save carries. A new kind needs a variant and its pipe (the tests walk `ALL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// an NPC's space and position
    NpcPlace,
    /// an NPC enabled or disabled
    NpcEnable,
    /// an NPC dead or alive
    NpcDeath,
    /// (r912, seatdata.rs) the furniture an NPC is in (0: none): the server's `furn` fact, never a save's
    NpcSeat,
    /// a door's or a two-state activator's open state
    ObjectOpen,
    /// a lock
    ObjectLock,
    /// a non-actor reference enabled or disabled
    ObjectEnable,
    /// a container's contents (an item taken from it)
    Container,
    /// a loose item in the world (taken or there)
    WorldItem,
    /// a quest's stage
    QuestStage,
    /// a quest's objective shown or done
    Objective,
    /// a map marker discovered
    Marker,
    /// the game's days passed (the clock) and its time scale
    Clock,
}

impl Kind {
    pub const ALL: [Kind; 13] = [
        Kind::NpcPlace,
        Kind::NpcEnable,
        Kind::NpcDeath,
        Kind::NpcSeat,
        Kind::ObjectOpen,
        Kind::ObjectLock,
        Kind::ObjectEnable,
        Kind::Container,
        Kind::WorldItem,
        Kind::QuestStage,
        Kind::Objective,
        Kind::Marker,
        Kind::Clock,
    ];

    pub fn word(self) -> &'static str {
        match self {
            Kind::NpcPlace => "npc-place",
            Kind::NpcEnable => "npc-enable",
            Kind::NpcDeath => "npc-death",
            Kind::NpcSeat => "npc-seat",
            Kind::ObjectOpen => "open",
            Kind::ObjectLock => "lock",
            Kind::ObjectEnable => "enable",
            Kind::Container => "container",
            Kind::WorldItem => "item",
            Kind::QuestStage => "stage",
            Kind::Objective => "objective",
            Kind::Marker => "marker",
            Kind::Clock => "clock",
        }
    }

    pub fn parse(w: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.word() == w)
    }

    /// The existing pipe that tells a game the server's value (at its join, and again after its load: main.rs `flush_retell`).
    pub fn pipe(self) -> &'static str {
        match self {
            Kind::NpcPlace => "puppet list + shieldkin.npc place (client AwayAtServer)",
            Kind::NpcEnable => "story push_disable / the record's engine commands",
            Kind::NpcDeath => "facts replay (shieldkin.death) + state pipe deaths",
            Kind::NpcSeat => "state pipe replay (shieldkin.state set furn) + the NPC stream's furniture field",
            Kind::ObjectOpen | Kind::ObjectLock | Kind::ObjectEnable => "state pipe replay (shieldkin.state set) + shared world replay",
            Kind::Container | Kind::WorldItem => "arbitration snapshot (taken) + state pipe items",
            Kind::QuestStage => "ledger quest_stage",
            Kind::Objective => "story objective calls",
            Kind::Marker => "grants join_calls (map markers)",
            Kind::Clock => "clock on_join (time, date, weather)",
        }
    }
}

/// A value of a shared subject, as the server and a fake game hold it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Val {
    Bool(bool),
    Int(i64),
    /// (space, position)
    Place(u32, [f32; 3]),
}

/// Two places closer than this in one space are the same place (savefile.rs's own 256: a save's medoid against another's).
pub const SAME_PLACE: f32 = 256.0;

impl Val {
    /// Whether a report agrees with the server's value (a place within `SAME_PLACE` in the same space).
    pub fn agrees(&self, server: &Val) -> bool {
        match (self, server) {
            (Val::Place(s, p), Val::Place(t, q)) => s == t && ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)) <= SAME_PLACE * SAME_PLACE,
            (a, b) => a == b,
        }
    }

    fn key(&self) -> String {
        match self {
            Val::Bool(b) => format!("{}", *b as u8),
            Val::Int(i) => format!("{i}"),
            Val::Place(s, p) => format!("{s:08X}@{:.0},{:.0}", (p[0] / SAME_PLACE).floor(), (p[1] / SAME_PLACE).floor()),
        }
    }

    /// `1`/`0`, an integer, or `SPACE x y z` (hex space).
    pub fn parse(kind: Kind, w: &[&str]) -> Option<Val> {
        match kind {
            Kind::NpcPlace => {
                let s = u32::from_str_radix(w.first()?, 16).ok()?;
                let n: Vec<f32> = w.get(1..4)?.iter().filter_map(|v| v.parse().ok()).collect();
                (n.len() == 3).then(|| Val::Place(s, [n[0], n[1], n[2]]))
            }
            Kind::QuestStage | Kind::Clock | Kind::Container => w.first()?.parse().ok().map(Val::Int),
            // (r912) the furniture's form, hex (0: in none)
            Kind::NpcSeat => u32::from_str_radix(w.first()?, 16).ok().map(|f| Val::Int(f as i64)),
            _ => match *w.first()? {
                "1" | "true" => Some(Val::Bool(true)),
                "0" | "false" => Some(Val::Bool(false)),
                _ => None,
            },
        }
    }
}

/// What the server does with one report.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// The game has the server's value: nothing to say.
    Agrees,
    /// The game differs: tell it the server's value (this once). The report is not adopted.
    Tell(Val),
    /// Told already since this game's last load: say nothing more (no loop). Not adopted.
    Told,
    /// The server has no value for it: not adopted; the caller logs and drops it.
    NoServerValue,
}

/// The once-per-load ledger of what each game was told, and the subjects the start saves split on.
#[derive(Debug, Default)]
pub struct Answers {
    /// (game, kind, subject, reported value's key): told since that game's last load
    told: BTreeSet<(u16, Kind, u32, String)>,
    /// (kind, subject) the start saves disagree on: owed to every game at its load
    split: BTreeSet<(Kind, u32)>,
    /// counts: tells sent, repeats kept quiet, reports with no server value; never an adoption
    pub tells: u64,
    pub quiet: u64,
    pub no_value: u64,
}

impl Answers {
    /// The seed's split subjects (savefile.rs `Seeds::split`, the quests' disagreements): told at every game's load unasked.
    pub fn seed_split(&mut self, kind: Kind, forms: impl IntoIterator<Item = u32>) {
        self.split.extend(forms.into_iter().map(|f| (kind, f)));
    }

    pub fn split(&self) -> &BTreeSet<(Kind, u32)> {
        &self.split
    }

    /// The split subjects of one kind (main.rs tells them through the kind's pipe at the load).
    pub fn owed_at_load(&self, kind: Kind) -> Vec<u32> {
        self.split.iter().filter(|(k, _)| *k == kind).map(|&(_, f)| f).collect()
    }

    /// THE RULE: a game's report of `kind`/`form` is `reported`; the server's value is `server`.
    pub fn answer(&mut self, game: u16, kind: Kind, form: u32, reported: &Val, server: Option<&Val>) -> Verdict {
        let Some(server) = server else {
            self.no_value += 1;
            return Verdict::NoServerValue;
        };
        if reported.agrees(server) {
            return Verdict::Agrees;
        }
        if self.told.insert((game, kind, form, reported.key())) {
            self.tells += 1;
            Verdict::Tell(*server)
        } else {
            self.quiet += 1;
            Verdict::Told
        }
    }

    /// The game loaded a save: the save may have put every value back, so each is owed once more.
    pub fn loaded(&mut self, game: u16) {
        self.told.retain(|t| t.0 != game);
    }

    /// The game left for good.
    pub fn left(&mut self, game: u16) {
        self.loaded(game);
    }
}

/// A fake game's save (the harness piece r877 asked for: a sim's fake game sends none of story/death/seat/grants): its claim of every
/// shared subject, read from a text file one line each, `<kind> <form hex> <value...>` (`#` comments), e.g.
/// `npc-place 00035534 0001CB84 -120 340 0`, `stage 0003372B 160`, `npc-death 0001A67C 1`, `open 0010757B 1`, `clock 3`.
/// The sim game's `--save-claims FILE` sends these as its reports after its load (simgame/claims.rs); tests use them as games.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SaveClaims {
    pub vals: BTreeMap<(Kind, u32), Val>,
}

impl SaveClaims {
    pub fn parse(text: &str) -> Result<SaveClaims, String> {
        let mut vals = BTreeMap::new();
        for (n, l) in text.lines().enumerate() {
            let l = l.split('#').next().unwrap_or("").trim();
            if l.is_empty() {
                continue;
            }
            let w: Vec<&str> = l.split_whitespace().collect();
            let kind = Kind::parse(w[0]).ok_or_else(|| format!("line {}: unknown kind {}", n + 1, w[0]))?;
            let (form, rest) = if kind == Kind::Clock { (0, &w[1..]) } else { (w.get(1).and_then(|f| u32::from_str_radix(f, 16).ok()).ok_or_else(|| format!("line {}: no form", n + 1))?, &w[2..]) };
            let v = Val::parse(kind, rest).ok_or_else(|| format!("line {}: bad value", n + 1))?;
            vals.insert((kind, form), v);
        }
        Ok(SaveClaims { vals })
    }

    /// The vote of several saves, per subject: the value most saves hold (ties: the first save's), as savefile.rs's seed does; and the
    /// subjects they disagree on.
    pub fn vote(saves: &[SaveClaims]) -> (SaveClaims, BTreeSet<(Kind, u32)>) {
        let keys: BTreeSet<(Kind, u32)> = saves.iter().flat_map(|s| s.vals.keys().copied()).collect();
        let mut out = SaveClaims::default();
        let mut split = BTreeSet::new();
        for k in keys {
            let each: Vec<Val> = saves.iter().filter_map(|s| s.vals.get(&k).copied()).collect();
            let best = each.iter().max_by_key(|v| (each.iter().filter(|w| w.agrees(v)).count(), std::cmp::Reverse(each.iter().position(|w| w == *v)))).copied();
            if each.len() != saves.len() || each.iter().any(|v| best.is_some_and(|b| !v.agrees(&b))) {
                split.insert(k);
            }
            if let Some(b) = best {
                out.vals.insert(k, b);
            }
        }
        (out, split)
    }
}

impl SaveClaims {
    /// The reports a real game sends of what its loaded save holds, as wire messages (the sim game's `--save-claims`, after its
    /// `loaded`): each NPC's place (and death) in an NPC batch of its space, each quest's stage, each door's open state (a causer-less
    /// `SetOpen`: a save's load, which SK_WORLD_STRICT refuses). Returned with the kinds no game reports on the wire (the lock, a
    /// reference's enable, containers, items, objectives, markers, the clock: the server only tells those).
    pub fn reports(&self, me: u16) -> (Vec<Vec<u8>>, Vec<Kind>) {
        let mut out = Vec::new();
        let mut silent = BTreeSet::new();
        for (&(k, f), v) in &self.vals {
            match (k, v) {
                (Kind::NpcPlace, Val::Place(space, pos)) => {
                    let dead = matches!(self.vals.get(&(Kind::NpcDeath, f)), Some(Val::Bool(true)));
                    let flags = if dead { crate::net::npc_flag::DEAD } else { 0 };
                    out.push(crate::simhost::encode_npc_batch(0, *space, &[(f, *pos, 0.0, flags, 0)]));
                }
                (Kind::QuestStage, Val::Int(st)) => out.push(crate::net::quest_stage(f, *st as u16, 0)),
                (Kind::ObjectOpen, Val::Bool(o)) => out.push(crate::world::encode(me, "SetOpen", &format!("{f:08X} {} ?", *o as u8))),
                // (r912) the save has the NPC in a furniture: the engine's causer-less `furn` change after the load (the state pipe's
                // `chg`: class, subject, value, cause s, no causer, space and cell unknown here, the game's own sequence number)
                (Kind::NpcSeat, Val::Int(seat)) => out.push(crate::coop::encode_ns(crate::statepipe::NS, "chg", &format!("furn {f:08X} {seat} s 00000000 00000000 00000000 {}", out.len() + 1))),
                (Kind::NpcDeath, _) => {}
                _ => {
                    silent.insert(k);
                }
            }
        }
        (out, silent.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HILDE: u32 = 0x0003_5534;

    #[test]
    fn a_differing_report_is_told_once_per_load_never_adopted() {
        let mut a = Answers::default();
        let server = Val::Place(0x0001_CB84, [0.0, 0.0, 0.0]);
        let outside = Val::Place(0x3C, [1.0, 2.0, 3.0]);
        assert_eq!(a.answer(1, Kind::NpcPlace, HILDE, &outside, Some(&server)), Verdict::Tell(server));
        for _ in 0..50 {
            assert_eq!(a.answer(1, Kind::NpcPlace, HILDE, &outside, Some(&server)), Verdict::Told, "no loop");
        }
        assert_eq!(a.answer(2, Kind::NpcPlace, HILDE, &outside, Some(&server)), Verdict::Tell(server), "each game is told");
        a.loaded(1);
        assert_eq!(a.answer(1, Kind::NpcPlace, HILDE, &outside, Some(&server)), Verdict::Tell(server), "a load owes it again");
        assert_eq!(a.answer(1, Kind::NpcPlace, HILDE, &Val::Place(0x0001_CB84, [100.0, 0.0, 0.0]), Some(&server)), Verdict::Agrees);
        assert_eq!(a.answer(1, Kind::Marker, 7, &Val::Bool(true), None), Verdict::NoServerValue);
        assert_eq!((a.tells, a.quiet, a.no_value), (3, 50, 1));
    }

    #[test]
    fn the_kinds_digest_lines_round_trip() {
        let ask = [line(Kind::ObjectLock, 0x000A_9D96, None), line(Kind::Clock, 0, None)].join(";");
        assert_eq!(ask, "lock 000A9D96;clock");
        let have = [line(Kind::ObjectLock, 0x000A_9D96, Some(&Val::Bool(false))), line(Kind::Clock, 0, Some(&Val::Int(9))), "bogus 1".into()].join(";");
        assert_eq!(parse_lines(&have), vec![(Kind::ObjectLock, 0x000A_9D96, Val::Bool(false)), (Kind::Clock, 0, Val::Int(9))]);
    }

    #[test]
    fn every_kind_has_a_word_and_a_pipe() {
        for k in Kind::ALL {
            assert_eq!(Kind::parse(k.word()), Some(k));
            assert!(!k.pipe().is_empty());
        }
    }

    #[test]
    fn claims_parse_and_vote() {
        let a = SaveClaims::parse("npc-place 00035534 0001CB84 0 0 0\nstage 0003372B 160\nclock 3 # days\n").unwrap();
        let b = SaveClaims::parse("npc-place 00035534 0001CB84 10 0 0\nstage 0003372B 160\nclock 3\n").unwrap();
        let c = SaveClaims::parse("npc-place 00035534 0000003C 5000 0 0\nstage 0003372B 150\nclock 4\n").unwrap();
        let (v, split) = SaveClaims::vote(&[a, b, c]);
        assert_eq!(v.vals[&(Kind::QuestStage, 0x0003_372B)], Val::Int(160));
        assert!(matches!(v.vals[&(Kind::NpcPlace, HILDE)], Val::Place(0x0001_CB84, _)), "two saves have her house");
        assert!(split.contains(&(Kind::NpcPlace, HILDE)) && split.contains(&(Kind::Clock, 0)));
        assert!(SaveClaims::parse("bogus 1 2").is_err());
    }

    #[test]
    fn a_fake_games_save_goes_on_the_wire_as_a_real_games_reports() {
        let c = SaveClaims::parse("npc-place 00035534 0000003C 2400 -500 0\nnpc-death 00035534 1\nstage 0003372B 150\nopen 0010757B 0\nmarker 000162A4 1\n").unwrap();
        let (msgs, silent) = c.reports(2);
        assert_eq!(msgs.len(), 3, "a batch, a stage, a SetOpen");
        // (r912) a save's seat goes as the state pipe's causer-less `furn` change, the furniture's form as the value
        let seat = SaveClaims::parse("npc-seat 000380B3 000654ED\n").unwrap();
        assert_eq!(seat.vals[&(Kind::NpcSeat, 0x0003_80B3)], Val::Int(0x0006_54ED));
        let (m, seat_silent) = seat.reports(2);
        assert!(seat_silent.is_empty() && m.len() == 1);
        let e = crate::world::decode(&m[0]).expect("a namespaced event");
        assert_eq!((e.ns.as_str(), e.name.as_str()), (crate::statepipe::NS, "chg"));
        let c = crate::statepipe::parse_change(&e.payload).expect("a state pipe change");
        assert_eq!((c.cls.as_str(), c.subject, c.value, c.cause), ("furn", 0x0003_80B3, 0x0006_54ED, 's'));
        let b = crate::net::Batch::decode(&msgs[0]).expect("an NPC batch");
        assert!(b.entries().iter().any(|e| e.form_id == HILDE));
        assert!(msgs.iter().any(|m| crate::net::decode_quest_stage(m) == Some((0x0003_372B, 150, 0))), "the stage report");
        assert_eq!(silent, vec![Kind::Marker]);
    }
}
