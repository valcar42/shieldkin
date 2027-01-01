#pragma once

// (r894, [Experimental] BlockPickpocketRoll, default 1; docs/re/CRIME.md 3a) The pickpocket is the server's: in a session this game's
// engine's PlayerCharacter::AttemptPickpocket (+0x6D58A0: ComputePickpocketSuccess, its own roll, the pickpocket crime, the
// "caught" message) does not run. A take from a pocket is sent to the server instead (`shieldkin.coop pickpocket <target> <item> <count>
// #<id>`, server load order) and the container menu keeps the item; the server works out the chance on its own inputs, rolls on its
// seeded stream and tells every game (`shieldkin.sim crime pickpocket <thief> <target> <item>:<n> stolen|caught ...`): stolen, the item
// moves from the target to the thief in every game; caught, the thief's game says so and closes the menu, the bounty comes as the
// server's fact. A give (a reverse pickpocket) is refused in a session (not ported). 0 is the off-switch (the engine's roll).
#include "sk/net/Protocol.h"

namespace shieldkin::pickpocket
{
	void Install();  // after data load (VR only: the entry is SkyrimVR 1.4.15's)
	void OnModEvent(const sk::net::ModEvent& a_event);
	// (r1015) dev (`!gym pocket`): our player's take of one item from this actor's pocket, as the menu's take asks it. Main thread
	void Attempt(RE::TESObjectREFR* a_target, RE::TESBoundObject* a_item);
}
