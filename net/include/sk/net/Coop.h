#pragma once

// Co-op combat and world (docs/design/coop-combat.md; the rules are the server's, server-rs/src/coop.rs): the wire
// formats of its ModEvents and the game's side of the exactly-once give, engine-free so the game, the test bot and the
// unit tests share one. Everything is a line of text in a ModEvent of namespace kNs.

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <iterator>
#include <map>
#include <optional>
#include <set>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

namespace sk::net::coop
{
	inline constexpr std::string_view kNs = "shieldkin.coop";

	// The Story Guardian (client/src/Story.cpp) undoes a player's kill of an actor a running quest's Ref alias holds. Not a foe of the
	// party that no alias marks essential or protected: the engine protects a quest's actor only by those alias flags (BGSBaseAlias FNAM
	// 0x40 / 0x400), so a quest that needs its foe alive says so, and one that needs it dead (MQ103's BleakFallsBoss 0009BCD6, flags
	// allow_dead; MQ104's dragon 0005A6CA, reserves + quest_object) does not. batch-1112-0417: the Sanctum boss died and was raised again
	// in all three games, twice, and the bots went back to fighting him; MQ103 never reached 180.
	inline bool GuardianUndoes(bool a_critical, bool a_byPlayer, bool a_foe, bool a_aliasProtects)
	{
		return a_critical && a_byPlayer && (!a_foe || a_aliasProtects);
	}

	// Why one game's engine calls an NPC hostile to its player, cause by cause (docs/re/AI.md 19.2, `Actor::GetFactionReaction`
	// 0x1405FF8E0 and its core 0x1405FF970; 19.3, the aggression table): each bit is one cause the engine reads, and whose state it is.
	// One game's own (a save's per-actor or per-player state no other game has, and no event ever told the server):
	//   kWhyAngry          the actor's kAngryWithPlayer (+0x1FC.11): the core's "A attacks the player on sight" makes the reaction Enemy
	//   kWhyAttackOnSight  the actor's kAttackOnSight (+0x1FC.15)
	//   kWhyCombat         in combat with a player (its combat target is our player or a player's body): GetHostileToActor's first test
	//   kWhyRelation       the relationship rank of its base with the player's below Foe (iRelationshipFoeValue -200): Enemy, Archnemesis
	//   kWhyPlayerCrime    our player's crime state with its crime faction (a bounty, the faction's "player enemy" flag) with no bounty fact
	//                      of the campaign's behind it: the save's own (measured, batch-1120-1324: the host's save had CrimeFactionWhiterun
	//                      player-enemy and a violent bounty of 40 for Clara, the other saves none; Alvor, Hod, Gerdur, Faendal fought the host)
	// The party's (the same in every game: faction state the quest scripts the server runs set, or the player's own bounty):
	//   kWhyCrimeEnemy     its crime faction is "player enemy" (TESFaction flag bit 3), with our bounty there the campaign's fact
	//   kWhyFactionEnemy   one of its factions is "player enemy"
	//   kWhyReaction       one of its factions' XNAM reactions is Enemy to one of the player's factions (Helgen's Imperials on Ralof's side)
	//   kWhyBounty         our bounty with its crime faction, the campaign's fact, is at attack on sight (iAttackOnSightViolent / NonViolent)
	enum HostileWhy : std::uint32_t
	{
		kWhyAngry = 1u << 0,
		kWhyAttackOnSight = 1u << 1,
		kWhyCombat = 1u << 2,
		kWhyRelation = 1u << 3,
		kWhyCrimeEnemy = 1u << 4,
		kWhyFactionEnemy = 1u << 5,
		kWhyReaction = 1u << 6,
		kWhyBounty = 1u << 7,
		kWhyPlayerCrime = 1u << 8,
	};
	inline constexpr std::uint32_t kWhyOneGame = kWhyAngry | kWhyAttackOnSight | kWhyCombat | kWhyRelation | kWhyPlayerCrime;
	inline constexpr std::uint32_t kWhyShared = kWhyCrimeEnemy | kWhyFactionEnemy | kWhyReaction | kWhyBounty;

