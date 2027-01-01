#pragma once

#include <string>

namespace shieldkin::drive
{
	// Tier-A spike (docs/design/tier-a-spike.md): an actor steered from outside, by the engine's own AI and pathing,
	// instead of through a first-person VR rig. A brain only picks goals. The driven actor is the local player
	// (made AI-driven with Game.SetPlayerAIDriven) or, after "!drive npc <base>", a spawned NPC the engine drives as it
	// does any follower. The engine walks it with Actor.PathToReference (its navmesh pathing and movement controller).
	//
	// Commands ("!drive ..."):
	//   goto <x> <y> <z> | <refid>   walk (run) there; far points go in legs of at most ~5000 units (the loaded grid)
	//   activate <refid>             go to it, then activate it as the actor (door, NPC to talk to, lever)
	//   follow <refid>               keep up with an actor
	//   npc <base hex>               spawn that actor base beside the player and drive it from now on
	//   self                         drive the player again (the NPC is left where it is)
	//   speed walk|run|<0..1>        the walk/run fraction handed to PathToReference
	//   stop                         give control back
	//   status                       one line of what it is doing
	// Logged as "drive: ..." lines: start, leg, arrived, stuck, path failure, activated.

	bool Command(const std::string& a_cmd);
	void Update();  // per frame (game thread)
	bool Active();
}
