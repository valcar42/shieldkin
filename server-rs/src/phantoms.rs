//! MQ105's push trial on the server (mq-run round 58): the Greybeards' phantoms are the server's, and so is each hit on one.
//!
//! The trial (MQ105PushTrialScene 0002F2D4, phases 4 / 9 / 14): a Greybeard's scene package (MQ105BorriSummonPhantom 0002F2DA,
//! MQ105EinarthSummonPhantom 0002F2D9, MQ105WulfgarSummonPhantom 0002F2DB: type 18, template 000350A2) shouts the phantom-form shout
//! 0002F2DF at the spot 000A3F5A from his own (0002F2D7 / 0002F2D6 / 0002F2D8, High Hrothgar 00087764); the shout summons a phantom
//! (NPC_ 0002F2DC, MQ105PhantomFormScript). The player Fus Ro's it: OnMagicEffectApply(the player, VoicePushEffect2 0007F82E) kills it
//! and calls MQ105QuestScript.IncrementPushTargetCount, whose ModObjectiveGlobal on MQ105TargetsHit sets MQ105 90 at MQ105TargetsTotal;
//! the first word alone (VoicePushEffect 00013E08) is only Arngeir's "weak hit" line.
//!
//! In the engine each game would make its own phantom (its own Greybeard's summon, an FF-range actor), and each game's player's shout
//! would hit its own copy: three phantoms, three counts, a stage set by whichever game's report came first. Here:
//! - **the spawn is the server's**: when the server's scene starts one of the three packages, the story makes the phantom (a runtime
//!   reference of 0002F2DC with its script, `Story::summon`) and the server spawns it under one of its NetIds at 000A3F5A (fights.rs
//!   `spawn_passive`: a puppet in every game, no fight: a phantom does not attack; madestand.rs drives it, named and streamed, until it
//!   falls);
//! - **the hit is the server's**: each game's shout reaches the server as its player's input (voice.rs, `shieldkin.voice shout`), and
//!   the server's voice decides what the cone reaches, the live phantoms among the actors; a hit runs the phantom's script once
//!   (`Trial::claim`: the first shout that reaches a live phantom; another on the same phantom, the same tick or later, reaches a dead
//!   one and counts nothing);
//! - **the death is the server's fact**: the script's Kill is the `death` fact every game's DeathRelay applies to its puppet, so every
//!   screen shows the same phantom fall, once.
//!
//! Not decompiled: where the engine's summon places the phantom (here the shout's target spot 000A3F5A, the stand the scene aims at).
//! `--no-server-phantoms` turns it off (the games' own summons and reports, as before).
use std::collections::BTreeMap;

pub const MQ105: u32 = 0x0002_42BA;
pub const PUSH_SCENE: u32 = 0x0002_F2D4;
pub const PHANTOM: u32 = 0x0002_F2DC;
/// the phantom-form shout's target spot (High Hrothgar 00087764): where each phantom stands
pub const AIM: u32 = 0x000A_3F5A;
/// the three summoning packages (Borri's, Einarth's, Wulfgar's)
pub const SUMMONS: [u32; 3] = [0x0002_F2DA, 0x0002_F2D9, 0x0002_F2DB];
/// Unrelenting Force's effects on a phantom: word 1 (a weak hit, Arngeir's comment) and word 2 (the hit that counts)
pub const VOICE_PUSH: u32 = 0x0001_3E08;
pub const VOICE_PUSH2: u32 = 0x0007_F82E;

/// The summoning package a story event names: the scene driver's `scene package <scene> <alias> <package>` line (sk-papyrus
/// scenes.rs), for the push trial's three. None for anything else.
pub fn summon_of(event: &str) -> Option<u32> {
    let w: Vec<&str> = event.strip_prefix("scene package ")?.split_whitespace().collect();
    let scene = u32::from_str_radix(w.first()?, 16).ok()?;
    let pkg = u32::from_str_radix(w.get(2)?, 16).ok()?;
    (scene == PUSH_SCENE && SUMMONS.contains(&pkg)).then_some(pkg)
}

/// A phantom the server made: its story reference, where it stands, and whether it fell.
#[derive(Clone, Debug, PartialEq)]
pub struct Phantom {
    pub story_ref: u32,
    pub space: u32,
    pub pos: [f32; 3],
    pub dead: bool,
    /// the player whose shout the server counted (0: none yet)
    pub by: u16,
    /// the summoning package that made it
    pub pkg: u32,
}

/// The trial's phantoms, by the server's NetId.
#[derive(Default, Debug)]
pub struct Trial {
    pub live: BTreeMap<u32, Phantom>,
    pub hits: u64,
    pub refused: u64,
}

impl Trial {
    /// Whether the package `pkg` starting now wants its phantom: none of its own is standing (a phase's package action starts once; a
    /// re-run of the trial, the scene started again, summons again once the last one fell).
    pub fn wants(&self, pkg: u32) -> bool {
        !self.live.values().any(|p| p.pkg == pkg && !p.dead)
    }

    pub fn add(&mut self, net_id: u32, story_ref: u32, space: u32, pos: [f32; 3], pkg: u32) {
        self.live.insert(net_id, Phantom { story_ref, space, pos, dead: false, by: 0, pkg });
    }

