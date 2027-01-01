#include "Coop.h"
#include "FightWord.h"
#include "GateGuide.h"

#include "sk/net/Delivery.h"

#include "Avatars.h"
#include "Doors.h"
#include "Grants.h"
#include "QuestCarry.h"
#include "Loadouts.h"
#include "Loot.h"
#include "Gates.h"
#include "PuppetRules.h"
#include "Grudges.h"
#include "Harm.h"
#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "Quests.h"
#include "Replica.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "StatePipe.h"
#include "Sim.h"
#include "Story.h"
#include "Unresolved.h"

#include "sk/net/Coop.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdlib>
#include <ctime>
#include <deque>
#include <format>
#include <fstream>
#include <map>
#include <mutex>
#include <optional>
#include <random>
#include <set>
#include <sstream>
#include <unordered_map>
#include <unordered_set>

namespace shieldkin::coop
{
	namespace
	{
		namespace C = sk::net::coop;
		using Clock = std::chrono::steady_clock;
		constexpr const char* kIni = "Data/SKSE/Plugins/ShieldKin.ini";
		constexpr std::uint32_t kCosave = 'SKCP';
		constexpr std::uint32_t kApplied = 'APLD';

		struct Settings
		{
			bool        downed{ true };
			float       reviveSecs{ 3.0f }, bleedSecs{ 45.0f }, respawnSecs{ 4.0f }, reviveHealth{ 0.4f };
			std::string respawnAt{ "mate" };
			float       hp{ 0.6f }, dmg{ 0.1f }, max{ 4.0f }, xp{ 0.5f }, gold{ -1.0f };  // gold < 0: [Party] GoldShare not set, the server's default stands
			bool        give{ true }, killCredit{ true };
		};

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken
		Settings                      g_set;
		bool                          g_loaded = false;
		std::string                   g_pid;
		std::unique_ptr<C::Transfers> g_xfer;
		std::optional<std::set<std::string>> g_pendingApplied;  // a save was loaded (cosave): its applied tokens, to be restored and reported
		std::atomic<bool>             g_sendLoaded{ false };
		int                           g_reqs = 0;
		// claims (server-rs/src/claim.rs): who holds each single-use shared interaction, as the server said
		constexpr std::string_view    kClaimNs = "shieldkin.claim";
		std::map<std::string, std::uint16_t> g_claims;  // key -> holder id
		std::map<std::string, std::uint16_t> g_refused;  // key -> holder, our last refused claim of it

		// down / revive
		bool                          g_down = false, g_fallback = false;
		bool                          g_upAsked = false;  // (mq-run round 301) our `upspot` ask waits for its answer
		Clock::time_point             g_downSince, g_downSent, g_nextHold, g_nextBeat, g_nextSkills, g_nextScale, g_lastReviveHud;
		std::map<std::uint16_t, Clock::time_point> g_mates;  // downed mates -> since
		std::atomic<long long>        g_btnAt{ 0 };
		std::atomic<bool>             g_btnHeld{ false };
		Clock::time_point             g_forceUntil;
		std::uint16_t                 g_forceTarget = 0;
		// scaling
		C::Scale                      g_scale;
		struct Scaled
		{
			float       baseHp{}, hpMult{ 1.0f }, dmgBase{ 1.0f }, dmgMult{ 1.0f };
			Clock::time_point seen;
		};
		std::unordered_map<RE::FormID, Scaled> g_scaled;
		int                           g_scaledLogged = 0;
		// kills
		struct Death { RE::FormID victim{}, base{}; int level{}; bool quest{}; };
		std::deque<Death>             g_deaths;  // from the death sink
		std::unordered_set<RE::FormID> g_applying;  // foes we killed for the party (not to be reported again)
		int                           g_kills = 0, g_partyKills = 0;
		int                           g_damagedNotes = 0;
		C::DamageLedger               g_damaged;  // foes our player hurt lately (by form id): a death to an NPC or the world still counts for us
		double NowSecs() { return std::chrono::duration<double>(Clock::now().time_since_epoch()).count(); }
		// hits: a blow of our player's on a foe the others have a copy of
		struct PendingHit { RE::FormID wire{}; char kind{ 'm' }; float base{}; std::uint8_t flags{}; Clock::time_point at; RE::FormID src{}; float power{}; };  // (r887) src: what struck; (r891) power: an arrow's draw (0: not known)
		std::unordered_map<RE::FormID, PendingHit> g_pendingHits;  // by actor form id, from the hit sink
		std::unordered_map<RE::FormID, float>      g_hpSeen;       // each foe's health at the end of the last frame we looked
		int                           g_hitsSent = 0, g_hitsApplied = 0, g_hitsDropped = 0;
		sk::net::delivery::Seen g_hitSeen(8192);  // (state pipeline) blows applied, by (attacker, id): each once
		// A relayed blow "<target> <by> <dmg> <kind> [<by>:<id>]": false for an id we applied already (a resend, a duplicate).
		bool FirstHit(const std::vector<std::string>& a_w)
		{
			if (a_w.size() < 5) {
				return true;  // (no id: an older game's blow)
			}
			const auto c = a_w[4].find(':');
			if (c == std::string::npos) {
				return true;
			}
			const auto by = static_cast<std::uint16_t>(std::strtoul(a_w[4].c_str(), nullptr, 10));
			const auto id = static_cast<std::uint32_t>(std::strtoul(a_w[4].c_str() + c + 1, nullptr, 10));
			return g_hitSeen.First(sk::net::delivery::EventKey(by, id));
		}
		struct Gain { Clock::time_point t; int skill; float xp; };
		std::deque<Gain>              g_gains;
		C::SkillSample                g_prev[18];
		bool                          g_prevOk = false;

		constexpr RE::ActorValue kSkillAv[18] = { RE::ActorValue::kOneHanded, RE::ActorValue::kTwoHanded, RE::ActorValue::kArchery, RE::ActorValue::kBlock,
			RE::ActorValue::kSmithing, RE::ActorValue::kHeavyArmor, RE::ActorValue::kLightArmor, RE::ActorValue::kPickpocket, RE::ActorValue::kLockpicking,
			RE::ActorValue::kSneak, RE::ActorValue::kAlchemy, RE::ActorValue::kSpeech, RE::ActorValue::kAlteration, RE::ActorValue::kConjuration,
			RE::ActorValue::kDestruction, RE::ActorValue::kIllusion, RE::ActorValue::kRestoration, RE::ActorValue::kEnchanting };
		constexpr const char* kSkillName[18] = { "OneHanded", "TwoHanded", "Archery", "Block", "Smithing", "HeavyArmor", "LightArmor", "Pickpocket", "Lockpicking",
			"Sneak", "Alchemy", "Speech", "Alteration", "Conjuration", "Destruction", "Illusion", "Restoration", "Enchanting" };

		std::string NameSuffix()
		{
			const char* n = std::getenv("SHIELDKIN_NAME");
			return n && *n ? std::string("-") + n : std::string();
		}

		float IniF(const char* a_key, float a_def)
		{
			char buf[32];
			GetPrivateProfileStringA("Party", a_key, "", buf, sizeof buf, kIni);
			return buf[0] ? static_cast<float>(std::atof(buf)) : a_def;
		}

		std::string RandomId()
		{
			std::random_device rd;
			std::mt19937_64    g((static_cast<std::uint64_t>(rd()) << 32) ^ rd() ^ static_cast<std::uint64_t>(std::time(nullptr)));
			return std::format("{:016x}", g());
		}

		void Hud(const std::string& a_text)
		{
			RE::SendHUDMessage::ShowHUDMessage(a_text.c_str());
		}

		std::string Who(std::uint16_t a_id)
		{
			return C::PlayerName(a_id, net::MyId(), net::MyName(), net::NameOf(a_id));   // (our own id is our own name: the same credit line in every game)
		}

		void SendIn(std::string_view a_ns, std::string_view a_name, const std::string& a_payload)
		{
			if (net::MyId() == 0) {
				return;
			}
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(a_ns), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}
		void Send(std::string_view a_name, const std::string& a_payload) { SendIn(C::kNs, a_name, a_payload); }
		void SendEcon(const C::Say& a_say) { SendIn(C::kEconNs, a_say.name, a_say.payload); }

		float Hp(RE::Actor* a) { return a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth); }
		float HpMax(RE::Actor* a) { return a->GetActorValueMax(RE::ActorValue::kHealth); }

		// --- inventory (the hooks of the give) ---------------------------------------------------------------------------

