#include "Story.h"

#include <optional>

#include "Avatars.h"
#include "BrawlBodies.h"
#include "ControlsRules.h"
#include "Coop.h"
#include "EncounterRules.h"
#include "OwnMadeRules.h"
#include "OpenOnAttachRules.h"
#include "PuppetRules.h"
#include "LeveledPick.h"
#include "MainThread.h"
#include "Net.h"
#include "StatePipe.h"
#include "Quests.h"
#include "Gates.h"
#include "NewRun.h"
#include "Npcs.h"
#include "Replica.h"
#include "Tune.h"
#include "Unresolved.h"

#include "sk/net/Coop.h"
#include "sk/net/StageRule.h"

#include <algorithm>
#include <atomic>
#include <ctime>
#include <map>
#include <mutex>
#include <set>
#include <unordered_map>
#include <vector>

namespace shieldkin::story
{
	namespace
	{
		std::mutex                                g_lock;
		ownmade::ServerWords                      g_words;         // the authority's stages, and (r1030) the quests the server has over; whose they are: r1060
		std::vector<sk::net::QuestStage>          g_inbox;         // from the net thread
		std::set<RE::FormID>                      g_critical;      // story-critical actors (Guardian)
		std::map<RE::FormID, std::string>         g_criticalWhy;   // actor -> quest editor/name that needs them
		std::set<RE::FormID>                      g_aliasProtects; // of those, the ones an alias marks essential or protected (the engine's rule)
		std::vector<RE::FormID>                   g_resurrect;     // queued by the death watch
		std::uint32_t                             g_seq = 0;
		std::uint32_t                             g_deathsCaught = 0, g_divergences = 0;
		std::chrono::steady_clock::time_point     g_nextScan, g_nextKeep;
		std::set<RE::FormID>                      g_keptDown;      // story NPCs this game made essential (KeepDownTick)
		std::set<std::uint32_t>                   g_watch;         // references the story touched (server numbering)
		std::map<RE::FormID, std::uint32_t>       g_poseLast;      // each reference's pose at the report before (game thread)
		std::chrono::steady_clock::time_point     g_nextReport;
		std::uint32_t                             g_reportSeq = 0;

		bool InSession() { return net::MyId() != 0; }
		double SteadySeconds() { return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count(); }

		std::string QuestName(RE::TESQuest* a_q)
		{
			const char* n = a_q->GetName();
			return n && *n ? n : std::format("{:08X}", a_q->GetFormID());
		}

		// Everyone filled into an alias of a running quest, plus essential/protected actors around us.
		void Scan()
		{
			auto* dh = RE::TESDataHandler::GetSingleton();
			if (!dh) {
				return;
			}
			std::set<RE::FormID>              crit, protects;
			std::map<RE::FormID, std::string> why;
			using F = RE::BGSBaseAlias::FLAGS;
			for (auto* q : dh->GetFormArray<RE::TESQuest>()) {
				if (!q || !q->IsRunning()) {
					continue;
				}
				for (auto* alias : q->aliases) {
					if (!alias || alias->GetTypeString() != "Ref") {
						continue;
					}
					if (auto* a = static_cast<RE::BGSRefAlias*>(alias)->GetActorReference(); a && a != RE::PlayerCharacter::GetSingleton()) {
						crit.insert(a->GetFormID());
						why.try_emplace(a->GetFormID(), QuestName(q));
						if (alias->flags.any(F::kEssential, F::kProtected)) {
							protects.insert(a->GetFormID());
						}
					}
				}
			}
			std::scoped_lock l(g_lock);
			g_critical = std::move(crit);
			g_criticalWhy = std::move(why);
			g_aliasProtects = std::move(protects);
		}

		// (game thread, 1 Hz) a story NPC in a crime's fight with the party goes down instead of dying, in every game's copy
		// (sk::net::coop::KeepDown): the actor's essential bit, as an essential alias sets it, so the engine's bleedout and recovery run
		// and no death happens on any screen. Kept until no running quest holds it; an essential bit it had already is never ours to clear.
		void KeepDownTick()
		{
			std::vector<RE::FormID> crit, gone;
			{
				std::scoped_lock l(g_lock);
				crit.assign(g_critical.begin(), g_critical.end());
				for (auto id : g_keptDown) {
					if (!g_critical.contains(id)) {
						gone.push_back(id);
					}
				}
			}
			using B = RE::Actor::BOOL_FLAGS;
			for (auto id : gone) {
				if (auto* a = RE::TESForm::LookupByID<RE::Actor>(id)) {
					a->GetActorRuntimeData().boolFlags.reset(B::kEssential);
					logger::info("story: GUARDIAN {} ({:08X}) no longer kept down: no running quest holds it", a->GetName(), id);
				}
				std::scoped_lock l(g_lock);
				g_keptDown.erase(id);
			}
			for (auto id : crit) {
				auto* a = RE::TESForm::LookupByID<RE::Actor>(id);
				if (!a || a->IsDead() || !a->Is3DLoaded() || a->GetActorRuntimeData().boolFlags.all(B::kEssential)) {
					continue;
				}
				const bool crime = a->GetCrimeFaction() != nullptr;
				const auto why = crime ? statepipe::HostileWhyOf(a) : 0u;
				if (sk::net::coop::KeepDown(true, crime, why)) {
					a->GetActorRuntimeData().boolFlags.set(B::kEssential);
					std::scoped_lock l(g_lock);
					g_keptDown.insert(id);
					// (round 14: the engine clears the runtime essential flag again and again (batch-1123-1400 host: 329 of these lines for
					// Orgnar and Alvor in one run, no death or revive among them): set again each time, said once per actor a minute
					// with the count, so the line no longer floods the log)
					static std::map<RE::FormID, std::pair<std::chrono::steady_clock::time_point, int>> s_said;
					auto&      said = s_said[id];
					const auto t = std::chrono::steady_clock::now();
					++said.second;
					if (said.second == 1 || t - said.first > std::chrono::seconds(60)) {
						logger::info("story: GUARDIAN keeps {} ({:08X}) down, not dead, while a crime's fight lasts (why {:03X}; needed by '{}'; set {} time(s) since the last line: the engine clears it)",
							a->GetName(), id, why, g_criticalWhy.contains(id) ? g_criticalWhy[id] : "?", said.second);
						said = { t, 0 };
					}
				}
			}
		}

