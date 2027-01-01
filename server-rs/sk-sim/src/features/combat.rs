//! Combat (combat.rs has the rules, ai/fight.rs the NPCs' runtime): inputs 6 Swing (the legacy alias of a light right
//! attack), 16 Attack, 17 Block, 18 Cast, 19 Fighter, 23 Detect and 24 Shout; events 5 Swing, 6 Hit, 7 Miss, 12 Stagger, 13 Recoil, 14 Death,
//! 15 Block and 17 Struck; refusals 10 NoStamina, 11 Staggered, 12 NoMagicka and 13 VoiceRecovery; state section 4 (the fighters).

use crate::codec::{DecodeError, R, W};
use crate::combat::Combat;
use crate::feature::{event, input, Cx, Ev, EventType, Feature, Flat, InputType, Op, Section, View};
use crate::input::{EventKind, Why};
use crate::state::{EntityId, Kind, State, Tick, Vec3};

pub const FEATURE: Feature = Feature {
    name: "combat",
    inputs: &[input::<op::Swing>(), input::<op::Attack>(), input::<op::Block>(), input::<op::Cast>(), input::<op::Fighter>(), input::<op::Detect>(), input::<op::Shout>()],
    events: &[event::<ev::Swing>(), event::<ev::Hit>(), event::<ev::Miss>(), event::<ev::Stagger>(), event::<ev::Recoil>(), event::<ev::Death>(), event::<ev::Block>(), event::<ev::Struck>()],
    whys: &[(Why::NoStamina, "NoStamina"), (Why::Staggered, "Staggered"), (Why::NoMagicka, "NoMagicka"), (Why::VoiceRecovery, "VoiceRecovery")],
    on_leave: Some(on_leave),
    tick_entity: Some(tick_entity),
    tick_moved: Some(tick_moved),
    ..Feature::NONE
};

#[allow(non_upper_case_globals)]
impl Why {
    /// an attack with a stamina cost while the stamina is at 0 (+0x646020)
    pub const NoStamina: Why = Why(10);
    /// staggered or recoiling: no attack, no guard
    pub const Staggered: Why = Why(11);
    /// a cast with magicka below the spell's cost
    pub const NoMagicka: Why = Why(12);
    /// a shout while the voice recovers (ActorMagicCaster +0x5465A0, reason 8)
    pub const VoiceRecovery: Why = Why(13);
}

pub mod op {
    use super::*;

