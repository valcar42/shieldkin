//! The server's world follows every player (docs/design/world-stream.md "The region follows the players"; gated `--world-stream`, off with
//! `--no-world-stream`). The server is the bottled game: the cells around each player are the server's, loaded from the cell bank by sk-sim's
//! `stream::Streamer`, in every space a player is in (each worldspace's exterior, each interior), not only the inn.
//!
//! **Which cells (the engine's rule, decompiled: world-stream.md "What the engine does").** The engine keeps a square of `uGridsToLoad` (5 in
//! SkyrimVR) exterior cells round the player's *grid centre*, and moves that centre to the player's cell only once the player is outside the
//! centre cell by more than 20% of a cell (`FUN_140162a70`: the -0.2 x 4096 margin), attaching the cells that came into the square and detaching
//! the ones that left it. An interior is its one cell. Each player here has that grid (`Grid`), and a space's interests are its players' grid
//! centres; the streamer's `load` and `keep` are both the square's half-width (2), the margin being the hysteresis the engine has.
//!
//! **Bounded work.** At most `budget` cells are read from the bank per update (a cell is about 8 ms to decode), the nearest an interest first;
//! a space's world is rebuilt once its cells are all in (sk-sim `update_bounded`). At most `max_cells` cells are loaded at once over every space
//! (the Realm's hundreds of bots): beyond that, a space waits and says so. Updates run at 18 Hz of wall time, not per sim tick.
//!
//! **What each game is told (a fact: re-sent on every sim hello, a reconnect's included).** `shieldkin.sim cells <identity> <space> <key>=<digest>...`:
//! the bank cells of its grid in its space, each with `CellData::identity()`, once they are all loaded and whenever that set changes (the plugin's
//! SimCells.cpp bakes them from the player's own install and predicts there only when every digest matches). `space` is `x-<world>` or
//! `i-<cell>`. The sim region's own cell (the inn) is the region's (simhost `cells_payload`), not named here twice. The games answer `cell-ready
//! <key> <digest>`, `cell-mismatch <key> <ours> <server's>`, `cell-unbuildable <key>`: logged per game, and a space whose named cells are all
//! ready with the server's digests is that game's to predict in (`predicting`).
//!
//! **The cells' contents.** Each space has its own sk-sim `State`: a cell's hinged doors become Door entities the first time it loads (the
//! streamer), and its placed actors (world.txt's ACHRs) NPC entities at their placed spots (id = the reference). An unloaded cell's doors and
//! actors are parked with their full state and come back unchanged; the space's collision world is the loaded cells'. Every function here is a
//! pure function of (bank, world.txt, the players' poses): the same poses give the same cells, entities and digests on any machine, whatever
//! order the players are in (tests below).
use sk_sim::cellbank::{Bank, CellKey, CELL};
use sk_sim::state::{Entity, Kind, State, Vec3};
use sk_sim::stream::{Cfg as StreamCfg, Space, Streamer};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The engine's loaded square: uGridsToLoad 5 (SkyrimVR 1.4.15, 141e70d58) = 2 cells each way of the grid centre.
pub const GRID_REACH: i32 = 2;
/// The engine recentres the grid once the player is this far (a fraction of a cell) outside the centre cell (FUN_140162a70's -0.2 x 4096).
pub const RECENTRE_MARGIN: f32 = 0.2;

/// (r638) `SK_STREAM_LAG_RING` (default on; `0` = the old window, the grid centres' squares only).
pub const LAG_RING: &str = "SK_STREAM_LAG_RING";

/// (r638) The server holds every exterior cell a game's engine may still hold. The engine recentres its square only once the player is
/// past a margin outside the centre cell, a margin under one cell (world-stream.md "What the engine does"), so its centre is never more
/// than one cell from the player's own cell; but which margin (the prose's 20% past the edge, or the quoted formula's 1.2 cells from the
/// centre's middle) is not settled (the decompile task in out/reports/r638/notes.md). Gym legs 04 and 08 (builds 413, 417) show the games
/// holding cells one past the server's square (`npc own: ... not adopted (parked: its cell unloaded)` right after the server's recentre,
/// by every game; `... (its placed cell is not loaded by the stream)` one cell outside it). So with this on, each player's interest is its
/// own cell and the streamer loads and keeps `GRID_REACH + 1` round it: the union of the squares round every centre within one cell of
/// the player's, whatever the margin. What a game is told (its grid's cells, `named`) does not change.
pub fn lag_ring_on() -> bool {
    std::env::var(LAG_RING).map_or(true, |v| v != "0")
}

/// (r1167) `SK_APART_BUILDS` (default on; `0` = as before): with friends far apart a space has more cells than sk-sim keeps the colliders
/// of (cellworld.rs `BUILT_KEPT`, 128; three players apart are 147), and as each world asks for its cells in one order, the longest unused
/// dropped first, every cell was dropped just before it was asked for: each build made all of them again. Two things here, both giving the
/// same world bit for bit: the cells are asked for in the opposite order before the build (`touch_back_first`), which leaves about twice the
/// surplus to make again and not all; and a region's copy of a space's world is taken by its key, not asked for cell by cell on the tick.
pub fn apart_builds_on() -> bool {
    std::env::var("SK_APART_BUILDS").map_or(true, |v| v != "0") // (r1167, 12-30)
}

/// The colliders sk-sim keeps (its private `BUILT_KEPT`). A set of cells within it needs no help. A wrong value here costs time only.
const COLLIDERS_KEPT: usize = 128;

/// (r1167, `apart_builds_on`) Ask for `cells`' colliders last key first, when they are more than are kept. True: it did.
pub fn touch_back_first(cells: &[Arc<sk_sim::cellbank::CellData>], phase: u8) -> bool {
    if cells.len() <= COLLIDERS_KEPT || phase != sk_sim::cellbank::PHASE_START || !apart_builds_on() {
        return false;
    }
    let mut order: Vec<_> = cells.iter().collect();
    order.sort_by_key(|c| std::cmp::Reverse(c.key));
    order.into_iter().for_each(|c| sk_sim::cellworld::warm(c));
    true
}

#[derive(Clone, Debug)]
pub struct Cfg {
    pub on: bool,
    /// cells read from the bank per update
    pub budget: usize,
    /// cells loaded at once over every space
    pub max_cells: usize,
    /// seconds between updates
    pub every: f64,
    /// a cell's placed actors become entities of the space's state here (off: streamnpcs.rs drives them in the space's region instead)
    pub actors_in_state: bool,
    /// (r638, `SK_STREAM_LAG_RING`) hold the cells within `GRID_REACH + 1` of each player's own cell (`lag_ring_on`)
    pub lag_ring: bool,
}

impl Default for Cfg {
    fn default() -> Cfg {
        Cfg { on: true, budget: 3, max_cells: 1024, every: 1.0 / 18.0, actors_in_state: true, lag_ring: lag_ring_on() }
    }
}

/// A placed actor of a cell (world.txt's ACHR).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Actor {
    pub form: u32,
    pub base: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    /// the cell form it is placed in (its conditions' GetInCell)
    pub cell: u32,
}

