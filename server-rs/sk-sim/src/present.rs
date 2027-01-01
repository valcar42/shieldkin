//! (r871) The server AI's presentation channel (docs/design/visible-effects.md): everything the server's own AI does that a player
//! can see goes out in ONE vocabulary, the words the script path already uses (an animation-graph event on the actor, the actor's
//! weapon attack, a cosmetic projectile whose hits the server alone decides, a placed reference, a sound), so every game shows it.
//! The runner pushes them into its `Ctx.shows` (brain.rs `Brain::take_shows`); a fight turns each missile its sim launched into a
//! `Launch` (`missile_shows`). The server sends each as one `ShieldKin.Show` engine command (server-rs/src/present.rs).
//! A show is an EVENT with an expiry (delivery.md): never held for an actor that is not loaded, never replayed to a late joiner.
use crate::ai::sandbox::RefId;
use crate::state::{EntityId, State, Vec3};

/// One visible effect of the server's AI, about placed references (forms), the same on every game.
#[derive(Clone, Debug, PartialEq)]
pub enum Show {
    /// an animation-graph event on the actor (Debug.SendAnimationEvent's)
    Anim { actor: RefId, event: String },
    /// the actor's equipped weapon's attack: the draw / swing (`release` false) or the loose (a bow's attackRelease); the game picks the
    /// graph event by what the puppet holds (Npcs.cpp's edges: bowAttackStart / attackStart / BeginCastRight)
    Attack { actor: RefId, target: RefId, release: bool },
    /// a cosmetic projectile: the actor's ammo (`hand` = combat::ARROW) or the spell in that hand, from `from` along `dir` (unit) at
    /// `speed` units/s. It does no damage in any game: the server's Missile decides every hit. (r891) `item`: the spell cast (its
    /// projectile is the bolt each game draws); 0 for an arrow (the actor's own ammo).
    Launch { by: RefId, target: RefId, from: Vec3, dir: Vec3, speed: f32, hand: u8, item: u32 },
    /// (reserved) a placed reference of `base` (PlaceAtMe's)
    Place { base: u32, at: Vec3, yaw: f32 },
    /// (reserved) a sound or effect form played at a point (Sound.Play's)
    Sound { form: u32, at: Vec3 },
    /// (r899) the actor says this line (`info` of `topic`), the server's pick of a bark (idle chatter, a combat line): every game
    /// there plays the same line from the same NPC (client Talk.cpp `SayLine`)
    Say { actor: RefId, topic: u32, info: u32 },
}

impl Show {
    /// The reference the show is about (its actor; 0: a point).
    pub fn actor(&self) -> RefId {
        match self {
            Show::Anim { actor, .. } | Show::Attack { actor, .. } | Show::Say { actor, .. } => *actor,
            Show::Launch { by, .. } => *by,
            Show::Place { .. } | Show::Sound { .. } => 0,
        }
    }
}

