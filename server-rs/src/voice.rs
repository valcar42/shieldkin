//! Server shouts (docs/re/COMBAT.md "Shouts"; sk-sim combat/shouts.rs has the rules). Outside the server's sim region (the
//! inn), a player's game tells the server its player shouted (`shieldkin.voice shout <SHOU> <word 0..2> <yaw> <pitch>`: its
//! own input) and the server decides what the word's cone reaches, with the sim's own cone code (`combat::shout` and
//! `voice_tick`, the decompiled ConeProjectile: the phantom sphere growing by the spread, each target once) on a scratch
//! world of what the server knows there:
//! - the placed references a shout can strike: the Clear Skies fog walls (their base's OBND box, below), so MQ204's walls
//!   (MQ204ShoutTrigger) and Sovngarde's (MQSovngardeShoutTrigger) hear `OnHit` from the server's scripts;
//! - the NPCs the games report (their owner's last position, in the shouter's space; a server-driven one is the sim's own),
//!   whose scripts hear `OnMagicEffectApply` for each of the word's effects (MQ105ShoutTargetScript on Arngeir: Unrelenting
//!   Force sets MQ105 25), with the Stagger effect's magnitude (`+0x3CE390`) over the default mass.
//! The shooter is where the server last had its pose (not where its message says): the client only names the word and the
//! aim. Each player's voice recovers on the server (ShoutRecoveryMult x the word's recovery, `+0x74B5E0`): a shout while it
//! recovers is refused. What it decided goes to every game as events (`shouted`, `struck`, `hit`) and through the story (the
//! fog's Disable, the stage) as the story's commands.
//!
//! Not here (gaps): the world's collision between the voice and a target (no line-of-sight test outside the sim: the
//! scratch world is open); the NPCs' own mass and races (the default); Whirlwind Sprint's dash (the sim does not port the
//! shout: it is the shouter's own body, which its pose stream already shows everywhere; round 155: `sprint_on` ports it); the stagger and damage shown on an
//! NPC by its owner (told, not applied).

use sk_sim::combat::shouts::{self, Shouts};
use sk_sim::combat::Stats;
use sk_sim::features::combat;
use sk_sim::input::{EventKind, Input, SERVER};
use sk_sim::state::flag;
use sk_sim::zones::Volume;
use sk_sim::{step, Entity, Kind, NoBrain, Open, State, Vec3};
use std::collections::BTreeMap;

pub const NS: &str = "shieldkin.voice";

/// The bases whose placed references a shout's cone strikes outside the sim, with their OBND (min, max), read from
/// Skyrim.esm: MQ204ClearSkyFog (MQ204ShoutTrigger, the Throat of the World's path), ClearSkyFogFX512 (MQShoutTrigger)
/// and MQSovngardeFog (MQSovngardeShoutTrigger). The volume is the bound box, not the fog NIF's collision (not imported),
/// as the model gym's shout-fog-mq204.
pub const SHOUT_VOLUMES: [(u32, [f32; 3], [f32; 3]); 3] = [
    (0x0009_700F, [-650.0, -748.0, -256.0], [650.0, 748.0, 512.0]),
    (0x0009_4CA4, [-650.0, -748.0, -256.0], [650.0, 748.0, 512.0]),
    (0x0009_7011, [-650.0, -748.0, -256.0], [650.0, 1542.0, 512.0]),
];

/// A network's slack on the voice's recovery (seconds): a shout the game fired once its own recovery ran out may reach
/// the server this much before the server's.
pub const RECOVERY_SLACK: f64 = 0.25;

/// A placed reference a shout can strike: its form, the space it is in, its box's centre in the world and the box.
#[derive(Clone, Debug, PartialEq)]
pub struct Wall {
    pub form: u32,
    pub space: u32,
    pub centre: Vec3,
    pub vol: Volume,
}

/// The walls of `placed` (`Story::placed_of(bases)`: form, base, space, position, rotation, enabled) whose base is in
/// SHOUT_VOLUMES: the box's centre is the OBND's middle turned by the reference's rotation.
pub fn walls_from(placed: &[(u32, u32, u32, [f32; 3], [f32; 3], bool)]) -> Vec<Wall> {
    let mut out = Vec::new();
    for &(form, base, space, pos, rot, _) in placed {
        let Some(&(_, lo, hi)) = SHOUT_VOLUMES.iter().find(|v| v.0 == base) else { continue };
        let rot = Vec3::new(rot[0], rot[1], rot[2]);
        let mid = Vec3::new((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5);
        let half = Vec3::new((hi[0] - lo[0]) * 0.5, (hi[1] - lo[1]) * 0.5, (hi[2] - lo[2]) * 0.5);
        let centre = Vec3::new(pos[0], pos[1], pos[2]).add(sk_sim::zones::rotate(rot, mid));
        out.push(Wall { form, space, centre, vol: Volume { half, rot, sphere: false, items: false } });
    }
    out.sort_by_key(|w| w.form);
    out
}

/// (mq-run round 336) MQTotWHazardTrig (ACTI 00105964, script MQTotWHazardSCRIPT): the gale triggers on the Throat of the World's
/// path past the first fog wall (00105965 before the narrow bridge, 0010F764 below the summit). Decompiled (docs/re/COMBAT.md, "The
/// Throat of the World's gales"): OnHit with akProjectile VoiceClearSkiesProjectile01 (0003F50E, the first word) or 03 (000732C7,
/// the second and third) plays "stopEffect" on its linked reference (the blizzard hazard), waits 2.13 s, disables the hazard and
/// itself, for good (no timer, nothing enables them again). The invisible wall (CollisionMarker 00106384 / 0010F765) is the
/// hazard's enable child (XESP) and follows it. The volume is the reference's own box primitive (XPRM), exact.
pub const GALE_TRIGGER: u32 = 0x0010_5964;

/// (mq-run round 390) MQ204HrothgarPushback (ACTI 0009DD0E): the FIRST gale, at High Hrothgar's courtyard arch (trigger 0009DD0F,
/// and 00097010 further up the path with the same scripts and no hazard). Round 336 chose the gales by the one base above, so
/// this one was no wall of the voice: no server shout struck it, and each game opened it for itself (a game run: one bot of
/// three got past). The base carries two scripts. MQ204HrothgarPushbackSCRIPT (auto state "blocking"), read from the compiled
/// script: OnHit with projectileRef voicelv01 (0003F50E) or voicelv02 / voicelv03 (both 000732C7) does, with no wait,
/// CollBox.Disable(), CollBox.Delete(), Disable(), Delete(), GotoState("clear"); CollBox is the invisible wall 00034E03 (a
/// property of the base, so of both references). No timer, nothing enables it again. MQTotWHazardSCRIPT (as GALE_TRIGGER's)
/// takes the linked blizzard hazard 00105375 away after its 2.13 s. The enable parent runs the other way here: the trigger
/// 0009DD0F is the WALL's enable child.
pub const GALE_PUSHBACK: u32 = 0x0009_DD0E;

/// Every base whose boxed references are gale triggers: told Clear Skies by the word's projectile (story.rs `struck`).
pub const GALE_TRIGGERS: [u32; 2] = [GALE_TRIGGER, GALE_PUSHBACK];

/// SK_TOTW_GALES=0: the gale triggers are no walls of the voice (as before round 336: nothing hears a Clear Skies there).
pub fn gales_on() -> bool {
    std::env::var("SK_TOTW_GALES").map_or(true, |v| v != "0")
}

/// The gale triggers as walls, from `Story::boxes_of(GALE_TRIGGER)` (form, space, position, rotation, half-extents).
pub fn gale_walls(boxes: &[(u32, u32, [f32; 3], [f32; 3], [f32; 3])]) -> Vec<Wall> {
    let mut out: Vec<Wall> = boxes
        .iter()
        .map(|&(form, space, pos, rot, half)| Wall {
            form,
            space,
            centre: Vec3::new(pos[0], pos[1], pos[2]),
            vol: Volume { half: Vec3::new(half[0], half[1], half[2]), rot: Vec3::new(rot[0], rot[1], rot[2]), sphere: false, items: false },
        })
        .collect();
    out.sort_by_key(|w| w.form);
    out
}

/// Every reference a shout strikes, from the story's world data: the fog walls, and with `gales` the gale triggers.
pub fn walls_of(story: &crate::story::Story, gales: bool) -> Vec<Wall> {
    let mut out = walls_from(&story.placed_of(&SHOUT_VOLUMES.map(|v| v.0)));
    if gales {
        for base in GALE_TRIGGERS {
            out.extend(gale_walls(&story.boxes_of(base)));
        }
        out.sort_by_key(|w| w.form);
    }
    out
}

/// The cone projectile (PROJ) that carries the aimed spell `aimed` of a shout's word (OnHit's akProjectile), 0 if it is no word's.
pub fn projectile_of(aimed: u32) -> u32 {
    shouts::DEFS.iter().flat_map(|d| d.words.iter()).find(|w| w.aimed == aimed).map_or(0, |w| w.cone.form)
}

/// An actor the server knows in the shouter's space: its form and where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Actor {
    pub form: u32,
    pub pos: [f32; 3],
}