/// world.txt's placed actors by the bank cell they stand in: an exterior reference by its position's grid cell in its cell's worldspace (persistent
/// references included), an interior one by its cell.
pub fn actors_by_cell(world_txt: &str) -> BTreeMap<CellKey, Vec<Actor>> {
    let mut achr = BTreeSet::new();
    let mut cell_world: BTreeMap<u32, (u32, bool)> = BTreeMap::new();
    for l in world_txt.lines() {
        if let Some(r) = l.strip_prefix("T ").filter(|r| r.ends_with(" ACHR")) {
            if let Ok(f) = u32::from_str_radix(&r[..r.len() - 5], 16) {
                achr.insert(f);
            }
        } else if let Some(r) = l.strip_prefix("C ") {
            // C <cell> <location> <world> <interior> <gx> <gy> ...
            let w: Vec<&str> = r.split(' ').collect();
            if let (Some(Ok(c)), Some(Ok(world)), Some(int)) = (w.first().map(|v| u32::from_str_radix(v, 16)), w.get(2).map(|v| u32::from_str_radix(v, 16)), w.get(3)) {
                cell_world.insert(c, (world, *int == "1"));
            }
        }
    }
    let mut out: BTreeMap<CellKey, Vec<Actor>> = BTreeMap::new();
    for l in world_txt.lines() {
        let Some(r) = l.strip_prefix("R ") else { continue };
        let w: Vec<&str> = r.split(' ').collect();
        if w.len() < 6 {
            continue;
        }
        let Ok(form) = u32::from_str_radix(w[0], 16) else { continue };
        if !achr.contains(&form) {
            continue;
        }
        let (Ok(base), Ok(cell), Ok(x), Ok(y), Ok(z)) = (u32::from_str_radix(w[1], 16), u32::from_str_radix(w[2], 16), w[3].parse::<f32>(), w[4].parse::<f32>(), w[5].parse::<f32>()) else { continue };
        let yaw = w.get(8).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        let key = match cell_world.get(&cell) {
            Some(&(_, true)) => CellKey::interior(cell),
            Some(&(world, false)) if world != 0 => CellKey::at(world, [x, y, z]),
            _ => continue,
        };
        out.entry(key).or_default().push(Actor { form, base, pos: [x, y, z], yaw, cell });
    }
    for v in out.values_mut() {
        v.sort_by_key(|a| a.form);
    }
    out
}

/// The engine's loaded square for one player: its centre moves to the player's cell only past the 20% margin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub space: Space,
    pub centre: CellKey,
}

impl Grid {
    /// The grid after a pose in `space` at `pos` (the first pose, or a new space: centred on the player's cell).
    pub fn follow(prev: Option<Grid>, space: Space, pos: [f32; 3]) -> Grid {
        match space {
            Space::Interior(c) => Grid { space, centre: CellKey::interior(c) },
            Space::Exterior(w) => {
                let here = CellKey::at(w, pos);
                let Some(g) = prev.filter(|g| g.space == space) else { return Grid { space, centre: here } };
                if here == g.centre {
                    return g;
                }
                // how far outside the centre cell, per axis (0 inside it)
                let (x0, y0) = (g.centre.x as f32 * CELL, g.centre.y as f32 * CELL);
                let out = |v: f32, lo: f32| (lo - v).max(v - (lo + CELL)).max(0.0);
                if out(pos[0], x0).max(out(pos[1], y0)) > RECENTRE_MARGIN * CELL {
                    Grid { space, centre: here }
                } else {
                    g
                }
            }
        }
    }

    /// The cells of the square (exterior) or the interior cell.
    pub fn cells(&self) -> Vec<CellKey> {
        match self.space {
            Space::Interior(_) => vec![self.centre],
            Space::Exterior(w) => {
                let mut v = Vec::with_capacity(25);
                for dx in -GRID_REACH..=GRID_REACH {
                    for dy in -GRID_REACH..=GRID_REACH {
                        v.push(CellKey::exterior(w, self.centre.x + dx, self.centre.y + dy));
                    }
                }
                v.sort();
                v
            }
        }
    }

    /// The interest the streamer is given: the centre cell's middle (exterior), any point (interior).
    pub fn interest(&self) -> [f32; 3] {
        match self.space {
            Space::Interior(_) => [0.0; 3],
            Space::Exterior(_) => {
                let c = self.centre.centre();
                [c[0], c[1], 0.0]
            }
        }
    }
}

pub fn space_name(s: Space) -> String {
    match s {
        Space::Exterior(w) => format!("x-{w:08X}"),
        Space::Interior(c) => format!("i-{c:08X}"),
    }
}

/// What a game said of a named cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Ready,
    Mismatch(u64),
    Unbuildable,
}

#[derive(Default)]
struct Player {
    pose: Option<(u32, [f32; 3])>,
    grid: Option<Grid>,
    /// sim-joined (its `hello`): only then is it told (a game resets its cells on a new connection, before its hello)
    joined: bool,
    /// the space and the cells (with digests) it was last told
    told: Option<(Space, Vec<(CellKey, u64)>)>,
    reports: BTreeMap<CellKey, Report>,
    predicting: Option<Space>,
}

/// One space's sim state (doors and actors of its loaded cells) and what was last said of it.
struct SpaceSim {
    state: State,
    last: String,
}

/// (r763) A space's world being built off the tick thread (`SK_BACKGROUND_BUILDS`): the cells' generation it is for, and its thread.
type WorldJob = (u64, std::thread::JoinHandle<Result<sk_sim::phys::CellWorld, sk_sim::phys::WorldError>>);

pub struct WorldStream {
    pub cfg: Cfg,
    streamer: Option<Streamer>,
    /// (r763, `SK_BACKGROUND_BUILDS`) the spaces' worlds being built on threads (sk-sim `Streamer::set_deferred_worlds`), and per space the
    /// generation whose build failed (not tried again until its cells change)
    jobs: BTreeMap<Space, WorldJob>,
    failed: BTreeMap<Space, u64>,
    /// (r1167, `apart_builds_on`) the generation of each space's world put in from its thread, and its collision's key (`build_world`)
    world_keys: BTreeMap<Space, (u64, sk_sim::phys::CollisionKey)>,
    /// worldspaces with exterior cells in the bank
    worlds: BTreeSet<u32>,
    actors: BTreeMap<CellKey, Vec<Actor>>,
    players: BTreeMap<u16, Player>,
    spaces: BTreeMap<Space, SpaceSim>,
    /// the sim region's own cell (the inn): the region names it, not this
    region_cell: u32,
    next: f64,
    capped: bool,
    /// (r993) the spaces with cells still to come (`loading`)
    loading: BTreeSet<Space>,
    pub told: u64,
}

/// What an update says: (player, `cells` payload) for each game to tell, and the log lines.
#[derive(Debug, Default, PartialEq)]
pub struct Said {
    pub tell: Vec<(u16, String)>,
    pub log: Vec<String>,
    /// cells that loaded (space, cell, first time) and unloaded this update, and the spaces whose world was rebuilt
    pub came: Vec<(Space, CellKey, bool)>,
    pub went: Vec<(Space, CellKey)>,
    pub rebuilt: Vec<Space>,
}

fn fnv(h: &mut u64, b: &[u8]) {
    for x in b {
        *h ^= *x as u64;
        *h = h.wrapping_mul(0x100_0000_01b3);
    }
}

impl WorldStream {
    pub fn new(cfg: Cfg, bank: Option<Arc<Bank>>, world_txt: Option<&str>, region_cell: u32) -> WorldStream {
        let worlds = bank.as_ref().map(|b| b.keys().filter(|k| !k.is_interior()).map(|k| k.world).collect()).unwrap_or_default();
        let reach = GRID_REACH + cfg.lag_ring as i32;
        let mut streamer = bank.filter(|_| cfg.on).map(|b| Streamer::new(b, StreamCfg { load: reach, keep: reach, ..StreamCfg::default() }));
        // (r763, SK_BACKGROUND_BUILDS) a space's world is built on a thread and put in by the first update that sees it done (`step`)
        if let Some(s) = streamer.as_mut() {
            s.set_deferred_worlds(crate::interiors::background_builds_on());
        }
        let actors = if cfg.on { world_txt.map(actors_by_cell).unwrap_or_default() } else { BTreeMap::new() };
        WorldStream { cfg, streamer, jobs: BTreeMap::new(), failed: BTreeMap::new(), world_keys: BTreeMap::new(), worlds, actors, players: BTreeMap::new(), spaces: BTreeMap::new(), region_cell, next: 0.0, capped: false, loading: BTreeSet::new(), told: 0 }
    }

