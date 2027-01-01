#include "SimCells.h"

#include "Quests.h"
#include "SimCellsParse.h"
#include "sim/sk_bake.h"

#include <format>
#include <map>
#include <set>

namespace shieldkin::sim::cells
{
	namespace
	{
		struct Cell
		{
			std::string                  key;
			std::optional<std::uint64_t> expected;
			int                          state = 0;  // 0 asked/pending, 1 ready and matching, 2 mismatch, 3 unbuildable
			std::uint64_t                ours = 0;
		};

		struct Space
		{
			std::string       identity;
			std::vector<Cell> cells;
			bool              wasReady = false;
		};

		bool                          g_on = true;
		bool                          g_started = false;
		int                           g_ring = 2;
		std::string                   g_data = "Data";
		std::string                   g_cache = "Data/SKSE/Plugins/ShieldKin/bake";
		std::map<std::string, Space>  g_spaces;
		std::set<std::string>         g_asked;     // every key given to sk_bake_request
		std::set<std::string>         g_reported;  // keys whose outcome went to the server
		std::string                   g_ringAt;    // the player cell the last ring was asked for
		double                        g_nextPoll = 0.0;
		std::map<std::string, std::pair<int, std::uint64_t>> g_ringState;  // ring cells (not named): last status, for the log

		void Start()
		{
			if (g_started) {
				return;
			}
			g_started = true;
			const auto r = sk_bake_start(g_data.c_str(), g_cache.c_str());
			logger::info("cells: bake worker start {} (data '{}', cache '{}')", r, g_data, g_cache);
		}

		void Ask(const std::string& key)
		{
			if (!g_asked.insert(key).second) {
				return;
			}
			if (sk_bake_request(key.c_str()) != 0) {
				logger::warn("cells: could not ask for {}", key);
			}
		}

		bool Allowed() { return g_on; }
	}

	void Init()
	{
		const char* ini = "Data/SKSE/Plugins/ShieldKin.ini";
		g_on = GetPrivateProfileIntA("Sim", "BakeCells", 1, ini) != 0;
		g_ring = static_cast<int>(GetPrivateProfileIntA("Sim", "BakeRing", 2, ini));
		char buf[1024]{};
		if (GetPrivateProfileStringA("Sim", "BakeData", "", buf, sizeof buf, ini) > 0) {
			g_data = buf;
		}
		buf[0] = 0;
		if (GetPrivateProfileStringA("Sim", "BakeCache", "", buf, sizeof buf, ini) > 0) {
			g_cache = buf;
		}
		logger::info("cells: {} (ring {})", g_on ? "on" : "off ([Sim] BakeCells=0)", g_ring);
	}

	bool Enabled() { return g_on; }

	bool OnEvent(std::string_view name, const std::string& payload)
	{
		if (name != "cells") {
			return false;
		}
		if (!Allowed()) {
			return true;
		}
		const auto m = Parse(payload);
		if (!m) {
			logger::warn("cells: unreadable message '{}'", payload.substr(0, 120));
			return true;
		}
		Start();
		Space sp;
		sp.identity = m->identity;
		for (const auto& n : m->cells) {
			Cell c;
			c.key = n.key;
			c.expected = n.digest;
			sp.cells.push_back(c);
			Ask(n.key);
		}
		logger::info("cells: space {} named {} cells (identity {}): baking", m->space, sp.cells.size(), m->identity);
		g_spaces[m->space] = std::move(sp);
		return true;
	}

