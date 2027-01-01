#pragma once
// (r1020, class AD part 3(c); [Experimental] UnresolvedLoud) The rules of the one funnel for a word of the server's this game cannot apply
// (Unresolved.h; docs/re/WIRE.md). Engine-free: client/test/unresolved_rules_test.cpp.
//
// The line, read by tools/linux/gym/gamerun.py: `unresolved: <word> names <ID>: <kind>: <why>`, once per (word, id, kind).

#include "ServerMadeRules.h"

#include <cstdint>
#include <cstdio>
#include <string>
#include <string_view>
#include <unordered_set>

namespace shieldkin::unresolved
{
	enum class Kind : std::uint8_t
	{
		kNotHereYet,  // a real thing this game has not loaded: legitimate. The why says whether the word is held or LOST
		kCannot,      // it can never be here: an unknown record, a wrong type, an unread token, an id kind the word may not carry
	};
	constexpr std::string_view Name(Kind a_k) { return a_k == Kind::kCannot ? "CANNOT BE HERE" : "not here yet"; }

	// The kinds of id a word's path here can look up.
	enum Carries : unsigned
	{
		kPlaced = 1,   // a placed reference
		kSpawn = 2,    // FE......: a spawn's NetId
		kStory = 4,    // FD......: a character a quest created
		kPlayer = 8,   // 7F0000nn: a player
		kAnyActor = kPlaced | kSpawn | kStory,
	};

	// What this game has under the id (a form's own number, after the load order's map).
	enum class Found : std::uint8_t
	{
		kNothing,
		kOther,  // a form, of a type the word may not name
		kRight,  // the right type (its 3D may not be built)
	};

	struct Verdict
	{
		Kind             kind{};
		std::string_view why;
		bool             operator==(const Verdict&) const = default;
	};

	// A reference the word names, that its look-up could not give or could not use. a_mapped: the server's load order is known here. a_local: the id
	// in this game's numbering (0: its plugin is not here).
	// The limit: a placed reference in no loaded cell is not in memory, and neither is one no plugin has: both are `not here yet`.
	constexpr Verdict OfRef(std::uint32_t a_id, unsigned a_carries, bool a_mapped, std::uint32_t a_local, Found a_found)
	{
		if (a_id == 0) {
			return { Kind::kCannot, "no id" };
		}
		if ((a_id >> 24) == 0x7F) {
			return a_carries & kPlayer ? Verdict{ Kind::kNotHereYet, "that player has no body here" } : Verdict{ Kind::kCannot, "a player, which this word may not name" };
		}
		if (servermade::StoryMade(a_id)) {
			return a_carries & kStory ? Verdict{ Kind::kNotHereYet, "a quest's created character with no body here, or its 3D not loaded" } :
			                            Verdict{ Kind::kCannot, "a quest's created character (FD), which this word's path cannot find" };
		}
		if (servermade::NetId(a_id)) {
			return a_carries & kSpawn ? Verdict{ Kind::kNotHereYet, "a spawn with no copy here, or its 3D not loaded" } : Verdict{ Kind::kCannot, "a spawn (FE), which this word's path cannot find" };
		}
		if (servermade::Runtime(a_id)) {
			return { Kind::kCannot, "a run-time id (FF): one game's own" };
		}
		if (a_id == 0x14) {
			return { Kind::kCannot, "the player's own reference: each game has another player there" };
		}
		if (!a_mapped) {
			return { Kind::kNotHereYet, "the server's load order is not known yet" };
		}
		if (a_local == 0) {
			return { Kind::kCannot, "its plugin is not in this game" };
		}
		return a_found == Found::kOther   ? Verdict{ Kind::kCannot, "a form of the wrong type here" } :
		       a_found == Found::kNothing ? Verdict{ Kind::kNotHereYet, "not in memory" } :
		                                    Verdict{ Kind::kNotHereYet, "its 3D is not loaded" };
	}

	// A record (a base, a quest, a faction): in memory from the start of the game on, so one that is missing never comes.
	constexpr Verdict OfRecord(std::uint32_t a_id, bool a_mapped, std::uint32_t a_local, Found a_found)
	{
		if (a_id == 0) {
			return { Kind::kCannot, "no id" };
		}
		if (servermade::Made(a_id) || servermade::Runtime(a_id)) {
			return { Kind::kCannot, "a run-time id where a record is asked" };
		}
		if (!a_mapped) {
			return { Kind::kNotHereYet, "the server's load order is not known yet" };
		}
		if (a_local == 0) {
			return { Kind::kCannot, "its plugin is not in this game" };
		}
		return a_found == Found::kNothing ? Verdict{ Kind::kCannot, "no such record in this game" } : Verdict{ Kind::kCannot, "a record of the wrong type here" };
	}

	// What was said, for the life of a session (a new session or a loaded save starts over). Bounded: kLines lines a kind and kKept ids in all;
	// past either nothing is said by id, and the count goes on: said at each doubling (`Total`).
	class Book
	{
	public:
		static constexpr std::size_t kLines[2]{ 256, 1024 };  // (by Kind: a join's ledger names thousands of things in other cells)
		static constexpr std::size_t kKept = 16384;

