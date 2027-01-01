#include "LeveledPick.h"

#include "Gates.h"
#include "LeveledPickRules.h"
#include "Npcs.h"
#include "Quests.h"
#include "Unresolved.h"

#include <atomic>
#include <cstring>
#include <format>
#include <string>
#include <mutex>
#include <unordered_map>
#include <unordered_set>

// (mq-run round 130) The server's pick of a placed leveled actor, shown here. UNBUILT on the Mac (the client does not compile there):
// the gym's build is its first compile. The rule is LeveledPickRules.h (tested engine-free); this file only reads the engine and acts.
namespace shieldkin::leveledpick
{
	namespace
	{
		namespace lr = shieldkin::leveled;

		struct Pick
		{
			std::uint32_t pick = 0;   // the server's NPC_ (local form id)
			bool          ourDisable = false;
			int           tries = 0;
			bool          done = false;
			bool          logged = false;  // a kLeave said once
			double        downAt = 0.0;    // (r473) when we took it down (LeveledPickSettle: the rebase waits lr::kDownSeconds)
			bool          heldLogged = false;  // (r473) a settle hold said once per load
			double        awaySince = -1.0;    // (r1006) since when its cell is in memory and not attached (-1: it is attached, or not here)
			double        attachedAt = -1.0;   // (r1126) since when its cell is attached (-1: it is not, or not here)
			bool          screenSaid = false;  // (r1006) "on this screen" said: done, enabled, its 3D up
		};

		std::mutex                               g_lock;
		std::unordered_map<std::uint32_t, Pick> g_picks;  // local reference id -> its pick
		std::uint32_t                            g_rebased = 0;
		double                                   g_next = 0.0;
		// (r473) the load's settle, counted every frame on the game thread (Run is called per frame): docs/re/crash-leveled-rebase.md
		lr::LoadWatch                            g_load;
		std::atomic<std::uint32_t>               g_loadCloses{ 0 };  // (r1126) the Loading Menu's close events
		std::uint32_t                            g_settleHeld = 0;  // engine-changing steps held back by LeveledPickSettle

		// (r1006) the references we have down now. Its own lock, never held across an engine call: a StopCombat or an Enable inside our own swap
		// asks OursDown on the thread that holds g_lock.
		std::mutex                        g_downLock;
		std::unordered_set<std::uint32_t> g_down;
		std::uint32_t                     g_playerCell = 0;       // (r1006) our player's cell, and since when (a grid move restarts the away wait)
		double                            g_playerCellAt = 0.0;

		void MarkDown(std::uint32_t a_ref, bool a_down)
		{
			std::scoped_lock l(g_downLock);
			if (a_down) {
				g_down.insert(a_ref);
			} else {
				g_down.erase(a_ref);
			}
		}

		bool LoadingNow()
		{
			auto* ui = RE::UI::GetSingleton();
			return !ui || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
		}

		// the compact always-on context of an engine-changing step: which thread, how long after the load (the next crash's evidence)
		std::string Ctx(double a_now)
		{
			return std::format("[thread {}, {} frames / {:.2f} s since the load closed]", GetCurrentThreadId(), g_load.frames, a_now - g_load.closedAt);
		}

		bool InQuestAlias(RE::TESObjectREFR* a_ref)
		{
			auto* arr = a_ref->extraList.GetByType<RE::ExtraAliasInstanceArray>();
			if (!arr) {
				return false;
			}
			for (auto* info : arr->aliases) {
				if (info && info->quest && info->quest->IsRunning()) {
					return true;
				}
			}
			return false;
		}

		// (mq-run round 275) A pick that is no bare base: its traits (race, voice, combat style) come from its template, which the engine
		// copies in only when it builds its own generated NPC from a leveled roll; set as a reference's base it leaves the actor's
		// combat controller without a combat style (SkyrimVR.exe+0842FF0, docs/re/crash-0842ff0.md).
		bool UnsafeBase(RE::TESNPC* a_pick)
		{
			const bool traitsFromTemplate = a_pick->UsesTemplate() && a_pick->baseTemplateForm != nullptr &&
			                                a_pick->actorData.templateUseFlags.any(RE::ACTOR_BASE_DATA::TEMPLATE_USE_FLAG::kTraits);
			return traitsFromTemplate || a_pick->GetCombatStyle() == nullptr;
		}