    /// A melee swing at a target: the LEGACY ALIAS of Attack { kind: 0 (light), left: false }, resolved by the same code
    /// path; delete it once the plugin sends Attack.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Swing {
        pub entity: EntityId,
        pub target: EntityId,
    }

    impl InputType for Swing {
        const CODE: u8 = 6;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Swing { entity: r.u32()?, target: r.u32()? })
        }
    }

    impl Op for Swing {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.target);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if let Err(w) = cx.drive(self.entity).and_then(|()| crate::combat::start(cx.state, self.entity, self.target, 0, false, &mut |k| cx.out.emit(k))) {
                cx.refuse(w);
            }
        }
    }

    /// An attack at a target (0: at nothing): `kind` 0 light, 1 power, 2 bash, 3 power bash (combat.rs `Kind`); sent
    /// while blocking it is a bash. A player's own, or the server's for an NPC.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Attack {
        pub entity: EntityId,
        pub target: EntityId,
        pub kind: u8,
        pub left: bool,
    }

    impl InputType for Attack {
        const CODE: u8 = 16;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Attack { entity: r.u32()?, target: r.u32()?, kind: r.u8()?, left: r.u8()? != 0 })
        }
    }

    impl Op for Attack {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.target);
            w.u8(self.kind);
            w.u8(self.left as u8);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if let Err(w) = cx.drive(self.entity).and_then(|()| crate::combat::start(cx.state, self.entity, self.target, self.kind, self.left, &mut |k| cx.out.emit(k))) {
                cx.refuse(w);
            }
        }
    }

    /// The guard up or down (held until released). A player's own, or the server's for an NPC.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Block {
        pub entity: EntityId,
        pub on: bool,
    }

    impl InputType for Block {
        const CODE: u8 = 17;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Block { entity: r.u32()?, on: r.u8()? != 0 })
        }
    }

    impl Op for Block {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u8(self.on as u8);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if let Err(w) = cx.drive(self.entity).and_then(|()| crate::combat::guard(cx.state, self.entity, self.on, &mut |k| cx.out.emit(k))) {
                cx.refuse(w);
            }
        }
    }

    /// A spell cast at a target from a hand (0 right, 1 left). A player's own, or the server's for an NPC.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Cast {
        pub entity: EntityId,
        pub spell: u32,
        pub target: EntityId,
        pub hand: u8,
    }

    impl InputType for Cast {
        const CODE: u8 = 18;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Cast { entity: r.u32()?, spell: r.u32()?, target: r.u32()?, hand: r.u8()? })
        }
    }

    impl Op for Cast {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.spell);
            w.u32(self.target);
            w.u8(self.hand);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if let Err(w) = cx.drive(self.entity).and_then(|()| crate::combat::cast(cx.state, self.entity, self.spell, self.target, self.hand, &mut |k| cx.out.emit(k))) {
                cx.refuse(w);
            }
        }
    }

    /// The server sets a combatant's loadout (combat.rs `Stats`) and fills its health, stamina and magicka; for one that
    /// already fights, only the loadout changes (its pools are kept, capped by the new maxima). Server only.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Fighter {
        pub entity: EntityId,
        pub stats: Box<crate::combat::Stats>,
    }

    impl InputType for Fighter {
        const CODE: u8 = 19;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Fighter { entity: r.u32()?, stats: Box::new(crate::combat::get_stats(r)?) })
        }
    }

    impl Op for Fighter {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            crate::combat::put_stats(w, &self.stats);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            if !crate::combat::stats_ok(&self.stats) {
                return cx.refuse(Why::BadValue);
            }
            let Some(e) = cx.state.entities.get_mut(&self.entity).filter(|e| matches!(e.kind, Kind::Player | Kind::Npc)) else { return cx.refuse(Why::NoSuchEntity) };
            match cx.state.ext.combat.fighters.get_mut(&self.entity) {
                // a new loadout for a fighter (a player's reported state changed: gear, skills, shouts): its pools carry
                // over, capped by the new maxima; what it is doing (a swing, a cast, its timers) goes on
                Some(f) => {
                    f.stats = *self.stats;
                    f.stamina = f.stamina.min(self.stats.stamina);
                    f.magicka = f.magicka.min(self.stats.magicka);
                    e.health = e.health.min(self.stats.health);
                }
                None => {
                    e.health = self.stats.health;
                    cx.state.ext.combat.fighters.insert(self.entity, crate::combat::Fighter::new(*self.stats));
                }
            }
        }
    }

    /// A shout (combat/shouts.rs): `shout` the SHOU form, held `held_ms` (the sim decides the words by the engine's charge
    /// rule, capped by the words the fighter knows), aimed along `yaw` and `pitch` (Skyrim's heading and angle X, positive
    /// looking down). A player's own (its game sends it when the shout fires: at the release, or at fShoutTime2 still
    /// held), or the server's for an NPC.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Shout {
        pub entity: EntityId,
        pub shout: u32,
        pub held_ms: u32,
        pub yaw: f32,
        pub pitch: f32,
    }

    impl InputType for Shout {
        const CODE: u8 = 24;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Shout { entity: r.u32()?, shout: r.u32()?, held_ms: r.u32()?, yaw: r.f32()?, pitch: r.f32()? })
        }
    }

    impl Op for Shout {
        fn entity(&self) -> EntityId {
            self.entity
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.entity);
            w.u32(self.shout);
            w.u32(self.held_ms);
            w.f32(self.yaw);
            w.f32(self.pitch);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if let Err(w) = cx.drive(self.entity).and_then(|()| crate::combat::shout(cx.state, self.entity, self.shout, self.held_ms, self.yaw, self.pitch)) {
                cx.refuse(w);
            }
        }
    }

    /// The server's detection: `npc`'s detection level of `of` (stamped when it crosses 0/1; a sneak attack reads it).
    /// Server only. A fact: the latest per pair holds.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Detect {
        pub npc: EntityId,
        pub of: EntityId,
        pub level: i8,
    }

    impl InputType for Detect {
        const CODE: u8 = 23;
        fn decode(r: &mut R) -> Result<Self, DecodeError> {
            Ok(Detect { npc: r.u32()?, of: r.u32()?, level: r.u8()? as i8 })
        }
    }

    impl Op for Detect {
        fn entity(&self) -> EntityId {
            self.npc
        }
        fn encode(&self, w: &mut W) {
            w.u32(self.npc);
            w.u32(self.of);
            w.u8(self.level as u8);
        }
        fn apply(&self, cx: &mut Cx<'_, '_>) {
            if !cx.server_only() {
                return;
            }
            if !cx.state.entities.contains_key(&self.npc) || !cx.state.entities.contains_key(&self.of) {
                return cx.refuse(Why::NoSuchEntity);
            }
            cx.state.ext.combat.detect.insert((self.npc, self.of), self.level);
        }
    }
}

