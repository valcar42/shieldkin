//! Inputs (up: a client's own player's input and intents, or the server's own setup) and events (down: what the sim
//! decided). Both are totally ordered by `(tick, seq)`: the server's sequencer stamps every input with the tick it is
//! applied at and a global sequence number, and the log of stamped inputs plus the initial state is the whole truth.

use crate::codec::{DecodeError, R, W};
use crate::state::{EntityId, Kind, Tick, Vec3};

/// The server itself (setup, scenario spawns, the NPCs' AI). Clients are numbered from 1. Only the server's own input
/// source stamps SERVER: a client's inputs carry its connection's number, whatever they claim.
pub const SERVER: u32 = 0;

// The wire numbers: the core's are below (`code`, CORE_EVENTS, CORE_WHYS); each feature declares its own next to its types
// (features/mod.rs is the registry, and checks at compile time that no number is declared twice; tests/registry.rs lists
// who owns what).
// Outside this registry, assigned by the coordinator all the same: the `ShieldKin.Show` command's kinds (server-rs/src/present.rs's
// header): 1 anim, 2 attack, 3 launch, 4 place, 5 sound, 6 say (r899), 7 look (r921, 2026-12-21).

/// The core's input codes. Features' inputs carry their own (`feature::InputType::CODE`).
pub mod code {
    pub const SPAWN: u8 = 1;
    pub const JOIN: u8 = 2;
    pub const LEAVE: u8 = 3;
    pub const MOVE: u8 = 4;
    pub const ACTIVATE: u8 = 5;
    pub const PLACE: u8 = 7;
    pub const PACKAGE: u8 = 8;
    pub const ACTIVITY: u8 = 9;
    pub const FLAG: u8 = 12;
    pub const CORE: &[(u8, &str)] = &[(SPAWN, "Spawn"), (JOIN, "Join"), (LEAVE, "Leave"), (MOVE, "Move"), (ACTIVATE, "Activate"), (PLACE, "Place"), (PACKAGE, "Package"), (ACTIVITY, "Activity"), (FLAG, "Flag")];
}

/// The core's event codes (`EventKind::code`).
pub const CORE_EVENTS: &[(u32, &str)] = &[(1, "Joined"), (2, "Left"), (3, "Door"), (4, "Refused"), (10, "Activated")];

#[derive(Clone, PartialEq, Debug)]
pub enum InputKind {
    /// a server-side placement (the cell's NPCs, doors, props)
    Spawn { entity: EntityId, kind: Kind, form: u32, pos: Vec3, yaw: f32, flags: u32 },
    /// a client's player enters the region
    Join { entity: EntityId, form: u32, pos: Vec3, yaw: f32 },
    Leave { entity: EntityId },
    /// locomotion: stick (forward, strafe in [-1, 1]) and heading; latest wins
    Move { entity: EntityId, fwd: f32, strafe: f32, yaw: f32, run: bool },
    /// activate a reference (a door, a lever...): the server resolves reach, locks and races
    Activate { entity: EntityId, target: EntityId },
    /// the server places a player where its game says it is (the game moves the local player; its pose stream is the
    /// input, sampled by the server: replication decision 2026-11-02). Server only.
    Place { entity: EntityId, pos: Vec3, yaw: f32 },
    /// the server's AI decision: an NPC's active package (packages.rs). Server only; games take it as given, so they
    /// need no AI data and their sims stay the server's.
    Package { entity: EntityId, package: u32 },
    /// the server's AI decision: start an activity on `target` (a placed reference; 0 = a point) at `pos`, taking it if
    /// `furniture`; `kind` = the sandbox activity (ai::sandbox::Activity), 255 = stop it and get up. Server only.
    Activity { entity: EntityId, kind: u8, target: u32, pos: Vec3, furniture: bool },
    /// a script changed a reference's state: `flag` (OPEN, LOCKED or DISABLED) set absolutely, never toggled. Server only.
    Flag { entity: EntityId, flag: u32, on: bool },
    /// a feature's input (features/: its own type, code and rules)
    Feature(Box<dyn crate::feature::Op>),
}

impl<T: crate::feature::InputType> From<T> for InputKind {
    fn from(op: T) -> InputKind {
        InputKind::Feature(Box::new(op))
    }
}

impl InputKind {
    /// The entity the input is about.
    pub fn entity(&self) -> EntityId {
        match self {
            InputKind::Spawn { entity, .. }
            | InputKind::Join { entity, .. }
            | InputKind::Leave { entity }
            | InputKind::Move { entity, .. }
            | InputKind::Activate { entity, .. }
            | InputKind::Place { entity, .. }
            | InputKind::Package { entity, .. }
            | InputKind::Activity { entity, .. }
            | InputKind::Flag { entity, .. } => *entity,
            InputKind::Feature(op) => op.entity(),
        }
    }

