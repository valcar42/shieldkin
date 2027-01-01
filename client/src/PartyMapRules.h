#pragma once

// (r1093; [Experimental] MarksNewRun, TripsFromParty) The party's map markers as this game keeps them, engine-free: client/test/party_map_test.cpp
// runs it (tools/test/test_party_map.py). StatePipe.cpp `mark` gathers the engine's facts and carries out the answers.
//
// The cause (build 473, mq105-10-travel-2148): the book outlived the server that told it. travel-land-high-hrothgar put Ivarstead (00017791) and
// High Hrothgar (00016352) in the party's set of its own server; the gym started a new one from mqrun-04-mq104, whose set is 21 markers and neither
// of those. 9 s after `a new run of the server: the old ledger forgotten here` every game put both on its map again (`party map: 00017791 is the
// party's`), planned its trip to Ivarstead itself, 0 from the goal, and was refused `unknown 17791` until the party had walked there.

#include <charconv>
#include <cstdint>
#include <map>
#include <optional>
#include <string_view>
#include <system_error>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace shieldkin::partymap
{
	inline constexpr double kRetell = 60.0;
	inline constexpr int    kMaxTells = 5;

	using Set = std::unordered_set<std::uint32_t>;

	struct Book
	{
		Set  want;   // the markers the server says the party has
		Set  base;   // our map's can-travel markers at the first look (the save's own: the server seeds from `seen`)
		Set  old;    // the last server's markers, which the save did not have: on our map until a save is loaded, and nobody's now
		bool based = false;
		bool rebase = false;  // a new run since the first look: the next save loaded is another campaign's, looked at anew
		std::unordered_map<std::uint32_t, double> told;   // when we last told it
		std::unordered_map<std::uint32_t, int>    tells;  // how often
		std::unordered_map<std::uint32_t, double> put;    // when AddToMap was last queued here

		struct Todo
		{
			bool                       first = false;  // this was the first look
			std::vector<std::uint32_t> tell;           // our player's discoveries: tell the server
			std::vector<std::uint32_t> put;            // the party's, not on our map: put them there
		};

		// A new run of the server: what the last one told is not this one's. It tells its own set again.
		void NewRun(bool a_gate)
		{
			if (!a_gate) {
				return;
			}
			for (const auto f : want) {
				if (!base.contains(f)) {
					old.insert(f);
				}
			}
			want.clear(), told.clear(), tells.clear(), put.clear();
			rebase = based;
		}

		// A save loaded here: the map is the save's again.
		void Loaded(bool a_gate)
		{
			if (!a_gate) {
				return;
			}
			old.clear(), put.clear();
			if (rebase) {
				rebase = based = false;
				base.clear();
			}
		}

		// On our map only because the last server's party had it (never this server's seed, never a trip's end).
		bool Old(std::uint32_t a_form) const { return old.contains(a_form) && !want.contains(a_form); }

		// `a_mine`: the can-travel markers on our map now.
		Todo Step(const Set& a_mine, double a_now)
		{
			Todo t;
			if (!based) {
				if (a_mine.empty()) {
					return t;  // (no save loaded yet)
				}
				base = a_mine, based = t.first = true;
			}
			for (const auto f : a_mine) {
				if (want.contains(f) || base.contains(f) || old.contains(f) || tells[f] >= kMaxTells) {
					continue;
				}
				if (const auto it = told.find(f); it != told.end() && a_now - it->second < kRetell) {
					continue;
				}
				told[f] = a_now, ++tells[f];
				t.tell.push_back(f);
			}
			for (const auto f : want) {
				if (a_mine.contains(f)) {
					continue;
				}
				if (const auto it = put.find(f); it != put.end() && a_now - it->second < kRetell) {
					continue;  // (queued; the engine's own call settles it, tried again only after kRetell)
				}
				put[f] = a_now;
				t.put.push_back(f);
			}
			return t;
		}
	};

	// ---- which markers a trip may be planned to (Travel.cpp Choose) ----

	inline constexpr double kUnknownFor = 300.0;  // a marker the server refused as unknown is not planned to for this long (unless it tells it)

	// The marker of a refusal `<req> unknown <marker hex>` of our ask `a_req`; none for any other word, ask or shape.
	inline std::optional<std::uint32_t> UnknownOf(std::string_view a_deny, std::string_view a_req)
	{
		if (a_req.empty() || !a_deny.starts_with(a_req)) {
			return std::nullopt;
		}
		a_deny.remove_prefix(a_req.size());
		constexpr std::string_view kWord = " unknown ";
		if (!a_deny.starts_with(kWord)) {
			return std::nullopt;
		}
		a_deny.remove_prefix(kWord.size());
		std::uint32_t v = 0;
		const auto    r = std::from_chars(a_deny.data(), a_deny.data() + a_deny.size(), v, 16);
		if (r.ec != std::errc{} || (r.ptr != a_deny.data() + a_deny.size() && *r.ptr != ' ') || !v) {
			return std::nullopt;
		}
		return v;
	}

	using Refused = std::map<std::uint32_t, double>;  // marker -> when the server said it does not know it

	// Takes `travel` off every marker (TravelChoice.h Marker) the server would refuse: not in the party's set, or refused `unknown` a moment ago.
	// `a_party(id)`: the server's ledger has it. A server that has told none of our markers (the Realm, SK_PARTY_MARKS=0, the first moments of a
	// session) has no set to go by: only its refusals count. -> how many were taken off.
	template <class Markers, class Party>
	int OnlyTheServers(Markers& a_ms, bool a_gate, const Refused& a_refused, double a_now, Party&& a_party)
	{
		if (!a_gate) {
			return 0;
		}
		bool any = false;
		for (const auto& m : a_ms) {
			any = any || a_party(m.id);
		}
		int off = 0;
		for (auto& m : a_ms) {
			if (!m.travel || a_party(m.id)) {
				continue;
			}
			const auto it = a_refused.find(m.id);
			if (any || (it != a_refused.end() && a_now - it->second < kUnknownFor)) {
				m.travel = false, ++off;
			}
		}
		return off;
	}
}
