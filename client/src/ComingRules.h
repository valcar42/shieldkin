#pragma once
// (mq-run round 316, [Experimental] ComingFact) An NPC walking to greet a player, as the server tells it (`shieldkin.story coming`,
// server-rs/src/coming.rs): kept per NPC, latest wins, with when it came, and written into the pilot's eyes as
//   "coming":[{"npc":"00013485","to":2,"eta":612.3,"space":"0000003C","cell":"00000000","pos":[x,y,z],"waits":0,"seq":7,"age":4.1}]
// (tools/linux/wait_coming.py `comings` reads npc, eta, age, space, cell, pos, waits). Engine-free: client/test/coming_rules_test.cpp.
//
// Delivery: a fact stream. The server re-says each walk every 10 s and replays the set to a game that joins or resumes; a line with a
// lower seq than the one kept is old (reordered) and dropped; `<npc> 0` clears it. An entry not heard for kStaleS (three re-says missed:
// a clear lost while this game was away) is dropped.

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <map>
#include <optional>
#include <sstream>
#include <string>
#include <vector>

namespace shieldkin::coming
{
	inline constexpr double kStaleS = 35.0;
	inline constexpr double kRestartS = 12.0;

	struct Coming
	{
		std::uint32_t to{};
		double        eta{};
		std::uint32_t space{};
		std::uint32_t cell{};
		float         pos[3]{};
		int           waits{};
		std::uint32_t seq{};
		double        at{};  // when it came (the caller's clock, seconds)
	};

	struct Parsed
	{
		std::uint32_t         npc{};
		std::optional<Coming> walk;  // empty: cleared
	};

	inline bool Hex(const std::string& s, std::uint32_t& out)
	{
		if (s.empty() || s.size() > 8) {
			return false;
		}
		char* end = nullptr;
		out = static_cast<std::uint32_t>(std::strtoul(s.c_str(), &end, 16));
		return end && *end == '\0';
	}

	// The payload `<npc> <to> <eta> <space> <cell> <x> <y> <z> <waits> <seq>` or `<npc> 0` (wait_coming.parse_fact's grammar).
	inline std::optional<Parsed> Parse(const std::string& a_payload)
	{
		std::istringstream       in(a_payload);
		std::vector<std::string> t;
		for (std::string w; in >> w;) {
			t.push_back(w);
		}
		Parsed p;
		if (t.size() == 2 && t[1] == "0") {
			return Hex(t[0], p.npc) ? std::optional<Parsed>(p) : std::nullopt;
		}
		if (t.size() < 9 || !Hex(t[0], p.npc)) {
			return std::nullopt;
		}
		Coming c;
		char*  end = nullptr;
		c.to = static_cast<std::uint32_t>(std::strtoul(t[1].c_str(), &end, 10));
		c.eta = std::strtod(t[2].c_str(), &end);
		if (!Hex(t[3], c.space) || !Hex(t[4], c.cell)) {
			return std::nullopt;
		}
		for (int k = 0; k < 3; ++k) {
			c.pos[k] = static_cast<float>(std::strtod(t[5 + k].c_str(), &end));
		}
		c.waits = std::atoi(t[8].c_str()) != 0 ? 1 : 0;
		c.seq = t.size() > 9 ? static_cast<std::uint32_t>(std::strtoul(t[9].c_str(), &end, 10)) : 0;
		p.walk = c;
		return p;
	}

	// The kept set: NPC -> its latest walk.
	struct Kept
	{
		std::map<std::uint32_t, Coming> walks;

		// Take one line at `a_now`. False: not a coming line, or older than the one kept.
		bool Take(const std::string& a_payload, double a_now)
		{
			auto p = Parse(a_payload);
			if (!p) {
				return false;
			}
			if (!p->walk) {
				return walks.erase(p->npc) > 0;
			}
			auto it = walks.find(p->npc);
			// (an older line reordered behind a newer one is dropped; a lower seq after a re-say's interval is a restarted server's)
			if (it != walks.end() && p->walk->seq != 0 && p->walk->seq < it->second.seq && a_now - it->second.at < kRestartS) {
				return false;
			}
			p->walk->at = a_now;
			walks[p->npc] = *p->walk;
			return true;
		}

		void Expire(double a_now)
		{
			for (auto it = walks.begin(); it != walks.end();) {
				it = a_now - it->second.at > kStaleS ? walks.erase(it) : std::next(it);
			}
		}

		// The eyes' "coming" array at `a_now` (age: seconds since it came).
		std::string Json(double a_now) const
		{
			std::string out = "[";
			char        buf[320];
			for (const auto& [npc, c] : walks) {
				std::snprintf(buf, sizeof(buf),
					"%s{\"npc\":\"%08X\",\"to\":%u,\"eta\":%.1f,\"space\":\"%08X\",\"cell\":\"%08X\",\"pos\":[%.0f,%.0f,%.0f],\"waits\":%d,\"seq\":%u,\"age\":%.1f}",
					out.size() > 1 ? "," : "", npc, c.to, c.eta, c.space, c.cell, c.pos[0], c.pos[1], c.pos[2], c.waits, c.seq, a_now - c.at);
				out += buf;
			}
			return out + "]";
		}
	};
}
