//! Attacker-side hits with plausibility (docs/design/coop-combat.md "Hits"). A game's player lands a blow in their own game, where
//! the engine works out the damage with their weapon, skills and perks; the game reports what the target lost (`hit`), the server
//! checks that it could have happened and tells every other game, which takes the same health off its copy of the foe. So the fight
//! has the same health in every game, and a mate's blow counts for the owner's actor (its AI answers it).
//!
//! (r887, SK_SERVER_DAMAGE, default on) The damage is the server's: main.rs `server_damage` computes it from the blow's input with the
//! engine's decompiled formula (sk-sim combat::blow) and its own seeded rolls; the `dmg` the attacker's game reports is refused (it
//! carried that game's critical and sneak rolls). With SK_SERVER_DAMAGE=0, the old rule below: the server took the game's number and
//! refused only what could not be: a blow from too far, from a
//! player whose pose is somewhere else, too many blows a second, more damage than the weapon's record allows for its kind, or at a
//! foe nobody has reported, or one that is not a foe of the party (a guard, a patron, a story NPC; a player's avatar). A blow on a
//! neutral is a crime or an assault in the game where it was struck and stays there: relayed, it would make the receiving game's
//! own player the aggressor (m9k2). How a bounty carries between games is the campaign's question, not this relay's.
//!
//! game -> server (ns shieldkin.coop)   hit "<target> <dmg> <kind> <base> <flags>"
//!     target: a form id (hex) or a NetId; dmg: health the target lost in the attacker's game; kind: m (melee) r (ranged) s (spell)
//!     u (no weapon or spell: a thrown object; a bare hand is `m`, its source the record Unarmed 000001F4); base: the weapon record's base damage (a spell: 0); flags: bit 0 power attack, 1 sneak attack, 2 bash,
//!     3 the target was a foe of the party when struck (hostile to the player, no crime faction, not a party member: FLAG_FOE);
//!     then, in any order: the blow's id `#<n>`, (r887) `src=<form>` the weapon or spell that struck (server load order), `p=<power>`
//!     a bow's draw (0.35..1)
//! server -> the others                 hit "<target> <by> <dmg> <kind>"

use std::collections::{BTreeMap, HashMap, VecDeque};

/// The most blows a player may land in a burst, and how fast the allowance refills (per second).
pub const BURST: f64 = 8.0;
pub const REFILL: f64 = 10.0;
/// The farthest a blow can come from, by kind (game units; a melee weapon reaches ~150, plus the pose's age and a lunge).
pub const MELEE_RANGE: f32 = 450.0;
pub const RANGED_RANGE: f32 = 9000.0;
pub const SPELL_RANGE: f32 = 7000.0;
/// How far the attacker's own claimed place may be from the pose the server has (not used: the server uses its own pose).
pub const MAX_DMG: f64 = 3000.0;
/// `flags` bit 3: the attacker's game saw the target as a foe of the party when it struck (see the header).
pub const FLAG_FOE: u8 = 8;
/// The bare hand's weapon record (Skyrim.esm `Unarmed`): the source the engine names for a punch, and for a body walking into another.
pub const UNARMED: u32 = 0x1F4;

/// (r1134) Whether a blow could be a body's bump: the bare hand, no power attack or bash, no foe of the party. A weapon, an arrow, a spell
/// and a thrown object (which has no source) are none. The source alone says it is the bare hand, never the kind letter: `Unarmed` is a
/// weapon record, so a game sends `m` for it (client Coop.cpp's HitSink). Asked for `u`, the rule never met a real game's bump
/// (batch-1230-0054, 01:14:57: Freya into guard 0003704B, eight guards on her).
pub fn bare_contact(h: &Hit) -> bool {
    h.src == UNARMED && h.flags & (1 | 4 | FLAG_FOE) == 0
}

/// (r1159, SK_BUMP_ANY_SOURCE) The same contact as the engine names it with a weapon SHEATHED: the hit's source is then the weapon the
/// touching hand has equipped, drawn or not (batch-1230-0531, 05:34:41: Bjorn, hands down, Iron Sword 00012EB7 equipped, walked into Aela:
/// `0001A697 13.5 m 7 0 #n src=00012EB7`, an assault). So no source tells a bump from a blow; the weapon state does (`Contacts`): the engine
/// swings nothing that is not drawn. Melee only: a shout needs no hands (its kind is `s`), an arrow may land after the bow is put away.
pub fn sheathed_contact(h: &Hit) -> bool {
    h.kind == 'm' && h.src != 0 && h.flags & (1 | 4 | FLAG_FOE) == 0
}

/// (r1134) What the server makes of a bare contact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Contact {
    /// the player had a weapon or the fists out: judged now, as any blow
    Blow,
    /// the hands were down at the player's last report, or there is none: judged at its next one (`Contacts::report`)
    Wait,
}

