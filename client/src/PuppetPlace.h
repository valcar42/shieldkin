#pragma once
// (r769, [Experimental] PuppetTeleportSnap) What this frame's placement write does with a puppet (an NPC's copy driven from its authority's
// stream: Npcs.cpp, Replica.h Drive) around a teleport in that stream. Engine-free: client/test/puppet_teleport_test.cpp runs three games'
// copies of it through netsim's conditions (tools/test/test_puppet_teleport.py).
//
// r767 (build 440, batch-1216-0922, region-ext-mq104-irileth-walk): the server moved Irileth 14,427 units from Whiterun's gate to the fort
// in one stream step. Each game interpolated across the jump (sk/net/Interp.h), PlaceRule (PuppetRules.h) let the first interpolated point
// through (inside kLoadedReach of its player) and held every later one ("the server's place is 10602 units off in one frame"), so each copy
// stopped at a different point of the line, 17.9 %, 24.4 % and 26.5 % of the way, and kept the jump's graph Speed (649,213 / 324,606: the
// locomotion hook writes the last Animate's every frame, and a held puppet is not driven) for 90 s: three players saw three NPCs.
//
// With the gate the buffer snaps teleports (no point between the two sides, the real motion's speed: Interp.h IsTeleport), and here:
//   - a write is the server's place, as before;
//   - a hold of a copy whose controller exists (PlaceRule: the server's place out of the loaded area) stops its walk (Speed 0): a held copy
//     does not walk on the spot with the last speed it was given;
//   - in the frame a jump is crossed, if the server's new place is held, the copy is put at the jump's near side (the server's last place
//     before it, which every game was told) when PlaceRule lets that write through: a copy the buffer extrapolated past the near side while
//     the far side was late (a dropped or delayed batch) then stands where every other game's stands.
// So every game holds the copy at the same place with no speed until the server's place is in reach (then written there, the same way in
// every game) or the copy unloads (UnloadedAtServer then puts it at the server's place). The hold itself, no write to a place outside the
// loaded area (the cart horse's crash, docs/re/crash-cart-horse.md), is PlaceRule's as before.
//
// (r772; build 442's PC unit suite failed a draw r769's test made only with libstdc++) The server's own place sequence decides, not the
// snapshots a game happens to hold side by side (Interp.h):
//   - a jump is a step of the sender's stream no movement makes: r769's bound over one step of the stream, the fastest ground motion (833 a
//     second) for the rest of a gap; a stall that held the batches around the jump no longer turns it into a glide (draw 18: 6,834 a second
//     over 95 ticks, interpolated; longer draws glided the copy, frame by frame under kStepMax, out of the loaded area to the fort);
//   - jumps are found on the buffer's track, the stream as it came: the render's restarts (a stall's burst, batches more than a second
//     older than its newest) drop the near side from the render, never from the track;
//   - the near side is the newest place before the jump this game got at any time: a near side that comes late (reordered, out of a burst)
//     makes the jump report a nearer one (the same jump: Jump::kNearer), and a held copy is put there once more;
//   - a jump the render time crossed is never crossed back (a restarted render plays older places: the far side still), and nothing after
//     a jump is shown before the render time reaches it.
// Every game that got the server's own last place before the jump stands exactly there: the same place. Not client-side: a game that never
// got that batch (lost) stands at the batch before it (one stream step of a walk: 20 units at a run; a standing NPC's: the same place), and
// a game that joins after the jump never had the places before it (its copy stays where its engine put it, held). Both would need the
// server to say the near side again.
#include "sk/net/Interp.h"

#include "PuppetRules.h"

#include <cmath>
#include <cstdint>

namespace shieldkin::puppet
{
	// (r772) What this frame's sample says of its jump, for this copy (TakeJump)
	enum class Jump
	{
		kNone,    // no jump, or the one this copy took, as it took it
		kNew,     // a jump this copy has not taken (Sampled::jumpId)
		kNearer,  // the jump it took, with a nearer near side: the sender's own last place before it, which came late (reordered, a stall's burst)
	};

