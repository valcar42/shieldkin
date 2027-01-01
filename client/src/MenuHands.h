#pragma once

#include <string>

// Hands in menus (ShieldKin.ini [Experimental] HandsInMenus): where Skyrim VR swaps the player's floating hands for the
// controller models (a menu on the UI quad, the map, the skills), keep the hands, the same 1st-person hands the game shows
// in normal play and the opening cart, and hide the controller models. The game's own rules and nodes, nothing added
// (docs/re/VRHANDS.md). Cosmetic and local: only this player's own view; other players' avatars are untouched.
namespace shieldkin::menuhands
{
	void        Install();  // kDataLoaded; does nothing unless the gate is on and this is SkyrimVR.exe 1.4.15
	std::string Summary();  // dev: state and counters
}
