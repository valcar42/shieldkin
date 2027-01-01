//! The world clock (docs/design/world-clock.md): one time of day, date and weather for every game in a session.
//!
//! - **The server owns the clock**: game days passed (the fraction is the time of day: .5 is noon) and the timescale
//!   (game seconds per real second, 20 in a new game). In a **co-op campaign** it starts from the start saves' calendar, else the
//!   new game's (the data's, or `NEW_GAME_DAYS`), never a game's reading, is kept in the campaign ledger (`clock` lines), and runs only while somebody is in the session. In a
//!   **Realm** it is the realm's own clock: it starts at a fixed day and morning, never stops, and nobody can wait it forward.
//! - **Games follow it.** Every game sends `state` every few seconds and is answered with `time`; it slews small differences
//!   (a faster or slower timescale for a while) and snaps large ones where that isn't jarring (client/src/Clock.cpp).
//! - **Wait and sleep are party actions.** A `rest` request is refused in a Realm and when the party is not all in the same
//!   cell ("apart"); a party of one is just granted. Otherwise every other player is asked (`restask`) and may refuse
//!   (`restans no`): one refusal vetoes, silence for `ASK_SECS` counts as yes. A granted rest moves the clock once and tells
//!   everyone (`rested`). Fast travel (`travel`) is the player's own move but still advances the clock once for the whole party
//!   (a second player's travel inside `TRAVEL_WINDOW` doesn't add), and is told to the others (`travelled`) so they can follow.
//! - **Weather** is the server's (weather.rs, r851): the engine's rule over the place and the clock; every game is told where its player
//!   stands, and a change is told to all of them in one pass (r976). Interiors (space 0) have none.
//! - (r976) **No game changes the clock**: a timescale it reports and an engine fast travel's hours are refused and it is put back. Only a
//!   rest the party agreed to, the party's granted trip (travel.rs) and the server's own story scripts move it.
//! - The server's Papyrus VM reads the same clock (`reading`, papyrus/vm.rs GameClock), so story timers see shared time.
//!
//! ModEvents in `shieldkin.clock`, answered here and never relayed. Game -> server:
//!   state   "<days> <scale> <space hex|0> <cell hex|0> <weather hex|0> <x> <y>"   every ~5 s: the game's own reading and where it is
//!           (space: the exterior worldspace, 0 inside; cell: the interior cell, 0 outside; x y: the player's place, for \"together\" outdoors)
//!   scale   "<timescale>"                                                  a game's timescale changed (console, a mod): refused, it is put back (r976)
//!   rest    "<req> <wait|sleep> <hours>"                                   the player asks to wait or sleep
//!   restans "<req> <yes|no>"                                               a player's answer to a `restask`
//!   travel  "<req> <hours> <space> <cell> <x> <y> <z>"                     fast travel finished (the game already advanced its own clock)
//! Server -> game:
//!   time     "<days> <scale> <seq> <reason> [<tick>]"                      the clock now (reason: sync join scale rest travel set);
//!            tick (round 447): the server tick `days` held at (tickclock.rs), so a game follows the tick, not the arrival
//!   weather  "<space hex> <weather hex>"                                   apply this weather in that exterior worldspace
//!   restask  "<req> <name> <kind> <hours> <secs>"                          to the others: agree? (silence is yes)
//!   restdeny "<req> <why> <detail>"                                        to the asker (why: realm apart busy refused cooldown)
//!   rested   "<req> <kind> <hours> <days> <scale> <seq> [<tick>]"          to everyone: the party rested; set the clock, fade
//!   travelled "<by id> <hours> <space> <cell> <x> <y> <z>"                 to the others: the party's fast travel (they may follow)

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

pub const NS: &str = "shieldkin.clock";
pub const DEFAULT_SCALE: f64 = 20.0;
pub const MIN_SCALE: f64 = 1.0;
pub const MAX_SCALE: f64 = 100.0;
/// (r976) The new game's calendar where the server has no game data to read it from (`story.rs record_calendar`): Skyrim.esm's own
/// GameDaysPassed 1.0, GameHour 8.0 (its TimeScale 20 is `DEFAULT_SCALE`).
pub const NEW_GAME_DAYS: f64 = 1.0 + 8.0 / 24.0;
/// The GLOBs GameHour and TimeScale: what a story script sets to move the time of day or its pace.
pub const GAME_HOUR: u32 = 0x38;
pub const TIME_SCALE: u32 = 0x3A;
/// (r976) The sky is looked at once per this many seconds, for every game in the same pass (`weather_beat`).
pub const WEATHER_SECS: f64 = 1.0;
/// A new realm's clock: day 100, 08:00.
pub const REALM_START_DAYS: f64 = 100.0 + 8.0 / 24.0;
/// A rest is the clock moved on by at most this many hours (the game's Wait menu goes to 24).
pub const MAX_REST_HOURS: f64 = 24.0;
/// How long the others have to refuse a rest; silence counts as yes.
pub const ASK_SECS: f64 = 20.0;
/// After a rest, the next one waits this long.
pub const REST_COOLDOWN: f64 = 10.0;
/// A fast travel within this many seconds of another's moved the clock already: it doesn't move it again.
pub const TRAVEL_WINDOW: f64 = 30.0;
/// A game that has not sent `state` for this long is not "in the cell" for a rest, nor a weather authority.
pub const STATE_STALE: f64 = 20.0;
/// The clock is pushed to everyone this often, and written to the ledger this often while it runs.
pub const PUSH_SECS: f64 = 10.0;
pub const SAVE_SECS: f64 = 60.0;
/// A tick gap longer than this isn't counted (the server stalled or slept).
const MAX_GAP: f64 = 2.0;

#[derive(Debug, Clone, PartialEq)]
pub enum To {
    One(u16),
    All,
    AllBut(u16),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub to: To,
    pub name: &'static str,
    pub payload: String,
}

/// Who is in the session, as the server sees them (`id` is the session id, `host` the world host).
#[derive(Debug, Clone)]
pub struct Who {
    pub id: u16,
    pub name: String,
    pub host: bool,
}

/// Players are "together" outdoors within this many units (about 110 m); indoors they must share the cell.
pub const TOGETHER_RANGE: f64 = 8000.0;

#[derive(Debug, Clone, Default)]
struct Seen {
    at: f64, // wall time of its latest `state`
    space: u32,
    cell: u32,
    x: f64,
    y: f64,
}

impl Seen {
    fn known(&self) -> bool {
        self.space != 0 || self.cell != 0
    }
    /// In one place: the same interior cell, or the same exterior worldspace and near.
    fn together(&self, o: &Seen) -> bool {
        if !self.known() || !o.known() {
            return false;
        }
        if self.cell != 0 || o.cell != 0 {
            return self.cell == o.cell;
        }
        self.space == o.space && ((self.x - o.x).powi(2) + (self.y - o.y).powi(2)).sqrt() <= TOGETHER_RANGE
    }
}

#[derive(Debug, Clone)]
struct Weather {
    form: u32,
    by: u16,
}

#[derive(Debug)]
struct Rest {
    req: String,
    by: u16,
    kind: String,
    hours: f64,
    started: f64,
    asked: Vec<u16>,
    yes: Vec<u16>,
}

