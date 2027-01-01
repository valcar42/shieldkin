//! Generated input logs for the determinism tests and the bench: players joining, walking, running, turning,
//! contesting a door in the same tick and swinging at NPCs, around NPCs on the test wander. Generated from a seed by
//! the same counter generator (its own stream), so a scenario is itself reproducible everywhere.

use crate::input::{InputKind, SERVER};
use crate::replay::{Log, Sequencer};
use crate::rng::{stream, Rolls};
use crate::sim::mode;
use crate::dmath;
use crate::features::{combat, ragdoll};
use crate::state::{Entity, Kind, State, Tick, Vec3};

pub const PLAYER_BASE: u32 = 1000;
pub const NPC_BASE: u32 = 2000;
pub const DOOR_BASE: u32 = 500;

#[derive(Clone, Copy, Debug)]
pub struct Busy {
    pub seed: u64,
    pub players: u32,
    pub npcs: u32,
    pub doors: u32,
    pub ticks: Tick,
}

impl Busy {
    /// The canonical scenario for the golden trail and the cross-machine test: 3 players, 40 NPCs, 4 doors, 100 s.
    pub const CORE: Busy = Busy { seed: 0x5eed_0001, players: 3, npcs: 40, doors: 4, ticks: 5400 };
}

pub fn busy(p: Busy, world_id: u64) -> Log {
    let mut state = State::new(p.seed);
    for d in 0..p.doors {
        let mut e = Entity::new(DOOR_BASE + d, Kind::Door, 0x13419 + d, Vec3::new(d as f32 * 400.0, 0.0, 0.0), 0.0);
        e.ai.until = 0;
        state.insert(e);
    }
    let mut g = Rolls { seed: p.seed, entity: 0, stream: stream::SCENARIO, tick: 0, n: 0 };
    for n in 0..p.npcs {
        let pos = Vec3::new(g.range_f32(-1500.0, 1500.0), g.range_f32(-1500.0, 1500.0), 0.0);
        let mut e = Entity::new(NPC_BASE + n, Kind::Npc, 0x13485 + n, pos, g.range_f32(-3.0, 3.0));
        e.ai.mode = mode::TEST_WANDER;
        state.insert(e);
    }
    let doors: Vec<u32> = (0..p.doors).map(|d| DOOR_BASE + d).collect();
    let npcs: Vec<u32> = (0..p.npcs).map(|n| NPC_BASE + n).collect();
    let mut log = Log::new(state, world_id);
    log.ticks = p.ticks;
    let mut seq = Sequencer::default();
    // all players join beside door 0 at tick 0 and activate it together at tick 1: a contested door
    for i in 0..p.players {
        let pos = Vec3::new(-60.0 + 60.0 * i as f32, -100.0, 0.0);
        log.inputs.push(seq.stamp(0, None, i + 1, InputKind::Join { entity: PLAYER_BASE + i, form: 0x14, pos, yaw: 0.0 }));
    }
    for i in 0..p.players {
        log.inputs.push(seq.stamp(1, None, i + 1, InputKind::Activate { entity: PLAYER_BASE + i, target: DOOR_BASE }));
    }
    random_inputs(&mut log, &mut seq, &mut g, p.players, &npcs, &doors, 2);
    log.sort();
    log
}

