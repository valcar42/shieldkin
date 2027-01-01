#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::arbitration
{
	// Interaction arbitration, the games' side (docs/design/interaction-arbitration.md; the rules are the server's,
	// server-rs/src/arbitration.rs). When two or more players reach for the same shared thing within a moment, exactly one
	// wins, every game is told who, and the winner's result is applied once everywhere.
	//
	// Pessimistic classes (they create or move items, or advance the story) wait for the server's grant: the engine's own
	// Activate for the thing (a pickup, a container, an activator, furniture, a plant) is held back
	// when our player does it, a request goes out, and the engine's effect runs on the grant (once, by sequence number), or
	// never runs on a refusal (the HUD says "<name> got it" or "<name> is using it"). Nothing is applied and then undone.
	// The loser's game then applies what the winner did (the item is gone, the container lost what was taken).
	//
	// Off unless ShieldKin.ini [Experimental] Arbitration=1 (client/src/Gates.h), and the server speaks shieldkin.arb.

	void Install();  // vtable hooks on the activation of the form classes above (after data load); logs what it found
	void Update();   // per frame (game thread): replies, retries, leases kept and released, results owed
	// Under a menu that pauses the game (no frame runs; the menu pass, Menus.cpp, main thread): only the held leases are refreshed, so a
	// container's lease (45 s on the server) does not run out while its menu stays open. Nothing is applied to the world from here.
	void KeepAlive();

	// Network thread: a ModEvent came in (anything not shieldkin.arb is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// Dev: "!arb" summary (counters, pending requests, leases held).
	std::string Summary();

	// (r586) Our engine's activation of a_ref by our player to show the server's state (a rotor's face the server told: Doors.cpp
	// WantPuzzle). Not our player's press: it bypasses the press input and the claims (leg 03, build 411: each relayed pillar turn was
	// re-sent as this game's own press, five presses reaching the server as fifteen). Game thread only.
	bool ActivateAsTold(RE::TESObjectREFR* a_ref);
	// (r992) True only inside ActivateAsTold's engine call: the activate event the engine raises there (with our player as the activator)
	// is the server's word being shown, not our player's use (Doors.cpp ActivateSink).
	bool TellingNow();
	// (r1049) Our player's activate event on a_target (Doors.cpp ActivateSink, any thread): if this game drops its OnActivate because the server
	// runs it, the server is owed the press, whether or not the engine goes on to the base form's Activate (PressRules.h).
	void OnOurActivateEvent(RE::TESObjectREFR* a_target);
}
