//! (r1022, 12-24) P3 at Helgen: MQ101's execution line and chopping block with a party (docs/design/single-player-set-pieces.md, "P3 at
//! Helgen, as built"). The script poses ONE player: called out of the line (90), put by the block (scene 000CD68E's Fragment_20), put on it
//! (Fragment_26; the player's alias package 00065C94 seats it in 000AA7CC), let go at 150. Before this every game's player got all of it:
//! three players on one block, none in the line.
//!
//! The rule: the SERVER chooses one performer, by rota (the party's slot order: the first player who is there when the line forms), and
//! tells every game (`shieldkin.piece performer "<quest> <player> <version>"`). The performer's game gets the script's own commands. The
//! others are witnesses: they keep their line spots (`Story::personalize`) and the script's restraint and control locks, and are not sent
//! what calls the one player to the block (`part`). The performer's seat is the server's word that names the player
//! (`shieldkin.seat sit "<player> 000AA7CC"`, sender 0). (r1035) It is the only word on it: the story's player has no `furn` fact
//! (`PlayerSeat`), for 00000014 is another player in every game.
//!
//! **Delivery: a fact.** Told on each change, told again to a game that joins, resumes or loads, kept in runtime.txt (`piece` lines).
//! **The performer gone:** before it is on the block the next in the rota takes over, once, and is sent where the script had got to
//! (`owed`). A dropped connection is waited for (the server's grace) unless the script calls the player meanwhile. Once on the block
//! nobody takes over: the scene goes on by the server's own clock.

use crate::net::CmdArg;
use crate::papyrus::model::PLAYER_REF;

pub const NS: &str = "shieldkin.piece";
pub const RECORD_TAG: &str = "piece";
pub const MQ101: u32 = 0x0003_372B;
/// The chopping block, the furniture the player's package 00065C94 sits it on.
pub const BLOCK: u32 = 0x000A_A7CC;
/// PlayerChoppingBlockEnterREF (beside the block) and PlayerChoppingBlockREF (its camera on it; the script sets the offset only).
pub const ENTER: u32 = 0x0500_0805;
pub const ON_BLOCK: u32 = 0x0500_0804;
/// The line forms (Fragment_227: SetPlayerAIDriven, Scene4), the player is called, it is off the block (Fragment_42's move).
pub const LINE: u16 = 70;
pub const CALLED: u16 = 90;
pub const KNEELS: u16 = 100;
pub const OFF: u16 = 150;
const REACTION_IDLE: u32 = 0x0010_6AE7; // IdleExecutionerAlduinReactionDeath: played from the block (its clip leaves the furniture)
/// A restarted server waits this long (s) for the recorded performer to come back before the next takes over.
pub const BACK_S: f64 = 60.0;

/// `SK_P3_PERFORMER` (r1022, 12-24; default on, `0` off: every game's player is sent everything, as before).
pub fn on() -> bool {
    std::env::var("SK_P3_PERFORMER").map_or(true, |v| v.trim() != "0")
}

/// Whose a command of the piece is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// every player's, each in its own version (`Story::personalize`)
    All,
    /// the performer's alone, as the script has it (no slot's offset)
    Performer,
    /// SetPlayerAIDriven(true): the performer's; a witness is told false. An AI-driven player runs its alias package, which from 95 on
    /// walks it to the block.
    Driven,
}

/// Whose is this command on "the player", with MQ101 at `stage`? `root`: the script its thread started in.
pub fn part(native: &str, target: u32, args: &[CmdArg], root: &str, stage: u16) -> Part {
    let (n, root) = (native.to_ascii_lowercase(), root.to_ascii_lowercase());
    let form = |k: usize| if let Some(CmdArg::Form(f, _)) = args.get(k) { *f } else { 0 };
    if target != 0 && target != PLAYER_REF {
        return Part::All;
    }
    // (scene 000CD68E's fades and camera hold from 90 on are Fragment_20's and Fragment_26's; the line's own fades come at 70 to 80)
    let calling = stage >= CALLED && root.starts_with("sf_mq101scene4_");
    match n.as_str() {
        "game.setplayeraidriven" if matches!(args.first(), Some(CmdArg::Bool(true))) => Part::Driven,
        "game.playerdelayedmoveto" if matches!(form(0), ENTER | ON_BLOCK) => Part::Performer,
        "game.fadeoutgame" | "game.fadeoutgameremain" | "game.playerallowupdatehmd" if calling => Part::Performer,
        "actor.playidle" if form(0) == REACTION_IDLE || root.starts_with("pf_mq101playertochoppingblock_") => Part::Performer,
        _ => Part::All,
    }
}