	void Update(double now, const Sender& send)
	{
		if (!Allowed()) {
			return;
		}
		// the ring around the player: asked for when the player changes cell, once the worker is running
		if (g_started || !g_spaces.empty()) {
			auto* p = RE::PlayerCharacter::GetSingleton();
			auto* cell = p ? p->GetParentCell() : nullptr;
			if (p && cell) {
				std::string at;
				std::vector<std::string> keys;
				if (cell->IsInteriorCell()) {
					at = InteriorKey(quests::ToServer(cell->GetFormID()));
					keys.push_back(at);
				} else if (auto* ws = p->GetWorldspace()) {
					const auto pos = p->GetPosition();
					const auto w = quests::ToServer(ws->GetFormID());
					keys = Ring(w, pos.x, pos.y, g_ring);
					at = ExteriorKey(w, CellOf(pos.x), CellOf(pos.y));
				}
				if (!at.empty() && at != g_ringAt) {
					g_ringAt = at;
					Start();
					for (const auto& k : keys) {
						Ask(k);
					}
				}
			}
		}
		if (now < g_nextPoll) {
			return;
		}
		g_nextPoll = now + 0.25;
		// every cell asked for: its status (a ring cell is logged when it changes, a named one is reported to the server)
		std::set<std::string> named;
		for (auto& [name, sp] : g_spaces) {
			for (auto& c : sp.cells) {
				named.insert(c.key);
				if (c.state == 1 || c.state == 3) {
					continue;
				}
				std::uint64_t d = 0;
				const auto    st = sk_bake_status(c.key.c_str(), &d);
				if (st == SK_BAKE_READY) {
					c.ours = d;
					if (c.expected && *c.expected != d) {
						if (c.state != 2) {
							c.state = 2;
							logger::warn("cells: {} built here as {} but the server has {}: following the server in {}", c.key, Hex16(d), Hex16(*c.expected), name);
							send("cell-mismatch", c.key + " " + Hex16(d) + " " + Hex16(*c.expected));
						}
					} else {
						c.state = 1;
						logger::info("cells: {} ready, digest {}", c.key, Hex16(d));
						send("cell-ready", c.key + " " + Hex16(d));
					}
				} else if (st == SK_BAKE_UNBUILDABLE) {
					c.state = 3;
					logger::warn("cells: {} cannot be built from this install", c.key);
					send("cell-unbuildable", c.key);
				}
			}
			const bool ready = Ready(name);
			if (ready != sp.wasReady) {
				sp.wasReady = ready;
				logger::info("cells: space {} {} (identity {}): {}", name, ready ? "ready" : "not ready", sp.identity, ready ? "predicting here" : "following the server here");
			}
		}
		for (const auto& k : g_asked) {
			if (named.count(k)) {
				continue;
			}
			std::uint64_t d = 0;
			const auto    st = sk_bake_status(k.c_str(), &d);
			auto&         last = g_ringState[k];
			if (st != last.first) {
				last = { st, d };
				if (st == SK_BAKE_READY) {
					logger::info("cells: {} ready, digest {} (ahead of the player)", k, Hex16(d));
				} else if (st == SK_BAKE_UNBUILDABLE) {
					logger::info("cells: {} has nothing to build here", k);
				}
			}
		}
	}

	bool Ready(std::string_view space)
	{
		if (!Allowed()) {
			return false;
		}
		const auto it = g_spaces.find(std::string(space));
		if (it == g_spaces.end() || it->second.cells.empty()) {
			return false;
		}
		for (const auto& c : it->second.cells) {
			if (c.state != 1) {
				return false;
			}
		}
		return true;
	}

	void Reset()
	{
		g_spaces.clear();
		g_reported.clear();
		g_ringAt.clear();
		g_ringState.clear();
		g_nextPoll = 0.0;
		// the worker, its cache and the cells already asked for stay: a cell built once is built
	}

	std::string Status()
	{
		std::string s;
		for (const auto& [name, sp] : g_spaces) {
			int ok = 0, bad = 0;
			for (const auto& c : sp.cells) {
				(c.state == 1 ? ok : bad)++;
			}
			s += std::format("{}: {}/{} built{}; ", name, ok, sp.cells.size(), bad ? std::format(" ({} pending, mismatched or unbuildable)", bad) : std::string());
		}
		return s.empty() ? "no space named yet" : s;
	}
}
