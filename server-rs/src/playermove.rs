//! (r657) The story's move of "the player" is an EVENT the server holds for each game until that game's player is reported at its own
//! spot (docs/design/delivery.md: an event is held until it applies; never a bare one-shot).
//!
//! Leg 14 on builds 417 and 420 (batch-1211-1137/bd30cd47-2, batch-1212-0208/061b11ea): the seed kit's `server moveto 00000014
//! 00046124` (story.rs `place`, sent per party slot by main.rs `story_outcome_run`) went to the world host's game while that game was
//! between two connections (the server's passes stalled 4-6 s, longer than ENet's 3 s peer timeout: every game reconnected). The resume
//! outbox sent it again WRAPPED (`shieldkin.replay r`), and a game with `[Experimental] Delivery=0` (the gym's) drops every wrapped
//! message (client Net.cpp: only the Delivery gate unwraps them). Nobody checked that the move landed: the host's bot stood 14,419
//! units away for 17 minutes. The move as a held event closes it on the server: each game's own copy is re-sent (a fresh command, not
//! a wrapper) while its player is not reported there, at an interval, bounded, and one line per game says how it ended:
//!   `story: player move to <marker>: #N arrived after S s` / `... #N re-sent (k)` / `... #N NOT ARRIVED after S s`.
//!
//! Arrival is judged on the game's own pose (main.rs POSE): in the destination's space, within `ARRIVE_XY` of the marker or of its own
//! spot in the plane, and within `ARRIVE_Z` in height. The height is loose on purpose: markers float above the floor (00046124 is at
//! z -16 over a porch floor at about -200; 000162C4 at 36378.6 over a floor at about 36205), and every game's engine drops the player
//! onto the floor below (the client's own 3D check of 96 units is why both guests logged `never arrived` though they stood there).
//!
//! A re-send waits for a pose the game sent at least `POSE_AFTER_SEND` after the last send (a game busy loading the destination is not
//! moved again), and for a game that can take commands (connected, its host-puppet answer given). A game that resumes is due at once.
//! SK_PLAYER_MOVE_HOLD=0: off, the one-shot send as before (no tracking, no re-send, no lines).

use std::collections::BTreeMap;

/// Seconds between two sends of one game's move while its player is not there.
pub const RESEND_S: f64 = 5.0;
/// At most this many re-sends per game and move.
pub const MAX_RESENDS: u32 = 4;
/// A move not reported arrived this long after it was issued is given up (one `NOT ARRIVED` line).
pub const GIVE_UP_S: f64 = 45.0;
/// A re-send needs a pose sent this long after the last send (the game is in the world, not loading).
pub const POSE_AFTER_SEND: f64 = 2.0;
/// Arrival: in the plane, within this of the marker or of the game's own spot ...
pub const ARRIVE_XY: f32 = 192.0;
/// ... and within this in height.
pub const ARRIVE_Z: f32 = 320.0;

pub fn on() -> bool {
    std::env::var("SK_PLAYER_MOVE_HOLD").map_or(true, |v| v != "0")
}

/// One game's held move: where (the marker, its space and place, the game's own spot), what it was sent (re-encoded with a fresh
/// command number on a re-send: `T` is the caller's command type), and how it went.
#[derive(Clone, Debug)]
pub struct Held<T> {
    pub marker: u32,
    pub space: u32,
    pub at: [f32; 3],
    pub spot: [f32; 3],
    pub calls: Vec<T>,
    pub issued: f64,
    pub last_sent: f64,
    pub resends: u32,
    /// the game's latest pose time (the server's clock), if any since the issue
    pub posed: Option<f64>,
}

/// What `tick` asks of the caller.
#[derive(Clone, Debug, PartialEq)]
pub enum Act<T> {
    /// send these calls to game `id` again (the caller encodes and sends them)
    Resend(u16, Vec<T>),
}

pub struct Moves<T> {
    held: BTreeMap<u16, Held<T>>,
    pub arrived: u64,
    pub resent: u64,
    pub not_arrived: u64,
}

impl<T> Default for Moves<T> {
    fn default() -> Self {
        Moves { held: BTreeMap::new(), arrived: 0, resent: 0, not_arrived: 0 }
    }
}

