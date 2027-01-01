#pragma once

// Party calls (docs/design/party-calls.md): what one player says to the others ("Wait!", "Follow me!", "MEDIC!"), a
// fixed vocabulary bots and people share (tools/train/party.py CALLS: the same names, the same order). Carried as a
// ModEvent (ns kPartyNs, name kPartyCall), relayed to the whole party by the server as any ModEvent is; its payload a
// line of text: "<call> <x> <y> <z> <heading> <target>" (feet, compass heading in radians, the target's form id in hex
// or 0).

#include <array>
#include <charconv>
#include <cstdint>
#include <cstdio>
#include <optional>
#include <string>
#include <string_view>

namespace sk::net::party
{
	inline constexpr std::string_view kPartyNs = "shieldkin.party";
	inline constexpr std::string_view kPartyCall = "call";

	// (tools/train/party.py CALLS, in its order: a brain's call action k is kCalls[k - 1])
	inline constexpr std::array<std::string_view, 11> kCalls = { "wait", "come", "follow_me", "following", "go_ahead", "target",
		"help", "ok", "medic", "down", "errand" };
	// What the HUD shows for each
	inline constexpr std::array<std::string_view, 11> kSay = { "Wait!", "Come back, show me!", "Follow me!", "I'm following you",
		"Go on ahead", "Target this one!", "Help me!", "OK", "MEDIC! I need a heal", "I'm down!", "I'm going on ahead / I'll check this" };

	inline int CallIndex(std::string_view a_name)
	{
		for (std::size_t i = 0; i < kCalls.size(); ++i) {
			if (kCalls[i] == a_name) {
				return static_cast<int>(i);
			}
		}
		return -1;
	}

	struct Call
	{
		int           kind{ -1 };  // index into kCalls
		float         x{}, y{}, z{};
		float         heading{};
		std::uint32_t target{};    // a form id (the enemy targeted; for help/medic/down the caller's own), 0: none
	};

	inline std::string ToPayload(const Call& a_c)
	{
		char buf[128];
		std::snprintf(buf, sizeof(buf), "%s %.0f %.0f %.0f %.3f %08X", std::string(kCalls.at(static_cast<std::size_t>(a_c.kind))).c_str(),
			a_c.x, a_c.y, a_c.z, a_c.heading, a_c.target);
		return buf;
	}

	inline std::optional<Call> FromPayload(std::string_view a_s)
	{
		Call        c;
		char        name[32]{};
		unsigned    target = 0;
		const auto  s = std::string(a_s);
		if (std::sscanf(s.c_str(), "%31s %f %f %f %f %x", name, &c.x, &c.y, &c.z, &c.heading, &target) != 6) {
			return std::nullopt;
		}
		c.kind = CallIndex(name);
		c.target = target;
		return c.kind < 0 ? std::nullopt : std::optional<Call>(c);
	}
}
