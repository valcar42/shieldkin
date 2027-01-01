//! The gym's fixture path into the server: `--gym-fixture <file>` (docs/design/interaction-gym.md).
//!
//! A scene's pre-state belongs to the server (the only authority), so a scene that needs a quest at a stage asks the server for it,
//! not a game's console. The runner appends lines to a file on the server's own machine; the server reads new whole lines each tick.
//!
//! ```text
//! stage <quest hex> <stage>     as a stage the server sets itself: ledger, every player, and the quest's scripts
//! foe <npc hex> <pid|host> <dx> <dy>  (--server-combat) the server takes the foe, puts it on the ground (dx, dy) from that player and starts
//!                                its fight there (fights.rs `place_near`): a fight's pre-state, the same in every game. (r936) A fifth
//!                                number `<up>`: a dragon put that high over that spot, flying, its fight from the air (airfight.rs)
//! made <base hex> <pid|host> <dx> <dy> [<NetId hex>]  (r1015, --server-combat) the server makes a character of that NPC_ at run time, peaceful, (dx, dy)
//!                                from that player: every game shows it by its NetId (fights.rs `spawn_passive`; the one named, for a
//!                                scene's own lines about it)
//! encounter <quest hex>          (r1024) the story-event quest started by the server's Story Manager on an event its scripts really sent (a road
//!                                encounter's trigger near the party: model.rs `start_from_story`), its conditions and alias fills as ever
//! encounter <quest hex> stop     (r1024) it stops, as its own script's Stop does (its Shut Down stage with it)
//! enable <ref hex>               the reference enabled by the server, as a script's Enable: its record, and every game (held until it has it)
//! disable <ref hex>              the reference disabled by the server, as a script's Disable: its record, and every game (clutter off a route)
//! moveto <ref hex> <target hex>  the reference put at the target, as a script's MoveTo: every game, the same spot (held until it has it)
//! act2 <ref hex> <0|1>           a two-state activator (a retractable bridge, a portcullis, a gate) set by the server's authority, as a lever's
//!                                stage does (main.rs `pull_levers`): an `act2` fact ledgered and told to every game, which runs the script's
//!                                SetOpen once it has the reference (the trap hall's bridge 0006EF5C: the pull chain beside it drives nothing)
//! door <ref hex> <0|1>          (round 268) a door's open state as the scene's pre-state, by the server: the ledger's `door` fact set
//!                                as a STANDING fact (statepipe.rs `seed_authority`: the world as the scene starts, which a player may
//!                                change a moment later) and told to every game. A game's console `SetOpen` lost to the pristine ledger's
//!                                standing fact (door-open, batch-1202-0351: the checkpoint's ledger had 000E3A79 open; PRE-SATISFIED)
//! lock <ref hex> <0|1>           (round 268) the same for its lock (the ledger's `lock` fact; 1 locked)
//! ownerlock <ref hex> <0|1>      (r955) the door locked (1) or unlocked (0) BY ITS OWNER, as his LockDoors / UnlockDoors does it: the `lock` fact,
//!                                and its cell off limits or open to visitors (trespass.rs `owner_lock`, the engine's 0x140155060)
//! dlglab <info hex> [<group>]    the networked dialogue lab (run.py --suite dialoguenet): the world put back to what it was at the first
//!                                such line, then the state the headless lab derives for that line (dialoguelab.rs `Lab::prepare`; with a
//!                                group: that condition group false, the rest true) applied, every game's player facts set to the lab's,
//!                                the conversation state cleared, and every game told `shieldkin.dlg.lab <info> <group|-> [<space> <x>,<y>,<z>]`
//!                                (r1148: where the server has the speaker, else the story's placed spot: a netbot with --lab-stand goes there)
//! give <item hex> <n> <host|all>  the item added to the player by the server, as a script's `Game.GetPlayer().AddItem(item, n, true)`:
//!                                its record (the server's VM counts it on the player) and the host's game only (one copy, as one player
//!                                picks up a quest item: the Elder Scroll a stage-walked MQ205 never handed over), or every game's player
//! partyitem <item hex> <q:quest/alias>  (r987) the quest item is the party's from now, as the server's grant of a member's take of it makes it
//!                                (questitems.rs `server_took`): recorded, every member told to hold a copy; works on a server with no story
//! take <item hex> <n>            the item taken from the player by the server, as a script's `Game.GetPlayer().RemoveItem(item, n)` (a
//!                                hand-in): its record, every game, and a quest item the party holds spent once, every copy (questitems.rs)
//! saidline <id> <info hex> <conv> <step>  (run.py --suite travel) as if the server's dialogue had just said that line in player
//!                                <id>'s conversation: what flush_talk does with a said line past the talk itself (a carriage driver's
//!                                destination line is the party's trip, travel.rs `on_line`), without a catalogue
//! hold near <units> [also <ref hex>..] [except <ref hex>..]  (r1040) every character hostile to the party within that reach of a player, now,
//!                                is out of the fight until this server restarts: its fight with the party ends as any other does, and it starts
//!                                none on sight (fights.rs `hold_near`). Nobody is removed, disabled, moved or killed; a blow, a script's
//!                                StartCombat or a `foe` line puts it back in. `also`: held wherever it stands; `except`: the scene's own
//!                                fighters. The runner's word for a clean start (gym_run.py `ask_hold`), answered in the log
//! bounty <faction hex> 0         (r1040) no player owes that crime faction: the server's own record of each player's bounty cleared as its judged
//!                                ones are set (statepipe.rs `set_char_authority`), and each player's game told. The runner's clean start
//! hour <0-23.x>                 (mq-run round 263) the server's world clock moved forward to that hour of day (clock.rs `jump`, as a
//!                                party's trip: every game told `time`); the world clock is the server's, never a game's console
//! ```
//!
//! `enable` and `moveto` place a story NPC the way the stage before the beat would have (MQ204 95's Fragment_59 enables Paarthurnax;
//! his perch is his linked reference): the server's commands, never a game's console (stall-mq204-135-talk: a console `enable` in each
//! game showed him in none).
//!
//! It is not a message: nothing a client sends can reach it. With no `--gym-fixture` (every real server) this code never runs.
//! The file is removed on start, so a restarted server (the gym's fresh start) doesn't run an earlier scene's lines again.

