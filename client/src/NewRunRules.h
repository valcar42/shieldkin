#pragma once

// (r1097; [Experimental] NewRunForgets) A new run of the server is a new world: what the last one told this game is forgotten, in every module, by
// one list (NewRun.cpp). Engine-free: client/test/new_run_test.cpp runs it (tools/test/test_new_run.py).
//
// The cause (build 473, r1093's finding; leg 00's seven sections in one launch, 27 Dec): each module kept its own sets and one of them at a time was
// cleared when a leak was met (claims r558, spawns r1033, stages r1060, map markers r1093). Left were, among others, the commands the last server
// queued (run in the new one's world), the trips it numbered (trip 1 of the new run was "already done") and the activators its party had used.

#include <cstddef>
#include <cstdint>
#include <unordered_set>
#include <vector>

namespace shieldkin::newrun
{
	// One module's part: drops what the last server told it and says how many entries went.
	struct Row
	{
		const char* module;
		std::size_t (*forget)();
	};

	struct Total
	{
		std::size_t modules = 0, dropped = 0;  // modules that had something, entries
	};

	// The one place the list is walked. A welcome that resumes our session is the same run: nothing goes (the server resends only what was missed).
	template <class Rows, class Say>
	Total Walk(const Rows& a_rows, bool a_gate, bool a_resumed, Say&& a_say)
	{
		Total t;
		if (!a_gate || a_resumed) {
			return t;
		}
		for (const Row& r : a_rows) {
			if (const auto n = r.forget()) {
				++t.modules, t.dropped += n;
				a_say(r.module, n);
			}
		}
		return t;
	}

	// What only the game thread touches cannot be dropped at the welcome (the net thread), nor "at the next frame": the new server's first words may
	// be taken in before that and would go too. So: the welcome empties the module's inbox and sets this, both under the inbox's lock; the module
	// takes it under the same lock where it swaps its inbox out, and drops the rest before it handles what came after the welcome.
	class Owed
	{
	public:
		void Set() { _owed = true; }
		bool Take()
		{
			const bool was = _owed;
			_owed = false;
			return was;
		}

	private:
		bool _owed = false;
	};

	// The activators whose script acts for the local player only (StatePipe.cpp `usefact`): the party's uses, each run here once.
	// A new run forgets whose use it was, but the world here is still the one it was done in until a save is loaded: never done to it twice, and
	// never told to the new server as this run's.
	struct UseBook
	{
		using Set = std::unordered_set<std::uint32_t>;
		Set mine;     // our own player activated: never applied here
		Set told;     // those told to the server (once each)
		Set want;     // the ledger's: used by a party member
		Set applied;  // activated here as our player: exactly once
		Set old;      // done to this world under the last run of the server

		void Ours(std::uint32_t a_form)
		{
			if (!applied.contains(a_form)) {  // (our own apply's activation is the ledger's, not our player's)
				mine.insert(a_form);
			}
		}

		std::vector<std::uint32_t> Tell()
		{
			std::vector<std::uint32_t> out;
			for (const auto f : mine) {
				if (told.insert(f).second) {
					out.push_back(f);
				}
			}
			return out;
		}

		std::vector<std::uint32_t> Due() const
		{
			std::vector<std::uint32_t> out;
			for (const auto f : want) {
				if (!mine.contains(f) && !applied.contains(f) && !old.contains(f)) {
					out.push_back(f);
				}
			}
			return out;
		}

		bool Apply(std::uint32_t a_form) { return !mine.contains(a_form) && applied.insert(a_form).second; }

		std::size_t NewRun()
		{
			const auto n = want.size() + told.size();
			old.insert(mine.begin(), mine.end());
			old.insert(applied.begin(), applied.end());
			mine.clear(), told.clear(), want.clear(), applied.clear();
			return n;
		}

		void Loaded() { old.clear(); }  // (the world is the save's)
	};
}