pub struct WorldClock {
    realm: bool,
    seeded: bool,
    days: f64, // game days passed at `at`
    at: f64,   // wall time (unix s) `days` was true
    scale: f64,
    running: bool, // somebody is in the session (a campaign's clock stops when nobody is)
    seq: u64,
    epoch: Option<f64>, // (round 447) the one clock's start (ServerClock::unix's epoch): `time`/`rested` then say their tick
    seen: BTreeMap<u16, Seen>,
    weather: BTreeMap<u32, Weather>,
    /// (r851) the weather a script forced, and the party's sky as last seen (`party_sky`)
    forced_weather: Option<u32>,
    /// weather.rs `on`: the weather is the server's
    server_weather: bool,
    party_sky: Option<sk_sim::ai::conditions::SkyState>,
    /// (r976) `SK_WEATHER_BEAT`: every game's sky is read off one beat (`weather_beat`); when it was, and the game hours it read
    same_beat: bool,
    beat: f64,
    beat_hours: f64,
    /// the weather each game was last told: (space, weather)
    told: BTreeMap<u16, (u32, u32)>,
    /// (r976) `SK_CLOCK_SCALE_SERVER`, `SK_CLOCK_TRAVEL_SERVER` (with party travel: `set_party_travel`), `SK_CLOCK_SCRIPT_TIME`
    scale_server: bool,
    travel_server: bool,
    script_time: bool,
    /// (r883) `SK_CLOCK_OWN_CALENDAR=0` only: a clock nothing seeded takes the world host's reading
    host_days: bool,
    /// (r976) what each game had refused: (game, what) -> how often
    refused: BTreeMap<(u16, &'static str), u64>,
    rest: Option<Rest>,
    last_rest: f64,
    last_travel: Option<f64>,
    last_push: f64,
    last_save: f64,
    path: Option<PathBuf>,
    pub log: Vec<String>,
    pub rests: u64,
    pub rests_refused: u64,
    pub travels: u64,
}

/// (r976) `SK_CLOCK_SCALE_SERVER`: how fast time runs is the server's (the start saves', the new game's, a story script's); a game that
/// says another (a console, a mod), the host's too, is put back.
pub fn scale_server_on() -> bool {
    std::env::var("SK_CLOCK_SCALE_SERVER").map_or(true, |v| v.trim() != "0") // (r976, 12-23) default on; 0: the world host's is the party's
}

/// (r976) Everything a game could decide of the shared time and sky is the server's: how fast time runs, the day it starts on, the weather.
/// False with any of their off-switches at 0 (`SK_CLOCK_SCALE_SERVER`, `SK_CLOCK_OWN_CALENDAR`, `SK_SERVER_WEATHER`).
pub fn server_decides() -> bool {
    scale_server_on() && WorldClock::own_calendar_on() && crate::weather::on()
}

/// Is a clock event read as the world host's? Never while `server_decides`: its game is one like any other.
pub fn host_heard(server_decides: bool, from: u16, host: u16) -> bool {
    !server_decides && from == host
}

/// (r976) `SK_CLOCK_TRAVEL_SERVER`: with party travel on (travel.rs decides every trip and moves the clock by its own hours), a game's
/// word that its engine fast travelled so many hours moves nobody's time: refused, that game is put back.
pub fn travel_server_on() -> bool {
    std::env::var("SK_CLOCK_TRAVEL_SERVER").map_or(true, |v| v.trim() != "0") // (r976, 12-23) default on; 0: it moves the party's clock once
}

/// (r976) `SK_WEATHER_BEAT`: a change of weather is told to every game in the same pass, and a joiner is told the sky over the party.
pub fn weather_beat_on() -> bool {
    std::env::var("SK_WEATHER_BEAT").map_or(true, |v| v.trim() != "0") // (r976, 12-23) default on; 0: each game learns it at its own next `state`
}

/// (r976) `SK_CLOCK_SCRIPT_TIME`: a story script of the server's that sets GameHour or TimeScale (MQ101's opening sets the hour) sets the
/// party's clock.
pub fn script_time_on() -> bool {
    std::env::var("SK_CLOCK_SCRIPT_TIME").map_or(true, |v| v.trim() != "0") // (r976, 12-23) default on; 0: each game sets its own hour and is pulled back
}

fn num(s: Option<&str>) -> Option<f64> {
    s?.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn hex(s: Option<&str>) -> Option<u32> {
    u32::from_str_radix(s?, 16).ok()
}

fn valid_req(r: &str) -> bool {
    (1..=40).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

impl WorldClock {
    /// A clock restored from the ledger's last `clock <days> <scale> <unix>` line. A realm's carries on by the wall clock since
    /// that line (and starts at `REALM_START_DAYS` with none); a campaign's resumes where it stopped and is seeded by the host
    /// when it has no line.
    pub fn open(ledger: Option<PathBuf>, realm: bool, now: f64) -> WorldClock {
        let mut c = WorldClock {
            realm,
            seeded: false,
            days: 0.0,
            at: now,
            scale: DEFAULT_SCALE,
            running: realm,
            seq: 0,
            epoch: None,
            seen: BTreeMap::new(),
            weather: BTreeMap::new(),
            forced_weather: None,
            server_weather: crate::weather::on(),
            party_sky: None,
            same_beat: weather_beat_on(),
            beat: f64::NEG_INFINITY,
            beat_hours: 0.0,
            told: BTreeMap::new(),
            scale_server: scale_server_on(),
            travel_server: false,
            script_time: script_time_on(),
            host_days: !WorldClock::own_calendar_on(),
            refused: BTreeMap::new(),
            rest: None,
            last_rest: -1e9,
            last_travel: None,
            last_push: now,
            last_save: now,
            path: ledger,
            log: Vec::new(),
            rests: 0,
            rests_refused: 0,
            travels: 0,
        };
        let text = c.path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let mut line: Option<(f64, f64, f64)> = None;
        for l in text.lines() {
            let t: Vec<&str> = l.split_whitespace().collect();
            if t.first() == Some(&"clock") && t.len() >= 4 {
                if let (Some(d), Some(s), Some(u)) = (num(t.get(1).copied()), num(t.get(2).copied()), num(t.get(3).copied())) {
                    line = Some((d, s, u));
                }
            }
        }
        if let Some((d, s, u)) = line {
            c.seeded = true;
            c.scale = s.clamp(MIN_SCALE, MAX_SCALE);
            c.days = if realm { d + (now - u).max(0.0) * c.scale / 86400.0 } else { d };
            c.log.push(format!("clock: restored day {:.4} (timescale {})", c.days, c.scale));
        } else if realm {
            c.seeded = true;
            c.days = REALM_START_DAYS;
            c.append(&c.line());
            c.log.push(format!("clock: a new realm's clock starts at day {REALM_START_DAYS:.4}"));
        }
        c
    }

    /// (r874) Seeds a campaign's clock from the start saves' calendar (savefile.rs `calendar_from_dir`: GameDaysPassed, TimeScale):
    /// the server's own input, so the clock runs and the saves' game-time timers arm with no world host (the sim lane, a hostless gym).
    /// A clock the ledger restored, or a realm's, is kept. True when it seeded.
    pub fn seed_from_save(&mut self, days: f64, scale: f64, now: f64) -> bool {
        self.seed_with(days, scale, now, "the start saves")
    }

    /// (r883) `SK_CLOCK_OWN_CALENDAR` (default on; 0: off): a campaign's clock with neither a ledger line nor start saves starts from the
    /// new game's calendar in the data (Skyrim.esm's GameDaysPassed, GameHour, TimeScale: story.rs `record_calendar`), the server's own,
    /// not the world host's reading; (r976) with no data either, from `NEW_GAME_DAYS`. `on_state`'s host arm runs only with the switch at 0. save_truth_wire.py's `clock` GAP: "seeded by the
    /// world host (no start saves)", and the load's re-tell sent no clock line before a host spoke. Off: the world host seeds it.
    pub fn own_calendar_on() -> bool {
        std::env::var("SK_CLOCK_OWN_CALENDAR").map_or(true, |v| v.trim() != "0") // (r883, 12-20)
    }

    /// (r883) Seeds the clock from the server's own input `from` (the start saves, the new game's calendar). True when it seeded.
    pub fn seed_with(&mut self, days: f64, scale: f64, now: f64, from: &str) -> bool {
        if self.seeded || self.realm || !days.is_finite() || days < 0.0 {
            return false;
        }
        self.seeded = true;
        self.days = days;
        self.at = now;
        self.scale = if scale >= MIN_SCALE { scale.min(MAX_SCALE) } else { DEFAULT_SCALE };
        self.save(now);
        self.log.push(format!("clock: seeded from {from}: day {days:.4} (hour {:.2}), timescale {}", days.fract() * 24.0, self.scale));
        true
    }

    fn line(&self) -> String {
        format!("clock {:.6} {} {:.0}", self.days, self.scale, self.at)
    }

    fn append(&self, line: &str) {
        if let Some(p) = self.path.as_ref() {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    /// Whether a rest is waiting on the others (the caller then needs the party list to settle it).
    pub fn rest_pending(&self) -> bool {
        self.rest.is_some()
    }

    pub fn is_realm(&self) -> bool {
        self.realm
    }

    pub fn seeded(&self) -> bool {
        self.seeded
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Game days passed at wall time `now`.
    pub fn reading(&self, now: f64) -> f64 {
        if self.realm {
            self.days + (now - self.at).max(0.0) * self.scale / 86400.0
        } else if self.running {
            self.days + (now - self.at).clamp(0.0, MAX_GAP) * self.scale / 86400.0
        } else {
            self.days
        }
    }

    /// The hour of day (0..24) at `now`.
    pub fn hour(&self, now: f64) -> f64 {
        self.reading(now).fract() * 24.0
    }

    /// Brings `days` up to `now`.
    fn integrate(&mut self, now: f64) {
        self.days = self.reading(now);
        self.at = now;
    }

    /// (round 447) The one clock's start (main.rs `unix0`, as `ServerClock::with_epoch`): from then on `time` and `rested` carry the
    /// server tick their `days` held at, so a game sets its time of day from its estimate of the server's tick (sk/net/ServerTick.h),
    /// not from when the message arrived.
    pub fn set_epoch(&mut self, epoch: f64) {
        self.epoch = Some(epoch);
    }

    /// The server tick of `now` (`ServerClock::unix()` = epoch + tick / TICK_HZ, so this recovers it exactly), as a trailing word.
    fn tick_word(&self, now: f64) -> String {
        self.epoch.map(|e| format!(" {}", ((now - e) * crate::tickclock::TICK_HZ as f64).round().max(0.0) as u64)).unwrap_or_default()
    }

    fn time_out(&mut self, to: To, now: f64, reason: &'static str) -> Out {
        self.seq += 1;
        Out { to, name: "time", payload: format!("{:.6} {} {} {}{}", self.reading(now), self.scale, self.seq, reason, self.tick_word(now)) }
    }

    fn save(&mut self, now: f64) {
        self.integrate(now);
        self.append(&self.line());
        self.last_save = now;
    }

    /// Everything a game joining (or returning) is sent: the clock and the weather of every space.
    pub fn on_join(&mut self, id: u16, now: f64) -> Vec<Out> {
        let mut outs = Vec::new();
        if self.seeded {
            outs.push(self.time_out(To::One(id), now, "join"));
        }
        if self.server_weather && self.same_beat {
            outs.extend(self.weather_for_joiner(id, now));
            return outs;
        }
        for (ws, w) in &self.weather {
            outs.push(Out { to: To::One(id), name: "weather", payload: format!("{ws:08X} {:08X}", w.form) });
        }
        outs
    }

    pub fn on_leave(&mut self, id: u16, now: f64, who: &[Who]) -> Vec<Out> {
        self.seen.remove(&id);
        self.told.remove(&id);
        self.refused.retain(|k, _| k.0 != id);
        let mut outs = Vec::new();
        if self.rest.as_ref().is_some_and(|r| r.by == id) {
            self.rest = None; // the asker left: the ask is off
        }
        outs.extend(self.settle_rest(now, who));
        outs
    }

    /// Once per tick: runs the clock while anybody is in, expires an ask, pushes the clock to everyone, and saves it.
    pub fn tick(&mut self, now: f64, present: bool, who: &[Who]) -> Vec<Out> {
        let mut outs = Vec::new();
        if !self.realm {
            // (a campaign's clock counts only the time somebody was in the session, and never a gap over MAX_GAP)
            if self.running {
                self.days += (now - self.at).clamp(0.0, MAX_GAP) * self.scale / 86400.0;
            }
            self.at = now;
            self.running = present && self.seeded;
        } else {
            self.integrate(now);
        }
        if self.rest.as_ref().is_some_and(|r| now - r.started >= ASK_SECS) {
            // silence is yes: whoever has not answered agrees
            if let Some(r) = self.rest.as_mut() {
                let silent: Vec<u16> = r.asked.iter().copied().filter(|a| !r.yes.contains(a)).collect();
                r.yes.extend(silent);
            }
            outs.extend(self.settle_rest(now, who));
        }
        outs.extend(self.weather_beat(now));
        if self.seeded && now - self.last_push >= PUSH_SECS {
            self.last_push = now;
            outs.push(self.time_out(To::All, now, "sync"));
        }
        if self.seeded && (self.running || self.realm) && now - self.last_save >= SAVE_SECS {
            self.save(now);
        }
        outs
    }

    /// A game's event. `sender` is its session id; `host` whether it is the world host; `who` everyone in the session.
    pub fn on_event(&mut self, sender: u16, host: bool, name: &str, payload: &str, now: f64, who: &[Who]) -> Vec<Out> {
        let t: Vec<&str> = payload.split_whitespace().collect();
        match name {
            "state" => self.on_state(sender, host, &t, now),
            "scale" => self.on_scale(sender, host, &t, now),
            "rest" => self.on_rest(sender, &t, now, who),
            "restans" => self.on_restans(sender, &t, now, who),
            "travel" => self.on_travel(sender, &t, now),
            _ => Vec::new(),
        }
    }

    fn on_state(&mut self, sender: u16, host: bool, t: &[&str], now: f64) -> Vec<Out> {
        let (Some(days), Some(scale)) = (num(t.first().copied()), num(t.get(1).copied())) else { return Vec::new() };
        let (space, cell, weather) = (hex(t.get(2).copied()).unwrap_or(0), hex(t.get(3).copied()).unwrap_or(0), hex(t.get(4).copied()).unwrap_or(0));
        let (x, y) = (num(t.get(5).copied()).unwrap_or(0.0), num(t.get(6).copied()).unwrap_or(0.0));
        self.seen.insert(sender, Seen { at: now, space, cell, x, y });
        let mut outs = Vec::new();
        if !self.seeded {
            // The server starts its clock itself (main.rs: the ledger, the start saves, the new game's calendar). Only with
            // SK_CLOCK_OWN_CALENDAR=0 does the world host's own reading start one that nothing did.
            if !self.host_days || !host || days < 0.0 {
                return outs;
            }
            self.seeded = true;
            self.running = true;
            self.days = days;
            self.at = now;
            self.scale = if scale >= MIN_SCALE { scale.min(MAX_SCALE) } else { DEFAULT_SCALE };
            self.save(now);
            self.log.push(format!("clock: seeded from the world host #{sender}: day {days:.4} (hour {:.2}), timescale {}", days.fract() * 24.0, self.scale));
            outs.push(self.time_out(To::All, now, "set"));
        } else {
            outs.push(self.time_out(To::One(sender), now, "sync"));
        }
        if space != 0 && self.server_weather {
            // (r851) the server's own weather for the place this player stands in, to every game alike: nobody's sky is the source
            // (r976) read off the last beat, so that no game is a few seconds ahead of the others across a change
            let hours = if self.same_beat && now - self.beat <= WEATHER_SECS { self.beat_hours } else { self.reading(now) * 24.0 };
            if let Some(form) = self.sky_hours(space, x as f32, y as f32, hours).map(|s| s.current) {
                outs.push(self.tell_weather(sender, space, form));
            }
        } else if space != 0 {
            outs.extend(self.weather_from(sender, host, space, weather, now));
        }
        outs
    }

    fn tell_weather(&mut self, id: u16, space: u32, form: u32) -> Out {
        if self.told.insert(id, (space, form)) != Some((space, form)) {
            self.log.push(format!("clock: weather in {space:08X} is {form:08X} (the server's): told to #{id}"));
        }
        self.weather.insert(space, Weather { form, by: 0 });
        Out { to: To::One(id), name: "weather", payload: format!("{space:08X} {form:08X}") }
    }

    /// (r976) Once per `WEATHER_SECS`, and at once after the clock jumped or a script took or let go of the sky: the weather over every
    /// player outdoors, read off one game hour; those whose weather changed are told, all in this pass.
    fn weather_beat(&mut self, now: f64) -> Vec<Out> {
        if !self.same_beat || !self.server_weather || !self.seeded || now - self.beat < WEATHER_SECS {
            return Vec::new();
        }
        self.beat = now;
        self.beat_hours = self.reading(now) * 24.0;
        let at: Vec<(u16, u32, f32, f32)> = self.seen.iter().filter(|(_, s)| s.space != 0 && now - s.at < STATE_STALE).map(|(&id, s)| (id, s.space, s.x as f32, s.y as f32)).collect();
        let mut outs = Vec::new();
        for (id, space, x, y) in at {
            let Some(form) = self.sky_hours(space, x, y, self.beat_hours).map(|s| s.current) else { continue };
            if self.told.get(&id) != Some(&(space, form)) {
                outs.push(self.tell_weather(id, space, form));
            }
        }
        outs
    }

    /// (r976) A joiner's first sky, before its game has said where it stands: that over the party in each worldspace somebody is in (its
    /// own last place first, for one that comes back). Its first `state` is then answered for its own place.
    fn weather_for_joiner(&self, id: u16, now: f64) -> Vec<Out> {
        let hours = self.reading(now) * 24.0;
        let mut by: BTreeMap<u32, u32> = BTreeMap::new();
        let own = self.seen.get(&id).into_iter();
        for s in own.chain(self.seen.iter().filter(|(&k, _)| k != id).map(|(_, s)| s)).filter(|s| s.space != 0 && now - s.at < STATE_STALE) {
            if let Some(sky) = self.sky_hours(s.space, s.x as f32, s.y as f32, hours) {
                by.entry(s.space).or_insert(sky.current);
            }
        }
        by.into_iter().map(|(ws, form)| Out { to: To::One(id), name: "weather", payload: format!("{ws:08X} {form:08X}") }).collect()
    }

    /// (r976) A story script of the server's set the GLOB `form` (GameHour, TimeScale): the party's clock is set, once, for everyone.
    pub fn script_global(&mut self, form: u32, v: f64, now: f64) -> Vec<Out> {
        if !self.script_time || self.realm || !self.seeded || !v.is_finite() {
            return Vec::new();
        }
        self.integrate(now);
        match form {
            GAME_HOUR if (0.0..24.0).contains(&v) => self.days = self.days.floor() + v / 24.0,
            TIME_SCALE if (MIN_SCALE..=MAX_SCALE).contains(&v) => self.scale = v,
            _ => return Vec::new(),
        }
        self.beat = f64::NEG_INFINITY;
        self.save(now);
        self.log.push(format!("clock: the server's story sets {}: day {:.4}, timescale {}", if form == GAME_HOUR { "the hour" } else { "the timescale" }, self.days, self.scale));
        vec![self.time_out(To::All, now, "set")]
    }

    /// (r976) A game's word about the party's time, refused: said once per game and kind (strict.rs's line), counted, and the game is
    /// answered with the server's clock.
    fn refuse(&mut self, id: u16, what: &'static str, said: String, now: f64) -> Vec<Out> {
        let n = self.refused.entry((id, what)).or_insert(0);
        *n += 1;
        if *n == 1 {
            self.log.push(format!("strict: REFUSED clock {what} from #{id}: a game's word ({said}); the server's clock stands: day {:.4}, timescale {}", self.reading(now), self.scale));
        }
        vec![self.time_out(To::One(id), now, "sync")]
    }

    /// (r976) Every trip is the party's, decided by travel.rs: an engine's own fast travel then moves no clock (`SK_CLOCK_TRAVEL_SERVER`).
    pub fn set_party_travel(&mut self, on: bool) {
        self.travel_server = on && travel_server_on();
    }

    /// (r851) The server's sky over a place now (weather.rs); a script's forced weather while one is.
    pub fn sky_at(&self, space: u32, x: f32, y: f32, now: f64) -> Option<sk_sim::ai::conditions::SkyState> {
        self.sky_hours(space, x, y, self.reading(now) * 24.0)
    }
    fn sky_hours(&self, space: u32, x: f32, y: f32, hours: f64) -> Option<sk_sim::ai::conditions::SkyState> {
        let d = crate::weather::data();
        if let Some(w) = self.forced_weather {
            return Some(d.forced(w));
        }
        d.sky(space, d.region(space, x, y), hours, &|_| None)
    }
    /// (r893, `SK_EXTERIOR_DETECTION`) The sky's light over a place now, for detection outdoors (weather.rs `exterior_sky`): by the
    /// server's clock and its weather (a script's forced weather while one is). Err: the clock is not running yet, or what the data lacks.
    pub fn exterior_sky(&self, space: u32, x: f32, y: f32, now: f64) -> Result<sk_sim::ai::detection::ExteriorSky, String> {
        if !self.seeded {
            return Err("the world clock (not seeded yet)".into());
        }
        crate::weather::data().exterior_sky(space, x, y, self.reading(now) * 24.0, self.forced_weather)
    }
    /// (r851) The party's sky for the conditions: over the first member outdoors; with all of them inside, the sky last seen (the engine's
    /// does not move on without a climate). None: not seeded, nobody was outdoors yet (then over Whiterun's plains of `fallback`).
    pub fn party_sky(&mut self, now: f64) -> Option<sk_sim::ai::conditions::SkyState> {
        if !self.server_weather || !self.seeded {
            return None;
        }
        if let Some((sp, x, y)) = self.seen.values().find(|s| s.space != 0 && now - s.at < STATE_STALE).map(|s| (s.space, s.x as f32, s.y as f32)) {
            self.party_sky = self.sky_at(sp, x, y, now);
        } else if self.party_sky.is_none() {
            self.party_sky = self.sky_at(0x3C, 0.0, 0.0, now);
        }
        self.party_sky
    }
    /// (r851) A script's Weather.ForceActive / SetActive (its weather) or ReleaseOverride (None).
    pub fn force_weather(&mut self, w: Option<u32>) {
        self.forced_weather = w;
        self.beat = f64::NEG_INFINITY; // (r976: told to every game in the next pass)
    }

    /// `SK_SERVER_WEATHER=0` only (before r851): the weather authority of `space` is the world host while it is there, else the first game
    /// that was; others are told theirs.
    fn weather_from(&mut self, sender: u16, host: bool, space: u32, reported: u32, now: f64) -> Vec<Out> {
        let seen = &self.seen;
        let valid = |id: u16| seen.get(&id).is_some_and(|s| s.space == space && now - s.at < STATE_STALE);
        let cur = self.weather.get(&space).map(|w| w.by);
        let authority = match cur {
            Some(c) if c == sender => true,
            Some(c) if valid(c) && !host => false,
            _ => true, // nobody valid is there, or the world host is
        };
        let mut outs = Vec::new();
        if authority {
            if reported != 0 {
                let changed = self.weather.get(&space).is_none_or(|w| w.form != reported);
                if changed {
                    self.log.push(format!("clock: weather in {space:08X} is {reported:08X} (decided by #{sender})"));
                }
                self.weather.insert(space, Weather { form: reported, by: sender });
                if changed {
                    outs.push(Out { to: To::AllBut(sender), name: "weather", payload: format!("{space:08X} {reported:08X}") });
                }
            }
        } else if let Some(w) = self.weather.get(&space) {
            // (always, matching or not: a follower that stops hearing it lets go of the weather it was given, see Clock.cpp)
            outs.push(Out { to: To::One(sender), name: "weather", payload: format!("{space:08X} {:08X}", w.form) });
        }
        outs
    }

    fn on_scale(&mut self, sender: u16, host: bool, t: &[&str], now: f64) -> Vec<Out> {
        // A console or a mod changed the timescale in a game: refused, the host's too (SK_CLOCK_SCALE_SERVER=0: the world host's counts in
        // a campaign, never in a realm).
        let Some(v) = num(t.first().copied()) else { return Vec::new() };
        if self.scale_server && self.seeded {
            return self.refuse(sender, "scale", format!("timescale {v}"), now);
        }
        if self.realm || !host || !self.seeded || !(MIN_SCALE..=MAX_SCALE).contains(&v) || (v - self.scale).abs() < 0.01 {
            if !host && !self.realm {
                self.log.push(format!("clock: #{sender}'s timescale {v} is not the party's; its game is set back to {}", self.scale));
            }
            return if self.seeded { vec![self.time_out(To::One(sender), now, "sync")] } else { Vec::new() };
        }
        self.integrate(now);
        self.scale = v;
        self.save(now);
        self.log.push(format!("clock: the timescale is now {v} (set by the world host #{sender})"));
        vec![self.time_out(To::All, now, "scale")]
    }

    fn party(&self, who: &[Who]) -> Vec<u16> {
        who.iter().map(|w| w.id).collect()
    }

    fn name_of(who: &[Who], id: u16) -> String {
        who.iter().find(|w| w.id == id).map_or_else(|| format!("#{id}"), |w| w.name.clone())
    }

    fn deny(&mut self, to: u16, req: &str, why: &str, detail: &str) -> Vec<Out> {
        self.rests_refused += 1;
        self.log.push(format!("clock: rest {req} by #{to} refused: {why} {detail}"));
        vec![Out { to: To::One(to), name: "restdeny", payload: format!("{req} {why} {}", if detail.is_empty() { "-" } else { detail }) }]
    }

    fn on_rest(&mut self, sender: u16, t: &[&str], now: f64, who: &[Who]) -> Vec<Out> {
        let (Some(req), Some(kind), Some(hours)) = (t.first().copied().filter(|r| valid_req(r)), t.get(1).copied().filter(|k| matches!(*k, "wait" | "sleep")), num(t.get(2).copied())) else {
            return Vec::new();
        };
        if self.realm {
            return self.deny(sender, req, "realm", ""); // no player moves the realm's time
        }
        if !self.seeded {
            return self.deny(sender, req, "unseeded", "");
        }
        let hours = hours.clamp(1.0, MAX_REST_HOURS);
        if self.rest.is_some() {
            return self.deny(sender, req, "busy", "");
        }
        if now - self.last_rest < REST_COOLDOWN {
            return self.deny(sender, req, "cooldown", "");
        }
        let me = self.seen.get(&sender).cloned().unwrap_or_default();
        let apart: Vec<String> = who
            .iter()
            .filter(|w| w.id != sender)
            .filter(|w| !self.seen.get(&w.id).is_some_and(|s| now - s.at < STATE_STALE && s.together(&me)))
            .map(|w| w.name.clone())
            .collect();
        if !me.known() || !apart.is_empty() {
            let detail = if apart.is_empty() { "you".to_string() } else { apart.join(",") };
            return self.deny(sender, req, "apart", &detail);
        }
        let others: Vec<u16> = self.party(who).into_iter().filter(|&i| i != sender).collect();
        self.rest = Some(Rest { req: req.to_string(), by: sender, kind: kind.to_string(), hours, started: now, asked: others.clone(), yes: Vec::new() });
        let mut outs = Vec::new();
        let by = Self::name_of(who, sender);
        for o in &others {
            outs.push(Out { to: To::One(*o), name: "restask", payload: format!("{req} {} {kind} {hours} {ASK_SECS}", by.replace(' ', "_")) });
        }
        outs.extend(self.settle_rest(now, who));
        outs
    }

    fn on_restans(&mut self, sender: u16, t: &[&str], now: f64, who: &[Who]) -> Vec<Out> {
        let (Some(req), Some(ans)) = (t.first().copied(), t.get(1).copied()) else { return Vec::new() };
        let Some(r) = self.rest.as_mut().filter(|r| r.req == req && r.asked.contains(&sender)) else { return Vec::new() };
        if ans == "no" {
            let (by, req) = (r.by, r.req.clone());
            self.rest = None;
            let who_no = Self::name_of(who, sender);
            return self.deny(by, &req, "refused", &who_no.replace(' ', "_"));
        }
        if !r.yes.contains(&sender) {
            r.yes.push(sender);
        }
        self.settle_rest(now, who)
    }

    /// Grants the pending rest once everyone still here has agreed.
    fn settle_rest(&mut self, now: f64, who: &[Who]) -> Vec<Out> {
        let Some(r) = self.rest.as_ref() else { return Vec::new() };
        let here: Vec<u16> = who.iter().map(|w| w.id).collect();
        if !r.asked.iter().filter(|a| here.contains(a)).all(|a| r.yes.contains(a)) {
            return Vec::new();
        }
        let r = self.rest.take().unwrap();
        self.integrate(now);
        self.days += r.hours / 24.0;
        self.beat = f64::NEG_INFINITY;
        self.last_rest = now;
        self.rests += 1;
        self.seq += 1;
        self.save(now);
        self.log.push(format!("clock: the party {}s {} hours (asked by #{}): day {:.4}", r.kind, r.hours, r.by, self.days));
        vec![Out { to: To::All, name: "rested", payload: format!("{} {} {} {:.6} {} {}{}", r.req, r.kind, r.hours, self.days, self.scale, self.seq, self.tick_word(now)) }]
    }

    fn on_travel(&mut self, sender: u16, t: &[&str], now: f64) -> Vec<Out> {
        let (Some(_req), Some(hours)) = (t.first().copied().filter(|r| valid_req(r)), num(t.get(1).copied())) else { return Vec::new() };
        if !self.seeded {
            return Vec::new();
        }
        let rest: Vec<&str> = t.iter().skip(2).copied().collect();
        let mut outs = Vec::new();
        let hours = hours.clamp(0.0, MAX_REST_HOURS);
        // No game time passed: not a fast travel (the engine's end-of-travel event also fires for plain teleports). It moves no clock and the others
        // are not pulled after it; the sender just gets the party's time back.
        if hours <= 0.0 {
            return vec![self.time_out(To::One(sender), now, "travel")];
        }
        if self.travel_server && !self.realm {
            return self.refuse(sender, "travel", format!("its engine fast travelled {hours:.2} h"), now);
        }
        let first = self.last_travel.is_none_or(|l| now - l >= TRAVEL_WINDOW);
        if !self.realm && first {
            // advances the clock once for the party
            self.last_travel = Some(now);
            self.integrate(now);
            self.days += hours / 24.0;
            self.travels += 1;
            self.save(now);
            self.log.push(format!("clock: #{sender}'s fast travel moves the party's clock {hours:.1} h: day {:.4}", self.days));
            outs.push(self.time_out(To::All, now, "travel"));
        } else {
            // (a realm: the traveller's own clock is put back by the next sync; a second traveller: the clock moved already)
            outs.push(self.time_out(To::One(sender), now, "travel"));
        }
        if !self.realm && first {
            outs.push(Out { to: To::AllBut(sender), name: "travelled", payload: format!("{sender} {hours:.2} {}", rest.join(" ")) });
        }
        outs
    }

    /// The party's granted trip (travel.rs): the clock moves once by its hours, here, and everyone is told (`time ... travel`,
    /// which every game snaps to behind its loading screen or fade). A realm's clock never moves.
    pub fn jump(&mut self, hours: f64, now: f64, why: &'static str) -> Vec<Out> {
        if self.realm || !self.seeded || !hours.is_finite() || hours <= 0.0 {
            return Vec::new();
        }
        let hours = hours.min(48.0);
        self.integrate(now);
        self.days += hours / 24.0;
        self.beat = f64::NEG_INFINITY;
        self.last_travel = Some(now); // (a game's own engine fast travel report inside the window adds nothing)
        self.travels += 1;
        self.save(now);
        self.log.push(format!("clock: the party's {why} moves the clock {hours:.2} h: day {:.4}", self.days));
        vec![self.time_out(To::All, now, "travel")]
    }

    pub fn summary(&self, now: f64) -> String {
        format!(
            "{} day {:.4} (hour {:.2}) timescale {}, {} rests ({} refused), {} fast travels, weather in {} spaces",
            if self.realm { "realm clock" } else { "campaign clock" },
            self.reading(now),
            self.hour(now),
            self.scale,
            self.rests,
            self.rests_refused,
            self.travels,
            self.weather.len()
        )
    }
}

/// A ModEvent in this namespace as the games decode it (the server's own, so sender 0xFFFF-less: a plain broadcast).
pub fn encode(name: &str, payload: &str) -> Vec<u8> {
    crate::coop::encode_ns(NS, name, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(n: u16) -> Vec<Who> {
        (1..=n).map(|i| Who { id: i, name: format!("P{i}"), host: i == 1 }).collect()
    }

    /// A campaign's clock as the server starts it: on its own input, never a game's reading (r976).
    fn own(days: f64, now: f64) -> WorldClock {
        let mut c = WorldClock::open(None, false, now);
        assert!(c.seed_from_save(days, 20.0, now));
        c
    }

    fn state(c: &mut WorldClock, id: u16, days: f64, cell: u32, space: u32, weather: u32, now: f64, w: &[Who]) -> Vec<Out> {
        c.on_event(id, id == 1, "state", &format!("{days} 20 {space:X} {cell:X} {weather:X} 0 0"), now, w)
    }

    fn find<'a>(outs: &'a [Out], name: &str) -> Vec<&'a Out> {
        outs.iter().filter(|o| o.name == name).collect()
    }

    /// SK_CLOCK_OWN_CALENDAR=0
    #[test]
    fn a_campaign_is_seeded_by_the_world_host_only_and_a_joiner_gets_it() {
        let w = who(2);
        let mut c = WorldClock::open(None, false, 1000.0);
        c.host_days = true;
        assert!(!c.seeded());
        assert!(find(&state(&mut c, 2, 50.75, 7, 0, 0, 1000.0, &w), "time").is_empty(), "a joiner's clock never seeds it");
        assert!(!c.seeded());
        let outs = state(&mut c, 1, 12.5, 7, 0, 0, 1001.0, &w);
        assert!(c.seeded());
        assert_eq!(find(&outs, "time")[0].to, To::All);
        assert!(find(&outs, "time")[0].payload.starts_with("12.500000 20 "));
        // a late joiner is sent it
        let join = c.on_join(3, 1002.0);
        assert!(join[0].payload.starts_with("12.5") && join[0].to == To::One(3));
        // and its own, different, reading is answered with the party's
        let outs = state(&mut c, 2, 99.0, 7, 0, 0, 1003.0, &w);
        assert!(find(&outs, "time")[0].payload.starts_with("12.50"));
    }

    #[test]
    fn r874_the_start_saves_seed_the_clock_with_no_host_and_a_hosts_reading_is_then_ignored() {
        let mut c = WorldClock::open(None, false, 1000.0);
        assert!(c.seed_from_save(1.6, 20.0, 1000.0));
        assert!(c.seeded() && (c.reading(1000.0) - 1.6).abs() < 1e-9);
        // nobody host: a game's state is answered with the server's clock, and its own reading (and a host's) changes nothing
        let w = who(2);
        let outs = state(&mut c, 2, 9.0, 0xAA, 0, 0, 1000.5, &w);
        assert!(find(&outs, "time").iter().all(|o| o.payload.starts_with("1.6")), "{outs:?}");
        let outs = c.on_event(1, true, "state", "9.0 20 0 AA 0", 1000.6, &w);
        assert!(find(&outs, "time").iter().all(|o| o.payload.starts_with("1.6")), "{outs:?}");
        // it runs while somebody is in: 10 s at timescale 20 is 200 game s
        c.tick(1001.0, true, &w);
        for i in 1..=10 {
            c.tick(1001.0 + i as f64, true, &w);
        }
        assert!((c.reading(1011.0) - (1.6 + 200.0 / 86400.0)).abs() < 1e-6, "{}", c.reading(1011.0));
        // a wait is answered (not "unseeded"): a party of one is just granted
        let outs = c.on_event(1, false, "rest", "r1 wait 2", 1012.0, &who(1));
        assert!(!find(&outs, "rested").is_empty(), "{outs:?}");
        // a restored ledger clock or a realm is never re-seeded
        assert!(!c.seed_from_save(5.0, 20.0, 1013.0));
        assert!(!WorldClock::open(None, true, 0.0).seed_from_save(5.0, 20.0, 0.0));
        let mut d = WorldClock::open(None, false, 0.0);
        assert!(d.seed_from_save(3.0, 0.0, 0.0) && d.scale() == DEFAULT_SCALE);
    }

    #[test]
    fn the_clock_runs_only_while_somebody_is_in_and_game_time_follows_the_timescale() {
        let w = who(1);
        let mut c = own(10.0, 0.0);
        c.tick(0.0, true, &w); // (the first game is in)
        state(&mut c, 1, 10.0, 7, 0, 0, 0.0, &w);
        // 100 s at timescale 20 is 2000 game seconds
        for s in 1..=100 {
            c.tick(s as f64, true, &w);
        }
        let d = c.reading(100.0);
        assert!((d - (10.0 + 2000.0 / 86400.0)).abs() < 1e-6, "{d}");
        // nobody in: it stands still, however long the server stays up
        for s in 101..=200 {
            c.tick(s as f64, false, &w);
        }
        assert!((c.reading(200.0) - d).abs() < 1e-3, "{} vs {d}", c.reading(200.0));
        // a stalled server doesn't skip a long gap
        c.tick(5000.0, true, &w);
        assert!(c.reading(5000.0) - d < 0.01);
    }

    #[test]
    fn it_is_persisted_in_the_ledger_and_restored_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("sk-clock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ledger.txt");
        let w = who(1);
        let mut c = WorldClock::open(Some(path.clone()), false, 0.0);
        assert!(c.seed_from_save(33.25, 20.0, 0.0));
        state(&mut c, 1, 33.25, 7, 0, 0, 0.0, &w);
        for s in 1..=130 {
            c.tick(s as f64, true, &w); // (saved every 60 s)
        }
        let before = c.reading(130.0);
        drop(c);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.lines().filter(|l| l.starts_with("clock ")).count() >= 2, "{text}");
        // a restart a day later: a campaign's clock didn't run while the server was down
        let c2 = WorldClock::open(Some(path), false, 86400.0);
        assert!(c2.seeded());
        assert!((c2.reading(86400.0) - before).abs() < 0.01, "{} vs {before}", c2.reading(86400.0));
        assert_eq!(c2.scale(), 20.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_realm_has_its_own_continuous_clock_that_no_player_can_move() {
        let w = who(2);
        let mut c = WorldClock::open(None, true, 1000.0);
        assert!(c.seeded());
        assert!((c.reading(1000.0) - REALM_START_DAYS).abs() < 1e-9);
        // it runs with nobody in
        c.tick(1000.0 + 4320.0, false, &w); // 4320 s at 20x = 1 game day
        assert!((c.reading(1000.0 + 4320.0) - (REALM_START_DAYS + 1.0)).abs() < 1e-6);
        // a game's own reading never seeds or changes it
        let before = c.reading(5400.0);
        state(&mut c, 1, 5.0, 7, 0, 0, 5400.0, &w);
        assert!((c.reading(5400.0) - before).abs() < 1e-9);
        // wait and sleep are refused; the timescale is not the host's to change
        let outs = c.on_event(1, true, "rest", "r1 sleep 8", 5400.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r1 realm -");
        c.on_event(1, true, "scale", "60", 5401.0, &w);
        assert_eq!(c.scale(), 20.0);
        // and it carries on across a restart by the wall clock
        let dir = std::env::temp_dir().join(format!("sk-clock-realm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("ledger.txt");
        let c = WorldClock::open(Some(p.clone()), true, 0.0);
        drop(c);
        let c = WorldClock::open(Some(p), true, 4320.0);
        assert!((c.reading(4320.0) - (REALM_START_DAYS + 1.0)).abs() < 1e-6, "{}", c.reading(4320.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wait_is_a_party_action_asked_of_the_others_and_vetoed_by_one() {
        let w = who(3);
        let mut c = own(20.5, 0.0);
        for id in 1..=3 {
            state(&mut c, id, 20.5, 0xAA, 0, 0, 0.0, &w);
        }
        let d0 = c.reading(1.0);
        let outs = c.on_event(2, false, "rest", "r1 wait 6", 1.0, &w);
        let asks = find(&outs, "restask");
        assert_eq!(asks.len(), 2, "both others are asked");
        assert!(asks[0].payload.starts_with("r1 P2 wait 6"));
        assert!(find(&outs, "rested").is_empty());
        // one agrees, one refuses: vetoed
        assert!(c.on_event(1, true, "restans", "r1 yes", 2.0, &w).is_empty());
        let outs = c.on_event(3, false, "restans", "r1 no", 3.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r1 refused P3");
        assert_eq!(find(&outs, "restdeny")[0].to, To::One(2));
        assert!((c.reading(3.0) - d0).abs() < 0.01, "a vetoed rest moves nothing");
        // all agree: granted once, for everyone
        for id in 1..=3 {
            state(&mut c, id, 20.5, 0xAA, 0, 0, 20.0, &w);
        }
        let outs = c.on_event(1, true, "rest", "r2 sleep 8", 20.0, &w);
        assert_eq!(find(&outs, "restask").len(), 2);
        c.on_event(2, false, "restans", "r2 yes", 21.0, &w);
        let outs = c.on_event(3, false, "restans", "r2 yes", 22.0, &w);
        let rested = find(&outs, "rested");
        assert_eq!(rested.len(), 1);
        assert_eq!(rested[0].to, To::All);
        let got: f64 = rested[0].payload.split(' ').nth(3).unwrap().parse().unwrap();
        assert!((got - (20.5 + 8.0 / 24.0 + 22.0 * 20.0 / 86400.0)).abs() < 0.01, "{got}");
        assert_eq!(c.rests, 1);
        // an answer to nothing, or from one not asked, does nothing
        assert!(c.on_event(3, false, "restans", "r2 no", 23.0, &w).is_empty());
        // the next one waits out the cooldown
        let outs = c.on_event(2, false, "rest", "r3 wait 1", 25.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r3 cooldown -");
    }

    #[test]
    fn silence_counts_as_yes_and_a_party_of_one_just_rests() {
        let w = who(2);
        let mut c = own(5.0, 0.0);
        for id in 1..=2 {
            state(&mut c, id, 5.0, 0xAA, 0, 0, 0.0, &w);
        }
        c.on_event(1, true, "rest", "r1 wait 3", 1.0, &w);
        assert!(find(&c.tick(10.0, true, &w), "rested").is_empty());
        let outs = c.tick(1.0 + ASK_SECS + 0.1, true, &w);
        assert_eq!(find(&outs, "rested").len(), 1, "no answer within {ASK_SECS} s is consent");
        // alone: no ask
        let w1 = who(1);
        let mut c = own(5.0, 0.0);
        state(&mut c, 1, 5.0, 0xAA, 0, 0, 0.0, &w1);
        let outs = c.on_event(1, true, "rest", "r1 sleep 8", 1.0, &w1);
        assert!(find(&outs, "restask").is_empty());
        assert_eq!(find(&outs, "rested").len(), 1);
        // hours are capped at the Wait menu's 24
        let outs = c.on_event(1, true, "rest", "r9 wait 500", 100.0, &w1);
        assert_eq!(find(&outs, "rested")[0].payload.split(' ').nth(2), Some("24"));
    }

    #[test]
    fn a_wait_is_refused_when_the_party_is_apart() {
        let w = who(3);
        let mut c = own(5.0, 0.0);
        state(&mut c, 1, 5.0, 0xAA, 0, 0, 0.0, &w);
        state(&mut c, 2, 5.0, 0xAA, 0, 0, 0.0, &w);
        state(&mut c, 3, 5.0, 0xBB, 0, 0, 0.0, &w); // P3 is in another cell
        let outs = c.on_event(1, true, "rest", "r1 wait 4", 1.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r1 apart P3");
        // and one whose game has gone quiet counts as away
        state(&mut c, 3, 5.0, 0xAA, 0, 0, 1.0, &w);
        state(&mut c, 1, 5.0, 0xAA, 0, 0, 100.0, &w);
        state(&mut c, 2, 5.0, 0xAA, 0, 0, 100.0, &w);
        let outs = c.on_event(1, true, "rest", "r2 wait 4", 100.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r2 apart P3");
        // a second ask while one is open is busy
        state(&mut c, 3, 5.0, 0xAA, 0, 0, 100.0, &w);
        c.on_event(1, true, "rest", "r3 wait 4", 101.0, &w);
        let outs = c.on_event(2, false, "rest", "r4 wait 1", 102.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r4 busy -");
        // the asker leaving calls it off; a player leaving mid-ask no longer has to agree
        let _ = c.on_leave(1, 103.0, &who(3)[1..]);
    }

    #[test]
    fn a_player_leaving_mid_ask_does_not_hold_the_rest() {
        let w = who(3);
        let mut c = own(5.0, 0.0);
        for id in 1..=3 {
            state(&mut c, id, 5.0, 0xAA, 0, 0, 0.0, &w);
        }
        c.on_event(1, true, "rest", "r1 wait 2", 1.0, &w);
        c.on_event(2, false, "restans", "r1 yes", 2.0, &w);
        let left: Vec<Who> = w.iter().filter(|x| x.id != 3).cloned().collect();
        let outs = c.on_leave(3, 3.0, &left);
        assert_eq!(find(&outs, "rested").len(), 1);
    }

    /// Without party travel (--no-party-travel), or SK_CLOCK_TRAVEL_SERVER=0
    #[test]
    fn a_fast_travel_moves_the_clock_once_for_the_party_and_is_told_to_the_others() {
        let w = who(3);
        let mut c = own(8.0, 0.0);
        for id in 1..=3 {
            state(&mut c, id, 8.0, 0xAA, 0, 0, 0.0, &w);
        }
        let outs = c.on_event(2, false, "travel", "t1 5.5 3C 1234 10 20 30", 1.0, &w);
        assert_eq!(find(&outs, "time")[0].to, To::All);
        let d: f64 = find(&outs, "time")[0].payload.split(' ').next().unwrap().parse().unwrap();
        assert!((d - (8.0 + 5.5 / 24.0)).abs() < 0.01, "{d}");
        assert_eq!(find(&outs, "travelled")[0].to, To::AllBut(2));
        assert_eq!(find(&outs, "travelled")[0].payload, "2 5.50 3C 1234 10 20 30");
        // another player's travel at the same moment adds nothing
        let outs = c.on_event(3, false, "travel", "t2 6 3C 1234 10 20 30", 5.0, &w);
        let d2: f64 = find(&outs, "time")[0].payload.split(' ').next().unwrap().parse().unwrap();
        assert!((d2 - d).abs() < 0.01, "{d2} vs {d}");
        assert_eq!(c.travels, 1);
    }

    #[test]
    fn a_zero_hour_travel_is_not_a_fast_travel() {
        let w = who(3);
        let mut c = own(8.0, 0.0);
        for id in 1..=3 {
            state(&mut c, id, 8.0, 0xAA, 0, 0, 0.0, &w);
        }
        let outs = c.on_event(2, false, "travel", "t1 0.000 3C 1234 10 20 30", 1.0, &w);
        assert!(find(&outs, "travelled").is_empty());
        assert_eq!(find(&outs, "time")[0].to, To::One(2));
        assert_eq!(c.travels, 0);
        // and it doesn't use up the window: a real travel right after still moves the clock
        let outs = c.on_event(3, false, "travel", "t2 2 3C 1234 10 20 30", 1.5, &w);
        assert_eq!(find(&outs, "time")[0].to, To::All);
        assert_eq!(c.travels, 1);
    }

    /// SK_CLOCK_SCALE_SERVER=0
    #[test]
    fn only_the_world_hosts_timescale_counts_and_others_are_set_back() {
        let w = who(2);
        let mut c = own(8.0, 0.0);
        c.scale_server = false;
        state(&mut c, 1, 8.0, 0xAA, 0, 0, 0.0, &w);
        let outs = c.on_event(2, false, "scale", "1", 1.0, &w);
        assert_eq!(c.scale(), 20.0);
        assert_eq!(find(&outs, "time")[0].to, To::One(2));
        let outs = c.on_event(1, true, "scale", "30", 2.0, &w);
        assert_eq!(c.scale(), 30.0);
        assert_eq!(find(&outs, "time")[0].to, To::All);
        assert!(find(&outs, "time")[0].payload.contains(" 30 "));
        c.on_event(1, true, "scale", "9999", 3.0, &w);
        assert_eq!(c.scale(), 30.0, "out of range is ignored");
    }

    #[test]
    fn r851_the_weather_is_the_servers_for_every_game_alike() {
        let w = who(3);
        let mut c = own(8.0, 0.0);
        c.server_weather = true;
        // the host reports its own sky: it is told the server's like everyone, and the same one
        let a = state(&mut c, 1, 8.0, 0xAA, 0x3C, 0x100, 0.0, &w);
        let b = state(&mut c, 2, 8.0, 0xBB, 0x3C, 0x200, 1.0, &w);
        let (a, b) = (find(&a, "weather"), find(&b, "weather"));
        assert_eq!((a.len(), b.len(), &a[0].to, &b[0].to), (1, 1, &To::One(1), &To::One(2)));
        assert_eq!(a[0].payload, b[0].payload);
        assert!(!a[0].payload.ends_with("00000100") && !a[0].payload.ends_with("00000200"), "no game's: {}", a[0].payload);
        // the conditions read the same sky; a script's weather holds over it until released
        let sky = c.party_sky(1.0).unwrap();
        assert!(a[0].payload.ends_with(&format!("{:08X}", sky.current)));
        c.force_weather(Some(0x10E1F2));
        assert_eq!(find(&state(&mut c, 1, 8.0, 0xAA, 0x3C, 0x100, 2.0, &w), "weather")[0].payload, "0000003C 0010E1F2");
        c.force_weather(None);
        assert!(state(&mut c, 3, 8.0, 0xCC, 0, 0x500, 3.0, &w).iter().all(|o| o.name != "weather"), "no sky inside");
    }

    /// SK_SERVER_WEATHER=0
    #[test]
    fn weather_is_decided_by_the_host_in_a_space_and_applied_by_the_others() {
        let w = who(3);
        let ws = 0x3C;
        let mut c = own(8.0, 0.0);
        c.server_weather = false;
        state(&mut c, 1, 8.0, 0xAA, ws, 0x100, 0.0, &w);
        // P2 is in the same space with a different weather: told the host's
        let outs = state(&mut c, 2, 8.0, 0xBB, ws, 0x200, 1.0, &w);
        assert_eq!(find(&outs, "weather")[0].payload, "0000003C 00000100");
        assert_eq!(find(&outs, "weather")[0].to, To::One(2));
        // ... and again while it matches (so a follower knows it is still one)
        let outs = state(&mut c, 2, 8.0, 0xBB, ws, 0x100, 1.5, &w);
        assert_eq!(find(&outs, "weather").len(), 1);
        // the host's weather changes: pushed to the others
        let outs = state(&mut c, 1, 8.0, 0xAA, ws, 0x300, 2.0, &w);
        assert_eq!(find(&outs, "weather")[0].to, To::AllBut(1));
        assert_eq!(find(&outs, "weather")[0].payload, "0000003C 00000300");
        // P2's own report doesn't change it (not the authority)
        let outs = state(&mut c, 2, 8.0, 0xBB, ws, 0x400, 3.0, &w);
        assert_eq!(find(&outs, "weather")[0].payload, "0000003C 00000300");
        // an interior has no weather at all
        let outs = state(&mut c, 3, 8.0, 0xCC, 0, 0x500, 3.0, &w);
        assert!(find(&outs, "weather").is_empty());
        // the host goes elsewhere (space 0x50): P2 becomes the authority of the first space after the host has gone quiet
        state(&mut c, 1, 8.0, 0xDD, 0x50, 0x600, 30.0, &w);
        let outs = state(&mut c, 2, 8.0, 0xBB, ws, 0x400, 31.0, &w);
        assert_eq!(find(&outs, "weather")[0].to, To::AllBut(2), "P2 decides now, the host being away");
        assert_eq!(find(&outs, "weather")[0].payload, "0000003C 00000400");
        let join = c.on_join(3, 32.0);
        assert!(join.iter().any(|o| o.name == "weather" && o.payload == "0000003C 00000400"));
        assert!(join.iter().any(|o| o.name == "weather" && o.payload == "00000050 00000600"));
    }

    #[test]
    fn together_outdoors_means_near_in_one_worldspace_and_indoors_the_same_cell() {
        let w = who(3);
        let mut c = own(5.0, 0.0);
        let st = |c: &mut WorldClock, id: u16, space: u32, cell: u32, x: f64| c.on_event(id, id == 1, "state", &format!("5.0 20 {space:X} {cell:X} 0 {x} 0"), 0.0, &w);
        st(&mut c, 1, 0x3C, 0, 1000.0);
        st(&mut c, 2, 0x3C, 0, 5000.0); // 4000 away outdoors
        st(&mut c, 3, 0x3C, 0, 90000.0); // 89000 away
        let outs = c.on_event(1, true, "rest", "r1 wait 2", 1.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r1 apart P3");
        st(&mut c, 3, 0x3C, 0, 3000.0);
        let outs = c.on_event(1, true, "rest", "r2 wait 2", 2.0, &w);
        assert_eq!(find(&outs, "restask").len(), 2, "near in one worldspace: together");
        // one inside a house, the others outside: apart
        let mut c = own(5.0, 0.0);
        st(&mut c, 1, 0x3C, 0, 1000.0);
        st(&mut c, 2, 0, 0x99, 0.0);
        st(&mut c, 3, 0x3C, 0, 1000.0);
        let outs = c.on_event(1, true, "rest", "r1 wait 2", 1.0, &w);
        assert_eq!(find(&outs, "restdeny")[0].payload, "r1 apart P2");
    }

    #[test]
    fn bad_input_is_ignored() {
        let w = who(1);
        let mut c = WorldClock::open(None, false, 0.0);
        assert!(c.on_event(1, true, "state", "nonsense", 0.0, &w).is_empty());
        assert!(c.on_event(1, true, "rest", "r1 nap 3", 0.0, &w).is_empty());
        assert!(c.on_event(1, true, "rest", "bad/req wait 3", 0.0, &w).is_empty());
        assert!(c.on_event(1, true, "state", "NaN 20 0 0 0", 0.0, &w).is_empty());
        assert!(!c.seeded());
    }

    #[test]
    fn r976_no_game_starts_the_clock_or_says_how_fast_it_runs() {
        assert!(!host_heard(true, 1, 1) && host_heard(false, 1, 1) && !host_heard(false, 2, 1), "the host is a game like any other");
        let w = who(3);
        let mut c = WorldClock::open(None, false, 0.0);
        c.host_days = false;
        assert!(state(&mut c, 1, 12.5, 7, 0, 0, 0.0, &w).is_empty() && !c.seeded(), "the host's reading starts nothing");
        assert!(c.seed_with(NEW_GAME_DAYS, DEFAULT_SCALE, 0.0, "the new game's calendar"));
        assert!((c.hour(0.0) - 8.0).abs() < 1e-9);
        c.scale_server = true;
        for (id, host) in [(1, true), (2, false)] {
            for _ in 0..2 {
                let outs = c.on_event(id, host, "scale", "60", 1.0, &w);
                assert_eq!(outs.len(), 1, "{outs:?}");
                assert_eq!((outs[0].name, &outs[0].to), ("time", &To::One(id)), "that game alone is answered");
                assert_eq!(outs[0].payload.split(' ').nth(1), Some("20"), "with the server's timescale");
            }
            assert_eq!(c.refused[&(id, "scale")], 2);
            assert_eq!(c.log.iter().filter(|l| l.starts_with(&format!("strict: REFUSED clock scale from #{id}: "))).count(), 1, "said once, counted always: {:?}", c.log);
        }
        assert_eq!(c.scale(), 20.0);
    }

    #[test]
    fn r976_with_party_travel_a_games_own_fast_travel_moves_nobodys_time() {
        let w = who(3);
        let mut c = own(8.0, 0.0);
        c.travel_server = true;
        let outs = c.on_event(1, true, "travel", "t1 5.5 3C 1234 10 20 30", 1.0, &w);
        assert_eq!(outs.len(), 1, "nobody is told to follow: {outs:?}");
        assert_eq!((outs[0].name, &outs[0].to), ("time", &To::One(1)));
        assert!((c.reading(1.0) - 8.0).abs() < 1e-3 && c.travels == 0);
        // the party's granted trip (travel.rs) still does, once, for everyone
        let outs = c.jump(5.5, 2.0, "travel");
        assert_eq!(find(&outs, "time")[0].to, To::All);
        assert!((c.reading(2.0) - (8.0 + 5.5 / 24.0)).abs() < 1e-3);
    }

    #[test]
    fn r976_a_story_scripts_hour_is_the_partys_clock() {
        let mut c = own(1.0 + 8.4 / 24.0, 0.0);
        c.script_time = true;
        let outs = c.script_global(GAME_HOUR, 7.0, 1.0);
        assert_eq!((outs.len(), outs[0].name, &outs[0].to), (1, "time", &To::All));
        assert!((c.reading(1.0) - (1.0 + 7.0 / 24.0)).abs() < 1e-9, "the same day, its hour: {}", c.reading(1.0));
        assert_eq!(c.script_global(TIME_SCALE, 10.0, 1.0).len(), 1);
        assert_eq!(c.scale(), 10.0);
        assert!(c.script_global(GAME_HOUR, 25.0, 1.0).is_empty() && c.script_global(0x12345, 3.0, 1.0).is_empty());
        c.script_time = false;
        assert!(c.script_global(GAME_HOUR, 3.0, 1.0).is_empty(), "off");
        let mut r = WorldClock::open(None, true, 0.0);
        r.script_time = true;
        assert!(r.script_global(GAME_HOUR, 3.0, 1.0).is_empty(), "a realm's clock is its own");
    }

    /// Three games side by side on Whiterun's plains, each saying its place every 5 s (not in step): the seconds in which not all of them
    /// had been told the same weather, and the changes seen, over `secs`.
    fn split_seconds(same_beat: bool, secs: i32) -> (usize, usize) {
        let w = who(3);
        let mut c = own(8.0, 0.0);
        (c.server_weather, c.same_beat) = (true, same_beat);
        let mut shown: BTreeMap<u16, String> = BTreeMap::new();
        let (mut split, mut changes) = (0, 0);
        for s in 0..secs {
            let now = s as f64;
            let mut outs = c.tick(now, true, &w);
            for id in 1..=3u16 {
                if s % 5 == id as i32 {
                    outs.extend(state(&mut c, id, 8.0, 0, 0x3C, 0x100, now + 0.3, &w));
                }
            }
            for o in outs.iter().filter(|o| o.name == "weather") {
                let To::One(id) = o.to else { panic!("{o:?}") };
                changes += shown.insert(id, o.payload.clone()).is_some_and(|was| was != o.payload) as usize;
            }
            split += (shown.len() == 3 && shown.values().any(|v| *v != shown[&1])) as usize;
        }
        (split, changes)
    }

    #[test]
    fn r976_a_change_of_weather_reaches_every_game_in_the_same_pass() {
        let (split, changes) = split_seconds(true, 40_000);
        assert!(changes >= 9 && changes % 3 == 0, "{changes}");
        assert_eq!(split, 0, "no second with two skies");
        // SK_WEATHER_BEAT=0: each learns it at its own next `state`
        let (split, changes) = split_seconds(false, 40_000);
        assert!(changes >= 9 && split > 0, "{changes} {split}");
    }

    #[test]
    fn r976_a_script_or_a_rest_changes_the_sky_for_all_at_once_and_a_joiner_is_told_it() {
        let w = who(3);
        let mut c = own(8.0, 0.0);
        (c.server_weather, c.same_beat) = (true, true);
        c.tick(0.0, true, &w);
        for id in 1..=2 {
            state(&mut c, id, 8.0, 0, 0x3C, 0, 0.1, &w);
        }
        c.force_weather(Some(0x10E1F2));
        let outs = c.tick(0.12, true, &w);
        assert_eq!(find(&outs, "weather").iter().map(|o| (o.to.clone(), o.payload.as_str())).collect::<Vec<_>>(), [(To::One(1), "0000003C 0010E1F2"), (To::One(2), "0000003C 0010E1F2")]);
        // a joiner, before its game said a word: the party's sky, not one some game once reported
        let join = c.on_join(3, 0.2);
        assert_eq!(find(&join, "weather").iter().map(|o| o.payload.as_str()).collect::<Vec<_>>(), ["0000003C 0010E1F2"]);
        c.force_weather(None);
        let outs = c.tick(0.22, true, &w);
        assert_eq!(find(&outs, "weather").len(), 2, "let go of: the climate's own again, for both");
        assert!(find(&outs, "weather").iter().all(|o| !o.payload.ends_with("0010E1F2")));
    }
}
