//! Co-op combat and world rules (docs/design/coop-combat.md): downed / revive / respawn, kill credit and shared XP, give
//! and trade between players, and enemy scaling by party size. The server holds the rule; the games carry out the effect.
//!
//! - **Downed.** A player at 0 HP is in bleedout (the game keeps them essential), not dead: their game tells the server
//!   (`down`), the server tells everyone. A mate who holds activate on them sends `hold` twice a second; the server counts
//!   the holds of an unbroken hold, each one after the first `HOLD_STEP` of holding (a gap over `HOLD_GAP` starts it again,
//!   two mates holding at once don't go faster, and it never runs ahead of the time since the hold began) and, at `revive`
//!   seconds, raises them (`up`). Every time here is the server's running time (runclock.rs): a stalled server pass
//!   delivers the holds that queued meanwhile together, which neither breaks the hold nor loses them. A bleedout that runs out (`bleed` seconds) with a mate still standing, or the
//!   whole party down for `respawn` seconds, ends in a **respawn** (`respawn`): as `[Party] RespawnAt` says, `mate` (the default
//!   since mq-run round 110): beside a standing party member at a spot the server checks on its navmesh (respawnspot.rs), the party's
//!   last load door when the whole party is down or no spot checks out; `door`: the door; `leader`: beside the world host.
//! - **Kill credit.** A kill by any player (`kill`) is credited once per victim (the first report wins, a second game's
//!   report of the same victim within `KILL_WINDOW` is dropped) and told to everyone (`killed`): every game then makes sure
//!   the victim is dead there with a player as the killer, so quest objectives and kill counts advance for the whole party.
//!   The other players are paid `xp` x the killer's skill advance as skill experience.
//! - **Give and trade** are not here: they are a client of the economy service (econ.rs, realm/economy.rs escrow).
//! - **Scaling.** `scale_for`: health x (1 + hp x (n-1)), damage x (1 + dmg x (n-1)), both capped at `max`.
//!   `gold_for`: with n > 1 each player keeps `gold` (default 0.75) of the money they earn, so the party earns about n x 0.75 x solo.
//!
//! ModEvents in `shieldkin.coop`, answered here and never relayed. Game -> server:
//!   hello "<pid>"                                  heartbeat; the player's stable id (kill credit is kept by it)
//!   cfg "revive=3 bleed=45 ..."                    the world host's [Party] settings (only with SK_PARTY_SETTINGS_SERVER=0)
//!   down "<x> <y> <z>" | up ""                     the sender is at 0 HP / on their feet again
//!   hold "<target id>"                             the sender holds activate on a downed mate
//!   kill "<victim> <base> <level> <quest 0|1> <skill|-> <xp>"
//! Server -> game: down "<id> <bleed s>" (all), reviving "<target> <by> <0..1>" (the two), up "<id> <by> <hp>" (all),
//!   respawn "<door|player|here> <arrival door|id> <door used|0> <hp>" | "spot <mate> <space> <x> <y> <z> <anchor door|0> <hp>" (the one),
//!   spot "<id> <mate> <space> <x> <y> <z> <how>" (all: where the server stood that player up; every game logs the same), killed "<victim> <by> <base> <level> <quest> <skill> <share>" (all),
//!   scale "<n> <hp> <dmg>" and gold "<n> <gold>" (all). <gold> is the party gold scale: the share of its money income a player keeps
//!   (1.0 alone, `gold` in cfg, default 0.75, with two or more; the client applies it only under PersonalLoot).

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.coop";
/// A hold with a longer gap than this since the last one starts again (the server's running time: a stall of the server is no gap).
pub const HOLD_GAP: f64 = 1.0;
/// What one hold after the first adds: the games send a hold twice a second (client Coop.cpp `g_nextHold`, netbot `--hold`). The
/// holds are counted, not timed by when they were read, so holds a stalled pass read together still count; the time since the hold
/// began caps the sum (plus half a step for jitter), so sending holds faster raises nobody sooner.
pub const HOLD_STEP: f64 = 0.5;
/// The same victim reported again within this many seconds is the same kill.
pub const KILL_WINDOW: f64 = 600.0;
/// (r971) How lately a player must have hurt a foe to share in its death: the client's kAssistWindow.
pub const HURT_WINDOW: f64 = 20.0;
const MAX_XP: f64 = 500.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub downed: bool,
    pub revive_secs: f64,
    pub bleed_secs: f64,
    pub respawn_secs: f64,
    pub revive_hp: f64,
    pub respawn_at: RespawnAt, // [Party] RespawnAt (cfg `at`)
    pub hp_per: f64,        // enemy health added per extra player (fraction of its own)
    pub dmg_per: f64,
    pub scale_max: f64,
    pub xp_share: f64,
    pub gold_scale: f64,    // the share of its money income each player keeps with two or more in the party (cfg key `gold`)
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            downed: true,
            revive_secs: 3.0,
            bleed_secs: 45.0,
            respawn_secs: 4.0,
            revive_hp: 0.4,
            respawn_at: RespawnAt::Mate,
            hp_per: 0.6,
            dmg_per: 0.1,
            scale_max: 4.0,
            xp_share: 0.5,
            gold_scale: 0.75,
        }
    }
}

/// The campaign setting's key (campaign.txt `party=revive=3 bleed=45 ...`).
pub const SETTING: &str = "party";

/// (r966) Whether the server owns the party's settings (hardening-exit 3.3): no game's [Party] ini decides for the others.
pub fn settings_server_on() -> bool {
    std::env::var("SK_PARTY_SETTINGS_SERVER").map_or(true, |v| v != "0") // (r966, 12-22) `0`: the world host's `cfg` is the party's, as before
}

/// The campaign's party settings: the defaults, the campaign's stored `party=` line, then `cli` (the server's `--party-settings`, stored
/// with the campaign so that it stays).
pub fn campaign_settings(dir: &str, cli: Option<&str>) -> Settings {
    let mut s = Settings::default();
    if let Some(v) = (!dir.is_empty()).then(|| crate::pause::read_setting(dir, SETTING)).flatten() {
        s.apply(&v);
    }
    if let Some(v) = cli {
        s.apply(v);
        if !dir.is_empty() {
            if let Err(e) = crate::pause::write_setting(dir, SETTING, &s.text()) {
                println!("coop: couldn't store {SETTING}= with the campaign: {e}");
            }
        }
    }
    s
}

impl Settings {
    /// As `apply` reads them, every key (`shieldkin.coop settings`: what each game is told).
    pub fn text(&self) -> String {
        let at = match self.respawn_at {
            RespawnAt::Mate => "mate",
            RespawnAt::Door => "door",
            RespawnAt::Leader => "leader",
        };
        format!("downed={} revive={} bleed={} respawn={} revhp={} at={at} hp={} dmg={} max={} xp={} gold={}", self.downed as u8, self.revive_secs, self.bleed_secs, self.respawn_secs,
            self.revive_hp, self.hp_per, self.dmg_per, self.scale_max, self.xp_share, self.gold_scale)
    }

    /// Applies "key=value ..." (unknown keys and unparsable values are skipped), every value clamped to something sane.
    pub fn apply(&mut self, text: &str) {
        for kv in text.split_whitespace() {
            let Some((k, v)) = kv.split_once('=') else { continue };
            let f = v.parse::<f64>().ok().filter(|f| f.is_finite());
            match (k, f) {
                ("downed", Some(f)) => self.downed = f != 0.0,
                ("revive", Some(f)) => self.revive_secs = f.clamp(0.5, 30.0),
                ("bleed", Some(f)) => self.bleed_secs = f.clamp(5.0, 600.0),
                ("respawn", Some(f)) => self.respawn_secs = f.clamp(0.0, 60.0),
                ("revhp", Some(f)) => self.revive_hp = f.clamp(0.05, 1.0),
                ("hp", Some(f)) => self.hp_per = f.clamp(0.0, 3.0),
                ("dmg", Some(f)) => self.dmg_per = f.clamp(0.0, 3.0),
                ("max", Some(f)) => self.scale_max = f.clamp(1.0, 10.0),
                ("xp", Some(f)) => self.xp_share = f.clamp(0.0, 1.0),
                ("gold", Some(f)) => self.gold_scale = f.clamp(0.0, 1.0),
                ("at", None) => {
                    self.respawn_at = match v {
                        "leader" => RespawnAt::Leader,
                        "door" => RespawnAt::Door,
                        _ => RespawnAt::Mate,
                    }
                }
                _ => {}
            }
        }
    }
}

