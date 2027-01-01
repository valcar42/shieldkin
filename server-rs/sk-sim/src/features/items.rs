//! Items (items.rs has the rules and the state): loose items, the players' bags, what they wear, the doors' keys. Inputs
//! 25 Take and 26 Equip, events 18 ItemAdded and 19 Equipped, state section 8; a door's key unlocks it (`unlock`).

use crate::codec::{DecodeError, R, W};
use crate::feature::{event, input, Cx, Ev, EventType, Feature, Flat, InputType, Op, Section, View};
use crate::input::Why;
use crate::items::Items;
use crate::state::{flag, EntityId, Kind, State};

pub const FEATURE: Feature = Feature {
    name: "items",
    inputs: &[input::<op::Take>(), input::<op::Equip>()],
    events: &[event::<ev::ItemAdded>(), event::<ev::Equipped>()],
    on_leave: Some(on_leave),
    unlock: Some(unlock),
    ..Feature::NONE
};

pub mod op {
    use super::*;

    /// Pick up a loose item (items.rs): the first Take the server receives is granted, the others find it gone.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Take {
        pub entity: EntityId,
        pub target: EntityId,
    }

    impl InputType for Take {
        const CODE: u8 = 25;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Take { entity: r.u32()?, target: r.u32()? })
        }
    }

    impl Op for Take {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.target);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            let (entity, target) = (self.entity, self.target);
            if let Err(w) = cx.own(entity) {
                return cx.refuse(w);
            }
            let Some(t) = cx.state.entities.get(&target) else { return cx.refuse(Why::NoSuchEntity) }; // already taken: the loser's answer
            if t.kind != Kind::Prop || !t.has(flag::DYNAMIC) {
                return cx.refuse(Why::NoSuchEntity); // (a placed static is not a loose item)
            }
            if t.has(flag::DISABLED) {
                return cx.refuse(Why::Disabled);
            }
            if !crate::sim::in_reach(cx.state, &*cx.world, entity, target) {
                return cx.refuse(Why::OutOfReach);
            }
            let t = &cx.state.entities[&target];
            let (form, n) = (t.form, cx.state.ext.items.stacks.get(&target).copied().unwrap_or(1));
            // granted: the loose item is gone from the world for everyone, the stack is the taker's
            cx.state.entities.remove(&target);
            // (it stays in the trigger volumes it was in: the next zones update reports its leave, as the engine's does for a picked-up item)
            cx.state.ext.zones.cells.remove(&target);
            cx.state.ext.items.stacks.remove(&target);
            cx.state.ext.items.add(entity, form, n);
            cx.emit(ev::ItemAdded { entity, form, count: n, from: target });
        }
    }

    /// Wear (`on`) or take off a form from the bag (items.rs).
    #[derive(Clone, PartialEq, Debug)]
    pub struct Equip {
        pub entity: EntityId,
        pub form: u32,
        pub on: bool,
    }

    impl InputType for Equip {
        const CODE: u8 = 26;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Equip { entity: r.u32()?, form: r.u32()?, on: r.u8()? != 0 })
        }
    }

    impl Op for Equip {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.form);
            w.u8(self.on as u8);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            let (entity, form, on) = (self.entity, self.form, self.on);
            if let Err(w) = cx.own(entity) {
                return cx.refuse(w);
            }
            let items = &mut cx.state.ext.items;
            if on && items.count(entity, form) == 0 {
                return cx.refuse(Why::NoSuchEntity); // not in the bag
            }
            let worn = items.worn.entry(entity).or_default();
            let changed = if on { worn.insert(form) } else { worn.remove(&form) };
            if worn.is_empty() {
                items.worn.remove(&entity);
            }
            if changed {
                cx.emit(ev::Equipped { entity, form, on });
            }
        }
    }
}

pub mod ev {
    use super::*;

    /// `entity` got `count` of `form` into its bag; `from` is the loose reference it was taken from (0 none): the scripts'
    /// OnItemAdded. Flat: `c` = count << 32 | from.
    #[derive(Clone, PartialEq, Debug)]
    pub struct ItemAdded {
        pub entity: EntityId,
        pub form: u32,
        pub count: u32,
        pub from: u32,
    }
    impl EventType for ItemAdded {
        const CODE: u32 = 18;
    }
    impl Ev for ItemAdded {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, b: self.form, c: ((self.count as u64) << 32) | self.from as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), ..View::default() }
        }
    }

    /// `entity` put on (`on`) or took off `form`: the scripts' OnObjectEquipped / OnObjectUnequipped
    #[derive(Clone, PartialEq, Debug)]
    pub struct Equipped {
        pub entity: EntityId,
        pub form: u32,
        pub on: bool,
    }
    impl EventType for Equipped {
        const CODE: u32 = 19;
    }
    impl Ev for Equipped {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, b: self.form, c: self.on as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), open: Some(self.on), ..View::default() }
        }
    }
}

impl Section for Items {
    const TAG: u8 = 8;
    fn is_empty(&self) -> bool {
        Items::is_empty(self)
    }
    fn encode(&self, w: &mut W) {
        Items::encode(self, w)
    }
    fn decode(r: &mut R) -> Result<Self, DecodeError> {
        Items::decode(r)
    }
    fn diff(&self, o: &Self) -> Option<(u32, String)> {
        (self != o).then(|| (u32::MAX, "items (bags, worn, stacks)".into()))
    }
}

fn on_leave(state: &mut State, id: EntityId) {
    state.ext.items.forget(id);
}

/// TESObjectDOOR::Activate (INTERACTION.md section 5): a player holding the lock's key unlocks it ("Unlocked with <key>").
fn unlock(state: &State, actor: EntityId, door: EntityId) -> bool {
    let items = &state.ext.items;
    items.keys.get(&door).is_some_and(|k| items.count(actor, *k) > 0)
}
