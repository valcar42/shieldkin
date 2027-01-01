#pragma once

// The player's controls word, the games' side (r750): the engine's own store and restore of it around a menu, the client's holds that
// go through that, and the word a game reports to the server. Engine-free: any C++20 compiler tests it (client/test/controls_rules_test.cpp,
// run by tools/test/test_console_queue.py). Talk.cpp (the forced greet's hold), Vote.cpp (the vote's slow hold) and Story.cpp (the report)
// apply it.
//
// SkyrimVR.exe 1.4.15 (the docs' Ghidra project; out/reports/r750/NOTES.md): the ControlMap keeps the enabled controls (+0x138) and a stored
// copy (+0x13C; 0x80000000: nothing stored).
//   StoreControls      +0xC4E690 (SE 67246)  nothing stored: stored = enabled
//   LoadStoredControls +0xC4E6B0 (SE 67247)  something stored: enabled = stored, nothing stored
//   ToggleControls     +0xC4E600 (SE 67245)  (flags, enable, storeState): enabled changes; with storeState a stored copy changes the same way
// PlayerControls' menu handler (+0x72BEB0, SE 41274) stores as the Dialogue Menu opens and loads as it closes; the crafting menus, a chair,
// a horse and bleedout do the same. The Papyrus natives toggle with storeState on (Game.EnablePlayerControls +0x9AC260: R8B = R9B = 1), so a
// story call made under a menu survives its close. A hold written straight into the enabled word does not: given back while the menu was
// up, the menu's close put back the copy stored while it held (leg 06, batch-1214-0627: Freya's movement and jumping, off for good after
// Iddra's forced greet; 14 of 14 such greets in that day's batches).

#include <cstdint>

namespace shieldkin::controls
{
	inline constexpr std::uint32_t kNothingStored = 0x80000000u;

	// The engine's flags (RE::UserEvents::USER_EVENT_FLAG) the report reads.
	inline constexpr std::uint32_t kMovement = 1u << 0;
	inline constexpr std::uint32_t kLooking = 1u << 1;
	inline constexpr std::uint32_t kActivate = 1u << 2;
	inline constexpr std::uint32_t kMenu = 1u << 3;
	inline constexpr std::uint32_t kPOVSwitch = 1u << 5;
	inline constexpr std::uint32_t kFighting = 1u << 6;
	inline constexpr std::uint32_t kSneaking = 1u << 7;
	inline constexpr std::uint32_t kJumping = 1u << 10;

	// The report's bits (sk::net::WorldState::Controls; Story.cpp checks they are the same).
	inline constexpr std::uint8_t kReportMove = 1 << 0;
	inline constexpr std::uint8_t kReportLook = 1 << 1;
	inline constexpr std::uint8_t kReportFight = 1 << 2;
	inline constexpr std::uint8_t kReportActivate = 1 << 3;
	inline constexpr std::uint8_t kReportJump = 1 << 4;
	inline constexpr std::uint8_t kReportSneak = 1 << 5;
	inline constexpr std::uint8_t kReportMenu = 1 << 6;
	inline constexpr std::uint8_t kReportPov = 1 << 7;

	struct Words
	{
		std::uint32_t enabled{ 0xFFFFFFFFu };
		std::uint32_t stored{ kNothingStored };
	};

	// The engine's three, as decompiled (the tests' stand-in for the ControlMap).
	inline void Store(Words& a_w)
	{
		if (a_w.stored == kNothingStored) {
			a_w.stored = a_w.enabled;
		}
	}
	inline void Load(Words& a_w)
	{
		if (a_w.stored != kNothingStored) {
			a_w.enabled = a_w.stored;
			a_w.stored = kNothingStored;
		}
	}
	inline void Toggle(Words& a_w, std::uint32_t a_flags, bool a_enable, bool a_storeState)
	{
		a_w.enabled = a_enable ? (a_w.enabled | a_flags) : (a_w.enabled & ~a_flags);
		if (a_storeState && a_w.stored != kNothingStored) {
			a_w.stored = a_enable ? (a_w.stored | a_flags) : (a_w.stored & ~a_flags);
		}
	}

	// A hold's take (a_enable false) or give-back (true) of its flags. (r750, [Experimental] HoldsKeepStore) a_keepStore: as the natives do,
	// ToggleControls with storeState on, so a menu's stored copy takes it too and its close never puts back a hold that has ended; off, the
	// enabled word alone (before r750).
	inline void Hold(Words& a_w, std::uint32_t a_flags, bool a_enable, bool a_keepStore)
	{
		Toggle(a_w, a_flags, a_enable, a_keepStore);
	}

	// The word a game reports. (r750, [Experimental] ControlsReportStored) a_fromStored: the stored copy while there is one (what the game goes
	// back to as the menu closes, the player gets up, dismounts or is revived; a story call under the menu is in it too), else the enabled word.
	inline std::uint32_t ReportWord(const Words& a_w, bool a_fromStored)
	{
		return a_fromStored && a_w.stored != kNothingStored ? a_w.stored : a_w.enabled;
	}

	// The report's bits of an engine word (the ControlMap's own: activation and the camera switch of PlayerControls are not in it).
	inline std::uint8_t ReportBits(std::uint32_t a_word)
	{
		const auto on = [a_word](std::uint32_t a_f) { return (a_word & a_f) == a_f; };
		return static_cast<std::uint8_t>((on(kMovement) ? kReportMove : 0) | (on(kLooking) ? kReportLook : 0) | (on(kFighting) ? kReportFight : 0) |
										 (on(kActivate) ? kReportActivate : 0) | (on(kJumping) ? kReportJump : 0) | (on(kSneaking) ? kReportSneak : 0) |
										 (on(kMenu) ? kReportMenu : 0) | (on(kPOVSwitch) ? kReportPov : 0));
	}

	// The same on the engine's ControlMap runtime data (RE::ControlMap::GetRuntimeData(): enabledControls and storedControls, REX::EnumSet):
	// what Talk.cpp, Vote.cpp and Story.cpp call. Both words are read once and written back whole, as the engine's own toggle does.
	template <class RD>
	void HoldOn(RD& a_rd, std::uint32_t a_flags, bool a_enable, bool a_keepStore)
	{
		using E = decltype(a_rd.enabledControls.get());
		Words w{ a_rd.enabledControls.underlying(), a_rd.storedControls.underlying() };
		Hold(w, a_flags, a_enable, a_keepStore);
		a_rd.enabledControls = static_cast<E>(w.enabled);
		a_rd.storedControls = static_cast<E>(w.stored);
	}
	template <class RD>
	std::uint8_t ReportOf(const RD& a_rd, bool a_fromStored)
	{
		return ReportBits(ReportWord(Words{ a_rd.enabledControls.underlying(), a_rd.storedControls.underlying() }, a_fromStored));
	}
}
