//! The vote hold (design, 2026-11-07; the slow hold 2026-11-17): while the party votes (a party conversation's line, talk.rs; a story
//! choice such as MQ101's Hadvar or Ralof, main.rs `open_vote`), the campaign's setting `vote_pause` decides how the world waits for it.
//!
//! - **`slow`** (the default since 2026-11-18; 2026-11-17, "pausing the game could be bad in VR"): every game in the campaign slows to the server's factor (default
//!   0.1, ramped in over 0.4 s and out over 0.6 s; `SlowCfg`, the server's `--vote-slow*` flags) and dims slightly; the server's world
//!   for the campaign (its sim, the fights, the streamed NPCs) runs at the same factor. Each player can still look round freely and
//!   move (slowly). Nobody can act on the outcome early: while the hold stands the server refuses every action that changes shared
//!   state (`refuses`: activate/take/containers, claims, starting a conversation, blows, kill reports, fights, shouts, gifts and trades;
//!   the sim's Activate/Swing/Attack/Cast/Shout inputs, simhost.rs), refused and not queued, and no blow lands on a player (main.rs
//!   drops a foe's `npchit`). The story's scenes and timers, the grudges' ambushes and the world clock stand still as under `all` (a
//!   vote is about the story: nothing in it moves before the party decides; at 0.1 they would barely move anyway).
//! - **`all`** (the default until the gym proved `slow`, vote-slow-hold batch-1118-1312 and its repeat): every player's game in the campaign pauses and shows the vote, and the
//!   server's world for the campaign (its sim: NPCs, combat; the story's scenes and timers; the world clock; the grudges' ambushes) is
//!   held for the vote's duration. A paused player can't be hit, and nobody can act on the outcome early.
//! - **`nearby`**: only the vote's voters pause (a party conversation's participants); the world runs for everyone else.
//! - **`none`**: nobody pauses.
//!
//! The Realm has no story votes: its hold is always `none` (main.rs), whatever the flag; the factor is a campaign's alone.
//!
//! **The world's time** is a warp of the wall clock: a rate that ramps linearly between 1 and the hold's factor (0 for `all`, at once),
//! integrated exactly (`Warp`). The sim is stepped to `world_time`, so no tick is skipped or crammed in: under `all` it stops on a tick
//! and resumes on it; under `slow` it runs `factor` ticks per wall tick. The games re-anchor their tick estimate on the next `hash`
//! (sk-sim client.rs), and under `slow` are told the rate (`shieldkin.sim rate`, main.rs) so they stamp their inputs right meanwhile.
//!
//! **Delivery** (docs/design/delivery.md): `pause`/`slow` and `resume` are events with an id (the vote's): a game applies each once.
//! A hold is replayed to a game that joins or reconnects while it stands (`rejoin`: the factor, ramped in from its arrival). A hold
//! that outlives `MAX_HOLD` is released (a vote always ends, within its window, tie-breaker and the dice; this is the backstop).
//!
//! ModEvents in `shieldkin.vote` (server -> games):
//!   pause  "<vote id> <all|nearby>"                    this game pauses and shows the vote until its resume
//!   slow   "<vote id> <factor> <in s> <out s> <tick>"  (`slow`) this game slows to <factor> over <in s> from the server's sim tick <tick>
//!   resume "<vote id> <seconds held>[ <tick>]"         the vote is over: carry on (`slow`: back to 1 over <out s>, from <tick>)

use std::collections::{BTreeMap, BTreeSet};

pub const NS: &str = "shieldkin.vote";
/// A hold this long is released whatever the vote is doing (a story vote's long window is 60 s, plus its tie-breaker).
pub const MAX_HOLD: f64 = 120.0;
/// The campaign setting's key (campaign.txt `vote_pause=<mode>`).
pub const SETTING: &str = "vote_pause";

/// The slow hold's numbers, in one place: the server's (`--vote-slow <factor>`, `--vote-slow-in <s>`, `--vote-slow-out <s>`), sent to
/// every game with the hold (never the client's own).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlowCfg {
    pub factor: f64,
    pub ramp_in: f64,
    pub ramp_out: f64,
}

impl Default for SlowCfg {
    fn default() -> SlowCfg {
        SlowCfg { factor: 0.1, ramp_in: 0.4, ramp_out: 0.6 }
    }
}

