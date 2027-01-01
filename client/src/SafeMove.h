#pragma once
// (r1069, [Experimental] SafeActorMove) The one way this client moves a reference with the engine's MoveTo (MoveRules.h says when and why not).
// tools/test/test_safe_move.py fails any other call of it in client/src. Game thread.

namespace shieldkin::safemove
{
	// Whether a_ref may be moved now, a_place being whether its destination has a cell. A no is said once in the log, and the yes after it once.
	// On a no the caller keeps its own timers as they are and asks again: the move is held, not dropped.
	bool Ready(RE::TESObjectREFR* a_ref, bool a_place, const char* a_who);

	// To another reference, as TESObjectREFR::MoveTo. False: held (Ready).
	bool To(RE::TESObjectREFR* a_ref, RE::TESObjectREFR* a_target, const char* a_who);

	// Into a cell at a place (a worldspace's persistent cell, or an interior), as the Papyrus MoveTo does for an unloaded one. False: held.
	bool Into(RE::Actor* a_actor, RE::TESObjectCELL* a_cell, RE::TESWorldSpace* a_world, const RE::NiPoint3& a_at, const char* a_who);
}
