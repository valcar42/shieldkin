//! (r476) A quest's created actor that is a foe of the players on sight is the server's foe, and the server starts its fight.
//!
//! A created actor (an alias's Create Reference: a run-time FD reference the story's model made; each game's engine made its own
//! copy, under its own FF id, so no game can report it) has nobody to run it but the server. Before r476 the server took one as its
//! fight only when a script called `StartCombat(player)` on it (main.rs `story_foe`: MQ101 270's trophy-room prisoners). The keep's
//! fight at MQ101 368 has no such call: in the game the foes' own detection and aggression start it (MQ101EnemyScript's
//! `OnCombatStateChanged(akTarget == player)` sets 370, its `OnDeath` -> `SetStageOnDeadCount` 380; out/reports/r474), so nobody
//! ran it and the strict story waited for a report it refuses.
//!
//! The rule: a created actor of a running quest's alias that is enabled, alive and attacks the players on sight as the story has it
//! now (its record, the alias's factions (ALFC: the engine adds them while the alias holds it), the factions and Aggression a script
//! set, the faction reactions a script set: `fights::Data::hostile_live`) is the server's foe; its fight starts on the server's
//! detection: a player is in its space within detection's reach (`sk_sim::ai::detection::max_distance`, the engine's sneak range)
//! and in its line of sight (the engine's `RequestLOS`, `Sight::sees`: pick rays from its eye to the player's torso, head, feet
//! through the cell bank's collision, the story's open doors and gates and disabled references taken out); the nearest such player.
//! (r476: by distance alone the keep's Stormcloaks were taken at MQ101 365 through the keep's walls, 2200 units off, and 370 / 380
//! came before 368: the wrong order.) The server
//! then makes it (main.rs `story_foe`: a server NetId, every game a puppet), its scripts hear `OnCombatStateChanged(player, 1)` from
//! the fight's start (fights.rs `Out::Combat`) and `OnDeath` from the fight's kill. Still a stand-in for detection's full rule
//! (`calculate`: the score from light, sneak skill and noise, as simhost.rs `detect` runs it): light (the server's regions have the
//! cell lighting for the inn only), the players' sneaking and their skill: in reach and in sight is detected. The bodies are a stand-in
//! (`STANDIN_HEIGHT`), and a reference a script enabled that the plugin places disabled is not added to the sight world.
//!
//! `SK_CREATED_FOE_DETECT=0` is the off switch (the r474 gap: only a script's StartCombat makes a created actor the server's).
//! Determinism: the candidates come in ascending reference order and players in ascending id; no hash map decides an order.

use crate::fights::Live;

/// The flag (env): on unless "0".
pub const FLAG: &str = "SK_CREATED_FOE_DETECT";

pub fn on() -> bool {
    std::env::var(FLAG).map_or(true, |v| v != "0")
}

/// A created actor standing in the world now, as the story has it (story.rs `Story::created_standing`).
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    pub r: u32,
    pub quest: u32,
    pub alias: i32,
    pub base: u32,
    pub space: u32,
    pub pos: [f32; 3],
    pub exterior: bool,
    /// its factions (record overrides by script, plus its alias's factions), the Aggression a script set, the scripts' reactions
    pub live: Live,
}

/// Detection's reach in a space (the engine's sneak range, 0x1403CC200: fSneakMaxDistance, outdoors times fSneakExteriorDistanceMult).
pub fn reach(exterior: bool) -> f32 {
    sk_sim::ai::detection::max_distance(exterior, false, &sk_sim::ai::detection::ENGINE)
}

/// A start the rule decided: the foe, the player it saw (nearest; ties to the lower id) and how far.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub foe: Standing,
    pub player: u16,
    pub dist: f32,
}

