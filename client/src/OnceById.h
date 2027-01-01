#pragma once

// An event applied once by its id, where the id can come back for a NEW event after the server restarts and counts from the start again
// (the vote ids: 0x40000001, 0x40000002, ... per server process). A repeat of the same event (a resend) arrives within seconds; the same id
// a long while later is a new event. No engine types: checked by client/test/talk_pick_test.cpp.
// (gym batch-1108-1818: the fresh start restarted the server between scenes, the games stayed up; party-talk's vote 1073741825 reused the
// id of dialogue-line's, its pause was dropped as already applied, nobody paused, the scene FAILED.)
// The window alone was not enough (batch-1118-0820: the gym's fresh starts restart the server every 2-3 minutes, and the slow hold's
// 10-minute window dropped party-talk's and vote-slow-hold's `slow` for a reused id: the games paused instead of slowing). So each
// event also carries the session it came in (net::Sessions(): a welcome that did not resume ours, i.e. a restarted server or a new
// session): an id from another session is always a new event; the window still covers resends within one.

#include <chrono>
#include <cstdint>
#include <map>

namespace shieldkin
{
	class OnceById
	{
	public:
		using Clock = std::chrono::steady_clock;

		explicit OnceById(Clock::duration a_fresh = std::chrono::seconds(120)) :
			m_fresh(a_fresh) {}

		// True the first time an id is seen, and again once it was last seen longer ago than the window (a new event, a reused id),
		// or in another session (`a_session`: every id seen before it belongs to the old server's numbering, forgotten).
		bool First(std::uint32_t a_id, Clock::time_point a_now, std::uint32_t a_session = 0)
		{
			if (a_session != m_session) {
				m_seen.clear();
				m_session = a_session;
			}
			const auto it = m_seen.find(a_id);
			const bool first = it == m_seen.end() || a_now - it->second > m_fresh;
			m_seen[a_id] = a_now;
			if (m_seen.size() > 256) {
				std::erase_if(m_seen, [&](const auto& kv) { return a_now - kv.second > m_fresh; });
			}
			return first;
		}

	private:
		Clock::duration                            m_fresh;
		std::uint32_t                              m_session = 0;
		std::map<std::uint32_t, Clock::time_point> m_seen;
	};
}