use std::fs;
use std::path::PathBuf;

#[derive(Debug, PartialEq, Clone)]
pub enum Fixture {
    Stage { quest: u32, stage: u16 },
    /// (r1028) `seatlook <quest> <alias>`: the regions have that alias's actor before the forced-greet pass sees it (main.rs `due_seat_looks`)
    SeatLook { quest: u32, alias: i32 },
    /// `near` 0: the world host
    Foe { npc: u32, near: u16, off: [f32; 3] },
    /// (r1015) a character the server makes at run time
    Made { base: u32, near: u16, off: [f32; 2], id: u32 },
    /// (r1015) a character of the story's own number (FDxxxxxx), as a quest's created one, with no NetId; `dead`: its body
    Cast { base: u32, near: u16, off: [f32; 2], dead: bool },
    /// (r1024) a story-event quest, by the server's Story Manager
    Encounter { quest: u32, stop: bool },
    Enable { form: u32 },
    Disable { form: u32 },
    MoveTo { form: u32, to: u32 },
    Act2 { form: u32, open: bool },
    /// (round 268) a door's open state / its lock, as the scene's standing pre-state
    Door { form: u32, open: bool },
    Lock { form: u32, locked: bool },
    /// (r955) the same by the door's owner: its cell's trespass bit too
    OwnerLock { form: u32, locked: bool },
    /// `all` false: the world host's player only
    Give { item: u32, count: u16, all: bool },
    PartyItem { item: u32, quest: u32, alias: i32 },
    Take { item: u32, count: u16 },
    DlgLab { info: u32, neg: Option<u8> },
    SaidLine { holder: u16, info: u32, conv: u32, step: u32 },
    /// (r1040) everybody hostile within `reach` of a player held out of the fight
    HoldNear { reach: f32, also: Vec<u32>, except: Vec<u32> },
    /// (r1040) every player's bounty with that crime faction cleared
    NoBounty { faction: u32 },
    /// (round 263) the hour of day the server's world clock is moved forward to
    Hour { hour: f32 },
}

