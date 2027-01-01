//! The players' reported state (detection's player inputs, the lead's sim/lights): what each game says of its own player
//! (sneaking, running, Sneak skill, equipped weight, level, race, sex). Input 13 PlayerState, state section 5, flags
//! SNEAKING and STATE_KNOWN. Server only: the server stamps what the game reported, like `Place`.

use crate::codec::{DecodeError, R, W};
use crate::feature::{input, Cx, Feature, InputType, Op, Section};
use crate::state::{flag, EntityId, Kind};
use std::collections::BTreeMap;

/// a player sneaking (its game's own state, reported as input)
pub const SNEAKING: u32 = 2048;
/// the player's state was reported at least once (else detection can't use it)
pub const STATE_KNOWN: u32 = 4096;

pub const FEATURE: Feature = Feature {
    name: "players",
    inputs: &[input::<op::PlayerState>()],
    flags: &[(SNEAKING, "SNEAKING"), (STATE_KNOWN, "STATE_KNOWN")],
    tick_end: Some(tick_end),
    ..Feature::NONE
};

/// One player's reported state (`State::ext.players`). Sneaking and running are its entity's flags (SNEAKING, RUN).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Reported {
    /// the player's Sneak skill and equipped armour weight, as its game reports them (detection reads them)
    pub sneak_skill: f32,
    pub equipped_weight: f32,
    /// the player's character level (auto-calculated NPCs scale with it)
    pub level: u16,
    /// the player's race and sex (its height: detection's eye points)
    pub race: u32,
    pub female: bool,
}

/// The reported state of the players whose games reported it (entities with STATE_KNOWN). Section 5.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Players(pub BTreeMap<EntityId, Reported>);

impl std::ops::Deref for Players {
    type Target = BTreeMap<EntityId, Reported>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for Players {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

pub mod op {
    use super::*;

    /// A player's own state from its game (sneaking, running, Sneak skill, equipped weight): what NPCs' detection reads.
    #[derive(Clone, PartialEq, Debug)]
    pub struct PlayerState {
        pub entity: EntityId,
        pub sneaking: bool,
        pub running: bool,
        pub sneak_skill: f32,
        pub equipped_weight: f32,
        pub level: u16,
        pub race: u32,
        pub female: bool,
    }

    impl InputType for PlayerState {
        const CODE: u8 = 13;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            let entity = r.u32()?;
            let b = r.u8()?;
            Ok(PlayerState { entity, sneaking: b & 1 != 0, running: b & 2 != 0, sneak_skill: r.f32()?, equipped_weight: r.f32()?, level: r.u16()?, race: r.u32()?, female: b & 4 != 0 })
        }
    }

    impl Op for PlayerState {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u8(self.sneaking as u8 | (self.running as u8) << 1 | (self.female as u8) << 2);
            w.f32(self.sneak_skill);
            w.f32(self.equipped_weight);
            w.u16(self.level);
            w.u32(self.race);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            if !(self.sneak_skill.is_finite() && self.equipped_weight.is_finite()) {
                return;
            }
            if let Some(e) = cx.state.entities.get_mut(&self.entity).filter(|e| e.kind == Kind::Player) {
                e.set(SNEAKING, self.sneaking);
                e.set(flag::RUN, self.running);
                e.set(STATE_KNOWN, true);
                let r = Reported { sneak_skill: self.sneak_skill.clamp(0.0, 100.0), equipped_weight: self.equipped_weight.max(0.0), level: self.level, race: self.race, female: self.female };
                cx.state.ext.players.insert(self.entity, r);
            }
        }
    }
}

/// A player that left takes its report with it (the section holds only the entities with STATE_KNOWN).
fn tick_end(cx: &mut Cx<'_, '_>) {
    if !cx.state.ext.players.is_empty() {
        let ents = &cx.state.entities;
        cx.state.ext.players.retain(|id, _| ents.get(id).is_some_and(|e| e.has(STATE_KNOWN)));
    }
}

impl Section for Players {
    const TAG: u8 = 5;
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn encode(&self, w: &mut W) {
        w.u32(self.0.len() as u32);
        for (id, p) in &self.0 {
            w.u32(*id);
            w.f32(p.sneak_skill);
            w.f32(p.equipped_weight);
            w.u16(p.level);
            w.u32(p.race);
            w.u8(p.female as u8);
        }
    }
    fn decode(r: &mut R) -> Result<Self, DecodeError> {
        let mut m = BTreeMap::new();
        for _ in 0..r.u32()? {
            let id = r.u32()?;
            m.insert(id, Reported { sneak_skill: r.f32()?, equipped_weight: r.f32()?, level: r.u16()?, race: r.u32()?, female: r.u8()? != 0 });
        }
        Ok(Players(m))
    }
    fn diff(&self, o: &Self) -> Option<(u32, String)> {
        let ids: std::collections::BTreeSet<_> = self.keys().chain(o.keys()).copied().collect();
        ids.into_iter().find(|id| self.get(id) != o.get(id)).map(|id| (id, "reported player state".into()))
    }
}
