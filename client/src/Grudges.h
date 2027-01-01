#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::grudges
{
	// Grudges (docs/design/coop-balance.md section 12, built 2026-10-30; the rules are the server's, server-rs/src/grudges.rs). Gated:
	// [Experimental] Grudges=1 in ShieldKin.ini and the server run with --grudges (Part C also --grudge-squads). Off, nothing here runs.
	//
	//  - The tactics a player uses (weapon kinds and sneak/power/bash come from the hit relay; this file adds magic schools, shouts, healing, the armour
	//    worn, the level, the in-game day, the character's name, and where the party is: wild / town / interior / scene) go to the server as `tac` lines.
	//  - A hostile that lived through a fight with the party (an ordinary, non-unique, non-essential, non-protected actor that fills no quest alias) is
	//    reported as a survivor (`surv`). In the fight itself, the authority's game adapts it with vanilla tools: a ward against spells, a resist potion
	//    for the element it was burned with, a shield against arrows.
	//  - The world host's game places a hunt when the server asks (`hunt`): the survivor as a fresh actor of its levelled base with its own counters
	//    (never a ref moved, never a story actor), and a squad of UNMODIFIED actors from the vanilla lists, at a navmesh point the host's engine checks
	//    (exterior, not a town or an inn or a scene, out of every player's sight, on the ground). It answers `hunt_placed` or `hunt_denied <why>`.
	//    Every game is told the roster (`hunt_roster`) and shows a note; the members arrive in the other games as ordinary NetId spawns.
	//  - Nothing here targets a player's body as an NPC, or touches an actor that is not one of the hunt's own.

	void Install();  // after data load: the spell-cast sink
	void Update();   // per frame (game thread)

	// Network thread: a ModEvent came in (anything but the hunt lines is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// Game thread: a blow of ours landed on a foe (Coop.cpp's hit sink), and a mate's blow was applied to our copy of one (Coop.cpp's `hit` line).
	void OnOurBlow(RE::Actor* a_target, const RE::TESHitEvent* a_event);
	void OnMateBlow(RE::Actor* a_target, char a_kind);

	// Dev: "!grudge" (the state). True if it was one.
	bool Command(const std::string& a_cmd);

	std::string Summary();
}