pub mod ev {
    use super::*;

    /// a swing started; the hit lands (or misses) at `hit_tick`
    #[derive(Clone, PartialEq, Debug)]
    pub struct Swing {
        pub by: EntityId,
        pub target: EntityId,
        pub hit_tick: Tick,
    }
    impl EventType for Swing {
        const CODE: u32 = 5;
    }
    impl Ev for Swing {
        fn flat(&self) -> Flat {
            Flat { a: self.by, b: self.target, c: self.hit_tick, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.target), by: Some(self.by), ..View::default() }
        }
    }

    /// a hit landed: `damage` to health (after armour, block, resistance and difficulty), `health` left; `kind` the melee
    /// attack's (combat.rs `Kind`, 0..3) or 4 a spell (`SPELL_HIT`), `blocked` by the target's guard, `stagger` the
    /// magnitude played on the target (0: none). Flat: `c` = kind | blocked << 8, `f` damage, `g` health; the stagger
    /// magnitude arrives as its own Stagger event.
    #[derive(Clone, PartialEq, Debug)]
    pub struct Hit {
        pub by: EntityId,
        pub target: EntityId,
        pub damage: f32,
        pub health: f32,
        pub kind: u8,
        pub blocked: bool,
        pub stagger: f32,
    }
    impl EventType for Hit {
        const CODE: u32 = 6;
    }
    impl Ev for Hit {
        fn flat(&self) -> Flat {
            Flat { a: self.by, b: self.target, c: self.kind as u64 | (self.blocked as u64) << 8, f: self.damage, g: self.health }
        }
        fn view(&self) -> View {
            View { target: Some(self.target), by: Some(self.by), open: Some(self.blocked), num: None }
        }
    }

    #[derive(Clone, PartialEq, Debug)]
    pub struct Miss {
        pub by: EntityId,
        pub target: EntityId,
    }
    impl EventType for Miss {
        const CODE: u32 = 7;
    }
    impl Ev for Miss {
        fn flat(&self) -> Flat {
            Flat { a: self.by, b: self.target, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.target), by: Some(self.by), ..View::default() }
        }
    }

    /// `entity` staggers (PerformStagger, `magnitude` 0..1), hit by `by`
    #[derive(Clone, PartialEq, Debug)]
    pub struct Stagger {
        pub entity: EntityId,
        pub by: EntityId,
        pub magnitude: f32,
    }
    impl EventType for Stagger {
        const CODE: u32 = 12;
    }
    impl Ev for Stagger {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, b: self.by, f: self.magnitude, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), by: Some(self.by), ..View::default() }
        }
    }

    /// `entity` recoils: its melee hit was blocked (ActionRecoil), or `large`: a bash met its wind-up (ActionLargeRecoil)
    #[derive(Clone, PartialEq, Debug)]
    pub struct Recoil {
        pub entity: EntityId,
        pub large: bool,
    }
    impl EventType for Recoil {
        const CODE: u32 = 13;
    }
    impl Ev for Recoil {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, c: self.large as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), ..View::default() }
        }
    }

    /// `entity` died (health 0), killed by `by`
    #[derive(Clone, PartialEq, Debug)]
    pub struct Death {
        pub entity: EntityId,
        pub by: EntityId,
    }
    impl EventType for Death {
        const CODE: u32 = 14;
    }
    impl Ev for Death {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, b: self.by, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), by: Some(self.by), ..View::default() }
        }
    }

    /// `entity`'s guard went up or down
    #[derive(Clone, PartialEq, Debug)]
    pub struct Block {
        pub entity: EntityId,
        pub on: bool,
    }
    impl EventType for Block {
        const CODE: u32 = 15;
    }
    impl Ev for Block {
        fn flat(&self) -> Flat {
            Flat { a: self.entity, c: self.on as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.entity), by: Some(self.entity), open: Some(self.on), num: None }
        }
    }

    /// a spell's or shout's projectile hit `target`, a reference that is not an actor (a trigger's collision): the
    /// scripts' OnHit(akAggressor = `by`, akSource = the spell `source`)
    #[derive(Clone, PartialEq, Debug)]
    pub struct Struck {
        pub target: EntityId,
        pub by: EntityId,
        pub source: u32,
    }
    impl EventType for Struck {
        const CODE: u32 = 17;
    }
    impl Ev for Struck {
        fn flat(&self) -> Flat {
            Flat { a: self.target, b: self.by, c: self.source as u64, ..Flat::default() }
        }
        fn view(&self) -> View {
            View { target: Some(self.target), by: Some(self.by), ..View::default() }
        }
    }
}