    /// (r942) Tests on a clock of their own: this stream builds a space's world in the step that loads its cells, not on a thread. A test's
    /// minute passes in a second, so a threaded build came in after the test had ended and SK_ADOPT_ON_GROUND, rightly, had taken nobody.
    pub fn built_in_step(mut self) -> WorldStream {
        if let Some(s) = self.streamer.as_mut() {
            s.set_deferred_worlds(false);
        }
        self
    }

    /// The installed bank (`find_bank`) and world.txt, if read.
    pub fn installed(cfg: Cfg, world_txt: Option<&str>, region_cell: u32) -> WorldStream {
        let bank = if cfg.on { sk_sim::cellbank::find_bank().and_then(|d| Bank::open(&d, 256).ok()).map(Arc::new) } else { None };
        WorldStream::new(cfg, bank, world_txt, region_cell)
    }

    pub fn active(&self) -> bool {
        self.cfg.on && self.streamer.is_some()
    }

    /// (r763) The stream's cell bank, shared (interiors.rs `set_bank`: one directory scan and one cache of decoded cells, not two).
    pub fn bank(&self) -> Option<Arc<Bank>> {
        self.streamer.as_ref().map(|s| s.bank_arc())
    }

    pub fn describe(&self) -> String {
        if !self.cfg.on {
            return "off (--no-world-stream)".into();
        }
        match &self.streamer {
            Some(s) => format!("on: {} cells in the bank ({} worldspaces), {} cells with placed actors; grid {}x{} (uGridsToLoad), recentre past {:.0}%{}, {} cells read per update, at most {} loaded", s.bank().keys().count(), self.worlds.len(), self.actors.len(), 2 * GRID_REACH + 1, 2 * GRID_REACH + 1, RECENTRE_MARGIN * 100.0, if self.cfg.lag_ring { format!("; held: {0}x{0} round each player's cell (SK_STREAM_LAG_RING: every square a lagging engine grid may still have)", 2 * GRID_REACH + 3) } else { String::new() }, self.cfg.budget, self.cfg.max_cells),
            None => "on, but no cell bank on this machine (SK_BANK, ~/.cache/sk-allq/bank2, ~/sk-allq/bank2): nothing streamed".into(),
        }
    }

    /// The space a pose's space id is: an interior the bank has, or a worldspace with exterior cells in the bank. None: unknown to the bank.
    pub fn classify(&self, id: u32) -> Option<Space> {
        let b = self.streamer.as_ref()?.bank();
        if id != 0 && b.has(&CellKey::interior(id)) {
            Some(Space::Interior(id))
        } else if self.worlds.contains(&id) {
            Some(Space::Exterior(id))
        } else {
            None
        }
    }

    pub fn pose(&mut self, player: u16, space: u32, pos: [f32; 3]) {
        self.players.entry(player).or_default().pose = Some((space, pos));
    }

    /// A game's sim hello: from now it is told its spaces, the current ones again (a new connection has forgotten them).
    pub fn hello(&mut self, player: u16) {
        let p = self.players.entry(player).or_default();
        p.joined = true;
        p.told = None;
        p.reports.clear();
        p.predicting = None;
    }

    pub fn leave(&mut self, player: u16) {
        self.players.remove(&player);
    }

    /// A game's `cell-ready` / `cell-mismatch` / `cell-unbuildable`. Returns the log line (None: not a stream report).
    pub fn report(&mut self, player: u16, name: &str, payload: &str) -> Option<String> {
        let mut it = payload.split_whitespace();
        let key = it.next().and_then(CellKey::parse)?;
        let digest = |v: Option<&str>| v.and_then(|d| u64::from_str_radix(d, 16).ok());
        let p = self.players.get_mut(&player)?;
        let told = p.told.as_ref().and_then(|(_, cells)| cells.iter().find(|(k, _)| *k == key).map(|(_, d)| *d));
        let r = match name {
            "cell-ready" => match (digest(it.next()), told) {
                (Some(d), Some(t)) if d != t => Report::Mismatch(d),
                _ => Report::Ready,
            },
            "cell-mismatch" => Report::Mismatch(digest(it.next()).unwrap_or(0)),
            "cell-unbuildable" => Report::Unbuildable,
            _ => return None,
        };
        p.reports.insert(key, r);
        let mut line = format!("stream: #{player} {name} {}: {}", key.name(), match (r, told) {
            (Report::Ready, Some(t)) => format!("ok (the server's digest {t:016x})"),
            (Report::Ready, None) => "built ahead (not named to it now)".to_string(),
            (Report::Mismatch(d), t) => format!("MISMATCH: its {d:016x}, the server's {}", t.map_or("-".into(), |t| format!("{t:016x}"))),
            (Report::Unbuildable, _) => "its install cannot build it: it follows the server there".to_string(),
        });
        if let Some((space, cells)) = &p.told {
            let all = cells.iter().all(|(k, _)| p.reports.get(k) == Some(&Report::Ready));
            if all && p.predicting != Some(*space) {
                p.predicting = Some(*space);
                line.push_str(&format!("; space {} ready on #{player}: every named cell has the server's digest (it predicts there)", space_name(*space)));
            }
        }
        Some(line)
    }

    /// --seed-saves (savefile.rs): each placed actor filed where the checkpoint's saves have it (the bank cell of its saved place, an exterior
    /// one by its position's grid cell; its position, yaw and cell the saves'), so a cell that loads brings the actors the games have there.
    /// Returns (form, its placed bank cell) for each actor that changed cells (its start state is its placed cell's site's: streamnpcs Starts).
    pub fn seed_actors(&mut self, seeds: &crate::savefile::Seeds) -> Vec<(u32, CellKey)> {
        if seeds.is_empty() {
            return Vec::new();
        }
        let mut take = Vec::new();
        for (k, v) in self.actors.iter_mut() {
            v.retain(|a| match seeds.get(a.form) {
                Some(p) => {
                    take.push((*k, *a, *p));
                    false
                }
                None => true,
            });
        }
        self.actors.retain(|_, v| !v.is_empty());
        let mut moved = Vec::new();
        for (from, a, p) in take {
            let (to, cell) = seeds.key_of(&p);
            self.actors.entry(to).or_default().push(Actor { pos: p.pos, yaw: p.yaw, cell: if cell != 0 { cell } else { a.cell }, ..a });
            if to != from {
                moved.push((a.form, from));
            }
        }
        for v in self.actors.values_mut() {
            v.sort_by_key(|a| a.form);
        }
        moved
    }

    /// A cell's placed actors (world.txt).
    /// (mq-run round 258) The bank cell an actor is filed in (its placed cell, or the seed saves'), for the census. A scan: once a census.
    pub fn placed_cell(&self, form: u32) -> Option<CellKey> {
        self.actors.iter().find(|(_, v)| v.iter().any(|a| a.form == form)).map(|(k, _)| *k)
    }

    /// (r1121) The actor with the cell it is filed in, loaded or not. A scan (`placed_cell`'s): for one asked again, once.
    pub fn placed_actor(&self, form: u32) -> Option<(CellKey, Actor)> {
        self.actors.iter().find_map(|(k, v)| v.iter().find(|a| a.form == form).map(|a| (*k, *a)))
    }

    pub fn actors_of(&self, k: &CellKey) -> &[Actor] {
        self.actors.get(k).map_or(&[], |v| v.as_slice())
    }

    /// Every placed actor of a worldspace's exterior cells (the exterior regions' data is built for them once).
    pub fn exterior_actors(&self) -> impl Iterator<Item = &Actor> {
        self.actors.iter().filter(|(k, _)| !k.is_interior()).flat_map(|(_, v)| v.iter())
    }