		// A reference's pose: its 3D's node transforms below the root (local, so where it stands doesn't count),
		// coarsely quantised, and which nodes are hidden. A door open or shut, a wall bitten in or whole, read from
		// the scene graph itself, as it is, rather than from what was asked of it (the tower wall's graph took
		// "Open" only where Alduin really perched). Up to 256 nodes.
		std::uint32_t PoseHash(RE::NiAVObject* a_root)
		{
			std::uint32_t h = 2166136261u;  // FNV-1a
			const auto    mix = [&h](float a_v) {
				const auto v = static_cast<std::int32_t>(std::lround(a_v));
				for (int k = 0; k < 4; ++k) {
					h = (h ^ ((v >> (8 * k)) & 0xFF)) * 16777619u;
				}
			};
			std::vector<RE::NiAVObject*> todo;
			const auto                   children = [&todo](RE::NiAVObject* a_o) {
				if (auto* node = a_o->AsNode()) {
					for (auto& c : node->GetChildren()) {
						if (c) {
							todo.push_back(c.get());
						}
					}
				}
			};
			children(a_root);
			for (int budget = 256; !todo.empty() && budget > 0; --budget) {
				auto* o = todo.back();
				todo.pop_back();
				const auto& t = o->local;
				mix(t.translate.x / 4.0f), mix(t.translate.y / 4.0f), mix(t.translate.z / 4.0f);  // (4 units, 1/16 of a rotation entry)
				for (const auto& row : t.rotate.entry) {
					for (const float v : row) {
						mix(v * 16.0f);
					}
				}
				mix(o->GetAppCulled() ? 1.0f : 0.0f);
				children(o);
			}
			return h ? h : 1;
		}

		std::uint8_t ControlsBits()
		{
			using C = sk::net::WorldState;
			auto* map = RE::ControlMap::GetSingleton();
			if (!map) {
				return 0;
			}
			static_assert(controls::kReportMove == C::kMove && controls::kReportLook == C::kLook && controls::kReportFight == C::kFight &&
						  controls::kReportActivate == C::kActivate && controls::kReportJump == C::kJump && controls::kReportSneak == C::kSneak &&
						  controls::kReportMenu == C::kMenu && controls::kReportPov == C::kPov);
			static std::uint8_t s_logged = 0xFF;
			if (gates::Get().controlsReportStored) {
				// (r750) the engine's stored copy while one is held (the Dialogue Menu's, a crafting menu's, a chair's, a horse's, bleedout's: what
				// this game goes back to; a story call under the menu is in it, the natives toggling with storeState on), else the live word. It
				// replaces the mask below, whose "unset" mark 0xFF was also all on: Bjorn's talk began all on, so the vote's F3 read under the
				// menu was kept to its close (leg 06, batch-1214-0627: six `player controls` divergences, 1133-1272)
				const auto& rd = map->GetRuntimeData();
				const auto  bits = controls::ReportOf(rd, true);
				if (bits != s_logged) {
					const bool held = rd.storedControls.underlying() != controls::kNothingStored;
					logger::info("story: this player's controls {:02X} -> {:02X} (fight {}){}", s_logged, bits, (bits & C::kFight) != 0,
						held ? std::format(" (the stored copy {:08X}; live {:08X})", rd.storedControls.underlying(), rd.enabledControls.underlying()) : std::string{});
					s_logged = bits;
				}
				return bits;
			}
			// A conversation turns this player's fighting off for as long as it lasts (the engine's own, per player):
			// that isn't the story's DisablePlayerControls, which is what the divergence detector compares with the host's.
			// While the Dialogue Menu is up the controls from before it are reported (2026-11-03 gym: the dialogue scenes
			// logged a 'player controls' divergence, host without fight, for every conversation).
			static std::uint8_t beforeMenu = 0xFF;
			auto* ui = RE::UI::GetSingleton();
			if (ui && ui->IsMenuOpen(RE::DialogueMenu::MENU_NAME) && beforeMenu != 0xFF) {
				return beforeMenu;
			}
			beforeMenu = static_cast<std::uint8_t>((map->IsMovementControlsEnabled() ? C::kMove : 0) | (map->IsLookingControlsEnabled() ? C::kLook : 0) |
											 (map->IsFightingControlsEnabled() ? C::kFight : 0) | (map->IsActivateControlsEnabled() ? C::kActivate : 0) |
											 (map->IsJumpingControlsEnabled() ? C::kJump : 0) | (map->IsSneakingControlsEnabled() ? C::kSneak : 0) |
											 (map->IsMenuControlsEnabled() ? C::kMenu : 0) | (map->IsPOVSwitchControlsEnabled() ? C::kPov : 0));
			// (what changed and what was up then: the host's list lost `fight` for 9 s in door scenes on b129dda4 with nothing on record to say why)
			if (beforeMenu != s_logged) {
				logger::info("story: this player's controls {:02X} -> {:02X} (fight {})", s_logged, beforeMenu, (beforeMenu & C::kFight) != 0);
				s_logged = beforeMenu;
			}
			return beforeMenu;
		}

		bool Animated(RE::TESObjectREFR* a_ref)
		{
			RE::BSTSmartPointer<RE::BSAnimationGraphManager> graph;
			return a_ref->GetAnimationGraphManager(graph) && graph;
		}

		// Doors, activators and furniture with an animation graph (the tower wall is one): what a party walks
		// through and climbs over, near this player.
		bool Nearby(RE::TESObjectREFR* a_ref)
		{
			auto* base = a_ref->GetBaseObject();
			if (!base || a_ref->As<RE::Actor>() || a_ref->GetFormID() >= 0xFF000000) {  // (runtime forms: each game its own)
				return false;
			}
			switch (base->GetFormType()) {
			case RE::FormType::Door:
			case RE::FormType::Activator:
			case RE::FormType::TalkingActivator:
				return true;
			case RE::FormType::Furniture:
				return Animated(a_ref);
			default:
				return false;
			}
		}

