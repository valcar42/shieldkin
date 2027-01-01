#include "NewRun.h"

#include "Coop.h"
#include "Corpses.h"
#include "Gates.h"
#include "Npcs.h"
#include "Quests.h"
#include "Spawns.h"

#include <array>

// (r1097) See NewRun.h. Two moments of one event:
//   the welcome that does not resume our session (net thread): nothing the new server says has been read yet, so all that waits is the last one's;
//   the ledger's new epoch (StatePipe.cpp ForgetOldEpoch, game thread): the `state` facts, dropped in order with the new run's first one.
namespace shieldkin::newrun
{
	namespace
	{
		constexpr std::array kRows{
			Row{ "appearance", &appearance::ForgetRun },
			Row{ "arbitration", &arbitration::ForgetRun },
			Row{ "avatars", &avatars::ForgetRun },
			Row{ "clock", &clock::ForgetRun },
			Row{ "coop", &coop::ForgetRun },
			Row{ "deathrelay", &deathrelay::ForgetRun },
			Row{ "dm", &dm::ForgetRun },
			Row{ "doors", &doors::ForgetRun },
			Row{ "errands", &errands::ForgetRun },
			Row{ "gifts", &gifts::ForgetRun },
			Row{ "grudges", &grudges::ForgetRun },
			Row{ "harm", &harm::ForgetRun },
			Row{ "loadouts", &loadouts::ForgetRun },
			Row{ "npcs", &npcs::ForgetRun },
			Row{ "questcarry", &questcarry::ForgetRun },
			Row{ "quests", &quests::ForgetRun },
			Row{ "sim", &sim::ForgetRun },
			Row{ "statepipe", &statepipe::ForgetRun },
			Row{ "story", &story::ForgetRun },
			Row{ "talk", &talk::ForgetRun },
			Row{ "travel", &travel::ForgetRun },
		};
	}

	bool On() { return gates::Get().newRunForgets; }

	void Dropped(const char* a_module, std::size_t a_n)
	{
		if (a_n) {
			logger::info("new run: {}: {} entries of the server before dropped before this one's are taken in", a_module, a_n);
		}
	}

	void OnWelcome(bool a_resumed)
	{
		if (a_resumed) {
			return;
		}
		// (the older rules, each with its own line and switch: r558, r1033)
		coop::OnNewSession();
		spawns::OnNewSession();
		corpses::OnNewSession();  // (r1098: the bodies made for the last server's dead, and where it said they lie)
		npcs::OnNewSession();
		quests::OnNewSession();
		const auto t = Walk(kRows, On(), a_resumed, [](const char* a_module, std::size_t a_n) {
			logger::info("new run: {}: {} entries of the server before dropped at the welcome", a_module, a_n);
		});
		logger::info("new run: this server did not resume our session: {}, {} modules asked, {} had something, {} entries dropped", On() ? "all it did not tell is forgotten" : "OFF (NewRunForgets=0)",
			On() ? kRows.size() : 0, t.modules, t.dropped);
	}
}
