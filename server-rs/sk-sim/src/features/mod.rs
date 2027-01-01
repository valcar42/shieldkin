//! THE REGISTRY: the sim's features (docs/design/sim-modules.md). A feature is its own files (its rules, and its glue here
//! in features/<name>.rs); adding one means adding a line to `FEATURES` and, if it has state, to `sections!`. Nothing
//! else in the core changes.
//!
//! Every number on the wire or in the state is declared once, by the type that uses it (`InputType::CODE`,
//! `EventType::CODE`, `Section::TAG`, a feature's `whys`, `flags` and `streams`). `check()` below runs at compile time:
//! two declarations of one number fail the build here. `reserved` holds numbers branches in flight have taken; ask the
//! coordinator before taking one, and add yours here first.

pub mod combat;
pub mod items;
pub mod locks;
pub mod players;
pub mod ragdoll;
pub mod zones;

use crate::codec::{DecodeError, R, W};
use crate::feature::{Feature, Op, Section};
use crate::input::{self, Why};

/// The features, in hook order (each phase runs them in this order, and that order is part of the events' order: append).
pub const FEATURES: &[Feature] = &[
    zones::FEATURE,
    ragdoll::FEATURE,
    combat::FEATURE,
    players::FEATURE,
    locks::FEATURE,
    items::FEATURE,
];

/// Numbers branches in flight have taken (so a collision shows before they merge). Remove an entry when its feature lands.
pub mod reserved {
    pub const INPUTS: &[(u8, &str)] = &[(22, "Idle (the lead, sim/lights)")];
    pub const EVENTS: &[(u32, &str)] = &[];
    pub const SECTIONS: &[(u8, &str)] = &[(6, "idle (the lead, sim/lights)")];
    pub const FLAGS: &[(u32, &str)] = &[(512, "reserved (the coordinator)")];
}

/// The object-safe half of a section (for the encoder's loop).
trait SectionDyn {
    fn empty(&self) -> bool;
    fn put(&self, w: &mut W);
}
impl<T: Section> SectionDyn for T {
    fn empty(&self) -> bool {
        self.is_empty()
    }
    fn put(&self, w: &mut W) {
        self.encode(w)
    }
}

macro_rules! sections {
    ($($field:ident: $ty:ty),* $(,)?) => {
        /// The features' state (`State::ext`): one field per trailing section.
        #[derive(Clone, PartialEq, Debug, Default)]
        pub struct Ext {
            $(pub $field: $ty,)*
        }

        impl Ext {
            /// every section's tag and field name
            pub const TAGS: &'static [(u8, &'static str)] = &[$((<$ty as Section>::TAG, stringify!($field)),)*];

            /// The non-empty sections, each a tag byte then its encoding, tags ascending.
            pub fn encode(&self, w: &mut W) {
                #[allow(unused_mut)]
                let mut v: [(u8, &dyn SectionDyn); Ext::TAGS.len()] = [$((<$ty as Section>::TAG, &self.$field),)*];
                v.sort_unstable_by_key(|(t, _)| *t);
                for (t, s) in v {
                    if !s.empty() {
                        w.u8(t);
                        s.put(w);
                    }
                }
            }

            /// Decode the section with this tag into its field.
            #[allow(unused_variables)]
            pub fn decode_section(&mut self, tag: u8, r: &mut R) -> Result<(), DecodeError> {
                $(if tag == <$ty as Section>::TAG {
                    self.$field = <$ty as Section>::decode(r)?;
                    return Ok(());
                })*
                Err(DecodeError("unknown trailing section"))
            }

            /// The first difference, sections in tag order.
            #[allow(unused_variables)]
            pub fn first_difference(&self, o: &Ext) -> Option<(u32, String)> {
                #[allow(unused_mut)]
                let mut v: Vec<(u8, Option<(u32, String)>)> = Vec::new();
                $(v.push((<$ty as Section>::TAG, self.$field.diff(&o.$field)));)*
                v.sort_by_key(|(t, _)| *t);
                v.into_iter().find_map(|(_, d)| d)
            }
        }
    };
}

sections! {
    zones: crate::zones::Zones,
    ragdolls: ragdoll::Ragdolls,
    races: ragdoll::Races,
    combat: crate::combat::Combat,
    players: players::Players,
    locks: crate::lockpick::Locks,
    items: crate::items::Items,
}

/// The input type with this code (the core's own are decoded in input.rs).
pub fn decode_input(code: u8, r: &mut R) -> Result<Box<dyn Op>, DecodeError> {
    for f in FEATURES {
        for i in f.inputs {
            if i.code == code {
                return (i.decode)(r);
            }
        }
    }
    Err(DecodeError("bad input kind"))
}

/// Every event's name (`EventKind::name`): the core's and the features'.
pub fn event_names() -> Vec<&'static str> {
    input::CORE_EVENTS.iter().map(|(_, n)| *n).chain(FEATURES.iter().flat_map(|f| f.events.iter().map(|e| crate::feature::short((e.name)())))).collect()
}

/// A refusal reason's name (Why's Debug).
pub fn why_name(w: Why) -> Option<&'static str> {
    input::CORE_WHYS.iter().chain(FEATURES.iter().flat_map(|f| f.whys.iter())).find(|(x, _)| *x == w).map(|(_, n)| *n)
}

// ---- the compile-time check: every number declared once

