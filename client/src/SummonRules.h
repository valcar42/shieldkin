#pragma once
// A player's conjured creature is the server's actor (server-rs summons.rs, `shieldkin.fight summoned <NetId> <player> <NPC_> <seconds>`): every
// game shows that spawn as a puppet. The caster's engine makes its own copy as well (and a game that shows the caster's body casting may): an
// FF-range actor on one screen, run by that game. This is the game's half: such a copy is put away. A server that makes none
// (SK_SERVER_SUMMONS=0, or the cast refused) sends no word, and the engine's own stays. Engine-free: client/test/summon_rules_test.cpp.
#include <cstdint>
#include <cstdio>
#include <map>
#include <string>
#include <vector>

namespace shieldkin::summons
{
	// The engine's own copy may come a little after the server's word (the cast's effect lands later than the cast is told).
	inline constexpr double kGrace = 5.0;

	struct Word
	{
		std::uint32_t netId{ 0 }, player{ 0 }, base{ 0 };
		double        secs{ 0.0 };
	};

	inline bool Parse(const std::string& a_payload, Word& a_out)
	{
		Word w;
		return std::sscanf(a_payload.c_str(), "%x %u %x %lf", &w.netId, &w.player, &w.base, &w.secs) == 4 && (w.netId & 0xFF000000u) == 0xFE000000u && w.base != 0 &&
		       w.secs > 0.0 && w.secs < 1.0e9 && (a_out = w, true);
	}

	// The creatures the server makes: NPC_ -> until when this game's own copy of one is put away.
	class Told
	{
	public:
		void On(const Word& a_word, double a_now)
		{
			auto&        until = _until[a_word.base];
			const double to = a_now + a_word.secs + kGrace;
			until = until > to ? until : to;
		}

		// An actor here: a_net its NetId (0: not a networked one), a_form its own form, a_commanded a summon of our player's or of a body here.
		[[nodiscard]] bool PutsAway(std::uint32_t a_form, std::uint32_t a_net, std::uint32_t a_base, bool a_commanded, bool a_disabled, double a_now) const
		{
			if ((a_form >> 24) != 0xFFu || a_net != 0 || !a_commanded || a_disabled) {
				return false;
			}
			const auto it = _until.find(a_base);
			return it != _until.end() && a_now < it->second;
		}

		[[nodiscard]] bool Any() const { return !_until.empty(); }
		void               Clear() { _until.clear(); }

	private:
		std::map<std::uint32_t, double> _until;
	};

	// (r1008, [Experimental] SummonIsAlly) The server's conjured creatures by NetId: the party's allies, whatever this engine calls their copies.
	// The copy is a plain actor of the record (the familiar's factions are the wolf's, 00023ABE), with no commander: every game called it
	// hostile, and the mates' bots and swords went for it. Kept through a save's load: the copy is placed again from the same spawn.
	class Allies
	{
	public:
		void On(const Word& a_word, double a_now) { _until[a_word.netId] = a_now + a_word.secs + kGrace; }

		[[nodiscard]] bool Has(std::uint32_t a_net, double a_now) const
		{
			const auto it = a_net ? _until.find(a_net) : _until.end();
			return it != _until.end() && a_now < it->second;
		}

		// The NetIds still the party's; the ones whose time is over are forgotten.
		std::vector<std::uint32_t> Live(double a_now)
		{
			std::erase_if(_until, [&](const auto& kv) { return a_now >= kv.second; });
			std::vector<std::uint32_t> out;
			for (const auto& kv : _until) {
				out.push_back(kv.first);
			}
			return out;
		}

	private:
		std::map<std::uint32_t, double> _until;
	};
}
