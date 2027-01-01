#pragma once

// The console commands' queue (dev bridge, AutoCOC, the gym's fixtures): engine-free, so any C++20 compiler tests it
// (client/test/console_queue_test.cpp).
//
// Why it exists (gym batch-1107-2150, crash-2026-11-07-22-07-39.log): the console bridge ran commands as SKSE tasks, and
// SKSE VR runs tasks from the engine's update routine 35571 inside BSJobs job 38118, on a worker (66989 thread proc,
// 68054 worker loop): gym batch-1108-0042 logged every task pass on threads 436-460, in the main menu and in the world,
// never on the main (WinMain) thread. A `coc` there loads the cell synchronously, and the load screen's first frame
// (Renderer::ApplyState) used the D3D11 immediate context beside the main thread's own frame: d3d11.dll read through a
// null pointer (about 1 in 3,500 console loads). So console commands run on the main thread (the frame hook), in the
// order they came. A command that starts a load also waits while a loading screen is up, and ends the pass: what
// follows it (the gym's "player.moveto <anchor>") runs on a later pass, once the load is over.

#include <cctype>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <mutex>
#include <optional>
#include <string>
#include <string_view>

namespace shieldkin::consolequeue
{
	// Does this command load a cell or a save (a loading screen, the world torn down)? Its verb, ignoring case and an
	// optional "player." prefix: coc / centeroncell, cow / centeronworld, load / loadgame, moveto / movetoqt.
	inline bool StartsLoad(std::string_view a_cmd)
	{
		std::size_t i = 0;
		while (i < a_cmd.size() && std::isspace(static_cast<unsigned char>(a_cmd[i]))) {
			++i;
		}
		std::size_t j = i;
		while (j < a_cmd.size() && !std::isspace(static_cast<unsigned char>(a_cmd[j]))) {
			++j;
		}
		std::string verb;
		for (std::size_t k = i; k < j; ++k) {
			verb.push_back(static_cast<char>(std::tolower(static_cast<unsigned char>(a_cmd[k]))));
		}
		if (verb.rfind("player.", 0) == 0) {
			verb.erase(0, 7);
		}
		return verb == "coc" || verb == "centeroncell" || verb == "cow" || verb == "centeronworld" || verb == "load" || verb == "loadgame" ||
		       verb == "moveto" || verb == "movetoqt";
	}

	struct Stats
	{
		std::uint64_t ran{};         // commands run (on the main thread)
		std::uint64_t offMain{};     // passes that landed on a worker thread and ran nothing
		std::uint64_t heldLoading{}; // passes that stopped at a load command because a loading screen was up
		std::int64_t  lastPassMaxWaitMs{};  // the last pass that ran something: the longest a command of it waited in the queue
		std::int64_t  maxWaitMs{};          // ... the longest ever (the menu pass's proof: a paused menu no longer holds commands 10 s)
	};

	class Queue
	{
	public:
		using Clock = std::chrono::steady_clock;

		void Push(std::string a_cmd)
		{
			std::scoped_lock l(_mx);
			_q.push_back(std::move(a_cmd));
			_at.push_back(Clock::now());
		}

		bool Empty() const
		{
			std::scoped_lock l(_mx);
			return _q.empty();
		}

		std::size_t Size() const
		{
			std::scoped_lock l(_mx);
			return _q.size();
		}

		// One pass. a_onMain: this is the game's main thread; a_loading(): a loading screen is up now (asked before each
		// load command); a_run(cmd): runs one command (it may Push more: they go to the back). Returns how many ran.
		template <class Loading, class Run>
		std::size_t Drain(bool a_onMain, Loading&& a_loading, Run&& a_run)
		{
			if (!a_onMain) {
				std::scoped_lock l(_mx);
				if (!_q.empty()) {
					++_stats.offMain;
				}
				return 0;
			}
			std::size_t  n = 0;
			std::int64_t waited = 0;
			for (;;) {
				std::string cmd;
				{
					std::scoped_lock l(_mx);
					if (_q.empty()) {
						break;
					}
					if (StartsLoad(_q.front()) && a_loading()) {
						++_stats.heldLoading;
						break;
					}
					cmd = std::move(_q.front());
					_q.pop_front();
					const auto w = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - _at.front()).count();
					_at.pop_front();
					waited = w > waited ? w : waited;
					++_stats.ran;
				}
				a_run(cmd);  // outside the lock: a command may queue others
				++n;
				if (StartsLoad(cmd)) {
					break;  // the rest waits for the load (a later pass)
				}
			}
			if (n) {
				std::scoped_lock l(_mx);
				_stats.lastPassMaxWaitMs = waited;
				_stats.maxWaitMs = waited > _stats.maxWaitMs ? waited : _stats.maxWaitMs;
			}
			return n;
		}

		Stats GetStats() const
		{
			std::scoped_lock l(_mx);
			return _stats;
		}

	private:
		mutable std::mutex      _mx;
		std::deque<std::string>       _q;
		std::deque<Clock::time_point> _at;  // when each of _q was pushed
		Stats                         _stats;
	};
}