const fn dup_u8(seen: &mut [bool; 256], v: u8) -> bool {
    let d = seen[v as usize];
    seen[v as usize] = true;
    d
}

const fn check() {
    // input codes (a byte)
    let mut seen = [false; 256];
    let mut k = 0;
    while k < input::code::CORE.len() {
        assert!(!dup_u8(&mut seen, input::code::CORE[k].0), "an input code is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    k = 0;
    while k < reserved::INPUTS.len() {
        assert!(!dup_u8(&mut seen, reserved::INPUTS[k].0), "an input code is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    let mut f = 0;
    while f < FEATURES.len() {
        let mut i = 0;
        while i < FEATURES[f].inputs.len() {
            assert!(!dup_u8(&mut seen, FEATURES[f].inputs[i].code), "an input code is declared twice (tests/registry.rs names them)");
            i += 1;
        }
        f += 1;
    }
    // event codes (SkEvent.kind is a byte)
    let mut seen = [false; 256];
    k = 0;
    while k < input::CORE_EVENTS.len() {
        assert!(input::CORE_EVENTS[k].0 < 256, "an event code must fit SkEvent.kind (a byte)");
        assert!(!dup_u8(&mut seen, input::CORE_EVENTS[k].0 as u8), "an event code is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    k = 0;
    while k < reserved::EVENTS.len() {
        assert!(!dup_u8(&mut seen, reserved::EVENTS[k].0 as u8), "an event code is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    f = 0;
    while f < FEATURES.len() {
        let mut i = 0;
        while i < FEATURES[f].events.len() {
            let c = FEATURES[f].events[i].code;
            assert!(c < 256, "an event code must fit SkEvent.kind (a byte)");
            assert!(!dup_u8(&mut seen, c as u8), "an event code is declared twice (tests/registry.rs names them)");
            i += 1;
        }
        f += 1;
    }
    // refusal reasons
    let mut seen = [false; 256];
    k = 0;
    while k < input::CORE_WHYS.len() {
        assert!(!dup_u8(&mut seen, input::CORE_WHYS[k].0 .0), "a refusal reason is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    f = 0;
    while f < FEATURES.len() {
        let mut i = 0;
        while i < FEATURES[f].whys.len() {
            assert!(!dup_u8(&mut seen, FEATURES[f].whys[i].0 .0), "a refusal reason is declared twice (tests/registry.rs names them)");
            i += 1;
        }
        f += 1;
    }
    // section tags
    let mut seen = [false; 256];
    k = 0;
    while k < Ext::TAGS.len() {
        assert!(!dup_u8(&mut seen, Ext::TAGS[k].0), "a state section tag is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    k = 0;
    while k < crate::state::CORE_SECTIONS.len() {
        assert!(!dup_u8(&mut seen, crate::state::CORE_SECTIONS[k].0), "a state section tag is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    k = 0;
    while k < reserved::SECTIONS.len() {
        assert!(!dup_u8(&mut seen, reserved::SECTIONS[k].0), "a state section tag is declared twice (tests/registry.rs names them)");
        k += 1;
    }
    // entity flag bits: single bits, each once
    let mut mask = 0u32;
    k = 0;
    while k < crate::state::flag::CORE.len() {
        let b = crate::state::flag::CORE[k].0;
        assert!(b.count_ones() == 1 && mask & b == 0, "an entity flag bit is declared twice or is not one bit (tests/registry.rs names them)");
        mask |= b;
        k += 1;
    }
    k = 0;
    while k < reserved::FLAGS.len() {
        let b = reserved::FLAGS[k].0;
        assert!(b.count_ones() == 1 && mask & b == 0, "an entity flag bit is declared twice or is not one bit (tests/registry.rs names them)");
        mask |= b;
        k += 1;
    }
    f = 0;
    while f < FEATURES.len() {
        let mut i = 0;
        while i < FEATURES[f].flags.len() {
            let b = FEATURES[f].flags[i].0;
            assert!(b.count_ones() == 1 && mask & b == 0, "an entity flag bit is declared twice or is not one bit (tests/registry.rs names them)");
            mask |= b;
            i += 1;
        }
        f += 1;
    }
    // rng streams (u32s: pairwise)
    let core = crate::rng::stream::CORE;
    let mut a = 0;
    while a < core.len() {
        let mut b = a + 1;
        while b < core.len() {
            assert!(core[a].0 != core[b].0, "an rng stream is declared twice (tests/registry.rs names them)");
            b += 1;
        }
        f = 0;
        while f < FEATURES.len() {
            let mut i = 0;
            while i < FEATURES[f].streams.len() {
                assert!(core[a].0 != FEATURES[f].streams[i].0, "an rng stream is declared twice (tests/registry.rs names them)");
                i += 1;
            }
            f += 1;
        }
        a += 1;
    }
    f = 0;
    while f < FEATURES.len() {
        let mut i = 0;
        while i < FEATURES[f].streams.len() {
            let mut g = f;
            while g < FEATURES.len() {
                let mut j = if g == f { i + 1 } else { 0 };
                while j < FEATURES[g].streams.len() {
                    assert!(FEATURES[f].streams[i].0 != FEATURES[g].streams[j].0, "an rng stream is declared twice (tests/registry.rs names them)");
                    j += 1;
                }
                g += 1;
            }
            i += 1;
        }
        f += 1;
    }
}

const _: () = check();
