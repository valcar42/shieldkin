#include "Sim.h"

#include "Attack.h"
#include "BrawlBodies.h"
#include "CastRules.h"
#include "Gates.h"
#include "KnockHoldRules.h"
#include "Net.h"
#include "Npcs.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "Avatars.h"
#include "Coop.h"
#include "NewRun.h"
#include "Quests.h"
#include "SimCells.h"
#include "sim/sk_bake.h"
#include "sim/sk_sim.h"

#include <algorithm>
#include <map>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <format>
#include <deque>
#include <map>
#include <set>
#include <mutex>
#include <string>
#include <vector>

namespace shieldkin::sim
{
	namespace
	{
		constexpr std::string_view kNs = "shieldkin.sim";
		constexpr std::string_view kVoiceNs = "shieldkin.voice";  // server shouts (ServerShouts; server-rs voice.rs)
		constexpr std::string_view kPlayerNs = "shieldkin.player";  // our player's own casts and skill-ups (PlayerReports; server-rs playerin.rs)
		using SClock = std::chrono::steady_clock;
		constexpr const char* kBakeProbeCell = "i-000133C6";  // RiverwoodSleepingGiantInn
		bool g_bakeProbe = false;
		const SClock::time_point g_epoch = SClock::now();
		double                   Now() { return std::chrono::duration<double>(SClock::now() - g_epoch).count(); }

		std::mutex                       g_lock;   // the inbox only (never held around an engine or sim call)
		std::deque<sk::net::ModEvent>    g_inbox;
		SkClient*                        g_client = nullptr;  // game thread only
		std::uint16_t                    g_for = 0;           // the connection (our id) the client belongs to
		std::uint32_t                    g_forJoin = 0;       // ... and which welcome (a restarted server gives the same id again: 11-05's Bjorn kept the old sim, every hash mismatched)
		bool                             g_helloSent = false;
		double                           g_nextStats = 0.0;
		double                           g_nextPState = 0.0;
		std::string                      g_lastMarkers;       // pstate's mk= as last sent (sent again when it changes, and every 20 s)
		double                           g_nextMarkers = 0.0;
		std::string                      g_cellCache;

