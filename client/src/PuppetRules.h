#pragma once
// Engine-free rules for NPC puppets that a player talks to (client/test/puppet_rules_test.cpp; tools/test/test_puppet_rules.py).
//
// TESNPC::Activate (+0x370510, docs/re/INTERACTION.md section 4) opens a conversation only while the person's sit state
// (actorState1 >> 14 & 0xF) is 0 (standing), 3 (sitting) or 7 (sleeping); in 1/2/4/5/6/8 (getting into or out of a seat or bed)
// it does nothing, and no menu ever shows. A restrained puppet stopped mid-way to its seat stays in state 1 (want to sit) for good:
// batch-1117-0147 Bjorn's and batch-1117-0309 the host's Orgnar ("restrained again 10.0 s after the activation: holding its
// furniture, not sitting (sit state 1)"), and every conversation the server granted with him there ended 6 s later without a menu.

#include <cstddef>
#include <cstdint>
#include <iterator>
#include <optional>
#include <string_view>
#include <unordered_map>

namespace shieldkin::puppet
{
	// SIT_SLEEP_STATE values (CommonLib RE::SIT_SLEEP_STATE)
	enum : int
	{
		kNormal = 0,
		kWantToSit = 1,
		kWaitingForSitAnim = 2,
		kIsSitting = 3,
		kWantToStand = 4,
		kWantToSleep = 5,
		kWaitingForSleepAnim = 6,
		kIsSleeping = 7,
		kWantToWake = 8,
	};

	// Whether the engine starts a conversation with an actor in this sit state.
	constexpr bool TalkableSitState(int a_sit) { return a_sit == kNormal || a_sit == kIsSitting || a_sit == kIsSleeping; }

	constexpr double kSitWindow = 6.0;   // a seat held this long, standing, is taken again
	constexpr double kSitOnTheWay = 12.0;  // ... and this long still "on the way" (sit state 1 or 2): past the 4 s activation and its
	                                      // kSitWindow + 4 s wait for the sit animation, it is not on its way any more, it is stuck

	// A puppet holding its furniture without sitting on it is taken again (its pose reset, the seat activated afresh) once held so
	// past the window. One still "on the way" counted as not stuck before, and was restrained in that state for good.
	constexpr bool SeatStuck(bool a_holding, bool a_sitting, bool a_onTheWay, double a_heldFor)
	{
		if (!a_holding || a_sitting || a_heldFor <= 0.0) {
			return false;
		}
		return a_heldFor > (a_onTheWay ? kSitOnTheWay : kSitWindow);
	}

	// The next try at the authority's seat (Npcs.cpp). A try unrestrains the puppet for its entry and arms the re-restraint a_window
	// later (4 s for a server NPC); one every 2 s re-armed it before it fired, so a seat that never took left the puppet unrestrained for
	// good, its own AI animating it (npc-place-inn e4d3ce3b, batch-1125-0338: the host's and Bjorn's Orgnar 40 tries over 80 s, never
	// restrained again, anim 0.062 / action 0.0 against the server's). A try is due 2 s after the last and never while its restraint is
	// still pending (a_restrainAt > 0: the window not closed yet).
	constexpr double kSeatRetry = 2.0;
	constexpr bool SeatTryDue(double a_now, double a_lastTry, double a_restrainAt)
	{
		return a_restrainAt <= 0.0 && a_now - a_lastTry > kSeatRetry;
	}

	// A puppet that holds its seat is not driven from the stream, so the walk's speed it was given last (Replica.h Animate, kept by the
	// locomotion hook every frame) must end with the seat, once: npc-place-inn batch-1125-1118, Orgnar seated in Freya's game with Speed 275
	// for the whole scene (the entry took 7.4 s and the server's walk drove him meanwhile).
	// What a due seat try does ([Experimental] NpcSeatEntry): a puppet stuck holding its seat without sitting is let go in this try and
	// entered on the next, never both in one frame (the force-default sent with the entry cancelled the entry's animation: main 1827fe4c,
	// npc-place-inn batch-1125-1249, Orgnar in sit state 1 every try for 80 s in two games).
	enum class SeatTry
	{
		kEnter,
		kReset,
	};
	constexpr SeatTry SeatTryKind(bool a_seatEntry, bool a_stuck)
	{
		return a_seatEntry && a_stuck ? SeatTry::kReset : SeatTry::kEnter;
	}

	// The engine's furniture entry and a let-go are never close together ([Experimental] NpcSeatEntry; mq-run round 40, docs/re/crash-anim-
	// file-manager.md). Three crashes in two leg-1 runs (batch-1125-0933 Bjorn 10:10:18, batch-1125-1026 Freya 10:47:29 and Bjorn 10:47:45),
	// all a call through a freed object's vtable in the AnimationFileManager's load callbacks on a BSJobs thread (+0xB45E23), each one
	// second or less after a Riverwood puppet was let out of one seat and entered into another in the same try, while its sit state was
	// still 4 (getting up) and the new seat 400-570 units away (Gerdur 0006F947 -> 000D2C36, Embry 0008B830 -> 0002AD10), or let go 0.4 s
	// after its entry (Hod). The seat's animations still loading for the graph that the next let-go or entry tore down. Now an entry
	// starts only from standing (sit state 0) holding nothing, kEntrySettle after the last let-go and the last entry; a let-go waits
	// kEntrySettle after the entry.
	constexpr double kEntrySettle = 1.0;
	constexpr bool   EntryAllowed(int a_sit, std::uint32_t a_using, double a_sinceLetGo, double a_sinceEntry)
	{
		return a_sit == kNormal && a_using == 0 && a_sinceLetGo >= kEntrySettle && a_sinceEntry >= kEntrySettle;
	}
	constexpr bool LetGoAllowed(double a_sinceEntry)
	{
		return a_sinceEntry >= kEntrySettle;
	}
	// ([Experimental] SeatLoadSettle, mq-run round 329; docs/re/crash-anim-file-manager.md "The fourth") The same crash on the host
	// at Helgen (batch-1204-1800, 18:12:31): Torolf and Haming, with no 3D here and each holding a furniture from this game's own
	// engine, were brought to the server's place (Fetch) and let go of the furniture 0.099 s later, in the first frames of their 3D:
	// the graph that had just asked for the seat's animation files was switched to the default before the load's job delivered. The
	// other 33 let-gos of that run, none within 10 s of the actor's load, did not crash. A let-go and a seat entry wait kSeatLoadSettle
	// after our frames first saw the actor's 3D. a_sinceLoad < 0: no 3D seen yet.
	constexpr double kSeatLoadSettle = 2.0;
	constexpr bool   SeatLoadSettled(double a_sinceLoad)
	{
		return a_sinceLoad >= kSeatLoadSettle;
	}

	constexpr bool SeatEndsWalk(bool a_seated, bool a_moving)
	{
		return a_seated && a_moving;
	}

	// (r1150, [Experimental] GridLineNoHold) Whether a copy whose parent cell changed since the last pass is left alone for kCellSettle (no write, no
	// park). The hold is for one that went through a door and whose 3D is queued again (m7n: SkyrimVR.exe+02756A9). But outdoors the parent cell
	// changes at every 4,096-unit grid line: a runner stood 2 s at each and then jumped ~450 units, on every screen (batch-1230-0054: guard 0003704B
	// 485 units from the server's place; 31 kept runs: 6,194 shown jumps of 1.75 to 2.25 s of the NPC's own walk). A cell change into a loaded
	// cell keeps the 3D and queues no load (MoveRefToNewSpace +0x2A8ED0: docs/re/crash-cart-horse.md "What the distance stands for").
	// kNone only when every fact is known and says so; anything else holds, as before:
	//   a_was / a_now: the cell of the last pass and this one's (known false: no cell, or never looked at); world 0: not read
	//   a_attached: the new cell is attached here
	//   a_has3d / a_same3d / a_since3d: it has its 3D, the same one as in the last pass, seen loaded this many seconds (< 0: not known)
	//   a_controller: it has its character controller (a queued load sets it when it is done)
	enum class CellHold : std::uint8_t { kNone, kOff, kFirst, kNoCell, kInterior, kOtherWorld, kNotAttached, kNo3d, kFresh3d, kNoController, kCount };
	constexpr const char* CellHoldWhy(CellHold a_h)
	{
		constexpr const char* kWhy[]{ "none", "the switch is off", "first seen", "no cell read", "a door (an interior)", "another worldspace", "its new cell is not attached",
			"no 3D", "fresh 3D", "no character controller" };
		static_assert(std::size(kWhy) == static_cast<std::size_t>(CellHold::kCount));
		return a_h < CellHold::kCount ? kWhy[static_cast<std::size_t>(a_h)] : "?";
	}
	constexpr double kCellSettle = 2.0;
	struct CellSeen
	{
		bool          looked{ false }, known{ false }, exterior{ false };
		std::uint32_t world{ 0 }, cell{ 0 };
	};
	constexpr CellHold CellChange(bool a_gate, const CellSeen& a_was, const CellSeen& a_now, bool a_attached, bool a_has3d, bool a_same3d, double a_since3d, bool a_controller)
	{
		if (!a_gate) {
			return CellHold::kOff;
		}
		if (!a_was.looked) {
			return CellHold::kFirst;
		}
		if (!a_was.known || !a_now.known) {
			return CellHold::kNoCell;
		}
		if (!a_was.exterior || !a_now.exterior) {
			return CellHold::kInterior;
		}
		if (a_was.world == 0 || a_was.world != a_now.world) {
			return CellHold::kOtherWorld;
		}
		if (!a_attached) {
			return CellHold::kNotAttached;
		}
		if (!a_has3d) {
			return CellHold::kNo3d;
		}
		if (!a_same3d || !(a_since3d >= kCellSettle)) {
			return CellHold::kFresh3d;
		}
		return a_controller ? CellHold::kNone : CellHold::kNoController;
	}

	// Whether this frame's placement write (Replica.h Drive: SetPosition with the character controller, then Update3DPosition) may touch
	// the puppet ([Experimental] PuppetSafeWarp). mq-run round 40, the host's crash at SkyrimVR.exe+0684D0B (docs/re/crash-cart-horse.md):
	// the server's cart horse 000BB971 was written 14000 units in one frame, from the road into Helgen, a cell not attached in the host's
	// game; the engine took it out of the loaded area with a warp still pending (MovementMessageWarpToLocation, ExtraBadPosition) and,
	// when the host's cart reached Helgen 2 min later, its queued 3D load (a BSJobs thread, QueuedCharacter -> Set3D) ran that warp's
	// movement-controller handler on an actor whose controller arrays were not built: a write to null.
	//   a_jump: units between where the actor stands here and the server's place this frame
	//   a_targetFromPlayer: units from our player to the server's place (the loaded grid is at least 2 cells, 8192 units, around the
	//     player's cell with uGridsToLoad 5; kLoadedReach keeps a cell of margin)
	//   a_hasController: the actor has its character controller (its 3D load has finished; a queued load sets it on a job thread)
	// kWrite: an ordinary step, or a jump that stays inside the loaded area. kHold: no write this frame (a jump to a place that may be in
	// a cell not attached here; or the actor is still being built): the actor stays where it is until the server's place is inside the
	// loaded area again, or this game unloads it the engine's own way.
	enum class Place { kWrite, kHold };
	constexpr float kStepMax = 1024.0f;
	constexpr float kLoadedReach = 6144.0f;
	// a_serverFlyer ([Experimental] FlyState, mq-run round 303): a dragon the server flies (`shieldkin.npc fly`) and 3D-loaded here. Its
	// reach is the loaded grid, not kLoadedReach: round 299's Alduin was 6178-6967 units from the players, every write was held, and each
	// engine flew its own copy away. A flyer's copy is written wherever the server has it while its 3D is loaded here.
	// (r1055, [Experimental] PlaceByCell) What the distance stood for, asked itself: is the target's cell attached in this game? The engine's own
	// move of an actor (+0x5DC650, read by r1055: docs/re/crash-cart-horse.md "What the distance stands for") warps its controller (the same
	// SetPosition, true) only when the target's cell is attaching or attached, and drops the 3D of one sent to a cell that is not. kLoadedReach was wrong both ways:
	//   - a loaded cell reaches 8,192 units and more from our player: MQ104 55's two soldiers, 6,171 to 6,464 off, stayed at their old place;
	//   - the grid's centre lags our player by up to 0.7 of a cell (docs/re/AI.md 25.5), so its edge can be 5,325 units off: inside kLoadedReach a
	//     jump could still be written into a cell not attached, the crash's own case.
	//   byCell: the gate (off: the distance alone, as before)
	//   loaded: the cell of the server's place is attached here (Spawns.cpp CellLoadedAt)
	//   stands: the copy has its 3D and its own cell is attached too (not one this game is loading or taking away)
	//   tied: a horse on a cart's hitch, a ridden mount, or a rider: the crash's own actor. Still behind the distance as well: what the engine does
	//     with the cart or the rider over a long jump has not been read
	struct Here
	{
		bool byCell{ false }, loaded{ false }, stands{ false }, tied{ false };
	};
	constexpr Place PlaceRule(float a_jump, float a_targetFromPlayer, bool a_hasController, bool a_serverFlyer = false, const Here& a_here = {})
	{
		if (!a_hasController) {
			return Place::kHold;
		}
		if (a_serverFlyer) {
			return Place::kWrite;
		}
		if (a_jump <= kStepMax) {
			return Place::kWrite;
		}
		if (a_here.byCell && !a_here.loaded) {
			return Place::kHold;
		}
		if (a_here.byCell && a_here.stands && !a_here.tied) {
			return Place::kWrite;
		}
		return a_targetFromPlayer <= kLoadedReach ? Place::kWrite : Place::kHold;
	}