	// Who is a foe of the party, the party's word, not one game's engine (the Guardian's `foe`, the eyes' `hostile`, the senses' fight
	// file the pilot's combat brain reads). A foe the server fights the party with is one (fights::Fighting / InGroup). An NPC with a crime
	// faction (a villager, a merchant, a guard, a soldier) is one only for a cause every game shares: a party fact (the `hostile` fact of
	// a crime, a player `target` fact) or a shared cause above (its factions' state, our bounty). A cause only this game has (`a_why` &
	// kWhyOneGame: a save's angry flag, its own fight, a relationship one save changed) is not: CalmUnfactedHostility puts that game
	// right. Anything else (a wolf, a bandit, a draugr) is a foe when this engine says so.
	// batch-1120-0542 / -0655 / -1115 leg 1: Riverwood (Alvor, Hod, Faendal, Gerdur, Frodnar) hostile to the host's player in the host's
	// game only, from the moment it loaded them; its combat brain killed Hod and the Guardian let him stay dead as "a foe of the party".
	inline bool PartyFoe(bool a_serverFights, bool a_hostileHere, bool a_crimeFaction, bool a_partyFact, std::uint32_t a_why)
	{
		return a_serverFights || (a_hostileHere && (!a_crimeFaction || a_partyFact || (a_why & kWhyShared) != 0));
	}

	// ([Experimental] HitPartyWord; mq-run round 104) Whether our player's blow is told to the server (HitSync, Coop.cpp IsPartyFoe), and
	// a mate's relayed blow applied here: the party's word (PartyFoe above, StatePipe.cpp statepipe::PartyFoe), so a foe the server
	// fights the party with is told whatever its crime faction. mqrun-05-mq105 (1795945819981): a Hunter 0010190C (base 00101909, crime
	// faction 000522B6, a party fact and a server fight) fought all three players for minutes; the old rule (hostile or a server fight,
	// and no crime faction) called it neutral, so no game told a blow, while Harm.cpp, a server puppet, withheld each lethal one ("the
	// death is the server's"): health 3.8 / 4.4 / 4.9 on the three screens, the server's untouched, nobody's death. Off: the old rule.
	inline bool HitSyncFoe(bool a_gate, bool a_serverFights, bool a_hostileHere, bool a_crimeFaction, bool a_ownFightOnly, bool a_partyWord)
	{
		if (!a_gate) {
			return (a_hostileHere || a_serverFights) && !a_crimeFaction && !a_ownFightOnly;
		}
		return a_serverFights || (a_partyWord && !a_ownFightOnly);
	}

	// ([Experimental] OwnFightStop; mq-run round 87) A story NPC's fight with the party is the server's to decide, never one engine's. A
	// story-held NPC (a running quest's Ref alias holds it) with no crime faction (TownCalm's rules above cover those), that is not a foe
	// the server fights the party with, with no party fact and no shared cause, is hostile to our player in this game alone: its own fight
	// (kWhyCombat), an angry flag, a relationship one save has. It is no foe of the party here (PartyFoe), and in the game that runs its AI
	// that fight on a player or a player's body is stopped once it has lasted kOwnFightGrace (the server takes a real foe's fight within a
	// second of the owner's batch: fights.rs on_owner_combat), and told to the server as an observation (`own`). Leg 11 (79136729,
	// batch-1128-2103): MQ206's Paarthurnax 0003C57D, the host's (#2) NPC, fought in the host's engine from 21:19:56 with no blow on him
	// first (every game's `harm:` counters unchanged), breathed on the host's player and killed Bjorn's and Freya's bodies there; the
	// other games' copies were at peace, so their engines refused the host's relayed blows ("not a foe of the party here").
	inline constexpr double kOwnFightGrace = 3.0;
	inline bool StoryOwnFight(bool a_storyHeld, bool a_crimeFaction, bool a_serverFights, bool a_partyFact, std::uint32_t a_why)
	{
		return a_storyHeld && !a_crimeFaction && !a_serverFights && !a_partyFact && (a_why & kWhyShared) == 0;
	}
	inline bool StopsOwnFight(bool a_gate, bool a_serverFightsOn, bool a_aiHere, bool a_onParty, bool a_ownFight, double a_inCombatFor)
	{
		return a_gate && a_serverFightsOn && a_aiHere && a_onParty && a_ownFight && a_inCombatFor >= kOwnFightGrace;
	}

