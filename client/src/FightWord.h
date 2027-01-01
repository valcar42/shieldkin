#pragma once

// Hostility is the server's fight, never one engine's faction flag ([Experimental] ServerFightWord; mq-run round 424, the client half of
// the server's round 422, crime.rs `after_assault`, fights.rs `start_crime`). Pure: std only, no engine types, no logging, so
// client/test/fight_word_test.cpp runs it on any machine (tools/test/test_fight_word.py).
//
// Leg 01's giant fight: each player's stray blow on Farkas was an assault, the `bounty` fact carried the player-enemy bit to the
// striker's game, and StatePipe.cpp ShowBounty set that engine's faction flag. The three Companions were then handed to #2's game
// (the owner's engine runs their packages), which alone began combat on its player from its own flag; on the other two games they
// were calm replicas whose engines refused #2's relayed blows ("not a foe of the party here"). One fight on one screen.
// The rule: a fight between an NPC and a player exists only as the server's (its `group`, a `hostile` or player `target` fact),
// told to every game. No engine begins one from its own state, and none refuses a blow the server's fight allows.

namespace shieldkin::fightword
{
	// The server adopts a real foe's fight within a second of its owner's batch (fights.rs `on_owner_combat`): an engine's own fight
	// on a player is given this long to become the server's before it is stopped (as net Coop.h kOwnFightGrace).
	inline constexpr double kGrace = 3.0;

	// The engine's "player enemy" flag of a crime faction (TESFaction flag bit 3; docs/re/AI.md 19.2: it makes every member's
	// reaction to the player Enemy, nothing else reads it: the guards' arrest greeting is by the crime gold, 20b.5). What the engine
	// is given for a bounty fact whose player-enemy bit is `a_factEnemy`: never set. The bit stays the ledger's.
	inline bool EngineEnemyFlag(bool a_gate, bool a_factEnemy)
	{
		return !a_gate && a_factEnemy;
	}
	// A flag the engine set itself (its own crime code, on a violent crime of our player's: AI.md 20b) is cleared.
	inline bool ClearsEngineEnemy(bool a_gate, bool a_engineFlag)
	{
		return a_gate && a_engineFlag;
	}

	// Whether an NPC is a foe of the player by the game's DATA, the same in every game: the ground on which a game-run NPC's engine
	// begins a fight that the server then adopts (fights.rs `on_owner_combat`; 337 of 497 fight starts on 12-07 were such, a draugr,
	// a bandit, a wolf). An NPC with no crime faction is taken as one (it is not the law's: its hostility is its record's; a story
	// NPC's own fight is OwnFightStop's). One with a crime faction (a guard, a Companion, a townsperson: neutral or friendly by its
	// record) is one only by a war cause (one of its other factions "player enemy" by a script, an Enemy reaction to a faction of the
	// player's) or an Aggression that attacks neutrals (2 very aggressive, 3 frenzied). Never by the crime faction's own "player
	// enemy" flag, a bounty, an angry or attack-on-sight flag, or an assault alarm: those are a crime's, and a crime's fight is the server's.
	inline bool HostileByData(bool a_crimeFaction, bool a_warCause, int a_aggression)
	{
		return !a_crimeFaction || a_warCause || a_aggression >= 2;
	}

	// An NPC whose AI runs in this game (not a replica, not the server's puppet), in combat with a player (ours, or a mate's body):
	// whether that combat may stand. A foe by data (above): always, the server adopts it. Anyone else only with the server's word:
	// its fight with that player, or a party fact (a `hostile` fact, a player `target` fact, a crime of ours still being told).
	inline bool OwnedCombatStands(bool a_gate, bool a_serverFightsOn, bool a_aiHere, bool a_onPlayer, bool a_hostileByData, bool a_serverFight,
		bool a_hostileFact)
	{
		return !a_gate || !a_serverFightsOn || !a_aiHere || !a_onPlayer || a_hostileByData || a_serverFight || a_hostileFact;
	}
	inline bool StopsOwnedCombat(bool a_gate, bool a_serverFightsOn, bool a_aiHere, bool a_onPlayer, bool a_hostileByData, bool a_serverFight,
		bool a_hostileFact, double a_inCombatFor)
	{
		return !OwnedCombatStands(a_gate, a_serverFightsOn, a_aiHere, a_onPlayer, a_hostileByData, a_serverFight, a_hostileFact) &&
		       a_inCombatFor >= kGrace;
	}

	// A blow on an NPC (ours to tell, a mate's relayed one to apply): accepted wherever the server's fight between that NPC and the
	// striker exists, whatever this engine's copy thinks of it; else by the older party's-word rule (`a_otherwise`: Coop.h HitSyncFoe).
	inline bool BlowAccepted(bool a_gate, bool a_serverFightWithStriker, bool a_otherwise)
	{
		return (a_gate && a_serverFightWithStriker) || a_otherwise;
	}
	// (the same on a replica and on the owner's copy: where the AI runs is named so a caller cannot make it matter)
	inline bool BlowAcceptedOn(bool a_gate, bool /*a_aiHere*/, bool a_serverFightWithStriker, bool a_otherwise)
	{
		return BlowAccepted(a_gate, a_serverFightWithStriker, a_otherwise);
	}
}
