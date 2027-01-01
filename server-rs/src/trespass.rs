//! (r897, `SK_SERVER_TRESPASS`) The server judges trespass (docs/re/CRIME.md 3b): the place test 0x140273CA0 on the player's cell
//! (data/trespass.txt, tools/re/trespass_export.py), the warner the engine's detection reaction 0x140681350 picks (0x140680680: an
//! NPC that detects a trespassing player and is not already warning; the reactions before it, 0x1406803D0 guard arrest, 0x140680300
//! hostile, 0x1406806E0 assist, 0x140680230 attack on sight, 0x140680960, 0x140680A10 warn-to-leave, take it first), the warning
//! package (sk_sim `TrespassWarn`, 0x140690220), and TrespassAlarm (0x1405E7C80): the owner actor's crime faction's trespass gold on
//! the trespasser alone (the owner's decision 2026-11-01). Every game is told the same (`crime trespass ...`); a game's own trespass
//! gold is refused (crime.rs `evidence_with`: non-violent gold is the server's) and the client blocks its engine's TrespassAlarm
//! (`[Experimental] BlockTrespassAlarm`, default 1).
//!
//! Not judged (counted, never guessed): an exterior (no warner placed by the server outdoors yet), a warner that a reaction before the
//! warning would take (a guard while the player has a bounty with its crime faction: the arrest; one in a fight with the party), a
//! warn-to-leave cell's owner (0x140680A10: 0x1402768C0 not read). Named gaps: the player's favour table (+0xA60, 0x1406D6CF0: a
//! "can be owner" faction the player did a favour for lets it in; the server has none, so empty) and the relationship with an NPC
//! owner (0x140355810) taken as none; the lockpick paths (0x1406DE310, 0x1405EBDA0: unlocking an owned lock seen is TrespassAlarm at
//! once) not ported; the warner does not walk to the player (the step runs only within 500).
//!
//! (r898, `SK_TRESPASS_OWNER_LOCK`) The day gate. The place test's bit 6 of the cell's flags (+0x40) is not the record's "hand changed"
//! at run time: 0x140277600 sets or clears it, and its only caller, 0x140155060(teleport, door, unlocked), runs when a door with a lock
//! and a teleport is unlocked (1) or locked (0) BY ITS OWNER: 0x14064A520 / 0x14064A5D0 (an actor that owns the door, 0x1402B8650,
//! unlocks / locks it), reached from the LockDoors / UnlockDoors procedure 0x140424EA0 (a Sleep package's LockDoors; a Sandbox's or
//! Eat's UnlockDoors; the warn-before-locking branch unlocks), from a package with PKDT flag 0x40 when it is set (0x1405E38D0, from
//! 0x14064B500) or 0x80 (0x1405E3990), and Papyrus Lock(abLock, abAsOwner = true) (0x1409CF2B0) and the console's lock / unlock
//! (0x14030D160 / 0x14030D2C0). It is set on the door's own cell and its teleport's cell, each only if owned, and saved (change flag 2).
//! A lockpick unlocks the door but never sets it (0x1406DE310). So a shop is free while its owner's day package has its doors
//! unlocked and off limits once its Sleep package locked them; a cell no owner's package has unlocked yet (no record sets 0x40) is
//! off limits. The server knows the bit only from what its own sim's packages did (simhost's `lock` facts, runner_lock.rs and the
//! package-start unlock): before that the cell's state is the save's, which the server does not have: NOT judged, counted
//! (`Place::Unknown`). Not ported: Papyrus Lock(.., true) by a story script, the 0x80 path, the console.
use std::collections::BTreeMap;

use sk_papyrus::model::Model;
use sk_sim::ai::crime::{TrespassStep, TrespassWarn};

use crate::crime::CrimeData;

/// `SK_SERVER_TRESPASS` (r897, 2026-12-20; default ON, `=0` off: no trespass is judged, as before).
pub fn on() -> bool {
    std::env::var("SK_SERVER_TRESPASS").map_or(true, |v| v != "0")
}