	// A war foe: hostile by its factions' own state, the same in every game (Helgen's Imperials on Ralof's side, a hold at war): the
	// quest's or the world's fight, never a crime's.
	inline constexpr std::uint32_t kWhyWar = kWhyFactionEnemy | kWhyReaction;
	// A fight the party's crime (or one save's own anger) began: the angry flags, its fight on a player, our crime state with its faction.
	inline constexpr std::uint32_t kWhyCrimeFight = kWhyAngry | kWhyAttackOnSight | kWhyCombat | kWhyCrimeEnemy | kWhyBounty | kWhyPlayerCrime;

	// A story NPC is never lost (never-remove-story-npcs; the server's statepipe.rs `story_keeps` is the same rule): a story-critical
	// actor (a running quest's alias holds it) with a crime faction (a villager, a guard, a merchant: its fight with the party is a crime's,
	// never the quest's), not a war foe, killed by anyone but the world (`a_worldKiller`: an NPC with no crime faction, a dragon, a wolf, a
	// bandit: the story kills its own, as Helgen's dragon does). It is put back up whatever the party did to it, a foe of the party or not.
	// batch-1120-1949 leg 1: Gerdur, killed in the fight the host's violent bounty began, stayed dead as "a foe of the party".
	// The server is the only authority (docs/design/npc-authority.md): a game's Story Guardian never restores, stands up or
	// re-animates an actor the server says is dead (its NPC stream's dead flag) or holds down (its corpse or knock-down body stream
	// here, BrawlBodies Owns). Round 4's capture (batch-1122-1223/17767c2b-1, review-ragdoll-kill, Bjorn and Freya): each local
	// re-kill under the server's corpse stream fired a death here, the Guardian put Orgnar back up 25-30 ms later, the engine let go
	// of its token knock-down (state 1 -> 0) and he stood alive for 0.9-1.0 s until the next token knock-down, twice, while the host
	// drew him lying. Whether a story NPC is kept is the server's rule (fights.rs kept/keep_down); a game restores only what the
	// server has not decided.
	inline bool GuardianRestores(bool a_guardianWould, bool a_serverDead, bool a_serverHoldsBody)
	{
		return a_guardianWould && !a_serverDead && !a_serverHoldsBody;
	}

	inline bool StoryKeeps(bool a_critical, bool a_crimeFaction, std::uint32_t a_why, bool a_worldKiller)
	{
		return a_critical && a_crimeFaction && (a_why & kWhyWar) == 0 && !a_worldKiller;
	}

	// (every game, each copy, each 5 s scan) such an NPC in a crime's fight with the party goes down instead of dying: the actor's own
	// essential bit (Actor +0x1FC bit 18, what an essential alias sets), so the engine's bleedout and recovery run and no death ever
	// happens on any screen. Kept until no running quest holds it. Not for an NPC at peace (the story's own kills, Lokir's archers, stay
	// the engine's) nor a war foe.
	inline bool KeepDown(bool a_critical, bool a_crimeFaction, std::uint32_t a_why)
	{
		return a_critical && a_crimeFaction && (a_why & kWhyWar) == 0 && (a_why & kWhyCrimeFight) != 0;
	}

	// (every game, a copy whose AI is not this game's: a replica of another game's NPC, or the server's puppet) a crime-faction NPC that is
	// not a guard, hostile to our player here, with no party fact (no `hostile` or player `target` fact, no crime of ours this game is still
	// telling) and not the server's fight, is put right even for our own campaign bounty with its faction (kWhyCrimeEnemy, kWhyBounty).
	// That bounty is our player's, a fact in our own character scope: this engine applies it to our player alone, never to another game's
	// player, so the other games' copies of the same NPC stay at peace and the hostility would be on this screen only. An NPC's hostility
	// is its authority's (docs/design/npc-authority.md): the witnesses' `hostile` facts (the thief's anger) or the server's fight. A war's
	// causes (its factions' state, their reactions: kWhyWar) are the same in every game and stay. mq-run round 57, leg 7 (bfe45c7b,
	// batch-1127-0128): Delphine, the host's NPC, hostile to Freya in Freya's game only through CrimeFactionWhiterun (Freya's own violent 40
	// of the session, player-enemy), so Freya's bot held off a conversation the other two games showed at peace.
	inline bool CalmReplicaHostility(bool a_serverFights, bool a_crimeFaction, bool a_guard, std::uint32_t a_why, bool a_partyFact, bool a_crimePending)
	{
		return !a_serverFights && a_crimeFaction && !a_guard && (a_why & (kWhyOneGame | kWhyCrimeEnemy | kWhyBounty)) != 0 &&
		       (a_why & kWhyWar) == 0 && !a_partyFact && !a_crimePending;
	}