		int Available(std::uint32_t a_form)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(a_form);
			if (!p || !obj) {
				return 0;
			}
			auto inv = p->GetInventory([obj](RE::TESBoundObject& o) { return &o == obj; });
			const auto it = inv.find(obj);
			if (it == inv.end()) {
				return 0;
			}
			const auto& [count, entry] = it->second;
			if (!gates::Get().questGive && entry && entry->IsQuestObject()) {
				return 0;  // (QuestGive off: as before, a quest object is never ours to give)
			}
			// (QuestGive on: a quest object may be given to a party member: its aliases travel with it, AliasesOf; it can still never be
			// dropped, sold or stored by us: the engine blocks those and nothing here goes round it)
			return (std::max)(0, count - (entry && entry->IsWorn() ? 1 : 0));  // (a worn one stays)
		}

		// --- quest objects ------------------------------------------------------------------------------------------------

		RE::FormID LocalQuest(std::uint32_t a_server)
		{
			const auto l = quests::ToLocal(a_server);
			return l ? l : a_server;
		}

		bool IsQuestObjectAlias(RE::BGSBaseAlias* a_alias)
		{
			return a_alias && a_alias->GetTypeString() == "Ref" && a_alias->flags.any(RE::BGSBaseAlias::FLAGS::kQuestObject);
		}

		// The aliases of running quests that are quest-object aliases (the engine blocks drop and sell for what they hold) and hold an item of
		// this base RIGHT NOW. Read live each time: when a quest lets go of an item (the Golden Claw after MQ103) it is an ordinary item again
		// and has no claim. Quest ids as the server numbers them.
		std::vector<C::AliasRef> AliasesOf(std::uint32_t a_form)
		{
			std::vector<C::AliasRef> out;
			auto*                    dh = RE::TESDataHandler::GetSingleton();
			if (!dh) {
				return out;
			}
			for (auto* q : dh->GetFormArray<RE::TESQuest>()) {
				if (!q || !q->IsRunning()) {
					continue;
				}
				for (auto* al : q->aliases) {
					if (!IsQuestObjectAlias(al)) {
						continue;
					}
					auto* ref = static_cast<RE::BGSRefAlias*>(al)->GetReference();
					auto* base = ref ? ref->GetBaseObject() : nullptr;
					if (base && base->GetFormID() == a_form && out.size() < 8) {
						const auto sid = quests::ToServer(q->GetFormID());
						out.push_back({ sid ? sid : q->GetFormID(), al->aliasID });
					}
				}
			}
			return out;
		}

		struct Pickup { RE::NiPointer<RE::TESObjectREFR> ref; Clock::time_point due; int n{}; std::uint32_t form{}; };
		std::deque<Pickup> g_pickups;  // our copies of quest objects placed, their aliases filled, waiting to be picked up

		bool Busy()
		{
			auto* ui = RE::UI::GetSingleton();
			if (!ui || ui->GameIsPaused()) {
				return true;
			}
			for (auto name : { RE::DialogueMenu::MENU_NAME, RE::BarterMenu::MENU_NAME, RE::ContainerMenu::MENU_NAME, RE::GiftMenu::MENU_NAME, RE::InventoryMenu::MENU_NAME,
					 RE::MagicMenu::MENU_NAME, RE::MessageBoxMenu::MENU_NAME, RE::TrainingMenu::MENU_NAME, RE::CraftingMenu::MENU_NAME, RE::LockpickingMenu::MENU_NAME,
					 RE::BookMenu::MENU_NAME, RE::SleepWaitMenu::MENU_NAME, RE::MapMenu::MENU_NAME, RE::LoadingMenu::MENU_NAME, RE::FavoritesMenu::MENU_NAME }) {
				if (ui->IsMenuOpen(name)) {
					return true;
				}
			}
			return false;
		}

		void Remove(std::uint32_t a_form, int a_n)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(a_form); p && obj) {
				p->RemoveItem(obj, a_n, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
			}
		}

		// A quest object: our quest's alias must end up pointing at OUR copy of the item (or the turn-in breaks). Place the copy, fill the
		// aliases with it (only those that are still quest-object aliases of a running quest: read live), pick it up a moment later (a
		// picked-up reference keeps its alias). False when no alias is running here (nothing placed).
		bool PlaceForAliases(RE::PlayerCharacter* p, RE::TESBoundObject* obj, std::uint32_t a_form, const std::vector<C::AliasRef>& a_aliases)
		{
			std::vector<RE::BGSRefAlias*> targets;
			for (const auto& r : a_aliases) {
				auto* q = RE::TESForm::LookupByID<RE::TESQuest>(LocalQuest(r.quest));
				if (!q || !q->IsRunning()) {
					logger::info("coop: the claim {:08X}/{} is not a running quest here: an ordinary item", r.quest, r.alias);
					continue;
				}
				for (auto* al : q->aliases) {
					if (al && al->aliasID == r.alias && IsQuestObjectAlias(al)) {
						targets.push_back(static_cast<RE::BGSRefAlias*>(al));
					}
				}
			}
			if (targets.empty()) {
				return false;
			}
			auto ref = p->PlaceObjectAtMe(obj, false);
			if (!ref) {
				return false;
			}
			for (auto* t : targets) {
				t->ForceRefTo(ref.get());
			}
			g_pickups.push_back({ ref, Clock::now() + std::chrono::milliseconds(600), 1, a_form });
			logger::info("coop: {:08X} placed as our copy, {} quest aliases pointed at it, to be picked up", a_form, targets.size());
			return true;
		}

		void Add(std::uint32_t a_form, int a_n, const std::vector<C::AliasRef>& a_aliases)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(a_form); p && obj) {
				if (gates::Get().questGive && !a_aliases.empty() && a_n == 1 && PlaceForAliases(p, obj, a_form, a_aliases)) {
					return;
				}
				p->AddObjectToContainer(obj, nullptr, a_n, nullptr);
				if (a_form == 0x0000000F) {
					loot::NoteOther(a_n);  // (a party give or an escrow return of gold: not income, never docked)
				}
			} else {
				logger::warn("coop: asked to add {:08X} x{}: not a record in this load order (kept owed on the server)", a_form, a_n);
			}
		}

		void Load()
		{
			g_loaded = true;
			g_set.downed = GetPrivateProfileIntA("Party", "Downed", 1, kIni) != 0;
			g_set.reviveSecs = IniF("ReviveSecs", 3.0f);
			g_set.bleedSecs = IniF("BleedoutSecs", 45.0f);
			g_set.respawnSecs = IniF("RespawnSecs", 4.0f);
			g_set.reviveHealth = IniF("ReviveHealth", 40.0f) / 100.0f;
			char buf[16];
			GetPrivateProfileStringA("Party", "RespawnAt", "mate", buf, sizeof buf, kIni);
			// (mq-run round 110) mate: beside a standing party member at the server's checked spot (the default); door; leader
			g_set.respawnAt = std::string(buf) == "leader" ? "leader" : std::string(buf) == "door" ? "door" : "mate";
			g_set.hp = IniF("ScaleHealth", 0.6f);
			g_set.dmg = IniF("ScaleDamage", 0.1f);
			g_set.max = IniF("ScaleMax", 4.0f);
			g_set.xp = IniF("XpShare", 0.5f);
			g_set.gold = IniF("GoldShare", -1.0f);
			g_set.give = GetPrivateProfileIntA("Party", "Give", 1, kIni) != 0;
			g_set.killCredit = GetPrivateProfileIntA("Party", "KillCredit", 1, kIni) != 0;
			const std::string idFile = "Data/SKSE/Plugins/ShieldKin-coop-id" + NameSuffix() + ".txt";
			{
				std::ifstream f(idFile);
				std::getline(f, g_pid);
				if (g_pid.size() < 8) {
					g_pid = RandomId();
					std::ofstream o(idFile);
					o << g_pid << '\n';
				}
			}
			C::Transfers::Hooks hooks;
			hooks.count = Available;
			hooks.remove = Remove;
			hooks.add = Add;
			if (gates::Get().questGive) {
				hooks.busy = Busy;
			}
			g_xfer = std::make_unique<C::Transfers>(g_pid, hooks);
			logger::info("coop: downed {}, revive {} s, bleedout {} s, respawn {} s at {} ({}% health); scale health +{}, damage +{} per extra player (max x{}); xp share {}; give {}; kill credit {}; pid {}",
				g_set.downed, g_set.reviveSecs, g_set.bleedSecs, g_set.respawnSecs, g_set.respawnAt, g_set.reviveHealth * 100.0f, g_set.hp, g_set.dmg, g_set.max, g_set.xp, g_set.give,
				g_set.killCredit, g_pid);
		}

		std::string ConfigText()
		{
			return std::format("downed={} revive={} bleed={} respawn={} revhp={} at={} hp={} dmg={} max={} xp={} give={}{}", g_set.downed ? 1 : 0, g_set.reviveSecs, g_set.bleedSecs,
				g_set.respawnSecs, g_set.reviveHealth, g_set.respawnAt, g_set.hp, g_set.dmg, g_set.max, g_set.xp, g_set.give ? 1 : 0, g_set.gold >= 0.0f ? std::format(" gold={}", g_set.gold) : std::string());
		}

		// (r966, NoHostWords) The server's party settings (`shieldkin.coop settings key=value ...`, server coop.rs Settings::text), said once a
		// session: the ones this game uses itself (the downed state, the timers it shows, the health a player gets up with).
		void TakeSettings(const std::string& a_text)
		{
			for (const auto& kv : C::Words(a_text)) {
				const auto eq = kv.find('=');
				if (eq == std::string::npos) {
					continue;
				}
				const auto  k = kv.substr(0, eq), v = kv.substr(eq + 1);
				const float f = static_cast<float>(std::atof(v.c_str()));
				if (k == "downed") g_set.downed = f != 0.0f;
				else if (k == "revive") g_set.reviveSecs = f;
				else if (k == "bleed") g_set.bleedSecs = f;
				else if (k == "respawn") g_set.respawnSecs = f;
				else if (k == "revhp") g_set.reviveHealth = f;
				else if (k == "at") g_set.respawnAt = v;
				else if (k == "hp") g_set.hp = f;
				else if (k == "dmg") g_set.dmg = f;
				else if (k == "max") g_set.max = f;
				else if (k == "xp") g_set.xp = f;
				else if (k == "gold") g_set.gold = f;
			}
			logger::info("coop: the party's settings, from the server: {}", ConfigText());
		}

		// --- the save (an SKSE co-save): what this game has applied of the economy's gives lives with its inventory -------

		void OnRevert(SKSE::SerializationInterface*)
		{
			std::scoped_lock l(g_lock);
			g_pendingApplied = std::set<std::string>{};  // a new game or a load starts from nothing; the load callback fills it
			grants::Revert();
			loadouts::Revert();
			questcarry::Revert();
		}

		void OnSave(SKSE::SerializationInterface* a_intfc)
		{
			grants::Save(a_intfc);  // (the story grants this save holds)
			questcarry::Save(a_intfc);  // (the campaign tags of the quest items it holds)
			loadouts::Save(a_intfc);
			if (!g_xfer) {
				return;
			}
			std::string blob;
			for (const auto& t : g_xfer->Applied()) {
				blob += t + '\n';
			}
			a_intfc->WriteRecord(kApplied, 1, blob.data(), static_cast<std::uint32_t>(blob.size()));
		}

		void OnLoad(SKSE::SerializationInterface* a_intfc)
		{
			std::set<std::string> applied;
			std::uint32_t         type = 0, version = 0, length = 0;
			while (a_intfc->GetNextRecordInfo(type, version, length)) {
				if (type == loadouts::kRecordType) {
					loadouts::Load(a_intfc, length);
				} else if (type == grants::kRecordType) {
					grants::Load(a_intfc, type, length);
				} else if (type == questcarry::kRecordType) {
					questcarry::Load(a_intfc, length);
				} else if (type == kApplied && length < (1u << 24)) {
					std::string blob(length, '\0');
					a_intfc->ReadRecordData(blob.data(), length);
					std::istringstream in(blob);
					for (std::string l; std::getline(in, l);) {
						if (!l.empty()) {
							applied.insert(l);
						}
					}
				}
			}
			std::scoped_lock l(g_lock);
			g_pendingApplied = std::move(applied);
		}

		// --- skills: what the last kill earned -------------------------------------------------------------------------------

		RE::PlayerCharacter::PlayerSkills* Skills(RE::PlayerCharacter* p)
		{
			return REL::Module::IsVR() ? p->GetVRInfoRuntimeData()->skills : p->GetInfoRuntimeData().skills;
		}

		void SampleSkills(RE::PlayerCharacter* p, Clock::time_point a_now)
		{
			auto* sk = Skills(p);
			if (!sk || !sk->data) {
				return;
			}
			for (int i = 0; i < 18; ++i) {
				const auto& d = sk->data->skills[i];
				const C::SkillSample cur{ d.level, d.xp, d.levelThreshold };
				if (g_prevOk) {
					if (const float g = C::XpGain(g_prev[i], cur); g > 0.0f) {
						g_gains.push_back({ a_now, i, g });
					}
				}
				g_prev[i] = cur;
			}
			g_prevOk = true;
			while (!g_gains.empty() && a_now - g_gains.front().t > std::chrono::seconds(30)) {
				g_gains.pop_front();
			}
		}

		// the skill that earned most in the last few seconds, and how much
		std::pair<int, float> BestGain(Clock::time_point a_now)
		{
			float sum[18]{};
			for (const auto& g : g_gains) {
				if (a_now - g.t <= std::chrono::seconds(8)) {
					sum[g.skill] += g.xp;
				}
			}
			int best = -1;
			for (int i = 0; i < 18; ++i) {
				if (sum[i] > 0.0f && (best < 0 || sum[i] > sum[best])) {
					best = i;
				}
			}
			return { best, best < 0 ? 0.0f : sum[best] };
		}

		// --- deaths ---------------------------------------------------------------------------------------------------

		struct DeathSink final : RE::BSTEventSink<RE::TESDeathEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESDeathEvent* a_e, RE::BSTEventSource<RE::TESDeathEvent>*) override
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (!a_e || !a_e->dead || !a_e->actorDying || !player || net::MyId() == 0 || !g_set.killCredit) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* victim = a_e->actorDying ? a_e->actorDying->As<RE::Actor>() : nullptr;
				auto* killer = a_e->actorKiller ? a_e->actorKiller->As<RE::Actor>() : nullptr;
				if (!victim || victim == player || avatars::IsBody(victim) || victim->IsPlayerTeammate()) {
					return RE::BSEventNotifyControl::kContinue;
				}
				// the killer may be ours, or an NPC / a script / the world (no killer at all): then the players who hurt the foe lately
				// are credited (a dragon the guards finish off is still the party's kill)
				const bool killerOurs = killer && (killer == player || killer->IsSummonedByPlayer() || killer->IsPlayerTeammate() ||
				                                   (killer->GetCommandingActor().get() == player));
				const bool foe = victim->IsHostileToActor(player) || victim->IsInCombat();
				bool       recent;
				{
					std::scoped_lock l(g_lock);
					recent = g_damaged.Recent(victim->GetFormID(), NowSecs());
				}
				if (!C::CreditsUs(killerOurs, recent, foe)) {
					if (foe) {
						logger::info("coop: death of {} ({:08X}) not ours: killer {} ({:08X}), and no blow of ours in the last {:.0f} s", victim->GetName(), victim->GetFormID(),
							killer ? killer->GetName() : "none", killer ? killer->GetFormID() : 0u, C::kAssistWindow);
					}
					return RE::BSEventNotifyControl::kContinue;
				}
				if (!killerOurs) {
					logger::info("coop: {} ({:08X}) died to {} ({:08X}) after our blow: credited to us (assist)", victim->GetName(), victim->GetFormID(),
						killer ? killer->GetName() : "none", killer ? killer->GetFormID() : 0u);
				}
				std::scoped_lock l(g_lock);
				if (g_applying.erase(victim->GetFormID()) > 0) {
					logger::info("coop: death event for {} ({:08X}): killer {} ({:08X})", victim->GetName(), victim->GetFormID(), killer ? killer->GetName() : "none", killer ? killer->GetFormID() : 0u);
					return RE::BSEventNotifyControl::kContinue;  // we killed it on the party's behalf: already told
				}
				auto* base = victim->GetActorBase();
				// the id the other games know it by: its form id, or the NetId of a runtime actor (a DM summon, a battle)
				const RE::FormID wire = victim->GetFormID() < 0xFF000000u ? victim->GetFormID() : (gates::Get().netIds ? spawns::AnyNetId(victim) : 0u);
				if (wire) {
					g_deaths.push_back({ wire, base ? base->GetFormID() : 0u, static_cast<int>(victim->GetLevel()), story::IsQuestActor(victim->GetFormID()) });
				}
				logger::info("coop: our kill of {} ({:08X}, wire id {:08X})", victim->GetName(), victim->GetFormID(), wire);
				++g_kills;
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		DeathSink g_deathSink;

		// A relayed blow is a rule of the fight, not of the town (m9k2, Solitude: guards and inn patrons fought, bounties, the Winking
		// Skeever hostile): only a foe of the party is ever struck in the other games. Hostile to the player, not a party member or a
		// body, and not a citizen: anyone with a crime faction (a guard, a townsperson, a patron) is neutral ground even when a
		// crime has made them hostile, because the crime belongs to the game where the blow was struck, never to a copy of it here.
		// (round 424, ServerFightWord) `a_striker`: whose blow it is (ours, or the mate's whose relayed blow we apply). Where the server's
		// fight between that NPC and the striker exists the blow is accepted, on every game, the owner's copy and a replica alike
		// (FightWord.h BlowAccepted): this engine's own view of its copy never refuses the server's fight.
		bool IsPartyFoe(RE::Actor* a, RE::PlayerCharacter* p, std::uint16_t a_striker = 0)
		{
			// (or a foe the server fights the party with: its puppet's own hostility is not the word, fights::Fighting)
			// (round 87, OwnFightStop: nor a story NPC whose hostility is this engine's alone; leg 11's Paarthurnax, at peace in every other game)
			// (round 104, [Experimental] HitPartyWord) the party's word, as the eyes, the senses and the Guardian have it: a foe the server
			// fights is told whatever its crime faction (mqrun-05-mq105's Hunter 0010190C, unkillable on every screen)
			if (!a || !p || a == p || a->IsDead() || avatars::IsBody(a) || a->IsPlayerTeammate()) {
				return false;
			}
			const bool hitWord = gates::Get().hitPartyWord;
			const auto striker = a_striker ? a_striker : net::MyId();
			if (fightword::BlowAccepted(gates::Get().serverFightWord, fights::With(a->GetFormID(), striker), false)) {
				return true;
			}
			return sk::net::coop::HitSyncFoe(hitWord, fights::Fighting(a->GetFormID()), a->IsHostileToActor(p), a->GetCrimeFaction() != nullptr,
				statepipe::OwnFightOnly(a), hitWord && statepipe::PartyFoe(a));
		}

		RE::FormID WireId(RE::Actor* a)
		{
			return a->GetFormID() < 0xFF000000u ? a->GetFormID() : (gates::Get().netIds ? spawns::AnyNetId(a) : 0u);  // (ours, or a replica of another game's spawn)
		}

		// A hit by our player on an actor the other games have too (a load-order actor, or one with a NetId): note it; the frame
		// after, the health it lost is what we tell the server (the engine did the sum, with our weapon, skills and perks).
		void NoteHit(RE::Actor* a_target, char a_kind, float a_base, std::uint8_t a_flags, RE::FormID a_src = 0, float a_power = 0.0f)
		{
			const auto wire = WireId(a_target);
			if (!wire || net::MyId() == 0 || net::PlayerCount() < 2) {
				return;
			}
			std::scoped_lock l(g_lock);
			g_pendingHits[a_target->GetFormID()] = { wire, a_kind, a_base, a_flags, Clock::now(), a_src, a_power };
		}

		struct HitSink final : RE::BSTEventSink<RE::TESHitEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESHitEvent* a_e, RE::BSTEventSource<RE::TESHitEvent>*) override
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (!a_e || !player || net::MyId() == 0 || !a_e->cause || a_e->cause.get() != player || !a_e->target) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* target = a_e->target->As<RE::Actor>();
				if (!target || target == player || avatars::IsBody(target) || target->IsPlayerTeammate()) {
					return RE::BSEventNotifyControl::kContinue;
				}
				{  // (always, not only with HitSync: the death sink credits the players who hurt a foe that something else finished)
					std::scoped_lock l(g_lock);
					g_damaged.Note(target->GetFormID(), NowSecs());
					if (++g_damagedNotes % 256 == 0) {
						g_damaged.Sweep(NowSecs());
					}
				}
				if (gates::Get().grudges && IsPartyFoe(target, player)) {
					grudges::OnOurBlow(target, a_e);  // (the foe's own record of this fight: what it was hit with)
				}
				if (!gates::Get().hitSync) {
					return RE::BSEventNotifyControl::kContinue;
				}
				const bool partyFoe = IsPartyFoe(target, player);
				// (mq-run round 371, [Experimental] CrimeBlowTold) a blow on a puppet the server streams (npcs::IsServerDriven: a guard of the
				// exterior stream, not the region sim's) that is no foe of the party is told too, without the foe flag: the server's crime
				// judge reads it (main.rs `judge_blow`, AI.md 19.4/19.5) and its hit check refuses the relay (a neutral's). Without it the
				// blow never left this game: riften-guard-assault-server-fight (batch-1205-1805/23c61a1d), four swings on Riften Guard
				// 0010DE2A, this engine's own bounty 40, and no `crime:` line for it at the server
				const bool crimeTold = gates::Get().crimeBlowTold && npcs::IsServerDriven(target);
				if (!partyFoe && !sim::Drives(target->GetFormID()) && !crimeTold) {  // (a game's own patron or story NPC: the blow stays in this game, with its crime)
					return RE::BSEventNotifyControl::kContinue;
				}
				// (mq-run round 141) a blow on an NPC the server's sim drives that is no foe of the party is still told, without the foe
				// flag: the server's word that our engine struck it (SK_BLOW_SEEN: simhost.rs `blow_seen` applies our player's held swing
				// at it), never relayed to the others (main.rs `on_hit`: evidence only). Without it every swing at Orgnar in melee-orgnar
				// (batch-1130-1418) waited for a strike no game ever sent and was dropped: no hit on any screen

				char          kind = 'u';
				float         base = 0.0f;
				// (r887) what struck, for the server's damage (main.rs `server_damage`: the hand's weapon, the spell): the server's load order
				const RE::FormID srcId = a_e->source ? quests::ToServer(a_e->source) : 0u;
				if (auto* src = a_e->source ? RE::TESForm::LookupByID(a_e->source) : nullptr) {
					if (auto* w = src->As<RE::TESObjectWEAP>()) {
						kind = w->IsBow() || w->IsCrossbow() ? 'r' : 'm';
						base = static_cast<float>(w->GetAttackDamage());
					} else if (src->As<RE::SpellItem>() || src->As<RE::EnchantmentItem>()) {
						kind = 's';
					}
				}
				if (a_e->projectile && kind == 'm') {
					kind = 'r';
				}
				std::uint8_t flags = 0;
				using F = RE::TESHitEvent::Flag;
				if (a_e->flags.any(F::kPowerAttack)) flags |= 1;
				if (a_e->flags.any(F::kSneakAttack)) flags |= 2;
				if (a_e->flags.any(F::kBashAttack)) flags |= 4;
				if (partyFoe) {
					flags |= 8;  // the target was a foe of the party when struck (the server refuses a blow without it)
				}
				// (r891, [Experimental] HitDrawPower) an arrow's draw: the projectile's power (the engine's +0x3CE8A0 of the draw time, 0.35..1),
				// the input the server's arrow damage takes (main.rs server_damage: `p=`, COMBAT.md "Arrows"); 0 when the arrow is gone
				float power = 0.0f;
				if (kind == 'r' && a_e->projectile && gates::Get().hitDrawPower) {
					if (auto* pr = RE::TESForm::LookupByID<RE::Projectile>(a_e->projectile)) {
						const float p = pr->GetProjectileRuntimeData().power;
						if (p > 0.0f && p <= 1.0f) {
							power = p;
						}
					}
				}
				NoteHit(target, kind, base, flags, srcId, power);
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		HitSink g_hitSink;

		// --- input ---------------------------------------------------------------------------------------------------

		bool MenuOpen()
		{
			auto* ui = RE::UI::GetSingleton();
			return !ui || ui->GameIsPaused() || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME);
		}

		// --- engine commands (the fade of a respawn) ------------------------------------------------------------------

		void Queue(std::string a_native, std::uint32_t a_target, std::vector<sk::net::CmdArg> a_args)
		{
			sk::net::EngineCmd c;
			c.native = std::move(a_native), c.target = a_target, c.args = std::move(a_args);
			quests::OnCommand(std::move(c));
		}
		sk::net::CmdArg BoolArg(bool a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kBool, a.i = a_v;
			return a;
		}
		sk::net::CmdArg FormArg(std::uint32_t a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kForm, a.form = a_v;
			return a;
		}
		sk::net::CmdArg FloatArg(float a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kFloat, a.f = a_v;
			return a;
		}
		void Fade(bool a_out)
		{
			Queue(a_out && REL::Module::IsVR() ? "Game.FadeOutGameRemain" : "Game.FadeOutGame", 0, { BoolArg(a_out), BoolArg(true), FloatArg(0.0f), FloatArg(0.5f) });
		}

		// --- the server's events -----------------------------------------------------------------------------------------

		void RestoreHealth(RE::PlayerCharacter* p, float a_frac)
		{
			const float hmax = HpMax(p), want = hmax * a_frac, hp = Hp(p);
			if (hmax > 0.0f && hp < want) {
				p->AsActorValueOwner()->RestoreActorValue(RE::ActorValue::kHealth, want - hp);
			}
		}

		void OnKilled(const C::Killed& k, RE::PlayerCharacter* p)
		{
			const bool mine = k.by == net::MyId();
			npcs::ServerKilled(k.victim);  // (r967: before our own kill of its copy below)
			{
				std::scoped_lock l(g_lock);
				++g_partyKills;
			}
			if (!mine) {
				if (k.share > 0 && k.skill != "-") {
					for (int i = 0; i < 18; ++i) {
						if (k.skill == kSkillName[i]) {
							p->AddSkillExperience(kSkillAv[i], static_cast<float>(k.share));
							break;
						}
					}
				}
				// the foe, if it is here and not dead, dies by our player's hand: its quests and our kill counts follow
				auto* a = spawns::Body(k.victim);
				if (!a) {
					unresolved::Ref("coop killed", k.victim, unresolved::kAnyActor, "over: its death comes as `state set death`", true);
				}
				if (a && !a->IsDead() && a->IsHostileToActor(p)) {
					{
						std::scoped_lock l(g_lock);
						g_applying.insert(a->GetFormID());
					}
					a->KillImpl(p, 0.0f, true, false);
					FinishFlightDeath(a, "the party's kill");
					logger::info("coop: {} ({:08X}) killed here by our player's hand for the party; dead now: {}", a->GetName(), a->GetFormID(), a->IsDead());
				} else {
					logger::info("coop: the foe {:08X} is {} here", k.victim, a ? (a->IsDead() ? "dead already" : "not hostile") : "not loaded");
				}
				if (k.quest) {
					Hud(std::format("{} killed a quest target", Who(k.by)));
				}
			}
			logger::info("coop: {} killed {:08X} (base {:08X}, level {}{}), xp share {} {}", Who(k.by), k.victim, k.base, k.level, k.quest ? ", quest target" : "", k.share, k.skill);
		}

		// (mq-run round 110) the server's spot beside a standing mate, checked on its navmesh (server respawnspot.rs): in our space a move to
		// it; in another, a MoveTo by the load door it named there (a load door is persistent), offset to the spot. Only the placement: the
		// respawn and the party gate's move (round 445) each say their own line and give (or not) their own health. false: no such door here.
		bool PlaceAtSpot(const C::Respawn& r, RE::PlayerCharacter* p)
		{
			const RE::NiPoint3 to{ r.x, r.y, r.z + 20.0f };
			if (r.space == replica::SpaceOf(p)) {
				p->SetPosition(to, true);
				return true;
			}
			if (auto* door = r.via ? RE::TESForm::LookupByID<RE::TESObjectREFR>(r.via) : nullptr) {
				const auto d = door->GetPosition();
				Fade(true);
				Queue("ObjectReference.MoveTo", 0x14, { FormArg(r.via), FloatArg(to.x - d.x), FloatArg(to.y - d.y), FloatArg(to.z - d.z), BoolArg(false) });
				Fade(false);
				return true;
			}
			logger::warn("coop: spot in {:08X} by door {:08X}: no such door here; left where we are", r.space, r.via);
			return false;
		}

		// (mq-run round 445, GateGuide.h) the party gate's hold as the server last told it, and what we showed of it
		namespace gg = shieldkin::gateguide;
		std::optional<gg::Gate> g_gate;  // (r487) the hold on the screen now (the board's pick), for the marker and the eyes file
		gg::View                g_gateView;
		gg::Board               g_gates;  // (r487) every hold the server told us of, one slot per box (GateGuide.h Board)

		double GateSecs(Clock::time_point a_t)
		{
			static const auto origin = Clock::now();
			return std::chrono::duration<double>(a_t - origin).count();
		}

		// Every hold decided, the most urgent one on the screen: shown when it takes the screen, on a change of its role, and again every
		// kShowEveryS while it lasts (the HUD's own message line: no input or view is blocked).
		void GateShow(RE::PlayerCharacter* p, Clock::time_point a_now)
		{
			if (g_gates.Empty() || !gates::Get().gateGuide) {
				return;
			}
			gg::Me me{ net::MyId(), p ? replica::SpaceOf(p) : 0u };
			if (p) {
				const auto at = p->GetPosition();
				me.x = at.x, me.y = at.y, me.z = at.z;
				me.heading = p->data.angle.z * 180.0f / 3.14159265f;  // (the body's facing, 0 = north: flat and VR alike)
			}
			auto s = g_gates.Step(GateSecs(a_now), me, [](std::uint16_t a_id) { return Who(a_id); }, gates::Get().gateHereByRole);  // (r832)
			if (s.show && s.gate) {
				if (!s.view.line.empty()) {
					Hud(s.view.line);
				}
				logger::info("coop: party gate {:08X} {}: {}", s.gate->volume, s.gate->phase, s.view.line.empty() ? "(cleared)" : s.view.line);
			}
			const bool live = s.gate && s.view.role != gg::Role::kClear && s.view.role != gg::Role::kNone;
			g_gate = live ? std::move(s.gate) : std::nullopt;
			g_gateView = live ? std::move(s.view) : gg::View{};
		}

		// (mq-run round 448, GateGuide.h "the marker") the beams of light this game shows for the hold: the engine's temporary effect
		// (BSTempEffectParticle, the cell's own 3D: no reference, no form, nothing the save keeps past its few seconds of life), held by a
		// strong pointer so a field write can renew or end it. Main thread only.
		struct Beam
		{
			gg::Held                                   held;
			RE::NiPointer<RE::BSTempEffectParticle>     fx;
			Clock::time_point                          at;  // spawned or renewed
		};
		std::vector<Beam>  g_beams;
		std::uint32_t      g_beamBox = 0;
		Clock::time_point  g_beamFailAt{}, g_spawnWindow{};
		int                g_spawnsInWindow = 0;

		// (round 475, round 470 finding 2: a waiting game never put a beam on the awaited and said nothing) why a beam is not where it is
		// wanted, logged once per change (key: the mate, 0 = the box), and where each mate's body was last seen in our cell (the fallback)
		std::map<std::uint16_t, std::string> g_beamWhy;
		struct Seen
		{
			std::uint32_t cell{};
			float         x{}, y{}, z{};
		};
		std::map<std::uint16_t, Seen> g_mateSeen;

		void BeamWhy(std::uint16_t a_key, std::string a_why)
		{
			auto& was = g_beamWhy[a_key];
			if (was != a_why) {
				if (!a_why.empty()) {
					logger::info("coop: party gate {:08X} marker: {}: {}", g_gate ? g_gate->volume : g_beamBox, a_key ? "on " + Who(a_key) : std::string("box"), a_why);
				}
				was = std::move(a_why);
			}
		}

		std::string BeamName(const gg::Mark& a_m)
		{
			return a_m.on == gg::On::kBox ? std::string("box") : std::format("on {}", Who(a_m.mate));
		}

		// Every beam goes now (a field write: the engine drops each on its next update). The end, the gate off, a load, a save.
		void BeamsClear(const char* a_why)
		{
			if (g_beams.empty()) {
				return;
			}
			for (auto& b : g_beams) {
				if (b.fx) {
					b.fx->lifetime = 0.0f;
				}
			}
			logger::info("coop: party gate {:08X} marker: cleared ({}, {} beams)", g_beamBox, a_why, g_beams.size());
			g_beams.clear();
		}

		// Per frame: the beams the hold asks for (gg::Marks, from the same view as the text), spawned, renewed or expired (gg::Plan).
		void GateMark(RE::PlayerCharacter* p, Clock::time_point a_now)
		{
			std::vector<gg::Want> want;
			auto*                 cell = p ? p->GetParentCell() : nullptr;
			const bool hold = p && g_gate && gates::Get().gateGuide && gates::Get().gateMarker;
			if (hold && !cell) {
				BeamWhy(0, "no beam: we are in no cell (a load)");
			}
			if (hold && cell) {
				const std::uint64_t here = cell->GetFormID();
				const auto&         v = g_gateView;
				if ((v.role == gg::Role::kAwaited || v.role == gg::Role::kStuck) && !v.target) {
					BeamWhy(0, std::format("no beam: the box is in space {:X}, we are in {:X} (the text says go to them)", g_gate->space, replica::SpaceOf(p)));
				} else if (g_down && v.role != gg::Role::kNone) {
					BeamWhy(0, "no beam: we are down (the party raises us first)");
				} else {
					BeamWhy(0, "");
				}
				bool boxWanted = false;
				for (auto m : gg::Marks(g_gate, g_gateView, g_down)) {
					std::uint64_t anchor = here;
					if (m.on == gg::On::kMate) {
						auto*       body = avatars::BodyOf(m.mate);
						// (r487, build 395 host DB8FB) in an exterior a mate a few metres away across a cell line is in sight: the same
						// worldspace counts as here (GateGuide.h SameArea), not only the same cell
						const auto* bc = body ? body->GetParentCell() : nullptr;
						const auto* bw = body ? body->GetWorldspace() : nullptr;
						const auto* pw = p->GetWorldspace();
						const bool  inArea = bc && gg::SameArea(bc->GetFormID(), cell->GetFormID(), bc->IsExteriorCell(), cell->IsExteriorCell(),
							bw ? bw->GetFormID() : 0u, pw ? pw->GetFormID() : 0u);
						std::string why = !body ? "not loaded here" : !body->Is3DLoaded() ? "no 3D yet" : !inArea ? "in another cell" : "";
						if (why.empty()) {
							const auto at = body->GetPosition();
							m.x = at.x, m.y = at.y, m.z = at.z;
							anchor = (here << 32) | body->GetFormID();
							g_mateSeen[m.mate] = { cell->GetFormID(), at.x, at.y, at.z };
							BeamWhy(m.mate, "");
						} else if (auto it = g_mateSeen.find(m.mate); it != g_mateSeen.end() && it->second.cell == cell->GetFormID()) {
							// (round 475) where we last saw them in this cell: a fixed beam there (anchor: the cell and the mate)
							m.x = it->second.x, m.y = it->second.y, m.z = it->second.z;
							anchor = (here << 32) | 0x80000000ull | m.mate;
							BeamWhy(m.mate, std::format("{}: beam at the last seen place ({:.0f},{:.0f},{:.0f})", why, m.x, m.y, m.z));
						} else if (g_gate->space == replica::SpaceOf(p) && g_gate->space != 0) {
							// (round 475) never seen here: the box itself (the place they must come to; one beam for every such mate)
							BeamWhy(m.mate, std::format("{}, never seen in this cell: the beam on the box instead", why));
							m = { gg::On::kBox, 0, g_gate->x, g_gate->y, g_gate->z };
						} else {
							anchor = 0;
							BeamWhy(m.mate, std::format("{}, never seen in this cell, the box not in our space: no beam (the text names them)", why));
						}
					}
					if (m.on == gg::On::kBox) {
						if (boxWanted) {
							continue;
						}
						boxWanted = true;
					}
					want.push_back({ m, anchor });
				}
			} else if (!g_gate) {
				g_beamWhy.clear();
				g_mateSeen.clear();  // (a later hold never borrows this one's last-seen places)
			}
			if (want.empty() && g_beams.empty()) {
				return;
			}
			std::vector<gg::Held> held;
			held.reserve(g_beams.size());
			for (auto& b : g_beams) {
				b.held.age = std::chrono::duration<double>(a_now - b.at).count();
				const auto* fx = b.fx.get();
				b.held.alive = fx && fx->age < fx->lifetime;  // (a cell left or unloaded changes the anchor: placed again there)
				held.push_back(b.held);
			}
			const auto plan = gg::Plan(held, want);
			if (plan.empty()) {
				return;
			}
			std::vector<bool> gone(g_beams.size(), false);
			std::vector<Beam> born;
			for (const auto& s : plan) {
				if (s.act == gg::Act::kExpire) {
					auto& b = g_beams[s.held];
					if (b.fx) {
						b.fx->lifetime = 0.0f;
					}
					gone[s.held] = true;
					logger::info("coop: party gate {:08X} marker: {} expired ({})", g_beamBox, BeamName(b.held.mark), !b.held.alive ? "the engine dropped it" : want.empty() ? "the hold is over here" : "moved");
				} else if (s.act == gg::Act::kRenew) {
					auto& b = g_beams[s.held];
					b.fx->age = 0.0f;
					b.at = a_now;
				} else if (cell && a_now >= g_beamFailAt) {
					// (a runaway guard: a hold asks for at most a few beams a second; more means the engine is not keeping them)
					if (a_now - g_spawnWindow >= std::chrono::seconds(2)) {
						g_spawnWindow = a_now, g_spawnsInWindow = 0;
					}
					if (++g_spawnsInWindow > 8) {
						g_beamFailAt = a_now + std::chrono::seconds(10);
						logger::warn("coop: party gate {:08X} marker: more than 8 beams in 2 s; none for 10 s", g_beamBox);
						continue;
					}
					const auto&  w = want[s.held];
					RE::NiPoint3 rot{}, at{ w.mark.x, w.mark.y, w.mark.z };
					auto*        fx = RE::BSTempEffectParticle::Spawn(cell, static_cast<float>(gg::kMarkLifeS), gg::kBeamModel, rot, at,
								   w.mark.on == gg::On::kBox ? gg::kBoxScale : gg::kMateScale, 0, nullptr);
					if (!fx) {
						g_beamFailAt = a_now + std::chrono::seconds(10);
						logger::warn("coop: party gate {:08X} marker: the engine made no beam ({}); trying again in 10 s", g_gate ? g_gate->volume : 0u, gg::kBeamModel);
						continue;
					}
					g_beamBox = g_gate ? g_gate->volume : g_beamBox;
					born.push_back({ { w.mark, w.anchor, 0.0, true }, RE::NiPointer<RE::BSTempEffectParticle>(fx), a_now });
					if (w.mark.on == gg::On::kBox) {
						logger::info("coop: party gate {:08X} marker: box at ({:.0f},{:.0f},{:.0f}), the hold's centre ({:.0f},{:.0f},{:.0f})", g_beamBox, at.x, at.y, at.z,
							g_gate ? g_gate->x : 0.0f, g_gate ? g_gate->y : 0.0f, g_gate ? g_gate->z : 0.0f);
					} else {
						logger::info("coop: party gate {:08X} marker: {} at ({:.0f},{:.0f},{:.0f})", g_beamBox, BeamName(w.mark), at.x, at.y, at.z);
					}
				}
			}
			std::vector<Beam> keep;
			for (std::size_t i = 0; i < g_beams.size(); ++i) {
				if (!gone[i]) {
					keep.push_back(std::move(g_beams[i]));
				}
			}
			for (auto& b : born) {
				keep.push_back(std::move(b));
			}
			g_beams = std::move(keep);
			if (g_beams.empty() && want.empty()) {
				logger::info("coop: party gate {:08X} marker: cleared (the hold is over here)", g_beamBox);
			}
		}

		// The eyes' `marker` (the gym's check, GateGuide.h): what the engine holds now, not what was wanted.
		std::string BeamsJson()
		{
			if (g_beams.empty()) {
				return "null";
			}
			std::string mates;
			const Beam* box = nullptr;
			for (const auto& b : g_beams) {
				if (b.held.mark.on == gg::On::kBox) {
					box = &b;
				} else {
					mates += std::format("{}{}", mates.empty() ? "" : ",", b.held.mark.mate);
				}
			}
			return std::format("{{\"box\":\"{:08X}\",\"n\":{},\"on\":\"{}\",\"x\":{:.0f},\"y\":{:.0f},\"z\":{:.0f},\"mates\":[{}]}}", g_beamBox, g_beams.size(), box ? "box" : "mates",
				box ? box->held.mark.x : 0.0f, box ? box->held.mark.y : 0.0f, box ? box->held.mark.z : 0.0f, mates);
		}

		void DoRespawn(const C::Respawn& r, RE::PlayerCharacter* p)
		{
			g_down = false;
			RestoreHealth(p, r.hp);
			if (r.kind == "door") {
				Hud("You respawn at the party's last door");
				doors::GoTo(r.via, r.form);
			} else if (r.kind == "player") {
				auto* body = avatars::BodyOf(static_cast<std::uint16_t>(r.form));
				if (body && replica::SpaceOf(body) == replica::SpaceOf(p)) {
					Hud(std::format("You respawn beside {}", Who(static_cast<std::uint16_t>(r.form))));
					p->SetPosition(body->GetPosition() + RE::NiPoint3(70.0f, 0.0f, 0.0f), true);
				} else {
					Hud("You get up (the leader is elsewhere)");
				}
			} else if (r.kind == "spot") {
				Hud(PlaceAtSpot(r, p) ? std::format("You get up beside {}", Who(static_cast<std::uint16_t>(r.form))) : std::string("You get up"));
				logger::info("coop: respawn spot beside {} in {:08X} at ({:.0f},{:.0f},{:.0f}) by {:08X}", Who(static_cast<std::uint16_t>(r.form)), r.space, r.x, r.y, r.z, r.via);
			} else {
				Hud("You get up");
			}
			logger::info("coop: respawn {} {:08X} {:08X}", r.kind, r.form, r.via);
		}

		void Handle(const sk::net::ModEvent& m, RE::PlayerCharacter* p)
		{
			if (m.ns == C::kEconNs) {
				if (g_xfer) {
					std::string note;
					for (const auto& say : g_xfer->OnServer(m.name, m.payload, &note)) {
						SendEcon(say);
					}
					if (!note.empty()) {
						Hud(note);
					}
					logger::info("coop: econ {} {}", m.name, m.payload);
				}
				return;
			}
			const auto w = C::Words(m.payload);
			if (unresolved::CoopMisshapen(m.name, w.size())) {
				unresolved::Payload("coop " + m.name, m.payload);
			}
			if (m.name == "down" && w.size() >= 2) {
				const auto id = static_cast<std::uint16_t>(std::atoi(w[0].c_str()));
				logger::info("coop: {} is down", Who(id));
				if (id != net::MyId()) {
					std::scoped_lock l(g_lock);
					g_mates[id] = Clock::now();
					Hud(std::format("{} is down! Hold Activate beside them to raise them.", Who(id)));
				}
			} else if (m.name == "reviving" && w.size() == 3) {
				const auto target = static_cast<std::uint16_t>(std::atoi(w[0].c_str()));
				const auto by = static_cast<std::uint16_t>(std::atoi(w[1].c_str()));
				const int  pct = static_cast<int>(std::atof(w[2].c_str()) * 100.0);
				logger::info("coop: reviving {} by {}: {}%", Who(target), Who(by), pct);
				if (Clock::now() - g_lastReviveHud > std::chrono::milliseconds(900)) {
					g_lastReviveHud = Clock::now();
					Hud(target == net::MyId() ? std::format("{} is raising you: {}%", Who(by), pct) : std::format("Raising {}: {}%", Who(target), pct));
				}
			} else if (m.name == "up" && w.size() == 3) {
				const auto id = static_cast<std::uint16_t>(std::atoi(w[0].c_str()));
				const auto by = static_cast<std::uint16_t>(std::atoi(w[1].c_str()));
				const float hp = static_cast<float>(std::atof(w[2].c_str()));
				logger::info("coop: {} is up (raised by {}), health to {:.0f}%; ours now {:.0f}/{:.0f}", Who(id), by ? Who(by) : "nobody", hp * 100.0f, Hp(p), HpMax(p));
				if (id == net::MyId()) {
					g_down = false;
					RestoreHealth(p, hp);
					Hud(by ? std::format("{} raised you", Who(by)) : std::string("You are up"));
				} else {
					std::scoped_lock l(g_lock);
					g_mates.erase(id);
					if (by) {
						Hud(std::format("{} is up", Who(id)));
					}
				}
			} else if (m.name == "spot" && w.size() == 7) {
				// (mq-run round 110) every game hears where the server stood a player up: the same line in every game's log
				logger::info("coop: {} gets up beside {} in {} at ({},{},{}) ({})", Who(static_cast<std::uint16_t>(std::atoi(w[0].c_str()))),
					Who(static_cast<std::uint16_t>(std::atoi(w[1].c_str()))), w[2], w[3], w[4], w[5], w[6]);
			} else if (m.name == "gate") {
				// (mq-run round 445) the party gate's hold, the same line to every game (server partygate.rs `Notice`)
				if (auto g = gg::Parse(m.payload)) {
					// (r487) each box its own slot (GateGuide.h Board): its roles join it; shown on its `gaterole` (sent right after), or
					// by the next frame's GateShow when none comes (an older server: the role inferred, as before)
					g_gates.Hear(std::move(*g), GateSecs(Clock::now()));
				} else {
					logger::warn("coop: party gate: a line we cannot read: {}", m.payload);
				}
			} else if (m.name == "gatebox") {
				// (r487) the held box's exact shape (server partygate.rs `box_payload`, sent between `gate` and `gaterole`): "right here"
				// and the way to it by the box itself, the server's inside rule (GateGuide.h InShape); without it, the sphere as before
				if (auto b = gg::ParseBox(m.payload)) {
					g_gates.HearBox(std::move(*b));
				} else {
					logger::warn("coop: party gate: a box line we cannot read: {}", m.payload);
				}
			} else if (m.name == "gaterole") {
				// (round 472 server, round 475 client) every member's part in the hold (in, last, moved, awaited, stuck): this player's
				// role is the server's word, not inferred
				if (auto r = gg::ParseRoles(m.payload)) {
					logger::info("coop: party gate {:08X} roles: {} {}", r->volume, r->phase, w.size() == 3 ? w[2] : std::string("-"));
					g_gates.HearRoles(std::move(*r));
					GateShow(p, Clock::now());
				} else {
					logger::warn("coop: party gate: a roles line we cannot read: {}", m.payload);
				}
			} else if (m.name == "gatemove") {
				// (mq-run round 445) the party gate's bound brought us beside the party: placed only (no heal, no get-up, no respawn line;
				// the gate's `end` says "You were brought to your party")
				if (const auto r = C::ParseRespawn(m.payload); !r) {
					unresolved::Payload("coop gatemove", m.payload);
				} else if (r->kind == "spot" && p) {
					PlaceAtSpot(*r, p);
					logger::info("coop: party gate: brought beside {} in {:08X} at ({:.0f},{:.0f},{:.0f})", Who(static_cast<std::uint16_t>(r->form)), r->space, r->x, r->y, r->z);
				}
			} else if (m.name == "respawn") {
				if (const auto r = C::ParseRespawn(m.payload)) {
					DoRespawn(*r, p);
				} else {
					unresolved::Payload("coop respawn", m.payload);
				}
			} else if (m.name == "upspot" && g_upAsked) {
				// (mq-run round 301) the server's spot beside a standing mate for our stood-up player: "<mate> <space> <x> <y> <z>" or "none"
				g_upAsked = false;
				if (w.size() == 5 && p && C::Hex(w[1]) == replica::SpaceOf(p)) {
					const RE::NiPoint3 to{ static_cast<float>(std::atof(w[2].c_str())), static_cast<float>(std::atof(w[3].c_str())),
						static_cast<float>(std::atof(w[4].c_str())) + 20.0f };
					const auto from = p->GetPosition();
					p->SetPosition(to, true);
					logger::info("coop: stood up beside {} at the server's spot ({:.0f},{:.0f},{:.0f}), from ({:.0f},{:.0f},{:.0f})", Who(static_cast<std::uint16_t>(std::atoi(w[0].c_str()))),
						to.x, to.y, to.z, from.x, from.y, from.z);
				} else {
					logger::info("coop: no server spot to stand up at ({}): up where we are", m.payload);
				}
			} else if (m.name == "soul" && w.size() == 2) {
				// (the server's fights) a dragon died with our player there: its soul is ours, once per dragon (fights.rs; campaigns.md)
				const auto npc = C::Hex(w[0]);
				const auto to = static_cast<std::uint16_t>(std::atoi(w[1].c_str()));
				static std::set<std::uint32_t> s_souls;
				if (to == net::MyId() && p && s_souls.insert(npc).second) {
					p->AsActorValueOwner()->ModActorValue(RE::ACTOR_VALUE_MODIFIER::kPermanent, RE::ActorValue::kDragonSouls, 1.0f);  // (Papyrus ModActorValue: the permanent modifier)
					Hud("Dragon soul absorbed");
					logger::info("coop: soul of {:08X} absorbed (the server's grant): {:.0f} now", npc, p->AsActorValueOwner()->GetActorValue(RE::ActorValue::kDragonSouls));
				}
			} else if (m.name == "killed") {
				if (const auto k = C::ParseKilled(m.payload)) {
					OnKilled(*k, p);
				} else {
					unresolved::Payload("coop killed", m.payload);
				}
			} else if (m.name == "hit" && (w.size() == 4 || w.size() == 5) && gates::Get().hitSync && FirstHit(w)) {
				// a mate's blow on a foe we have a copy of: the same health off it (its AI, if we own it, answers the blow)
				const auto id = C::Hex(w[0]);
				const auto by = static_cast<std::uint16_t>(std::atoi(w[1].c_str()));
				const float dmg = static_cast<float>(std::atof(w[2].c_str()));
				auto* a = spawns::Body(id);
				if (!a) {
					unresolved::Ref("coop hit", id, unresolved::kAnyActor, "over: a blow on nobody here", true);
				}
				if (a && dmg > 0.0f && !IsPartyFoe(a, p, by)) {
					// never applied: a neutral, a citizen, a party member. A relayed blow raises no crime and no alarm here.
					if (!a->IsDead() && ++g_hitsDropped <= 20) {
						logger::info("coop: {}'s blow ({}) on {} ({:08X}) NOT applied: not a foe of the party here", Who(by), w[3], a->GetName(), a->GetFormID());
					}
				} else if (a && dmg > 0.0f) {
					const float before = Hp(a);
					// The attacker is the mate's stand-in body, never our player: the foe (already hostile to the party) turns on the body
					// beside the real player. DoDamage with our player as the attacker would be a blow of ours and make us the aggressor
					// (assault, the aggro of every witness); a crime, if the blow were one, belongs to the attacker's game.
					auto* body = avatars::BodyOf(by);
					a->DoDamage(dmg, body ? body->As<RE::Actor>() : nullptr, true);
					if (gates::Get().grudges && !w[3].empty()) {
						grudges::OnMateBlow(a, w[3][0]);
					}
					{
						std::scoped_lock l(g_lock);
						g_hpSeen[a->GetFormID()] = Hp(a);  // (not a blow of ours)
						++g_hitsApplied;
					}
					if (g_hitsApplied <= 40) {
						logger::info("coop: {}'s blow ({}) on {} ({:08X}): health {:.0f} -> {:.0f}{}", Who(by), w[3], a->GetName(), a->GetFormID(), before, Hp(a), a->IsDead() ? ", dead" : "");
					}
				}
			} else if (m.name == "settings") {  // (r966) the party's settings, the server's own: this game's [Party] ones give way to them
				if (gates::Get().noHostWords) {
					TakeSettings(m.payload);
				}
			} else if (m.name == "gold") {  // the party gold scale: "<n> <gold>" (docs/design/loot.md §2; its own event so older games' scale parsing is unchanged)
				const auto w = C::Words(m.payload);
				const float g = w.size() == 2 ? static_cast<float>(std::atof(w[1].c_str())) : -1.0f;
				if (g >= 0.0f && g <= 1.0f) {
					std::scoped_lock l(g_lock);
					if (g != g_scale.gold) {
						logger::info("coop: the party is {}: players keep x{:.2f} of their gold income", w[0], g);
					}
					g_scale.gold = g;
				}
			} else if (m.name == "scale") {
				if (const auto s = C::ParseScale(m.payload)) {
					std::scoped_lock l(g_lock);
					if (s->n != g_scale.n || s->health != g_scale.health || s->damage != g_scale.damage || s->gold != g_scale.gold) {
						logger::info("coop: the party is {}: enemies x{:.2f} health, x{:.2f} damage; players keep x{:.2f} of their gold income", s->n, s->health, s->damage, s->gold);
					}
					const auto gold = g_scale.gold;
					g_scale = *s;
					if (C::Words(m.payload).size() == 3) {
						g_scale.gold = gold;  // (the gold share comes in its own `gold` event)
					}
				}
			}
		}

		// --- scaling -----------------------------------------------------------------------------------------------------

		void ApplyScale(RE::PlayerCharacter* p, Clock::time_point a_now)
		{
			C::Scale s;
			{
				std::scoped_lock l(g_lock);
				s = g_scale;
			}
			auto* lists = RE::ProcessLists::GetSingleton();
			if (!lists) {
				return;
			}
			for (auto& h : lists->highActorHandles) {
				auto  ap = h.get();
				auto* a = ap.get();
				if (!a || a == p || a->IsDead() || !a->Is3DLoaded() || avatars::IsBody(a) || a->IsPlayerTeammate() || a->IsSummonedByPlayer()) {
					continue;
				}
				auto it = g_scaled.find(a->GetFormID());
				if (it == g_scaled.end() && s.health == 1.0f && s.damage == 1.0f) {
					continue;  // (nothing to apply to one we haven't touched)
				}
				// (a foe the server fights is scaled in every game, whether or not its puppet is hostile to our player here: Bjorn's copy of
				// the Sanctum boss, fighting the host, kept its 210 health while the others had 462, and died to the relayed blows alone,
				// stall-mq103-100-take batch-1117-0904)
				if (!a->IsHostileToActor(p) && !fights::Fighting(a->GetFormID()) && it == g_scaled.end()) {
					continue;
				}
				auto* av = a->AsActorValueOwner();
				if (it == g_scaled.end()) {
					Scaled e;
					e.baseHp = av->GetPermanentActorValue(RE::ActorValue::kHealth);
					const float d = av->GetActorValue(RE::ActorValue::kAttackDamageMult);
					e.dmgBase = d > 0.0f ? d : 1.0f;
					it = g_scaled.emplace(a->GetFormID(), e).first;
				}
				auto& e = it->second;
				e.seen = a_now;
				// a cell reset gave the actor its own health back: start from what it has
				if (e.hpMult != 1.0f && std::fabs(av->GetPermanentActorValue(RE::ActorValue::kHealth) - e.baseHp * e.hpMult) > 1.0f) {
					e.baseHp = av->GetPermanentActorValue(RE::ActorValue::kHealth);
					e.hpMult = 1.0f;
					e.dmgMult = 1.0f;
				}
				if (std::fabs(s.health - e.hpMult) > 0.001f && e.baseHp > 0.0f) {
					const float delta = C::HealthDelta(e.baseHp, e.hpMult, s.health);
					av->ModActorValue(RE::ACTOR_VALUE_MODIFIER::kPermanent, RE::ActorValue::kHealth, delta);
					e.hpMult = s.health;
					if (g_scaledLogged++ < 30) {
						logger::info("coop: {} ({:08X}) health x{:.2f} ({:+.0f}), now {:.0f}/{:.0f}", a->GetName(), a->GetFormID(), s.health, delta, Hp(a), HpMax(a));
					}
				}
				if (std::fabs(s.damage - e.dmgMult) > 0.001f) {
					av->SetActorValue(RE::ActorValue::kAttackDamageMult, e.dmgBase * s.damage);
					e.dmgMult = s.damage;
				}
			}
			for (auto it = g_scaled.begin(); it != g_scaled.end();) {
				it = a_now - it->second.seen > std::chrono::seconds(120) ? g_scaled.erase(it) : std::next(it);
			}
		}

		// --- give ---------------------------------------------------------------------------------------------------

		std::uint16_t FindPlayer(const std::string& a_text)
		{
			if (!a_text.empty() && std::all_of(a_text.begin(), a_text.end(), [](unsigned char c) { return std::isdigit(c); })) {
				return static_cast<std::uint16_t>(std::atoi(a_text.c_str()));
			}
			if (const auto id = net::IdOf(a_text)) {
				return id;
			}
			std::string lo = a_text;
			std::transform(lo.begin(), lo.end(), lo.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
			for (const auto& s : net::LastSeen()) {
				std::string n = net::NameOf(s.id);
				std::transform(n.begin(), n.end(), n.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
				if (!n.empty() && n == lo) {
					return s.id;
				}
			}
			return 0;
		}

		// "iron dagger" -> the form of the first item in the inventory whose name contains it; "gold"; or 8 hex digits
		std::uint32_t FindItem(const std::string& a_text)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (a_text == "gold") {
				return C::kGoldForm;
			}
			if (!a_text.empty() && a_text.size() <= 8 && std::all_of(a_text.begin(), a_text.end(), [](unsigned char c) { return std::isxdigit(c); })) {
				return C::Hex(a_text);
			}
			std::string lo = a_text;
			std::transform(lo.begin(), lo.end(), lo.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
			for (auto& [obj, entry] : p->GetInventory()) {
				std::string n = obj->GetName();
				std::transform(n.begin(), n.end(), n.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
				if (!n.empty() && n.find(lo) != std::string::npos && Available(obj->GetFormID()) > 0) {
					return obj->GetFormID();
				}
			}
			return 0;
		}
	}

	bool Downed() { return g_down; }

	void AskUpSpot()
	{
		g_upAsked = true;
		Send("upspot", "");
	}

	bool Rules()
	{
		if (!g_loaded) {
			Load();
		}
		return net::MyId() != 0 && g_set.downed && !g_fallback;
	}

	std::vector<C::AliasRef> QuestAliasesOf(std::uint32_t a_localForm)
	{
		return AliasesOf(a_localForm);
	}

	bool AddQuestObject(std::uint32_t a_localForm, const std::vector<C::AliasRef>& a_aliases)
	{
		auto* p = RE::PlayerCharacter::GetSingleton();
		auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(a_localForm);
		return p && obj && PlaceForAliases(p, obj, a_localForm, a_aliases);
	}

	bool IsQuestObjectRef(RE::TESObjectREFR* a_ref)
	{
		auto* arr = a_ref ? a_ref->extraList.GetByType<RE::ExtraAliasInstanceArray>() : nullptr;
		if (!arr) {
			return false;
		}
		for (auto* info : arr->aliases) {
			if (info && info->quest && info->quest->IsRunning() && IsQuestObjectAlias(const_cast<RE::BGSBaseAlias*>(info->alias))) {
				return true;
			}
		}
		return false;
	}

	std::string Pid()
	{
		if (!g_loaded) {
			Load();
		}
		return g_pid;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns == kClaimNs) {  // held "<key> <id>" | free "<key>" | refused "<key> <id>": just kept, for the eyes
			std::istringstream in(a_event.payload);
			std::string        key;
			unsigned           id = 0;
			in >> key >> id;
			std::scoped_lock l(g_lock);
			if (a_event.name == "held") {
				g_claims[key] = static_cast<std::uint16_t>(id);
				g_refused.erase(key);
			} else if (a_event.name == "free") {
				g_claims.erase(key);
				g_refused.erase(key);
			} else if (a_event.name == "refused") {
				g_claims[key] = static_cast<std::uint16_t>(id);
				g_refused[key] = static_cast<std::uint16_t>(id);
			}
			logger::info("coop: claim {} {}", a_event.name, a_event.payload);
			return;
		}
		if (a_event.ns != C::kNs && a_event.ns != C::kEconNs) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		g_newRun.Set();
		return n;
	}

	void OnNewSession()
	{
		// (batch-1118-0405 sc-item-host-player-late: the host's claim on the mead from the scene before, held as #3, outlived the fresh start's
		// server restart; in the new run #3 was another player, the host's pilot read "the mead is #3's: holding off" for 7 minutes)
		std::scoped_lock l(g_lock);
		if (!g_claims.empty() || !g_refused.empty()) {
			logger::info("coop: a new session: {} claim(s) of the old server run forgotten", g_claims.size());
		}
		g_claims.clear();
		g_refused.clear();
	}

	void OnButton(const RE::ButtonEvent* a_event)
	{
		if (!a_event) {
			return;
		}
		const char* n = a_event->QUserEvent().c_str();
		if (!n || _stricmp(n, "Activate") != 0) {
			return;
		}
		if ((a_event->IsPressed() && !a_event->IsUp()) != g_btnHeld.load()) {
			logger::info("coop: Activate {} (device {}, id {})", a_event->IsUp() ? "up" : "down", static_cast<int>(a_event->GetDevice()), a_event->GetIDCode());
		}
		if (a_event->IsUp()) {
			g_btnHeld = false;
		} else if (a_event->IsPressed()) {
			g_btnHeld = true;
			g_btnAt = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now().time_since_epoch()).count();
		}
	}

	bool CreditedDeath(RE::Actor* a_actor)
	{
		auto* p = RE::PlayerCharacter::GetSingleton();
		if (!g_loaded) {
			Load();
		}
		if (!g_set.killCredit || net::MyId() == 0 || !a_actor || !p || a_actor->IsDead() || !a_actor->IsHostileToActor(p)) {
			return false;
		}
		{
			std::scoped_lock l(g_lock);
			g_applying.insert(a_actor->GetFormID());
		}
		a_actor->KillImpl(p, 0.0f, true, false);
		FinishFlightDeath(a_actor, "credited death");
		return true;
	}

	bool FinishFlightDeath(RE::Actor* a_actor, const char* a_why)
	{
		if (!a_actor) {
			return false;
		}
		const int fly = static_cast<int>(a_actor->AsActorState()->GetFlyState());
		if (!sk::net::coop::EndFlightDeferral(a_actor->IsDead(), fly)) {
			return false;
		}
		if (!REL::Module::IsVR()) {
			return false;  // (the address below is SkyrimVR 1.4.15's, SE 37664: no SE/AE id yet, docs/design/flat-players.md)
		}
		// the engine's EndDeferredKill (0x140631170) with the flight's flag 0: a kill counted meanwhile runs now (0x14068B5D0)
		static const REL::Relocation<void (*)(RE::Actor*, bool)> endDeferred{ REL::Offset(0x631170) };
		endDeferred(a_actor, false);
		logger::info("coop: {} ({:08X}) killed in flight (flyState {}, {}): the engine held the death until it lands; ended: dead now {}", a_actor->GetName(),
			a_actor->GetFormID(), fly, a_why, a_actor->IsDead());
		return a_actor->IsDead();
	}

	void Install()
	{
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESDeathEvent>(&g_deathSink);
			src->AddEventSink<RE::TESHitEvent>(&g_hitSink);
		}
		logger::info("coop: death sink installed");
	}

	void RegisterSave()
	{
		if (auto* ser = SKSE::GetSerializationInterface()) {
			ser->SetUniqueID(kCosave);
			ser->SetRevertCallback(OnRevert);
			ser->SetSaveCallback(OnSave);
			ser->SetLoadCallback(OnLoad);
		}
	}

	void OnPreLoad()
	{
		// (round 61, docs/re/crash-load-over-save.md: no strong reference of ours outlives a load) our copies of quest objects waiting to be
		// picked up are references the load reverts: dropped, never picked up into the loaded game
		if (!g_pickups.empty()) {
			logger::info("coop: a save loads: {} copies of quest objects waiting to be picked up let go", g_pickups.size());
		}
		g_pickups.clear();
		BeamsClear("a save loads");  // (round 448)
	}

	void OnSaveGame()
	{
		// (round 448) no beam of the hold goes into a save: each is ended before the engine writes (a field write only); the next frame
		// spawns it again while the hold lasts
		BeamsClear("a save");
	}

	void OnGameLoaded()
	{
		if (g_down && gates::Get().upOnLoad) {
			// (r567, UpOnLoad; r560's host down at the fresh start) the server holds us down while we were: a load that clears our flag
			// tells it, as a revive or !getup does, so we are not up here and down on every other screen until the bleed-out. The server
			// raises a player it holds down (coop.rs "up", to every game) and ignores an "up" for one it does not hold.
			Send("up", "");
			logger::info("coop: a load cleared our down: told the server up (UpOnLoad)");
		}
		g_down = false;
		{
			// (who is down is the server's to say, and it says again to a game that joins: a mate noted before this load is not known to be down now.
			// The gym's fresh start reloads every game and restarts the server, so no "up" ever came, and the pilots went to raise a mate who was standing: batch-1107-0145.)
			std::scoped_lock l(g_lock);
			g_mates.clear();
		}
		g_prevOk = false;
		g_sendLoaded = true;  // (the co-save's tokens, if any, were read before this: they are reported once we are in the world)
	}

	void Update()
	{
		if (!g_loaded) {
			Load();
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!player || !player->Is3DLoaded() || net::MyId() == 0) {
			BeamsClear("no world or no server");  // (round 448: a load screen, a disconnect: no beam waits for us)
			return;
		}
		const auto now = Clock::now();
		GateShow(player, now);   // (round 445: the hold's notice kept up and its countdown on; cleared when stale)
		GateMark(player, now);   // (round 448: the beam where the party waits, from the same view as the notice)
		std::deque<sk::net::ModEvent> in;
		std::deque<Death>             deaths;
		std::optional<std::set<std::string>> applied;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
			if (g_newRun.Take()) {
				newrun::Dropped("coop", g_mates.size() + (g_gates.Empty() ? 0 : 1));
				g_mates.clear(), g_mateSeen.clear();
				g_hitSeen = sk::net::delivery::Seen(8192);  // (blows by a session number that is another's now)
				g_gates = gg::Board{};  // (the last server's party gate: nobody ends it now)
			}
			deaths.swap(g_deaths);
			applied.swap(g_pendingApplied);
		}
		if (applied && g_xfer) {
			g_xfer->Restore(std::move(*applied));
			g_sendLoaded = true;
		}
		const bool menus = MenuOpen();
		for (const auto& m : in) {
			Handle(m, player);
		}
		// what the save has applied, told to the server (replays what it lacks); once in the world after a load or a new game
		if (g_sendLoaded && g_xfer && !menus) {
			g_sendLoaded = false;
			SendEcon(g_xfer->Loaded());
			logger::info("coop: loaded; this save has applied {} gives", g_xfer->Applied().size());
			if (gates::Get().noHostWords) {  // (r940) once a load, in every game
				logger::info("coop: the party's settings are the server's: this game's [Party] ones are not sent (NoHostWords): {}", ConfigText());
			}
		}
		// heartbeat; the world host's settings are the party's
		if (now >= g_nextBeat && !menus) {
			g_nextBeat = now + std::chrono::seconds(5);
			Send("hello", g_pid);
			if (g_xfer) {
				SendEcon(g_xfer->Tick());
			}
			const bool noHost = gates::Get().noHostWords;  // (r940)
			if (puppet::SendsPartySettings(noHost, !noHost && net::IsWorldHost())) {
				Send("cfg", ConfigText());
			}
		}
		// kills by our player: told once each
		if (now >= g_nextSkills) {
			g_nextSkills = now + std::chrono::milliseconds(250);
			SampleSkills(player, now);
		}
		for (const auto& d : deaths) {
			const auto [skill, xp] = BestGain(now);
			Send("kill", C::KillPayload(d.victim, d.base, d.level, d.quest, skill < 0 ? "" : kSkillName[skill], xp));
			logger::info("coop: our kill {:08X} (level {}{}), {} xp {:.1f}", d.victim, d.level, d.quest ? ", quest target" : "", skill < 0 ? "-" : kSkillName[skill], xp);
		}
		// our copies of quest objects, placed with their aliases filled: picked up
		while (!g_pickups.empty() && now >= g_pickups.front().due) {
			auto pk = std::move(g_pickups.front());
			g_pickups.pop_front();
			if (pk.ref && !pk.ref->IsDeleted()) {
				player->PickUpObject(pk.ref.get(), pk.n, false, true);
				logger::info("coop: picked up our copy of {:08X}: we hold {}", pk.form, Available(pk.form));
			}
		}
		// downed
		if (g_set.downed && !g_fallback) {
			const float hmax = HpMax(player), hp = Hp(player);
			const bool  zero = hmax > 0.0f && hp < 1.0f;
			if (zero && !g_down) {
				g_down = true;
				g_downSince = now;
				g_downSent = now - std::chrono::seconds(10);
				Hud("You are down. A mate can hold Activate beside you to raise you.");
				logger::info("coop: down");
			} else if (!zero && g_down && !gates::Get().downedClamp) {
				g_down = false;  // healed some other way
				Send("up", "");
			}
			if (g_down) {
				if (gates::Get().downedClamp && hp > 1.0f) {  // the engine's essential-bleedout recovery (fixture, 2026-10-30: up at full health 2-5 s after 0): the party decides
					player->AsActorValueOwner()->DamageActorValue(RE::ActorValue::kHealth, hp - 0.5f);
				}
				if (now - g_downSent >= std::chrono::seconds(5)) {
					g_downSent = now;
					const auto pos = player->GetPosition();
					Send("down", std::format("{:.0f} {:.0f} {:.0f}", pos.x, pos.y, pos.z));
				}
				if (now - g_downSince > std::chrono::seconds(static_cast<long long>(g_set.bleedSecs + g_set.respawnSecs) + 90)) {
					// the server never resolved it (an old server, or no answer): get up as the story's own rule does, and stop waiting on it
					g_fallback = true;
					g_down = false;
					RestoreHealth(player, g_set.reviveHealth);
					logger::warn("coop: down for {} s with no word from the server: up again, the party's rules off for this game", std::chrono::duration_cast<std::chrono::seconds>(now - g_downSince).count());
				}
			}
		}
		// raising a downed mate: Activate held within reach, twice a second (the server adds up the time)
		{
			const long long nowMs = std::chrono::duration_cast<std::chrono::milliseconds>(now.time_since_epoch()).count();
			const bool held = (g_btnHeld && nowMs - g_btnAt < 400) || now < g_forceUntil;
			std::vector<std::uint16_t> down;
			{
				std::scoped_lock l(g_lock);
				for (auto it = g_mates.begin(); it != g_mates.end();) {
					it = now - it->second > std::chrono::seconds(static_cast<long long>(g_set.bleedSecs) + 90) ? g_mates.erase(it) : std::next(it);
				}
				for (const auto& [id, since] : g_mates) {
					down.push_back(id);
				}
			}
			if (held && !down.empty() && !menus && !g_down && now >= g_nextHold) {
				const auto  space = replica::SpaceOf(player);
				const auto  me = player->GetPosition();
				std::uint16_t best = 0;
				float         bestD = 1e9f;
				for (const auto& s : net::LastSeen()) {
					if (std::find(down.begin(), down.end(), s.id) == down.end()) {
						continue;
					}
					const bool forced = now < g_forceUntil && g_forceTarget == s.id;
					const float dx = s.pos.x - me.x, dy = s.pos.y - me.y, dz = s.pos.z - me.z;
					const float d = std::sqrt(dx * dx + dy * dy);
					if ((forced || (s.space == space && d < 170.0f && std::fabs(dz) < 200.0f)) && d < bestD) {
						best = s.id, bestD = d;
					}
				}
				if (best) {
					g_nextHold = now + std::chrono::milliseconds(500);
					Send("hold", std::to_string(best));
				}
			}
		}
		// blows of ours: the health they took, told once; and the health of every foe near, for the next frame's sum
		if (gates::Get().hitSync) {
			std::unordered_map<RE::FormID, PendingHit> pending;
			{
				std::scoped_lock l(g_lock);
				pending.swap(g_pendingHits);
			}
			for (const auto& [form, ph] : pending) {
				auto* a = RE::TESForm::LookupByID<RE::Actor>(form);
				const auto seen = g_hpSeen.find(form);
				if (!a || seen == g_hpSeen.end() || now - ph.at > std::chrono::milliseconds(600)) {
					continue;
				}
				// (plus the damage of a blow that landed without it: it could have killed a puppet here, Harm.cpp)
				const float lost = seen->second - Hp(a) + harm::TakeWithheld(form);
				if (lost > 0.01f) {
					static std::uint32_t s_hitId = static_cast<std::uint32_t>(std::chrono::system_clock::now().time_since_epoch().count() & 0x3FFFFFFF);
					// (r887) the server computes the damage (SK_SERVER_DAMAGE): `lost` is only this game's view, refused there; `src=` is
					// the input it needs (after the id: hits.rs reads the id at the sixth word)
					Send("hit", std::format("{:08X} {:.1f} {} {:.0f} {}", ph.wire, lost, ph.kind, ph.base, ph.flags) +
					                (gates::Get().statePipeHits ? std::format(" #{}", ++s_hitId) : std::string()) +
					                (ph.src ? std::format(" src={:08X}", ph.src) : std::string()) +
					                (ph.power > 0.0f ? std::format(" p={:.3f}", ph.power) : std::string()));  // (r891: the draw, hits.rs)
					if (++g_hitsSent <= 40) {
						logger::info("coop: our blow ({}) on {} ({:08X}) took {:.1f}: told the others", ph.kind, a->GetName(), form, lost);
					}
				} else if (now - ph.at < std::chrono::milliseconds(300)) {
					std::scoped_lock l(g_lock);
					g_pendingHits.try_emplace(form, ph);  // (the damage may land a frame later)
				}
			}
			auto* lists = RE::ProcessLists::GetSingleton();
			if (lists && net::PlayerCount() > 1) {
				std::unordered_set<RE::FormID> live;
				for (auto& h : lists->highActorHandles) {
					auto  ap = h.get();
					auto* a = ap.get();
					if (a && a != player && !a->IsDead() && a->Is3DLoaded() && WireId(a)) {
						g_hpSeen[a->GetFormID()] = Hp(a);
						live.insert(a->GetFormID());
					}
				}
				for (auto it = g_hpSeen.begin(); it != g_hpSeen.end();) {
					it = live.contains(it->first) ? std::next(it) : g_hpSeen.erase(it);
				}
			}
		}
		// enemy scaling for the party
		if (now >= g_nextScale && !menus) {
			g_nextScale = now + std::chrono::seconds(1);
			ApplyScale(player, now);
		}
	}

	namespace
	{
		// Whether any copy of the item in the player's pack is stolen: an ownership that is not the player's.
		bool HasStolen(RE::FormID a_form)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* changes = player ? player->GetInventoryChanges() : nullptr;
			if (!changes || !changes->entryList) {
				return false;
			}
			for (auto* entry : *changes->entryList) {
				if (!entry || !entry->object || entry->object->GetFormID() != a_form || !entry->extraLists) {
					continue;
				}
				for (auto* x : *entry->extraLists) {
					auto* owner = x ? x->GetOwner() : nullptr;
					if (owner && owner != player->GetActorBase() && owner->GetFormID() != 0x7) {
						return true;
					}
				}
			}
			return false;
		}
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!give ", 0) == 0) {
			if (!g_loaded) {
				Load();
			}
			std::istringstream       in(a_cmd.substr(6));
			std::vector<std::string> t;
			for (std::string w; in >> w;) {
				t.push_back(w);
			}
			if (t.size() < 3 || !g_xfer || !g_set.give) {
				logger::info("console: give: usage !give <player> <item hex|name|gold> <n> (give {})", g_set.give);
				return true;
			}
			const int n = std::atoi(t.back().c_str());
			std::string item;
			for (std::size_t i = 1; i + 1 < t.size(); ++i) {
				item += (item.empty() ? "" : " ") + t[i];
			}
			const auto to = FindPlayer(t[0]);
			const auto form = FindItem(item);
			if (!to || to == net::MyId() || !form || n <= 0 || Available(form) < n) {
				const std::string why = !to ? "nobody by that name" : to == net::MyId() ? "that's you" : !form ? "no such item" : n <= 0 ? "how many?" : "you don't have that many to give";
				Hud("Can't give: " + why);
				logger::info("console: give: {} (to {}, item {:08X}, n {}, available {})", why, to, form, n, form ? Available(form) : 0);
				return true;
			}
			if (gates::Get().questGive && Busy()) {  // (a quest may be reading the inventory in a dialogue or a menu)
				Hud("Can't give now: close the menu or dialogue first");
				logger::info("console: give refused: a menu or dialogue is up");
				return true;
			}
			if (gates::Get().avatarHardening && HasStolen(form)) {  // (the stolen flag does not travel with a give yet: refused rather than laundered, avatar-interactions A8)
				Hud("Can't give: stolen goods can't be handed on");
				logger::info("console: give refused: {:08X} has stolen copies in the pack", form);
				return true;
			}
			const auto claim = gates::Get().questGive ? AliasesOf(form) : std::vector<C::AliasRef>{};
			if (!claim.empty() && n != 1) {
				Hud("Can't give: a quest object goes one at a time");
				logger::info("console: give refused: {:08X} is a quest object ({}); n must be 1", form, C::MetaText(claim));
				return true;
			}
			const auto req = std::format("{}-{:x}{:x}", g_pid.substr(0, 6), static_cast<unsigned>(std::time(nullptr)) & 0xFFFFFF, ++g_reqs);
			SendEcon(g_xfer->Ask(req, "#" + std::to_string(to), form, n, claim));
			if (!claim.empty()) {
				logger::info("console: give of a QUEST OBJECT {:08X}: its claim {} goes with it", form, C::MetaText(claim));
			}
			Hud(std::format("Giving {} to {}...", n, Who(to)));
			logger::info("console: give {} x{} ({:08X}) to {} as {}", item, n, form, Who(to), req);
			return true;
		}
		if (a_cmd.rfind("!slay ", 0) == 0) {  // dev: kill a foe by form id or NetId with our player as the killer (the credit path)
			const auto id = C::Hex(a_cmd.substr(6));
			if (fights::On()) {
				fights::Request("kill", std::format("{:08X} p0", id));  // (the server's fights: its death is the server's; we are the killer)
				logger::info("console: slay {:08X}: asked the server (its fight)", id);
				return true;
			}
			auto*      p = RE::PlayerCharacter::GetSingleton();
			auto*      a = servermade::Made(id) ? spawns::Lookup(id) : RE::TESForm::LookupByID<RE::Actor>(id);
			if (a && p && !a->IsDead()) {
				a->KillImpl(p, 0.0f, true, false);
				logger::info("console: slay {} ({:08X}): dead {}", a->GetName(), a->GetFormID(), a->IsDead());
			} else {
				logger::info("console: slay {:08X}: {}", id, a ? "already dead" : "no such actor");
			}
			return true;
		}
		if (a_cmd.rfind("!strike ", 0) == 0) {  // dev: "!strike <foe hex> <damage>": our player hits it for that much (the engine's DoDamage, then the sink's path)
			std::istringstream in(a_cmd.substr(8));
			std::string        v;
			float              dmg = 10.0f;
			in >> v >> dmg;
			const auto id = C::Hex(v);
			auto*      p = RE::PlayerCharacter::GetSingleton();
			auto*      a = servermade::Made(id) ? spawns::Lookup(id) : RE::TESForm::LookupByID<RE::Actor>(id);
			if (a && p && !a->IsDead()) {
				NoteHit(a, 'm', 7.0f, IsPartyFoe(a, p) ? 8 : 0);  // (as the sink does: a neutral is not flagged a foe, and the server refuses it)
				a->DoDamage(dmg, p, true);
				logger::info("console: strike {} ({:08X}) for {:.0f}: health now {:.0f}", a->GetName(), a->GetFormID(), dmg, Hp(a));
			} else {
				logger::info("console: strike {:08X}: no such living actor", id);
			}
			return true;
		}
		if (a_cmd.rfind("!foe ", 0) == 0) {  // dev: how this game has a foe: health now / max / permanent, attack damage mult, hostile to us
			const auto id = C::Hex(a_cmd.substr(5));
			auto*      p = RE::PlayerCharacter::GetSingleton();
			auto*      a = servermade::Made(id) ? spawns::Lookup(id) : RE::TESForm::LookupByID<RE::Actor>(id);
			if (a && p) {
				auto* av = a->AsActorValueOwner();
				logger::info("console: foe {:08X} {} ({:08X}): health {:.0f}/{:.0f} permanent {:.0f} base {:.0f}, attackDamageMult {:.2f}, hostile {}, dead {}, inCombat {}, crimeFaction {}", id, a->GetName(), a->GetFormID(), Hp(a), HpMax(a),
					av->GetPermanentActorValue(RE::ActorValue::kHealth), av->GetBaseActorValue(RE::ActorValue::kHealth), av->GetActorValue(RE::ActorValue::kAttackDamageMult), a->IsHostileToActor(p), a->IsDead(), a->IsInCombat(),
					a->GetCrimeFaction() ? a->GetCrimeFaction()->GetFormID() : 0u);
			} else {
				logger::info("console: foe {:08X}: no such actor", id);
			}
			return true;
		}
		if (a_cmd.rfind("!coopkill ", 0) == 0) {  // dev: report a kill as if it had earned skill experience: "!coopkill <victim hex> <skill> <xp>"
			std::istringstream in(a_cmd.substr(10));
			std::string        v, skill;
			float              xp = 0;
			in >> v >> skill >> xp;
			Send("kill", C::KillPayload(C::Hex(v), 0, 1, false, skill, xp));
			logger::info("console: coopkill {} {} {}", v, skill, xp);
			return true;
		}
		if (a_cmd == "!qobjects") {  // dev: running quests' quest-object aliases that hold an item of ours (the live read the give uses)
			auto* p = RE::PlayerCharacter::GetSingleton();
			auto* dh = RE::TESDataHandler::GetSingleton();
			int   n = 0;
			for (auto* q : dh ? dh->GetFormArray<RE::TESQuest>() : RE::BSTArray<RE::TESQuest*>{}) {
				if (!q || !q->IsRunning()) {
					continue;
				}
				for (auto* al : q->aliases) {
					if (!IsQuestObjectAlias(al)) {
						continue;
					}
					auto* ref = static_cast<RE::BGSRefAlias*>(al)->GetReference();
					auto* base = ref ? ref->GetBaseObject() : nullptr;
					if (base && p && Available(base->GetFormID()) >= 0 && !p->GetInventoryCounts([base](RE::TESBoundObject& o) { return &o == base; }).empty()) {
						logger::info("console: qobjects: quest {:08X} '{}' alias {} holds {} ({:08X}), we carry it", q->GetFormID(), q->GetName() ? q->GetName() : "", al->aliasID, base->GetName(), base->GetFormID());
						++n;
					}
				}
			}
			logger::info("console: qobjects: {} quest objects in our inventory", n);
			return true;
		}
		if (a_cmd.rfind("!qalias ", 0) == 0) {  // dev: "!qalias <quest hex> <alias id>": what that alias points at here, and whether we carry its item
			std::istringstream in(a_cmd.substr(8));
			std::string        q;
			unsigned           id = 0;
			in >> q >> id;
			auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(C::Hex(q));
			auto* p = RE::PlayerCharacter::GetSingleton();
			for (auto* al : quest ? quest->aliases : RE::BSTArray<RE::BGSBaseAlias*>{}) {
				if (al && al->aliasID == id && al->GetTypeString() == "Ref") {
					auto* ref = static_cast<RE::BGSRefAlias*>(al)->GetReference();
					auto* base = ref ? ref->GetBaseObject() : nullptr;
					logger::info("console: qalias {} {}: quest object {}, running {}, ref {:08X}, base {:08X}, we carry it {}", q, id, IsQuestObjectAlias(al), quest->IsRunning(), ref ? ref->GetFormID() : 0,
						base ? base->GetFormID() : 0, base && p ? !p->GetInventoryCounts([base](RE::TESBoundObject& o) { return &o == base; }).empty() : false);
					return true;
				}
			}
			logger::info("console: qalias {} {}: no such alias", q, id);
			return true;
		}
		if (a_cmd.rfind("!bleed ", 0) == 0) {  // dev: this game's BleedoutSecs (the host's is the party's, sent every 5 s)
			g_set.bleedSecs = static_cast<float>(std::atof(a_cmd.c_str() + 7));
			logger::info("console: bleed {} s", g_set.bleedSecs);
			return true;
		}
		if (a_cmd == "!getup") {  // dev (the gym's pre-scene reset): leave the downed state at once, as if healed some other way; full health. A no-op for a player who is up.
			if (auto* p = RE::PlayerCharacter::GetSingleton()) {
				const bool was = g_down;
				RestoreHealth(p, 1.0f);
				if (was || gates::Get().upOnLoad) {
					// (r567, UpOnLoad) also when our flag is already clear: a load may have cleared it while the server still holds us
					// down (r560). Idempotent there: coop.rs "up" raises only a player it holds down.
					g_down = false;
					Send("up", "");   // (the server lets a downed player up on its own word: coop.rs "up")
				}
				logger::info("console: getup: was down {}, health {:.0f}", was, Hp(p));
			}
			return true;
		}
		if (a_cmd == "!downme") {  // dev: take our player to 0 HP (the essential flag keeps them from dying)
			if (auto* p = RE::PlayerCharacter::GetSingleton()) {
				p->AsActorValueOwner()->DamageActorValue(RE::ActorValue::kHealth, HpMax(p) * 2.0f);
				logger::info("console: downme: health {:.0f}", Hp(p));
			}
			return true;
		}
		if (a_cmd.rfind("!revive", 0) == 0) {  // dev: as if Activate were held on a downed mate for N s ("!revive Bjorn 6")
			std::istringstream in(a_cmd.substr(7));
			std::string        who;
			float              secs = 6.0f;
			in >> who >> secs;
			const auto id = FindPlayer(who);
			g_forceTarget = id;
			g_forceUntil = Clock::now() + std::chrono::milliseconds(static_cast<long long>(secs * 1000));
			logger::info("console: revive: holding on {} (#{}) for {} s", who, id, secs);
			return true;
		}
		if (a_cmd.rfind("!claim ", 0) == 0 || a_cmd.rfind("!release ", 0) == 0) {  // "!claim <key>": ask the server for it (claim.rs)
			const bool        claim = a_cmd[1] == 'c';
			const std::string key = a_cmd.substr(claim ? 7 : 9);
			if (key.empty() || key.find_first_of(" \t\"\\") != std::string::npos) {
				logger::info("console: claim: bad key '{}'", key);
				return true;
			}
			SendIn(kClaimNs, claim ? "claim" : "release", key);
			logger::info("console: {} {}", claim ? "claim" : "release", key);
			return true;
		}
		if (a_cmd == "!coop") {
			logger::info("console: coop: {}", StateJson());
			return true;
		}
		return false;
	}

	float GoldScale()
	{
		std::scoped_lock l(g_lock);
		return g_scale.gold;
	}

	int PartySize()
	{
		std::scoped_lock l(g_lock);
		return g_scale.n;
	}

	std::string StateJson()
	{
		const auto  now = Clock::now();
		std::string mates;
		C::Scale    sc;
		int         kills, party;
		std::string claims;
		{
			std::scoped_lock l(g_lock);
			for (const auto& [id, since] : g_mates) {
				mates += std::format("{}{{\"id\":{},\"name\":\"{}\",\"down\":{:.1f}}}", mates.empty() ? "" : ",", id, Who(id), std::chrono::duration<double>(now - since).count());
			}
			sc = g_scale;
			kills = g_kills, party = g_partyKills;
			for (const auto& [key, id] : g_claims) {
				claims += std::format("{}{{\"key\":\"{}\",\"by\":{},\"mine\":{},\"refused\":{}}}", claims.empty() ? "" : ",", key, id, id == net::MyId(), g_refused.contains(key));
			}
		}
		auto* pl = RE::PlayerCharacter::GetSingleton();
		float oh = 0.0f, ohxp = 0.0f;
		// (round 445) the party gate as this player sees it (GateGuide.h): the bots' goal (tools/linux/gate_guide.py), the gym's check
		std::string gate = "null";
		if (g_gate && gates::Get().gateGuide && (g_gateView.role == gg::Role::kAwaited || g_gateView.role == gg::Role::kWaiting || g_gateView.role == gg::Role::kStuck)) {
			// (round 475) role "stuck" (walk to the party: no countdown), "inside" (gg::InBox) and "climb" (+1 the box above, -1 below)
			const auto& v = g_gateView;
			gate = std::format("{{\"role\":\"{}\",\"box\":\"{:08X}\",\"space\":\"{:X}\",\"x\":{:.0f},\"y\":{:.0f},\"z\":{:.0f},\"reach\":{:.0f},\"left\":{},\"target\":{},\"inside\":{},\"climb\":{},\"line\":\"{}\",\"marker\":{},\"shape\":{}}}",
				v.role == gg::Role::kAwaited ? "awaited" : v.role == gg::Role::kStuck ? "stuck" : "waiting", g_gate->volume, g_gate->space, g_gate->x, g_gate->y, g_gate->z, g_gate->reach, v.seconds, v.target, v.inside, v.climb, v.line, BeamsJson(),
				// (r487) the exact box from `gatebox` (gate_guide.py `in_shape`); null: none heard (the sphere of reach, as before)
				g_gate->hasBox ? std::format("{{\"sphere\":{},\"cx\":{:.1f},\"cy\":{:.1f},\"cz\":{:.1f},\"hx\":{:.1f},\"hy\":{:.1f},\"hz\":{:.1f},\"rx\":{:.4f},\"ry\":{:.4f},\"rz\":{:.4f},\"floor\":{:.1f}}}",
					g_gate->sphere, g_gate->bx, g_gate->by, g_gate->bz, g_gate->hx, g_gate->hy, g_gate->hz, g_gate->rx, g_gate->ry, g_gate->rz, g_gate->floor) : std::string("null"));
		} else if (!g_beams.empty()) {
			// (round 448) no hold shown, yet a beam held: written so a leftover is never hidden from the gym's check (gate_guide.py: no goal)
			gate = std::format("{{\"role\":\"cleared\",\"box\":\"{:08X}\",\"marker\":{}}}", g_beamBox, BeamsJson());
		}
		if (pl) {
			if (auto* sk = Skills(pl); sk && sk->data) {
				oh = sk->data->skills[0].level, ohxp = sk->data->skills[0].xp;
			}
		}
		return std::format("{{\"gold\":{},\"oneHanded\":[{:.0f},{:.2f}],\"hp\":{:.1f},\"hpMax\":{:.1f},\"down\":{},\"mates\":[{}],\"scale\":[{},{:.2f},{:.2f}],\"kills\":{},\"partyKills\":{},\"hits\":[{},{}],\"claims\":[{}],\"gate\":{}}}", pl ? pl->GetGoldAmount() : 0, oh, ohxp, pl ? Hp(pl) : 0.0f, pl ? HpMax(pl) : 0.0f, g_down, mates, sc.n, sc.health, sc.damage, kills, party, g_hitsSent, g_hitsApplied, claims, gate);
	}
}