/// Whether `pos` in `space` is at `marker`'s place or the game's own `spot` (see the module's comment).
pub fn arrived_at(space: u32, pos: [f32; 3], dest: u32, at: [f32; 3], spot: [f32; 3]) -> bool {
    if space != dest {
        return false;
    }
    let near = |p: [f32; 3]| {
        let (dx, dy, dz) = (pos[0] - p[0], pos[1] - p[1], pos[2] - p[2]);
        dx * dx + dy * dy <= ARRIVE_XY * ARRIVE_XY && dz.abs() <= ARRIVE_Z
    };
    near(at) || near(spot)
}

impl<T: Clone> Moves<T> {
    /// The move of game `id`'s player to `marker` (in `space` at `at`; its own spot `spot`) was just sent as `calls` (or held for it):
    /// a later move replaces an earlier one (the latest move wins).
    pub fn issue(&mut self, id: u16, marker: u32, space: u32, at: [f32; 3], spot: [f32; 3], calls: Vec<T>, now: f64) {
        self.held.insert(id, Held { marker, space, at, spot, calls, issued: now, last_sent: now, resends: 0, posed: None });
    }

    /// Game `id` reported its player at `pos` in `space`: the arrival line when that is its held move's place.
    pub fn pose(&mut self, id: u16, space: u32, pos: [f32; 3], now: f64) -> Option<String> {
        let h = self.held.get_mut(&id)?;
        h.posed = Some(now);
        if !arrived_at(space, pos, h.space, h.at, h.spot) {
            return None;
        }
        let h = self.held.remove(&id)?;
        self.arrived += 1;
        Some(format!(
            "story: player move to {:08X}: #{id} arrived after {:.1} s{}",
            h.marker,
            now - h.issued,
            if h.resends > 0 { format!(" ({} re-send(s))", h.resends) } else { String::new() }
        ))
    }

    /// Game `id` came back on a new connection (or from away): its held move is due again at once (whatever went to the old
    /// connection, its outbox's replay included, may never have been applied).
    pub fn resumed(&mut self, id: u16) {
        if let Some(h) = self.held.get_mut(&id) {
            h.last_sent = f64::NEG_INFINITY;
            h.posed = None;
        }
    }

    /// Game `id` left for good: nothing to hold for it.
    pub fn forget(&mut self, id: u16) {
        self.held.remove(&id);
    }

    /// Each server pass: the re-sends due (for games `ready` says can take a command now) and the lines to print. A game given up is
    /// dropped with its `NOT ARRIVED` line.
    pub fn tick(&mut self, now: f64, ready: impl Fn(u16) -> bool) -> (Vec<Act<T>>, Vec<String>) {
        let (mut acts, mut lines) = (Vec::new(), Vec::new());
        let mut gone = Vec::new();
        for (&id, h) in self.held.iter_mut() {
            if now - h.issued >= GIVE_UP_S {
                lines.push(format!("story: player move to {:08X}: #{id} NOT ARRIVED after {:.1} s ({} re-send(s))", h.marker, now - h.issued, h.resends));
                gone.push(id);
                continue;
            }
            let due = now - h.last_sent >= RESEND_S || h.last_sent == f64::NEG_INFINITY;
            let in_world = h.posed.is_some_and(|t| h.last_sent == f64::NEG_INFINITY || t >= h.last_sent + POSE_AFTER_SEND);
            if h.resends < MAX_RESENDS && due && in_world && ready(id) {
                h.resends += 1;
                h.last_sent = now;
                lines.push(format!("story: player move to {:08X}: #{id} re-sent ({})", h.marker, h.resends));
                acts.push(Act::Resend(id, h.calls.clone()));
            }
        }
        for id in gone {
            self.held.remove(&id);
            self.not_arrived += 1;
        }
        self.resent += acts.len() as u64;
        (acts, lines)
    }