	// ([Experimental] UnloadedAtServer) A server NPC's copy with no 3D here (mq-run round 64; legs 7 in batch-1127-1841 and -2116): this
	// game's engine runs it as a low-process actor (docs/re/AI.md 22.1: its package walks it, ~85 units a second for Delphine on the road
	// from Kynesgrove), PlaceRule holds every write (no character controller), and the compass and every pilot follow that copy while the
	// server has her in the Riverwood inn. Each frame, for a server-driven actor with no 3D here:
	//   a_disabled: disabled here (the story's state: never moved)
	//   a_cellAttached: its cell is in our loaded grid (a 3D load is on its way: never moved under a queued load, docs/re/crash-cart-horse.md)
	//   a_placeAge: seconds since the server last said where it has it (a batch in our space, or `shieldkin.npc place` from elsewhere)
	//   a_sinceUnloaded: seconds it has had no 3D here (a cell change's moment is not acted on)
	//   a_sameSpace / a_off: our copy is in the server's space, a_off units from the server's place
	//   a_nearOurPlayer: the server's place is in our player's space and within kLoadedReach of our player: Fetch brings it (MoveTo the
	//     player, then the place; the loaded path from there)
	//   a_sinceMove: seconds since our last move of it
	//   a_crossed: the server has taken it to another space since that move (Crossed)
	//   a_ownPackage: its current package is its own (not DoNothing); a_sincePark: seconds since we last parked it
	// kPlace: moved there the engine's way for an unloaded reference (TESObjectREFR::MoveTo_Impl to the server's cell, the worldspace's
	// persistent cell in an exterior: where the engine itself keeps an unloaded persistent actor: mq-run.md, the leg-7 row on the compass target in 00000D74) and
	// parked; kPark: its own package came back (an hour's re-evaluation): DoNothing again; kLeave: nothing this frame.
	enum class Unloaded { kLeave, kPark, kPlace };
	constexpr float  kUnloadedOff = 1024.0f;    // farther than this from the server's place: moved (its own walk drifts ~85 a second between)
	constexpr double kUnloadedRetry = 5.0;      // at most one move per this
	// (r1124, [Experimental] UnloadedCrossesAtOnce) the wait after our last move when the server has taken it to ANOTHER space since: it went through
	// a load door, and a player there must see it arrive. Whole leg 04 on 1eb2e9a3 (29 Dec): two of MQ104's guards, moved 1100 units on inside
	// Whiterun by the drift rule, went out of the gate 0.3 s later on the server and stood on no screen for the rest of the 5 s.
	constexpr double kCrossedRetry = 0.25;
	// Whether the server's space is another than the one our last move put it in. a_movedTo: 0: never moved by us. An engine that undid our move
	// leaves the server's space where it was: no crossing, the 5 s stand.
	constexpr bool   Crossed(bool a_gate, std::uint32_t a_movedTo, std::uint32_t a_placeSpace) { return a_gate && a_movedTo != 0 && a_placeSpace != a_movedTo; }
	constexpr double kUnloadedSettle = 2.0;     // no 3D this long first
	constexpr double kPlaceFresh = 10.0;        // a server place older than this is not acted on (the server sends one every 2 s)
	constexpr double kUnloadedReparkEvery = 1.0;
	constexpr Unloaded UnloadedRule(bool a_disabled, bool a_cellAttached, double a_placeAge, double a_sinceUnloaded, bool a_sameSpace, float a_off,
		bool a_nearOurPlayer, double a_sinceMove, bool a_ownPackage, double a_sincePark, bool a_crossed = false)
	{
		// (mq-run round 142) the server's place by our player is Fetch's only for a copy in that same space: Fetch never moves one across
		// spaces (npcs.fetchAcross 0, a loaded actor's hazard). Leg 7 (batch-1130-1418/285677df-1): the party in the Sleeping Giant beside
		// the server's Delphine, every game's copy unloaded at Kynesgrove ("is in 0000003C here, not our world") for 6 minutes. An unloaded
		// copy in another space is put at the server's place, the engine's MoveTo into that cell, as when our player is elsewhere.
		if (a_disabled || a_cellAttached || a_placeAge > kPlaceFresh || a_placeAge < 0.0 || a_sinceUnloaded < kUnloadedSettle || (a_nearOurPlayer && a_sameSpace)) {
			return Unloaded::kLeave;
		}
		if ((!a_sameSpace || a_off > kUnloadedOff) && a_sinceMove >= (a_crossed && !a_sameSpace ? kCrossedRetry : kUnloadedRetry)) {
			return Unloaded::kPlace;
		}
		if (a_ownPackage && a_sincePark >= kUnloadedReparkEvery) {
			return Unloaded::kPark;
		}
		return Unloaded::kLeave;
	}

	// ([Experimental] AwayAtServer; mq-run round 79, leg 9 of batch-1128-1729) A server NPC's copy LOADED here (3D, in our player's space)
	// while the server has it in another space: no batch of it comes here (the server streams an NPC only to the games in its space), so
	// UnloadedRule (no 3D) and the puppet path (a stream) both leave it to this game's engine, which runs its own packages and scenes.
	// Leg 9: the server held Delphine in the Sleeping Giant (MQ203RiverwoodScene phase 0, waiting for a player in the inn); the host's
	// engine walked its Delphine out to its own Esbern on the road, the pilots talked to her there, and the host's own copy of the
	// scene set MQ203 40 and 48. The copy is put at the server's place (the Papyrus MoveTo's own move, as PlaceUnloaded's), which takes it
	// out of our cells, as the server has it. Never while our player talks with it or it fights here, never on a stale place, at most
	// one move per kUnloadedRetry.
	//   a_otherSpace: the server's place is in another space than this copy (an interior cell or another worldspace)
	//   a_sinceStream: seconds since the last batch of it reached us
	enum class Away { kLeave, kPlace };
	// (r1122, [Experimental] AwayMovesTemp) Whose loaded copy may be moved at all: a persistent one, and this game's own temporary reference (a
	// placed character of a grid cell). Not a body made here (0xFF......): its maker takes it away (Corpses.cpp, Spawns.cpp). The moved
	// temporary one is in its new cell, not in memory once that is not loaded; when the server has it on our player's ground again,
	// LivingPlace (CorpseRules.h DecideLiving) shows it.
	constexpr bool AwayMovable(bool a_persistent, std::uint32_t a_form, bool a_gate) { return a_persistent || (a_gate && a_form < 0xFF000000u); }
	// (r1126, 12-29) What a TEMPORARY one's move also needs (a persistent one: as it was). Each miss leaves it where it stands, held with no AI.
	//   a_noAi: [Experimental] AwayNoAi is on: without it an undone move ends in "left to this game's engine", which no server NPC ever is
	//   a_interior: the server has it in an interior. An exterior place means the worldspace's persistent cell, and nothing brings a temporary
	//     reference out of that one again (PlaceUnloaded is for persistent ones)
	//   a_comesBack: the server told us who it is (`npc stands`) and LivingPlace has moves left for it: that shows it when the server has it on
	//     our ground again and its own reference does not come up
	//   a_gridStillFor: seconds its cell has been attached and our player in one cell (LeveledPickRules.h kGridSeconds, the rabbit's crash)
	constexpr double kAwayGridStill = 1.0;
	constexpr bool   AwayTempReady(bool a_noAi, bool a_interior, bool a_comesBack, double a_gridStillFor)
	{
		return a_noAi && a_interior && a_comesBack && a_gridStillFor >= kAwayGridStill;
	}
	// (r1126) Whose engine AI HoldAi switches: every persistent one's, as before; a temporary one's only while the server has it elsewhere, and
	// one whose AI we switched off (so it gets it back when it is shown here again).
	constexpr bool HoldsAiOf(bool a_persistent, bool a_movable, bool a_away, bool a_ours) { return a_persistent || a_ours || (a_movable && a_away); }
	constexpr double kAwayNoStream = 2.0;  // no batch this long (a batch puts the place in our space, and the puppet path has it)
	// ([Experimental] AwayHold; mq-run round 218, docs/re/crash-queued-character-cell.md) the crash at SkyrimVR.exe+02756A9 (twice in leg 9
	// of batch-1202-0836/0930, both Delphine 00013485): the engine's queued 3D load of an actor (QueuedCharacter, a job thread) checks that
	// its parent cell is loaded, then reads the parent cell again and attaches the 3D to it; a cross-cell move on the main thread in between
	// leaves it null. Our move took her out of our cells every 5 s and this game's engine brought her straight back (Freya: 3 moves in 10 s,
	// Bjorn: 20 in 7 min), each round trip a 3D unload and a new queued load. Two more conditions (the caller passes a_sinceLoaded large and
	// a_streak 0 with the gate off: the old rule):
	//   a_sinceLoaded: seconds its 3D has been loaded here (our frames' view); under kAwaySettle its load may still be finishing (the moves
	//     before both crashes came 1.9 and 2.0 s after the engine re-equipped her, a load's sign): never moved
	//   a_streak: our moves of it in a row, each within kAwayUndone of the one before (the engine undid the last one: it is loaded here
	//     again; AwayStreak). At kAwayMaxStreak the copy is left to this game's engine until kAwayHoldOff has passed since our last move: a
	//     desync, logged, instead of a crash loop (the server's own place for it is what to fix)
	constexpr double        kAwaySettle = 5.0;
	constexpr double        kAwayUndone = 30.0;
	constexpr std::uint32_t kAwayMaxStreak = 2;
	constexpr double        kAwayHoldOff = 300.0;
	constexpr std::uint32_t AwayStreak(std::uint32_t a_streak, double a_sinceMove) { return a_sinceMove < kAwayUndone ? a_streak + 1 : 1; }
	// (r904, [Experimental] AwayNoAi) a_noAi: the copy's engine AI is off before the move (AiRule below), so the engine cannot undo it and
	// nothing is "left to this game's engine": the pause after kAwayMaxStreak undone moves is kAwayHoldOffNoAi (the undone window itself:
	// whatever else brought it back is corrected again, at most kAwayMaxStreak moves per window), never the 300 s of a copy run here.
	constexpr double        kAwayHoldOffNoAi = kAwayUndone;
	constexpr double        AwayHoldOff(bool a_noAi) { return a_noAi ? kAwayHoldOffNoAi : kAwayHoldOff; }
	constexpr Away          AwayRule(bool a_disabled, double a_placeAge, bool a_otherSpace, double a_sinceStream, double a_sinceMove, bool a_talking, bool a_inCombat,
				 double a_sinceLoaded = 1e9, std::uint32_t a_streak = 0, bool a_noAi = false)
	{
		// (r904: with its AI off a fight of this game's engine on it is no reason to leave it here: the server has it elsewhere)
		if (a_disabled || a_placeAge < 0.0 || a_placeAge > kPlaceFresh || !a_otherSpace || a_sinceStream < kAwayNoStream || a_talking || (a_inCombat && !a_noAi)) {
			return Away::kLeave;
		}
		if (a_sinceLoaded < kAwaySettle || (a_streak >= kAwayMaxStreak && a_sinceMove < AwayHoldOff(a_noAi))) {
			return Away::kLeave;
		}
		return a_sinceMove >= kUnloadedRetry ? Away::kPlace : Away::kLeave;
	}

	// (r904, [Experimental] AwayNoAi; CLAUDE.md's hard rule) A server NPC's copy this game does not show is never this game's AI. Build 457's
	// probe savetruth-split-npc (out/reports/r902/logs/st, ShieldKin-{host,Bjorn,Freya}.log 06:26:57-06:27:16): the server had Hilde 00035534
	// in her house 0001CB84 and every game moved its copy there (AwayAtServer); each game's ENGINE walked her back out to her chair in
	// 2.5-4.3 s (the host's copy with no 3D: house -> the door's exit (20644,-46318) -> her chair (20347,-46423) in 5.6 s, three times), and
	// AwayHold then "left [her] to this game's engine for 300 s". What moved her is her own package in the low-process catch-up
	// (docs/re/AI.md 22.1: the virtual path follower warps a copy with no 3D along its path, a door crossed whole). Nothing held such a copy:
	// Silence's DoNothing is a temporary package the move's re-evaluation drops, a restraint does not stop the virtual follower, and
	// HoldUnspoken and the puppet path reach only an actor with 3D. The engine's own switch does: Actor::Update (SkyrimVR.exe 0x1405DEE70,
	// the one update of every process level, AI.md 22) returns at its second test when the actor's kProcessMe bit (Actor+0xE0 bit 1) is
	// clear (decompiled 12-21: `if ((*(uint *)(actor + 0xE0) >> 1 & 1) == 0) return;`, right after the disabled test), so no package is
	// read, no catch-up walk runs and nothing moves it. CommonLib's Actor::EnableAI sets and clears that bit. Each frame, for an actor the
	// server names as its own (persistent: a temporary reference of an unloaded cell is not in memory and not processed):
	//   a_aiOn: its kProcessMe is set; a_ours: this rule cleared it (never the story's own EnableAI(false): that is not undone)
	//   a_has3d / a_cellAttached: its 3D is loaded here / its cell is in our loaded grid (a 3D load is on its way)
	//   a_away: the server's place is known, fresh and in another space than this copy (AwayRule's and AwayStill's condition)
	//   a_sinceStream: seconds since the last batch of it reached us (a batch: the puppet path draws it, and its graph must run)
	// kOff: no 3D and no load on its way (nothing shows it; the engine would walk it), or ours and switched on again by something else
	// while it stands here away (a save: OnSaveGame). kOn: ours, and shown here again (loaded where the server has it, or streamed): the
	// puppet path holds it from this frame (Silence). A copy loaded here away keeps what it has: AwayStill holds it, and PlaceAway clears the
	// bit at its move, so the move's own re-evaluation finds no AI.
	enum class Ai { kLeave, kOff, kOn };
	constexpr Ai AiRule(bool a_gate, bool a_session, bool a_aiOn, bool a_ours, bool a_dead, bool a_has3d, bool a_cellAttached, bool a_away, double a_sinceStream)
	{
		if (!a_gate || !a_session) {
			return a_ours && !a_aiOn ? Ai::kOn : Ai::kLeave;  // (the player left co-op, or the switch is off: what we cleared is the game's again)
		}
		if (a_dead) {
			return Ai::kLeave;
		}
		if (!a_has3d) {
			return !a_cellAttached && a_aiOn ? Ai::kOff : Ai::kLeave;
		}
		if (a_away && a_sinceStream >= kAwayNoStream) {
			return a_ours && a_aiOn ? Ai::kOff : Ai::kLeave;
		}
		return a_ours && !a_aiOn ? Ai::kOn : Ai::kLeave;
	}

	// (mq-run round 220; [Experimental] AwayStill productionized by r760) A server NPC's copy loaded here while the server has it in another space and AwayRule
	// leaves it (settling, held after the engine undid our moves, or between moves): no batch of it comes here, so the puppet path never
	// silences it, and this game's engine ran its alias packages freely (leg 9: MQ203's FollowPlayer walked every game's Delphine to
	// Karthspire while the server had her in the inn). The rule that holds: a server NPC is never this game's AI, streamed or not. The copy
	// is silenced where it stands (DoNothing and restrained, the puppet path's own Silence), once per 3D load (a load re-evaluates its
	// packages); nothing is moved, so no cross-cell move races a queued load (docs/re/crash-queued-character-cell.md).
	//   a_silencedThisLoad: already silenced since its 3D last loaded here
	constexpr bool AwayStill(bool a_disabled, double a_placeAge, bool a_otherSpace, double a_sinceStream, bool a_talking, bool a_inCombat, bool a_silencedThisLoad)
	{
		return !a_silencedThisLoad && !a_disabled && a_placeAge >= 0.0 && a_placeAge <= kPlaceFresh && a_otherSpace && a_sinceStream >= kAwayNoStream && !a_talking && !a_inCombat;
	}

