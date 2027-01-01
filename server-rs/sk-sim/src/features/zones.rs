//! Zones (zones.rs has the rules): cells, load doors and trigger volumes. Inputs 10 Zone and 11 Cell, events 8 Cell and
//! 9 Trigger, state section 1.

use crate::codec::{DecodeError, R, W};
use crate::dmath;
use crate::feature::{event, input, Cx, Ev, EventType, Feature, Flat, InputType, Op, Section, View};
use crate::state::{EntityId, Kind, State, Vec3};
use crate::zones::{Gate, Volume, Zones};

pub const FEATURE: Feature = Feature {
    name: "zones",
    inputs: &[input::<op::Zone>(), input::<op::Cell>()],
    events: &[event::<ev::Cell>(), event::<ev::Trigger>()],
    on_leave: Some(on_leave),
    on_activate: Some(on_activate),
    tick_end: Some(tick_end),
    ..Feature::NONE
};

pub mod op {
    use super::*;

    /// The server defines a place: a load door's destination or a trigger volume's box (zones.rs). Server only.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Zone {
        pub entity: EntityId,
        pub zone: crate::zones::Zone,
    }

    impl InputType for Zone {
        const CODE: u8 = 10;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            let entity = r.u32()?;
            let v3 = |r: &mut R| -> Result<Vec3, DecodeError> { Ok(Vec3::new(r.f32()?, r.f32()?, r.f32()?)) };
            let zone = match r.u8()? {
                1 => crate::zones::Zone::Gate(Gate { cell: r.u32()?, pos: v3(r)?, yaw: r.f32()? }),
                2 => {
                    let half = v3(r)?;
                    let rot = v3(r)?;
                    let b = r.u8()?;
                    crate::zones::Zone::Volume(Volume { half, rot, sphere: b & 1 != 0, items: b & 2 != 0 })
                }
                _ => return Err(DecodeError("bad zone")),
            };
            Ok(Zone { entity, zone })
        }
    }

    impl Op for Zone {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            match &self.zone {
                crate::zones::Zone::Gate(g) => {
                    w.u8(1);
                    w.u32(g.cell);
                    w.f32(g.pos.x);
                    w.f32(g.pos.y);
                    w.f32(g.pos.z);
                    w.f32(g.yaw);
                }
                crate::zones::Zone::Volume(v) => {
                    w.u8(2);
                    for f in [v.half.x, v.half.y, v.half.z, v.rot.x, v.rot.y, v.rot.z] {
                        w.f32(f);
                    }
                    w.u8(v.sphere as u8 | (v.items as u8) << 1);
                }
            }
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            let Some(e) = cx.state.entities.get(&self.entity) else { return cx.refuse(crate::input::Why::NoSuchEntity) };
            match &self.zone {
                crate::zones::Zone::Gate(g) if e.kind == Kind::Door && g.pos.x.is_finite() && g.pos.y.is_finite() && g.pos.z.is_finite() && g.yaw.is_finite() => {
                    cx.state.ext.zones.gates.insert(self.entity, *g);
                }
                crate::zones::Zone::Volume(v) if e.kind == Kind::Trigger && [v.half.x, v.half.y, v.half.z, v.rot.x, v.rot.y, v.rot.z].iter().all(|f| f.is_finite()) => {
                    cx.state.ext.zones.volumes.insert(self.entity, *v);
                }
                _ => cx.refuse(crate::input::Why::BadValue),
            }
        }
    }

    /// The server puts an entity in a cell (a player joins or rejoins in the cell its game is in). Server only.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Cell {
        pub entity: EntityId,
        pub cell: u32,
    }

    impl InputType for Cell {
        const CODE: u8 = 11;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Cell { entity: r.u32()?, cell: r.u32()? })
        }
    }

    impl Op for Cell {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.cell);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            if !cx.state.entities.contains_key(&self.entity) {
                return cx.refuse(crate::input::Why::NoSuchEntity);
            }
            cx.state.ext.zones.cells.insert(self.entity, self.cell);
        }
    }
}

pub mod ev {
    use super::*;

    /// `entity` went through load door `door` into `cell` (its position and heading are the door's destination)
    #[derive(Clone, PartialEq, Debug)]
    pub struct Cell {
        pub entity: EntityId,
        pub door: EntityId,
        pub cell: u32,
    }

    impl EventType for Cell {
        const CODE: u32 = 8;
    }

    impl Ev for Cell {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, b: self.door, c: self.cell as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.door), num: Some(("cell", self.cell as i64)), ..View::default() }
        }
    }

    /// `who` crossed into / out of trigger volume `volume` (zones.rs): the scripts' OnTriggerEnter / OnTriggerLeave
    #[derive(Clone, PartialEq, Debug)]
    pub struct Trigger {
        pub volume: EntityId,
        pub who: EntityId,
        pub enter: bool,
    }

    impl EventType for Trigger {
        const CODE: u32 = 9;
    }

    impl Ev for Trigger {
        fn flat(&self) -> Flat {
            Flat { a: self.volume, b: self.who, c: self.enter as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.volume), open: Some(self.enter), ..View::default() }
        }
    }
}

impl Section for Zones {
    const TAG: u8 = 1;
    fn is_empty(&self) -> bool {
        Zones::is_empty(self)
    }
    fn encode(&self, w: &mut W) {
        Zones::encode(self, w)
    }
    fn decode(r: &mut R) -> Result<Self, DecodeError> {
        Zones::decode(r)
    }
    fn diff(&self, o: &Self) -> Option<(u32, String)> {
        (self != o).then(|| (u32::MAX, "zones (cells, load doors, trigger volumes)".into()))
    }
}

/// A body leaves the world: it is in no cell and inside no volume.
fn on_leave(state: &mut State, id: EntityId) {
    state.ext.zones.forget(id);
}

/// A load door: the traveller is put at the linked door's teleport marker (position and rotation). Not a toggle and no
/// animation window: a load door is no shared state, so every activation goes through.
fn on_activate(cx: &mut Cx<'_, '_>, actor: EntityId, door: EntityId) -> bool {
    let Some(g) = cx.state.ext.zones.gates.get(&door).copied() else { return false };
    let e = cx.state.entities.get_mut(&actor).unwrap();
    e.pos = g.pos;
    e.yaw = dmath::wrap_pi(g.yaw);
    e.intent = crate::state::Intent { fwd: 0.0, strafe: 0.0, yaw: e.yaw };
    e.vel = Vec3::ZERO;
    cx.state.ext.zones.cells.insert(actor, g.cell);
    cx.emit(ev::Cell { entity: actor, door, cell: g.cell });
    true
}

/// The trigger volumes' membership, one report per volume per tick (zones::update).
fn tick_end(cx: &mut Cx<'_, '_>) {
    for c in crate::zones::update(cx.state) {
        cx.emit(ev::Trigger { volume: c.volume, who: c.who, enter: c.enter });
    }
}