	// (every game, a guard's copy) whether our campaign bounty with the guard's crime faction makes it our foe here. On the copy whose AI
	// runs here, yes: its engine is the guard's authority, and what it does is streamed to every other game (the guards' business). On a
	// copy whose AI is elsewhere (a replica, the server's puppet), no, with ReplicaGuardCalm: the bounty is our player's, a fact in our own
	// character scope that the guard's owner's engine never applies to our body, so its copy there and in every other game is at peace
	// and the hostility (the guard drawing on us, the crime forcegreet) would be on this screen only (mq-run round 58, the gap round 57
	// left: npc-authority.md, crime anger is the thief's, an NPC the same on every screen). A witness's `hostile` fact or the server's
	// fight still makes it a foe on every screen; an arrest by a guard owned elsewhere needs its owner to know our bounty (open item).
	inline bool BountyMakesGuardFoe(bool a_guard, bool a_bounty, bool a_elsewhere, bool a_replicaGuardCalm)
	{
		return a_guard && a_bounty && !(a_elsewhere && a_replicaGuardCalm);
	}

	// (every game, each copy of the NPC: the owner's and the replicas') a crime-faction NPC hostile to a player here for a cause only this
	// game has, with no party fact for it (no `hostile` or player `target` fact, no crime of ours this game is still telling) and no shared
	// cause, and not the server's fight: that game's state is put right (the angry and attack-on-sight flags cleared, its fight on a
	// player stopped), so its hostility exists only where the party has it (the tenet: the same on every screen).
	inline bool CalmUnfactedHostility(bool a_serverFights, bool a_crimeFaction, std::uint32_t a_why, bool a_partyFact, bool a_crimePending)
	{
		return !a_serverFights && a_crimeFaction && (a_why & kWhyOneGame) != 0 && (a_why & kWhyShared) == 0 && !a_partyFact && !a_crimePending;
	}

	// The engine's deferred kill (SkyrimVR 1.4.15): an actor whose flyState leaves 0 starts one (Actor::SetFlyState 0x1406110F0 ->
	// 0x140631130, HighProcessData +0x2F8 = 1, flag +0x332 = 0); Actor::Kill (0x14060C340) on it only counts the kill (0x140631190 /
	// 0x140631150) and returns; the death happens when it lands (flyState back to 0 -> 0x140631170 -> 0x14068B5D0: a count above 1 kills).
	// A puppet held in the air by its stream never lands, so a death the server decided never shows (batch-1112-0242: Mirmulnir dead on the
	// server, 'killed here ... dead now: false' in every game, 832 up). After a kill that did not take on a flyer: end the flight's
	// deferral (flag 0) and the engine's own death runs. (A script's StartDeferredKill uses flag 1 and is left alone.)
	inline bool EndFlightDeferral(bool a_deadAfterKill, int a_flyState)
	{
		return !a_deadAfterKill && a_flyState != 0;
	}

	// An event to send the server (ModEvent name + payload).
	struct Say
	{
		std::string name, payload;
	};

	inline std::vector<std::string> Words(std::string_view a_s)
	{
		std::vector<std::string> out;
		std::istringstream       in{ std::string(a_s) };
		for (std::string w; in >> w;) {
			out.push_back(w);
		}
		return out;
	}

	inline std::uint32_t Hex(const std::string& a_s)
	{
		char*      end = nullptr;
		const auto v = std::strtoul(a_s.c_str(), &end, 16);
		return end && *end == '\0' ? static_cast<std::uint32_t>(v) : 0u;
	}

	// --- enemy scaling ("scale <n> <health> <damage> [<gold>]", from the server; <gold> is the party gold scale, absent from older servers) -----------------------------------------------