    /// A collision world over a space's loaded cells (the same cells and build as the streamer's own world: an exterior region's copy).
    pub fn build_world(&self, space: Space) -> Option<sk_sim::phys::CellWorld> {
        let s = self.streamer.as_ref()?;
        // (r1167) the world just put in, by its key, while the space's cells are still those (a key no longer kept: built as before)
        if let Some((gen, key)) = self.world_keys.get(&space).filter(|_| apart_builds_on()) {
            if s.world_cells(space).is_some_and(|w| w.0 == *gen) {
                if let Ok(w) = sk_sim::phys::CellWorld::cached(*key) {
                    let of = s.loaded(space);
                    return Some(if of.iter().all(|k| !k.is_interior()) { w.with_extent(of.iter().map(|k| (k.x, k.y)).collect()) } else { w });
                }
            }
        }
        let cells: Vec<_> = s.loaded(space).iter().filter_map(|k| s.bank().get(k)).collect();
        sk_sim::phys::CellWorld::from_cells_phase(&cells, sk_sim::cellbank::PHASE_START).ok()
    }

    /// (r927) A new world of the space's loaded cells is being built on a thread (SK_BACKGROUND_BUILDS), not put in yet.
    pub fn building(&self, space: Space) -> bool {
        self.jobs.contains_key(&space)
    }

    /// (r993) Cells of the space are still to be loaded, so no build of its world has begun: what loaded has no ground yet. (Not a space whose
    /// cells wait for room under the cap: that may last.)
    pub fn loading(&self, space: Space) -> bool {
        self.loading.contains(&space)
    }

    /// The sim-joined players whose grid is in a space, ascending.
    pub fn players_in(&self, space: Space) -> Vec<u16> {
        self.players.iter().filter(|(_, p)| p.joined && p.grid.is_some_and(|g| g.space == space)).map(|(&id, _)| id).collect()
    }

    /// (r900, leveledpick.rs `SK_LEVELED_STREAMED`) The forms of the actors (as placed, or where the seed saves put them) in every loaded
    /// cell of every space.
    pub fn loaded_actor_forms(&self) -> Vec<u32> {
        let Some(s) = self.streamer.as_ref() else { return Vec::new() };
        let spaces: BTreeSet<Space> = self.spaces.keys().copied().chain(self.players.values().filter_map(|p| p.grid.map(|g| g.space))).collect();
        spaces.into_iter().flat_map(|sp| s.loaded(sp)).flat_map(|k| self.actors_of(&k).iter().map(|a| a.form)).collect()
    }

    /// The loaded cells of a space (ascending).
    pub fn loaded(&self, space: Space) -> Vec<CellKey> {
        self.streamer.as_ref().map(|s| s.loaded(space)).unwrap_or_default()
    }

    /// A space's sim state (its loaded cells' doors and actors).
    pub fn state(&self, space: Space) -> Option<&State> {
        self.spaces.get(&space).map(|s| &s.state)
    }

    /// A space's collision world (None until its cells are in).
    pub fn world(&mut self, space: Space) -> Option<&mut sk_sim::phys::CellWorld> {
        self.streamer.as_mut()?.world(space)
    }

    /// The `cells` payload a player would be told now (its grid's bank cells, all loaded), or None.
    pub fn named(&self, player: u16) -> Option<(Space, Vec<(CellKey, u64)>)> {
        let s = self.streamer.as_ref()?;
        let g = self.players.get(&player)?.grid?;
        let loaded: BTreeSet<CellKey> = s.loaded(g.space).into_iter().collect();
        let mut cells = Vec::new();
        for k in g.cells() {
            if !s.bank().has(&k) {
                continue; // nothing there in the game data (EMPTY) or never built: not named, the game is not asked for it
            }
            if !loaded.contains(&k) {
                return None; // still loading: told once it is all in
            }
            cells.push((k, s.bank().get(&k)?.identity()));
        }
        (!cells.is_empty()).then_some((g.space, cells))
    }

    pub fn payload(space: Space, cells: &[(CellKey, u64)]) -> String {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut s = String::new();
        for (k, d) in cells {
            fnv(&mut h, k.name().as_bytes());
            fnv(&mut h, &d.to_le_bytes());
            s.push_str(&format!(" {}={d:016x}", k.name()));
        }
        format!("{h:016x} {}{s}", space_name(space))
    }

    /// Run when due (`every` seconds of wall time): follow the players, load and unload (bounded), and say what each game is to be told.
    pub fn update(&mut self, now: f64) -> Said {
        if now < self.next {
            return Said::default();
        }
        self.next = now + self.cfg.every;
        self.step()
    }

