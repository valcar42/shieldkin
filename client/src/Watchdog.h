#pragma once
// Hang watchdog: a background thread watches the game thread's per-frame beat. With no beat for
// [Watchdog] Seconds (10) it suspends the game thread, walks its stack (the modules' own unwind
// tables, RtlVirtualUnwind; no dbghelp, no outside tools: works under Wine), and writes each frame as
// module+offset (SkyrimVR.exe+XXXX, ShieldKin.dll+XXXX), the probable return addresses on the raw stack,
// every other thread's stack (first report), the step of our frame callback it was in, and our own state
// (the quests command in flight and since when, what is queued, the last story commands, the bodies,
// the NPC replicas). Again every 30 s while it stays hung. To ShieldKin-hang.txt in the SKSE log folder
// (this game's own prefix) and the log.

#include <string>
#include <string_view>

namespace shieldkin::watchdog
{
	void Start();
	// Game thread, once a frame (PlayerCharacter::Update).
	void Beat();
	// Game thread: the step of our frame callback running now (a string literal).
	void Where(const char* a_step);
	// Loading screen or main menu up (or any menu that pauses the game): no beat there; a 120 s allowance.
	void SetMenuPause(bool a_paused);
	// Our state for the report, by key (replaces the last text under that key). Any thread.
	void Note(std::string_view a_key, std::string a_text);
	// A story command run here (the last 50 are kept). Any thread.
	void Story(std::string a_line);
}