    pub fn pending(&self, id: u16) -> bool {
        self.held.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKER: u32 = 0x0004_6124;
    const WHITERUN_DR: u32 = 0x0004_6033; // the marker's space as the games report it (catalogue: cell 00046034 in 00046033)
    const TAMRIEL: u32 = 0x3C;
    const AT: [f32; 3] = [29184.0, 2672.0, -16.0];

    /// A fake game as the gym's are: `[Experimental] Delivery=0` (an outbox replay is a wrapper it drops), a connection that may be
    /// lost, and an engine whose MoveTo drops the player onto the floor below a floating marker (z -191 for 00046124).
    struct Game {
        id: u16,
        connected: bool,
        space: u32,
        pos: [f32; 3],
        /// a game in another space applies a move after a load of this many seconds
        load_s: f64,
        landing: Option<(f64, [f32; 3])>,
        applied: u32,
    }

    impl Game {
        fn new(id: u16, space: u32, pos: [f32; 3]) -> Game {
            Game { id, connected: true, space, pos, load_s: 0.0, landing: None, applied: 0 }
        }
        /// A plain (not wrapped) MoveTo + spot that reached the game.
        fn receive(&mut self, spot: [f32; 3], now: f64) {
            if !self.connected {
                return; // (sent into a connection the game had already lost)
            }
            self.applied += 1;
            let floor = [spot[0], spot[1], spot[2] - 175.0];
            self.landing = Some((now + self.load_s, floor));
        }
        fn step(&mut self, now: f64) {
            if let Some((t, p)) = self.landing.filter(|(t, _)| now >= *t) {
                let _ = t;
                self.space = WHITERUN_DR;
                self.pos = p;
                self.landing = None;
            }
        }
    }

    fn spot(id: u16) -> [f32; 3] {
        let d = match id {
            1 => [0.0, 0.0, 0.0],
            2 => [30.0, 52.0, 0.0],
            _ => [60.0, 0.0, 0.0],
        };
        [AT[0] + d[0], AT[1] + d[1], AT[2] + d[2]]
    }

    /// Leg 14's start in three fake games: (a) the host (#2) is between connections when the move is issued (its copy and the
    /// outbox's wrapped replay are lost; it resumes 2 s later), (b) Bjorn (#3) receives it and lands 175 below the floating marker
    /// (the client's own check says `never arrived`), (c) Freya (#1) is in another worldspace and arrives after a 3 s load.
    /// Returns every game's final place and the lines.
    fn leg14(hold: bool) -> (Vec<(u16, u32, [f32; 3])>, Vec<String>) {
        let mut games = vec![Game::new(1, TAMRIEL, [52402.0, -36645.0, 23326.0]), Game::new(2, WHITERUN_DR, [21316.0, -7566.0, -3782.0]), Game::new(3, WHITERUN_DR, [31843.0, 4295.0, -205.0])];
        games[0].load_s = 3.0;
        games[1].connected = false; // (a) its old connection is dead; the server has not noticed yet
        let mut m: Moves<[f32; 3]> = Moves::default();
        let mut lines = Vec::new();
        let t0 = 100.0;
        for g in games.iter_mut() {
            g.receive(spot(g.id), t0);
            if hold {
                m.issue(g.id, MARKER, WHITERUN_DR, AT, spot(g.id), vec![spot(g.id)], t0);
            }
        }
        let mut now = t0;
        while now < t0 + 60.0 {
            now += 0.1;
            if (now - (t0 + 2.0)).abs() < 0.05 {
                games[1].connected = true; // resumed on a new connection: the outbox's wrapped replay is dropped (Delivery=0)
                if hold {
                    m.resumed(2);
                }
            }
            for g in games.iter_mut() {
                g.step(now);
                if g.connected && hold {
                    if let Some(l) = m.pose(g.id, g.space, g.pos, now) {
                        lines.push(l);
                    }
                }
            }
            if hold {
                let connected: Vec<u16> = games.iter().filter(|g| g.connected).map(|g| g.id).collect();
                let (acts, ls) = m.tick(now, |id| connected.contains(&id));
                lines.extend(ls);
                for Act::Resend(id, calls) in acts {
                    let g = games.iter_mut().find(|g| g.id == id).unwrap();
                    g.receive(calls[0], now);
                }
            }
        }
        (games.iter().map(|g| (g.id, g.space, g.pos)).collect(), lines)
    }

    #[test]
    fn every_game_ends_at_its_own_spot_and_each_arrival_is_logged() {
        let (end, lines) = leg14(true);
        for (id, space, pos) in &end {
            assert!(arrived_at(*space, *pos, WHITERUN_DR, AT, spot(*id)), "#{id} at {pos:?} in {space:08X}; {lines:?}");
        }
        for id in [1u16, 2, 3] {
            assert_eq!(lines.iter().filter(|l| l.contains(&format!("#{id} arrived after"))).count(), 1, "#{id}: {lines:?}");
        }
        // the host's copy was lost: it was re-sent once on its resume, and nobody else's was
        assert!(lines.iter().any(|l| l == "story: player move to 00046124: #2 re-sent (1)"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("#1 re-sent") || l.contains("#3 re-sent") || l.contains("NOT ARRIVED")), "{lines:?}");
    }

    #[test]
    fn with_the_switch_off_the_host_stays_where_it_was_as_in_the_gym() {
        let (end, lines) = leg14(false);
        assert!(lines.is_empty());
        let host = end.iter().find(|g| g.0 == 2).unwrap();
        assert_eq!(host.2, [21316.0, -7566.0, -3782.0], "the old outcome: the move sent into a lost connection never lands");
        // the other two landed (Bjorn 175 below the marker, which the client's own 96-unit check calls `never arrived`)
        assert!(end.iter().filter(|g| g.0 != 2).all(|g| arrived_at(g.1, g.2, WHITERUN_DR, AT, spot(g.0))));
    }

    #[test]
    fn a_game_that_never_gets_there_is_re_sent_a_bounded_number_of_times_then_named() {
        let mut m: Moves<u8> = Moves::default();
        m.issue(3, MARKER, WHITERUN_DR, AT, spot(3), vec![1], 0.0);
        let (mut sends, mut lines) = (0, Vec::new());
        let mut now = 0.0;
        while now < GIVE_UP_S + 5.0 {
            now += 0.5;
            assert!(m.pose(3, WHITERUN_DR, [31843.0, 4295.0, -205.0], now).is_none());
            let (a, l) = m.tick(now, |_| true);
            sends += a.len();
            lines.extend(l);
        }
        assert_eq!(sends as u32, MAX_RESENDS);
        assert_eq!(lines.iter().filter(|l| l.contains("NOT ARRIVED after")).count(), 1, "{lines:?}");
        assert!(!m.pending(3));
        assert_eq!((m.resent, m.not_arrived), (MAX_RESENDS as u64, 1));
    }

    #[test]
    fn a_game_loading_the_destination_is_not_moved_again_and_a_waiting_puppet_waits() {
        let mut m: Moves<u8> = Moves::default();
        m.issue(1, MARKER, WHITERUN_DR, AT, AT, vec![1], 0.0);
        // no pose since the send (a load): nothing re-sent however long
        let (a, _) = m.tick(10.0, |_| true);
        assert!(a.is_empty());
        // in the world again but not ready (the host's caps answer pending): held
        m.pose(1, TAMRIEL, [0.0; 3], 10.5);
        assert!(m.tick(11.0, |_| false).0.is_empty());
        assert_eq!(m.tick(11.5, |_| true).0, vec![Act::Resend(1, vec![1])]);
    }

    #[test]
    fn the_judgement_is_in_the_destination_space_in_the_plane_with_a_loose_height() {
        // Bjorn on build 420: 4 units from 00046124 in the plane, 175 below it: there
        assert!(arrived_at(WHITERUN_DR, [29183.0, 2676.0, -191.0], WHITERUN_DR, AT, spot(3)));
        // leg 11 on build 418: 000162C4 at z 36378.6, the games at 36202..36215
        let m11 = [56368.2, -48511.4, 36378.6];
        assert!(arrived_at(TAMRIEL, [56324.0, -48483.0, 36202.0], TAMRIEL, m11, m11));
        // the same x, y in another space is not there; Bjorn before the move (3,100 away) is not there
        assert!(!arrived_at(TAMRIEL, AT, WHITERUN_DR, AT, AT));
        assert!(!arrived_at(WHITERUN_DR, [31843.0, 4295.0, -205.0], WHITERUN_DR, AT, spot(3)));
        // a later move replaces an earlier one
        let mut m: Moves<u8> = Moves::default();
        m.issue(2, MARKER, WHITERUN_DR, AT, AT, vec![1], 0.0);
        m.issue(2, 0x000162C4, TAMRIEL, m11, m11, vec![2], 1.0);
        assert!(m.pose(2, WHITERUN_DR, AT, 2.0).is_none());
        assert!(m.pose(2, TAMRIEL, m11, 2.5).unwrap().starts_with("story: player move to 000162C4: #2 arrived after 1.5 s"));
    }
}