/// How a runner leaf shows. Every procedure the runner wires has a row in `LEAVES` (the guard test, below).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// what it changes reaches the games by this existing path
    By(&'static str),
    /// it changes nothing a player sees
    Invisible(&'static str),
    /// a known gap: visible, not shown yet (docs/design/visible-effects.md)
    Gap(&'static str),
}

/// The runner's procedures and how each shows (docs/design/visible-effects.md section 1).
pub const LEAVES: &[(&str, Shown)] = &[
    ("Travel", Shown::By("batch (walk) + door facts")),
    ("Find", Shown::Invisible("selects a reference; moves nothing")),
    ("Sit", Shown::By("batch furniture field + furn fact")),
    ("Sleep", Shown::By("batch furniture field + furn fact")),
    ("Wait", Shown::Invisible("stands where it is")),
    ("Patrol", Shown::Gap("walk by batch; the node's idle animation is not run (anim)")),
    ("Guard", Shown::By("take_hunts -> the fight")),
    ("Flee", Shown::By("batch (walk)")),
    ("Escort", Shown::By("batch (walk)")),
    ("Eat", Shown::Gap("the eat idles are not decompiled (anim)")),
    ("Sandbox", Shown::Gap("furniture by batch; idle markers and standing eat not run (anim)")),
    ("Follow", Shown::By("batch (walk)")),
    ("FollowTo", Shown::By("batch (walk)")),
    ("Activate", Shown::By("take_activations -> the story's ActivateRef (interiors, and exteriors with SK_EXT_ACTIVATE); the reach idle is a gap")),
    ("UseIdleMarker", Shown::By("batch (walk) + show: Anim, the marker's idles (r891: idles.txt's IDLM list, the conditions the server judges)")),
    ("LockDoors", Shown::By("lock fact")),
    ("UnlockDoors", Shown::By("lock fact")),
    ("HoldPosition", Shown::Invisible("stands where it is")),
    ("UseWeapon", Shown::By("show: Attack (draw, release) + Launch (the arrow)")),
];

/// The row of procedure `name`, if it has one.
pub fn leaf_shown(name: &str) -> Option<Shown> {
    LEAVES.iter().find(|(n, _)| *n == name).map(|&(_, s)| s)
}

/// (r871, a fight's arrows and bolts) The missiles sim `state` launched at or after tick `from` (combat.rs `launch`: Missile.start), as
/// shows: the caster's release and the projectile. `form` names an entity's placed reference (None: not one the games know).
pub fn missile_shows(state: &State, from: crate::state::Tick, form: impl Fn(EntityId) -> Option<RefId>) -> Vec<Show> {
    let mut out = Vec::new();
    for m in state.ext.combat.voice.missiles.iter().filter(|m| m.start >= from) {
        let Some(by) = form(m.caster) else { continue };
        let target = form(m.target).unwrap_or(0);
        let speed = m.vel.len();
        let dir = if speed > 1e-4 { m.vel.scale(1.0 / speed) } else { Vec3::new(0.0, 1.0, 0.0) };
        if m.hand == crate::combat::ARROW {
            out.push(Show::Attack { actor: by, target, release: true });
            out.push(Show::Launch { by, target, from: m.pos, dir, speed, hand: m.hand, item: 0 });
        } else {
            // (r891) a spell: the hand's release (the graph's MRh/MLh_SpellRelease_Event, events.txt) and its bolt, the spell named
            let item = state.ext.combat.fighters.get(&m.caster).and_then(|f| f.stats.spells.get(m.hand as usize)).map_or(0, |s| s.form);
            out.push(Show::Anim { actor: by, event: cast_event(m.hand, true).into() });
            out.push(Show::Launch { by, target, from: m.pos, dir, speed, hand: m.hand, item });
        }
    }
    out
}

/// (r891) The graph event of a cast in `hand` (0 right, 1 left; sk-sim `Stats.spells`): its start (BeginCastRight / Left) or its
/// release (MRh / MLh_SpellRelease_Event), the humanoid graph's (events.txt).
pub fn cast_event(hand: u8, release: bool) -> &'static str {
    match (hand, release) {
        (1, false) => "BeginCastLeft",
        (_, false) => "BeginCastRight",
        (1, true) => "MLh_SpellRelease_Event",
        (_, true) => "MRh_SpellRelease_Event",
    }
}

/// (r891, a fight's cast animation) The fighters that are casting in sim `state`: who, and the hand. Taken before a step, its casts
/// that are new after it are the casts it began (`cast_shows`).
pub fn casting(state: &State) -> Vec<(EntityId, u8)> {
    state.ext.combat.fighters.iter().filter_map(|(&e, f)| f.casting.as_ref().filter(|c| !c.released).map(|c| (e, c.hand))).collect()
}

/// (r891) The casts sim `state` began since `before` (`casting` before the step) as shows: the hand's cast start (BeginCastRight /
/// Left) on the caster; its release and bolt follow from `missile_shows`.
pub fn cast_shows(state: &State, before: &[(EntityId, u8)], form: impl Fn(EntityId) -> Option<RefId>) -> Vec<Show> {
    casting(state)
        .into_iter()
        .filter(|c| !before.contains(c))
        .filter_map(|(e, hand)| Some(Show::Anim { actor: form(e)?, event: cast_event(hand, false).into() }))
        .collect()
}

#[cfg(test)]
mod present_guard {
    use super::*;

    /// The procedure names the runner wires: its `"Name" => Leaf::` arms (runner.rs), read from the source so a new arm can't be missed.
    fn wired() -> Vec<String> {
        let src = include_str!("runner.rs");
        let start = src.find("let leaf = match name.as_str() {").expect("the runner's leaf match");
        let end = start + src[start..].find("_ => Leaf::Unwired").expect("its Unwired arm");
        let mut names = Vec::new();
        for line in src[start..end].lines().skip(1) {
            let l = line.trim_start();
            if !l.starts_with('"') || !l.contains("=>") {
                continue;
            }
            let head = l.split("=>").next().unwrap_or("");
            let head = head.split(" if ").next().unwrap_or(head);
            for part in head.split('|') {
                let p = part.trim();
                if p.len() > 2 && p.starts_with('"') && p.ends_with('"') {
                    names.push(p.trim_matches('"').to_string());
                }
            }
        }
        names.sort();
        names.dedup();
        names
    }

    #[test]
    fn r871_every_wired_procedure_says_how_it_shows() {
        let w = wired();
        assert!(w.len() >= 15, "the runner's arms were read ({w:?})");
        for n in &w {
            assert!(leaf_shown(n).is_some(), "procedure {n} is run by the server's runner but has no row in present::LEAVES: say how it shows (docs/design/visible-effects.md)");
        }
        for (n, _) in LEAVES {
            assert!(w.iter().any(|x| x == n), "present::LEAVES names {n}, which the runner does not wire");
        }
    }

    #[test]
    fn r871_use_weapon_is_shown_not_a_gap() {
        assert!(matches!(leaf_shown("UseWeapon"), Some(Shown::By(_))));
    }

    #[test]
    fn r871_a_launched_missile_is_a_release_and_a_launch() {
        let mut st = State::default();
        st.ext.combat.voice.missiles.push(crate::combat::Missile { caster: 7, target: 8, hand: crate::combat::ARROW, power: 1.0, pos: Vec3::new(0.0, 0.0, 100.0), vel: Vec3::new(0.0, 3000.0, 0.0), gravity: 0.0, radius: 1.0, start: 5 });
        let form = |e: EntityId| match e {
            7 => Some(0xD56D7),
            8 => Some(0x14),
            _ => None,
        };
        let s = missile_shows(&st, 5, form);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], Show::Attack { actor: 0xD56D7, target: 0x14, release: true });
        match &s[1] {
            Show::Launch { by, speed, dir, hand, .. } => {
                assert_eq!((*by, *hand), (0xD56D7, crate::combat::ARROW));
                assert!((speed - 3000.0).abs() < 1e-3 && (dir.y - 1.0).abs() < 1e-6);
            }
            o => panic!("{o:?}"),
        }
        assert!(missile_shows(&st, 6, form).is_empty(), "a missile is shown once (launched at or after `from` only)");
    }

    /// (r891) A fight's cast: its start (BeginCastRight / Left) once when it begins, then its release and the bolt with the spell named.
    #[test]
    fn r891_a_cast_is_shown_its_start_its_release_and_the_bolt() {
        let mut st = State::default();
        let mut f = crate::combat::Fighter::new(crate::combat::Stats::unarmed_nord());
        f.stats.spells[1].form = 0x12FCD; // (Flames in the left hand)
        f.casting = Some(crate::combat::Casting { hand: 1, target: 8, release: 30, arrive: 0, aim: Vec3::ZERO, released: false });
        st.ext.combat.fighters.insert(7, f);
        let form = |e: EntityId| (e == 7).then_some(0x1E0u32);
        let s = cast_shows(&st, &[], form);
        assert_eq!(s, vec![Show::Anim { actor: 0x1E0, event: "BeginCastLeft".into() }]);
        assert!(cast_shows(&st, &casting(&st), form).is_empty(), "a cast already under way is not started again");
        st.ext.combat.voice.missiles.push(crate::combat::Missile { caster: 7, target: 8, hand: 1, power: 1.0, pos: Vec3::new(0.0, 0.0, 100.0), vel: Vec3::new(0.0, 2000.0, 0.0), gravity: 0.0, radius: 1.0, start: 30 });
        let s = missile_shows(&st, 30, form);
        assert_eq!(s[0], Show::Anim { actor: 0x1E0, event: "MLh_SpellRelease_Event".into() });
        assert!(matches!(s[1], Show::Launch { hand: 1, item: 0x12FCD, .. }), "{:?}", s[1]);
    }
}