pub const DATA: &str = include_str!("../data/trespass.txt");
/// iTrespassWarnings (int 2) and fAITrespassWarningTimer (Skyrim.esm 5; exe 10): CRIME.md 3b
pub const WARNINGS: i32 = 2;
pub const WARN_TIMER: f32 = 5.0;
/// 0x140690220: the warner acts within 500 (250000 squared)
pub const REACH: f32 = 500.0;
const PLAYER_NPC: u32 = 0x7;
const PLAYER_FACTION: u32 = 0xDB1;
const CELL_PUBLIC: u16 = 1 << 5;
const CELL_HAND_CHANGED: u16 = 1 << 6;
const CELL_WARN_TO_LEAVE: u16 = 1 << 9;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub flags: u16,
    pub owner: u32,
    pub rank: i32,
    pub npc_owner: bool,
}

/// `SK_TRESPASS_OWNER_LOCK` (r898, 2026-12-20; default ON, `=0` off: r897's place test without the run-time bit 6, which misfires: by
/// day every visitor to an open shop was warned and fined).
pub fn owner_lock_on() -> bool {
    std::env::var("SK_TRESPASS_OWNER_LOCK").map_or(true, |v| v != "0")
}

/// (r898) The place test's verdict with the run-time bit 6.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    Free,
    Trespass(Cell),
    /// owned and not public, but whether its owner has its doors unlocked now is not known to the server (never guessed)
    Unknown(Cell),
}

#[derive(Default)]
pub struct Places {
    pub cells: BTreeMap<u32, Cell>,
    pub faction_flags: BTreeMap<u32, u32>,
    /// (r898) a door (with a teleport) placed in an owned cell -> that cell (data/trespass.txt `TD`)
    pub doors: BTreeMap<u32, u32>,
    /// (r898) the cell's run-time bit 6 as the server's own sim set it: true = its owner unlocked its doors (free), false = locked
    pub open: BTreeMap<u32, bool>,
}