/// How far the script has taken its player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum At {
    #[default]
    Line,
    Enter,
    Block,
    /// the camera held (PlayerAllowUpdateHmd false) or stage 100: on the block, nobody takes over any more
    Kneels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Performer {
    pub id: u16, // its id in this run (0: the record's, not back yet)
    pub pid: String, // the campaign's player ("-": not told yet)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// the performer is `id` (`took_over`: from one who left; it is owed `Piece::owed`)
    Performer { id: u16, took_over: bool },
    Over,
}

/// A player as the piece sees it: its id and its campaign pid when known.
pub type Present = (u16, Option<String>);
pub type Cmd = (&'static str, Vec<CmdArg>);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Piece {
    pub performer: Option<Performer>,
    pub ver: u32,
    pub at: At,
    pub over: bool,
    /// where the script last put the whole party in the line (its marker): a late joiner is put there too
    pub line: u32,
    /// the seat word every game has: (player, furniture)
    pub seat: Option<(u16, u32)>,
    since: Option<f64>, // (a restored performer) when the first player was back
}

impl Piece {
    pub fn active(&self) -> bool {
        self.performer.is_some() && !self.over
    }

    pub fn is_performer(&self, id: u16) -> bool {
        self.performer.as_ref().is_some_and(|p| p.id == id)
    }

    /// Chooses, keeps or replaces the performer. `present`: the party in slot order; `away`: ids whose dropped connection the server
    /// waits for; `needed`: a command of the performer's goes out now.
    pub fn step(&mut self, stage: Option<u16>, present: &[Present], away: &[u16], needed: bool, now: f64) -> Option<Change> {
        let stage = stage.filter(|_| !self.over)?;
        if stage >= OFF && !needed {
            self.over = true;
            return self.performer.is_some().then_some(Change::Over);
        }
        if stage < LINE {
            return None;
        }
        if stage >= KNEELS {
            self.at = At::Kneels;
        }
        let had = self.performer.clone();
        if let Some(p) = self.performer.as_mut() {
            if let Some(me) = present.iter().find(|x| x.0 == p.id) {
                if let Some(pid) = &me.1 {
                    p.pid = pid.clone();
                }
                return None;
            }
            // back under another id (a restart, a relaunched game)
            if let Some(me) = present.iter().find(|x| x.1.as_deref() == Some(p.pid.as_str())) {
                p.id = me.0;
                self.ver += 1;
                return Some(Change::Performer { id: me.0, took_over: false });
            }
            let first = *self.since.get_or_insert(now);
            let waits = away.contains(&p.id) || (p.id == 0 && now - first < BACK_S);
            if self.at == At::Kneels || (waits && !needed) {
                return None;
            }
        }
        let next = present.first()?;
        self.performer = Some(Performer { id: next.0, pid: next.1.clone().unwrap_or_else(|| "-".into()) });
        self.ver += 1;
        self.since = None;
        Some(Change::Performer { id: next.0, took_over: had.is_some() })
    }

    /// A command of the piece goes out: where the script has its player now.
    pub fn note(&mut self, native: &str, args: &[CmdArg]) {
        let n = native.to_ascii_lowercase();
        if n == "game.playerallowupdatehmd" && matches!(args.first(), Some(CmdArg::Bool(false))) {
            self.at = At::Kneels;
        } else if let (true, Some(CmdArg::Form(m, _))) = (n == "game.playerdelayedmoveto", args.first()) {
            match *m {
                ENTER => self.at = self.at.max(At::Enter),
                ON_BLOCK => self.at = self.at.max(At::Block),
                m if self.at == At::Line => self.line = m,
                _ => {}
            }
        }
    }