/// (r1134, SK_BUMP_NO_BLOW) The bare contacts of players whose hands were down. A punch needs the hands up (the engine starts an attack
/// only from a drawn weapon state; docs/re/AI.md 19: IsWeaponOut, `ws=`), so a contact between two reports of `ws=0` (sheathed) is a
/// body walking into a body: no blow. The reports come every 2 s, so the hands may have come up since the last one: the contact waits
/// for the next, and is a blow if that one has them up. One report alone never clears a player: a punch and a quick sheathe is a blow.
///
/// Abuse: the state is a game's word, but a bump is no blow at all: nothing off the NPC, no fight. A game that says "hands down" for good
/// has punches that do nothing; one that stops reporting has punches nobody judges, which do nothing either.
#[derive(Default)]
pub struct Contacts {
    hands: HashMap<u16, u8>,
    /// (r1159) the report before the last: what a contact that waited was held on
    before: HashMap<u16, u8>,
    waiting: HashMap<u16, Vec<String>>,
}

/// The most contacts of one player that wait (two seconds of leaning on somebody).
pub const CONTACTS: usize = 32;

impl Contacts {
    pub fn contact(&mut self, player: u16, payload: &str) -> Contact {
        if self.hands.get(&player).is_some_and(|&w| w != 0) {
            return Contact::Blow;
        }
        let w = self.waiting.entry(player).or_default();
        if w.len() < CONTACTS {
            w.push(payload.to_string());
        }
        Contact::Wait
    }

    /// The player's reported weapon state (`ws=`: 0 sheathed, 3 drawn): the contacts that waited, and whether they were blows.
    pub fn report(&mut self, player: u16, state: u8) -> (Vec<String>, bool) {
        if let Some(was) = self.hands.insert(player, state) {
            self.before.insert(player, was);
        }
        (self.waiting.remove(&player).unwrap_or_default(), state != 0)
    }

    /// (r1159) Whether the player's game has told its weapon state at all.
    pub fn known(&self, player: u16) -> bool {
        self.hands.contains_key(&player)
    }

    /// (r1159) The player's last two reports, for the log: `ws=0 then ws=3` (`-`: none).
    pub fn said(&self, player: u16) -> String {
        let w = |m: &HashMap<u16, u8>| m.get(&player).map_or("-".to_string(), |v| v.to_string());
        format!("ws={} then ws={}", w(&self.before), w(&self.hands))
    }

    pub fn forget(&mut self, player: u16) {
        self.hands.remove(&player);
        self.before.remove(&player);
        self.waiting.remove(&player);
    }
}

/// `ws=<weapon state>` of a game's `pstate`.
pub fn weapon_state(pstate: &str) -> Option<u8> {
    pstate.split_whitespace().find_map(|w| w.strip_prefix("ws=")).and_then(|w| w.parse().ok())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub target: u32,
    pub dmg: f64,
    pub kind: char,
    pub base: f64,
    pub flags: u8,
    /// (r887) `src=<form>`: what struck, the weapon or the spell (the TESHitEvent's source, in the server's load order); 0 not told
    pub src: u32,
    /// (r887) `p=<power>`: a bow's draw power (0.35..1); 0 not told (the server takes a full draw)
    pub power: f32,
}

pub fn parse(payload: &str) -> Option<Hit> {
    let mut t: Vec<&str> = payload.split_whitespace().collect();
    // after the five: the hit's id (`#n`, parse_id) and (r887) the input's words `src=<hex form>`, `p=<power>`, in any order; an
    // unknown word is a newer game's, skipped
    let tail = if t.len() > 5 { t.split_off(5) } else { Vec::new() };
    let (mut src, mut power) = (0u32, 0f32);
    for w in tail {
        if w.starts_with('#') {
            continue;
        }
        let (k, v) = w.split_once('=')?;
        match k {
            "src" => src = u32::from_str_radix(v, 16).ok()?,
            "p" => power = v.parse::<f32>().ok().filter(|p| p.is_finite() && (0.0..=1.0).contains(p))?,
            _ => {}
        }
    }
    let [target, dmg, kind, base, flags] = t[..] else { return None };
    let target = u32::from_str_radix(target, 16).ok().filter(|&v| v != 0)?;
    let dmg = dmg.parse::<f64>().ok().filter(|v| v.is_finite())?;
    let base = base.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    let kind = kind.chars().next().filter(|c| "mrsu".contains(*c) && kind.len() == 1)?;
    Some(Hit { target, dmg, kind, base, flags: flags.parse::<u8>().ok()?, src, power })
}

/// The most health one blow may take, by the record's base damage: a power attack doubles it, a sneak attack triples (daggers
/// more), perks, poison and enchantments add; ranged also scales with the draw. Generous on purpose: this refuses the absurd, the
/// attacker's engine did the sum.
pub fn max_damage(h: &Hit) -> f64 {
    match h.kind {
        'm' | 'r' => (h.base * 12.0 + 60.0).min(MAX_DMG),
        's' => 1500.0,
        _ => 120.0,
    }
}

pub fn range(kind: char) -> f32 {
    match kind {
        'm' | 'u' => MELEE_RANGE,
        'r' => RANGED_RANGE,
        _ => SPELL_RANGE,
    }
}

fn too_fast(from: u16) -> String {
    format!("#{from} is landing blows faster than {REFILL} a second")
}

/// Why a blow does not reach: both places known, in one space, farther apart than its kind goes.
fn out_of_reach(from: u16, attacker: Option<(u32, [f32; 3])>, target: Option<(u32, [f32; 3])>, h: &Hit) -> Option<String> {
    let ((sa, pa), (st, pt)) = attacker.zip(target)?;
    let d = ((pa[0] - pt[0]).powi(2) + (pa[1] - pt[1]).powi(2)).sqrt();
    (sa == st && d > range(h.kind)).then(|| format!("#{from} hit {:08X} from {d:.0} units (a {} blow reaches {:.0})", h.target, h.kind, range(h.kind)))
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Relay(Hit),
    Refuse(String),
}

