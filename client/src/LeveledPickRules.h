#pragma once

// (mq-run round 130) A placed leveled actor is one thing on every screen: what this game does with the server's pick (server-rs
// leveledpick.rs, the state pipe's `lvl` fact: subject the placed reference, value the NPC_ the server rolled). Engine-free, so
// client/test/leveled_pick_rules_test.cpp runs it on any C++20 compiler. LeveledPick.cpp reads the engine and acts on the step.
//
// The engine rolls a leveled reference's list itself the first time it builds the actor (its base is then a generated FF NPC whose
// ExtraLeveledCreature names the original base and the template it picked). A game cannot be asked to roll otherwise before that (the
// roll is not decompiled), so the pick is made ours one of two ways:
//   - before its 3D: the reference is in memory with no 3D yet (the server rolls 3 cells out, so the fact is usually here first): its
//     base is set to the server's NPC_ and its leveled-creature extra dropped, so the engine builds the server's kind from the start;
//   - after: its 3D is up with another kind: disabled, then (3D down) rebased the same way, then enabled: one swap, seen as the actor
//     blinking once at load. Never while it is dead, in a fight, or held by a quest alias (logged and left: a later load fixes it).
// (mq-run round 275) Never to a pick that takes its traits from a template, or whose combat style reads null: the engine builds such an
// NPC_ only through its own leveled roll (the generated FF NPC that copies the template's data in), never as a reference's bare base.
// Batch-1203-0647 leg 08: Bandit 000E6025 rebased to 0003DE8B (traits from template 00039CFA), and 32 s later, at its next load, Bjorn's
// game crashed in the combat behaviour tree reading its combat controller's null combat style (SkyrimVR.exe+0842FF0,
// docs/re/crash-0842ff0.md). Left as this engine rolled it (a variant that differs from the server's pick, logged; no crash).
// (mq-run round 277, docs/re/LEVELED.md) The decompile refutes round 275's cause as stated: every NPC_'s combat style is non-null after
// its InitItem (a null one is set to the default), and the engine's Copy and template copy keep it so; a bare rebase to 0003DE8B gives
// csHumanTankLvl1. The safe-base gate stays as the fallback. The engine's own build is the better path anyway: with `engineBuild` (the
// [Experimental] LeveledPickEngineBuild gate, VR, the roll's call verified and hooked), a reference with no 3D is re-rolled by the engine's
// own leveled reset (SkyrimVR.exe+05DDD70: back to its original base, the old generated NPC released, then its leveled roll), and the
// roll's answer is the server's pick (the hook on +019BEFF), so the engine builds the generated NPC (a copy of the original plus the
// pick's template chain, per the original's template flags) exactly as its own roll of that pick would. A templated pick is then safe.
#include <cstdint>

namespace shieldkin::leveled
{
	// What this game has of the reference, read on the game thread.
	struct Seen
	{
		bool          inMemory = false;    // the reference is loaded here (its cell attached or it is persistent)
		bool          loaded3D = false;    // its 3D is up
		bool          disabled = false;
		bool          dead = false;
		bool          inCombat = false;
		bool          serverFight = false; // (r974) its fight is the server's (the server holds the body: npcs::IsServerDriven) and
		                                   // [Experimental] LeveledPickInFight is on: this engine's combat is a show of it
		bool          questAlias = false;  // a quest alias holds it (its scripts may read its base)
		std::uint32_t base = 0;            // its base now (a generated FF NPC once the engine rolled it)
		std::uint32_t original = 0;        // ExtraLeveledCreature's original base, 0 when it has none
		std::uint32_t shown = 0;           // ExtraLeveledCreature's template: the NPC_ this engine rolled, 0 when it has none
		bool          pickKnown = true;    // the server's NPC_ is a form here (another load order: not)
		bool          pickUnsafe = false;  // the pick is no bare base (traits from a template, or a null combat style): never rebased to
		bool          engineBuild = false; // the engine's own leveled build can make this reference the pick here (round 277: gate,
		                                   // VR, hook verified; the original base's template a leveled list, neither base unique)
		bool          cellAttached = false;  // (r1006) its parent cell is attached: the engine has asked, or is about to ask, for its 3D
		bool          holdsDown = false;     // (r1006) [Experimental] LeveledPickHoldsDown
		bool          buildDown = false;     // (r1006) [Experimental] LeveledPickBuildDown
	};

	enum class Step : std::uint8_t
	{
		kHold,     // not here yet: keep the pick, try when it loads
		kDone,     // it is the server's kind already (shown == pick, or its base is the pick)
		kRebase,   // no 3D: set its base to the pick and drop its leveled extra now (before the engine builds it)
		kDisable,  // its 3D shows another kind: take it down first (the rebase follows once the 3D is gone)
		kEnable,   // rebased while disabled by us: show it again
		kEngineBuild,  // no 3D: the engine's own leveled reset re-rolls it, its roll answered with the pick (round 277)
		kLeave,    // never touched: dead, fighting, a quest's, the pick unknown here or no bare base, or out of tries (logged once)
	};

