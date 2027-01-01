//! (mq-run round 323) The party's story locks are a FACT: what the story's scripts have done to "the player" that stays done
//! (restrained, AI-driven, the player controls, the cart HUD ...), kept by the server and told again to a game whenever it joins,
//! resumes or loads a save.
//!
//! Before, each such call was an engine command sent once (story.rs `Route::Everyone`): a game that saved while locked and loaded
//! after the release, joined mid-scene, or loaded an older save, kept what its save held for good (batch-1204-1800: two guests saved
//! restrained, the release already sent; the tower probe loaded them frozen, round 320).
//!
//! **Delivery (docs/design/delivery.md): a fact.** The state is the server's, built from its own scripts' calls (`Locks::note`):
//!   - sent on each change by the command path as before (the same `engine_cmd`), and now to the world host's game too (`to_host`);
//!   - told again, as the same engine commands made from the CURRENT state (`Locks::resend`), to a game when it joins, resumes (after
//!     the resume outbox's replay, so an old lock in the replay is followed by the truth) and on every `loaded` it reports;
//!   - latest wins: every change raises the state's version (`ver`), the re-send is always made from the newest state and goes out
//!     under a fresh, higher command sequence on the ordered reliable channel, so an older lock is never the last word;
//!   - ledgered in the campaign's runtime.txt (`record` / `check_record`, lines `plock ...`): a restarted server tells the same.
//! No client change: the games apply these natives idempotently (a second SetRestrained(false) or EnablePlayerControls is a no-op).
//! `SK_PLAYER_LOCK_FACT=0`: off, nothing kept, nothing re-sent, the host skipped as before.
//!
//! Scope: a script's "the player" is the whole party (every game applies the call to its own player), except a quest whose effects
//! are one player's (Errand Skip, `only`): that call changes that player's state alone.

use std::collections::BTreeMap;

use crate::net::CmdArg;

/// The record's line tag in runtime.txt.
pub const RECORD_TAG: &str = "plock";
const PLAYER_REF: u32 = 0x14;

/// `SK_PLAYER_LOCK_FACT` (default on; 0: today's one-shot commands).
pub fn on() -> bool {
    std::env::var("SK_PLAYER_LOCK_FACT").map_or(true, |v| v != "0")
}

/// (r729) A game that loads a save while the fact is KNOWN (the server was seeded from a checkpoint's `player_locks.txt`, an empty one
/// included) and no story script holds its controls is told they are on (`enable_all`; main.rs `tell_player_locks`, `resend_free`).
/// Leg 02's export (batch-1212-1819, mqrun-02-mq103a) wrote Bjorn's and Freya's saves with movement and jumping off (can_move false in both,
/// on in the host's; no story lock: the file has 0 lines) and every start from it kept them so: leg 03 (batch-1213-1033) refused all
/// 926 and 676 of their jump presses ("gym: jump: refused (the jump control is off)") for 38 minutes, the runner skipped its section
/// checkpoints ("Bjorn without movement controls"), and the divergence detector said `player controls` with no story command. The fact
/// told those games nothing: `resend` is empty while no script has set the controls. (`SK_PLAYER_LOCK_FREE`, r729, productionized by
/// r760: on in every gym leg since build 431, legs 03/06/13 passed with it; its scene load-controls-mq103a's lock part held with it on
/// dev/r729, batch-1213-1955, no "jump control is off" refusal, while every run without it refused, 1215-1350 and 1216-0054. The switch
/// and its off path, a known fact telling nothing, are gone.)

/// (r750) `SK_PLAYER_LOCK_FOLLOW` (default off; `1` on): a game's player controls follow the server's lock state. Each world report (every
/// 1.5 s) carries the game's player controls; where the fact is known (a script set the controls, or the server was seeded from a checkpoint's
/// `player_locks.txt`), a control the game holds off that no story lock holds, or holds on while the story holds it off, for FOLLOW_GRACE_S
/// outside the holds the server knows of (the player's conversation, a vote's slow hold, downed) is told again as the story has it: the
/// natives' Enable / Disable of exactly those flags (`follow_cmds`), at most every FOLLOW_RETRY_S and FOLLOW_TRIES times a drift (`Follower`).
/// Leg 06 (batch-1214-0627): Freya's game turned her movement and jumping off itself at 06:55:37 (the engine's Dialogue Menu close put back
/// the controls it had stored while the forced greet's hold had them off; out/reports/r750/NOTES.md) and nothing told it the story's all-on
/// again (the fact is re-told on join, resume and `loaded` only): the leg's end checkpoint was refused (MQRUN_SAVE_GUARD).
pub fn follow_on() -> bool {
    std::env::var("SK_PLAYER_LOCK_FOLLOW").map_or(false, |v| v.trim() == "1")
}

/// The report's bits (WorldState.controls; net/include/sk/net/Protocol.h `WorldState::Controls`).
pub mod bits {
    pub const MOVE: u8 = 1 << 0;
    pub const LOOK: u8 = 1 << 1;
    pub const FIGHT: u8 = 1 << 2;
    pub const ACTIVATE: u8 = 1 << 3;
    pub const JUMP: u8 = 1 << 4;
    pub const SNEAK: u8 = 1 << 5;
    pub const MENU: u8 = 1 << 6;
    pub const POV: u8 = 1 << 7;
}

/// Each flag of Disable/EnablePlayerControls (its index, `CONTROLS` order) that drives a report bit, and those bits: SkyrimVR.exe 1.4.15
/// +0x9AC260 toggles the ControlMap's 0x401 for abMovement (movement AND jumping), 0x40 for abFighting, 0x2 abLooking, 0x80 abSneaking. The
/// camera switch and activation are PlayerControls' own flags and abMenu is the main four (kMainFour, 0x100), not the report's kMenu: no
/// report bit, so never compared or told here.
const DRIVES: [(usize, u8); 4] = [(0, bits::MOVE | bits::JUMP), (1, bits::FIGHT), (3, bits::LOOK), (4, bits::SNEAK)];
/// The report bits the story's lock state decides.
pub const FOLLOWED: u8 = bits::MOVE | bits::JUMP | bits::FIGHT | bits::LOOK | bits::SNEAK;
/// How long a game's controls may differ from the story's before it is told again (s): past the divergence detector's grace (6 s) and the
/// engine's own short holds (a load's fade, a kill move). The holds the server knows of are exempt however long they last.
pub const FOLLOW_GRACE_S: f64 = 8.0;
/// A drift still there after a tell is told again this often (s), at most FOLLOW_TRIES times; then it is left alone until it ends.
pub const FOLLOW_RETRY_S: f64 = 10.0;
pub const FOLLOW_TRIES: u32 = 5;
/// Reports more than this far apart (s; a game sends one every 1.5 s) start a drift's grace again: a load screen, a reconnect.
pub const FOLLOW_GAP_S: f64 = 5.0;

/// The report bits the story holds off for this state: `Some` where the fact is known (a script set the controls; or `known`, a checkpoint's
/// file seeded the server, and no script lock there means none), `None` otherwise (nothing to judge a game by).
pub fn story_off_bits(s: &LockState, known: bool) -> Option<u8> {
    match s.controls_off() {
        Some(off) => Some(DRIVES.iter().filter(|&&(k, _)| off >> k & 1 == 1).fold(0, |a, &(_, b)| a | b)),
        None if known => Some(0),
        None => None,
    }
}

/// A game's report against the story's: (the followed bits it holds off that the story does not, those it holds on that the story holds off).
pub fn strays(story_off: u8, reported: u8) -> (u8, u8) {
    (FOLLOWED & !story_off & !reported, FOLLOWED & story_off & reported)
}

/// The commands that make a game's controls the story's again: an Enable of each flag whose bits it holds off with no story lock, a Disable
/// of each the story holds off that it has on (the natives' arguments: the eight flags, then the story's POV type).
pub fn follow_cmds(off: u8, on: u8, pov: i32) -> Vec<Cmd> {
    let args = |b: u8| -> Option<Vec<CmdArg>> {
        let f: Vec<bool> = (0..CONTROLS).map(|k| DRIVES.iter().any(|&(d, m)| d == k && b & m != 0)).collect();
        f.iter().any(|&x| x).then(|| f.into_iter().map(CmdArg::Bool).chain(std::iter::once(CmdArg::Int(pov))).collect())
    };
    [(ENABLE, off), (DISABLE, on)].into_iter().filter_map(|(n, b)| args(b).map(|a| (n.to_string(), 0, a))).collect()
}