	struct Scale
	{
		int   n{ 1 };
		float health{ 1.0f }, damage{ 1.0f };
		float gold{ 1.0f };  // the share of its money income a player keeps (1 alone; the server says 0.75 with two or more)
	};

	inline std::optional<Scale> ParseScale(std::string_view a_payload)
	{
		Scale      s;
		const auto w = Words(a_payload);
		if (w.size() != 3 && w.size() != 4) {
			return std::nullopt;
		}
		s.n = std::atoi(w[0].c_str());
		s.health = static_cast<float>(std::atof(w[1].c_str()));
		s.damage = static_cast<float>(std::atof(w[2].c_str()));
		if (w.size() == 4) {
			s.gold = static_cast<float>(std::atof(w[3].c_str()));
			if (!(s.gold >= 0.0f && s.gold <= 1.0f)) {
				return std::nullopt;  // (a garbled factor mustn't pay a player more than they earned)
			}
		}
		if (s.n < 1 || !(s.health >= 1.0f && s.health <= 10.0f) || !(s.damage >= 1.0f && s.damage <= 10.0f)) {
			return std::nullopt;  // (the server never scales an enemy down; a garbled line mustn't make one a god)
		}
		return s;
	}

	// The party gold share (docs/design/loot.md): of a gain of money the player keeps gain x factor, rounded with a carried fraction so that small
	// amounts are fair over time (four 1-coin gains at 0.75 keep 0,1,1,1). Never negative, never more than the gain.
	struct GoldShare
	{
		double carry{ 0.0 };

		int Kept(int a_gain, double a_factor)
		{
			if (a_gain <= 0) {
				return 0;
			}
			if (!(a_factor < 1.0)) {
				return a_gain;  // (alone, or no share asked)
			}
			const double exact = static_cast<double>(a_gain) * (a_factor > 0.0 ? a_factor : 0.0) + carry;
			int          k = static_cast<int>(std::floor(exact + 1e-4));
			k = k < 0 ? 0 : (k > a_gain ? a_gain : k);
			carry = exact - k;
			carry = carry < 0.0 ? 0.0 : (carry > 1.0 ? 1.0 : carry);
			return k;
		}
	};

	// What to add to an enemy's health so that its maximum goes from base x oldMult to base x newMult.
	inline float HealthDelta(float a_base, float a_oldMult, float a_newMult)
	{
		return a_base * (a_newMult - a_oldMult);
	}

	// --- skill experience -------------------------------------------------------------------------------------------

	struct SkillSample
	{
		float level{}, xp{}, threshold{};  // the skill's level, the experience towards the next, what the next takes
	};

	// What the skill gained between two samples (experience points, as Game.AdvanceSkill takes them). Taking a level in
	// between (the threshold of the old level, less what was there, plus what is there now); a fall that isn't a level
	// (a loaded save, a reset) gains nothing.
	inline float XpGain(const SkillSample& a_before, const SkillSample& a_after)
	{
		if (a_after.level == a_before.level) {
			return a_after.xp > a_before.xp ? a_after.xp - a_before.xp : 0.0f;
		}
		if (a_after.level == a_before.level + 1.0f) {
			return (a_before.threshold - a_before.xp) + a_after.xp;
		}
		return 0.0f;
	}

	// --- kill credit ------------------------------------------------------------------------------------------------

	inline std::string KillPayload(std::uint32_t a_victim, std::uint32_t a_base, int a_level, bool a_quest, std::string_view a_skill, float a_xp)
	{
		char buf[160];
		std::snprintf(buf, sizeof buf, "%08X %08X %d %d %s %.1f", a_victim, a_base, a_level, a_quest ? 1 : 0, a_skill.empty() ? "-" : std::string(a_skill).c_str(), a_xp);
		return buf;
	}

	// Who a foe's death counts for when its killer is not the player (an NPC, a script, the environment, a fall): the player
	// credits the death if they damaged the foe within the last kAssistWindow seconds, as the game's own XP/assist logic and
	// MMO conventions do. The server still credits one kill per victim (coop.rs); this only decides whether this game reports.
	inline constexpr double kAssistWindow = 20.0;

	class DamageLedger
	{
	public:
		void Note(std::uint32_t a_victim, double a_now) { at_[a_victim] = a_now; }