	// The talker's game, the server having granted the conversation: open it now, or wait a moment for the person to be talkable (the
	// puppet's sit state is put back to standing first, npcs::ForTalk) and open it anyway once a_waitCap has passed (the engine then
	// decides; the 6 s menu wait follows and says bye if no menu shows).
	enum class Open
	{
		kNow,
		kWait,
		kAnyway,
	};
	constexpr double kPoseWait = 1.5;
	// One stood up out of its half-taken seat (a_stood: the wait began, npcs::ForTalk reset its graph) settles out of the seat's pose for a
	// moment after its sit state reads standing: opened at once, the menu and the party's vote that follows it came while he still moved
	// (batch-1122-1707 party-talk: Orgnar stood up 0.35 s before the vote's hold, "NPCs moved 1 of 2 (max 2 units)" under the hold on the
	// host and Freya, 3 on Freya). The stand-up is let finish before the menu opens: kStandSettle, inside kPoseWait.
	constexpr double kStandSettle = 0.6;
	constexpr Open OpenRule(int a_sit, double a_waited, double a_waitCap = kPoseWait, bool a_stood = false)
	{
		if (TalkableSitState(a_sit)) {
			return a_stood && a_waited < kStandSettle && a_waited < a_waitCap ? Open::kWait : Open::kNow;
		}
		return a_waited >= a_waitCap ? Open::kAnyway : Open::kWait;
	}

	// (r740, [Experimental] TalkSeatedPuppet; gym batch-1214-0144 stall-mq204-40-talk, leg 13 batch-1214-0011) A furniture whose MNAM
	// (TESFurniture +0xE4, CommonLib furnFlags) has bit 27, "Must Exit to Talk", is left before a conversation: GreybeardMeditate 000F688D
	// (0x48000001), every Greybeard seat in High Hrothgar, and the HH beds (0x88000001). SetDialogueWithPlayer (Actor vfunc 0x41, SkyrimVR
	// +0x5D8340) asks +0x22B1A0 and, for a speaker seated or asleep in one, asks it to get up (vfunc 0x700, +0x5F4C50) and queues the
	// conversation (+0x665E30) until it is out of the seat: no menu meanwhile. A puppet never gets up: restrained (life state 6) the get-up
	// returns before its GetUpFromChair package, and its seat is the authority's (Npcs.cpp holds it). So every open of a seated Arngeir was
	// "no menu" (24 conversations, 14 open tries each), and leg 13's queued one opened 6 ms after Npcs.cpp let go of his seat. The council
	// chairs (HHFurnitureChair02L 0004B780, 0x40000001) have no bit 27: Ulfric's greet opened (stall-mq302-120-ulfric-greet).
	// The end of a conversation asks it too: MenuTopicManager's goodbye (+0x576C80) calls SetDialogueWithPlayer(false) on the speaker, and
	// the must-exit branch comes before the end's own cleanup, so a seated puppet's end queued a conversation of its own (it opens the
	// moment the puppet next leaves its seat: leg 13's pop-up) and skipped the cleanup.
	constexpr std::uint32_t kFurnMustExitToTalk = 1u << 27;  // CommonLib TESFurniture::ActiveMarker::kMustExitToTalk
	constexpr bool MustExitToTalk(std::uint32_t a_furnFlags) { return (a_furnFlags & kFurnMustExitToTalk) != 0; }
	// The engine's must-exit answer (a_engine: the furniture's own flag) in a SetDialogueWithPlayer of a puppet here (the server's NPC or
	// another game's replica: its seat is the authority's, and it cannot get up) is "no exit": the conversation opens and ends with it
	// seated, as the server and every other game show it (never stood up on one screen). Any other speaker keeps the engine's answer: the
	// engine's own NPCs get up and talk, as in the game. (r760: [Experimental] TalkSeatedPuppet productionized; its gate argument, and the
	// engine's answer for a puppet with the gate off, are gone)
	constexpr bool MustExitAnswer(bool a_engine, bool a_puppetHere) { return a_engine && !a_puppetHere; }
	// SetDialogueWithPlayer's get-up branch, at the open and at the end alike: the speaker holds a seat that must be left to talk (a_holds
	// false: no seat), sits or sleeps in it, and the must-exit answer stands. Taken: the get-up (a puppet's never comes) and a queued
	// conversation, no menu; at the end, no cleanup.
	constexpr bool GetUpFirst(int a_sit, bool a_holds, std::uint32_t a_furnFlags, bool a_puppetHere)
	{
		return a_holds && (a_sit == kIsSitting || a_sit == kIsSleeping) && MustExitAnswer(MustExitToTalk(a_furnFlags), a_puppetHere);
	}
	// Whether an open (TESNPC::Activate, then SetDialogueWithPlayer) shows the menu now: not while the engine waits for a get-up, nor in a
	// sit state the engine does not talk in (getting into or out of a seat: OpenRule's pose wait).
	constexpr bool OpenShowsMenu(int a_sit, bool a_holds, std::uint32_t a_furnFlags, bool a_puppetHere)
	{
		return TalkableSitState(a_sit) && !GetUpFirst(a_sit, a_holds, a_furnFlags, a_puppetHere);
	}

	// A conversation the server granted us is never held unopened without a bound (batch-1117-0543: Freya's second conversation with
	// Orgnar was granted, its held activation cleared by the first conversation's late `end`, and the pose wait dropped with it: never
	// opened, never a bye, Orgnar held on the server for the whole scene). Each frame, for our granted conversation not yet opened:
	enum class Granted
	{
		kNothing,  // opened or over: the menu wait (kMenuWait) has it
		kTryOpen,  // our held activation is for it: OpenHeld (OpenRule decides now / wait / anyway)
		kWait,     // the menu may still be on its way
		kBye,      // past kGrantedCap unopened: bye, the NPC released on every screen
	};
	constexpr double kGrantedCap = 5.0;  // > kPoseWait: a held activation is opened (anyway) well before it
	constexpr Granted GrantedRule(bool a_opened, bool a_ended, bool a_heldIsIt, double a_sinceGranted)
	{
		if (a_opened || a_ended) {
			return Granted::kNothing;
		}
		if (a_sinceGranted >= kGrantedCap) {
			return Granted::kBye;
		}
		return a_heldIsIt ? Granted::kTryOpen : Granted::kWait;
	}

	// A conversation's `end` clears our held activation only when the held one is that conversation's own (the seq it was granted on).
	// A late `end` of an earlier conversation with the same person (a repeat, after our bye) cleared the next conversation's.
	constexpr bool EndClearsHeld(std::uint32_t a_heldSeq, std::uint32_t a_convSeq) { return a_convSeq != 0 && a_heldSeq == a_convSeq; }

	// A conversation's `end` answers our `bye` for it. The server answers a bye with `end <conv> <npc>` (server-rs/src/talk.rs), which carries
	// no seq: the bye stayed in the requests, was sent three times more (each answered with an `end`) and logged "no answer to bye"
	// (batch-1119-1548 2986e806 party-talk, conversation 1). A bye's payload is "<pid> <seq> <conv>": the end answers it when <conv> matches.
	constexpr bool EndAnswersBye(std::string_view a_name, std::string_view a_payload, std::uint32_t a_conv)
	{
		if (a_name != "bye" || a_conv == 0) {
			return false;
		}
		const auto sp = a_payload.rfind(' ');
		if (sp == std::string_view::npos || sp + 1 >= a_payload.size()) {
			return false;
		}
		std::uint32_t v = 0;
		for (const char ch : a_payload.substr(sp + 1)) {
			if (ch < '0' || ch > '9') {
				return false;
			}
			v = v * 10 + static_cast<std::uint32_t>(ch - '0');
		}
		return v == a_conv;
	}

	// --- Harm: who may hurt whom in this game (docs/design/coop-combat.md section 8) ---------------------------------------------------
	// The server is the only authority over the health and death of every actor it simulates, and of the players' bodies. A game's engine
	// still runs its own hits between the actors it has loaded (a local guard's sword, an ambient wolf's bite, a puppet's own arrow reaching
	// someone here): before this rule those hits took health and killed (grudge-ambush, batch-1119-1115/-1657: the server's archer FE010001
	// dead in all three games while alive on the server, a puppet's arrow killing another player's body, a story Farmer killed by a hunt
	// bandit's puppet in Freya's game, a server puppet alive on the server at -47 local health). The engine's hit handler (+0x62F270) asks
	// this rule at each of its callers (Harm.cpp).
	enum class Body : std::uint8_t
	{
		kAmbient = 0,  // an actor only this game simulates (the server does not run it, no other game owns it)
		kPlayer = 1,   // our own player
		kPuppet = 2,   // driven from outside: the server's NPC (fights, spawns FE..., the inn's) or another game's owned NPC
		kAvatar = 3,   // another player's body
	};
	enum class Harm
	{
		kApply,       // the engine's hit as it is: damage, death, reaction
		kVisualOnly,  // nothing of it here: no health change, no death (the server's events are the only ones that change it)
		kNoDamage,    // the hit and its reaction, without its damage: HitSync is told the damage it carried (Harm.cpp's withheld)
	};

	// a_by: the hit's aggressor (kAmbient when there is none: a trap, a hazard). a_storyTarget: a quest alias holds the target or it is
	// essential. a_lethal: the hit's damage would take the target's health to 0 here.
	constexpr Harm HitHarm(Body a_by, Body a_target, bool a_storyTarget, bool a_lethal, bool a_serverCombat = false)
	{
		switch (a_target) {
		case Body::kPlayer:
			// our player's damage is unchanged by this rule: a server-driven NPC's melee is the server's `npchit` (ServerMelee and
			// StatePipeCombat already skip the engine's), everything else is this game's own as before
			return Harm::kApply;
		case Body::kPuppet:
			// only our player's own blow lands here: HitSync reads the health it took the frame after and tells the server, whose
			// health (`shieldkin.fight hp`) every game then shows. Nothing else of this game's touches a puppet's health.
			// A blow of ours that could kill it here lands without its damage: the death is the server's own fact, never this
			// engine's (melee-orgnar, batch-1120-2333: the server's Orgnar at 13.4 health, shown so here; our next light swing killed
			// him in the host's game, "local death of a server NPC", and every later swing found no living target). HitSync is told
			// the damage the blow carried, so the server still gets the whole blow.
			// A puppet whose health is the server's sim combat (a_serverCombat: the sim's Hit effect sets it in every game) takes
			// none of our engine's damage either: the engine's sum on top of the server's was the attacker's game's alone, its copy
			// at 3.4 health while the other two showed the server's (round 11's melee-orgnar), and the attacker's game had him in
			// bleedout (life state 8) at every knock-down while the other two had him restrained (6) (ragdoll.md "Blend and sync,
			// round 12"). The hit, its reaction and its hit event still land (the story's party blow, HitSync's note).
			if (a_by != Body::kPlayer) {
				return Harm::kVisualOnly;
			}
			return (a_lethal || a_serverCombat) ? Harm::kNoDamage : Harm::kApply;
		case Body::kAvatar:
			// a player's body: its health is its player's own game's, never this one's (avatar-interactions.md)
			return Harm::kVisualOnly;
		case Body::kAmbient:
		default:
			// a puppet or a body acts here only as the server (or its owner) says: its engine-made hits on our local actors do nothing
			if (a_by == Body::kPuppet || a_by == Body::kAvatar) {
				return Harm::kVisualOnly;
			}
			// a story NPC never dies here by anything but our player (whose kills the Story Guardian answers)
			if (a_storyTarget && a_lethal && a_by != Body::kPlayer) {
				return Harm::kVisualOnly;
			}
			return Harm::kApply;
		}
	}

	// --- (r940, [Experimental] NoHostWords; hardening-exit.md 3.3) an NPC's use of a door, a lever or a gate ------------------------------
	// Whether this game tells the server of an activation an NPC made in its engine. Never, with the key on: the server's sim decides what
	// its NPCs open, and being the host changes nothing (a_host is not even asked by the callers). Off: as before, the world host (Doors.cpp)
	// or any game that has it loaded (Quests.cpp), for an NPC its own engine runs unless HostNpcDoorsOwnOnly=0.
	constexpr bool TellsNpcUse(bool a_noHostWords, bool a_hostOrHere, bool a_runsHere, bool a_ownOnly)
	{
		return !a_noHostWords && a_hostOrHere && (a_runsHere || !a_ownOnly);
	}
	// Whether this game sends its ini's [Party] settings as the party's (Coop.cpp's `cfg`): the world host did; with the key on nobody does,
	// and the server's own (coop.rs Settings) stand.
	constexpr bool SendsPartySettings(bool a_noHostWords, bool a_host) { return !a_noHostWords && a_host; }

	// --- (r940, [Experimental] RefusedDeathPutBack; hardening-exit.md 1.1) a death the server refused --------------------------------------
	// An NPC dead in this game that the server has alive is put back: alive, at the server's place, with the server's health, a puppet again.
	// Two ways in: the server refused this game's claim of the death (its `deny ... death` word), or its own puppet lies dead here while its
	// stream has it alive (no claim is made of a replica nobody here killed, so no refusal ever comes: Npcs.cpp's "local death" line).
	// The words of a refusal that means "alive on the server" (statepipe.rs, main.rs refuse_death_claim: `story` is r939's put-right word).
	// `dup` is the ledger already having it dead, `reporter` / `load` / `settle` are about who may tell it: no word on the NPC's life.
	constexpr bool RefusalSaysAlive(std::string_view a_why)
	{
		return a_why == "server" || a_why == "strict" || a_why == "story" || a_why == "server-combat";
	}
	constexpr double kRefusedGrace = 0.5;      // the server's own death of it may be a moment behind its refusal of ours: never up and down again
	constexpr double kLocalDeathGrace = 2.0;   // ... and behind a stream that still says alive
	// (r967, [Experimental] DeathWordKnown) Is an NPC lying dead here a death of this engine's own, the server having it alive? The stream's
	// dead flag is the last of the server's words to come: its death fact (the ledger) and its `killed`, on which a mate's game kills the foe
	// by its own player's hand, are here up to a few frames before. Asked by the stream alone, the gym's puppet-lift-fight, ambush-wake-server
	// and draugr probes (22 Dec) named the server's own deaths as this engine's. a_sinceKilled: seconds since the server's `killed` of it
	// (negative: none); after kLocalDeathGrace a stream that still says alive is believed again.
	constexpr bool OwnEnginesDeath(bool a_gate, bool a_deadHere, bool a_servers, bool a_streamDead, bool a_ledgerDead, double a_sinceKilled)
	{
		if (!a_deadHere || !a_servers || a_streamDead) {
			return false;
		}
		return !a_gate || !(a_ledgerDead || (a_sinceKilled >= 0.0 && a_sinceKilled < kLocalDeathGrace));
	}
	enum class PutBack
	{
		kNever,  // the server has it dead, or it is not dead here (any more), or it was placed dead: forgotten
		kWait,   // not now: asked again next frame
		kNow,
	};
	struct RefusedDeath
	{
		bool   deadHere{};       // the engine's IsDead
		bool   startsDead{};     // placed dead (ACHR flag 0x200): Actor::Resurrect does nothing to such an actor
		bool   loaded{};         // its 3D is here, and it is neither disabled nor deleted
		bool   bodyStream{};     // the server's body stream holds it (BrawlBodies Owns)
		bool   streamDead{};     // the server's NPC stream says dead
		bool   ledgerLive{};     // the server's ledger is here, replayed (false: a reconnect under way)
		bool   ledgerDead{};     // ... and has its death
		double since{};          // seconds since the refusal (or since it was first seen dead here)
		double grace{ kRefusedGrace };
	};
	constexpr PutBack RefusedDeathRule(bool a_gate, const RefusedDeath& a_d)
	{
		if (!a_gate || a_d.startsDead || a_d.streamDead) {
			return PutBack::kNever;
		}
		if (!a_d.ledgerLive || !a_d.loaded) {
			return PutBack::kWait;  // (what this game shows of an unloaded actor is judged when it is loaded again)
		}
		if (a_d.ledgerDead || !a_d.deadHere) {
			return PutBack::kNever;
		}
		return a_d.bodyStream || a_d.since < a_d.grace ? PutBack::kWait : PutBack::kNow;
	}

