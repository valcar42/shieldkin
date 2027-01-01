#pragma once
// Where and when a puppet takes the seat the server names, and when it leaves it ([Experimental] PuppetSeatAtMarker, round 439). Pure
// rules, no engine types: client/test/puppet_seat_test.cpp compiles this header on the host (tools/test/test_puppet_seat.py).
//
// npc-place-inn, 12-07 (out/reports/diag-inn-desync-1207.md): the server sat Delphine at the inn's alchemy lab 00026D7B. Each game
// entered her into it the moment the furniture field arrived, with its copy still walking the stream 98, 98 and 9 units back. The
// engine's entry (FurnitureEntry.h, +0x5DDE30) does set the actor on the marker, but the entry runs in the middle of the frame's pass
// and that same frame's placement write (Replica.h Drive) then put her back at the stream's place; from the next frame on she held the
// furniture and a seated puppet is not driven, so she sat where the stream had her in the entry's frame: (-897, 287) in two games and
// (-802, 295) in the third, 95 units apart for 45.9 s. Every server puppet that walks to a furniture and sits is seated the same way.
//
// The rule, for every puppet:
//   - it enters at the furniture: within kSeatNear at once; farther, the stream walks it in for up to kApproachWait first (no pop while
//     the walk's last steps are still arriving), then the entry from where it stands, the engine setting it on the marker;
//   - never from beyond kSeatReach or from another cell: the stream brings it, no teleport into a seat;
//   - the entry's frame does not write the stream's place over the marker's;
//   - it leaves within kReleaseBound of the server's furniture going, and is driven from the stream again.
#include <cstdint>

namespace shieldkin::puppetseat
{
	// Units from the furniture within which the entry is taken at once: the engine's set-on-marker moves it less than a step.
	constexpr float kSeatNear = 16.0f;
	// Units beyond which no entry is made at all. 512 is the inn's hall end to end: the trailing stream is 9 to 98 units back at a walk
	// (0.05 to 0.5 s at 183 units a second); anything past a room's length is a copy somewhere else, not one arriving.
	constexpr float kSeatReach = 512.0f;
	// Seconds the stream is given to walk it in once the furniture is named: the stream trails by up to 0.5 s; under the gym's 1.0 s
	// tolerance for the games' agreement on when it sits (gym_run.SEAT_TIME_TOL).
	constexpr double kApproachWait = 0.75;
	// Seconds within which a held furniture the server no longer names is let go, counted from the later of the entry and the last ask
	// (the entry's and the let-go's animation jobs must not meet in one frame: docs/re/crash-anim-file-manager.md).
	constexpr double kReleaseBound = 1.0;

	enum class Entry
	{
		kEnter,     // the engine's entry now: it sets the actor on the marker
		kApproach,  // driven along the stream a moment longer; no try spent
		kStream,    // too far, or not in the furniture's cell: the stream brings it; no try spent
	};
	//   a_fromFurniture: units between the puppet here and the furniture
	//   a_sameCell: both are in one cell here
	//   a_sinceNamed: seconds since the server's furniture for it became this one
	constexpr Entry EntryRule(float a_fromFurniture, bool a_sameCell, double a_sinceNamed)
	{
		if (!a_sameCell || a_fromFurniture > kSeatReach) {
			return Entry::kStream;
		}
		if (a_fromFurniture <= kSeatNear || a_sinceNamed >= kApproachWait) {
			return Entry::kEnter;
		}
		return Entry::kApproach;
	}

	// Whether this frame's placement write leaves the puppet alone: it holds its furniture (the frame's look, taken before any entry), or
	// the entry was made in this frame.
	constexpr bool SeatKeepsPlace(bool a_holding, bool a_enteredThisFrame)
	{
		return a_holding || a_enteredThisFrame;
	}