/// The rule. `standing`: candidates in ascending `r`; `players`: (id, space, position); `hostile`: the on-sight rule for (base, live);
/// `sees`: whether the foe sees that player now (`Sight::sees`: the engine's RequestLOS through the cell's collision). Returns each
/// hostile candidate that sees a player within reach, in `standing`'s order, with the nearest player it sees (ties to the lower id).
pub fn seen(standing: &[Standing], players: &[(u16, u32, [f32; 3])], hostile: impl Fn(u32, &Live) -> bool, mut sees: impl FnMut(&Standing, [f32; 3]) -> bool) -> Vec<Seen> {
    let mut out = Vec::new();
    for s in standing {
        let r2 = reach(s.exterior).powi(2);
        // the players in its space within reach, nearest first (ties to the lower id): a total order, whatever order `players` came in
        let mut near: Vec<(f32, u16, [f32; 3])> = players.iter().filter(|p| p.1 == s.space).map(|p| (d2(p.2, s.pos), p.0, p.2)).filter(|x| x.0 <= r2).collect();
        if near.is_empty() || !hostile(s.base, &s.live) {
            continue;
        }
        near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        if let Some(&(d, player, _)) = near.iter().find(|x| sees(s, x.2)) {
            out.push(Seen { foe: s.clone(), player, dist: d.sqrt() });
        }
    }
    out
}

pub use crate::papyrus::host::{stands, Stands};

/// `papyrus::host::held_open` (the rule and its story) with the server's switch: `SK_SERVER_GATES` takes the verified panels out however they were placed.
pub fn held_open(m: &crate::papyrus::model::Model, placed: impl IntoIterator<Item = u32>) -> Vec<(u32, bool)> {
    crate::papyrus::host::held_open(m, placed, crate::regiongates::server_gates_on())
}

/// The stand-in body for a created actor and a player when the server has no bounds for it here: a Medium character of scale 1, 128
/// units tall (RequestLOS aims at its torso 64, head 109, feet 19; an NPC's eye is the player's eye height, 118: `eye_height`).
pub const STANDIN_HEIGHT: f32 = 128.0;

/// The server's sight for this rule: per space (an exterior: per 5 x 5 block of cells round the foe) a world of the cell bank's
/// collision (`CellWorld::from_cells`, as fights.rs `arena` builds its own), with the story's open doors and disabled references
/// taken out. Built when first asked; a world without collision (no bank, a cell the bank lacks) sees everything: the Open world, as
/// the fights' arena falls back to.
#[derive(Default)]
pub struct Sight {
    worlds: std::collections::BTreeMap<(u32, i32, i32), Option<SightWorld>>,
    /// (r1167) the places asked about since the last `let_go`
    asked: std::collections::BTreeSet<(u32, i32, i32)>,
    let_go_at: f64,
    /// (r990, SK_GROUND_OFF_TICK) the live server's builds of them (main.rs `go_live`)
    pub grounds: crate::groundbuilds::Grounds,
}

struct SightWorld {
    world: sk_sim::phys::CellWorld,
    /// the placed references of its cells (ascending, once each) and which of them are doors (their panels carry the form)
    placed: Vec<u32>,
    doors: std::collections::BTreeSet<u32>,
    /// what was taken out at the last sync (ascending)
    passes: Vec<(u32, Stands)>,
}

/// (r1167, 12-30) `SK_PLACES_LET_GO` (default on; 0: off, as before): what the server built for a place is let go once no player is there. Off, each
/// cell a foe ever looked from kept its 5 x 5 cells' collision (past `cellworld.rs`'s cache of 128, whose colliders it holds), and each interior
/// its detection room (detect.rs), for the life of the server: a session's memory grew with every new place (g12l's one sitting).
pub fn places_let_go_on() -> bool {
    std::env::var("SK_PLACES_LET_GO").map_or(true, |v| v.trim() != "0") // (r1167, 12-30) default on; 0: off
}
/// Seconds between two looks at what may go.
const LET_GO_EVERY: f64 = 30.0;
/// An exterior's sight stays while a player is within this many cells of it: a foe's reach is 5,250 units (`reach`), under two cells.
const LET_GO_CELLS: i32 = 4;

