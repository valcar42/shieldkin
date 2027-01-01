//! The feature interface (docs/design/sim-modules.md): how a feature plugs into the sim without editing the core.
//!
//! The core (sim.rs, input.rs, state.rs) keeps the tick loop, the entity table, the Sequencer's order, the hash and the
//! dispatch. A feature is a `Feature` constant (features/mod.rs lists them) plus the types it owns:
//! - its inputs: one struct per input code, implementing `Op` (what it does) and `InputType` (its code and decoding);
//! - its events: one struct per event code, implementing `Ev` (how the plugin and the gym see it) and `EventType`;
//! - its state: one type per trailing state section, implementing `Section` (tag, encode, decode, diff, is_empty);
//! - its hooks: what it does when a player leaves, when a door is activated, per entity each tick, and at the tick's end;
//! - its refusal reasons, entity flag bits and rng streams, declared in its `Feature`.
//! Every number is declared once, next to the type that uses it; features/mod.rs checks at compile time that no two
//! declarations share one, and tests/registry.rs prints who owns what.

use crate::codec::{DecodeError, R, W};
use crate::input::{Event, EventKind, Why, SERVER};
use crate::state::{flag, EntityId, Kind, State, Tick};
use crate::world::World;
use std::any::Any;
use std::fmt::Debug;

/// The last segment of a type's path: `sk_sim::features::combat::ev::Hit` is `Hit`.
pub fn short(path: &'static str) -> &'static str {
    path.rsplit("::").next().unwrap_or(path)
}

// ---- inputs

/// A feature's input: one struct per input code. `apply` runs at the input's (tick, seq) in the sequencer's order; it
/// validates (the server checks; a client is never the only check), changes the state and emits events through `cx`.
pub trait Op: OpDyn + Debug + Send + Sync + 'static {
    /// the entity the input is about (the one a client must own, for a client's input)
    fn entity(&self) -> EntityId;
    /// the payload, after the code byte (the wire format: never change it without a new code)
    fn encode(&self, w: &mut W);
    fn apply(&self, cx: &mut Cx<'_, '_>);
}

/// An input's number and decoding. `CODE` is its byte on the wire, declared here and nowhere else.
pub trait InputType: Op + Clone + PartialEq + Sized {
    const CODE: u8;
    fn decode(r: &mut R) -> Result<Self, DecodeError>;
}

/// The object-safe half of an input (implemented for every `InputType`; never by hand).
pub trait OpDyn {
    fn code(&self) -> u8;
    fn name(&self) -> &'static str;
    fn clone_op(&self) -> Box<dyn Op>;
    fn eq_op(&self, o: &dyn Op) -> bool;
    fn as_any(&self) -> &dyn Any;
}

impl<T: InputType> OpDyn for T {
    fn code(&self) -> u8 {
        T::CODE
    }
    fn name(&self) -> &'static str {
        short(std::any::type_name::<T>())
    }
    fn clone_op(&self) -> Box<dyn Op> {
        Box::new(self.clone())
    }
    fn eq_op(&self, o: &dyn Op) -> bool {
        o.as_any().downcast_ref::<T>().is_some_and(|o| o == self)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clone for Box<dyn Op> {
    fn clone(&self) -> Self {
        (**self).clone_op()
    }
}
impl PartialEq for Box<dyn Op> {
    fn eq(&self, o: &Self) -> bool {
        (**self).eq_op(&**o)
    }
}

/// An input code a feature owns: its decoder (the code byte is already read).
#[derive(Clone, Copy)]
pub struct InputDecl {
    pub code: u8,
    pub name: fn() -> &'static str,
    pub decode: fn(&mut R) -> Result<Box<dyn Op>, DecodeError>,
}

fn decode_op<T: InputType>(r: &mut R) -> Result<Box<dyn Op>, DecodeError> {
    Ok(Box::new(T::decode(r)?))
}

/// The declaration of input type `T` (for `Feature::inputs`).
pub const fn input<T: InputType>() -> InputDecl {
    InputDecl { code: T::CODE, name: std::any::type_name::<T>, decode: decode_op::<T> }
}

// ---- events

/// A feature's event: one struct per event code. Events are not on the wire (every game simulates them); they reach the
/// plugin flat (ffi.rs `SkEvent`) and the gym's checks through a `View`.
pub trait Ev: EvDyn + Debug + Send + Sync + 'static {
    /// the plugin's flat fields (ffi.rs `SkEvent` a, b, c, f, g); the code is `EventType::CODE`
    fn flat(&self) -> Flat;
    /// what a gym `event_count` check filters on (sk-gym check.rs): `target`, `by`, `open` and one named number
    fn view(&self) -> View;
}

