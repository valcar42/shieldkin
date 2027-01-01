//! The rest gauntlet (docs/design/ragdoll.md "Gauntlet round 5"): a corpse must settle once and then stay asleep, with
//! characters standing around it and furniture beside it, and with an item dropped on it or against it. A corpse that
//! wakes again with nothing touching it is a twitching body on every screen (the golden inn-ragdoll corpse woke every
//! 28 ticks in round 4b: an item leaning on it lost its support whenever it rested).
//!
//! Each case: a man killed by a blow (+Y, the gauntlet's push line, his facing turned instead), the bystanders standing
//! still from the start, the item dropped after his first rest. Measured from the last disturbance (the death, or the
//! item's landing and the wake it caused): `settle` (seconds to rest), then over `HOLD_S` seconds the wakes, how far
//! any bone moved, and whether he is at rest at the end.

use super::*;
use crate::features::ragdoll::op;
use crate::input::{Input, SERVER};

/// After the last disturbance a corpse rests within SETTLE_S and then stays asleep, bones bit-identical, for HOLD_S.
pub const SETTLE_S: f32 = 8.0;
pub const HOLD_S: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    /// the gauntlet's synthetic surroundings (a wall, a table, a ledge, a doorway in the fall line)
    Synth(Place),
    /// the Sleeping Giant Inn's floor (game units): the golden scene's west end, Orgnar's bar, Delphine's table, by the door
    Inn(i32, i32),
}