#[derive(Default)]
pub struct Hits {
    buckets: BTreeMap<u16, (f64, f64)>, // player -> (allowance, when)
    pub accepted: u64,
    pub refused: u64,
    pub refused_by: BTreeMap<&'static str, u64>,
}

impl Hits {
    /// `from`: the attacker's session id and the pose the server has (space, position); `target`: where the server last had the foe
    /// (space, position), None if no game reported it; `known`: the foe is one the server knows at all.
    pub fn check(&mut self, now: f64, from: u16, attacker: Option<(u32, [f32; 3])>, target: Option<(u32, [f32; 3])>, known: bool, h: Hit) -> Verdict {
        self.judge(now, from, attacker, target, known, h, false)
    }

    /// (r939, npchealth.rs) The same bounds (rate, damage, known, range) for a blow on an NPC that is no foe of the party: it is relayed to
    /// nobody, it comes off the server's own health for that NPC.
    pub fn check_neutral(&mut self, now: f64, from: u16, attacker: Option<(u32, [f32; 3])>, target: Option<(u32, [f32; 3])>, known: bool, h: Hit) -> Verdict {
        self.judge(now, from, attacker, target, known, h, true)
    }

    /// (r1134, SK_REFUSED_NO_CRIME) Why `judge` would refuse this blow as one that struck nobody: landed too fast, or out of reach. Counts
    /// and spends nothing (`judge` does, after it).
    pub fn refused_before(&self, now: f64, from: u16, attacker: Option<(u32, [f32; 3])>, target: Option<(u32, [f32; 3])>, h: &Hit) -> Option<String> {
        let left = self.buckets.get(&from).map_or(BURST, |b| (b.0 + (now - b.1).max(0.0) * REFILL).min(BURST));
        if left < 1.0 {
            return Some(too_fast(from));
        }
        out_of_reach(from, attacker, target, h)
    }

    #[allow(clippy::too_many_arguments)]
    fn judge(&mut self, now: f64, from: u16, attacker: Option<(u32, [f32; 3])>, target: Option<(u32, [f32; 3])>, known: bool, h: Hit, neutral: bool) -> Verdict {
        let why = |s: &mut Hits, key: &'static str, text: String| {
            s.refused += 1;
            *s.refused_by.entry(key).or_default() += 1;
            Verdict::Refuse(text)
        };
        let b = self.buckets.entry(from).or_insert((BURST, now));
        b.0 = (b.0 + (now - b.1).max(0.0) * REFILL).min(BURST);
        b.1 = now;
        if b.0 < 1.0 {
            return why(self, "rate", too_fast(from));
        }
        if !(h.dmg > 0.0) || h.dmg > max_damage(&h) {
            return why(self, "damage", format!("#{from}: {:.0} damage from a {} weapon of base {:.0} (at most {:.0})", h.dmg, h.kind, h.base, max_damage(&h)));
        }
        if !neutral && h.flags & FLAG_FOE == 0 {
            return why(self, "neutral", format!("#{from} hit {:08X}, which was not a foe of the party (a guard, a citizen, a story NPC or a player's avatar)", h.target));
        }
        if !known {
            return why(self, "target", format!("#{from} hit {:08X}, which no game has reported", h.target));
        }
        if let Some(text) = out_of_reach(from, attacker, target, &h) {
            return why(self, "range", text);
        }
        self.buckets.get_mut(&from).unwrap().0 -= 1.0;
        if !neutral {
            self.accepted += 1; // (the relayed blows; a neutral's is told to nobody: npchealth.rs counts it)
        }
        Verdict::Relay(h)
    }
}

// ---- lag compensation (docs/design/delivery.md "Rollback, scoped honestly" (b); server --hit-rewind) ----------------------------------
// A blow is measured where the attacker and the foe were when the attacker struck, as the attacker saw it: its own pose at its tick, the
// foe as its game rendered it (NPC_VIEW_DELAY behind). Favouring the attacker, within a cap: never further back than REWIND_CAP.

/// The furthest back a blow is measured (seconds); a stamp older than that is measured at now - REWIND_CAP.
pub const REWIND_CAP: f64 = 0.25;
/// How far behind a game renders the NPCs it doesn't simulate (Npcs.cpp kNpcDelay).
pub const NPC_VIEW_DELAY: f64 = 0.15;
/// How much of each trail is kept (seconds).
pub const HISTORY: f64 = 1.0;

/// When to measure a blow stamped `tick` (server ticks at 45 Hz; 0: unstamped, measured now) at server time `now`: (attacker, target).
pub fn rewind_times(tick: u32, now: f64) -> (f64, f64) {
    if tick == 0 {
        return (now, now);
    }
    let t = tick as f64 / 45.0;
    let floor = now - REWIND_CAP;
    (t.clamp(floor, now), (t - NPC_VIEW_DELAY).clamp(floor, now))
}

