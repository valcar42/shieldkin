//! (r1098, 2026-12-27) Where a dead placed character lies. A dead body is a server-run character too: the server says its place, every game shows it there.
//!
//! Before this the server told its games only that a placed character is dead (the ledger's `death` fact, filed under the cell it died in), and forgot the place
//! when the fight handed the body back. A game that was not there had two faults, both in stall-mq105-10-travel (d474c, 28 Dec, two wolves):
//! - a placed reference is in a game's memory only once its HOME cell has loaded there. 0008222E's home is grid (19,-10); it was led to (19,-13) and died
//!   there. The host came up to that cell and never had the reference: no body in the attached cell, `DESYNC #3 cell 00009742` to the end.
//! - 000DC8DE (home (9,-4), dead in (9,-5)): Bjorn's game had no body for 18 s; then the home cell loaded, and the death killed the wolf where the save has it,
//!   1,750 units from where it lies on the two other screens.
//!
//! The word: `shieldkin.npc lies`, tokens `FORM:SPACE:X:Y:Z:YAW:BASE`; `FORM:-` it lies nowhere any more (the ledger has it alive). A durable fact: told to every
//! game when it dies, whole to a joiner or a resumed game, kept beside the ledger (`corpses.txt`). BASE is the NPC_ the server rolled, for the game that has to
//! make the body (client/src/CorpseRules.h).
//!
//! And the LIVING one (r1100, `Standing`): the same reference missing from a game's memory while the character is alive. r1048's evidence, 25 Dec 23:41: the deer
//! 000DC552 fought beside the whole party; the host's engine had let its reference go and the host saw nothing for 45 s, the two others, 341 and 1,473 units
//! from it, saw it all the while. Where it is and what it does every game has from the stream (`npc server`, the batches); what a game cannot know is whom to make.
//! So `shieldkin.npc stands`, tokens `FORM:BASE` (the NPC_ it is on every screen; a body may be made of it), `FORM:-` (no body of it any more: dead, disabled, no
//! driver, or the story's now). One mechanism: the client keeps both words in one record and the body made for a living one is the one that dies and lies.
//!
//! And a character the server made (r1177, `SK_CORPSE_REST`): its spawn is its body in every game, and that body is held to the place. Not here: a flyer killed
//! in the air (it falls: `Fights::lies_at`).
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// `SK_CORPSE_PLACE` (default on; 0: off, as before): the server says where a dead placed character lies.
pub fn on() -> bool {
    std::env::var("SK_CORPSE_PLACE").map_or(true, |v| v.trim() != "0") // (r1098, 12-27) default on; 0: off
}

/// `SK_DRAGON_LIES` (default on; 0: off, as before): a dragon killed on the ground lies there, told like any other body. Every flyer was left out, so of
/// Sahloknir (leg 06, batch-1230-0132) and Mirmulnir no game had the server's word: one that came later, or had him unloaded, showed him anywhere.
/// It moves no body on a screen: there each engine's own ragdoll comes to rest (client CorpseRules.h, CorpseMoveShown 0).
pub fn dragon_lies_on() -> bool {
    std::env::var("SK_DRAGON_LIES").map_or(true, |v| v.trim() != "0") // (r1149, 12-30)
}

/// `SK_CORPSE_REST` (default on; 0: off, as before): the server says a rest place for every body, and one a body can rest at, for the games to hold theirs to
/// (client `[Experimental] CorpseHold`). Origin: legs 00-06 on g12p, 30 Dec: bodies 2 to 35 m apart between screens. Three parts:
/// - a leveled character a script kills before its roll is rolled first: `lies` went out only with a kind known, so three of leg 06's soldiers
///   (0002E709, 0002E70A and one more, killed 104 s before their roll) had no place on any screen, up to 31 m apart;
/// - the place a character died at is put on the server's own ground (`settle`): one killed in a jump, a fall or on a stair's air would be held there;
/// - a character the server made (a fight's reinforcement, FE000001, 9.9 m) is told too. Its spawn stays its body: a game only holds it, never makes one.
pub fn rest_on() -> bool {
    std::env::var("SK_CORPSE_REST").map_or(true, |v| v.trim() != "0") // (r1177, 12-30) default on; 0: off
}

