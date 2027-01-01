#pragma once
// The `cells` message and the cell-key arithmetic, free of the game's headers so they can be tested on any host (client/test/sim_cells_test.cpp).
//
//   cells <identity> <space> <cell>...      (server -> game; payload of the `cells` event, or the whole line)
//     identity: the cell set's identity (hex, opaque to the game, echoed back in reports)
//     space:    the space the cells belong to, e.g. "x-0000003C" (an exterior worldspace) or "i-000133C6" (an interior); opaque
//     cell:     "<key>" or "<key>=<digest>" (also "<key>:<digest>"): key "x-<world hex>-<x>_<y>" or "i-<cell hex>", digest 16 hex digits
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <optional>
#include <sstream>
#include <string>
#include <vector>

namespace shieldkin::sim::cells
{
	struct Named
	{
		std::string                                   key;
		std::optional<std::uint64_t>                  digest;
	};

	struct Message
	{
		std::string        identity;
		std::string        space;
		std::vector<Named> cells;
	};

	inline bool ValidKey(const std::string& k)
	{
		unsigned w = 0, x = 0;
		int      a = 0, b = 0;
		char     tail = 0;
		if (k.size() > 2 && k[0] == 'i' && k[1] == '-') {
			return k.size() == 10 && std::sscanf(k.c_str() + 2, "%8x%c", &x, &tail) == 1;
		}
		return k.size() > 4 && k[0] == 'x' && k[1] == '-' && std::sscanf(k.c_str(), "x-%8x-%d_%d%c", &w, &a, &b, &tail) == 3;
	}

	// "cells <identity> <space> <cell>..." or the payload alone ("<identity> <space> <cell>..."). nullopt on a malformed one (no space, a bad key).
	inline std::optional<Message> Parse(const std::string& text)
	{
		std::istringstream in(text);
		std::string        t;
		in >> t;
		Message m;
		if (t == "cells") {
			in >> m.identity;
		} else {
			m.identity = t;
		}
		in >> m.space;
		if (m.identity.empty() || m.space.empty()) {
			return std::nullopt;
		}
		while (in >> t) {
			Named       n;
			const auto  at = t.find_first_of("=:");
			n.key = t.substr(0, at);
			if (!ValidKey(n.key)) {
				return std::nullopt;
			}
			if (at != std::string::npos) {
				const auto d = t.substr(at + 1);
				if (d.empty() || d.size() > 16 || d.find_first_not_of("0123456789abcdefABCDEF") != std::string::npos) {
					return std::nullopt;
				}
				n.digest = std::stoull(d, nullptr, 16);
			}
			m.cells.push_back(std::move(n));
		}
		return m;
	}

	inline std::string ExteriorKey(std::uint32_t world, int x, int y)
	{
		char b[64];
		std::snprintf(b, sizeof b, "x-%08X-%d_%d", world, x, y);
		return b;
	}

	inline std::string InteriorKey(std::uint32_t cell)
	{
		char b[16];
		std::snprintf(b, sizeof b, "i-%08X", cell);
		return b;
	}

	inline int CellOf(float v) { return static_cast<int>(std::floor(v / 4096.0f)); }

	// The keys of the (2 * ring + 1)^2 exterior cells around a position.
	inline std::vector<std::string> Ring(std::uint32_t world, float px, float py, int ring)
	{
		std::vector<std::string> out;
		const int cx = CellOf(px), cy = CellOf(py);
		for (int dx = -ring; dx <= ring; ++dx) {
			for (int dy = -ring; dy <= ring; ++dy) {
				out.push_back(ExteriorKey(world, cx + dx, cy + dy));
			}
		}
		return out;
	}

	inline std::string Hex16(std::uint64_t v)
	{
		char b[24];
		std::snprintf(b, sizeof b, "%016llx", static_cast<unsigned long long>(v));
		return b;
	}
}