	enum class Leave { kKeep, kWait, kNow };
	//   a_using: the furniture the engine has it in (0: none); a_server: the one the server names (0: none)
	constexpr Leave Release(std::uint32_t a_using, std::uint32_t a_server, double a_sinceEntry, double a_sinceAsked)
	{
		if (a_using == 0 || a_using == a_server) {
			return Leave::kKeep;
		}
		return a_sinceEntry >= kReleaseBound && a_sinceAsked >= kReleaseBound ? Leave::kNow : Leave::kWait;
	}

	// ---- ([Experimental] PuppetSeatHeld, round 463) the seat is the server's, applied as a puppet ----
	// npc-place-inn 12-07 (out/reports/diag-seat-timing-1207.md): the server's furniture for Orgnar went 6DEB4 -> 0 at tick 1487 and back
	// at 1490 (50 ms). Every game let go of the chair on the first frame of the 0, then waited out a 4 s window UNRESTRAINED: one game's
	// own engine AI walked him back into the chair by itself (walking in for ~4 s while the others stood), the others stood him 4 s and
	// snapped him in. The rule, for every puppet:
	//   - a change of the server's furniture is applied at the server tick it is stamped for plus kSeatHoldTicks, on this game's estimate
	//     of the server's tick (sk/net/ServerTick.h), so every game applies it at the same server tick; at once if that is already past;
	//     never later than kSeatHoldMax after it arrived (an estimate gone wrong); with no estimate, kSeatHoldTicks from its arrival;
	//   - a change reversed before it is applied (the field back to what is applied) is dropped: no let-go, no entry, nothing seen;
	//   - the puppet is unrestrained only for an entry that starts in this frame (restrained, the approach and entry animation do not
	//     move it: Avatars.cpp); an entry that waits or cannot start leaves it restrained and is tried again on a bounded schedule
	//     (kHeldRetry while the entry only waits its settle, kSeatRetryHeld when the engine refused it), with no activation (it never
	//     seats an NPC, FurnitureEntry.h: it only opened a window for the engine's own AI to pick the seat).
	constexpr double        kTickHz = 54.0;          // server-rs tickclock::TICK_HZ (= sk::net::servertick::kHz; Npcs.cpp asserts it)
	constexpr std::uint32_t kSeatHoldTicks = 6;      // 0.111 s: the 3-tick blip (1487 -> 1490) is dropped with room to spare
	constexpr double        kSeatHoldMax = 0.5;
	constexpr double        kHeldRetry = 0.25;
	constexpr double        kSeatRetryHeld = 2.0;    // (= PuppetRules.h kSeatRetry)

	// (r1032, class AK, [Experimental] SeatMarkerFromServer) Which marker of a furniture an actor sits on is the server's word (the `seatmk`
	// fact, held by the state pipeline's mirror; server-rs seatmarkers.rs: the engine's own rule, FURNITURE.md 6, run once for everybody).
	// This game never picks one: with no word for this furniture yet the entry waits, and it goes on the named marker or not at all.
	constexpr int kPick = -1;     // the gate is off, or the server does not tell markers (no `seat_markers` in its caps): the engine's pick
	constexpr int kNoWord = -5;   // the server tells markers and has none for this actor on this furniture (yet, or all are taken): wait
	//   a_said: the server's caps say `seat_markers`; a_ledger: the mirror's value for the actor, -1 none
	constexpr int MarkerWord(bool a_gate, bool a_said, std::int32_t a_ledger, std::uint32_t a_furniture)
	{
		if (!a_gate || !a_said) {
			return kPick;
		}
		return a_ledger > 0 && (static_cast<std::uint32_t>(a_ledger) >> 5) == (a_furniture & 0x00FFFFFFu) ? a_ledger & 0x1F : kNoWord;
	}
	// Seated in the server's furniture on another marker than its word (a_on: the process' marker now): out of it, then in on the right one.
	constexpr bool WrongMarker(bool a_seated, int a_on, int a_word) { return a_seated && a_word >= 0 && a_on != a_word; }