	// (mq-run round 216) Whether Harm.cpp logs a refused engine hit: at most one line per 2 s for each (attacker, target) kind pair, never a
	// lifetime cap. The old cap (60 lines for the whole launch) ran out at 08:19 in batch-1202-0744 on a local actor's hits on the server's
	// Sahloknir (mqrun-06); assault-body-guard ran 12 min later in the same launch, the host's blows reached Bjorn's body (the refused count
	// 161 -> 175) and its `log_has: harm: our player 00000014's engine hit on a player's body` saw nothing: a FAIL by batch order.
	// a_last holds each pair's last logged time (seconds; negative = never), indexed by HarmLogPair.
	constexpr std::size_t HarmLogPair(Body a_by, Body a_target) { return static_cast<std::size_t>(a_by) * 4 + static_cast<std::size_t>(a_target); }
	constexpr bool        HarmLogDue(Body a_by, Body a_target, double a_now, double (&a_last)[16], double a_every = 2.0)
	{
		const auto i = HarmLogPair(a_by, a_target);
		if (i >= 16 || (a_last[i] >= 0.0 && a_now - a_last[i] < a_every)) {
			return false;
		}
		a_last[i] = a_now;
		return true;
	}

	// Whether a hit of a_damage on a target with a_health left would kill it (the margin: the handler's own rounding and resistances).
	constexpr bool Lethal(float a_damage, float a_health) { return a_damage > 0.0f && a_damage >= a_health - 1.0f; }

	// The same for a hit on a puppet: the hit data's damage is before the handler's last multipliers (the difficulty's damage dealt by the
	// player is up to x2 at Novice), so a puppet's lethal test is taken at twice the damage. A wrong "lethal" costs only the local health
	// change of one blow (HitSync is told the damage either way); a wrong "not lethal" is a death the server never had.
	constexpr float kPuppetLethalSlack = 2.0f;
	constexpr bool  PuppetLethal(float a_damage, float a_health) { return Lethal(a_damage * kPuppetLethalSlack, a_health); }

	// The server's health for a puppet (`shieldkin.fight hp <npc> <fraction>`, a stream: latest wins) shown on its local copy: the
	// fraction of the copy's own maximum (the server's maximum carries the party's scale, the copy's its own: the fraction is the same).
	// A live copy is never set below kHealthFloor (the death is the server's own fact, never a health of 0 here).
	constexpr float kHealthFloor = 1.0f;
	constexpr float PuppetHealth(float a_fraction, float a_localMax)
	{
		const float f = a_fraction < 0.0f ? 0.0f : (a_fraction > 1.0f ? 1.0f : a_fraction);
		const float h = f * a_localMax;
		return h < kHealthFloor ? kHealthFloor : h;
	}

	// Each frame, a live server-driven copy whose local health fell to 0 or below without the server's death (the -47 case: a hit that
	// got past the rule, a spell, a fall) is put back to the server's health. One above 0 is left alone between the server's `hp`
	// updates: our player's blow must stay on it for HitSync's next-frame read (the server's `hp` follows it).
	constexpr bool PuppetHealthRestore(bool a_dead, float a_local) { return !a_dead && a_local <= 0.0f; }

	// The engine's own low-health bleedout (decompiled, SkyrimVR.exe 1.4.15; ragdoll.md "Blend and sync, round 13"). Every health
	// change of an actor runs +0x630BF0 (the Actor vfunc in three vtables, 0x1416CF0B8/D7610/E2A60): unless dead (vfunc 0x9A), it
	// calls the bleedout check +0x633400 (actor, attacker, health) and, when that says no and health <= 0, the kill +0x5DCCC0. The
	// check, for an actor that is not the player, not essential (+0x1FC bit 18; protected bit 19 only when asked), not in kill-move
	// state, not sitting/sleeping (+0xC0 bits 14-17 clear), not life state 4, not paralysed (+0xE0 bit 31) and with its 3D (vfunc 0x70):
	//   threshold = the base's health (permanent value) x the class's Bleedout Default (CLAS DATA +24; fBleedoutDefault 0.2 without a
	//               class), or the NPC's own ACBS bleedout value when its flag 0x40000 is set (+0x1403CD210);
	//   health >= threshold: no;  0 < health and not already bleeding out: amount = (threshold - health) / threshold x fBleedoutRate (15)
	//   (+0x1403CD270); amount >= fBleedoutMin (5) and a roll <= fBleedoutCheck (1.0, always): SetLifeState(8) (+0x5F6600) = bleedout.
	// So any non-essential NPC (Orgnar's runtime copy is one: the server keeps him, not the engine) bleeds out in this game when its
	// health is below 2/3 of its threshold, whatever set that health: our player's blow, or the server's health shown on it (Sim.cpp's
	// Hit effect, Harm's `hp`). Round 12's logs: host "life state 6 -> 8 (health 13.4; our last blow 0.33 s ago ... without its
	// damage)", Bjorn "0 -> 8 (health 3.3; no blow)": each game entered it on its own, at its own moment.
	constexpr float kBleedoutRate = 15.0f;
	constexpr float kBleedoutMin = 5.0f;
	constexpr bool  EngineBleedsOut(float a_health, float a_threshold)
	{
		if (a_threshold <= a_health || a_health <= 0.0f || a_threshold <= 0.0f) {
			return false;
		}
		const float amount = (a_threshold - a_health) / a_threshold * kBleedoutRate;
		return amount >= kBleedoutMin;
	}

	// Who may run that check here. A puppet's life state is the server's (its knock-down, its restraint, its death: npc-authority.md):
	// the engine's check is skipped on it, so no game ever kneels a server-driven NPC by its own health, and no game kills one at 0 by
	// its own kill (the server's death is its own fact, BrawlBodies::KillHere). Our player, a player's body and the game's own actors
	// keep the engine's rule (a body's downed state is its player's game's, Coop.cpp; it is not shown through its health here).
	constexpr bool LocalBleedoutCheck(Body a_body) { return a_body != Body::kPuppet; }

	// A server-scaled NPC's scale here (round 14; ragdoll.md "Blend and sync, round 14"). Measured (batch-1123-1400, sim-ragdoll-knock-scaled,
	// all three games): the scale held 33 s, then in the 60 ms between our PushActorAway ask and the engine's knock state 2 this game's
	// refScale was 1.00 again under a 3D root still at 1.287; Npcs.cpp's once-a-second SetScale then ran with the engine taking the body
	// into its ragdoll, and 1 s later the root was at 1.01 (refScale 1.25): the bones were written against a skeleton at another scale,
	// `SCALE MISMATCH` 1.05-1.07 in every game. The engine's SetScale (+0x29E3E0) writes refScale and the root's local scale, then runs
	// the actor's vfuncs 0x550 and 0x330 (its controller and 3D at the new scale): not a call for a body in the engine's ragdoll. So:
	//   the server's ragdoll has the body (knocked down or a corpse): only refScale is put back, the field itself, every frame it is off
	//     (what GetScale and the graph's worldFromModel read; the root is left as it is);
	//   otherwise: the engine's SetScale while refScale or the root is off, at most once a second (round 13's rule).
	enum class ScaleFix { kNone, kRefScaleOnly, kSetScale };
	constexpr ScaleFix ScaleAction(bool a_refScaleOff, bool a_rootOff, bool a_bodyOwned, double a_sinceTry)
	{
		if (a_bodyOwned) {
			return a_refScaleOff ? ScaleFix::kRefScaleOnly : ScaleFix::kNone;
		}
		if (!a_refScaleOff && !a_rootOff) {
			return ScaleFix::kNone;
		}
		return a_sinceTry >= 1.0 ? ScaleFix::kSetScale : ScaleFix::kNone;
	}

	// The puppet's furniture follows the server's (round 17; found in party-talk: Delphine seated for a whole scene in two games).
	// When the server said "no furniture" (`r.furniture == 0`) while this game's actor held one, Npcs.cpp only sent the graph
	// IdleForceDefaultState: the pose stood, but the engine's occupied furniture (the process' +0x208) stayed set, so the actor kept
	// the seat's reservation, the seat's own idle took her back down, and holding it counted as seated (not moved by the stream).
	// Now the furniture held is let go (StopInteractingQuick, the corpse case's call) whenever it is not the server's: none, or another.
	//   a_server: the furniture the server says (0 none); a_using: the one this game's actor holds (0 none); a_dead: a corpse here;
	//   a_sinceLetGo: seconds since the last let-go here (the engine needs a frame or two to clear it; asked again at most every kLetGoRetry)
	enum class Furniture { kKeep, kLetGo, kSeat };
	constexpr double    kLetGoRetry = 1.0;
	constexpr Furniture FurnitureAction(std::uint32_t a_server, std::uint32_t a_using, bool a_dead, double a_sinceLetGo)
	{
		if (a_using != 0 && (a_dead || a_using != a_server)) {
			return a_sinceLetGo >= kLetGoRetry ? Furniture::kLetGo : Furniture::kKeep;
		}
		if (!a_dead && a_server != 0 && a_using != a_server) {
			return Furniture::kSeat;
		}
		return Furniture::kKeep;
	}

	// ---- a dead actor stays dead (mq-run round 69; [Experimental] DeadStayDead) --------------------------------------------------------
	// The engine's restraint (decompiled, SkyrimVR.exe 1.4.15): the console's SetRestrained (+0x311150) and Papyrus Actor.SetRestrained
	// (+0x987180) both call Actor::SetRestrained (+0x5EB970), which with true calls Actor::SetLifeState (+0x5F6600) with 6 whatever the
	// life state was (with false it sets 0 only from 6). A dying (1) or dead (2) actor restrained is in life state 6: alive to IsDead, to
	// the digest and to the player, at its health below 0. batch-1128-0653 travel-far-ivarstead: the server's fight killed the Giant
	// 000C97D2 (the death fact acked by every game); the host's and Freya's puppets died and 2 s later the puppet's re-restraint after
	// the fight's unrestraint (Npcs.cpp FreeToFight, kFightWindow) took them from life state 1 and 2 to 6: alive there 55.6 s and 45.8 s.
	constexpr int kLifeAlive = 0, kLifeDying = 1, kLifeDead = 2, kLifeRestrained = 6;
	constexpr bool RestrainKeepsLife(int a_lifeState) { return a_lifeState != kLifeDying && a_lifeState != kLifeDead; }

	// ---- a server command's restraint lift lives inside its engine call (r907; [Experimental] FightLiftInCall, SeatLiftInCall, KnockLiftInCall) ----
	// r904's sweep left three timed lifts of a server NPC's restraint, each for a server command the engine refuses on a restrained actor:
	// a fight's StartCombat (Npcs.cpp FreeToFight, 2 s), a seat's entry (up to 4 s, in practice the frame after the entry) and a knock-down
	// (BrawlBodies.cpp: from a frame before the ask to the hand-back after the get-up). In each window this game's engine ran the server's
	// NPC: life state 0 is the only thing between a puppet and its combat tree, its movement and its furniture get-up.
	// Decompiled, SkyrimVR.exe 1.4.15 (docs/re/AI.md 26): each call tests the restraint once, at its own entry, and does its work before it
	// returns; nothing it starts needs life state 0 afterwards.
	//   Actor::StartCombat +0x62E020: false at its entry in life state 6 or 3; else the combat controller is made (or its target set) in the call.
	//   the furniture entry +0x5DDE30 / +0x5DDFE0: no life-state test at all; sit state 3 (7) is set in the call.
	//   AIProcess::KnockExplosion +0x686920: its gate +0x5EB870 (this one caller) refuses life state 6; the knock state is set in the call.
	// What life state 6 keeps off, every frame: the combat controller's own update (the behaviour tree: Actor +0x62E570 skips it), movement
	// (AI.md 7.4: no speed), StartCombat, the furniture get-up (INTERACTION.md, r740). So the lift is taken inside the call: off before
	// it, back on when it returns, with no frame between.
	constexpr int  kLifeUnconscious = 3;
	// StartCombat's entry test (the knock-down's gate tests 6 and "dead"; the furniture entry tests neither)
	constexpr bool EngineCallTakes(int a_lifeState) { return a_lifeState != kLifeRestrained && a_lifeState != kLifeUnconscious; }
	// A frame of this game's engine on a living copy that is not restrained: its combat tree, its movement and its get-up are its own.
	constexpr bool EngineAiDecides(int a_lifeState) { return a_lifeState == kLifeAlive; }
	enum class Lift
	{
		kWindow,  // the old way: unrestrained now, restrained again by a timer or an event some frames on
		kInCall   // unrestrained for the engine call only
	};
	constexpr Lift LiftRule(bool a_gate) { return a_gate ? Lift::kInCall : Lift::kWindow; }
	// Whether the in-call lift flips this copy: only a restrained one, and never over the story's own restraint (MayUnrestrain).
	constexpr bool LiftsInCall(int a_lifeState, bool a_storyAllows) { return a_lifeState == kLifeRestrained && a_storyAllows; }
	// (r1071, 12-27) Which pass of an asked KnockExplosion is lifted. The hook asked +0x6488A0 first and lifted only a pass it called working;
	// the function then asks again, and the mask is other threads' to change: "queue" to the hook and "work" to the function is a pass that
	// meets the gate restrained, is refused without a word and never comes again (what build 470's melee-orgnar host log fits: two passes,
	// no third). a_everyPass: every asked pass is lifted, the restraint back when it returns, so the hook's answer decides nothing.
	constexpr bool LiftsThisPass(bool a_asked, bool a_everyPass, bool a_worksHere) { return a_asked && (a_everyPass || a_worksHere); }
	// The life state after the call: restrained again unless the call itself took it out of "alive" (a death inside it stays a death).
	constexpr int LifeAfterCall(bool a_lifted, int a_afterCall) { return a_lifted && a_afterCall == kLifeAlive ? kLifeRestrained : a_afterCall; }

