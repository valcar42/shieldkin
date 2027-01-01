#include "Loot.h"

#include "Coop.h"
#include "Gates.h"

#include "sk/net/Coop.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdlib>
#include <format>
#include <fstream>
#include <mutex>
#include <set>
#include <string>

namespace shieldkin::loot
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		constexpr RE::FormID  kGold = 0x0000000F;
		constexpr const char* kList = "Data/SKSE/Plugins/ShieldKin-uniqueish.txt";
		constexpr const char* kDaedric = "VendorItemDaedricArtifact";
		constexpr auto        kPoll = std::chrono::milliseconds(100);
		constexpr auto        kTakeSettle = std::chrono::milliseconds(800);  // after a menu closes: the last transfer
		constexpr auto        kPickupFor = std::chrono::milliseconds(1500);  // after a loose pickup: its gold arrives
		constexpr auto        kExpectFor = std::chrono::seconds(10);         // a quest gold reward on its way (Papyrus)

		// recursive: this module holds it around engine calls that send events synchronously (ActivateRef, KillImmediate, Disable, PlaceObjectAtMe,
		// RemoveItem ...), and engine sinks read through it on the same thread (npcs::IsReplica from the death, activate and furniture sinks:
		// a std::mutex threw 'resource deadlock would occur' and killed the game, gym 2026-11-01). Re-entrant calls only read.
		// tools/test/test_sink_reentrancy.py checks it.
		std::recursive_mutex        g_lock;
		bool              g_haveLast = false;
		int               g_last = 0;          // the player's gold at the last look
		bool              g_taking = false;    // a container or corpse take is open
		Clock::time_point g_takeUntil{};       // loot window end (after a close or a pickup)
		Clock::time_point g_next{};
		int               g_debt = 0;          // quest gold in the pack still to remove
		int               g_pendDock = 0;      // ... and what will be owed of quest gold not yet arrived
		int               g_expect = 0;        // quest gold not yet arrived (not income)
		Clock::time_point g_expectUntil{};
		bool              g_barterNoted = false;
		int               g_docked = 0, g_kept = 0, g_events = 0;

		bool Active()
		{
			return gates::Get().personalLoot && coop::GoldScale() < 1.0f;
		}

		sk::net::coop::GoldShare g_share;  // the carried fraction (net/include/sk/net/Coop.h, tested headless)

		int Kept(int a_gain, double a_factor) { return g_share.Kept(a_gain, a_factor); }

		int Remove(RE::PlayerCharacter* a_player, int a_n)
		{
			auto* gold = RE::TESForm::LookupByID<RE::TESBoundObject>(kGold);
			if (!gold || !a_player || a_n <= 0) {
				return 0;
			}
			const int n = (std::min)(a_n, a_player->GetGoldAmount());
			if (n > 0) {
				a_player->RemoveItem(gold, n, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
			}
			return n;
		}

		bool Barter()
		{
			auto* ui = RE::UI::GetSingleton();
			return ui && ui->IsMenuOpen(RE::BarterMenu::MENU_NAME);
		}

		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		// --- Unique-ish -------------------------------------------------------------------------------------------------

		std::set<RE::FormID> g_list;
		bool                 g_listLoaded = false;

		void LoadList()
		{
			g_listLoaded = true;
			std::ifstream f(kList);
			if (!f) {
				logger::info("loot: no Unique-ish list ({}): the Daedric artifact keyword only (tools/re/uniqueish.py makes it)", kList);
				return;
			}
			auto* data = RE::TESDataHandler::GetSingleton();
			std::string line;
			int         n = 0, missing = 0;
			while (std::getline(f, line)) {
				if (line.empty() || line[0] == '#') {
					continue;
				}
				const auto bar = line.find('|'), sp = line.find(' ', bar == std::string::npos ? 0 : bar);
				if (bar == std::string::npos || sp == std::string::npos || !data) {
					continue;
				}
				const auto plugin = line.substr(0, bar);
				const auto local = static_cast<RE::FormID>(std::strtoul(line.substr(bar + 1, sp - bar - 1).c_str(), nullptr, 16));
				if (const auto id = data->LookupFormID(local, plugin)) {
					g_list.insert(id);
					++n;
				} else {
					++missing;  // (a plugin that is not loaded)
				}
			}
			logger::info("loot: Unique-ish list: {} items ({} from plugins that are not loaded)", n, missing);
		}

		bool HasDaedricKeyword(RE::TESForm* a_form)
		{
			RE::BGSKeywordForm* kw = nullptr;
			switch (a_form->GetFormType()) {
			case RE::FormType::Weapon:
				kw = a_form->As<RE::TESObjectWEAP>();
				break;
			case RE::FormType::Armor:
				kw = a_form->As<RE::TESObjectARMO>();
				break;
			case RE::FormType::Misc:
				kw = a_form->As<RE::TESObjectMISC>();
				break;
			default:
				break;
			}
			return kw && kw->HasKeywordString(kDaedric);
		}
	}

	bool IsUniqueish(std::uint32_t a_form)
	{
		auto* form = RE::TESForm::LookupByID(a_form);
		if (!form) {
			return false;
		}
		const auto t = form->GetFormType();
		if (t != RE::FormType::Weapon && t != RE::FormType::Armor && t != RE::FormType::Misc) {
			return false;
		}
		std::scoped_lock l(g_lock);
		if (!g_listLoaded) {
			LoadList();
		}
		return g_list.contains(a_form) || HasDaedricKeyword(form);
	}

	void NoteTaken(std::uint32_t a_form)
	{
		if (!gates::Get().personalLoot || coop::PartySize() <= 1 || !IsUniqueish(a_form)) {
			return;
		}
		auto* form = RE::TESForm::LookupByID(a_form);
		const char* name = form ? form->GetName() : "";
		logger::info("loot: uniqueish {:08X} {}", a_form, name && *name ? name : "?");
		Hud("Unique-ish: everyone in your party has their own");
	}

	void OpenTake()
	{
		std::scoped_lock l(g_lock);
		g_taking = true;
	}

	void CloseTake()
	{
		std::scoped_lock l(g_lock);
		g_taking = false;
		g_takeUntil = Clock::now() + kTakeSettle;
	}

	void NotePickup()
	{
		std::scoped_lock l(g_lock);
		g_takeUntil = (std::max)(g_takeUntil, Clock::now() + kPickupFor);
	}

	void NoteOther(int a_gold)
	{
		std::scoped_lock l(g_lock);
		if (g_haveLast) {
			g_last += a_gold;
		}
	}

	void Quest(int a_gain, bool a_arrived)
	{
		if (a_gain <= 0 || !Active()) {
			return;
		}
		const float factor = coop::GoldScale();
		std::scoped_lock l(g_lock);
		const int kept = Kept(a_gain, factor);
		++g_events;
		g_kept += kept;
		g_docked += a_gain - kept;
		logger::info("loot: gold quest +{} kept {} (x{:.2f}, party {})", a_gain, kept, factor, coop::PartySize());
		if (a_arrived) {
			g_debt += a_gain - kept;
			if (g_haveLast) {
				g_last += a_gain;  // (already in the pack: not income of another kind when the watch looks)
			}
		} else {
			g_pendDock += a_gain - kept;
			g_expect += a_gain;
			g_expectUntil = Clock::now() + kExpectFor;
		}
	}

	void Update()
	{
		if (!gates::Get().personalLoot) {
			return;
		}
		const auto now = Clock::now();
		if (now < g_next) {
			return;
		}
		g_next = now + kPoll;
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!player || !player->Is3DLoaded()) {
			return;
		}
		const bool barter = Barter();
		if (!barter) {
			g_barterNoted = false;
		}
		const float factor = coop::GoldScale();
		std::scoped_lock l(g_lock);
		int gold = player->GetGoldAmount();
		if (!g_haveLast) {
			g_haveLast = true, g_last = gold;
			return;
		}
		if (now > g_expectUntil) {
			g_expect = 0, g_pendDock = 0;  // (a reward that never arrived is not docked)
		}
		if (factor >= 1.0f) {
			g_debt = 0, g_expect = 0, g_pendDock = 0, g_last = gold;  // (alone, or no share asked: nothing is docked)
			return;
		}
		if (gold > g_last) {
			int gain = gold - g_last;
			const int quest = (std::min)(gain, g_expect);  // (the reward that was announced is not income of another kind)
			if (quest > 0) {
				const int share = quest >= g_expect ? g_pendDock : static_cast<int>(static_cast<long long>(g_pendDock) * quest / g_expect);
				g_pendDock -= share, g_debt += share, g_expect -= quest;
				gain -= quest;
			}
			const bool taking = g_taking || now < g_takeUntil;
			if (gain > 0 && (taking || barter)) {
				const char* why = taking ? "loot" : "sale";
				const int   kept = Kept(gain, factor);
				const int   took = Remove(player, gain - kept);
				++g_events;
				g_kept += kept;
				g_docked += took;
				logger::info("loot: gold {} +{} kept {} (x{:.2f}, party {})", why, gain, kept, factor, coop::PartySize());
				gold -= took;
				if (!taking && !g_barterNoted) {
					g_barterNoted = true;
					Hud(std::format("Party share: you keep {:.0f}% of sales", factor * 100.0f));
				}
			}
		}
		// quest gold in the pack that is still to be taken
		if (g_debt > 0 && gold > 0) {
			const int took = Remove(player, g_debt);
			g_debt -= took;
			gold -= took;
		}
		g_last = gold;
	}

	std::string Summary()
	{
		std::scoped_lock l(g_lock);
		return std::format("loot: gold share x{:.2f} (party {}), {} gains, kept {}, docked {}, owed {}+{}, expected {}; Unique-ish list {} items", coop::GoldScale(), coop::PartySize(), g_events, g_kept, g_docked,
			g_debt, g_pendDock, g_expect, g_list.size());
	}
}