impl Section for Combat {
    const TAG: u8 = 4;
    fn is_empty(&self) -> bool {
        Combat::is_empty(self)
    }
    fn encode(&self, w: &mut W) {
        Combat::encode(self, w)
    }
    fn decode(r: &mut R) -> Result<Self, DecodeError> {
        Combat::decode(r)
    }
    fn diff(&self, o: &Self) -> Option<(u32, String)> {
        (self != o).then(|| (u32::MAX, "combat (the fighters)".into()))
    }
}

fn on_leave(state: &mut State, id: EntityId) {
    state.ext.combat.fighters.remove(&id);
    state.ext.combat.detect.retain(|(a, b), _| *a != id && *b != id);
}

/// One entity's combat for this tick (combat.rs decides every hit), then the ragdoll a death starts: a killed NPC falls
/// as its ragdoll with the engine's death push (docs/re/RAGDOLL.md 1) from the killing hit, once. The hit position is
/// ours: a reach-test hit has no contact point, so it is the target 100 units up (where line of sight was tested).
/// Players are downed, not ragdolled (their game's).
fn tick_entity(cx: &mut Cx<'_, '_>, id: EntityId) {
    let mut evs: Vec<EventKind> = Vec::new();
    crate::combat::tick(cx.state, cx.world, id, &mut |k| evs.push(k));
    emit_with_ragdolls(cx, evs);
}