    /// What one who takes over is sent: the script's own steps so far, in its order.
    pub fn owed(&self) -> Vec<Cmd> {
        let mv = |m: u32, delay: f32, offset: bool, hmd: bool| ("Game.PlayerDelayedMoveTo", vec![CmdArg::Form(m, "ObjectReference".into()), CmdArg::Float(delay), CmdArg::Bool(offset), CmdArg::Bool(hmd)]);
        let mut out: Vec<Cmd> = vec![("Game.SetPlayerAIDriven", vec![CmdArg::Bool(true)])];
        if self.at >= At::Enter {
            out.push(("Game.FadeOutGameRemain", vec![CmdArg::Bool(true), CmdArg::Bool(true), CmdArg::Float(0.0), CmdArg::Float(1.0)]));
            out.push(mv(ENTER, 1.5, false, false)); // (Fragment_20's)
        }
        if self.at >= At::Block {
            out.push(mv(ON_BLOCK, 7.0, true, true)); // (Fragment_26's)
        }
        out
    }

    /// The seat word to send now, if it changed: (player, furniture; 0: up). `held`: the server holds the player's seat on the block.
    pub fn seat_word(&mut self, held: bool) -> Option<(u16, u32)> {
        let want = self.performer.as_ref().filter(|p| held && !self.over && p.id != 0).map(|p| (p.id, BLOCK));
        if want == self.seat {
            return None;
        }
        let was = std::mem::replace(&mut self.seat, want);
        want.or(was.map(|(id, _)| (id, 0)))
    }

    /// A game's own word about a player's seat (`shieldkin.seat`) that is the server's to say: the performer's while the server holds
    /// it on the block, and anybody else's on the block.
    pub fn refuses_seat(&self, id: u16, furniture: u32) -> bool {
        self.active() && (self.seat.is_some_and(|(p, _)| p == id) || (furniture == BLOCK && !self.is_performer(id)))
    }

    /// The fact as every game is told it: (name, payload). None: nothing was ever chosen.
    pub fn word(&self) -> Option<(&'static str, String)> {
        let p = self.performer.as_ref()?;
        Some(if self.over { ("over", format!("{MQ101:08X} {}", self.ver)) } else { ("performer", format!("{MQ101:08X} {:08X} {}", p.id, self.ver)) })
    }

    pub fn record(&self) -> Vec<String> {
        let at = [At::Line, At::Enter, At::Block, At::Kneels].iter().position(|a| *a == self.at).unwrap_or(0);
        self.performer.iter().map(|p| format!("{RECORD_TAG} {MQ101:08X} {} {} {at} {:08X} {}", p.pid, self.ver, self.line, u8::from(self.over))).collect()
    }

    /// The record's `piece` lines read. All or nothing.
    pub fn check_record(lines: &[String]) -> Result<Piece, String> {
        let mut out = Piece::default();
        for l in lines {
            let bad = || format!("bad line '{l}'");
            let t: Vec<&str> = l.split(' ').collect();
            let [RECORD_TAG, q, pid, ver, at, line, over] = t[..] else { return Err(bad()) };
            if u32::from_str_radix(q, 16) != Ok(MQ101) || pid.is_empty() {
                return Err(bad());
            }
            out.performer = Some(Performer { id: 0, pid: pid.into() });
            out.ver = ver.parse().map_err(|_| bad())?;
            out.at = *[At::Line, At::Enter, At::Block, At::Kneels].get(at.parse::<usize>().map_err(|_| bad())?).ok_or_else(bad)?;
            out.line = u32::from_str_radix(line, 16).map_err(|_| bad())?;
            out.over = over == "1";
        }
        Ok(out)
    }
}

/// The runtime record's line of the seat the server has the story's player in: `pseat <furniture>`.
pub const SEAT_RECORD_TAG: &str = "pseat";
/// This file's lines of the runtime record: the story's reader hands them to main.rs (story.rs `restore_runtime_checked`).
pub const RECORD_TAGS: [&str; 2] = [RECORD_TAG, SEAT_RECORD_TAG];

/// `SK_PLAYER_NO_FURN_FACT` (r1035, 12-25; default on, `0` off: the ledger's `furn 00000014`, told to every game, as before).
pub fn no_furn_fact_on() -> bool {
    std::env::var("SK_PLAYER_NO_FURN_FACT").map_or(true, |v| v.trim() != "0")
}

