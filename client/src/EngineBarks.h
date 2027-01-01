#pragma once

// (r898, [Experimental] BlockEngineBarks, default 1; server-rs/src/hello.rs SK_SERVER_BARKS) What an NPC says on its own is the server's: in a
// session this game's engine never makes any actor but our player say a Hello (Actor's greeting, +0x5E2270, SE 36376, from the high-process
// greet update SE 38601) or a line it picks by (category, subtype) (AIProcess's say-a-subtype, +0x6580B0, SE 38350: idle chatter (7, 94) and
// the combat barks). The server decides each NPC's Hello (the greeting clock, the Story Manager's pick, its conditions) and every game says
// the same line as a one-line conversation (Talk.cpp SayHere, Papyrus Say: not these paths). Outside a session the engine runs as always;
// 0 is the off-switch.
// (r899) Only the lines the server says are blocked: the server sends its list at join (`shieldkin.barks allow <cat>:<sub> ..`,
// server-rs/src/barks.rs: Hello, idle chatter, Attack / PowerAttack / Bash / Hit / Death); the rest stay this engine's, so nothing goes
// silent. The combat lines are SayCombatDialogue's (+0x7940F0, SE 43467), which says its info itself (not through +0x6580B0): hooked
// too. The server's lines come as ShieldKin.Show kind 6 (Quests.cpp ShowAi -> Talk.cpp SayLine). No list from the server: every line
// is blocked (r898's rule).
#include "sk/net/Protocol.h"

namespace shieldkin::enginebarks
{
	void Install();                                     // after data load (VR only: the entries are SkyrimVR 1.4.15's)
	void OnModEvent(const sk::net::ModEvent& a_event);  // net thread
}