	inline constexpr int kTries = 3;  // swaps per reference per session before it is left (a script re-rolling it, a reset loop)

	// `a_ourDisable`: we disabled it for the swap (so its disabled state is ours to undo); `a_tries` swaps started this session.
	// `a_bare` (r473, [Experimental] LeveledPickBare, default 1 = as before): 0 never swaps a reference's base outside the engine's own
	// leveled build: with no engine build here the reference keeps this engine's roll (kLeave; ours shown again). The crash experiment's
	// switch for the bare rebase alone (docs/re/crash-leveled-rebase.md).
	inline Step Decide(std::uint32_t a_pick, const Seen& a_s, bool a_ourDisable, int a_tries, bool a_bare = true)
	{
		if (a_pick == 0) {
			return Step::kLeave;
		}
		if (!a_s.inMemory) {
			return Step::kHold;
		}
		if (!a_s.pickKnown) {
			return Step::kLeave;
		}
		const bool is = a_s.shown == a_pick || a_s.base == a_pick;
		if (is) {
			return a_ourDisable ? Step::kEnable : Step::kDone;
		}
		// (r974, RECOUNT N11) A server's fight is no reason to keep this engine's kind: the server fights ITS pick, and each game showed its
		// own (Freya's Skeever, the others' Wolf). Only by the engine's own leveled build, never the bare rebase (docs/re/
		// crash-leveled-rebase.md: four crashes, the combat AI job among them). Its combat here comes back with its 3D: StatePipe.cpp's
		// fight pass puts every loaded copy that is not fighting the server's target on it again, once a second.
		const bool fightKeeps = a_s.inCombat && !(a_s.serverFight && a_s.engineBuild);
		if (a_s.dead || fightKeeps || a_s.questAlias || (a_s.pickUnsafe && !a_s.engineBuild)) {
			return a_ourDisable ? Step::kEnable : Step::kLeave;  // (never left hidden by us)
		}
		if (a_tries >= kTries || (!a_bare && !a_s.engineBuild)) {
			return a_ourDisable ? Step::kEnable : Step::kLeave;
		}
		if (a_s.loaded3D) {
			// (r1006, holdsDown) ours, yet enabled with its old kind's 3D up: something else enabled it mid-swap (UnshownReport 0.4 s after our
			// disable, both r974 probes on build 460b: Freya's Skeever was then held here until it died). Taken down again; the tries bound it.
			if (a_ourDisable && a_s.holdsDown && !a_s.disabled) {
				return Step::kDisable;
			}
			return a_ourDisable ? Step::kHold : Step::kDisable;  // (ours: its 3D is on its way down)
		}
		// (r1006, buildDown) The engine's reset drops the 3D (Set3D(null)) and asks for none. In an attached cell with the first 3D still on its
		// way nothing asked again: the host's Wolf had no 3D for its whole fight, both r974 probes. So an enabled one there goes through our own
		// down and show-again, whose Enable asks for the new kind's 3D. A disabled one (ours, or the story's) is asked for by its Enable.
		if (a_s.engineBuild && a_s.buildDown && a_s.cellAttached && !a_s.disabled) {
			return Step::kDisable;
		}
		if (a_s.engineBuild) {
			return Step::kEngineBuild;  // (no 3D: the engine builds the pick as its own roll would; a templated pick included)
		}
		return Step::kRebase;  // (no 3D; a story's disabled actor is rebased in place, its enable stays the story's)
	}

	// (r473, [Experimental] LeveledPickSettle, default 0 until the gym proves it; docs/re/crash-leveled-rebase.md) Four crashes in two days
	// on engine worker threads (the room/portal cull job, the IO thread building a character, the combat AI job, the audio thread) each
	// touched an actor this game had swapped bare (kRebase): two of them 0.1-0.6 s after a seven-actor takedown, rebase and show-again
	// burst run 84 ms after the Loading Menu closed (Bleak Falls Temple 000371DE, leg 03, builds 392 and 393). With the gate on, a step
	// that changes the engine's actor (disable, rebase, engine build, enable) waits until the load has settled, one swap step per pass:
	//   - no Loading Menu, closed for kSettleSeconds AND kSettleFrames frames, and the reference's cell attached;
	//   - a rebase or engine build after our own disable only once the reference has been down kDownSeconds (its 3D's unload and any
	//     queued character load done off the game thread);
	//   - at most kSwapsPerPass such steps per pass (10 Hz), so a cell's burst is spread over frames.
	// kHold, kDone and kLeave never touch the engine and are never held.
	inline constexpr double kSettleSeconds = 1.5;
	inline constexpr int    kSettleFrames = 45;
	inline constexpr double kDownSeconds = 0.75;
	inline constexpr int    kSwapsPerPass = 1;
	// (r1006, [Experimental] LeveledPickAway) A reference in memory whose cell is not attached has no 3D and no engine job on it: the best moment
	// to make it the pick, and the settle rule above refused exactly that (Freya's 000EC18A, both r900 probes: held "cell attached false" from
	// 21 s after her load until she walked in; its Skeever 3D and the fight then came within a second: left). It may be swapped there once the
	// cell has stayed unattached, and the player in one cell, for kAwaySeconds (no grid move under way), with its own allowance per pass.
	inline constexpr double kAwaySeconds = 1.0;
	inline constexpr int    kAwayPerPass = 1;