/// The word reached an actor: the Stagger it plays (0: none), the health damage, its effects (`OnMagicEffectApply`), and
/// whether the word killed it.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub target: u32,
    pub stagger: f32,
    pub damage: f32,
    pub effects: [u32; 2],
    pub dead: bool,
}

/// What a shout did: the word fired (`level` 0..2), the voice's recovery it started (seconds), the walls it struck (form,
/// the aimed spell: OnHit's akSource) in the order the cone reached them, and the actors it hit. `ported` false: a shout
/// the sim does not port (Whirlwind Sprint, the others): told as shouted, nothing decided.
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub shout: u32,
    pub level: u8,
    pub ported: bool,
    pub recovery: f32,
    pub struck: Vec<(u32, u32)>,
    pub hits: Vec<Hit>,
    /// (round 155) Whirlwind Sprint's dash: the shouter moved along the aim's heading (`sprint_on`)
    pub dash: Option<Dash>,
}

/// (mq-run round 155) A Whirlwind Sprint word's dash: the heading it carries its shouter along (the aim's yaw) and the word
/// (sk-sim shouts `SPRINT_WORDS`: its effect, the clip's time, the stand-in distance). The word's effect is delivered to the shouter
/// itself (delivery self): its scripts hear `OnMagicEffectApply` with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dash {
    pub yaw: f32,
    pub word: shouts::SprintWord,
}

impl Dash {
    /// Where the shouter is `elapsed` seconds into the dash that began at `from` (sk-sim `shouts::dash_at`).
    pub fn at(&self, from: [f32; 3], elapsed: f32) -> [f32; 3] {
        shouts::dash_at(from, self.yaw, &self.word, elapsed)
    }
    pub fn secs(&self) -> f32 {
        self.word.secs
    }
}

/// Whirlwind Sprint (sk-sim shouts `WHIRLWIND_SPRINT`).
pub const SPRINT: u32 = shouts::WHIRLWIND_SPRINT;

/// (mq-run round 155) Whirlwind Sprint on the server: a player's word of it is a ported shout (its recovery, its words capped by the
/// server's record) whose dash moves that player on the server. `SK_WHIRLWIND_SPRINT=0`: off (told only, as before: the shouter's own
/// game's dash, seen through its pose stream).
/// (mq-run round 352) The voice recovery a story outcome's scripts set on the player: the seconds of the last
/// `Actor.SetVoiceRecoveryTime` among its engine commands whose target is the player (MQ105QuestScript.StartNewTarget before each of
/// the push trial's phantoms: `Game.GetPlayer().SetVoiceRecoveryTime(0)`). The games run the command; the server's own voice
/// (`Voice::set_recovery`) must too, or it refuses the word the script just freed (batch-1205-1223/23c61a1d: three shouts at the first
/// phantom refused "voice recovering (4.1 s left)", the server's count one behind the games', MQ105 90 first set by a game's report).
/// SK_STORY_VOICE_RECOVERY=0: off (the command is the games' only, as before).
pub fn recovery_set(calls: &[crate::story::Call]) -> Option<f32> {
    if std::env::var("SK_STORY_VOICE_RECOVERY").is_ok_and(|v| v == "0") {
        return None;
    }
    calls.iter().rev().find(|c| c.native.eq_ignore_ascii_case("Actor.SetVoiceRecoveryTime") && c.target == crate::papyrus::model::PLAYER_REF && c.alias < 0).map(|c| match c.args.first() {
        Some(crate::net::CmdArg::Float(f)) if f.is_finite() => *f,
        Some(crate::net::CmdArg::Int(i)) => *i as f32,
        _ => 0.0,
    })
}

pub fn sprint_on() -> bool {
    std::env::var("SK_WHIRLWIND_SPRINT").map_or(true, |v| v != "0")
}

/// The spell a shout's word casts (its SHOU SNAM entry): what the shouter's scripts hear as `OnSpellCast(akSpell)`
/// (playerin.rs; MQ104PlayerScript wants ForcePushSpell 00013E09, Unrelenting Force's first word). None for a shout not ported.
pub fn word_spell(shout: u32, level: u8) -> Option<u32> {
    shouts::def(shout).and_then(|d| d.words.get(level as usize)).map(|w| w.spell)
}

/// The shout words whose spell's magic effects carry a story script, for shouts the server's sim does not port (their cone is
/// each game's own): (SHOU, word 0..2, the word's spell (SHOU SNAM), its scripted effects (SPEL EFID with an MGEF script)), read
/// from Skyrim.esm. Call Dragon's words 1 and 2 cast VoiceCallDragon01 000FEAD2 (effect 000FEAD1, no script); only the third,
/// VoiceCallDragon03 00046B85, has VoiceCallDragonEffect 00049454 (CallDragonEffectScript: SendStoryEvent MQCallDragonKeyword
/// 00046B88 -> MQCallDragon; MQ301 150). mq-run round 95.
pub const WORD_EFFECTS: &[(u32, u8, u32, &[u32])] = &[(0x0004_6B8C, 2, 0x0004_6B85, &[0x0004_9454])];

/// The scripted magic effects a shout's word starts on its shouter (`WORD_EFFECTS`); empty for most.
pub fn word_effects(shout: u32, level: u8) -> &'static [u32] {
    WORD_EFFECTS.iter().find(|e| e.0 == shout && e.1 == level).map_or(&[], |e| e.3)
}

/// A player's shout message: (SHOU, word 0..2, yaw, pitch). None for a malformed one.
pub fn parse_shout(payload: &str) -> Option<(u32, u8, f32, f32)> {
    let mut it = payload.split_whitespace();
    let form = u32::from_str_radix(it.next()?.trim_start_matches("0x"), 16).ok()?;
    let level: u8 = it.next()?.parse().ok()?;
    let yaw: f32 = it.next()?.parse().ok()?;
    let pitch: f32 = it.next()?.parse().ok()?;
    (level <= 2 && yaw.is_finite() && pitch.is_finite()).then_some((form, level, yaw, pitch))
}

#[derive(Default)]
pub struct Voice {
    pub walls: Vec<Wall>,
    /// each player's voice: when it has recovered (server seconds)
    until: BTreeMap<u16, f64>,
    /// each player's known shouts and ShoutRecoveryMult (its `pfighter`)
    known: BTreeMap<u16, (Vec<(u32, u8)>, f32)>,
    /// each player's last word told (server seconds)
    last: BTreeMap<u16, f64>,
    pub shots: u64,
    pub refused: u64,
}

impl Voice {
    pub fn new(walls: Vec<Wall>) -> Voice {
        Voice { walls, ..Default::default() }
    }

    /// The player's known shouts and ShoutRecoveryMult, from its game's `pfighter` (simhost::parse_gear).
    pub fn set_gear(&mut self, player: u16, shouts: Vec<(u32, u8)>, srm: f32) {
        self.known.insert(player, (shouts, if srm.is_finite() && srm >= 0.0 { srm } else { 1.0 }));
    }

    pub fn leave(&mut self, player: u16) {
        self.until.remove(&player);
        self.known.remove(&player);
        self.last.remove(&player);
    }

    /// A script set the player's voice recovery (`Actor.SetVoiceRecoveryTime` on the player, `recovery_set`): the story's player is the
    /// party, and every game runs the command on its own player, so every player's voice has recovered `secs` from `now`. -> the
    /// players whose voice was still recovering past that (their next word is no longer refused).
    pub fn set_recovery(&mut self, secs: f32, now: f64) -> usize {
        let to = now + f64::from(secs.max(0.0));
        let mut cut = 0;
        for t in self.until.values_mut().filter(|t| **t > to) {
            *t = to;
            cut += 1;
        }
        cut
    }

