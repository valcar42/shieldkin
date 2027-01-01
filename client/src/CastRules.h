#pragma once

#include <cstdint>
#include <map>

// (r979) Which signal tells the server our player's cast (`shieldkin.player cast <SPEL>`, server-rs strikes.rs: a spell strike with no cast
// is refused). Tested by client/test/cast_rules_test.cpp (tools/test/test_assault_rules.py). Two signals:
//   - the engine's TESSpellCastEvent (Sim.cpp VoiceCastSink), seen for a spell that is released;
//   - the hand's caster running a concentration spell (Flames, Sparks, Healing), read each frame. Whether the engine raises the event for a
//     stream's start is not seen in any log, and without a cast the server refuses every one of its strikes.
// One start is told once, whichever comes first. Engine-free.

namespace shieldkin::cast
{
	constexpr double kEventFirst = 0.1;  // how long a running stream waits for the engine's own event before it is told from the caster
	constexpr double kSame = 0.5;        // an event this near the start of a stream told from the caster is that same start

	class StreamTold
	{
	public:
		// the engine's event for `a_spell`: whether to tell it (false: this stream's start was told from the caster already)
		bool OnEvent(std::uint32_t a_spell, double a_now)
		{
			if (const auto it = fromCaster.find(a_spell); it != fromCaster.end()) {
				const bool same = a_now - it->second <= kSame;
				fromCaster.erase(it);
				if (same) {
					return false;
				}
			}
			events[a_spell] = a_now;
			return true;
		}

		// each frame, each hand: the concentration spell its caster is running now (0: none). Whether to tell its cast now
		bool OnCaster(int a_hand, std::uint32_t a_running, double a_now)
		{
			auto& h = hands[a_hand & 1];
			if (a_running != h.spell) {
				h = { a_running, a_now, a_running == 0 };
			}
			if (h.told) {
				return false;
			}
			if (const auto it = events.find(a_running); it != events.end() && it->second >= h.since - kSame) {
				h.told = true;  // (the engine's event told it)
				events.erase(it);
				return false;
			}
			if (a_now - h.since < kEventFirst) {
				return false;
			}
			h.told = true;
			fromCaster[a_running] = a_now;
			return true;
		}

	private:
		struct Hand
		{
			std::uint32_t spell{ 0 };
			double        since{ 0.0 };
			bool          told{ true };
		};
		Hand                            hands[2];
		std::map<std::uint32_t, double> events, fromCaster;  // by spell: a player's own few
	};
}