	enum class Field
	{
		kSame,      // nothing new: the applied one, or the one already held (its first stamp kept)
		kHold,      // a new change: held from its stamp
		kReversed,  // back to the applied one before the held change was applied: dropped, nothing seen
	};
	//   a_applied: the furniture the seat logic acts on; a_pending/a_pendingFurn: a held change and its furniture; a_field: the new value
	constexpr Field OnField(std::uint32_t a_applied, bool a_pending, std::uint32_t a_pendingFurn, std::uint32_t a_field)
	{
		if (a_field == a_applied) {
			return a_pending ? Field::kReversed : Field::kSame;
		}
		if (a_pending && a_field == a_pendingFurn) {
			return Field::kSame;
		}
		return Field::kHold;
	}

	// Whether a held change is applied now.
	//   a_synced: this game estimates the server's tick and the stamp is the server's (a server NPC's batch)
	//   a_serverSecs: that estimate now (seconds of server ticks); a_stampTick: the change's tick; a_sinceArrived: local seconds since it came
	constexpr bool ChangeDue(bool a_synced, double a_serverSecs, std::uint32_t a_stampTick, double a_sinceArrived)
	{
		if (a_sinceArrived >= kSeatHoldMax) {
			return true;
		}
		if (!a_synced) {
			return a_sinceArrived >= kSeatHoldTicks / kTickHz;
		}
		return a_serverSecs >= (static_cast<double>(a_stampTick) + kSeatHoldTicks) / kTickHz;
	}

	// A due seat try unrestrains the puppet only for an entry that starts in this frame (a_entryOk: PuppetRules.h EntryAllowed and the rest).
	// (r760: PuppetSeatHeld productionized; its `a_held` false case, the unrestrained window for every try, is gone)
	constexpr bool UnrestrainForTry(bool a_entryOk)
	{
		return a_entryOk;
	}
	// Seconds to the next try after one that ended with furniture::Enter's a_marker (>= 0 or -2: started; -1: refused; -4: waits its settle).
	constexpr double NextTryIn(int a_marker)
	{
		return a_marker == -4 || a_marker == kNoWord ? kHeldRetry : kSeatRetryHeld;
	}

	// (r1126) What a start that ended off the marker (furniture::Enter's -2) was. The entry sets sit state 1 (5: a bed), asks for the idle, and goes on
	// to 3 (7) only when the idle was accepted; a refusal stands the actor up (state 0). a_sit: its sit state right after the call.
	constexpr bool IdleAccepted(int a_sit) { return a_sit == 3 || a_sit == 7; }

	// (r1126, [Experimental] SeatEndsRide) An actor on a vehicle (Actor +0x1E8, a live handle: `Actor.SetVehicle`) takes no furniture: the sit change
	// +0x6878D0 then leaves the process' furniture empty, IsFurnitureAnimType (613) answers no for every furniture idle, and the entry is
	// refused. The engine ends the ride from the cart's exit animation, which a puppet never plays. So the server's seat ends it here, unless the
	// server still has the actor in a ride's seat. docs/re/FURNITURE.md 8.
	constexpr bool SeatEndsRide(bool a_gate, std::uint32_t a_vehicle, bool a_inServersRide)
	{
		return a_gate && a_vehicle != 0 && !a_inServersRide;
	}

	// (r1126, [Experimental] SeatInstantIdle) The engine's entry (+0x5DDFE0) always asks for a furniture's INSTANT idle, and refuses the seat when no
	// animation set of the actor's project names that idle's event (0x1404F1E20). The game's data has two such in Helgen; the ordinary enter
	// idle beside each is named. The instant idle takes that one's event, as the game's own wounded and bucket idles have it. FURNITURE.md 8.
	struct InstantIdle
	{
		std::uint32_t instant, enter;
	};
	inline constexpr InstantIdle kInstantIdles[]{
		{ 0x0002E8E7, 0x0002E8E8 },  // the headsman at the block (IdleExecutionerIdleEnterInstant: named nowhere; IdleExecutionerIdle)
		{ 0x0010ACAC, 0x0010ACAD },  // Hadvar at the ledger (IdleWriteLedgerEnterInstant: named nowhere; IdleWriteLedgerChargenEnter)
	};