    /// `player` shouted `payload` (see `parse_shout`) standing at `at` in `space`, at server time `now`: what the word
    /// did, or why it is refused. `actors`: the NPCs the server knows there; `enabled`: whether a wall is still enabled
    /// (the story's record: a fog already cleared is not struck again).
    pub fn shout(&mut self, player: u16, payload: &str, space: u32, at: [f32; 3], actors: &[Actor], enabled: &dyn Fn(u32) -> bool, now: f64) -> Result<Shot, String> {
        let Some((form, level, yaw, pitch)) = parse_shout(payload) else { return Err(format!("malformed shout '{payload}'")) };
        // no word fires sooner than fShoutTime1 after the last (the charge state machine): a flood is refused, whatever the shout
        if self.last.get(&player).is_some_and(|&t| now < t + shouts::SHOUT_TIME1 as f64) {
            self.refused += 1;
            return Err("too soon after the last word".into());
        }
        self.last.insert(player, now);
        if form == shouts::WHIRLWIND_SPRINT && sprint_on() {
            if let Some(&t) = self.until.get(&player).filter(|&&t| now + RECOVERY_SLACK < t) {
                self.refused += 1;
                return Err(format!("voice recovering ({:.1} s left)", t - now));
            }
            let (words, srm) = match self.known.get(&player) {
                Some((k, srm)) => (k.iter().find(|s| s.0 == form).map_or(0, |s| s.1), *srm),
                None => (0, 1.0),
            };
            let level = if words > 0 { level.min(words.min(3) - 1) } else { level };
            let Some(&word) = shouts::sprint_word(form, level) else { return Err(format!("no word {level}")) };
            self.until.insert(player, now + (srm * word.recovery) as f64);
            self.shots += 1;
            return Ok(Shot { shout: form, level, ported: true, recovery: srm * word.recovery, struck: Vec::new(), hits: Vec::new(), dash: Some(Dash { yaw, word }) });
        }
        let Some(def) = shouts::def(form) else {
            // (not ported: no cone here) the word is still capped by the words the server's record says it learned, so a game
            // cannot shout a story word (Call Dragon's third, `word_effects`) its player does not know
            let level = match self.known.get(&player).and_then(|(k, _)| k.iter().find(|s| s.0 == form)) {
                Some(&(_, words)) if words > 0 => level.min(words.min(3) - 1),
                _ => level,
            };
            self.shots += 1;
            return Ok(Shot { shout: form, level, ported: false, recovery: 0.0, struck: Vec::new(), hits: Vec::new(), dash: None });
        };
        if let Some(&t) = self.until.get(&player).filter(|&&t| now + RECOVERY_SLACK < t) {
            self.refused += 1;
            return Err(format!("voice recovering ({:.1} s left)", t - now));
        }
        // the words it can use: its game's, capped by the server's record of what it learned (when there is one)
        let (words, srm) = match self.known.get(&player) {
            Some((k, srm)) => (k.iter().find(|s| s.0 == form).map_or(0, |s| s.1), *srm),
            None => (0, 1.0),
        };
        let level = if words > 0 { level.min(words.min(3) - 1) } else { level };
        let w = &def.words[level as usize];
        let shot = resolve(form, level, yaw, pitch, at, actors, self.walls.iter().filter(|w| w.space == space && enabled(w.form)), srm)?;
        self.until.insert(player, now + (srm * w.recovery) as f64);
        self.shots += 1;
        Ok(shot)
    }
}

/// The word's cone on a scratch world (the sim's own rules, `combat::shout` then `voice_tick` tick by tick until the cone
/// is spent): the shouter a player at `at`, the actors as NPCs, the walls as volumes.
fn resolve<'a>(form: u32, level: u8, yaw: f32, pitch: f32, at: [f32; 3], actors: &[Actor], walls: impl Iterator<Item = &'a Wall>, srm: f32) -> Result<Shot, String> {
    const ME: u32 = 1;
    const ACTOR0: u32 = 1000;
    const WALL0: u32 = 100_000;
    let def = shouts::def(form).ok_or("not ported")?;
    let w = def.words[level as usize];
    let origin = Vec3::new(at[0], at[1], at[2]);
    let reach = w.cone.range + 2.0 * shouts::cone_radius(&w.cone, w.cone.range) + 2000.0;
    let mut s = State::new(0x5eed_70ce);
    let mut p = Entity::new(ME, Kind::Player, 0x14, origin, yaw);
    p.client = 1;
    p.set(flag::GROUNDED, true);
    s.insert(p);
    let mut fx = Vec::new();
    let mut sh = Shouts::NONE;
    sh.set(form, level + 1);
    sh.recovery_mult = srm;
    fx.push(Input { tick: 0, seq: 1, client: SERVER, kind: combat::op::Fighter { entity: ME, stats: Box::new(Stats { shouts: sh, ..Stats::unarmed_nord() }) }.into() });
    let mut forms = BTreeMap::new();
    for (k, a) in actors.iter().enumerate() {
        let pos = Vec3::new(a.pos[0], a.pos[1], a.pos[2]);
        if pos.sub(origin).len() > reach {
            continue;
        }
        let id = ACTOR0 + k as u32;
        let mut n = Entity::new(id, Kind::Npc, a.form, pos, 0.0);
        n.set(flag::GROUNDED, true);
        s.insert(n);
        forms.insert(id, a.form);
        fx.push(Input { tick: 0, seq: 2 + k as u64, client: SERVER, kind: combat::op::Fighter { entity: id, stats: Box::new(Stats::unarmed_nord()) }.into() });
    }
    for (k, wall) in walls.enumerate() {
        if wall.centre.sub(origin).len() > reach + wall.vol.half.len() {
            continue;
        }
        let id = WALL0 + k as u32;
        s.insert(Entity::new(id, Kind::Trigger, wall.form, wall.centre, 0.0));
        s.ext.zones.volumes.insert(id, wall.vol);
        forms.insert(id, wall.form);
    }
    let mut ev = Vec::new();
    step(&mut s, &mut Open, &mut NoBrain, &fx, &mut ev);
    // the hold that gives the word by the charge rule, for a caster knowing exactly that many words
    let held_ms = [0, 500, 900][level as usize];
    let shout = Input { tick: s.tick, seq: 1, client: 1, kind: combat::op::Shout { entity: ME, shout: form, held_ms, yaw, pitch }.into() };
    let mut ev = Vec::new();
    step(&mut s, &mut Open, &mut NoBrain, &[shout], &mut ev);
    if let Some(why) = ev.iter().find_map(|e| if let EventKind::Refused { why, .. } = e.kind { Some(why) } else { None }) {
        return Err(format!("refused by the rules: {why:?}"));
    }
    let max_ticks = (w.cone.range / w.cone.speed * sk_sim::sim::TICK_HZ as f32) as u32 + 4;
    for _ in 0..max_ticks {
        if s.ext.combat.voice.flights.is_empty() {
            break;
        }
        step(&mut s, &mut Open, &mut NoBrain, &[], &mut ev);
    }
    let mut shot = Shot { shout: form, level, ported: true, recovery: srm * w.recovery, struck: Vec::new(), hits: Vec::new(), dash: None };
    for e in &ev {
        if let Some(&combat::ev::Struck { target, source, .. }) = e.kind.get::<combat::ev::Struck>() {
            if let Some(&f) = forms.get(&target) {
                shot.struck.push((f, source));
            }
        } else if let Some(&combat::ev::Hit { target, damage, stagger, .. }) = e.kind.get::<combat::ev::Hit>() {
            if let Some(&f) = forms.get(&target) {
                shot.hits.push(Hit { target: f, stagger, damage, effects: w.mgef, dead: false });
            }
        } else if let Some(&combat::ev::Death { entity, .. }) = e.kind.get::<combat::ev::Death>() {
            if let Some(h) = forms.get(&entity).and_then(|f| shot.hits.iter_mut().find(|h| h.target == *f)) {
                h.dead = true;
            }
        }
    }
    Ok(shot)
}

/// The events every game is told (`shieldkin.voice <name> <payload>`): `shouted <player> <SHOU> <word>`, `struck <player>
/// <reference> <spell>`, `hit <player> <actor> <stagger> <damage>`. Each is an event (a one-shot happening, logged and shown
/// once); what lasts (the fog off, the stage) is the story's fact.
pub fn told(player: u16, s: &Shot) -> Vec<(&'static str, String)> {
    let mut out = vec![("shouted", format!("{player} {:08X} {}", s.shout, s.level))];
    for (t, src) in &s.struck {
        out.push(("struck", format!("{player} {t:08X} {src:08X}")));
    }
    for h in &s.hits {
        out.push(("hit", format!("{player} {:08X} {:.2} {:.2}", h.target, h.stagger, h.damage)));
    }
    out
}

/// Round 99's voice targets the server moves itself (`targets`); SK_VOICE_SERVER_ACTORS=0 leaves them out, as before (only the NPCs the
/// games report).
pub fn server_actors_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_VOICE_SERVER_ACTORS").map_or(true, |v| v != "0"))
}

/// Round 99's Dragonrend landing (`grounds`); SK_STORY_DRAGONREND=0 turns it off (the word's effects are still heard).
pub fn dragonrend_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_STORY_DRAGONREND").map_or(true, |v| v != "0"))
}