impl Sight {
    /// (r1167, SK_PLACES_LET_GO) Every 30 s: the sights nobody asked for since the last look, with no player near, go. Asked for again,
    /// one is built again as the first time. How many went.
    pub fn let_go(&mut self, now: f64, players: &[(u32, [f32; 3])]) -> usize {
        if now - self.let_go_at < LET_GO_EVERY {
            return 0;
        }
        self.let_go_at = now;
        let asked = std::mem::take(&mut self.asked);
        let near = |k: &(u32, i32, i32)| {
            players.iter().filter(|p| p.0 == k.0).any(|p| {
                let c = sk_sim::cellbank::CellKey::at(p.0, p.1);
                // (an interior's key is (space, 0, 0) whatever the place in it)
                (k.1, k.2) == (0, 0) || ((c.x - k.1).abs() <= LET_GO_CELLS && (c.y - k.2).abs() <= LET_GO_CELLS)
            })
        };
        let had = self.worlds.len();
        self.worlds.retain(|k, _| asked.contains(k) || near(k));
        had - self.worlds.len()
    }

    /// (r1167) How many places' sights are held.
    pub fn held(&self) -> usize {
        self.worlds.len()
    }

    /// Does `foe` see a player standing at `player` now? The engine's `RequestLOS` (sk_sim ai/detection.rs `request_los`, docs/re/AI.md
    /// 11): from the foe's eye to the player's torso, head and feet, a full circle as `CalculateDetection` asks, each a pick ray
    /// against the cell's collision (`World::line_of_sight`, the LOS layer). `stands`: each placed reference as the story has it now.
    pub fn sees(&mut self, bank: Option<&sk_sim::cellbank::Bank>, foe: &Standing, player: [f32; 3], stands: &dyn Fn(u32) -> Stands) -> bool {
        use sk_sim::ai::detection::{request_los, Body, RayHit, DEFAULT_EYE_HEIGHT_VR};
        use sk_sim::cellbank::CellKey;
        use sk_sim::World;
        let Some(bank) = bank else { return true };
        let key = if foe.exterior {
            let c = CellKey::at(foe.space, foe.pos);
            (foe.space, c.x, c.y)
        } else {
            (foe.space, 0, 0)
        };
        self.asked.insert(key);
        if !self.worlds.contains_key(&key) {
            let keys: Vec<CellKey> = if foe.exterior { (-2..=2).flat_map(|dx| (-2..=2).map(move |dy| CellKey::exterior(key.0, key.1 + dx, key.2 + dy))).collect() } else { vec![CellKey::interior(foe.space)] };
            let (cells, world) = if self.grounds.live() {
                // (r990, SK_GROUND_OFF_TICK) until its walls are known it sees nobody (it looks again on the next pass)
                let Some(g) = self.grounds.ask("sight", &keys) else { return false };
                (g.cells, g.world)
            } else {
                let cells: Vec<_> = keys.iter().filter_map(|k| bank.get(k)).collect();
                let world = sk_sim::phys::CellWorld::from_cells(&cells);
                (cells, world)
            };
            let w = match world {
                Ok(world) => {
                    let mut placed: Vec<u32> = cells.iter().flat_map(|c| c.placed.iter().map(|p| p.form)).collect();
                    let doors: std::collections::BTreeSet<u32> = cells.iter().flat_map(|c| c.doors.iter().map(|d| d.form)).collect();
                    placed.extend(doors.iter().copied());
                    placed.sort_unstable();
                    placed.dedup();
                    println!("createdfoes: sight {:08X} ({}, {}): {} cells of collision from the bank, {} references, {} doors", key.0, key.1, key.2, cells.len(), placed.len(), doors.len());
                    Some(SightWorld { world, placed, doors, passes: Vec::new() })
                }
                Err(e) => {
                    println!("createdfoes: sight {:08X} ({}, {}): no collision from the bank ({e:?}): the open world (sees everything)", key.0, key.1, key.2);
                    None
                }
            };
            self.worlds.insert(key, w);
        }
        let w = self.worlds.get_mut(&key).expect("put in above");
        let Some(w) = w.as_mut() else { return true };
        let passes: Vec<(u32, Stands)> = w.placed.iter().map(|&f| (f, stands(f))).filter(|x| x.1 != Stands::Blocks).collect();
        if passes != w.passes {
            // the world takes doors and disabled statics from a state (phys.rs `sync`): an open (or disabled) door swings open, any other
            // reference that is open or disabled is a disabled prop (its colliders, `REACH_MARK | form`, stop blocking)
            use sk_sim::state::{flag, Entity, Kind, State, Vec3};
            let mut st = State::new(0);
            for (k, &(f, _)) in passes.iter().enumerate() {
                let door = w.doors.contains(&f);
                let mut e = Entity::new(k as u32 + 1, if door { Kind::Door } else { Kind::Prop }, f, Vec3::ZERO, 0.0);
                e.set(if door { flag::OPEN } else { flag::DISABLED }, true);
                st.insert(e);
            }
            w.world.sync(&st);
            w.passes = passes;
        }
        let v = |p: [f32; 3]| sk_sim::state::Vec3::new(p[0], p[1], p[2]);
        let body = |p: [f32; 3], is_player: bool| Body { pos: v(p), scale: 1.0, bound_min_z: 0.0, bound_max_z: STANDIN_HEIGHT, sneaking: false, head_node: None, torso_node: None, character: true, is_player };
        let world = &mut w.world;
        request_los(&body(foe.pos, false), 0.0, &body(player, true), true, 2.0 * sk_sim::dmath::PI, DEFAULT_EYE_HEIGHT_VR, &mut |a, b| if world.line_of_sight(a, b) { RayHit::Nothing } else { RayHit::Other }) != 0
    }
}