impl Places {
    pub fn parse(text: &str) -> Places {
        let mut p = Places::default();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            let hex = |s: &str| u32::from_str_radix(s, 16).ok();
            match w.as_slice() {
                ["TC", c, f, o, r, t, ..] => {
                    if let (Some(c), Some(f), Some(o), Ok(r)) = (hex(c), hex(f), hex(o), r.parse()) {
                        p.cells.insert(c, Cell { flags: f as u16, owner: o, rank: r, npc_owner: *t == "NPC_" });
                    }
                }
                ["TD", d, c] => {
                    if let (Some(d), Some(c)) = (hex(d), hex(c)) {
                        p.doors.insert(d, c);
                    }
                }
                ["TF", f, fl] => {
                    if let (Some(f), Some(fl)) = (hex(f), hex(fl)) {
                        p.faction_flags.insert(f, fl);
                    }
                }
                _ => {}
            }
        }
        p
    }

    pub fn installed() -> Places {
        Places::parse(DATA)
    }

    /// (r898) `SK_TRESPASS_DOORS` (a test input, unset in play): `<door>:<1 locked|0 unlocked>,..` taken as its owner's lock or unlock
    /// at the start, as the save would have it (run.py crime_trespass: Riverwood Trader after closing). Unset: nothing known.
    pub fn with_seed(seed: Option<&str>) -> Places {
        let mut p = Places::installed();
        for (d, l) in seed.unwrap_or("").split(',').filter_map(|x| x.split_once(':')) {
            if let Ok(d) = u32::from_str_radix(d.trim(), 16) {
                if let Some(c) = p.owner_lock(d, l.trim() != "0") {
                    println!("trespass: cell {c:08X} {} at the start (SK_TRESPASS_DOORS {d:08X})", if l.trim() != "0" { "off limits" } else { "open" });
                }
            }
        }
        p
    }

    /// 0x140273CA0(cell, player): Some(owner) when the player is trespassing. `factions`: the player's factions and ranks the server
    /// knows (PlayerFaction, and the story's grants). 0x140273DE0: an NPC owner lets in its own record only (the relationship path,
    /// 0x140355810 >= 1, taken as none); a faction owner its members at the cell's rank or above (XRNK, none: 0), else the favour
    /// table (0x1406D6CF0, empty).
    pub fn trespassing(&self, cell: u32, factions: &BTreeMap<u32, i32>) -> Option<Cell> {
        let c = *self.cells.get(&cell)?;
        if c.flags & (CELL_PUBLIC | CELL_HAND_CHANGED) != 0 {
            return None;
        }
        let allowed = if c.npc_owner {
            c.owner == PLAYER_NPC
        } else {
            let need = c.rank.max(0);
            let rank = if c.owner == PLAYER_FACTION { Some(0) } else { factions.get(&c.owner).copied().filter(|&r| r >= 0) };
            rank.is_some_and(|r| r >= need)
        };
        (!allowed).then_some(c)
    }

    /// (r898) 0x140155060: the owner of `door` locked or unlocked it (the sim's LockDoors / UnlockDoors / package-start unlock: a
    /// `lock` fact). The door's own cell, if owned, takes bit 6 = unlocked; returns that cell when it changed. (The teleport's other door
    /// comes as its own fact, so its cell is set by that one.)
    pub fn owner_lock(&mut self, door: u32, locked: bool) -> Option<u32> {
        let cell = *self.doors.get(&door)?;
        (self.open.insert(cell, !locked) != Some(!locked)).then_some(cell)
    }

    /// (r955) Is this an owned cell the player may be in only because its owner has its doors unlocked (a real verdict of the place test)?
    pub fn judged_open(&self, cell: u32, factions: &BTreeMap<u32, i32>) -> bool {
        owner_lock_on() && self.open.get(&cell) == Some(&true) && self.trespassing(cell, factions).is_some()
    }

    /// (r898) 0x140273CA0 with the run-time bit 6 (`owner_lock`): the record's flags start it (no Skyrim record sets 0x40).
    pub fn place(&self, cell: u32, factions: &BTreeMap<u32, i32>) -> Place {
        let Some(c) = self.trespassing(cell, factions) else { return Place::Free };
        if !owner_lock_on() {
            return Place::Trespass(c);
        }
        match self.open.get(&cell) {
            Some(true) => Place::Free,
            Some(false) => Place::Trespass(c),
            None => Place::Unknown(c),
        }
    }

    pub fn warn_to_leave(&self, cell: u32) -> bool {
        self.cells.get(&cell).is_some_and(|c| c.flags & CELL_WARN_TO_LEAVE != 0)
    }
}

/// An NPC the server places in the trespasser's cell, as the detection reaction sees it.
#[derive(Clone, Debug)]
pub struct Seer {
    pub npc: u32,
    pub base: u32,
    pub dist: f32,
    /// the server's detection level of the trespasser (detect.rs); None: not judged
    pub level: Option<i32>,
    pub dead: bool,
    /// a reaction before the warning would take this NPC (why): a guard's arrest, a fight with the party
    pub before: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Warn { warner: u32, n: i32 },
    Crime { warner: u32, faction: u32, gold: u32 },
    Left { warner: u32 },
    Unjudged(String),
}

impl Event {
    /// The wire's line for every game (`crime trespass <who> <cell> ...`).
    pub fn line(&self, who: u16, cell: u32) -> String {
        match self {
            Event::Warn { warner, n } => format!("trespass {who} {cell:08X} warn {warner:08X} {n}"),
            Event::Crime { warner, faction, gold } => format!("trespass {who} {cell:08X} crime {warner:08X} {faction:08X} {gold}"),
            Event::Left { warner } => format!("trespass {who} {cell:08X} left {warner:08X}"),
            Event::Unjudged(_) => format!("trespass {who} {cell:08X} unjudged"),
        }
    }
}

struct Pkg {
    cell: u32,
    owner: Cell,
    warner: u32,
    warn: TrespassWarn,
    last: f64,
}

#[derive(Default)]
pub struct Judge {
    pkgs: BTreeMap<u16, Pkg>,
    /// (conn, cell, why) already counted, so an unjudged state is told once, not every tick
    told: BTreeMap<u16, (u32, String)>,
    pub warnings: u32,
    pub crimes: u32,
    pub unjudged: u32,
}

