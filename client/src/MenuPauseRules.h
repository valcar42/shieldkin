#pragma once

// Which menus pause the game in a multiplayer game, and the menu pass's timing (docs/design/unpaused-menus.md). Engine-free: any C++20
// compiler tests it (client/test/menu_pause_test.cpp, run by tools/test/test_console_queue.py). Menus.cpp applies it.
//
// Why: our client works in the game's frame hook (PlayerCharacter::Update). A menu that pauses the game stops that hook, so the player's
// whole client froze under it: no server events applied, no state or digests reported, console and job queues waiting for the 10 s stall
// rule (gym stall-mq103-100-take, stall-mq201-205-read: commands ran in one burst 8-10 s late). With others in the world that is a desync
// against the tenet. In co-op and the Realm the menus below do not pause the game ([Experimental] UnpausedMenus, the "Skyrim Souls"
// approach: the menu's kPausesGame flag cleared when it is created, before the UI counts it). The party vote stays the one deliberate pause.

#include <array>
#include <cstdint>
#include <string_view>

namespace shieldkin::menupause
{
	enum class Rule : std::uint8_t
	{
		kUnpause,      // never pauses a multiplayer game
		kKeep,         // keeps pausing (the reason is in the table)
		kUnlessVote    // pauses only while the party vote wants this game paused (the vote's own box rides the engine's message box)
	};

	struct Entry
	{
		std::string_view name;  // the menu's MENU_NAME
		Rule             rule;
		std::string_view why;
	};

	// The table (docs/design/unpaused-menus.md has the same rows with the per-menu notes). A menu not listed keeps the engine's flags.
	inline constexpr std::array kMenus{
		Entry{ "ContainerMenu", Rule::kUnpause, "loot while the world runs; the lease stays held and refreshed; a shared item another player took waits for the close" },
		Entry{ "InventoryMenu", Rule::kUnpause, "your pack while the world runs" },
		Entry{ "MagicMenu", Rule::kUnpause, "spells while the world runs" },
		Entry{ "FavoritesMenu", Rule::kUnpause, "favourites while the world runs" },
		Entry{ "BarterMenu", Rule::kUnpause, "trade while the world runs (the merchant is in dialogue with you)" },
		Entry{ "GiftMenu", Rule::kUnpause, "give while the world runs (ServerGifts tells the server)" },
		Entry{ "Book Menu", Rule::kKeep, "unpaused, VR's book does not take its close input (gym batch-1117-1655 read-book: Freya's grip 25+ times, the book stayed up); the menu pass still runs our queues under it" },
		Entry{ "TweenMenu", Rule::kUnpause, "the wrist menu while the world runs" },
		Entry{ "Journal Menu", Rule::kUnpause, "quests and settings while the world runs (a save or load from it is its own load)" },
		Entry{ "Sleep/Wait Menu", Rule::kUnpause, "choosing the hours while the world runs (WorldClock makes the wait itself a party action)" },
		Entry{ "Training Menu", Rule::kUnpause, "training while the world runs" },
		Entry{ "Console", Rule::kUnpause, "a developer's console must not freeze the party's world" },
		Entry{ "MessageBoxMenu", Rule::kUnlessVote, "a script's question does not freeze the world; the party vote's box (server pause.rs) still pauses" },
		Entry{ "Lockpicking Menu", Rule::kKeep, "its 3D lock and pick animate on the paused clock (Souls RE needed a per-menu fix; VR's menu is not reverse engineered yet)" },
		Entry{ "MapMenu", Rule::kKeep, "the camera leaves the player for the map's world space (Souls RE needed camera fixes; unproven in VR)" },
		Entry{ "StatsMenu", Rule::kKeep, "the skill constellations move the camera (unproven in VR); level-up runs from it" },
		Entry{ "LevelUp Menu", Rule::kKeep, "part of the Stats menu's flow" },
		Entry{ "RaceSex Menu", Rule::kKeep, "character creation, before the player is in the shared world" },
	};

	inline const Entry* Find(std::string_view a_name)
	{
		for (const auto& e : kMenus) {
			if (e.name == a_name) {
				return &e;
			}
		}
		return nullptr;
	}

	struct Context
	{
		bool gate{};         // [Experimental] UnpausedMenus
		bool multiplayer{};  // connected (co-op or the Realm)
		bool mainMenu{};     // the main menu is up (no shared world yet)
		bool votePause{};    // the party vote wants this game paused (Vote.cpp)
	};

	// Clear this menu's pause when it is created?
	inline bool Unpause(std::string_view a_name, const Context& a_c)
	{
		if (!a_c.gate || !a_c.multiplayer || a_c.mainMenu) {
			return false;
		}
		const auto* e = Find(a_name);
		if (!e) {
			return false;
		}
		switch (e->rule) {
		case Rule::kUnpause:
			return true;
		case Rule::kUnlessVote:
			return !a_c.votePause;
		default:
			return false;
		}
	}

	// ---- the menu pass: our main-thread work while a menu DOES pause the game (a kept menu, the gate off) ----
	// A paused game runs no PlayerCharacter::Update, but the main thread goes on drawing the open menus: each menu's AdvanceMovie runs there
	// every frame. Menus.cpp hooks it and runs the job and console queues from it (MainQueue.h: on the main thread everything may run), so a
	// command or a job no longer waits for the 10 s stall rule.
	inline constexpr std::int64_t kFrameGoneMs = 60;  // no frame-hook pass this long: the game is paused, the menu pass takes over
	inline constexpr std::int64_t kPassEveryMs = 15;  // at most one menu pass this often (several menus advance in one frame)

	inline bool MenuPassDue(std::int64_t a_now, std::int64_t a_lastFrame, std::int64_t a_lastMenuPass)
	{
		return a_now - a_lastFrame > kFrameGoneMs && a_now - a_lastMenuPass >= kPassEveryMs;
	}

	// ---- an unpaused container menu whose container went away ----
	// The world runs under it now: a stagger, a story move or a load can take the player away from the chest with its menu still up. The menu
	// is closed then (as walking away does in Souls RE), so a take never reaches a container that is not there.
	inline constexpr float kContainerReach = 800.0f;  // game units (the activation reach is ~150; a knock-back or a step is allowed)

	inline bool CloseContainer(bool a_targetLoaded, bool a_sameCell, float a_distance, bool a_loading)
	{
		return a_loading || !a_targetLoaded || !a_sameCell || a_distance > kContainerReach;
	}
}