/// (r1035) An older server's `furn` fact of the story's player goes from the ledger (before any game joins: no word to them); its seat.
pub fn drop_player_fact(pipe: &mut crate::statepipe::Pipe) -> Option<u32> {
    let old = pipe.fact("furn", PLAYER_REF).map(|x| x.0 as u32)?;
    pipe.forget_facts("furn", |f| f == PLAYER_REF);
    Some(old)
}

/// (r1035) The story's player (00000014) is no subject of a `furn` fact: each game resolves it to its own player, so the fact is wrong on
/// every screen (batch-1225-1112: every game refused it). The server still holds that seat (main.rs `held_seats`), its furniture hears the
/// arrival, and a seat that has to be shown is told by the player's name (`Piece::seat_word`). What the ledger's fact also did is kept here,
/// in runtime.txt beside the furniture's own script variables: the seat already heard, so a restart is no second arrival (Helgen's block would
/// hear its executionee again, and a headsman still under his number would push the player again: tests/furniture_hears.rs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerSeat {
    on: bool,
    seat: u32,
}

impl PlayerSeat {
    /// `kept`: the record's seat; `old`: the seat fact an older server's ledger still had (dropped from it at the start).
    pub fn new(on: bool, kept: Option<u32>, old: Option<u32>) -> PlayerSeat {
        PlayerSeat { on, seat: if on { kept.or(old).unwrap_or(0) } else { 0 } }
    }

    /// Is `npc`'s seat kept here, and never a fact?
    pub fn keeps(&self, npc: u32) -> bool {
        self.on && npc == PLAYER_REF
    }

    /// The seat it was in already, as the ledger's fact says it of anybody else.
    pub fn seat(&self) -> Option<u32> {
        Some(self.seat).filter(|&s| s != 0)
    }

    pub fn sits(&mut self, furniture: u32) {
        self.seat = furniture;
    }

    /// Let go of `furniture` (another seat stands, as `Pipe::release_seat` has it).
    pub fn lets_go(&mut self, furniture: u32) {
        if self.seat == furniture {
            self.seat = 0;
        }
    }

    pub fn record(&self) -> Option<String> {
        self.seat().map(|s| format!("{SEAT_RECORD_TAG} {s:08X}"))
    }