/// Random player input from tick `from` to the log's end: walking, running, turning, doors, swings at NPCs, and now
/// and then a client trying to drive someone else's player or sending garbage (both refused by the server).
fn random_inputs(log: &mut Log, seq: &mut Sequencer, g: &mut Rolls, players: u32, npcs: &[u32], doors: &[u32], from: Tick) {
    for t in from..log.ticks {
        g.tick = t;
        g.n = 0;
        for i in 0..players {
            let (client, me) = (i + 1, PLAYER_BASE + i);
            if g.chance(0.2) {
                let fwd = g.range_f32(-0.4, 1.0);
                let strafe = g.range_f32(-0.5, 0.5);
                let yaw = g.range_f32(-3.2, 3.2);
                let run = g.chance(0.3);
                log.inputs.push(seq.stamp(t, None, client, InputKind::Move { entity: me, fwd, strafe, yaw, run }));
            }
            if g.chance(0.01) && !doors.is_empty() {
                let target = doors[g.range_i32(0, doors.len() as i32 - 1) as usize];
                log.inputs.push(seq.stamp(t, None, client, InputKind::Activate { entity: me, target }));
            }
            if g.chance(0.01) && !npcs.is_empty() {
                let target = npcs[g.range_i32(0, npcs.len() as i32 - 1) as usize];
                log.inputs.push(seq.stamp(t, None, client, combat::op::Swing { entity: me, target }.into()));
            }
            if g.chance(0.0005) {
                let other = PLAYER_BASE + (i + 1) % players.max(1);
                log.inputs.push(seq.stamp(t, None, client, InputKind::Move { entity: other, fwd: 1.0, strafe: 0.0, yaw: 0.0, run: true }));
                log.inputs.push(seq.stamp(t, None, client, InputKind::Move { entity: me, fwd: f32::NAN, strafe: 0.0, yaw: 0.0, run: true }));
            }
        }
        if t % 1000 == 500 {
            log.inputs.push(seq.stamp(t, None, SERVER, InputKind::Spawn { entity: 9000 + t as u32, kind: Kind::Prop, form: 0, pos: Vec3::new(0.0, 0.0, 0.0), yaw: 0.0, flags: 0 }));
        }
    }
}

/// The Sleeping Giant Inn (cell 0x133C6) with its exported collision: Orgnar and Delphine at their placed spots (on
/// the test wander until their packages run), the front door, three players by the door and four loose items
/// dropped beside them (falling, landing, pushed by the players: the rigid-body step).
pub const INN_ORGNAR: u32 = 0x13486;
pub const INN_DELPHINE: u32 = 0x13485;
pub const INN_FRONT_DOOR: u32 = 0x13419;
pub const ITEM_BASE: u32 = 3000;

pub fn inn(seed: u64, ticks: Tick, world: &crate::phys::CellWorld) -> Log {
    use crate::world::World;
    let mut state = State::new(seed);
    let ground = |x: f32, y: f32| world.ground_z(x, y, 150.0).unwrap_or(0.0);
    let door = Entity::new(DOOR_BASE, Kind::Door, INN_FRONT_DOOR, Vec3::new(-255.78, -422.47, 0.0), dmath::PI);
    state.insert(door);
    for (k, (form, x, y, yaw)) in [(INN_ORGNAR, -1312.75f32, 18.29f32, 1.7832f32), (INN_DELPHINE, -495.19, 155.0, 3.125)].into_iter().enumerate() {
        let mut e = Entity::new(NPC_BASE + k as u32, Kind::Npc, form, Vec3::new(x, y, ground(x, y)), yaw);
        e.ai.mode = mode::TEST_WANDER;
        state.insert(e);
    }
    for k in 0..4u32 {
        let (x, y) = (-330.0 + 40.0 * k as f32, -250.0);
        let mut e = Entity::new(ITEM_BASE + k, Kind::Prop, 0, Vec3::new(x, y, ground(x, y) + 60.0 + 15.0 * k as f32), 0.0);
        e.set(crate::state::flag::DYNAMIC, true);
        state.insert(e);
    }
    let mut log = Log::new(state, world.identity());
    log.ticks = ticks;
    let mut seq = Sequencer::default();
    for i in 0..3u32 {
        let (x, y) = (-300.0 + 50.0 * i as f32, -330.0);
        log.inputs.push(seq.stamp(0, None, i + 1, InputKind::Join { entity: PLAYER_BASE + i, form: 0x14, pos: Vec3::new(x, y, ground(x, y) + 2.0), yaw: 0.0 }));
    }
    for i in 0..3u32 {
        log.inputs.push(seq.stamp(1, None, i + 1, InputKind::Activate { entity: PLAYER_BASE + i, target: DOOR_BASE }));
    }
    let mut g = Rolls { seed, entity: 1, stream: stream::SCENARIO, tick: 0, n: 0 };
    random_inputs(&mut log, &mut seq, &mut g, 3, &[NPC_BASE, NPC_BASE + 1], &[DOOR_BASE], 2);
    log.sort();
    log
}

