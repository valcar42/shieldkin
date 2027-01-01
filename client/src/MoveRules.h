#pragma once
// (r1069, [Experimental] SafeActorMove; docs/re/crash-fetch-uninitialised.md) When this client may move a reference with the engine's MoveTo
// (TESObjectREFR::MoveTo_Impl, SE id 56227). Engine-free: client/test/move_rules_test.cpp. The engine side is SafeMove.cpp.
//
// The crash (build 469, SkyrimVR.exe+05F70E3): an actor's constructor leaves its race null (Actor+0x1F0) and only its InitItem (+0607CC0) writes
// it, then marks the form initialised (flag 1 << 3). A cell being read makes and registers all its references first and initialises them after, on
// the loader's thread, so a look-up by form id finds an actor in between. Moved into a loaded cell then, the cell's attach reads race+0x108.
//
// A move that may not run is held, never dropped: the caller must leave its own timers alone and ask again.

#include <cstddef>
#include <cstdint>
#include <string_view>
#include <unordered_map>

namespace shieldkin::moverules
{
	enum class Verdict : std::uint8_t
	{
		kMove,
		kNoRace,          // an actor with no race: the pointer the engine reads unchecked, the crash
		kNotInitialised,  // a placed reference whose InitItem has not finished
		kDeleted,
		kNoPlace,         // the place it would go to has no cell now (our player between two cells)
		kLoading,         // a loading screen is up
	};

	struct Facts
	{
		bool actor{ true };        // a character (a cart is not: it has no race)
		bool created{ false };     // made at run time (an FF form id). The engine's own creation (+0x17CC30, SE 13625) writes its race through
		                           // SetObjectReference and never calls InitItem there, so the flag is not asked of it: the race is
		bool initialised{ true };  // the form's kInitialized flag
		bool race{ true };         // Actor+0x1F0 is not null
		bool deleted{ false };
		bool place{ true };        // the target's cell is known
		bool loading{ false };
	};

	constexpr Verdict Judge(bool a_gate, const Facts& a_f)
	{
		if (!a_gate) {
			return Verdict::kMove;  // (as before r1069)
		}
		if (a_f.actor && !a_f.race) {
			return Verdict::kNoRace;
		}
		if (!a_f.created && !a_f.initialised) {
			return Verdict::kNotInitialised;
		}
		if (a_f.deleted) {
			return Verdict::kDeleted;
		}
		if (!a_f.place) {
			return Verdict::kNoPlace;
		}
		return a_f.loading ? Verdict::kLoading : Verdict::kMove;
	}

	constexpr std::string_view Why(Verdict a_v)
	{
		switch (a_v) {
		case Verdict::kNotInitialised:
			return "the engine has not finished initialising it";
		case Verdict::kNoRace:
			return "it has no race yet (the engine has not initialised it: its cell is still being read)";
		case Verdict::kDeleted:
			return "it is deleted";
		case Verdict::kNoPlace:
			return "the place it goes to has no cell now";
		case Verdict::kLoading:
			return "a loading screen is up";
		default:
			return "";
		}
	}

	// The story's words that end in the same engine move (the natives that call 56227, and their kin).
	constexpr bool MoveWord(std::string_view a_native)
	{
		constexpr std::string_view words[] = { "objectreference.moveto", "objectreference.movetonode", "objectreference.movetomyeditorlocation",
			"objectreference.setposition", "objectreference.setangle", "actor.movetowhenunloaded" };
		for (const auto w : words) {
			if (w.size() != a_native.size()) {
				continue;
			}
			std::size_t k = 0;
			for (; k < w.size(); ++k) {
				const char c = a_native[k];
				if ((c >= 'A' && c <= 'Z' ? static_cast<char>(c - 'A' + 'a') : c) != w[k]) {
					break;
				}
			}
			if (k == w.size()) {
				return true;
			}
		}
		return false;
	}

	// Which moves are held now, so that each hold is said once and its end once. Form ids and numbers only. Bounded.
	class Book
	{
	public:
		static constexpr double      kForget = 60.0;  // not asked for this long: nobody wants the move any more
		static constexpr std::size_t kMax = 512;

		struct Said
		{
			bool          held{ false };   // say: held (the first refusal)
			bool          moved{ false };  // say: moves now (the first yes after a refusal)
			double        after{ 0.0 };    // seconds it was held
			std::uint32_t asks{ 0 };       // refusals
		};

		Said Ask(std::uint32_t a_id, Verdict a_v, double a_now)
		{
			Said s;
			auto it = _held.find(a_id);
			if (it != _held.end() && a_now - it->second.last > kForget) {
				_held.erase(it);
				it = _held.end();
			}
			if (a_v == Verdict::kMove) {
				if (it != _held.end()) {
					s = { false, true, a_now - it->second.since, it->second.asks };
					_held.erase(it);
				}
				return s;
			}
			if (it == _held.end()) {
				if (_held.size() >= kMax) {
					std::erase_if(_held, [&](const auto& x) { return a_now - x.second.last > kForget; });
				}
				if (_held.size() >= kMax) {
					return s;  // (still held: the verdict is the caller's; only the line is lost)
				}
				it = _held.emplace(a_id, Held{ a_now, a_now, 0 }).first;
				s.held = true;
			}
			it->second.last = a_now;
			s.asks = ++it->second.asks;
			return s;
		}

		std::size_t Size() const { return _held.size(); }

	private:
		struct Held
		{
			double        since;
			double        last;
			std::uint32_t asks;
		};
		std::unordered_map<std::uint32_t, Held> _held;
	};
}