		sk::net::WorldRef Describe(RE::TESObjectREFR* a_ref, std::uint32_t a_serverId, bool a_named, std::map<RE::FormID, std::uint32_t>& a_poses)
		{
			using W = sk::net::WorldRef;
			sk::net::WorldRef w;
			w.form = a_serverId;
			auto* actor = a_ref->As<RE::Actor>();
			// (A trigger volume: an activator with a primitive; m6d's set-stage triggers and fire boxes.)
			auto*      base = a_ref->GetBaseObject();
			const bool trigger = base && base->GetFormType() == RE::FormType::Activator && a_ref->extraList.HasType<RE::ExtraPrimitive>();
			// (mq-run round 372, [Experimental] OpenOnAttach) loaded = its 3D and, for anything but an actor, its parent cell attached: a
			// buffered interior keeps the 3D of a detached cell (gate 000F823B reported loaded with a stale pose from another interior)
			auto*      cell = a_ref->GetParentCell();
			const bool loaded = actor ? a_ref->Is3DLoaded() : shieldkin::openattach::Here(a_ref->Is3DLoaded(), cell && cell->IsAttached(), gates::Get().openOnAttach);
			w.flags = static_cast<std::uint8_t>((a_ref->IsDisabled() && !leveledpick::OursDown(a_ref->GetFormID()) ? W::kDisabled : 0) | (a_ref->IsDestroyed() ? W::kDestroyed : 0) |
												(actor && actor->IsDead() ? W::kDead : 0) | (loaded ? W::kLoaded : 0) | (actor ? W::kActor : 0) |
												(a_ref->IsLocked() ? W::kLocked : 0) | (trigger ? W::kTrigger : 0));
			w.open = static_cast<std::uint8_t>(RE::BGSOpenCloseForm::GetOpenState(a_ref));
			// A two-state activator (a gate, a portcullis, a bridge: the state pipeline's act2) has no open state of the engine's own: its
			// script's isOpen is reported as one (1 open, 3 shut), so the detector compares it with the ledger's act2 fact like a door's. It
			// replaces the engine's open state, which an animated activator may have and which does not follow the script (batch-1110-0446:
			// Helgen Keep's portcullis 000F823B engine-"closed" in two games whose isOpen was true: false DIVERGED lines).
			if (!actor && base && base->GetFormType() == RE::FormType::Activator) {
				if (const auto two = quests::TwoStateOpenOf(a_ref)) {
					w.open = *two ? 1 : 3;
				}
			}
			// The pose of what an animation graph drives (doors, the tower wall), not of what physics moves (a cart's
			// wheels come to rest at another angle in every game). Only once it has stopped changing (the same two
			// reports running): mid-animation, two games are rarely at the same frame; a loop is never compared.
			if (auto* root = actor ? nullptr : a_ref->Get3D(); root && loaded && Animated(a_ref)) {
				const auto pose = PoseHash(root);
				const auto it = g_poseLast.find(a_ref->GetFormID());
				w.pose = it != g_poseLast.end() && it->second == pose ? pose : 0;
				a_poses[a_ref->GetFormID()] = pose;
			}
			if (actor) {
				if (auto f = actor->GetOccupiedFurniture().get()) {
					w.furniture = quests::ToServer(f->GetFormID());
				}
			}
			const auto p = a_ref->GetPosition();
			w.pos[0] = sk::net::PackWorld(p.x), w.pos[1] = sk::net::PackWorld(p.y), w.pos[2] = sk::net::PackWorld(p.z);
			if (a_named) {
				w.name = a_ref->GetName() ? a_ref->GetName() : "";
			}
			return w;
		}