    /// The live phantoms in `space` as the voice's actors (the shouter's space only; a fallen one is not there to hit).
    pub fn actors(&self, space: u32) -> Vec<crate::voice::Actor> {
        self.live.iter().filter(|(_, p)| !p.dead && p.space == space).map(|(&form, p)| crate::voice::Actor { form, pos: p.pos }).collect()
    }

    /// The server's voice reached phantom `net_id` with `effects` from player `by`'s shout: Ok(its story reference) when this hit is
    /// the one that runs its script (a live phantom), Err(why) when it counts nothing (not a phantom, fallen already: two players'
    /// shouts on one phantom count once, whichever the server took first).
    pub fn claim(&mut self, net_id: u32, by: u16) -> Result<u32, String> {
        let Some(p) = self.live.get_mut(&net_id) else { return Err(format!("{net_id:08X} is not a trial phantom")) };
        if p.dead {
            self.refused += 1;
            return Err(format!("{net_id:08X} fell already (#{}'s hit counted)", p.by));
        }
        if p.by == 0 {
            p.by = by;
        }
        self.hits += 1;
        Ok(p.story_ref)
    }

    /// The script killed phantom `net_id`: it is dead (the caller tells every game the `death` fact). Once.
    pub fn fell(&mut self, net_id: u32, by: u16) -> bool {
        match self.live.get_mut(&net_id) {
            Some(p) if !p.dead => {
                p.dead = true;
                p.by = by;
                true
            }
            _ => false,
        }
    }

    /// The NetId of the phantom whose story reference is `r`.
    pub fn net_of(&self, r: u32) -> Option<u32> {
        self.live.iter().find(|(_, p)| p.story_ref == r).map(|(&n, _)| n)
    }
}

/// A phantom `summon` made: the server's NetId, its story reference, where it stands, the package that summoned it.
#[derive(Clone, Debug, PartialEq)]
pub struct Summoned {
    pub net: u32,
    pub story_ref: u32,
    pub space: u32,
    pub pos: [f32; 3],
    pub pkg: u32,
}

/// The one summon rule main.rs (`summon_phantoms`) and the leg replay (legreplay.rs) both run (mq-run round 159): each of the push
/// trial's packages a story outcome's `events` start, with none of its own standing, makes its phantom (the story's runtime
/// reference of 0002F2DC at 000A3F5A, `Story::summon`) under the NetId `spawn(space, pos, pkg)` gives (0: none made). Err lines: a
/// package whose spot the story does not know.
pub fn summon(trial: &mut Trial, story: &mut crate::story::Story, events: &[String], mut spawn: impl FnMut(u32, [f32; 3], u32) -> u32) -> (Vec<Summoned>, Vec<String>) {
    let (mut made, mut why) = (Vec::new(), Vec::new());
    for pkg in events.iter().filter_map(|e| summon_of(e)).collect::<Vec<_>>() {
        if !trial.wants(pkg) {
            continue;
        }
        let Some((r, space, pos)) = story.summon(PHANTOM, AIM, MQ105) else {
            why.push(format!("phantoms: {pkg:08X} summons, but the server does not know where {AIM:08X} stands: none made"));
            continue;
        };
        let net = spawn(space, pos, pkg);
        if net == 0 {
            continue;
        }
        trial.add(net, r, space, pos, pkg);
        made.push(Summoned { net, story_ref: r, space, pos, pkg });
    }
    (made, why)
}

/// What one hit on a trial phantom did (`hit`): the phantom's script's outcome (its count; MQ105 90 at the last) and whether it fell
/// now (the caller tells every game the `death` fact).
pub struct Hit {
    pub story_ref: u32,
    pub outcome: crate::story::Outcome,
    pub fell: bool,
}

