#pragma once

// (r1097; [Experimental] NewRunForgets) The one list of what is forgotten when a server that is not the one before takes us in. NewRun.cpp has the
// rows; the rules are NewRunRules.h's. A new file-scope container in client/src must be sorted in tools/test/new_run_list.txt
// (tools/test/test_new_run_list.py): forgotten by one of these, or kept and why.

#include "NewRunRules.h"

namespace shieldkin::newrun
{
	bool On();                                              // the switch
	void OnWelcome(bool a_resumed);                         // (net thread) after the welcome is read, before anything else this server tells
	void Dropped(const char* a_module, std::size_t a_n);    // (game thread) the line for what a module dropped where it takes its Owed
}

// The rows (net thread; each takes its own module's lock and returns the entries dropped)
namespace shieldkin::appearance { std::size_t ForgetRun(); }
namespace shieldkin::arbitration { std::size_t ForgetRun(); }
namespace shieldkin::avatars { std::size_t ForgetRun(); }
namespace shieldkin::clock { std::size_t ForgetRun(); }
namespace shieldkin::coop { std::size_t ForgetRun(); }
namespace shieldkin::deathrelay { std::size_t ForgetRun(); }
namespace shieldkin::dm { std::size_t ForgetRun(); }
namespace shieldkin::doors { std::size_t ForgetRun(); }
namespace shieldkin::errands { std::size_t ForgetRun(); }
namespace shieldkin::gifts { std::size_t ForgetRun(); }
namespace shieldkin::grudges { std::size_t ForgetRun(); }
namespace shieldkin::harm { std::size_t ForgetRun(); }
namespace shieldkin::loadouts { std::size_t ForgetRun(); }
namespace shieldkin::npcs { std::size_t ForgetRun(); }
namespace shieldkin::questcarry { std::size_t ForgetRun(); }
namespace shieldkin::quests { std::size_t ForgetRun(); }
namespace shieldkin::sim { std::size_t ForgetRun(); }
namespace shieldkin::statepipe { std::size_t ForgetRun(); }
namespace shieldkin::story { std::size_t ForgetRun(); }
namespace shieldkin::talk { std::size_t ForgetRun(); }
namespace shieldkin::travel { std::size_t ForgetRun(); }
