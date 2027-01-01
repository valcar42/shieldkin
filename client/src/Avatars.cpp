#include "Avatars.h"

#include "Appearance.h"
#include "AssaultRules.h"
#include "Gates.h"
#include "Net.h"

#include "Frame.h"
#include "FurnitureEntry.h"
#include "Tune.h"
#include "Hands.h"
#include "Locomotion.h"
#include "NewRun.h"
#include "Npcs.h"
#include "PuppetSeat.h"
#include "Quests.h"
#include "Replica.h"
#include "SafeMove.h"
#include "SeatRules.h"
#include "Spawns.h"
#include "StatePipe.h"
#include "Unresolved.h"
#include "Utils.h"
#include "Watchdog.h"

#include <array>
#include <atomic>
#include <cstring>
#include <map>
#include <mutex>

namespace shieldkin::avatars
{
	namespace
	{
		// Stand-in body until appearance sync: WEFarmerMale02 (generic, non-unique, no quests).
		constexpr RE::FormID kStandInBase = 0x00106A61;

		// One body per remote player, ever. Transitions are driven by engine events, never timers:
		//   None --Spawn()--> Spawning --loaded event--> Live --unloaded event--> Unloaded
		//   Unloaded --MoveTo(player)--> Spawning (same ref, re-loads) ; any --deleted--> Lost
		// Spawn() is only legal from None or Lost, so a second body for the same id cannot exist.
		enum class State
		{
			kNone,
			kSpawning,
			kLive,
			kUnloaded,
			kLost
		};

		constexpr std::string_view Name(State s)
		{
			constexpr std::string_view names[]{ "none", "spawning", "live", "unloaded", "lost" };
			return names[static_cast<int>(s)];
		}

		struct Body
		{
			RE::NiPointer<RE::TESObjectREFR> ref;
			RE::FormID                       formID{ 0 };
			State                            state{ State::kNone };
			bool                             moving{ false };  // locomotion state last sent to the graph
			RE::NiPoint3                     lastPos, lastStep;  // smoothness metric (visible model)
			double                           jerkSum{ 0.0 };
			std::uint32_t                    jerkFrames{ 0 };
			double                           speedSeenSum{ 0.0 }, speedSetSum{ 0.0 };  // graph Speed the engine kept vs we wrote
			std::uint32_t                    speedFrames{ 0 };
			bool                             away{ false };  // the player is beyond our loaded area: no body until they're near
			std::chrono::steady_clock::time_point placedAt{};  // last Spawn (bodies are remade at most every RemakeGapMs)
			std::chrono::steady_clock::time_point liveAt{};    // when it last went live
			unsigned                              remakes{ 0 };  // remade without staying live for kRemakeCalm (backs the next spawn off)
			// Its owner's seat (SeatRules.h): when it was last activated into it, when it is restrained again, when last taken out of one
			double        seatTry{ -1e9 }, restrainAt{ 0.0 }, leftAt{ -1e9 };
			std::uint32_t seatTries{ 0 }, leaves{ 0 };
			std::uint32_t seatFor{ 0 };  // the seat (local form) its sit order was given for (0: none)
			double        getUpAt{ -1.0 };  // when its get-up out of its owner's seat began (-1: not getting up; SeatRules.h LeaveHow)
			int           seatSit{ 0 };  // its sit state at the last check (the entry's phases are logged as they come, timed from the owner's word)
			// (mq-run round 392, RideSeatRules.h) its owner's seat on MQ101's ride by the server's fact: the slot it is held on (0: none),
			// the body (form) its sitting idle was sent to and whether the graph took it, and the last `ride-seat: avatar` line's time
			int           rideSlot{ 0 };
			RE::FormID    rideIdleFor{ 0 };
			bool          rideSit{ false };
			double        rideLogAt{ -1e9 };
			// (r860, [Experimental] RideOwnHide) culled here while the players ride MQ101's opening apart (`shieldkin.ride own`)
			bool          rideHidden{ false };
		};

		// A body is never moved across the world (MoveTo the player from a cell that isn't loaded, or into one): it's
		// removed and placed again by the player. m7f: Freya's party travelled keep -> Tamriel and the re-home moved
		// Bjorn's body (FF000E0C) 55080 units from the keep in the frame the exterior loaded; her game crashed in Havok
		// (SkyrimVR.exe+0A01346, hkaRagdollInstance). m7g: Bjorn stuck 17,000-35,000 units from the host near Riverwood,
		// his body in the host's game was re-homed to the host (MoveTo) and set back to his far pose (SetPosition) every
		// frame for 13 minutes, until the host's game thread hung. A player further off than the loaded area has no body
		// here (avatars.awayFar, 8000; back at avatars.awayNear, 6000); one in a cell that isn't loaded is remade.
		constexpr auto kRemakeCalm = std::chrono::seconds(30);  // live this long: the back-off starts over
		constexpr auto kLoadSettle = std::chrono::milliseconds(1500);  // after a loading screen, before bodies are touched
		std::chrono::steady_clock::time_point g_loadedAt{};
		std::uint32_t g_remade = 0, g_awayRemoved = 0;  // since the last report

		// Dev switches ([Dev] in ShieldKin.ini, read once) for comparing replica strategies headless.
		struct Tuning
		{
			bool restrain{ true };  // SetRestrained on live bodies
			bool animate{ true };   // drive locomotion graph variables from replica velocity
			bool hands{ true };     // arm IK to the remote controllers
		};

		const Tuning& Tune()
		{
			static const Tuning t = [] {
				constexpr auto ini = "Data/SKSE/Plugins/ShieldKin.ini";
				Tuning         r;
				r.restrain = GetPrivateProfileIntA("Dev", "ReplicaRestrain", 1, ini) != 0;
				r.animate = GetPrivateProfileIntA("Dev", "ReplicaAnimate", 1, ini) != 0;
				r.hands = GetPrivateProfileIntA("Dev", "ReplicaHands", 1, ini) != 0;
				logger::info("avatars: tuning restrain={} animate={} hands={}", r.restrain, r.animate, r.hands);
				return r;
			}();
			return t;
		}

		std::map<std::uint16_t, Body> g_bodies;

		// Every other player's seat as its own game told it (server form; absent: standing). Written on the net thread (OnModEvent),
		// read on the game thread.
		std::mutex                              g_seatLock;
		std::map<std::uint16_t, std::uint32_t> g_told;
		std::map<std::uint16_t, double>        g_toldAt;  // when each player's latest seat word reached us (Secs; the owner's entry start, plus the wire)

		double Secs()
		{
			return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
		}

		std::uint32_t ToldSeat(std::uint16_t a_id)
		{
			std::scoped_lock l(g_seatLock);
			const auto it = g_told.find(a_id);
			return it == g_told.end() ? 0u : it->second;
		}
		double ToldAt(std::uint16_t a_id)
		{
			std::scoped_lock l(g_seatLock);
			const auto it = g_toldAt.find(a_id);
			return it == g_toldAt.end() ? 0.0 : it->second;
		}

		// The engine's own furniture entry (FurnitureEntry.h, docs/re/FURNITURE.md): the marker entered, -1 not started, -2 not on the marker.
		// (r1032) a_server: the seat's form on the server. The one player seat the server seats itself is the set piece's performer (Helgen's
		// block): its marker is the `seatmk` fact of the story's player 00000014. Any other seat is that player's own choice in its own game,
		// whose marker no word carries yet: the engine's pick, as before.
		int EnterFurniture(RE::Actor* a_actor, RE::TESObjectREFR* a_furn, std::uint32_t a_server)
		{
			const int word = puppetseat::MarkerWord(gates::Get().seatMarkerFromServer, quests::SeatMarkersSaid(), statepipe::LedgerValue(sk::net::state::Cls::kSeatMk, 0x14), a_server);
			return furniture::Enter(a_actor, a_furn, word >= 0 ? word : puppetseat::kPick);
		}
		std::map<std::uint16_t, sk::net::Pose> g_lastPose;  // every remote player's newest pose (in our space or not)
		bool                          g_inWorld = false;  // left the main menu at least once

		// A body is only visible if its cell is attached (loaded around the player).
		bool InLoadedArea(RE::TESObjectREFR* a_ref)
		{
			auto* cell = a_ref ? a_ref->GetParentCell() : nullptr;
			return cell && cell->IsAttached();
		}

		void OnLive(RE::TESObjectREFR* a_ref);

		void Transition(std::uint16_t a_id, Body& a_body, State a_to, std::string_view a_why)
		{
			if (a_body.state != a_to) {
				if (a_to == State::kLive) {
					a_body.liveAt = std::chrono::steady_clock::now();
					OnLive(a_body.ref.get());
				}
				logger::info("avatars: #{} {:08X} {} -> {} ({})", a_id, a_body.formID, Name(a_body.state), Name(a_to), a_why);
				a_body.state = a_to;
			}
		}

		// Remote-player bodies are presentation proxies: nothing on them can be taken.
		void MakeProxy(RE::TESObjectREFR* a_ref)
		{
			// No talk, loot, pickpocket or trade - and no "Talk" prompt (BlockActivate alone still shows it).
			a_ref->SetActivationBlocked(true);
			a_ref->extraList.SetExtraFlags(RE::ExtraFlags::Flag::kBlockPlayerActivate, true);
			a_ref->extraList.SetExtraFlags(RE::ExtraFlags::Flag::kBlockActivateText, true);
		}

