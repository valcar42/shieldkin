#pragma once

#include "sk/net/Protocol.h"

#include <string>

namespace shieldkin::travel
{
	// Party travel (docs/design/party-travel.md; server-rs/src/travel.rs, --party-travel): fast travel to a map marker the party
	// has discovered, or a carriage from a hold capital's stop to another capital, as ONE server-decided party action. Off unless
	// [Experimental] PartyTravel=1 and the server runs with --party-travel.
	//
	// This game
	//   - reports where its player is, whether it is in combat, and its map's markers (`seen`, every 3 s; the markers when changed);
	//   - proposes a trip (`ask`) when its player (or the pilot, `!gym travelto <world hex> <x> <y>`) wants to get near a far point:
	//     the discovered marker nearest that point (map), or, standing at a capital's carriage stop, the capital nearest it (cart);
	//     if neither helps but a walk to a stop would, it says so (the eyes' `travel.walkto`) and asks nothing;
	//   - carries out the server's `go`, whoever proposed it: waits until its player is free of menus, fades out, moves its player to
	//     the destination a step apart by player id (ObjectReference.MoveTo, the party door follow's move), fades in once loaded, and
	//     acks (`done`). A trip already carried out (by id) or a replay found standing at the destination is just acked.
	// The world clock is moved once by the server (`time ... travel`), never here.

	void Update();          // per frame (game thread)
	void OnGameLoaded();    // a save was loaded: a trip in progress is dropped (the server replays it if we never acked)

	// Network thread: a ModEvent came in (anything not in shieldkin.travel is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// The pilot's (and a player's) wish: get near (x, y) in worldspace a_world (local form id). Answered in the eyes' `travel`.
	void Want(std::uint32_t a_world, float a_x, float a_y);

	// A human's map pick (with the gate on): the map menu's fast-travel confirm (FastTravelConfirmCallback::Run, hooked by Install) becomes
	// an `ask map <marker>` to the server, and the engine's own fast travel does not run; the party goes on the server's `go`.
	void Install();
	// The gym's stand-in for a player's click (`!gym mappick <marker hex>`): opens the map, points it at the marker and runs the engine's
	// confirm callback through its (hooked) vtable with Yes, as the message box does.
	void MapPick(std::uint32_t a_marker);
	// (the UI thread) the map menu opened: a gym pick waiting for it confirms in a UI task (the map pauses the game's frame)
	void OnMapOpened();
	// The gym's race (`!gym travelask <marker hex> <unix ms>`): at that moment (every game on the PC shares the clock) this game asks the server
	// for a map trip to the marker whether or not a trip has reached it yet, as players whose asks crossed the winner's `go` on the wire.
	void RaceAsk(std::uint32_t a_marker, std::int64_t a_atMs);
	// The gym's carriage race (`!gym hire <destination ref hex> <unix ms>`): at that moment this game goes on as CarriageSystemScript's
	// Game.FastTravel(destination) does at the end of a driver's talk (the hired carriage's own path from there).
	void RaceHire(std::uint32_t a_dest, std::int64_t a_atMs);

	// The Papyrus Game.FastTravel in place of the engine's (with the gate on): a carriage hired by talking to its driver
	// (CarriageSystemScript) asks the server for the party's carriage to that capital instead of moving this player alone.
	bool RegisterPapyrus(RE::BSScript::IVirtualMachine* a_vm);

	// The Interaction Gym's eyes: the "travel" object ({"on":..,"state":..,"tid":..,"walkto":[x,y,z]|null,"why":..}), "null" when off.
	std::string Json();
}