/// The one hit rule main.rs (`phantom_hit`) and the leg replay both run (mq-run round 159): the server's voice reached phantom `net`
/// with `effects` from player `by`'s shout. The first hit on a live one runs its script (`Story::summoned_hit`); Err(why) for a hit
/// that counts nothing (not a phantom, fallen already).
pub fn hit(trial: &mut Trial, story: &mut crate::story::Story, net: u32, by: u16, effects: &[u32], t: f64) -> Result<Hit, String> {
    let r = trial.claim(net, by)?;
    let (outcome, dead) = story.summoned_hit(r, effects, t);
    let fell = dead && trial.fell(net, by);
    Ok(Hit { story_ref: r, outcome, fell })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::Voice;

    const FORCE: u32 = 0x13E07;
    const HROTHGAR: u32 = 0x0008_7764;

    #[test]
    fn the_scene_drivers_package_line_names_a_summon_only_for_the_push_trials_three() {
        assert_eq!(summon_of("scene package 0002F2D4 34 0002F2DA"), Some(0x2F2DA));
        assert_eq!(summon_of("scene package 0002F2D4 36 0002F2DB"), Some(0x2F2DB));
        assert_eq!(summon_of("scene package 0002F2D4 34 0002ED5B"), None, "Borri's walk, not a summon");
        assert_eq!(summon_of("scene package 000BECD4 34 0002F2DA"), None, "another scene");
        assert_eq!(summon_of("stage MQ105 90"), None);
        let mut t = Trial::default();
        assert!(t.wants(0x2F2DA));
        t.add(1, 0x10, HROTHGAR, [0.0; 3], 0x2F2DA);
        assert!(!t.wants(0x2F2DA) && t.wants(0x2F2D9), "one standing phantom per package");
        t.fell(1, 2);
        assert!(t.wants(0x2F2DA), "fallen: a re-run of the trial summons again");
    }

    /// Three players in High Hrothgar, one phantom: Bjorn and Freya Fus Ro it in the same server tick (their shout messages one after
    /// the other in the same pump). The server's voice decides each against the live phantoms: the first hits it and runs its script
    /// once; the second finds it fallen (the death fact went out between them) and hits nothing. Whatever the order, one count and one
    /// death, told to all three games alike.
    #[test]
    fn two_players_shouting_one_phantom_count_once_and_every_game_sees_one_death() {
        for order in [[2u16, 3], [3, 2]] {
            let mut v = Voice::new(Vec::new());
            for p in 1..=3u16 {
                v.set_gear(p, vec![(FORCE, 2)], 1.0);
            }
            let mut t = Trial::default();
            let net = 0xFF00_0001;
            t.add(net, 0xFF00_9001, HROTHGAR, [0.0, 400.0, 0.0], 0x2F2DA);
            let (mut counted, mut deaths, mut told) = (Vec::new(), 0, Vec::new());
            for &who in &order {
                let shot = v.shout(who, &format!("{FORCE:08X} 1 0 0"), HROTHGAR, [0.0; 3], &t.actors(HROTHGAR), &|_| true, 1.0).unwrap();
                for h in &shot.hits {
                    if let Ok(r) = t.claim(h.target, who) {
                        assert!(h.effects.contains(&VOICE_PUSH2), "word 2: the effect that counts: {:?}", h.effects);
                        counted.push((who, r));
                        // (the phantom's script kills it: the server's death fact, to every game)
                        if t.fell(h.target, who) {
                            deaths += 1;
                            told.extend((1..=3u16).map(|g| (g, h.target)));
                        }
                    }
                }
            }
            assert_eq!(counted, vec![(order[0], 0xFF00_9001)], "the first shout the server took counts, once ({order:?})");
            assert_eq!(deaths, 1);
            assert_eq!(told, vec![(1, net), (2, net), (3, net)], "every game is told the same one death");
            assert!(t.actors(HROTHGAR).is_empty(), "a fallen phantom is no longer there to hit");
            assert!(t.claim(net, order[1]).is_err(), "a late report of the same hit counts nothing");
        }
    }

    /// stall-mq105-80-push (batch-1127-2225): Freya at (-231,-774) faced the phantom at the spot 000A3F5A (463 away, her yaw 2.9613
    /// right) with her head pitched 0.6 up (the pilot set no pitch for a place goal): 30 shouts, `struck []`, no count. The same shout
    /// pitched at a chest's height over the spot (the pilot's aim since round 65) hits it.
    #[test]
    fn a_word_pitched_0_6_up_sails_over_the_phantom_and_one_aimed_at_its_chest_hits() {
        let mut v = Voice::new(Vec::new());
        v.set_gear(3, vec![(FORCE, 2)], 1.0);
        let mut t = Trial::default();
        t.add(0xFE00_0001, 0xFF00_9001, HROTHGAR, [-148.0, -1230.0, -992.0], 0x2F2DA);
        let at = [-231.0f32, -774.0, -992.0];
        let up = v.shout(3, &format!("{FORCE:08X} 1 2.9613 -0.6000"), HROTHGAR, at, &t.actors(HROTHGAR), &|_| true, 1.0).unwrap();
        assert!(up.hits.is_empty(), "pitched 0.6 up: over the phantom: {:?}", up.hits);
        let (dx, dy) = (-148.0f32 - at[0], -1230.0f32 - at[1]);
        let dz = (-992.0f32 + 100.0) - (at[2] + sk_sim::combat::shouts::VOICE_HEIGHT);
        let pitch = -dz.atan2((dx * dx + dy * dy).sqrt());
        let aimed = v.shout(3, &format!("{FORCE:08X} 1 {} {pitch}", dx.atan2(dy)), HROTHGAR, at, &t.actors(HROTHGAR), &|_| true, 30.0).unwrap();
        assert!(aimed.hits.iter().any(|h| h.target == 0xFE00_0001), "aimed at its chest: the phantom is hit: {:?}", aimed.hits);
    }

    #[test]
    fn a_phantom_in_another_space_or_a_stranger_is_not_the_trials() {
        let mut t = Trial::default();
        t.add(0xFF00_0002, 0xFF00_9002, HROTHGAR, [0.0; 3], 0x2F2D9);
        assert!(t.actors(0x3C).is_empty());
        assert!(t.claim(0x0002_C6CE, 1).is_err(), "Arngeir is not a phantom");
        assert_eq!(t.net_of(0xFF00_9002), Some(0xFF00_0002));
    }
}
