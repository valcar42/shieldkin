#pragma once

// The game's side of the campaign's quest items (server-rs/src/questitems.rs; docs/design/campaigns.md "Quest items belong to the
// campaign"). Engine-free, shared by the client (client/src/QuestCarry.cpp) and the netbot, so the headless runs test the rule the game runs.
//
// A game tells the server every quest object its player holds (`inv <pid> <load|live> <form>@<campaign>@<aliases>...`): after a save load
// ("load"), on connect, on any change and on a heartbeat ("live"). The server answers `camp <tag>` (the campaign held items are tagged
// with) and `want <form> <0|1> <gen> <aliases|-> <why>` (hold exactly that many; idempotent, resent until the next report matches).
// Each held item keeps the campaign it was carried in (the save keeps the tags), so a character can't carry one campaign's quest item
// into another campaign or a realm: the server there sees the other tag and asks for it back.

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <map>
#include <optional>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

namespace sk::net::qitem
{
	inline constexpr std::string_view kNs = "shieldkin.qitem";

	struct Held
	{
		std::uint32_t form{};  // server numbering
		std::string   meta;    // the quest-object aliases it fills ("q:<quest>/<alias>,..."; empty: unknown)
		int           count{ 0 };  // (mq-run round 270, QuestItemCounts) how many the player holds; 0: not told (an older report)
	};

	struct Want
	{
		std::uint32_t form{};
		int           n{};
		std::uint64_t gen{};
		std::string   meta;  // empty: none sent
		std::string   why;   // party | spent | foreign | realm (round 89 also sent carrier, handover, stale)
	};

	inline std::optional<Want> ParseWant(std::string_view a_payload)
	{
		std::istringstream in{ std::string(a_payload) };
		std::string        form, n, gen, meta, why;
		if (!(in >> form >> n >> gen >> meta >> why) || form.size() != 8 || (n != "0" && n != "1")) {
			return std::nullopt;
		}
		char*      end = nullptr;
		const auto f = static_cast<std::uint32_t>(std::strtoul(form.c_str(), &end, 16));
		if (!end || *end || !f) {
			return std::nullopt;
		}
		return Want{ f, n == "1" ? 1 : 0, std::strtoull(gen.c_str(), nullptr, 10), meta == "-" ? std::string() : meta, why };
	}

	// What the game keeps: the campaign tag of each quest item it holds (in the save) and the campaign it is in now (the server's `camp`).
	class Carry
	{
	public:
		void OnCamp(std::string_view a_tag) { _camp = a_tag == "-" ? std::string() : std::string(a_tag); }
		const std::string& Camp() const { return _camp; }
		bool               HaveCamp() const { return !_camp.empty(); }

		// The report for what the player holds now. An untagged item held while in a campaign becomes that campaign's (a pickup, a
		// hand-over, or an item from before the feature); a tagged one keeps its tag, so another campaign's item is reported as such.
		// Tags of items no longer held are dropped.
		std::string Report(std::string_view a_pid, bool a_load, const std::vector<Held>& a_held)
		{
			std::map<std::uint32_t, std::string> keep;
			std::string                          out = std::string(a_pid) + (a_load ? " load" : " live");
			for (const auto& h : a_held) {
				auto it = _tags.find(h.form);
				std::string tag = it != _tags.end() ? it->second : std::string();
				char        buf[16];
				std::snprintf(buf, sizeof buf, "%08X", h.form);
				out += ' ';
				out += buf;
				out += '@';
				out += tag.empty() ? "-" : tag;
				out += '@';
				out += h.meta.empty() ? "-" : h.meta;
				if (h.count > 0) {
					out += '@';
					out += std::to_string(h.count);  // (round 270: the count, so the server sees a duplicate copy)
				}
				if (tag.empty() && !_camp.empty()) {
					tag = _camp;  // (tagged from the next report on: this one is the first the server hears of it)
				}
				keep[h.form] = tag;
			}
			_tags = std::move(keep);
			return out;
		}

		// The tags as text for the save, and back ("<form hex> <tag>" lines).
		std::string SaveText() const
		{
			std::string out;
			for (const auto& [f, t] : _tags) {
				if (!t.empty()) {
					char buf[16];
					std::snprintf(buf, sizeof buf, "%08X ", f);
					out += buf + t + '\n';
				}
			}
			return out;
		}
		void LoadText(std::string_view a_text)
		{
			_tags.clear();
			std::istringstream in{ std::string(a_text) };
			std::string        f, t;
			while (in >> f >> t) {
				if (const auto v = static_cast<std::uint32_t>(std::strtoul(f.c_str(), nullptr, 16)); v && t.size() <= 48) {
					_tags[v] = t;
				}
			}
		}
		void Clear() { _tags.clear(); }

	private:
		std::string                          _camp;
		std::map<std::uint32_t, std::string> _tags;
	};
}