/// An event's number (`SkEvent.kind`, a byte), declared here and nowhere else.
pub trait EventType: Ev + Clone + PartialEq + Sized {
    const CODE: u32;
}

/// The object-safe half of an event (implemented for every `EventType`; never by hand).
pub trait EvDyn {
    fn code(&self) -> u32;
    fn name(&self) -> &'static str;
    fn clone_ev(&self) -> Box<dyn Ev>;
    fn eq_ev(&self, o: &dyn Ev) -> bool;
    fn as_any(&self) -> &dyn Any;
}

impl<T: EventType> EvDyn for T {
    fn code(&self) -> u32 {
        T::CODE
    }
    fn name(&self) -> &'static str {
        short(std::any::type_name::<T>())
    }
    fn clone_ev(&self) -> Box<dyn Ev> {
        Box::new(self.clone())
    }
    fn eq_ev(&self, o: &dyn Ev) -> bool {
        o.as_any().downcast_ref::<T>().is_some_and(|o| o == self)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clone for Box<dyn Ev> {
    fn clone(&self) -> Self {
        (**self).clone_ev()
    }
}
impl PartialEq for Box<dyn Ev> {
    fn eq(&self, o: &Self) -> bool {
        (**self).eq_ev(&**o)
    }
}

/// An event code a feature owns.
#[derive(Clone, Copy)]
pub struct EventDecl {
    pub code: u32,
    pub name: fn() -> &'static str,
}

/// The declaration of event type `T` (for `Feature::events`).
pub const fn event<T: EventType>() -> EventDecl {
    EventDecl { code: T::CODE, name: std::any::type_name::<T> }
}

/// An event's fields for the plugin (ffi.rs `SkEvent`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flat {
    pub a: u32,
    pub b: u32,
    pub c: u64,
    pub f: f32,
    pub g: f32,
}

/// What a gym check can filter an event on. A field the event doesn't have is None and matches any filter.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View {
    pub target: Option<EntityId>,
    pub by: Option<EntityId>,
    /// `open = true|false` in a check
    pub open: Option<bool>,
    /// one named number (`cell = ..`, `what = ..`)
    pub num: Option<(&'static str, i64)>,
}

// ---- state

/// A feature's trailing state section: in the snapshot and the hash, written only when not empty (so a state that
/// doesn't use the feature encodes exactly as before it existed), tags ascending.
pub trait Section: Clone + PartialEq + Debug + Default {
    /// the section's tag byte, declared here and nowhere else
    const TAG: u8;
    fn is_empty(&self) -> bool;
    fn encode(&self, w: &mut W);
    /// the inverse of `encode`; an empty section on the wire is not canonical and is an error
    fn decode(r: &mut R) -> Result<Self, DecodeError>;
    /// the first difference, for the divergence report: (entity or u32::MAX, what). None when equal.
    fn diff(&self, o: &Self) -> Option<(u32, String)>;
}

// ---- the context hooks and inputs run in

/// The tick's event sink: events are numbered within the tick in emission order.
pub struct Out<'e> {
    pub tick: Tick,
    next: u32,
    events: &'e mut Vec<Event>,
}

impl<'e> Out<'e> {
    pub fn new(tick: Tick, events: &'e mut Vec<Event>) -> Self {
        Out { tick, next: 0, events }
    }
    pub fn emit(&mut self, kind: EventKind) {
        self.events.push(Event { tick: self.tick, seq: self.next, kind });
        self.next += 1;
    }
}