/// The ragdoll scenario (the golden `ragdoll` line, game-data free: the synthetic human on the flat floor, or the
/// game's human skeleton in the inn for `inn-ragdoll`): a player kills an NPC with ten swings (its corpse falls), the
/// server knocks two NPCs down (they stand up where they come to rest), loose items are tossed, one onto the resting
/// corpse, and the player walks through the corpse (both wake it).
/// `at`: where the scene stands (the floor's height there is `ground`).
pub fn ragdolls(seed: u64, ticks: Tick, world_id: u64, at: Vec3, ground: impl Fn(f32, f32) -> f32) -> Log {
    use crate::state::flag;
    let p = |dx: f32, dy: f32, up: f32| Vec3::new(at.x + dx, at.y + dy, ground(at.x + dx, at.y + dy) + up);
    let mut state = State::new(seed);
    for (k, dx) in [0.0f32, 120.0, -120.0].into_iter().enumerate() {
        let mut e = Entity::new(NPC_BASE + k as u32, Kind::Npc, 0x13485 + k as u32, p(dx, 0.0, 0.0), 0.3 * k as f32);
        e.set(flag::GROUNDED, true);
        state.insert(e);
    }
    let mut log = Log::new(state, world_id);
    log.ticks = ticks;
    let mut seq = Sequencer::default();
    log.inputs.push(seq.stamp(0, None, 1, InputKind::Join { entity: PLAYER_BASE, form: 0x14, pos: p(0.0, -100.0, 2.0), yaw: 0.0 }));
    // real combat (combat.rs): the player carries an Iron Sword and the victim a level-1 bandit's loadout (35 health),
    // so ten light swings kill it the way the game's numbers say
    let fighter = |name: &str| Box::new(crate::combat::presets::preset(name).expect("combat preset"));
    log.inputs.push(seq.stamp(1, None, SERVER, combat::op::Fighter { entity: PLAYER_BASE, stats: fighter("player-iron-sword") }.into()));
    log.inputs.push(seq.stamp(1, None, SERVER, combat::op::Fighter { entity: NPC_BASE, stats: fighter("bandit-l1-mace") }.into()));
    for k in 0..10u64 {
        log.inputs.push(seq.stamp(2 + 45 * k, None, 1, combat::op::Swing { entity: PLAYER_BASE, target: NPC_BASE }.into()));
    }
    log.inputs.push(seq.stamp(5, None, SERVER, ragdoll::op::Knock { entity: NPC_BASE + 1, from: p(120.0, -100.0, 0.0), magnitude: 5.0 }.into()));
    log.inputs.push(seq.stamp(20, None, SERVER, ragdoll::op::Toss { entity: ITEM_BASE, form: 0, pos: p(-120.0, 0.0, 150.0), vel: Vec3::new(40.0, 0.0, 0.0) }.into()));
    log.inputs.push(seq.stamp(700, None, SERVER, ragdoll::op::Knock { entity: NPC_BASE + 2, from: p(-40.0, 40.0, 0.0), magnitude: 8.0 }.into()));
    log.inputs.push(seq.stamp(800, None, SERVER, ragdoll::op::Toss { entity: ITEM_BASE + 1, form: 0, pos: p(0.0, 20.0, 120.0), vel: Vec3::ZERO }.into()));
    log.inputs.push(seq.stamp(850, None, 1, InputKind::Move { entity: PLAYER_BASE, fwd: 1.0, strafe: 0.0, yaw: 0.0, run: false }));
    log.inputs.push(seq.stamp(900, None, 1, InputKind::Move { entity: PLAYER_BASE, fwd: 0.0, strafe: 0.0, yaw: 0.0, run: false }));
    log.sort();
    log
}