		// Did we damage it within the window (a_now - kAssistWindow, a_now]? Old entries are dropped as they are looked at.
		bool Recent(std::uint32_t a_victim, double a_now, double a_window = kAssistWindow)
		{
			const auto it = at_.find(a_victim);
			if (it == at_.end()) {
				return false;
			}
			if (a_now - it->second > a_window) {
				at_.erase(it);
				return false;
			}
			return true;
		}

		// Forget the entries older than the window (called now and then so a long session does not grow it).
		void Sweep(double a_now, double a_window = kAssistWindow)
		{
			for (auto it = at_.begin(); it != at_.end();) {
				it = (a_now - it->second > a_window) ? at_.erase(it) : std::next(it);
			}
		}

		std::size_t Size() const { return at_.size(); }

	private:
		std::map<std::uint32_t, double> at_;
	};

	// The game's rule for a death it sees: report it as our kill if the killer is ours (our player, their summon or follower)
	// or we damaged the victim recently, and the victim was a foe (hostile to us, or in combat).
	inline bool CreditsUs(bool a_killerIsOurs, bool a_damagedRecently, bool a_foe)
	{
		return a_foe && (a_killerIsOurs || a_damagedRecently);
	}

	// The name a game shows for a player the server names by id (`killed`, `respawn`, the HUD): the same name in every game. A game's table of
	// names holds the OTHER players only, so its own id is its own player's name, never "#2" (death-race, batch-1109-0529: Freya's own game
	// logged "coop: #2 killed 000F8244" where the others logged "Freya killed": one_credit failed on the name alone).
	inline std::string PlayerName(std::uint16_t a_id, std::uint16_t a_myId, std::string_view a_myName, std::string_view a_known)
	{
		if (!a_known.empty()) {
			return std::string(a_known);
		}
		if (a_id != 0 && a_id == a_myId && !a_myName.empty()) {
			return std::string(a_myName);
		}
		return "#" + std::to_string(a_id);
	}

	struct Killed
	{
		std::uint32_t victim{}, base{};
		std::uint16_t by{};
		int           level{};
		bool          quest{};
		std::string   skill;  // "-": none
		int           share{};  // experience points the party's other players are owed
	};

	inline std::optional<Killed> ParseKilled(std::string_view a_payload)
	{
		const auto w = Words(a_payload);
		if (w.size() != 7) {
			return std::nullopt;
		}
		Killed k;
		k.victim = Hex(w[0]);
		k.by = static_cast<std::uint16_t>(std::atoi(w[1].c_str()));
		k.base = Hex(w[2]);
		k.level = std::atoi(w[3].c_str());
		k.quest = w[4] == "1";
		k.skill = w[5];
		k.share = std::atoi(w[6].c_str());
		return k.victim ? std::optional<Killed>(k) : std::nullopt;
	}

	// --- respawn ("respawn <door|player|here> <arrival door|id> <door used|0> <hp>") -------------------------------------

	struct Respawn
	{
		std::string   kind;  // door | player | here | spot
		std::uint32_t form{};  // door: the door the party arrived by (the far side of the load door used); player, spot: the mate's session id
		std::uint32_t via{};   // door: the load door the party went through (its teleport data says where one is put); spot: a load door in
		                       // the spot's space to MoveTo by when it is another space than ours (0: none, the spot is in ours)
		float         hp{ 0.4f };
		// spot (mq-run round 110, server respawnspot.rs): where the server checked the ground beside the mate, in `space`
		std::uint32_t space{};
		float         x{}, y{}, z{};
	};

