#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::dm
{
	// DM Lite (PLAN 6.10a, docs/design/dm-lite.md): the God / Dungeon-Master seat's powers, ordered by the server and carried
	// out here. Only the DM seat (the campaign owner, or the configured DM player) can issue anything: the server refuses every
	// other player, so this file never decides who may. Each power is a request to the server ("do"), which journals it in the
	// campaign ledger and orders every game to apply it ("apply"); undo is a "revert" to every game. The games:
	//   - summon: the DM's game places the actors with the networked spawns (Spawns.cpp, kSpawn), tells the server which NetIds
	//     the entry made ("bind"), and the other games place the same actors from the spawn messages;
	//   - kill / rise: every game does it to its copy of the actor (a NetId, or a world actor by form id);
	//   - portal: a pair of linked endpoints (effect mesh + trigger); walking into one moves the player to the other;
	//   - camp: a prefab kit (client/kits/*.json) placed piece by piece, ground-snapped by the DM's game before it asks.
	// [DM] in ShieldKin.ini: Enabled (0/1), PortalFx (hex base object), PortalRadius, KitDir, EnemyAggro, DieWord, RiseWord.

	void Update();  // per frame (game thread)

	// Network thread: a ModEvent came in (anything not shieldkin.dm is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// Dev: "!dm summon <ally|enemy> <name|hex> [n]", "!dm kill|rise [target]", "!dm portal [name]" (twice: A, then B),
	// "!dm camp <kit> [force]", "!dm undo [id]", "!dm list", "!dm say <phrase>". True if it was a "!dm" command.
	bool Command(const std::string& a_cmd);

	// The seam for speech (PLAN 6.22): a transcribed phrase ("die", "rise", "summon three bandits"); the same actions as the
	// commands, for the DM's pointer target. True if it was one.
	bool OnPhrase(const std::string& a_text);

	std::string Summary();
}