pub const INN_SPOTS: [(i32, i32); 4] = [(-950, 0), (-1312, 18), (-495, 155), (-330, -250)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bystanders {
    None,
    /// one player standing 0.7 m to his right
    Beside,
    /// three: left, right and behind (0.7-0.8 m)
    Ring,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extra {
    None,
    /// a loose item dropped from 1.2 m onto his chest once he rests
    ItemOn,
    /// dropped 0.3 m beside his centre (it lands against a limb: the round-5 bug)
    ItemLean,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RestCase {
    pub id: u32,
    pub spot: Spot,
    pub facing: u16,
    pub bystanders: Bystanders,
    pub extra: Extra,
}

impl RestCase {
    pub fn label(&self) -> String {
        let at = match self.spot {
            Spot::Synth(p) => p.name().to_string(),
            Spot::Inn(x, y) => format!("inn({x},{y})"),
        };
        format!("#{} rest at {at} facing {} bystanders {:?} {:?}", self.id, self.facing, self.bystanders, self.extra)
    }
}

/// Every rest case (the inn's only where its collision cache is on this machine).
pub fn cases() -> Vec<RestCase> {
    let mut spots: Vec<Spot> = Place::ALL.iter().map(|p| Spot::Synth(*p)).collect();
    if crate::npz::find_cell(crate::npz::INN_SITE).is_some() {
        spots.extend(INN_SPOTS.iter().map(|&(x, y)| Spot::Inn(x, y)));
    }
    let mut out = vec![];
    for spot in spots {
        for facing in [0u16, 90, 180, 270] {
            for bystanders in [Bystanders::None, Bystanders::Beside, Bystanders::Ring] {
                for extra in [Extra::None, Extra::ItemOn, Extra::ItemLean] {
                    out.push(RestCase { id: out.len() as u32, spot, facing, bystanders, extra });
                }
            }
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct RestOutcome {
    pub label: String,
    pub supported: bool,
    /// seconds from the last disturbance to rest (None: never)
    pub settle: Option<f32>,
    /// rest -> awake transitions in the hold
    pub wakes: u32,
    /// the largest move of any bone over the hold (metres)
    pub moved: f32,
    pub at_rest_end: bool,
    pub fails: Vec<String>,
}

fn world_for(spot: Spot) -> Option<(CellWorld, Vec3)> {
    match spot {
        Spot::Synth(p) => Some((p.world(), Vec3::ZERO)),
        Spot::Inn(x, y) => {
            let path = crate::npz::find_cell(crate::npz::INN_SITE)?;
            let cell = crate::npz::CellCollision::load(&path).ok()?;
            let w = CellWorld::new(&cell);
            let z = w.ground_z(x as f32, y as f32, 150.0).unwrap_or(0.0);
            Some((w, Vec3::new(x as f32, y as f32, z)))
        }
    }
}

pub fn run(case: &RestCase, skeletons: &std::sync::Arc<Skeletons>) -> RestOutcome {
    let mut o = RestOutcome { label: case.label(), supported: true, ..Default::default() };
    let Some((w, at)) = world_for(case.spot) else {
        o.supported = false;
        return o;
    };
    let mut w = w.with_skeletons(skeletons.clone());
    let u = UNITS_PER_M;
    let mut st = State::new(0x7e57_0000 + case.id as u64);
    let yaw = (case.facing as f32).to_radians();
    let mut e = Entity::new(1, Kind::Npc, 0x13486, at, yaw);
    e.set(flag::GROUNDED, true);
    st.insert(e);
    let around: &[(f32, f32)] = match case.bystanders {
        Bystanders::None => &[],
        Bystanders::Beside => &[(0.7, 0.0)],
        Bystanders::Ring => &[(-0.7, 0.0), (0.7, 0.0), (0.0, -0.8)],
    };
    for (k, &(dx, dy)) in around.iter().enumerate() {
        let (x, y) = (at.x + dx * u, at.y + dy * u);
        let z = w.ground_z(x, y, at.z + 150.0).unwrap_or(at.z);
        let mut p = Entity::new(10 + k as u32, Kind::Player, 0x14, Vec3::new(x, y, z), 0.0);
        p.client = 1 + k as u32;
        st.insert(p);
    }
    st.entities.get_mut(&1).unwrap().health = 0.0;
    let hit = Vec3::new(at.x, at.y, at.z + 100.0);
    if !w.start_ragdoll(&mut st, 1, &Cause::Death { hit_pos: hit, hit_dir: Vec3::new(0.0, 1.0, 0.0), damage: 10.0, mult: 1.0, ranged: false, attacker: true }) {
        o.supported = false;
        return o;
    }
    st.entities.get_mut(&1).unwrap().set(flag::DEAD, true);
    let mut ev = vec![];
    let settle_ticks = (SETTLE_S / DT) as u64;
    let hold_ticks = (HOLD_S / DT) as u64;
    let rest = |st: &State| st.ext.ragdolls.get(&1).is_some_and(|r| r.rest);
    // the death: rest within SETTLE_S
    let mut from = st.tick;
    while !rest(&st) && st.tick < from + settle_ticks {
        step(&mut st, &mut w, &mut NoBrain, &[], &mut ev);
    }
    if !rest(&st) {
        o.fails.push(format!("never rested after the death ({SETTLE_S} s)"));
        return o;
    }
    o.settle = Some((st.tick - from) as f32 * DT);
    if case.extra != Extra::None {
        // the item: dropped on (or beside) his bones' centre, from 1.2 m; it lands, may wake him; then he rests again
        let c = crate::state::RagdollState::centroid(&st.ext.ragdolls[&1].bones);
        let dx = if case.extra == Extra::ItemLean { 0.3 } else { 0.0 };
        let pos = Vec3::new((c[0] + dx) * u, c[1] * u, (c[2] + 1.2) * u);
        let toss = Input { tick: st.tick, seq: 1, client: SERVER, kind: op::Toss { entity: 50, form: 0, pos, vel: Vec3::ZERO }.into() };
        step(&mut st, &mut w, &mut NoBrain, &[toss], &mut ev);
        // the item falls ~0.5 s; the last disturbance is its landing: from then the corpse settles (again) and holds
        from = st.tick;
        for _ in 0..(1.0 / DT) as u64 {
            step(&mut st, &mut w, &mut NoBrain, &[], &mut ev);
        }
        // settled: the corpse at rest and the item still (it holds its pose once calm: phys.rs ITEM_CALM_LIN)
        // (still for REST_TICKS running, the corpse's own rest window: one held tick is not settled. An item perched on a
        // limb at the calm bound is held a tick, then slides on (round 6: #88's item, held one tick at the end of its settle,
        // slid 1.7 units off the corpse's arm in the hold and woke him; the hold's "nothing touching it" was the item))
        let still = |st: &State| st.entities.get(&50).is_none_or(|i| i.vel == Vec3::ZERO && i.angvel == Vec3::ZERO);
        let mut calm_for = 0u16;
        while calm_for < crate::phys::REST_TICKS && st.tick < from + settle_ticks {
            step(&mut st, &mut w, &mut NoBrain, &[], &mut ev);
            calm_for = if rest(&st) && still(&st) { calm_for + 1 } else { 0 };
        }
        if calm_for < crate::phys::REST_TICKS {
            o.fails.push(format!("never rested again after the item ({SETTLE_S} s)"));
            return o;
        }
        o.settle = Some((st.tick - from) as f32 * DT);
    }
    let mut bones0 = st.ext.ragdolls[&1].bones.clone();
    let mut was = true;
    let mut excused = false; // (woken by a character moving beside him: his pose counted afresh once he rests again)
    for _ in 0..hold_ticks {
        // (a character moving beside him this tick is something touching him: #312 at inn(-330,-250), round 19: the ring's west
        // bystander dropped into the fire pit's hole 300 units a second beside the corpse and woke it; with the joints' friction the
        // corpse rests 1 s sooner, while that bystander still falls past it)
        let before: Vec<(crate::state::EntityId, Vec3)> = st.entities.iter().filter(|(id, _)| !st.ext.ragdolls.contains_key(id)).map(|(id, e)| (*id, e.pos)).collect();
        step(&mut st, &mut w, &mut NoBrain, &[], &mut ev);
        let near_mover = st.ext.ragdolls.get(&1).is_some_and(|r| {
            let c = crate::state::RagdollState::centroid(&r.bones);
            let c = Vec3::new(c[0] * crate::phys::UNITS_PER_M, c[1] * crate::phys::UNITS_PER_M, c[2] * crate::phys::UNITS_PER_M);
            before.iter().any(|(id, p)| st.entities.get(id).is_some_and(|e| e.pos.sub(*p).len() > 1.0 && e.pos.sub(c).len() < 150.0))
        });
        let now = rest(&st);
        if was && !now {
            if near_mover {
                excused = true;
            } else {
                o.wakes += 1;
            }
        }
        if excused && now && !was {
            excused = false;
            bones0 = st.ext.ragdolls[&1].bones.clone();
        }
        was = now;
        if let Some(r) = st.ext.ragdolls.get(&1).filter(|_| !excused) {
            for (a, b) in r.bones.iter().zip(&bones0) {
                let (dx, dy, dz) = (a.pos[0] - b.pos[0], a.pos[1] - b.pos[1], a.pos[2] - b.pos[2]);
                let d = dmath::sqrt(dx * dx + dy * dy + dz * dz);
                o.moved = o.moved.max(d);
            }
        }
    }
    o.at_rest_end = rest(&st);
    if o.wakes > 0 {
        o.fails.push(format!("woke {} times in {HOLD_S} s with nothing touching it", o.wakes));
    }
    if o.moved > 0.0 {
        o.fails.push(format!("a bone moved {:.3} m after rest", o.moved));
    }
    if !o.at_rest_end {
        o.fails.push("not at rest at the end".into());
    }
    o
}