impl SlowCfg {
    /// Kept within sense: a factor in [0.02, 1] (0 would be `all`), ramps in [0, 5] s.
    pub fn clamped(self) -> SlowCfg {
        SlowCfg { factor: self.factor.clamp(0.02, 1.0), ramp_in: self.ramp_in.clamp(0.0, 5.0), ramp_out: self.ramp_out.clamp(0.0, 5.0) }
    }
}

/// The world's time as a warp of the wall clock: from `at_wall` (where it was `at_world`) the rate goes linearly from `r0` to `r1`
/// over `d` seconds, then stays at `r1`. Exact (the integral of a ramp), so a hold's world time is the same on every replay.
#[derive(Debug, Clone, Copy)]
struct Warp {
    at_wall: f64,
    at_world: f64,
    r0: f64,
    r1: f64,
    d: f64,
}

impl Default for Warp {
    fn default() -> Warp {
        Warp { at_wall: 0.0, at_world: 0.0, r0: 1.0, r1: 1.0, d: 0.0 }
    }
}

impl Warp {
    fn world(&self, wall: f64) -> f64 {
        let x = (wall - self.at_wall).max(0.0);
        if self.d <= 0.0 {
            self.at_world + self.r1 * x
        } else if x < self.d {
            self.at_world + self.r0 * x + (self.r1 - self.r0) * x * x / (2.0 * self.d)
        } else {
            self.at_world + (self.r0 + self.r1) * self.d / 2.0 + self.r1 * (x - self.d)
        }
    }

    fn rate(&self, wall: f64) -> f64 {
        let x = (wall - self.at_wall).max(0.0);
        if self.d <= 0.0 || x >= self.d {
            self.r1
        } else {
            self.r0 + (self.r1 - self.r0) * x / self.d
        }
    }

    /// From `wall` on, ramp from the rate now to `to` over `d` seconds.
    fn ramp(&mut self, wall: f64, to: f64, d: f64) {
        let wall = wall.max(self.at_wall);
        *self = Warp { at_wall: wall, at_world: self.world(wall), r0: self.rate(wall), r1: to, d: d.max(0.0) };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    All,
    Nearby,
    None,
    #[default]
    Slow,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim() {
            "all" => Some(Mode::All),
            "nearby" => Some(Mode::Nearby),
            "none" => Some(Mode::None),
            "slow" => Some(Mode::Slow),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::All => "all",
            Mode::Nearby => "nearby",
            Mode::None => "none",
            Mode::Slow => "slow",
        }
    }
}

/// A message for some games.
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: Vec<u16>,
    pub name: &'static str,
    pub payload: String,
}

#[derive(Debug, Clone)]
struct Hold {
    to: BTreeSet<u16>,
    since: f64,
    world: bool,
}

#[derive(Debug, Default)]
pub struct Pauser {
    pub mode: Mode,
    /// the slow hold's numbers (`slow`)
    pub slow: SlowCfg,
    /// the server's sim tick now (main.rs sets it as the sim advances): the tick a slow hold's ramp starts from, told to the games
    pub tick: u64,
    holds: BTreeMap<u32, Hold>,
    /// the world's time (a warp of the wall clock)
    warp: Warp,
    /// the world held since (while any hold of the world stands)
    world_since: Option<f64>,
    pub holds_run: u64,
    pub world_held_secs: f64,
    /// actions refused while a slow hold stood (`refuses`), and foes' blows on players dropped
    pub refused: u64,
    pub blows_dropped: u64,
}

impl Pauser {
    pub fn new(mode: Mode) -> Pauser {
        Pauser { mode, ..Default::default() }
    }

    pub fn with_slow(mode: Mode, slow: SlowCfg) -> Pauser {
        Pauser { mode, slow: slow.clamped(), ..Default::default() }
    }

    /// The hold's message to a game (`pause` / `slow`).
    fn hold_msg(&self, id: u32) -> (&'static str, String) {
        match self.mode {
            Mode::Slow => ("slow", format!("{id} {:.3} {:.2} {:.2} {}", self.slow.factor, self.slow.ramp_in, self.slow.ramp_out, self.tick)),
            m => ("pause", format!("{id} {}", m.as_str())),
        }
    }