    /// This input as feature input type `T`, if it is one.
    pub fn get<T: crate::feature::InputType>(&self) -> Option<&T> {
        match self {
            InputKind::Feature(op) => op.as_any().downcast_ref::<T>(),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Input {
    pub tick: Tick,
    pub seq: u64,
    pub client: u32,
    pub kind: InputKind,
}

impl Input {
    pub fn encode(&self, w: &mut W) {
        w.u64(self.tick);
        w.u64(self.seq);
        w.u32(self.client);
        match &self.kind {
            InputKind::Spawn { entity, kind, form, pos, yaw, flags } => {
                w.u8(code::SPAWN);
                w.u32(*entity);
                w.u8(*kind as u8);
                w.u32(*form);
                w.f32(pos.x);
                w.f32(pos.y);
                w.f32(pos.z);
                w.f32(*yaw);
                w.u32(*flags);
            }
            InputKind::Join { entity, form, pos, yaw } => {
                w.u8(code::JOIN);
                w.u32(*entity);
                w.u32(*form);
                w.f32(pos.x);
                w.f32(pos.y);
                w.f32(pos.z);
                w.f32(*yaw);
            }
            InputKind::Leave { entity } => {
                w.u8(code::LEAVE);
                w.u32(*entity);
            }
            InputKind::Move { entity, fwd, strafe, yaw, run } => {
                w.u8(code::MOVE);
                w.u32(*entity);
                w.f32(*fwd);
                w.f32(*strafe);
                w.f32(*yaw);
                w.u8(*run as u8);
            }
            InputKind::Activate { entity, target } => {
                w.u8(code::ACTIVATE);
                w.u32(*entity);
                w.u32(*target);
            }
            InputKind::Activity { entity, kind, target, pos, furniture } => {
                w.u8(code::ACTIVITY);
                w.u32(*entity);
                w.u8(*kind);
                w.u32(*target);
                w.f32(pos.x);
                w.f32(pos.y);
                w.f32(pos.z);
                w.u8(*furniture as u8);
            }
            InputKind::Package { entity, package } => {
                w.u8(code::PACKAGE);
                w.u32(*entity);
                w.u32(*package);
            }
            InputKind::Flag { entity, flag, on } => {
                w.u8(code::FLAG);
                w.u32(*entity);
                w.u32(*flag);
                w.u8(*on as u8);
            }
            InputKind::Place { entity, pos, yaw } => {
                w.u8(code::PLACE);
                w.u32(*entity);
                w.f32(pos.x);
                w.f32(pos.y);
                w.f32(pos.z);
                w.f32(*yaw);
            }
            InputKind::Feature(op) => {
                w.u8(op.code());
                op.encode(w);
            }
        }
    }

    pub fn decode(r: &mut R) -> Result<Input, DecodeError> {
        let (tick, seq, client) = (r.u64()?, r.u64()?, r.u32()?);
        let v3 = |r: &mut R| -> Result<Vec3, DecodeError> { Ok(Vec3::new(r.f32()?, r.f32()?, r.f32()?)) };
        let kind = match r.u8()? {
            code::SPAWN => {
                let entity = r.u32()?;
                let kind = match r.u8()? {
                    1 => Kind::Player,
                    2 => Kind::Npc,
                    3 => Kind::Door,
                    4 => Kind::Prop,
                    5 => Kind::Trigger,
                    6 => Kind::Activator,
                    _ => return Err(DecodeError("bad kind")),
                };
                InputKind::Spawn { entity, kind, form: r.u32()?, pos: v3(r)?, yaw: r.f32()?, flags: r.u32()? }
            }
            code::JOIN => InputKind::Join { entity: r.u32()?, form: r.u32()?, pos: v3(r)?, yaw: r.f32()? },
            code::LEAVE => InputKind::Leave { entity: r.u32()? },
            code::MOVE => InputKind::Move { entity: r.u32()?, fwd: r.f32()?, strafe: r.f32()?, yaw: r.f32()?, run: r.u8()? != 0 },
            code::ACTIVATE => InputKind::Activate { entity: r.u32()?, target: r.u32()? },
            code::PLACE => InputKind::Place { entity: r.u32()?, pos: v3(r)?, yaw: r.f32()? },
            code::PACKAGE => InputKind::Package { entity: r.u32()?, package: r.u32()? },
            code::ACTIVITY => InputKind::Activity { entity: r.u32()?, kind: r.u8()?, target: r.u32()?, pos: v3(r)?, furniture: r.u8()? != 0 },
            code::FLAG => InputKind::Flag { entity: r.u32()?, flag: r.u32()?, on: r.u8()? != 0 },
            c => InputKind::Feature(crate::features::decode_input(c, r)?),
        };
        Ok(Input { tick, seq, client, kind })
    }
}

/// Why an input was refused (sent back to its client as `refused(intent, why)`): a byte. The core's reasons are below; a
/// feature adds its own with `impl Why { pub const X: Why = Why(n); }` and lists them in its `Feature::whys`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Why(pub u8);

#[allow(non_upper_case_globals)]
impl Why {
    pub const NotYours: Why = Why(1);
    pub const NoSuchEntity: Why = Why(2);
    pub const OutOfReach: Why = Why(3);
    /// a contested target another input already took this window (a lost race)
    pub const Busy: Why = Why(4);
    pub const Locked: Why = Why(5);
    pub const Exists: Why = Why(6);
    pub const BadValue: Why = Why(7);
    pub const Dead: Why = Why(8);
    /// a reference a script disabled
    pub const Disabled: Why = Why(9);
}

/// The core's refusal reasons.
pub const CORE_WHYS: &[(Why, &str)] = &[
    (Why::NotYours, "NotYours"),
    (Why::NoSuchEntity, "NoSuchEntity"),
    (Why::OutOfReach, "OutOfReach"),
    (Why::Busy, "Busy"),
    (Why::Locked, "Locked"),
    (Why::Exists, "Exists"),
    (Why::BadValue, "BadValue"),
    (Why::Dead, "Dead"),
    (Why::Disabled, "Disabled"),
];

impl std::fmt::Debug for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match crate::features::why_name(*self) {
            Some(n) => f.write_str(n),
            None => write!(f, "Why({})", self.0),
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum EventKind {
    Joined { client: u32, entity: EntityId },
    Left { client: u32, entity: EntityId },
    /// absolute ("open = 1"), never a toggle; `by` is the activating entity
    Door { door: EntityId, open: bool, by: EntityId },
    Refused { client: u32, input_seq: u64, why: Why },
    /// `by` activated activator `target`: the scripts' OnActivate (the host runs them; the sim decides nothing more)
    Activated { target: EntityId, by: EntityId },
    /// a feature's event (features/: its own type and code)
    Feature(Box<dyn crate::feature::Ev>),
}

impl<T: crate::feature::EventType> From<T> for EventKind {
    fn from(e: T) -> EventKind {
        EventKind::Feature(Box::new(e))
    }
}

/// A reliable, exactly-once event: `(tick, seq)` with seq counting within the tick.
#[derive(Clone, PartialEq, Debug)]
pub struct Event {
    pub tick: Tick,
    pub seq: u32,
    pub kind: EventKind,
}

impl EventKind {
    /// The event's number on the wire to the plugin (ffi.rs `SkEvent.kind`), assigned centrally: tests/registry.rs checks no two
    /// kinds share one.
    pub fn code(&self) -> u32 {
        match self {
            EventKind::Joined { .. } => 1,
            EventKind::Left { .. } => 2,
            EventKind::Door { .. } => 3,
            EventKind::Refused { .. } => 4,
            EventKind::Activated { .. } => 10,
            EventKind::Feature(e) => e.code(),
        }
    }

    /// This event as feature event type `T`, if it is one.
    pub fn get<T: crate::feature::EventType>(&self) -> Option<&T> {
        match self {
            EventKind::Feature(e) => e.as_any().downcast_ref::<T>(),
            _ => None,
        }
    }

    /// The event's name (its type's): what a gym check's `event = ".."` names.
    pub fn name(&self) -> &'static str {
        match self {
            EventKind::Joined { .. } => "Joined",
            EventKind::Left { .. } => "Left",
            EventKind::Door { .. } => "Door",
            EventKind::Refused { .. } => "Refused",
            EventKind::Activated { .. } => "Activated",
            EventKind::Feature(e) => e.name(),
        }
    }

    /// The plugin's flat fields (ffi.rs `SkEvent`).
    pub fn flat(&self) -> crate::feature::Flat {
        use crate::feature::Flat;
        let mut v = Flat::default();
        match *self {
            EventKind::Joined { client, entity } => (v.a, v.b) = (client, entity),
            EventKind::Left { client, entity } => (v.a, v.b) = (client, entity),
            EventKind::Door { door, open, by } => (v.a, v.b, v.c) = (door, by, open as u64),
            EventKind::Refused { client, input_seq, why } => (v.a, v.b, v.c) = (client, why.0 as u32, input_seq),
            EventKind::Activated { target, by } => (v.a, v.b) = (target, by),
            EventKind::Feature(ref e) => v = e.flat(),
        }
        v
    }

    /// What a gym check filters on (sk-gym check.rs). Refused is filtered by its reason instead (`why`).
    pub fn view(&self) -> crate::feature::View {
        use crate::feature::View;
        let n = None;
        match *self {
            EventKind::Joined { .. } | EventKind::Left { .. } | EventKind::Refused { .. } => View::default(),
            EventKind::Door { door, open, .. } => View { target: Some(door), by: n, open: Some(open), num: None },
            EventKind::Activated { target, .. } => View { target: Some(target), ..View::default() },
            EventKind::Feature(ref e) => e.view(),
        }
    }
}
