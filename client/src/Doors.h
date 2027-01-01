#pragma once

#include <optional>

#include "sk/net/Protocol.h"

#include <string>
#include <utility>

namespace shieldkin::doors
{
	// Shared world state (sk/net/World.h, docs/design/shared-world.md): what our player (or, in the world host's
	// game, an NPC whose AI runs here) does to the world that every game should show the same. A hinged door's open
	// state and a door's or container's lock; a Nordic puzzle pillar's or claw door ring's face; a claw door opened; a
	// two-state activator a lever's script drove (Quests.cpp shares the ones an activation drives directly). Each
	// change goes to the others as a ModEvent; the server keeps the latest (late joiners, the campaign), and a game
	// sets what it was told once that reference's 3D is loaded here, with the engine's own animation.
	//
	// Party travel: our player through a load door (its activation, or an auto-load passage) sends the others after
	// us: each fades to black, is put where that door brings one in (a step apart), and fades in. A player in a menu,
	// dialogue, combat, or held by the story is moved once free. [Tune] party.followDoors=0 turns it off for this
	// game; [Party] FollowDoors=0 opts this player out of being moved. Fast travel and coc aren't load doors.

	void Install();  // activation sink (after data load)
	void Update();   // per frame (game thread)

	// Network thread: a ModEvent came in (anything not shieldkin.world is ignored).
	void OnModEvent(const sk::net::ModEvent& a_event);

	// Dev: "!doors" summary; "!follow <door hex>": as if our player had just gone through that load door.
	std::string Summary();
	// The eyes' "behind": the party's last trip through a load door that did not pull us (we were out of [Party] FollowRange), as JSON
	// {"who","door","pos","space","age"}, or null once we're in the space it leads to, or after 10 min. Game thread.
	std::string BehindJson();

	// The story set a hinged door (a stage fragment's SetOpen, run here as the server's command): kept until this game's
	// door is so, set again once its 3D is loaded and it's settled (m6af: stage 103's SetOpen(0010757B) false then true,
	// 0.4 s apart, left the tower door shut in both extras' games and open in the host's).
	void WantOpen(std::uint32_t a_serverForm, bool a_open);
	// (r1126) The way the story told that door to go (open) and for how long this game has been waiting for it to rest so, its 3D loaded; none: not waiting.
	std::optional<std::pair<bool, double>> ToldOpenFor(std::uint32_t a_serverForm);
	// The story's SetLockLevel on a reference that isn't loaded here: set once it is (a door lockpicked meanwhile is left alone when it was loaded).
	void WantLockLevel(std::uint32_t a_serverForm, int a_level);

	// (the state pipeline, StatePipe.cpp) a puzzle's state as the shared-world sync reads it: a rotor's face (pillars, claw rings, scripted
	// portcullises and door bars) or a claw keyhole solved; nothing if a_ref is none of those. Game thread.
	struct Puzzle
	{
		bool rotor{};    // else a keyhole (solved)
		int  value{};
		bool settled{};  // (not turning)
	};
	std::optional<Puzzle> ReadPuzzle(RE::TESObjectREFR* a_ref);
	// ... and the ledger's value for one, set here the way a told state is (activated until it matches, held until it loads). Game thread.
	void WantPuzzle(bool a_rotor, std::uint32_t a_serverForm, int a_value);
	void        FollowNow(std::uint32_t a_door);

	// Respawn (coop.rs): put our player where the party's last load door trip arrived (a_arrival, the door on the far side
	// of a_door, which says where one is put), a step apart from the others, with the fade of party travel and wherever we
	// are now. Game thread.
	void GoTo(std::uint32_t a_door, std::uint32_t a_arrival);
}