/// One trespasser's tick.
pub struct Tick<'a> {
    pub conn: u16,
    pub cell: u32,
    pub interior: bool,
    pub now: f64,
    pub factions: &'a BTreeMap<u32, i32>,
    pub seers: &'a [Seer],
}

impl Judge {
    pub fn forget(&mut self, conn: u16) {
        self.pkgs.remove(&conn);
        self.told.remove(&conn);
    }

    fn unjudged(&mut self, conn: u16, cell: u32, why: String) -> Vec<Event> {
        if self.told.get(&conn).is_some_and(|(c, w)| *c == cell && *w == why) {
            return vec![];
        }
        self.told.insert(conn, (cell, why.clone()));
        self.unjudged += 1;
        vec![Event::Unjudged(why)]
    }

    /// 0x1405F5300 (the place check), 0x140681350 / 0x140680680 (the warner), 0x140690220 (the package), 0x1405E7C80 (the crime).
    pub fn tick(&mut self, t: &Tick, places: &Places, m: &Model, data: &CrimeData) -> Vec<Event> {
        let place = places.place(t.cell, t.factions);
        let here = match place {
            Place::Trespass(c) => Some(c),
            _ => None,
        }
        .filter(|_| t.interior);
        // the package runs while there is one: out of the place (bit 12 clear) it ends
        if let Some(p) = self.pkgs.get_mut(&t.conn) {
            let trespassing = here.is_some() && p.cell == t.cell;
            let dt = (t.now - p.last).max(0.0) as f32;
            p.last = t.now;
            let warner = p.warner;
            let Some(s) = t.seers.iter().find(|s| s.npc == warner).filter(|s| !s.dead) else {
                self.pkgs.remove(&t.conn); // the warner gone or dead: its package with it
                return vec![Event::Left { warner }];
            };
            if p.warn.crime && !trespassing {
                self.pkgs.remove(&t.conn); // (after the crime the response is the server's: a player who left ends it)
                return vec![Event::Left { warner }];
            }
            if trespassing && s.dist > REACH {
                return vec![]; // (the warner walks to the player: the server does not move it; named)
            }
            match p.warn.step(dt, WARN_TIMER, trespassing, false) {
                TrespassStep::Wait => return vec![],
                TrespassStep::Left => {
                    self.pkgs.remove(&t.conn);
                    return vec![Event::Left { warner }];
                }
                TrespassStep::Warn => {
                    self.warnings += 1;
                    return vec![Event::Warn { warner, n: p.warn.given }];
                }
                TrespassStep::Crime { first } => {
                    if !first {
                        return vec![];
                    }
                    let (cell, owner) = (p.cell, p.owner);
                    return match crime_of(m, data, owner, cell) {
                        Ok((faction, gold)) => {
                            self.crimes += 1;
                            vec![Event::Crime { warner, faction, gold }]
                        }
                        Err(why) => self.unjudged(t.conn, cell, why),
                    };
                }
            }
        }
        let Some(owner) = here else {
            if let (Place::Unknown(_), true) = (place, t.interior) {
                return self.unjudged(t.conn, t.cell, "whether its owner has its doors unlocked (bit 6) is not known to the server yet".into());
            }
            if !t.interior && !matches!(place, Place::Free) {
                return self.unjudged(t.conn, t.cell, "an exterior: no warner the server places outdoors".into());
            }
            self.told.remove(&t.conn);
            return vec![];
        };
        // the detection reaction (0x140681350) of the first NPC that sees the trespasser: the nearest, by the server's detection
        let mut seen: Vec<&Seer> = t.seers.iter().filter(|s| !s.dead && s.level.is_some_and(|l| l > 0)).collect();
        seen.sort_by(|a, b| a.dist.total_cmp(&b.dist).then(a.npc.cmp(&b.npc)));
        let Some(w) = seen.first() else {
            if t.seers.iter().any(|s| !s.dead && s.level.is_none()) {
                return self.unjudged(t.conn, t.cell, "an NPC here whose detection the server has not judged".into());
            }
            return vec![]; // nobody sees the trespasser: no warning yet
        };
        if let Some(why) = &w.before {
            return self.unjudged(t.conn, t.cell, format!("{:08X}: {why} (a reaction before the warning)", w.npc));
        }
        if places.warn_to_leave(t.cell) && (w.base == owner.owner || m.world.npc_factions.get(&w.base).is_some_and(|l| l.iter().any(|&(f, _)| f == owner.owner))) {
            return self.unjudged(t.conn, t.cell, format!("{:08X}: the warn-to-leave cell's owner (0x140680A10, not ported)", w.npc));
        }
        self.told.remove(&t.conn);
        self.pkgs.insert(t.conn, Pkg { cell: t.cell, owner, warner: w.npc, warn: TrespassWarn::new(WARNINGS), last: t.now });
        // the package's first update is this tick: within reach its timer (0) gives the first warning
        if w.dist <= REACH {
            let p = self.pkgs.get_mut(&t.conn).expect("just made");
            if let TrespassStep::Warn = p.warn.step(0.0, WARN_TIMER, true, false) {
                self.warnings += 1;
                return vec![Event::Warn { warner: w.npc, n: p.warn.given }];
            }
        }
        vec![]
    }
}

