#include "Harm.h"

#include "Avatars.h"
#include "EncounterRules.h"
#include "SummonRules.h"
#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "PuppetRules.h"
#include "Quests.h"
#include "Replica.h"
#include "Sim.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "Story.h"
#include "Unresolved.h"

#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <format>
#include <map>
#include <mutex>
#include <set>
#include <string>
#include <utility>
#include <vector>

namespace shieldkin::harm
{
	namespace
	{
		using shieldkin::puppet::Body;
		using shieldkin::puppet::Harm;

		// Every loaded actor that is not ambient, and every story one: (local form << 8) | story << 2 | body. Written by the game thread
		// (Publish, each frame), read by the hit hooks on whatever thread runs the hit: only the atomics, compared only.
		constexpr std::size_t                              kSlots = 256;
		std::array<std::atomic<std::uint64_t>, kSlots>     g_classes{};
		std::atomic<std::uint64_t>                         g_refused{ 0 }, g_allowed{ 0 };
		double                                             g_logAt[16]{ -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1 };  // (round 216: HarmLogDue, under g_lock)

		// the server's health of its foes, as a fraction of their maximum (wire id -> fraction), and which changed since applied
		std::mutex                       g_lock;
		std::map<std::uint32_t, float>   g_frac;
		std::map<std::uint32_t, double> g_fracAt;  // (r1020, under g_lock) when each was told
		std::set<std::uint32_t>          g_dirty;
		std::uint64_t                    g_hpShown = 0, g_restored = 0;
		// our player's blows on puppets that landed without their damage (could have killed it here): local form -> damage, for HitSync
		std::map<RE::FormID, float>      g_withheld;
		std::atomic<std::uint64_t>       g_noDamage{ 0 };
		std::atomic<std::uint32_t>       g_unknownFoe{ 0 };  // (round 81, UnknownFoeHarm) the blows landed on an unknown foe
		// (round 90, [Experimental] UnknownFoeReport; EncounterRules.h IsUnknownFoe) the hostile run-time actors of this game's own that
		// the server does not know: told to the server (`shieldkin.foe unknown`), held harmless until it answers (`shieldkin.foe remove`)
		constexpr std::uint64_t kFoeBit = 8;  // (g_classes: an unknown foe, body ambient)
		struct FoeSeen
		{
			double sent{ -1.0 };
			bool   answered{ false };
		};
		std::map<RE::FormID, FoeSeen>                      g_foes;  // game thread only
		std::vector<std::pair<RE::FormID, std::string>>    g_remove;  // the server's word, under g_lock (any thread -> the game thread)
		// (round 97) the references on their way out on the server's word: disabled at once, marked deleted only once their 3D is
		// down (EncounterRules.h FoeRemovalStep; a same-frame SetDelete crashed two games). The form id and base, looked up each frame.
		struct FoeLeaving
		{
			RE::FormID base{ 0 };
			double     at{ 0.0 };
		};
		std::map<RE::FormID, FoeLeaving>                   g_leaving;  // game thread only
		std::atomic<std::uint32_t>                         g_foeHeld{ 0 };
		std::uint32_t                                      g_foeLogged = 0;
		// (a log: ragdoll.md "Blend and sync, round 12") our player's last engine blow on each puppet: when (steady seconds) and
		// how it landed; and each server puppet's life state last seen here, so a change names the blow before it
		struct Blow
		{
			double t{};
			Harm   harm{ Harm::kApply };
			float  damage{}, health{};
		};
		std::map<RE::FormID, Blow>         g_lastBlow;
		std::map<RE::FormID, int>          g_lifeSeen;
		std::uint32_t                      g_lifeLogged = 0;

		double Seconds() { return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count(); }

		struct Class
		{
			Body body{ Body::kAmbient };
			bool story{ false };
			bool foe{ false };  // (round 90) an unknown foe (IsUnknownFoe): the server has not answered for it
		};

		Class ClassOf(const RE::Actor* a_actor)
		{
			if (!a_actor) {
				return {};
			}
			if (a_actor == RE::PlayerCharacter::GetSingleton()) {
				return { Body::kPlayer, false };
			}
			const auto f = a_actor->GetFormID();
			for (const auto& s : g_classes) {
				const auto v = s.load(std::memory_order_relaxed);
				if (v == 0) {
					break;  // (filled from the front; the rest is empty)
				}
				if (static_cast<std::uint32_t>(v >> 8) == f) {
					return { static_cast<Body>(v & 3), (v & 4) != 0, (v & kFoeBit) != 0 };
				}
			}
			return {};
		}

