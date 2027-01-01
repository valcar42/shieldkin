//! (r970, 12-23, `SK_STORY_DOORS`) The doors on the way of the story's held actors (storyactors.rs).
//!
//! A held actor's body is the server's knowledge of its walk: it goes along the model's route at the story's pace, through no collision and
//! no door logic. A route through a swinging door (Hadvar's walk to the keep's 000BF482, through 000938F2) drew him walking through the shut
//! panel on every screen, and left the door shut behind him. Now each space with a held body holds its doors (`regiondoors::Doors`) and
//! the travellers' probe opens the one ahead of a body on the move (`fightdoors::FightDoors`), said to every game as the server's `door` fact;
//! `DoorsBehind` shuts it once he is through.
//!
//! STAND-IN: the body does not wait for the panel (an engine follower does): when a walk ends is the story's, timed before any body moves.
//! **A locked door** opens to who carries its key, as anywhere; to anyone else it stays shut and the body still goes through (the story has
//! him on the other side already). That is said once per door in the log ("goes through the locked door"), never silently.
use crate::fightdoors::FightDoors;
use crate::regiondoors::Truth;
use sk_sim::cellbank::{Bank, CellKey, DoorEntry};
use sk_sim::input::InputKind;
use sk_sim::sim::{AI_EVERY, DOOR_BUSY_TICKS, TICK_HZ};
use sk_sim::state::{flag, Entity, EntityId, Kind, State, Vec3};
use std::collections::{BTreeMap, BTreeSet};

static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// `SK_STORY_DOORS` (default on; 0: a held actor walks through shut doors, as before).
pub fn story_doors_on() -> bool {
    match ON.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        // (r970, 12-23) default on; `0`: the story's held actors walk through shut doors on every screen
        _ => std::env::var("SK_STORY_DOORS").map_or(true, |v| v != "0"),
    }
}

/// (tests) force `story_doors_on` (None: the environment's).
pub fn set_story_doors(v: Option<bool>) {
    ON.store(match v { None => 0, Some(false) => 1, Some(true) => 2 }, std::sync::atomic::Ordering::Relaxed);
}

struct Space {
    state: State,
    doors: FightDoors,
    /// the grid cells its doors are of (an interior: none)
    cells: BTreeSet<(i32, i32)>,
    handed: f64,
}

#[derive(Default)]
pub struct StoryDoors {
    spaces: BTreeMap<u32, Space>,
    /// (body, door) said to have gone through a locked one
    said: BTreeSet<(u32, u32)>,
}

/// What the server knows of a door and of who may open it (main.rs: regiondoors.rs `truth`, `holds`; sk-papyrus `opens_doors`).
pub struct Know<'a> {
    pub truth: &'a dyn Fn(u32) -> Truth,
    pub holds: &'a dyn Fn(u32, u32) -> bool,
    pub opens: &'a dyn Fn(u32) -> bool,
    /// a load door is no swinging door
    pub load: &'a dyn Fn(u32) -> bool,
}

/// The swinging doors round the bodies of `space` and the grid cells they are of.
fn doors_of(bank: &Bank, space: u32, bodies: &[(u32, [f32; 3])]) -> (Vec<DoorEntry>, BTreeSet<(i32, i32)>) {
    let inside = CellKey::interior(space);
    if bank.has(&inside) {
        return (bank.get(&inside).map_or(Vec::new(), |c| c.doors.clone()), BTreeSet::new());
    }
    let grid: BTreeSet<(i32, i32)> = bodies.iter().map(|b| CellKey::at(space, b.1)).flat_map(|c| (-1..=1).flat_map(move |dx| (-1..=1).map(move |dy| (c.x + dx, c.y + dy)))).collect();
    (grid.iter().filter_map(|&(x, y)| bank.get(&CellKey::exterior(space, x, y))).flat_map(|c| c.doors.clone()).collect(), grid)
}

