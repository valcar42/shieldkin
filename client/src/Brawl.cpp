#include "Brawl.h"

#include "Avatars.h"
#include "Frame.h"
#include "Gates.h"
#include "BrawlCore.h"
#include "BrawlBodies.h"
#include "BrawlFeel.h"
#include "BoneWriteRules.h"

#include <chrono>
#include <cstring>
#include <atomic>
#include <mutex>
#include <optional>
#include <unordered_map>
#include <vector>

// The lifecycle core of our ragdoll layer: docs/design/brawl.md, "Scale and safety architecture". Rules referred to below:
//   L1 no engine pointer kept across frames (state is keyed by ActorHandle);
//   L2 no reference taken on an engine Havok object (the smart pointers below live inside one function call);
//   L4 only the main thread calls the engine;
//   L5 validate, then act, in the same frame and world; anything invalid is forgotten without an engine call.

namespace shieldkin::brawl
{
	namespace
	{
		namespace core = ShieldKin::brawl;
		using Clock = std::chrono::steady_clock;

		constexpr auto kIni = "Data/SKSE/Plugins/ShieldKin.ini";
		constexpr auto kLoadSettle = std::chrono::milliseconds(1500);  // after a load, before anything is added (as Avatars.cpp)
		constexpr float kSeenSecs = 1.0f;  // a candidate must be valid this long before it is added (its 3D and graph settled)

		// The engine's own add/remove, as Papyrus ForceAddRagdollToWorld / ForceRemoveRagdollFromWorld do it (SkyrimVR.exe
		// 1.4.15; functor +0x9CC980): under the graph manager's lock, each graph gets SetWorld(world) then AddRagdollToWorld, or
		// RemoveRagdollFromWorld. docs/design/brawl.md, "What the game does".
		struct SetWorldVisit
		{
			RE::bhkWorld* world;
			bool          done;
		};
		using SetWorldAll_t = void (*)(RE::BSAnimationGraphManager*, SetWorldVisit*);
		using AddRemoveAll_t = void (*)(RE::BSAnimationGraphManager*, bool*);

		void SetWorldAll(RE::BSAnimationGraphManager* a_mgr, RE::bhkWorld* a_world)
		{
			if (!REL::Module::IsVR()) {
				return;  // (these three are SkyrimVR 1.4.15's addresses, SE 32189 / 36023 / 37074: docs/design/flat-players.md)
			}
			static const REL::Relocation<SetWorldAll_t> fn{ REL::Offset(0x502670) };
			SetWorldVisit v{ a_world, false };
			fn(a_mgr, &v);
		}
		bool AddAll(RE::BSAnimationGraphManager* a_mgr)
		{
			if (!REL::Module::IsVR()) {
				return false;
			}
			static const REL::Relocation<AddRemoveAll_t> fn{ REL::Offset(0x5D1B50) };
			bool ok = false;
			fn(a_mgr, &ok);
			return ok;
		}
		bool RemoveAll(RE::BSAnimationGraphManager* a_mgr)
		{
			if (!REL::Module::IsVR()) {
				return false;
			}
			static const REL::Relocation<AddRemoveAll_t> fn{ REL::Offset(0x61A1E0) };
			bool ok = false;
			fn(a_mgr, &ok);
			return ok;
		}

		core::Settings LoadSettings()
		{
			core::Settings s;
			auto f = [](const char* k, float d) {
				char buf[32]{};
				GetPrivateProfileStringA("BRAWL", k, "", buf, sizeof(buf), kIni);
				return buf[0] ? static_cast<float>(std::atof(buf)) : d;
			};
			s.maxActive = std::clamp(static_cast<int>(GetPrivateProfileIntA("BRAWL", "MaxActive", s.maxActive, kIni)), 0, 64);
			s.minActive = std::clamp(static_cast<int>(GetPrivateProfileIntA("BRAWL", "MinActive", s.minActive, kIni)), 0, s.maxActive);
			s.maxAddsPerFrame = std::clamp(static_cast<int>(GetPrivateProfileIntA("BRAWL", "MaxAddsPerFrame", s.maxAddsPerFrame, kIni)), 1, 16);
			s.startDistance = f("StartDistance", s.startDistance);
			s.endDistance = (std::max)(s.startDistance, f("EndDistance", s.endDistance));
			s.targetFps = f("TargetFps", s.targetFps);
			s.ownBudgetMs = f("OwnBudgetMs", s.ownBudgetMs);
			return s;
		}

		struct Entry
		{
			RE::ActorHandle handle;
			RE::FormID      formID{};
			float           activeSecs{};
			std::uint64_t   epoch{};       // the world epoch it was active in; an older one = parked (out of view, still in some world)
			float           parkedSecs{};  // how long it has failed to resolve in the current world
		};

		struct State
		{
			bool                                     ready{};      // checked once: gate, VR, PLANCK
			bool                                     enabled{};    // the gate and the guard passed
			bool                                     userOff{};    // "!brawl off"
			bool                                     replicas{ true };
			bool                                     removeOnLoading{ true };
			int                                      statsSecs{ 5 };
			DWORD                                    mainThread{};
			core::Settings                           set;
			std::optional<core::Governor>            gov;
			core::FrameTimes                         times;
			core::Stats                              stats;
			std::unordered_map<std::uint32_t, Entry> active;
			std::unordered_map<std::uint32_t, float> seen;  // candidate -> seconds valid in a row
			const void*                              world{};  // the player's bhkWorld last frame: compared, NEVER dereferenced
			RE::FormID                               cell{};   // the player's cell last frame (an interior's world can be freed and
			                                                   // another allocated at the same address: the cell id tells them apart)
			bool                                     cellInterior{};
			bool                                     loading{ true };
			Clock::time_point                        settleUntil{};
			Clock::time_point                        lastStats{};
			bool                                     skipNext{};
			int                                      lastCand{};
			int                                      lastPre{};
			int                                      lastCurrent{};  // entries active in the current world (parked ones are not counted)
			std::uint64_t                            frame{};
			bool                                     selfGroup{ true };  // [BRAWL] SelfGroup: our ragdoll joins its actor's collision group
			std::unordered_map<std::uint32_t, float> rootZ;  // active actor -> its root's z last frame (game units)
			std::unordered_map<std::uint32_t, Clock::time_point> ban;  // launched: not added again before this
			int                                      addProbes{};  // the first adds log what the engine made of them
			int                                      motion{ 0 };
			bool                                     yield{ true };
			float                                    impulseScale{ 0.3f };  // [BRAWL] ImpulseScale: N*s per (m/s of hand speed x kg of weapon)
			float                                    impulseMax{ 20.0f };   // [BRAWL] ImpulseMax, N*s
			struct Hit
			{
				RE::ObjectRefHandle target;
				RE::FormID          weapon{};
				bool                power{};
			};
			std::vector<Hit>                         hits;          // from the hit sink, applied in the next frame (L4)
			RE::NiPoint3                             handPos[2]{};  // the player's wands last frame (positions only: L1)
			RE::NiPoint3                             handVel[2]{};  // game units per second
			bool                                     handsKnown{};
			struct Touch
			{
				RE::ObjectRefHandle target;
				std::uintptr_t      body{};  // compared with the resolved ragdoll's bodies next frame, never dereferenced
				RE::NiPoint3        point;   // game units
				RE::NiPoint3        normal;
				float               speed{};  // closing speed at the contact, m/s
				int                 hand{};   // 0 left, 1 right
			};
			std::vector<Touch>                       touches;       // from the VR melee contact listeners (a Havok thread)
			std::unordered_map<std::uint32_t, Clock::time_point> touchedAt;  // actor -> last contact impulse (the hit event's flinch skips it)  // [BRAWL] Yield: take ours out when the behaviour drives the ragdoll  // [BRAWL] Motion: 0 keep what the engine's add makes, 4 keyframed
		};
		State g;
		std::recursive_mutex g_mx;  // Update, the menu sink, the hit sink, commands. Never taken from an engine callback that may hold
		                            // a Havok or cell lock (DetachHavok, contact callbacks): they use the lock-free state below, so
		                            // our holding g_mx while calling the engine can never deadlock against them.
		std::array<std::atomic<std::uint32_t>, 128> g_owned{};  // our entries' keys (current and parked), republished each frame
		std::array<std::atomic<std::uintptr_t>, 64> g_drivers{};  // our current ragdolls' hkbRagdollDriver addresses, for the drive hook:
		                                                          // compared only, never dereferenced by us (the engine passes the driver)
		std::vector<std::uintptr_t>                 g_frameDrivers;  // built on the main thread each frame, then published
		std::atomic<std::uint64_t>                  g_drivenFrames{ 0 };
		std::atomic<std::uint64_t>                  g_preDetach{ 0 }, g_detachOffThread{ 0 };
		std::mutex                                  g_touchMx;  // only around the contact queue's push and swap