	inline std::optional<Respawn> ParseRespawn(std::string_view a_payload)
	{
		const auto w = Words(a_payload);
		if (w.size() == 8 && w[0] == "spot") {
			// spot <mate> <space> <x> <y> <z> <anchor door> <hp>
			Respawn r;
			r.kind = w[0];
			r.form = static_cast<std::uint32_t>(std::strtoul(w[1].c_str(), nullptr, 10));
			r.space = Hex(w[2]);
			r.x = static_cast<float>(std::atof(w[3].c_str()));
			r.y = static_cast<float>(std::atof(w[4].c_str()));
			r.z = static_cast<float>(std::atof(w[5].c_str()));
			r.via = Hex(w[6]);
			r.hp = static_cast<float>(std::atof(w[7].c_str()));
			if (r.hp <= 0.0f || r.hp > 1.0f) {
				r.hp = 0.4f;
			}
			if (!r.space || !std::isfinite(r.x) || !std::isfinite(r.y) || !std::isfinite(r.z)) {
				return std::nullopt;
			}
			return r;
		}
		if (w.size() != 4 || (w[0] != "door" && w[0] != "player" && w[0] != "here")) {
			return std::nullopt;
		}
		Respawn r;
		r.kind = w[0];
		r.form = w[0] == "door" ? Hex(w[1]) : static_cast<std::uint32_t>(std::strtoul(w[1].c_str(), nullptr, 10));
		r.via = w[0] == "door" ? Hex(w[2]) : 0;
		r.hp = static_cast<float>(std::atof(w[3].c_str()));
		if (r.hp <= 0.0f || r.hp > 1.0f) {
			r.hp = 0.4f;
		}
		return r;
	}

	// --- give: the game's side of the economy service's escrow (docs/design/economy.md; server-rs/src/econ.rs) ----------

	inline constexpr std::string_view kEconNs = "shieldkin.econ";
	inline constexpr std::uint32_t    kGoldForm = 0x0000000F;

	// "gold" or "form:<8 hex>" <-> a form id (gold is the form 0xF).
	inline std::optional<std::uint32_t> AssetForm(std::string_view a_asset)
	{
		if (a_asset == "gold") {
			return kGoldForm;
		}
		if (a_asset.size() == 13 && a_asset.substr(0, 5) == "form:") {
			const auto f = Hex(std::string(a_asset.substr(5)));
			return f ? std::optional<std::uint32_t>(f) : std::nullopt;
		}
		return std::nullopt;
	}

	inline std::string AssetText(std::uint32_t a_form)
	{
		if (a_form == kGoldForm) {
			return "gold";
		}
		char buf[24];
		std::snprintf(buf, sizeof buf, "form:%08X", a_form);
		return buf;
	}

	// A quest object carries the quest aliases it fills (docs/design/coop-combat.md "Quest objects"): "q:<quest hex>/<alias id>,..." in
	// the give and in every delivery, so the receiving game can point its own alias at its own copy of the item.
	struct AliasRef
	{
		std::uint32_t quest{};
		std::uint32_t alias{};
		bool operator==(const AliasRef&) const = default;
	};

	inline std::string MetaText(const std::vector<AliasRef>& a_aliases)
	{
		std::string out;
		for (const auto& a : a_aliases) {
			char buf[40];
			std::snprintf(buf, sizeof buf, "%sq:%08X/%u", out.empty() ? "" : ",", a.quest, a.alias);
			out += buf;
		}
		return out;
	}

	inline std::vector<AliasRef> ParseMeta(std::string_view a_meta)
	{
		std::vector<AliasRef> out;
		std::string           s(a_meta);
		for (std::size_t at = 0; at < s.size();) {
			auto comma = s.find(',', at);
			if (comma == std::string::npos) {
				comma = s.size();
			}
			const auto item = s.substr(at, comma - at);
			at = comma + 1;
			const auto slash = item.find('/');
			if (item.rfind("q:", 0) != 0 || slash == std::string::npos || slash != 10) {
				return {};  // (one bad entry spoils the claim: nothing is pointed anywhere)
			}
			const auto q = Hex(item.substr(2, 8));
			char*      end = nullptr;
			const auto a = std::strtoul(item.c_str() + slash + 1, &end, 10);
			if (!q || !end || end == item.c_str() + slash + 1 || *end != '\0' || out.size() >= 8) {
				return {};
			}
			out.push_back({ q, static_cast<std::uint32_t>(a) });
		}
		return out;
	}