/// What an input's `apply` and a hook get: the state, the world, the event sink, and who sent the input (SERVER and 0 in
/// the tick hooks).
pub struct Cx<'a, 'e> {
    pub state: &'a mut State,
    pub world: &'a mut dyn World,
    pub out: &'a mut Out<'e>,
    pub client: u32,
    pub seq: u64,
}

impl Cx<'_, '_> {
    pub fn emit(&mut self, k: impl Into<EventKind>) {
        self.out.emit(k.into())
    }
    /// Refuse the input: its client is told why (the server's own inputs are refused silently).
    pub fn refuse(&mut self, why: Why) {
        if self.client != SERVER {
            self.out.emit(EventKind::Refused { client: self.client, input_seq: self.seq, why })
        }
    }
    /// A server-only input: refused (NotYours) from a client.
    pub fn server_only(&mut self) -> bool {
        if self.client != SERVER {
            self.refuse(Why::NotYours);
            return false;
        }
        true
    }
    /// A client may only drive its own, living player (the server also the NPCs it drives).
    pub fn own(&self, id: EntityId) -> Result<(), Why> {
        match self.state.entities.get(&id) {
            None => Err(Why::NoSuchEntity),
            // the server acts for the NPCs it drives (its AI's decisions: an NPC opening a door on its path); a game only
            // for its own player
            Some(e) if self.client == SERVER && e.kind == Kind::Npc && !e.has(flag::DEAD) => Ok(()),
            Some(e) if e.kind != Kind::Player || e.client != self.client => Err(Why::NotYours),
            Some(e) if e.has(flag::DEAD) => Err(Why::Dead),
            Some(_) => Ok(()),
        }
    }
    /// A body's actions (Move, Attack, Block, Cast): a client drives only its own player; the server's own input source
    /// drives the NPCs (its combat runtime) and may drive a player (never a client's claim).
    pub fn drive(&self, id: EntityId) -> Result<(), Why> {
        if self.client != SERVER {
            return self.own(id);
        }
        match self.state.entities.get(&id) {
            None => Err(Why::NoSuchEntity),
            Some(e) if !matches!(e.kind, Kind::Player | Kind::Npc) => Err(Why::NoSuchEntity),
            Some(e) if e.has(flag::DEAD) => Err(Why::Dead),
            Some(_) => Ok(()),
        }
    }
}

// ---- the feature

/// A feature: its numbers and its hooks. Hooks run in `features::FEATURES` order within each phase.
pub struct Feature {
    pub name: &'static str,
    pub inputs: &'static [InputDecl],
    pub events: &'static [EventDecl],
    /// refusal reasons it adds (`impl Why { pub const X: Why = Why(n); }` next to the feature)
    pub whys: &'static [(Why, &'static str)],
    /// entity flag bits it owns
    pub flags: &'static [(u32, &'static str)],
    /// rng streams it owns
    pub streams: &'static [(u32, &'static str)],
    /// a player left (its entity is already gone): forget it
    pub on_leave: Option<fn(&mut State, EntityId)>,
    /// `actor` activates door `target` (in reach, not disabled, not locked): true if the feature took the activation
    /// (zones: a load door), so the door doesn't toggle
    pub on_activate: Option<fn(&mut Cx<'_, '_>, EntityId, EntityId) -> bool>,
    /// `actor` activates locked door `target`: true unlocks it (items: the actor holds its key), then the activation goes on
    pub unlock: Option<fn(&State, EntityId, EntityId) -> bool>,
    /// once per entity per tick, in id order, before the AI and the movement
    pub tick_entity: Option<fn(&mut Cx<'_, '_>, EntityId)>,
    /// once per tick after every entity moved, before the world's physics step (combat: shouts' cones in flight)
    pub tick_moved: Option<fn(&mut Cx<'_, '_>)>,
    /// once per tick after the world's physics step
    pub tick_end: Option<fn(&mut Cx<'_, '_>)>,
}

impl Feature {
    /// A feature with nothing: `Feature { name: "x", inputs: .., ..Feature::NONE }`.
    pub const NONE: Feature = Feature { name: "", inputs: &[], events: &[], whys: &[], flags: &[], streams: &[], on_leave: None, on_activate: None, unlock: None, tick_entity: None, tick_moved: None, tick_end: None };
}
