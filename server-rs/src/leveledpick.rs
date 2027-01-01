//! (mq-run round 130) A placed leveled actor is one thing on every screen: the server rolls it, once per campaign.
//!
//! In the game data every placed actor (ACHR) has an NPC_ base; a leveled one's base takes its template from a leveled character list
//! (TPLT naming an LVLN: 5078 of the 12840 placed actors in this machine's export, the cave's critter 00105A35 among them: base 000EC968,
//! template list 000EC969 = Fox x3, Rabbit x2). Each game's engine rolls that list itself when it first loads the reference, so one game
//! had a Fox where another had a Rabbit (mq-run round 120's leg), and a bandit or a draugr differs in kind, level and gear per screen.
//!
//! The rule: the server rolls each placed leveled reference once per campaign, deterministically from the campaign's seed and the
//! reference's id (`roll`: loadout.rs `pick_leveled`, the leveled-list rule the server's fights already use: the entries at or below the
//! level, only the highest such level unless the list's flag 0x1 "calculate from all levels <= PC" is set, LVLN-in-LVLN followed, the
//! none chance; the level is the co-op party level, `sk_sim::party::effective_level` = floor((max + mean) / 2)). It then tells every
//! game which NPC_ that reference is: a state-pipe fact, class `lvl` (statepipe.rs CLASSES, StatePipe.h `Cls::kLvl`), subject the
//! reference, value the picked NPC_'s form id. Being a fact it is ledgered, replayed to every game that joins or comes back, re-told on
//! approach (`near`), persisted with the campaign (state.txt) and so survives a restart; a resolved reference is never rolled again (a
//! party level change later does not re-roll it). No game ever reports it (statepipe.rs `on_change` refuses a game's `lvl`).
//!
//! When: lazily, before the reference's game loads it where the server can see that coming: every reference within `RADIUS` of a
//! player in the same worldspace (an exterior: the games load 2 cells each way around the player, the server rolls 3), every reference
//! of an interior the moment a player is in it, and every reference of a cell a game says it attached (`near`). The engine also rolls
//! at first load with the then player level, so a dungeon entered at level 30 gets level-30 picks, not the campaign start's.
//!
//! Stand-ins, named:
//! - The leveled-list code is NOT DECOMPILED (COMBAT.md has no leveled-list section): `eligible` is the Python port's and UESP's rule,
//!   and the engine's random roll is replaced by the deterministic counter roll (sk-sim rng.rs `roll`, stream LOOT).
//! - The level is the party level, unclamped: the export has no encounter zones (ECZN min/max level, the cell's or the reference's
//!   XEZN) nor the reference's level modifier (XLCM), which the engine applies. World export gap, not read here.
//! - "for each item" (flag 0x2) has no meaning for a list that gives one actor (it counts items); it is read and ignored, as the engine
//!   gives one actor per placed reference.
//! - No level known yet (no game has told its player's level): the roll waits `LEVEL_WAIT` s, then takes level 1 (logged).
//!
//! Built on a thread once the server serves (`Picks::building`, round 136): reading world.txt's placed actors and the loadout catalog took the server's start
//! 0.7 s longer (4.4 s on a loaded Mac), so a game that joined after its own first changes sent them in the wrong order (statechange
//! `hold-change`: the ledger kept the old value). The server listens at once; a cell attached (`near`) before the picks are built is
//! remembered and rolled the moment they are (`poll`), and every player's surroundings are rolled each pass anyway.

use crate::statepipe::{Out, Pipe};
use sk_sim::combat::loadout::{pick_leveled, Catalog};
use std::collections::{BTreeMap, BTreeSet};

/// The state pipe's class of a leveled pick (statepipe.rs CLASSES; StatePipe.h kClasses `lvl`).
pub const CLASS: &str = "lvl";
/// An exterior's references within this of a player are rolled (3 cells; the games load uGridsToLoad 5: 2 cells each way).
pub const RADIUS: f32 = 3.0 * 4096.0;
/// How long a due reference waits for a player's level before it is rolled at level 1.
pub const LEVEL_WAIT: f64 = 5.0;
/// At most this many references rolled per pass (a Realm crossing: bounded work per tick; the rest the next pass).
pub const PER_PASS: usize = 256;