/// `[Party] RespawnAt`: where a bleedout that ran out (a mate standing) puts the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RespawnAt {
    /// beside a standing mate, at a spot the server checked (respawnspot.rs); no spot: the door, then the leader
    Mate,
    /// the party's last load door, else the leader
    Door,
    /// beside the world host, else the door
    Leader,
}

/// The server's choice of a spot beside a standing mate for a player whose bleedout ran out: (who, the standing mates, spots given
/// already this pass) -> the spot and the load door to MoveTo by when it is in another space (main.rs: respawnspot::pick on its data).
pub type Placer<'a> = dyn FnMut(u16, &[u16], &[(u32, [f32; 3])]) -> Option<(crate::respawnspot::Spot, u32)> + 'a;

/// Enemy scaling for a party of `n`: (health multiplier, damage multiplier). One player is never scaled.
pub fn scale_for(n: usize, s: &Settings) -> (f64, f64) {
    let extra = n.saturating_sub(1) as f64;
    ((1.0 + s.hp_per * extra).min(s.scale_max), (1.0 + s.dmg_per * extra).min(s.scale_max))
}

/// The share of its money income a player keeps in a party of `n`: 1.0 alone, `gold_scale` with two or more.
pub fn gold_for(n: usize, s: &Settings) -> f64 {
    if n <= 1 {
        1.0
    } else {
        s.gold_scale
    }
}

/// Who gets a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum To {
    All,
    One(u16),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: To,
    pub name: &'static str,
    pub payload: String,
}

fn out(to: To, name: &'static str, payload: String) -> Out {
    Out { to, name, payload }
}

/// A ModEvent from the server (sender 0, to everyone; the game picks out its own by the id in the payload where it is
/// addressed): the same framing as errands::encode.
pub fn encode(name: &str, payload: &str) -> Vec<u8> {
    encode_ns(NS, name, payload)
}

/// ... in any namespace (the economy's, econ.rs).
pub fn encode_ns(ns: &str, name: &str, payload: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(20u16.to_le_bytes());
    v.extend(0u16.to_le_bytes());
    v.extend(0xFFFFu16.to_le_bytes());
    for s in [ns, name, payload] {
        v.extend((s.len() as u16).to_le_bytes());
        v.extend(s.as_bytes());
    }
    v
}

/// What the rules need to know of the party (the server fills it in from its players and the shared world).
#[derive(Debug, Clone, Default)]
pub struct Party {
    pub joined: Vec<u16>,
    pub host: u16,            // the leader: the world host
    pub arrival: Option<(u32, u32)>, // the party's last load door trip: the door used, the door it arrived by
    /// (mq-run round 123) the joined players now in another space than `arrival`'s door: the party left by the story (Odahviing's
    /// flight to Skuldafn, a MoveTo), not by a door, so that door is no respawn for them (it is a world away, with no way back)
    pub door_elsewhere: Vec<u16>,
}

#[derive(Debug, Clone)]
struct Down {
    since: f64,
    last_hold: Option<f64>,
    progress: f64,
    hold_from: f64,             // when this unbroken hold began
    steps: BTreeMap<u16, u32>, // holds after each holder's first, this unbroken hold (two mates: the most, not the sum)
}

#[derive(Default)]
pub struct Coop {
    pub settings: Settings,
    pids: BTreeMap<u16, String>,
    downed: BTreeMap<u16, Down>,
    wipe_at: Option<f64>,
    kills: BTreeMap<u32, f64>,           // victim -> when credited
    pub kills_by: BTreeMap<String, u64>, // pid (or "#id") -> kills credited
    pub party_kills: u64,
    pub quest_kills: u64,
    reporters: BTreeMap<u32, Vec<u16>>,   // victim -> the games that reported it this window (the first got the kill, the rest assists)
    pub assists_by: BTreeMap<String, u64>, // pid (or "#id") -> assists: a second player's report of a kill they too had a hand in
    pub assists: u64,
    hurt: BTreeMap<u32, BTreeMap<u16, (f64, &'static str, f64)>>, // (r971) victim -> who hurt it: when, the skill, its experience
    scale_sent: Option<(usize, u64, u64, u64)>,
    path: Option<PathBuf>,
    pub revives: u64,
    pub respawns: u64,
    pub downs: u64,
    pub dropped: u64,
    /// (mq-run round 104) when the server last raised each player (a revive, a respawn): a `down` that crossed that `up` on the wire
    /// (the game's 5 s resend, sent before the `up` reached it) is no new down (DOWN_CROSS)
    raised_at: BTreeMap<u16, f64>,
    /// (r966, SK_PARTY_SETTINGS_SERVER) the settings are the server's own (`campaign_settings`), told to every game; no game's `cfg` is heard
    pub server_settings: bool,
    /// `--no-down-cross-guard`: a crossing `down` downs the player again, as before
    pub no_down_cross_guard: bool,
    /// `--no-respawn-mate`: `RespawnAt=mate` acts as `door` (the default before mq-run round 110)
    pub no_respawn_mate: bool,
    /// respawns beside a mate (respawnspot.rs), and those that fell back to the door or the leader for want of a spot
    pub respawns_beside: u64,
    pub respawns_no_spot: u64,
    /// spots given lately (when, space, where): a second bleedout ending a tick later is kept SPACING from them (the first player's
    /// pose has not moved there yet); RECENT_SPOT seconds
    recent_spots: Vec<(f64, u32, [f32; 3])>,
    /// crossing downs dropped
    pub crossed: u64,
}

/// (mq-run round 104) A `down` that reaches the server within this long of the server's own `up` for that player is the game's resend
/// that crossed the `up` (mqrun-05-mq105, 1795945819981: Freya's 5 s resend at 10:50:42.6, the server's bleedout respawn 0.1 s later; the
/// server downed her again and a second 45 s bleedout respawned her a second time, on her feet at full health, 65 s after). A new down
/// needs the `up` to reach the game first (half a round trip), the game to fall to 0 again, and its `down` to come back: never this
/// soon. A real one dropped here is counted 5 s later (the game resends while down).
pub const DOWN_CROSS: f64 = 1.0;
/// (round 110) how long a given respawn spot stays taken for the next bleedouts (until the risen player's pose is there).
pub const RECENT_SPOT: f64 = 5.0;

fn valid_pid(p: &str) -> bool {
    (8..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_hexdigit())
}

fn hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok().filter(|&v| v != 0)
}

fn fmt_f(v: f64) -> String {
    format!("{v:.3}")
}