	// ---- a fighting puppet's target and combat state are the server's (r911; [Experimental] PuppetTargetFixed, PuppetFightHolds, PuppetStopRefused) ----
	// Decompiled, SkyrimVR.exe 1.4.15 (docs/re/AI.md 27). Actor::UpdateCombat (+0x62E570, Character vfunc 0xE6) runs, BEFORE its
	// life-state test, the controller's target selectors (+0x50E7A0, its one caller) and the stop test (+0x50E2E0, its one caller); only
	// the behaviour tree is behind the test. StartCombat never sets a target: it adds the one it is given to the combat GROUP's list
	// (+0x7D11B0 for a new controller, +0x50DF40 for an old one: both end in the group's add +0x7957A0), and the controller's target is
	// whatever CombatTargetSelectorStandard scores highest in that list (AI.md 12.1), written by +0x50E480. So in each game the engine, not
	// the server, chose which enemy a restrained puppet "fights", swapped it when another scored higher (a nearer one), dropped it when the
	// group lost it, and then ended the fight itself: no target and not mid-swing is "over" (+0x50E2E0), which queues task 0x2B =
	// Actor::StopCombat (+0x62E790, vfunc 0xE7; it tests no restraint and destroys the controller).
	// The rule: for a puppet the server has fighting in this game (the combat mirror's list, StatePipe.cpp) the selectors are not consulted
	// and the controller's target is the server's; the stop test is not asked; and StopCombat is refused until the mirror drops the puppet
	// from its list (the server's end), except for a dead one and inside the CombatManager's reset (+0x7D3320 deletes every group right
	// after: a controller left behind would point at a freed group).
	enum class TargetSay
	{
		kEngine,  // not ours to say: the engine's selectors run, as before
		kKeep,    // the selectors are not consulted; the controller's target stands
		kSet      // the selectors are not consulted; the controller's target becomes the server's (the engine's own setter +0x50E480)
	};
	constexpr TargetSay SelectorRule(bool a_gate, bool a_held, bool a_serverTargetHere, bool a_isControllers)
	{
		return !a_gate || !a_held ? TargetSay::kEngine : (a_serverTargetHere && !a_isControllers ? TargetSay::kSet : TargetSay::kKeep);
	}
	// CombatTargetSelectorStandard's score (AI.md 12.1, +0x7E1340), the terms that differ between two living, detected, reachable targets
	// in the selector's space: 1000 x (1 - min(distance, 2048) / 2048), + 100 for the current target. The highest wins (strictly greater).
	constexpr float EngineTargetScore(float a_distance, bool a_current)
	{
		return 1000.0f * (1.0f - (a_distance < 2048.0f ? a_distance : 2048.0f) / 2048.0f) + (a_current ? 100.0f : 0.0f);
	}
	// The stop test +0x50E2E0: over when the controller is stopped (+0x40), or it has no target and its actor is not mid-attack (attack
	// state 1..5 = +0x6303F0, 6 = +0x630430).
	constexpr bool EngineSaysOver(bool a_stopped, bool a_hasTarget, int a_attackState)
	{
		return a_stopped || (!a_hasTarget && !(a_attackState >= 1 && a_attackState <= 6));
	}
	// Whether the engine's stop test is asked at all this frame (PuppetFightHolds), and what the frame concludes.
	constexpr bool EngineJudgesFight(bool a_gate, bool a_held) { return !a_gate || !a_held; }
	constexpr bool FightOver(bool a_gate, bool a_held, bool a_engineSaysOver) { return EngineJudgesFight(a_gate, a_held) && a_engineSaysOver; }
	// Actor::StopCombat on a puppet (PuppetStopRefused): refused while the server has it fighting here.
	// (r1006) `a_ourSwap`: LeveledPick has it down to make it the server's pick: its old kind's combat ends with it (no controller may outlive the
	// base it was made for); StatePipe's fight pass starts the server's fight on the new kind once its 3D is up.
	// (r1078) `a_tornDown`: this game's engine is discarding the reference itself (UnloadEndsFight below).
	constexpr bool StopRefused(bool a_gate, bool a_held, bool a_dead, bool a_managerReset, bool a_ourSwap = false, bool a_tornDown = false) { return a_gate && a_held && !a_dead && !a_managerReset && !a_ourSwap && !a_tornDown; }

	// ---- a copy the engine unloads takes its combat controller with it (r1078, 12-27; [Experimental] PuppetUnloadStops; docs/re/AI.md 41) ----
	// Decompiled, SkyrimVR.exe 1.4.15. A placed reference that is not persistent is discarded with its cell (+0x5EC420 says so when its
	// process goes down a level): +0x5B1710 calls its StopCombat (vfunc 0xE7, at +0x5B17FF), then releases its handle (+0x1873F0), then sets
	// its form id to 0; the object itself is freed later (Predestroy, vfunc 0x3B, which calls StopCombat again). Only the controller's end
	// (+0x50D280) takes the actor out of its combat group's members (+0x795D50), and it finds it there BY ITS HANDLE. So the first call is
	// the only one that works: refused, the member stays; the second passes (form id 0 is in nobody's list) and finds nothing to remove.
	// The engine's combat music (+0x7D1C20, each few frames -> +0x7D1D80) then asks the player's detection level of every member of a
	// group that has the player as a target, with the member's handle looked up and NOT tested (+0x7D1EEB -> +0x605190 -> +0x663110 ->
	// +0x681220): a null actor's form id is read at +0x681253. All three games crashed there, on build dev473a's
	// combat-continuity-leave; a first try of this rule bracketed Predestroy and was never reached. Nothing is decided here: the
	// server's fight goes on without a copy in this game.
	constexpr bool UnloadEndsFight(bool a_gate, bool a_inDiscard) { return a_gate && a_inDiscard; }
	// `call qword ptr [rax+738h]`: the virtual StopCombat (vfunc 0xE7), as it stands at +0x5B17FF.
	constexpr bool IsStopCombatCall(const std::uint8_t* a_code)
	{
		constexpr std::uint8_t want[6]{ 0xFF, 0x90, 0x38, 0x07, 0x00, 0x00 };
		for (int i = 0; i < 6; ++i) {
			if (a_code[i] != want[i]) {
				return false;
			}
		}
		return true;
	}
	// Whether the engine's player update (+0x6F6340) says "in combat": the members of the groups that have the player as a target, and
	// the targets of the player's own group.
	constexpr bool EnginePlayerInCombat(int a_membersOnPlayer, int a_ownTargets) { return a_membersOnPlayer != 0 || a_ownTargets != 0; }

	// ---- the player's yield is the server's (r1026, 12-25; [Experimental] YieldIsServers, StopBurstValve; docs/re/AI.md 38) ----
	// Decompiled, SkyrimVR.exe 1.4.15. PlayerCharacter's DrawWeaponMagicHands (+0x6F6020, its vtable's slot at 0x1416E2770) ends a
	// sheathe with +0x6D1C50(player, true): in combat that is a tail jump (+0x6D1C81) to the player's yield +0x6D0E40(player, false).
	// A guard on its arrest package who starts talking forces the same yield (+0x5D8821, +0x6D0E40(player, true)). The yield is this
	// game's engine ending NPCs' fights by itself: with no arresting guard it walks the player's combat group, asks each fighter
	// whether it accepts and calls StopCombat on those that do; with one (+0x62DC90 names him) it sets the yielded flag (+0x12D3 bit
	// 0x40) and runs the sweep +0x7996F0 over the group's targets: for each one that is a guard (+0xE0 bit 30) StopCombat (vfunc
	// 0xE7), then the arrest package, and THEN ITS INDEX GOES BACK TO 0 AND ON TO 1: the loop ends only once no guard is left at
	// index 1 or later, that is, once every StopCombat has taken its guard out of the list. A StopCombat we refuse (StopRefused: the
	// server has that guard fighting) leaves the guard there, and the loop never ends: build 463's hosted stall-mq104-70-kill
	// (batch-1225-0526), two of three games frozen for good on the pilot's `!atk sheathe` with Whiterun's watchtower guards on them
	// for a stray blow, 200 refusals logged in 2 ms and then nothing.
	// The rule: while the server has any fight in this game, the engine's yield is not run here at all (both call sites): who stops
	// fighting a player who puts the weapon away is the server's to say, on every screen alike.
	constexpr bool YieldRuns(bool a_gate, bool a_anyServerFight) { return !(a_gate && a_anyServerFight); }

	// The valve under it, for a loop of the engine's we have not read yet: a StopCombat refused again and again for one actor
	// thread inside kStopBurstMs is a caller that waits for the stop (the sweep asked 200 times in 2 ms). A caller that asks once a
	// frame never comes near kStopBurstN in that time (it would need 800 frames a second). At the kStopBurstN-th refusal the stop is let
	// through, once and loudly: that game shows the fight ended until the mirror's next pass starts it again (a correction), instead of
	// freezing for good.
	inline constexpr int          kStopBurstN = 16;
	inline constexpr std::int64_t kStopBurstMs = 20;
	struct StopBurst
	{
		std::uint32_t who{ 0 };
		int           n{ 0 };
		std::int64_t  sinceMs{ 0 };
	};
	// Notes one refusal of `a_who` at `a_nowMs` in the thread's slots and says whether this one is let through instead (the slot starts
	// again after it). `a_gate` off: never. A slot is its actor's while the burst lasts; an idle one (older than the window) is taken.
	template <std::size_t N>
	constexpr bool StopBurstLetsThrough(bool a_gate, StopBurst (&a_slots)[N], std::uint32_t a_who, std::int64_t a_nowMs)
	{
		if (!a_gate) {
			return false;
		}
		StopBurst* slot = nullptr;
		for (auto& s : a_slots) {
			if (s.who == a_who && a_nowMs >= s.sinceMs && a_nowMs - s.sinceMs <= kStopBurstMs) {
				slot = &s;
				break;
			}
		}
		if (!slot) {
			slot = &a_slots[0];
			for (auto& s : a_slots) {
				if (s.who == 0 || a_nowMs < s.sinceMs || a_nowMs - s.sinceMs > kStopBurstMs) {
					slot = &s;
					break;
				}
				if (s.sinceMs < slot->sinceMs) {
					slot = &s;  // (every slot in a live burst: the oldest goes)
				}
			}
			*slot = StopBurst{ a_who, 0, a_nowMs };
		}
		if (++slot->n < kStopBurstN) {
			return false;
		}
		*slot = StopBurst{};
		return true;
	}

	// ---- a visible server NPC's mind is the server's (r913; [Experimental] PuppetNoProcess, PuppetNoPick, PuppetNoEvaluate) ----
	// Decompiled, SkyrimVR.exe 1.4.15 (docs/re/AI.md 28). A restraint (life state 6) is not tested by Actor::Update (+0x5DEE70), by the
	// high process' update it calls (+0x64A7B0 -> +0x668390; with a time step +0x64B4A0 -> +0x66A280), by the package pick (+0x64C170 ->
	// +0x6702D0 -> +0x650AD0: every fEvaluatePackageTimer = 15 s and when the game hour changes) or by Actor::EvaluatePackage (+0x5E3990).
	// So for a restrained server NPC in view this game's engine still picked a package (the client parked DoNothing again up to 0.25 s
	// later), ran that package's procedure meanwhile, stopped the idle and cleared the seat the server had commanded (+0x6898C0, at
	// every change of package), sheathed a weapon the server had drawn outside a fight and drew a teammate's when THIS game's player
	// drew (the update's own draw rule, vfunc +0x540), equipped and unequipped for it, and spoke its hellos and idle chatter (+0x6679F0).
	// The engine itself skips that update for an actor that is knocked down, that is talking to the player (HighProcessData::talkingToPC)
	// or whose package is its own DoNothing type (27): the actor still animates. The client's DoNothing (000654E2) is type 19.
	//   a_serverNpc: the server streams or drives it here (npcs::IsReplica / IsServerDriven); a_restrained: life state 6
	// The process update this frame (PuppetNoProcess): the engine's, or not run.
	constexpr bool EngineProcesses(bool a_gate, bool a_serverNpc, bool a_restrained) { return !(a_gate && a_serverNpc && a_restrained); }
	// A package pick (PuppetNoPick; every road to one: the update, a dialogue's start and end, a scene, an alias, a move to another cell,
	// EvaluatePackage) and Actor::EvaluatePackage itself (PuppetNoEvaluate; it stops the idle and clears the seat before it picks).
	//   a_ownCall: the client's own evaluation (a release to the actor's own AI): always the engine's
	constexpr bool EnginePicks(bool a_gate, bool a_serverNpc, bool a_restrained, bool a_ownCall)
	{
		return a_ownCall || !(a_gate && a_serverNpc && a_restrained);
	}
	constexpr bool EngineEvaluates(bool a_gate, bool a_serverNpc, bool a_restrained, bool a_ownCall)
	{
		return a_ownCall || !(a_gate && a_serverNpc && a_restrained);
	}
	// (r947, [Experimental] PuppetNoBlocked; docs/re/AI.md 29) The package the engine makes for an actor its player walks into: Actor::Update,
	// before the process update, on flag +0x1FC bit 27 ("movement blocked") stops the actor and puts a created MovementBlocked package
	// (type 36) on it (+0x5E4DB0). Decided by this game's player's body alone, so on one screen only: made, or not, for this actor.
	constexpr bool EngineMakesBlocked(bool a_gate, bool a_serverNpc, bool a_restrained) { return !(a_gate && a_serverNpc && a_restrained); }
	// (r962; docs/re/AI.md 34; [Experimental] PuppetSlotsHeld, PuppetHeldAcrossLoad) Whether the mind guards take an actor as held:
	//   a_life == 6: restrained. a_liftedInCall: our restraint is off for one engine call (Replica.h InCallLift): the fight's start ends the
	//   interrupt package and re-picks inside that very call. a_afterLoad: a save has just loaded (kAfterLoadHold): it put
	//   the life state back to alive (0). Dying, dead, down and bleeding out are the engine's own in any case.
	constexpr bool HeldMind(int a_life, bool a_liftedInCall, bool a_afterLoad) { return a_life == kLifeRestrained || (a_life == 0 && (a_liftedInCall || a_afterLoad)); }
	// (r1034, class AM; docs/re/AI.md 39; [Experimental] PuppetHeldAcrossSwap) The third such moment: THIS client takes a held character down, changes
	// what it is or stands it up again (LeveledPick's swap, a server's Enable shown here, a Resurrect). TESObjectREFR::Enable (+0x2A9890) gives
	// the actor a new AIProcess and calls EvaluatePackage and Actor::Update on it INSIDE the call, frames before our next pass has its 3D. The
	// window opens before the first of our engine calls and closes in the pass that has restrained it with its 3D here, never by a time.
	//   a_open: that window, for this actor. True: the guards take life state 0 for held (HeldMind's third argument), as after a load.
	constexpr bool HeldAcrossSwap(bool a_gate, bool a_session, bool a_open) { return a_gate && a_session && a_open; }
	// The life state it is shown with: restrained before the Enable, which writes none itself. Only over alive (0): dying, dead, down and
	// bleeding out stay the engine's. a_server: the server streams or drives it here.
	constexpr int LifeBeforeShown(bool a_gate, bool a_session, bool a_server, int a_life)
	{
		return a_gate && a_session && a_server && a_life == kLifeAlive ? kLifeRestrained : a_life;
	}
	// Whether this pass holds it anew, whatever the record remembers (restraint and DoNothing: its process is a new one), and closes the window.
	// a_down: we have asked for it to go down and not shown it again. The engine carries a Disable out as a queued task (+0x5CEA50), so its old
	// 3D is still here, and it not yet disabled, in the pass of that same frame: too early.
	constexpr bool HoldsAnew(bool a_heldAcrossSwap, bool a_down, bool a_disabled, bool a_loaded3D) { return a_heldAcrossSwap && !a_down && !a_disabled && a_loaded3D; }
	// Whether the first hold of a replica restrains it. a_listed: the server's list names it. One streamed before the list named it was only put
	// on DoNothing (life state 0) and remembered as restrained; in a session nobody's engine runs it either way (NoLocalAi).
	constexpr bool FirstHoldRestrains(bool a_gate, bool a_noLocalAi, bool a_session, bool a_listed) { return a_listed || (a_gate && a_noLocalAi && a_session); }
	// (r1036, class AO; docs/re/AI.md 40; [Experimental] PuppetHeldFirstFrames) The fifth, and the default: from the first engine call that meets an
	// actor until our pass has given its word on it. The engine makes a process, picks a package inside the very call that takes the actor to
	// the high list (+0x5F7BC0) and updates it every frame from then on, wherever our pass is. The word is the pass's own mark, for one AIProcess.
	enum class PassWord
	{
		kNone,  // no pass has met it since its 3D came (or its process is another one)
		kHeld,  // met and held: what it is from here on is said by its restraint and the server's lists
		kLeft   // met and left to this game on purpose (FirstMeeting)
	};
	//   a_noLocalAi: in a session nobody the server has not named is this game's either (NoLocalAi); 0: only the named ones are held.
	// One the server has not named has no list to hold it once the pass has restrained it: our word does, until the list or a kLeft.
	constexpr bool HeldByDefault(bool a_gate, bool a_session, bool a_noLocalAi, bool a_server, PassWord a_word)
	{
		return a_gate && a_session && (a_server || a_noLocalAi) && (a_word == PassWord::kNone || (a_word == PassWord::kHeld && !a_server));
	}
	// The red: a guard let the engine have a living actor nobody's pass had met. a_own: the client's own call.
	constexpr bool EngineHadItFirst(bool a_session, int a_life, bool a_own, PassWord a_word)
	{
		return a_session && !a_own && (a_life == 0 || a_life == kLifeRestrained) && a_word == PassWord::kNone;
	}
	// What the pass does with an actor of the lists. a_leave: left to this game on purpose (a player's body, a seat's or a fight's window, the
	// server's ragdoll, an unnamed one with NoLocalAi 0). a_wait: its engine calls are under way (disabled, our own swap, a fresh copy, just
	// moved out of our cells): no word yet, the guards hold it. kRestrain: nobody has restrained it: now, and that is the word.
	enum class First { kWait, kLeave, kHeld, kRestrain };
	constexpr First FirstMeeting(bool a_gate, bool a_loaded3D, bool a_leave, bool a_wait, int a_life, PassWord a_before)
	{
		if (!a_loaded3D) {
			return First::kWait;
		}
		if (a_leave) {
			return First::kLeave;
		}
		if (a_life != 0 || a_before != PassWord::kNone) {
			return First::kHeld;  // (restrained; or dying, dead, down: the engine's own; or met before: SlippedHold's to say)
		}
		return a_wait || !a_gate ? First::kWait : First::kRestrain;
	}
	// The engine's reset of an actor's package (+0x64E9D0, from EndInterruptPackage over an engine-made package and from EndDialogue: the idle stopped, the furniture cleared, the base slot emptied, a new pick made by the
	// pickers directly, not through +0x64C170): the engine's, or not made.
	constexpr bool EngineResetsPackage(bool a_gate, bool a_serverNpc, bool a_held, bool a_ownCall) { return a_ownCall || !(a_gate && a_serverNpc && a_held); }
	// What is written into a package slot (+0x644510; the base slot and the run-once slot have this one writer) when a_asked is asked for.
	// (r1079) Which of the guards' lines about a package this game's engine ended, asked for or reset are said: the first `kPerRoad` of each actor by
	// each road (the engine's calling address), counted from the last save's load. Before, the first 300 of a whole session: build 471's launch
	// save stands in Morthal, where four actors' scene asks every frame, and the 300 were gone 2 s in (10:24:55). The probe puppet-slots-servers
	// waits for the wolves' line at 10:29: it could not come, on 460 either. `kLines`: a bound for one load.
	struct RoadLines
	{
		static constexpr int         kPerRoad = 2;
		static constexpr std::size_t kLines = 4000;
		std::unordered_map<std::uint64_t, int> said;
		std::size_t                            lines = 0;

