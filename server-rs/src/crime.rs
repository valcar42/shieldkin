//! (mq-run round 257) The server judges a player's blow on an NPC by the engine's assault rule, keeps the thief's bounty, and answers
//! the crime with a server fight of the crime faction's guards on the thief alone (docs/design/npc-authority.md "The server's place for
//! an NPC; who still runs NPC AI in a game", steps 1 and 2).
//!
//! - **The assault** (docs/re/AI.md 19.4, 19.5; sk-sim `ai::assault::{on_hit, assault_alarm}`): a blow on an NPC that is not already
//!   fighting the striker is a new offence; a friend or ally of the player tolerates iFriendHit / iAllyHit hits within fFriendHitTimer;
//!   past that, or from anyone else, the assault alarm: a crime when the victim has a crime faction that does not ignore assault
//!   (FACT flag 0x100) and would not have attacked the player anyway. The bounty is that faction's assault gold: the CRVA assault value,
//!   or iCrimeGoldAttack when the faction's flag 0x1000 says "use defaults" (TESFaction's init 0x1403646A0 copies the setting into
//!   +0x94), added to the violent gold, and the faction turns player-enemy (19.5: TESFaction::sub_140355500).
//! - **The bounty is the server's**: a `bounty` fact in the thief's own character scope (statepipe `set_char_authority`), ledgered,
//!   replayed to that character's game only. A game's own `bounty` report is evidence (`evidence`): its violent gold and player-enemy
//!   flag are compared and a divergence is logged, never applied; its non-violent gold (theft, still the game's) is taken; a full clear
//!   (a fine paid, jail: step 4's) is taken unless a crime fight on that thief is under way.
//! - **Who answers** (`responders`; 19.5 / 19.6): every guard of the crime faction within iCrimeAlarmRecDistance of the thief in its
//!   space, not in a fight already, alive: the area broadcast (0x14067D8B0) sends the first guard, and the faction's player-enemy state
//!   (0x140365780 -> 0x140705760) starts combat for every guard of that faction that sees the player. A guard is an actor in the Guard
//!   Faction default object (DOBJ GFAC, Skyrim.esm 00086EEE) with a crime faction: the actor's +0xE0 bit 30, set by 0x14060F3B0
//!   (AI.md 19.10). At most `MAX_RESPONDERS` per crime (a server bound, not the engine's). Not taken: a story-held puppet
//!   (storyactors.rs), an NPC the region's sim drives (its own AI; OPEN), another space (the linking door's 2000: OPEN, no door data here).
//!
//! Switches: `SK_CRIME_JUDGE` (the assault and the bounty) and `SK_CRIME_RESPONSE` (the guards' server fight; needs the judge).
use std::collections::{BTreeMap, VecDeque};

use sk_sim::ai::assault::{self, AlarmIn, AlarmOut, Catalog, FriendHits, HitIn, Reaction, Settings};

/// server-rs/data/crime.txt (tools/re/crime_export.py): the guard faction and every crime faction's flags and gold.
pub const DATA: &str = include_str!("../data/crime.txt");
/// The player's NPC record: the reactions are asked toward its factions.
pub const PLAYER_NPC: u32 = 0x7;
/// iCrimeGoldAttack's exe default (0x141E9F860 = 40; the plugins do not set it).
pub const GOLD_ATTACK_DEFAULT: u32 = 40;
/// A server bound on one crime's responders (the engine has none for the attack path; iNumberGuardsCrimeResponse 4 caps the alarm
/// package's arrests, step 4).
pub const MAX_RESPONDERS: usize = 8;
/// How long a judged blow's id is remembered (a resend after a reconnect comes well inside it).
pub const SEEN_KEEP: f64 = 120.0;
/// The bound on the remembered blows (Realm numbers: 500 players' blows in two minutes stay well under it).
pub const SEEN_MAX: usize = 65_536;
/// FACT flags (TESFaction DATA): tracks crime, ignores assault, crime gold uses the defaults.
pub const FACT_TRACK_CRIME: u32 = 0x40;
pub const FACT_IGNORE_ASSAULT: u32 = 0x100;
pub const FACT_GOLD_DEFAULTS: u32 = 0x1000;
/// (r894) FACT flags: ignores trespass (0x400), pickpocket (0x2000) (TESFaction 0x140364E70); the defaults iCrimeGoldPickpocket 25,
/// iCrimeGoldTrespass 5 (TESFaction init 0x1403646A0, flag 0x1000)
pub const FACT_IGNORE_TRESPASS: u32 = 0x400;
pub const FACT_IGNORE_PICKPOCKET: u32 = 0x2000;
pub const GOLD_PICKPOCKET_DEFAULT: u32 = 25;
pub const GOLD_TRESPASS_DEFAULT: u32 = 5;

fn switch(name: &str, default: bool) -> bool {
    std::env::var(name).map_or(default, |v| v != "0")
}

/// `SK_CRIME_JUDGE` (default ON since 2026-12-03: lib + bins 699 passed on and off, the leg replays pass with it, run.py crime 4/4,
/// coop 47/47, statechange 814/814; `=0` is the off path): the server judges the assault and keeps the bounty (off: a game's bounty report is ledgered as before).
pub fn judge_on() -> bool {
    switch("SK_CRIME_JUDGE", true)
}

/// `SK_CRIME_RESPONSE` (default ON with the judge; `=0` off): the crime faction's guards fight the thief in a server fight (off: the owner game's engine answers, as before).
pub fn response_on() -> bool {
    switch("SK_CRIME_RESPONSE", true)
}

/// `SK_CRIME_FORGIVE_ALLIES` (round 443, the owner's decision 2026-12-07; default ON, `=0` off): a party member's stray blow on an NPC
/// the server's fight has on the party's side is forgiven (`Judge::judge`, docs/design/coop-combat.md "Stray blows on allies").
pub fn forgive_on() -> bool {
    switch("SK_CRIME_FORGIVE_ALLIES", true)
}

/// The rule is co-op's: on with its flag in a story campaign, never in the Realm (`--realm`), where the engine's rule stands.
pub fn forgive_applies(flag: bool, realm: bool) -> bool {
    flag && !realm
}

/// A blow on a foe the server fights is the striker's foe's only when the foe fights the party, or fights this striker (a crime's
/// response fights its thieves alone: a mate's blow on that guard is a neutral's, judged as its own assault).
pub fn foe_of_striker(thieves: &[u16], striker: u16) -> bool {
    thieves.is_empty() || thieves.contains(&striker)
}

#[derive(Clone, Debug, Default)]
pub struct CrimeData {
    /// DOBJ GFAC: the Guard Faction (0 unknown: nobody is a guard)
    pub guard_faction: u32,
    /// crime faction -> (FACT flags, CRVA assault gold)
    pub factions: BTreeMap<u32, (u32, u32)>,
    pub gold_attack: u32,
    /// (r890, the theft) crime faction -> its CRVA steal multiplier as stored (`steal_mult` applies the defaults) and its shared crime
    /// group (CRGR, 0 none); the groups' members (GL lines)
    pub steal: BTreeMap<u32, (f32, u32)>,
    pub groups: BTreeMap<u32, Vec<u32>>,
    /// (r894) crime faction -> its CRVA pickpocket and trespass gold as stored (crime.txt `pickpocket=` `trespass=`)
    pub fixed: BTreeMap<u32, (u32, u32)>,
}