		// (mq-run round 277, docs/re/LEVELED.md; [Experimental] LeveledPickEngineBuild, default 0; VR only, the flat game keeps the
		// round 130/275 path) The engine's own build of a leveled actor, its roll answered with the server's pick:
		//   SkyrimVR.exe+05DDD70 (SE id 36333) the leveled reset: Set3D(null), base back to ExtraLeveledCreature's original, the extra
		//     cleared, the old generated NPC released (+05B1970), then +019BDF0;
		//   +019BDF0 (SE id 14256) the leveled resolve (TESActorBaseData of the original, the actor, 0): the roll (+01A7BA0, called at
		//     +019BEFF), then +019C0C0 builds the generated FF NPC (TESNPC::Copy of the original + CopyFromTemplateForms(pick), per the
		//     original's template flags, the pick's own NPC_ chain resolved first), +02B8F10 sets ExtraLeveledCreature{original, pick},
		//     SetObjectReference(the FF NPC), then the engine's own inventory/race reset.
		// Our part: the call at +019BEFF is hooked; the roll's first entry is replaced with the server's pick (the one we are building now,
		// or the server's pick of a reference the engine rolls on its own). Nothing kept across frames: the pick is looked up by id each time.
		constexpr std::uintptr_t kRollSite = 0x19BEFF;   // CALL +01A7BA0 inside +019BDF0
		constexpr std::uintptr_t kRoll = 0x1A7BA0;       // TESLeveledList's roll for an actor (SE id 14580)
		constexpr std::uintptr_t kResolve = 0x19BDF0;    // TESActorBaseData's leveled resolve (SE id 14256)
		constexpr std::uintptr_t kReset = 0x5DDD70;      // Actor's leveled reset + re-roll (SE id 36333)
		constexpr std::uint8_t   kResolveHead[8] = { 0x4C, 0x8B, 0xDC, 0x57, 0x41, 0x54, 0x41, 0x55 };  // mov r11,rsp; push rdi; push r12; push r13
		constexpr std::uint8_t   kResetHead[8] = { 0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x6C };    // mov [rsp+8],rbx; mov [rsp+10],rbp..

		std::atomic<bool>            g_engineReady{ false };  // hooked and both entries verified on this build
		std::atomic<std::uint32_t>   g_answered{ 0 };         // rolls answered with the server's pick
		thread_local RE::TESNPC*     t_forced = nullptr;      // the pick of the build we run now (game thread, inside Run only)
		thread_local bool            t_inRun = false;         // Run holds g_lock on this thread: the hook never takes it here

		using Reset_t = bool (*)(RE::Actor*, std::int32_t);
		using Resolve_t = void (*)(RE::TESActorBaseData*, RE::Actor*, bool);

		bool LeveledList(const RE::TESForm* a_f) { return a_f && a_f->GetFormType() == RE::FormType::LeveledNPC; }

		// A pick the engine can build: an NPC_, not unique (a story NPC's base is never made a generated copy), its own template no list.
		bool BuildablePick(RE::TESNPC* a_pick)
		{
			return a_pick && !a_pick->IsUnique() && !LeveledList(a_pick->baseTemplateForm);
		}

		struct RollSite
		{
			static std::uint64_t thunk(void* a_list, RE::Actor* a_actor, std::uint8_t* a_calced)
			{
				const auto r = func(a_list, a_actor, a_calced);
				RE::TESNPC* want = t_forced;
				if (!want && !t_inRun && a_actor && gates::Get().leveledPickEngineBuild) {  // the engine rolling on its own (a load, a reset)
					std::unique_lock l(g_lock, std::try_to_lock);
					if (l.owns_lock()) {
						if (auto it = g_picks.find(a_actor->GetFormID()); it != g_picks.end() && it->second.pick != 0) {
							want = RE::TESForm::LookupByID<RE::TESNPC>(it->second.pick);
						}
					}
					if (want && !BuildablePick(want)) {
						want = nullptr;
					}
				}
				if (want && a_calced) {  // BSScrapArray<CALCED_OBJECT>: data +0x08, size +0x18; the engine takes entry 0's form (an NPC_)
					std::uint32_t size = 0;
					std::memcpy(&size, a_calced + 0x18, sizeof(size));
					auto* data = *reinterpret_cast<RE::TESForm***>(a_calced + 0x08);
					if (size > 0 && data && data[0] && data[0]->GetFormType() == RE::FormType::NPC) {
						data[0] = want;
						g_answered.fetch_add(1, std::memory_order_relaxed);
					}
				}
				return r;
			}
			using Roll_t = std::uint64_t (*)(void*, RE::Actor*, std::uint8_t*);
			static inline Roll_t func = nullptr;
		};