/// The actors a shout in `space` can reach, each where the server has it (mq-run round 99): first the ones the server moves itself
/// (`moved`: its story flyers, flyers.rs, and the server-driven NPCs of its regions, as (form, space, position)), at the server's own
/// pose; then the NPCs the games report (`reported`, their owner's last position; a server-moved one is not taken twice); then the story's
/// alias actors no game reports and the server does not move (`story`: where the story has them, `Story::ref_place`). Before, only the
/// reported NPCs were in the cone, less the server-driven ones, so a server-flown dragon and an alias actor no game reports (the Throat
/// of the World's Alduin, MQ206 alias 61, in the leg replay) were never hit. With SK_VOICE_SERVER_ACTORS=0 only `reported`.
pub fn targets(space: u32, moved: &[(u32, u32, [f32; 3])], reported: &[Actor], story: &[(u32, u32, [f32; 3])]) -> Vec<Actor> {
    if !server_actors_on() {
        return reported.to_vec();
    }
    let mut out: Vec<Actor> = moved.iter().filter(|m| m.1 == space).map(|m| Actor { form: m.0, pos: m.2 }).collect();
    for r in reported {
        if !out.iter().any(|a| a.form == r.form) {
            out.push(*r);
        }
    }
    for s in story.iter().filter(|s| s.1 == space) {
        if !out.iter().any(|a| a.form == s.0) {
            out.push(Actor { form: s.0, pos: s.2 });
        }
    }
    out
}

/// MQAlduinIgnoreDragonrend (GLOB 000CAF93): MQ206 230's fragment sets it to 1 as Alduin escapes.
pub const IGNORE_DRAGONREND: u32 = 0x000C_AF93;

