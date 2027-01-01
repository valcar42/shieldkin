#pragma once

// Menus in a multiplayer game (docs/design/unpaused-menus.md; the rules and the table: MenuPauseRules.h).
//
// 1. [Experimental] UnpausedMenus: the menus the table lists as unpaused have their kPausesGame flag cleared when the UI creates them (the
//    "Skyrim Souls RE" approach), so the world, the other players and our frame hook go on under them. The party vote's message box keeps
//    pausing (vote::WantsPause). An unpaused container menu closes when its container goes away (a stagger, a story move, a load).
// 2. Always, the gate on or off: every listed menu's AdvanceMovie (the main thread draws the open menus every frame, paused or not) runs the
//    menu pass (mainthread::MenuPass), so our job and console queues and the leases we hold no longer wait 10 s under a menu that pauses.
namespace shieldkin::menus
{
	void Install();  // kDataLoaded, after the UI registered its menus: wraps each listed menu's create
	void Update();   // per frame (game thread): Refresh, and an unpaused container menu whose container went away is closed
	// The live instances of the listed menus that are not up get the pause flags the rule wants now (VR keeps several menus alive the
	// whole session, so the decision at create is not enough: the vote's message box). Main thread: the frame, and the menu pass.
	void Refresh();
}