		bool HeadIs(std::uintptr_t a_off, const std::uint8_t (&a_want)[8])
		{
			if (!REL::Module::IsVR()) {
				return false;  // (SkyrimVR.exe offsets)
			}
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(a_off) }.address();
			return std::memcmp(reinterpret_cast<const void*>(at), a_want, sizeof(a_want)) == 0;
		}

		// The original base the engine's build starts from: ExtraLeveledCreature's, else the reference's own base when it is the leveled
		// template NPC_ not rolled yet. Null when the engine's build does not apply (no list, a unique base, a bare base of an old rebase).
		RE::TESNPC* EngineOriginal(RE::TESObjectREFR* a_ref)
		{
			RE::TESNPC* orig = nullptr;
			if (auto* lc = a_ref->extraList.GetByType<RE::ExtraLeveledCreature>()) {
				orig = lc->originalBase ? lc->originalBase->As<RE::TESNPC>() : nullptr;
			} else if (auto* base = a_ref->GetBaseObject()) {
				orig = base->As<RE::TESNPC>();
			}
			if (!orig || orig->IsUnique() || !LeveledList(orig->baseTemplateForm)) {
				return nullptr;
			}
			return orig;
		}

		// Game thread, no 3D, not in a fight (Decide). True when the engine's extra now names the pick.
		bool EngineBuild(RE::TESObjectREFR* a_ref, RE::TESNPC* a_pick)
		{
			auto* actor = a_ref->As<RE::Actor>();
			auto* orig = EngineOriginal(a_ref);
			if (!REL::Module::IsVR() || !g_engineReady.load() || !actor || !orig || !BuildablePick(a_pick)) {
				return false;
			}
			t_forced = a_pick;
			if (a_ref->extraList.HasType(RE::ExtraDataType::kLeveledCreature)) {
				static const REL::Relocation<Reset_t> reset{ REL::Offset(kReset) };
				reset(actor, -1);  // (-1: no level check; returns false when the base is already the original)
			} else {
				static const REL::Relocation<Resolve_t> resolve{ REL::Offset(kResolve) };
				resolve(static_cast<RE::TESActorBaseData*>(orig), actor, false);
			}
			t_forced = nullptr;
			auto* lc = a_ref->extraList.GetByType<RE::ExtraLeveledCreature>();
			return lc && lc->templateBase == a_pick;
		}