    /// A vote opened (or a voter joined it): `voters` vote on it, `everyone` is every player in the campaign. -> the pause messages
    /// (for the games not paused for it yet). A tie-breaker round reopens the same vote: its hold goes on.
    pub fn open(&mut self, id: u32, voters: &BTreeSet<u16>, everyone: &BTreeSet<u16>, now: f64) -> Vec<Out> {
        let (to, world): (BTreeSet<u16>, bool) = match self.mode {
            Mode::None => return Vec::new(),
            Mode::Nearby => (voters.clone(), false),
            Mode::All | Mode::Slow => (voters.union(everyone).copied().collect(), true),
        };
        let fresh = !self.holds.contains_key(&id);
        let h = self.holds.entry(id).or_insert_with(|| Hold { to: BTreeSet::new(), since: now, world });
        let new: Vec<u16> = to.difference(&h.to).copied().collect();
        h.to.extend(new.iter().copied());
        if fresh {
            self.holds_run += 1;
            if world && self.world_since.is_none() {
                self.world_since = Some(now);
                let n = h.to.len();
                if self.mode == Mode::Slow {
                    self.warp.ramp(now, self.slow.factor, self.slow.ramp_in);
                    println!("pause: vote {id}: the world slows to {:.2} over {:.1} s (slow): {n} games slow, actions refused", self.slow.factor, self.slow.ramp_in);
                } else {
                    self.warp.ramp(now, 0.0, 0.0);
                    println!("pause: vote {id}: the world is held ({}): {n} games pause", self.mode.as_str());
                }
            } else {
                println!("pause: vote {id}: {} games pause ({}; the world runs)", h.to.len(), self.mode.as_str());
            }
        }
        if new.is_empty() {
            return Vec::new();
        }
        let (name, payload) = self.hold_msg(id);
        vec![Out { to: new, name, payload }]
    }

    /// The vote is over (decided, or its conversation ended first). -> the resume messages.
    pub fn close(&mut self, id: u32, now: f64) -> Vec<Out> {
        let Some(h) = self.holds.remove(&id) else { return Vec::new() };
        let held = (now - h.since).max(0.0);
        if h.world && !self.holds.values().any(|o| o.world) {
            if let Some(s) = self.world_since.take() {
                let secs = (now - s).max(0.0);
                self.world_held_secs += secs;
                if self.mode == Mode::Slow {
                    let w = self.warp.world(now) - self.warp.world(s);
                    self.warp.ramp(now, 1.0, self.slow.ramp_out);
                    println!("pause: vote {id}: the world speeds up again over {:.1} s after {secs:.1} s slowed ({w:.2} s of world time)", self.slow.ramp_out);
                } else {
                    self.warp.ramp(now, 1.0, 0.0);
                    println!("pause: vote {id}: the world goes on after {secs:.1} s held");
                }
            }
        } else {
            println!("pause: vote {id}: over after {held:.1} s");
        }
        let payload = if self.mode == Mode::Slow { format!("{id} {held:.1} {}", self.tick) } else { format!("{id} {held:.1}") };
        vec![Out { to: h.to.into_iter().collect(), name: "resume", payload }]
    }

    /// A slow hold stands: the server refuses actions that change shared state (`refuses`) and no blow lands on a player.
    pub fn refusing(&self) -> bool {
        self.mode == Mode::Slow && self.world_since.is_some()
    }

    /// The world's rate now (1 running; the factor while slowed; 0 held; between on a ramp).
    pub fn rate(&self, wall: f64) -> f64 {
        self.warp.rate(wall)
    }

    pub fn world_held(&self) -> bool {
        self.world_since.is_some()
    }

    /// The world's own time: the wall seconds warped by every hold (constant while held under `all`; at the factor under `slow`).
    pub fn world_time(&self, wall: f64) -> f64 {
        self.warp.world(wall).max(0.0)
    }

    /// The seconds the holds have taken from the world so far (wall less world time): for clocks other than the wall one (the
    /// fights' running time), which run at the world's rate by subtracting it.
    pub fn lost(&self, wall: f64) -> f64 {
        (wall - self.world_time(wall)).max(0.0)
    }

