#include "StatePipe.h"
#include "FightWord.h"

#include "Avatars.h"
#include "CastDigestRules.h"
#include "BrawlBodies.h"
#include "Coop.h"
#include "DeathRelay.h"
#include "Doors.h"
#include "Gates.h"
#include "Harm.h"
#include "LeveledPick.h"
#include "Net.h"
#include "Npcs.h"
#include "PartyMapRules.h"
#include "Quests.h"
#include "Replica.h"
#include "EnableHoldRules.h"
#include "NewRun.h"
#include "ShowRules.h"
#include "ServerMadeRules.h"
#include "WireWords.h"
#include "Spawns.h"
#include "Story.h"
#include "Unresolved.h"

#include "sk/net/Coop.h"
#include "sk/net/UseFacts.h"

#include <atomic>
#include <chrono>
#include <array>
#include <unordered_map>
#include <unordered_set>
#include <deque>
#include <format>

// (mq-run round 270) CommonLib only forward-declares this event (RE/S/ScriptEventSourceHolder.h), so round 247's sink never compiled.
// Its layout as the Papyrus event OnDestructionStageChanged(aiOldStage, aiCurrentStage) carries it: the reference, then the old and the
// new stage. Not decompiled (docs/re/DESTRUCTION.md), but read as laid out in game: each striker's `our blow took 0001FC43 to stage 1` / `2`
// matched the server's ledger and its script's MS13 15 / 35 (batch-1213-1033; oldStage is not used). (r721) The sink is always installed
// (with StatePipe): the gate DestructibleFacts and its off path are gone, proven by dest-web-same / dest-web-race on build 420.
namespace RE
{
	struct TESDestructionStageChangedEvent
	{
		NiPointer<TESObjectREFR> target;    // 00
		std::uint32_t            oldStage;  // 08
		std::uint32_t            newStage;  // 0C
	};
	static_assert(sizeof(TESDestructionStageChangedEvent) == 0x10);
}
#include <map>
#include <mutex>
#include <optional>
#include <set>
#include <vector>

namespace shieldkin::statepipe
{
	namespace
	{
		namespace sp = sk::net::state;
		using Clock = std::chrono::steady_clock;
		using sk::net::CmdArg;
		using sk::net::EngineCmd;

		constexpr std::size_t kQueueCap = 4096;     // observations and messages waiting for the game thread
		constexpr std::size_t kOutCap = 1024;       // changes waiting for a connection
		constexpr double      kLockBy = 180.0;      // a lock changing within this long of our player's use of it is our player's (a lockpick menu)
		constexpr double      kActBy = 5.0;         // ... of an NPC's use of it, that NPC's

		double Now() { return std::chrono::duration<double>(Clock::now().time_since_epoch()).count(); }

		// One change seen by a sink: the engine's facts at that moment (pointers are not kept past the sink).
		struct Obs
		{
			sp::Cls       cls{};
			std::uint32_t subject{};  // the wire id (doors, locks: the server's form id; deaths: DeathRelay's wire id)
			std::int32_t  value{};
			sp::Causer    causer{};
			bool          subjectHere{};
			std::uint32_t space{}, cell{};
			double        at{};
			std::uint32_t scope{ sp::kShared };  // (a bounty: the thief's own character scope)
			bool          loadTime{};             // sp::LoadTime at the sink: the engine building the reference, not a change (never told)
		};
		struct Load
		{
			std::uint32_t subject{};  // server form id
			bool          reset{};    // the engine reset it (TESResetEvent), not just loaded
			std::uint32_t space{}, cell{};
			bool          actor{};    // an actor's 3D (subject: its death wire id): only its death is looked at
		};

		std::mutex                    g_lock;
		std::deque<Obs>               g_obs;
		std::deque<Load>              g_loads;
		std::deque<sk::net::ModEvent> g_inbox;
		newrun::Owed                  g_newRun;  // (under g_lock; r1097)
		std::map<std::uint32_t, std::pair<sp::Causer, double>> g_usedBy;  // server form -> who used it last, when (locks have no causer)
		struct LastUse
		{
			sp::Causer   by{};
			double       at{ -1e9 };
			RE::NiPoint3 pos{};
		} g_lastActorUse;  // the last activation by an actor: a lever's script activating a gate soon after, near it, is that actor's doing
		constexpr double kGateBy = 20.0;  // a gate or pillar settling within this long of a use is that use's

		// game thread only
		sp::Mirror                  g_mirror{ static_cast<std::uint32_t>(std::chrono::system_clock::now().time_since_epoch().count() & 0xFFFFFF) * 16 + 1 };
		std::deque<std::string>     g_out;  // chg payloads waiting for a connection
		std::uint16_t               g_lastId = 0;
		std::uint32_t               g_lastJoin = 0;  // net::Joins(): a restarted server hands back the same id, and it is still a new connection
		std::uint64_t               g_epochsSeen = 0;
		std::unordered_map<std::uint32_t, double> g_loadSeen;  // when a reference's 3D last loaded here (the ledger's is held sp::kHold from this)
		bool                        g_serverReady = false;  // the server runs the pipeline (it said `ready` this session or an earlier one)
		struct Want
		{
			std::int32_t value{};
			double       loadedAt{};
			double       tried{};
			int          tries{};
			bool         put{};       // this game had to put it on (its load showed otherwise): held sp::kHold after the load
			double       undoneAt{};  // ... and something here undid it then (put back after sp::kPutBackGrace)
			bool         serverHeld{};  // a live server-switched enable already shown in this game
			bool         said{};      // (r513) "applied" logged for this value
			double       unmetAt{};   // (r1020) not here: next said to the funnel at
			std::int32_t moving{ -1 };  // (r1045) a door seen in its swing: the way it goes (-1: it rests), and since when (kept by Want_: the
			double       movingAt{};    // swing is the door's, whatever value is wanted now)
			bool         held{};      // (r744, SetupPutBack) an enable its load already showed: held sp::kHold after the load as if put on
		};
		int g_appliedLogs = 0;  // (r513) capped: "statepipe: applied ..." lines this session
		std::map<std::uint64_t, Want> g_want;  // door/lock states the ledger has that this game must show
		std::map<std::uint32_t, double> g_resetTold;
		std::map<std::uint32_t, double> g_nearTold;  // cell -> when we last told the server we attached it (`near`)
		std::map<std::uint32_t, bool>   g_enabledSeen;
		std::map<std::uint32_t, std::int32_t> g_handSeen;  // NPC -> its right hand as last told or seen
		// (r882) StatePipeCombat's report half is gone: no game tells an NPC's target, hostility or blows (the NPC hits, the angered set);
		// the server's fights and crime rules decide them and the pipeline carries their facts (fights.rs `hostile`, r880 category 7)
		// (TownCalm) the local forms a party fact makes hostile to a player (a `hostile` fact, a player `target` fact), refreshed each second
		// on the game thread (under g_lock: Senses and Eyes read it); and the crime-faction NPCs calmed here for want of one
		std::set<std::uint32_t>                g_factFoes;
		std::uint64_t                          g_calmed = 0;
		std::set<std::uint32_t>                g_calmLogged;       // (game thread; once per NPC)
		std::set<std::uint32_t>                g_whyLogged, g_stillLogged, g_replicaCalmLogged;  // (game thread; the hostile-why measurement, once per NPC)
		std::map<std::uint32_t, double>        g_calmAt;           // (game thread) NPC -> when it was last put right
		std::map<std::uint32_t, double>        g_ownFightSince;    // (game thread, OwnFightStop) story NPC -> when its own fight on the party began here
		std::map<std::uint32_t, double>        g_ownFightTold;     // (game thread) story NPC -> when its stopped fight was last told the server
		std::map<std::uint32_t, show::Unshown> g_unshown;          // (game thread, UnshownReport) the server's foe (its group id) -> this game's showing
		std::set<std::uint32_t>                g_crimeConformed;   // (game thread) crime factions whose save state we conformed, once a load
		struct CrimeAtLoad
		{
			std::uint32_t gold = 0, violent = 0;
		};
		// (game thread) our player's crime state as the save brought it, per crime faction with any (read at the load): only that is
		// ever conformed, never a crime of this session (more gold than at the load)
		std::map<std::uint32_t, CrimeAtLoad>   g_crimeAtLoad;
		// (game thread) the bounty fact (StatePipe.h BountyWatch): our player's crime state per crime faction, reported as the campaign's
		// fact whatever caused it; the save's state at a load conformed to the campaign's once the ledger is live
		sp::BountyWatch g_bounty;
		double          g_bountyPollAt = 0;
		std::map<std::uint32_t, std::uint32_t> g_targets;          // NPC -> its owner's target (kTarget's value), for !state and the gym
		// (the server's fights) `shieldkin.fight on` seen, and each foe's group: the players in its fight (under g_lock)
		bool                                                   g_fightsOn = false;
		std::map<std::uint32_t, std::set<std::uint16_t>>       g_fightGroups;
		sk::net::delivery::Seen                g_npcHitSeen(8192); // NPC blows applied or played here, by (owner, id)
		std::uint64_t                          g_npcHitsTold = 0, g_npcHitsTaken = 0, g_npcHitsPlayed = 0, g_combatApplied = 0;
		sp::ScanRecord g_scan;  // the two-state/puzzle scan's record (sk/net/StatePipe.h ScanRecord, the netbot's too: mq-run round 289)
		std::uint32_t                                             g_scanSpace = 0;   // the space the scan record was made in (round 286)
		// (mq-run round 286, [Experimental] ScanRebaseline) the scan record is this game's view before a load: after a save load, a new game,
		// any loading screen or arrival in another space the engine shows the save's state, and the first scan of each subject must be a
		// silent baseline (the ledger's put on: g_mirror.Loaded), never a change against the old record (round 271: a fresh start or a return
		// from away reported the save's gate as a causer-less change; the server's SK_LOAD_GUARD refused it, now it is not sent at all)
		void ForgetScans(const char* a_why)
		{
			if (!gates::Get().scanRebaseline || !g_scan.Size()) {
				return;
			}
			logger::info("statepipe: {} scanned activators forgotten ({}): each one's next scan is a baseline", g_scan.Size(), a_why);
			g_scan.Forget();
		}
		std::set<RE::FormID>            g_notPuzzle;  // activators that are none of those (not looked up again)  // server form -> enabled, as the last world report had it
		std::map<std::uint64_t, std::int32_t> g_driftWas;  // (r1045) ... a door or lock a puppet moved, and what goes back on if the ledger still has no value
		std::map<std::uint64_t, double> g_drift;  // a server-simulated NPC's seat or hand shown otherwise here: put back at  // cell -> when we told the server it reset (once per cell per 10 s)
		std::uint64_t g_sent = 0, g_appliedDoor = 0, g_appliedLock = 0, g_appliedDeath = 0, g_appliedEnable = 0, g_appliedAct2 = 0, g_appliedItems = 0, g_appliedFurn = 0, g_appliedEquip = 0, g_dropped = 0;

		bool Gate() { return gates::Get().statePipe; }

		// This game is loading (a save, a cell through a load door, coc): the loading menu is up, or closed less than kLoadSettle ago. The engine
		// applies the plugin's and the save's state to references then (sp::LoadTime). Set by MenuSink (the UI thread), read by the sinks.
		std::atomic<bool>   g_loadingMenu{ false };
		std::atomic<double> g_loadingEnd{ -1e9 };
		std::atomic<double> g_screenUp{ -1e9 }, g_screenDown{ -1e9 };  // (r1050) the last loading screen seen from its start to its end
		std::atomic<std::uint32_t> g_loadGen{ 0 };  // loading menus opened (the game thread re-baselines what it polls once per load)
		std::uint32_t       g_loadGenSeen = 0;      // (game thread)
		bool GameLoading() { return g_loadingMenu.load() || Now() - g_loadingEnd.load() < sp::kLoadSettle; }
		// (game thread) after a load (a save, a load door) every reference's state is the save's again: what the enabled poll last saw is
		// forgotten, so the next sighting is a baseline (the ledger's value put over it), never a change (a save's disabled ref read as "a script")
		void Rebaseline()
		{
			if (const auto gen = g_loadGen.load(); gen != g_loadGenSeen) {
				g_loadGenSeen = gen;
				g_enabledSeen.clear();
				ForgetScans("a loading screen");
			}
		}

