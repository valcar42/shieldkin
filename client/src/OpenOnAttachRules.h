#pragma once
// (mq-run round 372, [Experimental] OpenOnAttach) A two-state activator (a gate, a portcullis, a bridge: the state pipeline's act2 fact)
// while its player is in another place, and when the player comes back. Gym scene sc-act2-script-away, gate 000F823B, Bjorn's game:
//  1. Away in another interior, the engine kept the keep's interior buffered: the gate still had its 3D although its cell was detached.
//     The apply path asked only Is3DLoaded, ran the script's SetOpen(true) there (isOpen flipped, no animation played on a detached cell),
//     and the world report carried the gate as loaded with a stale pose.
//  2. Back in the keep, the script's isOpen agreed with the fact ("is open here as told"), nothing was replayed, and the gate's 3D stayed
//     shut to the end of the scene while the ledger said open.
//  3. A SetOpen queued for an older value could run after a newer fact (the want is erased at "as told", the command still in the queue).
// The rules, engine-free so client/test/open_on_attach_rules_test.cpp checks them (client/src/Quests.cpp TellWorldStates and Run,
// client/src/Story.cpp Describe):
//  - Here: a reference is loaded here only with its 3D AND its parent cell attached.
//  - Track: one per reference the server has told a fact of, looked at every frame. An arrival (not here -> here) arms ONE check, decided
//    kAttachHold after the arrival, once its script is bound and at rest:
//      its script's value differs from the fact            -> kSetOpen (the want is armed again: the script's SetOpen plays it)
//      it agrees, and the 3D was kept through the absence  -> kSnap    (the script's own SetDefaultState, what its OnLoad runs: isOpen
//                                                                       plays startOpenAnim, else closeAnim; a kept 3D had no OnLoad)
//      it agrees, and the 3D loaded anew                   -> kNone    (its OnLoad has just done that)
//    A reference first seen already here has no arrival: the fact goes on at once, as before.
//  - Stale: a SetOpen command whose value is not the latest fact's is not run.
#include <optional>

namespace shieldkin::openattach
{
	inline constexpr double kAttachHold = 0.5;  // s after an arrival before anything is called on it (its cell's own setup first)

	constexpr bool Here(bool a_has3D, bool a_cellAttached, bool a_gate) { return a_has3D && (a_cellAttached || !a_gate); }

	constexpr bool Stale(std::optional<bool> a_fact, bool a_commanded) { return a_fact.has_value() && *a_fact != a_commanded; }

	enum class Act
	{
		kNone,     // nothing to do (no check armed, or the check found it as the fact says with a 3D loaded anew)
		kWait,     // a check is armed: not here, within the hold, its script not bound yet, or moving
		kSetOpen,  // its script's value differs from the fact: arm the want (SetOpen)
		kSnap,     // its script agrees but its kept 3D may not: run its SetDefaultState once
	};

	class Track
	{
	public:
		// Every frame: has it 3D, is its parent cell attached.
		void Look(bool a_has3D, bool a_cellAttached, double a_now)
		{
			const bool here = a_has3D && a_cellAttached;
			if (!_seen) {
				_seen = true, _here = here, _kept = a_has3D;
				return;  // (first seen here: no arrival, no hold)
			}
			if (here && !_here) {
				_since = a_now, _check = true, _checkKept = _kept;
			} else if (!here) {
				_kept = _here ? a_has3D : (_kept && a_has3D);  // (its 3D through the whole absence: never unloaded since it left)
			}
			_here = here;
		}
		bool Here() const { return _here; }
		// The apply path may call its script: here, and past the hold of its last arrival.
		bool Ready(double a_now) const { return _here && a_now - _since >= kAttachHold; }
		bool Checking() const { return _check; }
		// While a check is armed, every frame after Look: the script's value (none: not bound), whether it moves, the server's fact.
		Act Decide(std::optional<bool> a_shown, bool a_busy, bool a_fact, double a_now)
		{
			if (!_check) {
				return Act::kNone;
			}
			if (!Ready(a_now) || !a_shown || a_busy) {
				return Act::kWait;
			}
			_check = false;  // (exactly once per arrival)
			if (*a_shown != a_fact) {
				return Act::kSetOpen;
			}
			return _checkKept ? Act::kSnap : Act::kNone;
		}

	private:
		bool   _seen{ false }, _here{ false }, _kept{ false }, _check{ false }, _checkKept{ false };
		double _since{ -1.0e18 };
	};
}