		enum class Say : std::uint8_t
		{
			kNothing,  // said before, or past the cap
			kLine,
			kTotal,    // past the cap, and the count has doubled: the total only
		};
		Say Take(std::string_view a_word, std::uint32_t a_id, Kind a_kind)
		{
			const auto k = static_cast<std::size_t>(a_kind);
			if (_seen.size() >= kKept && !_seen.contains(Key(a_word, a_id, a_kind))) {
				return Counted(k);  // (not kept: one id may be counted more than once from here on)
			}
			if (!_seen.insert(Key(a_word, a_id, a_kind)).second) {
				return Say::kNothing;
			}
			return Counted(k);
		}
		std::size_t Count(Kind a_kind) const { return _count[static_cast<std::size_t>(a_kind)]; }
		void        Clear() { _seen.clear(), _count[0] = _count[1] = 0, _next[0] = kLines[0] * 2, _next[1] = kLines[1] * 2; }

	private:
		static std::uint64_t Key(std::string_view a_word, std::uint32_t a_id, Kind a_kind)
		{
			std::uint64_t h = 0xCBF29CE484222325u;
			const auto    add = [&h](std::uint8_t a_b) { h = (h ^ a_b) * 0x100000001B3u; };
			for (const char c : a_word) {
				add(static_cast<std::uint8_t>(c));
			}
			for (int s = 0; s < 32; s += 8) {
				add(static_cast<std::uint8_t>(a_id >> s));
			}
			add(static_cast<std::uint8_t>(a_kind));
			return h;
		}
		Say Counted(std::size_t a_k)
		{
			if (++_count[a_k] <= kLines[a_k]) {
				return Say::kLine;
			}
			if (_count[a_k] < _next[a_k]) {
				return Say::kNothing;
			}
			_next[a_k] *= 2;
			return Say::kTotal;
		}
		std::unordered_set<std::uint64_t> _seen;
		std::size_t                       _count[2]{};
		std::size_t                       _next[2]{ kLines[0] * 2, kLines[1] * 2 };
	};

	inline std::string Line(std::string_view a_word, std::uint32_t a_id, Kind a_kind, std::string_view a_why)
	{
		char id[9];
		std::snprintf(id, sizeof id, "%08X", static_cast<unsigned>(a_id));
		return std::string("unresolved: ").append(a_word).append(" names ").append(id).append(": ").append(Name(a_kind)).append(": ").append(a_why);
	}
	// `unresolved: total <n> <kind> (past the cap of <m> lines)`
	inline std::string Total(Kind a_kind, std::size_t a_n)
	{
		return "unresolved: total " + std::to_string(a_n) + " " + std::string(Name(a_kind)) + " (past the cap of " +
		       std::to_string(Book::kLines[static_cast<std::size_t>(a_kind)]) + " lines)";
	}

	// For a payload that does not parse: the first 8-digit hex word of it (0: none), so the line names what can be named.
	inline std::uint32_t FirstId(std::string_view a_p)
	{
		const auto hex = [](char c) { return (c >= '0' && c <= '9') || (c >= 'A' && c <= 'F') || (c >= 'a' && c <= 'f'); };
		for (std::size_t i = 0; i < a_p.size();) {
			std::size_t n = 0;
			while (i + n < a_p.size() && hex(a_p[i + n])) {
				++n;
			}
			if (n == 8) {
				return static_cast<std::uint32_t>(std::strtoul(std::string(a_p.substr(i, 8)).c_str(), nullptr, 16));
			}
			i += n + 1;
		}
		return 0;
	}

	// Whether a token of `npc server` is read to its end: `FORM`, `FORM:SCALE` or `FORM@QUEST.ALIAS` (class AB: the rest was ignored).
	inline bool WholeListed(const std::string& a_t)
	{
		char*      end = nullptr;
		const auto form = std::strtoul(a_t.c_str(), &end, 16);
		if (form == 0 || end == a_t.c_str()) {
			return false;
		}
		if (*end == ':') {
			const char* from = end + 1;
			const float s = std::strtof(from, &end);
			return end != from && *end == '\0' && s > 0.01f && s < 100.0f;
		}
		if (*end == '@') {
			if (servermade::NameIn(a_t).alias < 0) {
				return false;
			}
			std::strtoul(end + 1, &end, 16);
			if (*end != '.') {
				return false;
			}
			std::strtol(end + 1, &end, 10);
		}
		return *end == '\0';
	}

	// Whether `fight group`'s payload is `<npc> <id,id,..|->`, whole.
	inline bool WholeGroup(std::string_view a_p)
	{
		const auto sp = a_p.find(' ');
		return FirstId(a_p.substr(0, sp)) != 0 && sp != std::string_view::npos && sp + 1 < a_p.size() &&
		       (a_p.substr(sp + 1) == "-" || a_p.find_first_not_of("0123456789,", sp + 1) == std::string_view::npos);
	}

	// A `coop` word (Coop.cpp Handle) whose count of fields fits none of the shapes its branch takes: it matched no branch and was gone.
	constexpr bool CoopMisshapen(std::string_view a_name, std::size_t a_fields)
	{
		return a_name == "down" ? a_fields < 2 :
		       a_name == "reviving" || a_name == "up" ? a_fields != 3 :
		       a_name == "spot"                       ? a_fields != 7 :
		       a_name == "soul"                       ? a_fields != 2 :
		       a_name == "hit"                        ? a_fields != 4 && a_fields != 5 :
		                                                false;
	}

	// ([Experimental] FightHpHeld) The server's health of a foe with no body here: kept to be shown when it has one. 0: forgotten, as before, so
	// the body came at full health and stood so until the next blow.
	// a_age: seconds since it was told. A foe nobody has struck for this long may have been made whole by a reset the server tells no share for.
	inline constexpr double kShareKept = 60.0;
	constexpr bool KeepsShare(bool a_gate, bool a_here, float a_share, double a_age) { return a_gate && !a_here && a_share > 0.0f && a_age <= kShareKept; }
}