		sp::Causer CauserOf(RE::TESObjectREFR* a_by)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!a_by) {
				return {};
			}
			if (a_by == player) {
				return { sp::CauserKind::kMyPlayer, true, a_by->GetFormID() };
			}
			if (avatars::IsBody(a_by)) {
				return { sp::CauserKind::kAvatar, false, a_by->GetFormID() };
			}
			if (auto* a = a_by->As<RE::Actor>()) {
				const auto f = a->GetFormID();
				const bool rep = npcs::IsReplica(a) || (f >= 0xFF000000u && npcs::IsReplica(spawns::AnyNetId(a)));
				return { sp::CauserKind::kActor, !rep, f < 0xFF000000u ? f : spawns::AnyNetId(a) };
			}
			return {};  // a lever, a trigger, a script's reference: no actor did it
		}

		// ... and back: the reference this game shows for it (our player, a mate's body, the NPC)
		RE::TESObjectREFR* TargetRef(std::uint32_t a_v)
		{
			if ((a_v & 0xFF000000u) == sp::kPlayerTarget) {
				const auto id = static_cast<std::uint16_t>(a_v & 0xFFFF);
				return id == net::MyId() ? RE::PlayerCharacter::GetSingleton() : avatars::BodyOf(id);
			}
			return spawns::RefOf(a_v);  // (r1011: a fight whose target is a character the server made was shown by no game)
		}

		std::uint32_t CellOf(RE::TESObjectREFR* a_ref)
		{
			auto* c = a_ref ? a_ref->GetParentCell() : nullptr;
			return c ? c->GetFormID() : 0;
		}

		bool IsLoadDoor(RE::TESObjectREFR* a_ref)
		{
			auto* tp = a_ref ? a_ref->extraList.GetByType<RE::ExtraTeleport>() : nullptr;
			return tp && tp->teleportData;
		}

		void Push(Obs a_o)
		{
			std::scoped_lock l(g_lock);
			if (g_obs.size() < kQueueCap) {
				g_obs.push_back(a_o);
			} else {
				++g_dropped;
			}
		}

		// (r882) the theft witness path (StatePipeCombat + NpcPuppet: this game's engine judged who saw a theft and angered them) is
		// retired with NpcPuppet: the server's crime rules decide a theft's witnesses (r880 category 7)

		namespace traps
		{
			void NoteActivate(RE::TESObjectREFR* a_what, RE::TESObjectREFR* a_by);  // (below: the activate sink tells it a trigger fired)
			void Forget();
		}
		namespace dest
		{
			void Forget();    // (below: a new run of the server)
			void Reloaded();  // (below: a save loaded here)
		}
		namespace mark
		{
			void Forget();    // (below: a new run of the server; r1093)
			void Reloaded();  // (below: a save loaded here; r1093)
		}
		namespace usefact
		{
			void OursLocked(std::uint32_t a_form);  // (below: the activate sink tells it our player used a table activator; g_lock held)
			std::size_t Forget();  // (below: a new run of the server; r1097)
			void Reloaded();       // (below: a save loaded here; r1097)
		}
		namespace head
		{
			std::size_t Forget();  // (below; r1097)
		}
		namespace animfact
		{
			std::size_t Forget();  // (below; r1097)
		}

		struct Sinks final :
			RE::BSTEventSink<RE::TESOpenCloseEvent>,
			RE::BSTEventSink<RE::TESLockChangedEvent>,
			RE::BSTEventSink<RE::TESDeathEvent>,
			RE::BSTEventSink<RE::TESActivateEvent>,
			RE::BSTEventSink<RE::TESCellAttachDetachEvent>,
			RE::BSTEventSink<RE::TESResetEvent>,
			RE::BSTEventSink<RE::TESFurnitureEvent>,
			RE::BSTEventSink<RE::TESEquipEvent>
		{
			using C = RE::BSEventNotifyControl;

			C ProcessEvent(const RE::TESEquipEvent* a_e, RE::BSTEventSource<RE::TESEquipEvent>*) override
			{
				auto* a = a_e && a_e->actor ? a_e->actor->As<RE::Actor>() : nullptr;
				if (!a || a == RE::PlayerCharacter::GetSingleton() || avatars::IsBody(a) || a->GetFormID() >= 0xFF000000u) {
					return C::kContinue;  // (players' gear: Loadouts; runtime actors have no shared id here)
				}
				// (the hand is read on the game thread a moment later: the engine fills it after this event)
				Push({ sp::Cls::kEquip, a->GetFormID(), -1, {}, !npcs::IsReplica(a), replica::SpaceOf(a), CellOf(a), Now() });
				return C::kContinue;
			}

			C ProcessEvent(const RE::TESFurnitureEvent* a_e, RE::BSTEventSource<RE::TESFurnitureEvent>*) override
			{
				auto* a = a_e && a_e->actor ? a_e->actor->As<RE::Actor>() : nullptr;
				auto* furn = a_e ? a_e->targetFurniture.get() : nullptr;
				if (!a || a == RE::PlayerCharacter::GetSingleton() || avatars::IsBody(a) || a->GetFormID() >= 0xFF000000u) {
					return C::kContinue;  // (players' seats are arbitration's lease; runtime actors have no shared id here)
				}
				const bool enter = !a_e->type.any(RE::TESFurnitureEvent::FurnitureEventType::kExit);  // (kEnter is 0: test for the exit)
				const auto value = enter && furn ? quests::ToServer(furn->GetFormID()) : 0u;
				Push({ sp::Cls::kFurn, a->GetFormID(), static_cast<std::int32_t>(value), {}, !npcs::IsReplica(a), replica::SpaceOf(a), CellOf(a), Now() });
				return C::kContinue;
			}


			C ProcessEvent(const RE::TESOpenCloseEvent* a_e, RE::BSTEventSource<RE::TESOpenCloseEvent>*) override
			{
				auto* ref = a_e ? a_e->ref.get() : nullptr;
				auto* base = ref ? ref->GetBaseObject() : nullptr;
				if (!ref || !base || !base->Is(RE::FormType::Door) || IsLoadDoor(ref)) {
					return C::kContinue;  // (load doors are party travel's; containers' lids are a menu's pose)
				}
				const auto form = quests::ToServer(ref->GetFormID());
				if (form) {
					Obs o{ sp::Cls::kDoor, form, a_e->opened ? 1 : 0, CauserOf(a_e->activeRef.get()), false, replica::SpaceOf(ref), CellOf(ref), Now() };
					o.loadTime = sp::LoadTime(o.cls, o.causer, ref->Is3DLoaded(), GameLoading());
					Push(o);
				}
				return C::kContinue;
			}

			C ProcessEvent(const RE::TESLockChangedEvent* a_e, RE::BSTEventSource<RE::TESLockChangedEvent>*) override
			{
				auto* ref = a_e ? a_e->lockedObject.get() : nullptr;
				const auto form = ref ? quests::ToServer(ref->GetFormID()) : 0;
				if (!form) {
					return C::kContinue;
				}
				sp::Causer by{};
				{
					std::scoped_lock l(g_lock);
					if (auto it = g_usedBy.find(form); it != g_usedBy.end()) {
						const double age = Now() - it->second.second;
						if (age < (it->second.first.kind == sp::CauserKind::kMyPlayer ? kLockBy : kActBy)) {
							by = it->second.first;  // (a lock has no causer of its own: the last to use it, if lately)
						}
					}
				}
				// (a load fires this for every lock it sets up, in attached cells and not: the plugin's lock, then the save's over it. Not a change.)
				Obs o{ sp::Cls::kLock, form, ref->IsLocked() ? 1 : 0, by, false, replica::SpaceOf(ref), CellOf(ref), Now() };
				o.loadTime = sp::LoadTime(o.cls, o.causer, ref->Is3DLoaded(), GameLoading());
				Push(o);
				return C::kContinue;
			}

			C ProcessEvent(const RE::TESDeathEvent* a_e, RE::BSTEventSource<RE::TESDeathEvent>*) override
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				auto* victim = a_e && a_e->dead && a_e->actorDying ? a_e->actorDying->As<RE::Actor>() : nullptr;
				if (!victim || victim == player || avatars::IsBody(victim) || victim->IsPlayerTeammate() || victim->IsSummonedByPlayer()) {
					return C::kContinue;
				}
				const auto f = victim->GetFormID();
				const auto wire = f < 0xFF000000u ? f : (gates::Get().netIds ? spawns::AnyNetId(victim) : 0u);
				if (!wire) {
					return C::kContinue;
				}
				const bool rep = npcs::IsReplica(victim) || (f >= 0xFF000000u && npcs::IsReplica(wire));
				Push({ sp::Cls::kDeath, wire, 1, CauserOf(a_e->actorKiller.get()), !rep, replica::SpaceOf(victim), CellOf(victim), Now() });
				return C::kContinue;
			}

			C ProcessEvent(const RE::TESActivateEvent* a_e, RE::BSTEventSource<RE::TESActivateEvent>*) override
			{
				auto* what = a_e ? a_e->objectActivated.get() : nullptr;
				const auto form = what ? quests::ToServer(what->GetFormID()) : 0;
				traps::NoteActivate(what, a_e ? a_e->actionRef.get() : nullptr);
				if (form) {
					auto*      byRef = a_e->actionRef.get();
					auto       by = CauserOf(byRef);
					const auto now = Now();
					auto*      base = what->GetBaseObject();
					if (!sp::UseCounts(gates::Get().bodyUsesNoDoor, by, base && base->Is(RE::FormType::Door))) {
						return C::kContinue;  // (r1045: the door refuses this press, Arbitration.cpp DoorThunk: our player's own use of it stands)
					}
					std::scoped_lock l(g_lock);
					if (by.kind == sp::CauserKind::kNone && byRef && now - g_lastActorUse.at < 5.0 && what->GetPosition().GetDistance(g_lastActorUse.pos) < 4096.0f) {
						by = g_lastActorUse.by;  // (chained: a lever's script activating its portcullis is the lever's user's doing)
					} else if (by.kind != sp::CauserKind::kNone) {
						g_lastActorUse = { by, now, what->GetPosition() };
					}
					g_usedBy[form] = { by, now };
					if (byRef && byRef == RE::PlayerCharacter::GetSingleton()) {
						usefact::OursLocked(form);  // (round 292: a `use` table activator our own player pulled)
					}
					if (auto* kids = what->extraList.GetByType<RE::ExtraActivateRefChildren>()) {  // (what the activation drives: XAPR)
						for (auto* k : kids->children) {
							auto* kr = k ? k->activateRef.get().get() : nullptr;
							if (const auto kf = kr ? quests::ToServer(kr->GetFormID()) : 0) {
								g_usedBy[kf] = { by, now };
							}
						}
					}
					while (g_usedBy.size() > 4096) {
						g_usedBy.erase(g_usedBy.begin());  // (bounded: the oldest form id goes; a stale causer only costs a cell owner's report)
					}
				}
				return C::kContinue;
			}

			C ProcessEvent(const RE::TESCellAttachDetachEvent* a_e, RE::BSTEventSource<RE::TESCellAttachDetachEvent>*) override
			{
				auto* ref = a_e && a_e->attached ? a_e->reference.get() : nullptr;
				auto* base = ref ? ref->GetBaseObject() : nullptr;
				if (base && (base->Is(RE::FormType::Door) || base->Is(RE::FormType::Container) || base->Is(RE::FormType::Activator))) {
					if (const auto form = quests::ToServer(ref->GetFormID())) {
						std::scoped_lock l(g_lock);
						if (g_loads.size() < kQueueCap) {
							g_loads.push_back({ form, false, replica::SpaceOf(ref), CellOf(ref) });
						}
					}
				} else if (base && base->Is(RE::FormType::NPC) && ref != RE::PlayerCharacter::GetSingleton() && ref->GetFormID() < 0xFF000000u) {
					// an actor's 3D: its death fact (keyed by the death sink's wire id, the form) is held again here, whatever DeathRelay's holder let go
					std::scoped_lock l(g_lock);
					if (g_loads.size() < kQueueCap) {
						g_loads.push_back({ ref->GetFormID(), false, replica::SpaceOf(ref), CellOf(ref), true });
					}
				}
				return C::kContinue;
			}

			C ProcessEvent(const RE::TESResetEvent* a_e, RE::BSTEventSource<RE::TESResetEvent>*) override
			{
				auto* ref = a_e ? a_e->object.get() : nullptr;
				if (const auto form = ref ? quests::ToServer(ref->GetFormID()) : 0) {
					std::scoped_lock l(g_lock);
					if (g_loads.size() < kQueueCap) {
						g_loads.push_back({ form, true, replica::SpaceOf(ref), CellOf(ref) });
					}
				}
				return C::kContinue;
			}
		};
		Sinks g_sinks;

		// (StatePipeCombat) our player is in combat by the shared facts: an NPC whose AI runs somewhere has us as its target (its owner's
		// fact, cleared when it stops fighting or its AI stops running anywhere). The same for every player whatever one game's AI keeps.
		std::atomic<bool> g_factsInCombat{ false };

		struct MenuSink final : RE::BSTEventSink<RE::MenuOpenCloseEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::MenuOpenCloseEvent* a_e, RE::BSTEventSource<RE::MenuOpenCloseEvent>*) override
			{
				if (a_e && a_e->menuName == RE::LoadingMenu::MENU_NAME) {
					if (a_e->opening) {
						if (!g_loadingMenu.load()) {
							g_screenUp = Now();
						}
						g_loadingMenu = true;
						++g_loadGen;
					} else {
						if (g_loadingMenu.load()) {
							g_screenDown = Now();
						}
						g_loadingEnd = Now();
						g_loadingMenu = false;
					}
				}
				if (a_e && a_e->opening && gates::Get().statePipeCombat && a_e->menuName == RE::SleepWaitMenu::MENU_NAME && g_factsInCombat.load()) {
					auto* pl = RE::PlayerCharacter::GetSingleton();
					if (pl && !pl->IsInCombat()) {  // (our engine forgot; the party's facts say an enemy is on us: as for a lone player, no rest)
						if (auto* q = RE::UIMessageQueue::GetSingleton()) {
							q->AddMessage(RE::SleepWaitMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
						}
						RE::SendHUDMessage::ShowHUDMessage("You cannot rest with enemies nearby");
						logger::info("statepipe: rest refused: an NPC fights us by the party's facts (our engine shows no combat)");
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		MenuSink g_menuSink;

		// A new run of the server (its epoch changed): what was waiting to be shown here came from the old run's ledger.
		void ForgetOldEpoch()
		{
			if (const auto e = g_mirror.Stats().epochs; e != g_epochsSeen) {
				g_epochsSeen = e;
				logger::info("statepipe: a new run of the server: the old ledger forgotten here ({} states were waiting to be shown)", g_want.size());
				g_want.clear();
				g_drift.clear();
				g_driftWas.clear();
				leveledpick::Forget();  // (picks not shown yet: the new run tells them again)
				traps::Forget();  // (a fresh run: its springings are counted from its ledger; the gym reloads the save with it)
				dest::Forget();  // (round 353: the old run's stages are not this run's; a web whole again in the new run is told and cut again)
				mark::Forget();  // (r1093: the old run's party's map markers are not this run's)
				brawl::bodies::ForgetOldRun();  // (the body view's clock is the old run's ticks: a new run's start again from 0)
				npcs::ForgetRefusedDeaths();  // (r940: the old run's refusals; the new run's ledger says who is dead)
				deathrelay::ForgetOldRun();  // (its deaths held for actors not in memory yet came from that ledger too)
				if (newrun::On()) {  // (r1097: here and not at the welcome: these are the `state` facts, dropped in order with the new run's first)
					newrun::Dropped("statepipe use", usefact::Forget());
					newrun::Dropped("statepipe head", head::Forget());
					newrun::Dropped("statepipe anim", animfact::Forget());
					newrun::Dropped("statepipe told", g_nearTold.size() + g_resetTold.size() + g_handSeen.size() + g_ownFightTold.size() + g_unshown.size());
					g_nearTold.clear(), g_resetTold.clear(), g_handSeen.clear(), g_ownFightTold.clear(), g_unshown.clear();  // (told to the old run: news to this one)
				}
				// (mq-run round 162, [Experimental] BountyRerunConform) our crime state as the old run's ledger had it is put right by the new
				// run's: the conform is owed again (a gym fresh start's load that raced the restart conformed to the old run's bounty facts)
				if (gates::Get().bountyRerunConform) {
					g_bounty.NewRun();
					logger::info("statepipe: a new run of the server: our crime state is conformed to its ledger again once it is replayed");
				}
				// the old run's combat targets too: the new run tells the fights it has (kTarget set), and one it never had is never unset. Kept,
				// a puppet fought on here after the restart: batch-1117-0309, Delphine (melee-npc-hits-player) still fighting a stand-in all
				// through race-talk's fresh start, so no game could talk to her (TESNPC::Activate talks to no one fighting)
				if (!g_targets.empty()) {
					logger::info("statepipe: {} combat target(s) of the old run forgotten (puppets stop those fights here)", g_targets.size());
					g_targets.clear();
				}
			}
		}

		void Send(const std::string& a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(sp::kNs), a_name, a_payload };
			net::SendReliable(sk::net::Encode(m));
		}


		// ---- traps (docs/design/traps.md; StatePipeTraps) -------------------------------------------------------------------------------
		// A trap is world state the server decides. Every trap trigger near our player (a reference running a TrapTriggerBase script: the
		// extracted scripts' 20 descendants that fire their activate children on OnTriggerEnter/Leave, less the puzzles and levers) has its
		// activation blocked here, so its script's `Activate(self)` reaches no child: this game's engine never springs a trap on its own (the
		// trap hall's batch-1118-1902: each game's engine sprang its linkers from its own copy of the players' bodies, one game's showed them
		// shut while the others' swung). The blocked activation still raises TESActivateEvent (that is how a script's OnActivate runs), so the
		// self-activation is seen here: who set it off is the script's lastTriggerRef, and the one rule attributes it (our player: we tell; a
		// mate's body: their game tells; an NPC: the game that runs its AI; nothing: every game, the count dedups). The server takes the first
		// report of springing n+1 once and tells every game (the reporter too: never optimistic); each then runs the trigger's activation
		// (default processing: every child, its own delays) at the moment the set arrives, so the blade, wall, rocks or ram move together.
		void Observe(const Obs& a_obs);                                                       // (below)
		void Queue(const char* a_native, std::uint32_t a_target, std::vector<CmdArg> a_args);  // (below)
		void Want_(sp::Cls a_c, std::uint32_t a_subject, std::int32_t a_v);                   // (below; r744: Observe's setup put-back)

		// (mq-run round 292, ActivatorFacts) an activator whose script acts only for the local player (`akActionRef == Game.GetPlayer()`:
		// Karthspire's plate-puzzle chain 000511A4 marks the puzzle solved and puts the fire tiles out only in the puller's game) is a party
		// fact (class `use`, state class 19; the table sk/net/UseFacts.h, generated from tools/linux/use_facts.json). Ours: our own player's
		// activation of a table reference (the activate sink) is told once. The ledger's: every game whose player did not pull it runs the
		// activation as its own player (ActivateRef, the call Doors.cpp makes for a server-told rotor turn), so the script's player check
		// passes there too: exactly once per game, only while the reference's 3D is loaded (held otherwise, and looked at again each pass, so
		// after a cell load), never in the game whose player pulled it. No pointer is kept: the reference is looked up by id each pass. No
		// headset assumption: the activation is the engine's, by the player whatever its input.
		namespace usefact
		{
			newrun::UseBook g_uses;  // (under g_lock; NewRunRules.h, r1097) ours, told, the ledger's, applied here, and those of the run before
			std::uint64_t                     g_toldN = 0, g_appliedN = 0;

			void OursLocked(std::uint32_t a_form)
			{
				if (sk::net::usefacts::InTable(a_form)) {
					g_uses.Ours(a_form);  // (not our own apply's activation, which is the ledger's, not our player's pull)
				}
			}

			void Want(std::uint32_t a_form)
			{
				std::scoped_lock l(g_lock);
				g_uses.want.insert(a_form);
			}

			std::size_t Forget()
			{
				std::scoped_lock l(g_lock);
				return g_uses.NewRun();
			}

			void Reloaded()
			{
				std::scoped_lock l(g_lock);
				g_uses.Loaded();
			}

			void Run(double a_now)
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (!player) {
					return;
				}
				std::vector<std::uint32_t> tell, apply;
				{
					std::scoped_lock l(g_lock);
					tell = g_uses.Tell();
					apply = g_uses.Due();
				}
				for (const auto form : tell) {
					auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(form));
					auto* at = ref ? ref : static_cast<RE::TESObjectREFR*>(player);
					++g_toldN;
					logger::info("use fact: our player used {:08X}: told ({} so far)", form, g_toldN);
					Observe(Obs{ sp::Cls::kUse, form, 1, CauserOf(player), false, replica::SpaceOf(at), CellOf(at), a_now });
				}
				for (const auto form : apply) {
					auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(form));
					if (!ref) {
						unresolved::Ref("state set use", form, unresolved::kPlaced, "held, used once it is here");
					}
					if (!ref || !ref->Is3DLoaded() || ref->IsDisabled()) {
						continue;  // (held: never while unloaded; looked at again next pass, so after its cell loads)
					}
					{
						std::scoped_lock l(g_lock);
						if (!g_uses.Apply(form)) {
							continue;  // (our player pulled it meanwhile; or applied already)
						}
					}
					const bool ok = ref->ActivateRef(player, 0, nullptr, 1, false);  // (g_lock not held: the engine sends TESActivateEvent at once)
					++g_appliedN;
					logger::info("use fact: {:08X} used by a party member (the server's fact): activated here as our player: {} ({} so far)", form,
						ok ? "done" : "refused", g_appliedN);
				}
			}
		}

		// (mq-run round 247; always since r721, it was [Experimental] DestructibleFacts) destructibles' stages as the server's facts (class
		// `dest`, Merge::Forward). Off-switch: the server's SK_DEST_FACTS=0 (every report denied, nothing ledgered, so nothing applied here)
		namespace dest
		{
			constexpr double kStepEvery = 0.05;  // one DamageObject(1) per reference this often while it is behind the ledger
			constexpr int    kMaxSteps = 4000;   // then it is given up (logged): its health is past what one point a step reaches
			constexpr float  kNear = 4096.0f;    // statepipe.rs DEST_NEAR: our player's blow is told only from this near

			std::unordered_map<std::uint32_t, std::int32_t> g_engine;  // server form -> the stage this engine's own event last said
			std::unordered_map<std::uint32_t, std::int32_t> g_want;    // server form -> the ledger's stage
			std::unordered_map<std::uint32_t, std::int32_t> g_steps;   // server form -> DamageObject steps sent towards g_want
			std::unordered_map<std::uint32_t, double>       g_next;
			std::deque<Obs>                                 g_told;    // (under g_lock) our player's advances, to tell
			std::uint64_t                                   g_toldN = 0, g_shownN = 0;

			void Want(std::uint32_t a_form, std::int32_t a_stage)
			{
				auto& w = g_want[a_form];
				w = (std::max)(w, a_stage);
			}

			// The engine's own word: a reference's destruction stage changed here (our blow, or our catching up to the ledger).
			struct Sink final : RE::BSTEventSink<RE::TESDestructionStageChangedEvent>
			{
				RE::BSEventNotifyControl ProcessEvent(const RE::TESDestructionStageChangedEvent* a_e, RE::BSTEventSource<RE::TESDestructionStageChangedEvent>*) override
				{
					auto* ref = a_e ? a_e->target.get() : nullptr;
					auto* player = RE::PlayerCharacter::GetSingleton();
					if (!ref || !player) {
						return RE::BSEventNotifyControl::kContinue;
					}
					const auto form = quests::ToServer(ref->GetFormID());
					if (!form) {
						return RE::BSEventNotifyControl::kContinue;
					}
					const auto stage = static_cast<std::int32_t>(a_e->newStage);
					std::scoped_lock l(g_lock);
					g_engine[form] = stage;
					const auto it = g_want.find(form);
					const bool ours = it == g_want.end() || stage > it->second;  // (at or below the ledger's: our own catching up, never news)
					if (ours && ref->GetPosition().GetDistance(player->GetPosition()) <= kNear) {
						g_told.push_back(Obs{ sp::Cls::kDest, form, stage, CauserOf(player), false, replica::SpaceOf(ref), CellOf(ref), Now() });
					}
					return RE::BSEventNotifyControl::kContinue;
				}
			};
			Sink g_sink;

			// Each frame: tell our player's advances, and bring each loaded reference behind the ledger forward one health point a step.
			void Run(double a_now)
			{
				std::deque<Obs> told;
				std::vector<std::pair<std::uint32_t, std::int32_t>> behind;
				{
					std::scoped_lock l(g_lock);
					told.swap(g_told);
					for (const auto& [form, want] : g_want) {
						const auto have = g_engine.contains(form) ? g_engine[form] : 0;
						if (have < want && a_now >= g_next[form] && g_steps[form] < kMaxSteps) {
							behind.emplace_back(form, want);
						}
					}
				}
				for (auto& o : told) {
					++g_toldN;
					logger::info("destructibles: our blow took {:08X} to stage {} (told; {} so far)", o.subject, o.value, g_toldN);
					Observe(o);
				}
				for (const auto& [form, want] : behind) {
					auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(form));
					if (!ref) {
						unresolved::Ref("state set dest", form, unresolved::kPlaced, "held, broken once it is here");
					}
					if (!ref || !ref->Is3DLoaded()) {
						continue;  // (held: applied when its cell loads here)
					}
					CmdArg one;
					one.kind = CmdArg::Kind::kFloat, one.f = 1.0f;
					Queue("ObjectReference.DamageObject", form, { one });
					std::scoped_lock l(g_lock);
					g_next[form] = a_now + kStepEvery;
					if (++g_steps[form] == kMaxSteps) {
						logger::warn("destructibles: {:08X} still behind the ledger's stage {} after {} steps: given up", form, want, kMaxSteps);
					}
				}
			}

			// (round 353) A new run of the server: nothing of the old run's ledger or of what this engine said under it stands.
			void Forget()
			{
				std::scoped_lock l(g_lock);
				g_want.clear(), g_engine.clear(), g_steps.clear(), g_next.clear(), g_told.clear();
			}

			// (round 353) A save loaded here: the world is the save's again, so what this engine's events said before the load is void.
			// The ledger's stages stand and are applied again (a reference the save already holds destroyed takes the steps to no effect).
			void Reloaded()
			{
				std::scoped_lock l(g_lock);
				g_engine.clear(), g_steps.clear(), g_next.clear(), g_told.clear();
			}

			// A line per stage this game reached that the ledger holds (the gym's agree_log reads it).
			void Shown(std::uint32_t a_form, std::int32_t a_stage)
			{
				++g_shownN;
				logger::info("destructibles: {:08X} stage {} is the server's (shown here when loaded)", a_form, a_stage);
			}
		}

		// (mq-run round 270, HeadFacts) an actor's head off is the server's fact (class `head`, the server's word only): the engine's own
		// Actor::Decapitate (CommonLib RE::Actor::Decapitate, RELOCATION_ID(36631, 37639); VR 0x1405FAC70, docs/re/IDLES.md: the race's
		// decapitation armour on, the head limb gone, the blood) on our copy of the actor, once its 3D is loaded, and again after each new
		// load of its 3D (a cell reload rebuilds the head). No headset assumption.
		namespace head
		{
			std::unordered_set<std::uint32_t>                  g_want;     // (under g_lock) server forms whose head is off
			std::unordered_map<std::uint32_t, std::uintptr_t>  g_applied;  // server form -> the 3D root it was applied on (identity only, never read)
			std::uint64_t                                      g_appliedN = 0;

			void Want(std::uint32_t a_form)
			{
				std::scoped_lock l(g_lock);
				g_want.insert(a_form);
			}

			std::size_t Forget()  // (g_applied stands: the head is off the 3D that is here)
			{
				std::scoped_lock l(g_lock);
				const auto n = g_want.size();
				g_want.clear();
				return n;
			}

			void Run()
			{
				std::vector<std::uint32_t> want;
				{
					std::scoped_lock l(g_lock);
					want.assign(g_want.begin(), g_want.end());
				}
				for (const auto form : want) {
					auto* actor = spawns::ActorOf(form);  // (r1011: one the server made by its NetId too)
					auto* root3d = actor && actor->Is3DLoaded() ? actor->Get3D() : nullptr;
					if (!actor) {
						unresolved::Ref("state set head", form, unresolved::kAnyActor, "held, shown once it is here", true);
					}
					if (!root3d) {
						g_applied.erase(form);  // (held: applied when it loads here)
						continue;
					}
					const auto id = reinterpret_cast<std::uintptr_t>(root3d);
					if (const auto it = g_applied.find(form); it != g_applied.end() && it->second == id) {
						continue;
					}
					g_applied[form] = id;
					const bool ok = actor->Decapitate();
					++g_appliedN;
					logger::info("head: {:08X}'s head is off (the server's fact): Actor::Decapitate {} ({} so far)", form, ok ? "done" : "returned false", g_appliedN);
				}
			}
		}

		// (mq-run round 276, PartyMarks) the map markers the party discovered are the server's facts (class `mark`, state class 18): every
		// game's map offers the same fast travel destinations. Ours: a can-travel marker that appears on our player's map after the first
		// look (the save's own set is the server's seed, from `seen`) is told once (again after kRetell while the ledger lacks it: the
		// server refuses a report from too far, and our player may come nearer). The ledger's: applied by the engine's own Papyrus native
		// ObjectReference.AddToMap(abAllowFastTravel = true) (the quests' own call; the marker shown and can-travel), queued through the
		// story's engine command path. Map markers are persistent references: no 3D needed. No headset assumption.
		namespace mark
		{
			constexpr double kPollEvery = 2.0;

			partymap::Book g_book;  // (under g_lock; PartyMapRules.h, r1093: a new run of the server and a save loaded are its events)
			double         g_next = 0.0;
			std::uint64_t  g_toldN = 0, g_putN = 0;

			void Want(std::uint32_t a_form)
			{
				std::scoped_lock l(g_lock);
				g_book.want.insert(a_form);
			}

			void Forget()
			{
				std::scoped_lock l(g_lock);
				const auto n = g_book.want.size();
				g_book.NewRun(gates::Get().marksNewRun);
				logger::info("party map: a new run of the server: {} marker(s) of the last one's party {}", n, gates::Get().marksNewRun ? "forgotten here" : "KEPT (MarksNewRun=0)");
			}

			void Reloaded()
			{
				std::scoped_lock l(g_lock);
				g_book.Loaded(gates::Get().marksNewRun);
				g_next = 0.0;
			}

			void Run(double a_now)
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (!player || a_now < g_next) {
					return;
				}
				g_next = a_now + kPollEvery;
				partymap::Set mine;
				const auto& list = REL::Module::IsVR() ? player->GetVRPlayerRuntimeData()->currentMapMarkers : player->GetPlayerRuntimeData().currentMapMarkers;
				for (const auto& h : list) {
					auto ref = h.get();
					const auto* x = ref ? ref->extraList.GetByType<RE::ExtraMapMarker>() : nullptr;
					if (!x || !x->mapData || !x->mapData->flags.any(RE::MapMarkerData::Flag::kCanTravelTo)) {
						continue;
					}
					if (const auto form = quests::ToServer(ref->GetFormID())) {
						mine.insert(form);
					}
				}
				partymap::Book::Todo todo;
				{
					std::scoped_lock l(g_lock);
					todo = g_book.Step(mine, a_now);
				}
				if (todo.first) {
					logger::info("party map: {} markers on our map at the first look (the save's own; the server seeds from seen)", mine.size());
				}
				for (const auto form : todo.tell) {
					++g_toldN;
					logger::info("party map: our player discovered {:08X}: told ({} so far)", form, g_toldN);
					Observe(Obs{ sp::Cls::kMark, form, 1, CauserOf(player), false, replica::SpaceOf(player), CellOf(player), Now() });
				}
				for (const auto form : todo.put) {
					if (!RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(form))) {
						unresolved::Ref("state set mark", form, unresolved::kPlaced, "asked again every minute");
					}
					++g_putN;
					sk::net::CmdArg fast;
					fast.kind = sk::net::CmdArg::Kind::kBool, fast.i = 1;
					Queue("ObjectReference.AddToMap", form, { fast });
					logger::info("party map: {:08X} is the party's: ObjectReference.AddToMap(true) ({} so far)", form, g_putN);
				}
			}
		}

		namespace traps
		{
			constexpr std::array<const char*, 13> kTriggerScripts{ "PressurePlate", "PressureReleasePlate", "Tripwire", "TrapTriggerBase", "TrapTriggerHinge",
				"TrapTriggerTimeInterval", "SpringTrap", "TrapFirePlate", "TrapRiggedBeam", "DLC1TrapInfectedBones", "DLC1TrapPoisonBloom",
				"DLC2VahlokstombTrapPlateScript", "dunSerpentsBluffPressurePlate" };
			constexpr double kScanEvery = 1.0;
			constexpr double kStepGap = 0.3;  // two springings owed at once (a replay) are run this far apart, each its own activation

			std::unordered_set<RE::FormID>                      g_trigger, g_notTrigger;  // (local form ids; bounded)
			std::unordered_map<std::uint32_t, std::int32_t>     g_applied;                // server subject (the root) -> springings run here
			std::unordered_map<std::uint32_t, std::int32_t>     g_reported;               // root -> the highest springing we told
			std::unordered_map<std::uint32_t, std::int32_t>     g_due;                    // root -> the ledger's count, to run here
			std::unordered_map<std::uint32_t, double>           g_dueNext;                // root -> not before (kStepGap)
			std::deque<RE::FormID>                              g_fired;                  // (under g_lock) triggers that activated themselves
			bool                                                g_applying = false;
			std::uint64_t                                       g_blockedN = 0, g_firedN = 0, g_toldN = 0, g_sprungN = 0;
			double                                              g_nextScan = 0.0;
			// The triggers this game holds blocked, for the Papyrus BlockActivation native below (any thread: its own lock). A trigger's own
			// script may unblock itself to fire: Tripwire's Active state runs BlockActivation(false), Activate(self), BlockActivation(true), and
			// TrapTriggerBase's OnActivate does the same for a trigger another reference activates. With the block lifted the engine's default
			// ran its children in every game that saw a body cross it, each at its own moment (batch-1119-0044 nav-trap-hall-full: tripwire
			// 0006F67B "fired before it was blocked" in the host's game at 53:36.07 for its player, in Bjorn's at 53:40.25 and Freya's at
			// 53:41.15 for the host's body: the blade swung three times, once per screen). So the native keeps a held trigger blocked.
			std::mutex                                          g_heldLock;
			std::unordered_set<RE::FormID>                      g_held, g_keptSaid;       // (under g_heldLock; bounded)
			std::atomic<std::uint64_t>                          g_keptN{ 0 };
			// trigger (server form) -> when it last fired here (any body's step, told or not) or was run here (the server's springing): the
			// pilot's crossing gate holds from the engine's own moment, not its guess of a step (TrapsJson; batch-1119-0044: the gate's
			// footprint step came 8-9 s before the engine's, the hold ran out before the trigger, and the bot walked on into the darts at
			// 0006F018 and the rocks past tripwire 0006F66B)
			std::unordered_map<std::uint32_t, double>           g_lastFire;

			void NoteFire(std::uint32_t a_trigger, double a_now)
			{
				if (g_lastFire.size() > 256) {
					g_lastFire.clear();
				}
				g_lastFire[a_trigger] = a_now;
			}

			void Hold(RE::FormID a_trigger)
			{
				std::scoped_lock l(g_heldLock);
				if (g_held.size() > 16384) {
					g_held.clear();  // (bounded: the next scan holds the ones near us again)
				}
				g_held.insert(a_trigger);
			}

			// (any thread) the Papyrus ObjectReference.BlockActivation, in place of the engine's: a held trap trigger stays blocked
			void BlockActivationNative(RE::TESObjectREFR* a_self, bool a_blocked)
			{
				if (!a_self) {
					return;
				}
				if (!a_blocked) {
					const auto f = a_self->GetFormID();
					bool       held = false, say = false;
					{
						std::scoped_lock l(g_heldLock);
						held = g_held.contains(f);
						say = held && g_keptSaid.size() < 4096 && g_keptSaid.insert(f).second;
					}
					if (held) {
						++g_keptN;
						if (say) {
							logger::info("traps: trigger {:08X}'s script unblocked it: kept blocked (the server decides its springings)", quests::ToServer(f));
						}
						return;
					}
				}
				a_self->SetActivationBlocked(a_blocked);
			}

			RE::BSTSmartPointer<RE::BSScript::Object> Script(RE::TESObjectREFR* a_ref)
			{
				auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
				auto* policy = vm ? vm->GetObjectHandlePolicy() : nullptr;
				RE::BSTSmartPointer<RE::BSScript::Object> obj;
				if (!a_ref || !policy) {
					return obj;
				}
				const auto handle = policy->GetHandleForObject(static_cast<RE::VMTypeID>(a_ref->GetFormType()), a_ref);
				if (!handle) {
					return obj;
				}
				for (const char* name : kTriggerScripts) {
					if (vm->FindBoundObject(handle, name, obj) && obj) {
						return obj;
					}
					obj.reset();
				}
				return obj;
			}

			bool IsTrigger(RE::TESObjectREFR* a_ref)
			{
				auto* b = a_ref ? a_ref->GetBaseObject() : nullptr;
				if (!b || !b->Is(RE::FormType::Activator)) {
					return false;
				}
				const auto f = a_ref->GetFormID();
				if (g_trigger.contains(f)) {
					return true;
				}
				if (g_notTrigger.contains(f)) {
					return false;
				}
				// (only a trigger that drives activate children: one with none, a dunProgressiveCombatScript "Trap Linker" of the trap hall, does its
				// work in its own script's OnActivate, which blocking does not hold: docs/design/traps.md "Not covered")
				auto*      kids = a_ref->extraList.GetByType<RE::ExtraActivateRefChildren>();
				const bool yes = kids && !kids->children.empty() && static_cast<bool>(Script(a_ref));
				auto&      set = yes ? g_trigger : g_notTrigger;
				if (set.size() > 16384) {
					set.clear();  // (bounded)
				}
				set.insert(f);
				return yes;
			}

			template <class F>
			void ForEachLink(RE::BSSimpleList<RE::REF_ACTIVATE_DATA*>& a_list, F a_f)
			{
				for (auto* d : a_list) {
					if (auto r = d ? d->activateRef.get() : RE::NiPointer<RE::TESObjectREFR>{}; r) {
						a_f(r.get());
					}
				}
			}

			// The trap's root, the fact's subject: the trigger's activate child with the lowest form id (two plates of one trap share it: a race
			// between them is one springing), or the trigger itself when it drives no child.
			RE::TESObjectREFR* Root(RE::TESObjectREFR* a_trigger)
			{
				RE::TESObjectREFR* best = nullptr;
				if (auto* kids = a_trigger->extraList.GetByType<RE::ExtraActivateRefChildren>()) {
					ForEachLink(kids->children, [&](RE::TESObjectREFR* k) {
						if (!best || k->GetFormID() < best->GetFormID()) {
							best = k;
						}
					});
				}
				return best ? best : a_trigger;
			}

			// ... and back: the trigger whose activation every game runs for that root (the root itself when it is one; else its activate parent
			// that is a trap trigger, the lowest form id: the same in every game, the plugin's data)
			RE::TESObjectREFR* TriggerOf(RE::TESObjectREFR* a_root)
			{
				if (IsTrigger(a_root)) {
					return a_root;
				}
				RE::TESObjectREFR* best = nullptr;
				if (auto* ps = a_root->extraList.GetByType<RE::ExtraActivateRef>()) {
					ForEachLink(ps->parents, [&](RE::TESObjectREFR* p) {
						if (IsTrigger(p) && (!best || p->GetFormID() < best->GetFormID())) {
							best = p;
						}
					});
				}
				return best;
			}

			// (the activate sink, any thread) a reference activated by itself: a trigger's script firing it (blocked or not)
			void NoteActivate(RE::TESObjectREFR* a_what, RE::TESObjectREFR* a_by)
			{
				if (a_what && a_what == a_by && !g_applying && gates::Get().statePipeTraps) {
					std::scoped_lock l(g_lock);
					if (g_fired.size() < 256) {
						g_fired.push_back(a_what->GetFormID());
					}
				}
			}

			// Each second: the trap triggers near our player blocked (a cell attached since the last scan, or a script that unblocked one)
			void Block(double a_now, RE::PlayerCharacter* a_player)
			{
				if (a_now < g_nextScan || !a_player->Is3DLoaded()) {
					return;
				}
				g_nextScan = a_now + kScanEvery;
				RE::TES::GetSingleton()->ForEachReferenceInRange(a_player, 8000.0f, [&](RE::TESObjectREFR* r) {
					if (r && IsTrigger(r)) {
						Hold(r->GetFormID());  // (its script's own BlockActivation(false) is kept from lifting it: BlockActivationNative)
						if (!r->IsActivationBlocked()) {
							r->SetActivationBlocked(true);
							++g_blockedN;
						}
					}
					return RE::BSContainer::ForEachResult::kContinue;
				});
			}

			// A trigger here set itself off: who did it (its script's lastTriggerRef), its root, and the springing we saw: told by the one rule.
			std::optional<Obs> Fired(RE::FormID a_trigger, double a_now)
			{
				auto* t = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_trigger);
				if (!t || !IsTrigger(t)) {
					return std::nullopt;
				}
				++g_firedN;
				NoteFire(quests::ToServer(a_trigger), a_now);
				RE::TESObjectREFR* by = nullptr;
				if (auto obj = Script(t)) {
					if (const auto* v = obj->GetProperty("lastTriggerRef"); v && v->IsObject()) {
						by = v->Unpack<RE::TESObjectREFR*>();
					}
				}
				auto*      root = Root(t);
				const auto subj = quests::ToServer(root->GetFormID());
				if (!subj) {
					return std::nullopt;
				}
				Hold(a_trigger);
				if (!t->IsActivationBlocked()) {
					t->SetActivationBlocked(true);  // (fired before the scan blocked it: its children ran here; told all the same, the others follow)
					logger::info("traps: trigger {:08X} fired before it was blocked here (its children ran in this game)", a_trigger);
				}
				Obs o{ sp::Cls::kTrap, subj, 0, CauserOf(by), false, replica::SpaceOf(t), CellOf(t), a_now };
				logger::info("traps: trigger {:08X} set off by {:08X} (root {:08X})", quests::ToServer(a_trigger), by ? by->GetFormID() : 0u, subj);
				return o;
			}

			// The springing this report names: one past what the ledger and our own unanswered reports have (a second report of ours before the
			// echo is our next springing, not a repeat of the first).
			std::int32_t Next(std::uint32_t a_root, std::optional<std::int32_t> a_ledger)
			{
				auto& r = g_reported[a_root];
				r = (std::max)(r, a_ledger.value_or(0)) + 1;
				return r;
			}

			// The server's count for a root: run the springings this game has not, once its trigger is here (a cell not attached waits for it)
			void Want(std::uint32_t a_root, std::int32_t a_n) { g_due[a_root] = (std::max)(g_due[a_root], a_n); }

			void Forget()
			{
				g_due.clear(), g_applied.clear(), g_reported.clear(), g_dueNext.clear();
			}

			void Unset(std::uint32_t a_root)
			{
				g_due.erase(a_root), g_applied.erase(a_root), g_reported.erase(a_root);  // (its cell reset: the engine's trap is fresh again)
			}

			void Run(double a_now)
			{
				for (auto it = g_due.begin(); it != g_due.end();) {
					const auto root = it->first;
					auto&      done = g_applied[root];
					done = (std::max)(done, it->second - 4);  // (a long replay: the last few springings run, not dozens of swings)
					if (done >= it->second) {
						it = g_due.erase(it);
						continue;
					}
					if (a_now < g_dueNext[root]) {
						++it;
						continue;
					}
					auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(root));
					if (!r) {
						unresolved::Ref("state set trap", root, unresolved::kPlaced, "held, sprung once it is here");
					}
					auto* cell = r ? r->GetParentCell() : nullptr;
					auto* t = r && cell && cell->IsAttached() ? TriggerOf(r) : nullptr;
					if (!t) {
						++it;  // (not here yet: run when its cell is attached)
						continue;
					}
					g_applying = true;
					t->SetActivationBlocked(false);
					const bool ok = t->ActivateRef(t, 0, nullptr, 1, true);  // (default processing: its children, as its script's Activate(self) would)
					t->SetActivationBlocked(true);  // (blocked again: the next step onto it is the server's to decide)
					g_applying = false;
					NoteFire(quests::ToServer(t->GetFormID()), a_now);
					++done;
					++g_sprungN;
					g_dueNext[root] = a_now + kStepGap;
					logger::info("traps: sprang {:08X} #{} here (trigger {:08X}{})", root, done, quests::ToServer(t->GetFormID()), ok ? "" : ", the engine refused");
					++it;
				}
			}
		}

		void Observe(const Obs& a_obs)
		{
			if (!Owns(a_obs.cls)) {
				return;
			}
			Obs a_o = a_obs;
			if (a_o.cls == sp::Cls::kTrap && sp::Attribute(a_o.cls, a_o.causer).report) {
				a_o.value = traps::Next(a_o.subject, g_mirror.Ledger(a_o.cls, a_o.subject));  // (the springing we saw: one past the ledger's and ours)
			}
			const bool serverClass = a_o.cls == sp::Cls::kFurn || a_o.cls == sp::Cls::kEquip || a_o.cls == sp::Cls::kDeath || a_o.cls == sp::Cls::kTarget;
			if (serverClass && npcs::IsServerDriven(a_o.subject)) {
				// the server simulates it: its seat, right hand, life and combat target are the server's facts (its sim writes them), and
				// every game is a puppet of them (statepipe.rs SERVER_CLASSES). Never told; a seat or hand shown otherwise here is drift, put
				// back to the server's. (The 2026-11-07 gym: one game's engine flickered Orgnar's seat 450228 -> 0 and told it, and the
				// others then put that 0 back over the server's seat every time he sat: on furniture in every game for 0 s.)
				const auto l = g_mirror.Ledger(a_o.cls, a_o.subject);
				if (l && *l != a_o.value && (a_o.cls == sp::Cls::kFurn || a_o.cls == sp::Cls::kEquip)) {
					const double grace = sp::kDriftGrace;
					g_drift[sp::Key(a_o.cls, a_o.subject)] = a_o.at + grace;
					logger::info("statepipe: {} {:08X}={} here, the server's NPC (the server has {}): drift (put back in {:.2f} s)", std::string(sp::Info(a_o.cls).name),
						a_o.subject, a_o.value, *l, grace);
				}
				return;
			}
			const char* why = "";
			auto        c = g_mirror.Observe(a_o.cls, a_o.subject, a_o.value, a_o.causer, a_o.space, a_o.cell, a_o.at, &why, a_o.subjectHere, false, false);
			const auto  cls = std::string(sp::Info(a_o.cls).name);
			if (!c) {
				logger::info("statepipe: {} {:08X}={} here, not told: {}", cls, a_o.subject, a_o.value, why);
				const auto  key = sp::Key(a_o.cls, a_o.subject);
				const auto  ledger = g_mirror.Ledger(a_o.cls, a_o.subject);
				const auto  back = sp::NotToldPutBack(a_o.cls, a_o.causer, a_o.value, ledger, g_mirror.Live(), g_mirror.Pending(a_o.cls, a_o.subject),
					gates::Get().bodyDoorPutBack, gates::Get().doorPutBackWhole);
				const auto  drift = [&](const char* a_who) {
					// (put back unless the one who really did it is in the ledger within the grace: r843, r1045)
					g_drift[key] = a_o.at + sp::kDriftGrace;
					g_driftWas[key] = *back;
					logger::info("statepipe: {} {:08X}={} here by {} ({:08X}), {} {}: drift (put back in {:.2f} s)", cls, a_o.subject, a_o.value, a_who, a_o.causer.form,
						ledger ? "the ledger has" : "no ledger value, before it", *back, sp::kDriftGrace);
				};
				if (sp::PuppetDrift(a_o.cls, a_o.causer, gates::Get().bodyDoorPutBack)) {
					if (back) {
						drift(a_o.causer.kind == sp::CauserKind::kAvatar ? "a player's body" : "a replica");
					}
				} else if (gates::Get().setupPutBack) {
					// (r744) the load's own setup (or the save's before the replay) is not news, and not ours to leave on screen either: the
					// ledger's value goes back on (sk/net/StatePipe.h Mirror::SetupUndo), as a want this game put on: after sp::kPutBackGrace,
					// held sp::kHold after the load. One already holding it puts it back itself. Before, the weapon racks of batch-1214-0204
					// (their trigger's OnTriggerEnter disabled each one 1.5 s after the load) stayed disabled against the ledger's 1 for 74 s.
					const auto k = sp::Key(a_o.cls, a_o.subject);
					if (const auto l = g_mirror.SetupUndo(a_o.cls, a_o.subject, a_o.value, a_o.causer, a_o.at); l && !g_want.contains(k)) {
						Want_(a_o.cls, a_o.subject, *l);
						g_want[k].put = true;
						logger::info("statepipe: {} {:08X}={} here is its load's own setup: the ledger's {} put back (SetupPutBack)", cls, a_o.subject, a_o.value, *l);
					} else if (!l && back) {
						drift("no one");
					}
				} else if (back) {
					drift("no one");
				}
				return;
			}
			c->scope = a_o.scope;
			const auto p = sp::Encode(*c);
			if (net::MyId() == 0) {
				if (g_out.size() < kOutCap) {
					g_out.push_back(p);  // (told once we are connected)
				}
			} else {
				Send("chg", p);
				++g_sent;
			}
			logger::info("statepipe: {} {:08X}={} here: told ({}; {})", cls, a_o.subject, a_o.value, why, p);
		}

		// (r565/r567, AnimFacts) the open/close state a server script left on an object by its animation alone (state class 21 `anim`, the
		// server's word only: Ustengrav's sprint gates). Played here by the engine's own Papyrus native ObjectReference.PlayAnimation of the
		// pair's event (sp::AnimEvent), queued through the story's engine command path, once the reference's 3D is loaded and has settled
		// kSettle s, and again after each new load of its 3D (the graph is rebuilt with it). One value is played once per load of its 3D:
		// a replay of the same fact (a join, a resume, a cell's re-send) is no second play. The 3D root's address is kept as an identity
		// only, never read; the reference is looked up again by its form each pass. No headset assumption.
		namespace animfact
		{
			constexpr double kSettle = 0.5;

			struct Shown
			{
				std::uintptr_t root = 0;      // the 3D it was seen on (identity only)
				double         seen = 0.0;    // when that 3D was first seen here
				std::int32_t   value = -1;    // the value played on it (-1: none yet)
			};
			std::unordered_map<std::uint32_t, std::int32_t> g_want;   // (under g_lock) server form -> the ledger's value
			std::unordered_map<std::uint32_t, Shown>        g_shown;  // (main thread) server form -> what this game showed on which load
			std::uint64_t                                   g_playedN = 0;

			void Want(std::uint32_t a_form, std::int32_t a_v)
			{
				std::scoped_lock l(g_lock);
				g_want[a_form] = a_v;
			}

			std::size_t Forget()  // (g_shown stands: what was played on the 3D that is here)
			{
				std::scoped_lock l(g_lock);
				const auto n = g_want.size();
				g_want.clear();
				return n;
			}

			void Run(double a_now)
			{
				std::vector<std::pair<std::uint32_t, std::int32_t>> want;
				{
					std::scoped_lock l(g_lock);
					want.assign(g_want.begin(), g_want.end());
				}
				for (const auto& [form, v] : want) {
					auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(form));
					auto* root3d = ref && ref->Is3DLoaded() ? ref->Get3D() : nullptr;
					if (!ref) {
						unresolved::Ref("state set anim", form, unresolved::kPlaced, "held, played once it is here");
					}
					if (!root3d) {
						g_shown.erase(form);  // (held: played when it loads here)
						continue;
					}
					const auto id = reinterpret_cast<std::uintptr_t>(root3d);
					auto&      sh = g_shown[form];
					if (sh.root != id) {
						sh = Shown{ id, a_now, -1 };  // (a new load of its 3D: its graph is new, the fact is played again)
					}
					if (sh.value == v || a_now - sh.seen < kSettle) {
						continue;
					}
					const auto ev = sp::AnimEvent(v);
					sh.value = v;
					if (!ev) {
						logger::warn("statepipe: anim {:08X}={}: no such open/close pair here (sk/net/StatePipe.h kAnimPairs): not shown", form, v);
						continue;
					}
					CmdArg a;
					a.kind = CmdArg::Kind::kString, a.str = std::string(*ev);
					EngineCmd c;
					c.native = "ObjectReference.PlayAnimation", c.target = form, c.args = { a };
					quests::OnCommand(std::move(c));
					++g_playedN;
					logger::info("statepipe: anim {:08X}={}: PlayAnimation \"{}\" (the server's fact; {} so far)", form, v, *ev, g_playedN);
				}
			}
		}

		// The ledger's value for a door or lock, to be shown here: applied the first frame the reference is here, held sp::kHold after its load.
		void Want_(sp::Cls a_c, std::uint32_t a_subject, std::int32_t a_v)
		{
			if (a_c == sp::Cls::kDeath) {
				if (a_v != 0) {
					deathrelay::Want(a_subject);  // (DeathRelay's holder: held until the actor is in memory, killed by the engine there)
					++g_appliedDeath;
				} else {
					deathrelay::Alive(a_subject);  // (DeathLedgerOwns: the ledger says alive: a death remembered here goes)
				}
				return;
			}
			if (a_c == sp::Cls::kFurn) {
				if (npcs::FurnitureFact(a_subject, quests::ToLocal(static_cast<std::uint32_t>(a_v)))) {  // (only a replica here: local AI decides its own)
					++g_appliedFurn;
				} else {
					unresolved::Ref("state set furn", a_subject, unresolved::kAnyActor,
						gates::Get().furnHeldUntilNamed ? "or not named by the server's list yet: held by the ledger's mirror, taken once named" : "or not named by the server's list yet: LOST", true);
				}
				return;
			}
			if (a_c == sp::Cls::kEquip) {
				g_want[sp::Key(a_c, a_subject)] = Want{ a_v };  // (ApplyWants: on its replica here, once it is loaded)
				return;
			}
			if (a_c == sp::Cls::kLvl) {
				leveledpick::Want(a_subject, static_cast<std::uint32_t>(a_v));  // (LeveledPick.cpp: this reference made the server's NPC_, once loaded)
				return;
			}
			if (a_c == sp::Cls::kHead) {
				if (a_v != 0) {
					head::Want(a_subject);  // (head::Run: Actor::Decapitate on our copy once its 3D is loaded)
				}
				return;
			}
			if (a_c == sp::Cls::kMark) {
				if (a_v != 0) {
					mark::Want(a_subject);  // (mark::Run: ObjectReference.AddToMap(true) when our map lacks it; never taken off)
				}
				return;
			}
			if (a_c == sp::Cls::kUse) {
				if (a_v != 0) {
					usefact::Want(a_subject);  // (usefact::Run: activated as our player once its 3D is loaded, unless our player pulled it)
				}
				return;
			}
			if (a_c == sp::Cls::kDest) {
				dest::Want(a_subject, a_v);  // (dest::Run: DamageObject until this engine's stage is the ledger's, once loaded)
				dest::Shown(a_subject, a_v);
				return;
			}
			if (a_c == sp::Cls::kAnim) {
				animfact::Want(a_subject, a_v);  // (animfact::Run: its pair's event played once its 3D is loaded, once per load)
				return;
			}
			if (a_c == sp::Cls::kTrap) {
				traps::Want(a_subject, a_v);  // (traps::Run: the trigger's activation, once per springing this game has not run)
				return;
			}
			g_mirror.Showing(a_c, a_subject, a_v, Now());  // (our engine's own report of this value, moments from now, is not news: kApplyEcho)
			if (a_c == sp::Cls::kAct2) {
				quests::WantTwoState(a_subject, a_v != 0);  // (Quests.cpp: its script's SetOpen once loaded, while it differs)
				++g_appliedAct2;
				return;
			}
			if (a_c == sp::Cls::kRotor || a_c == sp::Cls::kSolved) {
				doors::WantPuzzle(a_c == sp::Cls::kRotor, a_subject, a_v);  // (Doors.cpp: activated until its face matches; a keyhole's openDoor)
				++g_appliedAct2;
				return;
			}
			auto& w = g_want[sp::Key(a_c, a_subject)];
			w.value = a_v;
			w.tries = 0;
			w.tried = 0.0;
			w.loadedAt = 0.0;  // (from its last load here, g_loadSeen: a reset or a reload is held again)
			w.serverHeld = false;
			w.put = false, w.undoneAt = 0.0;
			w.said = false;
			w.held = false;
		}

		void Queue(const char* a_native, std::uint32_t a_target, std::vector<CmdArg> a_args)
		{
			EngineCmd c;
			c.native = a_native, c.target = a_target, c.args = std::move(a_args);
			quests::OnCommand(std::move(c));
		}
		CmdArg Bool(bool a_v)
		{
			CmdArg a;
			a.kind = CmdArg::Kind::kBool, a.i = a_v;
			return a;
		}

		// ---- the kinds digest (r883, KindsDigest; server-rs/src/savetruth.rs SK_KINDS_DIGEST) -------------------------------------------
		// `ask "<kind> <FORM>;..;clock"`: the subjects the server holds a value of that no game reports on the wire. We answer what our engine
		// shows of each we have in memory (`have "<kind> <FORM> <v>;..;clock <days>"`). `tell` (same lines): the server's value of the ones
		// that differ, once per load; put on as the state pipe puts a fact on. The clock's own pipe re-sends the calendar (Clock.cpp).
		void SaveTruth(const sk::net::ModEvent& a_m)
		{
			std::string out;
			std::size_t asked = 0, told = 0;
			std::vector<std::string> lines;
			for (std::size_t a = 0; a <= a_m.payload.size();) {
				const auto b = (std::min)(a_m.payload.find(';', a), a_m.payload.size());
				lines.emplace_back(a_m.payload.substr(a, b - a));
				a = b + 1;
			}
			for (const auto& line : lines) {
				const auto w = sk::net::coop::Words(line);
				if (w.empty()) {
					continue;
				}
				if (w[0] == "clock") {
					auto* cal = RE::Calendar::GetSingleton();
					if (a_m.name == "ask" && cal && cal->gameDaysPassed) {
						out += std::format("{}clock {}", out.empty() ? "" : ";", static_cast<long long>(cal->gameDaysPassed->value));
					}
					continue;
				}
				if (w.size() < 2) {
					continue;
				}
				const auto form = static_cast<std::uint32_t>(std::strtoul(w[1].c_str(), nullptr, 16));
				auto*      ref = form ? RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(form)) : nullptr;
				if (!ref || !ref->GetParentCell()) {
					continue;  // (not in this game's memory: nothing its save put on)
				}
				if (a_m.name == "ask") {
					++asked;
					std::optional<int> v;
					if (w[0] == "lock") {
						v = ref->IsLocked() ? 1 : 0;
					} else if (w[0] == "open") {
						using O = RE::BGSOpenCloseForm::OPEN_STATE;
						const auto o = RE::BGSOpenCloseForm::GetOpenState(ref);
						v = o == O::kOpen || o == O::kOpening ? 1 : 0;
					} else if (w[0] == "enable" || w[0] == "npc-enable") {
						v = ref->IsDisabled() ? 0 : 1;
					}
					if (v) {
						out += std::format("{}{} {} {}", out.empty() ? "" : ";", w[0], w[1], *v);
					}
				} else if (a_m.name == "tell" && w.size() >= 3) {
					const bool on = w[2] != "0";
					++told;
					if (w[0] == "lock") {
						Queue("ObjectReference.Lock", form, { Bool(on), Bool(false) });
					} else if (w[0] == "open") {
						Queue("ObjectReference.SetOpen", form, { Bool(on) });
					} else if (w[0] == "enable" || w[0] == "npc-enable") {
						if (on) {
							npcs::ShowHeld(ref, "the server's enable");  // (r1034)
						} else {
							ref->Disable();
						}
					}
				}
			}
			if (a_m.name == "ask") {
				sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string("shieldkin.savetruth"), "have", out };
				net::SendReliable(sk::net::Encode(m));
				logger::info("save truth: the server asked {} subjects we hold: answered what our engine shows", asked);
			} else if (told) {
				logger::info("save truth: the server told {} values our save differed on: put on", told);
			}
		}

		// Our player's crime state with a faction as this engine has it.
		sp::Bounty EngineBounty(RE::TESFaction* a_f)
		{
			auto* pl = RE::PlayerCharacter::GetSingleton();
			if (!pl || !a_f) {
				return {};
			}
			// (round 424, ServerFightWord) the player-enemy bit is the campaign's, never this engine's flag (which is kept clear): what the
			// ledger holds for us, so the poll neither tells the server a bit it did not decide nor sees the cleared flag as a change
			const bool enemy = gates::Get().serverFightWord ?
			                       sp::UnpackBounty(g_mirror.Ledger(sp::Cls::kBounty, quests::ToServer(a_f->GetFormID())).value_or(0)).enemy :
			                       a_f->IsPlayerEnemy();
			return { pl->GetNonViolentCrimeGoldValue(a_f), pl->GetViolentCrimeGoldValue(a_f), enemy };
		}

		// (round 424, ServerFightWord; game thread) the engine's own "player enemy" flag of a faction, set by its crime code or a save: cleared.
		// The flag only makes the faction's members hostile to our player in this engine (AI.md 19.2); a fight is the server's to begin.
		void ClearEngineEnemy(RE::TESFaction* a_f, const char* a_why)
		{
			if (!a_f || !fightword::ClearsEngineEnemy(gates::Get().serverFightWord, a_f->IsPlayerEnemy())) {
				return;
			}
			Queue("Faction.SetPlayerEnemy", quests::ToServer(a_f->GetFormID()), { Bool(false) });
			static std::map<std::uint32_t, int> s_logged;
			if (++s_logged[a_f->GetFormID()] <= 5) {
				logger::info("statepipe: faction {:08X} was player-enemy in this engine ({}): cleared, a fight with our player is the server's to begin "
					"(ServerFightWord)", a_f->GetFormID(), a_why);
			}
		}

		// Make our player's crime state with a faction (server form id) the campaign's: its non-violent and violent gold, its enemy flag.
		void ShowBounty(std::uint32_t a_fac, const sp::Bounty& a_b, const char* a_why)
		{
			CmdArg nv, v;
			nv.kind = CmdArg::Kind::kInt, nv.i = static_cast<std::int32_t>(a_b.nonViolent);
			v.kind = CmdArg::Kind::kInt, v.i = static_cast<std::int32_t>(a_b.violent);
			Queue("Faction.SetCrimeGold", a_fac, { nv });
			Queue("Faction.SetCrimeGoldViolent", a_fac, { v });
			// (round 424, ServerFightWord) the bit is kept as the campaign's (the ledger, g_bounty), never given to the engine: its flag would
			// let this engine alone begin its NPCs' combat on our player (leg 01: Farkas in his owner's game). The gold is display and the
			// guards' greeting; the flag is neither (AI.md 19.2, 20b.5)
			const bool flag = fightword::EngineEnemyFlag(gates::Get().serverFightWord, a_b.enemy);
			Queue("Faction.SetPlayerEnemy", a_fac, { Bool(flag) });
			g_bounty.Shown(a_fac, a_b, Now());
			logger::info("statepipe: our crime state with {:08X} made the campaign's ({}): bounty {}, violent {}, player-enemy {} (this engine's flag {})", a_fac,
				a_why, a_b.nonViolent, a_b.violent, a_b.enemy, flag);
		}

		std::optional<std::int32_t> EngineValue(sp::Cls a_c, RE::TESObjectREFR* a_ref, bool* a_settled)
		{
			*a_settled = true;
			if (a_c == sp::Cls::kAct2) {
				const auto o = quests::TwoStateOpenOf(a_ref);
				return o ? std::optional<std::int32_t>(*o ? 1 : 0) : std::nullopt;
			}
			if (a_c == sp::Cls::kRotor || a_c == sp::Cls::kSolved) {
				const auto p = doors::ReadPuzzle(a_ref);
				if (!p || p->rotor != (a_c == sp::Cls::kRotor)) {
					return std::nullopt;
				}
				*a_settled = p->settled;
				return p->value;
			}
			if (a_c == sp::Cls::kEnable) {
				return a_ref->IsDisabled() ? 0 : 1;
			}
			if (a_c == sp::Cls::kLock) {
				return a_ref->IsLocked() ? 1 : 0;
			}
			using O = RE::BGSOpenCloseForm::OPEN_STATE;
			const auto o = RE::BGSOpenCloseForm::GetOpenState(a_ref);
			*a_settled = o != O::kOpening && o != O::kClosing;
			return o == O::kOpen || o == O::kOpening ? 1 : 0;
		}

		// ---- acks and digests (server-rs/src/desync.rs; sk/net/StatePipe.h `Digest`) ------------------------------------------------
		// What this game's engine SHOWS of a fact the mirror holds (a digested class): nullopt when the subject is not loaded here.
		// (r1023, CastInDigest; r1056, SpawnsInDigest) a character the server made is its body here; `a_sees` says when there is none.
		std::optional<std::int32_t> ShownValue(sp::Cls a_c, std::uint32_t a_subject, std::uint32_t* a_cell, castdigest::Sees* a_sees = nullptr)
		{
			if (castdigest::ByBody(gates::Get().castInDigest, gates::Get().spawnsInDigest, a_subject)) {
				auto*      body = npcs::CastBody(a_subject);
				auto*      in = body ? body->GetParentCell() : nullptr;
				const auto sees = castdigest::Of(body != nullptr, in != nullptr, in && in->IsAttached(), a_c != sp::Cls::kEnable, body && body->Is3DLoaded());
				if (a_sees) {
					*a_sees = sees;
				}
				if (sees != castdigest::Sees::kHere) {
					return std::nullopt;
				}
				*a_cell = in->GetFormID();
				bool settled = true;
				return a_c == sp::Cls::kDeath ? std::optional<std::int32_t>(body->IsDead() ? 1 : 0) : EngineValue(a_c, body, &settled);
			}
			if (a_subject >= 0xFF000000u) {
				return std::nullopt;  // (a runtime-spawned actor: its wire id is not a form here)
			}
			auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(a_subject));
			if (auto* stands = spawns::StandsIn(a_subject, ref)) {
				ref = stands;  // (r1098: a dead one that is not on the screen itself is shown by the body made for it)
			}
			auto* cell = ref ? ref->GetParentCell() : nullptr;
			if (!cell || !cell->IsAttached() || (a_c != sp::Cls::kEnable && !ref->Is3DLoaded())) {
				return std::nullopt;  // (a disabled reference has no 3D: enabled is shown while its cell is attached)
			}
			*a_cell = cell->GetFormID();
			if (a_c == sp::Cls::kDeath) {
				auto* a = ref->As<RE::Actor>();
				return a ? std::optional<std::int32_t>(a->IsDead() ? 1 : 0) : std::nullopt;
			}
			bool settled = true;
			return EngineValue(a_c, ref, &settled);
		}

		// (r1023) What this screen shows of each created character, said when it changes: the gym reads who was compared, and as what.
		void NoteCast(sp::Cls a_c, std::uint32_t a_subject, const std::string& a_word)
		{
			static std::map<std::uint64_t, std::string> s_said;
			auto&                                       was = s_said[sp::Key(a_c, a_subject)];
			if (was == a_word) {
				return;
			}
			was = a_word;
			auto* body = npcs::CastBody(a_subject);
			logger::info("statepipe: digest: {} {:08X} is {} here (this game's {:08X})", sp::Info(a_c).name, a_subject, a_word == "x" ? "nobody" : a_word, body ? body->GetFormID() : 0u);
		}

		sp::ShownTimes g_looks;             // (r1050, DigestStamps) since when we have shown what we show
		std::uint32_t  g_looksLoadGen = 0;  // (the loading screens it has seen)

		// (r1050) One look at a subject, for its stamp. Behind a loading screen nobody sees anything: not a look.
		void Look(sp::Cls a_c, std::uint32_t a_subject, const std::optional<std::int32_t>& a_v, castdigest::Sees a_sees)
		{
			if (!gates::Get().digestStamps || g_loadingMenu.load()) {
				return;
			}
			if (const auto gen = g_loadGen.load(); gen != g_looksLoadGen) {
				g_looksLoadGen = gen;
				g_looks.Forget();
			}
			const bool nobody = !a_v && a_sees == castdigest::Sees::kNobody && castdigest::ByBody(gates::Get().castInDigest, gates::Get().spawnsInDigest, a_subject);
			g_looks.Look(a_c, a_subject, nobody ? std::optional<std::int32_t>(sp::ShownTimes::kNobody) : a_v, Now());
		}

		// cell -> what we show there
		std::map<std::uint32_t, std::vector<sp::Shown>> ShownByCell()
		{
			std::map<std::uint32_t, std::vector<sp::Shown>> by;
			g_mirror.ForEachLedger([&](sp::Cls c, std::uint32_t subj, std::int32_t) {
				std::uint32_t cell = 0;
				if ((sp::kDigestMask & sp::ClassBit(c)) && Owns(c)) {
					auto       sees = castdigest::Sees::kElsewhere;
					const auto v = ShownValue(c, subj, &cell, &sees);
					Look(c, subj, v, sees);
					if (v) {
						by[cell].push_back({ c, subj, *v });
						if (servermade::Made(subj)) {
							NoteCast(c, subj, std::to_string(*v));
						}
					}
				}
			});
			return by;
		}

		double        g_digAt = -1e9;
		std::uint64_t g_digHash = 0, g_digAck = 0, g_digSent = 0, g_dvSent = 0;

		// Our ack and the digests of the cells we have attached (our player's first; at most kDigCells): every kDigEvery s, and at once (at most
		// every kDigMin s) when what we show or our ack changes. A cell we attached with no fact in our mirror is listed too (0 facts): the
		// server has facts we were never told, that is a delivery fault it must see.
		void Dig(double a_now)
		{
			if (!g_serverReady || !g_mirror.Ready() || a_now - g_digAt < sp::kDigMin) {
				return;
			}
			if (gates::Get().digestStamps && g_loadingMenu.load()) {
				return;  // (r1050: behind a loading screen this game shows nothing)
			}
			auto by = ShownByCell();
			std::vector<std::uint32_t> cells;
			if (auto* pc = RE::PlayerCharacter::GetSingleton()->GetParentCell()) {
				cells.push_back(pc->GetFormID());
			}
			for (const auto& [c, _] : by) {
				if (cells.size() < sp::kDigCells && std::find(cells.begin(), cells.end(), c) == cells.end()) {
					cells.push_back(c);
				}
			}
			for (const auto& [c, at] : g_nearTold) {
				auto* cell = cells.size() < sp::kDigCells ? RE::TESForm::LookupByID<RE::TESObjectCELL>(c) : nullptr;
				if (cell && cell->IsAttached() && std::find(cells.begin(), cells.end(), c) == cells.end()) {
					cells.push_back(c);
				}
			}
			std::string   out;
			std::uint64_t all = sp::kFnvOffset;
			for (auto c : cells) {
				const auto d = sp::Digest(by[c]);
				out += std::format(" {:08X}:{}:{:016X}", c, d.first, d.second);
				all = sp::Fnv1a(all, std::format("{:08X}{:016X}", c, d.second));
			}
			// (r1050: a value an answer found changed, and that is back at what the last digest said, is news too)
			const bool changed = gates::Get().digestStamps && g_looks.Changed() > g_digAt;
			if (a_now - g_digAt < sp::kDigEvery && all == g_digHash && g_mirror.Acked() == g_digAck && !changed) {
				return;
			}
			// (r1050) the loading screen that went since our last digest: the player saw nothing then (desync.rs `parse_screen`)
			double server = 0.0;
			if (gates::Get().digestStamps && g_screenDown.load() > g_digAt && g_screenDown.load() > g_screenUp.load() && net::ServerTickSeconds(&server)) {
				const auto at = [&](double a_t) { return server - (a_now - a_t) * net::ServerTimeScale(); };
				out += std::format(" ~load@{:.3f},{:.3f}", at(g_screenUp.load()), at(g_screenDown.load()));
				logger::info("statepipe: digest: loading screen told: up {:.3f} down {:.3f} (the server's clock)", at(g_screenUp.load()), at(g_screenDown.load()));
			}
			g_digAt = a_now, g_digHash = all, g_digAck = g_mirror.Acked();
			Send("dig", std::format("{:08X} {} {:X}{}", g_mirror.ServerEpoch(), g_mirror.Acked(), sp::kDigestMask, out));
			++g_digSent;
		}

		// The server's `dq "<cell> <class>:<subject> ..."`: what we show of each, and of everything we digest in that cell (`dv`).
		void AnswerDigest(const std::string& a_payload)
		{
			const auto t = sp::detail::Split(a_payload);
			if (t.empty()) {
				return;
			}
			const auto cell = static_cast<std::uint32_t>(std::strtoul(std::string(t[0]).c_str(), nullptr, 16));
			std::set<std::uint64_t> keys;
			for (std::size_t i = 1; i < t.size() && keys.size() < 96; ++i) {
				const auto colon = t[i].find(':');
				const auto c = colon == std::string_view::npos ? std::nullopt : sp::ParseCls(t[i].substr(0, colon));
				if (c) {
					keys.insert(sp::Key(*c, static_cast<std::uint32_t>(std::strtoul(std::string(t[i].substr(colon + 1)).c_str(), nullptr, 16))));
				}
			}
			for (const auto& sh : ShownByCell()[cell]) {
				keys.insert(sp::Key(sh.cls, sh.subject));
			}
			auto*                      cellHere = RE::TESForm::LookupByID<RE::TESObjectCELL>(cell);
			const bool                 attached = cellHere && cellHere->IsAttached();  // (r1050: the server asks after a cell we may not have)
			std::string                out = std::format("{:08X}", cell);
			std::vector<std::uint64_t> wrong, news;  // (r1050) which of them carry a stamp
			for (auto k : keys) {
				std::uint32_t at = 0;
				auto          sees = castdigest::Sees::kElsewhere;
				const auto    v = ShownValue(sp::KeyCls(k), sp::KeySubject(k), &at, &sees);
				auto          word = castdigest::Word(castdigest::ByBody(gates::Get().castInDigest, gates::Get().spawnsInDigest, sp::KeySubject(k)), sees, v && at == cell, v.value_or(0));
				if (word == "x" && !attached && gates::Get().digestStamps) {
					word = "-";  // (nobody, in a cell this game does not show)
				}
				if (word == "x") {
					NoteCast(sp::KeyCls(k), sp::KeySubject(k), word);
				}
				const auto    l = g_mirror.Ledger(sp::KeyCls(k), sp::KeySubject(k));
				out += std::format(" {}:{:08X}={}/{}", std::string(sp::Info(sp::KeyCls(k)).name), sp::KeySubject(k), word, l ? std::to_string(*l) : "?");
				if (word != "-" && g_looks.Says(k, l, Now())) {
					(l && word == std::to_string(*l) ? news : wrong).push_back(k);
				}
			}
			double server = 0.0;
			if (gates::Get().digestStamps && !g_loadingMenu.load() && net::ServerTickSeconds(&server)) {
				wrong.insert(wrong.end(), news.begin(), news.end());
				for (std::size_t i = 0; i < wrong.size() && i < sp::ShownTimes::kMax; ++i) {
					const auto stamp = g_looks.Stamp(wrong[i], Now(), server, net::ServerTimeScale());
					if (servermade::StoryMade(sp::KeySubject(wrong[i]))) {
						logger::info("statepipe: digest: stamped{} (the server's clock {:.3f})", stamp, server);
					}
					out += stamp;
				}
			}
			Send("dv", out);
			++g_dvSent;
		}

		// A door this game shows starting to move is told now, not when its swing ends: TESOpenCloseEvent comes at the end, about 1.1 s later, and
		// every other screen was that much behind this one (gym batch-1108-0649 sc-door-script-normal: SetOpen 23.409, the event 24.492, the host's
		// screen 1.99 s ahead of the ledger). Its user, if one activated it just now (TESActivateEvent comes first), is its causer; else none (a
		// script). The swing's own event then is no news. Only doors the ledger has (the digested ones; a door's first change still waits for its
		// event). The netbot's game tells its doors at once too (state_sim.h; its `swing-end` rule replays the old way, which the matrix catches).
		std::unordered_map<std::uint32_t, std::int32_t> g_moving;  // door -> the way it was told moving (once per swing)
		void ScanDoorsMoving(double a_now)
		{
			std::vector<std::pair<std::uint32_t, std::int32_t>> doors;
			g_mirror.ForEachLedger([&](sp::Cls c, std::uint32_t subj, std::int32_t) {
				if (c == sp::Cls::kDoor && doors.size() < 256) {
					doors.emplace_back(subj, 0);
				}
			});
			for (auto& [subj, v] : doors) {
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(subj));
				using O = RE::BGSOpenCloseForm::OPEN_STATE;
				const auto o = ref && ref->Is3DLoaded() ? RE::BGSOpenCloseForm::GetOpenState(ref) : O::kNone;
				if (o != O::kOpening && o != O::kClosing) {
					g_moving.erase(subj);
					continue;
				}
				v = o == O::kOpening ? 1 : 0;
				if (const auto m = g_moving.find(subj); m != g_moving.end() && m->second == v) {
					continue;
				}
				g_moving[subj] = v;
				if (g_want.contains(sp::Key(sp::Cls::kDoor, subj)) || IsLoadDoor(ref)) {
					continue;  // (the ledger's being put on here: not a change)
				}
				sp::Causer by{};
				{
					std::scoped_lock l(g_lock);
					if (auto it = g_usedBy.find(subj); it != g_usedBy.end() && a_now - it->second.second < 1.0) {
						by = it->second.first;
					}
				}
				Obs ob{ sp::Cls::kDoor, subj, v, by, false, replica::SpaceOf(ref), CellOf(ref), a_now };
				ob.loadTime = sp::LoadTime(ob.cls, ob.causer, true, GameLoading());
				Push(ob);
			}
		}

		// (r744) a trigger volume (an activator with a primitive: Story.cpp Describe's test) fires and, a set-stage one, disables itself in
		// each game where a player walks in (OnWorldRef never watches one): SetupPutBack's hold leaves it alone. Re-enabling a box whose own
		// script just fired (batch-1214-0224's 000B39C6 under the party gate) could run it again here; that case is the trigger's to settle.
		bool TriggerVolume(RE::TESObjectREFR* a_ref)
		{
			auto* base = a_ref ? a_ref->GetBaseObject() : nullptr;
			return base && base->GetFormType() == RE::FormType::Activator && a_ref->extraList.HasType<RE::ExtraPrimitive>();
		}

		void ApplyWants(double a_now)
		{
			for (auto it = g_want.begin(); it != g_want.end();) {
				const auto cls = sp::KeyCls(it->first);
				const auto subj = sp::KeySubject(it->first);
				auto&      w = it->second;
				if (cls == sp::Cls::kItem) {  // taken by another player: gone here, whenever the reference is in memory
					auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(subj));
					if (!ref) {
						if (unresolved::Due(w.unmetAt, a_now)) {
							unresolved::Ref("state set item", subj, unresolved::kPlaced, "held, taken away once it is here");
						}
						++it;
						continue;
					}
					if (!ref->IsDisabled() || !ref->IsDeleted()) {
						ref->Disable();
						ref->SetDelete(true);
						++g_appliedItems;
						logger::info("statepipe: item {:08X} taken by another player: gone here (the ledger's)", subj);
					}
					it = g_want.erase(it);
					continue;
				}
				if (cls == sp::Cls::kEquip) {  // the NPC's right hand, on its replica here (local AI picks its own)
					auto* a = spawns::ActorVia(gates::Get().equipServerMade, subj);  // (r1018: a character the server made has no form by its id)
					if (!a || !a->Is3DLoaded()) {
						if (unresolved::Due(w.unmetAt, a_now)) {
							unresolved::Ref("state set equip", subj, gates::Get().equipServerMade ? unresolved::kAnyActor : unresolved::kPlaced, "held, put in its hand once it is here", true);
						}
						++it;
						continue;
					}
					if (!npcs::IsReplica(subj)) {
						// (not a puppet here yet: a server-driven NPC's list or its owner's first batch may come after the ledger's replay. A
						// fact is held until it applies, never dropped; one per NPC, a newer set replaces it. Our own NPC's echo waits here too
						// and is shown only if it becomes a replica: the ledger's latest then.)
						++it;
						continue;
					}
					{
						auto*      mgr = RE::ActorEquipManager::GetSingleton();
						auto*      cur = a->GetEquippedObject(false);
						const auto want = w.value ? quests::ToLocal(static_cast<std::uint32_t>(w.value)) : 0u;
						if (want == 0 && cur && cur->As<RE::TESBoundObject>()) {
							mgr->UnequipObject(a, cur->As<RE::TESBoundObject>(), nullptr, 1, nullptr);
						} else if (want != 0 && (!cur || cur->GetFormID() != want)) {
							if (auto* sp = RE::TESForm::LookupByID<RE::SpellItem>(want)) {
								if (!a->HasSpell(sp)) {
									a->AddSpell(sp);
								}
								mgr->EquipSpell(a, sp, RE::TESForm::LookupByID<RE::BGSEquipSlot>(0x13F42));
							} else if (auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(want)) {
								if (a->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == obj; }).empty()) {
									a->AddObjectToContainer(obj, nullptr, 1, nullptr);  // (the replica's own copy: its loot is personal)
								}
								mgr->EquipObject(a, obj, nullptr, 1, nullptr);
							} else {
								unresolved::Record("state set equip", static_cast<std::uint32_t>(w.value));
							}
						} else if (want == 0 && w.value) {
							unresolved::Record("state set equip", static_cast<std::uint32_t>(w.value));
						}
						g_handSeen[subj] = w.value;  // (our own equip here is not news)
						++g_appliedEquip;
						logger::info("statepipe: equip {:08X} right hand {:08X} on its replica here (the ledger's)", subj, static_cast<std::uint32_t>(w.value));
					}
					it = g_want.erase(it);
					continue;
				}
				if (cls == sp::Cls::kCont) {  // a quest item (subj) gone from the container (value): none of it left in our copy
					auto* box = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(static_cast<std::uint32_t>(w.value)));
					auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(quests::ToLocal(subj));
					if (!box || !obj) {
						if (unresolved::Due(w.unmetAt, a_now)) {
							if (!box) {
								unresolved::Ref("state set cont", static_cast<std::uint32_t>(w.value), unresolved::kPlaced, "held, emptied of it once it is here");
							}
							if (!obj) {
								unresolved::Record("state set cont", subj);
							}
						}
						++it;
						continue;
					}
					const auto counts = box->GetInventoryCounts();
					const auto have = counts.contains(obj) ? counts.at(obj) : 0;
					if (have > 0) {
						box->RemoveItem(obj, have, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
						++g_appliedItems;
						logger::info("statepipe: quest item {:08X} gone from {:08X} (another player has it): {} removed here", subj, static_cast<std::uint32_t>(w.value), have);
					}
					it = g_want.erase(it);
					continue;
				}
				auto*      ref = spawns::RefOf(subj);  // (r1014: an adopted character by the server's id too, so r1002's hold has it)
				// (enable: a disabled one has no 3D. lock: a flag on the reference, set without its 3D, so the ledger's goes on as the cell attaches: waiting
				// for the 3D and a settle showed the save's lock 1.5 s on every screen, lock-on-load batch-1107-2049. Its cell's own setup after that
				// fires a load-time event, which wants the ledger's again.)
				const bool inCell = cls == sp::Cls::kEnable || cls == sp::Cls::kLock;
				const bool here = ref && (inCell ? ref->GetParentCell() && ref->GetParentCell()->IsAttached() : ref->Is3DLoaded());
				if (!here) {
					if (unresolved::Due(w.unmetAt, a_now)) {
						unresolved::Ref(cls == sp::Cls::kDoor ? "state set door" : cls == sp::Cls::kLock ? "state set lock" : cls == sp::Cls::kEnable ? "state set enable" : "state set other",
							subj, unresolved::kAnyActor, "held, shown once it is here");
					}
					w.moving = -1;
					w.loadedAt = 0.0, w.tries = 0;  // (held until it loads; every load starts over: never given up while the ledger says so)
					++it;
					continue;
				}
				// Never restore an expired fact over a new report, a disconnect, or a trigger volume firing locally.
				const bool hold = cls == sp::Cls::kEnable &&
				                  ((gates::Get().serverEnableHold && g_mirror.HoldServerEnable(subj, w.value, a_now, gates::Get().serverEnableHoldKeep) &&
									   !TriggerVolume(ref)) ||
									  enablehold::HoldsActorOff(gates::Get().actorDisableHold, g_mirror.Live(), ref->Is(RE::FormType::ActorCharacter), w.value,
										  g_mirror.Ledger(cls, subj), g_mirror.Pending(cls, subj)));  // (r1002)
				if (w.serverHeld && !hold) {
					it = g_want.erase(it);
					continue;
				}
				if (w.loadedAt == 0.0) {
					// (counted from the reference's load here, never from the fact's arrival: a live door is long loaded, a just-loaded one is held)
					const auto seen = g_loadSeen.find(subj);
					w.loadedAt = sp::SettleFrom(seen != g_loadSeen.end() ? std::optional<double>(seen->second) : std::nullopt, a_now);
				}
				bool settled = true;
				const auto v = EngineValue(cls, ref, &settled);
				if (settled || !v || cls != sp::Cls::kDoor) {
					w.moving = -1;
				} else if (w.moving != *v) {
					const auto told = doors::ToldOpenFor(subj);  // (r1126, DoorSwingSince)
					w.moving = *v;
					w.movingAt = sp::SwingFrom(gates::Get().doorSwingSince, *v != 0, told ? std::optional<bool>(told->first) : std::nullopt, told ? told->second : 0.0, a_now);
				}
				const bool stalled = w.moving >= 0 && sp::SwingStalled(gates::Get().doorStalledSwing, settled, *v == w.value, a_now - w.movingAt);  // (r1045)
				if (v && *v == w.value && settled) {
					w.undoneAt = 0.0;
					if (!w.said && g_appliedLogs < 400) {
						// (r513) a guest's log shows "applied" versus "never received" (leg 08, r508: a silent apply cost a diagnosis round)
						w.said = true;
						++g_appliedLogs;
						logger::info("statepipe: applied {} {:08X}={} (server){}", std::string(sp::Info(cls).name), subj, w.value,
							w.tries == 0 ? " (already so here)" : "");
					}
					if (!w.put && cls == sp::Cls::kEnable && gates::Get().setupPutBack && sp::WantHeld(a_now, w.loadedAt) && !TriggerVolume(ref)) {
						// (r744) its load showed the ledger's, but its cell's own setup may still undo it (a weapon rack's trigger disables the rack
						// 1.5 s after the load): held like one this game put on, so the undo is seen the frame it happens and put back, not left
						// for the 1 Hz enable poll to find
						w.held = true;
					}
					if (hold || ((w.put || w.held) && sp::WantHeld(a_now, w.loadedAt))) {
						w.serverHeld = hold;
						w.tries = 0;  // (shown; held while its cell's own setup may still set the save's way: then put back at once, sk/net/StatePipe.h kHold)
						++it;
						continue;
					}
					it = g_want.erase(it);
					continue;
				}
				// (at once, the first frame it is here: waiting kSettle 1.5 s for its cell's setup showed the save's door or enable on every screen
				// that loaded it, sc-door-script-late / lock-on-load 11-07; a command that has not taken yet is retried after a doubling gap)
				if ((w.put || w.held || w.serverHeld) && w.tries == 0 && settled) {
					// (shown, then undone here inside the hold: put back after a moment, so a change of this game's own, the party's newer fact on
					// its way, is not fought; the cell's setup's undo is shown sp::kPutBackGrace more)
					if (w.undoneAt == 0.0) {
						w.undoneAt = a_now;
					}
					if (a_now - w.undoneAt < sp::kPutBackGrace) {
						++it;
						continue;
					}
				}
				if ((!settled && !stalled) || !sp::WantDue(a_now, w.tried, w.tries) || g_mirror.Pending(cls, subj)) {
					++it;
					continue;
				}
				w.tried = a_now;
				++w.tries;
				w.put = true;
				if (cls == sp::Cls::kEnable) {
					// (on the reference itself, as a taken item is: the papyrus queue waited out the load's fade, the save's door shown 1.77 s after
					// the cell attached, sc-enable-script-away batch-1108-0649)
					if (w.value != 0) {
						npcs::ShowHeld(ref, "the server's enable");  // (r1034)
					} else {
						ref->Disable();
					}
					++g_appliedEnable;
				} else if (cls == sp::Cls::kLock) {
					Queue("ObjectReference.Lock", subj, { Bool(w.value != 0), Bool(false) });
					++g_appliedLock;
				} else {
					if (w.value != 0 && ref->IsLocked()) {
						// (round 347, lock-on-load: this unlock is the ledger's door being put on, never our player's act: set out as shown, so
						// the lock sink's report of it within kApplyEcho is not news and the party's lock is not lost)
						g_mirror.Showing(sp::Cls::kLock, subj, 0, a_now);
						Queue("ObjectReference.Lock", subj, { Bool(false), Bool(false) });  // (a door the ledger has open cannot be locked shut)
					}
					if (gates::Get().doorFactDirect && cls == sp::Cls::kDoor && !ref->IsLocked()) {  // (r832, 12-17, DoorFactDirect)
						// the engine's own open/close (what the script's SetOpen does), the frame the fact is due, as an enable fact is put on
						// (ref->Enable above): never queued behind the world's commands. nav-helgen-party-gate batch-1218-0407/96c3c152: door
						// 0010757B's SetOpen waited in the world queue behind ~20 (stage 50) and ~25 (stage 103's EnableNoWait of 21 enable
						// children) of the story's commands: 1.07 s and 1.5-1.6 s on every game while the enables of the same tick took 30 ms;
						// with the server's measure the door was wrong for 2.8-2.9 s (limit 1.5). A locked door keeps the queued path (its
						// unlock goes first, above).
						// (r1045: a stalled swing is snapped: the engine moves no door while its Open or Close sequence plays, INTERACTION.md 3.1)
						RE::BGSOpenCloseForm::SetOpenState(ref, w.value != 0, stalled);
					} else {
						Queue("ObjectReference.SetOpen", subj, { Bool(w.value != 0) });
					}
					++g_appliedDoor;
				}
				logger::info("statepipe: {} {:08X} set to {} here (the ledger's; try {}){}", std::string(sp::Info(cls).name), subj, w.value, w.tries,
					stalled ? std::format(" over a swing that stood still {:.1f} s (DoorStalledSwing)", a_now - w.movingAt) : std::string());
				if (cls == sp::Cls::kEnable) {
					bool rests = true;
					w.tries = sp::TriesAfterPut(gates::Get().enablePutSeen, EngineValue(cls, ref, &rests) == w.value, w.tries);  // (r1095)
					if (w.tries == 0) {
						w.undoneAt = 0.0;  // (undone again: kPutBackGrace again, never a put-on every frame)
					}
				}
				++it;
			}
		}
	}

	bool InCombatByFacts() { return g_factsInCombat.load(); }
}

