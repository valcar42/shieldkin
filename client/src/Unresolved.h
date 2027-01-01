#pragma once
// (r1020, class AD part 3(c); [Experimental] UnresolvedLoud) THE funnel: a word of the server's this game cannot apply is said here, once, in one
// shape (UnresolvedRules.h; docs/re/WIRE.md has every word). Nothing here decides or changes anything: the caller goes on as it did.
// Any thread. Called only after a look-up or a parse has failed, never on the resolved path. A lint holds the callers to it:
// tools/test/test_unresolved_funnel.py.

#include "UnresolvedRules.h"

namespace shieldkin::unresolved
{
	// False: not said (the switch is off, said before, or past the cap).
	bool Note(std::string_view a_word, std::uint32_t a_id, Kind a_kind, std::string_view a_why);

	// The payload, or a part of it, does not parse.
	void Payload(std::string_view a_word, std::string_view a_payload);

	// A reference the word names (a_id: the server's number) was not found or could not be used. a_then: what becomes of the word, said when the
	// thing is only not here yet. a_actor: the word is about an actor.
	void Ref(std::string_view a_word, std::uint32_t a_id, unsigned a_carries, std::string_view a_then, bool a_actor = false);

	// A record the word names (the server's number) is not in this game, or is of another type.
	void Record(std::string_view a_word, std::uint32_t a_id);

	// For a word looked at every frame while it waits: due now, and again in 5 s. a_next: the caller's, 0 at first.
	inline bool Due(double& a_next, double a_now)
	{
		if (a_now < a_next) {
			return false;
		}
		a_next = a_now + 5.0;
		return true;
	}

	void Forget(const char* a_why);  // a new session, a save loaded: everything is said again
}