	// (r1126, [Experimental] LeveledPickGridCalm) "Its cell is attached" first reads true in the middle of the grid move that attaches it, so a creature
	// waiting for that was taken down inside the move: rabbit 00105A3F on the opening's cart road, 29 Dec 07:23:50.863, the detach events 6 ms and
	// the attach events 60 ms later; the host crashed on a job thread (SkyrimVR.exe+0714EB2) on a freed "Rabbit" with form id 0, disabled and
	// deleted. A takedown waits until the cell has been attached, and the player in one cell, this long. Only the takedown: a swap before the 3D
	// must not be late (the 3D would come up as the wrong kind), and one we have down is shown again as soon as before.
	inline constexpr double kGridSeconds = 1.0;

	// (r1126, [Experimental] LeveledPickSeesLoad) When the Loading Menu last closed, as the per-frame pass knows it. The pass does not run while a
	// load door's screen is up, so it never finds that menu open: Freya went into Bleak Falls Temple on 29 Dec, the menu closed at 10:09:38.939,
	// and our pass 75 ms later, its frame count unbroken, still counted 516.61 s from the load before it. The settle above let two draugr be
	// taken down at +75 and +185 ms; the game died at +0C9EBF9 within the second (docs/re/crash-leveled-rebase.md row 5). The menu's own close
	// events are counted too.
	struct LoadWatch
	{
		bool          loading = true;
		double        closedAt = 0.0;
		int           frames = 0;      // since it closed
		std::uint32_t closesSeen = 0;

		// One frame. a_open: the menu is open now; a_closes: its close events so far; a_counted: the switch. True: this frame first SAW an open
		// menu closed (LeveledPickRecheck's moment, as before: a counted close alone only starts the settle again).
		bool Frame(bool a_open, std::uint32_t a_closes, bool a_counted, double a_now)
		{
			const bool unseen = a_closes != closesSeen;
			closesSeen = a_closes;
			if (a_open) {
				loading = true, frames = 0;
				return false;
			}
			const bool saw = loading;
			if (saw || (a_counted && unseen)) {
				loading = false, closedAt = a_now, frames = 0;
			}
			++frames;
			return saw;
		}
	};

	struct Calm
	{
		bool   loading = true;        // the Loading Menu is open now
		double sinceLoad = 0.0;       // seconds since it last closed
		int    framesSinceLoad = 0;   // frames since it last closed
		bool   cellAttached = false;  // the reference's parent cell is attached
		double sinceOurDisable = 1e9; // seconds since we took it down (large: not ours)
		int    swapsThisPass = 0;     // engine-changing steps already run this pass
		bool   awayOn = false;        // (r1006) [Experimental] LeveledPickAway
		double awayFor = 0.0;         // seconds the cell has been in memory and not attached, the player in one cell
		int    awayThisPass = 0;      // steps run by the away rule this pass
		bool   gridOn = false;        // (r1126) [Experimental] LeveledPickGridCalm
		double gridStillFor = 0.0;    // (r1126) seconds its cell has been attached and the player in one cell
	};

	inline bool ChangesEngine(Step a_step)
	{
		return a_step == Step::kDisable || a_step == Step::kRebase || a_step == Step::kEngineBuild || a_step == Step::kEnable;
	}

	// Is `a_step` one the away rule judges: nothing but a swap with no 3D (a rebase or a build), or our own show-again, in an unattached cell.
	inline bool AwayStep(Step a_step, const Calm& a_c)
	{
		return a_c.awayOn && !a_c.cellAttached && (a_step == Step::kRebase || a_step == Step::kEngineBuild || a_step == Step::kEnable);
	}

	// May `a_step` run now? Always for a step that changes nothing.
	inline bool SettledFor(Step a_step, const Calm& a_c)
	{
		if (!ChangesEngine(a_step)) {
			return true;
		}
		const bool away = AwayStep(a_step, a_c);
		if (a_c.loading || a_c.sinceLoad < kSettleSeconds || a_c.framesSinceLoad < kSettleFrames || (!a_c.cellAttached && !away)) {
			return false;
		}
		if (a_step == Step::kDisable && a_c.gridOn && a_c.gridStillFor < kGridSeconds) {
			return false;  // (r1126)
		}
		if ((a_step == Step::kRebase || a_step == Step::kEngineBuild) && a_c.sinceOurDisable < kDownSeconds) {
			return false;
		}
		if (away) {
			return a_c.awayFor >= kAwaySeconds && a_c.awayThisPass < kAwayPerPass;
		}
		return a_c.swapsThisPass < kSwapsPerPass;
	}
}