namespace shieldkin::fights
{
	bool On()
	{
		std::scoped_lock l(shieldkin::statepipe::g_lock);
		return shieldkin::statepipe::g_fightsOn && net::MyId() != 0;
	}

	void Request(const std::string& a_name, const std::string& a_payload)
	{
		sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, "shieldkin.fight", a_name, a_payload };
		net::SendReliable(sk::net::Encode(m));
		logger::info("fights: asked the server: {} {}", a_name, a_payload);
	}

	namespace
	{
		// The id the server's `group` lines name an actor by: a runtime spawn's NetId (the server's own FE00xxxx, a game's FE01xxxx) for
		// its replica here, whose form id is this game's own FF00xxxx; any other actor by its form id. (grudge-ambush, batch-1117-2258:
		// the hunting squad's puppets were in no game's fight by these checks, every caller asked by the local FF id)
		std::uint32_t GroupId(std::uint32_t a_local)
		{
			if (a_local < 0xFF000000u) {
				return a_local;
			}
			auto*      r = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_local);
			const auto n = r ? shieldkin::spawns::AnyNetId(r) : 0u;
			return n ? n : a_local;
		}
	}

	bool InGroup(std::uint32_t a_npc)
	{
		const auto id = GroupId(a_npc);  // (before the lock: spawns has its own)
		std::scoped_lock l(shieldkin::statepipe::g_lock);
		const auto it = shieldkin::statepipe::g_fightGroups.find(id);
		return it != shieldkin::statepipe::g_fightGroups.end() && it->second.contains(net::MyId());
	}

	bool Fighting(std::uint32_t a_npc)
	{
		const auto id = GroupId(a_npc);
		std::scoped_lock l(shieldkin::statepipe::g_lock);
		const auto it = shieldkin::statepipe::g_fightGroups.find(id);
		return it != shieldkin::statepipe::g_fightGroups.end() && !it->second.empty();
	}

	bool With(std::uint32_t a_npc, std::uint16_t a_player)
	{
		const auto id = GroupId(a_npc);
		std::scoped_lock l(shieldkin::statepipe::g_lock);
		const auto it = shieldkin::statepipe::g_fightGroups.find(id);
		return a_player != 0 && it != shieldkin::statepipe::g_fightGroups.end() && it->second.contains(a_player);
	}
}