		// Everything else that makes an avatar a player and not an NPC to the local game: it must not be a stealth-meter observer
		// (ACBS "doesn't affect stealth meter", on a player's own look only: the stand-in is the shared vanilla farmer), must not
		// start fights (unaggressive), and is an ally of the player's faction so followers, guards and allies leave it alone and it is
		// not a hostile for the compass. (Prompts, pickpocket, search and trade are all the activation the proxy flags block.)
		void Harden(RE::TESObjectREFR* a_ref, RE::TESNPC* a_base, bool a_own)
		{
			auto* actor = a_ref ? a_ref->As<RE::Actor>() : nullptr;
			if (!actor || !a_base) {
				return;
			}
			auto* invulnerable = RE::TESForm::LookupByID<RE::BGSPerk>(0x000EB24A);  // InvulnerableActorZeroIncomingDamage
			if (a_own) {
				a_base->actorData.actorBaseFlags.set(RE::ACTOR_BASE_DATA::Flag::kDoesntAffectStealthMeter, RE::ACTOR_BASE_DATA::Flag::kEssential);
				a_base->SetAggressionLevel(RE::ACTOR_AGGRESSION::kUnaggressive);
				if (invulnerable && !a_base->GetPerkIndex(invulnerable)) {
					a_base->AddPerk(invulnerable, 1);  // (on the base too: if the runtime add below doesn't take, this does)
				}
			}
			a_base->voiceType = nullptr;  // no NPC scene or bark can pick a body (own looks too: D6)
			if (invulnerable) {
				actor->AddPerk(invulnerable, 1);
			}
			if (auto* faction = RE::TESForm::LookupByID<RE::TESFaction>(0x0001B1F8)) {  // PlayerFaction
				actor->AddToFaction(faction, 0);
			}
			actor->AsActorValueOwner()->SetActorValue(RE::ActorValue::kAggression, 0.0f);
			logger::info("avatars: hardened {:08X} (own base {}, stealth-meter observer {}, in player faction {}, essential {}, invulnerable perk {}, voice {})", a_ref->GetFormID(), a_own,
				a_base->AffectsStealthMeter(), actor->IsInFaction(RE::TESForm::LookupByID<RE::TESFaction>(0x0001B1F8)), a_base->IsEssential(),
				invulnerable && actor->HasPerk(invulnerable), a_base->voiceType ? "set" : "none");
		}

		// The effect gate (C2): every magic effect aimed at a body is refused in MagicTarget::AddTarget (bodies are Characters, whose
		// vtable has its own copy of the entry). The pass-through list is empty until the beneficial relay (fix 3) exists.
		std::atomic<std::uint32_t> g_refused{ 0 };