		// The story's state in this game's world, for the server to compare with the world host's.
		void Report()
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* dh = RE::TESDataHandler::GetSingleton();
			if (!player || !dh || !player->Is3DLoaded()) {
				return;
			}
			sk::net::WorldState ws;
			ws.seq = ++g_reportSeq;
			ws.space = replica::SpaceOf(player);
			const bool named = ws.seq % 20 == 1;  // names now and then (a restarted server has none)
			std::map<RE::FormID, std::uint32_t> poses;
			std::set<std::uint32_t>             done;
			std::set<std::uint32_t>             watch;
			{
				std::scoped_lock l(g_lock);
				watch = g_watch;
			}
			for (const auto id : watch) {
				auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(id));
				if (r && r != player && ws.refs.size() < 896 && done.insert(id).second) {
					ws.refs.push_back(Describe(r, id, named, poses));
					statepipe::OnWorldRef(id, r, ws.refs.back().flags);
				}
			}
			std::vector<std::pair<float, RE::TESObjectREFR*>> around;  // (not "near": a windows.h macro)
			const auto                                         at = player->GetPosition();
			RE::TES::GetSingleton()->ForEachReferenceInRange(player, 3000.0f, [&](RE::TESObjectREFR* r) {
				if (r && !r->IsDeleted() && Nearby(r)) {
					around.emplace_back(r->GetPosition().GetDistance(at), r);
				}
				return RE::BSContainer::ForEachResult::kContinue;
			});
			std::sort(around.begin(), around.end(), [](auto& a, auto& b) { return a.first < b.first; });
			for (std::size_t k = 0; k < around.size() && k < 128; ++k) {
				const auto id = quests::ToServer(around[k].second->GetFormID());
				if (id && done.insert(id).second) {
					ws.refs.push_back(Describe(around[k].second, id, named, poses));
					statepipe::OnWorldRef(id, around[k].second, ws.refs.back().flags);
				}
			}
			g_poseLast = std::move(poses);
			for (auto* q : dh->GetFormArray<RE::TESQuest>()) {
				// (r960, QuestReportRuns) the quests that run, at stage 0 too (StageRule.h Running); 0: as before, the stopped ones among them
				const bool runs = q && (gates::Get().questReportRuns ? sk::net::stage::Running(q->IsEnabled(), q->IsStarting(), q->IsStopping()) :
				                                                       q->IsRunning() && q->GetCurrentStageID() != 0);
				if (runs && ws.quests.size() < 1024) {
					if (const auto id = quests::ToServer(q->GetFormID())) {
						ws.quests.emplace_back(id, q->GetCurrentStageID());
					}
				}
			}
			ws.controls = ControlsBits();
			ws.essential = player->GetActorBase() && player->GetActorBase()->IsEssential();
			const float hmax = player->GetActorValueMax(RE::ActorValue::kHealth);
			ws.health = hmax > 0 ? player->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth) / hmax : 0.0f;
			net::SendReliable(sk::net::Encode(ws));
		}

		// Is a WEScript (or a script that extends it) attached to this quest? (the server's rule, story.rs `encounter_script`)
		bool HasEncounterScript(RE::TESQuest* a_quest)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			auto* policy = vm ? vm->GetObjectHandlePolicy() : nullptr;
			if (!a_quest || !policy) {
				return false;
			}
			const auto handle = policy->GetHandleForObject(static_cast<RE::VMTypeID>(a_quest->GetFormType()), a_quest);
			RE::BSTSmartPointer<RE::BSScript::Object> obj;
			return handle && vm->FindBoundObject(handle, "WEScript", obj) && obj;
		}

		// Does a Ref alias of this quest create its reference from an actor base (an NPC or a leveled one)? (round 81: Dragonborn's
		// DLC2CultistAmbush makes its Cultists so)
		bool CreatesActors(RE::TESQuest* a_quest)
		{
			for (auto* base : a_quest->aliases) {
				if (!base || base->GetTypeString() != "Ref") {
					continue;
				}
				auto* alias = static_cast<RE::BGSRefAlias*>(base);
				if (!(alias->fillType == RE::BGSBaseAlias::FILL_TYPE::kCreated)) {
					continue;
				}
				const auto* obj = alias->fillData.created.object;
				if (obj && (obj->Is(RE::FormType::NPC) || obj->Is(RE::FormType::LeveledNPC))) {
					return true;
				}
			}
			return false;
		}

		// (r886, [Experimental] OwnQuestStartsStop) quests this game's own engine started in the session, not yet decided (local form id)
		struct OwnStartSeen
		{
			double      since{};
			std::string edid;
			bool        spawns{ false };  // (r1088) an encounter or a quest that makes actors: the short grace, its own gate
		};
		std::mutex                                 g_ownStartsLock;
		std::unordered_map<RE::FormID, OwnStartSeen> g_ownStarts;
		double NowS() { return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count(); }

		// [Experimental] OwnEncountersStop: a world encounter this game's own Story Manager started while the server runs the story is
		// stopped on the next frame (EncounterRules.h): the other games have none (mq-run round 46, leg 1's WE01 / WEJS24 starts).
		void OnQuestStarted(RE::FormID a_quest)
		{
			auto* q = RE::TESForm::LookupByID<RE::TESQuest>(a_quest);
			if (!q || !InSession()) {
				return;
			}
			const char* e = q->GetFormEditorID();
			const std::string edid = e ? e : "";
			const auto        serverQuest = quests::ToServer(a_quest);
			const bool        serverSet = serverQuest && quests::ServerSetStageOf(serverQuest);
			const bool        script = HasEncounterScript(q);
			// (r1088, ServerStartKept) either kind below: decided in OwnQuestStarts, by whether the server started it (a stage is not the only word)
			if (gates::Get().serverStartKept &&
				(encounters::StopsOwnSpawnStart(gates::Get().ownSpawnQuestsStop, quests::ServerRuns(), CreatesActors(q),
					 q->GetType() == RE::QUEST_DATA::Type::kMainQuest, serverSet) ||
					encounters::StopsOwnStart(gates::Get().ownEncountersStop, quests::ServerRuns(), script, edid, serverSet))) {
				std::scoped_lock l(g_ownStartsLock);
				g_ownStarts.insert_or_assign(a_quest, OwnStartSeen{ NowS(), edid, true });
				return;
			}
			// (round 81) a quest of this game's own that creates actors: stopped as an encounter is (EncounterRules.h StopsOwnSpawnStart)
			if (encounters::StopsOwnSpawnStart(gates::Get().ownSpawnQuestsStop, quests::ServerRuns(), CreatesActors(q),
					q->GetType() == RE::QUEST_DATA::Type::kMainQuest, serverSet)) {
				static std::atomic<int> s_spawnStopped{ 0 };
				if (s_spawnStopped++ < 40) {
					logger::info("story: quest {} ({:08X}) started by this game's own engine creates actors of its own: stopped, the server runs the story "
					             "and no other game has them (OwnSpawnQuestsStop)",
						edid, a_quest);
				}
				mainthread::Post("story.ownSpawnStop", mainthread::Kind::kWorld, [a_quest] {
					if (auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(a_quest); quest && (quest->IsRunning() || quest->IsStarting())) {
						quest->Stop();
					}
				});
				return;
			}
			if (!encounters::StopsOwnStart(gates::Get().ownEncountersStop, quests::ServerRuns(), script, edid, serverSet)) {
				if ((script || encounters::IsEncounterId(edid)) && quests::ServerRuns()) {
					logger::info("story: world encounter {} ({:08X}) started here: kept ({})", edid, a_quest,
						serverSet ? "the server started it" : "[Experimental] OwnEncountersStop=0");
				}
				// (r886, OwnQuestStartsStop: default-deny) any other start of this game's own: decided after the grace (Update, OwnQuestStarts)
				if (gates::Get().ownQuestStartsStop && quests::ServerRuns()) {
					std::scoped_lock l(g_ownStartsLock);
					g_ownStarts.try_emplace(a_quest, OwnStartSeen{ NowS(), edid });
				}
				return;
			}
			static std::atomic<int> s_stopped{ 0 };
			if (s_stopped++ < 40) {
				logger::info("story: world encounter {} ({:08X}) started by this game's own Story Manager (script WEScript: {}): stopped, the server runs the story "
				             "and no other game has it (OwnEncountersStop)",
					edid, a_quest, script);
			}
			mainthread::Post("story.ownEncounterStop", mainthread::Kind::kWorld, [a_quest] {
				if (auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(a_quest); quest && (quest->IsRunning() || quest->IsStarting())) {
					quest->Stop();
				}
			});
		}

		// (r886, OwnQuestStartsStop) each frame: a quest this game's engine started is kept if the server started it meanwhile, stopped
		// once the grace is over (EncounterRules.h OwnQuestStart). Game thread. Logged: "story: own start <edid> ...", the census line the
		// probe scene (own-quest-start-stopped) and the hostless twin count.
		void OwnQuestStarts()
		{
			std::vector<std::pair<RE::FormID, OwnStartSeen>> due;
			{
				std::scoped_lock l(g_ownStartsLock);
				if (g_ownStarts.empty()) {
					return;
				}
				due.assign(g_ownStarts.begin(), g_ownStarts.end());
			}
			const double now = NowS();
			for (const auto& [id, seen] : due) {
				auto*      q = RE::TESForm::LookupByID<RE::TESQuest>(id);
				const auto server = quests::ToServer(id);
				const bool running = q && (q->IsRunning() || q->IsStarting());
				const auto verdict = encounters::OwnQuestStart((seen.spawns || gates::Get().ownQuestStartsStop) && InSession(), quests::ServerRuns(),
					q && q->GetType() == RE::QUEST_DATA::Type::kMainQuest, server && quests::ServerStarted(server), running, now - seen.since,
					seen.spawns ? encounters::kOwnSpawnGrace : encounters::kOwnStartGrace);
				if (verdict == encounters::OwnStart::kWait) {
					continue;
				}
				if (verdict == encounters::OwnStart::kStop) {
					static std::atomic<int> s_said{ 0 };
					if (s_said++ < 60) {
						logger::info("story: own start {} ({:08X}) stopped: this game's engine started it and the server did not in {:.1f} s ({})",
							seen.edid, id, seen.spawns ? encounters::kOwnSpawnGrace : encounters::kOwnStartGrace, seen.spawns ? "it makes actors: ServerStartKept" : "OwnQuestStartsStop");
					}
					q->Stop();
				} else if (running && server && quests::ServerStarted(server)) {
					logger::info("story: own start {} ({:08X}) kept: the server started it", seen.edid, id);
				}
				std::scoped_lock l(g_ownStartsLock);
				g_ownStarts.erase(id);
			}
		}

		struct Sinks final : RE::BSTEventSink<RE::TESQuestStageEvent>, RE::BSTEventSink<RE::TESDeathEvent>, RE::BSTEventSink<RE::TESQuestStartStopEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESQuestStartStopEvent* a_e, RE::BSTEventSource<RE::TESQuestStartStopEvent>*) override
			{
				if (a_e && a_e->started) {
					OnQuestStarted(a_e->formID);
				}
				return RE::BSEventNotifyControl::kContinue;
			}

			RE::BSEventNotifyControl ProcessEvent(const RE::TESQuestStageEvent* a_e, RE::BSTEventSource<RE::TESQuestStageEvent>*) override
			{
				// The world host reports the story; when the server runs the quests, any game does (the trigger,
				// scene or conversation that set the stage ran there), except stages it's applying for the server.
				// (Nothing from the boot or the main menu: those quests are this game's own.)
				const auto serverQuest = quests::ToServer(a_e ? a_e->formID : 0);  // 0: a quest the server doesn't have
				const bool report = quests::ServerSaidSo() ? quests::ServerRuns() && serverQuest && !quests::Applying(serverQuest, a_e->stage) : net::IsWorldHost();
				if (a_e && InSession() && quests::ServerSaidSo() && !report) {
					logger::info("story: stage {:08X} -> {} here, not sent ({})", a_e->formID, a_e->stage, quests::ServerRuns() ? "applying the server's" : "no game in progress yet");
				}
				if (a_e && InSession() && report) {
					if (quests::ServerSaidSo() && quests::HostSaysRan(serverQuest)) {
						// (r497) the server takes this game's word that its engine ran the stage's fragment (server hostpuppet.rs `own_start`);
						// on the same reliable channel, right before the report
						net::SendReliable(sk::net::Encode(sk::net::ModEvent{ net::MyId(), sk::net::kBroadcast, std::string(shieldkin::puppet::kHostPuppetNs),
							std::string(shieldkin::puppet::kHostRanWord), std::format("{:08X} {}", serverQuest, a_e->stage) }));
						logger::info("quests: host puppet: {:08X} {} runs here (the engine's own): said `ran`", serverQuest, a_e->stage);
					}
					net::SendReliable(sk::net::Encode(sk::net::QuestStage{ quests::ServerSaidSo() ? serverQuest : a_e->formID, a_e->stage, ++g_seq }));
					if (quests::ServerSaidSo()) {
						quests::StageReported(serverQuest, a_e->stage);  // (r1063)
					}
					auto* q = RE::TESForm::LookupByID<RE::TESQuest>(a_e->formID);
					logger::info("story: authority stage {} '{}' -> {}", a_e->formID, q ? QuestName(q) : "?", a_e->stage);
				}
				return RE::BSEventNotifyControl::kContinue;
			}

			RE::BSEventNotifyControl ProcessEvent(const RE::TESDeathEvent* a_e, RE::BSTEventSource<RE::TESDeathEvent>*) override
			{
				if (!a_e || !a_e->dead || !a_e->actorDying || !InSession()) {
					return RE::BSEventNotifyControl::kContinue;
				}
				const auto id = a_e->actorDying->GetFormID();
				// (a foe of the party that no alias protects is the quest's to kill: MQ103's boss, MQ104's dragon; sk::net::coop::GuardianUndoes;
				// asked before our lock: fights::Fighting takes the state pipeline's)
				auto*      dying = a_e->actorDying->As<RE::Actor>();
				auto*      player = RE::PlayerCharacter::GetSingleton();
				// (the party's word: a townsperson only this game's engine called hostile is not a foe; batch-1120-0542, Hod. PartyFoe)
				const bool foe = dying && player && statepipe::PartyFoe(dying);
				// (a story NPC is never lost: sk::net::coop::StoryKeeps, the server's story_keeps. A townsperson the party fought for a crime is
				// put back up, foe or not; the world's kill (a killer with no crime faction: a dragon, a wolf) stays the story's)
				auto*         killerActor = a_e->actorKiller ? a_e->actorKiller->As<RE::Actor>() : nullptr;
				const bool    crimeFaction = dying && dying->GetCrimeFaction() != nullptr;
				const auto    why = crimeFaction ? statepipe::HostileWhyOf(dying) : 0u;
				const bool    worldKiller = killerActor && killerActor != player && !avatars::IsBody(killerActor) && !killerActor->GetCrimeFaction();
				const bool    keepOn = gates::Get().storyKeep;
				// (the server is the authority: an actor its NPC stream says is dead stays dead here; the body stream's hold is checked
				// again on the game thread before the restore. sk::net::coop::GuardianRestores)
				const bool    serverDead = npcs::ServerSaysDead(npcs::ListId(a_e->actorDying.get()));  // (r1011: a server-made one by its NetId)
				std::scoped_lock l(g_lock);
				{
					auto* by = a_e->actorKiller.get();
					logger::info("story: death of {} ({:08X}), story-critical: {}, killer {} ({:08X}), host here: {}", a_e->actorDying->GetName(), id, g_critical.contains(id),
						by ? by->GetName() : "none", by ? by->GetFormID() : 0, net::IsWorldHost());
				}
				// Only a player's kill is undone: the story kills its own (archers shoot Lokir, the dragon burns
				// Helgen), and those deaths are how its scenes move on. (So no "protected" flag either: that lets
				// only the player kill.)
				auto*      killer = a_e->actorKiller.get();
				const bool byPlayer = killer && (killer == RE::PlayerCharacter::GetSingleton() || avatars::IsBody(killer));
				const bool keeps = keepOn && sk::net::coop::StoryKeeps(g_critical.contains(id), crimeFaction, why, worldKiller);
				if (g_critical.contains(id) && byPlayer && !keeps && !sk::net::coop::GuardianUndoes(true, byPlayer, foe, g_aliasProtects.contains(id))) {
					logger::info("story: GUARDIAN lets {} ({:08X}) stay dead: a foe of the party ('{}' marks it neither essential nor protected; crime faction {}, why {:03X})",
						a_e->actorDying->GetName(), id, g_criticalWhy[id], crimeFaction, why);
				}
				if (keeps && !sk::net::coop::GuardianUndoes(g_critical.contains(id), byPlayer, foe, g_aliasProtects.contains(id))) {
					logger::info("story: GUARDIAN keeps {} ({:08X}): a story NPC is never lost (crime faction, why {:03X}, foe {}): put back up", a_e->actorDying->GetName(), id, why, foe);
				}
				const bool would = keeps || sk::net::coop::GuardianUndoes(g_critical.contains(id), byPlayer, foe, g_aliasProtects.contains(id));
				if (would && !sk::net::coop::GuardianRestores(would, serverDead, false)) {
					logger::info("story: GUARDIAN leaves {} ({:08X}) to the server: its NPC stream says dead", a_e->actorDying->GetName(), id);
				}
				if (sk::net::coop::GuardianRestores(would, serverDead, false)) {
					++g_deathsCaught;
					const auto& quest = g_criticalWhy[id];
					logger::warn("story: GUARDIAN - story-critical {} ({:08X}) died (needed by '{}', killer {:08X})", a_e->actorDying->GetName(), id,
						quest, a_e->actorKiller ? a_e->actorKiller->GetFormID() : 0);
					RE::SendHUDMessage::ShowHUDMessage(std::format("{} is needed by the story ({}) - restored", a_e->actorDying->GetName(), quest).c_str());
					if (tune::Get("story.autoResurrect", 1.0f) != 0.0f) {
						g_resurrect.push_back(id);
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
	}

	void Install()
	{
		// Sequence numbers only increase, even across host restarts (the ledger rejects stale ones).
		g_seq = static_cast<std::uint32_t>((std::time(nullptr) - 1'700'000'000) * 16);
		static Sinks sinks;
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESQuestStageEvent>(&sinks);
			src->AddEventSink<RE::TESDeathEvent>(&sinks);
			src->AddEventSink<RE::TESQuestStartStopEvent>(&sinks);
		}
		logger::info("story: sinks installed");
	}

	void Update()
	{
		OwnQuestStarts();
		// In a session a player is downed, not killed: death would load their last save and leave the party's story
		// (bleedout, then up again, as an essential NPC does).
		if (auto* player = RE::PlayerCharacter::GetSingleton(); player && InSession()) {
			if (auto* base = player->GetActorBase(); base && !base->IsEssential()) {
				base->actorData.actorBaseFlags.set(RE::ACTOR_BASE_DATA::Flag::kEssential);
				logger::info("story: in a session the player is downed, not killed (no save reload away from the party)");
			}
			// ... and gets up again, as an essential NPC does. The player's health doesn't come back from 0 by itself:
			// downed in the inn's fire, the test players stayed down for good (stick, jump, even a move did nothing).
			static std::optional<std::chrono::steady_clock::time_point> downedSince;
			if (coop::Rules()) {  // (the party's rules: a mate raises us, or we respawn; coop.rs decides)
				downedSince.reset();
			}
			const float hmax = player->GetActorValueMax(RE::ActorValue::kHealth);
			const float hp = player->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth);
			if (hmax > 0 && hp < 1.0f && !coop::Rules()) {
				const auto now = std::chrono::steady_clock::now();
				if (!downedSince) {
					downedSince = now;
					logger::info("story: the player is down");
				} else if (now - *downedSince > std::chrono::seconds(10)) {
					player->AsActorValueOwner()->RestoreActorValue(RE::ActorValue::kHealth, hmax * 0.4f);
					logger::info("story: the player gets up again (health to 40% after 10 s down)");
					downedSince.reset();
				}
			} else {
				downedSince.reset();
			}
		}
		const auto now = std::chrono::steady_clock::now();
		if (now >= g_nextScan) {
			g_nextScan = now + std::chrono::seconds(5);
			Scan();
		}
		if (now >= g_nextKeep && InSession() && gates::Get().storyKeep) {
			g_nextKeep = now + std::chrono::seconds(1);
			KeepDownTick();
		}
		// (Only while the server runs the quests: before that each game's story is its own; and joined, or the
		// reports would queue up unsent.)
		if (now >= g_nextReport && InSession() && quests::ServerRuns() && tune::Get("story.report", 1.0f) != 0.0f) {
			g_nextReport = now + std::chrono::milliseconds(1500);
			Report();
		}
		std::vector<sk::net::QuestStage> inbox;
		std::vector<RE::FormID>          revive;
		{
			std::scoped_lock l(g_lock);
			inbox.swap(g_inbox);
			revive.swap(g_resurrect);
		}
		for (auto id : revive) {
			if (auto* a = RE::TESForm::LookupByID<RE::Actor>(id); a && a->IsDead()) {
				// (game thread) the server's corpse or knock-down stream holds this body, or its NPC stream says dead: the server decides
				const bool saysDead = npcs::ServerSaysDead(npcs::ListId(a));
				if (!sk::net::coop::GuardianRestores(true, saysDead, brawl::bodies::Owns(id))) {
					logger::info("story: GUARDIAN leaves {} ({:08X}) to the server: dead {}, its body stream holds it {}", a->GetName(), id,
						saysDead, brawl::bodies::Owns(id));
					continue;
				}
				npcs::HoldAcrossSwap(a, "resurrected");  // (r1034: the Resurrect writes life state 0)
				replica::RunOn(a, "Resurrect");
				logger::info("story: GUARDIAN restored {} ({:08X})", a->GetName(), id);
			}
		}
		for (const auto& qs : inbox) {  // compare the authority's story with ours (mirroring is slice 3)
			auto* q = RE::TESForm::LookupByID<RE::TESQuest>(qs.quest);
			const auto mine = q ? q->GetCurrentStageID() : 0;
			if (mine != qs.stage) {
				++g_divergences;
			}
			logger::info("story: quest {:08X} '{}': authority stage {}, mine {} {}", qs.quest, q ? QuestName(q) : "?", qs.stage, mine,
				mine == qs.stage ? "(match)" : "(DIVERGES - slice 3 will mirror it)");
		}
	}

	void Keep(RE::FormID a_id)
	{
		std::scoped_lock l(g_lock);
		logger::info("story: GUARDIAN the server refused {:08X}'s death (a story NPC, never lost): putting it back up", a_id);
		++g_deathsCaught;
		g_resurrect.push_back(a_id);
	}

	Needs WhoNeeds(RE::Actor* a_actor)
	{
		Needs n;
		auto* dh = RE::TESDataHandler::GetSingleton();
		if (!a_actor || !dh) {
			n.quest = true;  // (nothing can be said of it: kept)
			return n;
		}
		const auto encounter = [](RE::TESQuest* q) {
			const char* e = q->GetFormEditorID();
			return HasEncounterScript(q) || encounters::IsEncounterId(e ? e : "");
		};
		const bool gate = gates::Get().ownMadeServerWord, byList = gates::Get().ownMadeByList;
		const bool every = gate && gates::Get().ownMadeExtra;  // (r1043) every maker is asked for, not the first one alone
		std::map<std::uint32_t, std::uint16_t> server;
		std::optional<std::set<std::uint32_t>> over;
		{
			std::scoped_lock l(g_lock);
			server = g_words.Stages();
			over = g_words.Over();
		}
		// (r1030) what the server says of a quest: its word decides, not this game's copy (OwnMadeRules.h MayMake)
		const auto says = [&](std::uint32_t a_quest) {
			return ownmade::ServerSays(gate, over.has_value(), over && over->contains(a_quest), server.contains(a_quest));
		};
		if (auto* arr = a_actor->extraList.GetByType<RE::ExtraAliasInstanceArray>()) {
			for (auto* info : arr->aliases) {
				if (!info || !info->quest || !info->alias || !(info->quest->IsRunning() || info->quest->IsStarting()) ||
					says(quests::ToServer(info->quest->GetFormID())) == ownmade::ServerHas::kOver) {
					continue;
				}
				const bool we = encounter(info->quest);
				// (r1124, OwnMadeFoundAlias; OwnMadeRules.h AliasKeeps) an alias that only found it is not the story needing it
				if (!we && !ownmade::AliasKeeps(gate && gates::Get().ownMadeFoundAlias, over.has_value(), info->alias->fillType == RE::BGSBaseAlias::FILL_TYPE::kCreated,
							   npcs::NamesAlias(quests::ToServer(info->quest->GetFormID()), static_cast<std::int32_t>(info->alias->aliasID)))) {
					n.found = std::format("; {:08X} '{}' alias {} only found it", info->quest->GetFormID(), QuestName(info->quest), info->alias->aliasID);
					continue;
				}
				(we ? n.encounter : n.quest) = true;
				if (n.who.empty()) {
					n.who = std::format("{:08X} '{}' alias {}", info->quest->GetFormID(), QuestName(info->quest), info->alias->aliasID);
				}
			}
		}
		if (n.quest || n.encounter) {
			return n;
		}
		const auto*     base = a_actor->GetActorBase();
		ownmade::Origin from;
		from.base = base ? base->GetFormID() : 0u;
		if (const auto* roll = a_actor->extraList.GetByType<RE::ExtraLeveledCreature>()) {
			from.original = roll->originalBase ? roll->originalBase->GetFormID() : 0u;
			from.rolled = roll->templateBase ? roll->templateBase->GetFormID() : 0u;
		}
		const auto entries = [](std::uint32_t a_list, const auto& a_visit) {
			if (const auto* list = RE::TESForm::LookupByID<RE::TESLevCharacter>(a_list)) {
				for (const auto& e : list->entries) {
					if (e.form && a_visit(e.form->GetFormID(), e.form->Is(RE::FormType::LeveledNPC))) {
						return;
					}
				}
			}
		};
		std::string overWho;
		for (auto* q : dh->GetFormArray<RE::TESQuest>()) {
			if (!q) {
				continue;
			}
			const auto                    id = quests::ToServer(q->GetFormID());
			const auto                    has = says(id);
			std::optional<ownmade::May>   may;  // (asked once a maker is found: most quests make nobody)
			for (auto* al : q->aliases) {
				if (!al || al->GetTypeString() != "Ref" || !(al->fillType == RE::BGSBaseAlias::FILL_TYPE::kCreated)) {
					continue;
				}
				const auto* obj = static_cast<RE::BGSRefAlias*>(al)->fillData.created.object;
				const bool  list = obj && obj->Is(RE::FormType::LeveledNPC);
				if (!obj || !(list || obj->Is(RE::FormType::NPC))) {
					continue;
				}
				std::set<std::uint32_t> seen;
				const auto made = byList ? ownmade::MadeBy(from, obj->GetFormID(), list, list && ownmade::InList(from, obj->GetFormID(), entries, seen)) :
				                           ownmade::MadeByBefore(from, obj->GetFormID(), list);
				if (made == ownmade::Made::kNo || encounter(q)) {
					continue;
				}
				const auto mine = q->GetCurrentStageID();
				const auto told = server.find(id);
				if (!may) {
					ownmade::Copy c;
					c.mainQuest = q->GetType() == RE::QUEST_DATA::Type::kMainQuest;
					c.looksRunning = q->IsRunning() || q->IsStarting();
					c.runs = q->IsStarting() || sk::net::stage::Running(q->IsEnabled(), q->IsStarting(), q->IsStopping());
					c.completed = q->IsCompleted();
					c.alreadyRan = q->alreadyRun;
					c.elsewhere = told != server.end() && told->second != mine;
					may = ownmade::MayMake(has, c);
				}
				if (*may == ownmade::May::kNo) {
					if (has == ownmade::ServerHas::kOver && made != ownmade::Made::kUnknown && !n.overQuest && !n.makes) {
						n.overQuest = id;
						overWho = std::format("{:08X} '{}' made it (alias {}) and the server has that quest over", q->GetFormID(), QuestName(q), al->aliasID);
					}
					continue;
				}
				if (every && ownmade::CanHaveMade(*may)) {
					n.makers.push_back({ id, static_cast<std::int32_t>(al->aliasID), made != ownmade::Made::kUnknown });
				}
				if (n.makes) {
					continue;  // (r1043: the first one found is named, as before)
				}
				n.makes = true;
				n.overQuest = 0;
				n.who = std::format("{:08X} '{}' {} (alias {}): {}; the server has it at {}, this game at {}", q->GetFormID(), QuestName(q), ownmade::Say(made), al->aliasID,
					ownmade::Say(*may), told != server.end() ? std::format("stage {}", told->second) : std::string("no stage"), mine);
				if (!every) {
					return n;
				}
			}
		}
		if (n.makes) {
			return n;
		}
		if (byList && !from.Known()) {
			n.makes = true;  // (never a guess towards putting away)
			n.overQuest = 0;
			n.who = std::format("the engine keeps no record of what its base {:08X} was rolled from", from.base);
			return n;
		}
		n.overMade = n.overQuest != 0;
		n.who = overWho;
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != "shieldkin.story" || a_event.name != "over") {
			return;
		}
		auto set = ownmade::ParseOver(a_event.payload);
		if (!set) {
			unresolved::Payload("story over", a_event.payload);
			return;
		}
		logger::info("story: the server has {} quests with characters of their own over (OwnMadeServerWord {}, r1030)", set->size(), gates::Get().ownMadeServerWord);
		std::scoped_lock l(g_lock);
		g_words.Over(std::move(*set), SteadySeconds());
	}

	void OnWelcome(bool a_resumed)
	{
		if (!a_resumed) {
			quests::ForgetServerQuests();  // (r1065: this server says its own)
		}
		std::scoped_lock l(g_lock);
		if (!a_resumed && gates::Get().newServerNewStages && !g_words.Stages().empty()) {
			logger::info("story: a new session: {} quest stage(s) told by the server before are forgotten (NewServerNewStages, r1060)", g_words.Stages().size());
		}
		g_words.Welcome(a_resumed, gates::Get().newServerNewStages, SteadySeconds());
	}

	void OnLinkLost()
	{
		std::scoped_lock l(g_lock);
		g_words.LinkLost(gates::Get().ownMadeServerWord && gates::Get().ownMadeAwaitsWord);
	}

	bool AwaitsWord()
	{
		std::scoped_lock l(g_lock);
		return g_words.Awaits(gates::Get().ownMadeServerWord && gates::Get().ownMadeAwaitsWord, SteadySeconds());
	}

	std::uint32_t WordsHeard()
	{
		std::scoped_lock l(g_lock);
		return g_words.Heard();
	}

	bool OverHeard()
	{
		std::scoped_lock l(g_lock);
		return g_words.Over().has_value();
	}

	bool OverThere(std::uint32_t a_serverQuest)
	{
		std::scoped_lock l(g_lock);
		return g_words.Over() && g_words.Over()->contains(a_serverQuest);
	}

	bool IsQuestActor(RE::FormID a_id)
	{
		std::scoped_lock l(g_lock);
		return g_critical.contains(a_id);
	}

	void OnAuthorityStage(const sk::net::QuestStage& a_stage)
	{
		quests::NoteServerStage(a_stage.quest);  // (r1065, r1085)
		std::scoped_lock l(g_lock);
		g_words.Stage(a_stage.quest, a_stage.stage);
		g_inbox.push_back(a_stage);
	}

	std::map<std::uint32_t, std::uint16_t> AuthorityStages()
	{
		std::scoped_lock l(g_lock);
		return g_words.Stages();
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size() + g_watch.size();
		g_inbox.clear(), g_watch.clear();  // (this server says at the join what to watch)
		return n;
	}

	void OnWatch(const sk::net::WorldWatch& a_watch)
	{
		std::scoped_lock l(g_lock);
		g_watch.insert(a_watch.refs.begin(), a_watch.refs.end());
	}

	std::string Summary(RE::FormID a_query)
	{
		std::scoped_lock l(g_lock);
		if (a_query) {
			auto* a = RE::TESForm::LookupByID<RE::Actor>(a_query);
			return std::format("{:08X} {}: story-critical={} ({}), dead={}, protected={}, essential={}", a_query, a ? a->GetName() : "?",
				g_critical.contains(a_query), g_criticalWhy.contains(a_query) ? g_criticalWhy[a_query] : "-", a && a->IsDead(),
				a && a->GetActorBase() && a->GetActorBase()->IsProtected(), a && a->GetActorBase() && a->GetActorBase()->IsEssential());
		}
		std::string      sample;
		int              n = 0;
		for (auto& [id, why] : g_criticalWhy) {
			if (n++ >= 8) {
				break;
			}
			auto* a = RE::TESForm::LookupByID<RE::Actor>(id);
			sample += std::format("{} ({}), ", a ? a->GetName() : "?", why);
		}
		return std::format("{} story-critical actors, {} guardian saves, {} quests from the authority, {} divergences, {} references watched, {} world reports; e.g. {}",
			g_critical.size(), g_deathsCaught, g_words.Stages().size(), g_divergences, g_watch.size(), g_reportSeq, sample);
	}
}
