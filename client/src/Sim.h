#pragma once

#include "sk/net/Protocol.h"

#include <cstdint>

namespace shieldkin::sim
{
	// The deterministic sim (server-rs/sk-sim), linked into the plugin through its C ABI (sim/sk_sim.h): the same crate
	// the server runs (docs/design/replication.md). This module is the game's half of the sim protocol
	// (`shieldkin.sim` ModEvents; the server's half is server-rs/src/simhost.rs; the logic itself is sk-sim's
	// client.rs, the same code the headless simbots run in tools/test/run.py's `simserver` suite):
	//   - after Welcome it says hello with SIM_HASH; the server refuses a different sim ("update the plugin");
	//   - it predicts this player's activation of a server-driven door and its swings at server-driven actors in the
	//     same frame, sends them, and shows what the local sim says (a lost race snaps back);
	//   - every other input of the region arrives relayed, so the local sim stays the server's (hash-checked).
	// Only entities the server says it drives are touched (`driven`); on main none are yet (their package procedures
	// aren't decompiled), so this is inert in play. [Experimental] SimPredict=0 turns it off.
	//
	// [Sim] CellCache=<path to i-000133C6-col.npz> gives the local sim the region's collision; without it (or with a
	// different file than the server's) the game doesn't predict, it only follows the server.

	void          Init();     // at plugin load: log SIM_HASH, step a scratch sim, log its hash
	void          InstallMeleeFilter();  // after brawl::Install: the engine's VR melee contact skipped for server-driven actors
	std::uint64_t Hash();     // SIM_HASH
	void          Update();   // every frame (game thread)
	void          OnGameLoaded();  // kPostLoadGame / kNewGame (game thread): PlayerReports' skill poll starts again from a baseline
	void          OnModEvent(const sk::net::ModEvent& a_event);  // net thread
	// Our player activated a reference (load-order form id): true when the sim took it (a server-driven door),
	// so the legacy door path must leave it alone.
	bool OnPlayerActivate(std::uint32_t a_serverForm, bool a_isActor);
// Whether the server's sim drives this loaded actor (local form id): its health and hits are the server's combat (the Hit
// effects every game shows), never this engine's own sums. Any thread (the hit hooks ask it: Harm.cpp).
bool Drives(std::uint32_t a_localForm);
}