		// What one valid actor resolves to in this frame. The manager pointer keeps a reference only while this object lives
		// (inside one call): L2.
		struct View
		{
			RE::Actor*                                    actor{};
			RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
			RE::BShkbAnimationGraph*                      graph{};
			RE::hkbRagdollDriver*                         driver{};
			RE::hkaRagdollInstance*                       ragdoll{};
			bool                                          inWorld{};
		};

		// L5. a_world is the player's world this frame.
		bool Resolve(RE::Actor* a_actor, RE::bhkWorld* a_world, View& a_out)
		{
			if (!a_actor || a_actor->IsDeleted() || a_actor->IsDisabled() || !a_actor->Is3DLoaded() || !a_actor->Get3D()) {
				return false;
			}
			auto* cell = a_actor->GetParentCell();
			if (!cell || !cell->IsAttached() || cell->GetbhkWorld() != a_world) {
				return false;
			}
			if (!a_actor->GetAnimationGraphManager(a_out.mgr) || !a_out.mgr) {
				return false;
			}
			auto& graphs = a_out.mgr->graphs;
			const auto idx = a_out.mgr->GetRuntimeData().activeGraph;
			if (graphs.empty() || idx >= graphs.size() || !graphs[idx]) {
				return false;
			}
			a_out.graph = graphs[idx].get();
			if (a_out.graph->physicsWorld && a_out.graph->physicsWorld != a_world) {
				return false;
			}
			a_out.driver = a_out.graph->characterInstance.ragdollDriver.get();
			a_out.ragdoll = a_out.driver ? a_out.driver->ragdoll : nullptr;
			if (!a_out.ragdoll || a_out.ragdoll->rigidBodies.empty() || !a_out.ragdoll->rigidBodies[0]) {
				return false;
			}
			a_out.inWorld = a_out.ragdoll->rigidBodies[0]->world != nullptr;
			a_out.actor = a_actor;
			return true;
		}

		constexpr float kGameToHavok = 0.0142875f;

		// The fastest body of a resolved ragdoll (Havok m/s), and that body's motion type.
		std::pair<float, int> FastestBody(const View& a_v)
		{
			float best = 0.0f;
			int   type = -1;
			for (auto* rb : a_v.ragdoll->rigidBodies) {
				if (!rb) {
					continue;
				}
				float l[4];
				_mm_storeu_ps(l, rb->motion.linearVelocity.quad);
				const float sp = std::sqrt(l[0] * l[0] + l[1] * l[1] + l[2] * l[2]);
				if (sp > best) {
					best = sp;
					type = static_cast<int>(rb->motion.type.get());
				}
			}
			return { best, type };
		}

		// The animated node a ragdoll bone follows. The ragdoll skeleton's bones may carry a "Ragdoll_" prefix the NIF's nodes
		// don't (b11: every lookup by the plain name failed, so pose errors read 0).
		RE::NiAVObject* BoneNode(RE::NiAVObject* a_root, const char* a_name)
		{
			if (!a_root || !a_name || !*a_name) {
				return nullptr;
			}
			if (auto* n = a_root->GetObjectByName(a_name)) {
				return n;
			}
			constexpr std::string_view prefix = "Ragdoll_";
			if (std::string_view(a_name).starts_with(prefix)) {
				return a_root->GetObjectByName(a_name + prefix.size());
			}
			return nullptr;
		}

		// How far the ragdoll's first body is from the bone it follows (game units); <0 if unknown.
		float PoseError(const View& a_v)
		{
			const auto* skel = a_v.ragdoll->skeleton.get();
			auto*       root = a_v.actor->Get3D();
			if (!skel || !root) {
				return -1.0f;
			}
			for (int b = 0; b < a_v.ragdoll->boneToRigidBodyMap.size() && b < skel->bones.size(); ++b) {
				if (a_v.ragdoll->boneToRigidBodyMap[b] != 0) {
					continue;
				}
				auto* node = BoneNode(root, skel->bones[b].name.c_str());
				if (!node) {
					return -1.0f;
				}
				float t[4];
				_mm_storeu_ps(t, a_v.ragdoll->rigidBodies[0]->motion.motionState.transform.translation.quad);
				const RE::NiPoint3 body{ t[0] / kGameToHavok, t[1] / kGameToHavok, t[2] / kGameToHavok };
				return body.GetDistance(node->world.translate);
			}
			return -1.0f;
		}

		// The farthest any ragdoll body is from the animated bone it follows (game units): a body that has left its actor
		// ("flying to the sky") is far from its bone whatever its speed; a driven body following a fast swing is fast but close.
		float MaxPoseError(const View& a_v)
		{
			const auto* skel = a_v.ragdoll->skeleton.get();
			auto*       root = a_v.actor->Get3D();
			if (!skel || !root) {
				return 0.0f;
			}
			float worst = 0.0f;
			for (int b = 0; b < a_v.ragdoll->boneToRigidBodyMap.size() && b < skel->bones.size(); ++b) {
				const int i = a_v.ragdoll->boneToRigidBodyMap[b];
				if (i < 0 || i >= a_v.ragdoll->rigidBodies.size() || !a_v.ragdoll->rigidBodies[i]) {
					continue;
				}
				float t[4];
				_mm_storeu_ps(t, a_v.ragdoll->rigidBodies[i]->motion.motionState.transform.translation.quad);
				const RE::NiPoint3 body{ t[0] / kGameToHavok, t[1] / kGameToHavok, t[2] / kGameToHavok };
				if (auto* node = BoneNode(root, skel->bones[b].name.c_str())) {
					worst = (std::max)(worst, body.GetDistance(node->world.translate));
				} else {
					// No node: measure from the actor's root instead, less a body's reach from it (a limb is at most ~150 units off).
					worst = (std::max)(worst, body.GetDistance(root->world.translate) - 150.0f * a_v.actor->GetScale());
				}
			}
			return worst;
		}

		// The engine detaching an actor's Havok (cell detach, disable, delete, unload): ours comes out of the world here, before
		// the engine's teardown (rule L3). The engine add we use leaves the driver's auto add/remove off (brawl-S1 probe:
		// autoAddRemove=false), so its own teardown would not take our ragdoll out.
		struct DetachHavokHook
		{
			static bool thunk(RE::Actor* a_this, RE::NiAVObject* a_obj3D)
			{
				if (g.enabled && a_this) {
					const auto key = a_this->GetHandle().native_handle();
					bool       ours = false;
					for (auto& k : g_owned) {
						if (key != 0 && k.load(std::memory_order_relaxed) == key) {
							ours = true;
							break;
						}
					}
					RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
					if (ours && a_this->GetAnimationGraphManager(mgr) && mgr && !a_this->IsDead() && !a_this->IsInRagdollState()) {
						const auto idx = mgr->GetRuntimeData().activeGraph;
						auto* gr = idx < mgr->graphs.size() ? mgr->graphs[idx].get() : nullptr;
						auto* drv = gr ? gr->characterInstance.ragdollDriver.get() : nullptr;
						auto* rd = drv ? drv->ragdoll : nullptr;
						if (gr && gr->physicsWorld && rd && !rd->rigidBodies.empty() && rd->rigidBodies[0] && rd->rigidBodies[0]->world) {
							RemoveAll(mgr.get());  // the entry itself is dropped by the next frame (its ragdoll is no longer in a world)
							++g_preDetach;
							if (GetCurrentThreadId() != g.mainThread) {
								++g_detachOffThread;
							}
						}
					}
				}
				return func(a_this, a_obj3D);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		bool OnMainThread()
		{
			if (GetCurrentThreadId() == g.mainThread) {
				return true;
			}
			++g.stats.offThread;
			return false;
		}

		// A world bump: every entry forgotten, no engine call (the engine's teardown takes the ragdolls with the actors).
		void Bump(std::string_view a_why)
		{
			// No engine call here, and nothing forgotten: the engine's add leaves the driver's auto add/remove off, so a ragdoll
			// we simply forgot would stay in its world, unmanaged (b3-S1: living actors with orphaned ragdolls launched when their
			// behaviour drove them). Entries are parked: the DetachHavok hook takes them out before the engine's teardown, and
			// one seen again in the current world is managed again (and removed by the budget if unwanted).
			++g.stats.epoch;
			logger::info("brawl: epoch {} ({}): {} entries parked", g.stats.epoch, a_why, g.active.size());
			g.seen.clear();
			g.rootZ.clear();
		}

		// Take ours out of the world while the world is still the current one (the Loading Menu opening, "!brawl off").
		void RemoveAllNow(std::string_view a_why)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* cell = player ? player->GetParentCell() : nullptr;
			auto* world = cell ? cell->GetbhkWorld() : nullptr;
			std::size_t removed = 0;
			for (auto it = g.active.begin(); it != g.active.end();) {
				auto ptr = it->second.handle.get();
				View v;
				if (world && static_cast<const void*>(world) == g.world && Resolve(ptr.get(), world, v) && v.inWorld && !v.actor->IsDead() &&
					!v.actor->IsInRagdollState()) {
					RemoveAll(v.mgr.get());
					++g.stats.removes;
					++removed;
					it = g.active.erase(it);
				} else {
					++it;  // parked: the DetachHavok hook, or a later frame, takes it out
				}
			}
			logger::info("brawl: removed {}, {} parked ({})", removed, g.active.size(), a_why);
		}