/// The shouts' cones, the arrows and the spells in flight (combat.rs), after every body moved.
fn tick_moved(cx: &mut Cx<'_, '_>) {
    let mut evs: Vec<EventKind> = Vec::new();
    let pushes = crate::combat::voice_tick(cx.state, cx.world, &mut |k| evs.push(k));
    crate::combat::missile_tick(cx.state, cx.world, &mut |k| evs.push(k));
    emit_with_ragdolls(cx, evs);
    // the words' push scripts (Unrelenting Force 3): KnockExplosion from the shouter's position with the script's force,
    // NPCs only (a player's body is its own game's), by the ragdoll rules (the race's gate); several in one tick on one
    // target are one ragdoll (phys.rs: a knock on a knocked body restarts its down time), each push in hit order
    for p in pushes {
        let cause = crate::ragdoll_rules::Cause::Knock { from: p.from, magnitude: p.magnitude };
        if cx.state.entities.get(&p.target).is_some_and(|e| e.kind == Kind::Npc && !e.has(crate::state::flag::DEAD)) && cx.world.start_ragdoll(cx.state, p.target, &cause) {
            cx.emit(crate::features::ragdoll::ev::Ragdoll { entity: p.target, knocked: true });
        }
    }
}

/// An area knock (a giant's slam) as the attacker's club strike (impact::strikes::GIANT_CLUB) on `target`: the
/// attacker's body mass and strength (its fighter's health and stamina), the target's mass, along the line from the
/// attacker to the target, at the target's chest. None when either is gone.
fn area_strike(cx: &Cx<'_, '_>, by: EntityId, target: EntityId) -> Option<crate::ragdoll_rules::Cause> {
    let (a, t) = (cx.state.entities.get(&by)?, cx.state.entities.get(&target)?);
    let s = crate::impact::strikes::GIANT_CLUB;
    let strength = cx.state.ext.combat.fighters.get(&by).map_or(1.0, |f| crate::impact::strength_of(f.stats.health, f.stats.stamina));
    let j = crate::impact::strike_impulse(&s, cx.world.actor_kg(cx.state, by), strength, cx.world.actor_kg(cx.state, target));
    let d = t.pos.sub(a.pos);
    let bearing = if d.x * d.x + d.y * d.y > 1e-6 { crate::dmath::atan2(d.x, d.y) } else { t.yaw + core::f32::consts::PI };
    Some(crate::ragdoll_rules::Cause::Impact { j: crate::impact::strike_dir(&s, bearing).scale(j), body: None, local: s.local })
}

/// A hit as a strike (impact::combat_strike, gated): the attacker's weapon, body mass and strength against the
/// target's mass, along the line from the attacker to the target, level (the strike's own elevation). None when either
/// is gone or the hit is a spell's.
fn combat_strike(cx: &Cx<'_, '_>, by: EntityId, target: EntityId, kind: u8, blocked: bool) -> Option<(EntityId, EntityId, Vec3, f32)> {
    let (a, t) = (cx.state.entities.get(&by)?, cx.state.entities.get(&target)?);
    let f = cx.state.ext.combat.fighters.get(&by);
    let (class, weight, shield, strength) = f.map_or((0, 0.0, false, 1.0), |f| (f.stats.weapon.class as u8, f.stats.weapon.weight, f.stats.shield > 0.0, crate::impact::strength_of(f.stats.health, f.stats.stamina)));
    let akg = cx.world.actor_kg(cx.state, by);
    let s = crate::impact::combat_strike(kind, class, weight, shield, akg, blocked)?;
    let j = crate::impact::strike_impulse(&s, akg, strength, cx.world.actor_kg(cx.state, target));
    let d = t.pos.sub(a.pos);
    let bearing = if d.x * d.x + d.y * d.y > 1e-6 { crate::dmath::atan2(d.x, d.y) } else { t.yaw + core::f32::consts::PI };
    Some((target, by, crate::impact::strike_dir(&s, bearing).scale(j), s.local))
}

/// The knock-down a kept story NPC's lethal blow becomes (PushActorAway's magnitude, from the attacker: impact::push_away by
/// the target's mass; between a shield bash and PushActorAway 5, which throws a man 2 m).
pub const KEPT_KNOCK: f32 = 3.0;