/// (r900, 12-21) `SK_LEVELED_STREAMED` (default on; 0: off): every pass also rolls the placed leveled actors of every cell the server's
/// world stream has loaded (main.rs `tick_leveled`, `WorldStream::loaded_actor_forms`), not only those within `RADIUS` of a player. The
/// stream loads far more than 3 cells round each player (build 457's delivery scenes: 69 cells of Tamriel), and a streamed region
/// refuses an unrolled actor whose base's leveled template decides its package lists (sk-sim packages.rs `pick_lists`: "the server
/// has not rolled .. yet"): wolves and bears of LvlAnimalForestPredator 0001E7A0 (00084807, 000DE01A) stood with no server driver.
pub fn streamed_on() -> bool {
    std::env::var("SK_LEVELED_STREAMED").map_or(true, |v| v.trim() != "0") // (r900, 12-21)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    /// the reference's base (an NPC_ whose template is a leveled list)
    pub base: u32,
    /// that template list (an LVLN)
    pub list: u32,
    pub cell: u32,
    /// the worldspace of an exterior cell, the cell itself for an interior
    pub space: u32,
    pub pos: [f32; 3],
    pub interior: bool,
}

/// The placed leveled references of world.txt (`T <form> ACHR`, `C <cell> <loc> <world> <interior> ..`, `R <ref> <base> <cell> x y z ..`)
/// whose base has a leveled template (`list_of`: loadout.rs `Catalog::leveled_template`).
pub fn placed_from_world(text: &str, list_of: impl Fn(u32) -> Option<u32>) -> BTreeMap<u32, Placed> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let mut achr = BTreeSet::new();
    let mut cells: BTreeMap<u32, (u32, bool)> = BTreeMap::new();
    for l in text.lines() {
        if let Some(r) = l.strip_prefix("T ").filter(|r| r.ends_with(" ACHR")) {
            if let Some(f) = hex(&r[..r.len() - 5]) {
                achr.insert(f);
            }
        } else if let Some(r) = l.strip_prefix("C ") {
            let w: Vec<&str> = r.split(' ').collect();
            if w.len() >= 4 {
                if let (Some(c), Some(world)) = (hex(w[0]), hex(w[2])) {
                    let interior = w[3] == "1";
                    cells.insert(c, (if interior || world == 0 { c } else { world }, interior || world == 0));
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    for l in text.lines() {
        let Some(r) = l.strip_prefix("R ") else { continue };
        let w: Vec<&str> = r.split(' ').collect();
        if w.len() < 6 {
            continue;
        }
        let (Some(f), Some(base), Some(cell)) = (hex(w[0]), hex(w[1]), hex(w[2])) else { continue };
        if !achr.contains(&f) {
            continue;
        }
        let Some(list) = list_of(base) else { continue };
        let (Ok(x), Ok(y), Ok(z)) = (w[3].parse::<f32>(), w[4].parse::<f32>(), w[5].parse::<f32>()) else { continue };
        let (space, interior) = cells.get(&cell).copied().unwrap_or((cell, true));
        out.insert(f, Placed { base, list, cell, space, pos: [x, y, z], interior });
    }
    out
}

/// The campaign's seed: campaign.txt's `seed=` (hex) if it has one, else FNV-1a 64 of its name and its `created=` line (a campaign
/// keeps both for its life, so a restart rolls nothing differently; and nothing already rolled is rolled again: the ledger has it).
pub fn campaign_seed(campaign_txt: &str, name: &str) -> u64 {
    let mut created = "";
    for l in campaign_txt.lines() {
        if let Some(s) = l.strip_prefix("seed=").and_then(|s| u64::from_str_radix(s.trim(), 16).ok()) {
            return s;
        }
        if let Some(c) = l.strip_prefix("created=") {
            created = c.trim();
        }
    }
    let h = crate::statepipe::fnv1a(0xcbf2_9ce4_8422_2325, name.as_bytes());
    crate::statepipe::fnv1a(h, format!("\n{created}").as_bytes())
}

/// The roll: the NPC_ `p`'s list gives reference `r` at `level` with the campaign's `seed`. Pure: every machine, every run, the same.
pub fn roll(cat: &Catalog, p: &Placed, r: u32, level: u32, seed: u64) -> Option<u32> {
    pick_leveled(cat, p.list, level, seed, r)
}

/// (r1034) `REF=NPC_[,REF=NPC_..]` (hex): `--sim-leveled-pick`'s value. A part that is not that names nothing.
pub fn parse_named(s: &str) -> BTreeMap<u32, u32> {
    let hex = |t: &str| u32::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok().filter(|&f| f != 0);
    s.split(',').filter_map(|p| p.split_once('=')).filter_map(|(r, n)| Some((hex(r)?, hex(n)?))).collect()
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub rolled: u64,
    /// lists that gave nothing (their none chance): no fact, the game's own roll stands (logged)
    pub none: u64,
    /// rolled at level 1 because no game had told its level within LEVEL_WAIT
    pub at_level_one: u64,
}

/// The build of the picks: not started yet (main.rs hands it over before the server serves), or running on its thread.
pub enum Job {
    Due(Box<dyn FnOnce() -> Picks + Send>),
    Running(std::thread::JoinHandle<Picks>),
}

pub struct Picks {
    /// `--no-leveled-picks` turns it off (each game rolls its own, the old way)
    pub on: bool,
    seed: u64,
    cat: Option<&'static Catalog<'static>>,
    refs: BTreeMap<u32, Placed>,
    by_cell: BTreeMap<u32, Vec<u32>>,
    /// (r949) with what `due_near` asks of each beside it: (reference, interior, x, y)
    by_space: BTreeMap<u32, Vec<(u32, bool, f32, f32)>>,
    /// references rolled, or found in the ledger, this run (no ledger lookup again)
    done: BTreeSet<u32>,
    /// when references first came due with no level known
    waiting_since: Option<f64>,
    /// references due but not rolled yet (no level known, or past PER_PASS): the next pass takes them first (`take_pending`)
    pending: BTreeSet<u32>,
    pub stats: Stats,
    /// main.rs tick_leveled's last pass (seconds of the server's run)
    pub last_pass: f64,
    /// the picks to build (`building`): started on a thread by the first `poll` (the main loop's, after "serving:"), taken in when done
    job: Option<Job>,
    /// cells attached (`near`) while building: rolled once built
    early_cells: BTreeSet<u32>,
    /// (r900) references whose pick became known since the last `take_landed` (rolled now or found in the ledger): the streamed
    /// regions ask again at once for any they refused while unrolled (streamnpcs.rs `picks_landed`)
    landed: Vec<u32>,
    /// (r1034, 12-25) `--sim-leveled-pick REF=NPC_`, a gym scene's set-up, empty in play: these references are not rolled but are the NPC_ the
    /// scene names (one their list cannot give, so every game has to swap its own copy: a game's own roll cannot be ordered)
    named: BTreeMap<u32, u32>,
}

impl Picks {
    pub fn new(on: bool, seed: u64, cat: Option<&'static Catalog<'static>>, refs: BTreeMap<u32, Placed>) -> Picks {
        let mut by_cell: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        let mut by_space: BTreeMap<u32, Vec<(u32, bool, f32, f32)>> = BTreeMap::new();
        for (&r, p) in &refs {
            by_cell.entry(p.cell).or_default().push(r);
            by_space.entry(p.space).or_default().push((r, p.interior, p.pos[0], p.pos[1]));
        }
        Picks { on: on && cat.is_some() && !refs.is_empty(), seed, cat, refs, by_cell, by_space, done: BTreeSet::new(), waiting_since: None, pending: BTreeSet::new(), stats: Stats::default(), last_pass: f64::NEG_INFINITY, job: None, early_cells: BTreeSet::new(), landed: Vec::new(), named: BTreeMap::new() }
    }

    /// The picks to be built on a thread (`build`: `installed` there), started by the first `poll`: off, and rolling nothing, until
    /// `poll` takes them in.
    pub fn building(build: impl FnOnce() -> Picks + Send + 'static) -> Picks {
        let mut p = Picks::new(false, 0, None, BTreeMap::new());
        p.job = Some(Job::Due(Box::new(build)));
        p
    }

    pub fn is_building(&self) -> bool {
        self.job.is_some()
    }

    /// A cell a game attached: remembered while the picks are being built (rolled once they are). Built, a no-op (the caller rolls it).
    pub fn note_near(&mut self, cell: u32) {
        if self.job.is_some() {
            self.early_cells.insert(cell);
        }
    }

    /// Once the thread is done: its picks taken in, the cells attached meanwhile due at the next pass. The line to log, once.
    pub fn poll(&mut self) -> Option<String> {
        if let Some(Job::Due(_)) = self.job {
            let Some(Job::Due(build)) = self.job.take() else { unreachable!() };
            self.job = Some(Job::Running(std::thread::spawn(build)));
            return None;
        }
        if !matches!(&self.job, Some(Job::Running(j)) if crate::journal::ready("leveled", || j.is_finished())) {
            return None;
        }
        let Some(Job::Running(job)) = self.job.take() else { return None };
        let cells = std::mem::take(&mut self.early_cells);
        match job.join() {
            Ok(mut p) => {
                for c in cells {
                    let due = p.due_in_cell(c);
                    p.pending.extend(due);
                }
                *self = p;
                Some(format!("leveled: {}", self.describe()))
            }
            Err(_) => Some("leveled: off (building the picks failed; each game rolls its own placed leveled actors)".into()),
        }
    }

    /// From this machine's export: world.txt's placed actors and the loadout catalog's leveled templates.
    pub fn installed(on: bool, seed: u64, world_txt: Option<&str>, cat: Option<&'static Catalog<'static>>) -> Picks {
        let refs = match (on, world_txt, cat) {
            (true, Some(t), Some(c)) => placed_from_world(t, |b| c.leveled_template(b)),
            _ => BTreeMap::new(),
        };
        Picks::new(on, seed, cat, refs)
    }

    /// (r1024, radiant.rs) The NPC_ a character the server's story makes of `base` is, by the same roll as a placed one's: `key` stands for its
    /// reference (`radiant::roll_key`), so every game shows the one kind. None: `base` is no leveled one, or its list gave nothing.
    pub fn roll_made(&self, base: u32, key: u32, level: u32) -> Option<u32> {
        let cat = self.cat.filter(|_| self.on)?;
        pick_leveled(cat, cat.leveled_template(base)?, level, self.seed, key)
    }

    /// (r1034) the picks a gym scene names (`parse_named`); empty in play
    pub fn name(&mut self, named: BTreeMap<u32, u32>) {
        self.named = named;
    }

    pub fn describe(&self) -> String {
        if !self.on {
            return "off (each game rolls its own placed leveled actors)".into();
        }
        format!("on: {} placed leveled actors in {} cells, campaign seed {:016X}", self.refs.len(), self.by_cell.len(), self.seed)
    }

    pub fn placed(&self, r: u32) -> Option<&Placed> {
        self.refs.get(&r)
    }

    /// The references a player at `pos` in `space` is about to load: an interior's every one, an exterior's within RADIUS.
    pub fn due_near(&self, space: u32, pos: [f32; 3]) -> Vec<u32> {
        let Some(v) = self.by_space.get(&space) else { return Vec::new() };
        v.iter()
            // (r949: near first, from the list itself: a look-up of each in two trees, per player and second, was a tenth of the loop at 200 players)
            .filter(|&&(_, interior, x, y)| interior || ((x - pos[0]).powi(2) + (y - pos[1]).powi(2)).sqrt() <= RADIUS)
            .map(|&(r, ..)| r)
            .filter(|r| !self.done.contains(r))
            .collect()
    }

    /// The references that came due and wait to be rolled (main.rs tick_leveled adds them to its pass).
    pub fn take_pending(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.pending).into_iter().collect()
    }

    /// (r900, `SK_LEVELED_STREAMED`) Which of `forms` (the actors of the world stream's loaded cells) are placed leveled references not
    /// rolled yet.
    pub fn due_of(&self, forms: impl IntoIterator<Item = u32>) -> Vec<u32> {
        forms.into_iter().filter(|r| self.refs.contains_key(r) && !self.done.contains(r)).collect()
    }

    /// (r900) The references whose pick became known since the last call.
    pub fn take_landed(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.landed)
    }

    /// The references of a cell a game just attached.
    pub fn due_in_cell(&self, cell: u32) -> Vec<u32> {
        self.by_cell.get(&cell).map(|v| v.iter().copied().filter(|r| !self.done.contains(r)).collect()).unwrap_or_default()
    }

    /// Roll each of `due` not yet resolved (in the ledger: never again) at the party level of `levels`, and ledger the picks: the `set`s
    /// to tell every game, and the log lines.
    pub fn resolve(&mut self, pipe: &mut Pipe, due: &[u32], levels: &[u16], now: f64) -> (Vec<Out>, Vec<String>) {
        let (mut outs, mut lines) = (Vec::new(), Vec::new());
        let Some(cat) = self.cat.filter(|_| self.on) else { return (outs, lines) };
        let mut todo: Vec<u32> = Vec::new();
        for &r in due {
            if self.done.contains(&r) || !self.refs.contains_key(&r) {
                continue;
            }
            if let Some((v, _)) = pipe.fact(CLASS, r) {
                sk_sim::packages::note_pick(r, v as u32); // (r849) its package lists are its pick's
                self.landed.push(r); // (r900)
                self.done.insert(r); // (rolled before: this campaign's ledger has it, a restart's or a resume's)
                continue;
            }
            todo.push(r);
        }
        if todo.is_empty() {
            return (outs, lines);
        }
        let level = match sk_sim::party::effective_level(levels) {
            Some(l) => {
                self.waiting_since = None;
                l.max(1) as u32
            }
            None => {
                let since = *self.waiting_since.get_or_insert(now);
                if now - since < LEVEL_WAIT {
                    self.pending.extend(todo); // (no game has told its player's level yet: wait a moment)
                    return (outs, lines);
                }
                self.stats.at_level_one += todo.len().min(PER_PASS) as u64;
                lines.push(format!("leveled: no player's level known after {LEVEL_WAIT:.0} s: rolled at level 1 (a stand-in)"));
                1
            }
        };
        if todo.len() > PER_PASS {
            self.pending.extend(todo.split_off(PER_PASS));
        }
        for r in todo {
            self.pending.remove(&r);
            let p = self.refs[&r];
            self.done.insert(r);
            let named = self.named.get(&r).copied(); // (r1034, --sim-leveled-pick)
            if let Some(n) = named {
                lines.push(format!("leveled: {r:08X} is not rolled: the scene names {n:08X} (--sim-leveled-pick)"));
            }
            match named.or_else(|| roll(cat, &p, r, level, self.seed)) {
                Some(pick) => {
                    sk_sim::packages::note_pick(r, pick); // (r849)
                    self.landed.push(r); // (r900)
                    let (o, line) = pipe.set_authority(CLASS, r, pick as i32, now, p.cell, p.space);
                    outs.extend(o);
                    self.stats.rolled += 1;
                    lines.push(format!("leveled: {r:08X} (base {:08X}, list {:08X}) is {pick:08X} on every screen (party level {level}){}", p.base, p.list, if line.is_empty() { " (already so)" } else { "" }));
                }
                None => {
                    self.stats.none += 1;
                    lines.push(format!("leveled: {r:08X} (list {:08X}) gave nothing at party level {level}: no pick told (each game's own stands)", p.list));
                }
            }
        }
        (outs, lines)
    }
}

/// (r849) Tests and replays, which have no party walking up to each cell: every placed leveled actor of world.txt rolled once in this
/// process (`roll`, level 1, seed 1) and its pick noted for its package lists. Returns how many.
pub fn note_all_once(world_txt: &str) -> usize {
    static DONE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *DONE.get_or_init(|| {
        let Some(cat) = crate::simhost::loadout_catalog() else { return 0 };
        let placed = placed_from_world(world_txt, |b| cat.leveled_template(b));
        let mut n = 0;
        for (r, p) in &placed {
            if let Some(pick) = roll(cat, p, *r, 1, 1) {
                sk_sim::packages::note_pick(*r, pick);
                n += 1;
            }
        }
        n
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalog with the cave's critter (base 000EC968, template list 000EC969: Fox 000829B3 x3, Rabbit 0006DC9D x2, as this machine's
    /// export has them) and a bandit-like list with levels (flag 0x1 off: only the highest level at or below the party's).
    pub(crate) fn catalog() -> &'static Catalog<'static> {
        let npc = |f: &str, tpl: &str, list: bool| {
            format!("T {f} tpl={tpl} flags={} tplist={} race=00000200 female=0 height=1 bounds=0,0,0,0,0,0 items=- outfit=00000000 csty=00000000 attack_race=00000000 perks=- spells=-\n", if list { 4095 } else { 0 }, list as u8)
        };
        let mut lo = String::new();
        lo += &npc("000EC968", "000EC969", true);
        lo += &npc("000829B3", "00000000", false);
        lo += &npc("0006DC9D", "00000000", false);
        lo += "N 000EC969 flags=3 none=0 e=1:000829B3:1,1:000829B3:1,1:000829B3:1,1:0006DC9D:1,1:0006DC9D:1\n";
        lo += &npc("00030001", "00030002", true);
        for (f, _) in [("00031001", 1), ("00031005", 5), ("00031009", 9), ("00031014", 14)] {
            lo += &npc(f, "00000000", false);
        }
        lo += "N 00030002 flags=0 none=0 e=1:00031001:1,5:00031005:1,9:00031009:1,14:00031014:1\n";
        Box::leak(Box::new(Catalog::new(Box::leak(lo.into_boxed_str()), "").expect("catalog")))
    }

    pub(crate) const WORLD: &str = "T 00105A35 ACHR\nT 00105A36 ACHR\nT 00200001 ACHR\nT 00200002 ACHR\nT 00012345 REFR\n\
C 00009771 00000000 0000003C 0 3 -13 0\nC 000AAAA1 00000000 00000000 1 0 0 0\n\
R 00105A35 000EC968 00009771 13240.3 -53927.8 933.0 0 0 5.4\n\
R 00105A36 000EC968 00009771 13300.0 -53900.0 933.0 0 0 0\n\
R 00200001 00030001 000AAAA1 10 20 0 0 0 0\n\
R 00200002 000829B3 000AAAA1 30 20 0 0 0 0\n\
R 00012345 000EC968 00009771 1 2 3 0 0 0\n";

    fn picks(seed: u64) -> Picks {
        let cat = catalog();
        Picks::new(true, seed, Some(cat), placed_from_world(WORLD, |b| cat.leveled_template(b)))
    }

    #[test]
    fn world_txt_gives_the_placed_leveled_actors_only() {
        let p = picks(1);
        assert_eq!(p.refs.len(), 3, "two critters and the bandit; not the plain Fox's reference, not a REFR");
        let c = p.placed(0x105A35).unwrap();
        assert_eq!((c.base, c.list, c.cell, c.space, c.interior), (0xEC968, 0xEC969, 0x9771, 0x3C, false));
        assert_eq!(p.placed(0x200001).unwrap().space, 0xAAAA1, "an interior's space is the cell");
        assert_eq!(p.due_near(0x3C, [13000.0, -54000.0, 0.0]).len(), 2);
        assert!(p.due_near(0x3C, [13000.0 + 2.0 * RADIUS, -54000.0, 0.0]).is_empty(), "far: not yet");
        assert_eq!(p.due_near(0xAAAA1, [9999.0, 9999.0, 0.0]), vec![0x200001], "an interior: all of it");
    }

    #[test]
    fn the_roll_is_the_lists_rule_and_deterministic() {
        let cat = catalog();
        let p = picks(7);
        let b = *p.placed(0x200001).unwrap();
        // flag 0x1 off: only the highest entry at or below the level
        assert_eq!(roll(cat, &b, 0x200001, 1, 7), Some(0x31001));
        assert_eq!(roll(cat, &b, 0x200001, 8, 7), Some(0x31005));
        assert_eq!(roll(cat, &b, 0x200001, 30, 7), Some(0x31014));
        // the critter: a Fox or a Rabbit, the same every call; across seeds and references both come up
        let c = *p.placed(0x105A35).unwrap();
        let mut seen = BTreeSet::new();
        for seed in 0..64u64 {
            let a = roll(cat, &c, 0x105A35, 1, seed).unwrap();
            assert_eq!(roll(cat, &c, 0x105A35, 1, seed), Some(a));
            seen.insert(a);
        }
        assert_eq!(seen, [0x6DC9D, 0x829B3].into_iter().collect(), "both kinds come up across campaigns");
    }

    #[test]
    fn campaign_seed_is_fixed_by_the_campaign() {
        assert_eq!(campaign_seed("name=x\nseed=00000000000000FF\n", "x"), 0xFF);
        let a = campaign_seed("name=x\ncreated=1700000000\n", "x");
        assert_eq!(a, campaign_seed("name=x\ncreated=1700000000\n", "x"));
        assert_ne!(a, campaign_seed("name=x\ncreated=1700000001\n", "x"));
        assert_ne!(a, campaign_seed("name=y\ncreated=1700000000\n", "y"));
    }

    #[test]
    fn built_on_a_thread_a_cell_attached_meanwhile_is_rolled_once_built() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let mut p = Picks::building(move || {
            rx.recv().ok(); // (held until the cell is attached: the server serves while this builds)
            picks(9)
        });
        assert!(!p.on && p.is_building() && p.due_in_cell(0xAAAA1).is_empty(), "off, rolling nothing, while it builds");
        assert!(p.poll().is_none(), "the first poll starts the thread");
        assert!(p.poll().is_none());
        p.note_near(0xAAAA1);
        tx.send(()).unwrap();
        let mut line = None;
        for _ in 0..500 {
            line = p.poll();
            if line.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(line.is_some_and(|l| l.starts_with("leveled: on:")));
        assert!(p.on && !p.is_building());
        assert_eq!(p.take_pending(), vec![0x200001], "the cell attached while it built: due at the next pass");
        assert!(p.poll().is_none(), "taken in once");
    }

    #[test]
    fn resolve_tells_every_game_once_and_never_rolls_again() {
        let mut pipe = Pipe::open(None, 1);
        let mut p = picks(42);
        let due = p.due_near(0x3C, [13240.0, -53927.0, 0.0]);
        // no level yet: waits, then level 1
        let (o, _) = p.resolve(&mut pipe, &due, &[], 0.0);
        assert!(o.is_empty());
        let (o, lines) = p.resolve(&mut pipe, &due, &[], LEVEL_WAIT + 0.1);
        assert_eq!(o.len(), 2, "{lines:?}");
        assert!(o.iter().all(|o| o.to.is_none() && o.name == "set" && o.payload.starts_with("lvl ")), "{:?}", o);
        // again (the same pass, a later one, another player's approach, a level change): nothing new
        let (o, _) = p.resolve(&mut pipe, &due, &[30, 30, 30], 10.0);
        assert!(o.is_empty());
        assert!(p.due_near(0x3C, [13240.0, -53927.0, 0.0]).is_empty());
        let v = pipe.fact(CLASS, 0x105A35).unwrap().0 as u32;
        assert!(v == 0x829B3 || v == 0x6DC9D);
    }

    /// (r1034, --sim-leveled-pick) a scene's named pick is told as it stands, only for its reference; with none named every pick is the list's.
    #[test]
    fn a_scene_names_a_pick_and_play_never_does() {
        assert_eq!(parse_named("00105A35=000A91A0,0x105A33=829B3"), BTreeMap::from([(0x105A35, 0xA91A0), (0x105A33, 0x829B3)]));
        assert!(parse_named("").is_empty() && parse_named("00105A35").is_empty() && parse_named("zz=1,1=0").is_empty());
        for on in [true, false] {
            let mut pipe = Pipe::open(None, 1);
            let mut p = picks(42);
            if on {
                p.name(parse_named("00105A35=000A91A0"));
            }
            let due = p.due_near(0x3C, [13240.0, -53927.0, 0.0]);
            let (o, lines) = p.resolve(&mut pipe, &due, &[1], 0.0);
            assert_eq!(o.len(), 2, "{lines:?}");
            assert_eq!(lines.iter().filter(|l| l.contains("--sim-leveled-pick")).count(), usize::from(on), "{lines:?}");
            for &r in &due {
                let v = pipe.fact(CLASS, r).unwrap().0 as u32;
                assert_eq!(v == 0xA91A0, on && r == 0x105A35, "{r:08X} is {v:08X}");
            }
        }
    }

    /// Every player's game gets the same pick: one `set` to everyone (to: None), and two servers of one campaign (the same seed) roll the
    /// same NPC_ for every reference, whatever order the references came due in.
    #[test]
    fn every_player_gets_the_same_pick() {
        let (mut a, mut b) = (picks(0xC0FFEE), picks(0xC0FFEE));
        let (mut pa, mut pb) = (Pipe::open(None, 1), Pipe::open(None, 2));
        let mut due = a.due_near(0x3C, [13240.0, -53927.0, 0.0]);
        let (oa, _) = a.resolve(&mut pa, &due, &[3, 1, 1], 0.0);
        due.reverse();
        let (ob, _) = b.resolve(&mut pb, &due, &[3, 1, 1], 0.0);
        assert!(oa.iter().all(|o| o.to.is_none()), "told to every game at once");
        for r in [0x105A35, 0x105A36] {
            assert_eq!(pa.fact(CLASS, r).map(|f| f.0), pb.fact(CLASS, r).map(|f| f.0), "{r:08X}");
        }
        assert_eq!(oa.len(), ob.len());
        // the party level is floor((max + mean) / 2): levels 10, 4, 4 roll as 8 (the bandit list's level-5 entry, not 9's)
        let mut c = picks(1);
        let mut pc = Pipe::open(None, 1);
        c.resolve(&mut pc, &[0x200001], &[10, 4, 4], 0.0);
        assert_eq!(pc.fact(CLASS, 0x200001).map(|f| f.0 as u32), Some(0x31005));
    }

    /// A game that joins late (or comes back) is told every pick by the ledger's replay, in order, before `ready`.
    #[test]
    fn a_late_joiner_is_told_by_the_replay() {
        let mut pipe = Pipe::open(None, 1);
        let mut p = picks(5);
        let due = p.due_near(0x3C, [13240.0, -53927.0, 0.0]);
        p.resolve(&mut pipe, &due, &[1], 0.0);
        let replay = pipe.replay();
        let told: Vec<&str> = replay.iter().filter(|o| o.name == "set" && o.payload.starts_with("lvl ")).map(|o| o.payload.as_str()).collect();
        assert_eq!(told.len(), 2, "{replay:?}");
        let v = pipe.fact(CLASS, 0x105A35).unwrap().0;
        assert!(told.iter().any(|t| t.starts_with(&format!("lvl 00105A35 {v} a "))), "{told:?}");
    }

    /// A restart of the campaign's server keeps every pick (state.txt) and rolls none of them again, even at another party level; a
    /// reference first due after the restart is rolled then, at the party's level then.
    #[test]
    fn a_restart_keeps_the_picks_and_a_level_change_does_not_reroll() {
        let dir = std::env::temp_dir().join(format!("sk-leveled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.txt");
        let first = {
            let mut pipe = Pipe::open(Some(path.clone()), 1);
            let mut p = picks(9);
            p.resolve(&mut pipe, &[0x105A35, 0x105A36], &[1], 0.0);
            assert_eq!(pipe.fact(CLASS, 0x200001), None, "the inn's bandit is not due yet");
            (pipe.fact(CLASS, 0x105A35).unwrap().0, pipe.fact(CLASS, 0x105A36).unwrap().0)
        };
        let mut pipe = Pipe::open(Some(path.clone()), 2);
        let mut p = picks(9);
        assert_eq!((pipe.fact(CLASS, 0x105A35).unwrap().0, pipe.fact(CLASS, 0x105A36).unwrap().0), first, "state.txt has them");
        let (o, _) = p.resolve(&mut pipe, &[0x105A35, 0x105A36], &[40, 40, 40], 1.0);
        assert!(o.is_empty(), "not rolled again after the restart: {o:?}");
        // the party is level 20 now: a reference first due now rolls at 20 (the list's level-14 entry)
        let (o, _) = p.resolve(&mut pipe, &[0x200001], &[20, 20, 20], 2.0);
        assert_eq!(o.len(), 1);
        assert_eq!(pipe.fact(CLASS, 0x200001).map(|f| f.0 as u32), Some(0x31014));
        // and it keeps that once the party levels again
        let (o, _) = p.resolve(&mut pipe, &[0x200001], &[1], 3.0);
        assert!(o.is_empty());
        assert_eq!(pipe.fact(CLASS, 0x200001).map(|f| f.0 as u32), Some(0x31014));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (this machine's export, skipped without it) world.txt's placed leveled actors and the cave's critter of round 120's leg: one of
    /// its list's two kinds, the same for one campaign seed every time.
    #[test]
    fn the_export_s_placed_leveled_actors() {
        let (Some(cat), Some(text)) = (crate::simhost::loadout_catalog(), crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok())) else {
            eprintln!("no loadout.txt / world.txt here: skipped");
            return;
        };
        let p = Picks::installed(true, 1, Some(&text), Some(cat));
        assert!(p.refs.len() > 1000, "{}", p.describe());
        let c = *p.placed(0x105A35).expect("the critter 00105A35");
        assert_eq!((c.base, c.list), (0xEC968, 0xEC969));
        let a = roll(cat, &c, 0x105A35, 1, 1).expect("a pick");
        assert!(a == 0x829B3 || a == 0x6DC9D, "{a:08X}");
        assert_eq!(roll(cat, &c, 0x105A35, 1, 1), Some(a));
        // every placed leveled actor gives an NPC_ at level 1 and at 50 (no list here has a none chance)
        let none = p.refs.iter().filter(|(r, x)| roll(cat, x, **r, 1, 1).is_none() || roll(cat, x, **r, 50, 1).is_none()).count();
        assert_eq!(none, 0, "of {}", p.refs.len());
    }

    /// A game never sets a pick: its `lvl` report (its own engine's roll) is refused and it is told the ledger's.
    #[test]
    fn a_games_own_roll_is_refused() {
        let mut pipe = Pipe::open(None, 1);
        let mut p = picks(3);
        p.resolve(&mut pipe, &[0x105A35], &[1], 0.0);
        let v = pipe.fact(CLASS, 0x105A35).unwrap().0;
        let other = if v as u32 == 0x829B3 { 0x6DC9D } else { 0x829B3 };
        let (o, line) = pipe.on_change(2, &format!("lvl 00105A35 {other} p 00000000 0000003C 00009771 1"), 1.0, crate::statepipe::Ctx::default());
        assert!(line.contains("only the server sets it"), "{line}");
        assert!(o.iter().any(|o| o.name == "deny" && o.to == Some(2)));
        assert!(o.iter().any(|o| o.name == "set" && o.payload.starts_with(&format!("lvl 00105A35 {v} "))), "{o:?}");
        assert_eq!(pipe.fact(CLASS, 0x105A35).unwrap().0, v);
        // off: nothing rolled, nothing told
        let mut off = Picks::new(false, 3, Some(catalog()), placed_from_world(WORLD, |b| catalog().leveled_template(b)));
        let mut pipe = Pipe::open(None, 1);
        assert!(!off.on);
        assert!(off.resolve(&mut pipe, &[0x105A35], &[1], 0.0).0.is_empty());
    }

    /// (r900, `SK_LEVELED_STREAMED`, streamnpcs `SK_REASK_ON_PICK`) the streamed cells' actors that are placed leveled references and not
    /// rolled are due (others are not); a roll, and a ledger hit, are told once as landed.
    #[test]
    fn r900_streamed_actors_are_due_and_their_picks_land() {
        let mut pipe = Pipe::open(None, 1);
        let mut p = picks(7);
        assert_eq!(p.due_of([0x105A35, 0x12345]), vec![0x105A35], "a placed leveled reference only");
        let (_, _) = p.resolve(&mut pipe, &[0x105A35], &[], 0.0);
        assert!(p.take_landed().is_empty(), "waiting for a level: nothing landed");
        p.resolve(&mut pipe, &[0x105A35], &[1], 1.0);
        assert_eq!(p.take_landed(), vec![0x105A35], "rolled: landed");
        assert!(p.take_landed().is_empty(), "told once");
        assert!(p.due_of([0x105A35]).is_empty(), "rolled: not due again");
        // a restart: the ledger has it, found and told as landed
        let mut q = picks(7);
        q.resolve(&mut pipe, &[0x105A35], &[1], 2.0);
        assert_eq!(q.take_landed(), vec![0x105A35]);
    }
}