impl CrimeData {
    pub fn parse(text: &str) -> CrimeData {
        let mut d = CrimeData { gold_attack: GOLD_ATTACK_DEFAULT, ..Default::default() };
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            let kv = |k: &str| w.iter().find_map(|x| x.strip_prefix(k).and_then(|r| r.strip_prefix('=')));
            match w.first().copied() {
                Some("GF") if w.len() >= 2 => d.guard_faction = hex(w[1]).unwrap_or(0),
                Some("GM") if w.len() >= 3 && w[1] == "iCrimeGoldAttack" => d.gold_attack = w[2].parse().unwrap_or(GOLD_ATTACK_DEFAULT),
                Some("CF") if w.len() >= 2 => {
                    if let (Some(f), Some(fl)) = (hex(w[1]), kv("flags").and_then(hex)) {
                        d.factions.insert(f, (fl, kv("assault").and_then(|v| v.parse().ok()).unwrap_or(0)));
                        if let (Some(pp), Some(tr)) = (kv("pickpocket").and_then(|v| v.parse().ok()), kv("trespass").and_then(|v| v.parse().ok())) {
                            d.fixed.insert(f, (pp, tr));
                        }
                        if let Some(m) = kv("steal").and_then(|v| v.parse::<f32>().ok()) {
                            d.steal.insert(f, (m, kv("group").and_then(hex).unwrap_or(0)));
                        }
                    }
                }
                Some("GL") if w.len() >= 3 => {
                    if let Some(g) = hex(w[1]) {
                        d.groups.insert(g, w[2].split(',').filter_map(hex).collect());
                    }
                }
                _ => {}
            }
        }
        d
    }

    pub fn installed() -> CrimeData {
        CrimeData::parse(DATA)
    }

    /// (r890) A crime faction's steal multiplier as the engine has it (TESFaction init 0x1403646A0: flag 0x1000 takes fCrimeGoldSteal
    /// 0.5, no plugin overrides it); None: not a crime faction the export has, or an export without the theft fields.
    pub fn steal_mult(&self, faction: u32) -> Option<f32> {
        let (flags, _) = self.factions.get(&faction)?;
        let (m, _) = self.steal.get(&faction)?;
        Some(if flags & FACT_GOLD_DEFAULTS != 0 { sk_sim::ai::crime::Settings::ENGINE.gold_steal_mult } else { *m })
    }

    /// (r890) A crime faction's shared crime group's members (empty: none).
    pub fn group(&self, faction: u32) -> Vec<u32> {
        self.steal.get(&faction).and_then(|(_, g)| self.groups.get(g)).cloned().unwrap_or_default()
    }

    /// (r894) The pickpocket gold `faction` adds (`FactionCrime::bounty` Pickpocket; None: no crime: it tracks none, ignores pickpocket, or
    /// the export lacks its values).
    pub fn pickpocket_gold(&self, faction: u32) -> Option<u32> {
        let &(flags, _) = self.factions.get(&faction)?;
        if flags & FACT_TRACK_CRIME == 0 || flags & FACT_IGNORE_PICKPOCKET != 0 {
            return None;
        }
        Some(if flags & FACT_GOLD_DEFAULTS != 0 { GOLD_PICKPOCKET_DEFAULT } else { self.fixed.get(&faction)?.0 })
    }

    /// (r894) The trespass gold `faction` adds (None: it tracks no crime, ignores trespass, or the export lacks its values).
    pub fn trespass_gold(&self, faction: u32) -> Option<u32> {
        let &(flags, _) = self.factions.get(&faction)?;
        if flags & FACT_TRACK_CRIME == 0 || flags & FACT_IGNORE_TRESPASS != 0 {
            return None;
        }
        Some(if flags & FACT_GOLD_DEFAULTS != 0 { GOLD_TRESPASS_DEFAULT } else { self.fixed.get(&faction)?.1 })
    }

    /// The assault gold `faction` adds (None: no crime: it tracks none, or ignores assault).
    pub fn assault_gold(&self, faction: u32) -> Option<u32> {
        let &(flags, crva) = self.factions.get(&faction)?;
        if flags & FACT_TRACK_CRIME == 0 || flags & FACT_IGNORE_ASSAULT != 0 {
            return None;
        }
        Some(if flags & FACT_GOLD_DEFAULTS != 0 { self.gold_attack } else { crva })
    }

    /// A guard (+0xE0 bit 30, 0x14060F3B0): in the Guard Faction, with a crime faction.
    pub fn is_guard(&self, cat: &Catalog, base: u32) -> bool {
        self.guard_faction != 0 && cat.crime_faction(base) != 0 && cat.factions(base).contains(&self.guard_faction)
    }
}

/// The bounty fact's value (net/include/sk/net/StatePipe.h `PackBounty`): bits 0-14 non-violent, 15-29 violent, bit 30 player-enemy.
pub const BOUNTY_MAX: u32 = 0x7FFF;
pub fn unpack(v: i32) -> (u32, u32, bool) {
    let u = v as u32;
    (u & BOUNTY_MAX, (u >> 15) & BOUNTY_MAX, (u >> 30) & 1 != 0)
}
pub fn pack(non_violent: u32, violent: u32, enemy: bool) -> i32 {
    (non_violent.min(BOUNTY_MAX) | (violent.min(BOUNTY_MAX) << 15) | if enemy { 1 << 30 } else { 0 }) as i32
}

/// An assault's gold added to a standing bounty: violent gold, the faction turned player-enemy.
pub fn add_assault(standing: i32, gold: u32) -> i32 {
    let (nv, v, _) = unpack(standing);
    pack(nv, v.saturating_add(gold), true)
}

/// (mq-run round 422, batch-1207-0951/5208915d-1) The thief's bounty fact after an assault the server judged. The gold is the crime's.
/// The player-enemy bit is the server's fight, never a standing order to one game's engine: it is set when the server's own crime
/// fight answers (`answered`: `responders` took a guard, fights.rs `start_crime`, told to every game), and it stays as it stood
/// otherwise. A game makes its engine's faction its player's enemy from this bit (client StatePipe.cpp `ShowBounty`), and the engine
/// of whichever game later runs the faction's guards starts combat from that (0x140705760): with the bit set and no server fight, the
/// three players' one blow each on Farkas became a fight of Aela, Farkas and Ria with Bjorn in Bjorn's game alone, 100 s later at
/// Whiterun's gate, once that game was handed the three NPCs. `response_on` false (SK_CRIME_RESPONSE=0): the owner game's engine
/// answers, as before, so the bit is the crime's.
pub fn after_assault(standing: i32, gold: u32, answered: bool, response_on: bool) -> i32 {
    let (nv, v, enemy) = unpack(standing);
    pack(nv, v.saturating_add(gold), enemy || answered || !response_on)
}