		struct AddTargetHook
		{
			static bool thunk(RE::MagicTarget* a_this, RE::MagicTarget::AddTargetData& a_data)
			{
				auto* actor = static_cast<RE::Actor*>(a_this);
				if (actor && IsBody(actor)) {
					const auto n = ++g_refused;
					if (n <= 40) {
						logger::info("avatars: refused effect {} ({:08X}) on body {:08X} from {}", a_data.effect && a_data.effect->baseEffect ? a_data.effect->baseEffect->GetName() : "?",
							a_data.effect && a_data.effect->baseEffect ? a_data.effect->baseEffect->GetFormID() : 0u, actor->GetFormID(),
							a_data.caster ? a_data.caster->GetName() : "nobody");
					}
					return false;
				}
				return func(a_this, a_data);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// A body's inventory is never a source of items (G10, C7): an item that leaves a body's container into the world, or into
		// another container, is deleted (a disarm's dropped weapon, a death drop, a script's RemoveItem to the player's hands).
		struct ContainerSink final : RE::BSTEventSink<RE::TESContainerChangedEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESContainerChangedEvent* a_e, RE::BSTEventSource<RE::TESContainerChangedEvent>*) override
			{
				if (!a_e || a_e->itemCount == 0 || a_e->oldContainer == 0) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* from = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_e->oldContainer);
				if (!from || !IsBody(from)) {
					return RE::BSEventNotifyControl::kContinue;
				}
				if (auto ref = a_e->reference.get(); ref) {
					logger::info("avatars: {:08X} left body {:08X}: deleted", ref->GetFormID(), from->GetFormID());
					ref->Disable();
					ref->SetDelete(true);
				} else if (auto* to = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_e->newContainer); to && !IsBody(to) && a_e->newContainer != 0) {
					logger::info("avatars: {} x{} of {:08X} left body {:08X} into {:08X}: taken back out", a_e->itemCount, a_e->itemCount, a_e->baseObj, from->GetFormID(), a_e->newContainer);
					if (auto* item = RE::TESForm::LookupByID<RE::TESBoundObject>(a_e->baseObj)) {
						to->RemoveItem(item, a_e->itemCount, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		ContainerSink g_containerSink;
		bool          g_gateInstalled = false;

		// The assault gate (AssaultRules.h): the engine's victim's turn and assault alarm never run with a player's body on either side, so a
		// blow on a body is never a crime, a witness's alarm, a bounty or a Story Manager assault in any game (batch-1123-1435: the host's
		// swing on Freya's body made Whiterun's guards arrest the party).
		std::array<std::atomic<std::uint32_t>, 16> g_bodyForms{};
		std::atomic<std::uint64_t>                 g_assaultsKept{ 0 };

		void PublishBodies()
		{
			std::size_t k = 0;
			for (const auto& [id, body] : g_bodies) {
				if (body.ref && k < g_bodyForms.size()) {
					g_bodyForms[k++].store(body.ref->GetFormID());
				}
			}
			for (; k < g_bodyForms.size(); ++k) {
				g_bodyForms[k].store(0);
			}
		}

		std::atomic<std::uint64_t> g_assaultsSeen{ 0 };

		bool Runs(const RE::Actor* a_victim, const RE::Actor* a_attacker, const char* a_what, std::size_t a_site = 0)
		{
			const bool v = a_victim && assault::Contains(g_bodyForms, a_victim->GetFormID());
			const bool x = a_attacker && assault::Contains(g_bodyForms, a_attacker->GetFormID());
			if (assault::Runs(v, x)) {
				// (mq-run round 43: leg 1's host had a violent crime with Riverwood (bounty 40) with no harm or assault line before it, twice;
				// every run of the engine's assault path is named here, by the site that reached it (victim's turn: HandleHit, the task
				// queue, GrabActorEffect; the alarm: the victim's turn x4, SendAssaultAlarm), so the next one says who and how)
				if (g_assaultsSeen.fetch_add(1) < 60) {
					logger::info("avatars: the engine's {} (site {}) runs: '{}' {:08X} struck by '{}' {:08X}", a_what, a_site, a_victim ? a_victim->GetName() : "none",
						a_victim ? a_victim->GetFormID() : 0u, a_attacker ? a_attacker->GetName() : "none", a_attacker ? a_attacker->GetFormID() : 0u);
				}
				return true;
			}
			if (g_assaultsKept.fetch_add(1) < 40) {
				logger::info("avatars: the engine's {} for {:08X} struck by {:08X} not run: a player's body is never an assault's victim or assailant", a_what,
					a_victim ? a_victim->GetFormID() : 0u, a_attacker ? a_attacker->GetFormID() : 0u);
			}
			return false;
		}

		using VictimTurn_t = void (*)(RE::Actor*, RE::Actor*, void*, std::int32_t);
		using Alarm_t = void (*)(RE::Actor*, RE::Actor*, bool, std::int32_t);

		template <std::size_t I>
		struct VictimTurnSite
		{
			static void thunk(RE::Actor* a_victim, RE::Actor* a_attacker, void* a_weapon, std::int32_t a_aggression)
			{
				// (mq-run round 47: 3821f695 leg 1, the host's 'Alvor' struck by 'Clara' again 0.3 s after a sheathe that found nothing
				// drawn, with no melee hit of our driver: which blow it was. The weapon argument as a raw pointer only, never read)
				if (a_attacker && a_attacker->IsPlayerRef() && a_victim && !a_victim->IsHostileToActor(a_attacker)) {
					auto*       st = a_attacker->AsActorState();
					const auto* right = a_attacker->GetEquippedObject(false);
					const auto* left = a_attacker->GetEquippedObject(true);
					// ([Experimental] NoUndrawnAssault, AssaultRules.h AccidentalBlow) nothing drawn, no attack: a bump, not a blow
					auto*       proc = a_attacker->GetActorRuntimeData().currentProcess;
					const float voice = proc ? proc->GetVoiceRecoveryTime() : 0.0f;
					assault::Hit hit;
					hit.site = I;
					hit.attackerIsPlayer = true;
					hit.drawn = st && st->IsWeaponDrawn();
					hit.attackState = st ? static_cast<int>(st->GetAttackState()) : -1;
					hit.victimHostile = false;
					hit.weaponArg = a_weapon != nullptr;
					hit.shouting = voice > 0.0f;
					hit.distance = a_victim->GetPosition().GetDistance(a_attacker->GetPosition());
					if (g_assaultsSeen.load() < 60) logger::info("avatars: victim's turn (site {}) on a non-hostile '{}' by our player: weapon arg {}, aggression {}, drawn {}, right {:08X}, left {:08X}, "
					             "attack state {}, voice recovery {:.1f} s, {:.0f} apart",
						I, a_victim->GetName(), a_weapon ? "set" : "null", a_aggression, hit.drawn, right ? right->GetFormID() : 0u,
						left ? left->GetFormID() : 0u, hit.attackState, voice, hit.distance);
					if (gates::Get().noUndrawnAssault && st && assault::AccidentalBlow(hit)) {
						logger::info("avatars: our player's hit on '{}' {:08X}: a body bump (nothing drawn, no weapon or shout, {:.0f} apart): no assault (NoUndrawnAssault)",
							a_victim->GetName(), a_victim->GetFormID(), hit.distance);
						return;
					}
				}
				if (Runs(a_victim, a_attacker, "victim's turn", I)) {
					func(a_victim, a_attacker, a_weapon, a_aggression);
				}
			}
			static inline VictimTurn_t func = nullptr;
		};

		template <std::size_t I>
		struct AlarmSite
		{
			static void thunk(RE::Actor* a_victim, RE::Actor* a_attacker, bool a_weapon, std::int32_t a_aggression)
			{
				if (Runs(a_victim, a_attacker, "assault alarm", I)) {
					func(a_victim, a_attacker, a_weapon, a_aggression);
				}
			}
			static inline Alarm_t func = nullptr;
		};

		// a call (E8) or a tail jump (E9) at the offset that reaches the function, else left alone (another plugin's hook). SendAssaultAlarm's
		// one call of the alarm core (+0x5E6EA6) was never hooked: "does not reach" in every run since the gate (batch-1124-1455 assault-body-guard,
		// round 33: the host's guards took an assault on Bjorn's body with no victim's-turn call at all, so through this unhooked path). A tail
		// jump to the core is hooked as a jump to the thunk (its arguments are all in registers; the thunk returns to SendAssaultAlarm's caller).
		std::uintptr_t CallAt(std::uintptr_t a_site, std::uintptr_t a_fn, std::uint8_t* a_op = nullptr)
		{
			const auto  at = REL::Relocation<std::uintptr_t>{ REL::Offset(a_site) }.address();
			const auto* code = reinterpret_cast<const std::uint8_t*>(at);
			const auto  op = assault::HookOp(code, at, REL::Relocation<std::uintptr_t>{ REL::Offset(a_fn) }.address());
			if (a_op) {
				*a_op = op;
			}
			return op ? at : 0;
		}

		template <template <std::size_t> class Site, class Fn, std::size_t N, std::size_t... I>
		int HookSites(SKSE::Trampoline& a_tramp, const std::array<std::uintptr_t, N>& a_sites, std::uintptr_t a_fn, std::index_sequence<I...>)
		{
			int n = 0;
			(([&] {
				std::uint8_t op = 0;
				if (const auto at = CallAt(a_sites[I], a_fn, &op)) {
					Site<I>::func = reinterpret_cast<Fn>(op == 0xE9 ? a_tramp.write_branch<5>(at, &Site<I>::thunk) : a_tramp.write_call<5>(at, &Site<I>::thunk));
					++n;
					if (op == 0xE9) {
						logger::info("avatars: the tail jump at +0x{:X} to +0x{:X} hooked", a_sites[I], a_fn);
					}
				} else {
					const auto* b = reinterpret_cast<const std::uint8_t*>(REL::Relocation<std::uintptr_t>{ REL::Offset(a_sites[I]) }.address());
					logger::warn("avatars: the call at +0x{:X} does not reach +0x{:X} here (another plugin's hook?): left alone (bytes {:02X} {:02X} {:02X} {:02X} {:02X} {:02X})",
						a_sites[I], a_fn, b[0], b[1], b[2], b[3], b[4], b[5]);
				}
			}()),
				...);
			return n;
		}

		void InstallGate()
		{
			if (g_gateInstalled) {
				return;
			}
			g_gateInstalled = true;
			REL::Relocation<std::uintptr_t> vtbl{ RE::VTABLE_Character[1] };  // MagicTarget
			AddTargetHook::func = vtbl.write_vfunc(1, AddTargetHook::thunk);
			if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
				src->AddEventSink<RE::TESContainerChangedEvent>(&g_containerSink);
			}
			logger::info("avatars: effect gate and inventory guard installed");
		}

		// Health pinned to full on every live body (the person's health is only ever their own game's).
		void PinHealth()
		{
			static auto next = std::chrono::steady_clock::now();
			if (std::chrono::steady_clock::now() < next) {
				return;
			}
			next = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
			for (auto& [id, body] : g_bodies) {
				auto* actor = body.state == State::kLive && body.ref ? body.ref->As<RE::Actor>() : nullptr;
				auto* av = actor ? actor->AsActorValueOwner() : nullptr;
				if (av && !actor->IsDead()) {
					const float max = av->GetPermanentActorValue(RE::ActorValue::kHealth), now = av->GetActorValue(RE::ActorValue::kHealth);
					if (max > 0.0f && now < max - 0.5f) {
						av->RestoreActorValue(RE::ActorValue::kHealth, max - now);
					}
				}
			}
		}

		// Whether a body still carries the flags MakeProxy set (the engine can rebuild a ref's extra data when its 3D reloads).
		bool HasProxyFlags(RE::TESObjectREFR* a_ref)
		{
			auto* f = a_ref->extraList.GetByType<RE::ExtraFlags>();
			using F = RE::ExtraFlags::Flag;
			return f && f->flags.all(F::kBlockActivate, F::kBlockPlayerActivate, F::kBlockActivateText);
		}

		// What the player's pointers are on: when one is on another player's body, log the prompt the engine would build for it
		// ("Talk <name>" is TESNPC::GetActivateText) and whether the activate rollover is up, and put the proxy flags back if lost.
		// Once a second at most, and only while a body is under a pointer.
		void WatchCrosshair()
		{
			static auto next = std::chrono::steady_clock::now();
			if (std::chrono::steady_clock::now() < next) {
				return;
			}
			const auto* pick = RE::CrosshairPickData::GetSingleton();
			auto*       player = RE::PlayerCharacter::GetSingleton();
			if (!pick || !player) {
				return;
			}
			for (int d = 0; d < 3; ++d) {
				auto ref = pick->target[d].get();
				if (!ref || !IsBody(ref.get())) {
					continue;
				}
				next = std::chrono::steady_clock::now() + std::chrono::seconds(1);
				if (!HasProxyFlags(ref.get())) {
					logger::warn("avatars: crosshair {} on #{} {:08X}: its proxy flags were gone, set again", d, PlayerOf(ref.get()), ref->GetFormID());
					MakeProxy(ref.get());
				}
				RE::BSString text;
				auto*        base = ref->GetBaseObject();
				const bool   has = base && base->GetActivateText(player, text);
				auto*        ui = RE::UI::GetSingleton();
				logger::info("avatars: crosshair {} on #{} {:08X} \"{}\": engine text {}\"{}\", flags {}, rollover {}", d, PlayerOf(ref.get()), ref->GetFormID(),
					ref->GetName(), has ? "" : "(none) ", text.c_str() ? text.c_str() : "", HasProxyFlags(ref.get()) ? "block" : "OPEN",
					ui && ui->IsMenuOpen("WSActivateRollover") ? "UP" : "down");
				return;
			}
		}

		// AI stays on so the body breathes, idles and looks around; restraint stops it walking
		// away from the network pose. (AI off froze it into a dead-eyed statue.)
		void OnLive(RE::TESObjectREFR* a_ref)
		{
			if (auto* actor = a_ref ? a_ref->As<RE::Actor>() : nullptr; actor && Tune().restrain) {
				replica::Silence(actor);
			}
		}

		void Spawn(std::uint16_t a_id, Body& a_body)
		{
			if (a_body.state != State::kNone && a_body.state != State::kLost) {
				return;  // invariant: never a second body for one player
			}
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* own = appearance::BaseFor(a_id);  // their character as they made it, once it's arrived
			auto* base = own ? own : RE::TESForm::LookupByID<RE::TESNPC>(kStandInBase);
			auto  ref = (player && base) ? player->PlaceObjectAtMe(base, true) : RE::NiPointer<RE::TESObjectREFR>{};
			if (!ref) {
				a_body.placedAt = std::chrono::steady_clock::now();  // (a failed placement is retried after the gap, not every frame)
				return;
			}
			MakeProxy(ref.get());
			if (gates::Get().avatarHardening) {
				Harden(ref.get(), base, own != nullptr);
			}
			base->voiceType = nullptr;  // proxies never voice NPC lines; players speak via voice chat (stand-in base only)
			a_body.ref = ref;
			a_body.formID = ref->GetFormID();
			a_body.placedAt = std::chrono::steady_clock::now();
			Transition(a_id, a_body, State::kSpawning, "placed");
		}

		// A removed body stays in the game, deleted, until the engine purges it, and a save made meanwhile holds it as a
		// created reference to its base. A player's own look is a duplicated TESNPC (Appearance.cpp) that no save holds,
		// so in a later load that base id is some other runtime form: m8 (a census at the save): every game held 5-8 of
		// our deleted bodies; m8rl2 Bjorn's load of the checkpoint crashed in BGSLoadFormBuffer on FF000D28, our Freya
		// base in the game that saved, a leveled 'Vampire Fledgling' in the loading one. So 2 s after its removal, once its 3D
		// is gone, a body is marked deleted and gets the vanilla stand-in base back: in a save it's then a deleted farmer, which loads cleanly.
		struct Retired
		{
			RE::NiPointer<RE::TESObjectREFR>      ref;
			std::chrono::steady_clock::time_point at;              // disabled
			bool                                  warned = false;  // its 3D outlived the wait (logged once)
		};
		std::vector<Retired> g_retired;
		std::uint32_t g_rebased = 0;
		std::uint32_t g_deleted = 0;  // removed bodies marked deleted (once their 3D was down)

		void Rebase()
		{
			const auto now = std::chrono::steady_clock::now();
			std::erase_if(g_retired, [&](Retired& r) {
				if (!r.ref) {
					return true;
				}
				const auto ageMs = std::chrono::duration_cast<std::chrono::milliseconds>(now - r.at).count();
				const bool loaded = r.ref->Is3DLoaded();
				if (!ShieldKin::MayDeleteRetired(loaded, ageMs)) {
					if (loaded && ageMs >= 30000 && !r.warned) {  // (the engine never took its 3D down: never deleted while it's in)
						r.warned = true;
						logger::warn("avatars: removed body {:08X} still has its 3D {} s after its disable: disabled again, not deleted while it is",
							r.ref->GetFormID(), ageMs / 1000);
						r.ref->Disable();
					}
					return false;
				}
				if (!r.ref->IsDeleted()) {
					r.ref->SetDelete(true);  // (its 3D is down: nothing in the physics world refers to it any more)
					++g_deleted;
				}
				auto* base = r.ref->GetBaseObject();
				if (base && (base->GetFormID() >> 24) == 0xFF) {
					if (auto* standIn = RE::TESForm::LookupByID<RE::TESBoundObject>(kStandInBase)) {
						r.ref->SetObjectReference(standIn);
						++g_rebased;
					}
				}
				return true;
			});
		}

		// A save holds every created reference, and a body on its owner's look holds that look's base: a TESNPC we duplicated
		// (Appearance.cpp), which no save holds. Round 61 (docs/re/crash-load-over-save.md): the leg-4 checkpoint's three saves each
		// held the other two players' bodies live on such bases (Bjorn's FF000B0B on FF0008CC, Freya's FF000C99 on FF000D88), and
		// loading them over a game where those ids were some other runtime form crashed Bjorn (0629D47, the body's path follower)
		// and Freya (02A5C51, its 3D) in the load. So for the save (kSaveGame, the game thread, before the engine writes a form) a
		// body's base field is the vanilla stand-in, and its own look goes back on the next frame: the save then holds a farmer,
		// which loads cleanly and is taken away after the load (SweepOrphans). A field write only: no engine call during the save.
		struct SavedAs
		{
			RE::NiPointer<RE::TESObjectREFR> ref;
			RE::TESBoundObject*              own = nullptr;  // its base before the save
		};
		std::vector<SavedAs> g_savedAs;
		bool                 g_sweepDue = false;  // a load began: once back in the world, the bodies a save held are looked for (SweepOrphans)

		void PutBackOwnBases(std::string_view a_why)
		{
			if (g_savedAs.empty()) {
				return;
			}
			auto*       standIn = RE::TESForm::LookupByID<RE::TESBoundObject>(kStandInBase);
			std::size_t back = 0;
			for (auto& s : g_savedAs) {
				if (s.ref && standIn && s.ref->data.objectReference == standIn && s.own) {
					s.ref->data.objectReference = s.own;
					++back;
				}
			}
			logger::info("avatars: {} of {} bodies saved as the stand-in have their own look back ({})", back, g_savedAs.size(), a_why);
			g_savedAs.clear();
		}

		// Bodies whose removal waits for their 3D (m9c: Freya's body was placed at 00:41:33.077 and removed 68 ms later,
		// "player left", while the engine's QueuedHead was loading it; Bjorn's game crashed in the head loader).
		struct Pending
		{
			RE::NiPointer<RE::TESObjectREFR>      ref;
			std::chrono::steady_clock::time_point placedAt;
		};
		std::vector<Pending> g_pendingRemoval;

		void Remove(const RE::NiPointer<RE::TESObjectREFR>& a_ref)
		{
			// Disable now (the engine takes its 3D and Havok bodies down at its own safe point); SetDelete only once that's
			// done (Rebase, MayDeleteRetired): both in one frame crashed every game whose character touched the body (gym 1117-0821).
			if (a_ref && !a_ref->IsDeleted() && std::ranges::none_of(g_retired, [&](const Retired& r) { return r.ref == a_ref; })) {
				a_ref->Disable();
				g_retired.push_back({ a_ref, std::chrono::steady_clock::now() });
			}
		}

		void RemovePending()
		{
			const auto now = std::chrono::steady_clock::now();
			std::erase_if(g_pendingRemoval, [&](Pending& p) {
				const auto ageMs = std::chrono::duration_cast<std::chrono::milliseconds>(now - p.placedAt).count();
				if (!ShieldKin::MayRemoveBody(true, p.ref && p.ref->Is3DLoaded(), ageMs)) {
					return false;
				}
				Remove(p.ref);
				return true;
			});
		}

		void Despawn(std::uint16_t a_id, Body& a_body, std::string_view a_why = "player left")
		{
			hands::Clear(a_body.formID);
			locomotion::Clear(a_body.formID);
			if (a_body.ref && !a_body.ref->IsDeleted()) {
				const auto ageMs = std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - a_body.placedAt).count();
				if (ShieldKin::MayRemoveBody(a_body.state == State::kSpawning, a_body.ref->Is3DLoaded(), ageMs)) {
					Remove(a_body.ref);
				} else {
					g_pendingRemoval.push_back({ a_body.ref, a_body.placedAt });  // (removed by RemovePending once its 3D is in)
				}
			}
			Transition(a_id, a_body, State::kLost, a_why);
		}

		class LoadSink final : public RE::BSTEventSink<RE::TESObjectLoadedEvent>
		{
		public:
			RE::BSEventNotifyControl ProcessEvent(const RE::TESObjectLoadedEvent* a_event, RE::BSTEventSource<RE::TESObjectLoadedEvent>*) override
			{
				if (!a_event) {
					return RE::BSEventNotifyControl::kContinue;
				}
				for (auto& [id, body] : g_bodies) {
					if (body.formID == a_event->formID) {
						Transition(id, body, a_event->loaded ? State::kLive : State::kUnloaded, a_event->loaded ? "3D loaded" : "3D unloaded");
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};

		void EnsureSink()
		{
			static bool registered = false;
			if (!registered) {
				if (auto* events = RE::ScriptEventSourceHolder::GetSingleton()) {
					static LoadSink sink;
					events->AddEventSink<RE::TESObjectLoadedEvent>(&sink);
					registered = true;
				}
			}
		}
	}

	namespace
	{
		bool g_hold = false;  // dev: bodies held off (Hold)

		// (r1022, [Experimental] SetPieceP3) The server's word on our own player's seat (Helgen's block), if its engine has not sat it there.
		std::atomic<std::uint32_t> g_ownSeat{ 0 };  // server form (0: none); written on the net thread
		std::atomic<double>        g_ownSeatAt{ 0.0 };
		std::atomic<int>           g_ownSeatTries{ 0 };
		void SeatOwnPlayer(RE::PlayerCharacter* a_player)
		{
			const auto want = g_ownSeat.load();
			if (!want || !a_player) {
				return;
			}
			auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(want));
			if (!ref || !ref->Is3DLoaded()) {
				static double saidAt = 0.0;
				if (unresolved::Due(saidAt, Secs())) {
					unresolved::Ref("seat sit", want, unresolved::kPlaced, "held, our player seated once it is here");
				}
				return;
			}
			const auto  occ = a_player->GetOccupiedFurniture().get();
			const auto* st = a_player->AsActorState();
			const int   sit = st ? static_cast<int>(st->GetSitSleepState()) : 0;
			const auto  dist = a_player->GetPosition().GetDistance(ref->GetPosition());
			if (!seats::SeatOwn(ref->GetFormID(), occ ? occ->GetFormID() : 0u, sit, Secs() - g_ownSeatAt.load(), dist, g_ownSeatTries.load())) {
				return;
			}
			g_ownSeatAt = Secs();
			++g_ownSeatTries;
			// (flat games: Enter has no address there yet and says -1; the script's package on the AI-driven player is their only way on)
			// (coordinator, 25 Dec: r1032 gave furniture::Enter its marker and left this call with two arguments; dev/c467b did not compile.
			// Our own player on the set piece's seat takes the marker the server names for the story's player, as its body does on every
			// other screen: EnterFurniture, SeatMarkerFromServer; with no word, the engine's pick as before.)
			const int marker = EnterFurniture(a_player, ref, want);
			logger::info("set piece: our player to {:08X} by the server's word, try {} ({:.0f} away): {}", want, g_ownSeatTries.load(), dist,
				marker >= 0 ? std::format("marker {}", marker) : std::string("NOT STARTED"));
		}

		// Our own player's seat, told to every game (a fact: the server keeps the latest per player and replays it to a joiner). Told
		// again on every new connection, standing included (a recycled id never inherits an old seat).
		void TellOwnSeat(RE::PlayerCharacter* a_player)
		{
			static std::uint16_t told_to = 0;
			static std::uint32_t told = 0xFFFFFFFFu;
			const auto           me = net::MyId();
			if (!me || !a_player) {
				told_to = 0;
				return;
			}
			const auto  furn = a_player->GetOccupiedFurniture().get();
			const auto* st = a_player->AsActorState();
			const auto  seat = seats::OwnSeat(st ? static_cast<int>(st->GetSitSleepState()) : 0, furn ? quests::ToServer(furn->GetFormID()) : 0u);
			if (me == told_to && seat == told) {
				return;
			}
			told_to = me;
			told = seat;
			sk::net::ModEvent m{ me, sk::net::kBroadcast, std::string(seats::kNs), seat ? "sit" : "stand", seat ? seats::SitPayload(me, seat) : seats::StandPayload(me) };
			net::SendReliable(sk::net::Encode(m));
			logger::info("avatars: our seat told: {}", seat ? std::format("sitting in {:08X}", seat) : std::string("standing"));
		}

		// A body and its owner's seat, each frame it is live (SeatRules.h BodyAct). Returns whether the stream places it this frame.
		bool SeatBody(std::uint16_t a_id, Body& a_body, RE::Actor* a_actor)
		{
			const double now = Secs();
			const auto   wantServer = ToldSeat(a_id);
			auto*        wantRef = wantServer ? RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(wantServer)) : nullptr;
			if (wantRef && (!wantRef->Is3DLoaded() || wantRef->IsDisabled())) {
				wantRef = nullptr;  // (not here: the body stands where the stream puts it)
			}
			const std::uint32_t want = wantRef ? wantRef->GetFormID() : 0u;
			const auto          occ = a_actor->GetOccupiedFurniture().get();
			const std::uint32_t have = occ ? occ->GetFormID() : 0u;
			const auto*         st = a_actor->AsActorState();
			const int           sit = st ? static_cast<int>(st->GetSitSleepState()) : 0;
			const double        dist = wantRef ? a_actor->GetPosition().GetDistance(wantRef->GetPosition()) : 1e9;
			const bool          seated = have != 0 && have == want && (sit == seats::kIsSitting || sit == seats::kIsSleeping);
			// (the order's linked ref and package withdrawn, the body a puppet on DoNothing again)
			const auto unorder = [&] {
				a_actor->extraList.SetLinkedRef(nullptr, nullptr);
				replica::Silence(a_actor, Tune().restrain);
				a_body.seatFor = 0;
			};
			if (seats::Cancel(want, a_body.seatFor, have)) {
				logger::info("avatars: #{}'s body {:08X}: its owner {} before it got to {:08X}: the sit order withdrawn", a_id, a_body.formID,
					wantServer ? std::format("moved to {:08X}", wantServer) : std::string("stood up"), quests::ToServer(a_body.seatFor));
				unorder();
				a_body.restrainAt = 0.0;
			}
			switch (seats::BodyAct(want, have, sit, now - a_body.seatTry, dist)) {
			case seats::Act::kLeave:
				switch (seats::LeaveHow(have == a_body.seatFor, sit, a_body.getUpAt >= 0.0 ? now - a_body.getUpAt : -1.0)) {
				case seats::Exit::kGetUp:
					{
						// its owner's exit started (the "stand" is said at sit state 4): the same exit here, now, by the engine's get-up
						const auto told = ToldAt(a_id);
						logger::info("avatars: #{}'s body {:08X} gets up out of {:08X} {:.2f} s after its owner's word (sit state {})", a_id, a_body.formID,
							quests::ToServer(have), told > 0.0 ? now - told : -1.0, sit);
						a_body.getUpAt = now;
						a_body.restrainAt = 0.0;
						replica::RunOn(a_actor, "SetRestrained 0");
						a_actor->InitiateGetUpPackage();
					}
					break;
				case seats::Exit::kWait:
					break;
				case seats::Exit::kQuick:
					if (now - a_body.leftAt <= 0.5) {
						break;
					}
					if (a_body.getUpAt >= 0.0) {
						logger::info("avatars: #{}'s body {:08X} still in {:08X} {:.1f} s into its get-up (sit state {}): taken out", a_id, a_body.formID,
							quests::ToServer(have), now - a_body.getUpAt, sit);
						a_body.getUpAt = -1.0;
					}
					a_body.leftAt = now;
					++a_body.leaves;
					if (a_body.leaves <= 6 || a_body.leaves % 20 == 0) {
						logger::info("avatars: #{}'s body {:08X} is in furniture {:08X} (sit state {}), its owner {}: taken out ({} time(s))", a_id, a_body.formID,
							quests::ToServer(have), sit, wantServer ? std::format("sits in {:08X}", wantServer) : std::string("stands"), a_body.leaves);
					}
					a_actor->StopInteractingQuick(false);
					unorder();  // (a puppet again: restrained on DoNothing, whatever package took the seat)
					a_body.restrainAt = 0.0;
					break;
				}
				break;
			case seats::Act::kTake:
				{
					// The body goes straight into its owner's seat by the engine's own entry (EnterFurniture), in this frame: an activation never
					// seats it (TESFurniture::Activate is the player's only), and a sit package waits for the body's next AI pass (~4.4 s). Its
					// AI stays DoNothing; unrestrained until it sits (restrained, the approach and entry do not move it: Npcs.cpp).
					++a_body.seatTries;
					a_body.getUpAt = -1.0;  // (its owner sat again while the body was getting up: in afresh)
					a_body.restrainAt = now + seats::kOnTheWay;
					a_body.seatTry = now;
					locomotion::Clear(a_body.formID);
					// (at the seat's front first: the entry animation left, not a walk from where it trailed its owner)
					const auto fp = wantRef->GetPosition();
					const auto bp = a_actor->GetPosition();
					const auto entry = seats::EntryPoint({ fp.x, fp.y, fp.z }, wantRef->GetAngleZ());
					if (seats::MoveToEntry({ bp.x, bp.y, bp.z }, entry, have)) {
						a_actor->SetPosition(RE::NiPoint3{ static_cast<float>(entry.x), static_cast<float>(entry.y), static_cast<float>(entry.z) }, true);
					}
					replica::RunOn(a_actor, "SetRestrained 0");
					if (have != 0) {
						a_actor->StopInteractingQuick(false);  // (held standing, or "on the way" for good: out first, then in afresh)
					}
					const int  marker = EnterFurniture(a_actor, wantRef, wantServer);
					auto*      pkg = marker == -1 ? RE::TESForm::LookupByID<RE::TESPackage>(seats::kSitPackage) : nullptr;
					const auto told = ToldAt(a_id);
					if (a_body.seatTries <= 6 || a_body.seatTries % 10 == 0) {
						logger::info("avatars: #{}'s body {:08X} to its owner's seat {:08X}, order {} {:.2f} s after its owner's word ({:.0f} away, holding {:08X}, sit state {}): {}", a_id,
							a_body.formID, wantServer, a_body.seatTries, told > 0.0 ? now - told : -1.0, dist, quests::ToServer(have), sit,
							marker >= 0  ? std::format("entered, marker {}", marker) :
							marker == -2 ? std::string("entry started, not yet on the marker") :
							pkg          ? std::format("no direct entry, the sit package {:08X}", seats::kSitPackage) :
							               std::string("no direct entry, the sit package NOT FOUND"));
					}
					if (pkg) {
						// (the fallback: the vanilla sit-in-the-linked-ref package, SeatRules.h kSitPackage, picked up at the body's next AI pass)
						a_actor->extraList.SetLinkedRef(wantRef, nullptr);
						a_actor->PutCreatedPackage(pkg, true, false, have != 0);
					}
					a_body.seatFor = want;
				}
				break;
			default:
				break;
			}
			if (a_body.getUpAt >= 0.0 && have == 0) {
				// out of the seat by its get-up: a puppet again (restrained on DoNothing, placed by the stream)
				logger::info("avatars: #{}'s body {:08X} out of its seat {:.2f} s after its get-up began", a_id, a_body.formID, now - a_body.getUpAt);
				a_body.getUpAt = -1.0;
				unorder();
				a_body.restrainAt = 0.0;
			}
			if (sit != a_body.seatSit) {
				// (each phase of the body's entry and exit, timed from its owner's latest word: the lag the tenet counts)
				if (a_body.seatFor != 0 || want != 0 || have != 0) {
					const auto told = ToldAt(a_id);
					logger::info("avatars: #{}'s body {:08X} sit state {} -> {} ({:.2f} s after its owner's word, holding {:08X}, its owner {})", a_id, a_body.formID,
						a_body.seatSit, sit, told > 0.0 ? now - told : -1.0, quests::ToServer(have),
						wantServer ? std::format("in {:08X}", wantServer) : std::string("standing"));
				}
				a_body.seatSit = sit;
			}
			if (want == 0 || seated) {
				a_body.seatTries = 0;
			}
			if (a_body.restrainAt > 0.0 && seats::RestrainNow(seated, now - a_body.seatTry)) {
				a_body.restrainAt = 0.0;
				if (Tune().restrain) {
					replica::RunOn(a_actor, "SetRestrained 1");
				}
				if (!seated) {
					logger::info("avatars: #{}'s body {:08X} not seated {:.0f} s after its order (holding {:08X}, sit state {}, package {:08X}, linked ref {:08X}, {:.0f} away): restrained, ordered again", a_id,
						a_body.formID, now - a_body.seatTry, quests::ToServer(have), sit, a_actor->GetCurrentPackage() ? a_actor->GetCurrentPackage()->GetFormID() : 0u,
						a_actor->extraList.GetLinkedRef(nullptr) ? a_actor->extraList.GetLinkedRef(nullptr)->GetFormID() : 0u, dist);
				}
			}
			return a_body.getUpAt < 0.0 && seats::Driven(want, have, now - a_body.seatTry);  // (not placed while it gets up)
		}

		// No NPC of this game keeps a package aimed at another player's body. A body is a presentation proxy (a
		// runtime FF actor of a borrowed base, restrained on DoNothing, warped every frame, remade whenever it strands);
		// the engine's own reactions treat it as just another NPC in the cell and aim a package at it: a talk between two
		// NPCs, a trespass or theft warning, a greeting. m7m: in Bjorn's game Sigrid (00013483), on her sleep package
		// 0001CB15 in Alvor's house, ran a runtime package FF000BC4 (Pursue / Follow procedure) aimed at Freya's body
		// FF000D81 and the game crashed in its procedure tree (SkyrimVR.exe+040A25E, call [r8+8]). Of the routes (a
		// faction, an actor-value, the high process's lists, re-aiming at the real player), this is the narrowest: it
		// touches only an NPC whose current package's target IS one of our bodies, and only by handing that NPC back to
		// its own packages (EvaluatePackage with reset: the same call that hands a released replica back), so nothing
		// about the bodies changes (they render, collide, breathe), and quest/scene packages (aimed at alias refs, never
		// at an FF body) are never touched. Checked 4 times a second; each case logged with the package's type. (Not
		// re-aimed at our own player: the person behind the body is in another game, and an NPC walking up to us
		// instead would be a story event of its own.) avatars.keepOff 0: off.
		// (mq-run round 392, [Experimental] RideSeatFromServer; RideSeatRules.h BodySeated) A live body on MQ101's ride: while the server's
		// `ride` fact names its owner a slot, the body is placed at the server's cart + that slot's row of `shieldkin.ride seats` (the same
		// pose its owner's game holds its own player at), not at its owner's streamed root. Returns the sample to drive it with: a_in
		// with the seat's root and no velocity, or a_in untouched. The seated look: a cart is no furniture (SeatBody seats bodies only by
		// activating one), so the cart's own sitting idle is sent to the body's graph once per body and seat (`IdleCartPrisonerCIdle`,
		// the event of the idle the story plays on the player; whether a body's graph takes it is the line's `sit`), and
		// `IdleCartExitInstant` when the seat ends. One `ride-seat: avatar` line a second. Nothing is kept but the Body's own fields.
		sk::net::Sampled RideBody(std::uint16_t a_id, Body& a_body, RE::Actor* a_actor, const sk::net::Sampled& a_in)
		{
			namespace rs = rideseat;
			npcs::RideSeatView v;
			const bool         gate = gates::Get().rideSeatFromServer;
			const bool         row = gate && npcs::RideSeatOf(a_id, v);
			if (!rs::BodySeated(gate, row, row && v.ride.server)) {
				if (a_body.rideSlot != 0) {
					if (a_body.rideIdleFor == a_body.formID && a_body.rideSit) {
						a_actor->NotifyAnimationGraph("IdleCartExitInstant");
					}
					logger::info("ride-seat: avatar #{} off slot {} ({}): its body follows its owner's root again", a_id, a_body.rideSlot,
						row ? "no pose from the server" : "the server's fact or row ended");
					a_body.rideSlot = 0;
					a_body.rideIdleFor = 0;
					a_body.rideSit = false;
				}
				return a_in;
			}
			if (a_body.rideSlot != v.slot || a_body.rideIdleFor != a_body.formID) {
				a_body.rideSlot = v.slot;
				a_body.rideIdleFor = a_body.formID;
				a_body.rideSit = a_actor->NotifyAnimationGraph("IdleCartPrisonerCIdle");
				logger::info("ride-seat: avatar #{} on slot {} of cart {:08X}: seat ({:.0f},{:.0f},{:.0f}) facing {:.0f}; sitting idle {}", a_id, v.slot, v.row.cart,
					v.row.at.x, v.row.at.y, v.row.at.z, v.row.faceDeg, a_body.rideSit ? "taken" : "not taken (it stands at its seat)");
			}
			sk::net::Sampled out = a_in;
			out.pose.rootPos = { v.pose.at.x, v.pose.at.y, v.pose.at.z };
			out.pose.rootYaw = v.pose.yaw;
			out.velocity = {};
			if (const double now = Secs(); now - a_body.rideLogAt >= 1.0) {
				a_body.rideLogAt = now;
				const auto& r = a_in.pose.rootPos;
				const float rootOff = rs::Flat({ r.x, r.y, r.z }, v.pose.at);
				logger::info("ride-seat: avatar #{} slot {} cart {:08X} placed ({:.0f},{:.0f},{:.0f}) yaw {:.2f} root ({:.0f},{:.0f},{:.0f}) rootoff {:.0f} sit {}{}", a_id, v.slot,
					v.row.cart, v.pose.at.x, v.pose.at.y, v.pose.at.z, v.pose.yaw, r.x, r.y, r.z, rootOff, a_body.rideSit ? 1 : 0, rs::Left(rootOff) ? " LEFT" : "");
			}
			return out;
		}

		void KeepOffBodies()
		{
			static auto next = std::chrono::steady_clock::now();
			static std::uint32_t logged = 0;
			const auto now = std::chrono::steady_clock::now();
			if (now < next || g_bodies.empty() || tune::Get("avatars.keepOff", 1.0f) == 0.0f) {
				return;
			}
			next = now + std::chrono::milliseconds(250);
			auto* lists = RE::ProcessLists::GetSingleton();
			if (!lists) {
				return;
			}
			std::vector<RE::Actor*> aimed;
			for (auto& h : lists->highActorHandles) {
				auto  ap = h.get();
				auto* a = ap.get();
				if (!a || IsBody(a) || a->IsPlayerRef()) {
					continue;
				}
				auto* proc = a->GetActorRuntimeData().currentProcess;
				if (!proc) {
					continue;
				}
				const auto target = proc->currentPackage.target.get();
				if (!target || !IsBody(target.get())) {
					continue;
				}
				auto* pkg = proc->currentPackage.package;
				if (logged++ < 40) {
					logger::info("avatars: {} ({:08X}) had package {:08X} (type {}) aimed at a player's body {:08X}: handed back to its own packages",
						a->GetName(), a->GetFormID(), pkg ? pkg->GetFormID() : 0, pkg ? static_cast<int>(pkg->packData.packType.get()) : -1, target->GetFormID());
				}
				aimed.push_back(a);
			}
			// (r904, [Experimental] AimedNoLocalAi; CLAUDE.md's hard rule) in a co-op session the re-evaluation would put the NPC on its own
			// package (this game's engine choosing it): it gets DoNothing instead (no target, so no body is aimed at; the puppet path and
			// HoldUnspoken keep it). Out of a session, or with the key 0, its own packages as before.
			const bool held = gates::Get().aimedNoLocalAi && !puppet::MayReleaseToLocalAi(gates::Get().noLocalAi, npcs::InSession());
			for (auto* a : aimed) {  // (after the walk: a re-evaluation can change the lists)
				if (held) {
					replica::Silence(a, false);
				} else {
					const replica::OwnEvaluate own;  // (r913: ours, so the mind guards pass it)
					a->EvaluatePackage(true, true);
				}
			}
		}
	}

	// Every runtime-made (FF) actor in this game, ours marked: what a save made now would hold (checkpoints must hold
	// none of ours: a load of our stand-ins crashed the head loader, m7e; tools/re/ess_scan.py reads a save's side).
	void Census(std::string_view a_why)
	{
		std::vector<std::string> lines;
		std::size_t              ours = 0, total = 0;
		{
			const auto& [map, lock] = RE::TESForm::GetAllForms();
			RE::BSReadLockGuard guard{ lock };
			for (auto& [id, form] : *map) {
				auto* ref = form && (id >> 24) == 0xFF ? form->As<RE::TESObjectREFR>() : nullptr;
				auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
				if (!actor) {
					continue;
				}
				++total;
				const bool mine = IsBody(ref) || spawns::IsNetworked(ref);
				ours += mine && !ref->IsDeleted();
				auto* base = ref->GetBaseObject();
				if (lines.size() < 80) {
					lines.push_back(std::format("{:08X} {} (base {:08X}){}{}{}", id, ref->GetName(), base ? base->GetFormID() : 0, mine ? " OURS" : "",
						ref->IsDisabled() ? " disabled" : "", ref->IsDeleted() ? " deleted" : ""));
				}
			}
		}
		logger::info("avatars: census ({}): {} runtime actors, {} of ours not deleted; {} removed bodies deleted and {} given the stand-in base back so far, {} waiting for their 3D to go",
			a_why, total, ours, g_deleted, g_rebased, g_retired.size());
		for (auto& l : lines) {
			logger::info("avatars: census:   {}", l);
		}
	}

	void OnPreLoad()
	{
		// (docs/re/crash-load-deleted-actor.md: Bjorn's game crashed twice ~1 s into leg 4's `load ck_gym`, the engine updating an actor
		// already deleted (formID 0, kDeleted) mid-load; our bodies and the removals waiting for their 3D were the candidates held across it)
		static const bool release = GetPrivateProfileIntA("Experimental", "PreLoadRelease", 1, "Data/SKSE/Plugins/ShieldKin.ini") != 0;
		for (const auto& [id, body] : g_bodies) {
			const auto* ref = body.ref.get();
			logger::info("avatars: a save loads: #{} body {:08X} (ref formID {:08X}, deleted {}, 3D {}, state {})", id, body.formID, ref ? ref->GetFormID() : 0u,
				ref ? ref->IsDeleted() : false, ref ? ref->Is3DLoaded() : false, Name(body.state));
		}
		logger::info("avatars: a save loads: {} bodies, {} removals waiting for 3D, {} removed bodies waiting to be deleted; {}", g_bodies.size(),
			g_pendingRemoval.size(), g_retired.size(), release ? "let go before the load (PreLoadRelease)" : "kept (PreLoadRelease=0)");
		PutBackOwnBases("a load began before the next frame");
		if (!release) {
			return;
		}
		for (const auto& [id, body] : g_bodies) {
			hands::Clear(body.formID);
			locomotion::Clear(body.formID);
		}
		g_bodies.clear();
		g_pendingRemoval.clear();
		// (round 61: the removed bodies' strong references too. The load reverts every created reference; one we still hold is kept
		// alive past it, and Rebase would write into it after the load)
		g_retired.clear();
		g_sweepDue = true;
		PublishBodies();
	}

	void OnSave()
	{
		static const bool on = GetPrivateProfileIntA("Experimental", "SaveBodiesAsStandIn", 1, "Data/SKSE/Plugins/ShieldKin.ini") != 0;
		auto*             standIn = RE::TESForm::LookupByID<RE::TESBoundObject>(kStandInBase);
		std::vector<RE::NiPointer<RE::TESObjectREFR>> refs;
		const auto add = [&](const RE::NiPointer<RE::TESObjectREFR>& r) {
			if (r && std::ranges::find(refs, r) == refs.end()) {
				refs.push_back(r);
			}
		};
		for (const auto& [id, body] : g_bodies) {
			add(body.ref);
		}
		for (const auto& r : g_retired) {
			add(r.ref);
		}
		for (const auto& p : g_pendingRemoval) {
			add(p.ref);
		}
		PutBackOwnBases("a second save before a frame");
		std::size_t own = 0;
		for (const auto& r : refs) {
			auto* base = r->data.objectReference;
			if (!base || (base->GetFormID() >> 24) != 0xFF) {
				continue;  // (the stand-in already, or a deleted body rebased)
			}
			++own;
			if (on && standIn) {
				g_savedAs.push_back({ r, base });
				r->data.objectReference = standIn;
			}
		}
		logger::info("avatars: a save (thread {}): {} bodies of ours in the world, {} on their owner's look (a base no save holds): {}", GetCurrentThreadId(),
			refs.size(), own, own == 0 ? "nothing to do" : (on && standIn) ? "saved as the stand-in 00106A61, their own look back on the next frame (SaveBodiesAsStandIn)" :
			"saved on their own look (SaveBodiesAsStandIn=0: a load of this save over another game can crash)");
	}

	void SweepOrphans()
	{
		// After a load: a body the save holds (a stand-in farmer, SaveBodiesAsStandIn) is no player's here: it is taken away as a removed
		// body is (disabled now, deleted once its 3D is down). Only created actors (FF) on the stand-in base, never deleted, never ours.
		static const bool on = GetPrivateProfileIntA("Experimental", "LoadSweepBodies", 1, "Data/SKSE/Plugins/ShieldKin.ini") != 0;
		if (!g_sweepDue) {
			return;
		}
		g_sweepDue = false;
		std::vector<RE::NiPointer<RE::TESObjectREFR>> found;
		std::size_t                                   farmers = 0;  // the stand-in's base, created, without our flags: not ours, left
		{
			const auto& [map, lock] = RE::TESForm::GetAllForms();
			RE::BSReadLockGuard guard{ lock };
			for (auto& [id, form] : *map) {
				auto* ref = form && (id >> 24) == 0xFF ? form->As<RE::TESObjectREFR>() : nullptr;
				auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
				auto* base = actor ? actor->data.objectReference : nullptr;
				if (actor && base && base->GetFormID() == kStandInBase && !actor->IsDeleted() && !actor->IsDisabled() && !IsBody(actor)) {
					// (our proxy flags, which the save keeps, tell a body from a world encounter's farmer of the same base)
					if (HasProxyFlags(actor)) {
						found.emplace_back(actor);
					} else {
						++farmers;
					}
				}
			}
		}
		for (auto& r : found) {
			logger::info("avatars: after the load, {:08X} is a body a save held (the stand-in, no player's here): {}", r->GetFormID(),
				on ? "taken away" : "left (LoadSweepBodies=0)");
			if (on) {
				Remove(r);
			}
		}
		logger::info("avatars: after the load: {} bodies a save held found{}; {} created actors of the stand-in's base without our flags left alone", found.size(),
			on ? "" : " (LoadSweepBodies=0: left)", farmers);
	}

	void Hold(bool a_on)
	{
		g_hold = a_on;
		if (a_on) {
			RemoveAll();
			Census("bodies off");
		}
	}

	void Update(const std::vector<sk::net::Sampled>& a_remote)
	{
		PutBackOwnBases("the frame after the save");
		RemovePending();
		Rebase();
		if (g_hold) {
			return;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!player || !player->GetParentCell() || !player->Is3DLoaded()) {
			return;  // main menu: nothing to attach bodies to
		}
		if (!g_inWorld) {
			return;  // still in the main menu scene (incl. calibration): bodies placed now are stranded
		}
		if (auto* ui = RE::UI::GetSingleton(); ui && (ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME))) {
			g_loadedAt = std::chrono::steady_clock::now();
			return;  // cell transition
		}
		if (std::chrono::steady_clock::now() - g_loadedAt < kLoadSettle) {
			return;  // just loaded: the cells around are still attaching
		}
		EnsureSink();
		SweepOrphans();
		PublishBodies();
		TellOwnSeat(player);
		SeatOwnPlayer(player);
		if (gates::Get().avatarHardening) {
			InstallGate();
			PinHealth();
		}
		WatchCrosshair();

		std::map<std::uint16_t, bool> seen;
		for (const auto& sampled : a_remote) {
			g_lastPose[sampled.pose.playerId] = sampled.pose;
			const auto& p = sampled.pose;
			seen[p.playerId] = true;
			Body& body = g_bodies[p.playerId];
			if (body.ref && body.ref->IsDeleted() && body.state != State::kLost) {
				Transition(p.playerId, body, State::kLost, "engine deleted the ref");
			}
			// Their character changed: remade with the new look below, but only once the body's 3D is in:
			// deleting one the engine is still loading crashed its head loader (m6ak).
			if (body.state != State::kNone && body.state != State::kLost && body.state != State::kSpawning && appearance::TakeChanged(p.playerId)) {
				Despawn(p.playerId, body);
			}
			if (body.state == State::kSpawning && body.ref && body.ref->Is3DLoaded()) {
				Transition(p.playerId, body, State::kLive, "3D present");  // event may predate our sink
			}
			const auto now = std::chrono::steady_clock::now();
			if (body.state == State::kLive && body.remakes && now - body.liveAt > kRemakeCalm) {
				body.remakes = 0;  // it stayed: whatever stranded it is over
			}
			if (tune::Get("avatars.away", 1.0f) != 0.0f) {
				const float d = RE::NiPoint3{ p.rootPos.x, p.rootPos.y, p.rootPos.z }.GetDistance(player->GetPosition());
				// Their pose is in their space: another worldspace or interior (0: not reported) has no body here, however near
				// its coordinates are (a pose from another space put bodies 17-30 km off, m7h).
				const bool sameSpace = !p.space || p.space == replica::SpaceOf(player);
				const bool beyond = !ShieldKin::BodyWanted(sameSpace, d, body.away, tune::Get("avatars.awayNear", 6000.0f), tune::Get("avatars.awayFar", 8000.0f));
				const bool  settled = body.state != State::kSpawning || now - body.placedAt > std::chrono::seconds(5);  // (a body still loading is never deleted: m6ak)
				if (beyond) {
					if (!body.away) {
						if (sameSpace) {
							logger::info("avatars: #{} is {:.0f} away, beyond our loaded area: no body until they're near", p.playerId, d);
						} else {
							logger::info("avatars: #{} is in {:08X}, we're in {:08X}: no body until they're in our space", p.playerId, p.space, replica::SpaceOf(player));
						}
						body.away = true;
					}
					if (body.state != State::kNone && body.state != State::kLost && settled) {
						Despawn(p.playerId, body, sameSpace ? "player far away" : "player in another space");
						++g_awayRemoved;
					}
					continue;  // (never placed, moved or driven out there)
				}
				if (body.away) {
					logger::info("avatars: #{} is near again ({:.0f}, in our space): placing a body", p.playerId, d);
					body.away = false;
				}
				const bool stranded = (body.state == State::kSpawning || body.state == State::kLive) && body.ref && !InLoadedArea(body.ref.get());
				if ((stranded && settled) || body.state == State::kUnloaded) {
					Despawn(p.playerId, body, stranded ? "in a cell that isn't loaded: remade by the player" : "3D unloaded: remade by the player");
					++g_remade;
					++body.remakes;
				}
				// (one body per player; a remade one waits 2 s, 4 s, ... up to 30 s while it keeps stranding)
				const auto gap = std::chrono::milliseconds(ShieldKin::RemakeGapMs(body.remakes));
				if ((body.state == State::kNone || body.state == State::kLost) && now - body.placedAt >= gap) {
					Spawn(p.playerId, body);
				}
			} else {  // the old way (avatars.away 0): moved to the player
				if ((body.state == State::kSpawning || body.state == State::kLive) && body.ref && !InLoadedArea(body.ref.get()) &&
					safemove::To(body.ref.get(), player, "a player's body")) {  // stranded in a cell that isn't loaded (e.g. placed before a coc)
					Transition(p.playerId, body, State::kSpawning, "re-homed to player's area");
					++g_remade;
				}
				switch (body.state) {
				case State::kNone:
				case State::kLost:
					Spawn(p.playerId, body);
					break;
				case State::kUnloaded:
					if (safemove::To(body.ref.get(), player, "a player's body")) {  // same ref: bring it back into the loaded area
						Transition(p.playerId, body, State::kSpawning, "moved back to player");
					}
					break;
				default:
					break;
				}
			}
			if (body.ref && (body.state == State::kSpawning || body.state == State::kLive)) {
				if (auto* actor = body.ref->As<RE::Actor>()) {
					if (body.state == State::kLive) {
						// What the graph ran with last frame (after the engine's own updates), before we write.
						float seen = 0.0f;
						actor->GetGraphVariableFloat("Speed", seen);
						if (SeatBody(p.playerId, body, actor)) {
							replica::Drive(actor, body.moving, RideBody(p.playerId, body, actor, sampled), Tune().animate);
						}
						float set = 0.0f;
						actor->GetGraphVariableFloat("Speed", set);
						body.speedSeenSum += seen;
						body.speedSetSum += set;
						++body.speedFrames;
						// Jerk: how much this frame's movement differs from the last frame's, on the
						// visible model. Smooth motion at a steady speed gives ~0; stutter shows directly.
						auto* model = actor->Get3D();
						const auto pos = model ? model->world.translate : actor->GetPosition();
						const auto step = pos - body.lastPos;
						if (body.jerkFrames++ > 0) {
							body.jerkSum += (step - body.lastStep).Length();
						}
						body.lastStep = step;
						body.lastPos = pos;
						replica::LookWithHmd(actor, p);
						// No hand data (bots, flat players: both hands exactly at the origin, which tracked
						// controllers never report): keep the engine's own arm animation. Solving towards
						// the origin would point both arms at the feet and contort them.
						const auto zero = [](const sk::net::Vec3& v) { return v.x == 0.0f && v.y == 0.0f && v.z == 0.0f; };
						if (zero(p.left.pos) && zero(p.right.pos)) {
							hands::Clear(body.formID);
						} else if (Tune().hands) {
							constexpr float kMetre = 70.0f;
							const auto      root = actor->GetPosition();
							auto            world = [&](const sk::net::Vec3& l) {
								const auto w = sk::net::ToWorld({ l.x * kMetre, l.y * kMetre, l.z * kMetre }, p.rootYaw);
								return RE::NiPoint3{ root.x + w.x, root.y + w.y, root.z + w.z };
							};
							hands::SetTargets(body.formID, world(p.left.pos), world(p.right.pos), p.fingers);
							hands::Track(actor);
							if (tune::Get("hands.mode", 2.0f) == 1.0f) {
								hands::ApplyNow(actor);
							}
						}
					} else {
						actor->SetPosition(RE::NiPoint3{ p.rootPos.x, p.rootPos.y, p.rootPos.z }, true);  // pre-load placement
					}
				}
			}
		}
		KeepOffBodies();
		static auto nextReport = std::chrono::steady_clock::now() + std::chrono::seconds(5);
		if (std::chrono::steady_clock::now() >= nextReport) {
			nextReport += std::chrono::seconds(5);
			std::string note = std::format("{} remade, {} removed as far in the last 5 s;", g_remade, g_awayRemoved);
			if (g_remade || g_awayRemoved) {
				logger::info("avatars: {} bodies remade by the player, {} removed (player far away) in 5 s", g_remade, g_awayRemoved);
			}
			g_remade = g_awayRemoved = 0;
			for (auto& [id, body] : g_bodies) {
				auto* ref = body.ref.get();
				note += std::format(" #{} {:08X} {}{} dist {:.0f};", id, body.formID, Name(body.state), body.away ? " (away)" : "",
					ref ? ref->GetPosition().GetDistance(player->GetPosition()) : -1.0f);
			}
			watchdog::Note("avatars", note);
			for (auto& [id, body] : g_bodies) {
				auto* ref = body.ref.get();
				auto* cell = ref ? ref->GetParentCell() : nullptr;
				float gspeed = -1.0f;
				if (auto* actor = ref ? ref->As<RE::Actor>() : nullptr) {
					actor->GetGraphVariableFloat("Speed", gspeed);
				}
				const double n = (std::max)(1u, body.speedFrames);
				const auto [hookCalls, hookWrites] = locomotion::TakeCounts();
				logger::info("avatars: locomotion hook {} calls, {} replica writes in 5 s", hookCalls, hookWrites);
				logger::info("avatars: #{} {:08X} state={} cell={:08X} dist={:.0f} moving={} speed set/kept={:.0f}/{:.0f} jerk={:.3f} units/frame @ {:.0f} fps [{}]",
					id, body.formID, Name(body.state), cell ? cell->GetFormID() : 0,
					ref ? ref->GetPosition().GetDistance(player->GetPosition()) : -1.0f, body.moving, body.speedSetSum / n,
					body.speedSeenSum / n, body.jerkFrames > 1 ? body.jerkSum / (body.jerkFrames - 1) : 0.0, frame::Rate(), tune::List());
				body.speedSeenSum = body.speedSetSum = 0.0;
				body.speedFrames = 0;
				(void)gspeed;
				body.jerkSum = 0.0;
				body.jerkFrames = 0;
			}
		}
		// (r860, [Experimental] RideOwnHide; RideSeatRules.h HideOthers) while the players ride apart on carts of their own, each on its
		// own road, no other player's body is drawn here (its owner is elsewhere in its own copy of the opening); shown again at the
		// fold. The cull is written every frame (a reloaded 3D is culled again); only the flag of a 3D we culled is put back.
		const bool hideOthers = rideseat::HideOthers(gates::Get().rideOwnHide, npcs::RideOwn());
		for (auto& [id, body] : g_bodies) {
			auto* ref = body.ref.get();
			auto* root = ref && ref->Is3DLoaded() ? ref->Get3D() : nullptr;
			if (hideOthers && root) {
				root->SetAppCulled(true);
				if (!body.rideHidden) {
					logger::info("ride: avatar #{} hidden: it rides its own cart until the fold", id);
				}
				body.rideHidden = true;
			} else if (!hideOthers && body.rideHidden) {
				if (root) {
					root->SetAppCulled(false);
				}
				body.rideHidden = false;
				logger::info("ride: avatar #{} shown again (the fold: one ride)", id);
			}
		}
		for (auto it = g_bodies.begin(); it != g_bodies.end();) {
			if (!seen.contains(it->first)) {
				Despawn(it->first, it->second);
				it = g_bodies.erase(it);
			} else {
				++it;
			}
		}
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_seatLock);
		const auto n = g_told.size();
		g_told.clear(), g_toldAt.clear();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		const bool p3 = gates::Get().setPieceP3;
		if (p3 && a_event.ns == "shieldkin.piece" && a_event.sender == 0) {
			if (const auto pc = seats::ParsePiece(a_event.name, a_event.payload)) {
				logger::info("set piece: {:08X} version {}: {}", pc->quest, pc->version,
					!pc->performer ? std::string("over") : pc->performer == net::MyId() ? std::string("we are the performer") : std::format("#{} is the performer, we witness", pc->performer));
			} else {
				unresolved::Payload("piece " + a_event.name, a_event.payload);
			}
			return;
		}
		if (a_event.ns != seats::kNs) {
			return;
		}
		const auto t = seats::Parse(a_event.name, a_event.payload, a_event.sender, p3);
		if (!t) {
			if (a_event.sender == 0) {
				unresolved::Payload("seat " + a_event.name, a_event.payload);  // (r1022: the server's own word)
			}
			logger::warn("avatars: seat message refused: {} \"{}\" from #{} (only a player's own seat counts)", a_event.name, a_event.payload, a_event.sender);
			return;
		}
		if (t->pid == net::MyId()) {
			if (a_event.sender == 0) {  // (r1022: the server's word, not our echo)
				g_ownSeat = t->form;
				g_ownSeatAt = Secs();
				g_ownSeatTries = 0;
				logger::info("set piece: the server has our player {}", t->form ? std::format("on {:08X}", t->form) : std::string("off its seat"));
			}
			return;  // (our own, echoed or replayed: our player's seat is our engine's)
		}
		std::scoped_lock l(g_seatLock);
		if (t->form) {
			g_told[t->pid] = t->form;
		} else {
			g_told.erase(t->pid);
		}
		g_toldAt[t->pid] = Secs();
		logger::info("avatars: #{} {}", t->pid, t->form ? std::format("sits in {:08X}: its body sits there here", t->form) : std::string("stands"));
	}