	// (r1126, [Experimental] SeatQuickIdle) That same entry sets the process' quick flag, which condition 631 (IsEnteringInteractionQuick) reads.
	// Five furniture roots of the game's data have one enter idle and no instant one, and it asks for 631 == 0: the tree gives no idle and the
	// entry is refused (Eorlund at the Skyforge 0001AD6E). Each such idle answers for the quick entry too: its 631 == 0 becomes 631 >= 0. Its
	// other condition (GetSitting == 2) holds in this entry: the light sconce's one enter idle asks for the same and is accepted. FURNITURE.md 8.
	inline constexpr std::uint32_t kOnlyEnterIdles[]{
		0x000CAE0E,  // the blacksmith's forge, the Skyforge's too (BlacksmithForgeRoot)
		0x00106516,  // the pull chain
		0x0201A95C,  // the Elder Scroll read in third person (Dawnguard)
		0x04039BA9,  // Dragonborn's word burnt by a tentacle
		0x0403D2CE,  // Miraak's death
	};
	inline constexpr std::uint16_t kEnteringQuick = 631;
	// Is this condition the one that keeps the idle from the quick entry? (the function, its comparison: equal, not to a global)
	constexpr bool KeepsFromQuick(std::uint16_t a_function, bool a_equal, bool a_global, float a_value)
	{
		return a_function == kEnteringQuick && a_equal && !a_global && a_value == 0.0f;
	}

	// (r1018, class AD, [Experimental] FurnHeldUntilNamed) A `furn` fact for an NPC the server's list has not named yet finds no replica. It is
	// not lost: the state pipeline's mirror of the ledger holds it (one value a subject, retracted by `unset`, forgotten with the server's run).
	// Once the NPC is named, its replica asks the mirror, once. a_streamed: a batch named its furniture already (as new or newer: it stands).
	// a_ledger: the mirror's value, -1 none, 0 standing (a new replica stands). Returns the furniture to take, 0: nothing to do.
	constexpr std::uint32_t LedgerSeat(bool a_gate, bool a_asked, bool a_named, bool a_streamed, std::int32_t a_ledger)
	{
		return a_gate && !a_asked && a_named && !a_streamed && a_ledger != -1 ? static_cast<std::uint32_t>(a_ledger) : 0u;
	}

	// (r1042, [Experimental] SeatLeaveEnds) How a held furniture the server no longer names is left. Actor::StopInteractingQuick(false)
	// (+0x637260) only STARTS the exit: sit state 4, the exit idle asked; the actor is out when its graph sends idleChairGetUp (handler
	// +0x74BF40: state 1..4 -> 0, the furniture cleared). A dragon's graph sends that from its perch take-off states alone, and the
	// let-go asks for none: Alduin, let go of Helgen's tower 0006CF54 by the server, held it in every game at sit state 4, asked again
	// each second for 14 minutes, his next perch 000D56A6 refused meanwhile (EntryAllowed). So the exit is asked for once; the next ask for
	// the same furniture (the callers' bound, 1 s on) is the engine's own at-once form, (true): state 0 and the furniture cleared in the
	// call, as the engine takes an actor out at a knock-down (docs/re/FURNITURE.md 7).
	enum class Out
	{
		kExit,  // StopInteractingQuick(false): the exit idle, ended by the graph
		kNow,   // StopInteractingQuick(true): out in this call
	};
	//   a_asked: the furniture an exit was already asked for (0: none); a_using: the one it holds
	constexpr Out LeaveHow(bool a_gate, std::uint32_t a_asked, std::uint32_t a_using)
	{
		return a_gate && a_using != 0 && a_asked == a_using ? Out::kNow : Out::kExit;
	}
	// The ask remembered this frame: forgotten once it is out, or sits in the server's furniture again (the next exit is a new one).
	constexpr std::uint32_t LeaveAsked(std::uint32_t a_asked, std::uint32_t a_using, bool a_seatedInServers)
	{
		return a_using == 0 || a_seatedInServers ? 0u : a_asked;
	}
}