		lr::Seen Read(RE::TESObjectREFR* a_ref, RE::TESNPC* a_pick)
		{
			lr::Seen s;
			s.inMemory = a_ref != nullptr && a_ref->GetParentCell() != nullptr;
			if (!s.inMemory) {
				return s;
			}
			s.pickKnown = a_pick != nullptr;
			s.loaded3D = a_ref->Is3DLoaded();
			s.disabled = a_ref->IsDisabled();
			auto* base = a_ref->GetBaseObject();
			s.base = base ? base->GetFormID() : 0;
			if (auto* lc = a_ref->extraList.GetByType<RE::ExtraLeveledCreature>()) {
				s.original = lc->originalBase ? lc->originalBase->GetFormID() : 0;
				s.shown = lc->templateBase ? lc->templateBase->GetFormID() : 0;
			}
			if (auto* a = a_ref->As<RE::Actor>()) {
				s.dead = a->IsDead();
				s.inCombat = a->IsInCombat();
				s.serverFight = gates::Get().leveledPickInFight && npcs::IsServerDriven(a_ref);  // (r974)
			}
			s.questAlias = InQuestAlias(a_ref);
			s.cellAttached = a_ref->GetParentCell()->IsAttached();
			s.holdsDown = gates::Get().leveledPickHoldsDown;  // (r1006)
			s.buildDown = gates::Get().leveledPickBuildDown;  // (r1006)
			s.pickUnsafe = a_pick && gates::Get().leveledPickSafeBase && UnsafeBase(a_pick);
			s.engineBuild = a_pick && gates::Get().leveledPickEngineBuild && g_engineReady.load() && a_ref->As<RE::Actor>() != nullptr &&
			                BuildablePick(a_pick) && EngineOriginal(a_ref) != nullptr;
			return s;
		}
	}

	void Install()
	{
		if (!gates::Get().leveledPick || !gates::Get().leveledPickEngineBuild) {
			return;
		}
		if (!REL::Module::IsVR()) {
			logger::info("leveled: the engine's own build is VR-only for now (offsets read on SkyrimVR.exe): the bare rebase path here");
			return;
		}
		const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(kRollSite) }.address();
		const auto fn = REL::Relocation<std::uintptr_t>{ REL::Offset(kRoll) }.address();
		const auto* code = reinterpret_cast<const std::uint8_t*>(at);
		std::int32_t rel = 0;
		std::memcpy(&rel, code + 1, sizeof(rel));
		if (code[0] != 0xE8 || at + 5 + static_cast<std::intptr_t>(rel) != fn || !HeadIs(kResolve, kResolveHead) || !HeadIs(kReset, kResetHead)) {
			logger::warn("leveled: +0x{:X} is not the leveled roll's call, or the reset/resolve entries differ here (another build, another plugin): the engine's build is off", kRollSite);
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-leveledroll" };
		tramp.create(64);
		RollSite::func = reinterpret_cast<RollSite::Roll_t>(tramp.write_call<5>(at, &RollSite::thunk));
		g_engineReady = true;
		logger::info("leveled: the engine's own leveled build answers its roll with the server's pick (LeveledPickEngineBuild)");
	}

	void Want(std::uint32_t a_serverRef, std::uint32_t a_serverPick)
	{
		if (!gates::Get().leveledPick || a_serverRef == 0 || a_serverRef >= 0xFF000000u) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (a_serverPick == 0) {  // (an unset: a realm's expired pick; what is shown stays until the next pick is told)
			if (auto it = g_picks.find(quests::ToLocal(a_serverRef)); it != g_picks.end() && !it->second.ourDisable) {
				g_picks.erase(it);
			}
			return;
		}
		auto& p = g_picks[quests::ToLocal(a_serverRef)];
		const auto local = quests::ToLocal(a_serverPick);
		if (!local) {
			unresolved::Record("state set lvl", a_serverPick);
		}
		if (p.pick != local) {
			const bool   down = p.ourDisable;  // (r1006: one we have down stays ours to show again)
			const double at = p.downAt;
			p = Pick{ local, down };
			p.downAt = at;  // (a pick told again is the same one; a different one restarts: never expected, the server never re-rolls)
		}
	}

	bool OursDown(std::uint32_t a_localRef)
	{
		if (!gates::Get().leveledPickHoldsDown) {
			return false;
		}
		std::scoped_lock l(g_downLock);
		return g_down.contains(a_localRef);
	}

	void Forget()
	{
		std::scoped_lock l(g_lock);
		std::erase_if(g_picks, [](const auto& kv) { return !kv.second.ourDisable; });  // (one of ours mid-swap is finished first)
	}

	void OnLoadingMenu(bool a_opening)
	{
		if (!a_opening) {
			++g_loadCloses;
		}
	}

	void Run(double a_now)
	{
		if (!gates::Get().leveledPick) {
			return;
		}
		const bool loadClosed = g_load.Frame(LoadingNow(), g_loadCloses.load(), gates::Get().leveledPickSeesLoad, a_now);
		if (loadClosed && gates::Get().leveledPickRecheck) {
			// (r1006) a load may have put the save's own roll back on a reference made the pick before it (a game that joins, then loads)
			std::scoped_lock l(g_lock);
			for (auto& [refId, p] : g_picks) {
				if (p.done) {
					p.done = p.logged = p.screenSaid = false;
					p.tries = 0;
				}
			}
		}
		if (a_now < g_next) {
			return;
		}
		g_next = a_now + 0.1;  // (10 Hz: a swap takes a few frames anyway)
		std::scoped_lock l(g_lock);
		t_inRun = true;
		int budget = 16;       // (bounded work per pass: a cell of bandits is a handful)
		const bool settle = gates::Get().leveledPickSettle || gates::Get().leveledPickInFight;  // (r974: a fighter is never swapped unsettled)
		const bool bare = gates::Get().leveledPickBare;
		int swaps = 0;         // (r473) engine-changing steps this pass
		int awaySwaps = 0;     // (r1006) those of the away rule
		if (auto* pl = RE::PlayerCharacter::GetSingleton()) {
			const auto* cell = pl->GetParentCell();
			if (const auto id = cell ? cell->GetFormID() : 0; id != g_playerCell) {
				g_playerCell = id;
				g_playerCellAt = a_now;
			}
		}
		for (auto& [refId, p] : g_picks) {
			if (p.done && !p.screenSaid) {  // (r1006) the proof a player's eyes would give: the pick, enabled, with its 3D up
				if (auto* shown = RE::TESForm::LookupByID<RE::TESObjectREFR>(refId); shown && shown->Is3DLoaded() && !shown->IsDisabled()) {
					p.screenSaid = true;
					const char* name = shown->GetDisplayFullName();
					logger::info("leveled: {:08X} on this screen as {:08X} '{}'", refId, p.pick, name ? name : "");
				}
			}
			if (p.done || budget <= 0) {
				continue;
			}
			auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(refId);
			auto* pick = RE::TESForm::LookupByID<RE::TESNPC>(p.pick);
			if (!ref) {
				unresolved::Ref("state set lvl", quests::ToServer(refId), unresolved::kPlaced, "held, picked once it is here", true);
			}
			if (!pick && p.pick) {
				unresolved::Record("state set lvl", quests::ToServer(p.pick));
			}
			const auto seen = Read(ref, pick);
			const auto step = lr::Decide(p.pick, seen, p.ourDisable, p.tries, bare);
			if (!seen.inMemory || seen.cellAttached) {
				p.awaySince = -1.0;
			} else if (p.awaySince < 0.0) {
				p.awaySince = a_now;
			}
			if (!seen.inMemory || !seen.cellAttached) {  // (r1126)
				p.attachedAt = -1.0;
			} else if (p.attachedAt < 0.0) {
				p.attachedAt = a_now;
			}
			const double gridStill = p.attachedAt >= 0.0 ? a_now - (p.attachedAt > g_playerCellAt ? p.attachedAt : g_playerCellAt) : 0.0;
			bool awayStep = false;
			if (lr::ChangesEngine(step)) {
				if (settle) {
					lr::Calm c;
					c.loading = g_load.loading;
					c.sinceLoad = a_now - g_load.closedAt;
					c.framesSinceLoad = g_load.frames;
					auto* cell = ref ? ref->GetParentCell() : nullptr;
					c.cellAttached = cell && cell->IsAttached();
					c.sinceOurDisable = p.ourDisable && p.downAt > 0.0 ? a_now - p.downAt : 1e9;
					c.swapsThisPass = swaps;
					c.awayOn = gates::Get().leveledPickAway;  // (r1006)
					c.awayFor = p.awaySince >= 0.0 ? a_now - (p.awaySince > g_playerCellAt ? p.awaySince : g_playerCellAt) : 0.0;
					c.awayThisPass = awaySwaps;
					c.gridOn = gates::Get().leveledPickGridCalm;  // (r1126)
					c.gridStillFor = gridStill;
					awayStep = lr::AwayStep(step, c);
					if (!lr::SettledFor(step, c)) {
						++g_settleHeld;
						if (!p.heldLogged) {
							p.heldLogged = true;
							logger::info("leveled: {:08X} step {} held until the load settles (LeveledPickSettle: loading {}, cell attached {}, down {:.2f} s, swaps this pass {}) {}",
								refId, static_cast<int>(step), c.loading, c.cellAttached, p.ourDisable && p.downAt > 0.0 ? c.sinceOurDisable : -1.0, swaps, Ctx(a_now));
						}
						continue;
					}
				}
				++(awayStep ? awaySwaps : swaps);
				p.heldLogged = false;
			}
			switch (step) {
			case lr::Step::kHold:
				break;
			case lr::Step::kDone:
				p.done = true;
				logger::info("leveled: {:08X} is {:08X} here, the server's pick ({})", refId, p.pick, seen.shown == p.pick ? "this engine's roll matched" : "rebased");
				if (auto* npc = ref->GetBaseObject() ? ref->GetBaseObject()->As<RE::TESNPC>() : nullptr) {  // (round 277: what this screen shows)
					const char* name = ref->GetDisplayFullName();
					logger::info("leveled: {:08X} variant {:08X} template {:08X} csty {:08X} name {}", refId, npc->GetFormID(), seen.shown, npc->GetCombatStyle() ? npc->GetCombatStyle()->GetFormID() : 0,
						name ? name : "");
				}
				break;
			case lr::Step::kDisable:
				--budget;
				++p.tries;
				p.ourDisable = true;
				p.downAt = a_now;
				logger::info("leveled: {:08X} shows {:08X} here, the server's pick is {:08X}: taken down to be rebased {}, the grid still for {:.2f} s", refId, seen.shown ? seen.shown : seen.base, p.pick, Ctx(a_now), gridStill);
				MarkDown(refId, true);
				npcs::HoldAcrossSwap(ref, "taken down", true);  // (r1034, class AM: until npcs::Update has restrained it as the pick)
				if (auto* a = seen.inCombat && gates::Get().leveledPickHoldsDown ? ref->As<RE::Actor>() : nullptr) {
					a->StopCombat();  // (r1006: the old kind's combat controller ends here, before the base it was made for goes: Npcs.cpp StopCombatHook)
				}
				ref->Disable();
				break;
			case lr::Step::kRebase:
				--budget;
				if (!p.ourDisable) {
					++p.tries;
				}
				npcs::HoldAcrossSwap(ref, "rebased");  // (r1034: one with no 3D was not taken down by us)
				ref->extraList.RemoveByType(RE::ExtraDataType::kLeveledCreature);  // (its own roll gone: the engine builds the base as it is)
				ref->SetObjectReference(pick);
				++g_rebased;
				logger::info("leveled: {:08X} rebased to {:08X} (the server's pick; was {:08X}{}) before its 3D{} {}", refId, p.pick, seen.base, p.ourDisable ? ", taken down by us" : "", awayStep ? ", in a cell not attached yet" : "", Ctx(a_now));
				break;
			case lr::Step::kEngineBuild:
				{
					--budget;
					if (!p.ourDisable) {
						++p.tries;
					}
					const auto was = seen.shown ? seen.shown : seen.base;
					npcs::HoldAcrossSwap(ref, "built by the engine");  // (r1034: the build's SwitchRace +0x610000 clears the whole actor state)
					const bool took = EngineBuild(ref, pick);
					++g_rebased;
					auto* nb = ref->GetBaseObject();
					logger::info("leveled: {:08X} built by the engine as {:08X} (the server's pick; was {:08X}{}): {} (base now {:08X}, {} rolls answered){} {}", refId, p.pick, was,
						p.ourDisable ? ", taken down by us" : "", took ? "its extra names the pick" : "did not take", nb ? nb->GetFormID() : 0, g_answered.load(),
						awayStep ? ", in a cell not attached yet" : "", Ctx(a_now));
				}
				break;
			case lr::Step::kEnable:
				--budget;
				p.ourDisable = false;
				p.downAt = 0.0;
				MarkDown(refId, false);
				npcs::ShowHeld(ref, "shown again");  // (r1034: restrained before the Enable, whose own call runs the actor)
				logger::info("leveled: {:08X} shown again ({:08X}) {}", refId, seen.base, Ctx(a_now));
				break;
			case lr::Step::kLeave:
				if (!p.logged) {
					p.logged = true;
					logger::warn("leveled: {:08X} left as this engine has it ({:08X}; the server's pick {:08X}): {}", refId, seen.shown ? seen.shown : seen.base, p.pick,
						!seen.pickKnown ? "the pick is no form here" : seen.pickUnsafe ? "the pick is no bare base (traits from a template or no combat style: the engine's own roll only)" : seen.dead ? "dead" : seen.inCombat ? "in a fight" : seen.questAlias ? "a quest alias holds it" : !bare && !seen.engineBuild ? "no bare rebase (LeveledPickBare=0) and no engine build here" : "out of tries");
				}
				break;
			}
		}
		t_inRun = false;
	}
}