impl Coop {
    /// Restores the kill counts from the campaign's coop ledger (one line per step).
    pub fn open(path: Option<PathBuf>) -> Coop {
        let mut c = Coop { path, ..Default::default() };
        let text = c.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            match t.first().copied() {
                Some("kill") if t.len() == 5 => {
                    if let Some(v) = hex(t[1]) {
                        c.kills.insert(v, 0.0);
                    }
                    *c.kills_by.entry(t[2].to_string()).or_default() += 1;
                    c.party_kills += 1;
                    if t[4] == "1" {
                        c.quest_kills += 1;
                    }
                }
                _ => {}
            }
        }
        c
    }

    fn ledger(&self, line: String) {
        let Some(p) = self.path.as_ref() else { return };
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{line}");
        }
    }

    /// The stable player id a game announced in its `hello` (grudges.rs keys a player's tactics by it).
    pub fn pid_of(&self, id: u16) -> Option<&str> {
        self.pids.get(&id).map(String::as_str)
    }

    pub fn is_down(&self, id: u16) -> bool {
        self.downed.contains_key(&id)
    }

    pub fn downed_ids(&self) -> Vec<u16> {
        self.downed.keys().copied().collect()
    }

    fn who(&self, id: u16) -> String {
        self.pids.get(&id).cloned().unwrap_or_else(|| format!("#{id}"))
    }

    /// Where a respawn takes player `who`: the party's last load door or its leader, by the setting, falling back to the
    /// other, then to standing up where they are.
    fn respawn_target(&self, who: u16, party: &Party) -> (&'static str, u32, u32) {
        let leader = if party.host != 0 && party.host != who && party.joined.contains(&party.host) { Some(party.host) } else { None };
        // (round 123) a door in another space than the one rising: the party came here by the story, not by it: no respawn there
        let arrival = party.arrival.filter(|_| !party.door_elsewhere.contains(&who));
        if self.settings.respawn_at != RespawnAt::Leader {
            if let Some((d, a)) = arrival {
                return ("door", a, d);
            }
        }
        if let Some(l) = leader {
            return ("player", l as u32, 0);
        }
        if let Some((d, a)) = arrival {
            return ("door", a, d);
        }
        ("here", 0, 0)
    }

    /// `rising`: None when the whole party is down (the door's rule), else the players whose bleedouts ran out this pass (none of
    /// them stands to be got up beside). `taken`: spots given this pass (two downed at once: two spots).
    fn respawn(&mut self, id: u16, party: &Party, now: f64, o: &mut Vec<Out>, rising: Option<&[u16]>, place: &mut Placer, taken: &mut Vec<(u32, [f32; 3])>) {
        self.downed.remove(&id);
        self.raised_at.insert(id, now);
        self.respawns += 1;
        let hp = fmt_f(self.settings.revive_hp);
        if let Some(rising) = rising.filter(|_| self.settings.respawn_at == RespawnAt::Mate && !self.no_respawn_mate) {
            let standing: Vec<u16> = party.joined.iter().copied().filter(|&j| j != id && !self.downed.contains_key(&j) && !rising.contains(&j)).collect();
            if !standing.is_empty() {
                if let Some((s, anchor)) = place(id, &standing, taken) {
                    taken.push((s.space, s.pos));
                    self.recent_spots.push((now, s.space, s.pos));
                    self.respawns_beside += 1;
                    let at = format!("{} {:08X} {:.1} {:.1} {:.1}", s.mate, s.space, s.pos[0], s.pos[1], s.pos[2]);
                    o.push(out(To::One(id), "respawn", format!("spot {at} {anchor:08X} {hp}")));
                    o.push(out(To::All, "spot", format!("{id} {at} {}", s.how)));
                    o.push(out(To::All, "up", format!("{id} 0 {hp}")));
                    return;
                }
                self.respawns_no_spot += 1;
            }
        }
        let (kind, a, b) = self.respawn_target(id, party);
        let at = if kind == "door" { format!("{a:08X} {b:08X}") } else { format!("{a} {b}") };
        o.push(out(To::One(id), "respawn", format!("{kind} {at} {hp}")));
        o.push(out(To::All, "up", format!("{id} 0 {hp}")));
    }

    /// A game's event. `now` is the server's clock in seconds.
    pub fn on_event(&mut self, sender: u16, name: &str, payload: &str, now: f64, party: &Party) -> Vec<Out> {
        let mut o = Vec::new();
        if !party.joined.contains(&sender) {
            self.dropped += 1;
            return o;
        }
        let t: Vec<&str> = payload.split_whitespace().collect();
        match name {
            "hello" => {
                if let Some(pid) = t.first().filter(|p| valid_pid(p)) {
                    let first = self.pids.insert(sender, pid.to_string()).is_none();
                    if first {
                        if self.server_settings {
                            o.push(out(To::One(sender), "settings", self.settings.text()));
                        }
                        let (hp, dmg) = scale_for(party.joined.len(), &self.settings);
                        let gold = gold_for(party.joined.len(), &self.settings);
                        o.push(out(To::One(sender), "scale", format!("{} {} {}", party.joined.len(), fmt_f(hp), fmt_f(dmg))));
                        o.push(out(To::One(sender), "gold", format!("{} {}", party.joined.len(), fmt_f(gold))));
                    }
                    self.roster(party, &mut o);
                    for (&d, _) in self.downed.iter() {
                        o.push(out(To::One(sender), "down", format!("{d} {}", self.settings.bleed_secs)));
                    }
                }
            }
            // (r966) the party's settings are the server's (its flag or its campaign's): a game's own ini is not heard, the host's neither
            "cfg" if self.server_settings => {}
            "cfg" if sender == party.host => {
                let before = self.settings.clone();
                self.settings.apply(payload);
                if self.settings != before {
                    self.roster(party, &mut o);
                }
            }
            "down" => {
                if !self.settings.downed {
                    o.push(out(To::One(sender), "up", format!("{sender} 0 {}", fmt_f(self.settings.revive_hp))));
                } else if !self.no_down_cross_guard && self.raised_at.get(&sender).is_some_and(|&at| now >= at && now - at < DOWN_CROSS) {
                    // (round 104) the game's resend that crossed the server's `up`: dropped; the game resends a real one within 5 s
                    self.crossed += 1;
                    println!("coop: #{sender}'s down {:.2} s after the server raised it: the resend that crossed the up, not a new down", now - self.raised_at[&sender]);
                } else if !self.downed.contains_key(&sender) {
                    self.downed.insert(sender, Down { since: now, last_hold: None, progress: 0.0, hold_from: now, steps: BTreeMap::new() });
                    self.downs += 1;
                    o.push(out(To::All, "down", format!("{sender} {}", self.settings.bleed_secs)));
                    self.check_wipe(now, party);
                }
            }
            "up" => {
                if self.downed.remove(&sender).is_some() {
                    o.push(out(To::All, "up", format!("{sender} 0 {}", fmt_f(self.settings.revive_hp))));
                }
                self.check_wipe(now, party);
            }
            "hold" => {
                let Some(target) = t.first().and_then(|s| s.parse::<u16>().ok()) else { return o };
                if target == sender || self.downed.contains_key(&sender) || !party.joined.contains(&target) {
                    return o;
                }
                let need = self.settings.revive_secs;
                let Some(d) = self.downed.get_mut(&target) else { return o };
                if !d.last_hold.is_some_and(|l| now - l <= HOLD_GAP) {
                    d.steps.clear(); // the first hold, or one after a gap: it starts again
                    d.hold_from = now;
                } else if let Some(n) = d.steps.get_mut(&sender) {
                    *n += 1;
                }
                d.steps.entry(sender).or_insert(0);
                d.last_hold = Some(now);
                let most = d.steps.values().copied().max().unwrap_or(0);
                d.progress = (most as f64 * HOLD_STEP).min(now - d.hold_from + HOLD_STEP / 2.0).max(0.0);
                if d.progress >= need {
                    self.downed.remove(&target);
                    self.raised_at.insert(target, now);
                    self.revives += 1;
                    o.push(out(To::All, "up", format!("{target} {sender} {}", fmt_f(self.settings.revive_hp))));
                    self.check_wipe(now, party);
                } else {
                    let p = fmt_f((d.progress / need).clamp(0.0, 1.0));
                    o.push(out(To::One(target), "reviving", format!("{target} {sender} {p}")));
                    o.push(out(To::One(sender), "reviving", format!("{target} {sender} {p}")));
                }
            }
            "kill" => self.on_kill(sender, &t, now, &mut o),
            _ => {}
        }
        o
    }

    /// (r971) Player `player`'s blow took health off `victim` by the server's own number: `skill` and `xp`, what that blow teaches
    /// (the server's record of the weapon or spell), for the kill's share.
    pub fn hurt(&mut self, player: u16, victim: u32, skill: &'static str, xp: f64, now: f64) {
        self.hurt.retain(|_, m| m.values().any(|h| now - h.0 < HURT_WINDOW));
        self.hurt.entry(victim).or_default().insert(player, (now, skill, xp));
    }

    /// (r971, SK_SERVER_ASSISTS) The server's own death of `victim`, `killer`'s: the kill once, with the experience share of the blow that
    /// killed (was: the skill gain the killer's game measured), then an assist for each other player who hurt it within
    /// HURT_WINDOW (was: a second game's report of the same death). Both go through `on_kill`, the one ledger.
    pub fn server_kill(&mut self, killer: u16, victim: u32, base: u32, level: u32, now: f64, party: &Party) -> Vec<Out> {
        // (r971, 12-23) default on; `0`: a server's death credits no assist and shares no experience (r967).
        let on = std::env::var("SK_SERVER_ASSISTS").map_or(true, |v| v != "0");
        let by = self.hurt.remove(&victim).filter(|_| on).unwrap_or_default();
        let (skill, xp) = by.get(&killer).map_or(("-", 0.0), |h| (h.1, h.2));
        let line = |skill: &str, xp: f64| format!("{victim:08X} {base:08X} {level} 0 {skill} {xp:.1}");
        let mut o = self.on_event(killer, "kill", &line(skill, xp), now, party);
        for (&p, h) in by.iter().filter(|(&p, h)| p != killer && now - h.0 < HURT_WINDOW) {
            o.extend(self.on_event(p, "kill", &line(h.1, 0.0), now, party));
            println!("coop: #{p} assisted #{killer} on {victim:08X} (the server's own damage record)");
        }
        o
    }

    fn on_kill(&mut self, sender: u16, t: &[&str], now: f64, o: &mut Vec<Out>) {
        if t.len() < 6 {
            return;
        }
        let (Some(victim), base) = (hex(t[0]), hex(t[1]).unwrap_or(0)) else { return };
        let level = t[2].parse::<u32>().unwrap_or(0).min(1000);
        let quest = t[3] == "1";
        let skill: String = t[4].chars().filter(|c| c.is_ascii_alphabetic()).take(24).collect();
        let xp = t[5].parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0).clamp(0.0, MAX_XP);
        self.kills.retain(|_, &mut at| now - at < KILL_WINDOW);
        let kills = &self.kills;
        self.reporters.retain(|v, _| kills.contains_key(v));
        if self.kills.contains_key(&victim) {
            // The same kill again: exactly-once, no second kill and no second XP share. A game that did not report it first
            // reports it because its player damaged the foe lately (the client reports a death it had a hand in, even when an
            // NPC or the world dealt the last blow), so that player is credited an assist, once.
            let seen = self.reporters.entry(victim).or_default();
            if seen.contains(&sender) {
                self.dropped += 1;
            } else {
                seen.push(sender);
                let who = self.who(sender);
                *self.assists_by.entry(who).or_default() += 1;
                self.assists += 1;
            }
            return;
        }
        self.kills.insert(victim, now);
        self.reporters.insert(victim, vec![sender]);
        let who = self.who(sender);
        *self.kills_by.entry(who.clone()).or_default() += 1;
        self.party_kills += 1;
        if quest {
            self.quest_kills += 1;
        }
        self.ledger(format!("kill {victim:08X} {who} {base:08X} {}", quest as u8));
        let share = (xp * self.settings.xp_share).floor();
        o.push(out(
            To::All,
            "killed",
            format!("{victim:08X} {sender} {base:08X} {level} {} {} {share:.0}", quest as u8, if skill.is_empty() { "-".into() } else { skill }),
        ));
    }

    fn roster(&mut self, party: &Party, o: &mut Vec<Out>) {
        let n = party.joined.len();
        let (hp, dmg) = scale_for(n, &self.settings);
        let gold = gold_for(n, &self.settings);
        let key = (n, (hp * 1000.0).round() as u64, (dmg * 1000.0).round() as u64, (gold * 1000.0).round() as u64);
        if self.scale_sent != Some(key) {
            self.scale_sent = Some(key);
            o.push(out(To::All, "scale", format!("{n} {} {}", fmt_f(hp), fmt_f(dmg))));
            o.push(out(To::All, "gold", format!("{n} {}", fmt_f(gold)))); // (its own event: an older game's parser wants exactly three words in `scale`)
        }
    }

    fn check_wipe(&mut self, now: f64, party: &Party) {
        let all_down = !party.joined.is_empty() && party.joined.iter().all(|id| self.downed.contains_key(id));
        match (all_down, self.wipe_at) {
            (true, None) => self.wipe_at = Some(now + self.settings.respawn_secs),
            (false, Some(_)) => self.wipe_at = None,
            _ => {}
        }
    }

    /// A player left (or dropped): nobody revives or respawns them any more; the party may be wholly down now.
    pub fn on_leave(&mut self, id: u16, now: f64, party: &Party) {
        self.downed.remove(&id);
        self.pids.remove(&id);
        self.check_wipe(now, party);
    }

    /// Every ~100 ms: bleedouts that ran out, a wiped party, a changed party size. No placer: a respawn beside a mate has no spot
    /// (the door, then the leader).
    pub fn tick(&mut self, now: f64, party: &Party) -> Vec<Out> {
        self.tick_with(now, party, &mut |_, _, _| None)
    }

    /// `tick` with the server's spot placer (main.rs).
    pub fn tick_with(&mut self, now: f64, party: &Party, place: &mut Placer) -> Vec<Out> {
        let mut o = Vec::new();
        self.recent_spots.retain(|r| now - r.0 < RECENT_SPOT);
        let mut taken: Vec<(u32, [f32; 3])> = self.recent_spots.iter().map(|r| (r.1, r.2)).collect();
        self.check_wipe(now, party);
        if self.wipe_at.is_some_and(|w| now >= w) {
            // the whole party is down: everyone respawns (at the door, or the leader; the leader in place)
            self.wipe_at = None;
            let ids: Vec<u16> = self.downed.keys().copied().collect();
            for id in ids {
                self.respawn(id, party, now, &mut o, None, place, &mut taken);
            }
        } else {
            // (round 110) a player away (dropped, inside the grace period) is not stood up while gone: the respawn to its game would be
            // lost (it is sent to the game, and there is none) and it would come back down; its bleedout ends when it is back
            let lapsed: Vec<u16> = self
                .downed
                .iter()
                .filter(|(id, d)| now - d.since >= self.settings.bleed_secs && party.joined.contains(id))
                .map(|(&id, _)| id)
                .collect();
            for &id in &lapsed {
                self.respawn(id, party, now, &mut o, Some(&lapsed), place, &mut taken);
            }
            if !o.is_empty() {
                self.check_wipe(now, party);
            }
        }
        if !party.joined.is_empty() {
            self.roster(party, &mut o);
        }
        o
    }
}