impl StoryDoors {
    /// The held bodies are here now: the doors that open and shut for them, (door, open, space), and what to log.
    pub fn tick(&mut self, bodies: &[(u32, u32, [f32; 3])], bank: Option<&Bank>, know: &Know, now: f64) -> (Vec<(u32, bool, u32)>, Vec<String>) {
        let (mut out, mut log) = (Vec::new(), Vec::new());
        let Some(bank) = bank.filter(|_| story_doors_on()) else { return (out, log) };
        let mut by: BTreeMap<u32, Vec<(u32, [f32; 3])>> = BTreeMap::new();
        for &(f, space, p) in bodies.iter().filter(|b| b.1 != 0) {
            by.entry(space).or_default().push((f, p));
        }
        self.spaces.retain(|s, _| by.contains_key(s));
        for (space, here) in by {
            let tick = (now * TICK_HZ as f64) as u64 / AI_EVERY * AI_EVERY;
            let new = !self.spaces.contains_key(&space);
            let s = self.spaces.entry(space).or_insert_with(|| Space { state: State::new(0x5eed_d009 ^ space as u64), doors: FightDoors::default(), cells: BTreeSet::new(), handed: f64::MIN });
            if !new && tick <= s.state.tick {
                continue;
            }
            let moved_on = !s.cells.is_empty() && here.iter().any(|b| { let c = CellKey::at(space, b.1); !s.cells.contains(&(c.x, c.y)) });
            if new || moved_on {
                let (doors, cells) = doors_of(bank, space, &here);
                s.doors.doors.seat(&mut s.state, &doors, know.load);
                s.cells = cells;
                s.handed = f64::MIN;
            }
            if s.doors.doors.is_empty() {
                s.state.tick = tick;
                continue;
            }
            let was = s.state.tick;
            s.state.tick = tick;
            // the bodies, and the Move each one's step since the last pass stands for
            let ids: BTreeSet<EntityId> = here.iter().map(|b| b.0).collect();
            let gone: Vec<EntityId> = s.state.entities.values().filter(|e| e.kind == Kind::Npc && !ids.contains(&e.id)).map(|e| e.id).collect();
            for id in gone {
                s.state.entities.remove(&id);
            }
            let mut moves = Vec::new();
            for &(f, p) in &here {
                let e = s.state.entities.entry(f).or_insert_with(|| Entity::new(f, Kind::Npc, f, Vec3::new(p[0], p[1], p[2]), 0.0));
                let (dx, dy) = (p[0] - e.pos.x, p[1] - e.pos.y);
                let l = dx.hypot(dy);
                e.pos = Vec3::new(p[0], p[1], p[2]);
                // (a jump is no walk: a load door or a MoveTo, storyactors.rs SNAP)
                if l > 1.0 && l < 900.0 * (tick - was).max(1) as f32 / TICK_HZ as f32 {
                    e.yaw = sk_sim::dmath::atan2(dx, dy);
                    moves.push(InputKind::Move { entity: f, fwd: 1.0, strafe: 0.0, yaw: e.yaw, run: false });
                }
            }
            if now - s.handed >= 1.0 {
                s.handed = now;
                let who: Vec<(EntityId, u32)> = here.iter().map(|b| (b.0, b.0)).collect();
                s.doors.hand(&mut s.state, &who, know.truth, know.holds, know.opens);
            }
            // through a locked one: said, not hidden
            for &(f, p) in &here {
                let at = s.state.entities.values().find(|d| d.kind == Kind::Door && d.has(flag::LOCKED) && !d.has(flag::OPEN) && !d.has(flag::DISABLED) && (d.pos.x - p[0]).hypot(d.pos.y - p[1]) < 30.0 && (d.pos.z - p[2]).abs() < 100.0);
                if let Some(d) = at.filter(|d| self.said.insert((f, d.form))) {
                    log.push(format!("story actors: {f:08X} goes through the locked door {:08X} (no key: it stays shut; the story's walk has no door in it)", d.form));
                }
            }
            for k in s.doors.presses(&s.state, &moves) {
                let (door, want) = match k {
                    InputKind::Activate { target, .. } => (target, None),
                    InputKind::Flag { entity, on, .. } => (entity, Some(on)),
                    _ => continue,
                };
                let Some(d) = s.state.entities.get_mut(&door).filter(|d| tick >= d.ai.until) else { continue };
                let open = want.unwrap_or(!d.has(flag::OPEN));
                if open == d.has(flag::OPEN) {
                    continue;
                }
                d.set(flag::OPEN, open);
                if open {
                    d.set(flag::LOCKED, false); // (the probe presses a locked door only for who holds its key: main.rs `unlocks`)
                }
                d.ai.until = tick + DOOR_BUSY_TICKS;
                s.doors.doors.note_moved(door, tick);
                out.push((door, open, space));
            }
        }
        (out, log)
    }
}
