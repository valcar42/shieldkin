#pragma once
// An actor the server fights with is shown on every screen in its fight, or it does not fight that screen's player (mq-run round 87).
// Leg 4 (d78999bc, batch-1128-2311): WERoad02's skeever 000DC54E was the server's from the story's Enable (fights.rs story_enabled) and
// hit #2 608 times; #2's game (and #1's) had run that Enable while the skeever's cell was not loaded there ("ObjectReference.Enable on
// 000DC54E (alias -1) not dispatched", "couldn't run"), dropped it for good (HoldOrders off), and showed nothing when the party came.
// The game's two halves, engine-free so client/test/show_rules_test.cpp checks them:
//  - HoldsAbsent (`[Experimental] HoldEnables`): a story Enable/Disable whose reference is not in memory here is held until it is, as
//    HoldOrders holds every family; the reference then loads as the server has it.
//  - Unshown (`[Experimental] UnshownReport`): a foe of the server's whose fight has our player in it, that this game cannot show (not in
//    memory, disabled, its 3D not loaded) for kUnshownGrace, is told to the server (`unshown <npc>`, fights.rs: never our player's foe
//    until `shown`); one in memory and disabled is enabled here (the server simulates it, so it is enabled in the world).
#include <cstddef>
#include <cstdint>
#include <map>
#include <string_view>
#include <utility>

namespace shieldkin::show
{
	inline constexpr double kUnshownGrace = 3.0;  // (a cell loading, an Enable held a moment: not yet a screen with nothing there)

	// Whether a story command whose target is not in memory here is held until it is (else it fails for good).
	constexpr bool HoldsAbsent(bool a_holdOrders, bool a_holdEnables, std::string_view a_family)
	{
		return !a_family.empty() && (a_holdOrders || (a_holdEnables && a_family == "able"));
	}

	enum class Seen
	{
		kShown,    // in memory, enabled, its 3D loaded
		kMissing,  // not in this game's memory (its cell not loaded here)
		kDisabled, // in memory, disabled here
		kNo3D      // in memory, enabled, its 3D not loaded
	};

	struct Unshown
	{
		double since{ -1.0 };  // when it was first seen not shown while our player is in its fight (-1: shown, or not in its fight)
		bool   told{ false };  // `unshown` told the server (and not yet `shown`)
		double enabledAt{ -100.0 };  // (the caller's) when this game last enabled its disabled copy (EnablesHere), at most every 5 s
	};

	enum class Say
	{
		kNothing,
		kUnshown,  // tell the server `unshown <npc>`
		kShown     // tell the server `shown <npc>`
	};

	// One step (1 Hz): our player in its fight (the server's group), what this game shows of it. `unshown` is told once after the grace,
	// `shown` once when it shows again (in its fight or not: the server's group left us out because of it).
	inline Say Step(Unshown& a_u, bool a_gate, bool a_inFight, Seen a_seen, double a_now)
	{
		if (!a_gate) {
			return Say::kNothing;
		}
		if (a_seen == Seen::kShown) {
			a_u.since = -1.0;
			if (a_u.told) {
				a_u.told = false;
				return Say::kShown;
			}
			return Say::kNothing;
		}
		if (!a_inFight && !a_u.told) {
			a_u.since = -1.0;  // (not in its fight: nothing to show yet)
			return Say::kNothing;
		}
		if (a_u.since < 0.0) {
			a_u.since = a_now;
		}
		if (!a_u.told && a_now - a_u.since >= kUnshownGrace) {
			a_u.told = true;
			return Say::kUnshown;
		}
		return Say::kNothing;
	}

	// Whether this game enables its copy itself: in memory and disabled while the server fights with it (enabled in the world).
	// (r1006, [Experimental] LeveledPickHoldsDown) `a_ourSwap`: LeveledPick took it down to make it the server's pick and shows it again itself.
	constexpr bool EnablesHere(bool a_gate, Seen a_seen, bool a_serverFightsIt, bool a_ourSwap = false)
	{
		return a_gate && a_seen == Seen::kDisabled && a_serverFightsIt && !a_ourSwap;
	}

	// (r996, [Experimental] AiShowAmmo) The arrow of a server NPC's launch (`ShieldKin.Show` kind 3): the ammo the server named (the same on
	// every screen), whenever this game has a projectile for it; else (an older server names none) what the copy has equipped; else none.
	enum class Arrow
	{
		kNamed,
		kEquipped,
		kNone
	};

	constexpr Arrow ArrowOf(bool a_gate, bool a_namedDraws, bool a_equippedDraws)
	{
		return a_gate && a_namedDraws ? Arrow::kNamed : a_equippedDraws ? Arrow::kEquipped : Arrow::kNone;
	}

	// (r996, [Experimental] AiShowBow) Whether the copy's hand is given the bow the server named with a draw: a bow this game knows, not held.
	constexpr bool PutsBow(bool a_gate, std::uint32_t a_named, bool a_namedIsBow, std::uint32_t a_held)
	{
		return a_gate && a_named != 0 && a_namedIsBow && a_held != a_named;
	}

	// (r996) Which shows are logged: the first kFirst of each (kind, actor), again after kQuiet s without one (the next scene of the same
	// launch), and every 100th of the process. Before, only the first 20 of a process: earlier scenes used them up. Bounded: at most kPairs
	// remembered; full, the quiet ones go first, else the pair is only logged as one of the hundredths.
	class ShownLog
	{
	public:
		static constexpr int         kFirst = 3;
		static constexpr double      kQuiet = 30.0;
		static constexpr std::size_t kPairs = 256;

		bool Says(int a_kind, std::uint32_t a_actor, double a_now)
		{
			const bool hundredth = ++_total % 100 == 0;
			const auto key = std::make_pair(a_kind, a_actor);
			auto       it = _pairs.find(key);
			if (it == _pairs.end()) {
				if (_pairs.size() >= kPairs) {
					std::erase_if(_pairs, [&](const auto& p) { return a_now - p.second.last >= kQuiet; });
				}
				if (_pairs.size() >= kPairs) {
					return hundredth;
				}
				it = _pairs.emplace(key, Seen_{ 0, a_now }).first;
			}
			auto& s = it->second;
			if (a_now - s.last >= kQuiet) {
				s.said = 0;
			}
			s.last = a_now;
			if (s.said < kFirst) {
				++s.said;
				return true;
			}
			return hundredth;
		}

		std::size_t Pairs() const { return _pairs.size(); }

	private:
		struct Seen_
		{
			int    said;
			double last;
		};
		std::map<std::pair<int, std::uint32_t>, Seen_> _pairs;
		std::uint64_t                                  _total = 0;
	};
}