		RE::Actor* ActorOfWire(std::uint32_t a_wire)
		{
			return servermade::Made(a_wire) ? spawns::Lookup(a_wire) : spawns::Body(quests::ToLocal(a_wire));
		}

		void SetHealth(RE::Actor* a_actor, float a_health)
		{
			auto*       av = a_actor->AsActorValueOwner();
			const float now = av->GetActorValue(RE::ActorValue::kHealth);
			const float d = a_health - now;
			if (std::fabs(d) < 0.01f) {
				return;
			}
			if (d < 0.0f) {
				av->DamageActorValue(RE::ActorValue::kHealth, -d);
			} else {
				av->RestoreActorValue(RE::ActorValue::kHealth, d);
			}
		}

		const char* Name(Body a_body)
		{
			switch (a_body) {
			case Body::kPlayer:
				return "our player";
			case Body::kPuppet:
				return "a puppet";
			case Body::kAvatar:
				return "a player's body";
			default:
				return "a local actor";
			}
		}

		// The engine's hit handler +0x62F270 (se37633; void (Actor* target, HitData&)), at each of its 8 direct callers in SkyrimVR.exe
		// 1.4.15 (scanned: the melee hit +0x631AF0 at +0x631EB0, the projectiles', the explosions', a queued task's).
		using HandleHit_t = void (*)(RE::Actor*, RE::HitData&);
		constexpr std::uintptr_t                kHandleHit = 0x62F270;
		constexpr std::array<std::uintptr_t, 8> kSites{ 0x5CFDE6, 0x5EE253, 0x61F6E7, 0x631EB0, 0x7645AC, 0x777CA2, 0x77D8B3, 0x832180 };

		bool Allow(RE::Actor* a_target, RE::HitData& a_hit)
		{
			auto        held = a_hit.target.get();
			RE::Actor*  target = held ? held.get() : a_target;
			if (!target) {
				return true;
			}
			auto        by = a_hit.aggressor.get();
			const Class from = ClassOf(by.get());
			const Class to = ClassOf(target);
			const float hp = target->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth);
			const bool  lethal = to.body == Body::kPuppet ? shieldkin::puppet::PuppetLethal(a_hit.totalDamage, hp) : shieldkin::puppet::Lethal(a_hit.totalDamage, hp);
			// (the server's sim fights it: its health is the sim's Hit effect in every game, never this engine's sum)
			const bool  simCombat = to.body == Body::kPuppet && sim::Drives(target->GetFormID());
			Harm        harm = shieldkin::puppet::HitHarm(from.body, to.body, to.story, lethal, simCombat);
			// (round 90, [Experimental] UnknownFoeReport) an unknown foe's hit harms nobody until the server adopts or removes it
			// (unknown-foe-harm: Bjorn's own Bandit Marauder downed him for real and "killed" both bodies on his screen)
			if (encounters::UnknownFoeHitRefused(gates::Get().unknownFoeReport, from.foe)) {
				if (g_foeHeld.fetch_add(1, std::memory_order_relaxed) < 20) {
					logger::info("harm: '{}' {:08X}'s hit on {} '{}' {:08X} ({:.1f} damage) harms nobody: an unknown foe the server has not adopted or removed "
					             "(UnknownFoeReport)",
						by ? by->GetName() : "", by ? by->GetFormID() : 0u, Name(to.body), target->GetName(), target->GetFormID(), a_hit.totalDamage);
				}
				g_refused.fetch_add(1, std::memory_order_relaxed);
				return false;
			}
			// (round 81, [Experimental] UnknownFoeHarm) a run-time actor of this game's own that the server does not know, hostile to our
			// player, is never both unhurtable and hostile: a server puppet's blow on it lands (leg 9's Cultists, 45 minutes immortal)
			if (harm == Harm::kVisualOnly && from.body == Body::kPuppet && to.body == Body::kAmbient && !to.story) {
				auto*      player = RE::PlayerCharacter::GetSingleton();
				const bool runtime = (target->GetFormID() >> 24) == 0xFF;
				const bool known = runtime && spawns::AnyNetId(target) != 0;
				if (encounters::UnknownFoeTakesBlow(gates::Get().unknownFoeHarm, runtime, known, runtime && player && target->IsHostileToActor(player))) {
					harm = Harm::kApply;
					if (g_unknownFoe.fetch_add(1, std::memory_order_relaxed) < 20) {
						logger::info("harm: a puppet {:08X}'s blow on '{}' {:08X}, a run-time actor of this game's only that the server does not know, hostile "
						             "to our player ({:.1f} damage, health {:.1f}): it lands (UnknownFoeHarm)",
							by ? by->GetFormID() : 0u, target->GetName(), target->GetFormID(), a_hit.totalDamage, hp);
					}
				}
			}
			if (from.body == Body::kPlayer && to.body == Body::kPuppet) {
				std::scoped_lock l(g_lock);
				if (g_lastBlow.size() > 256) {
					g_lastBlow.clear();
				}
				g_lastBlow[target->GetFormID()] = Blow{ Seconds(), harm, a_hit.totalDamage, hp };
			}
			if (harm == Harm::kApply) {
				g_allowed.fetch_add(1, std::memory_order_relaxed);
				return true;
			}
			if (harm == Harm::kNoDamage) {
				// the hit, its reaction and its hit event (HitSync's note), without the damage: the death is the server's
				const float dmg = a_hit.totalDamage;
				{
					std::scoped_lock l(g_lock);
					if (g_withheld.size() > 256) {
						g_withheld.clear();  // (bounded: HitSync takes them each frame)
					}
					g_withheld[target->GetFormID()] += dmg;
				}
				a_hit.totalDamage = 0.0f;
				a_hit.physicalDamage = 0.0f;
				a_hit.targetedLimbDamage = 0.0f;
				a_hit.sneakAttackBonus = 0.0f;
				if (g_noDamage.fetch_add(1, std::memory_order_relaxed) < 40) {
					logger::info("harm: our player's blow on a puppet '{}' {:08X} ({:.1f} damage, health {:.1f} here) {}: it lands without its "
					             "damage (the death is the server's); HitSync is told the {:.1f}",
						target->GetName(), target->GetFormID(), dmg, hp, simCombat ? "is the server's sim combat" : "could kill it here", dmg);
				}
				return true;
			}
			g_refused.fetch_add(1, std::memory_order_relaxed);
			bool logIt;
			{
				std::scoped_lock l(g_lock);
				logIt = shieldkin::puppet::HarmLogDue(from.body, to.body, Seconds(), g_logAt);
			}
			if (logIt) {
				logger::info("harm: {} {:08X}'s engine hit on {} '{}' {:08X} ({:.1f} damage{}, health {:.1f}) is visual only here: the server decides its health",
					Name(from.body), by ? by->GetFormID() : 0u, Name(to.body), target->GetName(), target->GetFormID(), a_hit.totalDamage, lethal ? ", lethal" : "",
					hp);
			}
			return false;
		}