		bool Say(std::uint32_t a_actor, std::uint32_t a_road)
		{
			if (lines >= kLines) {
				return false;
			}
			auto& n = said[(static_cast<std::uint64_t>(a_actor) << 32) | a_road];
			if (n >= kPerRoad) {
				return false;
			}
			++n, ++lines;
			return true;
		}
		void Clear() { said.clear(), lines = 0; }
	};
	constexpr std::uint32_t SlotPackage(bool a_gate, bool a_serverNpc, bool a_held, bool a_ownCall, std::uint32_t a_asked, std::uint32_t a_doNothing)
	{
		return EngineResetsPackage(a_gate, a_serverNpc, a_held, a_ownCall) ? a_asked : a_doNothing;
	}
	// The package an actor runs: the run-once slot's, else the base slot's (as Actor::GetCurrentPackage). 0: none.
	constexpr std::uint32_t RunningPackage(std::uint32_t a_runOnce, std::uint32_t a_base) { return a_runOnce ? a_runOnce : a_base; }
	// A server NPC the client believes held but whose life state is alive again, with no window of ours open (a seat's walk): this game's engine
	// has it. Held again at once, and said (the gym fails on the line).
	constexpr bool SlippedHold(bool a_serverNpc, bool a_thoughtHeld, int a_life, bool a_ownWindow) { return a_serverNpc && a_thoughtHeld && a_life == 0 && !a_ownWindow; }
	// The update's own draw rule, as decompiled (+0x668390, outside the engine's combat state): drawn when a teammate's player has a
	// weapon out within fAIDistanceTeammateDrawWeapon (2000), when its package or its extra data says "weapons drawn", or when it is
	// alerted; otherwise a drawn weapon is sheathed. What the engine wants this frame for an actor it processes.
	constexpr bool EngineWantsDrawn(bool a_teammate, bool a_playerDrawn, float a_playerDist, bool a_packageDrawn, bool a_alerted)
	{
		return (a_teammate && a_playerDrawn && a_playerDist < 2000.0f) || a_packageDrawn || a_alerted;
	}
	constexpr double kEvaluatePackageTimer = 15.0;  // fEvaluatePackageTimer: the standing pick's period (and at every change of game hour)

	// ---- what the cut update did for a puppet that was no decision (r916; [Experimental] PuppetIdleStopRetry, PuppetQueuedTalkDropped) ----
	// Decompiled, SkyrimVR.exe 1.4.15 (docs/re/AI.md 29). Before anything it decides, the high process' update (+0x668390) does two things:
	//  1. the retry of a forced idle stop. AIProcess::StopCurrentIdle(actor, true) (+0x6548C0) sends the stop action to the graph; when the
	//     graph refuses it and still says an idle plays (+0x5D9200) it sets middleHigh+0x330 (its one writer), and the update's first act
	//     the next frame is the same call again. The stop itself is asked outside the update, for a puppet too: the idle's upkeep in
	//     Actor::Update (+0x688F70, when the mover moves under a playing idle: +0x5D9240), a script's next idle, a seat's entry. With the
	//     update not run (PuppetNoProcess) nobody asked again: an idle whose stop was refused once played on.
	//  2. the start of a queued conversation. SetDialogueWithPlayer (+0x5D8340) on an actor whose 3D is not loaded (or in a must-exit
	//     seat: answered "no" for a puppet, Talk.cpp TalkSeatedPuppet) opens nothing: it queues (+0x665E30, its one writer: high+0x464,
	//     the topic +0x270, force greet +0x463), and the update, on its first frame with the 3D here, starts it when ITS game's player
	//     is within fAIActivateReach 300 and drops it otherwise. A talk with a puppet is opened by the client on the server's word
	//     (Talk.cpp: the held Activate, a forced greet's retried open) and never needs that queue; with the update not run nothing
	//     resolved it, so it stayed set and would fire the day the puppet is handed back to the engine.
	// A talk itself needs nothing of the update: the engine does not run it for an actor talking to the player (talkingToPC, Actor::Update's
	// own test), and the said line's end (vfunc 0x40) and the voice's graph variables (+0x659C60) are Actor::Update's, before the cut.
	// The rules, for an NPC whose update is not run: a pending forced stop is asked again each frame until the graph takes it (the
	// engine's own call: it reads the graph and the default objects, nothing of the AI), and a queued conversation is dropped.
	constexpr bool RetriesIdleStop(bool a_gate, bool a_notProcessed, bool a_stopPending) { return a_gate && a_notProcessed && a_stopPending; }
	constexpr bool DropsQueuedTalk(bool a_gate, bool a_notProcessed, bool a_queued) { return a_gate && a_notProcessed && a_queued; }
	// The engine's own start of a queued conversation, as decompiled (+0x668390's top, the actor not the menu's speaker): within reach of
	// THIS game's player (out of reach it drops the queue). What the engine does for an actor it processes: a start decided by one
	// game, by its own player's place.
	constexpr bool EngineStartsQueuedTalk(bool a_queued, float a_distToThisPlayer) { return a_queued && a_distToThisPlayer < 300.0f; }

	// ---- the story's restraint (mq-run round 82; [Experimental] StoryRestraint) -----------------------------------------------------------
	// A story command Actor.SetRestrained (FXDragonMoundScript.OnCellLoad: Sahloknir restrained in his mound until Alduin's activation
	// says false) is the story's decision. Our replica bookkeeping restrains and unrestrains too (Silence / Unsilence, a seat's or a
	// fight's moment): with the engine's one restraint flag, our `SetRestrained 0` undid the story's. stall-mq106-72-mound (batch-1128-1516):
	// ownership moved to the host, its client released its replica (Unsilence), the engine took the dragon out of furniture 000D33B8
	// 80 ms later and Freya's engine put him in combat (MQ106 110 by her report). Rule: the story's last word on an actor (true / false,
	// none) decides whether our own unrestraint may run: never over a story restraint.
	enum class StoryRestraint
	{
		kNone,     // the story never said
		kHeld,     // the story's SetRestrained(true) (or no argument: Papyrus defaults to true)
		kReleased  // the story's SetRestrained(false)
	};
	constexpr StoryRestraint StoryRestraintAfter(bool a_arg, bool a_hasArg) { return (!a_hasArg || a_arg) ? StoryRestraint::kHeld : StoryRestraint::kReleased; }
	// (r847, [Experimental] NoLocalAi) CLAUDE.md's hard rule, fail closed: in a session (InCoop: from the first time a server took us in, through a
	// lost connection too) an actor loaded here is held, named by the server or not. Not our player, not a player's body (a pose drives
	// it), not a dead one (no AI; a restraint would stand it up, RestrainKeepsLife), not one the replica path drives already.
	constexpr bool HoldsUnspoken(bool a_gate, bool a_session, bool a_player, bool a_body, bool a_dead, bool a_replica)
	{
		return a_gate && a_session && !a_player && !a_body && !a_dead && !a_replica;
	}
	// Whether anything may hand an actor to this game's own AI (a quiet stream, kNpcOwned, an unridden mount).
	constexpr bool MayReleaseToLocalAi(bool a_gate, bool a_session) { return !a_gate || !a_session; }

	// Whether this game is in a co-op session: from the first time a server took it in until the player leaves on purpose (net::Left: the
	// network client stopped for good). A lag, a lost connection, a reconnect under way and a server restart are not leaving: not joined
	// at the moment, still in the session, every NPC stays held. Never ends by a time limit.
	constexpr bool InCoop(bool a_was, bool a_joined, bool a_left) { return !a_left && (a_was || a_joined); }
	// The one frame the session ends: what our hold restrained goes back to the game (single player again), once.
	constexpr bool ReleasesOurHolds(bool a_was, bool a_is) { return a_was && !a_is; }

	constexpr bool           MayUnrestrain(bool a_gate, StoryRestraint a_story) { return !a_gate || a_story != StoryRestraint::kHeld; }

	// The watch on a death this game applied (or found already applied), from the moment the server's word arrived: while loaded and
	// in the restraint's life state 6 within kDeathWatch s, the corpse was stood up by a restraint this rule's door did not cover, and it is
	// killed again (at most kDeathWatchTries times, one try every kDeathWatchEvery s). Only life state 6: a resurrection (a scene's
	// console `resurrect`, a script's Resurrect) leaves life state 0 and is the story's (batch-1128-0915: the watch on the checkpoint's
	// dead wolves killed the scene's own resurrected ones again, life state 0, 15 and 18 s after the load).
	constexpr double kDeathWatch = 20.0, kDeathWatchEvery = 0.5;
	constexpr int    kDeathWatchTries = 5;
	constexpr bool   DeathRewatch(bool a_loaded, int a_lifeState, double a_sinceWord, double a_sinceTry, int a_tries)
	{
		return a_loaded && a_lifeState == kLifeRestrained && a_sinceWord <= kDeathWatch && a_sinceTry >= kDeathWatchEvery && a_tries < kDeathWatchTries;
	}

	// ---- a remembered death is the server's ledger's, not the game's memory (mq-run round 103; [Experimental] DeathLedgerOwns) ------------
	// batch-1129-0809 combat-continuity-ends (request 1795933570684): the host applied the wolves 0009B0DD/DB's deaths at 08:45:46 (the old
	// run's ledger); at 08:45:56 a fresh server (no death for them) started, the scene's save had them alive, and at 08:46:02 the watch above,
	// which outlived the old run, killed both again ("came back to life here 15.8 s ... life state 6 ... killed again") while Bjorn's and
	// Freya's games had them alive and fighting. A death this game remembers (the watch; a held one) stands only while the server still says
	// so: the same run of the server, not retracted (`alive`, a ledger value 0), and where the state pipeline carries deaths, its live ledger
	// has the actor dead (a fresh run, or a join's replay with no death for it, is "alive"). While the ledger is not live (a reconnect before
	// `ready`) nothing is done: re-checked the next frame.
	//   a_ledger: the pipeline's ledger value for the actor's death (kLedgerNone none, 0 alive, else dead)
	constexpr int kLedgerNone = -1;
	enum class Remembered { kStands, kWait, kGone };
	constexpr Remembered RememberedDeath(bool a_sameRun, bool a_retracted, bool a_pipeOwnsDeaths, bool a_ledgerLive, int a_ledger)
	{
		if (!a_sameRun || a_retracted) {
			return Remembered::kGone;
		}
		if (!a_pipeOwnsDeaths) {
			return Remembered::kStands;  // (no ledger in this session: the relay's word of this run stands)
		}
		if (!a_ledgerLive) {
			return Remembered::kWait;
		}
		return a_ledger != kLedgerNone && a_ledger != 0 ? Remembered::kStands : Remembered::kGone;
	}

