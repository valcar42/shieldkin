#pragma once

#include <string>

namespace shieldkin::battle
{
	// Dev scenario (stress test + GTM footage): the Iron Host (heavy armour, storm/fire mages, a
	// giant, mammoths, bears, a fire dragon) against the Glass Wardens (light armour, ice/conjurer
	// mages, sabre cats, trolls, a frost dragon). Mixed races, randomised kits, Skyrim's own combat AI.
	//   "!battle [perSide] [beasts]"   stage it (default 25 a side; beasts 0 = no beasts or dragons)
	//   "!battle clear"                 delete everything it spawned
	// Game thread. Returns false if the command isn't a battle command.
	bool Command(const std::string& a_cmd);

	// Per-frame (game thread): metrics every 5 s while a battle exists.
	void Update(float a_delta);
}