fn d2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// The log line of a start (main.rs and the leg replay print the same words).
pub fn line(s: &Seen) -> String {
    format!(
        "story: created foe {:08X} ({:08X} alias {}, base {:08X}) starts its fight: the server's detection of #{} {:.0} away (reach {:.0})",
        s.foe.r,
        s.foe.quest,
        s.foe.alias,
        s.foe.base,
        s.player,
        s.dist,
        reach(s.foe.exterior)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(r: u32, space: u32, pos: [f32; 3]) -> Standing {
        Standing { r, quest: 1, alias: 2, base: r, space, pos, exterior: false, live: Live::default() }
    }

    #[test]
    fn a_hostile_created_actor_in_reach_is_seen_by_the_nearest_player_in_its_space() {
        let foes = vec![st(0xFD00_0001, 7, [0.0; 3]), st(0xFD00_0002, 7, [100.0, 0.0, 0.0]), st(0xFD00_0003, 8, [0.0; 3]), st(0xFD00_0004, 7, [9000.0, 0.0, 0.0])];
        let players = vec![(3, 7, [500.0, 0.0, 0.0]), (1, 7, [500.0, 0.0, 0.0]), (2, 9, [0.0; 3])];
        let hostile = |b: u32, _: &Live| b != 0xFD00_0002; // the second is a friend
        let s = seen(&foes, &players, hostile, |_, _| true);
        assert_eq!(s.iter().map(|x| (x.foe.r, x.player)).collect::<Vec<_>>(), vec![(0xFD00_0001, 1)], "in reach, hostile, same space; ties to #1");
        assert!((s[0].dist - 500.0).abs() < 0.01);
        assert!(reach(false) > 500.0 && reach(false) < 9000.0);
        // order: players given in any order give the same answer
        let mut rev = players.clone();
        rev.reverse();
        assert_eq!(seen(&foes, &rev, hostile, |_, _| true), s);
        // out of sight of the nearest: the next nearest it sees; out of sight of all: no fight
        let s2 = seen(&foes, &[(1, 7, [500.0, 0.0, 0.0]), (2, 7, [-900.0, 0.0, 0.0])], hostile, |_, p| p[0] < 0.0);
        assert_eq!(s2.iter().map(|x| (x.foe.r, x.player)).collect::<Vec<_>>(), vec![(0xFD00_0001, 2)]);
        assert!(seen(&foes, &players, hostile, |_, _| false).is_empty());
    }
}
