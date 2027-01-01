//! The server's fights with hostile NPCs outside its sim region (docs/design/coop-combat.md "7. The server runs the fight"; gated
//! `--server-combat`). The server is the bottled game: once a foe is in a fight, the server owns it like the inn's server-driven
//! NPCs (simhost.rs): its game copies are puppets, no game reports it, and the server decides
//! - **start**: a game's request (a console or fixture `Actor.StartCombat`, `request`), or the owner game's engine seeing the foe
//!   turn on a player (its `target` fact, `on_owner_target`): the sighting is the game's sense, the fight is the server's from then on;
//! - **who it fights**: the combat group's targets are the players in the foe's space within the detection's distance cutoff
//!   (`ai::detection::max_distance`, docs/re/COMBAT.md 8: fSneakMaxDistance x fSneakExteriorDistanceMult outdoors) of any foe of the
//!   fight; each foe picks among them by the engine's target selector (`ai::combat::select`, AI.md 12: the score and the 1 s / 3 s
//!   cadence);
//! - **what it does**: the decompiled NPC combat runtime (sk-sim `ai::fight`: close movement, the melee and block trees, the attack
//!   pick) over the cell bank's collision (exterior grid cells around the fight), and every blow resolved by sk-sim combat.rs;
//! - **damage**: a foe's blow on a player is sent to that player's game once (`npchit`, the existing StatePipeCombat path) scaled by
//!   the party's damage multiplier; a player's blow (hits.rs, the attacker's engine's number) comes off the server's health;
//! - **death**: the server's health reaching 0 or a game's request (`Actor.Kill`, `!slay`): a `death` fact, the batch's dead flag,
//!   the kill credited once (coop.rs), and a random dragon's soul to every player there, once each (campaigns.md: souls belong to
//!   whoever was there);
//! - **end**: a foe whose group has nobody left (dead, gone, out of the cutoff) stops (`target` 0); calm or dead for `RELEASE_AFTER`
//!   it is handed back (no longer a puppet).
//!
//! Every game shows the same fight: the foe's place (kNpcBatch from here), whom it fights (`target` facts) and which players are in its
//! fight (`group`, below: each game puts its own player in combat with the foe when it is), its blows (`npchit`), its death.
//!
//! Wire (ModEvents in `shieldkin.fight`, answered here, never relayed):
//!   server -> games  `on`                          the server runs fights (sent on join): a game sends its requests instead of acting
//!                    `group <npc> <ids|->`         (state, latest wins; every group again on join) the players in this foe's fight
//!   game -> server   `start <npc> <base> <target>` a request: target `p<id>` a player (the requester's `p0`), else a form
//!                    `stop <npc>`                  a request: end its fight
//!                    `kill <npc> <killer>`         a request: it dies; killer `p<id>` / `p0` the requester / `-` nobody
//!                    `spawn <base>`                a request (the world host only): a foe placed beside the requester, a NetId
//!                                                  `0xFE00xxxx` (player 0: the server's own spawns)
//!   server -> a game `shieldkin.coop soul <npc> <id>`  (event, once per player and victim) a dragon's soul for that player
use crate::simhost::SERVER_OWNER;
use sk_sim::ai::combat::{self as cai, Candidate, GroupTarget, SelectorClock};
use sk_sim::ai::fight::Runtime;
use sk_sim::cellbank::{Bank, CellKey};
use sk_sim::phys::CellWorld;
use sk_sim::features::combat::{ev, op};
use sk_sim::input::{Input, InputKind, SERVER};
use sk_sim::nav::sknav::NavData;
use sk_sim::replay::Sequencer;
use sk_sim::sim::{step, AI_EVERY, TICK_HZ};
use sk_sim::state::{flag, Entity, EntityId, Kind, State, Tick, Vec3};
use sk_sim::{NoBrain, Open, World};
use std::collections::{BTreeMap, BTreeSet};

pub const NS: &str = "shieldkin.fight";
/// kTarget's value for a player (StatePipe.h kPlayerTarget | id).
pub const PLAYER_TARGET: u32 = 0x7F00_0000;
/// A calm or dead foe is handed back this long after its fight ended (seconds of the server's running time, runclock.rs: every fights
/// call and the arenas' advance take that clock, so a stalled server pass is one arena step, not a burst of catch-up ticks).
pub const RELEASE_AFTER: f64 = 10.0;

/// (r1124, 12-29, `SK_FLYER_MET_IN_FLIGHT`, default on; 0: as before) A dragon the server flies to his landing marker starts his fight where
/// his flight meets the party: a player within his detection of HIS body, whose game has his cell loaded (the engine's detection is a
/// loaded actor's). Before, a player near the marker was enough. Whole leg 04 on 1eb2e9a3 and 5da5209e: MQ104 60 was set with the party at
/// the Western Watchtower, 5,100 from the marker, and Mirmulnir's fight started that tick at his placement 24,000 off, before his Patrol
/// 0003F515 had flown him in; no game could show him there, the fight ended ("nobody left"), and he began again at his placement, three
/// times. The party went to him in the mountains and MQ104 80-90 played with every guard 16,000 away at the tower.
pub fn met_in_flight_on() -> bool {
    std::env::var("SK_FLYER_MET_IN_FLIGHT").map_or(true, |v| v.trim() != "0") // (r1124, 12-29)
}
/// (r1124, 12-29, `SK_FLYER_WAITS_SHOWN`, default on; 0: as before) A dragon's fight that every player in its reach has said it cannot show is
/// not over: it waits, no blow on anyone (`unshown`), until a game shows him or `SHOW_WAIT` is out. Whole leg 04 on 8e25e859: his fight started
/// in a cell the games have loaded, 0.3 s after each had put its unloaded copy at his last place, one cell short of it. A game moves an unloaded
/// copy at most once in 5 s (client PuppetRules.h `kUnloadedRetry`) and says `unshown` after 3: the three words ended the fight 0.8 s before the
/// copies could move, and he began again 10 s later. The waiting is the games' own: `shown` makes a player a target again.
pub fn flyer_waits_shown_on() -> bool {
    std::env::var("SK_FLYER_WAITS_SHOWN").map_or(true, |v| v.trim() != "0") // (r1124, 12-29)
}
/// (r1124) How long, from the last game's `unshown`: the copy's next move (5 s at most) and the load of its 3D, twice over.
const SHOW_WAIT: f64 = 10.0;
/// (r1124) How long an enabled flyer's landing stand-in waits for the server's flight of him to start; none by then: the stand-in, as before.
const FLIGHT_GRACE: f64 = 3.0;
/// (r1124) Is `at` in the 5 x 5 exterior cells (uGridsToLoad) round the player at `p`?
fn in_grid(p: [f32; 3], at: [f32; 3]) -> bool {
    let cell = |v: f32| (v / 4096.0).floor() as i32;
    (cell(p[0]) - cell(at[0])).abs() <= 2 && (cell(p[1]) - cell(at[1])).abs() <= 2
}
/// How long a foe the story enabled waits for a player in reach to be taken by the server (`Fights::story_enabled`).
pub const ENABLED_WAIT: f64 = 120.0;
/// coop-combat.md section 2 (kAssistWindow): a death nobody's blow caused counts for the last player who hurt it within this (running time).
pub const ASSIST_WINDOW: f64 = 20.0;
/// The cell bank's exterior cells loaded around a fight: this many each way of the fight's cell (2: 5 x 5 cells, 20 480 units).
pub const ARENA_REACH: i32 = 2;
/// The server's own NetIds (Protocol.h MakeNetId with player 0).
pub const SERVER_NETID: u32 = 0xFE00_0000;
const MSG_SPAWN: u16 = 14;
const MSG_NPC_BATCH: u16 = 12;
/// kNpcBatch flags (net/include/sk/net/Protocol.h)
const F_DEAD: u8 = 1;
const F_COMBAT: u8 = 2;
const F_DRAWN: u8 = 4;
const F_ATTACKING: u8 = 16;
const F_ACTION: u8 = 128;
/// a player's entity in an arena: PLAYER_BASE + id (the inn region's numbering)
const PLAYER_BASE: EntityId = 1000;
const FOE_BASE: EntityId = 4000;
/// players never die in the server's fight sim: their health is their own game's (downed, bleedout: coop.rs); refilled to this every tick (a
/// player's body as the fight sees it: the preset's 100, not more: the foe's flee rule weighs its enemies' health, AI.md 19)
const PLAYER_POOL: f32 = 100.0;

/// What the fights say, for main.rs to send.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// a kNpcBatch for every game in that space (unreliable world channel)
    Batch(u32, Vec<u8>),
    /// a server fact (statepipe.rs `set_authority`): class, subject, value, space
    Fact(&'static str, u32, i32, u32),
    /// a ModEvent to every joined game: (namespace, name, payload)
    All(&'static str, &'static str, String),
    /// a ModEvent to one game
    One(u16, &'static str, &'static str, String),
    /// the set of server-driven NPCs changed: tell every game the whole list again (`shieldkin.npc server`)
    Puppets,
    /// a death the server decided: credit it once (coop.rs `kill`); killer 0 = nobody's kill
    Killed { victim: u32, base: u32, killer: u16, level: u32 },
    /// a runtime spawn (kSpawn bytes) to every game and late joiners
    Spawn(u32, Vec<u8>),
    /// (r979) a runtime spawn taken away (kDespawn), in every game and for later joiners
    Despawn(u32),
    /// a dragon's soul for one player who was there, once (main.rs: the grants ledger, `Grants::give`)
    Soul { player: u16, victim: u32 },
    /// the foe's combat state changed in the server's fight (in combat with the party, or out of it): the story's
    /// OnCombatStateChanged on its scripts and aliases (main.rs; host.rs `combat_state_changed`), as the engine sends it from the
    /// actor's combat start and stop
    Combat { form: u32, fighting: bool },
    /// (r1021) `form` is in combat with another actor of the server's, not the party (a story's StartCombat between two: `story_pair`)
    CombatWith { form: u32, with: u32 },
    /// (r1021) `form`, in such a fight, takes the party on too: the story's OnCombatStateChanged(player, 1), once
    Turned { form: u32 },
    /// (r1021) a blow in such a fight: `form` struck by the actor `by` (the story's OnHit)
    Struck { form: u32, by: u32 },
    /// (r637) a placed foe handed back calm (alive, its fight over, `release`) where the fight left it: the region that had him before
    /// the fight takes him back (main.rs: streamnpcs `give_back`), not the next game that reports him
    Calm { form: u32, space: u32, pos: [f32; 3], yaw: f32 },
    /// (r871) a visible effect of the server's AI in that space (sk-sim present.rs): every game there (present.rs, `ShieldKin.Show`)
    Show(u32, sk_sim::present::Show),
    /// (r899, SK_SERVER_COMBAT_BARKS) a combat line the fight's NPC may say now (barks.rs gates it, the talk server picks it): the
    /// subtype (sk-sim ai::barks), the player it is at (0: none / an NPC), the blow's (damage, the victim's full health) for a Hit
    Bark { npc: u32, space: u32, sub: u16, target: u16, hit: Option<(f32, f32)> },
}

/// (round 435) SK_PASS_VERIFY=1 (sk-papyrus vm.rs's switch): a kept reading is checked against a fresh one on each use.
fn pass_verify() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SK_PASS_VERIFY").is_ok_and(|v| v != "0"))
}

/// The player's NPC record (the player's base: its faction list is the player's, PlayerFaction 00000DB1 among them).
const PLAYER_NPC: u32 = 0x7;

/// What the story changed about an actor, for its hostility (`Data::hostile_live`): read from the story's model (sk-papyrus RefState's
/// factions and actor values, Model::faction_reactions) by main.rs each pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Live {
    /// faction -> rank a script set (AddToFaction 0, RemoveFromFaction -1, SetFactionRank); None: the plugin's list as it is
    pub factions: Option<BTreeMap<u32, i32>>,
    /// the Aggression a script set (SetAV / ForceAV "Aggression")
    pub aggression: Option<i32>,
    /// faction reactions scripts set (Faction.SetEnemy / SetAlly): (faction, other) -> 0 neutral, 1 enemy, 2 ally, 3 friend
    pub reactions: BTreeMap<(u32, u32), i32>,
}

/// The data the fights read, where this machine has it.
#[derive(Default)]
pub struct Data {
    /// the cell bank (exterior and interior collision): the arena's world; None: the Open world (no collision, z kept)
    pub bank: Option<std::sync::Arc<Bank>>,
    /// loadout.txt + detection.txt: a foe's Stats from its record at the party's level; None: the unarmed Nord
    pub loadout: Option<&'static sk_sim::combat::loadout::Catalog<'static>>,
    /// assault.txt: reactions (is it a foe of the players) and the runtime's assault rules
    pub assault: Option<std::sync::Arc<sk_sim::ai::assault::Catalog>>,
    /// (r952, `SK_PLACE_LOOKUPS`) that catalogue's game settings, read from it once (`sight_settings`)
    pub sight: std::sync::OnceLock<sk_sim::ai::assault::Settings>,
    /// placed actors: reference -> (base, placed position) (world.txt's ACHRs), for a foe no game has reported yet
    pub refs: BTreeMap<u32, (u32, [f32; 3])>,
    /// races.txt: NPC base -> race edid (a random dragon's soul)
    pub races: std::sync::Arc<sk_sim::races::Races>,
    /// assault.txt's NF lines: each NPC base's crime faction (0 none): a guard's, a townsperson's
    pub crime: BTreeMap<u32, u32>,
    /// (tests) no bank: the flat floor at z 0 (sk-sim phys.rs `CellWorld::flat`, 100 m across) instead of the Open world
    pub flat: bool,
    /// the whole game's navmesh (all.sknav, streamed): each arena's fighters move on the navmesh of its cells (CheckStraightPath's rays,
    /// the combat path), as the engine's do. None (or --no-fight-nav): no navmesh, the engine's no-location case (every straight path
    /// passes; a fighter walks straight at its point). grudge-ambush (batch-1118-1902): with none, the hunt's archer strafed into a
    /// rock 1400 off the road, wedged there for good (its Strafe's point never reached), and the party walked on: the hunt never ended.
    pub nav: Option<std::sync::Arc<sk_sim::nav::store::Store>>,
}

impl Data {
    /// (r952, `SK_PLACE_LOOKUPS`) The game settings the on-sight rule reads. The catalogue never changes once the server has it; they were looked
    /// up by name again for every NPC judged, twice a second: 42 % of a 43 ms pass in Whiterun.
    fn sight_settings(&self, cat: &sk_sim::ai::assault::Catalog) -> sk_sim::ai::assault::Settings {
        let read = || sk_sim::ai::assault::Settings::from_catalog(cat);
        if crate::detect::place_lookups_on() { self.sight.get_or_init(read).clone() } else { read() }
    }

    /// What this machine has (the training sim's catalog, the cell bank); `world_txt` world.txt's text if read.
    pub fn installed(world_txt: Option<&str>) -> Data {
        let bank = sk_sim::cellbank::find_bank().and_then(|d| Bank::open(&d, 64).ok()).map(std::sync::Arc::new);
        let text = crate::simhost::find_catalog("assault.txt").and_then(|p| std::fs::read_to_string(p).ok());
        let loadout = crate::simhost::loadout_catalog();
        // (r562) a "use factions" template that is a leveled list gives its entries' factions (assault.rs
        // `list_factions`): MQ106's Sahloknir is DragonFaction's, the players' enemy, so the server takes his fight (before: no
        // factions, no foe, left to the host's engine: leg 06, batch-1210-1446)
        let lists = loadout.map(|c| c.char_list_members()).unwrap_or_default();
        let assault = text.as_deref().map(|t| std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(t).with_char_lists(lists)));
        let crime = text.as_deref().map(crime_factions).unwrap_or_default();
        let nav = sk_sim::nav::sknav::find("all.sknav").and_then(|p| sk_sim::nav::store::Store::open(&p, 512).ok()).map(std::sync::Arc::new);
        Data { bank, loadout, assault, refs: world_txt.map(actor_refs).unwrap_or_default(), races: sk_sim::races::Races::installed(), crime, flat: false, nav, sight: Default::default() }
    }

    fn is_dragon(&self, base: u32) -> bool {
        self.races.npcs.get(&base).and_then(|r| self.races.races.get(r)).is_some_and(|r| r.edid.starts_with("Dragon") && !r.edid.contains("Priest"))
    }

    /// A foe of the party, as coop-combat.md 5 has it for a blow (hits.rs `foe`): not a friend or ally of the player by the faction
    /// reactions (assault.rs `npc_reaction`) and no crime faction (never a guard, a townsperson, an inn patron: a fight with one of
    /// them is a crime, the crime's own path). A wild animal's hostility is its aggression, not its reaction (a wolf is Neutral to the
    /// player and attacks on sight), so Neutral counts. Unknown (no catalog, no base): taken as one (a game's engine already turned it
    /// on a player).
    fn hostile_to_players(&self, base: u32) -> bool {
        self.hostile_live(base, &Live::default())
    }

    /// `hostile_to_players` as the story has the actor now (`live`: its factions and Aggression a script changed, faction reactions a
    /// script set). The reaction is the engine's `Character::sub_1405F7200` toward the player (assault.rs `reaction`: the relationship,
    /// then each of its factions against the player's, the player's base 00000007's list; a script's reaction before the plugin's). A
    /// script's Aggression decides by the engine's on-sight rule (assault.rs `hostile_on_sight`: 0 never, 1 an enemy, 2 neutral or enemy,
    /// 3 anyone); without one, not a friend or ally counts (a wild animal's hostility is its aggro radius, not its reaction).
    /// SF_dunShroudHearthBarrow_Phan_00072210 (nav-trap-hall-flames): `SetAV Aggression 2`, RemoveFromFaction dunPlayerAllyFaction
    /// (0005A1A4, an ally of PlayerFaction), AddToFaction dunPlayerEnemyFaction turns Wyndelius on the party: the base record alone keeps
    /// him an ally. (Before 11-24 the player was asked as 00000014, the player's reference, with no factions: every faction reaction was
    /// Neutral and the phantom and the followers counted as foes.)
    pub fn hostile_live(&self, base: u32, live: &Live) -> bool {
        if base == 0 {
            return true;
        }
        if self.crime.get(&base).is_some_and(|&c| c != 0) {
            return false;
        }
        self.attacks_on_sight(base, live, false)
    }

    /// (r609) `Fights::attacks_on_sight_known`: the engine's on-sight rule with the actor's AI data known (unknown: false).
    pub fn attacks_on_sight_known(&self, base: u32, live: &Live) -> bool {
        base != 0 && self.assault.as_ref().is_some_and(|c| c.ai_data(base).is_some()) && self.attacks_on_sight(base, live, true)
    }

    /// (mq-run round 259) The engine's on-sight rule toward the player as the story has the actor now (`hostile_live` without its
    /// crime-faction exclusion): AI.md 19.5's "V would attack X on sight", which makes a blow on it no crime (crime.rs `Blow::on_sight`).
    /// Unknown (no catalogue or AI data): true, so the judge never makes a crime of a blow it cannot read.
    pub fn attacks_on_sight(&self, base: u32, live: &Live, for_crime: bool) -> bool {
        self.attacks_on_sight_as(base, None, live, for_crime)
    }

    /// (r613) `attacks_on_sight_known` for a placed leveled actor the server rolled (`pick`: leveledpick.rs, fights.rs `picked`): its AI
    /// data and factions are the pick's where its record takes them from its leveled template (`Catalog::ai_data_with_pick`,
    /// `factions_with_pick`), its own where it does not. `pick` None: `attacks_on_sight_known`.
    pub fn attacks_on_sight_known_as(&self, base: u32, pick: Option<u32>, live: &Live) -> bool {
        base != 0 && self.assault.as_ref().is_some_and(|c| c.ai_data(base).is_some()) && self.attacks_on_sight_as(base, pick, live, true)
    }

    /// What the actor thinks of the player as the story has it now (`Character::sub_1405F7200`: the relationship, then each of its factions
    /// against the player's; a script's reaction before the plugin's).
    fn reaction_to_player(&self, cat: &sk_sim::ai::assault::Catalog, base: u32, pick: Option<u32>, live: &Live) -> sk_sim::ai::assault::Reaction {
        use sk_sim::ai::assault::{merge_reaction, relationship_reaction, Reaction};
        let s = self.sight_settings(cat);
        let record_factions = match pick {
            Some(p) => cat.factions_with_pick(base, p),
            None => cat.factions(base),
        };
        let mine: Vec<u32> = match &live.factions {
            Some(over) => {
                let mut v: Vec<u32> = record_factions.clone().into_iter().filter(|f| over.get(f).is_none_or(|&r| r >= 0)).collect();
                v.extend(over.iter().filter(|&(f, &r)| r >= 0 && !v.contains(f)).map(|(f, _)| *f).collect::<Vec<_>>());
                v
            }
            None => record_factions,
        };
        let player = cat.factions(PLAYER_NPC);
        let mut reaction = relationship_reaction(cat.relationship_value(base, PLAYER_NPC, &s), &s);
        if reaction != Reaction::Ally {
            'outer: for fa in &mine {
                for fb in &player {
                    let r = live.reactions.get(&(*fa, *fb)).map(|&c| Reaction::from_code(c as u32)).or_else(|| cat.reactions.get(&(*fa, *fb)).copied());
                    if let Some(r) = r {
                        reaction = merge_reaction(reaction, r);
                    }
                    if reaction == Reaction::Ally {
                        break 'outer;
                    }
                }
            }
        }
        reaction
    }

    /// The actor's AI data as the engine has it (after templates, the server's roll), with the Aggression a script set.
    fn ai_now(&self, base: u32, pick: Option<u32>, live: &Live) -> Option<sk_sim::ai::assault::AiData> {
        let cat = self.assault.as_ref()?;
        let mut ai = pick.map_or_else(|| cat.ai_data_resolved(base), |p| cat.ai_data_with_pick(base, p))?;
        if let Some(a) = live.aggression {
            ai.aggression = u8::try_from(a).ok()?; // -1: it attacks nobody, by any rule
        }
        Some(ai)
    }

    /// (r1004) Does the actor attack a player wherever it detects one (0x140680300: the on-sight table on its Aggression)? As
    /// `attacks_on_sight_known_as`, but a record with aggro radii is judged by the same table (a troll: Aggression 2, a neutral is enough;
    /// a wolf: 0, nobody is), its radii apart (`aggro_radii`). Only the start of the server's fights asks this; the crime judge does not.
    pub fn starts_on_sight(&self, base: u32, pick: Option<u32>, live: &Live) -> bool {
        match self.ai_now(base, pick, live).filter(|ai| ai.aggro_radius) {
            Some(ai) => self.assault.as_ref().is_some_and(|cat| Self::on_sight(ai.aggression as i32, self.reaction_to_player(cat, base, pick, live))),
            None => self.attacks_on_sight_known_as(base, pick, live),
        }
    }

    /// (r1004) The actor's AI data when its aggro radii hold against a player (0x140680230: the record's flag, a radius over 0, and the
    /// on-sight table FORCED, that is anyone but an ally or a friend, whatever its Aggression from 0 up). None: they do not.
    pub fn aggro_radii(&self, base: u32, pick: Option<u32>, live: &Live) -> Option<sk_sim::ai::assault::AiData> {
        let ai = self.ai_now(base, pick, live).filter(|ai| ai.aggro_radius && ai.attack.max(ai.warn_attack).max(ai.warn) > 0)?;
        (!self.reaction_to_player(self.assault.as_ref()?, base, pick, live).is_friendly()).then_some(ai)
    }

    fn attacks_on_sight_as(&self, base: u32, pick: Option<u32>, live: &Live, for_crime: bool) -> bool {
        use sk_sim::ai::assault::{hostile_on_sight, OnSight, Reaction, SightMode};
        if base == 0 {
            return true;
        }
        let Some(cat) = self.assault.as_ref().filter(|c| c.ai_data(base).is_some()) else { return true };
        let reaction = self.reaction_to_player(cat, base, pick, live);
        match live.aggression {
            Some(aggression) => hostile_on_sight(
                &OnSight {
                    aggression,
                    mode: SightMode::Normal,
                    same_actor: false,
                    has_master: false,
                    target_in_combat: false,
                    target_is_child: false,
                    target_fights_master_or_me: false,
                    target_has_master: false,
                    target_is_player: true,
                    me_teammate: false,
                    me_guard: false,
                    me_hit_by_player_flag: false,
                    me_flags_10800: false,
                    me_attacks_player_on_sight: false,
                    me_hostile_to_player_faction: false,
                    player_flag_13a: false,
                    player_flag_25a_bit6: false,
                    target_flag_bit15: false,
                    reaction,
                    target_attacking_me: false,
                    target_aggression: 0,
                },
                None,
            ),
            // no script set its Aggression: the record's (after templates) decides by the same on-sight rule, unless the record has
            // the aggro radius behaviour (a wolf, a bear: Unaggressive by its record, it attacks what comes inside its radius), where
            // not a friend or ally counts. An Unaggressive NPC without one (the carriage driver 000654E1, base 000654E5: Aggression 0,
            // Neutral to the player) never attacks on sight: its owner's engine had it fighting the dragon (b5125fda leg 0), and the
            // old rule (not a friend counts) made it the server's fight on Bjorn (333 blows) through the keep.
            None => match pick.map_or_else(|| cat.ai_data_resolved(base), |p| cat.ai_data_with_pick(base, p)) {
                Some(ai) if !ai.aggro_radius => Self::on_sight(ai.aggression as i32, reaction),
                // (round 259, `for_crime`) a record whose AI data the catalogue cannot resolve (a leveled-list template: Riften Guard
                // 0010D157 -> 00045854 -> 0001FC63 -> LVLN 000E7B2D) is no foe on that ground alone: an enemy reaction attacks on
                // sight at any Aggression >= 1, a neutral one (a guard to a lawful player) needs 2, which no guard has. OPEN: the
                // leveled pick's own AIDT. (Before, the fights' "not a friend counts" made every such guard's blow no crime.)
                _ if for_crime => reaction == Reaction::Enemy,
                _ => !reaction.is_friendly(),
            },
        }
    }

    /// (r1027, fightjoins.rs) What `me` is (its AI data, after templates and the server's roll, with a script's Aggression) and what it
    /// thinks of `other` (the engine's `sub_1405F7200` between two NPCs, as `npc_attacks_on_sight`, with each one's leveled pick). None: no
    /// AI data for `me` (nothing is decided on a guess). Each: (its record, the server's roll for a placed leveled actor, the story's changes).
    pub fn npc_view(&self, me: (u32, Option<u32>, &Live), other: (u32, Option<u32>, &Live)) -> Option<(sk_sim::ai::assault::AiData, sk_sim::ai::assault::Reaction)> {
        use sk_sim::ai::assault::{merge_reaction, relationship_reaction, Reaction};
        let cat = self.assault.as_ref()?;
        let ai = self.ai_now(me.0, me.1, me.2)?;
        let s = self.sight_settings(cat);
        let factions = |(base, pick, live): (u32, Option<u32>, &Live)| -> Vec<u32> {
            let mut v = pick.map_or_else(|| cat.factions(base), |p| cat.factions_with_pick(base, p));
            if let Some(over) = &live.factions {
                v.retain(|f| over.get(f).is_none_or(|&r| r >= 0));
                let new: Vec<u32> = over.iter().filter(|&(f, &r)| r >= 0 && !v.contains(f)).map(|(f, _)| *f).collect();
                v.extend(new);
            }
            v
        };
        let (mine, theirs) = (factions(me), factions(other));
        let mut reaction = relationship_reaction(cat.relationship_value(me.0, other.0, &s), &s);
        for fa in &mine {
            for fb in &theirs {
                if reaction == Reaction::Ally {
                    return Some((ai, reaction));
                }
                if let Some(r) = me.2.reactions.get(&(*fa, *fb)).map(|&c| Reaction::from_code(c as u32)).or_else(|| cat.reactions.get(&(*fa, *fb)).copied()) {
                    reaction = merge_reaction(reaction, r);
                }
            }
        }
        Some((ai, reaction))
    }

    /// (r1027) The same toward a player.
    pub fn player_view(&self, me: (u32, Option<u32>, &Live)) -> Option<(sk_sim::ai::assault::AiData, sk_sim::ai::assault::Reaction)> {
        Some((self.ai_now(me.0, me.1, me.2)?, self.reaction_to_player(self.assault.as_ref()?, me.0, me.1, me.2)))
    }

    /// (mq-run round 295) The engine's on-sight rule between two NPCs (AI.md 19.2 / 19.3: `Character::sub_1405E7610` with the target
    /// not the player): would `me` (its base, as the story has it, `me_live`) attack `other` on sight? The reaction is the engine's
    /// `sub_1405F7200` between them (the relationship, then each faction of `me` against each of `other`'s; a script's reaction before
    /// the plugin's), and its Aggression (a script's, else the record's after templates) decides by the same rule as toward the player
    /// (0 never, 1 an enemy, 2 neutral or enemy, 3 anyone); a record with the aggro-radius behaviour (a wolf) attacks what is not a
    /// friend or ally. None: no AI data for one of them (no fight is taken on a guess). C00GiantAttack's giant (base 000C97D1, Aggression
    /// 1, faction 000C97DE) and the Companions (Aggression 1, CrimeFactionWhiterun 00048362): 000C97DE and 00048362 are enemies both
    /// ways (FR lines), so each attacks the other on sight; no script starts that fight, the quest enables the giant beside the farm.
    pub fn npc_attacks_on_sight(&self, me: u32, me_live: &Live, other: u32, other_live: &Live) -> Option<bool> {
        use sk_sim::ai::assault::{merge_reaction, relationship_reaction, Reaction, Settings};
        let cat = self.assault.as_ref()?;
        let ai = cat.ai_data_resolved(me)?;
        cat.ai_data(other)?;
        let s = self.sight_settings(cat);
        let factions = |base: u32, live: &Live| -> Vec<u32> {
            match &live.factions {
                Some(over) => {
                    let mut v: Vec<u32> = cat.factions(base).into_iter().filter(|f| over.get(f).is_none_or(|&r| r >= 0)).collect();
                    v.extend(over.iter().filter(|&(f, &r)| r >= 0 && !v.contains(f)).map(|(f, _)| *f).collect::<Vec<_>>());
                    v
                }
                None => cat.factions(base),
            }
        };
        let (mine, theirs) = (factions(me, me_live), factions(other, other_live));
        let mut reaction = relationship_reaction(cat.relationship_value(me, other, &s), &s);
        if reaction != Reaction::Ally {
            'outer: for fa in &mine {
                for fb in &theirs {
                    let r = me_live.reactions.get(&(*fa, *fb)).map(|&c| Reaction::from_code(c as u32)).or_else(|| cat.reactions.get(&(*fa, *fb)).copied());
                    if let Some(r) = r {
                        reaction = merge_reaction(reaction, r);
                    }
                    if reaction == Reaction::Ally {
                        break 'outer;
                    }
                }
            }
        }
        Some(match me_live.aggression {
            Some(a) => Self::on_sight_npc(a, reaction),
            None if ai.aggro_radius => !reaction.is_friendly(),
            None => Self::on_sight_npc(ai.aggression as i32, reaction),
        })
    }

    /// `on_sight` with the target not the player (an NPC): the same rule, `target_is_player` false.
    pub fn on_sight_npc(aggression: i32, reaction: sk_sim::ai::assault::Reaction) -> bool {
        use sk_sim::ai::assault::{hostile_on_sight, OnSight, SightMode};
        hostile_on_sight(
            &OnSight {
                aggression,
                mode: SightMode::Normal,
                same_actor: false,
                has_master: false,
                target_in_combat: false,
                target_is_child: false,
                target_fights_master_or_me: false,
                target_has_master: false,
                target_is_player: false,
                me_teammate: false,
                me_guard: false,
                me_hit_by_player_flag: false,
                me_flags_10800: false,
                me_attacks_player_on_sight: false,
                me_hostile_to_player_faction: false,
                player_flag_13a: false,
                player_flag_25a_bit6: false,
                target_flag_bit15: false,
                reaction,
                target_attacking_me: false,
                target_aggression: 0,
            },
            None,
        )
    }

    /// The engine's on-sight rule (assault.rs `hostile_on_sight`, not forced) toward the player for an actor of `aggression` whose
    /// reaction to the player is `reaction`: 0 never (only an enemy with the player's bit 15), 1 an enemy, 2 neutral or enemy, 3 anyone.
    fn on_sight(aggression: i32, reaction: sk_sim::ai::assault::Reaction) -> bool {
        use sk_sim::ai::assault::{hostile_on_sight, OnSight, SightMode};
        hostile_on_sight(
            &OnSight {
                aggression,
                mode: SightMode::Normal,
                same_actor: false,
                has_master: false,
                target_in_combat: false,
                target_is_child: false,
                target_fights_master_or_me: false,
                target_has_master: false,
                target_is_player: true,
                me_teammate: false,
                me_guard: false,
                me_hit_by_player_flag: false,
                me_flags_10800: false,
                me_attacks_player_on_sight: false,
                me_hostile_to_player_faction: false,
                player_flag_13a: false,
                player_flag_25a_bit6: false,
                target_flag_bit15: false,
                reaction,
                target_attacking_me: false,
                target_aggression: 0,
            },
            None,
        )
    }
}

/// assault.txt's `NF <base> crime=<faction> factions=...` lines: base -> its crime faction.
pub fn crime_factions(text: &str) -> BTreeMap<u32, u32> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            (w.next()? == "NF").then_some(())?;
            let base = u32::from_str_radix(w.next()?, 16).ok()?;
            let crime = w.find_map(|x| x.strip_prefix("crime="))?;
            Some((base, u32::from_str_radix(crime, 16).ok()?))
        })
        .collect()
}

/// world.txt's placed actors: `T <form> ACHR` lines name them, `R <form> <base> <cell> x y z ...` place them.
pub fn actor_refs(text: &str) -> BTreeMap<u32, (u32, [f32; 3])> {
    let mut achr = BTreeSet::new();
    for l in text.lines() {
        if let Some(r) = l.strip_prefix("T ").filter(|r| r.ends_with(" ACHR")) {
            if let Ok(f) = u32::from_str_radix(&r[..r.len() - 5], 16) {
                achr.insert(f);
            }
        }
    }
    let mut out = BTreeMap::new();
    for l in text.lines() {
        let Some(r) = l.strip_prefix("R ") else { continue };
        let w: Vec<&str> = r.split(' ').collect();
        if w.len() < 6 {
            continue;
        }
        let Ok(f) = u32::from_str_radix(w[0], 16) else { continue };
        if !achr.contains(&f) {
            continue;
        }
        let (Ok(b), Ok(x), Ok(y), Ok(z)) = (u32::from_str_radix(w[1], 16), w[3].parse::<f32>(), w[4].parse::<f32>(), w[5].parse::<f32>()) else { continue };
        out.insert(f, (b, [x, y, z]));
    }
    out
}

#[derive(Debug, Clone)]
struct Foe {
    space: u32,
    /// the players a request set it on (Papyrus `StartCombat` on a player), and until when: in its fight however far they are (the
    /// engine's StartCombat sends it after them from any distance; 11-09, the leave scene's wolves 6400 units from the party ended their
    /// fight at once by the detection cutoff)
    pursue: BTreeMap<u16, f64>,
    /// where it last stood on the arena's ground: a foe that falls FALL_LIMIT below it is put back (fall guard, `tick`)
    ground: [f32; 3],
    entity: EntityId,
    base: u32,
    /// in a fight (started, not stopped, alive)
    fighting: bool,
    clock: SelectorClock,
    group: Vec<u16>,
    /// when its fight ended (or it died): handed back RELEASE_AFTER later
    calm_since: Option<f64>,
    unshown_since: Option<f64>, // (r1124, `flyer_waits_shown_on`) since when no game of its fight can show it (None: one can)
    dead: bool,
    /// who killed it (the player credited, 0 nobody's kill): the story's OnDeath names the player (main.rs `Story::died`)
    killer: u16,
    last_blow: Option<(u16, f64)>,
    dragon: bool,
    /// kNpcAction's toggle (one attack played per change) and the swing in flight until this tick
    action: bool,
    swing_until: Tick,
    /// (r996) that swing is a bow's draw, told as a show (SK_FIGHT_DRAW_SHOW): the stream does not call it a melee swing
    drawing: bool,
    /// (r996) the bow and the ammo of its kit, as it was adopted (present.rs `Arms`)
    arms: crate::present::Arms,
    /// its whole health as the server has it (the record's x the party's scale), taken at its first blow: `hp` is told as a fraction
    /// of it (every game's copy has its own maximum)
    full: f32,
    /// a dragon that can't walk to its target (the wedge, `tick`): since when it has made no headway, and where it stood then
    stuck: Option<(f64, [f32; 3])>,
    /// a dragon's flight over what it can't walk: (from, to, start, end) in arena seconds
    hop: Option<([f32; 3], [f32; 3], f64, f64)>,
    /// (r934, SK_DRAGON_AIR_FIGHT) its flying fight (airfight.rs): where it has him while he is in the air, and when he may leave the ground
    air: Option<crate::airfight::Air>,
    /// (r936, SK_DRAGON_BREATH) its voice: the breath it shouts from the air; what the flame has dealt each player since the last blow told
    breath: Option<crate::airfight::Shouter>,
    burns: BTreeMap<u16, (f32, f64)>,
    /// its fight ended by the cutoff alone (nobody of its group left in reach; not the story's StopCombat, not a death): a player of its
    /// space back in reach starts it again (`regain`)
    lost: bool,
    // A placed interior foe the story brought into this encounter. Cleared on explicit stop.
    ambush: bool,
    /// (r489, `wait_players`) a player has been in this fight's group since it last started: until then a fight with nobody in reach
    /// stands armed instead of ending "nobody left" (a restore's StartCombat runs before any game has joined; leg 00k, build 396)
    met: bool,
    /// on the party's side (`take_ally`): an NPC that is no foe of the players, fighting a foe of the server's beside them (a quest's
    /// Companions on C00GiantAttack's giant). It fights the foes only, never a player, and never dies here (`kill`: it falls)
    ally: bool,
    /// (r855) a predator's prey (`take_hunt`): on the other side of its hunter, as an ally is, but it dies
    prey: bool,
    /// (r1021, `story_pair`) the actor a script's StartCombat set it on, or that was set on it: neither is the party's fight until it sees
    /// a player (main.rs `tick_story_pairs`) or a player strikes it
    pair: Option<u32>,
    /// (mq-run round 257, crime.rs) a crime's response: the players it fights, the thieves alone (empty: the party's fight, as
    /// before). Its group, its target and its regain take no other player: the guards go for the thief on every screen, never a mate.
    only: BTreeSet<u16>,
    /// (r1027, fightjoins.rs) it came into this fight by the server's own joining rule: its foe is looked for in its detection's reach
    joined: bool,
    /// (r1027) struck down in this fight and kept (`keep_down`): it joins no fight again until the server has let it go
    fell: bool,
}

impl Foe {
    /// (r1027) A crime's response: its fight is on its thieves alone.
    fn on_thieves(&self) -> bool {
        self.only.iter().any(|&p| p != NO_PLAYER)
    }

    /// How far a player may be and still be in its fight: `r`, the ground's detection distance; (r936) a dragon in the air has the engine's
    /// for a flyer (detection::max_distance: x 3), as when it began: he orbits at 4000 and his passes go further, so the ground's 5250
    /// ended a fight he was still flying.
    fn reach(&self, r: f32) -> f32 {
        let s = &sk_sim::ai::detection::ENGINE;
        if self.air.as_ref().is_some_and(|a| a.airborne()) { r * sk_sim::ai::detection::max_distance(true, true, s) / sk_sim::ai::detection::max_distance(true, false, s) } else { r }
    }
}

struct Arena {
    space: u32,
    state: State,
    world: Box<dyn World>,
    rt: Runtime,
    seq: Sequencer,
    pending: BTreeMap<(Tick, u64), Input>,
    /// seconds since the server started at this arena's tick 0
    t0: f64,
    exterior: bool,
    players: BTreeMap<u16, EntityId>,
    next_foe: EntityId,
    /// each foe reference's base: the runtime reads the assault data (confidence, aggression, factions) by the base
    bases: BTreeMap<u32, u32>,
    /// (an exterior from the bank) the grid cells whose collision the world holds: a foe taken in outside them widens it (`cover`)
    cells: BTreeSet<(i32, i32)>,
    /// the navmesh of the same cells (an interior: its cell's), `Data::nav`; None: no navmesh
    nav: Option<NavData>,
    /// (r489) the placed references of the cells whose collision the world holds (ascending, once each): what `placed_refs` asks the
    /// story about (createdfoes.rs `held_open`)
    placed: Vec<u32>,
    /// (r970, SK_FIGHT_DOORS) its swinging doors and who may open them (fightdoors.rs)
    doors: crate::fightdoors::FightDoors,
    /// (r990, SK_GROUND_OFF_TICK) its first collision is still being built: its clock stands, nobody in it moves or strikes
    waits: bool,
    /// (r990) fighters taken where its collision was not in yet, put on the ground once it is; with a spot asked beside a point
    /// (`spot_by`: the point and its rings), that spot is chosen then too
    unsettled: BTreeMap<u32, Option<([f32; 3], &'static [f32])>>,
    /// (r990) the players' blows and shouts on those who stand waiting (who, whom, damage, a shout's stagger and push): they land after
    /// the arena's first step, which fills each fighter's health from its record; before it they would be healed away
    later: Vec<(u16, u32, f32, Option<(f32, f32)>)>,
}

impl Arena {
    /// (r970, SK_FIGHT_DOORS) The swinging doors of `cells`, whose collision the arena holds now (`nav`: the load doors, not swinging).
    fn seat_doors(&mut self, cells: &[std::sync::Arc<sk_sim::cellbank::CellData>], nav: Option<&sk_sim::nav::store::Store>) {
        if crate::fightdoors::fight_doors_on() {
            self.doors.doors.seat(&mut self.state, cells.iter().flat_map(|c| &c.doors), |f| nav.is_some_and(|n| n.doors.contains_key(&f)));
        }
    }
}

/// The navmesh an arena's fighters move on: the meshes of its exterior grid cells (or of its interior cell), as one set the fight
/// runtime asks with the arena's space (`worlds` names the space as its own world, so a point's meshes are its grid cell's).
fn arena_nav(store: Option<&sk_sim::nav::store::Store>, space: u32, exterior: bool, cells: &BTreeSet<(i32, i32)>) -> Option<NavData> {
    let store = store?;
    let forms: Vec<u32> = if exterior {
        cells.iter().flat_map(|&(x, y)| store.of_grid(space, x as i16, y as i16).iter().copied()).collect()
    } else {
        store.of_cell(space).to_vec()
    };
    if forms.is_empty() {
        return None;
    }
    let mut worlds = BTreeMap::new();
    if exterior {
        worlds.insert(space, space);
    }
    Some(NavData { set: store.set_of(&forms), infos: BTreeMap::new(), doors: BTreeMap::new(), worlds })
}

/// (r1125, 12-29, `SK_DROP_LINKS`, default on; `0` off: as before) A fighter steps off a ledge deeper than phys.rs `DROP_LIMIT` (300) where the
/// navmesh itself leads down (a type-2 link, nav/drops.rs), no deeper than that link's lower side; everywhere else the limit stands. Origin:
/// whole leg 06 on 5da5209e (batch-1229-1213): the frost troll 000BFC44 over the 7000 Steps set out for the party 670 below, over the link
/// 000F4C05 -> 000F4C03, and was held at the lip for the rest of the leg while the bots began the fight some 250 times.
pub fn drop_links_on() -> bool {
    #[cfg(test)]
    if let Some(v) = DROP_LINKS_SET.get() {
        return v;
    }
    // (r1125, 12-29) SK_DROP_LINKS: default on; leg 06's frost troll 000BFC44 held at the lip of his ledge (batch-1229-1213)
    std::env::var("SK_DROP_LINKS").map_or(true, |v| v != "0")
}
#[cfg(test)]
thread_local! {
    static DROP_LINKS_SET: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn placed_of(cells: &[std::sync::Arc<sk_sim::cellbank::CellData>]) -> Vec<u32> {
    let mut v: Vec<u32> = cells.iter().flat_map(|c| c.placed.iter().map(|p| p.form)).collect();
    v.sort_unstable();
    v.dedup();
    v
}

impl Arena {
    /// (r1125, `SK_DROP_LINKS`) The navmesh's ways down, told to the collision world: after either is new.
    fn seat_drops(&mut self) {
        let links = self.nav.as_ref().filter(|_| drop_links_on()).map_or_else(Vec::new, |n| sk_sim::nav::drops::of(&n.set));
        self.world.set_drop_links(links);
    }
    /// Where a fighter placed at `placed` stands on the arena's ground.
    fn stand_on(&mut self, entry_floor: bool, placed: [f32; 3]) -> [f32; 3] {
        let high = ground_at(self.world.as_mut(), placed).or_else(|| ground_far_below(self.world.as_mut(), placed)).unwrap_or(placed);
        if entry_floor && !self.exterior {
            self.nav.as_ref().and_then(|nav| interior_entry_floor(self.world.as_mut(), nav, self.space, placed, high)).unwrap_or(high)
        } else {
            high
        }
    }
    fn stamp(&mut self, kind: InputKind) {
        let i = self.seq.stamp(self.state.tick, None, SERVER, kind);
        self.pending.insert((i.tick, i.seq), i);
    }
    fn secs(&self) -> f64 {
        self.t0 + self.state.tick as f64 / TICK_HZ as f64
    }
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub started: u64,
    pub ended: u64,
    pub bites: u64,
    /// (r936) of those, a dragon's breath from the air (`dragon_breaths`)
    pub burns: u64,
    pub blows: u64,
    pub kills: u64,
    pub souls: u64,
    pub refused: u64,
    pub kept: u64,
    /// (round 87) story NPCs' fights on players that a game's own engine began and the server had not, stopped there (`own`)
    pub own_stopped: u64,
}

pub struct Fights {
    /// (r990, SK_GROUND_OFF_TICK) the live server's builds of the arenas' collision; not live: built in place
    grounds: crate::groundbuilds::Grounds,
    /// (r990) exterior cells a widening arena still wants, and the set whose build is under way, by space
    widen: BTreeMap<u32, BTreeSet<(i32, i32)>>,
    widening: BTreeMap<u32, BTreeSet<(i32, i32)>>,
    pub on: bool,
    data: Data,
    arenas: BTreeMap<u32, Arena>,
    foes: BTreeMap<u32, Foe>,
    poses: BTreeMap<u16, (u32, [f32; 3])>,
    told_target: BTreeMap<u32, i32>,
    /// (r979, summons.rs) the players' conjured creatures: their foe's form -> whose, until when
    summons: BTreeMap<u32, crate::summons::Summon>,
    /// (r887, SK_FIGHT_PLAYER_KIT) each player's own fighter (`set_player_kit`)
    player_kits: BTreeMap<u16, sk_sim::combat::Stats>,
    /// (r882, `SK_SERVER_HOSTILE_FACTS`, default on, =0 off; r880 category 7) a crime's response told as the pipeline's `hostile` fact:
    /// the thief it fights (`only`'s lowest player), 0 calm. Out::Fact("hostile", form, thief, space): main.rs ledgers it as value 1
    /// with the thief as its causer (value 0 when calm), so every game holds the server's word, never a game's report (StatePipeCombat's
    /// report half is gone from the client). (r906) =0 stops only the server's own telling and brings back the old `hostile` rule; a
    /// game's `target` is refused either way (main.rs on_state: no report of a target starts a fight)
    told_hostile: BTreeMap<u32, i32>,
    hostile_facts: bool,
    told_group: BTreeMap<u32, Vec<u16>>,
    /// (r1086, SK_PLACE_AT_STAMP) each arena's foes a tick before its next batch (stampplace.rs)
    at_stamp: BTreeMap<u32, crate::stampplace::AtStamp>,
    souls: BTreeSet<(u32, u16)>,
    /// references the authority disabled (a script's Disable, the gym's `disable` fixture): never fought, never a puppet here
    disabled: BTreeSet<u32>,
    /// (r1040, the gym's `hold near` fixture alone; empty on every real server) held out of the fight until this server restarts (`hold_near`)
    held_out: BTreeSet<u32>,
    /// foes that died in the server's fight: never taken in again once handed back. mq-run round 66 (batch-1128-0113,
    /// travel-far-ivarstead): Bandit 00097D99 died by Freya's blows, was handed back dead, and the story's turn (`story_turned`, its
    /// factions as the scripts left them) found it no longer among the foes and took it in again from its record: full health at
    /// its last place, alive in every game while the ledger said dead (the 66 s death desync of 00097D98/99/9A, killed twice)
    /// (r939) who killed one that died outside the fights (`died_outside`)
    killers: BTreeMap<u32, u16>,
    fallen: BTreeSet<u32>,
    /// a runtime-spawned actor's base by its NetId (main.rs `note_spawn`, from its kSpawn): a spawn is in no placed-reference table,
    /// and a foe taken in with base 0 has no AI data, so confidence 0, and flees the party at once. grudge-ambush (batch-1117-1224):
    /// the hunting party (EncBandit bases, confidence 4) was adopted as 'base 00000000 ... the unarmed Nord' and all three ran
    /// 1200 units away from the party the moment their fight began; the hunt never ended.
    spawn_bases: BTreeMap<u32, u32>,
    hit_id: u32,
    spawns: u16,
    /// the party's enemy multipliers (coop.rs `scale_for`): health, damage
    pub scale: (f64, f64),
    /// the party's effective level (coop-combat.md 4b) for a foe's leveled record
    pub party_level: u32,
    /// (mq-run round 130) placed leveled actors the server rolled (leveledpick.rs, the ledger's `lvl` facts): reference -> the NPC_ it is
    /// on every screen. A foe taken into the fights is that NPC_ (its loadout, race and AI data), not its own roll of the list.
    pub picked: BTreeMap<u32, u32>,
    pub stats: Stats,
    /// the living members of a hunting party under way (grudges.rs `hunters`, set by main.rs each pass): a hunter hunts the party, so
    /// its fight takes in every player in its space however far (no detection cutoff, no stand-down while one is there). grudge-ambush
    /// (batch-1118-0922): the archer fell behind the party walking on, was stood down at the 5250 cutoff ("handed back calm"), and the
    /// hunt, which ends only with its squad dead (coop-balance.md 12 C: "the squad ends when all are dead, or after 15 minutes"), never did.
    pub hunters: BTreeSet<u32>,
    /// the arenas' navmesh (`Data::nav`); --no-fight-nav turns it off (the emergency switch: fighters walk straight, as before 11-18)
    pub nav_on: bool,
    /// the wedge guard and a dragon's navmesh-free strike (HOP_*; server --no-fight-hop turns both off)
    pub hop_on: bool,
    /// a requested spawn stands where it can walk to the requester (`spawn_spot`; server --no-spawn-reach: SPAWN_OFF north, as before)
    pub spawn_reach: bool,
    /// a foe the story enables is the server's from its enable (`story_enabled`; server --no-fight-take-enabled turns it off)
    pub take_enabled: bool,
    hold_enabled: bool,
    /// foes the story enabled with no player in reach yet: until when the server still takes one when a player comes (`advance`)
    enabled_pending: BTreeMap<u32, (f64, u32, [f32; 3])>,
    /// (mq-run round 172) placed actors the story set on the players (`take_story_combat`: Papyrus StartCombat on the player) whose fight
    /// the story has not ended: the server's until the story's StopCombat or their death, never handed back calm (`release`). No game
    /// owns them to take them back (nobody reports MQ206's Alduin), and the engine's StartCombat holds its combat until StopCombat; a
    /// party that steps out of the cutoff for RELEASE_AFTER only stands the fight down (`lost`), and it starts again when a player is
    /// back in reach (`regain`). Leg 11 (round 167's re-run): Alduin's fight stood down after Dragonrend, was handed back calm 10 s
    /// later, and the party's blows were then nobody's: no bleedout, MQ206 200/220/240 lost. `story_hold` false: the old hand-back.
    story_held: BTreeSet<u32>,
    /// server --no-story-fight-hold (`SK_STORY_FIGHT_HOLD=0` in the replay): `story_held` not kept (the old hand-back)
    pub story_hold: bool,
    /// (r489) server --no-fight-wait-players / SK_FIGHT_WAIT_PLAYERS=0: a fight no player has come into yet ends "nobody left" at its
    /// first AI tick (the old rule); on: it stands armed until a player is in reach (`Foe::met`)
    pub wait_players: bool,
    /// (r1068, 12-26) `SK_FIGHT_MET_AT_START` (default on; 0: off, as before): a fight started on a player who stands in its space has met one.
    /// `wait_players` is for a fight nobody has joined yet (a restore's StartCombat). A fight's first AI tick waits for its arena, built off
    /// the tick; when the player it started on had left by then (a load door), it had met nobody, so it stood armed for good, with no
    /// target and no end, and the players still there could not have it. Mirmulnir, the gauntlet's stall-mq104-70 at 469: started on #3, who
    /// went inside 0.5 s later; he hung 22,909 units from #1 at the watchtower for 250 s, her blows refused as out of reach.
    pub met_at_start: bool,
    /// (r489, `set_open_two_state`) the two-state activators the server holds open (its state pipeline's `act2` facts at 1): every arena's
    /// world sees through them (World::set_sight_open). Sorted. SK_FIGHT_SIGHT_ACT2=0: never set (the bank's placed pose, a gate down)
    sight_open: Vec<(u32, bool)>,
    pub sight_act2: bool,
    /// (r489) the sim's STAND-IN `Runtime::clear_advance` (sk-sim ai/fight.rs): an NPC within its advance radius with no clear line to its
    /// target for 1 s advances on along the navmesh until it has one. Set before an arena is built. SK_FIGHT_CLEAR_ADVANCE=0: off (it stands)
    pub clear_advance: bool,
    /// (r775) `Runtime::set_path_probe` (sk-sim ai/fight.rs): the combat paths get the arena's collision for the engine's close-point
    /// search, so a foe whose start or target is off the navmesh still has a path (a foe off the navmesh on a ledge's lip above the
    /// party stood there for good). Set before an arena is built. SK_FIGHT_PATH_PROBE: on by default since batch 450 (=0 off)
    pub path_probe: bool,
    /// (r810, 12-17) SK_FIGHT_SPAWN_HOLD=1 (default off): a foe the server spawns (`!fight spawn`, `story_spawn`) stands at its spawn, its
    /// sim decisions dropped, for SPAWN_SHOW_HOLD from its kSpawn; its fight is on meanwhile (target, group and combat flags as before).
    /// Every game holds a new copy where its spawn put it through the copy's settle (2.0 s) before it writes the server's place, and the
    /// foe ran from its first tick: each copy stood 2 s at the spawn, then jumped 150-450 units in a frame, in all three games at once
    /// (fight-armed-bandit, 21 of 23 replays: c5c86fd7's wolf FE00E781 452 at +2.0 s). Held, every screen shows it stand, then run.
    pub spawn_hold: bool,
    /// (r999, 12-24) SK_FIGHT_FILL_AT_START (default on): a fighter has its record's kit and health, times the party's multiplier, from
    /// the moment its fight's entry is made (`adopt`). `0`: the old rule, its `op::Fighter` fills them at the arena's next step, and until
    /// then it is an unarmed Nord of 100 health: a player's blows came off that 100 (and killed on it: r997a-r939, 35 + 42 + 84), without
    /// its armour (84.0 for 66.8), and were forgotten when the record filled (r997b-r967: "71.7 left", then "542.2 left").
    pub fill_at_start: bool,
    /// (r903, 12-21, `SK_FIGHT_SPAWN_HOSTLESS`; main.rs sets it on a gym server only: `--gym-fixture`, default on, =0 off) a `spawn`
    /// request is granted to any joined player while NO world host is elected. The request was the world host's alone, so a hostless
    /// world could spawn nothing: build 457's probe p895-server-damage-melee-h (SK_GYM_HOSTLESS=1, batch-1221-0437/3ce5b12c-2) asked
    /// for its three wolves from a game that is no host, got none (`dead:FE00E791=None` in every game: no such reference; nobody aimed
    /// at a wolf once), and its fights never began. The fixture needed the host, not the server's fight. Never on a real server (off
    /// without the gym's fixture file), and with a host elected the rule is the old one.
    pub spawn_hostless: bool,
    /// (r810) the server's spawns standing at their spawn (`spawn_hold`): until when (server seconds)
    spawn_held: BTreeMap<u32, f64>,
    entry_floor: bool,
    /// story NPCs the server never lets die (main.rs sets it each pass: a crime faction and a running quest's alias holds it, the same
    /// test as statepipe `story_keeps`): its death in a fight, by the sim's blow or a game's `kill` request, is a fall, not a death
    /// (`keep_down`). box/main de4b6c0a's story-npc-kept: Gerdur died by "#2's request" (a game's lethal blow, ragdoll-8's kNoDamage
    /// path), a server death the pipeline's refusal of a reported death never saw.
    pub kept: BTreeSet<u32>,
    /// The kept story NPCs struck down since the server last took them (`keep_down`; main.rs gives each to the story as its bleedout,
    /// Story::bled_out, which IsBleedingOut reads: mq-run round 99, MQ206's Alduin)
    pub downed: Vec<u32>,
    /// (mq-run round 103) the story's StartCombat on the player on a placed actor is the server's fight (`story_combat`; server
    /// --no-story-placed-foes turns it off: such a fight is the server's only once a game reports it, `on_owner_combat`)
    pub take_placed: bool,
    /// placed actors the story set on the players that the server has not taken yet (`take_story_combat`: no player in its space yet,
    /// or a flyer still in the air), with when the story asked
    placed_pending: BTreeMap<u32, f64>,
    /// a flyer's forced landing marker as the story set it (`Actor.SetForcedLandingMarker`, `note_landing`): where a grounded flyer comes down
    landings: BTreeMap<u32, u32>,
    /// (mq-run round 114) a flyer the story lands itself (`story_lands`) is taken by `take_story_combat` alone, at its landing; server
    /// --no-story-landing-wait turns it off (any path takes it, grounded at once under its flight placement, as before)
    pub landing_wait: bool,
    /// (r742) the story actors' puppets on the ground as the story left them: raised from its restraint (storyactors `raised`) and
    /// flown by no server flight now (main.rs and the leg replay set it each pass from `StoryActors::foe_bodies`)
    held_ground: BTreeSet<u32>,
    /// (r1124, SK_FLYER_MET_IN_FLIGHT) the flyers the server flies out of combat (`set_server_flown`): (all it may fly, those on a flight now)
    server_flown: (BTreeSet<u32>, BTreeSet<u32>),
    /// (r1124) when `engage_landing_flyers` first found one of them with no flight yet: the landing stand-in waits `FLIGHT_GRACE` for it
    flight_awaited: BTreeMap<u32, f64>,
    /// (r934) dragons in the air fight the story grounded, and each one's forced landing marker's place (`fly_dragons`)
    story_grounded: BTreeSet<u32>,
    air_markers: BTreeMap<u32, [f32; 3]>,
    /// The server takes the whole fight, both sides (`take_ally`; server --no-fight-allies is the off-switch). An NPC that is no foe of
    /// the players and that its owner's engine has in combat beside a foe the server fights is that fight's: the server simulates it on
    /// the party's side, every game shows it as a puppet, and its blows land on the foe in the server's sim. mq-run round 72 found
    /// C00GiantAttack's giant 000C97D2 (878 health) the server's while the Companions (0001A693, 0001A697, 0001A6D8) fought it in their
    /// owner's engine: their blows were visual only in every game, so only the bots' fists could end it (travel-far-ivarstead, 11
    /// minutes). Round 72 then left the giant to its owner's engine (a quest alias in its owner's combat not adopted): one game the
    /// authority of a shared fight, and the story's enable took it anyway (round 77, fight-pelagia-giant on 9b8f8a15, batch-1128-1431:
    /// `the story enabled it ... the server's from its enable`, then 180 s, the giant alive in all three games, its blows on #1 1800
    /// away). Round 77 takes both sides instead (docs/design/coop-combat.md 9).
    pub allies_on: bool,
    /// (r1027, 12-25, `SK_FIGHT_JOINS`; main.rs and the leg replay set it) who joins a fight is the server's rule (fightjoins.rs); no
    /// game's report puts anybody in one (`on_owner_combat`, `on_owner_target` do nothing). Off: those reports' rule (`take_ally`).
    pub joins_on: bool,
    /// (r1021) the story's actor-on-actor fights that stopped because no player loads their place, since the last take
    pub unpaired: Vec<(u32, u32)>,
    /// (mq-run round 297, `SK_FIGHT_ALLY_SIDE`, default on; `=0` round 77's rule alone) `take_ally` takes no friend or ally of the foe
    /// it stands beside (it is that foe's side, a foe of the players), and the story turning the party's ally on the players ends it
    /// being one (`story_turned`).
    pub ally_side: bool,
    /// (r1008, `SK_SUMMON_BLOW_FORGIVEN`, default on; main.rs: never in the Realm) a player's blow, spell or shout on a living conjured
    /// creature of a player's takes nothing off it (`forgives`)
    pub forgive_summons: bool,
    /// the story's changes to actors (`Live` without `reactions`), by reference, and the faction reactions scripts set (main.rs
    /// `story_live`, each pass)
    story_live: BTreeMap<u32, Live>,
    story_reactions: BTreeMap<(u32, u32), i32>,
    /// (round 435) `turned_candidates` as of the story's changes now; None: to be read again (`story_live` saw them change)
    turned: Option<Vec<(u32, bool)>>,
    /// (round 459) the story model's `live_gen` that `story_live` / `story_reactions` were read at (`story_live_at`); 0: not known
    live_gen: u64,
    /// the actors the story's changes made foes of the players (`story_turned`; logged once each)
    story_foes: BTreeSet<u32>,
    /// (r718) the foes a running quest's alias holds (main.rs sets it each pass, as `kept`): a turned story puppet handed back calm is the
    /// next claiming game's to run (main.rs gives a calm foe back only to the region that had it), so a turned foe still a foe by the
    /// story's changes stays the server's while it lives (`release`) when it is one of these; a foe no alias holds goes back calm as before
    /// (to its region, whose packages run it). An alias actor an interior region drove before its fight is kept too (it waits in its
    /// fight, not back in its region): a small cost, said here. (Behind SK_TURNED_SERVER_RUN until r736: `turn_place`.)
    pub turned_alias: BTreeSet<u32>,
    /// (mq-run round 87, `--no-fight-unshown` the off-switch) the players whose game has said it cannot show a foe of the server's
    /// (`unshown <npc>`: in its fight, but not in that game's memory, disabled there or never loaded): such a foe never takes them as
    /// a target, so no blow lands on a player whose screen has nothing there, until that game says `shown <npc>`. Leg 4 (d78999bc,
    /// batch-1128-2311): WERoad02's skeever 000DC54E was the server's from the story's enable and hit #2 608 times, while #2's game
    /// had dropped the Enable (`ObjectReference.Enable on 000DC54E (alias -1) not dispatched`) and showed nothing.
    pub unshown_on: bool,
    /// (r1124) `flyer_waits_shown_on`
    pub waits_shown: bool,
    /// (r1122, 12-29, `SK_FIGHT_LEAVES_DOWNED`, default on; 0: as before) a player who lies downed (coop.rs) is nobody's target until they
    /// are up: a foe turns on whoever stands in its fight, and with nobody standing in reach it holds, armed, with no target. The fight does
    /// not end for it, and no blow on them is told. Origin: whole leg 03 (batch-1229-0959), archer 00029613 hit #2 18 times in the 45 s they
    /// lay down, two mates standing 929 and 1766 away: no health to take, but each game played the blow and the foe was out of the fight.
    pub leaves_downed: bool,
    /// the players who lie downed now (main.rs, each pass)
    pub downed_players: BTreeSet<u16>,
    unshown: BTreeMap<u32, BTreeSet<u16>>,
    /// (mq-run round 295, `take_npc_fight`; server --no-npc-fights the off-switch) a fight between NPCs near a player is the server's,
    /// both sides, whoever started it: never one game's engine deciding who dies
    pub npc_fights_on: bool,
    /// (r996, SK_FIGHT_DRAW_SHOW) a fight's bow draw is told as a draw (present.rs)
    pub draw_shows: bool,
    /// NPCs their owner's engine has in combat (the batch's combat bit): where and when last (`take_npc_fight`'s candidates)
    npc_seen: BTreeMap<u32, (u32, [f32; 3], f64)>,
    /// an owner's word on whom its NPC fights (the `target` fact with an NPC's reference: StatePipeCombat)
    npc_targets: BTreeMap<u32, u32>,
    /// NPC pairs not taken (no side to put with the party, or the cap), logged once
    npc_refused: BTreeSet<(u32, u32)>,
    /// (round 436) the fight starts by who began them: a game's engine, or the server (foecount.rs; a measurement, nothing reads it)
    pub starts: crate::foecount::Starts,
}

/// (r718; behind `SK_TURNED_SERVER_RUN` until r736, the only path since: proven in the game on 13-14 Dec, stall-mq103-30-claw PASSED
/// twice and leg 03 reached MQ103 180) An actor the story turned on the players (`story_turned`) is the server's from
/// where the SERVER has it, and stays the server's while it lives and the story's changes keep it a foe:
/// - its fight is taken at the server's own place for it (main.rs `turned_place`: the story's puppet, the inn's sim, a region), never at
///   a game's last report of a body the server was moving since (`turn_place`; a game-run actor is still taken at its owner's report);
/// - a turned foe a running quest's alias holds (`turned_alias`) whose fight stood down (no player left in reach) is not handed back calm
///   to the next game that claims it (`release`): it waits where its fight left it, and `regain` starts it again when a player is back
///   in reach, as a StartCombat's fight does (`story_held`, round 172). A region's actor goes back to its region, as before.
///
/// Leg 03 on dev/r714 (gym batch-1213-1033/5fbb72b8, MS13): the server walked Arvel 00039655, its puppet for MS13ArvelRunsScene
/// 0003A1E4, from his web to the scene's marker 00016054 (`story actors: 00039655 at the end of its scene walk: placed 584 units on at
/// (8523, -5164, -2055)`); MS13ArvelStopIgnoreCombat's End fragment (Aggression 3) turned him, and `story_turned` took him at the place
/// his owner game last reported before the scene took him, his web (`fights: 00039655 (base 00039646) is the server's at (3918, -3313,
/// -1790)`), 4,960 units back: every screen's puppet jumped back there (the host's `the stream's own step ... max 4748.4`), he stood still
/// in the web room for the rest of the run (the stream's step 0), the bots' fight with him "goes nowhere (1027 away after 104 s)", and
/// nobody ever killed him: no body, no claw, the leg stalled at MQ103 100.
///
/// Where `story_turned` takes an actor in: the server's own place for it (`server`: the actor the server moves itself; one in no known
/// space is none) before its owner game's last report (`owner`).
pub fn turn_place(server: Option<(u32, [f32; 3])>, owner: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
    server.filter(|p| p.0 != 0).or(owner)
}

/// Where a request's subject (`Fights::request`: a gym fixture's `Actor.StartCombat` or `Actor.Kill`) is taken into its fight: the server's own
/// place for it (`server`: its puppet, fight or region, where it keeps it, else where the story has it), then its owner game's report. No game
/// owns an NPC any more, so by the reports alone every such start was refused ("no game has it") and a kill took it at its editor position in the
/// ASKER's space: build 470's story-npc-kept, Gerdur, walking her region at (22269, -46875) in Tamriel, never fought and was struck down at
/// (-199, -32), her house's coordinates, in Tamriel. The scene passed when the host's 1 Hz Guardian pass fell between its console's bounty and
/// the server's refusal of it (up to 1 s), and failed when it did not.
pub fn request_place(on: bool, server: impl FnOnce() -> Option<(u32, [f32; 3])>, owner: Option<(u32, [f32; 3])>) -> Option<(u32, [f32; 3])> {
    if on { turn_place(server(), owner) } else { owner }
}

/// `SK_FIGHT_REQUEST_PLACE` (default on; 0: off, a game's report only): `request_place`.
pub fn request_place_on() -> bool {
    std::env::var("SK_FIGHT_REQUEST_PLACE").map_or(true, |v| v.trim() != "0") // (r1072, 12-27: a requested fight starts where the server has its NPC)
}

/// (r742) **A dragon the story holds on the ground is fought where it stands** (`SK_HELD_DRAGON_STANDS`, productionized by r760:
/// stall-mq106-120-kill PASS with it on dev/r742 and on build 435, batch-1214-0426/1baeb022 and batch-1214-0825/0ca408aa; leg 06 PASS with it
/// on both, batch-1214-0438/1baeb022 and batch-1214-0659/0ca408aa. Its off path, the story's landing for such a dragon, is gone; the name
/// below stays as the rule's anchor):
/// - a flyer the story raised from its restraint (storyactors `raised`: Sahloknir out of his mound) that the story actors hold and no
///   server flight flies now (main.rs sets `Fights::set_held_ground` from `StoryActors::foe_bodies` each pass; a scene's flyer the
///   server does not fly is no such dragon: leg 11's Ancient Alduin 0004377E, a puppet at its placement in the air), with no StartCombat
///   of the story's pending, is no landing of the story's (`stands_held`):
///   `story_lands` is false for it and `engage_landing_flyers` (the stand-in for a flyer coming in from the air, judged at a flyer's
///   detection distance) passes it by; the story's turn takes its fight where the server holds it (`story_turned`, the ground cutoff
///   5 250, `turn_place`), as the server's detection does (serverfoes.rs, by sight); a blow on it stays the story's (main.rs `on_hit`);
/// - the story's `SetForcedLandingMarker` is told to every game (`landing_to_all`, main.rs `story_outcome_run`), not to the actor's
///   owner game alone: the landing is the server's (`note_landing`, Held's flights), no `owner` adoption.
///
/// The run behind it (leg 06, build 432, stall-mq106-120-kill, batch-1214-0153/1d271145): MQ106 50's Fragment_13 set Sahloknir's
/// (00032D9F) forced landing marker, MQ106DragonLandingMarker 00032DA4 (sent to his owner #2 alone: `adopted: owner
/// Actor.SetForcedLandingMarker:00032D9F from #2 ... (the actor is game-run)`), so from 50 to his fight he was a flyer whose landing is
/// the story's; the story held him in his mound (FXDragonMoundScript's restraint), raised him (MQ106 100), walked him to
/// MQ106DragonResurrectExitMarker 000D33B7 (MQ106AlduinScene's 000D33B6) and turned him at the scene's end (110: Aggression 1). The
/// server's detection took his fight in that pass (serverfoes.rs: `attacks on sight: the server's detection of #3 323 away`) and he
/// died in it, but `story_turned` had passed him by (`story_lands`), so the scene's check (`the story turned it on the players`) never
/// came; and had the detection missed him in that pass (no player in reach and sight: the party still down by Kynesgrove),
/// `engage_landing_flyers` would have taken him down at 00032DA4, a crash strip 2 900 units from where he stood: a jump on every screen
/// for a dragon on the ground (the r718 class: a turned story puppet taken away from the server's own place for it).
pub const HELD_DRAGON_STANDS: &str = "SK_HELD_DRAGON_STANDS";

/// (round 295) `Foe::only`'s marker for an NPC fight's foe that fights no player (yet): no player's id is 0. A player's blow on it puts
/// that player in its fight (the engine's victim's turn, AI.md 19.4).
pub const NO_PLAYER: u16 = 0;
/// (round 295) The most fighters (both sides) the server runs in NPC fights per space: a budget, not the engine's (it has none).
pub const NPC_FIGHT_CAP: usize = 12;
/// (round 295) An NPC's combat report this old no longer pairs it (seconds; batches come at 2-45 Hz).
pub const NPC_SEEN_FOR: f64 = 5.0;
/// (round 295) The loaded grid around a player (uGridsToLoad 5: its cell and 2 on each side). AI.md 22: an actor outside it is low
/// process, which frees its high and middle-high data and runs no combat; an NPC fight with no player within it ends.
pub const LOADED_CELLS: i32 = 2;

/// How near a foe of the server's an NPC in combat in its owner's engine must stand to be taken into that fight on the party's side
/// (`take_ally`; game units). Not decompiled: the engine's combat group is who targets whom, which no game reports for its NPCs; the
/// Companions stood 150-900 from C00GiantAttack's giant (round 72's probes), a guard on the far side of a town is not in its fight.
pub const ALLY_REACH: f32 = 2500.0;

/// How long a foe a request set on a player pursues that player from beyond the detection cutoff (seconds; within it, it is in the fight anyway).
pub const PURSUE_FOR: f64 = 30.0;

/// How far a foe may drop below where it last stood before the fall guard puts it back (game units; a wolf's leap off a ledge is less).
pub const FALL_LIMIT: f32 = 1500.0;

/// The wedge guard (server rule, not decompiled: the server's fights have no flight model). A dragon on the ground whose target is
/// farther than HOP_FAR and which has neither swung nor made HOP_HEADWAY of headway for HOP_SECS takes off and lands HOP_STAND from its target,
/// on the ground there, flying HOP_FLIGHT seconds (HOP_RISE up at mid-flight). stall-mq104-70-kill FAIL (batch-1125-2132/7c90473a,
/// replayed headless from the run's tracks; `a_dragon_wedged_on_the_watchtower_flies_over_and_fights`): the server took Mirmulnir at (3970, -14732); off the navmesh he walked
/// straight at Freya and wedged on the Western Watchtower's wall at (2231, -13208), 574-660 from every player on its far side, his
/// intent forward and his speed 0 for 5 minutes: no blow either way, every game showing him there. The engine's dragon flies over it.
pub const HOP_FAR: f32 = 120.0;
pub const HOP_HEADWAY: f32 = 48.0;
pub const HOP_SECS: f64 = 4.0;
pub const HOP_STAND: f32 = 60.0;
pub const HOP_FLIGHT: f64 = 1.5;
pub const HOP_RISE: f32 = 600.0;

/// The ground under (or just over) `p`: the first surface down from 200 above it to 1500 below (None: no surface there, `p` kept).
fn ground_at(w: &mut dyn World, p: [f32; 3]) -> Option<[f32; 3]> {
    let (top, bottom) = (p[2] + 200.0, p[2] - 1500.0);
    let f = w.ray_hit(Vec3::new(p[0], p[1], top), Vec3::new(p[0], p[1], bottom))?;
    (f < 1.0).then(|| [p[0], p[1], top + (bottom - top) * f + 2.0])
}

/// The usual high cast is important for actors sunk into exterior terrain. Inside,
/// it can start above a vaulted passage and put an actor on the roof. Only correct
/// a rise greater than a standing body, with collision and nav at the original level.
/// A sleeping actor's alcove need not itself be a walkable part of the floor.
fn interior_entry_floor(w: &mut dyn World, nav: &NavData, space: u32, p: [f32; 3], high: [f32; 3]) -> Option<[f32; 3]> {
    use sk_sim::nav::{locate, path, route};
    const HEIGHT: f32 = 128.;
    const STEP: f32 = locate::SNAP_Z;
    const NEAR: f32 = 72.;
    if high[2] - p[2] <= HEIGHT || !p.iter().all(|x| x.is_finite()) {
        return None;
    }
    let meshes = route::candidates(nav, space, p);
    let above = |at: [f32; 3], h: f32| Vec3::new(at[0], at[1], at[2] + h);
    let standing = |w: &mut dyn World, q: [f32; 3]| {
        if (q[2] - p[2]).abs() > STEP {
            return None;
        }
        let f = w.ray_hit(above(q, STEP), above(q, -STEP))?;
        if !(0.0..1.0).contains(&f) {
            return None;
        }
        let feet = [q[0], q[1], q[2] + STEP - 2. * STEP * f + 2.];
        if (feet[2] - p[2]).abs() > STEP || !w.line_of_sight(above(feet, 4.), above(feet, HEIGHT)) {
            return None;
        }
        Some(feet)
    };
    let mut supported = |q: [f32; 3]| {
        let dist = (q[0] - p[0]).hypot(q[1] - p[1]);
        if dist > HEIGHT { return None; }
        let feet = standing(w, q)?;
        // Beyond the immediate alcove, allow at most a body length. The first
        // step clears the low sleeping shelf. Check the rest for drops and
        // headroom too, not just visibility to a nav edge across the gap.
        if dist > NEAR {
            let mut along = STEP;
            while along < dist {
                let u = along / dist;
                standing(w, [p[0] + u * (q[0] - p[0]), p[1] + u * (q[1] - p[1]), p[2]])?;
                along += STEP;
            }
        }
        // Never shift the actor through a wall into another passage.
        if q != p && ![48., 80.].iter().all(|&h| w.line_of_sight(above(p, h), above(feet, h))) {
            return None;
        }
        Some(feet)
    };
    if meshes.iter().any(|&m| locate::find_tri(&nav.set.meshes[m], p).is_some_and(|(_, dz)| dz < STEP)) {
        if let Some(feet) = supported(p) {
            return Some(feet);
        }
    }
    path::closest_edges(&nav.set, &meshes, p, 10).into_iter().find_map(|(edge, _, _)| {
        let tri = &nav.set.meshes[edge.mesh].tris[edge.tri as usize];
        if tri.bits() & locate::NOT_A_ENDPOINT != 0 { return None; }
        supported(edge.pos)
    }).or_else(|| {
        // The placement and nearby nav edges can all sit over a collision seam.
        // Ustengrav 3964B: 202 up on the roof, sound floor 48 away inside a triangle.
        // Stay on the same walk mesh throughout, and require the usual clearance.
        const D: f32 = std::f32::consts::FRAC_1_SQRT_2;
        for &m in &meshes {
            let on_floor = |q| locate::find_tri(&nav.set.meshes[m], q).is_some_and(|(_, dz)| dz < STEP);
            if !on_floor(p) { continue; }
            for r in [24., 48.] {
                for (dx, dy) in [(1., 0.), (-1., 0.), (0., 1.), (0., -1.), (D, D), (-D, D), (D, -D), (-D, -D)] {
                    let at = |d: f32| [p[0] + dx * d, p[1] + dy * d, p[2]];
                    if !on_floor(at(r / 2.)) { continue; }
                    if let Some(feet) = supported(at(r)).filter(|&q| on_floor(q)) {
                        return Some(feet);
                    }
                }
            }
        }
        None
    })
}

/// Deeper than `ground_at`: the first surface down from `p` to GROUND_FAR below it (a foe placed in the air: a dragon's flight placement).
pub const GROUND_FAR: f32 = 20000.0;

/// A requested spawn's place (`Fights::spawn_spot`): SPAWN_OFF north of the requester first, then the rings' compass points; a spot whose
/// ground is more than SPAWN_CLIMB above or below the requester's, or whose navmesh path to it is longer than SPAWN_PATH_MAX times the
/// ring's radius, is passed over (server rule, mq-run round 88; --no-spawn-reach: always SPAWN_OFF north).
pub const SPAWN_OFF: f32 = 600.0;
pub const SPAWN_RINGS: [f32; 3] = [600.0, 450.0, 300.0];
pub const SPAWN_CLIMB: f32 = 120.0;
pub const SPAWN_PATH_MAX: f32 = 2.0;

/// (r810, 12-17) How long a foe the server spawns stands at its spawn under SK_FIGHT_SPAWN_HOLD (`Fights::spawn_hold`): every game's settle
/// of a new copy (client/src/Npcs.cpp `settlingIn`: neither parked nor written for 2.0 s from its first cell), the stream's render delay
/// (kNpcDelay 0.15 s), and the kSpawn's trip and a frame or two (0.35 s). Server rule, from the client's constants (not the engine's).
pub const SPAWN_SHOW_HOLD: f64 = 2.5;

fn ground_far_below(w: &mut dyn World, p: [f32; 3]) -> Option<[f32; 3]> {
    let (top, bottom) = (p[2], p[2] - GROUND_FAR);
    let f = w.ray_hit(Vec3::new(p[0], p[1], top), Vec3::new(p[0], p[1], bottom))?;
    (f < 1.0).then(|| [p[0], p[1], top + (bottom - top) * f + 2.0])
}

/// The damage of an NPC's blow of `damage` on a player as its game is sent it: the party's multiplier `scale` (coop.rs scale_for) and,
/// (r887, SK_FIGHT_PLAYER_KIT) with the player's own kit, whose damage has its own fDiffMultHPToPC already, less what its game's
/// DoDamage(.., true) puts on below 1 again.
fn blow_sent(kit: Option<&sk_sim::combat::Stats>, scale: f64, damage: f32) -> f64 {
    let dmg = damage as f64 * scale;
    match kit {
        Some(k) => sk_sim::combat::blow::send_for_do_damage(dmg as f32, sk_sim::combat::blow::victim_difficulty_mult(true, k.difficulty)) as f64,
        None => dmg,
    }
}

/// A foe put at `p` by the server's decision (the fall guard, the gym's fixture): the sim's Place input moves players only (sim.rs:
/// a foe's Place was refused silently, so the fall guard never put one back), and the foe is the server's own entity in its own arena,
/// as its health is (kill, blow). Still, its velocity gone; its support found again where it stands.
fn put(state: &mut State, entity: EntityId, p: [f32; 3]) {
    if let Some(e) = state.entities.get_mut(&entity) {
        e.pos = v3(p);
        e.vel = Vec3::ZERO;
        e.set(flag::GROUNDED, false);
    }
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

fn v3(p: [f32; 3]) -> Vec3 {
    Vec3::new(p[0], p[1], p[2])
}

/// kTarget's value of an arena entity: a player `PLAYER_TARGET | id`, a foe its form, 0 none.
fn target_value(a: &Arena, foes: &BTreeMap<u32, Foe>, e: Option<EntityId>) -> i32 {
    let Some(e) = e else { return 0 };
    if let Some((&p, _)) = a.players.iter().find(|(_, &x)| x == e) {
        return (PLAYER_TARGET | p as u32) as i32;
    }
    foes.iter().find(|(_, f)| f.entity == e && f.space == a.space).map_or(0, |(&form, _)| form as i32)
}

pub fn encode_spawn(net_id: u32, base: u32, space: u32, pos: [f32; 3], yaw: f32) -> Vec<u8> {
    let mut v = Vec::with_capacity(32);
    v.extend(MSG_SPAWN.to_le_bytes());
    v.extend(net_id.to_le_bytes());
    v.extend(base.to_le_bytes());
    v.extend(space.to_le_bytes());
    for c in pos {
        v.extend(c.to_le_bytes());
    }
    v.extend(crate::simhost::pack_yaw(yaw).to_le_bytes());
    v.push(0); // no kit: the base's own
    v
}

fn parse_hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s.trim_start_matches("0x"), 16).ok().filter(|&v| v != 0)
}

impl Fights {
    pub fn new(on: bool, data: Data) -> Fights {
        Fights {
            grounds: Default::default(),
            widen: BTreeMap::new(),
            widening: BTreeMap::new(),
            on,
            data,
            arenas: BTreeMap::new(),
            foes: BTreeMap::new(),
            poses: BTreeMap::new(),
            told_target: BTreeMap::new(),
            summons: BTreeMap::new(),
            player_kits: BTreeMap::new(),
            told_hostile: BTreeMap::new(),
            hostile_facts: std::env::var("SK_SERVER_HOSTILE_FACTS").map_or(true, |v| v != "0"), // (r882: the field's doc)
            told_group: BTreeMap::new(),
            at_stamp: BTreeMap::new(),
            souls: BTreeSet::new(),
            disabled: BTreeSet::new(),
            held_out: BTreeSet::new(),
            killers: BTreeMap::new(),
            fallen: BTreeSet::new(),
            spawn_bases: BTreeMap::new(),
            hit_id: 0,
            spawns: 0,
            scale: (1.0, 1.0),
            party_level: 1,
            picked: BTreeMap::new(),
            hunters: BTreeSet::new(),
            nav_on: true,
            hop_on: true,
            spawn_reach: true,
            take_enabled: true,
            // (12-14, Codex) Keep a story-enabled ambush on the server until the interior unloads.
            hold_enabled: !std::env::var("SK_FIGHT_ENABLED_HOLD").is_ok_and(|v| v == "0"),
            enabled_pending: BTreeMap::new(),
            story_held: BTreeSet::new(),
            story_hold: true,
            wait_players: !std::env::var("SK_FIGHT_WAIT_PLAYERS").is_ok_and(|v| v == "0"),
            met_at_start: std::env::var("SK_FIGHT_MET_AT_START").map_or(true, |v| v != "0"), // (r1068, 12-26: the field's doc)
            sight_open: Vec::new(),
            sight_act2: !std::env::var("SK_FIGHT_SIGHT_ACT2").is_ok_and(|v| v == "0"),
            clear_advance: !std::env::var("SK_FIGHT_CLEAR_ADVANCE").is_ok_and(|v| v == "0"),
            // (r775, 12-16) section-00-mq101-460-470 on 441: 0004D368 stood 4 min on a ledge's lip off the navmesh, no path, no blow
            // On by default since batch 450 (=0 off): Helgen 460-500 (r825: MQ101 470's created Stormcloaks walked off the bridge's side when
            // the party stood past the walkway's navmesh edge, stranded on a balcony below, out of the unarmed bots' reach): the workbench A/B
            // (stackEK, 4 runs each): off 1 of 4 the 470 stop; on 3 of 3 meaningful runs reached 500 (one valid PASS at +178 s; one starved at
            // 49.8%); in game it ran in dev/fight's launches (the dragon drills 3/3 PASS).
            path_probe: std::env::var("SK_FIGHT_PATH_PROBE").map_or(true, |v| v != "0"),
            // (r810, 12-17) fight-armed-bandit: every game's copy of a server spawn stood 2 s at the spawn, then jumped to the running foe.
            // On by default since batch 449 (=0 off): in game (dev/fight, batch-1217-1635/03abb4c8) both foes stood 2.5 s and left their
            // spawn with every game showing them; r810's foe_jump_summary on the replay: "no jump" for every copy of both foes
            spawn_hold: std::env::var("SK_FIGHT_SPAWN_HOLD").map_or(true, |v| v != "0"),
            fill_at_start: std::env::var("SK_FIGHT_FILL_AT_START").map_or(true, |v| v != "0"), // (r999, 12-24: the field's doc)
            spawn_hostless: false, // (r903: main.rs turns it on for a gym server, SK_FIGHT_SPAWN_HOSTLESS)
            spawn_held: BTreeMap::new(),
            // (12-14, Codex) f78afbee: two actors taken atop a vault 200 above their alcoves. 0 keeps the high cast.
            entry_floor: !std::env::var("SK_FIGHT_ENTRY_FLOOR").is_ok_and(|v| v == "0"),
            kept: BTreeSet::new(),
            downed: Vec::new(),
            take_placed: true,
            placed_pending: BTreeMap::new(),
            landings: BTreeMap::new(),
            landing_wait: true,
            held_ground: BTreeSet::new(),
            server_flown: Default::default(),
            flight_awaited: BTreeMap::new(),
            story_grounded: BTreeSet::new(),
            air_markers: BTreeMap::new(),
            allies_on: true,
            joins_on: false,
            unpaired: Vec::new(),
            ally_side: std::env::var("SK_FIGHT_ALLY_SIDE").map_or(true, |v| v != "0"), // (mq-run round 297: the field's doc)
            // (r1008, 12-24) default on; `0`: a mate's blow comes off a familiar's health and can kill it (the owner, 7 Dec: stray hits on allies are forgiven)
            forgive_summons: std::env::var("SK_SUMMON_BLOW_FORGIVEN").map_or(true, |v| v != "0"),
            stats: Stats::default(),
            story_live: BTreeMap::new(),
            story_reactions: BTreeMap::new(),
            turned: None,
            live_gen: 0,
            story_foes: BTreeSet::new(),
            turned_alias: BTreeSet::new(),
            unshown_on: true,
            waits_shown: flyer_waits_shown_on(),
            leaves_downed: std::env::var("SK_FIGHT_LEAVES_DOWNED").map_or(true, |v| v != "0"), // (r1122, 12-29) default on: the field's doc
            downed_players: BTreeSet::new(),
            unshown: BTreeMap::new(),
            npc_fights_on: true,
            draw_shows: crate::present::fight_draws_on(),
            npc_seen: BTreeMap::new(),
            npc_targets: BTreeMap::new(),
            npc_refused: BTreeSet::new(),
            starts: Default::default(),
        }
    }

    /// The players whose game cannot show `form` now (`unshown`; sorted).
    pub fn unshown_by(&self, form: u32) -> Vec<u16> {
        self.unshown.get(&form).map_or(Vec::new(), |s| s.iter().copied().collect())
    }

    /// (r1122) Does the player lie downed, so that no foe goes for them (`leaves_downed`)?
    fn lies_down(&self, id: u16) -> bool {
        self.leaves_downed && self.downed_players.contains(&id)
    }

    // The same visibility rule as groups(), before starting pursuit. Otherwise start()
    // can engage a player before the first group, and the restore wait keeps that target.
    fn can_target_player(&self, form: u32, id: u16) -> bool {
        !self.unshown_on || !self.unshown.get(&form).is_some_and(|missing| missing.contains(&id))
    }

    /// The story's changes to actors now (main.rs, from the story's model each pass): their factions and Aggression a script set, and the
    /// faction reactions scripts set.
    pub fn story_live(&mut self, actors: BTreeMap<u32, Live>, reactions: BTreeMap<(u32, u32), i32>) {
        // (round 435) `story_turned`'s candidates are kept while the story's changes stand as they were
        if self.story_live != actors || self.story_reactions != reactions {
            self.story_live = actors;
            self.story_reactions = reactions;
            self.turned = None;
        }
        self.live_gen = 0;
    }

    /// (round 459) `story_live` read only when the story's model changed what it reads (`gen`: sk-papyrus `Model::live_gen`, which every
    /// write to a reference's factions or actor values or to the faction reactions renews): main.rs rebuilt the map from every reference
    /// each pass (~35% of a travelling pass, round 435's measure). `read` gives the map and the reactions as `story_live` takes them.
    /// SK_PASS_VERIFY=1: a kept reading is checked against `read` on each use (a writer that missed `touch_live` panics).
    pub fn story_live_at(&mut self, gen: u64, read: impl FnOnce() -> (BTreeMap<u32, Live>, BTreeMap<(u32, u32), i32>)) {
        self.story_live_checked(gen, pass_verify(), read);
    }

    fn story_live_checked(&mut self, gen: u64, verify: bool, read: impl FnOnce() -> (BTreeMap<u32, Live>, BTreeMap<(u32, u32), i32>)) {
        if gen != 0 && gen == self.live_gen {
            if verify {
                let (actors, reactions) = read();
                assert!(actors == self.story_live && reactions == self.story_reactions, "SK_PASS_VERIFY: tick_fights' live map is stale (a write to factions, actor values or faction reactions without Model::touch_live)");
            }
            return;
        }
        let (actors, reactions) = read();
        self.story_live(actors, reactions);
        self.live_gen = gen;
    }

    /// (round 435) `story_turned`'s candidates, ascending: every actor the story's changes can have turned (`story_live`'s, and the
    /// placed members of a faction whose reaction a script set), less those the answer is settled for by what never changes while the
    /// story's changes stand: a server NetId, and a placed reference (its base is the plugin's, `Data::refs`) with no base, a foe by
    /// its record already, or no foe as the story has it now. `true`: a placed reference that passed (the record half is done);
    /// `false`: not a placed one (its base is a spawn's, which comes and goes: `story_turned` asks each pass). Before: this whole scan,
    /// `Data::hostile_live` and a copy of the reactions per candidate, ran every pass of the main loop (590-740 ms of every second).
    fn turned_candidates(&self) -> Vec<(u32, bool)> {
        let mut cands: BTreeSet<u32> = self.story_live.keys().copied().collect();
        if !self.story_reactions.is_empty() {
            // (a reaction a script set concerns every actor in those factions: the placed ones whose plugin lists hold one)
            if let Some(cat) = self.data.assault.as_ref() {
                let fs: BTreeSet<u32> = self.story_reactions.keys().map(|k| k.0).collect();
                let mut of_base: BTreeMap<u32, bool> = BTreeMap::new();
                cands.extend(self.data.refs.iter().filter(|(_, (b, _))| *of_base.entry(*b).or_insert_with(|| cat.factions(*b).iter().any(|f| fs.contains(f)))).map(|(r, _)| *r));
            }
        }
        let mut verdict: BTreeMap<u32, bool> = BTreeMap::new(); // (base -> a foe by the story's reactions alone: an actor with no changes of its own)
        let plain = Live { reactions: self.story_reactions.clone(), ..Live::default() };
        cands
            .into_iter()
            .filter(|&form| form < 0xFF00_0000)
            .filter_map(|form| match self.data.refs.get(&form) {
                None => Some((form, false)),
                Some(&(base, _)) => {
                    let turned = base != 0
                        && !self.data.hostile_to_players(base)
                        && match self.story_live.contains_key(&form) {
                            true => self.data.hostile_live(base, &self.live_of(form)),
                            false => *verdict.entry(base).or_insert_with(|| self.data.hostile_live(base, &plain)),
                        };
                    turned.then_some((form, true))
                }
            })
            .collect()
    }

    fn live_of(&self, form: u32) -> Live {
        let mut l = self.story_live.get(&form).cloned().unwrap_or_default();
        l.reactions = self.story_reactions.clone();
        l
    }

    /// (r476, createdfoes.rs) The on-sight rule for an actor of `base` as `live` has it (`Data::hostile_live`): a quest's created actor,
    /// whose base no placed reference gives and whose alias factions the story's model holds.
    pub fn hostile_with(&self, base: u32, live: &Live) -> bool {
        self.data.hostile_live(base, live)
    }

    /// (r609, serverfoes.rs) Would an actor of `base`, as `live` has it, attack a player on sight by the engine's rule
    /// (`Data::attacks_on_sight`: its relationship and faction reactions toward the player, its Aggression), with its AI data known?
    /// No AI data in the catalogue: false (no fight is started on a guess; `attacks_on_sight` answers true there for the crime judge).
    /// A crime-faction member (a guard) is not excluded here: the on-sight rule itself decides (a lawful party is Neutral to it and
    /// no guard has Aggression 2), as the engine's `Character::sub_1405E7610` does.
    pub fn attacks_on_sight_known(&self, base: u32, live: &Live) -> bool {
        self.data.attacks_on_sight_known(base, live)
    }

    /// (r613) `attacks_on_sight_known` for `form` as the server rolled it (`picked`: a placed leveled actor's AI data and factions
    /// from its pick where its record takes them from the leveled template; its own where not).
    pub fn attacks_on_sight_known_of(&self, form: u32, base: u32, live: &Live) -> bool {
        self.data.attacks_on_sight_known_as(base, self.picked.get(&form).copied(), live)
    }

    /// (r1004) `Data::starts_on_sight` for `form` as the server rolled it.
    pub fn starts_on_sight_of(&self, form: u32, base: u32, live: &Live) -> bool {
        self.data.starts_on_sight(base, self.picked.get(&form).copied(), live)
    }

    /// (r1004) `Data::aggro_radii` for `form` as the server rolled it.
    pub fn aggro_radii_of(&self, form: u32, base: u32, live: &Live) -> Option<sk_sim::ai::assault::AiData> {
        self.data.aggro_radii(base, self.picked.get(&form).copied(), live)
    }

    /// (r1004) fWarningTimer, the seconds between an actor's warnings (the exe's 5; no plugin of the game sets it).
    pub fn warning_interval(&self) -> f32 {
        self.data.assault.as_ref().and_then(|c| c.gm.get("fWarningTimer").copied()).unwrap_or(5.0)
    }

    /// (r476, createdfoes.rs `Sight`) The cell bank the arenas' collision comes from (None: the Open world).
    pub fn bank(&self) -> Option<&Bank> {
        self.data.bank.as_deref()
    }

    /// (r990, SK_GROUND_OFF_TICK) The live server: an arena's collision is built on a thread from now on (`ground_step`).
    pub fn go_live(&mut self) {
        self.grounds.go_live(self.data.bank.clone());
    }

    /// (r990) The bank itself, for the server's other askers' own builds.
    pub fn shared_bank(&self) -> Option<std::sync::Arc<Bank>> {
        self.data.bank.clone()
    }

    /// (r990, tests) The arenas' builds: how many were begun, and whether none is under way.
    pub fn ground_builds(&self) -> (u64, bool) {
        (self.grounds.begun, self.grounds.all_built())
    }

    /// Is `form` a foe of the players as the story has it now (`Data::hostile_live`)?
    pub fn hostile_now(&self, form: u32) -> bool {
        let base = self.base_of(form);
        if self.story_live.contains_key(&form) || !self.story_reactions.is_empty() {
            self.data.hostile_live(base, &self.live_of(form))
        } else {
            self.data.hostile_to_players(base)
        }
    }

    /// (mq-run round 259, crime.rs) Would `form` attack a player on sight as the story has it now (its record, and the factions,
    /// Aggression and faction reactions a script set: `Data::attacks_on_sight`), whatever its crime faction? A quest that turns a
    /// crime-faction NPC on the party (SetEnemy, AddToFaction, SetAV Aggression) makes the party's blows on it no crime (AI.md 19.5).
    pub fn attacks_players_on_sight(&self, form: u32) -> bool {
        self.data.attacks_on_sight(self.base_of(form), &self.live_of(form), true)
    }

    /// The server's own fight start for what the story turned on the players: an actor the story's changes made a foe (its factions,
    /// Aggression, a faction's reaction: `hostile_now` true where its plugin record alone is not) starts its fight here once a player is
    /// in its space within the detection cutoff (`max_distance`), before any game's engine reports one. `locate`: where the server last
    /// had the actor (its owner's batch), else its placed spot. The phantom (SF_dunShroudHearthBarrow_Phan_00072210: SetAV Aggression 2,
    /// the ally faction out, the enemy one in) and MQ104's SetEnemy(MQ104DragonFaction, PlayerFaction) (Mirmulnir) are this. The
    /// detection itself (the engine's LOS and light, COMBAT.md / simhost.rs `detect`, the inn only) is not run: the cutoff stands in.
    pub fn story_turned(&mut self, now: f64, locate: &dyn Fn(u32) -> Option<(u32, [f32; 3])>) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on {
            return o;
        }
        if self.turned.is_none() {
            self.turned = Some(self.turned_candidates());
        } else if pass_verify() {
            // (SK_PASS_VERIFY=1: the kept candidates against a fresh reading, each use)
            assert_eq!(self.turned.as_ref(), Some(&self.turned_candidates()), "SK_PASS_VERIFY: story_turned's kept candidates are stale");
        }
        let cands = self.turned.take().unwrap_or_default();
        for &(form, settled) in &cands {
            if self.disabled.contains(&form) || self.held_out.contains(&form) || self.fallen.contains(&form) || self.foes.get(&form).is_some_and(|f| (f.fighting && !(self.ally_side && f.ally)) || f.dead) {
                continue;
            }
            if self.story_lands(form) {
                continue; // (round 114: the story lands it: `take_story_combat`'s)
            }
            let base = self.base_of(form);
            if !settled && (base == 0 || self.data.hostile_to_players(base) || !self.data.hostile_live(base, &self.live_of(form))) {
                continue;   // (a foe by its record already: the engine's own detection path, not the story's turn; or not one now)
            }
            // (r718) a turned foe the server still holds between two fights is where its fight left it
            let held = self.foes.get(&form).filter(|f| !f.dead).and_then(|_| self.pos_of(form));
            let Some((space, pos)) = held.or_else(|| locate(form)) else { continue };
            if space == 0 {
                continue;
            }
            let r = self.max_distance(self.exterior(space));
            let near = self.poses.iter().filter(|(_, (s, p))| *s == space && dist2(*p, pos) <= r * r).map(|(&id, (_, p))| (id, dist2(*p, pos))).min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((target, _)) = near else { continue };
            if self.story_foes.insert(form) {
                println!("fights: {form:08X}: the story turned it on the players (its factions / Aggression / a faction's reaction as the scripts left them)");
            }
            if self.ally_side {
                if let Some(f) = self.foes.get_mut(&form).filter(|f| f.ally) {
                    // (mq-run round 297) the party's ally no more: a foe dies when struck down (`kill`), and the selector sets it on the
                    // players, not on the foes (before: kept as an ally, struck down and stood up at a quarter, never dead)
                    f.ally = false;
                    println!("fights: {form:08X}: the party's ally no more (the story turned it on the players)");
                }
            }
            o.extend(self.start(form, base, Some((space, pos)), Some(target), now, "the story turned it on the players, a player in reach"));
        }
        self.turned = Some(cands);
        o
    }

    /// A fight the story starts on an actor no game has as the server's (a quest's created alias: each game's engine made its own copy,
    /// mq-run round 37's trophy room prisoners): the server makes it, under one of its NetIds (`SERVER_NETID`), at `pos` in `space`, and
    /// fights it on the nearest player there (any distance: Papyrus StartCombat on the player sends it after them, as `request`'s). Every
    /// game shows the spawn as a puppet (kSpawn, then the fight's batches); its death is the server's fight's (`Out::Fact death`).
    /// Returns the NetId (0: the fights are off) and what to send.
    pub fn story_spawn(&mut self, base: u32, space: u32, pos: [f32; 3], now: f64, why: &str) -> (u32, Vec<Out>) {
        if !self.on || base == 0 || space == 0 {
            return (0, Vec::new());
        }
        self.spawns = self.spawns.wrapping_add(1).max(1);
        let mut net_id = SERVER_NETID | self.spawns as u32;
        while self.foes.contains_key(&net_id) {
            self.spawns = self.spawns.wrapping_add(1).max(1);
            net_id = SERVER_NETID | self.spawns as u32;
        }
        self.note_spawn(net_id, base);
        let target = self.poses.iter().filter(|(_, (s, _))| *s == space).map(|(&id, (_, p))| (id, dist2(*p, pos))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(id, _)| id);
        let mut o = vec![Out::Spawn(net_id, encode_spawn(net_id, base, space, pos, 0.0))];
        o.extend(self.start(net_id, base, Some((space, pos)), target, now, why));
        println!("fights: spawned {base:08X} as {net_id:08X} for the story ({why})");
        self.hold_spawn(net_id, now);
        (net_id, o)
    }

    /// (r810, `spawn_hold`) `form`, a foe the server just spawned, stands at its spawn until every game shows its copy (SPAWN_SHOW_HOLD).
    fn hold_spawn(&mut self, form: u32, now: f64) {
        if self.spawn_hold && self.foes.get(&form).is_some_and(|f| !f.dead) {
            self.spawn_held.insert(form, now + SPAWN_SHOW_HOLD);
            println!("fights: {form:08X} stands at its spawn {SPAWN_SHOW_HOLD:.1} s: every game holds a new copy 2 s before it shows the server's place (SK_FIGHT_SPAWN_HOLD, r810)");
        }
    }

    /// (r810, `spawn_hold`) The entities in `space` still standing at their spawn at `now`; a hold that is over, or whose foe died or is
    /// gone, is dropped (said once).
    fn spawn_held_now(&mut self, space: u32, now: f64) -> BTreeSet<EntityId> {
        let mut held = BTreeSet::new();
        if self.spawn_held.is_empty() {
            return held;
        }
        let foes = &self.foes;
        self.spawn_held.retain(|form, until| {
            let Some(f) = foes.get(form).filter(|f| !f.dead) else { return false };
            if now < *until {
                if f.space == space {
                    held.insert(f.entity);
                }
                return true;
            }
            println!("fights: {form:08X} leaves its spawn: every game shows it now (SK_FIGHT_SPAWN_HOLD, r810)");
            false
        });
        held
    }

    /// A story actor the server makes that does not fight (phantoms.rs: MQ105's phantoms): under one of its NetIds at `pos` in `space`,
    /// shown by every game as a puppet (kSpawn; late joiners too), no fight started. Its death is the caller's `death` fact. Returns the
    /// NetId (0: the fights are off) and what to send.
    pub fn spawn_passive(&mut self, base: u32, space: u32, pos: [f32; 3], why: &str) -> (u32, Vec<Out>) {
        if !self.on || base == 0 || space == 0 {
            return (0, Vec::new());
        }
        self.spawns = self.spawns.wrapping_add(1).max(1);
        let mut net_id = SERVER_NETID | self.spawns as u32;
        while self.foes.contains_key(&net_id) {
            self.spawns = self.spawns.wrapping_add(1).max(1);
            net_id = SERVER_NETID | self.spawns as u32;
        }
        self.note_spawn(net_id, base);
        println!("fights: spawned {base:08X} as {net_id:08X} for the story, no fight ({why})");
        (net_id, vec![Out::Spawn(net_id, encode_spawn(net_id, base, space, pos, 0.0))])
    }

    /// A runtime-spawned actor (`net_id`, from a game's or the server's kSpawn) is of `base`: its fight reads its AI data and loadout by it.
    pub fn note_spawn(&mut self, net_id: u32, base: u32) {
        if base != 0 {
            self.spawn_bases.insert(net_id, base);
        }
    }

    /// A spawn gone (kDespawn): its base is forgotten.
    pub fn forget_spawn(&mut self, net_id: u32) {
        self.spawn_bases.remove(&net_id);
    }

    /// `form`'s base: a placed reference's (world.txt), else a spawn's (`note_spawn`), else 0 (unknown).
    /// The loadout catalog the fights read (leveledpick.rs rolls with the same one).
    pub fn loadout(&self) -> Option<&'static sk_sim::combat::loadout::Catalog<'static>> {
        self.data.loadout
    }

    fn base_of(&self, form: u32) -> u32 {
        self.data.refs.get(&form).map(|r| r.0).or_else(|| self.spawn_bases.get(&form).copied()).unwrap_or(0)
    }

    /// The server simulates this NPC now (its copies are puppets; no game reports it).
    /// A foe of the party by its base (coop-combat.md 5; `Data::hostile_to_players`): streamnpcs.rs leaves these to the fights' path.
    pub fn hostile(&self, base: u32) -> bool {
        self.data.hostile_to_players(base)
    }

    /// The crime faction of a placed NPC's base (assault.txt's NF lines), 0 none or unknown: a villager's, a guard's, a soldier's.
    pub fn crime_faction_of(&self, form: u32) -> u32 {
        self.data.crime.get(&self.base_of(form)).copied().unwrap_or(0)
    }

    pub fn drives(&self, form: u32) -> bool {
        self.on && self.foes.contains_key(&form)
    }

    /// (mq-run round 104) A live foe the server fights the party with now: in its fight, not the party's ally. Its blows are a foe's
    /// whatever the attacker's game's own rule called it (main.rs `on_hit`, --no-server-foe-word).
    pub fn fights_party(&self, form: u32) -> bool {
        self.on && self.foes.get(&form).is_some_and(|f| f.fighting && !f.ally && !f.dead)
    }

    /// (r970, N4) The weapon a fight would give `form` (its loadout at the party's level: `adopt`), 0 unarmed: what the server says it holds
    /// when no fact does. None: no loadout for it (no catalogue, an actor the server cannot name).
    pub fn right_hand(&self, form: u32) -> Option<i32> {
        let base = match self.base_of(form) {
            0 => return None,
            b => self.picked.get(&form).copied().unwrap_or(b),
        };
        let l = sk_sim::combat::loadout::load_full(self.data.loadout?, base, self.party_level, form as u64)?;
        Some(l.weapon as i32)
    }

    /// (r996) What `form` shoots with: its fight's own kit while the server fights it, else its record's loadout at the party's level (the
    /// one its shots' damage is of: blows.rs `Shots::of`), as `right_hand`. None named: no bow, no ammo of its own, or no loadout data.
    pub fn arms(&self, form: u32) -> crate::present::Arms {
        if let Some(f) = self.foes.get(&form) {
            return f.arms;
        }
        let base = match self.base_of(form) {
            0 => return Default::default(),
            b => self.picked.get(&form).copied().unwrap_or(b),
        };
        self.data.loadout.and_then(|cat| sk_sim::combat::loadout::load_full(cat, base, self.party_level, form as u64)).map_or_else(Default::default, |l| crate::present::Arms::of(&l))
    }

    /// (round 257) The NPC's base as the fights know it (a placed reference's, a runtime spawn's), 0 unknown.
    pub fn base_of_form(&self, form: u32) -> u32 {
        self.base_of(form)
    }

    /// (r1006, class S) The NPC_ a player's blow on `form` meets while the server has no fight of it yet (the blow that opens one): the one
    /// the server rolled for a placed leveled actor (`picked`, every game's), as its fight has it a step later; else its base. `rolled` false
    /// (SK_BLOW_ROLLED_BASE=0): the placed base, as before (r999: Riften's guard's first blow 35.1, the next ones 33.4).
    pub fn blow_base(&self, form: u32, rolled: bool) -> u32 {
        match (self.base_of(form), rolled) {
            (0, _) => 0,
            (b, true) => self.picked.get(&form).copied().unwrap_or(b),
            (b, false) => b,
        }
    }

    /// (round 257) The assault rules' catalogue (assault.txt), when this machine has it.
    pub fn assault_catalog(&self) -> Option<std::sync::Arc<sk_sim::ai::assault::Catalog>> {
        self.data.assault.clone()
    }

    /// (round 257) A live foe of the server's fighting now, in a crime's response (`only` set) or the party's fight.
    pub fn fighting(&self, form: u32) -> bool {
        self.on && self.foes.get(&form).is_some_and(|f| f.fighting && !f.dead)
    }

    /// (r887, SK_SERVER_DAMAGE) What the server's damage for player `player`'s blow on `form` needs from its fight: the foe's Stats, its
    /// guard up (not staggered) and facing the player (fCombatHitConeAngle), and whether the server has it aware of that player (it fights
    /// them: in its group or its pursuit; a foe in combat with its target has detected it, so no sneak attack). None: not a foe the
    /// server fights here.
    pub fn blow_target(&self, form: u32, player: u16) -> Option<(sk_sim::combat::Stats, bool, bool)> {
        let f = self.foes.get(&form).filter(|f| !f.dead)?;
        let a = self.arenas.get(&f.space)?;
        let fi = a.state.ext.combat.fighters.get(&f.entity);
        let stats = fi.map_or(sk_sim::combat::Stats::unarmed_nord(), |x| x.stats);
        let e = a.state.entities.get(&f.entity)?;
        let pe = a.players.get(&player).and_then(|id| a.state.entities.get(id));
        let blocking = fi.is_some_and(|x| x.blocking && !x.staggered(a.state.tick))
            && pe.is_some_and(|p| sk_sim::combat::block_facing(&sk_sim::combat::Side { pos: e.pos, yaw: e.yaw, player: false, running: false }, p.pos));
        let aware = f.fighting && (f.group.contains(&player) || f.pursue.contains_key(&player) || f.only.contains(&player));
        Some((stats, blocking, aware))
    }

    /// (r887, SK_FIGHT_PLAYER_KIT) A player's own fighter (its reported gear and skills: simhost `player_fighter`), for the arenas: an
    /// NPC's blow on that player is the engine's formula with the player's armour, block and difficulty, not the iron-sword preset. Kept
    /// for the player's next arena join and stamped into the arena it is in now.
    pub fn set_player_kit(&mut self, player: u16, stats: sk_sim::combat::Stats) {
        if self.player_kits.get(&player) == Some(&stats) {
            return;
        }
        self.player_kits.insert(player, stats);
        for a in self.arenas.values_mut() {
            if let Some(&entity) = a.players.get(&player) {
                a.stamp(op::Fighter { entity, stats: Box::new(stats) }.into());
            }
        }
    }

    /// (round 443, crime.rs `Judge::forgives`) `form` on the party's side in the server's own fight (`take_ally`'s `ally`, alive): Some(0)
    /// while that fight is live, Some(t) t seconds (`now`, the fights' running time) after it stood down, while the server still holds it
    /// (RELEASE_AFTER); None: no ally of the party's here (a foe, a crime's guard, an NPC fight's side, a dead one, or the fights off).
    pub fn party_ally_ended(&self, form: u32, now: f64) -> Option<f64> {
        let f = self.foes.get(&form).filter(|f| self.on && f.ally && !f.dead)?;
        if f.fighting {
            return Some(0.0);
        }
        f.calm_since.map(|t| (now - t).max(0.0))
    }

    /// (round 443) A blow of `dmg` takes `form`'s health as the server has it to 0 (`blow` would `kill` it: an ally falls, `keep_down`).
    pub fn lethal(&self, form: u32, dmg: f32) -> bool {
        let Some(f) = self.foes.get(&form).filter(|f| !f.dead) else { return false };
        self.arenas.get(&f.space).and_then(|a| a.state.entities.get(&f.entity)).is_some_and(|e| e.health - dmg.max(0.0) <= 0.0)
    }

    /// (round 257) The thieves a crime's response fights (empty: none, or the party's fight).
    pub fn crime_targets(&self, form: u32) -> Vec<u16> {
        self.foes.get(&form).map(|f| f.only.iter().copied().collect()).unwrap_or_default()
    }

    /// (mq-run round 257, crime.rs) A crime's response: `form` (a guard of the crime faction) fights `thief` alone, on every screen.
    /// A foe already in the party's fight (a story fight, a hunt) is left as it is: it fights the thief already. Nothing for the
    /// party's ally or a dead foe. True when the guard is in the thief's fight after the call.
    pub fn start_crime(&mut self, form: u32, at: Option<(u32, [f32; 3])>, thief: u16, now: f64, o: &mut Vec<Out>) -> bool {
        if let Some(f) = self.foes.get(&form) {
            if f.dead || f.ally || (f.fighting && f.only.is_empty()) {
                return f.fighting && !f.dead && !f.ally;
            }
        }
        // (marked before its start: its first group already holds the thief alone)
        let fresh = !self.foes.contains_key(&form);
        o.extend(self.start(form, 0, at, Some(thief), now, "a crime's response (round 257): the thief alone"));
        match self.foes.get_mut(&form) {
            Some(f) if !f.dead => {
                if fresh || !f.only.contains(&thief) {
                    f.only.insert(thief);
                }
                true
            }
            _ => false,
        }
    }

    /// Where a foe the server fights stands now (its space, position), None when it fights no more here.
    pub fn place_of(&self, form: u32) -> Option<(u32, [f32; 3])> {
        let f = self.foes.get(&form)?;
        let e = self.arenas.get(&f.space)?.state.entities.get(&f.entity)?;
        Some((f.space, [e.pos.x, e.pos.y, e.pos.z]))
    }

    /// (r1098, corpses.rs) Where a foe of this fight that died lies: its body's place at its death, and the NPC_ it is on every screen. None: not
    /// dead or not here, or one that flies (it dies in the air and falls: this place is not where it lies). (r1149, corpses.rs SK_DRAGON_LIES: a
    /// flyer killed on the ground lies there as any other.)
    pub fn lies_at(&self, form: u32) -> Option<crate::corpses::Lie> {
        let down = |f: &Foe| crate::corpses::dragon_lies_on() && f.hop.is_none() && !f.air.as_ref().is_some_and(|a| a.airborne());
        let f = self.foes.get(&form).filter(|f| f.dead && (!self.flies(f.base) || down(f)))?;
        let e = self.arenas.get(&f.space)?.state.entities.get(&f.entity)?;
        Some(crate::corpses::Lie { space: f.space, pos: [e.pos.x, e.pos.y, e.pos.z], yaw: e.yaw, base: f.base })
    }

    /// (r1177, corpses.rs `settle`) The ground at `p` in this space's arena, from `lift` over it down to `depth` under it. Outer None: no arena here
    /// that has that ground.
    pub fn floor_at(&self, space: u32, p: [f32; 3], lift: f32, depth: f32) -> Option<Option<f32>> {
        let (a, at) = (self.arenas.get(&space).filter(|a| !a.waits)?, Vec3::new(p[0], p[1], p[2]));
        a.world.covers(at).then(|| a.world.floor_under(at, lift, depth))
    }

    /// Moves a live foe to `pos` in its own space (main.rs `held_at`: the story's spawn takes over where a game's own copy stood). Its
    /// fall guard's ground is the new place. False when it is not the server's here, dead, or `space` is another.
    pub fn place(&mut self, form: u32, space: u32, pos: [f32; 3]) -> bool {
        let Some(f) = self.foes.get_mut(&form) else { return false };
        if f.dead || f.space != space {
            return false;
        }
        let Some(a) = self.arenas.get_mut(&space) else { return false };
        put(&mut a.state, f.entity, pos);
        f.ground = pos;
        true
    }

    /// The forms every game must puppet.
    pub fn puppets(&self) -> Vec<u32> {
        self.foes.keys().copied().collect()
    }

    /// Where the server has a foe: (space, position).
    pub fn pos_of(&self, form: u32) -> Option<(u32, [f32; 3])> {
        let f = self.foes.get(&form)?;
        let e = self.arenas.get(&f.space)?.state.entities.get(&f.entity)?;
        Some((f.space, [e.pos.x, e.pos.y, e.pos.z]))
    }

    /// Whom a foe fights now (an arena entity's kTarget value), for tests and the log.
    pub fn target_of(&self, form: u32) -> i32 {
        self.told_target.get(&form).copied().unwrap_or(0)
    }

    /// (r882, `SK_SERVER_HOSTILE_FACTS`) The server decides combat: its fights tell `target` and its crime fights `hostile`, and a game's
    /// report of either class is refused (main.rs on_state).
    pub fn decides_combat_facts(&self) -> bool {
        self.hostile_facts
    }

    /// (r882) The thief a crime's response is told hostile to (its `hostile` fact's causer), 0 none: for tests and the log.
    pub fn hostile_to(&self, form: u32) -> i32 {
        self.told_hostile.get(&form).copied().unwrap_or(0)
    }

    /// (r882) A foe's `hostile` fact now: the lowest thief of a live crime's response (`only` without NO_PLAYER), 0 otherwise.
    fn hostile_value(f: &Foe) -> i32 {
        if !f.fighting || f.dead {
            return 0;
        }
        f.only.iter().copied().find(|&p| p != NO_PLAYER).map_or(0, i32::from)
    }

    /// (r882) Tells a change of `form`'s `hostile` fact (`told_hostile`); a calm one only once it was told hostile.
    fn tell_hostile(&mut self, form: u32, v: i32, space: u32, o: &mut Vec<Out>) {
        if !self.hostile_facts {
            return;
        }
        let was = self.told_hostile.insert(form, v);
        if was != Some(v) && (v != 0 || was.is_some_and(|w| w != 0)) {
            o.push(Out::Fact("hostile", form, v, space));
        }
        if v == 0 {
            self.told_hostile.remove(&form);
        }
    }

    /// The players in a foe's fight.
    pub fn group_of(&self, form: u32) -> Vec<u16> {
        self.foes.get(&form).map(|f| f.group.clone()).unwrap_or_default()
    }

    /// (r489, for tests) A foe's melee ranges against a player: (both radii, the foe's light attack reach beyond them), as the
    /// controller's CombatInventory keeps them (docs/re/AI.md section 20 "The ranges": optimal = radii + 0.75 x reach, max = radii + reach).
    pub fn melee_ranges(&self, form: u32, player: u16) -> Option<(f32, f32)> {
        let f = self.foes.get(&form)?;
        let a = self.arenas.get(&f.space)?;
        let pe = *a.players.get(&player)?;
        let st = |id: EntityId| a.state.ext.combat.fighters.get(&id).map_or(sk_sim::combat::Stats::unarmed_nord(), |x| x.stats);
        let (ms, ts) = (st(f.entity), st(pe));
        Some((ms.radius + ts.radius, sk_sim::combat::reach(&ms, sk_sim::combat::Kind::Light)))
    }

    pub fn health_of(&self, form: u32) -> Option<f32> {
        let f = self.foes.get(&form)?;
        self.arenas.get(&f.space)?.state.entities.get(&f.entity).map(|e| e.health)
    }

    /// (mq-run round 92) A foe's health as a fraction of its whole (`full`, taken at its first blow: 1.0 before any), what the story's
    /// GetActorValuePercentage reads (main.rs `tick_fights`); None for a form the server does not fight.
    pub fn health_fraction(&self, form: u32) -> Option<f32> {
        let f = self.foes.get(&form)?;
        let h = self.health_of(form)?;
        Some(if f.full > 0.0 { (h / f.full).clamp(0.0, 1.0) } else { 1.0 })
    }

    /// The player who killed a dead foe (0: nobody's kill, or not dead).
    pub fn killer_of(&self, form: u32) -> u16 {
        self.foes.get(&form).filter(|f| f.dead).map(|f| f.killer).or_else(|| self.killers.get(&form).copied()).unwrap_or(0)
    }

    /// (r939, npchealth.rs) `form` died by `killer`'s blow outside any fight, by the server's health for it: never fought again, and
    /// `killer_of` answers for it.
    pub fn died_outside(&mut self, form: u32, killer: u16) {
        self.fallen.insert(form);
        self.killers.insert(form, killer);
    }

    pub fn is_dead(&self, form: u32) -> bool {
        self.foes.get(&form).is_some_and(|f| f.dead)
    }

    /// Restore the campaign's shared death verdict without starting a fight
    /// or attributing another kill. A server retraction releases the guard.
    pub fn ledger_death(&mut self, form: u32, dead: bool) {
        if dead {
            self.fallen.insert(form);
        } else {
            self.fallen.remove(&form);
            self.killers.remove(&form);
        }
    }

    /// (r604) Did the server's fight kill it (dead among the foes, or handed back dead: `fallen`)?
    pub fn fell(&self, form: u32) -> bool {
        self.is_dead(form) || self.fallen.contains(&form)
    }

    /// What a game that joins (or comes back) is told: that fights are on, and every fight's group.
    pub fn on_join(&self, player: u16) -> Vec<Out> {
        if !self.on {
            return Vec::new();
        }
        let mut o = vec![Out::One(player, NS, "on", String::new())];
        for (form, g) in &self.told_group {
            o.push(Out::One(player, NS, "group", group_payload(*form, g)));
        }
        o
    }

    /// (r1008) The living conjured creatures, told to a game that joins or comes back: whose each is and the seconds it has left. Its spawn
    /// alone (main.rs `spawns`) is a wild wolf in that game's engine, a foe of its player's; a dismissed one is in neither.
    pub fn summons_on_join(&self, player: u16, now: f64) -> Vec<Out> {
        self.summons
            .iter()
            .filter(|(k, s)| s.until > now && self.foes.get(k).is_some_and(|f| !f.dead))
            .map(|(k, s)| Out::One(player, NS, "summoned", format!("{k:08X} {} {:08X} {:.0}", s.by, self.foes[k].base, (s.until - now).max(1.0))))
            .collect()
    }

    /// (r1008) Whose living conjured creature `form` is, when a player's blow on it is forgiven: it is the party's ally whatever the striker's
    /// game calls it (its engine has the server's copy as the wolf its record is made from).
    pub fn forgives(&self, form: u32) -> Option<u16> {
        self.summons.get(&form).filter(|_| self.forgive_summons && self.foes.get(&form).is_some_and(|f| !f.dead)).map(|s| s.by)
    }

    /// (r1008) ... nothing comes off it and nobody is told of a blow; every copy is put back to the server's health (the striker's own engine
    /// has taken its blow off its copy).
    fn forgiven(&self, attacker: u16, form: u32, by: u16) -> Vec<Out> {
        println!("fights: #{attacker}'s blow on #{by}'s conjured {form:08X} is forgiven: the party's ally, nothing off its health");
        let e = self.foes.get(&form).and_then(|f| Some((f.full, self.arenas.get(&f.space)?.state.entities.get(&f.entity)?.health)));
        let share = e.filter(|e| e.0 > 0.0).map_or(1.0, |(full, left)| (left / full).clamp(0.0, 1.0));
        vec![Out::All("shieldkin.fight", "hp", format!("{form:08X} {share:.4}"))]
    }

    /// A game's pose stream (space, position).
    /// (r489) The two-state activators the server holds open now (a raised portcullis, an opened gate: the state pipeline's `act2` facts
    /// at 1). Every arena's line of sight and projectiles pass through them (World::set_sight_open); a change is applied to the arenas at
    /// once, a new arena takes the set when it is built. Leg 00k (MQ101 270 -> 280, builds 394-396): the keep's prisoner FE000001 stood
    /// 168 from the host with the opened KeepGate2 000B35AF between them, every attack refused by SimAttackWorld::clear on the gate's
    /// bars as the bank has them (down). SK_FIGHT_SIGHT_ACT2=0: ignored.
    /// The placed references of every arena's cells (ascending, once each): main.rs asks the story which stand out of the way
    /// (createdfoes.rs `held_open`, the one answer the sight world shares) and hands the answer to `set_open_two_state`.
    pub fn placed_refs(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.arenas.values().flat_map(|a| a.placed.iter().copied()).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn set_open_two_state(&mut self, mut forms: Vec<(u32, bool)>) {
        if !self.sight_act2 {
            return;
        }
        forms.sort_unstable();
        forms.dedup();
        if forms == self.sight_open {
            return;
        }
        println!("fights: {} two-state activators held open (form, against its placed state): {:X?}", forms.len(), &forms[..forms.len().min(8)]);
        for a in self.arenas.values_mut() {
            a.world.set_held_open(&forms);
        }
        self.sight_open = forms;
    }

    /// (r970, SK_FIGHT_DOORS) The arenas' doors as the server has them now, and who may open them (main.rs, once a second with the regions').
    pub fn hand_doors(&mut self, truth: &dyn Fn(u32) -> crate::regiondoors::Truth, holds: &dyn Fn(u32, u32) -> bool, opens: &dyn Fn(u32) -> bool) {
        let foes = &self.foes;
        for (&space, a) in self.arenas.iter_mut() {
            let who: Vec<(EntityId, u32)> = foes.iter().filter(|(_, f)| f.space == space).map(|(&form, f)| (f.entity, form)).collect();
            a.doors.hand(&mut a.state, &who, truth, holds, opens);
        }
    }

    pub fn pose(&mut self, player: u16, space: u32, pos: [f32; 3]) {
        self.poses.insert(player, (space, pos));
    }

    pub fn leave(&mut self, player: u16) {
        self.poses.remove(&player);
        for s in self.unshown.values_mut() {
            s.remove(&player);
        }
        self.unshown.retain(|_, s| !s.is_empty());
    }

    fn exterior(&self, space: u32) -> bool {
        // a space the bank has as an interior cell is one; anything else is a worldspace (the client's SpaceOf: the worldspace outdoors)
        !self.data.bank.as_ref().is_some_and(|b| b.has(&CellKey::interior(space)))
    }

    /// (round 436, foeshadow.rs) Where the fights have each player: (id, space, place). Read-only.
    pub fn player_poses(&self) -> Vec<(u16, u32, [f32; 3])> {
        self.poses.iter().map(|(&p, &(s, at))| (p, s, at)).collect()
    }

    /// (round 436, foeshadow.rs) The engine's detection distance cutoff in `space` (AI.md 11.1): what `on_owner_combat` calls reach.
    pub fn sight_cutoff(&self, space: u32) -> f32 {
        self.max_distance(self.exterior(space))
    }

    fn max_distance(&self, exterior: bool) -> f32 {
        sk_sim::ai::detection::max_distance(exterior, false, &sk_sim::ai::detection::ENGINE)
    }

    /// The arena's collision covers the cells around `at` (an exterior from the bank): the world is built again over the cells it had and the
    /// ARENA_REACH block around `at`. One arena per space was built around its first fight only: stall-mq104-70-kill (gym 7e41d463) had it
    /// round the checkpoint's wolves (12989, -54336), and Mirmulnir, taken in 17 000 units off at the watchtower, had no ground under him at
    /// all: he fell and the fall guard put him back up, for good. Bodies are re-placed from the state each tick, so a new world loses nothing.
    fn cover(&mut self, space: u32, at: [f32; 3]) {
        let Some(bank) = &self.data.bank else { return };
        let Some(a) = self.arenas.get_mut(&space) else { return };
        if !a.exterior {
            return;
        }
        let c = CellKey::at(space, at);
        if a.cells.contains(&(c.x, c.y)) {
            return;
        }
        if self.grounds.live() {
            // (r990) the fight goes on over the cells it has; whoever stands outside them is held there till the wider world is in
            self.widen.entry(space).or_default().extend((-ARENA_REACH..=ARENA_REACH).flat_map(|dx| (-ARENA_REACH..=ARENA_REACH).map(move |dy| (c.x + dx, c.y + dy))));
            return;
        }
        let mut want = a.cells.clone();
        want.extend((-ARENA_REACH..=ARENA_REACH).flat_map(|dx| (-ARENA_REACH..=ARENA_REACH).map(move |dy| (c.x + dx, c.y + dy))));
        let cells: Vec<_> = want.iter().filter_map(|&(x, y)| bank.get(&CellKey::exterior(space, x, y))).collect();
        match CellWorld::from_cells(&cells) {
            Ok(mut w) => {
                w.set_held_open(&self.sight_open);
                a.world = Box::new(w);
                a.cells = want;
                a.placed = placed_of(&cells);
                a.seat_doors(&cells, self.data.nav.as_deref());
                if self.nav_on {
                    a.nav = arena_nav(self.data.nav.as_deref(), space, true, &a.cells);
                    a.rt.forget_paths();
                }
                a.seat_drops();
                println!("fights: arena {space:08X} widened to ({:.0}, {:.0}): {} cells of collision from the bank, {} navmeshes", at[0], at[1], cells.len(), a.nav.as_ref().map_or(0, |n| n.set.meshes.len()));
            }
            Err(e) => println!("fights: arena {space:08X}: not widened to ({:.0}, {:.0}) ({e:?})", at[0], at[1]),
        }
    }

    fn arena(&mut self, space: u32, at: [f32; 3], now: f64) -> &mut Arena {
        if self.arenas.contains_key(&space) {
            self.cover(space, at);
        }
        if !self.arenas.contains_key(&space) {
            let exterior = self.exterior(space);
            let mut loaded = BTreeSet::new();
            let mut placed = Vec::new();
            let mut door_cells = Vec::new();
            let waits = self.grounds.live();
            let world: Box<dyn World> = match &self.data.bank {
                Some(_) if waits => {
                    if exterior {
                        let c = CellKey::at(space, at);
                        loaded = (-ARENA_REACH..=ARENA_REACH).flat_map(|dx| (-ARENA_REACH..=ARENA_REACH).map(move |dy| (c.x + dx, c.y + dy))).collect();
                    }
                    Box::new(Open) // (r990: until `ground_step` has its collision; nothing runs on it)
                }
                Some(bank) => {
                    let keys: Vec<CellKey> = if exterior {
                        let c = CellKey::at(space, at);
                        (-ARENA_REACH..=ARENA_REACH).flat_map(|dx| (-ARENA_REACH..=ARENA_REACH).map(move |dy| CellKey::exterior(space, c.x + dx, c.y + dy))).collect()
                    } else {
                        vec![CellKey::interior(space)]
                    };
                    let cells: Vec<_> = keys.iter().filter_map(|k| bank.get(k)).collect();
                    if exterior {
                        loaded = keys.iter().map(|k| (k.x, k.y)).collect();
                    }
                    placed = placed_of(&cells);
                    door_cells = cells.clone();
                    match CellWorld::from_cells(&cells) {
                        Ok(w) => {
                            println!("fights: arena {space:08X} at ({:.0}, {:.0}): {} cells of collision from the bank", at[0], at[1], cells.len());
                            Box::new(w)
                        }
                        Err(e) => {
                            println!("fights: arena {space:08X}: no collision from the bank ({e:?}): the open world (heights kept)");
                            Box::new(Open)
                        }
                    }
                }
                None if self.data.flat => Box::new(CellWorld::flat()),
                None => Box::new(Open),
            };
            let mut rt = match &self.data.assault {
                Some(cat) => Runtime::new(0x5eed_f167 ^ space as u64).with_assault(cat.clone()),
                None => Runtime::new(0x5eed_f167 ^ space as u64),
            };
            rt.set_clear_advance(self.clear_advance);
            rt.set_path_probe(self.path_probe);
            let mut world = world;
            world.set_held_open(&self.sight_open);
            let t0 = (now * TICK_HZ as f64).floor() / TICK_HZ as f64;
            let nav = if self.nav_on { arena_nav(self.data.nav.as_deref(), space, exterior, &loaded) } else { None };
            if self.nav_on && self.data.nav.is_some() {
                println!("fights: arena {space:08X}: {} navmeshes", nav.as_ref().map_or(0, |n| n.set.meshes.len()));
            }
            self.arenas.insert(
                space,
                Arena { space, state: State::new(0x5eed_f167 ^ space as u64), world, rt, seq: Sequencer { next_seq: 1 }, pending: BTreeMap::new(), t0, exterior, players: BTreeMap::new(), next_foe: FOE_BASE, bases: BTreeMap::new(), cells: loaded, nav, placed, doors: Default::default(), waits, unsettled: BTreeMap::new(), later: Vec::new() },
            );
            let store = self.data.nav.as_deref();
            self.arenas.get_mut(&space).unwrap().seat_doors(&door_cells, store);
            self.arenas.get_mut(&space).unwrap().seat_drops();
        }
        self.arenas.get_mut(&space).unwrap()
    }

    /// Take a foe into the server's fights (a puppet from now on), at `pos` in `space`. Nothing if it is already the server's.
    fn adopt(&mut self, form: u32, base: u32, space: u32, pos: [f32; 3], yaw: f32, now: f64, o: &mut Vec<Out>) {
        if self.foes.contains_key(&form) || self.disabled.contains(&form) {
            return;
        }
        if self.fallen.contains(&form) {
            // (dead in the server's fight: the ledger's death stands; a dead actor is never fought again from its record)
            self.stats.refused += 1;
            return;
        }
        let base = if base != 0 { base } else { self.base_of(form) };
        // (round 130) a placed leveled actor is the NPC_ the server rolled for it, the one every game shows
        let base = self.picked.get(&form).copied().unwrap_or(base);
        let dragon = self.data.is_dragon(base);
        let kit = self.data.loadout.and_then(|cat| sk_sim::combat::loadout::load_full(cat, base, self.party_level, form as u64));
        let breath = kit.as_ref().and_then(|l| crate::airfight::breath_of(&l.spells));
        let arms = kit.as_ref().map_or_else(Default::default, crate::present::Arms::of);
        let stats = kit.map(|l| l.stats);
        let entry_floor = self.entry_floor && !dragon && !self.flies(base);
        let hop_on = self.hop_on;
        self.arena(space, pos, now);
        let known = self.ground_known(space, pos);
        let a = self.arenas.get_mut(&space).unwrap();
        // on the arena's ground: a game reports a body a little under the bank's terrain (11-09, the checkpoint's wolf 0009B0DD reported
        // at z 839 where the bank's ground is 923): left there it fell through the world, and every game lost it
        // A foe placed in the air (a dragon's flight placement: Mirmulnir 0005A6CA stands at z 5697, 1800 above the Western Watchtower's
        // rocks) is put on the ground under it: the server has no flight model, and kept up there the fall guard put it back every 1500 units
        // of its fall for good (gym 1dca910d, 'entity 4003 fell to z 4197 (it stood at 5697): put back'), a dragon bobbing in the air on every
        // screen that no player could reach (stall-mq104-70-kill: never killed). On the ground it fights by the same runtime as any foe.
        let placed = pos;
        let pos = if known { a.stand_on(entry_floor, placed) } else {
            a.unsettled.insert(form, None); // (r990: `ground_step` puts it on the ground when the collision is in)
            placed
        };
        if placed[2] - pos[2] > 1500.0 {
            println!("fights: {form:08X} was placed {:.0} above the ground (a flight placement){}", placed[2] - pos[2], if crate::airfight::on() && dragon { ": it fights from the air" } else { "; no flight: on the ground under it" });
        }
        let entity = a.next_foe;
        a.next_foe += 1;
        let mut e = Entity::new(entity, Kind::Npc, form, v3(pos), yaw);
        e.set(flag::GROUNDED, true);
        let s = stats.unwrap_or_else(sk_sim::combat::Stats::unarmed_nord);
        // (r999, SK_FIGHT_FILL_AT_START) as `op::Fighter` fills a new fighter, now: no blow meets one without its record's health and kit
        let filled = self.fill_at_start && sk_sim::combat::stats_ok(&s);
        if filled {
            e.health = s.health * self.scale.0 as f32;
            a.state.ext.combat.fighters.insert(entity, sk_sim::combat::Fighter::new(s));
        }
        a.state.insert(e);
        if let Some(race) = sk_sim::races::Races::installed().npcs.get(&base) {
            a.state.ext.races.insert(entity, *race);
        }
        if !filled {
            a.stamp(op::Fighter { entity, stats: Box::new(s) }.into());
            // (the party's health multiplier, coop.rs scale_for, goes on once the Fighter has filled the record's health: `tick`)
        }
        // (the runtime reads a foe's AI data by its base: without it every foe has confidence 0 and flees at once)
        a.bases.insert(form, base);
        let rt = std::mem::take(&mut a.rt);
        a.rt = rt.with_bases(a.bases.clone());
        a.rt.enlist(entity);
        if dragon && hop_on {
            a.rt.flyer(entity); // (its strike needs no navmesh: sk-sim Runtime::flyer)
        }
        println!(
            "fights: {form:08X} (base {base:08X}{}) is the server's at ({:.0}, {:.0}, {:.0}) in {space:08X}: {}",
            if dragon { ", a dragon" } else { "" },
            pos[0],
            pos[1],
            pos[2],
            if stats.is_some() { "its record's loadout" } else { "no loadout data: the unarmed Nord" }
        );
        if filled {
            println!("fights: {form:08X} is whole from its first moment (SK_FIGHT_FILL_AT_START): {:.1} health, its record's {:.1} x {:.1} for the party", s.health * self.scale.0 as f32, s.health, self.scale.0);
        }
        self.foes.insert(form, Foe { space, pursue: BTreeMap::new(), ground: pos, entity, base, fighting: false, clock: SelectorClock::default(), group: Vec::new(), calm_since: Some(now), unshown_since: None, dead: false, killer: 0, last_blow: None, dragon, action: false, swing_until: 0, drawing: false, arms, full: 0.0, stuck: None, hop: None, air: None, breath: None, burns: BTreeMap::new(), lost: false, ambush: false, met: false, ally: false, prey: false, pair: None, only: BTreeSet::new(), joined: false, fell: false });
        if let (true, true, Some(b), Some(f)) = (crate::airfight::on() && crate::airfight::breath_on(), dragon, breath, self.foes.get_mut(&form)) {
            f.breath = Some(crate::airfight::Shouter::new(b, now));
        }
        // (r934, SK_DRAGON_AIR_FIGHT) a dragon taken in the air fights from there by the engine's flying combat (airfight.rs, `fly_dragons`)
        if crate::airfight::on() && dragon && placed[2] - pos[2] > 1500.0 {
            if let (Some(f), Some(a)) = (self.foes.get_mut(&form), self.arenas.get_mut(&space)) {
                put(&mut a.state, entity, placed);
                f.ground = placed;
                f.air = Some(crate::airfight::Air::new(form, crate::airfight::CS_DRAGON, now));
            }
        } else if known {
            self.may_take_off(form, now); // (r1149; one whose ground is not in yet: `settle`)
        }
        // Out of any furniture: a foe the server fights with stands on its own feet (its batch's furniture is 0), and the seat a game
        // told before the server took it is the server's fact to end, or every game puts the puppet back in that seat (StatePipe's
        // drift put-back of a server NPC's `furn`). stall-mq103-100-take (batch-1117-0402): the Sanctum boss's coffin 000480B7, told
        // by the games at load, stayed in the ledger; every game re-seated him in it mid-fight, he died holding it, and a corpse
        // holding a "disables activation" furniture is no pick target (CrosshairPickData Valid, +0x3BB210): nobody could loot the stone.
        o.push(Out::Fact("furn", form, 0, space));
        o.push(Out::Puppets);
    }

    /// Start `form`'s fight (a request or a sighting), on `target` (a player id) if given; the selector picks from its group otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn start(&mut self, form: u32, base: u32, at: Option<(u32, [f32; 3])>, target: Option<u16>, now: f64, why: &str) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on || self.disabled.contains(&form) {
            return o;
        }
        if !self.foes.contains_key(&form) {
            let base = if base != 0 { base } else { self.base_of(form) };
            let Some((space, pos)) = at.or_else(|| {
                // never reported: its placed position, in the space of the player it fights
                let p = target.and_then(|t| self.poses.get(&t)).map(|p| p.0).filter(|&s| s != 0)?; // (space 0: not known yet)
                self.data.refs.get(&form).map(|r| (p, r.1))
            }) else {
                self.stats.refused += 1;
                println!("fights: {form:08X}: a fight asked ({why}) but no game has it and it is not a placed actor: not started");
                return o;
            };
            self.adopt(form, base, space, pos, 0.0, now, &mut o);
        }
        // An explicit story start still arms the encounter. Let the group choose a
        // visible player if the suggested one has reported this actor missing.
        let target = target.filter(|&id| self.can_target_player(form, id));
        let Some(f) = self.foes.get_mut(&form) else { return o };
        if f.dead {
            return o;
        }
        let met = self.met_at_start && target.and_then(|t| self.poses.get(&t)).is_some_and(|p| p.0 == f.space); // (r1068)
        if self.held_out.remove(&form) {
            println!("fights: {form:08X} is held out of the fight no more: {why}"); // (r1040)
        }
        let (space, entity) = (f.space, f.entity);
        if !f.fighting {
            f.met = false;
            self.stats.started += 1;
            self.starts.note_why(form, why); // (round 436: counted by who began it)
            o.push(Out::Combat { form, fighting: true });
        }
        f.met |= met;
        f.fighting = true;
        f.calm_since = None;
        f.lost = false;
        if let Some(t) = target {
            f.pursue.insert(t, now + PURSUE_FOR);
        }
        self.join_players(space, now, &mut o);
        let down: Vec<u16> = target.into_iter().filter(|&t| self.lies_down(t)).collect(); // (r1122: the group picks one who stands)
        let a = self.arenas.get_mut(&space).unwrap();
        let te = target.filter(|t| !down.contains(t)).and_then(|t| a.players.get(&t).copied());
        if let Some(te) = te {
            a.rt.engage(entity, te);
            let secs = a.secs() as f32;
            self.foes.get_mut(&form).unwrap().clock.chose(te, secs);
        }
        println!("fights: {form:08X} starts its fight ({why}){}", target.map_or(String::new(), |t| format!(" on #{t}")));
        o
    }

    /// (the gym's fixture, gymfixture.rs `foe`) `form` is the server's, put on the ground `off` (x, y) from where player `near` stands and
    /// in its fight there: a scene's pre-state set by the authority, the same in every game (its copies are puppets at the server's place).
    /// combat-continuity-checkpoint (batch-1109-1751): the save's wolves ran to a ledge 1100 units below the party with no way up, and a
    /// game's `player.moveto` of a wolf it had not loaded never landed. Nothing when the player's place is not known yet.
    pub fn place_near(&mut self, form: u32, near: u16, off: [f32; 3], now: f64) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on {
            return o;
        }
        let Some(&(space, p)) = self.poses.get(&near).filter(|p| p.0 != 0) else {
            self.stats.refused += 1;
            println!("fights: {form:08X} near #{near}: that player's place is not known: not placed");
            return o;
        };
        let want = [p[0] + off[0], p[1] + off[1], p[2]];
        if self.foes.get(&form).is_some_and(|f| f.space != space) {
            self.stats.refused += 1;
            println!("fights: {form:08X} near #{near}: it fights in another space: not placed");
            return o;
        }
        if let Some(f) = self.foes.get(&form) {
            let (entity, dead) = (f.entity, f.dead);
            if dead {
                return o;
            }
            self.cover(space, want);
            let known = self.ground_known(space, want);
            let a = self.arenas.get_mut(&space).unwrap();
            if !known {
                a.unsettled.insert(form, None); // (r990)
            }
            let at = ground_at(a.world.as_mut(), want).unwrap_or(want);
            put(&mut a.state, entity, at);
            self.foes.get_mut(&form).unwrap().ground = at;
        } else {
            let base = self.base_of(form);
            self.adopt(form, base, space, want, 0.0, now, &mut o);
        }
        println!("fights: {form:08X} placed beside #{near} ({:+.0}, {:+.0}) by the gym's fixture", off[0], off[1]);
        // (r936) a dragon put up in the air fights from there, as one the story has flying (`engage_landing_flyers`)
        if off[2] > 0.0 && crate::airfight::on() {
            if let (Some(f), Some(a)) = (self.foes.get_mut(&form).filter(|f| f.dragon), self.arenas.get_mut(&space)) {
                let up = [want[0], want[1], want[2] + off[2]];
                put(&mut a.state, f.entity, up);
                f.ground = up;
                f.air = Some(crate::airfight::Air::new(form, crate::airfight::CS_DRAGON, now));
            }
        }
        o.extend(self.start(form, 0, None, None, now, "the gym's fixture"));
        o
    }

    /// The authority disabled `form` (the gym's `disable` fixture, gymfixture.rs): out of the world, so out of the fights. It leaves its
    /// arena at once (no more swings: an npchit from an actor no game shows is a blow from nowhere) and is never adopted again until
    /// enabled. nav-trap-hall-full (batch-1117-0225): the hall's draugr, disabled in every game, would still have been the server's foes.
    pub fn disable(&mut self, form: u32) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.disabled.insert(form) {
            return o;
        }
        let Some(f) = self.foes.remove(&form) else { return o };
        if f.fighting {
            self.stats.ended += 1;
        }
        if let Some(a) = self.arenas.get_mut(&f.space) {
            a.rt.disengage(f.entity);
            a.state.entities.remove(&f.entity);
        }
        if self.told_target.remove(&form).is_some_and(|v| v != 0) {
            o.push(Out::Fact("target", form, 0, f.space));
        }
        self.tell_hostile(form, 0, f.space, &mut o);
        if self.told_group.remove(&form).is_some_and(|g| !g.is_empty()) {
            o.push(Out::All(NS, "group", group_payload(form, &[])));
        }
        println!("fights: {form:08X} disabled by the authority: out of its fight");
        o.push(Out::Puppets);
        o
    }

    /// The authority enabled `form` again: a fight may take it as before.
    pub fn enable(&mut self, form: u32) {
        self.disabled.remove(&form);
    }

    /// (r1040) Is `form` held out of the fight by the gym's `hold near`? It starts none on sight.
    pub fn is_held_out(&self, form: u32) -> bool {
        self.held_out.contains(&form)
    }

    /// (r1040, the gym's fixture, gymfixture.rs `hold near`) Everybody hostile to the party within `reach` of a player now is held out of the
    /// fight: whom the server fights (its fight ends by `stop`, as a script's StopCombat ends one, and every game hears it), and whom of
    /// `cands` (those the server runs that are not in its fights) would start one on sight. Each stays where it is, as it is. The holds
    /// last until this server restarts or something puts the character back in a fight by name (`start`). `also`: held wherever they stand;
    /// `except`: never. A fight between two characters with no player in it is the story's and is left alone. -> what to say, what to send.
    pub fn hold_near(&mut self, reach: f32, also: &[u32], except: &[u32], cands: &[crate::createdfoes::Standing], now: f64) -> (Vec<String>, Vec<Out>) {
        let (mut say, mut o) = (Vec::new(), Vec::new());
        let players = self.player_poses();
        let near = |space: u32, p: [f32; 3]| players.iter().any(|x| x.1 == space && (0..3).map(|i| (x.2[i] - p[i]).powi(2)).sum::<f32>() <= reach * reach);
        let mut who: BTreeMap<u32, (u32, u32, [f32; 3])> = BTreeMap::new();
        for (&form, f) in self.foes.iter().filter(|(k, f)| !f.dead && !f.ally && !except.contains(k)) {
            let Some((space, pos)) = self.pos_of(form) else { continue };
            if !also.contains(&form) && !near(space, pos) {
                continue;
            }
            if f.fighting && f.only.contains(&NO_PLAYER) {
                say.push(format!("not held {form:08X} (base {:08X}): its fight is with another character, not the party", f.base));
                continue;
            }
            who.insert(form, (f.base, space, pos));
        }
        for s in cands.iter().filter(|s| !except.contains(&s.r) && !self.foes.contains_key(&s.r)) {
            let hostile = || self.starts_on_sight_of(s.r, s.base, &s.live) || self.aggro_radii_of(s.r, s.base, &s.live).is_some() || self.hostile_with(s.base, &s.live);
            if also.contains(&s.r) || (near(s.space, s.pos) && hostile()) {
                who.insert(s.r, (s.base, s.space, s.pos));
            }
        }
        for (form, (base, space, p)) in who {
            let had = !self.held_out.insert(form);
            self.placed_pending.remove(&form);
            self.enabled_pending.remove(&form);
            let fought = self.foes.get(&form).is_some_and(|f| f.fighting);
            if fought {
                o.extend(self.stop(form, now, "the gym's fixture holds it out of the fight"));
            }
            let how = if fought { "its fight ended" } else if had { "held already" } else { "it had no fight" };
            say.push(format!("held {form:08X} (base {base:08X}) at ({:.0}, {:.0}, {:.0}) in {space:08X}: {how}", p[0], p[1], p[2]));
        }
        (say, o)
    }

    /// End `form`'s fight (StopCombat): it stands down; handed back once calm for RELEASE_AFTER.
    pub fn stop(&mut self, form: u32, now: f64, why: &str) -> Vec<Out> {
        self.story_held.remove(&form); // (the story ended its fight: handed back once calm, as before)
        let Some(f) = self.foes.get_mut(&form) else { return Vec::new() };
        if f.ambush {
            f.ambush = false;
            f.lost = false; // StopCombat while calm must cancel regain as well.
        }
        f.pursue.clear();
        let was = f.fighting;
        if f.fighting {
            self.stats.ended += 1;
        }
        f.fighting = false;
        f.calm_since.get_or_insert(now);
        if let Some(a) = self.arenas.get_mut(&f.space) {
            a.rt.disengage(f.entity);
        }
        println!("fights: {form:08X} stops ({why})");
        if was { vec![Out::Combat { form, fighting: false }] } else { Vec::new() }
    }

    /// The foes in a fight now (main.rs: which of them the story keeps, `kept`).
    pub fn foe_forms(&self) -> Vec<u32> {
        self.foes.keys().copied().collect()
    }

    /// (mq-run round 303) The dragons this fights, alive: (form, its hop's landing spot while it flies one: HOP_FLIGHT over what it
    /// can't walk). The flight-state stream's source for a fight's dragon (flyers.rs `fly_states`): 2 in a hop, 0 on the ground.
    /// (r934) with its flying fight's state and goal when it has one (airfight.rs).
    pub fn dragon_flights(&self) -> Vec<(u32, i32, Option<[f32; 3]>)> {
        let one = |f: &Foe| match (f.hop, &f.air) {
            (Some((_, to, _, _)), _) => (2, Some(to)),
            (None, Some(a)) => (a.state(), a.goal()),
            (None, None) => (0, None),
        };
        self.foes.iter().filter(|(_, f)| f.dragon && !f.dead).map(|(&a, f)| { let (s, to) = one(f); (a, s, to) }).collect()
    }

    /// `form` dies by the server's decision, unless the story keeps it (`kept`: then it falls, `keep_down`); `killer` the player credited
    /// (0: the last player who hurt it within ASSIST_WINDOW, else nobody).
    pub fn kill(&mut self, form: u32, killer: u16, now: f64, why: &str) -> Vec<Out> {
        // (an ally of the party, `take_ally`: the story's Companions are essential or protected, which no blow but the player's kills in
        // the engine; the server's fight has it fall, never die, as a kept story NPC)
        // ((r979) a conjured creature is no Companion: it dies)
        if self.kept.contains(&form) || self.foes.get(&form).is_some_and(|f| f.ally && !f.prey && !self.summons.contains_key(&form)) {
            return self.keep_down(form, now, why);
        }
        self.kill_now(form, killer, now, why)
    }

    /// A story NPC the story keeps, struck down (`kept`): never dead. Its fight ends (it stands down, calm, as a yielding essential),
    /// its health is put back to a quarter and told to every game (the `hp` stream), and no `death` fact is ever made: the same on
    /// every screen, and the story's OnDeath never runs.
    pub fn keep_down(&mut self, form: u32, now: f64, why: &str) -> Vec<Out> {
        let Some(f) = self.foes.get(&form).filter(|f| !f.dead) else { return Vec::new() };
        let (space, entity, full) = (f.space, f.entity, f.full);
        let mut o = self.stop(form, now, "the story keeps it: down, not dead");
        if let Some(e) = self.arenas.get_mut(&space).and_then(|a| a.state.entities.get_mut(&entity)) {
            let full = if full > 0.0 { full } else { e.health.max(1.0) };
            e.health = (full * KEPT_SHARE).max(1.0);
            e.set(flag::DEAD, false);
            o.push(Out::All("shieldkin.fight", "hp", format!("{form:08X} {:.4}", KEPT_SHARE)));
        }
        self.stats.kept += 1;
        self.downed.push(form);
        if let Some(f) = self.foes.get_mut(&form) {
            f.fell = true;
        }
        println!("fights: {form:08X} kept ({why}): a story NPC falls, never dies; its fight ends");
        o
    }

    fn kill_now(&mut self, form: u32, killer: u16, now: f64, why: &str) -> Vec<Out> {
        let mut o = Vec::new();
        let Some(f) = self.foes.get_mut(&form) else { return o };
        if f.dead {
            return o;
        }
        f.dead = true;
        f.fighting = false;
        f.calm_since = Some(now);
        self.fallen.insert(form);
        let killer = if killer != 0 { killer } else { f.last_blow.filter(|(_, at)| now - at <= ASSIST_WINDOW).map_or(0, |(p, _)| p) };
        f.killer = killer;
        let (space, entity, base, dragon) = (f.space, f.entity, f.base, f.dragon);
        let mut at = [0.0; 3];
        if let Some(a) = self.arenas.get_mut(&space) {
            a.rt.disengage(entity);
            if let Some(e) = a.state.entities.get_mut(&entity) {
                e.health = 0.0;
                e.set(flag::DEAD, true);
                at = [e.pos.x, e.pos.y, e.pos.z];
            }
        }
        self.stats.kills += 1;
        println!("fights: {form:08X} dies ({why}){}", if killer != 0 { format!(", by #{killer}") } else { ", nobody's kill".into() });
        if crate::barks::combat_on() {
            o.push(Out::Bark { npc: form, space, sub: sk_sim::ai::barks::SUB_DEATH, target: killer, hit: None }); // (r899, SE 38352)
        }
        o.push(Out::Fact("death", form, 1, space));
        if killer != 0 {
            o.push(Out::Killed { victim: form, base, killer, level: self.party_level });
        }
        if dragon {
            // a random dragon's soul is whoever was there: every player in its space within the detection's cutoff, once each
            let r = self.max_distance(self.exterior(space));
            let there: Vec<u16> = self.poses.iter().filter(|(_, (s, p))| *s == space && dist2(*p, at) <= r * r).map(|(&id, _)| id).collect();
            for p in there {
                if self.souls.insert((form, p)) {
                    self.stats.souls += 1;
                    println!("fights: {form:08X}'s soul goes to #{p}");
                    o.push(Out::Soul { player: p, victim: form });
                }
            }
        }
        o
    }

    /// A player's blow on a foe of the server's (hits.rs checked it; the attacker's engine computed `dmg`): off the server's health.
    pub fn blow(&mut self, attacker: u16, form: u32, dmg: f32, now: f64) -> Vec<Out> {
        if let Some(by) = self.forgives(form) {
            return self.forgiven(attacker, form, by);
        }
        let Some(f) = self.foes.get_mut(&form).filter(|f| !f.dead) else { return Vec::new() };
        f.last_blow = Some((attacker, now));
        let turned = f.pair.is_some() && f.only.remove(&NO_PLAYER); // (r1021: a story's foe, the party's from its first blow)
        if f.only.remove(&NO_PLAYER) {
            // (round 295) an NPC fight's foe struck by a player: the engine's victim's turn takes the striker into its fight
            f.only.insert(attacker);
        }
        let (space, entity, fighting) = (f.space, f.entity, f.fighting || f.ally); // (the party's ally struck by a player: no assault response, it fights the foes only)
        let Some(a) = self.arenas.get_mut(&space) else { return Vec::new() };
        if a.waits {
            a.later.push((attacker, form, dmg, None)); // (r990: `land_later`)
            let mut o: Vec<Out> = turned.then_some(Out::Turned { form }).into_iter().collect();
            if !fighting {
                o.extend(self.start(form, 0, None, Some(attacker), now, "struck"));
            }
            return o;
        }
        let Some(e) = a.state.entities.get_mut(&entity) else { return Vec::new() };
        let before = e.health;
        e.health -= dmg.max(0.0);
        let left = e.health;
        self.stats.blows += 1;
        let full = match self.foes.get_mut(&form) {
            Some(f) => {
                if f.full <= 0.0 {
                    f.full = before.max(1.0);
                }
                f.full
            }
            None => before.max(1.0),
        };
        // (each player's blow and the health left: a fight nobody finishes says how far it got, stall-mq104-70-kill)
        println!("fights: {form:08X} struck by #{attacker} for {:.1}: {left:.1} left", dmg.max(0.0));
        let mut o: Vec<Out> = turned.then_some(Out::Turned { form }).into_iter().collect();
        // the server's health on every game's copy (a stream, latest wins: the client's Harm.cpp shows it as the fraction of the copy's own
        // maximum; no game's engine changes a puppet's health but our player's own blow, PuppetRules.h HitHarm)
        if left > 0.0 {
            o.push(Out::All("shieldkin.fight", "hp", format!("{form:08X} {:.4}", (left / full).clamp(0.0, 1.0))));
            if crate::barks::combat_on() {
                o.push(Out::Bark { npc: form, space, sub: sk_sim::ai::barks::SUB_HIT, target: attacker, hit: Some((dmg.max(0.0), full)) }); // (r899, SE 37633)
            }
        }
        if !fighting {
            // the assault response: struck, it turns on the attacker (ai::fight on_events does the same for a blow inside the sim)
            o.extend(self.start(form, 0, None, Some(attacker), now, "struck"));
        }
        if left <= 0.0 {
            o.extend(self.kill(form, attacker, now, "its health ran out"));
        }
        o
    }

    /// (r971) Where the server has each living foe it fights: (form, space, position), for a shout's cone.
    pub fn places(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.foes.iter().filter(|(_, f)| !f.dead).filter_map(|(&form, _)| self.pos_of(form).map(|(s, p)| (form, s, p))).collect()
    }

    /// (r971) A spell's second actor value off a foe: frost's stamina, shock's magicka (docs/re/MAGIC.md 3).
    pub fn drain(&mut self, form: u32, stamina: f32, magicka: f32) {
        if self.forgives(form).is_some() {
            return;
        }
        let Some(f) = self.foes.get(&form).filter(|f| !f.dead) else { return };
        let (space, entity) = (f.space, f.entity);
        if let Some(x) = self.arenas.get_mut(&space).and_then(|a| a.state.ext.combat.fighters.get_mut(&entity)) {
            x.stamina = (x.stamina - stamina).max(0.0);
            x.magicka = (x.magicka - magicka).max(0.0);
        }
    }

    /// (r971, 4.6) A player's shout word on a foe the server fights: its damage off the server's health, its stagger, and a push
    /// word's knock-down (docs/re/RAGDOLL.md 2; every flier's race refuses it). The foe is out of the fight while it lasts. A
    /// stand-in: DOWN_SECS for the fall and the get-up, since these arenas run no ragdoll to time them.
    pub fn shouted(&mut self, by: u16, form: u32, dmg: f32, stagger: f32, push: f32, now: f64) -> Vec<Out> {
        const DOWN_SECS: f32 = 3.0;
        if let Some(whose) = self.forgives(form) {
            return self.forgiven(by, form, whose); // (r1008: no stagger, no knock-down)
        }
        if let Some(a) = self.foes.get(&form).filter(|f| !f.dead).and_then(|f| self.arenas.get_mut(&f.space)).filter(|a| a.waits) {
            a.later.push((by, form, dmg, Some((stagger, push)))); // (r990: `land_later`)
            return if self.fighting(form) { Vec::new() } else { self.start(form, 0, None, Some(by), now, "struck") };
        }
        let flies = self.flies(self.base_of(form));
        let mut o = self.blow(by, form, dmg, now);
        let Some(f) = self.foes.get(&form).filter(|f| !f.dead) else { return o };
        let (space, entity) = (f.space, f.entity);
        let from = self.poses.get(&by).map(|p| p.1).unwrap_or_default();
        let Some(a) = self.arenas.get_mut(&space) else { return o };
        let tick = a.state.tick;
        let Some(x) = a.state.ext.combat.fighters.get_mut(&entity) else { return o };
        let mag = if x.staggered(tick) { 0.0 } else { sk_sim::combat::word_stagger(&x.stats, false, stagger) };
        let down = push > 0.0 && !flies;
        if !down && mag <= 0.0 {
            return o;
        }
        let secs = if down { DOWN_SECS } else { sk_sim::combat::STAGGER_TIME };
        x.stagger_until = x.stagger_until.max(tick + (secs * TICK_HZ as f32) as Tick);
        x.swing = None;
        x.casting = None;
        x.blocking = false;
        if down {
            println!("fights: {form:08X} knocked down by #{by}'s shout (push {push:.0}): the server's, for {secs:.1} s");
            o.push(Out::All("shieldkin.fight", "knock", format!("{form:08X} {push:.1} {:.0} {:.0} {:.0} {secs:.1}", from[0], from[1], from[2])));
        } else {
            println!("fights: {form:08X} staggered {mag:.2} by #{by}'s shout: the server's");
        }
        o.push(Out::Show(space, sk_sim::present::Show::Anim { actor: form, event: "staggerStart".into() }));
        o
    }

    /// The story enabled `form` (a fragment's `Enable`, routed to every game). A foe of the players the story brings into the world is the
    /// server's from that moment, before any game's engine runs its own copy: mq-run round 44 measured 7 s in which each game's engine
    /// flew its own Mirmulnir (0005A6CA, MQ104 60's Fragment_25) at three different places before the first game's combat report
    /// (`on_owner_combat`) adopted him. A dragon (it comes for the party: the story's enable is its attack) starts its fight at once on the
    /// nearest player within the flying detection cutoff; any other foe once a player is within the cutoff (the stand-in for detection,
    /// as `story_turned`). With no player in reach yet it waits up to ENABLED_WAIT for one. A friend of the players (a story-friendly
    /// dragon, a follower) is never taken. `at`: where the story has it come down (a dragon's forced landing marker, MQ104 60's
    /// SetForcedLandingMarker 0005A6D1 by the Western Watchtower: he is placed 23 000 units south, in the air, and flies there), else
    /// where the story has it (Story::ref_place).
    pub fn story_enabled(&mut self, form: u32, at: Option<(u32, [f32; 3])>, now: f64) -> Vec<Out> {
        self.disabled.remove(&form);
        if !self.on || !self.take_enabled || form >= 0xFF00_0000 || self.foes.contains_key(&form) {
            return Vec::new();
        }
        let base = self.base_of(form);
        let Some((space, pos)) = at.filter(|a| a.0 != 0) else { return Vec::new() };
        if base == 0 || !self.hostile_now(form) {
            return Vec::new();
        }
        self.enabled_pending.insert(form, (now + ENABLED_WAIT, space, pos));
        self.take_enabled_now(form, now)
    }

    /// The story disabled `form`: out of the fights (`disable`), and no longer waiting to be taken.
    pub fn story_disabled(&mut self, form: u32) -> Vec<Out> {
        self.enabled_pending.remove(&form);
        if self.foes.get(&form).is_some_and(|f| f.dead) {
            return Vec::new();
        }
        self.disable(form)
    }

    fn take_enabled_now(&mut self, form: u32, now: f64) -> Vec<Out> {
        if self.foes.contains_key(&form) || self.disabled.contains(&form) {
            self.enabled_pending.remove(&form);
            return Vec::new();
        }
        let Some(&(_, space, pos)) = self.enabled_pending.get(&form) else { return Vec::new() };
        if self.story_lands(form) {
            return Vec::new(); // (round 114: kept pending; the story lands it, `take_story_combat`)
        }
        let base = self.base_of(form);
        let dragon = self.data.is_dragon(base);
        let r = sk_sim::ai::detection::max_distance(self.exterior(space), dragon, &sk_sim::ai::detection::ENGINE);
        let near = self.poses.iter().filter(|(_, (s, _))| *s == space).map(|(&id, (_, p))| (id, dist2(*p, pos))).filter(|&(_, d)| d <= r * r).min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((target, d)) = near else { return Vec::new() };
        self.enabled_pending.remove(&form);
        println!(
            "fights: {form:08X} (base {base:08X}{}): the story enabled it at ({:.0}, {:.0}), #{target} {:.0} away: the server's from its enable, before any game's engine runs it",
            if dragon { ", a dragon" } else { "" },
            pos[0],
            pos[1],
            d.sqrt()
        );
        let out = self.start(form, base, Some((space, pos)), Some(target), now, "the story enabled it, a player in reach");
        if self.hold_enabled && !self.exterior(space) {
            if let Some(f) = self.foes.get_mut(&form) {
                f.ambush = true;
            }
        }
        out
    }

    /// Its race flies (RACE DATA flag Flies, races.txt: DragonRace and AlduinRace; `is_dragon` reads the race's name and misses AlduinRace).
    pub fn flies(&self, base: u32) -> bool {
        self.data.races.npcs.get(&base).and_then(|r| self.data.races.get(*r)).is_some_and(|r| r.flags & crate::flyers::RACE_FLIES != 0)
    }

    /// (mq-run round 114) A flyer whose landing is the story's: the story set it a forced landing marker (`note_landing`) or set it on the
    /// players by StartCombat (`story_combat`), and it is not the server's yet. Only `take_story_combat` takes it, once the story grounds it:
    /// every other way in (the story's faction / Aggression turn, its enable, an owner's target or combat report) would put it on the
    /// ground under its flight placement at once (`adopt`: the server's fights have no flight), on every screen, while the story still has
    /// it flying. Leg 11 on a1673337 (batch-1129-1903): MQ206 120's turn (`story_turned`) took 0004424B and grounded him at (56513,
    /// -44696, 33352), a cliff 2800 under the summit; every game showed him there, the host and Bjorn went after him and fell off the
    /// summit (`TRAPPED: fell 5419`), and his blows downed the players while 140 waited for a Dragonrend at a flyer.
    pub fn story_lands(&self, form: u32) -> bool {
        self.landing_wait
            && (self.landings.contains_key(&form) || self.placed_pending.contains_key(&form))
            && !self.foes.contains_key(&form)
            && self.flies(self.base_of(form))
            && !self.stands_held(form) // (r742) a dragon the story holds on the ground is no landing (`HELD_DRAGON_STANDS`)
    }

    /// (mq-run round 103) The story's `StartCombat` on the player, on a placed actor (a quest's alias of a placed reference, not a created
    /// one: `story_foe` takes those). MQ206 120's fragment: `Alduin.StartCombat(Game.GetPlayer())` on 0004424B (alias 61), an essential
    /// actor no game's report made the server's: his health, his fall and so phase 11's IsBleedingOut were each game's engine's, which no
    /// game reports (round 99's stated gap). The fight is the server's: taken at once where the story has it (`take_story_combat`), on the
    /// nearest player in its space (Papyrus StartCombat on the player sends it after them, at any distance).
    pub fn story_combat(&mut self, form: u32, now: f64) {
        if !self.on || !self.take_placed || form == 0 || form >= 0xFD00_0000 || self.foes.contains_key(&form) || self.fallen.contains(&form) {
            return;
        }
        if self.placed_pending.insert(form, now).is_none() {
            println!("fights: {form:08X}: the story set it on the players (StartCombat): the server's fight once it can take it");
        }
    }

    /// (mq-run round 299) The forced landing marker the story set for `actor` (`note_landing`), if any.
    pub fn landing_marker(&self, actor: u32) -> Option<u32> {
        self.landings.get(&actor).copied()
    }

    /// The story's `SetForcedLandingMarker` on `actor`: a grounded flyer comes down there (`take_story_combat`).
    pub fn note_landing(&mut self, actor: u32, marker: u32) {
        if marker != 0 {
            self.landings.insert(actor, marker);
        }
    }

    /// (r742) The story actors' puppets on the ground as the story left them, each pass: raised from its restraint and flown by no
    /// server flight (`StoryActors::foe_bodies` among `raised`).
    pub fn set_held_ground(&mut self, forms: impl IntoIterator<Item = u32>) {
        self.held_ground = forms.into_iter().collect();
    }

    /// (r1124) The flyers the server flies out of combat, each pass before `engage_landing_flyers`: `may`, all it would fly
    /// (flyers.rs `server_flyers`), and `now`, those a flight of its has at this moment.
    pub fn set_server_flown(&mut self, may: impl IntoIterator<Item = u32>, now: impl IntoIterator<Item = u32>) {
        self.server_flown = (may.into_iter().collect(), now.into_iter().collect());
    }

    /// (r742) A flyer the story holds on the ground: a puppet of the story actors it raised from its
    /// restraint that no server flight flies now (`held_ground`), with no StartCombat of the story's pending (that one stays
    /// `take_story_combat`'s, round 114). See `HELD_DRAGON_STANDS` for the rule and the run behind it.
    pub fn stands_held(&self, form: u32) -> bool {
        self.held_ground.contains(&form) && !self.placed_pending.contains_key(&form)
    }

    /// (r742) A flyer the players' foe as the story has it now (`live`: Story::live_of_ref, the factions, Aggression and reactions its
    /// scripts left, read from the story's model as serverfoes.rs reads them): main.rs and the leg replay keep such a raised dragon the
    /// story actors' puppet after its scene (storyactors.rs `raised_held`), for `stands_held` and the server's fight.
    pub fn held_foe_flyer(&self, form: u32, live: &Live) -> bool {
        let base = self.base_of(form);
        self.flies(base) && self.data.hostile_live(base, live)
    }

    /// The placed actors the story set on the players (`story_combat`) that can be taken now: `locate` is where the story has a reference
    /// (Story::ref_place): a grounded flyer's forced landing marker when the story set one (`note_landing`), else the actor's own place;
    /// `grounded` whether the story grounded it (Story::grounded_since). A flyer still in the air
    /// waits for its landing: the server's fights have no flight model (`adopt` puts a foe placed in the air on the ground), so taking it
    /// airborne would ground it on every screen before the story does (MQ206: Alduin flies until Dragonrend's Prevent Flying, 180). One
    /// with no player in its space waits too. A stand-in, named: the engine's flying combat (strafing, landing on its own) is not
    /// decompiled, so a flyer the story never grounds is never taken this way (its owner's combat report, `on_owner_combat`, still is).
    pub fn take_story_combat(&mut self, now: f64, locate: &dyn Fn(u32) -> Option<(u32, [f32; 3])>, grounded: &dyn Fn(u32) -> bool) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on || self.placed_pending.is_empty() {
            return o;
        }
        for form in self.placed_pending.keys().copied().collect::<Vec<_>>() {
            if self.foes.contains_key(&form) || self.fallen.contains(&form) {
                self.placed_pending.remove(&form);
                continue;
            }
            if self.disabled.contains(&form) {
                continue;
            }
            let base = self.base_of(form);
            let flies = self.flies(base);
            if flies && !grounded(form) {
                continue;
            }
            let land = self.landings.get(&form).copied().filter(|_| flies);
            let Some((space, pos)) = land.and_then(|m| locate(m)).or_else(|| locate(form)).filter(|p| p.0 != 0) else { continue };
            let near = self.poses.iter().filter(|(_, (s, _))| *s == space).map(|(&id, (_, p))| (id, dist2(*p, pos))).min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((target, _)) = near else { continue };
            self.placed_pending.remove(&form);
            o.extend(self.start(form, base, Some((space, pos)), Some(target), now, "the story's StartCombat on the player"));
            if self.story_hold && self.foes.contains_key(&form) {
                self.story_held.insert(form);
            }
        }
        o
    }

    /// (mq-run round 166, `SK_STORY_FLYER_ENGAGE=0` off) A flyer the story enabled with a forced landing marker and never set on the
    /// players by StartCombat engages them on its own: the engine's combat starts on its detection (its Aggression toward the players,
    /// `hostile_now`), as Mirmulnir's does at the Western Watchtower (MQ104 60's Fragment_25: Enable + SetForcedLandingMarker 0005A6D1, no
    /// StartCombat; his alias's OnCombatStateChanged sets 65, and only 65's fragment makes MQ104DragonFaction the players' enemy). So
    /// once a player is within a dragon's detection distance of where the story has it (`locate`) or of its landing marker (its patrol
    /// flight there, PF_MQ104DragonPatrol 0003F515, is not flown: a stand-in) and it is enabled (`enabled`), its fight
    /// is the server's, taken at its landing marker on that player (Out::Combat: its scripts' OnCombatStateChanged). Before round 166 only
    /// a game's combat report (`on_owner_combat`, refused while the story lands it) or a StartCombat took it: in the headless leg never.
    /// **Stand-in, named:** the engine's flying combat (strafing passes, breath, the decision to land) is not decompiled; the landing is
    /// at once (flyers.rs `Aloft` flies the story's grounded dragons' orbit only for a flight the story itself ran).
    pub fn engage_landing_flyers(&mut self, now: f64, locate: &dyn Fn(u32) -> Option<(u32, [f32; 3])>, enabled: &dyn Fn(u32) -> bool) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on || !self.take_placed || self.landings.is_empty() || std::env::var("SK_STORY_FLYER_ENGAGE").is_ok_and(|v| v == "0") {
            return o;
        }
        for (form, marker) in self.landings.clone() {
            // (r1149) the story's forced landing marker of one whose fight began on the ground: where he comes down once he is hurt (`Air::down`)
            if let Some(f) = self.foes.get(&form).filter(|f| f.air.is_some() && crate::airfight::takes_off_on()) {
                if let Some((_, at)) = locate(marker).filter(|p| p.0 == f.space) {
                    self.air_markers.entry(form).or_insert(at);
                }
            }
            if self.foes.contains_key(&form) || self.fallen.contains(&form) || self.disabled.contains(&form) || self.held_out.contains(&form) || self.placed_pending.contains_key(&form) {
                continue;
            }
            if self.stands_held(form) {
                continue; // (r742) no landing stand-in for a dragon the story holds on the ground: the turn takes it where it stands
            }
            let base = self.base_of(form);
            if !self.flies(base) || !enabled(form) || !self.hostile_now(form) {
                continue;
            }
            let Some((space, at)) = locate(form).filter(|p| p.0 != 0) else { continue };
            let Some(land) = locate(marker).filter(|p| p.0 == space) else { continue };
            let r = sk_sim::ai::detection::max_distance(self.exterior(space), true, &sk_sim::ai::detection::ENGINE);
            // (r1124) one the server flies there needs no stand-in: he meets the party in flight, from his own body
            let mut flown = false;
            if met_in_flight_on() && crate::airfight::on() && self.data.is_dragon(base) && self.server_flown.0.contains(&form) {
                flown = self.server_flown.1.contains(&form);
                if flown {
                    self.flight_awaited.remove(&form);
                } else if now - *self.flight_awaited.entry(form).or_insert(now) < FLIGHT_GRACE {
                    continue; // (enabled this moment: his flight starts in the next pass)
                }
            }
            // (from where the story has it, or from its landing marker: the patrol flight that brings it there is not flown, a stand-in)
            let near = self
                .poses
                .iter()
                .filter(|(_, (s, p))| *s == space && (!flown || in_grid(*p, at)))
                .map(|(&id, (_, p))| (id, if flown { dist2(*p, at) } else { dist2(*p, at).min(dist2(*p, land.1)) }))
                .filter(|&(_, d)| d <= r * r)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((target, d)) = near else { continue };
            println!("fights: {form:08X}: #{target} {:.0} away within its detection ({r:.0}): it engages the party, down at its landing marker {marker:08X}", d.sqrt());
            // (r934, SK_DRAGON_AIR_FIGHT) he fights from the air, from where his flight has him, by the engine's flying combat
            // (airfight.rs); off: down at his landing marker at once, the stand-in
            if crate::airfight::on() && self.data.is_dragon(base) {
                o.extend(self.start(form, base, Some((space, at)), Some(target), now, "its own detection of the party (in the air)"));
                if let (Some(f), Some(a)) = (self.foes.get_mut(&form), self.arenas.get_mut(&space)) {
                    put(&mut a.state, f.entity, at);
                    f.ground = at;
                    f.air = Some(crate::airfight::Air::new(form, crate::airfight::CS_DRAGON, now));
                    self.air_markers.insert(form, land.1);
                }
                continue;
            }
            o.extend(self.start(form, base, Some(land), Some(target), now, "its own detection of the party (a story flyer with a landing marker)"));
        }
        o
    }

    /// The owner game's engine turned `form` on a player (its `target` fact, value `PLAYER_TARGET | id`): a foe of the players starts
    /// its fight in the server. Returns nothing when it is not one (no player named, a friend of the players, already ours).
    pub fn on_owner_target(&mut self, form: u32, value: i32, at: Option<(u32, [f32; 3])>, now: f64) -> Vec<Out> {
        let v = value as u32;
        if self.joins_on {
            return Vec::new(); // (r1027: no game's word)
        }
        // (round 295) an owner's word that its NPC fights another NPC: kept for `take_npc_fight`'s pairing (0: its fight ended)
        if form < 0xFF00_0000 && v & 0xFF00_0000 != PLAYER_TARGET {
            if v == 0 {
                self.npc_targets.remove(&form);
            } else {
                self.npc_targets.insert(form, v);
            }
        }
        if !self.on || self.foes.contains_key(&form) || v & 0xFF00_0000 != PLAYER_TARGET || form >= 0xFF00_0000 || self.story_lands(form) {
            return Vec::new();
        }
        let base = self.base_of(form);
        if !self.hostile_now(form) {
            return Vec::new();
        }
        println!("fights: divergence: {form:08X}: its owner's engine turned it on #{} before the server did (adopted)", v & 0xFFFF);
        self.start(form, base, at, Some((v & 0xFFFF) as u16), now, "its owner's engine saw it turn on a player")
    }

    /// The owner game's NPC batch has `form` in combat (kNpcCombat; a save loaded mid-fight raises no combat event): a foe of the players
    /// with a player in reach starts its fight in the server, its target left to the selector.
    pub fn on_owner_combat(&mut self, form: u32, space: u32, pos: [f32; 3], now: f64) -> Vec<Out> {
        if !self.on || self.joins_on || self.foes.contains_key(&form) || form >= 0xFF00_0000 || space == 0 || self.story_lands(form) {
            return Vec::new();
        }
        let base = self.base_of(form);
        if !self.hostile_now(form) {
            // no foe of the players: in combat beside a foe the server fights, it is that fight's, on the party's side
            let o = self.take_ally(form, space, pos, now);
            if !o.is_empty() || self.foes.contains_key(&form) {
                return o;
            }
            // (round 295) else a fight between NPCs near a player: the server's, both sides
            return self.take_npc_fight(form, space, pos, now);
        }
        let r = self.max_distance(self.exterior(space));
        if !self.poses.values().any(|(s, p)| *s == space && dist2(*p, pos) <= r * r) {
            // (round 295) no player in its reach: a fight with NPCs (C00GiantAttack's giant, an aggro-radius record, on the Companions)
            return self.take_npc_fight(form, space, pos, now);
        }
        println!("fights: divergence: {form:08X}: its owner's engine has it fighting before the server did (adopted)");
        self.start(form, base, Some((space, pos)), None, now, "its owner's engine has it fighting")
    }

    /// The NPC_ whose factions `form` has: its base's, or, when those come from a leveled list's pick (a template the catalogue cannot
    /// resolve: no factions read), the NPC_ the server rolled for it (`picked`, every game's).
    fn faction_npc(&self, form: u32, cat: &sk_sim::ai::assault::Catalog) -> u32 {
        let base = self.base_of(form);
        match self.picked.get(&form) {
            Some(&pick) if cat.factions(base).is_empty() => pick,
            _ => base,
        }
    }

    /// (mq-run round 297) `a` regards `b` as a friend or an ally (`Catalog::npc_reaction`, the engine's reaction from the relationship and
    /// the factions; a script's faction changes and reactions are not read here). Unknown (no catalogue, no base): false.
    fn friend_of(&self, a: u32, b: u32) -> bool {
        let Some(cat) = self.data.assault.as_ref() else { return false };
        let (na, nb) = (self.faction_npc(a, cat), self.faction_npc(b, cat));
        if na == 0 || nb == 0 {
            return false;
        }
        let s = sk_sim::ai::assault::Settings::from_catalog(cat);
        cat.npc_reaction(na, nb, &s).is_friendly()
    }

    /// (r979, summons.rs) Player `by`'s accepted cast conjures `base` for `secs`: the server's own actor beside its caster, on the party's side,
    /// shown by every game. Past `limit` the caster's oldest goes. -> its NetId (0: refused) and what to send.
    pub fn summon(&mut self, by: u16, base: u32, secs: f64, limit: usize, now: f64) -> (u32, Vec<Out>) {
        use crate::summons::{Summon, APPEARS, CAST_GAP};
        let Some(&(space, p)) = self.poses.get(&by).filter(|p| self.on && base != 0 && p.0 != 0) else { return (0, Vec::new()) };
        if self.summons.values().any(|s| s.by == by && now < s.since + CAST_GAP) {
            return (0, Vec::new());
        }
        let mut o = Vec::new();
        loop {
            let mine: Vec<(f64, u32)> = self.summons.iter().filter(|(_, s)| s.by == by && s.gone_at.is_none()).map(|(&k, s)| (s.since, k)).collect();
            if mine.len() < limit.max(1) {
                break;
            }
            let oldest = mine.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).map_or(0, |m| m.1);
            o.extend(self.dismiss(oldest, "its caster conjured another", now));
        }
        self.spawns = self.spawns.wrapping_add(1).max(1);
        let mut net_id = SERVER_NETID | self.spawns as u32;
        while self.foes.contains_key(&net_id) || self.spawn_bases.contains_key(&net_id) {
            self.spawns = self.spawns.wrapping_add(1).max(1);
            net_id = SERVER_NETID | self.spawns as u32;
        }
        let pos = self.spot_by(space, p, now, &APPEARS);
        self.note_spawn(net_id, base);
        o.push(Out::Spawn(net_id, encode_spawn(net_id, base, space, pos, 0.0)));
        self.adopt(net_id, base, space, pos, 0.0, now, &mut o);
        self.spot_later(space, net_id, p, &APPEARS);
        if let Some(f) = self.foes.get_mut(&net_id) {
            f.ally = true;
        }
        self.summons.insert(net_id, Summon { by, since: now, until: now + secs, gone_at: None, walking: false });
        println!("fights: #{by} conjures {base:08X} as {net_id:08X} for {secs:.0} s: the server's, on the party's side");
        o.push(Out::All("shieldkin.fight", "summoned", format!("{net_id:08X} {by} {base:08X} {secs:.0}")));
        (net_id, o)
    }

    /// The conjured creature is taken away: out of its fight, the arena and every game.
    fn dismiss(&mut self, form: u32, why: &str, now: f64) -> Vec<Out> {
        let Some(s) = self.summons.remove(&form) else { return Vec::new() };
        let mut o = if self.foes.get(&form).is_some_and(|f| f.fighting) { self.stop(form, now, "a conjured creature goes") } else { Vec::new() };
        if let Some(f) = self.foes.remove(&form) {
            if let Some(a) = self.arenas.get_mut(&f.space) {
                a.rt.disengage(f.entity);
                a.state.entities.remove(&f.entity);
            }
            if self.told_target.remove(&form).is_some_and(|v| v != 0) {
                o.push(Out::Fact("target", form, 0, f.space));
            }
        }
        self.told_group.remove(&form);
        self.forget_spawn(form);
        println!("fights: #{}'s conjured {form:08X} is gone: {why}", s.by);
        o.push(Out::Puppets);
        o.push(Out::Despawn(form));
        o
    }

    /// Every conjured creature whose end has come (its time, its death and the fade, its caster gone from its space).
    fn end_summons(&mut self, now: f64) -> Vec<Out> {
        let mut ends = Vec::new();
        for (&form, s) in self.summons.iter_mut() {
            let dead = self.foes.get(&form).is_none_or(|f| f.dead);
            if dead && s.gone_at.is_none() {
                s.gone_at = Some(now + crate::summons::FADE);
            }
            let here = self.foes.get(&form).is_none_or(|f| self.poses.get(&s.by).is_some_and(|p| p.0 == f.space));
            match s.gone_at {
                Some(t) if now >= t => ends.push((form, "it died")),
                Some(_) => {}
                None if now >= s.until => ends.push((form, "its time is up")),
                None if !here => ends.push((form, "its caster left its space")),
                None => {}
            }
        }
        ends.into_iter().flat_map(|(form, why)| self.dismiss(form, why, now)).collect()
    }

    /// The conjured creatures in `space` in no fight: one with a foe of the server's in reach joins it; the others follow their caster in the
    /// engine's band. -> the steps to stamp.
    fn summons_step(&mut self, space: u32, o: &mut Vec<Out>) -> Vec<InputKind> {
        use crate::summons::{FOLLOW_MAX, FOLLOW_MIN};
        let mut steps = Vec::new();
        let idle: Vec<(u32, EntityId, u16)> =
            self.summons.iter().filter_map(|(&k, s)| self.foes.get(&k).filter(|f| f.space == space && !f.fighting && !f.dead).map(|f| (k, f.entity, s.by))).collect();
        for (form, entity, by) in idle {
            let Some(me) = self.arenas.get(&space).and_then(|a| a.state.entities.get(&entity)).map(|e| ([e.pos.x, e.pos.y, e.pos.z], e.yaw)) else { continue };
            if let Some((foe, fe)) = self.foe_near(space, me.0, ALLY_REACH) {
                let f = self.foes.get_mut(&form).unwrap();
                (f.fighting, f.calm_since) = (true, None);
                self.arenas.get_mut(&space).unwrap().rt.engage(entity, fe);
                println!("fights: the conjured {form:08X} fights {foe:08X} beside #{by}");
                o.push(Out::Combat { form, fighting: true });
                continue;
            }
            let Some(&(_, to)) = self.poses.get(&by).filter(|p| p.0 == space) else { continue };
            let d = dist2(me.0, to).sqrt();
            let s = self.summons.get_mut(&form).unwrap();
            let walk = d > if s.walking { FOLLOW_MIN } else { FOLLOW_MAX };
            if !walk {
                if std::mem::replace(&mut s.walking, false) {
                    steps.push(InputKind::Move { entity, fwd: 0.0, strafe: 0.0, yaw: me.1, run: false });
                }
                continue;
            }
            s.walking = true;
            // the way there on the navmesh, else straight at the caster
            let next = self.arenas[&space].nav.as_ref().and_then(|n| {
                let req = sk_sim::nav::cost::Req::for_actor([-22.0, -14.0, 0.0], [22.0, 14.0, 128.0], 1.0, sk_sim::ai::fight::HUMANOID_RACE_FLAGS);
                let path = sk_sim::nav::path::find_path(&n.set, &req, &sk_sim::nav::route::candidates(n, space, me.0), me.0, to);
                path.nodes.iter().map(|x| x.pos).find(|x| (x[0] - me.0[0]).hypot(x[1] - me.0[1]) > 48.0)
            });
            let at = next.unwrap_or(to);
            steps.push(InputKind::Move { entity, fwd: 1.0, strafe: 0.0, yaw: (at[0] - me.0[0]).atan2(at[1] - me.0[1]), run: true });
        }
        steps
    }

    /// The foe of the server's that an NPC at `pos` in `space` fights beside: the nearest one fighting, alive and within `reach`.
    fn foe_near(&self, space: u32, pos: [f32; 3], reach: f32) -> Option<(u32, EntityId)> {
        let a = self.arenas.get(&space)?;
        self.foes
            .iter()
            .filter(|(_, f)| f.space == space && f.fighting && !f.dead && !f.ally)
            .filter_map(|(&form, f)| {
                let e = a.state.entities.get(&f.entity)?;
                let d = dist2([e.pos.x, e.pos.y, e.pos.z], pos);
                (d <= reach * reach).then_some((form, f.entity, d))
            })
            .min_by(|x, y| x.2.total_cmp(&y.2))
            .map(|(form, e, _)| (form, e))
    }

    /// `form`, no foe of the players, is in combat in its owner's engine (its batch's combat flag) within ALLY_REACH of a foe the server
    /// fights: the fight is the server's, both sides (`allies_on`). It is taken in as an ally (a puppet from now on, its record's
    /// loadout), set on that foe, and the foe's selector has it among its targets (`groups`). Nothing when no foe of the server's is
    /// there (an NPC's own fight with what the server does not fight stays its owner's, as before), or it is already the server's.
    pub fn take_ally(&mut self, form: u32, space: u32, pos: [f32; 3], now: f64) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on || !self.allies_on || form >= 0xFF00_0000 || space == 0 || self.foes.contains_key(&form) || self.disabled.contains(&form) {
            return o;
        }
        let Some((foe, foe_entity)) = self.foe_near(space, pos, ALLY_REACH) else { return o };
        let base = self.base_of(form);
        if self.ally_side && self.friend_of(form, foe) {
            // (mq-run round 297) a friend or ally of that foe (the engine's reaction, `npc_reaction`: Skuldafn's tower draugr 000AB244,
            // base 000567C8 Aggression 0 by its own AI data, its factions its leveled pick's 0005593D, DraugrFaction 0002430D as the
            // Restless Draugr 000AB240's: FR 0002430D 0002430D Friend) never fights it: in its owner's combat it fights the party. It is
            // the foe's side, a foe of the players in the server's fight. (Before: taken as the party's ally, struck down it was kept, never
            // dead, its blows sent on the draugr; the players' blows on it were the owner engine's, put back to a quarter: batch-1203-1314
            // leg 14 fought it 335 s in the North Tower 000A0877 until the stall.)
            println!("fights: {form:08X} (base {base:08X}) is in its owner's combat beside the server's {foe:08X}, a friend of it: on that side, a foe of the players");
            return self.start(form, base, Some((space, pos)), None, now, "its owner's engine has it fighting beside a friend the server fights");
        }
        self.adopt(form, base, space, pos, 0.0, now, &mut o);
        let Some(f) = self.foes.get_mut(&form) else { return o };
        f.ally = true;
        f.fighting = true;
        f.calm_since = None;
        let entity = f.entity;
        self.stats.started += 1;
        self.starts.note(form, crate::foecount::Origin::GameAlly, ""); // (round 436)
        o.push(Out::Combat { form, fighting: true });
        let a = self.arenas.get_mut(&space).unwrap();
        a.rt.engage(entity, foe_entity);
        println!("fights: {form:08X} (base {base:08X}) fights the server's {foe:08X} on the party's side (its owner's engine had it in combat beside it): the server's from now");
        o
    }

    /// (r1027, fightjoins.rs) Everyone in a fight of the server's in `space`, alive, in ascending form order.
    pub fn fighters(&self, space: u32) -> Vec<crate::fightjoins::Fighter> {
        let Some(a) = self.arenas.get(&space).filter(|_| self.on) else { return Vec::new() };
        let r = self.max_distance(a.exterior);
        let by_entity: BTreeMap<EntityId, u32> = self.foes.iter().filter(|(_, f)| f.space == space).map(|(&k, f)| (f.entity, k)).collect();
        self.foes
            .iter()
            .filter(|(_, f)| f.space == space && f.fighting && !f.dead)
            .filter_map(|(&form, f)| {
                let e = a.state.entities.get(&f.entity)?;
                let base = Some(self.base_of(form)).filter(|&b| b != 0).unwrap_or(f.base);
                let on = a.rt.target(f.entity).and_then(|t| by_entity.get(&t).copied());
                Some(crate::fightjoins::Fighter { form, base, pick: self.picked.get(&form).copied(), pos: [e.pos.x, e.pos.y, e.pos.z], reach: f.reach(r), ally: f.ally, only: f.only.clone(), group: f.group.clone(), on })
            })
            .collect()
    }

    /// (r1027) What the joining rule reads of the records (`Data`), and the server's roll for a placed leveled actor.
    pub fn data(&self) -> &Data {
        &self.data
    }

    pub fn pick_of(&self, form: u32) -> Option<u32> {
        self.picked.get(&form).copied()
    }

    /// (r1027) May the joining rule take `form`? Not one already fighting, dead, gone, or struck down in its last fight and not let go yet.
    /// One whose pair's fight (`story_pair`) is over may: MQ101 365's Stormcloak 69 stood idle beside 96's fight on the party.
    pub fn may_join(&self, form: u32) -> bool {
        self.on && !self.disabled.contains(&form) && !self.held_out.contains(&form) && !self.fallen.contains(&form) && self.foes.get(&form).is_none_or(|f| !f.fighting && !f.dead && !f.fell)
    }

    /// (r1027) Those that joined a fight, stood down and are not let go yet: (form, space, place). The rule may take them in again.
    pub fn joined_calm(&self) -> Vec<(u32, u32, [f32; 3])> {
        self.foes.iter().filter(|(_, f)| f.joined && !f.fighting && !f.dead).filter_map(|(&k, _)| self.pos_of(k).map(|(s, p)| (k, s, p))).collect()
    }

    /// (r1027) How many joined the fights of `space` and still fight there (the server's budget, NPC_FIGHT_CAP).
    pub fn joined_in(&self, space: u32) -> usize {
        self.foes.values().filter(|f| f.space == space && f.joined && f.fighting && !f.dead).count()
    }

    /// (r1027, fightjoins.rs) `form` joins the server's fight as the rule decided it: on the party's side against `foe`, or on the side of
    /// the foe it helps, against the same players (`only` as that foe's). `mortal`: the story does not keep it (the engine's essential and
    /// protected fall and get up; anyone else dies).
    pub fn join(&mut self, form: u32, base: u32, at: (u32, [f32; 3]), side: &crate::fightjoins::Side, mortal: bool, now: f64, why: &str) -> Vec<Out> {
        use crate::fightjoins::Side;
        let mut o = Vec::new();
        if !self.may_join(form) {
            return o;
        }
        if let Some(f) = self.foes.get_mut(&form) {
            f.pair = None; // (r1021: that fight is over, and this one is the party's)
        }
        match side {
            Side::Party { foe } => {
                self.adopt(form, base, at.0, at.1, 0.0, now, &mut o);
                let Some(foe_entity) = self.foes.get(foe).map(|f| f.entity) else { return o };
                let Some(f) = self.foes.get_mut(&form) else { return o };
                (f.ally, f.prey, f.joined, f.fighting, f.lost, f.calm_since) = (true, mortal, true, true, false, None);
                f.only.clear();
                let (space, entity) = (f.space, f.entity);
                self.stats.started += 1;
                self.starts.note_why(form, why);
                o.push(Out::CombatWith { form, with: *foe }); // (its scripts hear whom it fights: the foe, not the party)
                self.arenas.get_mut(&space).unwrap().rt.engage(entity, foe_entity);
                println!("fights: {form:08X} (base {base:08X}) joins the fight on {foe:08X}, on the party's side ({why}): the server's rule");
            }
            Side::Foe { beside, player, only } => {
                let pair = self.foes.get(beside).and_then(|f| f.pair);
                o.extend(self.start(form, base, Some(at), *player, now, why));
                let Some(f) = self.foes.get_mut(&form) else { return o };
                (f.ally, f.prey, f.joined) = (false, false, true);
                f.only.clone_from(only);
                if let Some(with) = pair.filter(|_| only.contains(&NO_PLAYER)) {
                    // (a story's pair, no fight of the party's: MQ101 365's Stormcloak 96 beside 69) as the one it helps: on that one's
                    // foe, and the party's fight only once it sees the party (`pair_foes`), which is when its scripts hear of the player
                    f.pair = Some(with);
                    o.retain(|x| !matches!(x, Out::Combat { form: k, .. } if *k == form));
                    o.push(Out::CombatWith { form, with });
                }
                println!("fights: {form:08X} (base {base:08X}) joins {beside:08X}'s fight on {}, on its side ({why}): the server's rule", if only.is_empty() { "the party".to_string() } else { format!("{only:?} alone") });
            }
        }
        o
    }

    /// (r1027) The foe a fighter that joined the party's side goes for: the nearest one fighting within its detection's reach, never a
    /// crime's response (it is on a thief, no foe of the party's) and never a friend or ally of its own.
    fn joined_foe(&self, form: u32, space: u32, p: [f32; 3]) -> Option<(u32, EntityId)> {
        let a = self.arenas.get(&space)?;
        let r = self.max_distance(a.exterior);
        let mut v: Vec<(f32, u32, EntityId)> = self
            .foes
            .iter()
            .filter(|(_, f)| f.space == space && f.fighting && !f.dead && !f.ally && !f.on_thieves())
            .filter_map(|(&k, f)| a.state.entities.get(&f.entity).map(|e| (dist2([e.pos.x, e.pos.y, e.pos.z], p), k, f.entity, f.reach(r))))
            .filter(|x| x.0 <= x.3 * x.3)
            .map(|x| (x.0, x.1, x.2))
            .collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        v.into_iter().find(|x| !self.friend_of(form, x.1)).map(|x| (x.1, x.2))
    }

    /// (r1021) `player_loads`, for main.rs.
    pub fn loads(&self, space: u32, pos: [f32; 3]) -> bool {
        self.player_loads(space, pos)
    }

    /// Is a player within the loaded grid (LOADED_CELLS) around `pos` in `space` (an interior: in it)?
    fn player_loads(&self, space: u32, pos: [f32; 3]) -> bool {
        let ext = self.exterior(space);
        let cell = |p: [f32; 3]| ((p[0] / 4096.0).floor() as i32, (p[1] / 4096.0).floor() as i32);
        let c = cell(pos);
        self.poses.values().any(|(s, p)| *s == space && (!ext || { let q = cell(*p); (q.0 - c.0).abs() <= LOADED_CELLS && (q.1 - c.1).abs() <= LOADED_CELLS }))
    }

    /// (mq-run round 295) A fight between NPCs is the server's, both sides, whoever started it (docs/design/coop-combat.md 9a). `form`,
    /// no foe of the players and in no fight of the server's, is in combat in its owner's engine (its batch's combat bit) at `pos`. Its
    /// opponent is the NPC its owner says it targets (the `target` fact), or one that targets it, else the nearest NPC in combat within
    /// the detection cutoff that the engine's on-sight rule pairs with it (`Data::npc_attacks_on_sight`, either way: AI.md 19.3). The
    /// pair must hold by that rule or by an owner's target word (a script's StartCombat), and a player must load the place (the loaded
    /// grid, LOADED_CELLS: the engine runs no combat for a low-process actor, AI.md 22). Sides: the one with a crime faction (a guard, a
    /// Companion, a townsperson: the law's side) fights beside the party (`take_ally`: it falls, never dies, never strikes a player);
    /// the other is the server's foe in a fight with no player (`Foe::only` = NO_PLAYER) until a player strikes it. Both or neither with
    /// a crime faction (a brawl, two gangs): OPEN, not taken (logged once). At most NPC_FIGHT_CAP fighters per space.
    pub fn take_npc_fight(&mut self, form: u32, space: u32, pos: [f32; 3], now: f64) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on || !self.npc_fights_on || form >= 0xFF00_0000 || space == 0 || self.foes.contains_key(&form) || self.disabled.contains(&form) || self.fallen.contains(&form) {
            return o;
        }
        self.npc_seen.insert(form, (space, pos, now));
        self.npc_seen.retain(|_, s| now - s.2 <= NPC_SEEN_FOR);
        if !self.player_loads(space, pos) {
            return o;
        }
        let live = |f: &Fights, x: u32| f.live_of(x);
        let paired = |f: &Fights, other: u32| f.npc_targets.get(&form) == Some(&other) || f.npc_targets.get(&other) == Some(&form);
        let sight = |f: &Fights, a: u32, b: u32| f.data.npc_attacks_on_sight(f.base_of(a), &live(f, a), f.base_of(b), &live(f, b)).unwrap_or(false);
        let mut cands: Vec<(u32, [f32; 3], f32, bool)> = self
            .npc_seen
            .iter()
            .filter(|(&o2, s)| o2 != form && s.0 == space && !self.foes.contains_key(&o2) && !self.disabled.contains(&o2) && !self.fallen.contains(&o2))
            .map(|(&o2, s)| (o2, s.1, dist2(s.1, pos), paired(self, o2)))
            .filter(|c| c.2 <= ALLY_REACH * ALLY_REACH) // (the reach in which the server's fights put an ally beside its foe)
            .collect();
        cands.sort_by(|a, b| b.3.cmp(&a.3).then(a.2.total_cmp(&b.2)));
        let Some(&(other, other_pos, d2, by_word)) = cands.iter().find(|c| c.3 || sight(self, form, c.0) || sight(self, c.0, form)) else { return o };
        let key = (form.min(other), form.max(other));
        let civil = |f: &Fights, x: u32| f.crime_faction_of(x) != 0;
        let (foe, foe_pos, ally, ally_pos) = match (civil(self, form), civil(self, other)) {
            (false, true) => (form, pos, other, other_pos),
            (true, false) => (other, other_pos, form, pos),
            _ => {
                if self.npc_refused.insert(key) {
                    println!("fights: {form:08X} and {other:08X} fight in their owners' engines, neither (or both) on the law's side: not the server's (OPEN: no party side to put either with)");
                }
                return o;
            }
        };
        let by = if by_word { "its owner's target" } else { "the engine's on-sight rule" };
        o.extend(self.pair_npcs((foe, foe_pos), (ally, ally_pos), space, now, by));
        o
    }

    /// (r855) A predator's Guard confronts its prey (sk-sim runner_hunt.rs): the engine's on-sight rule decides (0x1405EFCD0), and the pair
    /// is one fight of the server's, the prey on the hunter's other side and mortal. Nothing when either already fights.
    pub fn take_hunt(&mut self, hunter: (u32, [f32; 3]), prey: (u32, [f32; 3]), space: u32, now: f64) -> Vec<Out> {
        let free = |f: &Fights, x: u32| x < 0xFF00_0000 && !f.foes.contains_key(&x) && !f.disabled.contains(&x) && !f.fallen.contains(&x);
        if !self.on || !self.npc_fights_on || !free(self, hunter.0) || !free(self, prey.0) || !self.player_loads(space, hunter.1) {
            return Vec::new();
        }
        let (h, p) = (hunter.0, prey.0);
        if self.data.npc_attacks_on_sight(self.base_of(h), &self.live_of(h), self.base_of(p), &self.live_of(p)) != Some(true) {
            return Vec::new();
        }
        let o = self.pair_npcs(hunter, prey, space, now, "its hunt (the engine's on-sight rule)");
        if let Some(f) = self.foes.get_mut(&p) {
            f.prey = true;
        }
        o
    }

    /// (r1021, SK_STORY_PAIRS) A script's `StartCombat` of one actor on another, one of them a character the story created: that fight,
    /// between those two bodies, is the server's. `a` was set on `b`: (form, base, space, place); `foe` says which of them is on the other
    /// side from the party (0 `a`, 1 `b`); it fights no player until it sees one (`turn_on_party`) or is struck by one. The party's side
    /// can die here (`mortal`: the story does not keep it), unlike `take_ally`'s Companions. A body already in such a fight keeps it; `a`
    /// turns on `b`. Nothing when either is dead, disabled or in another fight's side, or no player loads the place.
    pub fn story_pair(&mut self, a: (u32, u32, u32, [f32; 3]), b: (u32, u32, u32, [f32; 3]), foe: usize, mortal: [bool; 2], now: f64, why: &str) -> Vec<Out> {
        let mut o = Vec::new();
        let gone = |f: &Fights, x: u32| f.disabled.contains(&x) || f.fallen.contains(&x) || f.foes.get(&x).is_some_and(|k| k.dead);
        if !self.on || a.2 != b.2 || gone(self, a.0) || gone(self, b.0) || !self.player_loads(a.2, a.3) {
            return o;
        }
        for (k, (me, with)) in [(a, b.0), (b, a.0)].into_iter().enumerate() {
            let (form, base, space, pos) = me;
            let fresh = !self.foes.contains_key(&form);
            self.adopt(form, base, space, pos, 0.0, now, &mut o);
            let Some(f) = self.foes.get_mut(&form) else { return o };
            if fresh {
                f.ally = k != foe;
                f.prey = k != foe && mortal[k];
                if k == foe {
                    f.only = BTreeSet::from([NO_PLAYER]);
                }
                if form & 0xFFFF_0000 == SERVER_NETID {
                    self.hold_spawn(form, now);
                }
            }
            let f = self.foes.get_mut(&form).unwrap();
            f.pair.get_or_insert(with);
            if !f.fighting {
                f.fighting = true;
                f.lost = false;
                f.calm_since = None;
                self.stats.started += 1;
                self.starts.note_why(form, why);
                o.push(Out::CombatWith { form, with });
            }
        }
        let (ea, eb) = (self.foes[&a.0].entity, self.foes[&b.0].entity);
        self.foes.get_mut(&a.0).unwrap().pair = Some(b.0);
        let arena = self.arenas.get_mut(&a.2).unwrap();
        arena.rt.engage(ea, eb);
        let secs = arena.secs() as f32;
        self.foes.get_mut(&a.0).unwrap().clock.chose(eb, secs);
        if self.arenas[&a.2].rt.target(eb).is_none() {
            self.arenas.get_mut(&a.2).unwrap().rt.engage(eb, ea);
        }
        println!("fights: {:08X} (base {:08X}) fights {:08X} (base {:08X}) ({why}): both the server's, {:08X} on the other side from the party", a.0, a.1, b.0, b.1, [a.0, b.0][foe]);
        o
    }

    /// (r1021) The foes of the story's actor-on-actor fights that fight no player yet, alive: (form, base, space, place). They stay so
    /// when their fight is won: the server's own bodies, until one sees the party.
    pub fn pair_foes(&self) -> Vec<(u32, u32, u32, [f32; 3])> {
        // (one on the party's side only for its fight, both of the pair being foes of the players: once that is over)
        let blind = |f: &Foe| f.pair.is_some() && !f.dead && (f.only.contains(&NO_PLAYER) || f.ally && !f.fighting);
        self.foes.iter().filter(|(_, f)| blind(f)).filter_map(|(&k, f)| self.pos_of(k).map(|(s, p)| (k, f.base, s, p))).collect()
    }

    /// (r1021) `form` of `pair_foes` saw `player`: the party's fight too, from now.
    pub fn turn_on_party(&mut self, form: u32, player: u16, now: f64) -> Vec<Out> {
        let Some(f) = self.foes.get_mut(&form).filter(|f| !f.dead) else { return Vec::new() };
        f.only.remove(&NO_PLAYER);
        (f.ally, f.prey) = (false, false);
        let fighting = f.fighting;
        println!("fights: {form:08X} sees #{player}: the party's fight too");
        // (in a fight already: the selector has the party among its targets from now on)
        let mut o = if fighting { Vec::new() } else { self.start(form, 0, None, Some(player), now, "it sees the party") };
        o.retain(|x| !matches!(x, Out::Combat { form: f, .. } if *f == form));
        o.push(Out::Turned { form });
        o
    }

    /// The fight of `foe` and `ally`, two NPCs, with no player in it: both the server's from now.
    fn pair_npcs(&mut self, (foe, foe_pos): (u32, [f32; 3]), (ally, ally_pos): (u32, [f32; 3]), space: u32, now: f64, by: &str) -> Vec<Out> {
        let mut o = Vec::new();
        let (key, d2) = ((foe.min(ally), foe.max(ally)), dist2(foe_pos, ally_pos));
        let fighters = self.foes.values().filter(|f| f.space == space && !f.dead && (f.ally || f.only.contains(&NO_PLAYER))).count();
        if fighters + 2 > NPC_FIGHT_CAP {
            if self.npc_refused.insert(key) {
                println!("fights: {foe:08X} vs {ally:08X}: an NPC fight past the cap ({fighters} fighters of NPC fights in {space:08X}): not taken");
            }
            return o;
        }
        let base = self.base_of(foe);
        self.adopt(foe, base, space, foe_pos, 0.0, now, &mut o);
        let Some(f) = self.foes.get_mut(&foe) else { return o };
        f.only = BTreeSet::from([NO_PLAYER]);
        f.fighting = true;
        f.lost = false;
        f.calm_since = None;
        self.stats.started += 1;
        self.starts.note(foe, crate::foecount::Origin::GameNpcFight, ""); // (round 436)
        o.push(Out::Combat { form: foe, fighting: true });
        println!(
            "fights: {foe:08X} (base {base:08X}) fights {ally:08X} {:.0} apart, a player loading the place ({}): an NPC fight, the server's from now, both sides",
            d2.sqrt(),
            by
        );
        o.extend(self.take_ally(ally, space, ally_pos, now));
        if let (Some(fe), Some(ae)) = (self.foes.get(&foe).map(|f| f.entity), self.foes.get(&ally).map(|f| f.entity)) {
            if let Some(a) = self.arenas.get_mut(&space) {
                a.rt.engage(fe, ae);
            }
        }
        o
    }

    /// A game's request (`shieldkin.fight`): `start`, `stop`, `kill`, `spawn`. `locate`: where the server last had an actor reported.
    pub fn request(&mut self, from: u16, host: u16, name: &str, payload: &str, now: f64, locate: &dyn Fn(u32) -> Option<(u32, [f32; 3])>) -> Vec<Out> {
        if !self.on {
            return Vec::new();
        }
        let w: Vec<&str> = payload.split_whitespace().collect();
        let who = |s: &str| -> Option<u16> {
            let p = s.strip_prefix('p')?.parse::<u16>().ok()?;
            Some(if p == 0 { from } else { p })
        };
        match (name, w.as_slice()) {
            ("start", [npc, base, target, ..]) => {
                let Some(form) = parse_hex(npc) else { return Vec::new() };
                let at = self.pos_of(form).or_else(|| locate(form));
                self.start(form, parse_hex(base).unwrap_or(0), at, who(target), now, &format!("#{from}'s request"))
            }
            ("stop", [npc, ..]) => parse_hex(npc).map_or(Vec::new(), |f| self.stop(f, now, &format!("#{from}'s request"))),
            // (round 87) a game's observation, not a request: it cannot show this foe (`unshown`), or can again (`shown`)
            ("unshown", [npc, ..]) => {
                let Some(form) = parse_hex(npc) else { return Vec::new() };
                if self.unshown_on && self.unshown.entry(form).or_default().insert(from) {
                    println!("fights: #{from}'s game cannot show {form:08X} (in its fight, not shown there): never its target until it can");
                }
                Vec::new()
            }
            ("shown", [npc, ..]) => {
                let Some(form) = parse_hex(npc) else { return Vec::new() };
                if self.unshown.get_mut(&form).is_some_and(|s| s.remove(&from)) {
                    println!("fights: #{from}'s game shows {form:08X} again: a target again");
                }
                self.unshown.retain(|_, s| !s.is_empty());
                Vec::new()
            }
            // (round 87) a game's observation: its own engine had a story NPC fighting a player with no fight of the server's (that game
            // stopped it, OwnFightStop). The server's word stays: no fight, not a foe of the party.
            ("own", [npc, target, ..]) => {
                if let Some(form) = parse_hex(npc) {
                    self.stats.own_stopped += 1;
                    println!("fights: divergence: #{from}'s engine had {form:08X} fighting {target} with no fight of the server's: stopped there (not a foe of the party)");
                }
                Vec::new()
            }
            ("kill", [npc, killer, ..]) => {
                let Some(form) = parse_hex(npc) else { return Vec::new() };
                if !self.foes.contains_key(&form) {
                    // not in a fight yet: the server takes it, then kills it (its death is the server's either way)
                    let base = self.base_of(form);
                    if let Some((space, pos)) = locate(form).or_else(|| self.poses.get(&from).filter(|p| p.0 != 0).and_then(|p| self.data.refs.get(&form).map(|r| (p.0, r.1)))) {
                        let mut o = Vec::new();
                        self.adopt(form, base, space, pos, 0.0, now, &mut o);
                        o.extend(self.kill(form, who(killer).unwrap_or(0), now, &format!("#{from}'s request")));
                        return o;
                    }
                    self.stats.refused += 1;
                    println!("fights: kill {form:08X} asked by #{from}: unknown actor, not killed");
                    return Vec::new();
                }
                // (an NPC killer with no crime faction, a dragon's or a wolf's: the world's kill, never kept; statepipe story_keeps)
                if !killer.starts_with('p') && parse_hex(killer).is_some_and(|k| k != 0 && self.crime_faction_of(k) == 0) {
                    return self.kill_now(form, 0, now, &format!("#{from}'s request (an NPC's kill)"));
                }
                self.kill(form, who(killer).unwrap_or(0), now, &format!("#{from}'s request"))
            }
            ("spawn", [base, rest @ ..]) => {
                // (r903, SK_FIGHT_SPAWN_HOSTLESS) a gym server with no world host elected grants it to the asker (`spawn_hostless`)
                if from != host && !(host == 0 && self.spawn_hostless) {
                    self.stats.refused += 1;
                    println!("fights: spawn refused: #{from} is not the world host{}", if host == 0 { " (no world host is elected)" } else { "" });
                    return Vec::new();
                }
                let Some(base) = parse_hex(base) else { return Vec::new() };
                let Some(&(space, p)) = self.poses.get(&from) else { return Vec::new() };
                // the id the request names (a scene's, so its checks know it) when it is the server's range and free, else the next
                let named = rest.first().and_then(|s| parse_hex(s)).filter(|&id| id & 0xFFFF_0000 == SERVER_NETID && id & 0xFFFF != 0);
                if named.is_some_and(|id| self.foes.contains_key(&id)) {
                    self.stats.refused += 1;
                    println!("fights: spawn refused: {:08X} is already in the world", named.unwrap());
                    return Vec::new();
                }
                self.spawns += 1;
                let net_id = named.unwrap_or(SERVER_NETID | self.spawns as u32);
                // 600 units north of the requester (in front of the party in the scenes; the engine's PlaceAtMe offset is its own), or
                // the nearest spot round it that can walk to the requester (`spawn_spot`)
                let pos = self.spawn_spot(space, p, now);
                let mut o = vec![Out::Spawn(net_id, encode_spawn(net_id, base, space, pos, std::f32::consts::PI))];
                self.adopt(net_id, base, space, pos, std::f32::consts::PI, now, &mut o);
                self.spot_later(space, net_id, p, &SPAWN_RINGS);
                println!("fights: spawned {base:08X} as {net_id:08X} beside #{from}");
                self.hold_spawn(net_id, now);
                o
            }
            _ => Vec::new(),
        }
    }

    /// Where a requested spawn (`!fight spawn`, a gym scene's foe) stands: SPAWN_OFF north of the requester `p`, as before, when that
    /// spot's ground is within SPAWN_CLIMB of the requester's and the arena's navmesh has a path from it to the requester no longer than
    /// SPAWN_PATH_MAX times the ring's radius; else the first such spot of SPAWN_RINGS x 8 compass points round it (north first, then
    /// clockwise). mq-run round 88 (fight-armed-bandit FAIL, 1795915747297, batch-1129-0132/897471de): the party stood at (10445, -54815,
    /// 824) on a ledge; 600 north the ground is 250 lower (z 574), and both foes spawned there and stood the whole scene within 70 of their
    /// spawn on the server (no path up), 550-610 from every player: no blow either way. With no collision (a test's open world) or
    /// --no-spawn-reach: the old spot.
    fn spawn_spot(&mut self, space: u32, p: [f32; 3], now: f64) -> [f32; 3] {
        self.spot_by(space, p, now, &SPAWN_RINGS)
    }

    /// `spawn_spot` on `rings` round `p` (the first is the distance north it stands at when nothing says better).
    fn spot_by(&mut self, space: u32, p: [f32; 3], now: f64, rings: &'static [f32]) -> [f32; 3] {
        let first = [p[0], p[1] + rings[0], p[2]];
        if !self.spawn_reach || self.data.bank.is_none() {
            return first;
        }
        self.arena(space, p, now);
        if !self.ground_known(space, p) {
            return first; // (r990: chosen when the collision is in: `spot_later`)
        }
        let a = self.arenas.get_mut(&space).unwrap();
        let feet = ground_at(a.world.as_mut(), p).unwrap_or(p);
        let req = sk_sim::nav::cost::Req::for_actor([-22.0, -14.0, 0.0], [22.0, 14.0, 128.0], 1.0, sk_sim::ai::fight::HUMANOID_RACE_FLAGS);
        let mut why = Vec::new();
        for (ri, r) in rings.iter().enumerate() {
            for k in 0..8 {
                let ang = k as f32 * std::f32::consts::FRAC_PI_4;
                let c = [p[0] + r * ang.sin(), p[1] + r * ang.cos(), p[2]];
                let Some(g) = ground_at(a.world.as_mut(), c) else {
                    why.push(format!("{r:.0}@{}: no ground", k * 45));
                    continue;
                };
                if (g[2] - feet[2]).abs() > SPAWN_CLIMB {
                    why.push(format!("{r:.0}@{}: ground {:+.0}", k * 45, g[2] - feet[2]));
                    continue;
                }
                if let Some(n) = &a.nav {
                    let cand = sk_sim::nav::route::candidates(n, space, g);
                    let path = sk_sim::nav::path::find_path(&n.set, &req, &cand, g, feet);
                    let len: f32 = path.nodes.windows(2).map(|w| ((w[1].pos[0] - w[0].pos[0]).powi(2) + (w[1].pos[1] - w[0].pos[1]).powi(2)).sqrt()).sum();
                    if path.outcome != sk_sim::nav::path::Outcome::Success || len > SPAWN_PATH_MAX * r {
                        why.push(format!("{r:.0}@{}: {:?} path {len:.0}", k * 45, path.outcome));
                        continue;
                    }
                }
                if ri > 0 || k > 0 {
                    println!("fights: spawn beside ({:.0}, {:.0}, {:.0}): {r:.0} at {} deg, the first spot that walks to the requester ({})", p[0], p[1], p[2], k * 45, why.join(", "));
                }
                return c;
            }
        }
        println!("fights: spawn beside ({:.0}, {:.0}, {:.0}): no spot round it walks to the requester ({}): {:.0} north, as asked", p[0], p[1], p[2], why.join(", "), rings[0]);
        first
    }

    /// The players a fighting foe in `space` was set on by a request, until its pursuit runs out (`now`).
    fn pursued(&self, space: u32, now: f64) -> BTreeSet<u16> {
        self.foes.values().filter(|f| f.space == space && f.fighting && !f.dead).flat_map(|f| f.pursue.iter().filter(|(_, &until)| until >= now).map(|(&p, _)| p)).collect()
    }

    /// Players in `space` near a foe of a fight there join the arena (Join through the log), and those who left it leave.
    fn join_players(&mut self, space: u32, _now: f64, _o: &mut [Out]) {
        let r = self.max_distance(self.exterior(space));
        let foes: Vec<([f32; 3], f32)> = self.foes.values().filter(|f| f.space == space && !f.dead && !f.ally).filter_map(|f| self.arenas.get(&space)?.state.entities.get(&f.entity).map(|e| ([e.pos.x, e.pos.y, e.pos.z], f.reach(r)))).collect();
        let pursued = self.pursued(space, _now);
        // (a hunting party's member in its fight here: every player in the space is in the arena, however far: `hunters`)
        let hunted = self.foes.iter().any(|(form, f)| f.space == space && f.fighting && !f.dead && self.hunters.contains(form));
        let here: BTreeMap<u16, [f32; 3]> = self
            .poses
            .iter()
            .filter(|(id, (s, p))| *s == space && (hunted || pursued.contains(id) || foes.iter().any(|(f, r)| dist2(*f, *p) <= r * r)))
            .map(|(&id, (_, p))| (id, *p))
            .collect();
        let Some(a) = self.arenas.get_mut(&space) else { return };
        for (&id, p) in &here {
            if !a.players.contains_key(&id) {
                let entity = PLAYER_BASE + id as EntityId;
                a.players.insert(id, entity);
                a.stamp(InputKind::Join { entity, form: 0x14, pos: v3(*p), yaw: 0.0 });
                // (r887, SK_FIGHT_PLAYER_KIT) the player's own kit when the server has it, else the preset
                if let Some(s) = self.player_kits.get(&id).copied().or_else(|| sk_sim::combat::presets::preset("player-iron-sword")) {
                    a.stamp(op::Fighter { entity, stats: Box::new(s) }.into());
                }
            }
        }
        let gone: Vec<u16> = a.players.keys().copied().filter(|id| !here.contains_key(id)).collect();
        for id in gone {
            let entity = a.players.remove(&id).unwrap();
            a.stamp(InputKind::Leave { entity });
        }
    }

    /// (r990) Is the collision `space`'s arena has the ground at `p` (true too where it is built in place)?
    fn ground_known(&self, space: u32, p: [f32; 3]) -> bool {
        if !self.grounds.live() {
            return true;
        }
        let c = CellKey::at(space, p);
        self.arenas.get(&space).is_some_and(|a| !a.waits && (!a.exterior || a.cells.contains(&(c.x, c.y))))
    }

    /// (r990) `form`, just spawned beside `p` where the ground was not known: its spot (`spot_by`) is chosen when it is.
    fn spot_later(&mut self, space: u32, form: u32, p: [f32; 3], rings: &'static [f32]) {
        if let Some(u) = self.arenas.get_mut(&space).and_then(|a| a.unsettled.get_mut(&form)) {
            *u = Some((p, rings));
        }
    }

    /// (r990, SK_GROUND_OFF_TICK) The arenas' collision from its threads: an arena whose first world is being built stands (its clock at
    /// `now`, its fighters where they were taken, told to the games as they stand); one that widens fights on over the cells it has. A
    /// world that is in is put in here, between two steps, and those it is the first ground of are put on it.
    fn ground_step(&mut self, now: f64, o: &mut Vec<Out>) {
        let there: BTreeSet<u32> = self.arenas.keys().copied().collect();
        self.widen.retain(|s, _| there.contains(s));
        self.widening.retain(|s, _| there.contains(s));
        for space in there {
            let a = self.arenas.get_mut(&space).unwrap();
            let want = if a.waits {
                a.cells.clone()
            } else if let Some(of) = self.widening.get(&space) {
                of.clone()
            } else {
                let Some(more) = self.widen.remove(&space).filter(|m| !m.is_subset(&a.cells)) else { continue };
                let of: BTreeSet<_> = a.cells.union(&more).copied().collect();
                self.widening.insert(space, of.clone());
                of
            };
            let keys: Vec<CellKey> = if a.exterior { want.iter().map(|&(x, y)| CellKey::exterior(space, x, y)).collect() } else { vec![CellKey::interior(space)] };
            let Some(g) = self.grounds.ask("arena", &keys) else {
                let t0 = (now * TICK_HZ as f64).floor() / TICK_HZ as f64;
                if a.waits && t0 - a.t0 >= 3.0 / TICK_HZ as f64 {
                    a.t0 = t0;
                    self.batch(space, o);
                }
                continue;
            };
            self.widening.remove(&space);
            let first = std::mem::take(&mut a.waits);
            if first {
                a.t0 = (now * TICK_HZ as f64).floor() / TICK_HZ as f64;
            }
            a.cells = want;
            match g.world {
                Ok(mut w) => {
                    w.set_held_open(&self.sight_open);
                    a.world = Box::new(w);
                    a.placed = placed_of(&g.cells);
                    a.seat_doors(&g.cells, self.data.nav.as_deref());
                    if self.nav_on && !first {
                        a.nav = arena_nav(self.data.nav.as_deref(), space, true, &a.cells);
                        a.rt.forget_paths();
                    }
                    a.seat_drops();
                    println!("fights: arena {space:08X}{}: {} cells of collision from the bank, built off the tick (SK_GROUND_OFF_TICK), {} navmeshes", if first { "" } else { " widened" }, g.cells.len(), a.nav.as_ref().map_or(0, |n| n.set.meshes.len()));
                }
                Err(e) => println!("fights: arena {space:08X}: no collision from the bank ({e:?}): {}", if first { "the open world (heights kept)" } else { "not widened" }),
            }
            self.settle(space, now);
        }
    }

    /// (r990) The blows and shouts that came while an arena stood waiting land now that its fighters have their health.
    fn land_later(&mut self, now: f64, o: &mut Vec<Out>) {
        let ready: Vec<u32> = self.arenas.iter().filter(|(_, a)| !a.later.is_empty() && !a.waits && a.state.tick > 0).map(|(&s, _)| s).collect();
        for s in ready {
            for (by, form, dmg, shout) in std::mem::take(&mut self.arenas.get_mut(&s).unwrap().later) {
                o.extend(match shout {
                    Some((stagger, push)) => self.shouted(by, form, dmg, stagger, push, now),
                    None => self.blow(by, form, dmg, now),
                });
            }
        }
    }

    /// (r990) Those of `space` whose ground is known now stand on it, as `adopt` puts one down when the collision is there.
    fn settle(&mut self, space: u32, now: f64) {
        let of = std::mem::take(&mut self.arenas.get_mut(&space).unwrap().unsettled);
        for (form, beside) in of {
            let Some((entity, base, dragon, still)) = self.foes.get(&form).filter(|f| f.space == space).map(|f| (f.entity, f.base, f.dragon, f.dead || f.air.is_some())) else { continue };
            let Some(at) = self.arenas[&space].state.entities.get(&entity).map(|e| [e.pos.x, e.pos.y, e.pos.z]) else { continue };
            if still {
                continue; // (killed as it stood, or in the air: its flight finds the ground itself)
            }
            if !self.ground_known(space, beside.map_or(at, |b| b.0)) {
                self.arenas.get_mut(&space).unwrap().unsettled.insert(form, beside);
                continue;
            }
            let placed = beside.map_or(at, |(p, rings)| self.spot_by(space, p, now, rings));
            let entry_floor = self.entry_floor && !dragon && !self.flies(base);
            let a = self.arenas.get_mut(&space).unwrap();
            let pos = a.stand_on(entry_floor, placed);
            let flies = crate::airfight::on() && dragon && placed[2] - pos[2] > 1500.0;
            let to = if flies { placed } else { pos };
            put(&mut a.state, entity, to);
            if let Some(e) = a.state.entities.get_mut(&entity).filter(|_| !flies) {
                e.set(flag::GROUNDED, true);
            }
            let f = self.foes.get_mut(&form).unwrap();
            f.ground = to;
            if flies {
                f.air = Some(crate::airfight::Air::new(form, crate::airfight::CS_DRAGON, now));
            }
            println!("fights: {form:08X} stands at ({:.0}, {:.0}, {:.0}) in {space:08X}: its ground is in", to[0], to[1], to[2]);
            self.may_take_off(form, now);
        }
    }

    /// Run every arena to `now` (seconds since the server started).
    pub fn advance(&mut self, now: f64) -> Vec<Out> {
        let mut o = Vec::new();
        if !self.on {
            return o;
        }
        if !self.enabled_pending.is_empty() {
            self.enabled_pending.retain(|_, w| w.0 >= now);
            for form in self.enabled_pending.keys().copied().collect::<Vec<_>>() {
                o.extend(self.take_enabled_now(form, now));
            }
        }
        if self.grounds.live() {
            self.ground_step(now, &mut o);
        }
        let spaces: Vec<u32> = self.arenas.iter().filter(|(_, a)| !a.waits).map(|(&s, _)| s).collect();
        for space in spaces {
            let mut n = 0;
            while n < 108 && self.arenas.get(&space).is_some_and(|a| a.secs() < now) {
                n += 1;
                self.tick(space, &mut o);
            }
        }
        if self.grounds.live() {
            self.land_later(now, &mut o);
        }
        o.extend(self.end_summons(now));
        self.release(now, &mut o);
        o
    }

    fn tick(&mut self, space: u32, o: &mut Vec<Out>) {
        let t = self.arenas[&space].state.tick;
        let now = self.arenas[&space].secs();
        if t % 3 == 0 {
            self.join_players(space, now, o);
            let a = self.arenas.get_mut(&space).unwrap();
            let places: Vec<(EntityId, [f32; 3])> = a.players.iter().filter_map(|(id, &e)| self.poses.get(id).map(|(_, p)| (e, *p))).collect();
            for (entity, p) in places {
                if a.state.entities.get(&entity).is_some_and(|e| e.pos.x != p[0] || e.pos.y != p[1] || e.pos.z != p[2]) {
                    let yaw = a.state.entities[&entity].yaw;
                    a.stamp(InputKind::Place { entity, pos: v3(p), yaw });
                }
            }
        }
        if t.is_multiple_of(AI_EVERY) {
            self.regain(space, now, o);
            self.groups(space, now, o);
            for k in self.summons_step(space, o) {
                self.arenas.get_mut(&space).unwrap().stamp(k);
            }
        }
        // (r810, SK_FIGHT_SPAWN_HOLD) a foe the server just spawned stands at its spawn until every game shows it: its decisions dropped
        let held = self.spawn_held_now(space, now);
        let a = self.arenas.get_mut(&space).unwrap();
        let decided = a.rt.decide_all_in(&a.state, a.world.as_mut(), a.nav.as_ref(), Some(space));
        // (r970, SK_FIGHT_DOORS) a fighter whose way a shut door bars opens it, as a traveller does
        let presses = if t.is_multiple_of(AI_EVERY) { a.doors.presses(&a.state, &decided) } else { Vec::new() };
        for k in decided.into_iter().chain(presses) {
            if held.contains(&k.entity()) {
                continue;
            }
            a.stamp(k);
        }
        let these: Vec<Input> = a.pending.range((t, 0)..(t + 1, 0)).map(|(_, i)| i.clone()).collect();
        let mut events = Vec::new();
        let casting_before = sk_sim::present::casting(&a.state); // (r891: the casts this step begins, below)
        if t % 3 == 0 {
            // (r1086, SK_PLACE_AT_STAMP) this tick ends in a batch: where its foes are before the step
            let ents = &a.state.entities;
            let at = self.foes.iter().filter(|(_, f)| f.space == space).filter_map(|(&form, f)| ents.get(&f.entity).map(|e| (form, space, [e.pos.x, e.pos.y, e.pos.z], e.yaw)));
            self.at_stamp.entry(space).or_default().note(a.secs(), at);
        }
        step(&mut a.state, a.world.as_mut(), &mut NoBrain, &these, &mut events);
        a.pending.retain(|&(it, _), _| it > t);
        // (r871, SK_FIGHT_MISSILE_SHOW) the arrows and bolts the fight's NPCs loosed this tick, shown on every game there (present.rs):
        // a player's own shot is its own engine's, so only the server's NPCs' (a foe's or an ally's body the fight runs). (r891,
        // SK_FIGHT_CAST_SHOW) and the casts: each begun shows its start (BeginCastRight / Left), each loosed its release (the `Anim`s)
        if crate::present::on() && (crate::present::fight_missiles_on() || crate::present::fight_casts_on()) {
            let npcs: BTreeMap<EntityId, u32> = self.foes.iter().filter(|(_, f)| f.space == space).map(|(&form, f)| (f.entity, form)).collect();
            let ents = &a.state.entities;
            let form = |e: EntityId| npcs.get(&e).copied().or_else(|| ents.get(&e).map(|x| x.form).filter(|&f| f != 0));
            let mut shows = sk_sim::present::cast_shows(&a.state, &casting_before, form);
            shows.extend(sk_sim::present::missile_shows(&a.state, t, form));
            let shows: Vec<_> = shows
                .into_iter()
                .filter(|s| npcs.values().any(|&f| f == s.actor()))
                .filter(|s| if matches!(s, sk_sim::present::Show::Anim { .. }) { crate::present::fight_casts_on() } else { crate::present::fight_missiles_on() })
                .collect();
            o.extend(shows.into_iter().map(|s| Out::Show(space, s)));
        }
        a.rt.on_events(&a.state, &events);
        // the party's health multiplier on a foe's record health, once its Fighter filled it (coop.rs scale_for; coop-combat.md 4)
        for i in &these {
            if let Some(&op::Fighter { entity, .. }) = i.kind.get::<op::Fighter>() {
                if entity >= FOE_BASE {
                    if let Some(e) = a.state.entities.get_mut(&entity) {
                        e.health *= self.scale.0 as f32;
                    }
                }
            }
        }
        for (_, &e) in a.players.iter() {
            if let Some(p) = a.state.entities.get_mut(&e) {
                p.health = PLAYER_POOL;
                p.set(flag::DEAD, false);
            }
        }
        let by_entity: BTreeMap<EntityId, u32> = self.foes.iter().filter(|(_, f)| f.space == space).map(|(&form, f)| (f.entity, form)).collect();
        let mut deaths = Vec::new();
        // (r899) each NPC's attack kind this tick (op::Attack: 0 light, 1 power, 2 bash, 3 power bash): its swing's bark (SE 41354)
        let kinds: BTreeMap<EntityId, u8> = these.iter().filter_map(|i| i.kind.get::<op::Attack>().map(|x| (x.entity, x.kind))).collect();
        let barks = crate::barks::combat_on();
        for e in &events {
            if let sk_sim::input::EventKind::Door { door, open, .. } = e.kind {
                // (r970, SK_FIGHT_DOORS) the server's word, in every game (main.rs `send_fights`)
                a.doors.doors.note_moved(door, t);
                o.push(Out::Fact("door", door, open as i32, space));
            }
            if let Some(&ev::Swing { by, hit_tick, target }) = e.kind.get::<ev::Swing>() {
                // (r996, SK_FIGHT_DRAW_SHOW) a bow's draw is told as what it is (`Attack`, its loose follows from `missile_shows`)
                let draw = kinds.get(&by) == Some(&sk_sim::combat::KIND_DRAW) && crate::present::on() && self.draw_shows;
                if let (true, Some(&npc)) = (draw, by_entity.get(&by)) {
                    let at = by_entity.get(&target).copied().or_else(|| a.state.entities.get(&target).map(|x| x.form)).unwrap_or(0);
                    o.push(Out::Show(space, sk_sim::present::Show::Attack { actor: npc, target: at, release: false }));
                }
                if let Some(f) = by_entity.get(&by).and_then(|form| self.foes.get_mut(form)) {
                    f.drawing = draw;
                    if !draw {
                        f.action = !f.action;
                    }
                    f.swing_until = hit_tick + TICK_HZ as u64 / 3;
                }
                if let (true, Some(&npc)) = (barks, by_entity.get(&by)) {
                    let sub = match kinds.get(&by).copied().unwrap_or(0) {
                        1 => sk_sim::ai::barks::SUB_POWER_ATTACK,
                        2 | 3 => sk_sim::ai::barks::SUB_BASH,
                        _ => sk_sim::ai::barks::SUB_ATTACK,
                    };
                    let at = a.players.iter().find(|(_, &x)| x == target).map_or(0, |(&p, _)| p);
                    o.push(Out::Bark { npc, space, sub, target: at, hit: None });
                }
            } else if let Some(&ev::Hit { by, target, damage, .. }) = e.kind.get::<ev::Hit>() {
                let victim = a.players.iter().find(|(_, &x)| x == target).map(|(&p, _)| p);
                let ally_blow = by_entity.get(&by).and_then(|form| self.foes.get(form)).is_some_and(|f| f.ally);
                // an NPC's blow on an NPC in the sim (an ally's on a foe, a foe's on an ally): its health is the server's; every game shows it
                // (the `hp` stream, as after a player's blow)
                if let (Some(&vf), true) = (by_entity.get(&target), damage > 0.0) {
                    if let (Some(f), Some(te)) = (self.foes.get_mut(&vf), a.state.entities.get(&target)) {
                        if f.full <= 0.0 {
                            f.full = (te.health + damage).max(1.0);
                        }
                        if barks && te.health > 0.0 {
                            // (r899) the struck NPC's Hit line at its attacker (an NPC: no player target)
                            o.push(Out::Bark { npc: vf, space, sub: sk_sim::ai::barks::SUB_HIT, target: 0, hit: Some((damage, f.full)) });
                        }
                        if f.pair.is_some() {
                            if let Some(&bf) = by_entity.get(&by) {
                                o.push(Out::Struck { form: vf, by: bf }); // (r1021)
                            }
                        }
                        if ally_blow {
                            println!("fights: {vf:08X} struck by the party's ally {:08X} for {damage:.1}: {:.1} left", by_entity[&by], te.health.max(0.0));
                        }
                        if te.health > 0.0 {
                            o.push(Out::All("shieldkin.fight", "hp", format!("{vf:08X} {:.4}", (te.health / f.full).clamp(0.0, 1.0))));
                        }
                    }
                }
                if ally_blow {
                    // (the party's ally fights the foes only: a blow of its on a player is none)
                } else if let (Some(&form), Some(victim)) = (by_entity.get(&by), victim) {
                    // A swing may already be pending when the visibility report arrives.
                    // (r1122) nor one already in the air when the player went down
                    if damage > 0.0 && !(self.leaves_downed && self.downed_players.contains(&victim)) && !(self.unshown_on && self.unshown.get(&form).is_some_and(|missing| missing.contains(&victim))) {
                        self.hit_id = self.hit_id.wrapping_add(1);
                        self.stats.bites += 1;
                        let dmg = blow_sent(self.player_kits.get(&victim), self.scale.1, damage);
                        println!("fights: {form:08X} hits #{victim} for {dmg:.1} (id {})", self.hit_id);
                        o.push(Out::All("shieldkin.coop", "npchit", format!("{form:08X} {victim} {dmg:.1} m {SERVER_OWNER}:{}", self.hit_id)));
                    }
                }
            } else if let Some(&ev::Death { entity, .. }) = e.kind.get::<ev::Death>() {
                if let Some(&form) = by_entity.get(&entity) {
                    deaths.push(form);
                }
            }
        }
        // the fall guard: a foe that dropped FALL_LIMIT below where it last stood (a seam or a hole in the bank's collision) is put back
        // there, on its ground, instead of falling out of every game's sight
        for f in self.foes.values_mut().filter(|f| f.space == space && !f.dead) {
            let Some(e) = a.state.entities.get(&f.entity) else { continue };
            let p = [e.pos.x, e.pos.y, e.pos.z];
            if e.has(flag::GROUNDED) {
                f.ground = p;
            } else if p[2] < f.ground[2] - FALL_LIMIT {
                println!("fights: entity {} fell to z {:.0} (it stood at {:.0}): put back", f.entity, p[2], f.ground[2]);
                put(&mut a.state, f.entity, f.ground);
            }
        }
        self.fly_dragons(space, now);
        self.dragon_breaths(space, now, o);
        if self.hop_on {
            self.hop_guard(space, now);
        }
        for form in deaths {
            let now = self.arenas[&space].secs();
            o.extend(self.kill(form, 0, now, "the sim's blow"));
        }
        if t % 3 == 0 {
            self.batch(space, o);
        }
    }

    /// (r1149, airfight.rs SK_DRAGON_TAKES_OFF) A dragon the server fights that stands on the ground: he has the flying fight too, and it begins with
    /// his take-off. Not one whose race does not fly.
    fn may_take_off(&mut self, form: u32, now: f64) {
        if !crate::airfight::on() || !crate::airfight::takes_off_on() {
            return;
        }
        let Some(base) = self.foes.get(&form).filter(|f| f.dragon && !f.dead && !f.ally && f.air.is_none()).map(|f| f.base) else { return };
        if self.flies(base) {
            self.foes.get_mut(&form).unwrap().air = Some(crate::airfight::Air::standing(form, crate::airfight::CS_DRAGON, now));
            println!("fights: {form:08X} (a dragon) begins its fight on the ground: it takes off once it has a target (SK_DRAGON_TAKES_OFF)");
        }
    }

    /// (r934, SK_DRAGON_AIR_FIGHT) Each dragon's flying fight, one step (airfight.rs): its body is carried where the flight has it; on the
    /// ground the fight walks it. May fly (AI.md 31, 0x1405D90B0): its health over the race's Injured Health Pct and not grounded by the
    /// story (`note_grounded`).
    fn fly_dragons(&mut self, space: u32, now: f64) {
        let forms: Vec<u32> = self.foes.iter().filter(|(_, f)| f.space == space && f.air.is_some() && !f.dead && f.hop.is_none()).map(|(&k, _)| k).collect();
        for form in forms {
            let may_fly = !self.story_grounded.contains(&form) && self.health_fraction(form).is_none_or(|h| h >= crate::airfight::INJURED);
            let marker = self.air_markers.get(&form).copied();
            // (r936) the ground he may land on, there before he looks for it: the arena's collision was built round where he was taken, for
            // Mirmulnir 23 000 units off the watchtower, so every landing by the party was refused (leg 04: 22 attacks, no landing)
            let him = self.foes.get(&form).map(|f| f.entity);
            let (at, near) = self.arenas.get(&space).map_or((None, None), |a| {
                let p = |e| a.state.entities.get(&e).map(|e| [e.pos.x, e.pos.y, e.pos.z]);
                (him.and_then(p), him.and_then(|h| a.rt.target(h)).and_then(p))
            });
            for p in [near, near.zip(at).map(|(t, m)| crate::airfight::beside(t, m, crate::airfight::RANGE)), marker].into_iter().flatten() {
                self.cover(space, p);
            }
            let (Some(a), Some(f)) = (self.arenas.get_mut(&space), self.foes.get_mut(&form)) else { continue };
            let Some(me) = a.state.entities.get(&f.entity).map(|e| [e.pos.x, e.pos.y, e.pos.z]) else { continue };
            let target = a.rt.target(f.entity).and_then(|t| a.state.entities.get(&t)).map(|t| [t.pos.x, t.pos.y, t.pos.z]);
            let busy = f.swing_until > a.state.tick;
            let w = a.world.as_mut();
            let air = f.air.as_mut().unwrap();
            let (was, dt) = (air.state(), 1.0 / TICK_HZ as f32);
            let mut ground = |p: [f32; 3]| ground_at(w, p).or_else(|| ground_far_below(w, [p[0], p[1], p[2] + 1500.0]));
            let at = air.step(crate::airfight::See { now, dt, me, target, busy, may_fly, marker, ground: &mut ground });
            let is = air.state();
            a.rt.set_aloft(f.entity, is != 0);
            if let Some(p) = at {
                put(&mut a.state, f.entity, if is == 0 { [p[0], p[1], p[2] + 8.0] } else { p });
                f.ground = p; // (the fall guard's: a flight over lower ground is no fall)
            }
            // (r936) in the air he faces along his flight, and his target only in a hover: the sim's `face` turned him to the party on every
            // orbit, so he flew off backwards, breathing at them out of its reach
            if let (true, Some(e)) = (matches!(is, 1 | 2 | 4 | 6), a.state.entities.get_mut(&f.entity)) {
                if let Some(yaw) = air.heading() {
                    e.yaw = yaw;
                }
            }
            if is != was {
                println!("fights: {form:08X} (a dragon) flight {was} -> {is} at ({:.0}, {:.0}, {:.0}){}", me[0], me[1], me[2], if may_fly { "" } else { ", grounded (hurt, or by the story)" });
            }
        }
    }

    /// (r936, SK_DRAGON_BREATH) Each dragon's breath from the air, one step (airfight.rs `Shouter`: the engine's Shout tree). The flame goes
    /// from him at his target, turned to it each step (0x140768570); every player of his fight it touches in the open loses its magnitude,
    /// points of Health a second, while it touches them: told as the server's blow (`npchit`), once per BURN_EVERY and at the flame's end.
    fn dragon_breaths(&mut self, space: u32, now: f64, o: &mut Vec<Out>) {
        const BURN_EVERY: f64 = 0.5;
        let forms: Vec<u32> = self.foes.iter().filter(|(_, f)| f.space == space && f.breath.is_some() && !f.dead).map(|(&k, _)| k).collect();
        for form in forms {
            let (Some(a), Some(f)) = (self.arenas.get_mut(&space), self.foes.get_mut(&form)) else { continue };
            let Some(me) = a.state.entities.get(&f.entity).cloned() else { continue };
            let radius = |e: EntityId| a.state.ext.combat.fighters.get(&e).map_or(0.0, |x| x.stats.radius);
            let target = a.rt.target(f.entity).filter(|_| f.fighting).and_then(|t| a.state.entities.get(&t).map(|e| (t, e.pos)));
            let (tall, wide) = (sk_sim::phys::BODY_H, sk_sim::phys::BODY_R);
            let from = me.pos;
            let aim = target.map(|(_, p)| Vec3::new(p.x, p.y, p.z + tall * 0.5).sub(from));
            let off = target.map_or(180.0, |(_, p)| sk_sim::combat::off_axis(me.yaw, 0.0, me.pos, p));
            let reach = target.map_or(0.0, |(t, _)| crate::airfight::BREATH_REACH + radius(f.entity) + radius(t));
            let aloft = f.air.as_ref().is_some_and(|x| x.airborne()) && f.hop.is_none();
            let w = a.world.as_mut();
            let voice = f.breath.as_mut().unwrap();
            let b = voice.breath;
            let said = voice.step(now, || {
                aloft && aim.is_some_and(|d| d.len() < reach) && off <= crate::airfight::BREATH_ARC && w.ray_hit(from, from.add(aim.unwrap())).is_none()
            });
            // (his target out of his arc once he is past it: the flame goes on ahead of him; how far his head turns after it is OPEN)
            let dir = aim.map(|d| if off <= crate::airfight::BREATH_ARC { d.scale(1.0 / d.len().max(1.0)) } else { Vec3::new(sk_sim::dmath::sin(me.yaw), sk_sim::dmath::cos(me.yaw), 0.0) });
            match said {
                crate::airfight::Said::Fire => {
                    println!("fights: {form:08X} (a dragon) breathes: shout {:08X} at {:.0}, {:.0} a second for {:.1} s", b.shout, aim.map_or(0.0, |d| d.len()), b.rate, b.secs);
                    if let (true, Some(dir), Some((t, _))) = (crate::present::on(), dir, target) {
                        let at = a.state.entities.get(&t).map_or(0, |e| e.form);
                        o.push(Out::Show(space, sk_sim::present::Show::Launch { by: form, target: at, from, dir, speed: crate::airfight::FLAME_SPEED, hand: 0, item: b.spell }));
                    }
                }
                crate::airfight::Said::Flame(len) => {
                    if let Some(dir) = dir {
                        for (&id, e) in a.players.iter() {
                            let Some(p) = a.state.entities.get(e) else { continue };
                            let told = !(self.leaves_downed && self.downed_players.contains(&id)) && !(self.unshown_on && self.unshown.get(&form).is_some_and(|m| m.contains(&id)));
                            let near = f.group.contains(&id) || target.is_some_and(|t| t.0 == *e);
                            if !told || !near {
                                continue;
                            }
                            let Some(along) = crate::airfight::flame_touches([from.x, from.y, from.z], [dir.x, dir.y, dir.z], len, [p.pos.x, p.pos.y, p.pos.z], wide, tall) else { continue };
                            if w.ray_hit(from, from.add(dir.scale((along - wide).max(0.0)))).is_none() {
                                f.burns.entry(id).or_insert((0.0, now)).0 += b.rate / TICK_HZ as f32;
                            }
                        }
                    }
                }
                crate::airfight::Said::Nothing => {}
            }
            let over = !voice.shouting();
            let due: Vec<(u16, f32)> = f.burns.iter().filter(|(_, x)| x.0 > 0.0 && (over || now - x.1 >= BURN_EVERY)).map(|(&id, x)| (id, x.0)).collect();
            for (id, burnt) in due {
                f.burns.remove(&id);
                if self.leaves_downed && self.downed_players.contains(&id) {
                    continue; // (r1122) burnt before they went down
                }
                self.hit_id = self.hit_id.wrapping_add(1);
                self.stats.bites += 1;
                self.stats.burns += 1;
                let dmg = blow_sent(self.player_kits.get(&id), self.scale.1, burnt);
                println!("fights: {form:08X} burns #{id} for {dmg:.1} (id {}, its breath)", self.hit_id);
                o.push(Out::All("shieldkin.coop", "npchit", format!("{form:08X} {id} {dmg:.1} m {SERVER_OWNER}:{}", self.hit_id)));
            }
        }
    }

    /// (r934) The dragons this fights that the story grounded (Story::grounded_since: SetAllowFlying(false), Dragonrend), each pass.
    pub fn note_grounded(&mut self, grounded: &dyn Fn(u32) -> bool) {
        self.story_grounded = self.foes.iter().filter(|(k, f)| f.air.is_some() && grounded(**k)).map(|(&k, _)| k).collect();
    }

    /// The wedge guard (HOP_*): a fighting dragon that has made no headway toward a target beyond HOP_FAR for HOP_SECS flies to
    /// HOP_STAND from it and lands on the ground there; while in flight it is carried along the arc each tick (the sim's walk is
    /// overridden). The landing is the server's, so every game's puppet shows the same flight (the stream).
    fn hop_guard(&mut self, space: u32, now: f64) {
        let Some(a) = self.arenas.get_mut(&space) else { return };
        for (form, f) in self.foes.iter_mut().filter(|(_, f)| f.space == space && f.dragon && f.fighting && !f.dead) {
            // (r810, SK_FIGHT_SPAWN_HOLD) a dragon standing at its spawn makes no headway by the hold, not a wedge: its clock waits for it
            if self.spawn_held.contains_key(form) || f.air.as_ref().is_some_and(|a| a.airborne()) {
                f.stuck = None;
                continue;
            }
            if let Some((from, to, t0, t1)) = f.hop {
                if now >= t1 {
                    put(&mut a.state, f.entity, [to[0], to[1], to[2] + 8.0]);
                    f.hop = None;
                    f.stuck = None;
                    continue;
                }
                let k = ((now - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32;
                let rise = HOP_RISE * (k * std::f32::consts::PI).sin();
                put(&mut a.state, f.entity, [from[0] + (to[0] - from[0]) * k, from[1] + (to[1] - from[1]) * k, from[2] + (to[2] - from[2]) * k + rise]);
                continue;
            }
            let Some(e) = a.state.entities.get(&f.entity) else { continue };
            let p = [e.pos.x, e.pos.y, e.pos.z];
            let Some(tp) = a.rt.target(f.entity).and_then(|t| a.state.entities.get(&t)).map(|t| [t.pos.x, t.pos.y, t.pos.z]) else {
                f.stuck = None;
                continue;
            };
            let far = ((tp[0] - p[0]).powi(2) + (tp[1] - p[1]).powi(2)).sqrt();
            // (swinging is fighting: a swing in the last second resets the wait)
            if far <= HOP_FAR || f.swing_until + TICK_HZ as u64 >= a.state.tick {
                f.stuck = None;
                continue;
            }
            match f.stuck {
                Some((_, at)) if ((p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2)).sqrt() >= HOP_HEADWAY => f.stuck = Some((now, p)),
                None => f.stuck = Some((now, p)),
                Some((since, _)) if now - since >= HOP_SECS => {
                    let k = HOP_STAND / far;
                    let mut to = [tp[0] + (p[0] - tp[0]) * k, tp[1] + (p[1] - tp[1]) * k, tp[2]];
                    if let Some(g) = ground_at(a.world.as_mut(), [to[0], to[1], tp[2] + 200.0]) {
                        to = g;
                    }
                    println!(
                        "fights: {form:08X} (a dragon) made no headway toward its target for {:.0} s at ({:.0}, {:.0}, {:.0}), {far:.0} off: it flies to ({:.0}, {:.0}, {:.0}), {HOP_STAND:.0} from it (the wedge guard)",
                        now - since,
                        p[0],
                        p[1],
                        p[2],
                        to[0],
                        to[1],
                        to[2]
                    );
                    f.hop = Some((p, to, now, now + HOP_FLIGHT));
                    f.stuck = None;
                }
                Some(_) => {}
            }
        }
    }

    /// A foe whose fight ended by the cutoff alone (`lost`) and is still the server's starts it again on the nearest player of its space
    /// back within the cutoff (the engine's detection of a hostile in reach, the cutoff standing in). Leg 0's 280 stall (c25b3591-1):
    /// MQ101 270's two story foes (the server's own spawns: no game ever takes them back) stood down when the host stepped 2502 from them
    /// for 1.5 s, and stayed calm for ten minutes with all three players beside them. A placed foe goes back to its owner RELEASE_AFTER
    /// after it calms (its owner's engine re-reports a new fight); until then it is the same. Never one the story stopped (StopCombat).
    fn regain(&mut self, space: u32, now: f64, o: &mut Vec<Out>) {
        let r = self.max_distance(self.exterior(space));
        let Some(a) = self.arenas.get(&space) else { return };
        let back: Vec<(u32, u16)> = self
            .foes
            .iter()
            .filter(|(_, f)| f.space == space && f.lost && !f.fighting && !f.dead)
            .filter(|(k, f)| !f.ambush || (!f.ally && self.hostile_now(**k)))
            .filter_map(|(&form, f)| {
                let e = a.state.entities.get(&f.entity)?;
                let p = [e.pos.x, e.pos.y, e.pos.z];
                let r = f.reach(r);
                // A lost fight stays quiet until an eligible game can show the foe.
                // ShowRules keeps reporting reappearance even outside its group.
                let near = self.poses.iter()
                    .filter(|(id, (s, q))| *s == space && dist2(*q, p) <= r * r && (f.only.is_empty() || f.only.contains(id)))
                    .filter(|(id, _)| self.can_target_player(form, **id) && !self.lies_down(**id))
                    .min_by(|x, y| dist2(x.1 .1, p).total_cmp(&dist2(y.1 .1, p)))?;
                Some((form, *near.0))
            })
            .collect();
        for (form, target) in back {
            if self.disabled.contains(&form) || self.held_out.contains(&form) {
                continue;
            }
            o.extend(self.start(form, 0, None, Some(target), now, "a player is back within its reach"));
        }
    }

    /// The fight's group and each foe's target (the engine's selector over the group): AI ticks.
    fn groups(&mut self, space: u32, now: f64, o: &mut Vec<Out>) {
        // (round 295) an NPC fight no player loads any more ends (AI.md 22: low process runs no combat); both sides go back to their
        // owners' packages (the ally stands down below with no foe left; each is handed back RELEASE_AFTER later)
        let unloaded: Vec<u32> = {
            let a = &self.arenas[&space];
            self.foes
                .iter()
                .filter(|(_, f)| f.space == space && f.fighting && !f.dead && f.only.contains(&NO_PLAYER))
                .filter(|(_, f)| a.state.entities.get(&f.entity).is_none_or(|e| !self.player_loads(space, [e.pos.x, e.pos.y, e.pos.z])))
                .map(|(&form, _)| form)
                .collect()
        };
        for form in unloaded {
            if let Some(with) = self.foes[&form].pair {
                self.unpaired.push((form, with)); // (r1021: main.rs starts it again when a player is back)
            }
            o.extend(self.stop(form, now, "an NPC fight no player loads: the engine's low process runs no combat"));
        }
        // (round 295) an NPC fight's foe that attacks players on sight (an aggro-radius record: the giant) with a player now within the
        // detection cutoff: the party's fight too, as `on_owner_combat` takes one with a player in reach
        let r = self.max_distance(self.arenas[&space].exterior);
        let turned: Vec<u32> = {
            let a = &self.arenas[&space];
            self.foes
                .iter()
                .filter(|(_, f)| f.space == space && f.fighting && !f.dead && f.only.len() == 1 && f.only.contains(&NO_PLAYER))
                .filter(|(_, f)| f.pair.is_none()) // (r1021: a story's pair by its sight of one, `pair_foes`)
                .filter(|(_, f)| a.state.entities.get(&f.entity).is_some_and(|e| self.poses.values().any(|(s, p)| *s == space && dist2(*p, [e.pos.x, e.pos.y, e.pos.z]) <= r * r)))
                .map(|(&form, _)| form)
                .filter(|&form| self.hostile_now(form) && !self.held_out.contains(&form))
                .collect()
        };
        for form in turned {
            println!("fights: {form:08X}: a player within its reach, and it attacks players on sight: the party's fight too");
            if let Some(f) = self.foes.get_mut(&form) {
                f.only.clear();
            }
        }
        let r = self.max_distance(self.arenas[&space].exterior);
        let a = &self.arenas[&space];
        let fighting: Vec<(u32, EntityId)> = self.foes.iter().filter(|(_, f)| f.space == space && f.fighting && !f.dead && !f.ally).map(|(&form, f)| (form, f.entity)).collect();
        // the party's allies in a fight here (`take_ally`): each on the nearest foe; one with no foe left within ALLY_REACH stands down
        let allies: Vec<(u32, EntityId)> = self.foes.iter().filter(|(_, f)| f.space == space && f.fighting && !f.dead && f.ally).map(|(&form, f)| (form, f.entity)).collect();
        let foe_pos: Vec<(Vec3, f32)> = fighting.iter().filter_map(|(k, e)| a.state.entities.get(e).map(|x| (x.pos, self.foes[k].reach(r)))).collect();
        let near = |p: &[f32; 3]| foe_pos.iter().any(|(f, r)| (f.x - p[0]).powi(2) + (f.y - p[1]).powi(2) <= r * r);
        let mut pursued = self.pursued(space, now);
        // a pursued player the fight has reached (within the cutoff) is in it by the cutoff from now on: its pursuit is over (so walking
        // away ends the fight as for anyone)
        let reached: Vec<u16> = pursued.iter().copied().filter(|id| self.poses.get(id).is_some_and(|(s, p)| *s == space && near(p))).collect();
        for id in reached {
            pursued.remove(&id);
            for f in self.foes.values_mut().filter(|f| f.space == space) {
                f.pursue.remove(&id);
            }
        }
        let a = &self.arenas[&space];
        // (by the pose stream: a player who just joined the arena is in the fight before its Join is stepped)
        let group: Vec<u16> =
            a.players.keys().filter(|id| self.poses.get(id).is_some_and(|(s, p)| *s == space && (pursued.contains(id) || near(p)))).copied().collect();
        // a hunter's group: every player in the space (a hunt follows the party; it stands down only when nobody is left in its space)
        let everyone: Vec<u16> = a.players.keys().filter(|id| self.poses.get(id).is_some_and(|(s, _)| *s == space)).copied().collect();
        let secs = a.secs() as f32;
        for &(form, entity) in &allies {
            let p = self.arenas[&space].state.entities.get(&entity).map(|e| [e.pos.x, e.pos.y, e.pos.z]);
            // (r1021) a story's pair: the one its script named, while that one fights
            let named = self.foes[&form].pair.and_then(|w| self.foes.get(&w).filter(|x| x.space == space && x.fighting && !x.dead && !x.ally).map(|x| (w, x.entity)));
            let on = named.or_else(|| p.and_then(|p| if self.foes[&form].joined { self.joined_foe(form, space, p) } else { self.foe_near(space, p, ALLY_REACH) }));
            let a = self.arenas.get_mut(&space).unwrap();
            let f = self.foes.get_mut(&form).unwrap();
            match on {
                Some((_, fe)) => {
                    if a.rt.target(entity) != Some(fe) {
                        a.rt.engage(entity, fe);
                    }
                }
                None => {
                    a.rt.disengage(entity);
                    f.fighting = false;
                    f.calm_since = Some(now);
                    self.stats.ended += 1;
                    println!("fights: {form:08X}'s fight is over: no foe of the server's left within {} (the party's ally stands down)", if f.joined { "its detection's reach".to_string() } else { format!("{ALLY_REACH:.0}") });
                    o.push(Out::Combat { form, fighting: false });
                }
            }
            f.group.clear();
        }
        // where each ally in a fight stands (a foe's selector has them among its targets, as the engine's combat group has whoever fights it)
        let ally_at: Vec<(EntityId, Vec3)> = {
            let a = &self.arenas[&space];
            allies.iter().filter(|(form, _)| self.foes[form].fighting).filter_map(|(_, e)| a.state.entities.get(e).map(|x| (*e, x.pos))).collect()
        };
        for (form, entity) in fighting {
            let group = if self.hunters.contains(&form) { &everyone } else { &group };
            // (round 257) a crime's response: the thieves alone, never a mate beside them
            let thieves: Vec<u16>;
            let group = match self.foes.get(&form) {
                Some(f) if !f.only.is_empty() => {
                    thieves = group.iter().copied().filter(|g| f.only.contains(g)).collect();
                    &thieves
                }
                _ => group,
            };
            // (round 87, `unshown_on`) never a player whose game cannot show this foe: no blow on an empty screen
            let in_reach = !group.is_empty();
            let shown_to: Vec<u16>;
            let group = match self.unshown.get(&form) {
                Some(not) if self.unshown_on && group.iter().any(|g| not.contains(g)) => {
                    shown_to = group.iter().copied().filter(|g| !not.contains(g)).collect();
                    &shown_to
                }
                _ => group,
            };
            // (r1122, `leaves_downed`) whom it may go for; `group` keeps the downed: they are still in the fight, and it does not end
            let standing: Vec<u16> = group.iter().copied().filter(|&g| !self.lies_down(g)).collect();
            // (r1027, SK_FIGHT_JOINS) a guard on a thief goes for no ally of the party's beside it, and nobody for a friend of its own
            let ally_at: Vec<(EntityId, Vec3)> = if !self.joins_on {
                ally_at.clone()
            } else if self.foes[&form].on_thieves() {
                Vec::new()
            } else {
                ally_at.iter().copied().filter(|(e, _)| !allies.iter().any(|(k, x)| x == e && self.friend_of(form, *k))).collect()
            };
            let a = self.arenas.get_mut(&space).unwrap();
            let me = a.state.entities[&entity].clone();
            let beside: Vec<(EntityId, Vec3)> = ally_at.iter().copied().filter(|(_, p)| (p.x - me.pos.x).powi(2) + (p.y - me.pos.y).powi(2) <= ALLY_REACH * ALLY_REACH).collect();
            let current = a.rt.target(entity);
            let valid = current.is_some_and(|c| standing.iter().any(|g| a.players.get(g) == Some(&c)) || beside.iter().any(|(e, _)| *e == c));
            let f = self.foes.get_mut(&form).unwrap();
            if !group.is_empty() || !beside.is_empty() {
                f.met = true;
                f.unshown_since = None;
            } else if self.waits_shown && in_reach && f.air.is_some() {
                // (r1124) players in its reach, and no game shows it yet: their copies are on their way
                if f.unshown_since.is_none() {
                    println!("fights: {form:08X}: no game in its fight shows it yet: the fight waits, {SHOW_WAIT:.0} s at most (SK_FLYER_WAITS_SHOWN)");
                }
                if now - *f.unshown_since.get_or_insert(now) < SHOW_WAIT {
                    continue;
                }
            }
            if group.is_empty() && beside.is_empty() && self.wait_players && !f.met {
                // (r489) nobody has come into it yet (a restore's StartCombat before any game joined): it stands armed, no end, no
                // OnCombatStateChanged(0) to the story; the first player in reach is its group (leg 00k, build 396: it ended at #2's
                // join, "nobody left within 2500", and the story heard the prisoners leave combat and enter it again)
                continue;
            } else if group.is_empty() && beside.is_empty() {
                // nobody left in its fight: it stands down
                a.rt.disengage(entity);
                f.fighting = false;
                f.calm_since = Some(now);
                f.lost = true;
                self.stats.ended += 1;
                println!("fights: {form:08X}'s fight is over: nobody left within {r:.0}");
            } else if standing.is_empty() && beside.is_empty() {
                // (r1122) everyone in reach lies downed: it holds, and goes for the first one up (a wipe's respawn at the door ends it above)
                if current.is_some() {
                    a.rt.disengage(entity);
                    println!("fights: {form:08X} leaves the downed be: nobody stands within its reach (SK_FIGHT_LEAVES_DOWNED)");
                }
            } else if f.clock.due(valid, secs) {
                let cands: Vec<Candidate> = standing
                    .iter()
                    .filter_map(|g| a.players.get(g).copied())
                    .chain(beside.iter().map(|(e, _)| *e))
                    .filter_map(|pe| {
                        let p = a.state.entities.get(&pe)?;
                        let d = ((p.pos.x - me.pos.x).powi(2) + (p.pos.y - me.pos.y).powi(2)).sqrt();
                        let in_view = sk_sim::ai::closemove::in_view(me.pos, me.yaw, p.pos, 95.0 * 0.017_453_292);
                        Some(Candidate {
                            entry: GroupTarget { target: pe, level: 1, stealth_points: 0.0, noticed: true, lost: false, attackers: 0, last_los: secs, last_detected: secs, last_known: secs, lost_at: 0.0, detected_pos: p.pos, known_pos: p.pos, by: entity },
                            zone_ok: true,
                            excluded_child: false,
                            knowledge: Some((0.0, true, in_view, 0.0)),
                            is_current: current == Some(pe),
                            same_class: true,
                            same_space: true,
                            distance: d,
                            reachable: true,
                            other_space_reachable: true,
                            dead: false,
                            downed: false,
                            since_known: 0.0,
                        })
                    })
                    .collect();
                if let Some(t) = cai::select(&cands, 0.0) {
                    if current != Some(t) {
                        a.rt.engage(entity, t);
                    }
                    f.clock.chose(t, secs);
                }
            }
            let mut g = if f.fighting { group.clone() } else { Vec::new() };
            g.sort_unstable();
            if f.group != g {
                f.group = g.clone();
            }
        }
        // a foe killed or stopped is in nobody's fight from now (its group kept until its release, 10 s on, held every other player "in
        // combat" by the facts after the fight was over)
        for f in self.foes.values_mut().filter(|f| f.space == space && (f.dead || !f.fighting)) {
            f.group.clear();
        }
        // what every game is told: whom each foe fights (a fact) and the players in its fight (state)
        let forms: Vec<u32> = self.foes.iter().filter(|(_, f)| f.space == space).map(|(&k, _)| k).collect();
        for form in forms {
            let a = &self.arenas[&space];
            let f = &self.foes[&form];
            let v = if f.fighting { target_value(a, &self.foes, a.rt.target(f.entity)) } else { 0 };
            let was = self.told_target.insert(form, v);
            if was != Some(v) && (v != 0 || was.is_some()) {
                o.push(Out::Fact("target", form, v, space));
            }
            let h = Self::hostile_value(f);
            let g = f.group.clone();
            self.tell_hostile(form, h, space, o);
            if self.told_group.get(&form) != Some(&g) && !(g.is_empty() && !self.told_group.contains_key(&form)) {
                o.push(Out::All(NS, "group", group_payload(form, &g)));
                self.told_group.insert(form, g);
            }
        }
    }

    fn batch(&mut self, space: u32, o: &mut Vec<Out>) {
        let a = &self.arenas[&space];
        let mut v = Vec::new();
        for (&form, f) in self.foes.iter().filter(|(_, f)| f.space == space) {
            let Some(e) = a.state.entities.get(&f.entity) else { continue };
            let mut fl = 0u8;
            if f.dead || e.has(flag::DEAD) {
                fl |= F_DEAD;
            } else if f.fighting {
                fl |= F_COMBAT | F_DRAWN;
                if a.state.tick < f.swing_until && !f.drawing {
                    fl |= F_ATTACKING;
                }
            }
            if f.action {
                fl |= F_ACTION;
            }
            v.push((form, [e.pos.x, e.pos.y, e.pos.z], e.yaw, fl, 0u32));
        }
        if !v.is_empty() {
            let tick45 = self.at_stamp.entry(space).or_default().stamp(a.secs(), space, &mut v); // (r1086, SK_PLACE_AT_STAMP)
            o.push(Out::Batch(space, encode_batch(tick45, space, &v)));
        }
    }

    /// Foes calm or dead for RELEASE_AFTER go back to the games (their copies stop being puppets); an empty arena is dropped.
    fn release(&mut self, now: f64, o: &mut Vec<Out>) {
        // (the server's own spawns stay its own while they live: no game ever ran their AI, so none takes them back)
        let done: Vec<u32> = self
            .foes
            .iter()
            .filter(|(&k, f)| !f.fighting && f.calm_since.is_some_and(|t| now - t >= RELEASE_AFTER) && (f.dead || k & 0xFFFF_0000 != SERVER_NETID))
            // (round 172) a fight the story started and has not stopped stays the server's while its foe lives
            .filter(|(k, f)| f.dead || !self.story_held.contains(k))
            // A calm ambush still loaded by the party has no game owner to resume it.
            // Let regain restart it on approach. Unload, death and StopCombat still release it.
            .filter(|(k, f)| f.dead || !f.ambush || !f.lost || f.ally || !self.player_loads(f.space, f.ground) || !self.hostile_now(**k))
            // (r718) so does a story's alias actor the story turned on the players while the story's changes keep it one: no game's
            // engine takes it back between two of its fights (it waits where its fight left it; `regain` starts it again)
            .filter(|(k, f)| f.dead || !(self.story_foes.contains(*k) && self.turned_alias.contains(*k) && self.hostile_now(**k)))
            .map(|(&k, _)| k)
            .collect();
        for form in done {
            self.story_held.remove(&form);
            let f = self.foes.remove(&form).unwrap();
            println!("fights: {form:08X} handed back ({})", if f.dead { "dead" } else { "calm" });
            let mut left_at = None;
            if let Some(a) = self.arenas.get_mut(&f.space) {
                left_at = a.state.entities.remove(&f.entity).map(|e| ([e.pos.x, e.pos.y, e.pos.z], e.yaw));
                a.rt.disengage(f.entity);
            }
            if let (false, Some((pos, yaw))) = (f.dead, left_at) {
                o.push(Out::Calm { form, space: f.space, pos, yaw });
            }
            if self.told_target.get(&form).is_some_and(|v| *v != 0) {
                o.push(Out::Fact("target", form, 0, f.space));
            }
            self.told_target.remove(&form);
            self.tell_hostile(form, 0, f.space, o);
            if self.told_group.remove(&form).is_some_and(|g| !g.is_empty()) {
                o.push(Out::All(NS, "group", group_payload(form, &[])));
            }
            o.push(Out::Puppets);
        }
        let live: BTreeSet<u32> = self.foes.values().map(|f| f.space).collect();
        self.arenas.retain(|s, _| live.contains(s));
    }
}

/// Does a game's kill report count (coop.rs `kill`)? Not for a foe the server fights that is alive there: its life is the server's
/// (stall-mq103-100-take, batch-1117-0904). A foe the server does not fight, or one already dead in its fight (the report is then the
/// same kill, credited once or as an assist), counts.
/// (mq-run round 103) What a story outcome's calls ask of the fights for placed actors (main.rs `story_outcome_run` and the leg replay
/// alike): the `StartCombat` on the player whose actor is a placed reference (`Fights::story_combat`), and each `SetForcedLandingMarker`
/// (`Fights::note_landing`).
pub fn story_combat_calls(calls: &[crate::story::Call]) -> (Vec<u32>, Vec<(u32, u32)>) {
    use crate::net::CmdArg;
    let player = crate::papyrus::model::PLAYER_REF;
    let starts = calls
        .iter()
        .filter(|c| c.native.eq_ignore_ascii_case("Actor.StartCombat") && c.target != 0 && c.target < 0xFD00_0000 && matches!(c.args.first(), Some(CmdArg::Form(p, _)) if *p == player))
        .map(|c| c.target)
        .collect();
    let lands = calls
        .iter()
        .filter(|c| c.native.eq_ignore_ascii_case("Actor.SetForcedLandingMarker") && c.target != 0)
        .filter_map(|c| match c.args.first() {
            Some(CmdArg::Form(m, _)) => Some((c.target, *m)),
            _ => None,
        })
        .collect();
    (starts, lands)
}

/// (r742) The story's `SetForcedLandingMarker` calls in `calls`, sent to every game rather than the actor's owner game alone
/// (`HELD_DRAGON_STANDS`): their `Route::Owner` becomes `Route::Everyone`. -> how many.
pub fn landing_to_all(calls: &mut [crate::story::Call]) -> usize {
    let mut n = 0;
    for c in calls.iter_mut().filter(|c| c.native.eq_ignore_ascii_case("Actor.SetForcedLandingMarker") && matches!(c.route, crate::story::Route::Owner(_))) {
        c.route = crate::story::Route::Everyone;
        n += 1;
    }
    n
}

/// The share of its health a kept NPC gets up with (`keep_down`, npchealth.rs). A stand-in: the engine's recovery from an essential's
/// bleedout is not decompiled (r939).
pub const KEPT_SHARE: f32 = 0.25;

/// A kNpcBatch's entries' flags (Protocol.h: u16 type, u32 tick, u32 space, u16 count, then 23 bytes each: form, x, y, z, packed yaw,
/// flags, furniture). Empty when the bytes are not one.
pub fn batch_flags(d: &[u8]) -> Vec<(u32, u8)> {
    if d.len() < 12 || u16::from_le_bytes([d[0], d[1]]) != MSG_NPC_BATCH {
        return Vec::new();
    }
    let n = u16::from_le_bytes([d[10], d[11]]) as usize;
    if d.len() < 12 + n * 23 {
        return Vec::new();
    }
    (0..n).map(|i| {
        let o = 12 + i * 23;
        (u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]), d[o + 18])
    }).collect()
}

/// Clears the dead flag of every entry of a kNpcBatch (as `batch_flags` reads it) whose death `has_death` says the server does not
/// have: a game's stream never tells a death as fact (statepipe.rs `Pipe::has_death`; round 33's wolf 0009B0DB, a stale dead flag
/// carried into the next scene). The death itself reaches every game as the pipeline's fact once the server has it. Returns how many
/// were cleared (the forms).
pub fn clear_unledgered_dead(d: &mut [u8], has_death: impl Fn(u32) -> bool) -> Vec<u32> {
    let mut out = Vec::new();
    if d.len() < 12 || u16::from_le_bytes([d[0], d[1]]) != MSG_NPC_BATCH {
        return out;
    }
    let n = u16::from_le_bytes([d[10], d[11]]) as usize;
    if d.len() < 12 + n * 23 {
        return out;
    }
    for i in 0..n {
        let o = 12 + i * 23;
        let form = u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
        if d[o + 18] & F_DEAD != 0 && !has_death(form) {
            d[o + 18] &= !F_DEAD;
            out.push(form);
        }
    }
    out
}

/// kNpcBatch's combat bit.
pub fn in_combat(flags: u8) -> bool {
    flags & F_COMBAT != 0 && flags & F_DEAD == 0
}

fn group_payload(form: u32, g: &[u16]) -> String {
    if g.is_empty() {
        format!("{form:08X} -")
    } else {
        format!("{form:08X} {}", g.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(","))
    }
}

pub fn encode_batch(tick45: u32, space: u32, npcs: &[(u32, [f32; 3], f32, u8, u32)]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + npcs.len() * 23);
    v.extend(MSG_NPC_BATCH.to_le_bytes());
    v.extend(tick45.to_le_bytes());
    v.extend(space.to_le_bytes());
    v.extend((npcs.len() as u16).to_le_bytes());
    for (form, pos, yaw, flags, furniture) in npcs {
        v.extend(form.to_le_bytes());
        for c in pos {
            v.extend(c.to_le_bytes());
        }
        v.extend(crate::simhost::pack_yaw(*yaw).to_le_bytes());
        v.push(*flags);
        v.extend(furniture.to_le_bytes());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_games_stream_never_tells_a_death_the_server_does_not_have() {
        // round 33 (combat-continuity-ends, bcc59a9e): a game's stale dead flag for wolf 0009B0DB went out to the others while the
        // fresh server had it alive; two games killed it. The flag stands only for a death in the server's ledger.
        let mut b = encode_batch(7, 0x3C, &[(0x9B0DB, [1.0, 2.0, 3.0], 0.0, F_DEAD | F_COMBAT, 0), (0x9B0DD, [0.0; 3], 0.0, F_DEAD, 0), (0x9B0DC, [0.0; 3], 0.0, F_COMBAT, 0)]);
        let cleared = clear_unledgered_dead(&mut b, |f| f == 0x9B0DD);
        assert_eq!(cleared, vec![0x9B0DB]);
        assert_eq!(batch_flags(&b), vec![(0x9B0DB, F_COMBAT), (0x9B0DD, F_DEAD), (0x9B0DC, F_COMBAT)], "only the unledgered death's flag goes");
        assert!(clear_unledgered_dead(&mut [1u8, 2, 3], |_| false).is_empty(), "not a batch: untouched");
    }

    const WOLF_A: u32 = 0x0009_B0DD;
    const WOLF_B: u32 = 0x0009_B0DB;
    const TAMRIEL: u32 = 0x3C;

    fn fights() -> Fights {
        // no data: the Open world, the unarmed Nord, every reported foe hostile (the cargo machine has no catalog)
        Fights::new(true, Data::default())
    }

    /// (round 436, slice 0 of the server-run-foes plan) A fight's start is counted by who began it: the server's own rule ...
    #[test]
    fn round436_a_server_begun_start_is_counted_as_the_servers() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let o = f.start(WOLF_A, 0x23ABE, Some((TAMRIEL, [600.0, 0.0, 0.0])), Some(1), 0.0, "a player's blow on a streamed NPC");
        assert!(f.drives(WOLF_A) && o.contains(&Out::Combat { form: WOLF_A, fighting: true }));
        assert_eq!(f.starts.line(), "foe starts: total=1 game=0 server=1 adopted_combat=0 adopted_target=0 game_ally=0 game_npc_fight=0");
        assert_eq!(f.starts.total(), f.stats.started, "every start is counted once");
    }

    /// ... or a game's engine, whose report the server adopted (`on_owner_combat`, `on_owner_target`).
    #[test]
    fn round436_an_adopted_start_is_counted_as_a_games() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        assert!(f.on_owner_combat(WOLF_A, TAMRIEL, [300.0, 0.0, 0.0], 0.0).contains(&Out::Puppets));
        assert!(f.on_owner_combat(WOLF_A, TAMRIEL, [300.0, 0.0, 0.0], 0.1).is_empty(), "already the server's: no second start");
        assert!(f.on_owner_combat(WOLF_B, TAMRIEL, [90000.0, 0.0, 0.0], 0.1).is_empty(), "nobody in reach: no start, none counted");
        assert_eq!(f.starts.line(), "foe starts: total=1 game=1 server=0 adopted_combat=1 adopted_target=0 game_ally=0 game_npc_fight=0");
        assert!(!f.on_owner_target(WOLF_B, (PLAYER_TARGET | 1) as i32, Some((TAMRIEL, [400.0, 0.0, 0.0])), 0.2).is_empty());
        assert_eq!(f.starts.line(), "foe starts: total=2 game=2 server=0 adopted_combat=1 adopted_target=1 game_ally=0 game_npc_fight=0");
        assert_eq!((f.starts.adopted(), f.starts.total()), (2, f.stats.started));
    }

    /// (mq-run round 130) A placed leveled actor the server rolled is fought as its pick (the NPC_ every game shows), whatever base a
    /// game's report names (its own roll's generated FF base, or the leveled template's NPC_).
    #[test]
    fn a_rolled_leveled_actor_is_fought_as_its_pick() {
        let mut f = fights();
        f.picked.insert(0x105A35, 0x829B3);
        let mut o = Vec::new();
        f.adopt(0x105A35, 0xFF000812, TAMRIEL, [13240.0, -53927.0, 933.0], 0.0, 0.0, &mut o);
        assert_eq!(f.foes.get(&0x105A35).map(|x| x.base), Some(0x829B3));
        f.adopt(WOLF_A, 0x23ABE, TAMRIEL, [10829.0, -55338.0, 953.0], 0.0, 0.0, &mut o);
        assert_eq!(f.foes.get(&WOLF_A).map(|x| x.base), Some(0x23ABE), "not rolled: its own base");
    }

    // The phantom of Shroud Hearth Barrow (nav-trap-hall-flames): Wyndelius 000721DF, base 0005FFDF (assault.txt: agg=2, factions
    // dunPlayerAllyFaction 0005A1A4, an ally of PlayerFaction 00000DB1). SF_dunShroudHearthBarrow_Phan_00072210 Fragment_0: SetAV
    // Aggression 2, RemoveFromFaction dunPlayerAllyFaction, AddToFaction dunPlayerEnemyFaction (here 0005A1A5, an enemy of PlayerFaction).
    const WYND: u32 = 0x000721DF;
    const WYND_BASE: u32 = 0x0005FFDF;
    const ALLY_FAC: u32 = 0x0005A1A4;
    const ENEMY_FAC: u32 = 0x0005A1A5;
    const BARROW: u32 = 0x0006CCBB;
    const PHANTOM_DATA: &str = "AI 0005FFDF agg=2 conf=4 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 0005FFDF crime=00000000 factions=0005A1A4:0
AI 00000007 agg=0 conf=0 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 00000007 crime=00000000 factions=0009E0C9:0,000F2073:0,00000DB1:0,0008F3E8:0
FR 0005A1A4 00000DB1 0 2
FR 00000DB1 0005A1A4 0 2
FR 0005A1A5 00000DB1 0 1
";

    fn barrow() -> Fights {
        let mut refs = BTreeMap::new();
        refs.insert(WYND, (WYND_BASE, [902.4, 5601.5, -1693.0]));
        let data = Data { assault: Some(std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(PHANTOM_DATA))), refs, flat: true, ..Data::default() };
        let mut f = Fights::new(true, data);
        f.pose(1, BARROW, [1100.0, 5500.0, -1693.0]);
        f
    }

    fn turned() -> BTreeMap<u32, Live> {
        let mut fs = BTreeMap::new();
        fs.insert(ALLY_FAC, -1);
        fs.insert(ENEMY_FAC, 0);
        let mut m = BTreeMap::new();
        m.insert(WYND, Live { factions: Some(fs), aggression: Some(2), reactions: BTreeMap::new() });
        m
    }

    #[test]
    fn ambush_stays_server_owned_while_the_party_is_in_the_room() {
        // add19162: two story-enabled spiders lost their targets but the room was still loaded.
        // #3 then took 39643 and reported a death before anyone left the Depths.
        use crate::proofinputs::or_not_checked;
        let data = Data::installed(None);
        let cell = 0x152AA;
        let Some(_) = or_not_checked(data.bank.as_ref().filter(|b| b.has(&CellKey::interior(cell))), "SK_BANK missing Ustengrav") else { return };
        let Some(_) = or_not_checked(data.nav.as_ref(), "SK_NAV_CACHE missing all.sknav") else { return };
        let mut f = Fights::new(true, data);
        f.entry_floor = true;
        f.hold_enabled = true;
        let (first, second) = (0x39643, 0x3964B);
        for i in 1..=3 {
            f.pose(i, cell, [2650., 106., -720.]);
        }
        for (id, pos) in [(first, [3864., 24., -210.]), (second, [3889., -67., -199.])] {
            f.data.refs.insert(id, (0xD08C0, pos));
            f.picked.insert(id, 0x23AAA);
            f.story_enabled(id, Some((cell, pos)), 1.);
            assert!(f.drives(id));
            let (_, q) = f.pos_of(id).unwrap();
            let shift = (q[0] - pos[0]).hypot(q[1] - pos[1]);
            assert!((q[2] - pos[2]).abs() < 12., "on the roof: {id:08X} at {q:?}");
            if id == first {
                assert_eq!(shift, 0., "the healthy placement moved");
            } else {
                assert!(shift <= 48.1, "out of the alcove: {q:?}");
            }
        }
        let mut out = vec![];
        f.groups(cell, 2., &mut out);
        for i in 1..=3 {
            f.pose(i, cell, [8100., 2250., -660.]);
        }
        f.groups(cell, 3., &mut out);
        assert!(f.foes[&first].lost && !f.foes[&first].fighting);
        f.release(4. + RELEASE_AFTER, &mut out);
        assert!(f.drives(first) && f.drives(second), "a loaded ambush handed back to the games");
        f.stop(second, 15., "StopCombat while calm");
        f.pose(2, cell, [4100., 400., -720.]);
        f.regain(cell, 16., &mut out);
        f.groups(cell, 16., &mut out); // Same tick as regain in advance. Establish that #2 joined before leaving.
        assert!(f.foes[&first].fighting && !f.foes[&second].fighting);
        f.release(30., &mut out);
        assert!(!f.drives(second), "explicit stop ends the hold");
        for i in 1..=3 {
            f.leave(i);
        }
        f.groups(cell, 50., &mut out);
        f.release(51. + RELEASE_AFTER, &mut out);
        assert!(!f.drives(first), "empty rooms release the ambush");

        // Disable removes a held actor immediately. A death follows the regular calm timeout.
        for i in 1..=3 {
            f.pose(i, cell, [2650., 106., -720.]);
        }
        let pos = [3864., 24., -210.];
        for id in [first, second] {
            f.story_enabled(id, Some((cell, pos)), 63.);
            assert!(f.foes[&id].ambush);
        }
        f.story_disabled(first);
        assert!(!f.drives(first));
        assert_eq!(facts(&f.kill(second, 2, 64., "test"), "death", second), vec![1]);
        f.release(65. + RELEASE_AFTER, &mut out);
        assert!(!f.drives(second));

        // The switch restores the old hand-back even with all three games still in the room.
        f.hold_enabled = false;
        for i in 1..=3 {
            f.pose(i, cell, [2650., 106., -720.]);
        }
        f.story_enabled(first, Some((cell, [3864., 24., -210.])), 80.);
        f.groups(cell, 81., &mut out);
        assert!(f.drives(first));
        for i in 1..=3 {
            f.pose(i, cell, [8100., 2250., -660.]);
        }
        f.groups(cell, 82., &mut out);
        f.release(83. + RELEASE_AFTER, &mut out);
        assert!(!f.drives(first));

        // A live change in aggression cancels both regain and retention.
        f.hold_enabled = true;
        f.data.refs.insert(first, (0x23AAA, pos));
        f.pose(1, cell, [2650., 106., -720.]);
        f.story_enabled(first, Some((cell, pos)), 100.);
        f.groups(cell, 101., &mut out);
        f.pose(1, cell, [8100., 2250., -660.]);
        f.groups(cell, 102., &mut out);
        assert!(f.foes[&first].lost && f.foes[&first].ambush);
        f.story_live(BTreeMap::from([(first, Live { aggression: Some(0), ..Live::default() })]), BTreeMap::new());
        assert!(!f.hostile_now(first));
        f.pose(1, cell, [2650., 106., -720.]);
        f.regain(cell, 103., &mut out);
        assert!(!f.foes[&first].fighting);
        f.release(104. + RELEASE_AFTER, &mut out);
        assert!(!f.drives(first));
    }

    /// mq-run round 45: a foe the story enables is the server's from its enable (Mirmulnir, MQ104 60: round 44 measured 7 s of each
    /// game's engine flying its own dragon before the first combat report adopted him). The phantom stands in: an ally is never taken;
    /// turned, his enable with no player in reach waits, and the server takes him once one comes, before any game's report. The gate off
    /// takes nothing. Old code: no `story_enabled`; only `on_owner_combat` (a game's engine already running him) took a foe.
    #[test]
    fn a_foe_the_story_enables_is_the_servers_from_its_enable() {
        let at = Some((BARROW, [902.4, 5601.5, -1693.0]));
        let mut f = barrow();
        assert!(f.story_enabled(WYND, at, 1.0).is_empty(), "an ally is never taken");
        assert!(!f.drives(WYND));
        // turned on the players, but the only player is far: it waits
        let mut f = barrow();
        f.story_live(turned(), BTreeMap::new());
        f.pose(1, BARROW, [9000.0, 5500.0, -1693.0]);
        assert!(f.story_enabled(WYND, at, 1.0).is_empty());
        assert!(!f.drives(WYND));
        f.advance(2.0);
        assert!(!f.drives(WYND), "nobody in reach yet");
        f.pose(1, BARROW, [1100.0, 5500.0, -1693.0]);
        let o = f.advance(3.0);
        assert!(f.drives(WYND), "taken once a player comes: {o:?}");
        assert!(o.iter().any(|x| matches!(x, Out::Combat { form, fighting: true } if *form == WYND)), "{o:?}");
        // a later game report changes nothing (already the server's)
        assert!(f.on_owner_combat(WYND, BARROW, [902.4, 5601.5, -1693.0], 4.0).is_empty());
        // in reach at once: taken at the enable
        let mut f = barrow();
        f.story_live(turned(), BTreeMap::new());
        assert!(f.story_enabled(WYND, at, 1.0).iter().any(|x| matches!(x, Out::Puppets)));
        assert!(f.drives(WYND));
        // the wait runs out
        let mut f = barrow();
        f.story_live(turned(), BTreeMap::new());
        f.pose(1, BARROW, [9000.0, 5500.0, -1693.0]);
        f.story_enabled(WYND, at, 1.0);
        f.advance(1.0 + ENABLED_WAIT + 1.0);
        f.pose(1, BARROW, [1100.0, 5500.0, -1693.0]);
        f.advance(1.0 + ENABLED_WAIT + 2.0);
        assert!(!f.drives(WYND), "past ENABLED_WAIT the engine's own path decides");
        // the story's disable takes it out
        let mut f = barrow();
        f.story_live(turned(), BTreeMap::new());
        f.story_enabled(WYND, at, 1.0);
        f.story_disabled(WYND);
        assert!(!f.drives(WYND));
        // the off-switch
        let mut f = barrow();
        f.take_enabled = false;
        f.story_live(turned(), BTreeMap::new());
        assert!(f.story_enabled(WYND, at, 1.0).is_empty() && !f.drives(WYND));
    }

    /// Before the scene the phantom is the players' ally by his faction: not a foe, and a game's engine having him in combat is not
    /// adopted. (The old code asked the reaction toward 00000014, the player's reference, which has no factions: Neutral, a foe.)
    #[test]
    fn an_ally_of_the_players_by_faction_is_no_foe_and_not_adopted() {
        let mut f = barrow();
        assert!(!f.hostile_now(WYND));
        assert!(f.on_owner_combat(WYND, BARROW, [902.4, 5601.5, -1693.0], 1.0).is_empty());
        assert!(!f.drives(WYND));
    }

    /// The scene's end (Aggression 2, the ally faction out, the enemy one in) makes him a foe as the story has it, and the server starts
    /// his fight itself with a player in reach, before any game reports one; the same check before the change starts nothing.
    #[test]
    fn the_story_turning_the_phantom_starts_his_fight_on_the_server() {
        let mut f = barrow();
        let at = |form: u32| (form == WYND).then_some((BARROW, [902.4, 5601.5, -1693.0]));
        assert!(f.story_turned(1.0, &at).is_empty(), "nothing turned yet");
        f.story_live(turned(), BTreeMap::new());
        assert!(f.hostile_now(WYND));
        let out = f.story_turned(2.0, &at);
        assert!(out.contains(&Out::Combat { form: WYND, fighting: true }), "{out:?}");
        assert!(f.drives(WYND));
        // once fighting, no second start; a game's later engine report adds nothing
        assert!(!f.story_turned(3.0, &at).contains(&Out::Combat { form: WYND, fighting: true }));
        assert!(f.on_owner_combat(WYND, BARROW, [902.4, 5601.5, -1693.0], 3.5).is_empty());
    }

    /// A foe the story turned that dies in the server's fight and is handed back stays dead: the story's next pass (its factions
    /// unchanged) never takes it in again from its record. Round 66 (batch-1128-0113): the bandits 00097D98/99/9A were killed, handed
    /// back, re-adopted at full health by `story_turned` and shown alive in every game while the ledger said dead, for 66 s.
    #[test]
    fn a_foe_killed_in_the_servers_fight_is_never_taken_in_again() {
        let mut f = barrow();
        let at = |form: u32| (form == WYND).then_some((BARROW, [902.4, 5601.5, -1693.0]));
        f.story_live(turned(), BTreeMap::new());
        let mut out = f.story_turned(1.0, &at);
        run(&mut f, 1.0, 2.0, &mut out);
        let hp = f.health_of(WYND).unwrap();
        let o = f.blow(1, WYND, hp + 10.0, 2.0);
        assert!(o.iter().any(|x| matches!(x, Out::Killed { victim: WYND, .. })), "{o:?}");
        let mut out = Vec::new();
        run(&mut f, 2.0, 2.0 + RELEASE_AFTER + 10.0, &mut out);
        assert!(!f.drives(WYND), "handed back dead");
        for t in 0..5 {
            let o = f.story_turned(RELEASE_AFTER + 20.0 + t as f64, &at);
            assert!(!o.contains(&Out::Combat { form: WYND, fighting: true }), "a dead foe's fight started again: {o:?}");
        }
        assert!(!f.drives(WYND) && f.health_of(WYND).is_none(), "never adopted again");
        let o = f.start(WYND, 0, Some((BARROW, [902.4, 5601.5, -1693.0])), Some(1), RELEASE_AFTER + 30.0, "a game's report");
        assert!(o.is_empty() && !f.drives(WYND), "nor by a game's report: {o:?}");
    }

    /// (r1098, corpses.rs) From its death to the hand-back the fight says where the body lies, and as whom; not of one alive.
    #[test]
    fn r1098_the_fight_says_where_its_dead_foe_lies() {
        let mut f = barrow();
        let at = |form: u32| (form == WYND).then_some((BARROW, [902.4, 5601.5, -1693.0]));
        f.story_live(turned(), BTreeMap::new());
        let mut out = f.story_turned(1.0, &at);
        run(&mut f, 1.0, 2.0, &mut out);
        assert_eq!(f.lies_at(WYND), None, "alive");
        let stood = f.place_of(WYND).unwrap();
        let hp = f.health_of(WYND).unwrap();
        f.blow(1, WYND, hp + 10.0, 2.0);
        let lie = f.lies_at(WYND).expect("dead: its body lies somewhere");
        assert_eq!((lie.space, lie.pos), stood);
        assert!(lie.base != 0);
        let mut out = Vec::new();
        run(&mut f, 2.0, 2.0 + RELEASE_AFTER + 10.0, &mut out);
        assert_eq!(f.lies_at(WYND), None, "handed back: only corpses.rs remembers");
    }

    /// (r718) The story's turn takes an actor the server moves itself where the server has it: the server's own place before a game's
    /// report (none: the report, a game-run actor's). Leg 03 (gym batch-1213-1033): Arvel, the run scene's puppet at 00016054 (8523,
    /// -5164), taken at his web (3918, -3313), his owner's last report. (r736: the old rule, the report alone, is gone with its switch.)
    #[test]
    fn r718_the_turn_takes_the_server_place_before_a_games_report() {
        let web = Some((0x371DE, [3918.0, -3313.0, -1790.0]));
        let puppet = Some((0x371DE, [8523.0, -5164.0, -2055.0]));
        assert_eq!(turn_place(puppet, web), puppet, "the server's own place");
        assert_eq!(turn_place(None, web), web, "a game-run actor: its owner's report");
        assert_eq!(turn_place(Some((0, [1.0, 2.0, 3.0])), web), web, "a place in no known space is none");
        assert_eq!(turn_place(None, None), None, "no place known: none");
    }

    /// (r718) A story-turned foe a running quest's alias holds (`turned_alias`) is not handed back calm while it lives and the story keeps
    /// it a foe: the party out of reach stands its fight down, it waits where it was, and a player back in reach starts it again. One no
    /// alias holds (a region's actor) goes back calm, as before.
    #[test]
    fn r718_a_turned_alias_foe_waits_on_the_server_a_regions_goes_back_calm() {
        let at = |form: u32| (form == WYND).then_some((BARROW, [902.4, 5601.5, -1693.0]));
        for (alias, kept) in [(true, true), (false, false)] {
            let mut f = barrow();
            if alias {
                f.turned_alias = [WYND].into();
            }
            f.story_live(turned(), BTreeMap::new());
            let mut out = f.story_turned(1.0, &at);
            assert!(out.contains(&Out::Combat { form: WYND, fighting: true }), "alias {alias}: started: {out:?}");
            run(&mut f, 1.0, 2.0, &mut out);   // (a second of the fight with the player in it: `met`)
            f.pose(1, 0x3C, [20000.0, 5500.0, -1693.0]);   // (the party goes through a load door: out of its space, out of every reach)
            let mut t = 2.0;
            while t < 1.0 + PURSUE_FOR + RELEASE_AFTER + 15.0 {
                run(&mut f, t, t + 1.0, &mut out);
                t += 1.0;
                out.extend(f.story_turned(t, &at));
            }
            let calm = out.iter().any(|o| matches!(o, Out::Calm { form: WYND, .. }));
            assert_eq!(f.drives(WYND), kept, "alias {alias}: still the server's after the stand-down: {}", f.drives(WYND));
            assert_eq!(calm, !kept, "alias {alias}: handed back calm: {calm}");
            if kept {
                assert!(!f.fighting(WYND), "its fight stood down");
                f.pose(1, BARROW, [1100.0, 5500.0, -1693.0]);
                let mut back = Vec::new();
                run(&mut f, t, t + 2.0, &mut back);
                back.extend(f.story_turned(t + 2.0, &at));
                assert!(f.fighting(WYND), "a player back in reach: its fight again: {back:?}");
            }
        }
    }

    /// No player within the detection cutoff: not started (the cutoff stands in for the engine's detection, not yet run here).
    #[test]
    fn a_checkpoint_death_prevents_a_second_fight_until_retracted() {
        let mut f = barrow();
        f.story_live(turned(), BTreeMap::new());
        let at = [902.4, 5601.5, -1693.0];
        let locate = |_| Some((BARROW, at));
        // A restarted fight manager starts with no live combatants.
        let mut pipe = crate::statepipe::Pipe::open(None, 12);
        pipe.set_authority("death", WYND, 1, 0.0, BARROW, BARROW);
        f.ledger_death(WYND, pipe.has_death(WYND));
        assert!(f.story_turned(1.0, &locate).is_empty(), "dead in the campaign, taken into a new fight");
        assert!(f.on_owner_combat(WYND, BARROW, at, 2.0).is_empty());
        assert!(!f.drives(WYND));
        assert_eq!(f.killer_of(WYND), 0);
        pipe.set_authority("death", WYND, 0, 3.0, BARROW, BARROW);
        f.ledger_death(WYND, pipe.has_death(WYND));
        assert!(f.story_turned(4.0, &locate).contains(&Out::Combat { form: WYND, fighting: true }));
    }

    #[test]
    fn the_story_turned_foe_waits_for_a_player_in_reach() {
        let mut f = barrow();
        f.pose(1, BARROW, [30000.0, 5500.0, -1693.0]);
        f.story_live(turned(), BTreeMap::new());
        assert!(f.story_turned(1.0, &|_| Some((BARROW, [902.4, 5601.5, -1693.0]))).is_empty());
        assert!(!f.drives(WYND));
    }

    /// A faction reaction a script set (Faction.SetEnemy: MQ104's SetEnemy(MQ104DragonFaction, PlayerFaction)) turns every actor of that
    /// faction: here the ally faction made an enemy of PlayerFaction.
    #[test]
    fn a_scripts_faction_reaction_turns_its_members() {
        let mut f = barrow();
        let mut r = BTreeMap::new();
        r.insert((ALLY_FAC, 0x0DB1), 1);
        r.insert((0x0DB1, ALLY_FAC), 1);
        f.story_live(BTreeMap::new(), r);
        assert!(f.hostile_now(WYND));
        let out = f.story_turned(1.0, &|_| Some((BARROW, [902.4, 5601.5, -1693.0])));
        assert!(out.contains(&Out::Combat { form: WYND, fighting: true }), "{out:?}");
    }

    /// (round 435) `story_turned` keeps its candidates between passes (`turned_candidates`): every change of the story's (an actor's
    /// factions, a faction's reaction, each set and taken back, main.rs handing the same maps pass after pass in between) is seen on
    /// the next pass, and each pass's kept list is the fresh reading's. A kept list that outlived a change fails each step here.
    #[test]
    fn the_kept_candidates_follow_every_change_of_the_storys() {
        let at = |form: u32| (form == WYND).then_some((BARROW, [902.4, 5601.5, -1693.0]));
        let fresh = |f: &Fights| assert_eq!(f.turned.as_ref(), Some(&f.turned_candidates()), "the kept candidates are stale");
        let mut reaction = BTreeMap::new();
        reaction.insert((ALLY_FAC, 0x0DB1), 1);
        reaction.insert((0x0DB1, ALLY_FAC), 1);
        let mut f = barrow();
        f.pose(1, BARROW, [30000.0, 5500.0, -1693.0]); // (nobody in reach: nothing starts, the candidates alone are read)
        for pass in 0..3 {
            f.story_live(BTreeMap::new(), BTreeMap::new());
            assert!(f.story_turned(pass as f64, &at).is_empty());
            fresh(&f);
        }
        assert_eq!(f.turned, Some(vec![]), "nothing turned yet");
        // the scene turns him; the same maps again keep the list
        for pass in 0..3 {
            f.story_live(turned(), BTreeMap::new());
            f.story_turned(3.0 + pass as f64, &at);
            fresh(&f);
            assert_eq!(f.turned, Some(vec![(WYND, true)]));
        }
        // taken back before a player came: he is no candidate, and a player in reach starts nothing
        f.story_live(BTreeMap::new(), BTreeMap::new());
        f.pose(1, BARROW, [1100.0, 5500.0, -1693.0]);
        assert!(f.story_turned(6.0, &at).is_empty(), "the story took its change back");
        fresh(&f);
        assert!(!f.drives(WYND));
        // a faction's reaction alone turns its placed members; taken back, none
        f.pose(1, BARROW, [30000.0, 5500.0, -1693.0]);
        f.story_live(BTreeMap::new(), reaction.clone());
        f.story_turned(7.0, &at);
        fresh(&f);
        assert!(f.turned.as_ref().is_some_and(|c| c.contains(&(WYND, true))), "{:?}", f.turned);
        f.story_live(BTreeMap::new(), BTreeMap::new());
        f.story_turned(8.0, &at);
        assert_eq!(f.turned, Some(vec![]));
        // an actor of the story's that is no placed reference is asked each pass (its base is a spawn's, which comes and goes)
        let mut m = turned();
        m.insert(0x00F0_0001, Live { aggression: Some(2), ..Live::default() });
        f.story_live(m, reaction);
        f.story_turned(9.0, &at);
        fresh(&f);
        assert_eq!(f.turned, Some(vec![(WYND, true), (0x00F0_0001, false)]));
        // and with a player in reach the turned one's fight starts, once
        f.pose(1, BARROW, [1100.0, 5500.0, -1693.0]);
        let out = f.story_turned(10.0, &at);
        assert!(out.contains(&Out::Combat { form: WYND, fighting: true }), "{out:?}");
        assert!(!f.story_turned(11.0, &at).contains(&Out::Combat { form: WYND, fighting: true }));
        fresh(&f);
    }

    fn run(f: &mut Fights, from: f64, to: f64, out: &mut Vec<Out>) {
        let mut t = from;
        while t < to {
            t += 0.05;
            out.extend(f.advance(t));
        }
    }

    /// (r996) A fight's archer: each arrow has its draw, told once as a draw and not as a melee swing of the stream, and the server's word
    /// on what he shoots with is his record's bow and arrows. Off (SK_FIGHT_DRAW_SHOW=0): the old stream swing, no draw told.
    #[test]
    fn r996_a_fights_archer_draws_and_names_his_bow_and_arrows() {
        const ARCHER: u32 = 0x0010_0996;
        const BARE: u32 = 0x0010_0997;
        const WR: u32 = 0x3C;
        // (engine-shaped records, no game data: a bow with arrows, the same bow with none)
        let kit = |npc: &str, items: &str| {
            format!("T {npc} tpl=00000000 flags=0 tplist=0 race=00000200 female=0 height=1 bounds=-22,-14,0,22,14,100 items={items} outfit=00000000 csty=00000000 attack_race=00000000 perks=- spells=-\n")
        };
        let lo = format!(
            "# loadout v1\nW 00000A03 class=4 anim=7 dmg=6 reach=1 speed=1 stagger=0 weight=5 skill=8 kw=-\nM 00000A10 dmg=8\nM 00000A11 dmg=10\n\
R 00000200 health=50 magicka=50 stamina=50 mass=1 udmg=4 ureach=96 sregen=5 mregen=3 hm=1 hf=1 spells=- atk=-,-,-,-\n{}{}",
            kit("00000100", "00000A03:1,00000A10:3,00000A11:2"),
            kit("00000101", "00000A03:1")
        );
        let ns = |npc: &str| format!("NS {npc} acbs=100000000000000005000000000064000000000000000000 class=00000300 race=00000200 template=00000000 dnam=- lvln=0\n");
        let det = format!(
            "RS 00000200 boosts=6:5,255:0,255:0,255:0,255:0,255:0,255:0 start=50,50,50\nCL 00000300 skills=1,0,0,1,0,1,0,0,0,0,0,0,0,0,0,0,0,0 hms=1,1,1\n{}{}",
            ns("00000100"),
            ns("00000101")
        );
        let cat: &'static sk_sim::combat::loadout::Catalog<'static> = Box::leak(Box::new(sk_sim::combat::loadout::Catalog::new(Box::leak(lo.into_boxed_str()), Box::leak(det.into_boxed_str())).expect("the records")));
        let ai = "AI 00000100 agg=2 conf=4 energy=50 moral=0 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000\nNF 00000100 crime=00000000 factions=-\n";
        for on in [true, false] {
            let refs = BTreeMap::from([(ARCHER, (0x100, [0.0, 0.0, 0.0])), (BARE, (0x101, [0.0, 0.0, 0.0]))]);
            let data = Data { loadout: Some(cat), assault: Some(std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(ai))), refs, ..Data::default() };
            let mut f = Fights::new(true, data);
            f.draw_shows = on;
            f.pose(1, WR, [0.0, 900.0, 0.0]);
            // before the fight, his record's; then his fight's
            let want = crate::present::Arms { bow: 0xA03, ammo: 0xA11 };
            assert_eq!(f.arms(ARCHER), want);
            assert_eq!(f.arms(BARE), crate::present::Arms { bow: 0xA03, ammo: 0 }, "no arrows in the record: none is made up");
            assert_eq!(f.arms(0x0012_3456), Default::default(), "nobody the server knows");
            let locate = |form: u32| (form == ARCHER).then_some((WR, [0.0, 0.0, 0.0]));
            let mut out = f.request(1, 1, "start", &format!("{ARCHER:08X} 00000100 p0"), 0.0, &locate);
            run(&mut f, 0.0, 30.0, &mut out);
            assert!(f.drives(ARCHER) && f.arms(ARCHER) == want);
            let (mut draws, mut looses, mut arrows, mut order) = (0, 0, 0, Vec::new());
            for o in &out {
                match o {
                    Out::Show(_, sk_sim::present::Show::Attack { actor: ARCHER, release, target }) => {
                        assert_eq!(*target, 0x14, "at the player");
                        order.push(*release);
                        if *release { looses += 1 } else { draws += 1 }
                    }
                    Out::Show(_, sk_sim::present::Show::Launch { by: ARCHER, hand: sk_sim::combat::ARROW, .. }) => arrows += 1,
                    _ => {}
                }
            }
            assert!(arrows >= 2 && looses == arrows, "he shot: {arrows} arrows, {looses} looses");
            let stream_swing = out.iter().any(|o| if let Out::Batch(_, b) = o { batch_flags(b).iter().any(|&(n, fl)| n == ARCHER && fl & F_ATTACKING != 0) } else { false });
            if on {
                assert!(draws == looses || draws == looses + 1, "{draws} draws, {looses} looses");
                assert!(order.iter().enumerate().all(|(i, r)| *r == (i % 2 == 1)), "draw, loose, draw, loose: {order:?}");
                assert!(!stream_swing, "a draw is no melee swing in the stream");
            } else {
                assert!(draws == 0 && stream_swing, "as before r996");
            }
        }
    }

    fn facts(out: &[Out], cls: &str, form: u32) -> Vec<i32> {
        out.iter().filter_map(|o| if let Out::Fact(c, s, v, _) = o { (*c == cls && *s == form).then_some(*v) } else { None }).collect()
    }

    fn groups(out: &[Out], form: u32) -> Vec<String> {
        let p = format!("{form:08X} ");
        out.iter().filter_map(|o| if let Out::All(NS, "group", s) = o { s.strip_prefix(&p).map(str::to_string) } else { None }).collect()
    }

    /// Three players beside two wolves: a requested fight puts all three in its group, each wolf fights one of them by the selector,
    /// every game is told the same, and the wolves are puppets.
    #[test]
    fn a_fight_is_the_servers_and_every_player_near_is_in_it() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [10400.0, -54800.0, 900.0]);
        f.pose(2, TAMRIEL, [10500.0, -54700.0, 900.0]);
        f.pose(3, TAMRIEL, [10300.0, -54900.0, 900.0]);
        let locate = |form: u32| match form {
            WOLF_A => Some((TAMRIEL, [10829.0, -55338.0, 900.0])),
            WOLF_B => Some((TAMRIEL, [11000.0, -55000.0, 900.0])),
            _ => None,
        };
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 00023ABE p0"), 1.0, &locate);
        out.extend(f.request(1, 1, "start", &format!("{WOLF_B:08X} 00023ABE p0"), 1.0, &locate));
        assert!(out.contains(&Out::Puppets));
        assert!(f.drives(WOLF_A) && f.drives(WOLF_B));
        run(&mut f, 1.0, 3.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![1, 2, 3]);
        assert_eq!(groups(&out, WOLF_A).last().map(String::as_str), Some("1,2,3"));
        let t = f.target_of(WOLF_A) as u32;
        assert_eq!(t & 0xFF00_0000, PLAYER_TARGET, "it fights a player");
        assert_eq!(facts(&out, "target", WOLF_A).first().copied(), Some((PLAYER_TARGET | 1) as i32), "the requester first");
        // a batch for the space every few ticks, the wolves fighting
        let b = out.iter().rev().find_map(|o| if let Out::Batch(s, b) = o { (*s == TAMRIEL).then_some(b.clone()) } else { None }).unwrap();
        assert_eq!(u16::from_le_bytes([b[0], b[1]]), 12);
        assert_eq!(u16::from_le_bytes([b[10], b[11]]), 2);
        assert_ne!(b[12 + 18] & F_COMBAT, 0);
    }

    /// A foe the authority disabled leaves its fight at once and never bites again, nor is a fight on it started again; enabled, it may be.
    #[test]
    fn a_disabled_foe_is_out_of_the_fight() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [600.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 2.0, &mut out);
        assert!(f.drives(WOLF_A));
        let off = f.disable(WOLF_A);
        assert!(off.contains(&Out::Puppets) && !f.drives(WOLF_A));
        let mut after = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 2.0, &locate);
        after.extend(f.on_owner_combat(WOLF_A, TAMRIEL, [600.0, 0.0, 0.0], 2.0));
        run(&mut f, 2.0, 20.0, &mut after);
        assert!(!f.drives(WOLF_A), "not adopted again");
        assert!(!after.iter().any(|o| matches!(o, Out::All(_, "npchit", _))), "no blow from a disabled foe");
        f.enable(WOLF_A);
        f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 20.0, &locate);
        assert!(f.drives(WOLF_A), "enabled, it may fight again");
    }

    fn standing(r: u32, base: u32, pos: [f32; 3]) -> crate::createdfoes::Standing {
        crate::createdfoes::Standing { r, quest: 0, alias: -1, base, space: TAMRIEL, pos, exterior: true, live: Live::default() }
    }

    /// (r1040, the gym's `hold near`) A running fight near the party ends and every game is told, the foe stays where it is and alive and
    /// starts none again however near the party stands; one far off, the scene's own and one already dead are left alone. Off (no `hold
    /// near` line, every real server): the same fight goes on.
    #[test]
    fn r1040_a_held_foe_is_out_of_the_fight_and_stays() {
        const FAR: u32 = 0x0009_B0DC;
        const OWN: u32 = 0x0004_D368;
        for held in [true, false] {
            let mut f = fights();
            (1..=3u16).for_each(|p| f.pose(p, TAMRIEL, [100.0 * p as f32, 0.0, 0.0]));
            let mut out = Vec::new();
            for (w, x) in [(WOLF_A, 700.0), (OWN, 800.0), (FAR, 4500.0)] {
                out.extend(f.start(w, 0x23ABE, Some((TAMRIEL, [x, 0.0, 0.0])), Some(1), 0.0, "the server's detection of #1 (serverfoes.rs)"));
            }
            run(&mut f, 0.0, 1.0, &mut out);
            assert!([WOLF_A, OWN, FAR].iter().all(|&w| f.fighting(w)));
            let mut after = Vec::new();
            if held {
                let (say, o) = f.hold_near(3000.0, &[], &[OWN], &[], 1.0);
                assert_eq!(say.len(), 1, "{say:?}");
                assert!(say[0].starts_with(&format!("held {WOLF_A:08X} (base 00023ABE) at (")) && say[0].ends_with("its fight ended"), "{say:?}");
                assert!(o.contains(&Out::Combat { form: WOLF_A, fighting: false }), "its scripts hear the end");
                after.extend(o);
            }
            let at = f.pos_of(WOLF_A).unwrap().1;
            run(&mut f, 1.0, 1.5, &mut after);
            assert_eq!(f.fighting(WOLF_A), !held);
            assert!(f.fighting(OWN), "the scene's own fighter fights on");
            if held {
                assert_eq!(facts(&after, "target", WOLF_A).last(), Some(&0), "every game: it fights nobody");
                assert_eq!(groups(&after, WOLF_A).last().map(String::as_str), Some("-"), "every game: nobody is in its fight");
                let b = after.iter().rev().find_map(|o| if let Out::Batch(_, b) = o { Some(b.clone()) } else { None }).unwrap();
                assert!(batch_flags(&b).iter().any(|&(n, fl)| n == WOLF_A && fl & (F_COMBAT | F_DEAD) == 0), "shown standing, calm, alive");
                assert!(dist2(f.pos_of(WOLF_A).unwrap().1, at) < 100.0 * 100.0, "it is not moved");
            }
            run(&mut f, 1.5, 30.0, &mut after);
            let bites = |w: u32| after.iter().filter(|o| matches!(o, Out::All(_, "npchit", s) if s.starts_with(&format!("{w:08X} ")))).count();
            assert_eq!(bites(WOLF_A) == 0, held, "blows of the held one");
            assert_eq!(f.is_held_out(WOLF_A), held);
            assert!(!f.may_join(WOLF_A), "nor does it join another's fight");
            assert!(!after.iter().any(|o| matches!(o, Out::Fact("death" | "enable", form, ..) if *form == WOLF_A)), "nobody is killed or switched off");
            if held {
                // struck, it defends itself (as an actor of aggression 0 does): a fight by name puts it back
                f.start(WOLF_A, 0x23ABE, Some((TAMRIEL, [700.0, 0.0, 0.0])), Some(1), 30.0, "a player's blow on a streamed NPC");
                assert!(f.fighting(WOLF_A) && !f.is_held_out(WOLF_A));
            }
        }
    }

    /// (r1040) One not in a fight yet: held before it sees the party, when it is hostile and near, or named by the runner; a friend or
    /// one far off is not. The story's turn (`story_turned`), a start by itself, does not start a held one.
    #[test]
    fn r1040_a_hostile_with_no_fight_yet_is_held_before_it_starts_one() {
        for held in [true, false] {
            let mut f = barrow();
            f.story_live(turned(), BTreeMap::new());
            let live = turned()[&WYND].clone();
            let mut w = standing(WYND, WYND_BASE, [902.4, 5601.5, -1693.0]);
            (w.space, w.exterior, w.live) = (BARROW, false, live);
            let mut friend = w.clone();
            (friend.r, friend.live) = (0x72200, Live::default());
            let mut far = w.clone();
            (far.r, far.pos) = (0x72201, [9000.0, 5601.5, -1693.0]);
            if held {
                let (say, o) = f.hold_near(3000.0, &[], &[], &[w.clone(), friend.clone(), far.clone()], 0.0);
                assert_eq!(say, vec![format!("held {WYND:08X} (base {WYND_BASE:08X}) at (902, 5602, -1693) in {BARROW:08X}: it had no fight")]);
                assert!(o.is_empty(), "nothing to tell: it had no fight");
                assert!(f.hold_near(3000.0, &[], &[], &[w.clone()], 0.0).0[0].ends_with("held already"), "asked again, said again");
                assert!(f.hold_near(3000.0, &[], &[WYND, friend.r], &[w.clone(), friend.clone()], 0.0).0.is_empty(), "the scene's own are never held");
                assert_eq!(f.hold_near(3000.0, &[friend.r], &[], &[friend.clone()], 0.0).0.len(), 1, "named by the runner: held");
            }
            let mut out = f.story_turned(1.0, &|_| Some((BARROW, [902.4, 5601.5, -1693.0])));
            run(&mut f, 1.0, 5.0, &mut out);
            assert_eq!(f.fighting(WYND), !held);
        }
    }

    /// A hunting party's member (a runtime spawn, NetId FE01xxxx, an EncBandit base of confidence 4) its owner's engine has fighting
    /// 2800 units from the party comes at the party: the server reads its AI data by the spawn's base (`note_spawn`). Taken in as
    /// base 0 it had no AI data, confidence 0, and ran from the party at once (grudge-ambush, batch-1117-1224: all three ran west
    /// 1200 units in 4 s and the hunt never ended).
    #[test]
    fn a_spawned_foe_fights_by_its_base_and_does_not_flee() {
        // (the training sim's catalog where this machine has it; none: nothing to read AI data from, skipped)
        let Some(text) = crate::simhost::find_catalog("assault.txt").and_then(|p| std::fs::read_to_string(p).ok()) else { return };
        let cat = std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(&text));
        const SURVIVOR: u32 = 0xFE01_0000;
        const BANDIT: u32 = 0x0003_9D01; // EncBandit02Melee1HNordM: conf=4
        let go = |noted: bool| -> f32 {
            let mut f = Fights::new(true, Data { assault: Some(cat.clone()), ..Data::default() });
            if noted {
                f.note_spawn(SURVIVOR, BANDIT);
            }
            f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
            f.pose(2, TAMRIEL, [0.0, 160.0, 0.0]);
            f.pose(3, TAMRIEL, [0.0, -160.0, 0.0]);
            let mut out = f.on_owner_combat(SURVIVOR, TAMRIEL, [-2800.0, 0.0, 0.0], 0.0);
            assert!(f.drives(SURVIVOR), "a foe in reach of the party is the server's");
            run(&mut f, 0.0, 12.0, &mut out);
            f.pos_of(SURVIVOR).map_or(f32::MAX, |(_, p)| dist2(p, [0.0; 3]).sqrt())
        };
        let d = go(true);
        assert!(d < 1500.0, "it came at the party: {d:.0} from the host after 12 s (started 2800)");
        let unnoted = go(false);
        assert!(unnoted > 2800.0, "the old path (base 0, no AI data) ran away: {unnoted:.0}");
    }

    /// The wolves close in and bite: each blow lands in the victim's game once (an npchit with a server id), never twice.
    #[test]
    fn the_server_moves_the_foes_and_their_blows_land_once() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [600.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        let start = f.pos_of(WOLF_A).unwrap().1;
        run(&mut f, 0.0, 20.0, &mut out);
        let now = f.pos_of(WOLF_A).unwrap().1;
        assert!(dist2(now, [0.0; 3]) < dist2(start, [0.0; 3]), "it came at the player: {start:?} -> {now:?}");
        let ids: Vec<&str> = out.iter().filter_map(|o| if let Out::All(_, "npchit", p) = o { p.split_whitespace().last() } else { None }).collect();
        assert!(!ids.is_empty(), "it bit the player in 20 s");
        let set: BTreeSet<&&str> = ids.iter().collect();
        assert_eq!(set.len(), ids.len(), "every blow once");
        assert!(ids.iter().all(|i| i.starts_with("65534:")), "the server's own ids");
    }

    /// The server's passes as main.rs runs them: every 50 ms of real time, one pass at real `stall_at` taking `stall` s; `advance`
    /// gets the running clock (runclock.rs) or, for the old rule, the real clock. Returns (real, the clock fights saw) per pass.
    fn passes(from: f64, to: f64, stall_at: f64, stall: f64, run: bool) -> Vec<(f64, f64)> {
        let mut clock = crate::runclock::RunClock::default();
        let (mut real, mut stalled, mut out) = (from, false, Vec::new());
        clock.step(real);
        let base = from;
        while real < to {
            real += if !stalled && real >= stall_at { stalled = true; stall } else { 0.05 };
            let t = if run { base + clock.step(real) } else { real };
            out.push((real, t));
        }
        out
    }

    /// A stalled server pass is one step of the arena on the running clock, not a burst of catch-up ticks: on the wall clock the wolf
    /// got up to 108 ticks (2 s) of swings in one pass, against players whose poses and blows waited in the socket meanwhile.
    #[test]
    fn a_stalled_pass_is_no_burst_of_fight_ticks() {
        for stall in [0.5, 1.0, 1.5, 2.0] {
            let mut most = [0u64; 2];
            for (k, run) in [true, false].into_iter().enumerate() {
                let mut f = fights();
                f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
                let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
                let _ = f.request(2, 2, "start", &format!("{WOLF_A:08X} 0 p0"), 1.0, &locate);
                for (_, t) in passes(1.0, 5.0, 2.0, stall, run) {
                    let before = f.arenas[&TAMRIEL].state.tick;
                    let _ = f.advance(t);
                    most[k] = most[k].max(f.arenas[&TAMRIEL].state.tick - before);
                }
            }
            assert!(most[0] <= (STEP_TICKS + 1) as u64, "a {stall} s pass ran {} ticks on the running clock", most[0]);
            assert!(most[1] as f64 >= (stall * TICK_HZ as f64).min(108.0) - 2.0, "the old rule's burst: {} ticks", most[1]);
        }
    }

    const STEP_TICKS: u32 = (crate::runclock::STEP_CAP * TICK_HZ as f64) as u32 + 1;

    /// RELEASE_AFTER and ASSIST_WINDOW count the server's running time: a 2 s stall neither hands a dead foe back early nor drops the
    /// credit of the last player who hurt it.
    #[test]
    fn the_release_and_assist_windows_count_running_time() {
        let stall = 2.0;
        // release: killed at 2.0; a 2 s pass at 3.0; back to the games RELEASE_AFTER of running time later (real: + the stall less a step)
        let mut f = fights();
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
        let _ = f.request(2, 2, "start", &format!("{WOLF_A:08X} 0 p0"), 1.0, &locate);
        let ps = passes(1.0, 2.0 + RELEASE_AFTER + 4.0, 3.0, stall, true);
        let mut released = None;
        let mut killed = false;
        for (real, t) in ps {
            if !killed && real >= 2.0 {
                killed = true;
                let _ = f.request(1, 2, "kill", &format!("{WOLF_A:08X} -"), t, &locate);
            }
            let _ = f.advance(t);
            if killed && released.is_none() && !f.drives(WOLF_A) {
                released = Some(real);
            }
        }
        let at = released.expect("handed back");
        let want = 2.0 + RELEASE_AFTER + stall - crate::runclock::STEP_CAP;
        assert!((at - want).abs() < 0.2, "handed back at {at:.2}, want {want:.2}");
        // assist: a blow at 3.0, a 2 s pass, the foe dies of nobody's blow at real 3.0 + ASSIST_WINDOW + 1: still within the window of
        // running time, so the blower is credited (on the wall clock, out of it: nobody's kill)
        for (run, want) in [(true, Some(3u16)), (false, None)] {
            let mut f = fights();
            f.pose(3, TAMRIEL, [0.0, 0.0, 0.0]);
            let _ = f.request(3, 3, "start", &format!("{WOLF_B:08X} 0 p0"), 1.0, &locate);
            let mut blown = false;
            let mut credit = None;
            for (real, t) in passes(1.0, 3.0 + ASSIST_WINDOW + 1.5, 4.0, stall, run) {
                if !blown && real >= 3.0 {
                    blown = true;
                    let _ = f.blow(3, WOLF_B, 1.0, t);
                }
                if credit.is_none() && real >= 3.0 + ASSIST_WINDOW + 1.0 {
                    let k = f.request(1, 3, "kill", &format!("{WOLF_B:08X} -"), t, &locate);
                    credit = k.iter().find_map(|o| if let Out::Killed { killer, .. } = o { Some(*killer) } else { None });
                }
            }
            assert_eq!(credit, want, "running clock {run} (None: nobody's kill, no credit)");
        }
    }

    /// Taken into the server's fights, a foe is out of its furniture: a `furn` 0 fact, once (the seat a game told before is ended in every
    /// game's ledger, so no game puts the puppet back in it: stall-mq103-100-take's coffin). A second start does not tell it again.
    #[test]
    fn an_adopted_foe_is_out_of_its_furniture() {
        let mut f = fights();
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
        let out = f.request(2, 2, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        assert_eq!(facts(&out, "furn", WOLF_A), vec![0], "adopted: out of its furniture");
        let again = f.request(2, 2, "start", &format!("{WOLF_A:08X} 0 p0"), 1.0, &locate);
        assert!(facts(&again, "furn", WOLF_A).is_empty(), "already the server's: not told again");
        let placed = f.place_near(WOLF_B, 2, [300.0, 0.0, 0.0], 2.0);
        assert_eq!(facts(&placed, "furn", WOLF_B), vec![0], "the gym's foe fixture adopts too");
    }

    /// A game's kill of a foe the server fights counts only once the server's fight has it dead (stall-mq103-100-take: a copy that died
    /// early killed the puppet in every game while the server's foe fought on).
    #[test]
    fn a_games_kill_of_a_live_server_foe_does_not_count() {
        let mut f = fights();
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
        let _ = f.request(2, 2, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        assert!(!f.fell(WOLF_A), "alive in the server's fight: a game's kill is refused (main.rs `server_has_death`)");
        let _ = f.request(1, 2, "kill", &format!("{WOLF_A:08X} p2"), 1.0, &locate);
        assert!(f.fell(WOLF_A), "dead there: the same kill, counted once by coop.rs");
        assert!(!f.fell(WOLF_B), "not the server's foe, alive: refused too (r939)");
        f.died_outside(WOLF_B, 1);
        assert!(f.fell(WOLF_B) && f.killer_of(WOLF_B) == 1, "its death outside a fight is the server's (npchealth.rs)");
        f.ledger_death(WOLF_B, false);
        assert!(!f.fell(WOLF_B) && f.killer_of(WOLF_B) == 0, "raised by the server: over");
    }

    /// A story NPC the story keeps (`kept`: crime faction, a running quest's alias) is never killed by the server's fight: a game's `kill`
    /// request (box/main de4b6c0a's story-npc-kept, Gerdur "dies (#2's request)") and a lethal blow make it fall, stop its fight and put
    /// its health back, with no `death` fact (so every game shows it alive); an NPC's kill with no crime faction (the world's) still kills.
    #[test]
    fn a_kept_story_npc_falls_and_never_dies_in_the_servers_fight() {
        const GERDUR: u32 = 0x0001_3489;
        let mut f = fights();
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
        let mut out = f.request(2, 2, "start", &format!("{GERDUR:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 1.0, &mut out);
        f.kept = [GERDUR].into();
        let k = f.request(2, 2, "kill", &format!("{GERDUR:08X} p2"), 1.0, &locate);
        assert!(facts(&k, "death", GERDUR).is_empty() && !f.is_dead(GERDUR), "a game's kill request: down, not dead: {k:?}");
        assert!(!k.iter().any(|o| matches!(o, Out::Killed { .. })), "no kill credited");
        assert!(k.iter().any(|o| matches!(o, Out::All(NS, "hp", s) if s.starts_with("00013489 "))), "its health told to every game");
        // a lethal blow: the same fall
        let mut out = f.request(2, 2, "start", &format!("{GERDUR:08X} 0 p0"), 2.0, &locate);
        out.extend(f.blow(2, GERDUR, 1.0e6, 2.5));
        run(&mut f, 2.5, 4.0, &mut out);
        assert!(facts(&out, "death", GERDUR).is_empty() && !f.is_dead(GERDUR), "a lethal blow: down, not dead");
        assert_eq!(f.stats.kept, 2);
        // the world's kill (an NPC killer with no crime faction: a dragon's) is not the party's to prevent
        let k = f.request(2, 2, "kill", &format!("{GERDUR:08X} 0005A6CA"), 5.0, &locate);
        assert_eq!(facts(&k, "death", GERDUR), vec![1], "an NPC's kill with no crime faction stands");
    }

    /// (r1072, SK_FIGHT_REQUEST_PLACE) Build 470's story-npc-kept with its own numbers: Gerdur in her region in Tamriel, no game her owner, her
    /// editor position in her house; the host by the inn asks her fight with no target named, and her kill 8 s later. On: she fights the
    /// players from where the server has her, and falls there, kept. Off: no fight, and the kill has her house's coordinates in Tamriel.
    /// The same with r1068's rule on and off: it has no part in it.
    #[test]
    fn r1072_a_requested_fight_starts_where_the_server_has_its_npc() {
        const GERDUR: u32 = 0x0001_3489;
        const AT: [f32; 3] = [22_269.0, -46_875.0, -40.0];
        for (on, met) in [(true, true), (true, false), (false, true), (false, false)] {
            let refs: BTreeMap<u32, (u32, [f32; 3])> = [(GERDUR, (0x0001_347C, [-199.0, -32.0, 0.0]))].into();
            let mut f = Fights::new(true, Data { refs, flat: true, ..Data::default() });
            f.met_at_start = met;
            f.pose(1, TAMRIEL, [23_334.0, -44_542.0, -8.0]);
            f.pose(2, TAMRIEL, [23_318.0, -44_560.0, -8.0]);
            f.kept = [GERDUR].into();
            let locate = |_| request_place(on, || Some((TAMRIEL, AT)), None);
            let mut out = f.request(1, 1, "start", &format!("{GERDUR:08X} 0001347C -"), 0.0, &locate);
            run(&mut f, 0.0, 8.0, &mut out);
            let on_player = facts(&out, "target", GERDUR).iter().any(|t| [1, 2].contains(&(*t as u32 ^ PLAYER_TARGET)));
            assert_eq!((f.drives(GERDUR), on_player), (on, on), "on {on}, met {met}: fought, and a player its target within 8 s");
            assert_eq!(f.stats.refused, u64::from(!on) as _, "off: refused, no place known");
            let k = f.request(1, 1, "kill", &format!("{GERDUR:08X} -"), 8.0, &locate);
            assert!(facts(&k, "death", GERDUR).is_empty() && !f.is_dead(GERDUR) && f.stats.kept == 1, "kept either way: {k:?}");
            let (space, p) = f.pos_of(GERDUR).unwrap();
            assert_eq!((space, p[0] > 20_000.0), (TAMRIEL, on), "on {on}: it falls at {p:?}");
        }
        assert_eq!(request_place(true, || None, Some((TAMRIEL, AT))), Some((TAMRIEL, AT)), "the server has none: its owner's report");
    }

    /// Kill: one death fact, the kill credited once to the named player, nothing on a second kill; a death nobody caused credits the
    /// last player who hurt it within the window.
    #[test]
    fn a_death_is_the_servers_once_and_credited_once() {
        let mut f = fights();
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
        let mut out = f.request(2, 2, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 2.0, &mut out);
        let k1 = f.request(1, 2, "kill", &format!("{WOLF_A:08X} p2"), 2.0, &locate);
        let k2 = f.request(3, 2, "kill", &format!("{WOLF_A:08X} p3"), 2.1, &locate);
        assert_eq!(facts(&k1, "death", WOLF_A), vec![1]);
        assert!(k1.iter().any(|o| matches!(o, Out::Killed { victim: WOLF_A, killer: 2, .. })));
        assert!(k2.is_empty(), "a second kill is nothing");
        // nobody's blow: the last player who struck within ASSIST_WINDOW
        let mut out = f.request(2, 2, "start", &format!("{WOLF_B:08X} 0 p0"), 3.0, &locate);
        out.extend(f.blow(3, WOLF_B, 5.0, 3.5));
        let k = f.request(1, 2, "kill", &format!("{WOLF_B:08X} -"), 10.0, &locate);
        assert!(k.iter().any(|o| matches!(o, Out::Killed { victim: WOLF_B, killer: 3, .. })));
        // dead and its fight over: target 0 told, then handed back after RELEASE_AFTER
        let mut out = Vec::new();
        run(&mut f, 2.0, 2.0 + RELEASE_AFTER + 10.0, &mut out);
        assert_eq!(facts(&out, "target", WOLF_A).last(), Some(&0));
        assert!(!f.drives(WOLF_A));
    }

    /// Players' blows come off the server's health; its health running out is its death, by that player.
    /// (r979) A conjured familiar: beside its caster, following in the engine's band, on the wolf that fights the party, one at a time, dead when
    /// struck down, gone when its minute is up or its caster leaves. Never the players' foe.
    #[test]
    fn a_conjured_creature_follows_fights_and_goes() {
        const FAMILIAR: u32 = 0x0006_40B5;
        let mut f = fights();
        let mut out = Vec::new();
        assert_eq!(f.summon(1, FAMILIAR, 60.0, 1, 0.0).0, 0, "a caster nobody has placed");
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let (net, o) = f.summon(1, FAMILIAR, 60.0, 1, 0.0);
        assert!(net & 0xFFFF_0000 == SERVER_NETID && o.iter().any(|x| matches!(x, Out::Spawn(n, _) if *n == net)));
        let at = |f: &Fights, n: u32| f.places().into_iter().find(|p| p.0 == n).map(|p| p.2);
        let off = |f: &Fights, n: u32, p: [f32; 3]| at(f, n).map_or(f32::MAX, |q| dist2(q, p).sqrt());
        assert!(off(&f, net, [0.0; 3]) <= 200.0);
        f.pose(1, TAMRIEL, [1500.0, 0.0, 0.0]);
        run(&mut f, 0.0, 12.0, &mut out);
        assert!(off(&f, net, [1500.0, 0.0, 0.0]) <= crate::summons::FOLLOW_MAX + 60.0, "it follows: {:?}", at(&f, net));
        // the wolf comes for the player: the familiar is on it, and no blow of the familiar's is on a player
        let locate = |_| Some((TAMRIEL, [1900.0, 0.0, 0.0]));
        out.extend(f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 12.0, &locate));
        let hp = |f: &Fights| f.health_of(WOLF_A).unwrap_or(0.0);
        run(&mut f, 12.0, 12.5, &mut out);
        let before = hp(&f);
        run(&mut f, 12.5, 25.0, &mut out);
        assert!(hp(&f) < before || f.is_dead(WOLF_A), "the familiar strikes the wolf: {before} -> {}", hp(&f));
        assert!(!out.iter().any(|x| matches!(x, Out::All("shieldkin.coop", "npchit", p) if p.starts_with(&format!("{net:08X}")))));
        assert!(!out.iter().any(|x| matches!(x, Out::Fact("hostile", n, v, _) if *n == net && *v != 0)), "never the players' foe");
        // a second cast: the first goes
        let gone = |o: &[Out], n: u32| o.iter().filter(|x| matches!(x, Out::Despawn(k) if *k == n)).count();
        let (second, o) = f.summon(1, FAMILIAR, 60.0, 1, 25.0);
        assert!(second != net && gone(&o, net) == 1 && at(&f, net).is_none());
        assert_eq!(f.summon(1, FAMILIAR, 60.0, 1, 25.1).0, 0, "no faster than its cast");
        // struck down: dead (never kept), then taken away
        let mut o = f.kill(second, 0, 26.0, "a test");
        assert!(f.is_dead(second));
        run(&mut f, 26.0, 28.0, &mut o);
        assert_eq!(gone(&o, second), 1);
        // its time, and its caster gone from the space
        let (third, _) = f.summon(1, FAMILIAR, 3.0, 1, 28.0);
        let mut o = Vec::new();
        run(&mut f, 28.0, 30.5, &mut o);
        assert_eq!(gone(&o, third), 0);
        run(&mut f, 30.5, 31.5, &mut o);
        assert_eq!(gone(&o, third), 1);
        let (fourth, _) = f.summon(1, FAMILIAR, 60.0, 2, 32.0);
        f.pose(1, 0x133C6, [0.0; 3]);
        let mut o = Vec::new();
        run(&mut f, 32.0, 32.5, &mut o);
        assert_eq!(gone(&o, fourth), 1);
    }

    /// (r1008) A mate's blow, spell and shout on a conjured familiar are forgiven: nothing off its health, no stagger, no death, every copy put
    /// back to the server's health; the wolf's bite still counts. Off (`SK_SUMMON_BLOW_FORGIVEN=0`): the mate kills it.
    #[test]
    fn r1008_a_mates_blow_on_a_conjured_creature_is_forgiven() {
        const FAMILIAR: u32 = 0x0006_40B5;
        for on in [true, false] {
            let mut f = fights();
            f.forgive_summons = on;
            f.pose(1, TAMRIEL, [0.0; 3]);
            f.pose(2, TAMRIEL, [60.0, 0.0, 0.0]);
            let (net, mut out) = f.summon(1, FAMILIAR, 60.0, 1, 0.0);
            run(&mut f, 0.0, 0.5, &mut out);
            let hp = f.health_of(net).unwrap();
            let o = f.blow(2, net, 8.0, 0.6);
            let told: Vec<&String> = o.iter().filter_map(|x| if let Out::All(_, "hp", p) = x { Some(p) } else { None }).collect();
            if on {
                assert_eq!((f.health_of(net), told), (Some(hp), vec![&format!("{net:08X} 1.0000")]));
                assert_eq!(f.forgives(net), Some(1));
                let uf = &sk_sim::combat::shouts::def(0x13E07).unwrap().words[2];
                let o = f.shouted(2, net, 50.0, uf.stagger, uf.push, 1.0);
                assert!(!o.iter().any(|x| matches!(x, Out::All(_, "knock", _) | Out::Show(..))) && f.health_of(net) == Some(hp));
                f.blow(1, net, 1000.0, 1.1); // (its own caster's too)
                assert!(!f.is_dead(net));
                f.kill(net, 0, 1.2, "a test");
                assert_eq!(f.forgives(net), None, "a dead one is nobody's ally");
            } else {
                assert!(f.health_of(net).unwrap() < hp && f.forgives(net).is_none());
                f.blow(2, net, 1000.0, 0.7);
                assert!(f.is_dead(net), "before r1008");
            }
        }
    }

    /// (r1008) A game that joins after a recast is told of the second familiar alone, with the seconds it has left, and the party's familiar is
    /// in no player's fight on any screen.
    #[test]
    fn r1008_a_late_joiner_is_told_whose_the_living_conjured_creature_is() {
        const FAMILIAR: u32 = 0x0006_40B5;
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0; 3]);
        let told = |f: &Fights, now: f64| f.summons_on_join(3, now);
        assert!(told(&f, 0.0).is_empty());
        let (first, mut out) = f.summon(1, FAMILIAR, 60.0, 1, 0.0);
        let (second, o) = f.summon(1, FAMILIAR, 60.0, 1, 5.0);
        assert!(first != second && o.iter().any(|x| matches!(x, Out::Despawn(n) if *n == first)));
        assert_eq!(told(&f, 25.0), vec![Out::One(3, NS, "summoned", format!("{second:08X} 1 {FAMILIAR:08X} 40"))]);
        let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
        out.extend(f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 25.0, &locate));
        run(&mut f, 25.0, 28.0, &mut out);
        assert!(!out.iter().any(|x| matches!(x, Out::All(_, "group", p) if p.starts_with(&format!("{second:08X}")) && p.len() > 8 + 1)), "in no player's fight");
        f.kill(second, 0, 28.0, "a test");
        assert!(told(&f, 28.1).is_empty());
    }

    /// (r971, 4.6) Unrelenting Force on a foe of the server's fight: the first word staggers it, the third knocks it down, both off
    /// the server's health, and every game is told the one knock-down.
    #[test]
    fn a_shout_staggers_and_the_third_word_knocks_down() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [200.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 1.0, &mut out);
        let hp = f.health_of(WOLF_A).unwrap();
        assert!(hp > 0.0);
        let has = |o: &[Out], n: &str| o.iter().any(|x| matches!(x, Out::All("shieldkin.fight", k, _) if *k == n));
        let uf = &sk_sim::combat::shouts::def(0x13E07).unwrap().words;
        assert!(f.places().iter().any(|p| p.0 == WOLF_A), "a shout's cone has it");
        let o = f.shouted(1, WOLF_A, 1.0, uf[0].stagger, uf[0].push, 1.0);
        assert!(!has(&o, "knock"), "the first word pushes nobody");
        let o = f.shouted(1, WOLF_A, 1.0, uf[2].stagger, uf[2].push, 1.1);
        assert!(has(&o, "knock"), "the third word knocks it down");
        let o = f.shouted(1, WOLF_A, hp, uf[2].stagger, uf[2].push, 1.2);
        assert!(!has(&o, "knock") && f.is_dead(WOLF_A), "a killing word is a death, not a knock-down");
    }

    /// (r999, SK_FIGHT_FILL_AT_START) `n` blows of `dmg` on `form` between its crime's answer and the arena's next step, then 5 s of its
    /// fight, three in the party: (the health left after each blow, dead in the window, its health and fraction 5 s on).
    fn opening_blows(fill: bool, data: Data, form: u32, base: u32, n: usize, dmg: f32) -> (Vec<f32>, bool, Option<f32>, Option<f32>) {
        let mut f = Fights::new(true, data);
        f.fill_at_start = fill;
        f.scale = crate::coop::scale_for(3, &crate::coop::Settings::default());
        f.picked.insert(form, base);
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let mut o = Vec::new();
        assert!(f.start_crime(form, Some((TAMRIEL, [600.0, 0.0, 0.0])), 1, 0.0, &mut o));
        let mut left = Vec::new();
        for _ in 0..n {
            o.extend(f.blow(1, form, dmg, 0.0));
            left.push(f.health_of(form).unwrap());
        }
        let dead = f.is_dead(form);
        run(&mut f, 0.0, 5.0, &mut o);
        (left, dead, f.health_of(form), f.health_fraction(form))
    }

    /// (r999) Blows struck before the arena's next step come off the whole pool and are kept. Off: they come off a placeholder 100, two of
    /// 60 kill on it, and what a lesser one took is forgotten.
    #[test]
    fn r999_the_first_blows_come_off_the_whole_pool() {
        let whole = 100.0 * 2.2;
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        let (left, dead, after, frac) = opening_blows(true, Data::default(), WOLF_A, 0, 2, 60.0);
        assert!(near(left[0], whole - 60.0) && near(left[1], whole - 120.0) && !dead, "{left:?}");
        assert!(near(after.unwrap(), whole - 120.0) && near(frac.unwrap(), 100.0 / 220.0), "nothing forgotten: {after:?} {frac:?}");
        // the switch off: the old fault, as the five runs of 24 Dec had it
        let (left, dead, _, _) = opening_blows(false, Data::default(), WOLF_A, 0, 2, 60.0);
        assert!(near(left[0], 40.0) && dead, "off: killed on the placeholder: {left:?}");
        let (left, _, after, _) = opening_blows(false, Data::default(), WOLF_A, 0, 1, 60.0);
        assert!(near(left[0], 40.0) && near(after.unwrap(), whole), "off: the blow is forgotten: {left:?} {after:?}");
    }

    /// (r999, SK_FIGHT_START_CLOCK) What a fight begun on a clock 2.1 s ahead of the fights' own does (main.rs `fight_start_now`'s old
    /// clock after 2.1 s of stalls): its arena stands until the fights' clock is there. On the fights' own clock it runs at once.
    #[test]
    fn r999_a_fight_begun_on_a_clock_ahead_stands_until_the_fights_clock_is_there() {
        let ticks = |ahead: f64| {
            let mut f = fights();
            f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
            let mut o = Vec::new();
            f.start_crime(WOLF_A, Some((TAMRIEL, [600.0, 0.0, 0.0])), 1, 10.0 + ahead, &mut o);
            run(&mut f, 10.0, 12.0, &mut o);
            f.arenas[&TAMRIEL].state.tick
        };
        assert!(ticks(0.0) as f64 >= 1.9 * TICK_HZ as f64, "{}", ticks(0.0));
        assert_eq!(ticks(2.1), 0, "frozen for all of the first 2 s");
    }

    /// (r999, class Q; this machine's export) Riften's guard 0010DE2A (000AA922 by the leveled list) at party level 1: the engine's rule for
    /// his health (ai/autocalc.rs, SE 24258: race 50 + offset 50 + 19 levels x 5 + the class's share of 190 points, 57) is 252, what the
    /// record's own DNAM holds and what the game read of him (r997c-r940, "health 252.0"); times 2.2 for three players, 554.4, is his pool
    /// from the first blow and 5 s on. The same for a draugr, a Helgen soldier and Mirmulnir. A blow meets his armour from the first too.
    #[test]
    fn r999_real_records_are_whole_from_the_first_blow() {
        let Some(cat) = crate::proofinputs::or_not_checked(crate::simhost::loadout_catalog(), "no loadout.txt and detection.txt") else { return };
        const GUARD: u32 = 0x0010_DE2A;
        let g = sk_sim::combat::loadout::load_full(cat, 0x000A_A922, 1, GUARD as u64).expect("the guard");
        assert_eq!((g.level, g.stats.health), (20, 252.0));
        for (name, form, base) in [("the guard", GUARD, 0x000A_A922u32), ("a draugr of Bleak Falls Barrow", 0x000A_695F, 0x0001_E7B3), ("a Helgen soldier", 0x0004_D368, 0x0004_D366), ("Mirmulnir", 0x0005_A6CA, 0x0001_CA05)] {
            let of = sk_sim::combat::loadout::load_full(cat, base, 1, form as u64).unwrap_or_else(|| panic!("{name}: no loadout")).stats;
            let whole = of.health * 2.2;
            let data = || Data { loadout: Some(cat), ..Data::default() };
            println!("r999: {name} {base:08X}: record {}, pool {whole}, armour {}", of.health, of.armor_rating);
            let (left, dead, after, _) = opening_blows(true, data(), form, base, 2, 12.9);
            assert!((left[0] - (whole - 12.9)).abs() < 0.01 && !dead, "{name}: {left:?} of {whole}");
            assert!((after.unwrap() - (whole - 25.8)).abs() < 0.01, "{name}: 5 s on {after:?} of {whole}");
            let (left, _, after, _) = opening_blows(false, data(), form, base, 1, 12.9);
            assert!((left[0] - 87.1).abs() < 0.01 && (after.unwrap() - whole).abs() < 0.01, "{name}, off: {left:?}, then {after:?}");
            // the damage rule's reading of him (main.rs: `blow_target`) before the first step: his own kit, not the unarmed Nord's
            for fill in [true, false] {
                let mut f = Fights::new(true, data());
                f.fill_at_start = fill;
                f.picked.insert(form, base);
                f.pose(1, TAMRIEL, [0.0; 3]);
                f.start_crime(form, Some((TAMRIEL, [600.0, 0.0, 0.0])), 1, 0.0, &mut Vec::new());
                let seen = f.blow_target(form, 1).unwrap().0;
                assert_eq!(seen, if fill { of } else { sk_sim::combat::Stats::unarmed_nord() }, "{name}, fill {fill}");
            }
        }
    }

    /// (r1006, SK_BLOW_ROLLED_BASE) The blow that opens a fight meets the NPC_ the server rolled; off: the placed base; no base known: none.
    #[test]
    fn r1006_the_opening_blow_meets_the_rolled_npc() {
        let placed = 0x0001_E7A0; // (LvlAnimalForestPredator)
        let mut f = Fights::new(true, Data { refs: [(WOLF_A, (placed, [0.0; 3]))].into_iter().collect(), ..Data::default() });
        assert_eq!((f.blow_base(WOLF_A, true), f.blow_base(WOLF_A, false)), (placed, placed), "nothing rolled: its base either way");
        f.picked.insert(WOLF_A, 0x0002_3ABE);
        assert_eq!((f.blow_base(WOLF_A, true), f.blow_base(WOLF_A, false)), (0x0002_3ABE, placed));
        f.picked.insert(0x0012_3456, 0x0002_3ABE);
        assert_eq!(f.blow_base(0x0012_3456, true), 0, "a reference of no known base stays unknown, as before");
    }

    /// (r1006; this machine's export) Riften's guard 0010DE2A, placed as 0010D157, rolled 000AA922: main.rs's reading of him before his fight is
    /// his fight's own (`blow_target`) with the switch on, and another NPC's with it off.
    #[test]
    fn r1006_real_guard_is_the_same_man_before_his_fight_and_in_it() {
        let Some(cat) = crate::proofinputs::or_not_checked(crate::simhost::loadout_catalog(), "no loadout.txt and detection.txt") else { return };
        const GUARD: u32 = 0x0010_DE2A;
        let refs = [(GUARD, (0x0010_D157u32, [600.0f32, 0.0, 0.0]))].into_iter().collect();
        let mut f = Fights::new(true, Data { loadout: Some(cat), refs, ..Data::default() });
        f.picked.insert(GUARD, 0x000A_A922);
        let before = |f: &Fights, rolled| sk_sim::combat::loadout::load(cat, f.blow_base(GUARD, rolled), f.party_level, GUARD as u64).unwrap_or_else(sk_sim::combat::Stats::unarmed_nord);
        let (on, off) = (before(&f, true), before(&f, false));
        f.pose(1, TAMRIEL, [0.0; 3]);
        assert!(f.start_crime(GUARD, Some((TAMRIEL, [600.0, 0.0, 0.0])), 1, 0.0, &mut Vec::new()));
        let fighting = f.blow_target(GUARD, 1).unwrap().0;
        println!("r1006: armour before his fight {} (rolled), {} (placed base), in it {}", on.armor_rating, off.armor_rating, fighting.armor_rating);
        assert_eq!(on, fighting);
        assert_ne!(off, fighting);
    }

    #[test]
    fn players_blows_kill_it_on_the_servers_health() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [200.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 1.0, &mut out);
        let hp = f.health_of(WOLF_A).unwrap();
        assert!(hp > 0.0);
        let o = f.blow(1, WOLF_A, hp * 0.5, 1.0);
        // the server's health told to every game, as a fraction of the whole (no game's engine changes a puppet's health: Harm.cpp), and
        // (r899, SE 37633; r905: this expectation predated it) the struck NPC's Hit line asked with the blow's numbers (barks.rs gates it)
        assert_eq!(o, vec![Out::All("shieldkin.fight", "hp", format!("{WOLF_A:08X} 0.5000")), Out::Bark { npc: WOLF_A, space: TAMRIEL, sub: sk_sim::ai::barks::SUB_HIT, target: 1, hit: Some((hp * 0.5, hp)) }]);
        let o = f.blow(1, WOLF_A, hp, 1.1);
        assert!(o.iter().any(|x| matches!(x, Out::Killed { victim: WOLF_A, killer: 1, .. })));
        assert!(!o.iter().any(|x| matches!(x, Out::All(_, "hp", _))), "a death is its own fact, never a health of 0");
        assert!(f.is_dead(WOLF_A));
    }

    /// (mq-run round 104) Three players' killing blows on one foe in the same moment: one death, once, one killer (the first blow that
    /// ran it out); the later two change nothing. The foe the server fights the party with is the party's (`fights_party`), its ally
    /// and a dead one are not.
    #[test]
    fn three_players_killing_blows_at_once_are_one_death_once() {
        let mut f = fights();
        for p in 1..=3u16 {
            f.pose(p, TAMRIEL, [p as f32 * 40.0, 0.0, 0.0]);
        }
        let locate = |_| Some((TAMRIEL, [200.0, 0.0, 0.0]));
        assert!(!f.fights_party(WOLF_A), "no fight yet");
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 1.0, &mut out);
        assert!(f.fights_party(WOLF_A), "the server fights the party with it");
        let hp = f.health_of(WOLF_A).unwrap();
        let mut o = Vec::new();
        for p in [2u16, 1, 3] {
            o.extend(f.blow(p, WOLF_A, hp, 1.0));
        }
        let deaths = o.iter().filter(|x| matches!(x, Out::Fact("death", WOLF_A, 1, _))).count();
        let kills: Vec<u16> = o.iter().filter_map(|x| if let Out::Killed { victim: WOLF_A, killer, .. } = x { Some(*killer) } else { None }).collect();
        assert_eq!((deaths, kills), (1, vec![2]), "one death fact, one kill, the first blow's: {o:?}");
        assert!(f.is_dead(WOLF_A) && !f.fights_party(WOLF_A));
        assert!(f.blow(1, WOLF_A, hp, 1.2).is_empty(), "a blow on the dead is nothing");
    }

    /// (mq-run round 92) The story reads a foe's health as the fraction the server's fight has (GetActorValuePercentage: MQ304's Tsun
    /// yields below half): whole before a blow, the blows' share after, and a stopped fight (the story's StopCombat) keeps it.
    #[test]
    fn the_storys_health_fraction_is_the_servers_fights() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [200.0, 0.0, 0.0]));
        assert_eq!(f.health_fraction(WOLF_A), None, "no fight: the story keeps its own (whole)");
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 1.0, &mut out);
        assert_eq!(f.health_fraction(WOLF_A), Some(1.0), "whole before any blow");
        let hp = f.health_of(WOLF_A).unwrap();
        f.blow(1, WOLF_A, hp * 0.6, 1.0);
        let h = f.health_fraction(WOLF_A).unwrap();
        assert!((h - 0.4).abs() < 1e-4, "0.4 of it after a blow of 0.6 ({h})");
        let o = f.stop(WOLF_A, 1.2, "the story's StopCombat");
        assert!(o.iter().any(|x| matches!(x, Out::Combat { form: WOLF_A, fighting: false })), "the stop ends its fight: {o:?}");
        assert!(f.health_fraction(WOLF_A).is_some_and(|h| (h - 0.4).abs() < 1e-4), "stood down, its health stays the server's");
    }

    /// (r637) A placed foe handed back calm says where the fight left him (`Out::Calm`: main.rs gives him back to the exterior region
    /// that had him, streamnpcs `give_back`); a dead one does not (the dead stay the fights' kill, no region adopts a corpse).
    #[test]
    fn r637_a_calm_hand_back_says_where_the_fight_left_him() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [200.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        out.extend(f.request(1, 1, "start", &format!("{WOLF_B:08X} 0 p0"), 0.0, &locate));
        run(&mut f, 0.0, 1.0, &mut out);
        out.extend(f.stop(WOLF_A, 1.0, "the story's StopCombat"));
        out.extend(f.request(1, 1, "kill", &format!("{WOLF_B:08X} -"), 1.0, &locate));
        run(&mut f, 1.0, 2.0 + RELEASE_AFTER, &mut out);
        assert!(!f.drives(WOLF_A) && !f.drives(WOLF_B), "both handed back");
        let calm: Vec<_> = out.iter().filter_map(|o| if let Out::Calm { form, space, pos, .. } = o { Some((*form, *space, *pos)) } else { None }).collect();
        assert_eq!(calm.len(), 1, "{calm:?}");
        let (form, space, pos) = calm[0];
        assert_eq!((form, space), (WOLF_A, TAMRIEL));
        assert!(pos[0].hypot(pos[1]) < 2000.0, "where the fight left him: {pos:?}");
    }

    /// A blow's `hp` is the fraction of the foe's whole health at its first blow (every game's copy has its own maximum).
    #[test]
    fn each_blow_tells_the_servers_health_as_a_fraction() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [200.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 1.0, &mut out);
        let hp = f.health_of(WOLF_A).unwrap();
        let fracs: Vec<String> = [0.25f32, 0.25, 0.25]
            .iter()
            .enumerate()
            .flat_map(|(i, &d)| f.blow(1 + i as u16 % 2, WOLF_A, hp * d, 1.0 + i as f64 * 0.1))
            .filter_map(|o| if let Out::All("shieldkin.fight", "hp", p) = o { Some(p) } else { None })
            .collect();
        assert_eq!(fracs, vec![format!("{WOLF_A:08X} 0.7500"), format!("{WOLF_A:08X} 0.5000"), format!("{WOLF_A:08X} 0.2500")]);
    }

    /// (mq-run round 257, crime.rs) A crime's response: the guard fights the thief alone, on every screen (its `target` fact and its
    /// group name the thief only), never the mates beside them; a mate who strikes it too is a second thief and joins its fight; the
    /// thief walking away ends it (handed back, back to its post by its own packages); a party fight already under way is left alone.
    #[test]
    fn round257_a_crimes_response_fights_the_thief_alone_and_ends_when_the_thief_leaves() {
        let mut f = fights();
        for p in 1..=3u16 {
            f.pose(p, TAMRIEL, [p as f32 * 100.0, 0.0, 0.0]);
        }
        let mut out = Vec::new();
        assert!(f.start_crime(WOLF_A, Some((TAMRIEL, [600.0, 0.0, 0.0])), 2, 0.0, &mut out), "taken into the thief's fight");
        run(&mut f, 0.0, 5.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![2], "the thief alone: never the mates beside them");
        assert!(facts(&out, "target", WOLF_A).iter().all(|&v| v == (PLAYER_TARGET | 2) as i32), "every screen: the thief is its target");
        assert!(groups(&out, WOLF_A).iter().all(|g| g == "2"), "{:?}", groups(&out, WOLF_A));
        assert_eq!(f.crime_targets(WOLF_A), vec![2]);
        // a race: player 3 strikes it too (a crime of their own): both thieves, still never player 1
        assert!(f.start_crime(WOLF_A, None, 3, 5.0, &mut out));
        run(&mut f, 5.0, 8.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![2, 3]);
        // both thieves leave (a cell change, far away): the fight is over and the guard is handed back; player 1 never drew it back
        for p in 2..=3u16 {
            f.pose(p, TAMRIEL, [60000.0, 60000.0, 0.0]);
        }
        let mut out = Vec::new();
        run(&mut f, 8.0, 10.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), Vec::<u16>::new());
        assert_eq!(facts(&out, "target", WOLF_A), vec![0]);
        run(&mut f, 10.0, 10.0 + RELEASE_AFTER + 1.0, &mut out);
        assert!(!f.drives(WOLF_A), "handed back");
        // a foe already in the party's fight is left in it (no thief-only restriction put on a story fight)
        let mut g = fights();
        g.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let mut out = g.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &|_| Some((TAMRIEL, [200.0, 0.0, 0.0])));
        run(&mut g, 0.0, 1.0, &mut out);
        assert!(g.start_crime(WOLF_A, None, 1, 1.0, &mut out));
        assert!(g.crime_targets(WOLF_A).is_empty() && g.fights_party(WOLF_A));
    }

    /// (r882, r880 category 7) The server decides combat: a crime's response is told as the server's own `target` and `hostile` facts
    /// (the thief, never a mate), with no game having reported anything; calm again, both go to 0 once. A party fight (no thief) is
    /// never `hostile` (a bandit's or a wolf's anger is no crime). SK_SERVER_HOSTILE_FACTS=0: no `hostile` fact (the old path).
    #[test]
    fn r882_the_servers_crime_fight_tells_target_and_hostile_itself() {
        let mut f = fights();
        for p in 1..=3u16 {
            f.pose(p, TAMRIEL, [p as f32 * 100.0, 0.0, 0.0]);
        }
        let mut out = Vec::new();
        assert!(f.start_crime(WOLF_A, Some((TAMRIEL, [600.0, 0.0, 0.0])), 2, 0.0, &mut out));
        run(&mut f, 0.0, 5.0, &mut out);
        assert_eq!(facts(&out, "hostile", WOLF_A), vec![2], "told once: hostile to the thief (#2), never the mates");
        assert!(facts(&out, "target", WOLF_A).iter().all(|&v| v == (PLAYER_TARGET | 2) as i32) && !facts(&out, "target", WOLF_A).is_empty());
        assert_eq!(f.hostile_to(WOLF_A), 2);
        assert!(f.decides_combat_facts());
        // the thief leaves: calm, `hostile` 0 told once, then nothing more (handed back)
        f.pose(2, TAMRIEL, [60000.0, 60000.0, 0.0]);
        let mut out = Vec::new();
        run(&mut f, 5.0, 10.0 + RELEASE_AFTER + 1.0, &mut out);
        assert_eq!(facts(&out, "hostile", WOLF_A), vec![0]);
        assert_eq!(f.hostile_to(WOLF_A), 0);
        // a party fight: target facts, never hostile
        let mut g = fights();
        g.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let mut out = g.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &|_| Some((TAMRIEL, [200.0, 0.0, 0.0])));
        run(&mut g, 0.0, 3.0, &mut out);
        assert!(!facts(&out, "target", WOLF_A).is_empty() && facts(&out, "hostile", WOLF_A).is_empty());
        // off: no hostile fact
        let mut h = fights();
        h.hostile_facts = false;
        h.pose(2, TAMRIEL, [200.0, 0.0, 0.0]);
        let mut out = Vec::new();
        assert!(h.start_crime(WOLF_A, Some((TAMRIEL, [600.0, 0.0, 0.0])), 2, 0.0, &mut out));
        run(&mut h, 0.0, 3.0, &mut out);
        assert!(facts(&out, "hostile", WOLF_A).is_empty() && !h.decides_combat_facts());
    }

    /// The party walks away (20 000 units): the fight is over for everyone (group empty, target 0), the foe is handed back.
    #[test]
    fn leaving_ends_the_fight_for_everyone() {
        let mut f = fights();
        for p in 1..=3u16 {
            f.pose(p, TAMRIEL, [p as f32 * 100.0, 0.0, 0.0]);
        }
        let locate = |_| Some((TAMRIEL, [800.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 5.0, &mut out);
        assert_eq!(f.group_of(WOLF_A).len(), 3);
        for p in 1..=3u16 {
            f.pose(p, TAMRIEL, [20000.0 + p as f32 * 100.0, 20000.0, 0.0]);
        }
        let mut out = Vec::new();
        run(&mut f, 5.0, 7.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), Vec::<u16>::new());
        assert_eq!(facts(&out, "target", WOLF_A), vec![0]);
        assert_eq!(groups(&out, WOLF_A), vec!["-".to_string()]);
        run(&mut f, 7.0, 7.0 + RELEASE_AFTER + 1.0, &mut out);
        assert!(!f.drives(WOLF_A));
    }

    /// A player out of reach of the fight is not in it (the detection's distance cutoff outdoors: 2500 x 2.1).
    #[test]
    fn a_request_on_a_far_player_sends_the_foe_after_them_until_its_pursuit_runs_out() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 1.0, &|_| Some((TAMRIEL, [8000.0, 0.0, 0.0])));
        run(&mut f, 1.0, 3.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![1], "6000+ units off, beyond the cutoff: still in its fight (it was set on them)");
        assert_eq!(f.target_of(WOLF_A), (PLAYER_TARGET | 1) as i32);
        // the player runs off for good: once the pursuit runs out, the fight is over
        f.pose(1, TAMRIEL, [-60000.0, 0.0, 0.0]);
        run(&mut f, 3.0, 1.0 + PURSUE_FOR + 2.0, &mut out);
        assert!(f.group_of(WOLF_A).is_empty(), "the pursuit ran out: {:?}", f.group_of(WOLF_A));
        assert_eq!(f.target_of(WOLF_A), 0);
    }

    /// A hunting party's member hunts the party (coop-balance.md 12 C: the squad ends when all are dead, or after 15 minutes):
    /// a party that walks on past the detection cutoff stays in its fight, where an ordinary foe stands down. grudge-ambush
    /// (batch-1118-0922): the archer fell behind, was stood down at 5250 and handed back calm, and the hunt never ended. A
    /// party gone to another space (an interior) leaves the hunter's fight as anyone's.
    #[test]
    fn a_hunter_follows_the_party_past_the_cutoff_and_an_ordinary_foe_stands_down() {
        for hunter in [false, true] {
            let mut f = fights();
            if hunter {
                f.hunters.insert(WOLF_A);
            }
            for p in 1..=3u16 {
                f.pose(p, TAMRIEL, [p as f32 * 100.0, 0.0, 0.0]);
            }
            let locate = |_| Some((TAMRIEL, [800.0, 0.0, 0.0]));
            let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
            run(&mut f, 0.0, 5.0, &mut out);
            assert_eq!(f.group_of(WOLF_A).len(), 3);
            for p in 1..=3u16 {
                f.pose(p, TAMRIEL, [20000.0 + p as f32 * 100.0, 20000.0, 0.0]);
            }
            run(&mut f, 5.0, 5.0 + PURSUE_FOR + 5.0, &mut out);
            if hunter {
                assert_eq!(f.group_of(WOLF_A).len(), 3, "a hunter keeps the party in its fight 28000 off");
                assert_ne!(f.target_of(WOLF_A), 0, "and keeps a target");
                for p in 1..=3u16 {
                    f.pose(p, 0x1234, [0.0, 0.0, 0.0]);
                }
                run(&mut f, 40.0, 42.0, &mut out);
                assert!(f.group_of(WOLF_A).is_empty(), "the party in another space: its fight is over");
            } else {
                assert!(f.group_of(WOLF_A).is_empty(), "an ordinary foe stands down at the cutoff");
            }
        }
    }

    #[test]
    fn the_group_is_the_players_within_the_detection_cutoff() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        f.pose(2, TAMRIEL, [5000.0, 0.0, 0.0]);
        f.pose(3, TAMRIEL, [5600.0, 0.0, 0.0]);
        f.pose(4, 0x1234, [0.0, 0.0, 0.0]); // another space
        let locate = |_| Some((TAMRIEL, [100.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 0.5, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![1, 2]);
    }

    // 01e6d426: all three games lost sight of FD000090. It stood down, then immediately
    // resumed on #1. The restore wait kept that target even though no game could see it.
    #[test]
    fn lost_fight_waits_for_a_visible_player() {
        let locate = |_| Some((TAMRIEL, [100.0, 0.0, 0.0]));
        let mut f = fights();
        f.wait_players = true;
        f.pose(1, TAMRIEL, [90.0, 0.0, 0.0]);
        f.pose(2, TAMRIEL, [300.0, 0.0, 0.0]);
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 0.5, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![1, 2]);
        for id in [1, 2] {
            f.request(id, 1, "unshown", &format!("{WOLF_A:08X}"), 0.5, &locate);
        }
        run(&mut f, 0.5, 1.0, &mut out);
        let mut out = Vec::new();
        run(&mut f, 1.0, 3.0, &mut out);
        assert!(!f.foes[&WOLF_A].fighting, "no restart when everyone reported unshown");
        assert!(!out.iter().any(|o| matches!(o, Out::All(_, "npchit", _))));
        f.request(2, 1, "shown", &format!("{WOLF_A:08X}"), 3.0, &locate);
        run(&mut f, 3.0, 4.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![2], "resume on the visible player only");
        let targets = facts(&out, "target", WOLF_A);
        assert!(targets.contains(&((PLAYER_TARGET | 2) as i32)));
        assert!(!targets.contains(&((PLAYER_TARGET | 1) as i32)), "never target the nearer invisible one");
        f.start(WOLF_A, 0, None, Some(1), 4.0, "story repeats the original target");
        let a = &f.arenas[&TAMRIEL];
        assert_eq!(a.rt.target(f.foes[&WOLF_A].entity), Some(a.players[&2]));
    }

    /// mq-run round 87, leg 4 (batch-1128-2311/d78999bc): WERoad02's skeever 000DC54E, the server's from the story's enable, hit #2
    /// 608 times while #2's game had dropped the Enable and showed nothing. A game's `unshown` takes its player out of that foe's
    /// targets (its group, so no blow), the others keep the fight; `shown` puts it back; a player who leaves is forgotten; the switch
    /// off is the old rule (the old code: #2 stays in the group and is hit).
    #[test]
    fn a_foe_never_targets_a_player_whose_game_cannot_show_it() {
        let locate = |_| Some((TAMRIEL, [100.0, 0.0, 0.0]));
        for on in [true, false] {
            let mut f = fights();
            f.unshown_on = on;
            f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
            f.pose(2, TAMRIEL, [300.0, 0.0, 0.0]);
            let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
            run(&mut f, 0.0, 0.5, &mut out);
            assert_eq!(f.group_of(WOLF_A), vec![1, 2]);
            assert!(f.request(2, 1, "unshown", &format!("{WOLF_A:08X}"), 0.5, &locate).is_empty(), "an observation: nothing sent");
            let mut out = Vec::new();
            run(&mut f, 0.5, 6.0, &mut out);
            if !on {
                assert_eq!(f.group_of(WOLF_A), vec![1, 2], "the switch off: the old rule");
                assert!(f.unshown_by(WOLF_A).is_empty());
                continue;
            }
            assert_eq!(f.unshown_by(WOLF_A), vec![2]);
            assert_eq!(f.group_of(WOLF_A), vec![1], "#2's game cannot show it: not in its fight");
            let hits_on_2 = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", h) if h.split(' ').nth(1) == Some("2"))).count();
            assert_eq!(hits_on_2, 0, "no blow lands on #2: {out:?}");
            assert!(groups(&out, WOLF_A).iter().all(|g| !g.split(',').any(|x| x == "2")), "every game is told #2 is not in it");
            f.request(2, 1, "shown", &format!("{WOLF_A:08X}"), 6.0, &locate);
            let mut out = Vec::new();
            run(&mut f, 6.0, 7.0, &mut out);
            assert_eq!(f.group_of(WOLF_A), vec![1, 2], "shown again: a target again");
            f.request(2, 1, "unshown", &format!("{WOLF_A:08X}"), 7.0, &locate);
            f.leave(2);
            assert!(f.unshown_by(WOLF_A).is_empty(), "a player who leaves is forgotten");
        }
    }

    /// (r1122) Whole leg 03 (batch-1229-0959): a foe went on hitting #2, who lay downed, with two mates standing. It turns on a mate; with
    /// nobody standing it holds its fight and hits nobody; it goes for them again once they are up. The switch off: the leg's fault.
    #[test]
    fn a_foe_leaves_a_downed_player_be() {
        let locate = |_| Some((TAMRIEL, [100.0, 0.0, 0.0]));
        let hits = |out: &[Out], id: &str| out.iter().filter(|o| matches!(o, Out::All(_, "npchit", h) if h.split(' ').nth(1) == Some(id))).count();
        for on in [true, false] {
            let mut f = fights();
            f.leaves_downed = on;
            f.pose(1, TAMRIEL, [900.0, 0.0, 0.0]);
            f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
            let mut out = f.request(2, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
            run(&mut f, 0.0, 6.0, &mut out);
            assert!(hits(&out, "2") > 0 && hits(&out, "1") == 0, "it bites #2, who stands by it");
            f.downed_players = BTreeSet::from([2]);
            let mut out = Vec::new();
            run(&mut f, 6.0, 20.0, &mut out);
            if !on {
                assert!(hits(&out, "2") > 0 && hits(&out, "1") == 0, "the switch off: #2 is hit where they lie ({}), the mate never ({})", hits(&out, "2"), hits(&out, "1"));
                println!("r1122: off: {} blows on the downed in 14 s", hits(&out, "2"));
                continue;
            }
            assert_eq!(hits(&out, "2"), 0, "no blow on the downed");
            assert!(hits(&out, "1") > 0, "it goes for the one who stands");
            assert_eq!(f.group_of(WOLF_A), vec![1, 2], "#2 is still in the fight");
            // the whole party down: it holds, still in its fight (longer than RELEASE_AFTER: it is not handed back)
            f.downed_players = BTreeSet::from([1, 2]);
            let mut out = Vec::new();
            run(&mut f, 20.0, 34.0, &mut out);
            assert_eq!(hits(&out, "1") + hits(&out, "2"), 0, "nobody stands: nobody is hit");
            assert!(f.foes[&WOLF_A].fighting && !out.iter().any(|o| matches!(o, Out::Combat { fighting: false, .. } | Out::Calm { .. })), "the fight stands");
            // #2 is raised
            f.downed_players = BTreeSet::from([1]);
            let mut out = Vec::new();
            run(&mut f, 34.0, 48.0, &mut out);
            assert!(hits(&out, "2") > 0 && hits(&out, "1") == 0, "up again: a target again");
            // the wipe's rule: both respawn at a door far off, and the fight ends as it always did
            f.downed_players = BTreeSet::from([1, 2]);
            run(&mut f, 48.0, 50.0, &mut Vec::new());
            f.downed_players.clear();
            f.pose(1, 0x1234, [0.0; 3]);
            f.pose(2, 0x1234, [0.0; 3]);
            run(&mut f, 50.0, 52.0, &mut Vec::new());
            assert!(!f.foes.get(&WOLF_A).is_some_and(|x| x.fighting), "nobody left: over");
        }
    }

    /// (round 87) a game's `own` report (its engine began a story NPC's fight on a player; stopped there) is counted, never a fight.
    #[test]
    fn an_own_fight_report_is_counted_and_starts_nothing() {
        let mut f = fights();
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [100.0, 0.0, 0.0]));
        assert!(f.request(2, 2, "own", "0003C57D p2", 0.0, &locate).is_empty());
        assert_eq!(f.stats.own_stopped, 1);
        assert!(!f.drives(0x0003_C57D), "no fight of the server's");
    }

    /// The owner game's engine turning a foe on a player starts the server's fight; a friend's target or a second report does nothing.
    #[test]
    fn an_owner_sighting_starts_it_once() {
        let mut f = fights();
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let o = f.on_owner_target(WOLF_A, (PLAYER_TARGET | 2) as i32, Some((TAMRIEL, [400.0, 0.0, 0.0])), 0.0);
        assert!(o.contains(&Out::Puppets));
        assert!(f.drives(WOLF_A));
        assert!(f.on_owner_target(WOLF_A, (PLAYER_TARGET | 2) as i32, Some((TAMRIEL, [400.0, 0.0, 0.0])), 0.1).is_empty());
        assert!(f.on_owner_target(WOLF_B, 0x0001_3486, Some((TAMRIEL, [400.0, 0.0, 0.0])), 0.1).is_empty(), "an NPC target is not a fight with the party");
        let mut off = Fights::new(false, Data::default());
        assert!(off.on_owner_target(WOLF_A, (PLAYER_TARGET | 2) as i32, Some((TAMRIEL, [400.0, 0.0, 0.0])), 0.0).is_empty(), "the gate off: nothing");
    }

    /// The world host's spawn: a server NetId, a kSpawn every game places, a puppet; nobody else may.
    #[test]
    fn a_spawn_is_the_servers_netid() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        f.pose(2, TAMRIEL, [0.0, 0.0, 0.0]);
        let none = |_| None;
        assert!(f.request(2, 1, "spawn", "000F8115", 0.0, &none).is_empty(), "not the host");
        let o = f.request(1, 1, "spawn", "000F8115", 0.0, &none);
        let Some(Out::Spawn(id, bytes)) = o.first() else { panic!("{o:?}") };
        assert_eq!(*id, 0xFE00_0001);
        assert_eq!(u16::from_le_bytes([bytes[0], bytes[1]]), 14);
        assert_eq!(u32::from_le_bytes(bytes[2..6].try_into().unwrap()), 0xFE00_0001);
        assert_eq!(u32::from_le_bytes(bytes[6..10].try_into().unwrap()), 0x000F_8115);
        assert!(f.drives(0xFE00_0001));
        // a named id in the server's range; taken already: refused
        let o = f.request(1, 1, "spawn", "000F8115 FE00D001", 0.0, &none);
        assert!(matches!(o.first(), Some(Out::Spawn(0xFE00_D001, _))));
        assert!(f.request(1, 1, "spawn", "000F8115 FE00D001", 0.0, &none).is_empty());
        // (r903, SK_FIGHT_SPAWN_HOSTLESS) no world host elected (host 0): refused as before on a real server (the hostless probe's
        // wolves, build 457); granted on a gym server; and with a host elected the gym server keeps the old rule
        assert!(f.request(2, 0, "spawn", "000F8115 FE00D0A1", 0.0, &none).is_empty(), "hostless, a real server: nobody spawns");
        f.spawn_hostless = true;
        assert!(f.request(2, 1, "spawn", "000F8115 FE00D0A1", 0.0, &none).is_empty(), "a gym server with a host: the host's alone");
        let o = f.request(2, 0, "spawn", "000F8115 FE00D0A1", 0.0, &none);
        assert!(matches!(o.first(), Some(Out::Spawn(id, _)) if *id == 0xFE00_D0A1), "hostless on a gym server: the asker's spawn: {o:?}");
    }

    /// (mq-run round 103) The story's StartCombat on the player on a placed actor (MQ206 120: Alduin 0004424B) is the server's fight: a
    /// walker at once on the nearest player in its space; a flyer (AlduinRace's Flies flag) only once the story grounded it, at its forced
    /// landing marker; an essential one kept (its fall is `downed`, never a death). Off (`take_placed` false): nothing. Old code: no path
    /// (the fight was each game's engine's, unless an owner's combat report adopted it).
    #[test]
    fn the_storys_start_combat_on_a_placed_actor_is_the_servers_fight() {
        const ALDUIN: u32 = 0x0004_424B;
        const ALDUIN_BASE: u32 = 0x0004_424A;
        const ALDUIN_RACE: u32 = 0x000E_7713;
        const BANDIT: u32 = 0x0001_2345;
        const BANDIT_BASE: u32 = 0x0001_2344;
        const MARKER: u32 = 0x0003_F50F;
        let mut races = sk_sim::races::Races::default();
        races.npcs.insert(ALDUIN_BASE, ALDUIN_RACE);
        races.races.insert(ALDUIN_RACE, sk_sim::races::RaceInfo { edid: "AlduinRace".into(), mass: 1.0, flags: crate::flyers::RACE_FLIES, skel: String::new() });
        let refs: BTreeMap<u32, (u32, [f32; 3])> = [(ALDUIN, (ALDUIN_BASE, [0.0, 5000.0, 3000.0])), (BANDIT, (BANDIT_BASE, [800.0, 0.0, 0.0]))].into();
        let data = || Data { races: std::sync::Arc::new(races.clone()), refs: refs.clone(), ..Data::default() };
        let places: BTreeMap<u32, (u32, [f32; 3])> = [(ALDUIN, (TAMRIEL, [0.0, 5000.0, 3000.0])), (BANDIT, (TAMRIEL, [800.0, 0.0, 0.0])), (MARKER, (TAMRIEL, [200.0, 300.0, 0.0]))].into();
        let locate = |r: u32| places.get(&r).copied();
        let calls = |target: u32, native: &str, arg: u32| crate::story::Call { native: native.into(), target, alias: -1, args: vec![crate::net::CmdArg::Form(arg, "actor".into())], route: crate::story::Route::Everyone, root: Default::default() };
        let (starts, lands) = story_combat_calls(&[calls(ALDUIN, "Actor.SetForcedLandingMarker", MARKER), calls(ALDUIN, "Actor.StartCombat", crate::papyrus::model::PLAYER_REF), calls(BANDIT, "Actor.StartCombat", crate::papyrus::model::PLAYER_REF), calls(0xFF00_0001, "Actor.StartCombat", crate::papyrus::model::PLAYER_REF), calls(BANDIT, "Actor.StartCombat", 0x0001_3489)]);
        assert_eq!(starts, vec![ALDUIN, BANDIT], "placed actors set on the player only (a created one is `story_foe`'s; an NPC target is no fight of the party's)");
        assert_eq!(lands, vec![(ALDUIN, MARKER)]);
        let mut f = Fights::new(true, data());
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        f.pose(2, TAMRIEL, [900.0, 0.0, 0.0]);
        f.note_landing(ALDUIN, MARKER);
        f.story_combat(ALDUIN, 0.0);
        f.story_combat(BANDIT, 0.0);
        let mut grounded = false;
        let o = f.take_story_combat(0.1, &locate, &|_| grounded);
        assert!(f.drives(BANDIT), "the walker taken at once: {o:?}");
        assert!(o.iter().any(|x| matches!(x, Out::Combat { form: BANDIT, fighting: true })));
        assert!(!f.drives(ALDUIN), "the flyer waits for the story's landing");
        f.take_story_combat(5.0, &locate, &|_| grounded);
        assert!(!f.drives(ALDUIN), "still in the air");
        grounded = true;
        let o = f.take_story_combat(6.0, &locate, &|_| grounded);
        assert!(f.drives(ALDUIN), "grounded: the server's fight {o:?}");
        let (_, at) = f.pos_of(ALDUIN).unwrap();
        assert!((at[0] - 200.0).abs() < 1.0 && (at[1] - 300.0).abs() < 1.0, "at its forced landing marker: {at:?}");
        // essential (main.rs keep_story_fighters): his health out is his fall, `downed`, never a death fact
        f.kept = [ALDUIN].into();
        let mut out = f.blow(1, ALDUIN, 1.0e7, 6.5);
        run(&mut f, 6.5, 8.0, &mut out);
        assert!(!f.is_dead(ALDUIN) && facts(&out, "death", ALDUIN).is_empty(), "down, not dead");
        assert_eq!(f.downed, vec![ALDUIN], "his fall for the story's bleedout");
        // off: nothing taken
        let mut g = Fights::new(true, data());
        g.take_placed = false;
        g.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        g.story_combat(BANDIT, 0.0);
        assert!(g.take_story_combat(0.1, &locate, &|_| true).is_empty() && !g.drives(BANDIT), "--no-story-placed-foes");
        // no player in its space yet: waits, taken when one comes
        let mut h = Fights::new(true, data());
        h.story_combat(BANDIT, 0.0);
        assert!(h.take_story_combat(0.1, &locate, &|_| true).is_empty());
        h.pose(3, TAMRIEL, [20000.0, 0.0, 0.0]);
        h.take_story_combat(0.2, &locate, &|_| true);
        assert!(h.drives(BANDIT), "any distance: StartCombat on the player sends it after them");
    }

    /// (mq-run round 172) A fight the story started (StartCombat on the player) and has not stopped is the server's while its foe lives:
    /// the party out of the cutoff stands it down, but it is never handed back calm (no game owns it to take it back), and a player back
    /// in reach starts it again. Leg 11 (round 167's re-run): Alduin's fight stood down after Dragonrend, was handed back 10 s later and
    /// the party's blows then landed on nobody's fight (no bleedout: MQ206 200/220/240 lost). The story's StopCombat still hands it back
    /// once calm, and so does --no-story-fight-hold.
    #[test]
    fn a_story_started_fight_stays_the_servers_until_the_story_stops_it() {
        const FOE: u32 = 0x0001_2345;
        const FOE_BASE: u32 = 0x0001_2344;
        let refs: BTreeMap<u32, (u32, [f32; 3])> = [(FOE, (FOE_BASE, [800.0, 0.0, 0.0]))].into();
        let data = || Data { refs: refs.clone(), ..Data::default() };
        let locate = |r: u32| (r == FOE).then_some((TAMRIEL, [800.0, 0.0, 0.0]));
        let mut out = Vec::new();
        for hold in [true, false] {
            let mut f = Fights::new(true, data());
            f.story_hold = hold;
            f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
            f.story_combat(FOE, 0.0);
            f.take_story_combat(0.1, &locate, &|_| true);
            assert!(f.fights_party(FOE), "taken");
            run(&mut f, 0.1, 2.0, &mut out);
            // the party walks 20000 away for 40 s (past PURSUE_FOR and RELEASE_AFTER)
            f.pose(1, TAMRIEL, [20800.0, 0.0, 0.0]);
            run(&mut f, 2.0, 42.0, &mut out);
            assert!(!f.fights_party(FOE), "hold {hold}: stood down out of the cutoff");
            assert_eq!(f.drives(FOE), hold, "hold {hold}: handed back only with the switch off");
            // back in reach: the fight starts again, and the party's blows are the server's
            let back = f.pos_of(FOE).map_or([700.0, 0.0, 0.0], |(_, p)| [p[0] + 300.0, p[1], p[2]]);
            f.pose(1, TAMRIEL, back);
            run(&mut f, 42.0, 43.0, &mut out);
            assert_eq!(f.fights_party(FOE), hold, "hold {hold}: back in reach, the server's fight again (at {:?})", f.pos_of(FOE));
        }
        // the story's StopCombat ends the hold: handed back once calm
        let mut f = Fights::new(true, data());
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        f.story_combat(FOE, 0.0);
        f.take_story_combat(0.1, &locate, &|_| true);
        out.extend(f.stop(FOE, 1.0, "the story's StopCombat"));
        run(&mut f, 1.0, 1.0 + RELEASE_AFTER + 1.0, &mut out);
        assert!(!f.drives(FOE), "the story stopped it: handed back calm");
    }

    /// (mq-run round 114) A flyer the story lands (a forced landing marker, or its StartCombat pending) is no other path's: its enable with
    /// a player in reach, its owner's combat report and its owner's target fact take nothing while the story has it flying (leg 11 on
    /// a1673337: MQ206 120's faction turn took Alduin and grounded him on a cliff under the summit); once grounded, `take_story_combat` takes
    /// it at its marker. A flyer the story never landed (a dragon of the world's) is taken as before, and so is this one with
    /// --no-story-landing-wait. Old code: the enable and the reports took him at once, in the air.
    #[test]
    fn a_flyer_the_story_lands_is_taken_only_at_its_landing() {
        const ALDUIN: u32 = 0x0004_424B;
        const ALDUIN_BASE: u32 = 0x0004_424A;
        const DRAGON: u32 = 0x0004_5000;
        const RACE: u32 = 0x000E_7713;
        const MARKER: u32 = 0x0003_F50F;
        let mut races = sk_sim::races::Races::default();
        races.npcs.insert(ALDUIN_BASE, RACE);
        races.races.insert(RACE, sk_sim::races::RaceInfo { edid: "AlduinRace".into(), mass: 1.0, flags: crate::flyers::RACE_FLIES, skel: String::new() });
        let refs: BTreeMap<u32, (u32, [f32; 3])> = [(ALDUIN, (ALDUIN_BASE, [0.0, 500.0, 3000.0])), (DRAGON, (ALDUIN_BASE, [0.0, -500.0, 3000.0]))].into();
        let data = || Data { races: std::sync::Arc::new(races.clone()), refs: refs.clone(), ..Data::default() };
        let places: BTreeMap<u32, (u32, [f32; 3])> = [(ALDUIN, (TAMRIEL, [0.0, 500.0, 3000.0])), (MARKER, (TAMRIEL, [200.0, 300.0, 0.0]))].into();
        let locate = |r: u32| places.get(&r).copied();
        let air = Some((TAMRIEL, [0.0f32, 500.0, 3000.0]));
        for wait in [true, false] {
            let mut f = Fights::new(true, data());
            f.landing_wait = wait;
            f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
            f.note_landing(ALDUIN, MARKER); // (MQ206 100: SetForcedLandingMarker)
            let o = f.story_enabled(ALDUIN, air, 0.0);
            assert_eq!(f.drives(ALDUIN), !wait, "the story's enable, a player in reach (wait {wait}): {o:?}");
            if !wait {
                continue;
            }
            assert!(f.on_owner_combat(ALDUIN, TAMRIEL, [0.0, 500.0, 3000.0], 1.0).is_empty() && !f.drives(ALDUIN), "an owner's combat report");
            assert!(f.on_owner_target(ALDUIN, (PLAYER_TARGET | 1) as i32, air, 1.5).is_empty() && !f.drives(ALDUIN), "an owner's target fact");
            f.story_combat(ALDUIN, 2.0); // (MQ206 120: StartCombat on the player)
            assert!(f.take_story_combat(2.1, &locate, &|_| false).is_empty() && !f.drives(ALDUIN), "still flying");
            assert!(f.on_owner_combat(ALDUIN, TAMRIEL, [0.0, 500.0, 3000.0], 3.0).is_empty() && !f.drives(ALDUIN), "pending: still the story's landing");
            f.take_story_combat(4.0, &locate, &|_| true);
            assert!(f.drives(ALDUIN), "grounded (180): taken");
            let (_, at) = f.pos_of(ALDUIN).unwrap();
            assert!((at[0] - 200.0).abs() < 1.0 && (at[1] - 300.0).abs() < 1.0, "at its landing marker: {at:?}");
            // a flyer the story never landed: as before
            let o = f.on_owner_combat(DRAGON, TAMRIEL, [0.0, -500.0, 3000.0], 5.0);
            assert!(f.drives(DRAGON), "a world dragon's combat report takes it: {o:?}");
        }
    }

    /// (mq-run round 166) MQ104 60: Mirmulnir enabled with a forced landing marker and no StartCombat engages the party on his own detection:
    /// out of reach nothing, a player within a dragon's detection distance of him -> the server's fight, at his landing marker, its
    /// Out::Combat (his alias's OnCombatStateChanged: MQ104 65). Fails with SK_STORY_FLYER_ENGAGE=0 (the old code: never taken headless).
    #[test]
    fn a_story_flyer_with_a_landing_marker_engages_the_party_in_its_detection() {
        const MIR: u32 = 0x0005_A6CA;
        const MIR_BASE: u32 = 0x0001_CA05;
        const RACE: u32 = 0x0001_2E82;
        const MARKER: u32 = 0x0005_A6D1;
        let mut races = sk_sim::races::Races::default();
        races.npcs.insert(MIR_BASE, RACE);
        races.races.insert(RACE, sk_sim::races::RaceInfo { edid: "DragonRace".into(), mass: 1.0, flags: crate::flyers::RACE_FLIES, skel: String::new() });
        let refs: BTreeMap<u32, (u32, [f32; 3])> = [(MIR, (MIR_BASE, [0.0, 2000.0, 1800.0]))].into();
        let mut f = Fights::new(true, Data { races: std::sync::Arc::new(races), refs, flat: true, ..Data::default() });
        let places: BTreeMap<u32, (u32, [f32; 3])> = [(MIR, (TAMRIEL, [0.0, 2000.0, 1800.0])), (MARKER, (TAMRIEL, [400.0, 300.0, 0.0]))].into();
        let locate = |r: u32| places.get(&r).copied();
        f.note_landing(MIR, MARKER);
        assert!(f.story_enabled(MIR, Some((TAMRIEL, [0.0, 2000.0, 1800.0])), 0.0).is_empty(), "the enable: the story lands it");
        f.pose(1, TAMRIEL, [0.0, 90_000.0, 0.0]);
        assert!(f.engage_landing_flyers(1.0, &locate, &|_| true).is_empty() && !f.drives(MIR), "no player in its detection");
        f.pose(1, TAMRIEL, [400.0, -14_000.0, 0.0]); // (14 300 from its marker, 16 000 from it: within a dragon's 15 750 of the marker)
        assert!(f.engage_landing_flyers(2.0, &locate, &|_| false).is_empty() && !f.drives(MIR), "disabled");
        let o = f.engage_landing_flyers(3.0, &locate, &|_| true);
        assert!(f.drives(MIR), "a player in its detection: the server's fight");
        assert!(o.iter().any(|x| matches!(x, Out::Combat { form: MIR, fighting: true })), "its combat (OnCombatStateChanged): {o:?}");
        let (_, at) = f.pos_of(MIR).unwrap();
        if crate::airfight::on() {
            assert!((at[0] - 0.0).abs() < 1.0 && (at[1] - 2000.0).abs() < 1.0 && at[2] > 1700.0, "(r934) in the air, where his flight has him: {at:?}");
            assert_eq!(f.dragon_flights(), vec![(MIR, 2, None)], "and cruising round his target");
        } else {
            assert!((at[0] - 400.0).abs() < 1.0 && (at[1] - 300.0).abs() < 1.0, "down at its landing marker: {at:?}");
        }
    }

    /// (r1124, SK_FLYER_MET_IN_FLIGHT) MQ104 60 with the party at his landing marker, 24,000 from him (whole leg 04 on 5da5209e): his fight
    /// starts where his flight meets them, in a cell their games have loaded; with no flight of the server's the stand-in takes him after
    /// the grace. Fails with the switch off: the fight starts at once, at his placement.
    #[test]
    fn r1124_a_dragon_the_server_flies_in_meets_the_party_in_flight_not_at_his_placement() {
        const MIR: u32 = 0x0005_A6CA;
        const MIR_BASE: u32 = 0x0001_CA05;
        const RACE: u32 = 0x0001_2E82;
        const MARKER: u32 = 0x0005_A6D1;
        const FROM: [f32; 3] = [7795.6, -37461.7, 5697.3];
        const LAND: [f32; 3] = [5691.8, -14658.6, -5189.6];
        for flies in [true, false] {
            let mut races = sk_sim::races::Races::default();
            races.npcs.insert(MIR_BASE, RACE);
            races.races.insert(RACE, sk_sim::races::RaceInfo { edid: "DragonRace".into(), mass: 1.0, flags: crate::flyers::RACE_FLIES, skel: String::new() });
            let refs: BTreeMap<u32, (u32, [f32; 3])> = [(MIR, (MIR_BASE, FROM))].into();
            let mut f = Fights::new(true, Data { races: std::sync::Arc::new(races), refs, flat: true, ..Data::default() });
            f.note_landing(MIR, MARKER);
            f.story_enabled(MIR, Some((TAMRIEL, FROM)), 0.0);
            let party = [636.0, -14057.0, -5146.0]; // (#1 at 12:08:00)
            f.pose(1, TAMRIEL, party);
            let mut t = 1.0;
            while t < 20.0 && !f.drives(MIR) {
                let k = if flies { ((t as f32 - 1.5).max(0.0) * crate::flyers::FLY_SPEED / 25_300.0).min(1.0) } else { 0.0 };
                let at = [0, 1, 2].map(|i| FROM[i] + (LAND[i] - FROM[i]) * k);
                f.set_server_flown([MIR], (flies && t >= 1.5).then_some(MIR));
                f.engage_landing_flyers(t, &|r| match r { MIR => Some((TAMRIEL, at)), MARKER => Some((TAMRIEL, LAND)), _ => None }, &|_| true);
                t += 0.1;
            }
            assert!(f.drives(MIR), "flown {flies}: his fight comes");
            let (_, at) = f.pos_of(MIR).unwrap();
            if flies {
                assert!(in_grid(party, at), "met where #1's game shows him, not at his placement: {at:?}");
            } else {
                assert!(at[1] == FROM[1] && t > 1.0 + FLIGHT_GRACE, "no flight of the server's: the stand-in, after the grace: {at:?} at {t}");
            }
        }
    }

    /// (r1124, SK_FLYER_WAITS_SHOWN) Whole leg 04 on 8e25e859, the games' words as logged (17:16): his fight starts at 11.9, #3, #1 and #2 say
    /// `unshown` at 15.0, 15.4 and 15.7; their copies may move again at 16.6 and are up 0.4 s later. On: one fight, nobody struck before a game
    /// shows him, then the first that does is his target. Off: over at 15.7. No game ever shows him: over after the wait. A party that leaves: at once.
    #[test]
    fn r1124_a_dragons_fight_no_game_shows_yet_waits_for_them() {
        const MIR: u32 = 0x0005_A6CA;
        const MIR_BASE: u32 = 0x0001_CA05;
        const RACE: u32 = 0x0001_2E82;
        const MARKER: u32 = 0x0005_A6D1;
        let at = [3253.0, -24314.0, 600.0];
        let locate = |r: u32| match r { MIR => Some((TAMRIEL, at)), MARKER => Some((TAMRIEL, [5691.8, -14658.6, -5189.6])), _ => None };
        for (on, shows, leaves) in [(true, true, false), (false, true, false), (true, false, false), (true, false, true)] {
            let mut races = sk_sim::races::Races::default();
            races.npcs.insert(MIR_BASE, RACE);
            races.races.insert(RACE, sk_sim::races::RaceInfo { edid: "DragonRace".into(), mass: 1.0, flags: crate::flyers::RACE_FLIES, skel: String::new() });
            let refs: BTreeMap<u32, (u32, [f32; 3])> = [(MIR, (MIR_BASE, at))].into();
            let mut f = Fights::new(true, Data { races: std::sync::Arc::new(races), refs, flat: true, ..Data::default() });
            f.waits_shown = on;
            f.note_landing(MIR, MARKER);
            f.story_enabled(MIR, Some((TAMRIEL, at)), 11.0);
            for (id, p) in [(1, [578.0, -14056.0, -5136.0]), (2, [538.0, -13971.0, -5155.0]), (3, [600.0, -14100.0, -5136.0])] {
                f.pose(id, TAMRIEL, p);
            }
            f.set_server_flown([MIR], Some(MIR));
            f.engage_landing_flyers(11.9, &locate, &|_| true);
            assert!(f.drives(MIR), "his fight starts at 11.9");
            let mut out = Vec::new();
            let mut t = 11.9;
            for (when, who) in [(15.0, 3), (15.4, 1), (15.7, 2)] {
                run(&mut f, t, when, &mut out);
                t = when;
                f.request(who, 1, "unshown", &format!("{MIR:08X}"), t, &locate);
            }
            if leaves {
                for id in 1..=3 {
                    f.pose(id, 0x0003_71DD, [0.0; 3]); // (a load door)
                }
            }
            out.clear();
            run(&mut f, t, 17.0, &mut out);
            assert_eq!(!f.foes[&MIR].fighting, !on || leaves, "on {on} leaves {leaves}: over within 1.3 s of the last word");
            if !on || leaves {
                continue;
            }
            assert!(!out.iter().any(|x| matches!(x, Out::One(_, _, n, _) if n.contains("hit"))), "no blow on an empty screen: {out:?}");
            if shows {
                f.request(3, 1, "shown", &format!("{MIR:08X}"), 17.0, &locate);
            }
            out.clear();
            run(&mut f, 17.0, 27.0, &mut out);
            assert_eq!(!f.foes[&MIR].fighting, !shows, "shown by #3: the same fight goes on; by nobody: over after the wait");
            if shows {
                assert!(f.foes[&MIR].fighting && f.group_of(MIR) == vec![3], "#3, the one who sees him");
                assert!(facts(&out, "target", MIR).contains(&((PLAYER_TARGET | 3) as i32)), "... is his target");
            }
        }
    }

    /// (r1068, SK_FIGHT_MET_AT_START) Mirmulnir starts his fight on the player nearest his landing marker, who goes through a load door
    /// before the fight's first AI tick; another player stands at the marker, 22,700 from him. On: that fight ends (nobody left) and he
    /// engages the one still there. Off: he stands armed with no target for good. A fight no player has joined yet waits either way (r489).
    #[test]
    fn r1068_a_fight_whose_player_left_before_its_first_tick_takes_the_one_still_there() {
        const MIR: u32 = 0x0005_A6CA;
        const MIR_BASE: u32 = 0x0001_CA05;
        const RACE: u32 = 0x0001_2E82;
        const MARKER: u32 = 0x0005_A6D1;
        const AT: [f32; 3] = [0.0, 23_000.0, 1800.0];
        let places: BTreeMap<u32, (u32, [f32; 3])> = [(MIR, (TAMRIEL, AT)), (MARKER, (TAMRIEL, [400.0, 300.0, 0.0]))].into();
        let locate = |r: u32| places.get(&r).copied();
        for on in [true, false] {
            let mut races = sk_sim::races::Races::default();
            races.npcs.insert(MIR_BASE, RACE);
            races.races.insert(RACE, sk_sim::races::RaceInfo { edid: "DragonRace".into(), mass: 1.0, flags: crate::flyers::RACE_FLIES, skel: String::new() });
            let refs: BTreeMap<u32, (u32, [f32; 3])> = [(MIR, (MIR_BASE, AT))].into();
            let mut f = Fights::new(true, Data { races: std::sync::Arc::new(races), refs, flat: true, ..Data::default() });
            (f.wait_players, f.met_at_start) = (true, on);
            f.note_landing(MIR, MARKER);
            f.story_enabled(MIR, Some((TAMRIEL, AT)), 0.0);
            f.pose(1, TAMRIEL, [400.0, -9_000.0, 0.0]);
            f.pose(2, TAMRIEL, [400.0, -8_000.0, 0.0]);
            f.engage_landing_flyers(1.0, &locate, &|_| true);
            assert!(f.drives(MIR) && f.foes[&MIR].pursue.contains_key(&2), "on #2, the nearest his marker");
            f.pose(2, 0x0003_71DD, [0.0, 0.0, 0.0]); // through the load door, before any tick
            f.pose(1, TAMRIEL, [400.0, 300.0, 0.0]);
            let (mut out, mut t) = (Vec::new(), 1.0);
            while t < 40.0 {
                run(&mut f, t, t + 1.0, &mut out);
                t += 1.0;
                f.engage_landing_flyers(t, &locate, &|_| true);
            }
            let on_1 = facts(&out, "target", MIR).contains(&((PLAYER_TARGET | 1) as i32));
            assert_eq!(on_1, on, "SK_FIGHT_MET_AT_START {on}: he goes for #1, still at the marker");
            if !on {
                assert!(f.foes[&MIR].fighting && f.group_of(MIR).is_empty(), "off: armed, with nobody, for good");
            }
        }
        // r489's own case, the rule on: started on a player the server has no place for yet (a restore, no game joined): it waits
        let mut f = fights();
        (f.wait_players, f.met_at_start) = (true, true);
        f.start(WOLF_A, 0x23ABE, Some((TAMRIEL, [100.0, 0.0, 0.0])), Some(1), 0.0, "a restore's StartCombat");
        let mut out = Vec::new();
        run(&mut f, 0.0, 5.0, &mut out);
        assert!(f.foes[&WOLF_A].fighting, "nobody has joined: it stands armed");
        f.pose(1, TAMRIEL, [90.0, 0.0, 0.0]);
        run(&mut f, 5.0, 6.0, &mut out);
        assert_eq!(f.group_of(WOLF_A), vec![1], "the first player in reach is its group");
    }

    /// (r742, SK_HELD_DRAGON_STANDS) A dragon the story actors hold on the ground (`set_held_ground`) is no landing of the story's: the
    /// landing stand-in passes it by and `story_lands` is false (its turn takes it where it stands: tests/mq106_sahloknir.rs, on the real
    /// catalogue). Not held (flown), or with the story's StartCombat pending: as before. (r760: the off case, round 166's landing for a
    /// held dragon, went with SK_HELD_DRAGON_STANDS's off path.)
    #[test]
    fn held_dragon_stands_no_landing_for_a_dragon_the_story_holds_on_the_ground() {
        const DRAGON: u32 = 0x0003_2D9F;
        const BASE: u32 = 0x0003_2D9B;
        const RACE: u32 = 0x0001_2E82;
        const MARKER: u32 = 0x0003_2DA4;
        let mut races = sk_sim::races::Races::default();
        races.npcs.insert(BASE, RACE);
        races.races.insert(RACE, sk_sim::races::RaceInfo { edid: "DragonRace".into(), mass: 1.0, flags: crate::flyers::RACE_FLIES, skel: String::new() });
        let refs: BTreeMap<u32, (u32, [f32; 3])> = [(DRAGON, (BASE, [2000.0, 0.0, 0.0]))].into();
        let places: BTreeMap<u32, (u32, [f32; 3])> = [(DRAGON, (TAMRIEL, [2000.0, 0.0, 0.0])), (MARKER, (TAMRIEL, [0.0, 2900.0, 0.0]))].into();
        let locate = |r: u32| places.get(&r).copied();
        let fresh = |held: &[u32]| {
            let mut f = Fights::new(true, Data { races: std::sync::Arc::new(races.clone()), refs: refs.clone(), flat: true, ..Data::default() });
            f.note_landing(DRAGON, MARKER);
            f.set_held_ground(held.iter().copied());
            f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
            f
        };
        // held on the ground: no landing, never the stand-in
        let mut f = fresh(&[DRAGON]);
        assert!(f.stands_held(DRAGON) && !f.story_lands(DRAGON), "on: a dragon the story holds on the ground is no landing");
        assert!(f.engage_landing_flyers(1.0, &locate, &|_| true).is_empty() && !f.drives(DRAGON), "on: the landing stand-in passes it by");
        assert!(f.held_foe_flyer(DRAGON, &Live::default()), "a flyer the players' foe (no catalogue: taken as one): main.rs keeps it held when raised");
        // not held (a flyer the server flies, or a game's): as before
        let mut f = fresh(&[]);
        assert!(f.story_lands(DRAGON), "on, not held: the story's landing");
        f.engage_landing_flyers(1.0, &locate, &|_| true);
        assert!(f.drives(DRAGON), "on, not held: the stand-in as before");
        // held, the story's StartCombat pending: round 114's landing (take_story_combat's once grounded)
        let mut f = fresh(&[DRAGON]);
        f.story_combat(DRAGON, 0.0);
        assert!(!f.stands_held(DRAGON) && f.story_lands(DRAGON), "a StartCombat pending stays the story's landing");
    }

    /// (r742, SK_HELD_DRAGON_STANDS, main.rs `story_outcome_run`) `landing_to_all`: the story's SetForcedLandingMarker goes to every game,
    /// not its actor's owner game alone; nothing else is re-routed, and story.rs `owner_adoptions` counts none for it.
    #[test]
    fn landing_to_all_tells_every_game_the_landing_and_nothing_else_changes() {
        use crate::story::{owner_adoptions, Call, Route};
        let call = |native: &str, target: u32, route: Route| Call { native: native.into(), target, alias: -1, args: vec![crate::net::CmdArg::Form(0x0003_2DA4, "objectreference".into())], route, root: Default::default() };
        let mut calls = vec![
            call("Actor.SetForcedLandingMarker", 0x0003_2D9F, Route::Owner(0x0003_2D9F)),
            call("Actor.EvaluatePackage", 0x0003_2DA0, Route::Owner(0x0003_2DA0)),
            call("ObjectReference.Enable", 0x0003_2D9F, Route::Everyone),
            call("Scene.Start", 0x0003_2DA3, Route::Host),
        ];
        let before = owner_adoptions(&calls, |_| false, |_| 2, 2);
        assert_eq!(before.len(), 2, "the landing and the package: each its owner's alone: {before:?}");
        assert_eq!(landing_to_all(&mut calls), 1);
        assert!(matches!(calls[0].route, Route::Everyone), "the landing to every game");
        assert!(matches!(calls[1].route, Route::Owner(0x0003_2DA0)) && matches!(calls[2].route, Route::Everyone) && matches!(calls[3].route, Route::Host), "the rest as they were");
        assert_eq!(owner_adoptions(&calls, |_| false, |_| 2, 2), vec![("Actor.EvaluatePackage:00032DA0".to_string(), 2)], "no owner adoption for the landing");
        assert_eq!(landing_to_all(&mut calls), 0, "once: already every game's");
    }

    /// A fight the story starts on a quest's created actor (mq-run round 37, MQ101's trophy room prisoners): the server makes it under its
    /// own NetId where the story has it, every game is told (kSpawn), and its fight starts at once on the nearest player in that space.
    /// Old code: no such path (the story's StartCombat on a runtime reference was dropped; each game fought its own copy).
    #[test]
    fn a_story_fight_on_a_created_actor_is_the_servers_spawn() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [5000.0, 0.0, 0.0]);
        f.pose(2, TAMRIEL, [300.0, 0.0, 0.0]);
        f.pose(3, 0x0001_3D9E, [0.0, 0.0, 0.0]); // another space, nearer by coordinates
        let (id, o) = f.story_spawn(0x000F_8115, TAMRIEL, [0.0, 0.0, 0.0], 0.0, "test");
        assert_eq!(id & 0xFFFF_0000, SERVER_NETID);
        assert!(matches!(o.first(), Some(Out::Spawn(i, _)) if *i == id), "{o:?}");
        assert!(o.iter().any(|x| matches!(x, Out::Combat { form, fighting: true } if *form == id)), "its fight starts: {o:?}");
        assert!(f.drives(id));
        // (round 38) it takes over where a game's copy stood: moved in its own space, never into another
        assert!(f.place(id, TAMRIEL, [60.0, 40.0, 0.0]));
        let (sp, p) = f.place_of(id).expect("its place");
        assert!(sp == TAMRIEL && (p[0] - 60.0).abs() < 1.0 && (p[1] - 40.0).abs() < 1.0, "{p:?}");
        assert!(!f.place(id, 0x0001_3D9E, [0.0, 0.0, 0.0]), "not into another space");
        let (id2, _) = f.story_spawn(0x000F_8115, TAMRIEL, [0.0, 0.0, 0.0], 0.0, "test");
        assert_ne!(id, id2, "a second actor, a second NetId");
        assert_eq!(f.story_spawn(0x000F_8115, 0, [0.0, 0.0, 0.0], 0.0, "test").0, 0, "no space known: not made");
    }

    /// A dragon's death by the server: its soul to every player there once each (nobody twice, nobody away).
    #[test]
    fn a_dragons_soul_goes_once_to_each_player_there() {
        let mut races = sk_sim::races::Races::default();
        races.npcs.insert(0xF8115, 0x12E82);
        races.races.insert(0x12E82, sk_sim::races::RaceInfo { edid: "DragonRace".into(), mass: 1.0, flags: 0, skel: String::new() });
        let mut f = Fights::new(true, Data { races: std::sync::Arc::new(races), ..Data::default() });
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        f.pose(2, TAMRIEL, [100.0, 0.0, 0.0]);
        f.pose(3, TAMRIEL, [300.0, 0.0, 0.0]);
        f.pose(4, TAMRIEL, [50000.0, 0.0, 0.0]);
        let none = |_| None;
        f.request(1, 1, "spawn", "000F8115 FE00D001", 0.0, &none);
        let k = f.request(2, 1, "kill", "FE00D001 p0", 1.0, &none);
        let souls: Vec<u16> = k.iter().filter_map(|o| if let Out::Soul { player, .. } = o { Some(*player) } else { None }).collect();
        assert_eq!(souls, vec![1, 2, 3]);
        assert!(k.iter().any(|o| matches!(o, Out::Killed { victim: 0xFE00_D001, killer: 2, .. })));
        assert!(f.request(3, 1, "kill", "FE00D001 p0", 1.5, &none).is_empty(), "no second death, no second soul");
    }

    /// A join is told the fights are on and every group.
    #[test]
    fn a_joiner_is_told_the_groups() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let locate = |_| Some((TAMRIEL, [300.0, 0.0, 0.0]));
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 0.0, &locate);
        run(&mut f, 0.0, 1.0, &mut out);
        let j = f.on_join(3);
        assert_eq!(j[0], Out::One(3, NS, "on", String::new()));
        assert!(j.contains(&Out::One(3, NS, "group", format!("{WOLF_A:08X} 1"))));
    }

    /// A save loaded mid-fight: the owner's batch has the wolf in combat with a player near: the server's fight starts, once; a calm one or
    /// one with nobody near does not.
    #[test]
    fn an_owner_batch_in_combat_starts_it() {
        let mut f = fights();
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let b = encode_batch(1, TAMRIEL, &[(WOLF_A, [300.0, 0.0, 0.0], 0.0, F_COMBAT | F_DRAWN, 0), (WOLF_B, [9000.0, 0.0, 0.0], 0.0, F_COMBAT, 0), (0x13486, [0.0; 3], 0.0, 0, 0)]);
        let fl = batch_flags(&b);
        assert_eq!(fl.len(), 3);
        assert!(in_combat(fl[0].1) && in_combat(fl[1].1) && !in_combat(fl[2].1));
        assert!(f.on_owner_combat(WOLF_A, TAMRIEL, [300.0, 0.0, 0.0], 0.0).contains(&Out::Puppets));
        assert!(f.on_owner_combat(WOLF_A, TAMRIEL, [300.0, 0.0, 0.0], 0.1).is_empty());
        assert!(f.on_owner_combat(WOLF_B, TAMRIEL, [9000.0, 0.0, 0.0], 0.1).is_empty(), "nobody within the cutoff");
        let mut out = Vec::new();
        run(&mut f, 0.0, 1.0, &mut out);
        assert_eq!(f.target_of(WOLF_A), (PLAYER_TARGET | 1) as i32, "the selector picked the one player");
        assert!(batch_flags(&[1, 2, 3]).is_empty());
    }

    /// mq-run round 77, fight-pelagia-giant FAIL (9b8f8a15, batch-1128-1431): C00GiantAttack's giant 000C97D2 was the server's from the
    /// story's enable and fought #1 1800 away, while the Companions fought it in their owner's engine, blows visual only: 180 s, alive in
    /// every game. The server takes the whole fight: an NPC no foe of the players (the phantom's ally faction stands in for the
    /// Companions') in its owner's combat beside the server's foe is taken on the party's side, set on the foe, and its blows in the
    /// server's sim kill it (the death fact, nobody's kill); it never strikes a player and never dies (a fall); with the foe dead it stands
    /// down and is handed back. An NPC in combat with no foe of the server's near is not taken; --no-fight-allies takes none. Old code: the
    /// ally stayed its owner's (`on_owner_combat` returned on a non-foe) and the giant lived.
    #[test]
    fn the_server_takes_both_sides_of_a_quests_fight_and_the_allies_blows_kill_its_foe() {
        const GIANT: u32 = 0x000C_97D2;
        const GIANT_BASE: u32 = 0x000C_97D1;
        let giant_at = [902.4, 5100.0, 0.0];
        // the giant: a foe that holds its ground (confidence 4, Aggression 2, no faction a friend of the player's); the ally: the phantom
        // in his ally faction, as the Companions are the players' friends; the open world (no collision: heights kept)
        let both = |allies: bool| {
            let mut refs = BTreeMap::new();
            refs.insert(WYND, (WYND_BASE, [902.4, 5200.0, 0.0]));
            refs.insert(GIANT, (GIANT_BASE, giant_at));
            let cat = format!("{PHANTOM_DATA}AI 000C97D1 agg=2 conf=4 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000\nNF 000C97D1 crime=00000000 factions=\n");
            let data = Data { assault: Some(std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(&cat))), refs, ..Data::default() };
            let mut f = Fights::new(true, data);
            f.allies_on = allies;
            f.pose(1, BARROW, [902.4, 6900.0, 0.0]);
            f
        };
        let mut f = both(true);
        // nothing of the server's yet: a non-foe in combat is its owner's
        assert!(f.on_owner_combat(WYND, BARROW, [902.4, 5200.0, 0.0], 0.5).is_empty(), "no foe of the server's beside it");
        assert!(f.hostile_now(GIANT) && !f.hostile_now(WYND));
        let mut out = f.start(GIANT, 0, Some((BARROW, giant_at)), Some(1), 1.0, "the story enabled it, a player in reach");
        assert!(f.drives(GIANT));
        out.extend(f.on_owner_combat(WYND, BARROW, [902.4, 5200.0, 0.0], 1.1));
        assert!(f.drives(WYND), "the ally is the server's (a puppet in every game)");
        assert!(out.contains(&Out::Puppets));
        assert!(out.contains(&Out::Combat { form: WYND, fighting: true }), "the story hears its combat");
        // (its owner's engine keeps it in combat while the giant lives there: each owner batch says so; an ally that fell and was handed
        // back is taken in again, as an essential Companion gets up from its bleedout and fights on)
        let mut t = 1.1;
        let mut taken = 1;
        while t < 600.0 && !f.fallen.contains(&GIANT) {
            if !f.drives(WYND) {
                let o = f.on_owner_combat(WYND, BARROW, [902.4, 5200.0, 0.0], t);
                taken += o.contains(&Out::Puppets) as u32;
                out.extend(o);
            }
            run(&mut f, t, t + 1.0, &mut out);
            t += 1.0;
        }
        println!("the giant died at {t:.0} s; the ally taken in {taken} times");
        run(&mut f, t, t + 30.0, &mut out);
        assert!(f.fallen.contains(&GIANT), "the ally's blows in the server's sim killed it");
        assert_eq!(facts(&out, "death", GIANT), vec![1], "one death fact, to every game");
        assert_eq!(f.killer_of(GIANT), 0, "nobody's kill: no player struck it");
        assert!(facts(&out, "target", WYND).contains(&(GIANT as i32)), "every game is told whom the ally fights");
        assert!(facts(&out, "death", WYND).is_empty(), "the ally never dies");
        let ally_hits = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", p) if p.starts_with(&format!("{WYND:08X} ")))).count();
        assert_eq!(ally_hits, 0, "the ally never strikes a player");
        assert!(out.iter().any(|o| matches!(o, Out::All("shieldkin.fight", "hp", p) if p.starts_with(&format!("{GIANT:08X} ")))), "its health told as it falls");
        assert!(out.contains(&Out::Combat { form: WYND, fighting: false }), "with its foe dead the ally stands down");
        assert!(!f.drives(WYND), "and is handed back to its owner");
        // the off-switch
        let mut g = both(false);
        g.start(GIANT, 0, Some((BARROW, giant_at)), Some(1), 1.0, "test");
        assert!(g.on_owner_combat(WYND, BARROW, [902.4, 5200.0, 0.0], 1.1).is_empty());
        assert!(!g.drives(WYND));
    }

    /// mq-run round 295, puppet-no-local-harm (batch-1202-1432/2bfe5bbf): C00GiantAttack's giant 000C97D2 fought Farkas, Aela and Ria in
    /// the games' engines outside Whiterun, the host's engine killed it (`story: death of Giant (000C97D2), story-critical: true, killer
    /// Ria`) and its death report was ledgered: no fight of the server's was near, so `take_ally` took nothing. The data as the plugin
    /// has it (assault.txt): the giant base 000C97D1 Aggression 1 in 000C97DE, the Companions Aggression 1 in CrimeFactionWhiterun
    /// 00048362, the two factions enemies both ways. Now the server takes the fight, both sides; the giant dies once, by the server.
    /// (r855) A wolf's Guard confronts a rabbit (sk-sim runner_hunt.rs): the server's fight, both sides, by the engine's on-sight rule (the
    /// hunter attacks enemies (Aggression 1); PredatorFaction 0002E893 and PreyFaction 0002E894 are enemies); the rabbit dies once, by the
    /// server, and never a player is struck. A packmate is no prey (friends), and nothing is taken with no player loading the place.
    #[test]
    fn r855_a_hunt_is_the_servers_fight() {
        const WOLF: u32 = 0x0004_D5A1;
        const MATE: u32 = 0x0004_E052;
        const RABBIT: u32 = 0x000E_1F85;
        const WR: u32 = 0x3C;
        let cat = "AI 00023ABE agg=1 conf=4 energy=50 moral=3 mood=0 assist=2 radius=0 warn=0 warnattack=2000 attack=1500 tplt=00000000 tflags=0000
NF 00023ABE crime=00000000 factions=00000013:0,0002E893:0
AI 0006DC9D agg=0 conf=0 energy=60 moral=3 mood=0 assist=0 radius=1 warn=2048 warnattack=2048 attack=2048 tplt=00000000 tflags=0000
NF 0006DC9D crime=00000000 factions=0002E894:0
AI 00000007 agg=0 conf=0 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 00000007 crime=00000000 factions=00000DB1:0
FR 0002E893 0002E894 0 1
FR 0002E894 0002E893 0 1
FR 0002E893 0002E893 0 3
";
        let (wolf_at, mate_at, rabbit_at) = ([1000.0, 1000.0, 0.0], [1060.0, 1000.0, 0.0], [1600.0, 1000.0, 0.0]);
        let mk = |player_at: [f32; 3]| {
            let mut refs = BTreeMap::new();
            refs.insert(WOLF, (0x0002_3ABE, wolf_at));
            refs.insert(MATE, (0x0002_3ABE, mate_at));
            refs.insert(RABBIT, (0x0006_DC9D, rabbit_at));
            let data = Data { assault: Some(std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(cat))), crime: crime_factions(cat), refs, ..Data::default() };
            let mut f = Fights::new(true, data);
            f.pose(1, WR, player_at);
            f
        };
        // (the wolf's own record has the aggro radius: with a player in its detection cutoff it turns on the player, round 295's rule, and
        // the rabbit stands down; this hunter attacks enemies only (Aggression 1), so the hunt is the whole fight)
        let mut f = mk([12200.0, 1000.0, 0.0]); // (in the loaded grid, out of the wolf's reach: it is not the party's fight)
        assert!(f.take_hunt((WOLF, wolf_at), (MATE, mate_at), WR, 1.0).is_empty(), "a packmate is a friend: no fight");
        let mut out = f.take_hunt((WOLF, wolf_at), (RABBIT, rabbit_at), WR, 1.0);
        assert!(f.drives(WOLF) && f.drives(RABBIT), "both sides the server's");
        assert!(f.take_hunt((WOLF, wolf_at), (RABBIT, rabbit_at), WR, 1.5).is_empty(), "taken once");
        // its death is the server's, once, and real (a prey is no kept ally: an ally of the party falls, never dies)
        out.extend(f.kill(RABBIT, 0, 5.0, "the hunt"));
        assert_eq!(facts(&out, "death", RABBIT), vec![1], "one death, the server's, to every game");
        assert!(facts(&out, "death", WOLF).is_empty());
        // (OPEN, r855: run in this test's arena the pair is stopped at once as "no player loads" with the player 2 cells away, so the
        // bites are not shown here; the gym scene is the proof)
        // nobody loads the place: not taken
        let mut g = mk([90000.0, 90000.0, 0.0]);
        assert!(g.take_hunt((WOLF, wolf_at), (RABBIT, rabbit_at), WR, 1.0).is_empty());
    }

    #[test]
    fn a_fight_between_npcs_near_a_player_is_the_servers_both_sides() {
        const GIANT: u32 = 0x000C_97D2;
        const FARKAS: u32 = 0x0001_A693;
        const RIA: u32 = 0x0001_A6D8;
        const WR: u32 = 0x3C;
        let cat = "AI 000C97D1 agg=1 conf=4 energy=50 moral=0 mood=0 assist=1 radius=1 warn=0 warnattack=2300 attack=575 tplt=00000000 tflags=0000
NF 000C97D1 crime=00000000 factions=000C97DE:0
AI 0001A692 agg=1 conf=3 energy=50 moral=3 mood=6 assist=1 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 0001A692 crime=00048362 factions=00048362:0
AI 0001A6D7 agg=1 conf=3 energy=50 moral=3 mood=3 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 0001A6D7 crime=00048362 factions=00048362:0
AI 00000007 agg=0 conf=0 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 00000007 crime=00000000 factions=00000DB1:0
FR 000C97DE 00048362 0 1
FR 00048362 000C97DE 0 1
";
        let giant_at = [21207.9, -16411.7, 0.0];
        let farkas_at = [21500.0, -16000.0, 0.0];
        let ria_at = [20900.0, -16700.0, 0.0];
        let mk = |on: bool, player_at: [f32; 3]| {
            let mut refs = BTreeMap::new();
            refs.insert(GIANT, (0x000C_97D1, giant_at));
            refs.insert(FARKAS, (0x0001_A692, farkas_at));
            refs.insert(RIA, (0x0001_A6D7, ria_at));
            let data = Data { assault: Some(std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(cat))), crime: crime_factions(cat), refs, ..Data::default() };
            let mut f = Fights::new(true, data);
            f.npc_fights_on = on;
            f.pose(1, WR, player_at);
            f.pose(2, WR, player_at);
            f
        };
        // the engine's rule: each attacks the other on sight (enemy factions, Aggression 1); neither attacks the player on sight
        let g = mk(true, [17745.0, -10354.0, 0.0]);
        assert_eq!(g.data.npc_attacks_on_sight(0x000C_97D1, &Live::default(), 0x0001_A692, &Live::default()), Some(true));
        assert_eq!(g.data.npc_attacks_on_sight(0x0001_A692, &Live::default(), 0x000C_97D1, &Live::default()), Some(true));
        assert!(g.hostile_now(GIANT) && !g.hostile_now(FARKAS), "the giant's record has the aggro radius (attack 575): a foe of a player in reach");
        // the start: the owners' batches have them in combat, a player at the gate 7000 away (in the loaded grid)
        let mut f = mk(true, [17745.0, -10354.0, 0.0]);
        let mut out = f.on_owner_combat(GIANT, WR, giant_at, 1.0);
        assert!(out.is_empty() && !f.drives(GIANT), "alone: nothing to pair yet");
        out.extend(f.on_owner_combat(FARKAS, WR, farkas_at, 1.1));
        assert!(f.drives(GIANT) && f.drives(FARKAS), "both sides the server's (puppets in every game: a game's death report is denied, `server_sim`)");
        assert!(f.fights_party(GIANT) && !f.fights_party(FARKAS));
        out.extend(f.on_owner_combat(RIA, WR, ria_at, 1.2));
        assert!(f.drives(RIA), "the third joins on the law's side beside the server's giant");
        let mut t = 1.2;
        while t < 600.0 && !f.fallen.contains(&GIANT) {
            for (who, at) in [(FARKAS, farkas_at), (RIA, ria_at)] {
                if !f.drives(who) {
                    out.extend(f.on_owner_combat(who, WR, at, t));
                }
            }
            run(&mut f, t, t + 1.0, &mut out);
            t += 1.0;
        }
        run(&mut f, t, t + 30.0, &mut out);
        assert!(f.fallen.contains(&GIANT), "the Companions' blows in the server's sim killed it");
        assert_eq!(facts(&out, "death", GIANT), vec![1], "one death, the server's, to every game");
        assert!(facts(&out, "death", FARKAS).is_empty() && facts(&out, "death", RIA).is_empty(), "the law's side falls, never dies");
        let on_players = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", p) if p.starts_with(&format!("{GIANT:08X} ")))).count();
        assert_eq!(on_players, 0, "the giant never struck a player: it fights the Companions");
        // a player joins on the Companions' side: the giant turns on the striker (and only on the striker)
        let mut f = mk(true, [17745.0, -10354.0, 0.0]); // (an arrow from the gate: out of its reach, so struck, not seen)
        f.on_owner_combat(GIANT, WR, giant_at, 1.0);
        f.on_owner_combat(FARKAS, WR, farkas_at, 1.1);
        f.blow(2, GIANT, 5.0, 1.5);
        assert_eq!(f.crime_targets(GIANT), vec![2], "struck by #2: #2 is in its fight");
        // a player walks into its reach: it attacks players on sight, so it is the party's fight too
        let mut f = mk(true, [17745.0, -10354.0, 0.0]);
        f.on_owner_combat(GIANT, WR, giant_at, 1.0);
        f.on_owner_combat(FARKAS, WR, farkas_at, 1.1);
        assert_eq!(f.crime_targets(GIANT), vec![NO_PLAYER]);
        f.pose(1, WR, [21000.0, -16100.0, 0.0]);
        let mut out = Vec::new();
        run(&mut f, 1.1, 3.0, &mut out);
        assert!(f.crime_targets(GIANT).is_empty(), "no longer a fight without players");
        // nobody loads the place: the fight ends, both go back to their packages
        let mut f = mk(true, [17745.0, -10354.0, 0.0]);
        f.on_owner_combat(GIANT, WR, giant_at, 1.0);
        f.on_owner_combat(FARKAS, WR, farkas_at, 1.1);
        f.pose(1, WR, [60000.0, 60000.0, 0.0]);
        f.pose(2, WR, [60000.0, 60000.0, 0.0]);
        let mut out = Vec::new();
        run(&mut f, 1.1, 30.0, &mut out);
        assert!(out.contains(&Out::Combat { form: GIANT, fighting: false }) && out.contains(&Out::Combat { form: FARKAS, fighting: false }));
        assert!(!f.drives(GIANT) && !f.drives(FARKAS), "handed back RELEASE_AFTER later");
        assert!(facts(&out, "death", GIANT).is_empty());
        // ... and restarts when a player loads it again and the owners still have them fighting
        f.pose(1, WR, [17745.0, -10354.0, 0.0]);
        f.on_owner_combat(GIANT, WR, giant_at, 31.0);
        f.on_owner_combat(FARKAS, WR, farkas_at, 31.1);
        assert!(f.drives(GIANT) && f.drives(FARKAS), "taken again");
        // no player in the loaded grid: never taken
        let mut f = mk(true, [60000.0, 60000.0, 0.0]);
        f.on_owner_combat(GIANT, WR, giant_at, 1.0);
        assert!(f.on_owner_combat(FARKAS, WR, farkas_at, 1.1).is_empty() && !f.drives(GIANT));
        // two of the law's side (a brawl): OPEN, not taken
        let mut f = mk(true, [17745.0, -10354.0, 0.0]);
        f.on_owner_target(FARKAS, RIA as i32, None, 0.9);
        f.on_owner_combat(FARKAS, WR, farkas_at, 1.0);
        assert!(f.on_owner_combat(RIA, WR, ria_at, 1.1).is_empty() && !f.drives(FARKAS) && !f.drives(RIA));
        // the off-switch: the old behaviour (nothing taken)
        let mut f = mk(false, [17745.0, -10354.0, 0.0]);
        f.on_owner_combat(GIANT, WR, giant_at, 1.0);
        assert!(f.on_owner_combat(FARKAS, WR, farkas_at, 1.1).is_empty() && !f.drives(GIANT) && !f.drives(FARKAS));
    }

    /// mq-run round 297, batch-1203-1314 leg 14 (3f9f8263), Skuldafn's North Tower 000A0877: the Restless Draugr 000AB240 (base
    /// 0001E7AC, leveled to 00038921) the server's foe; the draugr 000AB244 (base 000567C8: Aggression 0 by its own AI data, its
    /// factions from the leveled list 00055936, rolled 0005593D: CreatureFaction, DraugrFaction 0002430D) in its owner's combat beside
    /// it. The catalogue's own lines (assault.txt). Old rule: no foe of the players by its record -> `take_ally`, the party's ally; struck
    /// down, kept at a quarter, never dead (`fights: 000AB244 kept (its health ran out): a story NPC falls, never dies`), and the story's
    /// turn left it an ally: the host and Bjorn fought it 335 s to the stall. Now (`ally_side`): DraugrFaction is its own Friend (FR
    /// 0002430D 0002430D 3), so it is the Restless Draugr's side, a foe of the players, and it dies; a story turn ends an ally's side.
    #[test]
    fn a_friend_of_the_foe_beside_it_is_no_ally_of_the_party() {
        const TOWER: u32 = 0x000A_0877;
        const RESTLESS: u32 = 0x000A_B240;
        const DRAUGR: u32 = 0x000A_B244;
        const DATA: &str = "FA 00000013 flags=01000000 crva=0101000000000000000000000000000000000000
FA 0002430D flags=01800000 crva=0101000000000000000000000000000000000000
FR 0002430D 0002430D 0 3
AI 00000007 agg=0 conf=0 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 00000007 crime=00000000 factions=0009E0C9:0,000F2073:0,00000DB1:0,0008F3E8:0
AI 0001E7AC agg=0 conf=2 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=000BF7BB tflags=0fbf
AI 00038921 agg=2 conf=4 energy=50 moral=0 mood=0 assist=1 radius=0 warn=0 warnattack=0 attack=0 tplt=00038A25 tflags=0eff
NF 00038921 crime=00000000 factions=00000013:0,0002430D:0
AI 0005593D agg=2 conf=4 energy=50 moral=0 mood=0 assist=1 radius=0 warn=0 warnattack=0 attack=0 tplt=0003B547 tflags=0eff
NF 0005593D crime=00000000 factions=00000013:0,0002430D:0
AI 000567C8 agg=0 conf=2 energy=50 moral=3 mood=0 assist=0 radius=0 warn=0 warnattack=0 attack=0 tplt=00055936 tflags=0dcf
AI 00038A25 agg=2 conf=4 energy=50 moral=0 mood=0 assist=1 radius=0 warn=0 warnattack=0 attack=0 tplt=0003B548 tflags=0ee4
NF 00038A25 crime=00000000 factions=00000013:0,0002430D:0
AI 0003B547 agg=2 conf=4 energy=50 moral=0 mood=0 assist=1 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 0003B547 crime=00000000 factions=00000013:0,0002430D:0
AI 0003B548 agg=2 conf=4 energy=50 moral=0 mood=0 assist=1 radius=0 warn=0 warnattack=0 attack=0 tplt=00000000 tflags=0000
NF 0003B548 crime=00000000 factions=00000013:0,0002430D:0
";
        let at_restless = [168.0, 6904.0, 770.0];
        let at_draugr = [-502.0, 6500.0, 770.0];
        let tower = |side: bool| {
            let mut refs = BTreeMap::new();
            refs.insert(RESTLESS, (0x0001_E7AC, at_restless));
            refs.insert(DRAUGR, (0x0005_67C8, at_draugr));
            let data = Data { assault: Some(std::sync::Arc::new(sk_sim::ai::assault::Catalog::parse(DATA))), refs, flat: true, ..Data::default() };
            let mut f = Fights::new(true, data);
            f.ally_side = side;
            f.picked.insert(RESTLESS, 0x0003_8921);
            f.picked.insert(DRAUGR, 0x0005_593D);
            f.pose(1, TOWER, [-300.0, 6600.0, 770.0]);
            f.pose(3, TOWER, [-150.0, 6800.0, 771.0]);
            f
        };
        for side in [true, false] {
            let mut f = tower(side);
            assert!(f.hostile_now(RESTLESS) && !f.hostile_now(DRAUGR), "the record: the Restless Draugr a foe, the tower draugr Aggression 0");
            let mut out = f.start(RESTLESS, 0, Some((TOWER, at_restless)), None, 1.0, "its owner's engine has it fighting");
            out.extend(f.on_owner_combat(DRAUGR, TOWER, at_draugr, 1.1));
            assert!(f.drives(DRAUGR), "the server's fight either way");
            let ally = f.foes.get(&DRAUGR).is_some_and(|x| x.ally);
            out.extend(f.kill(DRAUGR, 1, 2.0, "its health ran out"));
            let dead = facts(&out, "death", DRAUGR);
            println!("ally_side {side}: ally {ally}, death facts {dead:?}");
            if side {
                assert!(!ally, "a friend of the Restless Draugr is its side, not the party's");
                assert_eq!(dead.len(), 1, "struck down, it dies: one death fact");
            } else {
                assert!(ally, "the old rule: the party's ally");
                assert!(dead.is_empty(), "the old rule: kept, never dead (the stall)");
            }
        }
        // a story turn ends an ally's side (an ally taken by the old rule, then the switch on): it dies when struck down
        let mut f = tower(false);
        f.start(RESTLESS, 0, Some((TOWER, at_restless)), None, 1.0, "test");
        f.on_owner_combat(DRAUGR, TOWER, at_draugr, 1.1);
        assert!(f.foes.get(&DRAUGR).is_some_and(|x| x.ally));
        f.ally_side = true;
        let mut live = BTreeMap::new();
        live.insert(DRAUGR, Live { aggression: Some(2), ..Live::default() });
        f.story_live(live, BTreeMap::new());
        assert!(f.hostile_now(DRAUGR), "SetAV Aggression 2: a foe now");
        let locate = |form: u32| -> Option<(u32, [f32; 3])> { (form == DRAUGR).then_some((TOWER, at_draugr)) };
        let mut out = f.story_turned(2.0, &locate);
        assert!(f.foes.get(&DRAUGR).is_some_and(|x| !x.ally && x.fighting), "the story's turn: a foe fighting the players");
        out.extend(f.kill(DRAUGR, 3, 3.0, "its health ran out"));
        assert_eq!(facts(&out, "death", DRAUGR).len(), 1);
    }

    /// The players' walk in grudge-ambush (batch-1118-1902, a3a5c7dc): (secs from the hunt's placing, x, y) per player, every 10 s,
    /// from the runner's trace; z from the road's height there (the arena puts a player where its pose says).
    const GRUDGE_WALK: [[(f32, f32, f32); 12]; 3] = [
        [(0.0, -717.0, -12351.0), (10.0, -1084.0, -12256.0), (20.0, -978.0, -12357.0), (31.0, -916.0, -12226.0), (41.0, -1901.0, -12394.0), (51.0, -2582.0, -12296.0), (61.0, -4768.0, -12122.0), (72.0, -6270.0, -12416.0), (82.0, -6286.0, -12239.0), (92.0, -6728.0, -12004.0), (102.0, -6796.0, -12032.0), (160.0, -6900.0, -12000.0)],
        [(0.0, -1224.0, -12247.0), (10.0, -2122.0, -12392.0), (20.0, -2004.0, -12492.0), (31.0, -1921.0, -12355.0), (41.0, -2327.0, -12427.0), (51.0, -3072.0, -12485.0), (61.0, -4413.0, -12245.0), (72.0, -5925.0, -12227.0), (82.0, -7097.0, -13157.0), (92.0, -8554.0, -12213.0), (102.0, -8956.0, -12676.0), (160.0, -8795.0, -12412.0)],
        [(0.0, -1058.0, -12301.0), (10.0, -1643.0, -12297.0), (20.0, -1936.0, -12425.0), (31.0, -1991.0, -12274.0), (41.0, -2107.0, -12279.0), (51.0, -2702.0, -12430.0), (61.0, -4282.0, -12308.0), (72.0, -5272.0, -11814.0), (82.0, -6662.0, -12989.0), (92.0, -9144.0, -12662.0), (102.0, -9158.0, -12478.0), (160.0, -9033.0, -12432.0)],
    ];

    fn walk_at(w: &[(f32, f32, f32)], t: f32) -> (f32, f32) {
        let k = w.iter().rposition(|p| p.0 <= t).unwrap_or(0);
        let (a, b) = (w[k], w[(k + 1).min(w.len() - 1)]);
        let f = if b.0 > a.0 { ((t - a.0) / (b.0 - a.0)).clamp(0.0, 1.0) } else { 0.0 };
        (a.1 + (b.1 - a.1) * f, a.2 + (b.2 - a.2) * f)
    }

    /// On a machine with the game's data: grudge-ambush's hunting party (batch-1118-1902) as the server took it: the survivor
    /// (00039D01), the archer (00037C06, the counter) and the brute (0003DE72) at the spots the host placed them, the three players
    /// walking the road as they did. In the gym the archer closed on the party once (t 42-50) and then stood at (-1864, -13805)
    /// while the party walked 7000 on west, and the hunt never ended. Reproduced here with no navmesh (--no-fight-nav): from that
    /// spot the archer strafes into the rock beside it and is wedged there for good (its Strafe's point never reached: intent on,
    /// velocity 0, 8 hits in 150 s). A hunter hunts the party (coop-balance.md 12 C): from its placed spot and from the gym's
    /// wedge spot, on the arena's navmesh, it follows. `cargo test --lib fights::tests::real_data_grudge -- --ignored --nocapture`
    /// (SK_FIGHT_DEBUG=1 for its track).
    #[test]
    #[ignore]
    fn real_data_grudge_archer_follows_the_party() {
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()).expect("world.txt");
        const SURV: u32 = 0xFE03_0000;
        const ARCHER: u32 = 0xFE03_0001;
        const BRUTE: u32 = 0xFE03_0002;
        let place = |f: &mut Fights, t: f32| {
            for (k, w) in GRUDGE_WALK.iter().enumerate() {
                let (x, y) = walk_at(w, t);
                f.pose(k as u16 + 1, TAMRIEL, [x, y, -5470.0]);
            }
        };
        let mut failed = Vec::new();
        for (archer_at, nav) in [([-2650.0f32, -13960.0, -5630.0], true), ([-1864.0, -13805.0, -5573.0], true), ([-1864.0, -13805.0, -5573.0], false)] {
            let mut f = Fights::new(true, Data::installed(Some(&world)));
            assert!(f.data.nav.is_some(), "all.sknav");
            f.nav_on = nav;
            place(&mut f, 0.0);
            let locate = |form: u32| match form {
                SURV => Some((TAMRIEL, [-2752.0, -13864.0, -5624.0])),
                ARCHER => Some((TAMRIEL, archer_at)),
                BRUTE => Some((TAMRIEL, [-2886.0, -13904.0, -5623.0])),
                _ => None,
            };
            for h in [SURV, ARCHER, BRUTE] {
                f.hunters.insert(h);
            }
            let mut out = f.request(3, 1, "start", &format!("{ARCHER:08X} 00037C06 p0"), 0.0, &locate);
            out.extend(f.request(3, 1, "start", &format!("{SURV:08X} 00039D01 p0"), 0.0, &locate));
            out.extend(f.request(3, 1, "start", &format!("{BRUTE:08X} 0003DE72 p0"), 0.0, &locate));
            let mut t = 0.0f64;
            let mut k = 0u32;
            while t < 150.0 {
                t += 0.05;
                k += 1;
                place(&mut f, t as f32);
                out.extend(f.advance(t));
                if k % 100 == 0 && std::env::var("SK_FIGHT_DEBUG").is_ok() {
                    let ar = &f.arenas[&TAMRIEL];
                    let e = &ar.state.entities[&f.foes[&ARCHER].entity];
                    println!("t {t:5.1}: archer {:?} vel {:?} intent {:?} tgt {:08X} | survivor {:?}", e.pos, e.vel, e.intent, f.target_of(ARCHER), f.pos_of(SURV).map(|p| p.1));
                }
            }
            let a = f.pos_of(ARCHER).unwrap().1;
            let shots = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", p) if p.starts_with("FE030001"))).count();
            let host = walk_at(&GRUDGE_WALK[0], 150.0);
            let d = ((a[0] - host.0) * (a[0] - host.0) + (a[1] - host.1) * (a[1] - host.1)).sqrt();
            println!("archer from {archer_at:?}, navmesh {nav}: at 150 s {a:?}, {d:.0} from the host; its hits {shots}");
            if nav && d >= 2500.0 {
                failed.push(format!("from {archer_at:?}: {d:.0} from the host at the end ({a:?})"));
            }
        }
        assert!(failed.is_empty(), "the archer did not follow the party west: {failed:?}");
    }

    /// On a machine with the game's data (the game PC): the scene's two wolves at their placed spots by Helgen's cave with three players,
    /// the bank's collision, the wolves' records. They close in over the terrain (on the ground, not floating or sunk), bite, and die to
    /// the players' blows. `cargo test --lib fights::tests::real_data -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_data_wolves_by_the_cave() {
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()).expect("world.txt");
        let t0 = std::time::Instant::now();
        let mut f = Fights::new(true, Data::installed(Some(&world)));
        println!("data in {:.1} s: {} refs, bank {}, loadout {}", t0.elapsed().as_secs_f64(), f.data.refs.len(), f.data.bank.is_some(), f.data.loadout.is_some());
        assert!(f.data.is_dragon(0x000F_8115), "EncDragon01FireNoScript is a dragon (its soul is the server's)");
        assert!(!f.data.is_dragon(0x0002_3ABE), "a wolf is not");
        assert!(f.data.hostile_to_players(0x0002_3ABE), "a wolf is a foe of the party (no crime faction, not a friend)");
        assert!(!f.data.hostile_to_players(0x0001_3479), "Orgnar is not (a townsperson: his crime faction)");
        for (p, x) in [(1u16, 10400.0f32), (2, 10500.0), (3, 10300.0)] {
            f.pose(p, TAMRIEL, [x, -54800.0, 862.0]);
        }
        let none = |_| None;
        let t1 = std::time::Instant::now();
        let mut out = f.request(1, 1, "start", &format!("{WOLF_A:08X} 0 p0"), 1.0, &none);
        out.extend(f.request(1, 1, "start", &format!("{WOLF_B:08X} 0 p0"), 1.0, &none));
        println!("arena built in {:.2} s; wolf A at {:?} hp {:?}, B at {:?} hp {:?}", t1.elapsed().as_secs_f64(), f.pos_of(WOLF_A), f.health_of(WOLF_A), f.pos_of(WOLF_B), f.health_of(WOLF_B));
        let t2 = std::time::Instant::now();
        for s in 1..21 {
            run(&mut f, s as f64, s as f64 + 1.0, &mut out);
            if std::env::var("SK_FIGHT_DEBUG").is_ok() {
                let a = &f.arenas[&TAMRIEL];
                let e = &a.state.entities[&f.foes[&WOLF_A].entity];
                println!("t {s}: A {:?} yaw {:.2} vel {:?} intent {:?} mode {} flee {} tgt {:?}", e.pos, e.yaw, e.vel, e.intent, e.ai.mode, a.rt.fleeing(e.id), a.rt.target(e.id));
            }
        }
        println!("20 s of fight in {:.2} s", t2.elapsed().as_secs_f64());
        for w in [WOLF_A, WOLF_B] {
            println!("{w:08X}: at {:?}, target {:08X}, group {:?}, hp {:?}", f.pos_of(w), f.target_of(w), f.group_of(w), f.health_of(w));
        }
        let bites = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", _))).count();
        println!("bites {bites}");
        assert!(f.group_of(WOLF_A).len() == 3 && bites > 0);
        let a = f.pos_of(WOLF_A).unwrap().1;
        assert!(dist2(a, [10400.0, -54800.0, 0.0]) < 500.0 * 500.0, "it came to the party");
        assert!((a[2] - 862.0).abs() < 300.0, "on the ground near the party's height: {a:?}");
        let hp = f.health_of(WOLF_A).unwrap();
        let o = f.blow(2, WOLF_A, hp + 1.0, 21.0);
        assert!(o.iter().any(|x| matches!(x, Out::Killed { killer: 2, .. })));
    }

    /// fight-pelagia-giant with the catalogue: C00GiantAttack's giant 000C97D2 at Pelagia Farm (where the three games had it at the scene's
    /// start, batch-1128-1431) and the Companions 0001A693, 0001A697, 0001A6D8 beside it in their owner's combat; the party held 1800 off.
    /// The giant is a foe, the Companions are not; taken in on the party's side, their record loadouts kill it in the server's sim, none
    /// of them dies, and it is nobody's kill. Prints the time and the blows.
    #[test]
    #[ignore]
    fn real_data_the_companions_kill_the_pelagia_giant_on_the_server() {
        const GIANT: u32 = 0x000C_97D2;
        const COMPANIONS: [(u32, [f32; 3]); 3] = [(0x0001_A693, [22440.0, -15200.0, -4610.0]), (0x0001_A697, [22050.0, -15150.0, -4610.0]), (0x0001_A6D8, [22300.0, -14750.0, -4610.0])];
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()).expect("world.txt");
        let mut f = Fights::new(true, Data::installed(Some(&world)));
        assert!(f.hostile_now(GIANT), "the giant is a foe of the party");
        for (c, _) in COMPANIONS {
            assert!(!f.hostile_now(c), "{c:08X} is no foe of the party");
        }
        for (p, x) in [(1u16, 23000.0f32), (2, 23100.0), (3, 22900.0)] {
            f.pose(p, TAMRIEL, [x, -13300.0, -4600.0]);
        }
        let mut out = f.start(GIANT, 0, Some((TAMRIEL, [22240.0, -14996.0, -4617.0])), Some(1), 1.0, "the story enabled it, a player in reach");
        let mut t = 1.0;
        while t < 600.0 && !f.fallen.contains(&GIANT) {
            for (c, at) in COMPANIONS {
                if !f.drives(c) {
                    out.extend(f.on_owner_combat(c, TAMRIEL, at, t));
                }
            }
            run(&mut f, t, t + 1.0, &mut out);
            t += 1.0;
        }
        let blows = out.iter().filter(|o| matches!(o, Out::All("shieldkin.fight", "hp", p) if p.starts_with("000C97D2 "))).count();
        let on_players = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", p) if p.starts_with("000C97D2 "))).count();
        println!("the giant died at {t:.0} s: {blows} blows on it in the sim, {on_players} of its own on the players");
        assert!(f.fallen.contains(&GIANT), "the Companions killed it on the server");
        for (c, _) in COMPANIONS {
            assert!(facts(&out, "death", c).is_empty(), "{c:08X} never dies");
        }
        assert_eq!(f.killer_of(GIANT), 0);
    }

    /// The record's Aggression in a placed actor's hostility (b5125fda leg 0: the carriage driver 000654E1, Unaggressive and Neutral to
    /// the player, was adopted as a foe from its owner's fight with the dragon and struck Bjorn 333 times). With the catalogue
    /// (~/.cache/sk-allq/catalog, the PC's agent catalog): the driver is no foe; a wolf (the aggro radius) still is. Prints the placed
    /// actors whose base the rule turned from foe to not (the old rule: not a friend counts, whatever the Aggression).
    #[test]
    fn an_unaggressive_neutral_is_no_foe_by_its_record() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        let Some(cat) = d.assault.clone() else {
            println!("no assault.txt: skipped");
            return;
        };
        assert!(!d.hostile_to_players(0x0006_54E5), "the carriage driver (Aggression 0, Neutral): no foe");
        assert!(d.hostile_to_players(0x0002_3ABE), "a wolf (Aggression 0 with the aggro radius) is");
        let s = sk_sim::ai::assault::Settings::from_catalog(&cat);
        let old_rule = |base: u32| -> bool {
            if d.crime.get(&base).is_some_and(|&c| c != 0) || cat.ai_data(base).is_none() {
                return d.hostile_to_players(base);
            }
            let mut r = sk_sim::ai::assault::relationship_reaction(cat.relationship_value(base, PLAYER_NPC, &s), &s);
            for fa in cat.factions(base) {
                for fb in cat.factions(PLAYER_NPC) {
                    if let Some(x) = cat.reactions.get(&(fa, fb)) {
                        r = sk_sim::ai::assault::merge_reaction(r, *x);
                    }
                }
            }
            !r.is_friendly()
        };
        let mut flipped: BTreeMap<u32, u32> = BTreeMap::new();
        let mut foes = 0;
        for (base, _) in d.refs.values() {
            if old_rule(*base) {
                foes += 1;
                if !d.hostile_to_players(*base) {
                    *flipped.entry(*base).or_default() += 1;
                }
            }
        }
        let n: u32 = flipped.values().sum();
        println!("{foes} placed actors were foes by the old rule; {n} of them ({} bases) are not now", flipped.len());
        for (b, c) in flipped.iter().take(60) {
            println!("  {b:08X} x{c}: aggression {:?} factions {:08X?}", cat.ai_data_resolved(*b).map(|a| a.aggression), cat.factions(*b));
        }
    }

    /// Continuity (combat-continuity-ends, batch-1109-1751): every wolf bites the host, and Bjorn and Freya, beside it, stay in the fight
    /// the whole time: every group every game is told names all three from the start until the wolves die, never a flicker; then "-".
    #[test]
    fn players_the_foes_do_not_bite_stay_in_the_fight_until_it_ends() {
        let mut f = fights();
        for (p, x) in [(1u16, 10400.0f32), (2, 10450.0), (3, 10350.0)] {
            f.pose(p, TAMRIEL, [x, -54800.0, 900.0]);
        }
        let locate = |form: u32| Some((TAMRIEL, [10800.0 + (form & 0xF) as f32 * 10.0, -55000.0, 900.0]));
        let mut out = Vec::new();
        for w in [WOLF_A, WOLF_B] {
            out.extend(f.request(1, 1, "start", &format!("{w:08X} 00023ABE p0"), 1.0, &locate));
        }
        run(&mut f, 1.0, 41.0, &mut out);
        let victims: BTreeSet<String> = out.iter().filter_map(|o| if let Out::All(_, "npchit", p) = o { p.split_whitespace().nth(1).map(str::to_string) } else { None }).collect();
        assert!(!victims.is_empty(), "the wolves bit in 40 s");
        for w in [WOLF_A, WOLF_B] {
            assert_eq!(groups(&out, w), vec!["1,2,3".to_string()], "{w:08X}: told once, all three, no flicker in 40 s");
            assert_eq!(f.group_of(w), vec![1, 2, 3]);
        }
        for w in [WOLF_A, WOLF_B] {
            out.extend(f.kill(w, 1, 41.0, "test"));
        }
        run(&mut f, 41.0, 43.0, &mut out);
        for w in [WOLF_A, WOLF_B] {
            assert_eq!(groups(&out, w).last().map(String::as_str), Some("-"), "{w:08X}: dead, its fight is over for everyone");
        }
    }

    /// The gym's fixture `foe`: a foe stuck far below the party (or never taken in) is put beside a player by the server and fights there;
    /// every game is told it is the server's and who is in its fight. An unknown player's place places nothing.
    #[test]
    fn the_fixture_places_a_foe_beside_a_player_and_starts_its_fight() {
        let mut f = fights();
        assert!(f.place_near(WOLF_A, 1, [200.0, 0.0, 0.0], 0.5).is_empty(), "no pose yet: nothing");
        assert!(!f.drives(WOLF_A));
        for (p, x) in [(1u16, 13640.0f32), (2, 13790.0), (3, 13490.0)] {
            f.pose(p, TAMRIEL, [x, -53674.0, 950.0]);
        }
        // the save's wolf, taken in where the owner had it: 1100 below and 3000 off
        let mut out = f.on_owner_combat(WOLF_B, TAMRIEL, [11768.0, -53449.0, -150.0], 1.0);
        assert!(f.drives(WOLF_B));
        out.extend(f.place_near(WOLF_B, 1, [-200.0, 150.0, 0.0], 1.0));
        out.extend(f.place_near(WOLF_A, 1, [250.0, 0.0, 0.0], 1.0));
        assert!(out.contains(&Out::Puppets) && f.drives(WOLF_A));
        run(&mut f, 1.0, 2.0, &mut out);
        for (w, at) in [(WOLF_A, [13890.0, -53674.0]), (WOLF_B, [13440.0, -53524.0])] {
            let p = f.pos_of(w).unwrap().1;
            assert!(dist2(p, [at[0], at[1], 0.0]) < 300.0 * 300.0, "{w:08X} beside the host: {p:?}");
            assert_eq!(f.group_of(w), vec![1, 2, 3], "{w:08X}: the whole party is in its fight");
            assert_eq!(groups(&out, w).last().map(String::as_str), Some("1,2,3"));
        }
        // and a dead foe stays where it fell
        f.kill(WOLF_A, 1, 2.0, "test");
        let before = f.pos_of(WOLF_A).unwrap().1;
        assert!(f.place_near(WOLF_A, 2, [0.0, 0.0, 0.0], 2.1).is_empty());
        assert_eq!(f.pos_of(WOLF_A).unwrap().1, before);
    }

    /// (the bank; 11-09 gym round 2) the checkpoint's fight: the save's three wolves taken in as the host's batch had them at load, the
    /// party 5000 units off by the cave's slope; printed: where each foe is every 5 s (sunk or stuck is the bug).
    #[test]
    #[ignore]
    fn real_data_checkpoint_wolves() {
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()).expect("world.txt");
        let mut f = Fights::new(true, Data::installed(Some(&world)));
        for (p, x, y) in [(1u16, 17060.0f32, -51030.0f32), (2, 17434.0, -50640.0), (3, 17743.0, -50652.0)] {
            f.pose(p, TAMRIEL, [x, y, 800.0]);
        }
        let wolves = [(0x9B0DDu32, [12989.0f32, -54336.0, 839.0]), (0x9B0DC, [12211.0, -53360.0, 612.0]), (0x9B0DB, [11768.0, -53449.0, 381.0])];
        let mut out = Vec::new();
        for (w, p) in wolves {
            // (the first by its owner's batch; the others, out of the cutoff, as the scene's fight: a start on the host)
            out.extend(f.on_owner_combat(w, TAMRIEL, p, 1.0));
            out.extend(f.start(w, 0x23ABE, Some((TAMRIEL, p)), Some(1), 1.0, "the test"));
        }
        for s in 1..91 {
            run(&mut f, s as f64, s as f64 + 1.0, &mut out);
            if s % 5 == 0 {
                let v: Vec<String> = wolves.iter().map(|(w, _)| format!("{w:08X} {:?} t {:08X}", f.pos_of(*w).map(|p| p.1.map(|c| c as i32)), f.target_of(*w))).collect();
                println!("t {s}: {}", v.join("; "));
            }
        }
        let bites = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", _))).count();
        println!("bites {bites}");
        for (w, _) in wolves {
            let p = f.pos_of(w).unwrap().1;
            // (in every game's sight, on the ground: 0009B0DC and 0009B0DB stop below the party's ledge, 1100 off, a pathing gap of their own)
            assert!((p[2] - 800.0).abs() < 1000.0 && dist2(p, [17400.0, -50800.0, p[2]]) < 2000.0 * 2000.0, "{w:08X} came to the party on the ground: {p:?}");
        }
    }

    /// (a scene-setup helper, the game PC or a machine with the bank) the ground's height and slope around a point: `SK_GROUND=x,y`.
    #[test]
    #[ignore]
    fn ground_around() {
        let Ok(at) = std::env::var("SK_GROUND") else { return };
        let v: Vec<f32> = at.split(',').filter_map(|x| x.parse().ok()).collect();
        let bank = Bank::open(&sk_sim::cellbank::find_bank().expect("bank"), 64).unwrap();
        let c = CellKey::at(TAMRIEL, [v[0], v[1], 0.0]);
        let cells: Vec<_> = (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| CellKey::exterior(TAMRIEL, c.x + dx, c.y + dy))).filter_map(|k| bank.get(&k)).collect();
        let mut w = CellWorld::from_cells(&cells).unwrap();
        let mut h = |x: f32, y: f32| w.ray_hit(Vec3::new(x, y, 8000.0), Vec3::new(x, y, -8000.0)).map(|f| 8000.0 - 16000.0 * f);
        for dy in (-4..=4).rev() {
            let row: Vec<String> = (-4..=4).map(|dx| {
                let (x, y) = (v[0] + dx as f32 * 100.0, v[1] + dy as f32 * 100.0);
                match (h(x, y), h(x + 50.0, y), h(x, y + 50.0)) {
                    (Some(z), Some(zx), Some(zy)) => format!("{z:6.0}/{:3.0}", ((zx - z).hypot(zy - z) / 50.0).atan().to_degrees()),
                    _ => "   none   ".into(),
                }
            }).collect();
            println!("y {:7.0}: {}", v[1] + dy as f32 * 100.0, row.join(" "));
        }
    }

    #[test]
    fn interior_fight_starts_on_the_walkers_floor() {
        // batch-1215-0031 and batch-1215-0120: the high cast put three sleeping
        // draugr on the vault. The last alcove extends beyond the first two.
        use crate::proofinputs::or_not_checked;
        let Some(dir) = or_not_checked(sk_sim::cellbank::find_bank(), "SK_BANK missing") else { return };
        let Some(nav) = or_not_checked(sk_sim::nav::sknav::find("all.sknav"), "SK_NAV_CACHE missing all.sknav") else { return };
        let cell = 0x371DE;
        let bank = Bank::open(&dir, 8).unwrap();
        let Some(_) = or_not_checked(bank.has(&CellKey::interior(cell)).then_some(()), "SK_BANK missing Barrow") else { return };
        let nav = sk_sim::nav::store::Store::open(&nav, 4).unwrap();
        let data = Data { bank: Some(std::sync::Arc::new(bank)), nav: Some(std::sync::Arc::new(nav)), ..Data::default() };
        let mut f = Fights::new(true, data);
        f.nav_on = true;
        f.entry_floor = true;
        let mut bad = vec![];
        for (id, base, p, max_shift) in [
            (0x380B5, 0x5593B, [8842., -4226., -2047.], 72.),
            (0x380BB, 0x55942, [7418., -7438., -2304.], 72.),
            (0x380B8, 0xA6850, [6907., -7432., -2304.], 100.),
            (0x39655, 0, [8171., -4832., -2049.], 0.),
        ] {
            f.adopt(id, base, cell, p, 0., 1., &mut vec![]);
            let (_, q) = f.pos_of(id).unwrap();
            eprintln!("entry {id:08X}: {p:?} -> {q:?}");
            if (p[2] - q[2]).abs() > 12. || (p[0] - q[0]).hypot(p[1] - q[1]) > max_shift { bad.push(id); }
            if id == 0x39655 { assert_eq!(&p[..2], &q[..2]); }
        }
        assert!(bad.is_empty(), "above the party: {bad:X?}");
        // Exercise the three-player combat runtime too. A correct first pose alone
        // would not rule out the character controller climbing back onto the roof.
        for i in 1..=3 {
            f.pose(i, cell, [8780. + 60. * (i as f32 - 2.), -4460., -2047.]);
        }
        let mut out = f.start(0x380B5, 0x5593B, None, Some(2), 1., "the story turned it on the players");
        assert!(out.contains(&Out::Combat { form: 0x380B5, fighting: true }));
        for tick in 0..10 {
            let now = 1. + tick as f64 * 0.1;
            run(&mut f, now, now + 0.1, &mut out);
            let (_, pos) = f.pos_of(0x380B5).unwrap();
            assert!((pos[2] + 2047.).abs() < 65., "left the passage at {now}: {pos:?}");
        }
        for i in 1..=3 {
            f.pose(i, cell, [6910. + 60. * (i as f32 - 2.), -7177., -2303.]);
        }
        let mut out = f.start(0x380B8, 0xA6850, None, Some(3), 2., "the story turned it on the players");
        assert!(out.contains(&Out::Combat { form: 0x380B8, fighting: true }));
        for tick in 0..10 {
            let now = 2. + tick as f64 * 0.1;
            run(&mut f, now, now + 0.1, &mut out);
            let (_, pos) = f.pos_of(0x380B8).unwrap();
            assert!((pos[2] + 2304.).abs() < 65., "left the lower passage at {now}: {pos:?}");
        }
        f.entry_floor = false;
        f.adopt(0xF100, 0, cell, [7418., -7438., -2304.], 0., 2., &mut vec![]);
        assert!((f.pos_of(0xF100).unwrap().1[2] + 2105.).abs() < 4., "off reproduces the roof");
        let a = f.arenas.get_mut(&cell).unwrap();
        let nav = a.nav.as_ref().unwrap();
        let p = [7418., -7438., -2304.];
        for dz in [-1600., -198., 0., 84., 128.] {
            assert!(interior_entry_floor(a.world.as_mut(), nav, cell, p, [p[0], p[1], p[2]+dz]).is_none());
        }
        assert!(interior_entry_floor(a.world.as_mut(), nav, cell, [7418., -7438., -2444.], p).is_none(), "never move to another floor");
        assert!(interior_entry_floor(a.world.as_mut(), nav, 0x371DD, p, [7418., -7438., -2105.]).is_none(), "missing cell");
        // The long cast and both horizontal sight lines allow a shift here,
        // but there is no standing corridor out of this part of the alcove.
        let blocked = [6835., -7432., -2304.];
        let high = ground_at(a.world.as_mut(), blocked).unwrap();
        assert!(high[2] - blocked[2] > 128.);
        assert!(interior_entry_floor(a.world.as_mut(), nav, cell, blocked, high).is_none());
        // Both have a nav edge in reach, behind intervening collision.
        for wall in [[8792., -4136., -2047.], [7343., -7438., -2304.]] {
            let high = ground_at(a.world.as_mut(), wall).unwrap();
            assert!(high[2] - wall[2] > 128.);
            assert!(interior_entry_floor(a.world.as_mut(), nav, cell, wall, high).is_none(), "crossed a wall at {wall:?}");
        }
    }

    /// A dragon placed in the air (Mirmulnir's flight placement, 1800 above the ground under it) is put on the ground when the server takes it,
    /// and stays there through its fight: never the fall guard's loop (gym 1dca910d: 'fell to z 4197 (it stood at 5697): put back' for good,
    /// a dragon nobody could reach). The flat floor at z 0 stands for the watchtower's rocks.
    #[test]
    fn a_foe_placed_in_the_air_fights_on_the_ground_under_it() {
        let mut f = Fights::new(true, Data { flat: true, ..Data::default() });
        f.pose(1, TAMRIEL, [-300.0, 0.0, 0.0]);
        f.pose(2, TAMRIEL, [-300.0, 200.0, 0.0]);
        f.pose(3, TAMRIEL, [-300.0, -200.0, 0.0]);
        const MIR: u32 = 0x0005_A6CA;
        let locate = |form: u32| (form == MIR).then_some((TAMRIEL, [300.0f32, 0.0, 1800.0]));
        let mut out = f.request(1, 1, "start", &format!("{MIR:08X} 0001CA05 p0"), 1.0, &locate);
        assert!(f.drives(MIR));
        let z0 = f.pos_of(MIR).unwrap().1[2];
        assert!(z0.abs() < 50.0, "on the ground under its placement at once: z {z0}");
        let mut top = z0;
        for s in 1..11 {
            run(&mut f, s as f64, s as f64 + 1.0, &mut out);
            top = top.max(f.pos_of(MIR).unwrap().1[2]);
        }
        assert!(top < 100.0, "it stayed on the ground through its fight (old: put back up to 1800 each fall): highest z {top}");
        let hp = f.health_of(MIR).unwrap();
        let o = f.blow(2, MIR, hp + 1.0, 12.0);
        assert!(o.iter().any(|x| matches!(x, Out::Killed { killer: 2, .. })), "and the party's blows reach it: killed by #2");
    }

    /// (the game PC: the bank) stall-mq104-70-kill, gym 7e41d463: the space's arena was built round the checkpoint's wolves, and Mirmulnir,
    /// taken in at his flight placement 17 000 units off, had no collision under him. The arena widens to him: he is on the watchtower's rocks
    /// (the bots stood at z ~3860 there) and stays there.
    #[test]
    #[ignore]
    fn real_data_mirmulnir_after_the_wolves() {
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()).expect("world.txt");
        let mut f = Fights::new(true, Data::installed(Some(&world)));
        f.pose(1, TAMRIEL, [17060.0, -51030.0, 800.0]);
        let mut out = f.start(WOLF_A, 0x23ABE, Some((TAMRIEL, [12989.0, -54336.0, 839.0])), Some(1), 1.0, "the test");
        for (p, x) in [(1u16, 7760.0f32), (2, 7770.0), (3, 7750.0)] {
            f.pose(p, TAMRIEL, [x, -37560.0, 3864.0]);
        }
        const MIR: u32 = 0x0005_A6CA;
        out.extend(f.start(MIR, 0x1CA05, Some((TAMRIEL, [7796.0, -37462.0, 5697.0])), Some(1), 2.0, "the test"));
        let z0 = f.pos_of(MIR).unwrap().1[2];
        let mut top = z0;
        for s in 2..12 {
            run(&mut f, s as f64, s as f64 + 1.0, &mut out);
            top = top.max(f.pos_of(MIR).unwrap().1[2]);
        }
        println!("Mirmulnir taken in at z {z0}, highest {top}, now {:?}", f.pos_of(MIR));
        assert!((z0 - 3864.0).abs() < 400.0, "on the rocks under his placement: z {z0}");
        assert!(top < z0 + 300.0, "and stays on the ground: highest {top}");
    }

    /// (r934, SK_DRAGON_AIR_FIGHT) Mirmulnir's whole fight at the Western Watchtower, by the server alone, on the real ground: taken in the
    /// air where his flight has him, he attacks from the air, lands, fights there and takes off again; under 35 % health he comes down at
    /// his forced landing marker and stays until he is killed. No blow of his lands while he is in the air. With the switch off he is on
    /// the ground from the start (the old stand-in). Skipped without the catalogue (world.txt, the bank, all.sknav).
    #[test]
    fn mirmulnir_fights_from_the_air_and_is_grounded_when_hurt() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        const MIR: u32 = 0x0005_A6CA;
        const MARKER: u32 = 0x0005_A6D1;
        let land = [5691.8, -14658.6, -5189.6];
        let mut f = Fights::new(true, d);
        f.note_landing(MIR, MARKER);
        let locate = move |r: u32| match r { MIR => Some((TAMRIEL, [2000.0, -20000.0, -2300.0])), MARKER => Some((TAMRIEL, land)), _ => None };
        let mut t = 0.0f64;
        let mut seen: Vec<(f64, i32)> = Vec::new();
        let (mut air_bites, mut air_burns, mut breaths, mut hurt) = (0u64, 0u64, 0, false);
        while t < 240.0 && !(hurt && seen.last().is_some_and(|s| s.1 == 0)) {
            t += 0.05;
            for (id, p) in [(1u16, [1253.0, -14105.0, -5447.0]), (2, [1366.0, -13600.0, -5447.0]), (3, [949.0, -14171.0, -5447.0])] {
                f.pose(id, TAMRIEL, p);
            }
            f.engage_landing_flyers(t, &locate, &|_| true);
            let before = (f.stats.bites, f.stats.burns); // (every blow told, and those of them his breath's)
            let out = f.advance(t);
            let Some(&(_, s, _)) = f.dragon_flights().iter().find(|x| x.0 == MIR) else { continue };
            if s != 0 {
                air_burns += f.stats.burns - before.1;
                air_bites += (f.stats.bites - before.0) - (f.stats.burns - before.1);
                breaths += out.iter().filter(|o| matches!(o, Out::Show(_, sk_sim::present::Show::Launch { by: MIR, item: 0x252C2, hand: 0, .. }))).count();
            }
            if seen.last().is_none_or(|l| l.1 != s) {
                seen.push((t, s));
            }
            // (in his flight, not the wedge guard's hop, whose state is 2 too)
            if !hurt && t > 120.0 && s == 2 && f.foes[&MIR].hop.is_none() {
                let hp = f.health_of(MIR).unwrap();
                f.blow(1, MIR, hp * 0.7, t);
                hurt = true;
            }
        }
        println!("{seen:?}");
        assert_eq!(seen[0].1, 2, "he fights from the air");
        assert!(seen.windows(2).any(|w| w[0].1 == 0 && w[1].1 == 1), "he lands and takes off again: {seen:?}");
        // (r936) the only blows from the air are his breath's (SK_DRAGON_BREATH), each breath shown to every game; no bite
        // (r1125) counted by the blow itself, not against all his burns: a breath begun in the air can go on burning once he has landed
        println!("breaths {breaths}, from the air {air_burns} burns and {air_bites} bites, burns {}", f.stats.burns);
        assert_eq!(air_bites, 0, "no bite from the air: every blow there is his breath's");
        assert!(air_burns > 0, "and his breath burns from there");
        assert!(breaths >= 3 && f.stats.burns >= 2, "he breathes at the party, and it burns: {breaths} breaths, {} burns", f.stats.burns);
        let n = seen.len();
        assert_eq!((seen[n - 2].1, seen[n - 1].1), (4, 0), "hurt: a landing, then the ground");
        let p = f.pos_of(MIR).unwrap().1;
        assert!(((p[0] - land[0]).powi(2) + (p[1] - land[1]).powi(2)).sqrt() < 60.0, "at the story's marker: {p:?}");
        for _ in 0..800 {
            t += 0.05;
            f.advance(t);
        }
        assert!(f.dragon_flights().iter().any(|x| x.0 == MIR && x.1 == 0), "he stays down");
        let hp = f.health_of(MIR).unwrap();
        f.blow(1, MIR, hp + 1.0, t);
        assert!(f.health_of(MIR).is_none_or(|h| h <= 0.0), "killed");
    }

    /// (the bank) The wedge (stall-mq104-70-kill FAIL, batch-1125-2132/7c90473a, replayed headless from the run's own tracks): the server
    /// took Mirmulnir at (3970, -14732, -5448) on Freya (#1) while the party walked to the Western Watchtower's south-west foot, off the
    /// navmesh (no path: the sim walked him straight at her), and he wedged on the tower's wall at (2231, -13208), 574-660 from every
    /// player, his intent forward and his speed 0 for the scene's 5 minutes: no blow either way, every game showing him there. The
    /// players' poses below are the replay's (2 s keyframes, then held); with them the old code wedged him 214 from Freya, and once
    /// beside her he never struck: every strike point at the tower's foot was off the navmesh. Old code: 0 hits. Now the wedge guard
    /// flies him over (HOP_*) and a flyer's strike needs no navmesh (sk-sim `Runtime::flyer`): he lands by the party and fights.
    /// Skipped without the catalogue (world.txt, the bank, all.sknav).
    #[test]
    fn a_dragon_wedged_on_the_watchtower_flies_over_and_fights() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        let mut f = Fights::new(true, d);
        #[rustfmt::skip]
        let keys: [(f64, u16, [f32; 3]); 39] = [
            (58.0, 1, [405.0, -13872.0, -5107.0]), (60.0, 1, [516.0, -13830.0, -5141.0]), (62.0, 1, [856.0, -13661.0, -5407.0]), (64.0, 1, [984.0, -13680.0, -5452.0]), (66.0, 1, [1252.0, -13688.0, -5432.0]), (68.0, 1, [1768.0, -13506.0, -5375.0]), (70.0, 1, [1986.0, -13649.0, -5350.0]), (72.0, 1, [1790.0, -13511.0, -5372.0]), (74.0, 1, [1758.0, -13505.0, -5377.0]), (76.0, 1, [1767.0, -13576.0, -5373.0]), (78.0, 1, [1656.0, -13501.0, -5389.0]), (80.0, 1, [1657.0, -13504.0, -5387.0]), (82.0, 1, [1653.0, -13505.0, -5385.0]),
            (58.0, 2, [895.0, -13677.0, -5306.0]), (60.0, 2, [990.0, -13593.0, -5441.0]), (62.0, 2, [990.0, -13593.0, -5441.0]), (64.0, 2, [1147.0, -13684.0, -5379.0]), (66.0, 2, [1366.0, -13600.0, -5388.0]), (68.0, 2, [1726.0, -13550.0, -5379.0]), (70.0, 2, [1702.0, -13496.0, -5382.0]), (72.0, 2, [1702.0, -13496.0, -5382.0]), (74.0, 2, [1691.0, -13499.0, -5383.0]), (76.0, 2, [1685.0, -13501.0, -5383.0]), (78.0, 2, [1699.0, -13497.0, -5382.0]), (80.0, 2, [1692.0, -13499.0, -5383.0]), (82.0, 2, [1694.0, -13499.0, -5383.0]),
            (58.0, 3, [490.0, -14095.0, -5092.0]), (60.0, 3, [695.0, -14163.0, -5119.0]), (62.0, 3, [949.0, -14171.0, -5447.0]), (64.0, 3, [949.0, -14171.0, -5447.0]), (66.0, 3, [1253.0, -14105.0, -5474.0]), (68.0, 3, [1790.0, -14335.0, -5411.0]), (70.0, 3, [2313.0, -14569.0, -5473.0]), (72.0, 3, [2637.0, -14575.0, -5449.0]), (74.0, 3, [2794.0, -14559.0, -5509.0]), (76.0, 3, [2739.0, -13988.0, -5432.0]), (78.0, 3, [2770.0, -13568.0, -5368.0]), (80.0, 3, [2806.0, -13583.0, -5375.0]), (82.0, 3, [2840.0, -13654.0, -5387.0]),
        ];
        const MIR: u32 = 0x0005_A6CA;
        let mut out = Vec::new();
        let (mut t, mut started, mut nearest) = (58.0f64, false, f32::MAX);
        while t < 150.0 {
            t += 0.05;
            for (kt, id, p) in keys.iter() {
                if (*kt - t).abs() < 0.026 {
                    f.pose(*id, TAMRIEL, *p);
                }
            }
            if !started && t >= 60.6 {
                out.extend(f.start(MIR, 0x1CA05, Some((TAMRIEL, [3970.0, -14732.0, -5448.0])), Some(1), t, "the test"));
                started = true;
            }
            if started {
                out.extend(f.advance(t));
                let p = f.pos_of(MIR).unwrap().1;
                let d = (1..=3u16).filter_map(|k| f.poses.get(&k)).map(|q| ((q.1[0] - p[0]).powi(2) + (q.1[1] - p[1]).powi(2)).sqrt()).fold(f32::MAX, f32::min);
                if t > 80.0 {
                    nearest = nearest.min(d);
                }
                if (t * 20.0).round() as i64 % 100 == 0 {
                    println!("t {t:.0}: {p:?}, {d:.0} from the nearest player");
                }
            }
        }
        let hits = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", _))).count();
        println!("nearest after 80 s {nearest:.0}, hits {hits}");
        assert!(nearest < 400.0, "he reached the party: nearest {nearest:.0}");
        assert!(hits > 0, "and fought it (old: 0 hits: wedged 214 off, then out of reach of a strike point off the navmesh)");
        let hp = f.health_of(MIR).unwrap();
        let o = f.blow(1, MIR, hp + 1.0, 15.4);
        assert!(o.iter().any(|x| matches!(x, Out::Killed { killer: 1, .. })), "the party's blows reach him");
    }

    /// (the bank) Leg 0's 280 stall (c25b3591-1, batch-1126-0746): MQ101 270's two story foes (alias 152 / 170, the server's spawns
    /// FE000001 / FE000002 in the keep 0005DE24) were put where the host's own copies stood, (-280, 5058) and (-125, 5084), and fought
    /// on the host, who stood still at (1674, 6301) (the replay's track, +1419..+1468); Bjorn and Freya were outside in Tamriel. One
    /// minute later both fights ended ("nobody left within 2500") and from +1622 all three players stood beside the foes for ten
    /// minutes with no fight: a server spawn that stood down was never taken back by a game (it is the server's for good) and nothing
    /// started its fight again. Now a calm foe of the server's with a player of its space within the cutoff starts it again.
    #[test]
    fn mq101_270s_story_foes_fight_again_when_the_party_comes_back() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        const KEEP: u32 = 0x0005_DE24;
        let mut f = Fights::new(true, d);
        f.pose(1, KEEP, [1674.0, 6301.0, 398.0]);
        f.pose(2, TAMRIEL, [11373.0, -73178.0, 5886.0]);
        f.pose(3, TAMRIEL, [12290.0, -71076.0, 5849.0]);
        let (a, mut out) = f.story_spawn(0x467BB, KEEP, [-7.0, 4887.0, 395.0], 0.0, "the test");
        let (b, o2) = f.story_spawn(0x5B205, KEEP, [-234.0, 4992.0, 398.0], 0.0, "the test");
        out.extend(o2);
        assert!(f.place(a, KEEP, [-280.0, 5058.0, 384.0]) && f.place(b, KEEP, [-125.0, 5084.0, 394.0]));
        let mut t = 0.0f64;
        let mut ended = None;
        let mut regained = None;
        while t < 200.0 {
            t += 0.05;
            // (the replay: +1473.9..+1475.4 the host stepped to (1606, 6730), 2502 from the wedged foes, then back to 2019 by +1477.9)
            if (60.0..62.0).contains(&t) {
                f.pose(1, KEEP, [1606.0, 6730.0, 392.0]);
            } else if (62.0..150.0).contains(&t) {
                f.pose(1, KEEP, [1699.0, 5952.0, 396.0]);
            }
            if t > 150.0 {
                // (+1622: all three beside the foes)
                f.pose(1, KEEP, [-88.0, 4704.0, 385.0]);
                f.pose(2, KEEP, [-383.0, 4982.0, 384.0]);
                f.pose(3, KEEP, [-322.0, 4933.0, 384.0]);
            }
            out.extend(f.advance(t));
            if ended.is_none() && !f.foes[&a].fighting {
                ended = Some(t);
            }
            if ended.is_some() && regained.is_none() && f.foes[&a].fighting {
                regained = Some(t);
            }
            if (t * 20.0).round() as i64 % 200 == 0 {
                let (pa, pb) = (f.pos_of(a).unwrap().1, f.pos_of(b).unwrap().1);
                println!("t {t:.0}: {a:08X} {pa:?} fighting {}, {b:08X} {pb:?} fighting {}, host {:?}", f.foes[&a].fighting, f.foes[&b].fighting, f.poses[&1].1);
            }
        }
        println!("first stood down at {ended:?}, fighting again at {regained:?}");
        assert!(ended.is_some_and(|t| (60.0..62.5).contains(&t)), "the step out of reach ends it, as in the run: {ended:?}");
        assert!(regained.is_some_and(|t| t < 64.0), "and the host back within 2500 starts it again (old: never): {regained:?}");
        assert!(f.foes[&a].fighting && f.foes[&b].fighting, "with the party beside them, both fight (old: calm for good)");
    }

    #[test]
    fn ground_far_below_finds_the_floor_under_a_high_point() {
        let mut w = CellWorld::flat();
        assert!(ground_at(&mut w, [0.0, 0.0, 1800.0]).is_none(), "ground_at's window is 1500: a flight placement is out of it");
        let g = ground_far_below(&mut w, [0.0, 0.0, 1800.0]).expect("the floor");
        assert!(g[2].abs() < 10.0, "{g:?}");
        assert!(ground_far_below(&mut w, [90000.0, 0.0, 1800.0]).is_none(), "nothing under it: None (kept where placed)");
    }

    #[test]
    fn actor_refs_reads_world_txt() {
        let t = "T 0009B0DD ACHR\nT 00012345 REFR\nR 0009B0DD 00023ABE 00009772 10829.4 -55338.8 953.4 0.0000 -0.0000 5.0132\nR 00012345 00000001 00009772 1 2 3 0 0 0\n";
        let r = actor_refs(t);
        assert_eq!(r.len(), 1);
        assert_eq!(r[&0x9B0DD].0, 0x23ABE);
    }

    /// stall-mq104-70-kill (batch-1111-0105): every player blow on Mirmulnir came off the server's health as 8 (16 for a power attack), and
    /// the combatfx log named the source 000001F4: the bots punched him. That is the engine's own sum (COMBAT.md 5, the attacker's game does
    /// it and the server takes it as told): unarmed = the race's UnarmedDamage (Nord 4) x the attack data's mult (power 2) x
    /// fDiffMultHPByPC (Novice, the gym's games, 2). A dragon wears no armour. The scene's kit (an Iron Sword) is a real MQ104 player's: 7 x
    /// the skill mult x 2 = 15.4 at One-Handed 20, with 141 x 1.0 reach for the fists' 96.
    #[test]
    fn a_players_blow_is_the_engines_sum() {
        use sk_sim::combat::{attack_damage, difficulty_mult, presets, Kind as Atk, Stats};
        let mut fists = Stats::unarmed_nord();
        fists.difficulty = 0; // Novice
        let dragon = Stats { armor_rating: 0.0, ..Stats::unarmed_nord() };
        let novice = difficulty_mult(&fists, true, &dragon, false);
        assert_eq!(novice, 2.0);
        assert_eq!(attack_damage(&fists, Atk::Light, true) * novice, 8.0, "a punch: what the gym logged");
        assert_eq!(attack_damage(&fists, Atk::Power, true) * novice, 16.0, "a power punch");
        let mut sword = presets::preset("player-iron-sword").expect("the player's Iron Sword preset (One-Handed 20)");
        sword.difficulty = 0;
        assert!((attack_damage(&sword, Atk::Light, true) * novice - 15.4).abs() < 1e-3, "COMBAT.md 5: the Iron Sword at One-Handed 20, Novice");
        // the co-op health: Mirmulnir's record health x 1 + 0.6 x 2 for three players (coop-combat.md 4)
        let (hp, _) = crate::coop::scale_for(3, &crate::coop::Settings::default());
        assert!((905.0 * hp - 1991.0).abs() < 0.5, "{hp}");
    }

    /// (this machine's export) Mirmulnir 0001CA05 is a leveled dragon (template 000FAE86): at the bots' party level 1 the pick is the
    /// level-10 Dragon, 905 health; the gym logged 1991 = 905 x 2.2 at its start.
    #[test]
    #[ignore]
    fn real_data_mirmulnirs_health_at_the_bots_level() {
        let cat = crate::simhost::loadout_catalog().expect("loadout.txt");
        let l = sk_sim::combat::loadout::load_full(cat, 0x1CA05, 1, 0x1CA05).expect("Mirmulnir");
        assert_eq!((l.level, l.stats.health, l.stats.armor_rating), (10, 905.0, 0.0));
    }

    /// (the bank) mq-run round 88, fight-armed-bandit FAIL (1795915747297, batch-1129-0132/897471de): the party stood on its setpos
    /// ledge at z 824 (the run's tracks: host (10445, -54815), Bjorn (10365, -54781), Freya (10405, -54848)); the scene's `!fight spawn`
    /// put the wolf 600 north of the host, where the ground is 250 lower (z 574). On the server it walked 60 and stood (no path up);
    /// every game showed it there (`the stream's own step 0.00`), 548-609 from each player, and no blow either way in 2 minutes. Old
    /// spot (--no-spawn-reach): never within 300 of a player, 0 hits. Now (`spawn_spot`) the wolf stands where it can walk to the host,
    /// comes for the party and bites. Skipped without the catalogue (world.txt, the bank, all.sknav).
    #[test]
    fn a_spawned_foe_stands_where_it_can_reach_the_party() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        const WOLF: u32 = 0xFE00_E781;
        let party: [(u16, [f32; 3]); 3] = [(3, [10445.0, -54815.0, 824.0]), (2, [10365.0, -54781.0, 798.0]), (1, [10405.0, -54848.0, 827.0])];
        let run = |reach: bool| -> (f32, usize, [f32; 3]) {
            let mut f = Fights::new(true, Data::installed(Some(&world)));
            f.spawn_reach = reach;
            for (id, p) in party {
                f.pose(id, TAMRIEL, p);
            }
            let mut out = f.request(3, 3, "spawn", "00023ABE FE00E781", 41.0, &|_| None);
            out.extend(f.request(3, 3, "start", "FE00E781 00023ABE p0", 41.0, &|_| None));
            let at = f.pos_of(WOLF).unwrap().1;
            let (mut t, mut nearest) = (41.0f64, f32::MAX);
            while t < 90.0 {
                t += 0.05;
                for (id, p) in party {
                    f.pose(id, TAMRIEL, p);
                }
                out.extend(f.advance(t));
                let w = f.pos_of(WOLF).unwrap().1;
                nearest = nearest.min(party.iter().map(|(_, p)| ((p[0] - w[0]).powi(2) + (p[1] - w[1]).powi(2)).sqrt()).fold(f32::MAX, f32::min));
            }
            let hits = out.iter().filter(|o| matches!(o, Out::All(_, "npchit", _))).count();
            (nearest, hits, at)
        };
        // (r959) the first half replays the gym's run: under the walk rule that run's server had, the player's for every body (SK_NPC_CONTROLLER;
        // by an NPC's own the wolf walks up to them from there, on the navmesh all the way: `r959_how_the_wolf_climbs`)
        sk_sim::charproxy::set_npc_controller(Some(false));
        let (old_near, old_hits, old_at) = run(false);
        sk_sim::charproxy::set_npc_controller(None);
        println!("old spot {old_at:?}: nearest {old_near:.0}, hits {old_hits}");
        assert!((old_at[2] - 574.0).abs() < 30.0, "the old spot is the run's, under the ledge: {old_at:?}");
        assert!(old_near > 300.0 && old_hits == 0, "the run's failure, reproduced: nearest {old_near:.0}, hits {old_hits}");
        let (near, hits, at) = run(true);
        println!("new spot {at:?}: nearest {near:.0}, hits {hits}");
        assert!((at[2] - 824.0).abs() < SPAWN_CLIMB + 10.0, "on the party's level: {at:?}");
        assert!(near < 200.0, "it came for the party: nearest {near:.0}");
        assert!(hits > 0, "and fought it");
    }

    /// (r959) A tool, not a check: the way the wolf under the ledge (`a_spawned_foe_stands_where_it_can_reach_the_party`) takes to the party, with
    /// the navmesh's own path from its spot and the navmesh's height under it each second.
    #[test]
    #[ignore = "a diagnosis"]
    fn r959_how_the_wolf_climbs() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else { return };
        const WOLF: u32 = 0xFE00_E781;
        let party: [(u16, [f32; 3]); 3] = [(3, [10445.0, -54815.0, 824.0]), (2, [10365.0, -54781.0, 798.0]), (1, [10405.0, -54848.0, 827.0])];
        let mut f = Fights::new(true, Data::installed(Some(&world)));
        f.spawn_reach = false;
        for (id, p) in party {
            f.pose(id, TAMRIEL, p);
        }
        f.request(3, 3, "spawn", "00023ABE FE00E781", 41.0, &|_| None);
        f.request(3, 3, "start", "FE00E781 00023ABE p0", 41.0, &|_| None);
        let mut t = 41.0f64;
        while t < 61.0 {
            t += 0.05;
            for (id, p) in party {
                f.pose(id, TAMRIEL, p);
            }
            f.advance(t);
            if (t * 20.0).round() as i64 % 20 != 0 {
                continue;
            }
            let w = f.pos_of(WOLF).unwrap().1;
            let Some(n) = f.arenas.get(&TAMRIEL).and_then(|a| a.nav.as_ref()) else { continue };
            let over = sk_sim::nav::ground::height_in(&n.set, 0, w).map(|h| w[2] - h);
            let req = sk_sim::nav::cost::Req::for_actor([-22.0, -14.0, 0.0], [22.0, 14.0, 128.0], 1.0, 0);
            let p = sk_sim::nav::path::find_path(&n.set, &req, &sk_sim::nav::route::candidates(n, TAMRIEL, w), w, party[0].1);
            println!("t {t:.0}: {:?}, over the navmesh {over:?}; its path {:?} {:?}", w.map(|v| v as i32), p.outcome, p.nodes.iter().map(|n| n.pos.map(|v| v as i32)).collect::<Vec<_>>());
        }
    }

    /// (r810, 12-17) `form`'s place in a kNpcBatch (`encode_batch`), if it is in it.
    fn batch_pos(b: &[u8], form: u32) -> Option<[f32; 3]> {
        let n = u16::from_le_bytes([b[10], b[11]]) as usize;
        (0..n).map(|i| 12 + i * 23).find(|&o| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) == form).map(|o| {
            let c = |k: usize| f32::from_le_bytes(b[o + 4 + 4 * k..o + 8 + 4 * k].try_into().unwrap());
            [c(0), c(1), c(2)]
        })
    }

    /// (r810, 12-17) A requested spawn as fight-armed-bandit asks it (`!fight spawn`, then `!fight start` in the same pass, at `t0`), the
    /// server run in 50 ms passes for `secs`. -> the server's own stream of the foe (pass time, its batch place) and the blows on players.
    fn spawn_run(f: &mut Fights, party: &[(u16, [f32; 3])], form: u32, base: u32, t0: f64, secs: f64) -> (Vec<(f64, [f32; 3])>, usize) {
        for &(id, p) in party {
            f.pose(id, TAMRIEL, p);
        }
        let host = party[0].0;
        let none = |_| None;
        let mut out = f.request(host, host, "spawn", &format!("{base:08X} {form:08X}"), t0, &none);
        out.extend(f.request(host, host, "start", &format!("{form:08X} {base:08X} p0"), t0, &none));
        let (mut stream, mut t) = (Vec::new(), t0);
        while t < t0 + secs {
            t += 0.05;
            for &(id, p) in party {
                f.pose(id, TAMRIEL, p);
            }
            let o = f.advance(t);
            if let Some(p) = o.iter().rev().find_map(|x| if let Out::Batch(TAMRIEL, b) = x { batch_pos(b, form) } else { None }) {
                stream.push((t, p));
            }
            out.extend(o);
        }
        (stream, out.iter().filter(|o| matches!(o, Out::All(_, "npchit", _))).count())
    }

    /// (r810, 12-17) What every game shows of a server foe it was just told to spawn (client/src/Npcs.cpp): the kSpawn reaches the game
    /// GAME_LAT after the server sent it, and its copy stands where its spawn put it (the authority's first place: `brought to the
    /// authority's`) through the game's settle (`settlingIn`: a copy whose parent cell changed, its first one included, is neither
    /// parked nor written for 2.0 s), then shows the server's stream GAME_DELAY behind (kNpcDelay 0.15 s). -> (time after the spawn,
    /// the copy's place) every 0.1 s for `secs`.
    fn copy_track(stream: &[(f64, [f32; 3])], t0: f64, secs: f64) -> Vec<(f64, [f32; 3])> {
        const GAME_LAT: f64 = 0.05;
        const GAME_SETTLE: f64 = 2.0;
        const GAME_DELAY: f64 = 0.15;
        let first = stream[0].1;
        (0..=(secs * 10.0) as usize)
            .map(|k| {
                let t = t0 + k as f64 * 0.1;
                let p = if t < t0 + GAME_LAT + GAME_SETTLE { first } else { stream.iter().rev().find(|s| s.0 <= t - GAME_DELAY).map_or(first, |s| s.1) };
                (t - t0, p)
            })
            .collect()
    }

    /// The largest step of a track between two samples: (step, time of the sample it lands on, place before, place after).
    fn largest_step(track: &[(f64, [f32; 3])]) -> (f32, f64, [f32; 3], [f32; 3]) {
        track.windows(2).map(|w| (((w[1].1[0] - w[0].1[0]).powi(2) + (w[1].1[1] - w[0].1[1]).powi(2)).sqrt(), w[1].0, w[0].1, w[1].1)).fold((0.0, 0.0, [0.0; 3], [0.0; 3]), |a, b| if b.0 > a.0 { b } else { a })
    }

    /// A foe runs at most this far in 0.1 s (NPC_RUN is 370 units/s: 37; a wolf's race runs faster): a longer step is no movement.
    const STEP_MAX: f32 = 100.0;

    /// (r810, 12-17) fight-armed-bandit (21 of 23 replays, c5c86fd7: the wolf FE00E781 jumped 452 units in 0.1 s 2.0 s after its spawn,
    /// in all three games at once): the server's spawned foe ran from its first tick while every game held its new copy at the spawn
    /// for the copy's 2 s settle; the first write then put it where the server's had got to. Its motion on every screen, from its spawn
    /// on, is continuous: no step longer than STEP_MAX in 0.1 s. The open world (no catalogue): the wolf 600 north of the requester.
    /// SK_FIGHT_SPAWN_HOLD off: the run's jump (red before the switch: 438 at +2.1 s); on: it stands SPAWN_SHOW_HOLD, then runs.
    #[test]
    fn r810_a_spawned_foes_motion_is_continuous_on_every_screen() {
        const WOLF: u32 = 0xFE00_E781;
        let party: [(u16, [f32; 3]); 3] = [(1, [10414.0, -54668.0, 767.0]), (2, [10432.0, -54817.0, 822.0]), (3, [10414.0, -54670.0, 767.0])];
        for hold in [false, true] {
            let mut f = fights();
            f.spawn_hold = hold;
            let (stream, bites) = spawn_run(&mut f, &party, WOLF, 0x23ABE, 38.5, 10.0);
            let own = largest_step(&stream.iter().map(|&(t, p)| (t - 38.5, p)).collect::<Vec<_>>());
            let shown = largest_step(&copy_track(&stream, 38.5, 6.0));
            println!("hold {hold}: the server's own largest step {:.0} at +{:.2} s; every game's copy {:.0} at +{:.1} s ({:?} -> {:?}); bites {bites}", own.0, own.1, shown.0, shown.1, shown.2, shown.3);
            assert!(own.0 <= STEP_MAX, "the server's own motion is continuous: {own:?}");
            assert!(bites > 0, "it came for the party and fought");
            if !hold {
                assert!(shown.0 > 300.0 && (2.0..2.3).contains(&shown.1), "the run's jump, reproduced: {shown:?}");
                continue;
            }
            assert!(shown.0 <= STEP_MAX, "every game's copy jumps {:.0} units at +{:.1} s after the spawn: {:?} -> {:?}", shown.0, shown.1, shown.2, shown.3);
            // it stood at its spawn until every game showed it, then ran from there
            let at = |t: f64| stream.iter().rev().find(|s| s.0 <= 38.5 + t + 1e-9).unwrap().1;
            assert!(dist2(at(SPAWN_SHOW_HOLD - 0.1), stream[0].1) < 1.0, "it stands at its spawn: {:?} -> {:?}", stream[0].1, at(SPAWN_SHOW_HOLD - 0.1));
            assert!(dist2(at(SPAWN_SHOW_HOLD + 0.5), stream[0].1) > 50.0 * 50.0, "then it runs: {:?}", at(SPAWN_SHOW_HOLD + 0.5));
            assert!(f.spawn_held.is_empty(), "the hold is over");
        }
    }

    /// (r810) A foe the server spawns for the story (`story_spawn`) stands too; one killed while it stands leaves the hold; the switch off
    /// holds nothing.
    #[test]
    fn r810_a_story_spawn_stands_and_a_death_ends_the_hold() {
        let mut f = fights();
        f.spawn_hold = true;
        f.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        let (a, _) = f.story_spawn(0x23ABE, TAMRIEL, [600.0, 0.0, 0.0], 1.0, "the test");
        let (b, _) = f.story_spawn(0x23ABE, TAMRIEL, [-600.0, 0.0, 0.0], 1.0, "the test");
        assert_eq!(f.spawn_held.keys().copied().collect::<Vec<_>>(), vec![a.min(b), a.max(b)]);
        let mut out = Vec::new();
        run(&mut f, 1.0, 2.0, &mut out);
        assert!(dist2(f.pos_of(a).unwrap().1, [600.0, 0.0, 0.0]) < 1.0, "it stands: {:?}", f.pos_of(a));
        let hp = f.health_of(b).unwrap();
        out.extend(f.blow(1, b, hp + 1.0, 2.0));
        run(&mut f, 2.0, 2.2, &mut out);
        assert_eq!(f.spawn_held.keys().copied().collect::<Vec<_>>(), vec![a], "the dead one's hold is gone");
        run(&mut f, 2.2, 1.0 + SPAWN_SHOW_HOLD + 1.0, &mut out);
        assert!(f.spawn_held.is_empty());
        assert!(f.pos_of(a).unwrap().1[0] < 550.0, "it runs at the player once the hold is over: {:?}", f.pos_of(a));
        let mut off = fights();
        off.spawn_hold = false;   // (=0: the old rule; on by default since batch 449)
        off.pose(1, TAMRIEL, [0.0, 0.0, 0.0]);
        off.story_spawn(0x23ABE, TAMRIEL, [600.0, 0.0, 0.0], 1.0, "the test");
        assert!(off.spawn_held.is_empty(), "off: no hold");
        if std::env::var("SK_FIGHT_SPAWN_HOLD").is_err() {
            assert!(fights().spawn_hold, "on by default (batch 449)");
        }
    }

    /// (r810, 12-17) The same with the catalogue, at c5c86fd7's places (batch-1217-1142, server.log: `spawn beside (10414, -54668, 767):
    /// 600 at 45 deg`, `FE00E781 ... is the server's at (10839, -54244, 842)`; the party from the replay at 38.5 s). The replay: every
    /// game's copy stood within 5 units of (10839, -54244) for 2.0 s, then jumped 452 to (10583, -54610). Prints the server's own track.
    #[test]
    fn r810_real_data_the_c5c86fd7_wolf_is_continuous_on_every_screen() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        if Data::installed(Some(&world)).bank.is_none() {
            println!("no cell bank here: skipped");
            return;
        }
        const WOLF: u32 = 0xFE00_E781;
        let party: [(u16, [f32; 3]); 3] = [(1, [10414.0, -54668.0, 767.0]), (2, [10432.0, -54817.0, 822.0]), (3, [10414.0, -54670.0, 767.0])];
        for hold in [false, true] {
            let mut f = Fights::new(true, Data::installed(Some(&world)));
            f.spawn_hold = hold;
            let (stream, bites) = spawn_run(&mut f, &party, WOLF, 0x23ABE, 38.5, 10.0);
            for k in 0..=14 {
                let t = 38.5 + k as f64 * 0.25;
                if let Some(s) = stream.iter().rev().find(|s| s.0 <= t + 1e-9) {
                    println!("hold {hold}: the server's wolf at +{:.2} s: ({:.0}, {:.0}, {:.0})", s.0 - 38.5, s.1[0], s.1[1], s.1[2]);
                }
            }
            let own = largest_step(&stream.iter().map(|&(t, p)| (t - 38.5, p)).collect::<Vec<_>>());
            let shown = largest_step(&copy_track(&stream, 38.5, 6.0));
            println!("hold {hold}: the server's own largest step {:.0} at +{:.2} s; every game's copy {:.0} at +{:.1} s ({:?} -> {:?}); bites {bites}", own.0, own.1, shown.0, shown.1, shown.2, shown.3);
            assert!(own.0 <= STEP_MAX, "the server's own motion is continuous: {own:?}");
            assert!(bites > 0, "it came for the party and fought");
            if !hold {
                // (red before the switch: 454 at +2.1 s, from the spawn to (10578, -54615): the replay's 452 to (10583, -54610))
                assert!(shown.0 > 300.0 && (2.0..2.3).contains(&shown.1), "the run's jump, reproduced: {shown:?}");
                continue;
            }
            assert!(shown.0 <= STEP_MAX, "every game's copy jumps {:.0} units at +{:.1} s after the spawn: {:?} -> {:?}", shown.0, shown.1, shown.2, shown.3);
        }
    }

    /// (r829, 12-17) fight-armed-bandit's fixture: a foe per bot, each fight. batch-1218-0334/b129815f FAILED `host: bot_log_has strokes:
    /// .*\bsent [1-9]` (one summary of two): the one wolf (the host's fight, p0) ran at Bjorn, the nearest, and died in 8 s to Bjorn's and
    /// Freya's strokes while the host was 598-750 from it; the bandit 5 s. Now the scene's host spawns a wolf per bot 3 s apart (each stands
    /// SPAWN_SHOW_HOLD at the one spawn spot: spawned together they would stand inside each other) and each bot's own game starts its
    /// wolf's fight on itself (`!fight start <id> <base> p0` from that game: `p0` is the asker). The server, the bots standing where the
    /// scene puts them (the run's landed spots): never two wolves on one spot at a spawn; each fight started on its asker; every wolf comes
    /// to the party and bites; every bot has a live wolf in a sword's reach (the pilot's MELEE_REACH is 450) for seconds, not one wolf for
    /// one bot. (The selector still picks each wolf's victim: the first run had the host's own wolf on Bjorn, 144 from him and 181 from
    /// the host, as batch-1218-0334's did; the fixture gives three foes, not three duels.) Skipped without the catalogue (world.txt, the
    /// bank, all.sknav).
    #[test]
    fn r829_real_data_a_foe_per_bot_each_bot_has_one_in_reach() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        const WOLF: u32 = 0x23ABE;
        let (host, bjorn, freya) = (1u16, 2u16, 3u16);
        // (batch-1218-0334's replay: where each game's setpos landed)
        let party: [(u16, [f32; 3]); 3] = [(host, [10400.0, -54800.0, 811.0]), (bjorn, [10471.0, -54833.0, 838.0]), (freya, [10536.0, -54877.0, 864.0])];
        let at = |id: u16| party.iter().find(|p| p.0 == id).unwrap().1;
        // the scene's steps since r829: (scene time, asker, request, payload); `spawn` is the host's alone
        let steps: Vec<(f64, u16, &str, String)> = vec![
            (3.0, host, "spawn", format!("{WOLF:08X} FE00E781")),
            (3.0, host, "start", format!("FE00E781 {WOLF:08X} p0")),
            (6.0, host, "spawn", format!("{WOLF:08X} FE00E783")),
            (8.0, bjorn, "start", format!("FE00E783 {WOLF:08X} p0")),
            (9.0, host, "spawn", format!("{WOLF:08X} FE00E784")),
            (11.0, freya, "start", format!("FE00E784 {WOLF:08X} p0")),
        ];
        let own: [(u32, u16); 3] = [(0xFE00_E781, host), (0xFE00_E783, bjorn), (0xFE00_E784, freya)];
        let mut f = Fights::new(true, d);
        f.spawn_hold = true; // (SK_FIGHT_SPAWN_HOLD, on by default since 449)
        let none = |_| None;
        let mut track: BTreeMap<u32, Vec<(f64, [f32; 3])>> = BTreeMap::new();
        let mut spawned_at: Vec<(u32, f64)> = Vec::new();
        let mut bites: Vec<(f64, u32, u16)> = Vec::new();
        let (mut t, mut k) = (0.0f64, 0usize);
        while t < 30.0 {
            t += 0.05;
            for &(id, p) in &party {
                f.pose(id, TAMRIEL, p);
            }
            while k < steps.len() && steps[k].0 <= t {
                let (_, from, name, ref payload) = steps[k];
                let o = f.request(from, host, name, payload, t, &none);
                let form = u32::from_str_radix(payload.split(' ').nth(if name == "spawn" { 1 } else { 0 }).unwrap(), 16).unwrap();
                if name == "spawn" {
                    assert!(o.iter().any(|x| matches!(x, Out::Spawn(..))), "the host's spawn {payload} is made");
                    spawned_at.push((form, t));
                } else {
                    assert!(f.foes.get(&form).is_some_and(|x| x.fighting && x.pursue.contains_key(&from)), "{form:08X}'s fight started on its asker #{from}");
                }
                k += 1;
            }
            for o in f.advance(t) {
                match o {
                    Out::Batch(TAMRIEL, b) => {
                        for &(form, _) in &own {
                            if let Some(p) = batch_pos(&b, form) {
                                track.entry(form).or_default().push((t, p));
                            }
                        }
                    }
                    Out::All(_, "npchit", p) => {
                        let w: Vec<&str> = p.split_whitespace().collect();
                        bites.push((t, u32::from_str_radix(w[0], 16).unwrap(), w[1].parse().unwrap()));
                    }
                    _ => {}
                }
            }
        }
        let place = |form: u32, t: f64| track.get(&form).and_then(|v| v.iter().rev().find(|s| s.0 <= t + 1e-9).or(v.first())).map(|s| s.1);
        let d2 = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
        // never two on one spot: at each spawn, the new wolf's place against every wolf already in the world
        for (i, &(form, ts)) in spawned_at.iter().enumerate() {
            let p = place(form, ts + 0.2).expect("the new wolf is in the server's stream");
            for &(other, _) in &spawned_at[..i] {
                if let Some(q) = place(other, ts + 0.2) {
                    println!("spawn {form:08X} at +{ts:.1} s: ({:.0}, {:.0}); {other:08X} then at ({:.0}, {:.0}): {:.0} apart", p[0], p[1], q[0], q[1], d2(p, q));
                    assert!(d2(p, q) > 60.0, "{form:08X} spawned inside {other:08X}: {:.0} apart", d2(p, q));
                }
            }
        }
        // every wolf comes to the party and bites, within 12 s of its spawn
        for &(form, bot) in &own {
            let v = track.get(&form).expect("its stream");
            let ts = spawned_at.iter().find(|s| s.0 == form).unwrap().1;
            let near: Vec<(u16, i32)> = party.iter().map(|p| (p.0, v.iter().map(|s| d2(s.1, p.1)).fold(f32::MAX, f32::min) as i32)).collect();
            let bit: BTreeSet<u16> = bites.iter().filter(|b| b.1 == form).map(|b| b.2).collect();
            let first = bites.iter().find(|b| b.1 == form).map(|b| b.0 - ts);
            println!("{form:08X} (asked on #{bot}): nearest each bot {near:?}; bit {bit:?}, the first {first:?} s after its spawn");
            assert!(first.is_some_and(|s| s < 12.0), "{form:08X} came for the party and bit within 12 s of its spawn: {first:?}");
        }
        // every bot has a live wolf in a sword's reach (300, inside the pilot's 450) for seconds: not one foe on one bot
        for &(bot, p) in &party {
            let secs = (1..=600).filter(|i| own.iter().any(|&(form, _)| place(form, *i as f64 * 0.05).is_some_and(|q| d2(q, p) < 300.0))).count() as f64 * 0.05;
            println!("#{bot}: a wolf within 300 for {secs:.1} s of 30");
            assert!(secs >= 5.0, "bot #{bot} had a wolf within 300 for {secs:.1} s only");
        }
    }

    /// (r829, 12-17) The race itself, with blows: each bot strikes the nearest live wolf within 200 every 1.2 s (the iron sword's 7,
    /// Freya's own 15, batch-1218-0334's `arm:` lines) and the server's health takes it (`blow`). The host is away for the first 8 s of
    /// its fight (batch-1218-0334: off the crest into the hollow from +1 s, 598-750 from the wolf until it died at +8 s) and back on
    /// its spot after. Before (one wolf, the host's fight): it dies to Bjorn and Freya before the host is back, so the host never
    /// strikes: the drill's FAIL. Now (a wolf per bot, 3 s apart): the host strikes too. Skipped without the catalogue.
    #[test]
    fn r829_real_data_one_wolf_dies_before_the_late_bot_three_do_not() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        if Data::installed(Some(&world)).bank.is_none() || Data::installed(Some(&world)).nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        const WOLF: u32 = 0x23ABE;
        let spot: [(u16, [f32; 3], f32); 3] = [(1, [10400.0, -54800.0, 811.0], 7.0), (2, [10471.0, -54833.0, 838.0], 7.0), (3, [10536.0, -54877.0, 864.0], 15.0)];
        let hollow = [10746.0f32, -53991.0, 520.0];
        let run = |steps: &[(f64, u16, &str, String)], forms: &[u32]| -> (BTreeMap<u16, usize>, Vec<(u32, f64)>) {
            let mut f = Fights::new(true, Data::installed(Some(&world)));
            f.spawn_hold = true;
            let none = |_| None;
            let (mut t, mut k) = (0.0f64, 0usize);
            let mut next: BTreeMap<u16, f64> = BTreeMap::new();
            let mut strokes: BTreeMap<u16, usize> = spot.iter().map(|s| (s.0, 0)).collect();
            let mut deaths: Vec<(u32, f64)> = Vec::new();
            let mut at: BTreeMap<u32, [f32; 3]> = BTreeMap::new();
            while t < 40.0 {
                t += 0.05;
                for &(id, p, _) in &spot {
                    // (the host away in the hollow from its fight's start, +3 s, until +11 s)
                    f.pose(id, TAMRIEL, if id == 1 && (4.0..11.0).contains(&t) { hollow } else { p });
                }
                while k < steps.len() && steps[k].0 <= t {
                    let (_, from, name, ref payload) = steps[k];
                    f.request(from, 1, name, payload, t, &none);
                    k += 1;
                }
                for o in f.advance(t) {
                    if let Out::Batch(TAMRIEL, b) = o {
                        for &form in forms {
                            if let Some(p) = batch_pos(&b, form) {
                                at.insert(form, p);
                            }
                        }
                    }
                }
                for &(id, p, dmg) in &spot {
                    if (id == 1 && (4.0..11.0).contains(&t)) || next.get(&id).is_some_and(|&n| t < n) {
                        continue;
                    }
                    let live: Vec<(f32, u32)> = forms.iter().filter(|&&w| f.foes.get(&w).is_some_and(|x| !x.dead)).filter_map(|&w| at.get(&w).map(|q| (((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt(), w))).filter(|x| x.0 < 200.0).collect();
                    if let Some(&(_, w)) = live.iter().min_by(|a, b| a.0.total_cmp(&b.0)) {
                        f.blow(id, w, dmg, t);
                        *strokes.get_mut(&id).unwrap() += 1;
                        next.insert(id, t + 1.2);
                        if f.foes.get(&w).is_some_and(|x| x.dead) {
                            deaths.push((w, t));
                        }
                    }
                }
            }
            (strokes, deaths)
        };
        let w = |id: &str| format!("{WOLF:08X} {id}");
        let one: Vec<(f64, u16, &str, String)> = vec![(3.0, 1, "spawn", w("FE00E781")), (3.0, 1, "start", format!("FE00E781 {WOLF:08X} p0"))];
        let (s1, d1) = run(&one, &[0xFE00_E781]);
        println!("before (one wolf): strokes {s1:?}, deaths {d1:?}");
        let three: Vec<(f64, u16, &str, String)> = vec![
            (3.0, 1, "spawn", w("FE00E781")), (3.0, 1, "start", format!("FE00E781 {WOLF:08X} p0")),
            (6.0, 1, "spawn", w("FE00E783")), (8.0, 2, "start", format!("FE00E783 {WOLF:08X} p0")),
            (9.0, 1, "spawn", w("FE00E784")), (11.0, 3, "start", format!("FE00E784 {WOLF:08X} p0")),
        ];
        let (s3, d3) = run(&three, &[0xFE00_E781, 0xFE00_E783, 0xFE00_E784]);
        println!("now (a wolf per bot): strokes {s3:?}, deaths {d3:?}");
        assert!(d1.len() == 1 && d1[0].1 < 11.0 && s1[&1] == 0 && s1[&2] > 0 && s1[&3] > 0,
            "before: the one wolf dies to Bjorn and Freya while the host is away, the host never strikes (the drill's FAIL): {s1:?} {d1:?}");
        assert!(d3.len() == 3 && s3.values().all(|&n| n > 0), "now: every wolf dies and every bot strikes, the late host too: {s3:?} {d3:?}");
    }
}

#[cfg(test)]
mod live_at_tests {
    use super::*;

    fn one(rank: i32) -> (BTreeMap<u32, Live>, BTreeMap<(u32, u32), i32>) {
        let live = Live { factions: Some(BTreeMap::from([(0x5000, rank)])), aggression: None, reactions: BTreeMap::new() };
        (BTreeMap::from([(0x14000, live)]), BTreeMap::new())
    }

    /// (round 459) The live map is read again only on a new stamp; a direct `story_live` forgets the stamp.
    #[test]
    fn round459_live_map_read_only_on_a_new_stamp() {
        let mut f = Fights::new(true, Data::default());
        let mut reads = 0;
        for (gen, rank) in [(7, 0), (7, 0), (7, 0), (8, 1), (8, 1)] {
            f.story_live_checked(gen, false, || {
                reads += 1;
                one(rank)
            });
        }
        assert_eq!(reads, 2, "read at stamps 7 and 8 only");
        assert_eq!(f.story_live, one(1).0);
        f.story_live(one(2).0, BTreeMap::new());
        f.story_live_checked(8, false, || {
            reads += 1;
            one(3)
        });
        assert_eq!((reads, f.story_live.clone()), (3, one(3).0), "after a direct story_live the stamp is unknown: read again");
        f.story_live_checked(0, false, || {
            reads += 1;
            one(3)
        });
        f.story_live_checked(0, false, || {
            reads += 1;
            one(3)
        });
        assert_eq!(reads, 5, "stamp 0 (unknown) is always read");
    }

    /// (r775) section-00-mq101-460-470 on build 441 (sim run sim-1216-134506-p2/08b297f8-1): the Stormcloak 0004D368 (MQ101 470 waits
    /// on its death) stood 4 minutes on the cave's ledge at (-1317, -3942, -1339), 16 off the navmesh's edge and 99 above #1 at
    /// (-1308, -4052, -1438), itself 47 off the navmesh: no blow either way. Its combat path was asked with no collision probe, so
    /// every path from or to a point off the navmesh failed (the engine's close-point search, nav::probe, which the Travel
    /// procedure's paths get, was skipped): it walked the straight line into the ledge's lip, and from there no path, no strike
    /// point on the navmesh, no attack. With the probe the same request is a 2173-unit path back onto the navmesh, round and down.
    #[test]
    fn r775_a_foe_off_the_navmesh_above_the_party_walks_round_and_strikes() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        drop(d);
        const KEEP: u32 = 0x0005_DE24;
        const FOE: u32 = 0x0004_D368;
        let (ledge, below) = ([-1317.0f32, -3942.0, -1339.0], [-1308.0f32, -4052.0, -1438.0]);
        let fight = |probe: bool| {
            let mut f = Fights::new(true, Data::installed(Some(&world)));
            f.path_probe = probe;
            f.pose(1, KEEP, below);
            f.pose(2, KEEP, [below[0] + 30.0, below[1] - 20.0, below[2]]);
            f.pose(3, KEEP, [-1484.0, -3547.0, -1429.0]);
            let _ = f.start(FOE, 0x4D366, Some((KEEP, ledge)), Some(1), 1.0, "the 441 run's ledge");
            let (mut hits, mut first_hit, mut lowest) = (0, None, ledge[2]);
            let mut t = 1.0f64;
            while t < 61.0 {
                t += 0.05;
                let n = f.advance(t).iter().filter(|x| matches!(x, Out::All(_, "npchit", s) if s.starts_with("0004D368"))).count();
                if n > 0 && first_hit.is_none() {
                    first_hit = Some(t);
                }
                hits += n;
                let (_, p) = f.pos_of(FOE).unwrap();
                lowest = lowest.min(p[2]);
                if (t * 20.0).round() as i64 % 200 == 0 {
                    println!("probe {probe}, t {t:.0}: {FOE:08X} at ({:.0},{:.0},{:.0}); {hits} blow(s) on the party", p[0], p[1], p[2]);
                }
            }
            println!("probe {probe}: first blow at {first_hit:?}; lowest z {lowest:.0}");
            (hits, lowest)
        };
        let (hits, lowest) = fight(true);
        assert!(hits > 0 && lowest < below[2] + 50.0, "SK_FIGHT_PATH_PROBE: the foe comes down off the ledge and strikes within 60 s: {hits} blow(s), lowest z {lowest:.0}");
        let (hits, lowest) = fight(false);
        assert!(hits == 0 && lowest > ledge[2] - 10.0, "without it (the default), the 441 run's standoff: {hits} blow(s), lowest z {lowest:.0}");
    }

    /// (r1125) The Steps' frost troll 000BFC44 from its placed ledge at (49109, -62591, 22107), its fight on, the party at `party`, for 60 s, with
    /// or without `SK_DROP_LINKS` and `SK_PATH_GOAL_CELL`: (blows on them, where it ends). None: no game data here.
    fn steps_troll(party: [[f32; 3]; 3], links: bool, goal_cell: bool) -> Option<(usize, [f32; 3])> {
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return None;
        }
        const FOE: u32 = 0x000B_FC44;
        DROP_LINKS_SET.set(Some(links));
        sk_sim::nav::route::set_goal_cell(Some(goal_cell));
        let mut f = Fights::new(true, d);
        for (k, p) in party.into_iter().enumerate() {
            f.pose(k as u16 + 1, 0x3C, p);
        }
        let _ = f.start(FOE, 0x23ABB, Some((0x3C, [49109.0, -62591.0, 22107.0])), Some(1), 1.0, "the leg's ledge");
        let (mut hits, mut t) = (0, 1.0f64);
        while t < 61.0 {
            t += 0.05;
            for (k, p) in party.into_iter().enumerate() {
                f.pose(k as u16 + 1, 0x3C, p); // (every pass, as the games send it)
            }
            hits += f.advance(t).iter().filter(|x| matches!(x, Out::All(_, "npchit", s) if s.starts_with("000BFC44"))).count();
            if (t * 20.0).round() as i64 % 40 == 0 {
                let (_, p) = f.pos_of(FOE).unwrap();
                println!("links {links}, goal cell {goal_cell}, t {t:.0}: at ({:.0},{:.0},{:.0}); {hits} blow(s)", p[0], p[1], p[2]);
            }
        }
        DROP_LINKS_SET.set(None);
        sk_sim::nav::route::set_goal_cell(None);
        Some((hits, f.pos_of(FOE).unwrap().1))
    }

    /// (r1125, batch-1229-1213/5da5209e, whole leg 06 on g9) The party on the path 670 under the ledge, where the bots stood (their logs): the
    /// troll comes down to them over the navmesh's link; without the switch it stands at the lip for good, as the games showed it.
    #[test]
    fn r1125_the_steps_troll_comes_down_to_the_party() {
        let party = [[49230.0, -62753.0, 21449.0], [49378.0, -62914.0, 21447.0], [49143.0, -62792.0, 21432.0]];
        let Some((hits, p)) = steps_troll(party, true, true) else { return };
        assert!(hits > 0 && p[2] < 21600.0, "the troll comes down and strikes within 60 s: {hits} blow(s), at {p:?}");
        let (hits, p) = steps_troll(party, true, false).unwrap();
        assert!(hits == 0 && p[2] < 21600.0, "SK_PATH_GOAL_CELL=0: down, and stuck short of a target over the cell's border: {hits} blow(s), at {p:?}");
        let (hits, p) = steps_troll(party, false, true).unwrap();
        assert!(hits == 0 && p[2] > 21900.0, "=0: the leg's stall: {hits} blow(s), at {p:?}");
    }

    /// (r1125, batch-1229-1411/5da5209e, whole leg 05c on g9) The seconds between one foe's blows on a party that stands beside it.
    fn blow_gaps(foe: u32, base: u32, space: u32, at: [f32; 3], swing: bool) -> Option<Vec<f64>> {
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() || sk_sim::races::Races::installed().npcs.is_empty() {
            println!("no cell bank, navmesh or races here: skipped");
            return None;
        }
        sk_sim::ai::npc_swing::set(Some(swing));
        let mut f = Fights::new(true, d);
        let party = |f: &mut Fights| (0..3).for_each(|k| f.pose(k + 1, space, [at[0] + 60.0 * k as f32 - 60.0, at[1] + 90.0, at[2]]));
        party(&mut f);
        let _ = f.start(foe, base, Some((space, at)), Some(1), 1.0, "the leg's foe");
        let (mut blows, mut t) = (Vec::new(), 1.0f64);
        while t < 91.0 {
            t += 0.05;
            party(&mut f);
            let tag = format!("{foe:08X}");
            if f.advance(t).iter().any(|x| matches!(x, Out::All(_, "npchit", s) if s.starts_with(tag.as_str()))) {
                blows.push(t);
            }
        }
        sk_sim::ai::npc_swing::set(None);
        // (a pause to walk or to guard is no cadence)
        Some(blows.windows(2).map(|w| w[1] - w[0]).filter(|g| *g < 4.0).collect())
    }

    /// (r1125) Restless Draugr 00039770 (his pick 00038924) landed a blow every 0.83 s in Ustengrav and draugr 0003977E (0001FDC5) one every
    /// 1.0 to 1.7 s, on the human swing's window; the two put the whole party down twice. Their own clips hold them longer (npc_swings.txt).
    /// Bandit 0001BCD8's race is human: his blows come at the same moments with the switch on and off.
    #[test]
    fn r1125_a_draugr_swings_no_faster_than_its_clips() {
        let pool = [-1238.0f32, -3800.0, -390.0];
        for (foe, base) in [(0x0003_9770u32, 0x0003_8924u32), (0x0003_977E, 0x0001_FDC5)] {
            let Some(old) = blow_gaps(foe, base, 0x0001_52AA, pool, false) else { return };
            let new = blow_gaps(foe, base, 0x0001_52AA, pool, true).unwrap();
            let least = |v: &[f64]| v.iter().copied().fold(f64::MAX, f64::min);
            let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
            let race = sk_sim::races::Races::installed().npcs[&base];
            println!("{foe:08X} race {race:08X}: off {} gaps, least {:.2}, mean {:.2}; on {} gaps, least {:.2}, mean {:.2}", old.len(), least(&old), mean(&old), new.len(), least(&new), mean(&new));
            assert!(old.len() > 10 && new.len() > 10, "{foe:08X} fights in both: {} and {}", old.len(), new.len());
            // (the mean: a bash keeps the human window in both, its clips are not in the table, so a stroke right after one can be 0.6 s on)
            assert!(mean(&old) < 1.3, "=0: the leg's cadence: {:.2}", mean(&old));
            assert!(mean(&new) >= 1.4, "a blow no sooner than its clips allow: {:.2}", mean(&new));
        }
        let man = |on| blow_gaps(0x0003_9770, 0x0001_BCD8, 0x0001_52AA, pool, on).unwrap();
        assert_eq!(man(false), man(true), "a human swings as before");
    }

    /// (r1139) A foe of `base` with the party standing round it for four minutes: (passes on which its guard is up toward one of them, the
    /// least an iron sword's light blow by #1 would take off on any pass, the most). None: no game data here.
    fn guard_watch(base: u32, graph: bool, swing: bool) -> Option<(usize, f32, f32)> {
        use sk_sim::combat::{blow, presets, Kind};
        let world = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok())?;
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() || sk_sim::races::Races::installed().npcs.is_empty() {
            println!("no cell bank, navmesh or races here: skipped");
            return None;
        }
        const FOE: u32 = 0x0003_9770;
        let (space, at) = (0x0001_52AA, [-1238.0f32, -3800.0, -390.0]);
        sk_sim::ai::guard_body::set(Some(graph));
        sk_sim::ai::npc_swing::set(Some(swing));
        let mut f = Fights::new(true, d);
        // (they face it, yaw 0 along +y: a foe guards only from one it stands in front of)
        let party = |f: &mut Fights| (0..3).for_each(|k| f.pose(k + 1, space, [at[0] + 60.0 * k as f32 - 60.0, at[1] - 90.0, at[2]]));
        party(&mut f);
        let _ = f.start(FOE, base, Some((space, at)), Some(1), 1.0, "the suite's foe");
        let sword = presets::preset("player-iron-sword").unwrap();
        let (mut bites, mut raw) = (0, 0);
        let (mut up, mut least, mut most, mut t) = (0, f32::MAX, 0.0f32, 1.0f64);
        while t < 241.0 {
            t += 0.05;
            party(&mut f);
            bites += f.advance(t).iter().filter(|x| matches!(x, Out::All(_, "npchit", _))).count();
            raw += f.arenas.values().flat_map(|a| a.state.ext.combat.fighters.values()).filter(|x| x.blocking).count();
            for p in 1..=3 {
                let Some((stats, blocking, _)) = f.blow_target(FOE, p) else { continue };
                up += blocking as usize;
                let b = blow::Blow { attacker: &sword, attacker_player: true, target: &stats, target_player: false, struck: blow::Struck::Melee(Kind::Light), unseen: false, target_blocking: blocking };
                let dmg = blow::judge(&b, &mut |n| n - 1).damage;
                (least, most) = (least.min(dmg), most.max(dmg));
            }
        }
        sk_sim::ai::guard_body::set(None);
        sk_sim::ai::npc_swing::set(None);
        println!("{base:08X}: {bites} blows on the party, a guard up on {raw} passes");
        Some((up, least, most))
    }

    /// (r1139, 12-29) The coop suite's damage rows on g12a: the server's wolf 00023ABE held a guard, and a player's sword blow on it came off
    /// at 5.3, not 7.7. A wolf's graph has no guard. The old rule let it guard on the human swing window too: the creature swing lengths
    /// (SK_NPC_SWING_LENGTH) leave it free to ask four times as often. A bandit's and a draugr's graphs have one, and they guard as before.
    #[test]
    fn r1139_a_wolf_has_no_guard_and_a_blow_on_it_is_never_blocked() {
        for swing in [false, true] {
            let Some((up, least, most)) = guard_watch(0x0002_3ABE, false, swing) else { return };
            println!("wolf, =0, swing lengths {swing}: guard up on {up} passes, a blow takes {least:.2} to {most:.2}");
            assert!(up > 0 && (least / most - 0.682).abs() < 0.01, "=0: a wolf guards and the blow is a weapon block's: {up}, {least} of {most}");
            let (up, least, most) = guard_watch(0x0002_3ABE, true, swing).unwrap();
            println!("wolf, on, swing lengths {swing}: guard up on {up} passes, a blow takes {least:.2} to {most:.2}");
            assert!(up == 0 && least == most, "a wolf never guards: {up}, {least} to {most}");
        }
        for base in [0x0001_BCD8, 0x0003_8924] {
            let (off, on) = (guard_watch(base, false, true).unwrap(), guard_watch(base, true, true).unwrap());
            println!("{base:08X}: guard up on {} passes", on.0);
            assert!(on.0 > 0 && off == on, "{base:08X} guards as before: {off:?} {on:?}");
        }
    }

    /// (r825, 12-17) section-00-mq101-460-500 on build 449 (lane run sim-1218-005300-p2/b129815f-1; the workbench's stackEK try
    /// t1218-011448 noclock run the same): MQ101 470 at +36 s, then no stage for 216 s. The story's three created Stormcloaks (MQ101
    /// aliases 68, 69, 96; bases 000FE511, 0010A1A3, 000FE512; the server's spawns FE000001-3 at MQ101KeepSoldier1Marker6) came at #1
    /// and #2, who stood on the cave walkway 23-61 units past the navmesh's edge. With no collision probe every combat path to a goal
    /// off the navmesh fails (r775's class), so each foe steered the straight line, off the bridge's side at (-1100, -4032, -1271): two
    /// landed on a wall top (-1194, -3976, -1326) in the party's reach and died, FE000003 on the cave balcony CaveGBalconyCurve01
    /// 000944C6 at (-1194, -4044, -1424), 84 below the party, 25 off the creek's navmesh: no path from there, no blow from the party,
    /// so the pilots' fight never ended and nobody walked on to the 480 box (the noclock run: FE000001 and FE000002 on the same balcony
    /// at (-936, -3916, -1423)). The passing runs fought on the navmesh (the walkway, or the creek at z -1473). r775's
    /// SK_FIGHT_PATH_PROBE (on by default since batch 450; off in 449's lane set) is the engine's close-point search at both ends of the path.
    #[test]
    fn r825_mq101_470_foes_never_strand_below_a_party_past_the_navmesh_edge() {
        let Some(world) = crate::simhost::find_catalog("world.txt").and_then(|p| std::fs::read_to_string(p).ok()) else {
            println!("no catalogue here: skipped");
            return;
        };
        let d = Data::installed(Some(&world));
        if d.bank.is_none() || d.nav.is_none() {
            println!("no cell bank or navmesh here: skipped");
            return;
        }
        drop(d);
        const KEEP: u32 = 0x0005_DE24;
        const BASES: [u32; 3] = [0x000F_E511, 0x0010_A1A3, 0x000F_E512];
        // each foe's (lowest z, final place, blows on the party) after `secs`; the party stands at `early`, from `moved` s at `party`
        let fight = |probe: bool, starts: &[(u32, [f32; 3])], early: [[f32; 3]; 3], moved: f64, party: [[f32; 3]; 3], secs: f64| -> Vec<(f32, [f32; 3], usize)> {
            let mut f = Fights::new(true, Data::installed(Some(&world)));
            f.path_probe = probe;
            for (i, p) in early.iter().enumerate() {
                f.pose(i as u16 + 1, KEEP, *p);
            }
            let ids: Vec<u32> = starts.iter().map(|&(base, at)| f.story_spawn(base, KEEP, at, 1.0, "the 449 run's created foe").0).collect();
            let mut lowest = vec![f32::MAX; ids.len()];
            let mut hits = vec![0usize; ids.len()];
            let mut t = 1.0f64;
            while t < 1.0 + secs {
                t += 0.05;
                if (t - 1.0 - moved).abs() < 0.025 {
                    for (i, p) in party.iter().enumerate() {
                        f.pose(i as u16 + 1, KEEP, *p);
                    }
                }
                let out = f.advance(t);
                for (k, id) in ids.iter().enumerate() {
                    let tag = format!("{id:08X}");
                    hits[k] += out.iter().filter(|x| matches!(x, Out::All(_, "npchit", s) if s.starts_with(tag.as_str()))).count();
                    let (_, p) = f.pos_of(*id).unwrap();
                    lowest[k] = lowest[k].min(p[2]);
                    if (t * 20.0).round() as i64 % 200 == 0 {
                        println!("probe {probe}, t {t:.0}: {id:08X} at ({:.0},{:.0},{:.0}); {} blow(s)", p[0], p[1], p[2], hits[k]);
                    }
                }
            }
            ids.iter().enumerate().map(|(k, id)| (lowest[k], f.pos_of(*id).unwrap().1, hits[k])).collect()
        };
        // a foe is with the party: on its walkway's level (z -1340), within a stroke's reach across of #1 or #2
        let with_party = |p: [f32; 3], party: [[f32; 3]; 3]| party[..2].iter().any(|q| (p[2] - q[2]).abs() < 40.0 && (p[0] - q[0]).hypot(p[1] - q[1]) < 150.0);

        // 1. the end of the lane run: FE000003 on the balcony, #1 and #2 on the walkway's edge above it, #3 (Freya) on a rock
        let end = [[-1265.0f32, -3926.0, -1340.0], [-1263.0, -3925.0, -1340.0], [-1461.0, -3977.0, -1418.0]];
        let balcony = [(BASES[2], [-1194.0f32, -4044.0, -1424.0])];
        let off = fight(false, &balcony, end, 0.0, end, 60.0);
        println!("the balcony, no probe: {off:?}");
        let on = fight(true, &balcony, end, 0.0, end, 60.0);
        println!("the balcony, SK_FIGHT_PATH_PROBE: {on:?}");

        // 2. the cause: the three spawn at the marker while #1 and #2 are on the walkway's navmesh (the lane run's places at +20 s), and
        // from 9 s on they stand past its edge (the run's places from +28 s, when the foes were on the bridge); #3 in the creek
        let early = [[-1290.0f32, -3797.0, -1338.0], [-1301.0, -3788.0, -1338.0], [-1525.0, -3679.0, -1467.0]];
        let at = [[-1211.0f32, -3907.0, -1340.0], [-1227.0, -3913.0, -1341.0], [-1530.0, -3714.0, -1467.0]];
        let marker = [-1073.0f32, -5015.0, -1331.0];
        let three: Vec<(u32, [f32; 3])> = BASES.iter().map(|&b| (b, marker)).collect();
        let off2 = fight(false, &three, early, 9.0, at, 60.0);
        println!("from the marker, no probe: {off2:?}");
        let on2 = fight(true, &three, early, 9.0, at, 60.0);
        println!("from the marker, SK_FIGHT_PATH_PROBE: {on2:?}");
        // The lane run's end state is the server's to keep, probe or not: by the engine's own actor distance (SE 46061, actor_dist_sq: 3D
        // once the gap is half a body) the balcony is 165 from #1, inside the close tree's R, so CheckShouldStop holds it there (1 blow,
        // then none). Once a foe is down there only the party can end it (a player drops the 84 or strikes down; the bare-handed pilots,
        // FIST_REACH 124 across, are held 139-142 across from it by brain_play's fall-edge guard, every stroke "far").
        for (what, r) in [("no probe", &off), ("SK_FIGHT_PATH_PROBE", &on)] {
            assert!(r.iter().all(|&(_, p, _)| !with_party(p, end) && p[2] < -1400.0), "{what}: the 449 run's standoff, the foe stays on the balcony: {r:?}");
        }
        // The probe keeps them out of it: every foe comes along the navmesh to the party's walkway and strikes, none ever below it (where
        // each stands at the end is the close tree's circling and falling back, so only its level is asked).
        assert!(on2.iter().all(|&(lowest, p, hits)| lowest > -1345.0 && (p[2] - at[0][2]).abs() < 40.0 && hits > 0), "SK_FIGHT_PATH_PROBE: every foe comes on the navmesh to the party and strikes, none below its walkway: {on2:?}");
    }

    /// (round 459) SK_PASS_VERIFY: a kept map that no longer matches the story (a writer that kept the stamp) panics.
    #[test]
    #[should_panic(expected = "SK_PASS_VERIFY: tick_fights' live map is stale")]
    fn round459_a_stale_live_map_fails_under_verify() {
        let mut f = Fights::new(true, Data::default());
        f.story_live_checked(7, true, || one(0));
        f.story_live_checked(7, true, || one(0));
        f.story_live_checked(7, true, || one(1));
    }
}