/// Over the ground by more than this: it is dropped to it. Under this a body's own height and a slope's step.
pub const REST_OVER: f32 = 40.0;
/// How far over the place the ground is looked for first (sk-sim nav COLLISION_DEPTH: over the feet, under any ceiling), then how far for one under the floor.
pub const REST_LIFT: f32 = 60.0;
pub const REST_LIFT_HIGH: f32 = 300.0;
pub const REST_DEPTH: f32 = 20000.0;

/// What the ground check made of a death place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rest {
    /// on the ground already
    Stands,
    /// moved to this height: down from the air, or up from under the floor
    To(f32),
    /// the server holds no collision there, or finds no ground under or just over it: told as it is
    Unknown,
}

/// (r1177) Where a body that died at height `z` rests. `floor`: the first surface down from the lift over the place, no deeper than the depth.
pub fn settle(z: f32, floor: &dyn Fn(f32, f32) -> Option<f32>) -> Rest {
    match floor(REST_LIFT, REST_DEPTH) {
        Some(f) if z - f > REST_OVER => Rest::To(f),
        Some(_) => Rest::Stands,
        None => floor(REST_LIFT_HIGH, REST_DEPTH).map_or(Rest::Unknown, Rest::To),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lie {
    pub space: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    /// the NPC_ it is on every screen (the server's pick for a leveled one)
    pub base: u32,
}

/// `SK_LIVING_PLACE` (default on; 0: off, as before): the server says which living placed characters a game may make a body of.
pub fn living_on() -> bool {
    std::env::var("SK_LIVING_PLACE").map_or(true, |v| v.trim() != "0") // (r1100, 12-28) default on; 0: off
}

/// `SK_BODIES_WHILE_HELD` (default on; 0: off, as before): both words go out while the party votes too. They were said from the story's step, which stands
/// still during a vote's hold (pause.rs). g12d's Helgen section, 30 Dec 00:06:42: the last player walked into the keep, the outdoor region ended and rabbit
/// 00105984 left the server's list; the keep's vote opened in the same tick, and `00105984:-` went out only when it was over, 11.5 s later. All that while
/// the host's game had the body made for it, with nobody's word on it.
pub fn while_held_on() -> bool {
    std::env::var("SK_BODIES_WHILE_HELD").map_or(true, |v| v.trim() != "0") // (r1143, 12-30) default on; 0: off
}

/// `SK_SCRIPT_KILL_TOLD` (default on; 0: off, as before): a placed character a script of the story's kills is dead in every game. The server ran the script's
/// `Actor.Kill` in its own story only: the region let the dead one go and no game was told, so each held it standing, alive, with nobody's word on it. Every
/// Helgen run of 29-30 Dec: MQ101DragonAttack 103's Fragment_297 kills the Stormcloak 000F820E as Alduin breaks the tower's wall; he stood on all three
/// screens, 100 to 470 units from the players, until 120 disabled him. The same: MQ106GuardScript's three guards at Kynesgrove, C00GiantAttack's giant.
pub fn script_kill_told_on() -> bool {
    std::env::var("SK_SCRIPT_KILL_TOLD").map_or(true, |v| v.trim() != "0") // (r1147, 12-30) default on; 0: off
}

/// `SK_DEAD_FLAG_TOLD` (default on; 0: off, as before): the server's death of a placed character is also said where a game's Story Guardian looks. The Guardian
/// (client Story.cpp) puts a dead one back up when a running quest's alias holds it, it has a crime faction and no fight of the party's killed it, unless
/// the game's NPC stream has it dead (sk::net::coop::GuardianRestores, `npcs::ServerSaysDead`). It never asks the ledger. A character a script kills is in no
/// stream: leg 06 on g12i (batch-1230-0546), Kynesgrove's six guards of MQ106GuardScript died by the ledger's fact, the Guardian raised each 25 ms later, the
/// client's DeadStayDead killed them again, and after three seconds they stood alive on all three screens for minutes, 12 state desyncs. Now every
/// such death goes with an NPC batch whose entry has the dead flag, before the fact, and again every `DEAD_FLAG_EVERY` while a running quest
/// holds the dead one (a game drops a record it hears nothing of for 2 s, and one that loads the body later asks then). The batch's space is 0: no
/// place is said by it (the client's Fetch, PlaceAway and AwayStill leave such a record alone), where the body lies is `lies`' word.
pub fn dead_flag_told_on() -> bool {
    std::env::var("SK_DEAD_FLAG_TOLD").map_or(true, |v| v.trim() != "0") // (r1160, 12-30) default on; 0: off
}

/// Seconds between two sayings of the dead flag: well under the client's kReleaseAfter (Npcs.cpp, 2 s).
pub const DEAD_FLAG_EVERY: f64 = 0.5;
/// Said for this long after the death, or after the last running quest let the dead one go: a game asks its own quests who holds whom every 5 s only.
pub const DEAD_FLAG_AFTER: f64 = 10.0;

/// Who is said dead by the stream's flag, and until when.
#[derive(Default)]
pub struct DeadFlags {
    until: BTreeMap<u32, f64>,
    at: f64,
    turn: u32,
}

impl DeadFlags {
    /// The ledger's death fact of `form` goes out now. Whether the flag goes with it (true dead: the flag; true alive: it was flagged, and is said alive first,
    /// or a game would kill the risen one again by the old flag).
    pub fn told(&mut self, form: u32, dead: bool, now: f64) -> bool {
        if form == 0 || form >= 0xFD00_0000 {
            return false; // (a created one's spawn is its body: phantoms.rs, servermade.rs)
        }
        if dead {
            self.until.insert(form, now + DEAD_FLAG_AFTER);
            return true;
        }
        self.until.remove(&form).is_some()
    }

    /// Whether the flags are due again.
    pub fn due(&mut self, now: f64) -> bool {
        let due = now - self.at >= DEAD_FLAG_EVERY || now < self.at;
        if due {
            self.at = now;
            self.turn = (self.turn + 1) % Self::TURNS;
        }
        due
    }

    /// Who holds a dead one is a walk of every running quest's aliases: each is asked at every tenth saying (5 s, as often as a game asks), not all at once.
    const TURNS: u32 = 10;
    pub fn asked_now(&self, form: u32) -> bool {
        form % Self::TURNS == self.turn
    }

    /// Everyone to be said dead now: `held` (dead by the ledger, held by a running quest) from now on, and those whose time is not over and who are still `dead`.
    pub fn now(&mut self, held: impl IntoIterator<Item = u32>, dead: impl Fn(u32) -> bool, now: f64) -> Vec<u32> {
        for f in held {
            self.until.insert(f, now + DEAD_FLAG_AFTER);
        }
        self.until.retain(|&f, &mut t| now < t && dead(f));
        self.until.keys().copied().collect()
    }
}

/// The placed characters a story outcome's timeline has its scripts kill (`kill XXXXXXXX`, sk-papyrus natives.rs `Actor.Kill`), each once. Never the player, and
/// not a created one: its spawn is its body (a trial's phantom falls by phantoms.rs).
pub fn script_kills(events: &[String]) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    for f in events.iter().filter_map(|e| u32::from_str_radix(e.strip_prefix("kill ")?, 16).ok()) {
        if f != 0x14 && f != 0 && f < 0xFD00_0000 && !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// What the server knows of a character it drives, for `may_stand`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Living {
    /// the NPC_ it is on every screen: the server's roll for a leveled one; 0: not known (not rolled yet)
    pub base: u32,
    pub dead: bool,
    /// the story has it standing in the world
    pub enabled: bool,
    /// a running quest's alias holds it
    pub alias: bool,
    /// essential or protected
    pub kept_alive: bool,
    /// its NPC_ is one person (ACBS 0x20)
    pub unique: bool,
    pub flies: bool,
}

/// Whether a game that lacks its reference may make a body of it. Never a story character: an alias's, an essential, a protected or a unique one is only ever
/// its own reference. A flyer is left out, as its corpse is.
pub fn may_stand(form: u32, l: &Living) -> bool {
    form != 0 && form < 0xFD00_0000 && l.base != 0 && l.base < 0xFD00_0000 && l.enabled && !(l.dead || l.alias || l.kept_alive || l.unique || l.flies)
}

/// The living ones every game was told of: form -> NPC_. A fact for the life of this server's run: which ones it drives is of the run.
#[derive(Default)]
pub struct Standing {
    by: BTreeMap<u32, u32>,
    /// those told once and over since: said again to a game that comes back, which may have missed it and would keep that body for good
    over: BTreeSet<u32>,
}

impl Standing {
    /// `now`: every one that may stand now. The words for every game: what is new or another kind, and what is over.
    pub fn follow(&mut self, now: BTreeMap<u32, u32>) -> Vec<String> {
        let over = self.by.keys().filter(|f| !now.contains_key(f)).map(|f| format!("{f:08X}:-"));
        let new = now.iter().filter(|(f, b)| self.by.get(f) != Some(b)).map(|(f, b)| format!("{f:08X}:{b:08X}"));
        let words: Vec<String> = over.chain(new).collect();
        self.over.extend(self.by.keys().copied());
        self.over.retain(|f| !now.contains_key(f));
        self.by = now;
        words.chunks(PER_MESSAGE).map(|c| c.join(" ")).collect()
    }

    /// Everything, for a game that joins or comes back.
    pub fn replay(&self) -> Vec<String> {
        let all: Vec<String> = self.over.iter().map(|f| format!("{f:08X}:-")).chain(self.by.iter().map(|(f, b)| format!("{f:08X}:{b:08X}"))).collect();
        all.chunks(PER_MESSAGE).map(|c| c.join(" ")).collect()
    }

    pub fn len(&self) -> usize {
        self.by.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by.is_empty()
    }
}

/// At most this many in one message.
const PER_MESSAGE: usize = 40;

#[derive(Default)]
pub struct Corpses {
    by: BTreeMap<u32, Lie>,
    path: Option<PathBuf>,
}

fn token(form: u32, l: &Lie) -> String {
    format!("{form:08X}:{:08X}:{:.1}:{:.1}:{:.1}:{:.4}:{:08X}", l.space, l.pos[0], l.pos[1], l.pos[2], l.yaw, l.base)
}

fn parse(t: &str) -> Option<(u32, Lie)> {
    let w: Vec<&str> = t.trim().split(':').collect();
    let [form, space, x, y, z, yaw, base] = w[..] else { return None };
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let real = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
    Some((hex(form)?, Lie { space: hex(space)?, pos: [real(x)?, real(y)?, real(z)?], yaw: real(yaw)?, base: hex(base)? }))
}

impl Corpses {
    /// Kept in `path` (the campaign's corpses.txt) and restored from it, each only while `dead` (the ledger) still has it dead.
    pub fn open(path: Option<PathBuf>, dead: impl Fn(u32) -> bool) -> Corpses {
        let by = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map_or_else(BTreeMap::new, |t| t.lines().filter_map(parse).filter(|(f, _)| dead(*f)).collect());
        Corpses { by, path }
    }

    pub fn len(&self) -> usize {
        self.by.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by.is_empty()
    }

    pub fn at(&self, form: u32) -> Option<&Lie> {
        self.by.get(&form)
    }

    /// `form` died and lies there. The word for every game; None: nothing to say (no place or base known, or said so already; `made` off: a character the
    /// server made). A made one is told to a joiner too, and not kept beside the ledger: its id is this run's.
    pub fn died(&mut self, form: u32, lie: Lie, made: bool) -> Option<String> {
        if form == 0 || (form >= 0xFD00_0000 && !made) || lie.space == 0 || lie.base == 0 || self.by.get(&form) == Some(&lie) {
            return None;
        }
        self.by.insert(form, lie);
        self.save();
        Some(token(form, &lie))
    }

    /// Those the ledger no longer has dead lie nowhere. The words for every game.
    pub fn follow(&mut self, dead: impl Fn(u32) -> bool) -> Vec<String> {
        let up: Vec<u32> = self.by.keys().copied().filter(|&f| !dead(f)).collect();
        for f in &up {
            self.by.remove(f);
        }
        if !up.is_empty() {
            self.save();
        }
        up.chunks(PER_MESSAGE).map(|c| c.iter().map(|f| format!("{f:08X}:-")).collect::<Vec<_>>().join(" ")).collect()
    }

    /// Everything, for a game that joins or comes back.
    pub fn replay(&self) -> Vec<String> {
        let all: Vec<String> = self.by.iter().map(|(&f, l)| token(f, l)).collect();
        all.chunks(PER_MESSAGE).map(|c| c.join(" ")).collect()
    }

    fn save(&self) {
        let Some(p) = &self.path else { return };
        let text: String = self.by.iter().filter(|(&f, _)| f < 0xFD00_0000).map(|(&f, l)| token(f, l) + "\n").collect();
        let tmp = p.with_extension("txt.new");
        if let Err(e) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, p)) {
            println!("corpses: {} not written: {e}", p.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// d474c's first wolf, where the two games that were there had its body.
    const WOLF: u32 = 0x000D_C8DE;
    const LIES: Lie = Lie { space: 0x3C, pos: [36948.0, -16889.0, -4274.0], yaw: 1.5, base: 0x0002_3ABE };

    #[test]
    fn a_death_is_said_once_with_its_place_and_told_to_a_joiner() {
        let mut c = Corpses::default();
        assert_eq!(c.died(WOLF, LIES, false).as_deref(), Some("000DC8DE:0000003C:36948.0:-16889.0:-4274.0:1.5000:00023ABE"));
        assert_eq!(c.died(WOLF, LIES, false), None, "said once");
        assert_eq!(c.replay(), vec![token(WOLF, &LIES)]);
        assert_eq!(parse(&token(WOLF, &LIES)), Some((WOLF, LIES)));
    }

    /// (r1177) The first surface at or under `z + lift`, no deeper than `depth`, of floors at these heights.
    fn floors(z: f32, at: &'static [f32]) -> impl Fn(f32, f32) -> Option<f32> {
        move |lift, depth| at.iter().copied().filter(|f| *f <= z + lift && z - f <= depth).max_by(f32::total_cmp)
    }

    #[test]
    fn a_death_place_is_put_on_the_ground() {
        assert_eq!(settle(100.0, &floors(100.0, &[98.0, 500.0])), Rest::Stands, "on the floor, a ceiling over it");
        assert_eq!(settle(100.0, &floors(100.0, &[130.0])), Rest::Stands, "feet a step in the ground: a stair, a slope");
        assert_eq!(settle(300.0, &floors(300.0, &[98.0])), Rest::To(98.0), "killed in a jump, or over a pit: where it falls to");
        assert_eq!(settle(-150.0, &floors(-150.0, &[98.0])), Rest::To(98.0), "under the floor: on it");
        assert_eq!(settle(100.0, &|_, _| None), Rest::Unknown, "no collision there: told as it is");
    }

    #[test]
    fn a_made_character_is_told_and_not_kept_over_a_restart() {
        let dir = std::env::temp_dir().join(format!("sk-corpses-made-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("corpses.txt");
        let mut c = Corpses::open(Some(path.clone()), |_| true);
        assert!(c.died(0xFE00_0001, LIES, true).is_some_and(|w| w.starts_with("FE000001:0000003C:")));
        c.died(WOLF, LIES, true);
        assert_eq!(c.replay().join(" ").matches(':').count(), 12, "a joiner is told both");
        let again = Corpses::open(Some(path.clone()), |_| true);
        assert_eq!((again.at(0xFE00_0001), again.at(WOLF)), (None, Some(&LIES)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_made_character_or_an_unknown_place_is_not_said() {
        let mut c = Corpses::default();
        assert_eq!(c.died(0xFE00_0001, LIES, false), None, "its spawn is its body");
        assert_eq!(c.died(0xFD00_0046, LIES, false), None);
        assert_eq!(c.died(WOLF, Lie { space: 0, ..LIES }, false), None);
        assert_eq!(c.died(WOLF, Lie { base: 0, ..LIES }, false), None, "no game could make it");
        assert!(c.is_empty() && c.replay().is_empty());
    }

    #[test]
    fn one_the_ledger_has_alive_lies_nowhere() {
        let mut c = Corpses::default();
        c.died(WOLF, LIES, false);
        assert!(c.follow(|_| true).is_empty() && c.at(WOLF).is_some());
        assert_eq!(c.follow(|_| false), vec!["000DC8DE:-".to_string()]);
        assert!(c.at(WOLF).is_none() && c.follow(|_| false).is_empty());
    }

    #[test]
    fn a_restarted_server_still_knows_where_each_lies_and_drops_one_alive() {
        let dir = std::env::temp_dir().join(format!("sk-corpses-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("corpses.txt");
        let mut c = Corpses::open(Some(path.clone()), |_| true);
        c.died(WOLF, LIES, false);
        c.died(0x0008_222E, Lie { pos: [81616.0, -50301.0, 6316.0], ..LIES }, false);
        let again = Corpses::open(Some(path.clone()), |f| f == WOLF);
        assert_eq!((again.at(WOLF), again.len()), (Some(&LIES), 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_scripts_kills_are_read_from_its_timeline() {
        let e: Vec<String> = ["stage MQ101DragonAttack 103", "kill 000F820E", "kill 00000014", "kill FE000001", "resurrect 0005329E", "kill 000F820E", "kill x"].map(String::from).into();
        assert_eq!(script_kills(&e), vec![0x000F_820E], "a placed one, once; never the player nor a created one");
    }

    /// (r1160) A death is flagged at once, for as long as a quest holds the dead one and a while after; one alive again is said so once.
    #[test]
    fn the_dead_flag_goes_with_the_death_and_lasts_while_a_quest_holds_it() {
        const GUARD: u32 = 0x0002_E702;
        let mut d = DeadFlags::default();
        assert!(d.told(GUARD, true, 100.0));
        assert!(!d.told(0xFE00_0001, true, 100.0), "a created one's spawn is its body");
        assert!(!d.told(WOLF, false, 100.0), "never flagged: nothing to take back");
        assert!(d.due(100.0) && !d.due(100.4) && d.due(100.5));
        let turns = (0..10).filter(|k| d.due(101.0 + *k as f64 * 0.5) && d.asked_now(GUARD)).count();
        assert_eq!(turns, 1, "asked who holds it once in 5 s, inside DEAD_FLAG_AFTER");
        assert_eq!(d.now([GUARD], |_| true, 200.0), vec![GUARD], "held: from now on, a death of long ago too (a restored campaign)");
        assert_eq!(d.now([], |_| true, 209.0), vec![GUARD], "let go of a moment ago: the games ask their quests every 5 s");
        assert_eq!(d.now([], |_| true, 210.0), Vec::<u32>::new());
        assert!(d.told(GUARD, true, 300.0) && d.told(GUARD, false, 301.0), "alive again: said once");
        assert!(!d.told(GUARD, false, 302.0) && d.now([], |_| true, 302.0).is_empty());
        assert!(d.told(GUARD, true, 400.0) && d.now([], |_| false, 401.0).is_empty(), "no longer dead by the server");
    }

    /// r1048's deer 000DC552, and who is never made a body of.
    #[test]
    fn a_living_one_may_stand_and_a_story_character_never() {
        let deer = Living { base: 0x000C_F89D, enabled: true, ..Default::default() };
        assert!(may_stand(0x000D_C552, &deer));
        for (why, l) in [
            ("not rolled yet", Living { base: 0, ..deer }),
            ("dead: `lies` says it", Living { dead: true, ..deer }),
            ("disabled by the story", Living { enabled: false, ..deer }),
            ("a quest's alias has it", Living { alias: true, ..deer }),
            ("essential or protected", Living { kept_alive: true, ..deer }),
            ("one person", Living { unique: true, ..deer }),
            ("a flyer", Living { flies: true, ..deer }),
        ] {
            assert!(!may_stand(0x000D_C552, &l), "{why}");
        }
        assert!(!may_stand(0xFE00_0001, &deer) && !may_stand(0xFD00_0046, &deer) && !may_stand(0, &deer), "its spawn is its body");
    }

    #[test]
    fn who_stands_is_said_once_again_when_it_changes_and_whole_to_a_joiner() {
        let mut s = Standing::default();
        let two = BTreeMap::from([(WOLF, 0x0002_3ABE), (0x000D_C552, 0x000C_F89D)]);
        assert_eq!(s.follow(two.clone()), vec!["000DC552:000CF89D 000DC8DE:00023ABE".to_string()]);
        assert!(s.follow(two.clone()).is_empty(), "said once");
        assert_eq!(s.replay(), vec!["000DC552:000CF89D 000DC8DE:00023ABE".to_string()]);
        assert_eq!(s.follow(BTreeMap::from([(WOLF, 0x0002_3ABF)])), vec!["000DC552:- 000DC8DE:00023ABF".to_string()], "one over, one of another kind");
        assert_eq!(s.replay(), vec!["000DC552:- 000DC8DE:00023ABF".to_string()], "one that comes back hears the end it may have missed");
        assert_eq!(s.follow(BTreeMap::new()), vec!["000DC8DE:-".to_string()]);
        assert!(s.is_empty());
        assert_eq!(s.replay(), vec!["000DC552:- 000DC8DE:-".to_string()]);
        let mut s = Standing::default();
        let many: BTreeMap<u32, u32> = (1..=100).map(|f| (f, 7)).collect();
        assert_eq!(s.follow(many).iter().map(|w| w.split(' ').count()).collect::<Vec<_>>(), vec![40, 40, 20], "bounded messages");
        assert_eq!(s.len(), 100);
    }
}
