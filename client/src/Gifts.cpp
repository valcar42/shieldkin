#include "Gifts.h"

#include "Coop.h"
#include "Gates.h"
#include "Avatars.h"
#include "Npcs.h"
#include "Spawns.h"
#include "Net.h"
#include "NewRun.h"
#include "Quests.h"
#include "Unresolved.h"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <deque>
#include <format>
#include <map>
#include <mutex>
#include <vector>

namespace shieldkin::gifts
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		constexpr std::string_view kNs = "shieldkin.gift";
		constexpr auto kResend = std::chrono::seconds(5);
		constexpr auto kGiveUp = std::chrono::minutes(2);
		constexpr auto kLook = std::chrono::seconds(10);

		struct Given  // a container change seen in the sink (local form ids), sent from the main thread
		{
			RE::FormID npc{}, base{};
			int        n{};
		};
		struct Sent  // our gift until the server's fact covers it
		{
			std::uint32_t npc{}, base{};  // server ids
			int           after{};
			std::string   payload;
			Clock::time_point first, last;
		};

		std::mutex                    g_lock;
		std::vector<Given>            g_given;  // from the sink
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken
		std::vector<Sent>             g_sent;
		std::map<std::pair<std::uint32_t, std::uint32_t>, int> g_facts;  // (npc, base) server ids -> held at least
		std::uint64_t                 g_seq = 0;
		Clock::time_point             g_nextLook;
		bool                          g_installed = false;

		bool On() { return gates::Get().serverGifts && net::Enabled() && net::MyId() != 0; }

		int Count(RE::TESObjectREFR* a_ref, RE::TESBoundObject* a_base)
		{
			if (!a_ref || !a_base) {
				return 0;
			}
			int n = 0;
			for (auto& [obj, entry] : a_ref->GetInventory()) {
				if (obj == a_base) {
					n += entry.first;
				}
			}
			return n;
		}

		void Say(std::string_view a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		// The fact here: what the NPC lacks of it is added (never removed). True when applied or nothing was missing.
		bool Apply(std::uint32_t a_npc, std::uint32_t a_base, int a_v)
		{
			auto* ref = spawns::RefOf(a_npc);  // (r1015: by the spawns for a NetId)
			auto* base = RE::TESForm::LookupByID<RE::TESBoundObject>(quests::ToLocal(a_base));
			if (!ref || !base) {
				if (!ref) {
					unresolved::Ref("gift held", a_npc, unresolved::kPlaced, "held, given once it is here");
				}
				if (!base) {
					unresolved::Record("gift held", a_base);
				}
				return false;
			}
			const int have = Count(ref, base);
			if (have < a_v) {
				ref->AddObjectToContainer(base, nullptr, a_v - have, nullptr);
				logger::info("gifts: {:08X} holds {} of {:08X} (the server's fact): {} added here", a_npc, a_v, a_base, a_v - have);
			}
			return true;
		}

		struct Sink final : RE::BSTEventSink<RE::TESContainerChangedEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESContainerChangedEvent* a_e, RE::BSTEventSource<RE::TESContainerChangedEvent>*) override
			{
				if (!a_e || a_e->oldContainer != 0x14 || a_e->newContainer == 0 || a_e->newContainer == 0x14 || a_e->itemCount <= 0 ||
					((a_e->newContainer >> 24) == 0xFF && !gates::Get().giftServerMade) || !gates::Get().serverGifts) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* ui = RE::UI::GetSingleton();
				if (!ui || !ui->IsMenuOpen(RE::GiftMenu::MENU_NAME)) {
					return RE::BSEventNotifyControl::kContinue;  // (a container, a trade, a drop: not a gift)
				}
				std::scoped_lock l(g_lock);
				g_given.push_back(Given{ a_e->newContainer, a_e->baseObj, a_e->itemCount });
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		Sink g_sink;
	}

	void Install()
	{
		if (g_installed) {
			return;
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESContainerChangedEvent>(&g_sink);
			g_installed = true;
			logger::info("gifts: installed ({})", gates::Get().serverGifts ? "on" : "off ([Experimental] ServerGifts=0)");
		}
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		g_newRun.Set();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_e)
	{
		if (a_e.ns != kNs || a_e.name != "held") {
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_inbox.size() < 4096) {
			g_inbox.push_back(a_e);
		}
	}

	void Update()
	{
		if (!g_installed) {
			return;
		}
		std::vector<Given>            given;
		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			given.swap(g_given);
			in.swap(g_inbox);
			if (g_newRun.Take()) {
				newrun::Dropped("gifts", g_facts.size());
				g_facts.clear();
			}
		}
		const auto now = Clock::now();
		// the server's facts: kept, applied when the NPC is here
		for (const auto& e : in) {
			unsigned npc = 0, base = 0;
			int      v = 0;
			if (std::sscanf(e.payload.c_str(), "%x %x %d", &npc, &base, &v) != 3 || v <= 0) {
				unresolved::Payload("gift held", e.payload);
				continue;
			}
			auto& f = g_facts[{ npc, base }];
			f = (std::max)(f, v);
			Apply(npc, base, f);
			std::erase_if(g_sent, [&](const Sent& s) { return s.npc == npc && s.base == base && s.after <= f; });
		}
		// our gifts: told to the server
		if (On()) {
			for (const auto& g : given) {
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(g.npc);
				auto* base = RE::TESForm::LookupByID<RE::TESBoundObject>(g.base);
				auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
				const auto npc = npcs::ActId(actor, gates::Get().giftServerMade);  // (r1015: one the server made by its NetId)
				if (!actor || !base || avatars::IsBody(actor) || !npc) {
					continue;
				}
				const int after = Count(ref, base);
				const auto sb = quests::ToServer(g.base);
				Sent s{ npc, sb, after, std::format("{:08X} {:08X} {} {} {}:{}", npc, sb, g.n, (std::max)(0, after - g.n), coop::Pid(), ++g_seq), now, now };
				Say("gave", s.payload);
				logger::info("gifts: our player gave {} of {:08X} to {:08X} (it holds {} here): told the server", g.n, sb, npc, after);
				g_sent.push_back(std::move(s));
			}
			for (auto& s : g_sent) {
				if (now - s.last >= kResend) {
					s.last = now;
					Say("gave", s.payload);  // (the same gid: the server takes it once)
				}
			}
		}
		std::erase_if(g_sent, [&](const Sent& s) {
			if (now - s.first < kGiveUp) {
				return false;
			}
			logger::info("gifts: {} never answered by the server in 2 min: given up", s.payload);
			return true;
		});
		// the facts again now and then: an NPC that loaded since, a save from before the gift
		if (now >= g_nextLook) {
			g_nextLook = now + kLook;
			for (auto& [k, v] : g_facts) {
				Apply(k.first, k.second, v);
			}
		}
	}
}