/// A game's own bounty report against the server's (`server`): what the ledger keeps, and whether the report diverged.
/// Non-violent gold is the game's (theft is not judged here yet). Violent gold and player-enemy are the server's. A full clear (0)
/// is taken (a fine paid, jail: the arrest is step 4's) unless `fighting`: the thief's crime fight is under way.
pub fn evidence(server: i32, reported: i32, fighting: bool) -> (i32, bool) {
    let (_, sv, se) = unpack(server);
    let (rnv, rv, re) = unpack(reported);
    if reported == 0 && !fighting {
        return (0, false);
    }
    (pack(rnv, sv, se), (rv, re) != (sv, se))
}

/// (r890, SK_SERVER_THEFT) `evidence` with the theft judged by the server (`theft_judged`): the non-violent gold is the server's too,
/// and a game's own theft gold (its engine's StealAlarm) diverges and is refused. A full clear (a fine paid, jail) is still taken.
pub fn evidence_with(server: i32, reported: i32, fighting: bool, theft_judged: bool) -> (i32, bool) {
    if !theft_judged {
        return evidence(server, reported, fighting);
    }
    if reported == 0 && !fighting {
        return (0, false);
    }
    (server, reported != server)
}

/// What the server knows about one blow of a player's on an NPC.
#[derive(Clone, Debug)]
pub struct Blow {
    pub base: u32,
    /// the victim's crime faction (0 none)
    pub crime_faction: u32,
    pub dead: bool,
    /// the victim is in a fight of the server's (it has a combat controller)
    pub in_combat: bool,
    /// ...whose targets hold the striker already: not a new offence
    pub fights_striker: bool,
    /// (round 259) would it attack the player on sight as the server has it now (fights.rs `attacks_players_on_sight`: its record and
    /// what a script changed: factions, Aggression, a faction's reaction)? None: the record's own reaction and Aggression (the tests)
    pub on_sight: Option<bool>,
    /// (round 259) the striker is already the player-enemy of the victim's crime faction (its standing bounty's bit 30) and the victim
    /// is a member: the faction is the player's enemy (TESFaction::sub_140355500 / 0x140365780), so it attacks on sight (19.5): no new crime
    pub faction_enemy: bool,
    /// (round 443, `forgive`) the server's own fight has the victim on the party's side (fights.rs `party_ally_ended`: a `take_ally`
    /// foe, alive): Some(0) while that fight is live, Some(t) t seconds after it stood down; None: no ally of the party's
    pub party_ally: Option<f32>,
    /// (round 443) this blow takes the victim's health to 0 as the server has it (fights.rs `lethal`): a killing blow
    pub lethal: bool,
}

/// (mq-run round 259, npc-authority.md plan step 3, the server's side) A game's report that its own engine turned an NPC on a player
/// (`hostile` or `target`, non-zero) is one engine's alarm, not the server's, when the NPC is a crime-faction NPC the story holds as the
/// server's puppet (storyactors.rs `holds`) and no server fight drives it: the crime and its answer are the server's (the judge, the
/// crime response). Denied and put back on that screen, logged as a divergence. A server fight's own `target` is the server's already.
pub fn puppet_alarm(cls: &str, value: i32, story_held: bool, server_fight: bool, crime_faction: u32) -> bool {
    matches!(cls, "hostile" | "target") && value != 0 && story_held && !server_fight && crime_faction != 0
}