/// One game's drift from the story's controls.
#[derive(Clone, Debug, Default, PartialEq)]
struct Drift {
    since: f64,
    seen: f64,
    told: u32,
    last: f64,
    gave_up: bool,
}

/// What a game's report asks of the server (`Follower::observe`).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// nothing: its controls are the story's, it is exempt or unknown, inside the grace, or between tells
    Nothing,
    /// tell it `cmds`: `off` held off with no story lock and `on` held on against one, for `held` s; the drift's tell number `n`
    Tell { cmds: Vec<Cmd>, off: u8, on: u8, held: f64, n: u32 },
    /// the drift outlasted FOLLOW_TRIES tells: left alone until it ends
    GaveUp { off: u8, on: u8, held: f64 },
    /// its controls are the story's again, after `told` tells
    Follows { told: u32 },
}

/// The server's watch on each game's player controls against the story's lock state (SK_PLAYER_LOCK_FOLLOW).
#[derive(Clone, Debug, Default)]
pub struct Follower {
    drifts: BTreeMap<u16, Drift>,
}

impl Follower {
    /// Game `id`'s report at `t`: `reported` its controls, `story_off` the story's (`story_off_bits`; None: unknown), `exempt` a hold the server
    /// knows of (its conversation, a vote's slow hold, downed: a drift's grace starts again after it), `pov` the story's POV type.
    pub fn observe(&mut self, id: u16, t: f64, reported: u8, story_off: Option<u8>, exempt: bool, pov: i32) -> Step {
        let Some(story_off) = story_off.filter(|_| !exempt) else {
            self.drifts.remove(&id);
            return Step::Nothing;
        };
        let (off, on) = strays(story_off, reported);
        if off == 0 && on == 0 {
            return match self.drifts.remove(&id) {
                Some(d) if d.told > 0 => Step::Follows { told: d.told },
                _ => Step::Nothing,
            };
        }
        let d = self.drifts.entry(id).or_insert(Drift { since: t, seen: t, ..Default::default() });
        if t - d.seen > FOLLOW_GAP_S {
            *d = Drift { since: t, seen: t, ..Default::default() };
        }
        d.seen = t;
        let held = t - d.since;
        if held < FOLLOW_GRACE_S || (d.told > 0 && t - d.last < FOLLOW_RETRY_S) {
            return Step::Nothing;
        }
        if d.told >= FOLLOW_TRIES {
            if d.gave_up {
                return Step::Nothing;
            }
            d.gave_up = true;
            return Step::GaveUp { off, on, held };
        }
        d.told += 1;
        d.last = t;
        Step::Tell { cmds: follow_cmds(off, on, pov), off, on, held, n: d.told }
    }

    /// A player gone: its watch with it.
    pub fn forget(&mut self, id: u16) {
        self.drifts.remove(&id);
    }
}

/// (r798, 12-17) `SK_PLAYER_LOCK_TALK_END` (default off; `1` on): the server's lock state is the one truth of every player's controls, and
/// a conversation's end is where a game's own copy parts from it. The client's holds (Talk.cpp's forced-greet hold of movement and jumping,
/// Vote.cpp's slow hold of activate and fighting) write the engine's live controls word; the engine's Dialogue Menu stores that word as it
/// opens and puts the stored copy back as it closes (SkyrimVR.exe 1.4.15 +0x72BEB0; r750's notes). A hold in force at the open and given
/// back under the menu is put back by its close, for good: no story command, no load, so nothing told the game the story's state again.
/// On: when a conversation ends (talk.rs `end`), its holder's game is told the story's state of every followed control (`truth_cmds`:
/// Enable of those no story lock holds, Disable of those one holds; the natives toggle with storeState on, so the tell is right whether
/// that game's menu has closed yet or not). Deferred while a hold the server knows of stands for that game (another conversation, a vote's
/// slow hold, downed: told at its next world report after it ends); only where the fact is known (`story_off_bits`). Every client hold a
/// store window can keep ends inside a Dialogue Menu (the greet's own; a vote's hold holds activation, so only a greet's menu can open under
/// it), so the conversation's end is the moment after which the engine has put back what it stored. r750's follow rule (`Follower`,
/// SK_PLAYER_LOCK_FOLLOW) stays the net for a drift with any other cause, after its grace.
/// Leg 05 (batch-1217-0555, build 445, mqrun-05-mq105): the host's greet with Balgruuf's 0001A677 took movement and jumping at 05:58:29.627,
/// its Dialogue Menu stored them off 4 ms later, the hold was given back with the menu up (05:58:29.643); the menu's close (05:59:00.382)
/// put them off again (F3 -> EE at 05:59:01.563) with the story's last word EnablePlayerControls of everything (05:57:33): the host could
/// not move or jump to the leg's end, and the leg's checkpoint was refused (MQRUN_SAVE_GUARD, "no story lock holds them").
/// On by default since 12-17 (batch 448; `0` off). Its in-game proof: stall-mq103-180-talk launched from leg 02's export (GYM_CK=
/// mqrun-02-mq103a: a known lock fact) on dev/r804 with the S2 switches (batch-1217-1306/aa82e220): Farengar's forced greeting, conversation
/// 1 held by #2, at its end "player locks: #2's controls told as the story has them at the end of conversation 1 (the story holds none):
/// Game.EnablePlayerControls (SK_PLAYER_LOCK_TALK_END)", PASS in every game. It needs the fact known, so r804 (a taken record) goes with it.
pub fn talk_end_on() -> bool {
    std::env::var("SK_PLAYER_LOCK_TALK_END").map_or(true, |v| v.trim() != "0")
}

/// (r798) The commands that tell a game the story's state of every followed control: an Enable of each flag whose bits no story lock holds,
/// a Disable of each it holds off (`story_off`: `story_off_bits`), with the story's POV type.
pub fn truth_cmds(story_off: u8, pov: i32) -> Vec<Cmd> {
    follow_cmds(FOLLOWED & !story_off, FOLLOWED & story_off, pov)
}

/// (r798, SK_PLAYER_LOCK_TALK_END) The tells due at conversations' ends: each game whose conversation ended, and which one.
#[derive(Clone, Debug, Default)]
pub struct TalkEnds {
    due: BTreeMap<u16, u32>,
}

impl TalkEnds {
    /// Game `id`'s conversation `conv` ended: its tell is due (a later end replaces it: one tell).
    pub fn ended(&mut self, id: u16, conv: u32) {
        self.due.insert(id, conv);
    }

    /// Game `id`'s due tell, taken when no hold the server knows of stands for it (`held`: in a conversation again, a vote's slow hold,
    /// downed): the conversation it is for. While held it stays due.
    pub fn take(&mut self, id: u16, held: bool) -> Option<u32> {
        if held {
            return None;
        }
        self.due.remove(&id)
    }

    /// The games with a tell due.
    pub fn due(&self) -> Vec<u16> {
        self.due.keys().copied().collect()
    }

    /// A player gone: its due tell with it.
    pub fn forget(&mut self, id: u16) {
        self.due.remove(&id);
    }
}

