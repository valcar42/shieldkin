#include "QuestCarry.h"

#include "Coop.h"
#include "Gates.h"
#include "Gym.h"
#include "Net.h"
#include "NewRun.h"
#include "Quests.h"
#include "Unresolved.h"

#include "sk/net/Coop.h"
#include "sk/net/QuestCarry.h"

#include <chrono>
#include <deque>
#include <map>
#include <format>
#include <mutex>
#include <set>
#include <string>
#include <vector>

namespace shieldkin::questcarry
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		namespace Q = sk::net::qitem;
		constexpr auto kBeat = std::chrono::seconds(10);
		constexpr auto kLook = std::chrono::milliseconds(1000);

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		Q::Carry                      g_carry;  // the campaign tags (the co-save) and the campaign we are in
		bool                          g_load = true;  // the next report is after a load
		std::uint16_t                 g_reportedAs = 0;  // the session id our last report went out on (a reconnect reports again)
		std::string                   g_last;  // the last report's payload
		std::map<std::uint32_t, Clock::time_point> g_placed;  // forms handed to us lately (placed, picked up ~0.6 s later): not placed twice
		Clock::time_point             g_lastSent, g_nextLook;

		// (mq-run round 365) A quest item our player put into a placed reference (planted in a pocket, handed over through a container
		// menu): told to the server as `gave "<pid> <item base> <holder ref>"` (server form ids); its story decides it, once. The gift
		// menu's own gives are Gifts.cpp's. The item counts as a quest item when our last look (at most kLook old) held it as one.
		struct Gave
		{
			std::uint32_t holder, base;
		};
		std::deque<Gave>        g_gave;        // (under g_lock) from the engine's event
		std::set<std::uint32_t> g_heldBases;   // (main thread) the server forms our last look held as quest items
		bool                    g_sinkOn = false;

		struct GaveSink final : RE::BSTEventSink<RE::TESContainerChangedEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESContainerChangedEvent* a_e, RE::BSTEventSource<RE::TESContainerChangedEvent>*) override
			{
				if (!a_e || a_e->oldContainer != 0x14 || a_e->newContainer == 0 || a_e->newContainer == 0x14 || a_e->itemCount <= 0 ||
					(a_e->newContainer >> 24) == 0xFF) {
					return RE::BSEventNotifyControl::kContinue;
				}
				std::scoped_lock l(g_lock);
				if (g_gave.size() < 64) {
					g_gave.push_back(Gave{ a_e->newContainer, a_e->baseObj });
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		GaveSink g_gaveSink;

		bool On() { return gates::Get().questCarry && net::Enabled() && net::MyId() != 0; }

		// Every quest object our player holds now: the engine's quest-object flag on the entry (an alias of a running quest holds it), or a
		// gym scene's stand-in base. Server form ids; the aliases as a party give carries them.
		std::vector<Q::Held> Held()
		{
			std::vector<Q::Held> out;
			auto*                p = RE::PlayerCharacter::GetSingleton();
			if (!p) {
				return out;
			}
			for (auto& [obj, data] : p->GetInventory()) {
				const auto& [count, entry] = data;
				if (!obj || count <= 0 || !((entry && entry->IsQuestObject()) || gym::QuestStandIn(obj->GetFormID()))) {
					continue;
				}
				const auto sid = quests::ToServer(obj->GetFormID());
				out.push_back({ sid ? sid : obj->GetFormID(), sk::net::coop::MetaText(coop::QuestAliasesOf(obj->GetFormID())),
					gates::Get().questItemCounts ? static_cast<int>(count) : 0 });  // (round 270: the count, QuestItemCounts)
				if (out.size() >= 64) {
					break;
				}
			}
			return out;
		}

		int Count(RE::TESBoundObject* a_obj)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (!p || !a_obj) {
				return 0;
			}
			auto inv = p->GetInventory([a_obj](RE::TESBoundObject& o) { return &o == a_obj; });
			const auto it = inv.find(a_obj);
			return it == inv.end() ? 0 : it->second.first;
		}

		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		std::string NameOf(RE::TESBoundObject* a_obj)
		{
			const char* n = a_obj ? a_obj->GetName() : nullptr;
			return n && *n ? n : "a quest item";
		}

		// The server's want, here: hold exactly n (0 or 1) of it.
		void Apply(const Q::Want& a_w)
		{
			const auto local = quests::ToLocal(a_w.form);
			auto*      obj = RE::TESForm::LookupByID<RE::TESBoundObject>(local ? local : a_w.form);
			if (!obj) {
				logger::warn("questcarry: want {:08X} x{}: not a record in this load order", a_w.form, a_w.n);
				return;
			}
			const int have = Count(obj);
			if (a_w.n == 1 && have == 0) {
				if (const auto it = g_placed.find(a_w.form); it != g_placed.end() && Clock::now() - it->second < std::chrono::seconds(5)) {
					return;  // (placed a moment ago, being picked up: a resend of the same want)
				}
				g_placed[a_w.form] = Clock::now();
				const auto aliases = sk::net::coop::ParseMeta(a_w.meta);
				if (coop::AddQuestObject(obj->GetFormID(), aliases)) {
					Hud(std::format("The party carries {}: you have your copy", NameOf(obj)));
					logger::info("questcarry: {:08X} handed to us ({}): placed with {} quest aliases pointed at it", a_w.form, a_w.why, aliases.size());
				} else if (gym::QuestStandIn(obj->GetFormID())) {
					RE::PlayerCharacter::GetSingleton()->AddObjectToContainer(obj, nullptr, 1, nullptr);  // (a gym stand-in: no quest alias to point)
					logger::info("questcarry: {:08X} (a gym stand-in) handed to us ({})", a_w.form, a_w.why);
				} else {
					// no quest of its is running here: it is no longer a quest object, so it is not handed on as one (no copy made)
					logger::info("questcarry: {:08X} handed to us ({}) but none of its quests ({}) is running here: not added", a_w.form, a_w.why, a_w.meta);
				}
			} else if (a_w.n == 1 && have > 1 && a_w.why == "dup") {
				// (mq-run round 270) a duplicate copy the server saw in our census: hold exactly one (the extra goes, the quest's copy stays)
				RE::PlayerCharacter::GetSingleton()->RemoveItem(obj, have - 1, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
				logger::info("questcarry: {:08X} held x{}: {} extra taken back (the server's want: one copy each)", a_w.form, have, have - 1);
			} else if (a_w.n == 0 && have > 0) {
				RE::PlayerCharacter::GetSingleton()->RemoveItem(obj, have, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
				Hud(a_w.why == "spent" ? std::format("{} was handed in for the party", NameOf(obj))
										: std::format("{} belongs to another campaign: it stays with it", NameOf(obj)));
				logger::info("questcarry: {:08X} x{} taken back ({})", a_w.form, have, a_w.why);
			}
		}
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_e)
	{
		if (a_e.ns == Q::kNs && a_e.name == "used") {
			// (round 107: a quest item's one-time use was decided by the server: "<form> <pid|-> <ok|once|refused>". The game does not
			// send `use` yet, so this is only logged; the story's effect of the use is the server's, once, whichever copy was used.)
			logger::info("questcarry: used {}", a_e.payload);
			return;
		}
		if (a_e.ns != Q::kNs || (a_e.name != "want" && a_e.name != "camp")) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_inbox.size() < 1024) {
			g_inbox.push_back(a_e);
		}
	}

	void OnGameLoaded()
	{
		std::scoped_lock l(g_lock);
		g_load = true;
		g_last.clear();
	}

	void Update()
	{
		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
		}
		if (!g_sinkOn) {
			if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
				src->AddEventSink<RE::TESContainerChangedEvent>(&g_gaveSink);
				g_sinkOn = true;
			}
		}
		std::deque<Gave> gave;
		{
			std::scoped_lock l(g_lock);
			gave.swap(g_gave);
		}
		if (!On()) {
			return;
		}
		for (const auto& g : gave) {
			const auto base = quests::ToServer(g.base);
			const auto holder = quests::ToServer(g.holder);
			if (!base || !holder || !g_heldBases.contains(base)) {
				continue;  // (not a quest item of ours at the last look, or a form the server does not know)
			}
			const auto payload = std::format("{} {:08X} {:08X}", coop::Pid(), base, holder);
			logger::info("questcarry: gave {} (a quest item put into a placed reference: told)", payload);
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(Q::kNs), "gave", payload };
			net::SendReliable(sk::net::Encode(m));
		}
		bool changed = false;
		for (const auto& e : in) {
			if (e.name == "camp") {
				std::scoped_lock l(g_lock);
				g_carry.OnCamp(e.payload);
			} else if (const auto w = Q::ParseWant(e.payload)) {
				if (auto* ui = RE::UI::GetSingleton(); ui && (ui->GameIsPaused() || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME))) {
					continue;  // (resent by the server until our report matches)
				}
				Apply(*w);
				changed = true;
			} else {
				unresolved::Payload("qitem want", e.payload);
			}
		}
		const auto now = Clock::now();
		if (!changed && now < g_nextLook) {
			return;
		}
		g_nextLook = now + kLook;
		if (auto* ui = RE::UI::GetSingleton(); ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME)) {
			return;
		}
		std::string payload;
		{
			std::scoped_lock l(g_lock);
			const bool load = g_load;
			// (the report also tags what we hold with the campaign we are in: a newly tagged item changes the payload, and is told)
			const auto held = Held();
			g_heldBases.clear();
			for (const auto& h : held) {
				g_heldBases.insert(h.form);
			}
			payload = g_carry.Report(coop::Pid(), load, held);
			const bool reconnect = g_reportedAs != net::MyId();
			if (!load && !reconnect && payload == g_last && now - g_lastSent < kBeat) {
				return;
			}
			g_load = false;
			g_last = payload;
			g_reportedAs = net::MyId();
			g_lastSent = now;
		}
		sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(Q::kNs), "inv", payload };
		net::SendReliable(sk::net::Encode(m));
	}

	void Revert()
	{
		std::scoped_lock l(g_lock);
		g_carry.Clear();
		g_load = true;
	}

	void Save(SKSE::SerializationInterface* a_intfc)
	{
		std::string blob;
		{
			std::scoped_lock l(g_lock);
			blob = g_carry.SaveText();
		}
		a_intfc->WriteRecord(kRecordType, 1, blob.data(), static_cast<std::uint32_t>(blob.size()));
	}

	void Load(SKSE::SerializationInterface* a_intfc, std::uint32_t a_length)
	{
		if (a_length >= (1u << 20)) {
			return;
		}
		std::string blob(a_length, '\0');
		a_intfc->ReadRecordData(blob.data(), a_length);
		std::scoped_lock l(g_lock);
		g_carry.LoadText(blob);
		g_load = true;
	}
}