/// (mq-run round 259) Whose blows the judge never reads: a game's created actor (0xFF..: a player's body in another game, a spawn of the
/// engine's), a player's record (00000007: a body that reached the wire as a NetId), a record the server does not know (0), an NPC the
/// region's sim drives (its own AI answers). The victim's turn is an NPC's (AI.md 19.4); a player's body never commits or suffers a crime
/// (docs/design/avatar-interactions.md, client/src/AssaultRules.h).
pub fn never_judged(target: u32, base: u32, sim_driven: bool) -> Option<&'static str> {
    if target >= 0xFF00_0000 || base == PLAYER_NPC || base >= 0xFF00_0000 {
        Some("a player's body or a game's created actor")
    } else if base == 0 {
        Some("no record the server knows")
    } else if sim_driven {
        Some("the region's sim drives it")
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// no crime: why
    None(&'static str),
    /// a friend or ally within its allowance (the hit count, the allowance)
    Tolerated(u32, i32),
    /// the victim's faction ignores the assault and it turns on the striker itself (19.5's +0x1FC bit 11): not a crime
    Retaliate,
    /// a crime with `faction`: `gold` to the thief's violent bounty
    Assault { faction: u32, gold: u32 },
    /// (round 443, `forgive`) a party member's stray blow on the party's ally in a shared fight: no crime (the forgiven count, the allowance)
    Forgiven(u32, u32),
}

#[derive(Default)]
pub struct Stats {
    pub judged: u64,
    pub assaults: u64,
    pub tolerated: u64,
    pub forgiven: u64,
    pub duplicates: u64,
    pub divergences: u64,
    pub responders: u64,
}

/// The judge's own state: friend hits per (victim, character), and the blows already judged (exactly once).
#[derive(Default)]
pub struct Judge {
    friend_hits: BTreeMap<(u32, u32), FriendHits>,
    /// (round 443) the co-op rule is on (`forgive_applies`: SK_CRIME_FORGIVE_ALLIES and not the Realm); off: the engine's rule alone
    pub forgive: bool,
    /// (round 443) the forgiven blows per (ally, character), the engine's ExtraFriendHits counter
    forgiven: BTreeMap<(u32, u32), FriendHits>,
    seen: BTreeMap<(u32, u32, u32), f64>,
    order: VecDeque<((u32, u32, u32), f64)>,
    pub stats: Stats,
}

impl Judge {
    /// A judge with the co-op rule on or off (`forgive_applies`).
    pub fn with_forgive(forgive: bool) -> Judge {
        Judge { forgive, ..Default::default() }
    }

    /// The first time this blow (character, blow id, target) is seen: a resend, a duplicate or the same blow after a reconnect is
    /// judged once. Bounded (SEEN_KEEP seconds, SEEN_MAX blows).
    pub fn first(&mut self, ch: u32, id: u32, target: u32, now: f64) -> bool {
        while let Some(&(k, t)) = self.order.front() {
            if now - t <= SEEN_KEEP && self.order.len() < SEEN_MAX {
                break;
            }
            self.order.pop_front();
            if self.seen.get(&k) == Some(&t) {
                self.seen.remove(&k);
            }
        }
        let k = (ch, id, target);
        if self.seen.contains_key(&k) {
            self.stats.duplicates += 1;
            return false;
        }
        self.seen.insert(k, now);
        self.order.push_back((k, now));
        true
    }

    /// The victim's turn (19.4) and the alarm (19.5) for a player's blow, by character `ch` at `now` (seconds).
    pub fn judge(&mut self, b: &Blow, ch: u32, target: u32, data: &CrimeData, cat: &Catalog, now: f32) -> Verdict {
        self.stats.judged += 1;
        let s = Settings::from_catalog(cat);
        if let Some(n) = self.forgives(b, ch, target, now, &s) {
            self.stats.forgiven += 1;
            return Verdict::Forgiven(n, s.ally_hit_non_combat_allowed.max(0) as u32);
        }
        let reaction = cat.npc_reaction(b.base, PLAYER_NPC, &s);
        let hits = self.friend_hits.entry((target, ch)).or_default();
        let o = assault::on_hit(
            &HitIn {
                ignored: b.dead,
                x_is_player: true,
                v_has_controller: b.in_combat,
                x_is_v_target: b.fights_striker,
                reaction_to_player: reaction,
                v_follows_player: false,
                v_form_flag_100000: false,
                can_comment: true,
                v_owned: false,
                already_known_offender: b.fights_striker,
                v_guard: data.is_guard(cat, b.base),
                x_guard: false,
                x_in_combat: false,
                v_in_combat: b.in_combat,
                v_fleeing: false,
                v_is_player: false,
                v_can_attack_x: true,
                x_doing_favor: false,
                v_flag_14: false,
            },
            hits,
            now,
            &s,
        );
        if o.ignore {
            return Verdict::None("the victim is dead");
        }
        if o.tolerated.is_some() {
            self.stats.tolerated += 1;
            let (c, n) = o.count_allowed.unwrap_or((0, 0));
            return Verdict::Tolerated(c, n);
        }
        if !o.assault_alarm {
            return Verdict::None("not a new offence (it fights the striker already)");
        }
        let gold = data.assault_gold(b.crime_faction);
        let on_sight = b.faction_enemy
            || b.on_sight.unwrap_or_else(|| reaction == Reaction::Enemy && cat.ai_data_resolved(b.base).is_some_and(|a| a.aggression >= 1));
        match assault::assault_alarm(&AlarmIn {
            v_has_process: true,
            v_in_kill_move: false,
            x_is_player: true,
            player_crime_enabled: true,
            both_brawling: false,
            x_guard: false,
            v_hostile_on_sight: on_sight,
            crime_ignored: b.crime_faction == 0 || gold.is_none(),
            v_detects_x: true,
            v_in_combat: b.in_combat,
            witness_in_crime_faction: b.crime_faction != 0,
        }) {
            AlarmOut::None => Verdict::None("no crime (it would fight the player anyway)"),
            AlarmOut::Retaliate => Verdict::Retaliate,
            AlarmOut::Reported { .. } => {
                self.stats.assaults += 1;
                Verdict::Assault { faction: b.crime_faction, gold: gold.unwrap_or(0) }
            }
        }
    }

    /// (round 443, the owner's decision 2026-12-07; docs/design/coop-combat.md "Stray blows on allies") The co-op rule on top of the
    /// engine's: a party member's blow on an NPC the server's own fight has on the party's side (`Blow::party_ally`), while that fight is
    /// live or within the grace after it stood down (fFriendHitTimer, 10 s), is no crime, up to the engine's ally allowance per striker
    /// per ally (iAllyHitNonCombatAllowed, 3, counted by the engine's ExtraFriendHits rule: within fFriendHitTimer, blows under
    /// fFriendMinimumLastHitTime 0.5 s apart once). iAllyHitCombatAllowed (1000) is no bound, so the out-of-combat number is the cap.
    /// Never a killing blow, never a dead victim, never with the rule off (`forgive`). Some(the count): forgiven; None: the engine's rule.
    fn forgives(&mut self, b: &Blow, ch: u32, target: u32, now: f32, s: &Settings) -> Option<u32> {
        if !self.forgive || b.dead || b.lethal || !b.party_ally.is_some_and(|ago| ago <= s.friend_hit_timer) {
            return None;
        }
        if self.forgiven.len() >= SEEN_MAX {
            self.forgiven.retain(|_, h| h.times.last().is_some_and(|&t| now - t <= s.friend_hit_timer));
        }
        let n = self.forgiven.entry((target, ch)).or_default().register(now, s);
        (i64::from(n) <= i64::from(s.ally_hit_non_combat_allowed)).then_some(n)
    }

    /// A character left for good (or the run ends): its friend-hit counters go.
    pub fn forget(&mut self, ch: u32) {
        self.friend_hits.retain(|k, _| k.1 != ch);
        self.forgiven.retain(|k, _| k.1 != ch);
    }
}

/// One NPC the server could send against the thief.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub form: u32,
    pub base: u32,
    pub space: u32,
    pub pos: [f32; 3],
    /// in a fight already (a server fight, or its owner's report says in combat)
    pub in_combat: bool,
    pub dead: bool,
    /// a story-held puppet (storyactors.rs) or driven by the region's sim: not the crime's
    pub held: bool,
}