	// ([Experimental] FlyState, mq-run round 303) A puppet dragon the server flies: its graph follows the server's flight state
	// (`shieldkin.npc fly`; GetFlyingState's 0 ground, 2 cruising, 3 hovering, 4 landing). One graph event per step, from the state the
	// graph was last driven to (a_shown) toward the server's (a_want). The events are dragonbehavior.hkx's own (the catalogue's events.txt:
	// TakeOff, HoverStart, HoverToCruise, FlyStopDefault, BeginLand, LandEnd); which of them the engine's own flight code sends on its
	// transitions is not decompiled (OPEN), so this is the graph's vocabulary, driven by the server, not the engine's sequence.
	struct FlyEvent
	{
		std::string_view event;  // empty: nothing to send
		int              next;   // the shown state once the graph took it
	};
	constexpr int kFlyGround = 0, kFlyCruise = 2, kFlyHover = 3, kFlyLanding = 4;
	constexpr double kFlyRetry = 1.0;  // a graph that refused the event is asked again this often
	// The engine's own fly state (ActorState1::flyState) as a shown state: none / perching -> ground, take-off / action -> cruise.
	constexpr int FlyShownOf(int a_engine)
	{
		switch (a_engine) {
		case 1: case 2: case 6: return kFlyCruise;
		case 3: return kFlyHover;
		case 4: return kFlyLanding;
		default: return kFlyGround;
		}
	}
	constexpr FlyEvent FlyStep(int a_shown, int a_state)
	{
		// (r934) the server's flying fight also says 1 (take-off) and 6 (an attack pass): shown as cruising, as FlyShownOf reads the engine's
		const int a_want = a_state == 1 || a_state == 6 ? kFlyCruise : a_state;
		if (a_want == a_shown || (a_want != kFlyGround && a_want != kFlyCruise && a_want != kFlyHover && a_want != kFlyLanding)) {
			return { {}, a_shown };
		}
		switch (a_shown) {
		case kFlyGround:
			return { "TakeOff", kFlyCruise };  // (to hover or a landing: up first, then on from cruise)
		case kFlyCruise:
			return a_want == kFlyHover ? FlyEvent{ "HoverStart", kFlyHover } : FlyEvent{ "FlyStopDefault", kFlyLanding };
		case kFlyHover:
			return a_want == kFlyCruise ? FlyEvent{ "HoverToCruise", kFlyCruise } : FlyEvent{ "BeginLand", kFlyLanding };
		case kFlyLanding:
			return a_want == kFlyGround ? FlyEvent{ "LandEnd", kFlyGround } : FlyEvent{ "TakeOff", kFlyCruise };
		default:
			return { {}, a_shown };
		}
	}
	// Whether its engine may take off on its own (ActorState2::allowFlying, the bit Actor::CanFly reads: docs/re/AI.md IsAllowedToFly
	// 698): never on the ground the server holds it on; in the air it stays allowed (cleared aloft, the engine lands it: Prevent Flying).
	constexpr bool FlyAllowOwn(int a_want) { return a_want != kFlyGround; }

	// (r969, [Experimental] FlyGraphOwn) The same drive by the graph's own transitions, read from dragonbehavior.hkx (docs/re/AI.md 35).
	// The engine's flyState is written only by the graph's events, so it says where the graph is: nothing is remembered beside it.
	//   ST_Ground --TakeOff--> ST_TakeOff (ground clip 0.67 s, then FlightTakeOff = 1) --its clip's end--> ST_Flight (FlightCruising = 2)
	//   ST_Flight --HoverStart--> ST_Hover (FlightHovering = 3) --HoverToCruise--> ST_Flight; ST_Hover has no way to ST_Land or ST_Ground
	//   ST_Flight --FlyStopDefault--> ST_Land (FlightLanding = 4): Approach --BeginLand--> TouchDown (on entry FlightLanded = 0) --the
	//   clip's end, its own LandEnd--> ST_Ground. A LandEnd of ours in the approach skips TouchDown: the engine stayed in 4, flying, on
	//   the ground (build 459).
	// a_engine: its flyState now. a_state: the server's. Empty: the graph is there, or on its way there by its own clips.
	constexpr int kFlyTakeOff = 1, kFlyPerched = 5, kFlyAction = 6;
	constexpr std::string_view FlyGraphEvent(int a_engine, int a_state)
	{
		if (a_state < kFlyGround || a_state > kFlyAction) {
			return {};
		}
		const bool down = a_state == kFlyGround || a_state == kFlyLanding;
		switch (a_engine) {
		case kFlyGround:
			return down || a_state == kFlyPerched ? std::string_view{} : std::string_view{ "TakeOff" };
		case kFlyPerched:
			return a_state == kFlyPerched ? std::string_view{} : std::string_view{ "TakeOff" };
		case kFlyCruise:
			return down ? std::string_view{ "FlyStopDefault" } : a_state == kFlyHover ? std::string_view{ "HoverStart" } : std::string_view{};
		case kFlyHover:
			return a_state == kFlyHover ? std::string_view{} : std::string_view{ "HoverToCruise" };  // (to land: cruise first)
		case kFlyLanding:
			// The server has him down, or up again: end the approach at its touch-down. While the server still lands him, the clip runs.
			return a_state == kFlyLanding ? std::string_view{} : std::string_view{ "BeginLand" };
		default:
			return {};  // take-off or an action: its own clip ends it
		}
	}
	// Whether to send it now: a new event at once; one the graph took, again after kFlyRetry (its state follows a clip later); one it
	// refused, after kFlyRefusedRetry (the touch-down clip still runs when the server takes him up).
	constexpr double kFlyRefusedRetry = 0.25;
	constexpr bool FlySendNow(bool a_sameEvent, bool a_lastTaken, double a_since)
	{
		return !a_sameEvent || a_since >= (a_lastTaken ? kFlyRetry : kFlyRefusedRetry);
	}

	// ---- (mq-run round 307) a scene the server runs is not also run by a game ([Experimental] ServerScenes) ------------------------------
	// The server plays a story quest's scenes (`shieldkin.scene playing`: scene, quest, phase). A game's engine copy of such a scene (the
	// save had it playing, the game's own stage fragment started it, or the server's Scene.Start command started it here for its lines)
	// only shows: its phase fragments (SF_) never run here, and a copy the server does not play is stopped once it has played kSceneGrace
	// here (the server's own start reaches a game as a command and as a line; the grace covers either coming first).
	constexpr double kSceneGrace = 3.0;
	struct GameScene
	{
		bool   gate{};            // [Experimental] ServerScenes
		bool   streamHeard{};     // this server sends the stream (a line heard since we connected): an older server stops nothing
		bool   questServers{};    // the scene's quest is one the server runs (its stage ledger has it)
		bool   playingHere{};     // BGSScene::isPlaying in this game
		bool   serverPlays{};     // the server's set has the scene
		double playingHereFor{};  // seconds this game has had it playing (since we first saw it so)
		int    serverPhase{};     // the server's phase of it (the stream's; -1: listed, waiting to begin there)
	};
	enum class SceneStep
	{
		kLeave,
		kStop
	};
	// (r479, leg 07) a scene the server lists at phase -1 waits to begin there (its start test): it has not begun, so the engine's copy is
	// stopped as one the server does not play; the host's MQ201BoardCarriageScene ran ahead of the server's and drove the host off alone.
	constexpr SceneStep GameSceneStep(const GameScene& a_s)
	{
		const bool serverBegun = a_s.serverPlays && a_s.serverPhase >= 0;
		if (!a_s.gate || !a_s.streamHeard || !a_s.questServers || !a_s.playingHere || serverBegun) {
			return SceneStep::kLeave;
		}
		return a_s.playingHereFor >= kSceneGrace ? SceneStep::kStop : SceneStep::kLeave;
	}
	// A scene fragment (SF_<scene editor id>_<form>) of a server quest's scene never runs here: the server's scene runs it, and its commands
	// reach every game from there (a stage it sets is the server's; round 300: the host's own copy set MQ302 120 42 s early).
	constexpr bool DropSceneFragment(bool a_gate, bool a_streamHeard, bool a_questServers) { return a_gate && a_streamHeard && a_questServers; }

	// ---- (mq-run round 331) the world host's game as a puppet for quest stage fragments ([Experimental] HostPuppet) ----------------
	// A guest's game never runs a quest's stage fragment (QF_) while the server runs the quests; the world host's ran every one (the
	// server skipped it when it sent a stage's commands). Round 329, Helgen: the host's own QF_MQ101_0003372B.Fragment_316 released
	// its player; the server never told it to. The host drops them like a guest only when ALL of: the gate is on; the server's caps
	// said `host_puppet` (server-rs/src/hostpuppet.rs: it sends the host every story command; an older server, or one with the switch
	// off, never says it, so the two halves cannot be on apart: round 73 dropped QF_ in the host without the server's half and the
	// host's new game stayed at the main menu); and the quest is one the server has (its stage ledger has a line for it, or the server
	// set a stage of it). A quest the server has not started or adopted is the engine's own: MQ101 0, the new game's start, runs in
	// the host and reaches the server by the host's report (the server then does not send that one outcome back to the host).
	constexpr std::string_view kHostPuppetCap = "host_puppet";

	// Does the server's caps line (space-separated words) say `a_word`?
	constexpr bool CapsSay(std::string_view a_caps, std::string_view a_word)
	{
		std::size_t i = 0;
		while (i < a_caps.size()) {
			while (i < a_caps.size() && a_caps[i] == ' ') {
				++i;
			}
			std::size_t j = i;
			while (j < a_caps.size() && a_caps[j] != ' ') {
				++j;
			}
			if (j > i && a_caps.substr(i, j - i) == a_word) {
				return true;
			}
			i = j;
		}
		return false;
	}

	// The quest of a stage fragment's class (QF_<editor id>_<form id, 8 hex>: the form id as the editor wrote it, the server's
	// numbering); 0 when the name is not one (then the quest is nobody's the server has: the host runs it).
	constexpr std::uint32_t QuestOfFragmentClass(std::string_view a_class)
	{
		if (a_class.size() < 12 || a_class[a_class.size() - 9] != '_') {
			return 0;
		}
		std::uint32_t v = 0;
		for (std::size_t i = a_class.size() - 8; i < a_class.size(); ++i) {
			const char c = a_class[i];
			const int  d = c >= '0' && c <= '9' ? c - '0' : c >= 'a' && c <= 'f' ? c - 'a' + 10 : c >= 'A' && c <= 'F' ? c - 'A' + 10 : -1;
			if (d < 0) {
				return 0;
			}
			v = (v << 4) | static_cast<std::uint32_t>(d);
		}
		return v;
	}

	// Is the world host's game a puppet for stage fragments (the mode logged at the handshake)? (r760: [Experimental] HostPuppet
	// productionized; the mode is the server's word alone, its gate argument and the gate-off answers are gone)
	constexpr bool HostPuppetMode(bool a_serverSaid) { return a_serverSaid; }

	// Does this game set the server's stages of one quest one at a time, kStageGap apart (Quests.cpp Update)? Only a world host that
	// still runs the stage fragments itself: its own fragment may set the next stage within a few frames, so it waits to see. A puppet
	// host runs no fragment, so it applies them at once, as a guest does (build 402, leg 01 with HostPuppet=1: the server set MQ102 150,
	// 160 and 200 in one tick and stopped the quest; the host applied 150, waited the gap, found the quest stopped and stayed at 150
	// while both guests, which applied all three at once, ended at 200).
	constexpr bool StagesOneAtATime(bool a_worldHost, bool a_serverSaid) { return a_worldHost && !HostPuppetMode(a_serverSaid); }

	// (r833, 12-17) Does this game put the story's world effects on itself (Quests.cpp ApplyWorldEffects: Helgen's tower wall gets
	// "Open" at MQ101DragonAttack 40)? A guest always has: its Alduin is a replica that never perches, so nothing bites its wall in. The
	// world host was left out (10-25, f6565a25) because the NPCs' authority's game played the perch and the bite itself. A puppet host
	// (the server's caps said host_puppet; the server runs the story and its NPCs) drives Alduin as a replica too, and its wall stayed
	// whole, collision and all: batch-1218-0407/96c3c152 (and 0208, 0155/b129815f), the host's pilot was caught in the tower's hole on every
	// try (a ledge at z 9134, along 78 of the jump's line) where Bjorn and Freya, whose games had opened it, crossed; the server logged
	// `DIVERGED Clara(#2) ref 0006CF54 'DragonTowerHole01' pose`. A puppet world host applies them as a guest does (12-18: the
	// [Experimental] WorldEffectsHost switch was proven in game and removed with the old path: dev/r833 batch-1218-0731/3ad3cd40, the
	// host's `'Open' to 0006CF54's graph here (taken)`, nav-helgen-party-gate PASS; without it, batch-1218-0857/8fbeea64, the host never
	// opened it and the scene failed "host 000CD6AC: did not go there"). Only a host that runs its own fragments (an old server: its
	// Alduin perches and bites the wall itself) is left out. a_tuned ([Tune] quests.worldEffects): every game, whatever its role.
	constexpr bool WorldEffectWanted(bool a_serverRuns, bool a_worldHost, bool a_serverSaid, bool a_tuned)
	{
		return a_tuned || (a_serverRuns && (!a_worldHost || HostPuppetMode(a_serverSaid)));
	}

	// (r1082, 12-27) Has a world effect's stage happened? Not `current >= stage`: Helgen's attack runs its stages out of number, 25, 50 (the
	// tower's door shut behind the party), 30, 40 (Alduin's bite), 103, so at 50 every game bit the wall in 45 s before the server did (build
	// 467 21:28:38 against its 40 at 21:29:32; build 472). a_done: the stage has run here. a_after: a stage only reached once it has (a save's
	// list of the stages that ran does not hold every one). a_gate: [Experimental] WorldEffectOnDone; 0: the number alone, as before.
	constexpr bool WorldEffectDue(bool a_gate, bool a_done, std::uint16_t a_current, std::uint16_t a_stage, std::uint16_t a_after)
	{
		return a_gate ? a_done || a_current >= a_after : a_current >= a_stage;
	}