pub fn parse_line(line: &str) -> Option<Fixture> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let hex = |s: &str| u32::from_str_radix(s, 16).ok().filter(|&f| f != 0);
    match w.as_slice() {
        ["stage", q, s] => Some(Fixture::Stage { quest: u32::from_str_radix(q, 16).ok()?, stage: s.parse().ok()? }),
        ["foe", n, p, dx, dy, up @ ..] if up.len() <= 1 => {
            let off = [dx.parse::<f32>().ok()?, dy.parse::<f32>().ok()?, up.first().map_or(Some(0.0), |z| z.parse::<f32>().ok().filter(|z| (0.0..=8192.0).contains(z)))?];
            (off[0].is_finite() && off[1].is_finite() && off[0].abs() <= 4096.0 && off[1].abs() <= 4096.0)
                .then_some(Fixture::Foe { npc: u32::from_str_radix(n, 16).ok()?, near: if *p == "host" { 0 } else { p.parse().ok().filter(|&n: &u16| n != 0)? }, off })
        }
        ["made", b, p, dx, dy, id @ ..] if id.len() <= 1 => {
            let id = match id.first() {
                Some(s) => hex(s).filter(|&f| f >> 24 == 0xFE)?,
                None => 0,
            };
            let off = [dx.parse::<f32>().ok()?, dy.parse::<f32>().ok()?];
            off.iter().all(|v| v.abs() <= 4096.0)
                .then_some(Fixture::Made { base: hex(b)?, near: if *p == "host" { 0 } else { p.parse().ok().filter(|&n: &u16| n != 0)? }, off, id })
        }
        ["cast", b, p, dx, dy, rest @ ..] if rest.is_empty() || *rest == ["dead"] => match parse_line(&format!("made {b} {p} {dx} {dy}"))? {
            Fixture::Made { base, near, off, .. } => Some(Fixture::Cast { base, near, off, dead: !rest.is_empty() }),
            _ => None,
        },
        ["encounter", q, rest @ ..] if rest.is_empty() || *rest == ["stop"] => Some(Fixture::Encounter { quest: hex(q)?, stop: !rest.is_empty() }),
        ["enable", r] => Some(Fixture::Enable { form: hex(r)? }),
        ["disable", r] => Some(Fixture::Disable { form: hex(r)? }),
        ["moveto", r, t] => Some(Fixture::MoveTo { form: hex(r)?, to: hex(t)? }),
        ["act2", r, v] => Some(Fixture::Act2 { form: hex(r)?, open: match *v { "0" => false, "1" => true, _ => return None } }),
        ["door", r, v] => Some(Fixture::Door { form: hex(r)?, open: match *v { "0" => false, "1" => true, _ => return None } }),
        ["lock", r, v] => Some(Fixture::Lock { form: hex(r)?, locked: match *v { "0" => false, "1" => true, _ => return None } }),
        ["ownerlock", r, v] => Some(Fixture::OwnerLock { form: hex(r)?, locked: match *v { "0" => false, "1" => true, _ => return None } }),
        ["give", i, n, who] => Some(Fixture::Give {
            item: hex(i)?,
            count: n.parse().ok().filter(|c: &u16| (1..=1000).contains(c))?,
            all: match *who { "host" => false, "all" => true, _ => return None },
        }),
        ["partyitem", i, m] => {
            let (q, a) = m.strip_prefix("q:")?.split_once('/')?;
            Some(Fixture::PartyItem { item: hex(i)?, quest: hex(q)?, alias: a.parse().ok()? })
        }
        ["take", i, n] => Some(Fixture::Take { item: hex(i)?, count: n.parse().ok().filter(|c: &u16| (1..=1000).contains(c))? }),
        ["dlglab", i] => Some(Fixture::DlgLab { info: hex(i)?, neg: None }),
        ["dlglab", i, g] => Some(Fixture::DlgLab { info: hex(i)?, neg: Some(g.parse().ok()?) }),
        ["saidline", id, i, c, st] => Some(Fixture::SaidLine { holder: id.parse().ok().filter(|&n: &u16| n != 0)?, info: hex(i)?, conv: c.parse().ok()?, step: st.parse().ok()? }),
        ["seatlook", q, a] => Some(Fixture::SeatLook { quest: hex(q)?, alias: a.parse().ok().filter(|&a: &i32| a >= 0)? }),
        ["hold", "near", reach, rest @ ..] => {
            let reach = reach.parse::<f32>().ok().filter(|r| *r > 0.0 && *r <= 8192.0)?;
            let (mut also, mut except, mut into) = (Vec::new(), Vec::new(), None);
            for w in rest {
                match (*w, into) {
                    ("also", None) => into = Some(false),
                    ("except", None | Some(false)) => into = Some(true),
                    (w, Some(x)) => if x { except.push(hex(w)?) } else { also.push(hex(w)?) },
                    _ => return None,
                }
            }
            Some(Fixture::HoldNear { reach, also, except })
        }
        ["bounty", f, "0"] => Some(Fixture::NoBounty { faction: hex(f)? }),
        ["hour", h] => h.parse::<f32>().ok().filter(|h| (0.0..24.0).contains(h)).map(|hour| Fixture::Hour { hour }),
        _ => None,
    }
}