/// One thing's recent positions (server time, space, position), oldest first.
#[derive(Default)]
pub struct Trail {
    pts: VecDeque<(f64, u32, [f32; 3])>,
}

impl Trail {
    pub fn push(&mut self, t: f64, space: u32, pos: [f32; 3]) {
        self.pts.push_back((t, space, pos));
        while self.pts.front().is_some_and(|p| t - p.0 > HISTORY) {
            self.pts.pop_front();
        }
    }

    /// Where it was at `t`: interpolated between the samples around it (in one space), the oldest before them, the newest after.
    pub fn at(&self, t: f64) -> Option<(u32, [f32; 3])> {
        let first = self.pts.front()?;
        if t <= first.0 {
            return Some((first.1, first.2));
        }
        for w in self.pts.iter().zip(self.pts.iter().skip(1)) {
            let (a, b) = w;
            if t <= b.0 {
                if a.1 != b.1 || b.0 <= a.0 {
                    return Some((b.1, b.2));
                }
                let f = ((t - a.0) / (b.0 - a.0)) as f32;
                return Some((a.1, [a.2[0] + (b.2[0] - a.2[0]) * f, a.2[1] + (b.2[1] - a.2[1]) * f, a.2[2] + (b.2[2] - a.2[2]) * f]));
            }
        }
        self.pts.back().map(|p| (p.1, p.2))
    }
}

/// Every player's and every reported NPC's trail.
#[derive(Default)]
pub struct History {
    pub players: HashMap<u16, Trail>,
    pub npcs: HashMap<u32, Trail>,
}

impl History {
    pub fn player(&mut self, id: u16, t: f64, space: u32, pos: [f32; 3]) {
        self.players.entry(id).or_default().push(t, space, pos);
    }
    pub fn npc(&mut self, form: u32, t: f64, space: u32, pos: [f32; 3]) {
        self.npcs.entry(form).or_default().push(t, space, pos);
    }
    /// The attacker's and the target's places for a blow stamped `tick` (None where there is no trail).
    pub fn rewound(&self, attacker: u16, target: u32, tick: u32, now: f64) -> (Option<(u32, [f32; 3])>, Option<(u32, [f32; 3])>) {
        let (ta, tt) = rewind_times(tick, now);
        (self.players.get(&attacker).and_then(|tr| tr.at(ta)), self.npcs.get(&target).and_then(|tr| tr.at(tt)))
    }
    pub fn forget_player(&mut self, id: u16) {
        self.players.remove(&id);
    }
}

pub fn relay_payload(by: u16, h: &Hit) -> String {
    format!("{:08X} {by} {:.1} {}", h.target, h.dmg, h.kind)
}

/// (state pipeline, docs/design/state-pipeline.md: hits are events with ids) A blow's id: the trailing `#<n>` token a game numbers its
/// hits with (StatePipeHits); none for an older game.
pub fn parse_id(payload: &str) -> Option<u32> {
    payload.split_whitespace().skip(5).find_map(|w| w.strip_prefix('#'))?.parse().ok()
}

/// The relay with the blow's id as `<by>:<id>` (5 tokens), so every receiver applies it once.
pub fn relay_payload_id(by: u16, h: &Hit, id: Option<u32>) -> String {
    match id {
        Some(i) => format!("{} {by}:{i}", relay_payload(by, h)),
        None => relay_payload(by, h),
    }
}

/// Blows already relayed, by (sender, id): a repeat (a resend after a resume, a duplicate) is relayed once. Bounded.
#[derive(Default)]
pub struct HitIds {
    set: std::collections::HashSet<(u16, u32)>,
    order: std::collections::VecDeque<(u16, u32)>,
    pub repeats: u64,
}

impl HitIds {
    pub const CAP: usize = 8192;
    pub fn first(&mut self, from: u16, id: u32) -> bool {
        if !self.set.insert((from, id)) {
            self.repeats += 1;
            return false;
        }
        self.order.push_back((from, id));
        while self.order.len() > Self::CAP {
            if let Some(k) = self.order.pop_front() {
                self.set.remove(&k);
            }
        }
        true
    }
}

/// (state pipeline, StatePipeCombat) An NPC's blow on a player, told by the game that runs the NPC's AI (its owner): `npchit "<npc> <victim
/// player id> <dmg> <kind m|r|s|u> <base> #<id>"`. Damage is applied once, in the victim's own game; every other game plays the reaction.
#[derive(Debug, Clone, PartialEq)]
pub struct NpcHit {
    pub npc: u32,
    pub victim: u16,
    pub dmg: f64,
    pub kind: char,
    pub base: f64,
    pub id: u32,
}

pub fn parse_npc_hit(payload: &str) -> Option<NpcHit> {
    let t: Vec<&str> = payload.split_whitespace().collect();
    let [npc, victim, dmg, kind, base, id] = t[..] else { return None };
    Some(NpcHit {
        npc: u32::from_str_radix(npc, 16).ok().filter(|&v| v != 0)?,
        victim: victim.parse().ok().filter(|&v| v != 0)?,
        dmg: dmg.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?,
        kind: kind.chars().next().filter(|c| "mrsu".contains(*c) && kind.len() == 1)?,
        base: base.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?,
        id: id.strip_prefix('#')?.parse().ok()?,
    })
}