/// TrespassAlarm (0x1405E7C80): the owner an NPC: its crime faction; a faction: its owner actor's (theft.rs `owner_actor`, the
/// first unique member) crime faction; the gold that faction's trespass value (crime.rs `trespass_gold`, iCrimeGoldTrespass 5).
pub fn crime_of(m: &Model, data: &CrimeData, owner: Cell, cell: u32) -> Result<(u32, u32), String> {
    let base = if owner.npc_owner {
        owner.owner
    } else {
        let a = crate::theft::owner_actor(m, owner.owner, cell).ok_or_else(|| format!("{:08X} has no owner actor", owner.owner))?;
        m.world.refs.get(&a).map(|r| r.base).ok_or_else(|| format!("{a:08X} is not placed"))?
    };
    let faction = m.world.npcs.get(&base).map(|n| n.crime_faction).filter(|&f| f != 0).ok_or_else(|| format!("{base:08X} has no crime faction"))?;
    let gold = data.trespass_gold(faction).ok_or_else(|| format!("{faction:08X} tracks no trespass"))?;
    Ok((faction, gold))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GERDUR_HOUSE: u32 = 0x133C7;
    const TRADER: u32 = 0x133C9;
    const INN: u32 = 0x133C6;
    /// (r898) the Riverwood Trader's load door (key 00036A3F) and the inn's
    const TRADER_DOOR: u32 = 0x133E9;

    /// (r898) The day gate (0x140277600 / 0x140155060): by day, with Lucan's package having unlocked his doors, nobody is warned in the
    /// open shop; after his Sleep package locks them, the same visit is warned and then a crime; before the server's sim has locked or
    /// unlocked them the state is the save's: not judged, told once; the inn (public) never; a door that is not in an owned cell
    /// changes nothing.
    #[test]
    fn r898_the_shop_is_free_by_day_and_off_limits_after_closing() {
        let mut p = Places::installed();
        let none = BTreeMap::new();
        assert!(p.doors.get(&TRADER_DOOR) == Some(&TRADER) && p.doors.get(&0x70E68) == Some(&TRADER), "both of the trader's doors exported");
        assert!(!p.judged_open(TRADER, &none), "(r955) unknown is no verdict");
        assert!(matches!(p.place(TRADER, &none), Place::Unknown(_)), "nothing locked or unlocked yet: the save's state");
        assert_eq!(p.owner_lock(TRADER_DOOR, false), Some(TRADER));
        assert_eq!(p.owner_lock(0x70E68, false), None, "the cell is already open");
        assert_eq!(p.place(TRADER, &none), Place::Free, "open by day");
        assert_eq!(p.owner_lock(TRADER_DOOR, true), Some(TRADER));
        assert!(matches!(p.place(TRADER, &none), Place::Trespass(_)), "closed");
        assert_eq!(p.owner_lock(0x1341F, false), None, "the outside door is not in an owned cell");
        for open in [true, false] {
            let mut q = Places::installed();
            if let Some(&d) = q.doors.iter().find(|(_, &c)| c == INN).map(|(d, _)| d) {
                q.owner_lock(d, !open);
            }
            assert_eq!(q.place(INN, &none), Place::Free, "the inn is public");
        }
    }

    #[test]
    fn r898_no_warning_in_the_open_shop_by_day() {
        let Some(st) = std::env::var("SK_CATALOG").ok().and_then(|d| crate::story::Story::load(std::path::Path::new(&d)).ok()) else {
            crate::proofinputs::not_checked("no story data (world.txt) for Riverwood Trader");
            return;
        };
        let m = st.model();
        let data = CrimeData::installed();
        let none = BTreeMap::new();
        let lucan = 0x0001_3487;
        let seers = vec![Seer { npc: lucan, base: m.world.refs[&lucan].base, dist: 150.0, level: Some(56), dead: false, before: None }];
        let run = |p: &Places| {
            let mut j = Judge::default();
            let mut out = Vec::new();
            for i in 0..=60 {
                out.extend(j.tick(&Tick { conn: 1, cell: TRADER, interior: true, now: i as f64 * 0.5, factions: &none, seers: &seers }, p, m, &data));
            }
            (out, j)
        };
        let mut day = Places::installed();
        day.owner_lock(TRADER_DOOR, false);
        let (out, j) = run(&day);
        assert!(out.is_empty() && j.warnings == 0 && j.crimes == 0, "by day Lucan sees the visitor and says nothing: {out:?}");
        let (out, j) = run(&Places::installed());
        assert!(matches!(out.as_slice(), [Event::Unjudged(_)]) && j.warnings == 0 && j.unjudged == 1, "unknown: told once, never warned: {out:?}");
        let mut night = Places::installed();
        night.owner_lock(TRADER_DOOR, true);
        let (out, j) = run(&night);
        assert_eq!((j.warnings, j.crimes), (3, 1), "after closing: {out:?}");
        // the owner unlocks in the morning while a package runs: it ends
        let mut j = Judge::default();
        let a = j.tick(&Tick { conn: 1, cell: TRADER, interior: true, now: 0.0, factions: &none, seers: &seers }, &night, m, &data);
        assert!(matches!(a.as_slice(), [Event::Warn { n: 1, .. }]), "{a:?}");
        night.owner_lock(TRADER_DOOR, false);
        let b = j.tick(&Tick { conn: 1, cell: TRADER, interior: true, now: 1.0, factions: &none, seers: &seers }, &night, m, &data);
        assert!(matches!(b.as_slice(), [Event::Left { .. }]), "{b:?}");
    }

    #[test]
    fn r897_the_place_test_on_the_exported_cells() {
        let p = Places::installed();
        let none = BTreeMap::new();
        // the inn is a public area; Gerdur's house and the Riverwood Trader are owned (their household factions) and not public
        assert_eq!(p.trespassing(INN, &none), None);
        let g = p.trespassing(GERDUR_HOUSE, &none).expect("Gerdur's house is off limits to a stranger");
        assert_eq!((g.owner, g.npc_owner), (0x35D41, false));
        assert!(p.trespassing(TRADER, &none).is_some());
        // a member of the household faction at rank 0 or above may be there (0x140273DE0); a removed one (-1) may not
        let member: BTreeMap<u32, i32> = [(0x35D41, 0)].into_iter().collect();
        assert_eq!(p.trespassing(GERDUR_HOUSE, &member), None);
        let removed: BTreeMap<u32, i32> = [(0x35D41, -1)].into_iter().collect();
        assert!(p.trespassing(GERDUR_HOUSE, &removed).is_some());
        // a cell nobody owns: never
        assert_eq!(p.trespassing(0x1321F, &none), None);
        assert!(p.faction_flags.get(&0x35D41).is_some_and(|f| f & 0x8000 != 0), "the household can be an owner");
    }

    /// Three warnings 5 s apart, then the crime once on the trespasser alone; another player who leaves ends its package; a resend
    /// of the same tick makes nothing new.
    #[test]
    fn r897_warnings_then_the_crime_on_the_real_data() {
        let Some(st) = std::env::var("SK_CATALOG").ok().and_then(|d| crate::story::Story::load(std::path::Path::new(&d)).ok()) else {
            crate::proofinputs::not_checked("no story data (world.txt) for Riverwood Trader");
            return;
        };
        let m = st.model();
        let data = CrimeData::installed();
        let mut places = Places::installed();
        // (r898) after closing: Lucan's Sleep package locked his doors (0x140155060: bit 6 cleared)
        assert_eq!(places.owner_lock(TRADER_DOOR, true), Some(TRADER));
        let none = BTreeMap::new();
        let (lucan, camilla) = (0x0001_3487, 0x0001_3488);
        let base = |r: u32| m.world.refs[&r].base;
        let seers = vec![
            Seer { npc: lucan, base: base(lucan), dist: 200.0, level: Some(30), dead: false, before: None },
            Seer { npc: camilla, base: base(camilla), dist: 300.0, level: Some(-10), dead: false, before: None },
        ];
        let mut j = Judge::default();
        let mut out = Vec::new();
        let mut t = 0.0;
        while t <= 30.0 {
            out.extend(j.tick(&Tick { conn: 1, cell: TRADER, interior: true, now: t, factions: &none, seers: &seers }, &places, m, &data));
            t += 0.5;
        }
        let warns: Vec<&Event> = out.iter().filter(|e| matches!(e, Event::Warn { .. })).collect();
        assert_eq!(warns.len(), 3, "three warnings with iTrespassWarnings 2: {out:?}");
        let crimes: Vec<&Event> = out.iter().filter(|e| matches!(e, Event::Crime { .. })).collect();
        assert_eq!(crimes.len(), 1, "one crime: {out:?}");
        let Event::Crime { warner, faction, gold } = crimes[0] else { unreachable!() };
        let cf = m.world.npcs[&base(lucan)].crime_faction;
        assert_eq!((*warner, *faction, *gold), (lucan, cf, data.trespass_gold(cf).unwrap()));
        println!("Riverwood Trader: {out:?}");
        // another player: seen, warned once, then leaves: its package ends, no crime
        let mut j2 = Judge::default();
        let a = j2.tick(&Tick { conn: 2, cell: TRADER, interior: true, now: 0.0, factions: &none, seers: &seers }, &places, m, &data);
        assert!(matches!(a.as_slice(), [Event::Warn { n: 1, .. }]), "{a:?}");
        let b = j2.tick(&Tick { conn: 2, cell: 0x3C, interior: false, now: 1.0, factions: &none, seers: &[] }, &places, m, &data);
        assert!(matches!(b.as_slice(), [Event::Left { .. }]), "{b:?}");
        assert_eq!(j2.crimes, 0);
        // nobody sees: no warning; a guard about to arrest: not judged, told once
        let unseen = vec![Seer { level: Some(-5), ..seers[0].clone() }];
        assert!(Judge::default().tick(&Tick { conn: 3, cell: TRADER, interior: true, now: 0.0, factions: &none, seers: &unseen }, &places, m, &data).is_empty());
        let guard = vec![Seer { before: Some("a guard and a bounty".into()), ..seers[0].clone() }];
        let mut j3 = Judge::default();
        let g1 = j3.tick(&Tick { conn: 3, cell: TRADER, interior: true, now: 0.0, factions: &none, seers: &guard }, &places, m, &data);
        let g2 = j3.tick(&Tick { conn: 3, cell: TRADER, interior: true, now: 0.5, factions: &none, seers: &guard }, &places, m, &data);
        assert!(matches!(g1.as_slice(), [Event::Unjudged(_)]) && g2.is_empty(), "{g1:?} {g2:?}");
        assert_eq!(Event::Warn { warner: lucan, n: 1 }.line(1, TRADER), "trespass 1 000133C9 warn 00013487 1");
    }
}
