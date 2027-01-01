#pragma once

// Grudges (docs/design/coop-balance.md section 12; the rules are the server's, server-rs/src/grudges.rs): the wire formats of its ModEvents in
// namespace sk::net::coop::kNs, engine-free so the game, the test bot and the unit tests share one. Everything is a line of text.
//
//   game -> server   tac "<tag> [arg]"       school <fire|frost|shock|destr|conj|resto|alter|illus> | shout | heal | armor <heavy|light|none>
//                                            | range <units> | level <n> | day <game days passed> | char <name> | area <wild|town|interior|scene>
//                    surv "<id> <base> <level> <flags> <x> <y> <z> <space> <fled>"
//                                            flags: 1 placed ref, 2 spawn (NetId), 4 exterior, 8 story (refused by the server)
//                    hunt_placed "<hunt> <netid:base,...>"      hunt_denied "<hunt> <reason>"
//   server -> host   hunt "<hunt> <space> <x> <y> <z> <yaw> <band> S <base> <ref|0> <fled> <cautious> C <counters,..|-> M <base>:<c|o>:<tag> ..."
//   server -> all    hunt_roster "<hunt> <netid:base:c|o,...>"      hunt_end "<hunt>"

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <format>
#include <optional>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

namespace sk::net::grudge
{
	inline std::vector<std::string> Words(std::string_view a_s)
	{
		std::vector<std::string> out;
		std::istringstream       in{ std::string(a_s) };
		for (std::string w; in >> w;) {
			out.push_back(w);
		}
		return out;
	}

	inline std::uint32_t Hex(const std::string& a_s)
	{
		char*      end = nullptr;
		const auto v = std::strtoul(a_s.c_str(), &end, 16);
		return end && *end == '\0' ? static_cast<std::uint32_t>(v) : 0u;
	}

	inline std::vector<std::string> Split(const std::string& a_s, char a_sep)
	{
		std::vector<std::string> out;
		std::size_t              at = 0;
		for (;;) {
			const auto i = a_s.find(a_sep, at);
			out.push_back(a_s.substr(at, i == std::string::npos ? std::string::npos : i - at));
			if (i == std::string::npos) {
				break;
			}
			at = i + 1;
		}
		return out;
	}

	// ---- game -> server ----

	enum SurvFlag : unsigned
	{
		kPlaced = 1,    // a placed reference the game can find again
		kSpawn = 2,     // an actor that exists as a NetId spawn (its levelled base is its identity)
		kExterior = 4,
		kStory = 8,
	};

	inline std::string Surv(std::uint32_t a_id, std::uint32_t a_base, int a_level, unsigned a_flags, float a_x, float a_y, float a_z, std::uint32_t a_space, bool a_fled)
	{
		return std::format("{:08X} {:08X} {} {} {:.0f} {:.0f} {:.0f} {:08X} {}", a_id, a_base, a_level, a_flags, a_x, a_y, a_z, a_space, a_fled ? 1 : 0);
	}

	inline std::string Placed(std::uint32_t a_hunt, const std::vector<std::pair<std::uint32_t, std::uint32_t>>& a_netIdBase)
	{
		std::string s = std::to_string(a_hunt) + " ";
		for (std::size_t i = 0; i < a_netIdBase.size(); ++i) {
			s += std::format("{}{:08X}:{:08X}", i ? "," : "", a_netIdBase[i].first, a_netIdBase[i].second);
		}
		return s;
	}

	// ---- server -> host: the hunt ----

	struct Counter
	{
		std::string   kind;  // res | ward | shield | detect
		std::string   element;
		int           grade{ 0 };
		std::uint32_t form{ 0 };
	};

	struct Member
	{
		std::uint32_t base{ 0 };
		bool          counter{ false };
		std::string   tag;
	};

	struct Hunt
	{
		std::uint32_t        id{ 0 }, space{ 0 }, survBase{ 0 }, survRef{ 0 };
		float                x{ 0 }, y{ 0 }, z{ 0 }, yaw{ 0 };
		int                  band{ 1 };
		bool                 fled{ false };
		int                  cautious{ 0 };
		std::vector<Counter> counters;  // the survivor's own (part A)
		std::vector<Member>  members;   // the squad (part C): unmodified actors from the vanilla levelled lists
	};

	inline std::optional<Hunt> ParseHunt(std::string_view a_payload)
	{
		const auto w = Words(a_payload);
		if (w.size() < 16 || w[7] != "S" || w[12] != "C" || w[14] != "M") {
			return std::nullopt;
		}
		Hunt h;
		h.id = static_cast<std::uint32_t>(std::strtoul(w[0].c_str(), nullptr, 10));
		h.space = Hex(w[1]);
		h.x = static_cast<float>(std::atof(w[2].c_str()));
		h.y = static_cast<float>(std::atof(w[3].c_str()));
		h.z = static_cast<float>(std::atof(w[4].c_str()));
		h.yaw = static_cast<float>(std::atof(w[5].c_str()));
		h.band = std::atoi(w[6].c_str());
		h.survBase = Hex(w[8]);
		h.survRef = Hex(w[9]);  // "00000000" parses to 0: no ref
		h.fled = w[10] == "1";
		h.cautious = std::atoi(w[11].c_str());
		if (!h.id || !h.survBase || h.band < 1) {
			return std::nullopt;
		}
		if (w[13] != "-") {
			for (const auto& c : Split(w[13], ',')) {
				const auto p = Split(c, ':');
				Counter    k;
				if (p.size() == 4 && p[0] == "res") {
					k = { "res", p[1], std::atoi(p[2].c_str()), Hex(p[3]) };
				} else if (p.size() == 2 && (p[0] == "ward" || p[0] == "shield" || p[0] == "detect")) {
					k = { p[0], "", 0, Hex(p[1]) };
				} else {
					return std::nullopt;
				}
				if (!k.form) {
					return std::nullopt;
				}
				h.counters.push_back(k);
			}
		}
		for (std::size_t i = 15; i < w.size(); ++i) {
			if (w[i] == "-") {
				continue;
			}
			const auto p = Split(w[i], ':');
			if (p.size() != 3 || (p[1] != "c" && p[1] != "o") || !Hex(p[0])) {
				return std::nullopt;
			}
			h.members.push_back({ Hex(p[0]), p[1] == "c", p[2] });
		}
		return h;
	}

	// ---- server -> all: who the squad is ----

	struct RosterEntry
	{
		std::uint32_t netId{ 0 }, base{ 0 };
		bool          counter{ false };
	};

	struct Roster
	{
		std::uint32_t            hunt{ 0 };
		std::vector<RosterEntry> entries;  // the survivor first
	};

	inline std::optional<Roster> ParseRoster(std::string_view a_payload)
	{
		const auto w = Words(a_payload);
		if (w.size() != 2) {
			return std::nullopt;
		}
		Roster r;
		r.hunt = static_cast<std::uint32_t>(std::strtoul(w[0].c_str(), nullptr, 10));
		for (const auto& item : Split(w[1], ',')) {
			const auto p = Split(item, ':');
			if (p.size() != 3 || !Hex(p[0]) || !Hex(p[1])) {
				return std::nullopt;
			}
			r.entries.push_back({ Hex(p[0]), Hex(p[1]), p[2] == "c" });
		}
		return r.hunt && !r.entries.empty() ? std::optional<Roster>(r) : std::nullopt;
	}
}