namespace shieldkin::statepipe
{

	bool LedgerLive() { return g_mirror.Live(); }
	std::optional<std::int32_t> ToldEnable(std::uint32_t a_subject)
	{
		{
			std::scoped_lock l(g_lock);
			for (auto it = g_inbox.rbegin(); it != g_inbox.rend(); ++it) {
				if (it->ns != sp::kNs || it->name != "set" || !it->payload.starts_with("enable ")) {
					continue;
				}
				const auto s = sp::DecodeSet(it->payload);
				if (!s) {
					unresolved::Payload("state set", it->payload);
				} else if (s->cls == sp::Cls::kEnable && s->subject == a_subject && s->cause == sp::Cause::kAuthority && s->by == 0) {
					return s->value;
				}
			}
		}
		return g_mirror.ServerEnable(a_subject);
	}
	std::int32_t LedgerValue(sk::net::state::Cls a_cls, std::uint32_t a_subject) { return g_mirror.Ledger(a_cls, a_subject).value_or(-1); }

	bool OldRunMark(std::uint32_t a_form)
	{
		std::scoped_lock l(g_lock);
		return mark::g_book.Old(a_form);
	}

	std::optional<double> LoadedFor(std::uint32_t a_subject)
	{
		const auto it = g_loadSeen.find(a_subject);
		return it != g_loadSeen.end() ? std::optional<double>(Now() - it->second) : std::nullopt;
	}