		bool Eligible(RE::Actor* a_actor)
		{
			if (a_actor->IsPlayerRef() || a_actor->IsDead() || a_actor->IsInRagdollState() || a_actor->IsInKillMove() || a_actor->IsOnMount()) {
				return false;
			}
			if (const auto* st = a_actor->AsActorState(); st && st->GetSitSleepState() != RE::SIT_SLEEP_STATE::kNormal) {
				return false;
			}
			if (!g.replicas && avatars::IsBody(a_actor)) {
				return false;
			}
			return true;
		}

		void StatsLine(bool a_force)
		{
			const auto now = Clock::now();
			if (!a_force && now - g.lastStats < std::chrono::seconds(g.statsSecs)) {
				return;
			}
			g.lastStats = now;
			g.stats.pre = static_cast<std::uint64_t>(g.lastPre);
			g.stats.preDetach = g_preDetach.load();
			g.stats.drivenFrames = g_drivenFrames.load();
			g.stats.detachOffThread = g_detachOffThread.load();
			g.stats.parked = g.active.size() - static_cast<std::size_t>((std::min)(static_cast<std::size_t>(g.lastCurrent), g.active.size()));
			logger::info("{}", core::FormatStats(g.stats, g.lastCurrent, g.gov ? g.gov->Effective() : 0, g.lastCand, g.times.P99(),
								   g.times.Max(), frame::Rate()));
			g.stats.maxBodyV = 0.0f;
			g.stats.maxRootUp = 0.0f;
			g.stats.maxPoseErr = 0.0f;
		}

		bool Ready()
		{
			if (!g.ready) {
				g.ready = true;
				if (!gates::Get().brawl) {
					logger::info("brawl: off ([Experimental] Brawl=0)");
				} else if (!REL::Module::IsVR()) {
					logger::info("brawl: off (not Skyrim VR: the engine addresses are VR 1.4.15's)");
				} else if (GetModuleHandleA("activeragdoll.dll")) {
					logger::warn("brawl: off (PLANCK's activeragdoll.dll is loaded: two layers would fight over the same ragdolls)");
				} else {
					g.enabled = true;
					g.set = LoadSettings();
					g.gov.emplace(g.set);
					g.replicas = GetPrivateProfileIntA("BRAWL", "Replicas", 1, kIni) != 0;
					g.removeOnLoading = GetPrivateProfileIntA("BRAWL", "RemoveOnLoading", 1, kIni) != 0;
					g.motion = static_cast<int>(GetPrivateProfileIntA("BRAWL", "Motion", 0, kIni));
					g.yield = GetPrivateProfileIntA("BRAWL", "Yield", 1, kIni) != 0 && GetPrivateProfileIntA("BRAWL", "Drive", 0, kIni) == 0;
					g.selfGroup = GetPrivateProfileIntA("BRAWL", "SelfGroup", 1, kIni) != 0;
					{
						char buf[32]{};
						GetPrivateProfileStringA("BRAWL", "ImpulseScale", "0.3", buf, sizeof(buf), kIni);
						g.impulseScale = static_cast<float>(std::atof(buf));
						GetPrivateProfileStringA("BRAWL", "ImpulseMax", "20", buf, sizeof(buf), kIni);
						g.impulseMax = static_cast<float>(std::atof(buf));
					}
					g.statsSecs = (std::max)(1, static_cast<int>(GetPrivateProfileIntA("BRAWL", "StatsSecs", 5, kIni)));
					logger::info("brawl: on max={} min={} addsPerFrame={} start={} end={} targetFps={} ownBudgetMs={} replicas={} removeOnLoading={} motion={} yield={} selfGroup={}",
						g.set.maxActive, g.set.minActive, g.set.maxAddsPerFrame, g.set.startDistance, g.set.endDistance, g.set.targetFps, g.set.ownBudgetMs,
						g.replicas, g.removeOnLoading, g.motion, g.yield, g.selfGroup);
				}
			}
			return g.enabled && !g.userOff;
		}