/// The guards of `faction` that answer the thief at (`space`, `pos`): nearest first, at most MAX_RESPONDERS.
pub fn responders(cands: &[Candidate], faction: u32, space: u32, pos: [f32; 3], data: &CrimeData, cat: &Catalog) -> Vec<u32> {
    let s = Settings::from_catalog(cat);
    let mut v: Vec<(f32, u32)> = cands
        .iter()
        .filter(|c| !c.held && c.space == space && space != 0)
        .filter_map(|c| {
            let d2 = (c.pos[0] - pos[0]).powi(2) + (c.pos[1] - pos[1]).powi(2) + (c.pos[2] - pos[2]).powi(2);
            let r = assault::Responder {
                available: !c.dead,
                same_space: true,
                dist2_to_criminal: d2,
                dist2_to_linking_door: None,
                guard: data.is_guard(cat, c.base),
                // (every guard of the faction that sees the player: the player-enemy route, 0x140705760, not the broadcast's first-guard flag)
                guard_already_responded: false,
                hostile_on_sight_to_criminal: false,
                in_crime_faction: cat.crime_faction(c.base) == faction,
                ignores_crime: false,
                flags_3c000_ok: true,
                in_combat: c.in_combat,
                player_flag_12d3_bit6: false,
            };
            (assault::crime_broadcast_responds(&r, true, &s) == assault::Responds::StartCombat).then_some((d2, c.form))
        })
        .collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    v.into_iter().take(MAX_RESPONDERS).map(|x| x.1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIFT: u32 = 0x0002_816B;
    const GUARD: u32 = 0x0001_0001; // a Riften guard's base: the Guard Faction and the Rift's crime faction
    const CITIZEN: u32 = 0x0001_0002; // a townsperson of the Rift: crime faction, not a guard
    const ALLY: u32 = 0x0001_0003; // an ally of the player (REL rank 1), the Rift's
    const BANDIT: u32 = 0x0001_0004; // no crime faction
    const WHITERUN_GUARD: u32 = 0x0001_0005;

    fn data() -> CrimeData {
        CrimeData::parse("# test\nGF 00086EEE\nCF 0002816B flags=00009040 assault=40 murder=1000\nCF 000267EA flags=00000040 assault=25 murder=1000\nCF 00000ABC flags=00000140 assault=40 murder=0\n")
    }

    fn cat() -> Catalog {
        Catalog::parse(concat!(
            "NF 00010001 crime=0002816B factions=00086EEE:0,0002816B:0\n",
            "AI 00010001 agg=1 conf=4 energy=50 moral=3 mood=0 assist=2 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000\n",
            "NF 00010002 crime=0002816B factions=0002816B:0\n",
            "AI 00010002 agg=0 conf=1 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000\n",
            "NF 00010003 crime=0002816B factions=0002816B:0\n",
            "AI 00010003 agg=0 conf=3 energy=50 moral=1 mood=0 assist=1 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000\n",
            "RL 00010003 00000007 1\n",
            "AI 00010004 agg=2 conf=4 energy=50 moral=0 mood=0 assist=2 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000\n",
            "NF 00010005 crime=000267EA factions=00086EEE:0,000267EA:0\n",
        ))
    }

    fn blow(base: u32) -> Blow {
        Blow { base, crime_faction: cat().crime_faction(base), dead: false, in_combat: false, fights_striker: false, on_sight: None, faction_enemy: false, party_ally: None, lethal: false }
    }

    #[test]
    fn the_assault_gold_is_the_factions_by_its_flags_and_a_guard_is_the_guard_factions_with_a_crime_faction() {
        let d = data();
        assert_eq!(d.guard_faction, 0x0008_6EEE);
        assert_eq!(d.assault_gold(RIFT), Some(40), "flag 0x1000: iCrimeGoldAttack (40)");
        assert_eq!(d.assault_gold(0x267EA), Some(25), "no 0x1000: the CRVA's own value");
        assert_eq!(d.assault_gold(0xABC), None, "flag 0x100: ignores assault");
        assert_eq!(d.assault_gold(0x1234), None, "no crime faction known");
        let c = cat();
        assert!(d.is_guard(&c, GUARD) && d.is_guard(&c, WHITERUN_GUARD));
        assert!(!d.is_guard(&c, CITIZEN) && !d.is_guard(&c, BANDIT));
        // the real export carries the Rift and the Guard Faction
        let real = CrimeData::installed();
        assert_eq!(real.guard_faction, 0x0008_6EEE);
        assert_eq!(real.assault_gold(RIFT), Some(40));
    }

    #[test]
    fn a_first_blow_on_a_guard_or_a_citizen_is_an_assault_a_bandit_is_none_and_an_ally_tolerates_three() {
        let (d, c) = (data(), cat());
        let mut j = Judge::default();
        assert_eq!(j.judge(&blow(GUARD), 1, 0xA, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
        assert_eq!(j.judge(&blow(CITIZEN), 1, 0xB, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
        assert!(matches!(j.judge(&blow(BANDIT), 1, 0xC, &d, &c, 1.0), Verdict::None(_) | Verdict::Retaliate), "no crime faction: never a crime");
        // round 256's hit: the guard was fighting a Skeever (in combat), the player not its target: still a new offence
        let mut b = blow(GUARD);
        b.in_combat = true;
        assert_eq!(j.judge(&b, 1, 0xD, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
        // already fighting the striker: not a new offence
        b.fights_striker = true;
        assert!(matches!(j.judge(&b, 1, 0xD, &d, &c, 2.0), Verdict::None(_)));
        // an ally out of combat: iAllyHitNonCombatAllowed 3 hits within fFriendHitTimer, the 4th is the crime (hits 0.5 s apart or more)
        for (k, t) in [1.0f32, 2.0, 3.0].iter().enumerate() {
            assert_eq!(j.judge(&blow(ALLY), 2, 0xE, &d, &c, *t), Verdict::Tolerated(k as u32 + 1, 3), "hit {}", k + 1);
        }
        assert_eq!(j.judge(&blow(ALLY), 2, 0xE, &d, &c, 4.0), Verdict::Assault { faction: RIFT, gold: 40 });
        // another character's hits on the same ally are counted apart
        assert_eq!(j.judge(&blow(ALLY), 3, 0xE, &d, &c, 4.0), Verdict::Tolerated(1, 3));
        // a dead victim: nothing
        let mut dead = blow(GUARD);
        dead.dead = true;
        assert!(matches!(j.judge(&dead, 1, 0xF, &d, &c, 5.0), Verdict::None(_)));
    }

    #[test]
    fn two_players_strike_the_same_guard_in_the_same_tick_each_is_judged_once_for_their_own_blow() {
        let (d, c) = (data(), cat());
        let mut j = Judge::default();
        let (bjorn, freya) = (11, 12);
        let mut bounty: BTreeMap<u32, i32> = BTreeMap::new();
        for (ch, id) in [(bjorn, 5), (freya, 5), (bjorn, 5), (freya, 5)] {
            if j.first(ch, id, 0xA, 1.0) {
                if let Verdict::Assault { gold, .. } = j.judge(&blow(GUARD), ch, 0xA, &d, &c, 1.0) {
                    let b = bounty.entry(ch).or_default();
                    *b = add_assault(*b, gold);
                }
            }
        }
        assert_eq!(bounty.values().map(|v| unpack(*v)).collect::<Vec<_>>(), vec![(0, 40, true); 2], "each striker's own bounty, once");
    }

    #[test]
    fn a_blow_is_judged_once_through_resends_and_reconnects_and_the_memory_is_bounded() {
        let mut j = Judge::default();
        assert!(j.first(7, 41, 0xA, 0.0));
        assert!(!j.first(7, 41, 0xA, 0.1), "a resend");
        assert!(!j.first(7, 41, 0xA, 30.0), "the same blow after a reconnect (a new session id, the same character)");
        assert!(j.first(7, 42, 0xA, 30.0) && j.first(8, 41, 0xA, 30.0), "another blow, another character");
        assert!(j.first(7, 41, 0xA, 30.0 + SEEN_KEEP + 1.0), "forgotten after SEEN_KEEP");
        for i in 0..(SEEN_MAX as u32 + 10) {
            j.first(9, i, 0xB, 200.0);
        }
        assert!(j.seen.len() <= SEEN_MAX && j.order.len() <= SEEN_MAX);
        assert_eq!(j.stats.duplicates, 2);
    }

    #[test]
    fn the_bounty_is_the_servers_a_games_report_is_evidence() {
        let s = add_assault(0, 40);
        assert_eq!(unpack(s), (0, 40, true));
        assert_eq!(unpack(add_assault(s, 40)), (0, 80, true));
        assert_eq!(unpack(add_assault(pack(5, BOUNTY_MAX, false), 40)), (5, BOUNTY_MAX, true), "capped");
        // the engine agrees: no divergence, the value as it is
        assert_eq!(evidence(s, s, true), (s, false));
        // a modified client reports no bounty while its crime fight is on: refused, the server's kept
        assert_eq!(evidence(s, 0, true), (s, true));
        // a fine paid, jail (step 4's, no fight on): the clear is taken
        assert_eq!(evidence(s, 0, false), (0, false));
        // a false, higher violent bounty: refused; a theft's non-violent gold is the game's
        assert_eq!(evidence(s, pack(0, 1000, true), false), (s, true));
        assert_eq!(evidence(s, pack(25, 40, true), false), (pack(25, 40, true), false));
        // a game that says player-enemy with no crime the server judged: not applied
        assert_eq!(evidence(0, pack(0, 0, true), false), (0, true));
        // (r890, SK_SERVER_THEFT) the theft judged by the server: a game's own theft gold is refused (it diverges), the server's stands;
        // a full clear is still taken; off: the old rule
        assert_eq!(evidence_with(s, pack(25, 40, true), false, true), (s, true));
        assert_eq!(evidence_with(s, s, false, true), (s, false));
        assert_eq!(evidence_with(s, 0, false, true), (0, false));
        assert_eq!(evidence_with(s, 0, true, true), (s, true));
        assert_eq!(evidence_with(s, pack(25, 40, true), false, false), evidence(s, pack(25, 40, true), false));
        // the theft fields of crime.txt: Whiterun's steal multiplier (the defaults' 0.5) and its shared crime group
        let d = CrimeData::installed();
        assert_eq!(d.steal_mult(0x267EA), Some(0.5));
        assert!(d.group(0x267EA).contains(&0x28170) && d.group(0x1BDB3).is_empty());
    }

    #[test]
    fn the_crime_factions_guards_within_the_alarm_answer_nearest_first_never_a_held_busy_dead_or_far_one() {
        let (d, c) = (data(), cat());
        let at = [0.0, 0.0, 0.0];
        let g = |form: u32, base: u32, x: f32| Candidate { form, base, space: 0x3C, pos: [x, 0.0, 0.0], in_combat: false, dead: false, held: false };
        let mut v = vec![g(1, GUARD, 3000.0), g(2, GUARD, 500.0), g(3, CITIZEN, 100.0), g(4, WHITERUN_GUARD, 100.0), g(5, GUARD, 4100.0)];
        v.push(Candidate { held: true, ..g(6, GUARD, 50.0) });
        v.push(Candidate { in_combat: true, ..g(7, GUARD, 60.0) });
        v.push(Candidate { dead: true, ..g(8, GUARD, 70.0) });
        v.push(Candidate { space: 0x99, ..g(9, GUARD, 10.0) });
        assert_eq!(
            responders(&v, RIFT, 0x3C, at, &d, &c),
            vec![2, 1],
            "the Rift's guards within 4000: never a citizen, another hold's guard, one beyond 4000, a story puppet, a fighting, a dead or another space's guard"
        );
        // scale: at most MAX_RESPONDERS, the nearest
        let many: Vec<Candidate> = (0..40).map(|i| g(100 + i, GUARD, 10.0 * i as f32)).collect();
        let r = responders(&many, RIFT, 0x3C, at, &d, &c);
        assert_eq!(r.len(), MAX_RESPONDERS);
        assert_eq!(r[0], 100);
        // no guard faction known: nobody
        assert!(responders(&v, RIFT, 0x3C, at, &CrimeData::default(), &c).is_empty());
    }

    #[test]
    fn a_blow_on_a_crime_response_is_a_foe_blow_for_its_thieves_alone() {
        assert!(foe_of_striker(&[], 3), "the party's fight: everyone's foe");
        assert!(foe_of_striker(&[1], 1));
        assert!(!foe_of_striker(&[1], 2), "a mate's blow on the thief's guard: a neutral's (its own crime)");
    }

    /// (mq-run round 259) A blow on another player's body is never judged (avatar-interactions.md: bodies are players, no crime): a
    /// created actor (0xFF.., how a body is in another game), a NetId whose record is the player's (00000007), a created record, no
    /// record; nor an NPC the region's sim drives. A guard is.
    #[test]
    fn round259_a_blow_on_another_players_body_is_never_judged() {
        assert!(never_judged(0xFF00_0814, 0, false).is_some(), "a body in another game: a created actor");
        assert!(never_judged(0xFF00_0814, GUARD, false).is_some(), "a created actor, whatever record it copies");
        assert!(never_judged(0xFE02_0001, PLAYER_NPC, false).is_some(), "a body under a NetId: the player's record");
        assert!(never_judged(0xFE02_0001, 0xFF00_0123, false).is_some(), "a created record");
        assert!(never_judged(0x0010_DE2A, 0, false).is_some(), "a record the server does not know");
        assert!(never_judged(0x0010_DE2A, GUARD, true).is_some(), "the region's sim drives it");
        assert_eq!(never_judged(0x0010_DE2A, GUARD, false), None, "a guard's blow is the judge's");
        assert_eq!(never_judged(0xFE02_0001, GUARD, false), None, "a spawned guard (a NetId of a guard's record) too");
    }

    /// (mq-run round 259, plan step 3's server side) one game's engine turning the server's story-held guard on a player is denied
    /// (round 256's gate guard 000E66FB); a server fight's guard, a game-run NPC, a non-crime NPC and a peace report are not touched.
    #[test]
    fn round259_one_engines_alarm_on_the_servers_puppet_guard_is_put_right() {
        assert!(puppet_alarm("hostile", 1, true, false, RIFT));
        assert!(puppet_alarm("target", 0x7F00_0001, true, false, RIFT));
        assert!(!puppet_alarm("hostile", 0, true, false, RIFT), "peace is never a divergence");
        assert!(!puppet_alarm("target", 0x7F00_0001, true, true, RIFT), "the server's crime fight: its target is the server's");
        assert!(!puppet_alarm("hostile", 1, false, false, RIFT), "a game-run guard: its owner's engine (plan step 3's client side)");
        assert!(!puppet_alarm("hostile", 1, true, false, 0), "no crime faction: a bandit's anger is no crime");
        assert!(!puppet_alarm("furn", 1, true, false, RIFT));
    }

    /// (mq-run round 259) AI.md 19.5: no crime when the victim would attack the striker on sight. A quest that turned a crime-faction
    /// NPC on the party (the server's live view: `on_sight` Some(true)) and a striker already its crime faction's player-enemy (the
    /// standing bounty's bit 30, the victim a member) are the party's fight, not a new assault; the server's live view saying no
    /// (Some(false)) is the record's guard: a crime.
    #[test]
    fn round259_a_quests_foe_and_the_factions_player_enemy_are_no_new_crime() {
        let (d, c) = (data(), cat());
        let mut j = Judge::default();
        let quest_foe = Blow { on_sight: Some(true), ..blow(GUARD) };
        assert!(matches!(j.judge(&quest_foe, 1, 0xA, &d, &c, 1.0), Verdict::None(_)), "a quest's foe: no crime");
        let enemy = Blow { faction_enemy: true, ..blow(GUARD) };
        assert!(matches!(j.judge(&enemy, 1, 0xB, &d, &c, 1.0), Verdict::None(_)), "the faction's player-enemy: no new crime");
        let live_peace = Blow { on_sight: Some(false), ..blow(GUARD) };
        assert_eq!(j.judge(&live_peace, 1, 0xC, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
    }

    /// (round 420, the diagnosis of batch-1207-0951/5208915d-1) The giant fight outside Whiterun, as server.log has it: each player
    /// struck Farkas 0001A693 (base 0001A692) once while he fought the giant on the party's side (lines 4279, 4320, 4345), and each blow
    /// was an assault with the Companions' 00048362, +0 gold, player-enemy. This is the engine's rule, not a missing friend-hit
    /// allowance: the allowance (AI.md 19.4: iFriendHit / iAllyHit) is a friend's or an ally's of the player, and by the game's own
    /// records the Companions are neutral to a player who has not joined them ("a neutral NPC reports the first hit"); no faction of
    /// theirs ignores assault (20b.3), and Farkas and Aela are in the Guard Faction, so they are that crime faction's guards (19.5).
    /// The catalogue's own lines (assault.txt); skipped without it.
    ///
    /// (round 443) This pinned the engine's verdict on those blows. The owner's decision (2026-12-07): in co-op a stray blow on the
    /// party's ally in a shared fight is forgiven, so the same sequence, with the server's giant fight live (Farkas `take_ally`'s), is now
    /// no assault. The engine's verdict, with no shared fight, is kept below unchanged.
    #[test]
    fn round420_the_companions_at_the_giant_are_neutral_so_the_engines_rule_reports_a_players_first_blow() {
        let Some(text) = crate::simhost::find_catalog("assault.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no assault.txt: skipped");
            return;
        };
        let (c, d) = (Catalog::parse(&text), CrimeData::installed());
        let s = Settings::from_catalog(&c);
        const COMPANIONS: u32 = 0x0004_8362;
        let (farkas, aela, ria) = (0x0001_A692, 0x0001_A696, 0x0001_A6D7);
        for b in [farkas, aela, ria] {
            assert_eq!(c.npc_reaction(b, PLAYER_NPC, &s), Reaction::Neutral, "{b:08X} is no friend or ally of the player by its record");
            assert_eq!(c.crime_faction(b), COMPANIONS);
        }
        assert!(d.is_guard(&c, farkas) && d.is_guard(&c, aela) && !d.is_guard(&c, ria), "Farkas and Aela are in the Guard Faction");
        assert_eq!(d.assault_gold(COMPANIONS), Some(0), "flags 0x8841: tracks crime, does not ignore assault, its own CRVA (0)");
        // the logged blows: in the server's fight (a controller), the striker no target of his
        let at_the_giant = |enemy: bool, ally: Option<f32>| Blow {
            base: farkas, crime_faction: COMPANIONS, dead: false, in_combat: true, fights_striker: false, on_sight: Some(false), faction_enemy: enemy,
            party_ally: ally, lethal: false,
        };
        // (round 443) the owner's rule: the giant fight live, Farkas on the party's side: each player's one blow is forgiven
        let mut f = Judge { forgive: true, ..Default::default() };
        for (ch, now) in [(1u32, 399.0f32), (3, 401.0), (2, 403.0)] {
            assert_eq!(f.judge(&at_the_giant(false, Some(0.0)), ch, 0x1A693, &d, &c, now), Verdict::Forgiven(1, 3), "character {ch}'s one blow");
        }
        assert_eq!((f.stats.assaults, f.stats.forgiven), (0, 3));
        // the engine's rule (no shared fight live, or the rule off): unchanged from round 420
        let mut j = Judge { forgive: true, ..Default::default() };
        for (ch, now) in [(1u32, 399.0f32), (3, 401.0), (2, 403.0)] {
            assert_eq!(j.judge(&at_the_giant(false, None), ch, 0x1A693, &d, &c, now), Verdict::Assault { faction: COMPANIONS, gold: 0 }, "character {ch}'s one blow");
        }
        // Bjorn's 25 further blows: the faction is his enemy already (line 4350)
        assert_eq!(j.judge(&at_the_giant(true, None), 2, 0x1A693, &d, &c, 403.6), Verdict::None("no crime (it would fight the player anyway)"));
        assert_eq!((j.stats.assaults, j.stats.tolerated), (3, 0));
        // the allowance is there for the ones the engine gives it to: an ally in combat takes any number (iAllyHitCombatAllowed 1000)
        let (tc, td) = (cat(), data());
        let mut k = Judge::default();
        for n in 0..10 {
            assert!(matches!(k.judge(&Blow { in_combat: true, ..blow(ALLY) }, 1, 0x500, &td, &tc, n as f32), Verdict::Tolerated(_, 1000)), "an ally's blow {n} in combat");
        }
    }

    /// What one judged blow sends (main.rs `judge_blow`): an assault sets the thief's bounty fact (no guard answering here), anything
    /// else sends nothing. Every game is told the same thing: the fact, or nothing.
    fn told(v: &Verdict) -> Option<i32> {
        match v {
            Verdict::Assault { gold, .. } => Some(after_assault(0, *gold, false, true)),
            _ => None,
        }
    }

    /// Farkas's stand-in in the test catalogue: a guard of the Rift's, neutral to the player, in the server's fight on the party's side.
    fn ally_blow(ago: Option<f32>) -> Blow {
        Blow { in_combat: true, on_sight: Some(false), party_ally: ago, ..blow(GUARD) }
    }

    /// (round 443, the owner's decision 2026-12-07; leg 01's giant fight) Three players' one blow each on the party's ally while the
    /// shared fight is live: no assault, no bounty, nothing sent; within the grace after it ends, the same.
    #[test]
    fn round443_a_three_players_stray_blows_on_the_partys_ally_in_a_live_fight_are_forgiven() {
        let (d, c) = (data(), cat());
        let mut j = Judge { forgive: true, ..Default::default() };
        let verdicts: Vec<Verdict> = [(1u32, 399.0f32), (3, 401.0), (2, 403.0)].iter().map(|&(ch, t)| j.judge(&ally_blow(Some(0.0)), ch, 0x1A693, &d, &c, t)).collect();
        assert!(verdicts.iter().all(|v| *v == Verdict::Forgiven(1, 3)), "{verdicts:?}");
        let sent: Vec<Option<i32>> = verdicts.iter().map(told).collect();
        assert!(sent.iter().all(|x| x.is_none()), "no bounty fact, no player-enemy bit, no guard fight: nothing turns any game hostile");
        assert_eq!((j.stats.assaults, j.stats.forgiven), (0, 3));
        // the fight stood down 4 s ago (inside the grace, fFriendHitTimer 10 s): still forgiven
        assert_eq!(j.judge(&ally_blow(Some(4.0)), 1, 0x1A693, &d, &c, 405.0), Verdict::Forgiven(2, 3));
    }

    /// (round 443) The same blow with no shared fight, or after the grace: the engine's rule, an assault (round 420's verdict).
    #[test]
    fn round443_b_with_no_shared_fight_or_after_the_grace_the_blow_is_an_assault() {
        let (d, c) = (data(), cat());
        let mut j = Judge { forgive: true, ..Default::default() };
        let assault = Verdict::Assault { faction: RIFT, gold: 40 };
        assert_eq!(j.judge(&ally_blow(None), 1, 0xA, &d, &c, 1.0), assault, "no fight on the party's side");
        assert_eq!(j.judge(&ally_blow(Some(10.5)), 2, 0xA, &d, &c, 1.0), assault, "10.5 s after it stood down: past the grace");
        assert_eq!(j.judge(&ally_blow(Some(9.5)), 3, 0xA, &d, &c, 1.0), Verdict::Forgiven(1, 3), "9.5 s: inside it");
        assert_eq!(told(&assault), Some(pack(0, 40, false)), "the assault's fact, as round 422 has it");
    }

    /// (round 443) The allowance: iAllyHitNonCombatAllowed (3) forgiven blows per striker per ally within fFriendHitTimer (10 s), blows
    /// under fFriendMinimumLastHitTime (0.5 s) apart counted once; the next is the engine's rule, an assault. Another striker counts apart.
    #[test]
    fn round443_c_blows_past_the_allowance_are_an_assault() {
        let (d, c) = (data(), cat());
        let mut j = Judge { forgive: true, ..Default::default() };
        for (k, t) in [1.0f32, 2.0, 2.2, 3.0].iter().enumerate() {
            let n = [1, 2, 2, 3][k];
            assert_eq!(j.judge(&ally_blow(Some(0.0)), 1, 0xA, &d, &c, *t), Verdict::Forgiven(n, 3), "blow at {t}");
        }
        assert_eq!(j.judge(&ally_blow(Some(0.0)), 1, 0xA, &d, &c, 4.0), Verdict::Assault { faction: RIFT, gold: 40 }, "the fourth counted blow in 10 s");
        assert_eq!(j.judge(&ally_blow(Some(0.0)), 2, 0xA, &d, &c, 4.0), Verdict::Forgiven(1, 3), "another striker's count");
        assert_eq!(j.judge(&ally_blow(Some(0.0)), 1, 0xA, &d, &c, 15.0), Verdict::Forgiven(1, 3), "the old blows forgotten after 10 s");
    }

    /// (round 443) A killing blow is never forgiven: the engine's rule judges it (the server's fight has the ally fall, never die).
    #[test]
    fn round443_d_a_killing_blow_is_not_forgiven() {
        let (d, c) = (data(), cat());
        let mut j = Judge { forgive: true, ..Default::default() };
        assert_eq!(j.judge(&Blow { lethal: true, ..ally_blow(Some(0.0)) }, 1, 0xA, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
        assert_eq!(j.stats.forgiven, 0);
    }

    /// (round 443) A neutral bystander struck during the fight, no ally of the party's in it: an assault, as before.
    #[test]
    fn round443_e_a_neutral_bystander_struck_during_the_fight_is_an_assault() {
        let (d, c) = (data(), cat());
        let mut j = Judge { forgive: true, ..Default::default() };
        assert_eq!(j.judge(&blow(CITIZEN), 1, 0xB, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
        assert_eq!(j.judge(&Blow { in_combat: true, on_sight: Some(false), ..blow(GUARD) }, 1, 0xC, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
    }

    /// (round 443) The Realm, or the flag off: the engine's rule.
    #[test]
    fn round443_f_the_realm_and_the_flag_off_keep_the_engines_rule() {
        assert!(forgive_applies(true, false), "co-op, the flag on (its default)");
        assert!(!forgive_applies(true, true), "the Realm");
        assert!(!forgive_applies(false, false), "SK_CRIME_FORGIVE_ALLIES=0");
        let (d, c) = (data(), cat());
        let mut j = Judge { forgive: forgive_applies(true, true), ..Default::default() };
        assert_eq!(j.judge(&ally_blow(Some(0.0)), 1, 0xA, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
    }

    /// (round 422, batch-1207-0951/5208915d-1, server.log 4279-4347) The same three blows, and what each game is told. No guard of the
    /// Companions' answered ("guards answer ... []": the three were in the server's giant fight, two of them the story's), so the server
    /// has no fight: no game may be told the faction is its player's enemy, or its engine starts the fight alone (Bjorn's did, at the
    /// gate). Every game's fact is the same: no bounty, not an enemy. When a guard does answer, the bit goes with the server's fight
    /// (fights.rs `start_crime`: every game's puppets and targets), and a further blow of the thief's is no new crime.
    #[test]
    fn round422_an_assault_no_guard_answers_tells_no_game_the_faction_is_its_players_enemy() {
        const COMPANIONS: u32 = 0x0004_8362;
        // the three players' character scopes, each one blow, +0 gold, no responder
        let facts: Vec<i32> = [1u32, 3, 2].iter().map(|_| after_assault(0, 0, false, true)).collect();
        for (k, &v) in facts.iter().enumerate() {
            assert_eq!(unpack(v), (0, 0, false), "game {k}: no server fight, so no player-enemy order to its engine ({COMPANIONS:08X})");
        }
        assert!(facts.windows(2).all(|w| w[0] == w[1]), "every game holds the same crime state with the faction");
        // nothing changed: the ledger keeps no fact at all (0 is a full clear)
        assert_eq!(facts[0], 0);
        // gold with no guard in reach: the bounty stands, the fight is not ordered
        assert_eq!(unpack(after_assault(0, 40, false, true)), (0, 40, false));
        // a guard answers: the server's fight, and the bit with it; it stays through a later unanswered blow
        let fought = after_assault(pack(5, 0, false), 40, true, true);
        assert_eq!(unpack(fought), (5, 40, true));
        assert_eq!(unpack(after_assault(fought, 40, false, true)), (5, 80, true));
        // SK_CRIME_RESPONSE=0: the owner game's engine answers, as before
        assert_eq!(unpack(after_assault(0, 0, false, false)), (0, 0, true));
        // the judge reads the bit: with none, Bjorn's next blow on Farkas is judged again (a new +0 assault), never "it would fight the
        // player anyway" with no fight anywhere (server.log 4350)
        let (c, d) = (cat(), data());
        let mut j = Judge::default();
        let b = |enemy: bool| Blow { faction_enemy: enemy, ..blow(GUARD) };
        assert_eq!(j.judge(&b(unpack(facts[2]).2), 2, 0xA, &d, &c, 1.0), Verdict::Assault { faction: RIFT, gold: 40 });
        assert!(matches!(j.judge(&b(unpack(fought).2), 2, 0xA, &d, &c, 2.0), Verdict::None(_)));
    }
}
