#pragma once
// (r1018, class AD) The pure parse of the server's words that name something: one function a word, used by the client and, compiled natively,
// by client/test/word_parity_test.cpp on the words a real server sent (tools/test/word_parity.py). Lifted from the callers as they were:
// nothing here decides, looks up or logs. docs/re/WIRE.md has the table of every word.

#include "ServerMadeRules.h"

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <optional>
#include <set>
#include <sstream>
#include <string>
#include <utility>
#include <vector>

namespace shieldkin::words
{
	inline std::uint32_t Hex(const std::string& a_s) { return static_cast<std::uint32_t>(std::strtoul(a_s.c_str(), nullptr, 16)); }

	// `shieldkin.npc server`, one token: `FORM`, `FORM:SCALE`, `FORM@QUEST.ALIAS` or `FORM:SCALE@QUEST.ALIAS` (main.rs puppets_tokens). scale 0: none said.
	struct Listed
	{
		std::uint32_t         form{};
		float                 scale{};
		servermade::AliasName name{};
	};
	inline Listed ParseListed(const std::string& a_token)
	{
		Listed     o;
		char*      end = nullptr;
		o.form = static_cast<std::uint32_t>(std::strtoul(a_token.c_str(), &end, 16));
		if (end && *end == ':') {
			if (const float sc = std::strtof(end + 1, nullptr); sc > 0.01f && sc < 100.0f) {
				o.scale = sc;
			}
		}
		o.name = servermade::NameIn(a_token);
		return o;
	}

	// `shieldkin.npc place`, one token: `FORM:SPACE:X:Y:Z`
	struct Place
	{
		std::uint32_t form{}, space{};
		float         x{}, y{}, z{};
	};
	inline std::optional<Place> ParsePlace(const std::string& a_token)
	{
		unsigned f = 0, sp = 0;
		Place    p;
		if (std::sscanf(a_token.c_str(), "%x:%x:%f:%f:%f", &f, &sp, &p.x, &p.y, &p.z) != 5) {
			return std::nullopt;
		}
		p.form = f, p.space = sp;
		return p;
	}

	// `shieldkin.npc fly`: `<FORM> <state> [<x> <y> <z>]`
	struct Fly
	{
		std::uint32_t form{};
		int           state{ -1 };
	};
	inline std::optional<Fly> ParseFly(const std::string& a_payload)
	{
		std::istringstream in(a_payload);
		std::string        f;
		int                state = -1;
		if (!(in >> f >> state)) {
			return std::nullopt;
		}
		return Fly{ Hex(f), state };
	}

	// `shieldkin.ride hitch` and `riders`, one item (between the `;`): `<who> <on> <x> <y> <z> <angle>`
	struct RideRow
	{
		std::uint32_t first{}, second{};
		float         x{}, y{}, z{}, angle{};
	};
	inline std::optional<RideRow> ParseRideRow(const std::string& a_item)
	{
		std::istringstream one(a_item);
		std::string        a, b;
		RideRow            r;
		if (!(one >> a >> b >> r.x >> r.y >> r.z >> r.angle)) {
			return std::nullopt;
		}
		r.first = Hex(a), r.second = Hex(b);
		return r;
	}

	// `shieldkin.scene playing`, one token after the sequence number: `SCENE:QUEST:PHASE`
	struct Playing
	{
		std::uint32_t scene{}, quest{};
		int           phase{};
	};
	inline std::optional<Playing> ParsePlaying(const std::string& a_token)
	{
		unsigned scene = 0, quest = 0;
		int      phase = 0;
		if (std::sscanf(a_token.c_str(), "%x:%x:%d", &scene, &quest, &phase) != 3) {
			return std::nullopt;
		}
		return Playing{ scene, quest, phase };
	}

	// `shieldkin.fight group`: `<npc> <id,id,..|->` (no ids: its fight is over)
	struct Group
	{
		std::uint32_t           npc{};
		std::set<std::uint16_t> ids;
	};
	inline Group ParseGroup(const std::string& a_payload)
	{
		Group      g;
		const auto sp = a_payload.find(' ');
		g.npc = Hex(a_payload.substr(0, sp));
		if (sp != std::string::npos) {
			const std::string rest = a_payload.substr(sp + 1);
			for (std::size_t i = 0; i < rest.size();) {
				const auto c = rest.find(',', i);
				const auto t = rest.substr(i, c == std::string::npos ? std::string::npos : c - i);
				if (!t.empty() && t != "-") {
					g.ids.insert(static_cast<std::uint16_t>(std::strtoul(t.c_str(), nullptr, 10)));
				}
				if (c == std::string::npos) {
					break;
				}
				i = c + 1;
			}
		}
		return g;
	}

	// `shieldkin.coop npchit`, already split at its spaces: `<npc> <victim> <damage> <kind> <owner>:<id>`
	struct NpcHit
	{
		std::uint32_t npc{};
		std::uint16_t victim{};
		float         damage{};
		std::uint16_t owner{};
		std::uint32_t id{};
	};
	inline std::optional<NpcHit> ParseNpcHit(const std::vector<std::string>& a_w)
	{
		const auto c = a_w.size() == 5 ? a_w[4].find(':') : std::string::npos;
		if (c == std::string::npos) {
			return std::nullopt;
		}
		NpcHit h;
		h.npc = Hex(a_w[0]);
		h.victim = static_cast<std::uint16_t>(std::strtoul(a_w[1].c_str(), nullptr, 10));
		h.damage = std::strtof(a_w[2].c_str(), nullptr);
		h.owner = static_cast<std::uint16_t>(std::strtoul(a_w[4].c_str(), nullptr, 10));
		h.id = static_cast<std::uint32_t>(std::strtoul(a_w[4].c_str() + c + 1, nullptr, 10));
		return h;
	}

	// `shieldkin.grants grant`, already split at its spaces: `<campaign> <n> <quest> <stage> <kind> <scope> <args...>` (campaign: still encoded)
	struct Grant
	{
		std::string   campaign;
		std::uint64_t n{};
		std::uint32_t quest{};
		std::uint16_t stage{};
		std::string   kind, scope, args;
	};
	inline std::optional<Grant> ParseGrant(const std::vector<std::string>& a_t)
	{
		if (a_t.size() < 7) {
			return std::nullopt;
		}
		Grant g;
		g.campaign = a_t[0];
		g.n = std::strtoull(a_t[1].c_str(), nullptr, 10);
		g.quest = Hex(a_t[2]);
		g.stage = static_cast<std::uint16_t>(std::atoi(a_t[3].c_str()));
		g.kind = a_t[4];
		g.scope = a_t[5];
		for (std::size_t k = 6; k < a_t.size(); ++k) {
			g.args += (k > 6 ? " " : "") + a_t[k];
		}
		return g;
	}
}