/// Whether an NPC's blow is plausible: told by the NPC's owner, the victim within the weapon's reach of where the owner last had the
/// NPC (same space), damage under the record's ceiling. `owner`: the NPC's current owner; positions: (space, pos).
pub fn check_npc_hit(from: u16, owner: Option<u16>, npc_at: Option<(u32, [f32; 3])>, victim_at: Option<(u32, [f32; 3])>, h: &NpcHit) -> Result<(), String> {
    if owner != Some(from) {
        return Err(format!("#{from} is not the owner of {:08X} ({owner:?}): only the game that runs its AI tells its blows", h.npc));
    }
    let as_hit = Hit { target: h.npc, dmg: h.dmg, kind: h.kind, base: h.base, flags: FLAG_FOE, src: 0, power: 0.0 };
    if h.dmg > max_damage(&as_hit) {
        return Err(format!("{:.0} damage from {:08X} is more than its weapon can do", h.dmg, h.npc));
    }
    if let (Some(a), Some(v)) = (npc_at, victim_at) {
        let range = match h.kind {
            'm' | 'u' => MELEE_RANGE,
            'r' => RANGED_RANGE,
            _ => SPELL_RANGE,
        };
        let d = ((a.1[0] - v.1[0]).powi(2) + (a.1[1] - v.1[1]).powi(2)).sqrt();
        if a.0 != 0 && v.0 != 0 && (a.0 != v.0 || d > range * 1.5) {
            return Err(format!("{:08X} is {:.0} units from #{} (reach {range:.0})", h.npc, d, h.victim));
        }
    }
    Ok(())
}