    /// The record's `pseat` line read (none: not seated, or an older server's record).
    pub fn check_record(lines: &[String]) -> Result<Option<u32>, String> {
        let mut out = None;
        for l in lines {
            let seat = l.strip_prefix(SEAT_RECORD_TAG).and_then(|x| u32::from_str_radix(x.trim(), 16).ok()).filter(|&s| s != 0);
            out = Some(seat.ok_or_else(|| format!("bad line '{l}'"))?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_storys_player_has_no_furn_fact_and_its_seat_is_remembered() {
        let mut s = PlayerSeat::new(true, None, None);
        assert!(s.keeps(PLAYER_REF) && !s.keeps(0x654ED), "the player only: an NPC is the same reference in every game");
        assert_eq!((s.seat(), s.record()), (None, None));
        s.sits(BLOCK);
        assert_eq!(s.record().unwrap(), "pseat 000AA7CC");
        let kept = PlayerSeat::check_record(&[s.record().unwrap()]).unwrap();
        assert_eq!(PlayerSeat::new(true, kept, None).seat(), Some(BLOCK), "a restarted server knows it was heard");
        assert_eq!(PlayerSeat::new(true, None, Some(BLOCK)).seat(), Some(BLOCK), "from an older server's ledger");
        s.lets_go(0x9DCFA);
        assert_eq!(s.seat(), Some(BLOCK), "another seat's end");
        s.lets_go(BLOCK);
        assert_eq!((s.seat(), s.record()), (None, None), "sitting there again is a new arrival");
        assert!(PlayerSeat::check_record(&["pseat".into()]).is_err() && PlayerSeat::check_record(&["pseat 0".into()]).is_err());
        assert_eq!(PlayerSeat::check_record(&[]).unwrap(), None);
        // off: the ledger's fact, as before
        let off = PlayerSeat::new(false, Some(BLOCK), Some(BLOCK));
        assert!(!off.keeps(PLAYER_REF) && off.record().is_none());
    }

    #[test]
    fn an_older_servers_fact_leaves_the_restored_ledger_for_good() {
        use crate::statepipe::Pipe;
        let dir = std::env::temp_dir().join(format!("sk-r1035-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("state.txt");
        let mut old = Pipe::open(Some(f.clone()), 1);
        old.set_authority("furn", PLAYER_REF, BLOCK as i32, 1.0, 0xD74, 0x3C);
        old.set_authority("furn", 0x654F7, BLOCK as i32, 2.0, 0xD74, 0x3C);
        drop(old);
        let told = |p: &mut Pipe| p.replay().iter().filter(|o| o.payload.starts_with("furn 00000014")).count();
        let mut p = Pipe::open(Some(f.clone()), 2);
        assert_eq!(told(&mut p), 1, "RED as before: the old fact comes back at a restart and is replayed to every game");
        assert_eq!(drop_player_fact(&mut p), Some(BLOCK));
        assert_eq!((told(&mut p), drop_player_fact(&mut p)), (0, None));
        assert_eq!(p.fact("furn", 0x654F7).map(|x| x.0), Some(BLOCK as i32), "the captain's stands");
        drop(p);
        assert_eq!(told(&mut Pipe::open(Some(f), 3)), 0, "gone from the file too");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const SCENE4: &str = "sf_mq101scene4_000cd68e";
    fn who(ids: &[u16]) -> Vec<Present> {
        ids.iter().map(|&i| (i, Some(format!("p{i}")))).collect()
    }
    fn mv(m: u32) -> Vec<CmdArg> {
        vec![CmdArg::Form(m, "ObjectReference".into()), CmdArg::Float(1.5), CmdArg::Bool(false), CmdArg::Bool(false)]
    }
    fn took(id: u16, took_over: bool) -> Option<Change> {
        Some(Change::Performer { id, took_over })
    }

    #[test]
    fn the_block_is_the_performers_and_the_line_everyones() {
        let b = |x| vec![CmdArg::Bool(x)];
        assert_eq!(part("Game.PlayerDelayedMoveTo", 0, &mv(ENTER), SCENE4, 90), Part::Performer);
        assert_eq!(part("Game.PlayerDelayedMoveTo", 0, &mv(ON_BLOCK), SCENE4, 98), Part::Performer);
        assert_eq!(part("game.FadeOutGameRemain", 0, &b(true), SCENE4, 90), Part::Performer, "a fade with no move after it would leave a witness in the dark");
        assert_eq!(part("Game.PlayerAllowUpdateHmd", 0, &b(false), SCENE4, 98), Part::Performer);
        assert_eq!(part("Actor.PlayIdle", PLAYER_REF, &[CmdArg::Form(REACTION_IDLE, "Idle".into())], "qf_mq101_0003372b", 160), Part::Performer);
        assert_eq!(part("Game.SetPlayerAIDriven", 0, &b(true), "qf_mq101_0003372b", 70), Part::Driven);
        // the line, the locks and the release: every player's
        for (n, a, root, s) in [
            ("Game.PlayerDelayedMoveTo", mv(0x0500_0802), SCENE4, 80),
            ("Game.PlayerDelayedMoveTo", mv(0x0500_0803), "qf_mq101_0003372b", 150),
            ("game.FadeOutGameRemain", b(true), SCENE4, 80),
            ("game.FadeOutGameRemain", b(true), "qf_mq101_0003372b", 140),
            ("Actor.SetRestrained", b(true), "qf_mq101_0003372b", 98),
            ("Game.SetPlayerAIDriven", b(false), "qf_mq101_0003372b", 140),
            ("Game.EnablePlayerControls", b(true), "qf_mq101_0003372b", 160),
        ] {
            assert_eq!(part(n, 0, &a, root, s), Part::All, "{n} at {s}");
        }
        assert_eq!(part("Actor.PlayIdle", 0x2BFA2, &[CmdArg::Form(REACTION_IDLE, "Idle".into())], "", 100), Part::All, "an NPC's");
    }

    #[test]
    fn one_performer_and_one_hand_over() {
        let mut p = Piece::default();
        assert_eq!(p.step(Some(67), &who(&[1, 2, 3]), &[], false, 0.0), None, "no line yet");
        assert_eq!(p.step(Some(70), &[], &[], false, 0.0), None, "nobody there");
        assert_eq!(p.step(Some(70), &who(&[1, 2, 3]), &[], false, 0.0), took(1, false));
        assert_eq!(p.step(Some(80), &who(&[1, 2, 3]), &[], true, 1.0), None, "kept");
        p.note("Game.PlayerDelayedMoveTo", &mv(0x0500_0802));
        assert_eq!((p.line, p.owed().len()), (0x0500_0802, 1));
        // dropped: waited for, unless the script calls the player; gone for good: the next at once
        assert_eq!(p.clone().step(Some(80), &who(&[2, 3]), &[1], false, 2.0), None);
        assert_eq!(p.clone().step(Some(90), &who(&[2, 3]), &[1], true, 2.0), took(2, true));
        assert_eq!(p.step(Some(80), &who(&[2, 3]), &[], false, 2.0), took(2, true));
        assert_eq!(p.step(Some(90), &who(&[1, 2, 3]), &[], false, 3.0), None, "one who comes back is a witness: once");
        assert_eq!(p.word().unwrap(), ("performer", "0003372B 00000002 2".to_string()));
        // called to the block: a second one who takes over is owed the steps; on it, nobody takes over
        p.note("Game.PlayerDelayedMoveTo", &mv(ENTER));
        assert_eq!(p.clone().step(Some(95), &who(&[3]), &[], false, 4.0), took(3, true));
        assert_eq!(p.owed().len(), 3);
        p.note("Game.PlayerDelayedMoveTo", &mv(ON_BLOCK));
        assert_eq!(p.owed().len(), 4);
        assert_eq!(p.step(Some(100), &who(&[1, 3]), &[], true, 5.0), None);
        assert!(p.is_performer(2) && p.line == 0x0500_0802);
        // 140 to 160 in one outcome: the performer's commands still go to it, then the piece is over, once
        assert_eq!(p.step(Some(160), &who(&[1, 2, 3]), &[], true, 6.0), None);
        assert_eq!(p.step(Some(160), &who(&[1, 2, 3]), &[], false, 6.0), Some(Change::Over));
        assert_eq!(p.step(Some(160), &who(&[1, 2, 3]), &[], false, 7.0), None);
        assert_eq!(p.word().unwrap().0, "over");
    }

    #[test]
    fn the_seat_names_its_player_and_is_the_servers() {
        let mut p = Piece::default();
        p.step(Some(95), &who(&[4, 5]), &[], false, 0.0);
        assert!(!p.refuses_seat(4, BLOCK) && p.refuses_seat(5, BLOCK) && !p.refuses_seat(5, 0x9DCFA));
        assert_eq!(p.seat_word(true), Some((4, BLOCK)));
        assert_eq!(p.seat_word(true), None, "told once");
        assert!(p.refuses_seat(4, 0), "its game's own `stand` while the server holds it there");
        p.step(Some(150), &who(&[4, 5]), &[], false, 1.0);
        assert_eq!(p.seat_word(true), Some((4, 0)), "off the block at 150, whatever the package still says");
        assert!(!p.refuses_seat(4, 0) && p.seat_word(true).is_none());
    }

    #[test]
    fn a_restarted_server_keeps_the_performer() {
        let mut p = Piece::default();
        p.step(Some(80), &who(&[1, 2]), &[], false, 0.0);
        p.note("Game.PlayerDelayedMoveTo", &mv(0x0500_0802));
        let mut r = Piece::check_record(&p.record()).unwrap();
        assert_eq!((r.at, r.line, r.ver), (At::Line, 0x0500_0802, 1));
        let back = |id: u16, pid: &str| (id, Some(pid.to_string()));
        assert_eq!(r.step(Some(80), &[back(1, "p2")], &[], false, 100.0), None, "waited for");
        assert_eq!(r.clone().step(Some(80), &[back(1, "p2")], &[], false, 100.0 + BACK_S), took(1, true));
        assert_eq!(r.step(Some(80), &[back(1, "p2"), back(2, "p1")], &[], false, 110.0), took(2, false));
        assert!(Piece::check_record(&["piece 0003372B p1".to_string()]).is_err());
        assert_eq!(Piece::check_record(&[]).unwrap(), Piece::default());
    }
}