	// The giver's game removes an item only when the server says `take`, and the receiver's adds it only when the server
	// says `deliver` (or `return`), each once per operation id: a repeat answers again and changes nothing. What this game has
	// applied is the set of tokens `t:<op>` (removed), `d:<op>` (added), `r:<op>` (returned), which the game keeps IN THE SAVE
	// (an SKSE co-save) beside the inventory it describes, and reports on every load (`Loaded`), so that loading a save from
	// before a give cannot keep what the giver gave or lose what the receiver was given: the server replays what the save lacks.
	class Transfers
	{
	public:
		struct Hooks
		{
			std::function<int(std::uint32_t)>       count;  // how many of an item the player has to give (not worn, not a quest item)
			std::function<void(std::uint32_t, int)> remove;
			std::function<void(std::uint32_t, int, const std::vector<AliasRef>&)> add;  // (a quest object: the aliases to point at the copy)
			std::function<bool()>                   busy;   // a menu or dialogue is up: nothing is taken or added now (the server asks again)
		};

		Transfers(std::string a_pid, Hooks a_hooks) :
			_pid(std::move(a_pid)), _hooks(std::move(a_hooks)) {}

		// The save just loaded (or the game just started): the tokens it has applied.
		void Restore(std::set<std::string> a_applied) { _applied = std::move(a_applied); }
		const std::set<std::string>& Applied() const { return _applied; }

		Say Tick() const { return { "tick", _pid }; }

		// After a load: tell the server what this save has applied.
		Say Loaded() const
		{
			std::string p = _pid;
			for (const auto& a : _applied) {
				p += ' ' + a;
			}
			return { "loaded", p };
		}

		// The ask: "give <pid> <req> <to pid> <asset> <qty> [meta]".
		Say Ask(const std::string& a_req, const std::string& a_toPid, std::uint32_t a_form, int a_qty, const std::vector<AliasRef>& a_aliases = {}) const
		{
			return { "give", _pid + ' ' + a_req + ' ' + a_toPid + ' ' + AssetText(a_form) + ' ' + std::to_string(a_qty) + (a_aliases.empty() ? "" : ' ' + MetaText(a_aliases)) };
		}

		// A server event (take, deliver, return, refused, done); what to send back. `a_note` is told the HUD line.
		std::vector<Say> OnServer(std::string_view a_name, std::string_view a_payload, std::string* a_note = nullptr)
		{
			const auto       w = Words(a_payload);
			std::vector<Say> out;
			auto             say = [&](const char* a_n, const std::string& a_op, const std::string& a_more = {}) {
                out.push_back({ a_n, _pid + " " + a_op + (a_more.empty() ? "" : " " + a_more) });
			};
			auto note = [&](const std::string& a_t) {
				if (a_note) {
					*a_note = a_t;
				}
			};
			if ((a_name == "take" || a_name == "deliver" || a_name == "return") && _hooks.busy && _hooks.busy()) {
				return out;  // not now (a dialogue or a menu where a quest may be reading the inventory): unanswered, so the server sends it again
			}
			if (a_name == "take" && w.size() == 3) {
				const auto form = AssetForm(w[1]);
				const int  n = std::atoi(w[2].c_str());
				if (_applied.contains("t:" + w[0])) {
					say("taken", w[0]);
				} else if (!form || n <= 0 || _hooks.count(*form) < n) {
					say("refuse", w[0], "lack");
					note("You don't have that to give.");
				} else {
					_hooks.remove(*form, n);
					_applied.insert("t:" + w[0]);
					say("taken", w[0]);
				}
			} else if ((a_name == "deliver" && (w.size() == 4 || w.size() == 5)) || (a_name == "return" && (w.size() == 3 || w.size() == 4))) {
				const auto form = AssetForm(w[1]);
				const int  n = std::atoi(w[2].c_str());
				const auto key = std::string(a_name == "deliver" ? "d:" : "r:") + w[0];
				if (!_applied.contains(key)) {
					if (!form || n <= 0) {
						return out;
					}
					_applied.insert(key);
					_hooks.add(*form, n, ParseMeta(w.size() > (a_name == "deliver" ? 4u : 3u) ? w.back() : std::string_view{}));
					note(a_name == "deliver" ? "You were given " + std::to_string(n) + "." : "Your give was cancelled: " + std::to_string(n) + " returned.");
				}
				say("ack", w[0]);
			} else if (a_name == "refused" && w.size() >= 2) {
				note("Not given (" + w[1] + ").");
			} else if (a_name == "done" && !w.empty()) {
				note("Given.");
			}
			return out;
		}

		const std::string& Pid() const { return _pid; }

	private:
		std::string           _pid;
		Hooks                 _hooks;
		std::set<std::string> _applied;
	};
}