    /// A game that joined or reconnected while holds stand: the pauses that are its (every `all` hold; a `nearby` one it is in).
    pub fn rejoin(&mut self, player: u16) -> Vec<Out> {
        let mut out = Vec::new();
        let ids: Vec<u32> = self.holds.iter().filter(|(_, h)| h.world || h.to.contains(&player)).map(|(&id, _)| id).collect();
        for id in ids {
            self.holds.get_mut(&id).unwrap().to.insert(player);
            let (name, payload) = self.hold_msg(id);
            out.push(Out { to: vec![player], name, payload });
        }
        out
    }

    /// Releases a hold older than MAX_HOLD (the backstop for a vote that never ended).
    pub fn expire(&mut self, now: f64) -> Vec<Out> {
        let old: Vec<u32> = self.holds.iter().filter(|(_, h)| now - h.since >= MAX_HOLD).map(|(&id, _)| id).collect();
        let mut out = Vec::new();
        for id in old {
            println!("pause: vote {id}: released after {MAX_HOLD:.0} s (the backstop)");
            out.extend(self.close(id, now));
        }
        out
    }

    pub fn open_holds(&self) -> usize {
        self.holds.len()
    }

    pub fn summary(&self) -> String {
        format!(
            "vote pause {}: {} holds, the world held {:.1} s{}; {} actions refused, {} blows on players dropped",
            self.mode.as_str(),
            self.holds_run,
            self.world_held_secs,
            if self.world_held() { " (held now)" } else { "" },
            self.refused,
            self.blows_dropped
        )
    }
}

/// While a slow hold stands, a game's request that would change shared state is refused (not queued, never applied after): the
/// kind of action it is, for the log and the refusal, or None for what goes on (moving, looking, a goodbye, a ballot, a revive, a
/// line chosen in a conversation already open, the heartbeats and acks). The sim's own inputs are filtered in simhost.rs
/// (`Region::refuse_actions`: Activate, Swing, Attack, Cast and Shout; Move and Block go on).
pub fn refuses(ns: &str, name: &str) -> Option<&'static str> {
    Some(match (ns, name) {
        ("shieldkin.arb", "req") => "activate", // a pickup, a container, an activator, furniture, a plant, a corpse's loot
        ("shieldkin.claim", "claim") => "claim", // a one-of-a-kind thing
        ("shieldkin.dlg", "talk") => "talk",     // starting another conversation
        ("shieldkin.coop", "hit") => "hit",      // a player's blow
        ("shieldkin.coop", "kill") => "kill",    // a kill report (a blow that landed anyway)
        ("shieldkin.fight", "start" | "kill" | "spawn") => "fight",
        ("shieldkin.voice", "shout") => "shout",
        ("shieldkin.gift", "gave") => "gift",
        ("shieldkin.econ", "give") => "trade",
        _ => return None,
    })
}

/// The refusal a game is told for a refused request, where its protocol has one: (namespace, name, payload). The arbitration and
/// claims answer as for a busy thing (holder 0, why `vote`), so the game shows nothing happened; a Talk is `refused "<seq> vote"`.
pub fn refusal(ns: &str, name: &str, payload: &str) -> Option<(&'static str, &'static str, String)> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    match (ns, name, t.as_slice()) {
        ("shieldkin.arb", "req", [_pid, seq, _cls, key, ..]) => Some(("shieldkin.arb", "refuse", format!("{seq} {key} 0 vote"))),
        ("shieldkin.claim", "claim", [key, ..]) => Some(("shieldkin.claim", "refused", format!("{key} 0"))),
        ("shieldkin.dlg", "talk", [_pid, seq, ..]) => Some(("shieldkin.dlg", "refused", format!("{seq} vote"))),
        ("shieldkin.econ", "give", [_pid, req, ..]) => Some(("shieldkin.econ", "refused", format!("{req} vote"))),
        _ => None,
    }
}

/// A campaign setting from `<campaign>/campaign.txt` (`key=value` lines).
pub fn read_setting(dir: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(std::path::Path::new(dir).join("campaign.txt")).ok()?;
    text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('=')).map(|v| v.trim().to_string()))
}

/// Stores a campaign setting in `<campaign>/campaign.txt` (replacing its line, or adding one).
pub fn write_setting(dir: &str, key: &str, value: &str) -> std::io::Result<()> {
    let p = std::path::Path::new(dir).join("campaign.txt");
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let mut lines: Vec<String> = text.lines().filter(|l| !l.strip_prefix(key).is_some_and(|r| r.starts_with('='))).map(String::from).collect();
    lines.push(format!("{key}={value}"));
    let tmp = p.with_extension("txt.tmp");
    std::fs::write(&tmp, lines.join("\n") + "\n")?;
    std::fs::rename(&tmp, &p)
}