/// A kept story NPC (`Stats::kept`) struck dead by this tick's combat: alive again at once, in the same tick, on the server and
/// in every game's sim alike (the Stats come by the server's Fighter input): DEAD off, its health floored at KEPT_HEALTH of its
/// own, the Death event dropped (no game shows a death; no `death` fact) and its lethal Hit's health the floored health. Returns
/// the events with, on the kept target's last Hit, the attacker (that hit then knocks it down: `emit_with_ragdolls`). The
/// coordinator's rule (ragdoll.md "Blend and sync, round 6"), as fights.rs `keep_down` keeps one in the open world's fights.
fn keep_story_down(cx: &mut Cx<'_, '_>, evs: Vec<EventKind>) -> Vec<(EventKind, Option<EntityId>)> {
    let kept: Vec<(EntityId, EntityId)> = evs
        .iter()
        .filter_map(|k| k.get::<ev::Death>().map(|d| (d.entity, d.by)))
        .filter(|(t, _)| cx.state.ext.combat.fighters.get(t).is_some_and(|f| f.stats.kept))
        .collect();
    if kept.is_empty() {
        return evs.into_iter().map(|k| (k, None)).collect();
    }
    let mut floor = std::collections::BTreeMap::new();
    for &(t, _) in &kept {
        let full = cx.state.ext.combat.fighters.get(&t).map_or(1.0, |f| f.stats.health);
        if let Some(e) = cx.state.entities.get_mut(&t) {
            e.set(crate::state::flag::DEAD, false);
            e.health = (full * crate::combat::KEPT_HEALTH).max(1.0);
            floor.insert(t, e.health);
        }
    }
    // (the lethal Hit: the last Hit on the target before its Death)
    let mut out: Vec<(EventKind, Option<EntityId>)> = Vec::with_capacity(evs.len());
    for k in evs {
        if k.get::<ev::Death>().is_some_and(|d| floor.contains_key(&d.entity)) {
            let d = k.get::<ev::Death>().cloned().unwrap();
            if let Some(i) = out.iter().rposition(|(h, _)| h.get::<ev::Hit>().is_some_and(|h| h.target == d.entity)) {
                let h = out[i].0.get::<ev::Hit>().cloned().unwrap();
                out[i] = (ev::Hit { health: floor[&d.entity], ..h }.into(), Some(d.by));
            }
            continue;
        }
        out.push((k, None));
    }
    out
}