/// (mq-run round 192) how far from its arrival a player may stand in the same space for the party's last door to still be their
/// respawn: one exterior's loaded area (5 cells of 4096). Leg 09: the party left Riverwood by a fast trip (no door), so its last door
/// was still the Sleeping Giant's porch; every wipe at Karthspire sent players 162,000 units back to Riverwood (6 door respawns, the
/// host back there for 3 minutes, Bjorn for the leg's last 7). SK_RESPAWN_DOOR_FAR=0: off (round 123's space test alone).
pub fn respawn_door_far() -> f32 {
    std::env::var("SK_RESPAWN_DOOR_FAR").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(20480.0)
}

/// (mq-run round 123 + 192) the players the party's last door is no respawn for: `door` is its arrival's (space, pos); each player is
/// (id, space (0: unknown), pos). In another space (the story moved them: Odahviing), or in its space but farther than `far` from it (a
/// fast trip or carriage, which is no door: the party's last door is the one before it). `far` <= 0: the space test alone.
pub fn door_elsewhere(door: Option<(u32, [f32; 3])>, players: &[(u16, u32, [f32; 3])], far: f32) -> Vec<u16> {
    let Some((ds, dp)) = door else { return Vec::new() };
    players
        .iter()
        .filter(|&&(_, s, p)| {
            s != 0 && (s != ds || (far > 0.0 && ((p[0] - dp[0]).powi(2) + (p[1] - dp[1]).powi(2) + (p[2] - dp[2]).powi(2)).sqrt() > far))
        })
        .map(|&(id, _, _)| id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round192_a_door_a_fast_trip_away_is_no_respawn() {
        // leg 09 (batch-1201-2055): the last door trip was the Sleeping Giant's porch 00013424 (23320,-44530,-8) in Tamriel; the party
        // fast-travelled to Karthspire and wiped at (-130224,9380,-8401): the same space, 162,000 units away
        let door = Some((0x3C, [23320.5, -44530.2, -8.3]));
        let players = [(1, 0x3C, [-130224.0, 9380.0, -8401.0]), (2, 0x3C, [23216.0, -44587.0, -8.0]), (3, 0, [0.0; 3])];
        assert_eq!(door_elsewhere(door, &players, 20480.0), vec![1], "the far one only; one beside the door and one unknown keep it");
        assert!(door_elsewhere(door, &players, 0.0).is_empty(), "off: round 123's space test alone");
        assert_eq!(door_elsewhere(Some((0x1234, [0.0; 3])), &players, 0.0), vec![1, 2], "another space (round 123)");
        assert!(door_elsewhere(None, &players, 20480.0).is_empty());
        // and the respawn: a wipe sends the far ones nowhere near the porch (the leader where it stands, the rest to the leader)
        let mut c = Coop::open(None);
        let p = Party { joined: vec![1, 2, 3], host: 1, arrival: Some((0x00013419, 0x00013424)), door_elsewhere: door_elsewhere(door, &[(1, 0x3C, players[0].2), (2, 0x3C, players[0].2), (3, 0x3C, players[0].2)], 20480.0) };
        named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
        for id in [1, 2, 3] {
            c.on_event(id, "down", "", 10.0, &p);
        }
        let o = c.tick(15.0, &p);
        let r = find(&o, "respawn");
        assert_eq!(r.len(), 3);
        assert!(r.iter().all(|x| !x.payload.starts_with("door")), "{r:?}");
    }

    const PA: &str = "aaaaaaaaaaaaaaaa";
    const PB: &str = "bbbbbbbbbbbbbbbb";
    const PC: &str = "cccccccccccccccc";

    fn party(ids: &[u16]) -> Party {
        Party { joined: ids.to_vec(), host: ids[0], arrival: None, door_elsewhere: Vec::new() }
    }

    fn named(c: &mut Coop, ids: &[(u16, &str)], p: &Party) {
        for (id, pid) in ids {
            c.on_event(*id, "hello", pid, 0.0, p);
        }
    }

    fn find<'a>(o: &'a [Out], name: &str) -> Vec<&'a Out> {
        o.iter().filter(|x| x.name == name).collect()
    }

    #[test]
    fn scaling_formula_and_caps() {
        let s = Settings::default();
        assert_eq!(scale_for(1, &s), (1.0, 1.0));
        let (h2, d2) = scale_for(2, &s);
        assert!((h2 - 1.6).abs() < 1e-9 && (d2 - 1.1).abs() < 1e-9);
        let (h4, d4) = scale_for(4, &s);
        assert!((h4 - 2.8).abs() < 1e-9 && (d4 - 1.3).abs() < 1e-9);
        // six players: 1 + 0.6 x 5 = 4.0 (the cap), never more
        assert!((scale_for(6, &s).0 - 4.0).abs() < 1e-9);
        assert_eq!(scale_for(12, &s).0, 4.0);
        assert_eq!(scale_for(0, &s), (1.0, 1.0));
        let mut s2 = Settings::default();
        s2.apply("hp=0 dmg=0.5 max=1.5");
        assert_eq!(scale_for(4, &s2), (1.0, 1.5));
        s2.apply("hp=nan dmg=inf bogus=1 revive=-5 xp=7 at=leader");
        assert_eq!(s2.hp_per, 0.0);
        assert_eq!(s2.revive_secs, 0.5);
        assert_eq!(s2.xp_share, 1.0);
        assert_eq!(s2.respawn_at, RespawnAt::Leader);
        s2.apply("at=door");
        assert_eq!(s2.respawn_at, RespawnAt::Door);
        s2.apply("at=mate");
        assert_eq!(s2.respawn_at, RespawnAt::Mate);
        assert_eq!(Settings::default().respawn_at, RespawnAt::Mate, "the default since round 110");
    }

    fn spot(mate: u16, pos: [f32; 3]) -> crate::respawnspot::Spot {
        crate::respawnspot::Spot { mate, space: 0x3C, pos, how: "checked" }
    }

    #[test]
    fn a_bleedout_that_runs_out_gets_up_beside_a_standing_mate_and_every_game_is_told_the_spot() {
        // mq-run round 110 (the owner, 2026-11-29: beside a standing party member, at a valid place). Freya's leg 5 bleedout put her at
        // the party's last door 76,000 units back: with a door known, the spot beside a mate is still the rule.
        let mut c = Coop::open(None);
        let mut p = party(&[1, 2, 3]);
        p.arrival = Some((0x0005DF01, 0x000F8237));
        named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
        c.on_event(2, "down", "1 2 3", 100.0, &p);
        let mut asked = Vec::new();
        let o = c.tick_with(145.1, &p, &mut |who, standing, taken| {
            asked.push((who, standing.to_vec(), taken.len()));
            Some((spot(3, [54300.0, -78580.5, 14456.0]), 0))
        });
        assert_eq!(asked, vec![(2, vec![1, 3], 0)]);
        let r = find(&o, "respawn");
        assert_eq!((r.len(), r[0].to), (1, To::One(2)));
        assert_eq!(r[0].payload, "spot 3 0000003C 54300.0 -78580.5 14456.0 00000000 0.400");
        let s = find(&o, "spot");
        assert_eq!((s.len(), s[0].to), (1, To::All));
        assert_eq!(s[0].payload, "2 3 0000003C 54300.0 -78580.5 14456.0 checked");
        assert_eq!(find(&o, "up")[0].payload, "2 0 0.400");
        assert_eq!((c.respawns, c.respawns_beside, c.respawns_no_spot), (1, 1, 0));
        // no spot checked out: the door
        c.on_event(2, "down", "", 200.0, &p);
        let o = c.tick_with(246.0, &p, &mut |_, _, _| None);
        assert_eq!(find(&o, "respawn")[0].payload, "door 000F8237 0005DF01 0.400");
        assert!(find(&o, "spot").is_empty());
        assert_eq!(c.respawns_no_spot, 1);
        // RespawnAt=door, and the server's switch: the door, the placer never asked
        for (cfg, off) in [("at=door", false), ("at=mate", true)] {
            c.on_event(1, "cfg", cfg, 250.0, &p);
            c.no_respawn_mate = off;
            c.on_event(2, "down", "", 300.0, &p);
            let o = c.tick_with(346.0, &p, &mut |_, _, _| panic!("not asked"));
            assert_eq!(find(&o, "respawn")[0].payload, "door 000F8237 0005DF01 0.400", "{cfg} {off}");
            c.on_event(2, "up", "", 347.0, &p);
        }
    }

    #[test]
    fn the_whole_party_down_is_the_door_and_two_bleedouts_at_once_get_two_spots_beside_the_one_standing() {
        let mut c = Coop::open(None);
        let p = Party { joined: vec![1, 2, 3], host: 1, arrival: Some((0x0005DF01, 0x000F8237)), door_elsewhere: Vec::new() };
        named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
        // a wipe: the door for everyone, no spot asked
        for id in [1, 2, 3] {
            c.on_event(id, "down", "", 10.0, &p);
        }
        let o = c.tick_with(14.5, &p, &mut |_, _, _| panic!("a wipe is the door's"));
        assert!(find(&o, "respawn").iter().all(|r| r.payload == "door 000F8237 0005DF01 0.400"));
        assert_eq!(find(&o, "respawn").len(), 3);
        // two down at the same moment, one standing: each beside the one standing (never beside the other rising), the second told the
        // first's spot as taken
        c.on_event(2, "down", "", 100.0, &p);
        c.on_event(3, "down", "", 100.0, &p);
        let mut asked = Vec::new();
        let o = c.tick_with(145.1, &p, &mut |who, standing, taken| {
            asked.push((who, standing.to_vec(), taken.to_vec()));
            Some((spot(1, [100.0 * who as f32, 0.0, 0.0]), 0x0001B1F1))
        });
        assert_eq!(asked[0], (2, vec![1], vec![]));
        assert_eq!(asked[1], (3, vec![1], vec![(0x3C, [200.0, 0.0, 0.0])]));
        let r = find(&o, "respawn");
        assert_eq!(r.len(), 2);
        assert!(r[0].payload.ends_with(" 0001B1F1 0.400") && r[0].payload != r[1].payload);
        assert_eq!(find(&o, "spot").len(), 2);
        // a third a tick later: the two spots still count as taken
        c.on_event(3, "down", "", 150.0, &p);
        let mut seen = 0;
        c.tick_with(195.2, &p, &mut |_, _, taken| {
            seen = taken.len();
            None
        });
        assert_eq!(seen, 0, "5 s on, the spots are free again");
        c.on_event(2, "down", "", 300.0, &p);
        c.on_event(3, "down", "", 300.2, &p);
        c.tick_with(345.1, &p, &mut |_, _, _| Some((spot(1, [5.0, 0.0, 0.0]), 0)));
        c.tick_with(345.3, &p, &mut |_, _, taken| {
            seen = taken.len();
            None
        });
        assert_eq!(seen, 1, "a bleedout a tick after another: its spot is taken");
    }

    #[test]
    fn a_player_away_when_the_bleedout_ends_is_stood_up_when_back() {
        // (round 110) a reconnect during the bleedout: the respawn waits for the game (sent to nobody it would be lost)
        let mut c = Coop::open(None);
        let p = party(&[1, 2, 3]);
        named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
        c.on_event(2, "down", "", 100.0, &p);
        let away = party(&[1, 3]);
        assert!(find(&c.tick_with(146.0, &away, &mut |_, _, _| panic!("not while away")), "respawn").is_empty());
        assert!(c.is_down(2));
        let o = c.tick_with(150.0, &p, &mut |_, _, _| Some((spot(1, [1.0, 2.0, 3.0]), 0)));
        assert_eq!(find(&o, "respawn")[0].to, To::One(2));
        assert!(!c.is_down(2));
    }

    #[test]
    fn the_server_sends_the_scale_when_the_party_changes_size() {
        let mut c = Coop::open(None);
        let p1 = party(&[1]);
        let o = c.on_event(1, "hello", PA, 0.0, &p1);
        assert_eq!(find(&o, "scale")[0].payload, "1 1.000 1.000");
        assert!(c.tick(0.1, &p1).is_empty());
        let p3 = party(&[1, 2, 3]);
        let o = c.tick(0.2, &p3);
        assert_eq!(find(&o, "scale")[0].payload, "3 2.200 1.200");
        assert!(c.tick(0.3, &p3).is_empty());
        // the world host's [Party] settings change it for everyone
        let o = c.on_event(1, "cfg", "hp=1.0 dmg=0", 1.0, &p3);
        assert_eq!(find(&o, "scale")[0].payload, "3 3.000 1.000");
        // another player's cfg is ignored
        let o = c.on_event(2, "cfg", "hp=0", 2.0, &p3);
        assert!(o.is_empty());
    }

    #[test]
    fn the_gold_scale_is_one_alone_and_three_quarters_in_a_party() {
        let s = Settings::default();
        assert_eq!(gold_for(0, &s), 1.0);
        assert_eq!(gold_for(1, &s), 1.0);
        assert_eq!(gold_for(2, &s), 0.75);
        assert_eq!(gold_for(3, &s), 0.75);
        assert_eq!(gold_for(12, &s), 0.75);
        // the wire: its own `gold "<n> <gold>"` event (scale stays three words for older games), following the party
        let mut c = Coop::open(None);
        let o = c.on_event(1, "hello", PA, 0.0, &party(&[1]));
        assert_eq!(find(&o, "scale")[0].payload.split(' ').count(), 3);
        assert_eq!(find(&o, "gold")[0].payload, "1 1.000");
        assert!(find(&o, "gold")[0].payload.ends_with(" 1.000"));
        let o = c.tick(0.1, &party(&[1, 2]));
        assert!(find(&o, "gold")[0].payload.ends_with(" 0.750"), "{:?}", o.iter().map(|x| &x.payload).collect::<Vec<_>>());
        let o = c.tick(0.2, &party(&[1, 2, 3]));
        assert!(find(&o, "gold")[0].payload.ends_with(" 0.750"));
        let o = c.tick(0.3, &party(&[1]));
        assert!(find(&o, "gold")[0].payload.ends_with(" 1.000"));
        // the host's cfg sets it (and only for a party of two or more); clamped to 0..1
        let p2 = party(&[1, 2]);
        let o = c.tick(0.4, &p2);
        assert!(find(&o, "gold")[0].payload.ends_with(" 0.750"));
        let o = c.on_event(1, "cfg", "gold=0.5", 1.0, &p2);
        assert!(find(&o, "gold")[0].payload.ends_with(" 0.500"));
        let mut s2 = Settings::default();
        s2.apply("gold=7");
        assert_eq!(s2.gold_scale, 1.0);
        s2.apply("gold=-3");
        assert_eq!(s2.gold_scale, 0.0);
        s2.apply("gold=nan");
        assert_eq!(s2.gold_scale, 0.0);
    }

    #[test]
    fn downed_then_revived_by_a_mate_holding_activate() {
        let mut c = Coop::open(None);
        let p = party(&[1, 2]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        let o = c.on_event(2, "down", "10 20 30", 5.0, &p);
        assert_eq!(find(&o, "down")[0].payload, "2 45");
        assert!(c.is_down(2));
        // a second "down" changes nothing
        assert!(c.on_event(2, "down", "10 20 30", 6.0, &p).is_empty());
        // #1 holds for 3 s (hold sent twice a second): up at the third second
        let mut up = None;
        let mut t = 7.0;
        for i in 0..8 {
            let o = c.on_event(1, "hold", "2", t, &p);
            if let Some(u) = find(&o, "up").first() {
                up = Some((i, u.payload.clone()));
                break;
            }
            let r = find(&o, "reviving");
            assert_eq!(r.len(), 2);
            t += 0.5;
        }
        let (i, payload) = up.expect("revived");
        assert_eq!(i, 6, "3 s of holding: the 7th hold, 3.0 s after the first");
        assert_eq!(payload, "2 1 0.400");
        assert!(!c.is_down(2));
        assert_eq!(c.revives, 1);
    }

    /// The mate holds from real time 1.0 to 6.0 (a hold every 0.5 s, as the games send them); the server reads its socket once a pass
    /// (5 ms) on its running clock (runclock.rs), and one pass at real 2.2 takes `stall` seconds: the holds sent meanwhile are read
    /// together after it. Returns the real time of the revive.
    fn revive_with_a_stall(stall: f64) -> Option<f64> {
        use crate::runclock::RunClock;
        let mut c = Coop::open(None);
        let p = party(&[1, 2]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        let mut clock = RunClock::default();
        let (mut real, mut stalled, mut next_hold) = (0.0f64, false, 1.0f64);
        c.on_event(2, "down", "", clock.step(real), &p);
        while real < 6.2 {
            real += if !stalled && real >= 2.2 { stalled = true; stall } else { 0.005 };
            let now = clock.step(real);
            while next_hold <= real.min(6.0) + 1e-9 {
                next_hold += 0.5;
                if find(&c.on_event(1, "hold", "2", now, &p), "up").len() == 1 {
                    return Some(real);
                }
            }
            let _ = c.tick(now, &p);
        }
        None
    }

    #[test]
    fn a_stalled_server_pass_neither_breaks_a_hold_nor_loses_it() {
        assert!(revive_with_a_stall(0.0).is_some_and(|t| (t - 4.0).abs() < 0.01), "{:?}", revive_with_a_stall(0.0));
        for stall in [0.5, 1.0, 1.5, 2.0] {
            let t = revive_with_a_stall(stall).unwrap_or_else(|| panic!("a {stall} s pass broke the revive"));
            // the holds counted all the same; the sum waits for the server's running time to catch up (the stall itself is not counted)
            assert!(t <= 4.0 + stall + 0.01, "a {stall} s pass: revived at {t}");
        }
    }

    #[test]
    fn holds_sent_faster_raise_nobody_sooner() {
        let mut c = Coop::open(None);
        let p = party(&[1, 2]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        c.on_event(2, "down", "", 0.0, &p);
        let mut t = 1.0;
        let mut up_at = None;
        while t < 6.0 && up_at.is_none() {
            if !find(&c.on_event(1, "hold", "2", t, &p), "up").is_empty() {
                up_at = Some(t);
            }
            t += 0.05; // twenty a second
        }
        let at = up_at.expect("revived");
        assert!(at >= 1.0 + 3.0 - HOLD_STEP / 2.0 - 1e-9, "revived after {:.2} s of holding", at - 1.0);
    }

    #[test]
    fn a_broken_hold_starts_again_and_the_downed_or_a_stranger_cannot_revive() {
        let mut c = Coop::open(None);
        let p = party(&[1, 2, 3]);
        named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
        c.on_event(2, "down", "", 0.0, &p);
        c.on_event(1, "hold", "2", 1.0, &p);
        c.on_event(1, "hold", "2", 1.5, &p);
        c.on_event(1, "hold", "2", 2.0, &p);
        // let go for 3 s: progress is lost
        let o = c.on_event(1, "hold", "2", 5.0, &p);
        assert_eq!(find(&o, "reviving")[0].payload, "2 1 0.000");
        // two mates holding at once go no faster than one
        c.on_event(3, "hold", "2", 5.0, &p);
        c.on_event(1, "hold", "2", 5.5, &p);
        let o = c.on_event(3, "hold", "2", 5.5, &p);
        assert_eq!(find(&o, "reviving")[0].payload, "2 3 0.167", "the other's hold at the same instant adds no time");
        // a downed player can't revive; nor can one revive themself; nor a player who isn't there
        c.on_event(3, "down", "", 6.0, &p);
        assert!(c.on_event(3, "hold", "2", 6.1, &p).is_empty());
        assert!(c.on_event(2, "hold", "2", 6.1, &p).is_empty());
        assert!(c.on_event(1, "hold", "9", 6.1, &p).is_empty());
        assert!(c.on_event(9, "hold", "2", 6.1, &p).is_empty());
        assert_eq!(c.dropped, 1);
        assert!(c.is_down(2));
    }

    #[test]
    fn a_down_that_crossed_the_servers_up_is_no_new_down() {
        // mq-run round 104 (mqrun-05-mq105, 1795945819981): Freya's game resent `down` at 10:50:42.6, the server's bleedout respawn went
        // out 0.1 s later; the resend arrived after it and downed her again: a second 45 s bleedout and a second respawn, on her feet
        let run = |guard_off: bool| {
            let mut c = Coop::open(None);
            c.no_down_cross_guard = guard_off;
            let p = party(&[1, 2, 3]);
            named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
            c.on_event(2, "down", "1 2 3", 100.0, &p);
            let o = c.tick(145.1, &p);
            assert_eq!(find(&o, "respawn").len(), 1, "the bleedout ran out with mates standing");
            let crossed = c.on_event(2, "down", "1 2 3", 145.2, &p); // the resend, sent before the respawn reached the game
            (c, crossed)
        };
        let (mut c, crossed) = run(false);
        assert!(crossed.is_empty() && !c.is_down(2), "the crossing resend downs nobody");
        assert_eq!((c.downs, c.crossed), (1, 1));
        let p = party(&[1, 2, 3]);
        assert!(c.tick(200.0, &p).iter().all(|o| o.name != "respawn"), "no second respawn");
        // a real down after the guard's second is a down again (the game resends while down: at most 5 s late)
        let o = c.on_event(2, "down", "9 9 9", 146.2, &p);
        assert_eq!(find(&o, "down")[0].payload, "2 45");
        assert_eq!(c.downs, 2);
        // a revive's `up` is guarded alike
        c.on_event(1, "hold", "2", 147.0, &p);
        let mut t = 147.0;
        while c.is_down(2) {
            t += 0.5;
            c.on_event(1, "hold", "2", t, &p);
        }
        assert!(c.on_event(2, "down", "9 9 9", t + 0.3, &p).is_empty() && !c.is_down(2));
        // the switch off: as the run (downed again, a second respawn)
        let (mut c, crossed) = run(true);
        assert_eq!(find(&crossed, "down").len(), 1);
        assert!(c.is_down(2));
        assert_eq!(find(&c.tick(190.3, &party(&[1, 2, 3])), "respawn").len(), 1);
    }

    #[test]
    fn bleedout_with_a_mate_standing_respawns_at_the_leader_or_the_door() {
        let mut c = Coop::open(None);
        let mut p = party(&[1, 2]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        c.on_event(2, "down", "", 100.0, &p);
        assert!(c.tick(120.0, &p).iter().all(|o| o.name != "respawn"));
        let o = c.tick(145.1, &p);
        // no door yet: the leader
        assert_eq!(find(&o, "respawn")[0].to, To::One(2));
        assert_eq!(find(&o, "respawn")[0].payload, "player 1 0 0.400");
        assert_eq!(find(&o, "up")[0].payload, "2 0 0.400");
        assert!(!c.is_down(2));
        // with a door the party came through: the door (as [Party] RespawnAt=door says)
        p.arrival = Some((0x0005DF01, 0x000F8237));
        c.on_event(2, "down", "", 200.0, &p);
        let o = c.tick(246.0, &p);
        assert_eq!(find(&o, "respawn")[0].payload, "door 000F8237 0005DF01 0.400");
        // RespawnAt=leader: the leader even with a door known
        c.on_event(1, "cfg", "at=leader", 250.0, &p);
        c.on_event(2, "down", "", 300.0, &p);
        let o = c.tick(346.0, &p);
        assert_eq!(find(&o, "respawn")[0].payload, "player 1 0 0.400");
    }

    #[test]
    fn the_whole_party_down_respawns_together_after_the_delay() {
        let mut c = Coop::open(None);
        let p = Party { joined: vec![1, 2, 3], host: 1, arrival: Some((0x0005DF01, 0x000F8237)), door_elsewhere: Vec::new() };
        named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
        c.on_event(2, "down", "", 10.0, &p);
        c.on_event(3, "down", "", 11.0, &p);
        assert!(c.tick(12.0, &p).iter().all(|o| o.name != "respawn"), "one still stands");
        c.on_event(1, "down", "", 13.0, &p);
        assert!(c.tick(14.0, &p).iter().all(|o| o.name != "respawn"), "the delay hasn't passed (4 s)");
        let o = c.tick(17.1, &p);
        let r = find(&o, "respawn");
        assert_eq!(r.len(), 3);
        assert!(r.iter().all(|x| x.payload == "door 000F8237 0005DF01 0.400"));
        assert!(c.downed_ids().is_empty());
        // alone in the session: down, then up again at the door after the delay (there is no mate to wait for)
        let mut c = Coop::open(None);
        let p = Party { joined: vec![1], host: 1, arrival: None, door_elsewhere: Vec::new() };
        named(&mut c, &[(1, PA)], &p);
        c.on_event(1, "down", "", 0.0, &p);
        let o = c.tick(4.5, &p);
        assert_eq!(find(&o, "respawn")[0].payload, "here 0 0 0.400");
    }

    #[test]
    fn a_door_a_world_away_is_no_respawn_after_the_story_moved_the_party() {
        // (mq-run round 123, leg 14) the party flew to Skuldafn on Odahviing (no door): the last door trip was Dragonsreach's porch,
        // so a wipe there sent the host 195,000 units back to Whiterun. A door in another space than the one rising is not used.
        let mut c = Coop::open(None);
        let mut p = Party { joined: vec![1, 2, 3], host: 1, arrival: Some((0x00046B84, 0x00046124)), door_elsewhere: vec![1, 2, 3] };
        named(&mut c, &[(1, PA), (2, PB), (3, PC)], &p);
        for id in [1, 2, 3] {
            c.on_event(id, "down", "", 10.0, &p);
        }
        let o = c.tick(15.0, &p);
        let r = find(&o, "respawn");
        assert_eq!(r.len(), 3);
        // the leader where it stands, the others at the leader: none through the porch's door
        assert_eq!(r.iter().find(|x| x.to == To::One(1)).unwrap().payload, "here 0 0 0.400");
        assert!(r.iter().filter(|x| x.to != To::One(1)).all(|x| x.payload == "player 1 0 0.400"), "{r:?}");
        // the leader's place when only the leader is in the door's space... and the door itself for those beside it
        p.door_elsewhere = vec![2];
        c.on_event(2, "down", "", 100.0, &p);
        c.on_event(3, "down", "", 100.0, &p);
        c.on_event(1, "down", "", 100.0, &p);
        let o = c.tick(105.0, &p);
        let r = find(&o, "respawn");
        assert_eq!(r.iter().find(|x| x.to == To::One(2)).unwrap().payload, "player 1 0 0.400");
        assert_eq!(r.iter().find(|x| x.to == To::One(3)).unwrap().payload, "door 00046124 00046B84 0.400");
    }

    #[test]
    fn a_revive_in_time_cancels_the_wipe_and_a_leaver_is_not_waited_for() {
        let mut c = Coop::open(None);
        let p = party(&[1, 2]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        c.on_event(2, "down", "", 0.0, &p);
        c.on_event(1, "down", "", 1.0, &p); // both down: wipe due at 5.0
        c.on_event(2, "up", "", 2.0, &p); // 2 got up by other means (a potion's heal)
        assert!(c.tick(6.0, &p).iter().all(|o| o.name != "respawn"));
        assert!(c.is_down(1));
        // 1 is the last down and 2 leaves: 1 alone is the whole party
        let p1 = party(&[1]);
        c.on_leave(2, 7.0, &p1);
        let o = c.tick(11.5, &p1);
        assert_eq!(find(&o, "respawn").len(), 1);
    }

    #[test]
    fn downed_off_just_stands_them_up() {
        let mut c = Coop::open(None);
        let p = party(&[1, 2]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        c.on_event(1, "cfg", "downed=0", 1.0, &p);
        let o = c.on_event(2, "down", "", 2.0, &p);
        assert_eq!(o.len(), 1);
        assert_eq!((o[0].name, o[0].to), ("up", To::One(2)));
        assert!(!c.is_down(2));
    }

    /// (r971) The server's own death: the kill once, the share of the killing blow's experience, an assist for a mate who hurt it lately.
    #[test]
    fn a_servers_death_credits_the_mates_who_hurt_it() {
        let mut c = Coop::open(None);
        let p = party(&[1, 2, 3]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        c.hurt(1, 0xA1B2C, "Destruction", 14.0, 10.0);
        c.hurt(3, 0xA1B2C, "Archery", 9.0, 2.0); // (more than HURT_WINDOW before the death: no hand in it)
        c.hurt(2, 0xA1B2C, "OneHanded", 7.0, 25.0);
        let o = c.server_kill(2, 0xA1B2C, 0x3DF4D, 4, 25.0, &p);
        let k = find(&o, "killed");
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].payload, "000A1B2C 2 0003DF4D 4 0 OneHanded 3", "7 x 0.5, rounded down");
        assert_eq!((c.party_kills, c.assists, c.dropped), (1, 1, 0));
        assert_eq!((c.kills_by[PB], c.assists_by[PA]), (1, 1));
        // told again (a resend): nothing more
        assert!(c.server_kill(2, 0xA1B2C, 0x3DF4D, 4, 26.0, &p).is_empty());
        assert_eq!((c.party_kills, c.assists), (1, 1));
    }

    #[test]
    fn a_kill_is_credited_once_and_told_to_everyone_with_the_xp_share() {
        let mut c = Coop::open(None);
        let p = party(&[1, 2]);
        named(&mut c, &[(1, PA), (2, PB)], &p);
        let o = c.on_event(2, "kill", "000A1B2C 0003DF4D 4 1 OneHanded 37.5", 10.0, &p);
        let k = find(&o, "killed");
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].to, To::All);
        assert_eq!(k[0].payload, "000A1B2C 2 0003DF4D 4 1 OneHanded 18");
        // another game's report of the same victim (both saw it die, both players had a hand in it): no second kill, no second
        // XP share, but the second player is credited an assist, once
        assert!(c.on_event(1, "kill", "000A1B2C 0003DF4D 4 1 Archery 12", 11.0, &p).is_empty());
        assert_eq!((c.party_kills, c.quest_kills, c.dropped, c.assists), (1, 1, 0, 1));
        assert_eq!((c.kills_by[PB], c.assists_by[PA]), (1, 1));
        assert!(c.on_event(1, "kill", "000A1B2C 0003DF4D 4 1 Archery 12", 11.5, &p).is_empty());
        assert!(c.on_event(2, "kill", "000A1B2C 0003DF4D 4 1 Archery 12", 11.6, &p).is_empty());
        assert_eq!((c.party_kills, c.dropped, c.assists), (1, 2, 1));
        assert!(!c.kills_by.contains_key(PA));
        // an unknown skill name is scrubbed, a silly xp is capped, a victim after the window counts again
        let o = c.on_event(1, "kill", "000A1B2D 0 1 0 Evil;rm 99999", 12.0, &p);
        assert_eq!(find(&o, "killed")[0].payload, "000A1B2D 1 00000000 1 0 Evilrm 250");
        let o = c.on_event(1, "kill", "000A1B2C 0003DF4D 4 1 OneHanded 10", 10.0 + KILL_WINDOW + 1.0, &p);
        assert_eq!(find(&o, "killed").len(), 1);
        // not a player: nothing
        assert!(c.on_event(9, "kill", "000A1B2E 0 1 0 - 0", 13.0, &p).is_empty());
        // xp share 0 pays nobody
        c.on_event(1, "cfg", "xp=0", 14.0, &p);
        let o = c.on_event(1, "kill", "000A1B2F 0 1 0 Block 100", 15.0, &p);
        assert!(find(&o, "killed")[0].payload.ends_with("Block 0"));
    }

    #[test]
    fn kills_survive_a_restart_on_the_campaign() {
        let dir = std::env::temp_dir().join(format!("sk-coop-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("coop.txt");
        let _ = std::fs::remove_file(&path);
        let p = party(&[1, 2]);
        {
            let mut c = Coop::open(Some(path.clone()));
            named(&mut c, &[(1, PA), (2, PB)], &p);
            c.on_event(1, "kill", "00001111 0 1 1 - 0", 1.0, &p);
            c.on_event(2, "kill", "00002222 0 1 0 - 0", 2.0, &p);
        }
        let mut c = Coop::open(Some(path.clone()));
        assert_eq!((c.party_kills, c.quest_kills), (2, 1));
        named(&mut c, &[(1, PA), (2, PB)], &p);
        // the same victim after the restart is still the same kill
        assert!(c.on_event(2, "kill", "00001111 0 1 1 - 0", 3.0, &p).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