		template <std::size_t I>
		struct HitSite
		{
			static void thunk(RE::Actor* a_target, RE::HitData& a_hit)
			{
				if (Allow(a_target, a_hit)) {
					func(a_target, a_hit);
				}
			}
			static inline HandleHit_t func = nullptr;
		};

		template <std::size_t I>
		bool Hook(SKSE::Trampoline& a_tramp, std::uintptr_t a_fn)
		{
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(kSites[I]) }.address();
			const auto* code = reinterpret_cast<const std::uint8_t*>(at);
			if (code[0] != 0xE8) {
				logger::warn("harm: the hit handler's caller +0x{:X} is not a call here (another plugin's hook?): left alone", kSites[I]);
				return false;
			}
			std::int32_t rel = 0;
			std::memcpy(&rel, code + 1, sizeof(rel));
			if (at + 5 + static_cast<std::intptr_t>(rel) != a_fn) {
				logger::warn("harm: the call at +0x{:X} does not reach the hit handler here (another plugin's hook?): left alone", kSites[I]);
				return false;
			}
			HitSite<I>::func = reinterpret_cast<HandleHit_t>(a_tramp.write_call<5>(at, &HitSite<I>::thunk));
			return true;
		}

		// The engine's low-health bleedout check +0x633400 (bool (Actor*, Actor* attacker, float health)), called only from the health
		// change +0x630BF0 at +0x630C3A (PuppetRules.h EngineBleedsOut). Skipped on a puppet (LocalBleedoutCheck): its life state is the
		// server's in every game. Answering "handled" also skips the caller's kill at health <= 0 (the server's death is its own fact).
		using BleedCheck_t = bool (*)(RE::Actor*, RE::Actor*, float);
		constexpr std::uintptr_t   kBleedCheck = 0x633400;
		constexpr std::uintptr_t   kBleedCheckSite = 0x630C3A;
		std::atomic<std::uint64_t> g_bleedSkipped{ 0 };

		struct BleedSite
		{
			static bool thunk(RE::Actor* a_actor, RE::Actor* a_by, float a_health)
			{
				if (a_actor && !shieldkin::puppet::LocalBleedoutCheck(ClassOf(a_actor).body)) {
					if (g_bleedSkipped.fetch_add(1, std::memory_order_relaxed) < 40) {
						logger::info("harm: the engine's low-health bleedout check on puppet '{}' {:08X} (health {:.1f} here) skipped: its life state is the server's",
							a_actor->GetName(), a_actor->GetFormID(), a_health);
					}
					return true;
				}
				return func(a_actor, a_by, a_health);
			}
			static inline BleedCheck_t func = nullptr;
		};

		bool HookBleed(SKSE::Trampoline& a_tramp)
		{
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(kBleedCheckSite) }.address();
			const auto fn = REL::Relocation<std::uintptr_t>{ REL::Offset(kBleedCheck) }.address();
			const auto* code = reinterpret_cast<const std::uint8_t*>(at);
			if (code[0] != 0xE8) {
				logger::warn("harm: the bleedout check's caller +0x{:X} is not a call here (another plugin's hook?): left alone", kBleedCheckSite);
				return false;
			}
			std::int32_t rel = 0;
			std::memcpy(&rel, code + 1, sizeof(rel));
			if (at + 5 + static_cast<std::intptr_t>(rel) != fn) {
				logger::warn("harm: the call at +0x{:X} does not reach the bleedout check here (another plugin's hook?): left alone", kBleedCheckSite);
				return false;
			}
			BleedSite::func = reinterpret_cast<BleedCheck_t>(a_tramp.write_call<5>(at, &BleedSite::thunk));
			return true;
		}

		template <std::size_t... I>
		int HookAll(SKSE::Trampoline& a_tramp, std::uintptr_t a_fn, std::index_sequence<I...>)
		{
			return (0 + ... + (Hook<I>(a_tramp, a_fn) ? 1 : 0));
		}

		// (round 90) The raw commander, whether GetCommandingActor answers a handle (get() -> NiPointer) or a pointer.
		template <class T>
		const RE::Actor* RawActor(const T& a_held)
		{
			if constexpr (requires { a_held.get().get(); }) {
				return a_held.get().get();
			} else {
				return a_held.get();
			}
		}

		// A summon or commanded actor of our player's or another player's (a body here): the player's own, never an unknown foe.
		bool PlayerCommanded(RE::Actor* a_actor, RE::PlayerCharacter* a_player)
		{
			if (a_actor->IsSummonedByPlayer()) {
				return true;
			}
			auto        held = a_actor->GetCommandingActor();
			const auto* cmd = held ? RawActor(held) : nullptr;
			return cmd && (cmd == a_player || avatars::IsBody(cmd));
		}

		// (round 90) Tell the server of an unknown foe (game thread): at once, then every kFoeReportAgain s while it has not answered.
		// `shieldkin.foe unknown <form> <base> <space> <x> <y> <z> <yaw>` (a mod event name, no sk-sim number): an event keyed by the
		// game and the form, answered alike when repeated.
		void NoteFoe(RE::Actor* a_actor)
		{
			const double now = Seconds();
			auto&        f = g_foes[a_actor->GetFormID()];
			if (!encounters::ReportDue(f.answered, f.sent, now) || net::MyId() == 0) {
				return;
			}
			f.sent = now;
			const auto* base = a_actor->GetBaseObject();
			const auto  p = a_actor->GetPosition();
			const auto  payload = std::format("{:08X} {:08X} {:08X} {:.0f} {:.0f} {:.0f} {:.3f}", a_actor->GetFormID(), base ? base->GetFormID() : 0u,
				 replica::SpaceOf(a_actor), p.x, p.y, p.z, a_actor->GetAngleZ());
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, "shieldkin.foe", "unknown", payload };
			net::SendReliable(sk::net::Encode(m));
			if (++g_foeLogged <= 40) {
				logger::info("foe: '{}' {:08X} is a hostile actor of this game's only that the server does not know: told the server ({}); its hits harm nobody "
				             "until it answers (UnknownFoeReport)",
					a_actor->GetName(), a_actor->GetFormID(), payload);
			}
			if (g_foes.size() > 256) {
				g_foes.clear();  // (bounded; one still here is told again)
			}
		}

		// (round 90) The server's `remove <form> <why>`: carried out on the game thread while the reference still is an unknown foe's kind
		// (RemovesOnServerWord): disabled and deleted, as this game's own spawn of nobody's.
		void ApplyRemovals()
		{
			std::vector<std::pair<RE::FormID, std::string>> todo;
			{
				std::scoped_lock l(g_lock);
				todo.swap(g_remove);
			}
			for (const auto& [form, why] : todo) {
				auto* a = RE::TESForm::LookupByID<RE::Actor>(form);
				if (!a) {
					logger::info("foe: the server's remove of {:08X} ({}): not here any more", form, why);
					continue;
				}
				g_foes[form].answered = true;
				auto*      player = RE::PlayerCharacter::GetSingleton();
				const auto* base = a->GetActorBase();
				const bool playerCmd = PlayerCommanded(a, player);
				const bool storyActor = story::IsQuestActor(form) || a->IsEssential() || (base && base->IsEssential());
				if (!encounters::RemovesOnServerWord(gates::Get().unknownFoeReport, (form >> 24) == 0xFF, spawns::AnyNetId(a) != 0, storyActor, base && base->IsUnique(),
						playerCmd)) {
					logger::info("foe: the server's remove of '{}' {:08X} ({}) not carried out: no unknown foe's kind now (a story actor, the server's own, ...)",
						a->GetName(), form, why);
					continue;
				}
				const auto* obj = a->GetBaseObject();
				if (!encounters::FoeRemovalStarts(g_leaving.contains(form), a->IsDisabled(), a->IsDeleted())) {
					continue;  // (a repeated word: on its way out already)
				}
				// (round 97) disabled now; marked deleted frames later, once its 3D is down (SweepLeaving): never in the same frame
				a->Disable();
				if (g_leaving.size() < 256) {
					g_leaving[form] = FoeLeaving{ obj ? obj->GetFormID() : 0u, Seconds() };
				}
				logger::info("foe: removed '{}' {:08X} here (the server: {}): disabled, deleted once its 3D is down", a->GetName(), form, why);
			}
		}

		// (r979, 12-23) This game's own copy of a conjured creature the server runs (SummonRules.h): put away, deleted once its 3D is down. Not an
		// actor the server moves: one this game made for itself. Collected first: Disable changes the list walked.
		summons::Told g_summons;  // g_lock

		void PutAwaySummons()
		{
			auto* lists = RE::ProcessLists::GetSingleton();
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!gates::Get().serverSummons || !lists || !player) {
				return;
			}
			summons::Told told;
			{
				std::scoped_lock l(g_lock);
				if (!g_summons.Any()) {
					return;
				}
				told = g_summons;
			}
			std::vector<RE::NiPointer<RE::Actor>> todo;
			for (auto& h : lists->highActorHandles) {
				auto        held = h.get();
				auto*       a = held.get();
				const auto* base = a && !a->IsPlayerRef() ? a->GetActorBase() : nullptr;
				if (base && told.PutsAway(a->GetFormID(), spawns::AnyNetId(a), base->GetFormID(), PlayerCommanded(a, player), a->IsDisabled() || a->IsDeleted(), Seconds())) {
					todo.push_back(held);
				}
			}
			for (auto& a : todo) {
				const auto* obj = a->GetBaseObject();
				a->Disable();
				if (g_leaving.size() < 256) {
					g_leaving[a->GetFormID()] = FoeLeaving{ obj ? obj->GetFormID() : 0u, Seconds() };
				}
				logger::info("summon: this game's own '{}' {:08X} put away: the server's is the one every game shows", a->GetName(), a->GetFormID());
			}
		}

		// (r1008, SummonIsAlly) The server's conjured creatures are at peace with our player in this engine too: out of the factions of the record
		// (a wolf's), into the player's, as the DM's allies are (Dm.cpp Enlist). Once per copy; a second later the engine's own word is logged.
		summons::Allies g_allies;  // g_lock
		struct Allied
		{
			RE::FormID form{ 0 };
			double     at{ 0.0 };
			bool       said{ false };
		};
		std::map<std::uint32_t, Allied> g_allied;  // game thread only

		void MakeAllies()
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!gates::Get().summonIsAlly || !player) {
				return;
			}
			const double               now = Seconds();
			std::vector<std::uint32_t> live;
			{
				std::scoped_lock l(g_lock);
				live = g_allies.Live(now);
			}
			for (const auto net : live) {
				auto* a = spawns::Lookup(net);
				if (!a || a->IsDead() || !a->Is3DLoaded()) {
					continue;
				}
				auto& m = g_allied[net];
				if (m.form != a->GetFormID()) {
					const bool before = a->IsHostileToActor(player);
					replica::RunOn(a, "RemoveFromAllFactions");
					replica::RunOn(a, "AddToFaction 00000DB1 0");  // PlayerFaction
					a->AsActorValueOwner()->SetActorValue(RE::ActorValue::kAggression, 0.0f);
					m = Allied{ a->GetFormID(), now, false };
					logger::info("summon: the server's '{}' {:08X} ({:08X}) is the party's ally here (hostile to our player before: {})", a->GetName(), a->GetFormID(), net, before);
				} else if (!m.said && now - m.at >= 1.0) {
					m.said = true;
					logger::info("summon: ally '{}' {:08X} ({:08X}) after 1 s: hostile to our player {}", a->GetName(), a->GetFormID(), net, a->IsHostileToActor(player));
				}
			}
			if (g_allied.size() > 64) {
				g_allied.clear();  // (bounded; one still here is made an ally again)
			}
		}

		// (round 97) each frame: a reference on its way out is marked deleted once the engine has taken its 3D down (FoeRemovalStep)
		void SweepLeaving()
		{
			const double now = Seconds();
			std::erase_if(g_leaving, [&](const auto& kv) {
				auto*       a = RE::TESForm::LookupByID<RE::Actor>(kv.first);
				const auto* obj = a ? a->GetBaseObject() : nullptr;
				const bool  sameBase = obj && obj->GetFormID() == kv.second.base;
				switch (encounters::FoeRemovalStep(a != nullptr, sameBase, a && a->IsDeleted(), a && a->IsDisabled(), a && a->Is3DLoaded(), now - kv.second.at)) {
				case encounters::FoeRemoval::kDrop:
					return true;
				case encounters::FoeRemoval::kDisable:
					a->Disable();
					return false;
				case encounters::FoeRemoval::kWait:
					return false;
				case encounters::FoeRemoval::kDelete:
					a->SetDelete(true);
					logger::info("foe: '{}' {:08X} deleted here (its 3D is down)", a->GetName(), kv.first);
					return true;
				}
				return true;
			});
		}

		// (game thread) the classes of the loaded actors, for the hooks; a live server copy below 0 health put back to the server's
		void Publish()
		{
			std::size_t k = 0;
			auto*       lists = RE::ProcessLists::GetSingleton();
			if (lists) {
				for (auto& h : lists->highActorHandles) {
					auto held = h.get();
					auto* a = held.get();
					if (!a || a->IsPlayerRef() || k >= kSlots) {
						continue;
					}
					Body       body = Body::kAmbient;
					const auto net = spawns::AnyNetId(a);
					const auto wire = net ? net : a->GetFormID();
					bool       server = false;
					if (avatars::IsBody(a)) {
						body = Body::kAvatar;
					} else if (npcs::IsServerDriven(wire)) {
						body = Body::kPuppet;
						server = true;
					} else if (npcs::IsReplica(wire)) {
						body = Body::kPuppet;
					}
					const auto* base = a->GetActorBase();
					const bool  storyNpc = body == Body::kAmbient && (story::IsQuestActor(a->GetFormID()) || a->IsEssential() || (base && base->IsEssential()));
					// (round 90) a hostile run-time actor of this game's own that the server does not know (EncounterRules.h IsUnknownFoe)
					bool foe = false;
					if (body == Body::kAmbient && !storyNpc && gates::Get().unknownFoeReport && (a->GetFormID() >> 24) == 0xFF) {
						auto*      player = RE::PlayerCharacter::GetSingleton();
						const bool playerCmd = PlayerCommanded(a, player);
						const bool hostile = (player && a->IsHostileToActor(player)) || a->IsInCombat();
						foe = encounters::IsUnknownFoe(true, true, net != 0, false, base && base->IsUnique(), playerCmd, a->IsDead(), hostile);
						if (encounters::UnknownFoeTold(gates::Get().dismissedNotFoe, foe, a->IsDisabled(), a->IsDeleted())) {
							NoteFoe(a);
						}
					}
					if (body == Body::kAmbient && !storyNpc && !foe) {
						continue;
					}
					g_classes[k++].store((static_cast<std::uint64_t>(a->GetFormID()) << 8) | (foe ? kFoeBit : 0u) | (storyNpc ? 4u : 0u) | static_cast<std::uint8_t>(body),
						std::memory_order_relaxed);
					if (server && a->Is3DLoaded()) {
						const float hp = a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth);
						// (round 12) a server puppet's life state changing here, logged with our last blow on it: what put the
						// attacker's game's Orgnar in bleedout (8) while the other games had him restrained (6)
						if (const auto* st = a->AsActorState()) {
							const int life = static_cast<int>(st->GetLifeState());
							auto [it, fresh] = g_lifeSeen.try_emplace(a->GetFormID(), life);
							if (!fresh && it->second != life) {
								Blow b{};
								{
									std::scoped_lock l(g_lock);
									if (auto bt = g_lastBlow.find(a->GetFormID()); bt != g_lastBlow.end()) {
										b = bt->second;
									}
								}
								if (++g_lifeLogged <= 60) {
									logger::info("harm: server puppet '{}' {:08X} life state {} -> {} here (health {:.1f}; our last blow on it {}: {:.1f} damage at "
									             "{:.1f} health, {})",
										a->GetName(), a->GetFormID(), it->second, life, hp, b.t > 0.0 ? std::format("{:.2f} s ago", Seconds() - b.t) : std::string("none"),
										b.damage, b.health, b.harm == Harm::kApply ? "applied" : (b.harm == Harm::kNoDamage ? "without its damage" : "visual only"));
								}
								it->second = life;
							}
							if (g_lifeSeen.size() > 512) {
								g_lifeSeen.clear();
							}
						}
						if (shieldkin::puppet::PuppetHealthRestore(a->IsDead(), hp)) {
							float frac = 1.0f;  // (no blow told yet: the server's foe is whole)
							{
								std::scoped_lock l(g_lock);
								if (auto it = g_frac.find(wire); it != g_frac.end()) {
									frac = it->second;
								}
							}
							SetHealth(a, shieldkin::puppet::PuppetHealth(frac, a->GetActorValueMax(RE::ActorValue::kHealth)));
							if (++g_restored <= 20) {
								logger::info("harm: '{}' {:08X} alive on the server at {:.1f} health here: put back to the server's ({:.2f} of its maximum)", a->GetName(),
									a->GetFormID(), hp, frac);
							}
						}
					}
				}
			}
			for (; k < kSlots; ++k) {
				g_classes[k].store(0, std::memory_order_relaxed);
			}
		}
	}

	void Install()
	{
		if (!gates::Get().puppetNoLocalHarm || !REL::Module::IsVR()) {
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-harm" };
		tramp.create(256);
		const auto fn = REL::Relocation<std::uintptr_t>{ REL::Offset(kHandleHit) }.address();
		const int  hooked = HookAll(tramp, fn, std::make_index_sequence<kSites.size()>{});
		logger::info("harm: the engine's hits on puppets and players' bodies, and by them, are visual only ({} of {} hit-handler callers) (PuppetNoLocalHarm)", hooked,
			kSites.size());
		const bool bleed = HookBleed(tramp);
		logger::info("harm: the engine's low-health bleedout check {} on puppets (their life state is the server's)", bleed ? "skipped" : "NOT hooked");
	}

	bool CommandedByPlayer(RE::Actor* a_actor) { return a_actor && PlayerCommanded(a_actor, RE::PlayerCharacter::GetSingleton()); }

	bool PartySummon(RE::Actor* a_actor)
	{
		if (!a_actor || !gates::Get().summonIsAlly || (a_actor->GetFormID() >> 24) != 0xFF) {
			return false;
		}
		const auto       net = spawns::AnyNetId(a_actor);  // (before our lock: spawns has its own)
		std::scoped_lock l(g_lock);
		return g_allies.Has(net, Seconds());
	}

	void OnPreLoad()
	{
		// (round 97) the load frees every run-time reference and reuses their form ids: none of ours is looked up past it
		g_leaving.clear();
		g_foes.clear();
		g_allied.clear();  // (r1008; g_allies stays: the copies are placed again from the same spawns)
		std::scoped_lock l(g_lock);
		g_remove.clear();
		g_summons.Clear();
	}

	void Update()
	{
		if (!gates::Get().puppetNoLocalHarm) {
			return;
		}
		ApplyRemovals();
		PutAwaySummons();
		MakeAllies();
		SweepLeaving();
		Publish();
		std::map<std::uint32_t, float> show;
		{
			std::scoped_lock l(g_lock);
			for (auto w : g_dirty) {
				if (auto it = g_frac.find(w); it != g_frac.end()) {
					show[w] = it->second;
				}
			}
			g_dirty.clear();
		}
		for (const auto& [wire, frac] : show) {
			auto* a = ActorOfWire(wire);
			if (!a) {
				std::unique_lock l(g_lock);
				const auto       at = g_fracAt.find(wire);
				const bool       keeps = unresolved::KeepsShare(gates::Get().fightHpHeld, false, frac, at == g_fracAt.end() ? 1e9 : Seconds() - at->second);
				if (keeps) {
					g_dirty.insert(wire);  // (r1020, FightHpHeld: shown when it has a body here)
				}
				l.unlock();
				unresolved::Ref("fight hp", wire, unresolved::kAnyActor, keeps ? "held 60 s, shown once it is here" : "LOST until the next blow", true);
			}
			if (!a || a->IsDead() || frac <= 0.0f) {
				continue;  // (not here, or the server's death: its own fact)
			}
			const float want = shieldkin::puppet::PuppetHealth(frac, a->GetActorValueMax(RE::ActorValue::kHealth));
			if (++g_hpShown <= 40) {
				logger::info("harm: the server's health of '{}' {:08X}: {:.2f} of its maximum -> {:.1f} here (was {:.1f})", a->GetName(), a->GetFormID(), frac, want,
					a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth));
			}
			SetHealth(a, want);
		}
		static auto next = std::chrono::steady_clock::now() + std::chrono::seconds(30);
		if (const auto now = std::chrono::steady_clock::now(); now >= next) {
			next = now + std::chrono::seconds(30);
			logger::info("harm: engine hits visual only {} (applied {}, without damage {}); the server's health shown {}, put back {}", g_refused.load(),
				g_allowed.load(), g_noDamage.load(), g_hpShown, g_restored);
		}
	}

	void ShowHealthAgain(std::uint32_t a_wire)
	{
		std::scoped_lock l(g_lock);
		if (g_frac.contains(a_wire)) {
			g_dirty.insert(a_wire);
		}
	}

	float TakeWithheld(RE::FormID a_form)
	{
		std::scoped_lock l(g_lock);
		const auto it = g_withheld.find(a_form);
		if (it == g_withheld.end()) {
			return 0.0f;
		}
		const float d = it->second;
		g_withheld.erase(it);
		return d;
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_frac.size() + g_remove.size();
		g_frac.clear(), g_fracAt.clear(), g_dirty.clear(), g_remove.clear();
		g_summons.Clear();
		g_allies = summons::Allies{};
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		// (round 90) `shieldkin.foe remove <form> <why>` (unknownfoe.rs): an event, applied once on the game thread (ApplyRemovals)
		if (a_event.ns == "shieldkin.foe" && a_event.name == "remove" && gates::Get().unknownFoeReport) {
			const auto sp = a_event.payload.find(' ');
			const auto form = static_cast<RE::FormID>(std::strtoul(a_event.payload.substr(0, sp).c_str(), nullptr, 16));
			if (form == 0) {
				unresolved::Payload("foe remove", a_event.payload);
			} else {
				std::scoped_lock l(g_lock);
				if (g_remove.size() < 256) {
					g_remove.emplace_back(form, sp == std::string::npos ? std::string() : a_event.payload.substr(sp + 1));
				}
			}
			return;
		}
		if (a_event.ns == "shieldkin.fight" && a_event.name == "summoned") {  // (r979, summons.rs)
			if (summons::Word w; summons::Parse(a_event.payload, w)) {
				std::scoped_lock l(g_lock);
				g_summons.On(w, Seconds());
				g_allies.On(w, Seconds());
			} else {
				unresolved::Payload("fight summoned", a_event.payload);
			}
			return;
		}
		// `shieldkin.fight hp <npc> <fraction>` (fights.rs, after each blow): a stream, latest wins
		if (a_event.ns != "shieldkin.fight" || a_event.name != "hp" || !gates::Get().puppetNoLocalHarm) {
			return;
		}
		const auto  sp = a_event.payload.find(' ');
		if (sp == std::string::npos) {
			unresolved::Payload("fight hp", a_event.payload);
			return;
		}
		const auto  wire = static_cast<std::uint32_t>(std::strtoul(a_event.payload.substr(0, sp).c_str(), nullptr, 16));
		const float frac = std::strtof(a_event.payload.c_str() + sp + 1, nullptr);
		if (wire == 0 || !std::isfinite(frac)) {
			unresolved::Payload("fight hp", a_event.payload);
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_frac.size() > 4096) {
			g_frac.clear();  // (bounded: foes long gone)
			g_fracAt.clear();
		}
		g_frac[wire] = frac;
		g_fracAt[wire] = Seconds();
		g_dirty.insert(wire);
	}
}