pub fn npc_hit_relay(by: u16, h: &NpcHit) -> String {
    format!("{:08X} {} {:.1} {} {by}:{}", h.npc, h.victim, h.dmg, h.kind, h.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(dmg: f64, kind: char, base: f64) -> Hit {
        Hit { target: 0x000A1B2C, dmg, kind, base, flags: FLAG_FOE, src: 0, power: 0.0 }
    }

    const SPACE: u32 = 0x3C;

    #[test]
    fn rewind_measures_where_they_were_when_the_attacker_struck_within_the_cap() {
        // unstamped: now; stamped: the attacker's tick, the foe as the attacker's game rendered it (150 ms behind); never past the cap
        assert_eq!(rewind_times(0, 10.0), (10.0, 10.0));
        let (a, t) = rewind_times((9.9 * 45.0) as u32, 10.0);
        assert!((a - 9.9).abs() < 0.03 && (t - 9.75).abs() < 0.03, "{a} {t}");
        assert_eq!(rewind_times(45, 10.0), (9.75, 9.75)); // a stamp 9 s old: clamped to the cap
        assert_eq!(rewind_times((11.0 * 45.0) as u32, 10.0).0, 10.0); // from the future: now
        // a trail interpolates, holds its ends, and forgets what is older than HISTORY
        let mut tr = Trail::default();
        tr.push(9.0, SPACE, [0.0, 0.0, 0.0]);
        tr.push(9.5, SPACE, [100.0, 0.0, 0.0]);
        tr.push(10.0, SPACE, [200.0, 0.0, 0.0]);
        assert_eq!(tr.at(9.75).unwrap().1[0], 150.0);
        assert_eq!(tr.at(8.0).unwrap().1[0], 0.0);
        assert_eq!(tr.at(11.0).unwrap().1[0], 200.0);
        tr.push(10.6, SPACE, [260.0, 0.0, 0.0]);
        assert_eq!(tr.at(8.0).unwrap().1[0], 200.0); // 9.0 and 9.5 went (older than 1 s)
    }

    #[test]
    fn a_blow_on_a_running_foe_is_accepted_at_the_attackers_tick_and_refused_at_now() {
        // a foe (a sprinting wolf) running away at 1000 units/s; the attacker swung at 10.0 when it was 300 away; the blow reached the server
        // at 10.2, when the foe's latest report is 500 away (beyond MELEE_RANGE); the attacker saw it 150 ms behind, at 9.85: 150 away
        let mut hist = History::default();
        for k in 0..=12 {
            let t = 9.0 + k as f64 * 0.1;
            hist.player(1, t, SPACE, [0.0, 0.0, 0.0]);
            hist.npc(0x000A1B2C, t, SPACE, [300.0 + (t as f32 - 10.0) * 1000.0, 0.0, 0.0]);
        }
        let now = 10.2;
        let tick = (10.0 * 45.0) as u32;
        let (pa, pt) = hist.rewound(1, 0x000A1B2C, tick, now);
        let mut h = Hits::default();
        assert!(matches!(h.check(now, 1, pa, pt, true, hit(20.0, 'm', 10.0)), Verdict::Relay(_)), "rewound: {pt:?}");
        let latest = hist.npcs[&0x000A1B2C].at(now);
        let mut h2 = Hits::default();
        assert!(matches!(h2.check(now, 1, pa, latest, true, hit(20.0, 'm', 10.0)), Verdict::Refuse(_)), "now: {latest:?}");
        // a forged old stamp buys at most the cap: measured at 9.95 (the foe 250 away), not at 9.0 (-700)
        let (_, old) = hist.rewound(1, 0x000A1B2C, 45 * 9, now);
        assert!((old.unwrap().1[0] - 250.0).abs() < 1.0, "{old:?}");
    }

    #[test]
    fn the_line_parses_and_junk_does_not() {
        assert_eq!(parse("000A1B2C 14.5 m 7 1"), Some(Hit { target: 0x000A1B2C, dmg: 14.5, kind: 'm', base: 7.0, flags: 1, src: 0, power: 0.0 }));
        // (r887) the input's words: what struck and a bow's draw, with or without the id
        assert_eq!(parse("000A1B2C 14.5 r 7 9 src=00013985 p=0.6 #12").map(|h| (h.src, h.power, h.flags)), Some((0x13985, 0.6, 9)));
        assert_eq!(parse("000A1B2C 14.5 m 7 1 src=00012EB7").map(|h| h.src), Some(0x12EB7));
        assert_eq!(parse("000A1B2C 14.5 r 7 1 p=7"), None, "a draw outside 0..1");
        assert_eq!(parse("000A1B2C 14.5 m 7 1 zz=1").map(|h| h.src), Some(0), "a newer game's word is skipped");
        assert_eq!(parse("000A1B2C 14.5 m 7 1 #42"), parse("000A1B2C 14.5 m 7 1"), "an id does not change the blow");
        assert_eq!(parse_id("000A1B2C 14.5 m 7 1 #42"), Some(42));
        assert_eq!(parse_id("000A1B2C 14.5 m 7 1"), None);
        assert!(parse("000A1B2C 14.5 m 7 1 42").is_none(), "a sixth token must be an id");
        let h = parse("000A1B2C 14.5 m 7 1").unwrap();
        assert_eq!(relay_payload_id(2, &h, Some(42)), "000A1B2C 2 14.5 m 2:42");
        let mut ids = HitIds::default();
        assert!(ids.first(2, 42) && !ids.first(2, 42) && ids.first(3, 42), "once per (sender, id)");
        assert_eq!(ids.repeats, 1);
        // NPC blows: only from the NPC's owner, within reach, under the ceiling
        let n = parse_npc_hit("00013486 2 12.5 m 7 #9").unwrap();
        assert_eq!((n.npc, n.victim, n.id), (0x13486, 2, 9));
        let near = Some((0x3C, [0.0, 0.0, 0.0]));
        let close = Some((0x3C, [200.0, 0.0, 0.0]));
        assert!(check_npc_hit(1, Some(1), near, close, &n).is_ok());
        assert!(check_npc_hit(3, Some(1), near, close, &n).is_err(), "not the owner");
        assert!(check_npc_hit(1, Some(1), near, Some((0x3C, [5000.0, 0.0, 0.0])), &n).is_err(), "out of reach");
        assert!(check_npc_hit(1, Some(1), near, close, &NpcHit { dmg: 5000.0, ..n.clone() }).is_err(), "too much");
        assert_eq!(npc_hit_relay(1, &n), "00013486 2 12.5 m 1:9");
        assert!(parse_npc_hit("00013486 2 12.5 m 7").is_none(), "an NPC blow always has an id");
        assert_eq!(parse("FE010003 30 s 0 0").map(|h| h.kind), Some('s'));
        for bad in ["", "000A1B2C 14.5 m 7", "0 14.5 m 7 0", "000A1B2C nan m 7 0", "000A1B2C 1 x 7 0", "000A1B2C 1 mm 7 0", "000A1B2C 1 m -7 0", "000A1B2C 1 m 7 300", "zz 1 m 7 0"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_plausible_blow_is_relayed_and_an_absurd_one_is_not() {
        let mut s = Hits::default();
        let near = Some((SPACE, [100.0, 0.0, 0.0]));
        let me = Some((SPACE, [0.0, 0.0, 0.0]));
        // an iron sword (base 7): a plain blow, a power attack, a sneak attack with perks are all under 12 x 7 + 60 = 144
        for (i, d) in [7.0, 14.0, 21.0, 63.0, 140.0].into_iter().enumerate() {
            assert!(matches!(s.check(i as f64 * 0.5, 1, me, near, true, hit(d, 'm', 7.0)), Verdict::Relay(_)), "{d}");
        }
        assert!(matches!(s.check(10.0, 1, me, near, true, hit(150.0, 'm', 7.0)), Verdict::Refuse(_)));
        assert!(matches!(s.check(10.0, 1, me, near, true, hit(0.0, 'm', 7.0)), Verdict::Refuse(_)), "no damage is no blow");
        assert!(matches!(s.check(10.0, 1, me, near, true, hit(-5.0, 'm', 7.0)), Verdict::Refuse(_)));
        assert!(matches!(s.check(10.0, 1, me, near, true, hit(f64::INFINITY, 's', 0.0)), Verdict::Refuse(_)));
        // a spell has no record damage but is bounded; unarmed small
        assert!(matches!(s.check(11.0, 1, me, near, true, hit(400.0, 's', 0.0)), Verdict::Relay(_)));
        assert!(matches!(s.check(12.0, 1, me, near, true, hit(5000.0, 's', 0.0)), Verdict::Refuse(_)));
        assert!(matches!(s.check(13.0, 1, me, near, true, hit(30.0, 'u', 0.0)), Verdict::Relay(_)));
        assert!(matches!(s.check(14.0, 1, me, near, true, hit(300.0, 'u', 0.0)), Verdict::Refuse(_)));
        assert_eq!(s.refused_by["damage"], 6);
    }

    #[test]
    fn reach_is_checked_against_the_pose_the_server_has() {
        let mut s = Hits::default();
        let me = Some((SPACE, [0.0, 0.0, 0.0]));
        let far = Some((SPACE, [2000.0, 0.0, 0.0]));
        assert!(matches!(s.check(0.0, 1, me, far, true, hit(7.0, 'm', 7.0)), Verdict::Refuse(m) if m.contains("reaches 450")));
        assert!(matches!(s.check(1.0, 1, me, far, true, hit(20.0, 'r', 12.0)), Verdict::Relay(_)), "an arrow reaches 2000");
        assert!(matches!(s.check(2.0, 1, me, Some((SPACE, [20000.0, 0.0, 0.0])), true, hit(20.0, 'r', 12.0)), Verdict::Refuse(_)));
        // different spaces (an interior and the world share coordinates): no distance to judge, the other checks stand
        assert!(matches!(s.check(3.0, 1, me, Some((0x7777, [2000.0, 0.0, 0.0])), true, hit(7.0, 'm', 7.0)), Verdict::Relay(_)));
        // a foe nobody reported
        assert!(matches!(s.check(4.0, 1, me, None, false, hit(7.0, 'm', 7.0)), Verdict::Refuse(m) if m.contains("no game has reported")));
        // known but its place isn't (just reported ownership): judged on damage and rate alone
        assert!(matches!(s.check(5.0, 1, me, None, true, hit(7.0, 'm', 7.0)), Verdict::Relay(_)));
    }

    #[test]
    fn a_blow_on_a_neutral_or_an_avatar_is_refused_and_never_relayed() {
        let mut s = Hits::default();
        let me = Some((SPACE, [0.0, 0.0, 0.0]));
        let near = Some((SPACE, [100.0, 0.0, 0.0]));
        // a guard, an inn patron, another player's avatar: the attacker's game does not set the foe flag (power attack alone is not it)
        for (i, flags) in [0u8, 1, 2, 4, 7].into_iter().enumerate() {
            let h = Hit { flags, ..hit(7.0, 'm', 7.0) };
            assert!(matches!(s.check(i as f64, 1, me, near, true, h), Verdict::Refuse(m) if m.contains("not a foe")), "{flags}");
        }
        assert_eq!(s.refused_by["neutral"], 5);
        assert_eq!(s.accepted, 0);
        // a foe (the flag plus the power attack bit) goes through; the refusals took no allowance
        assert!(matches!(s.check(10.0, 1, me, near, true, Hit { flags: FLAG_FOE | 1, ..hit(14.0, 'm', 7.0) }), Verdict::Relay(_)));
        // the check is not a substitute for the others: a foe far away or unknown is still refused for those reasons
        assert!(matches!(s.check(11.0, 1, me, None, false, hit(7.0, 'm', 7.0)), Verdict::Refuse(m) if m.contains("no game has reported")));
    }

    #[test]
    fn blows_are_rate_limited_per_player_and_the_allowance_refills() {
        let mut s = Hits::default();
        let me = Some((SPACE, [0.0, 0.0, 0.0]));
        let near = Some((SPACE, [100.0, 0.0, 0.0]));
        let mut ok = 0;
        for _ in 0..30 {
            if matches!(s.check(0.0, 1, me, near, true, hit(7.0, 'm', 7.0)), Verdict::Relay(_)) {
                ok += 1;
            }
        }
        assert_eq!(ok, 8, "a burst of 8");
        // another player has their own allowance
        assert!(matches!(s.check(0.0, 2, me, near, true, hit(7.0, 'm', 7.0)), Verdict::Relay(_)));
        // 0.5 s later five more
        let mut ok = 0;
        for _ in 0..10 {
            if matches!(s.check(0.5, 1, me, near, true, hit(7.0, 'm', 7.0)), Verdict::Relay(_)) {
                ok += 1;
            }
        }
        assert_eq!(ok, 5);
        // a steady 5 a second is never refused
        let mut t = 100.0;
        for _ in 0..200 {
            t += 0.2;
            assert!(matches!(s.check(t, 3, me, near, true, hit(7.0, 'm', 7.0)), Verdict::Relay(_)));
        }
    }

    /// (r1159) batch-1230-0531, 05:34:41.395: Bjorn, Iron Sword sheathed, into Aela. The weapon state decides, whatever the source.
    #[test]
    fn a_sheathed_weapon_named_as_the_source_is_a_contact() {
        const LINE: &str = "0001A697 13.5 m 7 0 #7 src=00012EB7";
        let h = parse(LINE).unwrap();
        assert!(sheathed_contact(&h) && !bare_contact(&h));
        assert!(sheathed_contact(&parse("0003704B 15.8 m 0 0 #7 src=000001F4").unwrap()));
        for (line, why) in [
            ("0001A697 13.5 m 7 8 #7 src=00012EB7", "a foe of the party: its fight"),
            ("0001A697 13.5 m 7 1 #7 src=00012EB7", "a power attack"),
            ("0001A697 13.5 m 7 4 #7 src=00012EB7", "a bash"),
            ("0001A697 13.5 r 7 0 #7 src=00013985", "a bow"),
            ("0001A697 13.5 s 0 0 #7 src=00013F39", "a shout, which needs no hands"),
            ("0001A697 13.5 u 0 0 #7", "a thrown object"),
        ] {
            assert!(!sheathed_contact(&parse(line).unwrap()), "{why}");
        }
        let mut c = Contacts::default();
        assert!(!c.known(3));
        assert_eq!(c.said(3), "ws=- then ws=-");
        c.report(3, 0);
        assert_eq!(c.contact(3, LINE), Contact::Wait);
        assert_eq!(c.report(3, 3), (vec![LINE.to_string()], true));
        assert_eq!((c.known(3), c.said(3)), (true, "ws=0 then ws=3".to_string()));
        assert_eq!(c.contact(3, LINE), Contact::Blow);
        c.forget(3);
        assert_eq!((c.known(3), c.said(3)), (false, "ws=- then ws=-".to_string()));
    }

    /// (r1134) batch-1229-2113, 21:40:41: Freya, sword sheathed, into Whiterun's guard 0003706E; the same word from raised fists is a punch.
    #[test]
    fn a_bare_contact_with_the_hands_down_is_no_blow_and_a_punch_is_one() {
        // (the line as client Coop.cpp writes it: the kind of a weapon record, `Unarmed`'s damage 0, no flags, the id, the source)
        const LINE: &str = "0003704B 15.8 m 0 0 #7 src=000001F4";
        assert!(bare_contact(&parse(LINE).unwrap()));
        for (line, why) in [
            ("0003704B 15.8 m 0 8 #7 src=000001F4", "a foe of the party: its fight"),
            ("0003704B 15.8 m 0 1 #7 src=000001F4", "a power attack"),
            ("0003704B 15.8 m 0 4 #7 src=000001F4", "a bash"),
            ("0003706E 15.8 u 0 0 #7", "a thrown object: no source"),
            ("0003706E 15.8 m 7 0 #7 src=00012EB7", "a sword"),
            ("0003706E 15.8 r 7 0 #7 src=00013985", "a bow"),
            ("0003706E 15.8 s 0 0 #7 src=00012FCD", "a spell"),
        ] {
            assert!(!bare_contact(&parse(line).unwrap()), "{why}");
        }
        assert_eq!(weapon_state("0 0 15.00 0.00 10 00013746 0 ar=0 ws=3 ek=-"), Some(3));
        assert_eq!(weapon_state("0 0 15.00 0.00 10 00013746 0"), None);
        let mut c = Contacts::default();
        // hands down before and after: a bump
        c.report(2, 0);
        assert_eq!(c.contact(2, LINE), Contact::Wait);
        assert_eq!(c.report(2, 0), (vec![LINE.to_string()], false));
        // the hands came up since the last report: a blow, judged then, once
        assert_eq!(c.contact(2, LINE), Contact::Wait);
        assert_eq!(c.report(2, 3), (vec![LINE.to_string()], true));
        assert_eq!(c.report(2, 3), (vec![], true));
        // the hands up: judged at once; a sheathe after it changes nothing
        assert_eq!(c.contact(2, LINE), Contact::Blow);
        // nothing reported yet: it waits; a player who never reports is never judged, and never harms
        assert_eq!(c.contact(3, LINE), Contact::Wait);
        for _ in 0..100 {
            c.contact(3, LINE);
        }
        assert_eq!(c.report(3, 0).0.len(), CONTACTS);
        // a player who left takes theirs along
        c.contact(3, LINE);
        c.forget(3);
        assert_eq!(c.report(3, 3).0.len(), 0);
    }

    /// (r1134) batch-1230-0054, 01:14:57: what `judge` refuses for reach or rate is known before the crime is judged, and asking spends nothing.
    #[test]
    fn a_refused_blow_is_known_before_it_is_judged() {
        let h = parse("0003704B 15.8 m 0 0 #7 src=000001F4").unwrap();
        let (freya, guard, near) = (Some((0x1A26F, [26500.0, 0.0, -1753.0])), Some((0x1A26F, [26833.0, 351.0, -1753.0])), Some((0x1A26F, [26530.0, 30.0, -1753.0])));
        let mut s = Hits::default();
        let far = s.refused_before(0.0, 3, freya, guard, &h).unwrap();
        assert!(far.contains("from 484 units"), "{far}");
        assert!(matches!(s.check_neutral(0.0, 3, freya, guard, true, h.clone()), Verdict::Refuse(w) if w == far));
        for _ in 0..50 {
            assert_eq!(s.refused_before(0.0, 3, freya, near, &h), None);
        }
        assert_eq!(s.refused_before(0.0, 3, freya, None, &h), None, "a place nobody knows refuses nothing");
        for _ in 0..8 {
            assert!(matches!(s.check_neutral(0.0, 3, freya, near, true, h.clone()), Verdict::Relay(_)));
        }
        assert!(s.refused_before(0.0, 3, freya, near, &h).unwrap().contains("faster"));
        assert_eq!(s.refused_before(1.0, 3, freya, near, &h), None, "the allowance refills");
    }

    #[test]
    fn the_relayed_line_names_the_attacker() {
        assert_eq!(relay_payload(2, &hit(14.25, 'm', 7.0)), "000A1B2C 2 14.2 m");
    }
}
