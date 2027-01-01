#include "Arbitration.h"

#include "Avatars.h"
#include "Coop.h"
#include "Gates.h"
#include "Gym.h"
#include "LeaseRules.h"
#include "Loot.h"
#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "PressRules.h"
#include "Quests.h"
#include "Spawns.h"
#include "Replica.h"
#include "Vote.h"
#include "Unresolved.h"

#include "sk/net/StatePipe.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <ctime>
#include <deque>
#include <format>
#include <map>
#include <mutex>
#include <set>
#include <sstream>

namespace shieldkin::arbitration
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		double Secs(Clock::time_point a_t) { return std::chrono::duration<double>(a_t.time_since_epoch()).count(); }
		using ActivateFn = bool (*)(RE::TESForm*, RE::TESObjectREFR*, RE::TESObjectREFR*, std::uint8_t, RE::TESBoundObject*, std::int32_t);

		constexpr std::string_view kNs = "shieldkin.arb";
		// The latency budget (docs/design/interaction-arbitration.md): a reply is asked for again at these ages (same sequence
		// number, so a repeat is the same request), a note shows after kNote, and the request is given up at kGiveUp.
		constexpr auto kNote = std::chrono::milliseconds(150);
		constexpr std::array kResend{ std::chrono::milliseconds(400), std::chrono::milliseconds(900), std::chrono::milliseconds(1500) };
		constexpr auto kGiveUp = std::chrono::milliseconds(2200);
		constexpr auto kLeaseKeep = std::chrono::seconds(20);  // a held lease is refreshed this often
		constexpr auto kOwedFor = std::chrono::minutes(15);    // a result owed to a reference not loaded here yet is kept this long

		// One request, from the held-back activation to the reply.
		struct Pending
		{
			std::uint64_t seq{};
			std::string   key, cls;
			std::size_t   idx{};  // which class's original Activate
			RE::FormID    self{}, target{}, object{};
			std::uint8_t  arg3{};
			std::int32_t  count{};
			std::map<RE::FormID, int> max;  // ownc: the most of each form (local id) this character's copy may hold
			Clock::time_point since, lastSent;
			std::size_t   sends{ 1 };
			bool          noted{};
		};

		// A lease class we hold (a container being looted, a seat): kept, then released.
		struct Held
		{
			std::uint64_t seq{};
			std::string   key, cls;
			RE::FormID    target{};
			Clock::time_point since, refreshed, lastSeen;
			bool          seen{};  // the menu / the seat has been in use
			std::map<RE::FormID, int> snap;  // a container's contents when we started
			std::set<RE::FormID>      quest; // the forms among them that are quest objects there (personal loot)
		};

		// A result owed to a reference this game doesn't have loaded yet (applied once it is).
		struct Owed
		{
			std::string   key, cls, detail;
			Clock::time_point until;
		};

		// recursive: this module holds it around engine calls that send events synchronously (ActivateRef, KillImmediate, Disable, PlaceObjectAtMe,
		// RemoveItem ...), and engine sinks read through it on the same thread (npcs::IsReplica from the death, activate and furniture sinks:
		// a std::mutex threw 'resource deadlock would occur' and killed the game, gym 2026-11-01). Re-entrant calls only read.
		// tools/test/test_sink_reentrancy.py checks it.
		std::recursive_mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken
		std::vector<Pending>          g_pending;
		std::vector<Held>             g_held;
		std::vector<Owed>             g_owed;
		std::set<std::uint64_t>       g_applied;  // sequence numbers whose effect has run here (a grant repeated is not run twice)
		std::map<std::string, std::uint16_t> g_busy;  // key -> holder, for the lease classes (server's `held` / `free`)
		std::array<ActivateFn, 32>    g_orig{};
		bool                          g_bypass = false;  // our own call of the engine's Activate
		bool                          g_telling = false;  // (r992) inside ActivateAsTold's engine call
		bool                          g_installed = false;
		std::uint64_t                 g_seq = 0;
		Clock::time_point             g_next;
		struct Counters
		{
			unsigned asked{}, won{}, lost{}, resent{}, gaveUp{}, mirrored{}, owed{};
			long long waitMs{};
		} g_n;

		bool Armed()
		{
			return g_installed && (gates::Get().arbitration || gates::Get().personalLoot) && net::Enabled() && net::MyId() != 0;
		}

		std::string Pid()
		{
			static std::string pid = coop::Pid();
			return pid;
		}

		std::string Who(std::uint16_t a_id)
		{
			if (a_id == 0) {
				return "Someone";
			}
			const auto n = net::NameOf(a_id);
			return n.empty() ? std::format("#{}", a_id) : n;
		}

		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		// (r558) our own player's press on an Activator (r586: a furniture's; r686, always since r721: a placed book's read): the server's input (server-rs/src/playeruse.rs). An event, one per press,
		// reliable; `boot` this launch's id and `seq` from 1, so the server counts a resend once and a relaunch afresh.
		void PressUse(RE::TESObjectREFR* a_target, std::uint32_t a_server)
		{
			static const std::uint32_t boot = static_cast<std::uint32_t>(std::time(nullptr));
			static std::atomic<std::uint32_t> seq{ 0 };
			const auto n = ++seq;
			const auto local = replica::SpaceOf(a_target);
			const auto space = local ? quests::ToServer(local) : 0u;  // (the server's id of our cell or worldspace)
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, "shieldkin.use", "press", std::format("{} {} {:08X} {:08X}", boot, n, a_server, space) };
			net::SendReliable(sk::net::Encode(m));
			if (n <= 200) {
				logger::info("use: pressed {:08X} (server {:08X}, space {:08X}, seq {}): told the server", a_target->GetFormID(), a_server, space, n);
			}
		}

		// (r1049, [Experimental] PressFromEvent, PressRules.h) the presses our player's activate events owe the server. The event raises the
		// script's OnActivate, which this game drops for the server's alone; the base's Activate below is not called for a blocked reference.
		press::Book g_press;  // (under g_pressLock)
		std::mutex  g_pressLock;

		double PressNow() { return Secs(Clock::now()); }

		void Say(std::string_view a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		bool IsLease(const std::string& a_cls) { return a_cls == "cont" || a_cls == "ownc" || a_cls == "furn" || a_cls == "mount"; }

		// The classes a game holds back when only PersonalLoot is on (Arbitration=0): the personal ones and the shared quest ones.
		bool LootClass(const std::string& a_cls) { return a_cls == "own" || a_cls == "ownh" || a_cls == "ownc" || a_cls == "quest" || a_cls == "cont"; }

		// A furniture whose own script sets a story stage when used ([Experimental] HoldStoryFurniture): held back for the server's grant
		// even with Arbitration=0, so the server runs its OnActivate (main.rs story_grant_deeds). The scripts: defaultSetStageActSCRIPT
		// (MQ101's bridge lever 000945B9, stage 490) and MQ302CouncilChairScript (the council's seats).
		bool StoryFurniture(RE::TESObjectREFR* a_ref)
		{
			static constexpr const char* kScripts[] = { "defaultSetStageActSCRIPT", "MQ302CouncilChairScript" };
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			auto* policy = vm ? vm->GetObjectHandlePolicy() : nullptr;
			if (!a_ref || !policy) {
				return false;
			}
			const auto handle = policy->GetHandleForObject(static_cast<RE::VMTypeID>(a_ref->GetFormType()), a_ref);
			if (!handle) {
				return false;
			}
			for (const char* name : kScripts) {
				RE::BSTSmartPointer<RE::BSScript::Object> obj;
				if (vm->FindBoundObject(handle, name, obj) && obj) {
					return true;
				}
			}
			return false;
		}

		std::map<RE::FormID, int> Contents(RE::TESObjectREFR* a_ref, std::set<RE::FormID>* a_quest = nullptr);

		// An inventory entry that is a quest object: a quest alias's item, or a scene's stand-in for one (gym.h QuestStandIn, a FIXTURE).
		bool QuestEntry(const RE::TESBoundObject* a_obj, const RE::InventoryEntryData* a_entry)
		{
			return (a_entry && a_entry->IsQuestObject()) || (a_obj && gym::QuestStandIn(a_obj->GetFormID()));
		}

		// Does the reference's inventory hold a quest object (the entry's own flag: the alias filled it)?
		bool HoldsQuestObject(RE::TESObjectREFR* a_ref)
		{
			if (a_ref) {
				for (auto& [obj, entry] : a_ref->GetInventory()) {
					if (obj && entry.first > 0 && QuestEntry(obj, entry.second.get())) {
						return true;
					}
				}
			}
			return false;
		}

		// (mq-run round 131) A runtime-created reference held by a running quest's alias (Create Reference to Object: MQ303's staff, alias 5):
		// its quest's server id and the alias id. Every game's engine made its own copy, so the alias is the one name they share.
		bool AliasOf(RE::TESObjectREFR* a_ref, std::uint32_t& a_quest, std::uint32_t& a_alias)
		{
			auto* arr = a_ref ? a_ref->extraList.GetByType<RE::ExtraAliasInstanceArray>() : nullptr;
			if (!arr) {
				return false;
			}
			for (auto* info : arr->aliases) {
				if (info && info->quest && info->alias && info->quest->IsRunning()) {
					if (const auto server = quests::ToServer(info->quest->GetFormID())) {
						a_quest = server;
						a_alias = info->alias->aliasID;
						return true;
					}
				}
			}
			return false;
		}

		// ... and back: the reference this game's alias holds (a `qa:` key's thing here).
		RE::TESObjectREFR* AliasItem(std::uint32_t a_quest, std::uint32_t a_alias)
		{
			auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(quests::ToLocal(a_quest));
			for (auto* al : quest ? quest->aliases : RE::BSTArray<RE::BGSBaseAlias*>{}) {
				if (al && al->aliasID == a_alias && al->GetTypeString() == "Ref") {
					return static_cast<RE::BGSRefAlias*>(al)->GetReference();
				}
			}
			return nullptr;
		}

		// What the thing is, to the arbiter: the class and the key every game spells the same (the server's form id).
		bool Classify(RE::TESForm* a_self, RE::TESObjectREFR* a_target, std::string& a_cls, std::string& a_key)
		{
			if (a_self && a_target && a_target->GetFormID() >= 0xFF000000u && a_self->GetFormType() == RE::FormType::NPC) {
				// (r1015, LootServerMade) the body of a character the server made: its NetId is the key every game spells the same
				auto*      actor = a_target->As<RE::Actor>();
				const auto id = actor && actor->IsDead() && !avatars::IsBody(actor) ? npcs::ActId(actor, gates::Get().lootServerMade) : 0u;
				if (!id) {
					return false;
				}
				a_cls = gates::Get().personalLoot && !HoldsQuestObject(a_target) ? "ownc" : "cont";
				a_key = std::format("cont:{:08X}", id);
				return true;
			}
			if (a_self && a_target && a_target->GetFormID() >= 0xFF000000u && gates::Get().createdAliasTakes) {
				// (a thing made at run time has a different id in each game: keyable only by the quest alias that made it, as a quest item)
				std::uint32_t q = 0, al = 0;
				switch (a_self->GetFormType()) {
				case RE::FormType::Misc:
				case RE::FormType::Weapon:
				case RE::FormType::Armor:
				case RE::FormType::KeyMaster:
				case RE::FormType::AlchemyItem:
				case RE::FormType::Scroll:
					if (AliasOf(a_target, q, al)) {
						a_cls = "quest";
						a_key = std::format("qa:{:08X}:{}", q, al);
						return true;
					}
					break;
				default:
					break;
				}
				return false;
			}
			if (!a_self || !a_target || a_target->GetFormID() >= 0xFF000000u) {
				return false;  // (a thing made at run time has a different id in each game: not keyable)
			}
			const auto server = quests::ToServer(a_target->GetFormID());
			if (!server) {
				return false;
			}
			const char* prefix = "item";
			const bool  personal = gates::Get().personalLoot;
			switch (a_self->GetFormType()) {
			case RE::FormType::Container:
				a_cls = personal ? (HoldsQuestObject(a_target) ? "cont" : "ownc") : "cont", prefix = "cont";
				break;
			case RE::FormType::Activator:
				a_cls = "act", prefix = "act";
				break;
			case RE::FormType::Furniture:
				a_cls = "furn", prefix = "furn";
				break;
			case RE::FormType::Flora:
			case RE::FormType::Tree:
				a_cls = personal ? "ownh" : "harvest", prefix = "plant";
				break;
			case RE::FormType::NPC:
				{
					auto* actor = a_target->As<RE::Actor>();
					if (!actor || avatars::IsBody(actor)) {
						return false;  // (a player's body is not talked to, looted or seated: avatar-interactions.md)
					}
					if (actor->IsDead()) {
						a_cls = personal ? (HoldsQuestObject(a_target) ? "cont" : "ownc") : "cont", prefix = "cont";  // a corpse is looted like a chest
					} else {
						return false;  // (talking to a person is the server's dialogue, not a lease here: Talk.cpp)
					}
				}
				break;
			case RE::FormType::Book:
				// Activating a world book READS it (BookMenu); it is not a take. Classed as one, a read was granted as a take and every
				// other game disabled and deleted the book, quest books included (MQ201's dossier FF000D86), ledgered for late joiners
				// too with StatePipeItems; with PersonalLoot the second reader was refused `mine` and lost their own copy. The original
				// Activate passes through untouched: books stay per game until taking one is synced on its own (TESContainerChangedEvent).
				return false;
			case RE::FormType::Misc:
			case RE::FormType::Weapon:
			case RE::FormType::Armor:
			case RE::FormType::Ammo:
			case RE::FormType::KeyMaster:
			case RE::FormType::SoulGem:
			case RE::FormType::AlchemyItem:
			case RE::FormType::Ingredient:
			case RE::FormType::Scroll:
				// (a scene's stand-in base is a quest item here too, as in a container (QuestEntry): without it the gym's one-copy item scenes,
				// sc-item-* and race-item, had a personal `own` take and every other game kept its own copy: batch-1110-0153)
				a_cls = personal ? ((coop::IsQuestObjectRef(a_target) || gym::QuestStandIn(a_self->GetFormID())) ? "quest" : "own") : "take", prefix = "item";
				break;
			default:
				return false;
			}
			a_key = std::format("{}:{:08X}", prefix, server);
			return true;
		}

		Held* HeldFor(const std::string& a_key)
		{
			for (auto& h : g_held) {
				if (h.key == a_key) {
					return &h;
				}
			}
			return nullptr;
		}

		std::map<RE::FormID, int> Contents(RE::TESObjectREFR* a_ref, std::set<RE::FormID>* a_quest)
		{
			std::map<RE::FormID, int> out;
			if (a_ref) {
				for (auto& [obj, entry] : a_ref->GetInventory()) {
					if (obj && entry.first != 0) {
						out[obj->GetFormID()] += entry.first;
						if (a_quest && QuestEntry(obj, entry.second.get())) {
							a_quest->insert(obj->GetFormID());
						}
					}
				}
			}
			return out;
		}

		// What the thing lost or gained while we had it: "<server form>:<signed count>" words.
		// Personal loot: a word for a quest object takes the suffix q; a_base gets the count each changed form held before.
		std::string Delta(const std::map<RE::FormID, int>& a_before, const std::map<RE::FormID, int>& a_after, const std::set<RE::FormID>* a_quest = nullptr, std::string* a_base = nullptr)
		{
			std::string out;
			std::set<RE::FormID> ids;
			for (auto& [f, n] : a_before) {
				ids.insert(f);
			}
			for (auto& [f, n] : a_after) {
				ids.insert(f);
			}
			for (auto f : ids) {
				const int b = a_before.contains(f) ? a_before.at(f) : 0, a = a_after.contains(f) ? a_after.at(f) : 0;
				const auto server = f >= 0xFF000000u ? 0u : quests::ToServer(f);
				if (a != b && server) {
					out += std::format("{}{:08X}:{}{}", out.empty() ? "" : " ", server, a - b, a_quest && a_quest->contains(f) ? "q" : "");
					if (a_base) {
						*a_base += std::format("{}{:08X}:{}", a_base->empty() ? "" : " ", server, b);
					}
				}
			}
			return out;
		}

		void Request(Pending a_p)
		{
			Say("req", std::format("{} {} {} {}", Pid(), a_p.seq, a_p.cls, a_p.key));
			g_n.asked++;
			logger::info("arbitration: asked {} {} (seq {})", a_p.cls, a_p.key, a_p.seq);
			g_pending.push_back(std::move(a_p));
		}

		template <std::size_t N>
		bool Thunk(RE::TESForm* a_self, RE::TESObjectREFR* a_target, RE::TESObjectREFR* a_activator, std::uint8_t a_arg3, RE::TESBoundObject* a_object, std::int32_t a_count)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!g_bypass && player && a_activator == player && a_target && gates::Get().pressFromEvent) {
				std::scoped_lock l(g_pressLock);
				g_press.OnBase(a_target->GetFormID(), PressNow());  // (r1049) the engine got here: what is told of this use is decided below
			}
			if (player && a_activator == player && a_target && avatars::IsBody(a_target)) {
				// A use press on another player's body does nothing (avatar-interactions.md: bodies are players, not NPCs; the one co-op
				// action, Revive, is the held button Coop.cpp reads, not an activation). sit-chair batch-1118-0937: Freya's press landed on
				// Bjorn's body in her game, and 0.7 s later that body sat in her chair there (its engine's doing), taking it in her game only.
				static std::uint32_t logged = 0;
				if (logged++ < 20) {
					logger::info("arbitration: our use on #{}'s body {:08X}: nothing (a player's body is not activated)", avatars::PlayerOf(a_target), a_target->GetFormID());
				}
				return false;
			}
			if (!g_bypass && player && a_activator == player && vote::Holding()) {
				vote::NotOffered("activate");  // (the slow vote hold: nothing is used before the party decides; the server refuses it too)
				return true;
			}
			if (!g_bypass && player && a_activator == player && a_self && a_target && a_self->GetFormType() == RE::FormType::Book &&
				gates::Get().playerUseInput && Armed()) {
				// (r681/r686; r721: always, with PlayerUseInput) our read of a placed book is the server's input too, as a press on an activator
				// is: the book's script is the server's to run once for the party (Ustengrav's note MQ105NoteRef 000C65AE: defaultSetStageAliasScript,
				// MQ105 200 -> MQ105Ustengrav 20; each game's own read set 200 alone and the server put it back: stall-mq105ustengrav-10-activate,
				// batch-1212-1105). The read itself passes through as before (the Book Menu): no claim and no take (Classify's Book case). It was
				// [Experimental] BookPress, proven in the gym on build 427 (batch-1213-1213/ec3eaa15-1: read-book and
				// stall-mq105ustengrav-10-activate PASS with three games); r721 removed the gate.
				if (a_target->GetFormID() < 0xFF000000u) {
					if (const auto server = quests::ToServer(a_target->GetFormID())) {
						PressUse(a_target, server);
					}
				}
				return g_orig[N](a_self, a_target, a_activator, a_arg3, a_object, a_count);
			}
			// (r978) our press on an actor whose OnActivate the server runs alone (a sleeping draugr: masterAmbushScript) is the server's input
			// too; the engine's own activation (a talk, a corpse's loot) passes through as before
			if (!g_bypass && Armed() && player && a_activator == player && gates::Get().playerUseInput && a_target->GetFormID() < 0xFF000000u &&
			    a_target->GetFormType() == RE::FormType::ActorCharacter) {
				if (const auto server = quests::ToServer(a_target->GetFormID()); server && quests::UseIsServers(server)) {
					PressUse(a_target, server);
				}
			}
			// (r1015, PressServerMade) our press on a living character the server made: every one is told (the server knows its scripts, no list here
			// has a NetId); a body's is its loot's grant
			if (!g_bypass && Armed() && player && a_activator == player && gates::Get().playerUseInput && a_target->GetFormID() >= 0xFF000000u) {
				if (auto* actor = a_target->As<RE::Actor>(); actor && !actor->IsDead() && !avatars::IsBody(actor)) {
					if (const auto id = npcs::ActId(actor, gates::Get().pressServerMade)) {
						PressUse(a_target, id);
					}
				}
			}
			std::string cls, key;
			if (g_bypass || !Armed() || !player || a_activator != player || !Classify(a_self, a_target, cls, key)) {
				return g_orig[N](a_self, a_target, a_activator, a_arg3, a_object, a_count);
			}
			if (cls == "act" && gates::Get().playerUseInput) {
				// (r558) the press is the server's input: it runs the activator's scripts and tells every game. Never also claimed (the
				// arbitration's grant would run them a second time); our engine plays our own press as it always did.
				if (const auto server = quests::ToServer(a_target->GetFormID())) {
					PressUse(a_target, server);
				}
				return g_orig[N](a_self, a_target, a_activator, a_arg3, a_object, a_count);
			}
			if (!gates::Get().arbitration && !LootClass(cls) && !(cls == "furn" && gates::Get().holdStoryFurniture && StoryFurniture(a_target))) {
				if (cls == "furn" && gates::Get().playerUseInput) {
					// (r586) a furniture not held for a claim is a press too: Bleak Falls Barrow's lever 000AA8C3 is FURN
					// (LeverPushAnimatingNoPlayer), so its pull never reached the server (leg 03, build 411). Not a get-up from our seat.
					const auto* st = player->AsActorState();
					const bool  seated = st && st->GetSitSleepState() != RE::SIT_SLEEP_STATE::kNormal && player->GetOccupiedFurniture().get().get() == a_target;
					if (const auto server = quests::ToServer(a_target->GetFormID()); server && !seated) {
						PressUse(a_target, server);
					}
				}
				return g_orig[N](a_self, a_target, a_activator, a_arg3, a_object, a_count);  // (PersonalLoot only: levers and seats are not held)
			}
			if (cls == "furn") {
				// (getting up from the seat we sit in: never held, LeaseRules.h HoldBack)
				const auto* st = player->AsActorState();
				const bool  seated = st && st->GetSitSleepState() != RE::SIT_SLEEP_STATE::kNormal;
				if (!lease::HoldBack(true, seated && player->GetOccupiedFurniture().get().get() == a_target)) {
					return g_orig[N](a_self, a_target, a_activator, a_arg3, a_object, a_count);
				}
			}
			std::scoped_lock l(g_lock);
			if (auto* h = HeldFor(key)) {
				// (ours already: the menu again. The lease covers this use too: it waits for the new menu and its close, LeaseRules.h Reused)
				lease::Use u{ Secs(h->since), Secs(h->lastSeen), h->seen };
				lease::Reused(u, Secs(Clock::now()));
				h->seen = u.seen;
				h->since = Clock::now();
				return g_orig[N](a_self, a_target, a_activator, a_arg3, a_object, a_count);
			}
			for (auto& p : g_pending) {
				if (p.key == key) {
					return true;  // (asked already: the button held down is not a second request)
				}
			}
			Pending p;
			p.seq = ++g_seq;
			p.key = key;
			p.cls = cls;
			p.idx = N;
			p.self = a_self->GetFormID();
			p.target = a_target->GetFormID();
			p.object = a_object ? a_object->GetFormID() : 0;
			p.arg3 = a_arg3;
			p.count = a_count;
			p.since = p.lastSent = Clock::now();
			Request(std::move(p));
			return true;  // held back: the engine's effect waits for the grant
		}

		// (r843, [Experimental] BodyUsesNoDoor, sk/net/StatePipe.h RefuseDoorUse) TESObjectDOOR::Activate. Hooked only with the switch on.
		ActivateFn g_doorOrig = nullptr;
		bool       DoorThunk(RE::TESForm* a_self, RE::TESObjectREFR* a_target, RE::TESObjectREFR* a_activator, std::uint8_t a_arg3, RE::TESBoundObject* a_object, std::int32_t a_count)
		{
			if (a_activator && a_target && sk::net::state::RefuseDoorUse(gates::Get().bodyUsesNoDoor, avatars::IsBody(a_activator))) {
				static std::uint32_t logged = 0;
				if (logged++ < 40) {
					logger::info("arbitration: #{}'s body {:08X} at door {:08X}: not opened here (their game tells what they use)", avatars::PlayerOf(a_activator),
						a_activator->GetFormID(), a_target->GetFormID());
				}
				return false;
			}
			return g_doorOrig(a_self, a_target, a_activator, a_arg3, a_object, a_count);
		}

		template <std::size_t... I>
		void Hook(std::index_sequence<I...>, const std::array<std::uintptr_t, sizeof...(I)>& a_vtables, std::size_t a_slot)
		{
			((g_orig[I] = reinterpret_cast<ActivateFn>(REL::Relocation<std::uintptr_t>{ a_vtables[I] }.write_vfunc(a_slot, reinterpret_cast<std::uintptr_t>(&Thunk<I>)))), ...);
		}

		// ownc: the copy may hold no more of a form than the take record allows (an old save, a relaunch): remove the excess, never add.
		void Trim(const Pending& a_p, RE::TESObjectREFR* a_target)
		{
			if (a_p.max.empty()) {
				return;
			}
			const auto have = Contents(a_target);
			for (auto& [form, mx] : a_p.max) {
				const auto it = have.find(form);
				auto*      obj = RE::TESForm::LookupByID<RE::TESBoundObject>(form);
				if (it == have.end() || it->second <= mx || !obj) {
					continue;
				}
				a_target->RemoveItem(obj, it->second - mx, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
				logger::info("loot: trimmed {} {:08X} {}->{}", a_p.key, quests::ToServer(form), it->second, mx);
			}
		}

		// Run the engine's own Activate for a request that was granted: once.
		void Run(const Pending& a_p)
		{
			auto* self = RE::TESForm::LookupByID(a_p.self);
			auto* target = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_p.target);
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!self || !target || !player || !g_orig[a_p.idx]) {
				logger::warn("arbitration: granted {} but it is gone here: released", a_p.key);
				Say(IsLease(a_p.cls) ? "rel" : "done", IsLease(a_p.cls) ? std::format("{} {}", Pid(), a_p.key) : std::format("{} {} {} gone", Pid(), a_p.seq, a_p.key));
				return;
			}
			Held h;
			if (IsLease(a_p.cls)) {
				h.seq = a_p.seq;
				h.key = a_p.key;
				h.cls = a_p.cls;
				h.target = a_p.target;
				h.since = h.refreshed = h.lastSeen = Clock::now();
				if (a_p.cls == "ownc") {
					Trim(a_p, target);
				}
				if (a_p.cls == "cont" || a_p.cls == "ownc") {
					h.snap = Contents(target, &h.quest);
					loot::OpenTake();  // (gold that arrives until the release is loot: the party's gold share, Loot.cpp)
				}
			}
			RE::FormID pickedBase = 0;
			if (a_p.cls == "own") {
				pickedBase = target->GetBaseObject() ? target->GetBaseObject()->GetFormID() : 0;
				loot::NotePickup();  // (a pile or a purse of gold: its gold arrives within a moment)
			}
			g_bypass = true;
			g_orig[a_p.idx](self, target, player, a_p.arg3, a_p.object ? RE::TESForm::LookupByID<RE::TESBoundObject>(a_p.object) : nullptr, a_p.count);
			g_bypass = false;
			g_applied.insert(a_p.seq);
			if (pickedBase) {
				loot::NoteTaken(pickedBase);  // (Unique-ish: everyone in the party has their own)
			}
			if (IsLease(a_p.cls)) {
				g_held.push_back(std::move(h));
			} else {
				Say("done", std::format("{} {} {} {}", Pid(), a_p.seq, a_p.key, a_p.cls));  // the result is ours: tell the others, once
			}
		}

		std::string RefusalText(const std::string& a_cls, std::uint16_t a_holder, const std::string& a_why)
		{
			const auto who = Who(a_holder);
			if (a_why == "class") {
				return "Can't do that right now";
			}
			if (a_why == "mine") {
				return "You took this one already";
			}
			if (a_cls == "furn") {
				return std::format("{} is using that", who);
			}
			if (a_cls == "cont") {
				return a_why == "gone" ? std::format("{} took it", who) : std::format("{} is looting that", who);
			}
			return a_why == "gone" ? std::format("{} got it", who) : std::format("{} is on it", who);
		}

		void OnGrant(std::uint64_t a_seq, const std::string& a_key, bool a_again, const std::map<RE::FormID, int>& a_max)
		{
			auto it = std::find_if(g_pending.begin(), g_pending.end(), [&](auto& p) { return p.seq == a_seq && p.key == a_key; });
			if (it == g_pending.end()) {
				return;  // (a refresh of a lease we hold, or a repeat of a reply we acted on)
			}
			Pending p = *it;
			p.max = a_max;
			g_pending.erase(it);
			const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - p.since).count();
			g_n.won++;
			g_n.waitMs += ms;
			logger::info("arbitration: granted {} {} after {} ms{}", p.cls, p.key, ms, a_again ? " (again)" : "");
			if (g_applied.contains(p.seq)) {
				return;  // exactly once
			}
			Run(p);
		}

		void OnRefuse(std::uint64_t a_seq, const std::string& a_key, std::uint16_t a_holder, const std::string& a_why)
		{
			auto it = std::find_if(g_pending.begin(), g_pending.end(), [&](auto& p) { return p.seq == a_seq && p.key == a_key; });
			if (it == g_pending.end()) {
				return;
			}
			const auto cls = it->cls;
			const auto target = it->target;
			g_pending.erase(it);
			g_n.lost++;
			logger::info("arbitration: refused {} {} ({} {})", cls, a_key, Who(a_holder), a_why);
			if (a_why == "mine") {
				// This character already took its copy (an old save, a relaunch): the copy goes.
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(target);
				if (ref && cls == "own" && !ref->IsDeleted()) {
					ref->Disable();
					ref->SetDelete(true);
				} else if (ref && cls == "ownh" && !ref->IsDisabled()) {
					ref->Disable();
				}
				logger::info("loot: mine {}", a_key);
			}
			Hud(RefusalText(cls, a_holder, a_why));
		}

		bool MenuOpen(const char* a_name);

		// The winner's result, on our copy of the world.
		bool Mirror(const std::string& a_key, const std::string& a_cls, const std::string& a_detail)
		{
			const auto colon = a_key.find(':');
			if (colon == std::string::npos) {
				return true;
			}
			if (a_key.rfind("qa:", 0) == 0) {
				// (round 131) the winner took the quest alias's created item: this game's own copy goes (the party's copy comes back as a
				// quest item every member holds: questitems.rs `want`)
				std::uint32_t q = 0, al = 0;
				if (std::sscanf(a_key.c_str(), "qa:%x:%u", &q, &al) != 2) {
					return true;
				}
				auto* mine = AliasItem(q, al);
				if (!mine) {
					return false;  // (not filled here yet: owed)
				}
				if (!mine->IsDisabled() && !mine->IsDeleted()) {
					mine->Disable();
					mine->SetDelete(true);
					logger::info("arbitration: {} was taken by the winner: our copy {:08X} gone here", a_key, mine->GetFormID());
				}
				return true;
			}
			const auto server = static_cast<std::uint32_t>(std::strtoul(a_key.substr(colon + 1, 8).c_str(), nullptr, 16));
			auto*      ref = server ? spawns::RefOf(server) : nullptr;  // (r1015: a server-made body by its NetId)
			if (a_cls == "own" || a_cls == "ownh" || a_cls == "ownc") {
				return true;  // (personal: never copied to another game)
			}
			if (a_cls == "act" || a_cls == "use" || a_cls == "furn") {
				return true;  // (state of these is the world sync's; a seat has no result to copy)
			}
			if (!ref) {
				// (merge of r1015b with r1020: the look-up became spawns::RefOf, a server-made body by its NetId too, so the funnel hears it)
				unresolved::Ref("arb taken", server, unresolved::kAnyActor, "owed: the winner's result is shown once it is here, or its time runs out");
				return false;  // not loaded here yet: owed
			}
			if (a_cls == "take" || a_cls == "quest" || a_cls == "drop") {
				if (!ref->IsDisabled() && !ref->IsDeleted()) {
					ref->Disable();
					ref->SetDelete(true);
					logger::info("arbitration: {} was taken by the winner: gone here", a_key);
				}
				return true;
			}
			if (a_cls == "harvest") {
				if (!ref->IsDisabled()) {
					ref->Disable();  // (the plant is the winner's: no second harvest here)
					logger::info("arbitration: {} was harvested by the winner: gone here", a_key);
				}
				return true;
			}
			if (a_cls == "cont") {
				// Our own menu shows this container now (an unpaused menu, [Experimental] UnpausedMenus): its item list holds entries for what
				// is in it, and changing the contents under the open list leaves it pointing at items that are gone. The change waits (owed,
				// re-tried every 100 ms) for the menu to close, as it always did under a paused menu; the server's lease and ledger decide the take.
				if (MenuOpen("ContainerMenu")) {
					std::scoped_lock l(g_lock);
					for (const auto& h : g_held) {
						if ((h.cls == "cont" || h.cls == "ownc") && h.target == ref->GetFormID()) {
							return false;
						}
					}
				}
				std::istringstream in(a_detail);
				std::string        w;
				while (in >> w) {
					unsigned long long f = 0;
					int                n = 0;
					if (std::sscanf(w.c_str(), "%llx:%d", &f, &n) != 2 || n == 0) {
						continue;
					}
					if (gates::Get().personalLoot && w.back() != 'q') {
						continue;  // (the rest of what the looter took was their personal loot: our copy keeps its own)
					}
					auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(quests::ToLocal(static_cast<std::uint32_t>(f)));
					if (!obj) {
						unresolved::Record("arb taken", static_cast<std::uint32_t>(f));
						continue;
					}
					if (n < 0) {
						const auto have = Contents(ref).contains(obj->GetFormID()) ? Contents(ref).at(obj->GetFormID()) : 0;
						const int  take = (std::min)(have, -n);  // (never more than is there: no going negative, no invented items)
						if (take > 0) {
							ref->RemoveItem(obj, take, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
						}
					} else {
						ref->AddObjectToContainer(obj, nullptr, n, nullptr);
					}
				}
				logger::info("arbitration: {} lost to the winner: {}", a_key, a_detail);
				return true;
			}
			return true;
		}

		void OnTaken(const std::string& a_key, std::uint16_t a_winner, const std::string& a_cls, const std::string& a_detail)
		{
			if (a_winner == net::MyId()) {
				return;  // ours
			}
			g_n.mirrored++;
			if (!Mirror(a_key, a_cls, a_detail)) {
				g_n.owed++;
				g_owed.push_back(Owed{ a_key, a_cls, a_detail, Clock::now() + kOwedFor });
			}
		}

		void Inbox()
		{
			std::deque<sk::net::ModEvent> in;
			{
				std::scoped_lock l(g_lock);
				in.swap(g_inbox);
				if (g_newRun.Take()) {
					newrun::Dropped("arbitration", g_owed.size() + g_busy.size());
					g_owed.clear(), g_busy.clear();  // (g_pending, g_held: our own player's asks and open containers, each with its own end)
				}
			}
			for (auto& e : in) {
				std::istringstream is(e.payload);
				if (e.name == "grant") {
					std::uint64_t seq = 0;
					std::string   key, cls, w;
					bool          again = false;
					std::map<RE::FormID, int> mx;
					is >> seq >> key >> cls;
					while (is >> w) {  // [again] [max <form8hex>:<n> ...]
						unsigned long long f = 0;
						int                n = 0;
						if (w == "again") {
							again = true;
						} else if (w != "max" && std::sscanf(w.c_str(), "%llx:%d", &f, &n) == 2) {
							if (const auto local = quests::ToLocal(static_cast<std::uint32_t>(f))) {
								mx[local] = n;
							} else {
								unresolved::Record("arb grant", static_cast<std::uint32_t>(f));
							}
						}
					}
					std::scoped_lock l(g_lock);
					OnGrant(seq, key, again, mx);
				} else if (e.name == "refuse") {
					std::uint64_t seq = 0;
					unsigned      holder = 0;
					std::string   key, why;
					is >> seq >> key >> holder >> why;
					std::scoped_lock l(g_lock);
					OnRefuse(seq, key, static_cast<std::uint16_t>(holder), why);
				} else if (e.name == "taken") {
					std::string key, cls;
					unsigned    winner = 0;
					is >> key >> winner >> cls;
					std::string detail;
					std::getline(is, detail);
					if (!detail.empty() && detail.front() == ' ') {
						detail.erase(0, 1);
					}
					std::scoped_lock l(g_lock);
					OnTaken(key, static_cast<std::uint16_t>(winner), cls, detail);
				} else if (e.name == "held") {
					std::string key;
					unsigned    id = 0;
					is >> key >> id;
					std::scoped_lock l(g_lock);
					g_busy[key] = static_cast<std::uint16_t>(id);
				} else if (e.name == "free") {
					std::string key;
					is >> key;
					std::scoped_lock l(g_lock);
					g_busy.erase(key);
				}
			}
		}

		bool MenuOpen(const char* a_name)
		{
			auto* ui = RE::UI::GetSingleton();
			return ui && ui->IsMenuOpen(a_name);
		}

		// Release a lease we hold: a container tells what it lost, the others do not need a result.
		void Release(Held& a_h)
		{
			if (a_h.cls == "cont" || a_h.cls == "ownc") {
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_h.target);
				loot::CloseTake();
				if (gates::Get().personalLoot) {
					if (ref) {
						// Unique-ish: a Unique-ish item that left this copy went into our pack
						const auto now = Contents(ref);
						for (auto& [form, before] : a_h.snap) {
							const auto it = now.find(form);
							if (before > (it == now.end() ? 0 : it->second)) {
								loot::NoteTaken(form);
							}
						}
					}
					std::string base;
					const auto  d = Delta(a_h.snap, Contents(ref), &a_h.quest, &base);
					Say("done", std::format("{} {} {} {}{}", Pid(), a_h.seq, a_h.key, d, d.empty() ? "" : " base " + base));
					logger::info("arbitration: released {} ({})", a_h.key, d.empty() ? "nothing taken" : d);
					if (!d.empty()) {
						logger::info("loot: took {} {} {}", a_h.cls, a_h.key, d);
					}
					return;
				}
				const auto d = Delta(a_h.snap, Contents(ref));
				Say("done", std::format("{} {} {} {}", Pid(), a_h.seq, a_h.key, d));
				logger::info("arbitration: released {} ({})", a_h.key, d.empty() ? "nothing taken" : d);
			} else {
				Say("rel", std::format("{} {}", Pid(), a_h.key));
				logger::info("arbitration: released {}", a_h.key);
			}
		}

		void KeepLeases(Clock::time_point a_now)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			for (auto it = g_held.begin(); it != g_held.end();) {
				auto&      h = *it;
				bool       inUse = false;
				if (h.cls == "cont" || h.cls == "ownc") {
					inUse = MenuOpen("ContainerMenu");
				} else if (h.cls == "furn") {
					inUse = player && player->GetOccupiedFurniture().get() != nullptr;
				} else {
					inUse = false;
				}
				if (inUse) {
					h.seen = true;
					h.lastSeen = a_now;
				}
				// Done: it was used and is not now (a settling second for the furniture's exit and the menus' fade), or it was
				// never used (the activation did nothing: a locked chest). (LeaseRules.h)
				const bool over = lease::Over(lease::Use{ Secs(h.since), Secs(h.lastSeen), h.seen }, Secs(a_now), h.cls == "furn");
				if (over) {
					Release(h);
					it = g_held.erase(it);
					continue;
				}
				if (a_now - h.refreshed > kLeaseKeep) {
					h.refreshed = a_now;
					Say("req", std::format("{} {} {} {}", Pid(), h.seq, h.cls, h.key));  // (the same request again: kept)
				}
				++it;
			}
		}

		void Retry(Clock::time_point a_now)
		{
			for (auto it = g_pending.begin(); it != g_pending.end();) {
				auto&      p = *it;
				const auto age = a_now - p.since;
				if (!p.noted && age > kNote) {
					p.noted = true;
					Hud("Waiting for the party...");
				}
				if (age > kGiveUp) {
					g_n.gaveUp++;
					logger::warn("arbitration: no answer for {} {} after {} ms: given up (nothing was applied)", p.cls, p.key, std::chrono::duration_cast<std::chrono::milliseconds>(age).count());
					Hud("No answer from the party host: try again");
					if (IsLease(p.cls)) {
						Say("rel", std::format("{} {}", Pid(), p.key));  // (in case the grant was sent and the reply lost)
					}
					it = g_pending.erase(it);
					continue;
				}
				if (p.sends <= kResend.size() && age > kResend[p.sends - 1]) {
					p.sends++;
					g_n.resent++;
					Say("req", std::format("{} {} {} {}", Pid(), p.seq, p.cls, p.key));
				}
				++it;
			}
		}

		void Owing(Clock::time_point a_now)
		{
			for (auto it = g_owed.begin(); it != g_owed.end();) {
				if (Mirror(it->key, it->cls, it->detail) || a_now > it->until) {
					it = g_owed.erase(it);
				} else {
					++it;
				}
			}
		}
	}

	void Install()
	{
		if (!gates::Get().arbitration && !gates::Get().personalLoot) {
			logger::info("arbitration: off ([Experimental] Arbitration=0)");
			return;
		}
		// Each class has its own vtable; all share TESForm's Activate slot (0x37). The slot is checked before hooking: the classes that
		// override Activate must differ from the one that inherits TESBoundObject's, and the item classes must agree among themselves.
		constexpr std::size_t kSlot = 0x37;
		const auto addr = [](const auto& a_id) { return REL::Relocation<std::uintptr_t>{ a_id }.address(); };
		const std::array<std::uintptr_t, 16> tables{
			addr(RE::TESObjectCONT::VTABLE[0]), addr(RE::TESObjectACTI::VTABLE[0]), addr(RE::TESFurniture::VTABLE[0]), addr(RE::TESNPC::VTABLE[0]), addr(RE::TESFlora::VTABLE[0]), addr(RE::TESObjectMISC::VTABLE[0]), addr(RE::TESObjectWEAP::VTABLE[0]), addr(RE::TESObjectARMO::VTABLE[0]), addr(RE::TESObjectBOOK::VTABLE[0]), addr(RE::TESAmmo::VTABLE[0]), addr(RE::TESKey::VTABLE[0]), addr(RE::TESSoulGem::VTABLE[0]), addr(RE::AlchemyItem::VTABLE[0]), addr(RE::IngredientItem::VTABLE[0]), addr(RE::ScrollItem::VTABLE[0]), addr(RE::TESObjectTREE::VTABLE[0])
		};
		const auto slot = [&](std::size_t i) { return *reinterpret_cast<std::uintptr_t*>(tables[i] + kSlot * sizeof(void*)); };
		// (not TESObjectBOOK (8): it overrides Activate to read itself, so its slot never equals the plain items'. Requiring it to agree made this
		// check fail in every game, SE or VR: gym batches 1101-0213..0457 all log "items agree false ... not hooked", so no Activate was ever
		// held for a grant, and race-talk / loot / personal-loot scenes had nothing to ask. Each class is hooked through its own vtable and keeps
		// its own original, so the book's slot is hooked like the rest.)
		const bool itemsAgree = slot(5) == slot(6) && slot(6) == slot(7);
		const bool overridesDiffer = slot(0) != slot(5) && slot(1) != slot(5) && slot(2) != slot(5) && slot(3) != slot(5);
		// The slot is proven to be Activate by the one function we know by address: TESNPC::Activate is at +0x370510 in SkyrimVR 1.4.15 (docs/re/INTERACTION.md
		// section 4; SE 24211). The item classes need not agree: MISC, WEAP and ARMO each override Activate in the VR exe (gym batches 1101-1354, 1101-1414 and
		// 1104-2108 all logged "items agree false" in every game, so the hook never installed and no container take ever reached the server), and every
		// class is hooked through its own vtable with its own original anyway.
		constexpr std::uintptr_t kNpcActivateRva = 0x370510;
		const auto base = REL::Module::get().base();
		const bool slotIsActivate = slot(3) - base == kNpcActivateRva;
		std::string rvas;
		for (std::size_t i = 0; i < tables.size(); ++i) {
			rvas += std::format(" {:X}", slot(i) - base);
		}
		logger::info("arbitration: Activate slot 0x{:X}: TESNPC's is the known +0x370510 {}, items agree {}, overriding classes differ {} (VR {}); slots by class:{}", kSlot, slotIsActivate, itemsAgree, overridesDiffer, REL::Module::IsVR(), rvas);
		if (!slotIsActivate || !overridesDiffer) {
			logger::error("arbitration: the vtable does not look as expected: not hooked (the server still arbitrates; this game does not ask)");
			return;
		}
		Hook(std::make_index_sequence<16>{}, tables, kSlot);
		if (gates::Get().bodyUsesNoDoor) {  // (r843)
			// (+0x23DEA0 is TESObjectDOOR::Activate in SkyrimVR 1.4.15, docs/re/INTERACTION.md "A DOOR child": logged, so a wrong slot shows)
			REL::Relocation<std::uintptr_t> door{ RE::TESObjectDOOR::VTABLE[0] };
			const auto                      was = *reinterpret_cast<std::uintptr_t*>(door.address() + kSlot * sizeof(void*)) - base;
			if (!REL::Module::IsVR() || was == 0x23DEA0) {
				g_doorOrig = reinterpret_cast<ActivateFn>(door.write_vfunc(kSlot, reinterpret_cast<std::uintptr_t>(&DoorThunk)));
				logger::info("arbitration: another player's body opens no door here (BodyUsesNoDoor; TESObjectDOOR's Activate +0x{:X})", was);
			} else {
				logger::error("arbitration: TESObjectDOOR's Activate slot holds +0x{:X}, not +0x23DEA0: BodyUsesNoDoor not hooked", was);
			}
		}
		g_installed = true;
		g_seq = static_cast<std::uint64_t>(std::time(nullptr) & 0xFFFFFF) * 1000;  // (a relaunch starts above its last game's numbers)
		logger::info("arbitration: on; Activate of 16 form classes held back for the server's grant (arbitration {}, personal loot {})", gates::Get().arbitration, gates::Get().personalLoot);
	}

	bool ActivateAsTold(RE::TESObjectREFR* a_ref)
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!a_ref || !player) {
			return false;
		}
		const bool was = g_bypass;
		g_bypass = true;
		quests::ToldActivation(a_ref->GetFormID(), true);  // (r974) its OnActivate is the server's word shown, not our press: not dropped
		const bool wasTelling = g_telling;
		g_telling = true;  // (r992)
		const bool ok = a_ref->ActivateRef(player, 0, nullptr, 1, false);
		g_telling = wasTelling;
		if (!ok) {
			quests::ToldActivation(a_ref->GetFormID(), false);
		}
		g_bypass = was;
		return ok;
	}

	bool TellingNow()
	{
		return g_telling;
	}

	void OnOurActivateEvent(RE::TESObjectREFR* a_target)
	{
		if (!a_target || !gates::Get().pressFromEvent || a_target->GetFormID() >= 0xFF000000u) {
			return;  // (the server's list holds placed references only)
		}
		const auto   server = quests::ToServer(a_target->GetFormID());
		press::Event e{};
		e.gate = true;
		e.armed = Armed() && gates::Get().playerUseInput;
		e.servers = server && quests::UseIsServers(server);  // (the drop's own list: Quests.cpp OwnUseDropped)
		e.told = g_bypass || g_telling;
		e.voting = vote::Holding();
		if (press::Owes(e)) {
			std::scoped_lock l(g_pressLock);
			g_press.OnEvent(a_target->GetFormID(), PressNow());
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

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != kNs || !g_installed) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void Update()
	{
		if (!g_installed || !net::Enabled()) {
			return;
		}
		Inbox();
		// (r1049) our uses whose base Activate the engine never called (a blocked activation): told now, once each
		std::vector<std::uint32_t> owed;
		{
			std::scoped_lock l(g_pressLock);
			owed = g_press.Due(PressNow());
		}
		for (const auto form : owed) {
			auto*      ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(form);
			const auto server = ref && Armed() ? quests::ToServer(form) : 0u;
			logger::info("use: {:08X} was used and the engine did not call its base's Activate (activation blocked here: {}): {} (PressFromEvent, r1049)", form,
				ref && ref->IsActivationBlocked(), server ? "the press is told from the event" : "NOT told");
			if (server) {
				PressUse(ref, server);
			}
		}
		const auto now = Clock::now();
		if (now < g_next) {
			return;
		}
		g_next = now + std::chrono::milliseconds(100);
		std::scoped_lock l(g_lock);
		Retry(now);
		KeepLeases(now);
		Owing(now);
	}

	void KeepAlive()
	{
		if (!g_installed || !net::Enabled()) {
			return;
		}
		const auto       now = Clock::now();
		const bool       cont = MenuOpen("ContainerMenu");
		std::scoped_lock l(g_lock);
		for (auto& h : g_held) {
			if (cont && (h.cls == "cont" || h.cls == "ownc")) {
				h.seen = true;
				h.lastSeen = now;  // (in use: the release, KeepLeases, comes with the first frame after the menu closes)
			}
			if (now - h.refreshed > kLeaseKeep) {
				h.refreshed = now;
				Say("req", std::format("{} {} {} {}", Pid(), h.seq, h.cls, h.key));  // (the same request again: kept)
				logger::info("arbitration: {} kept under a paused menu", h.key);
			}
		}
	}

	std::string Summary()
	{
		std::scoped_lock l(g_lock);
		std::string held;
		for (auto& h : g_held) {
			held += std::format("{}{}", held.empty() ? "" : ",", h.key);
		}
		return std::format("arbitration: {}; asked {}, won {} (mean wait {} ms), lost {}, resent {}, gave up {}, mirrored {}, owed {} now {}; pending {}; holding [{}]",
			g_installed ? "on" : "off", g_n.asked, g_n.won, g_n.won ? g_n.waitMs / g_n.won : 0, g_n.lost, g_n.resent, g_n.gaveUp, g_n.mirrored, g_n.owed, g_owed.size(), g_pending.size(), held);
	}
}