	std::string SeatsJson()
	{
		std::string out;
		for (const auto& [id, body] : g_bodies) {
			auto* a = body.state == State::kLive && body.ref ? body.ref->As<RE::Actor>() : nullptr;
			if (!a) {
				continue;
			}
			const auto  occ = a->GetOccupiedFurniture().get();
			const auto* st = a->AsActorState();
			out += std::format("{}\"{}\":{{\"id\":\"{:08X}\",\"furn\":\"{:08X}\",\"sit\":{},\"want\":\"{:08X}\"}}", out.empty() ? "" : ",", net::NameOf(id),
				body.formID, occ ? quests::ToServer(occ->GetFormID()) : 0u, st ? static_cast<int>(st->GetSitSleepState()) : 0, ToldSeat(id));
		}
		return "{" + out + "}";
	}

	void OnMenu(std::string_view a_menu, bool a_opening)
	{
		if (a_menu == RE::MainMenu::MENU_NAME) {
			g_inWorld = !a_opening;
		}
	}

	void InstallAssaultGate()
	{
		if (!gates::Get().bodyNoAssault || !REL::Module::IsVR()) {
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-assault" };
		tramp.create(512);
		const int turns = HookSites<VictimTurnSite, VictimTurn_t>(tramp, assault::kVictimTurnSites, assault::kVictimTurn,
			std::make_index_sequence<assault::kVictimTurnSites.size()>{});
		const int alarms =
			HookSites<AlarmSite, Alarm_t>(tramp, assault::kAlarmSites, assault::kAlarm, std::make_index_sequence<assault::kAlarmSites.size()>{});
		logger::info("avatars: a player's body is never an assault's victim or assailant: {} of {} victim's-turn calls, {} of {} assault-alarm calls (BodyNoAssault)",
			turns, assault::kVictimTurnSites.size(), alarms, assault::kAlarmSites.size());
	}

	bool IsBody(const RE::TESObjectREFR* a_ref)
	{
		return a_ref && std::ranges::any_of(g_bodies, [&](const auto& kv) { return kv.second.ref.get() == a_ref; });
	}

	std::uint16_t PlayerOf(const RE::TESObjectREFR* a_ref)
	{
		for (const auto& [id, body] : g_bodies) {
			if (a_ref && body.ref.get() == a_ref) {
				return id;
			}
		}
		return 0;
	}

	RE::TESObjectREFR* BodyOf(std::uint16_t a_id)
	{
		const auto it = g_bodies.find(a_id);
		return it != g_bodies.end() && it->second.state == State::kLive && it->second.ref ? it->second.ref.get() : nullptr;
	}

	RE::TESObjectREFR* AnyBody()
	{
		for (auto& [id, body] : g_bodies) {
			if (body.state == State::kLive && body.ref) {
				return body.ref.get();
			}
		}
		return nullptr;
	}

	void RemoveAll()
	{
		for (auto& [id, body] : g_bodies) {
			Despawn(id, body);
		}
		g_bodies.clear();
	}

	// A relaunched test player (SHIELDKIN_REJOIN=<leader>, extra-watchdog.sh) loaded a save from before the party moved on:
	// once in the world and free to move (8 s after the load), it's put beside the leader when the leader is in our
	// worldspace or cell and over 3000 away; while the leader is in another space it waits (the party's door follow brings
	// it along when they next go through one), up to 10 minutes. Once.
	void Rejoin()
	{
		static const char* who = std::getenv("SHIELDKIN_REJOIN");
		static bool        done = false, waitingNoted = false;
		static std::chrono::steady_clock::time_point since{};
		if (done || !who || !*who) {
			return;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* controls = RE::ControlMap::GetSingleton();
		auto* ui = RE::UI::GetSingleton();
		if (!player || !player->Is3DLoaded() || !player->GetParentCell() || !controls || !controls->IsMovementControlsEnabled() || !ui ||
			ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME) || !g_inWorld) {
			since = {};
			return;
		}
		const auto now = std::chrono::steady_clock::now();
		if (since == std::chrono::steady_clock::time_point{}) {
			since = now;
		}
		if (now - since < std::chrono::seconds(8)) {
			return;
		}
		const auto it = g_lastPose.find(net::IdOf(who));
		if (it == g_lastPose.end()) {
			return;
		}
		const auto& p = it->second;
		if (now - since > std::chrono::minutes(10)) {
			logger::info("rejoin: {} still in another space after 10 minutes: left to the party's doors", who);
			done = true;
			return;
		}
		if (p.space != replica::SpaceOf(player)) {
			if (!waitingNoted) {
				waitingNoted = true;
				logger::info("rejoin: {} is in {:08X}, we're in {:08X}: waiting for them in our space", who, p.space, replica::SpaceOf(player));
			}
			return;
		}
		done = true;
		const RE::NiPoint3 at{ p.rootPos.x, p.rootPos.y, p.rootPos.z };
		const float        d = at.GetDistance(player->GetPosition());
		if (d < 3000.0f) {
			logger::info("rejoin: with {} already ({:.0f} away)", who, d);
			return;
		}
		const RE::NiPoint3 to{ at.x - 120.0f * std::sin(p.rootYaw), at.y - 120.0f * std::cos(p.rootYaw), at.z + 20.0f };  // a step behind them
		logger::info("rejoin: {} is {:.0f} away in our space: moving beside them to ({:.0f},{:.0f},{:.0f})", who, d, to.x, to.y, to.z);
		player->SetPosition(to, true);
	}

	void FollowLeader()
	{
		Rejoin();
		static const char* leader = std::getenv("SHIELDKIN_FOLLOW");
		static auto        next = std::chrono::steady_clock::now();
		if (!leader || !*leader || std::chrono::steady_clock::now() < next) {
			return;
		}
		next = std::chrono::steady_clock::now() + std::chrono::seconds(2);
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* controls = RE::ControlMap::GetSingleton();
		const auto id = net::IdOf(leader);
		auto it = g_bodies.find(id);
		if (!player || !controls || !id || it == g_bodies.end() || !it->second.ref || !it->second.ref->Is3DLoaded()) {
			return;
		}
		const float d = player->GetPosition().GetDistance(it->second.ref->GetPosition());
		if (controls->IsMovementControlsEnabled() && d > 400.0f) {
			if (safemove::To(player, it->second.ref.get(), "follow")) {
				logger::info("follow: caught up with {} ({:.0f} units behind)", leader, d);
			}
		}
	}
}
