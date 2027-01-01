#pragma once

#include "sk/net/Protocol.h"

namespace shieldkin::corpses
{
	// (r1098, [Experimental] CorpsePlace; CorpseRules.h) Where the server says each dead placed character lies, and its body there.
	// (r1100, [Experimental] LivingPlace) And a body for a living one that this game does not have in memory, where the server's stream has it.
	void OnModEvent(const sk::net::ModEvent& a_event);  // any thread
	void OnNewSession();                                // net thread: another run of the server tells its own
	void OnPreLoad();                                   // game thread: the save's references are other ones; each is judged anew
	// (r1126) Whether LivingPlace would show this living one here again (the server told us who it is, and it has moves left). Any thread.
	bool ComesBack(std::uint32_t a_serverForm);
	void Update();                                      // game thread, before spawns::Update
}