	namespace
	{
		std::int32_t Gmst(const char* a_name, std::int32_t a_default)
		{
			auto* gs = RE::GameSettingCollection::GetSingleton();
			auto* s = gs ? gs->GetSetting(a_name) : nullptr;
			return s ? s->GetInteger() : a_default;
		}

		// (TownCalm) why this engine calls `a` hostile to our player, cause by cause, read the way the engine reads them
		// (sk::net::coop::HostileWhy; docs/re/AI.md 19.2 GetFactionReaction's core, 19.3 GetHostileToActor), and the measurement
		// behind it for the log: batch-1120-0542 / -0655 / -1115 leg 1, Riverwood hostile to the host's player in the host's game only.
		std::uint32_t HostileWhy(RE::Actor* a, RE::PlayerCharacter* pl, std::string* a_detail = nullptr)
		{
			using namespace sk::net::coop;
			std::uint32_t why = 0;
			const auto&   rd = a->GetActorRuntimeData();
			if (rd.boolFlags.all(RE::Actor::BOOL_FLAGS::kAngryWithPlayer)) {
				why |= kWhyAngry;
			}
			if (rd.boolFlags.all(RE::Actor::BOOL_FLAGS::kAttackOnSight)) {
				why |= kWhyAttackOnSight;
			}
			const auto tp = a->IsInCombat() ? rd.currentCombatTarget.get() : RE::NiPointer<RE::Actor>{};
			auto*      t = tp.get();
			if (t && (t == pl || avatars::IsBody(t))) {
				why |= kWhyCombat;
			}
			// the relationship of its base with the player's (BGSRelationship, either way round): below Foe is an enemy
			auto*        base = a->GetActorBase();
			auto*        pbase = pl->GetActorBase();
			int          rel = -1;
			if (base && pbase && base->relationships) {
				for (auto* r : *base->relationships) {
					if (r && ((r->npc1 == base && r->npc2 == pbase) || (r->npc1 == pbase && r->npc2 == base))) {
						rel = static_cast<int>(r->level.underlying());
						break;
					}
				}
			}
			if (rel > static_cast<int>(RE::BGSRelationship::RELATIONSHIP_LEVEL::kFoe)) {
				why |= kWhyRelation;
			}
			auto*         crime = a->GetCrimeFaction();
			std::uint32_t gold = 0, violent = 0;
			std::int32_t  served = 0;
			if (crime) {
				// (our crime state there is the campaign's: a bounty fact in our character scope; without one it is the save's own)
				served = g_mirror.Ledger(sp::Cls::kBounty, quests::ToServer(crime->GetFormID())).value_or(0);
				gold = pl->GetCrimeGoldValue(crime);
				violent = pl->GetViolentCrimeGoldValue(crime);
				const auto aosV = Gmst("iAttackOnSightViolent", 1000), aosN = Gmst("iAttackOnSightNonViolent", 3000);
				const bool aos = (aosV > 0 && violent >= static_cast<std::uint32_t>(aosV)) ||
				                 (aosN > 0 && (gold > violent ? gold - violent : 0u) >= static_cast<std::uint32_t>(aosN));
				if (served > 0) {
					why |= (crime->IsPlayerEnemy() ? kWhyCrimeEnemy : 0u) | (aos ? kWhyBounty : 0u);
				} else if (crime->IsPlayerEnemy() || gold > 0) {
					why |= kWhyPlayerCrime;
				}
			}
			// its factions (rank >= 0): "player enemy", or an XNAM reaction of Enemy to a faction our player is in
			std::string enemyFactions, reactions;
			a->VisitFactions([&](RE::TESFaction* fa, std::int8_t rank) {
				if (!fa || rank < 0) {
					return false;
				}
				if (fa != crime && fa->IsPlayerEnemy()) {
					why |= kWhyFactionEnemy;
					enemyFactions += std::format(" {:08X}", fa->GetFormID());
				}
				for (auto* gr : fa->reactions) {
					auto* fb = gr ? gr->form ? gr->form->As<RE::TESFaction>() : nullptr : nullptr;
					if (fb && gr->fightReaction == RE::FIGHT_REACTION::kEnemy && pl->IsInFaction(fb)) {
						why |= kWhyReaction;
						reactions += std::format(" {:08X}->{:08X}", fa->GetFormID(), fb->GetFormID());
					}
				}
				return false;
			});
			if (a_detail) {
				*a_detail = std::format(
					"why {:02X} [angry {} attackOnSight {} combat-on-player {} (in combat {}, target {:08X}) relationship {} | crime faction {:08X} "
					"player-enemy {} bounty {} violent {} campaign's {} | enemy factions{} | enemy reactions{}] engine: reaction {}, hostile {}, aggression {:.0f}",
					why, (why & kWhyAngry) != 0, (why & kWhyAttackOnSight) != 0, (why & kWhyCombat) != 0, a->IsInCombat(), t ? t->GetFormID() : 0, rel,
					crime ? crime->GetFormID() : 0, crime && crime->IsPlayerEnemy(), gold, violent, served, enemyFactions.empty() ? " none" : enemyFactions,
					reactions.empty() ? " none" : reactions, static_cast<int>(a->GetFactionReaction(pl)), a->IsHostileToActor(pl),
					a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kAggression));
			}
			return why;
		}
	}

	std::uint32_t HostileWhyOf(RE::Actor* a_actor)
	{
		auto* pl = RE::PlayerCharacter::GetSingleton();
		return a_actor && pl && a_actor->GetCrimeFaction() ? HostileWhy(a_actor, pl) : 0u;
	}

	bool OwnFightOnly(RE::Actor* a_actor)
	{
		// ([Experimental] OwnFightStop, net Coop.h StoryOwnFight; mq-run round 87, leg 11's Paarthurnax) a story NPC with no crime faction
		// whose hostility to the party is this game's own: no foe of the party, whatever this engine says
		auto* pl = RE::PlayerCharacter::GetSingleton();
		if (!gates::Get().ownFightStop || !a_actor || !pl || a_actor == pl || a_actor->GetCrimeFaction() || a_actor->GetFormID() >= 0xFF000000u ||
			avatars::IsBody(a_actor) || !story::IsQuestActor(a_actor->GetFormID())) {
			return false;
		}
		const auto f = a_actor->GetFormID();
		const auto subj = quests::ToServer(f);
		bool       fact = false;
		{
			std::scoped_lock l(g_lock);
			fact = g_factFoes.contains(f);
		}
		fact = fact || g_mirror.Ledger(sp::Cls::kHostile, subj).value_or(0) != 0 ||
		       (static_cast<std::uint32_t>(g_mirror.Ledger(sp::Cls::kTarget, subj).value_or(0)) & 0xFF000000u) == sp::kPlayerTarget;
		return sk::net::coop::StoryOwnFight(true, false, fights::Fighting(f), fact, HostileWhy(a_actor, pl));
	}

	bool PartyFoe(RE::Actor* a_actor)
	{
		auto* pl = RE::PlayerCharacter::GetSingleton();
		if (!a_actor || !pl || a_actor == pl) {
			return false;
		}
		if (harm::PartySummon(a_actor)) {
			return false;  // (r1008, SummonIsAlly: a player's conjured creature is the party's, whatever this engine calls the copy)
		}
		const auto f = a_actor->GetFormID();
		const bool server = fights::Fighting(f);
		if (server) {
			return true;
		}
		const bool here = a_actor->IsHostileToActor(pl);
		if (!here || !gates::Get().townCalm) {
			return here;
		}
		if (OwnFightOnly(a_actor)) {
			return false;  // (round 87: a story NPC's own fight in this engine; the other games' copies are at peace)
		}
		// (a crime-faction NPC is a foe for a cause every game shares: a party fact, its factions' state, our bounty; not for one only this
		// game's save has, its angry flag or its own fight on us. Not the factions' reaction as one test: the angry flag itself makes the
		// engine's reaction Enemy (AI.md 19.2), so batch-1120-1115's "not an enemy by reaction" test excluded exactly the angry villagers)
		auto* crime = a_actor->GetCrimeFaction();
		bool  fact = false;
		{
			std::scoped_lock l(g_lock);
			fact = g_factFoes.contains(f);
		}
		// (our bounty, the campaign's fact: the guards' business, decided by the guard's own engine; a replica guard's is not ours to
		// make: ReplicaGuardCalm, Coop.h BountyMakesGuardFoe)
		const bool elsewhere = npcs::IsReplica(a_actor) || npcs::IsServerDriven(a_actor);
		fact = fact || (crime && sk::net::coop::BountyMakesGuardFoe(a_actor->IsGuard(),
		                             g_mirror.Ledger(sp::Cls::kBounty, quests::ToServer(crime->GetFormID())).value_or(0) > 0, elsewhere,
		                             gates::Get().replicaGuardCalm));
		auto why = crime ? HostileWhy(a_actor, pl) : 0u;
		// (ReplicaCrimeCalm: a copy whose AI is elsewhere is no foe for our own bounty with its faction alone: the other games' copies are at
		// peace; Coop.h CalmReplicaHostility; a guard too with ReplicaGuardCalm)
		if (crime && gates::Get().replicaCrimeCalm && (!a_actor->IsGuard() || gates::Get().replicaGuardCalm) && elsewhere) {
			why &= ~(sk::net::coop::kWhyCrimeEnemy | sk::net::coop::kWhyBounty);
		}
		return sk::net::coop::PartyFoe(false, here, crime != nullptr, fact, why);
	}

	bool Owns(sp::Cls a_cls)
	{
		// one gate per migrated class on top of StatePipe (the first four ride StatePipe itself)
		const bool on = a_cls == sp::Cls::kAct2 || a_cls == sp::Cls::kRotor || a_cls == sp::Cls::kSolved ? gates::Get().statePipeAct2 :
		                a_cls == sp::Cls::kFurn                                                         ? gates::Get().statePipeFurn :
		                a_cls == sp::Cls::kEquip                                                        ? gates::Get().statePipeEquip :
		                a_cls == sp::Cls::kHostile || a_cls == sp::Cls::kTarget                              ? gates::Get().statePipeCombat :
		                a_cls == sp::Cls::kTrap                                                         ? gates::Get().statePipeTraps :
		                a_cls == sp::Cls::kLvl                                                          ? gates::Get().leveledPick :
		                a_cls == sp::Cls::kHead                                                         ? gates::Get().headFacts :
		                a_cls == sp::Cls::kMark                                                         ? gates::Get().partyMarks && gates::Get().partyTravel :
		                a_cls == sp::Cls::kUse                                                          ? gates::Get().activatorFacts :
		                a_cls == sp::Cls::kAnim                                                         ? gates::Get().animFacts :
		                                                                                                  true;
		return Gate() && on && sp::Info(a_cls).built && g_serverReady;
	}

	void OnWorldRef(std::uint32_t a_serverForm, RE::TESObjectREFR* a_ref, std::uint8_t a_flags)
	{
		if (!Owns(sp::Cls::kEnable) || !a_ref || (a_flags & sk::net::WorldRef::kTrigger) != 0 || (a_flags & sk::net::WorldRef::kActor) != 0) {
			return;  // (triggers fire and disable themselves per game; actors: deaths and spawns are their own classes)
		}
		const bool enabled = (a_flags & sk::net::WorldRef::kDisabled) == 0;
		Rebaseline();
		if (g_enabledSeen.size() >= 4096 && !g_enabledSeen.contains(a_serverForm)) {
			return;  // (bounded: the report's set is at most 1024 per report; past this the oldest seen stay, the newest wait)
		}
		const auto [it, first] = g_enabledSeen.try_emplace(a_serverForm, enabled);
		if (first) {
			if (auto v = g_mirror.Loaded(sp::Cls::kEnable, a_serverForm, Now())) {
				Want_(sp::Cls::kEnable, a_serverForm, *v);  // (first seen this session: the ledger over the save)
			}
			return;
		}
		if (it->second != enabled) {
			it->second = enabled;
			Push({ sp::Cls::kEnable, a_serverForm, enabled ? 1 : 0, {}, false, replica::SpaceOf(a_ref), CellOf(a_ref), Now() });  // (a script's, or a trigger's: no causer)
		}
	}

	void OnGameLoaded()
	{
		ForgetScans("a save loaded or a new game");
		dest::Reloaded();
		mark::Reloaded();  // (r1093)
		usefact::Reloaded();  // (r1097)
		g_crimeConformed.clear();
		g_crimeAtLoad.clear();
		auto* pl = RE::PlayerCharacter::GetSingleton();
		auto* dh = RE::TESDataHandler::GetSingleton();
		if (!pl || !dh) {
			return;
		}
		std::unordered_map<std::uint32_t, sp::Bounty> save;
		for (auto* f : dh->GetFormArray<RE::TESFaction>()) {
			if (!f) {
				continue;
			}
			const auto gold = pl->GetCrimeGoldValue(f), violent = pl->GetViolentCrimeGoldValue(f);
			if (gold > 0 || violent > 0 || f->IsPlayerEnemy()) {
				g_crimeAtLoad[f->GetFormID()] = { static_cast<std::uint32_t>(gold), static_cast<std::uint32_t>(violent) };
				save[quests::ToServer(f->GetFormID())] = EngineBounty(f);
				logger::info("statepipe: at the load our crime state with {:08X} is bounty {}, violent {}, player-enemy {} (the save's)", f->GetFormID(), gold, violent,
					f->IsPlayerEnemy());
			}
		}
		g_bounty.saveGuard = gates::Get().saveBountyGuard;
		g_bounty.Loaded(save);  // (conformed to the campaign's bounty facts once the ledger is live: BountyTick)
	}

	// The bounty fact, each frame: after a load, once the ledger is here, our crime state is made the campaign's (its facts in our character
	// scope; none where it has none); then a 1 Hz poll reports any change of ours (a crime, a fine paid, jail) as the campaign's fact.
	void BountyTick(std::uint16_t a_id, double a_now)
	{
		auto* pl = RE::PlayerCharacter::GetSingleton();
		auto* dh = RE::TESDataHandler::GetSingleton();
		if (!pl || !dh || !a_id || !g_mirror.Live() || !g_serverReady || !pl->Is3DLoaded()) {
			return;
		}
		if (g_bounty.ConformOwed()) {
			std::vector<std::uint32_t> campaign;
			g_mirror.ForEachLedger([&](sp::Cls a_c, std::uint32_t a_subject, std::int32_t) {
				if (a_c == sp::Cls::kBounty) {
					campaign.push_back(a_subject);
				}
			});
			const auto apply = g_bounty.Conform(
				campaign, [](std::uint32_t f) { return g_mirror.Ledger(sp::Cls::kBounty, f); },
				[](std::uint32_t f) { return g_mirror.Pending(sp::Cls::kBounty, f); }, a_now);
			logger::info("statepipe: the bounty conform after the load: {} campaign bounty fact(s), {} faction(s) put right", campaign.size(), apply.size());
			for (const auto& [f, b] : apply) {
				ShowBounty(f, b, "after the load");
			}
			g_bountyPollAt = a_now + sp::BountyWatch::kQuiet;
			return;
		}
		if (a_now < g_bountyPollAt) {
			return;
		}
		g_bountyPollAt = a_now + 1.0;
		std::set<std::uint32_t> watch;
		g_bounty.ForEachWatched([&](std::uint32_t f) { watch.insert(f); });
		for (auto* f : dh->GetFormArray<RE::TESFaction>()) {
			if (!f) {
				continue;
			}
			const auto fac = quests::ToServer(f->GetFormID());
			ClearEngineEnemy(f, "its own crime code or the save");
			const auto b = EngineBounty(f);
			if (b.None() && !watch.contains(fac)) {
				continue;
			}
			if (const auto v = g_bounty.Seen(fac, b, a_now)) {
				Obs o{ sp::Cls::kBounty, fac, *v, { sp::CauserKind::kMyPlayer, true, a_id }, false, replica::SpaceOf(pl), CellOf(pl), a_now };
				o.scope = sp::kCharacter | a_id;
				Observe(o);
				logger::info("statepipe: our crime state with {:08X} is now bounty {}, violent {}, player-enemy {}: told as the campaign's fact", f->GetFormID(),
					b.nonViolent, b.violent, b.enemy);
			}
		}
		// (mq-run round 56, [Experimental] SaveBountyGuard) the save's own crime state back over the campaign's: shown as the campaign's again,
		// never told as ours (BountyWatch::Seen)
		for (const auto& [f, b] : g_bounty.TakeReassert()) {
			logger::info("statepipe: our crime state with {:08X} is the save's again (not a crime of this session): not told; the campaign's put back", f);
			ShowBounty(f, b, "the save's state came back");
		}
	}

	void Install()
	{
		if (!Gate()) {
			return;
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESOpenCloseEvent>(&g_sinks);
			src->AddEventSink<RE::TESLockChangedEvent>(&g_sinks);
			src->AddEventSink<RE::TESDeathEvent>(&g_sinks);
			src->AddEventSink<RE::TESActivateEvent>(&g_sinks);
			src->AddEventSink<RE::TESCellAttachDetachEvent>(&g_sinks);
			src->AddEventSink<RE::TESResetEvent>(&g_sinks);
			src->AddEventSink<RE::TESFurnitureEvent>(&g_sinks);
			src->AddEventSink<RE::TESEquipEvent>(&g_sinks);
			src->AddEventSink<RE::TESDestructionStageChangedEvent>(&dest::g_sink);  // (round 247; always since r721)
		}
		if (auto* ui = RE::UI::GetSingleton()) {
			g_loadingMenu = ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);  // (installed while a load is up: its close is still seen)
			ui->AddEventSink<RE::MenuOpenCloseEvent>(&g_menuSink);
		}
		logger::info("statepipe: sinks installed (open/close, lock, death, activate, cell attach, reset)");
	}

	bool RegisterPapyrus(RE::BSScript::IVirtualMachine* a_vm)
	{
		if (!a_vm || !Gate() || !gates::Get().statePipeTraps) {
			return true;
		}
		a_vm->RegisterFunction("BlockActivation", "ObjectReference", traps::BlockActivationNative);
		logger::info("traps: ObjectReference.BlockActivation is ours (a held trap trigger's script cannot unblock it)");
		return true;
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h: the ledger's own go in ForgetOldEpoch)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size() + g_fightGroups.size();
		g_inbox.clear();
		g_newRun.Set();
		g_fightGroups.clear();  // (told outside the `state` facts: at the welcome, never at the epoch, which comes after this server's own groups)
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns == "shieldkin.fight") {
			// (the server's fights) `on`, and `group <npc> <ids|->`: latest wins, every group again on join (fights.rs)
			std::scoped_lock l(g_lock);
			if (a_event.name == "on") {
				if (!g_fightsOn) {
					logger::info("fights: the server runs hostile NPCs' fights: StartCombat, StopCombat and Kill here become requests");
				}
				g_fightsOn = true;
			} else if (a_event.name == "group") {
				const auto sp = a_event.payload.find(' ');
				const auto g = words::ParseGroup(a_event.payload);
				const auto  npc = g.npc;
				if (!unresolved::WholeGroup(a_event.payload)) {
					unresolved::Payload("fight group", a_event.payload);
				}
				const auto& ids = g.ids;
				if (ids.empty()) {
					g_fightGroups.erase(npc);
				} else {
					g_fightGroups[npc] = ids;
				}
				logger::info("fights: {:08X}'s fight: {}", npc, ids.empty() ? std::string("over") : a_event.payload.substr(sp + 1));
			}
			return;
		}
		if (a_event.ns == "shieldkin.savetruth" && gates::Get().kindsDigest) {  // (r883, KindsDigest) answered on the main thread (SaveTruth)
			std::scoped_lock l(g_lock);
			if (g_inbox.size() < kQueueCap) {
				g_inbox.push_back(a_event);
			}
			return;
		}
		if (!Gate() || (a_event.ns != sp::kNs && !(a_event.ns == "shieldkin.coop" && a_event.name == "npchit" && gates::Get().statePipeCombat))) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_inbox.size() < kQueueCap) {
			g_inbox.push_back(a_event);
		}
	}

	namespace
	{
		void CalmUnfacted()
		{
			auto* pl = RE::PlayerCharacter::GetSingleton();
			auto* lists = RE::ProcessLists::GetSingleton();
			if (!pl || !lists) {
				return;
			}
			std::set<std::uint32_t> facts, pending;
			{
				std::scoped_lock l(g_lock);
			}
			for (const auto& h : lists->highActorHandles) {
				auto  ap = h.get();
				auto* a = ap.get();
				if (!a || a == pl || a->IsDead() || !a->Is3DLoaded() || avatars::IsBody(a) || a->GetFormID() >= 0xFF000000u || a->IsPlayerTeammate()) {
					continue;
				}
				const auto f = a->GetFormID();
				const auto subj = quests::ToServer(f);
				const auto hv = g_mirror.Ledger(sp::Cls::kHostile, subj).value_or(0);
				const auto tv = static_cast<std::uint32_t>(g_mirror.Ledger(sp::Cls::kTarget, subj).value_or(0));
				const bool fact = hv != 0 || (tv & 0xFF000000u) == sp::kPlayerTarget;
				if (fact) {
					facts.insert(f);
				}
				auto* crime = a->GetCrimeFaction();
				if (!crime) {
					continue;  // (a crime faction only: a villager, a merchant, a guard, a soldier; a bandit or a wolf is the engine's)
				}
				std::string detail;
				const auto  why = HostileWhy(a, pl, &detail);
				const bool  hostileHere = a->IsHostileToActor(pl);
				const char* where = npcs::IsReplica(a) ? "a replica here" : "its AI runs here";
				// (the measurement: each crime-faction NPC this engine calls hostile, or that carries a cause, once, with every cause)
				if ((hostileHere || why != 0) && g_whyLogged.insert(f).second) {
					logger::info("statepipe: hostile-why {} ({:08X}, {}; party fact {}, server fight {}): {}", a->GetName(), f, where, fact,
						fights::Fighting(f), detail);
				}
				// (ReplicaCrimeCalm, mq-run round 57) a copy whose AI is elsewhere: our own bounty with its faction is no cause on this screen alone;
				// (ReplicaGuardCalm, round 58) nor for a guard's copy: the guard's owner decides, and its copy there is at peace with our body
				const bool elsewhere = npcs::IsReplica(a) || npcs::IsServerDriven(a);
				const bool guardCalm = gates::Get().replicaGuardCalm;
				const bool bounty = sk::net::coop::BountyMakesGuardFoe(a->IsGuard(),
					g_mirror.Ledger(sp::Cls::kBounty, quests::ToServer(crime->GetFormID())).value_or(0) > 0, elsewhere, guardCalm);
				const bool replicaCalm = gates::Get().replicaCrimeCalm && elsewhere &&
				                         sk::net::coop::CalmReplicaHostility(fights::Fighting(f), true, a->IsGuard() && !guardCalm, why, fact || bounty, pending.contains(f));
				if (replicaCalm && (why & sk::net::coop::kWhyShared) != 0 && g_replicaCalmLogged.insert(f).second) {
					logger::info("statepipe: {} ({:08X}, {}) hostile to our player for our own bounty with its faction alone, no party fact, no server "
						"fight: put right ({}): {}", a->GetName(), f, where, a->IsGuard() ? "ReplicaGuardCalm" : "ReplicaCrimeCalm", detail);
				}
				if (!replicaCalm && !sk::net::coop::CalmUnfactedHostility(fights::Fighting(f), true, why, fact || bounty, pending.contains(f))) {
					// (put right a while ago and still hostile here: the cause we could not clear, once)
					if (const auto it = g_calmAt.find(f); hostileHere && it != g_calmAt.end() && Now() - it->second > 3.0 && g_stillLogged.insert(f).second) {
						logger::info("statepipe: {} ({:08X}) still hostile to our player {:.0f} s after TownCalm: {}", a->GetName(), f, Now() - it->second, detail);
					}
					continue;
				}
				// our player's crime state there with no bounty fact behind it (the save's): conformed to the campaign's, no bounty, not an enemy
				// The campaign's fact, whatever it is: a bounty fact in our scope is applied where it arrives (the "set" below); none means
				// none. Only what the save brought (g_crimeAtLoad): a crime of this session is never wiped.
				const auto atLoad = g_crimeAtLoad.find(crime->GetFormID());
				const bool saves = atLoad != g_crimeAtLoad.end() && static_cast<std::uint32_t>(pl->GetCrimeGoldValue(crime)) <= atLoad->second.gold &&
				                   static_cast<std::uint32_t>(pl->GetViolentCrimeGoldValue(crime)) <= atLoad->second.violent;
				if ((why & sk::net::coop::kWhyPlayerCrime) && !saves && g_crimeConformed.insert(crime->GetFormID()).second) {
					// (round 162: the campaign's value printed, not assumed none: a bounty kept here that the ledger lacks is a leak to look for)
					logger::info("statepipe: our crime state with {:08X} (bounty {}, violent {}, player-enemy {}; the campaign's {:08X}) is not the save's "
						"(at the load: {}): kept, a crime of this session (StatePipeCombat {}: {})", crime->GetFormID(), pl->GetCrimeGoldValue(crime),
						pl->GetViolentCrimeGoldValue(crime), crime->IsPlayerEnemy(),
						static_cast<std::uint32_t>(g_mirror.Ledger(sp::Cls::kBounty, quests::ToServer(crime->GetFormID())).value_or(0)),
						atLoad == g_crimeAtLoad.end() ? std::string("none") :
						std::format("{} / {}", atLoad->second.gold, atLoad->second.violent), gates::Get().statePipeCombat ? "on" : "off",
						"the bounty fact tells the server");
				}
				const bool campaignBounty = g_mirror.Ledger(sp::Cls::kBounty, quests::ToServer(crime->GetFormID())).value_or(0) != 0;
				if ((why & sk::net::coop::kWhyPlayerCrime) && saves && !campaignBounty && g_crimeConformed.insert(crime->GetFormID()).second) {
					const auto fac = quests::ToServer(crime->GetFormID());
					CmdArg     zero;
					zero.kind = CmdArg::Kind::kInt, zero.i = 0;
					logger::info("statepipe: our crime state with {:08X} (bounty {}, violent {}, player-enemy {}) has no campaign bounty: conformed to none (TownCalm)",
						crime->GetFormID(), pl->GetCrimeGoldValue(crime), pl->GetViolentCrimeGoldValue(crime), crime->IsPlayerEnemy());
					Queue("Faction.SetCrimeGold", fac, { zero });
					Queue("Faction.SetCrimeGoldViolent", fac, { zero });
					Queue("Faction.SetPlayerEnemy", fac, { Bool(false) });
					g_bounty.Shown(fac, {}, Now());
				}
				// this game's own causes, put right: the save's angry and attack-on-sight flags cleared, its fight on a player stopped
				auto& flags = a->GetActorRuntimeData().boolFlags;
				flags.reset(RE::Actor::BOOL_FLAGS::kAngryWithPlayer);
				flags.reset(RE::Actor::BOOL_FLAGS::kAttackOnSight);
				Queue("Actor.StopCombat", subj, {});
				Queue("Actor.StopCombatAlarm", subj, {});
				g_calmAt[f] = Now();
				++g_calmed;
				if (g_calmLogged.insert(f).second) {
					logger::info("statepipe: {} ({:08X}) hostile to a player here ({}) with no party fact and no shared cause: put right (TownCalm; {} so far): {}",
						a->GetName(), f, where, g_calmed, detail);
				}
			}
			// (and whoever fights an NPC just put right, where the server has no fight: Hadvar killed Gerdur, Sven and Faendal in the host's game,
			// batch-1120-1115, defending its player from them; a crime-faction NPC or a player's follower)
			const double now = Now();
			for (const auto& h : lists->highActorHandles) {
				auto  ap = h.get();
				auto* a = ap.get();
				if (!a || a == pl || a->IsDead() || !a->IsInCombat() || avatars::IsBody(a) || a->GetFormID() >= 0xFF000000u) {
					continue;
				}
				const auto tp = a->GetActorRuntimeData().currentCombatTarget.get();
				auto*      t = tp.get();
				const auto it = t ? g_calmAt.find(t->GetFormID()) : g_calmAt.end();
				if (it == g_calmAt.end() || now - it->second > 15.0 || fights::Fighting(a->GetFormID()) || fights::Fighting(t->GetFormID()) ||
					(!a->GetCrimeFaction() && !a->IsPlayerTeammate())) {
					continue;
				}
				Queue("Actor.StopCombat", quests::ToServer(a->GetFormID()), {});
				if (g_calmLogged.insert(a->GetFormID()).second) {
					logger::info("statepipe: {} ({:08X}) fought {} ({:08X}), put right here, with no server fight: stopped (TownCalm)", a->GetName(),
						a->GetFormID(), t->GetName(), t->GetFormID());
				}
			}
			std::scoped_lock l(g_lock);
			g_factFoes.swap(facts);
		}

		// ([Experimental] OwnFightStop, mq-run round 87; 1 Hz, game thread) a story NPC whose AI runs here, in this engine's own fight with
		// our player or a player's body that the server has not taken (net Coop.h StopsOwnFight): stopped after the grace, and told to the
		// server as an observation (`own`, fights.rs). Leg 11: the host's Paarthurnax breathed on its player and killed two bodies.
		void StopOwnFights(double a_now)
		{
			auto* pl = RE::PlayerCharacter::GetSingleton();
			auto* lists = RE::ProcessLists::GetSingleton();
			if (!pl || !lists || !gates::Get().ownFightStop) {
				return;
			}
			std::set<std::uint32_t> seen;
			for (const auto& h : lists->highActorHandles) {
				auto  ap = h.get();
				auto* a = ap.get();
				if (!a || a == pl || a->IsDead() || !a->IsInCombat() || avatars::IsBody(a) || a->GetFormID() >= 0xFF000000u) {
					continue;
				}
				const auto f = a->GetFormID();
				const auto tp = a->GetActorRuntimeData().currentCombatTarget.get();
				auto*      t = tp.get();
				const bool onParty = t && (t == pl || avatars::IsBody(t));
				const bool aiHere = !npcs::IsReplica(a) && !npcs::IsServerDriven(a);
				if (!onParty || !aiHere || !OwnFightOnly(a)) {
					continue;
				}
				seen.insert(f);
				const double since = g_ownFightSince.try_emplace(f, a_now).first->second;
				if (!sk::net::coop::StopsOwnFight(true, fights::On(), aiHere, onParty, true, a_now - since)) {
					continue;
				}
				auto& flags = a->GetActorRuntimeData().boolFlags;
				flags.reset(RE::Actor::BOOL_FLAGS::kAngryWithPlayer);
				flags.reset(RE::Actor::BOOL_FLAGS::kAttackOnSight);
				Queue("Actor.StopCombat", quests::ToServer(f), {});
				std::string detail;
				HostileWhy(a, pl, &detail);
				const std::string target = t == pl ? std::format("p{}", net::MyId()) : std::format("{:08X}", t->GetFormID());
				if (const auto it = g_ownFightTold.find(f); it == g_ownFightTold.end() || a_now - it->second > 30.0) {
					g_ownFightTold[f] = a_now;
					fights::Request("own", std::format("{:08X} {}", quests::ToServer(f), target));
					logger::info("statepipe: {} ({:08X}), a story NPC whose AI runs here, fought {} ({:08X}) {:.0f} s in this engine alone, no fight of the "
					             "server's: stopped, told the server (OwnFightStop): {}",
						a->GetName(), f, t->GetName(), t->GetFormID(), a_now - since, detail);
				}
			}
			std::erase_if(g_ownFightSince, [&](const auto& e) { return !seen.contains(e.first); });
		}

		// ([Experimental] ServerFightWord, FightWord.h; mq-run round 424; 1 Hz, game thread) an NPC whose AI runs here that is no foe of the
		// player by the game's data (a crime-faction NPC: a guard, a Companion, a townsperson, with no war cause and no Aggression that
		// attacks neutrals), in this engine's combat with our player or a player's body on a crime's ground (the faction's flag, an alarm),
		// with no fight of the server's between it and that player and no party fact: stopped after the grace, and told to the server as
		// an observation (`own`). A foe by data (a draugr, a bandit, a wolf: no crime faction) is never stopped: its engine begins the
		// fight and the server adopts it (fights.rs on_owner_combat).
		void StopUnwordedFights(double a_now)
		{
			auto* pl = RE::PlayerCharacter::GetSingleton();
			auto* lists = RE::ProcessLists::GetSingleton();
			if (!pl || !lists || !gates::Get().serverFightWord) {
				return;
			}
			static std::map<std::uint32_t, double> s_since, s_told;
			const bool                             fightsOn = fights::On();
			std::set<std::uint32_t>                seen;
			for (const auto& h : lists->highActorHandles) {
				auto  ap = h.get();
				auto* a = ap.get();
				if (!a || a == pl || a->IsDead() || !a->IsInCombat() || avatars::IsBody(a) || a->GetFormID() >= 0xFF000000u || a->IsPlayerTeammate()) {
					continue;
				}
				const auto f = a->GetFormID();
				const auto tp = a->GetActorRuntimeData().currentCombatTarget.get();
				auto*      t = tp.get();
				const bool onPlayer = t && (t == pl || avatars::IsBody(t));
				const bool aiHere = !npcs::IsReplica(a) && !npcs::IsServerDriven(a);
				if (!onPlayer || !aiHere || (gates::Get().ownFightStop && OwnFightOnly(a))) {
					continue;  // (a story NPC's own fight is StopOwnFights')
				}
				const auto subj = quests::ToServer(f);
				const auto who = t == pl ? net::MyId() : avatars::PlayerOf(t);
				bool       fact = false;
				{
					std::scoped_lock l(g_lock);
					fact = g_factFoes.contains(f);
				}
				fact = fact || g_mirror.Ledger(sp::Cls::kHostile, subj).value_or(0) != 0 ||
				       (static_cast<std::uint32_t>(g_mirror.Ledger(sp::Cls::kTarget, subj).value_or(0)) & 0xFF000000u) == sp::kPlayerTarget;
				const bool crime = a->GetCrimeFaction() != nullptr;
				const bool byData = fightword::HostileByData(crime, crime && (HostileWhy(a, pl) & sk::net::coop::kWhyWar) != 0,
					static_cast<int>(a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kAggression)));
				const bool server = fights::With(f, who);
				if (fightword::OwnedCombatStands(true, fightsOn, aiHere, onPlayer, byData, server, fact)) {
					continue;
				}
				seen.insert(f);
				const double since = s_since.try_emplace(f, a_now).first->second;
				if (!fightword::StopsOwnedCombat(true, fightsOn, aiHere, onPlayer, byData, server, fact, a_now - since)) {
					continue;
				}
				auto& flags = a->GetActorRuntimeData().boolFlags;
				flags.reset(RE::Actor::BOOL_FLAGS::kAngryWithPlayer);
				flags.reset(RE::Actor::BOOL_FLAGS::kAttackOnSight);
				Queue("Actor.StopCombat", subj, {});
				if (const auto it = s_told.find(f); it == s_told.end() || a_now - it->second > 30.0) {
					s_told[f] = a_now;
					std::string detail;
					HostileWhy(a, pl, &detail);
					fights::Request("own", std::format("{:08X} {}", subj, t == pl ? std::format("p{}", net::MyId()) : std::format("{:08X}", t->GetFormID())));
					logger::info("statepipe: {} ({:08X}), an NPC whose AI runs here, no foe of the player by the game's data, began combat on {} (#{}) in this engine alone {:.0f} s ago, no "
					             "fight of the server's with that player (in any fight of the server's: {}), no party fact: stopped, told the server (ServerFightWord): {}",
						a->GetName(), f, t->GetName(), who, a_now - since, fights::Fighting(f), detail);
				}
			}
			std::erase_if(s_since, [&](const auto& e) { return !seen.contains(e.first); });
		}

		// ([Experimental] UnshownReport, ShowRules.h; mq-run round 87; 1 Hz, game thread) each foe of the server's whose fight has our player in
		// it: shown here, or enabled here when in memory and disabled, and `unshown` / `shown` told the server (fights.rs never targets our
		// player with a foe our screen cannot show). Leg 4: 608 blows of a skeever two games never enabled.
		void ShowTick(double a_now)
		{
			if (!gates::Get().unshownReport || !fights::On()) {
				return;
			}
			std::map<std::uint32_t, bool> foes;  // group id -> our player in its fight
			{
				std::scoped_lock l(g_lock);
				for (const auto& [npc, ids] : g_fightGroups) {
					foes[npc] = ids.contains(net::MyId());
				}
			}
			for (const auto& [npc, u] : g_unshown) {
				if (u.told) {
					foes.try_emplace(npc, false);
				}
			}
			for (const auto& [npc, inFight] : foes) {
				auto* a = servermade::Made(npc) ? spawns::Lookup(npc) : spawns::Body(quests::ToLocal(npc));
				const auto seen = !a ? show::Seen::kMissing : a->IsDisabled() ? show::Seen::kDisabled : !a->Is3DLoaded() ? show::Seen::kNo3D : show::Seen::kShown;
				auto& u = g_unshown[npc];
				const bool ourSwap = a && leveledpick::OursDown(a->GetFormID());  // (r1006: shown again by LeveledPick, as the server's kind)
				if (show::EnablesHere(true, seen, inFight, ourSwap) && !servermade::Made(npc) && a_now - u.enabledAt > 5.0) {
					u.enabledAt = a_now;
					Queue("ObjectReference.Enable", npc, { Bool(false) });
					logger::info("statepipe: the server's foe {:08X} is disabled here while our player is in its fight: enabled here (UnshownReport)", npc);
				}
				const auto say = show::Step(u, true, inFight, seen, a_now);
				if (say == show::Say::kUnshown) {
					fights::Request("unshown", std::format("{:08X}", npc));
					logger::warn("statepipe: the server's foe {:08X} is in a fight with our player but not shown here ({}) for {:.0f} s: told the server",
						npc, seen == show::Seen::kMissing ? "not in this game's memory" : seen == show::Seen::kDisabled ? "disabled here" : "its 3D not loaded",
						a_now - u.since);
				} else if (say == show::Say::kShown) {
					fights::Request("shown", std::format("{:08X}", npc));
					logger::info("statepipe: the server's foe {:08X} is shown here now: told the server", npc);
				}
				if (!inFight && !u.told && u.since < 0.0) {
					g_unshown.erase(npc);
				}
			}
		}
	}

	void Update(bool a_underMenu)
	{
		if (!Gate() || !RE::PlayerCharacter::GetSingleton()) {
			return;
		}
		const double now = Now();
		const auto   id = net::MyId();
		if (const auto join = net::Joins(); id != g_lastId || join != g_lastJoin) {
			g_lastJoin = join;
			if (id != 0) {
				g_mirror.AlsoAcceptScope(sp::kCharacter | id);  // (our own bounties)
				g_mirror.OnDisconnected();  // a new connection: the ledger comes again, then `ready`
				for (const auto& p : g_out) {
					Send("chg", p);
					++g_sent;
				}
				if (!g_out.empty()) {
					logger::info("statepipe: {} changes made while not connected told now", g_out.size());
				}
				g_out.clear();
				g_mirror.Refresh(now);
			} else {
				// not connected: the ledger held here may be an old run's by the time we are again (a restarted server); a load meanwhile
				// shows nothing of it, the next join's replay does (Mirror::Loaded; batch-1119-2124 combat-continuity-ends)
				g_mirror.OnConnectionLost();
			}
			g_lastId = id;
		}
		BountyTick(id, now);
		std::deque<Obs>               obs;
		std::deque<Load>              loads;
		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			obs.swap(g_obs);
			loads.swap(g_loads);
			in.swap(g_inbox);
			if (g_newRun.Take()) {
				// (r1097: the server numbers its blows from 1 in each run. Kept, leg 00's 0005 launch, 28 Dec: 29 blows in four runs, 16 applied in
				// every game, the 13 whose number an earlier run had used dropped as repeats: the player took no harm from them)
				g_npcHitSeen = sk::net::delivery::Seen(8192);
			}
			if (a_underMenu) {
				// (r1126, MenuPassFacts) a pausing menu is up: the facts are applied and reported now; a blow on our player waits for the next
				// frame, as it always did under such a menu (in its order, before what comes later)
				std::deque<sk::net::ModEvent> blows, rest;
				for (auto& m : in) {
					(m.ns == "shieldkin.coop" ? blows : rest).push_back(std::move(m));
				}
				in.swap(rest);
				g_inbox.swap(blows);
			}
		}
		for (const auto& m : in) {
			if (m.ns == "shieldkin.savetruth") {
				SaveTruth(m);
				continue;
			}
			if (m.ns == "shieldkin.coop") {  // (StatePipeCombat) "npchit <npc> <victim> <dmg> <kind> <owner>:<id>": once, in the victim's game; a reaction elsewhere
				const auto h = words::ParseNpcHit(sk::net::coop::Words(m.payload));
				if (!h) {
					unresolved::Payload("coop npchit", m.payload);
					continue;
				}
				const auto  npc = h->npc;
				const auto  victim = h->victim;
				const float dmg = h->damage;
				const auto  owner = h->owner;
				const auto  hid = h->id;
				if (!g_npcHitSeen.First(sk::net::delivery::EventKey(owner, hid))) {
					continue;  // (a repeat: applied once)
				}
				auto* attacker = spawns::ActorOf(npc);  // (r1011: one the server made by its NetId; its blow had no striker here)
				if (!attacker && npc) {
					unresolved::Ref("coop npchit", npc, unresolved::kAnyActor, "the blow lands with no striker here", true);
				}
				if (victim == id) {
					auto* pl = RE::PlayerCharacter::GetSingleton();
					pl->DoDamage(dmg, attacker, true);  // (the blow the NPC's owner saw land: here, once; downed by our own clamp if it is too much)
					++g_npcHitsTaken;
					logger::info("statepipe: npchit {:08X} -> us: {:.1f} damage (#{}'s id {})", npc, dmg, owner, hid);
				} else if (auto* body = avatars::BodyOf(victim)) {
					body->NotifyAnimationGraph("recoilStart");  // (the same blow, seen landing on that player's body here)
					++g_npcHitsPlayed;
					logger::info("statepipe: npchit {:08X} -> #{}: reaction on their body (#{}'s id {})", npc, victim, owner, hid);
				} else {
					unresolved::Ref("coop npchit", sp::kPlayerTarget | victim, unresolved::kPlayer, "over: a flinch on nobody here");
				}
				continue;
			}
			if (m.name == "set") {
				if (auto s = sp::DecodeSet(m.payload)) {
					if (s->cls == sp::Cls::kBounty) {
						if (auto v = g_mirror.OnSet(*s, id); v && s->scope == (sp::kCharacter | id) && !g_bounty.ConformOwed()) {
							// (our bounty as the campaign has it: a rejoin, another game's word on it; after a load the conform applies it)
							auto* fac = RE::TESForm::LookupByID<RE::TESFaction>(quests::ToLocal(s->subject));
							if (!fac) {
								unresolved::Record("state set bounty", s->subject);
							}
							if (fac && sp::PackBounty(EngineBounty(fac)) != *v) {
								ShowBounty(s->subject, sp::UnpackBounty(*v), "the campaign's fact");
							} else {
								g_bounty.Shown(s->subject, sp::UnpackBounty(*v), Now());
							}
						}
						continue;
					}
					if (s->cls == sp::Cls::kRide) {
						// (mq-run round 392) a player's seat on the ride: the mirror holds it (and acks it); nothing is applied here. The
						// ride's code reads it each frame (LedgerValue; RideSeatRules.h) under [Experimental] RideSeatFromServer.
						if (const auto v = g_mirror.OnSet(*s, id)) {
							logger::info("statepipe: ride {:08X}: slot {} ({})", s->subject, *v, *v > 0 ? "rides" : "does not ride");
						}
						ForgetOldEpoch();
						continue;
					}
					if (s->cls == sp::Cls::kSeatMk) {
						// (r1032) an actor's marker on its furniture: held (and acked) by the mirror; the seat's entry reads it (PuppetSeat.h)
						if (const auto v = g_mirror.OnSet(*s, id)) {
							logger::info("statepipe: seat marker of {:08X}: {}", s->subject, *v > 0 ? std::format("{} (of furniture ..{:06X})", *v & 0x1F, *v >> 5) : "none");
						}
						ForgetOldEpoch();
						continue;
					}
					if ((s->cls == sp::Cls::kHostile || s->cls == sp::Cls::kTarget) && Owns(s->cls)) {
						const auto v0 = g_mirror.OnSet(*s, id);
						ForgetOldEpoch();  // (a new run's first word may be this set: the old run's targets go before this one is kept)
						if (auto v = v0) {
							auto* npc = RE::TESForm::LookupByID<RE::Actor>(quests::ToLocal(s->subject));
							const bool ours = npc && !npc->IsDead() && !npcs::IsReplica(s->subject);  // (the game that runs its AI acts; replicas follow its stream)
							if (!spawns::RefOf(s->subject)) {
								unresolved::Ref(s->cls == sp::Cls::kTarget ? "state set target" : "state set hostile", s->subject, unresolved::kAnyActor,
									"held by the ledger's mirror, read each second", true);
							}
							if (s->cls == sp::Cls::kTarget && *v != 0 && !TargetRef(static_cast<std::uint32_t>(*v))) {
								unresolved::Ref("state set target", static_cast<std::uint32_t>(*v), unresolved::kAnyActor | unresolved::kPlayer, "held, looked up when it is asked for", true);
							}
							if (s->cls == sp::Cls::kTarget) {
								g_targets[s->subject] = static_cast<std::uint32_t>(*v);
							} else if (*v != 0 && ours) {
								// angered by a crime: at the thief only (the user's rule, co-op and the Realm alike); mates who defend the thief join
								// by their own blows. The bounty stays the thief's (each game's own crime gold). No thief here (another space): nothing.
								auto* who = TargetRef(sp::kPlayerTarget | s->causer);
								if (!who) {
									continue;
								}
								CmdArg t;
								t.kind = CmdArg::Kind::kForm, t.form = who->GetFormID();
								Queue("Actor.StartCombat", s->subject, { t });
								++g_combatApplied;
								logger::info("statepipe: hostile {:08X}: #{}'s crime; our copy turns on {:08X}", s->subject, s->causer, who->GetFormID());
							} else if (*v == 0 && ours) {
								Queue("Actor.StopCombat", s->subject, {});  // (calming: stop combat and the alarm only; never removed)
								Queue("Actor.StopCombatAlarm", s->subject, {});
								++g_combatApplied;
								logger::info("statepipe: hostile {:08X} cleared: our copy calms", s->subject);
							}
						}
						continue;
					}
					const bool grant = s->cls == sp::Cls::kItem || s->cls == sp::Cls::kCont;
					const bool gated = (s->cls == sp::Cls::kFurn || s->cls == sp::Cls::kEquip) && !Owns(s->cls);
					const auto v = g_mirror.OnSet(*s, id);
					ForgetOldEpoch();
					if (v && !gated && (!grant || (gates::Get().statePipeItems && s->by != id))) {
						Want_(s->cls, s->subject, *v);  // (a grant: not in the winner's game, whose pickup already ran)
					}
				} else {
					unresolved::Payload("state set", m.payload);
				}
			} else if (m.name == "deny") {
				if (auto d = sp::DecodeDeny(m.payload)) {
					logger::info("statepipe: the server refused our {} {:08X} ({})", std::string(sp::Info(d->cls).name), d->subject, d->why);
					if (d->cls == sp::Cls::kDeath && gates::Get().refusedDeathPutBack) {
						if (puppet::RefusalSaysAlive(d->why)) {
							npcs::DeathRefused(d->subject);  // (r940: every refusal, the Guardian's `story` word too, by the one path)
						}
					} else if (d->cls == sp::Cls::kDeath && d->why == "story") {
						// (the server's word: a story NPC is never lost, statepipe.rs story_keeps: the Guardian puts it back up here)
						story::Keep(quests::ToLocal(d->subject));
					}
					g_mirror.denyPutsBack = gates::Get().denyPutsBack;  // (r1002)
					if (auto v = g_mirror.OnDeny(*d)) {
						if (d->cls == sp::Cls::kTarget) {
							g_targets[d->subject] = static_cast<std::uint32_t>(*v);  // (as its `set`)
						} else if (d->cls != sp::Cls::kHostile && !((d->cls == sp::Cls::kFurn || d->cls == sp::Cls::kEquip) && !Owns(d->cls))) {
							Want_(d->cls, d->subject, *v);  // (hostile: the mirror's own; no NPC's AI runs here to calm)
						}
					}
				} else {
					unresolved::Payload("state deny", m.payload);
				}
			} else if (m.name == "unset") {
				if (auto u = sp::DecodeUnset(m.payload)) {
					g_mirror.OnUnset(*u);
					ForgetOldEpoch();
					g_want.erase(sp::Key(u->cls, u->subject));
					if (u->cls == sp::Cls::kTrap) {
						traps::Unset(u->subject);
					}
					if (u->cls == sp::Cls::kLvl) {
						leveledpick::Want(u->subject, 0);  // (a realm's expired pick: forgotten here; the next told is shown)
					}
					if (u->cls == sp::Cls::kTarget) {
						g_targets.erase(u->subject);  // (its AI stopped running anywhere: it fights nobody)
					}
				} else {
					unresolved::Payload("state unset", m.payload);
				}
			} else if (m.name == "dq" && id != 0) {  // our digest of a cell differs from the ledger: what we show of each (desync.rs)
				AnswerDigest(m.payload);
			} else if (m.name == "ready") {
				g_mirror.OnReady(static_cast<std::uint32_t>(std::strtoul(m.payload.c_str(), nullptr, 16)), now);
				ForgetOldEpoch();
				if (!g_serverReady) {
					logger::info("statepipe: the server runs the pipeline ({}): doors, locks and deaths go through it", m.payload);
				}
				g_serverReady = true;
			}
		}
		for (const auto& l : loads) {
			// re-send on approach (statepipe.rs on_near): the server tells us the ledger's facts of a cell we just attached again, so a holder
			// here that let a fact go (a death held 30 min) never loses it; once per cell per 30 s, the server bounds the rest
			if (l.cell && id != 0 && g_serverReady && now - g_nearTold[l.cell] > 30.0) {
				if (g_nearTold.size() > 4096) {
					g_nearTold.clear();  // (bounded)
				}
				g_nearTold[l.cell] = now;
				Send("near", std::format("{:08X} {:08X}", l.cell, l.space));
			}
			if (l.actor) {
				if (auto v = g_mirror.Loaded(sp::Cls::kDeath, l.subject, now); v && *v != 0) {
					Want_(sp::Cls::kDeath, l.subject, *v);  // (dead by the ledger: killed here once it is in memory)
				}
				continue;
			}
			g_scan.Drop(l.subject);  // (loaded again: its state is the save's; learned anew by the scan)
			if (g_loadSeen.size() > 20000) {
				g_loadSeen.clear();  // (bounded)
			}
			g_loadSeen[l.subject] = now;
			for (auto c : { sp::Cls::kDoor, sp::Cls::kLock, sp::Cls::kEnable, sp::Cls::kAct2, sp::Cls::kRotor, sp::Cls::kSolved }) {
				if (auto v = g_mirror.Loaded(c, l.subject, now)) {
					Want_(c, l.subject, *v);  // a load (or the engine's reset of it): the save's state, then the ledger's over it
				}
			}
			if (l.reset && l.cell && id != 0 && now - g_resetTold[l.cell] > 10.0) {  // (every game that sees its cell reset says so: no cell owner)
				g_resetTold[l.cell] = now;
				Send("reset", std::format("{:08X} {:08X}", l.cell, l.space));
				logger::info("statepipe: cell {:08X} reset here: told the server (it decides; the ledger stands until it does)", l.cell);
			}
		}
		Rebaseline();
		std::size_t atLoad = 0;
		for (auto o : obs) {
			if (o.loadTime && Owns(o.cls)) {
				// the engine building the reference (a load's plugin and save state, or a cell buffered in), not a change: never told. The ledger's
				// value is what this game shows once the reference is here.
				if (auto v = g_mirror.AtLoad(o.cls, o.subject, now)) {
					Want_(o.cls, o.subject, *v);
				}
				++atLoad;
				continue;
			}
			if (o.cls == sp::Cls::kEquip && o.value == -1) {  // the right hand, now
				auto* a = RE::TESForm::LookupByID<RE::Actor>(o.subject);
				auto* h = a ? a->GetEquippedObject(false) : nullptr;
				if (!a) {
					continue;
				}
				o.value = h && h->GetFormID() < 0xFF000000u ? static_cast<std::int32_t>(quests::ToServer(h->GetFormID())) : 0;
				if (g_handSeen[o.subject] == o.value) {
					continue;  // (equip events for armour, the left hand: the right hand did not change)
				}
				g_handSeen[o.subject] = o.value;
			}
			Observe(o);
		}
		if (atLoad) {
			logger::info("statepipe: {} door/lock states seen at load (no causer; no 3D here, or the game loading): the save's, not told (the ledger's is shown)", atLoad);
		}
		for (auto it = g_drift.begin(); it != g_drift.end();) {
			if (now < it->second) {
				++it;
				continue;
			}
			const auto cls = sp::KeyCls(it->first);
			const auto subj = sp::KeySubject(it->first);
			if (auto l = g_mirror.Ledger(cls, subj)) {
				Want_(cls, subj, *l);  // the server's value put back (its NPC's seat or hand: this game is its puppet)
				logger::info("statepipe: {} {:08X} drifted here: the ledger's {} put back", std::string(sp::Info(cls).name), subj, *l);
			} else if (const auto was = g_driftWas.find(it->first); was != g_driftWas.end() && g_mirror.Live() && !g_mirror.Pending(cls, subj)) {
				Want_(cls, subj, was->second);  // (r1045: still no value of the server's: as it was before the puppet touched it, here only)
				logger::info("statepipe: {} {:08X} drifted here: no ledger value, back to {} as before", std::string(sp::Info(cls).name), subj, was->second);
			}
			g_driftWas.erase(it->first);
			it = g_drift.erase(it);
		}
		if (id != 0) {
			Dig(now);
		}
		if (id != 0) {
			for (const auto& r : g_mirror.Expire(now)) {
				logger::info("statepipe: no answer for our {} {:08X}: back to the ledger's {}", std::string(sp::Info(r.cls).name), r.subject, r.value);
				Want_(r.cls, r.subject, r.value);
			}
		}
		// enabled/disabled: the references the world report saw, looked at again each second while their cell is attached (a disabled one may
		// drop out of the report's nearby set: its last state would never change there)
		static double s_nextPoll = 0.0;
		if (Owns(sp::Cls::kEnable) && now >= s_nextPoll) {
			s_nextPoll = now + 1.0;
			for (auto& [form, was] : g_enabledSeen) {
				auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(form));
				auto* cell = ref ? ref->GetParentCell() : nullptr;
				if (!cell || !cell->IsAttached() || leveledpick::OursDown(ref->GetFormID())) {  // (r1006: our swap's moment is not the world's state)
					continue;
				}
				const bool enabled = !ref->IsDisabled();
				if (enabled != was) {
					was = enabled;
					Observe({ sp::Cls::kEnable, form, enabled ? 1 : 0, {}, false, replica::SpaceOf(ref), CellOf(ref), now });
				}
			}
		}
		// traps: the triggers near us blocked, the ones that fired here told, the server's springings run
		if (Owns(sp::Cls::kTrap)) {
			std::deque<RE::FormID> fired;
			{
				std::scoped_lock l(g_lock);
				fired.swap(traps::g_fired);
			}
			for (auto f : fired) {
				if (auto o = traps::Fired(f, now)) {
					Observe(*o);
				}
			}
			traps::Block(now, RE::PlayerCharacter::GetSingleton());
			traps::Run(now);
		}
		if (Owns(sp::Cls::kHead)) {
			head::Run();  // (round 270: the server's decapitations shown here)
		}
		if (Owns(sp::Cls::kMark)) {
			mark::Run(now);  // (round 276: our discoveries told, the party's markers on our map)
		}
		if (Owns(sp::Cls::kUse)) {
			usefact::Run(now);  // (round 292: our player's uses of table activators told, the party's run here as our player)
		}
		if (Owns(sp::Cls::kAnim)) {
			animfact::Run(now);  // (r567: the server's open/close animation states shown here)
		}
		if (Owns(sp::Cls::kDest)) {
			dest::Run(now);  // (round 247: our player's blows told, the ledger's stages caught up to)
		}
		if (Owns(sp::Cls::kLvl)) {
			leveledpick::Run(now);  // (the server's picks of placed leveled actors, shown here)
		}
		// two-state activators and puzzles: no engine event says one moved, so the activators near our player are scanned each second; a change
		// is attributed to whoever used it (or the lever that drives it) lately, else it is causer-less (every game that sees it tells it)
		static double s_nextScan = 0.0;
		auto*         player = RE::PlayerCharacter::GetSingleton();
		if (Owns(sp::Cls::kAct2) && now >= s_nextScan && player->Is3DLoaded()) {
			s_nextScan = now + 1.0;
			if (const auto space = replica::SpaceOf(player); space != g_scanSpace) {
				ForgetScans("arrived in another space");
				g_scanSpace = space;
			}
			RE::TES::GetSingleton()->ForEachReferenceInRange(player, 6000.0f, [&](RE::TESObjectREFR* r) {
				auto* b = r ? r->GetBaseObject() : nullptr;
				if (!b || !b->Is(RE::FormType::Activator) || !r->Is3DLoaded() || r->IsDisabled() || g_notPuzzle.contains(r->GetFormID())) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				std::optional<std::pair<sp::Cls, std::int32_t>> st;
				bool settled = true;
				if (const auto o = quests::TwoStateOpenOf(r)) {
					st = { sp::Cls::kAct2, *o ? 1 : 0 };
					if (gates::Get().act2Settle) {
						// (mq-run round 286, sk::net::state::TwoStateReport) while it moves only a use lately (its heading) is told; a causer-less
						// reading then, or while the ledger's value is being put on here, is not news (read again once it rests)
						bool used = false;
						{
							std::scoped_lock l(g_lock);
							const auto u = g_usedBy.find(quests::ToServer(r->GetFormID()));
							used = u != g_usedBy.end() && now - u->second.second < kGateBy;
						}
						settled = !quests::TwoStateQuiet(r, used);
					}
				} else if (const auto p = doors::ReadPuzzle(r)) {
					st = { p->rotor ? sp::Cls::kRotor : sp::Cls::kSolved, p->value };
					settled = p->settled;
				}
				if (!st) {
					if (g_notPuzzle.size() < 16384) {
						g_notPuzzle.insert(r->GetFormID());
					}
					return RE::BSContainer::ForEachResult::kContinue;
				}
				const auto form = quests::ToServer(r->GetFormID());
				if (!form) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				// (sk/net/StatePipe.h ScanRecord: a moving one is no reading; one not in the scan before -- its 3D just loaded here, a cell
				// entered again or a load -- shows the save's or this game's leftover, never a change: the ledger's is shown, as for a door seen
				// at load. batch-1110-0446 sc-act2-script-away: Bjorn came back to the keep, the portcullis loaded shut against his last scan's
				// open, his game told 0 as a witness and the ledger closed it for the whole party.)
				const auto step = g_scan.See(form, st->first, st->second, settled, now);
				if (step == sp::ScanRecord::Step::kBaseline) {
					if (auto v = g_mirror.Loaded(st->first, form, now)) {
						Want_(st->first, form, *v);  // (first seen here: the ledger over the save)
					}
				}
				if (step != sp::ScanRecord::Step::kChange) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				sp::Causer by{};
				{
					std::scoped_lock l(g_lock);
					if (auto u = g_usedBy.find(form); u != g_usedBy.end() && now - u->second.second < kGateBy) {
						by = u->second.first;
					}
				}
				Observe({ st->first, form, st->second, by, false, replica::SpaceOf(r), CellOf(r), now });
				return RE::BSContainer::ForEachResult::kContinue;
			});
			g_scan.Bound(8192);
		}
		if (gates::Get().statePipeCombat) {
			bool targeted = false;
			for (const auto& [npc, tv] : g_targets) {
				targeted = targeted || (id != 0 && tv == (sp::kPlayerTarget | id));
			}
			std::map<std::uint32_t, std::set<std::uint16_t>> groups;
			bool                                              fightsOn = false;
			{
				std::scoped_lock l(g_lock);
				groups = g_fightGroups;
				fightsOn = g_fightsOn;
			}
			for (const auto& [npc, g] : groups) {
				targeted = targeted || (id != 0 && g.contains(id));  // (in a server's fight: no rest, as for a lone player)
			}
			g_factsInCombat.store(targeted);
			// (the server's fights) a server foe fighting a mate or an NPC: our puppet of it fights that one's stand-in
			// here, so every game shows it fighting; and when our player is in its fight (its group) it is our player it fights here: the
			// engine counts a player in combat only when a foe has it as its target (the group's other targets are not reachable from here).
			// Its moves and blows are the server's either way (restrained; `npchit`).
			if (fightsOn && id != 0) {
				static std::map<std::uint32_t, RE::FormID> s_mirrored;  // subject -> the stand-in our copy was put in combat with
				static std::map<std::uint32_t, double>     s_tried;
				// (r911, docs/re/AI.md 27) subject -> the one our copy's StartCombat was last given (or was found fighting): what the engine's
				// guards hold its controller to (npcs::SetServerFights). A new target is listed only once its StartCombat has run here: that
				// call is what puts it in the copy's combat group.
				static std::map<std::uint32_t, RE::ActorHandle>     s_fixed;
				std::vector<std::pair<RE::FormID, RE::ActorHandle>> held;
				auto* me = RE::PlayerCharacter::GetSingleton();
				const auto actorOf = [](std::uint32_t a_subject) -> RE::Actor* {
					return servermade::Made(a_subject) ? spawns::Lookup(a_subject) : spawns::Body(quests::ToLocal(a_subject));
				};
				std::map<std::uint32_t, RE::Actor*> want;
				for (const auto& [npc, tv] : g_targets) {
					if (tv == 0) {
						continue;
					}
					if (tv == (sp::kPlayerTarget | id)) {
						want[npc] = me;
						continue;
					}
					if (!npcs::IsServerDriven(npc)) {
						continue;  // (an owner's NPC fighting someone else: as before, its stream shows it)
					}
					if (auto g = groups.find(npc); g != groups.end() && g->second.contains(id)) {
						want[npc] = me;
						continue;
					}
					auto* t = TargetRef(tv);
					if (auto* ta = t ? t->As<RE::Actor>() : nullptr) {
						want[npc] = ta;
					}
				}
				for (const auto& [npc, t] : want) {
					auto* a = actorOf(npc);
					if (!a || !me || !t || !npcs::IsReplica(npc) || !a->Is3DLoaded() || a->IsDead() || leveledpick::OursDown(a->GetFormID()) || replica::SpaceOf(a) != replica::SpaceOf(me) ||
						a->GetPosition().GetDistance(me->GetPosition()) > 8192.0f) {
						continue;
					}
					// (a StartCombat only while it is not fighting the wanted one, at most once a second. 11-09: leaving a puppet alone once it had
					// been put on its target, while its engine still said "in combat", kept every player out of the fight: the puppet's engine
					// drops or swaps its target on its own, and only its current target counts as in combat (the gym's second server-combat round))
					npcs::HoldInCombat(npc);  // (its combat package kept: Npcs.cpp Parked would end the fight again)
					auto cur = a->GetActorRuntimeData().currentCombatTarget.get();
					if (a->IsInCombat() && cur.get() == t) {
						s_mirrored[npc] = t->GetFormID();
						s_fixed[npc] = t->GetHandle();
						held.emplace_back(a->GetFormID(), s_fixed[npc]);
						continue;
					}
					// (r911) its StartCombat for this one ran here a second or more ago and it is not fighting it: this game's engine decided
					// (the guards off, on flat, or a path they do not cover). Evidence for the probes; the StartCombat below is the old correction.
					if (const auto f = s_fixed.find(npc); f != s_fixed.end() && f->second == t->GetHandle() && now >= s_tried[npc]) {
						npcs::NoteEngineChose(a, t, a->IsInCombat() ? cur.get() : nullptr);
					}
					if (now < s_tried[npc]) {
						if (const auto f = s_fixed.find(npc); f != s_fixed.end()) {
							held.emplace_back(a->GetFormID(), f->second);  // (held to the one its last StartCombat named until the next may run)
						}
						continue;  // (once a second: the engine takes a moment to show the new target)
					}
					s_tried[npc] = now + 1.0;
					const auto it0 = s_mirrored.find(npc);
					const bool same = it0 != s_mirrored.end() && it0->second == t->GetFormID();
					// (restrained, it takes no new fight: r907, the restraint is off inside the engine's call only, Npcs.cpp StartFight)
					npcs::StartFight(npc, a, t);
					s_mirrored[npc] = t->GetFormID();
					s_fixed[npc] = t->GetHandle();
					held.emplace_back(a->GetFormID(), s_fixed[npc]);
					++g_combatApplied;
					if (!same) {
						logger::info("statepipe: {:08X} fights {:08X} here ({})", npc, t->GetFormID(), t == me ? "our player" : "the stand-in of its target");
					}
				}
				// (r911) the list the engine's guards read, before the stops below: a puppet no longer in it is the server's to end
				npcs::SetServerFights(std::move(held));
				for (auto it = s_mirrored.begin(); it != s_mirrored.end();) {
					if (want.contains(it->first)) {
						++it;
						continue;
					}
					if (auto* a = actorOf(it->first)) {
						a->StopCombat();  // (the fact cleared: our puppet stops too)
					}
					s_tried.erase(it->first);
					s_fixed.erase(it->first);
					it = s_mirrored.erase(it);
				}
			} else {
				npcs::SetServerFights({});  // (no server fights here: nothing is held)
			}
			// Combat with our player kept by an actor that is unloaded, in another space or out of range is dropped, as the engine does for a
			// lone player once its foes are gone (the 2026-11-01 checkpoint: the cave's wolves unloaded and kept the host in combat, so only the
			// host could not rest, wait, travel or save). Each game drops it for its own player: the same rule everywhere.
			static double s_nextDrop = 0.0;
			auto*         pl = RE::PlayerCharacter::GetSingleton();
			if (now >= s_nextDrop && pl && pl->IsInCombat()) {
				s_nextDrop = now + 1.0;
				auto* lists = RE::ProcessLists::GetSingleton();
				const auto mySpace = replica::SpaceOf(pl);
				const auto at = pl->GetPosition();
				int dropped = 0;
				for (auto* arr : { &lists->highActorHandles, &lists->middleHighActorHandles, &lists->middleLowActorHandles, &lists->lowActorHandles }) {
					for (auto& h : *arr) {
						auto ap = h.get();
						auto* a = ap.get();
						if (!a || a == pl || !a->IsInCombat()) {
							continue;
						}
						auto t = a->GetActorRuntimeData().currentCombatTarget.get();
						if (t.get() != pl) {
							continue;
						}
						const bool gone = !a->Is3DLoaded() || replica::SpaceOf(a) != mySpace || a->GetPosition().GetDistance(at) > 8192.0f;
						if (gone) {
							a->StopCombat();
							++dropped;
						}
					}
				}
				if (dropped) {
					logger::info("statepipe: {} foes keeping us in combat from unloaded, another space or out of range: their combat dropped", dropped);
				}
			}
		}
		// (TownCalm) a crime-faction NPC (a townsperson, a guard, an inn patron) hostile to a player, or fighting one, in this game with no party
		// fact for it is calmed here, in every game's copy: its hostility exists only where the party has it (a crime's `hostile` fact, the
		// owner's `target` fact on a player, our own bounty for a guard, the server's fight). batch-1120-0542 and -0655, leg 1: Alvor, Hod,
		// Faendal, Gerdur and Frodnar were hostile to the host's player in the host's game (their owner's) from the moment it loaded them,
		// in no other game; no event told it (a save's state raises none), the host's bot fought them and Hod and Gerdur died.
		if (gates::Get().townCalm && id != 0 && g_mirror.Live()) {
			static double s_next = 0.0;
			if (now >= s_next) {
				s_next = now + 1.0;
				CalmUnfacted();
				StopOwnFights(now);  // (round 87, OwnFightStop: after CalmUnfacted, which refreshes the party's fact foes)
				StopUnwordedFights(now);  // (round 424, ServerFightWord: every other NPC whose AI runs here)
			}
		}
		if (id != 0) {
			static double s_nextShow = 0.0;
			if (now >= s_nextShow) {
				s_nextShow = now + 1.0;
				ShowTick(now);  // (round 87, UnshownReport)
			}
		}
		ScanDoorsMoving(now);
		ApplyWants(now);
	}

	std::string TrapsJson()
	{
		const double now = Now();
		std::string  s = "{";
		for (auto it = traps::g_lastFire.begin(); it != traps::g_lastFire.end();) {
			if (now - it->second > 30.0) {
				it = traps::g_lastFire.erase(it);
				continue;
			}
			s += std::format("{}\"{:08X}\":{:.2f}", s.size() > 1 ? "," : "", it->first, now - it->second);
			++it;
		}
		return s + "}";
	}

	std::string Summary()
	{
		const auto& s = g_mirror.Stats();
		return std::format("statepipe: {} (server {}); told {}, not the reporter {}, not news {}, settling {}, before ready {}, at load {}; applied {} (door {}, lock {}, death {}, enable {}, act2/puzzles {}, items {}, furniture {}, equip {}, combat {}; npc blows told {}, taken {}, seen {}), acked {}, digests {} (answers {}), "
						   "deferred {}, kept {}, denied {}, timed out {}, unset {}; {} waiting to show, {} waiting for a connection, {} dropped; traps: blocked {}, fired {}, sprang {}, kept blocked {}",
			Gate() ? "on" : "off", g_serverReady ? "ready" : "not running it", g_sent, s.notReporter, s.notNews, s.settling, s.notReady, s.atLoad, s.applied, g_appliedDoor,
			g_appliedLock, g_appliedDeath, g_appliedEnable, g_appliedAct2, g_appliedItems, g_appliedFurn, g_appliedEquip, g_combatApplied, g_npcHitsTold, g_npcHitsTaken, g_npcHitsPlayed, g_mirror.Acked(), g_digSent, g_dvSent, s.deferred, s.kept, s.denied, s.timedOut, s.unset, g_want.size(), g_out.size(), g_dropped, traps::g_blockedN, traps::g_firedN, traps::g_sprungN, traps::g_keptN.load());
	}
}