/// Does a word's effects ground the actor it reached (Dragonrend's VoiceDragonrendEffectScript, MGEF 0003EA30, "Prevent Flying")? A
/// stand-in for the engine's forced landing (the flight states and their writers are not decompiled, docs/re/AI.md GetIsFlying 594): the
/// effect grounds the actor at once, and GetIsFlying reads 0 `LANDING_S` later (model.rs `landing`, as a script's SetAllowFlying(false)).
/// The effect's conditions are not in the export; MQAlduinIgnoreDragonrend at 1 (`ignore`) is taken as the one that turns it off (230's
/// fragment sets it as Alduin escapes, a stated reading of the global's name and use, not a decompiled condition).
pub fn grounds(effects: &[u32], ignore: f32) -> bool {
    dragonrend_on() && ignore < 0.5 && effects.contains(&shouts::DRAGONREND_PREVENT_FLYING)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKIES: u32 = 0x3CD34;
    const FORCE: u32 = 0x13E07;
    // (round 155: Whirlwind Sprint is ported now; Become Ethereal, BecomeEtherealShout 00032920, is not)
    const ETHEREAL: u32 = 0x32920;
    // MQ204's first wall on the path (world.txt: R 00094CCF 0009700F 000096EA 58481.6 -39990.7 24701.4, rot z 5.5532)
    const WALL: u32 = 0x94CCF;

    fn fog() -> Vec<Wall> {
        walls_from(&[(WALL, 0x9700F, 0x3C, [58481.6, -39990.7, 24701.4], [0.0, 0.0, 5.5532], true), (0x12345, 0x777, 0x3C, [0.0; 3], [0.0; 3], true)])
    }

    /// stall-mq204-86-nav's host spawn (58061, -39154, 24433) aiming at the goal inside the wall's box
    fn aim_at(from: [f32; 3], to: [f32; 3]) -> (f32, f32) {
        let (dx, dy, dz) = (to[0] - from[0], to[1] - from[1], to[2] - (from[2] + shouts::VOICE_HEIGHT));
        (sk_sim::dmath::atan2(dx, dy), -sk_sim::dmath::atan2(dz, (dx * dx + dy * dy).sqrt()))
    }

    #[test]
    fn the_fog_wall_is_its_obnd_box_turned_with_the_reference() {
        let w = fog();
        assert_eq!(w.len(), 1, "only the shout volumes' bases");
        assert_eq!(w[0].vol.half, Vec3::new(650.0, 748.0, 384.0));
        // the box's middle is 128 up; x and y are centred
        assert!((w[0].centre.z - (24701.4 + 128.0)).abs() < 0.01 && (w[0].centre.x - 58481.6).abs() < 0.01);
    }

    /// (mq-run round 352; batch-1205-1223/23c61a1d, leg mqrun-05b-mq105-trials) MQ105QuestScript.StartNewTarget before each push
    /// trial phantom: `Game.GetPlayer().SetVoiceRecoveryTime(0)`. The party shouted 16 s before the first phantom stood; without the
    /// script's reset the server refused all three words at it ("voice recovering (4.1 s left)") while each game, which ran the
    /// command, let its player shout: the games counted a phantom the server had not, and MQ105 90 came first as a game's report.
    #[test]
    fn round352_a_scripts_set_voice_recovery_time_on_the_player_frees_every_players_voice() {
        use crate::net::CmdArg;
        use crate::story::{Call, Route};
        let call = |native: &str, target: u32, secs: f32| Call { native: native.into(), target, alias: -1, args: vec![CmdArg::Float(secs)], route: Route::Everyone, root: Default::default() };
        // the rule reads the player's command only: another actor's, or another native, is not the party's voice
        assert_eq!(recovery_set(&[call("Actor.SetVoiceRecoveryTime", 0x14, 0.0)]), Some(0.0));
        assert_eq!(recovery_set(&[call("Actor.SetVoiceRecoveryTime", 0x14, 30.0), call("actor.setvoicerecoverytime", 0x14, 2.0)]), Some(2.0), "the last one stands");
        assert_eq!(recovery_set(&[call("Actor.SetVoiceRecoveryTime", 0x886B3, 0.0), call("Actor.SetGhost", 0x14, 0.0)]), None);
        let mut v = Voice::new(fog());
        let at = [58061.0, -39154.0, 24433.0];
        let word = format!("{SKIES:08X} 0 0 0");
        for p in 1..=3 {
            assert!(v.shout(p, &word, 0x3C, at, &[], &|_| true, 10.0).is_ok());
            assert!(v.shout(p, &word, 0x3C, at, &[], &|_| true, 12.0).is_err(), "#{p}'s voice recovers 5 s");
        }
        // the script's reset at 12.5 s: every player's voice (the story's player is the party) has recovered
        assert_eq!(v.set_recovery(0.0, 12.5), 3);
        for p in 1..=3 {
            assert!(v.shout(p, &word, 0x3C, at, &[], &|_| true, 13.5).is_ok(), "#{p}'s word after the reset is taken");
        }
        // a longer recovery than the one running never lengthens it (the engine's setter is the script's own value; the server's
        // refusal only ever gets shorter by it), and a voice already recovered is not counted
        assert_eq!(v.set_recovery(60.0, 14.0), 0);
        assert_eq!(v.set_recovery(0.0, 100.0), 0);
    }

    #[test]
    fn clear_skies_at_the_fog_strikes_it_once_with_voice_clear_skies_1() {
        let mut v = Voice::new(fog());
        let at = [58061.0, -39154.0, 24433.0];
        let (yaw, pitch) = aim_at(at, [58200.0, -39373.0, 24600.0]);
        let s = v.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|_| true, 10.0).unwrap();
        assert_eq!(s.struck, vec![(WALL, 0x3F50B)]);
        assert_eq!(s.recovery, 5.0);
        // the voice recovers 5 s: a second shout at once is refused, after it is not
        assert!(v.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|_| true, 12.0).is_err());
        assert!(v.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|_| true, 15.0).is_ok());
        // another space, or a wall the story disabled: nothing struck
        assert!(v.shout(2, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x1234, at, &[], &|_| true, 20.0).unwrap().struck.is_empty());
        assert!(v.shout(3, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|f| f != WALL, 20.0).unwrap().struck.is_empty());
        // shouting away from it: nothing
        assert!(v.shout(4, &format!("{SKIES:08X} 0 {} {pitch}", yaw + 3.14159), 0x3C, at, &[], &|_| true, 20.0).unwrap().struck.is_empty());
    }

    #[test]
    fn unrelenting_force_hits_the_actor_ahead_with_its_effects_and_the_words_known_cap_it() {
        let mut v = Voice::new(Vec::new());
        let arngeir = Actor { form: 0x2C6CE, pos: [0.0, 300.0, 0.0] };
        let behind = Actor { form: 0x2C6CF, pos: [0.0, -300.0, 0.0] };
        let s = v.shout(1, &format!("{FORCE:08X} 0 0 0"), 7, [0.0; 3], &[arngeir, behind], &|_| true, 0.0).unwrap();
        assert_eq!(s.hits.len(), 1);
        assert_eq!((s.hits[0].target, s.hits[0].effects), (0x2C6CE, [0x13E08, 0xEA075]));
        assert!((s.hits[0].stagger - 0.75).abs() < 1e-4 && (s.hits[0].damage - 2.0).abs() < 1e-4, "{:?}", s.hits[0]);
        // the player knows one word: a claimed third word is the first
        v.set_gear(2, vec![(FORCE, 1)], 1.0);
        let s = v.shout(2, &format!("{FORCE:08X} 2 0 0"), 7, [0.0; 3], &[arngeir], &|_| true, 0.0).unwrap();
        assert_eq!((s.level, s.recovery), (0, 15.0));
        // ShoutRecoveryMult halves the recovery
        v.set_gear(3, vec![(FORCE, 3)], 0.5);
        assert_eq!(v.shout(3, &format!("{FORCE:08X} 2 0 0"), 7, [0.0; 3], &[], &|_| true, 0.0).unwrap().recovery, 22.5);
    }

    /// The extracted game data (SK_GAMEDATA_CACHE, else ~/.cache/sk-allq/catalog); the test is skipped without it
    /// (Bethesda data never ships with the repo).
    fn catalog() -> Option<std::path::PathBuf> {
        let d = std::env::var("SK_GAMEDATA_CACHE").map(std::path::PathBuf::from).ok().or_else(|| std::env::var("HOME").ok().map(|h| std::path::Path::new(&h).join(".cache/sk-allq/catalog")))?;
        d.join("bindings.txt").exists().then_some(d)
    }

    #[test]
    fn mq204_stage_90_from_a_server_fired_clear_skies_on_the_fog_wall() {
        // stall-mq204-86-nav: MQ204 at 86, the host on the path short of the first wall (00094CCF), Clear Skies' first word at
        // the goal inside its box. The server's walls come from the story's world data; its cone strikes the wall; the wall's
        // MQ204ShoutTrigger (OnHit, akSource VoiceClearSkies1) sets 90 and turns its fog off: on the server, for every game.
        const MQ204: u32 = 0x2D515;
        let Some(dir) = catalog() else { return };
        let mut st = crate::story::Story::load(&dir).unwrap();
        st.set_stage(MQ204, 86, 1.0);
        assert_eq!(st.stage_of(MQ204), Some(86));
        let walls = walls_from(&st.placed_of(&SHOUT_VOLUMES.map(|v| v.0)));
        assert!(walls.iter().any(|w| w.form == WALL && w.space == 0x3C), "the path's walls are in Tamriel: {:08X?}", walls.iter().map(|w| (w.form, w.space)).collect::<Vec<_>>());
        assert!(walls.len() >= 10, "MQ204's walls and Sovngarde's: {}", walls.len());
        let mut v = Voice::new(walls);
        let at = [58061.0, -39154.0, 24433.0];
        let (yaw, pitch) = aim_at(at, [58200.0, -39373.0, 24600.0]);
        let shot = v.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 5.0).unwrap();
        // (the fog boxes are the FX model's bound boxes, 1300 x 1496, and overlap along the path: the cone reaches several)
        assert!(shot.struck.contains(&(WALL, 0x3F50B)), "{:08X?}", shot.struck);
        assert!(shot.struck.iter().all(|s| s.1 == 0x3F50B), "VoiceClearSkies1 on each");
        let mut stages = Vec::new();
        let mut calls = Vec::new();
        for &(t, src) in &shot.struck {
            let o = st.struck(t, src, 5.0);
            stages.extend(o.stages);
            calls.extend(o.calls);
        }
        assert!(stages.contains(&(MQ204, 90)), "{stages:?}");
        assert_eq!(st.stage_of(MQ204), Some(90));
        assert!(calls.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Disable") && c.target == WALL), "the fog goes off in every game");
        assert!(!st.ref_enabled(WALL), "the server's record: off");
        // a second shout after the voice recovered: the wall is off, nothing is struck again, 90 is told once
        let again = v.shout(2, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 20.0).unwrap();
        assert!(!again.struck.iter().any(|s| s.0 == WALL));
    }

    // (mq-run round 336) the Throat of the World's gales: the trigger before the narrow bridge and the one below the summit, each
    // with its blizzard hazard (the trigger's linked reference) and the invisible wall that is the hazard's enable child
    const GALE_BRIDGE: (u32, u32, u32) = (0x105965, 0x105376, 0x106384);
    const GALE_SUMMIT: (u32, u32, u32) = (0x10F764, 0x10F763, 0x10F765);

    /// The story with the catalogue's enable parents (the XE lines an old catalogue lacks: SK_ACTIVATE_PARENTS, the server's
    /// --activate-parents file). None, said aloud, without either.
    fn gale_story() -> Option<crate::story::Story> {
        let dir = catalog()?;
        let mut st = crate::story::Story::load(&dir).unwrap();
        if st.enable_parents() == 0 {
            let Some(text) = std::env::var("SK_ACTIVATE_PARENTS").ok().and_then(|p| std::fs::read_to_string(p).ok()) else {
                crate::proofinputs::not_checked("the gales need the enable parents (SK_ACTIVATE_PARENTS)");
                return None;
            };
            st.add_activate_parents(&text);
        }
        Some(st)
    }

    /// One gale: `word` of Clear Skies from `at` at the trigger's middle. Before the script's 2.13 s nothing is off; after it the
    /// hazard, the trigger and the invisible wall are, by the script's two Disables and the enable parent, and they stay off.
    fn gale_opens(st: &mut crate::story::Story, gale: (u32, u32, u32), at: [f32; 3], word: u8, aimed: u32) {
        let (trigger, hazard, wall) = gale;
        let walls = walls_of(st, true);
        let w = walls.iter().find(|w| w.form == trigger).unwrap_or_else(|| panic!("{trigger:08X} is a wall of the voice")).clone();
        assert_eq!(w.space, 0x3C);
        assert!(st.ref_enabled(trigger) && st.ref_enabled(hazard) && st.ref_enabled(wall), "the gale blows and the wall stands");
        let to = [w.centre.x, w.centre.y, w.centre.z];
        let (yaw, pitch) = aim_at(at, to);
        let mut v = Voice::new(walls);
        v.set_gear(1, vec![(SKIES, 3)], 1.0);
        v.set_gear(2, vec![(SKIES, 3)], 1.0);
        // a cast that does not reach it (6000 further back on the same line: past the longest word's range, 3740) strikes it not,
        // and nothing happens
        let (dx, dy) = (at[0] - to[0], at[1] - to[1]);
        let d = (dx * dx + dy * dy).sqrt().max(1.0);
        let far = [at[0] + dx / d * 6000.0, at[1] + dy / d * 6000.0, at[2]];
        let (fyaw, fpitch) = aim_at(far, to);
        let miss = v.shout(2, &format!("{SKIES:08X} {word} {fyaw} {fpitch}"), 0x3C, far, &[], &|f| st.ref_enabled(f), 100.0).unwrap();
        assert!(!miss.struck.iter().any(|s| s.0 == trigger), "{:08X?}", miss.struck);
        assert!(st.tick(110.0).calls.is_empty() && st.ref_enabled(wall));
        // the cast at it
        let shot = v.shout(1, &format!("{SKIES:08X} {word} {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 200.0).unwrap();
        assert!(shot.struck.contains(&(trigger, aimed)), "{:08X?}", shot.struck);
        let mut calls = Vec::new();
        for &(t, src) in &shot.struck {
            calls.extend(st.struck(t, src, 200.0).calls);
        }
        let off = |calls: &[crate::story::Call], f: u32| calls.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Disable") && c.target == f);
        assert!(!off(&calls, hazard) && !off(&calls, wall) && st.ref_enabled(wall), "the script waits 2.13 s first");
        calls.extend(st.tick(202.0).calls);
        assert!(!off(&calls, wall) && st.ref_enabled(wall) && st.ref_enabled(trigger), "2.0 s: still shut");
        calls.extend(st.tick(202.2).calls);
        assert!(off(&calls, hazard) && off(&calls, trigger), "the script's two Disables, for every game: {:?}", calls.iter().map(|c| (&c.native, c.target)).collect::<Vec<_>>());
        assert!(off(&calls, wall), "the invisible wall follows its enable parent, for every game");
        assert!(!st.ref_enabled(hazard) && !st.ref_enabled(trigger) && !st.ref_enabled(wall), "the server's record (a joiner's): off");
        // for good: no timer puts them back, and a later cast strikes nothing there
        let later = st.tick(4000.0);
        // (the path's fog walls the same cone struck have their own script, MQ204ShoutTrigger, which does put its fog back: not these)
        assert!(!later.calls.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Enable") && [trigger, hazard, wall].contains(&c.target)), "nothing enables them again");
        assert!(!st.ref_enabled(wall) && !st.ref_enabled(hazard));
        let again = v.shout(1, &format!("{SKIES:08X} {word} {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 4100.0).unwrap();
        assert!(!again.struck.iter().any(|s| s.0 == trigger));
    }

    #[test]
    fn clear_skies_at_the_bridges_gale_takes_the_invisible_wall_away_for_every_game() {
        // stall-mq204-90-summit (round 334): both bots stood at the bridge's mouth against CollisionMarker 00106384
        let Some(mut st) = gale_story() else { return };
        gale_opens(&mut st, GALE_BRIDGE, [65815.0, -45569.0, 25032.0], 0, 0x3F50B);
        // the other gale is untouched
        assert!(st.ref_enabled(GALE_SUMMIT.0) && st.ref_enabled(GALE_SUMMIT.2));
    }

    #[test]
    fn clear_skies_at_the_summits_gale_takes_its_wall_away_with_the_third_word() {
        // the second and third words fly VoiceClearSkiesProjectile03 (000732C7), the script's other projectile
        let Some(mut st) = gale_story() else { return };
        gale_opens(&mut st, GALE_SUMMIT, [59125.0 + 700.0, -52015.0 + 300.0, 34900.0], 2, 0x3F50D);
        assert!(st.ref_enabled(GALE_BRIDGE.0) && st.ref_enabled(GALE_BRIDGE.2));
    }

    /// (mq-run round 390) The first gale, at High Hrothgar's courtyard arch: another base (ACTI 0009DD0E, MQ204HrothgarPushbackSCRIPT
    /// beside MQTotWHazardSCRIPT). Trigger 0009DD0F, hazard 00105375 (its linked reference), wall 00034E03 (the script's CollBox;
    /// the trigger is the WALL's enable child, the other way round from the two gales above).
    const GALE_FIRST: (u32, u32, u32) = (0x9DD0F, 0x105375, 0x34E03);

    #[test]
    fn round390_clear_skies_at_the_first_gale_takes_its_wall_away_at_once_for_every_game_and_for_good() {
        // A game run: one bot of three got past wall 00034E03. The server's gale walls were the references of one base (00105964),
        // so no server shout struck this one and each game opened it for itself.
        let Some(mut st) = gale_story() else { return };
        let (trigger, hazard, wall) = GALE_FIRST;
        let walls = walls_of(&st, true);
        let w = walls.iter().find(|w| w.form == trigger).unwrap_or_else(|| panic!("{trigger:08X} is a wall of the voice")).clone();
        assert_eq!(w.space, 0x3C);
        assert!(!walls_of(&st, false).iter().any(|w| w.form == trigger), "SK_TOTW_GALES=0: not a wall of the voice");
        assert!(st.ref_enabled(trigger) && st.ref_enabled(wall), "the wall stands");
        let at = [57782.9 + 500.0, -39139.2 + 500.0, 24870.8];
        let (yaw, pitch) = aim_at(at, [w.centre.x, w.centre.y, w.centre.z]);
        let mut v = Voice::new(walls);
        v.set_gear(1, vec![(SKIES, 3)], 1.0);
        // a hit that is no Clear Skies (no projectile of its) leaves it
        assert!(st.struck(trigger, 0x12345, 100.0).calls.is_empty() && st.ref_enabled(wall));
        let shot = v.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 200.0).unwrap();
        assert!(shot.struck.contains(&(trigger, 0x3F50B)), "{:08X?}", shot.struck);
        let mut calls = Vec::new();
        for &(t, src) in &shot.struck {
            calls.extend(st.struck(t, src, 200.0).calls);
        }
        let off = |calls: &[crate::story::Call], f: u32| calls.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Disable") && c.target == f);
        // MQ204HrothgarPushbackSCRIPT.OnHit: CollBox.Disable(), self.Disable(), with no wait before them
        assert!(off(&calls, wall) && off(&calls, trigger), "the pushback script's Disables, for every game, at the hit: {:?}", calls.iter().map(|c| (&c.native, c.target)).collect::<Vec<_>>());
        assert!(!st.ref_enabled(wall) && !st.ref_enabled(trigger), "the server's record (a joiner's): off");
        // the base's other script, MQTotWHazardSCRIPT, takes the blizzard hazard away after its 2.13 s
        calls.extend(st.tick(202.2).calls);
        assert!(off(&calls, hazard) && !st.ref_enabled(hazard), "the hazard follows by MQTotWHazardSCRIPT");
        // for good: the script deletes both, no timer, nothing enables them again
        let later = st.tick(4000.0);
        assert!(!later.calls.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Enable") && [trigger, hazard, wall].contains(&c.target)));
        assert!(!st.ref_enabled(wall) && !st.ref_enabled(trigger));
        let again = v.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 4100.0).unwrap();
        assert!(!again.struck.iter().any(|s| s.0 == trigger));
        // a joiner / a restored server: the runtime record has them off
        let rec = st.runtime_record();
        // (the record's lines, not a restore: the same cone struck the path's first fog wall, whose stage the bare record lacks a ledger for)
        for f in [trigger, wall] {
            assert!(rec.lines().any(|l| l.eq_ignore_ascii_case(&format!("benabled {f:08X} 0"))), "{f:08X} off in the record");
        }
        // the two gales further up are untouched
        assert!(st.ref_enabled(GALE_BRIDGE.2) && st.ref_enabled(GALE_SUMMIT.2));
    }

    #[test]
    fn the_gales_switched_off_hear_nothing_and_a_fog_walls_strike_is_not_a_gales() {
        let Some(mut st) = gale_story() else { return };
        // SK_TOTW_GALES=0 (walls_of's `gales` false): the voice's walls are the fog walls alone, as before round 336
        let walls = walls_of(&st, false);
        assert_eq!(walls, walls_from(&st.placed_of(&SHOUT_VOLUMES.map(|v| v.0))));
        assert!(!walls.iter().any(|w| w.form == GALE_BRIDGE.0 || w.form == GALE_SUMMIT.0));
        let at = [65815.0, -45569.0, 25032.0];
        let (yaw, pitch) = aim_at(at, [65790.0, -45784.8, 25189.6]);
        let mut v = Voice::new(walls);
        let shot = v.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 5.0).unwrap();
        // (the path's fog walls by the bridge, 00106372.. of MQ204ClearSkyFog, are struck as before; the gale is not)
        assert!(!shot.struck.iter().any(|s| s.0 == GALE_BRIDGE.0), "{:08X?}", shot.struck);
        assert!(st.tick(20.0).calls.is_empty() && st.ref_enabled(GALE_BRIDGE.2), "the wall stands");
        // switched on, the same cast strikes the gale: and from the bridge's mouth, where the bots stood, so does a cast the other way
        // (they stood at the trigger's own box)
        let mut on = Voice::new(walls_of(&st, true));
        assert!(on.shout(1, &format!("{SKIES:08X} 0 {yaw} {pitch}"), 0x3C, at, &[], &|f| st.ref_enabled(f), 5.0).unwrap().struck.contains(&(GALE_BRIDGE.0, 0x3F50B)));
        assert!(on.shout(2, &format!("{SKIES:08X} 0 {} {pitch}", yaw + 3.14159), 0x3C, at, &[], &|f| st.ref_enabled(f), 5.0).unwrap().struck.contains(&(GALE_BRIDGE.0, 0x3F50B)));
        // the script tells Clear Skies by its projectile: a hit without one (another source's) leaves the gale blowing
        assert_eq!((projectile_of(0x3F50B), projectile_of(0x3F50C), projectile_of(0x3F50D), projectile_of(0x12345)), (0x3F50E, 0x732C7, 0x732C7, 0));
        assert!(st.struck(GALE_BRIDGE.0, 0x12345, 30.0).calls.is_empty());
        assert!(st.tick(40.0).calls.is_empty() && st.ref_enabled(GALE_BRIDGE.2) && st.ref_enabled(GALE_BRIDGE.0));
    }

    #[test]
    fn a_restored_server_keeps_an_open_gale_open_and_one_stopped_inside_the_wait_is_opened_by_the_next_cast() {
        // The runtime record keeps the scripts' update registrations and the references' enabled states, not a thread inside a
        // Utility.Wait: a server stopped in the script's 2.13 s loses that strike's Disables (OPEN, docs/re/COMBAT.md); the trigger
        // is still on, so the next Clear Skies opens the gale. One stopped after them comes back with the gale open.
        let Some(mut st) = gale_story() else { return };
        let o = st.struck(GALE_BRIDGE.0, 0x3F50B, 200.0);
        assert!(o.calls.iter().all(|c| !c.native.eq_ignore_ascii_case("ObjectReference.Disable")));
        st.tick(201.0);
        let rec = st.runtime_record();
        let Some(mut back) = gale_story() else { return };
        back.restore_runtime(&rec).unwrap();
        assert!(back.ref_enabled(GALE_BRIDGE.2));
        let calls = back.tick(203.0).calls;
        assert!(calls.is_empty() && back.ref_enabled(GALE_BRIDGE.2) && back.ref_enabled(GALE_BRIDGE.0), "the waiting thread is not in the record: still shut, the trigger still listens");
        back.struck(GALE_BRIDGE.0, 0x3F50B, 210.0);
        assert!(back.tick(212.2).calls.iter().any(|c| c.native.eq_ignore_ascii_case("ObjectReference.Disable") && c.target == GALE_BRIDGE.2), "the next cast opens it");
        // after the Disables: the record has the three off, and the restored server's record (a joiner's) is off
        st.tick(203.0);
        assert!(!st.ref_enabled(GALE_BRIDGE.2));
        let rec = st.runtime_record();
        for f in [GALE_BRIDGE.0, GALE_BRIDGE.1, GALE_BRIDGE.2] {
            assert!(rec.lines().any(|l| l.eq_ignore_ascii_case(&format!("benabled {f:08X} 0"))), "{f:08X} off in the record");
        }
        let Some(mut back) = gale_story() else { return };
        back.restore_runtime(&rec).unwrap();
        assert!(!back.ref_enabled(GALE_BRIDGE.2) && !back.ref_enabled(GALE_BRIDGE.1) && !back.ref_enabled(GALE_BRIDGE.0));
    }

    #[test]
    fn mq105_unrelenting_force_on_arngeir_sets_25_through_on_magic_effect_apply() {
        // stall-mq105-30-shout: MQ105ShoutTargetScript on Alias_Arngeir: OnMagicEffectApply from the player with PushEffect
        // (VoiceUnrelentingForceEffect01 00013E08) sets 25, whose fragment sets 50 once 30 is done.
        const MQ105: u32 = 0x242BA;
        let Some(dir) = catalog() else { return };
        let mut st = crate::story::Story::load(&dir).unwrap();
        st.set_stage(MQ105, 30, 1.0);
        let arngeir = 0x886B3; // (MQ00QuestScript ArngeirRef; MQ105's alias 33 holds him)
        let mut v = Voice::new(Vec::new());
        let shot = v.shout(1, &format!("{FORCE:08X} 0 0 0"), 0x87764, [-445.0, -450.0, -833.0], &[Actor { form: arngeir, pos: [-445.0, -150.0, -833.0] }], &|_| true, 2.0).unwrap();
        assert_eq!(shot.hits.len(), 1);
        let o = st.effects_applied(arngeir, &shot.hits[0].effects, 2.0);
        let mut stages = o.stages;
        for t in 3..8 {
            stages.extend(st.tick(t as f64).stages);
        }
        assert!(stages.contains(&(MQ105, 25)), "{stages:?} now {:?}", st.stage_of(MQ105));
        // the third word on him (Effect03): not MQ105's PushEffect, nothing more
        let mut st2 = crate::story::Story::load(&dir).unwrap();
        st2.set_stage(MQ105, 30, 1.0);
        let o = st2.effects_applied(arngeir, &shouts::def(FORCE).unwrap().words[2].mgef, 2.0);
        assert!(!o.stages.contains(&(MQ105, 25)), "{:?}", o.stages);
    }

    #[test]
    fn mq204_fire_breath_from_the_gym_pre_state() {
        // stall-mq204-135-talk's server pre-state (gymfixture `stage` lines): from 135 alone his script takes the shout for the
        // earlier beat (110); with 120 done first, 140. The scene sets 120 then 135 (batch-1110-0110 set 135 only).
        const MQ204: u32 = 0x2D515;
        const FIRE: u32 = 0x3F9EA;
        const PAARTHURNAX: u32 = 0x3C57D;
        let Some(dir) = catalog() else { return };
        for pre in [&[135u16][..], &[120, 135][..]] {
            let mut st = crate::story::Story::load(&dir).unwrap();
            for (i, s) in pre.iter().enumerate() {
                st.set_stage(MQ204, *s, 1.0 + i as f64 * 0.5);
            }
            for t in 2..6 {
                st.tick(t as f64);
            }
            let mut v = Voice::new(Vec::new());
            v.set_gear(1, vec![(FIRE, 1)], 1.0);
            let him = Actor { form: PAARTHURNAX, pos: [0.0, 600.0, 0.0] };
            let shot = v.shout(2, &format!("{FIRE:08X} 0 0 0"), 0x3C, [0.0; 3], &[him], &|_| true, 6.0).unwrap();
            let mut stages = st.effects_applied(PAARTHURNAX, &shot.hits[0].effects, 6.0).stages;
            for t in 7..12 {
                stages.extend(st.tick(t as f64).stages);
            }
            let want = if pre.contains(&120) { 140 } else { 110 };
            assert!(stages.contains(&(MQ204, want)), "pre {pre:?}: {stages:?} now {:?}", st.stage_of(MQ204));
            assert_eq!(stages.contains(&(MQ204, 140)), want == 140, "pre {pre:?}: {stages:?}");
        }
    }

    #[test]
    fn mq204_fire_breath_on_paarthurnax_sets_140_through_on_magic_effect_apply() {
        // stall-mq204-135: MQ204PaarthurnaxScript on Paarthurnax's alias: OnMagicEffectApply from the player with a Fire Breath
        // effect (VoiceFireBreathEffect1 00020E16 for Yol) sets 140 once 120 is done. The server's cone reaches him; no talk does.
        const MQ204: u32 = 0x2D515;
        const FIRE: u32 = 0x3F9EA;
        const PAARTHURNAX: u32 = 0x3C57D;
        let Some(dir) = catalog() else { return };
        let mut st = crate::story::Story::load(&dir).unwrap();
        st.set_stage(MQ204, 120, 1.0);
        st.set_stage(MQ204, 135, 1.5);
        for t in 2..6 {
            st.tick(t as f64);
        }
        assert_eq!(st.stage_of(MQ204), Some(135));
        let mut v = Voice::new(Vec::new());
        v.set_gear(1, vec![(FIRE, 1)], 1.0);
        let him = Actor { form: PAARTHURNAX, pos: [0.0, 600.0, 0.0] };
        // Yol reaches 1200: he is 600 ahead; turned away, nothing
        assert!(v.shout(1, &format!("{FIRE:08X} 0 3.14159 0"), 0x3C, [0.0; 3], &[him], &|_| true, 6.0).unwrap().hits.is_empty());
        let shot = v.shout(2, &format!("{FIRE:08X} 0 0 0"), 0x3C, [0.0; 3], &[him], &|_| true, 6.0).unwrap();
        assert!(shot.ported && shot.recovery == 30.0);
        assert_eq!(shot.hits.len(), 1);
        assert_eq!((shot.hits[0].target, shot.hits[0].effects), (PAARTHURNAX, [0x20E16, 0xA44C0]));
        assert!((shot.hits[0].damage - 50.0).abs() < 1e-3, "{:?}", shot.hits[0]);
        let mut stages = st.effects_applied(PAARTHURNAX, &shot.hits[0].effects, 6.0).stages;
        for t in 7..12 {
            stages.extend(st.tick(t as f64).stages);
        }
        assert!(stages.contains(&(MQ204, 140)), "{stages:?} now {:?}", st.stage_of(MQ204));
        // the voice recovers 30 s (FireBreathShout's first word)
        assert!(v.shout(2, &format!("{FIRE:08X} 0 0 0"), 0x3C, [0.0; 3], &[him], &|_| true, 30.0).is_err());
        // Unrelenting Force on him is not Fire Breath: nothing
        let mut st2 = crate::story::Story::load(&dir).unwrap();
        st2.set_stage(MQ204, 120, 1.0);
        st2.set_stage(MQ204, 135, 1.5);
        let o = st2.effects_applied(PAARTHURNAX, &shouts::def(FORCE).unwrap().words[0].mgef, 6.0);
        assert!(!o.stages.contains(&(MQ204, 140)), "{:?}", o.stages);
    }

    /// (mq-run round 179) Leg 10's `hit []`: the driver's stance was stale (it stood off where Paarthurnax was before he landed),
    /// 4335 units from his perch (55546, -48313, 36160), above him. Fire Breath's third word (VoiceFireWaveProjectile03: range
    /// 2180) cannot reach that far in the engine either; Dragonrend and Unrelenting Force (range 10000) did. From where a player
    /// stands to greet him (600 off on his perch's level) every word of it hits him.
    #[test]
    fn fire_breath_reaches_paarthurnax_on_his_perch_only_within_its_range() {
        const FIRE: u32 = 0x3F9EA;
        const PAARTHURNAX: u32 = 0x3C57D;
        let him = Actor { form: PAARTHURNAX, pos: [55546.3, -48312.9, 36160.4] };
        let mut v = Voice::new(Vec::new());
        let far = [53581.0, -51934.0, 37513.0];
        let (yaw, pitch) = aim_at(far, him.pos);
        assert!(v.shout(1, &format!("{FIRE:08X} 2 {yaw} {pitch}"), 0x3C, far, &[him], &|_| true, 0.0).unwrap().hits.is_empty());
        let (yaw, pitch) = aim_at(far, him.pos);
        assert_eq!(v.shout(2, &format!("{FORCE:08X} 2 {yaw} {pitch}"), 0x3C, far, &[him], &|_| true, 0.0).unwrap().hits.len(), 1);
        let near = [56146.3, -48312.9, 36160.4];
        for word in 0..3u8 {
            let (yaw, pitch) = aim_at(near, him.pos);
            let shot = v.shout(10 + word as u16, &format!("{FIRE:08X} {word} {yaw} {pitch}"), 0x3C, near, &[him], &|_| true, 0.0).unwrap();
            assert_eq!(shot.hits.iter().map(|h| h.target).collect::<Vec<_>>(), [PAARTHURNAX], "word {}", word + 1);
        }
    }

    #[test]
    fn an_unported_shout_is_told_and_nothing_is_decided() {
        let mut v = Voice::new(fog());
        let s = v.shout(1, &format!("{ETHEREAL:08X} 0 0 0"), 0x3C, [0.0; 3], &[], &|_| true, 0.0).unwrap();
        assert!(!s.ported && s.struck.is_empty() && s.hits.is_empty() && s.dash.is_none());
        assert_eq!(told(1, &s), vec![("shouted", "1 00032920 0".to_string())]);
        // a flood of words (a modified client): none sooner than fShoutTime1 after the last
        assert!(v.shout(1, &format!("{ETHEREAL:08X} 0 0 0"), 0x3C, [0.0; 3], &[], &|_| true, 0.1).is_err());
        assert!(v.shout(1, &format!("{ETHEREAL:08X} 0 0 0"), 0x3C, [0.0; 3], &[], &|_| true, 0.25).is_ok());
        assert!(v.shout(1, "zz 0 0 0", 0x3C, [0.0; 3], &[], &|_| true, 0.0).is_err());
        assert!(v.shout(1, "0003CD34 3 0 0", 0x3C, [0.0; 3], &[], &|_| true, 0.0).is_err());
        assert!(v.shout(1, "0003CD34 0 NaN 0", 0x3C, [0.0; 3], &[], &|_| true, 0.0).is_err());
    }

    /// Round 155: Whirlwind Sprint (WhirlwindSprintShout 0002F7BA) is the server's: a player's word is accepted, its dash carries the
    /// shouter along the aim by the word's distance over its clip's 0.566667 s (MQ105's sprint trial: from the start box 0003FB00 at
    /// (55373, -34904) to the success box 0003FB02 at (55570, -33995) behind the gate, ~930 units, on the first word), its effect is
    /// VoiceSprintEffect1 (0002F7B9, the MQ105ShoutTargetScript's SprintEffect), the voice recovers 20 s after word 1, and the words are
    /// capped by what the player learned. With SK_WHIRLWIND_SPRINT=0 it is told only (the old rule: no dash on the server).
    #[test]
    fn whirlwind_sprint_dashes_its_shouter_across_the_sprint_trial_gate() {
        let (from, to) = ([55373.1f32, -34904.4, 23546.9], [55570.4f32, -33995.2, 23585.2]);
        let yaw = sk_sim::dmath::atan2(to[0] - from[0], to[1] - from[1]);
        let mut v = Voice::new(Vec::new());
        v.set_gear(1, vec![(SPRINT, 1)], 1.0);
        let s = v.shout(1, &format!("{SPRINT:08X} 2 {yaw} 0"), 0xD74, from, &[], &|_| true, 10.0).unwrap();
        let d = s.dash.expect("the word's dash");
        assert!(s.ported && s.level == 0, "ported, capped at the one word learned: {s:?}");
        assert_eq!((d.word.spell, d.word.mgef, d.word.magnitude), (0x0002_F7BE, 0x0002_F7B9, 10.0));
        assert!((d.secs() - 0.566_667).abs() < 1e-4);
        let half = d.at(from, d.secs() / 2.0);
        let end = d.at(from, d.secs());
        let gone = |p: [f32; 3]| ((p[0] - from[0]).powi(2) + (p[1] - from[1]).powi(2)).sqrt();
        assert!((gone(half) - d.word.distance / 2.0).abs() < 1.0 && (gone(end) - d.word.distance).abs() < 1.0, "{half:?} {end:?}");
        assert_eq!(d.at(from, 5.0), end, "it stops at the dash's end");
        // the success box (OBND half-extents 174 x 149 x 120, turned ~3.41 rad: the reach along its depth is under 175) is reached
        let miss = ((end[0] - to[0]).powi(2) + (end[1] - to[1]).powi(2)).sqrt();
        assert!(miss < 175.0, "the first word ends {miss:.0} from the success box's centre");
        assert!(end[2] == from[2], "flat");
        // the voice recovers 20 s (VoiceWhirlwindSprint1's SNAM): refused at once, accepted after
        assert!(v.shout(1, &format!("{SPRINT:08X} 0 {yaw} 0"), 0xD74, end, &[], &|_| true, 11.0).is_err());
        assert!(v.shout(1, &format!("{SPRINT:08X} 0 {yaw} 0"), 0xD74, end, &[], &|_| true, 30.1).unwrap().dash.is_some());
        // switched off: told only, no dash (the game's own body)
        std::env::set_var("SK_WHIRLWIND_SPRINT", "0");
        let off = Voice::new(Vec::new()).shout(2, &format!("{SPRINT:08X} 0 {yaw} 0"), 0xD74, from, &[], &|_| true, 0.0);
        std::env::remove_var("SK_WHIRLWIND_SPRINT");
        let off = off.unwrap();
        assert!(!off.ported && off.dash.is_none());
    }

    /// Round 99: Dragonrend is the server's (DragonrendShout 00044250 in sk-sim's DEFS); its cone (VoiceDragonRendProjectile: 4000 / 10000 /
    /// spread 9) reaches the Throat of the World's Alduin where the server has him, 7 km off and 1.7 km up, as a Hit of nothing whose effects
    /// are VoiceDragonrendEffect (MQ206AlduinScript's Dragonrend3Effect) and Prevent Flying; the server's own movers are targets at the
    /// server's pose and taken once; the voice recovers 15 s after word 3.
    #[test]
    fn dragonrend_reaches_alduin_where_the_server_has_him_and_grounds_him() {
        const REND: u32 = 0x44250;
        const ALDUIN: u32 = 0x4424B;
        let me = [56530.0, -48610.0, 36231.0];
        let him = [56540.4, -41686.7, 37961.5];
        // the server's flyer pose wins over a report of the same actor and the story's place; another space is not a target
        let moved = [(ALDUIN, 0x3C, him), (0x777, 0x99, [0.0; 3])];
        let reported = [Actor { form: ALDUIN, pos: [0.0, 0.0, 0.0] }, Actor { form: 0x555, pos: [1.0; 3] }];
        let story = [(ALDUIN, 0x3C, [9.0; 3]), (0x666, 0x3C, [2.0; 3])];
        let t = targets(0x3C, &moved, &reported, &story);
        assert_eq!(t.iter().map(|a| a.form).collect::<Vec<_>>(), vec![ALDUIN, 0x555, 0x666]);
        assert_eq!(t[0].pos, him);
        let (yaw, pitch) = aim_at(me, him);
        let mut v = Voice::new(Vec::new());
        v.set_gear(1, vec![(REND, 3)], 1.0);
        let s = v.shout(1, &format!("{REND:08X} 2 {yaw} {pitch}"), 0x3C, me, &t[..1], &|_| true, 0.0).unwrap();
        assert!(s.ported && s.level == 2 && (s.recovery - 15.0).abs() < 1e-4, "{s:?}");
        assert_eq!(s.hits.len(), 1, "{s:?}");
        assert_eq!(s.hits[0].target, ALDUIN);
        assert_eq!(s.hits[0].effects, [shouts::DRAGONREND_EFFECT, shouts::DRAGONREND_PREVENT_FLYING]);
        assert!(s.hits[0].damage == 0.0 && s.hits[0].stagger == 0.0 && !s.hits[0].dead, "{:?}", s.hits[0]);
        assert!(grounds(&s.hits[0].effects, 0.0), "Prevent Flying grounds him");
        assert!(!grounds(&s.hits[0].effects, 1.0), "MQAlduinIgnoreDragonrend 1: not grounded");
        assert!(!grounds(&shouts::def(FORCE).unwrap().words[2].mgef, 0.0), "Unrelenting Force grounds nobody");
        // aimed the other way: nobody
        let mut v2 = Voice::new(Vec::new());
        let miss = v2.shout(1, &format!("{REND:08X} 2 {} 0", yaw + 3.1), 0x3C, me, &t[..1], &|_| true, 0.0).unwrap();
        assert!(miss.hits.is_empty(), "{miss:?}");
        // recovering
        assert!(v.shout(1, &format!("{REND:08X} 2 {yaw} {pitch}"), 0x3C, me, &t[..1], &|_| true, 10.0).is_err());
        assert!(v.shout(1, &format!("{REND:08X} 2 {yaw} {pitch}"), 0x3C, me, &t[..1], &|_| true, 15.0).is_ok());
    }
}