/// Emits what combat decided, with the ragdolls it starts (a knock-down attack, a death).
fn emit_with_ragdolls(cx: &mut Cx<'_, '_>, evs: Vec<EventKind>) {
    let mut last_hit: Option<(EntityId, EntityId, f32, u8)> = None;
    let evs = keep_story_down(cx, evs);
    for (k, kept_by) in evs {
        let mut knock = None;
        let mut strike = None;
        if let Some(&ev::Hit { by, target, damage, kind, health, blocked, .. }) = k.get::<ev::Hit>() {
            last_hit = Some((by, target, damage, kind));
            if health > 0.0 && cx.world.impact_model() && cx.world.gates() & crate::impact::gate::COMBAT_STRIKES != 0 {
                strike = combat_strike(cx, by, target, kind, blocked);
            }
            // an attack whose attack data has a knock-down knocks the target down from the attacker's position, with
            // that magnitude and no roll (the hit task +0x62F270, docs/re/RAGDOLL.md 2); melee attacks only
            let atk = cx.state.ext.combat.fighters.get(&by).and_then(|f| f.stats.attacks.get(kind as usize)).copied();
            let (kd, area) = atk.map_or((0.0, 0.0), |a| (a.knockdown, a.area_knock));
            if kind != crate::combat::SPELL_HIT && kd > 0.0 {
                knock = cx.state.entities.get(&by).map(|a| (target, crate::ragdoll_rules::Cause::Knock { from: a.pos, magnitude: kd }));
            }
            // the attack's area spell (a giant's power attack): the magic hit's area explosion knocks the target down from
            // its own position with the explosion's force, capped at 100 (se33636 +0x552BD0); the spell's other effects
            // (its stagger, its damage) are not modelled
            if kind != crate::combat::SPELL_HIT && area > 0.0 {
                knock = if cx.world.impact_model() {
                    // the impact model (docs/design/ragdoll.md "Impacts"): the slam is the attacker's club strike by its
                    // mass and strength, from where it stands (the engine's push went straight up from the target's
                    // own feet at 82+ m/s)
                    area_strike(cx, by, target).map(|c| (target, c))
                } else {
                    cx.state.entities.get(&target).map(|t| (target, crate::ragdoll_rules::Cause::Knock { from: t.pos, magnitude: area.min(crate::ragdoll_rules::MAGIC_EXPLOSION_POWER_MAX) }))
                };
            }
        }
        // a kept story NPC's lethal blow (keep_story_down): a knock-down from the attacker, never a death
        if let (Some(by), Some(h)) = (kept_by, k.get::<ev::Hit>()) {
            strike = None;
            knock = cx.state.entities.get(&by).map(|a| (h.target, crate::ragdoll_rules::Cause::Knock { from: a.pos, magnitude: KEPT_KNOCK }));
        }
        let death = k.get::<ev::Death>().map(|d| (d.entity, d.by));
        cx.out.emit(k);
        // the hit as a strike by the impact model (gated): a fall above the threshold, a stagger below it (a knock-down
        // attack's own knock wins: it is the engine's rule for that attack)
        if let Some((t, by, j, local)) = strike.filter(|_| knock.is_none()) {
            match cx.world.strike_actor(cx.state, t, j, "Spine2", local) {
                crate::world::Struck::Down => {
                    if cx.state.entities.get(&t).is_some_and(|e| !e.has(crate::state::flag::DEAD)) {
                        cx.emit(crate::features::ragdoll::ev::Ragdoll { entity: t, knocked: true });
                    }
                }
                crate::world::Struck::Rock(r, body) => cx.emit(crate::features::ragdoll::ev::Rock { entity: t, by, body, dv: r.dv, point_dv: r.point_dv, bearing: r.bearing, step: r.step, secs: r.secs }),
                crate::world::Struck::None => {}
            }
        }
        // NPCs only, as the Knock input (a player's body is its own game's); the race gate is the world's
        if let Some((t, cause)) = knock {
            if cx.state.entities.get(&t).is_some_and(|e| e.kind == Kind::Npc && !e.has(crate::state::flag::DEAD)) && cx.world.start_ragdoll(cx.state, t, &cause) {
                cx.emit(crate::features::ragdoll::ev::Ragdoll { entity: t, knocked: true });
            }
        }
        let Some((target, by)) = death else { continue };
        if !cx.state.entities.get(&target).is_some_and(|e| e.kind == Kind::Npc) {
            continue;
        }
        let (damage, spell, arrow) = match last_hit {
            Some((b, t, d, kind)) if b == by && t == target => (d, kind == crate::combat::SPELL_HIT, kind == crate::combat::ARROW_HIT),
            _ => (0.0, false, false),
        };
        let tpos = cx.state.entities[&target].pos;
        let from = cx.state.entities.get(&by).map_or(tpos, |a| a.pos);
        let d = tpos.sub(from);
        let mult = if spell { crate::ragdoll_rules::DEATH_FORCE_SPELL_IMPACT_MULT } else { 1.0 };
        let cause = crate::ragdoll_rules::Cause::Death { hit_pos: tpos.add(Vec3::new(0.0, 0.0, 100.0)), hit_dir: Vec3::new(d.x, d.y, 0.0), damage, mult, ranged: spell || arrow, attacker: cx.state.entities.contains_key(&by) };
        if cx.world.start_ragdoll(cx.state, target, &cause) {
            cx.emit(crate::features::ragdoll::ev::Ragdoll { entity: target, knocked: false });
        }
    }
}