/// (r826, 12-17) `SK_PLAYER_LOCK_SEEN_FREE` (default off; `1` on): a game's own controls are evidence of the story's. On a game that has
/// loaded a save since it joined, a world report with every followed control on (`FOLLOWED`), while no story script has set its controls,
/// shows the story holds none of them: a story lock in force at its save would be off in it (the engine keeps the controls in a save:
/// r729's leg 02), a lock made since would be a script call the server ran (then `controls_off` is Some and decides), and no hold of a
/// game's ever turns a control ON. From that report the fact is known for that game, as if its checkpoint had an empty player_locks.txt
/// (r729): its loads are told the controls no script holds (`resend_free`), its conversations' ends the story's (r798, `truth_cmds`), and
/// the follow rule (r750, when on) judges it. A game whose report never shows them all on (its save holds one off) stays unknown: told
/// nothing, as before. Leg 01 (batch-1218-0140/b129815f, build 449, mqrun-01-mq102): the server was seeded from m8ck-cave (no
/// player_locks.txt, no runtime record: "no lock state known") and no MQ102 script sets the controls, so the fact was unknown for the whole
/// leg; Freya's forced greet with the Whiterun gate guard (000DC9E4, conversation 2) and the host's with Irileth (0001A67F, conversation 3)
/// each had its Dialogue Menu put movement and jumping back off as it closed (01:49:29, 01:52:19), r798's tell at each conversation's end
/// was skipped with no line ("not known: nothing to tell it by"), and the leg's checkpoint was refused (MQRUN_SAVE_GUARD) with every game
/// at MQ103 10. Both had reported every control on since their load (Freya: FFFFFFFF at 01:41:51).
pub fn seen_free_on() -> bool {
    // ON BY DEFAULT since batch 450 (=0 off): dev/r826 (batch-1218-0245/fb04dd4a): stall-mq103-180-talk seeded from `current` (no lock file)
    // PASS: every game "own report has every followed control on ... known", then "#3's controls told as the story has them at the end of
    // conversation 1 (the story holds none): Game.EnablePlayerControls"; load-controls-mq103a PASS unchanged.
    std::env::var("SK_PLAYER_LOCK_SEEN_FREE").map_or(true, |v| v.trim() != "0") // (r826, 12-17)
}

/// (r826, SK_PLAYER_LOCK_SEEN_FREE) The games whose own world report showed every followed control on since their load, no story script
/// having set their controls: for each, the fact is known (the story holds none of them until a script sets them).
#[derive(Clone, Debug, Default)]
pub struct SeenFree {
    ids: std::collections::BTreeSet<u16>,
}

impl SeenFree {
    /// Game `id`'s world report: `reported` its controls, `loaded` it has loaded a save since it joined, `script` a story script has set its
    /// controls (`LockState::controls_off` is Some: that state decides, nothing to learn). True when this report makes the fact known for it
    /// (its first such report: said once).
    pub fn observe(&mut self, id: u16, reported: u8, loaded: bool, script: bool) -> bool {
        if script || !loaded || reported & FOLLOWED != FOLLOWED {
            return false;
        }
        self.ids.insert(id)
    }

    /// Is the fact known for game `id` from its own controls?
    pub fn knows(&self, id: u16) -> bool {
        self.ids.contains(&id)
    }

    /// A player gone: what its game showed with it (a game that comes back shows it again).
    pub fn forget(&mut self, id: u16) {
        self.ids.remove(&id);
    }
}

/// (r729) Game.EnablePlayerControls of every flag (POV type 0): the controls a game holds off with no story script behind them, given back.
/// The native's arithmetic (SkyrimVR.exe 1.4.15 +0x9AC260, out/reports/r729/re/decompile.txt): abMovement turns on kMovement AND kJumping
/// (0x401), then fighting, looking, sneaking, the main four menus, activation, the camera switch and the journal tabs.
pub fn enable_all() -> Cmd {
    (ENABLE.to_string(), 0, (0..CONTROLS).map(|_| CmdArg::Bool(true)).chain(std::iter::once(CmdArg::Int(0))).collect())
}

/// The latest-wins setters on the player (the call as last made IS the state): the native as the games are sent it, and whether it
/// is a method on the player's actor (target 00000014) or a global function (target 0).
const SETTERS: [(&str, bool); 9] = [
    ("Actor.SetRestrained", true),
    ("Actor.SetDontMove", true),
    ("Actor.SetGhost", true),
    ("Actor.SetUnconscious", true),
    ("Game.SetPlayerAIDriven", false),
    ("Game.SetHudCartMode", false),
    ("Game.EnableFastTravel", false),
    ("Game.SetPlayerReportCrime", false),
    ("Game.SetInChargen", false),
];
const DISABLE: &str = "Game.DisablePlayerControls";
const ENABLE: &str = "Game.EnablePlayerControls";
/// Disable/EnablePlayerControls' flags, in the native's order: movement, fighting, camera switch, looking, sneaking, menu, activate,
/// journal tabs; then `aiDisablePOVType`.
pub const CONTROLS: usize = 8;

/// Is this call one of the player's story locks (and so a fact)?
pub fn is_lock(native: &str, target: u32) -> bool {
    if native.eq_ignore_ascii_case(DISABLE) || native.eq_ignore_ascii_case(ENABLE) {
        return target == 0 || target == PLAYER_REF;
    }
    SETTERS.iter().any(|(n, actor)| n.eq_ignore_ascii_case(native) && if *actor { target == PLAYER_REF } else { target == 0 || target == PLAYER_REF })
}

/// One engine command to a game: (native, target, args).
pub type Cmd = (String, u32, Vec<CmdArg>);

/// One player's (or the party's) lock state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LockState {
    /// each setter's last arguments, by its index in `SETTERS`
    set: BTreeMap<usize, Vec<CmdArg>>,
    /// the controls a script disabled (bit k: `CONTROLS` flag k) and the POV type last named; `None`: no script touched them
    controls: Option<(u8, i32)>,
    /// raised on every change
    pub ver: u64,
}

fn scalar(a: &CmdArg) -> bool {
    matches!(a, CmdArg::Bool(_) | CmdArg::Int(_) | CmdArg::Float(_))
}

impl LockState {
    /// A script's call applied; false: not a lock, or nothing changed.
    fn apply(&mut self, native: &str, target: u32, args: &[CmdArg]) -> bool {
        if !is_lock(native, target) || !args.iter().all(scalar) {
            return false;
        }
        let before = (self.set.clone(), self.controls);
        let dis = native.eq_ignore_ascii_case(DISABLE);
        if dis || native.eq_ignore_ascii_case(ENABLE) {
            // the engine's arithmetic: each flag named true is turned off (Disable) or back on (Enable); the others stay
            let (mut off, mut pov) = self.controls.unwrap_or((0, 0));
            for k in 0..CONTROLS {
                if matches!(args.get(k), Some(CmdArg::Bool(true))) {
                    if dis { off |= 1 << k } else { off &= !(1 << k) }
                }
            }
            if let Some(CmdArg::Int(p)) = args.get(CONTROLS) {
                pov = *p;
            }
            self.controls = Some((off, pov));
        } else if let Some(k) = SETTERS.iter().position(|(n, _)| n.eq_ignore_ascii_case(native)) {
            self.set.insert(k, args.to_vec());
        }
        let changed = before != (self.set.clone(), self.controls);
        if changed {
            self.ver += 1;
        }
        changed
    }

    /// The state as engine commands, for a game that has to be told all of it: each setter as last called, and the controls as one
    /// Enable (of every flag that is on) and one Disable (of every flag that is off), so nothing flickers on the way.
    pub fn commands(&self) -> Vec<Cmd> {
        let mut out: Vec<Cmd> = self.set.iter().map(|(&k, a)| (SETTERS[k].0.to_string(), if SETTERS[k].1 { PLAYER_REF } else { 0 }, a.clone())).collect();
        if let Some((off, pov)) = self.controls {
            let flags = |want_off: bool| -> Vec<CmdArg> {
                (0..CONTROLS).map(|k| CmdArg::Bool((off >> k & 1 == 1) == want_off)).chain(std::iter::once(CmdArg::Int(pov))).collect()
            };
            if off != 0xFF {
                out.push((ENABLE.to_string(), 0, flags(false)));
            }
            if off != 0 {
                out.push((DISABLE.to_string(), 0, flags(true)));
            }
        }
        out
    }