	// The jump a copy took: its number, and the tick of the near side it was put at
	struct JumpTaken
	{
		std::uint32_t id{ 0 }, nearTick{ 0 };
	};

	// Once per jump: kNew in the first frame the copy is driven with its character controller (a_canAct) after its buffer crossed a jump it
	// has not taken yet. No freshness bound: a far side that came seconds late (a netsim stall, a lost batch) is crossed late in a copy that
	// was driven all along, and a game that skipped it would hold its copy somewhere the others do not; a copy that was seated, unloaded or
	// still being built when the jump came takes it when it is next driven, and so ends where the games that took it at once hold theirs:
	// the jump's near side. (r772) kNearer once for each nearer near side of the jump it took (Interp.h: the jump keeps its number when a
	// batch that came late shows the sender's own last place before it), so the copy ends at the sender's own near side once this game has it.
	inline Jump TakeJump(const sk::net::Sampled& a_s, JumpTaken& a_taken, bool a_canAct = true)
	{
		if (!a_canAct || a_s.jumpId == 0) {
			return Jump::kNone;
		}
		if (a_s.jumpId != a_taken.id) {
			a_taken = { a_s.jumpId, a_s.jumpFrom.tick };
			return Jump::kNew;
		}
		if (a_s.jumpFrom.tick > a_taken.nearTick) {
			a_taken.nearTick = a_s.jumpFrom.tick;
			return Jump::kNearer;
		}
		return Jump::kNone;
	}

	inline float Distance(const sk::net::Vec3& a, const sk::net::Vec3& b)
	{
		const float dx = a.x - b.x, dy = a.y - b.y, dz = a.z - b.z;
		return std::sqrt(dx * dx + dy * dy + dz * dz);
	}

	struct FramePlacement
	{
		Place            place{ Place::kWrite };  // PlaceRule's answer for the server's place this frame
		bool             write{ false };          // Drive the copy with `at` (Replica.h Drive: SetPosition, then Animate with its velocity)
		sk::net::Sampled at{};                    // the sample, or the jump's near side with no speed
		bool             nearSide{ false };       // the write is the jump's near side
		bool             stopWalk{ false };       // nothing written, the walk stopped (Replica.h Animate with no speed)
	};

	// a_snap: the gate. a_s: this frame's sample (the Corrector and the get-up glide already applied). a_jump: TakeJump's answer this
	// frame (a new jump, or the taken one's nearer near side: either puts a held copy at the near side). a_actor / a_player: where the copy
	// and our player stand here. a_controller, a_flyer: PlaceRule's. a_safeWarp: [Experimental] PuppetSafeWarp (off: every frame is written,
	// as before). a_here / a_nearHere: (r1055, PlaceByCell) PlaceRule's, of the sample's place and of the jump's near side.
	inline FramePlacement Placement(bool a_snap, const sk::net::Sampled& a_s, Jump a_jump, const sk::net::Vec3& a_actor, const sk::net::Vec3& a_player,
		bool a_controller, bool a_flyer, bool a_safeWarp, const Here& a_here = {}, const Here& a_nearHere = {})
	{
		FramePlacement f;
		const auto&    to = a_s.pose.rootPos;
		f.place = a_safeWarp ? PlaceRule(Distance(a_actor, to), Distance(a_player, to), a_controller, a_flyer, a_here) : Place::kWrite;
		if (f.place == Place::kWrite) {
			f.write = true;
			f.at = a_s;
			return f;
		}
		if (!a_snap || !a_controller) {
			return f;  // (held as before: the gate off, or its 3D still being built)
		}
		const auto& nearPos = a_s.jumpFrom.rootPos;  // (not `near`: an empty macro in the Windows headers)
		if (a_jump != Jump::kNone && PlaceRule(Distance(a_actor, nearPos), Distance(a_player, nearPos), a_controller, a_flyer, a_nearHere) == Place::kWrite) {
			f.write = true;
			f.nearSide = true;
			f.at = a_s;
			f.at.pose = a_s.jumpFrom;
			f.at.velocity = {};
			return f;
		}
		f.stopWalk = true;
		return f;
	}
}