	// (r497) The game's answer to the caps (server hostpuppet.rs `Word`): sent, on the reliable channel, the instant this game hears
	// caps that say `host_puppet`, and its drop flips at that same instant, so the server decides per game from what the game does,
	// never from its own switch alone: `qf 1` = as the world host it drops the server's quests' QF_ (send it every command). (`qf 0`, it
	// runs them itself, was the answer with [Experimental] HostPuppet off: gone with it, r760; the server still reads it from an older
	// game.) Caps without the word: no answer (an old server ignores nothing it never gets).
	inline constexpr std::string_view kHostPuppetNs = "shieldkin.delivery";
	inline constexpr std::string_view kHostPuppetWord = "puppet";
	inline constexpr std::string_view kHostRanWord = "ran";
	constexpr std::string_view HostPuppetAnswer(bool a_serverSaid)
	{
		return !a_serverSaid ? std::string_view{} : std::string_view{ "qf 1" };
	}
	// (r497) Does the world host say `ran <quest> <stage>` before its report of a stage (its engine runs that quest's stage fragments
	// itself: the engine's own start, MQ101 0, or a quest it has not heard the server has)? The same test as DropQuestFragment's for
	// the host, so the server takes the game's word instead of guessing from its ledger (hostpuppet.rs's old window). Only a puppet
	// host says it: otherwise the server treats every report as the engine's anyway.
	// (r966) With NoHostWords the host drops that fragment too and never says it: the server starts every quest from its own record.
	constexpr bool HostSaysRan(bool a_serverRuns, bool a_worldHost, bool a_serverSaid, bool a_questServers, bool a_noHostWords = false)
	{
		return a_serverRuns && a_worldHost && HostPuppetMode(a_serverSaid) && !a_questServers && !a_noHostWords;
	}

	// Is a quest's stage fragment dropped here (it runs on the server; its commands come from there)?
	// (r966) a_noHostWords ([Experimental] NoHostWords): the world host's game drops what a guest's does, a quest the server has not named
	// included: before, that one ran in the host's engine alone. (Only once the server said host_puppet: it then sends the host all.)
	constexpr bool DropQuestFragment(bool a_serverRuns, bool a_worldHost, bool a_serverSaid, bool a_questServers, bool a_noHostWords = false)
	{
		if (!a_serverRuns) {
			return false;
		}
		if (!a_worldHost) {
			return true;  // a guest: as before
		}
		return HostPuppetMode(a_serverSaid) && (a_questServers || a_noHostWords);
	}

	// ---- (r482) one rule for every fragment the VM dispatches: a game never runs a stage (QF_), scene (SF_) or package (PF_)
	// fragment of a quest the server runs; a fragment of a quest the server does not run is untouched (Quests.cpp DispatchHook) ----
	// Before r482 [Experimental] SceneFragsServer dropped EVERY SF_/PF_ fragment while the server ran the quests, ambient and side
	// quests' packages included (client-authority-audit-1208 item 3); now it is scoped by the quest, as ServerScenes is: a package's
	// quest is its owner quest (TESPackage QNAM; none: the engine's own), a scene's its parent quest, a stage fragment's its class name.
	// The server runs the package ends of the walks its sim drives (main.rs `take_package_events`: PF_ in the story's VM; round 55's
	// MQ104 48), and the quest set is the one the server already sends: its stage ledger (story::AuthorityStages) and the stages it set.
	enum class FragKind
	{
		kOther,
		kStage,    // QF_<editor id>_<quest form>
		kScene,    // SF_<editor id>_<scene form>
		kPackage,  // PF_<editor id>_<package form>
	};
	constexpr FragKind FragmentKind(std::string_view a_class)
	{
		if (a_class.size() < 3 || a_class[2] != '_' || (a_class[1] | 0x20) != 'f') {
			return FragKind::kOther;
		}
		const char a = static_cast<char>(a_class[0] | 0x20);  // (any case: the VM's class names are as the compiler wrote them)
		return a == 'q' ? FragKind::kStage : a == 's' ? FragKind::kScene : a == 'p' ? FragKind::kPackage : FragKind::kOther;
	}
	constexpr std::string_view FragmentNoun(FragKind a_k)
	{
		return a_k == FragKind::kStage ? "stage" : a_k == FragKind::kScene ? "scene" : a_k == FragKind::kPackage ? "package" : "other";
	}
	struct Fragment
	{
		FragKind kind{};
		bool     serverRuns{};        // this game plays on a server that runs the quests (Quests.cpp ServerRuns)
		bool     worldHost{};         // this game is the world host
		bool     questServers{};      // the fragment's quest is one the server runs (its stage ledger has it, or it set a stage of it)
		bool     sceneStream{};       // the server's scene stream was heard (`shieldkin.scene playing`)
		bool     serverScenes{};      // [Experimental] ServerScenes
		bool     sceneFragsServer{};  // [Experimental] SceneFragsServer (scene AND package fragments)
		bool     hostPuppetSaid{};    // the server's caps said `host_puppet`
		bool     noHostWords{};       // (r966) [Experimental] NoHostWords
	};
	// Is this fragment dropped here (the server runs it; its commands reach every game from there)?
	constexpr bool DropFragment(const Fragment& a_f)
	{
		if (!a_f.serverRuns) {
			return false;
		}
		switch (a_f.kind) {
		case FragKind::kStage:
			// a guest drops every stage fragment, as before r482 (the server mirrors stage effects); the world host only a server quest's,
			// and only once the server said host_puppet (round 73: the host's half alone left the new game at the main menu)
			return DropQuestFragment(true, a_f.worldHost, a_f.hostPuppetSaid, a_f.questServers, a_f.noHostWords);
		case FragKind::kScene:
			return a_f.questServers && ((a_f.serverScenes && a_f.sceneStream) || a_f.sceneFragsServer);
		case FragKind::kPackage:
			return a_f.questServers && a_f.sceneFragsServer;
		default:
			return false;
		}
	}

	// ---- (mq-run round 307) the pilot's people list: a dragon the server flies at any distance while loaded ([Experimental] FlyerSight) --
	constexpr float kListReach = 4000.0f;  // Eyes.cpp People, Senses.cpp's people
	constexpr bool  ListActor(float a_dist, bool a_gate, bool a_serverFlies, bool a_loaded3D)
	{
		return a_dist <= kListReach || (a_gate && a_serverFlies && a_loaded3D);
	}
	// ---- (r513) the two-state watcher (Quests.cpp ScanTwoStates / TellWorldStates / the activate sink) against a strict server
	// (server-rs statepipe.rs `world_strict_on`, SK_WORLD_STRICT default on, rounds 508/508b): the server refuses a game's report of a
	// door/lock/enable/act2 change its player did not cause and puts that game back once, and resolves a granted activation of a lever
	// with activate children itself (its children's flips come to every game as act2 facts). Leg 08 (r508): a game entered a cell, its
	// gate loaded SHUT from the save, the "open" it held was never put on, and it told "shut" as the story's doing.
	// The server's caps say this word when it is strict (statepipe.rs `caps_base`); an old server's caps lack it: the old rules.
	constexpr std::string_view kWorldStrictCap = "world_strict";
	constexpr std::string_view kSeatMarkersCap = "seat_markers";  // (r1032) it tells every seat's marker (server-rs seatmarkers.rs CAP)

	// ---- (r516) the server's caps line (`shieldkin.delivery caps <words>`, server main.rs after the Welcome): how this game learns what
	// the server does. It came in with the delivery work (e956c0a8, where `resume` was its only word) and so was read only with
	// [Experimental] Delivery=1, which no gym ini sets: round 331/497's host_puppet handshake and round 513's world_strict never ran in a
	// game (diag-build400-1209a B; the server held 199 command lines for the host). Two notions, kept apart:
	//   handshake: the caps are always read and acted on (Quests.cpp OnCaps: the host-puppet answer, world_strict), Delivery or not;
	//   resume:    only the delivery feature's own behaviour (resend what we sent lately after a resumed session) needs Delivery=1.
	// "Caps seen" never means "delivery is on".
	inline constexpr std::string_view kCapsNs = "shieldkin.delivery";
	inline constexpr std::string_view kCapsName = "caps";
	inline constexpr std::string_view kResumeCap = "resume";
	constexpr bool CapsMessage(std::string_view a_ns, std::string_view a_name) { return a_ns == kCapsNs && a_name == kCapsName; }
	struct CapsRoute
	{
		bool handshake;    // run OnCaps (always)
		bool resume;       // the server keeps an outbox and our delivery is on: a resumed session resends its recent sends
		bool hostPuppet;   // the server said host_puppet (OnCaps answers `qf 1|0`)
		bool worldStrict;  // the server said world_strict (no causer-less two-state report)
	};
	constexpr CapsRoute RouteCaps(bool a_delivery, std::string_view a_caps)
	{
		return { true, a_delivery && CapsSay(a_caps, kResumeCap), CapsSay(a_caps, kHostPuppetCap), CapsSay(a_caps, kWorldStrictCap) };
	}
	// A reading this long after the watched cell changed or the reference's 3D loaded is still the load's (its cell's own setup may put
	// the save's value on after the first frame): no report, and a held value is put on again.
	inline constexpr double kTwoWatchSettle = 3.0;
	enum class TwoWatch
	{
		kBaseline,    // first reading (or already as held): remembered, nothing told
		kApplyHeld,   // differs from the value this game holds from the server: put that on, no baseline, nothing told
		kSame,        // as last seen
		kQuiet,       // changed, but inside the load's settle or as another game/the server told: re-baselined, nothing told
		kReport,      // changed with no activation of ours, an old server: told (causer-less SetOpen, as before r513)
		kUnprompted,  // the same against a strict server: never sent (it refuses it and puts us back); re-baselined, logged
	};
	// a_seen: the last reading (none: first since the cell or its 3D loaded); a_held: the server's value this game holds for it (g_wanted,
	// else its latest fact); a_sinceLoad: seconds since the cell changed or its 3D loaded; a_told: another game's/our own use's change
	constexpr TwoWatch TwoWatchStep(std::optional<bool> a_seen, bool a_read, std::optional<bool> a_held, double a_sinceLoad, bool a_told, bool a_strict)
	{
		if (a_seen && *a_seen == a_read) {
			return TwoWatch::kSame;
		}
		if ((!a_seen || a_sinceLoad < kTwoWatchSettle) && a_held && *a_held != a_read) {
			return TwoWatch::kApplyHeld;
		}
		if (!a_seen) {
			return TwoWatch::kBaseline;
		}
		if (a_sinceLoad < kTwoWatchSettle || a_told) {
			return TwoWatch::kQuiet;
		}
		return a_strict ? TwoWatch::kUnprompted : TwoWatch::kReport;
	}
	// A held server value (g_wanted) is done only when its reference has 3D, shows it, and its load's settle has passed.
	constexpr bool WantedDone(bool a_has3D, bool a_shownAsHeld, double a_sinceLoad) { return a_has3D && a_shownAsHeld && a_sinceLoad >= kTwoWatchSettle; }
	// Is an activate child of our player's activation watched (and its change told, SetOpen with cause 'p')? Not against a strict server:
	// it resolves the activation (main.rs act2_flips) and the child's state is its act2 fact only.
	constexpr bool WatchChild(bool a_strict) { return !a_strict; }
	// After our player's activation the server resolves: our engine's children walk still runs here and may lead (shown, unreported); once
	// the server's fact for the child has landed since that activation, the fact is absolute: put it on whenever the resting reading
	// differs (the walk's flip landing after the fact's apply is the double flip).
	constexpr bool ChildRearm(std::optional<bool> a_held, bool a_factSinceActivation, bool a_read, bool a_busy)
	{
		return a_held && a_factSinceActivation && !a_busy && *a_held != a_read;
	}

	// (r921, 12-21; docs/re/AI.md 30; [Experimental] PuppetLookServer) Where a restrained server NPC looks, and its body's turn to it,
	// are the server's word (ShieldKin.Show kind 7, present.rs / looks.rs), never this game's engine's. The engine keeps one target
	// handle per head-track slot (HighProcessData +0x140: 0 default, 3 combat, 4 dialogue) and looks at the highest set one; its own
	// writers from a game's view are the pick in Actor::ProcessTracking (+0x616D90, called at +0x616347: this game's player first), the
	// path's look-ahead point (+0x609D90 at +0x6165AD) and the turn of the body to the look point (+0x6087B0 at +0x616646).
	inline constexpr int           kLookNothing = 0, kLookActor = 1, kLookPoint = 2;  // the word's `what`
	inline constexpr int           kSlotDefault = 0, kSlotCombat = 3, kSlotDialogue = 4;  // the engine's HEAD_TRACK_TYPE, the word's `why`
	inline constexpr std::uint32_t kLookPlayer = 0x7F000000u;  // a player's body as a target: kLookPlayer | player id (sk/net/StatePipe.h kPlayerTarget)
	// The probe's reading (Npcs.cpp ApplyServerLooks' "as this game's engine reads it" line): made this long after a new word, and a
	// turned body counts as shown within this many degrees of the server's heading (the replica eases to the stream's heading).
	inline constexpr double kLookReadAfter = 1.5;
	inline constexpr float  kLookReadTolDeg = 15.0f;
	// The engine's own pick of a default look target, its path look-ahead point and its body turn to the look point: the engine's, or
	// not made (a_gate: PuppetLookServer; a_serverNpc: npcs::IsReplica / IsServerDriven; a_restrained: life state 6).
	constexpr bool EnginePicksLook(bool a_gate, bool a_serverNpc, bool a_restrained) { return !(a_gate && a_serverNpc && a_restrained); }
	constexpr bool EngineTurnsToLook(bool a_gate, bool a_serverNpc, bool a_restrained) { return !(a_gate && a_serverNpc && a_restrained); }
	// The slot the server's word is put in with the engine's own setter (+0x682C50): a talk's in the dialogue slot (what
	// SetDialogueWithPlayer does on the talker's game), any other actor in the default slot; -1: no slot (nothing, a point, a word whose
	// time has run out, a target this game has no reference for).
	constexpr bool LookLive(double a_now, double a_until) { return a_now <= a_until; }
	constexpr int  LookSlot(int a_what, int a_why, bool a_live, bool a_targetHere)
	{
		return !a_live || !a_targetHere || a_what != kLookActor ? -1 : a_why == kSlotDialogue ? kSlotDialogue : kSlotDefault;
	}
	// What is done to one slot (kSlotDialogue, kSlotDefault) of a puppet this pass: 1 set it to the server's target, -1 clear it, 0 leave it.
	//   a_want: LookSlot; a_has / a_same: the slot is set / to the server's target; a_ours: this client set the slot last.
	// The default slot is always the server's for a puppet (the engine's pick is not made); the dialogue slot is cleared only when this
	// client set it (on the talker's game the engine's own SetDialogueWithPlayer sets and clears it, to the same target).
	constexpr int LookSlotOp(int a_slot, int a_want, bool a_has, bool a_same, bool a_ours)
	{
		if (a_slot == a_want) {
			return a_has && a_same ? 0 : 1;
		}
		return a_has && (a_slot == kSlotDefault || a_ours) ? -1 : 0;
	}
	// The path look-ahead call for a puppet: the server's point when its word is one, else no point (a_live as LookSlot's).
	constexpr bool LookPoint(int a_what, bool a_live) { return a_live && a_what == kLookPoint; }
}