    pub fn restrained(&self) -> Option<bool> {
        match self.set.get(&0).and_then(|a| a.first()) {
            Some(CmdArg::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    /// The disabled controls (bit k: `CONTROLS` flag k); `None`: never set by a script.
    pub fn controls_off(&self) -> Option<u8> {
        self.controls.map(|c| c.0)
    }

    /// (r750) The POV type the controls were last named with (0 while no script set them).
    pub fn pov(&self) -> i32 {
        self.controls.map_or(0, |c| c.1)
    }

    fn lines(&self, who: &str) -> Vec<String> {
        let arg = |a: &CmdArg| match a {
            CmdArg::Bool(b) => format!("b{}", *b as u8),
            CmdArg::Int(i) => format!("i{i}"),
            CmdArg::Float(f) => format!("f{:08X}", f.to_bits()),
            _ => "n".to_string(),
        };
        let mut out = vec![format!("{RECORD_TAG} {who} ver {}", self.ver)];
        for (&k, a) in &self.set {
            out.push(format!("{RECORD_TAG} {who} set {}{}", SETTERS[k].0, a.iter().map(|a| format!(" {}", arg(a))).collect::<String>()));
        }
        if let Some((off, pov)) = self.controls {
            out.push(format!("{RECORD_TAG} {who} controls {off:02X} {pov}"));
        }
        out
    }
}

/// The party's lock state and each player's own where a call was one player's alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Locks {
    pub party: LockState,
    /// a player whose state left the party's (a call that was that player's alone): by player id
    pub own: BTreeMap<u16, LockState>,
}

impl Locks {
    /// A story call as it goes out (main.rs `story_outcome_run`). `only`: the one player it is for (`None`: the party). True: the state
    /// changed. Off (`on` false): nothing kept.
    pub fn note(&mut self, on: bool, native: &str, target: u32, args: &[CmdArg], only: Option<u16>) -> bool {
        if !on {
            return false;
        }
        match only {
            Some(id) => {
                let party = &self.party;
                self.own.entry(id).or_insert_with(|| party.clone()).apply(native, target, args)
            }
            None => {
                let mut changed = self.party.apply(native, target, args);
                for s in self.own.values_mut() {
                    changed |= s.apply(native, target, args);
                }
                changed
            }
        }
    }

    pub fn state(&self, id: u16) -> &LockState {
        self.own.get(&id).unwrap_or(&self.party)
    }

    /// What player `id`'s game is told when it joins, resumes or reports `loaded`: its whole current state as engine commands (empty
    /// when no script has locked or released anything yet, or with the fact off).
    pub fn resend(&self, on: bool, id: u16) -> Vec<Cmd> {
        if !on {
            return Vec::new();
        }
        self.state(id).commands()
    }

    /// (r729) What player `id`'s game is told when it reports `loaded`, with `free` = the fact known (seeded
    /// from a checkpoint's player_locks.txt): `resend`, plus `enable_all` when no script has set its controls (`controls_off()` None: a
    /// state with Some(..) already sends its own Enable/Disable, so a story lock stays as the story has it). Without `free`: `resend`.
    pub fn resend_free(&self, on: bool, free: bool, id: u16) -> Vec<Cmd> {
        let mut out = self.resend(on, id);
        if on && free && self.state(id).controls_off().is_none() {
            out.push(enable_all());
        }
        out
    }

    /// The lines for the campaign's runtime.txt (empty while nothing was ever set: an untouched campaign's record is unchanged).
    pub fn record(&self) -> Vec<String> {
        if *self == Locks::default() {
            return Vec::new();
        }
        let mut out = self.party.lines("party");
        for (id, s) in &self.own {
            out.extend(s.lines(&id.to_string()));
        }
        out
    }
}

/// A runtime.txt's `plock` lines read back (all or nothing: Err names the bad line). No lines: the default (nothing known, nothing
/// re-sent: an older record restores as before).
pub fn check_record(lines: &[String]) -> Result<Locks, String> {
    let mut out = Locks::default();
    for l in lines {
        let t: Vec<&str> = l.split(' ').collect();
        let bad = || format!("bad player-lock line `{l}`");
        if t.len() < 4 || t[0] != RECORD_TAG {
            return Err(bad());
        }
        let s = match t[1] {
            "party" => &mut out.party,
            id => out.own.entry(id.parse::<u16>().map_err(|_| bad())?).or_default(),
        };
        match t[2] {
            "ver" => s.ver = t[3].parse().map_err(|_| bad())?,
            "controls" if t.len() == 5 => s.controls = Some((u8::from_str_radix(t[3], 16).map_err(|_| bad())?, t[4].parse().map_err(|_| bad())?)),
            "set" => {
                let k = SETTERS.iter().position(|(n, _)| *n == t[3]).ok_or_else(bad)?;
                let mut args = Vec::new();
                for a in &t[4..] {
                    let (kind, v) = a.split_at(a.len().min(1));
                    args.push(match kind {
                        "b" if v == "0" || v == "1" => CmdArg::Bool(v == "1"),
                        "i" => CmdArg::Int(v.parse().map_err(|_| bad())?),
                        "f" => CmdArg::Float(f32::from_bits(u32::from_str_radix(v, 16).map_err(|_| bad())?)),
                        _ => return Err(bad()),
                    });
                }
                s.set.insert(k, args);
            }
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

/// (mq-run round 348) The lock fact in a checkpoint: `<checkpoint>/player_locks.txt`, the `plock` lines of the campaign's runtime.txt
/// at the export (tools/linux/gym/gym_run.py `export_checkpoint`). A server seeded from a checkpoint (`--seed-saves`, a pristine
/// campaign: no runtime.txt) knew no lock state and told a loading game nothing, so a game whose save was written restrained with its
/// controls off stayed so for good (batch-1205-1102: the MQ101 160 snapshot's two guests never moved, the tower probe stalled 421 s).
pub const SEED_FILE: &str = "player_locks.txt";

/// A checkpoint's `SEED_FILE` read (`check_record`'s lines; blank lines and `#` notes skipped). All or nothing.
pub fn seed_record(text: &str) -> Result<Locks, String> {
    let lines: Vec<String> = text.lines().map(str::trim_end).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect();
    check_record(&lines)
}

/// The lock fact a server seeded from the checkpoint `dir` starts with, and the line to log. None: no file (an older checkpoint:
/// nothing known, nothing told, as before), a file that does not read, or the fact off.
pub fn from_seed(dir: &std::path::Path, on: bool) -> (Option<Locks>, String) {
    let p = dir.join(SEED_FILE);
    if !on {
        return (None, format!("player locks: SK_PLAYER_LOCK_FACT=0: the checkpoint's {SEED_FILE} is not read"));
    }
    match std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| seed_record(&t)) {
        Ok(l) => {
            let line = format!(
                "player locks: seeded from the checkpoint's {SEED_FILE}: restrained {:?}, controls off {:?}, version {} ({} players with a state of their own)",
                l.party.restrained(),
                l.party.controls_off(),
                l.party.ver,
                l.own.len()
            );
            (Some(l), line)
        }
        Err(e) => (None, format!("player locks: {}: not read ({e}): no lock state known, a loading game is told nothing (a checkpoint from before round 348: its leg writes it again)", p.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(v: &[bool]) -> Vec<CmdArg> {
        v.iter().map(|&x| CmdArg::Bool(x)).collect()
    }
    /// Disable/Enable's arguments as the compiler fills them (the eight flags, the POV type).
    fn ctl(v: [bool; 8]) -> Vec<CmdArg> {
        v.iter().map(|&x| CmdArg::Bool(x)).chain([CmdArg::Int(0)]).collect()
    }
    const DIS_DEFAULT: [bool; 8] = [true, true, false, false, false, true, true, false];
    const ALL: [bool; 8] = [true; 8];

    /// Three games applying what they are sent, the way the engine does: the test's stand-in for a game.
    #[derive(Default, Clone, Debug, PartialEq)]
    struct Game {
        restrained: bool,
        ai: bool,
        cart: bool,
        off: u8,
        told: usize,
    }
    impl Game {
        fn apply(&mut self, c: &Cmd) {
            self.told += 1;
            let first = matches!(c.2.first(), Some(CmdArg::Bool(true)));
            match c.0.as_str() {
                "Actor.SetRestrained" => self.restrained = first,
                "Game.SetPlayerAIDriven" => self.ai = first,
                "Game.SetHudCartMode" => self.cart = first,
                DISABLE | ENABLE => {
                    for k in 0..CONTROLS {
                        if matches!(c.2[k], CmdArg::Bool(true)) {
                            if c.0 == DISABLE { self.off |= 1 << k } else { self.off &= !(1 << k) }
                        }
                    }
                }
                _ => {}
            }
        }
        fn can_move(&self) -> bool {
            !self.restrained && !self.ai && self.off & 1 == 0
        }
    }

    /// The server's send on a change, as main.rs does it: the call itself to every joined game, the host too (r984: with the fact off as well).
    fn change(l: &mut Locks, on: bool, games: &mut BTreeMap<u16, Game>, native: &str, target: u32, args: Vec<CmdArg>) {
        l.note(on, native, target, &args, None);
        for g in games.values_mut() {
            g.apply(&(native.to_string(), target, args.clone()));
        }
    }

    fn helgen_lock(l: &mut Locks, on: bool, games: &mut BTreeMap<u16, Game>) {
        change(l, on, games, "Game.DisablePlayerControls", 0, ctl(DIS_DEFAULT));
        change(l, on, games, "Game.SetHudCartMode", 0, b(&[true]));
        change(l, on, games, "Actor.SetRestrained", 0x14, b(&[true]));
    }
    fn helgen_release(l: &mut Locks, on: bool, games: &mut BTreeMap<u16, Game>) {
        change(l, on, games, "Actor.SetRestrained", 0x14, b(&[false]));
        change(l, on, games, "Game.EnablePlayerControls", 0, ctl(ALL));
        change(l, on, games, "Game.SetHudCartMode", 0, b(&[false]));
    }

    #[test]
    fn round323_lock_then_release_each_game_told_once_per_change_the_host_too() {
        let mut l = Locks::default();
        let mut games: BTreeMap<u16, Game> = (1..=3).map(|id| (id, Game::default())).collect();
        helgen_lock(&mut l, true, &mut games);
        assert!(games.values().all(|g| g.told == 3 && !g.can_move() && g.cart), "three changes, each game told each once (the host too): {games:?}");
        assert_eq!((l.party.restrained(), l.party.controls_off(), l.party.ver), (Some(true), Some(0b0110_0011), 3));
        helgen_release(&mut l, true, &mut games);
        assert!(games.values().all(|g| g.told == 6 && g.can_move() && !g.cart), "{games:?}");
        assert_eq!((l.party.restrained(), l.party.controls_off(), l.party.ver), (Some(false), Some(0), 6));
        // the same call again changes nothing (no new version)
        assert!(!l.note(true, "Actor.SetRestrained", 0x14, &b(&[false]), None));
        assert_eq!(l.party.ver, 6);
    }

    #[test]
    fn round323_a_game_that_loads_after_the_release_is_told_free_and_one_that_loads_mid_lock_is_told_locked() {
        let mut l = Locks::default();
        let mut games: BTreeMap<u16, Game> = (1..=3).map(|id| (id, Game::default())).collect();
        assert!(l.resend(true, 2).is_empty(), "nothing set yet: a join is told nothing");
        helgen_lock(&mut l, true, &mut games);
        // a late joiner (a fresh game, free by its own save) is told the lock
        let mut late = Game::default();
        l.resend(true, 4).iter().for_each(|c| late.apply(c));
        assert!(late.restrained && late.cart && late.off == 0b0110_0011 && !late.can_move(), "{late:?}");
        // Bjorn's game saves here (restrained), the release goes out, then it loads that save: batch-1204-1800's fault
        let saved = games[&2].clone();
        helgen_release(&mut l, true, &mut games);
        let mut loaded = saved;
        assert!(!loaded.can_move(), "the save holds the restraint");
        l.resend(true, 2).iter().for_each(|c| loaded.apply(c));
        assert!(loaded.can_move() && !loaded.cart && loaded.off == 0, "told free on its `loaded`: {loaded:?}");
        // and a game holding an old FREE save that loads while the party is locked again is told locked
        change(&mut l, true, &mut games, "Game.DisablePlayerControls", 0, ctl([true, false, false, false, false, false, false, false]));
        let mut old = Game::default();
        l.resend(true, 3).iter().for_each(|c| old.apply(c));
        assert_eq!(old.off, 1, "movement off alone: the Enable half of the re-send turns nothing else off");
        assert!(!old.can_move());
    }

    #[test]
    fn round323_the_resend_is_the_newest_state_a_stale_lock_never_has_the_last_word() {
        // a resumed game is replayed the outbox's recent commands in their order (the lock among them), THEN the fact: whatever the
        // replay held, the game ends as the server has it. Every interleaving of an old command before the re-send ends the same.
        let mut l = Locks::default();
        let mut games = BTreeMap::new();
        helgen_lock(&mut l, true, &mut games);
        let v_lock = l.party.ver;
        helgen_release(&mut l, true, &mut games);
        assert!(l.party.ver > v_lock, "each change raises the version");
        let stale: Vec<Cmd> = vec![("Actor.SetRestrained".into(), 0x14, b(&[true])), (DISABLE.into(), 0, ctl(DIS_DEFAULT)), ("Game.SetHudCartMode".into(), 0, b(&[true]))];
        for n in 0..=stale.len() {
            let mut g = Game::default();
            stale[..n].iter().for_each(|c| g.apply(c)); // (the outbox's replay)
            l.resend(true, 2).iter().for_each(|c| g.apply(c)); // (the join replay: after it, main.rs)
            assert!(g.can_move() && !g.cart && g.off == 0, "after {n} stale commands: {g:?}");
        }
    }

    /// (round 348) batch-1205-1102: the tower probe's server was seeded from the MQ101 160 checkpoint with a pristine campaign and told
    /// the two guests nothing; their saves were written before the release reached them.
    #[test]
    fn round348_a_server_seeded_from_a_checkpoint_tells_the_release() {
        let mut l = Locks::default();
        let mut games: BTreeMap<u16, Game> = (1..=3).map(|id| (id, Game::default())).collect();
        helgen_lock(&mut l, true, &mut games);
        let frozen = games[&2].clone(); // (a guest's save, written before the release reached its game)
        assert!(!frozen.can_move());
        helgen_release(&mut l, true, &mut games);
        let dir = std::env::temp_dir().join(format!("sk-plock-seed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // (no file: an older checkpoint, nothing known)
        let (none, line) = from_seed(&dir, true);
        assert!(none.is_none() && line.contains("not read"), "{line}");
        std::fs::write(dir.join(SEED_FILE), format!("# the party's story locks\n{}\n", l.record().join("\n"))).unwrap();
        let (back, line) = from_seed(&dir, true);
        let back = back.expect(&line);
        assert_eq!(back, l, "{line}");
        assert!(line.contains("seeded from the checkpoint"), "{line}");
        // what a game that loads the checkpoint is told: the same commands the live server would send it
        assert_eq!(back.resend(true, 2), l.resend(true, 2));
        let mut g = frozen.clone();
        for c in back.resend(true, 2) {
            g.apply(&c);
        }
        assert!(g.can_move() && !g.cart && g.off == 0, "the game that loaded its frozen save, told the checkpoint's state: {g:?}");
        // (before: the seeded server's state was the default, and the game was told nothing)
        assert!(Locks::default().resend(true, 2).is_empty() && !frozen.can_move());
        assert!(from_seed(&dir, false).0.is_none(), "the fact off: not read");
        std::fs::write(dir.join(SEED_FILE), "plock party set Actor.Nope b1\n").unwrap();
        assert!(from_seed(&dir, true).0.is_none(), "a bad line: all or nothing");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// (r729) mqrun-02-mq103a: leg 02's export wrote Bjorn's and Freya's saves with movement and jumping off (the engine's 0x401: what
    /// DisablePlayerControls' abMovement takes, and a forced greet's hold) and no story lock (the checkpoint's player_locks.txt has 0 lines).
    /// Every start from it kept them off: the fact, never set by a script, told the loading games nothing.
    #[test]
    fn r729_a_known_fact_with_no_script_lock_frees_a_save_that_holds_the_controls_off() {
        let seeded = seed_record("# the party's story locks at the export (0 lines of the campaign's runtime.txt)\n").unwrap();
        assert_eq!(seeded, Locks::default(), "an empty seed file reads as no lock at all");
        // Bjorn's game after loading the checkpoint: movement (and with it jumping) off, as its save had it
        let mut bjorn = Game { off: 1, ..Default::default() };
        assert!(!bjorn.can_move());
        // before (the fact not known; or with SK_PLAYER_LOCK_FREE off, gone since r760): told nothing, locked for the whole run
        assert!(seeded.resend(true, 2).is_empty() && seeded.resend_free(true, false, 2).is_empty());
        // the fact known: one EnablePlayerControls of every flag, and the game moves (and so jumps) again
        let told = seeded.resend_free(true, true, 2);
        assert_eq!(told, vec![enable_all()]);
        assert_eq!((told[0].0.as_str(), told[0].2.len()), (ENABLE, CONTROLS + 1), "the native's eight flags and the POV type");
        told.iter().for_each(|c| bjorn.apply(c));
        assert!(bjorn.can_move() && bjorn.off == 0, "{bjorn:?}");
        // a game that loads with its controls on is told the same, and stays as it was
        let mut host = Game::default();
        seeded.resend_free(true, true, 1).iter().for_each(|c| host.apply(c));
        assert!(host.can_move() && host.off == 0);
        // the fact off (SK_PLAYER_LOCK_FACT=0): nothing, as before
        assert!(seeded.resend_free(false, true, 2).is_empty());
    }

    /// (r729) The free re-tell never undoes a story lock: a state a script set (Helgen's cart, a lock released to all-on) is told as before.
    #[test]
    fn r729_the_free_retell_keeps_a_story_lock_and_adds_nothing_to_a_set_state() {
        let mut l = Locks::default();
        let mut games: BTreeMap<u16, Game> = (1..=3).map(|id| (id, Game::default())).collect();
        helgen_lock(&mut l, true, &mut games);
        assert_eq!(l.resend_free(true, true, 2), l.resend(true, 2), "a held lock: no extra Enable");
        let mut g = Game::default();
        l.resend_free(true, true, 2).iter().for_each(|c| g.apply(c));
        assert!(!g.can_move() && g.restrained && g.off == 0b0110_0011, "locked as the story has it: {g:?}");
        helgen_release(&mut l, true, &mut games);
        assert_eq!(l.party.controls_off(), Some(0));
        assert_eq!(l.resend_free(true, true, 2), l.resend(true, 2), "a released state already carries its own Enable of every flag");
        // one player's own lock (Errand Skip's `only`) is that player's: the others, untouched by any script, are freed
        let mut own = Locks::default();
        own.note(true, DISABLE, 0, &ctl([true, false, false, false, false, false, false, false]), Some(3));
        assert_eq!(own.resend_free(true, true, 3), own.resend(true, 3));
        assert_eq!(own.resend_free(true, true, 2), vec![enable_all()]);
    }

    /// (r750) What a game reports with nothing held (VR: the POV switch's bit on too).
    const ALL_ON: u8 = 0xFF;

    /// (r750) A game's reported controls taking a native as the engine does (+0x9AC260; the netbot's --controls the same).
    fn apply_report(c: &Cmd, r: &mut u8) {
        let m = DRIVES.iter().filter(|&&(k, _)| matches!(c.2.get(k), Some(CmdArg::Bool(true)))).fold(0, |a, &(_, b)| a | b);
        if c.0 == ENABLE {
            *r |= m;
        } else if c.0 == DISABLE {
            *r &= !m;
        }
    }

    /// (r750) Leg 06 (batch-1214-0627): the story's last word on the controls was EnablePlayerControls of everything (853.148); at 1563.6
    /// Freya's game reported move and jump off (EE: the Dialogue Menu's close put back the controls stored under the forced greet's hold) and
    /// kept it to the leg's end, its checkpoint refused. Told abMovement once the drift outlasts the grace, it follows the story again.
    #[test]
    fn r750_leg06_a_game_that_turned_its_own_movement_off_is_told_it_back_after_the_grace() {
        let mut l = Locks::default();
        let mut games = BTreeMap::new();
        helgen_lock(&mut l, true, &mut games);
        helgen_release(&mut l, true, &mut games);
        let off = story_off_bits(l.state(1), false);
        assert_eq!(off, Some(0), "a script's release: nothing held");
        let mut f = Follower::default();
        let (mut freya, start) = (0xEEu8, 1563.6);
        let (mut t, mut told, mut follows) = (start, Vec::new(), None);
        while t < start + 40.0 {
            match f.observe(1, t, freya, off, false, l.state(1).pov()) {
                Step::Tell { cmds, off: o, on, held, n } => {
                    assert!(held >= FOLLOW_GRACE_S && o == bits::MOVE | bits::JUMP && on == 0 && n == 1, "{held} {o:02X} {on:02X} {n}");
                    cmds.iter().for_each(|c| apply_report(c, &mut freya));
                    told.push((t, cmds));
                }
                Step::Follows { told: n } => {
                    follows = Some(n);
                    break;
                }
                Step::Nothing => {}
                s => panic!("{s:?}"),
            }
            t += 1.5;
        }
        assert_eq!(told.len(), 1, "told once: {told:?}");
        assert_eq!(told[0].1, vec![(ENABLE.to_string(), 0, ctl([true, false, false, false, false, false, false, false]))], "abMovement alone: it gives back jumping too");
        assert!(told[0].0 - start >= FOLLOW_GRACE_S && told[0].0 - start < FOLLOW_GRACE_S + 1.6, "the first report past the grace: {}", told[0].0 - start);
        assert_eq!((freya, follows), (ALL_ON, Some(1)), "its next report is the story's");
    }

    /// (r750) A story lock is followed, never fought: a game holding what the story holds is left alone; one whose own restore turned the held
    /// controls back on is told the Disable.
    #[test]
    fn r750_a_story_lock_is_followed_never_fought() {
        let mut l = Locks::default();
        let mut games = BTreeMap::new();
        helgen_lock(&mut l, true, &mut games); // (DIS_DEFAULT: movement, fighting, menu, activate)
        let off = story_off_bits(l.state(2), false).expect("a script set them");
        assert_eq!(off, bits::MOVE | bits::JUMP | bits::FIGHT, "the menu and activate flags drive no report bit");
        let mut f = Follower::default();
        let locked = ALL_ON & !off;
        for k in 0..40 {
            assert_eq!(f.observe(2, k as f64 * 1.5, locked, Some(off), false, 0), Step::Nothing, "held as the story holds it");
        }
        let mut loose = ALL_ON;
        let mut told = None;
        for k in 0..12 {
            if let Step::Tell { cmds, off: o, on, .. } = f.observe(3, k as f64 * 1.5, loose, Some(off), false, 0) {
                assert_eq!((o, on), (0, off));
                told = Some(cmds);
                break;
            }
        }
        let cmds = told.expect("told");
        assert_eq!(cmds, vec![(DISABLE.to_string(), 0, ctl([true, true, false, false, false, false, false, false]))]);
        cmds.iter().for_each(|c| apply_report(c, &mut loose));
        assert_eq!(loose, locked);
        assert_eq!(f.observe(3, 30.0, loose, Some(off), false, 0), Step::Follows { told: 1 });
    }

    /// (r750) No fact known: nothing to judge by. A hold the server knows of (the forced greet's while its conversation stands, a vote's slow
    /// hold, downed) is exempt however long it lasts, and a drift's grace starts after it.
    #[test]
    fn r750_an_unknown_fact_and_the_holds_the_server_knows_are_left_alone() {
        assert_eq!(story_off_bits(&LockState::default(), false), None, "no script set them and no checkpoint's file");
        assert_eq!(story_off_bits(&LockState::default(), true), Some(0), "a checkpoint's file (an empty one too): no lock there means none");
        let mut f = Follower::default();
        for k in 0..30 {
            assert_eq!(f.observe(1, k as f64, 0xEE, None, false, 0), Step::Nothing);
            assert_eq!(f.observe(2, k as f64, 0xEE, Some(0), true, 0), Step::Nothing);
        }
        let first = (30..50).find(|&k| matches!(f.observe(2, k as f64, 0xEE, Some(0), false, 0), Step::Tell { .. }));
        assert_eq!(first, Some(30 + FOLLOW_GRACE_S as i32), "the grace counted from the hold's end");
    }

    /// (r750) A game that never takes the tell: told again every FOLLOW_RETRY_S, FOLLOW_TRIES times, given up on once, then nothing until it
    /// follows the story.
    #[test]
    fn r750_tells_are_spaced_and_capped_then_left_until_the_drift_ends() {
        let mut f = Follower::default();
        let (mut tells, mut gave_up, mut t) = (Vec::new(), 0, 0.0);
        while t < 200.0 {
            match f.observe(1, t, 0xEE, Some(0), false, 0) {
                Step::Tell { n, .. } => tells.push((t, n)),
                Step::GaveUp { .. } => gave_up += 1,
                Step::Nothing => {}
                s => panic!("{s:?}"),
            }
            t += 1.5;
        }
        assert_eq!(tells.iter().map(|x| x.1).collect::<Vec<_>>(), (1..=FOLLOW_TRIES).collect::<Vec<_>>(), "{tells:?}");
        assert!(tells.windows(2).all(|w| w[1].0 - w[0].0 >= FOLLOW_RETRY_S), "{tells:?}");
        assert_eq!(gave_up, 1, "said once");
        assert_eq!(f.observe(1, t, ALL_ON, Some(0), false, 0), Step::Follows { told: FOLLOW_TRIES });
        assert_eq!(f.observe(1, t + 1.5, 0xEE, Some(0), false, 0), Step::Nothing, "a new drift: its own grace");
    }

    /// (r750) Activation and the camera switch are PlayerControls' own flags and the report's menu bit is not the natives' main four: a game
    /// with them off (a vote's hold of activate, a race menu's POV) is no drift of the story's.
    #[test]
    fn r750_the_reports_other_bits_are_never_judged() {
        let r = ALL_ON & !(bits::ACTIVATE | bits::MENU | bits::POV);
        assert_eq!(strays(0, r), (0, 0));
        let mut f = Follower::default();
        for k in 0..40 {
            assert_eq!(f.observe(1, k as f64, r, Some(0), false, 0), Step::Nothing);
        }
    }

    #[test]
    fn r750_follow_cmds_name_each_flag_once() {
        let en = |v| (ENABLE.to_string(), 0u32, ctl(v));
        let dis = |v| (DISABLE.to_string(), 0u32, ctl(v));
        assert_eq!(follow_cmds(bits::JUMP, 0, 0), vec![en([true, false, false, false, false, false, false, false])], "jumping comes back with abMovement");
        assert_eq!(
            follow_cmds(bits::LOOK | bits::SNEAK, bits::FIGHT, 0),
            vec![en([false, false, false, true, true, false, false, false]), dis([false, true, false, false, false, false, false, false])]
        );
        assert!(follow_cmds(0, 0, 0).is_empty());
        assert_eq!(follow_cmds(bits::MOVE, 0, 2)[0].2.last(), Some(&CmdArg::Int(2)), "the story's POV type");
        assert_eq!(strays(bits::MOVE | bits::JUMP, ALL_ON & !bits::FIGHT), (bits::FIGHT, bits::MOVE | bits::JUMP));
    }

    /// (r750) Reports far apart (a load screen) start a drift's grace again.
    #[test]
    fn r750_a_gap_in_the_reports_starts_the_grace_again() {
        let mut f = Follower::default();
        for k in 0..4 {
            assert_eq!(f.observe(1, k as f64 * 1.5, 0xEE, Some(0), false, 0), Step::Nothing);
        }
        let held = (0..12).find_map(|k| match f.observe(1, 25.0 + k as f64 * 1.5, 0xEE, Some(0), false, 0) {
            Step::Tell { held, .. } => Some(held),
            _ => None,
        });
        let held = held.expect("told");
        assert!(held >= FOLLOW_GRACE_S && held < FOLLOW_GRACE_S + 1.6, "counted from the first report after the gap: {held}");
    }

    #[test]
    fn round323_a_server_restart_keeps_the_state() {
        let mut l = Locks::default();
        assert!(l.record().is_empty(), "an untouched campaign writes no line (older records unchanged)");
        assert_eq!(check_record(&[]).unwrap(), Locks::default(), "an older record: nothing known");
        let mut games = BTreeMap::new();
        helgen_lock(&mut l, true, &mut games);
        l.note(true, "Game.SetInChargen", 0, &b(&[true, true, false]), None);
        l.note(true, "Game.SetPlayerAIDriven", 0, &b(&[true]), Some(3)); // (one player's alone)
        let rec = l.record();
        assert!(rec.iter().all(|r| r.starts_with("plock ")), "{rec:?}");
        let back = check_record(&rec).unwrap();
        assert_eq!(back, l, "{rec:?}");
        assert_eq!(back.resend(true, 2), l.resend(true, 2));
        assert_eq!(back.resend(true, 3), l.resend(true, 3));
        assert!(check_record(&["plock party set Actor.Nope b1".to_string()]).is_err());
        assert!(check_record(&["plock party controls zz 0".to_string()]).is_err());
    }

    #[test]
    fn round323_one_players_call_is_that_players_alone_and_the_partys_reaches_everyone() {
        let mut l = Locks::default();
        l.note(true, "Game.DisablePlayerControls", 0, &ctl(DIS_DEFAULT), Some(2));
        assert_eq!(l.state(2).controls_off(), Some(0b0110_0011));
        assert_eq!(l.state(1).controls_off(), None, "the party's untouched");
        assert!(l.resend(true, 1).is_empty());
        l.note(true, "Actor.SetRestrained", 0x14, &b(&[true]), None);
        assert_eq!((l.state(1).restrained(), l.state(2).restrained()), (Some(true), Some(true)), "a party call reaches the player with a state of its own too");
        l.note(true, "Game.EnablePlayerControls", 0, &ctl(ALL), Some(2));
        assert_eq!(l.state(2).controls_off(), Some(0));
    }

    #[test]
    fn round323_only_the_players_locks_are_facts() {
        assert!(is_lock("actor.setrestrained", 0x14) && !is_lock("Actor.SetRestrained", 0x000A2C8E), "an NPC's restraint is storyactors.rs's");
        assert!(is_lock("Game.EnablePlayerControls", 0) && is_lock("Game.SetHudCartMode", 0) && is_lock("Game.SetPlayerAIDriven", 0));
        for n in ["Game.ForceThirdPerson", "Actor.SetVehicle", "Game.FadeOutGame", "Game.ShakeCamera", "ObjectReference.MoveTo", "Game.SetBeastForm"] {
            assert!(!is_lock(n, 0x14) && !is_lock(n, 0), "{n} stays an event");
        }
        // a call whose arguments are not plain values is not kept (nothing to re-send safely)
        let mut l = Locks::default();
        assert!(!l.note(true, "Actor.SetRestrained", 0x14, &[CmdArg::Form(1, "Actor".into())], None));
    }

    /// (r798) The engine around a game's own conversation (SkyrimVR.exe 1.4.15; r750's notes): the live word, the Dialogue Menu's stored copy
    /// (None: nothing stored), the natives changing both (storeState on).
    #[derive(Debug)]
    struct Engine {
        live: u8,
        stored: Option<u8>,
    }

    impl Engine {
        fn apply(&mut self, c: &Cmd) {
            apply_report(c, &mut self.live);
            if let Some(s) = self.stored.as_mut() {
                apply_report(c, s);
            }
        }
        /// The forced greet's hold (movement and jumping, the live word: HoldsKeepStore=0), the menu's open (StoreControls), the hold given
        /// back under the menu (the live word alone).
        fn greet_opens(&mut self) {
            let held = self.live & (bits::MOVE | bits::JUMP);
            self.live &= !held;
            self.stored = Some(self.live);
            self.live |= held;
        }
        /// The menu's close (LoadStoredControls).
        fn closes(&mut self) {
            if let Some(s) = self.stored.take() {
                self.live = s;
            }
        }
    }

    /// (r798) Leg 05 (batch-1217-0555, build 445): the host's forced greet stored movement and jumping off under its Dialogue Menu, the close
    /// put them back (F3 -> EE) with the story holding nothing. Told the story's controls at the conversation's end, the game has them
    /// again whether the tell lands after the menu's close or before it (the natives' storeState); with a movement lock in force the tell is
    /// its Disable, never an Enable of it.
    #[test]
    fn r798_leg05_the_holder_is_told_the_storys_controls_at_its_conversations_end() {
        // the fault as it was: nothing told after the close
        let mut e = Engine { live: ALL_ON, stored: None };
        e.greet_opens();
        assert_eq!(e.live, ALL_ON, "the hold given back in the live word");
        e.closes();
        assert_eq!(e.live & FOLLOWED, FOLLOWED & !(bits::MOVE | bits::JUMP), "leg 05: movement and jumping off for good");
        // told at the end, after the close
        let known = story_off_bits(&LockState::default(), true).expect("a known fact with no script lock");
        assert_eq!(known, 0);
        let cmds = truth_cmds(known, 0);
        assert_eq!(cmds.len(), 1, "one Enable, no Disable: {cmds:?}");
        assert_eq!(cmds[0].0, ENABLE);
        let want: Vec<CmdArg> = [true, true, false, true, true, false, false, false].into_iter().map(CmdArg::Bool).chain(std::iter::once(CmdArg::Int(0))).collect();
        assert_eq!(cmds[0].2, want, "movement, fighting, looking and sneaking: the flags a report bit follows");
        for c in &cmds {
            e.apply(c);
        }
        assert_eq!(e.live & FOLLOWED, FOLLOWED, "the story's controls again");
        // told while the menu is still up (the server's end before the game's close): the stored copy takes it, the close keeps it
        let mut e = Engine { live: ALL_ON, stored: None };
        e.greet_opens();
        for c in &cmds {
            e.apply(c);
        }
        e.closes();
        assert_eq!(e.live & FOLLOWED, FOLLOWED, "a tell under the menu survives its close");
        // the story holds movement off: the tell re-asserts the Disable and enables only the rest
        let mut l = Locks::default();
        l.note(true, DISABLE, 0, &ctl([true, false, false, false, false, false, false, false]), None);
        let off = story_off_bits(l.state(2), true).unwrap();
        assert_eq!(off, bits::MOVE | bits::JUMP);
        let cmds = truth_cmds(off, l.state(2).pov());
        assert!(cmds.iter().any(|c| c.0 == DISABLE && c.2[0] == CmdArg::Bool(true)), "the movement lock told: {cmds:?}");
        assert!(cmds.iter().all(|c| c.0 != ENABLE || c.2[0] == CmdArg::Bool(false)), "never an Enable of the story's lock: {cmds:?}");
        let mut e = Engine { live: ALL_ON & !(bits::MOVE | bits::JUMP), stored: None };
        e.greet_opens();
        e.closes();
        for c in &cmds {
            e.apply(c);
        }
        assert_eq!(e.live & FOLLOWED, FOLLOWED & !(bits::MOVE | bits::JUMP), "movement off, as the story has it");
        // an unknown fact (no script set the controls, no checkpoint seeded the server): nothing to tell
        assert_eq!(story_off_bits(&LockState::default(), false), None);
    }

    /// (r798) A tell due at a conversation's end waits while a hold the server knows of stands for that game (a vote's slow hold, a new
    /// conversation, downed), is taken once, and goes with a player who leaves; a second end before it is taken is one tell.
    #[test]
    fn r798_a_due_tell_waits_out_the_holds_and_is_taken_once() {
        let mut t = TalkEnds::default();
        assert_eq!(t.take(2, false), None, "nothing due");
        t.ended(2, 7);
        assert_eq!(t.due(), vec![2]);
        assert_eq!(t.take(2, true), None, "held (the vote's slow hold): it waits");
        assert_eq!(t.due(), vec![2]);
        t.ended(2, 8);
        assert_eq!(t.take(2, false), Some(8), "taken once the hold ends: the latest conversation's");
        assert_eq!(t.take(2, false), None, "once");
        t.ended(3, 9);
        t.forget(3);
        assert!(t.due().is_empty(), "a player gone: its tell with it");
        assert!(talk_end_on() || std::env::var("SK_PLAYER_LOCK_TALK_END").is_ok_and(|v| v.trim() == "0"), "default on (batch 448); =0 off");
    }

    /// (r826) Leg 01 (batch-1218-0140/b129815f, build 449): the server seeded from m8ck-cave, a checkpoint with no player_locks.txt and no
    /// record, so the fact was unknown; Freya's and the host's forced greets each had the Dialogue Menu's close put movement and jumping back
    /// off, and r798's tell at each conversation's end had nothing to tell by. With SK_PLAYER_LOCK_SEEN_FREE the games' own reports (every
    /// control on since the load, no script lock) make the fact known for each, and the holder is told the story's controls back.
    #[test]
    fn r826_leg01_a_game_seen_with_every_control_on_knows_the_fact_and_its_holder_is_told_back() {
        let none = LockState::default();
        // the fault as it was: the fact unknown, nothing to tell by; the close leaves movement and jumping off
        assert_eq!(story_off_bits(&none, false), None, "m8ck-cave: no file, no record, no script: unknown");
        let mut e = Engine { live: ALL_ON, stored: None };
        e.greet_opens();
        e.closes();
        assert_eq!(e.live & FOLLOWED, FOLLOWED & !(bits::MOVE | bits::JUMP), "leg 01: Freya's and the host's state at the export");
        // seen: each game reported every control on after its load (Freya FFFFFFFF at 01:41:51), no script set them
        let mut seen = SeenFree::default();
        assert!(seen.observe(3, ALL_ON, true, false), "Freya's first all-on report makes the fact known for her");
        assert!(!seen.observe(3, ALL_ON, true, false), "said once");
        assert!(seen.knows(3) && !seen.knows(1), "per game: the host has shown nothing yet");
        let known = story_off_bits(&none, seen.knows(3)).expect("known from her own report");
        assert_eq!(known, 0, "the story holds none");
        let cmds = truth_cmds(known, 0);
        assert_eq!((cmds.len(), cmds[0].0.as_str()), (1, ENABLE), "one Enable of the followed flags: {cmds:?}");
        // told at the conversation's end, before the menu's close (leg 01: the server's end 8.2 s and 6.4 s ahead of it) or after it
        let mut e = Engine { live: ALL_ON, stored: None };
        e.greet_opens();
        for c in &cmds {
            e.apply(c);
        }
        e.closes();
        assert_eq!(e.live & FOLLOWED, FOLLOWED, "a tell under the menu survives its close");
        let mut e = Engine { live: ALL_ON, stored: None };
        e.greet_opens();
        e.closes();
        for c in &cmds {
            e.apply(c);
        }
        assert_eq!(e.live & FOLLOWED, FOLLOWED, "a tell after the close gives them back");
    }

    /// (r826) What is never learned: a report with a followed control off (the save may hold a story lock: unknown, told nothing, as before;
    /// the bits it reports beyond the followed ones do not count), one from before the game's load, one while a script has set its controls
    /// (that state decides); and a player who leaves takes it with them.
    #[test]
    fn r826_seen_free_learns_only_from_every_control_on_after_a_load_with_no_script_lock() {
        let mut seen = SeenFree::default();
        let off_move = ALL_ON & !(bits::MOVE | bits::JUMP);
        assert!(!seen.observe(2, off_move, true, false), "movement off at its load: the save may hold a lock");
        assert!(!seen.observe(2, ALL_ON & !bits::FIGHT, true, false), "a vote's hold (fighting off): not all on");
        assert!(!seen.observe(2, ALL_ON, false, false), "before its load (another world's controls)");
        assert!(!seen.observe(2, ALL_ON, true, true), "a script set its controls: that state decides");
        assert!(!seen.knows(2));
        assert_eq!(story_off_bits(&LockState::default(), seen.knows(2)), None, "still unknown: told nothing");
        assert!(seen.observe(2, FOLLOWED, true, false), "the followed bits all on is enough (menu, activate and POV are not the story's here)");
        // a script lock made after: it decides, never the seen fact (a Disable of movement, never an Enable of it)
        let mut l = Locks::default();
        l.note(true, DISABLE, 0, &ctl([true, false, false, false, false, false, false, false]), None);
        let off = story_off_bits(l.state(2), seen.knows(2)).unwrap();
        assert_eq!(off, bits::MOVE | bits::JUMP);
        assert!(truth_cmds(off, 0).iter().all(|c| c.0 != ENABLE || c.2[0] == CmdArg::Bool(false)), "never an Enable of the story's lock");
        seen.forget(2);
        assert!(!seen.knows(2), "a player gone: its game shows it again when it is back");
        assert!(seen_free_on() || std::env::var("SK_PLAYER_LOCK_SEEN_FREE").is_ok_and(|v| v.trim() == "0"), "default on (batch 450); =0 off");
    }

    #[test]
    fn round323_switch_off_keeps_no_state_and_still_tells_every_game() {
        let mut l = Locks::default();
        let mut games: BTreeMap<u16, Game> = (1..=3).map(|id| (id, Game::default())).collect();
        helgen_lock(&mut l, false, &mut games);
        assert_eq!(l, Locks::default(), "nothing kept");
        assert!(l.resend(false, 2).is_empty() && l.record().is_empty());
        assert!(games.values().all(|g| g.told == 3), "(r984) each game is sent each change once, the host too: {games:?}");
    }
}
