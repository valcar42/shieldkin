#pragma once

// (r994, 12-24) When a story grant counts as given (engine-free: client/test/grant_rules_test.cpp). Grants.cpp makes the calls.
//
// A grant is acknowledged only when what it gives is there, seen on a LATER frame than the call. One that is not there is not
// acknowledged: the server still owes it and sends it again on this game's heartbeat (server-rs grants.rs REPLAY_GAP, 10 s), which is the
// only retry there is; this book says whether to take that one up. A later grant of the same thing waits for the earlier one, so a
// "take 1" never runs before the "give 1" it belongs to.

#include <cstdint>
#include <map>
#include <string>

namespace shieldkin::grantrules
{
	enum class Fate
	{
		kWait,   // not there yet, or no later frame has looked
		kHeld,   // there: acknowledge
		kFailed  // not there after kWaitFor: owed still
	};

	constexpr double kWaitFor = 5.0;     // a script call runs within a few frames; a busy VM (a cell load) takes longer
	constexpr double kRetryGap = 9.0;    // (just under the server's 10 s, so each replay is a try)
	constexpr double kSlowGap = 60.0;    // after kFastTries
	constexpr int    kFastTries = 6;

	inline Fate Judge(bool a_there, int a_framesSince, double a_secondsSince)
	{
		if (a_there && a_framesSince >= 1) {
			return Fate::kHeld;
		}
		return a_secondsSince >= kWaitFor ? Fate::kFailed : Fate::kWait;
	}

	// What a grant is about: its kind and form ("item 00039647"), or the kind alone (souls).
	inline std::string Subject(const std::string& a_kind, const std::string& a_args)
	{
		return a_kind == "souls" ? a_kind : a_kind + " " + a_args.substr(0, a_args.find(' '));
	}

	class Book
	{
	public:
		// May grant a_n be tried now? Not before its own gap is over, and not while an earlier grant of the same thing is still owed.
		bool May(std::uint64_t a_n, const std::string& a_subject, double a_now) const
		{
			for (const auto& [n, o] : _owed) {
				if (n == a_n ? a_now < o.next : (n < a_n && o.subject == a_subject)) {
					return false;
				}
			}
			return true;
		}

		// -> how many times it has failed
		int Failed(std::uint64_t a_n, const std::string& a_subject, double a_now)
		{
			auto& o = _owed[a_n];
			o.subject = a_subject;
			o.next = a_now + (++o.tries < kFastTries ? kRetryGap : kSlowGap);
			return o.tries;
		}

		void        Given(std::uint64_t a_n) { _owed.erase(a_n); }
		void        Clear() { _owed.clear(); }
		std::size_t Size() const { return _owed.size(); }

	private:
		struct Owed
		{
			std::string subject;
			int         tries{};
			double      next{};
		};
		std::map<std::uint64_t, Owed> _owed;
	};
}
