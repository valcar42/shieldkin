#pragma once

// The main thread's job queue: engine work that other threads (the net thread, the eyes and trace pumps, the gym bridge,
// a Papyrus hook) want done on the game's main thread. Engine-free, so any C++20 compiler tests it
// (client/test/main_queue_test.cpp). The console's own queue (ConsoleQueue.h) is its sibling and shares the pump.
//
// Why (gym batch-1108-0042): SKSE VR runs every TaskInterface task (AddTask) on a BSJobs worker (threads 436-460), never on
// the main thread. A task reading an actor's position, angle and VR nodes there reads them while the main thread updates
// them (torn poses, jitter, wrong world reports), and one that places, stocks or answers a script races the frame. So the
// work is posted here and the frame hook (PlayerCharacter::Update, the main thread) runs it at the end of the frame.
//
// Two kinds, for when no frame runs (a menu pausing the game, the main menu):
//   kRead  - reads the world (samples, the eyes file). After a short stall it may run where a task lands (a worker),
//            as before this queue: the world is paused, so nothing is moving under it.
//   kWorld - changes the world (places, stocks, answers a script). Waits for the main thread; only a long stall (10 s,
//            the console's rule) runs it where a task lands, logged.
// A "latest" job replaces the one still waiting under the same site (a sample: only the newest matters).

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <functional>
#include <map>
#include <mutex>
#include <string>

namespace shieldkin::mainqueue
{
	enum class Kind : std::uint8_t
	{
		kRead,
		kWorld
	};

	struct SiteStats
	{
		std::uint64_t ran{};        // jobs run
		std::uint64_t ranOnMain{};  // ... of them on the main thread
		std::uint64_t replaced{};   // "latest" jobs dropped for a newer one
		double        totalUs{};    // time spent running them
		double        maxUs{};      // the longest one
	};

	class Queue
	{
	public:
		using Clock = std::chrono::steady_clock;

		void Push(const char* a_site, Kind a_kind, std::function<void()> a_fn, bool a_latest = false)
		{
			std::scoped_lock l(_mx);
			if (a_latest) {
				for (auto& j : _q) {
					if (j.latest && j.site == a_site) {
						j.fn = std::move(a_fn);
						j.kind = a_kind;
						++_stats[a_site].replaced;
						return;
					}
				}
			}
			_q.push_back(Job{ a_site, a_kind, a_latest, std::move(a_fn) });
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

		// Is a job of this kind waiting?
		bool Has(Kind a_kind) const
		{
			std::scoped_lock l(_mx);
			for (const auto& j : _q) {
				if (j.kind == a_kind) {
					return true;
				}
			}
			return false;
		}

		// One pass, in order. a_onMain: the main thread (everything runs); otherwise only the kinds allowed off it
		// (a_readOk, a_worldOk: the stall rules above), the rest stays queued in order. Jobs a job posts run on a later
		// pass (bounded per pass). Returns how many ran.
		std::size_t Drain(bool a_onMain, bool a_readOk = false, bool a_worldOk = false)
		{
			std::deque<Job> batch, keep;
			{
				std::scoped_lock l(_mx);
				batch.swap(_q);
			}
			std::size_t n = 0;
			for (auto& j : batch) {
				const bool ok = a_onMain || (j.kind == Kind::kRead ? a_readOk : a_worldOk);
				if (!ok) {
					keep.push_back(std::move(j));
					continue;
				}
				const auto t0 = Clock::now();
				try {
					j.fn();
				} catch (...) {
				}
				const double us = std::chrono::duration<double, std::micro>(Clock::now() - t0).count();
				++n;
				std::scoped_lock l(_mx);
				auto& s = _stats[j.site];
				++s.ran;
				s.ranOnMain += a_onMain ? 1 : 0;
				s.totalUs += us;
				s.maxUs = us > s.maxUs ? us : s.maxUs;
			}
			if (!keep.empty()) {
				std::scoped_lock l(_mx);
				// what waits goes back in front of anything posted meanwhile (order kept)
				for (auto it = keep.rbegin(); it != keep.rend(); ++it) {
					_q.push_front(std::move(*it));
				}
			}
			return n;
		}

		// The per-site counters, and (a_reset) start a new window.
		std::map<std::string, SiteStats> TakeStats(bool a_reset)
		{
			std::scoped_lock l(_mx);
			auto out = _stats;
			if (a_reset) {
				_stats.clear();
			}
			return out;
		}

	private:
		struct Job
		{
			std::string           site;
			Kind                  kind;
			bool                  latest;
			std::function<void()> fn;
		};

		mutable std::mutex               _mx;
		std::deque<Job>                  _q;
		std::map<std::string, SiteStats> _stats;
	};
}