		struct AnimSink : RE::BSTEventSink<RE::BSAnimationGraphEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::BSAnimationGraphEvent* e, RE::BSTEventSource<RE::BSAnimationGraphEvent>*) override;
		};
		AnimSink g_anim;
		bool     g_sink = false;
		double   g_sinkAt = 0.0;
		std::vector<std::uint32_t> g_swings;  // swings seen this frame, 0 right 1 left (game thread: graph events are delivered on it)
		// the server's health for actors its combat hit (form -> health), held every frame: the local engine's own damage
		// (the VR weapon's physical contact) is undone, so every game shows the server's number
		std::map<RE::FormID, float> g_health;
		std::string                 g_pfighter;          // the last `pfighter` sent ("" none yet)
		double                      g_nextPFighter = 0.0;
		std::uint64_t               g_attacks = 0, g_shown[16]{};

		bool On() { return gates::Get().simPredict && net::Enabled(); }

		void Send(std::string_view a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		void Reset()
		{
			if (g_client) {
				sk_client_free(g_client);
			}
			g_client = nullptr;
			g_for = 0;
			g_helloSent = false;
			g_pfighter.clear();  // (a new connection: the fighter again)
			cells::Reset();
		}

		// The swing's target, from the hand's sweep (combat.rs expects the client's pick; the server decides hit or miss at
		// the hit frame): the server-driven actor nearest the swinging hand, within twice the melee reach (141 x 2 units)
		// of it and in front of the player (within 60 degrees of its facing). 0 when none.
		std::uint32_t SwingTarget(bool a_left)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (!p || !g_client) {
				return 0;
			}
			RE::NiPoint3 hand = p->GetPosition() + RE::NiPoint3{ 0.0f, 0.0f, 100.0f };
			if (auto* vr = p->GetVRNodeData()) {
				auto& n = a_left ? vr->LeftWandNode : vr->RightWandNode;
				if (n) {
					hand = n->world.translate;
				}
			}
			const auto    at = p->GetPosition();
			const float   yaw = p->GetAngleZ();
			std::uint32_t best = 0;
			float         bestD = 2.0f * 141.0f;
			RE::Actor*    bestRef = nullptr;  // (this frame only: never kept)
			auto*         lists = RE::ProcessLists::GetSingleton();
			if (!lists) {
				return 0;
			}
			// (mq-run round 125, [Experimental] SwingSeesAll) every actor in reach competes, this game's own included: the engine's melee
			// hits whoever is nearest (docs/re/COMBAT.md 8); a game-run nearest one (best stays 0) is the engine's hit, not the sim's
			const bool seesAll = gates::Get().swingSeesAll;
			for (auto& h : lists->highActorHandles) {
				auto a = h.get();
				auto* ref = a.get();
				if (!ref || ref == p || !ref->Is3DLoaded() || ref->IsDead()) {
					continue;
				}
				const auto f = quests::ToServer(ref->GetFormID());
				const bool driven = sk_client_is_driven(g_client, f);
				if (!driven && !seesAll) {
					continue;
				}
				// the hand against the actor's body (its axis from the feet to the head)
				const auto  base = ref->GetPosition();
				const float z = std::clamp(hand.z - base.z, 0.0f, 120.0f);
				const auto  d = RE::NiPoint3{ base.x, base.y, base.z + z } - hand;
				const float dist = d.Length();
				const auto  fwd = base - at;
				float       ang = std::atan2(fwd.x, fwd.y) - yaw;
				while (ang > 3.14159265f) ang -= 6.2831853f;
				while (ang < -3.14159265f) ang += 6.2831853f;
				if (dist < bestD && std::fabs(ang) < 1.05f) {
					best = driven ? f : 0u, bestD = dist, bestRef = ref;
				}
			}
			if (!best && bestRef) {
				// (mq-run round 201: a lifetime cap of 40 ran out by 21:14 in batch-1201-2055's leg 09, so the leg's later swings at its
				// Forsworn could not say whether it was in reach but not the server's. At most one line per 2 s instead)
				static auto s_ownAt = std::chrono::steady_clock::time_point{};
				if (const auto now = std::chrono::steady_clock::now(); now - s_ownAt >= std::chrono::seconds(2)) {
					s_ownAt = now;
					// (r1008: a creature the server made is no region sim's, but it is the server's; the line called its familiar this game's own)
					const auto net = spawns::AnyNetId(bestRef);
					logger::info("combat: our swing's nearest in reach is '{}' {:08X}, {}: no Attack to the sim, the engine's hit is its", bestRef->GetName(), bestRef->GetFormID(),
						net && npcs::IsServerDriven(net) ? "the server's own actor (its fights take our blow)" : "this game's own (the server does not drive it)");
				}
			}
			return best;
		}

		// the player's attack's kind (Attack input 16): its attack data's flags (power 0x4 -> 1, bash 0x2 -> 2, both 3)
		std::uint8_t SwingKind()
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			auto* proc = p ? p->GetActorRuntimeData().currentProcess : nullptr;
			auto* high = proc ? proc->high : nullptr;
			auto* atk = high ? high->attackData.get() : nullptr;
			if (!atk) {
				return 0;
			}
			const bool power = atk->data.flags.any(RE::AttackData::AttackFlag::kPowerAttack);
			const bool bash = atk->data.flags.any(RE::AttackData::AttackFlag::kBashAttack);
			return static_cast<std::uint8_t>((power ? 1 : 0) + (bash ? 2 : 0));
		}

		// A combat effect's actor: 0x14 our player, 0x80000000 | id another player's avatar here, else an NPC (load order).
		RE::Actor* ActorOf(std::uint32_t a_serverForm)
		{
			if (a_serverForm == 0) {
				return nullptr;
			}
			if (a_serverForm == 0x14) {
				return RE::PlayerCharacter::GetSingleton();
			}
			if (servermade::SimPlayer(a_serverForm)) {  // (r1015: the bit alone is every NetId's too)
				auto* body = avatars::BodyOf(static_cast<std::uint16_t>(a_serverForm & 0xFFFF));
				return body ? body->As<RE::Actor>() : nullptr;
			}
			return spawns::ActorVia(gates::Get().regionServerMade, a_serverForm);
		}

		// a name the same in every game's log: players by their connection id, NPCs by form
		std::string Who(std::uint32_t a_serverForm)
		{
			if (a_serverForm == 0x14) {
				return std::format("player#{}", g_for);
			}
			if (servermade::SimPlayer(a_serverForm)) {
				return std::format("player#{}", a_serverForm & 0xFFFF);
			}
			return std::format("{:08X}", a_serverForm);
		}

		float g_playerHpFrame = -1.0f;  // our player's health at the end of the last frame (an engine hit undone to it)

		// The player's guard (ServerMelee): the engine's own want-block flag, ActorState2 bit 8 (actor +0xC4 & 0x100). The
		// actor's animation-event handler (+0x646160, SE Actor::ProcessEvent(BSAnimationGraphEvent)) sets it on the graph's
		// blockStart and clears it on blockStop: whatever raised the guard (VR: the shield or weapon held up in guard, the
		// left trigger with a shield), this is where the engine decides it. Each change is sent as Block (input 17).
		bool   g_guard = false;          // the guard last sent
		double g_guardHoldUntil = 0.0;   // after the server lowered a refused guard: no re-raise sent until then
		double g_guardChangedAt = -1.0;  // when the flag first differed from the guard sent (a change must hold 80 ms: the
		                                 // VR update drops a held block between frames, and the bots' driver raises it again)
		bool WantsBlock(RE::Actor* a)
		{
			const auto* st = a ? a->AsActorState() : nullptr;
			return st && st->actorState2.wantBlocking;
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

		// `pfighter` v1: the player's own fighter, for the server's combat::loadout (simhost::parse_gear; the 18 skills go in
		// pstate's s=):
		//   v1 right=<form> left=<form> rs=<form> ls=<form> ammo=<form> armor=<form>,... spells=<form>,...
		//      shouts=<shout>:<words>,... perks=<form>,... hp=<max> mp=<max> sp=<max> srm=<mult> diff=<0..5> scale=<s>
		//      crit=<the CriticalChance actor value> (r891: the critical's chance with the weapon's CRDT, simhost.rs parse_gear)
		// forms in the server's load order (8 hex digits, 0 an empty hand), a list `-` when empty; a parser ignores keys it
		// doesn't know. `right`/`left`: what each hand holds (a weapon, a spell, a shield's ARMO in the left; the left is
		// also in `armor` when it is a shield); `rs`/`ls` the hands' spells. `armor`: every worn ARMO, once. `spells`: the
		// hands' spells first (the server takes the first two aimed damage spells), then learned and the base's. `shouts`:
		// each known shout with its usable words (in order, up to the first not unlocked: form flag 0x10000). `hp`/`mp`/`sp`:
		// the permanent maxima (no record holds a player's). `perks`: every perk the player has. `srm`: ShoutRecoveryMult.
		std::string PFighter()
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (!p) {
				return {};
			}
			const auto hexf = [](const RE::TESForm* f) { return std::format("{:08X}", f ? quests::ToServer(f->GetFormID()) : 0u); };
			const auto join = [](const std::vector<std::string>& v) {
				if (v.empty()) {
					return std::string("-");
				}
				std::string o;
				for (const auto& x : v) {
					o += (o.empty() ? "" : ",") + x;
				}
				return o;
			};
			std::set<RE::FormID>     seen;
			std::vector<std::string> armor, spells, shouts;
			for (std::uint32_t slot = 0; slot < 32; ++slot) {
				auto* a = p->GetWornArmor(static_cast<RE::BGSBipedObjectForm::BipedObjectSlot>(1u << slot));
				if (a && seen.insert(a->GetFormID()).second) {
					armor.push_back(hexf(a));
				}
			}
			std::set<RE::FormID> sp;
			const auto           handSpell = [&](bool a_left) -> RE::TESForm* {
                auto* f = p->GetEquippedObject(a_left);
                return f && f->Is(RE::FormType::Spell) ? f : nullptr;
			};
			for (auto* f : { handSpell(false), handSpell(true) }) {
				if (f && sp.insert(f->GetFormID()).second) {
					spells.push_back(hexf(f));
				}
			}
			for (auto* s : p->GetActorRuntimeData().addedSpells) {
				if (s && sp.insert(s->GetFormID()).second) {
					spells.push_back(hexf(s));
				}
			}
			auto* base = p->GetActorBase();
			auto* list = base ? base->GetSpellList() : nullptr;
			if (list) {
				for (std::uint32_t k = 0; list->spells && k < list->numSpells; ++k) {
					if (auto* s = list->spells[k]; s && sp.insert(s->GetFormID()).second) {
						spells.push_back(hexf(s));
					}
				}
				for (std::uint32_t k = 0; list->shouts && k < list->numShouts; ++k) {
					auto* sh = list->shouts[k];
					if (!sh) {
						continue;
					}
					int words = 0;
					for (const auto& v : sh->variations) {
						if (!v.word || !v.word->GetKnown() || !(v.word->formFlags & 0x10000)) {
							break;  // (usable words: in order, up to the first not unlocked)
						}
						++words;
					}
					shouts.push_back(std::format("{}:{}", hexf(sh), words));
				}
			}
			std::vector<std::string> perks;
			if (auto* dh = RE::TESDataHandler::GetSingleton()) {
				for (auto* k : dh->GetFormArray<RE::BGSPerk>()) {
					if (k && p->HasPerk(k)) {
						perks.push_back(hexf(k));
					}
				}
			}
			auto*      av = p->AsActorValueOwner();
			int        diff = 2;
			if (auto* prefs = RE::INIPrefSettingCollection::GetSingleton()) {
				if (auto* st = prefs->GetSetting("iDifficulty:GamePlay")) {
					diff = std::clamp(st->GetInteger(), 0, 5);
				}
			}
			return std::format("v1 right={} left={} rs={} ls={} ammo={} armor={} spells={} shouts={} perks={} hp={:.2f} mp={:.2f} sp={:.2f} srm={:.3f} diff={} scale={:.3f} crit={:.2f}",
				hexf(p->GetEquippedObject(false)), hexf(p->GetEquippedObject(true)), hexf(handSpell(false)), hexf(handSpell(true)), hexf(p->GetCurrentAmmo()), join(armor), join(spells),
				join(shouts), join(perks), av->GetPermanentActorValue(RE::ActorValue::kHealth), av->GetPermanentActorValue(RE::ActorValue::kMagicka),
				av->GetPermanentActorValue(RE::ActorValue::kStamina), av->GetActorValue(RE::ActorValue::kShoutRecoveryMult), diff, p->GetScale(),
				(std::max)(0.0f, av->GetActorValue(RE::ActorValue::kCriticalChance)));
		}

		// The engine's own melee from the VR weapon's physical contact (the contact listeners at +0x16E5190 right and
		// +0x16E5150 left, vfunc 0: Brawl.cpp hooks the same slot) is skipped for a server-driven actor: its hits, damage
		// and hit reaction are the server's (and our prediction's), not this game's physics. Runs on Havok's threads: it
		// reads only the published set of driven actors (local form ids, compared only).
		std::array<std::atomic<std::uint32_t>, 64> g_drivenActors{};
		std::atomic<std::uint64_t>                 g_contactsSkipped{ 0 };

		void PublishDriven()
		{
			std::size_t k = 0;
			if (auto* lists = RE::ProcessLists::GetSingleton(); lists && g_client) {
				for (auto& h : lists->highActorHandles) {
					auto a = h.get();
					if (a && k < g_drivenActors.size() && sk_client_is_driven(g_client, quests::ToServer(a->GetFormID()))) {
						g_drivenActors[k++].store(a->GetFormID(), std::memory_order_relaxed);
					}
				}
			}
			for (; k < g_drivenActors.size(); ++k) {
				g_drivenActors[k].store(0, std::memory_order_relaxed);
			}
		}

		bool DrivenActor(RE::FormID a_form)
		{
			for (auto& d : g_drivenActors) {
				if (d.load(std::memory_order_relaxed) == a_form) {
					return a_form != 0;
				}
			}
			return false;
		}

		// A server-driven NPC's own engine hit on our player (its puppet's attack animation reaching us here) is undone:
		// our player's damage from those is the server's (a Hit effect), not this game's physics. Game thread.
		std::atomic<std::uint64_t> g_playerHitsUndone{ 0 };
		struct PlayerHitSink : RE::BSTEventSink<RE::TESHitEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESHitEvent* e, RE::BSTEventSource<RE::TESHitEvent>*) override
			{
				auto* p = RE::PlayerCharacter::GetSingleton();
				if (e && p && e->target && e->target.get() == p && e->cause && DrivenActor(e->cause->GetFormID()) && g_playerHpFrame >= 0.0f) {
					// (a backstop: the melee hit is suppressed at its source, below; this one got through another way)
					SetHealth(p, g_playerHpFrame);
					if (g_playerHitsUndone.fetch_add(1, std::memory_order_relaxed) < 20) {
						logger::info("combat: engine hit on our player by {:08X} (got through: its health undone)", e->cause->GetFormID());
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		PlayerHitSink g_playerHits;

		// The engine's own melee hit of an NPC on our player (+0x631AF0, se37673: Character::HitData, from the NPC's hit
		// frame se37650 at +0x630B5B, and through se37689 at +0x63481D) is skipped for a server-driven NPC: no combat spells,
		// damage, hit reaction or hit event of this game's own; the server's hit (a settled Hit effect) is the one shown.
		std::atomic<std::uint64_t> g_npcHitsSuppressed{ 0 };
		using MeleeHit_t = void (*)(RE::Actor* a_attacker, RE::Actor* a_target, void* a_projectile, std::uint8_t a_flag);
		template <int Site>
		struct NpcMeleeHit
		{
			static void thunk(RE::Actor* a_attacker, RE::Actor* a_target, void* a_projectile, std::uint8_t a_flag)
			{
				if (a_attacker && a_target && a_target == RE::PlayerCharacter::GetSingleton() && DrivenActor(a_attacker->GetFormID())) {
					if (g_npcHitsSuppressed.fetch_add(1, std::memory_order_relaxed) < 20) {
						logger::info("combat: the engine's own melee hit of {:08X} on our player suppressed at its source (the server's is shown)", a_attacker->GetFormID());
					}
					return;
				}
				func(a_attacker, a_target, a_projectile, a_flag);
			}
			static inline MeleeHit_t func = nullptr;
		};

		template <int Hand>
		struct MeleeFilter
		{
			static void thunk(void* a_this, const RE::hkpContactPointEvent& a_e)
			{
				for (int i = 0; i < 2; ++i) {
					auto* body = a_e.bodies[i];
					auto* ref = body ? RE::TESHavokUtilities::FindCollidableRef(body->collidable) : nullptr;
					if (ref && !ref->IsPlayerRef() && DrivenActor(ref->GetFormID())) {
						g_contactsSkipped.fetch_add(1, std::memory_order_relaxed);
						return;  // the server's (and our prediction's) melee, not the engine's
					}
				}
				func(a_this, a_e);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// The server's combat, as this game renders it (client.rs `Combat`, settled: the same on every screen).
		// `rollback` on an outcome of our own swing (client.rs `Own`): 1 our prediction, played at once and said as ours
		// ("combat: our prediction: ..."); 2 the server's settled numbers for a blow our prediction already played: said
		// in the same words as every other game says it, its numbers taken (a hit's health), its effect not played again.
		// So every game says each blow once, as the server settled it (the 30.8-then-30.9 double in the striker's game).
		void ShowCombat(const SkEffect& e)
		{
			auto*            a = ActorOf(e.form);
			const bool       settledOwn = e.rollback == 2;
			std::string_view pre = e.rollback == 1 ? "our prediction: " : "";
			// (round 39, ReactOnServer; KnockHoldRules.h PlayReactionNow) an NPC's stagger or recoil from our blow is played on the server's
			// word, when every other game plays it, not on our prediction 0.28 s before
			const bool react = brawl::knock::PlayReactionNow(e.rollback, e.form == 0x14, gates::Get().reactOnServer);
			if (!settledOwn) {
				++g_shown[e.kind & 15];
			}
			switch (e.kind) {
			case 10:  // hit: the server's health; the hit reaction is the stagger (12) the server decided, if any
				logger::info("combat: {}{} hit {} for {:.1f}{} -> health {:.1f} (kind {}, stagger {:.2f})", pre, Who(e.by), Who(e.form), e.damage, e.blocked ? " blocked" : "", e.health, e.hit_kind, e.magnitude);
				if (a && e.form == 0x14) {
					// our player: the server's health, once (not held: the player's other damage and healing are its own)
					if (!a->IsDead()) {
						SetHealth(a, (std::max)(e.health, 0.01f));
						g_playerHpFrame = a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth);
					}
				} else if (a && !servermade::SimPlayer(e.form)) {
					g_health[a->GetFormID()] = e.health;
					if (!a->IsDead()) {
						SetHealth(a, (std::max)(e.health, 0.01f));  // (the death is its own effect: 15)
					}
				}
				// (the flinch is the server's Rock, effect 17: one source, its numbers the same on every screen)
				break;
			case 11:
				logger::info("combat: {}{} missed {}", pre, Who(e.by), Who(e.form));
				break;
			case 12:  // stagger: what PerformStagger does (+0x602920): the graph's magnitude and direction, then the action
				logger::info("combat: {}{} staggers ({:.2f}) from {}", pre, Who(e.form), e.magnitude, Who(e.by));
				if (a && !a->IsDead() && react) {
					float dir = 0.0f;
					if (auto* by = ActorOf(e.by)) {
						const auto d = by->GetPosition() - a->GetPosition();
						float      ang = std::atan2(d.x, d.y) - a->GetAngleZ();
						while (ang < 0.0f) ang += 6.2831853f;
						while (ang >= 6.2831853f) ang -= 6.2831853f;
						dir = ang / 6.2831853f;
					}
					a->SetGraphVariableFloat("staggerMagnitude", std::clamp(e.magnitude, 0.0f, 1.0f));
					a->SetGraphVariableFloat("staggerDirection", dir);
					a->NotifyAnimationGraph("staggerStart");
					brawl::bodies::StaggerShown(a->GetFormID());
				}
				break;
			case 13:
				logger::info("combat: {}{} recoils{}", pre, Who(e.form), e.flag ? " (large)" : "");
				if (a && !a->IsDead() && react) {
					a->NotifyAnimationGraph(e.flag ? "recoilLargeStart" : "recoilStart");
				}
				break;
			case 14:
				logger::info("combat: {}{} {} blocking", pre, Who(e.form), e.flag ? "starts" : "stops");
				if (a && !a->IsDead() && !settledOwn) {
					if (e.form == 0x14) {
						// our player: our own guard's echo needs nothing (the graph is already there); the server's word against
						// it (a refused guard undone, effect 14 with the fighter's own state) is played, and the engine's
						// re-raise held back a moment so a held guard doesn't re-send every frame while the server refuses it
						if (WantsBlock(a) != (e.flag != 0)) {
							a->NotifyAnimationGraph(e.flag ? "blockStart" : "blockStop");
							if (!e.flag) {
								g_guard = false;
								g_guardHoldUntil = Now() + 0.5;
								logger::info("combat: our guard lowered by the server (refused)");
							}
						}
					} else {
						a->NotifyAnimationGraph(e.flag ? "blockStart" : "blockStop");
					}
				}
				break;
			case 16:  // a predicted hit of ours the server didn't confirm: the target back as it is
				logger::info("combat: {} our predicted hit undone (the server's run differs): health {:.1f}", Who(e.form), e.health);
				if (a && !a->IsDead() && !servermade::SimPlayer(e.form)) {
					g_health[a->GetFormID()] = e.health;
					SetHealth(a, (std::max)(e.health, 0.01f));
				}
				break;
			case 15:
				logger::info("combat: {} dies (by {})", Who(e.form), Who(e.by));
				if (a && e.form == 0x14) {
					// our player: to 0 health; essential in a session, so the engine's bleedout and co-op's downed path
					// take it from there (Coop.cpp)
					SetHealth(a, 0.0f);
				} else if (a && !servermade::SimPlayer(e.form)) {
					g_health.erase(a->GetFormID());
					if (!a->IsDead() && !coop::CreditedDeath(a)) {
						// KillImmediate leaves the corpse's ragdoll out of the world (batch-1120-0736 sim-ragdoll-kill: the two puppet
						// games' Orgnar "waits: body in the world no, dead here yes", never drawn; the killer's own game, whose engine
						// killed him by its hit, drew the server's fall at 0.04 units). The engine's own kill with an instant ragdoll
						// puts it in the world by the engine's own lifecycle; the server's death stream then drives it (BrawlBodies).
						brawl::bodies::KillHere(a, "the server's combat");
					}
				}
				break;
			default:
				break;
			}
		}

		RE::BSEventNotifyControl AnimSink::ProcessEvent(const RE::BSAnimationGraphEvent* e, RE::BSTEventSource<RE::BSAnimationGraphEvent>*)
		{
			if (e && e->holder == RE::PlayerCharacter::GetSingleton() && (e->tag == "weaponSwing" || e->tag == "weaponLeftSwing")) {
				g_swings.push_back(e->tag == "weaponLeftSwing" ? 1u : 0u);
			}
			return RE::BSEventNotifyControl::kContinue;
		}

		// Shouts (the server's: sk-sim combat/shouts.rs, docs/re/COMBAT.md "Shouts"). SkyrimVR.exe 1.4.15, offsets from the image base:
		//   +0x16F5050  VoiceSpellFireHandler vtable; slot 1 = its Handle (+0x74B5E0): the voice's fire point (state 4 -> Fire,
		//               state 5, ShoutRecoveryMult x the word's recovery)
		//   +0x663B20   the process's current shout (TESShout*), +0x663B40 its word level (0..2), +0x663A30 (process, 0) ends the shout
		//               without firing (state 6 / 0, the voice sound stopped: Handle's own failure path)
		//   +0x63D4E0   Actor::SetVoiceRecoveryTime (SE 37855)
		// When the server gave this player the shout (its known words), the game's fire is held back and the Shout input sent; the
		// server fires the word in its sim for every game, and this game sets its voice recovery from the server's.
		using VoiceHandler_t = std::uint64_t (*)(void*, RE::Actor*, void*);
		VoiceHandler_t g_voiceOrig = nullptr;

		std::uint64_t VoiceThunk(void* a_self, RE::Actor* a_actor, void* a_arg)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (a_actor && a_actor == p && On() && g_client) {
				auto* proc = p->GetActorRuntimeData().currentProcess;
				static const REL::Relocation<RE::TESShout* (*)(void*)> shoutOf{ REL::Offset(0x663B20) };
				static const REL::Relocation<std::int32_t (*)(void*)>  levelOf{ REL::Offset(0x663B40) };
				static const REL::Relocation<void (*)(void*, bool, const char*)> endShout{ REL::Offset(0x663A30) };
				auto* shout = proc ? shoutOf(proc) : nullptr;
				const auto level = proc ? levelOf(proc) : -1;
				const auto form = shout ? quests::ToServer(shout->GetFormID()) : 0u;
				if (shout && level >= 0 && level < 3 && sk_client_shout_words(g_client, form) > 0) {
					// the word the game's charge rule chose, as the hold that gives it (the server applies the same rule)
					const std::uint32_t held = level == 0 ? 0 : level == 1 ? 500 : 900;
					const float yaw = p->GetAngleZ(), pitch = p->GetAngleX();
					if (sk_client_shout(g_client, form, held, yaw, pitch, Now())) {
						endShout(proc, false, nullptr);
						logger::info("sim: our shout {:08X} word {} sent (held back here; the server fires it)", form, level + 1);
						return 1;
					}
				}
			}
			return g_voiceOrig(a_self, a_actor, a_arg);
		}

		// (r979, [Experimental] StreamCastTold; CastRules.h) a cast is told once, by the engine's event or from the caster
		std::mutex       g_castLock;
		cast::StreamTold g_castTold;

		// ServerShouts: the word our player's game fired is told to the server, which decides outside its sim what it strikes (server
		// voice.rs); the game still fires it (its effects, its sound). The word is the voice spell the player cast (TESSpellCastEvent, the
		// signal Eyes.cpp counts: the VoiceSpellFireHandler hook above never fired in a gym run, batch-1109-0956), matched against the
		// equipped shout's SNAM words for its level.
		struct VoiceCastSink : RE::BSTEventSink<RE::TESSpellCastEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESSpellCastEvent* e, RE::BSTEventSource<RE::TESSpellCastEvent>*) override
			{
				auto* p = RE::PlayerCharacter::GetSingleton();
				if (!e || !p || !e->object || e->object.get() != p || !net::Enabled()) {
					return RE::BSEventNotifyControl::kContinue;
				}
				if (!gates::Get().serverShouts) {
					ReportCast(e->spell);
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* sel = p->GetActorRuntimeData().selectedPower;
				auto* shout = sel ? sel->As<RE::TESShout>() : nullptr;
				int   level = -1;
				for (int k = 0; shout && k < 3; ++k) {
					if (shout->variations[k].spell && shout->variations[k].spell->GetFormID() == e->spell) {
						level = k;
					}
				}
				if (level >= 0) {
					const auto  form = quests::ToServer(shout->GetFormID());
					const float yaw = p->GetAngleZ(), pitch = p->GetAngleX();
					sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kVoiceNs), std::string("shout"), std::format("{:08X} {} {:.4f} {:.4f}", form, level, yaw, pitch) };
					net::SendReliable(sk::net::Encode(m));
					logger::info("voice: our shout {:08X} word {} told to the server", form, level + 1);
				} else {
					ReportCast(e->spell);
				}
				return RE::BSEventNotifyControl::kContinue;
			}

			// PlayerReports: a spell our player cast that is not a shout's word (the server's story runs OnSpellCast on the player's
			// scripts: server-rs playerin.rs). Only our own player's: a puppet's game reports its own player's inputs and nothing else.
			static void ReportCast(RE::FormID a_spell)
			{
				if (gates::Get().streamCastTold) {
					std::scoped_lock l(g_castLock);
					if (!g_castTold.OnEvent(a_spell, Now())) {
						logger::info("player-input: the engine's cast event of {:08X} comes after its stream was told", a_spell);
						return;
					}
				}
				TellCast(a_spell, "the engine's event");
			}

			static void TellCast(RE::FormID a_spell, const char* a_by)
			{
				if (!gates::Get().playerReports || a_spell == 0) {
					return;
				}
				auto* sp = RE::TESForm::LookupByID<RE::SpellItem>(a_spell);
				if (!sp) {
					return;
				}
				sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kPlayerNs), std::string("cast"), std::format("{:08X}", quests::ToServer(a_spell)) };
				net::SendReliable(sk::net::Encode(m));
				logger::info("player-input: our cast {:08X} told to the server ({})", a_spell, a_by);
			}
		};
		VoiceCastSink g_voiceCast;

		// (r979, [Experimental] StreamCastTold) each frame: a concentration spell a hand's caster is running, told as our cast when the engine
		// raised no event for it (CastRules.h). The hands' casters are the same in VR and flat.
		void TellStreams(double a_now)
		{
			if (!gates::Get().streamCastTold || !gates::Get().playerReports || !net::Enabled()) {
				return;
			}
			auto* p = RE::PlayerCharacter::GetSingleton();
			for (int h = 0; p && h < 2; ++h) {
				auto*      c = p->GetMagicCaster(h ? RE::MagicSystem::CastingSource::kLeftHand : RE::MagicSystem::CastingSource::kRightHand);
				auto*      sp = c ? c->currentSpell : nullptr;
				const bool runs = sp && c->state.get() == RE::MagicCaster::State::kCasting && sp->GetCastingType() == RE::MagicSystem::CastingType::kConcentration;
				bool       tell = false;
				{
					std::scoped_lock l(g_castLock);
					tell = g_castTold.OnCaster(h, runs ? sp->GetFormID() : 0u, a_now);
				}
				if (tell) {
					VoiceCastSink::TellCast(sp->GetFormID(), "the caster: a stream the engine raised no event for");
				}
			}
		}

		// (r979, [Experimental] ArrowShotTold) our player let an arrow go: the bow, the arrow and the draw's power, told to the server
		// (`shieldkin.player shot`, server-rs strikes.rs: an arrow's strike is checked against its release)
		struct BowShotSink : RE::BSTEventSink<RE::TESPlayerBowShotEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESPlayerBowShotEvent* e, RE::BSTEventSource<RE::TESPlayerBowShotEvent>*) override
			{
				if (e && e->weapon && net::Enabled()) {
					const float power = std::isfinite(e->shotPower) ? std::clamp(e->shotPower, 0.0f, 1.0f) : 0.0f;
					sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kPlayerNs), std::string("shot"),
						std::format("{:08X} {:08X} {:.3f}", quests::ToServer(e->weapon), e->ammo ? quests::ToServer(e->ammo) : 0u, power) };
					net::SendReliable(sk::net::Encode(m));
					logger::info("player-input: our shot {} told to the server (the event's power {:.3f})", m.payload, e->shotPower);
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		BowShotSink g_bowShot;

		// PlayerReports: what our player puts on or takes off (a shout, a spell, a weapon, an armour), told to the server, whose story
		// runs OnObjectEquipped / OnObjectUnequipped on the player's scripts (server-rs playerin.rs `equip`; mq-run round 23: MQ104 92 is
		// MQ104PlayerScript.OnObjectEquipped(UnrelentingForceShout), first set by a game's report). Only our own player's.
		// (mq-run round 270, EquipHands) the hand our player's item went into (or came out of): a two-handed weapon, a bow or a crossbow
		// both; a torch or a shield the left; other armour none, with its biped slots; a one-handed weapon, a spell, a scroll or a staff
		// the hand the engine shows it in (GetEquippedObject), else the hand it was last told in (an unequip), else the right.
		std::unordered_map<RE::FormID, char> g_lastHand;  // (main thread: the equip event's source)
		std::string HandOf(RE::PlayerCharacter* a_p, RE::FormID a_base, bool a_on)
		{
			auto* form = RE::TESForm::LookupByID(a_base);
			if (!form) {
				return " N";
			}
			if (auto* armo = form->As<RE::TESObjectARMO>()) {
				const auto slots = armo->GetSlotMask().underlying();
				return armo->IsShield() ? std::string(" L") : std::format(" N {:X}", slots);
			}
			if (form->Is(RE::FormType::Light)) {
				return " L";
			}
			char hand = 'N';
			if (auto* weap = form->As<RE::TESObjectWEAP>()) {
				hand = weap->IsTwoHandedSword() || weap->IsTwoHandedAxe() || weap->IsBow() || weap->IsCrossbow() ? 'B' : '?';
			} else if (form->Is(RE::FormType::Spell) || form->Is(RE::FormType::Scroll)) {
				hand = '?';
			}
			if (hand == '?') {
				const bool l = a_p->GetEquippedObject(true) == form, r = a_p->GetEquippedObject(false) == form;
				hand = l && r ? 'B' : l ? 'L' : r ? 'R' : 0;
				if (!hand) {
					const auto it = g_lastHand.find(a_base);
					hand = it != g_lastHand.end() ? it->second : 'R';
				}
			}
			if (a_on) {
				g_lastHand[a_base] = hand;
			} else {
				g_lastHand.erase(a_base);
			}
			return std::string(" ") + hand;
		}

		struct EquipSink : RE::BSTEventSink<RE::TESEquipEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESEquipEvent* e, RE::BSTEventSource<RE::TESEquipEvent>*) override
			{
				auto* p = RE::PlayerCharacter::GetSingleton();
				if (!e || !p || !e->actor || e->actor.get() != p || e->baseObject == 0 || !net::Enabled() || !gates::Get().playerReports) {
					return RE::BSEventNotifyControl::kContinue;
				}
				std::string payload = std::format("{:08X} {}", quests::ToServer(e->baseObject), e->equipped ? 1 : 0);
				if (gates::Get().equipHands) {
					payload += HandOf(p, e->baseObject, e->equipped);  // (mq-run round 270: " <L|R|B|N> [<biped slots hex>]", server-rs hands.rs)
				}
				sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kPlayerNs), std::string("equip"), std::move(payload) };
				net::SendReliable(sk::net::Encode(m));
				logger::info("player-input: our {} {:08X} told to the server", e->equipped ? "equip" : "unequip", e->baseObject);
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		EquipSink g_equip;

		// PlayerReports: our player's skill-ups (the 18 skills, actor values 6..23, their base levels), polled once a second; a rise is
		// told to the server, whose story sends the Story Manager's SKIL event (WISkillIncrease01/02). A poll, not the engine's
		// SkillIncrease event source, whose VR address is not verified. The first poll after a load (kPostLoadGame / kNewGame: OnGameLoaded; a
		// save loaded while the old one's player stayed 3D-loaded never showed the poll an unloaded player) or after a new session (our id
		// changed: a reconnect, a restarted server) only records the levels: the save's levels are never sent as rises.
		std::array<int, 18> g_skills{};
		bool                g_skillsKnown = false;
		double              g_skillsNext = 0.0;
		std::uint16_t       g_skillsId = 0;  // (the session the baseline was taken in)

		void PollSkills(double a_now)
		{
			if (!gates::Get().playerReports || a_now < g_skillsNext) {
				return;
			}
			g_skillsNext = a_now + 1.0;
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (!p || !p->Is3DLoaded() || !net::Enabled() || net::MyId() == 0) {
				g_skillsKnown = false;
				return;
			}
			if (g_skillsId != net::MyId()) {
				g_skillsId = net::MyId();
				g_skillsKnown = false;  // (a new session: this poll is its baseline)
			}
			auto* av = p->AsActorValueOwner();
			for (int k = 0; k < 18; ++k) {
				const int lvl = static_cast<int>(av->GetBaseActorValue(static_cast<RE::ActorValue>(6 + k)));
				if (g_skillsKnown && lvl > g_skills[k] && lvl - g_skills[k] <= 5) {
					sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kPlayerNs), std::string("skill"), std::format("{} {}", 6 + k, lvl) };
					net::SendReliable(sk::net::Encode(m));
					logger::info("player-input: our skill {} rose to {}: told to the server", 6 + k, lvl);
				}
				g_skills[k] = lvl;
			}
			g_skillsKnown = true;
		}

		void Show(const SkEffect& e)
		{
			switch (e.kind) {
			case 1: {  // a door: what the local sim says (the server's word, or our prediction of it)
				sk::net::EngineCmd c;
				c.native = "ObjectReference.SetOpen", c.target = e.form;
				sk::net::CmdArg a;
				a.kind = sk::net::CmdArg::Kind::kBool, a.i = e.open;
				c.args = { a };
				quests::OnCommand(std::move(c));
				logger::info("sim: door {:08X} {}{}", e.form, e.open ? "open" : "shut", e.rollback ? " (our prediction lost: rolled back)" : "");
				break;
			}
			case 2:
				logger::info("sim: our swing at {:08X} (predicted)", e.form);
				break;
			case 3:
				// presentation of the hit reaction on the puppet comes with the animation timing export; logged for now
				logger::info("sim: {:08X} hit {:08X}, health {:.1}", e.by, e.form, e.health);
				break;
			case 4:
				logger::info("sim: {:08X} missed {:08X}", e.by, e.form);
				break;
			case 5:  // a shout fired on the server: ours sets this game's voice recovery
				if (e.rollback && REL::Module::IsVR()) {  // (SkyrimVR 1.4.15's address, SE 37855: docs/design/flat-players.md)
					static const REL::Relocation<void (*)(RE::Actor*, float)> setRecovery{ REL::Offset(0x63D4E0) };
					if (auto* p = RE::PlayerCharacter::GetSingleton()) {
						setRecovery(p, e.health);
					}
				}
				logger::info("sim: {:08X} shouted {:08X} word {} (recovery {:.1f} s){}", e.by, e.form, e.open + 1, e.health, e.rollback ? ", ours: the voice recovery set" : "");
				break;
			case 6:
				// the puppet's stagger presentation comes with the hit reactions; logged for now
				logger::info("sim: {:08X} staggered {:08X} ({:.2f})", e.by, e.form, e.health);
				break;
			case 7:
				logger::info("sim: {:08X} struck {:08X}", e.by, e.form);
				break;
			case 17: {  // the server's Rock (event 20): a blow that left it standing, drawn from the server's numbers alone
				auto* a = ActorOf(e.form);
				logger::info("sim: {} rocked by {} (dv {:.2f}, struck body {:.2f} m/s, heading {:.2f}, step {:.2f} m over {:.2f} s)", Who(e.form), Who(e.by), e.damage, e.magnitude, e.health,
					e.open / 100.0f, e.rollback / 100.0f);
				if (a && e.form != 0x14) {
					brawl::bodies::Rock(a, e.health, e.magnitude, e.open / 100.0f, e.rollback / 100.0f);
				}
				break;
			}
			default:
				if (e.kind >= 10 && e.kind <= 16) {
					ShowCombat(e);
				}
				break;
			}
		}
	}

	void InstallMeleeFilter()
	{
		// (installed with the game's data, as the melee sinks: ServerShouts' voice-spell sink)
		if (auto* events = RE::ScriptEventSourceHolder::GetSingleton(); events && (gates::Get().serverShouts || gates::Get().playerReports)) {
			events->AddEventSink<RE::TESSpellCastEvent>(&g_voiceCast);
			logger::info("voice: our player's shouts are told to the server (ServerShouts)");
			if (gates::Get().playerReports) {
				events->AddEventSink<RE::TESEquipEvent>(&g_equip);
				if (gates::Get().arrowShotTold) {
					events->AddEventSink<RE::TESPlayerBowShotEvent>(&g_bowShot);
				}
			}
		}
		if (!gates::Get().serverMelee || !REL::Module::IsVR()) {
			return;
		}
		REL::Relocation<std::uintptr_t> right{ REL::Offset(0x16E5190) }, left{ REL::Offset(0x16E5150) };
		MeleeFilter<1>::func = right.write_vfunc(0, MeleeFilter<1>::thunk);
		MeleeFilter<0>::func = left.write_vfunc(0, MeleeFilter<0>::thunk);
		if (auto* events = RE::ScriptEventSourceHolder::GetSingleton()) {
			events->AddEventSink<RE::TESHitEvent>(&g_playerHits);
		}
		static SKSE::Trampoline tramp{ "shieldkin-sim-melee" };
		tramp.create(64);
		REL::Relocation<std::uintptr_t> site0{ REL::Offset(0x630B5B) }, site1{ REL::Offset(0x63481D) };
		int hooked = 0;
		if (*reinterpret_cast<std::uint8_t*>(site0.address()) == 0xE8) {
			NpcMeleeHit<0>::func = reinterpret_cast<MeleeHit_t>(tramp.write_call<5>(site0.address(), &NpcMeleeHit<0>::thunk));
			++hooked;
		}
		if (*reinterpret_cast<std::uint8_t*>(site1.address()) == 0xE8) {
			NpcMeleeHit<1>::func = reinterpret_cast<MeleeHit_t>(tramp.write_call<5>(site1.address(), &NpcMeleeHit<1>::thunk));
			++hooked;
		}
		logger::info("sim: an NPC's engine melee hit on our player suppressed for server-driven NPCs ({} of 2 call sites)", hooked);
		logger::info("sim: the engine's VR melee contact skipped for server-driven actors (ServerMelee)");
	}

	std::uint64_t Hash() { return sk_sim_hash(); }

	void Init()
	{
		cells::Init();
		// A scratch sim: one second of ticks on an empty world. Its hash is the same in every build of this crate
		// (Linux server, this DLL), so the log line doubles as a smoke test that the library runs in the game process.
		SkSim* s = sk_sim_new(1);
		if (!s) {
			logger::error("sim: sk-sim linked but could not create a sim");
			return;
		}
		sk_sim_step(s, sk_sim_tick_hz());
		// (VoiceSpellFireHandler's vtable at SkyrimVR 1.4.15's +0x16F5050: in SE/AE that address is other data, and writing a vfunc
		// there corrupts it at load; RE::VTABLE_VoiceSpellFireHandler is the multi-runtime id once checked; docs/design/flat-players.md)
		if (!g_voiceOrig && REL::Module::IsVR()) {
			REL::Relocation<std::uintptr_t> vt{ REL::Offset(0x16F5050) };
			g_voiceOrig = reinterpret_cast<VoiceHandler_t>(vt.write_vfunc(1, reinterpret_cast<std::uintptr_t>(&VoiceThunk)));
		}
		const auto tick = sk_sim_tick(s);
		const auto h = sk_sim_state_at(s, tick);
		sk_sim_free(s);
		logger::info("sim: sk-sim linked, SIM_HASH {:016x}, {} Hz; self-check tick {} state {:016x}", sk_sim_hash(), sk_sim_tick_hz(), tick, h);
		// [Sim] BakeProbe=1: prove the cell-bake ABI (sk_bake.h) in the game process: start the worker on this install's Data folder, ask for the Sleeping Giant Inn, and
		// log what the worker says (the status is polled in Update). Off by default; the cells message will drive these calls.
		if (GetPrivateProfileIntA("Sim", "BakeProbe", 0, "Data/SKSE/Plugins/ShieldKin.ini") != 0) {
			const auto started = sk_bake_start("Data", "Data/SKSE/Plugins/ShieldKin/bake");
			const auto asked = started >= 0 ? sk_bake_request(kBakeProbeCell) : -1;
			g_bakeProbe = asked == 0;
			logger::info("sim: bake probe: start {}, request {} ({})", started, asked, kBakeProbeCell);
		}
		// the region's collision (the same cache file the server loads): [Sim] CellCache, else $SK_CELL_CACHE, else the
		// catalog under $HOME (Proton maps / to Z:). A different file than the server's only turns prediction off.
		char buf[1024]{};
		GetPrivateProfileStringA("Sim", "CellCache", "", buf, sizeof buf, "Data/SKSE/Plugins/ShieldKin.ini");
		g_cellCache = buf;
		const auto exists = [](const std::string& p) { return !p.empty() && GetFileAttributesA(p.c_str()) != INVALID_FILE_ATTRIBUTES; };
		if (g_cellCache.empty()) {
			// Proton/Wine: WINEHOMEDIR is the Unix home as an NT path (\??\Z:\home\<user>); HOME may not be passed through
			std::vector<std::string> tries;
			char env[512]{};
			if (GetEnvironmentVariableA("SK_CELL_CACHE", env, sizeof env) > 0) {
				tries.push_back(std::string(env) + "\\i-000133C6-col.npz");
			}
			if (GetEnvironmentVariableA("WINEHOMEDIR", env, sizeof env) > 0) {
				std::string h = env;
				if (h.rfind("\\??\\", 0) == 0) {
					h = h.substr(4);
				}
				tries.push_back(h + "\\sk-allq\\catalog\\i-000133C6-col.npz");
			}
			if (GetEnvironmentVariableA("HOME", env, sizeof env) > 0) {
				tries.push_back(std::string("Z:") + env + "\\sk-allq\\catalog\\i-000133C6-col.npz");
			}
			for (const auto& t : tries) {
				if (exists(t)) {
					g_cellCache = t;
					break;
				}
			}
			if (g_cellCache.empty()) {
				std::string all;
				for (const auto& t : tries) {
					all += (all.empty() ? "" : "; ") + t;
				}
				logger::info("sim: region collision: tried {}", all.empty() ? "nothing (no SK_CELL_CACHE, WINEHOMEDIR or HOME)" : all);
			}
		}
		logger::info("sim: region collision {}", g_cellCache.empty() ? "not found: this game follows the server without predicting" : g_cellCache);
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns == kVoiceNs) {
			// what the server decided of a player's shout (events, logged once each; what lasts, the fog off and the stage, comes as the
			// story's commands): `shouted <player> <SHOU> <word>`, `struck <player> <reference> <spell>`, `hit <player> <actor> <stagger> <damage>`
			if (a_event.name == "shouted" || a_event.name == "struck" || a_event.name == "hit") {
				logger::info("voice: server: {} {}", a_event.name, a_event.payload);
			}
			return;
		}
		if (a_event.ns != kNs || !gates::Get().simPredict) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (g_inbox.size() < 8192) {
			g_inbox.push_back(a_event);
		}
	}

	bool Drives(std::uint32_t a_localForm) { return DrivenActor(a_localForm); }

	bool OnPlayerActivate(std::uint32_t a_serverForm, bool a_isActor)
	{
		if (!On() || !g_client || !sk_client_is_driven(g_client, a_serverForm)) {
			return false;
		}
		const bool took = sk_client_activate(g_client, a_serverForm, Now());
		SkClientStats st{};
		sk_client_stats(g_client, &st);
		if (!took && st.connected) {
			// A server-driven NPC: talking is the dialogue's, not the sim's activate (nothing to log). Anything else the sim declines (a lever, a button,
			// a chain the world export now links: gym batch-1105-0445 lever-pull, no activation in the game at all) is the engine's own to run.
			return a_isActor;
		}
		logger::info("sim: our player activated {:08X}: {}", a_serverForm, !took ? "not connected to the server's sim yet" : st.ready ? "predicted" : "sent (following the server)");
		return true;  // a server-driven door either way: the legacy path leaves it alone
	}

	void OnGameLoaded()
	{
		g_skillsKnown = false;  // (the loaded save's levels are the next poll's baseline, not rises)
		g_skillsNext = 0.0;
	}

	void Update()
	{
		PollSkills(Now());  // (PlayerReports: our player's skill-ups, whether or not the sim is on)
		if (!On()) {
			if (g_client) {
				Reset();
			}
			return;
		}
		const auto me = net::MyId();
		const auto joins = net::Joins();
		if (me == 0 || me != g_for || joins != g_forJoin) {
			Reset();
			if (me == 0) {
				std::scoped_lock l(g_lock);
				g_inbox.clear();
				return;
			}
			g_client = sk_client_new(g_cellCache.empty() ? nullptr : g_cellCache.c_str());
			g_for = me;
			g_forJoin = joins;
			g_guard = false;  // (a new connection: the guard sent again if up)
		}
		if (!g_client) {
			return;
		}
		const double now = Now();
		if (!g_helloSent) {
			char buf[64]{};
			const auto n = sk_client_hello(g_client, now, reinterpret_cast<std::uint8_t*>(buf), sizeof buf - 1);
			Send("hello", std::string(buf, std::min<std::size_t>(n, sizeof buf - 1)));
			g_helloSent = true;
		}
		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
		}
		for (const auto& m : in) {
			if (cells::OnEvent(m.name, m.payload)) {
				continue;  // the streamed world's `cells` message (SimCells.cpp)
			}
			sk_client_on_event(g_client, m.name.c_str(), m.payload.c_str(), now);
		}
		// the player's swing sink (re-added: a load gives the player a new graph; an add is a no-op when present)
		if (auto* p = RE::PlayerCharacter::GetSingleton(); p && (!g_sink || now - g_sinkAt > 5.0)) {
			g_sink = p->AddAnimationGraphEventSink(&g_anim) || g_sink;
			g_sinkAt = now;
		}
		for (const auto hand : g_swings) {
			const bool left = hand == 1;
			const auto t = SwingTarget(left);
			if (!t) {
				auto* sp = RE::PlayerCharacter::GetSingleton();
				logger::info("combat: our {} swing: no server-driven actor in reach and in front (at {:.0f},{:.0f} body yaw {:.2f})", left ? "left" : "right", sp ? sp->GetPositionX() : 0.0f, sp ? sp->GetPositionY() : 0.0f, sp ? sp->GetAngleZ() : 0.0f);
			}
			if (t) {
				const auto kind = SwingKind();
				const bool sent = sk_client_attack(g_client, t, kind, left, now);
				++g_attacks;
				logger::info("combat: our {} swing ({}) at {:08X}{}", left ? "left" : "right", kind == 0 ? "light" : kind == 1 ? "power" : kind == 2 ? "bash" : "power bash", t, sent ? "" : ": not sent (no fighter or target in the sim)");
			}
		}
		g_swings.clear();
		// the player's guard: sent on each change of the engine's want-block flag
		if (gates::Get().serverMelee) {
			if (auto* pl = RE::PlayerCharacter::GetSingleton(); pl && !pl->IsDead()) {
				// the engine's want-block flag, or the bots' driver holding the block button (the flag it sets at the end of a frame was
				// dropped by VR's own update before this read it, every frame: melee-guard batch-1118-0456 / -0937, no guard ever sent)
				const bool flag = WantsBlock(pl), held = attack::GuardHeld();
				const bool want = flag || held;
				static bool s_saidDropped = false;
				if (held && !flag && !g_guard && !s_saidDropped) {
					s_saidDropped = true;
					logger::info("combat: the driver holds our guard but the engine's want-block flag is down at the sim's read (blocking {}): the held button counts", pl->IsBlocking());
				}
				if (want == g_guard) {
					g_guardChangedAt = -1.0;
				} else if (g_guardChangedAt < 0.0) {
					g_guardChangedAt = now;
				}
				if (want != g_guard && now - g_guardChangedAt >= 0.08 && (!want || now >= g_guardHoldUntil)) {
					if (sk_client_block(g_client, want, now)) {  // (not yet connected: tried again next frame)
						logger::info("combat: our guard {}", want ? "raised" : "lowered");
						g_guard = want;
					} else {
						static double s_saidNot = -1e9;
						if (now - s_saidNot > 5.0) {
							s_saidNot = now;
							logger::info("combat: our guard {} not sent: the sim client is not connected or has no tick yet (tried again each frame)", want ? "raise" : "drop");
						}
					}
				}
			}
		}
		PublishDriven();
		if (auto* pl = RE::PlayerCharacter::GetSingleton()) {
			g_playerHpFrame = pl->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth);
		}
		TellStreams(now);
		// the player's fighter (`pfighter`): once connected, and on every change (checked each second)
		if (now >= g_nextPFighter) {
			g_nextPFighter = now + 1.0;
			SkClientStats st{};
			if (sk_client_stats(g_client, &st) && st.connected) {
				auto pf = PFighter();
				if (!pf.empty() && pf != g_pfighter) {
					Send("pfighter", pf);
					logger::info("sim: pfighter {}", pf);
					g_pfighter = std::move(pf);
				}
			}
		}
		// the server's health on the actors its combat hit (the local engine's own hit damage undone)
		for (auto it = g_health.begin(); it != g_health.end();) {
			auto* a = RE::TESForm::LookupByID<RE::Actor>(it->first);
			if (!a || a->IsDead()) {
				it = g_health.erase(it);
				continue;
			}
			if (a->Is3DLoaded()) {
				SetHealth(a, (std::max)(it->second, 0.01f));
			}
			++it;
		}
		// this player's own state for NPCs' detection (the server's KeepAnEyeOn): every 2 s, the engine's own values
		if (now >= g_nextPState) {
			g_nextPState = now + 2.0;
			if (auto* p = RE::PlayerCharacter::GetSingleton(); p) {
				const auto* st = p->AsActorState();
				const bool  sneaking = st && st->IsSneaking();
				const bool  running = st && (st->IsRunning() || st->IsSprinting());
				const float sneak = p->AsActorValueOwner()->GetActorValue(RE::ActorValue::kSneak);
				const float weight = p->GetEquippedWeight();
				const auto* race = p->GetRace();
				const auto* base = p->GetActorBase();
				// s=: the 18 skills (actor values 6..23, OneHanded .. Enchanting), until PlayerState v2 carries them
				std::string skills;
				for (int k = 6; k <= 23; ++k) {
					skills += std::format("{}{:.2f}", k == 6 ? "" : ",", p->AsActorValueOwner()->GetActorValue(static_cast<RE::ActorValue>(k)));
				}
				// the facts only this game knows that the server's condition functions read (its dialogue): arrested (the process's
				// IsArrested), the weapon state, the keywords of every active effect's base effect (as
				// MagicTarget::HasMagicEffectWithKeyword visits them: no filter on inactive ones) and of every worn item's base
				// (ExtraContainerChanges::WornHasKeyword)
				const auto* proc = p->GetActorRuntimeData().currentProcess;
				std::set<RE::FormID> ek, wk, me;
				bool                 diseased = false;
				if (auto* mt = p->AsMagicTarget()) {
					// (VR keeps the active effects in a lockless list GetActiveEffectList() does not return: Fight.cpp's VisitActiveEffects)
					mt->VisitActiveEffects([&](RE::ActiveEffect* ae) {
						// GetDisease: a disease spell's effect, not dispelled
						if (ae && ae->spell && ae->spell->GetSpellType() == RE::MagicSystem::SpellType::kDisease &&
							!ae->flags.any(RE::ActiveEffect::Flag::kDispelled)) {
							diseased = true;
						}
						// HasMagicEffect (0x140557380, visitor 0x14055BCB0): every active effect's base effect, no filter
						if (auto* base = ae ? ae->GetBaseObject() : nullptr) {
							me.insert(quests::ToServer(base->GetFormID()));
						}
						const auto* eff = ae ? ae->effect : nullptr;
						if (eff && eff->baseEffect) {
							for (std::uint32_t k = 0; k < eff->baseEffect->numKeywords; ++k) {
								if (const auto* kw = eff->baseEffect->keywords[k]) {
									ek.insert(kw->GetFormID());
								}
							}
						}
						return RE::BSContainer::ForEachResult::kContinue;
					});
				}
				for (auto& [obj, entry] : p->GetInventory()) {
					if (obj && entry.second && entry.second->IsWorn()) {
						if (const auto* kf = obj->As<RE::BGSKeywordForm>()) {
							for (std::uint32_t k = 0; k < kf->numKeywords; ++k) {
								if (const auto* kw = kf->keywords[k]) {
									wk.insert(kw->GetFormID());
								}
							}
						}
					}
				}
				const auto hexList = [](const std::set<RE::FormID>& s) {
					std::string o;
					for (const auto f : s) {
						o += std::format("{}{:X}", o.empty() ? "" : ",", f);
					}
					return o.empty() ? std::string("-") : o;
				};
				// SpellHasKeyword (0x1402EC390): per casting source (Actor+0x1C0: left, right, other, power/shout) the keywords
				// MagicItem::HasKeyword (0x140112320) finds on the selected spell: its own, then each effect's base effect's
				std::string sk;
				for (int src = 0; src < RE::Actor::SlotTypes::kTotal; ++src) {
					std::set<RE::FormID> kws;
					if (const auto* spell = p->GetActorRuntimeData().selectedSpells[src]) {
						for (std::uint32_t k = 0; k < spell->numKeywords; ++k) {
							if (const auto* kw = spell->keywords[k]) {
								kws.insert(kw->GetFormID());
							}
						}
						for (const auto* e : spell->effects) {
							if (e && e->baseEffect) {
								for (std::uint32_t k = 0; k < e->baseEffect->numKeywords; ++k) {
									if (const auto* kw = e->baseEffect->keywords[k]) {
										kws.insert(kw->GetFormID());
									}
								}
							}
						}
					}
					sk += (src ? "/" : "") + hexList(kws);
				}
				// the dialogue's common gates (docs/re/AI.md 9.6): gd= gold (Actor::GetGoldAmount, CanPayCrimeGold's 0x1405EFA10); cg= every
				// faction's bounty (PlayerCharacter GetCrimeGoldValue / violent / non-violent: the vfuncs +0x5D0 / +0x968 / +0x970 the
				// conditions call); hw= a weapon in either hand's equipped entry (middle-high +0x220 / +0x260, IsWeaponOut's FUN_140683850) and
				// a spell selected in the left or right source (+0x1C0 / +0x1C8); dj= +0xD18 days in jail (GetDaysInJail); lc= the current location
				std::string cg;
				if (auto* dh = RE::TESDataHandler::GetSingleton()) {
					for (auto* f : dh->GetFormArray<RE::TESFaction>()) {
						if (!f) {
							continue;
						}
						const auto t = p->GetCrimeGoldValue(f), v = p->GetViolentCrimeGoldValue(f), n = p->GetNonViolentCrimeGoldValue(f);
						if (t || v || n) {
							cg += std::format("{}{:X}:{}:{}:{}", cg.empty() ? "" : ",", quests::ToServer(f->GetFormID()), t, v, n);
						}
					}
				}
				bool weaponInHand = false;
				if (proc && proc->middleHigh) {
					for (auto* e : { proc->middleHigh->leftHand, proc->middleHigh->rightHand }) {
						if (e && e->object && e->object->GetFormType() == RE::FormType::Weapon) {
							weaponInHand = true;
						}
					}
				}
				const auto& rt = p->GetActorRuntimeData();
				const bool  spellSelected = rt.selectedSpells[0] || rt.selectedSpells[1];
				const auto  daysInJail = *reinterpret_cast<const std::uint32_t*>(reinterpret_cast<std::uintptr_t>(p) + 0xD18);
				const auto* loc = p->GetCurrentLocation();
				// mk= the map markers this map shows (GetMapMarkerVisible 0x1402E56A0 reads the reference's ExtraMapMarker data: flags bit 0
				// visible, bit 1 can travel to): every marker the player's list holds whose flags have either, `-` none. Long, so only when
				// it changed and every 20 s (the server keeps the last one)
				std::string mk;
				{
					const auto& markers = REL::Module::IsVR() ? p->GetVRPlayerRuntimeData()->currentMapMarkers : p->GetPlayerRuntimeData().currentMapMarkers;
					std::map<RE::FormID, int> shown;
					for (const auto& h : markers) {
						if (auto ref = h.get()) {
							const auto* x = ref->extraList.GetByType<RE::ExtraMapMarker>();
							if (x && x->mapData) {
								const int f = (x->mapData->flags.any(RE::MapMarkerData::Flag::kVisible) ? 1 : 0) | (x->mapData->flags.any(RE::MapMarkerData::Flag::kCanTravelTo) ? 2 : 0);
								if (f) {
									shown[quests::ToServer(ref->GetFormID())] = f;
								}
							}
						}
					}
					for (const auto& [r, f] : shown) {
						mk += std::format("{}{:X}:{}", mk.empty() ? "" : ",", r, f);
					}
					if (mk.empty()) {
						mk = "-";
					}
				}
				std::string mkKey;
				if (mk != g_lastMarkers || now >= g_nextMarkers) {
					g_lastMarkers = mk;
					g_nextMarkers = now + 20.0;
					mkKey = " mk=" + mk;
				}
				// wx= the sky as GetIsCurrentWeather (0x1402E7F50) and IsPleasant (0x1402E7C00) read it: the current weather (+0x48) and the
				// last (+0x50) with their DATA flags (+0x66F), and the current weather's share (+0x1B8)
				std::string wx = "-";
				if (const auto* sky = RE::Sky::GetSingleton()) {
					const auto wf = [](const RE::TESWeather* w) { return w ? static_cast<int>(w->data.flags.underlying()) : 0; };
					wx = std::format("{:X}:{}:{:X}:{}:{:.3f}", sky->currentWeather ? quests::ToServer(sky->currentWeather->GetFormID()) : 0u, wf(sky->currentWeather),
									 sky->lastWeather ? quests::ToServer(sky->lastWeather->GetFormID()) : 0u, wf(sky->lastWeather), sky->currentWeatherPct);
				}
				Send("pstate", std::format("{} {} {:.2f} {:.2f} {} {:08X} {} s={} ar={} ws={} ek={} wk={} di={} sk={} gd={} cg={} me={} hw={}{} dj={} lc={:X}{} wx={}", sneaking ? 1 : 0, running ? 1 : 0, sneak, weight, p->GetLevel(),
										   race ? race->GetFormID() : 0u, base && base->IsFemale() ? 1 : 0, skills, proc && proc->IsArrested() ? 1 : 0,
										   st ? static_cast<int>(st->GetWeaponState()) : 0, hexList(ek), hexList(wk), diseased ? 1 : 0, sk, p->GetGoldAmount(), cg.empty() ? std::string("-") : cg,
										   hexList(me), weaponInHand ? 1 : 0, spellSelected ? 1 : 0, daysInJail, loc ? quests::ToServer(loc->GetFormID()) : 0u, mkKey, wx));
			}
		}
		sk_client_update(g_client, now);
		std::vector<std::uint8_t> name(64), payload(1 << 16);
		for (int k = 0; k < 64; ++k) {
			const auto r = sk_client_next_outgoing(g_client, name.data(), name.size(), payload.data(), payload.size());
			if (r <= 0) {
				break;
			}
			Send(reinterpret_cast<const char*>(name.data()), reinterpret_cast<const char*>(payload.data()));
		}
		SkEffect e{};
		for (int k = 0; k < 64 && sk_client_next_effect(g_client, &e); ++k) {
			Show(e);
		}
		cells::Update(now, [](std::string_view n, const std::string& p) { Send(n, p); });
		if (g_bakeProbe) {
			std::uint64_t digest = 0;
			const auto status = sk_bake_status(kBakeProbeCell, &digest);
			if (status != SK_BAKE_BUILDING) {
				g_bakeProbe = false;
				logger::info("sim: bake probe: {} is {} (digest {:016x})", kBakeProbeCell, status == SK_BAKE_READY ? "ready" : status == SK_BAKE_UNBUILDABLE ? "unbuildable" : "unknown", digest);
			}
		}
		if (now >= g_nextStats) {
			g_nextStats = now + 15.0;
			SkClientStats st{};
			if (sk_client_stats(g_client, &st) && (st.connected || st.refused)) {
				logger::info("sim: {} SIM_HASH {:016x}, rtt {:.0} ms, relays {}, hash checks {} ({} mismatched), corrections {}; predicted {:.0} s, followed {:.0} s",
					st.refused ? "REFUSED by the server (update the plugin)," : st.ready ? "predicting," : "following the server (this game has no world matching the server's here: not predicting),", sk_sim_hash(), st.rtt_ms,
					st.relays, st.hash_checks, st.hash_mismatches, st.corrections, st.predicting_s, st.following_s);
			}
		}
	}
}
