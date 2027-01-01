#pragma once

// ([Experimental] ActorDisableHold; r1002, 12-24) A character the server's ledger has disabled stays off in this game for as long as that
// value stands, whatever enables it here: a save, a script, this engine's own Enable.
//
// Before: a set was put on once, then forgotten (StatePipe.cpp ApplyWants: a shown want with no hold is erased), and an actor's enabled state
// is looked at by nothing afterwards (OnWorldRef and the 1 Hz enable poll leave actors out). r997f-r969 and r997n-r969-h (24 Dec): Gerdur
// 00013489, `enable 0` on the ledger and in Bjorn's mirror, enabled by his engine at 23.2 s and still on his screen at the end, 60 s later.
// ServerEnableHold (r902) is the same idea for the world's furniture and lights; it is off by default and waits for its own gym proof.
//
// Engine-free: client/test/enable_hold_rules_test.cpp.

#include <cstdint>
#include <optional>

namespace shieldkin::enablehold
{
	// Is the want `a_want` on this reference kept after it is shown, so an undo is seen the frame it happens and put back?
	// `a_live`: the ledger here is this connection's, replayed. `a_ledger`: the server's value now. `a_pending`: a change of ours in flight.
	[[nodiscard]] inline bool HoldsActorOff(bool a_gate, bool a_live, bool a_actor, std::int32_t a_want, std::optional<std::int32_t> a_ledger, bool a_pending)
	{
		return a_gate && a_live && a_actor && a_want == 0 && a_ledger && *a_ledger == 0 && !a_pending;
	}
}