    /// One update, now.
    pub fn step(&mut self) -> Said {
        let mut said = Said::default();
        if self.streamer.is_none() {
            return said;
        }
        // each player's grid (the engine's rule), in player order
        let ids: Vec<u16> = self.players.keys().copied().collect();
        for id in &ids {
            // only sim-joined games (their hello) are interests: a connection that never runs the sim (a load-test swarm, a
            // relay-only tool) costs the server no cells
            let Some((sid, pos)) = self.players[id].pose.filter(|_| self.players[id].joined) else {
                self.players.get_mut(id).unwrap().grid = None;
                continue;
            };
            let space = if sid == self.region_cell { None } else { self.classify(sid) };
            let p = self.players.get_mut(id).unwrap();
            p.grid = space.map(|s| Grid::follow(p.grid, s, pos));
        }
        // the interests of each space: its players' grid centres (a set: the order players come in does not matter); with the lag ring
        // (r638) an exterior player's own cell, held GRID_REACH + 1 round
        let mut want: BTreeMap<Space, BTreeSet<CellKey>> = BTreeMap::new();
        for p in self.players.values() {
            if let Some(g) = p.grid {
                let at = match (g.space, p.pose) {
                    (Space::Exterior(w), Some((_, pos))) if self.cfg.lag_ring => CellKey::at(w, pos),
                    _ => g.centre,
                };
                want.entry(g.space).or_default().insert(at);
            }
        }
        let spaces: BTreeSet<Space> = want.keys().copied().chain(self.spaces.keys().copied()).collect();
        let streamer = self.streamer.as_mut().unwrap();
        // (r763, SK_BACKGROUND_BUILDS) the worlds built on threads since the last update, put in (each seen finished through the journal,
        // so a replay puts it in on the same update): a space's rebuilt world, as `update_bounded`'s own build said it
        let mut installed: BTreeMap<Space, Option<sk_sim::phys::WorldError>> = BTreeMap::new();
        let done: Vec<Space> = self.jobs.iter().filter(|(sp, (gen, h))| crate::journal::ready(&format!("stream-world-{}-{gen}", space_name(**sp)), || h.is_finished())).map(|(sp, _)| *sp).collect();
        for space in done {
            let (gen, h) = self.jobs.remove(&space).unwrap();
            let built = sk_sim::phys::join_build(h).unwrap_or(Err(sk_sim::phys::WorldError::Empty(sk_sim::phys::CollisionKey(0))));
            let key = built.as_ref().ok().map(|w| w.collision_key());
            match streamer.install_world(space, gen, built) {
                Some(Ok(())) => {
                    self.world_keys.extend(key.map(|k| (space, (gen, k))));
                    installed.insert(space, None);
                }
                Some(Err(e)) => {
                    self.failed.insert(space, gen);
                    installed.insert(space, Some(e));
                }
                None => {} // (its cells changed since: thrown away, built again for the new cells)
            }
        }
        let mut budget = self.cfg.budget;
        // unloads first (every space), so the cap counts what stays
        let mut total: usize = spaces.iter().map(|s| streamer.loaded(*s).len()).sum();
        for space in spaces {
            let centres: Vec<[f32; 3]> = want.get(&space).map(|c| c.iter().map(|k| Grid { space, centre: *k }.interest()).collect()).unwrap_or_default();
            let room = self.cfg.max_cells.saturating_sub(total);
            let allowed = budget.min(room);
            let sim = self.spaces.entry(space).or_insert_with(|| SpaceSim { state: State::new(0x5eed_5747), last: String::new() });
            let ch = streamer.update_bounded(space, &centres, &mut sim.state, &|e| matches!(e.kind, Kind::Door | Kind::Npc | Kind::Prop), allowed);
            budget -= ch.loaded.len().min(budget);
            total = (total + ch.loaded.len()).saturating_sub(ch.unloaded.len());
            if ch.pending > 0 && room < self.cfg.budget && !self.capped {
                self.capped = true;
                said.log.push(format!("stream: {} cells loaded over every space (the cap, --stream-max-cells): {} waits for room", self.cfg.max_cells, space_name(space)));
            }
            if ch.pending > 0 && room > 0 {
                self.loading.insert(space);
            } else {
                self.loading.remove(&space);
            }
            said.came.extend(ch.loaded.iter().map(|k| (space, *k, ch.first.contains(k))));
            said.went.extend(ch.unloaded.iter().map(|k| (space, *k)));
            // (r763) a world put in from its thread is this update's rebuild (or its error)
            let mut ch = ch;
            if let Some(e) = installed.remove(&space) {
                match e {
                    None => ch.rebuilt = true,
                    Some(e) => ch.error = Some(e),
                }
            }
            // (r763) a due world (deferred): its cells to a thread, one build a space at a time (a newer generation's replaces it)
            if ch.world_due {
                if let Some((gen, cells, phase)) = streamer.world_cells(space) {
                    if !self.jobs.get(&space).is_some_and(|j| j.0 == gen) && self.failed.get(&space) != Some(&gen) {
                        self.jobs.insert(space, (gen, std::thread::spawn(move || {
                            touch_back_first(&cells, phase);
                            sk_sim::phys::CellWorld::from_cells_phase(&cells, phase)
                        })));
                    }
                }
            }
            // (r763) a world put in whose cells changed again in this update is not the space's for long: the regions copy the next one
            if ch.rebuilt && !ch.world_due {
                said.rebuilt.push(space);
            }
            // a cell's placed actors, the first time it loads (later loads restore them from the parked store with their state)
            let mut npcs = 0;
            for k in ch.first.iter().filter(|_| self.cfg.actors_in_state) {
                for a in self.actors.get(k).into_iter().flatten() {
                    if !sim.state.entities.contains_key(&a.form) {
                        sim.state.insert(Entity::new(a.form, Kind::Npc, a.form, Vec3::new(a.pos[0], a.pos[1], a.pos[2]), a.yaw));
                        npcs += 1;
                    }
                }
            }
            if !ch.loaded.is_empty() || !ch.unloaded.is_empty() || ch.rebuilt || ch.error.is_some() {
                let n = streamer.loaded(space).len();
                let doors = sim.state.entities.values().filter(|e| e.kind == Kind::Door).count();
                let actors = sim.state.entities.values().filter(|e| e.kind == Kind::Npc).count();
                let world = match (&ch.error, streamer.identity(space)) {
                    (Some(e), _) => format!("no world ({e:?})"),
                    // (r763, SK_BACKGROUND_BUILDS) its new world is built on a thread; the space keeps the one it had until then
                    (None, id) if ch.world_due => format!("world being built off the tick thread (until then {})", id.map_or("none".to_string(), |id| format!("{id:?}"))),
                    (None, Some(id)) => format!("world {id:?}"),
                    (None, None) if ch.pending > 0 => "world after the rest load".to_string(),
                    (None, None) => "no world".to_string(),
                };
                let line = format!(
                    "stream: space {}: +{} -{} cells ({} loaded, {} pending, {} not in the bank), {} new actors, {} doors and {} actors live, {} parked; {world}; state {:016x}",
                    space_name(space),
                    ch.loaded.len(),
                    ch.unloaded.len(),
                    n,
                    ch.pending,
                    ch.missing.len(),
                    npcs,
                    doors,
                    actors,
                    streamer.parked_count(),
                    sim.state.hash()
                );
                if line != sim.last {
                    said.log.push(line.clone());
                    sim.last = line;
                }
            }
            if streamer.loaded(space).is_empty() && !want.contains_key(&space) && ch.pending == 0 {
                self.spaces.remove(&space);
            }
        }
        // what each joined game is told: its grid's cells once all are in, again when they change
        for id in ids {
            if !self.players[&id].joined {
                continue;
            }
            let Some((space, cells)) = self.named(id) else { continue };
            let p = self.players.get_mut(&id).unwrap();
            if p.told.as_ref() == Some(&(space, cells.clone())) {
                continue;
            }
            let payload = Self::payload(space, &cells);
            said.log.push(format!("stream: #{id} told space {}: {} cells ({})", space_name(space), cells.len(), payload.split_whitespace().next().unwrap_or("")));
            said.tell.push((id, payload));
            if p.told.as_ref().map(|t| t.0) != Some(space) {
                p.predicting = None;
            }
            p.reports.retain(|k, _| cells.iter().any(|(c, _)| c == k));
            p.told = Some((space, cells));
            self.told += 1;
        }
        said
    }

