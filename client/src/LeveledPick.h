#pragma once

#include <cstdint>

namespace shieldkin::leveledpick
{
	// (mq-run round 130; [Experimental] LeveledPick, default 1) A placed leveled actor shows the server's pick on this screen: the state
	// pipe's `lvl` fact (server-rs leveledpick.rs) names, for a placed reference, the NPC_ the server rolled from its leveled list once for
	// the campaign. This game makes its reference that NPC_ (LeveledPickRules.h: rebased before its 3D where it can, else disabled,
	// rebased and enabled once). Never reported by this game: the pick is the server's only.
	void Install();  // (round 277) the engine's own leveled build: its roll answered with the server's pick ([Experimental] LeveledPickEngineBuild, VR)
	void Want(std::uint32_t a_serverRef, std::uint32_t a_serverPick);  // the fact (StatePipe's Want_); any thread
	void OnLoadingMenu(bool a_opening);                                 // (r1126) the menu's own event; any thread
	void Run(double a_now);                                             // per frame, game thread (StatePipe's update)
	// (r1006, [Experimental] LeveledPickHoldsDown) this game has the reference (local id) disabled now, mid-swap: not the world's state, nobody
	// else's to undo or report. Any thread; false with the gate off.
	bool OursDown(std::uint32_t a_localRef);
	void Forget();                                                      // a new run of the server's ledger: picks told again
}