		// Hits on actors (the engine's melee hit, ours or a mate's through HitSync): kept as data, applied as a flinch impulse on
		// the struck actor's nearest ragdoll body in the next frame (P0b step 1, A3/F1). Only for actors whose ragdoll is ours.
		class HitSink final : public RE::BSTEventSink<RE::TESHitEvent>
		{
		public:
			RE::BSEventNotifyControl ProcessEvent(const RE::TESHitEvent* a_e, RE::BSTEventSource<RE::TESHitEvent>*) override
			{
				if (a_e && a_e->target && a_e->cause && a_e->cause->IsPlayerRef() && g.enabled) {
					std::scoped_lock l(g_touchMx);  // (the hit may be sent from the melee contact callback, on a Havok thread)
					if (g.hits.size() < 32) {
						g.hits.push_back({ a_e->target->GetHandle(), a_e->source, a_e->flags.any(RE::TESHitEvent::Flag::kPowerAttack) });
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};

		// The player's hands, tracked as positions each frame (velocities by difference).
		void TrackHands(float a_delta)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* vr = player ? player->GetVRNodeData() : nullptr;
			if (!vr || !vr->LeftWandNode || !vr->RightWandNode || a_delta <= 0.0f) {
				g.handsKnown = false;
				return;
			}
			const RE::NiPoint3 now[2]{ vr->LeftWandNode->world.translate, vr->RightWandNode->world.translate };
			for (int h = 0; h < 2; ++h) {
				g.handVel[h] = g.handsKnown ? (now[h] - g.handPos[h]) / a_delta : RE::NiPoint3{};
				g.handPos[h] = now[h];
			}
			g.handsKnown = true;
		}

		// Apply the queued hits to our active ragdolls: the faster hand's velocity, scaled by the weapon's weight, on the body
		// nearest that hand. Validated in this frame (L5).
		void ApplyHits(RE::bhkWorld* a_world)
		{
			std::vector<State::Hit> hits;
			{
				std::scoped_lock l(g_touchMx);
				hits.swap(g.hits);
			}
			if (hits.empty()) {
				return;
			}
			if (!g.handsKnown) {
				return;
			}
			for (const auto& h : hits) {
				auto ref = h.target.get();
				auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
				if (!actor || !g.active.contains(actor->GetHandle().native_handle())) {
					continue;
				}
				if (auto ta = g.touchedAt.find(actor->GetHandle().native_handle()); ta != g.touchedAt.end() && Clock::now() - ta->second < std::chrono::milliseconds(300)) {
					continue;  // the contact already pushed this body (ApplyTouches)
				}
				View v;
				if (!Resolve(actor, a_world, v) || !v.inWorld) {
					continue;
				}
				const int   hand = g.handVel[1].Length() >= g.handVel[0].Length() ? 1 : 0;
				const auto  vel = g.handVel[hand];
				const float speed = vel.Length() * kGameToHavok;  // m/s
				if (speed < 0.3f) {
					continue;
				}
				float mass = 1.0f;  // a fist
				if (auto* w = RE::TESForm::LookupByID<RE::TESObjectWEAP>(h.weapon); w && w->weight > 0.0f) {
					mass = w->weight;
				}
				const float J = (std::min)(g.impulseMax, g.impulseScale * speed * mass * (h.power ? 1.5f : 1.0f));
				// The nearest body to the hand.
				int   best = -1;
				float bestD = 1e30f;
				for (int i = 0; i < v.ragdoll->rigidBodies.size(); ++i) {
					auto* rb = v.ragdoll->rigidBodies[i];
					if (!rb) {
						continue;
					}
					float t[4];
					_mm_storeu_ps(t, rb->motion.motionState.transform.translation.quad);
					const RE::NiPoint3 p{ t[0] / kGameToHavok, t[1] / kGameToHavok, t[2] / kGameToHavok };
					if (const float d = p.GetDistance(g.handPos[hand]); d < bestD) {
						bestD = d;
						best = i;
					}
				}
				if (best < 0 || bestD > 120.0f) {
					continue;  // the hand isn't near the body (a hit the engine gave from afar): no flinch
				}
				const auto  dir = vel / vel.Length();
				auto*       rb = v.ragdoll->rigidBodies[best];
				const bool  dynamic = rb->motion.type.get() != RE::hkpMotion::MotionType::kKeyframed;
				if (dynamic) {
					// hkpEntity::activate, then the motion's own applyLinearImpulse (vtable slot 0x13; CommonLib declares the
					// method without a definition, so it is called through the vtable).
					static const REL::Relocation<void (*)(RE::hkpEntity*)> activate{ RELOCATION_ID(60096, 60849) };
					activate(rb);
					using impulse_t = void (*)(RE::hkpMotion*, const RE::hkVector4&);
					const auto      vtbl = *reinterpret_cast<std::uintptr_t* const*>(&rb->motion);
					const RE::hkVector4 imp(dir.x * J, dir.y * J, dir.z * J, 0.0f);
					reinterpret_cast<impulse_t>(vtbl[0x13])(&rb->motion, imp);
					++g.stats.impulses;
				}
				++g.stats.hits;
				feel::Contact(actor->GetFormID(), static_cast<std::uint8_t>(best), static_cast<std::uint8_t>(hand == 1 ? 3 : 2), g.handPos[hand],
					dir, dynamic ? J : 0.0f);
			}
		}

		// The VR game's own melee contact listeners (one per hand, attached by the engine to the hand's weapon body; RTTI
		// RightMeleeContactListener / LeftMeleeContactListener, vtables +0x16E5190 / +0x16E5150, singletons at +0x2FFFDD0 /
		// +0x2FFFDD8). Their contact callback (slot 0) sees every contact of the weapon body. We hook it and copy what touched
		// what: no object of ours is ever in a Havok world (rule L3 is trivially kept). It runs on a Havok thread: data only (L4).
		template <int Hand>
		struct MeleeContactHook
		{
			static void thunk(void* a_this, const RE::hkpContactPointEvent& a_e)
			{
				if (g.enabled && !g.userOff && a_e.bodies[0] && a_e.bodies[1] && a_e.contactPoint) {
					for (int i = 0; i < 2; ++i) {
						auto* ref = RE::TESHavokUtilities::FindCollidableRef(a_e.bodies[i]->collidable);
						if (!ref || ref->IsPlayerRef() || !ref->Is(RE::FormType::ActorCharacter)) {
							continue;
						}
						float p[4], n[4];
						_mm_storeu_ps(p, a_e.contactPoint->position.quad);
						_mm_storeu_ps(n, a_e.contactPoint->separatingNormal.quad);
						const float sv = a_e.separatingVelocity ? *a_e.separatingVelocity : 0.0f;
						std::scoped_lock l(g_touchMx);
						if (g.touches.size() < 64) {
							g.touches.push_back({ ref->GetHandle(), reinterpret_cast<std::uintptr_t>(a_e.bodies[i]),
								RE::NiPoint3{ p[0] / kGameToHavok, p[1] / kGameToHavok, p[2] / kGameToHavok }, RE::NiPoint3{ n[0], n[1], n[2] },
								sv < 0.0f ? -sv : sv, Hand });
						}
						break;
					}
				}
				func(a_this, a_e);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// Apply the contacts: an impulse on the touched body from the closing speed and the weapon's weight, at the next frame.
		void ApplyTouches(RE::bhkWorld* a_world, Clock::time_point a_now)
		{
			std::vector<State::Touch> touches;
			{
				std::scoped_lock l(g_touchMx);
				touches.swap(g.touches);
			}
			if (touches.empty()) {
				return;
			}
			auto* player = RE::PlayerCharacter::GetSingleton();
			for (const auto& t : touches) {
				auto  ref = t.target.get();
				auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
				if (!actor || !g.active.contains(actor->GetHandle().native_handle()) || t.speed < 0.3f) {
					continue;
				}
				View v;
				if (!Resolve(actor, a_world, v) || !v.inWorld) {
					continue;
				}
				int idx = -1;
				for (int i = 0; i < v.ragdoll->rigidBodies.size(); ++i) {
					if (reinterpret_cast<std::uintptr_t>(v.ragdoll->rigidBodies[i]) == t.body) {
						idx = i;
						break;
					}
				}
				if (idx < 0) {
					continue;  // the weapon touched the actor's capsule or something else of theirs, not a ragdoll body
				}
				float mass = 1.0f;
				if (auto* obj = player ? player->GetEquippedObject(t.hand == 0) : nullptr) {
					if (auto* w = obj->As<RE::TESObjectWEAP>(); w && w->weight > 0.0f) {
						mass = w->weight;
					}
				}
				const float J = (std::min)(g.impulseMax, g.impulseScale * t.speed * mass);
				// Push the body away from the weapon: along the hand's motion if known, else along the contact normal.
				RE::NiPoint3 dir = g.handsKnown && g.handVel[t.hand].Length() > 1.0f ? g.handVel[t.hand] / g.handVel[t.hand].Length() : t.normal;
				auto*      rb = v.ragdoll->rigidBodies[idx];
				const bool dynamic = rb->motion.type.get() != RE::hkpMotion::MotionType::kKeyframed;
				if (dynamic) {
					static const REL::Relocation<void (*)(RE::hkpEntity*)> activate{ RELOCATION_ID(60096, 60849) };
					activate(rb);
					using impulse_t = void (*)(RE::hkpMotion*, const RE::hkVector4&);
					const auto          vtbl = *reinterpret_cast<std::uintptr_t* const*>(&rb->motion);
					const RE::hkVector4 imp(dir.x * J, dir.y * J, dir.z * J, 0.0f);
					reinterpret_cast<impulse_t>(vtbl[0x13])(&rb->motion, imp);
					++g.stats.impulses;
					g.touchedAt[actor->GetHandle().native_handle()] = a_now;
				}
				++g.stats.contacts;
				feel::Contact(actor->GetFormID(), static_cast<std::uint8_t>(idx), 4, t.point, dir, dynamic ? J : 0.0f);
			}
		}

		// P0b's drive: the per-frame driveToPose call in the graph's update (+0xB266AB -> +0xA25B60). For our ragdolls, when the
		// behaviour asks for rigid-body ragdoll control (generator output track 4 on), its soft hit-reaction gains are replaced by
		// ours, so the bodies follow the animation closely and still take impulses (b12: with the behaviour's own gains, driven
		// bodies left their bones by 0.7-3.5 m). Runs on the animation job threads: no locks, only the published driver set.
		struct Gains
		{
			float v[12]{ 0.6f, 0.0f, 1.0f, 0.8f, 0.6f, 14.0f, 18.0f, 1.0f, 5.0f, 5.0f, 0.3f, 1.0f };
			// hierarchy, velocity damping, acceleration, velocity, position, position max linear / angular velocity, snap gain,
			// snap max linear / angular velocity, snap max linear / angular distance (Havok's keyframe-hierarchy control data;
			// the behaviour's defaults, read in driveToPose, are 0.17 0 1 0.6 0.05 1.4 1.8 0.1 0.3 0.3 0.03 0.1)
		};
		Gains             g_gains;
		std::atomic<bool> g_drive{ false };

		struct DriveToPoseHook
		{
			static void thunk(RE::hkbRagdollDriver* a_driver, float a_dt, void* a_context, std::uintptr_t* a_output)
			{
				// a ragdoll the server drives (BrawlBodies): its bodies are the server's pose, so the engine's own powering of
				// them toward the animation is skipped (as for a dead actor's ragdoll)
				if (bodies::Driving(reinterpret_cast<std::uintptr_t>(a_driver))) {
					bodies::CountSkippedDrive();
					return;
				}
				if (g_drive.load(std::memory_order_relaxed) && a_driver && a_output && *a_output) {
					const auto self = reinterpret_cast<std::uintptr_t>(a_driver);
					bool       ours = false;
					for (auto& d : g_drivers) {
						if (d.load(std::memory_order_relaxed) == self) {
							ours = true;
							break;
						}
					}
					if (ours) {
						auto* tracks = reinterpret_cast<std::uint8_t*>(*a_output);
						const int numTracks = *reinterpret_cast<std::int32_t*>(tracks + 4);
						if (numTracks > 4) {
							const auto numData = *reinterpret_cast<std::int16_t*>(tracks + 0x52);
							const auto dataOff = *reinterpret_cast<std::int16_t*>(tracks + 0x54);
							const auto elemSize = *reinterpret_cast<std::int16_t*>(tracks + 0x56);
							const float on = *reinterpret_cast<float*>(tracks + 0x58);
							if (on > 0.0f && numData > 0 && dataOff > 0 && elemSize >= 48) {
								for (int i = 0; i < numData; ++i) {
									auto* el = reinterpret_cast<float*>(tracks + dataOff + i * elemSize);
									std::copy_n(g_gains.v, 12, el);
								}
								g_drivenFrames.fetch_add(1, std::memory_order_relaxed);
							}
						}
					}
				}
				func(a_driver, a_dt, a_context, a_output);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// The knock state's still test (+0x600DF0, se36681), called once, at +0x687164 in the actor process's knock-state
		// update (+0x686D80): a nonzero result starts the get-up. For a knock-down the server streams, the server's word
		// decides (BrawlBodies StillFor, KnockHoldRules.h): not still while it holds the actor down, still once its `end`
		// came. The 15 s down timer (the comiss on +0x2B0 right after the call) is the engine's and untouched.
		struct StillHook
		{
			static bool thunk(RE::Actor* a_actor)
			{
				switch (bodies::StillFor(reinterpret_cast<std::uintptr_t>(a_actor))) {
				case 1:
					return false;
				case 2:
					return true;
				default:
					return func(a_actor);
				}
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		// Ragdoll stage 2 (gate BoneWrite): the graph's post-physics update (+0xB26750) writes each animation bone's local
		// transform into its node with +0xB3C260(pose, graph+0x160, count), called once, at +0xB269D7, after the ragdoll
		// driver's postPhysics (+0xA27730) mapped the bodies into the pose and worldFromModel was stored at *(graph+0x148).
		// For a body the server streams, a copy of the pose is rewritten so the streamed bones are at the server's pose
		// (BrawlBodies WriteBones, BoneWriteRules.h) and the engine writes that; every other graph gets its own pose. The
		// engine's pose buffer is never changed (its next frame's blend reads it).
		// -> the pose to hand the engine's node write: a rewritten copy for a graph BrawlBodies published this frame, else a_pose
		// a_site: 0 the post-physics write (BoneHook), 1 the generated pose's (AnimBoneHook), 2 the kept pose's (CachedBoneHook)
		const void* PoseToWrite(void* a_pose, void* a_bones, std::uint32_t a_count, int a_site)
		{
			const auto graph = reinterpret_cast<std::uintptr_t>(a_bones) - 0x160;
			if (a_pose && a_bones && a_count > 0 && a_count <= 1024 && bodies::WantsBones(graph)) {
				thread_local std::vector<bonewrite::Qs> copy;
				const auto* src = static_cast<const bonewrite::Qs*>(a_pose);
				copy.assign(src, src + a_count);
				const auto* wfm = *reinterpret_cast<const void* const*>(graph + 0x148);
				if (wfm && bodies::WriteBones(graph, copy.data(), a_count, wfm, a_site) > 0) {
					return copy.data();
				}
			}
			return a_pose;
		}
		struct BoneHook
		{
			static void thunk(void* a_pose, void* a_bones, std::uint32_t a_count)
			{
				func(const_cast<void*>(PoseToWrite(a_pose, a_bones, a_count, 0)), a_bones, a_count);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};
		// (round 27) The same node write in the animation's own path: +0xB26D00 (the graph's pose output, from the manager's update
		// +0xB2A9E0 via +0xB26EE0) writes the generated pose into the nodes with +0xB3C260 at +0xB26DAD, and returns before it only
		// while a ragdoll driver owns the graph. So a knock-down's nodes are the post-physics write's (BoneHook), but a *standing,
		// animated* actor's are this one's: the post-physics write landed (bone writes counted) and was not what showed. In game
		// (batch-1125-0738): a recovering Orgnar's drawn pelvis never left the animation's place while the server's stepped 47 units.
		// Every rewrite through BoneHook on an animated actor (the recovery, likely also the flinch's turns and the get-up's blend out)
		// needs this site too. Both sites rewrite from the engine's own buffer with absolute targets: the same result whichever is last.
		struct AnimBoneHook
		{
			static void thunk(void* a_pose, void* a_bones, std::uint32_t a_count)
			{
				func(const_cast<void*>(PoseToWrite(a_pose, a_bones, a_count, 1)), a_bones, a_count);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};
		// (round 28) The third node write: the graph manager's update +0xB2A9E0 calls the pose generation (+0xB26EE0 -> +0xB26D00,
		// AnimBoneHook) only when graph+0x246 is set; on a frame it is not (a graph the engine does not regenerate this frame: a still
		// idle, a puppet standing restrained), it writes the pose it kept (graph+0xC0) into the nodes itself, at +0xB2AAF0, with the
		// same ragdoll-driver test first. Unhooked, a rewrite on such a frame did not show: batch-1125-1026 review-ragdoll-knock, the
		// recovery @2149 was published from its first tick and the drawn bones stayed the idle's, rigid, for 0.17-0.30 s (by screen:
		// until the Rock's stagger clip woke the graph), then jumped 36-56 units to the stream at full weight (the reviewer's entry
		// pop). The recovery @2182 (an actor already animating) blended in from its first tick.
		struct CachedBoneHook
		{
			static void thunk(void* a_pose, void* a_bones, std::uint32_t a_count)
			{
				func(const_cast<void*>(PoseToWrite(a_pose, a_bones, a_count, 2)), a_bones, a_count);
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};

		class MenuSink final : public RE::BSTEventSink<RE::MenuOpenCloseEvent>
		{
		public:
			RE::BSEventNotifyControl ProcessEvent(const RE::MenuOpenCloseEvent* a_event, RE::BSTEventSource<RE::MenuOpenCloseEvent>*) override
			{
				if (a_event && a_event->opening && a_event->menuName == RE::LoadingMenu::MENU_NAME && Ready()) {
					std::scoped_lock l(g_mx);
					// Our earliest sign of a world change: the load screen shows before the old cell goes. On the main thread
					// we take ours out now, with the same checks as always; otherwise only the next frame's bump forgets them.
					if (GetCurrentThreadId() == g.mainThread) {
						if (g.removeOnLoading && !g.active.empty()) {
							RemoveAllNow("loading menu");
						}
						Bump("loading menu");
						g.loading = true;
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
	}

	namespace
	{
		// The per-frame driveToPose hook: installed for the server's driven ragdolls (gate ServerBodies, on by default) and for
		// P0b's gains (Brawl=1 with [BRAWL] Drive=1), whichever asks; independent of the Brawl gate.
		void InstallDriveHook()
		{
			if (!REL::Module::IsVR() || GetModuleHandleA("activeragdoll.dll")) {
				return;
			}
			// The per-frame driveToPose call (E8 at +0xB266AB in the graph's update +0xB26450): hooked for the server's driven
			// ragdolls (BrawlBodies, gate ServerBodies) and, with [BRAWL] Drive=1, for P0b's gains.
			const bool wantGains = gates::Get().brawl && GetPrivateProfileIntA("BRAWL", "Drive", 0, kIni) != 0;
			if (wantGains || gates::Get().serverBodies) {
				REL::Relocation<std::uintptr_t> call{ REL::Offset(0xB266AB) };
				if (*reinterpret_cast<std::uint8_t*>(call.address()) == 0xE8) {
					SKSE::AllocTrampoline(32);
					auto& trampoline = SKSE::GetTrampoline();
					DriveToPoseHook::func = trampoline.write_call<5>(call.address(), DriveToPoseHook::thunk);
					g_drive = wantGains;
					static const char* keys[12]{ "GainHierarchy", "GainVelocityDamping", "GainAcceleration", "GainVelocity", "GainPosition",
						"GainPositionMaxLinear", "GainPositionMaxAngular", "GainSnap", "GainSnapMaxLinear", "GainSnapMaxAngular",
						"GainSnapMaxLinearDistance", "GainSnapMaxAngularDistance" };
					for (int k = 0; k < 12; ++k) {
						char buf[32]{};
						GetPrivateProfileStringA("BRAWL", keys[k], "", buf, sizeof(buf), kIni);
						if (buf[0]) {
							g_gains.v[k] = static_cast<float>(std::atof(buf));
						}
					}
					logger::info("brawl: drive hook installed (server bodies {}, gains {}); gains {} {} {} {} {} {} {} {} {} {} {} {}", gates::Get().serverBodies, wantGains, g_gains.v[0], g_gains.v[1], g_gains.v[2],
						g_gains.v[3], g_gains.v[4], g_gains.v[5], g_gains.v[6], g_gains.v[7], g_gains.v[8], g_gains.v[9], g_gains.v[10], g_gains.v[11]);
				} else {
					logger::warn("brawl: drive hook NOT installed: +0xB266AB is not a call");
				}
			}
			if (gates::Get().serverBodies && gates::Get().knockHold) {
				// E8 rel32 at +0x687164, its target +0x600DF0 (checked, so a different build is left alone)
				REL::Relocation<std::uintptr_t> call{ REL::Offset(0x687164) };
				REL::Relocation<std::uintptr_t> target{ REL::Offset(0x600DF0) };
				const auto* b = reinterpret_cast<const std::uint8_t*>(call.address());
				std::int32_t rel = 0;
				std::memcpy(&rel, b + 1, sizeof rel);
				if (b[0] == 0xE8 && call.address() + 5 + static_cast<std::intptr_t>(rel) == target.address()) {
					static SKSE::Trampoline tramp{ "shieldkin-knock-hold" };  // its own (AllocTrampoline again would replace the drive hook's)
					tramp.create(16);
					StillHook::func = tramp.write_call<5>(call.address(), StillHook::thunk);
					logger::info("brawl: knock hold installed (the server's knock-downs get up on its end)");
				} else {
					logger::warn("brawl: knock hold NOT installed: +0x687164 is not the call to +0x600DF0");
				}
			}
			if (gates::Get().serverBodies && gates::Get().boneWrite) {
				// E8 rel32 at +0xB269D7 to +0xB3C260, after `lea rdx,[rsi+0x160]; mov rcx,rax` (the graph is rdx - 0x160)
				REL::Relocation<std::uintptr_t> call{ REL::Offset(0xB269D7) };
				REL::Relocation<std::uintptr_t> target{ REL::Offset(0xB3C260) };
				const auto*                     b = reinterpret_cast<const std::uint8_t*>(call.address());
				static constexpr std::uint8_t   kBefore[10]{ 0x48, 0x8D, 0x96, 0x60, 0x01, 0x00, 0x00, 0x48, 0x8B, 0xC8 };
				std::int32_t                    rel = 0;
				std::memcpy(&rel, b + 1, sizeof rel);
				if (b[0] == 0xE8 && call.address() + 5 + static_cast<std::intptr_t>(rel) == target.address() && std::memcmp(b - sizeof kBefore, kBefore, sizeof kBefore) == 0) {
					static SKSE::Trampoline tramp{ "shieldkin-bone-write" };
					tramp.create(16);
					BoneHook::func = tramp.write_call<5>(call.address(), BoneHook::thunk);
					logger::info("brawl: bone write installed (a streamed body's bones are written at the server's pose after the ragdoll driver)");
				} else {
					logger::warn("brawl: bone write NOT installed: +0xB269D7 is not the node-write call to +0xB3C260 after lea rdx,[rsi+0x160]");
				}
			}
			// (round 27, 28) the animation path's node writes (AnimBoneHook, CachedBoneHook): with [Experimental] AnimBoneWrite (or
			// Recover, which needs them) until a gym run shows the flinch and the get-up blend through them
			const bool animWrites = gates::Get().serverBodies && gates::Get().boneWrite && (gates::Get().animBoneWrite || gates::Get().recover);
			if (animWrites) {
				// E8 rel32 at +0xB2AAF0 to +0xB3C260, after `lea rdx,[rdi+0x160]; mov rcx,rax` (the graph is rdx - 0x160)
				REL::Relocation<std::uintptr_t> call{ REL::Offset(0xB2AAF0) };
				REL::Relocation<std::uintptr_t> target{ REL::Offset(0xB3C260) };
				const auto*                     b = reinterpret_cast<const std::uint8_t*>(call.address());
				static constexpr std::uint8_t   kBefore[10]{ 0x48, 0x8D, 0x97, 0x60, 0x01, 0x00, 0x00, 0x48, 0x8B, 0xC8 };
				std::int32_t                    rel = 0;
				std::memcpy(&rel, b + 1, sizeof rel);
				if (b[0] == 0xE8 && call.address() + 5 + static_cast<std::intptr_t>(rel) == target.address() && std::memcmp(b - sizeof kBefore, kBefore, sizeof kBefore) == 0) {
					static SKSE::Trampoline tramp{ "shieldkin-cached-bone-write" };
					tramp.create(16);
					CachedBoneHook::func = tramp.write_call<5>(call.address(), CachedBoneHook::thunk);
					logger::info("brawl: kept-pose bone write installed (a streamed body's bones on a frame its graph is not regenerated)");
				} else {
					logger::warn("brawl: kept-pose bone write NOT installed: +0xB2AAF0 is not the node-write call to +0xB3C260 after lea rdx,[rdi+0x160]");
				}
			}
			if (animWrites) {
				// E8 rel32 at +0xB26DAD to +0xB3C260, after `lea rdx,[rbx+0x160]; mov rcx,rax` (the graph is rdx - 0x160)
				REL::Relocation<std::uintptr_t> call{ REL::Offset(0xB26DAD) };
				REL::Relocation<std::uintptr_t> target{ REL::Offset(0xB3C260) };
				const auto*                     b = reinterpret_cast<const std::uint8_t*>(call.address());
				static constexpr std::uint8_t   kBefore[10]{ 0x48, 0x8D, 0x93, 0x60, 0x01, 0x00, 0x00, 0x48, 0x8B, 0xC8 };
				std::int32_t                    rel = 0;
				std::memcpy(&rel, b + 1, sizeof rel);
				if (b[0] == 0xE8 && call.address() + 5 + static_cast<std::intptr_t>(rel) == target.address() && std::memcmp(b - sizeof kBefore, kBefore, sizeof kBefore) == 0) {
					static SKSE::Trampoline tramp{ "shieldkin-anim-bone-write" };
					tramp.create(16);
					AnimBoneHook::func = tramp.write_call<5>(call.address(), AnimBoneHook::thunk);
					logger::info("brawl: animation bone write installed (an animated actor's streamed bones, e.g. a recovery, are written in the animation's own node write too)");
				} else {
					logger::warn("brawl: animation bone write NOT installed: +0xB26DAD is not the node-write call to +0xB3C260 after lea rdx,[rbx+0x160]");
				}
			}
		}
	}

	void Install()
	{
		InstallDriveHook();
		if (!gates::Get().brawl) {
			return;
		}
		if (auto* ui = RE::UI::GetSingleton()) {
			static MenuSink sink;
			ui->AddEventSink<RE::MenuOpenCloseEvent>(&sink);
		}
		if (REL::Module::IsVR() && !GetModuleHandleA("activeragdoll.dll")) {
			REL::Relocation<std::uintptr_t> right{ REL::Offset(0x16E5190) }, left{ REL::Offset(0x16E5150) };
			MeleeContactHook<1>::func = right.write_vfunc(0, MeleeContactHook<1>::thunk);
			MeleeContactHook<0>::func = left.write_vfunc(0, MeleeContactHook<0>::thunk);
			logger::info("brawl: melee contact hooks installed");
		}
		if (auto* events = RE::ScriptEventSourceHolder::GetSingleton()) {
			static HitSink hitSink;
			events->AddEventSink<RE::TESHitEvent>(&hitSink);
		}
		if (REL::Module::IsVR() && !GetModuleHandleA("activeragdoll.dll")) {
			// Character's DetachHavok (vtable slot 0x65, the same in VR 1.4.15: checked in Ghidra, +0x5DC240).
			REL::Relocation<std::uintptr_t> vt{ RE::VTABLE_Character[0] };
			DetachHavokHook::func = vt.write_vfunc(0x65, DetachHavokHook::thunk);
			logger::info("brawl: DetachHavok hook installed");
		}
	}

	// The launch watch: the same launch test on every actor near the player, whatever layer runs (ours, PLANCK, none), so the
	// stress runs compare launches across layers. Read-only, validated per frame, main thread. [BRAWL] Watch=1.
	void Watch(float a_delta)
	{
		static const bool on = GetPrivateProfileIntA("BRAWL", "Watch", 0, kIni) != 0;
		static std::unordered_map<std::uint32_t, float> lastZ;
		static const void*                             lastWorld = nullptr;
		static std::uint64_t                            launches = 0, livingBody = 0;
		static float                                    maxBodyV = 0.0f, maxRootUp = 0.0f;
		static int                                      seen = 0;
		int                                             liveForeign = 0;
		static auto                                     lastLine = Clock::now();
		if (!on || a_delta <= 0.0f) {
			return;
		}
		std::scoped_lock lock(g_mx);
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* ui = RE::UI::GetSingleton();
		auto* cell = player ? player->GetParentCell() : nullptr;
		if (!cell || !player->Is3DLoaded() || (ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME))) {
			lastZ.clear();
			return;
		}
		auto* world = cell->GetbhkWorld();
		if (static_cast<const void*>(world) != lastWorld) {
			lastZ.clear();
			lastWorld = world;
		}
		const auto here = player->GetPosition();
		std::unordered_map<std::uint32_t, float> z;
		seen = 0;
		if (auto* lists = RE::ProcessLists::GetSingleton()) {
			for (auto& h : lists->highActorHandles) {
				auto a = h.get();
				if (!a || a->IsDeleted() || a->IsDisabled() || !a->Is3DLoaded() || !a->Get3D() || a->GetPosition().GetDistance(here) > 3000.0f) {
					continue;
				}
				++seen;
				const auto key = h.native_handle();
				const float rz = a->Get3D()->world.translate.z;
				z[key] = rz;
				const auto  p = lastZ.find(key);
				const float dz = p != lastZ.end() ? rz - p->second : 0.0f;
				const float up = dz < 100.0f ? dz * kGameToHavok / a_delta : 0.0f;  // (a teleport is not a launch)
				float bodyV = 0.0f;
				int   motion = -1;
				View  v;
				if (Resolve(a.get(), world, v) && v.inWorld) {
					std::tie(bodyV, motion) = FastestBody(v);
					if (!a->IsDead() && !a->IsInRagdollState() && !(g.enabled && g.active.contains(key))) {
						++liveForeign;  // a living actor's ragdoll in the world that is not ours (PLANCK's, an orphan of ours, the engine's)
					}
				}
				maxBodyV = (std::max)(maxBodyV, bodyV);
				maxRootUp = (std::max)(maxRootUp, up);
				if (core::IsLaunch(bodyV, up)) {
					++launches;
					if (bodyV > core::LaunchLimits{}.bodyV && !a->IsDead() && !a->IsInRagdollState()) {
						++livingBody;  // the comparable class: a living actor's ragdoll body thrown (b9 ours 350, vanilla 7, b6 10)
					}
					logger::warn("brawl: watch LAUNCH {:08X} '{}' bodyV={:.1f} rootUp={:.1f} motion={} dead={} ragdolled={} combat={}", a->GetFormID(),
						a->GetName(), bodyV, up, motion, a->IsDead(), a->IsInRagdollState(), a->IsInCombat());
				}
			}
		}
		lastZ = std::move(z);
		if (Clock::now() - lastLine >= std::chrono::seconds(5)) {
			lastLine = Clock::now();
			logger::info("brawl: watch launches={} livingBody={} maxBodyV={:.1f} maxRootUp={:.1f} actors={} liveRagdollsNotOurs={} fps={:.1f}", launches,
				livingBody, maxBodyV, maxRootUp, seen, liveForeign, frame::Rate());
			maxBodyV = maxRootUp = 0.0f;
		}
	}

	void Update(float a_delta)
	{
		if (!Ready()) {
			return;
		}
		std::scoped_lock lock(g_mx);
		if (g.mainThread == 0) {
			// The frame hook runs on the game's main thread by definition (kDataLoaded may come on another: the first build
			// took that one as "main" and refused every frame).
			g.mainThread = GetCurrentThreadId();
			logger::info("brawl: main thread {}", g.mainThread);
		}
		if (!OnMainThread()) {
			StatsLine(false);
			return;
		}
		const auto t0 = Clock::now();
		auto*      player = RE::PlayerCharacter::GetSingleton();
		auto*      ui = RE::UI::GetSingleton();
		auto*      cell = player ? player->GetParentCell() : nullptr;
		const bool loading = !player || !cell || !player->Is3DLoaded() || (ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME));
		auto*      world = loading ? nullptr : cell->GetbhkWorld();
		const auto cellId = cell ? cell->GetFormID() : 0;

		// The world epoch.
		const bool interior = cell && cell->IsInteriorCell();
		const bool interiorChange = cellId != g.cell && (interior || g.cellInterior);
		if (loading != g.loading || static_cast<const void*>(world) != g.world || interiorChange) {
			if (!g.active.empty() || static_cast<const void*>(world) != g.world) {
				Bump(loading ? "loading" : (static_cast<const void*>(world) != g.world ? "world changed" : "interior cell changed"));
			}
			g.loading = loading;
			g.world = world;
			g.settleUntil = t0 + kLoadSettle;
		}
		g.cell = cellId;
		g.cellInterior = interior;
		if (loading || !world || t0 < g.settleUntil) {
			StatsLine(false);
			return;
		}
		g.gov->Update(frame::Rate(), a_delta, g.set);

		g_frameDrivers.clear();
		// 1. Our entries: valid in this world? (L5) Dead or knocked down: the engine owns the ragdoll now.
		std::vector<core::Active> actives;
		for (auto it = g.active.begin(); it != g.active.end();) {
			auto& e = it->second;
			auto  ptr = e.handle.get();
			View  v;
			if (!ptr) {
				++g.stats.lost;
				++g.stats.lateLost;
				it = g.active.erase(it);
				continue;
			}
			if (!Resolve(ptr.get(), world, v)) {
				// Out of this world (another cell, unloaded): parked until the DetachHavok hook takes it out or it comes back.
				e.parkedSecs += a_delta;
				if (e.parkedSecs > 300.0f) {
					++g.stats.lost;  // (its ragdoll may still be in an old world: counted, never touched)
					it = g.active.erase(it);
				} else {
					++it;
				}
				continue;
			}
			e.parkedSecs = 0.0f;
			if (v.actor->IsDead() || v.actor->IsInRagdollState() || !v.inWorld) {
				++g.stats.released;  // the engine's now (a death, a knockdown, or the engine took it out itself)
				it = g.active.erase(it);
				continue;
			}
			if (e.epoch != g.stats.epoch) {
				e.epoch = g.stats.epoch;  // ours from before, back in view: managed again
				++g.stats.readopted;
			}
			if (g.yield && (v.driver->isRigidBodyControllerEnabled || v.driver->isPoweredControllerEnabled)) {
				// The behaviour wants to drive the bodies (a hit reaction, a stagger). P0a never lets a live ragdoll go dynamic: with
				// the actor's own capsule around it, that is how bodies were launched at 25-75 m/s (b3-S1). Yield; P0b drives it.
				RemoveAll(v.mgr.get());
				++g.stats.removes;
				++g.stats.yields;
				g.ban[it->first] = t0 + std::chrono::seconds(5);
				g.rootZ.erase(it->first);
				it = g.active.erase(it);
				continue;
			}
			{
				const auto [bodyV, motion] = FastestBody(v);
				const float z = v.actor->Get3D()->world.translate.z;
				const auto  rz = g.rootZ.find(it->first);
				const float dz = rz != g.rootZ.end() ? z - rz->second : 0.0f;
				const float up = (a_delta > 0.0f && dz < 100.0f) ? dz * kGameToHavok / a_delta : 0.0f;  // (a teleport is not a launch)
				g.rootZ[it->first] = z;
				g.stats.maxBodyV = (std::max)(g.stats.maxBodyV, bodyV);
				g.stats.maxRootUp = (std::max)(g.stats.maxRootUp, up);
				// A driven ragdoll (the behaviour's rigid-body controller on) follows combat swings at 25-50 m/s while staying on its
				// bones (b10: 18 guard trips, all in combat, rigid=true): for it, a launch is a body that left its bone (pose error
				// over 60 units, ~0.9 m) or a speed no animation reaches (40 m/s). Keyframed or undriven: the plain test.
				const bool  driven = v.driver->isRigidBodyControllerEnabled || v.driver->isPoweredControllerEnabled;
				const float poseErr = bodyV > 15.0f ? MaxPoseError(v) : 0.0f;
				g.stats.maxPoseErr = (std::max)(g.stats.maxPoseErr, poseErr);
				const bool launched = driven ? (poseErr > 60.0f || bodyV > 40.0f || up > core::LaunchLimits{}.rootUp) : core::IsLaunch(bodyV, up);
				if (launched) {
					// Take it out now (validated this frame) and keep it out: a launch must never repeat on the same actor.
					++g.stats.launches;
					logger::warn("brawl: LAUNCH {:08X} '{}' bodyV={:.1f} poseErr={:.0f} rootUp={:.1f} motion={} active={:.1f}s combat={} powered={} rigid={} allKeyframed={}",
						v.actor->GetFormID(), v.actor->GetName(), bodyV, poseErr, up, motion, it->second.activeSecs, v.actor->IsInCombat(),
						v.driver->isPoweredControllerEnabled, v.driver->isRigidBodyControllerEnabled, v.driver->allBonesKeyframed);
					RemoveAll(v.mgr.get());
					++g.stats.removes;
					g.ban[it->first] = t0 + std::chrono::seconds(60);
					g.rootZ.erase(it->first);
					it = g.active.erase(it);
					continue;
				}
			}
			if (!v.driver->isRigidBodyControllerEnabled && !v.driver->isPoweredControllerEnabled) {
				// Nothing drives the bodies: they stay where they were added while the actor walks on (invisible walls), and when
				// the behaviour turns the rigid-body controller on they are pulled back from there at launch speed (brawl-S1,
				// Delphine: added keyframed and still, 2.8 s later rigid=true and a body at 35 m/s). Snap them to the animated
				// pose with the engine's own pose snap (the graph's slot 6, which the engine's add uses) when they drift.
				if (const float err = PoseError(v); err < 0.0f || err > 5.0f) {
					v.graph->Unk_06();
					++g.stats.snaps;
				}
			}
			it->second.activeSecs += a_delta;
			actives.push_back({ it->first, it->second.activeSecs });
			g_frameDrivers.push_back(reinterpret_cast<std::uintptr_t>(v.driver));
			++it;
		}

		g.lastCurrent = static_cast<int>(actives.size());
		TrackHands(a_delta);
		ApplyTouches(world, t0);
		ApplyHits(world);

		// 2. Candidates: the high-process actors, valid now.
		std::vector<core::Candidate>                     cands;
		std::unordered_map<std::uint32_t, RE::ActorHandle> handles;
		int                                              pre = 0;
		++g.frame;
		bool scanned = false;
		if (g.skipNext) {
			g.skipNext = false;
			++g.stats.skippedFrames;
		} else if (g.frame % 4 != 0 && !g.active.empty()) {
			// The candidate scan runs every 4th frame (b9: our p99 875 us with 86 high actors); actives are still validated
			// every frame above, and the budget is still enforced below.
		} else if (auto* lists = RE::ProcessLists::GetSingleton()) {
			scanned = true;
			const auto here = player->GetPosition();
			std::unordered_map<std::uint32_t, float> seen;
			for (auto& h : lists->highActorHandles) {
				auto ptr = h.get();
				if (!ptr) {
					continue;
				}
				// Cheap tests first: distance, then the engine walk (Resolve) only for actors that could matter (S1-b: our time
				// grew with 50-170 high-process actors when every one was resolved each frame).
				const auto key = h.native_handle();
				const bool ours = g.active.contains(key);
				if (!ours) {
					if (auto b = g.ban.find(key); b != g.ban.end()) {
						if (t0 < b->second) {
							continue;
						}
						g.ban.erase(b);
					}
				}
				const float dist = ptr->GetPosition().GetDistance(here);
				if (dist > (ours ? g.set.endDistance : g.set.startDistance)) {
					continue;
				}
				View v;
				if (!Eligible(ptr.get()) || !Resolve(ptr.get(), world, v)) {
					continue;
				}
				if (v.inWorld && !ours) {
					++pre;  // the engine's own (not ours to add or remove)
					continue;
				}
				const float secs = (g.seen.contains(key) ? g.seen[key] : 0.0f) + a_delta;
				seen[key] = secs;
				if (!ours && secs < kSeenSecs) {
					continue;
				}
				core::Candidate c;
				c.key = key;
				c.distance = dist;
				c.inCombat = ptr->IsInCombat();
				cands.push_back(c);
				handles[key] = h;
			}
			g.seen = std::move(seen);
			g.lastCand = static_cast<int>(cands.size());
			g.lastPre = pre;
		}

		// 3. The plan: removals first (unlimited), then adds (rate-limited). Each engine call re-validates in this frame (L5).
		if (!cands.empty() || !actives.empty()) {
			// With the candidate pass skipped, keep the active ones (pass them as candidates at distance 0 so none is removed for
			// being absent): the next frame decides.
			if (!scanned) {
				for (const auto& a : actives) {
					cands.push_back({ a.key, 0.0f, false, false, false });
				}
			}
			const auto plan = core::Select(cands, actives, g.set, g.gov->Effective());
			for (const auto key : plan.remove) {
				auto it = g.active.find(key);
				if (it == g.active.end()) {
					continue;
				}
				auto ptr = it->second.handle.get();
				View v;
				if (Resolve(ptr.get(), world, v) && v.inWorld) {
					RemoveAll(v.mgr.get());
					++g.stats.removes;
				} else {
					++g.stats.lost;
				}
				g.active.erase(it);
			}
			for (const auto key : plan.add) {
				auto hit = handles.find(key);
				if (hit == handles.end()) {
					continue;
				}
				auto ptr = hit->second.get();
				View v;
				if (!Resolve(ptr.get(), world, v) || v.inWorld || (g.yield && (v.driver->isRigidBodyControllerEnabled || v.driver->isPoweredControllerEnabled))) {
					continue;
				}
				if (g.loading) {
					++g.stats.addWhileLoading;  // (impossible by construction: we returned above while loading)
					continue;
				}
				if (g.selfGroup) {
					// The ragdoll joins its actor's collision system group, so its bodies don't collide with the actor's own capsule
					// (b9, Yield=0: driven live ragdolls still launched at 30-65 m/s at any time while active). Set while the bodies
					// are out of the world (no filter update needed); layer and biped part are kept.
					RE::CFilter capsule{};
					v.actor->GetCollisionFilterInfo(capsule);
					const auto group = capsule.GetSystemGroup();
					if (group != 0) {
						for (auto* rb : v.ragdoll->rigidBodies) {
							if (rb) {
								rb->collidable.broadPhaseHandle.collisionFilterInfo.SetSystemGroup(group);
							}
						}
					}
					if (g.addProbes < 8) {
						logger::info("brawl: selfGroup {:08X} capsule filter {:08X} group {}", v.actor->GetFormID(), capsule.filter, group);
					}
				}
				SetWorldAll(v.mgr.get(), world);
				AddAll(v.mgr.get());
				if (g.motion == static_cast<int>(RE::hkpMotion::MotionType::kKeyframed)) {
					// Keyframed: the bodies follow the animation and nothing can push them (or be launched by them).
					for (auto& gr : v.mgr->graphs) {
						if (gr) {
							gr->SetMotionType(RE::hkpMotion::MotionType::kKeyframed);
						}
					}
				}
				View after;
				if (Resolve(ptr.get(), world, after) && after.inWorld) {
					g.active[key] = Entry{ hit->second, ptr->GetFormID(), 0.0f, g.stats.epoch, 0.0f };
					g_frameDrivers.push_back(reinterpret_cast<std::uintptr_t>(after.driver));
					++g.stats.adds;
					if (g.addProbes < 8) {
						++g.addProbes;
						const auto [bodyV, motion] = FastestBody(after);
						if (const auto* sk = after.ragdoll->skeleton.get(); sk && sk->bones.size() > 0) {
							const char* bn = sk->bones[0].name.c_str();
							logger::info("brawl: ragdoll bone0 '{}' node {} poseErr {:.0f}", bn ? bn : "", BoneNode(ptr->Get3D(), bn) ? "found" : "MISSING",
								MaxPoseError(after));
						}
						logger::info("brawl: added {:08X} '{}' bodies={} motion0={} fastest={:.1f}m/s(motion {}) driver enabled={} powered={} rigid={} allKeyframed={} autoAddRemove={}",
							ptr->GetFormID(), ptr->GetName(), after.ragdoll->rigidBodies.size(), static_cast<int>(after.ragdoll->rigidBodies[0]->motion.type.get()),
							bodyV, motion, after.driver->isEnabled, after.driver->isPoweredControllerEnabled, after.driver->isRigidBodyControllerEnabled,
							after.driver->allBonesKeyframed, after.driver->autoAddRemoveRagdollToWorld);
					}
				} else {
					++g.stats.addFails;
				}
			}
		}

		{
			std::size_t i = 0;
			for (const auto& [key, e] : g.active) {
				if (i < g_owned.size()) {
					g_owned[i++].store(key, std::memory_order_relaxed);
				}
			}
			for (; i < g_owned.size(); ++i) {
				g_owned[i].store(0, std::memory_order_relaxed);
			}
			std::size_t d = 0;
			for (; d < g_frameDrivers.size() && d < g_drivers.size(); ++d) {
				g_drivers[d].store(g_frameDrivers[d], std::memory_order_relaxed);
			}
			for (; d < g_drivers.size(); ++d) {
				g_drivers[d].store(0, std::memory_order_relaxed);
			}
		}
		const auto us = static_cast<std::uint32_t>(std::chrono::duration_cast<std::chrono::microseconds>(Clock::now() - t0).count());
		g.times.Add(us);
		if (us > 1000) {
			g.skipNext = true;
		}
		StatsLine(false);
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!brawl", 0) != 0) {
			return false;
		}
		std::scoped_lock lock(g_mx);
		auto log = [](const std::string& s) {
			logger::info("{}", s);
			if (auto* console = RE::ConsoleLog::GetSingleton()) {
				console->Print("%s", s.c_str());
			}
		};
		if (!Ready() && !g.userOff) {
			log("brawl: off (see the log's first ragdoll line)");
			return true;
		}
		if (a_cmd == "!brawl off") {
			if (OnMainThread()) {
				RemoveAllNow("!brawl off");
			}
			g.userOff = true;
			log("brawl: user off");
		} else if (a_cmd == "!brawl on") {
			g.userOff = false;
			log("brawl: user on");
		} else if (a_cmd.rfind("!brawl max ", 0) == 0) {
			const int n = std::clamp(std::atoi(a_cmd.c_str() + 13), 0, 64);
			g.set.maxActive = n;
			g.set.minActive = (std::min)(g.set.minActive, n);
			g.gov->Reset(g.set);
			log(std::format("brawl: max {}", n));
		} else if (a_cmd == "!brawl probe") {
			// For the open questions in the design: what an active ragdoll looks like in the engine.
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* cell = player ? player->GetParentCell() : nullptr;
			auto* world = cell ? cell->GetbhkWorld() : nullptr;
			for (auto& [key, e] : g.active) {
				auto ptr = e.handle.get();
				View v;
				if (!world || !Resolve(ptr.get(), world, v)) {
					continue;
				}
				auto* rb = v.ragdoll->rigidBodies[0];
				log(std::format("brawl: probe {:08X} bodies={} inWorld={} motion={} driver enabled={} powered={} rigid={} allKeyframed={} autoAddRemove={}",
					e.formID, v.ragdoll->rigidBodies.size(), v.inWorld, static_cast<int>(rb->motion.type.get()), v.driver->isEnabled,
					v.driver->isPoweredControllerEnabled, v.driver->isRigidBodyControllerEnabled, v.driver->allBonesKeyframed,
					v.driver->autoAddRemoveRagdollToWorld));
			}
		} else {
			StatsLine(true);
		}
		return true;
	}
}