    /// One line for the server's summary.
    pub fn summary(&self) -> String {
        let Some(s) = &self.streamer else { return format!("world stream: {}", self.describe()) };
        let spaces: Vec<String> = self.spaces.keys().map(|sp| format!("{} {} cells", space_name(*sp), s.loaded(*sp).len())).collect();
        let (reads, bytes, _) = s.bank().stats();
        format!("world stream: {} spaces [{}], {} parked, {} cells read ({} KB), {} cells messages", self.spaces.len(), spaces.join(", "), s.parked_count(), reads, bytes / 1024, self.told)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sk_sim::cellbank::{CellData, DoorEntry};
    use std::path::PathBuf;

    const W: u32 = 0x3C;
    const INN: u32 = 0x133C6;
    const HOUSE: u32 = 0x1_6200;

    /// A bank of flat exterior cells (x 0..=14, y -14..=-6) of Tamriel, a door at (5, -11), and an interior (HOUSE).
    fn bank(name: &str) -> (PathBuf, Arc<Bank>) {
        let d = std::env::temp_dir().join(format!("sk-wstream-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let floor = |x0: f32, y0: f32| vec![[[x0, y0, 0.0], [x0 + 4096.0, y0, 0.0], [x0 + 4096.0, y0 + 4096.0, 0.0]], [[x0, y0, 0.0], [x0 + 4096.0, y0 + 4096.0, 0.0], [x0, y0 + 4096.0, 0.0]]];
        for x in 0..=14 {
            for y in -14..=-6 {
                let k = CellKey::exterior(W, x, y);
                let (x0, y0) = (x as f32 * 4096.0, y as f32 * 4096.0);
                let mut c = CellData::new(k, vec![], vec![], vec![], floor(x0, y0), vec![1, 1]);
                if (x, y) == (5, -11) {
                    c.doors.push(DoorEntry { placed: 0, form: 0xD00, pos: [x0 + 100.0, y0 + 100.0, 0.0], locked: true, key: 0x99, swing: None });
                }
                std::fs::write(Bank::path_of(&d, &k), c.encode()).unwrap();
            }
        }
        let k = CellKey::interior(HOUSE);
        std::fs::write(Bank::path_of(&d, &k), CellData::new(k, vec![], vec![], vec![], floor(-2048.0, -2048.0), vec![1, 1]).encode()).unwrap();
        let b = Arc::new(Bank::open(&d, 64).unwrap());
        (d, b)
    }

    fn at(x: i32, y: i32) -> [f32; 3] {
        [x as f32 * 4096.0 + 2048.0, y as f32 * 4096.0 + 2048.0, 0.0]
    }

    /// world.txt: an actor in (5, -11), one in (12, -7), one in the house, one in the inn.
    const WORLD: &str = "T 00000A01 ACHR\nT 00000A02 ACHR\nT 00000A03 ACHR\nT 00000A04 ACHR\nT 00000B01 REFR\n\
C 00009001 00000000 0000003C 0 5 -11 0\nC 00009002 00000000 0000003C 0 12 -7 0\nC 00016200 00000000 00000000 1 0 0 0\nC 000133C6 0001CB8C 00000000 1 0 0 0\n\
R 00000A01 00001001 00009001 22600.0 -43000.0 10.0 0 0 1.5\nR 00000A02 00001002 00009002 50000.0 -27000.0 0.0 0 0 0\n\
R 00000A03 00001003 00016200 0.0 0.0 0.0 0 0 0\nR 00000A04 00001004 000133C6 -495.2 155.0 0.0 0.0 0.0 3.125\nR 00000B01 00001005 00009001 22000.0 -43000.0 0.0 0 0 0\n";

    /// (r638) The old window (`lag_ring: false`): these tests pin the told square and the streamer round the grid centres, which the lag
    /// ring leaves to what is told; with the ring the held cells follow the player's own cell (49, not 25) and the world is built once
    /// those are in, after the first tell (`the_server_holds_every_cell_a_lagging_engine_grid_still_has` and the leg 04 test cover it).
    fn stream(b: &Arc<Bank>, budget: usize) -> WorldStream {
        WorldStream::new(Cfg { budget, lag_ring: false, ..Cfg::default() }, Some(b.clone()), Some(WORLD), INN)
    }

    /// Step until nothing more loads (at most n steps); every said, in order.
    fn settle(s: &mut WorldStream, n: usize) -> Vec<Said> {
        let mut v = Vec::new();
        for _ in 0..n {
            v.push(s.step());
        }
        v
    }

    /// (12-17) With SK_BACKGROUND_BUILDS on (the default since batch 446) a space's world is built on a thread and put in by the first step
    /// that sees it done (`set_deferred_worlds`), as the server's passes do; step until it is in (at most n steps, a short wait between
    /// them for the thread). With the switch off the world is already in and this takes no step. Every said, in order.
    fn until_world(s: &mut WorldStream, sp: Space, n: usize) -> Vec<Said> {
        let mut v = Vec::new();
        for _ in 0..n {
            if s.world(sp).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            v.push(s.step());
        }
        v
    }

    /// The engine's square for a recentre margin `m` (a fraction of a cell past the centre cell's edge): world-stream.md's prose gives
    /// 0.2, its quoted formula (`4096 - |x - cx*4096 - 2048|` against `-0.2 * 4096`) 0.7. Not settled (r638's decompile task).
    fn engine_follow(prev: Option<CellKey>, pos: [f32; 3], m: f32) -> CellKey {
        let here = CellKey::at(W, pos);
        let Some(c) = prev else { return here };
        let out = |v: f32, lo: f32| (lo - v).max(v - (lo + CELL)).max(0.0);
        if out(pos[0], c.x as f32 * CELL).max(out(pos[1], c.y as f32 * CELL)) > m * CELL {
            here
        } else {
            c
        }
    }

    /// (r638, `SK_STREAM_LAG_RING`) Gym legs 04 and 08 (builds 413, 417): right after the server recentred a player's square, every game
    /// still reported the actors of the row the server had just dropped (`npc own: ... (parked: its cell unloaded)`), and others one cell
    /// outside the server's square (`... (its placed cell is not loaded by the stream)`): the games' engines held cells the server did not.
    /// Here a player walks a zigzag over cell edges (and starts already past an edge, as a bot does after its save loads); at every step
    /// the engine's square for either documented margin must be inside the server's loaded cells. The old window (lag ring off) is the
    /// failing half: it drops the trailing row as soon as the player is 20% past the edge.
    #[test]
    fn the_server_holds_every_cell_a_lagging_engine_grid_still_has() {
        let (d, b) = bank("lag");
        let path: Vec<[f32; 3]> = {
            let mut v = Vec::new();
            let (mut x, mut y) = (8.15 * CELL, -10.0 * CELL + 2048.0);
            for (dx, dy, n) in [(0.15f32, 0.0f32, 14), (0.0, 0.15, 8), (-0.15, 0.0, 10), (0.15, -0.15, 9), (-0.1, 0.0, 6)] {
                for _ in 0..n {
                    x += dx * CELL;
                    y += dy * CELL;
                    v.push([x, y, 0.0]);
                }
            }
            v
        };
        let run = |lag_ring: bool| -> Vec<String> {
            let mut s = WorldStream::new(Cfg { budget: 1000, lag_ring, ..Cfg::default() }, Some(b.clone()), Some(WORLD), INN);
            // the game loaded its save in (7, -10) and the bot is already 30% into (8, -10) when the server first has its pose
            let mut engine = [Some(CellKey::exterior(W, 7, -10)); 2];
            let mut misses = Vec::new();
            for (i, p) in path.iter().enumerate() {
                for (e, m) in engine.iter_mut().zip([0.2f32, 0.7]) {
                    *e = Some(engine_follow(*e, *p, m));
                }
                s.pose(1, W, *p);
                if i == 0 {
                    s.hello(1);
                }
                s.step();
                let loaded: BTreeSet<CellKey> = s.loaded(Space::Exterior(W)).into_iter().collect();
                for (e, m) in engine.iter().zip([0.2f32, 0.7]) {
                    let g = Grid { space: Space::Exterior(W), centre: e.unwrap() };
                    for k in g.cells().into_iter().filter(|k| b.has(k) && !loaded.contains(k)) {
                        misses.push(format!("step {i} margin {m}: the engine holds {} the server does not", k.name()));
                    }
                }
            }
            misses
        };
        let old = run(false);
        assert!(!old.is_empty(), "the old window misses cells a lagging engine grid still has");
        println!("r638 old window: {} misses, first {:?}", old.len(), old.first());
        let new = run(true);
        assert!(new.is_empty(), "{new:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn world_txt_actors_are_filed_by_their_bank_cell() {
        let a = actors_by_cell(WORLD);
        assert_eq!(a[&CellKey::exterior(W, 5, -11)][0].form, 0xA01);
        assert_eq!(a[&CellKey::exterior(W, 12, -7)][0].form, 0xA02);
        assert_eq!(a[&CellKey::interior(HOUSE)][0].form, 0xA03);
        assert_eq!(a[&CellKey::interior(INN)][0].form, 0xA04);
        assert_eq!(a.values().map(Vec::len).sum::<usize>(), 4, "a REFR is not an actor");
        assert_eq!(a[&CellKey::exterior(W, 5, -11)][0].yaw, 1.5);
    }

    #[test]
    fn the_grid_recentres_only_past_the_engines_margin() {
        let sp = Space::Exterior(W);
        let g = Grid::follow(None, sp, at(5, -11));
        assert_eq!(g.centre, CellKey::exterior(W, 5, -11));
        // into the next cell east, 10% of a cell past the edge: the engine keeps the grid
        let p = [6.0 * 4096.0 + 400.0, -11.0 * 4096.0 + 2048.0, 0.0];
        assert_eq!(Grid::follow(Some(g), sp, p), g);
        // 25% past: recentred on the player's cell
        let p = [6.0 * 4096.0 + 1024.0, -11.0 * 4096.0 + 2048.0, 0.0];
        assert_eq!(Grid::follow(Some(g), sp, p).centre, CellKey::exterior(W, 6, -11));
        // a diagonal step is measured per axis (Chebyshev): 15% each way stays
        let p = [6.0 * 4096.0 + 600.0, -10.0 * 4096.0 + 600.0, 0.0];
        assert_eq!(Grid::follow(Some(g), sp, p), g);
        // another space: centred at once
        assert_eq!(Grid::follow(Some(g), Space::Interior(HOUSE), [0.0; 3]).centre, CellKey::interior(HOUSE));
        assert_eq!(g.cells().len(), 25);
    }

    #[test]
    fn a_player_outside_is_told_the_exterior_space_once_its_cells_are_in_with_their_digests() {
        let (d, b) = bank("tell");
        let mut s = stream(&b, 3);
        s.pose(1, W, at(5, -11));
        s.hello(1);
        let mut saids = settle(&mut s, 12);
        let tells: Vec<&(u16, String)> = saids.iter().flat_map(|x| &x.tell).collect();
        assert_eq!(tells.len(), 1, "told once, when the 25 cells are in (3 a step: 9 steps), never a partial set: {tells:?}");
        let first = saids.iter().position(|x| !x.tell.is_empty()).unwrap();
        assert_eq!(first, 8, "25 cells at 3 a step load on the 9th step");
        let (who, payload) = tells[0];
        assert_eq!(*who, 1);
        let words: Vec<&str> = payload.split_whitespace().collect();
        assert_eq!(words[1], "x-0000003C");
        assert_eq!(words.len(), 2 + 25);
        let k = CellKey::exterior(W, 5, -11);
        let want = format!("{}={:016x}", k.name(), b.get(&k).unwrap().identity());
        assert!(words.contains(&want.as_str()), "each cell with CellData::identity (what the plugin's bake gives): {want}");
        // the cell's door and its actor are in the space's state; the world is built once, after the last load
        let st = s.state(Space::Exterior(W)).unwrap();
        assert!(st.entities.contains_key(&0xD00) && st.entities[&0xA01].kind == Kind::Npc);
        saids.extend(until_world(&mut s, Space::Exterior(W), 250));   // (12-17) a background build is put in by a later step
        assert!(s.world(Space::Exterior(W)).is_some());
        let rebuilt = saids.iter().flat_map(|x| &x.log).filter(|l| l.contains("world WorldIdentity")).count();
        assert_eq!(rebuilt, 1, "one world build for the 25 cells, not one per step");
        // nothing more to say while the player stands
        assert_eq!(s.step(), Said::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_game_is_told_only_after_its_hello_and_again_after_a_new_hello() {
        let (d, b) = bank("hello");
        let mut s = stream(&b, 100);
        s.pose(1, W, at(5, -11));
        assert!(s.step().tell.is_empty(), "no hello yet: the game would reset its cells on its new connection");
        assert!(s.loaded(Space::Exterior(W)).is_empty(), "and a game without the sim costs no cells (the swarm's 200 bots)");
        s.hello(1);
        assert_eq!(s.step().tell.len(), 1);
        assert!(s.step().tell.is_empty());
        s.hello(1); // a reconnect
        assert_eq!(s.step().tell.len(), 1, "a fact: told again");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// --seed-saves: the inn's actor A04 is outside in every save (cell 5,-11 of Tamriel), A01 a few units from its placed spot: the stream
    /// files A04 under the exterior cell with the saves' position and that cell's form (its GetInCell), and says where it was placed.
    #[test]
    fn the_saves_file_an_actor_under_the_cell_they_have_it_in() {
        use crate::savefile::{Place, Seeds};
        let mut s = WorldStream::new(Cfg::default(), None, Some(WORLD), INN);
        let save = || -> BTreeMap<u32, Place> {
            [(0xA04, Place { space: W, pos: [22700.0, -43100.0, 5.0], yaw: 2.4 }), (0xA01, Place { space: W, pos: [22610.0, -43000.0, 10.0], yaw: 1.5 })].into_iter().collect()
        };
        let (seeds, _) = Seeds::from_saves(vec![("a".into(), save()), ("b".into(), save())], Some(WORLD));
        let moved = s.seed_actors(&seeds);
        assert_eq!(moved, vec![(0xA04, CellKey::interior(INN))], "only the inn's actor changed cells");
        assert!(s.actors_of(&CellKey::interior(INN)).is_empty());
        let out = s.actors_of(&CellKey::exterior(W, 5, -11));
        assert_eq!(out.iter().map(|a| a.form).collect::<Vec<_>>(), vec![0xA01, 0xA04]);
        let a4 = out[1];
        assert_eq!((a4.pos, a4.yaw, a4.cell, a4.base), ([22700.0, -43100.0, 5.0], 2.4, 0x9001, 0x1004));
        assert_eq!(out[0].pos, [22610.0, -43000.0, 10.0]);
    }

    #[test]
    fn a_player_crossing_cells_is_told_the_new_square_and_far_cells_unload_with_their_actors_parked() {
        let (d, b) = bank("cross");
        let mut s = stream(&b, 100);
        s.pose(1, W, at(5, -11));
        s.hello(1);
        s.step();
        assert_eq!(s.loaded(Space::Exterior(W)).len(), 25);
        // (12-25) The square's world is built on a thread and put in by the first step that sees it done (SK_BACKGROUND_BUILDS, the
        // default): it is waited for here and said once, alone. Left to chance it landed in whichever later step first saw the thread
        // done: on a loaded machine the very next one, which the line below says is silent (build 464's proof on the game PC and
        // r1019's Mac run at load 300: red there with `rebuilt: [Exterior(60)]`, green alone).
        let worlds: Vec<Said> = until_world(&mut s, Space::Exterior(W), 500).into_iter().filter(|x| *x != Said::default()).collect();
        assert!(s.world(Space::Exterior(W)).is_some(), "the square's world is in");
        assert_eq!(worlds.len(), crate::interiors::background_builds_on() as usize, "said once when it is built on a thread, in its own step: {worlds:?}");
        assert!(worlds.iter().all(|x| x.rebuilt == vec![Space::Exterior(W)] && x.tell.is_empty() && x.came.is_empty() && x.went.is_empty()), "{worlds:?}");
        // a few steps east inside the margin: nothing changes
        s.pose(1, W, [6.0 * 4096.0 + 300.0, -11.0 * 4096.0 + 2048.0, 0.0]);
        assert_eq!(s.step(), Said::default());
        // walk east to (9, -11): the actor's cell (5, -11) leaves the square, (12, -7)... not yet in
        for x in 6..=9 {
            s.pose(1, W, at(x, -11));
            let said = s.step();
            assert_eq!(said.tell.len(), 1, "each recentre is a new square: {said:?}");
        }
        let loaded = s.loaded(Space::Exterior(W));
        assert!(!loaded.contains(&CellKey::exterior(W, 5, -11)) && loaded.contains(&CellKey::exterior(W, 7, -11)));
        let st = s.state(Space::Exterior(W)).unwrap();
        assert!(!st.entities.contains_key(&0xA01) && !st.entities.contains_key(&0xD00), "the far cell's actor and door are parked");
        // back west: they come back unchanged (not made again)
        for x in (5..=8).rev() {
            s.pose(1, W, at(x, -11));
            s.step();
        }
        let st = s.state(Space::Exterior(W)).unwrap();
        assert_eq!(st.entities[&0xA01].pos, Vec3::new(22600.0, -43000.0, 10.0));
        assert!(st.entities.contains_key(&0xD00));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn two_players_far_apart_each_get_their_own_square_and_an_interior_is_its_cell() {
        let (d, b) = bank("apart");
        let mut s = stream(&b, 1000);
        s.pose(1, W, at(2, -12));
        s.pose(2, W, at(12, -8));
        s.pose(3, HOUSE, [0.0, 0.0, 0.0]);
        s.pose(4, INN, [0.0, 0.0, 0.0]); // the sim region's cell: the region names it, not the stream
        for p in 1..=4 {
            s.hello(p);
        }
        let said = s.step();
        let tell: BTreeMap<u16, String> = said.tell.iter().cloned().collect();
        assert_eq!(tell.len(), 3, "{said:?}");
        assert!(tell[&1].contains("x-0000003C-2_-12=") && !tell[&1].contains("x-0000003C-12_-8="));
        assert!(tell[&2].contains("x-0000003C-12_-8=") && !tell[&2].contains("x-0000003C-2_-12="));
        assert_eq!(tell[&3].split_whitespace().nth(1), Some("i-00016200"));
        assert_eq!(tell[&3].split_whitespace().count(), 3);
        // two squares: 25 + 25 cells less the ones off the bank's edge (x < 0 for player 1: none; the bank is x 0..=14, y -14..=-6)
        let n = s.loaded(Space::Exterior(W)).len();
        let want: BTreeSet<CellKey> = Grid { space: Space::Exterior(W), centre: CellKey::exterior(W, 2, -12) }.cells().into_iter().chain(Grid { space: Space::Exterior(W), centre: CellKey::exterior(W, 12, -8) }.cells()).filter(|k| b.has(k)).collect();
        assert_eq!(n, want.len());
        assert!(s.state(Space::Interior(HOUSE)).unwrap().entities.contains_key(&0xA03));
        assert!(s.state(Space::Interior(INN)).is_none(), "the inn is the sim region's");
        // the house's player leaves: its space unloads and goes
        s.leave(3);
        s.step();
        assert!(s.loaded(Space::Interior(HOUSE)).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_same_poses_give_the_same_cells_and_state_whatever_the_players_order() {
        let (d, b) = bank("order");
        let poses = [(1u16, W, at(3, -11)), (2, W, at(9, -9)), (3, W, at(5, -13)), (4, HOUSE, [0.0; 3])];
        let mut runs = Vec::new();
        for order in [[0usize, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2]] {
            let mut s = stream(&b, 4);
            for &i in &order {
                let (p, sp, pos) = poses[i];
                s.pose(p, sp, pos);
                s.hello(p);
            }
            let mut tells = BTreeMap::new();
            for said in settle(&mut s, 40) {
                tells.extend(said.tell);
            }
            // (12-17) with background builds (the default) the world is put in by a later step, as fast as its thread is: compare each
            // order with its world in (a run's identity read before its thread finished made the orders differ under a loaded machine)
            for said in until_world(&mut s, Space::Exterior(W), 250) {
                tells.extend(said.tell);
            }
            let hashes: Vec<(Space, u64)> = [Space::Exterior(W), Space::Interior(HOUSE)].iter().map(|sp| (*sp, s.state(*sp).unwrap().hash())).collect();
            let ids: Vec<String> = [Space::Exterior(W)].iter().map(|sp| format!("{:?}", s.streamer.as_ref().unwrap().identity(*sp))).collect();
            runs.push((tells, hashes, ids, s.loaded(Space::Exterior(W))));
        }
        assert_eq!(runs[0], runs[1]);
        assert_eq!(runs[0], runs[2]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reports_are_checked_against_the_named_digests_and_the_space_is_ready_when_all_are() {
        let (d, b) = bank("report");
        let mut s = stream(&b, 1000);
        s.pose(1, HOUSE, [0.0; 3]);
        s.hello(1);
        let said = s.step();
        let dg = said.tell[0].1.split_whitespace().nth(2).unwrap().split('=').nth(1).unwrap().to_string();
        let bad = s.report(1, "cell-ready", "i-00016200 0000000000000001").unwrap();
        assert!(bad.contains("MISMATCH"), "{bad}");
        let ok = s.report(1, "cell-ready", &format!("i-00016200 {dg}")).unwrap();
        assert!(ok.contains("ok") && ok.contains("space i-00016200 ready on #1"), "{ok}");
        assert!(s.report(1, "cell-unbuildable", "i-00016200").unwrap().contains("cannot build"));
        assert!(s.report(1, "other", "i-00016200").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_cap_holds_the_loaded_cells_over_every_space() {
        let (d, b) = bank("cap");
        let mut s = WorldStream::new(Cfg { budget: 1000, max_cells: 30, ..Cfg::default() }, Some(b.clone()), Some(WORLD), INN);
        s.pose(1, W, at(2, -12));
        s.pose(2, W, at(12, -8));
        s.hello(1);
        s.hello(2);
        let said = s.step();
        assert!(s.loaded(Space::Exterior(W)).len() <= 30);
        assert!(said.log.iter().any(|l| l.contains("waits for room")), "{said:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn off_or_without_a_bank_it_does_nothing() {
        let (d, b) = bank("off");
        let mut s = WorldStream::new(Cfg { on: false, ..Cfg::default() }, Some(b), Some(WORLD), INN);
        s.pose(1, W, at(5, -11));
        s.hello(1);
        assert_eq!(s.step(), Said::default());
        assert!(!s.active());
        let mut s = WorldStream::new(Cfg::default(), None, None, INN);
        s.pose(1, W, at(5, -11));
        s.hello(1);
        assert_eq!(s.step(), Said::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// On the real bank and world.txt where this machine has them: a player out of the Sleeping Giant's front door into Riverwood is told
    /// x-0000003C with its 5 x 5 bank cells (what the gym's stream-bake-riverwood waits for), Riverwood's placed actors are in the space's
    /// state, the collision world is built, and the work is bounded (3 cells a step).
    #[test]
    fn riverwood_on_the_real_bank() {
        let Some(dir) = sk_sim::cellbank::find_bank() else { return };
        let b = Arc::new(Bank::open(&dir, 256).unwrap());
        let world_txt = ["/.cache/sk-allq/world.txt", "/sk-allq/world.txt"].iter().filter_map(|p| std::fs::read_to_string(format!("{}{p}", std::env::var("HOME").unwrap_or_default())).ok()).next();
        // (r638) the old window: with the lag ring the world is built a few steps after the first tell (49 cells), see `stream`
        let mut s = WorldStream::new(Cfg { lag_ring: false, ..Cfg::default() }, Some(b.clone()), world_txt.as_deref(), INN);
        let front = [23259.0f32, -44476.0, 0.0];
        s.pose(1, INN, [-255.8, -422.5, 0.0]);
        s.hello(1);
        assert!(s.step().tell.is_empty(), "in the inn: the region's");
        s.pose(1, W, front);
        let t0 = std::time::Instant::now();
        let mut tells = Vec::new();
        let mut steps = 0;
        while tells.is_empty() && steps < 40 {
            tells = s.step().tell;
            steps += 1;
        }
        let (_, payload) = &tells[0];
        let words: Vec<&str> = payload.split_whitespace().collect();
        assert_eq!(words[1], "x-0000003C");
        let n = words.len() - 2;
        assert!((4..=25).contains(&n), "{payload}");
        assert!(steps >= n.div_ceil(3), "bounded: 3 cells a step ({steps} steps for {n} cells)");
        for w in &words[2..] {
            let (k, d) = w.split_once('=').unwrap();
            assert_eq!(u64::from_str_radix(d, 16).unwrap(), b.get(&CellKey::parse(k).unwrap()).unwrap().identity());
        }
        until_world(&mut s, Space::Exterior(W), 500);   // (12-17) a background build is put in by a later step
        assert!(s.world(Space::Exterior(W)).is_some());
        let st = s.state(Space::Exterior(W)).unwrap();
        let actors = st.entities.values().filter(|e| e.kind == Kind::Npc).count();
        let doors = st.entities.values().filter(|e| e.kind == Kind::Door).count();
        if world_txt.is_some() {
            assert!(actors >= 10, "Riverwood's people: {actors}");
        }
        println!("riverwood: {n} cells told after {steps} steps ({:.0} ms), {actors} actors, {doors} doors", t0.elapsed().as_secs_f64() * 1000.0);
    }
}