pub struct GymFixture {
    path: PathBuf,
    at: usize,
}

impl GymFixture {
    pub fn open(path: &str) -> GymFixture {
        let _ = fs::remove_file(path);
        GymFixture { path: PathBuf::from(path), at: 0 }
    }

    /// The whole lines added since the last look, parsed; a line that doesn't parse comes back as Err so it can be said aloud.
    pub fn poll(&mut self) -> Vec<Result<Fixture, String>> {
        let Ok(bytes) = fs::read(&self.path) else { return Vec::new() };
        let new = bytes.get(self.at..).unwrap_or(&[]);
        let Some(end) = new.iter().rposition(|&b| b == b'\n') else { return Vec::new() };
        let text = String::from_utf8_lossy(&new[..end]).into_owned();
        self.at += end + 1;
        text.lines().filter(|l| !l.trim().is_empty()).map(|l| parse_line(l).ok_or_else(|| l.to_string())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_a_stage_and_refuses_anything_else() {
        assert_eq!(parse_line("stage 00074A83 10"), Some(Fixture::Stage { quest: 0x74A83, stage: 10 }));
        assert_eq!(parse_line("ownerlock 000133E9 1"), Some(Fixture::OwnerLock { form: 0x133E9, locked: true }));
        assert_eq!(parse_line("ownerlock 000133E9 2"), None);
        assert_eq!(parse_line("foe 0009B0DD 1 250 -150"), Some(Fixture::Foe { npc: 0x9B0DD, near: 1, off: [250.0, -150.0, 0.0] }));
        assert_eq!(parse_line("foe 0009B0DB host -200 0"), Some(Fixture::Foe { npc: 0x9B0DB, near: 0, off: [-200.0, 0.0, 0.0] }));
        assert_eq!(parse_line("foe 0005A6CA host 0 3000 2000"), Some(Fixture::Foe { npc: 0x5A6CA, near: 0, off: [0.0, 3000.0, 2000.0] }));
        assert_eq!(parse_line("foe 0005A6CA host 0 3000 -5"), None);
        assert_eq!(parse_line("made 0001347A 1 80 -20"), Some(Fixture::Made { base: 0x1347A, near: 1, off: [80.0, -20.0], id: 0 }));
        assert_eq!(parse_line("made 0001347A host 0 0"), Some(Fixture::Made { base: 0x1347A, near: 0, off: [0.0, 0.0], id: 0 }));
        assert_eq!(parse_line("made 0001347A 1 80 -20 FE00E015"), Some(Fixture::Made { base: 0x1347A, near: 1, off: [80.0, -20.0], id: 0xFE00_E015 }));
        assert_eq!(parse_line("cast 0001347A 1 80 -20"), Some(Fixture::Cast { base: 0x1347A, near: 1, off: [80.0, -20.0], dead: false }));
        assert_eq!(parse_line("cast 0001347A host 0 0 dead"), Some(Fixture::Cast { base: 0x1347A, near: 0, off: [0.0, 0.0], dead: true }));
        for bad in ["cast 0001347A 1 0 0 alive", "cast 0001347A 1 0", "made 0001347A 1 0 0 FF000800", "made", "made 0001347A 1 80", "made 0 1 0 0", "made 0001347A 0 0 0", "made 0001347A 1 NaN 0", "made 0001347A 1 9000 0"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        assert_eq!(parse_line("enable 0003C57D"), Some(Fixture::Enable { form: 0x3C57D }));
        assert_eq!(parse_line("disable 000E2995"), Some(Fixture::Disable { form: 0xE2995 }));
        assert_eq!(parse_line("moveto 0003C57D 0009C21C"), Some(Fixture::MoveTo { form: 0x3C57D, to: 0x9C21C }));
        assert_eq!(parse_line("act2 0006EF5C 0"), Some(Fixture::Act2 { form: 0x6EF5C, open: false }));
        assert_eq!(parse_line("act2 0006EF5C 1"), Some(Fixture::Act2 { form: 0x6EF5C, open: true }));
        assert_eq!(parse_line("door 000E3A79 0"), Some(Fixture::Door { form: 0xE3A79, open: false }));
        assert_eq!(parse_line("lock 000E3A79 1"), Some(Fixture::Lock { form: 0xE3A79, locked: true }));
        for bad in ["door", "door 000E3A79", "door 0 0", "door 000E3A79 2", "door 000E3A79 open", "door 000E3A79 0 0", "lock 000E3A79", "lock 0 1", "lock 000E3A79 x"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        assert_eq!(parse_line("give 0002D513 1 host"), Some(Fixture::Give { item: 0x2D513, count: 1, all: false }));
        assert_eq!(parse_line("give 00012EB7 1 all"), Some(Fixture::Give { item: 0x12EB7, count: 1, all: true }));
        assert_eq!(parse_line("take 000DF202 1"), Some(Fixture::Take { item: 0xDF202, count: 1 }));
        assert_eq!(parse_line("take 000DF202 0"), None);
        assert_eq!(parse_line("seatlook 0003372B 47"), Some(Fixture::SeatLook { quest: 0x3372B, alias: 47 }));
        assert_eq!(parse_line("seatlook 0003372B -1"), None);
        assert_eq!(parse_line("hold near 3000"), Some(Fixture::HoldNear { reach: 3000.0, also: vec![], except: vec![] }));
        assert_eq!(parse_line("hold near 3000 except 000945B9 0004D368"), Some(Fixture::HoldNear { reach: 3000.0, also: vec![], except: vec![0x945B9, 0x4D368] }));
        assert_eq!(parse_line("hold near 3000 also 0004D367 except 000945B9"), Some(Fixture::HoldNear { reach: 3000.0, also: vec![0x4D367], except: vec![0x945B9] }));
        for bad in ["hold", "hold near", "hold near 0", "hold near -5", "hold near NaN", "hold near 9000", "hold near 3000 0004D367", "hold near 3000 except 1 also 2", "hold near 3000 except x", "hold 0004D367"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        assert_eq!(parse_line("bounty 000267EA 0"), Some(Fixture::NoBounty { faction: 0x267EA }));
        for bad in ["bounty", "bounty 000267EA", "bounty 0 0", "bounty 000267EA 40", "bounty 000267EA 0 1"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        assert_eq!(parse_line("hour 10.5"), Some(Fixture::Hour { hour: 10.5 }));
        for bad in ["hour", "hour 24", "hour -1", "hour x", "hour NaN", "hour 10 1"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        assert_eq!(parse_line("partyitem 000DF202 q:000D0800/18"), Some(Fixture::PartyItem { item: 0xDF202, quest: 0xD0800, alias: 18 }));
        for bad in ["partyitem 000DF202", "partyitem 000DF202 000D0800/18", "partyitem 0 q:000D0800/18", "partyitem 000DF202 q:000D0800/x"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        for bad in ["give", "give 0002D513", "give 0002D513 1", "give 0 1 host", "give 0002D513 0 host", "give 0002D513 1001 all", "give 0002D513 1 Bjorn", "give 0002D513 1 host x"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        assert_eq!(parse_line("dlglab 00026740"), Some(Fixture::DlgLab { info: 0x26740, neg: None }));
        assert_eq!(parse_line("dlglab 00026740 1"), Some(Fixture::DlgLab { info: 0x26740, neg: Some(1) }));
        assert_eq!(parse_line("saidline 2 001094CA 1 3"), Some(Fixture::SaidLine { holder: 2, info: 0x1094CA, conv: 1, step: 3 }));
        for bad in ["dlglab", "dlglab 0", "dlglab 00026740 x", "dlglab 00026740 1 2", "saidline 0 001094CA 1 3", "saidline 2 001094CA 1", "saidline 2 0 1 3", "saidline 2 001094CA x 3"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        assert_eq!(parse_line("encounter 00098B52"), Some(Fixture::Encounter { quest: 0x98B52, stop: false }));
        assert_eq!(parse_line("encounter 00098B52 stop"), Some(Fixture::Encounter { quest: 0x98B52, stop: true }));
        for bad in ["encounter", "encounter 0", "encounter 00098B52 1"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
        for bad in ["foe 0009B0DD 0 0 0", "foe 0009B0DD 1 250", "foe xyz 1 0 0", "foe 0009B0DD -1 0 0", "foe 0009B0DD 1 9000 0", "foe 0009B0DD 1 NaN 0", "", "stage", "stage 00074A83", "stage xyz 10", "stage 00074A83 -1", "stage 00074A83 70000", "stage 00074A83 10 extra", "kill 00074A83 10",
            "enable", "enable 0", "enable xyz", "enable 0003C57D 1", "disable", "disable 0", "disable 000E2995 1", "moveto 0003C57D", "moveto 0003C57D 0", "moveto 0003C57D 0009C21C 1",
            "act2", "act2 0006EF5C", "act2 0 1", "act2 0006EF5C 2", "act2 0006EF5C open", "act2 0006EF5C 0 0"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_each_whole_line_once_and_forgets_an_earlier_servers_file() {
        let p = std::env::temp_dir().join(format!("sk-gym-fixture-{}.txt", std::process::id()));
        let path = p.to_str().unwrap();
        fs::write(&p, "stage 00000001 1\n").unwrap();
        let mut g = GymFixture::open(path);
        assert!(g.poll().is_empty(), "the file a restarted server finds is gone");
        let mut f = fs::OpenOptions::new().create(true).append(true).open(&p).unwrap();
        write!(f, "stage 00074A83 10\nstage 0000").unwrap();
        f.flush().unwrap();
        assert_eq!(g.poll(), vec![Ok(Fixture::Stage { quest: 0x74A83, stage: 10 })]);
        assert!(g.poll().is_empty(), "a line runs once, and half a line waits");
        writeln!(f, "0002 5").unwrap();
        f.flush().unwrap();
        assert_eq!(g.poll(), vec![Ok(Fixture::Stage { quest: 2, stage: 5 })]);
        writeln!(f, "nonsense").unwrap();
        f.flush().unwrap();
        assert_eq!(g.poll(), vec![Err("nonsense".to_string())]);
        let _ = fs::remove_file(&p);
    }
}