/// The campaign's vote pause: `cli` (the server's `--vote-pause`, stored with the campaign so it stays), else the stored setting,
/// else `all`.
pub fn campaign_mode(dir: &str, cli: Option<Mode>) -> Mode {
    if let Some(m) = cli {
        if !dir.is_empty() {
            if let Err(e) = write_setting(dir, SETTING, m.as_str()) {
                println!("pause: couldn't store {SETTING}={} with the campaign: {e}", m.as_str());
            }
        }
        return m;
    }
    if dir.is_empty() {
        return Mode::default();
    }
    match read_setting(dir, SETTING) {
        Some(v) => Mode::parse(&v).unwrap_or_else(|| {
            println!("pause: the campaign's {SETTING}={v} is not slow, all, nearby or none: all");
            Mode::All
        }),
        None => Mode::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(x: &[u16]) -> BTreeSet<u16> {
        x.iter().copied().collect()
    }

    #[test]
    fn all_pauses_every_game_and_holds_the_world_a_clean_tick_hold() {
        let mut p = Pauser::new(Mode::All);
        assert_eq!(p.world_time(10.0), 10.0);
        let o = p.open(7, &set(&[1, 2]), &set(&[1, 2, 3]), 10.0);
        assert_eq!(o, vec![Out { to: vec![1, 2, 3], name: "pause", payload: "7 all".into() }], "every game, the far one too");
        assert!(p.world_held());
        // no world time passes while held: the sim steps to the same tick
        assert_eq!((p.world_time(10.0), p.world_time(15.0), p.world_time(21.9)), (10.0, 10.0, 10.0));
        // the tie-breaker reopens the same vote: nobody is paused twice
        assert!(p.open(7, &set(&[1, 2]), &set(&[1, 2, 3]), 14.0).is_empty());
        let o = p.close(7, 22.0);
        assert_eq!(o, vec![Out { to: vec![1, 2, 3], name: "resume", payload: "7 12.0".into() }]);
        assert!(!p.world_held());
        // it resumes where it stopped: no time skipped, none crammed in
        assert_eq!((p.world_time(22.0), p.world_time(23.0)), (10.0, 11.0));
        assert!(p.close(7, 23.0).is_empty(), "a second close is nothing");
        // the other NPC clocks (main.rs world_now for the streamed regions, fight_now for the fights) take `lost` off: 12 s under `all`
        // too, not only under `slow` (round 14: they ran on through an `all` hold)
        assert_eq!(p.lost(23.0), 12.0);
        let n = Pauser::new(Mode::Nearby);
        assert_eq!(n.lost(30.0), 0.0, "nearby holds no world");
    }

    #[test]
    fn nearby_pauses_only_the_voters_and_the_world_runs_none_pauses_nobody() {
        let mut p = Pauser::new(Mode::Nearby);
        let o = p.open(1, &set(&[1, 2]), &set(&[1, 2, 3]), 5.0);
        assert_eq!(o[0].to, vec![1, 2]);
        assert!(!p.world_held());
        assert_eq!(p.world_time(9.0), 9.0);
        // a voter who joins mid-vote (walked up to the conversation) pauses too; the others still don't
        assert_eq!(p.open(1, &set(&[1, 2, 3]), &set(&[1, 2, 3]), 6.0)[0].to, vec![3]);
        assert_eq!(p.close(1, 8.0)[0].to, vec![1, 2, 3]);
        let mut n = Pauser::new(Mode::None);
        assert!(n.open(1, &set(&[1, 2]), &set(&[1, 2, 3]), 5.0).is_empty() && n.close(1, 6.0).is_empty() && !n.world_held());
    }

    #[test]
    fn a_game_that_reconnects_mid_hold_is_paused_again_and_a_stuck_hold_is_released() {
        let mut p = Pauser::new(Mode::All);
        p.open(3, &set(&[1, 2]), &set(&[1, 2]), 0.0);
        assert_eq!(p.rejoin(4), vec![Out { to: vec![4], name: "pause", payload: "3 all".into() }], "a joiner under `all` pauses too");
        assert!(p.expire(MAX_HOLD - 1.0).is_empty());
        let o = p.expire(MAX_HOLD);
        assert_eq!(o[0].name, "resume");
        assert_eq!(o[0].to, vec![1, 2, 4]);
        assert!(!p.world_held() && p.open_holds() == 0);
        let mut q = Pauser::new(Mode::Nearby);
        q.open(5, &set(&[1]), &set(&[1, 2]), 0.0);
        assert!(q.rejoin(2).is_empty(), "nearby: not a voter, not paused");
        assert_eq!(q.rejoin(1).len(), 1);
    }

    #[test]
    fn two_holds_at_once_hold_the_world_until_both_are_over() {
        let mut p = Pauser::new(Mode::All);
        p.open(1, &set(&[1]), &set(&[1, 2]), 0.0);
        p.open(2, &set(&[2]), &set(&[1, 2]), 4.0);
        p.close(1, 6.0);
        assert!(p.world_held(), "the second vote still holds it");
        p.close(2, 10.0);
        assert_eq!(p.world_time(12.0), 2.0, "10 s held in all");
    }

    #[test]
    fn slow_slows_every_game_and_the_world_at_the_factor_with_exact_ramps() {
        let cfg = SlowCfg { factor: 0.1, ramp_in: 0.4, ramp_out: 0.6 };
        let mut p = Pauser::with_slow(Mode::Slow, cfg);
        p.tick = 540;
        let o = p.open(9, &set(&[1]), &set(&[1, 2, 3]), 10.0);
        assert_eq!(o, vec![Out { to: vec![1, 2, 3], name: "slow", payload: "9 0.100 0.40 0.60 540".into() }], "every game, the factor and the ramps");
        assert!(p.world_held() && p.refusing());
        // the ramp in: 1 -> 0.1 over 0.4 s is 0.4 * 0.55 = 0.22 s of world time; then 0.1 s per second
        assert!((p.world_time(10.4) - 10.22).abs() < 1e-9);
        assert!((p.rate(10.2) - 0.55).abs() < 1e-9 && (p.rate(12.0) - 0.1).abs() < 1e-9);
        assert!((p.world_time(20.4) - 11.22).abs() < 1e-9, "{}", p.world_time(20.4));
        // the same at every query (a pure function of the wall time): nothing depends on how often the sim asks
        assert_eq!(p.world_time(15.0), p.world_time(15.0));
        p.tick = 600;
        let o = p.close(9, 20.4);
        assert_eq!(o, vec![Out { to: vec![1, 2, 3], name: "resume", payload: "9 10.4 600".into() }]);
        assert!(!p.refusing() && !p.world_held());
        // the ramp out: 0.1 -> 1 over 0.6 s is 0.6 * 0.55 = 0.33 s; then the wall's rate again
        assert!((p.world_time(21.0) - 11.55).abs() < 1e-9);
        assert!((p.world_time(25.0) - 15.55).abs() < 1e-9);
        assert!((p.lost(25.0) - 9.45).abs() < 1e-9, "the fights' clock loses what the world lost");
        // monotonic everywhere (no tick ever runs backwards)
        let mut last = 0.0;
        for k in 0..3000 {
            let w = p.world_time(k as f64 * 0.01);
            assert!(w >= last);
            last = w;
        }
    }

    #[test]
    fn a_vote_closed_inside_the_ramp_in_ramps_out_from_where_it_was() {
        let mut p = Pauser::with_slow(Mode::Slow, SlowCfg::default());
        p.open(1, &set(&[1]), &set(&[1, 2]), 0.0);
        p.close(1, 0.2); // (rate 0.55 then)
        assert!((p.rate(0.2) - 0.55).abs() < 1e-9 && (p.rate(0.5) - (0.55 + 0.45 * 0.5)).abs() < 1e-9 && p.rate(0.8) == 1.0);
        // a new vote while the world speeds up again slows it from the rate it has reached
        p.open(2, &set(&[1]), &set(&[1, 2]), 0.5);
        assert!((p.rate(0.5) - 0.775).abs() < 1e-9 && (p.rate(0.9) - 0.1).abs() < 1e-9);
    }

    #[test]
    fn a_slow_hold_is_replayed_to_a_joiner_and_the_backstop_releases_it() {
        let mut p = Pauser::with_slow(Mode::Slow, SlowCfg::default());
        p.tick = 7;
        p.open(4, &set(&[1, 2]), &set(&[1, 2]), 0.0);
        p.tick = 30;
        let o = p.rejoin(3);
        assert_eq!(o, vec![Out { to: vec![3], name: "slow", payload: "4 0.100 0.40 0.60 30".into() }], "the factor, from the tick it joined on");
        assert!(p.expire(MAX_HOLD - 0.5).is_empty() && p.refusing());
        let o = p.expire(MAX_HOLD);
        assert_eq!((o[0].name, o[0].to.clone()), ("resume", vec![1, 2, 3]));
        assert!(!p.refusing() && !p.world_held() && p.open_holds() == 0, "a hold can never stick");
    }

    #[test]
    fn the_slow_numbers_are_clamped_and_the_old_modes_never_refuse() {
        let c = SlowCfg { factor: 0.0, ramp_in: -1.0, ramp_out: 99.0 }.clamped();
        assert_eq!((c.factor, c.ramp_in, c.ramp_out), (0.02, 0.0, 5.0));
        for m in [Mode::All, Mode::Nearby, Mode::None] {
            let mut p = Pauser::new(m);
            p.open(1, &set(&[1]), &set(&[1, 2]), 0.0);
            assert!(!p.refusing(), "{m:?}: unchanged, nothing refused");
        }
        assert_eq!(Mode::parse("slow"), Some(Mode::Slow));
    }

    #[test]
    fn the_refused_actions_and_their_answers() {
        for (ns, name) in [("shieldkin.arb", "req"), ("shieldkin.claim", "claim"), ("shieldkin.dlg", "talk"), ("shieldkin.coop", "hit"), ("shieldkin.coop", "kill"), ("shieldkin.fight", "start"), ("shieldkin.voice", "shout"), ("shieldkin.gift", "gave"), ("shieldkin.econ", "give")] {
            assert!(refuses(ns, name).is_some(), "{ns} {name}");
        }
        // what goes on: a goodbye, a line in the open conversation, a heartbeat, a lease let go, a revive, a fight's end, the econ's acks
        for (ns, name) in [("shieldkin.dlg", "bye"), ("shieldkin.dlg", "choose"), ("shieldkin.coop", "hello"), ("shieldkin.arb", "rel"), ("shieldkin.arb", "done"), ("shieldkin.coop", "hold"), ("shieldkin.fight", "stop"), ("shieldkin.econ", "tick"), ("shieldkin.econ", "ack"), ("shieldkin.claim", "release")] {
            assert!(refuses(ns, name).is_none(), "{ns} {name}");
        }
        assert_eq!(refusal("shieldkin.arb", "req", "abcd 12 cont cont:0001ABCD"), Some(("shieldkin.arb", "refuse", "12 cont:0001ABCD 0 vote".into())));
        assert_eq!(refusal("shieldkin.dlg", "talk", "abcd 5 00013486 pkg=0"), Some(("shieldkin.dlg", "refused", "5 vote".into())));
        assert_eq!(refusal("shieldkin.claim", "claim", "item:00012345"), Some(("shieldkin.claim", "refused", "item:00012345 0".into())));
        assert_eq!(refusal("shieldkin.coop", "hit", "x"), None);
    }

    #[test]
    fn the_setting_is_stored_with_the_campaign_and_defaults_to_slow() {
        let dir = std::env::temp_dir().join(format!("sk-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("campaign.txt"), "name=camp\ncreated=1\n").unwrap();
        let d = dir.to_str().unwrap();
        assert_eq!(campaign_mode(d, None), Mode::Slow, "the default");
        assert_eq!(campaign_mode(d, Some(Mode::Nearby)), Mode::Nearby);
        assert_eq!(campaign_mode(d, None), Mode::Nearby, "kept with the campaign");
        assert_eq!(campaign_mode(d, Some(Mode::None)), Mode::None);
        let text = std::fs::read_to_string(dir.join("campaign.txt")).unwrap();
        assert!(text.starts_with("name=camp\ncreated=1\n") && text.matches("vote_pause=").count() == 1, "{text}");
        assert_eq!(Mode::parse("bogus"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
