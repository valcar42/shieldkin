#pragma once

// Engine work from other threads, run on the game's main thread (MainQueue.h says why: SKSE VR runs every AddTask on a
// BSJobs worker). The frame hook (PlayerCharacter::Update) runs what is posted at the end of each frame, just before the
// console's queue; while no frame runs because a menu pauses the game, the menu pass (MenuPass below) runs it on the main
// thread from the menu's own per-frame advance; with no menu to advance (the main menu, a menu not listed) a UI task runs it
// under the stall rules in MainQueue.h. Implemented in Plugin.cpp beside the console's queue: one pump, two queues.
//
// Never call SKSE::GetTaskInterface()->AddTask for engine work: post here. AddUITask stays for Scaleform (menu) work.

#include "MainQueue.h"

#include <functional>

namespace shieldkin::mainthread
{
	using Kind = mainqueue::Kind;

	// Run a_fn on the main thread, in order. a_site names the caller (a string literal: logs and the cost counters).
	void Post(const char* a_site, Kind a_kind, std::function<void()> a_fn);

	// The same, replacing a job from the same site that is still waiting (samples: only the newest matters).
	void PostLatest(const char* a_site, Kind a_kind, std::function<void()> a_fn);

	// This is the game's main thread (the frame hook's).
	bool OnMain();

	// Logs, once per site, the thread this runs on and whether it is the main thread.
	void Probe(const char* a_site);

	// The menu pass (Menus.cpp calls it from every listed menu's AdvanceMovie): while a menu pauses the game no frame hook runs, but the main
	// thread still draws the open menus. Here, on the main thread only, at most once per frame and only when the frame hook has stopped
	// (MenuPauseRules.h MenuPassDue), the jobs and the console's commands run (a load command waits for a frame) and our held leases are
	// refreshed. Never while the game loads or in the main menu. A no-op anywhere else.
	void MenuPass();
}
